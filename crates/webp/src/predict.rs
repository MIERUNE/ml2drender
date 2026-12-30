//! SIMD-accelerated VP8L predictor transform (RFC 9649 §3.6.1) for continuous-tone
//! map images (hillshade, color-relief, DEM tiles, satellite imagery).
//!
//! Selects among five SIMD-vectorized predictor modes per block with zero pixel-to-pixel
//! serial dependencies during encoding, fuses Predictor + SubtractGreen in 16-byte vectors,
//! and bounds temporary residual storage at 4 MiB (falling back to single-row streaming).

use crate::bits::{Bits, Data, Writer};
use crate::prefix;
use crate::{Error, MAX_COPY, MAX_WORDS, Pixel, SHORT, length, reserved, runs};

#[cfg(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )
))]
use fearless_simd::{i16x8, prelude::*, u8x16, u16x8, u32x4};

const BLACK: Pixel = [0, 0, 0, 255];

// Five orthogonal predictor modes, all 100% SIMD-vectorizable across 4 pixels (u8x16)
// without top-right right-edge wrapping:
//   1: Left, 2: Top, 7: Avg(L, T),
//   12: ClampAddSubtractFull (L + T - TL),
//   13: ClampAddSubtractHalf (avg(L, T) + (avg(L, T) - TL) / 2).
const CANDIDATES: [u8; 5] = [1, 2, 7, 12, 13];
const NUM_CANDIDATES: usize = CANDIDATES.len();
const GREEN_NO_CACHE: usize = 256 + 24;

// Cap per-channel residual penalty during mode selection so a handful of sharp vector
// edges inside a shaded block do not outweigh smooth hillshade pixels.
const SCORE_CAP: u8 = 32;

/// Decide whether the image benefits from predictor transform + subtract-green.
/// Flat vector maps and palette images (many repeated colors across samples) and random noise
/// (high predictor residual) return `false` so they stay on the zero-overhead no-predictor path.
pub(crate) fn should_use_predictor(pixels: &[Pixel], width: usize, height: usize) -> bool {
    if width < 16 || height < 16 {
        return false;
    }
    let interior_w = width - 1;
    let interior_h = height - 1;
    let total = interior_w * interior_h;
    const TARGET_SAMPLES: usize = 128;
    let step = (total / TARGET_SAMPLES).max(1);
    let mut sampled = 0usize;
    let mut changes = 0usize;
    let mut unique = 0usize;
    let mut pred_sad = 0u64;
    // Direct-mapped 256-slot table on the stack to detect repeated/palette colors cheaply.
    let mut seen = [0u32; 256];
    let mut used = [false; 256];
    let mut idx = step / 2;
    while idx < total && sampled < TARGET_SAMPLES {
        let y = 1 + idx / interior_w;
        let x = 1 + idx % interior_w;
        let pos = y * width + x;
        let cur = pixels[pos];
        let l = pixels[pos - 1];
        let t = pixels[pos - width];
        let tl = pixels[pos - width - 1];
        changes += usize::from(cur != l || cur != t);
        let word = u32::from_le_bytes(cur);
        let slot = (word.wrapping_mul(0x1e35_a7bd) >> 24) as usize;
        if !used[slot] || seen[slot] != word {
            unique += 1;
            seen[slot] = word;
            used[slot] = true;
        }
        let pred = clamp_add_sub_full_scalar(l, t, tl);
        let res = sub_green_pixel(sub_pixel(cur, pred));
        for &c in &res[..3] {
            pred_sad += u64::from(c.min(c.wrapping_neg()));
        }
        sampled += 1;
        idx += step;
    }
    if sampled == 0 {
        return false;
    }
    // Predictor wins when pixels vary smoothly across many distinct colors (hillshade, DEM,
    // gradients): require >= 60% 2D change rate, >= 70% distinct sampled colors (rules out
    // flat vector maps and low-color palettes), and mean RGB residual < 32 (rules out noise).
    changes * 100 >= sampled * 60 && unique * 100 >= sampled * 70 && pred_sad < (sampled as u64) * 3 * 32
}

#[inline(always)]
fn sub_pixel(a: Pixel, b: Pixel) -> Pixel {
    [a[0].wrapping_sub(b[0]), a[1].wrapping_sub(b[1]), a[2].wrapping_sub(b[2]), a[3].wrapping_sub(b[3])]
}

#[inline(always)]
fn sub_green_pixel([r, g, b, a]: Pixel) -> Pixel {
    [r.wrapping_sub(g), g, b.wrapping_sub(g), a]
}

#[inline(always)]
fn avg_pixel(a: Pixel, b: Pixel) -> Pixel {
    let (a, b) = (u32::from_le_bytes(a), u32::from_le_bytes(b));
    ((a & b) + (((a ^ b) >> 1) & 0x7f7f_7f7f)).to_le_bytes()
}

#[inline(always)]
fn clamp_add_sub_full_scalar(l: Pixel, t: Pixel, tl: Pixel) -> Pixel {
    std::array::from_fn(|i| (i16::from(l[i]) + i16::from(t[i]) - i16::from(tl[i])).clamp(0, 255) as u8)
}

#[inline(always)]
fn clamp_add_sub_half_scalar(l: Pixel, t: Pixel, tl: Pixel) -> Pixel {
    std::array::from_fn(|i| {
        let mid = (i16::from(l[i]) + i16::from(t[i])) >> 1;
        let diff = mid - i16::from(tl[i]);
        (mid + diff / 2).clamp(0, 255) as u8
    })
}

#[inline(always)]
fn predict_pixel(mode: u8, l: Pixel, tl: Pixel, t: Pixel) -> Pixel {
    match mode {
        1 => l,
        2 => t,
        7 => avg_pixel(l, t),
        12 => clamp_add_sub_full_scalar(l, t, tl),
        13 => clamp_add_sub_half_scalar(l, t, tl),
        _ => unreachable!(),
    }
}

#[inline(always)]
fn score_pixel(res: Pixel) -> u32 {
    let m = |v: u8| u32::from(v.min(v.wrapping_neg()).min(SCORE_CAP));
    m(res[0]) + m(res[1]) + m(res[2]) + m(res[3])
}

#[cfg(any(
    test,
    not(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )
    ))
))]
fn score_block_scalar(
    pixels: &[Pixel],
    width: usize,
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
) -> [u32; NUM_CANDIDATES] {
    let mut scores = [0u32; NUM_CANDIDATES];
    let step_y = if y1 - y0 >= 4 { 2 } else { 1 };
    let mut y = y0;
    while y < y1 {
        let top = &pixels[(y - 1) * width..y * width];
        let row = &pixels[y * width..(y + 1) * width];
        for x in x0..x1 {
            let cur = row[x];
            let l = row[x - 1];
            let t = top[x];
            let tl = top[x - 1];
            let preds =
                [l, t, avg_pixel(l, t), clamp_add_sub_full_scalar(l, t, tl), clamp_add_sub_half_scalar(l, t, tl)];
            for (slot, pred) in scores.iter_mut().zip(preds) {
                *slot += score_pixel(sub_green_pixel(sub_pixel(cur, pred)));
            }
        }
        y += step_y;
    }
    scores
}

fn transform_segment_scalar(mode: u8, row: &[Pixel], top: &[Pixel], x0: usize, x1: usize, out: &mut [Pixel]) -> u8 {
    let mut alpha_and = 255u8;
    for x in x0..x1 {
        let cur = row[x];
        alpha_and &= cur[3];
        let pred = predict_pixel(mode, row[x - 1], top[x - 1], top[x]);
        out[x] = sub_green_pixel(sub_pixel(cur, pred));
    }
    alpha_and
}

#[cfg(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )
))]
mod simd_impl {
    use super::*;

    #[inline(always)]
    fn load4<S: Simd>(simd: S, slice: &[Pixel]) -> u8x16<S> {
        u8x16::from_slice(simd, slice[..4].as_flattened())
    }

    #[inline(always)]
    fn store4<S: Simd>(v: u8x16<S>, out: &mut [Pixel]) {
        v.store_slice(out[..4].as_flattened_mut());
    }

    #[inline(always)]
    fn sub_green4<S: Simd>(simd: S, res: u8x16<S>) -> u8x16<S> {
        let v = u32x4::from_bytes(res.to_bytes());
        let g = (v >> 8) & u32x4::splat(simd, 0xff);
        let g_rb = u8x16::from_bytes((g | (g << 16)).to_bytes());
        res - g_rb
    }

    #[inline(always)]
    fn avg4<S: Simd>(simd: S, a: u8x16<S>, b: u8x16<S>) -> u8x16<S> {
        let xor = a ^ b;
        let half =
            u8x16::from_bytes(((u32x4::from_bytes(xor.to_bytes()) >> 1) & u32x4::splat(simd, 0x7f7f_7f7f)).to_bytes());
        (a & b) + half
    }

    #[inline(always)]
    fn narrow_u16_to_u8<S: Simd>(lo: i16x8<S>, hi: i16x8<S>) -> u8x16<S> {
        u16x8::from_bytes(lo.to_bytes()).narrow(u16x8::from_bytes(hi.to_bytes()))
    }

    #[inline(always)]
    fn clamp_full4<S: Simd>(simd: S, l: u8x16<S>, t: u8x16<S>, tl: u8x16<S>) -> u8x16<S> {
        let (ll, lh) = l.widen();
        let (t0l, t0h) = t.widen();
        let (tll, tlh) = tl.widen();
        let zero = i16x8::splat(simd, 0);
        let max255 = i16x8::splat(simd, 255);
        let lo = (i16x8::from_bytes(ll.to_bytes()) + i16x8::from_bytes(t0l.to_bytes())
            - i16x8::from_bytes(tll.to_bytes()))
        .max(zero)
        .min(max255);
        let hi = (i16x8::from_bytes(lh.to_bytes()) + i16x8::from_bytes(t0h.to_bytes())
            - i16x8::from_bytes(tlh.to_bytes()))
        .max(zero)
        .min(max255);
        narrow_u16_to_u8(lo, hi)
    }

    #[inline(always)]
    fn clamp_half4_from_mid<S: Simd>(simd: S, mid: u8x16<S>, tl: u8x16<S>) -> u8x16<S> {
        let (ml, mh) = mid.widen();
        let (tll, tlh) = tl.widen();
        let zero = i16x8::splat(simd, 0);
        let max255 = i16x8::splat(simd, 255);
        let step = |m: u16x8<S>, c: u16x8<S>| {
            let m = i16x8::from_bytes(m.to_bytes());
            let diff = m - i16x8::from_bytes(c.to_bytes());
            let neg = u16x8::from_bytes(diff.to_bytes()) >> 15;
            let half = (diff + i16x8::from_bytes(neg.to_bytes())) >> 1;
            (m + half).max(zero).min(max255)
        };
        narrow_u16_to_u8(step(ml, tll), step(mh, tlh))
    }

    #[inline(always)]
    fn score_block_with<S: Simd>(
        simd: S,
        pixels: &[Pixel],
        width: usize,
        x0: usize,
        x1: usize,
        y0: usize,
        y1: usize,
    ) -> [u32; NUM_CANDIDATES] {
        let zero = u8x16::splat(simd, 0);
        let cap = u8x16::splat(simd, SCORE_CAP);
        let mut total = [u32x4::splat(simd, 0); NUM_CANDIDATES];
        let mut tail_scores = [0u32; NUM_CANDIDATES];
        let step_y = if y1 - y0 >= 4 { 2 } else { 1 };

        let mut y = y0;
        while y < y1 {
            let top = &pixels[(y - 1) * width..y * width];
            let row = &pixels[y * width..(y + 1) * width];
            let mut row_acc = [u16x8::splat(simd, 0); NUM_CANDIDATES];
            let mut x = x0;
            while x + 4 <= x1 {
                let cur = load4(simd, &row[x..]);
                let l = load4(simd, &row[x - 1..]);
                let t = load4(simd, &top[x..]);
                let tl = load4(simd, &top[x - 1..]);
                let avg_lt = avg4(simd, l, t);
                let c_full = clamp_full4(simd, l, t, tl);
                let c_half = clamp_half4_from_mid(simd, avg_lt, tl);
                let preds = [l, t, avg_lt, c_full, c_half];
                for (acc, pred) in row_acc.iter_mut().zip(preds) {
                    let sg = sub_green4(simd, cur - pred);
                    let mag = sg.min(zero - sg).min(cap);
                    *acc += mag.pairwise_widening_add();
                }
                x += 4;
            }
            for (tot, acc) in total.iter_mut().zip(row_acc) {
                *tot += acc.pairwise_widening_add();
            }
            for x in x..x1 {
                let cur = row[x];
                let l = row[x - 1];
                let t = top[x];
                let tl = top[x - 1];
                let preds =
                    [l, t, avg_pixel(l, t), clamp_add_sub_full_scalar(l, t, tl), clamp_add_sub_half_scalar(l, t, tl)];
                for (slot, pred) in tail_scores.iter_mut().zip(preds) {
                    *slot += score_pixel(sub_green_pixel(sub_pixel(cur, pred)));
                }
            }
            y += step_y;
        }
        std::array::from_fn(|i| total[i].reduce_sum() + tail_scores[i])
    }

    #[inline(always)]
    fn alpha_all_opaque<S: Simd>(v: u8x16<S>) -> bool {
        let a = v.as_slice();
        (a[3] & a[7] & a[11] & a[15]) == 255
    }

    #[inline(always)]
    fn transform_segment_with<S: Simd>(
        simd: S,
        mode: u8,
        row: &[Pixel],
        top: &[Pixel],
        range: std::ops::Range<usize>,
        out: &mut [Pixel],
        alpha_and: &mut u8x16<S>,
    ) -> u8 {
        let (mut x, x1) = (range.start, range.end);
        match mode {
            1 => {
                while x + 4 <= x1 {
                    let cur = load4(simd, &row[x..]);
                    *alpha_and &= cur;
                    let r = sub_green4(simd, cur - load4(simd, &row[x - 1..]));
                    store4(r, &mut out[x..]);
                    x += 4;
                }
            }
            2 => {
                while x + 4 <= x1 {
                    let cur = load4(simd, &row[x..]);
                    *alpha_and &= cur;
                    let r = sub_green4(simd, cur - load4(simd, &top[x..]));
                    store4(r, &mut out[x..]);
                    x += 4;
                }
            }
            7 => {
                while x + 4 <= x1 {
                    let cur = load4(simd, &row[x..]);
                    *alpha_and &= cur;
                    let pred = avg4(simd, load4(simd, &row[x - 1..]), load4(simd, &top[x..]));
                    let r = sub_green4(simd, cur - pred);
                    store4(r, &mut out[x..]);
                    x += 4;
                }
            }
            12 => {
                while x + 4 <= x1 {
                    let cur = load4(simd, &row[x..]);
                    *alpha_and &= cur;
                    let pred = clamp_full4(
                        simd,
                        load4(simd, &row[x - 1..]),
                        load4(simd, &top[x..]),
                        load4(simd, &top[x - 1..]),
                    );
                    let r = sub_green4(simd, cur - pred);
                    store4(r, &mut out[x..]);
                    x += 4;
                }
            }
            13 => {
                while x + 4 <= x1 {
                    let cur = load4(simd, &row[x..]);
                    *alpha_and &= cur;
                    let mid = avg4(simd, load4(simd, &row[x - 1..]), load4(simd, &top[x..]));
                    let pred = clamp_half4_from_mid(simd, mid, load4(simd, &top[x - 1..]));
                    let r = sub_green4(simd, cur - pred);
                    store4(r, &mut out[x..]);
                    x += 4;
                }
            }
            _ => unreachable!(),
        }
        if x < x1 { transform_segment_scalar(mode, row, top, x, x1, out) } else { 255 }
    }

    #[inline(always)]
    fn transform_row0_with<S: Simd>(simd: S, row: &[Pixel], out: &mut [Pixel]) -> bool {
        let mut alpha_scalar = row[0][3];
        out[0] = sub_green_pixel(sub_pixel(row[0], BLACK));
        let mut alpha_and = u8x16::splat(simd, 255);
        let mut x = 1;
        while x + 4 <= row.len() {
            let cur = load4(simd, &row[x..]);
            alpha_and &= cur;
            let r = sub_green4(simd, cur - load4(simd, &row[x - 1..]));
            store4(r, &mut out[x..]);
            x += 4;
        }
        for i in x..row.len() {
            alpha_scalar &= row[i][3];
            out[i] = sub_green_pixel(sub_pixel(row[i], row[i - 1]));
        }
        alpha_scalar != 255 || !alpha_all_opaque(alpha_and)
    }

    #[inline(always)]
    fn transform_row_with<S: Simd>(
        simd: S,
        row: &[Pixel],
        top: &[Pixel],
        modes: &[u8],
        shift: usize,
        out: &mut [Pixel],
    ) -> bool {
        let width = row.len();
        let mut alpha_scalar = row[0][3];
        out[0] = sub_green_pixel(sub_pixel(row[0], top[0]));
        let mut alpha_and = u8x16::splat(simd, 255);
        let block = 1usize << shift;
        for (bx, &mode) in modes.iter().enumerate() {
            let x0 = (bx * block).max(1);
            let x1 = ((bx + 1) * block).min(width);
            if x0 < x1 {
                alpha_scalar &= transform_segment_with(simd, mode, row, top, x0..x1, out, &mut alpha_and);
            }
        }
        alpha_scalar != 255 || !alpha_all_opaque(alpha_and)
    }

    #[inline]
    pub(super) fn score_block(
        pixels: &[Pixel],
        width: usize,
        x0: usize,
        x1: usize,
        y0: usize,
        y1: usize,
    ) -> [u32; NUM_CANDIDATES] {
        #[cfg(target_arch = "aarch64")]
        {
            let simd = fearless_simd::Level::baseline().as_neon().unwrap();
            score_block_with(simd, pixels, width, x0, x1, y0, y1)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let simd = fearless_simd::WasmSimd128::assume_supported();
            score_block_with(simd, pixels, width, x0, x1, y0, y1)
        }
        #[cfg(target_arch = "x86_64")]
        {
            fearless_simd::dispatch!(fearless_simd::Level::new(), simd => {
                score_block_with(simd, pixels, width, x0, x1, y0, y1)
            })
        }
    }

    #[inline]
    pub(super) fn transform_row0(row: &[Pixel], out: &mut [Pixel]) -> bool {
        #[cfg(target_arch = "aarch64")]
        {
            let simd = fearless_simd::Level::baseline().as_neon().unwrap();
            transform_row0_with(simd, row, out)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let simd = fearless_simd::WasmSimd128::assume_supported();
            transform_row0_with(simd, row, out)
        }
        #[cfg(target_arch = "x86_64")]
        {
            fearless_simd::dispatch!(fearless_simd::Level::new(), simd => {
                transform_row0_with(simd, row, out)
            })
        }
    }

    #[inline]
    pub(super) fn transform_row(row: &[Pixel], top: &[Pixel], modes: &[u8], shift: usize, out: &mut [Pixel]) -> bool {
        #[cfg(target_arch = "aarch64")]
        {
            let simd = fearless_simd::Level::baseline().as_neon().unwrap();
            transform_row_with(simd, row, top, modes, shift, out)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let simd = fearless_simd::WasmSimd128::assume_supported();
            transform_row_with(simd, row, top, modes, shift, out)
        }
        #[cfg(target_arch = "x86_64")]
        {
            fearless_simd::dispatch!(fearless_simd::Level::new(), simd => {
                transform_row_with(simd, row, top, modes, shift, out)
            })
        }
    }
}

fn score_block(pixels: &[Pixel], width: usize, x0: usize, x1: usize, y0: usize, y1: usize) -> [u32; NUM_CANDIDATES] {
    #[cfg(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )
    ))]
    {
        simd_impl::score_block(pixels, width, x0, x1, y0, y1)
    }
    #[cfg(not(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )
    )))]
    {
        score_block_scalar(pixels, width, x0, x1, y0, y1)
    }
}

/// Transform row 0 into `out` and return whether any source pixel had alpha != 255.
fn transform_row0(row: &[Pixel], out: &mut [Pixel]) -> bool {
    #[cfg(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )
    ))]
    {
        simd_impl::transform_row0(row, out)
    }
    #[cfg(not(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )
    )))]
    {
        let mut alpha_and = row[0][3];
        out[0] = sub_green_pixel(sub_pixel(row[0], BLACK));
        for x in 1..row.len() {
            alpha_and &= row[x][3];
            out[x] = sub_green_pixel(sub_pixel(row[x], row[x - 1]));
        }
        alpha_and != 255
    }
}

/// Transform a non-zero row into `out` and return whether any source pixel had alpha != 255.
fn transform_row(row: &[Pixel], top: &[Pixel], modes: &[u8], shift: usize, out: &mut [Pixel]) -> bool {
    #[cfg(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )
    ))]
    {
        simd_impl::transform_row(row, top, modes, shift, out)
    }
    #[cfg(not(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )
    )))]
    {
        let width = row.len();
        let mut alpha_and = row[0][3];
        out[0] = sub_green_pixel(sub_pixel(row[0], top[0]));
        let block = 1usize << shift;
        for (bx, &mode) in modes.iter().enumerate() {
            let x0 = (bx * block).max(1);
            let x1 = ((bx + 1) * block).min(width);
            if x0 < x1 {
                alpha_and &= transform_segment_scalar(mode, row, top, x0, x1, out);
            }
        }
        alpha_and != 255
    }
}

fn choose_shift(width: usize, height: usize) -> usize {
    match width.max(height) {
        ..=512 => 4,     // 16x16 blocks
        513..=1024 => 5, // 32x32 blocks
        _ => 6,          // 64x64 blocks
    }
}

fn choose_block_mode(pixels: &[Pixel], width: usize, x0: usize, x1: usize, y0: usize, y1: usize) -> u8 {
    if x0 >= x1 || y0 >= y1 {
        return CANDIDATES[0];
    }
    let scores = score_block(pixels, width, x0, x1, y0, y1);
    let mut best = 0;
    for i in 1..NUM_CANDIDATES {
        if scores[i] < scores[best] {
            best = i;
        }
    }
    CANDIDATES[best]
}

// Feed consecutive transformed rows into a distance-1 run emitter that carries runs across rows.
struct RunStream {
    prev: Pixel,
    copies: usize,
    started: bool,
}

impl RunStream {
    fn new() -> Self {
        Self { prev: [0; 4], copies: 0, started: false }
    }

    #[inline(always)]
    fn push_row(&mut self, row: &[Pixel], mut emit: impl FnMut(Pixel, usize)) {
        if row.is_empty() {
            return;
        }
        let mut start = 0;
        if !self.started {
            self.prev = row[0];
            self.copies = 0;
            self.started = true;
            start = 1;
        }
        let mut i = start;
        const BLOCK: usize = 64;
        while i + BLOCK <= row.len() {
            let block = &row[i..i + BLOCK];
            let mut mask = 0u64;
            let mut lead = self.prev;
            for group_start in (0..BLOCK).step_by(16) {
                let mut group = 0u32;
                for j in 0..16 {
                    let cur = block[group_start + j];
                    group |= u32::from(u32::from_le_bytes(cur) != u32::from_le_bytes(lead)) << j;
                    lead = cur;
                }
                mask |= (group as u64) << group_start;
            }
            if mask == 0 {
                self.copies += BLOCK;
            } else if mask == u64::MAX {
                emit(self.prev, self.copies);
                for &p in &block[..BLOCK - 1] {
                    emit(p, 0);
                }
                self.prev = block[BLOCK - 1];
                self.copies = 0;
            } else {
                let mut prev_pos = 0usize;
                while mask != 0 {
                    let bit = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    self.copies += bit - prev_pos;
                    emit(self.prev, self.copies);
                    self.prev = block[bit];
                    self.copies = 0;
                    prev_pos = bit + 1;
                }
                self.copies += BLOCK - prev_pos;
            }
            i += BLOCK;
        }
        for &p in &row[i..] {
            if p == self.prev {
                self.copies += 1;
            } else {
                emit(self.prev, self.copies);
                self.prev = p;
                self.copies = 0;
            }
        }
    }

    #[inline(always)]
    fn finish(self, mut emit: impl FnMut(Pixel, usize)) {
        if self.started {
            emit(self.prev, self.copies);
        }
    }
}

fn write_predictor_transform(out: &mut Writer, shift: usize, grid: &[u8]) {
    // 1 (transform present) | 00 (predictor = 0) | (shift - 2) (3 bits)
    out.put(Bits::new(0b001 | (((shift - 2) as u64) << 3), 6));
    out.put(Bits::new(0, 1)); // Sub-image has no color cache.
    let mut counts = [0u32; GREEN_NO_CACHE];
    for &mode in grid {
        counts[mode as usize] += 1;
    }
    let green = prefix::tree::<GREEN_NO_CACHE>(out, &counts);
    prefix::single(out, 0); // Red = 0
    prefix::single(out, 0); // Blue = 0
    prefix::single(out, 255); // Alpha = 255
    prefix::single(out, 1); // Distance
    for &mode in grid {
        out.put(green[mode as usize]);
    }
    out.reset_count();
}

/// Encode `pixels` using block-adaptive SIMD Predictor + SubtractGreen transforms.
/// Caches transformed residuals when they fit within 4 MiB so Pass 2 avoids recomputing
/// predictions; falls back to single-row streaming when larger or under tight memory limits.
pub(crate) fn encode_predicted(pixels: &[Pixel], width: u32, height: u32) -> Result<Vec<u8>, Error> {
    encode_predicted_with(pixels, width, height, pixels.len() <= MAX_WORDS)
}

fn encode_predicted_with(pixels: &[Pixel], width: u32, height: u32, allow_cache: bool) -> Result<Vec<u8>, Error> {
    let (w, h) = (width as usize, height as usize);
    let shift = choose_shift(w, h);
    let block = 1usize << shift;
    let cols = w.div_ceil(block);
    let rows_grid = h.div_ceil(block);

    let mut grid = reserved::<u8>(cols * rows_grid).ok_or(Error::TooLarge)?;
    let mut cached = if allow_cache {
        match reserved::<Pixel>(pixels.len()) {
            Some(mut buf) => {
                buf.resize(pixels.len(), [0; 4]);
                Some(buf)
            }
            None => None,
        }
    } else {
        None
    };
    let mut row_buf = if cached.is_none() {
        let mut buf = reserved::<Pixel>(w).ok_or(Error::TooLarge)?;
        buf.resize(w, [0; 4]);
        buf
    } else {
        Vec::new()
    };

    let mut has_alpha = false;
    let mut green = [0u32; GREEN_NO_CACHE];
    let mut red = [0u32; 256];
    let mut blue = [0u32; 256];
    let mut alpha = [0u32; 256];
    let mut short = [0u32; SHORT];

    // Pass 1: choose per-block predictor modes and transform rows in SIMD.
    if let Some(buf) = &mut cached {
        for by in 0..rows_grid {
            let y0 = by * block;
            let y1 = (y0 + block).min(h);
            let row_start = grid.len();
            for bx in 0..cols {
                let x0 = (bx * block).max(1);
                let x1 = ((bx + 1) * block).min(w);
                grid.push(choose_block_mode(pixels, w, x0, x1, y0.max(1), y1));
            }
            let modes = &grid[row_start..row_start + cols];
            for y in y0..y1 {
                let row = &pixels[y * w..(y + 1) * w];
                let dst = &mut buf[y * w..(y + 1) * w];
                has_alpha |= if y == 0 {
                    transform_row0(row, dst)
                } else {
                    transform_row(row, &pixels[(y - 1) * w..y * w], modes, shift, dst)
                };
            }
        }
        if has_alpha {
            runs(
                buf,
                #[inline(always)]
                |p, mut copies| {
                    red[p[0] as usize] += 1;
                    green[p[1] as usize] += 1;
                    blue[p[2] as usize] += 1;
                    alpha[p[3] as usize] += 1;
                    if copies < SHORT {
                        short[copies] += 1;
                    } else {
                        while copies > MAX_COPY {
                            green[GREEN_NO_CACHE - 1] += 1;
                            copies -= MAX_COPY;
                        }
                        green[256 + length(copies).0] += 1;
                    }
                },
            );
        } else {
            runs(
                buf,
                #[inline(always)]
                |p, mut copies| {
                    red[p[0] as usize] += 1;
                    green[p[1] as usize] += 1;
                    blue[p[2] as usize] += 1;
                    if copies < SHORT {
                        short[copies] += 1;
                    } else {
                        while copies > MAX_COPY {
                            green[GREEN_NO_CACHE - 1] += 1;
                            copies -= MAX_COPY;
                        }
                        green[256 + length(copies).0] += 1;
                    }
                },
            );
            alpha[0] = red.iter().sum();
        }
    } else {
        let mut stream = RunStream::new();
        let mut count_run = |p: Pixel, mut copies: usize| {
            red[p[0] as usize] += 1;
            green[p[1] as usize] += 1;
            blue[p[2] as usize] += 1;
            alpha[p[3] as usize] += 1;
            if copies < SHORT {
                short[copies] += 1;
            } else {
                while copies > MAX_COPY {
                    green[GREEN_NO_CACHE - 1] += 1;
                    copies -= MAX_COPY;
                }
                green[256 + length(copies).0] += 1;
            }
        };
        for by in 0..rows_grid {
            let y0 = by * block;
            let y1 = (y0 + block).min(h);
            let row_start = grid.len();
            for bx in 0..cols {
                let x0 = (bx * block).max(1);
                let x1 = ((bx + 1) * block).min(w);
                grid.push(choose_block_mode(pixels, w, x0, x1, y0.max(1), y1));
            }
            let modes = &grid[row_start..row_start + cols];
            for y in y0..y1 {
                let row = &pixels[y * w..(y + 1) * w];
                has_alpha |= if y == 0 {
                    transform_row0(row, &mut row_buf)
                } else {
                    transform_row(row, &pixels[(y - 1) * w..y * w], modes, shift, &mut row_buf)
                };
                stream.push_row(&row_buf, &mut count_run);
            }
        }
        stream.finish(&mut count_run);
    }
    for n in 1..SHORT {
        green[256 + length(n).0] += short[n];
    }

    let mut out = Writer::new(width, height, has_alpha)?;
    write_predictor_transform(&mut out, shift, &grid);
    out.put(Bits::new(0b0101, 4)); // Subtract green (type 2), then end of transforms.
    out.put(Bits::new(0, 1)); // No color cache for predicted residuals.
    out.put(Bits::new(0, 1)); // One prefix-code group.

    let extra_bits = green[256..GREEN_NO_CACHE]
        .iter()
        .enumerate()
        .map(|(i, &count)| u64::from(count) * (i.saturating_sub(2) / 2) as u64)
        .sum::<u64>();
    let literals_only = green[256..].iter().all(|&n| n == 0);
    let green_codes = prefix::tree(&mut out, &green);
    let red_codes = prefix::tree(&mut out, &red);
    let blue_codes = prefix::tree(&mut out, &blue);
    let alpha_codes = prefix::tree(&mut out, &alpha);
    prefix::single(&mut out, 1);
    out.allocate(extra_bits)?;

    let emit_literal = |p: Pixel| {
        let rgb = green_codes[p[1] as usize].then(red_codes[p[0] as usize]).then(blue_codes[p[2] as usize]);
        if has_alpha { rgb.then(alpha_codes[p[3] as usize]) } else { rgb }
    };

    // Pass 2: emit from cached transformed buffer (zero recomputation) or stream row-by-row.
    if literals_only {
        out.data(|mut data| {
            if let Some(buf) = &cached {
                for &p in buf {
                    data.write(emit_literal(p));
                }
            } else {
                for y in 0..h {
                    let row = &pixels[y * w..(y + 1) * w];
                    if y == 0 {
                        transform_row0(row, &mut row_buf);
                    } else {
                        let modes = &grid[(y >> shift) * cols..((y >> shift) + 1) * cols];
                        transform_row(row, &pixels[(y - 1) * w..y * w], modes, shift, &mut row_buf);
                    }
                    for &p in &row_buf {
                        data.write(emit_literal(p));
                    }
                }
            }
            data
        });
        return Ok(out.finish());
    }

    let copy_code = |n: usize| {
        let (sym, extra) = length(n);
        green_codes[256 + sym].then(extra)
    };
    let mut short_codes = [Bits::default(); SHORT];
    for n in 1..SHORT {
        short_codes[n] = copy_code(n);
    }
    let write_run = |data: &mut Data<'_>, p: Pixel, mut copies: usize| {
        let color = emit_literal(p);
        if copies < SHORT {
            data.pair(color, short_codes[copies]);
        } else {
            data.write(color);
            while copies > MAX_COPY {
                data.write(copy_code(MAX_COPY));
                copies -= MAX_COPY;
            }
            data.write(copy_code(copies));
        }
    };

    out.data(|mut data| {
        if let Some(buf) = &cached {
            runs(buf, |p, copies| write_run(&mut data, p, copies));
        } else {
            let mut stream = RunStream::new();
            for y in 0..h {
                let row = &pixels[y * w..(y + 1) * w];
                if y == 0 {
                    transform_row0(row, &mut row_buf);
                } else {
                    let modes = &grid[(y >> shift) * cols..((y >> shift) + 1) * cols];
                    transform_row(row, &pixels[(y - 1) * w..y * w], modes, shift, &mut row_buf);
                }
                stream.push_row(&row_buf, |p, copies| write_run(&mut data, p, copies));
            }
            stream.finish(|p, copies| write_run(&mut data, p, copies));
        }
        data
    });
    Ok(out.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn predictor_selection_for_map_tiles() {
        let mut pixels = Vec::new();
        for y in 0..64u8 {
            for x in 0..64u8 {
                pixels.push([x, y, x + y, 255]);
            }
        }
        assert!(should_use_predictor(&pixels, 64, 64));

        // Quantizing the gradient to a few land-cover colors creates long flat runs.
        for p in &mut pixels {
            *p = [p[0] & 0x30, p[1] & 0x30, 0, 255];
        }
        assert!(!should_use_predictor(&pixels, 64, 64));

        // Frequent color changes alone do not justify prediction on noisy imagery.
        let mut seed = 1u32;
        for p in &mut pixels {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let [_, r, g, b] = seed.to_le_bytes();
            *p = [r, g, b, 255];
        }
        assert!(!should_use_predictor(&pixels, 64, 64));
    }

    #[test]
    fn simd_matches_scalar_for_all_modes_and_widths() {
        let mut seed = 0x51a7_9b13u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as u8
        };
        for w in [1, 2, 3, 4, 5, 7, 8, 15, 16, 17, 31, 32, 33, 63, 64, 65] {
            let h = 19usize;
            let pixels: Vec<Pixel> = (0..w * h).map(|_| [next(), next(), next(), next()]).collect();
            let mut out_simd = vec![[0; 4]; w];
            let mut out_scalar = vec![[0; 4]; w];
            let has_a_simd = transform_row0(&pixels[..w], &mut out_simd);
            let mut has_a_scalar = pixels[0][3] != 255;
            out_scalar[0] = sub_green_pixel(sub_pixel(pixels[0], BLACK));
            for x in 1..w {
                has_a_scalar |= pixels[x][3] != 255;
                out_scalar[x] = sub_green_pixel(sub_pixel(pixels[x], pixels[x - 1]));
            }
            assert_eq!(out_simd, out_scalar, "row0 mismatch for width {w}");
            assert_eq!(has_a_simd, has_a_scalar, "row0 alpha mismatch for width {w}");

            if w >= 2 {
                let scores_fast = score_block(&pixels, w, 1, w, 1, h);
                let scores_ref = score_block_scalar(&pixels, w, 1, w, 1, h);
                assert_eq!(scores_fast, scores_ref, "score mismatch for width {w}");

                for &mode in &CANDIDATES {
                    let modes = vec![mode; w.div_ceil(16)];
                    for y in 1..h {
                        let row = &pixels[y * w..(y + 1) * w];
                        let top = &pixels[(y - 1) * w..y * w];
                        let a_simd = transform_row(row, top, &modes, 4, &mut out_simd);
                        out_scalar[0] = sub_green_pixel(sub_pixel(row[0], top[0]));
                        let a_scalar =
                            (row[0][3] & transform_segment_scalar(mode, row, top, 1, w, &mut out_scalar)) != 255;
                        assert_eq!(out_simd, out_scalar, "mode {mode} width {w} y {y}");
                        assert_eq!(a_simd, a_scalar, "alpha mode {mode} width {w} y {y}");
                    }
                }
            }
        }
    }

    #[test]
    fn predicted_roundtrip_all_edge_widths_and_alpha() {
        for (w, h) in [(16, 16), (17, 19), (31, 33), (64, 48), (65, 65), (128, 32)] {
            for alpha_zero in [false, true] {
                let mut pixels = Vec::with_capacity(w * h);
                for y in 0..h {
                    for x in 0..w {
                        let r = ((x * 3 + y * 5) & 255) as u8;
                        let g = ((x * 2 + y * 7 + (x * y) / 16) & 255) as u8;
                        let b = (255usize.wrapping_sub(x * 4).wrapping_add(y * 3) & 255) as u8;
                        let a = if alpha_zero && (x + y) % 7 == 0 { 0 } else { 255 };
                        pixels.push([r, g, b, a]);
                    }
                }
                let encoded = encode_predicted_with(&pixels, w as u32, h as u32, true).unwrap();
                let streamed = encode_predicted_with(&pixels, w as u32, h as u32, false).unwrap();
                assert_eq!(encoded, streamed, "cached vs streamed mismatch {w}x{h} alpha_zero={alpha_zero}");
                let decoded = crate::decode_rgba8(&encoded).unwrap();
                assert_eq!((decoded.width, decoded.height), (w, h));
                assert_eq!(decoded.pixels, pixels, "local decode mismatch {w}x{h} alpha_zero={alpha_zero}");

                let mut reader = image_webp::WebPDecoder::new(std::io::Cursor::new(&encoded)).unwrap();
                let mut actual = vec![0; reader.output_buffer_size().unwrap()];
                reader.read_image(&mut actual).unwrap();
                if !reader.has_alpha() {
                    actual = actual.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect();
                }
                assert_eq!(actual.as_slice(), pixels.as_flattened(), "image-webp mismatch {w}x{h}");
            }
        }
    }
}
