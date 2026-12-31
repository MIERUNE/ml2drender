//! Split footprint triangles along ridges and changes of pitch. Starting from
//! the triangulated footprint preserves cutouts and concave boundaries.
use super::{RoofShape, Vertex};
use crate::render::roof::{Profile as Planar, edge_cuts, mix, side as dot, split};

type Point = [f64; 2];

#[derive(Clone, Copy)]
enum Profile {
    Flat,
    Planar(Planar),
    Round,
    Dome { rectangular: bool },
}

pub(super) struct Roof {
    profile: Profile,
    top: f64,
    rise: f64,
    axes: [Vertex; 2],
    cuts: Vec<Vertex>,
}

impl Roof {
    pub(super) fn new(
        shape: RoofShape,
        ring: &[Point],
        direction: Option<f64>,
        height: Option<f64>,
        top: f64,
        base: f64,
        meters: f64,
    ) -> Self {
        let flat = || Self { profile: Profile::Flat, top, rise: 0., axes: [[0.; 3]; 2], cuts: vec![] };
        if shape == RoofShape::Flat || height == Some(0.) || base >= top || ring.len() < 3 {
            return flat();
        }
        // u points downhill (clockwise from north), v runs along the ridge.
        let [x, y] = if let Some(angle) = direction {
            let (s, c) = angle.to_radians().sin_cos();
            [s, -c]
        } else {
            let mut best = 0.;
            let mut normal = [1., 0.];
            for (a, b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
                let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
                let len = dx.hypot(dy);
                if len > best {
                    normal = [dy / len, -dx / len];
                    best = len;
                }
            }
            normal
        };
        let mut axes = [[x, y, 0.], [-y, x, 0.]];
        let mut half = [0.; 2];
        for (axis, width) in axes.iter_mut().zip(&mut half) {
            let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
            for &p in ring {
                let d = dot(*axis, p);
                lo = lo.min(d);
                hi = hi.max(d);
            }
            *width = (hi - lo) * 0.5;
            if *width < 1e-8 {
                return flat();
            }
            axis[2] = -(hi + lo) * 0.5;
            *axis = axis.map(|v| v / *width);
        }
        let rise = height.unwrap_or(half[0].min(half[1]) * meters * 0.5).clamp(0., top - base);
        let mut cuts = Vec::new();
        let mut cut = |a: f64, b: f64, c: f64| {
            let mut line: Vertex = std::array::from_fn(|i| a * axes[0][i] + b * axes[1][i]);
            line[2] += c;
            cuts.push(line);
        };
        let profile = match shape {
            RoofShape::Round | RoofShape::Dome => {
                for i in 1..12 {
                    let x = (std::f64::consts::PI * i as f64 / 12.).cos();
                    cut(1., 0., x);
                    if shape == RoofShape::Dome {
                        cut(0., 1., x);
                    }
                }
                if shape == RoofShape::Dome {
                    // Retain a hemisphere over an elliptical footprint. For a
                    // rectangle, taper smoothly all the way to its four edges
                    // instead of cutting a circle through a coarse mesh.
                    let rectangular = ring.iter().any(|&p| {
                        let [u, v] = axes.map(|a| dot(a, p));
                        u * u + v * v > 1.05
                    });
                    Profile::Dome { rectangular }
                } else {
                    Profile::Round
                }
            }
            RoofShape::Flat => return flat(),
            _ => {
                let profile = Planar::new(shape, half[0], half[1]);
                profile.creases(cut);
                Profile::Planar(profile)
            }
        };
        Self { profile, top, rise, axes, cuts }
    }

    fn uv(&self, p: Point) -> Point {
        self.axes.map(|a| dot(a, p).clamp(-1., 1.))
    }

    pub(super) fn curved(&self) -> bool {
        matches!(self.profile, Profile::Round | Profile::Dome { .. })
    }

    // Analytic normal of the height field. Scale (-dh/dx, -dh/dy, 1)
    // by the normalized height to avoid division by zero at the eaves.
    pub(super) fn smooth_normal(&self, p: Point, units_per_meter: f64) -> Vertex {
        let [u, v] = self.uv(p);
        let (du, dv, z) = match self.profile {
            Profile::Round => (u, 0., (1. - u * u).sqrt()),
            Profile::Dome { rectangular: false } => (u, v, (1. - u * u - v * v).max(0.).sqrt()),
            Profile::Dome { rectangular: true } => {
                let (a, b) = (1. - u * u, 1. - v * v);
                if a.max(b) < 1e-10 {
                    // The derivative depends on the path at a corner. Use
                    // the diagonal limit for every triangle meeting there.
                    (u, v, 1.)
                } else {
                    (u * b, v * a, (a * b).sqrt())
                }
            }
            _ => unreachable!("only curved roofs have smooth normals"),
        };
        let slope = |i: usize| self.rise * units_per_meter * (du * self.axes[0][i] + dv * self.axes[1][i]);
        let (x, y) = (slope(0), slope(1));
        let len = (x * x + y * y + z * z).sqrt();
        [x / len, y / len, z / len]
    }

    fn vertex(&self, p: Point) -> Vertex {
        let [u, v] = self.uv(p);
        let h = match self.profile {
            Profile::Flat => 1.,
            Profile::Planar(profile) => profile.surface(u, v).0,
            Profile::Round => (1. - u * u).max(0.).sqrt(),
            Profile::Dome { rectangular: true } => ((1. - u * u) * (1. - v * v)).sqrt(),
            Profile::Dome { rectangular: false } => (1. - u * u - v * v).max(0.).sqrt(),
        };
        [p[0], p[1], self.top - self.rise * (1. - h)]
    }

    pub(super) fn triangles(&self, tri: [Point; 3], mut emit: impl FnMut([Vertex; 3])) {
        split(&tri, &self.cuts, &mut |part| {
            let first = self.vertex(part[0]);
            let mut prev = self.vertex(part[1]);
            for &p in &part[2..] {
                let next = self.vertex(p);
                emit([first, prev, next]);
                prev = next;
            }
        });
    }

    // Split walls at exactly the roof's creases. Gable ends use the wall paint.
    pub(super) fn edge(&self, a: Point, b: Point, mut emit: impl FnMut(Vertex, Vertex)) {
        let mut ts = Vec::new();
        edge_cuts(&mut ts, &self.cuts, a, b, 1);
        let mut start = self.vertex(a);
        for t in ts {
            let end = self.vertex(mix(a, b, t));
            emit(start, end);
            start = end;
        }
        emit(start, self.vertex(b));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const RING: [Point; 4] = [[-2., -4.], [2., -4.], [2., 4.], [-2., 4.]];

    #[test]
    fn curved_normals_follow_the_surface_in_metric_space() {
        for shape in ["round", "dome"] {
            let roof = Roof::new(RoofShape::parse(Some(shape)), &RING, Some(37.), Some(2.), 15., 0., 0.25);
            for p in [[0., 0.], [-1., 2.], [0.9, -1.3]] {
                let n = roof.smooth_normal(p, 4.);
                assert!((n.iter().map(|x| x * x).sum::<f64>() - 1.).abs() < 1e-12);
                assert!(n[2] > 0.);
                for axis in 0..2 {
                    let height = |delta| {
                        let mut q = p;
                        q[axis] += delta;
                        roof.vertex(q)[2] * 4.
                    };
                    let slope = (height(1e-5) - height(-1e-5)) / 2e-5;
                    assert!((n[axis] + slope * n[2]).abs() < 1e-8);
                }
            }
        }
    }

    #[test]
    fn curved_normals_are_finite_at_eaves_and_corners() {
        let circle = [[1., 0.], [0., 1.], [-1., 0.], [0., -1.]];
        for (shape, ring) in [("round", RING), ("dome", RING), ("dome", circle)] {
            let roof = Roof::new(RoofShape::parse(Some(shape)), &ring, Some(0.), Some(2.), 15., 0., 1.);
            assert_eq!(roof.smooth_normal([0., 0.], 1.), [0., 0., 1.]);
            for p in ring {
                let n = roof.smooth_normal(p, 1.);
                assert!(n[2] >= 0.);
                assert!(n[0] * p[0] + n[1] * p[1] > 0.);
                assert!((n.iter().map(|x| x * x).sum::<f64>() - 1.).abs() < 1e-12);
            }
        }
        let barrel = Roof::new(RoofShape::Round, &RING, Some(0.), Some(2.), 15., 0., 1.);
        assert_eq!(barrel.smooth_normal([0., 4.], 1.), [0., 1., 0.]);
        assert_eq!(barrel.smooth_normal([1., 2.], 1.), barrel.smooth_normal([-1., 2.], 1.));
    }

    #[test]
    fn dome_meets_the_eaves_without_a_flat_strip_inside_rectangular_corners() {
        let roof = Roof::new(RoofShape::Dome, &RING, None, Some(10.), 15., 0., 1.);
        assert_eq!(roof.vertex([2., 3.])[2], 5.);
        assert!(roof.vertex([1.8, 3.])[2] > 5.);
        let circle = [[1., 0.], [0., 1.], [-1., 0.], [0., -1.]];
        let roof = Roof::new(RoofShape::Dome, &circle, Some(0.), Some(10.), 15., 0., 1.);
        assert!((roof.vertex([0.6, 0.8])[2] - 5.).abs() < 1e-6);
    }

    #[test]
    fn roof_facets_cover_the_footprint_and_keep_the_peak() {
        for shape in [
            "flat",
            "skillion",
            "gabled",
            "hipped",
            "half_hipped",
            "pyramidal",
            "mansard",
            "gambrel",
            "saltbox",
            "round",
            "dome",
        ] {
            let roof = Roof::new(RoofShape::parse(Some(shape)), &RING, None, Some(20.), 15., 3., 1.);
            let (mut area, mut peak) = (0., 0_f64);
            for tri in [[0, 1, 2], [2, 3, 0]] {
                roof.triangles(tri.map(|i| RING[i]), |[a, b, c]| {
                    area += ((b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])).abs() * 0.5;
                    for p in [a, b, c] {
                        assert!((3. - 1e-8..=15. + 1e-8).contains(&p[2]));
                        peak = peak.max(p[2]);
                    }
                });
            }
            assert!((area - 32.).abs() < 1e-8, "{shape}: {area}");
            assert!((peak - 15.).abs() < 1e-8, "{shape}: {peak}");
        }
    }

    #[test]
    fn east_slope_and_zero_height() {
        let roof = |h| Roof::new(RoofShape::Skillion, &RING, Some(90.), h, 10., 0., 2.);
        assert!((roof(Some(6.)).vertex([2., 0.])[2] - 4.).abs() < 1e-10);
        assert_eq!(roof(Some(0.)).vertex([2., 0.])[2], 10.);
        assert_eq!(roof(None).vertex([-2., 0.])[2], 10.);
        assert_eq!(roof(None).vertex([2., 0.])[2], 8.);
    }
}
