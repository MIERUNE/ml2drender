//! Thin strokes that lie on the ground under a tilted camera.
//!
//! A camera maps straight lines to straight lines, and the coverage of the vertex and fragment shaders
//! (`outset - distance`, divided by a blur that grows with `v_gamma_scale`) is a linear function of the
//! screen position on each side of a stroke. The blur also follows the direction in which a vertex leaves the
//! centre line. If that changes from one end to the other, a pixel takes one division. Only the ends of round and
//! bevel joins and caps go back to distances on the ground.

use super::{Cap, EndClip, EndShape, Endpoint, PathPainter, Scratch, SegPaint};
use super::{clip_half_plane, make_cap, make_join};
use crate::render::line::{COS_HALF_SHARP_CORNER, EXTRUDE_SCALE};
use crate::render::raster::{Mask, Target};

type Row = [f64; 3];

#[inline(always)]
fn dot(a: Row, [x, y]: [f64; 2]) -> f64 {
    a[0] * x + a[1] * y + a[2]
}

/// Where a tilted camera shows the ground of a tile. Ground positions are in output pixels at the center of the
/// view, from the corner of the tile.
#[derive(Clone)]
pub(in crate::render) struct Ground {
    /// Ground to screen x, y and 1, times the distance from the camera.
    to_screen: [Row; 3],
    /// Screen to ground x, y and 1, divided by that distance.
    to_ground: [Row; 3],
    /// How long a step on the ground is on the screen, times the distance from the camera. It leaves out that the
    /// distance changes along the step, as `v_gamma_scale` does.
    seen: [[f64; 2]; 2],
    /// Positive in front of the camera.
    ahead: Row,
    /// Positive inside of each side of the clip.
    sides: [Row; 4],
    /// Output pixels per tile unit.
    scale: f64,
}

impl Ground {
    /// `at` gives the position in front of the division by the distance and how far it is in front of the camera, and
    /// `to_screen` where the former is on the screen. Both have to be affine. `None` if the camera shows no area.
    pub(in crate::render) fn new(
        scale: f64,
        dpr: f64,
        clip: [usize; 4],
        at: impl Fn([f64; 2]) -> ([f64; 3], f64),
        to_screen: impl Fn([f64; 3]) -> [f64; 2],
    ) -> Option<Self> {
        // Steps of a whole tile lose the fewest digits.
        let size = crate::render::EXTENT;
        let step = size * scale;
        let [o, x, y] = [[0.0, 0.0], [size, 0.0], [0.0, size]].map(at);
        let row = |f: &dyn Fn(&([f64; 3], f64)) -> f64| [(f(&x) - f(&o)) / step, (f(&y) - f(&o)) / step, f(&o)];
        let clip_rows = [row(&|v| v.0[0]), row(&|v| v.0[1]), row(&|v| v.0[2])];
        let ahead = row(&|v| v.1);
        let origin = to_screen([0.0, 0.0, 1.0]);
        let [ex, ey] = [[1.0, 0.0, 1.0], [0.0, 1.0, 1.0]].map(|p| {
            let s = to_screen(p);
            [s[0] - origin[0], s[1] - origin[1]]
        });
        let screen_row = |k: usize| {
            [0, 1, 2].map(|i| clip_rows[0][i] * ex[k] + clip_rows[1][i] * ey[k] + clip_rows[2][i] * origin[k])
        };
        let rows = [screen_row(0), screen_row(1), clip_rows[2]];
        let to_ground = inverse(rows)?;
        let side = |k: usize, at: f64, sign: f64| [0, 1, 2].map(|i| (rows[k][i] - at * rows[2][i]) * sign);
        let [left, top, right, bottom] = clip.map(|v| v as f64);
        Some(Self {
            to_screen: rows,
            to_ground,
            seen: [0, 1].map(|k| [clip_rows[k][0] * dpr, clip_rows[k][1] * dpr]),
            ahead,
            sides: [side(0, left, 1.0), side(0, right, -1.0), side(1, top, 1.0), side(1, bottom, -1.0)],
            scale,
        })
    }

    #[inline(always)]
    pub(in crate::render) fn at(&self, p: [f64; 2]) -> [f64; 2] {
        [p[0] * self.scale, p[1] * self.scale]
    }

    /// Whether everything within `pad` of `p` is in front of the camera.
    #[inline]
    pub(in crate::render) fn is_ahead(&self, p: [f64; 2], pad: f64) -> bool {
        dot(self.ahead, p) > pad * (self.ahead[0].abs() + self.ahead[1].abs())
    }

    /// A bit for each side of the clip that everything within `pad` of `p` is past.
    #[inline]
    fn past(&self, p: [f64; 2], pad: f64) -> u8 {
        let bit = |i: usize| {
            let s = self.sides[i];
            u8::from(dot(s, p) < -pad * (s[0].abs() + s[1].abs())) << i
        };
        bit(0) | bit(1) | bit(2) | bit(3)
    }

    /// Whether the clip shows nothing within `pad` of a box in tile units.
    pub(in crate::render) fn hides(&self, [x0, y0, x1, y1]: [i16; 4], pad: f64) -> bool {
        let corners = [[x0, y0], [x1, y0], [x0, y1], [x1, y1]].map(|p| self.at(p.map(f64::from)));
        corners.iter().fold(u8::MAX, |all, &p| all & self.past(p, pad)) != 0
            || corners.iter().all(|&p| dot(self.ahead, p) < -pad * (self.ahead[0].abs() + self.ahead[1].abs()))
    }

    #[inline(always)]
    fn screen(&self, p: [f64; 2]) -> [f64; 2] {
        let near = 1.0 / dot(self.to_screen[2], p);
        [dot(self.to_screen[0], p) * near, dot(self.to_screen[1], p) * near]
    }

    /// The function of the screen that is the distance to the right of a line through `p`, divided by the distance
    /// from the camera. `n` is the unit vector to its right.
    #[inline(always)]
    fn distance_from(&self, p: [f64; 2], n: [f64; 2]) -> Row {
        let [x, y, one] = self.to_ground;
        let d = n[0] * p[0] + n[1] * p[1];
        [0, 1, 2].map(|i| n[0] * x[i] + n[1] * y[i] - d * one[i])
    }

    /// How much longer a step in the direction of `v` is on the ground than on the screen, divided by the distance
    /// from the camera: `v_gamma_scale` of a vertex that leaves its centre line that way.
    #[inline(always)]
    fn squeeze(&self, v: [f64; 2]) -> f64 {
        let [x, y] = self.seen.map(|r| r[0] * v[0] + r[1] * v[1]);
        let seen = x * x + y * y;
        if seen > 0.0 { ((v[0] * v[0] + v[1] * v[1]) / seen).sqrt() } else { 1.0 }
    }
}

fn inverse(m: [Row; 3]) -> Option<[Row; 3]> {
    let cross = |a: Row, b: Row| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    // The columns of the inverse, times the determinant.
    let c = [cross(m[1], m[2]), cross(m[2], m[0]), cross(m[0], m[1])];
    let det = m[0][0] * c[0][0] + m[0][1] * c[0][1] + m[0][2] * c[0][2];
    let inv = 1.0 / det;
    (inv.is_finite() && inv != 0.0).then(|| [0, 1, 2].map(|i| [c[0][i] * inv, c[1][i] * inv, c[2][i] * inv]))
}

impl PathPainter {
    /// How far a stroke reaches from its centre line.
    pub(in crate::render) fn reach(&self) -> f64 {
        self.max_pad
    }

    pub(in crate::render) fn has_square_caps(&self) -> bool {
        self.layout.cap == Cap::Square
    }

    /// Draw the path in `scratch`, whose points are on the ground and in front of the camera by `reach`.
    pub(in crate::render) fn draw_ground_path(
        &self,
        target: &mut Target,
        mask: Option<&Mask>,
        ground: &Ground,
        is_polygon: bool,
        scratch: &mut Scratch,
    ) {
        let [x0, y0, x1, y1] = self.paint.clip;
        if x0 >= x1 || y0 >= y1 || !scratch.find_directions(false) {
            return;
        }
        if target.cull {
            self.draw_ground_segments::<true>(target, mask, ground, is_polygon, scratch);
        } else {
            self.draw_ground_segments::<false>(target, mask, ground, is_polygon, scratch);
        }
    }

    fn draw_ground_segments<const CULL: bool>(
        &self,
        target: &mut Target,
        mask: Option<&Mask>,
        ground: &Ground,
        is_polygon: bool,
        Scratch { pts, dirs, .. }: &Scratch,
    ) {
        let (layout, r, count) = (self.layout, self.paint.outset, dirs.len());
        let closed = is_polygon && count >= 3 && pts[0] == pts[count];
        let cap = if is_polygon { Cap::Butt } else { layout.cap };
        let seam = closed.then(|| make_join(pts[0], dirs[count - 1], dirs[0], layout, r));
        let mut start = match seam {
            Some((_, first)) => first,
            None => make_cap(pts[0], dirs[0], false, cap, r),
        };
        let mut previous = ground.past(pts[0], self.max_pad);
        let mut skipped = false;
        let mut from = None;
        for k in 0..count {
            let (a, b) = (pts[k], pts[k + 1]);
            let past = ground.past(b, self.max_pad);
            let hidden = previous & past != 0;
            previous = past;
            if hidden {
                (skipped, from) = (true, None);
                continue;
            }
            if skipped {
                start = make_join(a, dirs[k - 1], dirs[k], layout, r).1;
                skipped = false;
            }
            let (end, next) = if k + 1 < count {
                make_join(b, dirs[k], dirs[k + 1], layout, r)
            } else {
                seam.unwrap_or_else(|| (make_cap(b, dirs[k], true, cap, r), start))
            };
            let (sa, sb) = (from.unwrap_or_else(|| ground.screen(a)), ground.screen(b));
            from = Some(sb);
            let u = dirs[k];
            let mut rest = Segment { a, b, sa, sb, u, start, end };
            // `Builder::add_line` puts a vertex on each side of a sharp corner. It keeps what the corner does to the
            // blur near the corner.
            let corner = self.shift.corner;
            let mut length = (b[0] - a[0]) * u[0] + (b[1] - a[1]) * u[1];
            let split = |segment: &Segment, along: f64| {
                let p = [a[0] + u[0] * along, a[1] + u[1] * along];
                let (at, (end, start)) = (ground.screen(p), make_join(p, u, u, layout, r));
                (Segment { b: p, sb: at, end, ..*segment }, Segment { a: p, sa: at, start, ..*segment })
            };
            let mut before = length;
            if corner > 0.0 && start.leans(u) && length > 2.0 * corner {
                let (near, far) = split(&rest, corner);
                near.draw::<CULL>(target, mask, &self.paint, ground);
                (rest, before) = (far, length - corner);
            }
            if corner > 0.0 && end.leans(u) && before > 2.0 * corner {
                length -= corner;
                let (far, near) = split(&rest, length);
                near.draw::<CULL>(target, mask, &self.paint, ground);
                rest = far;
            }
            rest.draw::<CULL>(target, mask, &self.paint, ground);
            start = next;
        }
    }
}

impl Endpoint {
    /// Whether this is the miter of a sharp corner.
    fn leans(&self, u: [f64; 2]) -> bool {
        let (EndShape::Flat, EndClip::HalfPlane { dir: [x, y], .. }) = (self.shape, self.clip) else { return false };
        let along = x * u[0] + y * u[1];
        along * along < COS_HALF_SHARP_CORNER * COS_HALF_SHARP_CORNER * (x * x + y * y)
    }
}

#[derive(Clone, Copy)]
struct Segment {
    a: [f64; 2],
    b: [f64; 2],
    /// Both on the screen.
    sa: [f64; 2],
    sb: [f64; 2],
    u: [f64; 2],
    start: Endpoint,
    end: Endpoint,
}

impl Segment {
    fn draw<const CULL: bool>(&self, target: &mut Target, mask: Option<&Mask>, paint: &SegPaint, ground: &Ground) {
        let Self { a, b, sa, sb, u, ref start, ref end } = *self;
        let (r, n) = (paint.outset, [-u[1], u[0]]);
        // The direction in which the vertices of an end leave the line, along its cut.
        let [leave_a, leave_b] = [start, end].map(|e| match (e.shape, e.clip) {
            (EndShape::Flat, EndClip::HalfPlane { dir: [x, y], .. }) => [-y, x],
            _ => n,
        });
        // How far out their rounded directions put the edge. Ends that differ share the mean.
        let widen = (rounded(leave_a, n) + rounded(leave_b, n)) * 0.5;
        let edge = r * widen;
        let corner = |p: [f64; 2], along: f64, side: f64| {
            ground.screen([p[0] + u[0] * along + n[0] * side, p[1] + u[1] * along + n[1] * side])
        };
        let corners = [
            corner(a, -start.ext, edge),
            corner(a, -start.ext, -edge),
            corner(b, end.ext, edge),
            corner(b, end.ext, -edge),
        ];
        let bound = |k: usize| {
            corners.iter().fold([f64::INFINITY, f64::NEG_INFINITY], |[lo, hi], c| [lo.min(c[k]), hi.max(c[k])])
        };
        let ([min_x, max_x], [min_y, max_y]) = (bound(0), bound(1));
        let clip = paint.clip;
        let y0 = ((min_y - 0.5).ceil() as usize).max(clip[1]);
        let y1 = (((max_y - 0.5).floor() + 1.0) as usize).min(clip[3]);
        let x0 = ((min_x - 0.5).ceil() as usize).max(clip[0]);
        let x1 = (((max_x - 0.5).floor() + 1.0) as usize).min(clip[2]);
        if y0 >= y1 || x0 >= x1 {
            return;
        }

        // The coverage from each side, which the nearer one decides.
        let near = ground.to_ground[2];
        let across = ground.distance_from(a, n).map(|v| v / widen);
        let along = [a, b].map(|p| ground.distance_from(p, u));
        let straight = ground.squeeze(n);
        let [soft_a, soft_b] = [leave_a, leave_b].map(|v| if v == n { straight } else { ground.squeeze(v) });
        let varies = (soft_a - soft_b).abs() > 0.002 * soft_a;
        let hard = f64::from(paint.inv_blur) / soft_a;
        let sides = [-1.0, 1.0].map(|side| [0, 1, 2].map(|i| (r * near[i] + side * across[i]) * hard));
        // The blur relative to that of the start, divided by the distance from the camera.
        let blur = {
            let [wa, wb] = [a, b].map(|p| dot(ground.to_screen[2], p));
            let change = (wb * soft_b / soft_a - wa) / ((b[0] - a[0]) * u[0] + (b[1] - a[1]) * u[1]);
            [0, 1, 2].map(|i| near[i] * wa + along[0][i] * change)
        };
        let blur_range = [1f64.min(soft_b / soft_a), 1f64.max(soft_b / soft_a)].map(|v| v as f32);
        let steep = sides.map(|s| if s[0].abs() > 1e-9 { -1.0 / s[0] } else { 0.0 });
        // The ends cut along lines on the ground.
        let cut = |end: &Endpoint, at: [f64; 2], p: [f64; 2]| match end.clip {
            EndClip::HalfPlane { origin, dir, include_zero } => {
                let [dx, dy, _] = ground.distance_from(origin, dir);
                Some((if origin == p { at } else { ground.screen(origin) }, [dx, dy], include_zero))
            }
            EndClip::None => None,
        };
        let cuts = [cut(start, sa, a), cut(end, sb, b)];
        let shaped = [start, end].map(|e| !matches!(e.shape, EndShape::Flat));
        let fans = [(start, -1.0), (end, 1.0)]
            .map(|(e, sign)| matches!(e.shape, EndShape::Round).then(|| Fan::new(ground, u, sign, r, straight)));
        let ends = Ends {
            shapes: [start.shape, end.shape],
            fans,
            along,
            across,
            near,
            r,
            inv_blur: f64::from(paint.inv_blur),
            straight,
        };

        let layer = target.layer;
        for y in y0..y1 {
            let cy = y as f64 + 0.5;
            let (mut rx0, mut rx1) = (x0, x1);
            let rows = sides.map(|s| s[1] * cy + s[2]);
            for i in 0..2 {
                if steep[i] > 0.0 {
                    rx1 = rx1.min(((rows[i] * steep[i] - 0.5).floor() + 1.0) as usize);
                } else if steep[i] < 0.0 {
                    rx0 = rx0.max((rows[i] * steep[i] - 0.5).ceil() as usize);
                } else if rows[i] <= 0.0 {
                    rx1 = rx0;
                }
            }
            for (i, cut) in cuts.iter().enumerate() {
                if rx0 < rx1
                    && let Some((origin, dir, include_zero)) = *cut
                {
                    (rx0, rx1) = clip_half_plane(rx0, rx1, cy, origin, dir, i == 1, include_zero);
                }
            }
            if rx0 >= rx1 {
                continue;
            }
            let (rx0, rx1, pixel_mask) = match mask {
                None => (rx0, rx1, None),
                Some(m) => match m.clip_run(y, rx0, rx1) {
                    Some(run) if run.is_empty() => continue,
                    Some(run) => (run.start, run.end, None),
                    None => (rx0, rx1, Some(m)),
                },
            };
            let base = y * target.w;
            let px = &mut target.px[base + rx0..base + rx1];
            let occ: &[u8] = if CULL { &target.occ[base + rx0..base + rx1] } else { &[] };
            let shown = |i: usize| (!CULL || occ[i] <= layer) && pixel_mask.is_none_or(|m| m.get(rx0 + i, y));

            let [first, last] = [rx0, rx1 - 1].map(|x| x as f64 + 0.5);
            let past = |i: usize, sign: f64| {
                let [row, step] = [along[i][1] * cy + along[i][2], along[i][0]];
                shaped[i] && ((row + step * first) * sign < 0.0 || (row + step * last) * sign < 0.0)
            };
            if past(0, 1.0) || past(1, -1.0) {
                for (i, px) in px.iter_mut().enumerate() {
                    if shown(i) {
                        let s = [(rx0 + i) as f64 + 0.5, cy];
                        let side = dot(sides[0], s).min(dot(sides[1], s));
                        let alpha = ends.alpha(s).unwrap_or_else(|| {
                            let [lo, hi] = blur_range.map(f64::from);
                            if varies { side / dot(blur, s).clamp(lo, hi) } else { side }
                        });
                        cover(px, alpha as f32, paint);
                    }
                }
                continue;
            }
            // Evaluated from the pixel's own position: the same whatever clip the row starts at.
            let (f0, f1) = (rows[0] + 0.5 * sides[0][0], rows[1] + 0.5 * sides[1][0]);
            let at = |i: usize| {
                let x = (rx0 + i) as f64;
                (f0 + sides[0][0] * x).min(f1 + sides[1][0] * x) as f32
            };
            if varies {
                let blur_row = blur[1] * cy + blur[2] + 0.5 * blur[0];
                let blur_at = |i: usize| (blur_row + blur[0] * (rx0 + i) as f64) as f32;
                for (i, px) in px.iter_mut().enumerate() {
                    if shown(i) {
                        cover(px, at(i) / blur_at(i).clamp(blur_range[0], blur_range[1]), paint);
                    }
                }
                continue;
            }
            for (i, px) in px.iter_mut().enumerate() {
                if shown(i) {
                    cover(px, at(i), paint);
                }
            }
        }
    }
}

/// What the ends of a segment need where they are round or beveled.
struct Ends {
    shapes: [EndShape; 2],
    fans: [Option<Fan>; 2],
    /// Distances along the line from both ends, and across it, as functions of the screen. Like `near`, which is 1,
    /// they are divided by the distance from the camera.
    along: [Row; 2],
    across: Row,
    near: Row,
    r: f64,
    inv_blur: f64,
    /// `Ground::squeeze` straight away from the line.
    straight: f64,
}

impl Ends {
    /// The coverage at a screen position past such an end.
    fn alpha(&self, s: [f64; 2]) -> Option<f64> {
        let (before, after) = (-dot(self.along[0], s), dot(self.along[1], s));
        let (i, past) = if before > 0.0 {
            (0, before)
        } else if after > 0.0 {
            (1, after)
        } else {
            return None;
        };
        let (side, near) = (dot(self.across, s), dot(self.near, s));
        match self.shapes[i] {
            EndShape::Flat => None,
            EndShape::Bevel { slope } => {
                Some((self.r * near - side.abs() - past * f64::from(slope)) * self.inv_blur / self.straight)
            }
            EndShape::Round => self.fans[i].as_ref().map(|fan| fan.inside(past, side, near) * self.inv_blur),
        }
    }
}

/// The square around a round end, as its vertices hold it.
struct Fan {
    /// From the end to the middle of the far side: how far along the line and to its right.
    out: [f64; 2],
    /// From the middle to the right at the end, and how that changes up to the far side.
    right: [f64; 2],
    turn: [f64; 2],
    /// Half the width of the line.
    r: f64,
    /// `Ground::squeeze` at the end, and at the corners of the far side: where the diagonal between the two triangles
    /// of the square ends, and the other one.
    near: f64,
    far: [f64; 2],
    /// The side with the former, 1 for the right.
    diagonal: f64,
}

impl Fan {
    fn new(ground: &Ground, u: [f64; 2], sign: f64, r: f64, near: f64) -> Self {
        let n = [-u[1], u[0]];
        let corner = |side: f64| [u[0] * sign + n[0] * side, u[1] * sign + n[1] * side];
        let held = |v: [f64; 2]| {
            let v = v.map(|c| (c * EXTRUDE_SCALE).round() / EXTRUDE_SCALE);
            [(v[0] * u[0] + v[1] * u[1]) * sign, v[0] * n[0] + v[1] * n[1]]
        };
        let (right, [a, b]) = (held(n), [1.0, -1.0].map(|side| held(corner(side))));
        Self {
            out: [0, 1].map(|i| (a[i] + b[i]) * 0.5),
            right,
            turn: [0, 1].map(|i| (a[i] - b[i]) * 0.5 - right[i]),
            r,
            near,
            far: [sign, -sign].map(|side| ground.squeeze(corner(side))),
            diagonal: sign,
        }
    }

    /// The distance to the edge, divided by the blur there. All distances are divided by that from the camera, and `k`
    /// is 1 divided by it.
    fn inside(&self, past: f64, side: f64, k: f64) -> f64 {
        let r = self.r * k;
        let [along, across] = [past / r, side * self.right[1] / r];
        let right = [0, 1].map(|i| self.right[i] + self.turn[i] * along);
        let inv = 1.0 / (self.out[0] * right[1] - right[0] * self.out[1]);
        let out = (along * right[1] - across * right[0]) * inv;
        let t = (across * self.out[0] - along * self.out[1]) * inv;
        let inside = 1.0 - (out * out + t * t).sqrt();
        if inside <= 0.0 {
            return 0.0;
        }
        // The blur is linear in each triangle.
        let (beside, [met, other]) = ((1.0 + t * self.diagonal) * 0.5, self.far);
        let blur = if out > beside {
            self.near + (other - self.near) * out + (met - other) * beside
        } else {
            self.near + (met - self.near) * out
        };
        inside * r / blur
    }
}

/// Vertices hold the vector to the edge in steps of 1/63. How far its rounded form reaches along `n`, where the exact
/// one in the direction of `v` reaches 1.
fn rounded(v: [f64; 2], n: [f64; 2]) -> f64 {
    let along = v[0] * n[0] + v[1] * n[1];
    let [x, y] = v.map(|c| (c / along * EXTRUDE_SCALE).round() / EXTRUDE_SCALE);
    let reach = x * n[0] + y * n[1];
    if reach > 0.5 { reach } else { 1.0 }
}

#[inline(always)]
fn cover(px: &mut [u8; 4], alpha: f32, paint: &SegPaint) {
    if alpha >= 1.0 {
        *px = match paint.opaque_px {
            Some(solid) => solid,
            None => paint.blender.blend(*px, 1.0),
        };
    } else if alpha > 0.0 {
        *px = paint.blender.blend(*px, alpha);
    }
}
