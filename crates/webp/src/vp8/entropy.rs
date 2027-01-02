//! VP8 boolean arithmetic coding (RFC 6386 §7) and residual tokens (§13).
use super::{
    Block, Levels,
    tables::{DEFAULT, Probs, UPDATES},
};
use crate::Error;
use std::ops::Range;

// Internal nodes are positive indices. A leaf is the complement of its symbol.
pub(super) const Y: [[i8; 2]; 4] = [[!4, 1], [2, 3], [!0, !1], [!2, !3]];
pub(super) const UV: [[i8; 2]; 3] = [[!0, 1], [!1, 2], [!2, !3]];
pub(super) const B: [[i8; 2]; 9] = [[!0, 1], [!1, 2], [!2, 3], [4, 6], [!3, 5], [!5, !6], [!4, 7], [!7, 8], [!8, !9]];
pub(super) const Y_PROBS: [u8; 4] = [145, 156, 163, 128];
pub(super) const UV_PROBS: [u8; 3] = [142, 114, 183];
const BASE: [i32; 6] = [5, 7, 11, 19, 35, 67];
const EXTRA: [&[u8]; 6] = [
    &[159],
    &[165, 145],
    &[173, 148, 140],
    &[176, 155, 140, 135],
    &[180, 157, 141, 134, 130],
    &[254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129],
];
const ZIGZAG: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];
const BAND: [usize; 16] = [0, 1, 2, 3, 6, 4, 5, 6, 6, 6, 6, 6, 6, 6, 6, 7];

#[inline(always)]
fn split(range: u32, prob: u8) -> u32 {
    1 + (((range - 1) * u32::from(prob)) >> 8)
}

pub(super) struct Reader<'a> {
    data: &'a [u8],
    value: u64,
    range: u32,
    // Valid buffered bits immediately below the top 8-bit `code` in `value`.
    // Set to -1 when the stream is empty or starts with 255 so the first bit fails.
    avail: i32,
    padded: bool,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        let Some((&first, data)) = bytes.split_first() else {
            return Self { data: &[], value: 0, range: 255, avail: -1, padded: true };
        };
        if first == 255 {
            return Self { data: &[], value: 0, range: 255, avail: -1, padded: true };
        }
        Self { data, value: u64::from(first) << 56, range: 255, avail: 0, padded: false }
    }

    #[cold]
    #[inline(never)]
    fn refill(&mut self, value: u64, avail: i32) -> Option<(u64, i32)> {
        if avail < 0 {
            return None;
        }
        if let Some(&chunk) = self.data.first_chunk::<8>() {
            self.data = &self.data[6..];
            let v = value | ((u64::from_be_bytes(chunk) & !0xffff) >> (8 + avail as u32));
            return Some((v, avail + 48));
        }
        let byte = if let Some((&v, rest)) = self.data.split_first() {
            self.data = rest;
            v
        } else if !self.padded {
            self.padded = true;
            0
        } else {
            return None;
        };
        let v = value | (u64::from(byte) << (48 - avail as u32));
        Some((v, avail + 8))
    }

    #[inline(always)]
    fn step(&mut self, value: &mut u64, range: &mut u32, avail: &mut i32, prob: u8) -> Option<bool> {
        let cut = split(*range, prob);
        let big = u64::from(cut) << 56;
        let bit = *value >= big;
        if bit {
            *value -= big;
            *range -= cut;
        } else {
            *range = cut;
        }
        let n = range.leading_zeros() - 24;
        if n as i32 > *avail {
            (*value, *avail) = self.refill(*value, *avail)?;
        }
        *range <<= n;
        *value <<= n;
        *avail -= n as i32;
        Some(bit)
    }

    #[inline(always)]
    fn step_flag(&mut self, value: &mut u64, range: &mut u32, avail: &mut i32) -> Option<bool> {
        let cut = (*range + 1) >> 1;
        let big = u64::from(cut) << 56;
        let bit = *value >= big;
        if bit {
            *value -= big;
            *range -= cut;
        } else {
            *range = cut;
        }
        let n = u32::from(*range < 128);
        if n as i32 > *avail {
            (*value, *avail) = self.refill(*value, *avail)?;
        }
        *range <<= n;
        *value <<= n;
        *avail -= n as i32;
        Some(bit)
    }

    #[inline(always)]
    fn step_fast(value: &mut u64, range: &mut u32, avail: &mut i32, prob: u8) -> bool {
        let cut = split(*range, prob);
        let big = u64::from(cut) << 56;
        let bit = *value >= big;
        if bit {
            *value -= big;
            *range -= cut;
        } else {
            *range = cut;
        }
        let n = range.leading_zeros() - 24;
        *range <<= n;
        *value <<= n;
        *avail -= n as i32;
        bit
    }

    #[inline(always)]
    fn step_flag_fast(value: &mut u64, range: &mut u32, avail: &mut i32) -> bool {
        let cut = (*range + 1) >> 1;
        let big = u64::from(cut) << 56;
        let bit = *value >= big;
        if bit {
            *value -= big;
            *range -= cut;
        } else {
            *range = cut;
        }
        let n = u32::from(*range < 128);
        *range <<= n;
        *value <<= n;
        *avail -= n as i32;
        bit
    }

    #[inline(always)]
    fn refill32(&mut self, value: &mut u64, avail: &mut i32) {
        if let Some(&chunk) = self.data.first_chunk::<4>() {
            self.data = &self.data[4..];
            *value |= u64::from(u32::from_be_bytes(chunk)) << (24 - *avail as u32);
            *avail += 32;
        }
    }

    #[inline]
    pub fn bit(&mut self, prob: u8) -> Option<bool> {
        let (mut value, mut range, mut avail) = (self.value, self.range, self.avail);
        let bit = self.step(&mut value, &mut range, &mut avail, prob)?;
        (self.value, self.range, self.avail) = (value, range, avail);
        Some(bit)
    }

    #[inline]
    pub fn flag(&mut self) -> Option<bool> {
        let (mut value, mut range, mut avail) = (self.value, self.range, self.avail);
        let bit = self.step_flag(&mut value, &mut range, &mut avail)?;
        (self.value, self.range, self.avail) = (value, range, avail);
        Some(bit)
    }

    pub fn number(&mut self, bits: usize) -> Option<i32> {
        let (mut value, mut range, mut avail) = (self.value, self.range, self.avail);
        let mut n = 0;
        for _ in 0..bits {
            n = n * 2 + i32::from(self.step_flag(&mut value, &mut range, &mut avail)?);
        }
        (self.value, self.range, self.avail) = (value, range, avail);
        Some(n)
    }

    pub fn signed(&mut self, bits: usize) -> Option<i32> {
        if !self.flag()? {
            return Some(0);
        }
        let n = self.number(bits)?;
        Some(if self.flag()? { -n } else { n })
    }

    #[inline]
    pub fn symbol(&mut self, tree: &[[i8; 2]], probs: &[u8], mut node: usize) -> Option<usize> {
        let (mut value, mut range, mut avail) = (self.value, self.range, self.avail);
        loop {
            let bit = self.step(&mut value, &mut range, &mut avail, probs[node])?;
            let next = tree[node][bit as usize];
            if next < 0 {
                (self.value, self.range, self.avail) = (value, range, avail);
                return Some((!next) as usize);
            }
            node = next as usize;
        }
    }

    // Returns the highest coefficient state: 0 = all zero, 1 = DC only, 2 = has AC.
    pub fn block(&mut self, probs: &Probs, plane: usize, ctx: usize, quant: [i32; 2], out: &mut Block) -> Option<u8> {
        // One 16-coefficient block can consume at most 16 * 19 * 7 = 2128 shift bits (< 268 bytes).
        // When at least 288 bytes remain, 32-bit refills can never hit EOF.
        if self.avail >= 0 && self.data.len() >= 288 {
            return Some(self.block_fast(probs, plane, ctx, quant, out));
        }
        self.block_checked(probs, plane, ctx, quant, out)
    }

    #[cold]
    #[inline(never)]
    fn block_checked(
        &mut self,
        probs: &Probs,
        plane: usize,
        mut ctx: usize,
        quant: [i32; 2],
        out: &mut Block,
    ) -> Option<u8> {
        let (mut value, mut range, mut avail) = (self.value, self.range, self.avail);
        let plane_probs = &probs[plane];
        let mut i = usize::from(plane == 0);
        let mut p = &plane_probs[BAND[i]][ctx];
        if !self.step(&mut value, &mut range, &mut avail, p[0])? {
            (self.value, self.range, self.avail) = (value, range, avail);
            return Some(0);
        }
        *out = [0; 16];
        let mut state = 0u8;
        loop {
            while !self.step(&mut value, &mut range, &mut avail, p[1])? {
                i += 1;
                if i == 16 {
                    (self.value, self.range, self.avail) = (value, range, avail);
                    return Some(state);
                }
                p = &plane_probs[BAND[i]][0];
            }
            let mag = if !self.step(&mut value, &mut range, &mut avail, p[2])? {
                ctx = 1;
                1
            } else {
                ctx = 2;
                if !self.step(&mut value, &mut range, &mut avail, p[3])? {
                    if !self.step(&mut value, &mut range, &mut avail, p[4])? {
                        2
                    } else if !self.step(&mut value, &mut range, &mut avail, p[5])? {
                        3
                    } else {
                        4
                    }
                } else {
                    let cat = if !self.step(&mut value, &mut range, &mut avail, p[6])? {
                        usize::from(self.step(&mut value, &mut range, &mut avail, p[7])?)
                    } else if !self.step(&mut value, &mut range, &mut avail, p[8])? {
                        2 + usize::from(self.step(&mut value, &mut range, &mut avail, p[9])?)
                    } else {
                        4 + usize::from(self.step(&mut value, &mut range, &mut avail, p[10])?)
                    };
                    let mut n = 0;
                    for &prob in EXTRA[cat] {
                        n = 2 * n + i32::from(self.step(&mut value, &mut range, &mut avail, prob)?);
                    }
                    BASE[cat] + n
                }
            };
            let v = if self.step_flag(&mut value, &mut range, &mut avail)? { -mag } else { mag };
            out[ZIGZAG[i]] = v * quant[usize::from(i > 0)];
            state = if i > 0 { 2 } else { 1 };
            i += 1;
            if i == 16 {
                break;
            }
            p = &plane_probs[BAND[i]][ctx];
            if !self.step(&mut value, &mut range, &mut avail, p[0])? {
                break;
            }
        }
        (self.value, self.range, self.avail) = (value, range, avail);
        Some(state)
    }

    fn block_fast(&mut self, probs: &Probs, plane: usize, mut ctx: usize, quant: [i32; 2], out: &mut Block) -> u8 {
        let (mut value, mut range, mut avail) = (self.value, self.range, self.avail);
        if avail <= 24 {
            self.refill32(&mut value, &mut avail);
        }
        let plane_probs = &probs[plane];
        let mut i = usize::from(plane == 0);
        let mut p = &plane_probs[BAND[i]][ctx];
        if !Self::step_fast(&mut value, &mut range, &mut avail, p[0]) {
            (self.value, self.range, self.avail) = (value, range, avail);
            return 0;
        }
        *out = [0; 16];
        let mut state = 0u8;
        loop {
            while !Self::step_fast(&mut value, &mut range, &mut avail, p[1]) {
                i += 1;
                if i == 16 {
                    (self.value, self.range, self.avail) = (value, range, avail);
                    return state;
                }
                if avail <= 24 {
                    self.refill32(&mut value, &mut avail);
                }
                p = &plane_probs[BAND[i]][0];
            }
            if avail <= 24 {
                self.refill32(&mut value, &mut avail);
            }
            let mag = if !Self::step_fast(&mut value, &mut range, &mut avail, p[2]) {
                ctx = 1;
                1
            } else {
                ctx = 2;
                if !Self::step_fast(&mut value, &mut range, &mut avail, p[3]) {
                    if !Self::step_fast(&mut value, &mut range, &mut avail, p[4]) {
                        2
                    } else if !Self::step_fast(&mut value, &mut range, &mut avail, p[5]) {
                        3
                    } else {
                        4
                    }
                } else {
                    if avail <= 24 {
                        self.refill32(&mut value, &mut avail);
                    }
                    let cat = if !Self::step_fast(&mut value, &mut range, &mut avail, p[6]) {
                        usize::from(Self::step_fast(&mut value, &mut range, &mut avail, p[7]))
                    } else if !Self::step_fast(&mut value, &mut range, &mut avail, p[8]) {
                        2 + usize::from(Self::step_fast(&mut value, &mut range, &mut avail, p[9]))
                    } else {
                        4 + usize::from(Self::step_fast(&mut value, &mut range, &mut avail, p[10]))
                    };
                    let mut n = 0;
                    for &prob in EXTRA[cat] {
                        if avail <= 24 {
                            self.refill32(&mut value, &mut avail);
                        }
                        n = 2 * n + i32::from(Self::step_fast(&mut value, &mut range, &mut avail, prob));
                    }
                    BASE[cat] + n
                }
            };
            if avail <= 8 {
                self.refill32(&mut value, &mut avail);
            }
            let v = if Self::step_flag_fast(&mut value, &mut range, &mut avail) { -mag } else { mag };
            out[ZIGZAG[i]] = v * quant[usize::from(i > 0)];
            state = if i > 0 { 2 } else { 1 };
            i += 1;
            if i == 16 {
                break;
            }
            if avail <= 24 {
                self.refill32(&mut value, &mut avail);
            }
            p = &plane_probs[BAND[i]][ctx];
            if !Self::step_fast(&mut value, &mut range, &mut avail, p[0]) {
                break;
            }
        }
        (self.value, self.range, self.avail) = (value, range, avail);
        state
    }
}

// Precompute each path through a binary probability tree. The low bit
// is the first branch and a final 1 marks the end.
const fn paths<const N: usize>(tree: &[[i8; 2]]) -> [u16; N] {
    let mut paths = [0; N];
    let mut i = 0;
    while i < N {
        let mut child = !(i as i8);
        let mut path = 1;
        let mut j = tree.len();
        while j > 0 {
            j -= 1;
            if tree[j][0] == child || tree[j][1] == child {
                path = (path << 1) | (tree[j][1] == child) as u16;
                child = j as i8;
            }
        }
        paths[i] = path;
        i += 1;
    }
    paths
}

// The chunks are allocation units only. VP8 still sees one continuous
// partition, including carries across chunk boundaries.
#[derive(Default)]
pub(super) struct Partition {
    chunks: Vec<Vec<u8>>,
    tail: Vec<u8>,
}

impl Partition {
    pub fn len(&self) -> usize {
        self.chunks.iter().map(Vec::len).sum::<usize>() + self.tail.len()
    }

    pub fn append_to(&self, out: &mut Vec<u8>) {
        for chunk in &self.chunks {
            out.extend_from_slice(chunk);
        }
        out.extend_from_slice(&self.tail);
    }
}

pub(super) struct Writer {
    data: Partition,
    range: u32,
    low: u64,
    bits: u32,
}

// At most 47 pending bits, eight range bits, one carry and up to
// seven more bits from normalization fit in the 64-bit accumulator.
const BATCH_BYTES: usize = 6;

impl Writer {
    pub fn new() -> Self {
        Self { data: Partition::default(), range: 255, low: 0, bits: 0 }
    }

    #[inline(always)]
    fn step(&mut self, range: &mut u32, low: &mut u64, bits: &mut u32, prob: u8, bit: bool) -> Result<(), Error> {
        let cut = split(*range, prob);
        if bit {
            *low += u64::from(cut);
            *range -= cut;
        } else {
            *range = cut;
        }
        let n = range.leading_zeros() - 24;
        *range <<= n;
        *low <<= n;
        *bits += n;
        if *bits >= BATCH_BYTES as u32 * 8 {
            (*low, *bits) = self.emit_val(*low, *bits, BATCH_BYTES)?;
        }
        Ok(())
    }

    #[inline(always)]
    fn step_flag(&mut self, range: &mut u32, low: &mut u64, bits: &mut u32, bit: bool) -> Result<(), Error> {
        let cut = (*range + 1) >> 1;
        if bit {
            *low += u64::from(cut);
            *range -= cut;
        } else {
            *range = cut;
        }
        let n = u32::from(*range < 128);
        *range <<= n;
        *low <<= n;
        *bits += n;
        if *bits >= BATCH_BYTES as u32 * 8 {
            (*low, *bits) = self.emit_val(*low, *bits, BATCH_BYTES)?;
        }
        Ok(())
    }

    #[inline(always)]
    fn step_reserved(&mut self, range: &mut u32, low: &mut u64, bits: &mut u32, prob: u8, bit: bool) {
        let cut = split(*range, prob);
        if bit {
            *low += u64::from(cut);
            *range -= cut;
        } else {
            *range = cut;
        }
        let n = range.leading_zeros() - 24;
        *range <<= n;
        *low <<= n;
        *bits += n;
        if *bits >= BATCH_BYTES as u32 * 8 {
            (*low, *bits) = self.emit_val_reserved(*low, *bits, BATCH_BYTES);
        }
    }

    #[inline(always)]
    fn step_flag_reserved(&mut self, range: &mut u32, low: &mut u64, bits: &mut u32, bit: bool) {
        let cut = (*range + 1) >> 1;
        if bit {
            *low += u64::from(cut);
            *range -= cut;
        } else {
            *range = cut;
        }
        let n = u32::from(*range < 128);
        *range <<= n;
        *low <<= n;
        *bits += n;
        if *bits >= BATCH_BYTES as u32 * 8 {
            (*low, *bits) = self.emit_val_reserved(*low, *bits, BATCH_BYTES);
        }
    }

    #[cold]
    #[inline(never)]
    fn emit_val_reserved(&mut self, mut low: u64, mut bits: u32, bytes: usize) -> (u64, u32) {
        bits -= bytes as u32 * 8;
        let shift = bits + 8;
        let chunk = low >> shift;
        low &= (1 << shift) - 1;
        if chunk >> (bytes * 8) != 0 {
            for v in self.data.tail.iter_mut().rev().chain(self.data.chunks.iter_mut().flatten().rev()) {
                *v = v.wrapping_add(1);
                if *v != 0 {
                    break;
                }
            }
        }
        self.data.tail.extend_from_slice(&chunk.to_be_bytes()[8 - bytes..]);
        (low, bits)
    }

    #[inline]
    pub fn reserve(&mut self, additional: usize, chunked: bool) -> Result<(), Error> {
        let tail = &mut self.data.tail;
        if tail.capacity() - tail.len() < additional {
            // Row input releases coefficient chunks as the partition grows.
            // Small allocations can reuse those holes without moving earlier bytes.
            if chunked {
                if !tail.is_empty() {
                    self.data.chunks.try_reserve(1).map_err(|_| Error::TooLarge)?;
                    self.data.chunks.push(std::mem::take(tail));
                }
                tail.try_reserve_exact(additional.max(32 * 1024)).map_err(|_| Error::TooLarge)?;
            } else {
                tail.try_reserve(additional).map_err(|_| Error::TooLarge)?;
            }
        }
        Ok(())
    }

    #[inline]
    pub fn bit(&mut self, prob: u8, bit: bool) -> Result<(), Error> {
        let (mut range, mut low, mut bits) = (self.range, self.low, self.bits);
        self.step(&mut range, &mut low, &mut bits, prob, bit)?;
        (self.range, self.low, self.bits) = (range, low, bits);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn emit_val(&mut self, low: u64, bits: u32, bytes: usize) -> Result<(u64, u32), Error> {
        self.data.tail.try_reserve(bytes).map_err(|_| Error::TooLarge)?;
        Ok(self.emit_val_reserved(low, bits, bytes))
    }

    #[cfg(test)]
    fn emit(&mut self, bytes: usize) -> Result<(), Error> {
        (self.low, self.bits) = self.emit_val(self.low, self.bits, bytes)?;
        Ok(())
    }

    pub fn number(&mut self, n: usize, value: usize) -> Result<(), Error> {
        let (mut range, mut low, mut bits) = (self.range, self.low, self.bits);
        for i in (0..n).rev() {
            self.step_flag(&mut range, &mut low, &mut bits, value & (1 << i) != 0)?;
        }
        (self.range, self.low, self.bits) = (range, low, bits);
        Ok(())
    }

    pub fn modes(&mut self, y: usize, uv: usize) -> Result<(), Error> {
        const LUMA: [u16; 5] = paths(&Y);
        const CHROMA: [u16; 4] = paths(&UV);
        let (mut range, mut low, mut bits) = (self.range, self.low, self.bits);
        walk(&Y, LUMA[y], 0, |node, b| self.step(&mut range, &mut low, &mut bits, Y_PROBS[node], b))?;
        walk(&UV, CHROMA[uv], 0, |node, b| self.step(&mut range, &mut low, &mut bits, UV_PROBS[node], b))?;
        (self.range, self.low, self.bits) = (range, low, bits);
        Ok(())
    }

    pub fn finish(mut self) -> Result<Partition, Error> {
        // Flush through bit() and emit any remaining complete bytes, including a possible carry.
        self.number(32, 0)?;
        let bytes = self.bits as usize / 8;
        if bytes != 0 {
            (self.low, self.bits) = self.emit_val(self.low, self.bits, bytes)?;
        }
        Ok(self.data)
    }
}

#[inline(always)]
fn walk(
    tree: &[[i8; 2]],
    mut path: u16,
    mut node: usize,
    mut bit: impl FnMut(usize, bool) -> Result<(), Error>,
) -> Result<(), Error> {
    while path > 1 {
        let b = path & 1 != 0;
        bit(node, b)?;
        node = tree[node][usize::from(b)] as usize;
        path >>= 1;
    }
    Ok(())
}

/// Writes tokens with the probabilities chosen for the frame.
pub(super) struct TokenWriter {
    pub out: Writer,
    pub probs: Probs,
}

impl TokenWriter {
    #[inline(always)]
    pub fn state(&self) -> (u32, u64, u32) {
        (self.out.range, self.out.low, self.out.bits)
    }

    #[inline(always)]
    pub fn set_state(&mut self, (range, low, bits): (u32, u64, u32)) {
        (self.out.range, self.out.low, self.out.bits) = (range, low, bits);
    }

    #[inline(always)]
    pub fn block_empty_in(
        &mut self,
        (mut range, mut low, mut bits): (u32, u64, u32),
        plane: usize,
        ctx: usize,
    ) -> (u32, u64, u32) {
        let start = usize::from(plane == 0);
        self.out.step_reserved(&mut range, &mut low, &mut bits, self.probs[plane][BAND[start]][ctx][0], false);
        (range, low, bits)
    }

    /// Encode a nonzero block whose zigzag-ordered coefficients `zigzag` cover `start..end`.
    /// Caller must have reserved at least 288 bytes in `self.out`.
    pub fn block_zigzag_in(
        &mut self,
        (mut range, mut low, mut bits): (u32, u64, u32),
        plane: usize,
        mut ctx: usize,
        zigzag: &[i16],
        end: usize,
    ) -> (u32, u64, u32) {
        let start = usize::from(plane == 0);
        let plane_probs = &self.probs[plane];
        let mut skip = false;
        for (offset, &raw) in zigzag.iter().enumerate() {
            let i = start + offset;
            let v = i32::from(raw);
            let p = &plane_probs[BAND[i]][ctx];
            if !skip {
                self.out.step_reserved(&mut range, &mut low, &mut bits, p[0], true);
            }
            if v == 0 {
                self.out.step_reserved(&mut range, &mut low, &mut bits, p[1], false);
                skip = true;
                ctx = 0;
                continue;
            }
            skip = false;
            self.out.step_reserved(&mut range, &mut low, &mut bits, p[1], true);
            let n = v.abs();
            if n == 1 {
                self.out.step_reserved(&mut range, &mut low, &mut bits, p[2], false);
                self.out.step_flag_reserved(&mut range, &mut low, &mut bits, v < 0);
                ctx = 1;
                continue;
            }
            self.out.step_reserved(&mut range, &mut low, &mut bits, p[2], true);
            if n <= 4 {
                self.out.step_reserved(&mut range, &mut low, &mut bits, p[3], false);
                if n == 2 {
                    self.out.step_reserved(&mut range, &mut low, &mut bits, p[4], false);
                } else {
                    self.out.step_reserved(&mut range, &mut low, &mut bits, p[4], true);
                    self.out.step_reserved(&mut range, &mut low, &mut bits, p[5], n == 4);
                }
            } else {
                self.out.step_reserved(&mut range, &mut low, &mut bits, p[3], true);
                let cat = if n < 11 {
                    self.out.step_reserved(&mut range, &mut low, &mut bits, p[6], false);
                    let c = usize::from(n >= 7);
                    self.out.step_reserved(&mut range, &mut low, &mut bits, p[7], c != 0);
                    c
                } else if n < 35 {
                    self.out.step_reserved(&mut range, &mut low, &mut bits, p[6], true);
                    self.out.step_reserved(&mut range, &mut low, &mut bits, p[8], false);
                    let c = usize::from(n >= 19);
                    self.out.step_reserved(&mut range, &mut low, &mut bits, p[9], c != 0);
                    2 + c
                } else {
                    self.out.step_reserved(&mut range, &mut low, &mut bits, p[6], true);
                    self.out.step_reserved(&mut range, &mut low, &mut bits, p[8], true);
                    let c = usize::from(n >= 67);
                    self.out.step_reserved(&mut range, &mut low, &mut bits, p[10], c != 0);
                    4 + c
                };
                let extra = EXTRA[cat];
                let value = n - BASE[cat];
                for (k, &ep) in extra.iter().rev().enumerate().rev() {
                    self.out.step_reserved(&mut range, &mut low, &mut bits, ep, value & (1 << k) != 0);
                }
            }
            self.out.step_flag_reserved(&mut range, &mut low, &mut bits, v < 0);
            ctx = 2;
        }
        if end < 16 {
            self.out.step_reserved(&mut range, &mut low, &mut bits, plane_probs[BAND[end]][ctx][0], false);
        }
        (range, low, bits)
    }

    #[cfg(test)]
    fn block(&mut self, plane: usize, ctx: usize, coeff: &Levels) -> Result<u8, Error> {
        self.out.reserve(288, false)?;
        let mut state = self.state();
        let start = usize::from(plane == 0);
        let mut end = 0;
        for i in (start..16).rev() {
            if coeff[ZIGZAG[i]] != 0 {
                end = i + 1;
                break;
            }
        }
        let nz = if end == 0 {
            state = self.block_empty_in(state, plane, ctx);
            0
        } else {
            let mut zz = [0i16; 16];
            for i in start..end {
                zz[i - start] = coeff[ZIGZAG[i]];
            }
            state = self.block_zigzag_in(state, plane, ctx, &zz[..end - start], end);
            1
        };
        self.set_state(state);
        Ok(nz)
    }
}

/// How often each decision was false and true.
type Decisions = [[[[[u32; 2]; 11]; 3]; 8]; 4];

/// How often each kind of level was coded, by plane, position, state and class. One cell per level
/// says which decisions it took, so counting needs no branches on its size.
/// The state is the context, or `AFTER_ZERO`, where the block cannot end.
pub(super) struct Counts([[[[u32; 16]; 4]; 16]; 4]);

const AFTER_ZERO: usize = 3;

// Levels that take the same decisions share a class: 0, 1, 2, 3, 4, 5.., 7.., 11.., 19.., 35.. and 67...
const CLASS: [u8; 68] = {
    let mut classes = [0; 68];
    let mut n = 0;
    while n < classes.len() {
        classes[n] = match n {
            0..5 => n as u8,
            5..7 => 5,
            7..11 => 6,
            11..19 => 7,
            19..35 => 8,
            35..67 => 9,
            _ => 10,
        };
        n += 1;
    }
    classes
};
// The class of the end of a block, after those of the levels.
const END: usize = 11;

impl Counts {
    pub fn new() -> Self {
        Self([[[[0; 16]; 4]; 16]; 4])
    }

    #[inline]
    pub fn block_empty(&mut self, plane: usize, ctx: usize) {
        let start = usize::from(plane == 0);
        self.0[plane][start][ctx][END] += 1;
    }

    /// Count the levels of a block, copying its `start..end` zigzag coefficients into `dst`,
    /// and return its 1-based zigzag end (0 if all zero).
    #[inline]
    pub fn block_into(&mut self, plane: usize, ctx: usize, coeff: &Levels, dst: &mut [i16]) -> usize {
        let start = usize::from(plane == 0);
        let Some(last) = (start..16).rev().find(|&i| coeff[ZIGZAG[i]] != 0) else {
            self.block_empty(plane, ctx);
            return 0;
        };
        let end = last + 1;
        let counts = &mut self.0[plane];
        let mut state = ctx;
        for i in start..end {
            let raw = coeff[ZIGZAG[i]];
            dst[i - start] = raw;
            let n = usize::from(raw.unsigned_abs()).min(CLASS.len() - 1);
            // The masks change nothing. They spare the bounds checks.
            counts[i][state & 3][usize::from(CLASS[n]) & 15] += 1;
            state = if n == 0 { AFTER_ZERO } else { n.min(2) };
        }
        if end < 16 {
            counts[end][state & 3][END] += 1;
        }
        end
    }

    fn decisions(&self) -> Decisions {
        let mut decisions = [[[[[0; 2]; 11]; 3]; 8]; 4];
        for (plane, positions) in decisions.iter_mut().zip(&self.0) {
            for (i, states) in positions.iter().enumerate() {
                for (state, n) in states.iter().enumerate() {
                    let nodes = &mut plane[BAND[i]][if state == AFTER_ZERO { 0 } else { state }];
                    let mut add = |node: usize, no: Range<usize>, yes: Range<usize>| {
                        nodes[node][0] += n[no].iter().sum::<u32>();
                        nodes[node][1] += n[yes].iter().sum::<u32>();
                    };
                    // The ranges are the classes on each side of the decision.
                    if state != AFTER_ZERO {
                        add(0, END..END + 1, 0..END);
                    }
                    add(1, 0..1, 1..END);
                    add(2, 1..2, 2..END);
                    add(3, 2..5, 5..END);
                    add(4, 2..3, 3..5);
                    add(5, 3..4, 4..5);
                    add(6, 5..7, 7..END);
                    add(7, 5..6, 6..7);
                    add(8, 7..9, 9..END);
                    add(9, 7..8, 8..9);
                    add(10, 9..10, 10..END);
                }
            }
        }
        decisions
    }
}

// The cost in 1/256 bit of a decision whose probability is i/256. Integer
// arithmetic keeps the output identical across platforms.
const COST: [u32; 257] = {
    let mut costs = [0; 257];
    let mut i = 1;
    while i < 256 {
        // log2(i) by repeated squaring of a Q30 mantissa.
        let whole = (i as u32).ilog2();
        let mut x = (i as u64) << (30 - whole);
        let mut log = whole;
        let mut bit = 0;
        while bit < 8 {
            x = (x * x) >> 30;
            log *= 2;
            if x >= 2 << 30 {
                x >>= 1;
                log += 1;
            }
            bit += 1;
        }
        costs[i] = 2048 - log;
        i += 1;
    }
    costs
};

/// The probability of a false decision, from 1 to 255.
pub(super) fn probability([no, yes]: [u32; 2]) -> u8 {
    let (no, total) = (u64::from(no), u64::from(no) + u64::from(yes));
    (no * 256 + total / 2).checked_div(total).map_or(255, |p| p.clamp(1, 255) as u8)
}

fn cost([no, yes]: [u32; 2], prob: u8) -> u64 {
    let p = usize::from(prob);
    u64::from(no) * u64::from(COST[p]) + u64::from(yes) * u64::from(COST[256 - p])
}

impl Counts {
    /// Write the probabilities that save more than their eight bits, and return the table in use.
    pub fn write_probs(&self, header: &mut Writer) -> Result<Probs, Error> {
        let decisions = self.decisions();
        let mut probs = DEFAULT;
        for (i, plane) in probs.iter_mut().enumerate() {
            for (j, band) in plane.iter_mut().enumerate() {
                for (k, nodes) in band.iter_mut().enumerate() {
                    for (l, prob) in nodes.iter_mut().enumerate() {
                        let count = decisions[i][j][k][l];
                        let update = UPDATES[i][j][k][l];
                        let best = probability(count);
                        let flag = |bit: bool| cost([u32::from(!bit), u32::from(bit)], update);
                        let better = cost(count, best) + flag(true) + 8 * 256 < cost(count, *prob) + flag(false);
                        header.bit(update, better)?;
                        if better {
                            header.number(8, best.into())?;
                            *prob = best;
                        }
                    }
                }
            }
        }
        Ok(probs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batched_output_matches_single_byte_flushes() {
        // Stop at different offsets so finish() also exercises short writes.
        for len in 0..128 {
            let mut batched = Writer::new();
            let mut single = Writer::new();
            for i in 0..len + 32 {
                let (p, bit) = if i < len { ((i * 73 + 11) as u8, i % 3 != 0) } else { (128, false) };
                if i < len {
                    batched.bit(p, bit).unwrap();
                }
                single.bit(p, bit).unwrap();
                if single.bits >= 8 {
                    single.emit(1).unwrap();
                }
            }
            assert_eq!(batched.finish().unwrap().tail, single.data.tail, "length {len}");
        }
    }

    #[test]
    fn carry_propagates_across_full_bytes() {
        for bytes in 1..=BATCH_BYTES {
            let mut writer = Writer::new();
            writer.data.tail.extend_from_slice(&[42, 255, 255]);
            writer.bits = bytes as u32 * 8 + 3;
            writer.low = (1 << (writer.bits + 8)) | (19 << 11) | 7;
            writer.emit(bytes).unwrap();
            assert_eq!(&writer.data.tail[..3], &[43, 0, 0]);
            assert_eq!(&writer.data.tail[3..], &19u64.to_be_bytes()[8 - bytes..]);
            assert_eq!((writer.low, writer.bits), (7, 3));
        }
    }

    #[test]
    fn carry_crosses_output_chunks() {
        let mut writer = Writer::new();
        writer.data.chunks = vec![vec![1, 42, 255], vec![255; 4]];
        writer.data.tail = vec![255];
        writer.low = (1 << 16) | (19 << 8);
        writer.bits = 8;
        writer.emit(1).unwrap();
        let mut bytes = Vec::new();
        writer.data.append_to(&mut bytes);
        assert_eq!(writer.data.len(), bytes.len());
        assert_eq!(bytes, [1, 43, 0, 0, 0, 0, 0, 0, 19]);
    }

    // Follow the decisions of a block one by one, as TokenWriter does.
    fn count_decisions(counts: &mut Decisions, plane: usize, mut ctx: usize, coeff: &Levels) {
        let start = usize::from(plane == 0);
        let end = (start..16).rev().find(|&i| coeff[ZIGZAG[i]] != 0).map_or(start, |i| i + 1);
        let mut skip = false;
        for i in start..end {
            let v = i32::from(coeff[ZIGZAG[i]]);
            let c = &mut counts[plane][BAND[i]][ctx];
            if !skip {
                c[0][1] += 1;
            }
            if v == 0 {
                c[1][0] += 1;
                skip = true;
                ctx = 0;
                continue;
            }
            skip = false;
            c[1][1] += 1;
            let n = v.abs();
            if n == 1 {
                c[2][0] += 1;
                ctx = 1;
                continue;
            }
            c[2][1] += 1;
            if n <= 4 {
                c[3][0] += 1;
                if n == 2 {
                    c[4][0] += 1;
                } else {
                    c[4][1] += 1;
                    c[5][usize::from(n == 4)] += 1;
                }
            } else {
                c[3][1] += 1;
                if n < 11 {
                    c[6][0] += 1;
                    c[7][usize::from(n >= 7)] += 1;
                } else if n < 35 {
                    c[6][1] += 1;
                    c[8][0] += 1;
                    c[9][usize::from(n >= 19)] += 1;
                } else {
                    c[6][1] += 1;
                    c[8][1] += 1;
                    c[10][usize::from(n >= 67)] += 1;
                }
            }
            ctx = 2;
        }
        if end < 16 {
            counts[plane][BAND[end]][ctx][0][0] += 1;
        }
    }

    #[test]
    fn level_classes_give_the_decisions_of_each_level() {
        let mut counts = Counts::new();
        let mut expected = [[[[[0; 2]; 11]; 3]; 8]; 4];
        let mut seed = 37u32;
        let mut random = |n: u32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 16) % n
        };
        for case in 0..60_000 {
            let (plane, ctx) = (case % 4, random(3) as usize);
            let (length, bits) = (random(17) as usize, random(12));
            let mut block = [0; 16];
            for &i in &ZIGZAG[..length] {
                block[i] = random(1 << bits) as i16 * if random(2) == 0 { 1 } else { -1 };
            }
            if plane == 0 {
                block[0] = 0;
            }
            let mut stored = [0; 16];
            let end = counts.block_into(plane, ctx, &block, &mut stored);
            count_decisions(&mut expected, plane, ctx, &block);

            let start = usize::from(plane == 0);
            let mut restored = [0; 16];
            for i in start..end {
                restored[ZIGZAG[i]] = stored[i - start];
            }
            assert_eq!(restored, block);
            assert!(end == 0 || block[ZIGZAG[end - 1]] != 0);
        }
        assert_eq!(counts.decisions(), expected);
        assert!(expected[..3].iter().flatten().flatten().flatten().flatten().filter(|&&n| n > 0).count() > 500);
    }

    #[test]
    fn costs_are_fixed_point_logarithms() {
        for (i, &cost) in COST.iter().enumerate().skip(1) {
            let exact = 256.0 * (8.0 - (i as f64).log2());
            assert!((f64::from(cost) - exact).abs() <= 1.0, "{i}: {cost} {exact}");
        }
        assert_eq!([probability([0, 0]), probability([0, 7]), probability([7, 0])], [255, 1, 255]);
        assert_eq!(probability([1, 3]), 64);
    }

    #[test]
    fn reader_rejects_empty_and_255_and_matches_fast_vs_checked_blocks() {
        assert!(Reader::new(&[]).bit(128).is_none());
        assert!(Reader::new(&[255, 0, 0]).bit(1).is_none());
        assert!(Reader::new(&[255, 0, 0]).block(&DEFAULT, 0, 0, [1, 1], &mut [0; 16]).is_none());

        let mut tw = TokenWriter { out: Writer::new(), probs: DEFAULT };
        let mut blocks = Vec::new();
        let vals: [i16; 16] = [0, 1, -1, 2, -3, 4, -5, 7, -11, 19, -35, 67, -120, 500, -1024, 2048];
        for n in 0..80 {
            let mut b = [0i16; 16];
            if n % 4 != 0 {
                for (k, slot) in b.iter_mut().enumerate() {
                    *slot = vals[(n + k * 3) % vals.len()];
                }
            }
            let plane = n % 3;
            if plane == 0 {
                b[0] = 0;
            }
            let ctx = n % 3;
            let nz = tw.block(plane, ctx, &b).unwrap();
            blocks.push((plane, ctx, b.map(i32::from), nz));
        }
        let bytes = tw.out.finish().unwrap().tail;
        assert!(bytes.len() > 288, "stream should exercise both block_fast and block_checked");

        let mut fast = Reader::new(&bytes);
        let mut checked = Reader::new(&bytes);
        for (idx, &(plane, ctx, expected, expected_nz)) in blocks.iter().enumerate() {
            let (mut out_f, mut out_c) = ([99; 16], [99; 16]);
            let sf = fast.block(&DEFAULT, plane, ctx, [1, 1], &mut out_f).unwrap();
            let sc = checked.block_checked(&DEFAULT, plane, ctx, [1, 1], &mut out_c).unwrap();
            assert_eq!(sf, sc, "state mismatch at block {idx}");
            assert_eq!(u8::from(sf != 0), expected_nz, "nz mismatch at block {idx}");
            if sf != 0 {
                assert_eq!(out_f, expected, "fast coeff mismatch at block {idx}");
                assert_eq!(out_c, expected, "checked coeff mismatch at block {idx}");
            }
        }
    }
}
