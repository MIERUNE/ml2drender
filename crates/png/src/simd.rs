//! Up filter, changed-pixel masks and Adler-32 in 16-byte vectors.
use super::{Adler32, Masks, PART, Scratch, Sink};
use fearless_simd::{i16x8, i32x4, prelude::*, u8x16, u16x8, u32x4};

// Two consecutive Huffman codes in emission order, indexed by a little-endian
// channel pair. The low byte stores their combined length (at most 22).
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
pub(super) static PAIRS: [u32; 65536] = {
    let mut table = [0; 65536];
    let mut i = 0;
    while i < table.len() {
        let x = super::LIT[i & 255];
        let y = super::LIT[i >> 8];
        table[i] = x + (y & 255) + ((y & !255) << (x & 31));
        i += 1;
    }
    table
};

pub(super) const MIN_ROW: usize = 128;

// Returns false if the row changes alpha, which CH = 3 cannot represent.
#[inline]
pub(super) fn row<const CH: usize>(
    sink: &mut Sink<'_>,
    row: &[u8],
    above: &[u8],
    scratch: &mut Scratch,
    adler: &mut Adler32,
    previous_size: usize,
) -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        let simd = fearless_simd::Level::baseline().as_neon().unwrap();
        row_with::<_, CH>(simd, sink, row, above, scratch, adler, previous_size)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let simd = fearless_simd::WasmSimd128::assume_supported();
        row_with::<_, CH>(simd, sink, row, above, scratch, adler, previous_size)
    }
    #[cfg(target_arch = "x86_64")]
    {
        fearless_simd::dispatch!(fearless_simd::Level::new(), simd => {
            row_with::<_, CH>(simd, sink, row, above, scratch, adler, previous_size)
        })
    }
}

#[inline(always)]
fn row_with<S: Simd, const CH: usize>(
    simd: S,
    sink: &mut Sink<'_>,
    row: &[u8],
    above: &[u8],
    scratch: &mut Scratch,
    adler: &mut Adler32,
    previous_size: usize,
) -> bool {
    // The last row's compressed length predicts density without another pass.
    // A misprediction only changes the cost, never the emitted bits.
    if previous_size <= row.len() / 192 && same_row(simd, row, above) {
        // Preserve the same match boundaries as the general path.
        for part in row.chunks(PART) {
            sink.zeros::<CH>(part.len() / 4);
            adler.append(part.len() / 4 * CH, 0, 0);
        }
        return true;
    }
    // Sum every byte on dense rows, only the changed pixels on sparse ones.
    let dense = previous_size >= row.len() / 8;
    #[cfg(target_arch = "aarch64")]
    let use_staged = previous_size >= row.len() / 4;
    let mut seen = 0;
    for ((part, x), y) in scratch.line.chunks_mut(PART).zip(row.chunks(PART)).zip(above.chunks(PART)) {
        #[cfg(target_arch = "aarch64")]
        if use_staged {
            if !up::<_, CH, true, true>(simd, part, x, y, &mut scratch.masks, adler) {
                return false;
            }
            sink.pixels_staged::<CH>(part, &scratch.masks, &mut scratch.stage);
            continue;
        }
        seen |= if dense {
            up::<_, CH, true, false>(simd, part, x, y, &mut scratch.masks, adler);
            sink.pixels::<CH, false>(part, &scratch.masks, adler)
        } else {
            up::<_, CH, false, false>(simd, part, x, y, &mut scratch.masks, adler);
            sink.pixels::<CH, true>(part, &scratch.masks, adler)
        };
    }
    CH == 4 || seen >> 24 == 0
}

#[inline(always)]
fn same_row<S: Simd>(simd: S, row: &[u8], above: &[u8]) -> bool {
    let (rows, tail) = row.as_chunks::<128>();
    let (prev, prev_tail) = above.as_chunks::<128>();
    for (r, a) in rows.iter().zip(prev) {
        let mut diff = u8x16::splat(simd, 0);
        for (x, y) in r.as_chunks::<16>().0.iter().zip(a.as_chunks::<16>().0) {
            diff |= u8x16::from_slice(simd, x) ^ u8x16::from_slice(simd, y);
        }
        #[cfg(target_arch = "wasm32")]
        let changed = core::arch::wasm32::v128_any_true(diff.into());
        #[cfg(not(target_arch = "wasm32"))]
        let changed = diff.reduce_max() != 0;
        if changed {
            return false;
        }
    }
    tail == prev_tail
}

// Subtract the row above and mark the pixels that changed. With SUM, also add
// the filtered bytes to Adler-32. With ALPHA, return false if CH == 3 and alpha
// changed. That is only faster for `pixels_staged`: `pixels` sees every changed
// pixel anyway.
#[inline(always)]
fn up<S: Simd, const CH: usize, const SUM: bool, const ALPHA: bool>(
    simd: S,
    dst: &mut [u8],
    row: &[u8],
    above: &[u8],
    masks: &mut Masks,
    adler: &mut Adler32,
) -> bool {
    let mut a = 0u64;
    let mut b = 0u64;
    let mut alpha_or = u8x16::splat(simd, 0);
    // 128 vectors keep column sums within i16 (128 * 255 = 32640) and
    // pairwise byte sums within u16 (128 * 510 = 65280).
    for (((d, x), y), masks) in
        dst.chunks_mut(2048).zip(row.chunks(2048)).zip(above.chunks(2048)).zip(masks.chunks_mut(8))
    {
        let (d, dt) = d.as_chunks_mut::<256>();
        let (x, xt) = x.as_chunks::<256>();
        let (y, yt) = y.as_chunks::<256>();
        let mut lo = u16x8::splat(simd, 0);
        let mut hi = u16x8::splat(simd, 0);
        #[cfg(target_arch = "aarch64")]
        let (mut lo1, mut hi1, mut s1_0, mut s1_1) =
            (u16x8::splat(simd, 0), u16x8::splat(simd, 0), u16x8::splat(simd, 0), u16x8::splat(simd, 0));
        let mut prefix = u32x4::splat(simd, 0);
        for (((d, x), y), mask) in d.iter_mut().zip(x).zip(y).zip(&mut *masks) {
            let x = x.as_chunks::<16>().0;
            let y = y.as_chunks::<16>().0;
            let mut word = 0u64;
            for (i, out) in d.as_chunks_mut::<64>().0.iter_mut().enumerate() {
                let out = out.as_chunks_mut::<16>().0;
                let mut g_or = u8x16::splat(simd, 0);
                let v = [0, 1, 2, 3].map(|j| {
                    let z = u8x16::from_slice(simd, &x[4 * i + j]) - u8x16::from_slice(simd, &y[4 * i + j]);
                    z.store_slice(&mut out[j]);
                    if CH == 3 && ALPHA {
                        g_or |= z;
                    }
                    if SUM {
                        #[cfg(target_arch = "aarch64")]
                        {
                            // Two independent accumulator chains (7 live vectors, zero spills):
                            // cuts uadalp/uaddw latency in half and halves prefix updates.
                            if j & 1 == 0 {
                                prefix += (s1_0 + s1_1).pairwise_widening_add();
                                s1_0 += z.pairwise_widening_add();
                                let (l, h) = z.widen();
                                lo += l;
                                hi += h;
                            } else {
                                s1_1 += z.pairwise_widening_add();
                                let (l, h) = z.widen();
                                lo1 += l;
                                hi1 += h;
                            }
                        }
                        #[cfg(not(target_arch = "aarch64"))]
                        {
                            prefix += (lo + hi).pairwise_widening_add();
                            let (l, h) = z.widen();
                            lo += l;
                            hi += h;
                        }
                    }
                    i32x4::from_bytes(z)
                });
                if CH == 3 && ALPHA {
                    alpha_or |= g_or;
                }
                // Saturation keeps nonzero pixels nonzero down to one byte.
                let bytes = v[0].saturating_narrow(v[1]).saturating_narrow(v[2].saturating_narrow(v[3]));
                word |= u64::from(bytes.simd_ne(0).to_bitmask() as u16) << (16 * i);
            }
            *mask = word;
        }
        if SUM {
            // Weight the bytes in their output positions. Each input vector
            // holds four pixels, contributing 12 RGB bytes or 16 RGBA bytes.
            // On accepted RGB rows every omitted alpha difference is zero.
            let (first, last) = if CH == 3 {
                ([12i16, 11, 10, 9, 9, 8, 7, 6], [6i16, 5, 4, 3, 3, 2, 1, 0])
            } else {
                ([16i16, 15, 14, 13, 12, 11, 10, 9], [8i16, 7, 6, 5, 4, 3, 2, 1])
            };
            let first = i16x8::from_slice(simd, &first);
            let last = i16x8::from_slice(simd, &last);
            #[cfg(target_arch = "aarch64")]
            let (weighted, total_a) = {
                let off = (4 * CH) as i16;
                let weights = i16x8::from_bytes(lo.to_bytes()).pairwise_dot_product(first + off)
                    + i16x8::from_bytes(hi.to_bytes()).pairwise_dot_product(last + off)
                    + i16x8::from_bytes(lo1.to_bytes()).pairwise_dot_product(first)
                    + i16x8::from_bytes(hi1.to_bytes()).pairwise_dot_product(last);
                (
                    prefix * (8 * CH) as u32 + u32x4::from_bytes(weights.to_bytes()),
                    (s1_0 + s1_1).pairwise_widening_add().reduce_sum() as u64,
                )
            };
            #[cfg(not(target_arch = "aarch64"))]
            let (weighted, total_a) = {
                let weights = i16x8::from_bytes(lo.to_bytes()).pairwise_dot_product(first)
                    + i16x8::from_bytes(hi.to_bytes()).pairwise_dot_product(last);
                (
                    prefix * (4 * CH) as u32 + u32x4::from_bytes(weights.to_bytes()),
                    (lo + hi).pairwise_widening_add().reduce_sum() as u64,
                )
            };
            b += a * (d.len() * 64 * CH) as u64 + weighted.reduce_sum() as u64;
            a += total_a;
        }
        if !dt.is_empty() {
            crate::up(dt, xt, yt);
            crate::changed(dt, &mut masks[d.len()..]);
            if CH == 3 && ALPHA {
                for pixel in dt.as_chunks::<4>().0 {
                    if pixel[3] != 0 {
                        return false;
                    }
                }
            }
            if SUM {
                for pixel in dt.as_chunks::<4>().0 {
                    for &z in &pixel[..CH] {
                        a += z as u64;
                        b += a;
                    }
                }
            }
        }
    }
    if CH == 3 && ALPHA {
        let a_bytes = alpha_or.as_slice();
        if (a_bytes[3] | a_bytes[7] | a_bytes[11] | a_bytes[15]) != 0 {
            return false;
        }
    }
    if SUM {
        adler.append(dst.len() / 4 * CH, a, b);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{changed, up};

    // Compare the stream, partial bits and checksums at a non-byte-aligned
    // row boundary. Force dense, staged and sparse predictions on every case.
    fn compare(row: &[u8], above: &[u8], previous_size: usize) {
        compare_channels::<4>(row, above, previous_size);
        // Alpha is unchanged in every row the RGB encoder accepts.
        let clear = |v: &[u8]| v.iter().enumerate().map(|(i, &b)| if i % 4 == 3 { 0 } else { b }).collect::<Vec<_>>();
        compare_channels::<3>(&clear(row), &clear(above), previous_size);
    }

    fn compare_channels<const CH: usize>(row: &[u8], above: &[u8], previous_size: usize) {
        let mut scratch = Scratch {
            line: vec![0; row.len()],
            masks: [0; PART / 256],
            #[cfg(target_arch = "aarch64")]
            stage: [0; crate::STAGE_MASK + 1 + 16],
        };
        let mut actual = vec![0; row.len() * 2 + 32];
        let mut expected = actual.clone();
        let mut a = Adler32(65522, 65520);
        let mut b = Adler32(a.0, a.1);
        let mut fast = Sink { out: &mut actual, at: 0, carry: 5, shift: 3 };
        let mut reference = Sink { out: &mut expected, at: 0, carry: 5, shift: 3 };
        let accepted = super::row::<CH>(&mut fast, row, above, &mut scratch, &mut a, previous_size);
        assert!(accepted);
        up(&mut scratch.line, row, above);
        for part in scratch.line.chunks(PART) {
            let mut masks = [0; PART / 256];
            changed(part, &mut masks);
            reference.pixels::<CH, true>(part, &masks, &mut b);
        }
        assert_eq!((fast.at, fast.carry, fast.shift), (reference.at, reference.carry, reference.shift));
        let (fast_at, ref_at) = (fast.at, reference.at);
        assert_eq!(a.finish(), b.finish());
        assert_eq!(&actual[..fast_at], &expected[..ref_at]);
    }

    #[test]
    #[cfg(target_arch = "aarch64")]
    fn paired_codes_match_literals_at_every_bit_offset() {
        paired_codes::<3>();
        paired_codes::<4>();
    }

    #[cfg(target_arch = "aarch64")]
    fn paired_codes<const CH: usize>() {
        // With long codes and a preceding run, a single write may leave
        // too few bits for the carry. Exercise both sides of that boundary.
        for shift in 0..8 {
            for run in crate::RUN[CH - 3] {
                for pixel in [[1, 2, 255, 0], [65, 66, 67, 1], [65, 66, 67, 68]] {
                    let x = u32::from_le_bytes(pixel);
                    let carry = (1 << shift) - 1;
                    let mut actual = [0; 16];
                    let mut expected = [0; 16];
                    let mut fast = Sink { out: &mut actual, at: 0, carry, shift };
                    let mut reference = Sink { out: &mut expected, at: 0, carry, shift };
                    fast.pixel::<CH, false>(run, x);
                    if run != 0 {
                        reference.put((run >> 8) as u64, run & 255);
                    }
                    for &channel in &pixel[..CH] {
                        reference.sym(channel as usize);
                    }
                    assert_eq!((fast.at, fast.carry, fast.shift), (reference.at, reference.carry, reference.shift));
                    assert_eq!(actual, expected);
                }
            }
        }
    }

    #[test]
    fn dense_and_repeated_rows_match_scalar() {
        for len in [128, 132, 2044, 2048, 2052, 4096, 65532, 65536, 65540] {
            let above = vec![1; len];
            let mut row = vec![0; len];
            // All differences are 255, maximizing both halves of each sum.
            // Exercise sparse (< len/8), dense (len/8..len/4), and staged (>= len/4).
            compare(&row, &above, len / 6);
            compare(&row, &above, len);
            row.fill(1);
            compare(&row, &above, 0);
            compare(&row, &above, len / 6);
            compare(&row, &above, len);
            for pos in [0, 15, 16, 127, len - 1] {
                row[pos] = 2;
                compare(&row, &above, 0);
                compare(&row, &above, len / 6);
                compare(&row, &above, len);
                row[pos] = 1;
            }
            // Asymmetric weights distinguish the vectors of a group,
            // including when a scalar tail follows the last group.
            for (i, byte) in row.iter_mut().enumerate() {
                *byte = (37 * i + i / 64) as u8;
            }
            compare(&row, &above, len / 6);
            compare(&row, &above, len);
        }
    }
}
