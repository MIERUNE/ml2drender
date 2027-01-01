//! Reverse the transforms in bitstream order, last one first.
use super::{Grid, Pixel, Reader, image};

pub(super) enum Transform {
    Predictor(Grid),
    Color(Grid),
    Green,
    Palette { width: usize, bits: usize, colors: Vec<Pixel> },
}

impl Transform {
    pub fn parse(input: &mut Reader<'_>, kind: usize, w: &mut usize, h: usize) -> Option<Self> {
        Some(match kind {
            0 => Self::Predictor(Grid::parse(input, *w, h)?),
            1 => Self::Color(Grid::parse(input, *w, h)?),
            2 => Self::Green,
            _ => {
                let count = input.read(8)? + 1;
                let mut colors = image(input, count, 1, false, false)?;
                for i in 1..count {
                    colors[i] = add(colors[i - 1], colors[i]);
                }
                let bits = match count {
                    1..=2 => 1,
                    3..=4 => 2,
                    5..=16 => 4,
                    _ => 8,
                };
                let width = *w;
                *w = width.div_ceil(8 / bits);
                Self::Palette { width, bits, colors }
            }
        })
    }

    pub fn undo(self, pixels: &mut Vec<Pixel>, w: &mut usize, h: usize) -> Option<()> {
        match self {
            Self::Predictor(grid) => predict(pixels, *w, &grid)?,
            Self::Color(grid) => {
                if grid.pixels.iter().all(|p| p[..3] == [0; 3]) {
                    return Some(());
                }
                for (y, row) in pixels.chunks_exact_mut(*w).enumerate() {
                    for (i, block) in row.chunks_mut(1 << grid.shift).enumerate() {
                        let [rb, gb, gr, _] = grid.at(i << grid.shift, y);
                        if [rb, gb, gr] == [0; 3] {
                            continue;
                        }
                        color_block(block, rb as i8, gb as i8, gr as i8);
                    }
                }
            }
            Self::Green => {
                add_green_slice(pixels);
            }
            Self::Palette { width, bits, colors } => {
                // Expand in reverse so the packed source survives until read.
                let per_byte = 8 / bits;
                pixels.try_reserve_exact(width * h - pixels.len()).ok()?;
                pixels.resize(width * h, [0; 4]);
                for y in (0..h).rev() {
                    for x in (0..width).rev() {
                        let packed = pixels[y * *w + x / per_byte][1] as usize;
                        let index = (packed >> (x % per_byte * bits)) & ((1 << bits) - 1);
                        pixels[y * width + x] = colors.get(index).copied().unwrap_or_default();
                    }
                }
                *w = width;
            }
        }
        Some(())
    }
}

// Undo subtract-green, which leaves green in place. Transparent black
// stays the only pixel that maps to transparent black.
#[inline(always)]
pub(super) fn add_green(pixel: Pixel) -> Pixel {
    let v = u32::from_le_bytes(pixel);
    let g = (v >> 8) & 0xff;
    let rb = ((v & 0xff00ff) + (g | (g << 16))) & 0xff00ff;
    ((v & 0xff00ff00) | rb).to_le_bytes()
}

fn color_block(block: &mut [Pixel], rb: i8, gb: i8, gr: i8) {
    #[inline(always)]
    fn delta(k: i8, v: u8) -> u8 {
        ((i16::from(k) * i16::from(v as i8)) >> 5) as u8
    }
    #[cfg(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )
    ))]
    {
        use fearless_simd::{i16x8, i32x4, prelude::*, u8x16, u32x4};
        let (chunks, tail) = block.as_chunks_mut::<4>();
        if !chunks.is_empty() {
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                let k_gr = i16x8::splat(simd, i16::from(gr));
                let k_gb = i16x8::splat(simd, i16::from(gb));
                let k_rb = i16x8::splat(simd, i16::from(rb));
                let mask_ff = u32x4::splat(simd, 0xff);
                let mask_b = u32x4::splat(simd, 0x00ff_0000);
                let sign_ext8 = |x: u32x4<_>| -> i16x8<_> {
                    // Sign-extend low 8 bits of each u32 lane into the even i16 lanes.
                    let s = (i32x4::from_bytes(x.to_bytes()) << 24) >> 24;
                    i16x8::from_bytes(s.to_bytes())
                };
                for chunk in chunks {
                    let bytes = chunk.as_flattened_mut();
                    let v = u32x4::from_bytes(u8x16::from_slice(simd, bytes).to_bytes());
                    let g_s = sign_ext8(v >> 8);
                    let dr = u32x4::from_bytes(((g_s * k_gr) >> 5).to_bytes()) & mask_ff;
                    let r_new = (v + dr) & mask_ff;
                    let r_s = sign_ext8(r_new);
                    let db = (u32x4::from_bytes(((g_s * k_gb) >> 5).to_bytes())
                        + u32x4::from_bytes(((r_s * k_rb) >> 5).to_bytes()))
                        & mask_ff;
                    let b_new = (v + (db << 16)) & mask_b;
                    let out = (v & u32x4::splat(simd, 0xff00_ff00)) | r_new | b_new;
                    u8x16::from_bytes(out.to_bytes()).store_slice(bytes);
                }
            });
        }
        for [r, g, b, _] in tail {
            *r = r.wrapping_add(delta(gr, *g));
            *b = b.wrapping_add(delta(gb, *g)).wrapping_add(delta(rb, *r));
        }
        return;
    }
    #[allow(unreachable_code)]
    for [r, g, b, _] in block {
        *r = r.wrapping_add(delta(gr, *g));
        *b = b.wrapping_add(delta(gb, *g)).wrapping_add(delta(rb, *r));
    }
}

fn add_green_slice(pixels: &mut [Pixel]) {
    #[cfg(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )
    ))]
    {
        use fearless_simd::{prelude::*, u8x16, u32x4};
        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
            let mask = u32x4::splat(simd, 0xff);
            let (chunks, tail) = pixels.as_chunks_mut::<4>();
            for chunk in chunks {
                let bytes = chunk.as_flattened_mut();
                let v = u8x16::from_slice(simd, bytes);
                let g = (u32x4::from_bytes(v.to_bytes()) >> 8) & mask;
                let add = u8x16::from_bytes((g | (g << 16)).to_bytes());
                (v + add).store_slice(bytes);
            }
            for pixel in tail {
                *pixel = add_green(*pixel);
            }
        });
        return;
    }
    #[allow(unreachable_code)]
    for pixel in pixels {
        *pixel = add_green(*pixel);
    }
}

// Keep byte lanes independent even when the next prediction immediately
// depends on the sum. Split off the high bits to prevent carries.
#[inline(always)]
fn add(a: Pixel, b: Pixel) -> Pixel {
    let (a, b) = (u32::from_le_bytes(a), u32::from_le_bytes(b));
    const HIGH: u32 = 0x80808080;
    (((a & !HIGH) + (b & !HIGH)) ^ ((a ^ b) & HIGH)).to_le_bytes()
}

#[inline(always)]
fn avg(a: Pixel, b: Pixel) -> Pixel {
    let (a, b) = (u32::from_le_bytes(a), u32::from_le_bytes(b));
    ((a & b) + (((a ^ b) >> 1) & 0x7f7f7f7f)).to_le_bytes()
}

// Predictors 12 and 13 carry a clamped result from one pixel to the
// next. Keep four 16-bit lanes in one register, in R, B, G, A order.
#[inline(always)]
fn clamped<const HALF: bool>(row: &mut [Pixel], top: &[Pixel], x: usize, end: usize) {
    const ONE: u64 = 0x0001000100010001;
    const MASK: u64 = ONE * 255;
    let widen = |p: Pixel| {
        let v = u32::from_le_bytes(p) as u64;
        (v | (v << 24)) & MASK
    };
    let mut left = widen(row[x - 1]);
    let mut tl = widen(top[x - 1]);
    for i in x..end {
        let t = widen(top[i]);
        // Bias by 256. Bit 8 selects an in-range sum, bit 9 saturates at 255.
        let v = if HALF {
            let mid = ((left + t) >> 1) & MASK;
            let diff = mid + ONE * 256 - tl;
            // Round a negative odd difference toward zero.
            let negative = (!diff >> 8) & ONE;
            mid + ONE * 128 + (((diff + negative) >> 1) & MASK)
        } else {
            left + (t + ONE * 256 - tl)
        };
        let select = |bit: u32| ((v >> bit) & ONE) * 255;
        let prediction = (v & select(8)) | select(9);
        left = (prediction + widen(row[i])) & MASK;
        row[i] = ((left | ((left >> 24) & 0xff00ff00)) as u32).to_le_bytes();
        tl = t;
    }
}

// Predictor 11 picks left or top, whichever is closer to
// left + top - top-left. Its choice is often clear without any distances.
#[inline(always)]
fn select(row: &mut [Pixel], top: &[Pixel], x: usize, end: usize) {
    let distance = |a: Pixel, b: Pixel| (0..4).map(|i| (i32::from(a[i]) - i32::from(b[i])).abs()).sum::<i32>();
    let mut left = row[x - 1];
    let mut corner = top[x - 1];
    for (p, &above) in row[x..end].iter_mut().zip(&top[x..end]) {
        // If one neighbor equals top-left, the other one is the prediction.
        let use_left = if above == corner {
            true
        } else if left == corner {
            false
        } else {
            distance(above, corner) < distance(left, corner)
        };
        left = add(*p, std::hint::select_unpredictable(use_left, left, above));
        *p = left;
        corner = above;
    }
}

const BLACK: Pixel = [0, 0, 0, 255];

#[inline(always)]
fn prediction(mode: u8, l: Pixel, tl: Pixel, t: Pixel, tr: Pixel) -> Pixel {
    match mode {
        0 => BLACK,
        1 => l,
        2 => t,
        3 => tr,
        4 => tl,
        5 => avg(avg(l, tr), t),
        6 => avg(l, tl),
        7 => avg(l, t),
        8 => avg(tl, t),
        9 => avg(t, tr),
        10 => avg(avg(l, tl), avg(t, tr)),
        _ => unreachable!(),
    }
}

#[inline(always)]
fn block<const MODE: u8>(row: &mut [Pixel], top: &[Pixel], x: usize, end: usize) {
    #[cfg(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )
    ))]
    if matches!(MODE, 0 | 2 | 3 | 4 | 8 | 9) {
        use fearless_simd::{prelude::*, u8x16, u32x4};
        let simd_end = if matches!(MODE, 3 | 9) { end.min(top.len().saturating_sub(1)) } else { end };
        let mut i = x;
        if simd_end.saturating_sub(i) >= 4 {
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                let half_mask = u32x4::splat(simd, 0x7f7f_7f7f);
                let black = u8x16::from_slice(simd, &[0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255]);
                let avg4 = |a: u8x16<_>, b: u8x16<_>| {
                    let xor = u32x4::from_bytes((a ^ b).to_bytes());
                    (a & b) + u8x16::from_bytes(((xor >> 1) & half_mask).to_bytes())
                };
                while i + 4 <= simd_end {
                    let cur = u8x16::from_slice(simd, row[i..i + 4].as_flattened());
                    let pred = match MODE {
                        0 => black,
                        2 => u8x16::from_slice(simd, top[i..i + 4].as_flattened()),
                        3 => u8x16::from_slice(simd, top[i + 1..i + 5].as_flattened()),
                        4 => u8x16::from_slice(simd, top[i - 1..i + 3].as_flattened()),
                        8 => avg4(
                            u8x16::from_slice(simd, top[i - 1..i + 3].as_flattened()),
                            u8x16::from_slice(simd, top[i..i + 4].as_flattened()),
                        ),
                        9 => avg4(
                            u8x16::from_slice(simd, top[i..i + 4].as_flattened()),
                            u8x16::from_slice(simd, top[i + 1..i + 5].as_flattened()),
                        ),
                        _ => unreachable!(),
                    };
                    (cur + pred).store_slice(row[i..i + 4].as_flattened_mut());
                    i += 4;
                }
            });
        }
        let mut left = row[i - 1];
        let first = row[0];
        for j in i..end {
            let tr = top.get(j + 1).copied().unwrap_or(first);
            let pred = prediction(MODE, left, top[j - 1], top[j], tr);
            left = add(row[j], pred);
            row[j] = left;
        }
        return;
    }
    let mut left = row[x - 1];
    let first = row[0];
    for i in x..end {
        // At the right edge, top-right wraps to this row's first pixel.
        let tr = top.get(i + 1).copied().unwrap_or(first);
        let pred = prediction(MODE, left, top[i - 1], top[i], tr);
        left = add(row[i], pred);
        row[i] = left;
    }
}

fn predict(pixels: &mut [Pixel], w: usize, grid: &Grid) -> Option<()> {
    let mut left = BLACK;
    for p in &mut pixels[..w] {
        *p = add(*p, left);
        left = *p;
    }
    for y in 1..pixels.len() / w {
        let (before, rest) = pixels.split_at_mut(y * w);
        let top = &before[before.len() - w..];
        let row = &mut rest[..w];
        row[0] = add(row[0], top[0]);
        let mut x = 1;
        while x < w {
            let end = grid.end(x, w);
            match grid.at(x, y)[1] {
                0 => block::<0>(row, top, x, end),
                1 => block::<1>(row, top, x, end),
                2 => block::<2>(row, top, x, end),
                3 => block::<3>(row, top, x, end),
                4 => block::<4>(row, top, x, end),
                5 => block::<5>(row, top, x, end),
                6 => block::<6>(row, top, x, end),
                7 => block::<7>(row, top, x, end),
                8 => block::<8>(row, top, x, end),
                9 => block::<9>(row, top, x, end),
                10 => block::<10>(row, top, x, end),
                11 => select(row, top, x, end),
                12 => clamped::<false>(row, top, x, end),
                13 => clamped::<true>(row, top, x, end),

                _ => return None,
            }
            x = end;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_matches_the_definition() {
        let mut seed = 5u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            // Few values, so that neighbors are often equal or equally far.
            seed.to_le_bytes().map(|v| (v >> 6) * 85)
        };
        for _ in 0..1000 {
            let top: [Pixel; 9] = std::array::from_fn(|_| next());
            let mut row: [Pixel; 9] = std::array::from_fn(|_| next());
            let mut expected = row;
            for x in 1..9 {
                let (l, t, tl) = (expected[x - 1], top[x], top[x - 1]);
                let p: [i32; 4] = std::array::from_fn(|i| l[i] as i32 + t[i] as i32 - tl[i] as i32);
                let far = |v: Pixel| (0..4).map(|i| (p[i] - v[i] as i32).abs()).sum::<i32>();
                expected[x] = add(expected[x], if far(l) < far(t) { l } else { t });
            }
            select(&mut row, &top, 1, 9);
            assert_eq!(row, expected);
        }
    }

    #[test]
    fn green_transform_keeps_carries_out_of_green_and_alpha() {
        let mut pixels: Vec<_> = (0..=255u8)
            .flat_map(|g| (0..=255u8).map(move |r| [r, g, 255 - r, if r > 127 { 0 } else { 255 }]))
            .collect();
        let original = pixels.clone();
        let mut width = 256;
        Transform::Green.undo(&mut pixels, &mut width, 256).unwrap();
        for ([r, g, b, a], actual) in original.into_iter().zip(pixels) {
            assert_eq!(actual, [r.wrapping_add(g), g, b.wrapping_add(g), a]);
        }
    }

    #[test]
    fn packed_predictors_match_independent_channel_math() {
        let mut seed = 17u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed.to_le_bytes()
        };
        for _ in 0..10000 {
            let (l, tl, t, residual) = (next(), next(), next(), next());
            // Mode 11 selects the closer neighbor to the gradient estimate.
            let estimate = |i: usize| i16::from(l[i]) + i16::from(t[i]) - i16::from(tl[i]);
            let error = |p: Pixel| (0..4).map(|i| (estimate(i) - i16::from(p[i])).abs()).sum::<i16>();
            let selected = if error(l) < error(t) { l } else { t };
            let mut row = [l, residual];
            select(&mut row, &[tl, t], 1, 2);
            assert_eq!(row[1], add(residual, selected));
            let mut full = [l, residual];
            let mut half = full;
            clamped::<false>(&mut full, &[tl, t], 1, 2);
            clamped::<true>(&mut half, &[tl, t], 1, 2);
            for i in 0..4 {
                let sum = l[i] as i16 + t[i] as i16;
                let mid = sum / 2;
                let delta = |v: i16| residual[i].wrapping_add(v.clamp(0, 255) as u8);
                assert_eq!(full[1][i], delta(sum - tl[i] as i16));
                assert_eq!(half[1][i], delta(mid + (mid - tl[i] as i16) / 2));
                assert_eq!(avg(l, t)[i], mid as u8);
                assert_eq!(add(l, t)[i], sum as u8);
            }
        }
    }

    #[test]
    fn simd_color_and_top_predictors_match_scalar_across_tails() {
        let mut seed = 12345u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed.to_le_bytes()
        };
        for len in [1usize, 3, 4, 7, 11, 17] {
            let orig: Vec<Pixel> = (0..len).map(|_| next()).collect();
            for (rb, gb, gr) in [(0i8, 0i8, 0i8), (127, -128, 37), (-55, 91, -17)] {
                let mut actual = orig.clone();
                color_block(&mut actual, rb, gb, gr);
                let delta = |k: i8, v: u8| ((i16::from(k) * i16::from(v as i8)) >> 5) as u8;
                for (a, [mut r, g, mut b, al]) in actual.into_iter().zip(orig.iter().copied()) {
                    r = r.wrapping_add(delta(gr, g));
                    b = b.wrapping_add(delta(gb, g)).wrapping_add(delta(rb, r));
                    assert_eq!(a, [r, g, b, al], "color_block len={len} ({rb},{gb},{gr})");
                }
            }
        }
        // Test every SIMD-vectorized predictor mode (0, 2, 3, 4, 8, 9) across odd widths with right-edge wrap.
        for w in [2usize, 5, 13, 17] {
            let top: Vec<Pixel> = (0..w).map(|_| next()).collect();
            let base_row: Vec<Pixel> = (0..w).map(|_| next()).collect();
            for mode in [0u8, 2, 3, 4, 8, 9] {
                let mut actual = base_row.clone();
                match mode {
                    0 => block::<0>(&mut actual, &top, 1, w),
                    2 => block::<2>(&mut actual, &top, 1, w),
                    3 => block::<3>(&mut actual, &top, 1, w),
                    4 => block::<4>(&mut actual, &top, 1, w),
                    8 => block::<8>(&mut actual, &top, 1, w),
                    9 => block::<9>(&mut actual, &top, 1, w),
                    _ => unreachable!(),
                }
                let mut expected = base_row.clone();
                let first = expected[0];
                for i in 1..w {
                    let tr = top.get(i + 1).copied().unwrap_or(first);
                    let pred = prediction(mode, expected[i - 1], top[i - 1], top[i], tr);
                    expected[i] = add(expected[i], pred);
                }
                assert_eq!(actual, expected, "mode={mode} w={w}");
            }
        }
    }
}
