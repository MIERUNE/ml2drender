//! Recognizes polygons whose rings are already the outline of their triangles.

use super::{side, signed_area};

/// Scratch space of [`Self::outline`], reused between polygons.
#[derive(Default)]
pub(in crate::render) struct RingCheck {
    edges: Vec<Edge>,
    /// Where each cell of the grid starts in `items`, and one past the end.
    cells: Vec<u32>,
    /// The edges whose bounds overlap each cell.
    items: Vec<u32>,
}

#[derive(Clone, Copy)]
struct Edge {
    p: [f64; 2],
    q: [f64; 2],
    /// [left, top, right, bottom]
    bounds: [f64; 4],
    /// Where the edge after it on the ring ends.
    after: [f64; 2],
}

impl Edge {
    /// Whether the edges do more than touch where both end.
    fn conflicts(&self, o: &Self) -> bool {
        let (s, t) = (&self.bounds, &o.bounds);
        if s[0] > t[2] || t[0] > s[2] || s[1] > t[3] || t[1] > s[3] {
            return false;
        }
        // The ends away from a common one. Opposite directions are no overlap.
        let from = |v: [f64; 2], a: [f64; 2], b: [f64; 2]| {
            side(v, a, b) == 0.0 && (a[0] - v[0]) * (b[0] - v[0]) + (a[1] - v[1]) * (b[1] - v[1]) > 0.0
        };
        if self.q == o.p {
            from(self.q, self.p, o.q)
        } else if self.p == o.q {
            from(self.p, self.q, o.p)
        } else if self.p == o.p {
            from(self.p, self.q, o.q)
        } else if self.q == o.q {
            // Both rings, or both parts of one, pass through this point.
            from(self.q, self.p, o.p) || {
                let (v, a, b) = (self.q, self.p, self.after);
                let turn = side(v, a, b);
                let between = |x| {
                    let (l, r) = (side(v, a, x) > 0.0, side(v, x, b) > 0.0);
                    if turn > 0.0 { l && r } else { l || r }
                };
                between(o.p) != between(o.after)
            }
        } else {
            side(self.p, self.q, o.p) * side(self.p, self.q, o.q) <= 0.0
                && side(o.p, o.q, self.p) * side(o.p, o.q, self.q) <= 0.0
        }
    }
}

impl RingCheck {
    /// Pushes the edges of the rings, the outer one first, if they do not cross or overlap. They may
    /// share corners. The area they wind around is then what the triangles of the polygon cover,
    /// with no need to triangulate it. The coordinates must be small integers, for exact signs.
    pub(in crate::render) fn outline(
        &mut self,
        points: &[[f64; 2]],
        ring_lens: &[usize],
        out: &mut Vec<[u32; 2]>,
    ) -> bool {
        const LIMIT: f64 = (1 << 23) as f64;
        if points.len() > 1 << 24 || !points.iter().flatten().all(|v| v.fract() == 0.0 && v.abs() < LIMIT) {
            return false;
        }
        self.edges.clear();
        let begin = out.len();
        let mut start = 0;
        for (k, &len) in ring_lens.iter().enumerate() {
            let ring = &points[start..start + len];
            let area = signed_area(ring);
            if area == 0.0 {
                out.truncate(begin);
                return false;
            }
            // Holes turn the other way.
            let forward = (area > 0.0) == (k == 0);
            let first = self.edges.len();
            for (i, &p) in ring.iter().enumerate() {
                let j = if i + 1 == len { 0 } else { i + 1 };
                let q = ring[j];
                if p != q {
                    let (a, b) = ((start + i) as u32, (start + j) as u32);
                    out.push(if forward { [a, b] } else { [b, a] });
                    let x = if p[0] < q[0] { [p[0], q[0]] } else { [q[0], p[0]] };
                    let y = if p[1] < q[1] { [p[1], q[1]] } else { [q[1], p[1]] };
                    self.edges.push(Edge { p, q, bounds: [x[0], y[0], x[1], y[1]], after: q });
                }
            }
            let edges = &mut self.edges[first..];
            for i in 0..edges.len() {
                edges[i].after = edges[if i + 1 == edges.len() { 0 } else { i + 1 }].q;
            }
            start += len;
        }
        let ok = if self.edges.len() <= 32 { !any_pair(&self.edges, Edge::conflicts) } else { self.separate() };
        let ok = ok && self.holes_inside(ring_lens, points);
        if !ok {
            out.truncate(begin);
        }
        ok
    }

    // Non-crossing rings can still be disjoint, inverted or nested. Test an edge
    // midpoint (shared corners are legal) against the other rings. Bound the
    // work for polygons with many holes and fall back to triangulation.
    fn holes_inside(&self, lens: &[usize], points: &[[f64; 2]]) -> bool {
        if lens.len() <= 1 {
            return true;
        }
        if lens.len() > 64 {
            return false;
        }
        let mut start = lens[0];
        for &len in &lens[1..] {
            let a = points[start];
            let Some(&b) = points[start..start + len].iter().find(|&&p| p != a) else { return false };
            let p = [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
            let mut other = 0;
            for &n in lens {
                if other != start {
                    let ring = &points[other..other + n];
                    let mut inside = false;
                    let mut prev = ring[n - 1];
                    for &q in ring {
                        if (prev[1] > p[1]) != (q[1] > p[1]) && (side(prev, q, p) > 0.) == (q[1] > prev[1]) {
                            inside = !inside;
                        }
                        prev = q;
                    }
                    if inside != (other == 0) {
                        return false;
                    }
                }
                other += n;
            }
            start += len;
        }
        true
    }

    /// Whether no two edges conflict, comparing those that share a cell of a grid. Gives up if that
    /// would take too long.
    fn separate(&mut self) -> bool {
        let Self { edges, cells, items } = self;
        let [left, top, right, bottom] = edges.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |a, e| {
            let b = &e.bounds;
            [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
        });
        let n = (edges.len() as f64).sqrt().ceil().min(256.0);
        let (sx, sy) = (n / (right - left + 1.0), n / (bottom - top + 1.0));
        let columns = n as usize;
        let cover = |e: &Edge| {
            let [l, t, r, b] = e.bounds;
            let [x0, x1] = [l, r].map(|v| ((v - left) * sx) as u32 as usize);
            let [y0, y1] = [t, b].map(|v| ((v - top) * sy) as u32 as usize);
            (x0..x1 + 1, y0..y1 + 1)
        };
        cells.clear();
        cells.resize(columns * columns + 1, 0);
        let mut total = 0;
        for e in edges.iter() {
            let (xs, ys) = cover(e);
            total += xs.len() * ys.len();
            if total > 16 * edges.len() {
                return false;
            }
            for y in ys {
                cells[y * columns..][xs.clone()].iter_mut().for_each(|c| *c += 1);
            }
        }
        let mut sum = 0;
        for c in cells.iter_mut() {
            sum += *c;
            *c = sum;
        }
        items.clear();
        items.resize(total, 0);
        for (i, e) in edges.iter().enumerate() {
            let (xs, ys) = cover(e);
            for y in ys {
                for c in &mut cells[y * columns..][xs.clone()] {
                    *c -= 1;
                    items[*c as usize] = i as u32;
                }
            }
        }
        !cells.windows(2).any(|w| {
            any_pair(&items[w[0] as usize..w[1] as usize], |&i, &j| edges[i as usize].conflicts(&edges[j as usize]))
        })
    }
}

fn any_pair<T>(items: &[T], test: impl Fn(&T, &T) -> bool) -> bool {
    items.iter().enumerate().any(|(i, a)| items[i + 1..].iter().any(|b| test(a, b)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rings_may_share_corners_but_not_cross() {
        let square = [[0., 0.], [20., 0.], [20., 20.], [0., 20.]];
        let check = |rings: &[&[[f64; 2]]]| {
            let lens: Vec<usize> = rings.iter().map(|r| r.len()).collect();
            let mut out = vec![[7, 7]];
            let ok = RingCheck::default().outline(&rings.concat(), &lens, &mut out);
            assert_eq!(out.len(), if ok { 1 + lens.iter().sum::<usize>() } else { 1 });
            ok
        };
        // A hole inside, on a corner, and two that meet at one.
        assert!(check(&[&square, &[[5., 5.], [9., 5.], [5., 9.]]]));
        assert!(check(&[&square, &[[0., 0.], [9., 5.], [5., 9.]]]));
        assert!(check(&[&square, &[[5., 5.], [9., 9.], [5., 9.]], &[[9., 9.], [15., 9.], [15., 15.]]]));
        // A ring that touches itself at a corner, and one that crosses itself there.
        assert!(check(&[&[[0., 0.], [20., 0.], [10., 10.], [20., 20.], [0., 20.], [10., 10.]]]));
        assert!(!check(&[&[[0., 0.], [20., 0.], [10., 10.], [0., 20.], [20., 20.], [10., 10.], [0., 1.]]]));
        // A hole through a corner of the ring, on one of its edges, and along one.
        assert!(!check(&[&[[0., 0.], [20., 0.], [10., 10.], [0., 20.]], &[[10., 10.], [15., 9.], [5., 9.]]]));
        assert!(!check(&[&square, &[[5., 0.], [9., 5.], [5., 9.]]]));
        assert!(!check(&[&square, &[[0., 0.], [9., 0.], [5., 9.]]]));
        let inner = [[5., 5.], [15., 5.], [15., 15.], [5., 15.]];
        assert!(!check(&[&inner, &square]));
        assert!(!check(&[&square, &[[21., 1.], [22., 2.], [21., 3.]]]));
        assert!(!check(&[&square, &inner, &[[6., 6.], [7., 6.], [6., 7.]]]));
        // No area.
        assert!(!check(&[&square, &[[5., 5.], [9., 9.], [5., 5.]]]));
    }

    #[test]
    fn grid_finds_what_comparing_all_pairs_does() {
        let mut state = 0x9e3779b97f4a7c15u64;
        let mut next = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let mut found = [0; 2];
        for _ in 0..2000 {
            // A star whose corners now and then leave their place.
            let n = 33 + next(100);
            let ring: Vec<[f64; 2]> = (0..n)
                .map(|i| {
                    let i = if next(150) == 0 { next(n) } else { i };
                    let (sin, cos) = (i as f64 / n as f64 * std::f64::consts::TAU).sin_cos();
                    let r = (30 + next(100)) as f64;
                    [(r * cos).round(), (r * sin).round()]
                })
                .collect();
            let mut check = RingCheck::default();
            let ok = check.outline(&ring, &[ring.len()], &mut Vec::new());
            assert_eq!(ok, !any_pair(&check.edges, Edge::conflicts), "{ring:?}");
            found[usize::from(ok)] += 1;
        }
        assert!(found.iter().all(|&n| n > 200), "{found:?}");
    }
}
