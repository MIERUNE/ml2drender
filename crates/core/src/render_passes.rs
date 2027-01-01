//! Frame-level render passes on [`Renderer`]: symbol placement, opaque occlusion,
//! bucket lifetime release, atmosphere, and raster/DEM layer drawing.

use std::rc::Rc;

use crate::expression::style::LayerType;
use crate::hash::HashMap;
use crate::raster_fades::RasterFades;
use crate::render::raster_layer::ParentFade;
use crate::source::{Data, Source, TileData};
use crate::tile::{RenderTile, TileId};
use crate::{
    ActiveProjection, FeatureIndex, FrameTiles, Renderer, expression, image_tile, image_warp, mvt, render, reproject,
    source, style, symbol, tile,
};

/// The last placement of labels, for frames that change none of its inputs, such as a new color.
pub(crate) struct LastPlacement {
    inputs: symbol::placement::Inputs,
    placements: Rc<Vec<Vec<Vec<symbol::placement::InstancePlacement>>>>,
    queries: Option<Rc<Vec<Vec<symbol::placement::QueryBoxes>>>>,
    #[cfg(feature = "gpu-prototype")]
    shown: Rc<Vec<symbol::placement::Shown>>,
}

#[cfg(all(test, feature = "gpu-prototype"))]
impl LastPlacement {
    pub(crate) fn instances(&self) -> usize {
        self.placements.iter().flatten().map(Vec::len).sum()
    }
}

impl Renderer {
    /// Draws a tiled raster or an image straight into the projected picture. Returns whether the
    /// source is one of these, even if nothing was visible.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_projected_raster(
        &self,
        target: &mut render::raster::Target,
        warp: &reproject::Warp,
        src: &Source,
        layer_index: usize,
        params: &render::raster_layer::RasterParams,
        blend: render::raster::LayerBlend,
        raster_animation: Option<(&mut RasterFades, f64)>,
    ) -> bool {
        use render::raster_layer::{draw_direct_image, draw_direct_tiled};
        match &src.data {
            Data::Tiled(_) => {
                let (resolved, fades) = self.resolve_raster(src, layer_index, params.fade_duration, raster_animation);
                let tiles: Vec<_> = resolved
                    .iter()
                    .filter_map(|(_, id)| match src.tile(id) {
                        Some(Some(TileData::Raster(tex))) => Some((*id, tex.as_ref())),
                        _ => None,
                    })
                    .collect();
                target.draw_blended(blend, |dst| draw_direct_tiled(dst, warp, &tiles, params, &fades));
            }
            Data::Image { coordinates, texture: Some(Some(tex)), .. } => {
                let corners = coordinates.map(|c| [tile::mercator_x(c[0]), tile::mercator_y(c[1])]);
                let warp_params = image_warp(&corners);
                target.draw_blended(blend, |dst| draw_direct_image(dst, warp, corners, warp_params, tex, params));
            }
            _ => return false,
        }
        true
    }

    /// The sky and glow around a globe, including while a removed one fades out.
    pub(crate) fn draw_atmosphere(&self, target: &mut render::raster::Target, warp: &reproject::Warp, zoom: f64) {
        self.with_atmosphere(zoom, |atmosphere, view, env, departing| {
            atmosphere.draw(target, view, warp, env, &self.paint_transitions, departing, self.keep_buckets);
        });
    }

    /// The same for a GPU.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn air(&self, warp: &reproject::Warp, zoom: f64) -> Option<render::atmosphere::Air> {
        self.with_atmosphere(zoom, |atmosphere, view, env, departing| {
            atmosphere.air(view, warp, env, &self.paint_transitions, departing)
        })?
    }

    fn with_atmosphere<R>(
        &self,
        zoom: f64,
        f: impl FnOnce(&render::atmosphere::Atmosphere, &crate::View, &expression::Environment<'_>, bool) -> R,
    ) -> Option<R> {
        let Some(ActiveProjection::Globe { view, .. }) = self.projection.active() else { return None };
        let current = self.style.atmosphere.as_ref();
        let atmosphere = current.or(self.paint_transitions.departing_atmosphere())?;
        let mut env = expression::Environment::at_zoom(zoom);
        if let Some(state) = &self.global_state {
            env = env.with_global_state(state.clone());
        }
        Some(f(atmosphere, view, &env, current.is_none()))
    }

    /// Without `keep_buckets`: the last layer drawing each (source, layout group)'s buckets, and
    /// whether any of these layers rounds its corners.
    pub(crate) fn last_bucket_use(&self, visible: &[bool]) -> HashMap<(&str, usize), (usize, bool)> {
        let mut last: HashMap<(&str, usize), (usize, bool)> = HashMap::default();
        if self.keep_buckets {
            return last;
        }
        for (i, layer) in self.style.layers.iter().enumerate() {
            if visible[i]
                && crate::layer_traits::traits(layer.layer_type()).keeps_mesh
                && self.layer_opacity(layer) != Some(0.0)
                && let Some(src) = layer.source()
            {
                let entry = last.entry((src, layer.bucket_id)).or_default();
                entry.0 = i;
                entry.1 |= *layer.layer_type() == LayerType::Fill
                    && layer.paint_properties().is_set(expression::style::Paint::FillRoundedCornerDistance);
            }
        }
        last
    }

    /// Frees the buckets of a layout group once its last layer is drawn.
    pub(crate) fn release_buckets(src: &Source, layer: &style::Layer, ctx: &render::Ctx, rounded: bool) {
        use render::BucketKey;
        ctx.release_clipped_fills(layer.bucket_id);
        let Some(buckets_map) = src.buckets() else { return };
        let key = BucketKey::geometry(layer, ctx);
        for buckets in buckets_map.borrow().values() {
            buckets.borrow_mut().retain(|k, _| match k {
                BucketKey::Globe { layout, .. } => *layout != layer.bucket_id,
                BucketKey::RoundedFill { layout, .. } if rounded => *layout != layer.bucket_id,
                _ => *k != key,
            });
        }
    }

    /// Adds the placed icons and labels of a layer to the query index.
    pub(crate) fn index_symbols<'a>(
        &'a self,
        index: &mut FeatureIndex,
        layer: &style::Layer,
        ctx: &render::Ctx,
        frame: &mut FrameTiles<'a>,
        (placed, group): (&symbol::fade::Placed, usize),
        (size, clip): ((usize, usize), [usize; 4]),
    ) {
        let Some(boxes) = placed.queries.as_ref().and_then(|rows| rows.get(group)) else { return };
        let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else { return };
        let resolved = frame.get(self, name, src);
        let buckets = &placed.layers[group].1;
        index.begin_layer(layer, clip);
        index.symbols(ctx, size, buckets, boxes, &|bi| {
            let (tile, layers, _) = resolved.layers.get(bi)?;
            debug_assert_eq!(*tile, buckets[bi].tile);
            self.source_layer(src, layer, layers.as_ref())
        });
    }

    /// Lays out (or reuses) the symbol buckets of all symbol layers and places them, from the top
    /// layer down. Layers with identical layout share their leader's buckets. `remember` keeps the
    /// placement for the next frame, whose labels may be the same.
    pub(crate) fn place_symbols<'a>(
        &'a self,
        ctx: &render::Ctx,
        frame: &mut FrameTiles<'a>,
        remember: bool,
    ) -> symbol::fade::Placed {
        let t = ctx.transform;
        let empty = mvt::Layer { name: String::new(), extent: 4096, features: vec![] };
        // Symbols are laid out and placed for all layers before drawing (placement runs from
        // the top layer down).
        let no_mask = render::raster::Mask::empty();
        // Layers with identical layout share one bucket (`groupByLayout`): it is laid out and
        // placed once, for the first layer, and drawn by each with its own paint.
        let mut symbol_layers = Vec::new();
        // The VM indexes resolved layout groups in the full compiled layer list.
        let mut leaders = vec![None; self.style.layers.len()];
        // The first preview consumes the pending labels without copying. Only
        // a second preview at this camera justifies keeping them across PBF deliveries.
        let mut retain_labels = false;
        let mut labels = self.glyphs.plan_mut().as_mut().map(|plan| {
            if self.glyph_preview && self.keep_buckets && self.export.is_none() && !self.glyphs.store.has_faces() {
                retain_labels = std::mem::replace(&mut plan.previewed, true);
            }
            std::mem::take(&mut plan.labels)
        });
        let glyphs_resolved = self.glyphs_resolved();
        let eval_ctx = self.eval_context(t.zoom);
        for &(index, group) in &self.style.symbols {
            let layer = &self.style.layers[index];
            if layer.is_hidden(&eval_ctx) {
                continue;
            }
            let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else { continue };
            if leaders[group].is_some() {
                continue;
            }
            leaders[group] = Some(symbol_layers.len());
            let tiled = self.tiled();
            let builder = symbol::layout::Builder {
                layer,
                ctx,
                glyphs: &self.glyphs.store,
                tiled,
                reuse_shaping: glyphs_resolved && !self.glyphs.store.has_faces(),
                #[cfg(feature = "scene-capture")]
                retain_text: self.scene_capture,
            };
            let mut layout = builder.buckets();
            let mut buckets = Vec::new();
            // A bearing filter changes bucket membership as the camera turns. Avoid
            // caching a stale selection or accumulating one bucket per angle.
            let dynamic =
                layer.filter().is_some_and(|f| f.dependencies().contains(expression::analysis::Dependencies::BEARING));
            for (rt, tl, tile_buckets) in &frame.get(self, name, src).layers {
                let rt = *rt;
                let l = self.source_layer(src, layer, tl.as_ref()).unwrap_or(&empty);
                let key = self.symbol_key(layer, rt, tl.as_ref());
                // Use completed symbols but never insert incomplete layouts
                // into the cache shared by glyph-only previews.
                let readable = !dynamic
                    && (!self.glyph_preview
                        || (tile_buckets.borrow().get(&key))
                            .and_then(|b| b.downcast_ref::<symbol::layout::SymbolBucket>())
                            .is_some_and(|b| !b.edits.is_stale()));
                let tf = render::TileFeatures {
                    tile: rt,
                    mask: &no_mask,
                    layer: l,
                    buckets: readable.then_some(tile_buckets),
                };
                // The layout is camera-independent except for the world copy (in its tile) and the
                // pixel ratio (icon scaling and the sprite); placement is redone each render.
                let replaced = readable.then(|| self.replace_edited_labels(&mut layout, &tf, key, index)).flatten();
                buckets.push(replaced.unwrap_or_else(|| {
                    tf.bucket_keyed(key, || {
                        let prepared = labels.as_mut().and_then(|map| {
                            // Prepared features have no scaled geometry. Avoid cloning
                            // retained spatial inputs or mutable export data.
                            if retain_labels && !dynamic && !src.all_layers() && !layer.needs_geometry() {
                                let cached = map.entry((index, rt)).or_insert_with(|| layout.prepare_labels(&tf));
                                Some(cached.clone())
                            } else {
                                map.remove(&(index, rt))
                            }
                        });
                        let mut bucket = layout.build(&tf, prepared);
                        bucket.glyph_layer = glyphs_resolved.then_some(index);
                        bucket
                    })
                }));
            }

            symbol_layers.push((index, buckets));
        }
        if retain_labels
            && let Some(labels) = labels
            && let Some(plan) = self.glyphs.plan_mut().as_mut()
        {
            plan.labels = labels;
        }
        let placement_input = self.placement_input(&symbol_layers);
        let inputs = symbol::placement::Inputs::new(ctx, &placement_input, self.tiled());
        let last = self.last_placement.take();
        // Reports, the overlay and character cells need more than the result.
        #[cfg(feature = "label-reports")]
        let plain = !self.label_reports;
        #[cfg(not(feature = "label-reports"))]
        let plain = true;
        #[cfg(feature = "scene-capture")]
        let plain = plain && ctx.cells.is_none();
        let plain = plain && !self.collision_debug;
        if let Some(last) = last
            && plain
            && last.queries.is_some() == self.queries_enabled
            && last.inputs == inputs
        {
            #[cfg(test)]
            crate::cache_profile::record(|c| c.reused_placements += 1);
            let (placements, queries) = (Rc::clone(&last.placements), last.queries.clone());
            #[cfg(feature = "gpu-prototype")]
            let shown = Rc::clone(&last.shown);
            if remember {
                self.last_placement.replace(Some(last));
            }
            return symbol::fade::Placed {
                layers: symbol_layers,
                leaders,
                placements,
                debug: Vec::new(),
                queries,
                #[cfg(feature = "gpu-prototype")]
                shown,
            };
        }
        let mut queries: Vec<_> = if self.queries_enabled {
            symbol_layers.iter().map(|(_, b)| vec![Vec::new(); b.len()]).collect()
        } else {
            Vec::new()
        };
        let symbol::placement::Outcome {
            placements,
            debug,
            #[cfg(feature = "gpu-prototype")]
            shown,
        } = symbol::placement::place(
            ctx,
            &placement_input,
            &inputs,
            &mut self.collision.borrow_mut(),
            &mut queries,
            plain && self.keep_buckets,
        );
        #[cfg(test)]
        if plain && self.keep_buckets {
            // Leaving labels out must not change anything.
            let work = crate::cache_profile::WORK.get();
            let mut all: Vec<_> = queries.iter().map(|b| vec![Vec::new(); b.len()]).collect();
            let complete = symbol::placement::place(ctx, &placement_input, &inputs, &mut None, &mut all, false);
            crate::cache_profile::WORK.set(work);
            assert!(complete.placements == placements && all == queries);
            #[cfg(feature = "gpu-prototype")]
            assert_eq!(complete.shown, shown);
        }
        #[cfg(feature = "gpu-prototype")]
        let shown = Rc::new(shown);
        #[cfg(feature = "label-reports")]
        self.report_labels(ctx, frame, &symbol_layers, &leaders, &placements);
        // The draw pass only reads the placements. In low-memory mode let
        // it reuse the grid's allocations before building the other layers.
        if !self.keep_buckets {
            *self.collision.borrow_mut() = None;
        }
        let queries = self.queries_enabled.then(|| Rc::new(queries));
        let placements = Rc::new(placements);
        if remember && plain && self.keep_buckets {
            let (placements, queries) = (Rc::clone(&placements), queries.clone());
            self.last_placement.replace(Some(LastPlacement {
                inputs,
                placements,
                queries,
                #[cfg(feature = "gpu-prototype")]
                shown: Rc::clone(&shown),
            }));
        }
        symbol::fade::Placed {
            layers: symbol_layers,
            leaders,
            placements,
            debug,
            queries,
            #[cfg(feature = "gpu-prototype")]
            shown,
        }
    }

    /// Whether the glyphs of all labels were looked up since the last change of their text.
    pub(crate) fn glyphs_resolved(&self) -> bool {
        self.glyphs.plan().is_some() && !self.preview && self.export.is_none()
    }

    /// The cached labels of a tile with those of its edited features replaced. Otherwise a stale
    /// bucket leaves the cache, to be built again.
    pub(crate) fn replace_edited_labels(
        &self,
        layout: &mut symbol::layout::BucketBuilder,
        tf: &render::TileFeatures,
        key: render::BucketKey,
        layer: usize,
    ) -> Option<Rc<symbol::layout::SymbolBucket>> {
        let glyph_layer = {
            let cache = tf.buckets?.borrow();
            let bucket = cache.get(&key)?.downcast_ref::<symbol::layout::SymbolBucket>()?;
            if !bucket.edits.is_stale() {
                return None;
            }
            bucket.glyph_layer
        };
        let bucket = tf.take_bucket::<symbol::layout::SymbolBucket>(key)?;
        // The plan has looked up the glyphs of the edited features.
        let resolved = match glyph_layer {
            Some(looked_up) => looked_up == layer && self.glyphs_resolved(),
            None => !self.uses_glyphs(),
        };
        if !resolved {
            return None;
        }
        Some(tf.return_bucket(key, layout.patch(bucket, tf)?))
    }

    pub(crate) fn placement_input<'a>(
        &'a self,
        layers: &'a [(usize, Vec<Rc<symbol::layout::SymbolBucket>>)],
    ) -> Vec<symbol::placement::LayerBuckets<'a>> {
        let mut groups: Vec<&str> = Vec::new();
        layers
            .iter()
            .map(|(index, buckets)| {
                let layer = &self.style.layers[*index];
                let mut group = 0;
                if !self.cross_source_collisions {
                    let src = layer.source().unwrap_or("");
                    group = groups.iter().position(|g| *g == src).unwrap_or_else(|| {
                        groups.push(src);
                        groups.len() - 1
                    }) as u32
                        + 1;
                }
                symbol::placement::LayerBuckets { layer, buckets, group, debug: self.collision_debug }
            })
            .collect()
    }

    /// The opaque pass of a Mercator render, top-down (see `render::Pass`): records the pixels
    /// hidden under opaque backgrounds and fill interiors. Returns which layers drew in it.
    pub(crate) fn opaque_pass<'a>(
        &'a self,
        target: &mut render::raster::Target,
        ctx: &render::Ctx,
        visible: &[bool],
        frame: &mut FrameTiles<'a>,
        background_cleared: bool,
    ) -> Vec<bool> {
        let mut opaque_drawn = vec![false; self.style.layers.len()];
        // The bottom layer cannot occlude anything, so it needs no depth writes.
        if background_cleared {
            opaque_drawn[0] = true;
        }
        // Heatmaps stay on top of the opaque pixels of the layers above them, which the occlusion
        // buffer can't express, so they draw all layers in style order. Only a background or fill
        // above another visible layer can hide anything.
        let lowest = visible.iter().position(|v| *v);
        // The pass ends below the first layer that blends in the shader (hidden or not): its
        // backdrop must not hold the layers above it.
        let layers = &self.style.layers[..visible.len()];
        let cutoff = layers.iter().position(|l| self.layer_blend(l).in_shader()).unwrap_or(layers.len());
        // A terrain snapshot is another backdrop. Keep later fills out of it.
        #[cfg(feature = "scene-capture")]
        let cutoff = if self.scene_capture {
            self.style.layers[..cutoff]
                .iter()
                .zip(visible)
                .position(|(l, v)| *v && l.layer_type() == &LayerType::Hillshade)
                .unwrap_or(cutoff)
        } else {
            cutoff
        };
        let occlusion =
            !self.style.layers.iter().zip(visible).any(|(l, v)| *v && l.layer_type() == &LayerType::Heatmap)
                && self.style.layers[..cutoff].iter().zip(visible).enumerate().any(|(i, (l, v))| {
                    *v && Some(i) > lowest && matches!(l.layer_type(), LayerType::Background | LayerType::Fill)
                });
        if occlusion {
            target.occ.resize(target.w * target.h, 0);
            // The first opaque layer can overwrite whole runs, including
            // pixels previously covered at the same depth.
            target.cull = false;
            // Assign depths 255..1 from the top. Draw any lower layers in
            // painter's order at depth zero, still testing against the top 255.
            let mut depth = u8::MAX;
            for (i, layer) in self.style.layers[..cutoff].iter().enumerate().rev() {
                if depth == 0 {
                    break;
                }
                if !visible[i] || opaque_drawn[i] {
                    continue;
                }
                target.layer = depth;
                opaque_drawn[i] = match layer.layer_type() {
                    LayerType::Background => render::draw_background(target, layer, ctx, render::Pass::Opaque),
                    LayerType::Fill
                        if self.layer_opacity(layer).is_none_or(|o| o >= 1.0)
                            && self.layer_blend(layer) == render::raster::LayerBlend::Normal =>
                    {
                        let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else {
                            continue;
                        };
                        let resolved = frame.get(self, name, src);
                        self.with_tiles(resolved, ctx, src, layer, (target.w, target.h, target.clip), |tiles| {
                            render::draw_fill(
                                target,
                                layer,
                                ctx,
                                tiles,
                                render::Pass::Opaque,
                                None,
                                #[cfg(feature = "scene-capture")]
                                None,
                            )
                        })
                    }
                    _ => false,
                };
                target.cull |= opaque_drawn[i];
                depth -= u8::from(opaque_drawn[i]);
            }
            if !target.cull {
                target.occ = Vec::new();
            }
        }
        opaque_drawn
    }

    /// Whether the current view has decoded pixels for a raster or image source.
    #[cfg(feature = "scene-capture")]
    pub(crate) fn has_raster(&self, src: &Source) -> bool {
        match &src.data {
            Data::Image { texture, .. } => matches!(texture, Some(Some(_))),
            _ => self.resolve(src).0.iter().any(|(_, id)| matches!(src.tile(id), Some(Some(TileData::Raster(_))))),
        }
    }

    /// Both raster paths need the same visible and departing tiles for the current frame.
    fn resolve_raster(
        &self,
        src: &Source,
        layer_index: usize,
        duration_ms: f64,
        raster_animation: Option<(&mut RasterFades, f64)>,
    ) -> (Vec<(RenderTile, TileId)>, HashMap<TileId, ParentFade>) {
        let mut resolved = self.resolve(src).0;
        let fades = match raster_animation {
            Some((rf, now_ms)) => rf.resolve_fades(layer_index, &mut resolved, src, duration_ms, now_ms, self.clock),
            None => HashMap::default(),
        };
        (resolved, fades)
    }

    /// The copies of an image in each world that may be visible.
    pub(crate) fn image_quads(
        coordinates: &[[f64; 2]; 4],
        ctx: &render::Ctx,
        (w, h): (usize, usize),
    ) -> Option<impl Iterator<Item = render::raster_layer::Quad> + use<>> {
        let (id, corners) = image_tile(coordinates, ctx.transform.identity)?;
        let warp = image_warp(&corners);
        let parallelogram = warp == [0.0, 0.0, 1.0] && {
            let [tl, tr, br, bl] = corners;
            tl[0] + br[0] == tr[0] + bl[0] && tl[1] + br[1] == tr[1] + bl[1]
        };
        let wraps = if ctx.transform.identity {
            0..=0
        } else {
            let corners_world = [[0.0, 0.0], [w as f64, 0.0], [0.0, h as f64], [w as f64, h as f64]]
                .map(|p| ctx.transform.screen_to_world(p));
            let ws = ctx.transform.world_size;
            let (x0, x1) =
                corners_world.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), p| (a.min(p[0]), b.max(p[0])));
            (x0 / ws).floor() as i32 - 1..=(x1 / ws).floor() as i32 + 1
        };
        Some(wraps.map(move |wrap| {
            let tile = RenderTile { overscaled_z: id.z, wrap, canonical: id };
            render::raster_layer::Quad { tile, corners, warp, subdivided: warp[2] > 0.0 && !parallelogram }
        }))
    }

    /// Whether a quad was submitted, so an empty picture needs no warp.
    pub(crate) fn draw_raster(
        &self,
        target: &mut render::raster::Target,
        params: &render::raster_layer::RasterParams,
        ctx: &render::Ctx,
        src: &Source,
        layer_index: usize,
        raster_animation: Option<(&mut RasterFades, f64)>,
    ) -> bool {
        use render::raster_layer::{Quad, draw_quad};
        let (w, h) = (target.w, target.h);
        if let Data::Image { coordinates, texture: Some(Some(tex)), .. } = &src.data {
            let Some(quads) = Self::image_quads(coordinates, ctx, (w, h)) else { return false };
            for q in quads {
                draw_quad(target, ctx, &q, tex, params, None, None);
            }
            return true;
        }
        let (resolved, fades) = self.resolve_raster(src, layer_index, params.fade_duration, raster_animation);
        let masks = ctx.raster_masks(&resolved, w, h);
        let mut drawn = false;
        for (i, (rt, data_id)) in resolved.iter().enumerate() {
            if let Some(Some(TileData::Raster(tex))) = src.tile(data_id) {
                drawn = true;
                let fade = fades.get(data_id);
                draw_quad(target, ctx, &Quad::tile(*rt), tex, params, masks.as_ref().map(|m| &m[i]), fade);
            }
        }
        drawn
    }

    /// Pair each resolved DEM tile with the neighbors that fill its 2px border (`backfillDEM`),
    /// reusing cached `DemTile`s (and their lazily prepared hillshade slopes) across pans and
    /// zooms when the tile and its 8 neighbors are unchanged.
    pub(crate) fn backfilled_dems(
        &self,
        src: &Source,
        resolved: &[(RenderTile, TileId)],
        direct: bool,
    ) -> Vec<Option<Rc<render::dem::DemTile>>> {
        let raw: Vec<Option<&Rc<render::dem::SharedDem>>> = resolved
            .iter()
            .map(|(_, id)| match src.tile(id) {
                Some(Some(TileData::Dem(d))) => Some(d),
                _ => None,
            })
            .collect();
        let identity = !direct && self.transform.identity;
        // Like GL JS, keep the borders next to a parent that fills in as they are. Of a tilted view it is a part.
        #[cfg(feature = "gpu-prototype")]
        let mixed = !direct && self.middle_zoom(src).is_some();
        resolved
            .iter()
            .enumerate()
            .map(|(i, (t, data_id))| {
                let center = raw[i]?;
                let n = 1i64 << t.canonical.z;
                let world_x = |t: &RenderTile| t.wrap as i64 * n + t.canonical.x as i64;
                let mut neighbors: [Option<(usize, TileId, isize, isize)>; 8] = [None; 8];
                for (j, (u, u_data_id)) in resolved.iter().enumerate() {
                    let (dx, dy) = (world_x(u) - world_x(t), u.canonical.y as i64 - t.canonical.y as i64);
                    let neighbor = u.overscaled_z == t.overscaled_z
                        && u.canonical.z == t.canonical.z
                        && dx.abs() <= 1
                        && dy.abs() <= 1
                        && (dx, dy) != (0, 0);
                    if neighbor && raw[j].is_some() {
                        let slot = ((dy + 1) * 3 + (dx + 1)) as usize;
                        let slot = if slot > 4 { slot - 1 } else { slot };
                        neighbors[slot] = Some((j, *u_data_id, dx as isize, dy as isize));
                    }
                }
                let cache_key = (t.canonical, t.wrap);
                let ids = neighbors.map(|entry| [entry.map(|(_, id, _, _)| id), None]);
                #[cfg(feature = "gpu-prototype")]
                let (ids, others) = {
                    let mut ids = ids;
                    let others = if mixed { Self::other_neighbors(resolved, t, &raw, &mut ids) } else { Vec::new() };
                    (ids, others)
                };
                let dem_key: source::DemTileKey = (*data_id, ids, identity, direct);
                if self.keep_buckets
                    && let Some(dem_tiles) = src.dem_tiles()
                    && let Some((cached_key, cached)) = dem_tiles.borrow().get(&cache_key)
                    && *cached_key == dem_key
                {
                    return Some(Rc::clone(cached));
                }
                let neighbors = neighbors.into_iter().flatten();
                let neighbors = neighbors.filter_map(|(j, _, dx, dy)| Some((Rc::clone(raw[j]?), dx, dy))).collect();
                #[cfg(feature = "gpu-prototype")]
                let borders = others.into_iter().filter_map(|(j, side)| {
                    let u = &resolved[j].0;
                    let scale = 2f64.powi(i32::from(t.canonical.z) - i32::from(u.canonical.z));
                    let [x, y] = [world_x(t) as f64, f64::from(t.canonical.y)];
                    let across = 2f64.powi(u.canonical.z.into());
                    let [u, v] = [f64::from(u.wrap) * across + f64::from(u.canonical.x), f64::from(u.canonical.y)];
                    Some((Rc::clone(raw[j]?), side, [u * scale - x, v * scale - y], scale))
                });
                let tile = render::dem::DemTile::new(Rc::clone(center), neighbors);
                #[cfg(feature = "gpu-prototype")]
                let tile = tile.with_borders(borders.collect());
                let tile = Rc::new(tile);
                if self.keep_buckets
                    && let Some(dem_tiles) = src.dem_tiles()
                {
                    dem_tiles.borrow_mut().insert(cache_key, (dem_key, Rc::clone(&tile)));
                }
                Some(tile)
            })
            .collect()
    }

    /// The tiles of other zooms next to `t` where none of its own is, up to twice as fine, and their sides.
    #[cfg(feature = "gpu-prototype")]
    fn other_neighbors(
        resolved: &[(RenderTile, TileId)],
        t: &RenderTile,
        raw: &[Option<&Rc<render::dem::SharedDem>>],
        ids: &mut [[Option<TileId>; 2]; 8],
    ) -> Vec<(usize, [isize; 2])> {
        // Where a tile lies among those of a zoom.
        let place = |t: &RenderTile, z: u8| {
            let [x, y] = [i64::from(t.canonical.x) + (i64::from(t.wrap) << t.canonical.z), t.canonical.y.into()];
            [x, y].map(|v| if t.canonical.z >= z { v >> (t.canonical.z - z) } else { v << (z - t.canonical.z) })
        };
        let [x, y] = place(t, t.canonical.z);
        let mut out = Vec::new();
        for (slot, ids) in ids.iter_mut().enumerate().filter(|(_, ids)| ids[0].is_none()) {
            let i = (slot + usize::from(slot >= 4)) as isize;
            let side = [i % 3 - 1, i / 3 - 1];
            let next = [x + side[0] as i64, y + side[1] as i64];
            for (j, (u, id)) in resolved.iter().enumerate().filter(|(j, _)| raw[*j].is_some()) {
                let near = if u.canonical.z < t.canonical.z {
                    place(u, u.canonical.z) == next.map(|v| v >> (t.canonical.z - u.canonical.z))
                } else {
                    // Of the four in the place of the neighbor, those that touch this tile.
                    let [a, b] = place(u, u.canonical.z);
                    let touches = |v: i64, side: isize| side == 0 || (v & 1 == 0) == (side == 1);
                    u.canonical.z == t.canonical.z + 1
                        && [a >> 1, b >> 1] == next
                        && touches(a, side[0])
                        && touches(b, side[1])
                };
                if near && let Some(free) = ids.iter_mut().find(|id| id.is_none()) {
                    *free = Some(*id);
                    out.push((j, side));
                }
            }
        }
        out
    }

    pub(crate) fn draw_direct_dem_layer(
        &self,
        target: &mut render::raster::Target,
        warp: &reproject::Warp,
        layer: &style::Layer,
        ctx: &render::Ctx,
        src: &Source,
    ) -> bool {
        let hillshade = if layer.layer_type() == &LayerType::Hillshade {
            let Some(params) = render::dem::HillshadeParams::new_projected(layer, ctx, !warp.is_globe()) else {
                return false;
            };
            Some(params)
        } else {
            None
        };
        let resolved = self.resolve(src).0;
        let dems = ctx.dem_tiles(layer.source().unwrap_or_default(), || self.backfilled_dems(src, &resolved, true));
        let tiles: Vec<_> = resolved
            .iter()
            .zip(dems.iter())
            .filter_map(|((_, data_id), dem)| dem.as_ref().map(|d| (*data_id, d.as_ref())))
            .collect();
        if tiles.is_empty() {
            return false;
        }
        if let Some(params) = &hillshade {
            render::dem::draw_direct_hillshade(target, warp, &tiles, params)
        } else if layer.layer_type() == &LayerType::ColorRelief {
            let ramp = render::dem::ColorRamp::new(layer, ctx, tiles[0].1.elevations());
            render::dem::draw_direct_color_relief(target, warp, &tiles, &ramp)
        } else {
            false
        }
    }

    pub(crate) fn draw_dem_layer(
        &self,
        target: &mut render::raster::Target,
        layer: &style::Layer,
        ctx: &render::Ctx,
        src: &Source,
        w: usize,
        h: usize,
    ) -> bool {
        let hillshade = if layer.layer_type() == &LayerType::Hillshade {
            let Some(params) = render::dem::HillshadeParams::new(layer, ctx) else { return false };
            Some(params)
        } else {
            None
        };
        let resolved = self.resolve(src).0;
        // The resolved tiles of a source are fixed for one render, so the source id keys them.
        let dems = ctx.dem_tiles(layer.source().unwrap_or_default(), || self.backfilled_dems(src, &resolved, false));
        // All tiles from a source share their DEM encoding.
        let mut ramp = None;
        let masks = ctx.raster_masks(&resolved, w, h);
        let mut drawn = false;
        for (i, (t, _)) in resolved.iter().enumerate() {
            let Some(dem) = &dems[i] else { continue };
            drawn = true;
            let mask = masks.as_ref().map(|m| &m[i]);
            if let Some(params) = &hillshade {
                render::dem::draw_hillshade_tile(target, ctx, t, dem, params, mask);
            } else if layer.layer_type() == &LayerType::ColorRelief {
                let ramp = ramp.get_or_insert_with(|| render::dem::ColorRamp::new(layer, ctx, dem.elevations()));
                render::dem::draw_color_relief_tile(target, ctx, t, dem.elevations(), ramp, mask);
            }
        }
        drawn
    }

    /// The tiles or the image of a raster or elevation layer for a GPU, the numbers of its paint, and the
    /// tiles that decide who owns a pixel. Shows new tiles at once, without a fade.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn gpu_pictures(
        &self,
        layer: &style::Layer,
        ctx: &render::Ctx,
        src: &Source,
        size: (usize, usize),
        layer_index: usize,
        animation: Option<(&mut RasterFades, f64)>,
    ) -> Option<(Vec<render::raster_layer::gpu::Picture>, Vec<f32>, Vec<RenderTile>)> {
        use render::{
            dem::{ColorRamp, HillshadeParams},
            raster_layer::{Quad, RasterParams},
        };
        let raster = *layer.layer_type() == LayerType::Raster;
        let params = if raster { Some(RasterParams::new(layer, ctx)?) } else { None };
        if let (Some(params), Data::Image { coordinates, texture: Some(Some(tex)), .. }) = (&params, &src.data) {
            let mut quads = Self::image_quads(coordinates, ctx, size)?;
            if let Some(globe) = ctx.globe {
                let quad = quads.next()?;
                let copies = globe.copies(&quad.tile, &self.transform);
                let pictures = copies.map(|tile| params.picture_on(ctx, globe, &Quad { tile, ..quad }, tex)).collect();
                return Some((pictures, params.numbers(), Vec::new()));
            }
            let mut pictures: Vec<_> = quads.flat_map(|quad| params.pictures(ctx, &quad, tex, None, None)).collect();
            pictures.retain(|p| p.shows(size));
            return Some((pictures, params.numbers(), Vec::new()));
        }
        let (resolved, fades) = match &params {
            Some(params) => self.resolve_raster(src, layer_index, params.fade_duration, animation),
            None => (self.resolve(src).0, HashMap::default()),
        };
        let mut resolved = resolved;
        if let Some(globe) = ctx.globe {
            let mut tiles = resolved.iter().map(|(tile, _)| *tile).collect();
            globe.once(&mut tiles);
            resolved.retain(|(tile, _)| tiles.contains(tile));
        }
        // Only tiles above each other need to know which pixels are theirs. Along their edges the owners and the
        // triangles can differ by a pixel.
        let within = |a: &RenderTile, b: &RenderTile| {
            a.wrap == b.wrap && a.canonical.z > b.canonical.z && a.canonical.parent_at(b.canonical.z) == b.canonical
        };
        let tiles: Vec<_> = resolved.iter().map(|(tile, _)| *tile).collect();
        let owner = |tile: &RenderTile| tiles.iter().any(|t| within(t, tile) || within(tile, t)).then_some(*tile);
        let mut pictures = Vec::new();
        let numbers = if let Some(params) = params {
            for (tile, id) in &resolved {
                if let Some(Some(TileData::Raster(tex))) = src.tile(id) {
                    pictures.extend(params.pictures(ctx, &Quad::tile(*tile), tex, fades.get(id), owner(tile)));
                }
            }
            params.numbers()
        } else {
            let dems =
                ctx.dem_tiles(layer.source().unwrap_or_default(), || self.backfilled_dems(src, &resolved, false));
            let tiles: Vec<_> =
                resolved.iter().zip(dems.iter()).filter_map(|((t, _), d)| Some((t, d.as_ref()?))).collect();
            let (_, first) = tiles.first()?;
            if *layer.layer_type() == LayerType::Hillshade {
                let params = HillshadeParams::new(layer, ctx)?;
                pictures.extend(tiles.iter().map(|(t, dem)| params.picture(ctx, t, dem, owner(t))));
                params.numbers(self.middle_zoom(src))
            } else {
                let ramp = ColorRamp::new(layer, ctx, first.elevations());
                pictures.extend(tiles.iter().map(|(t, dem)| ramp.picture(ctx, t, dem, owner(t))));
                ramp.numbers(first.elevations())
            }
        };
        pictures.retain(|p| p.shows(size));
        Some((pictures, numbers, resolved.iter().map(|(tile, _)| *tile).collect()))
    }
}
