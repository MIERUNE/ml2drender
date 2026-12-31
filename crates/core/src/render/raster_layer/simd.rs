//! The raster fragment shader for four pixels of a row at once (WASM SIMD): the perspective
//! division, `Texture::sample` and `RasterParams::shade` with the same operations in the same
//! order per lane, so the image is bit for bit the scalar one.
use super::super::x4;
use super::RasterParams;
use crate::image::{Filter, Level};
use crate::render::v128::*;

/// `ParentFade` coordinates and crossfade weight as vectors.
pub struct Fade {
    ox: v128,
    oy: v128,
    scale: v128,
    t: v128,
    inv_t: v128,
}

impl Fade {
    pub fn new(ox: f32, oy: f32, scale: f32, t: f32) -> Fade {
        let f = |x: f32| f32x4_splat(hoist(x));
        Fade { ox: f(ox), oy: f(oy), scale: f(scale), t: f(t), inv_t: f(1.0 - t) }
    }
}

/// `RasterParams` as vectors.
pub struct Shade {
    neutral: bool,
    zero: v128,
    half: v128,
    three: v128,
    opacity: v128,
    spin: [v128; 3],
    saturation: v128,
    contrast: v128,
    low: v128,
    /// `brightness_high - brightness_low`.
    range: v128,
}

impl Shade {
    pub fn new(p: &RasterParams, neutral: bool) -> Shade {
        let f = |x: f32| f32x4_splat(hoist(x));
        Shade {
            neutral,
            zero: f(0.0),
            half: f(0.5),
            three: f(3.0),
            opacity: f(p.opacity),
            spin: p.spin.map(f),
            saturation: f(p.saturation),
            contrast: f(p.contrast),
            low: f(p.brightness_low),
            range: f(p.brightness_high - p.brightness_low),
        }
    }

    /// The texture `level` (`Texture::level`) sampled at varyings `t` and shaded.
    #[inline]
    pub fn shade(&self, level: (&Level, Filter), t: &[v128; 3], k: &x4::K) -> x4::Shaded {
        let c = self.shade_uv(level, f32x4_div(t[0], t[2]), f32x4_div(t[1], t[2]), k);
        x4::Shaded { draw: u32x4_splat(u32::MAX), c, uniform: None }
    }

    /// Child and parent texture levels sampled at perspective varyings `t`, crossfaded, and shaded.
    #[inline]
    pub fn shade_fade(
        &self,
        child: (&Level, Filter),
        parent: (&Level, Filter),
        t: &[v128; 3],
        fade: &Fade,
        k: &x4::K,
    ) -> x4::Shaded {
        let c = self.shade_fade_uv(child, parent, f32x4_div(t[0], t[2]), f32x4_div(t[1], t[2]), fade, k);
        x4::Shaded { draw: u32x4_splat(u32::MAX), c, uniform: None }
    }

    /// Fast path for neutral color adjustments on an opaque texture (`alpha == 255` everywhere):
    /// samples only RGB channels and skips alpha unpacking, interpolation, and division.
    #[inline]
    pub fn shade_uv_opaque(&self, level: (&Level, Filter), u: v128, v: v128, k: &x4::K) -> [v128; 4] {
        let rgb = x4::sample_rgb(level, u, v, k);
        let channel = |v| f32x4_mul(f32x4_add(f32x4_sub(v, self.half), self.half), self.opacity);
        [channel(rgb[0]), channel(rgb[1]), channel(rgb[2]), self.opacity]
    }

    /// Child and parent texture levels sampled at `(u, v)`, crossfaded with `fade`, and shaded.
    #[inline]
    pub fn shade_fade_uv(
        &self,
        child: (&Level, Filter),
        parent: (&Level, Filter),
        u: v128,
        v: v128,
        fade: &Fade,
        k: &x4::K,
    ) -> [v128; 4] {
        let child_texel = x4::sample(child, u, v, k);
        let pu = f32x4_add(fade.ox, f32x4_mul(u, fade.scale));
        let pv = f32x4_add(fade.oy, f32x4_mul(v, fade.scale));
        let parent_texel = x4::sample(parent, pu, pv, k);
        let mixed: [v128; 4] = std::array::from_fn(|i| {
            f32x4_add(f32x4_mul(parent_texel[i], fade.inv_t), f32x4_mul(child_texel[i], fade.t))
        });
        self.shade_texel(mixed, k)
    }

    /// The texture `level` sampled at normalized coordinates `(u, v)` and shaded.
    #[inline]
    pub fn shade_uv(&self, level: (&Level, Filter), u: v128, v: v128, k: &x4::K) -> [v128; 4] {
        let texel = x4::sample(level, u, v, k);
        self.shade_texel(texel, k)
    }

    #[inline]
    fn shade_texel(&self, texel: [v128; 4], k: &x4::K) -> [v128; 4] {
        let a = texel[3];
        if self.neutral && i32x4_all_true(f32x4_eq(a, k.one)) {
            let channel = |v| f32x4_mul(f32x4_add(f32x4_sub(v, self.half), self.half), self.opacity);
            return [channel(texel[0]), channel(texel[1]), channel(texel[2]), self.opacity];
        }
        let lit = f32x4_gt(a, self.zero);
        let c: [v128; 3] = std::array::from_fn(|i| v128_bitselect(f32x4_div(texel[i], a), texel[i], lit));
        let alpha = f32x4_mul(a, self.opacity);
        if self.neutral {
            let [r, g, b] = c.map(|v| f32x4_mul(f32x4_add(f32x4_sub(v, self.half), self.half), alpha));
            return [r, g, b, alpha];
        }
        let w = self.spin;
        let dot = |x: v128, y: v128, z: v128| {
            f32x4_add(f32x4_add(f32x4_mul(c[0], x), f32x4_mul(c[1], y)), f32x4_mul(c[2], z))
        };
        let rgb = [dot(w[0], w[1], w[2]), dot(w[2], w[0], w[1]), dot(w[1], w[2], w[0])];
        let average = f32x4_div(f32x4_add(f32x4_add(c[0], c[1]), c[2]), self.three);
        let rgb = rgb.map(|v| {
            let v = f32x4_add(v, f32x4_mul(f32x4_sub(average, v), self.saturation));
            let v = f32x4_add(f32x4_mul(f32x4_sub(v, self.half), self.contrast), self.half);
            f32x4_mul(f32x4_add(self.low, f32x4_mul(self.range, v)), alpha)
        });
        [rgb[0], rgb[1], rgb[2], alpha]
    }
}

/// Compute the subrange `start..end` of 4-pixel blocks within `0..n_blocks` where every pixel
/// evaluates strictly inside `[1.0, dim - 2]` in texel space (guaranteeing `0 <= floor(t - 0.5) < dim - 1`
/// even after `f64` incremental stepping across up to 16,384 blocks).
#[inline]
pub(super) fn interior_block_range(
    row: f64,
    gx: f64,
    p0x: f64,
    x0: usize,
    n_blocks: usize,
    scale: f64,
    dim: usize,
) -> (usize, usize) {
    if dim < 4 || n_blocks == 0 || n_blocks > 16_384 || !row.is_finite() || !gx.is_finite() {
        return (0, 0);
    }
    let lo_b = 1.0_f64;
    let hi_b = (dim - 2) as f64;
    let eval = |x: usize| (row + gx * (x as f64 + 0.5 - p0x)) * scale;
    let v_first = eval(x0);
    let v_last = eval(x0 + n_blocks * 4 - 1);
    if !v_first.is_finite() || !v_last.is_finite() {
        return (0, 0);
    }
    if v_first >= lo_b && v_first <= hi_b && v_last >= lo_b && v_last <= hi_b {
        return (0, n_blocks);
    }
    let slope = gx * scale;
    if slope == 0.0 {
        return (0, 0);
    }
    let t_a = (lo_b - v_first) / slope;
    let t_b = (hi_b - v_first) / slope;
    let (t_min, t_max) = if t_a <= t_b { (t_a, t_b) } else { (t_b, t_a) };
    if !t_min.is_finite() || !t_max.is_finite() || t_max < 3.0 {
        return (0, 0);
    }
    let mut b0 = (t_min.max(0.0).ceil() as usize).div_ceil(4);
    let mut b1 = (((t_max - 3.0).floor() as usize) / 4 + 1).min(n_blocks);
    let ok = |x: usize| {
        let v = eval(x);
        v.is_finite() && v >= lo_b && v <= hi_b
    };
    while b0 < b1 && (!ok(x0 + b0 * 4) || !ok(x0 + b0 * 4 + 3)) {
        b0 += 1;
    }
    while b0 < b1 && (!ok(x0 + (b1 - 1) * 4) || !ok(x0 + (b1 - 1) * 4 + 3)) {
        b1 -= 1;
    }
    if b0 < b1 { (b0, b1) } else { (0, 0) }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn step_const_row_checked(
    slice: &mut [[u8; 4]],
    row0: &[[u8; 4]],
    row1: &[[u8; 4]],
    wmax: v128,
    wf: v128,
    pow2_w: bool,
    fy: v128,
    gy: v128,
    u_lo: &mut v128,
    u_hi: &mut v128,
    u_step4: v128,
    bias: v128,
    k: &x4::K,
) {
    let half = k.half;
    let alpha_ff = k.alpha_ff;
    for dst in slice.as_chunks_mut::<4>().0 {
        let u = u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(*u_lo), f32x4_demote_f64x2_zero(*u_hi));
        let tx = if pow2_w { u } else { f32x4_mul(u, wf) };
        let raw = x4::sample_const_row_raw::<3>(row0, row1, wmax, tx, fy, gy, k);
        let ch = |v| f32x4_add(f32x4_sub(f32x4_mul(v, k.inv255), half), half);
        x4::store_opaque_rgb4_block(dst, [ch(raw[0]), ch(raw[1]), ch(raw[2])], k.f255, bias, alpha_ff);
        *u_lo = f64x2_add(*u_lo, u_step4);
        *u_hi = f64x2_add(*u_hi, u_step4);
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn step_linear_checked(
    slice: &mut [[u8; 4]],
    lvl: &Level,
    pow2: bool,
    lo: &mut [v128; 2],
    hi: &mut [v128; 2],
    step4: [v128; 2],
    bias: v128,
    k: &x4::K,
) {
    let wf = f32x4_splat(hoist(lvl.w as f32));
    let hf = f32x4_splat(hoist(lvl.h as f32));
    let half = k.half;
    let alpha_ff = k.alpha_ff;
    for dst in slice.as_chunks_mut::<4>().0 {
        let u = u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[0]), f32x4_demote_f64x2_zero(hi[0]));
        let v = u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[1]), f32x4_demote_f64x2_zero(hi[1]));
        let (tx, ty) = if pow2 { (u, v) } else { (f32x4_mul(u, wf), f32x4_mul(v, hf)) };
        let raw = x4::sample_linear_texels_raw::<3>(&lvl.px, lvl.w, lvl.h, tx, ty, k);
        let ch = |val| f32x4_add(f32x4_sub(f32x4_mul(val, k.inv255), half), half);
        x4::store_opaque_rgb4_block(dst, [ch(raw[0]), ch(raw[1]), ch(raw[2])], k.f255, bias, alpha_ff);
        lo[0] = f64x2_add(lo[0], step4[0]);
        hi[0] = f64x2_add(hi[0], step4[0]);
        lo[1] = f64x2_add(lo[1], step4[1]);
        hi[1] = f64x2_add(hi[1], step4[1]);
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blend_const_row_tail(
    t: &mut super::Target,
    i: usize,
    n: u32,
    row0: &[[u8; 4]],
    row1: &[[u8; 4]],
    wmax: v128,
    wf: v128,
    pow2_w: bool,
    fy: v128,
    gy: v128,
    u_lo: v128,
    u_hi: v128,
    k: &x4::K,
) {
    let keep = u32x4_lt(k.lanes, u32x4_splat(n));
    let u = u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(u_lo), f32x4_demote_f64x2_zero(u_hi));
    let tx = if pow2_w { u } else { f32x4_mul(u, wf) };
    let raw = x4::sample_const_row_raw::<3>(row0, row1, wmax, tx, fy, gy, k);
    let ch = |v| f32x4_add(f32x4_sub(f32x4_mul(v, k.inv255), k.half), k.half);
    x4::blend(t, i, [ch(raw[0]), ch(raw[1]), ch(raw[2]), k.one], keep);
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blend_linear_tail(
    t: &mut super::Target,
    i: usize,
    n: u32,
    lvl: &Level,
    pow2: bool,
    lo: [v128; 2],
    hi: [v128; 2],
    k: &x4::K,
) {
    let keep = u32x4_lt(k.lanes, u32x4_splat(n));
    let u = u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[0]), f32x4_demote_f64x2_zero(hi[0]));
    let v = u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[1]), f32x4_demote_f64x2_zero(hi[1]));
    let (tx, ty) =
        if pow2 { (u, v) } else { (f32x4_mul(u, f32x4_splat(lvl.w as f32)), f32x4_mul(v, f32x4_splat(lvl.h as f32))) };
    let raw = x4::sample_linear_texels_raw::<3>(&lvl.px, lvl.w, lvl.h, tx, ty, k);
    let ch = |val| f32x4_add(f32x4_sub(f32x4_mul(val, k.inv255), k.half), k.half);
    x4::blend(t, i, [ch(raw[0]), ch(raw[1]), ch(raw[2]), k.one], keep);
}

/// North-up unmasked scanline fast path for opaque neutral rasters at full opacity
/// (`gx[1] == 0`, `Filter::Linear`): hoists vertical lookup and row slices once per row and
/// stores opaque RGB pixels inline without reading the destination framebuffer.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn draw_opaque_const_row(
    t: &mut super::Target,
    lvl: &Level,
    y: usize,
    x0: usize,
    x1: usize,
    plane: super::raster::RowPlane<2>,
    k: &x4::K,
    shade: &mut impl FnMut(&[f32; 2]) -> Option<super::raster::Rgba>,
) {
    let v1 = plane.row[1] as f32;
    let ty = v1 * lvl.h as f32;
    let yf = ty - 0.5;
    let y0 = yf.floor();
    let fy_s = yf - y0;
    let yi = (y0 as i32).clamp(-1, lvl.h as i32);
    let r0_idx = yi.clamp(0, lvl.h as i32 - 1) as usize;
    let r1_idx = (yi + 1).clamp(0, lvl.h as i32 - 1) as usize;
    let row0 = &lvl.px[r0_idx * lvl.w..(r0_idx + 1) * lvl.w];
    let row1 = &lvl.px[r1_idx * lvl.w..(r1_idx + 1) * lvl.w];
    let fy = f32x4_splat(fy_s);
    let gy = f32x4_sub(k.one, fy);
    let wmax = i32x4_splat(lvl.w as i32 - 1);
    let wf = f32x4_splat(hoist(lvl.w as f32));
    let half = k.half;
    let bias = f32x4_splat(hoist(0.5_f32.next_down()));
    let alpha_ff = k.alpha_ff;
    let pow2_w = lvl.w.is_power_of_two();
    let u_scale = if pow2_w { lvl.w as f64 } else { 1.0 };

    let row_u = f64x2_splat(plane.row[0] * u_scale);
    let gx_u = f64x2_splat(plane.gx[0] * u_scale);
    let p0x = f64x2_splat(plane.p0x);
    let left = f64x2_splat(x0 as f64);
    let dx_lo = f64x2_sub(f64x2_add(left, f64x2(0.5, hoist(1.5))), p0x);
    let dx_hi = f64x2_sub(f64x2_add(left, f64x2(2.5, hoist(3.5))), p0x);
    let mut u_lo = f64x2_add(row_u, f64x2_mul(gx_u, dx_lo));
    let mut u_hi = f64x2_add(row_u, f64x2_mul(gx_u, dx_hi));
    let u_step4 = f64x2_splat(plane.gx[0] * u_scale * 4.0);

    let row_base = y * t.w;
    let mut x = x0;
    if !t.cull {
        let n_blocks = (x1.saturating_sub(x0) / 4).min(t.px.len().saturating_sub(row_base + x0) / 4);
        let (in_start, in_end) = if pow2_w {
            interior_block_range(plane.row[0], plane.gx[0], plane.p0x, x0, n_blocks, lvl.w as f64, lvl.w)
        } else {
            (0, 0)
        };
        let dst_blocks = &mut t.px[row_base + x0..row_base + x0 + n_blocks * 4];
        if in_start > 0 {
            step_const_row_checked(
                &mut dst_blocks[..in_start * 4],
                row0,
                row1,
                wmax,
                wf,
                pow2_w,
                fy,
                gy,
                &mut u_lo,
                &mut u_hi,
                u_step4,
                bias,
                k,
            );
        }
        for dst in dst_blocks[in_start * 4..in_end * 4].as_chunks_mut::<4>().0 {
            let tx = u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(u_lo), f32x4_demote_f64x2_zero(u_hi));
            // SAFETY: `interior_block_range` verified every lane in `in_start..in_end` has `0 <= xi < lvl.w - 1`.
            let raw = unsafe { x4::sample_const_row_interior_raw::<3>(row0, row1, tx, fy, gy, k) };
            let ch = |v| f32x4_add(f32x4_sub(f32x4_mul(v, k.inv255), half), half);
            x4::store_opaque_rgb4_block(dst, [ch(raw[0]), ch(raw[1]), ch(raw[2])], k.f255, bias, alpha_ff);
            u_lo = f64x2_add(u_lo, u_step4);
            u_hi = f64x2_add(u_hi, u_step4);
        }
        if in_end < n_blocks {
            step_const_row_checked(
                &mut dst_blocks[in_end * 4..],
                row0,
                row1,
                wmax,
                wf,
                pow2_w,
                fy,
                gy,
                &mut u_lo,
                &mut u_hi,
                u_step4,
                bias,
                k,
            );
        }
        x += n_blocks * 4;
        if x < x1 && row_base + x + 4 <= t.px.len() {
            blend_const_row_tail(t, row_base + x, (x1 - x) as u32, row0, row1, wmax, wf, pow2_w, fy, gy, u_lo, u_hi, k);
            x = x1;
        }
    } else {
        let layer_v = u32x4_splat(t.layer as u32);
        while x < x1 && row_base + x + 4 <= t.px.len() {
            let i = row_base + x;
            let n = (x1 - x).min(4) as u32;
            let mut keep = if n == 4 { k.all_ones } else { u32x4_lt(k.lanes, u32x4_splat(n)) };
            keep = v128_and(keep, u32x4_le(x4::occlusion4(t, i), layer_v));
            if v128_any_true(keep) {
                let u = u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(u_lo), f32x4_demote_f64x2_zero(u_hi));
                let tx = if pow2_w { u } else { f32x4_mul(u, wf) };
                let raw = x4::sample_const_row_raw::<3>(row0, row1, wmax, tx, fy, gy, k);
                let ch = |v| f32x4_add(f32x4_sub(f32x4_mul(v, k.inv255), half), half);
                let rgb = [ch(raw[0]), ch(raw[1]), ch(raw[2])];
                if u32x4_all_true(keep) {
                    x4::store_opaque_rgb4(t, i, rgb, k.f255, bias, alpha_ff);
                } else {
                    x4::blend(t, i, [rgb[0], rgb[1], rgb[2], k.one], keep);
                }
            }
            u_lo = f64x2_add(u_lo, u_step4);
            u_hi = f64x2_add(u_hi, u_step4);
            x += 4;
        }
    }
    for x in x..x1 {
        if !t.visible(row_base + x) {
            continue;
        }
        let dx = x as f64 + 0.5 - plane.p0x;
        let vary = [(plane.row[0] + plane.gx[0] * dx) as f32, v1];
        if let Some(c) = shade(&vary) {
            t.blend(row_base + x, c);
        }
    }
}

/// General (rotated) scanline fast path for opaque neutral rasters at full opacity
/// (`Filter::Linear`): samples 3 channels directly and stores unmasked 4-pixel blocks inline
/// without out-of-line shader/blend calls or framebuffer reads.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn draw_opaque_row(
    t: &mut super::Target,
    mask: Option<&super::Mask>,
    lvl: &Level,
    y: usize,
    x0: usize,
    x1: usize,
    cut: usize,
    l: super::raster::RowPlane<2>,
    r: super::raster::RowPlane<2>,
    k: &x4::K,
    shade: &mut impl FnMut(&[f32; 2]) -> Option<super::raster::Rgba>,
) {
    let (x0, x1, mask) = match mask.and_then(|m| m.clip_run(y, x0, x1)) {
        Some(run) if run.is_empty() => return,
        Some(run) => (run.start, run.end, None),
        None => (x0, x1, mask),
    };
    let row_base = y * t.w;
    // Fast path for unmasked, unculled single-plane rows (the common parallelogram quad case).
    if mask.is_none() && !t.cull && (x0 >= cut || x1 <= cut) {
        let p = if x0 < cut { l } else { r };
        let n_blocks = (x1.saturating_sub(x0) / 4).min(t.px.len().saturating_sub(row_base + x0) / 4);
        let mut x = x0;
        if n_blocks > 0 || (x < x1 && row_base + x + 4 <= t.px.len()) {
            let pow2 = lvl.w.is_power_of_two() && lvl.h.is_power_of_two();
            let (u_scale, v_scale) = if pow2 { (lvl.w as f64, lvl.h as f64) } else { (1.0, 1.0) };
            let left = f64x2_splat(x0 as f64);
            let p0x = f64x2_splat(p.p0x);
            let dx_lo = f64x2_sub(f64x2_add(left, f64x2(0.5, hoist(1.5))), p0x);
            let dx_hi = f64x2_sub(f64x2_add(left, f64x2(2.5, hoist(3.5))), p0x);
            let (r0, g0) = (f64x2_splat(p.row[0] * u_scale), f64x2_splat(p.gx[0] * u_scale));
            let (r1, g1) = (f64x2_splat(p.row[1] * v_scale), f64x2_splat(p.gx[1] * v_scale));
            let mut lo = [f64x2_add(r0, f64x2_mul(g0, dx_lo)), f64x2_add(r1, f64x2_mul(g1, dx_lo))];
            let mut hi = [f64x2_add(r0, f64x2_mul(g0, dx_hi)), f64x2_add(r1, f64x2_mul(g1, dx_hi))];
            let step4 = [f64x2_splat(p.gx[0] * u_scale * 4.0), f64x2_splat(p.gx[1] * v_scale * 4.0)];

            let w_shift = lvl.w.trailing_zeros();
            let half = k.half;
            let bias = f32x4_splat(hoist(0.5_f32.next_down()));
            let alpha_ff = k.alpha_ff;

            if n_blocks > 0 {
                let (in_start, in_end) = if pow2 {
                    let (bx0, bx1) = interior_block_range(p.row[0], p.gx[0], p.p0x, x0, n_blocks, lvl.w as f64, lvl.w);
                    let (by0, by1) = interior_block_range(p.row[1], p.gx[1], p.p0x, x0, n_blocks, lvl.h as f64, lvl.h);
                    let s = bx0.max(by0);
                    let e = bx1.min(by1);
                    if s < e { (s, e) } else { (0, 0) }
                } else {
                    (0, 0)
                };

                let dst_blocks = &mut t.px[row_base + x0..row_base + x0 + n_blocks * 4];
                if in_start > 0 {
                    step_linear_checked(&mut dst_blocks[..in_start * 4], lvl, pow2, &mut lo, &mut hi, step4, bias, k);
                }
                for dst in dst_blocks[in_start * 4..in_end * 4].as_chunks_mut::<4>().0 {
                    let tx =
                        u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[0]), f32x4_demote_f64x2_zero(hi[0]));
                    let ty =
                        u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[1]), f32x4_demote_f64x2_zero(hi[1]));
                    // SAFETY: `pow2` is true and `interior_block_range` verified every lane in `in_start..in_end` is strictly interior.
                    let raw =
                        unsafe { x4::sample_linear_interior_pow2_raw::<3>(&lvl.px, lvl.w, lvl.h, w_shift, tx, ty, k) };
                    let ch = |val| f32x4_add(f32x4_sub(f32x4_mul(val, k.inv255), half), half);
                    x4::store_opaque_rgb4_block(dst, [ch(raw[0]), ch(raw[1]), ch(raw[2])], k.f255, bias, alpha_ff);
                    lo[0] = f64x2_add(lo[0], step4[0]);
                    hi[0] = f64x2_add(hi[0], step4[0]);
                    lo[1] = f64x2_add(lo[1], step4[1]);
                    hi[1] = f64x2_add(hi[1], step4[1]);
                }
                if in_end < n_blocks {
                    step_linear_checked(&mut dst_blocks[in_end * 4..], lvl, pow2, &mut lo, &mut hi, step4, bias, k);
                }
                x += n_blocks * 4;
            }
            if x < x1 && row_base + x + 4 <= t.px.len() {
                blend_linear_tail(t, row_base + x, (x1 - x) as u32, lvl, pow2, lo, hi, k);
                x = x1;
            }
        }
        for x in x..x1 {
            let dx = x as f64 + 0.5 - p.p0x;
            let vary = [(p.row[0] + p.gx[0] * dx) as f32, (p.row[1] + p.gx[1] * dx) as f32];
            if let Some(c) = shade(&vary) {
                t.blend(row_base + x, c);
            }
        }
        return;
    }
    let init_plane = |p: &super::raster::RowPlane<2>, x: usize| {
        let left = f64x2_splat(x as f64);
        let p0x = f64x2_splat(p.p0x);
        let dx_lo = f64x2_sub(f64x2_add(left, f64x2(0.5, hoist(1.5))), p0x);
        let dx_hi = f64x2_sub(f64x2_add(left, f64x2(2.5, hoist(3.5))), p0x);
        let (r0, g0) = (f64x2_splat(p.row[0]), f64x2_splat(p.gx[0]));
        let (r1, g1) = (f64x2_splat(p.row[1]), f64x2_splat(p.gx[1]));
        (
            [f64x2_add(r0, f64x2_mul(g0, dx_lo)), f64x2_add(r1, f64x2_mul(g1, dx_lo))],
            [f64x2_add(r0, f64x2_mul(g0, dx_hi)), f64x2_add(r1, f64x2_mul(g1, dx_hi))],
            [f64x2_splat(p.gx[0] * 4.0), f64x2_splat(p.gx[1] * 4.0)],
        )
    };
    let mut on_left = x0 < cut;
    let (mut lo, mut hi, mut step4) = init_plane(if on_left { &l } else { &r }, x0);
    let half = f32x4_splat(hoist(0.5));
    let bias = f32x4_splat(hoist(0.5_f32.next_down()));
    let alpha_ff = k.alpha_ff;
    let layer_v = u32x4_splat(t.layer as u32);
    let mut x = x0;
    while x < x1 && row_base + x + 4 <= t.px.len() {
        let i = row_base + x;
        let n = (x1 - x).min(4) as u32;
        let mut keep = if n == 4 { k.all_ones } else { u32x4_lt(k.lanes, u32x4_splat(n)) };
        if t.cull {
            keep = v128_and(keep, u32x4_le(x4::occlusion4(t, i), layer_v));
        }
        if let Some(m) = mask {
            let lane = |j: usize| if j < n as usize && m.get(x + j, y) { u32::MAX } else { 0 };
            keep = v128_and(keep, u32x4(lane(0), lane(1), lane(2), lane(3)));
        }
        let left_vary = if on_left && x + 4 > cut {
            let a = [
                u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[0]), f32x4_demote_f64x2_zero(hi[0])),
                u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[1]), f32x4_demote_f64x2_zero(hi[1])),
            ];
            (lo, hi, step4) = init_plane(&r, x);
            on_left = false;
            Some(a)
        } else {
            None
        };
        if v128_any_true(keep) {
            let cur = [
                u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[0]), f32x4_demote_f64x2_zero(hi[0])),
                u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[1]), f32x4_demote_f64x2_zero(hi[1])),
            ];
            let [u, v] = match left_vary {
                Some(a) => {
                    let left = u32x4_lt(k.lanes, u32x4_splat((cut - x) as u32));
                    [v128_bitselect(a[0], cur[0], left), v128_bitselect(a[1], cur[1], left)]
                }
                None => cur,
            };
            let raw = x4::sample_linear_raw::<3>(&lvl.px, lvl.w, lvl.h, u, v, k);
            let ch = |val| f32x4_add(f32x4_sub(f32x4_mul(val, k.inv255), half), half);
            let rgb = [ch(raw[0]), ch(raw[1]), ch(raw[2])];
            if u32x4_all_true(keep) {
                x4::store_opaque_rgb4(t, i, rgb, k.f255, bias, alpha_ff);
            } else {
                x4::blend(t, i, [rgb[0], rgb[1], rgb[2], k.one], keep);
            }
        }
        lo[0] = f64x2_add(lo[0], step4[0]);
        hi[0] = f64x2_add(hi[0], step4[0]);
        lo[1] = f64x2_add(lo[1], step4[1]);
        hi[1] = f64x2_add(hi[1], step4[1]);
        x += 4;
    }
    for x in x..x1 {
        if mask.is_some_and(|m| !m.get(x, y)) || !t.visible(row_base + x) {
            continue;
        }
        let p = if x < cut { &l } else { &r };
        let dx = x as f64 + 0.5 - p.p0x;
        let vary = [(p.row[0] + p.gx[0] * dx) as f32, (p.row[1] + p.gx[1] * dx) as f32];
        if let Some(c) = shade(&vary) {
            t.blend(row_base + x, c);
        }
    }
}
