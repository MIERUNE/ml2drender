//! Draw one visible style layer into the current target and clip.
//!
//! The full frame selects the projection, runs the opaque pass and orders
//! composites. Region paints reuse placement and update picking separately.

#[cfg(feature = "scene-capture")]
use super::Scene;
use super::{
    FeatureIndex, FrameTiles, HashMap, LayerType, RasterFades, Renderer, Source, render, reproject, style, symbol,
};
use render::raster::{LayerBlend, Target};
use render::raster_layer::RasterParams;
use std::rc::Rc;

/// Per-frame state used only when painting a full target. Reuse it across layers.
pub(super) struct FullDraw<'a> {
    pub(super) opaque: &'a [bool],
    pub(super) placement_margin: f64,
    pub(super) warp: Option<&'a reproject::Warp>,
    pub(super) warped_pending: bool,
    pub(super) heatmaps: Vec<Rc<render::heatmap::HeatmapResult>>,
    /// With bands of rows: what those of one picture share of its buildings, by layer.
    #[cfg(feature = "cpu-extrusion")]
    pub(super) held_buildings: Option<&'a mut HashMap<usize, Option<render::extrusion::Held>>>,
    /// The heatmap of each layer, for the next band of the picture.
    pub(super) held_heatmaps: Option<&'a mut HashMap<usize, Option<Rc<render::heatmap::HeatmapResult>>>>,
    pub(super) last_bucket_use: HashMap<(&'a str, usize), (usize, bool)>,
    pub(super) index: Option<&'a mut FeatureIndex>,
    pub(super) padding: &'a mut [f64],
    #[cfg(feature = "scene-capture")]
    pub(super) scene: Option<&'a mut Scene>,
}

pub(super) enum LayerPass<'a, 'frame> {
    Full {
        draw: &'a mut FullDraw<'frame>,
        // Resolved before flushing any pending Mercator pixels.
        raster: Option<&'a (&'a Source, RasterParams, LayerBlend)>,
    },
    // Eligibility excludes projection, layer blending, heatmaps and scene capture.
    Region {
        pad: Option<f64>,
    },
}

/// Inputs for one visible layer, before either backend allocates a target or builds a mesh.
/// Raster and DEM layers use their own tile selection. Feature tiles are resolved only
/// after the layer's group opacity has been checked.
pub(super) enum LayerInput<'a, 'p> {
    Background,
    Raster,
    Dem,
    Symbols {
        placed: &'p symbol::fade::Placed,
        group: usize,
    },
    Batch(&'a crate::batch::Batch),
    Features {
        name: &'a str,
        src: &'a Source,
    },
    #[cfg(feature = "custom-layers")]
    Custom(&'a crate::custom_layer::CustomLayer, &'a str, &'a Source),
    Unsupported,
}

impl Renderer {
    pub(super) fn layer_input<'a, 'p>(
        &'a self,
        layer: &style::Layer,
        placed: Option<&'p symbol::fade::Placed>,
    ) -> Option<LayerInput<'a, 'p>> {
        #[cfg(feature = "custom-layers")]
        if let Some(custom) = self.style.custom_layers.get(layer.id()) {
            let (name, src) = self.sources.get_key_value(layer.source()?)?;
            return Some(LayerInput::Custom(custom, name, src));
        }
        Some(match layer.layer_type() {
            LayerType::Background => LayerInput::Background,
            LayerType::Raster => LayerInput::Raster,
            LayerType::Hillshade | LayerType::ColorRelief => LayerInput::Dem,
            LayerType::Symbol => {
                let placed = placed?;
                let group = placed.leaders[layer.layout_zoom_group_index()]?;
                LayerInput::Symbols { placed, group }
            }
            LayerType::Fill | LayerType::FillExtrusion | LayerType::Line | LayerType::Circle | LayerType::Heatmap => {
                let (name, src) = self.sources.get_key_value(layer.source()?)?;
                if let Some(batch) = src.batch() {
                    return Some(LayerInput::Batch(batch));
                }
                LayerInput::Features { name, src }
            }
            // CPU skips these layers. WebGPU reports them to the host.
            _ => LayerInput::Unsupported,
        })
    }

    pub(super) fn raster_input(&self, layer: &style::Layer, ctx: &render::Ctx) -> Option<(&Source, RasterParams)> {
        let src = self.sources.get(layer.source()?)?;
        Some((src, RasterParams::new(layer, ctx)?))
    }

    #[expect(clippy::too_many_arguments)]
    pub(super) fn draw_layer<'a>(
        &'a self,
        main: &mut Target,
        lctx: &render::Ctx,
        frame: &mut FrameTiles<'a>,
        placed: &symbol::fade::Placed,
        i: usize,
        layer: &style::Layer,
        raster_animation: Option<(&mut RasterFades, f64)>,
        pass: LayerPass<'_, '_>,
    ) {
        // The draw position can differ from the stable layer.index after a style edit.
        let (lw, lh) = (main.w, main.h);
        let (mut full, raster, clip_pad) = match pass {
            LayerPass::Full { draw, raster } => (Some(draw), raster, None),
            LayerPass::Region { pad } => (None, None, pad),
        };
        let opaque = full.as_ref().is_some_and(|f| f.opaque[i]);
        let Some(input) = self.layer_input(layer, Some(placed)) else { return };
        match input {
            LayerInput::Background => {
                let _drawn = opaque || render::background::draw(main, layer, lctx, render::Pass::All);
                #[cfg(feature = "scene-capture")]
                if let Some(scene) = full.and_then(|f| f.scene.as_deref_mut()) {
                    render::background::capture(scene, i, layer, lctx, _drawn);
                }
            }
            LayerInput::Symbols { placed, group } => {
                let placement_margin = full.as_ref().map_or(0.0, |f| f.placement_margin);
                // Uneven ground has those that lie on it in its picture. The others are drawn where they stand.
                let upright = cfg_select! {
                    feature = "gpu-prototype" => lctx.stands,
                    _ => None,
                };
                symbol::draw::draw_symbol_layer(
                    main,
                    layer,
                    lctx,
                    placement_margin,
                    &placed.layers[group].1,
                    &placed.placements[group],
                    upright,
                    #[cfg(feature = "scene-capture")]
                    full.as_mut().and_then(|f| f.scene.as_deref_mut()),
                );
                // The pass for those that stand has the collision boxes and hits of all.
                if upright == Some(false) {
                    return;
                }
                if full.is_some()
                    && let Some(debug) = placed.debug.get(group)
                {
                    symbol::draw::draw_collision_debug(main, lctx, debug);
                }
                if let Some(index) = full.and_then(|f| f.index.as_deref_mut()) {
                    self.index_symbols(index, layer, lctx, frame, (placed, group), ((lw, lh), main.clip));
                }
            }
            LayerInput::Dem => {
                if let Some(src) = layer.source().and_then(|s| self.sources.get(s)) {
                    let warp = full.as_ref().and_then(|f| f.warp);
                    let _drawn = self.draw_dem_layer(main, layer, lctx, src, (lw, lh), warp);
                    #[cfg(feature = "scene-capture")]
                    if let Some(scene) = full.and_then(|f| f.scene.as_deref_mut()) {
                        render::dem::capture(scene, i, main, layer, lctx, _drawn);
                    }
                }
            }
            LayerInput::Raster => {
                if let (Some(draw), Some((src, params, blend))) = (full, raster) {
                    let drawn =
                        main.draw_blended(*blend, |dst| self.draw_raster(dst, params, lctx, src, i, raster_animation));
                    draw.warped_pending |= draw.warp.is_some() && drawn;
                } else if let Some((src, params)) = self.raster_input(layer, lctx) {
                    self.draw_raster(main, &params, lctx, src, i, raster_animation);
                }
            }
            LayerInput::Batch(batch) => {
                let opacity = self.layer_opacity(layer).unwrap_or(1.0) as f32;
                if opacity == 0. {
                    return;
                }
                let blend = self.layer_blend(layer);
                let mut off = (opacity < 1. || blend != LayerBlend::Normal).then(|| main.offscreen());
                let index = full.as_mut().and_then(|draw| draw.index.as_deref_mut());
                batch.draw(off.as_mut().unwrap_or(main), layer, lctx, index);
                if let Some(off) = off {
                    main.composite(&off, opacity, blend);
                }
                #[cfg(feature = "scene-capture")]
                if let Some(scene) = full.and_then(|f| f.scene.as_deref_mut()) {
                    scene.require_raster(i);
                }
            }
            LayerInput::Features { name, src } => {
                // `*-layer-opacity` and `*-layer-blend`: the layer is drawn offscreen, then composited.
                let layer_opacity = self.layer_opacity(layer).unwrap_or(1.0);
                if layer_opacity == 0.0 {
                    return;
                }
                let blend = if full.is_some() { self.layer_blend(layer) } else { LayerBlend::Normal };
                let clip = main.clip;
                let mut offscreen =
                    (full.is_some() && (layer_opacity < 1.0 || blend != LayerBlend::Normal)).then(|| main.offscreen());
                // A per-feature alpha cannot represent group opacity on overlapping geometry.
                #[cfg(feature = "scene-capture")]
                let capture = offscreen.is_none();
                let dest = offscreen.as_mut().unwrap_or(&mut *main);
                let resolved = frame.get(self, name, src);
                self.with_tiles(resolved, lctx, src, layer, (lw, lh, clip), |tiles| match layer.layer_type() {
                    LayerType::Heatmap => {
                        let Some(draw) = full.as_mut() else { return };
                        let held = draw.held_heatmaps.as_ref().and_then(|held| held.get(&i).cloned());
                        let hm = match held {
                            Some(hm) => hm.inspect(|hm| hm.blend_all(dest)),
                            None => render::heatmap::draw_heatmap(dest, layer, lctx, tiles).map(Rc::new),
                        };
                        if let Some(held) = &mut draw.held_heatmaps {
                            held.insert(i, hm.clone());
                        }
                        if let Some(hm) = hm {
                            #[cfg(feature = "scene-capture")]
                            if let Some(scene) = draw.scene.as_deref_mut().filter(|_| capture)
                                && hm.has_alpha()
                            {
                                scene.require_raster(i);
                            }
                            draw.heatmaps.push(hm);
                        }
                    }
                    _ => {
                        #[cfg(feature = "cpu-extrusion")]
                        let partial = full.is_none();
                        #[cfg(feature = "scene-capture")]
                        let mut scene = None;
                        #[cfg(feature = "cpu-extrusion")]
                        let mut held = None;
                        let (index, pad) = match full.as_mut() {
                            Some(draw) => {
                                #[cfg(feature = "scene-capture")]
                                {
                                    scene = draw.scene.as_deref_mut().filter(|_| capture);
                                }
                                #[cfg(feature = "cpu-extrusion")]
                                if *layer.layer_type() == LayerType::FillExtrusion {
                                    held = draw.held_buildings.as_deref_mut().map(|h| h.entry(i).or_default());
                                }
                                let index =
                                    draw.index.as_deref_mut().and_then(|index| (!index.skip(i)).then_some(index));
                                (index, draw.padding.get_mut(i).map(render::PaintPadHint::Observe))
                            }
                            None => (None, clip_pad.map(render::PaintPadHint::Clip)),
                        };
                        self.draw_vector_layer(
                            dest,
                            layer,
                            lctx,
                            src,
                            tiles,
                            if opaque { render::Pass::Translucent } else { render::Pass::All },
                            index,
                            pad,
                            #[cfg(feature = "cpu-extrusion")]
                            partial,
                            #[cfg(feature = "cpu-extrusion")]
                            held,
                            #[cfg(feature = "scene-capture")]
                            scene,
                        );
                    }
                });
                if let Some(draw) = full.as_ref()
                    && let Some(&(last, rounded)) = draw.last_bucket_use.get(&(name, layer.bucket_id))
                    && last == i
                {
                    Self::release_buckets(src, layer, lctx, rounded);
                }
                if let Some(off) = &offscreen {
                    #[cfg(feature = "scene-capture")]
                    if let Some(scene) = full.and_then(|f| f.scene.as_deref_mut())
                        && off.px.data.iter().any(|p| p[3] > 0)
                    {
                        scene.require_raster(i);
                    }
                    main.composite(off, layer_opacity as f32, blend);
                }
            }
            #[cfg(feature = "custom-layers")]
            LayerInput::Custom(custom, name, src) => {
                let clip = main.clip;
                let resolved = frame.get(self, name, src);
                self.with_tiles(resolved, lctx, src, layer, (lw, lh, clip), |tiles| {
                    self.draw_custom_layer(main, custom, layer, lctx, tiles);
                });
            }
            LayerInput::Unsupported => {}
        }
    }

    /// Draws a fill, line or circle layer. `pass` applies to fills, `pad` to lines and circles.
    #[expect(clippy::too_many_arguments)]
    fn draw_vector_layer(
        &self,
        target: &mut render::raster::Target,
        layer: &style::Layer,
        ctx: &render::Ctx,
        src: &Source,
        tiles: &[render::TileFeatures],
        pass: render::Pass,
        index: Option<&mut FeatureIndex>,
        pad: Option<render::PaintPadHint<'_>>,
        #[cfg(feature = "cpu-extrusion")] partial: bool,
        #[cfg(feature = "cpu-extrusion")] held: Option<&mut Option<render::extrusion::Held>>,
        #[cfg(feature = "scene-capture")] scene: Option<&mut Scene>,
    ) {
        match layer.layer_type() {
            LayerType::Fill => {
                render::fill::draw(
                    target,
                    layer,
                    ctx,
                    tiles,
                    pass,
                    index,
                    #[cfg(feature = "scene-capture")]
                    scene,
                );
            }
            #[cfg(feature = "cpu-extrusion")]
            LayerType::FillExtrusion => {
                let extrusions = self.style.layers.iter().filter(|l| *l.layer_type() == LayerType::FillExtrusion);
                // Fog stays behind buildings.
                let shared_depth = extrusions.count() > 1 || self.pitch > 60.;
                render::draw_fill_extrusion(
                    target,
                    layer,
                    ctx,
                    tiles,
                    !self.tiled(),
                    partial,
                    shared_depth,
                    index,
                    held,
                );
            }
            LayerType::Line => render::line::draw(
                target,
                layer,
                ctx,
                tiles,
                (src.line_maxzoom().unwrap_or(22), self.max_zoom),
                index,
                pad,
                #[cfg(feature = "scene-capture")]
                scene,
            ),
            LayerType::Circle => render::circle::draw(
                target,
                layer,
                ctx,
                tiles,
                index,
                pad,
                #[cfg(feature = "scene-capture")]
                scene,
            ),
            _ => {}
        }
    }
}
