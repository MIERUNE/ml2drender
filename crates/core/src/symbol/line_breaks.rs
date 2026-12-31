//! Where a label may break into lines by default ([`LineBreaking::Unicode`](crate::LineBreaking::Unicode)).

use unicode_linebreak::{BreakOpportunity, linebreaks};

/// A place where a line may start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Opportunity {
    /// Index of the line's first character.
    pub index: usize,
    pub mandatory: bool,
}

pub(super) fn is_mandatory(c: char) -> bool {
    matches!(c, '\n' | '\u{b}' | '\u{c}' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

fn is_digit(c: char) -> bool {
    c.is_ascii_digit() || ('０'..='９').contains(&c)
}

/// The opportunities of UAX #14 inside `chars`, in order, with three changes for labels:
///
/// - An image may end a line unless the next character cannot start one.
/// - A line may start at a parenthesis after a word, as in "Freiburg(Breisgau)".
/// - A number stays with the ideograph that counts it and full-width digits stay together, as in
///   "3丁目" and "１２号". UAX #14 leaves such choices to the application.
pub(super) fn opportunities(chars: &[char], is_image: impl Fn(usize) -> bool) -> Vec<Opportunity> {
    let text: String = chars.iter().collect();
    let mut breaks = linebreaks(&text).peekable();
    let mut out = Vec::new();
    let mut offset = 0;
    for (index, &c) in chars.iter().enumerate() {
        let found = breaks.next_if(|b| b.0 == offset).map(|b| b.1);
        offset += c.len_utf8();
        let Some(prev) = index.checked_sub(1).map(|i| chars[i]) else { continue };
        let mandatory = found == Some(BreakOpportunity::Mandatory);
        let allowed = if is_image(index - 1) {
            // An ideograph allows a break after it wherever the next character does.
            is_image(index) || linebreaks(&String::from_iter(['一', c])).next().is_some_and(|b| b.0 == '一'.len_utf8())
        } else if c == '(' && index + 1 < chars.len() && prev.is_alphanumeric() {
            true
        } else {
            found.is_some() && !(is_digit(prev) && (is_digit(c) || super::unicode::allows_ideographic_breaking(c)))
        };
        if mandatory || allowed {
            out.push(Opportunity { index, mandatory });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` with a bar at each place where a line may start. '#' stands for an image.
    fn marked(text: &str) -> String {
        let chars: Vec<char> = text.chars().map(|c| if c == '#' { '\u{e000}' } else { c }).collect();
        let breaks = opportunities(&chars, |i| chars[i] == '\u{e000}');
        let mut out = String::new();
        for (i, c) in text.chars().enumerate() {
            if let Some(b) = breaks.iter().find(|b| b.index == i) {
                out.push(if b.mandatory { '!' } else { '|' });
            }
            out.push(c);
        }
        out
    }

    #[test]
    fn japanese_lines_do_not_start_or_end_with_forbidden_characters() {
        for (text, expected) in [
            ("東京駅", "東|京|駅"),
            ("マップボックス", "マッ|プ|ボッ|ク|ス"),
            ("キャッスルタワー", "キャッ|ス|ル|タ|ワー"),
            ("佐々木、駅。", "佐々|木、|駅。"),
            ("中央（北口）前", "中|央|（北|口）|前"),
            ("「本」・店", "「本」・|店"),
            ("3丁目12号", "3丁|目|12号"),
            ("第１２号館", "第|１２号|館"),
        ] {
            assert_eq!(marked(text), expected);
        }
    }

    #[test]
    fn latin_words_punctuation_and_newlines() {
        for (text, expected) in [
            ("Rue de la Paix", "Rue |de |la |Paix"),
            ("Saint-Denis", "Saint-|Denis"),
            ("A  B", "A  |B"),
            ("10\u{a0}km", "10\u{a0}km"),
            ("Freiburg(Breisgau) Hbf", "Freiburg|(Breisgau) |Hbf"),
            ("Freiburg(", "Freiburg("),
            ("中\u{200b}中\u{200b}", "中\u{200b}|中\u{200b}"),
            ("a\nb\r\nc\u{2028}d", "a\n!b\r\n!c\u{2028}!d"),
        ] {
            assert_eq!(marked(text), expected);
        }
        assert!(opportunities(&[], |_| false).is_empty());
    }

    #[test]
    fn images_end_lines_except_before_closing_punctuation() {
        assert_eq!(marked("#駅"), "#|駅");
        assert_eq!(marked("#A#B"), "#|A#|B");
        assert_eq!(marked("(#)#。"), "(#)#。");
        assert_eq!(marked("##"), "#|#");
    }
}
