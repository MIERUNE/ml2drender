//! Scene light and a ground-space mesh for cast shadows and contact darkening.
use super::{Ctx, Vertex, ex};
use crate::render::light::{SceneLight, SunDirection, wall_gradient};
use ex::style::{Light, RootProperties};

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct ExtrusionLight {
    radius: f64,
    intensity: f32,
    pub(crate) explicit_ambient: bool,
    direction: Vertex,
    ambient: Vertex,
    direct: Vertex,
    /// How much of the sunlight a shadow takes away.
    pub(crate) shadow: f64,
    /// How much of the light of the ground is ambient, and how much is sunlight.
    ground: [f64; 2],
}

impl ExtrusionLight {
    pub(crate) fn new(light: Option<&RootProperties<Light>>, ctx: &Ctx) -> Self {
        let parsed = SceneLight::eval(light, ctx);
        // Normals and shadow offsets share the same north-up coordinates.
        // The executor turns the whole mask with the map.
        let direction = SunDirection::new(parsed.map_azimuth_rad(ctx), parsed.polar_rad()).vector(1.);
        let intensity = f64::from(parsed.intensity);
        let ambient = parsed.ambient();
        let color = parsed.color.map(f64::from);
        let shadow = f64::from(parsed.shadow_intensity);
        // One darkness for all channels. They only differ with an ambient light of another color than the sun.
        let ground = parsed.ground_shares().map(|[r, g, b]| f64::from(0.2126 * r + 0.7152 * g + 0.0722 * b));
        Self {
            ground,
            radius: parsed.radius,
            intensity: parsed.intensity,
            explicit_ambient: ambient.is_some(),
            direction,
            ambient: ambient.map_or_else(|| color.map(|c| c * (1. - intensity)), |a| a.map(f64::from)),
            direct: color,
            shadow: if direction[2] > 1e-5 && intensity * parsed.radius > 0. { shadow } else { 0. },
        }
    }

    /// Rotate the light into the local east, south and up frame, as in GLOBE_BUILDING.
    #[cfg(feature = "cpu")]
    pub(crate) fn on_globe(&self, sun: Vertex, up: Vertex, globeness: f64) -> Vertex {
        let [x, y, z] = up;
        let length = x.hypot(z).max(1e-12);
        let east = [z / length, 0., -x / length];
        let south = [-east[2] * y, -length, east[0] * y];
        let local = [east, south, up].map(|axis| axis.iter().zip(sun).map(|(a, b)| a * b).sum::<f64>());
        std::array::from_fn(|i| self.direction[i] + (local[i] - self.direction[i]) * globeness)
    }

    #[cfg(feature = "cpu")]
    pub(crate) fn with_direction(self, direction: Vertex) -> Self {
        Self { direction, ..self }
    }

    #[cfg(feature = "cpu")]
    pub(super) fn direction(&self) -> Vertex {
        self.direction
    }

    pub(super) fn incidence(&self, normal: Vertex) -> f64 {
        normal.iter().zip(self.direction).map(|(a, b)| a * b).sum::<f64>().max(0.)
    }

    // Tiled meshes store the lit, premultiplied roof color. The fragment
    // shader uses the same default light for perspective meshes.
    pub(super) fn roof(&self, rgb: [f32; 3], cos: f64) -> [f32; 3] {
        self.shade(rgb, cos, 0., 1.)
    }

    pub(crate) fn surface(&self, rgb: [f32; 3], normal: Vertex, ao: f64, gradient: f64) -> [f32; 3] {
        self.shade(rgb, self.incidence(normal), ao as f32, gradient as f32)
    }

    /// What the vertical gradient leaves of the light of a wall, `above` its foot.
    pub(crate) fn gradient(&self, above: f64, foot: f64, height: f64) -> f64 {
        let t = (above / (height - foot).max(1e-9)).clamp(0., 1.);
        f64::from(wall_gradient(t as f32, foot as f32, height as f32, self.intensity))
    }

    /// What multiplies the image of a pattern, which takes the peak for a color of middle brightness.
    #[cfg(feature = "cpu")]
    pub(crate) fn pattern(&self, normal: Vertex, ao: f64, gradient: f64) -> [f32; 3] {
        let ambient = 1. - self.intensity;
        let direct = ((0.5 + self.intensity).max(1.) - ambient) * (self.incidence(normal) * self.radius).min(1.) as f32;
        self.direct.map(|color| {
            let color = color as f32;
            let minimum = if self.explicit_ambient { 0. } else { 0.3 * (1. - color) };
            (color * (ambient * (1. - ao as f32) + direct) * gradient as f32).clamp(minimum, 1.)
        })
    }

    fn shade(&self, rgb: [f32; 3], cos: f64, ao: f32, gradient: f32) -> [f32; 3] {
        let luminance = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
        let peak = (1. - luminance + self.intensity).max(1.);
        let direct = (peak - (1. - self.intensity)) * (cos * self.radius).clamp(0., 1.) as f32;
        std::array::from_fn(|i| {
            let color = self.direct[i] as f32;
            let minimum = if self.explicit_ambient { 0. } else { 0.3 * (1. - color) };
            ((rgb[i] + 0.03) * (self.ambient[i] as f32 * (1. - ao) + color * direct) * gradient).clamp(minimum, 1.)
        })
    }

    /// Direction scaled by radius, intensity, ambient irradiance and sun color.
    pub(crate) fn uniforms(&self) -> ([f32; 4], [f32; 3], [f32; 3]) {
        let [x, y, z] = self.direction.map(|d| (d * self.radius) as f32);
        ([x, y, z, self.intensity], self.ambient.map(|v| v as f32), self.direct.map(|v| v as f32))
    }

    /// How dark a shadow makes the ground.
    pub(crate) fn ground_shadow(&self) -> f64 {
        self.shadow * self.ground[1]
    }

    /// How dark occlusion of this strength makes the ground. It adds to that of a shadow.
    pub(crate) fn ground_occlusion(&self, strength: f64) -> f64 {
        strength * self.ground[0]
    }

    /// Where a point casts its shadow, for each unit of its height.
    pub(crate) fn sun(&self) -> [f64; 2] {
        if self.shadow > 0. {
            let [x, y, z] = self.direction;
            [-x / z, -y / z]
        } else {
            [0.; 2]
        }
    }
}

// Units of a tile on the flat map, before rotation and draping. Shadows and contacts each
// take their maximum darkness, so that overlaps and shared edges never stack.
#[derive(Default)]
pub(crate) struct Effects {
    pub(crate) shadows: Vec<[u32; 4]>,
    pub(crate) contacts: Vec<[u32; 4]>,
}

impl Effects {
    /// Points with their heights in meters. The shader casts them to the ground.
    pub(super) fn cast(&mut self, points: [Vertex; 3], alpha: f64) {
        self.shadows.extend(points.map(|[x, y, h]| [x, y, h.max(0.), alpha].map(|v| (v as f32).to_bits())));
    }

    pub(super) fn contact(&mut self, a: [f64; 2], b: [f64; 2], len: f64, alpha: f64) {
        let (x, y) = (b[0] - a[0], b[1] - a[1]);
        if len < 1e-9 {
            return;
        }
        // Two 16-byte records per wall. The vertex shader expands both strips
        // and the twelve sectors at the first endpoint in the same mask pass.
        let k = 1. / len;
        let pack = |row: [f64; 4]| row.map(|v| (v as f32).to_bits());
        self.contacts.push(pack([a[0], a[1], b[0], b[1]]));
        self.contacts.push(pack([-y * k, x * k, 1., alpha]));
    }
}
