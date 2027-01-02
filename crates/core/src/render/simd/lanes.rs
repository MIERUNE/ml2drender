//! Bit-compatible helpers for the kernels that mix lane types in one register.
//! Preserve Wasm registers across calls. Wrapping them in lane arrays makes the
//! tilted Berlin view about 20% slower in V8. Native targets share one implementation.
#[cfg(target_arch = "wasm32")]
pub(crate) use core::arch::wasm32::*;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::*;

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use fearless_simd::{self as fs, prelude::*};

    #[allow(non_camel_case_types)]
    #[derive(Clone, Copy)]
    #[repr(C, align(16))]
    pub(crate) struct v128(pub(crate) [u32; 4]);

    #[inline(always)]
    pub(crate) unsafe fn v128_load(p: *const v128) -> v128 {
        // SAFETY: the caller guarantees 16 readable bytes. Every bit pattern is valid.
        unsafe { p.read_unaligned() }
    }
    #[inline(always)]
    pub(crate) unsafe fn v128_store(p: *mut v128, a: v128) {
        // SAFETY: the caller guarantees 16 writable bytes.
        unsafe { p.write_unaligned(a) }
    }

    // The baseline is constant for each compilation target. Bitcasts between register
    // types leave all bits intact, including NaN payloads and comparison masks.
    macro_rules! lanes {
    ($name:ident($($arg:ident : $ty:ident),+) => $expr:expr) => {
        #[inline(always)]
        pub(crate) fn $name($($arg: v128),+) -> v128 {
            fs::dispatch!(fs::Level::baseline(), simd => {
                $(let $arg = fs::u32x4::from_slice(simd, &$arg.0).bitcast::<fs::$ty<_>>();)+
                v128(($expr).bitcast::<fs::u32x4<_>>().to_array())
            })
        }
    };
}

    lanes!(v128_and(a: u32x4, b: u32x4) => a & b);
    lanes!(v128_andnot(a: u32x4, b: u32x4) => a & !b);
    lanes!(v128_or(a: u32x4, b: u32x4) => a | b);
    lanes!(v128_xor(a: u32x4, b: u32x4) => a ^ b);
    lanes!(v128_not(a: u32x4) => !a);
    lanes!(v128_bitselect(a: u32x4, b: u32x4, m: u32x4) => (a & m) | (b & !m));
    lanes!(f32x4_add(a: f32x4, b: f32x4) => a + b);
    lanes!(f32x4_sub(a: f32x4, b: f32x4) => a - b);
    lanes!(f32x4_mul(a: f32x4, b: f32x4) => a * b);
    lanes!(f32x4_div(a: f32x4, b: f32x4) => a / b);
    lanes!(f64x2_add(a: f64x2, b: f64x2) => a + b);
    lanes!(f64x2_sub(a: f64x2, b: f64x2) => a - b);
    lanes!(f64x2_mul(a: f64x2, b: f64x2) => a * b);
    lanes!(f32x4_abs(a: f32x4) => a.abs());
    lanes!(f32x4_neg(a: f32x4) => -a);
    lanes!(f32x4_sqrt(a: f32x4) => a.sqrt());
    lanes!(f32x4_floor(a: f32x4) => a.floor());
    lanes!(f32x4_min(a: f32x4, b: f32x4) => a.min_precise(b));
    // Wasm pseudo-min/max keep the first argument when unordered or equal.
    lanes!(f32x4_pmin(a: f32x4, b: f32x4) => b.simd_lt(a).select(b, a));
    lanes!(f32x4_pmax(a: f32x4, b: f32x4) => a.simd_lt(b).select(b, a));
    lanes!(f32x4_eq(a: f32x4, b: f32x4) => a.simd_eq(b).to_vector());
    lanes!(f32x4_ne(a: f32x4, b: f32x4) => a.simd_ne(b).to_vector());
    lanes!(f32x4_lt(a: f32x4, b: f32x4) => a.simd_lt(b).to_vector());
    lanes!(f32x4_le(a: f32x4, b: f32x4) => a.simd_le(b).to_vector());
    lanes!(f32x4_gt(a: f32x4, b: f32x4) => a.simd_gt(b).to_vector());
    lanes!(f32x4_ge(a: f32x4, b: f32x4) => a.simd_ge(b).to_vector());
    lanes!(f32x4_convert_i32x4(a: i32x4) => a.to_float::<fs::f32x4<_>>());
    lanes!(f32x4_convert_u32x4(a: u32x4) => a.to_float::<fs::f32x4<_>>());
    lanes!(i32x4_trunc_sat_f32x4(a: f32x4) => a.to_int_precise::<fs::i32x4<_>>());
    lanes!(u32x4_trunc_sat_f32x4(a: f32x4) => a.to_int_precise::<fs::u32x4<_>>());
    lanes!(i32x4_add(a: i32x4, b: i32x4) => a + b);
    lanes!(i32x4_mul(a: i32x4, b: i32x4) => a * b);
    lanes!(i32x4_min(a: i32x4, b: i32x4) => a.min(b));
    lanes!(i32x4_max(a: i32x4, b: i32x4) => a.max(b));
    lanes!(u32x4_min(a: u32x4, b: u32x4) => a.min(b));
    lanes!(i32x4_eq(a: i32x4, b: i32x4) => a.simd_eq(b).to_vector());
    lanes!(u32x4_lt(a: u32x4, b: u32x4) => a.simd_lt(b).to_vector());
    lanes!(u32x4_le(a: u32x4, b: u32x4) => a.simd_le(b).to_vector());
    lanes!(u32x4_gt(a: u32x4, b: u32x4) => a.simd_gt(b).to_vector());
    lanes!(u32x4_ge(a: u32x4, b: u32x4) => a.simd_ge(b).to_vector());
    #[cfg(any(test, feature = "cpu-extrusion", not(target_arch = "x86_64")))]
    lanes!(u8x16_swizzle(a: u8x16, b: u8x16) => a.swizzle_dyn_precise(b));
    lanes!(u8x16_sub_sat(a: u8x16, b: u8x16) => a.saturating_sub(b));
    lanes!(u16x8_extend_low_u8x16(a: u8x16) => a.widen().0);
    lanes!(u32x4_extend_low_u16x8(a: u16x8) => a.widen().0);
    // Narrowing in Wasm clamps signed inputs to the unsigned output range.
    lanes!(u16x8_narrow_i32x4(a: i32x4, b: i32x4) => a.max(0).min(65535).narrow(b.max(0).min(65535)));
    lanes!(u8x16_narrow_i16x8(a: i16x8, b: i16x8) => a.max(0).min(255).narrow(b.max(0).min(255)));

    #[inline(always)]
    pub(crate) fn v128_any_true(a: v128) -> bool {
        a.0 != [0; 4]
    }
    #[inline(always)]
    pub(crate) fn u32x4_all_true(a: v128) -> bool {
        !a.0.contains(&0)
    }
    pub(crate) use u32x4_all_true as i32x4_all_true;
    #[inline(always)]
    pub(crate) fn u32x4(a: u32, b: u32, c: u32, d: u32) -> v128 {
        v128([a, b, c, d])
    }
    #[inline(always)]
    pub(crate) fn f32x4(a: f32, b: f32, c: f32, d: f32) -> v128 {
        v128([a, b, c, d].map(f32::to_bits))
    }
    #[inline(always)]
    pub(crate) fn u64x2(a: u64, b: u64) -> v128 {
        v128([a as u32, (a >> 32) as u32, b as u32, (b >> 32) as u32])
    }
    #[inline(always)]
    pub(crate) fn f64x2(a: f64, b: f64) -> v128 {
        u64x2(a.to_bits(), b.to_bits())
    }
    #[cfg(any(test, feature = "cpu-extrusion", not(target_arch = "x86_64")))]
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn u8x16(
        a: u8,
        b: u8,
        c: u8,
        d: u8,
        e: u8,
        f: u8,
        g: u8,
        h: u8,
        i: u8,
        j: u8,
        k: u8,
        l: u8,
        m: u8,
        n: u8,
        o: u8,
        p: u8,
    ) -> v128 {
        v128([[a, b, c, d], [e, f, g, h], [i, j, k, l], [m, n, o, p]].map(u32::from_le_bytes))
    }
    #[inline(always)]
    pub(crate) fn u32x4_splat(a: u32) -> v128 {
        v128([a; 4])
    }
    #[inline(always)]
    pub(crate) fn i32x4_splat(a: i32) -> v128 {
        u32x4_splat(a as u32)
    }
    #[inline(always)]
    pub(crate) fn f32x4_splat(a: f32) -> v128 {
        u32x4_splat(a.to_bits())
    }
    #[inline(always)]
    pub(crate) fn f64x2_splat(a: f64) -> v128 {
        f64x2(a, a)
    }
    #[inline(always)]
    pub(crate) fn u64x2_splat(a: u64) -> v128 {
        u64x2(a, a)
    }
    #[inline(always)]
    pub(crate) fn u8x16_splat(a: u8) -> v128 {
        u32x4_splat(u32::from_le_bytes([a; 4]))
    }
    #[inline(always)]
    pub(crate) fn f32x4_extract_lane<const I: usize>(a: v128) -> f32 {
        f32::from_bits(a.0[I])
    }
    #[inline(always)]
    pub(crate) fn u32x4_extract_lane<const I: usize>(a: v128) -> u32 {
        a.0[I]
    }
    #[inline(always)]
    pub(crate) fn u32x4_shuffle<const I: usize, const J: usize, const K: usize, const L: usize>(
        a: v128,
        b: v128,
    ) -> v128 {
        v128([I, J, K, L].map(|i| if i < 4 { a.0[i] } else { b.0[i - 4] }))
    }
    pub(crate) use u32x4_shuffle as i32x4_shuffle;
    #[inline(always)]
    pub(crate) fn f32x4_demote_f64x2_zero(a: v128) -> v128 {
        let [a, b, c, d] = a.0.map(u64::from);
        f32x4(f64::from_bits(a | b << 32) as f32, f64::from_bits(c | d << 32) as f32, 0., 0.)
    }
    #[inline(always)]
    pub(crate) fn f64x2_promote_low_f32x4(a: v128) -> v128 {
        f64x2(f32x4_extract_lane::<0>(a) as f64, f32x4_extract_lane::<1>(a) as f64)
    }
    #[inline(always)]
    pub(crate) fn f64x2_convert_low_i32x4(a: v128) -> v128 {
        f64x2(a.0[0] as i32 as f64, a.0[1] as i32 as f64)
    }
    #[inline(always)]
    pub(crate) fn i32x4_shr(a: v128, s: u32) -> v128 {
        v128(a.0.map(|x| (x as i32).wrapping_shr(s) as u32))
    }
    #[inline(always)]
    pub(crate) fn u32x4_shr(a: v128, s: u32) -> v128 {
        v128(a.0.map(|x| x.wrapping_shr(s)))
    }
    #[inline(always)]
    pub(crate) fn u32x4_shl(a: v128, s: u32) -> v128 {
        v128(a.0.map(|x| x.wrapping_shl(s)))
    }
}

#[inline(always)]
pub(crate) fn f32x4_clamp01(a: v128, zero: v128, one: v128) -> v128 {
    f32x4_pmin(f32x4_pmax(a, zero), one)
}
/// Prevent V8 from rematerializing `v128.const` inside inner loops on wasm32; no-op on native.
#[inline(always)]
pub(crate) fn hoist<T>(x: T) -> T {
    #[cfg(target_arch = "wasm32")]
    {
        core::hint::black_box(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        x
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_f32(v: v128) -> [f32; 4] {
        [f32x4_extract_lane::<0>(v), f32x4_extract_lane::<1>(v), f32x4_extract_lane::<2>(v), f32x4_extract_lane::<3>(v)]
    }
    fn to_u32(v: v128) -> [u32; 4] {
        [u32x4_extract_lane::<0>(v), u32x4_extract_lane::<1>(v), u32x4_extract_lane::<2>(v), u32x4_extract_lane::<3>(v)]
    }

    #[test]
    fn trunc_sat_and_floor_match_wasm_edge_cases() {
        let vals = f32x4(-1.5, -0.0, f32::NAN, 1e20);
        assert_eq!(to_u32(i32x4_trunc_sat_f32x4(vals)).map(|x| x as i32), [-1, 0, 0, i32::MAX]);
        assert_eq!(to_u32(u32x4_trunc_sat_f32x4(vals)), [0, 0, 0, u32::MAX]);

        let neg = f32x4(f32::NEG_INFINITY, -3e9, 2_500_000_000.0, 4_294_967_040.0);
        assert_eq!(to_u32(i32x4_trunc_sat_f32x4(neg)).map(|x| x as i32), [i32::MIN, i32::MIN, i32::MAX, i32::MAX]);
        assert_eq!(to_u32(u32x4_trunc_sat_f32x4(neg)), [0, 0, 2_500_000_000, 4_294_967_040]);

        let fl = f32x4(-1.1, -0.0, 2.9, 8_388_609.0);
        let got = to_f32(f32x4_floor(fl));
        assert_eq!(got.map(f32::to_bits), [-2.0f32, -0.0, 2.0, 8_388_609.0].map(f32::to_bits));
    }

    #[test]
    fn swizzle_and_narrow_match_wasm() {
        let src = u8x16(10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25);
        let idx = u8x16(0, 255, 255, 255, 4, 255, 16, 128, 15, 1, 2, 3, 200, 12, 13, 14);
        let sw: [u8; 16] = unsafe { core::mem::transmute(u8x16_swizzle(src, idx)) };
        assert_eq!(sw, [10, 0, 0, 0, 14, 0, 0, 0, 25, 11, 12, 13, 0, 22, 23, 24]);

        let hi = u32x4(0, 1, 0x8000_0001, u32::MAX);
        assert_eq!(
            to_f32(f32x4_convert_u32x4(hi)).map(f32::to_bits),
            [0u32, 1, 0x8000_0001, u32::MAX].map(|x| (x as f32).to_bits())
        );

        let n_a = u32x4((-5i32) as u32, 0, 40000, 70000);
        let n_b = u32x4(65535, 65536, i32::MIN as u32, 123);
        let narrowed: [u16; 8] = unsafe { core::mem::transmute(u16x8_narrow_i32x4(n_a, n_b)) };
        assert_eq!(narrowed, [0, 0, 40000, 65535, 65535, 65535, 0, 123]);
    }

    #[test]
    fn pmin_pmax_andnot_and_shuffle_match_wasm() {
        let a = f32x4(1.0, 5.0, f32::NAN, 2.0);
        let b = f32x4(3.0, 2.0, 1.0, f32::NAN);
        let pm = to_f32(f32x4_pmin(a, b));
        assert_eq!(pm[0], 1.0);
        assert_eq!(pm[1], 2.0);
        assert!(pm[2].is_nan());
        assert_eq!(pm[3], 2.0);

        let px = to_f32(f32x4_pmax(a, b));
        assert_eq!(px[0], 3.0);
        assert_eq!(px[1], 5.0);
        assert!(px[2].is_nan());
        assert_eq!(px[3], 2.0);

        assert_eq!(to_u32(v128_andnot(u32x4(0b1100, 0xFF, 0, 7), u32x4(0b1010, 0x0F, 1, 7))), [0b0100, 0xF0, 0, 0]);
        assert_eq!(to_u32(u32x4_shuffle::<0, 1, 4, 5>(u32x4(1, 2, 3, 4), u32x4(5, 6, 7, 8))), [1, 2, 5, 6]);
        assert_eq!(to_u32(u32x4_shuffle::<0, 2, 4, 6>(u32x4(1, 2, 3, 4), u32x4(5, 6, 7, 8))), [1, 3, 5, 7]);
        assert_eq!(to_u32(u32x4_shuffle::<1, 3, 5, 7>(u32x4(1, 2, 3, 4), u32x4(5, 6, 7, 8))), [2, 4, 6, 8]);
        assert_eq!(to_u32(u32x4_shuffle::<2, 3, 2, 3>(u32x4(1, 2, 3, 4), u32x4(5, 6, 7, 8))), [3, 4, 3, 4]);
        let packed = u64x2(0x0000_0002_0000_0001, 0x0000_0004_0000_0003);
        assert_eq!(to_u32(packed), [1, 2, 3, 4]);
        let sat: [u8; 16] = unsafe {
            core::mem::transmute(u8x16_sub_sat(
                u8x16(0, 10, 170, 171, 255, 169, 170, 200, 0, 1, 2, 3, 170, 171, 254, 255),
                u8x16_splat(170),
            ))
        };
        assert_eq!(sat, [0, 0, 0, 1, 85, 0, 0, 30, 0, 0, 0, 0, 0, 1, 84, 85]);

        let zero = f32x4_splat(0.0);
        let one = f32x4_splat(1.0);
        assert_eq!(to_f32(f32x4_clamp01(f32x4(-1.5, -0.0, 0.25, 1.5), zero, one)), [0.0, 0.0, 0.25, 1.0]);
        let edge = to_f32(f32x4_clamp01(f32x4(f32::NAN, f32::NEG_INFINITY, f32::INFINITY, 1.0), zero, one));
        assert!(edge[0].is_nan());
        assert_eq!(&edge[1..], &[0.0, 1.0, 1.0]);
    }
}
