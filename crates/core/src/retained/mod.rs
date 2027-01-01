//! Retained frames, partial redraws and invalidation.
//!
//! Full invalidation drops the prepared base, settled pixels and symbol placement.
//! Glyph arrivals preserve the base. Bounded edits redraw both the old and new extents.
//! Tile storage, cross-tile fade history and output buffer capacity have independent lifetimes.

mod dirty;
mod repaint;
mod scroll;

use crate::{
    Change, FeatureStateKey, HashMap, LayerType, MAX_DIRTY_CHANGES, RasterFades, Rc, Renderer, TileId, Transform,
    query, render, symbol,
};

// Pixels below a trailing run of symbols. Never use these as a complete
// RetainedFrame: the symbols still need global placement and fresh drawing.
pub(crate) struct PanBackground {
    pub(crate) pan_hits: Option<Box<query::deferred::PanHits>>,
    pub(crate) stop: usize,
    pub(crate) pixels: Vec<[u8; 4]>,
    // A second view change before drawing must discard the pending shift.
    pub(crate) pending: Option<Scroll>,
    // Vector tiles delivered since the pixels were drawn, by source.
    pub(crate) arrived: Vec<(String, TileId)>,
    // The snapped camera of these pixels while the map rests at its exact center.
    // The next pan on the same pixel grid goes on from here.
    pub(crate) resting: Option<Transform>,
}

// Physical pixels to repaint at each edge, including paint from tiles that
// were visible in only one of the two views.
pub(crate) struct Scroll {
    delta: (isize, isize),
    edges: [usize; 4],
}

impl Scroll {
    pub(crate) fn new((x, y): (isize, isize)) -> Self {
        Self {
            delta: (x, y),
            edges: [x.max(0) as usize, y.max(0) as usize, (-x).max(0) as usize, (-y).max(0) as usize],
        }
    }

    /// Move the overlap in place. The four edge strips stay disjoint so
    /// translucent corners are painted exactly once.
    pub(crate) fn apply(self, pixels: &mut [[u8; 4]], w: usize, h: usize) -> Vec<[usize; 4]> {
        let (sx, sy) = self.delta;
        let [left, top, right, bottom] = self.edges;
        let copy_w = w - left - right;
        // Each inset already includes the exposed part of the shift.
        let mut copy_row = |y: usize| {
            let dst = y * w + left;
            let src = (y as isize - sy) as usize * w + (left as isize - sx) as usize;
            pixels.copy_within(src..src + copy_w, dst);
        };
        let rows = top..h - bottom;
        if sy > 0 {
            rows.rev().for_each(&mut copy_row);
        } else {
            rows.for_each(&mut copy_row);
        }
        let mut rects = Vec::with_capacity(4);
        if top > 0 {
            rects.push([0, 0, w, top]);
        }
        if bottom > 0 {
            rects.push([0, h - bottom, w, h]);
        }
        if left > 0 {
            rects.push([0, top, left, h - bottom]);
        }
        if right > 0 {
            rects.push([w - right, top, w, h - bottom]);
        }
        rects
    }
}

/// Patch at most this many rows of a layer's picking index per frame. GeoJSON tiles overlap, so a
/// feature near a corner has four rows. This leaves room for [`MAX_DIRTY_CHANGES`] of them.
const MAX_QUERY_ROWS: usize = 128;

/// Rebuild a layer's picking index once this many rows differ from its shared base.
/// Every update evaluates all of them again.
pub(crate) const MAX_QUERY_DELTA: usize = 256;

/// Lazy feature-state ID → `(tile_index, feature_index)` lookup over raw resolved tiles for one
/// `(source, source_layer, promote_id)` on a settled fixed-camera frame.
///
/// Kept completely separate from `query::LayerIndex` (which clips to picking bounds and omits
/// offscreen miter spikes, fill AA outlines, and hidden features). Built only on the first
/// `feature-state` lookup when a source layer has > 256 features across the current viewport.
struct TileFeatureIdIndex {
    mvt: HashMap<u64, Vec<(u16, u32)>>,
    strings: HashMap<String, Vec<(u16, u32)>>,
}

type TileIdIndexKey = (String, Option<String>, Option<String>);

/// Scope of query-layer invalidation for one edited source on a retained fixed-camera frame.
pub(crate) enum DirtyFeatures {
    /// Full layer index rebuild required (insert/remove/cross-tile move or more than MAX_QUERY_ROWS rows).
    All,
    /// Exact `(canonical_tile, feat_idx)` slots patched in place without shifting other indexes.
    Patched(Vec<(TileId, usize)>),
}

// Settled straight RGBA, ready to copy or scroll without another alpha conversion.
// Never allocated on renderers that do not perform interactive edits or do not retain buckets.
pub(crate) struct RetainedFrame {
    pub(crate) pan_hits: Option<Box<query::deferred::PanHits>>,
    pixels: Rc<Vec<[u8; 4]>>,
    w: usize,
    h: usize,
    placed: symbol::fade::Placed,
    /// Per-style-layer immutable query indexes from the previous frame (`queries_enabled` only).
    pub(crate) query_layers: Option<Vec<Option<std::sync::Arc<query::LayerIndex>>>>,
    /// Lazy per-source-layer ID lookup for O(1) `feature-state` dirty-rect bounds on large tiles.
    tile_id_indexes: HashMap<TileIdIndexKey, TileFeatureIdIndex>,
    /// Disjoint physical-pixel rectangles `[x0, y0, x1, y1]` waiting to be redrawn.
    /// `None` means the retained pixels already match the current state.
    pub(crate) dirty: Option<Vec<[usize; 4]>>,
    /// Shift already applied to the retained pixels since the last output.
    shift: [isize; 2],
    /// Edited sources and whether their tiles were patched in place (allowing O(1) delta query
    /// updates) or need a full per-layer query rebuild.
    pub(crate) dirty_sources: HashMap<String, DirtyFeatures>,
    /// Individual style layer indexes whose picking geometry changed (e.g. `feature-state`-driven
    /// `circle-radius`, `line-width` or `fill-pattern`), with matched `(tile, feat_idx)` pairs for
    /// O(1) delta query updates or `All` when exceeding the delta cap.
    dirty_query_layers: HashMap<usize, DirtyFeatures>,
    /// Conservative maximum physical-pixel paint padding observed per style layer across the
    /// retained full-frame render and any subsequent `feature-state` or GeoJSON edits
    /// (`f64::INFINITY` if unobserved or unbounded). Enables flat-Mercator dirty-region early
    /// culling for data-driven and `feature-state`-sized circle/line layers.
    pub(crate) layer_max_pad: Vec<f64>,
    /// Visible symbol style layers whose inline GeoJSON source was edited since the retained frame
    /// was drawn; rebuilt & re-placed selectively at render time with exact old/new screen dirty
    /// rectangles (and placement-diff rects for any colliding basemap symbol layers).
    pub(crate) dirty_symbol_layers: Vec<usize>,
    /// Hillshade and color-relief inputs. They depend only on the view and the DEM tiles. A pan
    /// clears them, and any other change to these drops this frame.
    pub(crate) dems: render::DemTiles,
}

impl RetainedFrame {
    /// Add hits built after the draw, by draw position.
    pub(crate) fn set_hits(&mut self, built: &[(usize, std::sync::Arc<query::LayerIndex>)]) {
        if let Some(layers) = &mut self.query_layers {
            for (i, layer) in built {
                layers[*i] = Some(std::sync::Arc::clone(layer));
            }
        }
    }

    /// A static draw can follow any animated draw without advancing either clock.
    /// Never let it reuse an intermediate symbol or raster opacity.
    pub(crate) fn fades_settled(symbols: Option<&symbol::fade::Fades>, rasters: Option<&RasterFades>) -> bool {
        !symbols.is_some_and(|f| f.pending) && !rasters.is_some_and(|rf| rf.pending)
    }

    #[cfg(test)]
    pub(crate) fn rgba(&self) -> &[u8] {
        self.pixels.as_flattened()
    }

    /// A frame whose pixels match the current state.
    pub(crate) fn settled(
        pixels: Rc<Vec<[u8; 4]>>,
        (w, h): (usize, usize),
        placed: symbol::fade::Placed,
        query_layers: Option<Vec<Option<std::sync::Arc<query::LayerIndex>>>>,
        layer_max_pad: Vec<f64>,
        dems: render::DemTiles,
    ) -> Box<Self> {
        Box::new(Self {
            pan_hits: None,
            pixels,
            w,
            h,
            placed,
            query_layers,
            tile_id_indexes: HashMap::default(),
            dirty: None,
            shift: [0, 0],
            dirty_sources: HashMap::default(),
            dirty_query_layers: HashMap::default(),
            layer_max_pad,
            dirty_symbol_layers: Vec::new(),
            dems,
        })
    }
}

/// Merge strictly overlapping physical-pixel rectangles `[x0, y0, x1, y1]`, as well as
/// edge-adjacent rectangles that share an exact X or Y span (never merging disjoint L-shaped
/// strips into their full bounding box).
pub(crate) fn coalesce_dirty_rects(rects: &mut Vec<[usize; 4]>) {
    let mut changed = true;
    while changed {
        changed = false;
        let mut i = 0;
        while i < rects.len() {
            let mut j = i + 1;
            while j < rects.len() {
                let a = rects[i];
                let b = rects[j];
                let overlaps = a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3];
                let shares_edge = (a[0] == b[0] && a[2] == b[2] && (a[1] == b[3] || b[1] == a[3]))
                    || (a[1] == b[1] && a[3] == b[3] && (a[0] == b[2] || b[0] == a[2]));
                if overlaps || shares_edge {
                    rects[i] = [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])];
                    rects.swap_remove(j);
                    changed = true;
                } else {
                    j += 1;
                }
            }
            i += 1;
        }
    }
}

fn bounding_rect(rects: &[[usize; 4]]) -> [usize; 4] {
    rects
        .iter()
        .fold([usize::MAX, usize::MAX, 0, 0], |a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])])
}

/// Merge the rectangles. Whether few and small enough remain to redraw only them in a `w` x `h` frame.
fn coalesce_within_budget(rects: &mut Vec<[usize; 4]>, w: usize, h: usize) -> bool {
    coalesce_dirty_rects(rects);
    let area: usize = rects.iter().map(|r| (r[2] - r[0]) * (r[3] - r[1])).sum();
    rects.len() <= MAX_DIRTY_CHANGES && area <= w * h / 2
}

impl DirtyFeatures {
    fn record<K: Eq + std::hash::Hash>(map: &mut HashMap<K, Self>, key: K, patched: Option<Vec<(TileId, usize)>>) {
        let change = patched.map_or(Self::All, Self::Patched);
        if let Some(existing) = map.get_mut(&key) {
            existing.include(&change);
        } else {
            let over_budget = matches!(&change, Self::Patched(slots) if slots.len() > MAX_QUERY_ROWS);
            map.insert(key, if over_budget { Self::All } else { change });
        }
    }

    /// A rebuild wins over any number of patches. Stop at the first slot over budget.
    fn include(&mut self, other: &Self) {
        let (Self::Patched(slots), Self::Patched(extra)) = (&mut *self, other) else {
            *self = Self::All;
            return;
        };
        for &slot in extra {
            if !slots.contains(&slot) {
                if slots.len() == MAX_QUERY_ROWS {
                    *self = Self::All;
                    return;
                }
                slots.push(slot);
            }
        }
    }

    /// Source edits apply to every layer. The layer's own edits are consumed once,
    /// so use their storage for the union and leave the shared source list intact.
    fn for_layer<'a>(source: Option<&'a Self>, layer: Option<&'a mut Self>) -> Option<&'a Self> {
        let Some(layer) = layer else { return source };
        if let Some(source) = source {
            layer.include(source);
        }
        Some(layer)
    }
}

impl Renderer {
    // Only a real edit opts a renderer into retaining future settled frames.
    // If even one change cannot be bounded, abandon the entire partial update.
    pub(crate) fn after_interactive_edit(&mut self, record: impl FnOnce(&mut Self) -> bool) {
        self.retained_policy.mark_interactive_edit();
        if self.kept.retained().is_none() || !record(self) {
            self.invalidate_frame();
        }
    }

    /// Apply an edit that changes something. `changed` lists the edited features if they are few
    /// enough to redraw on their own. A size that reads the state moves the painted extent, so
    /// both the old and the new one are recorded.
    pub(crate) fn edit_feature_states(
        &mut self,
        changed: Option<&[FeatureStateKey]>,
        edit: impl FnOnce(&mut render::FeatureStates),
    ) {
        self.settle_hits();
        if let Some(changed) = changed
            && self.has_feature_state_size_layer(changed)
        {
            // On failure this drops the retained frame, and the second pass falls back.
            let _ = self.record_feature_state_dirty(changed);
        }
        self.feature_state.edit(changed, edit);
        self.after_interactive_edit(|r| changed.is_some_and(|keys| r.record_feature_state_dirty(keys)));
    }

    pub(crate) fn can_retain_transitions(&self) -> bool {
        self.paint_transitions.is_empty()
            || (self.retained_policy.allows_transition_reuse() && self.paint_transitions.keeps_extent())
    }

    /// Move the paint transitions to `now_ms`, or end them. A retained frame shows their previous
    /// step, including the last one of a transition that ends now.
    pub(crate) fn step_paint_transitions(&mut self, now_ms: Option<f64>) {
        // The pixels below the symbols show the previous step too. A pan can keep them without a
        // retained frame.
        if !self.paint_transitions.animated_layers().is_empty() {
            self.change_pixels(Change::TransitionStep);
        }
        let animated = match self.kept.retained() {
            Some(_) => self.paint_transitions.animated_layers().clone(),
            None => Default::default(),
        };
        match now_ms {
            Some(ms) => self.paint_transitions.advance(ms),
            None => self.paint_transitions.settle(),
        }
        if !animated.is_empty() {
            let layers: Vec<usize> =
                (0..self.style.layers.len()).filter(|&i| animated.contains(&self.style.layers[i].index)).collect();
            if !self.record_recolor_dirty(&layers) {
                self.retained_policy.set_redraw_transitions(true);
                self.invalidate_frame();
            }
        }
        if self.paint_transitions.is_empty() {
            self.retained_policy.set_redraw_transitions(false);
        }
    }

    // The caller has already checked eligibility for this view and its visible layers.
    // A failure after taking the frame discards it. The caller then does a full draw
    // with the original picking index and animation state.
    pub(crate) fn prepare_redraw(
        &self,
        rf: &mut RetainedFrame,
        w: usize,
        h: usize,
        picking: bool,
        animating: bool,
    ) -> bool {
        if rf.w != w
            || rf.h != h
            || (picking && rf.query_layers.is_none())
            || (animating && !rf.dirty_symbol_layers.is_empty())
        {
            return false;
        }
        if !rf.dirty_symbol_layers.is_empty() {
            let mut rects = rf.dirty.take().unwrap_or_default();
            let layers = std::mem::take(&mut rf.dirty_symbol_layers);
            if !self.update_dirty_symbols(rf, &mut rects, &layers, w, h) {
                return false;
            }
            rf.dirty = Some(rects);
        }
        true
    }

    pub(crate) fn dirty_region_eligible(&self, w: usize, h: usize) -> bool {
        self.retained_policy.should_retain() && self.can_retain_pixels(w, h)
    }

    /// At most 64 MiB of RGBA, enough for 2560 x 1440 CSS pixels at a pixel ratio of 2.
    pub(crate) fn fits_retained(w: usize, h: usize) -> bool {
        w.saturating_mul(h) <= 16 * 1024 * 1024
    }

    pub(crate) fn can_retain_pixels(&self, w: usize, h: usize) -> bool {
        #[cfg(feature = "scene-capture")]
        if self.scene_capture {
            return false;
        }
        if !self.keep_buckets
            || self.view.tiled
            || self.view.margin != 0
            || self.preview
            || self.collision_debug
            || self.active_warp().is_some()
            || w == 0
            || h == 0
            || !Self::fits_retained(w, h)
            || !self.can_retain_transitions()
        {
            return false;
        }
        // Dirty bounds are in the canonical world. A wrapped tile can paint a second
        // copy outside those bounds, so keep the full redraw for such views.
        let t = &self.transform;
        if !t.identity {
            let (x, y) = (t.width * t.pixel_ratio, t.height * t.pixel_ratio);
            if [[0.0, 0.0], [x, 0.0], [x, y], [0.0, y]]
                .iter()
                .any(|&p| !(0.0..=t.world_size).contains(&t.screen_to_world(p)[0]))
            {
                return false;
            }
        }
        let ctx = self.eval_context(self.transform.zoom);
        for layer in &self.style.layers {
            if layer.is_hidden(&ctx) {
                continue;
            }
            if layer.layer_type() == &LayerType::Heatmap
                || self.layer_opacity(layer).is_some_and(|o| o < 1.0)
                || self.layer_blend(layer) != render::raster::LayerBlend::Normal
            {
                return false;
            }
        }
        true
    }

    /// Shared pre-check before recording dirty rectangles onto an existing retained frame.
    fn can_record_dirty_on(&self, rf: &RetainedFrame) -> bool {
        if !self.dirty_region_eligible(rf.w, rf.h)
            || !RetainedFrame::fades_settled(self.fades.as_deref(), self.raster_fades.as_deref())
        {
            return false;
        }
        let (ew, eh) = (
            (self.transform.width * self.transform.pixel_ratio).round() as usize,
            (self.transform.height * self.transform.pixel_ratio).round() as usize,
        );
        (rf.w, rf.h) == (ew, eh) && (!self.queries_enabled || rf.query_layers.is_some())
    }

    /// Project four Mercator world-space AABB corners through `t`, pad by `pad_px` physical pixels,
    /// clamp to `[0, 0, w, h]`, and append to `rects` if non-empty. Returns `false` if any corner
    /// projects to a non-finite coordinate.
    fn push_world_dirty_rect(
        t: &Transform,
        corners: [[f64; 2]; 4],
        pad_px: f64,
        w: usize,
        h: usize,
        rects: &mut Vec<[usize; 4]>,
    ) -> bool {
        let (mut sx0, mut sy0, mut sx1, mut sy1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
        for wp in corners {
            let s = t.world_to_screen(wp);
            if !(s[0].is_finite() && s[1].is_finite()) {
                return false;
            }
            sx0 = sx0.min(s[0]);
            sy0 = sy0.min(s[1]);
            sx1 = sx1.max(s[0]);
            sy1 = sy1.max(s[1]);
        }
        let x0 = (sx0 - pad_px).floor().clamp(0.0, w as f64) as usize;
        let y0 = (sy0 - pad_px).floor().clamp(0.0, h as f64) as usize;
        let x1 = (sx1 + pad_px).ceil().clamp(0.0, w as f64) as usize;
        let y1 = (sy1 + pad_px).ceil().clamp(0.0, h as f64) as usize;
        if x0 < x1 && y0 < y1 {
            rects.push([x0, y0, x1, y1]);
        }
        true
    }

    /// Coalesce dirty rectangles, enforce the count/area budget, invalidate staged base caches,
    /// and re-install `rf` on `self`. Returning `false` drops `rf` so the next render draws fresh.
    fn finish_dirty_rects(&mut self, mut rf: Box<RetainedFrame>, mut rects: Vec<[usize; 4]>) -> bool {
        if !coalesce_within_budget(&mut rects, rf.w, rf.h) {
            return false;
        }
        rf.dirty = Some(rects);
        self.change_pixels(Change::Repaint(rf));
        true
    }

    /// Settled straight-RGBA pixels currently retained by this renderer, if clean and matching its dimensions.
    pub fn retained_rgba(&self) -> Option<(&[u8], u32, u32)> {
        let rf = self.kept.retained()?;
        if rf.dirty.is_some() || rf.shift != [0, 0] || !rf.dirty_symbol_layers.is_empty() {
            return None;
        }
        let w = u32::try_from(rf.w).ok()?;
        let h = u32::try_from(rf.h).ok()?;
        let bytes = rf.pixels.as_flattened();
        (bytes.len() as u64 == w as u64 * h as u64 * 4).then_some((bytes, w, h))
    }
}

#[cfg(test)]
mod tests {
    use crate::{Renderer, View, expression};

    #[test]
    fn redraw_budget_counts_merged_rectangles_and_includes_half_the_frame() {
        let mut rects = vec![[0, 0, 4, 10], [3, 0, 5, 10]];
        assert!(super::coalesce_within_budget(&mut rects, 10, 10));
        assert_eq!(rects, [[0, 0, 5, 10]]);
        rects.push([7, 0, 8, 1]);
        assert!(!super::coalesce_within_budget(&mut rects, 10, 10));

        let n = super::MAX_DIRTY_CHANGES;
        let mut rects = (0..n).map(|x| [x * 2, 0, x * 2 + 1, 1]).collect();
        assert!(super::coalesce_within_budget(&mut rects, 2 * n + 1, 20));
        rects.push([2 * n, 0, 2 * n + 1, 1]);
        assert!(!super::coalesce_within_budget(&mut rects, 2 * n + 1, 20));
    }

    #[test]
    fn source_patches_stay_shared_when_a_layer_exceeds_the_budget() {
        use super::{DirtyFeatures, TileId};
        const TILE: TileId = TileId { z: 0, x: 0, y: 0 };
        let source = DirtyFeatures::Patched(vec![(TILE, 0), (TILE, 1)]);
        let mut large = DirtyFeatures::Patched((2..=super::MAX_QUERY_ROWS).map(|i| (TILE, i)).collect());
        assert!(matches!(DirtyFeatures::for_layer(Some(&source), Some(&mut large)), Some(DirtyFeatures::All)));

        let mut small = DirtyFeatures::Patched(vec![(TILE, 1), (TILE, 3)]);
        let Some(DirtyFeatures::Patched(merged)) = DirtyFeatures::for_layer(Some(&source), Some(&mut small)) else {
            panic!("the second layer still fits");
        };
        assert_eq!(merged.len(), 3);
        assert!([0, 1, 3].iter().all(|&i| merged.contains(&(TILE, i))));
        assert!(std::ptr::eq(DirtyFeatures::for_layer(Some(&source), None).unwrap(), &source));
        assert!(DirtyFeatures::for_layer(None, None).is_none());
    }

    #[test]
    fn query_budget_counts_distinct_rows_across_edits_and_stays_invalidated() {
        use super::{DirtyFeatures, HashMap, TileId};
        let mut dirty = HashMap::default();
        let tile = TileId { z: 0, x: 0, y: 0 };
        let rows = (0..super::MAX_QUERY_ROWS).map(|i| (tile, i)).collect();
        DirtyFeatures::record(&mut dirty, 0, Some(rows));
        DirtyFeatures::record(&mut dirty, 0, Some(vec![(tile, 0)]));
        assert!(matches!(&dirty[&0], DirtyFeatures::Patched(v) if v.len() == super::MAX_QUERY_ROWS));
        DirtyFeatures::record(&mut dirty, 0, Some(vec![(tile, super::MAX_QUERY_ROWS)]));
        assert!(matches!(dirty[&0], DirtyFeatures::All));
        DirtyFeatures::record(&mut dirty, 0, Some(vec![(tile, 1)]));
        assert!(matches!(dirty[&0], DirtyFeatures::All));
    }

    #[test]
    fn feature_state_edits_keep_old_and_new_footprints_until_draw() {
        let style = r#"{"version":8,"sources":{"s":{"type":"geojson","data":{
            "type":"Feature","id":1,"properties":{},"geometry":{"type":"Point","coordinates":[0,51.5]}
        }}},"layers":[{"id":"pin","type":"circle","source":"s","paint":{
            "circle-radius":["case",["boolean",["feature-state","large"],false],24,3]
        }}]}"#;
        let view = View {
            center: [0., 51.5],
            zoom: 14.,
            width: 256,
            height: 256,
            tiled: false,
            margin: 0,
            ..View::tile(0, 0, 0, 256)
        };
        let large = r#"[{"source":"s","id":1,"state":{"large":true}}]"#;
        let draw = |r: &mut Renderer| {
            let px = r.render().unwrap();
            let hits = r.take_feature_index().unwrap().query_json(r#"{"bounds":[140,125,143,131]}"#).unwrap();
            (px, hits)
        };
        let mut r = Renderer::new(style, view).unwrap();
        r.enable_feature_queries();
        let small = draw(&mut r);
        assert!(r.kept.retained().is_none());
        let mut revision = r.sync_feature_states_json(0, large).unwrap();
        let big = draw(&mut r);
        assert_ne!(small.0, big.0);
        assert_ne!(small.1, big.1);

        // Neither a stale patch nor a semantic no-op should dirty the settled frame.
        assert_eq!(r.sync_feature_states_json(revision + 1, "[]").unwrap(), 0);
        revision = r.sync_feature_states_json(revision, large).unwrap();
        assert!(r.kept.retained().unwrap().dirty.is_none());
        r.sync_feature_states_json(revision, r#"[{"source":"s","id":1,"state":null}]"#).unwrap();
        assert!(r.kept.retained().unwrap().dirty.is_some());
        assert_eq!(draw(&mut r), small);

        let mut state = expression::Object::new();
        state.insert("large".into(), expression::Value::Bool(true));
        r.set_feature_state("s", None, "1", &state);
        assert_eq!(draw(&mut r), big);
        r.remove_feature_state("s", None, Some("1"), Some("large"));
        assert!(r.kept.retained().unwrap().dirty.is_some());
        assert_eq!(draw(&mut r), small);
        r.set_feature_states_json(Some(large)).unwrap();
        assert_eq!(draw(&mut r), big);
        r.clear_feature_states();
        assert!(r.kept.retained().unwrap().dirty.is_some());
        assert_eq!(draw(&mut r), small);

        // An unbounded removal invalidates the whole frame, but retention stays enabled.
        r.set_feature_states_json(Some(large)).unwrap();
        r.remove_feature_state("s", None, None, None);
        assert!(r.kept.retained().is_none());
        assert!(r.retained_rgba().is_none());
        assert_eq!(draw(&mut r), small);
        assert!(r.kept.retained().is_some());
        assert_eq!(r.retained_rgba().map(|(b, w, h)| (b.to_vec(), w, h)), Some((small.0.clone(), 256, 256)));
        r.set_feature_states_json(Some(large)).unwrap();
        assert!(r.retained_rgba().is_none());
    }
}
