//! LSB-first VP8L reader and canonical prefix tables (RFC 9649 §3.7.2).
use super::filled;

pub(super) struct Reader<'a> {
    data: &'a [u8],
    bit: usize,
    slots: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Option<Self> {
        data.len().checked_mul(8)?;
        Some(Self { data, bit: 0, slots: 1 << 20 })
    }

    // At least 57 bits of lookahead. Only advance() consumes bits, so
    // short codes at the end can use the same table as the rest.
    #[inline]
    pub fn window(&self) -> u64 {
        let tail = &self.data[self.bit / 8..];
        let word = if let Some(&bytes) = tail.first_chunk::<8>() {
            bytes
        } else {
            let mut bytes = [0; 8];
            bytes[..tail.len()].copy_from_slice(tail);
            bytes
        };
        u64::from_le_bytes(word) >> (self.bit % 8)
    }

    #[inline]
    pub fn advance(&mut self, n: usize) -> Option<()> {
        if n > self.data.len() * 8 - self.bit {
            return None;
        }
        self.bit += n;
        Some(())
    }

    #[inline]
    pub fn read(&mut self, n: usize) -> Option<usize> {
        let value = self.window() as usize & ((1 << n) - 1);
        self.advance(n)?;
        Some(value)
    }
}

// Four low bits for code length, twelve for the symbol (at most 2327).
pub(super) struct Table {
    mask: usize,
    entries: Vec<u16>,
}

impl Table {
    pub fn has_cache_codes(&self) -> bool {
        self.entries.iter().any(|&entry| entry >> 4 >= 280)
    }

    /// The only symbol, if reading it takes no bits.
    pub fn constant(&self) -> Option<usize> {
        (self.mask == 0).then(|| (self.entries[0] >> 4) as usize)
    }

    #[inline]
    pub fn lookup(&self, window: u64) -> (usize, usize) {
        let entry = self.entries[window as usize & self.mask] as usize;
        (entry >> 4, entry & 15)
    }

    #[inline]
    pub fn read(&self, input: &mut Reader<'_>) -> Option<usize> {
        let (symbol, len) = self.lookup(input.window());
        input.advance(len)?;
        Some(symbol)
    }

    fn build(input: &mut Reader<'_>, lengths: &[u8]) -> Option<Self> {
        let mut counts = [0usize; 16];
        for &len in lengths {
            *counts.get_mut(len as usize)? += 1;
        }
        if lengths.len() - counts[0] == 1 {
            let only = lengths.iter().position(|&n| n != 0)?;
            return Some(Self { mask: 0, entries: filled(1, (only as u16) << 4)? });
        }
        let depth = counts.iter().rposition(|&n| n != 0)?;
        let mut next = [0usize; 16];
        let mut code = 0;
        for i in 1..=depth {
            next[i] = code;
            code = (code + counts[i]) * 2;
        }
        if code != 2 << depth {
            return None;
        }
        let size = 1 << depth;
        input.slots = input.slots.checked_sub(size)?;
        // Group the codes by length, keeping symbol order within a length.
        let mut starts = [0; 16];
        for i in 2..=depth {
            starts[i] = starts[i - 1] + counts[i - 1];
        }
        let mut symbols = filled(lengths.len() - counts[0], 0u16)?;
        for (symbol, &len) in lengths.iter().enumerate() {
            if len != 0 {
                symbols[starts[len as usize]] = (symbol as u16) << 4 | u16::from(len);
                starts[len as usize] += 1;
            }
        }
        // Each extra lookahead bit doubles the span covered by shorter
        // codes. Duplicate that half contiguously, then add the new codes.
        let mut entries = filled(size, 0)?;
        let mut used = 0;
        for n in 1..=depth {
            let half = 1 << (n - 1);
            entries.copy_within(..half, half);
            for (i, &symbol) in symbols[used..starts[n]].iter().enumerate() {
                let slot = (next[n] + i).reverse_bits() >> (usize::BITS as usize - n);
                entries[slot] = symbol;
            }
            used = starts[n];
        }
        Some(Self { mask: size - 1, entries })
    }

    pub fn parse(input: &mut Reader<'_>, alphabet: usize) -> Option<Self> {
        if input.read(1)? != 0 {
            let pair = input.read(1)? != 0;
            let bits = if input.read(1)? == 0 { 1 } else { 8 };
            let a = input.read(bits)?;
            let b = if pair { input.read(8)? } else { a };
            if a >= alphabet || b >= alphabet {
                return None;
            }
            if a == b {
                return Some(Self { mask: 0, entries: filled(1, (a as u16) << 4)? });
            }
            let mut entries = super::reserved(2)?;
            entries.extend([a.min(b), a.max(b)].map(|s| (s as u16) << 4 | 1));
            return Some(Self { mask: 1, entries });
        }

        const ORDER: [usize; 19] = [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let mut lengths = [0; 19];
        for &i in &ORDER[..4 + input.read(4)?] {
            lengths[i] = input.read(3)? as u8;
        }
        let codes = Self::build(input, &lengths)?;
        let limit = if input.read(1)? == 0 {
            alphabet
        } else {
            let bits = 2 + 2 * input.read(3)?;
            2 + input.read(bits)?
        };
        if limit > alphabet {
            return None;
        }
        let mut lengths = filled(alphabet, 0)?;
        let mut at = 0;
        let mut previous = 8;
        for _ in 0..limit {
            if at == alphabet {
                break;
            }
            let (value, count) = match codes.read(input)? {
                16 => (previous, 3 + input.read(2)?),
                17 => (0, 3 + input.read(3)?),
                18 => (0, 11 + input.read(7)?),
                n => {
                    if n != 0 {
                        previous = n as u8;
                    }
                    (n as u8, 1)
                }
            };
            lengths.get_mut(at..at + count)?.fill(value);
            at += count;
        }
        Self::build(input, &lengths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_invalid_lengths_before_spending_slots() {
        let mut input = Reader::new(&[]).unwrap();
        for lengths in [&[0, 0][..], &[1, 1, 1], &[2, 2], &[16], &[255]] {
            assert!(Table::build(&mut input, lengths).is_none());
            assert_eq!(input.slots, 1 << 20);
        }
    }

    #[test]
    fn maximum_depth_tables_share_one_budget() {
        let mut input = Reader::new(&[]).unwrap();
        let lengths = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 15];
        for _ in 0..32 {
            let table = Table::build(&mut input, &lengths).unwrap();
            assert_eq!(table.entries.len(), 1 << 15);
            assert_eq!(table.lookup(u64::MAX), (15, 15));
        }
        assert_eq!(input.slots, 0);
        assert!(Table::build(&mut input, &[1, 1]).is_none());
        assert_eq!(input.slots, 0);
        // A constant symbol needs no full lookup table.
        assert_eq!(Table::build(&mut input, &[0, 1]).unwrap().lookup(0), (1, 0));
    }
}
