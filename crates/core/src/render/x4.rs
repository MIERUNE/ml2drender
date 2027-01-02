//! Four pixels of a triangle row at once (WASM SIMD): the varyings, the shader and the blend of
//! `raster::triangle`, lane by lane with the same operations in the same order, so the image is
//! bit for bit the one of the scalar path (which native builds, e.g. the render-test runner, use).

use super::raster::{self, Mask, Rgba, Target};
use super::v128::*;

#[inline]
pub(crate) fn occlusion4(t: &Target, i: usize) -> v128 {
    let packed = u32::from_le_bytes(t.occ[i..i + 4].try_into().unwrap());
    u32x4_extend_low_u16x8(u16x8_extend_low_u8x16(u32x4_splat(packed)))
}

/// A shader's result for four pixels: which lanes draw (all bits set), and their premultiplied
/// colors, one vector per channel. `uniform`: every lane's color is the opaque color of this
/// pixel (`raster::opaque_pixel`), which blending stores as is.
pub struct Shaded {
    pub draw: v128,
    pub c: [v128; 4],
    pub uniform: Option<[u8; 4]>,
}

/// Vector constants, built once per triangle: V8 rematerializes `v128.const` at every use in a
/// loop, which costs more than the arithmetic here (`black_box` keeps LLVM from folding them back).
pub struct K {
    pub(crate) zero: v128,
    pub(crate) one: v128,
    pub(crate) inv255: v128,
    pub(crate) f255: v128,
    pub(crate) half: v128,
    dx_lo: v128,
    dx_hi: v128,
    pub(crate) all_ones: v128,
    pub(crate) lanes: v128,
    #[cfg(not(target_arch = "x86_64"))]
    pub(crate) channel: [v128; 4],
    #[cfg(target_arch = "x86_64")]
    mask255: v128,
    pub(crate) alpha_ff: v128,
    one_i: v128,
    neg_one_i: v128,
}

impl K {
    /// Unpack a single channel `c` (`0..=255.0` as `f32x4`) of one RGBA8 pixel per lane.
    #[inline(always)]
    pub fn channel_raw(&self, g: v128, c: usize) -> v128 {
        #[cfg(not(target_arch = "x86_64"))]
        {
            f32x4_convert_u32x4(u8x16_swizzle(g, self.channel[c]))
        }
        #[cfg(target_arch = "x86_64")]
        {
            let bits = match c {
                0 => v128_and(g, self.mask255),
                1 => v128_and(u32x4_shr(g, 8), self.mask255),
                2 => v128_and(u32x4_shr(g, 16), self.mask255),
                3 => u32x4_shr(g, 24),
                _ => unreachable!(),
            };
            f32x4_convert_u32x4(bits)
        }
    }

    /// Unpack the first `C` channels (`0..=255.0` as `f32x4`) of one RGBA8 pixel per lane.
    #[inline(always)]
    pub fn channels_raw<const C: usize>(&self, g: v128) -> [v128; C] {
        std::array::from_fn(|c| self.channel_raw(g, c))
    }

    pub fn new() -> K {
        let f = |x: f32| f32x4_splat(hoist(x));
        #[cfg(not(target_arch = "x86_64"))]
        let channel = std::array::from_fn(|k| {
            let k = k as u8;
            u8x16(k, 255, 255, 255, k + 4, 255, 255, 255, k + 8, 255, 255, 255, k + 12, 255, 255, 255)
        });
        let lanes = u32x4(0, 1, 2, hoist(3));
        #[cfg(target_arch = "x86_64")]
        let mask255 = u32x4_splat(hoist(0xff));
        let alpha_ff = u32x4_splat(hoist(0xff00_0000));
        let one_i = i32x4_splat(hoist(1));
        let neg_one_i = i32x4_splat(hoist(-1));
        let all_ones = u32x4_splat(hoist(u32::MAX));
        let dx_lo = f64x2(0.5, hoist(1.5));
        let dx_hi = f64x2(2.5, hoist(3.5));
        K {
            zero: f(0.0),
            one: f(1.0),
            inv255: f(1.0 / 255.0),
            f255: f(255.0),
            half: f(0.5),
            dx_lo,
            dx_hi,
            all_ones,
            lanes,
            #[cfg(not(target_arch = "x86_64"))]
            channel,
            #[cfg(target_arch = "x86_64")]
            mask255,
            alpha_ff,
            one_i,
            neg_one_i,
        }
    }
}

/// `raster::triangle`, shading four pixels at a time with `shade4` (lanes = consecutive pixels of a
/// row), which must agree with `shade` lane by lane. Leftover pixels of a row use `shade`.
pub fn triangle<const N: usize>(
    t: &mut Target,
    mask: Option<&Mask>,
    p: [[f64; 2]; 3],
    v: [[f32; N]; 3],
    shade: &mut impl FnMut(&[f32; N]) -> Option<Rgba>,
    shade4: &mut impl FnMut(&[v128; N], &K) -> Shaded,
) {
    let Some((setup, gx, gy)) = raster::triangle_setup(t.clip, p, v) else { return };
    let (p0x, p0y) = (p[0][0], p[0][1]);
    let k = K::new();
    setup.runs(|y, x0, x1| {
        let dy = y as f64 + 0.5 - p0y;
        let plane = raster::RowPlane { row: std::array::from_fn(|k| v[0][k] as f64 + gy[k] * dy), gx, p0x };
        row_pub(t, mask, &k, y, x0, x1, x0, plane, plane, shade, shade4);
    });
}

/// `triangle` for two triangles `a` (with corner `q[0]`) and `b` (with `q[2]`) that share their
/// edge `q[1]`–`q[3]` and make up the strictly convex quad `q` (`raster::QuadSetup`).
pub fn quad<const N: usize>(
    t: &mut Target,
    mask: Option<&Mask>,
    q: [[f64; 2]; 4],
    a: ([[f64; 2]; 3], [[f32; N]; 3]),
    b: ([[f64; 2]; 3], [[f32; N]; 3]),
    shade: &mut impl FnMut(&[f32; N]) -> Option<Rgba>,
    shade4: &mut impl FnMut(&[v128; N], &K) -> Shaded,
) {
    let Some(quad) = raster::QuadSetup::new(t.clip, q, a, b) else { return };
    let k = K::new();
    quad.setup.runs(|y, x0, x1| {
        let (cut, l, r) = quad.row(y, x0, x1);
        row_pub(t, mask, &k, y, x0, x1, cut, l, r, shade, shade4);
    });
}

struct RowPlaneVec<const N: usize> {
    lo: [v128; N],
    hi: [v128; N],
    step4: [v128; N],
}

impl<const N: usize> RowPlaneVec<N> {
    #[inline(always)]
    fn new(p: &raster::RowPlane<N>, x: usize, k: &K) -> Self {
        let left = f64x2_splat(x as f64);
        let p0x = f64x2_splat(p.p0x);
        let dx_lo = f64x2_sub(f64x2_add(left, k.dx_lo), p0x);
        let dx_hi = f64x2_sub(f64x2_add(left, k.dx_hi), p0x);
        let mut lo = [k.zero; N];
        let mut hi = [k.zero; N];
        let mut step4 = [k.zero; N];
        for i in 0..N {
            let row = f64x2_splat(p.row[i]);
            let gx = f64x2_splat(p.gx[i]);
            lo[i] = f64x2_add(row, f64x2_mul(gx, dx_lo));
            hi[i] = f64x2_add(row, f64x2_mul(gx, dx_hi));
            step4[i] = f64x2_splat(p.gx[i] * 4.0);
        }
        Self { lo, hi, step4 }
    }

    #[inline(always)]
    fn load(&self) -> [v128; N] {
        std::array::from_fn(|i| {
            u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(self.lo[i]), f32x4_demote_f64x2_zero(self.hi[i]))
        })
    }

    #[inline(always)]
    fn advance(&mut self) {
        for i in 0..N {
            self.lo[i] = f64x2_add(self.lo[i], self.step4[i]);
            self.hi[i] = f64x2_add(self.hi[i], self.step4[i]);
        }
    }
}

#[expect(clippy::too_many_arguments)]
#[inline(always)]
pub(super) fn row_pub<const N: usize>(
    t: &mut Target,
    mask: Option<&Mask>,
    k: &K,
    y: usize,
    x0: usize,
    x1: usize,
    cut: usize,
    l: raster::RowPlane<N>,
    r: raster::RowPlane<N>,
    shade: &mut impl FnMut(&[f32; N]) -> Option<Rgba>,
    shade4: &mut impl FnMut(&[v128; N], &K) -> Shaded,
) {
    row_with(t, mask, k, y, x0, x1, cut, l, r, shade, |t, i, vary, keep| {
        let s = shade4(vary, k);
        let draw = v128_and(s.draw, keep);
        match s.uniform {
            Some(px) if u32x4_all_true(draw) => t.px[i..i + 4].fill(px),
            _ if v128_any_true(draw) => blend(t, i, s.c, draw),
            _ => {}
        }
    });
}

/// Interpolate `l` before `cut` and `r` from it on. The writer receives the visibility
/// mask including clipped tail lanes and must preserve every masked-out destination.
#[expect(clippy::too_many_arguments)]
#[inline(always)]
pub(super) fn row_with<const N: usize>(
    t: &mut Target,
    mask: Option<&Mask>,
    k: &K,
    y: usize,
    x0: usize,
    x1: usize,
    cut: usize,
    l: raster::RowPlane<N>,
    r: raster::RowPlane<N>,
    shade: &mut impl FnMut(&[f32; N]) -> Option<Rgba>,
    mut write4: impl FnMut(&mut Target, usize, &[v128; N], v128),
) {
    let w = t.w;
    // Clip a contiguous mask once per scanline. Only masks with holes need per-lane checks.
    let (x0, x1, mask) = match mask.and_then(|m| m.clip_run(y, x0, x1)) {
        Some(r) if r.is_empty() => return,
        Some(r) => (r.start, r.end, None),
        None => (x0, x1, mask),
    };
    let mut on_left = x0 < cut;
    let mut cur = RowPlaneVec::new(if on_left { &l } else { &r }, x0, k);
    let layer_v = u32x4_splat(t.layer as u32);
    let row_base = y * w;
    let mut x = x0;
    // Groups of four from x0; the last one's lanes past x1 are masked (but read and written
    // back as they were), unless they would run past the image.
    while x < x1 && row_base + x + 4 <= t.px.len() {
        let i = row_base + x;
        let n = (x1 - x).min(4) as u32;
        let mut keep = if n == 4 { k.all_ones } else { u32x4_lt(k.lanes, u32x4_splat(n)) };
        if t.cull {
            let occ = occlusion4(t, i);
            keep = v128_and(keep, u32x4_le(occ, layer_v));
        }
        if let Some(m) = mask {
            let lane = |j: usize| if j < n as usize && m.get(x + j, y) { u32::MAX } else { 0 };
            keep = v128_and(keep, u32x4(lane(0), lane(1), lane(2), lane(3)));
        }
        let left_vary = if on_left && x + 4 > cut {
            let a = cur.load();
            cur = RowPlaneVec::new(&r, x, k);
            on_left = false;
            Some(a)
        } else {
            None
        };
        if v128_any_true(keep) {
            let vary = match left_vary {
                Some(a) => {
                    let left = u32x4_lt(k.lanes, u32x4_splat((cut - x) as u32));
                    let b = cur.load();
                    std::array::from_fn(|j| v128_bitselect(a[j], b[j], left))
                }
                None => cur.load(),
            };
            write4(t, i, &vary, keep);
        }
        cur.advance();
        x += 4;
    }
    for x in x..x1 {
        if mask.is_some_and(|m| !m.get(x, y)) || !t.visible(row_base + x) {
            continue;
        }
        let p = if x < cut { &l } else { &r };
        let dx = x as f64 + 0.5 - p.p0x;
        let vary: [f32; N] = std::array::from_fn(|k| (p.row[k] + p.gx[k] * dx) as f32);
        if let Some(c) = shade(&vary) {
            t.blend(row_base + x, c);
        }
    }
}

/// `Target::blend` of the four pixels from `i` where `draw` is set (`raster::blend_pixel`'s
/// operations, with the lanes holding pixels instead of channels).
#[cfg_attr(all(target_arch = "wasm32", target_feature = "simd128"), inline)]
#[cfg_attr(not(all(target_arch = "wasm32", target_feature = "simd128")), inline(never))]
pub(crate) fn blend(t: &mut Target, i: usize, c: [v128; 4], draw: v128) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use fearless_simd::{SimdInto, WasmSimd128};

        let simd = WasmSimd128::assume_supported();
        let pixels = (&mut t.px[i..i + 4]).try_into().unwrap();
        let (zero, one) = (f32x4_splat(0.0), f32x4_splat(1.0));
        let color = c.map(|v| f32x4_clamp01(v, zero, one).simd_into(simd));
        super::simd::blend(simd, pixels, color, draw.simd_into(simd));
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let zero = f32x4_splat(0.0);
        let one = f32x4_splat(1.0);
        let f255 = f32x4_splat(255.0);
        let bias = f32x4_splat(0.5_f32.next_down());
        let dst = t.px[i..i + 4].as_mut_ptr() as *mut v128;
        let a = f32x4_clamp01(c[3], zero, one);
        let r = f32x4_clamp01(c[0], zero, one);
        let g = f32x4_clamp01(c[1], zero, one);
        let b = f32x4_clamp01(c[2], zero, one);
        if u32x4_all_true(v128_or(f32x4_ge(a, one), v128_not(draw))) {
            let to_u8 = |val: v128| i32x4_trunc_sat_f32x4(f32x4_add(val, bias));
            let out = v128_or(
                v128_or(to_u8(f32x4_mul(r, f255)), u32x4_shl(to_u8(f32x4_mul(g, f255)), 8)),
                v128_or(u32x4_shl(to_u8(f32x4_mul(b, f255)), 16), u32x4_splat(0xff00_0000)),
            );
            let final_px = if u32x4_all_true(draw) {
                out
            } else {
                let orig = unsafe { v128_load(dst as *const v128) };
                v128_bitselect(out, orig, draw)
            };
            unsafe { v128_store(dst, final_px) };
            return;
        }
        let max255 = i32x4_splat(255);
        let mask255 = u32x4_splat(255);
        let orig = unsafe { v128_load(dst as *const v128) };
        let inv = f32x4_sub(one, a);
        let ch = |src: v128, dst_bits: v128| {
            let dst = f32x4_convert_u32x4(dst_bits);
            i32x4_min(
                i32x4_trunc_sat_f32x4(f32x4_add(f32x4_add(f32x4_mul(src, f255), f32x4_mul(dst, inv)), bias)),
                max255,
            )
        };
        let b0 = ch(r, v128_and(orig, mask255));
        let b1 = ch(g, v128_and(u32x4_shr(orig, 8), mask255));
        let b2 = ch(b, v128_and(u32x4_shr(orig, 16), mask255));
        let b3 = ch(a, u32x4_shr(orig, 24));
        let out = v128_or(v128_or(b0, u32x4_shl(b1, 8)), v128_or(u32x4_shl(b2, 16), u32x4_shl(b3, 24)));
        unsafe { v128_store(dst, v128_bitselect(out, orig, draw)) };
    }
}

/// Blend four contiguous pixels from `i` into `t`, respecting `t.cull` occlusion if active.
#[inline]
pub(crate) fn blend_row4(t: &mut Target, i: usize, c: [v128; 4]) {
    let draw = if t.cull {
        let occ = occlusion4(t, i);
        u32x4_le(occ, u32x4_splat(t.layer as u32))
    } else {
        u32x4_splat(u32::MAX)
    };
    if v128_any_true(draw) {
        blend(t, i, c, draw);
    }
}

/// Store four opaque pixels whose RGB channels are already in `[0, 1]`.
#[inline(always)]
pub(crate) fn store_opaque_unit4(t: &mut Target, i: usize, c: [v128; 4], f255: v128, bias: v128, max255: v128) {
    let to_u8 = |val: v128| i32x4_min(i32x4_trunc_sat_f32x4(f32x4_add(f32x4_mul(val, f255), bias)), max255);
    let out = v128_or(
        v128_or(to_u8(c[0]), u32x4_shl(to_u8(c[1]), 8)),
        v128_or(u32x4_shl(to_u8(c[2]), 16), u32x4_splat(hoist(0xff00_0000))),
    );
    unsafe { v128_store(t.px[i..i + 4].as_mut_ptr() as *mut v128, out) };
}

/// Store four opaque pixels whose RGB channels are provably within `[0, 1]` (skipping redundant
/// upper clamping) directly to `dst` with a pre-hoisted alpha mask `0xff00_0000`.
#[inline(always)]
pub(crate) fn store_opaque_rgb4_block(dst: &mut [[u8; 4]; 4], rgb: [v128; 3], f255: v128, bias: v128, alpha_ff: v128) {
    let to_u8 = |val: v128| i32x4_trunc_sat_f32x4(f32x4_add(f32x4_mul(val, f255), bias));
    let out =
        v128_or(v128_or(to_u8(rgb[0]), u32x4_shl(to_u8(rgb[1]), 8)), v128_or(u32x4_shl(to_u8(rgb[2]), 16), alpha_ff));
    unsafe { v128_store(dst.as_mut_ptr() as *mut v128, out) };
}

/// Store four opaque pixels whose RGB channels are provably within `[0, 1]` at `t.px[i..i + 4]`.
#[inline(always)]
pub(crate) fn store_opaque_rgb4(t: &mut Target, i: usize, rgb: [v128; 3], f255: v128, bias: v128, alpha_ff: v128) {
    let block: &mut [[u8; 4]; 4] = (&mut t.px[i..i + 4]).try_into().unwrap();
    store_opaque_rgb4_block(block, rgb, f255, bias, alpha_ff);
}

/// Compact inline SrcOver blend for premultiplied `[0, 1]` colors (omitting clamping and
/// the separate opaque branch when the caller already fast-paths opaque runs).
#[expect(clippy::too_many_arguments)]
#[inline(always)]
pub(crate) fn blend_unit4(
    t: &mut Target,
    i: usize,
    c: [v128; 4],
    draw: v128,
    one: v128,
    f255: v128,
    bias: v128,
    mask255: v128,
) {
    let dst = t.px[i..i + 4].as_mut_ptr() as *mut v128;
    let orig = unsafe { v128_load(dst as *const v128) };
    let inv = f32x4_sub(one, c[3]);
    let ch = |src: v128, dst_bits: v128| {
        let dst_f = f32x4_convert_u32x4(dst_bits);
        i32x4_min(
            i32x4_trunc_sat_f32x4(f32x4_add(f32x4_add(f32x4_mul(src, f255), f32x4_mul(dst_f, inv)), bias)),
            mask255,
        )
    };
    let b0 = ch(c[0], v128_and(orig, mask255));
    let b1 = ch(c[1], v128_and(u32x4_shr(orig, 8), mask255));
    let b2 = ch(c[2], v128_and(u32x4_shr(orig, 16), mask255));
    let b3 = ch(c[3], u32x4_shr(orig, 24));
    let out = v128_or(v128_or(b0, u32x4_shl(b1, 8)), v128_or(u32x4_shl(b2, 16), u32x4_shl(b3, 24)));
    unsafe { v128_store(dst, v128_bitselect(out, orig, draw)) };
}

/// Fast SrcOver blend for default grayscale hillshade where all three RGB source channels equal
/// `src_rgb255_bias = src_rgb * 255.0 + bias` and `inv_a = 1.0 - src_a` with `src_rgb + inv_a <= 1.0`.
/// When all four destination pixels are opaque (`alpha == 255`), skips alpha blending and upper clamp.
#[inline(always)]
pub(crate) fn blend_gray_unit4<const ALL_DRAW: bool>(
    t: &mut Target,
    i: usize,
    src_rgb255: v128,
    inv_a: v128,
    draw: v128,
    bias: v128,
    k: &K,
) {
    let dst = t.px[i..i + 4].as_mut_ptr() as *mut v128;
    let orig = unsafe { v128_load(dst as *const v128) };
    let b0 = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_add(src_rgb255, f32x4_mul(k.channel_raw(orig, 0), inv_a)), bias));
    let b1 = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_add(src_rgb255, f32x4_mul(k.channel_raw(orig, 1), inv_a)), bias));
    let b2 = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_add(src_rgb255, f32x4_mul(k.channel_raw(orig, 2), inv_a)), bias));
    let out_a = if u32x4_all_true(i32x4_eq(v128_and(orig, k.alpha_ff), k.alpha_ff)) {
        k.alpha_ff
    } else {
        let src_a255 = f32x4_mul(f32x4_sub(k.one, inv_a), k.f255);
        let dst_a = k.channel_raw(orig, 3);
        let b3 = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_add(src_a255, f32x4_mul(dst_a, inv_a)), bias));
        u32x4_shl(i32x4_min(b3, i32x4_splat(hoist(255))), 24)
    };
    let out = v128_or(v128_or(b0, u32x4_shl(b1, 8)), v128_or(u32x4_shl(b2, 16), out_a));
    unsafe { v128_store(dst, if ALL_DRAW { out } else { v128_bitselect(out, orig, draw) }) };
}

/// `f32::clamp(x, 0, 1)` per lane (NaN stays NaN, -0 stays -0).
#[inline]
pub fn clamp01(x: v128, k: &K) -> v128 {
    let x = v128_bitselect(k.zero, x, f32x4_lt(x, k.zero));
    v128_bitselect(k.one, x, f32x4_gt(x, k.one))
}

/// `raster::smoothstep(e0, e1, x)` per lane.
pub struct Smoothstep {
    e0: v128,
    d: v128,
    two: v128,
    three: v128,
}

impl Smoothstep {
    pub fn new(e0: f32, e1: f32) -> Smoothstep {
        let f = |x: f32| f32x4_splat(hoist(x));
        Smoothstep { e0: f(e0), d: f(e1 - e0), two: f(2.0), three: f(3.0) }
    }

    /// Perspective can give each pixel a different smoothing width. Compute
    /// both endpoints before subtracting to match scalar f32 rounding.
    #[inline]
    pub fn varying(center: v128, radius: v128) -> Smoothstep {
        let e0 = f32x4_sub(center, radius);
        let d = f32x4_sub(f32x4_add(center, radius), e0);
        Smoothstep { e0, d, two: f32x4_splat(2.0), three: f32x4_splat(3.0) }
    }

    #[inline]
    pub fn eval(&self, x: v128, k: &K) -> v128 {
        let t = clamp01(f32x4_div(f32x4_sub(x, self.e0), self.d), k);
        f32x4_mul(f32x4_mul(t, t), f32x4_sub(self.three, f32x4_mul(self.two, t)))
    }
}

/// `circle::draw`'s shader, per lane.
pub struct Circle {
    one: v128,
    aa_blur: v128,
    edge: v128,
    min: v128,
    fill: [v128; 4],
    diff: [v128; 4],
    opacity: Smoothstep,
    color: Option<Smoothstep>,
    /// `interior` where `opacity_t` is exactly 1 and `color_t` 0: (color, drawn, `opaque_pixel`).
    interior: Option<([v128; 4], v128, Option<[u8; 4]>)>,
}

impl Circle {
    pub fn new(fill: Rgba, stroke: Rgba, edge: Option<f32>, aa_blur: f32, interior: Option<Rgba>) -> Circle {
        let f = |x: f32| f32x4_splat(hoist(x));
        Circle {
            one: f(1.0),
            aa_blur: f(aa_blur),
            edge: f(edge.unwrap_or(0.)),
            min: f(0.5 / 255.0),
            fill: fill.map(f),
            diff: std::array::from_fn(|k| f(stroke[k] - fill[k])),
            opacity: Smoothstep::new(0.0, aa_blur),
            color: edge.map(|_| Smoothstep::new(aa_blur, 0.0)),
            interior: (edge.is_none() && aa_blur.is_finite()).then(|| match interior {
                Some(c) => (c.map(f), u32x4_splat(u32::MAX), raster::opaque_pixel(c)),
                None => ([f(0.0); 4], u32x4_splat(0), None),
            }),
        }
    }

    #[inline]
    pub fn shade(&self, e: &[v128; 2], k: &K) -> Shaded {
        let len2 = f32x4_add(f32x4_mul(e[0], e[0]), f32x4_mul(e[1], e[1]));
        let inside = v128_not(f32x4_ge(len2, self.one));
        let len = f32x4_sqrt(len2);
        let x = f32x4_sub(len, self.one);
        let lanes = match &self.interior {
            Some(_) => v128_and(inside, f32x4_le(x, self.aa_blur)),
            None => k.zero,
        };
        if let Some((c, draw, uniform)) = &self.interior
            && u32x4_all_true(lanes)
        {
            return Shaded { draw: *draw, c: *c, uniform: *uniform };
        }
        let opacity_t = self.opacity.eval(x, k);
        let color_t = match &self.color {
            Some(s) => s.eval(f32x4_sub(len, self.edge), k),
            None => k.zero,
        };
        let c: [v128; 4] =
            std::array::from_fn(|j| f32x4_mul(opacity_t, f32x4_add(self.fill[j], f32x4_mul(self.diff[j], color_t))));
        let visible = c.iter().fold(k.zero, |a, cj| v128_or(a, f32x4_ge(*cj, self.min)));
        let mut s = Shaded { draw: v128_and(inside, visible), c, uniform: None };
        if let Some((c, draw, _)) = &self.interior {
            s.draw = v128_bitselect(*draw, s.draw, lanes);
            s.c = std::array::from_fn(|j| v128_bitselect(c[j], s.c[j], lanes));
        }
        s
    }
}

/// `f32::min` per lane: a NaN argument yields the other.
#[inline]
pub fn min(a: v128, b: v128) -> v128 {
    let r = v128_bitselect(b, f32x4_min(a, b), f32x4_ne(a, a));
    v128_bitselect(a, r, f32x4_ne(b, b))
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
/// `line::draw`'s shader without dashes, pattern or gradient, per lane: `v` is (round, up).
pub struct Line {
    outset: v128,
    inset: v128,
    blur2: v128,
    one: v128,
    c: [v128; 4],
    uniform: Option<[u8; 4]>,
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
impl Line {
    pub fn new(c: Rgba, outset: f32, inset: f32, blur2: f32) -> Line {
        let f = |x: f32| f32x4_splat(hoist(x));
        Line {
            outset: f(outset),
            inset: f(inset - blur2),
            blur2: f(blur2),
            one: f(1.0),
            c: c.map(f),
            uniform: raster::opaque_pixel(c),
        }
    }

    /// The scalar shader `shade` stands for.
    #[inline]
    pub fn shade_scalar(c: Rgba, outset: f32, inset: f32, blur2: f32, v: &[f32; 2]) -> Option<Rgba> {
        let d = (v[0] * v[0] + v[1] * v[1]).sqrt() * outset;
        let alpha = ((d - (inset - blur2)).min(outset - d) / blur2).clamp(0.0, 1.0);
        Some(c.map(|k| k * alpha))
    }

    #[inline]
    pub fn shade(&self, v: &[v128; 2], k: &K) -> Shaded {
        use super::simd::line_alpha;
        use fearless_simd::{SimdInto, WasmSimd128};
        let simd = WasmSimd128::assume_supported();
        let alpha = clamp01(
            line_alpha(
                v.map(|v| v.simd_into(simd)),
                self.outset.simd_into(simd),
                self.inset.simd_into(simd),
                self.blur2.simd_into(simd),
            )
            .into(),
            k,
        );
        let uniform = self.uniform.filter(|_| u32x4_all_true(f32x4_eq(alpha, self.one)));
        Shaded { draw: u32x4_splat(u32::MAX), c: self.c.map(|c| f32x4_mul(c, alpha)), uniform }
    }
}

/// The four lanes of `v`.
#[inline]
pub fn lanes(v: v128) -> [f32; 4] {
    [f32x4_extract_lane::<0>(v), f32x4_extract_lane::<1>(v), f32x4_extract_lane::<2>(v), f32x4_extract_lane::<3>(v)]
}

/// `Texture::sample` at one level (texels, width, height, filter: `Texture::level`) of four points
/// (lanes), channels as vectors: per lane the operations of the scalar path in its order.
#[inline]
pub fn sample(level: (&crate::image::Level, crate::image::Filter), u: v128, v: v128, k: &K) -> [v128; 4] {
    let (l, filter) = level;
    sample_pixels((&l.px, l.w, l.h, filter), u, v, k)
}

/// Sample an RGBA buffer directly, returning normalized `[0, 1]` channels.
#[inline]
pub fn sample_pixels(src: (&[[u8; 4]], usize, usize, crate::image::Filter), u: v128, v: v128, k: &K) -> [v128; 4] {
    let raw = sample_pixels_raw::<4>(src, u, v, k);
    std::array::from_fn(|c| f32x4_mul(raw[c], k.inv255))
}

/// Sample an opaque raster level (RGB only, skipping alpha unpack & interpolation), normalized to `[0, 1]`.
#[inline]
pub fn sample_rgb((l, filter): (&crate::image::Level, crate::image::Filter), u: v128, v: v128, k: &K) -> [v128; 3] {
    let raw = sample_pixels_raw::<3>((&l.px, l.w, l.h, filter), u, v, k);
    std::array::from_fn(|c| f32x4_mul(raw[c], k.inv255))
}

/// Match `Texture::sample_level` by normalizing each icon texel before interpolation, skipping
/// all float work when every sampled texel across the 4-pixel footprint is transparent (`0`).
#[inline]
pub fn sample_icon(
    (l, filter): (&crate::image::Level, crate::image::Filter),
    u: v128,
    v: v128,
    k: &K,
) -> Option<[v128; 4]> {
    let tx = f32x4_mul(u, f32x4_splat(l.w as f32));
    let ty = f32x4_mul(v, f32x4_splat(l.h as f32));
    sample_texels_channels::<4, true, true>((&l.px, l.w, l.h, filter), tx, ty, k)
}

/// Normalize before filtering, in the same order as Texture::sample_level.
#[inline]
pub(crate) fn sample_slopes(
    l: &crate::image::Level,
    filter: crate::image::Filter,
    u: v128,
    v: v128,
    k: &K,
) -> [v128; 2] {
    let tx = f32x4_mul(u, f32x4_splat(l.w as f32));
    let ty = f32x4_mul(v, f32x4_splat(l.h as f32));
    sample_slopes_texels(l, filter, tx, ty, k)
}

/// Normalize before filtering from pre-scaled texel coordinates `(tx, ty)`.
#[inline]
pub(crate) fn sample_slopes_texels(
    l: &crate::image::Level,
    filter: crate::image::Filter,
    tx: v128,
    ty: v128,
    k: &K,
) -> [v128; 2] {
    sample_texels_channels::<2, true, false>((&l.px, l.w, l.h, filter), tx, ty, k).unwrap()
}

/// Sample the first `C` channels of an RGBA8 buffer in `0..=255.0` float scale.
#[inline]
pub fn sample_pixels_raw<const C: usize>(
    (px, w, h, filter): (&[[u8; 4]], usize, usize, crate::image::Filter),
    u: v128,
    v: v128,
    k: &K,
) -> [v128; C] {
    let tx = f32x4_mul(u, f32x4_splat(w as f32));
    let ty = f32x4_mul(v, f32x4_splat(h as f32));
    sample_texels_channels::<C, false, false>((px, w, h, filter), tx, ty, k).unwrap()
}

#[cold]
#[inline(never)]
fn gather_clamped_row(row0: &[[u8; 4]], row1: &[[u8; 4]], xi: v128, wmax: v128, k: &K) -> [v128; 4] {
    let cl = |i: v128| i32x4_max(i32x4_min(i, wmax), k.zero);
    let cxi = cl(xi);
    let cxj = cl(i32x4_add(i32x4_min(xi, wmax), k.one_i));
    let gather = |row: &[[u8; 4]], idx: v128| {
        let at = |i: u32| u32::from_ne_bytes(row[i as usize]);
        u32x4(
            at(u32x4_extract_lane::<0>(idx)),
            at(u32x4_extract_lane::<1>(idx)),
            at(u32x4_extract_lane::<2>(idx)),
            at(u32x4_extract_lane::<3>(idx)),
        )
    };
    [gather(row0, cxi), gather(row0, cxj), gather(row1, cxi), gather(row1, cxj)]
}

/// Bilinearly sample the first `C` channels (`0..=255.0` float scale) from two pre-resolved
/// scanline rows `row0` and `row1` (both of length `>= 2`) with constant vertical blend weights
/// `fy` and `gy = 1 - fy`.
#[inline(always)]
pub fn sample_const_row_raw<const C: usize>(
    row0: &[[u8; 4]],
    row1: &[[u8; 4]],
    wmax: v128,
    tx: v128,
    fy: v128,
    gy: v128,
    k: &K,
) -> [v128; C] {
    let x = f32x4_sub(tx, k.half);
    let x0 = f32x4_floor(x);
    let fx = f32x4_sub(x, x0);
    let xi = i32x4_trunc_sat_f32x4(x0);
    let [g00, g10, g01, g11] = if u32x4_all_true(u32x4_lt(xi, wmax)) {
        let ptr0 = row0.as_ptr() as *const u8;
        let ptr1 = row1.as_ptr() as *const u8;
        // SAFETY: Every lane has 0 <= xi < row0.len() - 1 and row1.len() == row0.len(),
        // so reading an unaligned 8-byte pair at `xi * 4` from either row is in bounds.
        let pair64 = |base: *const u8, idx: u32| unsafe { (base.add(idx as usize * 4) as *const u64).read_unaligned() };
        let (i0, i1, i2, i3) = (
            u32x4_extract_lane::<0>(xi),
            u32x4_extract_lane::<1>(xi),
            u32x4_extract_lane::<2>(xi),
            u32x4_extract_lane::<3>(xi),
        );
        let ab01 = u64x2(pair64(ptr0, i0), pair64(ptr0, i1));
        let ab23 = u64x2(pair64(ptr0, i2), pair64(ptr0, i3));
        let cd01 = u64x2(pair64(ptr1, i0), pair64(ptr1, i1));
        let cd23 = u64x2(pair64(ptr1, i2), pair64(ptr1, i3));
        [
            u32x4_shuffle::<0, 2, 4, 6>(ab01, ab23),
            u32x4_shuffle::<1, 3, 5, 7>(ab01, ab23),
            u32x4_shuffle::<0, 2, 4, 6>(cd01, cd23),
            u32x4_shuffle::<1, 3, 5, 7>(cd01, cd23),
        ]
    } else {
        gather_clamped_row(row0, row1, xi, wmax, k)
    };
    let (t00, t10, t01, t11) =
        (k.channels_raw::<C>(g00), k.channels_raw::<C>(g10), k.channels_raw::<C>(g01), k.channels_raw::<C>(g11));
    let gx = f32x4_sub(k.one, fx);
    std::array::from_fn(|c| {
        let top = f32x4_add(f32x4_mul(t00[c], gx), f32x4_mul(t10[c], fx));
        let bottom = f32x4_add(f32x4_mul(t01[c], gx), f32x4_mul(t11[c], fx));
        f32x4_add(f32x4_mul(top, gy), f32x4_mul(bottom, fy))
    })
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
    let mut b0 = (t_min.clamp(0.0, (4 * n_blocks) as f64).ceil() as usize).div_ceil(4);
    let mut b1 = (((t_max - 3.0).min((4 * n_blocks) as f64).floor() as usize) / 4 + 1).min(n_blocks);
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

/// Bilinearly sample the first `C` channels (`0..=255.0` float scale) from two pre-resolved
/// scanline rows `row0` and `row1` where every lane of `tx` is guaranteed strictly interior
/// (`0 <= floor(tx - 0.5) < row0.len() - 1`).
///
/// # Safety
/// Every lane of `floor(tx - 0.5)` must lie in `0..row0.len() - 1`, and `row1.len() == row0.len()`.
#[inline(always)]
pub(crate) unsafe fn sample_const_row_interior_raw<const C: usize>(
    row0: &[[u8; 4]],
    row1: &[[u8; 4]],
    tx: v128,
    fy: v128,
    gy: v128,
    k: &K,
) -> [v128; C] {
    let x = f32x4_sub(tx, k.half);
    let x0 = f32x4_floor(x);
    let fx = f32x4_sub(x, x0);
    let xi = i32x4_trunc_sat_f32x4(x0);
    debug_assert!(u32x4_all_true(u32x4_lt(xi, i32x4_splat(row0.len() as i32 - 1))));
    let ptr0 = row0.as_ptr() as *const u8;
    let ptr1 = row1.as_ptr() as *const u8;
    let pair64 = |base: *const u8, idx: u32| unsafe { (base.add(idx as usize * 4) as *const u64).read_unaligned() };
    let (i0, i1, i2, i3) = (
        u32x4_extract_lane::<0>(xi),
        u32x4_extract_lane::<1>(xi),
        u32x4_extract_lane::<2>(xi),
        u32x4_extract_lane::<3>(xi),
    );
    let ab01 = u64x2(pair64(ptr0, i0), pair64(ptr0, i1));
    let ab23 = u64x2(pair64(ptr0, i2), pair64(ptr0, i3));
    let cd01 = u64x2(pair64(ptr1, i0), pair64(ptr1, i1));
    let cd23 = u64x2(pair64(ptr1, i2), pair64(ptr1, i3));
    let [g00, g10, g01, g11] = [
        u32x4_shuffle::<0, 2, 4, 6>(ab01, ab23),
        u32x4_shuffle::<1, 3, 5, 7>(ab01, ab23),
        u32x4_shuffle::<0, 2, 4, 6>(cd01, cd23),
        u32x4_shuffle::<1, 3, 5, 7>(cd01, cd23),
    ];
    let (t00, t10, t01, t11) =
        (k.channels_raw::<C>(g00), k.channels_raw::<C>(g10), k.channels_raw::<C>(g01), k.channels_raw::<C>(g11));
    let gx = f32x4_sub(k.one, fx);
    std::array::from_fn(|c| {
        let top = f32x4_add(f32x4_mul(t00[c], gx), f32x4_mul(t10[c], fx));
        let bottom = f32x4_add(f32x4_mul(t01[c], gx), f32x4_mul(t11[c], fx));
        f32x4_add(f32x4_mul(top, gy), f32x4_mul(bottom, fy))
    })
}

/// Guard the actual indices too. Rounding while stepping a row may shift a lane.
#[inline(always)]
pub(crate) fn sample_const_row_f32_interior(
    row0: &[f32],
    row1: &[f32],
    tx: v128,
    fy: v128,
    gy: v128,
    k: &K,
) -> Option<v128> {
    let x = f32x4_sub(tx, k.half);
    let x0 = f32x4_floor(x);
    let fx = f32x4_sub(x, x0);
    let xi = i32x4_trunc_sat_f32x4(x0);
    let last = row0.len().min(row1.len()).saturating_sub(1);
    if !u32x4_all_true(u32x4_lt(xi, u32x4_splat(last as u32))) {
        return None;
    }
    // SAFETY: every index and its successor fit in both rows.
    let ptr0 = row0.as_ptr() as *const u8;
    let ptr1 = row1.as_ptr() as *const u8;
    let pair64 = |base: *const u8, idx: u32| unsafe { (base.add(idx as usize * 4) as *const u64).read_unaligned() };
    let (i0, i1, i2, i3) = (
        u32x4_extract_lane::<0>(xi),
        u32x4_extract_lane::<1>(xi),
        u32x4_extract_lane::<2>(xi),
        u32x4_extract_lane::<3>(xi),
    );
    let ab01 = u64x2(pair64(ptr0, i0), pair64(ptr0, i1));
    let ab23 = u64x2(pair64(ptr0, i2), pair64(ptr0, i3));
    let cd01 = u64x2(pair64(ptr1, i0), pair64(ptr1, i1));
    let cd23 = u64x2(pair64(ptr1, i2), pair64(ptr1, i3));
    let t00 = u32x4_shuffle::<0, 2, 4, 6>(ab01, ab23);
    let t10 = u32x4_shuffle::<1, 3, 5, 7>(ab01, ab23);
    let t01 = u32x4_shuffle::<0, 2, 4, 6>(cd01, cd23);
    let t11 = u32x4_shuffle::<1, 3, 5, 7>(cd01, cd23);
    let gx = f32x4_sub(k.one, fx);
    let top = f32x4_add(f32x4_mul(t00, gx), f32x4_mul(t10, fx));
    let bottom = f32x4_add(f32x4_mul(t01, gx), f32x4_mul(t11, fx));
    Some(f32x4_add(f32x4_mul(top, gy), f32x4_mul(bottom, fy)))
}

#[cold]
#[inline(never)]
fn gather_clamped_linear(px: &[[u8; 4]], w: usize, h: usize, xi: v128, yi: v128, k: &K) -> [v128; 4] {
    let (wmax, hmax) = (i32x4_splat(w as i32 - 1), i32x4_splat(h as i32 - 1));
    let (wi, hi) = (i32x4_splat(w as i32), i32x4_splat(h as i32));
    let cl = |i: v128, max: v128| i32x4_max(i32x4_min(i, max), k.zero);
    let gather_idx = |idx: v128| {
        let at = |i: u32| u32::from_ne_bytes(px[i as usize]);
        u32x4(
            at(u32x4_extract_lane::<0>(idx)),
            at(u32x4_extract_lane::<1>(idx)),
            at(u32x4_extract_lane::<2>(idx)),
            at(u32x4_extract_lane::<3>(idx)),
        )
    };
    let xi = i32x4_max(i32x4_min(xi, wi), k.neg_one_i);
    let yi = i32x4_max(i32x4_min(yi, hi), k.neg_one_i);
    let (cxi, cxj) = (cl(xi, wmax), cl(i32x4_add(xi, k.one_i), wmax));
    let (ryi, ryj) = (i32x4_mul(cl(yi, hmax), wi), i32x4_mul(cl(i32x4_add(yi, k.one_i), hmax), wi));
    [
        gather_idx(i32x4_add(ryi, cxi)),
        gather_idx(i32x4_add(ryi, cxj)),
        gather_idx(i32x4_add(ryj, cxi)),
        gather_idx(i32x4_add(ryj, cxj)),
    ]
}

/// Bilinearly sample the first `C` channels (`0..=255.0` float scale) of an RGBA8 buffer from
/// pre-scaled texel coordinates `(tx, ty)`.
#[inline(always)]
pub(crate) fn sample_linear_texels_raw<const C: usize>(
    px: &[[u8; 4]],
    w: usize,
    h: usize,
    tx: v128,
    ty: v128,
    k: &K,
) -> [v128; C] {
    sample_linear_texels::<C, false, false>(px, w, h, tx, ty, k).unwrap()
}

/// Sample the first `C` channels (`0..=255.0` float scale) from pre-scaled texel coordinates `(tx, ty)`.
#[inline(always)]
pub(crate) fn sample_texels_raw<const C: usize>(
    src: (&[[u8; 4]], usize, usize, crate::image::Filter),
    tx: v128,
    ty: v128,
    k: &K,
) -> [v128; C] {
    sample_texels_channels::<C, false, false>(src, tx, ty, k).unwrap()
}

/// Bilinearly sample 4 normalized RGBA channels (`0..=1.0`) from pre-scaled texel coordinates
/// `(tx, ty)`, returning `None` when all 16 source samples are transparent zero.
#[inline(always)]
pub(crate) fn sample_linear_texels_norm_skip(
    px: &[[u8; 4]],
    w: usize,
    h: usize,
    tx: v128,
    ty: v128,
    k: &K,
) -> Option<[v128; 4]> {
    sample_linear_texels::<4, true, true>(px, w, h, tx, ty, k)
}

/// Bilinearly sample the first `C` channels (`0..=255.0` float scale) of an RGBA8 buffer where
/// every lane of `(tx, ty)` is guaranteed strictly interior (`0 <= xi < w - 1`, `0 <= yi < h - 1`)
/// and `w` is a power of two (`w_shift = w.trailing_zeros()`).
///
/// # Safety
/// `px.len() >= w * h`, `w >= 2`, `h >= 2`, `w == (1usize << w_shift)`, and every lane of
/// `floor(tx - 0.5)` / `floor(ty - 0.5)` must lie in `0..w - 1` and `0..h - 1`.
#[inline(always)]
pub(crate) unsafe fn sample_linear_interior_pow2_raw<const C: usize>(
    px: &[[u8; 4]],
    w: usize,
    h: usize,
    w_shift: u32,
    tx: v128,
    ty: v128,
    k: &K,
) -> [v128; C] {
    let (x, y) = (f32x4_sub(tx, k.half), f32x4_sub(ty, k.half));
    let (x0, y0) = (f32x4_floor(x), f32x4_floor(y));
    let (fx, fy) = (f32x4_sub(x, x0), f32x4_sub(y, y0));
    let (xi, yi) = (i32x4_trunc_sat_f32x4(x0), i32x4_trunc_sat_f32x4(y0));
    debug_assert!(
        w >= 2
            && h >= 2
            && w == (1usize << w_shift)
            && px.len() >= w * h
            && u32x4_all_true(v128_and(
                u32x4_lt(xi, i32x4_splat(w as i32 - 1)),
                u32x4_lt(yi, i32x4_splat(h as i32 - 1))
            ))
    );
    let top = i32x4_add(u32x4_shl(yi, w_shift), xi);
    let ptr = px.as_ptr() as *const u8;
    let ptr_bot = unsafe { ptr.add(w * 4) };
    let pair64 = |base: *const u8, idx: u32| unsafe { (base.add(idx as usize * 4) as *const u64).read_unaligned() };
    let (i0, i1, i2, i3) = (
        u32x4_extract_lane::<0>(top),
        u32x4_extract_lane::<1>(top),
        u32x4_extract_lane::<2>(top),
        u32x4_extract_lane::<3>(top),
    );
    let ab01 = u64x2(pair64(ptr, i0), pair64(ptr, i1));
    let ab23 = u64x2(pair64(ptr, i2), pair64(ptr, i3));
    let cd01 = u64x2(pair64(ptr_bot, i0), pair64(ptr_bot, i1));
    let cd23 = u64x2(pair64(ptr_bot, i2), pair64(ptr_bot, i3));
    let [g00, g10, g01, g11] = [
        u32x4_shuffle::<0, 2, 4, 6>(ab01, ab23),
        u32x4_shuffle::<1, 3, 5, 7>(ab01, ab23),
        u32x4_shuffle::<0, 2, 4, 6>(cd01, cd23),
        u32x4_shuffle::<1, 3, 5, 7>(cd01, cd23),
    ];
    let (t00, t10, t01, t11) =
        (k.channels_raw::<C>(g00), k.channels_raw::<C>(g10), k.channels_raw::<C>(g01), k.channels_raw::<C>(g11));
    let (gx, gy) = (f32x4_sub(k.one, fx), f32x4_sub(k.one, fy));
    std::array::from_fn(|c| {
        let top = f32x4_add(f32x4_mul(t00[c], gx), f32x4_mul(t10[c], fx));
        let bottom = f32x4_add(f32x4_mul(t01[c], gx), f32x4_mul(t11[c], fx));
        f32x4_add(f32x4_mul(top, gy), f32x4_mul(bottom, fy))
    })
}

/// Bilinearly sample the first `C` channels (`0..=255.0` float scale) of an RGBA8 buffer.
#[inline(always)]
pub fn sample_linear_raw<const C: usize>(px: &[[u8; 4]], w: usize, h: usize, u: v128, v: v128, k: &K) -> [v128; C] {
    let tx = f32x4_mul(u, f32x4_splat(w as f32));
    let ty = f32x4_mul(v, f32x4_splat(h as f32));
    sample_linear_texels::<C, false, false>(px, w, h, tx, ty, k).unwrap()
}

#[inline(always)]
fn sample_linear_texels<const C: usize, const NORMALIZE: bool, const SKIP_ZERO: bool>(
    px: &[[u8; 4]],
    w: usize,
    h: usize,
    tx: v128,
    ty: v128,
    k: &K,
) -> Option<[v128; C]> {
    let (wmax, hmax) = (i32x4_splat(w as i32 - 1), i32x4_splat(h as i32 - 1));
    let wi = i32x4_splat(w as i32);
    let (x, y) = (f32x4_sub(tx, k.half), f32x4_sub(ty, k.half));
    let (x0, y0) = (f32x4_floor(x), f32x4_floor(y));
    let (fx, fy) = (f32x4_sub(x, x0), f32x4_sub(y, y0));
    let (xi, yi) = (i32x4_trunc_sat_f32x4(x0), i32x4_trunc_sat_f32x4(y0));
    let [g00, g10, g01, g11] =
        if w >= 2 && h >= 2 && px.len() >= w * h && u32x4_all_true(v128_and(u32x4_lt(xi, wmax), u32x4_lt(yi, hmax))) {
            let top = i32x4_add(i32x4_mul(yi, wi), xi);
            let ptr = px.as_ptr() as *const u8;
            // SAFETY: Every lane has 0 <= xi < w - 1 and 0 <= yi < h - 1, and px.len() >= w * h,
            // so both `(xi, yi)..=(xi+1, yi)` and `(xi, yi+1)..=(xi+1, yi+1)` are in-bounds 8-byte pairs.
            let ptr_bot = unsafe { ptr.add(w * 4) };
            let pair64 =
                |base: *const u8, idx: u32| unsafe { (base.add(idx as usize * 4) as *const u64).read_unaligned() };
            let (i0, i1, i2, i3) = (
                u32x4_extract_lane::<0>(top),
                u32x4_extract_lane::<1>(top),
                u32x4_extract_lane::<2>(top),
                u32x4_extract_lane::<3>(top),
            );
            let ab01 = u64x2(pair64(ptr, i0), pair64(ptr, i1));
            let ab23 = u64x2(pair64(ptr, i2), pair64(ptr, i3));
            let cd01 = u64x2(pair64(ptr_bot, i0), pair64(ptr_bot, i1));
            let cd23 = u64x2(pair64(ptr_bot, i2), pair64(ptr_bot, i3));
            [
                u32x4_shuffle::<0, 2, 4, 6>(ab01, ab23),
                u32x4_shuffle::<1, 3, 5, 7>(ab01, ab23),
                u32x4_shuffle::<0, 2, 4, 6>(cd01, cd23),
                u32x4_shuffle::<1, 3, 5, 7>(cd01, cd23),
            ]
        } else {
            gather_clamped_linear(px, w, h, xi, yi, k)
        };
    if SKIP_ZERO && !v128_any_true(v128_or(v128_or(g00, g10), v128_or(g01, g11))) {
        return None;
    }
    let (gx, gy) = (f32x4_sub(k.one, fx), f32x4_sub(k.one, fy));
    Some(std::array::from_fn(|c| {
        let ch = |g| {
            let v = k.channel_raw(g, c);
            if NORMALIZE { f32x4_div(v, k.f255) } else { v }
        };
        let top = f32x4_add(f32x4_mul(ch(g00), gx), f32x4_mul(ch(g10), fx));
        let bottom = f32x4_add(f32x4_mul(ch(g01), gx), f32x4_mul(ch(g11), fx));
        f32x4_add(f32x4_mul(top, gy), f32x4_mul(bottom, fy))
    }))
}

/// Nearest texels in their original packed RGBA8 format, with coordinates in texel units.
#[inline(always)]
pub(super) fn gather_nearest(px: &[[u8; 4]], w: usize, h: usize, tx: v128, ty: v128, k: &K) -> v128 {
    let (wmax, hmax) = (i32x4_splat(w as i32 - 1), i32x4_splat(h as i32 - 1));
    let wi = i32x4_splat(w as i32);
    let cl = |i: v128, max: v128| i32x4_max(i32x4_min(i, max), k.zero);
    let cxi = cl(i32x4_trunc_sat_f32x4(f32x4_floor(tx)), wmax);
    let ryi = i32x4_mul(cl(i32x4_trunc_sat_f32x4(f32x4_floor(ty)), hmax), wi);
    let idx = i32x4_add(ryi, cxi);
    let at = |i: u32| u32::from_ne_bytes(px[i as usize]);
    u32x4(
        at(u32x4_extract_lane::<0>(idx)),
        at(u32x4_extract_lane::<1>(idx)),
        at(u32x4_extract_lane::<2>(idx)),
        at(u32x4_extract_lane::<3>(idx)),
    )
}

#[inline]
fn sample_texels_channels<const C: usize, const NORMALIZE: bool, const SKIP_ZERO: bool>(
    (px, w, h, filter): (&[[u8; 4]], usize, usize, crate::image::Filter),
    tx: v128,
    ty: v128,
    k: &K,
) -> Option<[v128; C]> {
    match filter {
        crate::image::Filter::Nearest => {
            let unpack = |pixel| {
                let raw = k.channels_raw::<C>(pixel);
                if NORMALIZE { raw.map(|c| f32x4_div(c, k.f255)) } else { raw }
            };
            let g = gather_nearest(px, w, h, tx, ty, k);
            if SKIP_ZERO && !v128_any_true(g) {
                return None;
            }
            Some(unpack(g))
        }
        crate::image::Filter::Linear => sample_linear_texels::<C, NORMALIZE, SKIP_ZERO>(px, w, h, tx, ty, k),
    }
}

/// A constant color, drawn wherever the triangle covers.
pub struct Constant {
    c: [v128; 4],
    uniform: Option<[u8; 4]>,
}

impl Constant {
    pub fn new(c: Rgba) -> Constant {
        Constant { c: c.map(|x| f32x4_splat(hoist(x))), uniform: raster::opaque_pixel(c) }
    }

    #[inline]
    pub fn shade(&self) -> Shaded {
        Shaded { draw: u32x4_splat(u32::MAX), c: self.c, uniform: self.uniform }
    }
}
