//! Triangle, convex-quad, polygon-outline and 1px GL line rasterization.

use super::blend::blend_pixel;
use super::mask::Mask;
use super::{Rgba, Target};

/// Visit pixels whose centers are covered by the triangle (top-left fill rule), with
/// barycentric weights.
pub fn for_each_pixel(w: usize, h: usize, p: [[f64; 2]; 3], f: impl FnMut(usize, usize, [f64; 3])) {
    for_each_pixel_in([0, 0, w, h], p, f);
}

/// `for_each_pixel` within `[x0, y0, x1, y1]`.
pub fn for_each_pixel_in(clip: [usize; 4], p: [[f64; 2]; 3], mut f: impl FnMut(usize, usize, [f64; 3])) {
    let Some(setup) = Setup::new(clip, p) else { return };
    setup.runs(|y, x0, x1| {
        let cy = y as f64 + 0.5;
        for x in x0..x1 {
            let cx = x as f64 + 0.5;
            let mut wts = [0.0; 3];
            for (i, (a, dx, dy, _, sign, _)) in setup.edges.iter().enumerate() {
                wts[i] = sign * (dx * (cy - a[1]) - dy * (cx - a[0])) / setup.area;
            }
            if setup.flip {
                wts.swap(1, 2);
            }
            f(x, y, wts);
        }
    });
}

/// `for_each_pixel` by runs: `f(y, x0, x1)` for the covered pixels `x0..x1` of row `y`.
pub fn for_each_run(w: usize, h: usize, p: [[f64; 2]; 3], f: impl FnMut(usize, usize, usize)) {
    for_each_run_in([0, 0, w, h], p, f);
}

/// `for_each_run` within `[x0, y0, x1, y1]`.
pub fn for_each_run_in(clip: [usize; 4], p: [[f64; 2]; 3], f: impl FnMut(usize, usize, usize)) {
    if let Some(setup) = Setup::new(clip, p) {
        setup.runs(f);
    }
}

/// An edge from its lexicographically smaller endpoint: (base, dx, dy, inv_dy, sign, include).
type Edge = ([f64; 2], f64, f64, f64, f64, bool);

/// A positively oriented triangle's (or, with `E = 4`, convex quad's) edge functions and pixel bounds.
pub(in crate::render) struct Setup<const E: usize = 3> {
    edges: [Edge; E],
    /// Each edge's rows: the y range of its ends.
    spans: [[f64; 2]; E],
    area: f64,
    flip: bool,
    x0: i64,
    x1: i64,
    y0: i64,
    y1: i64,
}

/// The first center on or to the right of a non-horizontal edge, clipped
/// to lo..hi. Use the same two products and base point as the edge test.
/// The reciprocal intersection only supplies a guess, checked on both sides in case
/// of rounding or cancellation near a pixel center.
#[inline]
fn edge_cut_inv(lo: i64, hi: i64, x: f64, dy: f64, inv_dy: f64, y_term: f64) -> i64 {
    (cut_at(lo, hi, x, dy, inv_dy, y_term) as i64).clamp(lo, hi)
}

/// Return an integral cut, possibly outside the span. The caller clips it.
/// Only the fallback search needs bounds.
#[inline(always)]
fn cut_at(lo: i64, hi: i64, x: f64, dy: f64, inv_dy: f64, y_term: f64) -> f64 {
    let y_term = if dy < 0.0 { -y_term } else { y_term };
    cut_at_pos(lo, hi, x, dy.abs(), inv_dy, y_term)
}

#[inline(always)]
fn cut_at_pos(lo: i64, hi: i64, x: f64, dy: f64, inv_dy: f64, y_term: f64) -> f64 {
    let hint = (x + y_term * inv_dy - 0.5).ceil();
    // Check both centers before converting the intersection to a pixel index.
    // This avoids converting the clamped index back to f64 for each neighbor.
    if dy * (hint - 0.5 - x) < y_term && !(dy * (hint + 0.5 - x) < y_term) {
        return hint;
    }
    search_cut(lo, hi, x, dy, y_term) as f64
}

#[cold]
fn search_cut(mut lo: i64, mut hi: i64, x: f64, dy: f64, y_term: f64) -> i64 {
    let before = |i: i64| dy * (i as f64 + 0.5 - x) < y_term;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if before(mid) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

/// The first center on or to the right of a non-horizontal edge, clipped to lo..hi.
#[inline]
pub(crate) fn edge_cut(lo: i64, hi: i64, x: f64, dy: f64, y_term: f64) -> i64 {
    edge_cut_inv(lo, hi, x, dy, 1.0 / dy.abs(), y_term)
}

impl Setup {
    #[inline(always)]
    pub(in crate::render) fn new(clip: [usize; 4], p: [[f64; 2]; 3]) -> Option<Setup> {
        let area = (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[1][1] - p[0][1]) * (p[2][0] - p[0][0]);
        if area == 0.0 || !area.is_finite() {
            return None;
        }
        // Normalize to positive orientation.
        let (p, flip) = if area < 0.0 { ([p[0], p[2], p[1]], true) } else { (p, false) };
        let area = area.abs();
        // A finite area means finite corners (an infinite or NaN coordinate makes it infinite or
        // NaN), so plain comparisons give the bounds: `f64::min` and `max` would also test for NaN,
        // which costs more than the comparison in WASM. Ties between zeros of either sign round to
        // the same integer bounds.
        let lo = |a: f64, b: f64| if b < a { b } else { a };
        let hi = |a: f64, b: f64| if b > a { b } else { a };
        let (min_x, max_x) = (lo(lo(p[0][0], p[1][0]), p[2][0]), hi(hi(p[0][0], p[1][0]), p[2][0]));
        let (min_y, max_y) = (lo(lo(p[0][1], p[1][1]), p[2][1]), hi(hi(p[0][1], p[1][1]), p[2][1]));
        let x0 = hi((min_x - 0.5).ceil(), clip[0] as f64) as i64;
        let x1 = ((max_x - 0.5).floor() as i64).min(clip[2] as i64 - 1);
        let y0 = hi((min_y - 0.5).ceil(), clip[1] as f64) as i64;
        let y1 = ((max_y - 0.5).floor() as i64).min(clip[3] as i64 - 1);
        if x0 > x1 || y0 > y1 {
            return None;
        }
        // Edge i is opposite vertex i: from p[(i+1)%3] to p[(i+2)%3]. Each edge is evaluated from
        // its lexicographically smaller endpoint so that a shared edge yields exactly negated
        // values in both triangles (no gaps or double hits from rounding).
        let edge = |i: usize| edge_of(p[(i + 1) % 3], p[(i + 2) % 3]);
        let span = |i: usize| {
            let (a, b) = (p[(i + 1) % 3][1], p[(i + 2) % 3][1]);
            if a < b { [a, b] } else { [b, a] }
        };
        Some(Setup {
            edges: [edge(0), edge(1), edge(2)],
            spans: [span(0), span(1), span(2)],
            area,
            flip,
            x0,
            x1,
            y0,
            y1,
        })
    }
}

/// The edge from `a` to `b` of a positively oriented polygon, as `Setup` tests it.
#[inline(always)]
fn edge_of(a: [f64; 2], b: [f64; 2]) -> Edge {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    // GL's top-left rule applies in y-up window space; in our y-down buffer that
    // includes left edges and *bottom* horizontal edges.
    let include = dy < 0.0 || (dy == 0.0 && dx < 0.0);
    let flip = (b[0], b[1]) < (a[0], a[1]);
    let (base, ddx, ddy) = if flip { (b, -dx, -dy) } else { (a, dx, dy) };
    let inv_dy = if ddy == 0.0 { 0.0 } else { 1.0 / ddy.abs() };
    (base, ddx, ddy, inv_dy, if flip { -1.0 } else { 1.0 }, include)
}

/// Where edge `e` (of a positively oriented triangle) splits row `y`'s pixels `lo..hi`: returns
/// `(cut, inside_right)`, with the triangle's pixels at `cut..hi` if `inside_right`, else at
/// `lo..cut`. The same test as `Setup::runs`, for finite coordinates.
#[inline(always)]
fn edge_split(e: &Edge, y: usize, lo: usize, hi: usize) -> (usize, bool) {
    let &(a, dx, dy, inv_dy, sign, include) = e;
    let y_term = dx * (y as f64 + 0.5 - a[1]);
    if dy == 0.0 {
        let v = sign * y_term;
        return (lo, !(v < 0.0 || (v == 0.0 && !include)));
    }
    (edge_cut_inv(lo as i64, hi as i64, a[0], dy, inv_dy, y_term) as usize, include)
}

impl Setup<4> {
    /// A strictly convex quad with corners `q` in order around it (either way).
    // Keep edge setup inside QuadSetup::new on Wasm. Perspective symbols
    // add a second caller with three varyings, which can otherwise force
    // the two-varying line path to copy the full edge setup per quad.
    #[cfg_attr(target_arch = "wasm32", inline(always))]
    pub(in crate::render) fn quad(clip: [usize; 4], q: [[f64; 2]; 4]) -> Option<Setup<4>> {
        let twice = (0..4).map(|i| q[i][0] * q[(i + 1) % 4][1] - q[(i + 1) % 4][0] * q[i][1]).sum::<f64>();
        if twice == 0.0 || !twice.is_finite() {
            return None;
        }
        let q = if twice < 0.0 { [q[0], q[3], q[2], q[1]] } else { q };
        let lo = |a: f64, b: f64| if b < a { b } else { a };
        let hi = |a: f64, b: f64| if b > a { b } else { a };
        let (min_x, max_x) = (q.iter().fold(q[0][0], |m, p| lo(m, p[0])), q.iter().fold(q[0][0], |m, p| hi(m, p[0])));
        let (min_y, max_y) = (q.iter().fold(q[0][1], |m, p| lo(m, p[1])), q.iter().fold(q[0][1], |m, p| hi(m, p[1])));
        let x0 = hi((min_x - 0.5).ceil(), clip[0] as f64) as i64;
        let x1 = ((max_x - 0.5).floor() as i64).min(clip[2] as i64 - 1);
        let y0 = hi((min_y - 0.5).ceil(), clip[1] as f64) as i64;
        let y1 = ((max_y - 0.5).floor() as i64).min(clip[3] as i64 - 1);
        if x0 > x1 || y0 > y1 {
            return None;
        }
        let edge = |i: usize| edge_of(q[i], q[(i + 1) % 4]);
        let span = |i: usize| {
            let (a, b) = (q[i][1], q[(i + 1) % 4][1]);
            if a < b { [a, b] } else { [b, a] }
        };
        let (edges, spans) = ([edge(0), edge(1), edge(2), edge(3)], [span(0), span(1), span(2), span(3)]);
        Some(Setup { edges, spans, area: 0.0, flip: false, x0, x1, y0, y1 })
    }
}

impl<const E: usize> Setup<E> {
    /// Calls `f(y, x0, x1)` for each run `x0..x1` of covered pixels in row `y`.
    pub(in crate::render) fn runs(&self, mut f: impl FnMut(usize, usize, usize)) {
        #[cfg(simd)]
        if self.x1 - self.x0 < 8 {
            // Row by row, the runs of consecutive pixels inside all three edges, from the left.
            let mut masks = [0u8; narrow::ROWS];
            let mut y = self.y0;
            while y <= self.y1 {
                let n = self.narrow_masks(y, &mut masks);
                for (i, &mask) in masks[..n].iter().enumerate() {
                    let mut inside = mask as u32;
                    while inside != 0 {
                        let start = inside.trailing_zeros();
                        let len = (!(inside >> start)).trailing_zeros();
                        let x = self.x0 as usize + start as usize;
                        f((y + i as i64) as usize, x, x + len as usize);
                        inside &= !(((1u32 << len) - 1) << start);
                    }
                }
                y += n as i64;
            }
            return;
        }
        // Keep the span in integral f64 columns until all edges have clipped it.
        let (x0, x1) = (self.x0 as f64, (self.x1 + 1) as f64);
        'rows: for y in self.y0..=self.y1 {
            let cy = y as f64 + 0.5;
            let (mut row_x0, mut row_x1) = (x0, x1);
            // Both left (inclusive) and right (exclusive) edges cut the row
            // at the first pixel center on or to the right of the edge.
            let mut exact = true;
            for (&(a, dx, dy, inv_dy, sign, include), &[lo, hi]) in self.edges.iter().zip(&self.spans) {
                // A convex polygon's row is bounded by the edges that cross it: the others'
                // lines pass outside it.
                if dy != 0.0 && (cy < lo || cy > hi) {
                    continue;
                }
                let y_term = dx * (cy - a[1]);
                if !y_term.is_finite() || !dy.is_finite() {
                    // Overflow may give NaN in the original edge test.
                    exact = false;
                    continue;
                }
                if dy == 0.0 {
                    let e = sign * y_term;
                    if e < 0.0 || (e == 0.0 && !include) {
                        continue 'rows;
                    }
                    continue;
                }
                let cut = cut_at(self.x0, self.x1 + 1, a[0], dy, inv_dy, y_term);
                if include {
                    if row_x0 < cut {
                        row_x0 = cut;
                    }
                } else if row_x1 > cut {
                    row_x1 = cut;
                }
                if row_x0 >= row_x1 {
                    continue 'rows;
                }
            }
            if exact {
                f(y as usize, row_x0 as usize, row_x1 as usize);
                continue;
            }
            let mut run: Option<i64> = None;
            for x in row_x0 as i64..row_x1 as i64 {
                let cx = x as f64 + 0.5;
                let inside = self.edges.iter().all(|(a, dx, dy, _, sign, include)| {
                    let e = sign * (dx * (cy - a[1]) - dy * (cx - a[0]));
                    !(e < 0.0 || (e == 0.0 && !include))
                });
                match (inside, run) {
                    (true, None) => run = Some(x),
                    (false, Some(r)) => {
                        f(y as usize, r as usize, x as usize);
                        run = None;
                    }
                    _ => {}
                }
            }
            if let Some(r) = run {
                f(y as usize, r as usize, row_x1 as usize);
            }
        }
    }
}

#[cfg(any(test, feature = "cpu-extrusion"))]
impl<const E: usize> Setup<E> {
    /// Banded variant of `runs` for tall convex triangles/quads (such as 3x supersampled roofs):
    /// splits `y0..=y1` at edge endpoints so interior bands evaluate only one left and one right
    /// edge per row without per-row edge loops, span checks, or sign branches.
    pub(in crate::render) fn runs_banded(&self, mut f: impl FnMut(usize, usize, usize)) {
        #[cfg(simd)]
        if self.x1 - self.x0 < 8 {
            self.runs_dyn(&mut f);
            return;
        }
        let (x0, x1) = (self.x0 as f64, (self.x1 + 1) as f64);
        if (E == 3 || E == 4)
            && self.y1 - self.y0 >= 4
            && let Some(bands) = self.compute_bands()
        {
            let ix0 = self.x0;
            let ix1 = self.x1 + 1;
            for b in &bands.items[..bands.len] {
                match *b {
                    Band::Single(y) => self.run_row_dyn(y, x0, x1, &mut f),
                    Band::Pair { start, end, lx, ly, ldx, ldy, linv, rx, ry, rdx, rdy, rinv } => {
                        for y in start..end {
                            let cy = y as f64 + 0.5;
                            let lcut = cut_at_pos(ix0, ix1, lx, ldy, linv, ldx * (cy - ly));
                            let rcut = cut_at_pos(ix0, ix1, rx, rdy, rinv, rdx * (cy - ry));
                            let rx0 = if x0 < lcut { lcut } else { x0 };
                            let rx1 = if x1 > rcut { rcut } else { x1 };
                            if rx0 < rx1 {
                                f(y as usize, rx0 as usize, rx1 as usize);
                            }
                        }
                    }
                }
            }
            return;
        }
        self.runs_dyn(&mut f);
    }

    #[inline(never)]
    pub(in crate::render) fn runs_dyn(&self, f: &mut dyn FnMut(usize, usize, usize)) {
        self.runs(f);
    }

    #[cold]
    #[inline(never)]
    fn run_row_dyn(&self, y: i64, x0: f64, x1: f64, f: &mut dyn FnMut(usize, usize, usize)) {
        let cy = y as f64 + 0.5;
        let (mut row_x0, mut row_x1) = (x0, x1);
        let mut exact = true;
        for (&(a, dx, dy, inv_dy, sign, include), &[lo, hi]) in self.edges.iter().zip(&self.spans) {
            if dy != 0.0 && (cy < lo || cy > hi) {
                continue;
            }
            let y_term = dx * (cy - a[1]);
            if !y_term.is_finite() || !dy.is_finite() {
                exact = false;
                continue;
            }
            if dy == 0.0 {
                let e = sign * y_term;
                if e < 0.0 || (e == 0.0 && !include) {
                    return;
                }
                continue;
            }
            let cut = cut_at(self.x0, self.x1 + 1, a[0], dy, inv_dy, y_term);
            if include {
                if row_x0 < cut {
                    row_x0 = cut;
                }
            } else if row_x1 > cut {
                row_x1 = cut;
            }
            if row_x0 >= row_x1 {
                return;
            }
        }
        if exact {
            f(y as usize, row_x0 as usize, row_x1 as usize);
            return;
        }
        let mut run: Option<i64> = None;
        for x in row_x0 as i64..row_x1 as i64 {
            let cx = x as f64 + 0.5;
            let inside = self.edges.iter().all(|(a, dx, dy, _, sign, include)| {
                let e = sign * (dx * (cy - a[1]) - dy * (cx - a[0]));
                !(e < 0.0 || (e == 0.0 && !include))
            });
            match (inside, run) {
                (true, None) => run = Some(x),
                (false, Some(r)) => {
                    f(y as usize, r as usize, x as usize);
                    run = None;
                }
                _ => {}
            }
        }
        if let Some(r) = run {
            f(y as usize, r as usize, row_x1 as usize);
        }
    }

    #[inline(never)]
    fn compute_bands(&self) -> Option<Bands> {
        if !self.edges.iter().all(|e| e.1.is_finite() && e.2.is_finite()) {
            return None;
        }
        let mut y_lo = self.y0;
        let mut y_hi = self.y1;
        for &(a, dx, dy, _, sign, include) in &self.edges {
            if dy == 0.0 {
                let e_lo = sign * (dx * (y_lo as f64 + 0.5 - a[1]));
                if !e_lo.is_finite() {
                    return None;
                }
                if e_lo < 0.0 || (e_lo == 0.0 && !include) {
                    y_lo += 1;
                    if y_lo > y_hi {
                        return Some(Bands::empty());
                    }
                    let e_next = sign * (dx * (y_lo as f64 + 0.5 - a[1]));
                    if e_next < 0.0 || (e_next == 0.0 && !include) {
                        return Some(Bands::empty());
                    }
                }
                let e_hi = sign * (dx * (y_hi as f64 + 0.5 - a[1]));
                if !e_hi.is_finite() {
                    return None;
                }
                if e_hi < 0.0 || (e_hi == 0.0 && !include) {
                    y_hi -= 1;
                    if y_lo > y_hi {
                        return Some(Bands::empty());
                    }
                    let e_prev = sign * (dx * (y_hi as f64 + 0.5 - a[1]));
                    if e_prev < 0.0 || (e_prev == 0.0 && !include) {
                        return Some(Bands::empty());
                    }
                }
            }
        }

        let cy_lo = y_lo as f64 + 0.5;
        let cy_hi = y_hi as f64 + 0.5;
        let mut splits = [0.0f64; 4];
        let mut n_splits = 0usize;
        for (&(_, _, dy, _, _, _), &[lo, hi]) in self.edges.iter().zip(&self.spans) {
            if dy == 0.0 {
                continue;
            }
            for vy in [lo, hi] {
                if vy >= cy_lo && vy <= cy_hi && !splits[..n_splits].contains(&vy) {
                    splits[n_splits] = vy;
                    n_splits += 1;
                }
            }
        }
        for i in 1..n_splits {
            let v = splits[i];
            let mut j = i;
            while j > 0 && splits[j - 1] > v {
                splits[j] = splits[j - 1];
                j -= 1;
            }
            splits[j] = v;
        }

        let make_pair = |start: i64, end: i64| -> Option<Band> {
            let mid_cy = start as f64 + 0.5;
            let mut left: Option<Edge> = None;
            let mut right: Option<Edge> = None;
            for (&e, &[lo, hi]) in self.edges.iter().zip(&self.spans) {
                if e.2 == 0.0 || mid_cy < lo || mid_cy > hi {
                    continue;
                }
                if e.5 {
                    if left.is_some() {
                        return None;
                    }
                    left = Some(e);
                } else {
                    if right.is_some() {
                        return None;
                    }
                    right = Some(e);
                }
            }
            let (l, r) = (left?, right?);
            let (lx, ly, ldx, ldy, linv) =
                if l.2 < 0.0 { (l.0[0], l.0[1], -l.1, -l.2, l.3) } else { (l.0[0], l.0[1], l.1, l.2, l.3) };
            let (rx, ry, rdx, rdy, rinv) =
                if r.2 < 0.0 { (r.0[0], r.0[1], -r.1, -r.2, r.3) } else { (r.0[0], r.0[1], r.1, r.2, r.3) };
            let cy0 = start as f64 + 0.5;
            let cy1 = (end - 1) as f64 + 0.5;
            if !(ldx * (cy0 - ly)).is_finite()
                || !(ldx * (cy1 - ly)).is_finite()
                || !(rdx * (cy0 - ry)).is_finite()
                || !(rdx * (cy1 - ry)).is_finite()
            {
                return None;
            }
            Some(Band::Pair { start, end, lx, ly, ldx, ldy, linv, rx, ry, rdx, rdy, rinv })
        };

        let mut out = Bands::empty();
        let mut cur = y_lo;
        let end_all = y_hi + 1;
        for &sy in &splits[..n_splits] {
            let band_end = ((sy - 0.5).ceil() as i64).clamp(cur, end_all);
            if cur < band_end {
                if !out.push(make_pair(cur, band_end)?) {
                    return None;
                }
                cur = band_end;
            }
            if cur < end_all && cur as f64 + 0.5 == sy {
                if !out.push(Band::Single(cur)) {
                    return None;
                }
                cur += 1;
            }
        }
        if cur < end_all && !out.push(make_pair(cur, end_all)?) {
            return None;
        }
        Some(out)
    }
}

#[cfg(any(test, feature = "cpu-extrusion"))]
#[derive(Clone, Copy)]
enum Band {
    Single(i64),
    Pair {
        start: i64,
        end: i64,
        lx: f64,
        ly: f64,
        ldx: f64,
        ldy: f64,
        linv: f64,
        rx: f64,
        ry: f64,
        rdx: f64,
        rdy: f64,
        rinv: f64,
    },
}

#[cfg(any(test, feature = "cpu-extrusion"))]
struct Bands {
    items: [Band; 9],
    len: usize,
}

#[cfg(any(test, feature = "cpu-extrusion"))]
impl Bands {
    fn empty() -> Self {
        Self { items: [Band::Single(0); 9], len: 0 }
    }

    fn push(&mut self, b: Band) -> bool {
        if self.len >= self.items.len() {
            return false;
        }
        self.items[self.len] = b;
        self.len += 1;
        true
    }
}

/// Row-by-row coverage of a whole polygon from the outline of its triangles.
#[derive(Default)]
pub struct Scan {
    edges: Vec<ScanEdge>,
    /// Pixel column in the high bits, positive winding in the low bit.
    cuts: Vec<u32>,
    /// Collapsed `(x0, x1, count)` spans reused across every row of a vertical-edge band.
    fixed_runs: Vec<(u32, u32, u32)>,
}

const SCAN_LIMIT: f64 = (1 << 20) as f64;

/// An active edge, sorted by its first row. The sign of the original
/// vertical delta also gives the winding, even after choosing the base.
struct ScanEdge {
    first: i32,
    end: i32,
    base: [f64; 2],
    dx: f64,
    dy: f64,
    inv_dy: f64,
}

impl ScanEdge {
    /// Rows first..end, with the same base point as Setup. Orient dx
    /// toward increasing y once so each row can use cut_at_pos directly.
    #[inline]
    fn new(a: [f64; 2], b: [f64; 2], first: i32, end: i32) -> Self {
        let base = if (b[0], b[1]) < (a[0], a[1]) { b } else { a };
        let dy = b[1] - a[1];
        let dx = if dy < 0.0 { a[0] - b[0] } else { b[0] - a[0] };
        Self { first, end, base, dx, dy, inv_dy: 1.0 / dy.abs() }
    }

    #[inline]
    fn left(&self) -> bool {
        self.dy < 0.0
    }

    #[inline]
    fn cut(&self, lo: i32, hi: i32, cy: f64) -> i32 {
        let term = self.dx * (cy - self.base[1]);
        let x = cut_at_pos(lo as i64, hi as i64, self.base[0], self.dy.abs(), self.inv_dy, term);
        (x as i32).clamp(lo, hi)
    }
}

/// At integer zoom a Mercator tile often has a common subpixel translation
/// from the latitude round trip. Even a vertex almost on a pixel center is
/// safe when both products in every triangle edge test are exact.
///
/// Coordinates below 2^20 with at most 32 fractional bits subtract exactly.
/// On a translated 1/16-pixel grid each edge delta has at most 4 fractional
/// bits. Its product with a center offset inside the polygon bounds thus has
/// at most 36 fractional bits and magnitude at most width * height. Keep it
/// within the 53 bits of an f64 significand. Never snap a vertex to the grid.
fn exact_edge_products(points: &[[f64; 2]]) -> bool {
    const SCALE: f64 = (1u64 << 32) as f64;
    const GRID: f64 = 16.0; // 8192 tile units per 512 pixels
    const MAX_AREA: f64 = (1u64 << f64::MANTISSA_DIGITS) as f64 / (SCALE * GRID);
    let [x0, y0] = points[0];
    let (mut left, mut right, mut top, mut bottom) = (x0, x0, y0, y0);
    let fits = |v: f64, origin: f64| {
        v.abs() < SCAN_LIMIT && (v * SCALE).fract() == 0.0 && ((v - origin) * GRID).fract() == 0.0
    };
    for &[x, y] in points {
        if !fits(x, x0) || !fits(y, y0) {
            return false;
        }
        left = left.min(x);
        right = right.max(x);
        top = top.min(y);
        bottom = bottom.max(y);
    }
    (right - left) * (bottom - top) <= MAX_AREA
}

impl Scan {
    // A directed quad whose opposite vertices are top and bottom is two
    // monotone chains. Each chain changes edge at most once. Keep the same
    // pixel-center tests as the general sweep, even when the chains cross.
    #[inline]
    fn quad(
        [lo, top, hi, bottom]: [i32; 4],
        p: &[[f64; 2]],
        outline: &[[u32; 2]],
        f: &mut impl FnMut(usize, usize, usize, usize),
    ) -> bool {
        let [a, b, c, d, ..] = p else { return false };
        // convex_ring_outline emits either orientation in vertex order.
        let (b, d) = match outline {
            [[0, 1], [1, 2], [2, 3], [3, 0]] => (b, d),
            [[1, 0], [2, 1], [3, 2], [0, 3]] => (d, b),
            _ => return false,
        };
        // Rotate the directed cycle so that a and c bound both middle vertices in y.
        let (a, b, c, d) = if a[1] <= c[1] { (a, b, c, d) } else { (c, d, a, b) };
        let (a, b, c, d) = if b[1] <= a[1] && d[1] >= c[1] {
            (b, c, d, a)
        } else if d[1] <= a[1] && b[1] >= c[1] {
            (d, a, b, c)
        } else if (a[1]..=c[1]).contains(&b[1]) && (a[1]..=c[1]).contains(&d[1]) {
            (a, b, c, d)
        } else {
            return false;
        };
        let row = |p: &[f64; 2]| ((p[1] - 0.5).floor() as i32 + 1).max(top).min(bottom);
        let mut y = row(a);
        let end = row(c);
        if y >= end {
            return true;
        }
        let (r, l) = (row(b), row(d));
        let mut left = ScanEdge::new(*d, *a, y, l);
        let mut right = ScanEdge::new(*a, *b, y, r);
        loop {
            if y == l {
                left = ScanEdge::new(*c, *d, l, end);
            }
            if y == r {
                right = ScanEdge::new(*b, *c, r, end);
            }
            let stop = left.end.min(right.end);
            while y < stop {
                let cy = y as f64 + 0.5;
                let x0 = left.cut(lo, hi, cy);
                let x1 = right.cut(lo, hi, cy);
                if x0 < x1 {
                    f(y as usize, x0 as usize, x1 as usize, 1);
                }
                y += 1;
            }
            if y == end {
                return true;
            }
        }
    }

    fn check_points(p: &[[f64; 2]]) -> bool {
        const NEAR: f64 = 1e-6;
        for q in p {
            // Not NaN either.
            if !(q[0].abs() < SCAN_LIMIT && q[1].abs() < SCAN_LIMIT) {
                return false;
            }
            let (dx, dy) = ((q[0] - q[0].floor() - 0.5).abs(), (q[1] - q[1].floor() - 0.5).abs());
            if dx < NEAR && dy < NEAR && (dx != 0.0 || dy != 0.0) {
                return exact_edge_products(p);
            }
        }
        true
    }

    fn build_edges(&mut self, top: i32, bottom: i32, p: &[[f64; 2]], outline: &[[u32; 2]]) {
        self.edges.clear();
        for &[i, j] in outline {
            let (a, b) = (p[i as usize], p[j as usize]);
            if a[1] == b[1] {
                continue;
            }
            let (min_y, max_y) = if b[1] > a[1] { (a[1], b[1]) } else { (b[1], a[1]) };
            // Rows whose center is below the upper end and not below the lower one: a center
            // level with a corner belongs to what is above it (bottom edges are included).
            let y0 = ((min_y - 0.5).floor() as i32 + 1).max(top);
            let y1 = ((max_y - 0.5).floor() as i32 + 1).min(bottom);
            if y0 < y1 {
                self.edges.push(ScanEdge::new(a, b, y0, y1));
            }
        }
        self.edges.sort_unstable_by_key(|e| e.first);
    }

    fn sort_cuts(&mut self, active_range: std::ops::Range<usize>, lo: i32, hi: i32, cy: f64) {
        let active = &self.edges[active_range];
        self.cuts.clear();
        self.cuts.extend(active.iter().map(|e| (e.cut(lo, hi, cy) as u32) << 1 | u32::from(e.left())));
        self.cuts.sort_unstable();
    }

    fn build_fixed_runs(&mut self, active_range: std::ops::Range<usize>, lo: i32, hi: i32, cy: f64) {
        self.sort_cuts(active_range, lo, hi, cy);
        self.fixed_runs.clear();
        let (mut inside, mut previous) = (0i32, lo as usize);
        let mut cuts = self.cuts.as_slice();
        while let Some((&cut, rest)) = cuts.split_first() {
            let x = cut >> 1;
            let winding = |c: u32| if c & 1 == 0 { -1 } else { 1 };
            let mut w = winding(cut);
            cuts = rest;
            while let Some((&next, rest)) = cuts.split_first() {
                if next >> 1 != x {
                    break;
                }
                w += winding(next);
                cuts = rest;
            }
            if w == 0 {
                continue;
            }
            let x = x as usize;
            if inside > 0 && x > previous {
                self.fixed_runs.push((previous as u32, x as u32, inside as u32));
            }
            inside += w;
            previous = x;
        }
    }

    /// Calls `f(y, x0, x1, count)` for the pixels of each row that the triangles behind `outline` cover:
    /// `Setup::runs` of each of them, with the number of covering triangles. `outline` is
    /// `triangle_outline` of triangles with corners `p`, which wind around their interior
    /// clockwise on screen (y down). No view mirrors the map.
    ///
    /// The outline's edges are tested like the triangles' own (`edge_cut`), and the edges they
    /// share decide nothing: the two triangles of one get exactly negated values. A triangle
    /// also tests the lines of its edges beyond their ends, which only matters, through rounding,
    /// for a pixel center next to a corner. Returns false, having called nothing, if a corner is
    /// that close to a center without an exact edge test, or too far away for this bound on the
    /// rounding to hold. The caller then draws the triangles.
    pub fn runs(
        &mut self,
        clip: [usize; 4],
        p: &[[f64; 2]],
        outline: &[[u32; 2]],
        mut f: impl FnMut(usize, usize, usize, usize),
    ) -> bool {
        if !Self::check_points(p) {
            return false;
        }
        // All vertices are inside SCAN_LIMIT. Clip before narrowing so
        // even a larger viewport fits in signed 32-bit row and cut indices.
        let clip = clip.map(|v| v.min(SCAN_LIMIT as usize) as i32);
        let [lo, top, hi, bottom] = clip;
        if lo >= hi || top >= bottom || (outline.len() == 4 && Self::quad(clip, p, outline, &mut f)) {
            return true;
        }
        self.build_edges(top, bottom, p, outline);
        // In the sorted buffer, edges before first have expired and those
        // from next onwards have yet to start. Group all active edges in between.
        let (mut first, mut next) = (0, 0);
        let Some(mut y) = self.edges.first().map(|e| e.first) else { return true };
        loop {
            let mut end = i32::MAX;
            let previous_active = first..next;
            for i in previous_active {
                if self.edges[i].end <= y {
                    self.edges.swap(first, i);
                    first += 1;
                } else {
                    end = end.min(self.edges[i].end);
                }
            }
            if first == next {
                let Some(edge) = self.edges.get(next) else { return true };
                y = edge.first;
            }
            while next < self.edges.len() && self.edges[next].first <= y {
                end = end.min(self.edges[next].end);
                next += 1;
            }
            // The set stays fixed until an edge starts or ends. Its cuts
            // can still change order on every row.
            if let Some(edge) = self.edges.get(next) {
                end = end.min(edge.first);
            }
            let active = &self.edges[first..next];
            // A pair of opposite edges bounds at most one run, even if they cross.
            if let [a, b] = active
                && a.left() != b.left()
            {
                let (left, right) = if a.left() { (a, b) } else { (b, a) };
                while y < end {
                    let cy = y as f64 + 0.5;
                    let x0 = left.cut(lo, hi, cy);
                    let x1 = right.cut(lo, hi, cy);
                    if x0 < x1 {
                        f(y as usize, x0 as usize, x1 as usize, 1);
                    }
                    y += 1;
                }
                continue;
            }
            // Vertical edges keep the same cuts until the active set changes.
            // A hole opening or closing starts a new band and forces a fresh sort.
            let fixed = end - y > 1 && active.iter().all(|e| e.dx == 0.0);
            if fixed {
                self.build_fixed_runs(first..next, lo, hi, y as f64 + 0.5);
                while y < end {
                    let yu = y as usize;
                    for &(x0, x1, count) in &self.fixed_runs {
                        f(yu, x0 as usize, x1 as usize, count as usize);
                    }
                    y += 1;
                }
                continue;
            }
            while y < end {
                self.sort_cuts(first..next, lo, hi, y as f64 + 0.5);
                // Inside while more left edges than right ones lie to the left. Cuts that rounding
                // put in the wrong order leave a negative count, which covers nothing, as the
                // empty run of the triangle between them.
                let (mut inside, mut previous) = (0, lo as usize);
                // All triangles were oriented alike before cancelling shared edges.
                // The positive winding is the number of draws for a translucent fill.
                let mut cuts = self.cuts.as_slice();
                while let Some((&cut, rest)) = cuts.split_first() {
                    let x = cut >> 1;
                    let winding = |c: u32| if c & 1 == 0 { -1 } else { 1 };
                    let mut w = winding(cut);
                    cuts = rest;
                    // Coincident opposite edges do not interrupt the run.
                    while let Some((&next, rest)) = cuts.split_first() {
                        if next >> 1 != x {
                            break;
                        }
                        w += winding(next);
                        cuts = rest;
                    }
                    if w == 0 {
                        continue;
                    }
                    let x = x as usize;
                    if inside > 0 && x > previous {
                        f(y as usize, previous, x, inside as usize);
                    }
                    inside += w;
                    previous = x;
                }
                y += 1;
            }
        }
    }
}

/// `Setup::runs` of triangles up to 8 pixels wide, a pair of pixels at a time.
#[cfg(simd)]
mod narrow {
    use super::Setup;

    /// Rows per `Setup::narrow_masks` call.
    pub(super) const ROWS: usize = 32;

    impl<const E: usize> Setup<E> {
        /// For a triangle up to 8 pixels wide (most line segments and many fill triangles), the
        /// pixels of rows `y..` inside all three edges: bit `k` of `masks[i]` for pixel `x0 + k` of row
        /// `y + i`. Returns the number of rows written (up to `ROWS`). Outside the closure of
        /// `runs`, so that there is one copy of it.
        #[inline(never)]
        pub(super) fn narrow_masks(&self, y: i64, masks: &mut [u8; ROWS]) -> usize {
            let n = ((self.y1 - y + 1) as usize).min(ROWS);
            let masks = &mut masks[..n];
            cfg_select! {
                target_arch = "wasm32" => self.narrow_rows(fearless_simd::WasmSimd128::assume_supported(), y, masks),
                target_arch = "aarch64" => {
                    self.narrow_rows(fearless_simd::Level::baseline().as_neon().unwrap(), y, masks)
                }
                target_arch = "x86_64" => fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
                    self.narrow_rows(simd, y, masks)),
            }
        }

        #[inline(always)]
        fn narrow_rows(&self, simd: impl fearless_simd::Simd, y: i64, masks: &mut [u8]) -> usize {
            match self.x1 - self.x0 {
                0..4 => self.pair_masks::<_, 2>(simd, y, masks),
                _ => self.pair_masks::<_, 4>(simd, y, masks),
            }
        }

        /// `narrow_masks` for a triangle at most `2 P` pixels wide: each row's pixels are tested two at
        /// a time against the edge values `sign (dx (cy - a.y) - dy (cx - a.x))` of `runs`, rounded the
        /// same way. `dy (cx - a.x)` does not depend on the row and is computed once.
        #[inline(always)]
        fn pair_masks<S: fearless_simd::Simd, const P: usize>(&self, simd: S, y: i64, masks: &mut [u8]) -> usize {
            use fearless_simd::f64x2;
            use fearless_simd::prelude::*;
            let x0 = self.x0 as usize;
            let zero = f64x2::splat(simd, 0.0);
            // Pixel centers x + 0.5 of the pairs (x0, x0 + 1), (x0 + 2, x0 + 3), ...
            let centers: [f64x2<S>; P] = std::array::from_fn(|k| {
                f64x2::simd_from(simd, [(x0 + 2 * k) as f64 + 0.5, (x0 + 2 * k + 1) as f64 + 0.5])
            });
            // `sign (row - term)` as `sign row - sign term`: negating is exact, so the edge values
            // are the same (up to the sign of a zero, which the tests below ignore).
            let terms: [[f64x2<S>; P]; E] = self.edges.map(|(a, _, dy, _, sign, _)| {
                let (ax, dy, sign) = (f64x2::splat(simd, a[0]), f64x2::splat(simd, dy), f64x2::splat(simd, sign));
                centers.map(|cx| sign * (dy * (cx - ax)))
            });
            let row_mask = (1u32 << (self.x1 - self.x0 + 1)) - 1;
            for (i, mask) in masks.iter_mut().enumerate() {
                let cy = (y + i as i64) as f64 + 0.5;
                // Lane j of pair k: pixel x0 + 2k + j is outside an edge.
                let mut outside = [simd.splat_mask64x2(false); P];
                for (&(a, dx, _, _, sign, include), terms) in self.edges.iter().zip(&terms) {
                    let row = f64x2::splat(simd, sign * (dx * (cy - a[1])));
                    for (out, &term) in outside.iter_mut().zip(terms) {
                        let e = row - term;
                        // `e < 0 || (e == 0 && !include)`, false for NaN as there.
                        *out |= if include { e.simd_lt(zero) } else { e.simd_le(zero) };
                    }
                }
                let bits = outside.iter().enumerate().fold(0, |m, (k, out)| m | (out.to_bitmask() as u32) << (2 * k));
                *mask = (!bits & row_mask) as u8;
            }
            masks.len()
        }
    }
}

/// Rasterize a triangle with `N` varyings; `shade` returns the premultiplied fragment color.
/// Varyings are interpolated as screen-space planes (exact for the affine, unpitched camera up
/// to rounding).
pub fn triangle<const N: usize>(
    t: &mut Target,
    mask: Option<&Mask>,
    p: [[f64; 2]; 3],
    v: [[f32; N]; 3],
    shade: &mut impl FnMut(&[f32; N]) -> Option<Rgba>,
) {
    triangle_with_blend(t, mask, p, v, shade, Target::blend);
}

pub(crate) fn triangle_with_blend<const N: usize>(
    t: &mut Target,
    mask: Option<&Mask>,
    p: [[f64; 2]; 3],
    v: [[f32; N]; 3],
    shade: &mut impl FnMut(&[f32; N]) -> Option<Rgba>,
    mut blend: impl FnMut(&mut Target, usize, Rgba),
) {
    let w = t.w;
    let Some((setup, gx, gy)) = triangle_setup(t.clip, p, v) else { return };
    setup.runs(|y, x0, x1| {
        let dy = y as f64 + 0.5 - p[0][1];
        let row: [f64; N] = std::array::from_fn(|k| v[0][k] as f64 + gy[k] * dy);
        for x in x0..x1 {
            if mask.is_some_and(|m| !m.get(x, y)) || !t.visible(y * w + x) {
                continue;
            }
            let dx = x as f64 + 0.5 - p[0][0];
            let vary: [f32; N] = std::array::from_fn(|k| (row[k] + gx[k] * dx) as f32);
            if let Some(c) = shade(&vary) {
                blend(t, y * w + x, c);
            }
        }
    });
}

/// A triangle's coverage within `clip` and its varyings' screen gradients:
/// v(x, y) = v0 + gx (x - p0x) + gy (y - p0y).
pub(in crate::render) fn triangle_setup<const N: usize>(
    clip: [usize; 4],
    p: [[f64; 2]; 3],
    v: [[f32; N]; 3],
) -> Option<(Setup, [f64; N], [f64; N])> {
    let setup = Setup::new(clip, p)?;
    let (gx, gy) = gradients(p, v);
    Some((setup, gx, gy))
}

#[inline(always)]
fn gradients<const N: usize>(p: [[f64; 2]; 3], v: [[f32; N]; 3]) -> ([f64; N], [f64; N]) {
    let (e1, e2) = ([p[1][0] - p[0][0], p[1][1] - p[0][1]], [p[2][0] - p[0][0], p[2][1] - p[0][1]]);
    let det = e1[0] * e2[1] - e1[1] * e2[0];
    let mut gx = [0f64; N];
    let mut gy = [0f64; N];
    for k in 0..N {
        let (d1, d2) = ((v[1][k] - v[0][k]) as f64, (v[2][k] - v[0][k]) as f64);
        gx[k] = (d1 * e2[1] - d2 * e1[1]) / det;
        gy[k] = (d2 * e1[0] - d1 * e2[0]) / det;
    }
    (gx, gy)
}

/// The corners, in order around it, of the strictly convex quad that triangles `a` and `b` make
/// if they share an edge: `a`'s other corner, a shared one, `b`'s other corner, the other shared one.
pub fn convex_quad(a: [usize; 3], b: [usize; 3], screen: &[[f64; 2]]) -> Option<[[f64; 2]; 4]> {
    let o = *a.iter().find(|i| !b.contains(i))?;
    let n = *b.iter().find(|i| !a.contains(i))?;
    let mut shared = a.iter().filter(|i| b.contains(i));
    let (s1, s2) = (*shared.next()?, *shared.next()?);
    let q = [screen[o], screen[s1], screen[n], screen[s2]];
    let cross = |p: [f64; 2], a: [f64; 2], b: [f64; 2]| (a[0] - p[0]) * (b[1] - p[1]) - (a[1] - p[1]) * (b[0] - p[0]);
    // `o` and `n` strictly on either side of the shared edge, and its ends on either side of `o`–`n`.
    let (c0, c2) = (cross(q[1], q[3], q[0]), cross(q[1], q[3], q[2]));
    let (c1, c3) = (cross(q[0], q[2], q[1]), cross(q[0], q[2], q[3]));
    let ok = |a: f64, b: f64| a.is_finite() && b.is_finite() && (a > 0.0 && b < 0.0 || a < 0.0 && b > 0.0);
    (ok(c0, c2) && ok(c1, c3) && q.iter().all(|p| p[0].abs() < 1e9 && p[1].abs() < 1e9)).then_some(q)
}

/// One triangle's varyings along a row: `row + gx (x + 0.5 - p0x)`, as in `triangle`.
#[derive(Clone, Copy)]
pub(in crate::render) struct RowPlane<const N: usize> {
    pub row: [f64; N],
    pub gx: [f64; N],
    pub p0x: f64,
}

/// Two triangles that share an edge and make up a strictly convex quad, walked as one: each
/// pixel is covered once, and takes the varyings of the triangle that would have drawn it.
pub(in crate::render) struct QuadSetup<const N: usize> {
    pub setup: Setup<4>,
    /// Per triangle: first corner, its varyings, and the varyings' gradients.
    planes: [([f64; 2], [f32; N], [f64; N], [f64; N]); 2],
    /// The shared edge as the first triangle tests it.
    diag: Edge,
    /// The triangles' planes agree (a parallelogram, as most straight line segments are): the
    /// first one's is used throughout.
    one_plane: bool,
}

impl<const N: usize> QuadSetup<N> {
    /// Triangles `a` (with corner `q[0]`) and `b` (with `q[2]`) sharing edge `q[1]`–`q[3]`.
    #[inline]
    pub(in crate::render) fn new(
        clip: [usize; 4],
        q: [[f64; 2]; 4],
        a: ([[f64; 2]; 3], [[f32; N]; 3]),
        b: ([[f64; 2]; 3], [[f32; N]; 3]),
    ) -> Option<Self> {
        let setup = Setup::quad(clip, q)?;
        let plane = |(p, v): ([[f64; 2]; 3], [[f32; N]; 3])| {
            let (gx, gy) = gradients(p, v);
            (p[0], v[0], gx, gy)
        };
        let planes = [plane(a), plane(b)];
        let at = |g: &([f64; 2], [f32; N], [f64; N], [f64; N]), k: usize| {
            g.1[k] as f64 + g.2[k] * (q[1][0] - g.0[0]) + g.3[k] * (q[1][1] - g.0[1])
        };
        let [ga, gb] = &planes;
        let one_plane = (0..N).all(|k| {
            (ga.2[k] - gb.2[k]).abs() < 1e-9 && (ga.3[k] - gb.3[k]).abs() < 1e-9 && (at(ga, k) - at(gb, k)).abs() < 1e-7
        });
        // `a` is positively oriented with its shared edge from q[1] to q[3] if q[0] is to the left of it.
        let cross = (q[3][0] - q[1][0]) * (q[0][1] - q[1][1]) - (q[3][1] - q[1][1]) * (q[0][0] - q[1][0]);
        let diag = if cross > 0.0 { edge_of(q[1], q[3]) } else { edge_of(q[3], q[1]) };
        Some(QuadSetup { setup, planes, diag, one_plane })
    }

    /// Row `y`'s covered pixels `x0..x1`: those before the returned cut take the first plane,
    /// the rest the second.
    #[inline(always)]
    pub(in crate::render) fn row(&self, y: usize, x0: usize, x1: usize) -> (usize, RowPlane<N>, RowPlane<N>) {
        let row = |i: usize| {
            let (p0, v0, gx, gy) = &self.planes[i];
            let dy = y as f64 + 0.5 - p0[1];
            RowPlane { row: std::array::from_fn(|k| v0[k] as f64 + gy[k] * dy), gx: *gx, p0x: p0[0] }
        };
        if self.one_plane {
            let a = row(0);
            return (x0, a, a);
        }
        let (cut, a_right) = edge_split(&self.diag, y, x0, x1);
        if a_right { (cut, row(1), row(0)) } else { (cut, row(0), row(1)) }
    }
}

/// Dispatch visibility once per ring, including the closing edge of an open ring.
pub(in crate::render) fn solid_ring(
    target: &mut Target,
    clip: [usize; 4],
    ring: &[[f64; 2]],
    open: bool,
    scroll: [i32; 2],
    blender: &crate::render::line_segment::Blender,
    visible: impl Fn(&Target, usize, usize, usize) -> bool,
) {
    let mut edge = |a, b| line_solid(target, clip, &visible, a, b, scroll, blender);
    for &[a, b] in ring.array_windows::<2>() {
        edge(a, b);
    }
    if open {
        edge(ring[ring.len() - 1], ring[0]);
    }
}

/// Solid 1px AA GL line for fill outlines, with one reciprocal per segment.
#[inline]
pub(super) fn line_solid(
    t: &mut Target,
    clip_rect: [usize; 4],
    visible: &impl Fn(&Target, usize, usize, usize) -> bool,
    a: [f64; 2],
    b: [f64; 2],
    scroll: [i32; 2],
    blender: &crate::render::line_segment::Blender,
) {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    if (dx == 0.0 && dy == 0.0) || !(dx.is_finite() && dy.is_finite()) {
        return;
    }
    let x_major = dx.abs() >= dy.abs();
    let (major_a, major_b, minor_a, minor_d) = if x_major { (a[0], b[0], a[1], dy) } else { (a[1], b[1], a[0], dx) };
    let (lo, hi) = if major_a <= major_b { (major_a, major_b) } else { (major_b, major_a) };
    let (maj_lo, maj_hi, min_lo, min_hi) = if x_major {
        (clip_rect[0], clip_rect[2], clip_rect[1], clip_rect[3])
    } else {
        (clip_rect[1], clip_rect[3], clip_rect[0], clip_rect[2])
    };
    let start = ((lo - 0.5).ceil() as usize).max(maj_lo);
    let end = ((hi - 0.5).ceil() as usize).min(maj_hi);
    if start >= end {
        return;
    }
    // Clip and resolve diamond-exit ties in the gesture's original coordinates.
    // Adding the integer offset can round an endpoint onto the last included
    // boundary. Rejecting it in translated coordinates would lose that row.
    let shift = scroll[x_major as usize] as f64;
    let minor_a = minor_a + shift;
    let minor_b = minor_a + minor_d;
    let (min_m, max_m) = if minor_a <= minor_b { (minor_a, minor_b) } else { (minor_b, minor_a) };
    if min_m > min_hi as f64 + shift || max_m <= min_lo as f64 + shift {
        return;
    }
    let w = t.w;
    if minor_d == 0.0 && (major_b - major_a).abs() > 1e-300 {
        let boundary = minor_a.ceil();
        let edge = (boundary - shift) as usize;
        if edge <= min_lo || edge > min_hi {
            return;
        }
        let j = edge - 1;
        let d = (boundary - 0.5 - minor_a).abs() as f32;
        let alpha = 1.0 - d * d * (3.0 - 2.0 * d);
        let cb = blender.prepare(alpha);
        if x_major {
            let row_base = j * w;
            for i in start..end {
                let index = row_base + i;
                if visible(t, index, i, j) {
                    t.px[index] = cb.blend(t.px[index]);
                }
            }
        } else {
            let mut index = start * w + j;
            for i in start..end {
                if visible(t, index, j, i) {
                    t.px[index] = cb.blend(t.px[index]);
                }
                index += w;
            }
        }
        return;
    }
    let inv_dm = 1.0 / (major_b - major_a);
    for i in start..end {
        let cur = minor_a + minor_d * ((i as f64 + 0.5 - major_a) * inv_dm);
        let boundary = cur.ceil();
        // The minor index is one less than the boundary. Reject zero
        // before subtracting, including boundaries clamped from below.
        let edge = (boundary - shift) as usize;
        if edge <= min_lo || edge > min_hi {
            continue;
        }
        let j = edge - 1;
        let (x, y) = if x_major { (i, j) } else { (j, i) };
        let index = y * w + x;
        if !visible(t, index, x, y) {
            continue;
        }
        // The selected pixel spans [boundary - 1, boundary] on the minor axis.
        let d = (boundary - 0.5 - cur).abs() as f32;
        let alpha = 1.0 - d * d * (3.0 - 2.0 * d);
        t.px[index] = blender.blend(t.px[index], alpha);
    }
}

/// Aliased 1px GL line (`gl.LINES`); `shade` gets the distance of the fragment center from
/// the line and the position along it (0 at `a`, 1 at `b`) for interpolating varyings.
pub fn line(
    t: &mut Target,
    accept: &impl Fn(usize, usize) -> bool,
    a: [f64; 2],
    b: [f64; 2],
    scroll: [i32; 2],
    shade: &mut impl FnMut(f64, f64) -> Option<Rgba>,
) {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    if (dx == 0.0 && dy == 0.0) || !(dx.is_finite() && dy.is_finite()) {
        return;
    }
    let x_major = dx.abs() >= dy.abs();
    let (major_a, major_b) = if x_major { (a[0], b[0]) } else { (a[1], b[1]) };
    let (lo, hi) = if major_a <= major_b { (major_a, major_b) } else { (major_b, major_a) };
    let start = (lo - 0.5).ceil() as i64;
    let end = (hi - 0.5).ceil() as i64; // exclusive: diamond-exit drops the last pixel
    // Only rows/columns inside `t.clip` (projected endpoints can be far outside it,
    // and margin or dirty-region renders restrict drawing to a sub-rectangle).
    let (maj_lo, maj_hi, min_lo, min_hi) = if x_major {
        (t.clip[0] as i64, t.clip[2] as i64, t.clip[1] as i64, t.clip[3] as i64)
    } else {
        (t.clip[1] as i64, t.clip[3] as i64, t.clip[0] as i64, t.clip[2] as i64)
    };
    let shift = scroll[x_major as usize] as f64;
    for i in start.max(maj_lo)..end.min(maj_hi) {
        let c = i as f64 + 0.5;
        let t_param = (c - major_a) / (major_b - major_a);
        let minor = if x_major { a[1] + shift + dy * t_param } else { a[0] + shift + dx * t_param };
        // Diamond-exit tie-breaker (OpenGL ES 3.0 §13.4.1): exact integer coordinates sit on
        // the right/bottom boundary of pixel `j = minor - 1` (included) and left/top of `minor` (excluded).
        let j = (minor.ceil() - shift) as i64 - 1;
        if j < min_lo || j >= min_hi {
            continue;
        }
        let (x, y) = if x_major { (i as usize, j as usize) } else { (j as usize, i as usize) };
        if !t.visible(y * t.w + x) || !accept(x, y) {
            continue;
        }
        let dist = (j as f64 + shift + 0.5 - minor).abs();
        if let Some(col) = shade(dist, t_param) {
            // Coverage changes along the edge, so repeated blend inputs are rare.
            let index = y * t.w + x;
            t.px[index] = blend_pixel(t.px[index], col);
        }
    }
}

/// Screen-space gradients (d/dx, d/dy) of linearly interpolated varyings over a triangle,
/// for emulating `fwidth`.
pub fn varying_gradients<const N: usize>(p: [[f64; 2]; 3], v: [[f32; N]; 3]) -> [[f32; N]; 2] {
    let (e1, e2) = ([p[1][0] - p[0][0], p[1][1] - p[0][1]], [p[2][0] - p[0][0], p[2][1] - p[0][1]]);
    let det = e1[0] * e2[1] - e1[1] * e2[0];
    let mut out = [[0f32; N]; 2];
    if det == 0.0 {
        return out;
    }
    for k in 0..N {
        let (d1, d2) = ((v[1][k] - v[0][k]) as f64, (v[2][k] - v[0][k]) as f64);
        out[0][k] = ((d1 * e2[1] - d2 * e1[1]) / det) as f32;
        out[1][k] = ((d2 * e1[0] - d1 * e2[0]) / det) as f32;
    }
    out
}

pub fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
#[test]
fn banded_runs_match_general_runs_on_triangles_and_quads() {
    let clip = [3, 2, 41, 37];
    let tris = [
        [[1.0, 1.0], [35.0, 5.5], [12.5, 34.0]],
        [[5.0, 4.5], [30.0, 4.5], [17.0, 28.5]],
        [[5.0, 28.5], [30.0, 28.5], [17.0, 4.5]],
        [[-10.0, 0.25], [50.0, 18.5], [20.0, 45.0]],
    ];
    for t in tris {
        for p in [t, [t[0], t[2], t[1]]] {
            let Some(setup) = Setup::new(clip, p) else { continue };
            let (mut a, mut b) = (Vec::new(), Vec::new());
            setup.runs(|y, x0, x1| a.push((y, x0, x1)));
            setup.runs_banded(|y, x0, x1| b.push((y, x0, x1)));
            assert_eq!(a, b, "tri {p:?}");
        }
    }
    let quads = [
        [[6.0, 4.5], [29.0, 4.5], [34.0, 29.5], [4.0, 29.5]],
        [[14.0, 3.0], [36.5, 14.5], [22.0, 33.5], [2.5, 19.5]],
        [[-4.0, 1.5], [44.0, 9.5], [38.0, 40.0], [1.0, 32.0]],
    ];
    for q in quads {
        for p in [q, [q[0], q[3], q[2], q[1]]] {
            let Some(setup) = Setup::quad(clip, p) else { continue };
            let (mut a, mut b) = (Vec::new(), Vec::new());
            setup.runs(|y, x0, x1| a.push((y, x0, x1)));
            setup.runs_banded(|y, x0, x1| b.push((y, x0, x1)));
            assert_eq!(a, b, "quad {p:?}");
        }
    }
}

#[cfg(test)]
#[test]
fn scan_vertical_bands_refresh_cuts_when_edges_change() {
    // One of two overlapping rectangles moves at row three. The active
    // edge count stays at four but both its cuts and the overlap change.
    let mut points = Vec::new();
    let mut edges = Vec::new();
    for (l, t, r, b) in [(2., 0., 7., 6.), (0., 0., 5., 3.), (6., 3., 9., 6.)] {
        let i = points.len() as u32;
        points.extend([[l, t], [r, t], [r, b], [l, b]]);
        edges.extend([[i, i + 1], [i + 1, i + 2], [i + 2, i + 3], [i + 3, i]]);
    }
    let mut pixels = [[0; 9]; 6];
    assert!(Scan::default().runs([1, 0, 8, 6], &points, &edges, |y, l, r, n| pixels[y][l..r].fill(n)));
    assert_eq!(pixels[..3], [[0, 1, 2, 2, 2, 1, 1, 0, 0]; 3]);
    assert_eq!(pixels[3..], [[0, 0, 1, 1, 1, 1, 2, 1, 0]; 3]);
}

#[cfg(test)]
#[test]
fn scan_vertical_bands_collapse_coincident_edges_and_holes() {
    // Two touching teeth at x=4 cancel their shared edge, a third tooth sits apart,
    // an inner hole opens for rows 2..5, and an overlapping rectangle bumps count to 2.
    let mut points = Vec::new();
    let mut edges = Vec::new();
    for (l, t, r, b) in [(1., 0., 4., 7.), (4., 0., 8., 7.), (10., 0., 13., 7.), (2., 0., 6., 7.)] {
        let i = points.len() as u32;
        points.extend([[l, t], [r, t], [r, b], [l, b]]);
        edges.extend([[i, i + 1], [i + 1, i + 2], [i + 2, i + 3], [i + 3, i]]);
    }
    // Counter-clockwise hole inside rows 2..5, columns 3..5.
    let h = points.len() as u32;
    points.extend([[3., 2.], [3., 5.], [5., 5.], [5., 2.]]);
    edges.extend([[h, h + 1], [h + 1, h + 2], [h + 2, h + 3], [h + 3, h]]);

    let mut runs = Vec::new();
    assert!(Scan::default().runs([0, 0, 14, 7], &points, &edges, |y, x0, x1, count| {
        runs.push((y, x0, x1, count));
    }));
    let mut expected = Vec::new();
    for y in 0..7 {
        if (2..5).contains(&y) {
            expected.extend([(y, 1, 2, 1), (y, 2, 3, 2), (y, 3, 5, 1), (y, 5, 6, 2), (y, 6, 8, 1), (y, 10, 13, 1)]);
        } else {
            expected.extend([(y, 1, 2, 1), (y, 2, 6, 2), (y, 6, 8, 1), (y, 10, 13, 1)]);
        }
    }
    assert_eq!(runs, expected);
}

#[cfg(test)]
#[test]
fn scan_edge_cuts_match_triangle_edges_in_both_directions() {
    let limit = SCAN_LIMIT as usize;
    for (a, b) in [
        ([-3.5, 0.5], [11.5, 15.5]),
        ([11.5, 0.5], [-3.5, 15.5]),
        ([3.5, -1.0], [3.5, 16.0]),
        ([0.5, 0.5], [13.5, 0.5_f64.next_up()]),
        ([-SCAN_LIMIT + 1.0, -1.0], [SCAN_LIMIT - 1.0, 17.0]),
    ] {
        for (a, b) in [(a, b), (b, a)] {
            let edge = ScanEdge::new(a, b, 0, 16);
            for (lo, hi) in [(0, 16), (3, 10), (0, limit)] {
                for y in 0..16 {
                    let cut = edge.cut(lo as i32, hi as i32, y as f64 + 0.5);
                    assert_eq!((cut as usize, edge.left()), edge_split(&edge_of(a, b), y, lo, hi));
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn scan_clips_large_viewports_before_narrowing_indices() {
    let limit = SCAN_LIMIT as usize;
    let l = SCAN_LIMIT - 3.5;
    let r = SCAN_LIMIT - 0.25;
    let points = [[l, l], [r, l], [r, r], [l, r]];
    let mut edges = [[0, 1], [1, 2], [2, 3], [3, 0]];
    for _ in 0..2 {
        let mut runs = Vec::new();
        let clip = [limit - 2, 0, usize::MAX, usize::MAX];
        assert!(Scan::default().runs(clip, &points, &edges, |y, x0, x1, n| runs.push((y, x0, x1, n))));
        assert_eq!(runs, (limit - 3..limit).map(|y| (y, limit - 2, limit, 1)).collect::<Vec<_>>());
        // Exercise the general sweep as well as the ordered quad.
        edges.swap(1, 2);
    }
}

#[cfg(test)]
#[test]
fn clipped_edge_cuts_match_pixel_centers() {
    // Crossings on either side of a center, outside the clip, or so
    // far from the origin that adding the quotient loses the fraction.
    for x in [-1e150, -1e16, -3.25, 0.5, 6.0, 13.5, 1e16, 1e150] {
        for dy in [f64::from_bits(1), 0.1, 1.0, 7.0, 1e100] {
            for center in [-0.5, 0.5, 3.5, 8.5, 13.5, 17.5] {
                let tie = dy * (center - x);
                for term in [tie.next_down(), tie, tie.next_up()] {
                    for (lo, hi) in [(0, 17), (3, 14), (8, 9), (8, 8)] {
                        let expected = (lo..hi).find(|&i| dy * (i as f64 + 0.5 - x) >= term).unwrap_or(hi);
                        assert_eq!(edge_cut(lo, hi, x, dy, term), expected);
                        assert_eq!(edge_cut(lo, hi, x, -dy, -term), expected);
                    }
                }
            }
        }
    }
}
