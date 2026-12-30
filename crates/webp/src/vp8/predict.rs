//! Intra prediction from unfiltered reconstructed neighbors (RFC 6386 §12).
use super::{Plane, clip};

pub(super) struct Border {
    top: [i32; 16],
    left: [i32; 16],
    corner: i32,
    dc: i32,
}

impl Border {
    pub fn new(plane: &Plane, x: usize, y: usize, n: usize) -> Self {
        let mut top = [127; 16];
        let mut left = [129; 16];
        if y != 0 {
            for i in 0..n {
                top[i] = plane.sample(x + i, y - 1);
            }
        }
        if x != 0 {
            for i in 0..n {
                left[i] = plane.sample(x - 1, y + i);
            }
        }
        let corner = if y == 0 {
            127
        } else if x == 0 {
            129
        } else {
            plane.sample(x - 1, y - 1)
        };
        let mut sum = 0;
        let mut count = 0;
        if y != 0 || n == 4 {
            sum += top[..n].iter().sum::<i32>();
            count += n as i32;
        }
        if x != 0 || n == 4 {
            sum += left[..n].iter().sum::<i32>();
            count += n as i32;
        }
        let dc = if count == 0 { 128 } else { (sum + count / 2) / count };
        if n == 4 {
            // At the right edge of a macroblock all four subblock rows use
            // the same four samples above the next macroblock.
            let row = if x % 16 == 12 { y & !15 } else { y };
            if row != 0 {
                for i in 4..8 {
                    top[i] = plane.sample((x + i).min(plane.stride - 1), row - 1);
                }
            }
        }
        Self { top, left, corner, dc }
    }

    pub fn fill_large(&self, mode: usize, n: usize, out: &mut [[u8; 16]; 16]) {
        match mode {
            0 => {
                let dc = self.dc as u8;
                for row in &mut out[..n] {
                    row[..n].fill(dc);
                }
            }
            1 => {
                let top: [u8; 16] = self.top.map(|v| v as u8);
                for row in &mut out[..n] {
                    row[..n].copy_from_slice(&top[..n]);
                }
            }
            2 => {
                for (row, &l) in out[..n].iter_mut().zip(&self.left[..n]) {
                    row[..n].fill(l as u8);
                }
            }
            _ => {
                #[cfg(all(
                    feature = "simd",
                    any(
                        all(target_arch = "wasm32", target_feature = "simd128"),
                        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
                        target_arch = "x86_64"
                    )
                ))]
                {
                    use fearless_simd::{i16x8, prelude::*, u8x16, u16x8};
                    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                        let corner = i16x8::splat(simd, self.corner as i16);
                        let zero = i16x8::splat(simd, 0);
                        let c255 = i16x8::splat(simd, 255);
                        let d0 = i16x8::from_slice(simd, &std::array::from_fn::<i16, 8, _>(|i| self.top[i] as i16)) - corner;
                        if n == 16 {
                            let d1 = i16x8::from_slice(simd, &std::array::from_fn::<i16, 8, _>(|i| self.top[8 + i] as i16)) - corner;
                            for (row, &l) in out.iter_mut().zip(&self.left) {
                                let lv = i16x8::splat(simd, l as i16);
                                let a = u16x8::from_bytes((lv + d0).max(zero).min(c255).to_bytes());
                                let b = u16x8::from_bytes((lv + d1).max(zero).min(c255).to_bytes());
                                let packed: u8x16<_> = a.narrow(b);
                                packed.store_slice(row);
                            }
                        } else {
                            for (row, &l) in out[..8].iter_mut().zip(&self.left[..8]) {
                                let lv = i16x8::splat(simd, l as i16);
                                let a = u16x8::from_bytes((lv + d0).max(zero).min(c255).to_bytes());
                                let packed = a.narrow(a).to_array();
                                row[..8].copy_from_slice(&packed[..8]);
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
                {
                    let delta: [i32; 16] = self.top.map(|v| v - self.corner);
                    for (row, &l) in out[..n].iter_mut().zip(&self.left[..n]) {
                        for i in 0..n {
                            row[i] = clip(l + delta[i]);
                        }
                    }
                }
            }
        }
    }

    #[cfg(all(feature = "simd", target_arch = "wasm32", target_feature = "simd128"))]
    pub fn costs(&self, plane: &Plane, x: usize, y: usize, n: usize) -> [i32; 4] {
        use core::arch::wasm32::*;
        // Each dot product sums two squared residuals. The whole block
        // costs at most 16 * 16 * 255², so we can reduce once per mode.
        let mut scores = [i32x4_splat(0); 4];
        let dc = i16x8_splat(self.dc as i16);
        for dx in (0..n).step_by(8) {
            let t = self.top[dx..].first_chunk::<8>().unwrap();
            let [a, b, c, d, e, f, g, h] = t.map(|v| v as i16);
            let top = i16x8(a, b, c, d, e, f, g, h);
            let delta = i16x8_sub(top, i16x8_splat(self.corner as i16));
            for j in 0..n {
                let start = (y + j) * plane.stride + x + dx;
                let src = plane.data[start..].first_chunk::<8>().unwrap();
                let samples = u16x8_extend_low_u8x16(i64x2(i64::from_le_bytes(*src), 0));
                let left = i16x8_splat(self.left[j] as i16);
                let tm = i16x8_min(i16x8_max(i16x8_add(left, delta), i16x8_splat(0)), i16x8_splat(255));
                for (score, p) in scores.iter_mut().zip([dc, top, left, tm]) {
                    let d = i16x8_sub(samples, p);
                    *score = i32x4_add(*score, i32x4_dot_i16x8(d, d));
                }
            }
        }
        scores.map(|v| {
            i32x4_extract_lane::<0>(v)
                + i32x4_extract_lane::<1>(v)
                + i32x4_extract_lane::<2>(v)
                + i32x4_extract_lane::<3>(v)
        })
    }

    #[cfg(all(
        feature = "simd",
        any(all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"), target_arch = "x86_64")
    ))]
    pub fn costs(&self, plane: &Plane, x: usize, y: usize, n: usize) -> [i32; 4] {
        use fearless_simd::{i16x8, prelude::*, u8x16, u16x8, u32x4, u64x2};
        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
            let mut scores_lo = [u32x4::splat(simd, 0); 4];
            let mut scores_hi = [u32x4::splat(simd, 0); 4];
            let dc = i16x8::splat(simd, self.dc as i16);
            let corner = i16x8::splat(simd, self.corner as i16);
            let zero = i16x8::splat(simd, 0);
            let c255 = i16x8::splat(simd, 255);
            for dx in (0..n).step_by(8) {
                let t = self.top[dx..].first_chunk::<8>().unwrap().map(|v| v as i16);
                let top = i16x8::from_slice(simd, &t);
                let delta = top - corner;
                for j in 0..n {
                    let start = (y + j) * plane.stride + x + dx;
                    let src = u64::from_le_bytes(*plane.data[start..].first_chunk::<8>().unwrap());
                    let samples = i16x8::from_bytes(
                        u8x16::from_bytes(u64x2::from_slice(simd, &[src, 0]).to_bytes()).widen().0.to_bytes(),
                    );
                    let left = i16x8::splat(simd, self.left[j] as i16);
                    let tm = (left + delta).max(zero).min(c255);
                    for (k, p) in [dc, top, left, tm].into_iter().enumerate() {
                        let d = samples - p;
                        // |d| <= 255 so d*d <= 65025 fits in u16x8.
                        let sq = u16x8::from_bytes((d * d).to_bytes());
                        let (lo, hi) = sq.widen();
                        scores_lo[k] += lo;
                        scores_hi[k] += hi;
                    }
                }
            }
            std::array::from_fn(|k| {
                let s = (scores_lo[k] + scores_hi[k]).to_array();
                (s[0] + s[1] + s[2] + s[3]) as i32
            })
        })
    }

    #[cfg(not(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )
    )))]
    // Score eight independent samples per row. Keep the lanes separate
    // through all rows and reduce once for each prediction mode.
    pub fn costs(&self, plane: &Plane, x: usize, y: usize, n: usize) -> [i32; 4] {
        let mut scores = [[0i32; 8]; 4];
        for dx in (0..n).step_by(8) {
            let top = self.top[dx..].first_chunk::<8>().unwrap();
            for j in 0..n {
                let start = (y + j) * plane.stride + x + dx;
                let src = plane.data[start..].first_chunk::<8>().unwrap();
                let left = self.left[j];
                for k in 0..8 {
                    let value = i32::from(src[k]);
                    scores[0][k] += (value - self.dc).pow(2);
                    scores[1][k] += (value - top[k]).pow(2);
                    scores[2][k] += (value - left).pow(2);
                    scores[3][k] += (value - (left + top[k] - self.corner).clamp(0, 255)).pow(2);
                }
            }
        }
        scores.map(|lanes| lanes.into_iter().sum())
    }

    // Index the edge with 0 at the shared corner, increasing to the
    // right and decreasing downwards. Diagonal modes reuse shifted taps.
    fn small(&self, mode: usize, x: i32, y: i32) -> u8 {
        let edge = |k: i32| match k {
            0 => self.corner,
            1.. => self.top[(k - 1).min(7) as usize],
            _ => self.left[(-k - 1).min(3) as usize],
        };
        let half = |a, b| (edge(a) + edge(b) + 1) >> 1;
        let smooth = |i| (edge(i - 1) + 2 * edge(i) + edge(i + 1) + 2) >> 2;
        let slant = |k: i32, s: i32| {
            if k < -1 {
                smooth(s * (k + 1))
            } else if k & 1 != 0 {
                smooth(s * ((k + 1) / 2))
            } else {
                half(s * (k / 2), s * (k / 2 + 1))
            }
        };
        clip(match mode {
            0 => self.dc,
            1 => edge(x + 1) + edge(-y - 1) - self.corner,
            2 => smooth(x + 1),
            3 => smooth(-y - 1),
            4 => smooth(x + y + 2),
            5 => smooth(x - y),
            6 => slant(2 * x - y, 1),
            7 if x == 3 && y >= 2 => smooth(4 + y),
            7 if y & 1 == 0 => half(x + y / 2 + 1, x + y / 2 + 2),
            7 => smooth(x + y / 2 + 2),
            8 => slant(2 * y - x, -1),
            _ if x & 1 == 0 => half(-y - x / 2 - 1, -y - x / 2 - 2),
            _ => smooth(-y - x / 2 - 2),
        })
    }
}

impl Plane {
    pub fn predict(&mut self, x: usize, y: usize, n: usize, mode: usize) {
        let edge = Border::new(self, x, y, n);
        if n == 4 {
            for j in 0..4 {
                let start = (y + j) * self.stride + x;
                let row = &mut self.data[start..][..4];
                for i in 0..4 {
                    row[i] = edge.small(mode, i as i32, j as i32);
                }
            }
            return;
        }
        match mode {
            0 => {
                let dc = edge.dc as u8;
                for j in 0..n {
                    let start = (y + j) * self.stride + x;
                    self.data[start..start + n].fill(dc);
                }
            }
            1 => {
                let top: [u8; 16] = edge.top.map(|v| v as u8);
                for j in 0..n {
                    let start = (y + j) * self.stride + x;
                    self.data[start..start + n].copy_from_slice(&top[..n]);
                }
            }
            2 => {
                for j in 0..n {
                    let start = (y + j) * self.stride + x;
                    self.data[start..start + n].fill(edge.left[j] as u8);
                }
            }
            _ => {
                let mut tmp = [[0u8; 16]; 16];
                edge.fill_large(mode, n, &mut tmp);
                for j in 0..n {
                    let start = (y + j) * self.stride + x;
                    self.data[start..start + n].copy_from_slice(&tmp[j][..n]);
                }
            }
        }
    }
}

#[test]
fn costs_match_predicted_pixels() {
    let mut plane = Plane::new(32, 32).unwrap();
    for (i, value) in plane.data.iter_mut().enumerate() {
        *value = (i * 199 + i / 32 * 73) as u8;
    }
    for n in [8, 16] {
        for (x, y) in [(0, 0), (0, n), (n, 0), (n, n)] {
            let border = Border::new(&plane, x, y, n);
            let costs = border.costs(&plane, x, y, n);
            for (mode, cost) in costs.into_iter().enumerate() {
                let mut predicted = Plane { data: plane.data.clone(), stride: plane.stride };
                predicted.predict(x, y, n, mode);
                let expected: i32 =
                    plane.data.iter().zip(predicted.data).map(|(a, b)| i32::from(a.abs_diff(b)).pow(2)).sum();
                assert_eq!(cost, expected);
            }
        }
    }
}
