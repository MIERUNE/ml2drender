//! Deterministic paint property transitions driven by explicit frame timestamps.
use crate::expression::{self as ex, GlobalState, PropertyValue, Value, style::Paint};
use crate::hash::{HashMap, HashSet};
use crate::render::atmosphere::Atmosphere;
use crate::style::{Layer, Style};
use ex::style::Transition;
use std::sync::Arc;

/// Whether a paint property supports linear interpolation across timed transitions.
pub fn is_transitionable(key: Paint) -> bool {
    !matches!(
        key,
        Paint::BackgroundPattern
            | Paint::FillAntialias
            | Paint::FillLayerBlend
            | Paint::FillExtrusionPattern
            | Paint::FillPattern
            | Paint::FillTranslateAnchor
            | Paint::FillRoundedCornerDistance
            | Paint::LineLayerBlend
            | Paint::LinePattern
            | Paint::LineTranslateAnchor
            | Paint::LineDasharray
            | Paint::LineGradient
            | Paint::CircleTranslateAnchor
            | Paint::CirclePitchScale
            | Paint::CirclePitchAlignment
            | Paint::HeatmapWeight
            | Paint::HeatmapColor
            | Paint::IconTranslateAnchor
            | Paint::TextTranslateAnchor
            | Paint::RasterLayerBlend
            | Paint::RasterResampling
            | Paint::RasterFadeDuration
            | Paint::HillshadeIlluminationDirection
            | Paint::HillshadeIlluminationAltitude
            | Paint::HillshadeIlluminationAnchor
            | Paint::HillshadeMethod
            | Paint::ColorReliefColor
    )
}

/// A replaced value. `state` holds the `global-state` overrides it was last drawn with, if they
/// have changed since.
#[derive(Clone)]
pub(crate) struct Prior {
    prop: PropertyValue,
    state: Option<GlobalState>,
}

impl From<PropertyValue> for Prior {
    fn from(prop: PropertyValue) -> Self {
        Self { prop, state: None }
    }
}

impl Prior {
    fn retain_state(&mut self, changed: &[&str], state: &GlobalState) {
        if self.state.is_none() && reads_state(&self.prop, changed) {
            self.state = Some(state.clone());
        }
    }
}

pub(crate) fn reads_state(prop: &PropertyValue, changed: &[&str]) -> bool {
    if changed.is_empty() || prop.as_expression().is_none() {
        return false;
    }
    let keys = prop.global_state_keys();
    !keys.is_empty() && changed.iter().any(|&key| keys.contains(key))
}

#[derive(Clone)]
enum FromValue {
    Prop(Prior),
    Unset,
    Chained { prev: Box<ActiveTransition>, target: Prior, frozen_ms: Option<f64> },
}

#[derive(Clone)]
pub(crate) struct ActiveTransition {
    from: FromValue,
    target_unset: bool,
    duration: f64,
    delay: f64,
    start_ms: Option<f64>,
}

/// MapLibre GL JS `easeCubicInOut`.
fn ease_cubic_in_out(t: f64) -> f64 {
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - 4.0 * (1.0 - t).powi(3) }
}

impl ActiveTransition {
    /// Continue from `prev` or start at `old`. Without a duration or delay the new value applies at once.
    fn chain(prev: Option<Self>, old: Option<Prior>, target_unset: bool, timing: Transition) -> Option<Self> {
        if timing.duration <= 0.0 && timing.delay <= 0.0 {
            return None;
        }
        let from = match (prev, old) {
            (Some(prev), Some(prior)) if !prev.involves_unset() => {
                FromValue::Chained { prev: Box::new(prev), target: prior, frozen_ms: None }
            }
            (Some(prev), _) if prev.involves_unset() => FromValue::Unset,
            (_, Some(prior)) => FromValue::Prop(prior),
            (_, None) => FromValue::Unset,
        };
        Some(Self { from, target_unset, duration: timing.duration, delay: timing.delay, start_ms: None })
    }

    pub(crate) fn involves_unset(&self) -> bool {
        self.target_unset || matches!(self.from, FromValue::Unset)
    }

    /// Whether a value that this comes from depends on the feature.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn starts_from_features(&self) -> bool {
        match &self.from {
            FromValue::Prop(prior) => !prior.prop.is_feature_constant(),
            FromValue::Unset => false,
            FromValue::Chained { prev, target, .. } => {
                !target.prop.is_feature_constant() || prev.starts_from_features()
            }
        }
    }

    fn start_at(&mut self, now_ms: f64) {
        if self.start_ms.is_none() {
            self.start_ms = Some(now_ms);
            if let FromValue::Chained { prev, frozen_ms, .. } = &mut self.from {
                prev.start_at(now_ms);
                frozen_ms.get_or_insert(now_ms);
            }
        }
    }

    fn fraction(&self, now_ms: f64) -> f64 {
        let Some(start) = self.start_ms else {
            return 0.0;
        };
        let elapsed = now_ms - (start + self.delay);
        if self.duration <= 0.0 {
            if elapsed >= 0.0 { 1.0 } else { 0.0 }
        } else if elapsed <= 0.0 {
            0.0
        } else if elapsed >= self.duration {
            1.0
        } else {
            ease_cubic_in_out(elapsed / self.duration)
        }
    }

    fn is_complete(&self, now_ms: f64) -> bool {
        self.start_ms.is_some_and(|start| {
            let end = start + self.delay + self.duration;
            // GL JS releases an unset `fill-outline-color` prior strictly after `end` (`now > this.end`).
            if self.involves_unset() { now_ms > end } else { now_ms >= end }
        })
    }

    fn retain_state(&mut self, changed: &[&str], state: &GlobalState) {
        match &mut self.from {
            FromValue::Prop(prior) => prior.retain_state(changed, state),
            FromValue::Unset => {}
            FromValue::Chained { prev, target, .. } => {
                target.retain_state(changed, state);
                prev.retain_state(changed, state);
            }
        }
    }

    fn eval_from(&self, now_ms: f64, eval: &impl Fn(&PropertyValue, Option<&GlobalState>) -> Value) -> Value {
        match &self.from {
            FromValue::Prop(prior) => eval(&prior.prop, prior.state.as_ref()),
            FromValue::Unset => Value::Null,
            FromValue::Chained { prev, target, frozen_ms } => {
                prev.evaluate_to(frozen_ms.unwrap_or(now_ms), &target.prop, target.state.as_ref(), eval)
            }
        }
    }

    /// `eval` receives the `global-state` overrides to use in place of the current ones, if any.
    pub(crate) fn evaluate(
        &self,
        now_ms: f64,
        to: &PropertyValue,
        eval: &impl Fn(&PropertyValue, Option<&GlobalState>) -> Value,
    ) -> Value {
        self.evaluate_to(now_ms, to, None, eval)
    }

    fn evaluate_to(
        &self,
        now_ms: f64,
        to: &PropertyValue,
        state: Option<&GlobalState>,
        eval: &impl Fn(&PropertyValue, Option<&GlobalState>) -> Value,
    ) -> Value {
        if self.involves_unset() {
            return if self.is_complete(now_ms) { eval(to, state) } else { Value::Null };
        }
        let t = self.fraction(now_ms);
        if t >= 1.0 {
            return eval(to, state);
        }
        if t <= 0.0 {
            return self.eval_from(now_ms, eval);
        }
        let from = self.eval_from(now_ms, eval);
        let target = eval(to, state);
        interpolate_value(from, target, t)
    }
}

/// Linearly interpolate transitionable MapLibre paint values (numbers, premultiplied colors, numeric arrays).
fn interpolate_value(from: Value, to: Value, t: f64) -> Value {
    match (&from, &to) {
        (Value::Number(a), Value::Number(b)) => Value::Number(a + (b - a) * t),
        (Value::Color(a), Value::Color(b)) => {
            let [r0, g0, b0, a0] = a.premultiplied_rgba();
            let [r1, g1, b1, a1] = b.premultiplied_rgba();
            Value::Color(std::sync::Arc::new(ex::color::Color::premultiplied(
                r0 + (r1 - r0) * t,
                g0 + (g1 - g0) * t,
                b0 + (b1 - b0) * t,
                a0 + (a1 - a0) * t,
            )))
        }
        (Value::NumberArray(a), Value::NumberArray(b)) if a.len() == b.len() => {
            Value::Array(a.iter().zip(b.iter()).map(|(x, y)| Value::Number(x + (y - x) * t)).collect())
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            let mut out = Vec::with_capacity(a.len());
            for (x, y) in a.iter().zip(b.iter()) {
                let (Some(x), Some(y)) = (x.as_f64(), y.as_f64()) else {
                    return to;
                };
                out.push(Value::Number(x + (y - x) * t));
            }
            Value::Array(out.into())
        }
        (Value::NumberArray(a), Value::Array(b)) if a.len() == b.len() => {
            let mut out = Vec::with_capacity(a.len());
            for (&x, y) in a.iter().zip(b.iter()) {
                let Some(y) = y.as_f64() else { return to };
                out.push(Value::Number(x + (y - x) * t));
            }
            Value::Array(out.into())
        }
        (Value::Array(a), Value::NumberArray(b)) if a.len() == b.len() => {
            let mut out = Vec::with_capacity(a.len());
            for (x, &y) in a.iter().zip(b.iter()) {
                let Some(x) = x.as_f64() else { return to };
                out.push(Value::Number(x + (y - x) * t));
            }
            Value::Array(out.into())
        }
        _ => to,
    }
}

/// Root properties of the sky that transition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum AtmosphereKey {
    /// `sky.atmosphere-blend`
    Blend,
    /// `light.position`, in spherical coordinates as in GL JS
    Sun,
    /// The other properties of `sky`
    SkyColor,
    HorizonColor,
    FogColor,
    FogGroundBlend,
    HorizonFogBlend,
    SkyHorizonBlend,
}

impl AtmosphereKey {
    pub(crate) const COUNT: usize = Self::ALL.len();
    pub(crate) const ALL: [Self; 8] = [
        Self::Blend,
        Self::Sun,
        Self::SkyColor,
        Self::HorizonColor,
        Self::FogColor,
        Self::FogGroundBlend,
        Self::HorizonFogBlend,
        Self::SkyHorizonBlend,
    ];
}

/// Whether `key` changes the color of a fill, line or circle, but never where it paints or
/// what queries find.
pub(crate) fn recolors(key: Paint) -> bool {
    matches!(
        key,
        Paint::FillColor
            | Paint::FillOpacity
            | Paint::LineColor
            | Paint::LineOpacity
            | Paint::CircleColor
            | Paint::CircleOpacity
            | Paint::CircleStrokeColor
            | Paint::CircleStrokeOpacity
    )
}

/// Active per-layer paint and atmosphere transitions managed by `Renderer`.
#[derive(Default)]
pub(crate) struct PaintTransitions {
    active: HashMap<(usize, Paint), ActiveTransition>,
    layers: HashSet<usize>,
    atmosphere: [Option<ActiveTransition>; AtmosphereKey::COUNT],
    // The atmosphere of a replaced style without a successor, until it has faded out.
    departing: Option<Arc<Atmosphere>>,
    now_ms: f64,
    // Whether the last frame followed a clock. Otherwise a changed style or state has no
    // animated frame to continue from.
    clocked: bool,
}

impl PaintTransitions {
    pub(crate) fn is_empty(&self) -> bool {
        self.active.is_empty() && self.atmosphere.iter().all(Option::is_none)
    }

    /// Whether every running transition only recolors shapes, so that an animated frame can
    /// repaint the layers of [`Self::animated_layers`] in place.
    pub(crate) fn keeps_extent(&self) -> bool {
        self.active.keys().all(|&(_, key)| recolors(key)) && self.atmosphere.iter().all(Option::is_none)
    }

    /// `Layer::index` of the layers with a running transition.
    pub(crate) fn animated_layers(&self) -> &HashSet<usize> {
        &self.layers
    }

    pub(crate) fn now_ms(&self) -> f64 {
        self.now_ms
    }

    pub(crate) fn clocked(&self) -> bool {
        self.clocked
    }

    /// Drop every transition for a frame without a clock.
    pub(crate) fn settle(&mut self) {
        self.clocked = false;
        self.atmosphere = Default::default();
        self.departing = None;
        self.active.clear();
        self.layers.clear();
    }

    pub(crate) fn remove_layers(&mut self, removed: &HashSet<usize>) {
        if removed.iter().any(|i| self.layers.contains(i)) {
            self.active.retain(|(i, _), _| !removed.contains(i));
            self.rebuild_layers();
        }
    }

    /// Move transitions to the layers of a replacement style. Layers without an entry lose theirs.
    pub(crate) fn remap(&mut self, layers: &HashMap<usize, usize>) {
        self.active = std::mem::take(&mut self.active)
            .into_iter()
            .filter_map(|((i, key), active)| Some(((*layers.get(&i)?, key), active)))
            .collect();
        self.rebuild_layers();
    }

    /// Keep the overrides in effect before a change for the values being replaced.
    pub(crate) fn retain_state(&mut self, changed: &[&str], state: &GlobalState) {
        for active in self.active.values_mut().chain(self.atmosphere.iter_mut().flatten()) {
            active.retain_state(changed, state);
        }
    }

    pub(crate) fn departing_atmosphere(&self) -> Option<&Arc<Atmosphere>> {
        self.departing.as_ref()
    }

    pub(crate) fn evaluate_atmosphere(&self, key: AtmosphereKey, to: &PropertyValue, ctx: &ex::EvalContext) -> Value {
        let eval = |prop: &PropertyValue, state: Option<&GlobalState>| match state {
            Some(state) => prop.evaluate(&ctx.clone().with_global_state(state.clone())),
            None => prop.evaluate(ctx),
        };
        match &self.atmosphere[key as usize] {
            Some(active) => active.evaluate(self.now_ms, to, &eval),
            None => eval(to, None),
        }
    }

    /// Transition from the atmosphere of `old` to that of `new`. `unchanged` compares two values as drawn.
    /// `prior` holds the overrides `old` was drawn with, if they differ from now on.
    pub(crate) fn replace_atmosphere(
        &mut self,
        old: Option<&Arc<Atmosphere>>,
        new: Option<&Arc<Atmosphere>>,
        base: Transition,
        prior: Option<&GlobalState>,
        unchanged: impl Fn(&PropertyValue, &PropertyValue) -> bool,
    ) {
        if old.is_none() && new.is_none() {
            return;
        }
        for key in AtmosphereKey::ALL {
            // GL JS replaces a missing sky by one with a blend of zero. The sun and the colors of a missing
            // sky are not visible, so they take their new values at once.
            let value = |sky: Option<&Arc<Atmosphere>>| match (sky, key) {
                (Some(sky), _) => Some(sky.property(key)),
                (None, AtmosphereKey::Blend) => Some(Value::Number(0.0).into()),
                (None, _) => None,
            };
            let (Some(from), Some(to)) = (value(old), value(new)) else { continue };
            if unchanged(&from, &to) {
                continue;
            }
            let timing = new.map_or(base, |sky| sky.timing(key).resolve(base));
            let from = Prior { prop: from, state: prior.cloned() };
            let slot = &mut self.atmosphere[key as usize];
            *slot = ActiveTransition::chain(slot.take(), Some(from), false, timing);
        }
        if new.is_some() {
            self.departing = None;
        } else if let Some(old) = old
            && self.atmosphere[AtmosphereKey::Blend as usize].is_some()
        {
            self.departing = Some(old.clone());
        }
    }

    pub(crate) fn record_change(&mut self, change: PaintChange) {
        self.record(change.layer, change.key, change.from, change.target_unset, change.timing);
    }

    pub(crate) fn has_layer(&self, layer_index: usize) -> bool {
        self.layers.contains(&layer_index)
    }

    pub(crate) fn get(&self, layer_index: usize, key: Paint) -> Option<&ActiveTransition> {
        self.active.get(&(layer_index, key))
    }

    pub(crate) fn is_unset(&self, layer_index: usize, key: Paint) -> bool {
        self.active.get(&(layer_index, key)).is_some_and(ActiveTransition::involves_unset)
    }

    pub(crate) fn record(
        &mut self,
        layer_index: usize,
        key: Paint,
        old_prop: Option<Prior>,
        target_unset: bool,
        timing: Transition,
    ) {
        let prev = self.active.remove(&(layer_index, key));
        let stopped = prev.is_some();
        if let Some(active) = ActiveTransition::chain(prev, old_prop, target_unset, timing) {
            self.active.insert((layer_index, key), active);
            self.layers.insert(layer_index);
        } else if stopped {
            self.rebuild_layers();
        }
    }

    /// Anchor unstarted transitions to `now_ms` and drop any transitions that have settled.
    pub(crate) fn advance(&mut self, now_ms: f64) {
        self.now_ms = now_ms;
        self.clocked = true;
        for slot in &mut self.atmosphere {
            if let Some(active) = slot {
                active.start_at(now_ms);
                if active.is_complete(now_ms) {
                    *slot = None;
                }
            }
        }
        if self.atmosphere[AtmosphereKey::Blend as usize].is_none() {
            self.departing = None;
        }
        if self.active.is_empty() {
            return;
        }
        let mut removed = false;
        self.active.retain(|_, tr| {
            tr.start_at(now_ms);
            let keep = !tr.is_complete(now_ms);
            if !keep {
                removed = true;
            }
            keep
        });
        if removed {
            self.rebuild_layers();
        }
    }

    fn rebuild_layers(&mut self) {
        self.layers.clear();
        for &(layer_index, _) in self.active.keys() {
            self.layers.insert(layer_index);
        }
    }
}

/// A changed paint value of the current style, ready for [`PaintTransitions::record_change`].
pub(crate) struct PaintChange {
    layer: usize,
    key: Paint,
    from: Option<Prior>,
    target_unset: bool,
    timing: Transition,
}

impl PaintChange {
    pub(crate) fn new(style: &Style, layer: &Layer, old: &ex::style::Layer, key: Paint) -> Self {
        // GL JS keeps an unset `fill-outline-color` tied to `fill-color` until `now > end`.
        let unset = |spec: &ex::style::Layer| key == Paint::FillOutlineColor && !spec.paint_properties().is_set(key);
        let timing = if layer.paint(key).is_feature_constant() {
            layer.paint_transition(key).unwrap_or_default().resolve(style.transition)
        } else {
            let mut immediate = Transition::default();
            immediate.duration = 0.0;
            immediate
        };
        Self {
            layer: layer.index,
            key,
            from: (!unset(old)).then(|| old.paint(key).clone().into()),
            target_unset: unset(layer),
            timing,
        }
    }
}

/// Transitionable paint properties declared by either layer, appended into `out`.
fn collect_declared_keys(a: &ex::style::Layer, b: Option<&ex::style::Layer>, out: &mut Vec<Paint>) {
    out.clear();
    for (name, _) in std::iter::once(a).chain(b).flat_map(|layer| layer.paint_properties().declarations()) {
        if let Some(key) = <Paint as ex::style::Key>::from_name(name)
            && is_transitionable(key)
            && !out.contains(&key)
        {
            out.push(key);
        }
    }
}

/// Transitionable paint properties of `layer` reading one of the `changed` state keys.
pub(crate) fn state_keys<'a>(layer: &'a ex::style::Layer, changed: &'a [&str]) -> impl Iterator<Item = Paint> + 'a {
    let has_changed = !changed.is_empty();
    layer
        .paint_properties()
        .declarations()
        .filter(move |_| has_changed)
        .filter_map(|(name, _)| <Paint as ex::style::Key>::from_name(name))
        .filter(|&key| is_transitionable(key) && reads_state(layer.paint(key), changed))
}

/// Paint differences between layers sharing an ID, type and source, as applied by GL JS
/// `setStyle`. Other layers start with their declared paint. Also returns the matching indices.
pub(crate) fn style_changes(
    old: &Style,
    new: &Style,
    ctx: &ex::EvalContext,
) -> (HashMap<usize, usize>, Vec<PaintChange>) {
    if old.layers.is_empty() || new.layers.is_empty() {
        return (HashMap::default(), Vec::new());
    }
    let mut previous: HashMap<&str, &Layer> = HashMap::with_capacity_and_hasher(old.layers.len(), Default::default());
    for layer in &old.layers {
        previous.insert(layer.id(), layer);
    }
    let mut indices = HashMap::with_capacity_and_hasher(old.layers.len().min(new.layers.len()), Default::default());
    let mut changes = Vec::new();
    let mut keys = Vec::new();
    for layer in &new.layers {
        let Some(&before) = previous.get(layer.id()) else { continue };
        if before.layer_type() != layer.layer_type()
            || before.source() != layer.source()
            || before.source_layer() != layer.source_layer()
        {
            continue;
        }
        indices.insert(before.index, layer.index);
        collect_declared_keys(before, Some(layer), &mut keys);
        for &key in &keys {
            let (a, b) = (before.paint(key), layer.paint(key));
            let same = before.paint_properties().is_set(key) == layer.paint_properties().is_set(key)
                || key != Paint::FillOutlineColor;
            if same
                && a.is_feature_constant()
                && b.is_feature_constant()
                && a.evaluate(ctx).structural_eq(&b.evaluate(ctx))
            {
                continue;
            }
            changes.push(PaintChange::new(new, layer, before, key));
        }
    }
    (indices, changes)
}

/// Paint values of `layer` that differ between two sets of `global-state` overrides.
pub(crate) fn state_changes(
    style: &Style,
    layer: &Layer,
    changed: &[&str],
    prior: &GlobalState,
    before: &ex::EvalContext,
    after: &ex::EvalContext,
) -> Vec<PaintChange> {
    state_keys(layer, changed)
        .filter(|&key| {
            let prop = layer.paint(key);
            !prop.is_feature_constant() || !prop.evaluate(before).structural_eq(&prop.evaluate(after))
        })
        .map(|key| {
            let mut change = PaintChange::new(style, layer, layer, key);
            if let Some(from) = &mut change.from {
                from.state = Some(prior.clone());
            }
            change
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::{LayerEdit, Renderer, View};
    use serde_json::json;

    #[test]
    fn timing_only_edits_round_trip_to_inherited_timing() {
        let style = json!({"version":8,"transition":{"delay":100,"duration":200},"sources":{},
            "layers":[{"type":"background","id":"bg","paint":{"background-color":"black","background-color-transition":{"duration":400}}}]});
        let mut r = Renderer::new(&style.to_string(), VIEW).unwrap();
        let timing = |r: &Renderer| {
            let t =
                r.style.layers[0].paint_transition("background-color").unwrap_or_default().resolve(r.style.transition);
            (t.delay, t.duration)
        };
        assert_eq!(timing(&r), (100., 400.));
        r.apply_layer_edits([LayerEdit::paint("bg", "background-color-transition", json!({"delay":50}))]).unwrap();
        assert_eq!(timing(&r), (50., 200.));
        assert!(
            r.apply_layer_edits([LayerEdit::paint("bg", "background-color-transition", json!({"duration":-1}))])
                .is_err()
        );
        assert_eq!(timing(&r), (50., 200.));
        r.apply_layer_edits([LayerEdit::paint("bg", "background-color-transition", json!(null))]).unwrap();
        assert_eq!(timing(&r), (100., 200.));
        assert!(r.style.layers[0].paint_transition("background-color").is_none());
        r.render().unwrap();
        r.apply_layer_edits([LayerEdit::paint("bg", "background-color", json!("white"))]).unwrap();
        let mut pixel = |ms| r.render_frame_ms(0, Some(ms), 0.).unwrap().0[0];
        assert_eq!(pixel(0.), 0);
        assert_eq!(pixel(100.), 0);
        assert_eq!(pixel(200.), 128);
        assert_eq!(pixel(300.), 255);
    }

    #[test]
    fn background_color_transition_interpolates_and_settles() {
        let style = json!({
            "version": 8,
            "sources": {},
            "layers": [{
                "id": "background",
                "type": "background",
                "paint": {
                    "background-color-transition": {"duration": 1000},
                    "background-color": "red"
                }
            }]
        });
        let view = View {
            center: [0., 0.],
            zoom: 0.,
            bearing: 0.,
            width: 4,
            height: 4,
            pixel_ratio: 1.,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        assert_eq!(&r.render().unwrap()[..4], &[255, 0, 0, 255]);
        r.apply_layer_edits([LayerEdit::Paint {
            id: "background",
            property: "background-color",
            value: json!("white"),
        }])
        .unwrap();
        let (f0, p0) = r.render_frame_ms(0, Some(0.0), 0.0).unwrap();
        assert!(p0, "expected transition pending at t=0");
        assert_eq!(&f0[..4], &[255, 0, 0, 255]);
        // At 25% elapsed, easeCubicInOut(0.25) = 0.0625 -> 255 * 0.0625 = 15.9375 (~16).
        let (f250, p250) = r.render_frame_ms(0, Some(250.0), 0.0).unwrap();
        assert!(p250, "expected transition pending at t=250");
        assert_eq!(&f250[..4], &[255, 16, 16, 255]);
        let (f500, p500) = r.render_frame_ms(0, Some(500.0), 0.0).unwrap();
        assert!(p500, "expected transition pending at t=500");
        assert_eq!(&f500[..4], &[255, 128, 128, 255]);
        let (f1000, p1000) = r.render_frame_ms(0, Some(1000.0), 0.0).unwrap();
        assert!(!p1000, "expected transition settled at t=1000");
        assert_eq!(&f1000[..4], &[255, 255, 255, 255]);
    }

    #[test]
    fn transition_delay_interruption_zero_duration_and_static_reset() {
        let style = json!({
            "version": 8,
            "transition": {"duration": 1000, "delay": 200},
            "sources": {},
            "layers": [{
                "id": "bg",
                "type": "background",
                "paint": {"background-color": "red"}
            }]
        });
        let view = View {
            center: [0., 0.],
            zoom: 0.,
            bearing: 0.,
            width: 4,
            height: 4,
            pixel_ratio: 1.,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        assert_eq!(&r.render().unwrap()[..4], &[255, 0, 0, 255]);

        // Delay holds the starting color until start + delay (t=200ms).
        r.apply_layer_edits([LayerEdit::Paint { id: "bg", property: "background-color", value: json!("white") }])
            .unwrap();
        let (f0, p0) = r.render_frame_ms(0, Some(0.0), 0.0).unwrap();
        assert!(p0);
        assert_eq!(&f0[..4], &[255, 0, 0, 255]);
        let (f150, p150) = r.render_frame_ms(0, Some(150.0), 0.0).unwrap();
        assert!(p150);
        assert_eq!(&f150[..4], &[255, 0, 0, 255]);
        // At t=700ms (500ms past delay): halfway between red and white.
        let (f700, p700) = r.render_frame_ms(0, Some(700.0), 0.0).unwrap();
        assert!(p700);
        assert_eq!(&f700[..4], &[255, 128, 128, 255]);

        // Interrupt mid-flight toward blue with delay 0, duration 1000: no visual jump at t=700ms.
        r.apply_layer_edits([
            LayerEdit::Paint {
                id: "bg",
                property: "background-color-transition",
                value: json!({"duration": 1000, "delay": 0}),
            },
            LayerEdit::Paint { id: "bg", property: "background-color", value: json!("blue") },
        ])
        .unwrap();
        let (fi0, pi0) = r.render_frame_ms(0, Some(700.0), 0.0).unwrap();
        assert!(pi0);
        assert_eq!(&fi0[..4], &[255, 128, 128, 255]);
        // Halfway between (255,128,128) and (0,0,255) -> (128, 64, 191/192).
        let (fi500, pi500) = r.render_frame_ms(0, Some(1200.0), 0.0).unwrap();
        assert!(pi500);
        assert!(
            (fi500[0] as i32 - 128).abs() <= 1
                && (fi500[1] as i32 - 64).abs() <= 1
                && (fi500[2] as i32 - 191).abs() <= 1
        );
        // Repeating the same timestamp is deterministic and does not advance.
        assert_eq!(r.render_frame_ms(0, Some(1200.0), 0.0).unwrap().0, fi500);

        // Static render() settles immediately.
        assert_eq!(&r.render().unwrap()[..4], &[0, 0, 255, 255]);
        assert!(!r.render_frame_ms(0, Some(1250.0), 0.0).unwrap().1);

        // Zero duration + zero delay snaps immediately with pending = false.
        r.apply_layer_edits([
            LayerEdit::Paint {
                id: "bg",
                property: "background-color-transition",
                value: json!({"duration": 0, "delay": 0}),
            },
            LayerEdit::Paint { id: "bg", property: "background-color", value: json!("lime") },
        ])
        .unwrap();
        let (snap, pending) = r.render_frame_ms(0, Some(1300.0), 0.0).unwrap();
        assert!(!pending);
        assert_eq!(&snap[..4], &[0, 255, 0, 255]);
    }

    const VIEW: View =
        View { center: [0., 0.], zoom: 0., bearing: 0., width: 4, height: 4, pixel_ratio: 1., margin: 0, tiled: false };

    /// The first pixel and whether another frame is due.
    fn frame(r: &mut Renderer, now_ms: f64) -> ([u8; 4], bool) {
        let (rgba, pending) = r.render_frame_ms(0, Some(now_ms), 0.0).unwrap();
        (rgba[..4].try_into().unwrap(), pending)
    }

    fn background(color: serde_json::Value) -> serde_json::Value {
        json!({
            "version": 8, "transition": {"duration": 1000}, "sources": {},
            "layers": [{"id": "bg", "type": "background", "paint": {"background-color": color}}]
        })
    }

    #[test]
    fn style_replacement_transitions_matching_layers() {
        let red = background(json!("red"));
        let mut white = background(json!("white"));
        // Another layer comes first, so the index of `bg` changes too.
        white["sources"]["v"] = json!({"type": "vector", "tiles": ["/{z}/{x}/{y}"]});
        white["layers"].as_array_mut().unwrap().insert(0, json!({"id": "below", "type": "background"}));
        let mut r = Renderer::new(&red.to_string(), VIEW).unwrap();
        assert_eq!(frame(&mut r, 0.0), ([255, 0, 0, 255], false));
        r.set_style(&white.to_string()).unwrap();
        assert_eq!(frame(&mut r, 0.0), ([255, 0, 0, 255], true));
        assert_eq!(frame(&mut r, 500.0), ([255, 128, 128, 255], true));

        // An unrelated replacement leaves the running transition alone.
        white["layers"].as_array_mut().unwrap().remove(0);
        r.set_style(&white.to_string()).unwrap();
        assert_eq!(frame(&mut r, 500.0), ([255, 128, 128, 255], true));
        assert_eq!(frame(&mut r, 1000.0), ([255; 4], false));

        // A layer with a new identity starts with its declared paint.
        let mut renamed = red.clone();
        renamed["layers"][0]["id"] = json!("other");
        r.set_style(&renamed.to_string()).unwrap();
        assert_eq!(frame(&mut r, 1000.0), ([255, 0, 0, 255], false));

        // So does any style after a frame without a clock, including edits not drawn yet.
        r.render().unwrap();
        r.set_paint_property("other", "background-color", json!("lime")).unwrap();
        r.set_style(&background(json!("blue")).to_string()).unwrap();
        assert_eq!(frame(&mut r, 1000.0), ([0, 0, 255, 255], false));
    }

    #[test]
    fn global_state_changes_transition_from_the_previous_overrides() {
        let mut style = background(json!(["global-state", "color"]));
        style["state"] = json!({"color": {"default": "red"}, "unused": {"default": 0}});
        let mut r = Renderer::new(&style.to_string(), VIEW).unwrap();
        // Overrides set before the first frame are not a visible change.
        r.set_global_state_json(Some(r#"{"color":"red","unused":1}"#)).unwrap();
        assert_eq!(frame(&mut r, 0.0), ([255, 0, 0, 255], false));
        r.set_global_state_json(Some(r#"{"color":"red","unused":2}"#)).unwrap();
        assert_eq!(frame(&mut r, 0.0), ([255, 0, 0, 255], false));

        r.set_global_state_json(Some(r#"{"color":"white"}"#)).unwrap();
        assert_eq!(frame(&mut r, 0.0), ([255, 0, 0, 255], true));
        assert_eq!(frame(&mut r, 500.0), ([255, 128, 128, 255], true));

        // Changing the state again continues from the color on screen.
        r.set_global_state_json(Some(r#"{"color":"blue"}"#)).unwrap();
        assert_eq!(frame(&mut r, 500.0), ([255, 128, 128, 255], true));
        let (middle, pending) = frame(&mut r, 1000.0);
        assert!(pending && middle[0].abs_diff(128) <= 1 && middle[1].abs_diff(64) <= 1 && middle[2].abs_diff(191) <= 1);

        // A style replacement keeps it running.
        style["name"] = json!("renamed");
        r.set_style(&style.to_string()).unwrap();
        assert_eq!(frame(&mut r, 1000.0), (middle, true));
        assert_eq!(frame(&mut r, 1500.0), ([0, 0, 255, 255], false));

        // Restoring the default animates back. A static render settles.
        r.set_global_state(None);
        assert_eq!(frame(&mut r, 1500.0), ([0, 0, 255, 255], true));
        assert_eq!(&r.render().unwrap()[..4], &[255, 0, 0, 255]);
        assert_eq!(frame(&mut r, 1600.0), ([255, 0, 0, 255], false));
    }

    #[test]
    fn state_changes_keep_the_start_of_a_paint_transition() {
        let mut style = background(json!(["global-state", "color"]));
        style["state"] = json!({"color": {"default": "red"}});
        let mut r = Renderer::new(&style.to_string(), VIEW).unwrap();
        frame(&mut r, 0.0);
        r.set_paint_property("bg", "background-color", json!("white")).unwrap();
        assert_eq!(frame(&mut r, 0.0), ([255, 0, 0, 255], true));
        r.set_global_state_json(Some(r#"{"color":"blue"}"#)).unwrap();
        assert_eq!(frame(&mut r, 500.0), ([255, 128, 128, 255], true));
    }

    #[test]
    fn state_default_edits_transition_unless_overridden() {
        let mut style = background(json!(["global-state", "color"]));
        style["state"] = json!({"color": {"default": "red"}});
        let edit = |color: &str| LayerEdit::set_state_default("color", json!(color));
        let mut r = Renderer::new(&style.to_string(), VIEW).unwrap();
        frame(&mut r, 0.0);
        r.apply_layer_edits([edit("white")]).unwrap();
        assert_eq!(frame(&mut r, 0.0), ([255, 0, 0, 255], true));
        assert_eq!(frame(&mut r, 500.0), ([255, 128, 128, 255], true));
        assert_eq!(frame(&mut r, 1000.0), ([255; 4], false));
        r.set_global_state_json(Some(r#"{"color":"white"}"#)).unwrap();
        r.apply_layer_edits([edit("blue")]).unwrap();
        assert_eq!(frame(&mut r, 1000.0), ([255; 4], false));
    }

    const GLOBE: View = View { width: 64, height: 64, ..VIEW };

    fn globe(sky: serde_json::Value, polar: f64) -> serde_json::Value {
        let mut style = json!({
            "version": 8, "transition": {"duration": 1000}, "sources": {}, "projection": {"type": "globe"},
            "state": {"blend": {"default": 0.2}},
            "sky": sky, "light": {"anchor": "viewport", "position": [1.5, 90, polar]},
            "layers": [{"id": "bg", "type": "background", "paint": {"background-color": "#123"}}]
        });
        if style["sky"].is_null() {
            style.as_object_mut().unwrap().remove("sky");
        }
        style
    }

    fn still(style: &serde_json::Value) -> Vec<u8> {
        Renderer::new(&style.to_string(), GLOBE).unwrap().render().unwrap()
    }

    /// Draw at 0 and halfway, then settle.
    fn sky_frames(r: &mut Renderer, start: f64) -> [Vec<u8>; 3] {
        [(0.0, true), (500.0, true), (1000.0, false)].map(|(t, pending)| {
            let (rgba, more) = r.render_frame_ms(0, Some(start + t), 0.0).unwrap();
            assert_eq!(more, pending, "{start} + {t}");
            rgba
        })
    }

    #[test]
    fn atmosphere_blend_and_sun_transition_with_the_style() {
        let blend = |v: f64| json!({"atmosphere-blend": v});
        let cases = [
            // from, halfway, to
            (globe(blend(0.2), 180.), globe(blend(0.6), 180.), globe(blend(1.0), 180.)),
            (globe(blend(1.0), 100.), globe(blend(1.0), 140.), globe(blend(1.0), 180.)),
            (globe(json!(null), 180.), globe(blend(0.5), 180.), globe(blend(1.0), 180.)),
            (globe(blend(1.0), 180.), globe(blend(0.5), 180.), globe(json!(null), 180.)),
        ];
        for (i, (from, middle, to)) in cases.iter().enumerate() {
            assert!(still(from) != still(to), "{i}");
            let mut r = Renderer::new(&from.to_string(), GLOBE).unwrap();
            assert!(r.render_frame_ms(0, Some(0.0), 0.0).unwrap() == (still(from), false), "{i}");
            r.set_style(&to.to_string()).unwrap();
            assert!(sky_frames(&mut r, 0.0) == [still(from), still(middle), still(to)], "{i}");
            assert!(r.paint_transitions.departing_atmosphere().is_none());
        }
    }

    #[test]
    fn atmosphere_transitions_follow_state_and_their_own_timing() {
        let sky = json!({"atmosphere-blend": ["global-state", "blend"]});
        let mut style = globe(sky, 180.);
        let mut r = Renderer::new(&style.to_string(), GLOBE).unwrap();
        r.render_frame_ms(0, Some(0.0), 0.0).unwrap();
        let at = |v: f64| still(&globe(json!({"atmosphere-blend": v}), 180.));
        assert!(at(0.2) != at(0.6) && at(0.6) != at(1.0));
        r.set_global_state_json(Some(r#"{"blend":1.0}"#)).unwrap();
        assert!(sky_frames(&mut r, 0.0) == [at(0.2), at(0.6), at(1.0)]);
        r.set_global_state(None);
        assert!(sky_frames(&mut r, 1000.0) == [at(1.0), at(0.6), at(0.2)]);
        r.apply_layer_edits([LayerEdit::set_state_default("blend", 1.0)]).unwrap();
        assert!(sky_frames(&mut r, 2000.0) == [at(0.2), at(0.6), at(1.0)]);

        style["sky"] = json!({"atmosphere-blend": 0.2, "atmosphere-blend-transition": {"duration": 0}});
        r.set_style(&style.to_string()).unwrap();
        assert!(r.render_frame_ms(0, Some(3000.0), 0.0).unwrap() == (at(0.2), false));
    }
}
