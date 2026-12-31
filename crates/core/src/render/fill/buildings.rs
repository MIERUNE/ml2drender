//! The buildings of a `fill-extrusion` layer before the camera and the light apply: footprints in
//! tile units, heights in metres and unlit colors.
use super::*;
use crate::expression::Value;
use crate::expression::style::{Layout, Light, Paint, RootProperties};

/// Parsed `light` root properties shared by CPU orthographic and WebGPU extrusion shading.
#[derive(Clone, Copy, Debug)]
pub(in crate::render) struct SceneLight {
    pub(in crate::render) anchor_map: bool,
    pub(in crate::render) radius: f64,
    pub(in crate::render) azimuth_deg: f64,
    pub(in crate::render) polar_deg: f64,
    pub(in crate::render) color: [f32; 3],
    pub(in crate::render) intensity: f32,
    pub(in crate::render) shadow_intensity: f32,
    pub(in crate::render) explicit_ambient_color: Option<[f32; 3]>,
    pub(in crate::render) explicit_ambient_intensity: Option<f32>,
}

impl SceneLight {
    pub(in crate::render) fn eval(light: Option<&RootProperties<Light>>, ctx: &Ctx) -> Self {
        let env = ctx.eval_environment(ctx.transform.zoom);
        let eval_prop = |k: Light| light.and_then(|l| l.evaluate(k, &env));
        let anchor_map = eval_prop(Light::Anchor).as_ref().and_then(Value::as_str) == Some("map");
        let [radius, azimuth_deg, polar_deg] = match eval_prop(Light::Position) {
            Some(Value::NumberArray(p)) if p.len() == 3 => [p[0], p[1], p[2]],
            Some(Value::Array(p)) if p.len() == 3 => {
                [p[0].as_f64().unwrap_or(1.15), p[1].as_f64().unwrap_or(210.0), p[2].as_f64().unwrap_or(30.0)]
            }
            _ => [1.15, 210.0, 30.0],
        };
        let color = eval_prop(Light::Color).and_then(|v| opaque_rgb(&v)).unwrap_or([1.0, 1.0, 1.0]);
        let intensity = eval_prop(Light::Intensity).map_or(0.5, |v| num(&v).clamp(0.0, 1.0) as f32);
        let shadow_intensity = eval_prop(Light::ShadowIntensity).map_or(0.0, |v| num(&v).clamp(0.0, 1.0) as f32);
        let explicit_ambient_color = light
            .is_some_and(|l| l.get(Light::AmbientColor).is_some())
            .then(|| eval_prop(Light::AmbientColor).and_then(|v| opaque_rgb(&v)))
            .flatten();
        let explicit_ambient_intensity = light
            .is_some_and(|l| l.get(Light::AmbientIntensity).is_some())
            .then(|| eval_prop(Light::AmbientIntensity).map(|v| num(&v).clamp(0.0, 1.0) as f32))
            .flatten();
        Self {
            anchor_map,
            radius,
            azimuth_deg,
            polar_deg,
            color,
            intensity,
            shadow_intensity,
            explicit_ambient_color,
            explicit_ambient_intensity,
        }
    }

    /// Light azimuth in screen space (radians clockwise from top of viewport).
    #[inline]
    pub(in crate::render) fn screen_azimuth_rad(&self, ctx: &Ctx) -> f64 {
        let deg = if self.anchor_map { self.azimuth_deg - ctx.transform.bearing_deg } else { self.azimuth_deg };
        deg.to_radians()
    }

    /// Light azimuth in north-up map space (radians clockwise from north).
    #[cfg(feature = "gpu-prototype")]
    #[inline]
    pub(in crate::render) fn map_azimuth_rad(&self, ctx: &Ctx) -> f64 {
        let az = self.azimuth_deg.to_radians();
        if self.anchor_map { az } else { az - ctx.transform.bearing_rad }
    }
}

/// How a roof rises above its walls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::render) enum RoofShape {
    Flat,
    Skillion,
    Gabled,
    Gambrel,
    Saltbox,
    Round,
    Hipped,
    HalfHipped,
    Mansard,
    Pyramidal,
    Dome,
}

impl RoofShape {
    pub(super) fn parse(s: Option<&str>) -> Self {
        match s {
            Some("skillion") => Self::Skillion,
            Some("gabled") => Self::Gabled,
            Some("gambrel") => Self::Gambrel,
            Some("saltbox") => Self::Saltbox,
            Some("round") => Self::Round,
            Some("hipped") => Self::Hipped,
            Some("half_hipped") => Self::HalfHipped,
            Some("mansard") => Self::Mansard,
            Some("pyramidal") => Self::Pyramidal,
            Some("dome") => Self::Dome,
            _ => Self::Flat,
        }
    }
}

#[derive(PartialEq)]
pub(super) struct BuildingStyle {
    pub(super) group: usize,
    pub(super) height: f64,
    pub(super) base: f64,
    pub(super) opacity: f64,
    pub(super) wall: [u8; 3],
    pub(super) roof: [u8; 3],
    pub(super) shape: RoofShape,
    pub(super) direction: Option<f64>,
    pub(super) rise: Option<f64>,
}

/// Keep omitted values distinct from an explicit zero (flat roof or due north).
pub(super) struct BuildingProperties {
    opacity: Option<f64>,
    roof_color: bool,
    shape: bool,
    direction: bool,
    height: bool,
}

impl BuildingProperties {
    pub(super) fn new(layer: &Layer, ctx: &Ctx) -> Self {
        let key = Paint::FillExtrusionOpacity;
        let opacity = (!ctx.has_paint_transition(layer.index) && layer.paint(key).is_feature_constant())
            .then(|| num(&ctx.paint(layer, key, None, &dummy_tile())).clamp(0., 1.));
        Self {
            opacity,
            roof_color: layer.paint_properties().is_set(Paint::FillExtrusionRoofColor),
            shape: layer.layout_properties().is_set(Layout::FillExtrusionRoofShape),
            direction: layer.layout_properties().is_set(Layout::FillExtrusionRoofDirection),
            height: layer.paint_properties().is_set(Paint::FillExtrusionRoofHeight),
        }
    }

    pub(super) fn evaluate(
        &self,
        layer: &Layer,
        ctx: &Ctx,
        feature: &BucketFeature,
        tile: &RenderTile,
        group: usize,
    ) -> Option<BuildingStyle> {
        let paint = |key| ctx.paint(layer, key, Some(feature), tile);
        // Hidden buildings neither write depth nor cast shadows.
        let opacity = self.opacity.unwrap_or_else(|| num(&paint(Paint::FillExtrusionOpacity)).clamp(0., 1.));
        if opacity <= 0. {
            return None;
        }
        let height = num(&paint(Paint::FillExtrusionHeight)).max(0.);
        if !height.is_finite() {
            return None;
        }
        let base = num(&paint(Paint::FillExtrusionBase)).clamp(0., height);
        let tint = |key| building_rgb(&paint(key));
        let wall = tint(Paint::FillExtrusionColor).unwrap_or_default();
        let roof = self.roof_color.then(|| tint(Paint::FillExtrusionRoofColor)).flatten().unwrap_or(wall);
        let layout = |key| ctx.layout(layer, key, Some(feature), tile);
        let shape = if self.shape {
            RoofShape::parse(layout(Layout::FillExtrusionRoofShape).as_str())
        } else {
            RoofShape::Flat
        };
        let direction = self.direction.then(|| layout(Layout::FillExtrusionRoofDirection).as_f64()).flatten();
        let rise = self
            .height
            .then(|| paint(Paint::FillExtrusionRoofHeight))
            .filter(|v| !matches!(v, Value::Null))
            .map(|v| num(&v).max(0.));
        Some(BuildingStyle { group, height, base, opacity, wall, roof, shape, direction, rise })
    }
}

pub(in crate::render) struct Building<'a> {
    pub(in crate::render) feature: &'a BucketFeature,
    /// Metres above the ground.
    pub(in crate::render) height: f64,
    pub(in crate::render) base: f64,
    pub(in crate::render) opacity: f32,
    pub(in crate::render) wall: [u8; 3],
    pub(in crate::render) roof: [u8; 3],
    pub(in crate::render) shape: RoofShape,
    pub(in crate::render) roof_height: Option<f64>,
    /// Degrees clockwise from north.
    pub(in crate::render) roof_direction: Option<f64>,
    bucket: &'a FillBucket,
    polygons: &'a [FillPolygon],
    triangles: &'a [u32],
}

/// One polygon, its outer ring first. Not clipped to the tile.
pub(in crate::render) struct Footprint<'a> {
    pub(in crate::render) points: &'a [[f64; 2]],
    pub(in crate::render) ring_lens: &'a [usize],
    /// Indices into `points`.
    pub(in crate::render) triangles: &'a [u32],
}

impl Building<'_> {
    /// Whether it has a roof. Lines only have walls.
    pub(in crate::render) fn is_area(&self) -> bool {
        self.feature.ty == GeomType::Polygon
    }

    pub(in crate::render) fn footprints(&self) -> impl Iterator<Item = Footprint<'_>> {
        self.polygons.iter().map(|p| Footprint {
            points: &self.bucket.points[p.points.clone()],
            ring_lens: &self.bucket.ring_lens[p.ring_lens.clone()],
            triangles: p.triangles.get().map_or(&[], |range| &self.triangles[range.clone()]),
        })
    }
}

/// The color without its alpha, as only fill-extrusion-opacity applies.
pub(in crate::render) fn opaque_rgb(v: &Value) -> Option<[f32; 3]> {
    v.as_color()?;
    let [r, g, b, a] = crate::render::color(v, 1.);
    let a = if a > 0. { a } else { 1. };
    Some([r, g, b].map(|c| (c / a).clamp(0., 1.)))
}

fn building_rgb(v: &Value) -> Option<[u8; 3]> {
    opaque_rgb(v).map(|c| c.map(|c| (c * 255.).round() as u8))
}

/// The buildings of a layer, evaluated once for all that a frame draws from them.
pub(in crate::render) struct Buildings {
    /// By tile.
    buckets: Vec<Rc<FillBucket>>,
    all: Vec<Evaluated>,
}

struct Evaluated {
    tile: usize,
    style: BuildingStyle,
}

impl Buildings {
    pub(in crate::render) fn new(layer: &Layer, ctx: &Ctx, tiles: &[TileFeatures]) -> Self {
        let properties = BuildingProperties::new(layer, ctx);
        if properties.opacity == Some(0.) {
            return Self { buckets: vec![], all: vec![] };
        }
        let rounding = layer
            .layout_properties()
            .is_set(Layout::FillExtrusionRoundedCornerDistance)
            .then(|| layer.layout(Layout::FillExtrusionRoundedCornerDistance));
        let (mut earcut, mut holes, mut scratch) = (None, Vec::new(), Vec::new());
        let mut out = Self { buckets: Vec::with_capacity(tiles.len()), all: Vec::new() };
        for (tile, tf) in tiles.iter().enumerate() {
            let bucket = fill_bucket_for_tile(layer, ctx, tf, rounding);
            let mut triangles = bucket.triangles.borrow_mut();
            for (group, &(index, ref polygons)) in bucket.groups.iter().enumerate() {
                let feature = &bucket.features[index];
                let Some(style) = properties.evaluate(layer, ctx, feature, &tf.tile, group) else { continue };
                if feature.ty == GeomType::Polygon {
                    for p in &bucket.polygons[polygons.clone()] {
                        let points = &bucket.points[p.points.clone()];
                        let rings = &bucket.ring_lens[p.ring_lens.clone()];
                        p.ensure_triangles(points, rings, &mut triangles, &mut earcut, &mut holes, &mut scratch);
                    }
                }
                out.all.push(Evaluated { tile, style });
            }
            drop(triangles);
            out.buckets.push(bucket);
        }
        out
    }

    /// Keep the full precision and fast paths of layers with one opacity.
    pub(in crate::render) fn uniform_opacity(&self) -> Option<f32> {
        let Some(first) = self.all.first() else { return Some(0.) };
        self.all.iter().all(|b| b.style.opacity == first.style.opacity).then_some(first.style.opacity as f32)
    }

    /// Visit each building with the index of its tile, in drawing order.
    pub(in crate::render) fn visit(&self, mut f: impl FnMut(usize, &Building)) {
        for group in self.all.chunk_by(|a, b| a.tile == b.tile) {
            let bucket = &*self.buckets[group[0].tile];
            let triangles = bucket.triangles.borrow();
            for b in group {
                let (feature, polygons) = &bucket.groups[b.style.group];
                let building = Building {
                    feature: &bucket.features[*feature],
                    height: b.style.height,
                    base: b.style.base,
                    opacity: b.style.opacity as f32,
                    wall: b.style.wall,
                    roof: b.style.roof,
                    shape: b.style.shape,
                    roof_height: b.style.rise,
                    roof_direction: b.style.direction,
                    bucket,
                    polygons: &bucket.polygons[polygons.clone()],
                    triangles: &triangles,
                };
                f(b.tile, &building);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::Style;
    use crate::tile::Transform;
    use serde_json::json;

    #[test]
    fn scene_light_defaults_and_anchor_rotation_agree() {
        let style_default = Style::parse(json!({"version": 8, "sources": {}, "layers": []}));
        let style_map = Style::parse(json!({
            "version": 8,
            "light": {
                "anchor": "map",
                "position": [1.4, 135, 40],
                "color": "#ff8844",
                "intensity": 0.7,
                "shadow-intensity": 0.45,
                "ambient-color": "#336699",
                "ambient-intensity": 0.25
            },
            "sources": {},
            "layers": []
        }));
        let style_vp = Style::parse(json!({
            "version": 8,
            "light": {
                "anchor": "viewport",
                "position": [1.4, 135, 40]
            },
            "sources": {},
            "layers": []
        }));
        let images = crate::sprite::ImageMap::default();
        for bearing in [0.0, 27.5, -110.0, 180.0] {
            let tr = Transform::new([0.0, 0.0], 14.0, bearing, 256.0, 256.0, 1.0);
            let ctx = Ctx::new(&tr, &images);
            let def = SceneLight::eval(style_default.light.as_deref(), &ctx);
            assert!(!def.anchor_map);
            assert_eq!([def.radius, def.azimuth_deg, def.polar_deg], [1.15, 210.0, 30.0]);
            assert_eq!(def.color, [1.0, 1.0, 1.0]);
            assert_eq!(def.intensity, 0.5);
            assert_eq!(def.shadow_intensity, 0.0);
            assert!(def.explicit_ambient_color.is_none());
            assert!(def.explicit_ambient_intensity.is_none());

            let map = SceneLight::eval(style_map.light.as_deref(), &ctx);
            assert!(map.anchor_map);
            assert!((map.radius - 1.4).abs() < 1e-12);
            assert!((map.azimuth_deg - 135.0).abs() < 1e-12);
            assert!((map.polar_deg - 40.0).abs() < 1e-12);
            assert!((map.intensity - 0.7).abs() < 1e-6);
            assert!((map.shadow_intensity - 0.45).abs() < 1e-6);
            assert!(map.explicit_ambient_color.is_some());
            assert!((map.explicit_ambient_intensity.unwrap() - 0.25).abs() < 1e-6);
            #[cfg(feature = "gpu-prototype")]
            {
                // Rotating the north-up map azimuth by `bearing_rad` gives screen azimuth.
                assert!((map.map_azimuth_rad(&ctx) + tr.bearing_rad - map.screen_azimuth_rad(&ctx)).abs() < 1e-12);
                let vp = SceneLight::eval(style_vp.light.as_deref(), &ctx);
                assert!(!vp.anchor_map);
                assert!((vp.map_azimuth_rad(&ctx) + tr.bearing_rad - vp.screen_azimuth_rad(&ctx)).abs() < 1e-12);
            }
            #[cfg(not(feature = "gpu-prototype"))]
            {
                let vp = SceneLight::eval(style_vp.light.as_deref(), &ctx);
                assert!(!vp.anchor_map);
                assert!((vp.screen_azimuth_rad(&ctx) - 135.0_f64.to_radians()).abs() < 1e-12);
            }
        }
    }
}
