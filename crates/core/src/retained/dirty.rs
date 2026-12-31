//! Dirty-rectangle recording for interactive edits (recolors, GeoJSON updates, feature-state
//! changes) and incremental symbol re-placement on a retained frame.

use super::{DirtyFeatures, RetainedFrame, TileFeatureIdIndex, TileIdIndexKey, bounding_rect, coalesce_within_budget};
use crate::{
    FeatureStateKey, FrameTiles, HashMap, LayerType, MAX_DIRTY_CHANGES, Rc, Renderer, ResolvedTiles, Source, TileId,
    expression, geojson, mvt, render, style, symbol,
};

/// Repaint the common bounds of a recolored layer with more shapes in view than this.
const MAX_RECOLORED_RECTS: usize = 32;

/// Look for edited features by scanning tiles up to this many features. More use an ID index
/// for `feature-state`, and redraw the frame for GeoJSON.
const MAX_SCANNED_FEATURES: usize = 256;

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

impl Renderer {
    /// Record where the fill, line and circle layers at `layers` paint, after a change that only
    /// [recolors](crate::transition::recolors) them. Returns `false` if the frame must be redrawn.
    pub(crate) fn record_recolor_dirty(&mut self, layers: &[usize]) -> bool {
        let Some(mut rf) = self.kept.take_retained() else {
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
        self.finish_dirty_rects(rf, rects)
    }

    /// Record conservative screen-space dirty rectangles for an inline GeoJSON edit on a
    /// retained fixed-camera frame. Returns `false` when the renderer must fall back to a
    /// full redraw.
    pub(crate) fn record_geojson_dirty(&mut self, source_id: &str, dirty_bounds: &[[f64; 4]]) -> bool {
        self.record_patched_geojson_dirty(source_id, dirty_bounds, None)
    }

    /// Like `record_geojson_dirty`. With `patched_features`, only those features of the source's
    /// tiles changed, and its query layers can be updated instead of rebuilt.
    pub(crate) fn record_patched_geojson_dirty(
        &mut self,
        source_id: &str,
        dirty_bounds: &[[f64; 4]],
        patched_features: Option<Vec<(TileId, usize)>>,
    ) -> bool {
        let Some(mut rf) = self.kept.take_retained() else {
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
        if changed.is_empty() || self.kept.retained().is_none() {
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
        if changed.len() > MAX_DIRTY_CHANGES {
            return false;
        }
        let Some(mut rf) = self.kept.take_retained() else {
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
        // The labels are placed again, and changing a shared placement would copy it.
        self.last_placement.take();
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
            // Nothing else may hold the buckets whose labels are replaced.
            rf.placed.layers[si].1.clear();
            let layer = &self.style.layers[index];
            let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else {
                return false;
            };
            let builder = symbol::layout::Builder {
                layer,
                ctx: &ctx,
                glyphs: &self.glyphs.store,
                tiled,
                reuse_shaping: false,
                #[cfg(feature = "scene-capture")]
                retain_text: false,
            };
            let mut layout = builder.buckets();
            let dynamic =
                layer.filter().is_some_and(|f| f.dependencies().contains(expression::analysis::Dependencies::BEARING));
            let mut buckets = Vec::new();
            for (rt, tl, tile_buckets) in &frame.get(self, name, src).layers {
                let rt = *rt;
                let l = self.source_layer(src, layer, tl.as_ref()).unwrap_or(&empty);
                let key = self.symbol_key(layer, rt, tl.as_ref());
                let tf = render::TileFeatures {
                    tile: rt,
                    mask: &no_mask,
                    layer: l,
                    buckets: (!dynamic).then_some(tile_buckets),
                };
                let replaced = self.replace_edited_labels(&mut layout, &tf, key, index);
                buckets.push(replaced.unwrap_or_else(|| {
                    tf.bucket_keyed(key, || {
                        let mut bucket = layout.build(&tf, None);
                        // So that the next edit can replace labels in it.
                        bucket.glyph_layer = self.glyphs_resolved().then_some(index);
                        bucket
                    })
                }));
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
            let inputs = symbol::placement::Inputs::new(&ctx, &placement_input, tiled);
            let mut new_placements = symbol::placement::place(
                &ctx,
                &placement_input,
                &inputs,
                &mut self.collision.borrow_mut(),
                &mut queries,
                false,
            )
            .placements;
            for (k, &si) in dirty_groups.iter().enumerate() {
                Rc::make_mut(&mut rf.placed.placements)[si] = std::mem::take(&mut new_placements[k]);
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
            let inputs = symbol::placement::Inputs::new(&ctx, &placement_input, tiled);
            let new_placements = symbol::placement::place(
                &ctx,
                &placement_input,
                &inputs,
                &mut self.collision.borrow_mut(),
                &mut new_queries,
                false,
            )
            .placements;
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
            rf.placed.placements = Rc::new(new_placements);
            rf.placed.queries = (!new_queries.is_empty()).then(|| Rc::new(new_queries));
        }
        coalesce_within_budget(rects, w, h)
    }
}
