//! Deterministic paint property transitions driven by explicit frame timestamps.
use crate::expression::{self as ex, PropertyValue, Value, style::Paint};
use crate::hash::{HashMap, HashSet};
use serde_json::Value as J;

/// Resolved transition timing in milliseconds (MapLibre spec default: 300 ms duration, 0 ms delay).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransitionTiming {
    pub duration: f64,
    pub delay: f64,
}

impl Default for TransitionTiming {
    fn default() -> Self {
        Self { duration: 300.0, delay: 0.0 }
    }
}

impl TransitionTiming {
    pub fn from_root(value: Option<&J>) -> Self {
        let mut timing = Self::default();
        if let Some(partial) = value.and_then(PartialTransition::parse) {
            timing = partial.resolve(timing);
        }
        timing
    }
}

/// Optional per-property `<paint>-transition` override (`{ duration?, delay? }`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PartialTransition {
    pub duration: Option<f64>,
    pub delay: Option<f64>,
}

impl PartialTransition {
    pub fn parse(value: &J) -> Option<Self> {
        let obj = value.as_object()?;
        let field = |name: &str| obj.get(name).and_then(J::as_f64).filter(|v| v.is_finite() && *v >= 0.0);
        Some(Self { duration: field("duration"), delay: field("delay") })
    }

    pub fn resolve(self, base: TransitionTiming) -> TransitionTiming {
        TransitionTiming { duration: self.duration.unwrap_or(base.duration), delay: self.delay.unwrap_or(base.delay) }
    }
}

/// Whether a paint property supports linear interpolation across timed transitions.
pub fn is_transitionable(key: Paint) -> bool {
    !matches!(
        key,
        Paint::BackgroundPattern
            | Paint::FillAntialias
            | Paint::FillLayerBlend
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

#[derive(Clone)]
enum FromValue {
    Prop(PropertyValue),
    Unset,
    Chained { prev: Box<ActiveTransition>, target: PropertyValue, frozen_ms: Option<f64> },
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
    pub(crate) fn involves_unset(&self) -> bool {
        self.target_unset || matches!(self.from, FromValue::Unset)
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

    fn eval_from(&self, now_ms: f64, eval: &impl Fn(&PropertyValue) -> Value) -> Value {
        match &self.from {
            FromValue::Prop(prop) => eval(prop),
            FromValue::Unset => Value::Null,
            FromValue::Chained { prev, target, frozen_ms } => prev.evaluate(frozen_ms.unwrap_or(now_ms), target, eval),
        }
    }

    pub(crate) fn evaluate(&self, now_ms: f64, to: &PropertyValue, eval: &impl Fn(&PropertyValue) -> Value) -> Value {
        if self.involves_unset() {
            return if self.is_complete(now_ms) { eval(to) } else { Value::Null };
        }
        let t = self.fraction(now_ms);
        if t >= 1.0 {
            return eval(to);
        }
        if t <= 0.0 {
            return self.eval_from(now_ms, eval);
        }
        let from = self.eval_from(now_ms, eval);
        let target = eval(to);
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

/// Active per-layer paint transitions managed by `Renderer`.
#[derive(Default)]
pub(crate) struct PaintTransitions {
    active: HashMap<(usize, Paint), ActiveTransition>,
    layers: HashSet<usize>,
    now_ms: f64,
}

impl PaintTransitions {
    pub(crate) fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    pub(crate) fn now_ms(&self) -> f64 {
        self.now_ms
    }

    pub(crate) fn clear(&mut self) {
        self.active.clear();
        self.layers.clear();
    }

    pub(crate) fn remove_layers(&mut self, removed: &HashSet<usize>) {
        if removed.iter().any(|i| self.layers.contains(i)) {
            self.active.retain(|(i, _), _| !removed.contains(i));
            self.rebuild_layers();
        }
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
        old_prop: Option<PropertyValue>,
        target_unset: bool,
        timing: TransitionTiming,
    ) {
        if timing.duration <= 0.0 && timing.delay <= 0.0 {
            if self.active.remove(&(layer_index, key)).is_some() {
                self.rebuild_layers();
            }
            return;
        }
        let from = match (self.active.remove(&(layer_index, key)), old_prop) {
            (Some(prev), Some(prop)) if !prev.involves_unset() => {
                FromValue::Chained { prev: Box::new(prev), target: prop, frozen_ms: None }
            }
            (Some(prev), _) if prev.involves_unset() => FromValue::Unset,
            (_, Some(prop)) => FromValue::Prop(prop),
            (_, None) => FromValue::Unset,
        };
        self.active.insert(
            (layer_index, key),
            ActiveTransition { from, target_unset, duration: timing.duration, delay: timing.delay, start_ms: None },
        );
        self.layers.insert(layer_index);
    }

    /// Anchor unstarted transitions to `now_ms` and drop any transitions that have settled.
    pub(crate) fn advance(&mut self, now_ms: f64) {
        self.now_ms = now_ms;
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

#[cfg(test)]
mod tests {
    use crate::{LayerEdit, Renderer, View};
    use serde_json::json;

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
}
