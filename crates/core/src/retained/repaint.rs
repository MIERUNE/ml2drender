//! Partial dirty-region repainting and delta feature-index updates on a retained frame.

use super::{DirtyFeatures, MAX_QUERY_DELTA, RetainedFrame};
use crate::{
    FeatureIndex, FrameOutput, FrameTiles, FrameUpdate, RasterFades, Rc, RenderTile, Renderer, ResolvedTiles, Source,
    hash, layer_draw::LayerInput, query, render, style, symbol,
};

impl Renderer {
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn paint_regions<'a>(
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
        let w = target.w;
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
                self.draw_layer(
                    target,
                    ctx,
                    frame,
                    placed,
                    i,
                    layer,
                    raster_animation.as_mut().map(|(rf, ms)| (&mut **rf, *ms)),
                    crate::LayerPass::Region { pad: layer_max_pad.get(i).copied() },
                );
            }
        }
    }

    pub(crate) fn index_vector_layer(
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
            #[cfg(feature = "cpu-extrusion")]
            if *layer.layer_type() == crate::LayerType::FillExtrusion {
                return render::extrusion::query(layer, ctx, tiles, clip, !ctx.tiled, index);
            }
            render::query_vector_layer(layer, ctx, tiles, clip, None, index);
        });
    }

    pub(crate) fn render_dirty_regions(
        &mut self,
        mut rf: Box<RetainedFrame>,
        visible: &[bool],
        mut raster_animation: Option<(&mut RasterFades, f64)>,
        index: Option<Box<FeatureIndex>>,
    ) -> FrameOutput {
        let rects = rf.dirty.take().unwrap_or_default();
        let (w, h) = (rf.w, rf.h);
        // A shifted frame replaces the hits of every layer.
        if !self.camera_moved {
            self.settle_hits_with(Some(&mut rf));
            // Edit deltas use viewport coordinates. Rebuild the vector hits once
            // when leaving a padded pan, without touching old snapshots.
            if rf.pan_hits.take().is_some_and(|p| p.is_padded()) {
                for (i, layer) in self.style.layers.iter().enumerate() {
                    if query::supports_layer(layer.layer_type()) {
                        rf.dirty_query_layers.insert(i, DirtyFeatures::All);
                    }
                }
            }
        }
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
            next_index.defer = self.can_defer_hits();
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
                let (name, src) = match self.layer_input(layer, Some(&rf.placed)) {
                    Some(LayerInput::Features { name, src }) => (name, src),
                    Some(LayerInput::Symbols { placed, group }) => {
                        // Symbol hits come from placement boxes, never from a geometry delta.
                        self.index_symbols(
                            &mut next_index,
                            layer,
                            &ctx,
                            &mut frame,
                            (placed, group),
                            ((w, h), viewport_clip),
                        );
                        next_query_layers[i] = next_index.finish_layer();
                        continue;
                    }
                    _ => continue,
                };
                let resolved = frame.get(self, name, src);
                let const_sort_key = render::LayerPaintSpec::for_type(layer.layer_type())
                    .is_some_and(|spec| layer.layout(spec.sort_key).is_feature_constant());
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
                            if tombstones.len() <= MAX_QUERY_DELTA {
                                let mut subset: Vec<(RenderTile, usize)> = tombstones.iter().copied().collect();
                                let rank =
                                    |tile: RenderTile| tile_order.iter().position(|&t| t == tile).unwrap_or(usize::MAX);
                                // Bounded to MAX_QUERY_DELTA items; insertion sort avoids a dedicated ipnsort instantiation.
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
                if !used_delta && !next_index.skip(i) {
                    self.index_vector_layer(&mut next_index, layer, &ctx, src, resolved, (w, h));
                }
                if let Some(built) = next_index.finish_layer() {
                    next_query_layers[i] = Some(built);
                }
            }
            next_index.finish();
            rf.query_layers = Some(next_query_layers);
            let inputs = self.defer_hits(&mut next_index, (ctx.transform, (w, h), true), frame, rf.shift != [0, 0]);
            self.keep_hit_inputs(inputs);
            self.store_feature_index(Some(next_index));
        } else {
            rf.query_layers = None;
            self.store_feature_index(None);
        }
        *pixels = target.px.data;
        let update = FrameUpdate { shift: std::mem::take(&mut rf.shift), rects };
        let rgba = FrameOutput::Retained(Rc::clone(&rf.pixels), Some(update));
        rf.dirty_sources.clear();
        rf.dirty_query_layers.clear();
        // Partial redraws reuse settled placement, but repainting can resolve new raster tiles.
        if RetainedFrame::fades_settled(None, raster_animation.map(|(rf, _)| &*rf)) {
            self.kept.settle(rf);
        }
        self.output_space.record_depth(false);
        rgba
    }
}
