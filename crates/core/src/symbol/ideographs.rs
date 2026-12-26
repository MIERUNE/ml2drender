//! The characters GL JS draws with the device's fonts by default instead of downloading them.

/// Inclusive ranges of `codePointUsesLocalIdeographFontFamily` in GL JS (generated from Unicode data there).
const RANGES: [(u32, u32); 30] = [
    (0x02EA, 0x02EB),
    (0x1100, 0x11FF),
    (0x2E80, 0x2FDF),
    (0x3000, 0x30FF),
    (0x3105, 0x312F),
    (0x3131, 0x318E),
    (0x31A0, 0x4DBF),
    (0x4E00, 0xA48C),
    (0xA490, 0xA4C6),
    (0xA960, 0xA97C),
    (0xAC00, 0xD7C6),
    (0xD7CB, 0xD7FB),
    (0xF900, 0xFA6D),
    (0xFA70, 0xFAD9),
    (0xFE10, 0xFE1F),
    (0xFE30, 0xFE4F),
    (0xFF00, 0xFFEF),
    (0x16FE0, 0x18CD5),
    (0x18CFF, 0x18D1E),
    (0x18D80, 0x18DF2),
    (0x1AFF0, 0x1B2FB),
    (0x1F200, 0x1F2FF),
    (0x20000, 0x2A6DF),
    (0x2A700, 0x2B81D),
    (0x2B820, 0x2CEAD),
    (0x2CEB0, 0x2EBE0),
    (0x2EBF0, 0x2EE5D),
    (0x2F800, 0x2FA1D),
    (0x30000, 0x3134A),
    (0x31350, 0x33479),
];

pub fn is_ideograph(cp: u32) -> bool {
    let next = RANGES.partition_point(|&(_, end)| end < cp);
    RANGES.get(next).is_some_and(|&(start, _)| start <= cp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_cjk_text_but_not_other_scripts() {
        assert!(RANGES.is_sorted_by(|a, b| a.1 < b.0));
        for c in "漢かカハングル한、　（Ａー𠮷".chars() {
            assert!(is_ideograph(c as u32), "{c}");
        }
        for c in "AzéЖαع\u{20BB}\u{FE20}\u{D7FC}".chars() {
            assert!(!is_ideograph(c as u32), "{c}");
        }
    }
}
