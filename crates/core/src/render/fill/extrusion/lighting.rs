//! Scene light and a ground-space mesh for cast shadows and contact darkening.
use super::{Ctx, Vertex, ex, num};
use ex::style::{Light, RootProperties};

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
        let env = ctx.eval_environment(ctx.transform.zoom);
        let get = |key: Light| light.and_then(|l| l.evaluate(key, &env));
        let [r, azimuth, polar] = match get(Light::Position) {
            Some(ex::Value::NumberArray(p)) if p.len() == 3 => [p[0], p[1], p[2]],
            Some(ex::Value::Array(p)) if p.len() == 3 => [num(&p[0]), num(&p[1]), num(&p[2])],
            _ => [1.15, 210., 30.],
        };
        // Normals are in tile coordinates. Cast shadows in the rotated
        // ground texture, before the camera applies perspective.
        let rotation = ctx.transform.bearing_rad;
        let map_fixed = get(Light::Anchor).is_some_and(|v| v.as_str() == Some("map"));
        let azimuth = azimuth.to_radians();
        let map_angle = if map_fixed { azimuth } else { azimuth - rotation };
        let (sa, ca) = map_angle.sin_cos();
        let (sx, cx) = (map_angle + rotation).sin_cos();
        let (sp, cp) = polar.to_radians().sin_cos();
        let direction = [sa * sp, -ca * sp, cp];
        let intensity = get(Light::Intensity).as_ref().map_or(0.5, num).clamp(0., 1.);
        let ambient = get(Light::AmbientIntensity).as_ref().map_or(1. - intensity, num).clamp(0., 1.);
        let rgb = |k| {
            get(k).and_then(|v| {
                v.as_color().map(|_| {
                    let [r, g, b, a] = crate::render::color(&v, 1.);
                    [r, g, b].map(|c| f64::from(c / a.max(1e-8)))
                })
            })
        };
        let color = rgb(Light::Color).unwrap_or([1.; 3]);
        let shadow = get(Light::ShadowIntensity).as_ref().map_or(0., num).clamp(0., 1.);
        Self {
            default_light: light.is_none(),
            direction,
            shadow_xy: [sx * sp, -cx * sp],
            ambient: rgb(Light::AmbientColor).unwrap_or(color).map(|c| c * ambient),
            direct: color.map(|c| c * intensity * r.max(0.)),
            shadow: if cp > 1e-5 && intensity * r > 0. { shadow } else { 0. },
        }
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

    pub(super) fn cast(&self, triangle: [Vertex; 3], meter: f64, alpha: f64, effects: &mut Effects) {
        let [x, y] = self.shadow_xy;
        let z = self.direction[2];
        let points = triangle.map(|[u, v, h]| {
            let d = h.max(0.) * meter / z;
            [u - x * d, v - y * d, alpha * self.shadow]
        });
        effects.triangle(points);
    }
}

// Device-space coordinates on the flat map, before draping. The GPU takes
// the maximum darkness so overlaps and shared edges never stack.
#[derive(Default)]
pub(crate) struct Effects(pub(crate) Vec<[u32; 4]>);

impl Effects {
    fn triangle(&mut self, points: [Vertex; 3]) {
        self.0.extend(points.map(|[x, y, a]| [(x as f32).to_bits(), (y as f32).to_bits(), (a as f32).to_bits(), 0]));
    }

    pub(super) fn contact(&mut self, a: [f64; 2], b: [f64; 2], radius: f64, alpha: f64) {
        let (x, y) = (b[0] - a[0], b[1] - a[1]);
        let len = x.hypot(y);
        if len < 1e-9 {
            return;
        }
        let p = [a[0], a[1], alpha];
        let q = [b[0], b[1], alpha];
        for side in [-1., 1.] {
            let k = side * radius / len;
            let r = [a[0] - y * k, a[1] + x * k, 0.];
            let s = [b[0] - y * k, b[1] + x * k, 0.];
            self.triangle([p, q, r]);
            self.triangle([r, s, q]);
        }
        // Close the gap between strips at a corner.
        let mut last = [a[0] + radius, a[1], 0.];
        for i in 1..=12 {
            let (s, c) = (std::f64::consts::TAU * i as f64 / 12.).sin_cos();
            let next = [a[0] + radius * c, a[1] + radius * s, 0.];
            self.triangle([p, last, next]);
            last = next;
        }
    }
}
