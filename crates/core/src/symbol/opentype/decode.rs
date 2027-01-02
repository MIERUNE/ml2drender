//! Only accept individual sfnt faces. Check the lengths used for allocations
//! before handing WOFF2 input to the decoder.
use std::io::Read;

fn u32be(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize)
}

fn base128(data: &mut &[u8]) -> Option<usize> {
    // WOFF2 UIntBase128 is a minimally encoded u32 on every target.
    let mut n = 0u32;
    for i in 0..5 {
        let b = *data.split_off_first()?;
        if i == 0 && b == 0x80 {
            return None;
        }
        n = n.checked_mul(128)?.checked_add(u32::from(b & 0x7f))?;
        if b & 0x80 == 0 {
            return Some(n as usize);
        }
    }
    None
}

/// The parsed WOFF2 header and table directory.
struct Directory {
    flavor: [u8; 4],
    /// The whole file length declared in the header.
    length: usize,
    /// Tables in stream order with their stored length.
    entries: Vec<([u8; 4], usize)>,
    /// Decoded sfnt size.
    size: usize,
    /// Decompressed stream size.
    source: usize,
    any_transformed: bool,
    /// Offset and length of the compressed stream.
    stream: (usize, usize),
}

/// The longest directory: 128 tables of a flag, a custom tag and two
/// five-byte UIntBase128 lengths.
const MAX_HEAD: usize = 48 + 128 * 15;

/// Parse the header and directory from a prefix of the file. `None` means
/// the prefix is invalid, or too short to hold the directory.
fn directory(input: &[u8], limit: usize) -> Option<Directory> {
    let mut tables = input.get(48..)?;
    let count = u16::from_be_bytes([input[12], input[13]]) as usize;
    let size = u32be(input, 16)?;
    if !matches!(&input[4..8], b"OTTO" | b"\0\x01\0\0")
        || !(1..=128).contains(&count)
        || size > limit
        || size < 12 + 16 * count
    {
        return None;
    }
    let mut source = 0usize;
    let mut decoded = 12 + 16 * count;
    let mut entries = Vec::with_capacity(count);
    let mut any_transformed = false;
    for _ in 0..count {
        let flags = *tables.split_off_first()?;
        let tag: [u8; 4] = match flags & 63 {
            63 => tables.split_off(..4)?.try_into().ok()?,
            known => *KNOWN_TAGS[usize::from(known)],
        };
        let glyf_or_loca = matches!(&tag, b"glyf" | b"loca");
        let len = base128(&mut tables)?;
        decoded = decoded.checked_add(len.checked_add(3)? & !3)?;
        let transformed = if glyf_or_loca { flags >> 6 != 3 } else { flags >> 6 != 0 };
        let stored = if transformed { base128(&mut tables)? } else { len };
        any_transformed |= transformed;
        entries.push((tag, stored));
        source = source.checked_add(stored)?;
        if source > limit || decoded > limit {
            return None;
        }
    }
    if decoded != size {
        return None;
    }
    Some(Directory {
        flavor: input[4..8].try_into().ok()?,
        length: u32be(input, 8)?,
        entries,
        size,
        source,
        any_transformed,
        stream: (input.len() - tables.len(), u32be(input, 20)?),
    })
}

/// A font file delivered in parts. Untransformed WOFF2 tables, which include
/// every CFF font, decompress straight into the final sfnt, so the whole file
/// never needs to be held. Other formats are collected and decoded at the end.
pub(super) struct Stream {
    limit: usize,
    received: usize,
    state: State,
}

enum State {
    /// The first bytes, until the WOFF2 directory can be parsed.
    Head(Vec<u8>),
    Direct {
        directory: Directory,
        writer: Box<brotli_decompressor::DecompressorWriter<Assembler>>,
    },
    Whole(Vec<u8>),
    Failed,
}

impl Stream {
    pub fn new(limit: usize) -> Self {
        Self { limit, received: 0, state: State::Head(Vec::new()) }
    }

    pub fn push(&mut self, part: &[u8]) {
        let start = self.received;
        self.received = self.received.saturating_add(part.len());
        if self.received > super::MAX_FONT_BYTES {
            self.state = State::Failed;
            return;
        }
        let State::Head(head) = &mut self.state else { return self.feed(start, part) };
        let take = part.len().min(MAX_HEAD - head.len());
        head.extend_from_slice(&part[..take]);
        if head.len() == MAX_HEAD {
            self.leave_head();
            self.feed(start + take, &part[take..]);
        }
    }

    /// Choose a decoding path once the directory fits or the input ends.
    fn leave_head(&mut self) {
        let State::Head(head) = std::mem::replace(&mut self.state, State::Failed) else { return };
        if !head.starts_with(b"wOF2") {
            self.state = State::Whole(head);
            return;
        }
        let Some(d) = directory(&head, self.limit) else { return };
        if d.any_transformed {
            // Transformed glyf and loca need the whole file.
            self.state = State::Whole(head);
            return;
        }
        let Some(out) = Assembler::new(&d.flavor, &d.entries, d.size) else { return };
        let writer = Box::new(brotli_decompressor::DecompressorWriter::new(out, 16384));
        self.state = State::Direct { directory: d, writer };
        self.feed(0, &head);
    }

    /// Bytes at `offset` in the file. Only the compressed stream is decoded.
    /// Optional metadata and private blocks after it are counted, not read.
    fn feed(&mut self, offset: usize, bytes: &[u8]) {
        match &mut self.state {
            State::Direct { directory, writer } => {
                let (at, len) = directory.stream;
                let from = at.saturating_sub(offset).min(bytes.len());
                let to = (at + len).saturating_sub(offset).min(bytes.len());
                if from < to && std::io::Write::write_all(writer, &bytes[from..to]).is_err() {
                    self.state = State::Failed;
                }
            }
            State::Whole(data) => data.extend_from_slice(bytes),
            State::Head(_) | State::Failed => {}
        }
    }

    pub fn finish(mut self) -> Option<Vec<u8>> {
        if matches!(self.state, State::Head(_)) {
            self.leave_head();
        }
        match self.state {
            State::Direct { directory, mut writer } => {
                let (at, len) = directory.stream;
                if self.received != directory.length || at + len > directory.length {
                    return None;
                }
                writer.close().ok()?;
                writer.into_inner().ok()?.finish()
            }
            State::Whole(data) => sfnt(&data, self.limit),
            State::Head(_) | State::Failed => None,
        }
    }
}

const KNOWN_TAGS: [&[u8; 4]; 63] = [
    b"cmap", b"head", b"hhea", b"hmtx", b"maxp", b"name", b"OS/2", b"post", b"cvt ", b"fpgm", b"glyf", b"loca",
    b"prep", b"CFF ", b"VORG", b"EBDT", b"EBLC", b"gasp", b"hdmx", b"kern", b"LTSH", b"PCLT", b"VDMX", b"vhea",
    b"vmtx", b"BASE", b"GDEF", b"GPOS", b"GSUB", b"EBSC", b"JSTF", b"MATH", b"CBDT", b"CBLC", b"COLR", b"CPAL",
    b"SVG ", b"sbix", b"acnt", b"avar", b"bdat", b"bloc", b"bsln", b"cvar", b"fdsc", b"feat", b"fmtx", b"fvar",
    b"gvar", b"hsty", b"just", b"lcar", b"mort", b"morx", b"opbd", b"prop", b"trak", b"Zapf", b"Silf", b"Glat",
    b"Gloc", b"Feat", b"Sill",
];

fn checksum(padded: &[u8]) -> u32 {
    debug_assert!(padded.len().is_multiple_of(4));
    padded.as_chunks::<4>().0.iter().fold(0u32, |sum, &word| sum.wrapping_add(u32::from_be_bytes(word)))
}

fn woff2(input: &[u8], limit: usize) -> Option<Vec<u8>> {
    let d = directory(input, limit)?;
    if d.length != input.len() {
        return None;
    }
    // The decoder reserves from the directory but otherwise expands until EOF.
    // Bound the stream independently of what the font claims in its header.
    let compressed = input.get(d.stream.0..)?.get(..d.stream.1)?;
    let mut check = brotli_decompressor::Decompressor::new(compressed, 16384).take(d.source as u64 + 1);
    if !d.any_transformed {
        // CFF and other untransformed fonts can decompress straight into the final sfnt.
        let mut out = Assembler::new(&d.flavor, &d.entries, d.size)?;
        std::io::copy(&mut check, &mut out).ok()?;
        return out.finish();
    }
    if std::io::copy(&mut check, &mut std::io::sink()).ok()? != d.source as u64 {
        return None;
    }
    // The decoder reads to EOF. Do not expose optional metadata or private
    // blocks after the exact compressed stream that was checked above.
    let data = woff2_patched::convert_woff2_to_ttf(&mut &input[..d.stream.0 + d.stream.1]).ok()?;
    (data.len() <= limit).then_some(data)
}

/// Writes the decompressed tables, which arrive in directory order, into an
/// sfnt. sfnt requires a tag-sorted directory and four-byte table alignment.
/// The size and count were bounded while parsing the WOFF2 directory.
struct Assembler {
    flavor: [u8; 4],
    entries: Vec<([u8; 4], usize)>,
    out: Vec<u8>,
    /// The current table, its offset and the bytes written to it.
    index: usize,
    offset: usize,
    filled: usize,
}

impl Assembler {
    fn new(flavor: &[u8], entries: &[([u8; 4], usize)], size: usize) -> Option<Self> {
        let header = 12 + 16 * entries.len();
        if header > size || entries.is_empty() {
            return None;
        }
        Some(Self {
            flavor: flavor.try_into().ok()?,
            entries: entries.to_vec(),
            out: vec![0; size],
            index: 0,
            offset: header,
            filled: 0,
        })
    }

    /// Move past complete tables, including empty ones.
    fn advance(&mut self) {
        while let Some(&(_, len)) = self.entries.get(self.index)
            && self.filled == len
        {
            self.offset = (self.offset + len).next_multiple_of(4);
            self.index += 1;
            self.filled = 0;
        }
    }

    fn finish(mut self) -> Option<Vec<u8>> {
        self.advance();
        let Self { flavor, entries, mut out, index, offset, .. } = self;
        if index != entries.len() || offset != out.len() {
            return None;
        }
        let count = entries.len() as u16;
        let header = 12 + 16 * entries.len();
        let mut offset = header;
        let mut records = Vec::with_capacity(entries.len());
        let mut adjustment_at = None;
        let mut sum = 0u32;
        for &(tag, len) in &entries {
            if &tag == b"head" {
                // Both checksums treat checkSumAdjustment as zero.
                out.get_mut(offset..offset + len)?.get_mut(8..12)?.fill(0);
                adjustment_at = Some(offset + 8);
            }
            let next = (offset + len).next_multiple_of(4);
            let value = checksum(out.get(offset..next)?);
            sum = sum.wrapping_add(value);
            records.push((tag, value, offset as u32, len as u32));
            offset = next;
        }
        let at = adjustment_at?;
        crate::sort_cold_by(&mut records, |a, b| a.0.cmp(&b.0));
        if records.array_windows().any(|[a, b]| a.0 == b.0) {
            return None;
        }
        let selector = count.ilog2() as u16;
        let range = 16u16 << selector;
        out[..4].copy_from_slice(&flavor);
        out[4..6].copy_from_slice(&count.to_be_bytes());
        out[6..8].copy_from_slice(&range.to_be_bytes());
        out[8..10].copy_from_slice(&selector.to_be_bytes());
        out[10..12].copy_from_slice(&(16 * count - range).to_be_bytes());
        for (record, (tag, value, start, len)) in out[12..header].as_chunks_mut::<16>().0.iter_mut().zip(records) {
            record[..4].copy_from_slice(&tag);
            record[4..8].copy_from_slice(&value.to_be_bytes());
            record[8..12].copy_from_slice(&start.to_be_bytes());
            record[12..16].copy_from_slice(&len.to_be_bytes());
        }
        let adjustment = 0xB1B0AFBAu32.wrapping_sub(sum.wrapping_add(checksum(&out[..header])));
        out[at..at + 4].copy_from_slice(&adjustment.to_be_bytes());
        Some(out)
    }
}

impl std::io::Write for Assembler {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.advance();
        let excess = || std::io::Error::from(std::io::ErrorKind::InvalidData);
        let &(_, len) = self.entries.get(self.index).ok_or_else(excess)?;
        let n = (len - self.filled).min(buf.len());
        let at = self.offset + self.filled;
        self.out.get_mut(at..at + n).ok_or_else(excess)?.copy_from_slice(&buf[..n]);
        self.filled += n;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
fn assemble(flavor: &[u8], entries: &[([u8; 4], usize)], size: usize, mut stream: impl Read) -> Option<Vec<u8>> {
    let mut out = Assembler::new(flavor, entries, size)?;
    std::io::copy(&mut stream, &mut out).ok()?;
    out.finish()
}

pub(super) fn sfnt(bytes: &[u8], limit: usize) -> Option<Vec<u8>> {
    if bytes.len() > super::MAX_FONT_BYTES {
        return None;
    }
    match bytes.get(..4)? {
        b"wOF2" => woff2(bytes, limit),
        b"OTTO" | b"\0\x01\0\0" if bytes.len() <= limit => Some(bytes.to_vec()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base128_is_minimal_and_limited_to_32_bits() {
        let mut data = &[0, 0x81, 0, 0x8f, 0xff, 0xff, 0xff, 0x7f][..];
        assert_eq!(base128(&mut data), Some(0));
        assert_eq!(base128(&mut data), Some(128));
        assert_eq!(base128(&mut data), Some(u32::MAX as usize));
        assert!(data.is_empty());
        for mut invalid in [&[0x80, 1][..], &[0x90, 0x80, 0x80, 0x80, 0], &[0x81; 5], &[0xff]] {
            assert_eq!(base128(&mut invalid), None);
        }
    }

    #[test]
    fn single_pass_matches_the_reference_decoder() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/render/assets");
        let bytes = std::fs::read(root.join("font/NotoSerifCJKjp-Regular.woff2")).unwrap();
        let size = u32be(&bytes, 16).unwrap();
        assert!(sfnt(&bytes, size - 1).is_none());
        let ours = sfnt(&bytes, size).unwrap();
        let reference = woff2_patched::convert_woff2_to_ttf(&mut &bytes[..]).unwrap();
        assert!(ours == reference);
        assert_eq!(checksum(&ours), 0xB1B0AFBA);
    }

    /// The tables of an sfnt, by tag, without the whole-font checksum adjustment.
    fn tables(font: &[u8]) -> std::collections::BTreeMap<[u8; 4], (u32, Vec<u8>)> {
        let count = u16::from_be_bytes([font[4], font[5]]) as usize;
        (0..count)
            .map(|i| {
                let record = &font[12 + 16 * i..28 + 16 * i];
                let (offset, len) = (u32be(record, 8).unwrap(), u32be(record, 12).unwrap());
                let mut data = font[offset..offset + len].to_vec();
                if &record[..4] == b"head" {
                    data[8..12].fill(0);
                }
                (record[..4].try_into().unwrap(), (u32be(record, 4).unwrap() as u32, data))
            })
            .collect()
    }

    /// A minimal WOFF2 encoder that stores every table without a transform.
    fn untransformed_woff2(font: &[u8]) -> Vec<u8> {
        fn base128(out: &mut Vec<u8>, n: usize) {
            let digits = (0..5).rev().map(|i| (n >> (7 * i)) as u8 & 0x7f).skip_while(|&d| d == 0).collect::<Vec<_>>();
            let digits = if digits.is_empty() { vec![0] } else { digits };
            let last = digits.len() - 1;
            out.extend(digits.iter().enumerate().map(|(i, &d)| if i < last { d | 0x80 } else { d }));
        }
        let mut directory = Vec::new();
        let mut stream = Vec::new();
        let mut size = 12;
        for (tag, (_, data)) in tables(font) {
            let null = if matches!(&tag, b"glyf" | b"loca") { 0xc0 } else { 0 };
            match KNOWN_TAGS.iter().position(|known| **known == tag) {
                Some(i) => directory.push(i as u8 | null),
                None => {
                    directory.push(63 | null);
                    directory.extend_from_slice(&tag);
                }
            }
            base128(&mut directory, data.len());
            stream.extend_from_slice(&data);
            size += 16 + data.len().next_multiple_of(4);
        }
        let mut compressed = Vec::new();
        let params = brotli::enc::BrotliEncoderParams { quality: 1, ..Default::default() };
        brotli::BrotliCompress(&mut &stream[..], &mut compressed, &params).unwrap();
        let mut out = vec![0; 48];
        out[..4].copy_from_slice(b"wOF2");
        out[4..8].copy_from_slice(&font[..4]);
        out[12..14].copy_from_slice(&u16::from_be_bytes([font[4], font[5]]).to_be_bytes());
        out[16..20].copy_from_slice(&(size as u32).to_be_bytes());
        out[20..24].copy_from_slice(&(compressed.len() as u32).to_be_bytes());
        out.extend(directory);
        out.extend(compressed);
        let len = out.len() as u32;
        out[8..12].copy_from_slice(&len.to_be_bytes());
        out
    }

    #[test]
    fn untransformed_fixture_fonts_keep_every_table() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/render/assets");
        let mut stack = vec![root];
        let mut fonts = 0;
        while let Some(path) = stack.pop() {
            if path.is_dir() {
                stack.extend(std::fs::read_dir(&path).unwrap().map(|entry| entry.unwrap().path()));
                continue;
            }
            if path.extension().is_none_or(|ext| ext != "woff2") {
                continue;
            }
            let original = std::fs::read(&path).unwrap();
            let reference = woff2_patched::convert_woff2_to_ttf(&mut &original[..]).unwrap();
            // Transformed TrueType still goes through the reference decoder.
            assert!(sfnt(&original, super::super::MAX_FONT_BYTES).unwrap() == reference, "{}", path.display());
            // Stored tables follow the stream order. The reference decoder moves
            // loca after glyf, so compare tables instead of bytes.
            let ours = sfnt(&untransformed_woff2(&reference), super::super::MAX_FONT_BYTES).unwrap();
            assert!(tables(&ours) == tables(&reference), "{}", path.display());
            assert_eq!(checksum(&ours), 0xB1B0AFBA);
            fonts += 1;
        }
        assert!(fonts >= 7, "{fonts}");
    }

    #[test]
    fn untransformed_tables_require_exact_stream_and_valid_directory() {
        let entries = [(*b"head", 12), (*b"CFF ", 3)];
        let stream = &[1; 15][..];
        let font = assemble(b"OTTO", &entries, 60, stream).unwrap();
        assert_eq!(&font[12..16], b"CFF ");
        assert_eq!(font[59], 0);
        assert_eq!(checksum(&font), 0xB1B0AFBA);
        assert!(assemble(b"OTTO", &entries, 60, &[0; 14][..]).is_none());
        assert!(assemble(b"OTTO", &entries, 60, &[0; 16][..]).is_none());
        assert!(assemble(b"OTTO", &[(*b"head", 12); 2], 68, &[0; 24][..]).is_none());
        assert!(assemble(b"OTTO", &[(*b"head", 11)], 40, &[0; 11][..]).is_none());
        assert!(assemble(b"OTTO", &[(*b"CFF ", 15)], 44, stream).is_none());
    }

    #[test]
    fn rejects_truncated_directories_and_excessive_decoded_sizes() {
        assert!(sfnt(b"OTTO....", 7).is_none());
        assert!(sfnt(b"ttcf....", 32).is_none());
        let mut data = [0u8; 49];
        data[..8].copy_from_slice(b"wOF2OTTO");
        data[11] = 49;
        data[13] = 1;
        data[19] = 32;
        for len in 0..=data.len() {
            assert!(sfnt(&data[..len], 32).is_none());
        }
        data[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(sfnt(&data, 32).is_none());
    }

    fn streamed(bytes: &[u8], part: usize, limit: usize) -> Option<Vec<u8>> {
        let mut stream = Stream::new(limit);
        for chunk in bytes.chunks(part.max(1)) {
            stream.push(chunk);
        }
        stream.finish()
    }

    #[test]
    fn streamed_parts_decode_like_the_whole_file() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/render/assets");
        let mut stack = vec![root];
        let mut inputs = Vec::new();
        while let Some(path) = stack.pop() {
            if path.is_dir() {
                stack.extend(std::fs::read_dir(&path).unwrap().map(|entry| entry.unwrap().path()));
            } else if path.extension().is_some_and(|ext| ext == "woff2") {
                let original = std::fs::read(&path).unwrap();
                let reference = woff2_patched::convert_woff2_to_ttf(&mut &original[..]).unwrap();
                inputs.push(untransformed_woff2(&reference));
                inputs.push(reference);
                inputs.push(original);
            }
        }
        assert!(inputs.len() >= 21);
        let max = super::super::MAX_FONT_BYTES;
        for input in &inputs {
            let whole = sfnt(input, max);
            assert!(whole.is_some());
            // Small parts only on small files to keep the test fast.
            let parts: &[usize] =
                if input.len() < 1 << 20 { &[1, 7, 2016, 65536, usize::MAX] } else { &[4093, 1 << 20, usize::MAX] };
            for &part in parts {
                assert!(streamed(input, part, max) == whole, "{} bytes in parts of {part}", input.len());
            }
            let truncated = &input[..input.len() - 1];
            assert_eq!(streamed(truncated, 4093, max), sfnt(truncated, max));
            let mut extended = input.clone();
            extended.push(0);
            assert_eq!(streamed(&extended, 4093, max), sfnt(&extended, max));
            let size = whole.as_ref().unwrap().len();
            assert_eq!(streamed(input, 4093, size - 1), None);
        }
    }

    #[test]
    fn streamed_input_keeps_the_size_limit() {
        let mut stream = Stream::new(usize::MAX);
        stream.push(&vec![0; super::super::MAX_FONT_BYTES]);
        stream.push(&[0]);
        assert!(stream.finish().is_none());
    }
}
