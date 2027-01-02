//! `sin_cos` with one argument reduction for both results.
//!
//! On wasm32, `f64::sin_cos` is libm's `sin` and `cos` called one after the other, and each reduces
//! its argument by π/2 again (`rem_pio2`). Projections take both for nearly every point. Here one
//! Cody–Waite reduction serves both, followed by fdlibm's polynomial kernels on [−π/4, π/4]. The
//! results are within about 1 ulp of libm's but not always identical.

// fdlibm's literals, kept as written there.
#![expect(clippy::excessive_precision)]

// Adapted from fdlibm's k_sin.c, k_cos.c and e_rem_pio2.c (as in musl).
//
// Copyright (C) 1993 by Sun Microsystems, Inc. All rights reserved.
//
// Developed at SunPro, a Sun Microsystems, Inc. business.
// Permission to use, copy, modify, and distribute this
// software is freely granted, provided that this notice
// is preserved.

const S1: f64 = -1.66666666666666324348e-01;
const S2: f64 = 8.33333333332248946124e-03;
const S3: f64 = -1.98412698298579493134e-04;
const S4: f64 = 2.75573137070700676789e-06;
const S5: f64 = -2.50507602534068634195e-08;
const S6: f64 = 1.58969099521155010221e-10;

const C1: f64 = 4.16666666666666019037e-02;
const C2: f64 = -1.38888888888741095749e-03;
const C3: f64 = 2.48015872894767294178e-05;
const C4: f64 = -2.75573143513906633035e-07;
const C5: f64 = 2.08757232129817482790e-09;
const C6: f64 = -1.13596475577881948265e-11;

/// π/2 in three parts of 33 bits: `k * PIO2_1` and `k * PIO2_2` are exact for |k| < 2^20.
const PIO2_1: f64 = 1.57079632673412561417e+00;
const PIO2_2: f64 = 6.07710050630396597660e-11;
const PIO2_3: f64 = 2.02226624871116645580e-21;
/// Below this, `k` fits the exact products above (fdlibm's medium range, 2^20 · π/2).
const MEDIUM: f64 = 1647099.3291652855;

/// `sin` on [−π/4, π/4].
#[inline(always)]
fn k_sin(x: f64) -> f64 {
    let z = x * x;
    let w = z * z;
    let r = S2 + z * (S3 + z * S4) + z * w * (S5 + z * S6);
    let v = z * x;
    x + v * (S1 + z * r)
}

/// `cos` on [−π/4, π/4].
#[inline(always)]
fn k_cos(x: f64) -> f64 {
    let z = x * x;
    let w = z * z;
    let r = z * (C1 + z * (C2 + z * C3)) + w * w * (C4 + z * (C5 + z * C6));
    let hz = 0.5 * z;
    let one_minus = 1.0 - hz;
    one_minus + (((1.0 - one_minus) - hz) + z * r)
}

/// Paired sine and cosine for projection calculations.
pub trait FastSinCos {
    /// `sin_cos` with a single argument reduction (see the module documentation).
    fn fast_sin_cos(self) -> (f64, f64);
}

impl FastSinCos for f64 {
    #[inline]
    fn fast_sin_cos(self) -> (f64, f64) {
        let x = self;
        let ax = x.abs();
        if ax <= std::f64::consts::FRAC_PI_4 {
            return (k_sin(x), k_cos(x));
        }
        if !(ax < MEDIUM) {
            // Huge, infinite or NaN.
            return x.sin_cos();
        }
        let k = (x * std::f64::consts::FRAC_2_PI).round();
        let r = ((x - k * PIO2_1) - k * PIO2_2) - k * PIO2_3;
        let (s, c) = (k_sin(r), k_cos(r));
        match (k as i64) & 3 {
            0 => (s, c),
            1 => (c, -s),
            2 => (-s, -c),
            _ => (-c, s),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::FastSinCos;

    fn ulps(a: f64, b: f64) -> f64 {
        if a == b {
            return 0.0;
        }
        let scale = f64::EPSILON * a.abs().max(b.abs()).max(f64::MIN_POSITIVE);
        (a - b).abs() / scale
    }

    #[test]
    fn fast_sin_cos_matches_libm_closely() {
        // Angles projections take: longitudes and latitudes in radians, and much larger ones.
        let mut worst = (0.0f64, 0.0f64, 0.0f64);
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        for i in 0..400_000 {
            let span = [1.0, 4.0, 40.0, 4.0e3, 1.0e6][i % 5];
            let x = (next() * 2.0 - 1.0) * span;
            let (s, c) = x.fast_sin_cos();
            let (es, ec) = x.sin_cos();
            // Near zeros of sin or cos, compare to the magnitude of the other.
            let es_err = (s - es).abs() / (f64::EPSILON * es.abs().max(1e-3));
            let ec_err = (c - ec).abs() / (f64::EPSILON * ec.abs().max(1e-3));
            if es_err.max(ec_err) > worst.1.max(worst.2) {
                worst = (x, es_err, ec_err);
            }
            assert!((s * s + c * c - 1.0).abs() < 4.0 * f64::EPSILON, "{x}");
        }
        assert!(worst.1 <= 2.0 && worst.2 <= 2.0, "worst {worst:?}");
        for x in [0.0, -0.0, std::f64::consts::FRAC_PI_4, std::f64::consts::PI, 1e300, f64::INFINITY, f64::NAN] {
            let (s, c) = x.fast_sin_cos();
            let (es, ec) = x.sin_cos();
            let close =
                |a: f64, b: f64| (a.is_nan() && b.is_nan()) || ulps(a, b) <= 2.0 || (a - b).abs() <= f64::EPSILON;
            assert!(close(s, es) && close(c, ec), "{x}: {s} {c} vs {es} {ec}");
        }
    }
}

/// Two lanes of `fast_sin_cos` and of `exp` on wasm32 SIMD.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub mod x2 {
    use super::*;
    use core::arch::wasm32::*;

    // fdlibm's e_exp.c.
    const LN2_HI: f64 = 6.93147180369123816490e-01;
    const LN2_LO: f64 = 1.90821492927058770002e-10;
    const P1: f64 = 1.66666666666666019037e-01;
    const P2: f64 = -2.77777777770155933842e-03;
    const P3: f64 = 6.61375632143793436117e-05;
    const P4: f64 = -1.65339022054652515390e-06;
    const P5: f64 = 4.13813679705723846039e-08;

    #[inline(always)]
    fn sp(v: f64) -> v128 {
        f64x2_splat(v)
    }

    /// Match scalar argument reduction even at quadrant boundaries and for
    /// unfolded longitudes outside the Cody–Waite range.
    #[inline]
    pub(crate) fn pair(a: f64, b: f64) -> [(f64, f64); 2] {
        let x = f64x2(a, b);
        let ax = f64x2_abs(x);
        let (s, c) = if i64x2_all_true(f64x2_le(ax, sp(std::f64::consts::FRAC_PI_4))) {
            kernels(x)
        } else {
            let scaled = f64x2_mul(x, sp(std::f64::consts::FRAC_2_PI));
            // nearest rounds ties to even, while the scalar path uses round().
            let ties = f64x2_eq(f64x2_abs(f64x2_sub(scaled, f64x2_nearest(scaled))), sp(0.5));
            if !i64x2_all_true(f64x2_lt(ax, sp(MEDIUM))) || v128_any_true(ties) {
                return [a.fast_sin_cos(), b.fast_sin_cos()];
            }
            sin_cos(x)
        };
        [
            (f64x2_extract_lane::<0>(s), f64x2_extract_lane::<0>(c)),
            (f64x2_extract_lane::<1>(s), f64x2_extract_lane::<1>(c)),
        ]
    }

    #[inline(always)]
    fn kernels(r: v128) -> (v128, v128) {
        let z = f64x2_mul(r, r);
        let w = f64x2_mul(z, z);
        let rs = f64x2_add(
            f64x2_add(sp(S2), f64x2_mul(z, f64x2_add(sp(S3), f64x2_mul(z, sp(S4))))),
            f64x2_mul(f64x2_mul(z, w), f64x2_add(sp(S5), f64x2_mul(z, sp(S6)))),
        );
        let s = f64x2_add(r, f64x2_mul(f64x2_mul(z, r), f64x2_add(sp(S1), f64x2_mul(z, rs))));
        let rc = f64x2_add(
            f64x2_mul(z, f64x2_add(sp(C1), f64x2_mul(z, f64x2_add(sp(C2), f64x2_mul(z, sp(C3)))))),
            f64x2_mul(f64x2_mul(w, w), f64x2_add(sp(C4), f64x2_mul(z, f64x2_add(sp(C5), f64x2_mul(z, sp(C6)))))),
        );
        let hz = f64x2_mul(sp(0.5), z);
        let om = f64x2_sub(sp(1.0), hz);
        let c = f64x2_add(om, f64x2_add(f64x2_sub(f64x2_sub(sp(1.0), om), hz), f64x2_mul(z, rc)));
        (s, c)
    }

    /// `fast_sin_cos` of both lanes, for |x| < `MEDIUM` (callers check).
    #[inline(always)]
    pub fn sin_cos(x: v128) -> (v128, v128) {
        let k = f64x2_nearest(f64x2_mul(x, sp(std::f64::consts::FRAC_2_PI)));
        let r = f64x2_sub(
            f64x2_sub(f64x2_sub(x, f64x2_mul(k, sp(PIO2_1))), f64x2_mul(k, sp(PIO2_2))),
            f64x2_mul(k, sp(PIO2_3)),
        );
        let (s, c) = kernels(r);
        // Quadrant `k mod 4`: odd ones swap sin and cos; 2 and 3 negate sin, 1 and 2 negate cos.
        let q = f64x2_sub(k, f64x2_mul(sp(4.0), f64x2_floor(f64x2_mul(k, sp(0.25)))));
        let odd = f64x2_eq(f64x2_sub(q, f64x2_mul(sp(2.0), f64x2_floor(f64x2_mul(q, sp(0.5))))), sp(1.0));
        let (s, c) = (v128_bitselect(c, s, odd), v128_bitselect(s, c, odd));
        let neg_s = f64x2_ge(q, sp(2.0));
        let neg_c = v128_and(f64x2_ge(q, sp(1.0)), f64x2_le(q, sp(2.0)));
        let sign = sp(-0.0);
        (v128_xor(s, v128_and(neg_s, sign)), v128_xor(c, v128_and(neg_c, sign)))
    }

    /// `exp` of both lanes for x in [−700, 700] (callers check).
    #[inline(always)]
    pub fn exp(x: v128) -> v128 {
        let k = f64x2_nearest(f64x2_mul(x, sp(std::f64::consts::LOG2_E)));
        let hi = f64x2_sub(x, f64x2_mul(k, sp(LN2_HI)));
        let lo = f64x2_mul(k, sp(LN2_LO));
        let r = f64x2_sub(hi, lo);
        let t = f64x2_mul(r, r);
        let c = f64x2_sub(
            r,
            f64x2_mul(
                t,
                f64x2_add(
                    sp(P1),
                    f64x2_mul(
                        t,
                        f64x2_add(
                            sp(P2),
                            f64x2_mul(t, f64x2_add(sp(P3), f64x2_mul(t, f64x2_add(sp(P4), f64x2_mul(t, sp(P5)))))),
                        ),
                    ),
                ),
            ),
        );
        let y = f64x2_add(sp(1.0), f64x2_add(f64x2_sub(f64x2_div(f64x2_mul(r, c), f64x2_sub(sp(2.0), c)), lo), hi));
        // 2^k from its exponent bits.
        let ki = i64x2_extend_low_i32x4(i32x4_trunc_sat_f64x2_zero(k));
        let scale = i64x2_shl(i64x2_add(ki, i64x2_splat(1023)), 52);
        f64x2_mul(y, scale)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn lanes_match_scalar() {
            for i in 0..20_000 {
                let a = (i as f64 * 0.37).sin() * 40.0;
                let b = -(i as f64 * 0.011) % 700.0;
                let (s, c) = sin_cos(f64x2(a, -a));
                for (lane, x) in [(0, a), (1, -a)] {
                    let (es, ec) = x.fast_sin_cos();
                    let got = if lane == 0 {
                        (f64x2_extract_lane::<0>(s), f64x2_extract_lane::<0>(c))
                    } else {
                        (f64x2_extract_lane::<1>(s), f64x2_extract_lane::<1>(c))
                    };
                    assert_eq!(got, (es, ec), "{x}");
                }
                let e = exp(f64x2(b, b * 0.5));
                for (got, x) in [(f64x2_extract_lane::<0>(e), b), (f64x2_extract_lane::<1>(e), b * 0.5)] {
                    assert!((got - x.exp()).abs() <= 2.0 * f64::EPSILON * x.exp(), "{x}");
                }
            }
        }
    }
}
