//! Still WebP containers and lossless bitstreams (RFC 9649).
mod container;
pub use container::{decode_rgba8, decode_rgba8_with_limit};
mod huffman;
mod transform;

use super::{Pixel, filled, reserved};
use huffman::{Reader, Table};
use transform::{Transform, add_green};

/// Straight RGBA8 in row-major order, including RGB beneath transparent pixels.
#[derive(Debug)]
pub struct DecodedImage {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<[u8; 4]>,
}

// The ALPH chunk also uses this stream, without the VP8L dimensions.
fn lossless(bytes: &[u8], width: usize, height: usize) -> Option<DecodedImage> {
    let mut input = Reader::new(bytes)?;
    let mut transforms = reserved(4)?;
    let mut seen = 0;
    let mut w = width;
    while input.read(1)? != 0 {
        let kind = input.read(2)?;
        if seen & (1 << kind) != 0 {
            return None;
        }
        seen |= 1 << kind;
        transforms.push(Transform::parse(&mut input, kind, &mut w, height)?);
    }
    // The first transform to undo is often subtract-green. Undo it while
    // decoding, without another pass over the image.
    let green = matches!(transforms.last(), Some(Transform::Green));
    if green {
        transforms.pop();
    }
    let mut pixels = image(&mut input, w, height, true, green)?;
    for transform in transforms.into_iter().rev() {
        transform.undo(&mut pixels, &mut w, height)?;
    }
    Some(DecodedImage { width, height, pixels })
}

// Meta images and predictor/color transforms share the same block grid.
struct Grid {
    shift: usize,
    columns: usize,
    pixels: Vec<Pixel>,
}

impl Grid {
    fn parse(input: &mut Reader<'_>, w: usize, h: usize) -> Option<Self> {
        let shift = 2 + input.read(3)?;
        let columns = w.div_ceil(1 << shift);
        let pixels = image(input, columns, h.div_ceil(1 << shift), false, false)?;
        Some(Self { shift, columns, pixels })
    }

    fn at(&self, x: usize, y: usize) -> Pixel {
        self.pixels[(y >> self.shift) * self.columns + (x >> self.shift)]
    }

    fn end(&self, x: usize, w: usize) -> usize {
        (((x >> self.shift) + 1) << self.shift).min(w)
    }
}

// Fold frequent complete literal and cache codes into a single lookup.
const FAST_BITS: usize = 10;

#[derive(Clone, Copy)]
enum Fast {
    // The final pixel, and the cache slot of the coded one.
    Literal { pixel: Pixel, slot: u16, bits: u8 },
    // Keep the first length too. The next block can use different codes.
    Cached { first: u16, second: u16, single_bits: u8, total_bits: u8, has_pair: bool },
    // A copy of the previous pixel.
    Run { copies: u16, bits: u8 },
    Slow,
}

// Short copies write this many pixels and cut off the rest. The fixed
// length avoids a call and an unpredictable branch.
const SPAN: usize = 16;

struct Group {
    fast: Vec<Fast>,
    // Every copy repeats the previous pixel: distance code 2, without any bits.
    runs: bool,
    green: Table,
    red: Table,
    blue: Table,
    alpha: Table,
    distance: Table,
}

impl Group {
    fn parse(input: &mut Reader<'_>, cache_size: usize, fast: bool, green: bool) -> Option<Self> {
        let mut group = Self {
            fast: Vec::new(),
            runs: false,
            green: Table::parse(input, 280 + cache_size)?,
            red: Table::parse(input, 256)?,
            blue: Table::parse(input, 256)?,
            alpha: Table::parse(input, 256)?,
            distance: Table::parse(input, 40)?,
        };
        if fast {
            group.runs = group.distance.constant() == Some(1);
            group.fast = reserved(1 << FAST_BITS)?;
            for bits in 0..1 << FAST_BITS {
                group.fast.push(group.short_code(bits, cache_size, green));
            }
            // An entry covers an equal share of the bit space, so the counts estimate how
            // often a lookup resolves. Drop a table that mostly misses, as in streams with
            // many colors. Keep it if literals or runs hit even occasionally, because they
            // save more than the failed lookups cost.
            let hits = group.fast.iter().filter(|entry| !matches!(entry, Fast::Slow)).count();
            let pixels = group.fast.iter().filter(|entry| matches!(entry, Fast::Literal { .. } | Fast::Run { .. }));
            if hits < (1 << FAST_BITS) / 2 && pixels.count() < (1 << FAST_BITS) / 16 {
                group.fast.clear();
            }
        }
        Some(group)
    }

    // A copy of the previous pixel in the low FAST_BITS, if the distance takes no bits.
    fn run(&self, bits: u64) -> Option<(usize, usize)> {
        let (g, n) = self.green.lookup(bits);
        if !(256..280).contains(&g) || !self.runs {
            return None;
        }
        let symbol = g - 256;
        let extra = if symbol < 4 { 0 } else { symbol / 2 - 1 };
        let base = if symbol < 4 { symbol } else { (2 + (symbol & 1)) << extra };
        let used = n + extra;
        (used <= FAST_BITS).then_some((1 + base + ((bits >> n) as usize & ((1 << extra) - 1)), used))
    }

    fn short_code(&self, bits: u64, cache_size: usize, green: bool) -> Fast {
        if let Some((copies, bits)) = self.run(bits) {
            return Fast::Run { copies: copies as u16, bits: bits as u8 };
        }
        let (g, ng) = self.green.lookup(bits);
        if g >= 280 && ng <= FAST_BITS {
            let (next, n) = self.green.lookup(bits >> ng);
            let has_pair = next >= 280 && ng + n <= FAST_BITS;
            // A single code repeats the first slot so the speculative
            // second read cannot change the cache, even for an empty slot.
            let first = (g - 280) as u16;
            return Fast::Cached {
                first,
                second: if has_pair { (next - 280) as u16 } else { first },
                single_bits: ng as u8,
                total_bits: if has_pair { (ng + n) as u8 } else { ng as u8 },
                has_pair,
            };
        }
        if g >= 256 || ng > FAST_BITS {
            return Fast::Slow;
        }
        let (r, nr) = self.red.lookup(bits >> ng);
        let (b, nb) = self.blue.lookup(bits >> (ng + nr));
        let (a, na) = self.alpha.lookup(bits >> (ng + nr + nb));
        let total = ng + nr + nb + na;
        if total > FAST_BITS {
            return Fast::Slow;
        }
        let pixel = [r as u8, g as u8, b as u8, a as u8];
        let slot = if cache_size == 0 { 0 } else { cache_index(pixel, cache_size.ilog2() as usize) as u16 };
        Fast::Literal { pixel: if green { add_green(pixel) } else { pixel }, slot, bits: total as u8 }
    }

    // Decode the codes in one window. False if the next code needs the full tables.
    // RUNS is constant so that images without such copies skip their branch.
    #[inline(always)]
    fn short_codes<const RUNS: bool>(
        &self,
        input: &mut Reader<'_>,
        cache: &mut [Pixel],
        cache_bits: usize,
        pixels: &mut Vec<Pixel>,
        end: usize,
        total: usize,
    ) -> Option<bool> {
        let mut window = input.window();
        let mut used = 0;
        while pixels.len() < end && used <= 57 - FAST_BITS {
            let len = match self.fast[window as usize & ((1 << FAST_BITS) - 1)] {
                Fast::Literal { pixel, slot, bits } => {
                    if cache_bits != 0 {
                        cache[slot as usize] = pixel;
                    }
                    pixels.push(pixel);
                    bits
                }
                Fast::Cached { first, second, single_bits, total_bits, has_pair } => {
                    let a = cached(cache, first as usize);
                    // A pair cannot cross a group boundary. Everywhere
                    // else we have space for both writes, even when
                    // only the first code fits in the lookup window.
                    if pixels.len() + 1 == end {
                        pixels.push(a);
                        single_bits
                    } else {
                        let b = cached(cache, second as usize);
                        let new_len = pixels.len() + 1 + usize::from(has_pair);
                        pixels.extend([a, b]);
                        pixels.truncate(new_len);
                        total_bits
                    }
                }
                Fast::Run { copies, bits } if RUNS => {
                    let copies = copies as usize;
                    let value = *pixels.last()?;
                    let stop = pixels.len() + copies;
                    // A copy may pass the end of this block, but not of the image.
                    if stop > total {
                        return None;
                    }
                    if copies <= SPAN {
                        pixels.extend([value; SPAN]);
                        pixels.truncate(stop);
                    } else {
                        pixels.resize(stop, value);
                    }
                    bits
                }
                _ => break,
            };
            used += len as usize;
            window >>= len;
        }
        input.advance(used)?;
        Some(pixels.len() >= end || used > 57 - FAST_BITS)
    }

    // Read one window for all four channels on typical tiles.
    #[inline]
    fn literal(&self, input: &mut Reader<'_>, green: usize, window: u64, bits: usize) -> Option<Pixel> {
        let (r, nr) = self.red.lookup(window >> bits);
        let (b, nb) = self.blue.lookup(window >> (bits + nr));
        let used = bits + nr + nb;
        let a = if used <= 57 - 15 {
            let (a, na) = self.alpha.lookup(window >> used);
            input.advance(used + na)?;
            a
        } else {
            input.advance(used)?;
            self.alpha.read(input)?
        };
        Some([r as u8, green as u8, b as u8, a as u8])
    }
}

// The first 120 distances are spatial offsets. Each entry stores
// 16 * dy + (8 - dx) from RFC 9649 Figure 20.
const NEAR: [u8; 120] = [
    24, 7, 23, 25, 40, 6, 39, 41, 22, 26, 38, 42, 56, 5, 55, 57, 21, 27, 54, 58, 37, 43, 72, 4, 71, 73, 20, 28, 53, 59,
    70, 74, 36, 44, 88, 69, 75, 52, 60, 3, 87, 89, 19, 29, 86, 90, 35, 45, 68, 76, 85, 91, 51, 61, 104, 2, 103, 105,
    18, 30, 102, 106, 34, 46, 84, 92, 67, 77, 101, 107, 50, 62, 120, 1, 119, 121, 83, 93, 17, 31, 100, 108, 66, 78,
    118, 122, 33, 47, 117, 123, 49, 63, 99, 109, 82, 94, 0, 116, 124, 65, 79, 16, 32, 98, 110, 48, 115, 125, 81, 95,
    64, 114, 126, 97, 111, 80, 113, 127, 96, 112,
];

fn expand(input: &mut Reader<'_>, symbol: usize) -> Option<usize> {
    if symbol < 4 {
        return Some(symbol + 1);
    }
    let bits = symbol / 2 - 1;
    Some(1 + ((2 + (symbol & 1)) << bits) + input.read(bits)?)
}

#[inline]
fn cache_index([r, g, b, a]: Pixel, bits: usize) -> usize {
    super::cache_key(u32::from_be_bytes([a, r, g, b]), bits as u32)
}

// Reading an occupied slot re-inserts the same pixel into that slot.
// An untouched slot yields transparent black, which always hashes to zero.
#[inline]
fn cached(cache: &mut [Pixel], index: usize) -> Pixel {
    let pixel = cache[index];
    if (pixel == [0; 4]) & (index != 0) {
        cache[0] = pixel;
    }
    pixel
}

// With `green`, return pixels with subtract-green undone. The color cache
// then holds final pixels too, but its slots still come from the coded ones.
fn image(input: &mut Reader<'_>, w: usize, h: usize, main: bool, green: bool) -> Option<Vec<Pixel>> {
    let mut cache_bits = 0;
    let mut cache = Vec::new();
    if input.read(1)? != 0 {
        cache_bits = input.read(4)?;
        if !(1..=11).contains(&cache_bits) {
            return None;
        }
        cache = filled(1 << cache_bits, [0; 4])?;
    }
    let group_id = |[r, g, _, _]: Pixel| u16::from_be_bytes([r, g]) as usize;
    let mut count = 1;
    let meta = if main && input.read(1)? != 0 {
        let grid = Grid::parse(input, w, h)?;
        count = 1 + grid.pixels.iter().copied().map(group_id).max()?;
        if count > 256 {
            return None;
        }
        Some(grid)
    } else {
        None
    };
    let mut groups = reserved(count)?;
    for _ in 0..count {
        groups.push(Group::parse(input, cache.len(), w * h >= 4096 * count, green)?);
    }
    // A declared cache may be unused, particularly on noisy images.
    if cache_bits != 0 && !groups.iter().any(|group| group.green.has_cache_codes()) {
        cache_bits = 0;
    }
    let total = w * h;
    // Short copies can write a full span even at the end of the image.
    let mut pixels = reserved(total + SPAN)?;
    while pixels.len() < total {
        let (group, end) = if let Some(grid) = &meta {
            let x = pixels.len() % w;
            let y = pixels.len() / w;
            (&groups[group_id(grid.at(x, y))], y * w + grid.end(x, w))
        } else {
            (&groups[0], total)
        };
        // A copy may cross any number of blocks. Select the next group
        // from the destination position after the entire copy.
        while pixels.len() < end {
            if !group.fast.is_empty() {
                let more = if group.runs {
                    group.short_codes::<true>(input, &mut cache, cache_bits, &mut pixels, end, total)?
                } else {
                    group.short_codes::<false>(input, &mut cache, cache_bits, &mut pixels, end, total)?
                };
                if more {
                    continue;
                }
            }
            let window = input.window();
            let (symbol, bits) = group.green.lookup(window);
            if symbol < 256 {
                let raw = group.literal(input, symbol, window, bits)?;
                let pixel = if green { add_green(raw) } else { raw };
                if cache_bits != 0 {
                    cache[cache_index(raw, cache_bits)] = pixel;
                }
                pixels.push(pixel);
            } else if symbol >= 280 {
                // Consume consecutive cache codes from the same 57-bit window.
                let mut used = bits;
                let mut sym = symbol;
                loop {
                    pixels.push(cached(&mut cache, sym - 280));
                    if pixels.len() >= end || used > 57 - 15 {
                        break;
                    }
                    let (next_sym, next_bits) = group.green.lookup(window >> used);
                    if next_sym < 280 {
                        break;
                    }
                    sym = next_sym;
                    used += next_bits;
                }
                input.advance(used)?;
            } else {
                input.advance(bits)?;
                let length = expand(input, symbol - 256)?;
                let dist_symbol = group.distance.read(input)?;
                let code = expand(input, dist_symbol)?;
                let distance = if code > NEAR.len() {
                    code - NEAR.len()
                } else {
                    let offset = NEAR[code - 1] as usize;
                    ((offset >> 4) * w + 8).saturating_sub(offset & 15).max(1)
                };
                let start = pixels.len().checked_sub(distance)?;
                if length > total - pixels.len() {
                    return None;
                }
                let stop = pixels.len() + length;
                if distance == 1 {
                    let value = pixels[start];
                    if value == [0; 4] {
                        pixels.resize(stop, [0; 4]);
                    } else {
                        pixels.resize(stop, value);
                    }
                } else {
                    // Reuse the growing destination for overlapping copies.
                    while pixels.len() < stop {
                        let n = (pixels.len() - start).min(stop - pixels.len());
                        pixels.extend_from_within(start..start + n);
                    }
                }
                if cache_bits != 0 && distance != 1 {
                    // A full period replays the pixels immediately preceding
                    // this copy, so only a partial final period changes the cache.
                    let tail = if length < distance { length } else { length % distance };
                    for &p in &pixels[stop - tail..] {
                        let raw =
                            if green { [p[0].wrapping_sub(p[1]), p[1], p[2].wrapping_sub(p[1]), p[3]] } else { p };
                        cache[cache_index(raw, cache_bits)] = p;
                    }
                }
            }
        }
    }
    Some(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bits::{Bits, Writer};
    use crate::prefix::{single, tree};

    #[test]
    fn cache_pair_stops_at_a_group_boundary() {
        // Two four-pixel blocks per row, large enough to enable fast lookup.
        // The last code of group 0 and first code of group 1 both use bit 1,
        // but only the first is a cache reference.
        let mut out = Writer::new(8, 1024, false).unwrap();
        out.put(Bits::new(0, 1)); // no transform
        out.put(Bits::new(3, 5)); // two cache slots
        out.put(Bits::new(1, 4)); // meta image with 4x4 blocks
        out.put(Bits::new(0, 1)); // no cache in the meta image
        let other_channels = |out: &mut Writer| {
            for value in [0, 0, 255, 0] {
                single(out, value);
            }
        };
        out.put(Bits::new(3, 3)); // two one-bit symbols, 0 and 1
        out.put(Bits::new(0, 1));
        out.put(Bits::new(1, 8));
        other_channels(&mut out);
        for _ in 0..256 {
            out.put(Bits::new(2, 2));
        }
        let pixel = [0, 5, 0, 255];
        let index = 280 + cache_index(pixel, 1);
        let mut counts = [0; 282];
        counts[5] = 1024;
        counts[index] = 3072;
        let left = tree(&mut out, &counts);
        other_channels(&mut out);
        let right = tree(&mut out, &[1024, 3072]);
        other_channels(&mut out);
        out.allocate(0).unwrap();
        for _ in 0..1024 {
            for code in [left[5], left[index], left[index], left[index], right[1], right[0], right[1], right[1]] {
                out.put(code);
            }
        }
        let decoded = decode_rgba8(&out.finish()).unwrap();
        let one = [0, 1, 0, 255];
        for &row in decoded.pixels.as_chunks::<8>().0 {
            assert_eq!(row, [pixel, pixel, pixel, pixel, one, [0, 0, 0, 255], one, one]);
        }
    }

    // One literal, then copies of the given lengths, all at distance 1.
    fn copies(width: u32, height: u32, lengths: &[usize]) -> Vec<u8> {
        let mut out = Writer::new(width, height, false).unwrap();
        out.put(Bits::new(0, 1)); // no transform
        out.put(Bits::new(0, 1)); // no cache
        out.put(Bits::new(0, 1)); // no meta image
        let split = |length: usize| {
            let v = length - 1;
            if v < 4 {
                return (256 + v, 0, 0);
            }
            let top = v.ilog2() as usize;
            let bits = top - 1;
            (256 + 2 * top + ((v >> bits) & 1), v & ((1 << bits) - 1), bits)
        };
        let mut counts = [0; 280];
        counts[5] = 1;
        for &length in lengths {
            counts[split(length).0] += 1;
        }
        let codes = tree(&mut out, &counts);
        for value in [7, 9, 255, 1] {
            single(&mut out, value);
        }
        out.allocate(lengths.iter().map(|&length| split(length).2 as u64).sum()).unwrap();
        out.put(codes[5]);
        for &length in lengths {
            let (symbol, extra, bits) = split(length);
            out.put(codes[symbol]);
            out.put(Bits::new(extra as u64, bits as _));
        }
        out.finish()
    }

    #[test]
    fn short_copies_fill_the_image_exactly_or_fail() {
        // At least 4,096 pixels, so that the fast lookup is in use.
        let total = 64 * 64;
        for last in [1, 2, 4, 5, SPAN - 1, SPAN, SPAN + 1, 2 * SPAN, 100] {
            let mut lengths = vec![last; (total - 1) / last];
            let rest = (total - 1) % last;
            if rest != 0 {
                lengths.insert(0, rest);
            }
            let decoded = decode_rgba8(&copies(64, 64, &lengths)).unwrap();
            assert_eq!(decoded.pixels, vec![[7, 5, 9, 255]; total], "{last}");

            // One pixel too many, which still fits in the reserved memory.
            *lengths.last_mut().unwrap() += 1;
            assert!(decode_rgba8(&copies(64, 64, &lengths)).is_none(), "{last}");
        }
    }

    #[test]
    fn cache_slots_ignore_the_undone_green_transform() {
        // Two pixels share a slot as coded, but not after undoing the
        // transform. Copying the first one must put it back in that slot.
        let coded = |g: usize| [10, g as u8, 20, 255];
        let slot = |g| cache_index(coded(g), 1);
        let a = (1..256).find(|&g| slot(g) != cache_index(add_green(coded(g)), 1)).unwrap();
        let b = (1..256).find(|&g| g != a && slot(g) == slot(a)).unwrap();
        // The larger image uses the fast lookup.
        for size in [5, 80] {
            let mut out = Writer::new(size, size, false).unwrap();
            out.put(Bits::new(5, 3)); // subtract green
            out.put(Bits::new(0, 1)); // no other transform
            out.put(Bits::new(3, 5)); // two cache slots
            out.put(Bits::new(0, 1)); // no meta image
            let count = size * size / 5;
            let mut counts = [0; 282];
            for symbol in [a, b, 256] {
                counts[symbol] = count;
            }
            counts[280 + slot(a)] = 2 * count;
            let codes = tree(&mut out, &counts);
            for value in [10, 20, 255, 4] {
                single(&mut out, value);
            }
            out.allocate(count.into()).unwrap();
            for _ in 0..count {
                let cached = codes[280 + slot(a)];
                for code in [codes[a], cached, codes[b], codes[256], Bits::new(1, 1), cached] {
                    out.put(code); // the lone bit completes distance 2
                }
            }
            let decoded = decode_rgba8(&out.finish()).unwrap();
            let [a, b] = [a, b].map(|g| add_green(coded(g)));
            for &row in decoded.pixels.as_chunks::<5>().0 {
                assert_eq!(row, [a, a, b, a, a]);
            }
        }
    }

    #[test]
    fn single_cache_codes_keep_the_next_literal_and_stop_at_image_end() {
        // Alternate a cache code with a literal, then finish with three
        // references so the last lookup has room for exactly one pixel.
        let mut out = Writer::new(4098, 1, false).unwrap();
        out.put(Bits::new(0, 1)); // no transform
        out.put(Bits::new(3, 5)); // two cache slots
        out.put(Bits::new(0, 1)); // no meta image
        // These two colors replace one another in the same slot.
        let a = [0, 4, 0, 255];
        let b = [0, 5, 0, 255];
        assert_eq!(cache_index(a, 1), cache_index(b, 1));
        let index = 280 + cache_index(a, 1);
        let mut counts = [0; 282];
        counts[4] = 1024;
        counts[5] = 1024;
        counts[index] = 2050;
        let codes = tree(&mut out, &counts);
        for value in [0, 0, 255, 0] {
            single(&mut out, value);
        }
        out.allocate(0).unwrap();
        for _ in 0..1024 {
            out.put(codes[4]);
            out.put(codes[index]);
            out.put(codes[5]);
            out.put(codes[index]);
        }
        out.put(codes[index]);
        out.put(codes[index]);
        let decoded = decode_rgba8(&out.finish()).unwrap();
        let mut expected = [a, a, b, b].repeat(1024);
        expected.extend([b, b]);
        assert_eq!(decoded.pixels, expected);
    }

    #[test]
    fn uninitialized_cache_read_updates_slot_zero() {
        let mut cache = [[11, 12, 13, 255], [0; 4]];
        assert_eq!(cached(&mut cache, 1), [0; 4]);
        assert_eq!(cached(&mut cache, 0), [0; 4]);
    }
}
