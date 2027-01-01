//! Cuts shapes off at the horizon of a globe and next to a tilted camera.

/// A corner of a shape in front of the division by w.
#[derive(Clone, Copy)]
pub(super) struct Corner<const N: usize> {
    pub(super) clip: [f64; 3],
    /// Positive in front of the horizon and in front of the camera. Each grows evenly along a side, while the
    /// smaller of both does not.
    pub(super) inside: [f64; 2],
    /// What grows evenly along a side as well.
    pub(super) vary: [f64; N],
}

impl<const N: usize> Corner<N> {
    pub(super) fn shows(&self) -> bool {
        self.inside.iter().all(|&d| d > 0.0)
    }

    /// Where the way from this corner, which shows, to one that does not ends.
    pub(super) fn last_shown(&self, to: &Self) -> Option<Self> {
        let ends = self.inside.iter().zip(&to.inside).filter(|(_, b)| **b <= 0.0).map(|(a, b)| a / (a - b));
        ends.min_by(f64::total_cmp).map(|k| self.toward(to, k))
    }

    fn toward(&self, to: &Self, k: f64) -> Self {
        let mix = |a: f64, b: f64| a + (b - a) * k;
        Self {
            clip: std::array::from_fn(|i| mix(self.clip[i], to.clip[i])),
            inside: std::array::from_fn(|i| mix(self.inside[i], to.inside[i])),
            vary: std::array::from_fn(|i| mix(self.vary[i], to.vary[i])),
        }
    }
}

/// The triangles of the part of a triangle or convex quad that shows.
pub(super) fn clip<const N: usize>(shape: &[Corner<N>], mut emit: impl FnMut([Corner<N>; 3])) {
    debug_assert!((3..=4).contains(&shape.len()));
    // Each of the two cuts adds a corner at most.
    let mut from = [shape[0]; 6];
    let mut len = shape.len();
    from[..len].copy_from_slice(shape);
    for plane in 0..2 {
        if from[..len].iter().all(|c| c.inside[plane] > 0.0) {
            continue;
        }
        let (before, count) = (from, len);
        len = 0;
        for (i, p) in before[..count].iter().enumerate() {
            let q = &before[(i + 1) % count];
            let (a, b) = (p.inside[plane], q.inside[plane]);
            if a > 0.0 {
                from[len] = *p;
                len += 1;
            }
            if (a > 0.0) != (b > 0.0) {
                from[len] = p.toward(q, a / (a - b));
                len += 1;
            }
        }
        if len < 3 {
            return;
        }
    }
    for i in 2..len {
        emit([from[0], from[i - 1], from[i]]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corner(x: f64, horizon: f64, camera: f64) -> Corner<1> {
        Corner { clip: [x, 0.0, 1.0], inside: [horizon, camera], vary: [x] }
    }

    fn span(shape: &[Corner<1>]) -> [f64; 2] {
        let mut span = [f64::INFINITY, f64::NEG_INFINITY];
        clip(shape, |tri| {
            for c in tri {
                assert_eq!(c.clip[0], c.vary[0]);
                span = [span[0].min(c.vary[0]), span[1].max(c.vary[0])];
            }
        });
        span
    }

    #[test]
    fn cuts_at_each_limit_on_its_own() {
        // Far behind the camera at 0, and barely in front of the horizon all along.
        let shape =
            [corner(0.0, 1e-3, -9.0), corner(10.0, 1e-3, 1.0), corner(10.0, 1e-3, 1.0), corner(0.0, 1e-3, -9.0)];
        assert_eq!(span(&shape), [9.0, 10.0]);
        // Cut at both ends.
        let shape = [corner(0.0, 2.0, -5.0), corner(10.0, -8.0, 5.0), corner(0.0, 2.0, -5.0)];
        assert_eq!(span(&shape), [f64::INFINITY, f64::NEG_INFINITY]);
        let shape = [corner(0.0, 8.0, -5.0), corner(10.0, -2.0, 5.0), corner(0.0, 8.0, -5.0)];
        assert_eq!(span(&shape), [5.0, 8.0]);
        assert_eq!(span(&[corner(0.0, 1.0, 1.0), corner(1.0, 1.0, 1.0), corner(2.0, 1.0, 1.0)]), [0.0, 2.0]);
    }
}
