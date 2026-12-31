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

    pub(super) fn geometry_light(&self) -> Self {
        Self { shadow: if self.shadow > 0. { 1. } else { 0. }, ..*self }
    }

    /// Whether the light on every wall is linear in its occlusion, so that the two ends can be mixed.
    /// It is until `diffuse` clips a channel. The normal of a wall is horizontal.
    pub(super) fn mixes_wall_ao(&self) -> bool {
        let horizontal = self.direction[0].hypot(self.direction[1]);
        self.default_light || (0..3).all(|i| self.ambient[i] + horizontal * self.direct[i] <= 1.)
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

    pub(super) fn contact(&mut self, a: [f64; 2], b: [f64; 2], alpha: f64) {
        let (x, y) = (b[0] - a[0], b[1] - a[1]);
        let len = x.hypot(y);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixing_the_ends_gives_the_occlusion_of_any_wall() {
        let (sp, cp) = 60f64.to_radians().sin_cos();
        let light = |default_light, direct| ExtrusionLight {
            default_light,
            direction: [0.6 * sp, -0.8 * sp, cp],
            shadow_xy: [0.; 2],
            ambient: [0.5, 0.4, 0.3],
            direct: [direct; 3],
            shadow: 0.,
        };
        let error = |light: &ExtrusionLight| {
            let mut most = 0f32;
            for i in 0..32 {
                let (s, c) = (f64::from(i) * std::f64::consts::TAU / 32.).sin_cos();
                for (ao, strength) in [(1., 0.25), (0.6, 0.5), (0.3, 0.9)] {
                    let [bare, full, baked] = [0., ao, ao * strength].map(|ao| light.factor([s, c, 0.], ao));
                    for k in 0..3 {
                        let mixed = bare[k] + (full[k] - bare[k]) * strength as f32;
                        most = most.max((mixed - baked[k]).abs());
                    }
                }
            }
            most
        };
        for light in [light(true, 0.), light(false, 0.5)] {
            assert!(light.mixes_wall_ao());
            assert!(error(&light) < 1e-6);
        }
        assert!(!light(false, 1.).mixes_wall_ao());
        assert!(error(&light(false, 1.)) > 0.01);
    }
}
