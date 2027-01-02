//! What a line layer's style says about drawing it: values every tile shares, and those of one feature.

use super::atlas::DashEntry;
use super::tessellate::{overscaling, sharp_corner_offset};
use crate::expression::{
    Value,
    style::{Layout, Paint},
};
pub(super) use crate::render::MIN_OPACITY;
use crate::render::line_segment::{self, PathPainter, ThinLayout};
use crate::render::paint_extent::{LayerPaintSpec, PaintExtentKind};
use crate::render::raster::Rgba;
use crate::render::{BucketFeature, Ctx, EXTENT, color, dummy_tile, num, pattern};
use crate::sprite::StyleImage;
use crate::style::Layer;
use crate::tile::RenderTile;
use std::rc::Rc;

pub(in crate::render) const PAINT_SPEC: LayerPaintSpec = LayerPaintSpec {
    kind: PaintExtentKind::Line,
    translate_prefix: "line",
    sort_key: Layout::LineSortKey,
    size_paint_props: &STROKE_KEYS,
    size_layout_props: &[Layout::LineJoin, Layout::LineMiterLimit, Layout::LineRoundLimit],
    query_extra_paint_props: &[],
};

pub(in crate::render) fn evaluate_pad_px(
    dpr: f64,
    mut paint: impl FnMut(Paint) -> Value,
    mut layout: impl FnMut(Layout) -> Value,
) -> Option<f64> {
    let [width, gap, offset, blur] = STROKE_KEYS.map(|key| num(&paint(key)));
    let join = layout(Layout::LineJoin);
    let miter = num(&layout(Layout::LineMiterLimit));
    let round = num(&layout(Layout::LineRoundLimit));
    pad_px(width, gap, offset, blur, join.as_str(), miter, round, dpr)
}

/// Conservative physical-pixel padding for a line layer's painted output.
///
/// Separate from picking (`query::LayerIndex`), which clips to the buffered centerline and omits
/// miter spikes, blur, and antialias outlines. Matches `line.rs` extrusion bounds:
/// - `outset = gap/2 + width * (if gap > 0 { 1 } else { 0.5 }) + 0.5 / dpr`
/// - join extrusion is bounded by `miter_limit.max(2.05)` (miter/bevel) or `round_limit.max(2.05)`
///   (round), which also covers `i8` extrusion quantization (`128 / 63 ≈ 2.032`) and square caps (`√2`)
/// - offset extrusion is bounded by `|offset| * 2.05` (`MAX_OFFSET_MITER_LENGTH = 2.0`)
#[expect(clippy::too_many_arguments)]
pub(super) fn pad_px(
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

/// Direct pans compute stroke distances independently of clip edges.
pub(crate) fn can_scroll(layer: &Layer, direct: bool, progressive: bool) -> bool {
    let props = layer.paint_properties();
    (direct || !progressive) && !props.is_set(Paint::LinePattern) && !props.is_set(Paint::LineGradient)
}

pub(super) fn shared_line_dims(layer: &Layer, ctx: &Ctx) -> Option<LinePaint> {
    (!ctx.has_paint_transition(layer.index)
        && [Paint::LineWidth, Paint::LineGapWidth, Paint::LineOffset]
            .iter()
            .all(|&k| layer.paint(k).is_feature_constant()))
    .then(|| {
        let dummy = dummy_tile();
        LinePaint {
            opacity: 1.0,
            width: num(&ctx.paint(layer, Paint::LineWidth, None, &dummy)),
            gap: num(&ctx.paint(layer, Paint::LineGapWidth, None, &dummy)),
            offset: num(&ctx.paint(layer, Paint::LineOffset, None, &dummy)),
            blur: 0.0,
            c: [0.0; 4],
        }
    })
}

/// Tile-unit to integer-zoom CSS-pixel ratio along a stroke for `line-dasharray` and `line-pattern`.
#[inline]
pub(super) fn dash_along_scale(zoom: f64, tile: &RenderTile) -> f64 {
    512.0 * 2f64.powf(zoom.floor().max(0.0) - f64::from(tile.canonical.z)) / EXTENT
}

/// Evaluate `line-dasharray` at the integer camera zoom.
#[inline]
pub(super) fn eval_dasharray(
    layer: &Layer,
    ctx: &Ctx,
    f: Option<&BucketFeature>,
    tile: &RenderTile,
    floor_zoom: f64,
) -> Value {
    ctx.eval_paint(layer, layer.paint(Paint::LineDasharray), f, tile, floor_zoom)
}

/// Whether `line-cap` makes a dash pattern round. A non-data-driven dasharray uses the layer's cap
/// only when `line-cap` is feature-constant too.
#[inline]
pub(in crate::render) fn dash_is_round(layer: &Layer, ctx: &Ctx, f: Option<&BucketFeature>, tile: &RenderTile) -> bool {
    (f.is_some() || layer.layout(Layout::LineCap).is_feature_constant())
        && ctx.layout(layer, Layout::LineCap, f, tile).as_str() == Some("round")
}

/// Shared order for the stroke shader, CPU paint scan and clip padding.
pub(super) const STROKE_KEYS: [Paint; 4] = [Paint::LineWidth, Paint::LineGapWidth, Paint::LineOffset, Paint::LineBlur];

/// The properties of a `LinePaint`, in the order of `Layer::line_plan`.
pub(super) const PAINT_KEYS: [Paint; 6] = {
    let [width, gap, offset, blur] = STROKE_KEYS;
    [Paint::LineOpacity, width, gap, offset, blur, Paint::LineColor]
};

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(super) struct LinePaint {
    pub(super) opacity: f64,
    pub(super) width: f64,
    pub(super) gap: f64,
    pub(super) offset: f64,
    pub(super) blur: f64,
    pub(super) c: Rgba,
}

impl LinePaint {
    /// `None` if the line is transparent. Layout lives in the bucket. Paint can change at fractional
    /// zooms even when the bucket is reused.
    pub(super) fn new(layer: &Layer, ctx: &Ctx, f: Option<&BucketFeature>, tile: &RenderTile) -> Option<Self> {
        let p = |name| ctx.paint(layer, name, f, tile);
        let opacity = num(&p(Paint::LineOpacity));
        if opacity < MIN_OPACITY {
            return None;
        }
        let [width, gap, offset, blur] = STROKE_KEYS.map(|key| num(&p(key)));
        Some(Self { opacity, width, gap, offset, blur, c: color(&p(Paint::LineColor), opacity) })
    }

    pub(super) fn stroke(&self) -> [f64; 4] {
        [self.width, self.gap, self.offset, self.blur]
    }
}

/// A line layer in one frame.
pub(super) struct LineStyle<'a> {
    pub(super) layer: &'a Layer,
    pub(super) ctx: &'a Ctx<'a>,
    pub(super) dpr: f64,
    floor_zoom: f64,
    /// Screen pixels per integer-zoom pixel before applying the pixel ratio.
    pub(super) zoom_scale: f64,
    pub(super) has_gradient: bool,
    pub(super) has_pattern: bool,
    /// The image of a `line-pattern` that is the same for every feature.
    pub(super) const_pattern: Option<Option<&'a Rc<StyleImage>>>,
    pub(super) transitioning: bool,
    /// Whether every feature has the same `LinePaint`.
    pub(super) shared_paint: bool,
    pub(super) shared_dims: Option<LinePaint>,
    /// Whether every feature has the same `ThinLayout`.
    pub(super) shared_layout: bool,
    shared_dash: bool,
    const_floor_width: Option<f64>,
    /// Whether thin strokes can be drawn from their centre lines, and whether the view is flat Mercator too.
    pub(super) can_thin: bool,
    pub(super) can_thin_flat: bool,
}

impl<'a> LineStyle<'a> {
    pub(super) fn new(layer: &'a Layer, ctx: &'a Ctx<'a>, counting_fragments: bool) -> Self {
        // The overdraw inspector counts fragments without a gradient or pattern.
        let props = layer.paint_properties();
        let has_gradient = !counting_fragments && props.is_set(Paint::LineGradient);
        let has_pattern = !counting_fragments && props.is_set(Paint::LinePattern);
        let dpr = ctx.transform.pixel_ratio;
        let floor_zoom = ctx.transform.zoom.floor();
        let transitioning = ctx.has_paint_transition(layer.index);
        let pattern_prop = layer.paint(Paint::LinePattern);
        let const_pattern = (has_pattern && pattern_prop.is_feature_constant()).then(|| {
            let v = ctx.eval(pattern_prop, None, &dummy_tile(), floor_zoom);
            pattern::image_name(&v).and_then(|n| ctx.images.get(n))
        });
        // Only dash and pattern spacing needs a second width. At whole zooms
        // dash_width already uses the width evaluated for the stroke.
        let const_floor_width = (floor_zoom != ctx.transform.zoom
            && !transitioning
            && (has_pattern || props.is_set(Paint::LineDasharray))
            && layer.paint(Paint::LineWidth).is_feature_constant())
        .then(|| num(&ctx.eval_paint(layer, layer.paint(Paint::LineWidth), None, &dummy_tile(), floor_zoom)));
        let can_thin = !counting_fragments && !has_gradient && !has_pattern && dpr > 0.0 && dpr.is_finite();
        Self {
            layer,
            ctx,
            dpr,
            floor_zoom,
            zoom_scale: 2f64.powf(ctx.transform.zoom - floor_zoom.max(0.0)),
            has_gradient,
            has_pattern,
            const_pattern,
            transitioning,
            shared_paint: !transitioning && PAINT_KEYS.iter().all(|&key| layer.paint(key).is_feature_constant()),
            shared_dims: shared_line_dims(layer, ctx),
            shared_layout: super::Joints::is_shared(layer),
            shared_dash: layer.paint(Paint::LineDasharray).is_feature_constant(),
            const_floor_width,
            can_thin,
            can_thin_flat: can_thin && ctx.transform.warp().is_none(),
        }
    }

    pub(super) fn paint(&self, f: Option<&BucketFeature>, tile: &RenderTile) -> Option<LinePaint> {
        LinePaint::new(self.layer, self.ctx, f, tile)
    }

    /// The image of a feature's `line-pattern`, unless it is missing.
    pub(super) fn pattern(&self, f: &BucketFeature, tile: &RenderTile) -> Option<&'a StyleImage> {
        let Self { layer, ctx, .. } = *self;
        let img = self.const_pattern.unwrap_or_else(|| {
            let v = ctx.eval_paint(layer, layer.paint(Paint::LinePattern), Some(f), tile, tile.overscaled_z as f64);
            pattern::image_name(&v).and_then(|n| ctx.images.get(n))
        });
        img.map(|img| &**img)
    }

    /// The dash of all features in the tile, or `None` if it depends on the feature. Patterns take
    /// over the whole layer.
    pub(super) fn shared_dash(&self, dashes: &mut Vec<DashEntry>, tile: &RenderTile) -> Option<Option<usize>> {
        if self.has_pattern { Some(None) } else { self.shared_dash.then(|| self.dash(dashes, None, tile)) }
    }

    /// The index in `dashes` of a dashed line, by dasharray and cap (MapLibre's LineAtlas). Dashes
    /// use the integer camera zoom.
    pub(super) fn dash(
        &self,
        dashes: &mut Vec<DashEntry>,
        f: Option<&BucketFeature>,
        tile: &RenderTile,
    ) -> Option<usize> {
        let Self { layer, ctx, .. } = *self;
        let Value::Array(a) = eval_dasharray(layer, ctx, f, tile, self.floor_zoom) else {
            return None;
        };
        if a.is_empty() {
            return None;
        }
        let round = dash_is_round(layer, ctx, f, tile);
        let found = dashes.iter().position(|d| {
            d.round == round && d.lengths.len() == a.len() && d.lengths.iter().copied().eq(a.iter().map(num))
        });
        Some(found.unwrap_or_else(|| {
            dashes.push(DashEntry { lengths: a.iter().map(num).collect(), round, texture: Default::default() });
            dashes.len() - 1
        }))
    }

    /// The line width that dashes are scaled by, at the integer zoom. A stroke can grow from zero
    /// between integer zooms. Avoid infinite texture coordinates.
    pub(super) fn dash_width(&self, f: &BucketFeature, tile: &RenderTile, width: f64) -> f64 {
        let Self { layer, ctx, floor_zoom, .. } = *self;
        if floor_zoom == ctx.transform.zoom {
            return width;
        }
        let w = self
            .const_floor_width
            .unwrap_or_else(|| num(&ctx.eval_paint(layer, layer.paint(Paint::LineWidth), Some(f), tile, floor_zoom)));
        if w > 0.0 { w } else { width }
    }

    pub(super) fn thin_layout(&self, f: Option<&BucketFeature>, tile: &RenderTile) -> ThinLayout {
        let l = |name| self.ctx.layout(self.layer, name, f, tile);
        ThinLayout {
            cap: line_segment::Cap::parse(l(Layout::LineCap).as_str()),
            join: line_segment::Join::parse(l(Layout::LineJoin).as_str()),
            miter_limit: num(&l(Layout::LineMiterLimit)),
            round_limit: num(&l(Layout::LineRoundLimit)),
        }
    }

    /// Thin projected strokes measure distance on screen. A full atlas row may draw as a solid line.
    pub(super) fn projected_dash<'d>(
        &self,
        texture: &'d super::Dash,
        width: f64,
    ) -> Option<line_segment::DashPaint<'d>> {
        let gamma = (1.0 / self.dpr / texture.length) as f32;
        (!texture.is_solid(gamma, width as f32)).then(|| line_segment::DashPaint {
            texture,
            gamma: gamma / width as f32,
            scale: 1.0 / (texture.length * width * self.dpr * self.zoom_scale),
        })
    }

    /// Thin strokes in flat Mercator use the distances of the tessellated line, in tile units.
    pub(super) fn flat_dash<'d>(
        &self,
        texture: &'d super::Dash,
        width: f64,
        tile: &RenderTile,
    ) -> Option<line_segment::DashPaint<'d>> {
        let gamma = (1.0 / self.dpr / texture.length) as f32;
        (!texture.is_solid(gamma, width as f32)).then(|| line_segment::DashPaint {
            texture,
            gamma: gamma / width as f32,
            scale: dash_along_scale(self.ctx.transform.zoom, tile) / texture.length / width,
        })
    }

    /// The painter of a stroke thin enough to draw from its centre line.
    pub(super) fn thin_painter(
        &self,
        values: LinePaint,
        layout: ThinLayout,
        solid: bool,
        tile: &RenderTile,
        clip: [usize; 4],
    ) -> Option<PathPainter> {
        let Self { ctx, dpr, .. } = *self;
        if values.gap != 0.0
            // Projected views and dashes measure an offset line along its tessellation.
            || !(values.offset == 0.0 || (self.can_thin_flat && solid && values.offset.is_finite()))
            || !(values.width > 0.0 && values.width.is_finite())
            || !(values.blur >= 0.0 && values.blur.is_finite())
            || !layout.is_eligible()
            || !values.c.iter().all(|v| (0.0..=1.0).contains(v))
        {
            return None;
        }
        let outset_px = values.width * 0.5 * dpr + 0.5;
        let blur_px = values.blur * dpr + 1.0;
        if !(outset_px <= line_segment::MAX_OUTSET_PX
            && outset_px > 0.0
            && blur_px > 0.0
            && (blur_px as f32).is_normal())
        {
            return None;
        }
        let [a, b] = [[0.0, 0.0], [1.0, 0.0]].map(|p| ctx.transform.world_to_screen(p));
        let shift = line_segment::Shift {
            by: values.offset * dpr,
            axis: [(b[0] - a[0]) / dpr, (b[1] - a[1]) / dpr],
            corner: sharp_corner_offset(overscaling(tile)) * ctx.tile_px(tile) * dpr / EXTENT,
        };
        Some(PathPainter::new(clip, layout, values.c, outset_px, blur_px, shift, ctx.transform.pan.is_some()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_fractional_dashes_and_patterns_need_a_separate_width() {
        use crate::{Renderer, View};
        use serde_json::json;

        let mut style = json!({
            "version": 8,
            "sources": {"s": {"type": "geojson", "data": {"type": "FeatureCollection", "features": []}}},
            "layers": [{"id": "l", "type": "line", "source": "s", "paint": {
                "line-width": ["interpolate", ["linear"], ["zoom"], 2, 2, 3, 6]
            }}]
        });
        let widths = |style: &serde_json::Value, zoom| {
            let view = View { zoom, tiled: false, ..View::tile(0, 0, 0, 512) };
            let r = Renderer::new(&style.to_string(), view).unwrap();
            let ctx = r.ctx();
            let line = LineStyle::new(&r.style.layers[0], &ctx, false);
            (line.paint(None, &dummy_tile()).unwrap().width, line.const_floor_width)
        };
        assert_eq!(widths(&style, 2.5), (4., None));
        let mut patterned = style.clone();
        patterned["layers"][0]["paint"]["line-pattern"] = json!("stripe");
        assert_eq!(widths(&patterned, 2.5), (4., Some(2.)));
        style["layers"][0]["paint"]["line-dasharray"] = json!([3, 2]);
        assert_eq!(widths(&style, 2.), (2., None));
        assert_eq!(widths(&style, 2.5), (4., Some(2.)));
    }

    #[test]
    fn dash_scale_uses_the_integer_camera_zoom_and_canonical_tile() {
        let mut tile = dummy_tile();
        assert_eq!(dash_along_scale(-0.5, &tile), 512. / EXTENT);
        tile.canonical.z = 12;
        tile.overscaled_z = 15;
        assert_eq!(dash_along_scale(15.75, &tile), 4096. / EXTENT);
        assert_eq!(dash_along_scale(16., &tile), 8192. / EXTENT);
    }
}
