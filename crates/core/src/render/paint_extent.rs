//! Conservative per-layer paint-extent bounds and feature-state dependency queries
//! used for dirty-region clipping and partial redraws.

use super::{BucketFeature, BucketInputs, Ctx, EXTENT, HostShape, geometry_type, num};
use crate::expression as ex;
use crate::style::Layer;
use crate::tile::RenderTile;

/// Conservative physical-pixel padding beyond raw feature geometry for a circle layer's
/// painted output (radius + stroke width + subpixel/AA margin).
pub(crate) fn circle_paint_pad_px(radius: f64, stroke_width: f64, dpr: f64) -> Option<f64> {
    if !(radius >= 0.0 && stroke_width >= 0.0 && (radius + stroke_width).is_finite() && dpr.is_finite() && dpr > 0.0) {
        return None;
    }
    Some((radius + stroke_width) * dpr + 2.0)
}

/// Conservative physical-pixel padding for a fill layer's painted output (interior + 1px AA outline).
pub(crate) const FILL_PAINT_PAD_PX: f64 = 2.0;

/// Conservative physical-pixel padding for a line layer's painted output.
///
/// Separate from picking (`query::LayerIndex`), which clips to the buffered centerline and omits
/// miter spikes, blur, and antialias outlines. Matches `line.rs` extrusion bounds:
/// - `outset = gap/2 + width * (if gap > 0 { 1 } else { 0.5 }) + 0.5 / dpr`
/// - join extrusion is bounded by `miter_limit.max(2.05)` (miter/bevel) or `round_limit.max(2.05)`
///   (round), which also covers `i8` extrusion quantization (`128 / 63 ≈ 2.032`) and square caps (`√2`)
/// - offset extrusion is bounded by `|offset| * 2.05` (`MAX_OFFSET_MITER_LENGTH = 2.0`)
#[allow(clippy::too_many_arguments)]
pub(crate) fn line_paint_pad_px(
    width: f64,
    gap: f64,
    offset: f64,
    blur: f64,
    join: Option<&str>,
    miter_limit: f64,
    round_limit: f64,
    dpr: f64,
) -> Option<f64> {
    if ![width, gap, offset, blur, miter_limit, round_limit, dpr].iter().all(|v| v.is_finite())
        || width < 0.0
        || gap < 0.0
        || blur < 0.0
        || !(dpr > 0.0)
    {
        return None;
    }
    let half_stroke = if gap > 0.0 { gap * 0.5 + width } else { width * 0.5 };
    let outset = half_stroke + 0.5 / dpr;
    let join_scale = match join {
        Some("miter") | Some("bevel") => miter_limit.max(2.05),
        Some("round") => round_limit.max(2.05),
        _ => miter_limit.max(round_limit).max(2.05),
    };
    let pad = (outset * join_scale + offset.abs() * 2.05 + blur) * dpr + 2.5;
    pad.is_finite().then_some(pad)
}

/// Conservative feature-constant paint padding `(pad_px, translate_world)` for a style layer.
/// Returns `None` when the layer's painted extent cannot be bounded conservatively without
/// per-feature evaluation (e.g. symbol/heatmap, transitioning size, rounded fill corners,
/// or data-driven circle/line dimensions).
pub(crate) fn constant_layer_paint_extent(
    layer: &Layer,
    ctx: &Ctx,
    tile: &RenderTile,
    transitioning: bool,
) -> Option<(f64, [f64; 2])> {
    use crate::LayerType;
    use crate::expression::style::{Layout, Paint};
    let dpr = ctx.transform.pixel_ratio;
    let zoom = ctx.transform.zoom;
    let (pad_px, tr) = match layer.layer_type() {
        LayerType::Circle => {
            if transitioning
                || !layer.paint(Paint::CircleRadius).is_feature_constant()
                || !layer.paint(Paint::CircleStrokeWidth).is_feature_constant()
            {
                return None;
            }
            let r = num(&ctx.eval(layer.paint(Paint::CircleRadius), None, tile, zoom));
            let sw = num(&ctx.eval(layer.paint(Paint::CircleStrokeWidth), None, tile, zoom));
            (circle_paint_pad_px(r, sw, dpr)?, ctx.translate(layer, "circle", tile))
        }
        LayerType::Fill => {
            if layer.paint_properties().is_set(Paint::FillRoundedCornerDistance) {
                return None;
            }
            (FILL_PAINT_PAD_PX, ctx.translate(layer, "fill", tile))
        }
        LayerType::Line => {
            if transitioning
                || !layer.paint(Paint::LineWidth).is_feature_constant()
                || !layer.paint(Paint::LineGapWidth).is_feature_constant()
                || !layer.paint(Paint::LineOffset).is_feature_constant()
                || !layer.paint(Paint::LineBlur).is_feature_constant()
                || !layer.layout(Layout::LineJoin).is_feature_constant()
                || !layer.layout(Layout::LineMiterLimit).is_feature_constant()
                || !layer.layout(Layout::LineRoundLimit).is_feature_constant()
            {
                return None;
            }
            let width = num(&ctx.eval(layer.paint(Paint::LineWidth), None, tile, zoom));
            let gap = num(&ctx.eval(layer.paint(Paint::LineGapWidth), None, tile, zoom));
            let offset = num(&ctx.eval(layer.paint(Paint::LineOffset), None, tile, zoom));
            let blur = num(&ctx.eval(layer.paint(Paint::LineBlur), None, tile, zoom));
            let join = ctx.eval(layer.layout(Layout::LineJoin), None, tile, zoom);
            let miter = num(&ctx.eval(layer.layout(Layout::LineMiterLimit), None, tile, zoom));
            let round = num(&ctx.eval(layer.layout(Layout::LineRoundLimit), None, tile, zoom));
            let pad = line_paint_pad_px(width, gap, offset, blur, join.as_str(), miter, round, dpr)?;
            (pad, ctx.translate(layer, "line", tile))
        }
        _ => return None,
    };
    (pad_px.is_finite() && tr[0].is_finite() && tr[1].is_finite()).then_some((pad_px, tr))
}

/// Whether any geometry-sizing paint property of `layer` depends on `feature-state`
/// (requiring both pre- and post-mutation dirty bounds and a per-layer `LayerIndex` refresh).
pub(crate) fn layer_size_depends_on_feature_state(layer: &Layer) -> bool {
    use crate::LayerType;
    use crate::expression::{analysis::Dependencies as D, style::Paint};
    match layer.layer_type() {
        LayerType::Circle => {
            layer.paint(Paint::CircleRadius).dependencies().contains(D::FEATURE_STATE)
                || layer.paint(Paint::CircleStrokeWidth).dependencies().contains(D::FEATURE_STATE)
        }
        LayerType::Line => {
            layer.paint(Paint::LineWidth).dependencies().contains(D::FEATURE_STATE)
                || layer.paint(Paint::LineGapWidth).dependencies().contains(D::FEATURE_STATE)
                || layer.paint(Paint::LineOffset).dependencies().contains(D::FEATURE_STATE)
                || layer.paint(Paint::LineBlur).dependencies().contains(D::FEATURE_STATE)
        }
        _ => false,
    }
}

/// Whether `feature-state` can change what queries find in `layer`: the size of its shapes, or
/// whether a fill's pattern resolves (`query_fill` leaves out polygons without their image).
pub(crate) fn layer_queries_depend_on_feature_state(layer: &Layer) -> bool {
    use crate::expression::{analysis::Dependencies as D, style::Paint};
    layer_size_depends_on_feature_state(layer)
        || (layer.layer_type() == &crate::LayerType::Fill
            && layer.paint(Paint::FillPattern).dependencies().contains(D::FEATURE_STATE))
}

/// World-space translation `[tx, ty]` for a dirty-region-eligible layer type (`Circle`, `Fill`, `Line`).
/// Returns `None` for unsupported layer types (e.g. `Symbol`, `Heatmap`) or non-finite values.
pub(crate) fn layer_paint_translate(layer: &Layer, ctx: &Ctx, tile: &RenderTile) -> Option<[f64; 2]> {
    use crate::LayerType;
    use crate::expression::style::Paint;
    let kind = match layer.layer_type() {
        LayerType::Circle => "circle",
        LayerType::Fill => {
            if layer.paint_properties().is_set(Paint::FillRoundedCornerDistance) {
                return None;
            }
            "fill"
        }
        LayerType::Line => "line",
        _ => return None,
    };
    let tr = ctx.translate(layer, kind, tile);
    (tr[0].is_finite() && tr[1].is_finite()).then_some(tr)
}

/// Evaluate conservative physical-pixel paint padding for one matched source feature `f` in `layer`.
///
/// Returns `Ok(None)` when `f` is excluded by either filter, `Ok(Some(pad_px))` with the
/// conservative paint padding under the current `ctx` state, or `Err(())` when the layer is
/// ineligible (transitioning, unsupported type, or non-finite size).
#[allow(clippy::too_many_arguments)]
pub(crate) fn feature_layer_paint_pad_px(
    layer: &Layer,
    ctx: &Ctx,
    tile: &RenderTile,
    extent: u32,
    feat_index: usize,
    f: &crate::mvt::Feature,
    transitioning: bool,
) -> Result<Option<f64>, ()> {
    use crate::LayerType;
    use crate::expression::style::{Layout, Paint};
    if transitioning || extent == 0 {
        return Err(());
    }
    let scale = EXTENT / extent as f64;
    let canonical = Ctx::canonical(tile);
    let mut id = f.id.clone();
    let mut feature = ex::Feature::new(f.properties.clone());
    feature.id = id.as_ref().map(crate::mvt::FeatureId::to_value);
    feature.geometry_type = Some(geometry_type(f.ty));
    let input = HostShape { geometry: &f.geometry, ty: f.ty, scale, tile: canonical };
    let row = ex::spatial::SpatialRow::new(feat_index, &input);
    if !ctx.passes_filters(layer, tile.overscaled_z as f64, &feature, &row) {
        return Ok(None);
    }
    let needs_geometry = ctx
        .bucket_inputs
        .and_then(|b| b.get(&layer.bucket_id))
        .map_or_else(|| BucketInputs::retains_geometry(layer), |g| g.geometry_readers != 0);
    let spatial = needs_geometry.then(|| Box::new(input.store()));
    layer.promote_bucket_id(&mut feature);
    if layer.promote_id.is_some() {
        id = feature.id.clone().map(crate::mvt::FeatureId::from);
    }
    let bf = BucketFeature { feature, id, ty: f.ty, sort_key: 0.0, index: feat_index, spatial };
    let dpr = ctx.transform.pixel_ratio;
    let pad = match layer.layer_type() {
        LayerType::Circle => {
            let r = num(&ctx.paint(layer, Paint::CircleRadius, Some(&bf), tile));
            let sw = num(&ctx.paint(layer, Paint::CircleStrokeWidth, Some(&bf), tile));
            circle_paint_pad_px(r, sw, dpr).ok_or(())?
        }
        LayerType::Fill => {
            if layer.paint_properties().is_set(Paint::FillRoundedCornerDistance) {
                return Err(());
            }
            FILL_PAINT_PAD_PX
        }
        LayerType::Line => {
            let width = num(&ctx.paint(layer, Paint::LineWidth, Some(&bf), tile));
            let gap = num(&ctx.paint(layer, Paint::LineGapWidth, Some(&bf), tile));
            let offset = num(&ctx.paint(layer, Paint::LineOffset, Some(&bf), tile));
            let blur = num(&ctx.paint(layer, Paint::LineBlur, Some(&bf), tile));
            let join = ctx.layout(layer, Layout::LineJoin, Some(&bf), tile);
            let miter = num(&ctx.layout(layer, Layout::LineMiterLimit, Some(&bf), tile));
            let round = num(&ctx.layout(layer, Layout::LineRoundLimit, Some(&bf), tile));
            line_paint_pad_px(width, gap, offset, blur, join.as_str(), miter, round, dpr).ok_or(())?
        }
        _ => return Err(()),
    };
    Ok(Some(pad))
}

/// Optional per-layer paint-padding bound for flat-Mercator early culling:
/// - `Observe(&mut f64)`: full-frame render that will be retained; records the maximum
///   conservative paint padding across every drawn feature in the layer (`f64::INFINITY` if
///   unbounded or non-finite).
/// - `Clip(f64)`: dirty-region redraw reusing that bound (updated with post-mutation
///   `feature-state` or edited GeoJSON pads) so data-driven and `feature-state`-sized layers can
///   cull off-clip features before building `BucketFeature`s or evaluating `PaintScan`.
pub(crate) enum PaintPadHint<'a> {
    Observe(&'a mut f64),
    Clip(f64),
}
