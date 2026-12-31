//! VP8 intra frames for still WebP images (RFC 6386).
mod color;
mod decode;
mod encode;
mod entropy;
mod filter;
mod predict;
mod tables;

use crate::filled;
pub(crate) use decode::decode;
pub use encode::encode_lossy_rgba8;

type Block = [i32; 16];
// Quantized coefficients. The largest is 16320 / 8, in Y2.
type Levels = [i16; 16];
type Quant = [[i32; 2]; 3];

fn quantizer(base: i32, delta: [i32; 5]) -> Quant {
    let dc = |d: i32| tables::DC[(base + d).clamp(0, 127) as usize];
    let ac = |d: i32| tables::AC[(base + d).clamp(0, 127) as usize];
    [
        [dc(delta[0]), ac(0)],
        [2 * dc(delta[1]), (ac(delta[2]) * 155 / 100).max(8)],
        [dc(delta[3]).min(132), ac(delta[4])],
    ]
}

fn clip(x: i32) -> u8 {
    x.clamp(0, 255) as u8
}

// All planes include padding through the last complete macroblock. The encoder
// reconstructs the blocks touching the borders needed by later predictions.
struct Plane {
    data: Vec<u8>,
    stride: usize,
}

impl Plane {
    fn new(w: usize, h: usize) -> Option<Self> {
        Some(Self { data: filled(w.checked_mul(h)?, 0)?, stride: w })
    }

    fn sample(&self, x: usize, y: usize) -> i32 {
        self.data[y * self.stride + x].into()
    }

    fn add_dc(&mut self, x: usize, y: usize, dc: i32) {
        let delta = (dc + 4) >> 3;
        for j in 0..4 {
            let start = (y + j) * self.stride + x;
            let dst = self.data[start..].first_chunk_mut::<4>().unwrap();
            for v in dst {
                *v = clip(i32::from(*v) + delta);
            }
        }
    }

    #[cfg(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )
    ))]
    #[inline(always)]
    fn add_ac_simd<S: fearless_simd::Simd>(&mut self, simd: S, x: usize, y: usize, coeff: Block) {
        use fearless_simd::{i32x4, prelude::*, u8x16, u32x4};
        let (o0, o1, o2, o3) = inverse_ac_simd(simd, coeff);
        let stride = self.stride;
        let base_idx = y * stride + x;
        let d0 = *self.data[base_idx..].first_chunk::<4>().unwrap();
        let d1 = *self.data[base_idx + stride..].first_chunk::<4>().unwrap();
        let d2 = *self.data[base_idx + 2 * stride..].first_chunk::<4>().unwrap();
        let d3 = *self.data[base_idx + 3 * stride..].first_chunk::<4>().unwrap();
        let dw = [u32::from_le_bytes(d0), u32::from_le_bytes(d1), u32::from_le_bytes(d2), u32::from_le_bytes(d3)];
        let d16 = u8x16::from_bytes(u32x4::from_slice(simd, &dw).to_bytes());
        let (d_lo, d_hi) = d16.widen();
        let (p0, p1) = d_lo.widen();
        let (p2, p3) = d_hi.widen();
        let zero = i32x4::splat(simd, 0);
        let c255 = i32x4::splat(simd, 255);
        let s0 = (i32x4::from_bytes(p0.to_bytes()) + o0).max(zero).min(c255);
        let s1 = (i32x4::from_bytes(p1.to_bytes()) + o1).max(zero).min(c255);
        let s2 = (i32x4::from_bytes(p2.to_bytes()) + o2).max(zero).min(c255);
        let s3 = (i32x4::from_bytes(p3.to_bytes()) + o3).max(zero).min(c255);
        let lo16 = u32x4::from_bytes(s0.to_bytes()).narrow(u32x4::from_bytes(s1.to_bytes()));
        let hi16 = u32x4::from_bytes(s2.to_bytes()).narrow(u32x4::from_bytes(s3.to_bytes()));
        let out_w = u32x4::from_bytes(lo16.narrow(hi16).to_bytes()).to_array();
        self.data[base_idx..base_idx + 4].copy_from_slice(&out_w[0].to_le_bytes());
        self.data[base_idx + stride..base_idx + stride + 4].copy_from_slice(&out_w[1].to_le_bytes());
        self.data[base_idx + 2 * stride..base_idx + 2 * stride + 4].copy_from_slice(&out_w[2].to_le_bytes());
        self.data[base_idx + 3 * stride..base_idx + 3 * stride + 4].copy_from_slice(&out_w[3].to_le_bytes());
    }

    fn add_ac(&mut self, x: usize, y: usize, coeff: Block) {
        #[cfg(all(
            feature = "simd",
            any(
                all(target_arch = "wasm32", target_feature = "simd128"),
                all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
                target_arch = "x86_64"
            )
        ))]
        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
            self.add_ac_simd(simd, x, y, coeff);
        });
        #[cfg(not(all(
            feature = "simd",
            any(
                all(target_arch = "wasm32", target_feature = "simd128"),
                all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
                target_arch = "x86_64"
            )
        )))]
        {
            let residual = inverse(coeff, false);
            for (j, row) in residual.as_chunks::<4>().0.iter().enumerate() {
                let start = (y + j) * self.stride + x;
                let dst = self.data[start..].first_chunk_mut::<4>().unwrap();
                for i in 0..4 {
                    dst[i] = clip(i32::from(dst[i]) + row[i]);
                }
            }
        }
    }
}

fn planes(cols: usize, rows: usize) -> Option<[Plane; 3]> {
    let new = |n| Plane::new(cols * n, rows * n);
    Some([new(16)?, new(8)?, new(8)?])
}

#[derive(Default, Clone, Copy)]
struct Context {
    modes: [usize; 4],
    // One Y2, four Y and two each for U and V along a macroblock edge.
    nonzero: [u8; 9],
}

#[inline(always)]
fn transpose4x4(m: [[i32; 4]; 4]) -> [[i32; 4]; 4] {
    [
        [m[0][0], m[1][0], m[2][0], m[3][0]],
        [m[0][1], m[1][1], m[2][1], m[3][1]],
        [m[0][2], m[1][2], m[2][2], m[3][2]],
        [m[0][3], m[1][3], m[2][3], m[3][3]],
    ]
}

fn walsh([a, b, c, d]: [i32; 4]) -> [i32; 4] {
    [a + b + c + d, a + b - c - d, a - b - c + d, a - b + c - d]
}

fn inverse_walsh(mut coeff: Block) -> Block {
    for _ in 0..2 {
        let mut next = [0; 16];
        for i in 0..4 {
            let line = std::array::from_fn(|j| coeff[i + 4 * j]);
            next[4 * i..4 * i + 4].copy_from_slice(&walsh(line));
        }
        coeff = next;
    }
    coeff.map(|n| (n + 3) >> 3)
}

#[cfg(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )
))]
#[inline(always)]
pub(super) fn transpose4x4_i32<S: fearless_simd::Simd>(
    r0: fearless_simd::i32x4<S>,
    r1: fearless_simd::i32x4<S>,
    r2: fearless_simd::i32x4<S>,
    r3: fearless_simd::i32x4<S>,
) -> (fearless_simd::i32x4<S>, fearless_simd::i32x4<S>, fearless_simd::i32x4<S>, fearless_simd::i32x4<S>) {
    use fearless_simd::{i32x4, prelude::*, u64x2};
    let p0 = u64x2::from_bytes(r0.zip_low(r1).to_bytes());
    let p1 = u64x2::from_bytes(r0.zip_high(r1).to_bytes());
    let p2 = u64x2::from_bytes(r2.zip_low(r3).to_bytes());
    let p3 = u64x2::from_bytes(r2.zip_high(r3).to_bytes());
    (
        i32x4::from_bytes(p0.zip_low(p2).to_bytes()),
        i32x4::from_bytes(p0.zip_high(p2).to_bytes()),
        i32x4::from_bytes(p1.zip_low(p3).to_bytes()),
        i32x4::from_bytes(p1.zip_high(p3).to_bytes()),
    )
}

#[cfg(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )
))]
#[cold]
#[inline(never)]
fn inverse_ac_slow<S: fearless_simd::Simd>(
    simd: S,
    coeff: Block,
) -> (fearless_simd::i32x4<S>, fearless_simd::i32x4<S>, fearless_simd::i32x4<S>, fearless_simd::i32x4<S>) {
    use fearless_simd::{i32x4, prelude::*};
    let out = inverse(coeff, false);
    (
        i32x4::from_slice(simd, &out[0..4]),
        i32x4::from_slice(simd, &out[4..8]),
        i32x4::from_slice(simd, &out[8..12]),
        i32x4::from_slice(simd, &out[12..16]),
    )
}

#[cfg(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )
))]
#[inline(always)]
fn inverse_ac_simd<S: fearless_simd::Simd>(
    simd: S,
    coeff: Block,
) -> (fearless_simd::i32x4<S>, fearless_simd::i32x4<S>, fearless_simd::i32x4<S>, fearless_simd::i32x4<S>) {
    use fearless_simd::{i32x4, prelude::*};
    let r0 = i32x4::from_slice(simd, &coeff[0..4]);
    let r1 = i32x4::from_slice(simd, &coeff[4..8]);
    let r2 = i32x4::from_slice(simd, &coeff[8..12]);
    let r3 = i32x4::from_slice(simd, &coeff[12..16]);
    // Every pass-1/pass-2 product fits in signed i32 when all coefficients are in -8192..=8191.
    let off = i32x4::splat(simd, 8192);
    let mask = i32x4::splat(simd, !0x3fff);
    let bad = ((r0 + off) | (r1 + off) | (r2 + off) | (r3 + off)) & mask;
    let b = bad.to_array();
    if (b[0] | b[1] | b[2] | b[3]) != 0 {
        return inverse_ac_slow(simd, coeff);
    }
    let c35468 = i32x4::splat(simd, 35468);
    let c20091 = i32x4::splat(simd, 20091);
    let c4 = i32x4::splat(simd, 4);

    let p = r1 + ((r1 * c20091) >> 16) + ((r3 * c35468) >> 16);
    let q = ((r1 * c35468) >> 16) - (r3 + ((r3 * c20091) >> 16));
    let ac0 = r0 + r2;
    let ac1 = r0 - r2;
    let (t0, t1, t2, t3) = transpose4x4_i32(ac0 + p, ac1 + q, ac1 - q, ac0 - p);

    let p = t1 + ((t1 * c20091) >> 16) + ((t3 * c35468) >> 16);
    let q = ((t1 * c35468) >> 16) - (t3 + ((t3 * c20091) >> 16));
    let ac0 = t0 + t2 + c4;
    let ac1 = t0 - t2 + c4;
    transpose4x4_i32((ac0 + p) >> 3, (ac1 + q) >> 3, (ac1 - q) >> 3, (ac0 - p) >> 3)
}

// The inverse transform goes down columns first. Each pass also transposes.
// Widen the fixed-point products for the largest legal coefficient magnitudes.
fn inverse(mut coeff: Block, y2: bool) -> Block {
    if y2 {
        return inverse_walsh(coeff);
    }
    for _ in 0..2 {
        let mut next = [0; 16];
        for i in 0..4 {
            let [a, b, c, d] = std::array::from_fn(|j| coeff[i + 4 * j]);
            let sin = |n: i32| ((i64::from(n) * 35468) >> 16) as i32;
            let cos = |n: i32| n + ((i64::from(n) * 20091) >> 16) as i32;
            let p = cos(b) + sin(d);
            let q = sin(b) - cos(d);
            next[4 * i..4 * i + 4].copy_from_slice(&[a + c + p, a - c + q, a - c - q, a + c - p]);
        }
        coeff = next;
    }
    coeff.map(|n| (n + 4) >> 3)
}

#[cfg(all(
    test,
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )
))]
#[test]
fn inverse_ac_simd_matches_scalar() {
    use fearless_simd::prelude::*;
    let mut state = 0xfeed_face_cafe_beefu64;
    let mut next = |bound: i32| {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((state >> 33) as i32).rem_euclid(2 * bound + 1) - bound
    };
    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
        for case in 0..4096 {
            let input: Block = match case {
                0 => [8191; 16],
                1 => [-8192; 16],
                2 => std::array::from_fn(|i| if (i + i / 4) % 2 == 0 { 8191 } else { -8192 }),
                3 => [8192; 16],
                4 => [-8193; 16],
                5 => std::array::from_fn(|i| if i == 15 { 300_000 } else { -300_000 }),
                6 => std::array::from_fn(|i| if i == 0 { i32::MAX - 10 } else { 0 }),
                7 => std::array::from_fn(|i| if i == 0 { i32::MIN + 10 } else { 0 }),
                _ if case % 32 == 0 => std::array::from_fn(|_| next(300_000)),
                _ => std::array::from_fn(|_| next(8191)),
            };
            let expected = inverse(input, false);
            let (o0, o1, o2, o3) = inverse_ac_simd(simd, input);
            let mut got = [0i32; 16];
            got[0..4].copy_from_slice(&o0.to_array());
            got[4..8].copy_from_slice(&o1.to_array());
            got[8..12].copy_from_slice(&o2.to_array());
            got[12..16].copy_from_slice(&o3.to_array());
            assert_eq!(got, expected, "case {case} input={input:?}");
        }
    });
}
