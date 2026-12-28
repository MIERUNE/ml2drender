//! Plan partial redraws of a settled frame. Edits contribute conservative bounds,
//! symbol placement refines them at draw time, and a pan can reuse an exact
//! integer-pixel overlap. If the bounds or the cost are uncertain, redraw in full.
//! The renderer owns the pixel buffer and replays the accepted rectangles.

use super::{
    DirtyFeatures, FeatureStateKey, FrameTiles, HashMap, LayerType, MAX_DIRTY_STATES, Rc, Renderer, ResolvedTiles,
    RetainedFrame, Source, TileId, Transform, expression, layer_reads_feature_state, mvt, mvt_feature_state_key,
    render, style, symbol,
};

/// Lazy feature-state ID → `(tile_index, feature_index)` lookup over raw resolved tiles for one
/// `(source, source_layer, promote_id)` on a settled fixed-camera frame.
///
/// Kept completely separate from `query::LayerIndex` (which clips to picking bounds and omits
/// offscreen miter spikes, fill AA outlines, and hidden features). Built only on the first
/// `feature-state` lookup when a source layer has > 256 features across the current viewport.
pub(super) struct TileFeatureIdIndex {
    mvt: HashMap<u64, Vec<(u16, u32)>>,
    strings: HashMap<String, Vec<(u16, u32)>>,
}

pub(super) type TileIdIndexKey = (String, Option<String>, Option<String>);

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

/// Look for edited features by scanning tiles up to this many features. More use an ID index
/// for `feature-state`, and redraw the frame for GeoJSON.
const MAX_SCANNED_FEATURES: usize = 256;

/// Merge the rectangles. Whether few and small enough remain to redraw only them in a `w` x `h` frame.
pub(super) fn coalesce_within_budget(rects: &mut Vec<[usize; 4]>, w: usize, h: usize) -> bool {
    coalesce_dirty_rects(rects);
    let area: usize = rects.iter().map(|r| (r[2] - r[0]) * (r[3] - r[1])).sum();
    rects.len() <= 8 && area <= w * h / 2
}

impl DirtyFeatures {
    const MAX_PATCHES: usize = 32;

    fn record<K: Eq + std::hash::Hash>(map: &mut HashMap<K, Self>, key: K, patched: Option<Vec<(TileId, usize)>>) {
        let change = patched.map_or(Self::All, Self::Patched);
        if let Some(existing) = map.get_mut(&key) {
            existing.include(&change);
        } else {
            let over_budget = matches!(&change, Self::Patched(slots) if slots.len() > Self::MAX_PATCHES);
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
                if slots.len() == Self::MAX_PATCHES {
                    *self = Self::All;
                    return;
                }
                slots.push(slot);
            }
        }
    }

    /// Source edits apply to every layer. The layer's own edits are consumed once,
    /// so use their storage for the union and leave the shared source list intact.
    pub(super) fn for_layer<'a>(source: Option<&'a Self>, layer: Option<&'a mut Self>) -> Option<&'a Self> {
        let Some(layer) = layer else { return source };
        if let Some(source) = source {
            layer.include(source);
        }
        Some(layer)
    }
}

impl Renderer {
    /// Like `record_geojson_dirty`. With `patched_features`, only those features of the source's
    /// tiles changed, and its query layers can be updated instead of rebuilt.
    pub(crate) fn record_patched_geojson_dirty(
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
    pub(super) fn has_feature_state_size_layer(&self, changed: &[FeatureStateKey]) -> bool {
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
    pub(super) fn record_feature_state_dirty(&mut self, changed: &[FeatureStateKey]) -> bool {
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
    pub(super) fn update_dirty_symbols(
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

    /// Whether every visible style layer at the current zoom is eligible for exact integer-pixel
    /// scroll blitting (solid background, solid fill, solid line, or circle — no symbols, rasters,
    /// DEMs, heatmaps, patterns, gradients, or rounded fill corners).
    pub(super) fn scroll_blit_layers_eligible(&self) -> bool {
        use expression::style::Paint;
        let vis_ctx = self.eval_context(self.transform.zoom);
        for layer in &self.style.layers {
            if layer.is_hidden(&vis_ctx) {
                continue;
            }
            let props = layer.paint_properties();
            match layer.layer_type() {
                LayerType::Background => {
                    if props.is_set(Paint::BackgroundPattern) {
                        return false;
                    }
                }
                LayerType::Circle => {}
                LayerType::Fill => {
                    if props.is_set(Paint::FillPattern) || props.is_set(Paint::FillRoundedCornerDistance) {
                        return false;
                    }
                }
                LayerType::Line => {
                    if props.is_set(Paint::LinePattern) || props.is_set(Paint::LineGradient) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        true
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
}

#[cfg(test)]
mod tests {
    use super::*;

    const TILE: TileId = TileId { z: 0, x: 0, y: 0 };

    #[test]
    fn source_patches_stay_shared_when_a_layer_exceeds_the_budget() {
        let source = DirtyFeatures::Patched(vec![(TILE, 0), (TILE, 1)]);
        let slots = |start| DirtyFeatures::Patched((start..33).map(|i| (TILE, i)).collect());
        let mut large = slots(2);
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
    fn repeated_edits_count_each_slot_once_and_never_downgrade_a_rebuild() {
        let mut edits = HashMap::default();
        DirtyFeatures::record(&mut edits, 0, Some((0..31).map(|i| (TILE, i)).collect()));
        DirtyFeatures::record(&mut edits, 0, Some(vec![(TILE, 30), (TILE, 31)]));
        assert!(matches!(&edits[&0], DirtyFeatures::Patched(slots) if slots.len() == 32));
        DirtyFeatures::record(&mut edits, 0, Some(vec![(TILE, 32)]));
        assert!(matches!(edits[&0], DirtyFeatures::All));
        DirtyFeatures::record(&mut edits, 0, Some(vec![(TILE, 1)]));
        assert!(matches!(edits[&0], DirtyFeatures::All));

        DirtyFeatures::record(&mut edits, 1, Some((0..33).map(|i| (TILE, i)).collect()));
        assert!(matches!(edits[&1], DirtyFeatures::All));
        DirtyFeatures::record(&mut edits, 2, Some(vec![(TILE, 0)]));
        DirtyFeatures::record(&mut edits, 2, None);
        assert!(matches!(edits[&2], DirtyFeatures::All));
    }

    #[test]
    fn budget_counts_merged_area_without_filling_pan_corners() {
        let mut strips = vec![[0, 0, 10, 2], [0, 2, 2, 10]];
        assert!(coalesce_within_budget(&mut strips, 10, 10));
        assert_eq!(strips.len(), 2);
        let mut half = vec![[0, 0, 4, 10], [3, 0, 5, 10]];
        assert!(coalesce_within_budget(&mut half, 10, 10));
        assert_eq!(half, [[0, 0, 5, 10]]);
        half.push([5, 0, 6, 10]);
        assert!(!coalesce_within_budget(&mut half, 10, 10));
    }
}
