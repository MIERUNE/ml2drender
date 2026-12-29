//! Portable four-lane drawing operations.

use fearless_simd::prelude::*;
use fearless_simd::{f32x4, i32x4, u8x16, u32x4};

#[cfg(any(
    test,
    all(target_arch = "wasm32", target_feature = "simd128"),
    any(all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"), target_arch = "x86_64")
))]
#[inline(always)]
pub(super) fn line_alpha<S: Simd>(
    [round, up]: [f32x4<S>; 2],
    outset: f32x4<S>,
    inset: f32x4<S>,
    blur: f32x4<S>,
) -> f32x4<S> {
    let distance = (round * round + up * up).sqrt() * outset;
    (distance - inset).min_precise(outset - distance) / blur
}

#[inline(always)]
pub(super) fn clamp01<S: Simd>(simd: S, x: f32x4<S>) -> f32x4<S> {
    let zero = f32x4::splat(simd, 0.0);
    let one = f32x4::splat(simd, 1.0);
    let x = x.simd_lt(zero).select(zero, x);
    x.simd_gt(one).select(one, x)
}

#[cfg(any(
    test,
    all(target_arch = "wasm32", target_feature = "simd128"),
    any(all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"), target_arch = "x86_64")
))]
/// Blend four pixels whose source channels are already in 0..=1.
#[inline(always)]
pub(super) fn blend<S: Simd>(simd: S, dest: &mut [[u8; 4]; 4], color: [f32x4<S>; 4], keep: fearless_simd::mask32x4<S>) {
    let flat: [u32; 4] = dest.map(u32::from_le_bytes);
    let dest4 = u32x4::from_slice(simd, &flat);
    let f255 = f32x4::splat(simd, 255.0);
    let one = f32x4::splat(simd, 1.0);
    let inv = one - color[3];
    let all_opaque = (color[3].simd_ge(one) | !keep).all_true();
    let mut out = u32x4::splat(simd, 0);
    for (channel, src) in color.into_iter().enumerate() {
        let shift = (channel * 8) as u32;
        let value = if all_opaque {
            src * f255
        } else {
            let dst = ((dest4 >> shift) & u32x4::splat(simd, 255)).to_float::<f32x4<S>>();
            // In mixed groups the destination term is zero in opaque lanes.
            src * f255 + dst * inv
        };
        let bytes = round_bytes(simd, value);
        out |= bytes << shift;
    }
    let res = keep.select(out, dest4);
    *dest = res.to_array().map(u32::to_le_bytes);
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

/// Screen interpolated atmospheric scattering over opaque ground.
/// Keep the span-relative index so each lane rounds like the scalar tail.
pub(super) fn screen_atmosphere<S: Simd>(simd: S, chunks: &mut [[[u8; 4]; 4]], a: [f32; 4], step: [f32; 4]) {
    let full = f32x4::splat(simd, 255.);
    let mask = u32x4::splat(simd, 255);
    let lanes = f32x4::from_slice(simd, &[0., 1., 2., 3.]);
    for (j, chunk) in chunks.iter_mut().enumerate() {
        let rgba = u32x4::from_slice(simd, &chunk.map(u32::from_le_bytes));
        let mut out = u32x4::splat(simd, 0xff00_0000);
        let i = lanes + f32x4::splat(simd, (j * 4) as f32);
        for c in 0..3 {
            let shift = c as u32 * 8;
            let dst = ((rgba >> shift) & mask).to_float::<f32x4<S>>();
            let scatter = f32x4::splat(simd, a[c]) + i * f32x4::splat(simd, step[c]);
            out |= round_bytes(simd, dst + (full - dst) * scatter) << shift;
        }
        *chunk = out.to_array().map(u32::to_le_bytes);
    }
}

/// One pixel per vector, with RGBA in consecutive lanes.
#[inline(always)]
pub(super) fn blend_pixel<S: Simd>(simd: S, dest: [u8; 4], color: [f32; 4]) -> [u8; 4] {
    let scale = f32x4::splat(simd, 255.0);
    let src = clamp01(simd, f32x4::from_slice(simd, &color));
    let result = if color[3] >= 1.0 {
        src * scale
    } else {
        let inv = f32x4::splat(simd, 1.0 - color[3].clamp(0.0, 1.0));
        let dst = u32x4::from_slice(simd, &dest.map(u32::from)).to_float::<f32x4<S>>();
        src * scale + dst * inv
    };
    round_bytes(simd, result).to_array().map(|v| v as u8)
}

/// Unpack one row of a padded DEM tile into f32 elevations, four pixels at a time.
pub(super) fn dem_unpack_row<S: Simd>(simd: S, src: &[[u8; 4]], dst: &mut [f32], u: [f32; 4]) {
    let mask = u32x4::splat(simd, 255);
    let u0 = f32x4::splat(simd, u[0]);
    let u1 = f32x4::splat(simd, u[1]);
    let u2 = f32x4::splat(simd, u[2]);
    let u3 = f32x4::splat(simd, u[3]);
    let (src_g, src_rem) = src.as_chunks::<4>();
    let (dst_g, dst_rem) = dst.as_chunks_mut::<4>();
    for (sg, dg) in src_g.iter().zip(dst_g) {
        let rgba = u32x4::from_slice(simd, &sg.map(u32::from_le_bytes));
        let r = (rgba & mask).to_float::<f32x4<S>>();
        let g = ((rgba >> 8) & mask).to_float::<f32x4<S>>();
        let b = ((rgba >> 16) & mask).to_float::<f32x4<S>>();
        let el = r * u0 + g * u1 + b * u2 - u3;
        *dg = el.to_array();
    }
    for (p, slot) in src_rem.iter().zip(dst_rem) {
        *slot = p[0] as f32 * u[0] + p[1] as f32 * u[1] + p[2] as f32 * u[2] - u[3];
    }
}

/// Compute one row of `hillshadePrepare` Sobel slopes, four pixels at a time.
pub(super) fn dem_slope_row<S: Simd>(simd: S, r0: &[f32], r1: &[f32], r2: &[f32], dst: &mut [[u8; 4]], scale: f32) {
    let scale_v = f32x4::splat(simd, scale);
    let inv8 = f32x4::splat(simd, 0.125);
    let bias = f32x4::splat(simd, 128.0 / 255.0);
    let f255 = f32x4::splat(simd, 255.0);
    let hi = u32x4::splat(simd, 0xffff_0000);
    let (dst_g, dst_rem) = dst.as_chunks_mut::<4>();
    let mut col = 0;
    for dg in dst_g {
        let a = f32x4::from_slice(simd, &r0[col..col + 4]);
        let b = f32x4::from_slice(simd, &r0[col + 1..col + 5]);
        let c = f32x4::from_slice(simd, &r0[col + 2..col + 6]);
        let d = f32x4::from_slice(simd, &r1[col..col + 4]);
        let f = f32x4::from_slice(simd, &r1[col + 2..col + 6]);
        let g = f32x4::from_slice(simd, &r2[col..col + 4]);
        let h = f32x4::from_slice(simd, &r2[col + 1..col + 5]);
        let i = f32x4::from_slice(simd, &r2[col + 2..col + 6]);
        let dx = ((c + f + f + i) - (a + d + d + g)) * scale_v;
        let dy = ((g + h + h + i) - (a + b + b + c)) * scale_v;
        let ux = round_bytes(simd, clamp01(simd, dx * inv8 + bias) * f255);
        let uy = round_bytes(simd, clamp01(simd, dy * inv8 + bias) * f255);
        *dg = (ux | (uy << 8) | hi).to_array().map(u32::to_le_bytes);
        col += 4;
    }
    let unorm = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    for slot in dst_rem {
        let (a, b, c) = (r0[col], r0[col + 1], r0[col + 2]);
        let (d, f) = (r1[col], r1[col + 2]);
        let (g, h, i) = (r2[col], r2[col + 1], r2[col + 2]);
        let dx = ((c + f + f + i) - (a + d + d + g)) * scale;
        let dy = ((g + h + h + i) - (a + b + b + c)) * scale;
        *slot = [unorm(dx * 0.125 + 128.0 / 255.0), unorm(dy * 0.125 + 128.0 / 255.0), 255, 255];
        col += 1;
    }
}

/// Write a constant color to pixels that pass the opaque depth test without updating depth.
pub(super) fn replace_run<S: Simd>(simd: S, pixels: &mut [[u8; 4]], depth: &[u8], layer: u8, color: [u8; 4]) {
    let threshold = u8x16::splat(simd, layer);
    let (pixel_blocks, tail) = pixels.as_chunks_mut::<16>();
    let (depth_blocks, depth_tail) = depth.as_chunks::<16>();
    for (pixels, depth) in pixel_blocks.iter_mut().zip(depth_blocks) {
        let visible = u8x16::from_slice(simd, depth).simd_le(threshold);
        if visible.all_true() {
            *pixels = [color; 16];
        } else if visible.any_true() {
            for (pixel, &depth) in pixels.iter_mut().zip(depth) {
                if depth <= layer {
                    *pixel = color;
                }
            }
        }
    }
    for (pixel, &depth) in tail.iter_mut().zip(depth_tail) {
        if depth <= layer {
            *pixel = color;
        }
    }
}

/// Blend a constant color `count` times over an unmasked run, respecting optional occlusion.
pub(super) fn blend_run<S: Simd>(
    simd: S,
    pixels: &mut [[u8; 4]],
    occ: Option<(&[u8], u8)>,
    color: [f32; 4],
    count: usize,
) {
    let c = color.map(|v| v.clamp(0.0, 1.0));
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::*;
        let _ = simd;
        // Fixed-point Q7/Q15 integer SrcOver: blends 4 RGBA pixels in 2 `i16x8` vectors via
        // `i16x8_q15mulr_sat` instead of unpacking to 4 `f32x4` channel vectors.
        let inv = 1.0 - c[3];
        let inv_q15 = (inv * 32768.0).round().clamp(0.0, 32767.0) as i16;
        let inv_v = i16x8_splat(std::hint::black_box(inv_q15));
        let s: [i16; 4] = c.map(|v| (v * 255.0 * 128.0).round() as i16 + 64);
        let src_bias = i16x8(s[0], s[1], s[2], s[3], s[0], s[1], s[2], std::hint::black_box(s[3]));
        let (dst_g, dst_rem) = pixels.as_chunks_mut::<4>();
        if let Some((depth, layer)) = occ {
            let layer_v = u32x4_splat(u32::from(layer));
            let (occ_g, occ_rem) = depth.as_chunks::<4>();
            for (dg, og) in dst_g.iter_mut().zip(occ_g) {
                let packed = u32::from_le_bytes(*og);
                let occ4 = u32x4_extend_low_u16x8(u16x8_extend_low_u8x16(u32x4_splat(packed)));
                let keep = u32x4_le(occ4, layer_v);
                if !v128_any_true(keep) {
                    continue;
                }
                // SAFETY: `dg` is `&mut [[u8; 4]; 4]` (16 contiguous bytes); `v128_load`/`v128_store`
                // allow unaligned access in WebAssembly SIMD128.
                let orig = unsafe { v128_load(dg.as_ptr() as *const v128) };
                let mut cur = orig;
                for _ in 0..count {
                    let lo = i16x8_shl(u16x8_extend_low_u8x16(cur), 7);
                    let hi = i16x8_shl(u16x8_extend_high_u8x16(cur), 7);
                    let out_lo = u16x8_shr(i16x8_add_sat(i16x8_q15mulr_sat(lo, inv_v), src_bias), 7);
                    let out_hi = u16x8_shr(i16x8_add_sat(i16x8_q15mulr_sat(hi, inv_v), src_bias), 7);
                    cur = u8x16_narrow_i16x8(out_lo, out_hi);
                }
                unsafe { v128_store(dg.as_mut_ptr() as *mut v128, v128_bitselect(cur, orig, keep)) };
            }
            for (dp, &d) in dst_rem.iter_mut().zip(occ_rem) {
                if d <= layer {
                    for _ in 0..count {
                        *dp = blend_pixel(simd, *dp, c);
                    }
                }
            }
        } else {
            for dg in dst_g {
                // SAFETY: `dg` is 16 contiguous bytes; Wasm SIMD loads/stores support unaligned addresses.
                let mut cur = unsafe { v128_load(dg.as_ptr() as *const v128) };
                for _ in 0..count {
                    let lo = i16x8_shl(u16x8_extend_low_u8x16(cur), 7);
                    let hi = i16x8_shl(u16x8_extend_high_u8x16(cur), 7);
                    let out_lo = u16x8_shr(i16x8_add_sat(i16x8_q15mulr_sat(lo, inv_v), src_bias), 7);
                    let out_hi = u16x8_shr(i16x8_add_sat(i16x8_q15mulr_sat(hi, inv_v), src_bias), 7);
                    cur = u8x16_narrow_i16x8(out_lo, out_hi);
                }
                unsafe { v128_store(dg.as_mut_ptr() as *mut v128, cur) };
            }
            for dp in dst_rem {
                for _ in 0..count {
                    *dp = blend_pixel(simd, *dp, c);
                }
            }
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let src = c.map(|v| f32x4::splat(simd, v));
        let (dst_g, dst_rem) = pixels.as_chunks_mut::<4>();
        if let Some((depth, layer)) = occ {
            let layer_v = u32x4::splat(simd, u32::from(layer));
            let (occ_g, occ_rem) = depth.as_chunks::<4>();
            for (dg, og) in dst_g.iter_mut().zip(occ_g) {
                let keep = u32x4::from_slice(simd, &og.map(u32::from)).simd_le(layer_v);
                if !keep.any_true() {
                    continue;
                }
                for _ in 0..count {
                    blend(simd, dg, src, keep);
                }
            }
            for (dp, &d) in dst_rem.iter_mut().zip(occ_rem) {
                if d <= layer {
                    for _ in 0..count {
                        *dp = blend_pixel(simd, *dp, c);
                    }
                }
            }
        } else {
            let all = f32x4::splat(simd, 0.0).simd_eq(f32x4::splat(simd, 0.0));
            for dg in dst_g {
                for _ in 0..count {
                    blend(simd, dg, src, all);
                }
            }
            for dp in dst_rem {
                for _ in 0..count {
                    *dp = blend_pixel(simd, *dp, c);
                }
            }
        }
    }
}

/// Write a constant color and depth to pixels that pass the opaque depth test.
pub(super) fn cover_run<S: Simd>(simd: S, pixels: &mut [[u8; 4]], depth: &mut [u8], layer: u8, color: [u8; 4]) {
    let threshold = u8x16::splat(simd, layer);
    let (pixel_blocks, tail) = pixels.as_chunks_mut::<16>();
    let (depth_blocks, depth_tail) = depth.as_chunks_mut::<16>();
    for (pixels, depth) in pixel_blocks.iter_mut().zip(depth_blocks) {
        let visible = u8x16::from_slice(simd, depth).simd_le(threshold);
        if visible.all_true() {
            *pixels = [color; 16];
            *depth = [layer; 16];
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

#[cfg(any(
    test,
    all(target_arch = "wasm32", target_feature = "simd128"),
    any(all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"), target_arch = "x86_64")
))]
/// SIMD fast path for `Target::composite` with `LayerBlend::Normal` and `opacity` in `0.0..=1.0`.
pub(super) fn composite_normal<S: Simd>(
    simd: S,
    dest: &mut [[u8; 4]],
    src: &[[u8; 4]],
    occ: Option<(&[u8], u8)>,
    opacity: f32,
) {
    let zero = u32x4::splat(simd, 0);
    let zero_f = f32x4::splat(simd, 0.0);
    let mask255 = u32x4::splat(simd, 255);
    let f255 = f32x4::splat(simd, 255.0);
    let op = f32x4::splat(simd, opacity);
    let full_opacity = opacity == 1.0;
    let layer_v = occ.map(|(_, layer)| u32x4::splat(simd, u32::from(layer)));

    let (dst_g, dst_rem) = dest.as_chunks_mut::<4>();
    let (src_g, src_rem) = src.as_chunks::<4>();
    let (occ_g, occ_rem) = match occ {
        Some((o, _)) => {
            let (g, r) = o.as_chunks::<4>();
            (Some(g), Some(r))
        }
        None => (None, None),
    };
    let mut memo_src = u32x4::splat(simd, 0);
    let mut memo_dst = u32x4::splat(simd, 0);
    let mut memo_out = [[0u8; 4]; 4];
    let mut memo_valid = false;
    for (gi, (dg, sg)) in dst_g.iter_mut().zip(src_g).enumerate() {
        let src4 = u32x4::from_slice(simd, &sg.map(u32::from_le_bytes));
        let alpha_u32 = src4 >> 24;
        let mut keep = alpha_u32.simd_ne(zero);
        if !keep.any_true() {
            continue;
        }
        if let (Some(og), Some(lv)) = (occ_g, layer_v) {
            let occ4 = u32x4::from_slice(simd, &og[gi].map(u32::from));
            keep &= occ4.simd_le(lv);
            if !keep.any_true() {
                continue;
            }
        }
        if full_opacity && (alpha_u32.simd_eq(mask255) & keep).all_true() {
            *dg = *sg;
            continue;
        }
        let all_keep = keep.all_true();
        let dst4 = u32x4::from_slice(simd, &dg.map(u32::from_le_bytes));
        if all_keep && memo_valid && src4.simd_eq(memo_src).all_true() && dst4.simd_eq(memo_dst).all_true() {
            *dg = memo_out;
            continue;
        }
        let color = [0, 1, 2, 3].map(|ch| {
            let shift = (ch * 8) as u32;
            ((src4 >> shift) & mask255).to_float::<f32x4<S>>() / f255 * op
        });
        keep &= color[3].simd_gt(zero_f);
        if !keep.any_true() {
            continue;
        }
        blend(simd, dg, color, keep);
        if all_keep {
            memo_src = src4;
            memo_dst = dst4;
            memo_out = *dg;
            memo_valid = true;
        }
    }
    for (i, (dp, sp)) in dst_rem.iter_mut().zip(src_rem).enumerate() {
        if sp[3] == 0 || occ_rem.is_some_and(|o| o[i] > occ.unwrap().1) {
            continue;
        }
        let s = sp.map(|c| c as f32 / 255.0 * opacity);
        if s[3] == 0.0 {
            continue;
        }
        *dp = blend_pixel(simd, *dp, s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_alpha_matches_scalar_at_caps_and_edges() {
        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
            let splat = |x| f32x4::splat(simd, x);
            for (outset, inset, blur) in [(2.5f32, 0.0, 1.0), (5.25, 1.25, 0.75)] {
                for round in [0.0f32, 0.5, 1.0] {
                    let up = [-1.0f32, 0.0, 0.25, 1.0f32.next_down()];
                    let actual = line_alpha(
                        [splat(round), f32x4::from_slice(simd, &up)],
                        splat(outset), splat(inset - blur), splat(blur),
                    );
                    let expected = up.map(|y| {
                        let d = (round * round + y * y).sqrt() * outset;
                        (d - (inset - blur)).min(outset - d) / blur
                    });
                    assert_eq!(actual.to_array().map(f32::to_bits), expected.map(f32::to_bits));
                }
            }
        });
    }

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
    #[test]
    fn blend_matches_scalar_with_masked_lanes_and_saturation() {
        let mut dest = [[255, 14, 240, 255], [58, 63, 72, 180], [10, 74, 36, 170], [0; 4]];
        let colors = [[0.8, 0.0, 0.9, 0.15], [0.1, 0.4, 0.2, 0.5], [0.9, 0.7, 0.3, 1.0], [0.5 / 255.0, 0.0, 0.0, 0.0]];
        // Both SIMD layouts share the byte conversion, so compare each to scalar arithmetic.
        let mut expected = dest;
        for (i, color) in colors.into_iter().enumerate() {
            let inv = 1.0 - color[3];
            let pixel = std::array::from_fn(|channel| {
                let value = color[channel] + dest[i][channel] as f32 / 255.0 * inv;
                (value * 255.0).round() as u8
            });
            assert_eq!(super::super::raster::blend_pixel(dest[i], color), pixel);
            if i != 1 {
                expected[i] = pixel;
            }
        }
        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
            let mask = u32x4::from_slice(simd, &[1, 0, 1, 1]).simd_gt(u32x4::splat(simd, 0));
            let channels = [0, 1, 2, 3].map(|c| f32x4::from_slice(simd, &colors.map(|rgba| rgba[c])));
            blend(simd, &mut dest, channels, mask);
        });
        assert_eq!(dest, expected);
    }

    #[test]
    fn composite_normal_matches_scalar_across_opacity_occlusion_and_tails() {
        let len = 37;
        let src: Vec<[u8; 4]> = (0..len)
            .map(|i| match i % 6 {
                0 => [0, 0, 0, 0],
                1 => [255, 128, 64, 255],
                2 => [120, 60, 30, 128],
                3 => [1, 1, 1, 1],
                4 => [200, 180, 100, 220],
                _ => [0, 255, 0, 255],
            })
            .collect();
        let base_dst: Vec<[u8; 4]> = (0..len)
            .map(|i| [(i * 19 % 256) as u8, (i * 43 % 256) as u8, (i * 71 % 256) as u8, ((i * 37) % 256) as u8])
            .collect();
        let occ: Vec<u8> = (0..len).map(|i| (i % 5) as u8).collect();
        for opacity in [1.0f32, 0.5, 0.25, 1e-38] {
            for use_occ in [false, true] {
                let mut actual = base_dst.clone();
                let mut expected = base_dst.clone();
                let layer = 2u8;
                for (i, p) in src.iter().enumerate() {
                    if p[3] == 0 || (use_occ && occ[i] > layer) {
                        continue;
                    }
                    let s = p.map(|c| c as f32 / 255.0 * opacity);
                    if s[3] == 0.0 {
                        continue;
                    }
                    expected[i] = super::super::raster::blend_pixel(expected[i], s);
                }
                fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                    composite_normal(simd, &mut actual, &src, use_occ.then_some((occ.as_slice(), layer)), opacity);
                });
                assert_eq!(actual, expected, "opacity={opacity} use_occ={use_occ}");
            }
        }
    }

    #[test]
    fn replace_run_and_blend_run_match_scalar_across_lengths_counts_and_occlusion() {
        let base_dst: Vec<[u8; 4]> = (0..37)
            .map(|i| [(i * 23 % 256) as u8, (i * 41 % 256) as u8, (i * 67 % 256) as u8, ((i * 29 + 17) % 256) as u8])
            .collect();
        let occ: Vec<u8> = (0..37).map(|i| (i % 5) as u8).collect();
        let layer = 2u8;
        let fill_px = [10, 20, 30, 255];

        for len in [0, 1, 3, 4, 15, 16, 17, 37] {
            let mut actual = base_dst[..len].to_vec();
            let mut expected = base_dst[..len].to_vec();
            for (p, &d) in expected.iter_mut().zip(&occ[..len]) {
                if d <= layer {
                    *p = fill_px;
                }
            }
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                replace_run(simd, &mut actual, &occ[..len], layer, fill_px);
            });
            assert_eq!(actual, expected, "replace_run len={len}");

            for color in [[0.2, 0.4, 0.6, 0.5], [0.9, 0.1, 0.3, 0.15], [1.2, -0.1, 0.5, 1.0], [0.0, 0.0, 0.0, 0.0]] {
                for count in [1, 3] {
                    for use_occ in [false, true] {
                        let mut actual = base_dst[..len].to_vec();
                        let mut expected = base_dst[..len].to_vec();
                        for _ in 0..count {
                            for (i, p) in expected.iter_mut().enumerate() {
                                if !use_occ || occ[i] <= layer {
                                    *p = super::super::raster::blend_pixel(*p, color);
                                }
                            }
                        }
                        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                            blend_run(
                                simd,
                                &mut actual,
                                use_occ.then_some((&occ[..len], layer)),
                                color,
                                count,
                            );
                        });
                        assert_eq!(actual, expected, "blend_run len={len} count={count} use_occ={use_occ}");
                    }
                }
            }
        }
    }
}
