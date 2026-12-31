//! Draw one visible style layer into the current target and clip.
//!
//! The full frame selects the projection, runs the opaque pass and orders
//! composites. Region paints reuse placement and update picking separately.

use super::{
    Data, FeatureIndex, FrameTiles, HashMap, LayerType, RasterFades, Renderer, Source, expression, render, reproject,
    style, symbol,
};
#[cfg(feature = "scene-capture")]
use super::{Scene, SceneItem, scene};
use render::raster::{LayerBlend, Rgba, Target};
use render::raster_layer::RasterParams;

/// Per-frame state used only when painting a full target. Reuse it across layers.
pub(super) struct FullDraw<'a> {
    pub(super) opaque: &'a [bool],
    pub(super) placement_margin: f64,
    pub(super) warp: Option<&'a reproject::Warp>,
    pub(super) warped_pending: bool,
    pub(super) heatmaps: Vec<Vec<Rgba>>,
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

impl Renderer {
    pub(super) fn raster_input(&self, layer: &style::Layer, ctx: &render::Ctx) -> Option<(&Source, RasterParams)> {
        let src = self.sources.get(layer.source()?)?;
        Some((src, RasterParams::new(layer, ctx)?))
    }

    #[allow(clippy::too_many_arguments)]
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
        match layer.layer_type() {
            LayerType::Background => {
                #[cfg(feature = "scene-capture")]
                let mut scene = full.and_then(|f| f.scene.as_deref_mut());
                #[cfg(feature = "scene-capture")]
                if let Some(scene) = scene.as_deref_mut() {
                    let tile = render::dummy_tile();
                    let opacity = render::num(&lctx.paint(
                        layer,
                        crate::expression::style::Paint::BackgroundOpacity,
                        None,
                        &tile,
                    ));
                    if opacity > 0.0
                        && !layer.paint_properties().is_set(crate::expression::style::Paint::BackgroundPattern)
                    {
                        let c = render::color(
                            &lctx.paint(layer, crate::expression::style::Paint::BackgroundColor, None, &tile),
                            opacity,
                        );
                        scene.push_background(scene::rgba8(c));
                    }
                }
                let _drawn = opaque || render::draw_background(main, layer, lctx, render::Pass::All);
                #[cfg(feature = "scene-capture")]
                if _drawn
                    && layer.paint_properties().is_set(crate::expression::style::Paint::BackgroundPattern)
                    && let Some(scene) = scene.as_mut()
                {
                    scene.require_raster(i);
                }
            }
            LayerType::Symbol => {
                if let Some(i) = placed.leaders[layer.layout_zoom_group_index()] {
                    let placement_margin = full.as_ref().map_or(0.0, |f| f.placement_margin);
                    symbol::draw::draw_symbol_layer(
                        main,
                        layer,
                        lctx,
                        placement_margin,
                        &placed.layers[i].1,
                        &placed.placements[i],
                        #[cfg(feature = "scene-capture")]
                        full.as_mut().and_then(|f| f.scene.as_deref_mut()),
                    );
                    if full.is_some()
                        && let Some(debug) = placed.debug.get(i)
                    {
                        symbol::draw::draw_collision_debug(main, lctx, debug);
                    }
                    if let Some(index) = full.and_then(|f| f.index.as_deref_mut())
                        && let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s))
                    {
                        let resolved = frame.get(self, name, src);
                        self.index_symbols(index, layer, lctx, src, resolved, placed, ((lw, lh), main.clip));
                    }
                }
            }
            LayerType::Hillshade | LayerType::ColorRelief => {
                if let Some(src) = layer.source().and_then(|s| self.sources.get(s)) {
                    let drawn = if let Some(wp) = full.as_ref().and_then(|f| f.warp) {
                        self.draw_direct_dem_layer(main, wp, layer, lctx, src)
                    } else {
                        self.draw_dem_layer(main, layer, lctx, src, lw, lh)
                    };
                    #[cfg(not(feature = "scene-capture"))]
                    let _ = drawn;
                    #[cfg(feature = "scene-capture")]
                    if let Some(scene) = full.and_then(|f| f.scene.as_deref_mut()) {
                        let hillshade = layer.layer_type() == &LayerType::Hillshade;
                        if hillshade
                            && (main.w, main.h) == (scene.width, scene.height)
                            && scene.items.iter().all(|item| {
                                matches!(
                                    item,
                                    SceneItem::Background { .. }
                                        | SceneItem::Fill { .. }
                                        | SceneItem::FillTriangles { .. }
                                )
                            })
                        {
                            // Keep a single shaded base below vector strokes and labels.
                            let pixels = main.px.iter().map(|&[r, g, b, _]| [r, g, b]).collect();
                            scene.items.push(SceneItem::Terrain { pixels });
                        } else if drawn
                            && (hillshade
                                || render::num(&lctx.paint(
                                    layer,
                                    crate::expression::style::Paint::ColorReliefOpacity,
                                    None,
                                    &render::dummy_tile(),
                                )) > 0.0)
                        {
                            scene.require_raster(i);
                        }
                    }
                }
            }
            LayerType::Raster => {
                if let (Some(draw), Some((src, params, blend))) = (full, raster) {
                    let drawn =
                        main.draw_blended(*blend, |dst| self.draw_raster(dst, params, lctx, src, i, raster_animation));
                    draw.warped_pending |= draw.warp.is_some() && drawn;
                } else if let Some((src, params)) = self.raster_input(layer, lctx) {
                    self.draw_raster(main, &params, lctx, src, i, raster_animation);
                }
            }
            LayerType::Fill | LayerType::FillExtrusion | LayerType::Line | LayerType::Circle | LayerType::Heatmap => {
                let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else { return };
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
                        let colors = render::heatmap::draw_heatmap(dest, layer, lctx, tiles);
                        render::heatmap::blend(dest, &colors, None);
                        #[cfg(feature = "scene-capture")]
                        if let Some(scene) = draw.scene.as_deref_mut().filter(|_| capture)
                            && colors.iter().any(|c| c[3] > 0.0)
                        {
                            scene.require_raster(i);
                        }
                        if !colors.is_empty() {
                            draw.heatmaps.push(colors);
                        }
                    }
                    _ => {
                        #[cfg(feature = "scene-capture")]
                        let mut scene = None;
                        let (index, pad) = match full.as_mut() {
                            Some(draw) => {
                                #[cfg(feature = "scene-capture")]
                                {
                                    scene = draw.scene.as_deref_mut().filter(|_| capture);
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
                            #[cfg(feature = "scene-capture")]
                            scene,
                        );
                    }
                });
                if let Some(draw) = full.as_ref()
                    && let Some(&(last, rounded)) = draw.last_bucket_use.get(&(name.as_str(), layer.bucket_id))
                    && last == i
                {
                    Self::release_buckets(src, layer, lctx, rounded);
                }
                if let Some(off) = &offscreen {
                    #[cfg(feature = "scene-capture")]
                    if let Some(scene) = full.and_then(|f| f.scene.as_deref_mut())
                        && off.px.iter().any(|p| p[3] > 0)
                    {
                        scene.require_raster(i);
                    }
                    main.composite(off, layer_opacity as f32, blend);
                }
            }
            _ => {}
        }
    }

    /// Draws a fill, line or circle layer. `pass` applies to fills, `pad` to lines and circles.
    #[allow(clippy::too_many_arguments)]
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
        #[cfg(feature = "scene-capture")] scene: Option<&mut Scene>,
    ) {
        match layer.layer_type() {
            LayerType::Fill => {
                render::draw_fill(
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
            LayerType::FillExtrusion => {
                render::draw_fill_extrusion(target, layer, ctx, tiles);
            }
            LayerType::Line => {
                let source_maxzoom = match &src.data {
                    Data::Tiled(tj) => tj.maxzoom,
                    Data::GeoJson { index, .. } => index.maxzoom(),
                    _ => 22,
                };
                let paint = layer.paint_properties();
                render::draw_line(
                    target,
                    layer,
                    ctx,
                    tiles,
                    source_maxzoom,
                    self.max_zoom,
                    paint.is_set(expression::style::Paint::LineGradient),
                    paint.is_set(expression::style::Paint::LinePattern),
                    index,
                    pad,
                    #[cfg(feature = "scene-capture")]
                    scene,
                );
            }
            LayerType::Circle => render::draw_circle(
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
