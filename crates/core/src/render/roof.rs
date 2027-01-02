//! Cut convex pieces of a building footprint along roof creases before applying heights.
//! Each renderer supplies its own profile and lifts the resulting corners in its own space.

use super::fill::RoofShape;

/// The strips of a curved profile from its ridge to the eaves.
pub(super) const STRIPS: usize = 8;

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
    /// Constant gradient `(dt/dx, dt/dy)` in pixel units inside this wedge.
    grad_t: [f64; 2],
}

#[derive(Clone)]
pub(super) struct RadialFootprint {
    center: [f64; 2],
    wedges: Vec<RadialWedge>,
}

impl RadialFootprint {
    /// Build a radial decomposition around the area-weighted centroid of `outer` if every edge
    /// faces strictly outward from the centroid (i.e. star-shaped with respect to the centroid).
    pub(super) fn from_ring(outer: &[[f64; 2]]) -> Option<Self> {
        let mut m = outer.len();
        if m >= 2 && (outer[0][0] - outer[m - 1][0]).abs() < 1e-9 && (outer[0][1] - outer[m - 1][1]).abs() < 1e-9 {
            m -= 1;
        }
        if m < 3 {
            return None;
        }
        let ring = &outer[..m];

        // Area-weighted polygon centroid (exact for regular/irregular convex rings).
        let mut area2 = 0.0;
        let mut cx = 0.0;
        let mut cy = 0.0;
        for i in 0..m {
            let p = ring[i];
            let q = ring[(i + 1) % m];
            let cross = p[0] * q[1] - q[0] * p[1];
            area2 += cross;
            cx += (p[0] + q[0]) * cross;
            cy += (p[1] + q[1]) * cross;
        }
        if area2.abs() < 1e-6 {
            return None;
        }
        let center = [cx / (3.0 * area2), cy / (3.0 * area2)];
        let ccw = area2 > 0.0;

        let mut wedges = Vec::with_capacity(m);
        for i in 0..m {
            let (v0, v1) = if ccw { (ring[i], ring[(i + 1) % m]) } else { (ring[(i + 1) % m], ring[i]) };
            let e0 = [v0[0] - center[0], v0[1] - center[1]];
            let e1 = [v1[0] - center[0], v1[1] - center[1]];
            let det = e0[0] * e1[1] - e0[1] * e1[0];
            if det <= 1e-6 {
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
    pub(super) fn eval(&self, p: [f64; 2]) -> Option<(f64, [f64; 2])> {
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

impl RadialFootprint {
    pub(in crate::render) fn facets(&self, triangle: [Point; 3], shape: RoofShape, emit: &mut impl FnMut(&[Point])) {
        let c = self.center;
        for wedge in &self.wedges {
            // Zero on the two sides and positive between them.
            let through = |[x, y]: Point, s: f64| [-y * s, x * s, (y * c[0] - x * c[1]) * s];
            let sides = [through(wedge.e0, 1.), through(wedge.e1, -1.)];
            if sides.iter().any(|&s| triangle.iter().all(|&p| side(s, p) <= 0.)) {
                continue;
            }
            let mut lines = Vec::new();
            if shape == RoofShape::Dome {
                let [x, y] = wedge.grad_t;
                lines.extend((1..STRIPS).map(|i| {
                    let t = (std::f64::consts::FRAC_PI_2 * i as f64 / STRIPS as f64).sin();
                    [x, y, -x * c[0] - y * c[1] - t]
                }));
            }
            Space::Screen.split(&triangle, &sides, &mut |part| {
                let middle = [0, 1].map(|k| part.iter().map(|p| p[k]).sum::<f64>() / part.len() as f64);
                if sides.iter().all(|&s| side(s, middle) > 0.) {
                    Space::Screen.split(part, &lines, emit);
                }
            });
        }
    }
}

type Point = [f64; 2];
type Line = [f64; 3];

pub(super) fn side([a, b, c]: Line, [x, y]: Point) -> f64 {
    a * x + b * y + c
}

pub(super) fn mix(a: Point, b: Point, t: f64) -> Point {
    [0, 1].map(|k| a[k] + (b[k] - a[k]) * t)
}

/// Intersections along a wall, excluding the endpoints. A courtyard can add radial
/// subdivisions and a mesh can merge coincident cuts before lifting the wall.
pub(super) fn crossings(a: Point, b: Point, lines: &[Line]) -> Vec<f64> {
    lines
        .iter()
        .filter_map(|&line| {
            let (d, e) = (side(line, a), side(line, b));
            (d * e < 0.).then(|| d / (d - e))
        })
        .collect()
}

// At most two sides in each crease direction, plus the original triangle.
// Keep a fallback for extra corners produced by nearly coincident intersections.
#[derive(Default)]
struct Part {
    points: [Point; 16],
    len: usize,
    extra: Vec<Point>,
}

impl Part {
    fn push(&mut self, p: Point) {
        if self.len < self.points.len() {
            self.points[self.len] = p;
        } else {
            if self.extra.is_empty() {
                self.extra.extend_from_slice(&self.points);
            }
            self.extra.push(p);
        }
        self.len += 1;
    }

    fn all(&self) -> &[Point] {
        if self.extra.is_empty() { &self.points[..self.len] } else { &self.extra }
    }
}

/// Screen polygons start at the first vertex. Tile meshes process the closing
/// edge first, so a cut there anchors the triangle fan and preserves its diagonals.
#[derive(Clone, Copy)]
pub(super) enum Space {
    Screen,
    #[cfg(any(feature = "gpu-prototype", test))]
    Tile,
}

impl Space {
    // Preserve the boundary convention of each coordinate system.
    fn beyond(self, distance: f64) -> bool {
        match self {
            Self::Screen => distance >= 1e-9,
            #[cfg(any(feature = "gpu-prototype", test))]
            Self::Tile => distance > 1e-9,
        }
    }

    pub(super) fn split(self, polygon: &[Point], mut lines: &[Line], emit: &mut impl FnMut(&[Point])) {
        let Some(&last) = polygon.last() else { return };
        while let Some((&line, rest)) = lines.split_first() {
            lines = rest;
            let (mut below, mut above) = (false, false);
            for &p in polygon {
                let d = side(line, p);
                below |= self.beyond(-d);
                above |= self.beyond(d);
                if below && above {
                    break;
                }
            }
            if !(below && above) {
                continue;
            }
            let (mut left, mut right) = (Part::default(), Part::default());
            let mut previous = last;
            let mut d = side(line, last);
            let mut closing = None;
            for (i, &p) in polygon.iter().enumerate() {
                let e = side(line, p);
                if d * e < 0. {
                    let cut = mix(previous, p, d / (d - e));
                    if i == 0 && matches!(self, Self::Screen) {
                        closing = Some(cut);
                    } else {
                        left.push(cut);
                        right.push(cut);
                    }
                }
                if e <= 0. {
                    left.push(p);
                }
                if e >= 0. {
                    right.push(p);
                }
                (previous, d) = (p, e);
            }
            if let Some(cut) = closing {
                left.push(cut);
                right.push(cut);
            }
            self.split(left.all(), lines, emit);
            self.split(right.all(), lines, emit);
            return;
        }
        if polygon.len() >= 3 {
            emit(polygon);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_edge_preserves_each_triangle_fan_and_matches_the_wall() {
        let [a, b, c] = [[-2., 0.], [-2., 2.], [2., 0.]];
        let lines = [[1., 0., 0.]];
        let closing = mix(c, a, crossings(c, a, &lines)[0]);
        let other = mix(b, c, crossings(b, c, &lines)[0]);
        assert_eq!(closing, [0., 0.]);
        assert_eq!(other, [0., 1.]);
        assert!(crossings(closing, c, &lines).is_empty());

        let parts = |space: Space| {
            let mut out = Vec::new();
            space.split(&[a, b, c], &lines, &mut |p| out.push(p.to_vec()));
            out
        };
        assert_eq!(parts(Space::Screen), [vec![a, b, other, closing], vec![other, c, closing]]);
        assert_eq!(parts(Space::Tile), [vec![closing, a, b, other], vec![closing, other, c]]);
    }

    #[test]
    fn a_crease_at_the_tolerance_keeps_the_original_boundary_rule() {
        for (space, expected) in [(Space::Screen, 2), (Space::Tile, 1)] {
            let mut count = 0;
            space.split(&[[-1e-9, 0.], [1., 0.], [0., 1.]], &[[1., 0., 0.]], &mut |_| count += 1);
            assert_eq!(count, expected);
        }
    }

    #[test]
    fn large_parts_keep_their_entire_boundary() {
        let ring: Vec<_> = (0..40)
            .map(|i| {
                let a = (i as f64 + 0.5) * std::f64::consts::TAU / 40.;
                [a.cos(), a.sin()]
            })
            .collect();
        let mut sizes = Vec::new();
        Space::Screen.split(&ring, &[[1., 0., 0.]], &mut |part| sizes.push(part.len()));
        assert_eq!(sizes, [22, 22]);
    }
}
