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
                let delta = |k: u8, v: u8| ((k as i8 as i16 * v as i8 as i16) >> 5) as u8;
                for (y, row) in pixels.chunks_exact_mut(*w).enumerate() {
                    for (i, block) in row.chunks_mut(1 << grid.shift).enumerate() {
                        let [rb, gb, gr, _] = grid.at(i << grid.shift, y);
                        if [rb, gb, gr] == [0; 3] {
                            continue;
                        }
                        for [r, g, b, _] in block {
                            *r = r.wrapping_add(delta(gr, *g));
                            *b = b.wrapping_add(delta(gb, *g)).wrapping_add(delta(rb, *r));
                        }
                    }
                }
            }
            Self::Green => {
                for pixel in pixels {
                    *pixel = add_green(*pixel);
                }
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
}
