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

fn woff2(input: &[u8], limit: usize) -> Option<Vec<u8>> {
    let mut tables = input.get(48..)?;
    let count = u16::from_be_bytes([input[12], input[13]]) as usize;
    let size = u32be(input, 16)?;
    if !matches!(&input[4..8], b"OTTO" | b"\0\x01\0\0")
        || !(1..=128).contains(&count)
        || u32be(input, 8)? != input.len()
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
    // The decoder reserves from the directory but otherwise expands until EOF.
    // Bound the stream independently of what the font claims in its header.
    let compressed = tables.get(..u32be(input, 20)?)?;
    let mut check = brotli_decompressor::Decompressor::new(compressed, 16384).take(source as u64 + 1);
    if !any_transformed {
        // CFF and other untransformed fonts can decompress straight into the final sfnt.
        return assemble(&input[4..8], &entries, decoded, check);
    }
    if std::io::copy(&mut check, &mut std::io::sink()).ok()? != source as u64 {
        return None;
    }
    // The decoder reads to EOF. Do not expose optional metadata or private
    // blocks after the exact compressed stream that was checked above.
    let end = input.len() - tables.len() + compressed.len();
    let data = woff2_patched::convert_woff2_to_ttf(&mut &input[..end]).ok()?;
    (data.len() <= limit).then_some(data)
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

/// The directory lists the tables in stream order. sfnt requires a tag-sorted
/// directory and four-byte table alignment. The size and count were bounded
/// while parsing the WOFF2 directory.
fn assemble(flavor: &[u8], entries: &[([u8; 4], usize)], size: usize, mut stream: impl Read) -> Option<Vec<u8>> {
    let count = entries.len() as u16;
    let header = 12 + 16 * entries.len();
    let mut out = vec![0u8; size];
    let mut offset = header;
    let mut records = Vec::with_capacity(entries.len());
    let mut adjustment_at = None;
    let mut sum = 0u32;
    for &(tag, len) in entries {
        let table = out.get_mut(offset..offset.checked_add(len)?)?;
        stream.read_exact(table).ok()?;
        if &tag == b"head" {
            // Both checksums treat checkSumAdjustment as zero.
            table.get_mut(8..12)?.fill(0);
            adjustment_at = Some(offset + 8);
        }
        let next = (offset + len).next_multiple_of(4);
        let value = checksum(out.get(offset..next)?);
        sum = sum.wrapping_add(value);
        records.push((tag, value, offset as u32, len as u32));
        offset = next;
    }
    if offset != size || stream.read(&mut [0]).ok()? != 0 {
        return None;
    }
    let at = adjustment_at?;
    records.sort_unstable_by_key(|r| r.0);
    if records.windows(2).any(|w| w[0].0 == w[1].0) {
        return None;
    }
    let selector = count.ilog2() as u16;
    let range = 16u16 << selector;
    out[..4].copy_from_slice(flavor);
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
}
