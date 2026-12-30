//! VP8 boolean arithmetic coding (RFC 6386 §7) and residual tokens (§13).
use super::{Block, tables::Probs};
use crate::Error;

// Internal nodes are positive indices. A leaf is the complement of its symbol.
pub(super) const Y: [[i8; 2]; 4] = [[!4, 1], [2, 3], [!0, !1], [!2, !3]];
pub(super) const UV: [[i8; 2]; 3] = [[!0, 1], [!1, 2], [!2, !3]];
pub(super) const B: [[i8; 2]; 9] = [[!0, 1], [!1, 2], [!2, 3], [4, 6], [!3, 5], [!5, !6], [!4, 7], [!7, 8], [!8, !9]];
pub(super) const Y_PROBS: [u8; 4] = [145, 156, 163, 128];
pub(super) const UV_PROBS: [u8; 3] = [142, 114, 183];
const TOKEN: [[i8; 2]; 11] =
    [[!11, 1], [!0, 2], [!1, 3], [4, 6], [!2, 5], [!3, !4], [7, 8], [!5, !6], [9, 10], [!7, !8], [!9, !10]];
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

fn split(range: u32, prob: u8) -> u32 {
    1 + (((range - 1) * u32::from(prob)) >> 8)
}

pub(super) struct Reader<'a> {
    data: &'a [u8],
    code: u32,
    range: u32,
    pending: u32,
    bits: u32,
    padded: bool,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        let (&first, data) = bytes.split_first().unwrap_or((&255, &[]));
        Self { data, code: first.into(), range: 255, pending: 0, bits: 0, padded: false }
    }

    #[inline]
    pub fn bit(&mut self, prob: u8) -> Option<bool> {
        if self.code >= self.range {
            return None;
        }
        let cut = split(self.range, prob);
        let bit = self.code >= cut;
        if bit {
            self.code -= cut;
            self.range -= cut;
        } else {
            self.range = cut;
        }
        let n = self.range.leading_zeros() - 24;
        if n > self.bits {
            // The final arithmetic interval may extend into one implicit byte.
            let byte = if let Some((&v, rest)) = self.data.split_first() {
                self.data = rest;
                v
            } else if !self.padded {
                self.padded = true;
                0
            } else {
                return None;
            };
            self.pending = (self.pending << 8) | u32::from(byte);
            self.bits += 8;
        }
        self.range <<= n;
        self.bits -= n;
        self.code = (self.code << n) | ((self.pending >> self.bits) & ((1 << n) - 1));
        Some(bit)
    }

    pub fn flag(&mut self) -> Option<bool> {
        self.bit(128)
    }

    pub fn number(&mut self, bits: usize) -> Option<i32> {
        let mut n = 0;
        for _ in 0..bits {
            n = n * 2 + i32::from(self.flag()?);
        }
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
        loop {
            let next = tree[node][self.bit(probs[node])? as usize];
            if next < 0 {
                return Some((!next) as usize);
            }
            node = next as usize;
        }
    }

    pub fn block(&mut self, probs: &Probs, plane: usize, mut ctx: usize, quant: [i32; 2]) -> Option<(Block, u8)> {
        let mut out = [0; 16];
        let mut skip = false;
        let mut nonzero = 0;
        for i in usize::from(plane == 0)..16 {
            let token = self.symbol(&TOKEN, &probs[plane][BAND[i]][ctx], skip as usize)?;
            if token == 11 {
                break;
            }
            skip = token == 0;
            ctx = token.min(2);
            if skip {
                continue;
            }
            let mut value = if token < 5 {
                token as i32
            } else {
                let mut n = 0;
                for &prob in EXTRA[token - 5] {
                    n = 2 * n + i32::from(self.bit(prob)?);
                }
                BASE[token - 5] + n
            };
            if self.flag()? {
                value = -value;
            }
            out[ZIGZAG[i]] = value * quant[usize::from(i > 0)];
            nonzero = 1;
        }
        Some((out, nonzero))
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

pub(super) struct Writer {
    data: Vec<u8>,
    range: u32,
    low: u64,
    bits: u32,
}

// At most 47 pending bits, eight range bits, one carry and up to
// seven more bits from normalization fit in the 64-bit accumulator.
const BATCH_BYTES: usize = 6;

impl Writer {
    pub fn new() -> Self {
        Self { data: Vec::new(), range: 255, low: 0, bits: 0 }
    }

    #[inline]
    pub fn bit(&mut self, prob: u8, bit: bool) -> Result<(), Error> {
        let cut = split(self.range, prob);
        if bit {
            self.low += u64::from(cut);
            self.range -= cut;
        } else {
            self.range = cut;
        }
        let n = self.range.leading_zeros() - 24;
        self.range <<= n;
        self.low <<= n;
        self.bits += n;
        if self.bits >= BATCH_BYTES as u32 * 8 {
            self.emit(BATCH_BYTES)?;
        }
        Ok(())
    }

    fn emit(&mut self, bytes: usize) -> Result<(), Error> {
        self.bits -= bytes as u32 * 8;
        let shift = self.bits + 8;
        let chunk = self.low >> shift;
        self.low &= (1 << shift) - 1;
        if chunk >> (bytes * 8) != 0 {
            for v in self.data.iter_mut().rev() {
                *v = v.wrapping_add(1);
                if *v != 0 {
                    break;
                }
            }
        }
        self.data.try_reserve(bytes).map_err(|_| Error::TooLarge)?;
        self.data.extend_from_slice(&chunk.to_be_bytes()[8 - bytes..]);
        Ok(())
    }

    pub fn number(&mut self, n: usize, value: usize) -> Result<(), Error> {
        for i in (0..n).rev() {
            self.bit(128, value & (1 << i) != 0)?;
        }
        Ok(())
    }

    #[inline(always)]
    fn symbol(&mut self, tree: &[[i8; 2]], probs: &[u8], mut path: u16, mut node: usize) -> Result<(), Error> {
        while path > 1 {
            let b = (path & 1) as usize;
            self.bit(probs[node], b != 0)?;
            node = tree[node][b] as usize;
            path >>= 1;
        }
        Ok(())
    }

    pub fn modes(&mut self, y: usize, uv: usize) -> Result<(), Error> {
        const LUMA: [u16; 5] = paths(&Y);
        const CHROMA: [u16; 4] = paths(&UV);
        self.symbol(&Y, &Y_PROBS, LUMA[y], 0)?;
        self.symbol(&UV, &UV_PROBS, CHROMA[uv], 0)
    }

    pub fn block(&mut self, probs: &Probs, plane: usize, mut ctx: usize, coeff: &Block) -> Result<u8, Error> {
        const PATH: [u16; 12] = paths(&TOKEN);
        let start = usize::from(plane == 0);
        let end = ZIGZAG.iter().rposition(|&i| coeff[i] != 0).map_or(0, |i| i + 1);
        // A zero coefficient suppresses the next end-of-block decision.
        // Emit the single terminating zero bit after the last nonzero value.
        let mut skip = false;
        for i in start..end {
            let v = coeff[ZIGZAG[i]];
            let n = v.abs();
            let p = &probs[plane][BAND[i]][ctx];
            // EOB, zero and one are the first three leaves of TOKEN.
            if !skip {
                self.bit(p[0], true)?;
            }
            self.bit(p[1], n != 0)?;
            skip = n == 0;
            if skip {
                ctx = 0;
                continue;
            }
            self.bit(p[2], n != 1)?;
            if n == 1 {
                self.bit(128, v < 0)?;
                ctx = 1;
                continue;
            }
            let token = if n <= 4 { n as usize } else { 4 + BASE.partition_point(|&b| b <= n) };
            self.symbol(&TOKEN, p, PATH[token] >> 3, 3)?;
            if token >= 5 {
                let extra = EXTRA[token - 5];
                let value = n - BASE[token - 5];
                for (k, &p) in extra.iter().rev().enumerate().rev() {
                    self.bit(p, value & (1 << k) != 0)?;
                }
            }
            self.bit(128, v < 0)?;
            ctx = 2;
        }
        if end < 16 {
            self.bit(probs[plane][BAND[end.max(start)]][ctx][0], false)?;
        }
        Ok(u8::from(end > start))
    }

    pub fn finish(mut self) -> Result<Vec<u8>, Error> {
        // Flush through bit() and emit any remaining complete bytes, including a possible carry.
        self.number(32, 0)?;
        let bytes = self.bits as usize / 8;
        if bytes != 0 {
            self.emit(bytes)?;
        }
        Ok(self.data)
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
            assert_eq!(batched.finish().unwrap(), single.data, "length {len}");
        }
    }

    #[test]
    fn carry_propagates_across_full_bytes() {
        for bytes in 1..=BATCH_BYTES {
            let mut writer = Writer::new();
            writer.data.extend_from_slice(&[42, 255, 255]);
            writer.bits = bytes as u32 * 8 + 3;
            writer.low = (1 << (writer.bits + 8)) | (19 << 11) | 7;
            writer.emit(bytes).unwrap();
            assert_eq!(&writer.data[..3], &[43, 0, 0]);
            assert_eq!(&writer.data[3..], &19u64.to_be_bytes()[8 - bytes..]);
            assert_eq!((writer.low, writer.bits), (7, 3));
        }
    }
}
