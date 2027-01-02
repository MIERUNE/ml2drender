//! Optional animation between successive placements of a single camera.
//! Placement still decides collisions independently of fading symbols.
use super::{
    layout::SymbolBucket,
    placement::{CollisionDebug, InstancePlacement, QueryBoxes},
};
use crate::{
    hash::{FxHasher, HashMap},
    render::EXTENT,
    tile::Transform,
};
use std::{
    hash::{Hash, Hasher},
    rc::Rc,
};

#[derive(Clone)]
struct Label {
    bucket: Rc<SymbolBucket>,
    index: usize,
    placement: InstancePlacement,
    target: [bool; 2],
}

impl Label {
    // Advance toward the previous target before reversing direction. A frame
    // delayed by resource loads must not skip a newly discovered transition.
    fn advance(&mut self, elapsed: f32) {
        let mut opacity = self.placement.fade.unwrap_or([1.; 2]);
        advance_opacity(&mut opacity, self.target, elapsed);
        self.placement.fade = Some(opacity);
    }

    // Keep the current buckets in place for query boxes. Append one draw row
    // per retained bucket, even when several old labels share it.
    fn retain(&self, buckets: &mut Buckets, rows: &mut Placements, indices: &mut HashMap<*const SymbolBucket, usize>) {
        let i = *indices.entry(Rc::as_ptr(&self.bucket)).or_insert_with(|| {
            buckets.push(Rc::clone(&self.bucket));
            rows.push(vec![InstancePlacement::default(); self.bucket.instances.len()]);
            rows.len() - 1
        });
        rows[i][self.index] = self.placement.clone();
    }
}

fn advance_opacity(opacity: &mut [f32; 2], target: [bool; 2], elapsed: f32) {
    for (a, visible) in opacity.iter_mut().zip(target) {
        *a = (*a + if visible { elapsed } else { -elapsed }).clamp(0., 1.);
    }
}

// Compare anchors in the same grid even across a change of source zoom.
// Include the world copy and label content to avoid inheriting unrelated fades.
fn key(bucket: &SymbolBucket, index: usize, scale: f64) -> (i64, i64, u64) {
    let inst = &bucket.instances[index];
    let tile = bucket.tile.canonical;
    let size = scale / (1u64 << tile.z) as f64;
    let x = (tile.x as f64 + inst.anchor[0] / EXTENT) * size + bucket.tile.wrap as f64 * scale;
    let y = (tile.y as f64 + inst.anchor[1] / EXTENT) * size;
    let mut hash = FxHasher::default();
    let feature = &bucket.features[inst.feature];
    if (inst.text.iter().any(Option::is_some) || inst.vertical_text.is_some())
        && let Some(text_hash) = feature.text_hash()
    {
        text_hash.hash(&mut hash);
    }
    if inst.icon.or(inst.vertical_icon).is_some() {
        feature.icon_hash().hash(&mut hash);
    }
    (x.round() as i64, y.round() as i64, hash.finish())
}

// Time is measured in fade durations. GL JS Placement::stillRecent keeps
// the last placement for one duration while zoom changes. Use the same
// cadence for fade targets, while still computing current collision boxes.
#[derive(Clone)]
struct ZoomPlacement {
    time: f64,
    zoom: f64,
    center: [f64; 2],
}

impl ZoomPlacement {
    fn near(&self, t: &Transform) -> bool {
        // A simultaneous pan to a different screen needs fresh labels.
        (self.center[0] * t.world_size - t.center[0]).abs() < t.width
            && (self.center[1] * t.world_size - t.center[1]).abs() < t.height
    }
}

// Placement::zoomAdjustment shortens overlapping fades on zoom-out.
fn zoom_adjustment(from: f64, to: f64) -> f32 {
    ((from - to) / 1.5).clamp(0., 1.) as f32
}

#[derive(Default)]
pub struct Fades {
    last: Option<(f64, f64)>,
    zoom_commit: Option<ZoomPlacement>,
    groups: HashMap<usize, Vec<Label>>,
    pub pending: bool,
    // Arm after a complete frame. Only copy pixels if the next frame still
    // needs animation and the camera and resources have stayed unchanged.
    pub stationary: bool,
    // Consecutive previews with only PBFs outstanding can share pixels
    // below the first symbol layer. Placement still changes on every delivery.
    pub waiting_for_glyphs: bool,
    pub placed: Option<Placed>,
}

type Buckets = Vec<Rc<SymbolBucket>>;
type Placements = Vec<Vec<InstancePlacement>>;
type DebugPlacements = Vec<Vec<Option<CollisionDebug>>>;

// One row per layout group, before fade processing appends outgoing labels.
// Indices refer to the immutable compiled style, not a particular frame.
#[derive(Clone, Default)]
pub struct Placed {
    pub layers: Vec<(usize, Buckets)>,
    pub leaders: Vec<Option<usize>>,
    /// Shared with what the renderer remembers of its last placement.
    pub placements: Rc<Vec<Placements>>,
    pub debug: Vec<DebugPlacements>,
    /// Current placement only, shared across stationary fade frames.
    pub queries: Option<Rc<Vec<Vec<QueryBoxes>>>>,
    /// Of the current placement only, without outgoing labels.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) shown: Rc<Vec<super::placement::Shown>>,
}

fn compatible_symbol_layout(
    old: &crate::style::Layer,
    new: &crate::style::Layer,
    ctx: &crate::expression::EvalContext,
) -> bool {
    use crate::expression::style::Layout as K;
    const DRAW_LAYOUT_KEYS: [K; 8] = [
        K::SymbolPlacement,
        K::TextRotationAlignment,
        K::IconRotationAlignment,
        K::TextPitchAlignment,
        K::IconPitchAlignment,
        K::IconTextFit,
        K::TextKeepUpright,
        K::IconKeepUpright,
    ];
    DRAW_LAYOUT_KEYS.iter().all(|&key| old.layout(key).evaluate(ctx).structural_eq(&new.layout(key).evaluate(ctx)))
        && ["text-variable-anchor", "text-variable-anchor-offset"]
            .iter()
            .all(|&key| old.layout_properties().is_set(key) == new.layout_properties().is_set(key))
}

impl Fades {
    /// Cancellation invalidates stationary placement along with the pixels.
    /// Only the cross-frame history needs to survive a partial draw.
    pub(crate) fn history(&self) -> Self {
        Self {
            last: self.last,
            zoom_commit: self.zoom_commit.clone(),
            groups: self.groups.clone(),
            pending: self.pending,
            ..Default::default()
        }
    }

    pub(crate) fn has_history(&self) -> bool {
        self.pending || self.waiting_for_glyphs || !self.groups.is_empty()
    }

    /// Whether the last frame drew labels of a layout group, including outgoing ones.
    pub(crate) fn has_labels(&self, group: usize) -> bool {
        self.groups.get(&group).is_some_and(|labels| !labels.is_empty())
    }

    pub fn invalidate_frame(&mut self) {
        self.stationary = false;
        self.waiting_for_glyphs = false;
        self.placed = None;
    }

    /// Follow compatible symbol layers kept by a replacement style while retiring cached
    /// placements and query boxes. Layers whose source changed kind or whose
    /// draw-time layout interpretation changed drop their history cleanly.
    pub(crate) fn remap(
        &mut self,
        old: &crate::style::Style,
        new: &crate::style::Style,
        layers: &HashMap<usize, usize>,
        retained_sources: &crate::hash::HashSet<&str>,
        ctx: &crate::expression::EvalContext,
    ) {
        self.invalidate_frame();
        self.zoom_commit = None;
        let mut group_map: HashMap<usize, Option<usize>> = HashMap::default();
        for &(old_idx, old_group) in &old.symbols {
            let Some(&new_idx) = layers.get(&old_idx) else {
                continue;
            };
            let old_layer = &old.layers[old_idx];
            let new_layer = &new.layers[new_idx];
            let compatible = new_layer.source().is_some_and(|s| retained_sources.contains(s))
                && compatible_symbol_layout(old_layer, new_layer, ctx);
            if !compatible {
                group_map.insert(old_group, None);
                continue;
            }
            let new_group = new_layer.layout_zoom_group_index();
            group_map
                .entry(old_group)
                .and_modify(|mapped| {
                    if *mapped != Some(new_group) {
                        *mapped = None;
                    }
                })
                .or_insert(Some(new_group));
        }
        let mut remapped: HashMap<usize, Vec<Label>> = HashMap::default();
        for (old_group, labels) in std::mem::take(&mut self.groups) {
            if let Some(Some(new_group)) = group_map.get(&old_group) {
                remapped.entry(*new_group).or_default().extend(labels);
            }
        }
        self.groups = remapped;
        self.pending = self
            .groups
            .values()
            .any(|labels| labels.iter().any(|l| l.placement.fade != Some(l.target.map(|v| u8::from(v) as f32))));
    }

    /// A retained repaint skips placement. Like a full draw at the same zoom,
    /// it ends the moving placement interval even if the clock hasn't advanced.
    pub(crate) fn reuse_settled_placement(&mut self, time: f64, zoom: f64) {
        debug_assert!(!self.pending);
        self.last = Some((time, zoom));
        self.zoom_commit = None;
    }

    pub fn update(
        &mut self,
        time: f64,
        t: &Transform,
        style: &crate::style::Style,
        placed: &mut Placed,
        preview: bool,
    ) {
        let Placed { layers, leaders, placements, debug, .. } = placed;
        let zoom = t.zoom;
        let previous = self.last.replace((time, zoom));
        let (last, last_zoom) = previous.unwrap_or((time, zoom));
        let elapsed = (time - last).clamp(0., 1.) as f32;
        // Incomplete placements must not delay the next glyph or tile delivery.
        let moving = !preview && zoom != last_zoom;
        let commit = self.zoom_commit.as_ref().filter(|c| !preview && c.near(t));
        let hold = moving && commit.is_some_and(|c| time - c.time < 1.);
        // Hidden layers start leaving immediately, so charge them only the
        // distance since the last frame instead of the whole placement interval.
        let hidden_adjustment = if commit.is_some() && elapsed < 1. { zoom_adjustment(last_zoom, zoom) } else { 0. };
        // On the first stationary redraw the deferred targets were already
        // known on the preceding frame. Advance those targets for the time
        // spent stopped, even if the host suspended its animation clock.
        // Cache invalidation clears `stationary` but must not change the fade clock.
        let stopped = !moving && self.pending && commit.is_some_and(|c| last > c.time || c.zoom != zoom);
        let adjustment =
            commit.filter(|_| stopped || (moving && elapsed < 1.)).map_or(0., |c| zoom_adjustment(c.zoom, zoom));
        if !hold {
            self.zoom_commit = moving.then(|| ZoomPlacement { time, zoom, center: t.center.map(|v| v / t.world_size) });
        }
        let scale = 512. * zoom.floor().exp2();
        self.pending = false;
        // A layer crossing minzoom/maxzoom still needs its old buckets to fade out.
        let visible_groups = layers.len();
        for &(index, group) in &style.symbols {
            if leaders[group].is_none() && self.has_labels(group) {
                leaders[group] = Some(layers.len());
                layers.push((index, Vec::new()));
                Rc::make_mut(placements).push(Vec::new());
                if !debug.is_empty() {
                    debug.push(Vec::new());
                }
            }
        }
        let placements = Rc::make_mut(placements);
        for (i, ((layer, buckets), rows)) in layers.iter_mut().zip(placements).enumerate() {
            let group = style.layers[*layer].layout_zoom_group_index();
            // Batch anchors are in the current view's CSS pixels. Keeping a
            // previous bucket for a fade would leave labels behind on a pan.
            if buckets.first().is_some_and(|bucket| bucket.screen_points) {
                self.groups.remove(&group);
                continue;
            }
            let history = self.groups.entry(group).or_default();
            // The same visible instances in the same order also match in FIFO
            // order for duplicate keys. Verify the entire group before mutating
            // history so a late mismatch can still use anchor matching.
            let mut prior = history.iter();
            let unchanged = !history.is_empty()
                && buckets.iter().zip(rows.iter()).all(|(bucket, row)| {
                    row.iter().enumerate().all(|(index, p)| {
                        (!p.text && !p.icon)
                            || prior.next().is_some_and(|label| {
                                label.target == [p.text, p.icon]
                                    && label.target == [label.placement.text, label.placement.icon]
                                    && ((Rc::ptr_eq(bucket, &label.bucket) && index == label.index)
                                        || (hold
                                            && bucket.tile.canonical.z != label.bucket.tile.canonical.z
                                            && key(bucket, index, scale) == key(&label.bucket, label.index, scale)))
                            })
                    })
                })
                && prior.len() == 0;
            if unchanged {
                // Hold fade targets, not the quantized anchors of a coarser tile.
                let visible = buckets.iter().zip(rows.iter_mut()).flat_map(|(bucket, row)| {
                    row.iter_mut()
                        .enumerate()
                        .filter(|(_, p)| p.text || p.icon)
                        .map(move |(index, p)| (bucket, index, p))
                });
                for (label, (bucket, index, p)) in history.iter_mut().zip(visible) {
                    if !Rc::ptr_eq(bucket, &label.bucket) {
                        label.bucket = Rc::clone(bucket);
                        label.index = index;
                    }
                    label.advance(elapsed);
                    p.fade = label.placement.fade;
                    self.pending |= p.fade != Some(label.target.map(|v| u8::from(v) as f32));
                    label.placement = p.clone();
                }
                continue;
            }
            if hold && i < visible_groups {
                self.pending |= !history.is_empty() || rows.iter().flatten().any(|p| p.text || p.icon);
                let mut indices = HashMap::default();
                for row in &mut *rows {
                    row.fill(InstancePlacement::default());
                }
                for label in &mut *history {
                    label.advance(elapsed);
                    label.retain(buckets, rows, &mut indices);
                }
                continue;
            }
            let (before, after) = if i >= visible_groups {
                (elapsed, hidden_adjustment)
            } else if stopped {
                (0., elapsed + adjustment)
            } else {
                (elapsed, adjustment)
            };
            let mut old = HashMap::default();
            for mut label in history.drain(..).rev() {
                label.advance(before);
                old.entry(key(&label.bucket, label.index, scale)).or_insert_with(Vec::new).push(label);
            }
            for (bucket, row) in buckets.iter().zip(rows.iter_mut()) {
                for (index, p) in row.iter_mut().enumerate() {
                    if !p.text && !p.icon {
                        continue;
                    }
                    let target = [p.text, p.icon];
                    let prior = old.get_mut(&key(bucket, index, scale)).and_then(Vec::pop);
                    let mut opacity = prior.as_ref().and_then(|l| l.placement.fade).unwrap_or_else(|| {
                        if previous.is_none() { target.map(|v| u8::from(v) as f32) } else { [0.; 2] }
                    });
                    advance_opacity(&mut opacity, target, after);
                    self.pending |= opacity != target.map(|v| u8::from(v) as f32);
                    if !p.text
                        && opacity[0] > 0.
                        && let Some(label) = prior
                    {
                        p.variable = label.placement.variable;
                        p.orientation = label.placement.orientation;
                    }
                    p.text |= opacity[0] > 0.;
                    p.outgoing = target.map(|visible| !visible);
                    p.icon |= opacity[1] > 0.;
                    p.fade = Some(opacity);
                    history.push(Label { bucket: Rc::clone(bucket), index, placement: p.clone(), target });
                }
            }
            // Outgoing labels retain their previous anchor and orientation.
            let mut indices = HashMap::default();
            for mut label in old.into_values().flatten() {
                label.target = [false; 2];
                label.advance(after);
                let [text, icon] = label.placement.fade.unwrap();
                if text == 0. && icon == 0. {
                    continue;
                }
                self.pending = true;
                label.placement.outgoing = [true; 2];
                label.retain(buckets, rows, &mut indices);
                history.push(label);
            }
        }
    }
}
