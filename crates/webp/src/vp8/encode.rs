//! One intra frame with 16x16 luma prediction, 8x8 chroma and Y2 DC coding.
use super::{
    Block, Context, Levels, Plane, color,
    entropy::{Counts, TokenWriter, Tokens, Writer, probability},
    inverse, planes,
    predict::Border,
    quantizer, walsh,
};
use crate::{Error, Pixel, filled, reserved};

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
    color::yuv(pixels, w, h, &mut frame);

    let index = quantizer_index(quality);
    let q = quantizer(index as i32, [0; 5]).map(|pair| pair.map(|step| Divisor::new(step, BIAS)));

    // Quantize the whole frame first. The probabilities precede the tokens they describe.
    let mut counts = Counts::new();
    let mut modes = reserved(cols * rows).ok_or(Error::TooLarge)?;
    let mut store = Store::default();
    let mut coded = 0;
    let mut above = filled(cols, Context::default()).ok_or(Error::TooLarge)?;
    for y in 0..rows {
        let mut left = Context::default();
        for (x, top) in above.iter_mut().enumerate() {
            let mb = Macroblock::encode(&mut frame, x, y, &q);
            let skip = mb.coeff.iter().all(|v| *v == [0; 16]);
            modes.push((mb.y as u8, mb.uv as u8, skip));
            if skip {
                left.nonzero.fill(0);
                top.nonzero.fill(0);
            } else {
                let mb = mb.coeff.map(|block| block.map(|v| v as i16));
                write(&mut counts, &mb, top, &mut left)?;
                store.push(&mb)?;
                coded += 1;
            }
        }
    }
    drop(frame);

    let mut header = Writer::new();
    header.number(4, 0)?; // YUV, clamp hint, no segmentation, normal filter
    header.number(6, index / 5)?;
    header.number(6, 0)?; // sharpness, no adjustments and one token partition
    header.number(7, index)?;
    header.number(6, 0)?; // no quantizer deltas or entropy refresh
    let probs = counts.write_probs(&mut header)?;
    let unskipped = probability([coded, modes.len() as u32 - coded]);
    header.bit(128, true)?;
    header.number(8, unskipped.into())?;

    let mut tokens = TokenWriter { out: Writer::new(), probs };
    let mut next = store.reader();
    above.fill(Context::default());
    for row in modes.chunks_exact(cols) {
        let mut left = Context::default();
        for (&(y, uv, skip), top) in row.iter().zip(&mut above) {
            header.bit(unskipped, skip)?;
            header.modes(y.into(), uv.into())?;
            if skip {
                left.nonzero.fill(0);
                top.nonzero.fill(0);
            } else {
                write(&mut tokens, &next(), top, &mut left)?;
            }
        }
    }
    let control = header.finish()?;
    let residual = tokens.out.finish()?;
    if control.len() >= 1 << 19 {
        return Err(Error::TooLarge);
    }
    container(pixels, width, height, &control, &residual)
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

// Forward DCT with sqrt(2)*cos(pi/8) and sqrt(2)*sin(pi/8) in Q14.
// For Y2 the Walsh basis has only +/-1 entries. Both normalize by 2.
fn forward(input: Block, y2: bool) -> Block {
    let mut tmp = [0i64; 16];
    for j in 0..4 {
        let row = std::array::from_fn(|i| input[4 * j + i]);
        let v = if y2 { walsh(row).map(i64::from) } else { dct(row.map(i64::from)) };
        for i in 0..4 {
            tmp[i * 4 + j] = v[i];
        }
    }
    let mut out = [0; 16];
    for i in 0..4 {
        let col = std::array::from_fn(|j| tmp[4 * i + j]);
        let v = if y2 { walsh(col.map(|n| n as i32)).map(i64::from) } else { dct(col) };
        let shift = if y2 { 1 } else { 29 };
        for j in 0..4 {
            out[4 * j + i] = ((v[j] + (1 << (shift - 1))) >> shift) as i32;
        }
    }
    out
}

fn dct([a, b, c, d]: [i64; 4]) -> [i64; 4] {
    [(a + b + c + d) << 14, 21407 * (a - d) + 8867 * (b - c), (a - b - c + d) << 14, 8867 * (a - d) - 21407 * (b - c)]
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

#[inline(always)]
fn quantize(data: &mut Block, [dc, ac]: [Divisor; 2]) -> Block {
    // Run the uniform AC operation across complete vectors and replace DC.
    let first = dc.round(data[0]);
    let mut recon = [0; 16];
    for (i, v) in data.iter_mut().enumerate() {
        *v = ac.round(*v);
        recon[i] = *v * ac.step;
    }
    data[0] = first;
    recon[0] = first * dc.step;
    recon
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

struct Macroblock {
    y: usize,
    uv: usize,
    // Y2 followed by 16 luma blocks and 4 blocks for each chroma plane.
    coeff: [Block; 25],
}

impl Macroblock {
    fn encode(frame: &mut [Plane; 3], x: usize, y: usize, q: &[[Divisor; 2]; 3]) -> Self {
        let sizes = [16, 8, 8];
        let edges: [Border; 3] = std::array::from_fn(|i| Border::new(&frame[i], x * sizes[i], y * sizes[i], sizes[i]));
        let cost = |i: usize| edges[i].costs(&frame[i], x * sizes[i], y * sizes[i], sizes[i]);
        let (yc, uc, vc) = (cost(0), cost(1), cost(2));
        let ymode = (0..4).min_by_key(|&i| yc[i]).unwrap();
        let uv = (0..4).min_by_key(|&i| uc[i] + vc[i]).unwrap();
        let mut coeff = [[0; 16]; 25];
        let errors = [yc[ymode], uc[uv], vc[uv]];
        for (i, p) in frame.iter_mut().enumerate() {
            // A perfect predictor already matches every sample in this plane.
            if errors[i] == 0 {
                continue;
            }
            let n = sizes[i];
            let (px, py) = (x * n, y * n);
            let base = [1, 17, 21][i];
            let mode = if i == 0 { ymode } else { uv };
            let mut dc = [0; 16];
            let mut decoded = [[0; 16]; 16];
            for j in 0..(n / 4).pow(2) {
                let (bx, by) = (4 * (j % (n / 4)), 4 * (j / (n / 4)));
                let mut residual = [0; 16];
                for (k, row) in residual.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let idx = (py + by + k) * p.stride + px + bx;
                    let dst = p.data[idx..].first_chunk_mut::<4>().unwrap();
                    let prediction = edges[i].large_row(mode, bx, by + k);
                    let samples = std::mem::replace(dst, prediction);
                    *row = std::array::from_fn(|l| i32::from(samples[l]) - i32::from(prediction[l]));
                }
                let c = &mut coeff[base + j];
                *c = forward(residual, false);
                if i == 0 {
                    dc[j] = std::mem::take(&mut c[0]);
                }
                decoded[j] = quantize(c, q[if i == 0 { 0 } else { 2 }]);
            }
            if i == 0 {
                coeff[0] = forward(dc, true);
                let dc = inverse(quantize(&mut coeff[0], q[1]), true);
                for j in 0..16 {
                    decoded[j][0] = dc[j];
                }
            }
            // Later macroblocks read only the bottom and right edges, before loop filtering.
            let side = n / 4;
            for row in 0..side - 1 {
                p.add(px + n - 4, py + 4 * row, decoded[(row + 1) * side - 1]);
            }
            for col in 0..side {
                p.add(px + 4 * col, py + n - 4, decoded[(side - 1) * side + col]);
            }
        }
        Self { y: ymode, uv, coeff }
    }
}

// The levels of the coded macroblocks. Each block takes a count and its levels up to the last
// nonzero one, in fixed chunks so that growing never copies what is already there.
#[derive(Default)]
struct Store {
    chunks: Vec<Vec<i16>>,
    len: usize, // used in the last chunk
}

const CHUNK: usize = 1 << 15;
const MAX_MACROBLOCK: usize = 25 * 17;

impl Store {
    fn push(&mut self, mb: &[Levels; 25]) -> Result<(), Error> {
        if self.chunks.is_empty() || CHUNK - self.len < MAX_MACROBLOCK {
            self.chunks.try_reserve(1).map_err(|_| Error::TooLarge)?;
            self.chunks.push(filled(CHUNK, 0).ok_or(Error::TooLarge)?);
            self.len = 0;
        }
        let chunk = self.chunks.last_mut().unwrap();
        for block in mb {
            let mut len = 0;
            for (i, &v) in (1i16..).zip(block) {
                len = len.max(if v != 0 { i } else { 0 });
            }
            // Always copy 16 levels. The next block overwrites the trailing zeros.
            let out = &mut chunk[self.len..][..17];
            out[0] = len;
            out[1..].copy_from_slice(block);
            self.len += 1 + len as usize;
        }
        Ok(())
    }

    // Call it once for each pushed macroblock.
    fn reader(&self) -> impl FnMut() -> [Levels; 25] {
        let (mut chunk, mut at) = (0, 0);
        move || {
            if CHUNK - at < MAX_MACROBLOCK {
                (chunk, at) = (chunk + 1, 0);
            }
            std::array::from_fn(|_| {
                let block: &[i16; 17] = self.chunks[chunk][at..][..17].try_into().unwrap();
                let len = block[0];
                at += 1 + len as usize;
                std::array::from_fn(|i| if (i as i16) < len { block[i + 1] } else { 0 })
            })
        }
    }
}

#[inline(always)]
fn write(out: &mut impl Tokens, levels: &[Levels; 25], top: &mut Context, left: &mut Context) -> Result<(), Error> {
    for (i, block) in levels.iter().enumerate() {
        let (plane, base, n, j) = match i {
            0 => (1, 0, 1, 0),
            1..=16 => (0, 1, 4, i - 1),
            17..=20 => (2, 5, 2, i - 17),
            _ => (2, 7, 2, i - 21),
        };
        let a = &mut top.nonzero[base + j % n];
        let b = &mut left.nonzero[base + j / n];
        let nz = out.block(plane, usize::from(*a + *b), block)?;
        *a = nz;
        *b = nz;
    }
    Ok(())
}

// ALPH stores the green channel of a headerless VP8L stream. Horizontal
// differences turn flat coverage and gradients into long constant runs.
fn compress_alpha(pixels: &[Pixel], width: u32, height: u32) -> Option<Vec<u8>> {
    let mut samples = reserved(pixels.len())?;
    let mut above = 0;
    for row in pixels.chunks_exact(width as usize) {
        let mut previous = above;
        above = row[0][3];
        for p in row {
            let a = p[3].wrapping_sub(previous);
            samples.push([a, a, a, 255]);
            previous = p[3];
        }
    }
    let mut encoded = crate::encode_rgba8(samples.as_flattened(), width, height).ok()?;
    let size = u32::from_le_bytes(encoded[16..20].try_into().ok()?) as usize;
    if size - 5 >= pixels.len() {
        return None;
    }
    // Exclude RIFF padding. The caller borrows the stream after the VP8L header.
    encoded.truncate(20 + size);
    Some(encoded)
}

fn container(pixels: &[Pixel], width: u32, height: u32, control: &[u8], residual: &[u8]) -> Result<Vec<u8>, Error> {
    let alpha = pixels.iter().any(|p| p[3] != 255);
    let compressed = if alpha && pixels.len() >= 32 { compress_alpha(pixels, width, height) } else { None };
    let alpha_body = compressed.as_deref().map(|bytes| &bytes[25..]);
    let alpha_len = 1 + alpha_body.map_or(pixels.len(), <[u8]>::len);
    let mut out = Vec::new();
    let payload = 10 + control.len() + residual.len();
    let extra = if alpha { 18 + 8 + alpha_len + alpha_len % 2 } else { 0 };
    let size = 20 + payload + payload % 2 + extra;
    if size > u32::MAX as usize - 1 {
        return Err(Error::TooLarge);
    }
    out.try_reserve_exact(size).map_err(|_| Error::TooLarge)?;
    out.extend_from_slice(b"RIFF\0\0\0\0WEBP");
    if alpha {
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
            out.extend(pixels.iter().map(|p| p[3]));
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
    out.extend_from_slice(control);
    out.extend_from_slice(residual);
    if !payload.is_multiple_of(2) {
        out.push(0);
    }
    let riff = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&riff.to_le_bytes());
    Ok(out)
}
