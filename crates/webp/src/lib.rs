//! Still WebP for RGBA8 map images (RFC 9649 and RFC 6386).
#![forbid(unsafe_code)]

mod bits;
mod decode;
pub use decode::{DecodedImage, decode_rgba8, decode_rgba8_with_limit};
mod predict;
mod prefix;
mod rows;
mod vp8;
use rows::Image;
pub use rows::RowEncoder;
pub use vp8::{LossyRowEncoder, encode_lossy_rgba8};

use bits::{Bits, Data, Writer};
use prefix::tree;
use std::hint::select_unpredictable;

/// Errors detected during encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Invalid width, height or RGBA8 byte length.
    Dimensions,
    /// An opaque row stream received a pixel with alpha below 255.
    NotOpaque,
    /// Lossy quality outside 0..=100.
    Quality,
    /// An allocation failed or the image exceeds a codec limit.
    TooLarge,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Dimensions => "invalid WebP dimensions or RGBA8 length",
            Self::NotOpaque => "nonopaque pixel in opaque WebP input",
            Self::Quality => "WebP quality must be between 0 and 100",
            Self::TooLarge => "WebP image exceeds a size or allocation limit",
        })
    }
}
impl std::error::Error for Error {}

type Pixel = [u8; 4];

fn reserved<T>(len: usize) -> Option<Vec<T>> {
    let mut values = Vec::new();
    values.try_reserve_exact(len).ok()?;
    Some(values)
}

fn filled<T: Clone>(len: usize, value: T) -> Option<Vec<T>> {
    let mut values = reserved(len)?;
    values.resize(len, value);
    Some(values)
}

const MAX_COPY: usize = 4096;
const SHORT: usize = 64;
// The color cache may use fewer slots than these tables provide.
const MAX_CACHE_BITS: u32 = 11;
const CACHE_SIZE: usize = 1 << MAX_CACHE_BITS;
const CACHE_START: usize = 256 + 24;
const fn alphabet(cache_bits: u32) -> usize {
    CACHE_START + (1 << cache_bits)
}
const GREEN: usize = alphabet(MAX_CACHE_BITS);

// More slots save bits per pixel, but listing their code lengths takes time
// and space that a map tile does not earn back.
fn cache_bits(pixels: usize) -> u32 {
    const LARGE_TILE: usize = 512 * 512;
    const VIEW: usize = 1024 * 1024;
    match pixels {
        ..LARGE_TILE => 8,
        LARGE_TILE..VIEW => 10,
        _ => MAX_CACHE_BITS,
    }
}

// Keep the subtract-green result in ARGB order for both the cache and
// the run log. The log replaces alpha with the copy count and hit flag.
#[inline]
fn transform([r, g, b, a]: Pixel) -> u32 {
    u32::from_le_bytes([b.wrapping_sub(g), g, r.wrapping_sub(g), a])
}

// The cache hashes the transformed pixel in ARGB order, including RGB under
// zero alpha (RFC 9649 §3.6.2.3).
#[inline]
fn cache_key(color: u32, bits: u32) -> usize {
    (color.wrapping_mul(0x1e35a7bd) >> (32 - bits)) as usize
}

#[inline]
fn insert(color: u32, bits: u32, cache: &mut [u32; CACHE_SIZE]) -> (usize, bool) {
    let key = cache_key(color, bits) % CACHE_SIZE;
    (key, std::mem::replace(&mut cache[key], color) == color)
}

// The first four copy lengths have their own symbols. Longer lengths store
// the top two bits of len-1 in the prefix and the rest verbatim.
#[inline]
fn length(len: usize) -> (usize, Bits) {
    debug_assert!((1..=MAX_COPY).contains(&len));
    let x = len - 1;
    if x < 4 {
        return (x, Bits::default());
    }
    let extra = x.ilog2() - 1;
    let prefix = 2 * extra as usize + (x >> extra);
    (prefix, Bits::new((x & ((1 << extra) - 1)) as u64, extra))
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
fn diff_mask_64_simd<S: fearless_simd::Simd>(simd: S, block: &[Pixel; 64], before: &[Pixel; 64]) -> u64 {
    use fearless_simd::{i32x4, prelude::*, u8x16};
    let a = block.as_flattened().as_chunks::<16>().0;
    let b = before.as_flattened().as_chunks::<16>().0;
    let mut mask = 0u64;
    for i in 0..4 {
        let v = [0, 1, 2, 3].map(|j| {
            let diff = u8x16::from_slice(simd, &a[4 * i + j]) ^ u8x16::from_slice(simd, &b[4 * i + j]);
            i32x4::from_bytes(diff.to_bytes())
        });
        // Any nonzero 32-bit XOR remains nonzero after saturating narrow to i8.
        let bytes = v[0].saturating_narrow(v[1]).saturating_narrow(v[2].saturating_narrow(v[3]));
        mask |= u64::from(bytes.simd_ne(0).to_bitmask() as u16) << (16 * i);
    }
    mask
}

#[cfg(not(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )
)))]
#[inline(always)]
fn diff_mask_64_scalar(block: &[Pixel; 64], before: &[Pixel; 64]) -> u64 {
    let mut mask = 0u64;
    for start in (0..64).step_by(16) {
        let mut group = 0u32;
        for i in 0..16 {
            let curr = u32::from_le_bytes(block[i + start]);
            let prev = u32::from_le_bytes(before[i + start]);
            group |= u32::from(curr != prev) << i;
        }
        mask |= (group as u64) << start;
    }
    mask
}

/// Each run is one color followed by zero or more copies at distance one.
/// Repeated insertions of that color into the cache leave it unchanged.
/// Compare original pixels since the subtract-green transform is reversible.
#[inline]
fn runs(pixels: &[Pixel], mut emit: impl FnMut(Pixel, usize)) {
    cfg_select! {
        all(
            feature = "simd",
            any(
                all(target_arch = "wasm32", target_feature = "simd128"),
                all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
                target_arch = "x86_64"
            )
        ) => fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
            runs_with(pixels, |block, before| diff_mask_64_simd(simd, block, before), &mut emit);
        }),
        _ => runs_with(pixels, diff_mask_64_scalar, &mut emit),
    }
}

#[inline(always)]
fn runs_with(
    pixels: &[Pixel],
    mut diff_mask: impl FnMut(&[Pixel; 64], &[Pixel; 64]) -> u64,
    emit: &mut impl FnMut(Pixel, usize),
) {
    let mut last = 0;
    let mut pos = 1;
    // Group comparisons into 64-pixel masks. Carry the start across blocks and
    // rows, even for solid images longer than MAX_COPY.
    const BLOCK: usize = 64;
    let (blocks, _) = pixels[1..].as_chunks::<BLOCK>();
    let (previous, _) = pixels.as_chunks::<BLOCK>();
    for (block, before) in blocks.iter().zip(previous) {
        let mut mask = diff_mask(block, before);
        if mask == u64::MAX {
            emit(pixels[last], pos - last - 1);
            for &pixel in &block[..BLOCK - 1] {
                emit(pixel, 0);
            }
            last = pos + BLOCK - 1;
            pos += BLOCK;
            continue;
        }
        while mask != 0 {
            let next = pos + mask.trailing_zeros() as usize;
            mask &= mask - 1;
            emit(pixels[last], next - last - 1);
            last = next;
        }
        pos += BLOCK;
    }
    for i in pos..pixels.len() {
        if pixels[i] != pixels[i - 1] {
            emit(pixels[last], i - last - 1);
            last = i;
        }
    }
    emit(pixels[last], pixels.len() - last - 1);
}

/// Encode a static WebP image from tightly packed, straight RGBA8.
/// RGB values under zero alpha are preserved. Each dimension must be in 1..=16384.
///
/// ```
/// let rgba = [23, 45, 67, 255, 89, 10, 11, 0];
/// let bytes = ml2d_webp::encode_rgba8(&rgba, 2, 1).unwrap();
/// assert_eq!(&bytes[8..16], b"WEBPVP8L");
/// ```
pub fn encode_rgba8(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, Error> {
    if !(1..=16384).contains(&width) || !(1..=16384).contains(&height) || rgba.len() != (width * height * 4) as usize {
        return Err(Error::Dimensions);
    }
    let pixels = rgba.as_chunks::<4>().0;
    let mut image = Image::Whole(pixels);
    if predict::should_use_predictor(&mut image, width as usize, height as usize) {
        return predict::encode_predicted(&mut image, width, height);
    }
    let capacity = run_capacity(pixels);
    let mut log = Vec::new();
    if capacity != 0 && log.try_reserve_exact(capacity).is_ok() {
        encode::<true>(image, width, height, log, capacity)
    } else {
        encode::<false>(image, width, height, log, 0)
    }
}

// Each saved run takes one word plus a second word for long copies. Bound
// temporary storage at 4 MiB. When recording would cost too much or we
// underestimate the number of runs, scan the pixels again as before.
const MAX_WORDS: usize = 1 << 20;
const HIT: u32 = 1 << 31;

fn run_capacity(pixels: &[Pixel]) -> usize {
    const BLOCK: usize = 1024;
    const SAMPLE: usize = 16;
    if pixels.len() < BLOCK {
        return pixels.len() + 2;
    }
    let mut changes = 0;
    let (blocks, _) = pixels.as_chunks::<BLOCK>();
    for (i, block) in blocks.iter().enumerate() {
        // Vary the sample column on power-of-two tiles. The stride is
        // coprime to the number of possible start offsets.
        let offset = (i * 397) % (BLOCK - SAMPLE);
        for n in offset..offset + SAMPLE {
            changes += usize::from(block[n] != block[n + 1]);
        }
    }
    // Skip the log on nearly all-literal images. Leave 12.5% headroom
    // for sampling error, allow one extra word per long run and a small
    // margin for short images. The limit is checked on every append.
    let estimate = changes * (BLOCK / SAMPLE);
    if changes >= blocks.len() * (SAMPLE - 1) || estimate > MAX_WORDS {
        return 0;
    }
    (estimate + estimate / 8 + pixels.len() / SHORT + 4096).min(pixels.len() + 2).min(MAX_WORDS)
}

fn encode<const RECORD: bool>(
    mut image: Image<'_>,
    width: u32,
    height: u32,
    mut log: Vec<u32>,
    capacity: usize,
) -> Result<Vec<u8>, Error> {
    let bits = cache_bits((width * height) as usize);
    let mut cache = [0; CACHE_SIZE];
    let mut has_alpha = false;
    let mut green = [0; GREEN];
    let mut red = [0; 256];
    let mut blue = [0; 256];
    let mut alpha = [0; 256];
    let mut short = [0; SHORT];
    // Keep the histogram and log cursors in the loop that consumes the
    // change masks, avoiding a callback per run on detailed map tiles.
    image.runs(
        width as usize,
        height as usize,
        #[inline(always)]
        |pixel, mut copies| {
            let pixel = transform(pixel);
            let (key, hit) = insert(pixel, bits, &mut cache);
            let [b, g, r, a] = pixel.to_le_bytes().map(usize::from);
            has_alpha |= a != 255;
            // Increment literal or cache counts without branching on hits.
            let literal = u32::from(!hit);
            green[select_unpredictable(hit, CACHE_START + key, g)] += 1;
            red[r] += literal;
            blue[b] += literal;
            if has_alpha {
                alpha[a] += literal;
            }
            if RECORD && log.len() + 2 <= capacity {
                // The upper byte holds the cache flag and copy count. If
                // needed, alpha is read from the original run's first pixel.
                let color = if hit { HIT | key as u32 } else { pixel & 0xffffff };
                if copies < SHORT {
                    log.push(color | ((copies as u32) << 24));
                } else {
                    log.push(color | ((SHORT as u32) << 24));
                    log.push(copies as u32);
                }
            }
            if copies < SHORT {
                short[copies] += 1;
            } else {
                while copies > MAX_COPY {
                    green[CACHE_START - 1] += 1;
                    copies -= MAX_COPY;
                }
                green[256 + length(copies).0] += 1;
            }
        },
    );
    for n in 1..SHORT {
        green[256 + length(n).0] += short[n];
    }

    // Until the first nonopaque run, skip updating the same alpha bin
    // for every literal. The red histogram counts every literal exactly once.
    alpha[255] = red.iter().sum::<u32>() - alpha[..255].iter().sum::<u32>();
    // Leave space for a complete two-word record. Once fewer than two
    // slots remain the log is never used, even if the last run fit.
    let replay = RECORD && log.len() + 2 <= capacity;
    if !replay {
        log = Vec::new();
    }

    let mut out = Writer::new(width, height, has_alpha)?;
    out.put(Bits::new(0b0101, 4)); // Subtract green (type 2), then end of transforms.
    out.put(Bits::new(1 | (u64::from(bits) << 1), 5));
    out.put(Bits::new(0, 1)); // One prefix-code group.
    // Sum the extra bits of the copy lengths. Distance has one symbol.
    let extra_bits = green[256..CACHE_START]
        .iter()
        .enumerate()
        .map(|(i, &count)| u64::from(count) * (i.saturating_sub(2) / 2) as u64)
        .sum::<u64>();
    let literals_only = green[256..].iter().all(|&n| n == 0);
    let green = match bits {
        8 => green_tree::<{ alphabet(8) }>(&mut out, &green),
        10 => green_tree::<{ alphabet(10) }>(&mut out, &green),
        _ => tree(&mut out, &green),
    };
    let red = tree(&mut out, &red);
    let blue = tree(&mut out, &blue);
    let alpha = tree(&mut out, &alpha);
    // The only distance prefix is 1 (previous pixel). Its tree consumes no data bits.
    prefix::single(&mut out, 1);
    out.allocate(extra_bits)?;
    let codes = Codes { green, red, blue, alpha };
    if literals_only {
        out.data(|mut data| {
            image.literals(width as usize, height as usize, |pixel| {
                data.write(codes.literal(transform(pixel)));
            });
            data
        });
        return Ok(out.finish());
    }

    let mut short = [Bits::default(); SHORT];
    for n in 1..SHORT {
        short[n] = codes.copy(n);
    }
    if replay && let Image::Whole(pixels) = &image {
        if has_alpha {
            out.data(|data| codes.replay::<true>(data, pixels, &log, &short));
        } else {
            out.data(|data| codes.replay::<false>(data, pixels, &log, &short));
        }
    } else {
        cache.fill(0);
        out.data(|mut data| {
            image.runs(
                width as usize,
                height as usize,
                #[inline(always)]
                |pixel, copies| {
                    let pixel = transform(pixel);
                    let (key, hit) = insert(pixel, bits, &mut cache);
                    let color = select_unpredictable(hit, codes.green[CACHE_START + key], codes.literal(pixel));
                    if copies < SHORT {
                        data.pair(color, short[copies]);
                    } else {
                        codes.long_run(&mut data, color, copies);
                    }
                },
            );
            data
        });
    }
    Ok(out.finish())
}

// Only the slots in use are part of the alphabet.
fn green_tree<const N: usize>(out: &mut Writer, counts: &[u32; GREEN]) -> [Bits; GREEN] {
    let mut codes = [Bits::default(); GREEN];
    codes[..N].copy_from_slice(&tree(out, counts[..N].first_chunk::<N>().unwrap()));
    codes
}

struct Codes {
    green: [Bits; GREEN],
    red: [Bits; 256],
    blue: [Bits; 256],
    alpha: [Bits; 256],
}

impl Codes {
    #[inline]
    fn literal(&self, color: u32) -> Bits {
        let [b, g, r, a] = color.to_le_bytes();
        self.green[g as usize].then(self.red[r as usize]).then(self.blue[b as usize].then(self.alpha[a as usize]))
    }

    #[inline]
    fn copy(&self, n: usize) -> Bits {
        let (symbol, extra) = length(n);
        self.green[256 + symbol].then(extra)
    }

    #[inline]
    fn long_run(&self, out: &mut Data<'_>, color: Bits, mut copies: usize) {
        out.write(color);
        while copies > MAX_COPY {
            out.write(self.copy(MAX_COPY));
            copies -= MAX_COPY;
        }
        out.write(self.copy(copies));
    }

    fn replay<'a, const ALPHA: bool>(
        &self,
        mut out: Data<'a>,
        pixels: &[Pixel],
        log: &[u32],
        short: &[Bits; SHORT],
    ) -> Data<'a> {
        let mut pos = 0;
        let mut words = log.iter();
        while let Some(&word) = words.next() {
            let [b, g, r, tag] = word.to_le_bytes().map(usize::from);
            // A cache hit stores its slot in the low bits in place of the color.
            let cached = self.green[CACHE_START + (word as usize) % CACHE_SIZE];
            // Transparent overlays reuse a small set of colors. Avoid a
            // second read of the input image for each cached run.
            let color = if ALPHA && word & HIT != 0 {
                cached
            } else {
                let rgb = self.green[g].then(self.red[r]).then(self.blue[b]);
                if ALPHA {
                    rgb.then(self.alpha[pixels[pos][3] as usize])
                } else {
                    select_unpredictable(word & HIT != 0, cached, rgb)
                }
            };
            let n = tag & 127;
            if n < SHORT {
                if ALPHA {
                    out.pair(color, short[n]);
                    pos += n + 1;
                } else {
                    out.pair(color, short[n]);
                }
            } else {
                let copies = *words.next().expect("long run carries its copy count") as usize;
                self.long_run(&mut out, color, copies);
                if ALPHA {
                    pos += copies + 1;
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_and_rescanning_emit_identical_bytes() {
        // Force complete, partial and disabled recording on the same data.
        // Long runs use two words, so exercise both sides of each boundary.
        for alpha in [255, 0, 97] {
            let mut pixels = Vec::new();
            for (i, copies) in [0, 63, 64, 1, 4096, 4097, 2, 8193, 65, 0].into_iter().enumerate() {
                let color = if i % 2 == 0 { [210, 25, 17, 255] } else { [15, 3, 220, alpha] };
                pixels.extend(std::iter::repeat_n(color, copies + 1));
            }
            pixels.resize(pixels.len().next_multiple_of(256), [11, 17, 30, 255]);
            let height = (pixels.len() / 256) as u32;
            let expected = encode::<false>(Image::Whole(&pixels), 256, height, Vec::new(), 0).unwrap();
            for capacity in 0..=24 {
                let bytes =
                    encode::<true>(Image::Whole(&pixels), 256, height, Vec::with_capacity(capacity), capacity).unwrap();
                assert_eq!(expected, bytes, "alpha {alpha}, capacity {capacity}");
            }
        }
    }

    #[test]
    fn undersampling_does_not_drop_runs() {
        // Samples see a solid color. The rest of each block alternates.
        let mut image: Vec<_> = (0..32768).map(|n| [n as u8, 0, 0, 255]).collect();
        assert_eq!(run_capacity(&image), 0);
        for (i, block) in image.as_chunks_mut::<1024>().0.iter_mut().enumerate() {
            let start = (i * 397) % 1008;
            block[start..start + 17].fill([10, 20, 30, 255]);
        }
        let cap = run_capacity(&image);
        assert!((1..image.len() / 2).contains(&cap));
        let expected = encode::<false>(Image::Whole(&image), 256, 128, Vec::new(), 0).unwrap();
        assert_eq!(encode::<true>(Image::Whole(&image), 256, 128, Vec::with_capacity(cap), cap).unwrap(), expected);
    }

    #[test]
    fn every_bit_of_successive_change_masks() {
        for i in 1..=128 {
            let mut image = [[0, 0, 0, 255]; 130];
            image[i][2] = 1;
            let mut spans = Vec::new();
            runs(&image, |p, n| spans.push((p[2], n + 1)));
            assert_eq!(spans, [(0, i), (1, 1), (0, 129 - i)]);
        }
    }
}
