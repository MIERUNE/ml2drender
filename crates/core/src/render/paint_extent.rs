//! Conservative per-layer paint-extent bounds, static capability descriptors, and
//! feature-state dependency queries used for dirty-region clipping and partial redraws.

use super::{BucketFeature, BucketInputs, Ctx, EXTENT, HostShape, geometry_type, num};
use crate::LayerType;
use crate::expression as ex;
use crate::expression::analysis::Dependencies as D;
use crate::expression::style::{Layout, Paint};
use crate::style::Layer;
use crate::tile::RenderTile;

/// Vector layer family supported by conservative dirty-region paint bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaintExtentKind {
    Circle,
    Fill,
    Line,
}

/// Static capability descriptor for a dirty-region-eligible vector layer type.
///
/// Centralizes per-layer sizing properties, feature-state query dependencies, translate
/// prefixes, and sort keys in `const` tables so constant-extent bounds, per-feature padding,
/// feature-state invalidation, and delta-query checks cannot drift apart.
#[derive(Clone, Copy)]
pub(crate) struct LayerPaintSpec {
    pub(crate) kind: PaintExtentKind,
    pub(crate) translate_prefix: &'static str,
    pub(crate) sort_key: Layout,
    pub(crate) size_paint_props: &'static [Paint],
    pub(crate) size_layout_props: &'static [Layout],
    pub(crate) query_extra_paint_props: &'static [Paint],
}

const CIRCLE_SPEC: LayerPaintSpec = LayerPaintSpec {
    kind: PaintExtentKind::Circle,
    translate_prefix: "circle",
    sort_key: Layout::CircleSortKey,
    size_paint_props: &[Paint::CircleRadius, Paint::CircleStrokeWidth],
    size_layout_props: &[],
    query_extra_paint_props: &[],
};

const FILL_SPEC: LayerPaintSpec = LayerPaintSpec {
    kind: PaintExtentKind::Fill,
    translate_prefix: "fill",
    sort_key: Layout::FillSortKey,
    size_paint_props: &[],
    size_layout_props: &[],
    query_extra_paint_props: &[Paint::FillPattern],
};

const LINE_SPEC: LayerPaintSpec = LayerPaintSpec {
    kind: PaintExtentKind::Line,
    translate_prefix: "line",
    sort_key: Layout::LineSortKey,
    size_paint_props: &[Paint::LineWidth, Paint::LineGapWidth, Paint::LineOffset, Paint::LineBlur],
    size_layout_props: &[Layout::LineJoin, Layout::LineMiterLimit, Layout::LineRoundLimit],
    query_extra_paint_props: &[],
};

impl LayerPaintSpec {
    /// Static descriptor for `ty`, regardless of per-layer property exclusions.
    #[inline]
    pub(crate) const fn for_type(ty: &LayerType) -> Option<&'static Self> {
        match ty {
            LayerType::Circle => Some(&CIRCLE_SPEC),
            LayerType::Fill => Some(&FILL_SPEC),
            LayerType::Line => Some(&LINE_SPEC),
            _ => None,
        }
    }

    /// Descriptor for `layer` when its painted extent is eligible for conservative dirty-region
    /// bounds (excludes fills with `fill-rounded-corner-distance`).
    #[inline]
    pub(crate) fn for_dirty_extent(layer: &Layer) -> Option<&'static Self> {
        let spec = Self::for_type(layer.layer_type())?;
        if spec.kind == PaintExtentKind::Fill && layer.paint_properties().is_set(Paint::FillRoundedCornerDistance) {
            return None;
        }
        Some(spec)
    }

    #[inline]
    pub(crate) const fn has_sizing_properties(&self) -> bool {
        !self.size_paint_props.is_empty() || !self.size_layout_props.is_empty()
    }

    #[inline]
    pub(crate) fn has_constant_size(&self, layer: &Layer) -> bool {
        self.size_paint_props.iter().all(|&p| layer.paint(p).is_feature_constant())
            && self.size_layout_props.iter().all(|&l| layer.layout(l).is_feature_constant())
    }

    #[inline]
    pub(crate) fn size_depends_on_feature_state(&self, layer: &Layer) -> bool {
        self.size_paint_props.iter().any(|&p| layer.paint(p).dependencies().contains(D::FEATURE_STATE))
    }

    #[inline]
    pub(crate) fn queries_depend_on_feature_state(&self, layer: &Layer) -> bool {
        self.size_depends_on_feature_state(layer)
            || self.query_extra_paint_props.iter().any(|&p| layer.paint(p).dependencies().contains(D::FEATURE_STATE))
    }

    #[inline]
    fn evaluate_pad_px(
        &self,
        dpr: f64,
        mut paint: impl FnMut(Paint) -> ex::Value,
        mut layout: impl FnMut(Layout) -> ex::Value,
    ) -> Option<f64> {
        match self.kind {
            PaintExtentKind::Circle => {
                circle_paint_pad_px(num(&paint(Paint::CircleRadius)), num(&paint(Paint::CircleStrokeWidth)), dpr)
            }
            PaintExtentKind::Fill => Some(FILL_PAINT_PAD_PX),
            PaintExtentKind::Line => {
                let width = num(&paint(Paint::LineWidth));
                let gap = num(&paint(Paint::LineGapWidth));
                let offset = num(&paint(Paint::LineOffset));
                let blur = num(&paint(Paint::LineBlur));
                let join = layout(Layout::LineJoin);
                let miter = num(&layout(Layout::LineMiterLimit));
                let round = num(&layout(Layout::LineRoundLimit));
                line_paint_pad_px(width, gap, offset, blur, join.as_str(), miter, round, dpr)
            }
        }
    }
}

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
    let spec = LayerPaintSpec::for_dirty_extent(layer)?;
    if (transitioning && spec.has_sizing_properties()) || !spec.has_constant_size(layer) {
        return None;
    }
    let zoom = ctx.transform.zoom;
    let pad_px = spec.evaluate_pad_px(
        ctx.transform.pixel_ratio,
        |p| ctx.eval(layer.paint(p), None, tile, zoom),
        |l| ctx.eval(layer.layout(l), None, tile, zoom),
    )?;
    let tr = ctx.translate(layer, spec.translate_prefix, tile);
    (pad_px.is_finite() && tr[0].is_finite() && tr[1].is_finite()).then_some((pad_px, tr))
}

/// Whether any geometry-sizing paint property of `layer` depends on `feature-state`
/// (requiring both pre- and post-mutation dirty bounds and a per-layer `LayerIndex` refresh).
pub(crate) fn layer_size_depends_on_feature_state(layer: &Layer) -> bool {
    LayerPaintSpec::for_type(layer.layer_type()).is_some_and(|spec| spec.size_depends_on_feature_state(layer))
}

/// Whether `feature-state` can change what queries find in `layer`: the size of its shapes, or
/// whether a fill's pattern resolves (`query_fill` leaves out polygons without their image).
pub(crate) fn layer_queries_depend_on_feature_state(layer: &Layer) -> bool {
    LayerPaintSpec::for_type(layer.layer_type()).is_some_and(|spec| spec.queries_depend_on_feature_state(layer))
}

/// World-space translation `[tx, ty]` for a dirty-region-eligible layer type (`Circle`, `Fill`, `Line`).
/// Returns `None` for unsupported layer types (e.g. `Symbol`, `Heatmap`) or non-finite values.
pub(crate) fn layer_paint_translate(layer: &Layer, ctx: &Ctx, tile: &RenderTile) -> Option<[f64; 2]> {
    let spec = LayerPaintSpec::for_dirty_extent(layer)?;
    let tr = ctx.translate(layer, spec.translate_prefix, tile);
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
    if transitioning || extent == 0 {
        return Err(());
    }
    let spec = LayerPaintSpec::for_dirty_extent(layer).ok_or(())?;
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
    let pad = spec
        .evaluate_pad_px(
            ctx.transform.pixel_ratio,
            |p| ctx.paint(layer, p, Some(&bf), tile),
            |l| ctx.layout(layer, l, Some(&bf), tile),
        )
        .ok_or(())?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::Style;

    #[test]
    fn layer_paint_specs_match_dirty_extent_and_query_capabilities() {
        let style = Style::parse(serde_json::json!({
            "version": 8,
            "sources": {"s": {"type": "geojson", "data": {"type": "FeatureCollection", "features": []}}},
            "layers": [
                {"id": "c", "type": "circle", "source": "s", "paint": {"circle-radius": ["feature-state", "r"]}},
                {"id": "f", "type": "fill", "source": "s", "paint": {"fill-pattern": ["feature-state", "pat"]}},
                {"id": "fr", "type": "fill", "source": "s", "paint": {"fill-rounded-corner-distance": 4}},
                {"id": "l", "type": "line", "source": "s", "paint": {"line-width": 2}},
                {"id": "sym", "type": "symbol", "source": "s"}
            ]
        }));

        let [circle, fill, rounded_fill, line, symbol] = &style.layers[..] else { unreachable!() };
        assert_eq!(LayerPaintSpec::for_dirty_extent(circle).unwrap().translate_prefix, "circle");
        assert!(layer_size_depends_on_feature_state(circle));
        assert!(layer_queries_depend_on_feature_state(circle));

        assert_eq!(LayerPaintSpec::for_dirty_extent(fill).unwrap().translate_prefix, "fill");
        assert!(!layer_size_depends_on_feature_state(fill));
        assert!(layer_queries_depend_on_feature_state(fill));

        assert!(LayerPaintSpec::for_type(rounded_fill.layer_type()).is_some());
        assert!(LayerPaintSpec::for_dirty_extent(rounded_fill).is_none());

        let line_spec = LayerPaintSpec::for_dirty_extent(line).unwrap();
        assert_eq!(line_spec.translate_prefix, "line");
        assert!(line_spec.has_constant_size(line));
        assert!(!layer_size_depends_on_feature_state(line));

        assert!(LayerPaintSpec::for_type(symbol.layer_type()).is_none());
        assert!(LayerPaintSpec::for_dirty_extent(symbol).is_none());
    }
}
