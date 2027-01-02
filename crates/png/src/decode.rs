mod adler;
mod filter;
mod general;
mod inflate;
use crate::Error;
use adler::Adler;
use filter::GROUP;
use inflate::{Inflate, SLACK, WINDOW};

/// Decoded pixels in row-major order with straight alpha.
#[derive(Debug)]
pub struct Image<T = u8> {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<T>,
}

/// Limits for one static PNG. The input slice is owned by the caller.
#[derive(Clone, Copy, Debug)]
pub struct DecodeLimits {
    pub max_pixels: usize,
    pub max_input_bytes: usize,
    /// All chunks through IEND, including metadata and empty chunks.
    pub max_chunks: usize,
    pub max_idat_chunks: usize,
    /// Filter bytes and packed scanlines for all passes, even when streamed.
    pub max_scanline_bytes: usize,
    pub max_deflate_blocks: usize,
    /// Requested heap storage, including the returned RGBA, scratch buffers,
    /// IDAT bookkeeping and an allowance for DEFLATE tables.
    pub max_memory_bytes: usize,
}

impl Default for DecodeLimits {
    fn default() -> Self {
        Self {
            max_pixels: 2048 * 2048,
            max_input_bytes: 32 << 20,
            max_chunks: 8192,
            max_idat_chunks: 4096,
            max_scanline_bytes: 40 << 20,
            max_deflate_blocks: 8192,
            max_memory_bytes: 64 << 20,
        }
    }
}

struct Budget {
    bytes: usize,
    blocks: usize,
    scanlines: usize,
}

impl Budget {
    fn charge(&mut self, bytes: usize) -> Result<(), Error> {
        self.bytes = self.bytes.checked_sub(bytes).ok_or(Error::TooLarge)?;
        Ok(())
    }

    fn buffer<T: Default + Clone>(&mut self, len: usize) -> Result<Vec<T>, Error> {
        self.charge(len.checked_mul(size_of::<T>()).ok_or(Error::TooLarge)?)?;
        let mut buf = Vec::new();
        buf.try_reserve_exact(len)?;
        buf.resize(len, T::default());
        Ok(buf)
    }
}

const TRUNCATED: Error = Error::Decode("unexpected end of file");
const DEFLATE: Error = Error::Decode("corrupt compressed data");
const FILTER: Error = Error::Decode("unknown row filter");

struct Header {
    width: u32,
    height: u32,
    depth: u8,
    color: u8,
    interlaced: bool,
}

impl Header {
    fn parse(data: &[u8], max_pixels: usize) -> Result<Self, Error> {
        let &[w0, w1, w2, w3, h0, h1, h2, h3, depth, color, compression, filter, interlace] = data else {
            return Err(Error::Decode("wrong IHDR length"));
        };
        let (width, height) = (u32::from_be_bytes([w0, w1, w2, w3]), u32::from_be_bytes([h0, h1, h2, h3]));
        if !(1..=i32::MAX as u32).contains(&width) || !(1..=i32::MAX as u32).contains(&height) {
            return Err(Error::Dimensions);
        }
        match (color, depth) {
            (0, 1 | 2 | 4 | 8 | 16) | (3, 1 | 2 | 4 | 8) | (2 | 4 | 6, 8 | 16) => {}
            _ => return Err(Error::Decode("invalid color type or bit depth")),
        }
        if compression != 0 || filter != 0 || interlace > 1 {
            return Err(Error::Decode("unknown compression, filter or interlace method"));
        }
        // No format takes more than eight bytes per pixel.
        (width as usize)
            .checked_mul(height as usize)
            .filter(|&n| n <= max_pixels && n <= isize::MAX as usize / 8)
            .ok_or(Error::TooLarge)?;
        Ok(Self { width, height, depth, color, interlaced: interlace == 1 })
    }

    // The color of each sample value, for palettes and for grayscale up to
    // eight bits. `key` is the transparent gray level.
    fn grays(&self, key: Option<u8>) -> [[u8; 4]; 256] {
        let max = (1u16 << self.depth) - 1;
        std::array::from_fn(|i| {
            let v = (i as u16 & max) as u8;
            let gray = v * (255 / max) as u8;
            [gray, gray, gray, if key.is_some_and(|k| k & max as u8 == v) { 0 } else { 255 }]
        })
    }
}

/// Decode a static PNG, expanding palettes and stripping 16-bit samples to
/// their high bytes. No gamma correction or color conversion is applied.
///
/// Uses the default [`DecodeLimits`] with the supplied pixel limit.
/// Like most decoders, this ignores damaged ancillary chunks, and accepts
/// missing or surplus compressed data behind the last pixel.
pub fn decode_rgba8(bytes: &[u8], max_pixels: usize) -> Result<Image, Error> {
    decode_rgba8_with_limits(bytes, DecodeLimits { max_pixels, ..Default::default() })
}

/// Decode with explicit resource limits. A limit violation returns [`Error::TooLarge`].
pub fn decode_rgba8_with_limits(bytes: &[u8], limits: DecodeLimits) -> Result<Image, Error> {
    let Image { width, height, rgba } = decode_pixels(bytes, limits)?;
    Ok(Image { width, height, rgba: rgba.into_flattened() })
}

/// Decode directly into four-byte pixels so a texture can take ownership
/// of the output allocation. The limits are the same as for [`decode_rgba8_with_limits`].
pub fn decode_pixels(bytes: &[u8], limits: DecodeLimits) -> Result<Image<[u8; 4]>, Error> {
    if bytes.len() > limits.max_input_bytes {
        return Err(Error::TooLarge);
    }
    let mut rest = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n").ok_or(Error::Decode("not a PNG file"))?;
    let mut budget = Budget {
        bytes: limits.max_memory_bytes,
        blocks: limits.max_deflate_blocks,
        scanlines: limits.max_scanline_bytes,
    };
    budget.charge(inflate::TABLE_BYTES)?;
    let mut header: Option<Header> = None;
    let mut palette: Option<([[u8; 4]; 256], usize)> = None;
    let mut transparent: Option<&[u8]> = None;
    let mut parts: Vec<&[u8]> = Vec::new();
    let mut ended_data = false;
    let mut chunks_left = limits.max_chunks;
    loop {
        chunks_left = chunks_left.checked_sub(1).ok_or(Error::TooLarge)?;
        let (len, tail) = rest.split_first_chunk::<4>().ok_or(TRUNCATED)?;
        let len = (u32::from_be_bytes(*len) as usize).checked_add(4).ok_or(TRUNCATED)?;
        let (chunk, tail) = tail.split_at_checked(len).ok_or(TRUNCATED)?;
        let (crc, tail) = tail.split_first_chunk::<4>().ok_or(TRUNCATED)?;
        rest = tail;
        let (kind, data) = chunk.split_first_chunk::<4>().ok_or(TRUNCATED)?;
        ended_data |= !parts.is_empty() && kind != b"IDAT";
        // The first letter of a critical chunk is uppercase.
        let critical = kind[0] & 32 == 0;
        let intact = crate::crc32(chunk) == u32::from_be_bytes(*crc);
        if critical && !intact {
            return Err(Error::Decode("chunk checksum mismatch"));
        }
        let Some(h) = &header else {
            if kind != b"IHDR" {
                return Err(Error::Decode("the first chunk is not IHDR"));
            }
            header = Some(Header::parse(data, limits.max_pixels)?);
            continue;
        };
        match kind {
            // A suggested palette for the other color types.
            b"PLTE" if h.color == 3 && parts.is_empty() => {
                if palette.is_some() || data.is_empty() || data.len() > 768 || data.len() % 3 != 0 {
                    return Err(Error::Decode("invalid or repeated palette"));
                }
                let mut table = [[0, 0, 0, 255]; 256];
                for (entry, c) in table.iter_mut().zip(data.as_chunks::<3>().0) {
                    entry[..3].copy_from_slice(c);
                }
                palette = Some((table, data.len() / 3));
            }
            b"PLTE" => {}
            b"IDAT" if ended_data => return Err(Error::Decode("IDAT chunks are not consecutive")),
            b"IDAT" => {
                if parts.len() >= limits.max_idat_chunks {
                    return Err(Error::TooLarge);
                }
                if parts.len() == parts.capacity() {
                    let extra = parts.len().max(1).min(limits.max_idat_chunks - parts.len());
                    budget.charge(extra.checked_mul(size_of::<&[u8]>()).ok_or(Error::TooLarge)?)?;
                    parts.try_reserve_exact(extra)?;
                }
                parts.push(data);
            }
            b"IEND" => break,
            _ if critical => return Err(Error::Decode("unknown critical chunk")),
            _ if !intact || !parts.is_empty() => {}
            b"acTL" if data.len() == 8 => return Err(Error::Animated),
            b"tRNS" if transparent.is_none() => {
                let valid = match h.color {
                    0 => data.len() >= 2,
                    2 => data.len() >= 6,
                    3 => palette.is_some_and(|(_, n)| data.len() <= n),
                    _ => false,
                };
                transparent = valid.then_some(data);
            }
            _ => {}
        }
    }
    let header = header.ok_or(TRUNCATED)?;
    let mut joined = Vec::new();
    let stream = match parts[..] {
        [] => return Err(Error::Decode("no image data")),
        [one] => one,
        _ => {
            // Disjoint slices of the input, so their sum fits in usize.
            let len = parts.iter().map(|part| part.len()).sum();
            budget.charge(len)?;
            joined.try_reserve_exact(len)?;
            for part in parts {
                joined.extend_from_slice(part);
            }
            &joined
        }
    };
    let table = match header.color {
        3 => {
            let (mut table, _) = palette.ok_or(Error::Decode("missing palette"))?;
            for (entry, &a) in table.iter_mut().zip(transparent.unwrap_or_default()) {
                entry[3] = a;
            }
            Some(table)
        }
        0 if header.depth < 8 || header.depth == 8 && transparent.is_some() => {
            Some(header.grays(transparent.map(|t| t[1])))
        }
        _ => None,
    };
    let (w, h) = (header.width as usize, header.height as usize);
    let mut pixels = budget.buffer::<[u8; 4]>(w * h)?;
    let rgba = pixels.as_flattened_mut();
    if header.interlaced || header.depth != 8 {
        general::read(&header, stream, table.as_ref(), transparent, rgba, &mut budget)?;
    } else {
        let mut rows = Rows { rgba, w, zero: budget.buffer(w * 4)?, line: Vec::new(), palette: table };
        match header.color {
            0 if table.is_none() => rows.read::<1, false>(stream, h, &mut budget)?,
            0 | 3 => rows.read::<1, true>(stream, h, &mut budget)?,
            2 => rows.read::<3, false>(stream, h, &mut budget)?,
            4 => rows.read::<2, false>(stream, h, &mut budget)?,
            _ => rows.read::<4, false>(stream, h, &mut budget)?,
        }
    }
    if let (2, 8, Some(&[_, r, _, g, _, b, ..])) = (header.color, header.depth, transparent) {
        for p in &mut pixels {
            if p[..3] == [r, g, b] {
                p[3] = 0;
            }
        }
    }
    Ok(Image { width: header.width, height: header.height, rgba: pixels })
}

// The DEFLATE data inside a zlib stream.
fn body(stream: &[u8]) -> Result<&[u8], Error> {
    match stream {
        // CM = 8, a window of at most 32 KiB, no preset dictionary.
        [cmf, flags, body @ ..]
            if cmf & 15 == 8
                && cmf >> 4 <= 7
                && flags & 32 == 0
                && (*cmf as u32 * 256 + *flags as u32).is_multiple_of(31) =>
        {
            Ok(body)
        }
        _ => Err(Error::Decode("invalid zlib header")),
    }
}

// Compare the checksum once every pixel has been inflated. As in libpng, an
// image is complete even if the stream is cut off here, goes wrong or holds
// more data. There is nothing to compare then.
fn verify(mut inflate: Inflate, buf: &mut [u8], pos: usize, adler: &Adler) -> Result<(), Error> {
    // Only empty blocks or an end code may follow the last byte.
    if !inflate.done() {
        match inflate.run(buf, pos, pos + 1) {
            Err(Error::TooLarge) => return Err(Error::TooLarge),
            Ok(end) if end == pos && inflate.done() => {}
            _ => return Ok(()),
        }
    }
    match inflate.rest().and_then(|rest| rest.first_chunk::<4>()) {
        Some(sum) if u32::from_be_bytes(*sum) != adler.finish() => Err(Error::Decode("image checksum mismatch")),
        _ => Ok(()),
    }
}

// Bytes to inflate before reversing the filters while they are in cache.
const STEP: usize = 1 << 16;

struct Rows<'a> {
    rgba: &'a mut [u8],
    w: usize,
    // Zeros above the first row.
    zero: Vec<u8>,
    // The previous row of samples when the output does not contain them.
    line: Vec<u8>,
    palette: Option<[[u8; 4]; 256]>,
}

impl Rows<'_> {
    fn read<const N: usize, const PALETTE: bool>(
        &mut self,
        stream: &[u8],
        h: usize,
        budget: &mut Budget,
    ) -> Result<(), Error> {
        let row = self.w * N + 1;
        let total = row.checked_mul(h).ok_or(Error::TooLarge)?;
        if total > budget.scanlines {
            return Err(Error::TooLarge);
        }
        self.line = budget.buffer(if N < 3 { row - 1 } else { 0 })?;
        let size = total.min(GROUP.saturating_mul(row).saturating_add(WINDOW + STEP));
        // One more byte lets the final call look for the end code.
        let mut buf = budget.buffer(size + 1 + SLACK)?;
        let mut inflate = Inflate::new(body(stream)?, budget.blocks);
        let mut adler = Adler::new();
        // Rows before `read` are finished, bytes before `pos` are inflated,
        // and `before` bytes have left the buffer.
        let (mut read, mut pos, mut before, mut y) = (0, 0, 0, 0);
        loop {
            let limit = size.min(total - before);
            let end = inflate.run(&mut buf, pos, limit)?;
            let excess = before + end > total;
            let end = end.min(total - before);
            adler.update(&buf[pos..end]);
            pos = end;
            let last = before + pos == total;
            let ready = (pos - read) / row;
            let used = self.rows::<N, PALETTE>(&buf[read..read + ready * row], y, last).ok_or(FILTER)?;
            y += used;
            read += used * row;
            if excess {
                return Ok(());
            }
            if last {
                break;
            }
            if inflate.done() {
                return Err(Error::Decode("not enough image data"));
            }
            // Keep the window and the unfinished rows.
            let keep = read.min(pos.saturating_sub(WINDOW));
            buf.copy_within(keep..pos, 0);
            before += keep;
            read -= keep;
            pos -= keep;
        }
        verify(inflate, &mut buf, pos.min(WINDOW), &adler)
    }

    // Decode complete rows starting at row `y`. Returns how many were used.
    // Unless they are the last ones, a few may be left to join a group.
    fn rows<const N: usize, const PALETTE: bool>(&mut self, bytes: &[u8], y: usize, last: bool) -> Option<usize> {
        let line = self.w * N + 1;
        let stride = self.w * 4;
        let count = bytes.len() / line;
        let mut i = 0;
        while i < count {
            let src = &bytes[i * line..];
            let (done, out) = self.rgba.split_at_mut((y + i) * stride);
            let above = if done.is_empty() { &self.zero[..] } else { &done[done.len() - stride..] };
            if N < 3 {
                filter::in_place::<N>(src[0], &src[1..line], &mut self.line)?;
                let pixels = self.line.as_chunks::<N>().0.iter().zip(out.as_chunks_mut::<4>().0);
                if PALETTE {
                    // Out-of-range indices are opaque black.
                    let palette = self.palette.as_ref()?;
                    for (p, o) in pixels {
                        *o = palette[p[0] as usize];
                    }
                } else {
                    for (p, o) in pixels {
                        *o = [p[0], p[0], p[0], if N == 1 { 255 } else { p[1] }];
                    }
                }
                i += 1;
                continue;
            }
            if src[0] == 4 || src[0] == 3 {
                let kind = src[0];
                let group = (0..GROUP.min(count - i)).take_while(|k| src[k * line] == kind).count();
                if group == GROUP {
                    let ok = if kind == 4 {
                        filter::paeth::<N>(&src[..GROUP * line], above, &mut out[..GROUP * stride])
                    } else {
                        filter::avg::<N>(&src[..GROUP * line], above, &mut out[..GROUP * stride])
                    };
                    if ok {
                        i += GROUP;
                        continue;
                    }
                }
                if group < GROUP && i + group == count && !last {
                    break;
                }
            }
            // A zero Up row repeats the previous row. For RGB this saves
            // expanding every pixel to RGBA. The first row still needs alpha.
            if N == 3 && src[0] == 2 && !done.is_empty() && src[1..line].chunks(128).all(filter::is_zero) {
                out[..stride].copy_from_slice(above);
            } else {
                filter::row::<N>(src[0], &src[1..line], above, &mut out[..stride])?;
            }
            i += 1;
        }
        Some(i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use png::{BitDepth, ColorType, Compression, Filter};

    // The png crate's result, or None if it reports an error.
    fn reference(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
        let mut d = png::Decoder::new(std::io::Cursor::new(bytes));
        d.set_transformations(png::Transformations::normalize_to_color8());
        d.ignore_checksums(false);
        let mut r = d.read_info().ok()?;
        let mut out = vec![0; r.output_buffer_size()?];
        let frame = r.next_frame(&mut out).ok()?;
        r.finish().ok()?;
        use png::ColorType::*;
        let rgba = match frame.color_type {
            Rgba => out,
            Rgb => out.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect(),
            GrayscaleAlpha => out.as_chunks::<2>().0.iter().flat_map(|&[v, a]| [v, v, v, a]).collect(),
            Grayscale => out.iter().flat_map(|&v| [v, v, v, 255]).collect(),
            Indexed => unreachable!(),
        };
        Some((frame.width, frame.height, rgba))
    }

    fn decode(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
        decode_rgba8(bytes, 1 << 20).ok().map(|i| (i.width, i.height, i.rgba))
    }

    fn next(x: &mut u32) -> u32 {
        *x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        *x >> 12
    }

    fn encode(w: u32, h: u32, color: ColorType, filter: Filter, level: Compression, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(color);
        e.set_depth(BitDepth::Eight);
        e.set_compression(level);
        e.set_filter(filter);
        if color == ColorType::Indexed {
            e.set_palette((0..=255).flat_map(|i| [i, i ^ 85, 255 - i]).collect::<Vec<u8>>());
            e.set_trns((0..100).collect::<Vec<u8>>());
        }
        e.write_header().unwrap().write_image_data(data).unwrap();
        out
    }

    // Images with flat areas, noise and every filter. `f` also gets a seed.
    fn images(mut f: impl FnMut(&[u8], u32)) {
        let mut x = 99;
        for color in
            [ColorType::Grayscale, ColorType::Rgb, ColorType::Indexed, ColorType::GrayscaleAlpha, ColorType::Rgba]
        {
            for filter in [Filter::NoFilter, Filter::Sub, Filter::Up, Filter::Avg, Filter::Paeth, Filter::Adaptive] {
                for level in [Compression::NoCompression, Compression::Fast, Compression::Balanced] {
                    for (w, h) in [(1, 1), (5, 3), (17, 11), (64, 21), (333, 90)] {
                        let n = color.samples();
                        let mut data = vec![0u8; w * h * n];
                        for i in 0..data.len() {
                            let r = next(&mut x);
                            data[i] = match r % 64 {
                                0 => (r >> 8) as u8,
                                1..20 if i >= n => data[i - n],
                                _ if i >= w * n => data[i - w * n],
                                _ => 7,
                            };
                        }
                        f(&encode(w as u32, h as u32, color, filter, level, &data), next(&mut x));
                    }
                }
            }
        }
    }

    fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = crc32fast::hash(&out[4..]);
        out.extend_from_slice(&crc.to_be_bytes());
        out
    }

    fn file(chunks: &[Vec<u8>]) -> Vec<u8> {
        [b"\x89PNG\r\n\x1a\n".to_vec(), chunks.concat()].concat()
    }

    fn ihdr(w: u32, h: u32, depth: u8, color: u8, interlace: u8) -> Vec<u8> {
        chunk(b"IHDR", &[&w.to_be_bytes()[..], &h.to_be_bytes(), &[depth, color, 0, 0, interlace]].concat())
    }

    // A zlib stream of stored blocks.
    fn stored(raw: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78, 1];
        for part in raw.chunks(65535) {
            let n = part.len() as u16;
            out.push(0);
            out.extend_from_slice(&[n.to_le_bytes(), (!n).to_le_bytes()].concat());
            out.extend_from_slice(part);
        }
        out.extend_from_slice(&[1, 0, 0, 255, 255]);
        let mut adler = Adler::new();
        adler.update(raw);
        out.extend_from_slice(&adler.finish().to_be_bytes());
        out
    }

    proptest::proptest! {
        // Exercise both row paths, chunk splitting and exact budget boundaries
        // with independently generated stored blocks.
        #[test]
        fn proptests_png_work_limits(
            width in 1usize..=65,
            height in 1usize..=33,
            interlaced in proptest::bool::ANY,
            depth in proptest::sample::select(vec![8u8, 16]),
            split in 0usize..16384,
            metadata in 0usize..16,
            mut seed in proptest::prelude::any::<u32>(),
        ) {
            let raw = rows(width, height, 4 * depth as usize, interlaced, &mut seed);
            let stream = stored(&raw);
            let i = split.min(stream.len());
            let mut chunks = vec![ihdr(width as u32, height as u32, depth, 6, interlaced as u8)];
            chunks.extend((0..metadata).map(|_| chunk(b"tEXt", b"k\0v")));
            chunks.extend([chunk(b"IDAT", &stream[..i]), chunk(b"IDAT", &stream[i..]), chunk(b"IEND", &[])]);
            let png = file(&chunks);
            let limits = DecodeLimits {
                max_chunks: chunks.len(),
                max_scanline_bytes: raw.len(),
                ..Default::default()
            };
            let decoded = decode_pixels(&png, limits).unwrap();
            proptest::prop_assert_eq!(decoded.rgba.len(), width * height);
            for lower in [
                DecodeLimits { max_chunks: chunks.len() - 1, ..limits },
                DecodeLimits { max_scanline_bytes: raw.len() - 1, ..limits },
            ] {
                proptest::prop_assert!(matches!(decode_pixels(&png, lower), Err(Error::TooLarge)));
            }
        }
    }

    // Filtered random rows. Few distinct values make transparent colors hit.
    fn rows(w: usize, h: usize, bits: usize, interlaced: bool, x: &mut u32) -> Vec<u8> {
        let mut out = Vec::new();
        let passes = [(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)];
        for &(x0, y0, dx, dy) in if interlaced { &passes[..] } else { &[(0, 0, 1, 1)] } {
            let columns = (x0..w).step_by(dx).count();
            for _ in (y0..h).step_by(dy).filter(|_| columns > 0) {
                out.push((next(x) % 8).saturating_sub(3) as u8);
                out.extend(
                    (0..(columns * bits).div_ceil(8)).map(|_| [0, 0, 1, 255, next(x) as u8][next(x) as usize % 5]),
                );
            }
        }
        out
    }

    #[test]
    fn matches_the_png_crate() {
        images(|bytes, _| {
            let image = decode(bytes);
            assert!(image.is_some());
            assert!(image == reference(bytes));
        });
    }

    #[test]
    fn every_format_matches_the_png_crate() {
        let mut x = 7;
        for (color, channels, depths) in
            [(0, 1, &[1, 2, 4, 8, 16][..]), (2, 3, &[8, 16]), (3, 1, &[1, 2, 4, 8]), (4, 2, &[8, 16]), (6, 4, &[8, 16])]
        {
            for &depth in depths {
                for interlace in [0, 1] {
                    for (w, h) in (1..=9).flat_map(|w| (1..=9).map(move |h| (w, h))).chain([(33, 17), (130, 70)]) {
                        let raw = rows(w, h, channels * depth as usize, interlace == 1, &mut x);
                        let palette: Vec<u8> = (0..3 << depth.min(8)).map(|_| next(&mut x) as u8).collect();
                        // A color of the image. The png crate does not mask
                        // the unused high bits.
                        let key: Vec<u8> = (0..channels)
                            .flat_map(|_| {
                                let v = [0, 1, 255, 256, 65535][next(&mut x) as usize % 5];
                                ((v & ((1u32 << depth) - 1)) as u16).to_be_bytes()
                            })
                            .collect();
                        let trns = match color {
                            0 | 2 => key,
                            _ => palette[..palette.len() / 3 / 2].to_vec(),
                        };
                        for transparent in [false, true] {
                            let mut chunks = vec![ihdr(w as u32, h as u32, depth, color, interlace)];
                            if color == 3 {
                                chunks.push(chunk(b"PLTE", &palette));
                            }
                            if transparent {
                                chunks.push(chunk(b"tRNS", &trns));
                            }
                            chunks.push(chunk(b"IDAT", &stored(&raw)));
                            chunks.push(chunk(b"IEND", &[]));
                            let bytes = file(&chunks);
                            let image = decode(&bytes);
                            assert!(image.is_some(), "{color} {depth} {interlace} {w}x{h}");
                            assert!(image == reference(&bytes), "{color} {depth} {interlace} {w}x{h} {transparent}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn rgb_up_checks_the_last_byte_and_preserves_opaque_alpha() {
        for w in [1, 2, 7, 8, 42, 43, 85, 86, 129] {
            let row = 1 + 3 * w;
            let mut raw = vec![0; 3 * row];
            for line in raw.chunks_mut(row) {
                line[0] = 2;
            }
            // The first row is black, the next changes only the last blue
            // sample, and the third repeats the second.
            raw[2 * row - 1] = 17;
            let bytes = file(&[ihdr(w as u32, 3, 8, 2, 0), chunk(b"IDAT", &stored(&raw)), chunk(b"IEND", &[])]);
            let mut expected = [0, 0, 0, 255].repeat(3 * w);
            expected[8 * w - 2] = 17;
            expected[12 * w - 2] = 17;
            assert_eq!(decode(&bytes).unwrap().2, expected);
        }
    }

    #[test]
    fn transparent_levels_ignore_unused_high_bits() {
        for (depth, key) in [(1, [0xff, 0xfd]), (2, [0, 0xfd]), (8, [7, 1])] {
            let trns = chunk(b"tRNS", &key);
            let data = chunk(b"IDAT", &stored(&[0, 1 << (8 - depth)]));
            let bytes = file(&[ihdr(1, 1, depth, 0, 0), trns, data, chunk(b"IEND", &[])]);
            assert_eq!(decode(&bytes).unwrap().2[3], 0);
        }
    }

    #[test]
    fn damaged_streams_are_treated_alike() {
        // Restore the chunk checksum so that the damage reaches the decoder.
        let (mut lenient, mut total) = (0, 0);
        let mut check = |bytes: &[u8], seed: u32| {
            let mut x = seed;
            let start = bytes.windows(4).position(|w| w == b"IDAT").unwrap() - 4;
            let len = u32::from_be_bytes(bytes[start..start + 4].try_into().unwrap()) as usize;
            for _ in 0..8 {
                let mut bad = bytes.to_vec();
                for _ in 0..1 + next(&mut x) % 3 {
                    let at = start + 8 + next(&mut x) as usize % len.min(1 << (next(&mut x) % 16));
                    bad[at] ^= 1 << (next(&mut x) % 8);
                }
                let crc = crc32fast::hash(&bad[start + 4..start + 8 + len]);
                bad[start + 8 + len..start + 12 + len].copy_from_slice(&crc.to_be_bytes());
                let image = decode(&bad);
                total += 1;
                match reference(&bad) {
                    Some(r) => assert!(image == Some(r), "{:?}", decode_rgba8(&bad, 1 << 20).err()),
                    // The png crate may reject damage behind the last pixel.
                    None => lenient += image.is_some() as u32,
                }
                let cut = next(&mut x) as usize % bytes.len();
                assert!(decode_rgba8(&bytes[..cut], 1 << 20).is_err());
            }
        };
        images(&mut check);
        let mut x = 3;
        for (depth, color, bits) in [(4, 0, 4), (16, 6, 64), (8, 2, 24)] {
            for _ in 0..50 {
                let raw = rows(21, 13, bits, true, &mut x);
                let bytes = file(&[ihdr(21, 13, depth, color, 1), chunk(b"IDAT", &stored(&raw)), chunk(b"IEND", &[])]);
                check(&bytes, next(&mut x));
            }
        }
        assert!(lenient * 100 < total, "{lenient} of {total}");
    }

    #[test]
    fn resource_limits_include_split_data_and_scratch() {
        for (depth, interlace, line, scratch) in [(8, 0, 4, 4), (16, 1, 8, 12)] {
            let data = stored(&vec![0; line + 1]);
            let bytes = file(&[
                ihdr(1, 1, depth, 6, interlace),
                chunk(b"IDAT", &data[..2]),
                chunk(b"IDAT", &[]),
                chunk(b"IDAT", &data[2..]),
                chunk(b"IEND", &[]),
            ]);
            // Three IDAT slices, a joined stream, RGBA, row scratch and the
            // inflater's input to the filters (including the filter byte).
            let memory = inflate::TABLE_BYTES + 3 * size_of::<&[u8]>() + data.len() + 4 + scratch + line + 2 + SLACK;
            let limits = DecodeLimits {
                max_pixels: 1,
                max_input_bytes: bytes.len(),
                max_chunks: 5,
                max_idat_chunks: 3,
                max_scanline_bytes: line + 1,
                max_memory_bytes: memory,
                max_deflate_blocks: 2,
            };
            assert_eq!(decode_rgba8_with_limits(&bytes, limits).unwrap().rgba, [0; 4]);
            for lower in [
                DecodeLimits { max_pixels: 0, ..limits },
                DecodeLimits { max_input_bytes: bytes.len() - 1, ..limits },
                DecodeLimits { max_chunks: 4, ..limits },
                DecodeLimits { max_scanline_bytes: line, ..limits },
                DecodeLimits { max_idat_chunks: 2, ..limits },
                DecodeLimits { max_memory_bytes: memory - 1, ..limits },
                DecodeLimits { max_deflate_blocks: 1, ..limits },
                DecodeLimits { max_deflate_blocks: 0, ..limits },
            ] {
                std::assert_matches!(decode_rgba8_with_limits(&bytes, lower), Err(Error::TooLarge), "{lower:?}");
            }
        }
    }

    #[test]
    fn pixel_limit_alone_cannot_disable_the_heap_limit() {
        let bytes = file(&[ihdr(65536, 65536, 8, 6, 0), chunk(b"IDAT", &[]), chunk(b"IEND", &[])]);
        std::assert_matches!(decode_rgba8(&bytes, usize::MAX), Err(Error::TooLarge));
    }

    #[test]
    fn unusual_chunks_are_treated_alike() {
        let raw = [0, 0b01_00_11_10, 2, 0b11_01_00_01];
        let data = stored(&raw);
        let bad_crc = |kind: &[u8; 4], data: &[u8]| {
            let mut c = chunk(kind, data);
            *c.last_mut().unwrap() ^= 1;
            c
        };
        let extra = stored(&[&raw[..], &[9; 700]].concat());
        let cut = data.len() - 4;
        let mut wrong = data.clone();
        wrong[cut] ^= 1;
        let palette: Vec<u8> = (10..22).collect();
        let plte = || chunk(b"PLTE", &palette);
        let idat = || chunk(b"IDAT", &data);
        for depth_interlace in [(2, 0), (2, 1)] {
            for color in [0, 3] {
                for (name, valid, chunks) in [
                    ("plain", true, vec![plte(), idat()]),
                    (
                        "split",
                        true,
                        vec![plte(), chunk(b"IDAT", &data[..5]), chunk(b"IDAT", &[]), chunk(b"IDAT", &data[5..])],
                    ),
                    (
                        "interrupted",
                        false,
                        vec![plte(), chunk(b"IDAT", &data[..5]), chunk(b"tEXt", b"a\0b"), chunk(b"IDAT", &data[5..])],
                    ),
                    ("long tRNS", true, vec![plte(), chunk(b"tRNS", &[1, 2, 3, 4, 5]), idat()]),
                    ("short tRNS", true, vec![plte(), chunk(b"tRNS", &[1]), idat()]),
                    ("two tRNS", true, vec![plte(), chunk(b"tRNS", &[0, 2]), chunk(b"tRNS", &[0, 1]), idat()]),
                    ("early tRNS", true, vec![chunk(b"tRNS", &[0, 2]), plte(), idat()]),
                    ("late tRNS", true, vec![plte(), idat(), chunk(b"tRNS", &[0, 2])]),
                    ("damaged tRNS", true, vec![plte(), bad_crc(b"tRNS", &[0, 2]), idat()]),
                    ("damaged text", true, vec![plte(), bad_crc(b"tEXt", b"a\0b"), idat()]),
                    ("damaged IDAT", false, vec![plte(), bad_crc(b"IDAT", &data)]),
                    ("damaged PLTE", false, vec![bad_crc(b"PLTE", &palette), idat()]),
                    ("two PLTE", color == 0, vec![plte(), plte(), idat()]),
                    ("no PLTE", color == 0, vec![idat()]),
                    ("late PLTE", color == 0, vec![idat(), plte()]),
                    ("no IDAT", false, vec![plte()]),
                    ("unknown", true, vec![plte(), chunk(b"abCd", &[1]), idat()]),
                    ("unknown critical", false, vec![plte(), chunk(b"ABCD", &[1]), idat()]),
                    ("two IHDR", false, vec![ihdr(4, 2, 2, color, 0), plte(), idat()]),
                    ("extra data", true, vec![plte(), chunk(b"IDAT", &extra)]),
                    ("no checksum", true, vec![plte(), chunk(b"IDAT", &data[..cut])]),
                    ("wrong checksum", false, vec![plte(), chunk(b"IDAT", &wrong)]),
                    ("bytes after the stream", true, vec![plte(), chunk(b"IDAT", &[&data[..], &[5; 40]].concat())]),
                    ("short data", false, vec![plte(), chunk(b"IDAT", &stored(&raw[..3]))]),
                    ("short acTL", true, vec![chunk(b"acTL", &[0; 4]), plte(), idat()]),
                    ("late acTL", true, vec![plte(), idat(), chunk(b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0])]),
                ] {
                    let (depth, interlace) = depth_interlace;
                    // One column keeps the rows the same length with Adam7.
                    let (w, h) = if interlace == 1 { (1, 2) } else { (4, 2) };
                    let bytes =
                        file(&[vec![ihdr(w, h, depth, color, interlace)], chunks, vec![chunk(b"IEND", &[])]].concat());
                    let image = decode(&bytes);
                    assert_eq!(image.is_some(), valid, "{name}, color {color}: {:?}", decode_rgba8(&bytes, 8).err());
                    // The png crate accepts a missing checksum at some sizes only, and
                    // checks palettes that it does not use.
                    let r = reference(&bytes);
                    assert!(
                        image == r || ["no checksum", "two PLTE"].contains(&name) && r.is_none(),
                        "{name}, color {color}"
                    );
                }
            }
        }
    }
}
