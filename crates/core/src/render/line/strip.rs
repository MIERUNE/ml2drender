//! Triangle strips of tessellated lines: the vertex shader for each kind of view, and the fragment shader.

use super::atlas::{Dash, Gradient};
use super::solid::{SolidStrip, solid_line_mask};
use super::style::{LinePaint, LineStyle};
use super::tessellate::{EXTRUDE_SCALE, LineSlice, P, Vertex, mag, offset_distances_into, sub};
use super::tile::LineTile;
use super::warped::edge_anchored_into;
use crate::render::line_segment::Blender;
use crate::render::raster::{self, Mask, Rgba, Target};
use crate::render::{
    BENT_MIN, BucketFeature, EXTENT, RotationGrid, SMOOTH_BUFFER, bent, coordinates, outside_clip_padded, pattern,
    tilted,
};
#[cfg(simd)]
use crate::render::{v128::*, x4};
use crate::reproject::Warp;
use crate::sprite::StyleImage;

/// Buffers reused across the tessellated features of one layer.
#[derive(Default)]
pub(super) struct VertexScratch {
    screen: Vec<P>,
    /// Tile x of each vertex once extruded, for tiles cut at the antimeridian.
    extruded_x: Vec<f32>,
    /// The vertices of a view from a tilted camera.
    tilted: Vec<TiltedVertex>,
    // Tile position, projected position and distance along the projected line in device pixels.
    pub(super) points: Vec<(P, P, f64)>,
    starts: Vec<usize>,
    point_of: Vec<u32>,
    broken: Vec<bool>,
    turns: Vec<(f64, f64)>,
    pub(super) along: Vec<f64>,
    pub(super) along_anchors: Vec<f64>,
    dash_shift: Vec<f64>,
}

/// The rotation (sin, cos) from tile to screen of a line at each of its `points` (tile and projected
/// position). It follows the line itself: a projection that is not conformal turns every direction
/// differently, and a line widened along the turned tile normal would be too thin.
pub(super) fn line_rotations<T>(points: &[(P, P, T)], fallback: &RotationGrid, out: &mut Vec<(f64, f64)>) {
    // The directions of the segment from `a` to `b` in both spaces.
    let step = |a: &(P, P, T), b: &(P, P, T)| {
        let unit = |a: P, b: P| {
            let d = [b[0] - a[0], b[1] - a[1]];
            let l = (d[0] * d[0] + d[1] * d[1]).sqrt();
            (l > 0.0 && l.is_finite()).then(|| [d[0] / l, d[1] / l])
        };
        unit(a.0, b.0).zip(unit(a.1, b.1))
    };
    let segments = points.len().saturating_sub(1);
    let closed = segments > 1 && points[0].0 == points[segments].0;
    out.clear();
    let mut before = if closed { step(&points[segments - 1], &points[segments]) } else { None };
    for (i, p) in points.iter().enumerate() {
        let after = match points.get(i + 1) {
            Some(q) => step(p, q),
            None if closed => step(&points[0], &points[1]),
            None => None,
        };
        // Between both segments at a join, unless it turns back.
        let both = before
            .zip(after)
            .map(|((t0, s0), (t1, s1))| ([t0[0] + t1[0], t0[1] + t1[1]], [s0[0] + s1[0], s0[1] + s1[1]]));
        let long = |v: P| v[0] * v[0] + v[1] * v[1] > 0.01;
        out.push(match both.filter(|&(t, s)| long(t) && long(s)).or(after).or(before) {
            Some((t, s)) => {
                let (sin, cos) = (t[0] * s[1] - t[1] * s[0], t[0] * s[0] + t[1] * s[1]);
                let l = (sin * sin + cos * cos).sqrt();
                (sin / l, cos / l)
            }
            None => fallback.at(p.0),
        });
        before = after;
    }
}

/// A translation turns with the map, independently of the line's direction.
#[inline]
pub(super) fn screen_translation(tr: P, grid: &RotationGrid, pos: P) -> P {
    if tr == [0., 0.] {
        return tr;
    }
    let (sin, cos) = grid.at(pos);
    [tr[0] * cos - tr[1] * sin, tr[0] * sin + tr[1] * cos]
}

/// Rotate the offset with the projected line, then apply both shifts in output pixels.
#[inline]
pub(super) fn shifted_point(c: P, [ox, oy]: P, (sin, cos): (f64, f64), [tx, ty]: P, dpr: f64) -> P {
    [c[0] + (ox * cos - oy * sin + tx) * dpr, c[1] + (ox * sin + oy * cos + ty) * dpr]
}

#[cfg(test)]
thread_local! {
    /// Draw also what the picture does not show, and every stroke as if it had a pattern: what tests compare with.
    pub(super) static KEEP_HIDDEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Draw also thin strokes under a tilted camera from triangles.
    pub(super) static TRIANGLES_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn keeps_hidden() -> bool {
    #[cfg(test)]
    return KEEP_HIDDEN.get();
    #[cfg(not(test))]
    false
}

/// A vertex of a strip that gets closer to the camera along its way.
#[derive(Clone, Copy)]
struct TiltedVertex {
    /// In front of the division by w.
    clip: [f64; 3],
    /// Positive in front of the horizon and in front of the camera.
    inside: [f64; 2],
    /// How many times longer the stroke is on the map than on the screen (`v_gamma_scale`).
    squeeze: f64,
    /// A bit for each side of the picture, the horizon and the camera, that the vertex is past.
    past: u8,
}

/// The stroke of a feature, in pixels from its centre line.
pub(super) struct Stroke {
    pub(super) offset: f64,
    pub(super) outset: f64,
    pub(super) inset: f64,
    /// The width of its soft edge.
    pub(super) blur: f64,
}

impl Stroke {
    pub(super) fn new([width, gap, offset, blur]: [f64; 4], dpr: f64) -> Self {
        let aa = 1.0 / dpr / 2.0;
        let gapwidth = gap / 2.0;
        let halfwidth = width / 2.0;
        Self {
            offset: -offset,
            outset: gapwidth
                + halfwidth * if gapwidth > 0.0 { 2.0 } else { 1.0 }
                + if halfwidth == 0.0 { 0.0 } else { aa },
            inset: gapwidth + if gapwidth > 0.0 { aa } else { 0.0 },
            blur: blur + 1.0 / dpr,
        }
    }

    /// Whether the shading can hold its size. Infinities turn into NaN coverage, which would erase
    /// what lies below.
    pub(super) fn fits_f32(&self) -> bool {
        [self.outset, self.inset, self.blur].iter().all(|&v| (v as f32).is_finite())
    }

    /// How far a vertex is from the centre line.
    #[inline(always)]
    pub(super) fn extrude(&self, v: &Vertex) -> P {
        let [nx, ny] = self.shift(v);
        let [ex, ey] = v.extrude.map(|e| e as f64 / EXTRUDE_SCALE);
        [nx + self.outset * ex, ny + self.outset * ey]
    }

    /// How far the middle of the stroke is from the centre line at a vertex.
    #[inline(always)]
    fn shift(&self, v: &Vertex) -> P {
        let normal_y = if v.up() { 1.0 } else { -1.0 };
        v.offset.map(|o| self.offset * (o as f64 / EXTRUDE_SCALE) * normal_y)
    }
}

/// What repeats along a stroke.
struct Texture<'a> {
    pattern: Option<&'a StyleImage>,
    /// A dash with gaps and the softness of its edges.
    dash: Option<(&'a Dash, f32)>,
    /// Repeats per tile unit, or 0 for a solid line.
    scale_x: f64,
}

/// Whether a position is in the part of a tile that its smooth projection covers.
#[inline]
fn near_tile([x, y]: P) -> bool {
    let near = -SMOOTH_BUFFER..=EXTENT + SMOOTH_BUFFER;
    near.contains(&x) && near.contains(&y)
}

/// Fast path for dashed triangle strips without patterns, gradients or antimeridian cuts:
/// pairs consecutive straight triangles into `QuadSetup<2>` (`[up, tex_x]`), skips `sqrt`,
/// skips `Dash::coverage` outside the stroke and skips blending inside dash gaps.
struct DashStrip<'a> {
    mask: Option<&'a Mask>,
    dash: &'a Dash,
    e0_255: f32,
    inv_span_255: f32,
    outset: f32,
    inset_m_blur: f32,
    inv_blur: f32,
    #[cfg(simd)]
    c4: [crate::render::v128::v128; 4],
    #[cfg(simd)]
    cutoff_u8: crate::render::v128::v128,
    opaque: Option<[u8; 4]>,
    blender: Blender,
    pending: Option<([usize; 3], [P; 3], [[f32; 2]; 3])>,
}

impl<'a> DashStrip<'a> {
    fn new(mask: Option<&'a Mask>, dash: &'a Dash, gamma: f32, c: Rgba, stroke: &Stroke) -> Option<Self> {
        let [outset, inset, blur] = [stroke.outset, stroke.inset, stroke.blur].map(|v| v as f32);
        if !c.iter().all(|v| (0.0..=1.0).contains(v)) || !blur.is_normal() || blur <= 0.0 {
            return None;
        }
        let span = (0.5 + gamma) - (0.5 - gamma);
        if !span.is_normal() || span <= 0.0 {
            return None;
        }
        let e0_255 = (0.5 - gamma) * 255.0;
        #[cfg(simd)]
        let cutoff_u8 = {
            let lo_u8 = if e0_255 > 0.0 { (e0_255.ceil() as i32 - 1).clamp(0, 255) as u8 } else { 0 };
            crate::render::v128::u8x16_splat(crate::render::v128::hoist(lo_u8))
        };
        Some(Self {
            mask,
            dash,
            e0_255,
            inv_span_255: 1.0 / (span * 255.0),
            outset,
            inset_m_blur: inset - blur,
            inv_blur: 1.0 / blur,
            #[cfg(simd)]
            c4: c.map(|v| crate::render::v128::f32x4_splat(crate::render::v128::hoist(v))),
            #[cfg(simd)]
            cutoff_u8,
            opaque: raster::opaque_pixel(c),
            blender: Blender::new(c),
            pending: None,
        })
    }

    fn draw_triangle(&self, target: &mut Target, tri: [P; 3], vary: [[f32; 2]; 3]) {
        let Some((setup, gx, gy)) = raster::triangle_setup(target.clip, tri, vary) else { return };
        let p0 = tri[0];
        let v0 = vary[0];
        setup.runs(|y, x0, x1| {
            let dy = y as f64 + 0.5 - p0[1];
            let plane =
                raster::RowPlane { row: [v0[0] as f64 + gy[0] * dy, v0[1] as f64 + gy[1] * dy], gx, p0x: p0[0] };
            self.span(target, y, x0..x1, plane);
        });
    }

    fn draw_quad(&self, target: &mut Target, quad: [P; 4], a: ([P; 3], [[f32; 2]; 3]), b: ([P; 3], [[f32; 2]; 3])) {
        if let Some(setup) = raster::QuadSetup::new(target.clip, quad, a, b) {
            setup.setup.runs(|y, x0, x1| {
                let (cut, l, r) = setup.row(y, x0, x1);
                if x0 < cut {
                    self.span(target, y, x0..cut, l);
                }
                if cut < x1 {
                    self.span(target, y, cut..x1, r);
                }
            });
        }
    }

    #[inline]
    fn push(&mut self, target: &mut Target, t: [usize; 3], tri: [P; 3], vary: [[f32; 2]; 3], screen: &[P]) {
        // Pairing triangles into a `QuadSetup<2>` only pays off once strokes are wide enough that
        // saved edge-cut work exceeds quad/diagonal setup cost (e.g., narrow globe dashed lines).
        if self.outset < 3.0 {
            self.draw_triangle(target, tri, vary);
            return;
        }
        if let Some((before, first_tri, first_v)) = self.pending
            && let Some(quad) = raster::convex_quad(before, t, screen)
        {
            self.pending = None;
            self.draw_quad(target, quad, (first_tri, first_v), (tri, vary));
            return;
        }
        self.flush(target);
        self.pending = Some((t, tri, vary));
    }

    #[inline]
    fn flush(&mut self, target: &mut Target) {
        if let Some((_, tri, vary)) = self.pending.take() {
            self.draw_triangle(target, tri, vary);
        }
    }

    #[inline]
    fn span(&self, target: &mut Target, y: usize, xs: std::ops::Range<usize>, plane: raster::RowPlane<2>) {
        let (xs, mask) = match self.mask.and_then(|m| m.clip_run(y, xs.start, xs.end)) {
            Some(r) => (r, None),
            None => (xs, self.mask),
        };
        if xs.is_empty() {
            return;
        }
        let row_base = y * target.w;
        let cull = target.cull;
        let layer = target.layer;
        let outset = self.outset;
        let inset_m_blur = self.inset_m_blur;
        let inv_blur = self.inv_blur;
        let dash = self.dash;
        let flat = dash.is_flat();
        let e0_255 = self.e0_255;
        let inv_span_255 = self.inv_span_255;
        let opaque = self.opaque;
        let blender = &self.blender;
        let (row0, row1) = (plane.row[0], plane.row[1]);
        let (gx0, gx1) = (plane.gx[0], plane.gx[1]);
        let p0x = plane.p0x;
        let const_cov = (flat && gx1 == 0.0).then(|| dash.coverage_flat(row1 as f32, e0_255, inv_span_255));
        if const_cov == Some(0.0) {
            return;
        }
        let x = xs.start;
        #[cfg(simd)]
        let x = if mask.is_none() && xs.end - x >= 4 {
            let safe_phase = const_cov.is_some() || {
                let p_start = row1 + gx1 * (x as f64 + 0.5 - p0x);
                let p_end = row1 + gx1 * ((xs.end - 1) as f64 + 0.5 - p0x);
                p_start.abs() < 4_000_000.0 && p_end.abs() < 4_000_000.0
            };
            if safe_phase { self.span4(target, row_base, x, xs.end, plane, const_cov) } else { x }
        } else {
            x
        };
        for x in x..xs.end {
            let i = row_base + x;
            if (cull && target.occ[i] > layer) || mask.is_some_and(|m| !m.get(x, y)) {
                continue;
            }
            let dx = x as f64 + 0.5 - p0x;
            let up = (row0 + gx0 * dx) as f32;
            let d = up.abs() * outset;
            let edge_alpha = ((d - inset_m_blur).min(outset - d) * inv_blur).clamp(0.0, 1.0);
            if edge_alpha <= 0.0 {
                continue;
            }
            let cov = match const_cov {
                Some(c) => c,
                None => {
                    let tex_x = (row1 + gx1 * dx) as f32;
                    if flat {
                        dash.coverage_flat(tex_x, e0_255, inv_span_255)
                    } else {
                        dash.coverage_round(tex_x, up, e0_255, inv_span_255)
                    }
                }
            };
            if cov <= 0.0 {
                continue;
            }
            let alpha = edge_alpha * cov;
            if alpha >= 1.0
                && let Some(solid) = opaque
            {
                target.px[i] = solid;
            } else {
                target.px[i] = blender.blend(target.px[i], alpha);
            }
        }
    }

    #[cfg(simd)]
    fn span4(
        &self,
        target: &mut Target,
        row_base: usize,
        mut x: usize,
        end: usize,
        plane: raster::RowPlane<2>,
        const_cov: Option<f32>,
    ) -> usize {
        use crate::render::v128::*;
        use crate::render::x4;
        let cull = target.cull;
        let layer_v = u32x4_splat(target.layer as u32);
        let all_ones = u32x4_splat(hoist(u32::MAX));
        let zero = f32x4_splat(hoist(0.0));
        let one = f32x4_splat(hoist(1.0));
        let f255 = f32x4_splat(hoist(255.0));
        let bias = f32x4_splat(hoist(0.5_f32.next_down()));
        let mask255 = u32x4_splat(hoist(255));
        let outset_v = f32x4_splat(self.outset);
        let inset_m_blur_v = f32x4_splat(self.inset_m_blur);
        let inv_blur_v = f32x4_splat(self.inv_blur);
        let e0_v = f32x4_splat(self.e0_255);
        let inv_span_v = f32x4_splat(self.inv_span_255);
        let cutoff_positive = self.e0_255 > 0.0;
        let cutoff_u8 = self.cutoff_u8;
        #[allow(clippy::redundant_closure)]
        let const_cov_v = const_cov.map(|v| f32x4_splat(v));
        let dx0 = x as f64 + 0.5 - plane.p0x;
        let (r0, g0) = (plane.row[0], plane.gx[0]);
        let (r1, g1) = (plane.row[1], plane.gx[1]);
        let mut up_lo = f64x2(r0 + g0 * dx0, r0 + g0 * (dx0 + 1.0));
        let mut up_hi = f64x2(r0 + g0 * (dx0 + 2.0), r0 + g0 * (dx0 + 3.0));
        let up_step = f64x2_splat(4.0 * g0);
        let mut tx_lo = f64x2(r1 + g1 * dx0, r1 + g1 * (dx0 + 1.0));
        let mut tx_hi = f64x2(r1 + g1 * (dx0 + 2.0), r1 + g1 * (dx0 + 3.0));
        let tx_step = f64x2_splat(4.0 * g1);
        let dash = self.dash;
        let flat = dash.is_flat();
        let opaque = self.opaque;
        let c4 = self.c4;

        while x + 4 <= end {
            let i = row_base + x;
            let cur_up_lo = up_lo;
            let cur_up_hi = up_hi;
            let cur_tx_lo = tx_lo;
            let cur_tx_hi = tx_hi;
            up_lo = f64x2_add(up_lo, up_step);
            up_hi = f64x2_add(up_hi, up_step);
            tx_lo = f64x2_add(tx_lo, tx_step);
            tx_hi = f64x2_add(tx_hi, tx_step);
            x += 4;
            let keep = if cull {
                let k = u32x4_le(x4::occlusion4(target, i), layer_v);
                if !v128_any_true(k) {
                    continue;
                }
                k
            } else {
                all_ones
            };
            let cur_up =
                u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(cur_up_lo), f32x4_demote_f64x2_zero(cur_up_hi));
            let d = f32x4_mul(f32x4_abs(cur_up), outset_v);
            let edge_alpha = f32x4_clamp01(
                f32x4_mul(f32x4_pmin(f32x4_sub(d, inset_m_blur_v), f32x4_sub(outset_v, d)), inv_blur_v),
                zero,
                one,
            );
            let draw = v128_and(keep, f32x4_gt(edge_alpha, zero));
            if !v128_any_true(draw) {
                continue;
            }
            let cov = match const_cov_v {
                Some(cc) => cc,
                None => {
                    let tex_x = u32x4_shuffle::<0, 1, 4, 5>(
                        f32x4_demote_f64x2_zero(cur_tx_lo),
                        f32x4_demote_f64x2_zero(cur_tx_hi),
                    );
                    if flat {
                        dash.coverage_flat4(tex_x, e0_v, inv_span_v)
                    } else {
                        let Some(c) = dash.coverage_round4(tex_x, cur_up, e0_v, inv_span_v, cutoff_positive, cutoff_u8)
                        else {
                            continue;
                        };
                        c
                    }
                }
            };
            let alpha = f32x4_mul(edge_alpha, cov);
            let draw = v128_and(draw, f32x4_gt(alpha, zero));
            if v128_any_true(draw) {
                if let Some(solid) = opaque
                    && u32x4_all_true(v128_and(draw, f32x4_ge(alpha, one)))
                {
                    target.px[i..i + 4].fill(solid);
                } else {
                    x4::blend_unit4(target, i, c4.map(|ch| f32x4_mul(ch, alpha)), draw, one, f255, bias, mask255);
                }
            }
        }
        x
    }
}

/// Draws the triangle strips of a tile.
pub(super) struct StripPainter<'a, W> {
    style: &'a LineStyle<'a>,
    tile: &'a LineTile<'a>,
    to_world: W,
    solid_mask: Option<&'a Mask>,
    /// Pixels at the integer zoom per tile unit.
    pub(super) tileratio: f64,
    gradient: Option<Gradient>,
    globe: Option<&'a Warp>,
    /// The tile x inside the world, for tiles cut at the antimeridian.
    world_x: Option<[f32; 2]>,
    /// Whether to measure also what the camera does not show.
    pub(super) whole: bool,
}

impl<'a, W: Fn(P) -> P> StripPainter<'a, W> {
    pub(super) fn new(
        style: &'a LineStyle<'a>,
        tile: &'a LineTile<'a>,
        clip: [usize; 4],
        to_world: W,
        gradient: Option<Gradient>,
    ) -> Self {
        let tf = tile.tf;
        let warp = style.ctx.transform.warp();
        Self {
            style,
            tile,
            to_world,
            solid_mask: solid_line_mask(tf.mask, clip),
            tileratio: super::style::dash_along_scale(style.ctx.transform.zoom, &tf.tile),
            gradient,
            globe: warp.filter(|w| w.is_globe()),
            world_x: warp.and_then(|w| w.world_range(&tf.tile)).map(|r| r.map(|x| x as f32)),
            whole: false,
        }
    }

    /// Draw a feature. `warped` is set in projected views: a lazy getter for the tile's rotation
    /// grid (only built when a conformal affine cannot replace `line_rotations`), and the
    /// coordinates of the vertices if they are kept.
    #[expect(clippy::too_many_arguments)]
    pub(super) fn draw(
        &self,
        target: &mut Target,
        scratch: &mut VertexScratch,
        f: &BucketFeature,
        paint: LinePaint,
        dash: Option<&Dash>,
        b: LineSlice<'_>,
        warped: Option<(&mut impl FnMut() -> std::rc::Rc<RotationGrid>, Option<impl Iterator<Item = P>>)>,
    ) {
        let dpr = self.style.dpr;
        let Some(texture) = self.texture(f, paint.width, dash) else { return };
        let stroke = Stroke::new(paint.stroke(), dpr);
        if !stroke.fits_f32() {
            return;
        }
        let Some((has_along, has_dash_shift)) = self.prepare(scratch, &stroke, b, warped, &texture) else { return };
        let scratch = &*scratch;
        // A part far along a `lineMetrics` line leaves too few bits of f32 for the position in a repeat.
        let repeats = if b.vertices.is_empty() { 0.0 } else { (b.linesofar(0) * texture.scale_x).floor() };
        let texture_x = |i: usize| {
            let x = if has_along {
                scratch.along[scratch.point_of[i] as usize]
            } else {
                b.linesofar(i) * texture.scale_x - repeats
            };
            (x - if has_dash_shift { scratch.dash_shift[i] } else { 0.0 }) as f32
        };
        if scratch.tilted.is_empty() {
            self.fill(target, &stroke, &paint, &texture, b, texture_x, scratch);
        } else {
            self.fill_tilted(target, &stroke, &paint, &texture, b, texture_x, scratch);
        }
    }

    // Both backends need the same extruded vertices, discontinuities and dash phase.
    fn prepare(
        &self,
        scratch: &mut VertexScratch,
        stroke: &Stroke,
        b: LineSlice<'_>,
        warped: Option<(&mut impl FnMut() -> std::rc::Rc<RotationGrid>, Option<impl Iterator<Item = P>>)>,
        texture: &Texture,
    ) -> Option<(bool, bool)> {
        let LineStyle { ctx, dpr, .. } = *self.style;
        scratch.tilted.clear();
        let projected = warped.is_some();
        let all_near = projected && self.tile.smooth && b.vertices.iter().all(|v| near_tile(v.pos));
        match (warped, self.globe) {
            (Some((rotations, crs)), _) => {
                self.project_warped(stroke, b, rotations, crs, texture.scale_x != 0.0, all_near, scratch)
            }
            (None, Some(warp)) => {
                if warp.tilt().is_some() {
                    if !self.project_tilted(stroke, b, warp, scratch) {
                        return None;
                    }
                } else if !self.project_globe(stroke, b, warp, scratch) {
                    return None;
                }
            }
            (None, None) => self.project_flat(stroke, b, scratch),
        }
        // In Mercator the extruded, translated vertices bound the whole strip.
        // Keep the existing smooth-tile restriction for projected views.
        if !self.whole
            && (!ctx.transform.is_projected() || all_near)
            && outside_clip_padded(&scratch.screen, self.tile.clip, 1.0 + stroke.blur as f32 as f64)
        {
            return None;
        }
        let VertexScratch { points, starts, broken, along, along_anchors, dash_shift, .. } = scratch;
        // Projected: the distance on the output, in pixels of the integer zoom like `linesofar * tileratio`.
        let has_along = projected && texture.scale_x != 0.0;
        if has_along {
            let scale = texture.scale_x / self.tileratio / dpr / self.style.zoom_scale;
            edge_anchored_into(points, starts, scale, along, along_anchors);
        }
        // Dashes are measured along the offset line, longer or shorter than the line at its turns
        // (`a_offset_distance`): the dash texture x to subtract per vertex. `offset / u_ratio` is the
        // offset in tile units; projected, it is the offset in pixels of the integer zoom.
        let has_dash_shift = texture.dash.is_some() && stroke.offset != 0.0;
        if has_dash_shift {
            let k = if has_along {
                stroke.offset / self.tileratio / self.style.zoom_scale * texture.scale_x
            } else {
                // GL JS scales tileSize by the overscale factor, so u_ratio
                // uses the canonical tile width in screen pixels.
                stroke.offset * EXTENT / ctx.tile_px(&self.tile.tf.tile) * texture.scale_x
            };
            offset_distances_into(b, !has_along, k, dash_shift);
        }
        // Projected: segments across a singularity of the projection are left out (see `bent`).
        broken.clear();
        if projected && !all_near {
            let to_screen = |q| ctx.transform.world_to_screen((self.to_world)(q));
            broken.extend(points.array_windows().map(|[a, b]| bent(to_screen, a.0, b.0, a.1, b.1, BENT_MIN)));
        }
        Some((has_along, has_dash_shift))
    }

    #[cfg(feature = "gpu-prototype")]
    #[expect(clippy::too_many_arguments)]
    pub(super) fn project_gpu(
        &self,
        scratch: &mut VertexScratch,
        f: &BucketFeature,
        dash: Option<&Dash>,
        b: LineSlice<'_>,
        rotations: &mut impl FnMut() -> std::rc::Rc<RotationGrid>,
        base: u32,
        vertices: &mut [u32],
        stride: usize,
        indices: &mut [u32],
    ) -> Option<()> {
        let paint = self.style.paint(Some(f), &self.tile.tf.tile)?;
        let texture = self.texture(f, paint.width, dash)?;
        let stroke = Stroke::new(paint.stroke(), self.style.dpr);
        if !stroke.fits_f32() || paint.width <= 0. {
            return None;
        }
        let warped = self.globe.is_none().then_some((rotations, None::<std::iter::Empty<P>>));
        let (along, shift) = self.prepare(scratch, &stroke, b, warped, &texture)?;
        let repeats = if b.vertices.is_empty() { 0. } else { (b.linesofar(0) * texture.scale_x).floor() };
        for (i, row) in vertices.chunks_exact_mut(stride).enumerate() {
            row[..2].copy_from_slice(&scratch.screen[i].map(|v| (v as f32).to_bits()));
            row[2] = 0; // The width and offset have already been applied before projection.
            if stride > 4 {
                let x = if along {
                    scratch.along[scratch.point_of[i] as usize]
                } else {
                    b.linesofar(i) * texture.scale_x - repeats
                };
                row[3] = ((x - if shift { scratch.dash_shift[i] } else { 0. }) as f32).to_bits();
                row[4] = 0;
            }
        }
        for tri in indices.as_chunks_mut::<3>().0 {
            let t = [0, 1, 2].map(|i| (tri[i] - base) as usize);
            let broken = if scratch.broken.is_empty() {
                false
            } else {
                let k = t.map(|i| scratch.point_of[i] as usize);
                let lo = *k.iter().min().unwrap();
                k.iter().any(|i| *i != lo) && scratch.broken[lo]
            };
            let outside = self.world_x.is_some_and(|[lo, hi]| {
                let x = t.map(|i| scratch.extruded_x[i]);
                x.iter().all(|v| *v < lo) || x.iter().all(|v| *v > hi)
            });
            if broken || outside || !t.iter().all(|&i| scratch.screen[i].iter().all(|v| v.is_finite())) {
                tri.fill(base);
            }
        }
        Some(())
    }

    /// What the distances of `measure` depend on, apart from the line and the scale of the camera. `None` if the
    /// feature does not show.
    #[cfg(feature = "gpu-prototype")]
    pub(super) fn measures(&self, f: &BucketFeature, dash: Option<&Dash>) -> Option<[f32; 2]> {
        let paint = self.style.paint(Some(f), &self.tile.tf.tile)?;
        let texture = self.texture(f, paint.width, dash)?;
        let stroke = Stroke::new(paint.stroke(), self.style.dpr);
        (stroke.fits_f32() && paint.width > 0.).then_some([texture.scale_x as f32, stroke.offset as f32])
    }

    /// Write how many repeats each vertex is along the line, for a shader that applies the width and the projection.
    #[cfg(feature = "gpu-prototype")]
    #[expect(clippy::too_many_arguments)]
    pub(super) fn measure(
        &self,
        scratch: &mut VertexScratch,
        f: &BucketFeature,
        dash: Option<&Dash>,
        b: LineSlice<'_>,
        rotations: &mut impl FnMut() -> std::rc::Rc<RotationGrid>,
        vertices: &mut [u32],
        stride: usize,
    ) -> Option<()> {
        let paint = self.style.paint(Some(f), &self.tile.tf.tile)?;
        let texture = self.texture(f, paint.width, dash)?;
        let stroke = Stroke::new(paint.stroke(), self.style.dpr);
        let (along, shift) =
            self.prepare(scratch, &stroke, b, Some((rotations, None::<std::iter::Empty<P>>)), &texture)?;
        for (i, row) in vertices.chunks_exact_mut(stride).enumerate() {
            let x = if along { scratch.along[scratch.point_of[i] as usize] } else { 0. };
            row[3] = ((x - if shift { scratch.dash_shift[i] } else { 0. }) as f32).to_bits();
            row[4] = 0;
        }
        Some(())
    }

    /// `None` if the image of the feature's pattern is missing, or if its dashes have no length.
    fn texture<'t>(&self, f: &BucketFeature, width: f64, dash: Option<&'t Dash>) -> Option<Texture<'t>>
    where
        'a: 't,
    {
        let Self { style, tileratio, .. } = *self;
        let tile = &self.tile.tf.tile;
        if style.has_pattern {
            let img = style.pattern(f, tile)?;
            // x = linesofar / pattern_size.x * aspect (in pattern repeats).
            let size = pattern::display_size(img);
            let aspect = size[1] as f64 / style.dash_width(f, tile, width);
            let scale_x = aspect / (size[0] as f64 / tileratio);
            return Some(Texture { pattern: Some(img), dash: None, scale_x });
        }
        let solid = Texture { pattern: None, dash: None, scale_x: 0.0 };
        let Some(dash) = dash else { return Some(solid) };
        if dash.length <= 0.0 {
            return None;
        }
        // The gradient variant of the shader omits the device pixel ratio.
        let gamma = (if self.gradient.is_some() { 1.0 } else { 1.0 / style.dpr } / dash.length) as f32;
        let width = style.dash_width(f, tile, width);
        if dash.is_solid(gamma, width as f32) {
            return Some(solid);
        }
        Some(Texture {
            pattern: None,
            dash: Some((dash, gamma / width as f32)),
            scale_x: tileratio / dash.length / width,
        })
    }

    /// Flat Mercator.
    fn project_flat(&self, stroke: &Stroke, b: LineSlice<'_>, VertexScratch { screen, .. }: &mut VertexScratch) {
        let transform = &self.style.ctx.transform;
        let tr = self.tile.tr;
        screen.clear();
        screen.extend(b.vertices.iter().map(|v| {
            let w = (self.to_world)(v.pos);
            let [ox, oy] = stroke.extrude(v);
            transform.world_to_screen([w[0] + ox + tr[0], w[1] + oy + tr[1]])
        }));
    }

    /// Globe: extrude in world space scaled by `projectLineThickness(tileY)` and project onto
    /// the sphere, matching MapLibre GL JS `line.vertex.glsl`. Returns `false` when the entire
    /// feature lies behind the horizon.
    fn project_globe(&self, stroke: &Stroke, b: LineSlice<'_>, warp: &Warp, scratch: &mut VertexScratch) -> bool {
        let VertexScratch { screen, extruded_x, .. } = scratch;
        let ctx = self.style.ctx;
        let tr = self.tile.tr;
        let clip_x = self.world_x.is_some();
        let g = warp.globeness();
        let planet_scale = warp.planet_scale();
        let ws = ctx.transform.world_size;
        let visible_world_y = warp.globe_visible_y_range().and_then(|[min_y, max_y]| {
            // `v.extrude` and `v.offset` are `i8` scaled by `EXTRUDE_SCALE`, and `cos(lat) > 0.086`
            // on clamped Mercator `y in [0, 1]`.
            let max_ext_y = (stroke.offset.abs() + stroke.outset.abs()) * (128.0 / EXTRUDE_SCALE);
            let max_dy = max_ext_y * (planet_scale / 0.08) + tr[1].abs();
            max_dy.is_finite().then_some([min_y * ws - max_dy, max_y * ws + max_dy])
        });
        if let Some([lo_world, hi_world]) = visible_world_y
            && b.bounds != [i16::MIN, i16::MIN, i16::MAX, i16::MAX]
        {
            let y_min = (self.to_world)([0.0, f64::from(b.bounds[1])])[1];
            let y_max = (self.to_world)([0.0, f64::from(b.bounds[3])])[1];
            if y_min > hi_world || y_max < lo_world {
                return false;
            }
        }
        let tile_px = ctx.tile_px(&self.tile.tf.tile);
        let cos_lut = coordinates::mercator_cos_lat_lut();
        extruded_x.clear();
        screen.clear();
        screen.extend(b.vertices.iter().map(|v| {
            let w = (self.to_world)(v.pos);
            if let Some([lo_world, hi_world]) = visible_world_y
                && (w[1] > hi_world || w[1] < lo_world)
            {
                if clip_x {
                    extruded_x.push(0.0);
                }
                return w;
            }
            let [ox, oy] = stroke.extrude(v);
            let my = (w[1] / ws).clamp(0.0, 1.0);
            let cos_lat = coordinates::mercator_cos_lat_with(cos_lut, my) as f64;
            let adj = (1.0 - g) + g * (planet_scale / cos_lat.max(1e-6));
            let dx = ox * adj + tr[0];
            let dy = oy * adj + tr[1];
            if clip_x {
                extruded_x.push((v.pos[0] + dx * EXTENT / tile_px) as f32);
            }
            [w[0] + dx, w[1] + dy]
        }));
        ctx.transform.world_to_screen_batch(screen);
        true
    }

    /// The same for a tilted camera, which may have a part of a triangle behind it. Returns `false` when the picture
    /// shows nothing of the feature.
    fn project_tilted(&self, stroke: &Stroke, b: LineSlice<'_>, warp: &Warp, scratch: &mut VertexScratch) -> bool {
        let VertexScratch { screen, extruded_x, tilted, .. } = scratch;
        let ctx = self.style.ctx;
        let tr = self.tile.tr;
        let clip_x = self.world_x.is_some();
        let ws = ctx.transform.world_size;
        let tile_px = ctx.tile_px(&self.tile.tf.tile);
        let flat = warp.globeness() == 0.0;
        let correction =
            |w: P| if flat { 1.0 } else { warp.globe_pitched_correction([0.5, (w[1] / ws).clamp(0.0, 1.0)]) };
        let at = |w: P, adj: f64, [x, y]: P| {
            let p = [(w[0] + x * adj + tr[0]) / ws, (w[1] + y * adj + tr[1]) / ws];
            warp.globe_clip_at(p).unwrap_or(([0.0, 0.0, 1.0], [-1.0; 2]))
        };
        let [left, top, right, bottom] = self.tile.clip.map(|v| v as f64);
        // The screen position is even in x / w and y / w. Without the division a side of the picture is a plane also
        // for what is behind the camera.
        let to_screen = |x, y| warp.globe_clip_to_screen([x, y, 1.0]);
        let origin = to_screen(0.0, 0.0);
        let (ex, ey) = (sub(to_screen(1.0, 0.0), origin), sub(to_screen(0.0, 1.0), origin));
        let mut all = u8::MAX;
        for v in b.vertices {
            let w = (self.to_world)(v.pos);
            let to = stroke.extrude(v);
            let adj = correction(w);
            let (clip, inside) = at(w, adj, to);
            let [x, y, cw] = clip;
            let [x, y] = [0, 1].map(|k| x * ex[k] + y * ey[k] + origin[k] * cw);
            let past = if self.whole || keeps_hidden() {
                0
            } else if inside[0].max(inside[1]) == -1.0 {
                0b11_0000
            } else {
                u8::from(x < (left - 1.0) * cw)
                    | u8::from(x > (right + 1.0) * cw) << 1
                    | u8::from(y < (top - 1.0) * cw) << 2
                    | u8::from(y > (bottom + 1.0) * cw) << 3
                    | u8::from(inside[0] <= 0.0) << 4
                    | u8::from(inside[1] <= 0.0) << 5
            };
            all &= past;
            tilted.push(TiltedVertex { clip, inside, squeeze: 1.0, past });
        }
        if all != 0 {
            return false;
        }
        // The vertices on both sides of a line have the same middle.
        let mut last = None;
        extruded_x.clear();
        screen.clear();
        for (v, t) in b.vertices.iter().zip(tilted) {
            let w = (self.to_world)(v.pos);
            let adj = correction(w);
            let (to, from) = (stroke.extrude(v), stroke.shift(v));
            let middle = match last {
                Some((pos, offset, middle)) if (pos, offset) == (v.pos, from) => middle,
                _ => at(w, adj, from).0,
            };
            last = Some((v.pos, from, middle));
            // The square root of the squares: `hypot` takes a software `fma` in WebAssembly.
            let long = mag(sub(to, from));
            let seen = mag([t.clip[0] - middle[0], t.clip[1] - middle[1]]) / t.clip[2];
            t.squeeze = if long > 0.0 && seen > 0.0 { long / seen } else { 1.0 };
            screen.push(if t.inside.iter().all(|&d| d > 0.0) {
                warp.globe_clip_to_screen(t.clip)
            } else {
                [f64::NAN; 2]
            });
            if clip_x {
                extruded_x.push((v.pos[0] + (to[0] * adj + tr[0]) * EXTENT / tile_px) as f32);
            }
        }
        true
    }

    /// Other projections: project the centre line and extrude it on the screen.
    #[expect(clippy::too_many_arguments)]
    fn project_warped(
        &self,
        stroke: &Stroke,
        b: LineSlice<'_>,
        rotations: &mut impl FnMut() -> std::rc::Rc<RotationGrid>,
        crs: Option<impl Iterator<Item = P>>,
        need_along: bool,
        all_near: bool,
        scratch: &mut VertexScratch,
    ) {
        let VertexScratch { screen, extruded_x, points, starts, point_of, turns, .. } = scratch;
        let LineStyle { ctx, dpr, .. } = *self.style;
        let LineTile { tr, quad, .. } = *self.tile;
        // Fast path for solid strokes on a smooth, locally conformal affine tile: every vertex
        // shares one rotation and needs neither `line_rotations` nor `RotationGrid`.
        if crs.is_none()
            && !need_along
            && all_near
            && self.world_x.is_none()
            && let Some(q) = quad
            && let Some((sin, cos)) = q.conformal_rotation()
        {
            let [tx, ty] = if tr == [0.0, 0.0] {
                [0.0, 0.0]
            } else {
                [(tr[0] * cos - tr[1] * sin) * dpr, (tr[0] * sin + tr[1] * cos) * dpr]
            };
            let c_dpr = cos * dpr;
            let s_dpr = sin * dpr;
            screen.clear();
            screen.reserve(b.vertices.len());
            for v in b.vertices {
                let c = q.eval(v.pos);
                let [ox, oy] = stroke.extrude(v);
                screen.push([c[0] + ox * c_dpr - oy * s_dpr + tx, c[1] + ox * s_dpr + oy * c_dpr + ty]);
            }
            return;
        }
        let rotations = rotations();
        let rotations = rotations.as_ref();
        if self.world_x.is_some() {
            let tile_px = ctx.tile_px(&self.tile.tf.tile);
            extruded_x.clear();
            extruded_x.extend(
                b.vertices.iter().map(|v| (v.pos[0] + (stroke.extrude(v)[0] + tr[0]) * EXTENT / tile_px) as f32),
            );
        }
        let mut crs = crs.zip(ctx.transform.warp()).map(|(points, warp)| (points, warp, None));
        let mut project = |pos: P| {
            if let Some((points, warp, last)) = &mut crs {
                // Paths can meet at one point, which `CrsPoints` has once.
                return match last {
                    Some((p, s)) if *p == pos => *s,
                    _ => {
                        let s = warp.crs_to_screen(points.next().expect("a CRS point for each vertex"));
                        *last = Some((pos, s));
                        s
                    }
                };
            }
            match quad {
                Some(q) if near_tile(pos) => q.eval(pos),
                _ => ctx.transform.world_to_screen((self.to_world)(pos)),
            }
        };
        // Track projected distance for dashes and patterns. Adjacent paths can share an endpoint.
        points.clear();
        starts.clear();
        point_of.clear();
        screen.clear();
        screen.reserve(b.vertices.len());
        point_of.reserve(b.vertices.len());
        for path in b.paths() {
            let start = points.len();
            starts.push(start);
            for v in path {
                match points[start..].last() {
                    Some(&(p, ..)) if p == v.pos => {}
                    last => {
                        let c = project(v.pos);
                        let d = if need_along {
                            last.map_or(0.0, |&(_, prev, d)| {
                                // Steps to or from a point off the map (not drawn) add nothing.
                                let step = ((c[0] - prev[0]).powi(2) + (c[1] - prev[1]).powi(2)).sqrt();
                                d + if step.is_finite() { step } else { 0.0 }
                            })
                        } else {
                            0.0
                        };
                        points.push((v.pos, c, d));
                    }
                }
                point_of.push(points.len() as u32 - 1);
            }
            line_rotations(&points[start..], rotations, turns);
            let mut shift = None;
            for (v, &i) in path.iter().zip(&point_of[screen.len()..]) {
                let (pos, c, _) = points[i as usize];
                let turn = turns[i as usize - start];
                let translation = match shift {
                    Some((at, t)) if at == i => t,
                    _ => {
                        let t = screen_translation(tr, rotations, pos);
                        shift = Some((i, t));
                        t
                    }
                };
                screen.push(shifted_point(c, stroke.extrude(v), turn, translation, dpr));
            }
        }
    }

    /// `fill` for a tilted camera: what is behind it or past the horizon is cut off, and what varies along a
    /// triangle does so on the map, not on the screen.
    #[expect(clippy::too_many_arguments)]
    fn fill_tilted(
        &self,
        target: &mut Target,
        stroke: &Stroke,
        paint: &LinePaint,
        texture: &Texture,
        b: LineSlice<'_>,
        texture_x: impl Fn(usize) -> f32,
        VertexScratch { screen, extruded_x, tilted, .. }: &VertexScratch,
    ) {
        let Some(warp) = self.globe else { return };
        let gradient = self.gradient.as_ref();
        let Texture { pattern, dash, .. } = *texture;
        let (c, opacity) = (paint.c, paint.opacity as f32);
        let (outset, inset, blur) = (stroke.outset as f32, stroke.inset as f32, stroke.blur as f32);
        let solid = pattern.is_none() && dash.is_none() && gradient.is_none() && extruded_x.is_empty();
        #[cfg(feature = "render-tests")]
        let solid = solid && !target.counting_fragments();
        let solid = solid && !keeps_hidden();
        for t in b.triangles() {
            if t.iter().fold(u8::MAX, |all, &i| all & tilted[i].past) != 0 {
                continue;
            }
            if solid && t.iter().all(|&i| tilted[i].inside.iter().all(|&d| d > 0.0)) {
                let vary = t.map(|i| {
                    let (v, scale) = (&b.vertices[i], 1.0 / tilted[i].clip[2]);
                    let (round, up) = (if v.round() { 1.0 } else { 0.0 }, if v.up() { 1.0 } else { -1.0 });
                    [round * scale, up * scale, tilted[i].squeeze * scale, scale].map(|v| v as f32)
                });
                let shader = Fragment { outset, inset, blur, c, opacity, pattern, dash, gradient, split: 0 };
                shader.solid_in_perspective(target, self.solid_mask, t.map(|i| screen[i]), vary);
                continue;
            }
            let corners = t.map(|i| {
                let v = &b.vertices[i];
                let TiltedVertex { clip, inside, squeeze, .. } = tilted[i];
                let (round, up) = (if v.round() { 1.0 } else { 0.0 }, if v.up() { 1.0 } else { -1.0 });
                let [phase, progress, x] =
                    [texture_x(i), b.gradient(i).0, extruded_x.get(i).copied().unwrap_or(0.0)].map(f64::from);
                tilted::Corner { clip, inside, vary: [round, up, phase, progress, squeeze, x] }
            });
            // Leave out what is past the antimeridian. `cut` is set if the triangle crosses it.
            let xs = corners.map(|c| c.vary[5] as f32);
            let mut cut = None;
            if let Some([lo, hi]) = self.world_x {
                if xs.iter().all(|&x| x < lo) || xs.iter().all(|&x| x > hi) {
                    continue;
                }
                cut = xs.iter().any(|x| !(lo..=hi).contains(x)).then_some([lo, hi]);
            }
            // All three vertices of a triangle share the split row.
            let split = b.gradient(t[0]).1 as usize;
            let shader = Fragment { outset, inset, blur, c, opacity, pattern, dash, gradient, split };
            tilted::clip(&corners, |tri| {
                let screen = tri.map(|c| warp.globe_clip_to_screen(c.clip));
                #[cfg(feature = "render-tests")]
                if target.counting_fragments() {
                    target.count_triangle(self.tile.tf.mask, screen);
                    return;
                }
                let vary = tri.map(|c| {
                    let scale = 1.0 / c.clip[2];
                    let [round, up, phase, progress, squeeze, x] = c.vary;
                    [round * scale, up * scale, phase * scale, progress * scale, squeeze * scale, x * scale, scale]
                        .map(|v| v as f32)
                });
                shader.triangle_in_perspective(target, (self.tile.tf.mask, self.solid_mask), screen, vary, cut);
            });
        }
    }

    /// Fragment shader. `texture_x` is the texture coordinate of a vertex along the line.
    #[expect(clippy::too_many_arguments)]
    fn fill(
        &self,
        target: &mut Target,
        stroke: &Stroke,
        paint: &LinePaint,
        texture: &Texture,
        b: LineSlice<'_>,
        texture_x: impl Fn(usize) -> f32,
        VertexScratch { screen, extruded_x, point_of, broken, .. }: &VertexScratch,
    ) {
        let mask = self.tile.tf.mask;
        let gradient = self.gradient.as_ref();
        let Texture { pattern, dash, .. } = *texture;
        let (c, opacity) = (paint.c, paint.opacity as f32);
        let (outset, inset, blur) = (stroke.outset as f32, stroke.inset as f32, stroke.blur as f32);
        let mut solid = if dash.is_none() && pattern.is_none() && gradient.is_none() {
            SolidStrip::new(self.solid_mask, c, stroke)
        } else {
            None
        };
        let mut dashed = if let Some((d, gamma)) = dash
            && pattern.is_none()
            && gradient.is_none()
        {
            DashStrip::new(self.solid_mask, d, gamma, c, stroke)
        } else {
            None
        };
        for t in b.triangles() {
            if !broken.is_empty() {
                let k = t.map(|i| point_of[i] as usize);
                let (lo, hi) = (k.iter().min().unwrap(), k.iter().max().unwrap());
                if hi > lo && broken[*lo] {
                    continue;
                }
            }
            let tri = t.map(|i| screen[i]);
            #[cfg(feature = "render-tests")]
            if target.counting_fragments() {
                target.count_triangle(mask, tri);
                continue;
            }
            if self.globe.is_some() && !tri.iter().all(|p| p[0].is_finite() && p[1].is_finite()) {
                continue;
            }
            // Leave out what is past the antimeridian. `cut` is set if the triangle crosses it.
            let mut tx = [0.0; 3];
            let mut cut = None;
            if let Some([lo, hi]) = self.world_x {
                tx = t.map(|i| extruded_x[i]);
                if tx.iter().all(|&x| x < lo) || tx.iter().all(|&x| x > hi) {
                    continue;
                }
                cut = tx.iter().any(|x| !(lo..=hi).contains(x)).then_some([lo, hi]);
            }
            let sides = t.map(|i| {
                let v = &b.vertices[i];
                [if v.round() { 1.0 } else { 0.0 }, if v.up() { 1.0 } else { -1.0 }]
            });
            if let Some(solid) = &mut solid {
                if cut.is_none() {
                    solid.push(target, t, (tri, sides), screen);
                    continue;
                }
                solid.flush(target);
            }
            if let Some(dashed) = &mut dashed {
                if cut.is_none() && sides.iter().all(|v| v[0] == 0.0) {
                    let vary = [0, 1, 2].map(|k| [sides[k][1], texture_x(t[k])]);
                    dashed.push(target, t, tri, vary, screen);
                    continue;
                }
                dashed.flush(target);
                // Small round caps have few full four-pixel groups. At a single
                // phase only the two edge coordinates need interpolation.
                if cut.is_none()
                    && outset <= 4.0
                    && let Some((d, gamma)) = dash
                {
                    let [phase, phase1, phase2] = t.map(&texture_x);
                    if phase.is_finite() && phase == phase1 && phase == phase2 {
                        raster::triangle(target, self.solid_mask, tri, sides, &mut |&[round, up]| {
                            let edge = edge_alpha(round, up, outset, inset, blur);
                            if edge <= 0.0 {
                                return None;
                            }
                            let alpha = edge * d.coverage(phase, up, gamma);
                            (alpha > 0.0).then(|| c.map(|v| v * alpha))
                        });
                        continue;
                    }
                }
            }
            let vary = [0, 1, 2].map(|k| {
                let [round, up] = sides[k];
                [round, up, texture_x(t[k]), b.gradient(t[k]).0]
            });
            // All three vertices of a triangle share the split row.
            let split = b.gradient(t[0]).1 as usize;
            let shader = Fragment { outset, inset, blur, c, opacity, pattern, dash, gradient, split };
            if let Some([lo, hi]) = cut {
                let clipped = [0, 1, 2].map(|i| {
                    let [round, up, phase, progress] = vary[i];
                    [round, up, phase, progress, tx[i]]
                });
                raster::triangle(target, Some(mask), tri, clipped, &mut |&[round, up, phase, progress, x]| {
                    if !(lo..=hi).contains(&x) {
                        return None;
                    }
                    shader.shade(&[round, up, phase, progress])
                });
            } else {
                shader.triangle(target, self.solid_mask, tri, vary);
            }
        }
        if let Some(solid) = &mut solid {
            solid.flush(target);
        }
        if let Some(dashed) = &mut dashed {
            dashed.flush(target);
        }
    }
}

#[inline]
pub(super) fn edge_alpha(round: f32, up: f32, outset: f32, inset: f32, blur: f32) -> f32 {
    let d = (round * round + up * up).sqrt() * outset;
    ((d - (inset - blur)).min(outset - d) / blur).clamp(0.0, 1.0)
}

/// Pattern and gradient triangles, plus rounded ends that cannot use the straight dash strip.
struct Fragment<'a> {
    outset: f32,
    inset: f32,
    blur: f32,
    c: Rgba,
    opacity: f32,
    pattern: Option<&'a StyleImage>,
    dash: Option<(&'a Dash, f32)>,
    gradient: Option<&'a Gradient>,
    split: usize,
}

impl Fragment<'_> {
    fn triangle(&self, target: &mut Target, mask: Option<&Mask>, tri: [P; 3], vary: [[f32; 4]; 3]) {
        let mut shade = |v: &[f32; 4]| self.shade(v);
        #[cfg(simd)]
        if (self.pattern.is_some() || self.gradient.is_some() || self.dash.is_some()) && Self::is_wide(tri) {
            x4::triangle(target, mask, tri, vary, &mut shade, &mut |v, k| self.shade4(v, k));
            return;
        }
        raster::triangle(target, mask, tri, vary, &mut shade);
    }

    /// The same for a tilted camera. The last of the values is 1 / w, and the others are multiplied by it:
    /// those of `triangle`, how much softer the edge is, and the tile x, which `cut` limits.
    fn triangle_in_perspective(
        &self,
        target: &mut Target,
        (mask, solid_mask): (&Mask, Option<&Mask>),
        tri: [P; 3],
        vary: [[f32; 7]; 3],
        cut: Option<[f32; 2]>,
    ) {
        let mut shade = |&[round, up, phase, progress, squeeze, x, scale]: &[f32; 7]| {
            if cut.is_some_and(|[lo, hi]| !(lo..=hi).contains(&(x / scale))) {
                return None;
            }
            let [round, up, phase, progress, squeeze] = [round, up, phase, progress, squeeze].map(|v| v / scale);
            self.shade_soft(&[round, up, phase, progress], self.blur * squeeze)
        };
        #[cfg(simd)]
        if cut.is_none() && Self::is_wide(tri) {
            let blur = self.blur;
            x4::triangle(target, solid_mask, tri, vary, &mut shade, &mut |v, k| {
                let &[round, up, phase, progress, squeeze, _, scale] = v;
                let [round, up, phase, progress, squeeze] =
                    [round, up, phase, progress, squeeze].map(|v| f32x4_div(v, scale));
                self.shade4_soft(&[round, up, phase, progress], f32x4_mul(f32x4_splat(blur), squeeze), k)
            });
            return;
        }
        let mask = if cut.is_some() { Some(mask) } else { solid_mask };
        raster::triangle(target, mask, tri, vary, &mut shade);
    }

    /// `triangle_in_perspective` without what only patterns, dashes and gradients need.
    fn solid_in_perspective(&self, target: &mut Target, mask: Option<&Mask>, tri: [P; 3], vary: [[f32; 4]; 3]) {
        let mut shade = |&[round, up, squeeze, scale]: &[f32; 4]| {
            let [round, up, squeeze] = [round, up, squeeze].map(|v| v / scale);
            let alpha = edge_alpha(round, up, self.outset, self.inset, self.blur * squeeze);
            (alpha > 0.0).then(|| self.c.map(|v| v * alpha))
        };
        #[cfg(simd)]
        if Self::is_wide(tri) {
            let blur = self.blur;
            x4::triangle(target, mask, tri, vary, &mut shade, &mut |&[round, up, squeeze, scale], k| {
                let [round, up, squeeze] = [round, up, squeeze].map(|v| f32x4_div(v, scale));
                self.shade4_soft(&[round, up, k.zero, k.zero], f32x4_mul(f32x4_splat(blur), squeeze), k)
            });
            return;
        }
        raster::triangle(target, mask, tri, vary, &mut shade);
    }

    /// Short cap and join triangles rarely have a full group of four pixels.
    #[cfg(simd)]
    fn is_wide(tri: [P; 3]) -> bool {
        let [a, b, c] = tri.map(|p| p[0]);
        a.max(b).max(c) - a.min(b).min(c) >= 4.0
    }

    #[inline]
    fn shade(&self, v: &[f32; 4]) -> Option<Rgba> {
        self.shade_soft(v, self.blur)
    }

    #[inline]
    fn shade_soft(&self, &[round, up, phase, progress]: &[f32; 4], blur: f32) -> Option<Rgba> {
        let mut alpha = edge_alpha(round, up, self.outset, self.inset, blur);
        if alpha <= 0.0 {
            return None;
        }
        if let Some((dash, gamma)) = self.dash {
            alpha *= dash.coverage(phase, up, gamma);
            if alpha <= 0.0 {
                return None;
            }
        }
        let color = if let Some(img) = self.pattern {
            pattern::sample_line(img, phase - phase.floor(), 0.5 * up + 0.5)
        } else if let Some(g) = self.gradient {
            g.sample(progress, self.split)
        } else {
            return Some(self.c.map(|v| v * alpha));
        };
        Some(color.map(|v| v * alpha * self.opacity))
    }

    #[cfg(simd)]
    #[inline]
    fn shade4(&self, v: &[v128; 4], k: &x4::K) -> x4::Shaded {
        self.shade4_soft(v, f32x4_splat(self.blur), k)
    }

    #[cfg(simd)]
    #[inline]
    fn shade4_soft(&self, &[round, up, phase, progress]: &[v128; 4], blur: v128, k: &x4::K) -> x4::Shaded {
        let skip = x4::Shaded { draw: k.zero, c: [k.zero; 4], uniform: None };
        let outset = f32x4_splat(self.outset);
        let d = f32x4_mul(f32x4_sqrt(f32x4_add(f32x4_mul(round, round), f32x4_mul(up, up))), outset);
        let edge = x4::min(f32x4_sub(d, f32x4_sub(f32x4_splat(self.inset), blur)), f32x4_sub(outset, d));
        let mut alpha = f32x4_clamp01(f32x4_div(edge, blur), k.zero, k.one);
        if let Some((dash, gamma)) = self.dash {
            let sdf = dash.sample4(phase, up, k);
            let coverage = x4::Smoothstep::new(0.5 - gamma, 0.5 + gamma).eval(sdf, k);
            alpha = f32x4_mul(alpha, coverage);
        }
        let draw = v128_not(f32x4_le(alpha, k.zero));
        if !v128_any_true(draw) {
            return skip;
        }
        let color = if let Some(img) = self.pattern {
            let u = f32x4_sub(phase, f32x4_floor(phase));
            let v = f32x4_add(f32x4_mul(k.half, up), k.half);
            // Line patterns span the wrapped padding. Normalize before interpolation,
            // in the same order as Texture::sample_level.
            let level = (img.pattern().mip_level(0), crate::image::Filter::Linear);
            let Some(c) = x4::sample_icon(level, u, v, k) else {
                return skip;
            };
            c
        } else if let Some(g) = self.gradient {
            g.sample4(progress, self.split, k)
        } else {
            let c = self.c.map(|v| f32x4_mul(f32x4_splat(v), alpha));
            return x4::Shaded { draw, c, uniform: None };
        };
        let opacity = f32x4_splat(self.opacity);
        let c = color.map(|v| f32x4_mul(f32x4_mul(v, alpha), opacity));
        x4::Shaded { draw, c, uniform: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::line::atlas::make_dash;

    #[cfg(simd)]
    #[test]
    fn textured_triangles_match_scalar_pixels() {
        let data = (0..35u8).flat_map(|i| [i * 7, 255 - i, i.rotate_left(3), i.wrapping_mul(17)]).collect();
        let image = StyleImage::rgba_for_test(7, 5, data, 1.);
        let masks = Mask::from_owners(37, 23, 2, (0..37 * 23).map(|i| u32::from(i % 7 == 1)));
        let mut gradient = Gradient {
            width: 4,
            rows: vec![vec![[0; 4]; 4], vec![[255, 0, 0, 255], [0, 97, 12, 113], [0; 4], [20, 23, 205, 212]]],
            nearest: false,
        };
        let tri = [[-3., 1.], [41., -2.], [32., 29.]];
        // Round, side, pattern or dash phase, progress. Cover both texture
        // boundaries and pass through a partially transparent part of the ramp.
        let vary = [[0., -1., -1.5, -0.2], [0., -1., 2.7, 1.2], [1., 1., 0.75, 0.6]];
        for round in [false, true] {
            let atlas = make_dash(&[2., 1.5], round);
            let dash = Some((&atlas, 0.08));
            for nearest in [false, true] {
                gradient.nearest = nearest;
                for (pattern, gradient, dash) in [
                    (Some(image.as_ref()), None, None),
                    (None, Some(&gradient), None),
                    (None, Some(&gradient), dash),
                    (None, None, dash),
                ] {
                    let shader = Fragment {
                        outset: 7.5,
                        inset: 1.25,
                        blur: 1.75,
                        c: [0.18, 0.3, 0.5, 0.68],
                        opacity: 0.73,
                        pattern,
                        dash,
                        gradient,
                        split: 2,
                    };
                    for mask in [None, Some(&masks[0])] {
                        let blank = || {
                            let mut t = Target::cleared(37, 23, [41, 76, 9, 110]);
                            t.clip = [1, 2, 37, 23];
                            if mask.is_some() {
                                t.cull = true;
                                t.occ = (0..37 * 23).map(|i| u8::from(i % 5 == 2)).collect();
                            }
                            t
                        };
                        let (mut got, mut expected) = (blank(), blank());
                        shader.triangle(&mut got, mask, tri, vary);
                        raster::triangle(&mut expected, mask, tri, vary, &mut |v| shader.shade(v));
                        assert!(expected.px.iter().any(|p| *p != [41, 76, 9, 110]));
                        for (i, (actual, want)) in got.px.iter().zip(&expected.px.data).enumerate() {
                            assert_eq!(
                                actual,
                                want,
                                "pixel {i}, round={round}, nearest={nearest}, pattern={}, gradient={}, dash={}",
                                pattern.is_some(),
                                gradient.is_some(),
                                dash.is_some()
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn dash_strip_matches_triangle_rasterizer() {
        let quads: &[([P; 4], [[f32; 2]; 4])] = &[
            // Horizontal
            ([[4.0, 8.0], [58.0, 8.0], [58.0, 29.0], [4.0, 29.0]], [[-1.0, 0.0], [-1.0, 3.0], [1.0, 3.0], [1.0, 0.0]]),
            // Vertical (constant tex_x per row)
            (
                [[10.0, 4.0], [31.0, 4.0], [31.0, 58.0], [10.0, 58.0]],
                [[-1.0, 0.0], [1.0, 0.0], [1.0, 3.0], [-1.0, 3.0]],
            ),
            // Diagonal
            (
                [[10.0, 4.0], [52.0, 26.0], [40.0, 48.0], [-2.0, 26.0]],
                [[-1.0, 0.0], [-1.0, 2.5], [1.0, 2.5], [1.0, 0.0]],
            ),
        ];
        for round in [false, true] {
            let dash = make_dash(&[2.0, 2.0], round);
            for (outset, blur) in [(10.5f64, 1.0f64), (2.0f64, 1.0f64)] {
                let stroke = Stroke { offset: 0.0, outset, inset: 0.0, blur };
                let gamma = (1.0 / dash.length / (outset * 2.0)) as f32;
                for c in [[0.2, 0.4, 0.6, 1.0], [0.2, 0.4, 0.6, 0.5]] {
                    for &(q, v) in quads {
                        let mut actual = Target::cleared(64, 64, [240, 235, 225, 255]);
                        let mut expected = Target::cleared(64, 64, [240, 235, 225, 255]);
                        let mut strip = DashStrip::new(None, &dash, gamma, c, &stroke).unwrap();
                        strip.push(&mut actual, [0, 1, 2], [q[0], q[1], q[2]], [v[0], v[1], v[2]], &q);
                        strip.push(&mut actual, [0, 2, 3], [q[0], q[2], q[3]], [v[0], v[2], v[3]], &q);
                        strip.flush(&mut actual);
                        let (out_f, blur_f) = (outset as f32, blur as f32);
                        let mut shade = |vv: &[f32; 2]| {
                            let d = vv[0].abs() * out_f;
                            let alpha = ((d + blur_f).min(out_f - d) / blur_f).clamp(0.0, 1.0)
                                * dash.coverage(vv[1], vv[0], gamma);
                            (alpha > 0.0).then(|| c.map(|k| k * alpha))
                        };
                        raster::triangle(&mut expected, None, [q[0], q[1], q[2]], [v[0], v[1], v[2]], &mut shade);
                        raster::triangle(&mut expected, None, [q[0], q[2], q[3]], [v[0], v[2], v[3]], &mut shade);
                        for (a, e) in actual.px.iter().zip(&expected.px.data) {
                            for k in 0..4 {
                                assert!(
                                    a[k].abs_diff(e[k]) <= 1,
                                    "round={round} outset={outset} c={c:?}: actual={a:?} expected={e:?}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}
