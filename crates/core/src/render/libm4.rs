//! musl's `atanf`, `atan2f`, `sinf` and `cosf` (which wasm32's std compiles in from
//! compiler_builtins) for four lanes at once. Every branch is computed with the same
//! operations in the same order as the scalar function, and each lane picks its own branch, so
//! every lane is bit for bit what the scalar function returns. Lanes `sin_cos` does not reduce
//! itself (|x| > 9π/4, ±∞, NaN) call the scalar functions. WASM has no FMA, so neither side fuses.

// Adapted from musl's single-precision functions, originally FreeBSD msun
// (s_atanf, e_atan2f, s_sinf, s_cosf, k_sinf and k_cosf).
// Conversion to float by Ian Lance Taylor, Cygnus Support, ian@cygnus.com.
// Debugged and optimized by Bruce D. Evans.
//
// Copyright (C) 1993 by Sun Microsystems, Inc. All rights reserved.
//
// Developed at SunPro, a Sun Microsystems, Inc. business.
// Permission to use, copy, modify, and distribute this
// software is freely granted, provided that this notice
// is preserved.

// musl's literals, kept as written there.
#![allow(clippy::excessive_precision)]

use core::arch::wasm32::*;

const ATAN_HI: [f32; 4] = [4.6364760399e-01, 7.8539812565e-01, 9.8279368877e-01, 1.5707962513e+00];
const ATAN_LO: [f32; 4] = [5.0121582440e-09, 3.7748947079e-08, 3.4473217170e-08, 7.5497894159e-08];
const A_T: [f32; 5] = [3.3333328366e-01, -1.9999158382e-01, 1.4253635705e-01, -1.0648017377e-01, 6.1687607318e-02];
const PI: f32 = 3.1415927410e+00;
const PI_LO: f32 = -8.7422776573e-08;
// k_sinf / k_cosf.
const S: [f64; 4] =
    [-0.166666666416265235595, 0.0083333293858894631756, -0.000198393348360966317347, 0.0000027183114939898219064];
const C: [f64; 4] =
    [-0.499999997251031003120, 0.0416666233237390631894, -0.00138867637746099294692, 0.0000243904487962774090654];

/// The constants as vectors, built once (V8 rematerializes `v128.const` at every use in a loop;
/// `black_box` keeps LLVM from folding them back).
pub struct L4 {
    abs: v128,
    sign: v128,
    one: v128,
    two: v128,
    three_halves: v128,
    minus_one: v128,
    zero: v128,
    four: v128,
    far: v128,
    hi: [v128; 4],
    lo: [v128; 4],
    at: [v128; 5],
    atan_huge: v128,
    pi: v128,
    pi_lo: v128,
    half_pi: v128,
    quarter_pi: v128,
    three_quarter_pi: v128,
    u: [v128; 12],
    s: [v128; 4],
    c: [v128; 4],
    one64: v128,
    sign64: v128,
    half_pi64: v128,
}

impl Default for L4 {
    fn default() -> Self {
        Self::new()
    }
}

impl L4 {
    pub fn new() -> L4 {
        let f = |x: f32| f32x4_splat(core::hint::black_box(x));
        let d = |x: f64| f64x2_splat(core::hint::black_box(x));
        let u = |x: u32| u32x4_splat(core::hint::black_box(x));
        L4 {
            abs: u(0x7fff_ffff),
            sign: u(0x8000_0000),
            one: f(1.0),
            two: f(2.0),
            three_halves: f(1.5),
            minus_one: f(-1.0),
            zero: f(0.0),
            four: i32x4_splat(core::hint::black_box(4)),
            far: u(0x40e2_31d5),
            hi: ATAN_HI.map(f),
            lo: ATAN_LO.map(f),
            at: A_T.map(f),
            atan_huge: f(ATAN_HI[3] + f32::from_bits(0x0380_0000)),
            pi: f(PI),
            pi_lo: f(PI_LO),
            half_pi: f(PI / 2.),
            quarter_pi: f(PI / 4.),
            three_quarter_pi: f(3. * PI / 4.),
            u: [
                0x3980_0000, // 0: 2^-12
                0x3ee0_0000, // 1: 0.4375
                0x3f30_0000, // 2: 11/16
                0x3f98_0000, // 3: 19/16
                0x401c_0000, // 4: 2.4375
                0x4c80_0000, // 5: 2^26
                26 << 23,    // 6
                0x7f80_0000, // 7: ∞
                0x3f49_0fda, // 8: π/4
                0x4016_cbe3, // 9: 3π/4
                0x407b_53d1, // 10: 5π/4
                0x40af_eddf, // 11: 7π/4
            ]
            .map(u),
            s: S.map(d),
            c: C.map(d),
            one64: d(1.0),
            sign64: u64x2_splat(core::hint::black_box(0x8000_0000_0000_0000)),
            half_pi64: d(core::f64::consts::FRAC_PI_2),
        }
    }

    /// `atanf`.
    #[inline]
    pub fn atan(&self, x: v128) -> v128 {
        let ix = v128_and(x, self.abs);
        let sign = v128_and(x, self.sign);
        let xa = ix;
        // The argument reduction of each `id` (0..=3) on |x|, one division for all.
        let (lt0, lt1, lt2) = (u32x4_lt(ix, self.u[2]), u32x4_lt(ix, self.u[3]), u32x4_lt(ix, self.u[4]));
        let sel3 = |a: v128, b: v128, c: v128, d: v128| {
            v128_bitselect(a, v128_bitselect(b, v128_bitselect(c, d, lt2), lt1), lt0)
        };
        let num = sel3(
            f32x4_sub(f32x4_mul(self.two, xa), self.one),
            f32x4_sub(xa, self.one),
            f32x4_sub(xa, self.three_halves),
            self.minus_one,
        );
        let den = sel3(
            f32x4_add(self.two, xa),
            f32x4_add(xa, self.one),
            f32x4_add(self.one, f32x4_mul(self.three_halves, xa)),
            xa,
        );
        // id = -1 (|x| < 7/16) keeps the signed x.
        let small = u32x4_lt(ix, self.u[1]);
        let t = v128_bitselect(x, f32x4_div(num, den), small);
        let z = f32x4_mul(t, t);
        let w = f32x4_mul(z, z);
        let at = &self.at;
        let s1 = f32x4_mul(z, f32x4_add(at[0], f32x4_mul(w, f32x4_add(at[2], f32x4_mul(w, at[4])))));
        let s2 = f32x4_mul(w, f32x4_add(at[1], f32x4_mul(w, at[3])));
        let ts = f32x4_mul(t, f32x4_add(s1, s2));
        let r_small = f32x4_sub(t, ts);
        let hi = sel3(self.hi[0], self.hi[1], self.hi[2], self.hi[3]);
        let lo = sel3(self.lo[0], self.lo[1], self.lo[2], self.lo[3]);
        let r_big = v128_xor(f32x4_sub(hi, f32x4_sub(f32x4_sub(ts, lo), t)), sign);
        let r = v128_bitselect(r_small, r_big, small);
        // |x| < 2^-12: x.
        let r = v128_bitselect(x, r, u32x4_lt(ix, self.u[0]));
        // |x| >= 2^26: ±(atan(∞)hi + 2^-120), NaN stays.
        let huge = u32x4_ge(ix, self.u[5]);
        let nan = f32x4_ne(x, x);
        v128_bitselect(v128_bitselect(x, v128_xor(self.atan_huge, sign), nan), r, huge)
    }

    /// `atan2f(y, x)`.
    #[inline]
    pub fn atan2(&self, y: v128, x: v128) -> v128 {
        let (ix, iy) = (v128_and(x, self.abs), v128_and(y, self.abs));
        let (sx, sy) = (i32x4_shr(x, 31), i32x4_shr(y, 31));
        let ysign = v128_and(y, self.sign);
        let pm = |p: v128| v128_xor(p, ysign);
        // The general case: z = atan(|y/x|), or 0 if |y/x| < 2^-26 and x < 0.
        let q = self.atan(f32x4_abs(f32x4_div(y, x)));
        let z = v128_bitselect(self.zero, q, v128_and(sx, u32x4_lt(i32x4_add(iy, self.u[6]), ix)));
        let zl = f32x4_sub(z, self.pi_lo);
        let r = v128_bitselect(v128_bitselect(f32x4_sub(zl, self.pi), f32x4_sub(self.pi, zl), sy), pm(z), sx);
        // Earlier branches of the scalar function win: applied from the last to the first.
        let yinf = i32x4_eq(iy, self.u[7]);
        let r = v128_bitselect(pm(self.half_pi), r, v128_or(u32x4_lt(i32x4_add(ix, self.u[6]), iy), yinf));
        let both = v128_bitselect(pm(self.three_quarter_pi), pm(self.quarter_pi), sx);
        let xinf_only = v128_bitselect(pm(self.pi), pm(self.zero), sx);
        let r = v128_bitselect(v128_bitselect(both, xinf_only, yinf), r, i32x4_eq(ix, self.u[7]));
        let r = v128_bitselect(pm(self.half_pi), r, i32x4_eq(ix, self.zero));
        let r = v128_bitselect(v128_bitselect(pm(self.pi), y, sx), r, i32x4_eq(iy, self.zero));
        let x_one = i32x4_eq(x, self.one);
        let r = if v128_any_true(x_one) { v128_bitselect(self.atan(y), r, x_one) } else { r };
        v128_bitselect(f32x4_add(x, y), r, v128_or(f32x4_ne(x, x), f32x4_ne(y, y)))
    }

    /// `(sinf(x), cosf(x))`. Both share musl's reduction: for |x| <= 9π/4 the reduced argument is
    /// y = x - copysign(k π/2, x) with k = 0..=4 (`S{k}_PIO2` / `C{k}_PIO2`); where the scalar
    /// functions negate y the kernel's parity turns that into a sign of the result
    /// (`k_sinf(-y) = -k_sinf(y)`, `k_cosf(-y) = k_cosf(y)` bit for bit).
    #[inline]
    pub fn sin_cos(&self, x: v128) -> (v128, v128) {
        let ix = v128_and(x, self.abs);
        let neg = i32x4_shr(x, 31);
        // k = how many of π/4, 3π/4, 5π/4, 7π/4 |x| exceeds: 4 plus one -1 mask per bound not exceeded.
        let le = |b: usize| u32x4_le(ix, self.u[b]);
        let k = i32x4_add(i32x4_add(i32x4_add(i32x4_add(self.four, le(8)), le(9)), le(10)), le(11));
        let half = |lo: bool| {
            let x64 = if lo {
                f64x2_promote_low_f32x4(x)
            } else {
                f64x2_promote_low_f32x4(i32x4_shuffle::<2, 3, 2, 3>(x, x))
            };
            let k64 = if lo {
                f64x2_convert_low_i32x4(k)
            } else {
                f64x2_convert_low_i32x4(i32x4_shuffle::<2, 3, 2, 3>(k, k))
            };
            let c = f64x2_mul(k64, self.half_pi64);
            let y = f64x2_sub(x64, v128_or(c, v128_and(x64, self.sign64)));
            let z = f64x2_mul(y, y);
            let w = f64x2_mul(z, z);
            let (s, cc) = (&self.s, &self.c);
            let sz = f64x2_mul(z, y);
            let ks = f64x2_add(
                f64x2_add(y, f64x2_mul(sz, f64x2_add(s[0], f64x2_mul(z, s[1])))),
                f64x2_mul(f64x2_mul(sz, w), f64x2_add(s[2], f64x2_mul(z, s[3]))),
            );
            let kc = f64x2_add(
                f64x2_add(f64x2_add(self.one64, f64x2_mul(z, cc[0])), f64x2_mul(w, cc[1])),
                f64x2_mul(f64x2_mul(w, z), f64x2_add(cc[2], f64x2_mul(z, cc[3]))),
            );
            (f32x4_demote_f64x2_zero(ks), f32x4_demote_f64x2_zero(kc))
        };
        let ((ks_lo, kc_lo), (ks_hi, kc_hi)) = (half(true), half(false));
        let ks = i32x4_shuffle::<0, 1, 4, 5>(ks_lo, ks_hi);
        let kc = i32x4_shuffle::<0, 1, 4, 5>(kc_lo, kc_hi);
        let is = |n: i32| i32x4_eq(k, i32x4_splat(n));
        let odd = v128_or(is(1), is(3));
        // sin: k 0 ks, 1 ∓kc (negated for x < 0), 2 -ks, 3 ±kc (negated for x > 0), 4 ks.
        let sin_neg = v128_or(v128_or(v128_and(is(1), neg), is(2)), v128_andnot(is(3), neg));
        let sin = v128_xor(v128_bitselect(kc, ks, odd), v128_and(sin_neg, self.sign));
        // cos: k 0 kc, 1 ks (negated for x > 0), 2 -kc, 3 ks (negated for x < 0), 4 kc.
        let cos_neg = v128_or(v128_or(v128_andnot(is(1), neg), is(2)), v128_and(is(3), neg));
        let cos = v128_xor(v128_bitselect(ks, kc, odd), v128_and(cos_neg, self.sign));
        // |x| < 2^-12: sin x = x, cos x = 1.
        let tiny = u32x4_lt(ix, self.u[0]);
        let (mut sin, mut cos) = (v128_bitselect(x, sin, tiny), v128_bitselect(self.one, cos, tiny));
        // |x| > 9π/4, ±∞, NaN: the scalar functions.
        let far = u32x4_gt(ix, self.far);
        if v128_any_true(far) {
            let xs = lanes(x);
            let far = [
                u32x4_extract_lane::<0>(far),
                u32x4_extract_lane::<1>(far),
                u32x4_extract_lane::<2>(far),
                u32x4_extract_lane::<3>(far),
            ];
            let (mut s, mut c) = (lanes(sin), lanes(cos));
            for j in 0..4 {
                if far[j] != 0 {
                    s[j] = xs[j].sin();
                    c[j] = xs[j].cos();
                }
            }
            sin = f32x4(s[0], s[1], s[2], s[3]);
            cos = f32x4(c[0], c[1], c[2], c[3]);
        }
        (sin, cos)
    }
}

#[inline]
fn lanes(v: v128) -> [f32; 4] {
    [f32x4_extract_lane::<0>(v), f32x4_extract_lane::<1>(v), f32x4_extract_lane::<2>(v), f32x4_extract_lane::<3>(v)]
}
