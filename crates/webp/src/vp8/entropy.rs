//! VP8 boolean arithmetic coding (RFC 6386 §7) and residual tokens (§13).
use super::{
    Block, Levels,
    tables::{DEFAULT, Probs, UPDATES},
};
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

    pub fn modes(&mut self, y: usize, uv: usize) -> Result<(), Error> {
        const LUMA: [u16; 5] = paths(&Y);
        const CHROMA: [u16; 4] = paths(&UV);
        walk(&Y, LUMA[y], 0, |node, b| self.bit(Y_PROBS[node], b))?;
        walk(&UV, CHROMA[uv], 0, |node, b| self.bit(UV_PROBS[node], b))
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

/// Receives the decisions coding a residual block: first to count them, then to write them.
pub(super) trait Tokens {
    /// A decision whose probability the frame header can set.
    fn node(&mut self, plane: usize, band: usize, ctx: usize, node: usize, bit: bool) -> Result<(), Error>;
    /// A sign or magnitude bit of fixed probability.
    fn fixed(&mut self, prob: u8, bit: bool) -> Result<(), Error>;

    #[inline(always)]
    fn block(&mut self, plane: usize, mut ctx: usize, coeff: &Levels) -> Result<u8, Error> {
        const PATH: [u16; 12] = paths(&TOKEN);
        let start = usize::from(plane == 0);
        let end = ZIGZAG.iter().rposition(|&i| coeff[i] != 0).map_or(0, |i| i + 1);
        // A zero coefficient suppresses the next end-of-block decision.
        // Emit the single terminating zero bit after the last nonzero value.
        let mut skip = false;
        for i in start..end {
            let v = i32::from(coeff[ZIGZAG[i]]);
            let n = v.abs();
            let band = BAND[i];
            // EOB, zero and one are the first three leaves of TOKEN.
            if !skip {
                self.node(plane, band, ctx, 0, true)?;
            }
            self.node(plane, band, ctx, 1, n != 0)?;
            skip = n == 0;
            if skip {
                ctx = 0;
                continue;
            }
            self.node(plane, band, ctx, 2, n != 1)?;
            if n == 1 {
                self.fixed(128, v < 0)?;
                ctx = 1;
                continue;
            }
            let token = if n <= 4 { n as usize } else { 4 + BASE.partition_point(|&b| b <= n) };
            walk(&TOKEN, PATH[token] >> 3, 3, |node, b| self.node(plane, band, ctx, node, b))?;
            if token >= 5 {
                let extra = EXTRA[token - 5];
                let value = n - BASE[token - 5];
                for (k, &p) in extra.iter().rev().enumerate().rev() {
                    self.fixed(p, value & (1 << k) != 0)?;
                }
            }
            self.fixed(128, v < 0)?;
            ctx = 2;
        }
        if end < 16 {
            self.node(plane, BAND[end.max(start)], ctx, 0, false)?;
        }
        Ok(u8::from(end > start))
    }
}

/// Writes tokens with the probabilities chosen for the frame.
pub(super) struct TokenWriter {
    pub out: Writer,
    pub probs: Probs,
}

impl Tokens for TokenWriter {
    #[inline(always)]
    fn node(&mut self, plane: usize, band: usize, ctx: usize, node: usize, bit: bool) -> Result<(), Error> {
        self.out.bit(self.probs[plane][band][ctx][node], bit)
    }

    #[inline(always)]
    fn fixed(&mut self, prob: u8, bit: bool) -> Result<(), Error> {
        self.out.bit(prob, bit)
    }
}

/// How often each decision was false and true.
pub(super) struct Counts([[[[[u32; 2]; 11]; 3]; 8]; 4]);

impl Tokens for Counts {
    #[inline(always)]
    fn node(&mut self, plane: usize, band: usize, ctx: usize, node: usize, bit: bool) -> Result<(), Error> {
        self.0[plane][band][ctx][node][usize::from(bit)] += 1;
        Ok(())
    }

    #[inline(always)]
    fn fixed(&mut self, _: u8, _: bool) -> Result<(), Error> {
        Ok(())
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
    pub fn new() -> Self {
        Self([[[[[0; 2]; 11]; 3]; 8]; 4])
    }

    /// Write the probabilities that save more than their eight bits, and return the table in use.
    pub fn write_probs(&self, header: &mut Writer) -> Result<Probs, Error> {
        let mut probs = DEFAULT;
        for (i, plane) in probs.iter_mut().enumerate() {
            for (j, band) in plane.iter_mut().enumerate() {
                for (k, nodes) in band.iter_mut().enumerate() {
                    for (l, prob) in nodes.iter_mut().enumerate() {
                        let count = self.0[i][j][k][l];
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

    #[test]
    fn costs_are_fixed_point_logarithms() {
        for (i, &cost) in COST.iter().enumerate().skip(1) {
            let exact = 256.0 * (8.0 - (i as f64).log2());
            assert!((f64::from(cost) - exact).abs() <= 1.0, "{i}: {cost} {exact}");
        }
        assert_eq!([probability([0, 0]), probability([0, 7]), probability([7, 0])], [255, 1, 255]);
        assert_eq!(probability([1, 3]), 64);
    }
}
