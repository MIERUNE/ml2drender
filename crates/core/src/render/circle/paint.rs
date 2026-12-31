//! Circle sizing for drawing, feature queries and incremental repaints.
use super::*;
use crate::render::paint_extent::{LayerPaintSpec, PaintExtentKind};
use ex::style::{Layout, Paint};

pub(in crate::render) const PAINT_SPEC: LayerPaintSpec = LayerPaintSpec {
    kind: PaintExtentKind::Circle,
    translate_prefix: "circle",
    sort_key: Layout::CircleSortKey,
    size_paint_props: &[Paint::CircleRadius, Paint::CircleStrokeWidth],
    size_layout_props: &[],
    query_extra_paint_props: &[],
};

pub(in crate::render) fn evaluate_pad_px(dpr: f64, mut paint: impl FnMut(Paint) -> Value) -> Option<f64> {
    pad_px(num(&paint(Paint::CircleRadius)), num(&paint(Paint::CircleStrokeWidth)), dpr)
}

/// Conservative physical-pixel padding beyond raw feature geometry for a circle layer's
/// painted output (radius + stroke width + subpixel/AA margin).
pub(super) fn pad_px(radius: f64, stroke_width: f64, dpr: f64) -> Option<f64> {
    if !(radius >= 0.0 && stroke_width >= 0.0 && (radius + stroke_width).is_finite() && dpr.is_finite() && dpr > 0.0) {
        return None;
    }
    Some((radius + stroke_width) * dpr + 2.0)
}

/// Stroke widths below this render no circle stroke, matching GL JS.
const MIN_STROKE_WIDTH: f32 = 0.01;

/// Screen-space disk extent, soft-edge width, and inner stroke boundary shared by CPU and GPU circles.
#[derive(Clone, Copy, Debug)]
pub(super) struct CircleDisk {
    pub(super) size: f64,
    pub(super) blur: f32,
    pub(super) edge: Option<f32>,
}

impl CircleDisk {
    #[inline]
    pub(super) fn new(radius: f32, stroke_width: f32, blur: f32, pixel_ratio: f64) -> Self {
        let total = radius + stroke_width;
        let size = f64::from(total) * pixel_ratio;
        let blur = (1.0 / pixel_ratio as f32 / total).max(blur);
        let edge = (stroke_width >= MIN_STROKE_WIDTH).then(|| radius / total);
        Self { size, blur, edge }
    }

    #[cfg(feature = "gpu-prototype")]
    pub(super) fn shader_edge(&self) -> f32 {
        self.edge.unwrap_or(-1.0)
    }
}

#[derive(Clone, Copy)]
pub(super) struct CirclePaint {
    pub(super) radius: f32,
    pub(super) blur: f32,
    pub(super) stroke_width: f32,
    pub(super) fill: Rgba,
    pub(super) stroke: Rgba,
}
