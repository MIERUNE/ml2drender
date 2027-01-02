//! Paint a line layer, falling back from thin strokes to tessellated strips.
use super::*;

#[cfg(feature = "scene-capture")]
impl LineBucket {
    #[expect(clippy::too_many_arguments)]
    fn capture_scene(
        &self,
        scene: &mut crate::Scene,
        layer: &Layer,
        ctx: &Ctx,
        tf: &TileFeatures,
        tr: P,
        shared: Option<LinePaint>,
        clip: [usize; 4],
    ) {
        let mut paths = CapturePaths::new(ctx, &tf.tile, tr);
        let mut unpacked = Vec::new();
        let geom = self.geom.borrow();
        for &fl in geom.lines() {
            let f = &self.features[fl.feature_index()];
            let Some(lp) = shared.or_else(|| LinePaint::new(layer, ctx, Some(f), &tf.tile)) else { continue };
            let width = lp.width * ctx.transform.pixel_ratio;
            let out = LineCapture::Scene(scene, crate::scene::rgba8(lp.c), width, clip);
            paths.feature(&geom, fl, lp.offset, &mut unpacked, out);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw(
    target: &mut Target,
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    max_zooms: (u8, f64),
    mut queries: Option<&mut crate::FeatureIndex>,
    mut pad_hint: Option<crate::render::PaintPadHint<'_>>,
    #[cfg(feature = "scene-capture")] mut scene: Option<&mut crate::Scene>,
) {
    if let Some(index) = &mut queries {
        index.begin_layer(layer, target.clip);
    }
    let style = LineStyle::new(layer, ctx, target.counting_fragments());
    let env = ctx.eval_environment(ctx.transform.zoom);
    let mut scan = None;
    let mut dashes = Vec::new();
    let mut scratch = LineScratch::default();
    for tf in tiles {
        let Some(clip_mask) = tf.mask.draw_clip(target.clip) else { continue };
        let Some(lookup) = LineLookup::new(layer, ctx, tf) else { continue };
        let shared = if style.shared_paint { style.paint(None, &tf.tile) } else { None };
        let transparent = style.shared_paint && shared.is_none();
        if transparent && queries.is_none() {
            continue;
        }
        let tile = LineTile::new(&style, tf, clip_mask, shared, &mut dashes);
        let Some(bucket) = lookup.bucket(|| tile.prefers_raw(&style)) else { continue };
        if let Some(index) = &mut queries {
            bucket.capture(index, layer, ctx, tf, tile.tr, shared.or(style.shared_dims), None);
        }
        if matches!(style.const_pattern, Some(None)) {
            continue;
        }
        #[cfg(feature = "scene-capture")]
        if let Some(scene) = scene.as_deref_mut()
            && !transparent
        {
            // A data-driven dash is unresolved here and may differ by feature.
            if style.has_pattern || style.has_gradient || tile.dash != Some(None) {
                scene.require_raster(layer.index);
            } else {
                bucket.capture_scene(scene, layer, ctx, tf, tile.tr, shared, tile.clip);
            }
        }
        if transparent {
            continue;
        }
        if let Some(painter) = &tile.painter {
            tile.draw_shared(painter, target, style.dpr, &bucket, &mut scratch);
            continue;
        }
        // Start on the first drawable tile and reuse the scan at this paint zoom.
        if !style.shared_paint && !style.transitioning && scan.is_none() {
            let plan = layer.line_plan.get_or_init(|| std::sync::Arc::new(layer.property_plan(PAINT_KEYS)));
            scan = Some(crate::render::PaintScan::new(ctx, layer, plan, &env));
        }
        let stroke_clip = StrokeClip::new(&style, &tile, pad_hint.as_ref());
        let mut paints = FeaturePaints::new(&style, &tile, &stroke_clip, scan.as_mut(), pad_hint.as_mut());
        if stroke_clip.skips_bucket(&bucket) {
            continue;
        }
        let Some(from) = tile.draw_raw(target, &bucket, &mut paints, &mut dashes, &mut scratch) else { continue };
        bucket.ensure_tessellated(layer, ctx, &tf.tile);
        let gradient_width = |tess: &TessellatedLines| gradient_width(layer, &tf.tile, tess, max_zooms);
        draw_tessellated(target, &style, &tile, &bucket, from, &mut paints, gradient_width, &mut dashes, &mut scratch);
    }
}

/// Draw the features of a tessellated bucket, starting with `from`.
#[expect(clippy::too_many_arguments)]
fn draw_tessellated(
    target: &mut Target,
    style: &LineStyle,
    tile: &LineTile,
    bucket: &LineBucket,
    from: usize,
    paints: &mut FeaturePaints,
    gradient_width: impl Fn(&TessellatedLines) -> usize,
    dashes: &mut Vec<DashEntry>,
    scratch: &mut LineScratch,
) {
    let LineStyle { layer, ctx, dpr, .. } = *style;
    let tf = tile.tf;
    let geom = &*bucket.geom.borrow();
    let LineGeom::Tessellated(tess) = geom else { unreachable!() };
    let gradient = style.has_gradient.then(|| Gradient::new(layer, ctx, &tess.clips, gradient_width(tess)));
    let strips = StripPainter::new(style, tile, target.clip, ctx.tile_to_world(&tf.tile), gradient);
    let mut cached_rotations: Option<Rc<crate::render::RotationGrid>> = None;
    let mut get_rotations = || Rc::clone(cached_rotations.get_or_insert_with(|| ctx.rotations(&tf.tile)));
    let warped = tile.warped.as_ref();
    let crs = warped.filter(|w| tile.quad.is_none() && w.cacheable).map(|w| tess.crs_points(|p| w.to_crs(p)));
    for (i, &fl) in tess.lines.iter().enumerate().skip(from) {
        let f = &bucket.features[fl.feature_index()];
        let Some(values) = paints.visible(fl, f) else { continue };
        let dash = tile.dash.unwrap_or_else(|| style.dash(dashes, Some(f), &tf.tile)).map(|i| dashes[i].texture());
        match dash {
            None => {
                if let Some(layout) = tile.feature_layout(style, f)
                    && tile.keeps_width(values, dpr)
                    && let Some(painter) = style.thin_painter(values, layout, true, &tf.tile, tile.clip)
                {
                    if let Some(ground) = &tile.ground {
                        let paths = tess.slice(fl).source_paths();
                        if ground.hides(fl.bounds, painter.reach())
                            || tile.draw_ground_paths(&painter, target, ground, paths, fl, &mut scratch.segments)
                        {
                            continue;
                        }
                    } else if let Some(globe) = &tile.globe {
                        let (paths, LineScratch { segments, vertices, .. }) =
                            (tess.slice(fl).source_paths(), &mut *scratch);
                        if tile.draw_quad_paths(
                            &painter,
                            target,
                            |p| globe.to_screen(p),
                            paths,
                            fl.is_polygon(),
                            None,
                            segments,
                            vertices,
                        ) {
                            continue;
                        }
                    } else {
                        tile.draw_thin(&painter, target, geom, i, scratch);
                        continue;
                    }
                }
            }
            Some(texture) => {
                if let Some(affine) = tile.affine
                    && values.width * dpr <= 3.0
                    && let Some(layout) = tile.feature_layout(style, f)
                    && layout.cap != crate::render::line_segment::Cap::Square
                    && let Some(painter) = style.thin_painter(values, layout, false, &tf.tile, tile.clip)
                {
                    // Keep the tessellated distances for the atlas, including tile-edge restarts.
                    let width = style.dash_width(f, &tf.tile, values.width);
                    let dash = style.flat_dash(texture, width, &tf.tile);
                    tile.draw_thin_strip(&painter, target, affine, tess, fl, dash, &mut scratch.segments);
                    continue;
                } else if let Some(quad) = tile.quad
                    && tile.thin_warp
                    && texture.length > 0.0
                    && values.width * dpr <= 3.0
                    && let Some(layout) = tile.feature_layout(style, f)
                    && layout.cap != crate::render::line_segment::Cap::Square
                    && let Some(painter) = style.thin_painter(values, layout, false, &tf.tile, tile.clip)
                {
                    let width = style.dash_width(f, &tf.tile, values.width);
                    let dash = style.projected_dash(texture, width);
                    if tile.draw_quad_paths(
                        &painter,
                        target,
                        |p| quad.eval(p),
                        tess.slice(fl).source_paths(),
                        fl.is_polygon(),
                        dash,
                        &mut scratch.segments,
                        &mut scratch.vertices,
                    ) {
                        continue;
                    }
                }
            }
        }
        let warped =
            warped.map(|_| (&mut get_rotations, crs.map(|c| c.points.iter(c.starts[i] as usize..c.points.len()))));
        strips.draw(target, &mut scratch.vertices, f, values, dash, tess.slice(fl), warped);
    }
}
