//! Segment-based rasterizer for thin lines, in Mercator and in projected views.
//!
//! Avoids per-segment triangle setup, join fan tessellation, and wide SIMD setup
//! overhead when rendering strokes without patterns, gradients or gap-width.
//!
//! Adjacent segments at a join are partitioned by the exact angle bisector
//! (`u_prev + u_next`) with complementary half-plane tie-breaking, so no pixel
//! (including AA fringes and translucent strokes) is blended twice or skipped.

use super::line::{EXTRUDE_SCALE, MAX_OFFSET_MITER_LENGTH};
use super::raster::{self, Mask, Rgba, Target};

mod ground;
pub(super) use ground::Ground;

/// Maximum outer radius (`halfwidth * dpr + 0.5`, in device pixels) handled by
/// the segment rasterizer. Wider strokes use the 4-wide SIMD triangle pipeline.
pub(super) const MAX_OUTSET_PX: f64 = 4.75;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Cap {
    Butt,
    Round,
    Square,
}

impl Cap {
    pub(super) fn parse(s: Option<&str>) -> Self {
        match s {
            Some("round") => Self::Round,
            Some("square") => Self::Square,
            _ => Self::Butt,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Join {
    Miter,
    Round,
    Bevel,
}

impl Join {
    pub(super) fn parse(s: Option<&str>) -> Self {
        match s {
            Some("round") => Self::Round,
            Some("bevel") => Self::Bevel,
            _ => Self::Miter,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ThinLayout {
    pub cap: Cap,
    pub join: Join,
    pub miter_limit: f64,
    pub round_limit: f64,
}

impl ThinLayout {
    const MAX_MITER: f64 = 4.0;

    /// Returns true if this layout can be rasterized without unbounded miter spikes.
    pub(super) fn is_eligible(&self) -> bool {
        self.join != Join::Miter || (self.miter_limit.is_finite() && self.miter_limit <= Self::MAX_MITER)
    }
}

/// Affine tile-to-screen transform for non-warped Mercator views.
/// Because `world_to_screen` is a similarity transform (rotation + uniform scale `dpr`),
/// the tile Y basis vector is simply `[-ex[1], ex[0]]`.
#[derive(Clone, Copy)]
pub(super) struct TileAffine {
    origin: [f64; 2],
    ex: [f64; 2],
}

impl TileAffine {
    pub(super) fn new(origin: [f64; 2], ex: [f64; 2]) -> Self {
        Self { origin, ex }
    }

    #[inline(always)]
    pub(super) fn apply(&self, p: [f64; 2]) -> [f64; 2] {
        [self.origin[0] + p[0] * self.ex[0] - p[1] * self.ex[1], self.origin[1] + p[0] * self.ex[1] + p[1] * self.ex[0]]
    }
}

/// Reusable scratch buffers shared across features of a tile.
#[derive(Default)]
pub(super) struct Scratch {
    pts: Vec<[f64; 2]>,
    dirs: Vec<[f64; 2]>,
    // Incoming and outgoing distance can differ at a restart, even at the same point.
    distances: Vec<[f64; 2]>,
    simplified: Vec<[f64; 2]>,
    shifted: Vec<[f64; 2]>,
    shifted_dirs: Vec<[f64; 2]>,
    /// Directions of the segments before the shift, which decide the shape of the corners.
    turns: Vec<[f64; 2]>,
    /// Directions that the first and the last end are cut across.
    ends: [[f64; 2]; 2],
}

/// `line-offset`, in device pixels.
#[derive(Clone, Copy, Default)]
pub(super) struct Shift {
    /// Distance to the right of the line's direction.
    pub by: f64,
    /// The tile's x axis on the screen, a unit vector.
    pub axis: [f64; 2],
    /// How far from a hairpin its segments leave the offset line for the shortened corner.
    pub corner: f64,
}

#[derive(Clone, Copy)]
pub(super) struct DashPaint<'a> {
    pub texture: &'a super::line::Dash,
    pub gamma: f32,
    pub scale: f64,
}

/// Dash coordinates can restart at a vertex. Each segment has its own
/// distance range, even when the path shares a single atlas entry.
#[derive(Clone, Copy)]
struct DashSegment<'a> {
    dash: DashPaint<'a>,
    from: f64,
    slope: f64,
    length: f64,
    e0: f32,
    e1: f32,
    cut_lo: u8,
    cut_hi: u8,
    finite: bool,
}

impl<'a> DashSegment<'a> {
    #[inline]
    fn new(
        dash: DashPaint<'a>,
        from: f64,
        slope: f64,
        length: f64,
        (e0, e1, cut_lo, cut_hi): (f32, f32, u8, u8),
    ) -> Self {
        let finite = from.is_finite() && slope.is_finite() && length.is_finite() && dash.scale.is_finite();
        Self { dash, from, slope, length, e0, e1, cut_lo, cut_hi, finite }
    }

    #[inline(always)]
    fn blend(self, paint: &SegPaint, px: &mut [u8; 4], along: f32, perp: f32, dist: f32) {
        let phase = ((self.from + self.slope * (along as f64).clamp(0.0, self.length)) * self.dash.scale) as f32;
        let coverage = if self.finite {
            if self.dash.texture.is_flat() {
                self.dash.texture.coverage_flat_exact(phase, self.e0, self.e1, self.cut_lo, self.cut_hi)
            } else {
                self.dash.texture.coverage_round_exact(
                    phase,
                    (perp / paint.outset_f).clamp(-1.0, 1.0),
                    self.e0,
                    self.e1,
                    self.cut_lo,
                    self.cut_hi,
                )
            }
        } else {
            self.dash.texture.segment_coverage(phase, perp, paint.outset_f, self.dash.gamma)
        };
        if coverage > 0.0 {
            *px = paint.blender.blend(*px, coverage * ((paint.outset_f - dist) * paint.inv_blur).min(1.0));
        }
    }
}

impl Scratch {
    #[inline]
    pub(super) fn clear_pts(&mut self) {
        self.pts.clear();
        self.distances.clear();
    }

    pub(super) fn push_dash(&mut self, sp: [f64; 2], distance: f64) {
        if self.pts.last() == Some(&sp) {
            self.distances.last_mut().unwrap()[1] = distance;
        } else {
            self.pts.push(sp);
            self.distances.push([distance; 2]);
        }
    }

    #[inline]
    pub(super) fn push_visible(&mut self, sp: [f64; 2]) {
        if sp[0].is_finite() && sp[1].is_finite() {
            self.push_pt(sp);
        }
    }

    #[inline]
    pub(super) fn push_pt(&mut self, sp: [f64; 2]) {
        if self.pts.last() != Some(&sp) {
            self.pts.push(sp);
        }
    }

    /// Drop points that stay within `tolerance` of the line drawn without them. The first and last
    /// points stay, and so does a ring that would have fewer than the three segments it needs to
    /// join up.
    ///
    /// `cone` has the directions from the last kept point that pass within the tolerance of every
    /// point since, so each point is looked at once.
    pub(super) fn simplify(&mut self, tolerance: f64) {
        let [first, .., end] = self.pts[..] else { return };
        let cross = |a: [f64; 2], b: [f64; 2]| a[0] * b[1] - a[1] * b[0];
        let out = &mut self.simplified;
        out.clear();
        out.push(first);
        let (mut from, mut last) = (first, first);
        let mut cone: Option<[[f64; 2]; 2]> = None;
        // Squared distance of `last` from `from`.
        let mut reach = 0.0;
        for &p in &self.pts[1..] {
            let mut d = [p[0] - from[0], p[1] - from[1]];
            let mut len2 = d[0] * d[0] + d[1] * d[1];
            // A chord to a nearer point could miss the end of a hairpin.
            if len2 < reach || cone.is_some_and(|[lo, hi]| cross(lo, d) < 0.0 || cross(d, hi) < 0.0) {
                out.push(last);
                from = last;
                cone = None;
                d = [p[0] - from[0], p[1] - from[1]];
                len2 = d[0] * d[0] + d[1] * d[1];
            }
            last = p;
            reach = len2;
            if len2 > tolerance * tolerance {
                let side = tolerance / len2.sqrt();
                let (lo, hi) = ([d[0] + d[1] * side, d[1] - d[0] * side], [d[0] - d[1] * side, d[1] + d[0] * side]);
                cone = Some(match cone {
                    Some([a, b]) => [if cross(a, lo) > 0.0 { lo } else { a }, if cross(hi, b) > 0.0 { hi } else { b }],
                    None => [lo, hi],
                });
            }
        }
        out.push(end);
        if first != end || out.len() > 3 {
            std::mem::swap(&mut self.pts, &mut self.simplified);
        }
    }
}

impl Scratch {
    /// Find the unit directions of the segments and drop points that do not move. `false` if nothing is left.
    fn find_directions(&mut self, dashed: bool) -> bool {
        self.dirs.clear();
        let mut kept = 1;
        for i in 1..self.pts.len() {
            let (a, b) = (self.pts[kept - 1], self.pts[i]);
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let len2 = dx * dx + dy * dy;
            if len2 > 1e-18 && len2.is_finite() {
                let inv_len = 1.0 / len2.sqrt();
                self.pts[kept] = b;
                if dashed {
                    self.distances[kept] = self.distances[i];
                }
                self.dirs.push([dx * inv_len, dy * inv_len]);
                kept += 1;
            } else if dashed {
                // A collapsed step may still restart the dash at its far end.
                self.distances[kept - 1][1] = self.distances[i][1];
            }
        }
        self.pts.truncate(kept);
        !self.dirs.is_empty()
    }

    /// Move the line sideways as `Builder::add_line` and the vertex shader do. The shader reads its
    /// normals in steps of 1/63, which moves points by up to 1% of the offset. `dirs` follows that,
    /// but keeps pointing along the original segment where the offset line runs backwards.
    fn shift(&mut self, shift: Shift, layout: ThinLayout, closed: bool) {
        let count = self.dirs.len();
        let right = |u: [f64; 2]| [-u[1], u[0]];
        let lerp = |a: [f64; 2], b: [f64; 2], t: f64| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
        let [c, s] = shift.axis;
        // `js_round`, without its handling of values that a normal cannot have.
        let step = |v: f64| (v * EXTRUDE_SCALE + 0.5).floor() / EXTRUDE_SCALE;
        self.shifted.clear();
        self.shifted_dirs.clear();
        self.turns.clear();
        let (pts, dirs, turns) = (&mut self.shifted, &mut self.shifted_dirs, &mut self.turns);
        let mut ends = None;
        // Whether the segment being drawn leaves its original direction for a shortened corner.
        let mut tilted = false;
        let mut push = |p: [f64; 2], normal: [f64; 2], tilt: [bool; 2], next: Option<[f64; 2]>| {
            let tile = [step(normal[0] * c + normal[1] * s), step(normal[1] * c - normal[0] * s)];
            let normal = [tile[0] * c - tile[1] * s, tile[0] * s + tile[1] * c];
            let across = [normal[1], -normal[0]];
            ends = Some([ends.map_or(across, |[first, _]: [_; 2]| first), across]);
            let p = [p[0] + normal[0] * shift.by, p[1] + normal[1] * shift.by];
            if let (Some(from), Some(dir)) = (pts.last(), dirs.last_mut()) {
                let (from, dir): (&[f64; 2], &mut [f64; 2]) = (from, dir);
                let d = [p[0] - from[0], p[1] - from[1]];
                let along = d[0] * dir[0] + d[1] * dir[1];
                // The rounding turns a segment so little that its length is the one along `dir`.
                // A step shorter than a pixel says nothing about the direction.
                let (len, shortest) = if tilted || tilt[0] {
                    ((d[0] * d[0] + d[1] * d[1]).sqrt().copysign(along), 1e-9)
                } else {
                    (along, 1.0)
                };
                if len.abs() > shortest {
                    *dir = [d[0] / len, d[1] / len];
                }
            }
            tilted = tilt[1];
            pts.push(p);
            dirs.extend(next);
            turns.extend(next);
        };
        // The length of the current segment behind the last pushed point.
        let mut used = 0.0;
        for i in 0..=count {
            let p = self.pts[i];
            let before = if i > 0 { Some(self.dirs[i - 1]) } else { closed.then(|| self.dirs[count - 1]) };
            let after = if i < count { Some(self.dirs[i]) } else { closed.then(|| self.dirs[0]) };
            let next = if i < count { after } else { None };
            let (Some(u), Some(v)) = (before, after) else {
                push(p, right(before.or(after).unwrap()), [false; 2], next);
                continue;
            };
            // `|u + v| = 2 cos(turn / 2)`, so the miter is `2 / |u + v|` long.
            let sum = [u[0] + v[0], u[1] + v[1]];
            let len2 = sum[0] * sum[0] + sum[1] * sum[1];
            const SHORTENED: f64 = 4.0 / (MAX_OFFSET_MITER_LENGTH * MAX_OFFSET_MITER_LENGTH);
            if len2 >= SHORTENED {
                push(p, right([sum[0] * 2.0 / len2, sum[1] * 2.0 / len2]), [false; 2], next);
                used = 0.0;
                continue;
            }
            let len = len2.sqrt();
            let miter = 2.0 / len;
            let corner = if len > 0.0 { right(sum).map(|c| c * MAX_OFFSET_MITER_LENGTH / len) } else { [0.0; 2] };
            let fallback = if layout.join == Join::Miter && miter <= layout.miter_limit {
                0.0
            } else {
                super::line::offset_fallback(miter)
            };
            let near = |u| lerp(super::line::offset_near_join(right(u), corner), right(u), fallback);
            let distance = |a: [f64; 2], b: [f64; 2]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt();
            let ends = [lerp(corner, right(u), fallback), lerp(corner, right(v), fallback)];
            if i > 0 {
                if distance(self.pts[i - 1], p) - used > 2.0 * shift.corner {
                    push([p[0] - u[0] * shift.corner, p[1] - u[1] * shift.corner], near(u), [false; 2], Some(u));
                }
                push(p, ends[0], [true; 2], (next.is_some() || fallback > 0.0).then_some(v));
            }
            if i == 0 || fallback > 0.0 {
                push(p, ends[1], [true; 2], next);
            }
            used = 0.0;
            if i < count && distance(self.pts[i + 1], p) > 2.0 * shift.corner {
                used = shift.corner;
                push([p[0] + v[0] * used, p[1] + v[1] * used], near(v), [true, false], next);
            }
        }
        self.ends = ends.unwrap();
        std::mem::swap(&mut self.pts, &mut self.shifted);
        std::mem::swap(&mut self.dirs, &mut self.shifted_dirs);
        debug_assert_eq!(self.pts.len(), self.dirs.len() + 1);
    }
}

/// Linear half-plane clip at a segment endpoint.
#[derive(Clone, Copy)]
enum EndClip {
    /// Keep `s < 0 || (s == 0 && include_zero)` for `is_end = true`, or
    /// `s > 0 || (s == 0 && include_zero)` for `is_end = false`, where
    /// `s(P) = dot(P - origin, dir)`.
    HalfPlane { origin: [f64; 2], dir: [f64; 2], include_zero: bool },
    /// No linear clip (used for round caps).
    None,
}

impl EndClip {
    #[inline(always)]
    fn half_plane(origin: [f64; 2], dir: [f64; 2], include_zero: bool) -> Self {
        Self::HalfPlane { origin, dir, include_zero }
    }
}

/// Distance shaping past a segment endpoint (`along < 0` at start or `along > L` at end).
#[derive(Clone, Copy)]
enum EndShape {
    /// Body perpendicular distance `|perp|` everywhere inside the half-plane clip (Butt, Square, Miter).
    Flat,
    /// Circular distance `sqrt(e^2 + perp^2)` (Round cap or Round join).
    Round,
    /// Linear bevel ramp `|perp| + e * slope` (`slope = tan(turn_angle / 2)`).
    Bevel { slope: f32 },
}

#[derive(Clone, Copy)]
struct Endpoint {
    clip: EndClip,
    shape: EndShape,
    ext: f64,
    round_pad: bool,
}

impl Endpoint {
    /// The same cut, bounding a segment from its other side.
    fn flipped(self) -> Self {
        let clip = match self.clip {
            EndClip::HalfPlane { origin, dir, include_zero } => EndClip::half_plane(origin, dir, !include_zero),
            EndClip::None => EndClip::None,
        };
        Self { clip, shape: EndShape::Flat, ..self }
    }
}

/// Per-feature premultiplied alpha blender with constants hoisted outside the pixel loop.
pub(super) struct Blender {
    #[cfg(simd)]
    c255: super::v128::v128,
    #[cfg(simd)]
    bias: super::v128::v128,
    #[cfg(not(simd))]
    c255: [f32; 4],
    ca: f32,
}

impl Blender {
    #[inline]
    pub(super) fn new(c: Rgba) -> Self {
        let c255 = c.map(|v| v * 255.0);
        cfg_select! {
            simd => {{
                use super::v128::*;
                let bias = f32x4_splat(hoist(0.5_f32.next_down()));
                let c255 = f32x4(hoist(c255[0]), c255[1], c255[2], c255[3]);
                Self { c255, bias, ca: c[3] }
            }}
            _ => Self { c255, ca: c[3] },
        }
    }

    #[inline(always)]
    pub(super) fn blend(&self, dest: [u8; 4], alpha: f32) -> [u8; 4] {
        let inv = 1.0 - self.ca * alpha;
        cfg_select! {
            simd => {{
                use super::v128::*;
                let px = u32x4_splat(u32::from_ne_bytes(dest));
                let dst = f32x4_convert_u32x4(u32x4_extend_low_u16x8(u16x8_extend_low_u8x16(px)));
                let val = f32x4_add(f32x4_mul(self.c255, f32x4_splat(alpha)), f32x4_mul(dst, f32x4_splat(inv)));
                let biased = f32x4_add(val, self.bias);
                let i32s = i32x4_trunc_sat_f32x4(biased);
                let u16s = u16x8_narrow_i32x4(i32s, i32s);
                let u8s = u8x16_narrow_i16x8(u16s, u16s);
                u32x4_extract_lane::<0>(u8s).to_ne_bytes()
            }}
            _ => {{
                std::array::from_fn(|k| {
                    let v = self.c255[k] * alpha + dest[k] as f32 * inv;
                    raster::round(v).clamp(0.0, 255.0) as u8
                })
            }}
        }
    }

    /// Precompute source contribution and inverse alpha for a constant-coverage run.
    #[inline(always)]
    pub(super) fn prepare(&self, alpha: f32) -> ConstBlender {
        let inv = 1.0 - self.ca * alpha;
        cfg_select! {
            simd => {{
                use super::v128::*;
                ConstBlender { src: f32x4_mul(self.c255, f32x4_splat(alpha)), inv: f32x4_splat(inv), bias: self.bias }
            }}
            _ => ConstBlender { src: self.c255.map(|c| c * alpha), inv },
        }
    }
}

/// Premultiplied blender for a constant `alpha` across a horizontal row.
pub(super) struct ConstBlender {
    #[cfg(simd)]
    src: super::v128::v128,
    #[cfg(simd)]
    inv: super::v128::v128,
    #[cfg(simd)]
    bias: super::v128::v128,
    #[cfg(not(simd))]
    src: [f32; 4],
    #[cfg(not(simd))]
    inv: f32,
}

impl ConstBlender {
    #[inline(always)]
    pub(super) fn blend(&self, dest: [u8; 4]) -> [u8; 4] {
        cfg_select! {
            simd => {{
                use super::v128::*;
                let px = u32x4_splat(u32::from_ne_bytes(dest));
                let dst = f32x4_convert_u32x4(u32x4_extend_low_u16x8(u16x8_extend_low_u8x16(px)));
                let val = f32x4_add(self.src, f32x4_mul(dst, self.inv));
                let biased = f32x4_add(val, self.bias);
                let i32s = i32x4_trunc_sat_f32x4(biased);
                let u16s = u16x8_narrow_i32x4(i32s, i32s);
                let u8s = u8x16_narrow_i16x8(u16s, u16s);
                u32x4_extract_lane::<0>(u8s).to_ne_bytes()
            }}
            _ => {{
                std::array::from_fn(|k| {
                    let v = self.src[k] + dest[k] as f32 * self.inv;
                    raster::round(v).clamp(0.0, 255.0) as u8
                })
            }}
        }
    }
}

/// Parameters shared by all segments of one feature.
struct SegPaint {
    color: Rgba,
    stable: bool,
    outset: f64,
    outset_f: f32,
    outset_sq: f32,
    inner_r: f32,
    inv_blur: f32,
    opaque_px: Option<[u8; 4]>,
    blender: Blender,
    clip: [usize; 4],
}

/// Rasterize one polyline (already projected into `scratch.pts`) directly by segments.
pub(super) struct PathPainter {
    paint: SegPaint,
    layout: ThinLayout,
    shift: Shift,
    max_pad: f64,
    clip_f: [f64; 4],
}

impl PathPainter {
    pub(super) fn new(
        clip: [usize; 4],
        layout: ThinLayout,
        c: Rgba,
        outset_px: f64,
        blur_px: f64,
        shift: Shift,
        stable: bool,
    ) -> Self {
        let paint = SegPaint {
            color: c,
            stable,
            outset: outset_px,
            outset_f: outset_px as f32,
            outset_sq: (outset_px * outset_px) as f32,
            inner_r: (outset_px - blur_px) as f32,
            inv_blur: (1.0 / blur_px) as f32,
            opaque_px: raster::opaque_pixel(c),
            blender: Blender::new(c),
            clip,
        };
        let max_pad = outset_px * if layout.join == Join::Miter { layout.miter_limit.max(1.0) } else { 1.5 }
            + shift.by.abs() * MAX_OFFSET_MITER_LENGTH;
        let clip_f = [clip[0] as f64 + 0.5, clip[1] as f64 + 0.5, clip[2] as f64 - 0.5, clip[3] as f64 - 0.5];
        Self { paint, layout, shift, max_pad, clip_f }
    }

    pub(super) fn draw_raw_path(
        &self,
        target: &mut Target,
        mask: Option<&Mask>,
        affine: TileAffine,
        pts: &[[f64; 2]],
        is_polygon: bool,
        scratch: &mut Scratch,
    ) {
        if self.paint.clip[0] >= self.paint.clip[2] || self.paint.clip[1] >= self.paint.clip[3] || pts.len() < 2 {
            return;
        }
        scratch.pts.clear();
        let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
        let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
        for &p in pts {
            let sp = affine.apply(p);
            if !sp[0].is_finite() || !sp[1].is_finite() {
                continue;
            }
            if scratch.pts.last() != Some(&sp) {
                if sp[0] < min_x {
                    min_x = sp[0];
                }
                if sp[0] > max_x {
                    max_x = sp[0];
                }
                if sp[1] < min_y {
                    min_y = sp[1];
                }
                if sp[1] > max_y {
                    max_y = sp[1];
                }
                scratch.pts.push(sp);
            }
        }
        self.draw_projected_path(target, mask, is_polygon, [false; 2], [min_x, min_y, max_x, max_y], scratch, None);
    }

    pub(super) fn draw_path(
        &self,
        target: &mut Target,
        mask: Option<&Mask>,
        is_polygon: bool,
        scratch: &mut Scratch,
        dash: Option<DashPaint<'_>>,
    ) {
        self.draw_run(target, mask, is_polygon, [false; 2], scratch, dash);
    }

    /// `draw_path` for a part of a path. An end where the path was `cut` has no cap.
    pub(super) fn draw_run(
        &self,
        target: &mut Target,
        mask: Option<&Mask>,
        is_polygon: bool,
        cut: [bool; 2],
        scratch: &mut Scratch,
        dash: Option<DashPaint<'_>>,
    ) {
        if self.paint.clip[0] >= self.paint.clip[2] || self.paint.clip[1] >= self.paint.clip[3] || scratch.pts.len() < 2
        {
            return;
        }
        let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
        let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
        for &p in &scratch.pts {
            if p[0] < min_x {
                min_x = p[0];
            }
            if p[0] > max_x {
                max_x = p[0];
            }
            if p[1] < min_y {
                min_y = p[1];
            }
            if p[1] > max_y {
                max_y = p[1];
            }
        }
        self.draw_projected_path(target, mask, is_polygon, cut, [min_x, min_y, max_x, max_y], scratch, dash);
    }

    #[expect(clippy::too_many_arguments)]
    fn draw_projected_path(
        &self,
        target: &mut Target,
        mask: Option<&Mask>,
        is_polygon: bool,
        cut: [bool; 2],
        [min_x, min_y, max_x, max_y]: [f64; 4],
        scratch: &mut Scratch,
        dash: Option<DashPaint<'_>>,
    ) {
        let n_pts = scratch.pts.len();
        if n_pts < 2
            || max_x + self.max_pad < self.clip_f[0]
            || min_x - self.max_pad > self.clip_f[2]
            || max_y + self.max_pad < self.clip_f[1]
            || min_y - self.max_pad > self.clip_f[3]
        {
            return;
        }

        if !scratch.find_directions(dash.is_some()) {
            return;
        }
        let seg_count = scratch.dirs.len();
        let closed = is_polygon && cut == [false; 2] && seg_count >= 3 && scratch.pts[0] == scratch.pts[seg_count];
        if self.shift.by != 0.0 {
            debug_assert!(dash.is_none(), "dashes are measured along the offset line");
            scratch.shift(self.shift, self.layout, closed);
        }
        let seg_count = scratch.dirs.len();

        let caps = cut.map(|cut| if is_polygon || cut { Cap::Butt } else { self.layout.cap });
        let r = self.paint.outset;
        if target.cull {
            self.draw_segments::<true>(target, mask, scratch, seg_count, closed, caps, r, dash);
        } else {
            self.draw_segments::<false>(target, mask, scratch, seg_count, closed, caps, r, dash);
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn draw_segments<const CULL: bool>(
        &self,
        target: &mut Target,
        mask: Option<&Mask>,
        scratch: &Scratch,
        seg_count: usize,
        closed: bool,
        caps: [Cap; 2],
        r: f64,
        dash: Option<DashPaint<'_>>,
    ) {
        let shifted = self.shift.by != 0.0;
        let turns = if shifted { &scratch.turns } else { &scratch.dirs };
        let ends = if shifted { scratch.ends } else { [turns[0], turns[seg_count - 1]] };
        let seam = closed.then(|| make_join(scratch.pts[0], turns[seg_count - 1], turns[0], self.layout, r));
        let mut start = match seam {
            Some((_, first)) => first,
            None => make_cap(scratch.pts[0], ends[0], false, caps[0], r),
        };
        // Test segment endpoints against the padded viewport before building joins or
        // rasterizing. For offset paths, strip bounds scale with the shifted direction length;
        // allow small deviations from unit length and keep longer ones unconditionally.
        const MAX_DIR_LEN: f64 = 1.25;
        let pad = ThinLayout::MAX_MITER * MAX_DIR_LEN * r + 1.0;
        let [left, top, right, bottom] = self.clip_f;
        let outside = |[x, y]: [f64; 2]| {
            (x < left - pad) as u8
                | ((x > right + pad) as u8) << 1
                | ((y < top - pad) as u8) << 2
                | ((y > bottom + pad) as u8) << 3
        };
        let dash_cut = dash.map(|d| super::line::Dash::exact_cutoffs(d.gamma));
        let mut previous = outside(scratch.pts[0]);
        let mut skipped = false;
        for k in 0..seg_count {
            let a = scratch.pts[k];
            let b = scratch.pts[k + 1];
            let u = scratch.dirs[k];
            let side = outside(b);
            let common = previous & side;
            previous = side;
            if common != 0 && (!shifted || u[0] * u[0] + u[1] * u[1] <= MAX_DIR_LEN * MAX_DIR_LEN) {
                skipped = true;
                continue;
            }
            if skipped {
                start = make_join(a, turns[k - 1], turns[k], self.layout, r).1;
                skipped = false;
            }
            let (end, next) = if k + 1 < seg_count {
                make_join(b, turns[k], turns[k + 1], self.layout, r)
            } else {
                seam.unwrap_or_else(|| (make_cap(b, ends[1], true, caps[1], r), start))
            };
            let pattern = dash.map(|d| {
                let from = scratch.distances[k][1];
                let to = scratch.distances[k + 1][0];
                let length = (b[0] - a[0]) * u[0] + (b[1] - a[1]) * u[1];
                DashSegment::new(d, from, (to - from) / length, length, dash_cut.unwrap())
            });
            if shifted && let Some(corners) = twisted_quad(a, b, u, turns[k], start, end, r) {
                draw_quad(target, mask, &self.paint, corners);
            } else if shifted && (b[0] - a[0]) * u[0] + (b[1] - a[1]) * u[1] < 0.0 {
                // The inside of a tight turn: the offset line runs back between the same two cuts.
                rasterize_segment::<CULL>(target, mask, &self.paint, b, a, u, end.flipped(), start.flipped(), None);
            } else {
                rasterize_segment::<CULL>(target, mask, &self.paint, a, b, u, start, end, pattern);
            }
            start = next;
        }
    }
}

/// The corners of a segment that the parallel strip between two cuts does not describe: the cuts
/// cross inside the stroke, or the segment leaves the direction `turn` that its corners belong to.
/// In the order of the vertices in GL JS: right and left of the start, right and left of the end.
#[inline(always)]
fn twisted_quad(
    a: [f64; 2],
    b: [f64; 2],
    u: [f64; 2],
    turn: [f64; 2],
    start: Endpoint,
    end: Endpoint,
    r: f64,
) -> Option<[[f64; 2]; 4]> {
    let (EndClip::HalfPlane { dir: first, .. }, EndClip::HalfPlane { dir: last, .. }) = (start.clip, end.clip) else {
        return None;
    };
    if !matches!((start.shape, end.shape), (EndShape::Flat, EndShape::Flat)) {
        return None;
    }
    // How far a cut runs along the segment for each unit to the right.
    let slope = |cut: [f64; 2]| (cut[0] * turn[1] - cut[1] * turn[0]) / (cut[0] * turn[0] + cut[1] * turn[1]);
    let (first, last) = (slope(first), slope(last));
    let length = (b[0] - a[0]) * u[0] + (b[1] - a[1]) * u[1];
    if length >= (last - first).abs() * r && turn[0] * u[0] + turn[1] * u[1] >= 0.999 {
        return None;
    }
    let corner = |p: [f64; 2], slope: f64, r: f64| {
        [p[0] + (slope * turn[0] - turn[1]) * r, p[1] + (slope * turn[1] + turn[0]) * r]
    };
    Some([corner(a, first, r), corner(a, first, -r), corner(b, last, r), corner(b, last, -r)])
}

/// Draw a segment as the two triangles of GL JS, which overlap or leave gaps if it is twisted.
fn draw_quad(target: &mut Target, mask: Option<&Mask>, paint: &SegPaint, [ar, al, br, bl]: [[f64; 2]; 4]) {
    let (right, left) = ([paint.outset_f], [-paint.outset_f]);
    let mut shade = |v: &[f32; 1]| {
        let alpha = ((paint.outset_f - v[0].abs()) * paint.inv_blur).clamp(0.0, 1.0);
        Some(paint.color.map(|c| c * alpha))
    };
    let clip = std::mem::replace(&mut target.clip, paint.clip);
    raster::triangle(target, mask, [ar, al, br], [right, left, right], &mut shade);
    raster::triangle(target, mask, [br, al, bl], [right, left, left], &mut shade);
    target.clip = clip;
}

#[inline]
fn make_cap(pt: [f64; 2], u: [f64; 2], is_end: bool, cap: Cap, r: f64) -> Endpoint {
    // Match GL top-left rule for exact pixel-center axis-aligned caps.
    let include_zero =
        if is_end { u[0] < 0.0 || (u[0] == 0.0 && u[1] > 0.0) } else { u[0] > 0.0 || (u[0] == 0.0 && u[1] < 0.0) };
    match cap {
        Cap::Butt => Endpoint {
            clip: EndClip::half_plane(pt, u, include_zero),
            shape: EndShape::Flat,
            ext: 0.0,
            round_pad: false,
        },
        Cap::Square => {
            let sign = if is_end { r } else { -r };
            let origin = [pt[0] + u[0] * sign, pt[1] + u[1] * sign];
            Endpoint {
                clip: EndClip::half_plane(origin, u, include_zero),
                shape: EndShape::Flat,
                ext: r,
                round_pad: false,
            }
        }
        Cap::Round => Endpoint { clip: EndClip::None, shape: EndShape::Round, ext: r, round_pad: true },
    }
}

/// Return the incoming end and outgoing start together, sharing the join geometry.
#[inline]
fn make_join(pt: [f64; 2], u_prev: [f64; 2], u_next: [f64; 2], layout: ThinLayout, r: f64) -> (Endpoint, Endpoint) {
    let caps = |cap| (make_cap(pt, u_prev, true, cap, r), make_cap(pt, u_next, false, cap, r));
    let bx = u_prev[0] + u_next[0];
    let by = u_prev[1] + u_next[1];
    let b_len2 = bx * bx + by * by;
    // Exact or near-exact 180° foldback: bisector vanishes; cap cleanly.
    if b_len2 < 1e-8 {
        let cap = if layout.join == Join::Round { Cap::Round } else { Cap::Butt };
        return caps(cap);
    }
    let cos_half = (b_len2.sqrt() * 0.5).min(1.0);
    let miter_length = 1.0 / cos_half;

    // Sharp hairpin corners (`miter_length > 2.0`, turn angle > 120°): match MapLibre's
    // `round` (two independent round caps) and `flipbevel` (flat cut perpendicular to the
    // hairpin tip `u_prev - u_next` on both segments).
    if miter_length > 2.0 {
        if layout.join == Join::Round {
            return caps(Cap::Round);
        }
        if layout.join == Join::Bevel || miter_length > layout.miter_limit {
            let tip = [u_prev[0] - u_next[0], u_prev[1] - u_next[1]];
            let include_zero = tip[0] < 0.0 || (tip[0] == 0.0 && tip[1] > 0.0);
            let sin_half = (1.0 - cos_half * cos_half).max(1e-6).sqrt();
            let cut = |dir| Endpoint {
                clip: EndClip::half_plane(pt, dir, include_zero),
                shape: EndShape::Flat,
                ext: r * cos_half / sin_half,
                round_pad: false,
            };
            return (cut(tip), cut([-tip[0], -tip[1]]));
        }
    }
    let end_includes_zero = bx > 0.0 || (bx == 0.0 && by > 0.0);
    // Follow MapLibre `Builder::add_line` join classification.
    let (shape, ext, round_pad) = match layout.join {
        Join::Round => {
            if miter_length < layout.round_limit {
                let tan_half = (miter_length * miter_length - 1.0).max(0.0).sqrt();
                (EndShape::Flat, r * tan_half, false)
            } else {
                (EndShape::Round, r, true)
            }
        }
        Join::Miter => {
            let tan_half = (miter_length * miter_length - 1.0).max(0.0).sqrt();
            if miter_length <= layout.miter_limit {
                (EndShape::Flat, r * tan_half, false)
            } else {
                (EndShape::Bevel { slope: tan_half as f32 }, r, true)
            }
        }
        Join::Bevel => {
            // MapLibre sets miter_limit = 1.05 for bevel joins.
            let tan_half = (miter_length * miter_length - 1.0).max(0.0).sqrt();
            if miter_length < 1.05 {
                (EndShape::Flat, r * tan_half, false)
            } else {
                (EndShape::Bevel { slope: tan_half as f32 }, r, true)
            }
        }
    };
    let cut = |include| Endpoint { clip: EndClip::half_plane(pt, [bx, by], include), shape, ext, round_pad };
    (cut(end_includes_zero), cut(!end_includes_zero))
}

/// Clip integer pixel interval `[rx0, rx1)` on row `cy` by a linear half-plane.
/// Guaranteed bit-complementary for adjacent segments sharing `(origin, dir)` with
/// opposite `is_end` and opposite `include_zero`.
#[inline(always)]
fn clip_half_plane(
    rx0: usize,
    rx1: usize,
    cy: f64,
    origin: [f64; 2],
    dir: [f64; 2],
    is_end: bool,
    include_zero: bool,
) -> (usize, usize) {
    // Face the normal into the segment. The signed distance is monotone across a row,
    // so checking both ends finds the rows that are kept or dropped whole.
    let [dx, dy] = if is_end { [-dir[0], -dir[1]] } else { dir };
    let y_term = (cy - origin[1]) * dy;
    let inside = |x: usize| {
        let s = (x as f64 + 0.5 - origin[0]) * dx + y_term;
        if include_zero { s >= 0.0 } else { s > 0.0 }
    };
    let keep_left = dx < 0.0;
    // Most rows are wholly inside. Test the pixel with the smallest signed
    // distance first and only test the opposite end if that one fails.
    let (min_x, max_x) = if keep_left { (rx1 - 1, rx0) } else { (rx0, rx1 - 1) };
    if inside(min_x) {
        return (rx0, rx1);
    }
    if !inside(max_x) {
        return (rx0, rx0);
    }
    // Solve for the crossing, then step to the pixel where the test above changes, since
    // rounding can put the solution on the wrong side of it.
    let mut x = ((origin[0] + 0.5 - y_term / dx) as usize).clamp(rx0 + 1, rx1 - 1);
    while inside(x - 1) != keep_left {
        x -= 1;
    }
    while inside(x) == keep_left {
        x += 1;
    }
    if keep_left { (rx0, x) } else { (x, rx1) }
}

/// Horizontal row fast path (`p_step == 0.0`): perpendicular distance is constant across the row.
#[inline(never)]
fn shade_horizontal_span<const CULL: bool>(
    row_px: &mut [[u8; 4]],
    row_occ: &[u8],
    layer: u8,
    perp: f32,
    paint: &SegPaint,
) {
    let dist = perp.abs();
    if dist >= paint.outset_f {
        return;
    }
    if dist <= paint.inner_r
        && let Some(solid) = paint.opaque_px
    {
        if !CULL {
            row_px.fill(solid);
        } else {
            for (px, &occ) in row_px.iter_mut().zip(row_occ) {
                if occ <= layer {
                    *px = solid;
                }
            }
        }
        return;
    }
    let alpha = if dist <= paint.inner_r { 1.0 } else { ((paint.outset_f - dist) * paint.inv_blur).min(1.0) };
    blend_const_span::<CULL>(row_px, row_occ, layer, alpha, paint);
}

/// Blend a constant coverage `alpha` across an unmasked horizontal run, using 4-wide SIMD
/// for runs of 4 or more pixels and matching `ConstBlender::blend` bit-for-bit.
#[inline(always)]
fn blend_const_span<const CULL: bool>(row_px: &mut [[u8; 4]], row_occ: &[u8], layer: u8, alpha: f32, paint: &SegPaint) {
    let cb = paint.blender.prepare(alpha);
    #[cfg(simd)]
    if row_px.len() >= 4 {
        use super::v128::*;
        let inv = f32x4_splat(1.0 - paint.color[3] * alpha);
        let src: [v128; 4] = std::array::from_fn(|k| f32x4_splat(paint.color[k] * 255.0 * alpha));
        let bias = f32x4_splat(hoist(0.5_f32.next_down()));
        let mask255 = i32x4_splat(hoist(255));
        let (chunks, rem) = row_px.as_chunks_mut::<4>();
        if !CULL {
            for chunk in chunks {
                let d0 = u32::from_ne_bytes(chunk[0]);
                let d1 = u32::from_ne_bytes(chunk[1]);
                let d2 = u32::from_ne_bytes(chunk[2]);
                let d3 = u32::from_ne_bytes(chunk[3]);
                let dst4 = u32x4(d0, d1, d2, d3);
                let mut out = u32x4_splat(0);
                for (c, &s) in src.iter().enumerate() {
                    let shift = (c * 8) as u32;
                    let d = f32x4_convert_u32x4(v128_and(u32x4_shr(dst4, shift), mask255));
                    let val = f32x4_add(s, f32x4_mul(d, inv));
                    let b = i32x4_min(i32x4_trunc_sat_f32x4(f32x4_add(val, bias)), mask255);
                    out = v128_or(out, u32x4_shl(b, shift));
                }
                chunk[0] = u32x4_extract_lane::<0>(out).to_ne_bytes();
                chunk[1] = u32x4_extract_lane::<1>(out).to_ne_bytes();
                chunk[2] = u32x4_extract_lane::<2>(out).to_ne_bytes();
                chunk[3] = u32x4_extract_lane::<3>(out).to_ne_bytes();
            }
            for px in rem {
                *px = cb.blend(*px);
            }
        } else {
            let layer_v = u32x4_splat(u32::from(layer));
            let (occ_chunks, occ_rem) = row_occ.as_chunks::<4>();
            for (chunk, occ) in chunks.iter_mut().zip(occ_chunks) {
                let keep = u32x4_le(
                    u32x4(u32::from(occ[0]), u32::from(occ[1]), u32::from(occ[2]), u32::from(occ[3])),
                    layer_v,
                );
                if !v128_any_true(keep) {
                    continue;
                }
                let dst4 = u32x4(
                    u32::from_ne_bytes(chunk[0]),
                    u32::from_ne_bytes(chunk[1]),
                    u32::from_ne_bytes(chunk[2]),
                    u32::from_ne_bytes(chunk[3]),
                );
                let mut out = u32x4_splat(0);
                for (c, &s) in src.iter().enumerate() {
                    let shift = (c * 8) as u32;
                    let d = f32x4_convert_u32x4(v128_and(u32x4_shr(dst4, shift), mask255));
                    let val = f32x4_add(s, f32x4_mul(d, inv));
                    let b = i32x4_min(i32x4_trunc_sat_f32x4(f32x4_add(val, bias)), mask255);
                    out = v128_or(out, u32x4_shl(b, shift));
                }
                let res = v128_bitselect(out, dst4, keep);
                chunk[0] = u32x4_extract_lane::<0>(res).to_ne_bytes();
                chunk[1] = u32x4_extract_lane::<1>(res).to_ne_bytes();
                chunk[2] = u32x4_extract_lane::<2>(res).to_ne_bytes();
                chunk[3] = u32x4_extract_lane::<3>(res).to_ne_bytes();
            }
            for (px, &occ) in rem.iter_mut().zip(occ_rem) {
                if occ <= layer {
                    *px = cb.blend(*px);
                }
            }
        }
        return;
    }
    if !CULL {
        for px in row_px.iter_mut() {
            *px = cb.blend(*px);
        }
    } else {
        for (px, &occ) in row_px.iter_mut().zip(row_occ) {
            if occ <= layer {
                *px = cb.blend(*px);
            }
        }
    }
}

/// Fill or blend a constant-full-coverage interior core slice (`dist <= inner_r`).
#[inline(always)]
fn fill_core_span<const CULL: bool>(row_px: &mut [[u8; 4]], row_occ: &[u8], layer: u8, paint: &SegPaint) {
    if let Some(solid) = paint.opaque_px {
        if !CULL {
            row_px.fill(solid);
        } else {
            for (px, &occ) in row_px.iter_mut().zip(row_occ) {
                if occ <= layer {
                    *px = solid;
                }
            }
        }
    } else {
        blend_const_span::<CULL>(row_px, row_occ, layer, 1.0, paint);
    }
}

/// Shade a clipped/pan-stable body span where `perp(k) = (perp_base + k * nx) as f32` is
/// evaluated from `f64` so coverage is independent of where the clip starts, while still
/// splitting out the constant-alpha interior core (`|perp| <= inner_r`).
#[expect(clippy::too_many_arguments)]
#[inline(never)]
fn shade_stable_body_span<const CULL: bool>(
    row_px: &mut [[u8; 4]],
    row_occ: &[u8],
    layer: u8,
    px_mask: Option<&Mask>,
    rx0: usize,
    yu: usize,
    perp_base: f64,
    nx: f64,
    paint: &SegPaint,
) {
    let outset_f = paint.outset_f;
    let inner_r = paint.inner_r;
    let inv_blur = paint.inv_blur;
    let opaque_px = paint.opaque_px;
    let blender = &paint.blender;
    let len = row_px.len();

    let shade_range = |pxs: &mut [[u8; 4]], occs: &[u8], k_start: usize| {
        for (j, px) in pxs.iter_mut().enumerate() {
            let k = k_start + j;
            let dist = ((perp_base + k as f64 * nx) as f32).abs();
            if dist < outset_f && (!CULL || occs[j] <= layer) && px_mask.is_none_or(|m| m.get(rx0 + k, yu)) {
                if dist <= inner_r {
                    *px = match opaque_px {
                        Some(solid) => solid,
                        None => blender.blend(*px, 1.0),
                    };
                } else {
                    let alpha = ((outset_f - dist) * inv_blur).min(1.0);
                    *px = blender.blend(*px, alpha);
                }
            }
        }
    };

    if px_mask.is_none() && len >= 8 && inner_r > 0.0 {
        let an = nx.abs();
        if an <= 1e-12 {
            shade_horizontal_span::<CULL>(row_px, row_occ, layer, perp_base as f32, paint);
            return;
        }
        // Shrink inner_r by 1e-4 to ensure every core pixel strictly satisfies `|perp as f32| <= inner_r`.
        let safe_r = f64::from(inner_r) - 1e-4;
        if safe_r > 0.0 {
            let t0 = (-safe_r - perp_base) / nx;
            let t1 = (safe_r - perp_base) / nx;
            let (lo, hi) = if t0 <= t1 { (t0, t1) } else { (t1, t0) };
            let c0 = (lo.ceil() as i64).clamp(0, len as i64) as usize;
            let c1 = ((hi.floor() + 1.) as usize).clamp(c0, len);
            if c1 - c0 >= 4 {
                shade_range(&mut row_px[..c0], if CULL { &row_occ[..c0] } else { &[] }, 0);
                fill_core_span::<CULL>(&mut row_px[c0..c1], if CULL { &row_occ[c0..c1] } else { &[] }, layer, paint);
                shade_range(&mut row_px[c1..], if CULL { &row_occ[c1..] } else { &[] }, c1);
                return;
            }
        }
    }
    shade_range(row_px, row_occ, 0);
}

#[expect(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
fn shade_body_span_masked(
    row_px: &mut [[u8; 4]],
    row_occ: &[u8],
    cull: bool,
    layer: u8,
    m: &Mask,
    rx0: usize,
    yu: usize,
    mut perp: f32,
    p_step: f32,
    paint: &SegPaint,
) {
    let outset_f = paint.outset_f;
    let inner_r = paint.inner_r;
    let inv_blur = paint.inv_blur;
    let opaque_px = paint.opaque_px;
    let blender = &paint.blender;

    for (k, px) in row_px.iter_mut().enumerate() {
        let dist = perp.abs();
        perp += p_step;
        if dist < outset_f && (!cull || row_occ[k] <= layer) && m.get(rx0 + k, yu) {
            if dist <= inner_r {
                *px = match opaque_px {
                    Some(solid) => solid,
                    None => blender.blend(*px, 1.0),
                };
            } else {
                let alpha = ((outset_f - dist) * inv_blur).min(1.0);
                *px = blender.blend(*px, alpha);
            }
        }
    }
}

/// Advance as if adding `step` once per pixel, including f32 rounding.
/// Within one sign and exponent the spacing is constant. After the first
/// addition even a halfway tie has settled on an even significand, so the
/// second addition gives the exact stride until the next power of two.
fn advance_perp(mut value: f32, step: f32, mut count: usize) -> f32 {
    const FRACTION: u32 = (1 << 23) - 1;
    while count >= 32 {
        let first = value + step;
        let second = first + step;
        let (a, b) = (first.to_bits(), second.to_bits());
        if a == b {
            return second;
        }
        if ((value.to_bits() ^ a) | (a ^ b)) & !FRACTION == 0 {
            // Leave the boundary itself to scalar addition: the spacing
            // immediately below it can be half as large.
            let fraction = a & FRACTION;
            let room = if b > a { FRACTION - fraction } else { fraction.saturating_sub(1) };
            let steps = (room / a.abs_diff(b)) as usize;
            if steps > 1 {
                let n = steps.min(count - 1);
                let stride = b as i32 - a as i32;
                value = f32::from_bits(a.wrapping_add_signed(stride * n as i32));
                count -= n + 1;
                continue;
            }
        }
        value = second;
        count -= 2;
    }
    for _ in 0..count {
        value += step;
    }
    value
}

#[expect(clippy::too_many_arguments)]
#[inline(always)]
fn shade_body_span<const CULL: bool>(
    row_px: &mut [[u8; 4]],
    row_occ: &[u8],
    layer: u8,
    px_mask: Option<&Mask>,
    rx0: usize,
    yu: usize,
    perp: f32,
    p_step: f32,
    paint: &SegPaint,
) {
    if let Some(m) = px_mask {
        shade_body_span_masked(row_px, row_occ, CULL, layer, m, rx0, yu, perp, p_step, paint);
        return;
    }

    // On short rows the divisions and the rounded core endpoints cost
    // more than stepping through the few pixels in the interior.
    if row_px.len() < 24 || paint.inner_r <= 0.0 || p_step == 0.0 {
        shade_body_fringe::<CULL>(row_px, row_occ, layer, perp, p_step, paint);
    } else {
        shade_long_body_span::<CULL>(row_px, row_occ, layer, perp, p_step, paint);
    }
}

#[inline(never)]
fn shade_long_body_span<const CULL: bool>(
    row_px: &mut [[u8; 4]],
    row_occ: &[u8],
    layer: u8,
    perp: f32,
    p_step: f32,
    paint: &SegPaint,
) {
    let len = row_px.len();
    let inner_r = paint.inner_r;
    let radius = f64::from(inner_r);
    let p0 = f64::from(perp);
    let ps = f64::from(p_step);
    let t0 = (-radius - p0) / ps;
    let t1 = (radius - p0) / ps;
    let (lo, hi) = if t0 <= t1 { (t0, t1) } else { (t1, t0) };
    let c0 = (lo.ceil() as usize).min(len);
    let c1 = ((hi.floor() + 1.) as usize).clamp(c0, len);
    if c1 - c0 >= 4 {
        // The reference loop accumulates f32 steps. On long shallow lines its
        // endpoints can differ from the analytical intersection. The steps
        // are monotone, so checking both endpoints covers the entire run.
        let first = shade_body_fringe::<CULL>(
            &mut row_px[..c0],
            if CULL { &row_occ[..c0] } else { &[] },
            layer,
            perp,
            p_step,
            paint,
        );
        let last = advance_perp(first, p_step, c1 - c0 - 1);
        let (end, next) = if first.abs() <= inner_r && last.abs() <= inner_r {
            fill_core_span::<CULL>(&mut row_px[c0..c1], if CULL { &row_occ[c0..c1] } else { &[] }, layer, paint);
            (c1, last + p_step)
        } else {
            (c0, first)
        };
        shade_body_fringe::<CULL>(
            &mut row_px[end..],
            if CULL { &row_occ[end..] } else { &[] },
            layer,
            next,
            p_step,
            paint,
        );
        return;
    }
    shade_body_fringe::<CULL>(row_px, row_occ, layer, perp, p_step, paint);
}

#[inline(always)]
fn shade_body_fringe<const CULL: bool>(
    row_px: &mut [[u8; 4]],
    row_occ: &[u8],
    layer: u8,
    mut perp: f32,
    p_step: f32,
    paint: &SegPaint,
) -> f32 {
    let outset_f = paint.outset_f;
    let inner_r = paint.inner_r;
    let inv_blur = paint.inv_blur;
    let blender = &paint.blender;
    if let Some(solid) = paint.opaque_px {
        if !CULL {
            for px in row_px.iter_mut() {
                let dist = perp.abs();
                perp += p_step;
                if dist < outset_f {
                    if dist <= inner_r {
                        *px = solid;
                    } else {
                        let alpha = ((outset_f - dist) * inv_blur).min(1.0);
                        *px = blender.blend(*px, alpha);
                    }
                }
            }
        } else {
            for (px, &occ) in row_px.iter_mut().zip(row_occ) {
                let dist = perp.abs();
                perp += p_step;
                if dist < outset_f && occ <= layer {
                    if dist <= inner_r {
                        *px = solid;
                    } else {
                        let alpha = ((outset_f - dist) * inv_blur).min(1.0);
                        *px = blender.blend(*px, alpha);
                    }
                }
            }
        }
    } else if !CULL {
        for px in row_px.iter_mut() {
            let dist = perp.abs();
            perp += p_step;
            if dist < outset_f {
                let alpha = if dist <= inner_r { 1.0 } else { ((outset_f - dist) * inv_blur).min(1.0) };
                *px = blender.blend(*px, alpha);
            }
        }
    } else {
        for (px, &occ) in row_px.iter_mut().zip(row_occ) {
            let dist = perp.abs();
            perp += p_step;
            if dist < outset_f && occ <= layer {
                let alpha = if dist <= inner_r { 1.0 } else { ((outset_f - dist) * inv_blur).min(1.0) };
                *px = blender.blend(*px, alpha);
            }
        }
    }
    perp
}

#[expect(clippy::too_many_arguments)]
fn rasterize_segment<const CULL: bool>(
    target: &mut Target,
    mask: Option<&Mask>,
    paint: &SegPaint,
    a: [f64; 2],
    b: [f64; 2],
    u: [f64; 2],
    start: Endpoint,
    end: Endpoint,
    pattern: Option<DashSegment<'_>>,
) {
    let r = paint.outset;
    let ux = u[0];
    let uy = u[1];
    let nx = -uy;
    let ny = ux;
    let aux = ux.abs();
    let auy = uy.abs();

    let (pad_ax, pad_ay) =
        if start.round_pad { (r, r) } else { (start.ext * aux + r * auy, start.ext * auy + r * aux) };
    let (pad_bx, pad_by) = if end.round_pad { (r, r) } else { (end.ext * aux + r * auy, end.ext * auy + r * aux) };

    let min_x = (a[0] - pad_ax).min(b[0] - pad_bx);
    let max_x = (a[0] + pad_ax).max(b[0] + pad_bx);
    let min_y = (a[1] - pad_ay).min(b[1] - pad_by);
    let max_y = (a[1] + pad_ay).max(b[1] + pad_by);

    let clip = paint.clip;
    // Clip in pixel indices. The saturating cast clamps negative bounds to
    // zero, including an exclusive end just above the first pixel center.
    let y0 = ((min_y - 0.5).ceil() as usize).max(clip[1]);
    let y1 = (((max_y - 0.5).floor() + 1.0) as usize).min(clip[3]);
    let bx0 = ((min_x - 0.5).ceil() as usize).max(clip[0]);
    let bx1 = (((max_x - 0.5).floor() + 1.0) as usize).min(clip[2]);
    if y0 >= y1 || bx0 >= bx1 {
        return;
    }

    let w = target.w;
    let layer = target.layer;
    let outset_f = paint.outset_f;
    let outset_sq = paint.outset_sq;
    let inner_r = paint.inner_r;
    let inv_blur = paint.inv_blur;
    let opaque_px = paint.opaque_px;
    let blender = &paint.blender;

    let steep = auy > 1e-6;
    let slope_x = if steep { ux / uy } else { 0.0 };
    let half_x = if steep { r / auy } else { 0.0 };
    let mut cx_mid = if steep { a[0] + (y0 as f64 + 0.5 - a[1]) * slope_x } else { 0.0 };
    let p_step = nx as f32;
    let u_step = ux as f32;
    let flat_both = matches!(start.shape, EndShape::Flat) && matches!(end.shape, EndShape::Flat);

    for y in y0..y1 {
        let cy = y as f64 + 0.5;
        let (mut rx0, mut rx1) = (bx0, bx1);

        // Intersect with the parallel strip `|perp| < r`.
        if steep {
            let mid = cx_mid;
            cx_mid += slope_x;
            let sx0 = (mid - half_x - 0.5).ceil() as usize;
            let sx1 = ((mid + half_x - 0.5).floor() + 1.0) as usize;
            if sx0 > rx0 {
                rx0 = sx0;
            }
            if sx1 < rx1 {
                rx1 = sx1;
            }
            if rx0 >= rx1 {
                continue;
            }
        } else if ((cy - a[1]) * ny).abs() >= r {
            continue;
        }

        // Clip against start and end half-planes (caps and join bisectors).
        if let EndClip::HalfPlane { origin, dir, include_zero } = start.clip {
            (rx0, rx1) = clip_half_plane(rx0, rx1, cy, origin, dir, false, include_zero);
            if rx0 >= rx1 {
                continue;
            }
        }
        if let EndClip::HalfPlane { origin, dir, include_zero } = end.clip {
            (rx0, rx1) = clip_half_plane(rx0, rx1, cy, origin, dir, true, include_zero);
            if rx0 >= rx1 {
                continue;
            }
        }
        let (rx0, rx1, px_mask) = match mask {
            None => (rx0, rx1, None),
            Some(m) => match m.clip_run(y, rx0, rx1) {
                Some(run) if run.is_empty() => continue,
                Some(run) => (run.start, run.end, None),
                None => (rx0, rx1, Some(m)),
            },
        };

        let row_base = y * w;
        let start_idx = row_base + rx0;
        let end_idx = row_base + rx1;
        let row_px = &mut target.px[start_idx..end_idx];
        let row_occ: &[u8] = if CULL { &target.occ[start_idx..end_idx] } else { &[] };
        let cx0 = rx0 as f64 + 0.5;
        let perp_base = (cx0 - a[0]) * nx + (cy - a[1]) * ny;
        let perp0 = perp_base as f32;

        let mut aa0 = 0.0f32;
        let mut ab0 = 0.0f32;
        let body_only = if flat_both {
            true
        } else if paint.stable {
            let last_k = (rx1 - 1 - rx0) as f64;
            let cx1 = cx0 + last_k;
            let a0_f64 = (cx0 - a[0]) * ux + (cy - a[1]) * uy;
            let a1_f64 = (cx1 - a[0]) * ux + (cy - a[1]) * uy;
            let b0_f64 = (cx0 - b[0]) * ux + (cy - b[1]) * uy;
            let b1_f64 = (cx1 - b[0]) * ux + (cy - b[1]) * uy;
            aa0 = a0_f64 as f32;
            ab0 = b0_f64 as f32;
            let need_start = !matches!(start.shape, EndShape::Flat) && ((a0_f64 as f32) < 0.0 || (a1_f64 as f32) < 0.0);
            let need_end = !matches!(end.shape, EndShape::Flat) && ((b0_f64 as f32) > 0.0 || (b1_f64 as f32) > 0.0);
            !need_start && !need_end
        } else {
            aa0 = ((cx0 - a[0]) * ux + (cy - a[1]) * uy) as f32;
            ab0 = ((cx0 - b[0]) * ux + (cy - b[1]) * uy) as f32;
            let span_dx = (rx1 - 1 - rx0) as f32 * u_step;
            let need_start = !matches!(start.shape, EndShape::Flat) && (aa0 < 0.0 || aa0 + span_dx < 0.0);
            let need_end = !matches!(end.shape, EndShape::Flat) && (ab0 > 0.0 || ab0 + span_dx > 0.0);
            !need_start && !need_end
        };

        if body_only {
            if let Some(segment) = pattern {
                if paint.stable {
                    for (k, px) in row_px.iter_mut().enumerate() {
                        let cx = cx0 + k as f64;
                        let p = ((cx - a[0]) * nx + (cy - a[1]) * ny) as f32;
                        let aa = ((cx - a[0]) * ux + (cy - a[1]) * uy) as f32;
                        let dist = p.abs();
                        if dist < outset_f
                            && (!CULL || row_occ[k] <= layer)
                            && px_mask.is_none_or(|m| m.get(rx0 + k, y))
                        {
                            segment.blend(paint, px, aa, p, dist);
                        }
                    }
                } else {
                    let mut along = if flat_both { ((cx0 - a[0]) * ux + (cy - a[1]) * uy) as f32 } else { aa0 };
                    let mut perp = perp0;
                    for (k, px) in row_px.iter_mut().enumerate() {
                        let (p, aa) = (perp, along);
                        perp += p_step;
                        along += u_step;
                        let dist = p.abs();
                        if dist < outset_f
                            && (!CULL || row_occ[k] <= layer)
                            && px_mask.is_none_or(|m| m.get(rx0 + k, y))
                        {
                            segment.blend(paint, px, aa, p, dist);
                        }
                    }
                }
            } else if !steep && p_step == 0.0 && px_mask.is_none() {
                shade_horizontal_span::<CULL>(row_px, row_occ, layer, perp0, paint);
            } else if paint.stable {
                shade_stable_body_span::<CULL>(row_px, row_occ, layer, px_mask, rx0, y, perp_base, nx, paint);
            } else {
                shade_body_span::<CULL>(row_px, row_occ, layer, px_mask, rx0, y, perp0, p_step, paint);
            }
            continue;
        }

        let mut perp = perp0;
        let mut along_a = aa0;
        let mut along_b = ab0;
        for (k, px) in row_px.iter_mut().enumerate() {
            // A clipped span starts at a different pixel. Accumulating from
            // that pixel in f32 changes edge coverage when the clip moves.
            let (p, aa, ab) = if paint.stable {
                let cx = cx0 + k as f64;
                (
                    ((cx - a[0]) * nx + (cy - a[1]) * ny) as f32,
                    ((cx - a[0]) * ux + (cy - a[1]) * uy) as f32,
                    ((cx - b[0]) * ux + (cy - b[1]) * uy) as f32,
                )
            } else {
                let values = (perp, along_a, along_b);
                perp += p_step;
                along_a += u_step;
                along_b += u_step;
                values
            };
            let dist = if aa < 0.0 {
                match start.shape {
                    EndShape::Flat => p.abs(),
                    EndShape::Round => {
                        let d2 = aa * aa + p * p;
                        if d2 >= outset_sq {
                            continue;
                        }
                        d2.sqrt()
                    }
                    EndShape::Bevel { slope } => p.abs() - aa * slope,
                }
            } else if ab > 0.0 {
                match end.shape {
                    EndShape::Flat => p.abs(),
                    EndShape::Round => {
                        let d2 = ab * ab + p * p;
                        if d2 >= outset_sq {
                            continue;
                        }
                        d2.sqrt()
                    }
                    EndShape::Bevel { slope } => p.abs() + ab * slope,
                }
            } else {
                p.abs()
            };
            if dist < outset_f && (!CULL || row_occ[k] <= layer) && px_mask.is_none_or(|m| m.get(rx0 + k, y)) {
                if let Some(segment) = pattern {
                    segment.blend(paint, px, aa, p, dist);
                } else if dist <= inner_r {
                    *px = match opaque_px {
                        Some(solid) => solid,
                        None => blender.blend(*px, 1.0),
                    };
                } else {
                    let alpha = ((outset_f - dist) * inv_blur).min(1.0);
                    *px = blender.blend(*px, alpha);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dash_restart_keeps_both_distances_at_one_vertex() {
        let mut s = Scratch::default();
        for (x, d) in [(0., 0.), (1., 17000.), (1., 17000.), (1., 0.), (1., 0.), (2., 32.)] {
            s.push_dash([x, 0.], d);
        }
        assert_eq!(s.pts.len(), 3);
        assert_eq!(s.distances, [[0., 0.], [17000., 0.], [32., 32.]]);
        s.clear_pts();
        assert!(s.distances.is_empty());
    }

    #[test]
    fn simplified_lines_stay_within_the_tolerance_and_keep_their_ends() {
        let distance = |p: [f64; 2], a: [f64; 2], b: [f64; 2]| {
            let (d, e) = ([b[0] - a[0], b[1] - a[1]], [p[0] - a[0], p[1] - a[1]]);
            let len2 = d[0] * d[0] + d[1] * d[1];
            let t = if len2 > 0.0 { ((e[0] * d[0] + e[1] * d[1]) / len2).clamp(0.0, 1.0) } else { 0.0 };
            (e[0] - d[0] * t).hypot(e[1] - d[1] * t)
        };
        // A walk whose steps and turns run from far below the tolerance to far above it.
        let mut seed = 1u32;
        let mut random = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            f64::from(seed >> 8) / f64::from(1 << 24)
        };
        let mut dropped = 0;
        for turn in [0.0, 0.02, 0.3, 2.0, 6.3] {
            for step in [0.004, 0.04, 0.4, 4.0] {
                let mut s = Scratch::default();
                let (mut p, mut angle) = ([100.0, 100.0], 0.0f64);
                for _ in 0..500 {
                    s.push_pt(p);
                    angle += (random() - 0.5) * turn;
                    let len = random() * step;
                    p = [p[0] + angle.cos() * len, p[1] + angle.sin() * len];
                }
                let all = s.pts.clone();
                s.simplify(0.05);
                assert_eq!((s.pts.first(), s.pts.last()), (all.first(), all.last()));
                dropped += all.len() - s.pts.len();
                // The kept points are points of the line, in order. Those between two are near their chord.
                let mut at = 0;
                for pair in s.pts.array_windows::<2>() {
                    let len = 1 + all[at + 1..].iter().position(|p| p == &pair[1]).unwrap();
                    for &p in &all[at..=at + len] {
                        let d = distance(p, pair[0], pair[1]);
                        assert!(d <= 0.05 + 1e-9, "turn {turn}, step {step}: {d}");
                    }
                    at += len;
                }
                assert_eq!(at, all.len() - 1);
            }
        }
        assert!(dropped > 3000, "{dropped}");
    }

    fn shifted(points: &[[f64; 2]], by: f64, closed: bool, join: Join) -> Scratch {
        let mut s = Scratch::default();
        points.iter().for_each(|&p| s.push_pt(p));
        for p in points.array_windows::<2>() {
            let d = [p[1][0] - p[0][0], p[1][1] - p[0][1]];
            let len = d[0].hypot(d[1]);
            s.dirs.push([d[0] / len, d[1] / len]);
        }
        let layout = ThinLayout { cap: Cap::Butt, join, miter_limit: 2.0, round_limit: 1.05 };
        s.shift(Shift { by, axis: [1.0, 0.0], corner: 15.0 }, layout, closed);
        assert_eq!(s.pts.len(), s.dirs.len() + 1);
        s
    }

    fn assert_points(actual: &[[f64; 2]], expected: &[[f64; 2]]) {
        let near = |(a, b): (&[f64; 2], &[f64; 2])| (a[0] - b[0]).hypot(a[1] - b[1]) < 1e-9;
        assert!(actual.len() == expected.len() && actual.iter().zip(expected).all(near), "{actual:?}");
    }

    #[test]
    fn shifted_lines_meet_where_their_offset_segments_cross() {
        let corner = [[0., 0.], [10., 0.], [10., 10.]];
        assert_points(&shifted(&corner, 2.0, false, Join::Miter).pts, &[[0., 2.], [8., 2.], [8., 10.]]);
        assert_points(&shifted(&corner, -2.0, false, Join::Miter).pts, &[[0., -2.], [12., -2.], [12., 10.]]);
        let ring = [[0., 0.], [10., 0.], [10., 10.], [0., 10.], [0., 0.]];
        let inside = [[2., 2.], [8., 2.], [8., 8.], [2., 8.], [2., 2.]];
        assert_points(&shifted(&ring, 2.0, true, Join::Miter).pts, &inside);
        // Past the middle of the ring its segments run backwards, but keep their directions.
        let over = shifted(&ring, 7.0, true, Join::Miter);
        assert_points(&over.pts, &[[7., 7.], [3., 7.], [3., 3.], [7., 3.], [7., 7.]]);
        assert_eq!(over.dirs[0], [1., 0.]);
    }

    #[test]
    fn shifted_hairpins_shorten_their_corner_like_the_tessellated_line() {
        for (back, join) in [
            ([0.0, 60.0], Join::Miter),
            ([0.0, 20.0], Join::Bevel),
            ([0.0, 2.0], Join::Round),
            ([0.0, 0.0], Join::Miter),
        ] {
            let points = [[0., 0.], [100., 0.], back];
            for by in [-3.0, 3.0] {
                let s = shifted(&points, by, false, join);
                // Every point stays within the longest offset miter, and each direction follows its
                // segment without turning against the line before the shift.
                for ((p, d), turn) in s.pts.array_windows::<2>().zip(&s.dirs).zip(&s.turns) {
                    let across = (p[1][1] - p[0][1]) * d[0] - (p[1][0] - p[0][0]) * d[1];
                    assert!(across.abs() < 0.05 && (d[0].hypot(d[1]) - 1.0).abs() < 1e-3, "{:?}", s.pts);
                    assert!(d[0] * turn[0] + d[1] * turn[1] > -1e-9, "{:?}", s.pts);
                }
                let corner = s.pts[2];
                assert!((corner[0] - 100.0).hypot(corner[1]) <= by.abs() * MAX_OFFSET_MITER_LENGTH + 1e-9);
                assert_points(&s.pts[..1], &[[0., by]]);
            }
        }
    }

    #[test]
    fn shifted_points_move_along_normals_in_shader_steps() {
        // The unit normal is (-0.8, 0.6). The shader reads (-50, 38) / 63, also on a rotated map.
        let normal = [-50.0 / 63.0, 38.0 / 63.0];
        let layout = ThinLayout { cap: Cap::Butt, join: Join::Miter, miter_limit: 2.0, round_limit: 1.05 };
        for [c, s] in [[1.0, 0.0], [0.28, 0.96]] {
            let rotate = |p: [f64; 2]| [p[0] * c - p[1] * s, p[0] * s + p[1] * c];
            let mut scratch = Scratch {
                pts: vec![[0.0, 0.0], rotate([30.0, 40.0])],
                dirs: vec![rotate([0.6, 0.8])],
                ..Default::default()
            };
            scratch.shift(Shift { by: 10.0, axis: [c, s], corner: 15.0 }, layout, false);
            let moved = [[10.0 * normal[0], 10.0 * normal[1]], [30.0 + 10.0 * normal[0], 40.0 + 10.0 * normal[1]]];
            assert_points(&scratch.pts, &moved.map(rotate));
            assert_points(&scratch.ends[..1], &[rotate([normal[1], -normal[0]])]);
        }
    }

    #[test]
    fn cuts_that_cross_inside_the_stroke_twist_the_segment() {
        // A right turn at the end of a short segment. The miter reaches back past its start.
        let layout = ThinLayout { cap: Cap::Butt, join: Join::Miter, miter_limit: 2.0, round_limit: 1.05 };
        let (u, a) = ([1.0, 0.0], [0.0, 0.0]);
        let quad = |length: f64| {
            let b = [length, 0.0];
            let end = make_join(b, u, [0.0, 1.0], layout, 1.5).0;
            twisted_quad(a, b, u, u, make_cap(a, u, false, Cap::Butt, 1.5), end, 1.5)
        };
        assert!(quad(2.0).is_none());
        assert_points(&quad(1.0).unwrap(), &[[0.0, 1.5], [0.0, -1.5], [-0.5, 1.5], [2.5, -1.5]]);
    }

    #[test]
    fn simplified_lines_keep_hairpins_and_small_rings() {
        let simplify = |points: &[[f64; 2]]| {
            let mut s = Scratch::default();
            points.iter().for_each(|&p| s.push_pt(p));
            s.simplify(0.05);
            s.pts
        };
        assert_eq!(simplify(&[[0., 0.], [1., 0.], [3., 0.], [2., 0.]]), [[0., 0.], [3., 0.], [2., 0.]]);
        // With two segments left, a ring would no longer join up at its first point.
        let ring = [[0., 0.], [0.3, 0.02], [0.6, 0.], [0.3, -0.02], [0., 0.]];
        assert_eq!(simplify(&ring), ring);
        let square = [[0., 0.], [0.5, 0.], [1., 0.], [1., 1.], [0., 1.], [0., 0.]];
        assert_eq!(simplify(&square), [[0., 0.], [1., 0.], [1., 1.], [0., 1.], [0., 0.]]);
    }

    #[test]
    fn paired_endpoint_clips_match_pixel_centers() {
        let mut clips = vec![EndClip::None];
        for dir in [[1., 0.], [-1., 0.], [0., 1.], [-0., -1.], [0.3, -0.7], [-1e-14, 1.]] {
            for x in [5.5_f64.next_down(), 5.5, 5.5_f64.next_up(), 6.5, 12.5, 19.5] {
                for include in [false, true] {
                    clips.push(EndClip::half_plane([x, 2.5], dir, include));
                }
            }
        }
        for &start in &clips {
            for &end in &clips {
                for cy in [1.5, 2.5, 3.5] {
                    for width in [1, 2, 3, 4, 7, 8, 9, 16, 31] {
                        let (mut lo, mut hi) = (4, 4 + width);
                        for (clip, is_end) in [(start, false), (end, true)] {
                            if lo >= hi {
                                break;
                            }
                            if let EndClip::HalfPlane { origin, dir, include_zero } = clip {
                                (lo, hi) = clip_half_plane(lo, hi, cy, origin, dir, is_end, include_zero);
                            }
                        }
                        for x in 4..4 + width {
                            let inside = |clip, is_end: bool| {
                                let EndClip::HalfPlane { origin, dir, include_zero } = clip else { return true };
                                let dot = (x as f64 + 0.5 - origin[0]) * dir[0] + (cy - origin[1]) * dir[1];
                                if dot == 0.0 {
                                    include_zero
                                } else if is_end {
                                    dot < 0.0
                                } else {
                                    dot > 0.0
                                }
                            };
                            assert_eq!((lo..hi).contains(&x), inside(start, false) && inside(end, true));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn half_plane_spans_match_pixel_centers() {
        let check = |origin: [f64; 2], dir: [f64; 2], cy: f64, is_end, include_zero| {
            for (x0, x1) in [(3, 8), (8, 9), (9, 14), (0, 17), (0, 512)] {
                let (lo, hi) = clip_half_plane(x0, x1, cy, origin, dir, is_end, include_zero);
                for x in x0..x1 {
                    let s = (x as f64 + 0.5 - origin[0]) * dir[0] + (cy - origin[1]) * dir[1];
                    let inside = if is_end { s < 0.0 } else { s > 0.0 };
                    assert_eq!(
                        (lo..hi).contains(&x),
                        inside || (s == 0.0 && include_zero),
                        "{origin:?} {dir:?} at ({x}, {cy}) end={is_end} include_zero={include_zero}"
                    );
                }
            }
        };
        for dir in [[1.0, 0.0], [-1.0, 0.0], [0.0, 1.0], [0.0, -1.0], [0.3, -0.7], [-1e-14, 1.0]] {
            for ox in [8.5_f64.next_down(), 8.5, 8.5_f64.next_up()] {
                for cy in [1.5, 4.5, 7.5] {
                    for (is_end, include_zero) in [(false, false), (false, true), (true, false), (true, true)] {
                        check([ox, 4.5], dir, cy, is_end, include_zero);
                    }
                }
            }
        }
    }

    #[test]
    fn half_plane_join_partitions_every_row_without_overlap_or_gap() {
        let angles: &[(f64, f64)] = &[
            (0.0, 1.0),
            (0.0, 0.5),
            (0.3, 1.9),
            (1.2, -0.7),
            (-2.1, 0.8),
            (0.0, std::f64::consts::FRAC_PI_2),
            (std::f64::consts::FRAC_PI_4, -std::f64::consts::FRAC_PI_4),
            (0.0, 3.0),
        ];
        for &(a0, a1) in angles {
            let u0 = [a0.cos(), a0.sin()];
            let u1 = [a1.cos(), a1.sin()];
            let origin = [10.5, 10.5];
            let bx = u0[0] + u1[0];
            let by = u0[1] + u1[1];

            let end_inc = bx > 0.0 || (bx == 0.0 && by > 0.0);
            for y in 0..20 {
                let cy = y as f64 + 0.5;
                let (e0, e1) = clip_half_plane(0, 20, cy, origin, [bx, by], true, end_inc);
                let (s0, s1) = clip_half_plane(0, 20, cy, origin, [bx, by], false, !end_inc);
                for x in 0..20 {
                    let in_end = x >= e0 && x < e1;
                    let in_start = x >= s0 && x < s1;
                    assert_ne!(in_end, in_start, "overlap or gap at ({x},{y}) for ({a0},{a1})");
                }
            }
        }
    }

    #[test]
    fn shifted_lines_reenter_the_clip_with_their_original_joins() {
        // Both endpoints of a crossing can be outside. The next visible segment
        // must still meet the previous one, also when the path closes at a seam.
        let path = [[4., 8.], [6., 14.], [58., 18.], [56., 30.], [54., 32.], [8., 42.], [4., 8.]];
        for join in [Join::Miter, Join::Round, Join::Bevel] {
            for closed in [false, true] {
                for by in [-2., 2.] {
                    let draw = |cull: bool| {
                        let mut target = Target::new(64, 48);
                        let layout = ThinLayout { cap: Cap::Butt, join, miter_limit: 4., round_limit: 1.05 };
                        let shift = Shift { by, axis: [1., 0.], corner: 15. };
                        let mut painter = PathPainter::new([20, 4, 44, 44], layout, [1.; 4], 1.5, 1., shift, false);
                        if !cull {
                            // Keep the pixel clip but let every segment reach the rasterizer.
                            painter.clip_f = [0., 0., 64., 48.];
                        }
                        let mut scratch = Scratch::default();
                        scratch.pts.extend_from_slice(&path);
                        painter.draw_path(&mut target, None, closed, &mut scratch, None);
                        target.px
                    };
                    let expected = draw(false);
                    assert!(expected.iter().any(|p| p[3] != 0));
                    assert_eq!(draw(true), expected);
                }
            }
        }
    }

    #[test]
    fn pan_stroke_coverage_is_independent_of_the_clip_start() {
        for c in [[1.; 4], [0.5, 0.25, 0.75, 0.5]] {
            for path in [[[1.25, 5.25], [511.5, 5.75]], [[1.25, 16.0], [511.5, 16.0]], [[1.25, 5.25], [511.5, 25.75]]] {
                let draw = |x| {
                    let mut t = Target::new(512, 32);
                    let layout = ThinLayout { cap: Cap::Round, join: Join::Round, miter_limit: 2.0, round_limit: 1.05 };
                    let painter = PathPainter::new([x, 0, 512, 32], layout, c, 3.5, 1., Shift::default(), true);
                    let mut scratch = Scratch::default();
                    scratch.pts.extend_from_slice(&path);
                    painter.draw_path(&mut t, None, false, &mut scratch, None);
                    t.px
                };
                let full = draw(0);
                assert!(full.iter().any(|p| (1..255).contains(&p[3])));
                for x in [17, 83, 255, 507] {
                    let clipped = draw(x);
                    for y in 0..32 {
                        let span = y * 512 + x..(y + 1) * 512;
                        assert_eq!(full[span.clone()], clipped[span], "c={c:?} path={path:?} clip at {x}, row {y}");
                    }
                }
            }
        }
    }

    #[test]
    fn skipping_core_steps_preserves_rounding_across_exponents_and_ties() {
        for start in [0., 1., 1.0000001, 1.9999999, 8., -3.125, f32::MIN_POSITIVE] {
            for step in [0.0002, 0.01, f32::EPSILON * 1.5, f32::EPSILON * 2.5, 1e-25, 1e-41] {
                for step in [step, -step] {
                    let mut expected = start;
                    for count in 1..=8192 {
                        expected += step;
                        if matches!(count, 31 | 32 | 33 | 129 | 1024 | 8192) {
                            assert_eq!(advance_perp(start, step, count), expected, "{start} {step} {count}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn short_and_long_body_spans_match_pixel_steps() {
        let layout = ThinLayout { cap: Cap::Butt, join: Join::Miter, miter_limit: 2.0, round_limit: 1.05 };
        let occ: Vec<_> = (0..64).map(|i| (i % 3) as u8).collect();
        for color in [[0.2, 0.5, 0.8, 1.0], [0.1, 0.2, 0.3, 0.5]] {
            let painter = PathPainter::new([0, 0, 64, 1], layout, color, 3.5, 1.0, Shift::default(), false);
            let paint = &painter.paint;
            for len in [1, 7, 8, 15, 16, 23, 24, 25, 64] {
                for step in [-0.31, 0.17, 0.31] {
                    let start = -step * len as f32 * 0.5;
                    let mut actual = vec![[23, 37, 67, 128]; len];
                    let mut expected = actual.clone();
                    shade_body_fringe::<true>(&mut expected, &occ[..len], 1, start, step, paint);
                    shade_body_span::<true>(&mut actual, &occ[..len], 1, None, 0, 0, start, step, paint);
                    assert_eq!(actual, expected, "len={len}, step={step}, color={color:?}");
                }
            }
        }
    }

    #[test]
    fn shallow_core_matches_repeated_scalar_steps() {
        let layout = ThinLayout { cap: Cap::Round, join: Join::Round, miter_limit: 2.0, round_limit: 1.05 };
        let painter = PathPainter::new([0, 0, 8192, 1], layout, [1.; 4], 13.5, 1., Shift::default(), false);
        // Repeated f32 addition can cross the edge before the analytical intersection.
        for (start, step) in [(10.86168, 0.0002), (-10.86168, -0.0002), (0., 1e-25)] {
            let mut actual = vec![[0; 4]; 8192];
            let mut expected = actual.clone();
            shade_body_fringe::<false>(&mut expected, &[], 0, start, step, &painter.paint);
            shade_body_span::<false>(&mut actual, &[], 0, None, 0, 0, start, step, &painter.paint);
            for (x, (a, b)) in actual.iter().zip(&expected).enumerate() {
                assert_eq!(a, b, "x={x}, step={step}");
            }
        }
    }

    #[test]
    fn simd_const_span_matches_scalar_const_blender() {
        for c in [[0.2, 0.5, 0.8, 1.0], [0.4, 0.1, 0.3, 0.5], [0.9, 0.6, 0.1, 0.75]] {
            let paint = SegPaint {
                color: c,
                stable: false,
                outset: 3.5,
                outset_f: 3.5,
                outset_sq: 12.25,
                inner_r: 2.5,
                inv_blur: 1.0,
                opaque_px: raster::opaque_pixel(c),
                blender: Blender::new(c),
                clip: [0, 0, 32, 1],
            };
            let base: Vec<[u8; 4]> = (0..19)
                .map(|i| [(i * 13) as u8, (i * 29 + 7) as u8, (i * 53 + 11) as u8, (i * 17 + 40) as u8])
                .collect();
            let occ: Vec<u8> = (0..19).map(|i| (i % 5) as u8).collect();
            for alpha in [0.15_f32, 0.5, 0.85, 1.0] {
                let cb = paint.blender.prepare(alpha);
                for cull in [false, true] {
                    let mut actual = base.clone();
                    let mut expected = base.clone();
                    if cull {
                        blend_const_span::<true>(&mut actual, &occ, 2, alpha, &paint);
                        for (px, &o) in expected.iter_mut().zip(&occ) {
                            if o <= 2 {
                                *px = cb.blend(*px);
                            }
                        }
                    } else {
                        blend_const_span::<false>(&mut actual, &[], 2, alpha, &paint);
                        for px in &mut expected {
                            *px = cb.blend(*px);
                        }
                    }
                    assert_eq!(actual, expected, "c={c:?} alpha={alpha} cull={cull}");
                }
            }
        }
    }

    #[test]
    fn translucent_join_has_no_double_blended_pixels() {
        // A 90-degree polyline with 0.5 opacity should never exceed alpha ~128 anywhere.
        let mut t = Target::new(32, 32);
        let layout = ThinLayout { cap: Cap::Round, join: Join::Round, miter_limit: 2.0, round_limit: 1.05 };
        let c = [0.5, 0.0, 0.0, 0.5];
        let painter = PathPainter::new([0, 0, 32, 32], layout, c, 2.5, 1.0, Shift::default(), false);
        let mut scratch = Scratch::default();
        scratch.pts.extend_from_slice(&[[6.0, 16.0], [16.0, 16.0], [16.0, 26.0]]);
        painter.draw_path(&mut t, None, false, &mut scratch, None);
        let max_a = t.px.iter().map(|p| p[3]).max().unwrap();
        assert_eq!(max_a, 128, "translucent join double-blended: max alpha = {max_a}");
    }

    #[test]
    fn blender_matches_raster_blend_pixel() {
        let colors = [[0.2, 0.5, 0.8, 1.0], [0.4, 0.1, 0.3, 0.5], [0.0, 0.0, 0.0, 0.25]];
        let dests = [[0, 0, 0, 0], [255, 255, 255, 255], [40, 120, 200, 180], [17, 99, 201, 255]];
        for c in colors {
            let b = Blender::new(c);
            for d in dests {
                for step in 1..=10 {
                    let alpha = step as f32 / 10.0;
                    let actual = b.blend(d, alpha);
                    let expected = raster::blend_pixel(d, c.map(|k| k * alpha));
                    for ch in 0..4 {
                        assert!(
                            actual[ch].abs_diff(expected[ch]) <= 1,
                            "c={c:?} d={d:?} alpha={alpha} actual={actual:?} expected={expected:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn half_plane_keeps_the_pixels_inside() {
        // Steep, nearly horizontal and nearly vertical directions, and cuts far from the span.
        let slopes = [0., 1e-300, 1e-12, 1e-6, 0.01, 0.3, 0.7, 1., 1e6];
        for (i, &a) in slopes.iter().enumerate() {
            for &b in &slopes[i.min(1)..] {
                for dir in [[a, b], [-a, b], [a, -b], [-a, -b], [b, a], [-b, a]] {
                    for x in [-1e9, -3., 0.5, 4., 7.25, 12.5, 40., 1e9] {
                        for (is_end, zero, cy) in
                            [(false, false, 0.5), (false, true, 3.5), (true, false, 3.5), (true, true, 9.5)]
                        {
                            for (rx0, rx1) in [(0, 1), (3, 5), (0, 30)] {
                                let sign = if is_end { -1. } else { 1. };
                                let inside = |px: &usize| {
                                    let s = (*px as f64 + 0.5 - x) * (sign * dir[0]) + (cy - 3.5) * (sign * dir[1]);
                                    if zero { s >= 0. } else { s > 0. }
                                };
                                let (lo, hi) = clip_half_plane(rx0, rx1, cy, [x, 3.5], dir, is_end, zero);
                                let expected: Vec<_> = (rx0..rx1).filter(inside).collect();
                                assert_eq!((lo..hi).collect::<Vec<_>>(), expected, "{dir:?} {x} {cy} {rx0}..{rx1}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn const_blender_matches_blender() {
        let colors = [[0.2, 0.5, 0.8, 1.0], [0.4, 0.1, 0.3, 0.5], [0.9, 0.6, 0.1, 1.25]];
        let dests = [[0, 0, 0, 0], [255, 255, 255, 255], [40, 120, 200, 180], [17, 99, 201, 255]];
        for c in colors {
            let b = Blender::new(c);
            for step in 1..=10 {
                let alpha = step as f32 / 10.0;
                let cb = b.prepare(alpha);
                for d in dests {
                    assert_eq!(cb.blend(d), b.blend(d, alpha));
                }
            }
        }
    }

    #[test]
    fn unshifted_segment_cull_matches_uncull_on_reentry() {
        let path = [[4., 8.], [6., 14.], [58., 18.], [56., 30.], [54., 32.], [8., 42.], [4., 8.]];
        for join in [Join::Miter, Join::Round, Join::Bevel] {
            for closed in [false, true] {
                let draw = |cull_segments: bool| {
                    let mut target = Target::new(64, 48);
                    let layout = ThinLayout { cap: Cap::Round, join, miter_limit: 4., round_limit: 1.05 };
                    let mut painter = PathPainter::new(
                        [20, 4, 44, 44],
                        layout,
                        [1., 0.5, 0.25, 0.75],
                        2.5,
                        1.,
                        Shift::default(),
                        false,
                    );
                    if !cull_segments {
                        painter.clip_f = [0., 0., 64., 48.];
                    }
                    let mut scratch = Scratch::default();
                    scratch.pts.extend_from_slice(&path);
                    painter.draw_path(&mut target, None, closed, &mut scratch, None);
                    target.px
                };
                let expected = draw(false);
                assert!(expected.iter().any(|p| p[3] != 0));
                assert_eq!(draw(true), expected);
            }
        }
    }

    #[test]
    fn dash_exact_cutoffs_match_coverage() {
        for round in [false, true] {
            let dash = super::super::line::Dash::from_dasharray(&[2.0, 1.5, 0.5, 2.0], round);
            for gamma in [0.0_f32, 0.001, 0.05, 0.15, 0.49, 0.6] {
                let (e0, e1, cut_lo, cut_hi) = super::super::line::Dash::exact_cutoffs(gamma);
                for i in -20..280 {
                    let phase = i as f32 / 127.0;
                    for across in [-1.0_f32, -0.5, 0.0, 0.37, 1.0] {
                        let expected = dash.coverage(phase, across, gamma);
                        let actual = if dash.is_flat() {
                            dash.coverage_flat_exact(phase, e0, e1, cut_lo, cut_hi)
                        } else {
                            dash.coverage_round_exact(phase, across, e0, e1, cut_lo, cut_hi)
                        };
                        assert_eq!(
                            actual.to_bits(),
                            expected.to_bits(),
                            "round={round} gamma={gamma} phase={phase} across={across}: {actual} != {expected}"
                        );
                    }
                }
            }
        }
    }
}
