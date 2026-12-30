//! Canonical prefix codes and VP8L tree headers (RFC 9649 §3.7.2.1).
use crate::bits::{Bits, Writer};

/// Code lengths by Moffat and Katajainen's in-place algorithm. The array first
/// holds the sorted weights, then parents and depths of the internal nodes, and
/// finally the lengths of the leaves. Raising the minimum weight keeps the
/// order and flattens a tree that exceeds the depth limit.
fn lengths<const N: usize>(counts: &[u32; N], limit: u8) -> [u8; N] {
    let mut lens = [0; N];
    let mut sorted = [0u64; N];
    let mut n = 0;
    for (i, &count) in counts.iter().enumerate() {
        sorted[n] = (u64::from(count) << 32) | i as u64;
        n += usize::from(count != 0);
    }
    if n <= 1 {
        lens[if n == 0 { 0 } else { sorted[0] as u32 as usize }] = 1;
        return lens;
    }
    let sorted = &mut sorted[..n];
    sorted.sort_unstable();
    let mut nodes = [0u32; N];
    let nodes = &mut nodes[..n];
    let mut floor = 1;
    loop {
        for (node, &s) in nodes.iter_mut().zip(&*sorted) {
            *node = ((s >> 32) as u32).max(floor);
        }
        let (mut leaf, mut internal) = (0, 0);
        for node in 0..n - 1 {
            let mut sum = 0;
            for _ in 0..2 {
                if leaf < n && (internal == node || nodes[leaf] <= nodes[internal]) {
                    sum += nodes[leaf];
                    leaf += 1;
                } else {
                    sum += nodes[internal];
                    nodes[internal] = node as u32;
                    internal += 1;
                }
            }
            nodes[node] = sum;
        }
        // Every parent has a larger index than its children.
        nodes[n - 2] = 0;
        for i in (0..n - 2).rev() {
            nodes[i] = nodes[nodes[i] as usize] + 1;
        }
        // At each depth the slots without an internal node are leaves. The
        // most frequent symbols come last and take the shortest codes.
        let (mut slots, mut depth) = (1, 0);
        let (mut internal, mut leaf) = (n - 1, n);
        while slots > 0 {
            let mut used = 0;
            while internal > 0 && nodes[internal - 1] == depth {
                used += 1;
                internal -= 1;
            }
            for _ in used..slots {
                leaf -= 1;
                nodes[leaf] = depth;
            }
            slots = 2 * used;
            depth += 1;
        }
        if nodes[0] <= u32::from(limit) {
            for (&len, &s) in nodes.iter().zip(&*sorted) {
                lens[s as u32 as usize] = len as u8;
            }
            return lens;
        }
        floor *= 2;
    }
}

fn canonical<const N: usize>(lens: &[u8; N]) -> [Bits; N] {
    let mut codes = [Bits::default(); N];
    let mut next = [0u16; 16];
    for &len in lens {
        next[len as usize] += 1;
    }
    // Single-symbol trees consume no bits.
    if next[0] as usize + 1 >= N {
        return codes;
    }
    let mut start = 0;
    for count in &mut next[1..] {
        let after = start + *count;
        *count = start;
        start = after << 1;
    }
    for (entry, &len) in codes.iter_mut().zip(lens) {
        if len > 0 {
            let code = &mut next[len as usize];
            *entry = Bits::new((code.reverse_bits() >> (16 - len)) as u64, len.into());
            *code += 1;
        }
    }
    codes
}

fn pack_lengths(lens: &[u8], mut emit: impl FnMut(usize, Bits)) {
    let mut i = 0;
    while i < lens.len() {
        let value = lens[i];
        let mut count = 1;
        while i + count < lens.len() && lens[i + count] == value {
            count += 1;
        }
        i += count;
        if value != 0 {
            emit(value as usize, Bits::default());
            count -= 1;
        }
        while count >= 3 {
            let (symbol, base, bits) = if value != 0 {
                (16, 3, 2)
            } else if count <= 10 {
                (17, 3, 3)
            } else {
                (18, 11, 7)
            };
            let extra = (count - base).min((1 << bits) - 1);
            emit(symbol, Bits::new(extra as u64, bits));
            count -= extra + base;
        }
        for _ in 0..count {
            emit(value as usize, Bits::default());
        }
    }
}

pub(crate) fn single(out: &mut Writer, symbol: u8) {
    let wide = symbol > 1;
    out.put(Bits::new(1 | (u64::from(wide) << 2) | (u64::from(symbol) << 3), if wide { 11 } else { 4 }));
}

pub(crate) fn tree<const N: usize>(out: &mut Writer, counts: &[u32; N]) -> [Bits; N] {
    // Four 14-bit channels fit in one write with room for a partial byte.
    let lens = lengths(counts, 14);
    let mut symbols = (0..N).filter(|&i| lens[i] != 0);
    let first = symbols.next().unwrap();
    let second = symbols.next();
    if first < 256 && second.is_none() {
        single(out, first as u8);
    } else if let Some(second) = second
        && second < 256
        && symbols.next().is_none()
    {
        let wide = first > 1;
        out.put(Bits::new(3 | (u64::from(wide) << 2), 3));
        out.put(Bits::new(first as u64, if wide { 8 } else { 1 }));
        out.put(Bits::new(second as u64, 8));
    } else {
        const ORDER: [usize; 19] = [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let mut histogram = [0; 19];
        pack_lengths(&lens, |s, _| histogram[s] += 1);
        let meta = lengths(&histogram, 7);
        let codes = canonical(&meta);
        let n = (ORDER.iter().rposition(|&i| meta[i] > 0).unwrap() + 1).max(4);
        out.put(Bits::new(((n - 4) << 1) as u64, 5));
        for &i in &ORDER[..n] {
            out.put(Bits::new(meta[i].into(), 3));
        }
        out.put(Bits::new(0, 1)); // Full alphabet.
        pack_lengths(&lens, |s, extra| out.put(codes[s].then(extra)));
    }
    let codes = canonical(&lens);
    out.count(&codes, counts);
    codes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skewed_trees_are_complete_and_depth_limited() {
        fn check<const N: usize>(histogram: &[u32; N], limit: u8) {
            let lens = lengths(histogram, limit);
            let mut space = 0;
            for (&n, len) in histogram.iter().zip(lens) {
                assert_eq!(n == 0, len == 0);
                assert!(len <= limit);
                if len > 0 {
                    space += 1 << (limit - len);
                }
            }
            assert_eq!(space, 1 << limit);
        }
        let mut hist = [1; 1304];
        for i in 2..38 {
            hist[i] = hist[i - 1] + hist[i - 2];
        }
        check(&hist, 14);
        check(&[1, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89, 144, 0, 0, 0, 0, 0, 0, 0], 7);
    }
}
