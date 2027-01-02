//! CRC-32 for Wasm, which has no carry-less multiply or CRC instruction.
use fearless_simd::{prelude::*, u8x16};

// x^300 + x^155 + x^117 + x^89 + 1 is a multiple of the CRC-32 polynomial.
// Over GF(2) the same holds with every exponent times eight, so clearing a
// byte is the same as XORing it into the bytes at these distances after it.
const AFTER: [usize; 4] = [145, 183, 211, 300];
const SPAN: usize = 300;
// Shorter than every distance, so a block never depends on itself.
const BLOCK: usize = 128;
const PART: usize = 32 * BLOCK;
const MIN: usize = 1024;

pub(super) fn crc32(bytes: &[u8]) -> u32 {
    if bytes.len() < MIN {
        return crc32fast::hash(bytes);
    }
    let simd = cfg_select! {
        target_arch = "aarch64" => fearless_simd::Level::baseline().as_neon().unwrap(),
        target_arch = "wasm32" => fearless_simd::WasmSimd128::assume_supported(),
    };
    let (blocks, _) = bytes[..bytes.len() - SPAN].as_chunks::<BLOCK>();
    let rest = &bytes[blocks.len() * BLOCK..];
    // Cleared bytes, after the last SPAN of them from the previous part.
    let mut cleared = [0; SPAN + PART];
    for (i, part) in blocks.chunks(PART / BLOCK).enumerate() {
        for (j, block) in part.iter().enumerate() {
            let (before, out) = cleared.split_at_mut(SPAN + j * BLOCK);
            let from = AFTER.map(|n| before[before.len() - n..].first_chunk::<BLOCK>().unwrap().as_chunks::<16>().0);
            let out = out[..BLOCK].as_chunks_mut::<16>().0;
            for (k, (out, x)) in out.iter_mut().zip(block.as_chunks::<16>().0).enumerate() {
                let mut x = u8x16::from_slice(simd, x);
                for from in from {
                    x ^= u8x16::from_slice(simd, &from[k]);
                }
                x.store_slice(out);
            }
            if (i, j) == (0, 0) {
                // The initial CRC state is XORed into the first four bytes.
                for x in &mut out[0][..4] {
                    *x ^= 255;
                }
            }
        }
        cleared.copy_within(part.len() * BLOCK.., 0);
    }
    let mut last = [0; SPAN];
    last.copy_from_slice(&rest[..SPAN]);
    for n in AFTER {
        for (x, y) in last.iter_mut().zip(&cleared[SPAN - n..SPAN]) {
            *x ^= y;
        }
    }
    // !0 undoes the initial state, which is already in the cleared bytes.
    let mut hash = crc32fast::Hasher::new_with_initial(!0);
    hash.update(&last);
    hash.update(&rest[SPAN..]);
    hash.finalize()
}

#[test]
fn matches_crc32fast() {
    let mut x = 1u64;
    let data: Vec<u8> = (0..70000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 32) as u8
        })
        .collect();
    for n in (0..9300).chain([32768, 65535, 70000]) {
        assert_eq!(crc32(&data[..n]), crc32fast::hash(&data[..n]), "{n}");
        assert_eq!(crc32(&data[70000 - n..]), crc32fast::hash(&data[70000 - n..]), "{n}");
    }
}
