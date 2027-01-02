//! The style subset shared by untiled CPU and GPU layers.
use crate::{
    Error,
    expression::{
        self as ex,
        analysis::Dependencies as D,
        style::{LayerType, Layout, Paint},
    },
    render::{self, Ctx, dummy_tile, num},
    style::Layer,
};

pub(crate) fn layout_of(layer: &ex::style::Layer) -> &'static [Layout] {
    if *layer.layer_type() == LayerType::Line {
        &[Layout::LineJoin, Layout::LineCap, Layout::LineMiterLimit, Layout::LineRoundLimit]
    } else {
        &[]
    }
}

pub(crate) fn validate_layer(layer: &Layer, ctx: &Ctx, queries: bool) -> Result<D, Error> {
    let unsupported = |what: &str| Err(Error::Unsupported(format!("untiled features in {}: {what}", layer.id())));
    let props = layer.paint_properties();
    let layout = layer.layout_properties();
    let (prefix, paint): (_, &[Paint]) = match layer.layer_type() {
        LayerType::Symbol => {
            if layer.needs_geometry()
                || layer
                    .layout(Layout::SymbolPlacement)
                    .evaluate(&ctx.eval_context(ctx.transform.zoom.floor()))
                    .as_str()
                    != Some("point")
            {
                return unsupported("only point labels without geometry expressions are supported");
            }
            if ctx.translate(layer, "icon", &dummy_tile()) != [0.; 2] {
                return unsupported("icon-translate");
            }
            ("text", &[])
        }
        LayerType::Circle => {
            if layout.is_set(Layout::CircleSortKey) {
                return unsupported("circle sort keys");
            }
            ("circle", &render::circle::KEYS)
        }
        LayerType::Fill => {
            if props.is_set(Paint::FillPattern)
                || render::fill::rounding(layer).is_some()
                || layout.is_set(Layout::FillSortKey)
            {
                return unsupported("fill patterns, rounded corners or sort keys");
            }
            ("fill", &[Paint::FillColor, Paint::FillOpacity, Paint::FillOutlineColor])
        }
        LayerType::Line => {
            if props.is_set(Paint::LinePattern)
                || props.is_set(Paint::LineDasharray)
                || props.is_set(Paint::LineGradient)
                || layout.is_set(Layout::LineSortKey)
            {
                return unsupported("line patterns, gradients, dashes or sort keys");
            }
            if queries && layer.paint(Paint::LineOffset).input_independent_value().is_none_or(|v| num(&v) != 0.) {
                return unsupported("line-offset with queries");
            }
            (
                "line",
                &[
                    Paint::LineColor,
                    Paint::LineWidth,
                    Paint::LineOpacity,
                    Paint::LineBlur,
                    Paint::LineGapWidth,
                    Paint::LineOffset,
                ],
            )
        }
        _ => return unsupported("only fill, line, circle and point labels are supported"),
    };
    if ctx.translate(layer, prefix, &dummy_tile()) != [0.; 2] {
        return unsupported(&format!("{prefix}-translate"));
    }
    let reads = layout_of(layer)
        .iter()
        .map(|&key| layer.layout(key).dependencies())
        .chain(layer.filter().map(|f| f.dependencies()))
        .fold(D::default(), |a, b| a | b);
    let known = D::FEATURE_PROPERTIES | D::FEATURE_ID | D::GEOMETRY_TYPE | D::ZOOM | D::GLOBAL_STATE;
    if !known.contains(reads) || paint.iter().any(|&k| layer.paint(k).dependencies().contains(D::GEOMETRY)) {
        return unsupported("filter, layout or paint expression");
    }
    Ok(reads)
}
