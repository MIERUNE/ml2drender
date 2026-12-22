//! JS snapshots a font table before style compilation. The table is a
//! sequence of length-prefixed records, not part of the style JSON.
use ml2drender::{CompiledStyle, LocalGlyphMetrics, LocalGlyphs};

fn decode(mut data: &[u8]) -> Option<LocalGlyphs> {
    fn word(input: &mut &[u8]) -> Option<usize> {
        Some(u32::from_le_bytes(input.split_off(..4)?.try_into().ok()?) as usize)
    }
    fn metric(input: &mut &[u8]) -> Option<f64> {
        Some(f64::from_le_bytes(input.split_off(..8)?.try_into().ok()?))
    }
    let mut atlas = LocalGlyphs::default();
    while !data.is_empty() {
        let stack_len = word(&mut data)?;
        let text_len = word(&mut data)?;
        let sdf_len = word(&mut data)?;
        let metrics = LocalGlyphMetrics {
            width: metric(&mut data)?,
            height: metric(&mut data)?,
            left: metric(&mut data)?,
            top: metric(&mut data)?,
            advance: metric(&mut data)?,
        };
        let stack = std::str::from_utf8(data.split_off(..stack_len)?).ok()?;
        let text = std::str::from_utf8(data.split_off(..text_len)?).ok()?;
        atlas.insert(stack, text, metrics, data.split_off(..sdf_len)?).ok()?;
    }
    Some(atlas)
}

/// Set a compiled style on a retained renderer. Keep compatible resources.
///
/// # Safety
/// The renderer pointer must be live and exclusively accessible.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_set_compiled_style(renderer: *mut ml2drender::Renderer, handle: u32) -> u32 {
    super::clear_out();
    super::STYLES.with_borrow(|styles| {
        let Some((_, style)) = styles.entries.iter().find(|(id, _)| *id == handle) else {
            super::set_out(b"No compiled style".to_vec());
            return 0;
        };
        unsafe { &mut *renderer }.set_compiled_style(style);
        1
    })
}

/// Return a style handle as for style_compile. Both inputs are copied.
///
/// # Safety
/// Both pointer/length pairs must designate readable memory for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn style_compile_with_local_glyphs(
    ptr: *const u8,
    len: usize,
    glyphs: *const u8,
    size: usize,
) -> u32 {
    let Some(atlas) = decode(unsafe { super::bytes(glyphs, size) }) else {
        super::set_out(b"Invalid local glyphs".to_vec());
        return 0;
    };
    super::clear_out_unless_aliased(ptr, len);
    let json = String::from_utf8_lossy(unsafe { super::bytes(ptr, len) });
    match CompiledStyle::compile_with_local_glyphs(&json, &atlas) {
        Ok(style) => super::STYLES.with_borrow_mut(|styles| styles.insert(style)),
        Err(e) => {
            super::set_out(e.to_string().into_bytes());
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_glyphs_requires_complete_records_and_valid_metrics() {
        let mut record = Vec::new();
        for n in [4u32, 1, 28 * 28] {
            record.extend_from_slice(&n.to_le_bytes());
        }
        for m in [8f64, 8., 0., -14., 10.] {
            record.extend_from_slice(&m.to_le_bytes());
        }
        record.extend_from_slice(b"TestA");
        record.extend_from_slice(&[128; 28 * 28]);
        assert!(decode(&[]).is_some());
        assert!(decode(&record.repeat(2)).is_some());
        for n in 1..record.len() {
            assert!(decode(&record[..n]).is_none());
        }
        let mut trailing = record.clone();
        trailing.push(0);
        assert!(decode(&trailing).is_none());
        for (offset, bytes) in [(0, &u32::MAX.to_le_bytes()[..]), (12, &f64::NAN.to_le_bytes()), (52, &[0xff])] {
            let mut broken = record.clone();
            broken[offset..offset + bytes.len()].copy_from_slice(bytes);
            assert!(decode(&broken).is_none());
        }
    }
}
