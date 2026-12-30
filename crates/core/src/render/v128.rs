//! Portable 128-bit SIMD primitives matching WebAssembly `simd128` semantics.
//!
//! - On `wasm32` with `simd128`, re-exports `core::arch::wasm32::*` directly (zero codegen diff).
//! - On little-endian `aarch64` with `neon`, maps each operation directly to NEON intrinsics.
//! - On `x86_64`, maps each operation to baseline SSE2 intrinsics (with optional SSSE3/SSE4.1).

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(crate) use core::arch::wasm32::*;

/// Clamp finite values to `[0, 1]`, preserving `NaN` (so `trunc_sat` maps `NaN` to `0`).
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(crate) fn f32x4_clamp01(v: v128, zero: v128, one: v128) -> v128 {
    f32x4_pmin(f32x4_pmax(v, zero), one)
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

#[cfg(all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"))]
#[allow(unused_unsafe)]
mod imp {
    use core::arch::aarch64::*;

    #[allow(non_camel_case_types)]
    #[derive(Clone, Copy)]
    #[repr(transparent)]
    pub(crate) struct v128(uint32x4_t);

    #[inline(always)]
    fn as_f32(v: v128) -> float32x4_t {
        unsafe { vreinterpretq_f32_u32(v.0) }
    }
    #[inline(always)]
    fn from_f32(v: float32x4_t) -> v128 {
        unsafe { v128(vreinterpretq_u32_f32(v)) }
    }
    #[inline(always)]
    fn as_f64(v: v128) -> float64x2_t {
        unsafe { vreinterpretq_f64_u32(v.0) }
    }
    #[inline(always)]
    fn from_f64(v: float64x2_t) -> v128 {
        unsafe { v128(vreinterpretq_u32_f64(v)) }
    }
    #[inline(always)]
    fn as_i32(v: v128) -> int32x4_t {
        unsafe { vreinterpretq_s32_u32(v.0) }
    }
    #[inline(always)]
    fn from_i32(v: int32x4_t) -> v128 {
        unsafe { v128(vreinterpretq_u32_s32(v)) }
    }
    #[inline(always)]
    fn as_u32(v: v128) -> uint32x4_t {
        v.0
    }
    #[inline(always)]
    fn from_u32(v: uint32x4_t) -> v128 {
        v128(v)
    }
    #[inline(always)]
    fn as_i16(v: v128) -> int16x8_t {
        unsafe { vreinterpretq_s16_u32(v.0) }
    }
    #[inline(always)]
    fn from_i16(v: int16x8_t) -> v128 {
        unsafe { v128(vreinterpretq_u32_s16(v)) }
    }
    #[inline(always)]
    fn as_u16(v: v128) -> uint16x8_t {
        unsafe { vreinterpretq_u16_u32(v.0) }
    }
    #[inline(always)]
    fn from_u16(v: uint16x8_t) -> v128 {
        unsafe { v128(vreinterpretq_u32_u16(v)) }
    }
    #[inline(always)]
    fn as_u8(v: v128) -> uint8x16_t {
        unsafe { vreinterpretq_u8_u32(v.0) }
    }
    #[inline(always)]
    fn from_u8(v: uint8x16_t) -> v128 {
        unsafe { v128(vreinterpretq_u32_u8(v)) }
    }

    // Constructors
    #[inline(always)]
    pub(crate) fn f32x4(a: f32, b: f32, c: f32, d: f32) -> v128 {
        let arr = [a, b, c, d];
        unsafe { from_f32(vld1q_f32(arr.as_ptr())) }
    }
    #[inline(always)]
    pub(crate) fn f64x2(a: f64, b: f64) -> v128 {
        let arr = [a, b];
        unsafe { from_f64(vld1q_f64(arr.as_ptr())) }
    }
    #[inline(always)]
    pub(crate) fn u32x4(a: u32, b: u32, c: u32, d: u32) -> v128 {
        let arr = [a, b, c, d];
        unsafe { from_u32(vld1q_u32(arr.as_ptr())) }
    }
    #[inline(always)]
    pub(crate) fn u64x2(a: u64, b: u64) -> v128 {
        let arr = [a, b];
        unsafe { from_u32(vreinterpretq_u32_u64(vld1q_u64(arr.as_ptr()))) }
    }
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn i16x8(a: i16, b: i16, c: i16, d: i16, e: i16, f: i16, g: i16, h: i16) -> v128 {
        let arr = [a, b, c, d, e, f, g, h];
        unsafe { from_i16(vld1q_s16(arr.as_ptr())) }
    }
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn u8x16(
        a0: u8,
        a1: u8,
        a2: u8,
        a3: u8,
        a4: u8,
        a5: u8,
        a6: u8,
        a7: u8,
        a8: u8,
        a9: u8,
        a10: u8,
        a11: u8,
        a12: u8,
        a13: u8,
        a14: u8,
        a15: u8,
    ) -> v128 {
        let arr = [a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13, a14, a15];
        unsafe { from_u8(vld1q_u8(arr.as_ptr())) }
    }

    // Load / store (unaligned allowed, matching wasm32)
    #[inline(always)]
    pub(crate) unsafe fn v128_load(p: *const v128) -> v128 {
        unsafe { from_u8(vld1q_u8(p as *const u8)) }
    }
    #[inline(always)]
    pub(crate) unsafe fn v128_store(p: *mut v128, a: v128) {
        unsafe { vst1q_u8(p as *mut u8, as_u8(a)) }
    }

    // Bitwise & reduction
    #[inline(always)]
    pub(crate) fn v128_and(a: v128, b: v128) -> v128 {
        unsafe { from_u32(vandq_u32(as_u32(a), as_u32(b))) }
    }
    #[inline(always)]
    pub(crate) fn v128_andnot(a: v128, b: v128) -> v128 {
        unsafe { from_u32(vbicq_u32(as_u32(a), as_u32(b))) }
    }
    #[inline(always)]
    pub(crate) fn v128_or(a: v128, b: v128) -> v128 {
        unsafe { from_u32(vorrq_u32(as_u32(a), as_u32(b))) }
    }
    #[inline(always)]
    pub(crate) fn v128_xor(a: v128, b: v128) -> v128 {
        unsafe { from_u32(veorq_u32(as_u32(a), as_u32(b))) }
    }
    #[inline(always)]
    pub(crate) fn v128_not(a: v128) -> v128 {
        unsafe { from_u32(vmvnq_u32(as_u32(a))) }
    }
    #[inline(always)]
    pub(crate) fn v128_bitselect(v1: v128, v2: v128, c: v128) -> v128 {
        unsafe { from_u32(vbslq_u32(as_u32(c), as_u32(v1), as_u32(v2))) }
    }
    #[inline(always)]
    pub(crate) fn v128_any_true(a: v128) -> bool {
        unsafe { vmaxvq_u32(as_u32(a)) != 0 }
    }
    #[inline(always)]
    pub(crate) fn u32x4_all_true(a: v128) -> bool {
        unsafe { vminvq_u32(as_u32(a)) != 0 }
    }
    #[inline(always)]
    pub(crate) fn i32x4_all_true(a: v128) -> bool {
        u32x4_all_true(a)
    }

    // Splats
    #[inline(always)]
    pub(crate) fn f32x4_splat(x: f32) -> v128 {
        unsafe { from_f32(vdupq_n_f32(x)) }
    }
    #[inline(always)]
    pub(crate) fn f64x2_splat(x: f64) -> v128 {
        unsafe { from_f64(vdupq_n_f64(x)) }
    }
    #[inline(always)]
    pub(crate) fn i32x4_splat(x: i32) -> v128 {
        unsafe { from_i32(vdupq_n_s32(x)) }
    }
    #[inline(always)]
    pub(crate) fn u32x4_splat(x: u32) -> v128 {
        unsafe { from_u32(vdupq_n_u32(x)) }
    }
    #[inline(always)]
    pub(crate) fn u64x2_splat(x: u64) -> v128 {
        unsafe { from_u32(vreinterpretq_u32_u64(vdupq_n_u64(x))) }
    }
    #[inline(always)]
    pub(crate) fn i16x8_splat(x: i16) -> v128 {
        unsafe { from_i16(vdupq_n_s16(x)) }
    }
    #[inline(always)]
    pub(crate) fn u8x16_splat(x: u8) -> v128 {
        unsafe { from_u8(vdupq_n_u8(x)) }
    }

    // Lane extract
    #[inline(always)]
    pub(crate) fn f32x4_extract_lane<const LANE: usize>(a: v128) -> f32 {
        unsafe {
            match LANE {
                0 => vgetq_lane_f32::<0>(as_f32(a)),
                1 => vgetq_lane_f32::<1>(as_f32(a)),
                2 => vgetq_lane_f32::<2>(as_f32(a)),
                3 => vgetq_lane_f32::<3>(as_f32(a)),
                _ => unreachable!(),
            }
        }
    }
    #[inline(always)]
    pub(crate) fn u32x4_extract_lane<const LANE: usize>(a: v128) -> u32 {
        unsafe {
            match LANE {
                0 => vgetq_lane_u32::<0>(as_u32(a)),
                1 => vgetq_lane_u32::<1>(as_u32(a)),
                2 => vgetq_lane_u32::<2>(as_u32(a)),
                3 => vgetq_lane_u32::<3>(as_u32(a)),
                _ => unreachable!(),
            }
        }
    }

    // Shuffles & swizzle
    #[inline(always)]
    pub(crate) fn u8x16_swizzle(a: v128, idx: v128) -> v128 {
        unsafe { from_u8(vqtbl1q_u8(as_u8(a), as_u8(idx))) }
    }
    #[inline(always)]
    pub(crate) fn u32x4_shuffle<const L0: usize, const L1: usize, const L2: usize, const L3: usize>(
        a: v128,
        b: v128,
    ) -> v128 {
        match (L0, L1, L2, L3) {
            (0, 1, 4, 5) => unsafe { from_u32(vcombine_u32(vget_low_u32(as_u32(a)), vget_low_u32(as_u32(b)))) },
            (0, 2, 4, 6) => unsafe { from_u32(vuzp1q_u32(as_u32(a), as_u32(b))) },
            (1, 3, 5, 7) => unsafe { from_u32(vuzp2q_u32(as_u32(a), as_u32(b))) },
            (2, 3, 2, 3) => unsafe { from_u32(vcombine_u32(vget_high_u32(as_u32(a)), vget_high_u32(as_u32(a)))) },
            _ => {
                let idx = [
                    (L0 * 4) as u8,
                    (L0 * 4 + 1) as u8,
                    (L0 * 4 + 2) as u8,
                    (L0 * 4 + 3) as u8,
                    (L1 * 4) as u8,
                    (L1 * 4 + 1) as u8,
                    (L1 * 4 + 2) as u8,
                    (L1 * 4 + 3) as u8,
                    (L2 * 4) as u8,
                    (L2 * 4 + 1) as u8,
                    (L2 * 4 + 2) as u8,
                    (L2 * 4 + 3) as u8,
                    (L3 * 4) as u8,
                    (L3 * 4 + 1) as u8,
                    (L3 * 4 + 2) as u8,
                    (L3 * 4 + 3) as u8,
                ];
                unsafe {
                    let pair = uint8x16x2_t(as_u8(a), as_u8(b));
                    from_u8(vqtbl2q_u8(pair, vld1q_u8(idx.as_ptr())))
                }
            }
        }
    }
    #[inline(always)]
    pub(crate) fn i32x4_shuffle<const L0: usize, const L1: usize, const L2: usize, const L3: usize>(
        a: v128,
        b: v128,
    ) -> v128 {
        u32x4_shuffle::<L0, L1, L2, L3>(a, b)
    }

    // f32x4 arithmetic & compare
    #[inline(always)]
    pub(crate) fn f32x4_abs(a: v128) -> v128 {
        unsafe { from_f32(vabsq_f32(as_f32(a))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_neg(a: v128) -> v128 {
        unsafe { from_f32(vnegq_f32(as_f32(a))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_add(a: v128, b: v128) -> v128 {
        unsafe { from_f32(vaddq_f32(as_f32(a), as_f32(b))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_sub(a: v128, b: v128) -> v128 {
        unsafe { from_f32(vsubq_f32(as_f32(a), as_f32(b))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_mul(a: v128, b: v128) -> v128 {
        unsafe { from_f32(vmulq_f32(as_f32(a), as_f32(b))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_div(a: v128, b: v128) -> v128 {
        unsafe { from_f32(vdivq_f32(as_f32(a), as_f32(b))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_sqrt(a: v128) -> v128 {
        unsafe { from_f32(vsqrtq_f32(as_f32(a))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_floor(a: v128) -> v128 {
        unsafe { from_f32(vrndmq_f32(as_f32(a))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_min(a: v128, b: v128) -> v128 {
        unsafe { from_f32(vminq_f32(as_f32(a), as_f32(b))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_clamp01(v: v128, zero: v128, one: v128) -> v128 {
        unsafe { from_f32(vminq_f32(vmaxq_f32(as_f32(v), as_f32(zero)), as_f32(one))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_pmin(a: v128, b: v128) -> v128 {
        unsafe {
            let (af, bf) = (as_f32(a), as_f32(b));
            from_f32(vbslq_f32(vcltq_f32(bf, af), bf, af))
        }
    }
    #[inline(always)]
    pub(crate) fn f32x4_pmax(a: v128, b: v128) -> v128 {
        unsafe {
            let (af, bf) = (as_f32(a), as_f32(b));
            from_f32(vbslq_f32(vcltq_f32(af, bf), bf, af))
        }
    }
    #[inline(always)]
    pub(crate) fn f32x4_eq(a: v128, b: v128) -> v128 {
        unsafe { from_u32(vceqq_f32(as_f32(a), as_f32(b))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_ne(a: v128, b: v128) -> v128 {
        unsafe { from_u32(vmvnq_u32(vceqq_f32(as_f32(a), as_f32(b)))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_lt(a: v128, b: v128) -> v128 {
        unsafe { from_u32(vcltq_f32(as_f32(a), as_f32(b))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_le(a: v128, b: v128) -> v128 {
        unsafe { from_u32(vcleq_f32(as_f32(a), as_f32(b))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_gt(a: v128, b: v128) -> v128 {
        unsafe { from_u32(vcgtq_f32(as_f32(a), as_f32(b))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_ge(a: v128, b: v128) -> v128 {
        unsafe { from_u32(vcgeq_f32(as_f32(a), as_f32(b))) }
    }

    // f64x2 arithmetic
    #[inline(always)]
    pub(crate) fn f64x2_add(a: v128, b: v128) -> v128 {
        unsafe { from_f64(vaddq_f64(as_f64(a), as_f64(b))) }
    }
    #[inline(always)]
    pub(crate) fn f64x2_sub(a: v128, b: v128) -> v128 {
        unsafe { from_f64(vsubq_f64(as_f64(a), as_f64(b))) }
    }
    #[inline(always)]
    pub(crate) fn f64x2_mul(a: v128, b: v128) -> v128 {
        unsafe { from_f64(vmulq_f64(as_f64(a), as_f64(b))) }
    }

    // Float <-> Int / Float conversions
    #[inline(always)]
    pub(crate) fn f32x4_convert_i32x4(a: v128) -> v128 {
        unsafe { from_f32(vcvtq_f32_s32(as_i32(a))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_convert_u32x4(a: v128) -> v128 {
        unsafe { from_f32(vcvtq_f32_u32(as_u32(a))) }
    }
    #[inline(always)]
    pub(crate) fn i32x4_trunc_sat_f32x4(a: v128) -> v128 {
        unsafe { from_i32(vcvtq_s32_f32(as_f32(a))) }
    }
    #[inline(always)]
    pub(crate) fn u32x4_trunc_sat_f32x4(a: v128) -> v128 {
        unsafe { from_u32(vcvtq_u32_f32(as_f32(a))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_demote_f64x2_zero(a: v128) -> v128 {
        unsafe { from_f32(vcombine_f32(vcvt_f32_f64(as_f64(a)), vdup_n_f32(0.0))) }
    }
    #[inline(always)]
    pub(crate) fn f64x2_promote_low_f32x4(a: v128) -> v128 {
        unsafe { from_f64(vcvt_f64_f32(vget_low_f32(as_f32(a)))) }
    }
    #[inline(always)]
    pub(crate) fn f64x2_convert_low_i32x4(a: v128) -> v128 {
        unsafe { from_f64(vcvtq_f64_s64(vmovl_s32(vget_low_s32(as_i32(a))))) }
    }

    // i32x4 / u32x4 integer ops
    #[inline(always)]
    pub(crate) fn i32x4_add(a: v128, b: v128) -> v128 {
        unsafe { from_i32(vaddq_s32(as_i32(a), as_i32(b))) }
    }
    #[inline(always)]
    pub(crate) fn i32x4_mul(a: v128, b: v128) -> v128 {
        unsafe { from_i32(vmulq_s32(as_i32(a), as_i32(b))) }
    }
    #[inline(always)]
    pub(crate) fn i32x4_min(a: v128, b: v128) -> v128 {
        unsafe { from_i32(vminq_s32(as_i32(a), as_i32(b))) }
    }
    #[inline(always)]
    pub(crate) fn i32x4_max(a: v128, b: v128) -> v128 {
        unsafe { from_i32(vmaxq_s32(as_i32(a), as_i32(b))) }
    }
    #[inline(always)]
    pub(crate) fn u32x4_min(a: v128, b: v128) -> v128 {
        unsafe { from_u32(vminq_u32(as_u32(a), as_u32(b))) }
    }
    #[inline(always)]
    pub(crate) fn i32x4_eq(a: v128, b: v128) -> v128 {
        unsafe { from_u32(vceqq_s32(as_i32(a), as_i32(b))) }
    }
    #[inline(always)]
    pub(crate) fn u32x4_lt(a: v128, b: v128) -> v128 {
        unsafe { from_u32(vcltq_u32(as_u32(a), as_u32(b))) }
    }
    #[inline(always)]
    pub(crate) fn u32x4_le(a: v128, b: v128) -> v128 {
        unsafe { from_u32(vcleq_u32(as_u32(a), as_u32(b))) }
    }
    #[inline(always)]
    pub(crate) fn u32x4_gt(a: v128, b: v128) -> v128 {
        unsafe { from_u32(vcgtq_u32(as_u32(a), as_u32(b))) }
    }
    #[inline(always)]
    pub(crate) fn u32x4_ge(a: v128, b: v128) -> v128 {
        unsafe { from_u32(vcgeq_u32(as_u32(a), as_u32(b))) }
    }
    #[inline(always)]
    pub(crate) fn i32x4_shr(a: v128, s: u32) -> v128 {
        unsafe { from_i32(vshlq_s32(as_i32(a), vdupq_n_s32(-((s & 31) as i32)))) }
    }
    #[inline(always)]
    pub(crate) fn u32x4_shl(a: v128, s: u32) -> v128 {
        unsafe { from_u32(vshlq_u32(as_u32(a), vdupq_n_s32((s & 31) as i32))) }
    }
    #[inline(always)]
    pub(crate) fn u32x4_shr(a: v128, s: u32) -> v128 {
        unsafe { from_u32(vshlq_u32(as_u32(a), vdupq_n_s32(-((s & 31) as i32)))) }
    }

    // i16x8 / u16x8 / u8x16 narrowing, extending, fixed-point ops
    #[inline(always)]
    pub(crate) fn i16x8_shl(a: v128, s: u32) -> v128 {
        unsafe { from_i16(vshlq_s16(as_i16(a), vdupq_n_s16((s & 15) as i16))) }
    }
    #[inline(always)]
    pub(crate) fn u16x8_shr(a: v128, s: u32) -> v128 {
        unsafe { from_u16(vshlq_u16(as_u16(a), vdupq_n_s16(-((s & 15) as i16)))) }
    }
    #[inline(always)]
    pub(crate) fn i16x8_add_sat(a: v128, b: v128) -> v128 {
        unsafe { from_i16(vqaddq_s16(as_i16(a), as_i16(b))) }
    }
    #[inline(always)]
    pub(crate) fn i16x8_q15mulr_sat(a: v128, b: v128) -> v128 {
        unsafe { from_i16(vqrdmulhq_s16(as_i16(a), as_i16(b))) }
    }
    #[inline(always)]
    pub(crate) fn u16x8_extend_low_u8x16(a: v128) -> v128 {
        unsafe { from_u16(vmovl_u8(vget_low_u8(as_u8(a)))) }
    }
    #[inline(always)]
    pub(crate) fn u16x8_extend_high_u8x16(a: v128) -> v128 {
        unsafe { from_u16(vmovl_high_u8(as_u8(a))) }
    }
    #[inline(always)]
    pub(crate) fn u32x4_extend_low_u16x8(a: v128) -> v128 {
        unsafe { from_u32(vmovl_u16(vget_low_u16(as_u16(a)))) }
    }
    #[inline(always)]
    pub(crate) fn u16x8_narrow_i32x4(a: v128, b: v128) -> v128 {
        unsafe { from_u16(vcombine_u16(vqmovun_s32(as_i32(a)), vqmovun_s32(as_i32(b)))) }
    }
    #[inline(always)]
    pub(crate) fn u8x16_narrow_i16x8(a: v128, b: v128) -> v128 {
        unsafe { from_u8(vcombine_u8(vqmovun_s16(as_i16(a)), vqmovun_s16(as_i16(b)))) }
    }
    #[inline(always)]
    pub(crate) fn u8x16_sub_sat(a: v128, b: v128) -> v128 {
        unsafe { from_u8(vqsubq_u8(as_u8(a), as_u8(b))) }
    }
}

#[cfg(target_arch = "x86_64")]
#[allow(unused_unsafe)]
mod imp {
    use core::arch::x86_64::*;

    #[allow(non_camel_case_types)]
    #[derive(Clone, Copy)]
    #[repr(transparent)]
    pub(crate) struct v128(__m128i);

    #[inline(always)]
    fn as_f32(v: v128) -> __m128 {
        unsafe { _mm_castsi128_ps(v.0) }
    }
    #[inline(always)]
    fn from_f32(v: __m128) -> v128 {
        unsafe { v128(_mm_castps_si128(v)) }
    }
    #[inline(always)]
    fn as_f64(v: v128) -> __m128d {
        unsafe { _mm_castsi128_pd(v.0) }
    }
    #[inline(always)]
    fn from_f64(v: __m128d) -> v128 {
        unsafe { v128(_mm_castpd_si128(v)) }
    }

    // Constructors
    #[inline(always)]
    pub(crate) fn f32x4(a: f32, b: f32, c: f32, d: f32) -> v128 {
        unsafe { from_f32(_mm_setr_ps(a, b, c, d)) }
    }
    #[inline(always)]
    pub(crate) fn f64x2(a: f64, b: f64) -> v128 {
        unsafe { from_f64(_mm_setr_pd(a, b)) }
    }
    #[inline(always)]
    pub(crate) fn u32x4(a: u32, b: u32, c: u32, d: u32) -> v128 {
        unsafe { v128(_mm_setr_epi32(a as i32, b as i32, c as i32, d as i32)) }
    }
    #[inline(always)]
    pub(crate) fn u64x2(a: u64, b: u64) -> v128 {
        unsafe { v128(_mm_set_epi64x(b as i64, a as i64)) }
    }
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn i16x8(a: i16, b: i16, c: i16, d: i16, e: i16, f: i16, g: i16, h: i16) -> v128 {
        unsafe { v128(_mm_setr_epi16(a, b, c, d, e, f, g, h)) }
    }
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn u8x16(
        a0: u8,
        a1: u8,
        a2: u8,
        a3: u8,
        a4: u8,
        a5: u8,
        a6: u8,
        a7: u8,
        a8: u8,
        a9: u8,
        a10: u8,
        a11: u8,
        a12: u8,
        a13: u8,
        a14: u8,
        a15: u8,
    ) -> v128 {
        unsafe {
            v128(_mm_setr_epi8(
                a0 as i8, a1 as i8, a2 as i8, a3 as i8, a4 as i8, a5 as i8, a6 as i8, a7 as i8, a8 as i8, a9 as i8,
                a10 as i8, a11 as i8, a12 as i8, a13 as i8, a14 as i8, a15 as i8,
            ))
        }
    }

    // Load / store (unaligned allowed, matching wasm32)
    #[inline(always)]
    pub(crate) unsafe fn v128_load(p: *const v128) -> v128 {
        unsafe { v128(_mm_loadu_si128(p as *const __m128i)) }
    }
    #[inline(always)]
    pub(crate) unsafe fn v128_store(p: *mut v128, a: v128) {
        unsafe { _mm_storeu_si128(p as *mut __m128i, a.0) }
    }

    // Bitwise & reduction
    #[inline(always)]
    pub(crate) fn v128_and(a: v128, b: v128) -> v128 {
        unsafe { v128(_mm_and_si128(a.0, b.0)) }
    }
    #[inline(always)]
    pub(crate) fn v128_andnot(a: v128, b: v128) -> v128 {
        // Wasm v128.andnot(a, b) = a & !b; SSE2 _mm_andnot_si128(x, y) = (!x) & y.
        unsafe { v128(_mm_andnot_si128(b.0, a.0)) }
    }
    #[inline(always)]
    pub(crate) fn v128_or(a: v128, b: v128) -> v128 {
        unsafe { v128(_mm_or_si128(a.0, b.0)) }
    }
    #[inline(always)]
    pub(crate) fn v128_xor(a: v128, b: v128) -> v128 {
        unsafe { v128(_mm_xor_si128(a.0, b.0)) }
    }
    #[inline(always)]
    pub(crate) fn v128_not(a: v128) -> v128 {
        unsafe { v128(_mm_xor_si128(a.0, _mm_set1_epi32(-1))) }
    }
    #[inline(always)]
    pub(crate) fn v128_bitselect(v1: v128, v2: v128, c: v128) -> v128 {
        unsafe { v128(_mm_or_si128(_mm_and_si128(c.0, v1.0), _mm_andnot_si128(c.0, v2.0))) }
    }
    #[inline(always)]
    pub(crate) fn v128_any_true(a: v128) -> bool {
        unsafe { _mm_movemask_epi8(_mm_cmpeq_epi8(a.0, _mm_setzero_si128())) != 0xFFFF }
    }
    #[inline(always)]
    pub(crate) fn u32x4_all_true(a: v128) -> bool {
        unsafe { _mm_movemask_epi8(_mm_cmpeq_epi32(a.0, _mm_setzero_si128())) == 0 }
    }
    #[inline(always)]
    pub(crate) fn i32x4_all_true(a: v128) -> bool {
        u32x4_all_true(a)
    }

    // Splats
    #[inline(always)]
    pub(crate) fn f32x4_splat(x: f32) -> v128 {
        unsafe { from_f32(_mm_set1_ps(x)) }
    }
    #[inline(always)]
    pub(crate) fn f64x2_splat(x: f64) -> v128 {
        unsafe { from_f64(_mm_set1_pd(x)) }
    }
    #[inline(always)]
    pub(crate) fn i32x4_splat(x: i32) -> v128 {
        unsafe { v128(_mm_set1_epi32(x)) }
    }
    #[inline(always)]
    pub(crate) fn u32x4_splat(x: u32) -> v128 {
        unsafe { v128(_mm_set1_epi32(x as i32)) }
    }
    #[inline(always)]
    pub(crate) fn u64x2_splat(x: u64) -> v128 {
        unsafe { v128(_mm_set1_epi64x(x as i64)) }
    }
    #[inline(always)]
    pub(crate) fn i16x8_splat(x: i16) -> v128 {
        unsafe { v128(_mm_set1_epi16(x)) }
    }
    #[inline(always)]
    pub(crate) fn u8x16_splat(x: u8) -> v128 {
        unsafe { v128(_mm_set1_epi8(x as i8)) }
    }

    // Lane extract
    #[inline(always)]
    pub(crate) fn f32x4_extract_lane<const LANE: usize>(a: v128) -> f32 {
        let arr: [f32; 4] = unsafe { core::mem::transmute(a.0) };
        arr[LANE]
    }
    #[inline(always)]
    pub(crate) fn u32x4_extract_lane<const LANE: usize>(a: v128) -> u32 {
        let arr: [u32; 4] = unsafe { core::mem::transmute(a.0) };
        arr[LANE]
    }

    // Shuffles & swizzle
    #[inline(always)]
    pub(crate) fn u8x16_swizzle(a: v128, idx: v128) -> v128 {
        #[cfg(target_feature = "ssse3")]
        unsafe {
            // Map indices in 16..=127 to 0xFF (bit 7 set) so pshufb zeros them; >= 128 already have bit 7 set.
            let mask = _mm_or_si128(idx.0, _mm_cmpgt_epi8(idx.0, _mm_set1_epi8(15)));
            v128(_mm_shuffle_epi8(a.0, mask))
        }
        #[cfg(not(target_feature = "ssse3"))]
        unsafe {
            let src: [u8; 16] = core::mem::transmute(a.0);
            let i: [u8; 16] = core::mem::transmute(idx.0);
            let out: [u8; 16] = core::array::from_fn(|k| if i[k] < 16 { src[i[k] as usize] } else { 0 });
            v128(core::mem::transmute::<[u8; 16], __m128i>(out))
        }
    }
    #[inline(always)]
    pub(crate) fn u32x4_shuffle<const L0: usize, const L1: usize, const L2: usize, const L3: usize>(
        a: v128,
        b: v128,
    ) -> v128 {
        let aa: [u32; 4] = unsafe { core::mem::transmute(a.0) };
        let bb: [u32; 4] = unsafe { core::mem::transmute(b.0) };
        let pick = |l: usize| if l < 4 { aa[l] } else { bb[l - 4] };
        u32x4(pick(L0), pick(L1), pick(L2), pick(L3))
    }
    #[inline(always)]
    pub(crate) fn i32x4_shuffle<const L0: usize, const L1: usize, const L2: usize, const L3: usize>(
        a: v128,
        b: v128,
    ) -> v128 {
        u32x4_shuffle::<L0, L1, L2, L3>(a, b)
    }

    // f32x4 arithmetic & compare
    #[inline(always)]
    pub(crate) fn f32x4_abs(a: v128) -> v128 {
        unsafe { v128(_mm_and_si128(a.0, _mm_set1_epi32(0x7fff_ffff))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_neg(a: v128) -> v128 {
        unsafe { v128(_mm_xor_si128(a.0, _mm_set1_epi32(i32::MIN))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_add(a: v128, b: v128) -> v128 {
        unsafe { from_f32(_mm_add_ps(as_f32(a), as_f32(b))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_sub(a: v128, b: v128) -> v128 {
        unsafe { from_f32(_mm_sub_ps(as_f32(a), as_f32(b))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_mul(a: v128, b: v128) -> v128 {
        unsafe { from_f32(_mm_mul_ps(as_f32(a), as_f32(b))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_div(a: v128, b: v128) -> v128 {
        unsafe { from_f32(_mm_div_ps(as_f32(a), as_f32(b))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_sqrt(a: v128) -> v128 {
        unsafe { from_f32(_mm_sqrt_ps(as_f32(a))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_floor(a: v128) -> v128 {
        #[cfg(target_feature = "sse4.1")]
        unsafe {
            from_f32(_mm_floor_ps(as_f32(a)))
        }
        #[cfg(not(target_feature = "sse4.1"))]
        unsafe {
            let af = as_f32(a);
            let abs = _mm_and_ps(af, _mm_castsi128_ps(_mm_set1_epi32(0x7fff_ffff)));
            let small = _mm_cmplt_ps(abs, _mm_set1_ps(8_388_608.0));
            let trunc = _mm_cvtepi32_ps(_mm_cvttps_epi32(af));
            let dec = _mm_and_ps(_mm_cmpgt_ps(trunc, af), _mm_set1_ps(1.0));
            let floored = _mm_sub_ps(trunc, dec);
            // Preserve sign of -0.0 when floored == 0.0 and input was negative.
            let floored = _mm_or_ps(floored, _mm_and_ps(af, _mm_set1_ps(-0.0)));
            v128_bitselect(from_f32(floored), a, from_f32(small))
        }
    }
    #[inline(always)]
    pub(crate) fn f32x4_pmin(a: v128, b: v128) -> v128 {
        // Wasm pmin(a, b) = (b < a) ? b : a == SSE _mm_min_ps(b, a).
        unsafe { from_f32(_mm_min_ps(as_f32(b), as_f32(a))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_pmax(a: v128, b: v128) -> v128 {
        // Wasm pmax(a, b) = (a < b) ? b : a == SSE _mm_max_ps(b, a).
        unsafe { from_f32(_mm_max_ps(as_f32(b), as_f32(a))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_clamp01(v: v128, zero: v128, one: v128) -> v128 {
        f32x4_pmin(f32x4_pmax(v, zero), one)
    }
    #[inline(always)]
    pub(crate) fn f32x4_min(a: v128, b: v128) -> v128 {
        // IEEE min: propagate NaN, -0.0 < +0.0.
        unsafe {
            let (af, bf) = (as_f32(a), as_f32(b));
            let a_lt_b = _mm_cmplt_ps(af, bf);
            let a_nan = _mm_cmpunord_ps(af, af);
            let b_nan = _mm_cmpunord_ps(bf, bf);
            let both_zero = _mm_and_ps(_mm_cmpeq_ps(af, _mm_setzero_ps()), _mm_cmpeq_ps(bf, _mm_setzero_ps()));
            let zero_min = _mm_or_ps(af, bf);
            let min_val = v128_bitselect(a, b, from_f32(a_lt_b));
            let min_val = v128_bitselect(from_f32(zero_min), min_val, from_f32(both_zero));
            let nan = f32x4_splat(f32::NAN);
            v128_bitselect(nan, min_val, from_f32(_mm_or_ps(a_nan, b_nan)))
        }
    }
    #[inline(always)]
    pub(crate) fn f32x4_eq(a: v128, b: v128) -> v128 {
        unsafe { from_f32(_mm_cmpeq_ps(as_f32(a), as_f32(b))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_ne(a: v128, b: v128) -> v128 {
        unsafe { from_f32(_mm_cmpneq_ps(as_f32(a), as_f32(b))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_lt(a: v128, b: v128) -> v128 {
        unsafe { from_f32(_mm_cmplt_ps(as_f32(a), as_f32(b))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_le(a: v128, b: v128) -> v128 {
        unsafe { from_f32(_mm_cmple_ps(as_f32(a), as_f32(b))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_gt(a: v128, b: v128) -> v128 {
        unsafe { from_f32(_mm_cmpgt_ps(as_f32(a), as_f32(b))) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_ge(a: v128, b: v128) -> v128 {
        unsafe { from_f32(_mm_cmpge_ps(as_f32(a), as_f32(b))) }
    }

    // f64x2 arithmetic
    #[inline(always)]
    pub(crate) fn f64x2_add(a: v128, b: v128) -> v128 {
        unsafe { from_f64(_mm_add_pd(as_f64(a), as_f64(b))) }
    }
    #[inline(always)]
    pub(crate) fn f64x2_sub(a: v128, b: v128) -> v128 {
        unsafe { from_f64(_mm_sub_pd(as_f64(a), as_f64(b))) }
    }
    #[inline(always)]
    pub(crate) fn f64x2_mul(a: v128, b: v128) -> v128 {
        unsafe { from_f64(_mm_mul_pd(as_f64(a), as_f64(b))) }
    }

    // Float <-> Int / Float conversions
    #[inline(always)]
    pub(crate) fn f32x4_convert_i32x4(a: v128) -> v128 {
        unsafe { from_f32(_mm_cvtepi32_ps(a.0)) }
    }
    #[inline(always)]
    pub(crate) fn f32x4_convert_u32x4(a: v128) -> v128 {
        unsafe {
            let high = _mm_cmplt_epi32(a.0, _mm_setzero_si128());
            let direct = _mm_cvtepi32_ps(a.0);
            let shifted = _mm_or_si128(_mm_srli_epi32::<1>(a.0), _mm_and_si128(a.0, _mm_set1_epi32(1)));
            let scaled = _mm_add_ps(_mm_cvtepi32_ps(shifted), _mm_cvtepi32_ps(shifted));
            v128_bitselect(from_f32(scaled), from_f32(direct), v128(high))
        }
    }
    #[inline(always)]
    pub(crate) fn i32x4_trunc_sat_f32x4(a: v128) -> v128 {
        unsafe {
            let af = as_f32(a);
            let max_f = _mm_set1_ps(2_147_483_520.0); // largest f32 < 2^31
            let min_f = _mm_set1_ps(i32::MIN as f32);
            let not_nan = _mm_cmpeq_ps(af, af);
            let clamped = _mm_max_ps(_mm_min_ps(af, max_f), min_f);
            let trunc = _mm_cvttps_epi32(clamped);
            let sat_max = _mm_cmpgt_ps(af, max_f);
            let res = v128_bitselect(i32x4_splat(i32::MAX), v128(trunc), from_f32(sat_max));
            v128_and(res, from_f32(not_nan))
        }
    }
    #[inline(always)]
    pub(crate) fn u32x4_trunc_sat_f32x4(a: v128) -> v128 {
        unsafe {
            let af = as_f32(a);
            let zero = _mm_setzero_ps();
            let half = _mm_set1_ps(2_147_483_648.0); // 2^31
            let max_f = _mm_set1_ps(4_294_967_040.0); // largest f32 < 2^32
            let pos = _mm_cmpgt_ps(af, zero);
            let ge_half = _mm_cmpge_ps(af, half);
            let sat_max = _mm_cmpgt_ps(af, max_f);
            let lo = _mm_cvttps_epi32(_mm_max_ps(_mm_min_ps(af, _mm_set1_ps(2_147_483_520.0)), zero));
            let hi = _mm_xor_si128(
                _mm_cvttps_epi32(_mm_max_ps(_mm_min_ps(_mm_sub_ps(af, half), _mm_set1_ps(2_147_483_520.0)), zero)),
                _mm_set1_epi32(i32::MIN),
            );
            let res = v128_bitselect(v128(hi), v128(lo), from_f32(ge_half));
            let res = v128_bitselect(u32x4_splat(u32::MAX), res, from_f32(sat_max));
            v128_and(res, from_f32(pos))
        }
    }
    #[inline(always)]
    pub(crate) fn f32x4_demote_f64x2_zero(a: v128) -> v128 {
        unsafe { from_f32(_mm_cvtpd_ps(as_f64(a))) }
    }
    #[inline(always)]
    pub(crate) fn f64x2_promote_low_f32x4(a: v128) -> v128 {
        unsafe { from_f64(_mm_cvtps_pd(as_f32(a))) }
    }
    #[inline(always)]
    pub(crate) fn f64x2_convert_low_i32x4(a: v128) -> v128 {
        unsafe { from_f64(_mm_cvtepi32_pd(a.0)) }
    }

    // i32x4 / u32x4 integer ops
    #[inline(always)]
    pub(crate) fn i32x4_add(a: v128, b: v128) -> v128 {
        unsafe { v128(_mm_add_epi32(a.0, b.0)) }
    }
    #[inline(always)]
    pub(crate) fn i32x4_mul(a: v128, b: v128) -> v128 {
        #[cfg(target_feature = "sse4.1")]
        unsafe {
            v128(_mm_mullo_epi32(a.0, b.0))
        }
        #[cfg(not(target_feature = "sse4.1"))]
        unsafe {
            let p02 = _mm_mul_epu32(a.0, b.0);
            let p13 = _mm_mul_epu32(_mm_srli_si128::<4>(a.0), _mm_srli_si128::<4>(b.0));
            v128(_mm_unpacklo_epi32(_mm_shuffle_epi32::<0b00_00_10_00>(p02), _mm_shuffle_epi32::<0b00_00_10_00>(p13)))
        }
    }
    #[inline(always)]
    pub(crate) fn i32x4_min(a: v128, b: v128) -> v128 {
        #[cfg(target_feature = "sse4.1")]
        unsafe {
            v128(_mm_min_epi32(a.0, b.0))
        }
        #[cfg(not(target_feature = "sse4.1"))]
        {
            v128_bitselect(a, b, i32x4_lt(a, b))
        }
    }
    #[inline(always)]
    pub(crate) fn i32x4_max(a: v128, b: v128) -> v128 {
        #[cfg(target_feature = "sse4.1")]
        unsafe {
            v128(_mm_max_epi32(a.0, b.0))
        }
        #[cfg(not(target_feature = "sse4.1"))]
        {
            v128_bitselect(b, a, i32x4_lt(a, b))
        }
    }
    #[inline(always)]
    pub(crate) fn u32x4_min(a: v128, b: v128) -> v128 {
        #[cfg(target_feature = "sse4.1")]
        unsafe {
            v128(_mm_min_epu32(a.0, b.0))
        }
        #[cfg(not(target_feature = "sse4.1"))]
        {
            v128_bitselect(a, b, u32x4_lt(a, b))
        }
    }
    #[inline(always)]
    pub(crate) fn i32x4_eq(a: v128, b: v128) -> v128 {
        unsafe { v128(_mm_cmpeq_epi32(a.0, b.0)) }
    }
    #[cfg(not(target_feature = "sse4.1"))]
    #[inline(always)]
    fn i32x4_lt(a: v128, b: v128) -> v128 {
        unsafe { v128(_mm_cmplt_epi32(a.0, b.0)) }
    }
    #[inline(always)]
    pub(crate) fn u32x4_lt(a: v128, b: v128) -> v128 {
        unsafe {
            let sign = _mm_set1_epi32(i32::MIN);
            v128(_mm_cmplt_epi32(_mm_xor_si128(a.0, sign), _mm_xor_si128(b.0, sign)))
        }
    }
    #[inline(always)]
    pub(crate) fn u32x4_gt(a: v128, b: v128) -> v128 {
        u32x4_lt(b, a)
    }
    #[inline(always)]
    pub(crate) fn u32x4_le(a: v128, b: v128) -> v128 {
        v128_not(u32x4_lt(b, a))
    }
    #[inline(always)]
    pub(crate) fn u32x4_ge(a: v128, b: v128) -> v128 {
        v128_not(u32x4_lt(a, b))
    }
    #[inline(always)]
    pub(crate) fn i32x4_shr(a: v128, s: u32) -> v128 {
        unsafe { v128(_mm_sra_epi32(a.0, _mm_cvtsi32_si128((s & 31) as i32))) }
    }
    #[inline(always)]
    pub(crate) fn u32x4_shl(a: v128, s: u32) -> v128 {
        unsafe { v128(_mm_sll_epi32(a.0, _mm_cvtsi32_si128((s & 31) as i32))) }
    }
    #[inline(always)]
    pub(crate) fn u32x4_shr(a: v128, s: u32) -> v128 {
        unsafe { v128(_mm_srl_epi32(a.0, _mm_cvtsi32_si128((s & 31) as i32))) }
    }

    // i16x8 / u16x8 / u8x16 narrowing, extending, fixed-point ops
    #[inline(always)]
    pub(crate) fn i16x8_shl(a: v128, s: u32) -> v128 {
        unsafe { v128(_mm_sll_epi16(a.0, _mm_cvtsi32_si128((s & 15) as i32))) }
    }
    #[inline(always)]
    pub(crate) fn u16x8_shr(a: v128, s: u32) -> v128 {
        unsafe { v128(_mm_srl_epi16(a.0, _mm_cvtsi32_si128((s & 15) as i32))) }
    }
    #[inline(always)]
    pub(crate) fn i16x8_add_sat(a: v128, b: v128) -> v128 {
        unsafe { v128(_mm_adds_epi16(a.0, b.0)) }
    }
    #[inline(always)]
    pub(crate) fn i16x8_q15mulr_sat(a: v128, b: v128) -> v128 {
        #[cfg(target_feature = "ssse3")]
        unsafe {
            let r = _mm_mulhrs_epi16(a.0, b.0);
            // Only (-32768) * (-32768) produces -32768 in pmulhrsw; Wasm saturates it to 32767.
            let min = _mm_set1_epi16(i16::MIN);
            let sat = _mm_and_si128(_mm_cmpeq_epi16(a.0, min), _mm_cmpeq_epi16(b.0, min));
            v128(_mm_xor_si128(r, sat))
        }
        #[cfg(not(target_feature = "ssse3"))]
        unsafe {
            let lo = _mm_mullo_epi16(a.0, b.0);
            let hi = _mm_mulhi_epi16(a.0, b.0);
            let carry = _mm_srli_epi16::<1>(_mm_add_epi16(_mm_srli_epi16::<14>(lo), _mm_set1_epi16(1)));
            v128(_mm_adds_epi16(_mm_adds_epi16(hi, hi), carry))
        }
    }
    #[inline(always)]
    pub(crate) fn u16x8_extend_low_u8x16(a: v128) -> v128 {
        unsafe { v128(_mm_unpacklo_epi8(a.0, _mm_setzero_si128())) }
    }
    #[inline(always)]
    pub(crate) fn u16x8_extend_high_u8x16(a: v128) -> v128 {
        unsafe { v128(_mm_unpackhi_epi8(a.0, _mm_setzero_si128())) }
    }
    #[inline(always)]
    pub(crate) fn u32x4_extend_low_u16x8(a: v128) -> v128 {
        unsafe { v128(_mm_unpacklo_epi16(a.0, _mm_setzero_si128())) }
    }
    #[inline(always)]
    pub(crate) fn u16x8_narrow_i32x4(a: v128, b: v128) -> v128 {
        #[cfg(target_feature = "sse4.1")]
        unsafe {
            v128(_mm_packus_epi32(a.0, b.0))
        }
        #[cfg(not(target_feature = "sse4.1"))]
        unsafe {
            let zero = i32x4_splat(0);
            let max = i32x4_splat(0xFFFF);
            let bias = _mm_set1_epi32(0x8000);
            let ca = _mm_sub_epi32(i32x4_min(i32x4_max(a, zero), max).0, bias);
            let cb = _mm_sub_epi32(i32x4_min(i32x4_max(b, zero), max).0, bias);
            v128(_mm_xor_si128(_mm_packs_epi32(ca, cb), _mm_set1_epi16(i16::MIN)))
        }
    }
    #[inline(always)]
    pub(crate) fn u8x16_narrow_i16x8(a: v128, b: v128) -> v128 {
        unsafe { v128(_mm_packus_epi16(a.0, b.0)) }
    }
    #[inline(always)]
    pub(crate) fn u8x16_sub_sat(a: v128, b: v128) -> v128 {
        unsafe { v128(_mm_subs_epu8(a.0, b.0)) }
    }
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
pub(crate) use imp::*;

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
    fn q15mulr_sat_and_swizzle_and_narrow_match_wasm() {
        let a = i16x8(i16::MIN, i16::MAX, -1, 16384, 12345, -20000, 0, 32767);
        let b = i16x8(i16::MIN, i16::MAX, 1, 16384, 20000, 15000, 32767, -32768);
        let got: [i16; 8] = unsafe { core::mem::transmute(i16x8_q15mulr_sat(a, b)) };
        let expected: [i16; 8] = [i16::MIN, i16::MAX, -1, 16384, 12345, -20000, 0, 32767]
            .into_iter()
            .zip([i16::MIN, i16::MAX, 1, 16384, 20000, 15000, 32767, -32768])
            .map(|(x, y)| {
                (((i32::from(x) * i32::from(y)) + 0x4000) >> 15).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
            })
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        assert_eq!(got, expected);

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
