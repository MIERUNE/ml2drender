//! Recognizes polygons whose rings are already the outline of their triangles.

use super::{side, signed_area};

/// Scratch space of [`Self::outline`], reused between polygons.
#[derive(Default)]
pub(in crate::render) struct RingCheck {
    edges: Vec<Edge>,
    /// The points of each ring, and their bounds.
    rings: Vec<(std::ops::Range<usize>, [f64; 4])>,
    /// What `Bounds` holds for each edge, apart for wide comparisons.
    lows: Vec<u64>,
    highs: Vec<u64>,
    /// Runs of edges along a ring, and the bounds around each.
    blocks: Vec<(std::ops::Range<usize>, Bounds)>,
}

#[derive(Clone, Copy)]
struct Edge {
    p: [f64; 2],
    q: [f64; 2],
    /// The edge after it on the ring.
    next: u32,
}

/// Bounds as four 15-bit fields, so that one subtraction compares them all. `low` has the left and top, and
/// the right and bottom counted from the far side. `high` has what those of another edge must not exceed for
/// the bounds to touch, with the bit above each field set.
#[derive(Clone, Copy)]
struct Bounds {
    low: u64,
    high: u64,
}

const TOP: u64 = 0x8000_8000_8000_8000;
const FAR: u32 = 0x7fff;
/// Edges in a block.
const BLOCK: usize = 16;

impl Bounds {
    fn new([l, t, r, b]: [u32; 4]) -> Self {
        let pack = |a, b, c, d| u64::from(a | b << 16) | u64::from(c | d << 16) << 32;
        Self { low: pack(l, t, FAR - r, FAR - b), high: pack(r, b, FAR - l, FAR - t) | TOP }
    }
}

/// Whether bounds with this `low` touch those with this `high`.
fn touch(low: u64, high: u64) -> bool {
    (high - low) & TOP == TOP
}

/// The ends away from a common one lie in the same direction, so that the edges overlap.
fn overlap(v: [f64; 2], a: [f64; 2], b: [f64; 2]) -> bool {
    (side(v, a, b) == 0.0) & ((a[0] - v[0]) * (b[0] - v[0]) + (a[1] - v[1]) * (b[1] - v[1]) > 0.0)
}

/// Whether edges that do not follow each other do more than touch where both end. Their bounds must touch.
#[inline(always)]
fn conflict(edges: &[Edge], i: usize, j: usize) -> bool {
    let (s, o) = (&edges[i], &edges[j]);
    if s.next as usize == j || o.next as usize == i {
        return false; // Compared already.
    }
    if s.q == o.p {
        overlap(s.q, s.p, o.q)
    } else if s.p == o.q {
        overlap(s.p, s.q, o.p)
    } else if s.p == o.p {
        overlap(s.p, s.q, o.q)
    } else if s.q == o.q {
        // Both rings, or both parts of one, pass through this point.
        overlap(s.q, s.p, o.p) || {
            let (v, a, b) = (s.q, s.p, edges[s.next as usize].q);
            let turn = side(v, a, b);
            let between = |x| {
                let (l, r) = (side(v, a, x) > 0.0, side(v, x, b) > 0.0);
                if turn > 0.0 { l && r } else { l || r }
            };
            between(o.p) != between(edges[o.next as usize].q)
        }
    } else {
        side(s.p, s.q, o.p) * side(s.p, s.q, o.q) <= 0.0 && side(o.p, o.q, s.p) * side(o.p, o.q, s.q) <= 0.0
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
        // Bound the pairwise containment work in holes_inside before building edges.
        if points.len() > 1 << 24 || ring_lens.len() > 64 {
            return false;
        }
        // Collect the bounds for packing while validating the coordinates.
        let [mut left, mut top, mut right, mut bottom] = [LIMIT, LIMIT, -LIMIT, -LIMIT];
        for &[x, y] in points {
            if x.trunc() != x || y.trunc() != y || x.abs() >= LIMIT || y.abs() >= LIMIT {
                return false;
            }
            left = left.min(x);
            top = top.min(y);
            right = right.max(x);
            bottom = bottom.max(y);
        }
        self.edges.clear();
        let begin = out.len();
        let mut back = false;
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
                    self.edges.push(Edge { p, q, next: self.edges.len() as u32 + 1 });
                }
            }
            let edges = &mut self.edges[first..];
            let count = edges.len();
            edges[count - 1].next = first as u32;
            // An edge must not go back over the one before.
            back |= edges.array_windows().fold(false, |any, [a, b]| any | overlap(a.q, a.p, b.q));
            back |= overlap(edges[0].p, edges[count - 1].p, edges[0].q);
            start += len;
        }
        // Use exact pair tests only when the packed bounds would also be exact.
        let size = (right - left).max(bottom - top) as u32;
        let ok = !back
            && if ring_lens.len() == 1 && self.edges.len() <= 8 && size <= FAR {
                self.small_ring_separate()
            } else {
                self.separate(left, top, size)
            };
        let ok = ok && self.holes_inside(ring_lens, points);
        if !ok {
            out.truncate(begin);
        }
        ok
    }

    // Non-crossing rings can still be disjoint, inverted or nested. Test an edge
    // midpoint (shared corners are legal) against the other rings. Bound the
    // work for polygons with many holes and fall back to triangulation.
    fn holes_inside(&mut self, lens: &[usize], points: &[[f64; 2]]) -> bool {
        if lens.len() <= 1 {
            return true;
        }
        self.rings.clear();
        let mut start = 0;
        for &len in lens {
            let bounds = points[start..start + len].iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |a, p| {
                [a[0].min(p[0]), a[1].min(p[1]), a[2].max(p[0]), a[3].max(p[1])]
            });
            self.rings.push((start..start + len, bounds));
            start += len;
        }
        for (hole, _) in &self.rings[1..] {
            let a = points[hole.start];
            let Some(&b) = points[hole.clone()].iter().find(|&&p| p != a) else { return false };
            let p = [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
            for (k, (other, [l, t, r, b])) in self.rings.iter().enumerate() {
                if other == hole {
                    continue;
                }
                let mut inside = false;
                if p[0] >= *l && p[0] <= *r && p[1] >= *t && p[1] <= *b {
                    let ring = &points[other.clone()];
                    let mut prev = ring[ring.len() - 1];
                    for &q in ring {
                        if (prev[1] > p[1]) != (q[1] > p[1]) && (side(prev, q, p) > 0.) == (q[1] > prev[1]) {
                            inside = !inside;
                        }
                        prev = q;
                    }
                }
                if inside != (k == 0) {
                    return false;
                }
            }
        }
        true
    }

    /// For a single small ring, compare non-adjacent pairs directly. Skip
    /// the preceding edge and, for the closing edge, the first one too.
    fn small_ring_separate(&self) -> bool {
        for (i, a) in self.edges.iter().enumerate().skip(2) {
            for j in usize::from(a.next == 0)..i - 1 {
                let b = &self.edges[j];
                let apart =
                    |k: usize| a.p[k].max(a.q[k]) < b.p[k].min(b.q[k]) || b.p[k].max(b.q[k]) < a.p[k].min(a.q[k]);
                if !apart(0) && !apart(1) && conflict(&self.edges, i, j) {
                    return false;
                }
            }
        }
        true
    }

    /// Whether no edges conflict that do not follow each other. Edges that do are near each other, so blocks of
    /// them rule out most pairs at once. Gives up if too many are left.
    fn separate(&mut self, left: f64, top: f64, size: u32) -> bool {
        let Self { edges, lows, highs, blocks, .. } = self;
        // Coarser bounds still touch wherever the exact ones do.
        let shift = (size >> 15).checked_ilog2().map_or(0, |n| n + 1);
        lows.clear();
        highs.clear();
        blocks.clear();
        let mut start = 0;
        while start < edges.len() {
            let mut end = start;
            let mut around = [FAR, FAR, 0, 0];
            loop {
                let e = &edges[end];
                let [px, qx] = [e.p[0], e.q[0]].map(|v| (v - left) as i32 as u32 >> shift);
                let [py, qy] = [e.p[1], e.q[1]].map(|v| (v - top) as i32 as u32 >> shift);
                let [l, t, r, b] = [px.min(qx), py.min(qy), px.max(qx), py.max(qy)];
                let bounds = Bounds::new([l, t, r, b]);
                lows.push(bounds.low);
                highs.push(bounds.high);
                around = [around[0].min(l), around[1].min(t), around[2].max(r), around[3].max(b)];
                end += 1;
                // The last edge of a ring goes back to the first.
                if end - start == BLOCK || e.next as usize != end {
                    break;
                }
            }
            blocks.push((start..end, Bounds::new(around)));
            start = end;
        }
        let mut left = 32 * blocks.len() + 1024;
        for (k, (own, around)) in blocks.iter().enumerate() {
            // The one before is compared already.
            for i in own.clone().skip(2) {
                if meets(edges, highs, i, lows[i], own.start..i - 1) {
                    return false;
                }
            }
            for (other, bounds) in &blocks[..k] {
                if !touch(around.low, bounds.high) {
                    continue;
                }
                if left == 0 {
                    return false;
                }
                left -= 1;
                for i in own.clone() {
                    if touch(lows[i], bounds.high) && meets(edges, highs, i, lows[i], other.clone()) {
                        return false;
                    }
                }
            }
        }
        true
    }
}

/// Whether edge `i` conflicts with one of `others`.
fn meets(edges: &[Edge], highs: &[u64], i: usize, low: u64, others: std::ops::Range<usize>) -> bool {
    let near = highs[others.clone()].iter().enumerate().fold(0u32, |a, (k, &h)| a | u32::from(touch(low, h)) << k);
    let mut near = near;
    while near != 0 {
        if conflict(edges, i, others.start + near.trailing_zeros() as usize) {
            return true;
        }
        near &= near - 1;
    }
    false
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
    fn ring_checks_match_all_pairs() {
        let mut state = 0x9e3779b97f4a7c15u64;
        let mut next = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let mut found = [0; 2];
        for i in 0..2600 {
            // A star whose corners now and then leave their place.
            // Include both sides of the cutoff for comparing small rings directly.
            let n = if i < 2000 { 33 + next(100) } else { 4 + next(6) };
            let ring: Vec<[f64; 2]> = (0..n)
                .map(|i| {
                    let i = if next(if n <= 9 { 6 } else { 150 }) == 0 { next(n) } else { i };
                    let (sin, cos) = (i as f64 / n as f64 * std::f64::consts::TAU).sin_cos();
                    let r = (30 + next(100)) as f64;
                    [(r * cos).round(), (r * sin).round()]
                })
                .collect();
            if signed_area(&ring) == 0.0 {
                continue;
            }
            // Also where the packed bounds are coarser than the coordinates.
            for scale in [1.0, 3000.0] {
                let ring: Vec<[f64; 2]> = ring.iter().map(|p| p.map(|v| v * scale)).collect();
                let mut check = RingCheck::default();
                let ok = check.outline(&ring, &[ring.len()], &mut Vec::new());
                let edges = &check.edges;
                let back = edges.iter().any(|e| overlap(e.q, e.p, edges[e.next as usize].q));
                let apart = |a: &Edge, b: &Edge| {
                    (0..2).any(|k| a.p[k].max(a.q[k]) < b.p[k].min(b.q[k]) || b.p[k].max(b.q[k]) < a.p[k].min(a.q[k]))
                };
                let all = |i: usize| (0..i).any(|j| !apart(&edges[i], &edges[j]) && conflict(edges, i, j));
                assert_eq!(ok, !back && !(0..edges.len()).any(all), "{ring:?}");
                found[usize::from(ok)] += 1;
            }
        }
        assert!(found.iter().all(|&n| n > 200), "{found:?}");
    }
}
