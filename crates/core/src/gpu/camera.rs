//! Perspective in the rotated map plane shared by terrain, roofs, walls and their pick triangles.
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

    // One normal per sample, shared across cell diagonals and grid edges.
    // Use one-sided differences on the perimeter and meters on both axes.
    fn light(&self, x: usize, y: usize, dx: f64, dy: f64) -> f64 {
        let (l, r) = (x.saturating_sub(1), (x + 1).min(self.size[0] - 1));
        let (t, b) = (y.saturating_sub(1), (y + 1).min(self.size[1] - 1));
        let u = (self.z(r, y) - self.z(l, y)) / ((r - l) as f64 * dx);
        let v = (self.z(x, b) - self.z(x, t)) / ((b - t) as f64 * dy);
        // Fixed north-west light, scaled so level ground keeps its original color.
        0.55 + 0.45 * ((1. + 0.55 * u + 0.45 * v) / (1. + u * u + v * v).sqrt()).clamp(0., 1.2)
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

    pub(crate) fn meter(&self) -> f64 {
        self.scale
    }

    pub(crate) fn foundation(&self, points: &[[f64; 2]], to_world: impl Fn([f64; 2]) -> [f64; 2]) -> (f64, f64) {
        let Some(grid) = self.grid else { return (0., 0.) };
        points
            .iter()
            .map(|&p| grid.sample(to_world(p).map(|v| v / self.t.world_size)))
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), z| (lo.min(z), hi.max(z)))
    }

    pub(crate) fn triangle(&self, points: [Point; 3], emit: impl FnMut([f32; 3], f64)) {
        self.clip_triangle(points.map(|p| (p, p[2])), emit);
    }

    // Clip before dividing by w. Interpolate the wall elevation or ground
    // lighting at every new vertex on the near plane.
    pub(crate) fn clip_triangle(&self, points: [(Point, f64); 3], mut emit: impl FnMut([f32; 3], f64)) {
        let camera = points.map(|([x, y, h], value)| {
            let [u, v] = self.t.world_to_screen([x, y]);
            let dy = v - self.center[1];
            let z = (h - self.focus_z) * self.scale;
            // Orthographic tiles use elevation for depth. Keep the
            // interpolated attribute independent of the depth in both views.
            let depth = if self.tiled { h } else { self.focal - dy * self.sin - z * self.cos };
            [u - self.center[0], dy * self.cos - z * self.sin, depth, value]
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
            let screen = tri.map(|[x, y, w, _]| {
                let (s, depth) = if self.tiled { (1., 1. - w / 100_000.) } else { (self.focal / w, 1. - near / w) };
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
        let dx = g.step[0] * self.t.world_size * self.t.pixel_ratio / self.scale;
        let dy = g.step[1] * self.t.world_size * self.t.pixel_ratio / self.scale;
        let point = |x, y| {
            let pos = [
                (g.origin[0] + g.step[0] * x as f64) * self.t.world_size,
                (g.origin[1] + g.step[1] * y as f64) * self.t.world_size,
                g.z(x, y),
            ];
            (pos, g.light(x, y, dx, dy))
        };
        // Keep just the previous row. The fourth word carries the light
        // factor instead of building RGBA. Zero denotes the transparent plane.
        let mut previous: Vec<_> = (0..g.size[0]).map(|x| point(x, 0)).collect();
        for y in 1..g.size[1] {
            let mut c = point(0, y);
            let mut a = std::mem::replace(&mut previous[0], c);
            for (x, above) in previous.iter_mut().enumerate().skip(1) {
                let d = point(x, y);
                let b = std::mem::replace(above, d);
                for tri in [[a, b, d], [a, d, c]] {
                    self.clip_triangle(tri, |[x, y, z], light| {
                        rows.push([x.to_bits(), y.to_bits(), z.to_bits(), (light as f32).to_bits()]);
                    });
                }
                (a, c) = (b, d);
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

#[test]
fn ground_lighting_uses_metric_slopes_even_at_grid_edges() {
    let mut g = HeightField::new([-1., -1., 1., 1.], [3, 3], vec![0.; 9]).unwrap();
    assert_eq!(g.light(1, 1, 2., 4.), 1.);
    // Both slopes are one even though the grid spacing differs by axis.
    g.samples = vec![0., 2., 4., 4., 6., 8., 8., 10., 12.];
    for y in 0..3 {
        for x in 0..3 {
            let expected = 0.55 + 0.45 * 2. / 3_f64.sqrt();
            assert!((g.light(x, y, 2., 4.) - expected).abs() < 1e-12);
        }
    }
    g.samples = vec![0., 2., 0., 0., 2., 0., 0., 2., 0.];
    assert_eq!(g.light(1, 1, 2., 4.), 1.);
    assert!(g.light(2, 1, 2., 4.) < 1.);
}
