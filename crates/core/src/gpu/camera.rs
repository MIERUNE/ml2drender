//! North-up perspective shared by terrain, roofs, walls and their pick triangles.
use crate::{
    Error,
    tile::{Transform, mercator_x, mercator_y},
};

type Point = [f64; 3];
const CIRCUMFERENCE: f64 = 2. * std::f64::consts::PI * 6_371_008.8;

/// Row-major samples on a regular Mercator grid. Bounds denote the outermost
/// sample centers. The two triangles in each cell share its NW-SE diagonal.
pub(crate) struct HeightField {
    origin: [f64; 2],
    step: [f64; 2],
    size: [usize; 2],
    samples: Vec<f32>,
}

impl HeightField {
    pub(super) fn new([w, s, e, n]: [f64; 4], size: [usize; 2], samples: Vec<f32>) -> Result<Self, Error> {
        if !(-180.0..=180.).contains(&w)
            || !(w..=180.).contains(&e)
            || w == e
            || !(-85.051129..=85.051129).contains(&s)
            || !(s..=85.051129).contains(&n)
            || n == s
            || !size.iter().all(|d| (2..=257).contains(d))
            || samples.len() != size[0] * size[1]
            || samples.iter().any(|z| !z.is_finite())
        {
            return Err(Error::Unsupported("invalid GPU elevation grid".into()));
        }
        let origin = [mercator_x(w), mercator_y(n)];
        let end = [mercator_x(e), mercator_y(s)];
        let step = std::array::from_fn(|i| (end[i] - origin[i]) / (size[i] - 1) as f64);
        if step.iter().any(|&d| d <= 0.) {
            return Err(Error::Unsupported("empty GPU elevation grid".into()));
        }
        Ok(Self { origin, step, size, samples })
    }

    fn z(&self, x: usize, y: usize) -> f64 {
        self.samples[y * self.size[0] + x] as f64
    }

    fn sample(&self, xy: [f64; 2]) -> f64 {
        let cell = |i: usize| {
            let v = ((xy[i] - self.origin[i]) / self.step[i]).clamp(0., (self.size[i] - 1) as f64);
            let k = (v as usize).min(self.size[i] - 2);
            (k, v - k as f64)
        };
        let ((i, u), (j, v)) = (cell(0), cell(1));
        let a = self.z(i, j);
        let d = self.z(i + 1, j + 1);
        if u >= v {
            a * (1. - u) + self.z(i + 1, j) * (u - v) + d * v
        } else {
            a * (1. - v) + self.z(i, j + 1) * (v - u) + d * u
        }
    }
}

/// Inverse of the camera rotation and perspective division. Also sent to
/// the fragment shader so that a point query samples the same map position.
#[derive(Clone, Copy)]
pub(crate) struct Drape(pub(crate) [f64; 4]);

impl Drape {
    pub(crate) fn map_point(self, center: [f64; 2], screen: [f64; 2], depth: f64) -> Option<[f64; 2]> {
        let [sin, cos, focal, near] = self.0;
        let w = near / (1. - depth);
        let u = (screen[0] - center[0]) * (w / focal) + center[0];
        let v = (screen[1] - center[1]) * (w / focal) * cos + (focal - w) * sin + center[1];
        ((0.0..center[0] * 2.).contains(&u) && (0.0..center[1] * 2.).contains(&v)).then_some([u, v])
    }
}

pub(crate) struct Camera<'a> {
    t: &'a Transform,
    grid: Option<&'a HeightField>,
    center: [f64; 2],
    focus_z: f64,
    scale: f64,
    focal: f64,
    sin: f64,
    cos: f64,
    pub(crate) tiled: bool,
}

impl<'a> Camera<'a> {
    pub(super) fn new(t: &'a Transform, pitch: f64, grid: Option<&'a HeightField>, tiled: bool) -> Self {
        let (sin, cos) = pitch.to_radians().sin_cos();
        let scale = t.world_size * t.pixel_ratio * ((0.5 - t.center[1] / t.world_size) * std::f64::consts::TAU).cosh()
            / CIRCUMFERENCE;
        let focus_z = grid.map_or(0., |g| g.sample(t.center.map(|v| v / t.world_size)));
        Self {
            t,
            grid,
            center: t.pixel_size().map(|d| d as f64 * 0.5),
            focus_z,
            scale,
            focal: 1.5 * t.height * t.pixel_ratio,
            sin,
            cos,
            tiled,
        }
    }

    pub(crate) fn foundation(&self, points: &[[f64; 2]], to_world: impl Fn([f64; 2]) -> [f64; 2]) -> (f64, f64) {
        let Some(grid) = self.grid else { return (0., 0.) };
        points
            .iter()
            .map(|&p| grid.sample(to_world(p).map(|v| v / self.t.world_size)))
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), z| (lo.min(z), hi.max(z)))
    }

    // Clip against a positive eye distance before dividing by w. Keep the
    // original elevation alongside the clipped vertex for the wall gradient.
    pub(crate) fn triangle(&self, points: [Point; 3], mut emit: impl FnMut([f32; 3], f64)) {
        let camera = points.map(|[x, y, h]| {
            let [u, v] = self.t.world_to_screen([x, y]);
            let dy = v - self.center[1];
            let z = (h - self.focus_z) * self.scale;
            [u - self.center[0], dy * self.cos - z * self.sin, self.focal - dy * self.sin - z * self.cos, h]
        });
        let near = self.focal * 0.01;
        let mut clipped = [[0.; 4]; 4];
        let mut count = 0;
        let mut last = camera[2];
        for p in camera {
            if !self.tiled && (p[2] >= near) != (last[2] >= near) {
                let t = (near - last[2]) / (p[2] - last[2]);
                clipped[count] = std::array::from_fn(|i| last[i] + t * (p[i] - last[i]));
                count += 1;
            }
            if self.tiled || p[2] >= near {
                clipped[count] = p;
                count += 1;
            }
            last = p;
        }
        for i in 2..count {
            let tri = [clipped[0], clipped[i - 1], clipped[i]];
            let screen = tri.map(|[x, y, w, h]| {
                let (s, depth) = if self.tiled { (1., 1. - h / 100_000.) } else { (self.focal / w, 1. - near / w) };
                [(x * s + self.center[0]) as f32, (y * s + self.center[1]) as f32, depth.clamp(0., 1.) as f32]
            });
            if (0..2)
                .any(|k| screen.iter().all(|v| v[k] < 0.) || screen.iter().all(|v| v[k] > 2. * self.center[k] as f32))
            {
                continue;
            }
            for (vertex, p) in screen.into_iter().zip(tri) {
                emit(vertex, p[3]);
            }
        }
    }

    pub(super) fn drape(&self) -> Drape {
        Drape([self.sin, self.cos, self.focal, self.focal * 0.01])
    }

    pub(super) fn ground_mesh(&self, need_plane: bool) -> Vec<[u32; 4]> {
        let mut rows = Vec::new();
        let Some(g) = self.grid else {
            if need_plane {
                // With pitch alone, put the map on a transparent plane at sea level.
                let corners = [[0., 0.], [2., 0.], [0., 2.], [2., 2.]].map(|[x, y]| {
                    let [u, v] = self.t.screen_to_world([x * self.center[0], y * self.center[1]]);
                    [u, v, 0.]
                });
                for tri in [[0, 1, 3], [0, 3, 2]] {
                    self.triangle(tri.map(|i| corners[i]), |[x, y, z], _| {
                        rows.push([x.to_bits(), y.to_bits(), z.to_bits(), 0])
                    });
                }
            }
            return rows;
        };
        let point = |x, y| {
            [
                (g.origin[0] + g.step[0] * x as f64) * self.t.world_size,
                (g.origin[1] + g.step[1] * y as f64) * self.t.world_size,
                g.z(x, y),
            ]
        };
        let dx = g.step[0] * self.t.world_size * self.t.pixel_ratio / self.scale;
        let dy = g.step[1] * self.t.world_size * self.t.pixel_ratio / self.scale;
        for y in 0..g.size[1] - 1 {
            for x in 0..g.size[0] - 1 {
                let (a, b, c, d) = (point(x, y), point(x + 1, y), point(x, y + 1), point(x + 1, y + 1));
                for (tri, sx, sy) in [([a, b, d], b[2] - a[2], d[2] - b[2]), ([a, d, c], d[2] - c[2], c[2] - a[2])] {
                    let (u, v) = (sx / dx, sy / dy);
                    let light = 0.55 + 0.45 * ((1. + 0.55 * u + 0.45 * v) / (1. + u * u + v * v).sqrt()).clamp(0., 1.2);
                    let rgb = [202., 219., 184.].map(|v| (v * light) as u8);
                    let color = u32::from_le_bytes([rgb[0], rgb[1], rgb[2], 255]);
                    self.triangle(tri, |[x, y, z], _| rows.push([x.to_bits(), y.to_bits(), z.to_bits(), color]));
                }
            }
        }
        rows
    }
}

#[test]
fn sampling_follows_the_rendered_diagonal() {
    let g = HeightField::new([-1., -1., 1., 1.], [2, 2], vec![0., 40., 80., 0.]).unwrap();
    let at = |u: f64, v: f64| g.sample([g.origin[0] + u * g.step[0], g.origin[1] + v * g.step[1]]);
    assert!(at(0.5, 0.5).abs() < 1e-8);
    assert!((at(0.75, 0.25) - 20.).abs() < 1e-8);
    assert!((at(0.25, 0.75) - 40.).abs() < 1e-8);
}
