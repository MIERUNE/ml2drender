//! Style values before choosing a coordinate system or shading a surface.
use super::Value;
#[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
use super::{Ctx, Layer, dummy_tile, num, opaque_rgb};
#[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
use crate::expression::style::{Light, Paint, RootProperties};

/// Radius, clockwise azimuth from north or viewport up, and polar angle from vertical. Both angles are in degrees.
pub(super) const DEFAULT_POSITION: [f64; 3] = [1.15, 210., 30.];

pub(super) fn position(value: Option<&Value>) -> [f64; 3] {
    match value {
        Some(Value::NumberArray(p)) if p.len() == 3 => [p[0], p[1], p[2]],
        Some(Value::Array(p)) if p.len() == 3 => std::array::from_fn(|i| p[i].as_f64().unwrap_or(DEFAULT_POSITION[i])),
        _ => DEFAULT_POSITION,
    }
}

/// Unit horizontal bearing towards the light and the polar angle from vertical.
/// Both screen and map coordinates have positive Y pointing down.
#[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
pub(super) struct SunDirection {
    pub(super) towards: [f64; 2],
    polar: f64,
}

#[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
impl SunDirection {
    pub(super) fn new(azimuth: f64, polar: f64) -> Self {
        let (sin, cos) = azimuth.sin_cos();
        Self { towards: [sin, -cos], polar }
    }

    pub(super) fn vector(&self, radius: f64) -> [f64; 3] {
        let (sin, cos) = self.polar.sin_cos();
        let [x, y] = self.towards;
        [radius * x * sin, radius * y * sin, radius * cos]
    }
}

/// The light of a wall with `fill-extrusion-vertical-gradient`, at `t` of its way from the base (0) to the top (1)
/// of a building. Heights are in meters. As in GL JS, tall buildings are dark only near the ground.
#[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
pub(crate) fn wall_gradient(t: f32, base: f32, height: f32, intensity: f32) -> f32 {
    ((t + base.max(0.)) * (height.max(0.) / 150.).sqrt()).clamp(0.98 - 0.28 * intensity, 1.)
}

/// Layer-wide occlusion settings. Keep the radius in metres until projection.
#[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
pub(super) struct Occlusion {
    pub(super) intensity: f64,
    pub(super) radius: f64,
}

#[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
impl Occlusion {
    fn eval(layer: &Layer, ctx: &Ctx, intensity: Paint, radius: Paint) -> Self {
        let value = |key| num(&ctx.paint(layer, key, None, &dummy_tile()));
        Self { intensity: value(intensity).clamp(0., 1.), radius: value(radius).max(0.) }
    }

    pub(super) fn ground(layer: &Layer, ctx: &Ctx) -> Self {
        Self::eval(
            layer,
            ctx,
            Paint::FillExtrusionAmbientOcclusionGroundIntensity,
            Paint::FillExtrusionAmbientOcclusionGroundRadius,
        )
    }

    pub(super) fn walls(layer: &Layer, ctx: &Ctx) -> Self {
        Self::eval(
            layer,
            ctx,
            Paint::FillExtrusionAmbientOcclusionWallIntensity,
            Paint::FillExtrusionAmbientOcclusionWallRadius,
        )
    }
}

#[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
/// Parsed `light` root properties shared by CPU orthographic and WebGPU extrusion shading.
#[derive(Clone, Copy, Debug)]
pub(super) struct SceneLight {
    pub(super) anchor_map: bool,
    pub(super) radius: f64,
    pub(super) azimuth_deg: f64,
    pub(super) polar_deg: f64,
    pub(super) color: [f32; 3],
    pub(super) intensity: f32,
    pub(super) shadow_intensity: f32,
    pub(super) explicit_ambient_color: Option<[f32; 3]>,
    pub(super) explicit_ambient_intensity: Option<f32>,
}

#[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
impl SceneLight {
    pub(super) fn eval(light: Option<&RootProperties<Light>>, ctx: &Ctx) -> Self {
        let env = ctx.eval_environment(ctx.transform.zoom);
        let eval_prop = |k: Light| light.and_then(|l| l.evaluate(k, &env));
        let anchor_map = eval_prop(Light::Anchor).as_ref().and_then(Value::as_str) == Some("map");
        let [radius, azimuth_deg, polar_deg] = position(eval_prop(Light::Position).as_ref());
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

    /// Either ambient property switches on independent sky lighting.
    pub(super) fn ambient(&self) -> Option<[f32; 3]> {
        (self.explicit_ambient_color.is_some() || self.explicit_ambient_intensity.is_some()).then(|| {
            let intensity = self.explicit_ambient_intensity.unwrap_or(1. - self.intensity);
            self.explicit_ambient_color.unwrap_or([1.; 3]).map(|c| c * intensity)
        })
    }

    /// The height of the sun in degrees from vertical, which bounds the length of shadows.
    pub(super) fn polar_rad(&self) -> f64 {
        self.polar_deg.clamp(0., 88.).to_radians()
    }

    /// How much of the light of level ground is ambient, which occlusion takes away, and how much comes straight from
    /// the sun, which a shadow takes away. They add up to 1.
    pub(super) fn ground_shares(&self) -> [[f32; 3]; 2] {
        let direct = self.intensity * (self.radius * self.polar_rad().cos()).clamp(0., 1.) as f32;
        let ambient = self.ambient().unwrap_or(self.color.map(|c| c * (1. - self.intensity)));
        let mut shares = [ambient, self.color.map(|c| c * direct)];
        for c in 0..3 {
            let total = (shares[0][c] + shares[1][c]).max(1e-5);
            shares.iter_mut().for_each(|share| share[c] /= total);
        }
        shares
    }

    /// Light azimuth in screen space (radians clockwise from top of viewport).
    #[cfg(feature = "cpu-extrusion")]
    #[inline]
    pub(super) fn screen_azimuth_rad(&self, ctx: &Ctx) -> f64 {
        // The light of the viewport turns with the bearing, but not with the roll.
        let t = ctx.transform;
        let deg = self.azimuth_deg - if self.anchor_map { t.bearing_deg } else { t.roll_deg };
        deg.to_radians()
    }

    /// Light azimuth in north-up map space (radians clockwise from north).
    #[cfg(feature = "gpu-prototype")]
    #[inline]
    pub(super) fn map_azimuth_rad(&self, ctx: &Ctx) -> f64 {
        let az = self.azimuth_deg.to_radians();
        if self.anchor_map { az } else { az - ctx.transform.heading_rad() }
    }
}

#[cfg(all(test, feature = "cpu-extrusion"))]
mod tests {
    use super::*;
    use crate::style::Style;
    use crate::tile::Transform;
    use serde_json::json;

    #[test]
    fn light_bearing_is_clockwise_and_radius_scales_all_components() {
        let vertical = SunDirection::new(0., 0.);
        assert_eq!(vertical.towards, [0., -1.]);
        assert_eq!(vertical.vector(2.), [0., 0., 2.]);
        let east = SunDirection::new(90_f64.to_radians(), 30_f64.to_radians());
        let [x, y, z] = east.vector(2.);
        assert!((x - 1.).abs() < 1e-12 && y.abs() < 1e-12 && (z - 3_f64.sqrt()).abs() < 1e-12);
    }

    #[test]
    fn walls_and_ground_keep_separate_occlusion_settings() {
        let style = Style::parse(json!({
            "version": 8, "sources": {"s":{"type":"vector","tiles":["tiles/{z}/{x}/{y}"]}},
            "layers": [{"id":"homes","type":"fill-extrusion","source":"s","source-layer":"homes",
                "paint":{
                    "fill-extrusion-ambient-occlusion-wall-intensity":0.75,
                    "fill-extrusion-ambient-occlusion-wall-radius":24,
                    "fill-extrusion-ambient-occlusion-ground-intensity":0.25,
                    "fill-extrusion-ambient-occlusion-ground-radius":6
                }}]
        }));
        let images = crate::sprite::ImageMap::default();
        let tr = Transform::new([0., 0.], 14., 0., 256., 256., 2.);
        let ctx = Ctx::new(&tr, &images);
        let wall = Occlusion::walls(&style.layers[0], &ctx);
        let ground = Occlusion::ground(&style.layers[0], &ctx);
        assert_eq!([wall.intensity, wall.radius], [0.75, 24.]);
        assert_eq!([ground.intensity, ground.radius], [0.25, 6.]);
    }

    #[test]
    fn explicit_zero_ambient_is_distinct_from_an_unset_property() {
        let images = crate::sprite::ImageMap::default();
        let tr = Transform::new([0., 0.], 0., 0., 256., 256., 1.);
        let ctx = Ctx::new(&tr, &images);
        for (light, expected) in [(json!({}), None), (json!({"ambient-intensity": 0}), Some(0.))] {
            let style = Style::parse(json!({"version": 8, "light": light, "sources": {}, "layers": []}));
            let parsed = SceneLight::eval(style.light.as_deref(), &ctx);
            assert_eq!(parsed.explicit_ambient_intensity, expected);
            assert_eq!(parsed.explicit_ambient_color, None);
            assert_eq!([parsed.radius, parsed.azimuth_deg, parsed.polar_deg], DEFAULT_POSITION);
        }
    }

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
            let vp = SceneLight::eval(style_vp.light.as_deref(), &ctx);
            assert!(!vp.anchor_map);
            cfg_select! {
                feature = "gpu-prototype" => {
                    // Rotating the north-up map azimuth by `bearing_rad` gives screen azimuth.
                    for light in [map, vp] {
                        let rotated = light.map_azimuth_rad(&ctx) + tr.bearing_rad;
                        assert!((rotated - light.screen_azimuth_rad(&ctx)).abs() < 1e-12);
                    }
                }
                _ => assert!((vp.screen_azimuth_rad(&ctx) - 135.0_f64.to_radians()).abs() < 1e-12),
            }
        }
    }
}
