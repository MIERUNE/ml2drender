#![no_main]
//! Parse font faces and exercise the same glyph extraction used by the host.
use ml2d_render::{LocalFont, LocalGlyphs};

#[unsafe(no_mangle)]
pub extern "C" fn LLVMFuzzerTestOneInput(data: *const u8, size: usize) -> i32 {
    if size == 0 {
        return -1;
    }
    // SAFETY: libFuzzer supplies a readable buffer for this call.
    let bytes = unsafe { std::slice::from_raw_parts(data, size) };
    if let Some(font) = LocalFont::new(bytes) {
        let mut glyphs = LocalGlyphs::default();
        for text in ["A", "ก", "地"] {
            if font.covers(text) {
                let _ = glyphs.insert_from_font("Test", text, &font);
            }
        }
    }
    0
}
