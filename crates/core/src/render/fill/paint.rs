//! The paint of a fill layer and of its features.

use crate::expression::style::{Layout, Paint};
use crate::render::paint_extent::{LayerPaintSpec, PaintExtentKind};
use crate::render::{
    BucketFeature, Ctx, Layer, MIN_OPACITY, PaintScan, Pass, Rgba, TileFeatures, Value, color, dummy_tile, num,
    pattern, raster,
};

pub(in crate::render) const PAINT_SPEC: LayerPaintSpec = LayerPaintSpec {
    kind: PaintExtentKind::Fill,
    translate_prefix: "fill",
    sort_key: Layout::FillSortKey,
    size_paint_props: &[],
    size_layout_props: &[],
    query_extra_paint_props: &[Paint::FillPattern],
};

/// Conservative physical-pixel padding for a fill layer's painted output (interior + 1px AA outline).
pub(in crate::render) const PAD_PX: f64 = 2.0;

/// Rounding is a paint property that changes the cached polygon geometry.
pub(crate) fn rounding(layer: &crate::expression::style::Layer) -> Option<&crate::expression::PropertyValue> {
    layer
        .paint_properties()
        .is_set(Paint::FillRoundedCornerDistance)
        .then(|| layer.paint(Paint::FillRoundedCornerDistance))
}

/// Only a direct pan anchors the outline tie break to the gesture.
pub(crate) fn can_scroll(layer: &Layer, ctx: &crate::expression::EvalContext, direct: bool, progressive: bool) -> bool {
    if rounding(layer).is_some() || (!direct && layer.paint_properties().is_set(Paint::FillPattern)) {
        return false;
    }
    if progressive && !direct {
        let aa = layer.paint(Paint::FillAntialias);
        return aa.is_constant() && !aa.evaluate(ctx).is_truthy();
    }
    true
}

/// How a fill feature is painted: plain color, or an image pattern (optionally SDF, tinted
/// with the fill color).
#[derive(Clone, Copy)]
pub(super) enum FillPaint<'a> {
    Color(Rgba),
    Pattern { img: &'a crate::sprite::StyleImage, tint: Rgba, opacity: f32 },
}

impl FillPaint<'_> {
    /// The size of a pattern. Only patterns read the varying.
    pub(super) fn pattern_size(&self) -> Option<[f32; 2]> {
        match self {
            FillPaint::Pattern { img, .. } => Some(pattern::display_size(img)),
            FillPaint::Color(_) => None,
        }
    }

    /// Fragment color for pattern position `v` with screen gradients `g` (for `fwidth`).
    pub(super) fn shade(&self, v: [f32; 2], g: &[[f32; 2]; 2]) -> Rgba {
        match self {
            FillPaint::Color(c) => *c,
            FillPaint::Pattern { img, tint, opacity } => {
                let c = pattern::sample_fill(img, v);
                if img.sdf {
                    let a = |d: [f32; 2]| pattern::sample_fill(img, [v[0] + d[0], v[1] + d[1]])[3];
                    let fwidth = (a(g[0]) - c[3]).abs() + (a(g[1]) - c[3]).abs();
                    let edge = (256.0 - 64.0) / 256.0;
                    let gamma = (fwidth * 0.5).max(1.0 / 255.0 / 16.0);
                    let alpha = raster::smoothstep(edge - gamma, edge + gamma, c[3]);
                    tint.map(|k| k * alpha * opacity)
                } else {
                    c.map(|k| k * opacity)
                }
            }
        }
    }
}

/// How one feature is drawn.
#[derive(Clone, Copy)]
pub(super) struct FeatureFill<'a> {
    pub(super) paint: FillPaint<'a>,
    pub(super) outline_color: Option<Rgba>,
    /// Whether the opacity leaves anything to see.
    pub(super) visible: bool,
    /// Whether this pass draws the interior.
    pub(super) draws_interior: bool,
}

/// Layer-wide paint state shared across all tiles in a `cpu::draw` call.
pub(super) struct FillLayerPaint<'a> {
    pub(super) transitioning: bool,
    pub(super) has_outline_color: bool,
    pub(super) has_pattern: bool,
    pub(super) constant_opaque: bool,
    pub(super) antialias: bool,
    pub(super) outline_hidden: bool,
    pattern_prop: &'a crate::expression::PropertyValue,
    const_pattern: Option<&'a crate::sprite::StyleImage>,
    pub(super) shared_paint: bool,
    shared_values: Option<(f64, Rgba, Option<Rgba>, Option<Rgba>)>,
    pub(super) rounding: Option<&'a crate::expression::PropertyValue>,
}

impl<'a> FillLayerPaint<'a> {
    pub(super) fn new(layer: &'a Layer, ctx: &'a Ctx, tiles: &[TileFeatures], pass: Pass) -> Option<Self> {
        let transitioning = ctx.has_paint_transition(layer.index);
        let has_outline_color = !ctx.is_paint_transition_unset(layer.index, Paint::FillOutlineColor)
            && (layer.paint_properties().is_set(Paint::FillOutlineColor)
                || ctx.has_paint_transition_key(layer.index, Paint::FillOutlineColor));
        let has_pattern = layer.paint_properties().is_set(Paint::FillPattern);
        let constant_opaque = !has_pattern
            && layer.paint(Paint::FillColor).is_constant()
            && layer.paint(Paint::FillOpacity).is_constant()
            && matches!(
                ctx.paint(layer, Paint::FillColor, None, &tiles.first().map_or(dummy_tile(), |t| t.tile)),
                Value::Color(c) if c.premultiplied_rgba()[3] == 1.0
            )
            && tiles.first().is_some_and(|t| num(&ctx.paint(layer, Paint::FillOpacity, None, &t.tile)) == 1.0);
        if pass == Pass::Opaque && !constant_opaque {
            return None;
        }
        let antialias = pass != Pass::Opaque
            && tiles.first().is_some_and(|t| ctx.paint(layer, Paint::FillAntialias, None, &t.tile).is_truthy());
        let outline_hidden = constant_opaque && antialias && !has_outline_color;
        let pattern_prop = layer.paint(Paint::FillPattern);
        let const_pattern = if has_pattern && pattern_prop.is_feature_constant() {
            let dummy = dummy_tile();
            let v = ctx.eval(pattern_prop, None, &dummy, ctx.transform.zoom.floor());
            Some(pattern::image_name(&v).and_then(|n| ctx.images.get(n)).map(|img| &**img)?)
        } else {
            None
        };
        // Shared layouts can have different paint, so combine groups only at draw time.
        let shared_paint = !transitioning
            && !has_pattern
            && layer.paint(Paint::FillColor).is_feature_constant()
            && layer.paint(Paint::FillOpacity).is_feature_constant()
            && (!has_outline_color || layer.paint(Paint::FillOutlineColor).is_feature_constant());
        let shared_values = shared_paint.then(|| {
            let dummy = dummy_tile();
            let opacity = num(&ctx.paint(layer, Paint::FillOpacity, None, &dummy));
            let color_value = ctx.paint(layer, Paint::FillColor, None, &dummy);
            let fill_color = color(&color_value, opacity);
            let outline_color =
                has_outline_color.then(|| color(&ctx.paint(layer, Paint::FillOutlineColor, None, &dummy), opacity));
            (opacity, fill_color, None, outline_color)
        });
        let rounding = rounding(layer);
        Some(Self {
            transitioning,
            has_outline_color,
            has_pattern,
            constant_opaque,
            antialias,
            outline_hidden,
            pattern_prop,
            const_pattern,
            shared_paint,
            shared_values,
            rounding,
        })
    }

    pub(super) fn feature(
        &self,
        layer: &Layer,
        ctx: &'a Ctx,
        tf: &TileFeatures,
        f: &BucketFeature,
        fill_scan: &mut Option<PaintScan<'_>>,
        pass: Pass,
    ) -> Option<FeatureFill<'a>> {
        let (opacity, fill_color, tint_color, outline_color) = if let Some(values) = self.shared_values {
            values
        } else if let Some(scan) = fill_scan.as_mut() {
            let row = scan.evaluate(f);
            let opacity = num(&row[0]);
            let fill_color = color(&row[1], opacity);
            let tint_color = self.has_pattern.then(|| color(&row[1], 1.0));
            let outline_color = self.has_outline_color.then(|| color(&row[2], opacity));
            #[cfg(test)]
            {
                let expected_opacity = num(&ctx.paint(layer, Paint::FillOpacity, Some(f), &tf.tile));
                assert_eq!(opacity, expected_opacity, "{}", layer.id());
                assert_eq!(fill_color, color(&ctx.paint(layer, Paint::FillColor, Some(f), &tf.tile), expected_opacity));
                if self.has_outline_color {
                    assert_eq!(
                        outline_color,
                        Some(color(&ctx.paint(layer, Paint::FillOutlineColor, Some(f), &tf.tile), expected_opacity))
                    );
                }
            }
            (opacity, fill_color, tint_color, outline_color)
        } else {
            let opacity = num(&ctx.paint(layer, Paint::FillOpacity, Some(f), &tf.tile));
            let color_value = ctx.paint(layer, Paint::FillColor, Some(f), &tf.tile);
            let fill_color = color(&color_value, opacity);
            let tint_color = self.has_pattern.then(|| color(&color_value, 1.0));
            let outline_color = self
                .has_outline_color
                .then(|| color(&ctx.paint(layer, Paint::FillOutlineColor, Some(f), &tf.tile), opacity));
            (opacity, fill_color, tint_color, outline_color)
        };
        let paint = if self.has_pattern {
            let img = match self.const_pattern {
                Some(img) => Some(img),
                None => {
                    let v = ctx.eval_paint(layer, self.pattern_prop, Some(f), &tf.tile, tf.tile.overscaled_z as f64);
                    pattern::image_name(&v).and_then(|n| ctx.images.get(n)).map(|img| &**img)
                }
            }?;
            FillPaint::Pattern { img, tint: tint_color.unwrap(), opacity: opacity as f32 }
        } else {
            FillPaint::Color(fill_color)
        };
        let draws_interior = if opacity < MIN_OPACITY { false } else { pass != Pass::Translucent };
        Some(FeatureFill { paint, outline_color, visible: opacity >= MIN_OPACITY, draws_interior })
    }
}
