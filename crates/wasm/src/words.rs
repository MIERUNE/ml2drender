//! Word boundaries from the host, for scripts without spaces.

#[link(wasm_import_module = "ml2drender")]
unsafe extern "C" {
    /// Replace each of the `len` UTF-16 code units at `text` with 1 where a word starts and 0 elsewhere.
    /// Return 0 if the host cannot find words. It must not reenter Wasm or throw.
    fn word_starts(text: *mut u16, len: usize) -> u32;
}

/// The core's [`WordBreaker`](ml2d_render::WordBreaker).
pub fn breaker(text: &str) -> Vec<usize> {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: the host only writes to these units, during the call.
    if unsafe { word_starts(units.as_mut_ptr(), units.len()) } == 0 {
        return Vec::new();
    }
    let mut unit = 0;
    let starts = text.char_indices().filter(|(_, c)| {
        let start = units[unit] == 1;
        unit += c.len_utf16();
        start
    });
    starts.map(|(offset, _)| offset).collect()
}
