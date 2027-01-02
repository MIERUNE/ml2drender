//! Paint shared by flat and globe extrusions. Cache constants in the output's
//! color precision. Layout still uses the zoom chosen by each renderer.
use super::{Ctx, Layer, dummy_tile, num};
use crate::expression::{Value, style::Paint};
use crate::render::opaque_rgb;

pub(super) trait BuildingColor: Copy + Default {
    fn rgb(value: &Value) -> Option<Self>;
}

impl BuildingColor for [u8; 3] {
    fn rgb(value: &Value) -> Option<Self> {
        opaque_rgb(value).map(|c| c.map(|v| (v * 255.).round() as u8))
    }
}

#[cfg(feature = "gpu-prototype")]
impl BuildingColor for [f32; 3] {
    fn rgb(value: &Value) -> Option<Self> {
        opaque_rgb(value)
    }
}

enum Roof<C> {
    Wall,
    Fixed(C),
    Feature,
}

pub(super) struct BuildingPaint<C> {
    pub(super) opacity: Option<f64>,
    height: Option<f64>,
    base: Option<f64>,
    wall: Option<C>,
    roof: Roof<C>,
}

pub(super) fn opacity(v: &Value) -> f64 {
    num(v).clamp(0., 1.)
}

impl<C: BuildingColor> BuildingPaint<C> {
    pub(super) fn new(layer: &Layer, ctx: &Ctx) -> Option<Self> {
        use Paint::*;
        let fixed = |key| {
            (layer.paint(key).is_feature_constant() && !ctx.has_paint_transition_key(layer.index, key))
                .then(|| ctx.paint(layer, key, None, &dummy_tile()))
        };
        let opacity = fixed(FillExtrusionOpacity).as_ref().map(opacity);
        if opacity == Some(0.) {
            return None;
        }
        let height = fixed(FillExtrusionHeight).map(|v| num(&v).max(0.));
        if height.is_some_and(|h| !h.is_finite()) {
            return None;
        }
        let roof = if !layer.paint_properties().is_set(FillExtrusionRoofColor)
            && !ctx.has_paint_transition_key(layer.index, FillExtrusionRoofColor)
        {
            Roof::Wall
        } else if let Some(v) = fixed(FillExtrusionRoofColor) {
            C::rgb(&v).map_or(Roof::Wall, Roof::Fixed)
        } else {
            Roof::Feature
        };
        Some(Self {
            opacity,
            height,
            base: fixed(FillExtrusionBase).map(|v| num(&v).max(0.)),
            wall: fixed(FillExtrusionColor).map(|v| C::rgb(&v).unwrap_or_default()),
            roof,
        })
    }

    pub(super) fn height(&self, paint: impl Fn(Paint) -> Value) -> Option<f64> {
        let height = self.height.unwrap_or_else(|| num(&paint(Paint::FillExtrusionHeight)).max(0.));
        height.is_finite().then_some(height)
    }

    // The pattern image may be missing. Only evaluate the remaining properties
    // after the caller has decided to draw this feature.
    pub(super) fn surfaces(&self, height: f64, paint: impl Fn(Paint) -> Value) -> (f64, C, C) {
        use Paint::*;
        let base = self.base.unwrap_or_else(|| num(&paint(FillExtrusionBase)).max(0.)).min(height);
        let wall = self.wall.unwrap_or_else(|| C::rgb(&paint(FillExtrusionColor)).unwrap_or_default());
        let roof = match self.roof {
            Roof::Wall => wall,
            Roof::Fixed(c) => c,
            Roof::Feature => C::rgb(&paint(FillExtrusionRoofColor)).unwrap_or(wall),
        };
        (base, wall, roof)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Renderer, View};
    use serde_json::json;

    fn layer(paint: serde_json::Value) -> Renderer {
        let style = json!({
            "version": 8,
            "sources": {"s": {"type":"geojson","data":{"type":"FeatureCollection","features":[]}}},
            "layers": [{"id":"b","source":"s","type":"fill-extrusion","paint":paint}]
        });
        Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap()
    }

    fn unexpected(key: Paint) -> Value {
        panic!("unexpected per-feature evaluation of {key:?}")
    }

    #[cfg(feature = "gpu-prototype")]
    type Color = [f32; 3];
    #[cfg(not(feature = "gpu-prototype"))]
    type Color = [u8; 3];

    #[test]
    fn transparent_layer_skips_feature_evaluation() {
        let r = layer(json!({"fill-extrusion-opacity": 0, "fill-extrusion-height": ["get", "h"]}));
        assert!(BuildingPaint::<Color>::new(&r.style.layers[0], &r.ctx()).is_none());
    }

    #[test]
    fn constants_are_evaluated_once_in_the_requested_precision() {
        let r = layer(json!({
            "fill-extrusion-opacity": 0.75, "fill-extrusion-height": 25, "fill-extrusion-base": 30,
            "fill-extrusion-color": "#ff8000", "fill-extrusion-roof-color": "#0000ff"
        }));
        fn check<C: BuildingColor + std::fmt::Debug + PartialEq>(r: &Renderer, wall: C, roof: C) {
            let b = BuildingPaint::<C>::new(&r.style.layers[0], &r.ctx()).unwrap();
            assert_eq!(b.opacity, Some(0.75));
            let h = b.height(unexpected).unwrap();
            assert_eq!(h, 25.);
            assert_eq!(b.surfaces(h, unexpected), (25., wall, roof));
        }
        check(&r, [255u8, 128, 0], [0, 0, 255]);
        #[cfg(feature = "gpu-prototype")]
        check(&r, [1f32, 128. / 255., 0.], [0., 0., 1.]);
    }

    #[test]
    fn missing_roof_color_follows_each_feature_and_base_is_clamped_per_height() {
        let r = layer(json!({
            "fill-extrusion-base": 12, "fill-extrusion-height": ["get","h"],
            "fill-extrusion-color": ["get","color"]
        }));
        let b = BuildingPaint::<Color>::new(&r.style.layers[0], &r.ctx()).unwrap();
        for (h, red, base) in [(-10., 0., 0.), (8., 0.5, 8.), (24., 1., 12.)] {
            let color = Value::from(crate::expression::color::Color::new(red, 0., 0., 1.));
            let paint = |k| match k {
                Paint::FillExtrusionHeight => Value::Number(h),
                Paint::FillExtrusionColor => color.clone(),
                _ => unexpected(k),
            };
            let height = b.height(paint).unwrap();
            assert_eq!(height, h.max(0.));
            let expected = Color::rgb(&color).unwrap();
            assert_eq!(b.surfaces(height, paint), (base, expected, expected));
        }
    }
}
