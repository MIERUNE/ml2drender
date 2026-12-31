//! Scene light and a ground-space mesh for cast shadows and contact darkening.
use super::{Ctx, Vertex, ex};
use crate::render::light::SceneLight;
use ex::style::{Light, RootProperties};

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct ExtrusionLight {
    default_light: bool,
    direction: Vertex,
    shadow_xy: [f64; 2],
    ambient: Vertex,
    direct: Vertex,
    pub(crate) shadow: f64,
}

impl ExtrusionLight {
    pub(crate) fn new(light: Option<&RootProperties<Light>>, ctx: &Ctx) -> Self {
        let parsed = SceneLight::eval(light, ctx);
        // Normals and shadow offsets share the same north-up coordinates.
        // The executor turns the whole mask with the map.
        let (sa, ca) = parsed.map_azimuth_rad(ctx).sin_cos();
        let (sp, cp) = parsed.polar_deg.to_radians().sin_cos();
        let direction = [sa * sp, -ca * sp, cp];
        let intensity = f64::from(parsed.intensity);
        let ambient = parsed.explicit_ambient_intensity.map_or(1. - intensity, f64::from);
        let color = parsed.color.map(f64::from);
        let ambient_color = parsed.explicit_ambient_color.map_or(color, |c| c.map(f64::from));
        let shadow = f64::from(parsed.shadow_intensity);
        Self {
            default_light: parsed.is_default,
            direction,
            shadow_xy: [sa * sp, -ca * sp],
            ambient: ambient_color.map(|c| c * ambient),
            direct: color.map(|c| c * intensity * parsed.radius.max(0.)),
            shadow: if cp > 1e-5 && intensity * parsed.radius > 0. { shadow } else { 0. },
        }
    }

    /// What the shaders need: the direction as [east, south, up], the ambient and the direct light, and whether
    /// this is the light of a style without any.
    pub(crate) fn numbers(&self) -> ([Vertex; 3], bool) {
        ([self.direction, self.ambient, self.direct], self.default_light)
    }

    pub(super) fn factor(&self, normal: Vertex, ao: f64) -> [f32; 3] {
        // Preserve the prototype's unmodified top color and wall contrast
        // when the style has no explicit light.
        if self.default_light {
            if normal[2] == 1. {
                return [1.; 3];
            }
            if normal[2] == 0. {
                return [((0.75 + 0.2 * (0.5 * normal[0] - normal[1])) * (1. - 0.5 * ao)) as f32; 3];
            }
        }
        self.diffuse(self.incidence(normal), ao)
    }

    pub(super) fn incidence(&self, normal: Vertex) -> f64 {
        normal.iter().zip(self.direction).map(|(a, b)| a * b).sum::<f64>().max(0.)
    }

    pub(super) fn diffuse(&self, cos: f64, ao: f64) -> [f32; 3] {
        std::array::from_fn(|i| ((1. - ao) * self.ambient[i] + self.direct[i] * cos).clamp(0., 1.) as f32)
    }

    /// Shader uniforms for GPU-side lighting: `(direction_and_default, ambient, direct)`.
    pub(crate) fn uniforms(&self) -> ([f32; 4], [f32; 3], [f32; 3]) {
        let dir = [
            self.direction[0] as f32,
            self.direction[1] as f32,
            self.direction[2] as f32,
            if self.default_light { 1. } else { 0. },
        ];
        (dir, self.ambient.map(|v| v as f32), self.direct.map(|v| v as f32))
    }

    /// Where a point casts its shadow, for each unit of its height.
    pub(crate) fn sun(&self) -> [f64; 2] {
        if self.shadow > 0. { self.shadow_xy.map(|v| -v / self.direction[2]) } else { [0.; 2] }
    }
}

// Units of a tile on the flat map, before rotation and draping. The GPU takes
// the maximum darkness so overlaps and shared edges never stack.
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
