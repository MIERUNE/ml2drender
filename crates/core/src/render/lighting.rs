//! Building lighting in screen coordinates (CPU) or north-up tile coordinates (WebGPU).
use super::Ctx;
use super::fill::SceneLight;
use crate::expression::style::{Light, RootProperties};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LightParams {
    /// Position of the light in the frame of the surface normals (`x` right, `y` down, `z` up). Its length is the
    /// radial coordinate of `light.position`, which scales direct light as in GL JS.
    pub(super) dir: [f32; 3],
    /// Unit shadow travel direction in screen XY (away from light).
    pub(super) shadow_xy: [f64; 2],
    /// Clockwise from north to the light.
    pub(super) azimuth_deg: f64,
    /// `tan(polar)`: shadow length in pixels per pixel of vertical height.
    pub(super) tan_polar: f64,
    /// Directional sunlight RGB in `[0, 1]`.
    pub(super) color: [f32; 3],
    /// Directional sunlight intensity in `[0, 1]`.
    pub(super) intensity: f32,
    /// Shadow intensity in `[0, 1]`.
    pub(crate) shadow_intensity: f32,
    /// Ambient light RGB (`ambient_color * ambient_intensity`) when explicitly specified.
    pub(super) explicit_ambient: Option<[f32; 3]>,
    /// Ambient share of total horizontal ground illumination (`amb / (amb + dir)`), attenuated by Ground AO.
    pub(super) ground_amb_share: [f32; 3],
    /// Direct share of total horizontal ground illumination (`dir / (amb + dir)`), attenuated by shadow.
    pub(super) ground_dir_share: [f32; 3],
}

impl LightParams {
    pub(super) fn eval(light: Option<&RootProperties<Light>>, ctx: &Ctx) -> Self {
        let parsed = SceneLight::eval(light, ctx);
        let map_deg = parsed.azimuth_deg + if parsed.anchor_map { 0. } else { ctx.transform.bearing_deg };
        Self::from_scene(parsed, parsed.screen_azimuth_rad(ctx), map_deg)
    }

    /// WebGPU retains normals and shadows in north-up tile space.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn new(light: Option<&RootProperties<Light>>, ctx: &Ctx) -> Self {
        let parsed = SceneLight::eval(light, ctx);
        let azimuth = parsed.map_azimuth_rad(ctx);
        let mut params = Self::from_scene(parsed, azimuth, azimuth.to_degrees());
        if parsed.intensity == 0. || parsed.radius <= 0. || params.tan_polar == 0. {
            params.shadow_intensity = 0.;
        }
        params
    }

    fn from_scene(parsed: SceneLight, alpha: f64, azimuth_deg: f64) -> Self {
        let radius = parsed.radius;
        let color = parsed.color;
        let intensity = parsed.intensity;
        let shadow_intensity = parsed.shadow_intensity;
        let polar = parsed.polar_deg.clamp(0.0, 88.0).to_radians();
        let (sa, ca) = alpha.sin_cos();
        let (sp, cp) = polar.sin_cos();

        // Either ambient property enables separate ambient and direct lighting.
        let explicit_ambient = if parsed.explicit_ambient_color.is_some() || parsed.explicit_ambient_intensity.is_some()
        {
            let ac = parsed.explicit_ambient_color.unwrap_or([1.0, 1.0, 1.0]);
            let ai = parsed.explicit_ambient_intensity.unwrap_or(1.0 - intensity);
            Some([ac[0] * ai, ac[1] * ai, ac[2] * ai])
        } else {
            None
        };

        // Separate horizontal ground irradiance into ambient (occluded by Ground AO) and direct
        // sunlight (occluded by directional shadow):
        //   factor[c] = (amb[c] * ao + dir[c] * (1 - shadow * shadow_intensity)) / (amb[c] + dir[c])
        // Avoids darkening sunlit direct light with AO or double-multiplying AO over shadows.
        let direct_scalar = intensity * (radius * cp).clamp(0.0, 1.0) as f32;
        let implicit_amb_i = 1.0 - intensity;
        let mut ground_amb_share = [0.0f32; 3];
        let mut ground_dir_share = [0.0f32; 3];
        for c in 0..3 {
            let amb = explicit_ambient.map_or(color[c] * implicit_amb_i, |a| a[c]);
            let dir = color[c] * direct_scalar;
            let total = (amb + dir).max(1e-5);
            ground_amb_share[c] = amb / total;
            ground_dir_share[c] = dir / total;
        }

        Self {
            dir: [(radius * sa * sp) as f32, (-radius * ca * sp) as f32, (radius * cp) as f32],
            shadow_xy: [-sa, ca],
            azimuth_deg,
            tan_polar: polar.tan(),
            color,
            intensity,
            shadow_intensity,
            explicit_ambient,
            ground_amb_share,
            ground_dir_share,
        }
    }

    /// Near-vertical light casts no measurable horizontal shadow.
    pub(super) fn casts_shadows(&self) -> bool {
        self.shadow_intensity > 0. && self.tan_polar > 1e-4
    }

    /// Shade a surface with unit normal `n` and shadow occlusion `shadow` in `[0, 1]`.
    #[inline]
    pub(super) fn shade_roof(&self, base_rgb: [u8; 3], n: [f32; 3], shadow: f32) -> [u8; 3] {
        let base = base_rgb.map(|v| f32::from(v) / 255.0);
        let luminance = 0.2126 * base[0] + 0.7152 * base[1] + 0.0722 * base[2];
        let peak = (1.0 - luminance + self.intensity).max(1.0);
        let low = 1.0 - self.intensity;
        let facing = self.facing(n) * (1.0 - shadow * self.shadow_intensity);
        let direct = (peak - low) * facing;
        let mut out = [0u8; 3];
        if let Some(amb) = self.explicit_ambient {
            for c in 0..3 {
                let lighting = amb[c] + direct * self.color[c];
                let v = ((base[c] + 0.03) * lighting).clamp(0.0, 1.0);
                out[c] = (v * 255.0).round() as u8;
            }
        } else {
            let implicit_light = low + direct;
            for c in 0..3 {
                let minimum = 0.3 * (1.0 - self.color[c]);
                let v = ((base[c] + 0.03) * implicit_light * self.color[c]).clamp(minimum, 1.0);
                out[c] = (v * 255.0).round() as u8;
            }
        }
        out
    }

    /// How much a surface with unit normal `n` faces the sun, as GL JS counts it.
    pub(super) fn facing(&self, n: [f32; 3]) -> f32 {
        (n[0] * self.dir[0] + n[1] * self.dir[1] + n[2] * self.dir[2]).clamp(0.0, 1.0)
    }

    pub(super) fn up(&self) -> f32 {
        self.facing([0.0, 0.0, 1.0])
    }

    /// The color of a surface as in the vertex shader of GL JS. `shade` darkens a wall towards the ground.
    pub(super) fn surface(&self, base: [u8; 3], facing: f32, shade: f32, shadow: f32) -> [f32; 3] {
        let base = base.map(|v| f32::from(v) / 255.0);
        let [ambient, direct] = self.shares(base, facing);
        let sun = 1.0 - shadow * self.shadow_intensity;
        std::array::from_fn(|c| ((base[c] + 0.03) * (ambient[c] + direct[c] * sun) * shade).clamp(self.darkest(c), 1.0))
    }

    /// Ambient light and sunlight on a surface with a color in `[0, 1]`.
    pub(super) fn shares(&self, base: [f32; 3], facing: f32) -> [[f32; 3]; 2] {
        let luminance = 0.2126 * base[0] + 0.7152 * base[1] + 0.0722 * base[2];
        let low = 1.0 - self.intensity;
        let direct = ((1.0 - luminance + self.intensity).max(1.0) - low) * facing;
        [self.explicit_ambient.unwrap_or(self.color.map(|c| c * low)), self.color.map(|c| c * direct)]
    }

    pub(super) fn darkest(&self, c: usize) -> f32 {
        if self.explicit_ambient.is_some() { 0.0 } else { 0.3 * (1.0 - self.color[c]) }
    }

    /// GL JS encodes vertical gradient endpoints as 0 and 1. North-south
    /// edges have no gradient because the encoded x difference is zero.
    pub(super) fn wall_gradient(&self, height: f64, base: f64) -> [f32; 2] {
        let steep = (height / 150.).sqrt() as f32;
        let least = 0.98 - 0.28 * self.intensity;
        [0., 1.].map(|v| ((v + base as f32) * steep).clamp(least, 1.))
    }

    /// Apply ambient occlusion and direct shadows to the respective parts
    /// of the already shaded wall, including the vertical gradient.
    #[inline]
    pub(super) fn dim_wall(&self, rgb: [f32; 3], [ambient, direct]: [[f32; 3]; 2], ao: f32, shadow: f32) -> [f32; 3] {
        if shadow == 0. && ao == 0. {
            return rgb;
        }
        std::array::from_fn(|c| {
            let left = ambient[c] * (1. - ao) + direct[c] * (1. - shadow);
            (rgb[c] * left / (ambient[c] + direct[c]).max(1e-6)).max(self.darkest(c))
        })
    }

    /// Light multiplier for ground pixels: Ground AO attenuates only ambient light while
    /// directional shadow attenuates only direct sunlight.
    #[inline]
    pub(super) fn ground_factor(&self, shadow: f32, ao: f32) -> [f32; 3] {
        let sun_vis = 1.0 - shadow.clamp(0.0, 1.0) * self.shadow_intensity;
        [
            (self.ground_amb_share[0] * ao + self.ground_dir_share[0] * sun_vis).clamp(0.0, 1.0),
            (self.ground_amb_share[1] * ao + self.ground_dir_share[1] * sun_vis).clamp(0.0, 1.0),
            (self.ground_amb_share[2] * ao + self.ground_dir_share[2] * sun_vis).clamp(0.0, 1.0),
        ]
    }
}
