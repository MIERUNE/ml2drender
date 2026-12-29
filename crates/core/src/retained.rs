//! Retained frames, partial redraws and invalidation.
//!
//! Full invalidation drops the prepared base, settled pixels and symbol placement.
//! Glyph arrivals preserve the base. Bounded edits redraw both the old and new extents.
//! Tile storage, cross-tile fade history and output buffer capacity have independent lifetimes.

use super::{
    Data, FeatureIndex, FeatureStateKey, FrameOutput, FrameTiles, FrameUpdate, HashMap, LayerType, MAX_DIRTY_STATES,
    RasterFades, Rc, RenderTile, Renderer, ResolvedTiles, Source, SourceKind, TileId, Transform, expression, geojson,
    hash, mvt, query, render, style, symbol,
};

// Pixels below a trailing run of symbols. Never use these as a complete
// RetainedFrame: the symbols still need global placement and fresh drawing.
pub(super) struct PanBackground {
    pub(super) stop: usize,
    pub(super) pixels: Vec<[u8; 4]>,
    // A second view change before drawing must discard the pending shift.
    pub(super) pending: Option<Scroll>,
}

// Physical pixels to repaint at each edge, including paint from tiles that
// were visible in only one of the two views.
pub(super) struct Scroll {
    delta: (isize, isize),
    edges: [usize; 4],
}

impl Scroll {
    pub(super) fn new((x, y): (isize, isize)) -> Self {
        Self {
            delta: (x, y),
            edges: [x.max(0) as usize, y.max(0) as usize, (-x).max(0) as usize, (-y).max(0) as usize],
        }
    }

    /// Move the overlap in place. The four edge strips stay disjoint so
    /// translucent corners are painted exactly once.
    pub(super) fn apply(self, pixels: &mut [[u8; 4]], w: usize, h: usize) -> Vec<[usize; 4]> {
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

const MAX_QUERY_ROWS: usize = 32;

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
pub(super) enum DirtyFeatures {
    /// Full layer index rebuild required (insert/remove/cross-tile move or more than MAX_QUERY_ROWS rows).
    All,
    /// Exact `(canonical_tile, feat_idx)` slots patched in place without shifting other indexes.
    Patched(Vec<(TileId, usize)>),
}

// Settled straight RGBA, ready to copy or scroll without another alpha conversion.
// Never allocated on renderers that do not perform interactive edits or do not retain buckets.
pub(super) struct RetainedFrame {
    pixels: Rc<Vec<[u8; 4]>>,
    w: usize,
    h: usize,
    placed: symbol::fade::Placed,
    /// Per-style-layer immutable query indexes from the previous frame (`queries_enabled` only).
    pub(super) query_layers: Option<Vec<Option<std::sync::Arc<query::LayerIndex>>>>,
    /// Lazy per-source-layer ID lookup for O(1) `feature-state` dirty-rect bounds on large tiles.
    tile_id_indexes: HashMap<TileIdIndexKey, TileFeatureIdIndex>,
    /// Disjoint physical-pixel rectangles `[x0, y0, x1, y1]` waiting to be redrawn.
    /// `None` means the retained pixels already match the current state.
    pub(super) dirty: Option<Vec<[usize; 4]>>,
    /// Shift already applied to the retained pixels since the last output.
    shift: [isize; 2],
    /// Edited sources and whether their tiles were patched in place (allowing O(1) delta query
    /// updates) or need a full per-layer query rebuild.
    pub(super) dirty_sources: HashMap<String, DirtyFeatures>,
    /// Individual style layer indexes whose picking geometry changed (e.g. `feature-state`-driven
    /// `circle-radius`, `line-width` or `fill-pattern`), with matched `(tile, feat_idx)` pairs for
    /// O(1) delta query updates or `All` when exceeding the delta cap.
    dirty_query_layers: HashMap<usize, DirtyFeatures>,
    /// Conservative maximum physical-pixel paint padding observed per style layer across the
    /// retained full-frame render and any subsequent `feature-state` or GeoJSON edits
    /// (`f64::INFINITY` if unobserved or unbounded). Enables flat-Mercator dirty-region early
    /// culling for data-driven and `feature-state`-sized circle/line layers.
    pub(super) layer_max_pad: Vec<f64>,
    /// Visible symbol style layers whose inline GeoJSON source was edited since the retained frame
    /// was drawn; rebuilt & re-placed selectively at render time with exact old/new screen dirty
    /// rectangles (and placement-diff rects for any colliding basemap symbol layers).
    pub(super) dirty_symbol_layers: Vec<usize>,
    /// Hillshade and color-relief inputs. They depend only on the view and the DEM tiles. A pan
    /// clears them, and any other change to these drops this frame.
    pub(super) dems: render::DemTiles,
}

impl RetainedFrame {
    /// A static draw can follow any animated draw without advancing either clock.
    /// Never let it reuse an intermediate symbol or raster opacity.
    pub(super) fn fades_settled(symbols: Option<&symbol::fade::Fades>, rasters: Option<&RasterFades>) -> bool {
        !symbols.is_some_and(|f| f.pending) && !rasters.is_some_and(|rf| rf.pending)
    }

    #[cfg(test)]
    pub(super) fn rgba(&self) -> &[u8] {
        self.pixels.as_flattened()
    }

    /// A frame whose pixels match the current state.
    pub(super) fn settled(
        pixels: Rc<Vec<[u8; 4]>>,
        (w, h): (usize, usize),
        placed: symbol::fade::Placed,
        query_layers: Option<Vec<Option<std::sync::Arc<query::LayerIndex>>>>,
        layer_max_pad: Vec<f64>,
        dems: render::DemTiles,
    ) -> Box<Self> {
        Box::new(Self {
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
fn coalesce_dirty_rects(rects: &mut Vec<[usize; 4]>) {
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

/// Repaint the common bounds of a recolored layer with more shapes in view than this.
const MAX_RECOLORED_RECTS: usize = 32;

fn bounding_rect(rects: &[[usize; 4]]) -> [usize; 4] {
    rects
        .iter()
        .fold([usize::MAX, usize::MAX, 0, 0], |a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])])
}

/// Look for edited features by scanning tiles up to this many features. More use an ID index
/// for `feature-state`, and redraw the frame for GeoJSON.
const MAX_SCANNED_FEATURES: usize = 256;

/// Merge the rectangles. Whether few and small enough remain to redraw only them in a `w` x `h` frame.
fn coalesce_within_budget(rects: &mut Vec<[usize; 4]>, w: usize, h: usize) -> bool {
    coalesce_dirty_rects(rects);
    let area: usize = rects.iter().map(|r| (r[2] - r[0]) * (r[3] - r[1])).sum();
    rects.len() <= 8 && area <= w * h / 2
}

fn layer_reads_feature_state(layer: &style::Layer) -> bool {
    layer
        .paint_properties()
        .values()
        .any(|p| p.dependencies().contains(expression::analysis::Dependencies::FEATURE_STATE))
}

fn mvt_feature_state_key<'a>(layer: &style::Layer, f: &'a mvt::Feature) -> Option<std::borrow::Cow<'a, str>> {
    if let Some(key) = &layer.promote_id {
        let props = &f.properties;
        let val = match props.get(key) {
            Some(value) => Some(geojson::promoted_id(value.to_value())),
            None if props.get("cluster").is_some_and(|v| v.to_value().is_truthy()) => {
                props.get("cluster_id").map(|v| expression::Value::Number(v.to_value().to_js_number()))
            }
            None => None,
        }?;
        return Some(mvt::FeatureId::from(val).state_key().into_owned().into());
    }
    f.id.as_ref().map(mvt::FeatureId::state_key)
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
    pub(super) fn after_interactive_edit(&mut self, record: impl FnOnce(&mut Self) -> bool) {
        self.seen_interactive_edit = true;
        if self.retained_frame.is_none() || !record(self) {
            self.invalidate_frame();
        }
    }

    /// Apply an edit that changes something. `changed` lists the edited features if they are few
    /// enough to redraw on their own. A size that reads the state moves the painted extent, so
    /// both the old and the new one are recorded.
    pub(super) fn edit_feature_states(
        &mut self,
        changed: Option<&[FeatureStateKey]>,
        edit: impl FnOnce(&mut render::FeatureStates),
    ) {
        if let Some(changed) = changed
            && self.has_feature_state_size_layer(changed)
        {
            // On failure this drops the retained frame, and the second pass falls back.
            let _ = self.record_feature_state_dirty(changed);
        }
        edit(&mut self.feature_states);
        self.after_interactive_edit(|r| changed.is_some_and(|keys| r.record_feature_state_dirty(keys)));
    }

    pub(super) fn can_retain_transitions(&self) -> bool {
        self.paint_transitions.is_empty() || (!self.redraw_transitions && self.paint_transitions.keeps_extent())
    }

    /// Move the paint transitions to `now_ms`, or end them. A retained frame shows their previous
    /// step, including the last one of a transition that ends now.
    pub(super) fn step_paint_transitions(&mut self, now_ms: Option<f64>) {
        // The pixels below the symbols show the previous step too. A pan can keep them without a
        // retained frame.
        if !self.paint_transitions.animated_layers().is_empty() {
            self.pan_background = None;
        }
        let animated = match &self.retained_frame {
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
                self.redraw_transitions = true;
                self.invalidate_frame();
            }
        }
        if self.paint_transitions.is_empty() {
            self.redraw_transitions = false;
        }
    }

    /// Record where the fill, line and circle layers at `layers` paint, after a change that only
    /// [recolors](transition::recolors) them. Returns `false` if the frame must be redrawn.
    pub(super) fn record_recolor_dirty(&mut self, layers: &[usize]) -> bool {
        let Some(mut rf) = self.retained_frame.take() else {
            return false;
        };
        if !self.can_record_dirty_on(&rf) {
            return false;
        }
        let (w, h) = (rf.w, rf.h);
        let mut rects = rf.dirty.take().unwrap_or_default();
        let t = &self.transform;
        let ctx = self.ctx_for(t);
        let vis_ctx = self.eval_context(t.zoom);
        let dummy = render::dummy_tile();
        let mut frame = FrameTiles::default();
        for &i in layers {
            let layer = &self.style.layers[i];
            if layer.is_hidden(&vis_ctx) {
                continue;
            }
            let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else { continue };
            let Some(tr) = render::layer_paint_translate(layer, &ctx, &dummy) else {
                return false;
            };
            // Sizes do not change, not even while colors are in transition.
            let const_pad = render::constant_layer_paint_extent(layer, &ctx, &dummy, false).map(|(pad, _)| pad);
            let resolved = frame.get(self, name, src);
            if const_pad.is_none() && self.feature_count(src, layer, resolved) > MAX_SCANNED_FEATURES {
                return false;
            }
            let mut max_pad = const_pad.unwrap_or(0.0);
            let mut painted: Vec<[usize; 4]> = Vec::new();
            for (tile, layers, _) in &resolved.layers {
                let Some(l) = self.source_layer(src, layer, layers.as_ref()).filter(|l| l.extent != 0) else {
                    continue;
                };
                let scale = render::EXTENT / l.extent as f64;
                let to_world = ctx.tile_to_world(tile);
                for (fi, f) in l.features.iter().enumerate() {
                    let pad_px = match const_pad {
                        Some(pad) => pad,
                        None => match render::feature_layer_paint_pad_px(layer, &ctx, tile, l.extent, fi, f, false) {
                            Ok(Some(pad)) => pad,
                            Ok(None) => continue,
                            Err(()) => return false,
                        },
                    };
                    max_pad = max_pad.max(pad_px);
                    let Some((min, max)) = f.geometry.bounds() else { continue };
                    let corners = [[min[0], min[1]], [max[0], min[1]], [max[0], max[1]], [min[0], max[1]]].map(|p| {
                        let wp = to_world(p.map(|v| v as f64 * scale));
                        [wp[0] + tr[0], wp[1] + tr[1]]
                    });
                    if !Self::push_world_dirty_rect(t, corners, pad_px, w, h, &mut painted) {
                        return false;
                    }
                    // Many shapes can still be close together. Follow their common bounds instead.
                    if painted.len() > MAX_RECOLORED_RECTS {
                        let all = bounding_rect(&painted);
                        if (all[2] - all[0]) * (all[3] - all[1]) > w * h / 2 {
                            return false;
                        }
                        painted.clear();
                        painted.push(all);
                    }
                }
            }
            rects.extend(painted);
            // Shapes that were transparent so far may not have contributed their size.
            if let Some(slot) = rf.layer_max_pad.get_mut(i) {
                *slot = slot.max(max_pad);
            }
        }
        self.pan_background = None;
        self.finish_dirty_rects(rf, rects)
    }

    // The caller has already checked eligibility for this view and its visible layers.
    // A failure after taking the frame discards it. The caller then does a full draw
    // with the original picking index and animation state.
    pub(super) fn prepare_redraw(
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

    pub(super) fn dirty_region_eligible(&self, w: usize, h: usize) -> bool {
        (self.seen_interactive_edit || self.retain_for_view) && self.can_retain_pixels(w, h)
    }

    /// At most 64 MiB of RGBA, enough for 2560 x 1440 CSS pixels at a pixel ratio of 2.
    pub(super) fn fits_retained(w: usize, h: usize) -> bool {
        w.saturating_mul(h) <= 16 * 1024 * 1024
    }

    pub(super) fn can_retain_pixels(&self, w: usize, h: usize) -> bool {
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
        self.prepared_base = None;
        if let Some(fades) = &mut self.fades {
            fades.background = None;
        }
        rf.dirty = Some(rects);
        self.retained_frame = Some(rf);
        true
    }

    /// Record conservative screen-space dirty rectangles for an inline GeoJSON edit on a
    /// retained fixed-camera frame. Returns `false` when the renderer must fall back to a
    /// full redraw.
    pub(super) fn record_geojson_dirty(&mut self, source_id: &str, dirty_bounds: &[[f64; 4]]) -> bool {
        self.record_patched_geojson_dirty(source_id, dirty_bounds, None)
    }

    /// Like `record_geojson_dirty`. With `patched_features`, only those features of the source's
    /// tiles changed, and its query layers can be updated instead of rebuilt.
    pub(super) fn record_patched_geojson_dirty(
        &mut self,
        source_id: &str,
        dirty_bounds: &[[f64; 4]],
        patched_features: Option<Vec<(TileId, usize)>>,
    ) -> bool {
        let Some(mut rf) = self.retained_frame.take() else {
            return false;
        };
        if !self.can_record_dirty_on(&rf) {
            return false;
        }
        let (w, h) = (rf.w, rf.h);
        let mut rects = rf.dirty.take().unwrap_or_default();
        let t = &self.transform;
        let ctx = self.ctx_for(t);
        let vis_ctx = self.eval_context(t.zoom);
        let dummy = render::dummy_tile();
        let ws = t.world_size;
        let mut frame = FrameTiles::default();
        for (i, layer) in self.style.layers.iter().enumerate() {
            if layer.is_hidden(&vis_ctx) || layer.source() != Some(source_id) {
                continue;
            }
            let transitioning = self.paint_transitions.has_layer(i);
            if layer.layer_type() == &LayerType::Symbol {
                if self.collision_debug || transitioning {
                    return false;
                }
                if !rf.dirty_symbol_layers.contains(&i) {
                    rf.dirty_symbol_layers.push(i);
                }
                continue;
            }
            let (pad_px, tr) = match render::constant_layer_paint_extent(layer, &ctx, &dummy, transitioning) {
                Some(v) => v,
                None => {
                    if transitioning {
                        return false;
                    }
                    let Some(tr) = render::layer_paint_translate(layer, &ctx, &dummy) else {
                        return false;
                    };
                    let Some(mut max_pad) = rf.layer_max_pad.get(i).copied().filter(|p| p.is_finite()) else {
                        return false;
                    };
                    let Some((name, src)) = self.sources.get_key_value(source_id) else {
                        continue;
                    };
                    let resolved = frame.get(self, name, src);
                    let rows: Vec<(usize, usize)> = match patched_features.as_deref() {
                        Some(patched) => {
                            let tiles = resolved.layers.iter().enumerate();
                            tiles
                                .flat_map(|(ti, (tile, ..))| {
                                    patched.iter().filter(|(id, _)| *id == tile.canonical).map(move |&(_, fi)| (ti, fi))
                                })
                                .collect()
                        }
                        None => {
                            if self.feature_count(src, layer, resolved) > MAX_SCANNED_FEATURES {
                                return false;
                            }
                            let tiles = resolved.layers.iter().enumerate();
                            tiles
                                .flat_map(|(ti, (_, layers, _))| {
                                    let n =
                                        self.source_layer(src, layer, layers.as_ref()).map_or(0, |l| l.features.len());
                                    (0..n).map(move |fi| (ti, fi))
                                })
                                .collect()
                        }
                    };
                    for (ti, fi) in rows {
                        let (tile, layers, _) = &resolved.layers[ti];
                        let Some(l) = self.source_layer(src, layer, layers.as_ref()) else { continue };
                        let Some(f) = l.features.get(fi) else { continue };
                        match render::feature_layer_paint_pad_px(layer, &ctx, tile, l.extent, fi, f, transitioning) {
                            Ok(Some(p)) => max_pad = max_pad.max(p),
                            Ok(None) => {}
                            Err(()) => return false,
                        }
                    }
                    rf.layer_max_pad[i] = max_pad;
                    (max_pad, tr)
                }
            };
            for &[mx0, my0, mx1, my1] in dirty_bounds {
                let corners = [
                    [mx0 * ws + tr[0], my0 * ws + tr[1]],
                    [mx1 * ws + tr[0], my0 * ws + tr[1]],
                    [mx1 * ws + tr[0], my1 * ws + tr[1]],
                    [mx0 * ws + tr[0], my1 * ws + tr[1]],
                ];
                if !Self::push_world_dirty_rect(t, corners, pad_px, w, h, &mut rects) {
                    return false;
                }
            }
        }
        rf.tile_id_indexes.retain(|(s, _, _), _| s != source_id);
        if self.queries_enabled {
            DirtyFeatures::record(&mut rf.dirty_sources, source_id.to_owned(), patched_features);
        }
        self.finish_dirty_rects(rf, rects)
    }

    /// Whether any visible style layer affected by `changed` has a geometry-sizing property
    /// depending on `feature-state` (requiring a pre-mutation dirty-rect pass before applying the
    /// new state so both old and new painted extents are covered).
    fn has_feature_state_size_layer(&self, changed: &[FeatureStateKey]) -> bool {
        if changed.is_empty() || self.retained_frame.is_none() {
            return false;
        }
        let vis_ctx = self.eval_context(self.transform.zoom);
        self.style.layers.iter().any(|layer| {
            !layer.is_hidden(&vis_ctx)
                && layer.source().is_some_and(|src_id| {
                    let src_layer = layer.source_layer();
                    changed.iter().any(|(s, sl, _)| s == src_id && sl.as_deref() == src_layer)
                })
                && render::layer_size_depends_on_feature_state(layer)
        })
    }

    /// Record conservative screen-space dirty rectangles for changed `feature-state` entries on a
    /// retained fixed-camera frame. Always computes paint bounds from raw source tiles (separate
    /// from picking `query::LayerIndex`, which omits offscreen miter spikes, fill AA outlines, and
    /// hidden features). Supports feature-constant sizes, data-driven sizes (evaluated per matched
    /// feature), and `feature-state`-driven size changes (via pre- and post-mutation passes),
    /// reusing untouched `FeatureIndex` layers in O(1).
    fn record_feature_state_dirty(&mut self, changed: &[FeatureStateKey]) -> bool {
        if changed.is_empty() {
            return true;
        }
        if changed.len() > MAX_DIRTY_STATES {
            return false;
        }
        let Some(mut rf) = self.retained_frame.take() else {
            return false;
        };
        if !self.can_record_dirty_on(&rf) {
            return false;
        }
        let (w, h) = (rf.w, rf.h);
        let mut rects = rf.dirty.take().unwrap_or_default();
        let t = &self.transform;
        let ctx = self.ctx_for(t);
        let vis_ctx = self.eval_context(t.zoom);
        let dummy = render::dummy_tile();
        let mut frame = FrameTiles::default();
        for (i, layer) in self.style.layers.iter().enumerate() {
            if layer.is_hidden(&vis_ctx) {
                continue;
            }
            let Some(src_id) = layer.source() else { continue };
            let src_layer = layer.source_layer();
            if !changed.iter().any(|(s, sl, _)| s == src_id && sl.as_deref() == src_layer) {
                continue;
            }
            if !layer_reads_feature_state(layer) {
                continue;
            }
            let transitioning = self.paint_transitions.has_layer(i);
            let (const_pad, tr) = match render::constant_layer_paint_extent(layer, &ctx, &dummy, transitioning) {
                Some((pad, tr)) => (Some(pad), tr),
                None => {
                    if transitioning {
                        return false;
                    }
                    let Some(tr) = render::layer_paint_translate(layer, &ctx, &dummy) else {
                        return false;
                    };
                    (None, tr)
                }
            };
            let track_query = self.queries_enabled && render::layer_queries_depend_on_feature_state(layer);
            let mut query_patched: Vec<(TileId, usize)> = Vec::new();
            let mut observed_pad = 0.0f64;
            let Some((name, src)) = self.sources.get_key_value(src_id) else { continue };
            let resolved = frame.get(self, name, src);
            let target_ids: Vec<&str> = changed
                .iter()
                .filter(|(s, sl, _)| s == src_id && sl.as_deref() == src_layer)
                .map(|(_, _, id)| id.as_str())
                .collect();
            let mut matches: Vec<(usize, usize)> = Vec::new();
            if self.feature_count(src, layer, resolved) <= MAX_SCANNED_FEATURES
                || resolved.layers.len() > u16::MAX as usize
            {
                let target_mvt_ids: Vec<u64> = if layer.promote_id.is_none() {
                    target_ids.iter().filter_map(|id| id.parse::<u64>().ok()).collect()
                } else {
                    Vec::new()
                };
                for (ti, (_, layers, _)) in resolved.layers.iter().enumerate() {
                    let Some(l) = self.source_layer(src, layer, layers.as_ref()) else { continue };
                    let found = l.features.iter().enumerate().filter(|(_, f)| match (&layer.promote_id, &f.id) {
                        (None, Some(mvt::FeatureId::Mvt(n))) => target_mvt_ids.contains(n),
                        _ => mvt_feature_state_key(layer, f).is_some_and(|key| target_ids.contains(&key.as_ref())),
                    });
                    matches.extend(found.map(|(fi, _)| (ti, fi)));
                }
            } else {
                let key: TileIdIndexKey = (src_id.to_owned(), src_layer.map(str::to_owned), layer.promote_id.clone());
                let ids = rf.tile_id_indexes.entry(key).or_insert_with(|| self.index_tile_ids(src, layer, resolved));
                for &id in &target_ids {
                    let strings = ids.strings.get(id);
                    let mvt = id.parse().ok().filter(|_| layer.promote_id.is_none()).and_then(|n: u64| ids.mvt.get(&n));
                    let rows = strings.into_iter().chain(mvt).flatten();
                    matches.extend(rows.map(|&(ti, fi)| (ti as usize, fi as usize)));
                }
            }
            for (ti, fi) in matches {
                let (tile, layers, _) = &resolved.layers[ti];
                let Some(l) = self.source_layer(src, layer, layers.as_ref()) else { continue };
                let Some(f) = l.features.get(fi) else { continue };
                if l.extent == 0 {
                    continue;
                }
                let pad_px = match const_pad {
                    Some(pad) => pad,
                    None => {
                        match render::feature_layer_paint_pad_px(layer, &ctx, tile, l.extent, fi, f, transitioning) {
                            Ok(Some(pad)) => {
                                observed_pad = observed_pad.max(pad);
                                pad
                            }
                            Ok(None) => continue,
                            Err(()) => return false,
                        }
                    }
                };
                let Some((min, max)) = f.geometry.bounds() else { continue };
                if track_query {
                    let pair = (tile.canonical, fi);
                    if !query_patched.contains(&pair) {
                        query_patched.push(pair);
                    }
                }
                let scale = render::EXTENT / l.extent as f64;
                let to_world = ctx.tile_to_world(tile);
                let corners = [[min[0], min[1]], [max[0], min[1]], [max[0], max[1]], [min[0], max[1]]].map(|p| {
                    let wp = to_world(p.map(|v| v as f64 * scale));
                    [wp[0] + tr[0], wp[1] + tr[1]]
                });
                if !Self::push_world_dirty_rect(t, corners, pad_px, w, h, &mut rects) {
                    return false;
                }
            }
            if !query_patched.is_empty() {
                DirtyFeatures::record(&mut rf.dirty_query_layers, i, Some(query_patched));
            }
            if observed_pad > 0.0
                && let Some(slot) = rf.layer_max_pad.get_mut(i)
            {
                *slot = slot.max(observed_pad);
            }
        }
        self.finish_dirty_rects(rf, rects)
    }

    /// Features of `layer`'s source layer over the resolved tiles.
    fn feature_count(&self, src: &Source, layer: &style::Layer, resolved: &ResolvedTiles) -> usize {
        let layers = resolved.layers.iter().filter_map(|(_, layers, _)| self.source_layer(src, layer, layers.as_ref()));
        layers.map(|l| l.features.len()).sum()
    }

    fn index_tile_ids(&self, src: &Source, layer: &style::Layer, resolved: &ResolvedTiles) -> TileFeatureIdIndex {
        let mut index = TileFeatureIdIndex { mvt: HashMap::default(), strings: HashMap::default() };
        for (ti, (_, layers, _)) in resolved.layers.iter().enumerate() {
            let Some(l) = self.source_layer(src, layer, layers.as_ref()) else { continue };
            let Ok(ti) = u16::try_from(ti) else { continue };
            for (fi, f) in l.features.iter().enumerate() {
                let Ok(fi) = u32::try_from(fi) else { continue };
                match (&layer.promote_id, &f.id) {
                    (None, Some(mvt::FeatureId::Mvt(n))) => index.mvt.entry(*n).or_default().push((ti, fi)),
                    _ => {
                        if let Some(key) = mvt_feature_state_key(layer, f) {
                            index.strings.entry(key.into_owned()).or_default().push((ti, fi));
                        }
                    }
                }
            }
        }
        index
    }

    /// Whether a symbol layer neither collides with nor displaces any other symbol layer
    /// (point placement, no variable anchors, and every present text/icon uses `allow-overlap: always`
    /// plus `ignore-placement: true`).
    fn is_independent_symbol_layer(layer: &style::Layer, ctx: &render::Ctx) -> bool {
        use expression::style::Layout;
        let dummy = render::dummy_tile();
        let placement = ctx.layout(layer, Layout::SymbolPlacement, None, &dummy);
        if placement.as_str().is_some_and(|s| s != "point") {
            return false;
        }
        if ["text-variable-anchor", "text-variable-anchor-offset"].iter().any(|k| layer.layout_properties().is_set(*k))
        {
            return false;
        }
        if layer.layout_properties().is_set(Layout::TextField)
            && (symbol::layout::overlap_mode(layer, ctx, &dummy, "text") != "always"
                || !ctx.layout(layer, Layout::TextIgnorePlacement, None, &dummy).is_truthy())
        {
            return false;
        }
        if layer.layout_properties().is_set(Layout::IconImage)
            && (symbol::layout::overlap_mode(layer, ctx, &dummy, "icon") != "always"
                || !ctx.layout(layer, Layout::IconIgnorePlacement, None, &dummy).is_truthy())
        {
            return false;
        }
        true
    }

    /// Incrementally rebuild edited symbol layer buckets, re-place (in isolation when all edited
    /// symbol layers are collision-independent, or across cached basemap buckets with exact
    /// placement diffing otherwise), and append exact old/new screen-space dirty rectangles.
    /// Returns `false` when the renderer should fall back to a full redraw.
    fn update_dirty_symbols(
        &self,
        rf: &mut RetainedFrame,
        rects: &mut Vec<[usize; 4]>,
        dirty_symbol_layers: &[usize],
        w: usize,
        h: usize,
    ) -> bool {
        const MAX_DIRTY_SYMBOL_INSTANCES: usize = 64;
        if self.collision_debug || dirty_symbol_layers.is_empty() {
            return false;
        }
        let mut dirty_groups: Vec<usize> = Vec::new();
        for &layer_idx in dirty_symbol_layers {
            let Some(si) =
                rf.placed.leaders.get(self.style.layers[layer_idx].layout_zoom_group_index()).copied().flatten()
            else {
                return false;
            };
            if !dirty_groups.contains(&si) {
                dirty_groups.push(si);
            }
        }
        let old_total: usize =
            dirty_groups.iter().flat_map(|&si| rf.placed.layers[si].1.iter()).map(|b| b.instances.len()).sum();
        if old_total > MAX_DIRTY_SYMBOL_INSTANCES {
            return false;
        }
        let ctx = self.ctx_for(&self.transform);
        // 1. Collect old screen rectangles for every edited symbol group.
        for &si in &dirty_groups {
            let layer = &self.style.layers[rf.placed.layers[si].0];
            if !symbol::draw::collect_dirty_rects(
                layer,
                &ctx,
                &rf.placed.layers[si].1,
                &rf.placed.placements[si],
                (w, h),
                None,
                rects,
            ) {
                return false;
            }
        }
        // 2. Rebuild buckets ONLY for the edited symbol groups (basemap buckets stay cached).
        let empty = mvt::Layer { name: String::new(), extent: 4096, features: vec![] };
        let no_mask = render::raster::Mask::empty();
        let tiled = self.tiled();
        let mut frame = FrameTiles::default();
        let mut new_total = 0usize;
        for &si in &dirty_groups {
            let index = rf.placed.layers[si].0;
            let layer = &self.style.layers[index];
            let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else {
                return false;
            };
            let builder = symbol::layout::Builder {
                layer,
                ctx: &ctx,
                glyphs: &self.glyphs,
                tiled,
                reuse_shaping: false,
                #[cfg(feature = "scene-capture")]
                retain_text: false,
            };
            let dynamic =
                layer.filter().is_some_and(|f| f.dependencies().contains(expression::analysis::Dependencies::BEARING));
            let mut buckets = Vec::new();
            for (rt, tl, tile_buckets) in &frame.get(self, name, src).layers {
                let rt = *rt;
                let l = self.source_layer(src, layer, tl.as_ref()).unwrap_or(&empty);
                let key = self.symbol_key(layer, rt);
                let tf = render::TileFeatures {
                    tile: rt,
                    mask: &no_mask,
                    layer: l,
                    buckets: (!dynamic).then_some(tile_buckets),
                };
                buckets.push(tf.bucket_keyed(key, || builder.build(&tf, None)));
            }
            new_total += buckets.iter().map(|b| b.instances.len()).sum::<usize>();
            if new_total > MAX_DIRTY_SYMBOL_INSTANCES {
                return false;
            }
            rf.placed.layers[si].1 = buckets;
        }
        let mark_group_query_dirty = |rf: &mut RetainedFrame, group_si: usize| {
            if !self.queries_enabled {
                return;
            }
            let group_id = self.style.layers[rf.placed.layers[group_si].0].layout_zoom_group_index();
            for &(layer_idx, grp) in &self.style.symbols {
                if grp == group_id {
                    rf.dirty_query_layers.insert(layer_idx, DirtyFeatures::All);
                }
            }
        };
        let all_independent = dirty_groups
            .iter()
            .all(|&si| Self::is_independent_symbol_layer(&self.style.layers[rf.placed.layers[si].0], &ctx));
        if all_independent {
            // Fast path: edited symbol groups cannot collide with or displace any other layer.
            let placement_input: Vec<symbol::placement::LayerBuckets> = dirty_groups
                .iter()
                .map(|&si| symbol::placement::LayerBuckets {
                    layer: &self.style.layers[rf.placed.layers[si].0],
                    buckets: &rf.placed.layers[si].1,
                    group: 0,
                    debug: false,
                })
                .collect();
            let mut queries: Vec<_> = if self.queries_enabled {
                dirty_groups.iter().map(|&si| vec![Vec::new(); rf.placed.layers[si].1.len()]).collect()
            } else {
                Vec::new()
            };
            let (mut new_placements, _) =
                symbol::placement::place(&ctx, &placement_input, tiled, &mut self.collision.borrow_mut(), &mut queries);
            for (k, &si) in dirty_groups.iter().enumerate() {
                rf.placed.placements[si] = std::mem::take(&mut new_placements[k]);
                if self.queries_enabled
                    && let Some(all_q) = rf.placed.queries.as_mut()
                {
                    Rc::make_mut(all_q)[si] = std::mem::take(&mut queries[k]);
                }
                let layer = &self.style.layers[rf.placed.layers[si].0];
                if !symbol::draw::collect_dirty_rects(
                    layer,
                    &ctx,
                    &rf.placed.layers[si].1,
                    &rf.placed.placements[si],
                    (w, h),
                    None,
                    rects,
                ) {
                    return false;
                }
                mark_group_query_dirty(rf, si);
            }
        } else {
            // General path: re-place all layers using cached basemap buckets and diff placements
            // so any basemap label hidden/revealed by collision is also redrawn & re-indexed.
            let old_placements = std::mem::take(&mut rf.placed.placements);
            let placement_input = self.placement_input(&rf.placed.layers);
            let mut new_queries: Vec<_> = if self.queries_enabled {
                rf.placed.layers.iter().map(|(_, b)| vec![Vec::new(); b.len()]).collect()
            } else {
                Vec::new()
            };
            let (new_placements, _) = symbol::placement::place(
                &ctx,
                &placement_input,
                tiled,
                &mut self.collision.borrow_mut(),
                &mut new_queries,
            );
            for &si in &dirty_groups {
                let layer = &self.style.layers[rf.placed.layers[si].0];
                if !symbol::draw::collect_dirty_rects(
                    layer,
                    &ctx,
                    &rf.placed.layers[si].1,
                    &new_placements[si],
                    (w, h),
                    None,
                    rects,
                ) {
                    return false;
                }
                mark_group_query_dirty(rf, si);
            }
            for li in 0..rf.placed.layers.len() {
                if dirty_groups.contains(&li) {
                    continue;
                }
                let old_l = &old_placements[li];
                let new_l = &new_placements[li];
                let any_changed = old_l.len() != new_l.len() || old_l.iter().zip(new_l).any(|(a, b)| a != b);
                if !any_changed {
                    continue;
                }
                let layer = &self.style.layers[rf.placed.layers[li].0];
                let buckets = &rf.placed.layers[li].1;
                let changed = |bi: usize, ii: usize| {
                    old_l.get(bi).and_then(|v| v.get(ii)) != new_l.get(bi).and_then(|v| v.get(ii))
                };
                if !symbol::draw::collect_dirty_rects(layer, &ctx, buckets, old_l, (w, h), Some(&changed), rects) {
                    return false;
                }
                if !symbol::draw::collect_dirty_rects(layer, &ctx, buckets, new_l, (w, h), Some(&changed), rects) {
                    return false;
                }
                mark_group_query_dirty(rf, li);
            }
            rf.placed.placements = new_placements;
            rf.placed.queries = (!new_queries.is_empty()).then(|| Rc::new(new_queries));
        }
        coalesce_within_budget(rects, w, h)
    }

    /// How many layers can move with a whole-pixel pan. After the first
    /// symbol, only more symbols are allowed so a later opaque pass cannot
    /// bake pixels into the background. `direct` pans are anchored to a gesture.
    pub(super) fn scrollable_layers(&self, zoom: f64, direct: bool) -> Option<usize> {
        use expression::style::Paint;
        let vis_ctx = self.eval_context(zoom);
        let progressive = self.fades.is_some() || self.raster_fades.is_some();
        let mut stop = self.style.layers.len();
        let mut geometry = false;
        for (i, layer) in self.style.layers.iter().enumerate() {
            // A hidden symbol may still be fading out at this zoom.
            let symbol = layer.layer_type() == &LayerType::Symbol;
            if !(symbol && progressive) && layer.is_hidden(&vis_ctx) {
                continue;
            }
            if symbol {
                stop = stop.min(i);
                continue;
            }
            if i >= stop {
                return None;
            }
            geometry |= layer.layer_type() != &LayerType::Background;
            let props = layer.paint_properties();
            match layer.layer_type() {
                LayerType::Background => {
                    if props.is_set(Paint::BackgroundPattern) {
                        return None;
                    }
                }
                LayerType::Circle => {}
                LayerType::Fill => {
                    if (!direct && props.is_set(Paint::FillPattern)) || props.is_set(Paint::FillRoundedCornerDistance) {
                        return None;
                    }
                    // Only direct pans anchor the outline tie break to the gesture.
                    if progressive && !direct {
                        let aa = layer.paint(Paint::FillAntialias);
                        if !aa.is_constant() || aa.evaluate(&vis_ctx).is_truthy() {
                            return None;
                        }
                    }
                }
                LayerType::Line => {
                    // Direct pans compute stroke distances independently of clip edges.
                    if (progressive && !direct) || props.is_set(Paint::LinePattern) || props.is_set(Paint::LineGradient)
                    {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        (geometry || stop == self.style.layers.len()).then_some(stop)
    }

    /// Edited maps retain the full frame. Direct pixel pans can rebuild
    /// the picking index independently of the pixels below the symbols.
    pub(super) fn can_keep_background(&self, direct: bool) -> bool {
        !self.seen_interactive_edit && (direct || !self.queries_enabled)
    }

    pub(super) fn pan_scroll(&self, old: &Transform, (sx, sy): (isize, isize)) -> Option<Scroll> {
        // Reprojecting a snapped camera from lon/lat can leave a few billionths
        // of a pixel. Even that can change rounding on the rim of a circle.
        let new = &self.transform;
        if old.pan.is_none() && new.pan.is_none() && self.fades.is_none() && self.raster_fades.is_none() {
            return Some(Scroll::new((sx, sy)));
        }
        let exact = match (old.pan, new.pan) {
            (Some(a), Some(b)) => {
                a.origin == b.origin
                    && a.offset[0] as i64 - b.offset[0] as i64 == sx as i64
                    && a.offset[1] as i64 - b.offset[1] as i64 == sy as i64
            }
            (None, None) => {
                (old.center[0] - new.center[0]) * new.pixel_ratio == sx as f64
                    && (old.center[1] - new.center[1]) * new.pixel_ratio == sy as f64
            }
            _ => false,
        };
        if new.bearing_deg != 0.0 || !exact {
            return None;
        }
        let mut scroll = Scroll::new((sx, sy));
        let mut extra = [0usize; 4];
        for (id, src) in &self.sources {
            let size = match &src.data {
                Data::Tiled(tj) if src.kind == SourceKind::Vector => tj.tile_size,
                Data::GeoJson { .. } => 512.0,
                _ => continue,
            };
            let z = old.covering_zoom(size, false);
            let viewport = Self::viewport_box(old, z);
            let a = old.tile_bounds(z, viewport, [0.; 2])?;
            let b = new.tile_bounds(z, viewport, [0.; 2])?;
            if a == b {
                continue;
            }
            // Missing children can expose an entire fallback parent. Only
            // cross boundaries on the fixed grid with ordinary tile masks.
            if new.pan.is_none() || src.tiles.values().any(Option::is_none) {
                return None;
            }
            // Fills and lines are clipped to their unshifted tile masks,
            // regardless of width or translation. Circle centers belong to
            // a tile but their paint can extend across its boundary.
            let ctx = self.ctx_for(new);
            let vis = self.eval_context(new.zoom);
            let mut reach = 0_f64;
            for (i, layer) in self.style.layers.iter().enumerate() {
                if layer.layer_type() != &LayerType::Circle || layer.source() != Some(id) || layer.is_hidden(&vis) {
                    continue;
                }
                let (pad, tr) = render::constant_layer_paint_extent(
                    layer,
                    &ctx,
                    &render::dummy_tile(),
                    self.paint_transitions.has_layer(i),
                )?;
                reach = reach.max(pad + tr[0].abs().max(tr[1].abs()) * new.pixel_ratio);
            }
            // A changing tile lies outside the old or new viewport on
            // this side. Include the cover epsilon and output size rounding.
            let pad = (reach + viewport[0] + 0.5).ceil() as usize;
            for edge in 0..4 {
                if a[edge] != b[edge] {
                    extra[edge] = extra[edge].max(pad);
                }
            }
        }
        if extra != [0; 4] {
            for (edge, pad) in scroll.edges.iter_mut().zip(extra) {
                *edge = edge.checked_add(pad)?;
            }
            let [l, t, r, b] = scroll.edges;
            let w = (new.width * new.pixel_ratio).round() as usize;
            let h = (new.height * new.pixel_ratio).round() as usize;
            let overlap = w.checked_sub(l)?.checked_sub(r)? * h.checked_sub(t)?.checked_sub(b)?;
            if w * h - overlap > w * h / 2 {
                return None;
            }
        }
        Some(scroll)
    }

    // Check overlap before paying to retain the first frame of a pan.
    pub(super) fn scroll_blit_shift(&self, old_t: &Transform) -> Option<(isize, isize)> {
        let new_t = &self.transform;
        if old_t.zoom != new_t.zoom
            || old_t.bearing_deg != new_t.bearing_deg
            || old_t.pixel_ratio != new_t.pixel_ratio
            || old_t.width != new_t.width
            || old_t.height != new_t.height
            || old_t.identity != new_t.identity
        {
            return None;
        }
        let old_s = old_t.world_to_screen(old_t.center);
        let new_s = new_t.world_to_screen(old_t.center);
        let dx_f = new_s[0] - old_s[0];
        let dy_f = new_s[1] - old_s[1];
        if !(dx_f.is_finite() && dy_f.is_finite()) {
            return None;
        }
        let dx = dx_f.round();
        let dy = dy_f.round();
        if (dx_f - dx).abs() > 1e-4 || (dy_f - dy).abs() > 1e-4 {
            return None;
        }
        let (sx, sy) = (dx as isize, dy as isize);
        if sx == 0 && sy == 0 {
            return None;
        }
        let w = (new_t.width * new_t.pixel_ratio).round() as usize;
        let h = (new_t.height * new_t.pixel_ratio).round() as usize;
        let area = w.checked_mul(h)?;
        let (ax, ay) = (sx.unsigned_abs(), sy.unsigned_abs());
        if ax >= w || ay >= h {
            return None;
        }
        let overlap = (w - ax) * (h - ay);
        if area - overlap > area / 2 {
            return None;
        }
        Some((sx, sy))
    }

    /// Attempt to preserve a clean retained frame across a pure flat-Mercator integer-pixel pan
    /// by shifting `rf.pixels` in place and marking exposed or affected border strips as
    /// dirty rectangles. Returns `false` if any exactness precondition fails (dropping `rf` cleanly).
    pub(super) fn try_scroll_blit(&mut self, mut rf: Box<RetainedFrame>, scroll: Scroll) -> bool {
        if rf.dirty.is_some()
            || !rf.dirty_sources.is_empty()
            || !rf.dirty_query_layers.is_empty()
            // A progressive host creates both clocks even for solid vector layers.
            // Only scroll when neither clock has any history to advance.
            || self.fades.as_ref().is_some_and(|f| f.has_history())
            || self.raster_fades.as_ref().is_some_and(|f| f.pending || !f.rendered.is_empty() || !f.active.is_empty())
            || !self.can_record_dirty_on(&rf)
        {
            return false;
        }
        let new_t = &self.transform;
        let (w, h) = (rf.w, rf.h);
        rf.shift = scroll.delta.into();
        let rects = scroll.apply(Rc::make_mut(&mut rf.pixels).as_mut_slice(), w, h);
        rf.tile_id_indexes.clear();
        // Another set of tiles is in view, with other borders.
        rf.dems.clear();
        // Newly exposed tiles may contain features larger than previously observed data-driven sizes.
        rf.layer_max_pad.fill(f64::INFINITY);
        if self.queries_enabled {
            let vis_ctx = self.eval_context(new_t.zoom);
            for (i, layer) in self.style.layers.iter().enumerate() {
                if !layer.is_hidden(&vis_ctx) && query::supports_layer(layer.layer_type()) {
                    rf.dirty_query_layers.insert(i, DirtyFeatures::All);
                }
            }
        }
        self.finish_dirty_rects(rf, rects)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_regions<'a>(
        &'a self,
        target: &mut render::raster::Target,
        ctx: &render::Ctx,
        frame: &mut FrameTiles<'a>,
        placed: &symbol::fade::Placed,
        layer_max_pad: &[f64],
        rects: &[[usize; 4]],
        visible: &[bool],
        clear: Option<[u8; 4]>,
        mut raster_animation: Option<(&mut RasterFades, f64)>,
    ) {
        let (w, h) = (target.w, target.h);
        let clear_px = clear.unwrap_or_default();
        // With no dirty pixels, the previous raster cover is still visible but
        // no draw call will mark it for RasterFades::prune.
        if rects.is_empty()
            && let Some((fades, _)) = &mut raster_animation
        {
            for history in fades.rendered.values_mut() {
                history.drawn = true;
            }
        }
        let start_layer = usize::from(clear.is_some());
        // Clear before blending so no operation reads straight RGBA as premultiplied.
        for &rect in rects {
            let [x0, y0, x1, y1] = rect;
            for y in y0..y1 {
                let row = y * w;
                target.px[row + x0..row + x1].fill(clear_px);
            }
            target.clip = rect;
            for (i, layer) in self.style.layers.iter().enumerate().take(visible.len()).skip(start_layer) {
                if !visible[i] {
                    continue;
                }
                match layer.layer_type() {
                    LayerType::Background => {
                        let _ = render::draw_background(target, layer, ctx, render::Pass::All);
                    }
                    LayerType::Symbol => {
                        if let Some(si) = placed.leaders[layer.layout_zoom_group_index()] {
                            symbol::draw::draw_symbol_layer(
                                target,
                                layer,
                                ctx,
                                0.0,
                                &placed.layers[si].1,
                                &placed.placements[si],
                                #[cfg(feature = "scene-capture")]
                                None,
                            );
                        }
                    }
                    LayerType::Hillshade | LayerType::ColorRelief => {
                        if let Some(src) = layer.source().and_then(|s| self.sources.get(s)) {
                            let _ = self.draw_dem_layer(target, layer, ctx, src, w, h);
                        }
                    }
                    LayerType::Raster => {
                        if let Some(src) = layer.source().and_then(|s| self.sources.get(s))
                            && let Some(params) = render::raster_layer::RasterParams::new(layer, ctx)
                        {
                            let ra = raster_animation.as_mut().map(|(rf, ms)| (&mut **rf, *ms));
                            let _ = self.draw_raster(target, &params, ctx, src, i, ra);
                        }
                    }
                    LayerType::Fill | LayerType::Line | LayerType::Circle => {
                        if self.layer_opacity(layer).unwrap_or(1.0) == 0.0 {
                            continue;
                        }
                        let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else {
                            continue;
                        };
                        let resolved = frame.get(self, name, src);
                        let pad = layer_max_pad.get(i).copied().map(render::PaintPadHint::Clip);
                        self.with_tiles(resolved, ctx, src, layer, (w, h, rect), |tiles| {
                            self.draw_vector_layer(
                                target,
                                layer,
                                ctx,
                                src,
                                tiles,
                                render::Pass::All,
                                None,
                                pad,
                                #[cfg(feature = "scene-capture")]
                                None,
                            );
                        });
                    }
                    _ => {}
                }
            }
        }
    }

    pub(super) fn index_vector_layer(
        &self,
        index: &mut FeatureIndex,
        layer: &style::Layer,
        ctx: &render::Ctx,
        src: &Source,
        resolved: &ResolvedTiles,
        (w, h): (usize, usize),
    ) {
        let clip = [0, 0, w, h];
        index.begin_layer(layer, clip);
        self.with_tiles(resolved, ctx, src, layer, (w, h, clip), |tiles| {
            render::query_vector_layer(layer, ctx, tiles, clip, None, index);
        });
    }

    pub(super) fn render_dirty_regions(
        &mut self,
        mut rf: Box<RetainedFrame>,
        visible: &[bool],
        mut raster_animation: Option<(&mut RasterFades, f64)>,
        index: Option<Box<FeatureIndex>>,
    ) -> FrameOutput {
        let rects = rf.dirty.take().unwrap_or_default();
        let (w, h) = (rf.w, rf.h);
        let ctx = self.ctx();
        let clear = self.frame_clear(visible, &ctx, [w, h]);
        ctx.reuse_dem_tiles(std::mem::take(&mut rf.dems));
        // The host normally releases its output before drawing again.
        let pixels = Rc::make_mut(&mut rf.pixels);
        let mut target = render::raster::Target::from_pixels(w, h, std::mem::take(pixels));
        let mut frame = FrameTiles::default();
        self.paint_regions(
            &mut target,
            &ctx,
            &mut frame,
            &rf.placed,
            &rf.layer_max_pad,
            &rects,
            visible,
            clear,
            raster_animation.as_mut().map(|(rf, ms)| (&mut **rf, *ms)),
        );
        // Only completed frames contain straight RGBA. A scrolling background
        // still needs premultiplied pixels for the symbols drawn on top.
        for &rect in &rects {
            target.clip = rect;
            target.finish_clip(clear.is_some());
        }
        rf.dems = ctx.take_dem_tiles();
        if let Some(mut next_index) = index {
            let viewport_clip = [0, 0, w, h];
            next_index.set_clip(viewport_clip);
            let prev_layers = rf.query_layers.as_deref().unwrap_or(&[]);
            let mut next_query_layers = vec![None; self.style.layers.len()];
            for (i, layer) in self.style.layers.iter().enumerate() {
                if !visible[i] || !query::supports_layer(layer.layer_type()) {
                    continue;
                }
                let source_dirty = layer.source().and_then(|s| rf.dirty_sources.get(s));
                let prev_layer = prev_layers.get(i).and_then(|l| l.as_ref());
                let Some(dirty) = DirtyFeatures::for_layer(source_dirty, rf.dirty_query_layers.get_mut(&i)) else {
                    if let Some(prev) = prev_layer {
                        next_index.push_layer(std::sync::Arc::clone(prev));
                        next_query_layers[i] = Some(std::sync::Arc::clone(prev));
                    }
                    continue;
                };
                if self.layer_opacity(layer).unwrap_or(1.0) == 0.0 {
                    continue;
                }
                let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else {
                    continue;
                };
                let resolved = frame.get(self, name, src);
                let const_sort_key = match layer.layer_type() {
                    LayerType::Circle => layer.layout(expression::style::Layout::CircleSortKey).is_feature_constant(),
                    LayerType::Fill => layer.layout(expression::style::Layout::FillSortKey).is_feature_constant(),
                    LayerType::Line => layer.layout(expression::style::Layout::LineSortKey).is_feature_constant(),
                    _ => false,
                };
                let mut used_delta = false;
                if let (Some(prev), DirtyFeatures::Patched(patched)) = (prev_layer, dirty)
                    && const_sort_key
                {
                    self.with_tiles(resolved, &ctx, src, layer, (w, h, viewport_clip), |tiles| {
                        let tile_order: Vec<RenderTile> = tiles.iter().map(|tf| tf.tile).collect();
                        if let Some((base, existing_tombstones)) = prev.delta_base(&tile_order) {
                            let mut tombstones: hash::HashSet<(RenderTile, usize)> =
                                existing_tombstones.cloned().unwrap_or_default();
                            for &(tid, feat_idx) in patched {
                                for &rt in &tile_order {
                                    if rt.canonical == tid {
                                        tombstones.insert((rt, feat_idx));
                                    }
                                }
                            }
                            if tombstones.len() <= 64 {
                                let mut subset: Vec<(RenderTile, usize)> = tombstones.iter().copied().collect();
                                let rank =
                                    |tile: RenderTile| tile_order.iter().position(|&t| t == tile).unwrap_or(usize::MAX);
                                // Bounded to <= 64 items; insertion sort avoids a dedicated ipnsort instantiation.
                                for i in 1..subset.len() {
                                    let item = subset[i];
                                    let key = (rank(item.0), item.1);
                                    let mut j = i;
                                    while j > 0 && (rank(subset[j - 1].0), subset[j - 1].1) > key {
                                        subset[j] = subset[j - 1];
                                        j -= 1;
                                    }
                                    subset[j] = item;
                                }
                                next_index.begin_delta_layer(layer, viewport_clip, base, tile_order, tombstones);
                                render::query_vector_layer(
                                    layer,
                                    &ctx,
                                    tiles,
                                    viewport_clip,
                                    Some(&subset),
                                    &mut next_index,
                                );
                                used_delta = true;
                            }
                        }
                    });
                }
                if !used_delta {
                    if layer.layer_type() == &LayerType::Symbol {
                        if let Some(si) = rf.placed.leaders[layer.layout_zoom_group_index()]
                            && let Some(boxes) = rf.placed.queries.as_ref().and_then(|rows| rows.get(si))
                        {
                            let buckets = &rf.placed.layers[si].1;
                            next_index.begin_layer(layer, viewport_clip);
                            next_index.symbols(&ctx, (w, h), buckets, boxes, &|bi| {
                                let (tile, layers, _) = resolved.layers.get(bi)?;
                                debug_assert_eq!(*tile, buckets[bi].tile);
                                self.source_layer(src, layer, layers.as_ref())
                            });
                        }
                    } else {
                        self.index_vector_layer(&mut next_index, layer, &ctx, src, resolved, (w, h));
                    }
                }
                if let Some(built) = next_index.finish_layer() {
                    next_query_layers[i] = Some(built);
                }
            }
            next_index.finish();
            rf.query_layers = Some(next_query_layers);
            self.feature_index = Some(next_index);
        } else {
            rf.query_layers = None;
            self.feature_index = None;
        }
        *pixels = target.px;
        let update = FrameUpdate { shift: std::mem::take(&mut rf.shift), rects };
        let rgba = FrameOutput::Retained(Rc::clone(&rf.pixels), Some(update));
        rf.dirty_sources.clear();
        rf.dirty_query_layers.clear();
        // Partial redraws reuse settled placement, but repainting can resolve new raster tiles.
        if RetainedFrame::fades_settled(None, raster_animation.map(|(rf, _)| &*rf)) {
            self.retained_frame = Some(rf);
        }
        self.last_frame_used_depth = false;
        rgba
    }

    /// Settled straight-RGBA pixels currently retained by this renderer, if clean and matching its dimensions.
    pub fn retained_rgba(&self) -> Option<(&[u8], u32, u32)> {
        let rf = self.retained_frame.as_ref()?;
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

        let mut rects = (0..8).map(|x| [x * 2, 0, x * 2 + 1, 1]).collect();
        assert!(super::coalesce_within_budget(&mut rects, 20, 20));
        rects.push([16, 0, 17, 1]);
        assert!(!super::coalesce_within_budget(&mut rects, 20, 20));
    }

    #[test]
    fn source_patches_stay_shared_when_a_layer_exceeds_the_budget() {
        use super::{DirtyFeatures, TileId};
        const TILE: TileId = TileId { z: 0, x: 0, y: 0 };
        let source = DirtyFeatures::Patched(vec![(TILE, 0), (TILE, 1)]);
        let mut large = DirtyFeatures::Patched((2..33).map(|i| (TILE, i)).collect());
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
        assert!(r.retained_frame.is_none());
        let mut revision = r.sync_feature_states_json(0, large).unwrap();
        let big = draw(&mut r);
        assert_ne!(small.0, big.0);
        assert_ne!(small.1, big.1);

        // Neither a stale patch nor a semantic no-op should dirty the settled frame.
        assert_eq!(r.sync_feature_states_json(revision + 1, "[]").unwrap(), 0);
        revision = r.sync_feature_states_json(revision, large).unwrap();
        assert!(r.retained_frame.as_ref().unwrap().dirty.is_none());
        r.sync_feature_states_json(revision, r#"[{"source":"s","id":1,"state":null}]"#).unwrap();
        assert!(r.retained_frame.as_ref().unwrap().dirty.is_some());
        assert_eq!(draw(&mut r), small);

        let mut state = expression::Object::new();
        state.insert("large".into(), expression::Value::Bool(true));
        r.set_feature_state("s", None, "1", &state);
        assert_eq!(draw(&mut r), big);
        r.remove_feature_state("s", None, Some("1"), Some("large"));
        assert!(r.retained_frame.as_ref().unwrap().dirty.is_some());
        assert_eq!(draw(&mut r), small);
        r.set_feature_states_json(Some(large)).unwrap();
        assert_eq!(draw(&mut r), big);
        r.clear_feature_states();
        assert!(r.retained_frame.as_ref().unwrap().dirty.is_some());
        assert_eq!(draw(&mut r), small);

        // An unbounded removal invalidates the whole frame, but retention stays enabled.
        r.set_feature_states_json(Some(large)).unwrap();
        r.remove_feature_state("s", None, None, None);
        assert!(r.retained_frame.is_none());
        assert!(r.retained_rgba().is_none());
        assert_eq!(draw(&mut r), small);
        assert!(r.retained_frame.is_some());
        assert_eq!(r.retained_rgba().map(|(b, w, h)| (b.to_vec(), w, h)), Some((small.0.clone(), 256, 256)));
        r.set_feature_states_json(Some(large)).unwrap();
        assert!(r.retained_rgba().is_none());
    }
}
