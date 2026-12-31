//! Roofs in normalized footprint coordinates. Both axes span -1..1, with u
//! across the ridge. The same creases split the roof mesh and the wall tops.
use super::fill::RoofShape;

#[derive(Clone, Copy, Debug)]
pub(super) enum Profile {
    Skillion,
    Gable(f64),
    Gambrel,
    Hip { aspect: f64, end: f64, mansard: bool },
}

const KNEE: f64 = 0.65;
const DROP: f64 = 0.3;

impl Profile {
    pub(super) fn new(shape: RoofShape, half_u: f64, half_v: f64) -> Self {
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
    pub(super) fn creases(self, mut cut: impl FnMut(f64, f64, f64)) {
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
    pub(super) fn surface(self, u: f64, v: f64) -> (f64, [f64; 2]) {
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

/// Parameters along a wall where its roof changes slope. Radial roofs can
/// also sample the inside of courtyards at uniform intervals.
pub(super) fn edge_cuts(out: &mut Vec<f64>, planes: &[[f64; 3]], a: Point, b: Point, strips: usize) {
    out.clear();
    for &plane in planes {
        let (u, v) = (side(plane, a), side(plane, b));
        if u * v < 0. {
            out.push(u / (u - v));
        }
    }
    out.extend((1..strips).map(|i| i as f64 / strips as f64));
    out.sort_unstable_by(f64::total_cmp);
    out.dedup_by(|a, b| (*a - *b).abs() < 1e-10);
}

/// The value of `a * x + b * y + c`.
pub(super) fn side([a, b, c]: [f64; 3], [x, y]: Point) -> f64 {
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
pub(super) fn split(polygon: &[Point], mut lines: &[[f64; 3]], emit: &mut impl FnMut(&[Point])) {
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
