//! Style values before choosing a coordinate system or shading a surface.
use super::Value;
#[cfg(feature = "cpu-extrusion")]
use super::{Ctx, num, opaque_rgb};
#[cfg(feature = "cpu-extrusion")]
use crate::expression::style::{Light, RootProperties};

/// Radius, clockwise azimuth from north or viewport up, and polar angle from vertical. Both angles are in degrees.
pub(super) const DEFAULT_POSITION: [f64; 3] = [1.15, 210., 30.];

pub(super) fn position(value: Option<&Value>) -> [f64; 3] {
    match value {
        Some(Value::NumberArray(p)) if p.len() == 3 => [p[0], p[1], p[2]],
        Some(Value::Array(p)) if p.len() == 3 => std::array::from_fn(|i| p[i].as_f64().unwrap_or(DEFAULT_POSITION[i])),
        _ => DEFAULT_POSITION,
    }
}

#[cfg(feature = "cpu-extrusion")]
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

#[cfg(feature = "cpu-extrusion")]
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

    /// Light azimuth in screen space (radians clockwise from top of viewport).
    #[inline]
    pub(super) fn screen_azimuth_rad(&self, ctx: &Ctx) -> f64 {
        let deg = if self.anchor_map { self.azimuth_deg - ctx.transform.bearing_deg } else { self.azimuth_deg };
        deg.to_radians()
    }

    /// Light azimuth in north-up map space (radians clockwise from north).
    #[cfg(feature = "gpu-prototype")]
    #[inline]
    pub(super) fn map_azimuth_rad(&self, ctx: &Ctx) -> f64 {
        let az = self.azimuth_deg.to_radians();
        if self.anchor_map { az } else { az - ctx.transform.bearing_rad }
    }
}

#[cfg(all(test, feature = "cpu-extrusion"))]
mod tests {
    use super::*;
    use crate::style::Style;
    use crate::tile::Transform;
    use serde_json::json;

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
