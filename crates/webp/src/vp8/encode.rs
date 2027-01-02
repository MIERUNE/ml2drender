//! One intra frame with 16x16 luma prediction, 8x8 chroma and Y2 DC coding.
use super::{
    Block, Context, Levels, Plane, color,
    entropy::{Counts, Partition, TokenWriter, Writer, probability},
    inverse, planes,
    predict::Border,
    quantizer, transpose4x4,
};
use crate::{Error, filled, reserved};

/// Encode straight, row-major RGBA8 as lossy WebP at quality 0..=100.
/// The color planes use 4:2:0 subsampling even at 100. Alpha is lossless.
/// Each dimension must be in 1..=16383. Use [crate::encode_rgba8] for exact RGB.
pub fn encode_lossy_rgba8(rgba: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>, Error> {
    if !(1..=16383).contains(&width) || !(1..=16383).contains(&height) || rgba.len() != (width * height * 4) as usize {
        return Err(Error::Dimensions);
    }
    if quality > 100 {
        return Err(Error::Quality);
    }
    let (w, h) = (width as usize, height as usize);
    let pixels = rgba.as_chunks::<4>().0;
    let (cols, rows) = (w.div_ceil(16), h.div_ceil(16));
    let mut frame = planes(cols, rows).ok_or(Error::TooLarge)?;
    color::yuv(pixels, w, h, &mut frame, 0);
    let mut coding = Coding::new(cols, rows, quality, false)?;
    coding.quantize(&mut frame, rows, 0)?;
    drop(frame);
    let (control, residual) = coding.finish()?;
    drop(coding);
    let alpha = pixels.iter().any(|p| p[3] != 255).then_some(|i: usize| pixels[i][3]);
    container(alpha, width, height, &control, &residual)
}

mod rows;
pub use rows::LossyRowEncoder;

// The probabilities precede the tokens they describe. Both entry points keep
// the same quantized coefficients, modes and entropy contexts until finish.
struct Coding {
    index: usize,
    q: [[Divisor; 2]; 3],
    counts: Counts,
    modes: Vec<(u8, u8, bool)>,
    store: Store,
    above: Vec<Context>,
    coded: u32,
}

impl Coding {
    fn new(cols: usize, rows: usize, quality: u8, pack: bool) -> Result<Self, Error> {
        let index = quantizer_index(quality);
        let q = quantizer(index as i32, [0; 5]).map(|pair| pair.map(|step| Divisor::new(step, BIAS)));
        Ok(Self {
            index,
            q,
            counts: Counts::new(),
            modes: reserved(cols * rows).ok_or(Error::TooLarge)?,
            store: Store { pack, ..Store::default() },
            above: filled(cols, Context::default()).ok_or(Error::TooLarge)?,
            coded: 0,
        })
    }

    #[inline]
    fn quantize(&mut self, frame: &mut [Plane; 3], rows: usize, border: usize) -> Result<(), Error> {
        let positions = |y: usize| [border + 16 * y, border + 8 * y, border + 8 * y];
        self.coded += cfg_select! {
            all(
                feature = "simd",
                any(
                    all(target_arch = "wasm32", target_feature = "simd128"),
                    all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
                    target_arch = "x86_64"
                )
            ) => fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                self.store.encode_frame(rows, &mut self.above, &mut self.modes, &mut self.counts, |mb, x, y| {
                    mb.encode_simd(simd, frame, x, positions(y), &self.q)
                })
            }),
            _ => self.store.encode_frame(rows, &mut self.above, &mut self.modes, &mut self.counts, |mb, x, y| {
                mb.encode(frame, x, positions(y), &self.q)
            }),
        }?;

        Ok(())
    }

    fn finish(&mut self) -> Result<(Partition, Partition), Error> {
        let mut header = Writer::new();
        header.number(4, 0)?; // YUV, clamp hint, no segmentation, normal filter
        header.number(6, self.index / 5)?;
        header.number(6, 0)?; // sharpness, no adjustments and one token partition
        header.number(7, self.index)?;
        header.number(6, 0)?; // no quantizer deltas or entropy refresh
        let probs = self.counts.write_probs(&mut header)?;
        let unskipped = probability([self.coded, self.modes.len() as u32 - self.coded]);
        header.bit(128, true)?;
        header.number(8, unskipped.into())?;

        let mut tokens = TokenWriter { out: Writer::new(), probs };
        let mut reader = std::mem::take(&mut self.store).cursor()?;
        self.above.fill(Context::default());
        for row in self.modes.chunks_exact(self.above.len()) {
            let mut left = Context::default();
            for (&(y, uv, skip), top) in row.iter().zip(&mut self.above) {
                header.bit(unskipped, skip)?;
                header.modes(y.into(), uv.into())?;
                if skip {
                    left.nonzero.fill(0);
                    top.nonzero.fill(0);
                } else {
                    reader.write_mb(&mut tokens, top, &mut left)?;
                }
            }
        }
        let control = header.finish()?;
        let residual = tokens.out.finish()?;
        if control.len() >= 1 << 19 {
            return Err(Error::TooLarge);
        }
        Ok((control, residual))
    }
}

// The VP8 quantization index increases with coarseness. This is libwebp's
// curve, so that a quality means about the same as in other encoders:
// 127 * (1 - cbrt(c)) where c is 2/3 of the quality below 75% and rises twice as fast above.
fn quantizer_index(quality: u8) -> usize {
    let q = u32::from(quality);
    let c = if q < 75 { 2 * q } else { 6 * q - 300 }; // of 300
    127 - (0..127u32).find(|n| 300 * n.pow(3) >= 127u32.pow(3) * c).unwrap_or(127) as usize
}

#[test]
fn quality_follows_libwebp() {
    // 127 * (1 - cbrt(c)) rounded down, as in VP8SetSegmentParams.
    for (quality, index) in [(0, 127), (50, 38), (75, 26), (80, 19), (95, 4), (100, 0)] {
        assert_eq!(quantizer_index(quality), index, "quality {quality}");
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
fn forward_dct_simd<S: fearless_simd::Simd>(
    simd: S,
    r0: fearless_simd::i32x4<S>,
    r1: fearless_simd::i32x4<S>,
    r2: fearless_simd::i32x4<S>,
    r3: fearless_simd::i32x4<S>,
) -> (fearless_simd::i32x4<S>, fearless_simd::i32x4<S>, fearless_simd::i32x4<S>, fearless_simd::i32x4<S>) {
    use super::transpose4x4_i32;
    use fearless_simd::{i32x4, prelude::*};
    let c21407 = i32x4::splat(simd, 21407);
    let c8867 = i32x4::splat(simd, 8867);
    let mask14 = i32x4::splat(simd, 0x3fff);
    let bias14 = i32x4::splat(simd, 1 << 14);

    // Pass 1 (vertical): input elements are in -255..=255 so all products fit in i32.
    let sum03 = r0 + r3;
    let diff03 = r0 - r3;
    let sum12 = r1 + r2;
    let diff12 = r1 - r2;
    let s0 = (sum03 + sum12) << 14;
    let s1 = diff03 * c21407 + diff12 * c8867;
    let s2 = (sum03 - sum12) << 14;
    let s3 = diff03 * c8867 - diff12 * c21407;

    let (t0, t1, t2, t3) = transpose4x4_i32(s0, s1, s2, s3);

    // Pass 2 (horizontal): split diff into (diff >> 14) * 2^14 + (diff & 0x3fff)
    // so every intermediate product stays within signed i32 while matching exact
    // 64-bit ((v + 2^28) >> 29).
    let sum03 = t0 + t3;
    let diff03 = t0 - t3;
    let sum12 = t1 + t2;
    let diff12 = t1 - t2;
    let col0 = (sum03 + sum12 + bias14) >> 15;
    let col2 = (sum03 - sum12 + bias14) >> 15;
    let ad_hi = diff03 >> 14;
    let ad_lo = diff03 & mask14;
    let bc_hi = diff12 >> 14;
    let bc_lo = diff12 & mask14;
    let col1 = (ad_hi * c21407 + bc_hi * c8867 + ((ad_lo * c21407 + bc_lo * c8867) >> 14) + bias14) >> 15;
    let col3 = (ad_hi * c8867 - bc_hi * c21407 + ((ad_lo * c8867 - bc_lo * c21407) >> 14) + bias14) >> 15;

    transpose4x4_i32(col0, col1, col2, col3)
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
fn forward_dct_simd_matches_scalar() {
    use fearless_simd::{i32x4, prelude::*};
    let mut state = 0x1234_5678_9abc_def0u64;
    let mut next = || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((state >> 33) as i32).rem_euclid(511) - 255
    };
    fearless_simd::dispatch!(fearless_simd::Level::new(), simd => {
        for case in 0..4096 {
            let input: Block = match case {
                0 => [255; 16],
                1 => [-255; 16],
                2 => std::array::from_fn(|i| if (i + i / 4) % 2 == 0 { 255 } else { -255 }),
                3 => std::array::from_fn(|i| if i % 4 < 2 { 255 } else { -255 }),
                4 => std::array::from_fn(|i| if i < 8 { 255 } else { -255 }),
                _ => std::array::from_fn(|_| next()),
            };
            let expected = forward_dct(input);
            let r0 = i32x4::from_slice(simd, &input[0..4]);
            let r1 = i32x4::from_slice(simd, &input[4..8]);
            let r2 = i32x4::from_slice(simd, &input[8..12]);
            let r3 = i32x4::from_slice(simd, &input[12..16]);
            let (o0, o1, o2, o3) = forward_dct_simd(simd, r0, r1, r2, r3);
            let mut got = [0i32; 16];
            got[0..4].copy_from_slice(&o0.to_array());
            got[4..8].copy_from_slice(&o1.to_array());
            got[8..12].copy_from_slice(&o2.to_array());
            got[12..16].copy_from_slice(&o3.to_array());
            assert_eq!(got, expected, "case {case} input={input:?}");
        }
    });
}

// Forward DCT with sqrt(2)*cos(pi/8) and sqrt(2)*sin(pi/8) in Q14.
#[cfg_attr(
    all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )
    ),
    allow(dead_code)
)]
fn forward_dct(input: Block) -> Block {
    let mut tmp = [0i64; 16];
    for j in 0..4 {
        let [a, b, c, d] = std::array::from_fn(|i| i64::from(input[4 * j + i]));
        let v = [
            (a + b + c + d) << 14,
            21407 * (a - d) + 8867 * (b - c),
            (a - b - c + d) << 14,
            8867 * (a - d) - 21407 * (b - c),
        ];
        for i in 0..4 {
            tmp[i * 4 + j] = v[i];
        }
    }
    let mut out = [0; 16];
    for i in 0..4 {
        let [a, b, c, d] = std::array::from_fn(|j| tmp[4 * i + j]);
        let v = [
            (a + b + c + d) << 14,
            21407 * (a - d) + 8867 * (b - c),
            (a - b - c + d) << 14,
            8867 * (a - d) - 21407 * (b - c),
        ];
        for j in 0..4 {
            out[4 * j + i] = ((v[j] + (1 << 28)) >> 29) as i32;
        }
    }
    out
}

// Forward 4x4 Walsh-Hadamard transform for Y2 DC coefficients, normalized by 2.
fn forward_walsh(input: Block) -> Block {
    let r = [
        [input[0], input[1], input[2], input[3]],
        [input[4], input[5], input[6], input[7]],
        [input[8], input[9], input[10], input[11]],
        [input[12], input[13], input[14], input[15]],
    ];
    let pass = |[a, b, c, d]: [[i32; 4]; 4]| -> [[i32; 4]; 4] {
        [
            std::array::from_fn(|i| a[i] + b[i] + c[i] + d[i]),
            std::array::from_fn(|i| a[i] + b[i] - c[i] - d[i]),
            std::array::from_fn(|i| a[i] - b[i] - c[i] + d[i]),
            std::array::from_fn(|i| a[i] - b[i] + c[i] - d[i]),
        ]
    };
    let t = transpose4x4(pass(r));
    let w = transpose4x4(pass(t));
    let mut out = [0; 16];
    for j in 0..4 {
        for i in 0..4 {
            out[4 * j + i] = (w[j][i] + 1) >> 1;
        }
    }
    out
}

// One divisor per quantization step, shared by every macroblock. Rounding
// 2^shift / step upward adds less than 1/step to the quotient whenever
// the dividend is below 32768. That cannot cross the next integer.
// DCT magnitudes are at most 8*255, Y2 at most 8 times that again.
// Including the bias (<=220), the product still fits in signed i32.
// libwebp's rounding for luma AC. It makes files 4-7% smaller for about 0.3 dB.
const BIAS: i32 = 110;

#[derive(Clone, Copy)]
struct Divisor {
    step: i32,
    bias: i32,
    multiplier: i32,
    shift: u32,
}

impl Divisor {
    // The bias is in 1/256 step. Below 128 it favors smaller levels, which take fewer bits.
    fn new(step: i32, bias: i32) -> Self {
        let shift = 16 + step.ilog2();
        let multiplier = ((1 << shift) + step - 1) / step;
        Self { step, bias: (step * bias) >> 8, multiplier, shift }
    }

    #[inline(always)]
    fn round(self, value: i32) -> i32 {
        let n = ((value.abs() + self.bias) * self.multiplier) >> self.shift;
        // Restore the sign without branching on individual coefficients.
        let sign = value >> 31;
        (n ^ sign) - sign
    }
}

#[cfg_attr(
    all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )
    ),
    allow(dead_code)
)]
#[inline(always)]
fn quantize_only(data: Block, [dc, ac]: [Divisor; 2], out: &mut Levels) -> bool {
    let first = dc.round(data[0]);
    let mut any = 0;
    for (dst, v) in out.iter_mut().zip(data) {
        let q = ac.round(v);
        *dst = q as i16;
        any |= q;
    }
    out[0] = first as i16;
    (any | first) != 0
}

#[inline(always)]
fn quantize(data: Block, [dc, ac]: [Divisor; 2], out: &mut Levels) -> (Block, bool, bool) {
    // Run the uniform AC operation across complete vectors and replace DC.
    let first = dc.round(data[0]);
    let mut recon = [0; 16];
    let mut any_ac = 0;
    for (i, (dst, v)) in out.iter_mut().zip(data).enumerate() {
        let q = ac.round(v);
        *dst = q as i16;
        recon[i] = q * ac.step;
        if i != 0 {
            any_ac |= q;
        }
    }
    out[0] = first as i16;
    recon[0] = first * dc.step;
    (recon, (any_ac | first) != 0, any_ac != 0)
}

#[test]
fn reciprocal_rounding_matches_division() {
    for index in 0..128 {
        for step in quantizer(index, [0; 5]).into_iter().flatten() {
            for bias in [0, BIAS, 128] {
                let divisor = Divisor::new(step, bias);
                for n in -16320i32..=16320 {
                    let expected = n.signum() * ((n.abs() + step * bias / 256) / step);
                    assert_eq!(divisor.round(n), expected, "step={step} n={n}");
                }
            }
        }
    }
}

struct BorderBlocks {
    dc: [i32; 16],
    recon: [Block; 7],
    has_ac: [bool; 7],
    pos: [(usize, usize, usize); 7],
    len: usize,
}

impl BorderBlocks {
    fn new() -> Self {
        Self { dc: [0; 16], recon: [[0; 16]; 7], has_ac: [false; 7], pos: [(0, 0, 0); 7], len: 0 }
    }
}

struct Macroblock {
    y: usize,
    uv: usize,
    nonzero_mask: u32,
    // Y2 followed by 16 luma blocks and 4 blocks for each chroma plane.
    levels: [Levels; 25],
}

impl Macroblock {
    fn new() -> Self {
        Self { y: 0, uv: 0, nonzero_mask: 0, levels: [[0; 16]; 25] }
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
    fn encode_simd<S: fearless_simd::Simd>(
        &mut self,
        simd: S,
        frame: &mut [Plane; 3],
        x: usize,
        y: [usize; 3],
        q: &[[Divisor; 2]; 3],
    ) {
        let sizes = [16, 8, 8];
        let edges: [Border; 3] = std::array::from_fn(|i| Border::new(&frame[i], x * sizes[i], y[i], sizes[i]));
        let cost = |i: usize| edges[i].costs_simd(simd, &frame[i], x * sizes[i], y[i], sizes[i]);
        let (yc, uc, vc) = (cost(0), cost(1), cost(2));
        let ymode = (0..4).min_by_key(|&i| yc[i]).unwrap();
        let uv = (0..4).min_by_key(|&i| uc[i] + vc[i]).unwrap();
        self.y = ymode;
        self.uv = uv;
        self.nonzero_mask = 0;
        let errors = [yc[ymode], uc[uv], vc[uv]];
        let mut pred = [[0u8; 16]; 16];
        for (i, p) in frame.iter_mut().enumerate() {
            // A perfect predictor already matches every sample in this plane.
            if errors[i] == 0 {
                continue;
            }
            let n = sizes[i];
            let side = n / 4;
            let (px, py) = (x * n, y[i]);
            let base = [1, 17, 21][i];
            let mode = if i == 0 { ymode } else { uv };
            edges[i].fill_large_simd(simd, mode, n, &mut pred);
            // Later macroblocks read only the bottom row and right column of blocks.
            let mut borders = BorderBlocks::new();
            let q_pair = q[if i == 0 { 0 } else { 2 }];
            self.encode_plane_blocks_simd(simd, p, &pred, (px, py), (side, i == 0, base), q_pair, &mut borders);
            if i == 0 {
                let y2_c = forward_walsh(borders.dc);
                let (y2_recon, y2_nz, _) = quantize(y2_c, q[1], &mut self.levels[0]);
                if y2_nz {
                    self.nonzero_mask |= 1;
                    let y2_dc = inverse(y2_recon, true);
                    for k in 0..borders.len {
                        let (rx, ry, j) = borders.pos[k];
                        let d = y2_dc[j];
                        if borders.has_ac[k] {
                            borders.recon[k][0] = d;
                            p.add_ac_simd(simd, rx, ry, borders.recon[k]);
                        } else if d != 0 {
                            p.add_dc(rx, ry, d);
                        }
                    }
                } else {
                    for k in 0..borders.len {
                        if borders.has_ac[k] {
                            let (rx, ry, _) = borders.pos[k];
                            p.add_ac_simd(simd, rx, ry, borders.recon[k]);
                        }
                    }
                }
            } else {
                for k in 0..borders.len {
                    let (rx, ry, _) = borders.pos[k];
                    if borders.has_ac[k] {
                        p.add_ac_simd(simd, rx, ry, borders.recon[k]);
                    } else if borders.recon[k][0] != 0 {
                        p.add_dc(rx, ry, borders.recon[k][0]);
                    }
                }
            }
        }
    }

    #[cfg(not(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )
    )))]
    fn encode(&mut self, frame: &mut [Plane; 3], x: usize, y: [usize; 3], q: &[[Divisor; 2]; 3]) {
        let sizes = [16, 8, 8];
        let edges: [Border; 3] = std::array::from_fn(|i| Border::new(&frame[i], x * sizes[i], y[i], sizes[i]));
        let cost = |i: usize| edges[i].costs(&frame[i], x * sizes[i], y[i], sizes[i]);
        let (yc, uc, vc) = (cost(0), cost(1), cost(2));
        let ymode = (0..4).min_by_key(|&i| yc[i]).unwrap();
        let uv = (0..4).min_by_key(|&i| uc[i] + vc[i]).unwrap();
        self.y = ymode;
        self.uv = uv;
        self.nonzero_mask = 0;
        let errors = [yc[ymode], uc[uv], vc[uv]];
        let mut pred = [[0u8; 16]; 16];
        for (i, p) in frame.iter_mut().enumerate() {
            // A perfect predictor already matches every sample in this plane.
            if errors[i] == 0 {
                continue;
            }
            let n = sizes[i];
            let side = n / 4;
            let (px, py) = (x * n, y[i]);
            let base = [1, 17, 21][i];
            let mode = if i == 0 { ymode } else { uv };
            edges[i].fill_large(mode, n, &mut pred);
            // Later macroblocks read only the bottom row and right column of blocks.
            let mut borders = BorderBlocks::new();
            let q_pair = q[if i == 0 { 0 } else { 2 }];
            self.encode_plane_blocks(p, &pred, (px, py), (side, i == 0, base), q_pair, &mut borders);
            if i == 0 {
                let y2_c = forward_walsh(borders.dc);
                let (y2_recon, y2_nz, _) = quantize(y2_c, q[1], &mut self.levels[0]);
                if y2_nz {
                    self.nonzero_mask |= 1;
                    let y2_dc = inverse(y2_recon, true);
                    for k in 0..borders.len {
                        let (rx, ry, j) = borders.pos[k];
                        let d = y2_dc[j];
                        if borders.has_ac[k] {
                            borders.recon[k][0] = d;
                            p.add_ac(rx, ry, borders.recon[k]);
                        } else if d != 0 {
                            p.add_dc(rx, ry, d);
                        }
                    }
                } else {
                    for k in 0..borders.len {
                        if borders.has_ac[k] {
                            let (rx, ry, _) = borders.pos[k];
                            p.add_ac(rx, ry, borders.recon[k]);
                        }
                    }
                }
            } else {
                for k in 0..borders.len {
                    let (rx, ry, _) = borders.pos[k];
                    if borders.has_ac[k] {
                        p.add_ac(rx, ry, borders.recon[k]);
                    } else if borders.recon[k][0] != 0 {
                        p.add_dc(rx, ry, borders.recon[k][0]);
                    }
                }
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
    #[expect(clippy::too_many_arguments)]
    #[inline(always)]
    fn encode_plane_blocks_simd<S: fearless_simd::Simd>(
        &mut self,
        simd: S,
        p: &mut Plane,
        pred: &[[u8; 16]; 16],
        (px, py): (usize, usize),
        (side, is_luma, base): (usize, bool, usize),
        [dc_q, ac_q]: [Divisor; 2],
        borders: &mut BorderBlocks,
    ) {
        use fearless_simd::{i16x8, i32x4, prelude::*, u8x16, u32x4};
        let ac_bias = i32x4::splat(simd, ac_q.bias);
        let ac_mult = i32x4::splat(simd, ac_q.multiplier);
        let ac_step = i32x4::splat(simd, ac_q.step);
        let ac_shift = ac_q.shift;
        let no_dc_mask = i32x4::from_slice(simd, &[0, -1, -1, -1]);

        let round_ac = |v: i32x4<_>| -> i32x4<_> {
            let sign = v >> 31;
            let abs_v = (v ^ sign) - sign;
            let n = ((abs_v + ac_bias) * ac_mult) >> ac_shift;
            (n ^ sign) - sign
        };

        let stride = p.stride;
        for j in 0..side * side {
            let (bx_i, by_i) = (j % side, j / side);
            let is_border = bx_i + 1 == side || by_i + 1 == side;
            let (bx, by) = (4 * bx_i, 4 * by_i);
            let p0 = *pred[by][bx..].first_chunk::<4>().unwrap();
            let p1 = *pred[by + 1][bx..].first_chunk::<4>().unwrap();
            let p2 = *pred[by + 2][bx..].first_chunk::<4>().unwrap();
            let p3 = *pred[by + 3][bx..].first_chunk::<4>().unwrap();
            let base_idx = (py + by) * stride + px + bx;
            let (s0, s1, s2, s3) = if is_border {
                let s0 = std::mem::replace(p.data[base_idx..].first_chunk_mut::<4>().unwrap(), p0);
                let s1 = std::mem::replace(p.data[base_idx + stride..].first_chunk_mut::<4>().unwrap(), p1);
                let s2 = std::mem::replace(p.data[base_idx + 2 * stride..].first_chunk_mut::<4>().unwrap(), p2);
                let s3 = std::mem::replace(p.data[base_idx + 3 * stride..].first_chunk_mut::<4>().unwrap(), p3);
                (s0, s1, s2, s3)
            } else {
                let s0 = *p.data[base_idx..].first_chunk::<4>().unwrap();
                let s1 = *p.data[base_idx + stride..].first_chunk::<4>().unwrap();
                let s2 = *p.data[base_idx + 2 * stride..].first_chunk::<4>().unwrap();
                let s3 = *p.data[base_idx + 3 * stride..].first_chunk::<4>().unwrap();
                (s0, s1, s2, s3)
            };
            let sw = [u32::from_le_bytes(s0), u32::from_le_bytes(s1), u32::from_le_bytes(s2), u32::from_le_bytes(s3)];
            let pw = [u32::from_le_bytes(p0), u32::from_le_bytes(p1), u32::from_le_bytes(p2), u32::from_le_bytes(p3)];
            let s16 = u8x16::from_bytes(u32x4::from_slice(simd, &sw).to_bytes());
            let p16 = u8x16::from_bytes(u32x4::from_slice(simd, &pw).to_bytes());
            let (s_lo, s_hi) = s16.widen();
            let (p_lo, p_hi) = p16.widen();
            let d_lo = i16x8::from_bytes(s_lo.to_bytes()) - i16x8::from_bytes(p_lo.to_bytes());
            let d_hi = i16x8::from_bytes(s_hi.to_bytes()) - i16x8::from_bytes(p_hi.to_bytes());
            let (r0, r1) = d_lo.widen();
            let (r2, r3) = d_hi.widen();

            let (o0, o1, o2, o3) = forward_dct_simd(simd, r0, r1, r2, r3);
            let c0 = o0[0];
            let first = if is_luma {
                borders.dc[j] = c0;
                0
            } else {
                dc_q.round(c0)
            };
            let q0 = round_ac(o0);
            let q1 = round_ac(o1);
            let q2 = round_ac(o2);
            let q3 = round_ac(o3);

            let dst_levels = &mut self.levels[base + j];
            let q0a = q0.to_array();
            let q1a = q1.to_array();
            let q2a = q2.to_array();
            let q3a = q3.to_array();
            dst_levels[0] = first as i16;
            dst_levels[1] = q0a[1] as i16;
            dst_levels[2] = q0a[2] as i16;
            dst_levels[3] = q0a[3] as i16;
            dst_levels[4] = q1a[0] as i16;
            dst_levels[5] = q1a[1] as i16;
            dst_levels[6] = q1a[2] as i16;
            dst_levels[7] = q1a[3] as i16;
            dst_levels[8] = q2a[0] as i16;
            dst_levels[9] = q2a[1] as i16;
            dst_levels[10] = q2a[2] as i16;
            dst_levels[11] = q2a[3] as i16;
            dst_levels[12] = q3a[0] as i16;
            dst_levels[13] = q3a[1] as i16;
            dst_levels[14] = q3a[2] as i16;
            dst_levels[15] = q3a[3] as i16;

            let any_ac_v = (q0 & no_dc_mask) | q1 | q2 | q3;
            let any_ac_a = any_ac_v.to_array();
            let any_ac = (any_ac_a[0] | any_ac_a[1] | any_ac_a[2] | any_ac_a[3]) != 0;
            if any_ac || first != 0 {
                self.nonzero_mask |= 1u32 << (base + j);
            }
            if is_border {
                let b = borders.len;
                let recon = &mut borders.recon[b];
                if any_ac {
                    recon[0..4].copy_from_slice(&(q0 * ac_step).to_array());
                    recon[4..8].copy_from_slice(&(q1 * ac_step).to_array());
                    recon[8..12].copy_from_slice(&(q2 * ac_step).to_array());
                    recon[12..16].copy_from_slice(&(q3 * ac_step).to_array());
                }
                recon[0] = first * dc_q.step;
                borders.has_ac[b] = any_ac;
                borders.pos[b] = (px + bx, py + by, j);
                borders.len = b + 1;
            }
        }
    }

    #[cfg(not(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )
    )))]
    fn encode_plane_blocks(
        &mut self,
        p: &mut Plane,
        pred: &[[u8; 16]; 16],
        (px, py): (usize, usize),
        (side, is_luma, base): (usize, bool, usize),
        q_pair: [Divisor; 2],
        borders: &mut BorderBlocks,
    ) {
        for j in 0..side * side {
            let (bx_i, by_i) = (j % side, j / side);
            let is_border = bx_i + 1 == side || by_i + 1 == side;
            let (bx, by) = (4 * bx_i, 4 * by_i);
            let mut residual = [0; 16];
            if is_border {
                for (k, row) in residual.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let idx = (py + by + k) * p.stride + px + bx;
                    let dst = p.data[idx..].first_chunk_mut::<4>().unwrap();
                    let prediction = *pred[by + k][bx..].first_chunk::<4>().unwrap();
                    let samples = std::mem::replace(dst, prediction);
                    *row = std::array::from_fn(|l| i32::from(samples[l]) - i32::from(prediction[l]));
                }
            } else {
                for (k, row) in residual.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let idx = (py + by + k) * p.stride + px + bx;
                    let samples = *p.data[idx..].first_chunk::<4>().unwrap();
                    let prediction = *pred[by + k][bx..].first_chunk::<4>().unwrap();
                    *row = std::array::from_fn(|l| i32::from(samples[l]) - i32::from(prediction[l]));
                }
            }
            let mut c = forward_dct(residual);
            if is_luma {
                borders.dc[j] = std::mem::take(&mut c[0]);
            }
            let dst_levels = &mut self.levels[base + j];
            if is_border {
                let (recon, nz, has_ac) = quantize(c, q_pair, dst_levels);
                if nz {
                    self.nonzero_mask |= 1u32 << (base + j);
                }
                let b = borders.len;
                borders.recon[b] = recon;
                borders.has_ac[b] = has_ac;
                borders.pos[b] = (px + bx, py + by, j);
                borders.len = b + 1;
            } else if quantize_only(c, q_pair, dst_levels) {
                self.nonzero_mask |= 1u32 << (base + j);
            }
        }
    }
}

// The levels of the coded macroblocks. Each block takes a count and its levels up to the last
// nonzero one, in fixed chunks so that growing never copies what is already there.
#[derive(Default)]
struct Store {
    chunks: Vec<Chunk>,
    active: Vec<i16>,
    len: usize,
    pack: bool,
}

enum Chunk {
    Raw(Vec<i16>),
    Packed(PackedLevels),
}

const CHUNK: usize = 1 << 15;
const MAX_MACROBLOCK: usize = 25 * 17;

impl Store {
    #[inline(always)]
    fn encode_frame(
        &mut self,
        rows: usize,
        above: &mut [Context],
        modes: &mut Vec<(u8, u8, bool)>,
        counts: &mut Counts,
        mut encode: impl FnMut(&mut Macroblock, usize, usize),
    ) -> Result<u32, Error> {
        let mut mb = Macroblock::new();
        let mut coded = 0;
        for y in 0..rows {
            let mut left = Context::default();
            for (x, top) in above.iter_mut().enumerate() {
                encode(&mut mb, x, y);
                let skip = mb.nonzero_mask == 0;
                modes.push((mb.y as u8, mb.uv as u8, skip));
                if skip {
                    left.nonzero.fill(0);
                    top.nonzero.fill(0);
                } else {
                    self.push_and_count(counts, &mb.levels, mb.nonzero_mask, top, &mut left)?;
                    coded += 1;
                }
            }
        }
        Ok(coded)
    }

    fn push_and_count(
        &mut self,
        counts: &mut Counts,
        levels: &[Levels; 25],
        nonzero_mask: u32,
        top: &mut Context,
        left: &mut Context,
    ) -> Result<(), Error> {
        if CHUNK - self.len < MAX_MACROBLOCK {
            self.save_chunk(self.pack)?;
            self.len = 0;
        }
        if self.active.is_empty() {
            self.active = filled(CHUNK, 0).ok_or(Error::TooLarge)?;
        }
        let chunk = &mut self.active;
        let mut len = self.len;
        for (i, block) in levels.iter().enumerate() {
            let (plane, base, n, j) = match i {
                0 => (1, 0, 1, 0),
                1..=16 => (0, 1, 4, i - 1),
                17..=20 => (2, 5, 2, i - 17),
                _ => (2, 7, 2, i - 21),
            };
            let a = &mut top.nonzero[base + j % n];
            let b = &mut left.nonzero[base + j / n];
            let nz = if (nonzero_mask >> i) & 1 == 0 {
                counts.block_empty(plane, usize::from(*a + *b));
                chunk[len] = 0;
                len += 1;
                0
            } else {
                let end = counts.block_into(plane, usize::from(*a + *b), block, &mut chunk[len + 1..len + 17]);
                chunk[len] = end as i16;
                if end == 0 {
                    len += 1;
                    0
                } else {
                    let start = usize::from(plane == 0);
                    len += 1 + (end - start);
                    1
                }
            };
            *a = nz;
            *b = nz;
        }
        self.len = len;
        Ok(())
    }

    // Only row input pays for packing. Reuse the working buffer whenever
    // a completed chunk can be stored more cheaply in packed form.
    fn save_chunk(&mut self, pack: bool) -> Result<(), Error> {
        self.chunks.try_reserve(1).map_err(|_| Error::TooLarge)?;
        let chunk = if pack && let Some(levels) = pack_levels(&self.active)? {
            Chunk::Packed(levels)
        } else {
            Chunk::Raw(std::mem::take(&mut self.active))
        };
        self.chunks.push(chunk);
        Ok(())
    }

    fn cursor(mut self) -> Result<StoreCursor, Error> {
        // The final chunk is about to be consumed. Leave it unpacked.
        if !self.active.is_empty() {
            self.save_chunk(false)?;
        }
        Ok(StoreCursor {
            chunked: self.pack && self.chunks.len() > 1,
            chunks: self.chunks.into_iter(),
            data: Vec::new(),
            at: CHUNK,
        })
    }
}

// Five bits cover -13..=18, including every block length (0..=16).
// Rare outliers are restored by index after unpacking the regular stream.
const LEVEL_BIAS: i16 = 13;
const PACKED_WORDS: usize = CHUNK / 16 * 5;
const _: () = assert!(CHUNK.is_multiple_of(128) && CHUNK <= 1 << 16);

struct PackedLevels {
    words: Vec<u16>,
    wide: bool,
}

// One bit per value. Each of eight masks covers every eighth value in
// a group of 128. A complete pass replaces every bit of the old masks.
fn mark_outliers(chunk: &[i16], masks: &mut [u16], bias: i16, max: u16) {
    for (group, masks) in chunk.as_chunks::<128>().0.iter().zip(masks.as_chunks_mut::<8>().0) {
        for v in group.as_chunks::<8>().0.iter().rev() {
            for i in 0..8 {
                masks[i] = (masks[i] << 1) | u16::from(v[i].wrapping_add(bias) as u16 > max);
            }
        }
    }
}

fn pack_levels(chunk: &[i16]) -> Result<Option<PackedLevels>, Error> {
    let mut masks = [0u16; CHUNK / 16];
    mark_outliers(chunk, &mut masks, LEVEL_BIAS, 31);
    let large = masks.iter().map(|b| b.count_ones() as usize).sum::<usize>();
    let mut size = PACKED_WORDS + 2 * large;
    let mut wide = false;
    // Each correction costs two words. Only check signed bytes when
    // enough corrections could be avoided to pay for the extra bits.
    if size > CHUNK / 2 {
        let outside = chunk.iter().filter(|&&v| !(-128..=127).contains(&v)).count();
        let byte_size = CHUNK / 2 + 2 * outside;
        if byte_size < size {
            size = byte_size;
            wide = true;
        }
    }
    if size >= CHUNK {
        return Ok(None);
    }

    let mut out = reserved(size).ok_or(Error::TooLarge)?;
    if wide {
        mark_outliers(chunk, &mut masks, 128, 255);
        out.resize(CHUNK / 2, 0);
        for (src, dst) in chunk.as_chunks::<16>().0.iter().zip(out.as_chunks_mut::<8>().0) {
            for i in 0..8 {
                dst[i] = (src[i] as u16 & 255) | ((src[i + 8] as u16) << 8);
            }
        }
    } else {
        out.resize(PACKED_WORDS, 0);
        pack_small(chunk, &mut out);
    }
    for (i, mut bits) in masks.iter().copied().enumerate() {
        while bits != 0 {
            let at = (i / 8) * 128 + i % 8 + 8 * bits.trailing_zeros() as usize;
            out.extend_from_slice(&[at as u16, chunk[at] as u16]);
            bits &= bits - 1;
        }
    }
    debug_assert_eq!(out.len(), size);
    Ok(Some(PackedLevels { words: out, wide }))
}

fn unpack_levels(packed: &PackedLevels, dst: &mut [i16]) {
    let words = &packed.words;
    let extra = if packed.wide {
        let (wide, extra) = words.split_at(CHUNK / 2);
        for (src, dst) in wide.as_chunks::<8>().0.iter().zip(dst.as_chunks_mut::<16>().0) {
            for i in 0..8 {
                dst[i] = src[i] as i8 as i16;
                dst[i + 8] = (src[i] as i16) >> 8;
            }
        }
        extra
    } else {
        let (small, extra) = words.split_at(PACKED_WORDS);
        unpack_small(small, dst);
        extra
    };
    for &[index, value] in extra.as_chunks::<2>().0 {
        dst[index as usize] = value as i16;
    }
}

// Each lane holds 16 values in five words. The low 15 bits of each
// word store three values. The five top bits together store the last.
// Work on eight independent lanes at a time for SIMD.
fn pack_small(chunk: &[i16], words: &mut [u16]) {
    for (src, dst) in chunk.as_chunks::<128>().0.iter().zip(words.as_chunks_mut::<40>().0) {
        for lane in 0..8 {
            let code = |i: usize| src[8 * i + lane].wrapping_add(LEVEL_BIAS) as u16 & 31;
            for j in 0..5 {
                dst[8 * j + lane] =
                    code(3 * j) | (code(3 * j + 1) << 5) | (code(3 * j + 2) << 10) | ((code(15) >> j) << 15);
            }
        }
    }
}

fn unpack_small(words: &[u16], dst: &mut [i16]) {
    for (src, dst) in words.as_chunks::<40>().0.iter().zip(dst.as_chunks_mut::<128>().0) {
        for lane in 0..8 {
            let mut last = 0;
            for j in 0..5 {
                let word = src[8 * j + lane];
                let at = 24 * j + lane;
                dst[at] = (word & 31) as i16 - LEVEL_BIAS;
                dst[at + 8] = ((word >> 5) & 31) as i16 - LEVEL_BIAS;
                dst[at + 16] = ((word >> 10) & 31) as i16 - LEVEL_BIAS;
                last |= (word >> 15) << j;
            }
            dst[120 + lane] = last as i16 - LEVEL_BIAS;
        }
    }
}

struct StoreCursor {
    chunked: bool,
    chunks: std::vec::IntoIter<Chunk>,
    data: Vec<i16>,
    at: usize,
}

impl StoreCursor {
    fn write_mb(&mut self, tokens: &mut TokenWriter, top: &mut Context, left: &mut Context) -> Result<(), Error> {
        if CHUNK - self.at < MAX_MACROBLOCK {
            match self.chunks.next().unwrap() {
                Chunk::Raw(values) => self.data = values,
                Chunk::Packed(levels) => {
                    if self.data.is_empty() {
                        self.data = filled(CHUNK, 0).ok_or(Error::TooLarge)?;
                    }
                    unpack_levels(&levels, &mut self.data);
                }
            }
            self.at = 0;
        }
        // Worst-case 25 blocks * 268 bytes < 7200 bytes.
        tokens.out.reserve(25 * 288, self.chunked)?;
        let mut state = tokens.state();
        let data = &self.data;
        for i in 0..25 {
            let (plane, base, n, j) = match i {
                0 => (1, 0, 1, 0),
                1..=16 => (0, 1, 4, i - 1),
                17..=20 => (2, 5, 2, i - 17),
                _ => (2, 7, 2, i - 21),
            };
            let a = &mut top.nonzero[base + j % n];
            let b = &mut left.nonzero[base + j / n];
            let end = data[self.at] as usize;
            let nz = if end == 0 {
                self.at += 1;
                state = tokens.block_empty_in(state, plane, usize::from(*a + *b));
                0
            } else {
                let start = usize::from(plane == 0);
                let count = end - start;
                let slice = &data[self.at + 1..self.at + 1 + count];
                self.at += 1 + count;
                state = tokens.block_zigzag_in(state, plane, usize::from(*a + *b), slice, end);
                1
            };
            *a = nz;
            *b = nz;
        }
        tokens.set_state(state);
        Ok(())
    }
}

// ALPH stores the green channel of a headerless VP8L stream. Horizontal
// differences turn flat coverage and gradients into long constant runs.
fn compress_alpha(alpha: impl Fn(usize) -> u8, width: u32, height: u32) -> Option<Vec<u8>> {
    let len = (width * height) as usize;
    let w = width as usize;
    let mut encoded = crate::rows::encode_rows(width, height, |y, x0, row| {
        let start = y * w + x0;
        let mut previous = if x0 > 0 {
            alpha(start - 1)
        } else if y == 0 {
            0
        } else {
            alpha(start - w)
        };
        for (x, dst) in row.iter_mut().enumerate() {
            let value = alpha(start + x);
            let a = value.wrapping_sub(previous);
            *dst = [a, a, a, 255];
            previous = value;
        }
    })
    .ok()?;
    let size = u32::from_le_bytes(encoded[16..20].try_into().ok()?) as usize;
    if size - 5 >= len {
        return None;
    }
    // Exclude RIFF padding. The caller borrows the stream after the VP8L header.
    encoded.truncate(20 + size);
    Some(encoded)
}

fn container(
    alpha: Option<impl Fn(usize) -> u8 + Copy>,
    width: u32,
    height: u32,
    control: &Partition,
    residual: &Partition,
) -> Result<Vec<u8>, Error> {
    let len = (width * height) as usize;
    let compressed = alpha.filter(|_| len >= 32).and_then(|a| compress_alpha(a, width, height));
    let alpha_body = compressed.as_deref().map(|bytes| &bytes[25..]);
    let alpha_len = 1 + alpha_body.map_or(len, <[u8]>::len);
    let mut out = Vec::new();
    let payload = 10 + control.len() + residual.len();
    let extra = if alpha.is_some() { 18 + 8 + alpha_len + alpha_len % 2 } else { 0 };
    let size = 20 + payload + payload % 2 + extra;
    if size > u32::MAX as usize - 1 {
        return Err(Error::TooLarge);
    }
    out.try_reserve_exact(size).map_err(|_| Error::TooLarge)?;
    out.extend_from_slice(b"RIFF\0\0\0\0WEBP");
    if let Some(alpha) = alpha {
        out.extend_from_slice(b"VP8X\x0a\0\0\0\x10\0\0\0");
        out.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
        out.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
        out.extend_from_slice(b"ALPH");
        out.extend_from_slice(&(alpha_len as u32).to_le_bytes());
        if let Some(data) = alpha_body {
            out.push(5); // VP8L compression, horizontal filter
            out.extend_from_slice(data);
        } else {
            out.push(0);
            out.extend((0..len).map(alpha));
        }
        if !out.len().is_multiple_of(2) {
            out.push(0);
        }
    }
    out.extend_from_slice(b"VP8 ");
    out.extend_from_slice(&(payload as u32).to_le_bytes());
    out.extend_from_slice(&((control.len() as u32) << 5 | 16).to_le_bytes()[..3]);
    out.extend_from_slice(&[0x9d, 1, 0x2a]);
    out.extend_from_slice(&(width as u16).to_le_bytes());
    out.extend_from_slice(&(height as u16).to_le_bytes());
    control.append_to(&mut out);
    residual.append_to(&mut out);
    if !payload.is_multiple_of(2) {
        out.push(0);
    }
    let riff = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&riff.to_le_bytes());
    Ok(out)
}

#[test]
fn packed_levels_preserve_every_value() {
    let mut decoded = vec![0; CHUNK];
    let mut values: Vec<_> = (0..CHUNK).map(|i| ((i * 13 + i / 128) % 32) as i16 - LEVEL_BIAS).collect();
    let packed = pack_levels(&values).unwrap().unwrap();
    assert_eq!(packed.words.len(), PACKED_WORDS);
    unpack_levels(&packed, &mut decoded);
    assert_eq!(values, decoded);

    // Exercise every possible i16 and every position of a correction.
    for lane in 0..4 {
        for offset in (0..=u16::MAX as usize).step_by(CHUNK / 4) {
            for (i, group) in values.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                *group = [-13, 0, 16, 18];
                group[lane] = (i + offset) as i16;
            }
            let packed = pack_levels(&values).unwrap().unwrap();
            unpack_levels(&packed, &mut decoded);
            assert_eq!(values, decoded);
        }
    }
    // Signed bytes save two words per avoided correction. At a tie,
    // keep five bits. A value outside both ranges still needs a correction.
    values.fill(0);
    values[0] = i16::MIN;
    let limit = (CHUNK / 2 - PACKED_WORDS) / 2;
    values[1..=limit].fill(-128);
    let packed = pack_levels(&values).unwrap().unwrap();
    assert!(!packed.wide);
    unpack_levels(&packed, &mut decoded);
    assert_eq!(values, decoded);
    values[CHUNK - 1] = 127;
    let packed = pack_levels(&values).unwrap().unwrap();
    assert!(packed.wide);
    assert_eq!(packed.words.len(), CHUNK / 2 + 2);
    unpack_levels(&packed, &mut decoded);
    assert_eq!(values, decoded);

    // Preserve raw storage once packing stops saving space.
    values.fill(0);
    let cutoff = (CHUNK - PACKED_WORDS) / 2;
    values[..cutoff - 1].fill(i16::MIN);
    let packed = pack_levels(&values).unwrap().unwrap();
    assert_eq!(packed.words.len(), CHUNK - 2);
    unpack_levels(&packed, &mut decoded);
    assert_eq!(values, decoded);
    values[cutoff - 1] = i16::MAX;
    assert!(pack_levels(&values).unwrap().is_none());
    values.fill(127);
    values[..CHUNK / 4].fill(128);
    assert!(pack_levels(&values).unwrap().is_none());
}
