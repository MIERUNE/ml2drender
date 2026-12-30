//! Reverse the PNG filters of RGB and RGBA rows, writing RGBA.

// All bytes at once, without carries between them.
#[inline(always)]
fn add(a: u32, b: u32) -> u32 {
    ((a & 0x7f7f7f7f) + (b & 0x7f7f7f7f)) ^ ((a ^ b) & 0x80808080)
}

const fn opaque<const N: usize>() -> u32 {
    if N == 3 { 0xff000000 } else { 0 }
}

// One filtered pixel. RGB leaves alpha zero.
#[inline(always)]
fn load<const N: usize>(p: &[u8; N]) -> u32 {
    let mut v = [0; 4];
    v[..N].copy_from_slice(p);
    u32::from_le_bytes(v)
}

#[inline(always)]
pub(super) fn is_zero(bytes: &[u8]) -> bool {
    #[cfg(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
            target_arch = "x86_64"
        )
    ))]
    {
        #[cfg(target_arch = "aarch64")]
        return simd::is_zero(fearless_simd::Level::baseline().as_neon().unwrap(), bytes);
        #[cfg(target_arch = "wasm32")]
        return simd::is_zero(fearless_simd::WasmSimd128::assume_supported(), bytes);
        #[cfg(target_arch = "x86_64")]
        return fearless_simd::dispatch!(fearless_simd::Level::new(), simd => simd::is_zero(simd, bytes));
    }
    #[cfg(not(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
            target_arch = "x86_64"
        )
    )))]
    {
        let (words, tail) = bytes.as_chunks::<8>();
        words.iter().fold(0, |v, b| v | u64::from_le_bytes(*b)) == 0 && tail.iter().all(|&b| b == 0)
    }
}

// Paeth: the nearest of a (left), b (above) and c (above left) to a + b - c,
// preferring them in that order.
#[inline(always)]
fn predict(a: u8, b: u8, c: u8) -> u8 {
    let (a, b, c) = (a as i16, b as i16, c as i16);
    let (low, high) = (a.min(b), a.max(b));
    let middle = 3 * c - (a + b);
    let best = if high <= middle { low } else { c };
    (if middle <= low { high } else { best }) as u8
}

/// Decode a row of N-byte pixels over the one above it.
#[inline]
pub(super) fn in_place<const N: usize>(filter: u8, src: &[u8], line: &mut [u8]) -> Option<()> {
    let mut left = [0u8; N];
    let mut corner = [0u8; N];
    let rows = line.as_chunks_mut::<N>().0.iter_mut().zip(src.as_chunks::<N>().0);
    match filter {
        0 => line.copy_from_slice(src),
        1 => {
            for (o, s) in rows {
                for i in 0..N {
                    left[i] = left[i].wrapping_add(s[i]);
                }
                *o = left;
            }
        }
        2 => {
            for (o, s) in line.iter_mut().zip(src) {
                *o = o.wrapping_add(*s);
            }
        }
        3 => {
            for (o, s) in rows {
                for i in 0..N {
                    left[i] = s[i].wrapping_add(((left[i] as u16 + o[i] as u16) / 2) as u8);
                }
                *o = left;
            }
        }
        4 => {
            for (o, s) in rows {
                for i in 0..N {
                    left[i] = s[i].wrapping_add(predict(left[i], o[i], corner[i]));
                }
                corner = *o;
                *o = left;
            }
        }
        _ => return None,
    }
    Some(())
}

/// Decode one row after its filter byte. `above` and `out` are RGBA. The row
/// above the first one is all zeros. None means an unknown filter.
#[inline]
pub(super) fn row<const N: usize>(filter: u8, src: &[u8], above: &[u8], out: &mut [u8]) -> Option<()> {
    #[cfg(all(
        feature = "simd",
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
            target_arch = "x86_64"
        )
    ))]
    if matches!(filter, 1 | 2 | 4) || (N == 3 && filter == 0) {
        #[cfg(target_arch = "aarch64")]
        simd::row::<_, N>(fearless_simd::Level::baseline().as_neon().unwrap(), filter, src, above, out);
        #[cfg(target_arch = "wasm32")]
        simd::row::<_, N>(fearless_simd::WasmSimd128::assume_supported(), filter, src, above, out);
        #[cfg(target_arch = "x86_64")]
        fearless_simd::dispatch!(fearless_simd::Level::new(), simd => {
            simd::row::<_, N>(simd, filter, src, above, out)
        });
        return Some(());
    }
    let pixels = src.as_chunks::<N>().0;
    let up = above.as_chunks::<4>().0;
    let rows = out.as_chunks_mut::<4>().0.iter_mut().zip(pixels);
    match filter {
        0 if N == 4 => out.copy_from_slice(src),
        0 => {
            for (o, s) in rows {
                *o = [s[0], s[1], s[2], 255];
            }
        }
        1 => {
            let mut left = opaque::<N>();
            for (out, src) in out.chunks_mut(32).zip(src.chunks(8 * N)) {
                let out = out.as_chunks_mut::<4>().0;
                if out.len() == 8 && is_zero(src) {
                    out.fill(left.to_le_bytes());
                    continue;
                }
                for (o, s) in out.iter_mut().zip(src.as_chunks::<N>().0) {
                    left = add(left, load(s));
                    *o = left.to_le_bytes();
                }
            }
        }
        2 if N == 4 => {
            for ((o, s), u) in out.iter_mut().zip(src).zip(above) {
                *o = s.wrapping_add(*u);
            }
        }
        2 => {
            for ((o, s), u) in rows.zip(up) {
                *o = [s[0].wrapping_add(u[0]), s[1].wrapping_add(u[1]), s[2].wrapping_add(u[2]), 255];
            }
        }
        3 => {
            let mut left = 0;
            for ((o, s), u) in rows.zip(up) {
                let u = u32::from_le_bytes(*u);
                let mean = (left & u) + (((left ^ u) >> 1) & 0x7f7f7f7f);
                left = add(mean, load(s));
                *o = (left | opaque::<N>()).to_le_bytes();
            }
        }
        4 => {
            let mut left = [0u8; 4];
            let mut corner = [0u8; 4];
            for ((out, src), up) in out.chunks_mut(32).zip(src.chunks(8 * N)).zip(above.chunks(32)) {
                // Where left = corner and the differences are zero, every
                // pixel equals the one above and the next starts out the same.
                if left[..N] == corner[..N] && out.len() == 32 && is_zero(src) {
                    left = copy_above::<N>(up, out);
                    corner = left;
                    continue;
                }
                let rows = src.as_chunks::<N>().0.iter().zip(up.as_chunks::<4>().0);
                for (o, (s, &u)) in out.as_chunks_mut::<4>().0.iter_mut().zip(rows) {
                    for i in 0..N {
                        left[i] = s[i].wrapping_add(predict(left[i], u[i], corner[i]));
                    }
                    corner = u;
                    *o = (u32::from_le_bytes(left) | opaque::<N>()).to_le_bytes();
                }
            }
        }
        _ => return None,
    }
    Some(())
}

#[inline(always)]
// Copy eight pixels and return the last one for the next Paeth step.
fn copy_above<const N: usize>(up: &[u8], out: &mut [u8]) -> [u8; 4] {
    out.copy_from_slice(up);
    if N == 3 {
        for p in out.as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
    }
    up[28..].try_into().unwrap()
}

/// Number of consecutive Paeth rows that `paeth` decodes together.
pub(super) const GROUP: usize = 4;

/// Decode four consecutive Avg rows diagonally, like `paeth`.
#[inline]
pub(super) fn avg<const N: usize>(src: &[u8], above: &[u8], out: &mut [u8]) -> bool {
    #[cfg(all(feature = "simd", target_arch = "aarch64", target_endian = "little", target_feature = "neon"))]
    return simd::avg::<_, N>(fearless_simd::Level::baseline().as_neon().unwrap(), src, above, out);
    #[cfg(all(feature = "simd", target_arch = "wasm32", target_feature = "simd128"))]
    return simd::avg::<_, N>(fearless_simd::WasmSimd128::assume_supported(), src, above, out);
    #[cfg(all(feature = "simd", target_arch = "x86_64"))]
    return fearless_simd::dispatch!(fearless_simd::Level::new(), simd => simd::avg::<_, N>(simd, src, above, out));
    #[allow(unreachable_code)]
    {
        let _ = (src, above, out);
        false
    }
}

/// Decode four consecutive Paeth rows, given with their filter bytes. Each
/// pixel depends on the one to its left, so a single row leaves most of the
/// vector units idle. Here row k runs k pixels behind the first and takes the
/// pixel above from the previous step of row k - 1.
/// Returns false if this target has no vector implementation.
#[inline]
pub(super) fn paeth<const N: usize>(src: &[u8], above: &[u8], out: &mut [u8]) -> bool {
    #[cfg(all(feature = "simd", target_arch = "aarch64", target_endian = "little", target_feature = "neon"))]
    return simd::paeth::<_, N>(fearless_simd::Level::baseline().as_neon().unwrap(), src, above, out);
    #[cfg(all(feature = "simd", target_arch = "wasm32", target_feature = "simd128"))]
    return simd::paeth::<_, N>(fearless_simd::WasmSimd128::assume_supported(), src, above, out);
    #[cfg(all(feature = "simd", target_arch = "x86_64"))]
    return fearless_simd::dispatch!(fearless_simd::Level::new(), simd => simd::paeth::<_, N>(simd, src, above, out));
    #[allow(unreachable_code)]
    {
        let _ = (src, above, out);
        false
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
mod simd {
    use super::{GROUP, opaque};
    use fearless_simd::{i16x8, prelude::*, u8x16, u16x8, u32x4};

    #[inline(always)]
    pub fn is_zero<S: Simd>(simd: S, bytes: &[u8]) -> bool {
        let (chunks, tail) = bytes.as_chunks::<16>();
        if !chunks.is_empty() {
            let mut acc = u8x16::splat(simd, 0);
            for c in chunks {
                acc |= u8x16::from_slice(simd, c);
            }
            #[cfg(target_arch = "wasm32")]
            let nonzero = core::arch::wasm32::v128_any_true(acc.into());
            #[cfg(not(target_arch = "wasm32"))]
            let nonzero = acc.reduce_max() != 0;
            if nonzero {
                return false;
            }
        }
        let (words, rest) = tail.as_chunks::<8>();
        words.iter().fold(0, |v, b| v | u64::from_le_bytes(*b)) == 0 && rest.iter().all(|&b| b == 0)
    }

    #[inline(always)]
    pub fn row<S: Simd, const N: usize>(simd: S, filter: u8, src: &[u8], above: &[u8], out: &mut [u8]) {
        match filter {
            0 => vectors::<_, N, 0>(simd, src, above, out),
            1 => vectors::<_, N, 1>(simd, src, above, out),
            2 => vectors::<_, N, 2>(simd, src, above, out),
            _ => single_paeth::<_, N>(simd, src, above, out),
        }
    }

    // None, Sub and Up, four pixels per vector.
    #[inline(always)]
    pub fn vectors<S: Simd, const N: usize, const FILTER: u8>(simd: S, src: &[u8], above: &[u8], out: &mut [u8]) {
        // Spread RGB to RGBA. An index past the end gives zero.
        let spread = u8x16::from_slice(simd, &[0, 1, 2, 255, 3, 4, 5, 255, 6, 7, 8, 255, 9, 10, 11, 255]);
        let alpha = u8x16::from_bytes(u32x4::splat(simd, opaque::<N>()).to_bytes());
        let zero = u8x16::splat(simd, 0);
        // Up dominates on map tiles. The four vectors have no carry
        // dependency. Keep all loads within the row, including RGB's last
        // 12-byte group which shares four bytes with the preceding load.
        let (src, above, out) = if FILTER == 2 {
            let n = out.len() / 64;
            let (input, src) = src.split_at(n * 16 * N);
            let (up, above) = above.split_at(n * 64);
            let (dst, out) = out.split_at_mut(n * 64);
            let last = u8x16::from_slice(simd, &[4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255, 13, 14, 15, 255]);
            for ((p, a), d) in input.chunks_exact(16 * N).zip(up.as_chunks::<64>().0).zip(dst.as_chunks_mut::<64>().0) {
                for j in 0..4 {
                    let off = (j * 4 * N).min(16 * N - 16);
                    let mut v = u8x16::from_slice(simd, &p[off..off + 16]);
                    if N == 3 {
                        v = v.swizzle_dyn_precise(if j == 3 { last } else { spread });
                    }
                    v += u8x16::from_slice(simd, &a[j * 16..j * 16 + 16]);
                    (v | alpha).store_slice(&mut d[j * 16..j * 16 + 16]);
                }
            }
            (src, above, out)
        } else {
            (src, above, out)
        };
        let mut left = zero;
        let mut step = |bytes: &[u8; 16], up: &[u8; 16], out: &mut [u8; 16]| {
            let mut v = u8x16::from_slice(simd, bytes);
            if N == 3 {
                v = v.swizzle_dyn_precise(spread);
            }
            if FILTER == 1 {
                // Prefix sums of the four pixels, then add the last one before.
                v += zero.slide::<12>(v);
                v += zero.slide::<8>(v);
                v += left;
                left = v.swizzle_dyn(last_pixel(simd));
            } else if FILTER == 2 {
                v += u8x16::from_slice(simd, up);
            }
            (v | alpha).store_slice(out);
        };
        let mut at = 0;
        let pixels = out.as_chunks_mut::<16>();
        for (o, up) in pixels.0.iter_mut().zip(above.as_chunks::<16>().0) {
            if let Some(bytes) = src[at..].first_chunk() {
                step(bytes, up, o);
            } else {
                let mut bytes = [0; 16];
                bytes[..src.len() - at].copy_from_slice(&src[at..]);
                step(&bytes, up, o);
            }
            at += 4 * N;
        }
        let n = pixels.1.len();
        if n > 0 {
            let (mut bytes, mut up, mut o) = ([0; 16], [0; 16], [0; 16]);
            bytes[..src.len() - at].copy_from_slice(&src[at..]);
            up[..n].copy_from_slice(&above[above.len() - n..]);
            step(&bytes, &up, &mut o);
            pixels.1.copy_from_slice(&o[..n]);
        }
    }

    #[inline(always)]
    fn last_pixel<S: Simd>(simd: S) -> u8x16<S> {
        u8x16::from_slice(simd, &[12, 13, 14, 15, 12, 13, 14, 15, 12, 13, 14, 15, 12, 13, 14, 15])
    }

    // Pixel `i` of a row, or zero outside it. For RGB the fourth byte is
    // arbitrary. Its lane never mixes with the others.
    #[inline(always)]
    fn load<const N: usize>(row: &[u8], i: usize) -> u32 {
        let at = i.wrapping_mul(N);
        if let Some(v) = row.get(at..at.wrapping_add(4)) {
            u32::from_le_bytes(v.try_into().unwrap())
        } else if N == 3 && at < row.len() {
            u32::from_le_bytes([row[at], row[at + 1], row[at + 2], 0])
        } else {
            0
        }
    }

    #[inline(always)]
    fn widen<S: Simd>(simd: S, pixels: [u32; 4]) -> [i16x8<S>; 2] {
        let (low, high) = u8x16::from_bytes(u32x4::from_slice(simd, &pixels).to_bytes()).widen();
        [i16x8::from_bytes(low.to_bytes()), i16x8::from_bytes(high.to_bytes())]
    }

    #[inline(always)]
    fn predict<S: Simd>(a: i16x8<S>, b: i16x8<S>, c: i16x8<S>) -> i16x8<S> {
        let middle = (c + c + c - b) - a;
        let low = a.min(b);
        let high = a.max(b);
        let best = middle.simd_ge(high).select(low, c);
        middle.simd_le(low).select(high, best)
    }

    // The high bytes are zero and stay zero.
    #[inline(always)]
    fn add_bytes<S: Simd>(a: i16x8<S>, b: i16x8<S>) -> i16x8<S> {
        i16x8::from_bytes((u8x16::from_bytes(a.to_bytes()) + u8x16::from_bytes(b.to_bytes())).to_bytes())
    }

    #[inline(always)]
    fn narrow<S: Simd>([a, b]: [i16x8<S>; 2]) -> [u32; 4] {
        let bytes = u16x8::from_bytes(a.to_bytes()).narrow(u16x8::from_bytes(b.to_bytes()));
        u32x4::from_bytes(bytes.to_bytes()).into()
    }

    // For rows that cannot form a group, process the channels of one pixel
    // together in the low four lanes of the same predictor.
    #[inline(always)]
    pub fn single_paeth<S: Simd, const N: usize>(simd: S, src: &[u8], above: &[u8], out: &mut [u8]) {
        let expand = |p| widen(simd, [p, 0, 0, 0])[0];
        let pack = |v| narrow([v, v])[0];
        let mut left = i16x8::splat(simd, 0);
        let mut corner = left;
        for ((out, src), up) in out.chunks_mut(32).zip(src.chunks(8 * N)).zip(above.chunks(32)) {
            if out.len() == 32 && is_zero(simd, src) && (pack(left) ^ pack(corner)) & !opaque::<N>() == 0 {
                left = expand(u32::from_le_bytes(super::copy_above::<N>(up, out)));
                corner = left;
                continue;
            }
            let rows = src.as_chunks::<N>().0.iter().zip(up.as_chunks::<4>().0);
            for (o, (s, &u)) in out.as_chunks_mut::<4>().0.iter_mut().zip(rows) {
                let b = expand(u32::from_le_bytes(u));
                left = add_bytes(predict(left, b, corner), expand(super::load(s)));
                corner = b;
                *o = (pack(left) | opaque::<N>()).to_le_bytes();
            }
        }
    }

    #[inline(never)]
    pub fn avg<S: Simd, const N: usize>(simd: S, src: &[u8], above: &[u8], out: &mut [u8]) -> bool {
        let stride = above.len();
        let width = stride / 4;
        let line = width * N + 1;
        let rows: [&[u8]; GROUP] = std::array::from_fn(|k| &src[k * line + 1..(k + 1) * line]);
        let zero = u16x8::splat(simd, 0);
        let mut left = [zero; 2];
        let mut step = |diff: [u32; GROUP], top: u32| {
            let (d0, d1) = u8x16::from_bytes(u32x4::from_slice(simd, &diff).to_bytes()).widen();
            let (first, _) = u8x16::from_bytes(u32x4::from_slice(simd, &[0, top, 0, 0]).to_bytes()).widen();
            let up = [first.slide::<4>(left[0]), left[0].slide::<4>(left[1])];
            for (l, (u, d)) in left.iter_mut().zip(up.into_iter().zip([d0, d1])) {
                let mean = (*l + u) >> 1;
                *l = u16x8::from_bytes(
                    (u8x16::from_bytes(mean.to_bytes()) + u8x16::from_bytes(d.to_bytes())).to_bytes(),
                );
            }
            let bytes = left[0].narrow(left[1]);
            let px: [u32; 4] = u32x4::from_bytes(bytes.to_bytes()).into();
            px.map(|p| (p | opaque::<N>()).to_le_bytes())
        };
        let mut t = 0;
        while t < width + GROUP - 1 {
            if t >= 8 && t + 8 < width {
                let diffs: [&[u8]; GROUP] = std::array::from_fn(|k| &rows[k][(t - k) * N..(t - k + 8) * N + 1]);
                let top: &[u8; 32] = above[4 * t..].first_chunk().unwrap();
                let mut chunks = out.chunks_exact_mut(stride);
                let mut dest: [&mut [u8; 32]; GROUP] =
                    std::array::from_fn(|k| chunks.next().unwrap()[(t - k) * 4..].first_chunk_mut().unwrap());
                for j in 0..8 {
                    let diff = diffs.map(|d| u32::from_le_bytes(d[j * N..j * N + 4].try_into().unwrap()));
                    let pixel = u32::from_le_bytes(top[j * 4..j * 4 + 4].try_into().unwrap());
                    for (d, p) in dest.iter_mut().zip(step(diff, pixel)) {
                        d[j * 4..j * 4 + 4].copy_from_slice(&p);
                    }
                }
            } else {
                for t in t..(t + 8).min(width + GROUP - 1) {
                    let diff = std::array::from_fn(|k| load::<N>(rows[k], t.wrapping_sub(k)));
                    for (k, pixel) in step(diff, load::<4>(above, t)).into_iter().enumerate() {
                        let x = t.wrapping_sub(k);
                        if x < width {
                            out[k * stride + 4 * x..][..4].copy_from_slice(&pixel);
                        }
                    }
                }
            }
            t += 8;
        }
        true
    }

    pub fn paeth<S: Simd, const N: usize>(simd: S, src: &[u8], above: &[u8], out: &mut [u8]) -> bool {
        let stride = above.len();
        let width = stride / 4;
        let line = width * N + 1;
        let rows: [&[u8]; GROUP] = std::array::from_fn(|k| &src[k * line + 1..(k + 1) * line]);
        // Rows 0 and 1 share the first vector, rows 2 and 3 the second.
        let zero = i16x8::splat(simd, 0);
        let mut left = [zero; 2];
        let mut corner = [zero; 2];
        // RGB leaves arbitrary bytes in the alpha lanes.
        let mask = !opaque::<N>();
        let mut t = 0;
        while t < width + GROUP - 1 {
            // The same shortcut as for a single row.
            if t % 8 == 0
                && t >= 8
                && t + 8 <= width
                && (0..GROUP).all(|k| is_zero(simd, &rows[k][(t - k) * N..(t - k + 8) * N]))
                && narrow(left).map(|p| p & mask) == narrow(corner).map(|p| p & mask)
            {
                let mut last = [0; 4];
                for k in 0..GROUP {
                    let at = 4 * (t - k);
                    if k == 0 {
                        out[at..at + 32].copy_from_slice(&above[at..at + 32]);
                        if N == 3 {
                            for p in out[at..at + 32].as_chunks_mut::<4>().0 {
                                p[3] = 255;
                            }
                        }
                    } else {
                        let from = (k - 1) * stride + at;
                        out.copy_within(from..from + 32, from + stride);
                    }
                    last[k] = u32::from_le_bytes(*out[k * stride + at + 28..].first_chunk().unwrap());
                }
                left = widen(simd, last);
                corner = left;
                t += 8;
                continue;
            }
            let mut step = |diff: [u32; GROUP], top: u32| {
                let diff = widen(simd, diff);
                let [first, _] = widen(simd, [0, top, 0, 0]);
                let up = [first.slide::<4>(left[0]), left[0].slide::<4>(left[1])];
                for i in 0..2 {
                    left[i] = add_bytes(predict(left[i], up[i], corner[i]), diff[i]);
                }
                corner = up;
                narrow(left).map(|p| (p | opaque::<N>()).to_le_bytes())
            };
            if t >= 8 && t + 8 < width {
                // Check row bounds once for eight diagonal steps. Leave
                // one byte after the block for the final four-byte RGB load.
                let diffs: [&[u8]; GROUP] = std::array::from_fn(|k| &rows[k][(t - k) * N..(t - k + 8) * N + 1]);
                let top: &[u8; 32] = above[4 * t..].first_chunk().unwrap();
                let mut chunks = out.chunks_exact_mut(stride);
                let mut dest: [&mut [u8; 32]; GROUP] =
                    std::array::from_fn(|k| chunks.next().unwrap()[(t - k) * 4..].first_chunk_mut().unwrap());
                for j in 0..8 {
                    let diff = diffs.map(|d| u32::from_le_bytes(d[j * N..j * N + 4].try_into().unwrap()));
                    let pixel = u32::from_le_bytes(top[j * 4..j * 4 + 4].try_into().unwrap());
                    for (d, p) in dest.iter_mut().zip(step(diff, pixel)) {
                        d[j * 4..j * 4 + 4].copy_from_slice(&p);
                    }
                }
            } else {
                // At the edges only some of the four rows have a pixel.
                for t in t..(t + 8).min(width + GROUP - 1) {
                    let diff = std::array::from_fn(|k| load::<N>(rows[k], t.wrapping_sub(k)));
                    for (k, pixel) in step(diff, load::<4>(above, t)).into_iter().enumerate() {
                        let x = t.wrapping_sub(k);
                        if x < width {
                            out[k * stride + 4 * x..][..4].copy_from_slice(&pixel);
                        }
                    }
                }
            }
            t += 8;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn up_matches_wrapping_add_across_vector_boundaries() {
        fn check<const N: usize>() {
            for width in 1..=65 {
                let src: Vec<_> = (0..width * N).map(|i| (i * 137 + 49) as u8).collect();
                let above: Vec<_> = (0..width * 4).map(|i| (i * 19 + 237) as u8).collect();
                let mut out = vec![0; width * 4];
                row::<N>(2, &src, &above, &mut out).unwrap();
                for x in 0..width {
                    for c in 0..4 {
                        let expected = if c < N { above[x * 4 + c].wrapping_add(src[x * N + c]) } else { 255 };
                        assert_eq!(out[x * 4 + c], expected, "N={N} width={width} x={x} c={c}");
                    }
                }
            }
        }
        check::<3>();
        check::<4>();
    }

    #[test]
    fn single_and_grouped_paeth_match_scalar() {
        fn check<const N: usize>() {
            let mut x = 5u32;
            let mut random = || {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                x >> 16
            };
            for width in (1..40).chain([255, 256, 257]) {
                for density in [0, 1, 5, 100] {
                    let mut src = vec![0; GROUP * (width * N + 1)];
                    for b in &mut src {
                        if random() % 100 < density {
                            *b = random() as u8;
                        }
                    }
                    let mut above: Vec<u8> =
                        (0..4 * width).map(|_| if density < 5 { 9 } else { random() as u8 }).collect();
                    let mut scalar: Vec<u8> =
                        above.as_chunks::<4>().0.iter().flat_map(|p| p[..N].iter().copied()).collect();
                    let mut out = vec![0; GROUP * 4 * width];
                    let grouped = paeth::<N>(&src, &above, &mut out);
                    let mut avg_out = vec![0; GROUP * 4 * width];
                    let grouped_avg = avg::<N>(&src, &above, &mut avg_out);
                    let mut avg_above = above.clone();
                    for (src, out) in src.chunks(width * N + 1).zip(avg_out.chunks(4 * width)) {
                        let mut single = vec![0; 4 * width];
                        row::<N>(3, &src[1..], &avg_above, &mut single).unwrap();
                        if grouped_avg {
                            assert_eq!(out, single, "avg {N} {width} {density}");
                        }
                        avg_above = single;
                    }
                    for (src, out) in src.chunks(width * N + 1).zip(out.chunks(4 * width)) {
                        in_place::<N>(4, &src[1..], &mut scalar).unwrap();
                        let mut single = vec![0; 4 * width];
                        row::<N>(4, &src[1..], &above, &mut single).unwrap();
                        for (got, want) in single.as_chunks::<4>().0.iter().zip(scalar.as_chunks::<N>().0) {
                            assert_eq!(&got[..N], want, "{N} {width} {density}");
                            if N == 3 {
                                assert_eq!(got[3], 255);
                            }
                        }
                        if grouped {
                            assert_eq!(out, single, "{N} {width} {density}");
                        }
                        above = single;
                    }
                }
            }
        }
        check::<3>();
        check::<4>();
    }
}
