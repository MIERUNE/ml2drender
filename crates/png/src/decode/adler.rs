//! Running Adler-32 checksum of the inflated bytes.

pub(super) struct Adler(u32, u32);

impl Adler {
    pub fn new() -> Self {
        Self(1, 0)
    }
    pub fn finish(&self) -> u32 {
        self.1 << 16 | self.0
    }
    pub fn update(&mut self, bytes: &[u8]) {
        // 86 groups of 64 bytes (= 5504 bytes) keep each column within i16
        // (86 * 255 = 21930 <= 32767) and s2 within u32 (< 4.23e9).
        for part in bytes.chunks(5504) {
            let (blocks, tail) = part.as_chunks::<16>();
            let (total, weighted) = sums(blocks);
            self.1 += self.0 * (blocks.len() * 16) as u32 + weighted;
            self.0 += total;
            for &b in tail {
                self.0 += b as u32;
                self.1 += self.0;
            }
            self.0 %= 65521;
            self.1 %= 65521;
        }
    }
}

// The sum of all bytes, and the same with each byte weighted by its distance
// from the end.
#[cfg(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
        target_arch = "x86_64"
    )
))]
#[inline]
fn sums(blocks: &[[u8; 16]]) -> (u32, u32) {
    #[cfg(target_arch = "aarch64")]
    {
        sums_with(fearless_simd::Level::baseline().as_neon().unwrap(), blocks)
    }
    #[cfg(target_arch = "wasm32")]
    {
        sums_with(fearless_simd::WasmSimd128::assume_supported(), blocks)
    }
    #[cfg(target_arch = "x86_64")]
    {
        fearless_simd::dispatch!(fearless_simd::Level::new(), simd => sums_with(simd, blocks))
    }
}

#[cfg(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
        target_arch = "x86_64"
    )
))]
#[inline(always)]
fn sums_with<S: fearless_simd::Simd>(simd: S, blocks: &[[u8; 16]]) -> (u32, u32) {
    use fearless_simd::{i16x8, prelude::*, u8x16, u16x8, u32x4};
    // Groups of four blocks shorten the chain of prefix additions.
    let (groups, rest) = blocks.as_chunks::<4>();
    let zero = u16x8::splat(simd, 0);
    let mut lo = [zero; 4];
    let mut hi = [zero; 4];
    let mut prefix = u32x4::splat(simd, 0);
    let mut before = u32x4::splat(simd, 0);
    for group in groups {
        prefix += before;
        let mut sum = zero;
        for i in 0..4 {
            let (l, h) = u8x16::from_slice(simd, &group[i]).widen();
            lo[i] += l;
            hi[i] += h;
            sum += l + h;
        }
        before += sum.pairwise_widening_add();
    }
    let mut weighted = prefix * 64;
    for i in 0..4 {
        let offset = (48 - 16 * i) as i16;
        let first = i16x8::from_slice(simd, &[16, 15, 14, 13, 12, 11, 10, 9]) + offset;
        let last = i16x8::from_slice(simd, &[8, 7, 6, 5, 4, 3, 2, 1]) + offset;
        weighted += u32x4::from_bytes(
            (i16x8::from_bytes(lo[i].to_bytes()).pairwise_dot_product(first)
                + i16x8::from_bytes(hi[i].to_bytes()).pairwise_dot_product(last))
            .to_bytes(),
        );
    }
    let (mut a, mut b) = (before.reduce_sum(), weighted.reduce_sum());
    for &x in rest.as_flattened() {
        a += x as u32;
        b += a;
    }
    (a, b)
}

#[cfg(not(all(
    feature = "simd",
    any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
        target_arch = "x86_64"
    )
)))]
#[inline]
fn sums(blocks: &[[u8; 16]]) -> (u32, u32) {
    let mut columns = [0u32; 16];
    let mut prefix = 0;
    let mut total = 0;
    for block in blocks {
        prefix += total;
        total += block.iter().map(|&b| b as u32).sum::<u32>();
        for i in 0..16 {
            columns[i] += block[i] as u32;
        }
    }
    let weighted = (0..16).map(|i| columns[i] * (16 - i as u32)).sum::<u32>();
    (total, prefix * 16 + weighted)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matches_the_definition() {
        for len in [0, 1, 15, 16, 63, 64, 65, 2047, 2048, 2049, 70000] {
            for f in [|_| 255, |i| (i * 31 % 251) as u8] {
                let data: Vec<u8> = (0..len).map(f).collect();
                let mut adler = Adler::new();
                adler.update(&data[..len / 3]);
                adler.update(&data[len / 3..]);
                let (mut a, mut b) = (1u32, 0u32);
                for &x in &data {
                    a = (a + x as u32) % 65521;
                    b = (b + a) % 65521;
                }
                assert_eq!(adler.finish(), b << 16 | a);
            }
        }
    }
}
