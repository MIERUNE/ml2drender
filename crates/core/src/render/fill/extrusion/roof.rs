//! Split footprint triangles along ridges and changes of pitch. Starting from
//! the triangulated footprint preserves cutouts and concave boundaries.
use super::{RoofShape, Vertex};
use crate::render::extrusion::RadialFootprint;

type Point = [f64; 2];

#[derive(Clone, Copy)]
enum Profile {
    Flat,
    Skillion,
    Gable(f64),
    Gambrel,
    Hip { aspect: f64, end: f64, mansard: bool },
    Round,
    Dome { rectangular: bool },
}

pub(super) struct Roof {
    profile: Profile,
    radial: Option<RadialFootprint>,
    top: f64,
    rise: f64,
    axes: [Vertex; 2],
    cuts: Vec<Vertex>,
}

fn dot([a, b, c]: Vertex, [x, y]: Point) -> f64 {
    a * x + b * y + c
}

fn lerp(a: Point, b: Point, t: f64) -> Point {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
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
        let flat = || Self { radial: None, profile: Profile::Flat, top, rise: 0., axes: [[0.; 3]; 2], cuts: vec![] };
        if shape == RoofShape::Flat || height == Some(0.) || base >= top || ring.len() < 3 {
            return flat();
        }
        // u points downhill (clockwise from north), v runs along the ridge.
        let [x, y] = if let Some(angle) = direction {
            let (s, c) = angle.to_radians().sin_cos();
            [s, -c]
        } else {
            RoofShape::default_axis(ring)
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
        let rise =
            height.unwrap_or_else(|| RoofShape::default_rise(half[0].min(half[1]) * meters)).clamp(0., top - base);
        // As in the CPU profile, hips run along the longer axis even
        // when the style direction makes u longer than v.
        let hipped = matches!(shape, RoofShape::Hipped | RoofShape::HalfHipped | RoofShape::Mansard);
        if hipped && half[0] > half[1] {
            axes.swap(0, 1);
            half.swap(0, 1);
        }
        let radial =
            matches!(shape, RoofShape::Dome | RoofShape::Pyramidal).then(|| RadialFootprint::from_ring(ring)).flatten();
        let mut cuts = Vec::new();
        let mut cut = |a: f64, b: f64, c: f64| {
            let mut line: Vertex = std::array::from_fn(|i| a * axes[0][i] + b * axes[1][i]);
            line[2] += c;
            cuts.push(line);
        };
        let profile = match shape {
            RoofShape::Skillion => Profile::Skillion,
            RoofShape::Gabled | RoofShape::Saltbox => {
                let ridge = if shape == RoofShape::Saltbox { RoofShape::SALTBOX_RIDGE } else { 0. };
                cut(1., 0., -ridge);
                Profile::Gable(ridge)
            }
            RoofShape::Gambrel => {
                for k in [-RoofShape::PITCH_BREAK, 0., RoofShape::PITCH_BREAK] {
                    cut(1., 0., k);
                }
                Profile::Gambrel
            }
            RoofShape::Hipped | RoofShape::HalfHipped | RoofShape::Pyramidal | RoofShape::Mansard => {
                let aspect = if hipped { half[1] / half[0] } else { 1. };
                let end = if shape == RoofShape::HalfHipped { RoofShape::HALF_HIP } else { 0. };
                let mansard = shape == RoofShape::Mansard;
                cut(1., 0., 0.);
                for sign in [-1., 1.] {
                    for side in [-1., 1.] {
                        cut(sign, -aspect * side, aspect + end - 1.);
                    }
                    if mansard {
                        cut(1., 0., sign * RoofShape::PITCH_BREAK);
                        cut(0., aspect, sign * (aspect - 1. + RoofShape::PITCH_BREAK));
                    }
                }
                Profile::Hip { aspect, end, mansard }
            }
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
        };
        Self { profile, radial, top, rise, axes, cuts }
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
        if let Some((t, [gx, gy])) = self.radial.as_ref().and_then(|r| r.eval(p)) {
            let slope = self.rise * units_per_meter * t;
            let (x, y, z) = (slope * gx, slope * gy, (1. - t * t).max(0.).sqrt());
            let len = (x * x + y * y + z * z).sqrt();
            return [x / len, y / len, z / len];
        }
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
        if let Some((t, _)) = self.radial.as_ref().and_then(|r| r.eval(p)) {
            let h = if self.curved() { (1. - t * t).max(0.).sqrt() } else { 1. - t };
            return [p[0], p[1], self.top - self.rise * (1. - h)];
        }
        let broken = |r| RoofShape::two_pitches(r).0;
        let h = match self.profile {
            Profile::Flat => 1.,
            Profile::Skillion => (1. - u) * 0.5,
            Profile::Gable(r) => {
                if u < r {
                    (1. + u) / (1. + r)
                } else {
                    (1. - u) / (1. - r)
                }
            }
            Profile::Gambrel => broken(u.abs()),
            Profile::Hip { aspect, end, mansard } => {
                let r = u.abs().max(1. - aspect * (1. - v.abs()) - end);
                if mansard { broken(r) } else { 1. - r }
            }
            Profile::Round => (1. - u * u).max(0.).sqrt(),
            Profile::Dome { rectangular: true } => ((1. - u * u) * (1. - v * v)).sqrt(),
            Profile::Dome { rectangular: false } => (1. - u * u - v * v).max(0.).sqrt(),
        };
        [p[0], p[1], self.top - self.rise * (1. - h)]
    }

    pub(super) fn triangles(&self, tri: [Point; 3], mut emit: impl FnMut([Vertex; 3])) {
        if let Some(radial) = &self.radial {
            let shape = if self.curved() { RoofShape::Dome } else { RoofShape::Pyramidal };
            return radial.facets(tri, shape, &mut |part| {
                for pair in part[1..].windows(2) {
                    emit([part[0], pair[0], pair[1]].map(|p| self.vertex(p)));
                }
            });
        }
        self.split(&tri, &self.cuts, &mut emit)
    }

    fn split(&self, polygon: &[Point], mut cuts: &[Vertex], emit: &mut impl FnMut([Vertex; 3])) {
        while let Some((&plane, rest)) = cuts.split_first() {
            cuts = rest;
            if !polygon.iter().any(|&p| dot(plane, p) > 1e-9) || !polygon.iter().any(|&p| dot(plane, p) < -1e-9) {
                continue;
            }
            let (mut left, mut right) = (Vec::new(), Vec::new());
            let mut prev = polygon[polygon.len() - 1];
            let mut a = dot(plane, prev);
            for &p in polygon {
                let b = dot(plane, p);
                if a * b < 0. {
                    let q = lerp(prev, p, a / (a - b));
                    left.push(q);
                    right.push(q);
                }
                if b <= 0. {
                    left.push(p);
                }
                if b >= 0. {
                    right.push(p);
                }
                (prev, a) = (p, b);
            }
            self.split(&left, cuts, emit);
            self.split(&right, cuts, emit);
            return;
        }
        for edge in polygon[1..].windows(2) {
            emit([polygon[0], edge[0], edge[1]].map(|p| self.vertex(p)));
        }
    }

    // Split walls at exactly the roof's creases. Gable ends use the wall paint.
    pub(super) fn edge(&self, a: Point, b: Point, mut emit: impl FnMut(Vertex, Vertex)) {
        if matches!(self.profile, Profile::Flat) {
            emit([a[0], a[1], self.top], [b[0], b[1], self.top]);
            return;
        }
        let mut ts = Vec::new();
        for &plane in &self.cuts {
            let (u, v) = (dot(plane, a), dot(plane, b));
            if u * v < 0. {
                ts.push(u / (u - v));
            }
        }
        ts.sort_unstable_by(f64::total_cmp);
        ts.dedup_by(|a, b| (*a - *b).abs() < 1e-10);
        let mut start = self.vertex(a);
        for t in ts {
            let end = self.vertex(lerp(a, b, t));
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
    fn roofs_have_the_heights_of_the_cpu() {
        let ring = [[-20., -40.], [20., -40.], [20., 40.], [-20., 40.]];
        for (shape, p, expected) in crate::render::fill::ROOF_HEIGHTS {
            let roof = Roof::new(shape, &ring, None, Some(10.), 15., 0., 1.);
            let height = (roof.vertex(p)[2] - 5.) / 10.;
            assert!((height - expected).abs() < 1e-9, "{shape:?} at {p:?}: {height}");
        }
    }

    #[test]
    fn curved_normals_follow_the_surface_in_metric_space() {
        for shape in ["round", "dome"] {
            let roof = Roof::new(RoofShape::parse(Some(shape)), &RING, Some(37.), Some(2.), 15., 0., 0.25);
            // Sample inside wedges, away from the non-differentiable diagonal.
            for p in [[0., 0.], [-1., 1.8], [0.9, -1.3]] {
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
    fn hips_and_radial_roofs_follow_the_footprint() {
        let hip = Roof::new(RoofShape::Hipped, &RING, Some(0.), Some(4.), 10., 0., 1.);
        assert_eq!(hip.vertex([0., 2.])[2], 10.);
        assert_eq!(hip.vertex([0., 3.])[2], 8.);
        let triangle = [[-3., -1.], [3., -1.], [0., 2.]];
        for shape in [RoofShape::Dome, RoofShape::Pyramidal] {
            let roof = Roof::new(shape, &triangle, None, Some(4.), 10., 0., 1.);
            assert_eq!(roof.vertex([0., 0.])[2], 10.);
            assert_eq!(roof.vertex([1.5, 0.5])[2], 6.);
        }
    }

    #[test]
    fn longest_edge_sets_downhill_direction_and_saltbox_ridge() {
        let roof = |shape| Roof::new(shape, &RING, None, None, 10., 0., 1.);
        let slope = roof(RoofShape::Skillion);
        assert!((slope.vertex([-2., 0.])[2] - 8.6).abs() < 1e-10);
        assert_eq!(slope.vertex([2., 0.])[2], 10.);
        let saltbox = roof(RoofShape::Saltbox);
        assert_eq!(saltbox.vertex([0.7, 0.])[2], 10.);
        assert!(saltbox.vertex([-0.7, 0.])[2] < 10.);
    }

    #[test]
    fn east_slope_and_zero_height() {
        let roof = |h| Roof::new(RoofShape::Skillion, &RING, Some(90.), h, 10., 0., 2.);
        assert!((roof(Some(6.)).vertex([2., 0.])[2] - 4.).abs() < 1e-10);
        assert_eq!(roof(Some(0.)).vertex([2., 0.])[2], 10.);
        assert_eq!(roof(None).vertex([-2., 0.])[2], 10.);
        assert!((roof(None).vertex([2., 0.])[2] - 7.2).abs() < 1e-10);
    }
}
