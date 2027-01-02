#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

#[cfg(any(
    all(feature = "simd", target_arch = "wasm32", target_feature = "simd128"),
    all(test, feature = "simd", target_arch = "aarch64", target_endian = "little", target_feature = "neon")
))]
mod crc;
#[cfg(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
        target_arch = "x86_64"
    )
))]
mod simd;

struct Adler32(u64, u64);
impl Adler32 {
    fn new() -> Self {
        Self(1, 0)
    }
    #[inline(always)]
    fn append_byte(&mut self, byte: u8) {
        self.0 += byte as u64;
        self.1 += self.0;
    }
    // Append `bytes` bytes (at most PART) that sum to `total`, where `weighted`
    // counts each one once for itself and once for every byte after it.
    #[inline(always)]
    fn append(&mut self, bytes: usize, total: u64, weighted: u64) {
        debug_assert!(bytes <= PART);
        if self.1 >= (1 << 52) || self.0 >= (1 << 32) {
            self.0 %= 65521;
            self.1 %= 65521;
        }
        self.1 += self.0 * bytes as u64 + weighted;
        self.0 += total;
    }
    fn finish(&self) -> u32 {
        (((self.1 % 65521) << 16) | (self.0 % 65521)) as u32
    }
}

#[cfg(feature = "decode")]
mod decode;
#[cfg(feature = "decode")]
pub use decode::{DecodeLimits, Image, decode_pixels, decode_rgba8, decode_rgba8_with_limits};

#[derive(Debug)]
pub enum Error {
    Dimensions,
    /// An opaque row stream received a pixel with alpha below 255.
    NotOpaque,
    TooLarge,
    #[cfg(feature = "decode")]
    Animated,
    #[cfg(feature = "decode")]
    /// The file is damaged or not a PNG. The text says what is wrong.
    Decode(&'static str),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dimensions => f.write_str("invalid PNG dimensions or RGBA8 length"),
            Self::NotOpaque => f.write_str("nonopaque pixel in opaque PNG input"),
            Self::TooLarge => f.write_str("image exceeds the size limit"),
            #[cfg(feature = "decode")]
            Self::Animated => f.write_str("expected a static PNG"),
            #[cfg(feature = "decode")]
            Self::Decode(reason) => write!(f, "invalid PNG: {reason}"),
        }
    }
}
impl std::error::Error for Error {}

impl From<std::collections::TryReserveError> for Error {
    fn from(_: std::collections::TryReserveError) -> Self {
        Self::TooLarge
    }
}

// One complete prefix tree for Up-filtered map pixels. Small positive and
// negative differences are frequent, as are full 258-byte matches.

const fn lengths() -> [u8; 286] {
    let mut l = [9; 286];
    let mut i = 0;
    while i < 256 {
        let d = if i <= 128 { i } else { 256 - i };
        l[i] = match d {
            0 => 2,
            1 => 5,
            2..=6 => 6,
            7..=16 => 7,
            17..=32 => 8,
            33..=64 => 10,
            _ => 11,
        };
        i += 1;
    }
    l[256] = 11;
    l[261] = 7;
    l[265] = 8;
    l[285] = 4;
    l
}
const LENS: [u8; 286] = lengths();
// DEFLATE emits canonical Huffman codes MSB first in an LSB-first stream.
const CODES: [u16; 286] = {
    let mut out = [0; 286];
    let mut code = 0u16;
    let mut len = 1;
    while len <= 11 {
        code <<= 1;
        let mut i = 0;
        while i < 286 {
            if LENS[i] == len {
                out[i] = code.reverse_bits() >> (16 - len);
                code += 1;
            }
            i += 1;
        }
        len += 1;
    }
    assert!(code == 2048);
    out
};
// Low byte = bit count (at most 11; bits 5..7 are zero, so wrapping_shl uses
// the bit count directly). Adding four entries gives their total count in the
// low byte. A pair fits in 22 bits and a whole pixel in 44.
const LIT: [u32; 256] = {
    let mut t = [0; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = (CODES[i] as u32) << 8 | LENS[i] as u32;
        i += 1;
    }
    t
};
const BASE: [u16; 29] =
    [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
// Distance 1 has a single zero bit. For a tail shorter than the minimum
// match, emit one or two literal zero codes instead.
const MATCH: [(u16, u8); 259] = {
    let mut t = [(0, 0); 259];
    t[1] = (0, 2);
    t[2] = (0, 4);
    let mut n = 3;
    let mut j = 0;
    while n <= 258 {
        if j < 28 && n == BASE[j + 1] {
            j += 1;
        }
        let extra = if j < 8 || j == 28 { 0 } else { (j / 4 - 1) as u8 };
        let k = 257 + j;
        t[n as usize] = (CODES[k] | ((n - BASE[j]) << LENS[k]), LENS[k] + extra + 1);
        n += 1;
    }
    t
};
// The encoder writes CH = 3 channels for opaque images and 4 otherwise.
// Tables for both are indexed by CH - 3.

// A run of zero pixels up to one mask word: nothing, CH literals, or a
// literal zero and one match. Bit count in the low byte as in LIT.
const RUN: [[u32; 65]; 2] = {
    let mut t = [[0; 65]; 2];
    let mut ch = 3;
    while ch <= 4 {
        t[ch - 3][1] = 2 * ch as u32;
        let mut n = 2;
        while n <= 64 {
            let (v, l) = MATCH[ch * n - 1];
            t[ch - 3][n] = (v as u32) << 10 | (l as u32 + 2);
            n += 1;
        }
        ch += 1;
    }
    t
};
// Bytes covered by one set of masks. Keeps the weighted Adler-32 sums within
// u64 even for an unusually wide row.
const PART: usize = 65536;
// One bit per nonzero pixel, 64 pixels per word.
type Masks = [u64; PART / 256];

// Fixed-size staging buffer used on SIMD dense rows: masking the write
// offset with `& 2047` lets the compiler prove `i + 16 <= 2064` and eliminate
// per-pixel bounds checks in safe Rust.
#[cfg(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
        target_arch = "x86_64"
    )
))]
const STAGE_MASK: usize = 2047;
#[cfg(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
        target_arch = "x86_64"
    )
))]
const STAGE_FLUSH: usize = 1664; // 1664 + max 64-pixel block (355 B) + 16 <= 2064
#[cfg(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
        target_arch = "x86_64"
    )
))]
type StageBuf = [u8; STAGE_MASK + 1 + 16];

struct Scratch {
    line: Vec<u8>,
    masks: Masks,
    #[cfg(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
            target_arch = "x86_64"
        )
    ))]
    stage: StageBuf,
    #[cfg(all(feature = "simd", target_arch = "x86_64"))]
    level: fearless_simd::Level,
}

#[cfg(all(
    feature = "simd",
    any(all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"), target_arch = "x86_64")
))]
#[inline(always)]
fn encode_pixel_pairs<const CH: usize>(x: u32) -> (u64, u32) {
    let rg = simd::PAIRS[x as u16 as usize];
    let ba = if CH == 3 { LIT[(x >> 16) as u8 as usize] } else { simd::PAIRS[(x >> 16) as usize] };
    let bits = (rg >> 8) as u64 | ((ba >> 8) as u64).wrapping_shl(rg);
    (bits, (rg + ba) & 255)
}

#[cfg(all(feature = "simd", target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn encode_pixel_pairs<const CH: usize>(x: u32) -> (u64, u32) {
    let r = LIT[x as u8 as usize];
    let g = LIT[(x >> 8) as u8 as usize];
    let b = LIT[(x >> 16) as u8 as usize];
    let mut bits = (r >> 8) as u64;
    let mut len = r & 255;
    bits |= ((g >> 8) as u64) << len;
    len += g & 255;
    bits |= ((b >> 8) as u64) << len;
    len += b & 255;
    if CH == 4 {
        let a = LIT[(x >> 24) as usize];
        bits |= ((a >> 8) as u64) << len;
        len += a & 255;
    }
    (bits, len)
}

#[cfg(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
        target_arch = "x86_64"
    )
))]
#[cold]
#[inline(never)]
fn flush_buf(out: &mut [u8], out_at: usize, buf: &StageBuf, n: usize) -> usize {
    out[out_at..out_at + n].copy_from_slice(&buf[..n]);
    out_at + n
}

#[cfg(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
        target_arch = "x86_64"
    )
))]
struct Stage<'a> {
    buf: &'a mut StageBuf,
    at: usize,
    carry: u64,
    shift: u32,
}
#[cfg(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
        target_arch = "x86_64"
    )
))]
impl Stage<'_> {
    #[inline(always)]
    fn put(&mut self, value: u64, len: u32) {
        debug_assert!(len <= 56);
        let bits = self.carry | (value << self.shift);
        let count = len + self.shift;
        let i = self.at & STAGE_MASK;
        self.buf[i..i + 8].copy_from_slice(&bits.to_le_bytes());
        self.carry = bits >> (count & 56);
        self.at += (count >> 3) as usize;
        self.shift = count & 7;
    }
    // Emit two bitstrings `(b0, l0)` and `(b1, l1)` in one branchless 16-byte
    // store using only 64-bit shifts. Requires `1 <= l0 <= 56` and `l1 <= 56`.
    #[inline(always)]
    fn put_pair(&mut self, b0: u64, l0: u32, b1: u64, l1: u32) {
        debug_assert!((1..=56).contains(&l0) && l1 <= 56);
        let c0 = self.shift + l0; // 1..=63
        let w0 = self.carry | (b0 << self.shift);
        let lo = w0 | b1.wrapping_shl(c0);
        let hi = b1.wrapping_shr(64 - c0);
        let count = c0 + l1; // 1..=119
        let i = self.at & STAGE_MASK;
        self.buf[i..i + 8].copy_from_slice(&lo.to_le_bytes());
        self.buf[i + 8..i + 16].copy_from_slice(&hi.to_le_bytes());
        let word = if count < 64 { lo } else { hi };
        self.carry = word >> (count & 56);
        self.at += (count >> 3) as usize;
        self.shift = count & 7;
    }
    #[inline(always)]
    fn pixel<const CH: usize>(&mut self, run: u32, x: u32) {
        let (bits, plen) = encode_pixel_pairs::<CH>(x);
        let len = (run + plen) & 255;
        if CH == 4 && len > 56 {
            self.put((run >> 8) as u64, run & 255);
            self.put(bits, plen);
        } else {
            self.put((run >> 8) as u64 | bits.wrapping_shl(run), len);
        }
    }
    #[inline(always)]
    fn pixel_pair<const CH: usize>(&mut self, x0: u32, x1: u32) {
        let (b0, l0) = encode_pixel_pairs::<CH>(x0);
        let (b1, l1) = encode_pixel_pairs::<CH>(x1);
        self.put_pair(b0, l0, b1, l1);
    }
    #[inline(always)]
    fn pixel_run_pair<const CH: usize>(&mut self, r0: u32, x0: u32, r1: u32, x1: u32) {
        let (b0, l0) = encode_pixel_pairs::<CH>(x0);
        let (b1, l1) = encode_pixel_pairs::<CH>(x1);
        let len0 = (r0 + l0) & 255;
        let len1 = (r1 + l1) & 255;
        if CH == 4 && (len0 > 56 || len1 > 56) {
            if len0 > 56 {
                self.put((r0 >> 8) as u64, r0 & 255);
                self.put(b0, l0);
            } else {
                self.put((r0 >> 8) as u64 | b0.wrapping_shl(r0), len0);
            }
            if len1 > 56 {
                self.put((r1 >> 8) as u64, r1 & 255);
                self.put(b1, l1);
            } else {
                self.put((r1 >> 8) as u64 | b1.wrapping_shl(r1), len1);
            }
        } else {
            let bits0 = (r0 >> 8) as u64 | b0.wrapping_shl(r0);
            let bits1 = (r1 >> 8) as u64 | b1.wrapping_shl(r1);
            self.put_pair(bits0, len0, bits1, len1);
        }
    }
    #[inline(always)]
    fn flush(&mut self, out: &mut [u8], out_at: &mut usize) {
        let n = self.at;
        if n != 0 {
            *out_at = flush_buf(out, *out_at, self.buf, n);
            self.at = 0;
        }
    }
    #[inline(always)]
    fn zeros<const CH: usize>(&mut self, out: &mut [u8], out_at: &mut usize, pixels: usize) {
        if self.at >= STAGE_FLUSH {
            self.flush(out, out_at);
        }
        if pixels <= 64 {
            let r = RUN[CH - 3][pixels];
            self.put((r >> 8) as u64, r & 255);
            return;
        }
        // PART is at most 16384 pixels (<= 161 encoded bytes), so after flushing
        // at STAGE_FLUSH = 1664 the entire run fits in StageBuf.
        debug_assert!(pixels <= PART / 4);
        let mut n = CH * pixels - 1;
        let mut prefix = 2;
        const EIGHT: u64 = {
            assert!(LENS[285] == 4);
            let mut bits = 0;
            let mut i = 0;
            while i < 8 {
                bits = (bits << 5) | CODES[285] as u64;
                i += 1;
            }
            bits
        };
        while n >= 8 * 258 {
            self.put(EIGHT << prefix, 40 + prefix);
            prefix = 0;
            n -= 8 * 258;
        }
        let count = (n / 258 * 5) as u32;
        let (value, len) = MATCH[n % 258];
        let bits = (EIGHT & ((1 << count) - 1)) | ((value as u64) << count);
        self.put(bits << prefix, len as u32 + count + prefix);
    }
}

struct Sink<'a> {
    out: &'a mut [u8],
    at: usize,
    carry: u64,
    shift: u32,
}
impl Sink<'_> {
    #[inline(always)]
    fn put(&mut self, value: u64, len: u32) {
        // Each write finalizes whole bytes. The next write overlaps the remaining
        // partial byte and the unused padding, within the reserved row bound.
        debug_assert!(len <= 56);
        let bits = self.carry | (value << self.shift);
        let count = len + self.shift;
        self.out[self.at..self.at + 8].copy_from_slice(&bits.to_le_bytes());
        self.carry = bits >> (count & 56);
        self.at += (count >> 3) as usize;
        self.shift = count & 7;
    }
    #[inline(always)]
    fn sym(&mut self, i: usize) {
        self.put(CODES[i] as u64, LENS[i] as u32);
    }
    // A run and its following pixel usually fit in one write. RGB always
    // fits (17 + 3 * 11 bits). For RGBA leave room for the partial byte.
    #[inline(always)]
    fn run_pixel<const CH: usize>(&mut self, run: u32, bits: u64, lengths: u32) {
        let len = (run + lengths) & 255;
        if CH == 4 && len > 56 {
            self.put((run >> 8) as u64, run & 255);
            self.put(bits, lengths & 255);
        } else {
            self.put((run >> 8) as u64 | bits.wrapping_shl(run), len);
        }
    }

    // One pixel and the zero run before it, from RUN.
    #[inline(always)]
    fn pixel<const CH: usize, const SUM: bool>(&mut self, run: u32, x: u32) {
        // Look up R and G together on NEON and x86-64. Sparse RGBA rows favor
        // the smaller table since they need each channel for Adler-32 anyway.
        #[cfg(all(
            feature = "simd",
            any(
                all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
                target_arch = "x86_64"
            )
        ))]
        if CH == 3 || !SUM {
            let rg = simd::PAIRS[x as u16 as usize];
            let ba = if CH == 3 { LIT[(x >> 16) as u8 as usize] } else { simd::PAIRS[(x >> 16) as usize] };
            let bits = (rg >> 8) as u64 | ((ba >> 8) as u64).wrapping_shl(rg);
            self.run_pixel::<CH>(run, bits, rg + ba);
            return;
        }
        let [a, b, c, d] = x.to_le_bytes().map(|v| LIT[v as usize]);
        let lo = ((a >> 8) | (b >> 8).wrapping_shl(a)) as u64;
        // Alpha is usually unchanged. Its zero code is two zero bits, which
        // leaves room for the run (at most 17 bits) in the same write.
        if CH == 3 || x >> 24 == 0 {
            let bits = lo | ((c >> 8) as u64).wrapping_shl(a + b);
            let alpha = if CH == 3 { 0 } else { 2 };
            self.put((run >> 8) as u64 | bits.wrapping_shl(run), (run + a + b + c + alpha) & 255);
            return;
        }
        let hi = (c >> 8) | (d >> 8).wrapping_shl(c);
        let bits = lo | (hi as u64).wrapping_shl(a + b);
        self.run_pixel::<CH>(run, bits, a + b + c + d);
    }
    // Keep the long-run writer out of the Wasm changed-pixel loop.
    #[cfg_attr(target_arch = "wasm32", inline(never))]
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    fn zeros<const CH: usize>(&mut self, pixels: usize) {
        if pixels <= 64 {
            let run = RUN[CH - 3][pixels];
            self.put((run >> 8) as u64, run & 255);
            return;
        }
        // Seed a run with a literal so even the first pixel can use distance 1.
        let mut n = CH * pixels - 1;
        let mut prefix = 2;
        // A 258-byte match uses four length bits and one zero distance
        // bit. Pack eight such matches per write, then append the shorter
        // tail to the remaining (at most seven) full-length matches.
        const EIGHT: u64 = {
            assert!(LENS[285] == 4);
            let mut bits = 0;
            let mut i = 0;
            while i < 8 {
                bits = (bits << 5) | CODES[285] as u64;
                i += 1;
            }
            bits
        };
        while n >= 8 * 258 {
            self.put(EIGHT << prefix, 40 + prefix);
            prefix = 0;
            n -= 8 * 258;
        }
        let count = (n / 258 * 5) as u32;
        let (value, len) = MATCH[n % 258];
        let bits = (EIGHT & ((1 << count) - 1)) | ((value as u64) << count);
        self.put(bits << prefix, len as u32 + count + prefix);
    }
    fn header(&mut self) {
        // One final dynamic block, 286 literal/length codes, one distance code.
        self.put(5, 3);
        self.put(29, 5);
        self.put(0, 5);
        self.put(15, 4);
        // Code-length alphabet in DEFLATE order: symbol 16 (repeat) gets
        // one bit, 17 and 18 are unused, and lengths 0..15 get five bits.
        self.put(1, 9);
        for _ in 0..16 {
            self.put(5, 3);
        }
        let mut i = 0;
        while i < LENS.len() {
            let n = LENS[i];
            self.put(1 | (n.reverse_bits() >> 3) as u64, 5);
            i += 1;
            // Symbol 16 repeats the previous length 3..6 times.
            while LENS[i..].starts_with(&[n; 3]) {
                let mut count = 3;
                while count < 6 && LENS.get(i + count) == Some(&n) {
                    count += 1;
                }
                self.put(((count - 3) as u64) << 1, 3);
                i += count;
            }
        }
        self.put(17, 5); // length 1 for distance 1
    }
    // Returns false if the row changes alpha, which CH = 3 cannot represent.
    #[inline]
    fn scanline<const CH: usize>(
        &mut self,
        row: &[u8],
        above: Option<&[u8]>,
        scratch: &mut Scratch,
        adler: &mut Adler32,
        _previous_size: usize,
    ) -> bool {
        let filter = filter_type(above);
        self.sym(filter as usize);
        adler.append_byte(filter);
        if let Some(prev) = above {
            #[cfg(all(
                feature = "simd",
                any(
                    all(target_arch = "wasm32", target_feature = "simd128"),
                    all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
                    target_arch = "x86_64"
                )
            ))]
            if row.len() >= simd::MIN_ROW {
                return simd::row::<CH>(self, row, prev, scratch, adler, _previous_size);
            }
            up(&mut scratch.line, row, prev);
        } else {
            first::<CH>(&mut scratch.line, row);
        }
        let mut seen = 0;
        for part in scratch.line.chunks(PART) {
            changed(part, &mut scratch.masks);
            seen |= self.pixels::<CH, true>(part, &scratch.masks, adler);
        }
        CH == 4 || seen >> 24 == 0
    }

    // Visit only the nonzero pixels. Writing each one together with the
    // possibly empty zero run before it avoids an unpredictable branch
    // between runs and literals. Returns the bits set in any pixel for
    // CH = 3. SUM is false when the Up filter already computed Adler-32.
    #[inline]
    fn pixels<const CH: usize, const SUM: bool>(&mut self, bytes: &[u8], masks: &Masks, adler: &mut Adler32) -> u32 {
        let row = bytes.as_chunks::<4>().0;
        // In Adler-32 each byte contributes to every subsequent prefix sum.
        // Zero runs only affect the weights of the pixels before them.
        let mut total = 0;
        let mut weighted = 0;
        let mut seen = 0;
        // A local copy lets the compiler keep the writer state in registers.
        let mut s = Sink { out: &mut *self.out, at: self.at, carry: self.carry, shift: self.shift };
        let mut add = |p: [u8; 4], left: usize| {
            if CH == 3 {
                seen |= u32::from_le_bytes(p);
            }
            if SUM {
                let [r, g, b, a] = p.map(u32::from);
                // PART limits a single contribution to 65536 * 4 * 255.
                let a = if CH == 3 { 0 } else { a };
                let sum = r + g + b + a;
                total += sum as u64;
                weighted += (sum * (left * CH) as u32 - (g + 2 * b + 3 * a)) as u64;
            }
        };
        let mut next = 0;
        for (i, (block, &mask)) in row.chunks(64).zip(masks).enumerate() {
            let start = i * 64;
            if mask == u64::MAX && next == start {
                for (k, &p) in block.iter().enumerate() {
                    s.pixel::<CH, SUM>(0, u32::from_le_bytes(p));
                    add(p, row.len() - start - k);
                }
                next += 64;
                continue;
            }
            let mut m = mask;
            if m == 0 {
                continue;
            }
            // Only the first changed pixel can follow a run that started
            // in another mask word. Handle that run once per nonempty word.
            let first = m.trailing_zeros() as usize;
            m &= m - 1;
            let mut run = start + first - next;
            if run > 64 {
                s.zeros::<CH>(run);
                run = 0;
            }
            let pixel = block[first];
            s.pixel::<CH, SUM>(RUN[CH - 3][run], u32::from_le_bytes(pixel));
            add(pixel, row.len() - start - first);
            let mut offset = first + 1;
            while m != 0 {
                let k = m.trailing_zeros() as usize;
                m &= m - 1;
                let Some(&p) = block.get(k) else { break };
                // Both positions are in this 64-pixel word.
                let run = (k - offset) & 63;
                offset = k + 1;
                s.pixel::<CH, SUM>(RUN[CH - 3][run], u32::from_le_bytes(p));
                add(p, row.len() - start - k);
            }
            next = start + offset;
        }
        if next < row.len() {
            s.zeros::<CH>(row.len() - next);
        }
        (self.at, self.carry, self.shift) = (s.at, s.carry, s.shift);
        if SUM {
            adler.append(row.len() * CH, total, weighted);
        }
        seen
    }

    // Staged, pair-batched writer used on SIMD dense rows (where the Up
    // filter already computed Adler-32 and verified alpha for CH == 3).
    #[cfg(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
            target_arch = "x86_64"
        )
    ))]
    #[inline]
    fn pixels_staged<const CH: usize>(&mut self, bytes: &[u8], masks: &Masks, stage: &mut StageBuf) {
        let row = bytes.as_chunks::<4>().0;
        let mut out_at = self.at;
        let mut st = Stage { buf: stage, at: 0, carry: self.carry, shift: self.shift };
        let mut next = 0usize;
        let (full_blocks, rem_block) = row.as_chunks::<64>();
        for (i, (block, &mask)) in full_blocks.iter().zip(masks).enumerate() {
            if mask == 0 {
                continue;
            }
            if st.at >= STAGE_FLUSH {
                st.flush(self.out, &mut out_at);
            }
            let start = i * 64;
            // RUN[CH - 3][1] emits CH literal zeros, identical to encoding an
            // isolated zero pixel directly. Any 64-pixel block with no adjacent
            // zeros can therefore take the unrolled linear path bit-identically.
            let z = !mask;
            if (z & (z >> 1)) == 0 && (mask >> 63) != 0 && ((mask & 1) != 0 || next == start) {
                if next < start {
                    st.zeros::<CH>(self.out, &mut out_at, start - next);
                }
                for pair in block.as_chunks::<2>().0 {
                    st.pixel_pair::<CH>(u32::from_le_bytes(pair[0]), u32::from_le_bytes(pair[1]));
                }
                next = start + 64;
                continue;
            }
            let mut m = mask;
            let first = m.trailing_zeros() as usize;
            m &= m - 1;
            let mut run = start + first - next;
            if run > 64 {
                st.zeros::<CH>(self.out, &mut out_at, run);
                if st.at >= STAGE_FLUSH {
                    st.flush(self.out, &mut out_at);
                }
                run = 0;
            }
            st.pixel::<CH>(RUN[CH - 3][run], u32::from_le_bytes(block[first & 63]));
            let mut offset = first + 1;
            let mut m2 = m & m.wrapping_sub(1);
            while m2 != 0 {
                let k0 = m.trailing_zeros() as usize;
                let k1 = m2.trailing_zeros() as usize;
                m = m2 & (m2 - 1);
                m2 = m & m.wrapping_sub(1);
                let r0 = RUN[CH - 3][(k0 - offset) & 63];
                let r1 = RUN[CH - 3][(k1 - k0 - 1) & 63];
                offset = k1 + 1;
                st.pixel_run_pair::<CH>(r0, u32::from_le_bytes(block[k0 & 63]), r1, u32::from_le_bytes(block[k1 & 63]));
            }
            if m != 0 {
                let k = m.trailing_zeros() as usize;
                let run = (k - offset) & 63;
                offset = k + 1;
                st.pixel::<CH>(RUN[CH - 3][run], u32::from_le_bytes(block[k & 63]));
            }
            next = start + offset;
        }
        if !rem_block.is_empty() {
            let start = full_blocks.len() * 64;
            let mut m = masks[full_blocks.len()] & ((1u64 << rem_block.len()) - 1);
            if m != 0 {
                if st.at >= STAGE_FLUSH {
                    st.flush(self.out, &mut out_at);
                }
                let first = m.trailing_zeros() as usize;
                m &= m - 1;
                let mut run = start + first - next;
                if run > 64 {
                    st.zeros::<CH>(self.out, &mut out_at, run);
                    if st.at >= STAGE_FLUSH {
                        st.flush(self.out, &mut out_at);
                    }
                    run = 0;
                }
                st.pixel::<CH>(RUN[CH - 3][run], u32::from_le_bytes(rem_block[first]));
                let mut offset = first + 1;
                while m != 0 {
                    let k = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let run = (k - offset) & 63;
                    offset = k + 1;
                    st.pixel::<CH>(RUN[CH - 3][run], u32::from_le_bytes(rem_block[k]));
                }
                next = start + offset;
            }
        }
        if next < row.len() {
            st.zeros::<CH>(self.out, &mut out_at, row.len() - next);
        }
        st.flush(self.out, &mut out_at);
        (self.at, self.carry, self.shift) = (out_at, st.carry, st.shift);
    }
}

fn changed(bytes: &[u8], masks: &mut [u64]) {
    for (mask, block) in masks.iter_mut().zip(bytes.chunks(256)) {
        *mask = 0;
        for (i, eight) in block.chunks(32).enumerate() {
            if eight == [0; 32] {
                continue;
            }
            for (j, p) in eight.as_chunks::<4>().0.iter().enumerate() {
                *mask |= u64::from(*p != [0; 4]) << (8 * i + j);
            }
        }
    }
}

// Other targets have CRC or carry-less multiply instructions.
fn crc32(bytes: &[u8]) -> u32 {
    cfg_select! {
        all(feature = "simd", target_arch = "wasm32", target_feature = "simd128") => crc::crc32(bytes),
        _ => crc32fast::hash(bytes),
    }
}

fn finish_chunk(bytes: &mut Vec<u8>, start: usize) {
    let n = (bytes.len() - start - 8) as u32;
    bytes[start..start + 4].copy_from_slice(&n.to_be_bytes());
    let crc = crc32(&bytes[start + 4..]);
    bytes.extend_from_slice(&crc.to_be_bytes());
}

// Upper bound of a stored DEFLATE block's 16-bit LEN field.
const BLOCK: usize = u16::MAX as usize;

fn up(dst: &mut [u8], row: &[u8], above: &[u8]) {
    for ((d, x), y) in dst.iter_mut().zip(row).zip(above) {
        *d = x.wrapping_sub(*y);
    }
}

// Sub on the first row turns horizontal spans into zero runs. All later
// rows use Up. Stored blocks must use the same filters to reuse Adler-32.
fn filter_type(above: Option<&[u8]>) -> u8 {
    if above.is_none() { 1 } else { 2 }
}

fn first<const CH: usize>(line: &mut [u8], row: &[u8]) {
    line[..4].copy_from_slice(&row[..4]);
    if CH == 3 {
        // The remaining alpha differences are already zero on opaque rows.
        line[3] = 0;
    }
    up(&mut line[4..], &row[4..], &row[..row.len() - 4]);
}

// Block boundaries can fall anywhere, even inside a pixel or before a filter.
#[cold]
fn store_rows<const CH: usize>(out: &mut Vec<u8>, pixels: &[u8], line: &mut [u8], mut remaining: usize) {
    let stride = line.len();
    let mut left = 0;
    let mut above = None;
    for row in pixels.chunks_exact(stride) {
        let filter = filter_type(above);
        if let Some(prev) = above {
            up(line, row, prev);
        } else {
            first::<CH>(line, row);
        }
        above = Some(row);
        if CH == 3 {
            for i in 1..stride / 4 {
                line.copy_within(4 * i..4 * i + 3, 3 * i);
            }
        }
        for mut bytes in [&[filter][..], &line[..stride / 4 * CH]] {
            while !bytes.is_empty() {
                if left == 0 {
                    left = remaining.min(BLOCK);
                    remaining -= left;
                    let len = left as u16;
                    out.push(u8::from(remaining == 0)); // BFINAL, BTYPE=00, zero padding
                    out.extend_from_slice(&len.to_le_bytes());
                    out.extend_from_slice(&(!len).to_le_bytes());
                }
                let n = left.min(bytes.len());
                out.extend_from_slice(&bytes[..n]);
                bytes = &bytes[n..];
                left -= n;
            }
        }
    }
    debug_assert_eq!((remaining, left), (0, 0));
}

fn opaque_band(row: &[u8]) -> bool {
    const ALPHA_MASK: u64 = 0xFF00_0000_FF00_0000;
    let (pairs, tail) = row.as_chunks::<8>();
    let mut acc = ALPHA_MASK;
    for &p in pairs {
        acc &= u64::from_le_bytes(p);
    }
    acc == ALPHA_MASK && tail.as_chunks::<4>().0.iter().all(|p| p[3] == 255)
}

/// Encode row-major, straight-alpha RGBA8 including RGB under zero alpha.
/// Writes an RGB PNG when every pixel is opaque and an RGBA PNG otherwise.
/// Returns TooLarge when the stream cannot fit a single IDAT or allocation fails.
pub fn encode_rgba8(pixels: &[u8], width: u32, height: u32) -> Result<Vec<u8>, Error> {
    if !pixels.len().is_multiple_of(4) || u64::from(width) * u64::from(height) != (pixels.len() / 4) as u64 {
        return Err(Error::Dimensions);
    }
    check_size(width, height)?;
    // Probe thin edge bands, including antialiasing just inside a tile.
    // Inspect about 1% of the input even on large opaque maps. Interior
    // alpha changes are still caught by the scanline filter.
    let stride = width as usize * 4;
    let band = stride * (height as usize).div_ceil(256);
    if opaque_band(&pixels[..band])
        && (height == 1 || opaque_band(&pixels[pixels.len() - band..]))
        && let Some(png) = encode::<3>(pixels, width, height)?
    {
        return Ok(png);
    }
    encode::<4>(pixels, width, height)?.ok_or(Error::Dimensions)
}

fn check_size(width: u32, height: u32) -> Result<(), Error> {
    if !(1..=0x7fffffff).contains(&width) || !(1..=0x7fffffff).contains(&height) {
        return Err(Error::Dimensions);
    }
    // At most 44 bits per pixel, plus the row filter, header and scratch.
    if u64::from(width) * u64::from(height) > (i32::MAX as u64).saturating_sub(u64::from(height) + 32768) / 6 {
        return Err(Error::TooLarge);
    }
    Ok(())
}

// None if CH = 3 and a pixel is not opaque.
fn encode<const CH: usize>(pixels: &[u8], width: u32, height: u32) -> Result<Option<Vec<u8>>, Error> {
    let w = width as usize;
    let mut stream = Stream::new(width, height, CH == 3, pixels.len() / 3 + 1024)?;
    if !stream.rows::<CH>(pixels, None, true, pixels.len().min(16384))? {
        return Ok(None);
    }
    let mut png = stream.png;
    let filtered = (w * CH + 1) * height as usize;
    // Each stored block has a flag byte, LEN and NLEN. Retain the zlib header.
    if png.len() - DEFLATE_START > filtered + 5 * filtered.div_ceil(BLOCK) {
        png.truncate(DEFLATE_START);
        store_rows::<CH>(&mut png, pixels, &mut stream.scratch.line, filtered);
    }
    finish_png(png, stream.adler, 33).map(Some)
}

// Signature, IHDR, IDAT length and type, then the zlib header.
const DEFLATE_START: usize = 33 + 8 + 2;

struct Stream {
    png: Vec<u8>,
    scratch: Scratch,
    adler: Adler32,
    cursor: (usize, u64, u32),
    previous_size: usize,
}

impl Stream {
    fn new(width: u32, height: u32, opaque: bool, reserve: usize) -> Result<Self, Error> {
        let stride = width as usize * 4;
        let mut png = Vec::new();
        png.try_reserve_exact(reserve)?;
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n\0\0\0\0IHDR");
        png.extend_from_slice(&width.to_be_bytes());
        png.extend_from_slice(&height.to_be_bytes());
        png.extend_from_slice(&[8, if opaque { 2 } else { 6 }, 0, 0, 0]);
        finish_chunk(&mut png, 8);
        png.extend_from_slice(b"\0\0\0\0IDAT\x78\x01");
        debug_assert_eq!(png.len(), DEFLATE_START);
        png.resize(256, 0);
        let mut s = Sink { out: &mut png, at: DEFLATE_START, carry: 0, shift: 0 };
        s.header();
        let cursor = (s.at, s.carry, s.shift);
        let mut line = Vec::new();
        line.try_reserve_exact(stride)?;
        line.resize(stride, 0);
        let scratch = Scratch {
            line,
            masks: [0; PART / 256],
            #[cfg(all(
                feature = "simd",
                any(
                    all(target_arch = "wasm32", target_feature = "simd128"),
                    all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
                    target_arch = "x86_64"
                )
            ))]
            stage: [0; STAGE_MASK + 1 + 16],
            #[cfg(all(feature = "simd", target_arch = "x86_64"))]
            level: fearless_simd::Level::new(),
        };

        Ok(Self { png, scratch, adler: Adler32::new(), cursor, previous_size: 0 })
    }

    #[inline]
    fn rows<'a, const CH: usize>(
        &mut self,
        pixels: &'a [u8],
        mut above: Option<&'a [u8]>,
        last: bool,
        slack: usize,
    ) -> Result<bool, Error> {
        let Self { png, scratch, adler, cursor, previous_size } = self;
        let stride = scratch.line.len();
        let w = stride / 4;
        for (y, row) in pixels.chunks_exact(stride).enumerate() {
            let (at, carry, shift) = *cursor;
            let need = at + 6 * w + 32;
            if png.len() < need {
                let len = need + slack;
                png.try_reserve(len - png.len())?;
                png.resize(len, 0);
            }
            let mut s = Sink { out: png, at, carry, shift };
            if !s.scanline::<CH>(row, above, scratch, adler, *previous_size) {
                return Ok(false);
            }
            *previous_size = s.at - at;
            above = Some(row);
            if last && y + 1 == pixels.len() / stride {
                s.sym(256);
            }
            *cursor = (s.at, s.carry, s.shift);
        }

        if last {
            png.truncate(cursor.0 + usize::from(cursor.2 != 0));
        }
        Ok(true)
    }
}

fn finish_png(mut png: Vec<u8>, adler: Adler32, chunk: usize) -> Result<Vec<u8>, Error> {
    // Adler-32, IDAT CRC and IEND.
    png.try_reserve_exact(20)?;
    png.extend_from_slice(&adler.finish().to_be_bytes());
    finish_chunk(&mut png, chunk);
    png.extend_from_slice(b"\0\0\0\0IEND\xaeB\x60\x82");
    Ok(png)
}

/// Incremental PNG input for banded rendering. Keeps one previous row across calls.
/// The color type is fixed at start. Without the original pixels we cannot retry
/// as RGB or replace the compressed stream with uncompressed blocks at the end.
#[doc(hidden)]
pub struct RowEncoder {
    stream: Stream,
    above: Vec<u8>,
    // None after an allocation failure partway through a band.
    remaining: Option<usize>,
    opaque: bool,
    /// Where the open IDAT starts in the bytes not taken yet.
    chunk: usize,
}

impl RowEncoder {
    /// Set opaque only when all pixels have alpha 255.
    pub fn start(width: u32, height: u32, opaque: bool) -> Result<Self, Error> {
        check_size(width, height)?;
        let mut above = Vec::new();
        above.try_reserve_exact(width as usize * 4)?;
        Ok(Self {
            stream: Stream::new(width, height, opaque, 1024)?,
            above,
            remaining: Some(height as usize),
            opaque,
            chunk: 33,
        })
    }

    /// Append complete straight-alpha RGBA8 rows in top-to-bottom order.
    pub fn push_rows(&mut self, rgba: &[u8]) -> Result<(), Error> {
        let remaining = self.remaining.ok_or(Error::TooLarge)?;
        if rgba.is_empty() {
            return Ok(());
        }
        let stride = self.stream.scratch.line.len();
        let count = rgba.len() / stride;
        if !rgba.len().is_multiple_of(stride) || count > remaining {
            return Err(Error::Dimensions);
        }
        let above = (!self.above.is_empty()).then_some(self.above.as_slice());
        let last = count == remaining;
        if self.opaque && !opaque_band(rgba) {
            return Err(Error::NotOpaque);
        }
        self.remaining = None;
        let ok = if self.opaque {
            self.stream.rows::<3>(rgba, above, last, 16384)?
        } else {
            self.stream.rows::<4>(rgba, above, last, 16384)?
        };
        debug_assert!(ok);
        self.remaining = Some(remaining - count);
        if !last {
            self.above.clear();
            self.above.extend_from_slice(&rgba[rgba.len() - stride..]);
        }
        Ok(())
    }

    /// The bytes of the PNG that are ready, for a host that writes them out as it goes. They end an IDAT, and
    /// `finish` returns what follows them.
    pub fn take(&mut self) -> Result<Vec<u8>, Error> {
        let (at, carry, shift) = self.stream.cursor;
        if at <= self.chunk + 8 || self.remaining.ok_or(Error::TooLarge)? == 0 {
            return Ok(Vec::new());
        }
        let mut next = Vec::new();
        next.try_reserve_exact(256)?;
        next.extend_from_slice(b"\0\0\0\0IDAT");
        next.resize(256, 0);
        let mut ready = std::mem::replace(&mut self.stream.png, next);
        ready.truncate(at);
        ready.try_reserve_exact(4)?;
        finish_chunk(&mut ready, self.chunk);
        (self.stream.cursor, self.chunk) = ((8, carry, shift), 0);
        Ok(ready)
    }

    /// Return the complete PNG once all rows have been supplied, or what `take` has not returned of it.
    pub fn finish(self) -> Result<Vec<u8>, Error> {
        if self.remaining.ok_or(Error::TooLarge)? != 0 {
            return Err(Error::Dimensions);
        }
        finish_png(self.stream.png, self.stream.adler, self.chunk)
    }
}
