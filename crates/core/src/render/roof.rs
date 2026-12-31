//! Roofs in normalized footprint coordinates. Both axes span -1..1, with u
//! across the ridge. The same creases split the roof mesh and the wall tops.
use super::fill::RoofShape;

#[derive(Clone, Copy, Debug)]
enum Profile {
    Skillion,
    Gable(f64),
    Gambrel,
    Hip { aspect: f64, end: f64, mansard: bool },
}

const KNEE: f64 = 0.65;
const DROP: f64 = 0.3;

impl Profile {
    fn new(shape: RoofShape, half_u: f64, half_v: f64) -> Self {
        match shape {
            RoofShape::Skillion => Self::Skillion,
            RoofShape::Gabled => Self::Gable(0.),
            RoofShape::Saltbox => Self::Gable(-0.35),
            RoofShape::Gambrel => Self::Gambrel,
            RoofShape::Hipped | RoofShape::HalfHipped | RoofShape::Mansard | RoofShape::Pyramidal => Self::Hip {
                aspect: if shape == RoofShape::Pyramidal { 1. } else { (half_v / half_u).clamp(1.2, 100.) },
                end: if shape == RoofShape::HalfHipped { 0.5 } else { 0. },
                mansard: shape == RoofShape::Mansard,
            },
            _ => unreachable!("only planar roof facets"),
        }
    }

    /// Lines a*u + b*v + c = 0 separating faces with different normals.
    fn creases(self, mut cut: impl FnMut(f64, f64, f64)) {
        match self {
            Self::Skillion => {}
            Self::Gable(ridge) => cut(1., 0., -ridge),
            Self::Gambrel => {
                for k in [-KNEE, 0., KNEE] {
                    cut(1., 0., k);
                }
            }
            Self::Hip { aspect, end, mansard } => {
                cut(1., 0., 0.);
                for sign in [-1., 1.] {
                    for side in [-1., 1.] {
                        cut(sign, -aspect * side, aspect + end - 1.);
                    }
                    if mansard {
                        cut(1., 0., sign * KNEE);
                        cut(0., aspect, sign * (aspect + KNEE - 1.));
                    }
                }
            }
        }
    }

    /// Height above the eaves and the negative gradient, all per unit rise.
    /// Mesh construction only consumes height, so the gradient compiles away.
    #[inline]
    fn surface(self, u: f64, v: f64) -> (f64, [f64; 2]) {
        let (r, axis, broken) = match self {
            Self::Skillion => return ((1. - u) * 0.5, [0.5, 0.]),
            Self::Gable(ridge) => {
                let sign = if u < ridge { -1. } else { 1. };
                let span = 1. - sign * ridge;
                return ((1. - sign * u) / span, [sign / span, 0.]);
            }
            Self::Gambrel => (u.abs(), [u.signum(), 0.], true),
            Self::Hip { aspect, end, mansard } => {
                let along = 1. - aspect * (1. - v.abs()) - end;
                if along > u.abs() {
                    (along, [0., aspect * v.signum()], mansard)
                } else {
                    (u.abs(), [u.signum(), 0.], mansard)
                }
            }
        };
        if !broken {
            return (1. - r, axis);
        }
        let slope = if r < KNEE { DROP / KNEE } else { (1. - DROP) / (1. - KNEE) };
        let h = if r < KNEE { 1. - DROP * r / KNEE } else { slope * (1. - r) };
        (h, axis.map(|d| d * slope))
    }
}

type Point = [f64; 2];

struct RoofFrame {
    center: [f64; 2],
    /// Unit descent axis (perpendicular to ridge for gabled/round/saltbox).
    u: [f64; 2],
    /// Unit ridge axis.
    v: [f64; 2],
    half_u: f64,
    half_v: f64,
}

impl RoofFrame {
    fn compute(pts: &[[f64; 2]], explicit_dir: Option<f64>) -> Option<Self> {
        let m = pts.len();
        let u = if let Some(deg) = explicit_dir {
            // Azimuth clockwise from north -> screen (sin, -cos)
            let (s, c) = deg.to_radians().sin_cos();
            [s, -c]
        } else {
            // Infer ridge from the longest polygon edge (including closing edge), so slope axis `u`
            // is perpendicular to it.
            let mut best_len2 = 0.0;
            let mut best_v = [1.0, 0.0];
            for i in 0..m {
                let p0 = pts[i];
                let p1 = pts[(i + 1) % m];
                let dx = p1[0] - p0[0];
                let dy = p1[1] - p0[1];
                let len2 = dx * dx + dy * dy;
                // Opposite walls are as long. The first one wins in every view, whatever their rounding.
                if len2 > best_len2 * (1.0 + 1e-6) {
                    best_len2 = len2;
                    let len = len2.sqrt();
                    best_v = [dx / len, dy / len];
                }
            }
            [-best_v[1], best_v[0]]
        };
        let v = [-u[1], u[0]];
        let (mut min_u, mut max_u) = (f64::INFINITY, f64::NEG_INFINITY);
        let (mut min_v, mut max_v) = (f64::INFINITY, f64::NEG_INFINITY);
        for &p in pts {
            let pu = p[0] * u[0] + p[1] * u[1];
            let pv = p[0] * v[0] + p[1] * v[1];
            min_u = min_u.min(pu);
            max_u = max_u.max(pu);
            min_v = min_v.min(pv);
            max_v = max_v.max(pv);
        }
        let cu = 0.5 * (min_u + max_u);
        let cv = 0.5 * (min_v + max_v);
        let center = [u[0] * cu + v[0] * cv, u[1] * cu + v[1] * cv];
        let half_u = 0.5 * (max_u - min_u);
        let half_v = 0.5 * (max_v - min_v);
        (half_u.min(half_v) >= 1e-8).then_some(Self { center, u, v, half_u, half_v })
    }
}

/// One star-shaped radial wedge `(center, v0, v1)` from a footprint's centroid to one outer edge.
/// For any point `p` inside the wedge, writing `p - center = a*(v0 - c) + b*(v1 - c)` yields the
/// exact radial fraction `t = a + b` in `[0, 1]` and constant gradient `grad_t = (dt/dx, dt/dy)`.
#[derive(Clone, Copy)]
struct RadialWedge {
    /// Edge vector `e0 = v0 - center`.
    e0: [f64; 2],
    /// Edge vector `e1 = v1 - center`.
    e1: [f64; 2],
    /// `1 / cross(e0, e1)` (positive when oriented CCW in y-down screen coordinates).
    inv_det: f64,
    /// Constant gradient `(dt/dx, dt/dy)` in footprint units inside this wedge.
    grad_t: [f64; 2],
}

impl RadialWedge {
    // Zero on the two sides and positive between them.
    fn sides(&self, c: Point) -> [[f64; 3]; 2] {
        let through = |[x, y]: Point, s: f64| [-y * s, x * s, (y * c[0] - x * c[1]) * s];
        [through(self.e0, 1.), through(self.e1, -1.)]
    }

    fn bends(&self, c: Point) -> [[f64; 3]; STRIPS - 1] {
        let [x, y] = self.grad_t;
        std::array::from_fn(|i| [x, y, -x * c[0] - y * c[1] - bend(i + 1)])
    }
}

struct RadialFootprint {
    center: [f64; 2],
    wedges: Vec<RadialWedge>,
}

impl RadialFootprint {
    /// Build a radial decomposition around the area-weighted centroid of `outer` if every edge
    /// faces strictly outward from the centroid (i.e. star-shaped with respect to the centroid).
    fn from_ring(outer: &[[f64; 2]]) -> Option<Self> {
        let mut m = outer.len();
        if m >= 2 && (outer[0][0] - outer[m - 1][0]).abs() < 1e-9 && (outer[0][1] - outer[m - 1][1]).abs() < 1e-9 {
            m -= 1;
        }
        if m < 3 {
            return None;
        }
        let ring = &outer[..m];

        // Work relative to a nearby vertex. Screen and shadow coordinates
        // can be much larger than the building itself.
        let local = |p: Point| [p[0] - ring[0][0], p[1] - ring[0][1]];
        let mut area2 = 0.;
        let mut sum = [0.; 2];
        for pair in ring[1..].windows(2) {
            let [a, b] = [local(pair[0]), local(pair[1])];
            let cross = a[0] * b[1] - a[1] * b[0];
            area2 += cross;
            for k in 0..2 {
                sum[k] += (a[k] + b[k]) * cross;
            }
        }
        if area2 == 0. {
            return None;
        }
        let center = [0, 1].map(|k| ring[0][k] + sum[k] / (3. * area2));
        let ccw = area2 > 0.0;

        let mut wedges = Vec::with_capacity(m);
        for i in 0..m {
            let (v0, v1) = if ccw { (ring[i], ring[(i + 1) % m]) } else { (ring[(i + 1) % m], ring[i]) };
            let e0 = [v0[0] - center[0], v0[1] - center[1]];
            let e1 = [v1[0] - center[0], v1[1] - center[1]];
            let det = e0[0] * e1[1] - e0[1] * e1[0];
            if det <= 1e-12 * area2.abs() {
                // Non-star-shaped edge relative to centroid; fall back to OBB frame.
                return None;
            }
            let inv_det = 1.0 / det;
            // For p - c = [rx, ry]:
            //   a = (rx * e1.y - ry * e1.x) / det
            //   b = (e0.x * ry - e0.y * rx) / det
            //   t = a + b = (rx * (e1.y - e0.y) + ry * (e0.x - e1.x)) / det
            let grad_t = [(e1[1] - e0[1]) * inv_det, (e0[0] - e1[0]) * inv_det];
            wedges.push(RadialWedge { e0, e1, inv_det, grad_t });
        }
        Some(Self { center, wedges })
    }

    /// Return `(t, grad_t)` for point `p` inside the star-shaped footprint.
    #[inline]
    fn eval(&self, p: [f64; 2]) -> Option<(f64, [f64; 2])> {
        let rx = p[0] - self.center[0];
        let ry = p[1] - self.center[1];
        for w in &self.wedges {
            let a = (rx * w.e1[1] - ry * w.e1[0]) * w.inv_det;
            if a < -1e-6 {
                continue;
            }
            let b = (w.e0[0] * ry - w.e0[1] * rx) * w.inv_det;
            if b < -1e-6 {
                continue;
            }
            let t = (a + b).clamp(0.0, 1.0);
            return Some((t, w.grad_t));
        }
        None
    }
}

/// Compare the area to the tight box along the longest wall. A direction
/// override rotates the profile but should not turn a smooth box dome into wedges.
fn rectangular(ring: &[Point], direction: Option<f64>, half_u: f64, half_v: f64) -> bool {
    let box_area = if direction.is_some() {
        let Some(frame) = RoofFrame::compute(ring, None) else { return false };
        4. * frame.half_u * frame.half_v
    } else {
        4. * half_u * half_v
    };
    let [x, y] = ring[0];
    let area2: f64 = ring[1..]
        .windows(2)
        .map(|pair| {
            let [a, b] = pair[0];
            let [c, d] = pair[1];
            (a - x) * (d - y) - (b - y) * (c - x)
        })
        .sum();
    (area2.abs() - 2. * box_area).abs() <= 1e-7 * box_area
}

enum Surface {
    Flat,
    Planar(Profile),
    Round,
    Dome { rectangular: bool },
    Radial { footprint: RadialFootprint, dome: bool },
}

/// Footprint coordinates are tile units, screen pixels or shadow cells.
/// Heights are always in metres. The axes map points into the unit square.
pub(super) struct Roof {
    surface: Surface,
    top: f64,
    rise: f64,
    axes: [[f64; 3]; 2],
}

const STRIPS: usize = 8;

fn bend(i: usize) -> f64 {
    (std::f64::consts::FRAC_PI_2 * i as f64 / STRIPS as f64).sin()
}

impl Roof {
    pub(super) fn horizontal(top: f64) -> Self {
        Self { surface: Surface::Flat, top, rise: 0., axes: [[0.; 3]; 2] }
    }

    pub(super) fn new(
        shape: RoofShape,
        ring: &[Point],
        direction: Option<f64>,
        height: Option<f64>,
        top: f64,
        base: f64,
        meters: f64,
    ) -> Self {
        if shape == RoofShape::Flat || height == Some(0.) || base >= top || ring.len() < 3 {
            return Self::horizontal(top);
        }
        let Some(RoofFrame { center, u, v, half_u, half_v }) = RoofFrame::compute(ring, direction) else {
            return Self::horizontal(top);
        };
        // By default rise is a quarter of the shorter span of the oriented box.
        let rise = height.unwrap_or(half_u.min(half_v) * meters * 0.5).clamp(0., top - base);
        if rise <= 1e-4 {
            return Self::horizontal(top);
        }
        let axis = |[x, y]: Point, half: f64| [x / half, y / half, -(x * center[0] + y * center[1]) / half];
        let axes = [axis(u, half_u), axis(v, half_v)];
        let surface = match shape {
            RoofShape::Round => Surface::Round,
            RoofShape::Dome | RoofShape::Pyramidal => {
                // A smooth dome for an ellipse or a box. On an irregular
                // footprint let the eaves follow the actual outer edges.
                let dome = shape == RoofShape::Dome;
                let ellipse = dome
                    && ring.len() >= 4
                    && ring.iter().all(|&p| {
                        let [u, v] = axes.map(|a| side(a, p));
                        (u * u + v * v - 1.).abs() <= 0.05
                    });
                if ellipse {
                    Surface::Dome { rectangular: false }
                } else if !rectangular(ring, direction, half_u, half_v)
                    && let Some(footprint) = RadialFootprint::from_ring(ring)
                {
                    Surface::Radial { footprint, dome }
                } else if dome {
                    Surface::Dome { rectangular: true }
                } else {
                    Surface::Planar(Profile::new(shape, half_u, half_v))
                }
            }
            _ => Surface::Planar(Profile::new(shape, half_u, half_v)),
        };
        Self { surface, top, rise, axes }
    }

    pub(super) fn flat(&self) -> bool {
        matches!(self.surface, Surface::Flat)
    }

    pub(super) fn curved(&self) -> bool {
        matches!(self.surface, Surface::Round | Surface::Dome { .. } | Surface::Radial { dome: true, .. })
    }

    /// Height and analytic unit normal. Scale the normal by the normalized
    /// height on curves to avoid dividing by zero at a vertical tangent.
    #[inline]
    pub(super) fn sample(&self, p: Point, units_per_meter: f64) -> (f64, [f64; 3]) {
        let [u, v] = self.axes.map(|a| side(a, p).clamp(-1., 1.));
        let slope = |du: f64, dv: f64| [0, 1].map(|i| du * self.axes[0][i] + dv * self.axes[1][i]);
        let (h, [dx, dy], z) = match &self.surface {
            Surface::Flat => return (self.top, [0., 0., 1.]),
            Surface::Planar(profile) => {
                let (h, [du, dv]) = profile.surface(u, v);
                (h, slope(du, dv), 1.)
            }
            Surface::Round => {
                let h = (1. - u * u).sqrt();
                (h, slope(u, 0.), h)
            }
            Surface::Dome { rectangular: false } => {
                let h = (1. - u * u - v * v).max(0.).sqrt();
                (h, slope(u, v), h)
            }
            Surface::Dome { rectangular: true } => {
                let (a, b) = (1. - u * u, 1. - v * v);
                let h = (a * b).sqrt();
                if a.max(b) < 1e-10 {
                    // The limit depends on the path. Take the diagonal at corners.
                    (h, slope(u, v), 1.)
                } else {
                    (h, slope(u * b, v * a), h)
                }
            }
            Surface::Radial { footprint, dome } => {
                let (t, grad) = footprint.eval(p).unwrap_or((1., [0., 0.]));
                if *dome {
                    let h = (1. - t * t).sqrt();
                    (h, grad.map(|v| v * t), h)
                } else {
                    (1. - t, grad, 1.)
                }
            }
        };
        let scale = self.rise * units_per_meter;
        let (x, y) = (dx * scale, dy * scale);
        let len = (x * x + y * y + z * z).sqrt();
        let normal = if len > 0. { [x / len, y / len, z / len] } else { [0., 0., 1.] };
        (self.top - self.rise * (1. - h), normal)
    }

    #[inline]
    pub(super) fn height(&self, p: Point) -> f64 {
        self.sample(p, 1.).0
    }

    pub(super) fn creases(&self) -> Vec<[f64; 3]> {
        let mut lines = Vec::new();
        let mut cut = |a: f64, b: f64, c: f64| {
            let mut line: [f64; 3] = std::array::from_fn(|i| a * self.axes[0][i] + b * self.axes[1][i]);
            line[2] += c;
            lines.push(line);
        };
        match self.surface {
            Surface::Flat | Surface::Radial { .. } => {}
            Surface::Planar(profile) => profile.creases(cut),
            Surface::Round | Surface::Dome { .. } => {
                for i in 1..2 * STRIPS {
                    let t = (std::f64::consts::PI * i as f64 / (2 * STRIPS) as f64).cos();
                    cut(1., 0., t);
                    if matches!(self.surface, Surface::Dome { .. }) {
                        cut(0., 1., t);
                    }
                }
            }
        }
        lines
    }

    pub(super) fn edge_cuts(&self, out: &mut Vec<f64>, lines: &[[f64; 3]], a: Point, b: Point, outer: bool) {
        out.clear();
        let crossing = |line| {
            let (u, v) = (side(line, a), side(line, b));
            (u * v < 0.).then(|| u / (u - v))
        };
        if let Surface::Radial { footprint, dome } = &self.surface {
            // A courtyard wall can pass through several wedges. Split it at
            // the same rays and curved strips as the triangles above it.
            if outer {
                return;
            }
            for wedge in &footprint.wedges {
                let sides = wedge.sides(footprint.center);
                if let Some(t) = crossing(sides[0])
                    && side(sides[1], mix(a, b, t)) >= -1e-9
                {
                    out.push(t);
                }
                if *dome {
                    for line in wedge.bends(footprint.center) {
                        if let Some(t) = crossing(line)
                            && sides.iter().all(|&s| side(s, mix(a, b, t)) >= -1e-9)
                        {
                            out.push(t);
                        }
                    }
                }
            }
        } else {
            out.extend(lines.iter().copied().filter_map(crossing));
        }
        out.sort_unstable_by(f64::total_cmp);
        out.dedup_by(|a, b| (*a - *b).abs() < 1e-10);
    }

    pub(super) fn rim(&self, p: Point, outer: bool) -> f64 {
        if outer && matches!(self.surface, Surface::Radial { .. }) { self.top - self.rise } else { self.height(p) }
    }

    /// Cut a triangle of the footprint into convex parts that are flat, or nearly flat on a curve.
    pub(super) fn facets(&self, triangle: [Point; 3], creases: &[[f64; 3]], emit: &mut impl FnMut(&[Point])) {
        let Surface::Radial { footprint: radial, dome } = &self.surface else { return split(&triangle, creases, emit) };
        let c = radial.center;
        for wedge in &radial.wedges {
            let sides = wedge.sides(c);
            if sides.iter().any(|&s| triangle.iter().all(|&p| side(s, p) <= 0.)) {
                continue;
            }
            split(&triangle, &sides, &mut |part| {
                let middle = [0, 1].map(|k| part.iter().map(|p| p[k]).sum::<f64>() / part.len() as f64);
                if sides.iter().all(|&s| side(s, middle) > 0.) {
                    if *dome {
                        split(part, &wedge.bends(c), emit);
                    } else {
                        emit(part);
                    }
                }
            });
        }
    }
}

/// The value of `a * x + b * y + c`.
fn side([a, b, c]: [f64; 3], [x, y]: Point) -> f64 {
    a * x + b * y + c
}

pub(super) fn mix(a: Point, b: Point, t: f64) -> Point {
    [0, 1].map(|k| a[k] + (b[k] - a[k]) * t)
}

/// The corners of a convex polygon.
#[derive(Clone, Copy)]
struct Part {
    points: [Point; MAX_CORNERS],
    len: usize,
}

/// The creases of a roof run in up to four directions, and a part has at most two sides along each of
/// them besides the three of the triangle.
const MAX_CORNERS: usize = 16;

impl Part {
    fn new() -> Self {
        Self { points: [[0.; 2]; MAX_CORNERS], len: 0 }
    }

    fn push(&mut self, p: Point) {
        self.points[self.len] = p;
        self.len += 1;
    }

    fn all(&self) -> &[Point] {
        &self.points[..self.len]
    }
}

/// Emit the parts of a convex polygon between the lines.
fn split(polygon: &[Point], mut lines: &[[f64; 3]], emit: &mut impl FnMut(&[Point])) {
    while let Some((&line, rest)) = lines.split_first() {
        lines = rest;
        let (mut below, mut above) = (false, false);
        for &p in polygon {
            let d = side(line, p);
            below |= d <= -1e-9;
            above |= d >= 1e-9;
        }
        if !(below && above) {
            continue;
        }
        let (mut left, mut right) = (Part::new(), Part::new());
        for (i, &p) in polygon.iter().enumerate() {
            let d = side(line, p);
            if d <= 0. {
                left.push(p);
            }
            if d >= 0. {
                right.push(p);
            }
            let q = polygon[(i + 1) % polygon.len()];
            let e = side(line, q);
            if d * e < 0. {
                let cut = mix(p, q, d / (d - e));
                left.push(cut);
                right.push(cut);
            }
        }
        split(left.all(), lines, emit);
        split(right.all(), lines, emit);
        return;
    }
    if polygon.len() > 2 {
        emit(polygon);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn courtyard_walls_meet_radial_facets() {
        let ring = [[-3., -2.], [3., -3.], [4., 1.], [1., 4.], [-2., 3.]];
        let (a, b) = ([-1.5, 1.], [3., 1.]);
        for shape in [RoofShape::Dome, RoofShape::Pyramidal] {
            let roof = Roof::new(shape, &ring, None, Some(4.), 10., 0., 1.);
            assert!(matches!(roof.surface, Surface::Radial { .. }));
            let mut cuts = Vec::new();
            roof.edge_cuts(&mut cuts, &[], a, b, false);
            let mut wall = vec![a, b];
            wall.extend(cuts.iter().map(|&t| mix(a, b, t)));
            let mut seam = Vec::new();
            roof.facets([a, b, [0., 0.]], &[], &mut |part| {
                seam.extend(part.iter().copied().filter(|p| (p[1] - 1.).abs() < 1e-9));
            });
            assert!(wall.len() > 2);
            for (left, right) in [(&wall, &seam), (&seam, &wall)] {
                for p in left {
                    assert!(right.iter().any(|q| (p[0] - q[0]).abs() < 1e-8), "{shape:?}: {p:?} vs {right:?}");
                }
            }
        }
    }

    #[test]
    fn a_square_roof_keeps_its_direction_in_every_view() {
        let ring = [[0., 0.], [20., 0.], [20., 20.], [0., 20.]];
        for deg in 0..360 {
            let (s, c) = (f64::from(deg) + 0.3).to_radians().sin_cos();
            let turned = ring.map(|[x, y]| [x * c - y * s + 1234.5, x * s + y * c + 987.6]);
            let v = RoofFrame::compute(&turned, None).unwrap().v;
            assert!(v[0] * c + v[1] * s < -0.999, "{deg}: {v:?}");
        }
    }

    #[test]
    fn bends_and_clipped_hips_have_independent_heights_and_normals() {
        let sample = |shape, u, v| Profile::new(shape, 1., 2.).surface(u, v);
        for shape in [RoofShape::Gambrel, RoofShape::Mansard] {
            let (h, [s, _]) = sample(shape, 0.65, 0.);
            assert!((h - 0.7).abs() < 1e-12 && (s - 2.).abs() < 1e-12);
            assert!(sample(shape, 0.3, 0.).1[0] < 0.5);
        }
        assert_eq!(sample(RoofShape::HalfHipped, 0., 1.), (0.5, [0., 2.]));
        assert_eq!(sample(RoofShape::Hipped, 0., 1.), (0., [0., 2.]));
        assert_eq!(sample(RoofShape::Gambrel, 0., 1.).0, 1.);
        assert_eq!(sample(RoofShape::Mansard, 0., 1.).0, 0.);
    }
}
