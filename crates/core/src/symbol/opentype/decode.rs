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
    for _ in 0..count {
        let flags = *tables.split_off_first()?;
        let glyf_or_loca = match flags & 63 {
            10 | 11 => true,
            63 => matches!(tables.split_off(..4)?, b"glyf" | b"loca"),
            _ => false,
        };
        let len = base128(&mut tables)?;
        decoded = decoded.checked_add(len.checked_add(3)? & !3)?;
        let transformed = if glyf_or_loca { flags >> 6 != 3 } else { flags >> 6 != 0 };
        let stored = if transformed { base128(&mut tables)? } else { len };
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
    if std::io::copy(&mut check, &mut std::io::sink()).ok()? != source as u64 {
        return None;
    }
    // The decoder reads to EOF. Do not expose optional metadata or private
    // blocks after the exact compressed stream that was checked above.
    let end = input.len() - tables.len() + compressed.len();
    let data = woff2_patched::convert_woff2_to_ttf(&mut &input[..end]).ok()?;
    (data.len() <= limit).then_some(data)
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
