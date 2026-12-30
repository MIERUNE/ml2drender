//! Resumable DEFLATE decoder writing into a caller-managed sliding buffer.
use super::DEFLATE;
use crate::Error;

/// Largest match distance. The caller keeps this much history in the buffer.
pub(super) const WINDOW: usize = 32768;
/// Writable bytes the decoder needs past the limit passed to `run`.
pub(super) const SLACK: usize = 6 + 258 + 32;

const LIT_BITS: u32 = 12;
const DIST_BITS: u32 = 9;

// Each subtable has at least one symbol and at most 15 - root_bits
// additional bits. Include the temporary subtable before the append.
const LIT_SUB: usize = LITERAL.len() << (15 - LIT_BITS);
const DIST_SUB: usize = DISTANCE.len() << (15 - DIST_BITS);
pub(super) const TABLE_BYTES: usize = size_of::<u32>()
    * ((1 << LIT_BITS) + (1 << DIST_BITS) + LIT_SUB + DIST_SUB + if LIT_SUB > DIST_SUB { LIT_SUB } else { DIST_SUB });

// Table entry layout. The low five bits always count the bits to consume,
// including extra bits.
//   literals:  bits 5-6 = count (1 to 3), bits 8-31 = the bytes
//   length:    bits 8-11 = code length, 12-15 = extra bits, 16-31 = base
//   distance:  same as length
//   SPECIAL:   bits 5-6 clear and bit 7 set. A subtable has its index bits in
//              8-11 and offset in 16-31. Zero there marks END or INVALID.
const SPECIAL: u32 = 1 << 7;
const INVALID: u32 = SPECIAL;
const END: u32 = SPECIAL | 1 << 16;

const LITERAL: [u32; 288] = {
    let mut t = [INVALID; 288];
    let mut i = 0;
    while i < 256 {
        t[i] = (i as u32) << 8 | 1 << 5;
        i += 1;
    }
    t[256] = END;
    let mut base = 3;
    while i < 284 {
        let k = i as u32 - 256;
        let extra = if k < 8 { 0 } else { k / 4 - 1 };
        t[i + 1] = base << 16 | extra << 12;
        base += 1 << extra;
        i += 1;
    }
    t[285] = 258 << 16;
    t
};
const DISTANCE: [u32; 32] = {
    let mut t = [INVALID; 32];
    let mut base = 1;
    let mut i = 0;
    while i < 30 {
        let extra = if i < 2 { 0 } else { i as u32 / 2 - 1 };
        t[i] = base << 16 | extra << 12;
        base += 1 << extra;
        i += 1;
    }
    t
};

#[derive(Clone, Copy, PartialEq)]
enum State {
    Header,
    Stored(usize),
    Codes { runs_only: bool },
    Done,
}

pub(super) struct Inflate<'a> {
    input: &'a [u8],
    at: usize,
    bits: u64,
    count: u32,
    // Zero bytes supplied past the end of the input.
    missing: u32,
    last: bool,
    blocks_left: usize,
    state: State,
    lit: Vec<u32>,
    dist: Vec<u32>,
}

impl<'a> Inflate<'a> {
    pub fn new(input: &'a [u8], blocks_left: usize) -> Self {
        Self {
            input,
            at: 0,
            bits: 0,
            count: 0,
            missing: 0,
            last: false,
            blocks_left,
            state: State::Header,
            lit: Vec::new(),
            dist: Vec::new(),
        }
    }

    pub fn done(&self) -> bool {
        self.state == State::Done
    }

    /// The input after the final block, or None if the stream was truncated.
    pub fn rest(&self) -> Option<&'a [u8]> {
        if self.missing * 8 > self.count {
            return None;
        }
        let unread = (self.count / 8 - self.missing) as usize;
        self.input.get(self.at - unread..)
    }

    // Leaves at least 56 valid bits.
    #[inline(always)]
    fn refill(&mut self) {
        if let Some(b) = self.input.get(self.at..self.at + 8) {
            self.bits |= u64::from_le_bytes(b.try_into().unwrap()) << self.count;
            self.at += ((63 - self.count) >> 3) as usize;
            self.count |= 56;
        } else {
            // Passing values keeps the decoder state in registers.
            (self.at, self.bits, self.count, self.missing) =
                refill_end(self.input, self.at, self.bits, self.count, self.missing);
        }
    }
    #[inline(always)]
    fn skip(&mut self, n: u32) {
        self.bits >>= n;
        self.count -= n;
    }
    #[inline]
    fn take(&mut self, n: u32) -> u32 {
        let v = self.bits as u32 & ((1 << n) - 1);
        self.skip(n);
        v
    }

    /// Decode until `pos` reaches `limit` or the stream ends. May overshoot
    /// the limit by up to six literals and a match, within SLACK.
    pub fn run(&mut self, out: &mut [u8], mut pos: usize, limit: usize) -> Result<usize, Error> {
        while pos < limit {
            match self.state {
                State::Done => break,
                State::Header => {
                    // Empty blocks can rebuild tables without producing any pixels.
                    self.blocks_left = self.blocks_left.checked_sub(1).ok_or(Error::TooLarge)?;
                    self.header()?;
                }
                State::Stored(left) => {
                    let n = left.min(limit - pos);
                    out.get_mut(pos..pos + n)
                        .ok_or(DEFLATE)?
                        .copy_from_slice(self.input.get(self.at..self.at + n).ok_or(DEFLATE)?);
                    self.at += n;
                    pos += n;
                    self.state = if left == n { self.next() } else { State::Stored(left - n) };
                }
                State::Codes { runs_only: true } => pos = self.codes::<true>(out, pos, limit).ok_or(DEFLATE)?,
                State::Codes { runs_only: false } => pos = self.codes::<false>(out, pos, limit).ok_or(DEFLATE)?,
            }
            if self.missing > 8 {
                return Err(DEFLATE);
            }
        }
        Ok(pos)
    }

    fn next(&self) -> State {
        if self.last { State::Done } else { State::Header }
    }

    fn header(&mut self) -> Result<(), Error> {
        self.refill();
        self.last = self.take(1) != 0;
        match self.take(2) {
            0 => {
                self.skip(self.count & 7);
                self.refill();
                let len = self.take(16);
                if len ^ self.take(16) != 0xffff {
                    return Err(DEFLATE);
                }
                // Hand the buffered whole bytes back to the input.
                self.at = self.input.len() - self.rest().ok_or(DEFLATE)?.len();
                (self.bits, self.count, self.missing) = (0, 0, 0);
                self.state = if len == 0 { self.next() } else { State::Stored(len as usize) };
            }
            1 => {
                let mut lens = [8; 288];
                lens[144..256].fill(9);
                lens[256..280].fill(7);
                self.tables(&lens, &[5; 32])?;
            }
            2 => {
                let lits = self.take(5) as usize + 257;
                let dists = self.take(5) as usize + 1;
                let codes = self.take(4) as usize + 4;
                if lits > 286 || dists > 30 {
                    return Err(DEFLATE);
                }
                let mut lens = [0; 19];
                for &i in &[16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15][..codes] {
                    if self.count < 3 {
                        self.refill();
                    }
                    lens[i] = self.take(3) as u8;
                }
                let mut table = [0; 128];
                let mut symbols = [0; 19];
                for (i, s) in symbols.iter_mut().enumerate() {
                    *s = (i as u32) << 16;
                }
                if !build(&lens, &symbols, 7, &mut table, None, false)? {
                    return Err(DEFLATE);
                }
                let mut all = [0u8; 286 + 30];
                let mut i = 0;
                while i < lits + dists {
                    if self.count < 14 {
                        self.refill();
                    }
                    let e = table[self.bits as usize & 127];
                    self.skip(e & 31);
                    let (value, n) = match e >> 16 {
                        16 => (*all.get(i.wrapping_sub(1)).ok_or(DEFLATE)?, 3 + self.take(2)),
                        17 => (0, 3 + self.take(3)),
                        18 => (0, 11 + self.take(7)),
                        v => (v as u8, 1),
                    };
                    let n = n as usize;
                    if i + n > lits + dists {
                        return Err(DEFLATE);
                    }
                    all[i..i + n].fill(value);
                    i += n;
                }
                if all[256] == 0 {
                    return Err(DEFLATE);
                }
                self.tables(&all[..lits], &all[lits..lits + dists])?;
            }
            _ => return Err(DEFLATE),
        }
        Ok(())
    }

    fn tables(&mut self, lits: &[u8], dists: &[u8]) -> Result<(), Error> {
        // A single one-bit code for distance one is common in fast PNG
        // encoders. Every match repeats the previous byte in this block.
        let runs_only = dists == [1];
        self.lit.clear();
        self.lit.try_reserve_exact((1 << LIT_BITS) + LIT_SUB)?;
        self.lit.resize(1 << LIT_BITS, 0);
        {
            let mut sub = Vec::new();
            build(lits, &LITERAL, LIT_BITS, &mut self.lit, Some(&mut sub), false)?;
            pack(&mut self.lit);
            self.lit.append(&mut sub);
        }
        if !runs_only {
            self.dist.clear();
            self.dist.try_reserve_exact((1 << DIST_BITS) + DIST_SUB)?;
            self.dist.resize(1 << DIST_BITS, 0);
            let mut sub = Vec::new();
            build(dists, &DISTANCE, DIST_BITS, &mut self.dist, Some(&mut sub), true)?;
            self.dist.append(&mut sub);
        }
        self.state = State::Codes { runs_only };
        Ok(())
    }

    fn codes<const RUNS_ONLY: bool>(&mut self, out: &mut [u8], mut pos: usize, limit: usize) -> Option<usize> {
        // Local copies let the compiler keep the state in registers.
        let mut s = Self { lit: Vec::new(), dist: Vec::new(), ..*self };
        let lit: &[u32; 1 << LIT_BITS] = self.lit.first_chunk()?;
        let dist: &[u32; 1 << DIST_BITS] = if RUNS_ONLY { &[0; 1 << DIST_BITS] } else { self.dist.first_chunk()? };
        let out = out.get_mut(..limit + SLACK)?;
        let mut state = self.state;
        while pos < limit {
            s.refill();
            let mut e = lit[s.bits as usize & (lit.len() - 1)];
            // Up to three lookups of at most 12 bits each fit in one refill
            // and leave 20 bits for a length code with its extra bits.
            if e & 0x60 != 0 {
                put(out, &mut pos, e);
                s.skip(e & 31);
                e = lit[s.bits as usize & (lit.len() - 1)];
                if e & 0x60 != 0 {
                    put(out, &mut pos, e);
                    s.skip(e & 31);
                    e = lit[s.bits as usize & (lit.len() - 1)];
                    if e & 0x60 != 0 {
                        put(out, &mut pos, e);
                        s.skip(e & 31);
                        continue;
                    }
                }
            }
            if e & SPECIAL != 0 {
                if e >> 16 == 0 {
                    return None;
                }
                if e & !31 == END {
                    s.skip(e & 31);
                    state = self.next();
                    break;
                }
                let index = (s.bits >> LIT_BITS) as usize & ((1 << (e >> 8 & 15)) - 1);
                e = *self.lit.get((e >> 16) as usize + index)?;
                if e & 0x60 != 0 {
                    put(out, &mut pos, e);
                    s.skip(e & 31);
                    continue;
                }
                if e & SPECIAL != 0 {
                    if e & !31 != END {
                        return None;
                    }
                    s.skip(e & 31);
                    state = self.next();
                    break;
                }
            }
            let len = s.value(e);
            if RUNS_ONLY {
                // At most two 12-bit literal entries and a 20-bit length
                // have been read since refill. The distance bit still fits.
                if pos == 0 || s.take(1) != 0 || s.missing > 8 {
                    return None;
                }
                repeat_byte(out, pos, len);
                pos += len;
                continue;
            }
            if s.count < 28 {
                s.refill();
            }
            let mut e = dist[s.bits as usize & (dist.len() - 1)];
            if e & SPECIAL != 0 {
                if e >> 16 == 0 {
                    return None;
                }
                let index = (s.bits >> DIST_BITS) as usize & ((1 << (e >> 8 & 15)) - 1);
                e = *self.dist.get((e >> 16) as usize + index)?;
                if e & SPECIAL != 0 {
                    return None;
                }
            }
            let distance = s.value(e);
            if distance > pos {
                return None;
            }
            copy(out, pos, distance, len);
            pos += len;
            if s.missing > 8 {
                return None;
            }
        }
        (self.at, self.bits, self.count, self.missing) = (s.at, s.bits, s.count, s.missing);
        self.state = state;
        Some(pos)
    }

    // Base plus extra bits of a length or distance.
    #[inline(always)]
    fn value(&mut self, e: u32) -> usize {
        let extra = (self.bits >> (e >> 8 & 15)) as u32 & ((1 << (e >> 12 & 15)) - 1);
        self.skip(e & 31);
        ((e >> 16) + extra) as usize
    }
}

#[cold]
#[inline(never)]
fn refill_end(input: &[u8], mut at: usize, mut bits: u64, mut count: u32, mut missing: u32) -> (usize, u64, u32, u32) {
    // The fast path may leave bits above `count` that are read again.
    bits &= (1 << count) - 1;
    while count < 56 {
        if let Some(&b) = input.get(at) {
            bits |= u64::from(b) << count;
            at += 1;
        } else {
            missing += 1;
        }
        count += 8;
    }
    (at, bits, count, missing)
}

#[inline(always)]
fn put(out: &mut [u8], pos: &mut usize, e: u32) {
    out[*pos..*pos + 4].copy_from_slice(&(e >> 8).to_le_bytes());
    *pos += (e >> 5 & 3) as usize;
}

// Both match paths may overwrite up to 31 bytes past the match (see SLACK).
#[inline(always)]
fn repeat_byte(out: &mut [u8], pos: usize, len: usize) {
    let bytes = [out[pos - 1]; 32];
    let mut at = pos;
    while at < pos + len {
        out[at..at + 32].copy_from_slice(&bytes);
        at += 32;
    }
}

// Copies in steps of 16 or 32 bytes to keep most matches free of branches.
#[inline(always)]
fn copy(out: &mut [u8], pos: usize, distance: usize, len: usize) {
    let from = pos - distance;
    let end = pos + len;
    if distance >= 16 {
        if len <= 16 {
            let v: [u8; 16] = out[from..from + 16].try_into().unwrap();
            out[pos..pos + 16].copy_from_slice(&v);
            return;
        }
        let mut at = pos;
        if distance >= 32 {
            loop {
                let v: [u8; 32] = out[at - distance..at - distance + 32].try_into().unwrap();
                out[at..at + 32].copy_from_slice(&v);
                at += 32;
                if at >= end {
                    return;
                }
            }
        }
        loop {
            let v: [u8; 16] = out[at - distance..at - distance + 16].try_into().unwrap();
            out[at..at + 16].copy_from_slice(&v);
            at += 16;
            if at >= end {
                return;
            }
        }
    }
    if distance == 4 {
        let p: [u8; 4] = out[from..from + 4].try_into().unwrap();
        let v = [p, p, p, p];
        let v = v.as_flattened();
        out[pos..pos + 16].copy_from_slice(v);
        if len > 16 {
            let mut at = pos + 16;
            while at < end {
                out[at..at + 16].copy_from_slice(v);
                at += 16;
            }
        }
        return;
    }
    if distance == 1 {
        repeat_byte(out, pos, len);
        return;
    }
    copy_short(out, pos, distance, len);
}

#[inline(never)]
fn copy_short(out: &mut [u8], pos: usize, distance: usize, len: usize) {
    const STEP: [usize; 16] = [0, 16, 16, 15, 16, 15, 12, 14, 16, 9, 10, 11, 12, 13, 14, 15];
    let from = pos - distance;
    let end = pos + len;
    let mut pat = [0u8; 16];
    pat[..distance].copy_from_slice(&out[from..from + distance]);
    let mut n = distance;
    while n < 16 {
        let k = n.min(16 - n);
        pat.copy_within(..k, n);
        n += k;
    }
    let step = STEP[distance];
    let mut at = pos;
    loop {
        out[at..at + 16].copy_from_slice(&pat);
        at += step;
        if at >= end {
            return;
        }
    }
}

// Merge consecutive short literals into one entry.
fn pack(table: &mut [u32]) {
    // Each suffix i >> used lies at or below i. Going backwards keeps
    // those entries unpacked without copying the 16 KiB table.
    let table: &mut [u32; 1 << LIT_BITS] = table.try_into().unwrap();
    for i in (0..table.len()).rev() {
        let mut e = table[i];
        if e & 0x60 == 0 {
            continue;
        }
        let mut n = 1;
        while n < 3 {
            let used = e & 31;
            let next = table[i >> used];
            if next & 0x60 == 0 || used + (next & 31) > LIT_BITS {
                break;
            }
            // Add the bit counts and literal counts, append the byte.
            e = (e + (next & 0x7f)) | (next >> 8) << (8 + 8 * n);
            n += 1;
        }
        table[i] = e;
    }
}

// Fill a decoding table for canonical codes. Codes longer than `bits` go to
// `sub`, whose offsets count from the end of the main table. Returns whether
// the code is complete. Only a single one-bit code, or no code at all, may
// be incomplete, as in zlib. Reject invalid lengths before filling the tables.
fn build(
    lens: &[u8],
    symbols: &[u32],
    bits: u32,
    main: &mut [u32],
    mut sub: Option<&mut Vec<u32>>,
    allow_empty: bool,
) -> Result<bool, Error> {
    let mut counts = [0u32; 16];
    for &l in lens {
        *counts.get_mut(l as usize).ok_or(DEFLATE)? += 1;
    }
    let used = lens.len() as u32 - counts[0];
    counts[0] = 0;
    let mut offsets = [0usize; 17];
    let mut left = 1i32;
    for l in 1..16 {
        left = left * 2 - counts[l] as i32;
        if left < 0 {
            return Err(DEFLATE);
        }
        offsets[l + 1] = offsets[l] + counts[l] as usize;
    }
    if left > 0 && !(used == 1 && counts[1] == 1 || used == 0 && allow_empty) {
        return Err(DEFLATE);
    }
    let mut sorted = [0u16; 320];
    for (i, &l) in lens.iter().enumerate() {
        if l != 0 {
            sorted[offsets[l as usize]] = i as u16;
            offsets[l as usize] += 1;
        }
    }
    let entry = |symbol: u16, len: u32| {
        let e = symbols[symbol as usize];
        // Lengths and distances also need the code length on its own.
        if e & 0xe0 != 0 { e + len } else { e | len << 8 | (len + (e >> 12 & 15)) }
    };
    main.fill(INVALID);
    let mut code = 0u32;
    let mut i = 0;
    // Codes of each length fill the table prefix of that size, which then
    // doubles for the next length.
    let mut size = 1usize;
    for len in 1..=bits {
        if size < main.len() {
            main.copy_within(..size, size);
            size *= 2;
        }
        code <<= 1;
        for _ in 0..counts[len as usize] {
            main[(code.reverse_bits() >> (32 - len)) as usize] = entry(sorted[i], len);
            code += 1;
            i += 1;
        }
    }
    let Some(sub) = sub.as_mut() else { return Ok(left == 0) };
    if i < used as usize {
        sub.try_reserve_exact((used as usize - i) << (15 - bits))?;
    }
    let mut prefix = usize::MAX;
    let (mut start, mut width) = (0, 0);
    for len in bits + 1..16 {
        code <<= 1;
        for k in 0..counts[len as usize] {
            let reversed = (code.reverse_bits() >> (32 - len)) as usize;
            let low = reversed & (main.len() - 1);
            if low != prefix {
                prefix = low;
                // Widen until the remaining codes fill the subtable.
                width = len - bits;
                let mut room = (1i32 << width) - (counts[len as usize] - k) as i32;
                while room > 0 && bits + width < 15 {
                    width += 1;
                    room = room * 2 - counts[(bits + width) as usize] as i32;
                }
                start = sub.len();
                sub.resize(start + (1 << width), INVALID);
                main[low] = SPECIAL | width << 8 | ((main.len() + start) as u32) << 16;
            }
            let e = entry(sorted[i], len);
            let mut j = reversed >> bits;
            while j < 1 << width {
                sub[start + j] = e;
                j += 1 << (len - bits);
            }
            code += 1;
            i += 1;
        }
    }
    Ok(left == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_and_maximum_depth_codes() {
        let mut stream = Inflate::new(&[], 1);
        for invalid in [&[1, 1, 1][..], &[2, 2], &[16], &[0, 0]] {
            assert!(stream.tables(invalid, &[1]).is_err());
        }
        let lengths = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 15];
        stream.tables(&lengths, &lengths).unwrap();
        assert!(stream.lit.len() > 1 << LIT_BITS);
        assert!(stream.dist.len() > 1 << DIST_BITS);
        assert!(stream.lit.len() <= (1 << LIT_BITS) + LIT_SUB);
        assert!(stream.dist.len() <= (1 << DIST_BITS) + DIST_SUB);
    }

    #[test]
    fn distance_one_checks_the_code_and_history() {
        // Two-bit codes in canonical order: zero, 'A', end, match of 258.
        let mut lens = [0; 286];
        for i in [0, 65, 256, 285] {
            lens[i] = 2;
        }
        // Bits are read from the low end: 'A', match, distance one, end.
        const RUN: u8 = 2 | (3 << 2) | (1 << 5);
        let mut out = [0; 260 + SLACK];
        for dists in [&[1][..], &[1, 1]] {
            let mut stream = Inflate::new(&[RUN], 1);
            stream.last = true;
            stream.tables(&lens, dists).unwrap();
            let pos = stream.run(&mut out, 0, 2).unwrap();
            assert_eq!(pos, 259);
            assert_eq!(stream.run(&mut out, pos, 260).unwrap(), 259);
            assert!(stream.done());
            assert_eq!(stream.rest(), Some(&[][..]));
            assert_eq!(&out[..259], &[b'A'; 259]);
            out.fill(0);
        }
        // A one-symbol tree still requires a zero bit. A match cannot
        // precede the first literal, even when its distance is implicit.
        for input in [[RUN | (1 << 4)], [3]] {
            let mut stream = Inflate::new(&input, 1);
            stream.tables(&lens, &[1]).unwrap();
            assert!(stream.run(&mut out, 0, 260).is_err());
        }
    }
}
