//! Protobuf wire reader shared by vector tiles and glyph ranges.

pub(crate) struct Reader<'a> {
    pub buf: &'a [u8],
    pub pos: usize,
}

impl<'a> Reader<'a> {
    pub fn varint(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = *self.buf.get(self.pos)?;
            self.pos += 1;
            v |= ((b & 0x7f) as u64) << shift;
            if b < 0x80 {
                return Some(v);
            }
        }
        None
    }

    pub fn bytes(&mut self) -> Option<&'a [u8]> {
        let len = usize::try_from(self.varint()?).ok()?;
        self.take(len)
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        let bytes = self.buf.get(self.pos..end)?;
        self.pos = end;
        Some(bytes)
    }

    /// Next (field, wire type); `None` at end.
    pub fn field(&mut self) -> Option<(u64, u8)> {
        if self.pos >= self.buf.len() {
            return None;
        }
        let k = self.varint()?;
        Some((k >> 3, (k & 7) as u8))
    }

    pub fn skip(&mut self, wire: u8) -> Option<()> {
        match wire {
            0 => {
                self.varint()?;
            }
            1 => {
                self.take(8)?;
            }
            2 => {
                self.bytes()?;
            }
            5 => {
                self.take(4)?;
            }
            _ => return None,
        }
        Some(())
    }

    pub fn fixed<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::Reader;

    #[test]
    fn length_delimited_fields_stop_at_the_buffer_boundary() {
        let mut r = Reader { buf: &[0, 2, 3, 4], pos: 0 };
        assert_eq!(r.bytes(), Some([].as_slice()));
        assert_eq!(r.bytes(), Some([3, 4].as_slice()));
        assert_eq!(r.bytes(), None);

        let mut r = Reader { buf: &[3, 1, 2], pos: 0 };
        assert_eq!(r.bytes(), None);
    }

    #[test]
    fn oversized_lengths_are_rejected() {
        let mut r = Reader { buf: &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1], pos: 0 };
        assert_eq!(r.bytes(), None);
    }
}
