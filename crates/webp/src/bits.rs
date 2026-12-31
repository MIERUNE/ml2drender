//! VP8L writes the low bit first. Codes are already in wire order.

// The low byte holds the length. The upper 56 bits hold the code.
#[derive(Clone, Copy, Default)]
pub(crate) struct Bits(u64);

impl Bits {
    #[inline]
    pub fn new(value: u64, len: u32) -> Self {
        debug_assert!(len <= 56 && value >> len == 0);
        Self((value << 8) | u64::from(len))
    }

    #[inline(always)]
    fn len(self) -> u32 {
        self.0 as u8 as u32
    }

    #[inline(always)]
    pub fn then(self, next: Self) -> Self {
        debug_assert!(self.len() + next.len() <= 56);
        // Adding the lengths cannot carry into the code. The shifted
        // code starts immediately above the occupied bits of self.
        // Lengths stay below 64, so the shift can ignore the code bits.
        Self(self.0 + (next.0 & 255) + (next.0 & !255).wrapping_shl(self.0 as u32))
    }
}

#[derive(Default)]
pub(crate) struct Writer {
    pending: u64,
    shift: u32,
    bytes: Vec<u8>,
    at: usize,
    data_bits: u64,
    header_failed: bool,
}

impl Writer {
    pub fn new(width: u32, height: u32, alpha: bool) -> Result<Self, super::Error> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(1024).map_err(|_| super::Error::TooLarge)?;
        bytes.extend_from_slice(b"RIFF\0\0\0\0WEBPVP8L\0\0\0\0\x2f");
        let header = (width - 1) | ((height - 1) << 14) | (u32::from(alpha) << 28);
        bytes.extend_from_slice(&header.to_le_bytes());
        Ok(Self { at: bytes.len(), bytes, ..Self::default() })
    }

    pub fn count(&mut self, codes: &[Bits], counts: &[u32]) {
        for (code, &count) in codes.iter().zip(counts) {
            self.data_bits += u64::from(code.len()) * u64::from(count);
        }
    }

    /// Discard accumulated data-bit counts from a completed transform sub-image.
    pub fn reset_count(&mut self) {
        self.data_bits = 0;
    }

    // The histogram gives the exact output size before writing the pixels.
    // Leave one word of slack for the last overlapping write.
    pub fn allocate(&mut self, extra: u64) -> Result<(), super::Error> {
        if self.header_failed {
            return Err(super::Error::TooLarge);
        }
        self.data_bits += extra + u64::from(self.shift) + self.at as u64 * 8;
        let size = usize::try_from(self.data_bits.div_ceil(8) + 8).map_err(|_| super::Error::TooLarge)?;
        if size > self.bytes.len() {
            self.bytes.try_reserve_exact(size - self.bytes.len()).map_err(|_| super::Error::TooLarge)?;
            self.bytes.resize(size, 0);
        }
        Ok(())
    }

    // Grow while writing the header, before the exact size is known.
    #[inline]
    pub fn put(&mut self, bits: Bits) {
        if self.at + 8 > self.bytes.len() {
            // Prefix code emission uses callbacks. Report failure at allocate(),
            // before the encoder can start writing the pixel stream.
            if self.header_failed || self.bytes.try_reserve(1024).is_err() {
                self.header_failed = true;
                return;
            }
            self.bytes.resize(self.at + 1024, 0);
        }
        self.data(|mut data| {
            data.write(bits);
            data
        });
    }

    /// Write with the state in local variables. The closure returns the
    /// writer it was given. After `allocate` every word fits.
    #[inline(always)]
    pub fn data(&mut self, write: impl for<'a> FnOnce(Data<'a>) -> Data<'a>) {
        let data = write(Data { out: &mut self.bytes, at: self.at, pending: self.pending, shift: self.shift });
        (self.at, self.pending, self.shift) = (data.at, data.pending, data.shift);
    }

    pub fn finish(mut self) -> Vec<u8> {
        debug_assert_eq!(self.at as u64 * 8 + u64::from(self.shift), self.data_bits);
        self.bytes.truncate(self.at + usize::from(self.shift != 0));
        let payload = self.bytes.len() as u32 - 20;
        self.bytes[16..20].copy_from_slice(&payload.to_le_bytes());
        if payload & 1 != 0 {
            self.bytes.push(0);
        }
        let riff = self.bytes.len() as u32 - 8;
        self.bytes[4..8].copy_from_slice(&riff.to_le_bytes());
        self.bytes
    }
}

pub(crate) struct Data<'a> {
    out: &'a mut [u8],
    at: usize,
    pending: u64,
    shift: u32,
}

impl Data<'_> {
    // Keep up to seven low bits from the previous write. The next word
    // overwrites the partial byte and the unused high bytes.
    #[inline(always)]
    pub fn write(&mut self, bits: Bits) {
        let merged = self.pending | (bits.0 >> 8) << self.shift;
        let total = self.shift + bits.len();
        self.out[self.at..self.at + 8].copy_from_slice(&merged.to_le_bytes());
        self.at += (total >> 3) as usize;
        self.shift = total & 7;
        self.pending = merged >> (total & 56);
    }

    #[inline(always)]
    pub fn pair(&mut self, first: Bits, second: Bits) {
        if first.len() + second.len() <= 56 {
            self.write(first.then(second));
        } else {
            self.write(first);
            self.write(second);
        }
    }
}
