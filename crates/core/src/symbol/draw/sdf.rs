//! SDF glyph and textured symbol quad sampling, shading, and rasterization.

use super::super::crossfade::SymbolFades;
use super::super::glyphs::Glyph;
use super::super::shaping::Tex;
use super::{Item, Mode, P, Paint};
use crate::image::Filter;
use crate::render::raster::{self, Rgba, Target};

const SDF_PLAIN: u8 = 1;
const SDF_HALO: u8 = 2;
const SDF_BOTH: u8 = 3;

/// Bilinear SDF sample. The quad includes one transparent texel around the glyph.
/// A second transparent texel in storage lets us read both neighbors at either edge.
fn sample_glyph(g: &Glyph, tx: f32, ty: f32) -> f32 {
    if g.bitmap.is_empty() {
        return 0.0;
    }
    let (x, y) = (tx - 0.5, ty - 0.5);
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let stride = g.bw + 4;
    let i = ((y0 as i32).clamp(-1, g.bh as i32 + 1) + 1) as usize * stride
        + ((x0 as i32).clamp(-1, g.bw as i32 + 1) + 1) as usize;
    let texel = |j: usize| g.bitmap[j] as f32 / 255.0;
    let (a, b, c, d) = (texel(i), texel(i + 1), texel(i + stride), texel(i + stride + 1));
    (a * (1.0 - fx) + b * fx) * (1.0 - fy) + (c * (1.0 - fx) + d * fx) * fy
}

/// Each lane holds a bilinear footprint. The two slices have the same
/// length so both rows share the bound for a pair of adjacent texels.
#[cfg(simd)]
#[inline(always)]
fn glyph_footprints(g: &Glyph, indices: crate::render::v128::v128) -> crate::render::v128::v128 {
    use crate::render::v128::*;
    let stride = g.bw + 4;
    let top = &g.bitmap[..g.bitmap.len() - stride];
    let bottom = &g.bitmap[stride..];
    let max_idx = (g.bh + 2) * stride + g.bw + 2;
    let i0 = u32x4_extract_lane::<0>(indices) as usize;
    let i1 = u32x4_extract_lane::<1>(indices) as usize;
    let i2 = u32x4_extract_lane::<2>(indices) as usize;
    let i3 = u32x4_extract_lane::<3>(indices) as usize;
    if bottom.len() >= max_idx + 2 && i0.max(i1).max(i2).max(i3) <= max_idx {
        let tp = top.as_ptr();
        let bp = bottom.as_ptr();
        // SAFETY: `top.len() == bottom.len() >= max_idx + 2` and every `i <= max_idx`,
        // so `i..i + 2` is in-bounds of both `top` and `bottom`.
        let read = |i: usize| unsafe {
            let a = (tp.add(i) as *const u16).read_unaligned().to_le() as u32;
            let b = (bp.add(i) as *const u16).read_unaligned().to_le() as u32;
            a | (b << 16)
        };
        return u32x4(read(i0), read(i1), read(i2), read(i3));
    }
    let read = |i: usize| {
        let a = u16::from_le_bytes([top[i], top[i + 1]]) as u32;
        let b = u16::from_le_bytes([bottom[i], bottom[i + 1]]) as u32;
        a | (b << 16)
    };
    u32x4(read(i0), read(i1), read(i2), read(i3))
}

#[cfg(simd)]
#[inline]
fn sample_glyph4(g: &Glyph, v: &[crate::render::v128::v128; 2]) -> crate::render::v128::v128 {
    use crate::render::v128::*;
    if g.bitmap.is_empty() {
        return f32x4_splat(0.);
    }
    let coord = |t, size: usize| {
        let x = f32x4_sub(t, f32x4_splat(0.5));
        let x0 = f32x4_floor(x);
        let i = f32x4_add(x0, f32x4_splat(1.));
        (u32x4_min(u32x4_trunc_sat_f32x4(i), u32x4_splat(size as u32 + 2)), f32x4_sub(x, x0))
    };
    let (x, fx) = coord(v[0], g.bw);
    let (y, fy) = coord(v[1], g.bh);
    let stride = g.bw + 4;
    let indices = i32x4_add(x, i32x4_mul(y, i32x4_splat(stride as i32)));
    let pixels = glyph_footprints(g, indices);
    // Masking to a byte makes signed conversion exact.
    let byte = |n| f32x4_div(f32x4_convert_i32x4(v128_and(u32x4_shr(pixels, n), u32x4_splat(255))), f32x4_splat(255.));
    let lerp = |a, b, t| f32x4_add(f32x4_mul(a, f32x4_sub(f32x4_splat(1.), t)), f32x4_mul(b, t));
    lerp(lerp(byte(0), byte(8), fx), lerp(byte(16), byte(24), fx), fy)
}

/// Sample a quad's texture at texel coordinates of the padded rect: (sdf alpha, rgba).
fn sample(tex: &Tex, tx: f32, ty: f32, filter: Filter) -> Rgba {
    match tex {
        Tex::Glyph(g) => [0.0, 0.0, 0.0, sample_glyph(g, tx, ty)],
        Tex::Image(img) if img.sdf => {
            let (w, h) = img.icon().size();
            img.icon().sample(tx / w as f32, ty / h as f32, Filter::Linear, Filter::Linear, 0.0)
        }
        Tex::Image(img) => {
            let (w, h) = img.icon().size();
            img.icon().sample(tx / w as f32, ty / h as f32, filter, filter, 0.0)
        }
    }
}

#[cfg(simd)]
struct SdfSimd {
    cutoff255: crate::render::v128::v128,
    /// Largest byte value guaranteed `< cutoff255` (valid when `cutoff255 > 0`).
    cutoff_u8: crate::render::v128::v128,
    text_e0: crate::render::v128::v128,
    text_inv_d: crate::render::v128::v128,
    text_hi255: crate::render::v128::v128,
    sh_e0: crate::render::v128::v128,
    se_e0: crate::render::v128::v128,
    halo_inv_d: crate::render::v128::v128,
    two: crate::render::v128::v128,
    three: crate::render::v128::v128,
    bias: crate::render::v128::v128,
    mask255: crate::render::v128::v128,
    fill: [crate::render::v128::v128; 4],
    halo: [crate::render::v128::v128; 4],
}

/// Precomputed per-section SDF shader parameters in the 0..255 texel domain.
pub(super) struct SdfParams {
    pub(super) total_opacity: f32,
    pub(super) gamma: f32,
    pub(super) gamma_halo: f32,
    pub(super) edge: f32,
    pub(super) cutoff: f32,
    pub(super) fast: bool,
    cutoff255: f32,
    text_e0_255: f32,
    text_inv_d_255: f32,
    sh_e0_255: f32,
    se_e0_255: f32,
    halo_inv_d_255: f32,
    fill: Rgba,
    halo: Rgba,
    #[cfg(simd)]
    opaque_fill: Option<[u8; 4]>,
    #[cfg(simd)]
    simd: Option<SdfSimd>,
}

impl SdfParams {
    pub(super) fn new(paint: &Paint, item_opacity: f32, gamma_base: f32, fs: f32, m: &Mode) -> Self {
        let total_opacity = paint.opacity * item_opacity;
        let gamma = gamma_base / fs;
        let gamma_halo = (paint.halo_blur * 1.19 / 8.0 + gamma_base) / fs;
        let inner = 0.75 + gamma_halo;
        let edge = (6.0 - paint.halo_width / fs) / 8.0;
        let fast = gamma > 0.0
            && gamma.is_finite()
            && (!m.halo || (gamma_halo > 0.0 && gamma_halo.is_finite() && edge.is_finite()));
        let cutoff = if !fast {
            f32::NEG_INFINITY
        } else if m.halo {
            (edge - gamma_halo).min(0.75 - gamma)
        } else {
            0.75 - gamma
        };
        let fill = paint.fill.map(|c| c * total_opacity);
        let halo = paint.halo.map(|c| c * total_opacity);
        let unit_colors = (0.0..=1.0).contains(&total_opacity)
            && fill.iter().all(|&c| (0.0..=1.0).contains(&c))
            && (!m.halo || halo.iter().all(|&c| (0.0..=1.0).contains(&c)));
        #[cfg(simd)]
        let opaque_fill = m.plain.then(|| raster::opaque_pixel(fill)).flatten();
        let cutoff255 = cutoff * 255.0;
        let text_e0_255 = (0.75 - gamma) * 255.0;
        #[cfg(simd)]
        let text_hi255 = (0.75 + gamma) * 255.0;
        let text_inv_d_255 = if fast { 1.0 / (2.0 * gamma * 255.0) } else { 0.0 };
        let sh_e0_255 = (inner - gamma_halo) * 255.0;
        let se_e0_255 = (edge - gamma_halo) * 255.0;
        let halo_inv_d_255 = if fast && m.halo { 1.0 / (2.0 * gamma_halo * 255.0) } else { 0.0 };
        let fast = fast && unit_colors && text_inv_d_255.is_finite() && (!m.halo || halo_inv_d_255.is_finite());
        #[cfg(simd)]
        let simd = fast.then(|| {
            use crate::render::v128::*;
            let f = |x: f32| f32x4_splat(hoist(x));
            let lo_u8 = if cutoff255 > 0.0 { (cutoff255.ceil() as i32 - 1).clamp(0, 255) as u8 } else { 0 };
            SdfSimd {
                cutoff255: f(cutoff255),
                cutoff_u8: u8x16_splat(hoist(lo_u8)),
                text_e0: f(text_e0_255),
                text_inv_d: f(text_inv_d_255),
                text_hi255: f(text_hi255),
                sh_e0: f(sh_e0_255),
                se_e0: f(se_e0_255),
                halo_inv_d: f(halo_inv_d_255),
                two: f(2.0),
                three: f(3.0),
                bias: f(0.5_f32.next_down()),
                mask255: u32x4_splat(hoist(255)),
                fill: fill.map(f),
                halo: halo.map(f),
            }
        });
        Self {
            total_opacity,
            gamma,
            gamma_halo,
            edge,
            cutoff,
            fast,
            cutoff255,
            text_e0_255,
            text_inv_d_255,
            sh_e0_255,
            se_e0_255,
            halo_inv_d_255,
            fill,
            halo,
            #[cfg(simd)]
            opaque_fill,
            #[cfg(simd)]
            simd,
        }
    }

    #[inline(always)]
    fn shade_scalar<const MODE: u8>(&self, dist255: f32) -> Option<Rgba> {
        if dist255 < self.cutoff255 {
            return None;
        }
        let ss = |e0: f32, inv_d: f32| {
            let t = ((dist255 - e0) * inv_d).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        match MODE {
            SDF_PLAIN => {
                let alpha = ss(self.text_e0_255, self.text_inv_d_255);
                Some(self.fill.map(|c| c * alpha))
            }
            SDF_HALO => {
                let a = ss(self.se_e0_255, self.halo_inv_d_255).min(1.0 - ss(self.sh_e0_255, self.halo_inv_d_255));
                Some(self.halo.map(|c| c * a))
            }
            _ => {
                let alpha = ss(self.text_e0_255, self.text_inv_d_255);
                let a_halo = ss(self.se_e0_255, self.halo_inv_d_255).min(1.0 - ss(self.sh_e0_255, self.halo_inv_d_255));
                let hw = (1.0 - self.fill[3] * alpha) * a_halo;
                Some(std::array::from_fn(|k| self.fill[k] * alpha + self.halo[k] * hw))
            }
        }
    }
}

#[cfg(simd)]
#[inline(always)]
fn eval_ss4(
    dist255: crate::render::v128::v128,
    e0: crate::render::v128::v128,
    inv_d: crate::render::v128::v128,
    two: crate::render::v128::v128,
    three: crate::render::v128::v128,
    k: &crate::render::x4::K,
) -> crate::render::v128::v128 {
    use crate::render::v128::*;
    let t = f32x4_clamp01(f32x4_mul(f32x4_sub(dist255, e0), inv_d), k.zero, k.one);
    f32x4_mul(f32x4_mul(t, t), f32x4_sub(three, f32x4_mul(two, t)))
}

/// Compact inline SrcOver blend for SDF outputs already in `[0, 1]`.
/// Avoids a function call (which would spill/reload live SIMD registers across the call)
/// and omits clamping and the separate opaque branch already handled by `opaque_fill`.
#[cfg(simd)]
#[inline(always)]
fn blend_sdf4(
    target: &mut Target,
    i: usize,
    c: [crate::render::v128::v128; 4],
    draw: crate::render::v128::v128,
    s: &SdfSimd,
    k: &crate::render::x4::K,
) {
    use crate::render::v128::*;
    let dst = target.px[i..i + 4].as_mut_ptr() as *mut v128;
    let orig = unsafe { v128_load(dst as *const v128) };
    let inv = f32x4_sub(k.one, c[3]);
    let ch = |src: v128, dst_bits: v128| {
        let dst_f = f32x4_convert_u32x4(dst_bits);
        i32x4_min(
            i32x4_trunc_sat_f32x4(f32x4_add(f32x4_add(f32x4_mul(src, k.f255), f32x4_mul(dst_f, inv)), s.bias)),
            s.mask255,
        )
    };
    let b0 = ch(c[0], v128_and(orig, s.mask255));
    let b1 = ch(c[1], v128_and(u32x4_shr(orig, 8), s.mask255));
    let b2 = ch(c[2], v128_and(u32x4_shr(orig, 16), s.mask255));
    let b3 = ch(c[3], u32x4_shr(orig, 24));
    let out = v128_or(v128_or(b0, u32x4_shl(b1, 8)), v128_or(u32x4_shl(b2, 16), u32x4_shl(b3, 24)));
    unsafe { v128_store(dst, v128_bitselect(out, orig, draw)) };
}

#[cfg(simd)]
#[inline(always)]
fn shade_and_blend_sdf4<const MODE: u8>(
    target: &mut Target,
    i: usize,
    dist255: crate::render::v128::v128,
    keep: crate::render::v128::v128,
    params: &SdfParams,
    s: &SdfSimd,
    k: &crate::render::x4::K,
) {
    use crate::render::v128::*;
    let active = v128_not(f32x4_lt(dist255, s.cutoff255));
    let draw = v128_and(keep, active);
    if !v128_any_true(draw) {
        return;
    }
    if MODE != SDF_HALO
        && let Some(px) = params.opaque_fill
        && u32x4_all_true(v128_and(keep, f32x4_ge(dist255, s.text_hi255)))
    {
        target.px[i..i + 4].fill(px);
        return;
    }
    let c = match MODE {
        SDF_PLAIN => {
            let alpha = eval_ss4(dist255, s.text_e0, s.text_inv_d, s.two, s.three, k);
            s.fill.map(|c| f32x4_mul(c, alpha))
        }
        SDF_HALO => {
            let se = eval_ss4(dist255, s.se_e0, s.halo_inv_d, s.two, s.three, k);
            let sh = eval_ss4(dist255, s.sh_e0, s.halo_inv_d, s.two, s.three, k);
            let a = f32x4_pmin(se, f32x4_sub(k.one, sh));
            s.halo.map(|c| f32x4_mul(c, a))
        }
        _ => {
            let se = eval_ss4(dist255, s.se_e0, s.halo_inv_d, s.two, s.three, k);
            if u32x4_all_true(f32x4_le(dist255, s.text_e0)) {
                s.halo.map(|c| f32x4_mul(c, se))
            } else {
                let alpha = eval_ss4(dist255, s.text_e0, s.text_inv_d, s.two, s.three, k);
                let sh = eval_ss4(dist255, s.sh_e0, s.halo_inv_d, s.two, s.three, k);
                let a_halo = f32x4_pmin(se, f32x4_sub(k.one, sh));
                let text_a = f32x4_mul(s.fill[3], alpha);
                let hw = f32x4_mul(f32x4_sub(k.one, text_a), a_halo);
                std::array::from_fn(|j| f32x4_add(f32x4_mul(s.fill[j], alpha), f32x4_mul(s.halo[j], hw)))
            }
        }
    };
    blend_sdf4(target, i, c, draw, s, k);
}

#[cfg(not(simd))]
#[inline(always)]
fn sample_glyph_255_row_if_nonzero(
    row0: &[u8],
    row1: &[u8],
    bw: usize,
    tx_m05: f32,
    fy: f32,
    cutoff_positive: bool,
) -> Option<f32> {
    let x0 = tx_m05.floor();
    let ix = ((x0 as i32).clamp(-1, bw as i32 + 1) + 1) as usize;
    let (a, b, c, d) = (row0[ix], row0[ix + 1], row1[ix], row1[ix + 1]);
    if cutoff_positive && (a | b | c | d) == 0 {
        return None;
    }
    let fx = tx_m05 - x0;
    let top = a as f32 + (b as f32 - a as f32) * fx;
    let bot = c as f32 + (d as f32 - c as f32) * fx;
    Some(top + (bot - top) * fy)
}

#[cfg(simd)]
#[inline(always)]
fn sample_glyph_255_row(row0: &[u8], row1: &[u8], bw: usize, tx_m05: f32, fy: f32) -> f32 {
    let x0 = tx_m05.floor();
    let fx = tx_m05 - x0;
    let ix = ((x0 as i32).clamp(-1, bw as i32 + 1) + 1) as usize;
    let (a, b) = (row0[ix] as f32, row0[ix + 1] as f32);
    let (c, d) = (row1[ix] as f32, row1[ix + 1] as f32);
    let top = a + (b - a) * fx;
    let bot = c + (d - c) * fx;
    top + (bot - top) * fy
}

#[inline(always)]
fn sample_glyph_255(g: &Glyph, tx_m05: f32, ty_m05: f32) -> f32 {
    let (x0, y0) = (tx_m05.floor(), ty_m05.floor());
    let (fx, fy) = (tx_m05 - x0, ty_m05 - y0);
    let stride = g.bw + 4;
    let i = ((y0 as i32).clamp(-1, g.bh as i32 + 1) + 1) as usize * stride
        + ((x0 as i32).clamp(-1, g.bw as i32 + 1) + 1) as usize;
    let (a, b) = (g.bitmap[i] as f32, g.bitmap[i + 1] as f32);
    let (c, d) = (g.bitmap[i + stride] as f32, g.bitmap[i + stride + 1] as f32);
    let top = a + (b - a) * fx;
    let bot = c + (d - c) * fx;
    top + (bot - top) * fy
}

// Produce the same four rounded coordinates as four iterations of the scalar loop.
// Adding four times the step in one operation can change an 8-bit SDF edge.
#[cfg(simd)]
#[inline(always)]
fn sdf_advance4(cursor: &mut f32, step: f32) -> crate::render::v128::v128 {
    let a = *cursor;
    let b = a + step;
    let c = b + step;
    let d = c + step;
    *cursor = d + step;
    crate::render::v128::f32x4(a, b, c, d)
}

/// Direct axis-aligned SDF glyph quad rasterizer: no triangle split, constant `ty` per row,
/// linear `tx` stepping, zero divisions in sampling or smoothstep.
fn draw_sdf_glyph_aa<const MODE: u8>(
    target: &mut Target,
    g: &Glyph,
    pts: &[P; 4],
    [rx, ry, rw, rh]: [f32; 4],
    params: &SdfParams,
    #[cfg(simd)] k: &crate::render::x4::K,
) {
    let [left, top] = pts[0];
    let [right, bottom] = pts[3];
    let clip = target.clip;
    let x0 = (left - 0.5).ceil().max(clip[0] as f64).min(clip[2] as f64) as usize;
    let x1 = (right - 0.5).ceil().max(clip[0] as f64).min(clip[2] as f64) as usize;
    let y0 = ((top - 0.5).floor() + 1.0).max(clip[1] as f64).min(clip[3] as f64) as usize;
    let y1 = ((bottom - 0.5).floor() + 1.0).max(clip[1] as f64).min(clip[3] as f64) as usize;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let du = rw as f64 / (right - left);
    let dv = rh as f64 / (bottom - top);
    let stride = g.bw + 4;
    let w = target.w;
    let u_start = rx as f64 + (x0 as f64 + 0.5 - left) * du - 0.5;

    #[cfg(simd)]
    {
        use crate::render::v128::*;
        const MAX_COL_BLOCKS: usize = 16;
        let s = params.simd.as_ref().unwrap();
        let cutoff_positive = params.cutoff255 > 0.0;
        let cutoff_u8 = s.cutoff_u8;
        let max_x = u32x4_splat(g.bw as u32 + 2);
        let du_f = du as f32;
        let step = f32x4_splat(du_f);
        let mut start = u_start as f32;
        let mut chunk_u = sdf_advance4(&mut start, du_f);
        let all_ones = u32x4_splat(u32::MAX);
        let layer_v = u32x4_splat(target.layer as u32);
        let cull = target.cull;
        let px_len = target.px.len();
        let mut chunk_x0 = x0;
        while chunk_x0 < x1 {
            let chunk_x1 = (chunk_x0 + MAX_COL_BLOCKS * 4).min(x1);
            let width_px = chunk_x1 - chunk_x0;
            let num_blocks = width_px.div_ceil(4);
            let full_blocks = width_px / 4;
            let tail_rem = (width_px & 3) as u32;
            let tail_keep = if tail_rem == 0 { all_ones } else { u32x4_lt(k.lanes, u32x4_splat(tail_rem)) };
            let mut col_ix = [[0u32; 4]; MAX_COL_BLOCKS];
            let mut col_fx = [k.zero; MAX_COL_BLOCKS];
            let mut col_u0 = [0.0f32; MAX_COL_BLOCKS];
            for b in 0..num_blocks {
                col_u0[b] = f32x4_extract_lane::<0>(chunk_u);
                let x0_f = f32x4_floor(chunk_u);
                col_fx[b] = f32x4_sub(chunk_u, x0_f);
                let xi = u32x4_min(u32x4_trunc_sat_f32x4(f32x4_add(x0_f, k.one)), max_x);
                col_ix[b] = [
                    u32x4_extract_lane::<0>(xi),
                    u32x4_extract_lane::<1>(xi),
                    u32x4_extract_lane::<2>(xi),
                    u32x4_extract_lane::<3>(xi),
                ];
                // Advance each lane like the scalar loop. Four rounded additions
                // preserve the sample positions without repacking lanes per block.
                chunk_u = f32x4_add(f32x4_add(f32x4_add(f32x4_add(chunk_u, step), step), step), step);
            }
            for y in y0..y1 {
                let ty = (ry as f64 + (y as f64 + 0.5 - top) * dv) as f32 - 0.5;
                let ty0 = ty.floor();
                let yi = ((ty0 as i32).clamp(-1, g.bh as i32 + 1) + 1) as usize;
                // Rows `0..=1` and `bh+2..=bh+3` are zero-padded borders; skip when cutoff > 0.
                if cutoff_positive && (yi == 0 || yi >= g.bh + 2) {
                    continue;
                }
                let fy_s = ty - ty0;
                let fy = f32x4_splat(fy_s);
                let row0 = &g.bitmap[yi * stride..(yi + 1) * stride];
                let row1 = &g.bitmap[(yi + 1) * stride..(yi + 2) * stride];
                let row_base = y * w;
                let p0 = row0.as_ptr();
                let p1 = row1.as_ptr();
                let row_blocks = (px_len.saturating_sub(row_base + chunk_x0) / 4).min(num_blocks);
                for b in 0..row_blocks {
                    let i = row_base + chunk_x0 + b * 4;
                    let mut keep = if b < full_blocks { all_ones } else { tail_keep };
                    if cull {
                        let occ = crate::render::x4::occlusion4(target, i);
                        keep = v128_and(keep, u32x4_le(occ, layer_v));
                        if !v128_any_true(keep) {
                            continue;
                        }
                    }
                    let ix = col_ix[b];
                    // SAFETY: `row0.len() == row1.len() == stride == g.bw + 4` and `ix[j] <= g.bw + 2`,
                    // so `ix[j]..ix[j] + 2` is strictly in-bounds of both rows.
                    let read = |idx: u32| unsafe {
                        let idx = idx as usize;
                        let a = (p0.add(idx) as *const u16).read_unaligned().to_le() as u32;
                        let b = (p1.add(idx) as *const u16).read_unaligned().to_le() as u32;
                        a | (b << 16)
                    };
                    let pixels = u32x4(read(ix[0]), read(ix[1]), read(ix[2]), read(ix[3]));
                    if !cutoff_positive || v128_any_true(u8x16_sub_sat(pixels, cutoff_u8)) {
                        let fx = col_fx[b];
                        let [b0, b1, b2, b3] = k.channels_raw::<4>(pixels);
                        let top_v = f32x4_add(b0, f32x4_mul(f32x4_sub(b1, b0), fx));
                        let bot_v = f32x4_add(b2, f32x4_mul(f32x4_sub(b3, b2), fx));
                        let dist255 = f32x4_add(top_v, f32x4_mul(f32x4_sub(bot_v, top_v), fy));
                        shade_and_blend_sdf4::<MODE>(target, i, dist255, keep, params, s, k);
                    }
                }
                if row_blocks < num_blocks {
                    let mut tx = col_u0[row_blocks];
                    for x in (chunk_x0 + row_blocks * 4)..chunk_x1 {
                        let position = tx;
                        tx += du_f;
                        let i = row_base + x;
                        if !target.visible(i) {
                            continue;
                        }
                        let dist255 = sample_glyph_255_row(row0, row1, g.bw, position, fy_s);
                        if let Some(c) = params.shade_scalar::<MODE>(dist255) {
                            target.blend(i, c);
                        }
                    }
                }
            }
            chunk_x0 = chunk_x1;
        }
    }
    #[cfg(not(simd))]
    {
        let cutoff_positive = params.cutoff255 > 0.0;
        for y in y0..y1 {
            let ty = (ry as f64 + (y as f64 + 0.5 - top) * dv) as f32 - 0.5;
            let ty0 = ty.floor();
            let yi = ((ty0 as i32).clamp(-1, g.bh as i32 + 1) + 1) as usize;
            if cutoff_positive && (yi == 0 || yi >= g.bh + 2) {
                continue;
            }
            let fy = ty - ty0;
            let row0 = &g.bitmap[yi * stride..(yi + 1) * stride];
            let row1 = &g.bitmap[(yi + 1) * stride..(yi + 2) * stride];
            let row_base = y * w;
            let mut tx = u_start as f32;
            let du_f = du as f32;
            for x in x0..x1 {
                let i = row_base + x;
                if target.visible(i)
                    && let Some(dist255) = sample_glyph_255_row_if_nonzero(row0, row1, g.bw, tx, fy, cutoff_positive)
                    && let Some(c) = params.shade_scalar::<MODE>(dist255)
                {
                    target.blend(i, c);
                }
                tx += du_f;
            }
        }
    }
}

// Independent 1/32 rounding of rotated glyph corners can break the affine UV map.
// Allow floating-point noise from the final screen transform only.
pub(super) fn affine_glyph_quad([a, b, c, d]: &[P; 4]) -> bool {
    (0..2).all(|i| {
        let scale = a[i].abs() + b[i].abs() + c[i].abs() + d[i].abs();
        ((a[i] + d[i]) - (b[i] + c[i])).abs() <= 8.0 * f64::EPSILON * scale.max(1.0)
    })
}

/// A half-plane of the glyph. Keep pixel columns as integral f64 values
/// until the final span so clipping need not convert each endpoint per edge.
struct GlyphEdge {
    origin: P,
    dx: f64,
    dy: f64,
    inv_dy: f64,
    inclusive: bool,
}

impl GlyphEdge {
    fn new(a: P, b: P) -> Self {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        // Use the rasterizer's canonical endpoint for both windings, and
        // normalize non-horizontal edges to positive dy for the cut test.
        let origin = if (b[0], b[1]) < (a[0], a[1]) { b } else { a };
        Self {
            origin,
            dx: if dy < 0.0 { -dx } else { dx },
            dy: dy.abs(),
            inv_dy: if dy == 0.0 { 0.0 } else { 1.0 / dy.abs() },
            inclusive: dy < 0.0 || (dy == 0.0 && dx < 0.0),
        }
    }

    #[inline]
    fn clip(&self, cy: f64, [lo, hi]: &mut [f64; 2]) -> bool {
        let [x, y] = self.origin;
        let y_term = self.dx * (cy - y);
        if self.dy == 0.0 {
            return y_term > 0.0 || (y_term == 0.0 && self.inclusive);
        }
        let before = |center: f64| self.dy * (center - x) < y_term;
        // If the outermost center is inside, so is the rest of this span.
        let end = if self.inclusive { *lo + 0.5 } else { *hi - 0.5 };
        if before(end) != self.inclusive {
            return true;
        }
        // A reciprocal only predicts the cut. Check both neighbors with the
        // original edge products and fall back on cancellation or a tie.
        let hint = (x + y_term * self.inv_dy - 0.5).ceil();
        let cut = if before(hint - 0.5) && !before(hint + 0.5) {
            hint
        } else {
            raster::edge_cut(*lo as i64, *hi as i64, x, self.dy, y_term) as f64
        };
        if self.inclusive {
            *lo = cut;
        } else {
            *hi = cut;
        }
        *lo < *hi
    }
}

/// Direct rotated parallelogram SDF glyph quad rasterizer: single contiguous scanline span per
/// row (no diagonal triangle split) and affine `f32x4` UV stepping.
fn draw_sdf_glyph_rot<const MODE: u8>(
    target: &mut Target,
    g: &Glyph,
    pts: &[P; 4],
    [rx, ry, rw, rh]: [f32; 4],
    params: &SdfParams,
    #[cfg(simd)] k: &crate::render::x4::K,
) {
    let [p0, p1, p2, p3] = *pts;
    let e1 = [p1[0] - p0[0], p1[1] - p0[1]];
    let e2 = [p2[0] - p0[0], p2[1] - p0[1]];
    let det = e1[0] * e2[1] - e1[1] * e2[0];
    if det == 0.0 || !det.is_finite() {
        return;
    }
    let lo = |a: f64, b: f64| if b < a { b } else { a };
    let hi = |a: f64, b: f64| if b > a { b } else { a };
    let min_x = lo(lo(p0[0], p1[0]), lo(p2[0], p3[0]));
    let max_x = hi(hi(p0[0], p1[0]), hi(p2[0], p3[0]));
    let min_y = lo(lo(p0[1], p1[1]), lo(p2[1], p3[1]));
    let max_y = hi(hi(p0[1], p1[1]), hi(p2[1], p3[1]));
    let clip = target.clip;
    let bx0 = hi((min_x - 0.5).ceil(), clip[0] as f64) as i64;
    let bx1 = ((max_x - 0.5).floor() as i64).min(clip[2] as i64 - 1);
    let by0 = hi((min_y - 0.5).ceil(), clip[1] as f64) as i64;
    let by1 = ((max_y - 0.5).floor() as i64).min(clip[3] as i64 - 1);
    if bx0 > bx1 || by0 > by1 {
        return;
    }
    let perim = if det > 0.0 { [p0, p1, p3, p2] } else { [p0, p2, p3, p1] };
    let edges = std::array::from_fn::<_, 4, _>(|i| GlyphEdge::new(perim[i], perim[(i + 1) % 4]));
    let gx_u = (rw as f64 * e2[1]) / det;
    let gy_u = (-rw as f64 * e2[0]) / det;
    let gx_v = (-rh as f64 * e1[1]) / det;
    let gy_v = (rh as f64 * e1[0]) / det;
    let stride = g.bw + 4;
    if g.bitmap.len() < (g.bh + 4) * stride {
        return;
    }
    let w = target.w;
    let (du_f, dv_f) = (gx_u as f32, gx_v as f32);

    #[cfg(simd)]
    let (s, cutoff_positive, cutoff_u8, max_x_v, max_y_v, stride_v, all_ones, layer_v, step_u, step_v, tp, bp) = {
        use crate::render::v128::*;
        let s = params.simd.as_ref().unwrap();
        let tp = g.bitmap.as_ptr();
        // SAFETY: Checked `g.bitmap.len() >= (g.bh + 4) * stride` above, so `tp.add(stride)` is in-bounds.
        let bp = unsafe { tp.add(stride) };
        (
            s,
            params.cutoff255 > 0.0,
            s.cutoff_u8,
            u32x4_splat(g.bw as u32 + 2),
            u32x4_splat(g.bh as u32 + 2),
            i32x4_splat(stride as i32),
            u32x4_splat(u32::MAX),
            u32x4_splat(target.layer as u32),
            f32x4_splat(du_f),
            f32x4_splat(dv_f),
            tp,
            bp,
        )
    };

    for y in by0..=by1 {
        let cy = y as f64 + 0.5;
        let mut span = [bx0 as f64, (bx1 + 1) as f64];
        if !edges.iter().all(|edge| edge.clip(cy, &mut span)) {
            continue;
        }
        let (y, x0, x1) = (y as usize, span[0] as usize, span[1] as usize);
        let dx0 = span[0] + 0.5 - p0[0];
        let dy0 = cy - p0[1];
        let u0 = rx as f64 + gx_u * dx0 + gy_u * dy0 - 0.5;
        let v0 = ry as f64 + gx_v * dx0 + gy_v * dy0 - 0.5;
        let row_base = y * w;

        #[cfg(simd)]
        {
            use crate::render::v128::*;
            let (mut tx, mut ty) = (u0 as f32, v0 as f32);
            let mut u = sdf_advance4(&mut tx, du_f);
            let mut v = sdf_advance4(&mut ty, dv_f);
            let mut x = x0;
            while x < x1 && row_base + x + 4 <= target.px.len() {
                let i = row_base + x;
                let n = (x1 - x).min(4) as u32;
                let mut keep = if n == 4 { all_ones } else { u32x4_lt(k.lanes, u32x4_splat(n)) };
                if target.cull {
                    let occ = crate::render::x4::occlusion4(target, i);
                    keep = v128_and(keep, u32x4_le(occ, layer_v));
                }
                if v128_any_true(keep) {
                    let x0_f = f32x4_floor(u);
                    let y0_f = f32x4_floor(v);
                    let fx = f32x4_sub(u, x0_f);
                    let fy = f32x4_sub(v, y0_f);
                    let xi = u32x4_min(u32x4_trunc_sat_f32x4(f32x4_add(x0_f, k.one)), max_x_v);
                    let yi = u32x4_min(u32x4_trunc_sat_f32x4(f32x4_add(y0_f, k.one)), max_y_v);
                    let indices = i32x4_add(xi, i32x4_mul(yi, stride_v));
                    // SAFETY: `g.bitmap.len() >= (g.bh + 4) * stride`, `xi <= g.bw + 2`, and `yi <= g.bh + 2`,
                    // so `off <= (g.bh + 2) * stride + g.bw + 2` and both `tp[off..off+2]` and `bp[off..off+2]`
                    // are strictly in-bounds.
                    let read = |idx: u32| unsafe {
                        let off = idx as usize;
                        let a = (tp.add(off) as *const u16).read_unaligned().to_le() as u32;
                        let b = (bp.add(off) as *const u16).read_unaligned().to_le() as u32;
                        a | (b << 16)
                    };
                    let pixels = u32x4(
                        read(u32x4_extract_lane::<0>(indices)),
                        read(u32x4_extract_lane::<1>(indices)),
                        read(u32x4_extract_lane::<2>(indices)),
                        read(u32x4_extract_lane::<3>(indices)),
                    );
                    if !cutoff_positive || v128_any_true(u8x16_sub_sat(pixels, cutoff_u8)) {
                        let [b0, b1, b2, b3] = k.channels_raw::<4>(pixels);
                        let top_v = f32x4_add(b0, f32x4_mul(f32x4_sub(b1, b0), fx));
                        let bot_v = f32x4_add(b2, f32x4_mul(f32x4_sub(b3, b2), fx));
                        let dist255 = f32x4_add(top_v, f32x4_mul(f32x4_sub(bot_v, top_v), fy));
                        shade_and_blend_sdf4::<MODE>(target, i, dist255, keep, params, s, k);
                    }
                }
                u = f32x4_add(f32x4_add(f32x4_add(f32x4_add(u, step_u), step_u), step_u), step_u);
                v = f32x4_add(f32x4_add(f32x4_add(f32x4_add(v, step_v), step_v), step_v), step_v);
                x += 4;
            }
            let (mut tx, mut ty) = (f32x4_extract_lane::<0>(u), f32x4_extract_lane::<0>(v));
            for x in x..x1 {
                let (u, v) = (tx, ty);
                tx += du_f;
                ty += dv_f;
                let i = row_base + x;
                if !target.visible(i) {
                    continue;
                }
                let dist255 = sample_glyph_255(g, u, v);
                if let Some(c) = params.shade_scalar::<MODE>(dist255) {
                    target.blend(i, c);
                }
            }
        }
        #[cfg(not(simd))]
        {
            let _ = stride;
            let (mut tx, mut ty) = (u0 as f32, v0 as f32);
            for x in x0..x1 {
                let i = row_base + x;
                if target.visible(i) {
                    let dist255 = sample_glyph_255(g, tx, ty);
                    if let Some(c) = params.shade_scalar::<MODE>(dist255) {
                        target.blend(i, c);
                    }
                }
                tx += du_f;
                ty += dv_f;
            }
        }
    }
}

/// Dispatch an axis-aligned or rotated affine SDF glyph quad directly without splitting into triangles.
#[inline]
pub(super) fn draw_sdf_glyph_direct(
    target: &mut Target,
    g: &Glyph,
    pts: &[P; 4],
    rect: [f32; 4],
    params: &SdfParams,
    m: &Mode,
    #[cfg(simd)] k: &crate::render::x4::K,
) {
    let axis_aligned = pts[0][1] == pts[1][1]
        && pts[2][1] == pts[3][1]
        && pts[0][0] == pts[2][0]
        && pts[1][0] == pts[3][0]
        && pts[1][0] > pts[0][0]
        && pts[2][1] > pts[0][1];
    match (axis_aligned, m.plain, m.halo) {
        (true, true, false) => draw_sdf_glyph_aa::<SDF_PLAIN>(
            target,
            g,
            pts,
            rect,
            params,
            #[cfg(simd)]
            k,
        ),
        (true, false, true) => draw_sdf_glyph_aa::<SDF_HALO>(
            target,
            g,
            pts,
            rect,
            params,
            #[cfg(simd)]
            k,
        ),
        (true, true, true) => draw_sdf_glyph_aa::<SDF_BOTH>(
            target,
            g,
            pts,
            rect,
            params,
            #[cfg(simd)]
            k,
        ),
        (false, true, false) => draw_sdf_glyph_rot::<SDF_PLAIN>(
            target,
            g,
            pts,
            rect,
            params,
            #[cfg(simd)]
            k,
        ),
        (false, false, true) => draw_sdf_glyph_rot::<SDF_HALO>(
            target,
            g,
            pts,
            rect,
            params,
            #[cfg(simd)]
            k,
        ),
        (false, true, true) => draw_sdf_glyph_rot::<SDF_BOTH>(
            target,
            g,
            pts,
            rect,
            params,
            #[cfg(simd)]
            k,
        ),
        _ => {}
    }
}

/// Two varyings for affine quads, three for map-aligned quads on the globe.
/// Keep the perspective divide out of the affine pixel loop.
#[expect(clippy::too_many_arguments)]
pub(super) fn draw_textured_quad<const N: usize>(
    target: &mut Target,
    fades: Option<(&mut SymbolFades, &Item)>,
    m: &Mode,
    tex: &Tex,
    paint: &Paint,
    params: &SdfParams,
    pts: [P; 4],
    uv: [[f32; N]; 4],
) {
    let sdf = match tex {
        Tex::Glyph(_) => true,
        Tex::Image(image) => image.sdf,
    };
    let (gamma, gamma_halo, edge, cutoff) = (params.gamma, params.gamma_halo, params.edge, params.cutoff);
    // In shared blocks compose the halo and fill at their original paint
    // opacity. The placement fade applies to the resulting image once.
    let total_opacity =
        if fades.as_ref().is_some_and(|(f, _)| f.layered()) { paint.opacity } else { params.total_opacity };
    let (a, b) = ([0, 2, 1], [1, 2, 3]);
    let tri = |t: [usize; 3]| (t.map(|i| pts[i]), t.map(|i| uv[i]));
    #[cfg(not(simd))]
    // Select the plain glyph shader once per quad so the scalar inner loop
    // can skip texture dispatch and halo checks. Fades use their own blend.
    if N == 3
        && m.plain
        && !m.halo
        && params.fast
        && fades.is_none()
        && let Tex::Glyph(g) = tex
    {
        let fill = params.fill;
        let mut shade = |v: &[f32; N]| {
            let depth = v[2].recip();
            let radius = gamma * depth;
            let dist = sample_glyph(g, v[0] * depth, v[1] * depth);
            if dist < 0.75 - radius {
                return None;
            }
            let alpha = raster::smoothstep(0.75 - radius, 0.75 + radius, dist);
            Some(fill.map(|c| c * alpha))
        };
        for t in [a, b] {
            let (p, v) = tri(t);
            raster::triangle(target, None, p, v, &mut shade);
        }
        return;
    }
    let mut shade = |v: &[f32; N]| -> Option<Rgba> {
        let depth = v.get(2).map_or(1.0, |w| w.recip());
        let s = sample(tex, v[0] * depth, v[1] * depth, m.filter);
        if !sdf {
            return Some(s.map(|c| c * total_opacity));
        }
        let dist = s[3];
        let gamma = gamma * depth;
        let gamma_halo = gamma_halo * depth;
        // The far edge can contribute even below the cached, unit-depth cutoff.
        let cutoff = if N == 2 || !params.fast {
            cutoff
        } else if m.halo {
            (edge - gamma_halo).min(0.75 - gamma)
        } else {
            0.75 - gamma
        };
        if dist < cutoff {
            return None;
        }
        let mut text = [0.0f32; 4];
        let mut halo = [0.0f32; 4];
        if m.plain {
            let alpha = raster::smoothstep(0.75 - gamma, 0.75 + gamma, dist);
            text = paint.fill.map(|c| c * total_opacity * alpha);
        }
        if m.halo {
            let inner = 0.75 + gamma_halo;
            let alpha_halo = raster::smoothstep(inner - gamma_halo, inner + gamma_halo, dist);
            let a = raster::smoothstep(edge - gamma_halo, edge + gamma_halo, dist).min(1.0 - alpha_halo);
            halo = paint.halo.map(|c| c * total_opacity * a);
        }
        let out: Rgba = if m.plain && m.halo {
            std::array::from_fn(|k| text[k] + (1.0 - text[3]) * halo[k])
        } else if m.halo {
            halo
        } else {
            text
        };
        Some(out)
    };
    if let Some((fades, item)) = fades {
        let mut blend = |t: &mut Target, i, c| fades.blend(t, i, c, item.opacity, item.outgoing);
        for t in [a, b] {
            let (p, v) = tri(t);
            raster::triangle_with_blend(target, None, p, v, &mut shade, &mut blend);
        }
        return;
    }
    // Sample the texture and shade four adjacent pixels at a time.
    #[cfg(simd)]
    {
        use crate::render::v128::*;
        use crate::render::x4;
        let f = |x: f32| f32x4_splat(hoist(x));
        let to = total_opacity;
        // Fast path for non-SDF color icons: skip all SDF smoothstep/halo setup, hoist the icon
        // mip level and dimensions once per quad, and skip blending transparent 4-pixel footprints.
        if !sdf && let Tex::Image(img) = tex {
            let level = img.icon().level(m.filter, m.filter, 0.0);
            let (wf, hf) = (f(level.0.w as f32), f(level.0.h as f32));
            let full_opacity = to == 1.0;
            let tov = f(to);
            let one = f(1.0);
            let mut shade4 = |v: &[v128; N], k: &x4::K| {
                let (tx, ty) = if N == 3 {
                    let depth = f32x4_div(one, v[2]);
                    (f32x4_mul(v[0], depth), f32x4_mul(v[1], depth))
                } else {
                    (v[0], v[1])
                };
                let Some(c) = x4::sample_icon(level, f32x4_div(tx, wf), f32x4_div(ty, hf), k) else {
                    return x4::Shaded { draw: k.zero, c: [k.zero; 4], uniform: None };
                };
                let c = if full_opacity { c } else { c.map(|x| f32x4_mul(x, tov)) };
                x4::Shaded { draw: k.all_ones, c, uniform: None }
            };
            if let Some(q) = raster::convex_quad(a, b, &pts) {
                x4::quad(target, None, q, tri(a), tri(b), &mut shade, &mut shade4);
            } else {
                for t in [a, b] {
                    let (p, v) = tri(t);
                    x4::triangle(target, None, p, v, &mut shade, &mut shade4);
                }
            }
            return;
        }
        let (fill, halo, one) = (paint.fill.map(|c| f(c * to)), paint.halo.map(|c| f(c * to)), f(1.0));
        let (base, edge, gamma, gamma_halo) = (f(0.75), f(edge), f(gamma), f(gamma_halo));
        let img_level = match tex {
            Tex::Image(img) => {
                let level = img.icon().level(Filter::Linear, Filter::Linear, 0.0);
                Some((level, f(level.0.w as f32), f(level.0.h as f32)))
            }
            Tex::Glyph(_) => None,
        };
        let steps = |depth| {
            let radius = f32x4_mul(gamma, depth);
            let halo_radius = f32x4_mul(gamma_halo, depth);
            let text = m.plain.then(|| x4::Smoothstep::varying(base, radius));
            let halo = m.halo.then(|| {
                (
                    x4::Smoothstep::varying(f32x4_add(base, halo_radius), halo_radius),
                    x4::Smoothstep::varying(edge, halo_radius),
                )
            });
            let cutoff = if N == 2 || !params.fast {
                f32x4_splat(cutoff)
            } else if m.halo {
                x4::min(f32x4_sub(edge, halo_radius), f32x4_sub(base, radius))
            } else {
                f32x4_sub(base, radius)
            };
            (text, halo, cutoff)
        };
        let affine = steps(one);
        let mut shade4 = |v: &[v128; N], k: &x4::K| {
            let depth = v.get(2).map_or(one, |w| f32x4_div(one, *w));
            let v = [f32x4_mul(v[0], depth), f32x4_mul(v[1], depth)];
            let draw = k.all_ones;
            let dist = match tex {
                Tex::Image(_) => {
                    let (level, wf, hf) = img_level.unwrap();
                    match x4::sample_icon(level, f32x4_div(v[0], wf), f32x4_div(v[1], hf), k) {
                        Some(c) => c[3],
                        // A zero SDF sample still contributes when large halo blur pushes `cutoff <= 0`.
                        None => k.zero,
                    }
                }
                Tex::Glyph(g) => sample_glyph4(g, &v),
            };
            if N == 3 && sdf && m.plain && !m.halo && params.fast {
                let radius = f32x4_mul(gamma, depth);
                if u32x4_all_true(f32x4_lt(dist, f32x4_sub(base, radius))) {
                    return x4::Shaded { draw: u32x4_splat(0), c: [f32x4_splat(0.0); 4], uniform: None };
                }
                let alpha = x4::Smoothstep::varying(base, radius).eval(dist, k);
                return x4::Shaded { draw, c: fill.map(|x| f32x4_mul(x, alpha)), uniform: None };
            }
            let (text_ss, halo_ss, cutoff) = if N == 2 { &affine } else { &steps(depth) };
            if u32x4_all_true(f32x4_lt(dist, *cutoff)) {
                return x4::Shaded { draw: u32x4_splat(0), c: [f32x4_splat(0.0); 4], uniform: None };
            }
            let text = match text_ss {
                Some(ss) => {
                    let alpha = ss.eval(dist, k);
                    fill.map(|c| f32x4_mul(c, alpha))
                }
                None => [f32x4_splat(0.0); 4],
            };
            let halo = match halo_ss {
                Some((sh, se)) => {
                    let a = x4::min(se.eval(dist, k), f32x4_sub(one, sh.eval(dist, k)));
                    halo.map(|c| f32x4_mul(c, a))
                }
                None => [f32x4_splat(0.0); 4],
            };
            let c = if m.plain && m.halo {
                std::array::from_fn(|c| f32x4_add(text[c], f32x4_mul(f32x4_sub(one, text[3]), halo[c])))
            } else if m.halo {
                halo
            } else {
                text
            };
            x4::Shaded { draw, c, uniform: None }
        };
        if let Some(q) = raster::convex_quad(a, b, &pts) {
            x4::quad(target, None, q, tri(a), tri(b), &mut shade, &mut shade4);
        } else {
            for t in [a, b] {
                let (p, v) = tri(t);
                x4::triangle(target, None, p, v, &mut shade, &mut shade4);
            }
        }
    }
    #[cfg(not(simd))]
    for t in [a, b] {
        let (p, v) = tri(t);
        raster::triangle(target, None, p, v, &mut shade);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    fn js_round32(v: f64) -> f64 {
        crate::expression::js::round(v)
    }

    #[test]
    fn rotated_glyph_spans_match_pixel_center_tests() {
        // Include both windings, pixel-center ties, nearly horizontal edges
        // and intersections computed from a distant endpoint.
        let half = 3.5_f64;
        for a in [[-999999999., -999999999.], [0.5, half], [half, half], [9., -2.]] {
            for b in [[0.5, 0.5], [8.5, half.next_down()], [8.5, half], [8.5, half.next_up()], [half, 9.]] {
                for (p, q) in [(a, b), (b, a)] {
                    let edge = GlyphEdge::new(p, q);
                    let [x, y] = if (p[0], p[1]) < (q[0], q[1]) { p } else { q };
                    let (dx, dy) = (q[0] - p[0], q[1] - p[1]);
                    for row in 0..9 {
                        let cy = row as f64 + 0.5;
                        let mut span = [1., 8.];
                        let visible = edge.clip(cy, &mut span);
                        for col in 1..8 {
                            let cx = col as f64 + 0.5;
                            let cross = dx * (cy - y) - dy * (cx - x);
                            let inside = cross > 0. || (cross == 0. && (dy < 0. || (dy == 0. && dx < 0.)));
                            assert_eq!(visible && span[0] <= cx && cx < span[1], inside, "{p:?} {q:?} at {cx},{cy}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn globe_glyph_uses_pixel_depth_for_texels_and_smoothing() {
        let m = Mode { plain: true, halo: false, is_text: true, filter: Filter::Linear };
        let paint = Paint { fill: [1.; 4], halo: [0.; 4], opacity: 1., halo_width: 0., halo_blur: 0. };
        let params = SdfParams::new(&paint, 1., 0.105, 1., &m);
        let pts = [[0., 0.], [8., 0.], [0., 1.], [8., 1.]];
        // The right edge is twice as far away. Interpolate between the centers
        // of two texels, once on a ramp and once below the near edge's cutoff.
        let left = [1.5, 1.5, 1.];
        let right = [2.5 * 0.5, 1.5 * 0.5, 0.5];
        for [a, b] in [[173, 218], [157, 157]] {
            let mut bitmap = vec![0; 6 * 5];
            bitmap[14..16].copy_from_slice(&[a, b]);
            let tex = Tex::Glyph(Rc::new(Glyph {
                bitmap,
                bw: 2,
                bh: 1,
                metrics: Default::default(),
                double: false,
                reserved: false,
            }));
            let mut t = Target::new(8, 1);
            draw_textured_quad(&mut t, None, &m, &tex, &paint, &params, pts, [left, right, left, right]);

            // A transparent halo takes the general SDF path but must not
            // change the fill, including the partially covered far edge.
            let halo = Mode { halo: true, ..m };
            let halo_params = SdfParams::new(&paint, 1., 0.105, 1., &halo);
            let mut reference = Target::new(8, 1);
            draw_textured_quad(
                &mut reference,
                None,
                &halo,
                &tex,
                &paint,
                &halo_params,
                pts,
                [left, right, left, right],
            );
            assert_eq!(t.px, reference.px);
            for x in 0..8 {
                let u = (x as f32 + 0.5) / 8.;
                let w = 1. / (1. - 0.5 * u);
                let texel = (a as f32 + (b as f32 - a as f32) * (0.5 * u * w)) / 255.;
                let alpha = raster::smoothstep(0.75 - 0.105 * w, 0.75 + 0.105 * w, texel);
                assert_eq!(t.px[x], raster::blend_pixel([0; 4], [alpha; 4]), "x={x}, texels={a},{b}");
            }
        }
    }

    #[test]
    fn quantized_rotation_can_require_two_uv_maps() {
        let (s, c) = 17_f64.to_radians().sin_cos();
        let pts = [[-10., -16.], [6., -16.], [-10., 14.], [6., 14.]].map(|[x, y]| [x * c - y * s, x * s + y * c]);
        assert!(affine_glyph_quad(&pts));
        let rounded = pts.map(|p| p.map(|v| js_round32(v * 32.) / 32.));
        assert!(!affine_glyph_quad(&rounded));
        assert!(!affine_glyph_quad(&rounded.map(|[x, y]| [y, x])));
    }

    #[test]
    fn axis_aligned_glyph_precomputed_columns_match_last_row_tail_and_wide_quads() {
        let (bw, bh) = (10usize, 12usize);
        let stride = bw + 4;
        let mut bitmap = vec![0u8; stride * (bh + 4)];
        for y in 0..bh {
            for x in 0..bw {
                let dx = x as f32 - 4.5;
                let dy = y as f32 - 5.5;
                let d = (230.0 - (dx * dx + dy * dy).sqrt() * 28.0).clamp(0.0, 255.0);
                bitmap[(y + 2) * stride + (x + 2)] = d as u8;
            }
        }
        let g = Rc::new(Glyph { bitmap, bw, bh, metrics: Default::default(), double: false, reserved: false });
        let tex = Tex::Glyph(Rc::clone(&g));
        let rect = [0.0f32, 0.0, (bw + 2) as f32, (bh + 2) as f32];
        let uv = [[rect[0], rect[1]], [rect[2], rect[1]], [rect[0], rect[3]], [rect[2], rect[3]]];
        let paint = Paint {
            fill: [0.1, 0.2, 0.3, 1.0],
            halo: [0.95, 0.9, 0.85, 1.0],
            opacity: 1.0,
            halo_width: 1.25,
            halo_blur: 0.25,
        };
        #[cfg(simd)]
        let k = crate::render::x4::K::new();
        for (plain, halo) in [(true, false), (false, true), (true, true)] {
            let m = Mode { plain, halo, is_text: true, filter: Filter::Linear };
            let params = SdfParams::new(&paint, 1.0, 0.105, 0.75, &m);
            // Case 1: touches the final row and final 3 pixels of the target (forces scalar tail).
            // Case 2: wider than 64 px (exercises wide fallback path).
            for (w, h, pts) in [
                (16usize, 16usize, [[1.25, 2.5], [15.75, 2.5], [1.25, 15.8], [15.75, 15.8]]),
                (80usize, 24usize, [[2.25, 1.5], [74.75, 1.5], [2.25, 21.5], [74.75, 21.5]]),
            ] {
                let mut direct = Target::new(w, h);
                draw_sdf_glyph_direct(
                    &mut direct,
                    &g,
                    &pts,
                    rect,
                    &params,
                    &m,
                    #[cfg(simd)]
                    &k,
                );
                let mut reference = Target::new(w, h);
                draw_textured_quad(&mut reference, None, &m, &tex, &paint, &params, pts, uv);
                for (px_i, (a, b)) in direct.px.iter().zip(&reference.px.data).enumerate() {
                    for ch in 0..4 {
                        assert!(
                            a[ch].abs_diff(b[ch]) <= 1,
                            "mode=({plain},{halo}) size=({w},{h}) px={px_i} ch={ch}: direct={a:?} ref={b:?}"
                        );
                    }
                }
            }
        }
    }
}
