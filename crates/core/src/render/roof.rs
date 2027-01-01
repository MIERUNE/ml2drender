//! Cut convex pieces of a building footprint along roof creases before applying heights.
//! Each renderer supplies its own profile and lifts the resulting corners in its own space.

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
