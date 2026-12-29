//! Thin Mercator line rasterizer: per-segment exact half-plane distance without triangle strips.

use super::atlas::Dash;
use super::tessellate::{LineSlice, P, add, mag, sub};
use crate::render::Ctx;
use crate::render::raster::{self, Rgba, Target};

/// Device-pixel half widths up to which `ThinLine` replaces the triangle strip.
pub(super) const THIN_MAX_PX: f64 = 2.0;

/// A thin solid or dashed Mercator line, drawn per segment. Each pixel belongs to exactly one
/// segment: the one between the bisectors of its joins. Its distance to that segment gives the
/// same alpha as the line shader. Joins follow the strip's choice of miter, bevel or round.
pub(super) struct ThinLine<'a> {
    pub(super) outset: f64,
    pub(super) inset: f64,
    pub(super) blur2: f32,
    pub(super) c: Rgba,
    pub(super) cap_round: bool,
    /// Polygon outlines wrap around with a join; line strings keep both caps even when closed.
    pub(super) polygon: bool,
    pub(super) join: Join,
    pub(super) dash: Option<(&'a Dash, f32, f32, f64)>,
}

/// The layout join with its limit: `bevel` is a miter limited to 1.05.
#[derive(Clone, Copy)]
pub(super) enum Join {
    Miter(f64),
    Round(f64),
}

/// How one end of a segment meets its neighbour or ends the line.
#[derive(Clone, Copy)]
pub(super) enum End {
    /// Butt cap: cut at the end point.
    Butt,
    RoundCap,
    /// Split the disc at the bisector so translucent joins blend only once.
    RoundJoin(P),
    /// Join owned up to the bisector `m`, extended as a miter whose tip lies `r * tan(half angle)`
    /// (the second field) beyond the join along either segment.
    Miter(P, f64),
    /// Miter cut where the distance from the join along `outer` exceeds `limit`.
    Bevel(P, P, f64),
}

impl ThinLine<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw(
        &self,
        target: &mut Target,
        mask: &raster::Mask,
        ctx: &Ctx,
        b: LineSlice<'_>,
        to_world: &impl Fn(P) -> P,
        tr: P,
        pts: &mut Vec<(P, f64, f64)>,
        paths: &mut Vec<(usize, usize)>,
        ends: &mut Vec<End>,
    ) -> bool {
        let k = ctx.transform.pixel_ratio;
        let r = self.outset * k;
        let project = |pos: P| {
            let w = to_world(pos);
            ctx.transform.world_to_screen([w[0] + tr[0], w[1] + tr[1]])
        };
        if !thin_points_into(b, project, pts, paths) {
            return false;
        }
        ends.clear();
        ends.reserve(pts.len());
        for &(s, e) in paths.iter() {
            let first = ends.len();
            if !self.ends(&pts[s..e], r, ends) {
                return false;
            }
            debug_assert_eq!(ends.len() - first, e - s);
        }
        let solid = raster::opaque_pixel(self.c);
        for &(s, e) in paths.iter() {
            for i in s..e - 1 {
                let (a, _, la) = pts[i];
                let (bp, lb, _) = pts[i + 1];
                self.segment(target, mask, a, bp, la, lb, [ends[i], ends[i + 1]], k, r, solid);
            }
        }
        true
    }

    /// One join per vertex shared by adjacent segments, or false if a join folds back (flip bevel).
    fn ends(&self, pts: &[(P, f64, f64)], r: f64, out: &mut Vec<End>) -> bool {
        let n = pts.len();
        let closed = self.polygon && n > 2 && pts[0].0 == pts[n - 1].0;
        if self.polygon && !closed {
            return false;
        }
        let dir = |i: usize| {
            let d = sub(pts[i + 1].0, pts[i].0);
            let l = mag(d);
            if l > 0.0 { [d[0] / l, d[1] / l] } else { [0.0, 0.0] }
        };
        let cap = if self.cap_round { End::RoundCap } else { End::Butt };
        // The join at point `i`, between directions `u0` and `u1`.
        let join = |u0: P, u1: P| -> Option<End> {
            let m = add(u0, u1);
            let cos_half = ((1.0 + u0[0] * u1[0] + u0[1] * u1[1]) / 2.0).max(0.0).sqrt();
            let miter_length = if cos_half > 0.0 { 1.0 / cos_half } else { f64::INFINITY };
            // `tan(half angle)`: how far the miter tip lies beyond the join along either segment.
            let tan_half = (miter_length * miter_length - 1.0).max(0.0).sqrt();
            let turn = sub(u1, u0);
            let tl = mag(turn);
            let outer = if tl > 0.0 { [-turn[0] / tl, -turn[1] / tl] } else { [0.0, 0.0] };
            if m[0].abs() + m[1].abs() < 1e-9 {
                return None;
            }
            Some(match self.join {
                Join::Round(limit) if miter_length >= limit => End::RoundJoin(m),
                Join::Round(_) => End::Miter(m, tan_half),
                Join::Miter(limit) if miter_length <= limit => End::Miter(m, tan_half),
                Join::Miter(_) if miter_length <= 2.0 => End::Bevel(m, outer, r * cos_half),
                Join::Miter(_) => return None,
            })
        };
        let mut prev = dir(0);
        if prev == [0.0, 0.0] {
            return false;
        }
        let edge = if closed {
            let Some(end) = join(dir(n - 2), prev) else { return false };
            end
        } else {
            cap
        };
        out.push(edge);
        for i in 1..n - 1 {
            let next = dir(i);
            if next == [0.0, 0.0] {
                return false;
            }
            let Some(end) = join(prev, next) else { return false };
            out.push(end);
            prev = next;
        }
        out.push(edge);
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn segment(
        &self,
        t: &mut Target,
        mask: &raster::Mask,
        a: P,
        b: P,
        la: f64,
        lb: f64,
        [start, finish]: [End; 2],
        k: f64,
        r: f64,
        solid: Option<[u8; 4]>,
    ) {
        let d = sub(b, a);
        let len = mag(d);
        let u = [d[0] / len, d[1] / len];
        let n = [-u[1], u[0]];
        // How far each end reaches beyond its point along the line: a miter reaches
        // `r * tan(half angle)` (unbounded for a large `line-miter-limit`); a bevel stays within
        // `r` because its cut passes through the two strip corners.
        let reach = |e: End| match e {
            End::Butt => 0.0,
            End::RoundJoin(_) | End::RoundCap => r,
            End::Miter(_, tan_half) => r * tan_half,
            End::Bevel(..) => r,
        };
        let (e0, e1) = (reach(start), reach(finish));
        let corners = [
            [a[0] - u[0] * e0 + n[0] * r, a[1] - u[1] * e0 + n[1] * r],
            [b[0] + u[0] * e1 + n[0] * r, b[1] + u[1] * e1 + n[1] * r],
            [b[0] + u[0] * e1 - n[0] * r, b[1] + u[1] * e1 - n[1] * r],
            [a[0] - u[0] * e0 - n[0] * r, a[1] - u[1] * e0 - n[1] * r],
        ];
        let [cx0, cy0, cx1, cy1] = t.clip;
        let ymin = corners.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
        let ymax = corners.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
        let y0 = ((ymin - 0.5).ceil().max(cy0 as f64)) as i64;
        let y1 = ((ymax - 0.5).floor().min(cy1 as f64 - 1.0)) as i64;
        // Rows of a segment beside the target or tile would all come out empty. The extra pixel
        // covers rounding where the edges are intersected with a row.
        let [mx0, my0, mx1, my1] = mask.outer_bounds();
        let (y0, y1) = (y0.max(my0 as i64), y1.min(my1 as i64 - 1));
        let xmin = corners.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
        let xmax = corners.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
        if y0 > y1 || xmax + 1.0 < cx0.max(mx0) as f64 || xmin - 1.0 > cx1.min(mx1) as f64 {
            return;
        }
        let (outset_f, inset_f, blur2) = (self.outset as f32, self.inset as f32, self.blur2);
        let inv_k = 1.0 / k;
        // Edges as (y range, x at y = 0, dx/dy).
        let edges: [(f64, f64, f64, f64); 4] = std::array::from_fn(|e| {
            let (p, q) = (corners[e], corners[(e + 1) % 4]);
            let slope = (q[0] - p[0]) / (q[1] - p[1]);
            (p[1].min(q[1]), p[1].max(q[1]), p[0] - p[1] * slope, slope)
        });
        // Ownership and bevel cuts as half planes `dot(p - v, m) >= c` (or `> c` reversed below).
        let mut planes: [(P, P, f64); 4] = [([0.0; 2], [0.0; 2], 0.0); 4];
        let mut np = 0;
        let mut plane = |v: P, m: P, c: f64| {
            planes[np] = (v, m, c);
            np += 1;
        };
        let neg = |m: P| [-m[0], -m[1]];
        match start {
            End::Butt => plane(a, u, 0.0),
            End::RoundCap => {}
            End::RoundJoin(m) | End::Miter(m, _) => plane(a, m, 0.0),
            End::Bevel(m, outer, limit) => {
                plane(a, m, 0.0);
                plane(a, neg(outer), -limit);
            }
        }
        match finish {
            End::Butt => plane(b, neg(u), 0.0),
            End::RoundCap => {}
            End::RoundJoin(m) | End::Miter(m, _) => plane(b, neg(m), 0.0),
            End::Bevel(m, outer, limit) => {
                plane(b, neg(m), 0.0);
                plane(b, neg(outer), -limit);
            }
        }
        let planes = &planes[..np];
        let (round0, round1) =
            (matches!(start, End::RoundJoin(_) | End::RoundCap), matches!(finish, End::RoundJoin(_) | End::RoundCap));
        let dash = self.dash.map(|(dash, sdfgamma, floorwidth, scale_x)| {
            let (lo, hi) = (0.5 - sdfgamma / floorwidth, 0.5 + sdfgamma / floorwidth);
            (dash, lo, hi, scale_x, (lb - la) / len, dash.n as f32)
        });
        let plain = !round0 && !round1 && dash.is_none() && !t.cull;
        let coverage = |dist: f64| {
            let dd = (dist * inv_k) as f32;
            ((dd - (inset_f - blur2)).min(outset_f - dd) / blur2).clamp(0.0, 1.0)
        };
        let unit_color = self.c.iter().all(|v| (0.0..=1.0).contains(v));
        let up_scale = inv_k / self.outset;
        for y in y0..=y1 {
            let cy = y as f64 + 0.5;
            let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
            for &(ylo, yhi, x0, slope) in &edges {
                if ylo <= cy && cy < yhi {
                    let x = x0 + cy * slope;
                    lo = lo.min(x);
                    hi = hi.max(x);
                }
            }
            // Pixel centres px in [lo, hi) satisfying every plane.
            for &(v, m, c) in planes {
                let base = m[1] * (cy - v[1]) - m[0] * v[0] - c;
                if m[0] > 0.0 {
                    lo = lo.max(-base / m[0]);
                } else if m[0] < 0.0 {
                    hi = hi.min(-base / m[0]);
                } else if base < 0.0 || (base == 0.0 && m[1] < 0.0) {
                    hi = lo;
                }
            }
            if lo >= hi {
                continue;
            }
            let x0 = ((lo - 0.5).ceil().max(cx0 as f64)) as i64;
            let x1 = ((hi - 0.5).ceil().min(cx1 as f64)) as i64;
            if x0 >= x1 {
                continue;
            }
            let yu = y as usize;
            let (x0, x1, exact) = match mask.clip_run(yu, x0 as usize, x1 as usize) {
                Some(run) => (run.start, run.end, true),
                None => (x0 as usize, x1 as usize, false),
            };
            let (rx, ry) = (x0 as f64 + 0.5 - a[0], cy - a[1]);
            let mut along = rx * u[0] + ry * u[1];
            let mut across = rx * n[0] + ry * n[1];
            let row = yu * t.w;
            // The run has already been clipped. Only distance across the line
            // varies here. Skip the per-pixel blend cache for the AA fringe.
            if plain && exact {
                #[cfg(any(
                    all(target_arch = "wasm32", target_feature = "simd128"),
                    target_arch = "x86_64",
                    all(target_endian = "little", target_arch = "aarch64", target_feature = "neon")
                ))]
                if unit_color {
                    let px = &mut t.px[row + x0..row + x1];
                    let band = [inset_f - blur2, outset_f, blur2];
                    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                        crate::render::simd::thin_run(simd, px, [across, n[0], inv_k], band, self.c)
                    });
                    continue;
                }
                for px in &mut t.px[row + x0..row + x1] {
                    let alpha = coverage(across.abs());
                    across += n[0];
                    if alpha <= 0.0 {
                        continue;
                    }
                    if alpha == 1.0
                        && let Some(color) = solid
                    {
                        *px = color;
                    } else {
                        *px = raster::blend_pixel(*px, self.c.map(|v| v * alpha));
                    }
                }
                continue;
            }
            for x in x0..x1 {
                let (al, ac) = (along, across);
                along += u[0];
                across += n[0];
                if !exact && !mask.get(x, yu) {
                    continue;
                }
                let dist = if round0 && al < 0.0 {
                    (al * al + ac * ac).sqrt()
                } else if round1 && al > len {
                    ((al - len) * (al - len) + ac * ac).sqrt()
                } else {
                    ac.abs()
                };
                let mut alpha = coverage(dist);
                if alpha <= 0.0 {
                    continue;
                }
                let i = row + x;
                if !t.visible(i) {
                    continue;
                }
                if let Some((dash, lo, hi, scale_x, dl, rows)) = dash {
                    let ls = la + dl * al.clamp(0.0, len);
                    let up = (ac * up_scale).clamp(-1.0, 1.0) as f32;
                    alpha *= raster::smoothstep(lo, hi, dash.sample((ls * scale_x) as f32, rows * (1.0 - up)));
                    if alpha <= 0.0 {
                        continue;
                    }
                }
                t.blend(i, self.c.map(|v| v * alpha));
            }
        }
    }
}

/// The screen points of each path of `b` with the line distance arriving at and leaving each
/// point, and each path's range in them, written into reusable buffers. Returns `false` if a
/// point does not project.
pub(super) fn thin_points_into(
    b: LineSlice<'_>,
    project: impl Fn(P) -> P,
    pts: &mut Vec<(P, f64, f64)>,
    paths: &mut Vec<(usize, usize)>,
) -> bool {
    paths.clear();
    pts.clear();
    pts.reserve(b.vertices.len() / 2);
    for path in b.paths() {
        let first = pts.len();
        let mut last: Option<P> = None;
        for v in path {
            if last == Some(v.pos) {
                // Long lines restart `linesofar` with another vertex pair at the same point:
                // the next segment starts from the last distance given there.
                if let Some(pt) = pts.last_mut() {
                    pt.2 = v.linesofar;
                }
                continue;
            }
            last = Some(v.pos);
            let p = project(v.pos);
            if !(p[0].is_finite() && p[1].is_finite()) {
                return false;
            }
            pts.push((p, v.linesofar, v.linesofar));
        }
        if pts.len() - first < 2 {
            pts.truncate(first);
            continue;
        }
        paths.push((first, pts.len()));
    }
    true
}

#[cfg(test)]
pub(super) fn thin_points(
    b: LineSlice<'_>,
    project: impl Fn(P) -> P,
) -> Option<(Vec<(P, f64, f64)>, Vec<(usize, usize)>)> {
    let (mut pts, mut paths) = (Vec::new(), Vec::new());
    thin_points_into(b, project, &mut pts, &mut paths).then_some((pts, paths))
}
