//! Studio-range YUV 4:2:0 with centered chroma samples.
use super::{Plane, clip};
use crate::Pixel;

#[inline(always)]
fn rgb(y: u8, u: i32, v: i32) -> Pixel {
    let scale = |sample: i32, factor: i32| (sample * factor) >> 8;
    let l = scale(i32::from(y), 19077);
    [
        clip((l + scale(v, 26149) - 14234) >> 6),
        clip((l - scale(u, 6419) - scale(v, 13320) + 8708) >> 6),
        clip((l + scale(u, 33050) - 17685) >> 6),
        255,
    ]
}

// Each pair of adjacent chroma samples spans two output pixels. Keep
// the vertical sum unrounded until after the horizontal interpolation.
#[inline(always)]
fn interpolate(a: &[u8; 5], b: &[u8; 5]) -> [i32; 8] {
    let row: [i32; 5] = std::array::from_fn(|i| 3 * i32::from(a[i]) + i32::from(b[i]));
    std::array::from_fn(|x| {
        let l = row[x / 2];
        let r = row[x / 2 + 1];
        if x.is_multiple_of(2) { (3 * l + r + 8) >> 4 } else { (l + 3 * r + 8) >> 4 }
    })
}

fn row(plane: &Plane, y: usize) -> &[u8] {
    &plane.data[y * plane.stride..][..plane.stride]
}

pub(super) fn rgba([luma, u, v]: &[Plane; 3], width: usize, height: usize, pixels: &mut Vec<Pixel>) {
    for y in 0..height {
        let cy = y / 2;
        let ny = if y.is_multiple_of(2) { cy.saturating_sub(1) } else { (cy + 1).min((height - 1) / 2) };
        let (l, ua, ub, va, vb) = (row(luma, y), row(u, cy), row(u, ny), row(v, cy), row(v, ny));
        let single = |x: usize| {
            let c = x / 2;
            let n = if x.is_multiple_of(2) { c.saturating_sub(1) } else { (c + 1).min((width - 1) / 2) };
            let sample = |a: &[u8], b: &[u8]| {
                (9 * i32::from(a[c]) + 3 * (i32::from(a[n]) + i32::from(b[c])) + i32::from(b[n]) + 8) >> 4
            };
            rgb(l[x], sample(ua, ub), sample(va, vb))
        };
        pixels.push(single(0));
        let mut x = 1;
        while x + 8 <= width {
            let c = x / 2;
            let samples =
                |a: &[u8], b: &[u8]| interpolate(a[c..].first_chunk().unwrap(), b[c..].first_chunk().unwrap());
            let (u, v) = (samples(ua, ub), samples(va, vb));
            let l = l[x..].first_chunk::<8>().unwrap();
            let group: [Pixel; 8] = std::array::from_fn(|i| rgb(l[i], u[i], v[i]));
            pixels.extend_from_slice(&group);
            x += 8;
        }
        for i in x..width {
            pixels.push(single(i));
        }
    }
}

#[cfg(all(feature = "simd", target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn downsample(rows: [&[Pixel; 8]; 2], luma: [&mut [u8; 8]; 2], u: &mut [u8; 4], v: &mut [u8; 4]) {
    use core::arch::wasm32::*;
    use fearless_simd::{prelude::*, u8x16};
    let simd = fearless_simd::WasmSimd128::assume_supported();
    // Each RGBA word already holds R and B in the low bytes of two
    // adjacent i16 lanes. A signed dot product handles both. Keep G in
    // i32 lanes because its luma coefficient exceeds i16::MAX.
    let mut sums = [[i16x8_splat(0); 2]; 2];
    for (src, dst) in rows.into_iter().zip(luma) {
        let bytes = src.as_flattened();
        let luma4 = |chunk, acc: &mut [v128; 2]| {
            let v: v128 = u8x16::from_slice(simd, chunk).into();
            let rb = v128_and(v, i16x8_splat(255));
            let g = v128_and(u32x4_shr(v, 8), i32x4_splat(255));
            acc[0] = i16x8_add(acc[0], rb);
            acc[1] = i32x4_add(acc[1], g);
            let rb = i32x4_dot_i16x8(rb, i32x4_splat((6420 << 16) + 16839));
            let g = i32x4_mul(g, i32x4_splat(33059));
            i32x4_add(i32x4_add(rb, g), i32x4_splat((16 << 16) + 32768))
        };
        let a = luma4(&bytes[..16], &mut sums[0]);
        let b = luma4(&bytes[16..], &mut sums[1]);
        let y = u16x8_narrow_i32x4(u32x4_shr(a, 16), u32x4_shr(b, 16));
        *dst = i64x2_extract_lane::<0>(u8x16_narrow_i16x8(y, y)).to_le_bytes();
    }

    // Add adjacent columns after summing the two rows. Even the largest
    // 2x2 channel sum (1020) fits in i16. Round only after the transform.
    let combine = |a, b| i16x8_add(i32x4_shuffle::<0, 2, 4, 6>(a, b), i32x4_shuffle::<1, 3, 5, 7>(a, b));
    let rb = combine(sums[0][0], sums[1][0]);
    let green = combine(sums[0][1], sums[1][1]);
    let chroma = |r: i16, g, b: i16| {
        let rb = i32x4_dot_i16x8(rb, i16x8(r, b, r, b, r, b, r, b));
        let g = i32x4_mul(green, i32x4_splat(g));
        let bias = i32x4_splat((128 << 18) + (1 << 17));
        let x = u32x4_shr(i32x4_add(i32x4_add(rb, g), bias), 18);
        let x = u16x8_narrow_i32x4(x, x);
        i32x4_extract_lane::<0>(u8x16_narrow_i16x8(x, x)).to_le_bytes()
    };
    *u = chroma(-9719, -19081, 28800);
    *v = chroma(28800, -24116, -4684);
}

#[cfg(not(all(feature = "simd", target_arch = "wasm32", target_feature = "simd128")))]
// Process two rows together. Each group of four chroma samples consumes
// eight RGBA pixels from each row, with no rounding before subsampling.
#[inline(always)]
fn downsample(rows: [&[Pixel; 8]; 2], luma: [&mut [u8; 8]; 2], u: &mut [u8; 4], v: &mut [u8; 4]) {
    let mut sums = [[0i32; 8]; 3];
    for (src, dst) in rows.into_iter().zip(luma) {
        for i in 0..8 {
            let [r, g, b, _] = src[i].map(i32::from);
            dst[i] = (16 + ((16839 * r + 33059 * g + 6420 * b + 32768) >> 16)) as u8;
            sums[0][i] += r;
            sums[1][i] += g;
            sums[2][i] += b;
        }
    }
    for i in 0..4 {
        let [r, g, b] = sums.map(|channel| channel[2 * i] + channel[2 * i + 1]);
        let chroma = |c: i32| (128 + ((c + (1 << 17)) >> 18)) as u8;
        u[i] = chroma(-9719 * r - 19081 * g + 28800 * b);
        v[i] = chroma(28800 * r - 24116 * g - 4684 * b);
    }
}

pub(super) fn yuv(pixels: &[Pixel], w: usize, h: usize, [luma, u, v]: &mut [Plane; 3]) {
    for (y, lines) in luma.data.chunks_exact_mut(2 * luma.stride).enumerate() {
        let (top, bottom) = lines.split_at_mut(luma.stride);
        let src = |i: usize| &pixels[i.min(h - 1) * w..][..w];
        let rows = [src(y * 2), src(y * 2 + 1)];
        let start = y * u.stride;
        let u = &mut u.data[start..][..u.stride];
        let v = &mut v.data[start..][..v.stride];
        for x in (0..luma.stride).step_by(8) {
            let padded;
            let input = if x + 8 <= w {
                rows.map(|r| r[x..].first_chunk().unwrap())
            } else {
                // Replicate the last column through the padded macroblock.
                padded = rows.map(|r| std::array::from_fn(|i| r[(x + i).min(w - 1)]));
                padded.each_ref()
            };
            downsample(
                input,
                [top[x..].first_chunk_mut().unwrap(), bottom[x..].first_chunk_mut().unwrap()],
                u[x / 2..].first_chunk_mut().unwrap(),
                v[x / 2..].first_chunk_mut().unwrap(),
            );
        }
    }
}

#[test]
fn color_blocks_match_scalar_at_edges() {
    // Cover every tail length, both chroma phases and padded macroblocks.
    for w in 1usize..=35 {
        for h in 1usize..=5 {
            let pixels: Vec<Pixel> =
                (0..w * h).map(|i| [(i * 31) as u8, (i * 71 + 39) as u8, (i * 197 + 3) as u8, 255]).collect();
            let mut frame = super::planes(w.div_ceil(16), h.div_ceil(16)).unwrap();
            yuv(&pixels, w, h, &mut frame);
            let [luma, u, v] = &frame;
            let at = |x: usize, y: usize| pixels[y.min(h - 1) * w + x.min(w - 1)].map(i32::from);
            for (i, &sample) in luma.data.iter().enumerate() {
                let (x, y) = (i % luma.stride, i / luma.stride);
                let [r, g, b, _] = at(x, y);
                assert_eq!(sample, clip(16 + ((16839 * r + 33059 * g + 6420 * b + 32768) >> 16)));
                if x.is_multiple_of(2) && y.is_multiple_of(2) {
                    let sum = |k: usize| at(x, y)[k] + at(x + 1, y)[k] + at(x, y + 1)[k] + at(x + 1, y + 1)[k];
                    let [r, g, b] = [0, 1, 2].map(sum);
                    let chroma = |c: i32| 128 + ((c + (1 << 17)) >> 18);
                    assert_eq!(u.sample(x / 2, y / 2), chroma(-9719 * r - 19081 * g + 28800 * b));
                    assert_eq!(v.sample(x / 2, y / 2), chroma(28800 * r - 24116 * g - 4684 * b));
                }
            }
            let mut out = Vec::new();
            rgba(&frame, w, h, &mut out);
            assert_eq!(out.len(), w * h);
            for (i, &pixel) in out.iter().enumerate() {
                let (x, y) = (i % w, i / w);
                let neighbor = |i: usize, n: usize| {
                    if i.is_multiple_of(2) { i.saturating_sub(1) / 2 } else { (i + 1).min(n - 1) / 2 }
                };
                let (a, b) = (neighbor(x, w), neighbor(y, h));
                let sample = |p: &Plane| {
                    (9 * p.sample(x / 2, y / 2) + 3 * p.sample(x / 2, b) + 3 * p.sample(a, y / 2) + p.sample(a, b) + 8)
                        >> 4
                };
                assert_eq!(pixel, rgb(luma.sample(x, y) as u8, sample(u), sample(v)));
            }
        }
    }
}
