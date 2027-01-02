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

#[cfg(not(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )
)))]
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

#[cfg(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )
))]
pub(super) fn rgba([luma, u, v]: &[Plane; 3], width: usize, height: usize, pixels: &mut Vec<Pixel>) {
    use fearless_simd::{i32x4, prelude::*, u8x16, u16x8, u32x4, u64x2};
    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
        let c3 = u16x8::splat(simd, 3);
        let c8 = u16x8::splat(simd, 8);
        let c19077 = i32x4::splat(simd, 19077);
        let c26149 = i32x4::splat(simd, 26149);
        let c14234 = i32x4::splat(simd, 14234);
        let c6419 = i32x4::splat(simd, 6419);
        let c13320 = i32x4::splat(simd, 13320);
        let c8708 = i32x4::splat(simd, 8708);
        let c33050 = i32x4::splat(simd, 33050);
        let c17685 = i32x4::splat(simd, 17685);
        let zero = i32x4::splat(simd, 0);
        let c255 = i32x4::splat(simd, 255);
        let alpha_ff = u32x4::splat(simd, 0xff00_0000);

        let load_uv4 = |u_slice: &[u8], v_slice: &[u8]| -> u16x8<_> {
            let uw = u32::from_le_bytes(*u_slice.first_chunk::<4>().unwrap());
            let vw = u32::from_le_bytes(*v_slice.first_chunk::<4>().unwrap());
            u8x16::from_bytes(u32x4::from_slice(simd, &[uw, vw, 0, 0]).to_bytes()).widen().0
        };

        let yuv4 = |y: u32x4<_>, u: u32x4<_>, v: u32x4<_>, dst: &mut [Pixel]| {
            let y = i32x4::from_bytes(y.to_bytes());
            let u = i32x4::from_bytes(u.to_bytes());
            let v = i32x4::from_bytes(v.to_bytes());
            let l = (y * c19077) >> 8;
            let r = ((l + ((v * c26149) >> 8) - c14234) >> 6).max(zero).min(c255);
            let g = ((l - ((u * c6419) >> 8) - ((v * c13320) >> 8) + c8708) >> 6).max(zero).min(c255);
            let b = ((l + ((u * c33050) >> 8) - c17685) >> 6).max(zero).min(c255);
            let packed = u32x4::from_bytes(r.to_bytes())
                | (u32x4::from_bytes(g.to_bytes()) << 8)
                | (u32x4::from_bytes(b.to_bytes()) << 16)
                | alpha_ff;
            u8x16::from_bytes(packed.to_bytes()).store_slice(dst[..4].as_flattened_mut());
        };

        let mut batch = [[0u8; 4]; 64];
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
                let n8 = ((width - x) / 8).min(8);
                for b_idx in 0..n8 {
                    let bx = x + b_idx * 8;
                    let c = bx / 2;
                    let a0 = load_uv4(&ua[c..], &va[c..]);
                    let a1 = load_uv4(&ua[c + 1..], &va[c + 1..]);
                    let b0 = load_uv4(&ub[c..], &vb[c..]);
                    let b1 = load_uv4(&ub[c + 1..], &vb[c + 1..]);
                    let vl = a0 * c3 + b0;
                    let vr = a1 * c3 + b1;
                    let even = (vl * c3 + vr + c8) >> 4;
                    let odd = (vl + vr * c3 + c8) >> 4;
                    let u8 = even.zip_low(odd);
                    let v8 = even.zip_high(odd);
                    let lw = u64::from_le_bytes(*l[bx..].first_chunk::<8>().unwrap());
                    let y8 = u8x16::from_bytes(u64x2::from_slice(simd, &[lw, 0]).to_bytes()).widen().0;
                    let (y_lo, y_hi) = y8.widen();
                    let (u_lo, u_hi) = u8.widen();
                    let (v_lo, v_hi) = v8.widen();
                    let dst = &mut batch[b_idx * 8..b_idx * 8 + 8];
                    yuv4(y_lo, u_lo, v_lo, &mut dst[..4]);
                    yuv4(y_hi, u_hi, v_hi, &mut dst[4..]);
                }
                pixels.extend_from_slice(&batch[..n8 * 8]);
                x += n8 * 8;
            }
            for i in x..width {
                pixels.push(single(i));
            }
        }
    });
}

#[cfg(not(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )
)))]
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

#[cfg(all(
    feature = "simd",
    any(all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"), target_arch = "x86_64")
))]
#[inline(always)]
fn downsample_simd<S: fearless_simd::Simd>(
    simd: S,
    rows: [&[Pixel; 8]; 2],
    luma: [&mut [u8; 8]; 2],
    u: &mut [u8; 4],
    v: &mut [u8; 4],
) {
    use fearless_simd::{i32x4, prelude::*, u8x16, u16x8, u32x4};
    let mask = u32x4::splat(simd, 255);
    let yr = i32x4::splat(simd, 16839);
    let yg = i32x4::splat(simd, 33059);
    let yb = i32x4::splat(simd, 6420);
    let ybias = i32x4::splat(simd, (16 << 16) + 32768);

    let mut sums = [[i32x4::splat(simd, 0); 3]; 2];
    for (src, dst) in rows.into_iter().zip(luma) {
        let bytes = src.as_flattened();
        let luma4 = |chunk: &[u8], acc: &mut [i32x4<_>; 3]| -> i32x4<_> {
            let w = u32x4::from_bytes(u8x16::from_slice(simd, chunk).to_bytes());
            let r = i32x4::from_bytes((w & mask).to_bytes());
            let g = i32x4::from_bytes(((w >> 8) & mask).to_bytes());
            let b = i32x4::from_bytes(((w >> 16) & mask).to_bytes());
            acc[0] += r;
            acc[1] += g;
            acc[2] += b;
            (r * yr + g * yg + b * yb + ybias) >> 16
        };
        let a = luma4(&bytes[..16], &mut sums[0]);
        let b = luma4(&bytes[16..], &mut sums[1]);
        // Each lane is in 16..=235; even u16 lanes hold the values directly.
        let y16 = u16x8::from_bytes(a.to_bytes()).unzip_low(u16x8::from_bytes(b.to_bytes()));
        let y8 = y16.narrow(y16).to_array();
        dst.copy_from_slice(&y8[..8]);
    }
    let pair_sum = |a: i32x4<_>, b: i32x4<_>| a.unzip_low(b) + a.unzip_high(b);
    let r = pair_sum(sums[0][0], sums[1][0]);
    let g = pair_sum(sums[0][1], sums[1][1]);
    let b = pair_sum(sums[0][2], sums[1][2]);
    let bias = i32x4::splat(simd, (128 << 18) + (1 << 17));
    let u4 =
        (r * i32x4::splat(simd, -9719) + g * i32x4::splat(simd, -19081) + b * i32x4::splat(simd, 28800) + bias) >> 18;
    let v4 =
        (r * i32x4::splat(simd, 28800) + g * i32x4::splat(simd, -24116) + b * i32x4::splat(simd, -4684) + bias) >> 18;
    let uv16 = u16x8::from_bytes(u4.to_bytes()).unzip_low(u16x8::from_bytes(v4.to_bytes()));
    let uv8 = uv16.narrow(uv16).to_array();
    u.copy_from_slice(&uv8[..4]);
    v.copy_from_slice(&uv8[4..8]);
}

#[cfg(not(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )
)))]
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

pub(super) fn yuv(pixels: &[Pixel], w: usize, h: usize, planes: &mut [Plane; 3], border: usize) {
    cfg_select! {
        all(
            feature = "simd",
            any(all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"), target_arch = "x86_64")
        ) => fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
            yuv_with(pixels, w, h, planes, border, |input, luma, u, v| downsample_simd(simd, input, luma, u, v));
        }),
        _ => yuv_with(pixels, w, h, planes, border, downsample),
    }
}

#[inline(always)]
fn yuv_with(
    pixels: &[Pixel],
    w: usize,
    h: usize,
    [luma, u, v]: &mut [Plane; 3],
    border: usize,
    mut block: impl FnMut([&[Pixel; 8]; 2], [&mut [u8; 8]; 2], &mut [u8; 4], &mut [u8; 4]),
) {
    // The first row of each plane can hold the previous band's reconstructed edge.
    let data = &mut luma.data[border * luma.stride..];
    for (y, lines) in data.chunks_exact_mut(2 * luma.stride).enumerate() {
        let (top, bottom) = lines.split_at_mut(luma.stride);
        let src = |i: usize| &pixels[i.min(h - 1) * w..][..w];
        let rows = [src(y * 2), src(y * 2 + 1)];
        let start = (border + y) * u.stride;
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
            block(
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
            yuv(&pixels, w, h, &mut frame, 0);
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
