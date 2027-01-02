//! The standard hillshade for four pixels of a row at once (WASM SIMD): the slope sampling,
//! `scale_factor` and `HillshadeParams::shade` with the same operations in the same order per
//! lane, and musl's trigonometry lane by lane (`libm4`), so the image is bit for bit the scalar one.
use super::*;
use crate::render::libm4::L4;
use crate::render::v128::*;
use crate::render::x4;

fn f(x: f32) -> v128 {
    f32x4_splat(hoist(x))
}

struct PowParams {
    l: L4,
    base: f32,
    ln_base: Option<v128>,
    base_max: v128,
    max: v128,
}

impl PowParams {
    #[cold]
    #[inline(never)]
    fn sin_cos(&self, len2: v128, q: v128, one: v128) -> (v128, v128) {
        let slope = self.l.atan(f32x4_mul(q, f32x4_sqrt(len2)));
        let p = if let Some(ln_base) = self.ln_base {
            // `slope` is in `[0, pi/2]` and `base > 0`, so `x = slope * ln(base)` is bounded
            // well inside the f32 normal range. Cody-Waite reduction + degree-6 polynomial
            // gives < 0.5 ULP error without dropping to scalar `powf`.
            let x = f32x4_mul(slope, ln_base);
            let kf = f32x4_floor(f32x4_add(f32x4_mul(x, f32x4_splat(std::f32::consts::LOG2_E)), f32x4_splat(0.5)));
            let r = f32x4_sub(
                f32x4_sub(x, f32x4_mul(kf, f32x4_splat(0.693_145_75))),
                f32x4_mul(kf, f32x4_splat(1.428_606_8e-6)),
            );
            let poly = f32x4_add(f32x4_mul(f32x4_splat(1. / 720.), r), f32x4_splat(1. / 120.));
            let poly = f32x4_add(f32x4_mul(poly, r), f32x4_splat(1. / 24.));
            let poly = f32x4_add(f32x4_mul(poly, r), f32x4_splat(1. / 6.));
            let poly = f32x4_add(f32x4_mul(poly, r), f32x4_splat(0.5));
            let poly = f32x4_add(f32x4_mul(poly, r), one);
            let poly = f32x4_add(f32x4_mul(poly, r), one);
            let ki = i32x4_trunc_sat_f32x4(kf);
            let pow2k = u32x4_shl(i32x4_add(ki, i32x4_splat(127)), 23);
            f32x4_mul(poly, pow2k)
        } else {
            let s = [
                f32x4_extract_lane::<0>(slope),
                f32x4_extract_lane::<1>(slope),
                f32x4_extract_lane::<2>(slope),
                f32x4_extract_lane::<3>(slope),
            ]
            .map(|s| self.base.powf(s));
            f32x4(s[0], s[1], s[2], s[3])
        };
        let scaled = f32x4_mul(f32x4_div(f32x4_sub(p, one), self.base_max), self.max);
        self.l.sin_cos(scaled)
    }
}

/// Pre-splatted directional light for `basic`, `multidirectional`, and `combined` hillshade.
struct LightSimd {
    sin_alt: v128,
    cos_alt: v128,
    cos_az: v128,
    sin_az: v128,
    highlight: [v128; 4],
    shadow: [v128; 4],
}

/// `HillshadeParams` and the tile's row scale and slope texture size, as vectors.
pub struct Standard {
    method: u8,
    skip_flat: bool,
    sw: v128,
    sw2: v128,
    inv_sw: v128,
    sh2: v128,
    inv_sh: v128,
    sw_f: f32,
    sh_f: f32,
    one: v128,
    half: v128,
    quarter: v128,
    two: v128,
    zero: v128,
    sign: v128,
    row_scale: Option<RowScale>,
    mid255: v128,
    eight_over_255: v128,
    inv255: v128,
    q: v128,
    q2: v128,
    exag2: v128,
    pi: v128,
    two_over_pi: v128,
    four_over_pi2: v128,
    half_pi: v128,
    /// Degree-15 Estrin minimax odd polynomial for `atan(t)` on `[0, 1]` (max error < 2e-7 rad).
    atan_c: [v128; 8],
    /// `azimuth / (2π) + 0.25`, pre-scaled for `fast_atan2_over_2pi`.
    az_2pi_q: v128,
    /// Degree-11 odd minimax polynomial for `atan(t) / (2π)` on `[0, 1]` (max error < 3.1e-7).
    atan_2pi_c: [v128; 6],
    k: v128,
    /// `((base^slope - 1) / base_max) * max` unless the exaggeration is 0.5.
    pow: Option<Box<PowParams>>,
    grayscale: bool,
    /// True when `method == 0`, `pow.is_none()`, and default black shadow / white highlight / black accent.
    default_gray: bool,
    accent: [v128; 4],
    shadow: [v128; 4],
    highlight: [v128; 4],
    diff: [v128; 4],
    lights: Vec<LightSimd>,
    /// The last group's v[1] and scale factor.
    cache: core::cell::Cell<Option<(v128, v128)>>,
}

impl Standard {
    pub fn new(p: &HillshadeParams, row_scale: Option<RowScale>, sw: f32, sh: f32) -> Standard {
        let intensity = p.exaggeration;
        let max = 0.5 * PI;
        let (sh0, hi0) = (p.shadows[0], p.highlights[0]);
        let grayscale = sh0[0] == sh0[1]
            && sh0[0] == sh0[2]
            && hi0[0] == hi0[1]
            && hi0[0] == hi0[2]
            && p.accent[0] == p.accent[1]
            && p.accent[0] == p.accent[2];
        let weight = if p.method == 3 { 1.0 / p.sources as f32 } else { 1.0 };
        let lights = if matches!(p.method, 1 | 3 | 4) {
            p.lights
                .iter()
                .enumerate()
                .map(|(i, &[sin_alt, cos_alt, cos_az, sin_az])| LightSimd {
                    sin_alt: f(sin_alt),
                    cos_alt: f(cos_alt),
                    cos_az: f(cos_az),
                    sin_az: f(sin_az),
                    highlight: p.highlights[i].map(|c| f(c * weight)),
                    shadow: p.shadows[i].map(|c| f(c * weight)),
                })
                .collect()
        } else {
            Vec::new()
        };
        let default_gray = p.method == 0
            && intensity == 0.5
            && sh0 == [0.0, 0.0, 0.0, 1.0]
            && hi0 == [1.0, 1.0, 1.0, 1.0]
            && p.accent == [0.0, 0.0, 0.0, 1.0];
        Standard {
            method: p.method,
            skip_flat: matches!(p.method, 0..=2),
            sw: f(sw),
            sw2: f(sw - 2.0),
            inv_sw: f(1.0 / sw),
            sh2: f(sh - 2.0),
            inv_sh: f(1.0 / sh),
            sw_f: sw,
            sh_f: sh,
            one: f(1.0),
            half: f(0.5),
            quarter: f(0.25),
            two: f(2.0),
            zero: f(0.0),
            sign: u32x4_splat(hoist(0x8000_0000)),
            row_scale,
            mid255: f(128.0),
            eight_over_255: f(8.0 / 255.0),
            inv255: f(1.0 / 255.0),
            q: f(0.625),
            q2: f(0.625 * 0.625),
            exag2: f(intensity * 2.0),
            pi: f(PI),
            two_over_pi: f(2.0 / PI),
            four_over_pi2: f(4.0 / (PI * PI)),
            half_pi: f(PI / 2.0),
            atan_c: [
                9.999_999e-1,
                -3.333_181e-1,
                1.996_696_1e-1,
                -1.400_329e-1,
                9.868_865_5e-2,
                -5.882_975_5e-2,
                2.378_052e-2,
                -4.559_792e-3,
            ]
            .map(f),
            az_2pi_q: f(p.azimuth / (2.0 * PI) + 0.25),
            atan_2pi_c: [
                1.591_508_8e-1,
                -5.292_989_2e-2,
                3.075_435_2e-2,
                -1.841_891_3e-2,
                8.268_184e-3,
                -1.824_840_3e-3,
            ]
            .map(f),
            k: f((intensity * 2.0).clamp(0.0, 1.0)),
            pow: (p.method == 0 && intensity != 0.5).then(|| {
                Box::new(PowParams {
                    l: L4::new(),
                    base: p.base,
                    ln_base: (p.base > 0.0 && p.base.is_finite()).then(|| f(p.base.ln())),
                    base_max: f(p.base_max),
                    max: f(max),
                })
            }),
            grayscale,
            default_gray,
            accent: p.accent.map(f),
            shadow: sh0.map(f),
            highlight: hi0.map(f),
            diff: std::array::from_fn(|k| f(hi0[k] - sh0[k])),
            lights,
            cache: core::cell::Cell::new(None),
        }
    }

    /// Fast `atan(t)` for non-negative `t >= 0` (max error < 2e-7 rad).
    #[inline]
    fn fast_atan_pos(&self, t: v128) -> v128 {
        let swap = f32x4_gt(t, self.one);
        let z = v128_bitselect(f32x4_div(self.one, t), t, swap);
        let z2 = f32x4_mul(z, z);
        let z4 = f32x4_mul(z2, z2);
        let z8 = f32x4_mul(z4, z4);
        let c = &self.atan_c;
        let p01 = f32x4_add(c[0], f32x4_mul(z2, c[1]));
        let p23 = f32x4_add(c[2], f32x4_mul(z2, c[3]));
        let p45 = f32x4_add(c[4], f32x4_mul(z2, c[5]));
        let p67 = f32x4_add(c[6], f32x4_mul(z2, c[7]));
        let p03 = f32x4_add(p01, f32x4_mul(z4, p23));
        let p47 = f32x4_add(p45, f32x4_mul(z4, p67));
        let a = f32x4_mul(z, f32x4_add(p03, f32x4_mul(z8, p47)));
        v128_bitselect(f32x4_sub(self.half_pi, a), a, swap)
    }

    /// Fast octant-reduced `atan2(y, x)` for finite `x != 0` (max error < 2e-7 rad).
    #[inline]
    fn fast_atan2(&self, y: v128, x: v128) -> v128 {
        let ax = f32x4_abs(x);
        let ay = f32x4_abs(y);
        let swap = f32x4_gt(ay, ax);
        let mn = v128_bitselect(ax, ay, swap);
        let mx = v128_bitselect(ay, ax, swap);
        let t = f32x4_div(mn, mx);
        let t2 = f32x4_mul(t, t);
        let t4 = f32x4_mul(t2, t2);
        let t8 = f32x4_mul(t4, t4);
        let c = &self.atan_c;
        let p01 = f32x4_add(c[0], f32x4_mul(t2, c[1]));
        let p23 = f32x4_add(c[2], f32x4_mul(t2, c[3]));
        let p45 = f32x4_add(c[4], f32x4_mul(t2, c[5]));
        let p67 = f32x4_add(c[6], f32x4_mul(t2, c[7]));
        let p03 = f32x4_add(p01, f32x4_mul(t4, p23));
        let p47 = f32x4_add(p45, f32x4_mul(t4, p67));
        let mut a = f32x4_mul(t, f32x4_add(p03, f32x4_mul(t8, p47)));
        a = v128_bitselect(f32x4_sub(self.half_pi, a), a, swap);
        a = v128_bitselect(f32x4_sub(self.pi, a), a, f32x4_lt(x, self.zero));
        v128_xor(a, v128_and(y, self.sign))
    }

    /// Fast octant-reduced `atan2(y, x) / (2π)` for finite `x != 0` (max error < 3.1e-7).
    #[inline(always)]
    fn fast_atan2_over_2pi(&self, y: v128, x: v128) -> v128 {
        let ax = f32x4_abs(x);
        let ay = f32x4_abs(y);
        let swap = f32x4_gt(ay, ax);
        let mn = v128_bitselect(ax, ay, swap);
        let mx = v128_bitselect(ay, ax, swap);
        let t = f32x4_div(mn, mx);
        let t2 = f32x4_mul(t, t);
        let t4 = f32x4_mul(t2, t2);
        let c = &self.atan_2pi_c;
        let p01 = f32x4_add(c[0], f32x4_mul(t2, c[1]));
        let p23 = f32x4_add(c[2], f32x4_mul(t2, c[3]));
        let p45 = f32x4_add(c[4], f32x4_mul(t2, c[5]));
        let p = f32x4_add(p01, f32x4_mul(t4, f32x4_add(p23, f32x4_mul(t4, p45))));
        let mut a = f32x4_mul(t, p);
        a = v128_bitselect(f32x4_sub(self.quarter, a), a, swap);
        a = v128_bitselect(f32x4_sub(self.half, a), a, f32x4_lt(x, self.zero));
        v128_xor(a, v128_and(y, self.sign))
    }

    /// Compute `shade_half = |frac(aspect / (2π) + az / (2π) + 0.25) - 0.5|` (`= 0.5 * shade`).
    #[inline(always)]
    fn shade_half(&self, dx: v128, dy: v128) -> v128 {
        let aspect_2pi = v128_bitselect(
            self.fast_atan2_over_2pi(dy, f32x4_neg(dx)),
            v128_bitselect(self.quarter, f32x4_neg(self.quarter), f32x4_gt(dy, self.zero)),
            f32x4_ne(dx, self.zero),
        );
        let u = f32x4_add(aspect_2pi, self.az_2pi_q);
        let frac = f32x4_sub(u, f32x4_floor(u));
        f32x4_abs(f32x4_sub(frac, self.half))
    }

    #[cold]
    #[inline(never)]
    fn eval_inv_scale(&self, y: v128) -> v128 {
        let scale = self.row_scale.as_ref().map_or(self.one, |s| {
            f32x4(
                s.at(f32x4_extract_lane::<0>(y)),
                s.at(f32x4_extract_lane::<1>(y)),
                s.at(f32x4_extract_lane::<2>(y)),
                s.at(f32x4_extract_lane::<3>(y)),
            )
        });
        let s = if self.method == 4 { scale } else { f32x4_div(self.eight_over_255, scale) };
        self.cache.set(Some((y, s)));
        s
    }

    /// The pre-resolved slopes `level` at tile fractions `v`, shaded.
    #[inline]
    pub fn shade_level(&self, (lvl, filter): (&crate::image::Level, Filter), v: &[v128; 2], k: &x4::K) -> x4::Shaded {
        // The scale factor depends on v[1] only (constant along rows of an unrotated tile).
        let scale = if let Some((cv, cs)) = self.cache.get()
            && u32x4_all_true(i32x4_eq(cv, v[1]))
        {
            cs
        } else {
            self.eval_inv_scale(v[1])
        };
        // Basic lighting is sensitive to byte rounding even on shallow slopes.
        // Match the scalar sampler, including normalization before interpolation.
        if self.method == 4 {
            let tp0 = f32x4_div(f32x4_add(f32x4_mul(v[0], self.sw2), self.one), self.sw);
            let tp1 = f32x4_div(f32x4_add(f32x4_mul(v[1], self.sh2), self.one), f32x4_splat(lvl.h as f32));
            let px = x4::sample_slopes(lvl, filter, tp0, tp1, k);
            let d = px.map(|p| f32x4_div(f32x4_mul(f32x4_sub(p, f32x4_splat(128.0 / 255.0)), f32x4_splat(8.0)), scale));
            return x4::Shaded { draw: k.all_ones, c: self.shade_deriv(d), uniform: None };
        }
        let tp0 = f32x4_mul(f32x4_add(f32x4_mul(v[0], self.sw2), self.one), self.inv_sw);
        let tp1 = f32x4_mul(f32x4_add(f32x4_mul(v[1], self.sh2), self.one), self.inv_sh);
        let px = x4::sample_pixels_raw::<2>((&lvl.px, lvl.w, lvl.h, filter), tp0, tp1, k);
        // Flat pixels (`px == 128`) have zero slope and shade to transparent `[0; 4]`
        // for `standard`, `combined`, and `igor`.
        if self.skip_flat && u32x4_all_true(v128_and(f32x4_eq(px[0], self.mid255), f32x4_eq(px[1], self.mid255))) {
            return x4::Shaded { draw: k.zero, c: [self.zero; 4], uniform: None };
        }
        let d = [px[0], px[1]].map(|p| f32x4_mul(f32x4_sub(p, self.mid255), scale));
        x4::Shaded { draw: k.all_ones, c: self.shade_deriv(d), uniform: None }
    }

    /// Fast path for a north-up unmasked scanline (`gx[1] == 0`, `Filter::Linear`): hoists
    /// vertical texel lookup, row slices, and `inv_scale` once per row and blends inline.
    #[expect(clippy::too_many_arguments)]
    #[inline(never)]
    pub fn draw_const_row(
        &self,
        t: &mut Target,
        lvl: &crate::image::Level,
        y: usize,
        x0: usize,
        x1: usize,
        plane: raster::RowPlane<2>,
        k: &x4::K,
        shade: &mut impl FnMut(&[f32; 2]) -> Option<Rgba>,
    ) {
        let v1 = plane.row[1] as f32;
        let ty = ((v1 * (self.sh_f - 2.0) + 1.0) * (1.0 / self.sh_f)) * (lvl.h as f32);
        let yf = ty - 0.5;
        let y0 = yf.floor();
        let fy_s = yf - y0;
        let yi = (y0 as i32).clamp(-1, lvl.h as i32);
        let r0_idx = yi.clamp(0, lvl.h as i32 - 1) as usize;
        let r1_idx = (yi + 1).clamp(0, lvl.h as i32 - 1) as usize;
        let row0 = &lvl.px[r0_idx * lvl.w..(r0_idx + 1) * lvl.w];
        let row1 = &lvl.px[r1_idx * lvl.w..(r1_idx + 1) * lvl.w];
        let fy = f32x4_splat(fy_s);
        let gy = f32x4_sub(self.one, fy);
        let wmax = i32x4_splat(lvl.w as i32 - 1);
        let scale_s = self.row_scale.as_ref().map_or(1.0, |s| s.at(v1));
        let inv_scale_s = (8.0 / 255.0) / scale_s;
        let inv_scale = f32x4_splat(inv_scale_s);

        // Step texel x directly: `tx = u * (sw - 2) + 1` (exact ratio `(lvl.w / sw)` is 1.0).
        let sw2 = (self.sw_f - 2.0) as f64 * (lvl.w as f64 / self.sw_f as f64);
        let tx_bias = lvl.w as f64 / self.sw_f as f64;
        let row_tx_s = plane.row[0] * sw2 + tx_bias;
        let gx_tx_s = plane.gx[0] * sw2;
        let row_tx = f64x2_splat(row_tx_s);
        let gx_tx = f64x2_splat(gx_tx_s);
        let p0x = f64x2_splat(plane.p0x);
        let left = f64x2_splat(x0 as f64);
        let dx_lo = f64x2_sub(f64x2_add(left, f64x2(0.5, hoist(1.5))), p0x);
        let dx_hi = f64x2_sub(f64x2_add(left, f64x2(2.5, hoist(3.5))), p0x);
        let mut tx_lo = f64x2_add(row_tx, f64x2_mul(gx_tx, dx_lo));
        let mut tx_hi = f64x2_add(row_tx, f64x2_mul(gx_tx, dx_hi));
        let tx_step4 = f64x2_splat(gx_tx_s * 4.0);

        let layer_v = u32x4_splat(t.layer as u32);
        let bias = f32x4_splat(hoist(0.5_f32.next_down()));
        let mask255 = u32x4_splat(hoist(255));
        let row_base = y * t.w;
        let q_inv = 0.625 * inv_scale_s;
        let q_inv2 = f32x4_splat(q_inv * q_inv);

        // Find the largest 4-pixel-aligned strictly interior sub-range `[int_lo, int_hi)`
        // where every lane satisfies `0 <= floor(tx - 0.5) < lvl.w - 1`.
        let vec_end = x1.min(t.px.len().saturating_sub(row_base));
        let (first, end) =
            x4::interior_block_range(row_tx_s, gx_tx_s, plane.p0x, x0, vec_end.saturating_sub(x0) / 4, 1.0, lvl.w);
        let (int_lo, int_hi) = (x0 + first * 4, x0 + end * 4);
        let mut x = x0;
        let step_general = |t: &mut Target, x: &mut usize, tx_lo: &mut v128, tx_hi: &mut v128, limit: usize| {
            while *x < limit && row_base + *x + 4 <= t.px.len() {
                let i = row_base + *x;
                let n = (x1 - *x).min(4) as u32;
                let mut keep = if n == 4 { k.all_ones } else { u32x4_lt(k.lanes, u32x4_splat(n)) };
                if t.cull {
                    keep = v128_and(keep, u32x4_le(x4::occlusion4(t, i), layer_v));
                }
                if v128_any_true(keep) {
                    let tx =
                        u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(*tx_lo), f32x4_demote_f64x2_zero(*tx_hi));
                    let px = x4::sample_const_row_raw::<2>(row0, row1, wmax, tx, fy, gy, k);
                    if !self.skip_flat
                        || !u32x4_all_true(v128_and(f32x4_eq(px[0], self.mid255), f32x4_eq(px[1], self.mid255)))
                    {
                        let d = [
                            f32x4_mul(f32x4_sub(px[0], self.mid255), inv_scale),
                            f32x4_mul(f32x4_sub(px[1], self.mid255), inv_scale),
                        ];
                        let c = self.shade_deriv(d);
                        x4::blend_unit4(t, i, c, keep, self.one, k.f255, bias, mask255);
                    }
                }
                *tx_lo = f64x2_add(*tx_lo, tx_step4);
                *tx_hi = f64x2_add(*tx_hi, tx_step4);
                *x += 4;
            }
        };

        step_general(t, &mut x, &mut tx_lo, &mut tx_hi, int_lo);

        if x < int_hi {
            if !t.cull && self.default_gray {
                while x < int_hi {
                    let tx =
                        u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(tx_lo), f32x4_demote_f64x2_zero(tx_hi));
                    let px = x4::sample_const_row_raw::<2>(row0, row1, wmax, tx, fy, gy, k);
                    let r0 = f32x4_sub(px[0], self.mid255);
                    let r1 = f32x4_sub(px[1], self.mid255);
                    let r2 = f32x4_add(f32x4_mul(r0, r0), f32x4_mul(r1, r1));
                    if !u32x4_all_true(f32x4_eq(r2, self.zero)) {
                        let t2 = f32x4_mul(r2, q_inv2);
                        let inv = f32x4_div(self.one, f32x4_sqrt(f32x4_add(self.one, t2)));
                        let ks = f32x4_mul(f32x4_sqrt(t2), inv);
                        let sh_half = self.shade_half(r0, r1);
                        let src_rgb255 = f32x4_mul(f32x4_mul(f32x4_mul(sh_half, self.two), ks), k.f255);
                        let a = f32x4_add(f32x4_mul(f32x4_sub(self.one, inv), f32x4_sub(self.one, ks)), ks);
                        let inv_a = f32x4_sub(self.one, a);
                        x4::blend_gray_unit4::<true>(t, row_base + x, src_rgb255, inv_a, k.all_ones, bias, k);
                    }
                    tx_lo = f64x2_add(tx_lo, tx_step4);
                    tx_hi = f64x2_add(tx_hi, tx_step4);
                    x += 4;
                }
            } else if self.default_gray {
                while x < int_hi {
                    let i = row_base + x;
                    let keep = u32x4_le(x4::occlusion4(t, i), layer_v);
                    if v128_any_true(keep) {
                        let tx =
                            u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(tx_lo), f32x4_demote_f64x2_zero(tx_hi));
                        let px = x4::sample_const_row_raw::<2>(row0, row1, wmax, tx, fy, gy, k);
                        let r0 = f32x4_sub(px[0], self.mid255);
                        let r1 = f32x4_sub(px[1], self.mid255);
                        let r2 = f32x4_add(f32x4_mul(r0, r0), f32x4_mul(r1, r1));
                        if !u32x4_all_true(f32x4_eq(r2, self.zero)) {
                            let t2 = f32x4_mul(r2, q_inv2);
                            let inv = f32x4_div(self.one, f32x4_sqrt(f32x4_add(self.one, t2)));
                            let ks = f32x4_mul(f32x4_sqrt(t2), inv);
                            let sh_half = self.shade_half(r0, r1);
                            let src_rgb255 = f32x4_mul(f32x4_mul(f32x4_mul(sh_half, self.two), ks), k.f255);
                            let a = f32x4_add(f32x4_mul(f32x4_sub(self.one, inv), f32x4_sub(self.one, ks)), ks);
                            let inv_a = f32x4_sub(self.one, a);
                            x4::blend_gray_unit4::<false>(t, i, src_rgb255, inv_a, keep, bias, k);
                        }
                    }
                    tx_lo = f64x2_add(tx_lo, tx_step4);
                    tx_hi = f64x2_add(tx_hi, tx_step4);
                    x += 4;
                }
            } else {
                while x < int_hi {
                    let i = row_base + x;
                    let keep = if t.cull { u32x4_le(x4::occlusion4(t, i), layer_v) } else { k.all_ones };
                    if v128_any_true(keep) {
                        let tx =
                            u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(tx_lo), f32x4_demote_f64x2_zero(tx_hi));
                        let px = x4::sample_const_row_raw::<2>(row0, row1, wmax, tx, fy, gy, k);
                        if !self.skip_flat
                            || !u32x4_all_true(v128_and(f32x4_eq(px[0], self.mid255), f32x4_eq(px[1], self.mid255)))
                        {
                            let d = [
                                f32x4_mul(f32x4_sub(px[0], self.mid255), inv_scale),
                                f32x4_mul(f32x4_sub(px[1], self.mid255), inv_scale),
                            ];
                            let c = self.shade_deriv(d);
                            x4::blend_unit4(t, i, c, keep, self.one, k.f255, bias, mask255);
                        }
                    }
                    tx_lo = f64x2_add(tx_lo, tx_step4);
                    tx_hi = f64x2_add(tx_hi, tx_step4);
                    x += 4;
                }
            }
        }

        step_general(t, &mut x, &mut tx_lo, &mut tx_hi, x1);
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

    /// Direct projected sampling and blending for four pixels in one tile: pre-scaled texel
    /// coordinates `(tx, ty)`, `inv_scale = 8.0 / cos(lat)`, and optional local-viewport
    /// rotation `(cos, sin)`.
    #[expect(clippy::too_many_arguments)]
    #[inline]
    pub fn blend_direct(
        &self,
        lvl: &crate::image::Level,
        filter: crate::image::Filter,
        tx: v128,
        ty: v128,
        inv_scale: v128,
        rot: Option<(v128, v128)>,
        dst: &mut Target,
        i: usize,
        keep: v128,
        bias: v128,
        mask255: v128,
        k: &x4::K,
    ) {
        let mut d = if self.method == 4 {
            x4::sample_slopes_texels(lvl, filter, tx, ty, k)
                .map(|p| f32x4_mul(f32x4_sub(p, f32x4_splat(128.0 / 255.0)), inv_scale))
        } else {
            let px = x4::sample_texels_raw::<2>((&lvl.px, lvl.w, lvl.h, filter), tx, ty, k);
            let r0 = f32x4_sub(px[0], self.mid255);
            let r1 = f32x4_sub(px[1], self.mid255);
            if self.skip_flat && u32x4_all_true(v128_and(f32x4_eq(r0, self.zero), f32x4_eq(r1, self.zero))) {
                return;
            }
            let scale = f32x4_mul(inv_scale, self.inv255);
            let d = [f32x4_mul(r0, scale), f32x4_mul(r1, scale)];
            if self.default_gray && rot.is_none() {
                // Keep the standard method's 0.625 slope factor and rounding order.
                let len2 = f32x4_add(f32x4_mul(d[0], d[0]), f32x4_mul(d[1], d[1]));
                let t2 = f32x4_mul(self.q2, len2);
                let inv = f32x4_div(self.one, f32x4_sqrt(f32x4_add(self.one, t2)));
                let ks = f32x4_mul(f32x4_sqrt(t2), inv);
                let sh_half = self.shade_half(d[0], d[1]);
                let src_rgb255 = f32x4_mul(f32x4_mul(f32x4_mul(sh_half, self.two), ks), k.f255);
                let a = f32x4_add(f32x4_mul(f32x4_sub(self.one, inv), f32x4_sub(self.one, ks)), ks);
                let inv_a = f32x4_sub(self.one, a);
                if !dst.cull {
                    x4::blend_gray_unit4::<true>(dst, i, src_rgb255, inv_a, k.all_ones, bias, k);
                } else {
                    x4::blend_gray_unit4::<false>(dst, i, src_rgb255, inv_a, keep, bias, k);
                }
                return;
            }
            d
        };
        if let Some((cos_t, sin_t)) = rot {
            let (gx, gy) = (d[0], d[1]);
            d = [
                f32x4_add(f32x4_mul(gx, cos_t), f32x4_mul(gy, sin_t)),
                f32x4_sub(f32x4_mul(gy, cos_t), f32x4_mul(gx, sin_t)),
            ];
        }
        let c = self.shade_deriv(d);
        x4::blend_unit4(dst, i, c, keep, self.one, k.f255, bias, mask255);
    }

    #[inline]
    fn normal_length(&self, b0: v128, b1: v128) -> v128 {
        f32x4_sqrt(f32x4_add(f32x4_add(self.one, f32x4_mul(b0, b0)), f32x4_mul(b1, b1)))
    }

    // Keep the scalar order through the division. Reassociating the products or
    // multiplying by a reciprocal can move a translucent channel across a byte boundary.
    #[inline]
    fn cang(&self, b0: v128, b1: v128, norm: v128, light: &LightSimd) -> v128 {
        let y = f32x4_mul(f32x4_mul(b1, light.cos_az), light.cos_alt);
        let x = f32x4_mul(f32x4_mul(b0, light.sin_az), light.cos_alt);
        let num = f32x4_sub(light.sin_alt, f32x4_sub(y, x));
        f32x4_min(f32x4_pmax(f32x4_div(num, norm), self.zero), self.one)
    }

    #[inline]
    fn lit(&self, shade: v128, light: &LightSimd) -> [v128; 4] {
        let hi = f32x4_gt(shade, self.half);
        let two_s = f32x4_mul(self.two, shade);
        let w = v128_bitselect(f32x4_sub(two_s, self.one), f32x4_sub(self.one, two_s), hi);
        std::array::from_fn(|c| f32x4_mul(v128_bitselect(light.highlight[c], light.shadow[c], hi), w))
    }

    #[inline]
    pub(super) fn shade_deriv(&self, d: [v128; 2]) -> [v128; 4] {
        match self.method {
            // basic
            4 => {
                let b0 = f32x4_mul(d[0], self.exag2);
                let b1 = f32x4_mul(d[1], self.exag2);
                let norm = self.normal_length(b0, b1);
                let shade = self.cang(b0, b1, norm, &self.lights[0]);
                self.lit(shade, &self.lights[0])
            }
            // multidirectional
            3 => {
                let b0 = f32x4_mul(d[0], self.exag2);
                let b1 = f32x4_mul(d[1], self.exag2);
                let norm = self.normal_length(b0, b1);
                let mut out = [self.zero; 4];
                for light in &self.lights {
                    let shade = self.cang(b0, b1, norm, light);
                    let contrib = self.lit(shade, light);
                    for c in 0..4 {
                        out[c] = f32x4_add(out[c], contrib[c]);
                    }
                }
                out
            }
            // igor
            2 => {
                let b0 = f32x4_mul(d[0], self.exag2);
                let b1 = f32x4_mul(d[1], self.exag2);
                let len = f32x4_sqrt(f32x4_add(f32x4_mul(b0, b0), f32x4_mul(b1, b1)));
                let slope = f32x4_mul(self.fast_atan_pos(len), self.two_over_pi);
                let aspect_strength = f32x4_sub(self.one, f32x4_mul(self.shade_half(b0, b1), self.two));
                let ws = f32x4_mul(slope, aspect_strength);
                let wh = f32x4_mul(slope, f32x4_sub(self.one, aspect_strength));
                std::array::from_fn(|c| f32x4_add(f32x4_mul(self.shadow[c], ws), f32x4_mul(self.highlight[c], wh)))
            }
            // combined
            1 => {
                let b0 = f32x4_mul(d[0], self.exag2);
                let b1 = f32x4_mul(d[1], self.exag2);
                let len2 = f32x4_add(f32x4_mul(b0, b0), f32x4_mul(b1, b1));
                let norm = self.normal_length(b0, b1);
                let cang = self.cang(b0, b1, norm, &self.lights[0]);
                // For `cang in [0, 1]`, `acos(cang) == atan2(sqrt(1 - cang^2), cang)`.
                let sin_c = f32x4_sqrt(f32x4_pmax(f32x4_sub(self.one, f32x4_mul(cang, cang)), self.zero));
                let c = v128_bitselect(self.fast_atan2(sin_c, cang), self.half_pi, f32x4_ne(cang, self.zero));
                let s = f32x4_mul(self.fast_atan_pos(f32x4_sqrt(len2)), self.four_over_pi2);
                let ws = f32x4_mul(c, s);
                let wh = f32x4_mul(f32x4_sub(self.half_pi, c), s);
                std::array::from_fn(|i| f32x4_add(f32x4_mul(self.shadow[i], ws), f32x4_mul(self.highlight[i], wh)))
            }
            // standard
            _ => {
                let len2 = f32x4_add(f32x4_mul(d[0], d[0]), f32x4_mul(d[1], d[1]));
                let (ka, ks) = match &self.pow {
                    None => {
                        // For exaggeration == 0.5, k == 1.0 and scaled == atan(q * len), so
                        // cos(atan(t)) = 1 / sqrt(1 + t^2), sin(atan(t)) = t / sqrt(1 + t^2).
                        let t2 = f32x4_mul(self.q2, len2);
                        let inv = f32x4_div(self.one, f32x4_sqrt(f32x4_add(self.one, t2)));
                        (f32x4_sub(self.one, inv), f32x4_mul(f32x4_sqrt(t2), inv))
                    }
                    Some(pow) => {
                        let (sin, cos) = pow.sin_cos(len2, self.q, self.one);
                        (f32x4_mul(f32x4_sub(self.one, cos), self.k), f32x4_mul(sin, self.k))
                    }
                };
                let shade = f32x4_mul(self.shade_half(d[0], d[1]), self.two);
                if self.grayscale {
                    let sc0 = f32x4_mul(f32x4_add(self.shadow[0], f32x4_mul(self.diff[0], shade)), ks);
                    let sc3 = f32x4_mul(f32x4_add(self.shadow[3], f32x4_mul(self.diff[3], shade)), ks);
                    let kai = f32x4_mul(ka, f32x4_sub(self.one, sc3));
                    let rgb = f32x4_add(f32x4_mul(self.accent[0], kai), sc0);
                    let a = f32x4_add(f32x4_mul(self.accent[3], kai), sc3);
                    return [rgb, rgb, rgb, a];
                }
                let sc: [v128; 4] =
                    std::array::from_fn(|c| f32x4_mul(f32x4_add(self.shadow[c], f32x4_mul(self.diff[c], shade)), ks));
                let kai = f32x4_mul(ka, f32x4_sub(self.one, sc[3]));
                std::array::from_fn(|c| f32x4_add(f32x4_mul(self.accent[c], kai), sc[c]))
            }
        }
    }
}
