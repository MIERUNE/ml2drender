//! Portable four-lane drawing operations.

use fearless_simd::prelude::*;
use fearless_simd::{f32x4, i32x4, u16x8, u32x4};

#[inline(always)]
pub(super) fn clamp01<S: Simd>(simd: S, x: f32x4<S>) -> f32x4<S> {
    let zero = f32x4::splat(simd, 0.0);
    let one = f32x4::splat(simd, 1.0);
    let x = x.simd_lt(zero).select(zero, x);
    x.simd_gt(one).select(one, x)
}

/// Round nonnegative channels half up, saturating to the RGBA8 range.
#[inline(always)]
fn round_bytes<S: Simd>(simd: S, value: f32x4<S>) -> u32x4<S> {
    // Adding 0.5 itself rounds its f32 predecessor up to 1. Instead add the
    // predecessor: at 0.5 the sum is a tie that rounds to 1 (even), at every
    // larger half-integer it rounds to the next integer too. The float just
    // below each threshold stays below it after addition and truncation.
    let biased = value + f32x4::splat(simd, 0.5_f32.next_down());
    biased.to_int_precise::<i32x4<S>>().min(i32x4::splat(simd, 255)).bitcast::<u32x4<S>>()
}

/// One pixel per vector, with RGBA in consecutive lanes.
#[inline(always)]
pub(super) fn blend_pixel<S: Simd>(simd: S, dest: [u8; 4], color: [f32; 4]) -> [u8; 4] {
    let scale = f32x4::splat(simd, 255.0);
    let src = clamp01(simd, f32x4::from_slice(simd, &color));
    let result = if color[3] >= 1.0 {
        src
    } else {
        let inv = f32x4::splat(simd, 1.0 - color[3].clamp(0.0, 1.0));
        let dst = u32x4::from_slice(simd, &dest.map(u32::from)).to_float::<f32x4<S>>();
        src + (dst / scale) * inv
    };
    round_bytes(simd, result * scale).to_array().map(|v| v as u8)
}

/// Write a constant color and depth to pixels that pass the opaque depth test.
pub(super) fn cover_run<S: Simd>(simd: S, pixels: &mut [[u8; 4]], depth: &mut [u16], layer: u16, color: [u8; 4]) {
    let threshold = u16x8::splat(simd, layer);
    let (pixel_blocks, tail) = pixels.as_chunks_mut::<8>();
    let (depth_blocks, depth_tail) = depth.as_chunks_mut::<8>();
    for (pixels, depth) in pixel_blocks.iter_mut().zip(depth_blocks) {
        let visible = u16x8::from_slice(simd, depth).simd_le(threshold);
        if visible.all_true() {
            *pixels = [color; 8];
            *depth = [layer; 8];
        } else if visible.any_true() {
            for (pixel, depth) in pixels.iter_mut().zip(depth) {
                if *depth <= layer {
                    *pixel = color;
                    *depth = layer;
                }
            }
        }
    }
    for (pixel, depth) in tail.iter_mut().zip(depth_tail) {
        if *depth <= layer {
            *pixel = color;
            *depth = layer;
        }
    }
}

/// Skip blocks of opaque or transparent pixels. Adding one to the high
/// byte wraps 255 to zero, so only partial alpha sets one of its top seven bits.
pub(super) fn unpremultiply<S: Simd>(simd: S, pixels: &mut [[u8; 4]]) {
    let increment = u32x4::splat(simd, 1 << 24);
    let mask = u32x4::splat(simd, 0xfe00_0000);
    let zero = u32x4::splat(simd, 0);
    let (blocks, tail) = pixels.as_chunks_mut::<16>();
    for block in blocks {
        let mut bits = zero;
        for group in block.as_chunks::<4>().0 {
            bits |= u32x4::from_slice(simd, &group.map(u32::from_le_bytes)) + increment;
        }
        if (bits & mask).simd_ne(zero).any_true() {
            super::raster::unpremultiply(block);
        }
    }
    super::raster::unpremultiply(tail);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_rounding_matches_scalar_at_every_transition() {
        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
            for n in 0..=255 {
                let half = n as f32 + 0.5;
                let values = [half.next_down(), half, half.next_up(), n as f32];
                let actual = round_bytes(simd, f32x4::from_slice(simd, &values));
                assert_eq!(actual.to_array(), values.map(|v| u32::from(v.round() as u8)), "{n}");
            }
        });
    }
}
