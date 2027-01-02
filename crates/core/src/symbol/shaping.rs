//! Text and icon shaping (`shaping.ts`, `tagged_string.ts`): line breaking, justification and
//! anchor alignment. PBF glyphs use scalar values. A declared OpenType face can
//! supply a complete grapheme, including marks across format-section boundaries.

use super::arabic;
use super::bidi;
use super::glyphs::{BORDER, FontStack, Glyph, Glyphs, Metrics};
use super::layout::TextContent;
use super::{line_breaks, unicode};
use crate::expression::value::Formatted;
use crate::sprite::StyleImage;
use crate::{LineBreaking, WordBreaker};
use std::mem::MaybeUninit;
use std::rc::Rc;

/// Input to text shaping: either a single unstyled string or a full [`Formatted`] sequence.
#[derive(Clone, Copy)]
pub enum TextInput<'a> {
    Plain(&'a str),
    Formatted(&'a Formatted),
}

impl<'a> From<&'a Formatted> for TextInput<'a> {
    fn from(value: &'a Formatted) -> Self {
        Self::Formatted(value)
    }
}

impl<'a> From<&'a TextContent> for TextInput<'a> {
    fn from(value: &'a TextContent) -> Self {
        match value {
            TextContent::Plain(s) => Self::Plain(s),
            TextContent::Formatted(f) => Self::Formatted(f),
        }
    }
}

pub const ONE_EM: f64 = 24.0;
pub const SHAPING_DEFAULT_OFFSET: f64 = -17.0;
/// `IMAGE_PADDING` of the image atlas.
pub const IMAGE_PADDING: f64 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WritingMode {
    Horizontal,
    Vertical,
    /// Horizontal text or icon without a vertical line-label alternative.
    HorizontalOnly,
}

enum SectionKind<'a> {
    Text { font: Option<&'a FontStack> },
    Image { image: Option<&'a Rc<StyleImage>> },
}

struct Section<'a> {
    scale: f64,
    /// `verticalAlign` factor: top 0, center 0.5, bottom 1.
    valign: f64,
    kind: SectionKind<'a>,
    /// Stands for text of one column count in character cells.
    #[cfg(feature = "scene-capture")]
    cell: Option<Rc<Glyph>>,
    #[cfg(feature = "font-faces")]
    stack: &'a str,
    #[cfg(feature = "font-faces")]
    local: Option<LocalGlyph>,
}

#[cfg(feature = "font-faces")]
struct LocalGlyph {
    section: usize,
    normal: Rc<Glyph>,
    alternate: Option<Rc<Glyph>>,
    punctuation: Option<(char, Rc<Glyph>)>,
}

#[derive(Clone)]
pub enum Tex {
    Glyph(Rc<Glyph>),
    Image(Rc<StyleImage>),
}

impl Tex {
    /// Atlas rect size (with the 1px atlas padding).
    pub fn rect_size(&self) -> (f64, f64) {
        match self {
            Tex::Glyph(g) => ((g.bw + 2) as f64, (g.bh + 2) as f64),
            Tex::Image(i) => ((i.w + 2) as f64, (i.h + 2) as f64),
        }
    }
}

#[derive(Clone)]
pub struct PositionedGlyph {
    pub x: f64,
    pub y: f64,
    pub vertical: bool,
    pub scale: f64,
    pub section: usize,
    pub metrics: Metrics,
    pub tex: Tex,
}

#[derive(Clone, Default)]
pub struct PositionedLine {
    pub glyphs: Vec<PositionedGlyph>,
    pub line_offset: f64,
}

#[derive(Clone)]
pub struct Shaping {
    pub lines: Vec<PositionedLine>,
    pub top: f64,
    pub bottom: f64,
    pub left: f64,
    pub right: f64,
    pub text: String,
    pub icons_in_text: bool,
    pub verticalizable: bool,
}

/// Everything but the text that decides the shaping of a label without images. Text size only
/// scales images, so labels of any size and zoom share their shaping.
#[derive(Hash, PartialEq)]
pub(super) struct ShapeKey<S> {
    /// The section's font, or the default.
    pub font: S,
    pub anchor: S,
    pub justify: S,
    /// Bits of the width, line height, spacing and offset.
    pub numbers: [u64; 5],
    pub vertical: bool,
    pub allow_vertical: bool,
    pub line_breaking: LineBreaking,
}

impl Shaping {
    /// Some glyphs have not arrived, so the label only keeps its place.
    pub(super) fn is_reserved(&self) -> bool {
        self.lines.iter().flat_map(|l| &l.glyphs).any(|g| matches!(&g.tex, Tex::Glyph(g) if g.reserved))
    }
}

impl ShapeKey<&str> {
    fn to_owned(&self) -> ShapeKey<Box<str>> {
        let Self { numbers, vertical, allow_vertical, line_breaking, .. } = *self;
        let [font, anchor, justify] = [self.font, self.anchor, self.justify].map(Box::from);
        ShapeKey { font, anchor, justify, numbers, vertical, allow_vertical, line_breaking }
    }

    fn matches(&self, k: &ShapeKey<Box<str>>) -> bool {
        let ShapeKey { font, anchor, justify, numbers, vertical, allow_vertical, line_breaking } = k;
        let (numbers, vertical, allow_vertical, line_breaking) = (*numbers, *vertical, *allow_vertical, *line_breaking);
        *self == ShapeKey { font, anchor, justify, numbers, vertical, allow_vertical, line_breaking }
    }
}

/// Shaped labels by layout inputs and text. Neighboring tiles, and tiles cut from the same parent,
/// repeat most labels. Shaping reads only glyph metrics, which stay as they are once loaded.
#[derive(Default)]
pub struct Shaped(std::cell::RefCell<ShapedTexts>);

type Texts = crate::HashMap<String, Option<Rc<Shaping>>>;

#[derive(Default)]
struct ShapedTexts {
    /// By hash of the key, to look up without copying its strings.
    styles: crate::HashMap<u64, (ShapeKey<Box<str>>, Texts)>,
    bytes: usize,
    /// Labels stored and found since the cache last started over.
    stored: usize,
    found: usize,
    /// Labels to shape without the cache, after it filled up with ones that did not repeat.
    skip: usize,
}

impl Shaped {
    /// Glyph bitmaps are shared with the font, so a label costs its positions and strings.
    const MAX_BYTES: usize = 2 << 20;

    pub(super) fn clear(&mut self) {
        self.0 = Default::default();
    }

    pub(super) fn get(
        &self,
        key: ShapeKey<&str>,
        text: &str,
        shape: impl FnOnce() -> Option<Shaping>,
    ) -> Option<Rc<Shaping>> {
        use std::hash::BuildHasher;
        let mut cache = self.0.borrow_mut();
        let ShapedTexts { styles, bytes, stored, found, skip } = &mut *cache;
        if *skip > 0 {
            *skip -= 1;
            return shape().map(Rc::new);
        }
        let hash = styles.hasher().hash_one(&key);
        let known = styles.get(&hash);
        if let Some((k, texts)) = known {
            if !key.matches(k) {
                return shape().map(Rc::new);
            }
            if let Some(shaped) = texts.get(text) {
                *found += 1;
                return shaped.clone();
            }
        }
        let shaped = shape().map(Rc::new);
        let mut added = Self::entry_bytes(text, shaped.as_deref());
        if known.is_none() {
            // The first label of a style also allocates a small table.
            added += 2 * size_of::<(u64, ShapeKey<Box<str>>, Texts)>() + key.font.len() + 256;
        }
        if *bytes + added > Self::MAX_BYTES {
            // Start over rather than track use: the tiles on screen fill it again in one pass.
            // Storing unique labels costs more than shaping them, so then try only now and again.
            let skip = if *found < *stored / 4 { *stored * 16 } else { 0 };
            *cache = ShapedTexts { skip, ..Default::default() };
            return shaped;
        }
        *bytes += added;
        *stored += 1;
        let (_, texts) = styles.entry(hash).or_insert_with(|| (key.to_owned(), Texts::default()));
        texts.insert(text.to_string(), shaped.clone());
        shaped
    }

    /// An upper estimate: a hash table that just grew has two slots or more per entry.
    fn entry_bytes(text: &str, shaped: Option<&Shaping>) -> usize {
        let slot = size_of::<(String, Option<Rc<Shaping>>)>() + 1;
        let shaping = shaped.map_or(0, |s| {
            let glyphs: usize = s.lines.iter().map(|l| l.glyphs.capacity()).sum();
            2 * size_of::<usize>()
                + size_of::<Shaping>()
                + s.text.capacity()
                + s.lines.capacity() * size_of::<PositionedLine>()
                + glyphs * size_of::<PositionedGlyph>()
        });
        // Allocator headers and rounding of the four or so blocks.
        slot * 16 / 7 + text.len() + shaping + 64
    }

    #[cfg(test)]
    pub(super) fn stats(&self) -> (usize, usize, usize) {
        let c = self.0.borrow();
        (c.styles.len(), c.styles.values().map(|(_, t)| t.len()).sum(), c.bytes)
    }
}

/// Intern a MapLibre `text-anchor` value to its static name.
#[inline]
pub(in crate::symbol) fn canonical_anchor(anchor: &str) -> &'static str {
    match anchor {
        "left" => "left",
        "right" => "right",
        "top" => "top",
        "bottom" => "bottom",
        "top-left" => "top-left",
        "top-right" => "top-right",
        "bottom-left" => "bottom-left",
        "bottom-right" => "bottom-right",
        _ => "center",
    }
}

/// `getAnchorAlignment`: (horizontal, vertical) in 0..1.
pub fn anchor_alignment(anchor: &str) -> (f64, f64) {
    let h = match anchor {
        "right" | "top-right" | "bottom-right" => 1.0,
        "left" | "top-left" | "bottom-left" => 0.0,
        _ => 0.5,
    };
    let v = match anchor {
        "bottom" | "bottom-right" | "bottom-left" => 1.0,
        "top" | "top-right" | "top-left" => 0.0,
        _ => 0.5,
    };
    (h, v)
}

/// `getAnchorJustification`.
pub fn anchor_justification(anchor: &str) -> &'static str {
    match anchor {
        "right" | "top-right" | "bottom-right" => "right",
        "left" | "top-left" | "bottom-left" => "left",
        _ => "center",
    }
}

/// Display size of a style image in CSS px (`ImagePosition.displaySize`).
pub fn display_size(img: &StyleImage) -> [f64; 2] {
    [img.w as f64 / img.pixel_ratio, img.h as f64 / img.pixel_ratio]
}

struct Ctx<'a> {
    sections: Vec<Section<'a>>,
    #[cfg(feature = "font-faces")]
    has_pbf: bool,
}

/// A line of text: characters and the section of each.
struct Tagged {
    chars: Vec<char>,
    section: Vec<usize>,
}

impl Tagged {
    fn trim(&mut self) {
        let end = self.chars.iter().rposition(|&c| !unicode::is_whitespace(c)).map_or(0, |i| i + 1);
        self.chars.truncate(end);
        self.section.truncate(end);
        let start = self.chars.iter().take_while(|&&c| unicode::is_whitespace(c)).count();
        if start > 0 {
            self.chars.drain(..start);
            self.section.drain(..start);
        }
    }
}

impl Section<'_> {
    fn image(&self) -> Option<&Rc<StyleImage>> {
        match self.kind {
            SectionKind::Image { image } => image,
            SectionKind::Text { .. } => None,
        }
    }

    fn has_alternate(&self) -> bool {
        #[cfg(feature = "font-faces")]
        if let Some(g) = &self.local {
            return g.alternate.is_some();
        }
        false
    }

    fn paint_index(&self, index: usize) -> usize {
        #[cfg(feature = "font-faces")]
        if let Some(g) = &self.local {
            return g.section;
        }
        index
    }

    fn glyph(&self, c: char, _vertical: bool) -> Option<&Rc<Glyph>> {
        #[cfg(feature = "scene-capture")]
        if self.cell.is_some() {
            return self.cell.as_ref();
        }
        #[cfg(feature = "font-faces")]
        if let Some(g) = &self.local {
            if _vertical && let Some(alt) = &g.alternate {
                return Some(alt);
            }
            if let Some((v, form)) = &g.punctuation
                && *v == c
            {
                return Some(form);
            }
            return Some(&g.normal);
        }
        match self.kind {
            SectionKind::Text { font: Some(font) } => font.get(c),
            _ => None,
        }
    }

    /// Glyph advance.
    fn advance(&self, c: char, spacing: f64, layout_text_size: f64) -> f64 {
        match self.kind {
            SectionKind::Text { .. } => {
                let spacing = if unicode::joins_previous(c) { 0.0 } else { spacing };
                self.glyph(c, false).map_or(0.0, |g| g.metrics.advance * self.scale + spacing)
            }
            SectionKind::Image { image } => {
                image.map_or(0.0, |img| display_size(img)[0] * self.scale * ONE_EM / layout_text_size + spacing)
            }
        }
    }
}

#[cfg(feature = "font-faces")]
pub(super) fn clusters(text: &str) -> Vec<&str> {
    use icu_segmenter::GraphemeClusterSegmenter;
    let mut groups: Vec<&str> = Vec::new();
    let mut start = 0;
    let segmenter = GraphemeClusterSegmenter::new();
    let mut bounds = segmenter.segment_str(text);
    let mut prev = bounds.next().unwrap_or(0);
    for end in bounds {
        let i = prev;
        let part = &text[i..end];
        prev = end;
        use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
        let spacing_mark = part.chars().next().unwrap().general_category() == GeneralCategory::SpacingMark;
        if groups.last().is_some_and(|prev| {
            spacing_mark
                || prev.ends_with([
                    '\u{1039}',
                    '\u{17d2}',
                    '\u{1a60}',
                    '\u{1bab}',
                    '\u{200d}',
                    '\u{aaf6}',
                    '\u{10a3f}',
                    '\u{11133}',
                    '\u{113d0}',
                    '\u{1193e}',
                    '\u{11a47}',
                    '\u{11a99}',
                    '\u{11d45}',
                    '\u{11d97}',
                    '\u{11f42}',
                ])
        }) {
            *groups.last_mut().unwrap() = &text[start..i + part.len()];
        } else {
            start = i;
            groups.push(part);
        }
    }
    groups
}

impl Ctx<'_> {
    #[cfg(feature = "font-faces")]
    fn local_section(
        &mut self,
        faces: &super::opentype::Faces,
        index: usize,
        text: &str,
        vertical: bool,
    ) -> Option<usize> {
        let sec = &self.sections[index];
        let SectionKind::Text { font } = sec.kind else { return None };
        let c = text.chars().next()?;
        let super::opentype::Variants { normal, alternate } =
            faces.glyph(sec.stack, text, vertical).or_else(|| faces.fallback(sec.stack, text, font, self.has_pbf))?;
        let punctuation = if vertical && alternate.is_none() {
            unicode::verticalized(c)
                .and_then(|v| faces.glyph(sec.stack, v.encode_utf8(&mut [0; 4]), false).map(|g| (v, g.normal)))
        } else {
            None
        };
        let id = self.sections.len();
        self.sections.push(Section {
            scale: sec.scale,
            valign: sec.valign,
            kind: SectionKind::Text { font: None },
            #[cfg(feature = "scene-capture")]
            cell: None,
            stack: sec.stack,
            local: Some(LocalGlyph { section: index, normal, alternate, punctuation }),
        });
        Some(id)
    }

    #[cfg(feature = "font-faces")]
    fn local_glyphs(
        &mut self,
        input: &mut Tagged,
        text: &str,
        faces: &super::opentype::Faces,
        vertical: bool,
    ) -> Vec<usize> {
        // Keep the first scalar for bidi. A group can cross format sections, so
        // carry the original section for paint instead of using private-use tokens.
        let groups = clusters(text);
        let (mut i, mut offset, mut len) = (0, 0, 0);
        let mut offsets = Vec::with_capacity(groups.len());
        for group in groups {
            let end = i + group.chars().count();
            let c = input.chars[i];
            offsets.push(offset);
            let single = end == i + 1;
            let contains_image = !single
                && input.section[i..end].iter().any(|&n| matches!(self.sections[n].kind, SectionKind::Image { .. }));
            if !contains_image && let Some(section) = self.local_section(faces, input.section[i], group, vertical) {
                input.chars[len] = c;
                input.section[len] = section;
                len += 1;
            } else {
                // Missing marks or an oversized cluster must not hide its base.
                // Keep each scalar's original PBF/image section if no face can draw it.
                for j in i..end {
                    let c = input.chars[j];
                    let section = input.section[j];
                    input.chars[len] = c;
                    input.section[len] = if single {
                        section
                    } else {
                        self.local_section(faces, section, c.encode_utf8(&mut [0; 4]), vertical).unwrap_or(section)
                    };
                    len += 1;
                }
                // Never break inside the group.
                offsets.resize(len, usize::MAX);
            }
            i = end;
            offset += group.len();
        }
        input.chars.truncate(len);
        input.section.truncate(len);
        offsets
    }

    fn total_width(&self, t: &Tagged, spacing: f64, layout_text_size: f64) -> f64 {
        t.chars.iter().zip(&t.section).map(|(&c, &s)| self.sections[s].advance(c, spacing, layout_text_size)).sum()
    }

    /// `determineLineBreaks`: indices to break at, chosen by least badness.
    fn line_breaks(
        &self,
        t: &Tagged,
        spacing: f64,
        max_width: f64,
        layout_text_size: f64,
        words: impl FnOnce() -> Vec<usize>,
        mode: LineBreaking,
    ) -> Vec<usize> {
        let is_image = |i: usize| matches!(self.sections[t.section[i]].kind, SectionKind::Image { .. });
        let is_mandatory = |c| match mode {
            LineBreaking::GlJs => c == '\n' || c == '\r',
            LineBreaking::Unicode => line_breaks::is_mandatory(c),
        };
        let total = self.total_width(t, spacing, layout_text_size);
        if spacing >= 0.0 && total > 0.0 && total <= max_width && !t.chars.iter().any(|&c| is_mandatory(c)) {
            return vec![t.chars.len()];
        }
        let words = words();
        struct Break {
            index: usize,
            x: f64,
            prior: Option<usize>,
            badness: f64,
        }
        let target = total / (total / max_width).ceil().max(1.0);
        let has_zwsp = t.chars.contains(&'\u{200b}');
        let mut breaks: Vec<Break> = Vec::new();
        let evaluate = |breaks: &Vec<Break>, index: usize, x: f64, penalty: f64, last: bool| {
            let badness = |w: f64| {
                let raggedness = (w - target).powi(2);
                if last {
                    if w < target { raggedness / 2.0 } else { raggedness * 2.0 }
                } else {
                    raggedness + penalty.abs() * penalty
                }
            };
            let mut best = None;
            let mut best_badness = badness(x);
            for (i, b) in breaks.iter().enumerate() {
                let v = badness(x - b.x) + b.badness;
                if v <= best_badness {
                    best = Some(i);
                    best_badness = v;
                }
            }
            Break { index, x, prior: best, badness: best_badness }
        };
        let gl_js_penalty = |i: usize| {
            let c = t.chars[i];
            let prev = t.chars[i - 1];
            let ideographic = unicode::allows_ideographic_breaking(prev);
            let breakable = matches!(
                prev as u32,
                0x0a | 0x0d | 0x20 | 0x26 | 0x29 | 0x2b | 0x2d | 0x2f | 0xad | 0xb7 | 0x200b | 0x2010 | 0x2013 | 0x2027
            );
            let image_before = is_image(i - 1);
            if words.binary_search(&i).is_ok()
                || breakable
                || ideographic
                || image_before
                || (i + 1 < t.chars.len() && c == '(')
            {
                let mut penalty = 0.0;
                if prev == '\n' || prev == '\r' {
                    penalty -= 10000.0;
                }
                if ideographic && has_zwsp {
                    penalty += 150.0;
                }
                if prev == '(' || prev == '\u{ff08}' {
                    penalty += 50.0;
                }
                if c == ')' || c == '\u{ff09}' {
                    penalty += 50.0;
                }
                return Some(penalty);
            }
            None
        };
        let mut allowed = match mode {
            LineBreaking::GlJs => Vec::new(),
            LineBreaking::Unicode => line_breaks::opportunities(&t.chars, is_image),
        }
        .into_iter()
        .peekable();
        let mut x = 0.0;
        for i in 0..t.chars.len() {
            let c = t.chars[i];
            let penalty = match (mode, i) {
                (_, 0) => None,
                (LineBreaking::GlJs, _) => gl_js_penalty(i),
                (LineBreaking::Unicode, _) => match allowed.next_if(|o| o.index == i) {
                    Some(o) if o.mandatory => Some(-10000.0),
                    found if found.is_some() || words.binary_search(&i).is_ok() => {
                        // Zero width spaces mark the preferred breaks.
                        let prev = t.chars[i - 1];
                        let preferred = !has_zwsp || prev == '\u{200b}' || unicode::is_whitespace(prev);
                        Some(if preferred { 0.0 } else { 150.0 })
                    }
                    _ => None,
                },
            };
            if let Some(penalty) = penalty {
                let b = evaluate(&breaks, i, x, penalty, false);
                breaks.push(b);
            }
            if !unicode::is_whitespace(c) {
                x += self.sections[t.section[i]].advance(c, spacing, layout_text_size);
            }
        }
        let last = evaluate(&breaks, t.chars.len(), x, 0.0, true);
        let mut out = vec![last.index];
        let mut prior = last.prior;
        while let Some(p) = prior {
            out.push(breaks[p].index);
            prior = breaks[p].prior;
        }
        out.reverse();
        out
    }
}

pub(super) fn justification(text_justify: &str) -> f64 {
    match text_justify {
        "right" => 1.0,
        "left" => 0.0,
        _ => 0.5,
    }
}

fn justify_line(positioned: &mut PositionedLine, base: Option<usize>, justify: f64) {
    // justifyLine
    if justify != 0.0 {
        // The line ends at its last glyph with an advance, not at a mark centered on it.
        let last = &positioned.glyphs[base.unwrap_or(positioned.glyphs.len() - 1)];
        let indent = (last.x + last.metrics.advance * last.scale) * justify;
        for g in &mut positioned.glyphs {
            g.x -= indent;
        }
    }
}

pub(super) const DIRECT_LINE_LIMIT: usize = 32;

/// Compact metrics returned by [`single_line_direct`]; the glyph references are written
/// into a caller-owned scratch buffer to avoid copying 32 slots by value on every label.
pub(super) struct DirectMetrics {
    pub(super) len: usize,
    pub(super) indent: f64,
    pub(super) shift_x: f64,
    pub(super) bounds: [f64; 4],
    pub(super) reserved: bool,
}

#[inline(always)]
fn is_ascii_ws(b: u8) -> bool {
    b == b' ' || (b'\t'..=b'\r').contains(&b)
}

#[expect(clippy::too_many_arguments)]
pub(super) fn single_line_direct<'a>(
    raw: &str,
    glyphs: &'a Glyphs,
    font: &'a FontStack,
    font_stack: &str,
    max_width: f64,
    justify: f64,
    h_align: f64,
    top: f64,
    bottom: f64,
    spacing: f64,
    translate_x: f64,
    buf: &mut [MaybeUninit<&'a Rc<Glyph>>; DIRECT_LINE_LIMIT],
) -> Option<DirectMetrics> {
    if spacing < 0.0 || raw.is_empty() {
        return None;
    }
    #[cfg(feature = "font-faces")]
    if let Some(faces) = glyphs.faces.as_deref()
        && (faces.declares(font_stack, raw) || faces.may_use_local(font_stack, raw, Some(font)))
    {
        return None;
    }
    #[cfg(not(feature = "font-faces"))]
    let _ = (glyphs, font_stack);
    let mut len = 0;
    let mut width = 0.0;
    let mut last_x = 0.0;
    let mut last_adv = 0.0;
    let mut reserved = false;
    if raw.is_ascii() {
        let bytes = raw.as_bytes();
        if bytes.len() > DIRECT_LINE_LIMIT * 4 || is_ascii_ws(bytes[0]) || is_ascii_ws(bytes[bytes.len() - 1]) {
            return None;
        }
        for &b in bytes {
            if b == b'\r' || b == b'\n' {
                return None;
            }
            let Some(g) = font.get_ascii(b) else { continue };
            last_x = width;
            last_adv = g.metrics.advance;
            width += last_adv + spacing;
            if width > max_width || len >= DIRECT_LINE_LIMIT {
                return None;
            }
            buf[len].write(g);
            reserved |= g.reserved;
            len += 1;
        }
    } else {
        if raw.len() > DIRECT_LINE_LIMIT * 4
            || raw.starts_with(unicode::is_whitespace)
            || raw.ends_with(unicode::is_whitespace)
        {
            return None;
        }
        for c in raw.chars() {
            if matches!(c, '\r' | '\n')
                || (!c.is_ascii()
                    && (bidi::is_rtl(c)
                        || arabic::is_bare_mark(c)
                        || arabic::unshaped(c).is_some()
                        || (spacing != 0.0 && unicode::joins_previous(c))))
            {
                return None;
            }
            let Some(g) = font.get(c) else { continue };
            last_x = width;
            last_adv = g.metrics.advance;
            width += last_adv + spacing;
            if width > max_width || len >= DIRECT_LINE_LIMIT {
                return None;
            }
            buf[len].write(g);
            reserved |= g.reserved;
            len += 1;
        }
    }
    if !(width > 0.0 && width <= max_width) {
        return None;
    }
    let line_width = (width - spacing).max(0.0);
    let indent = if justify != 0.0 { (last_x + last_adv) * justify } else { 0.0 };
    let shift_x = (justify - h_align) * line_width;
    let left = translate_x + -h_align * line_width;
    let right = left + line_width;
    Some(DirectMetrics { len, indent, shift_x, bounds: [left, top, right, bottom], reserved })
}

// Keep only references while measuring. If the text wraps, no positioned
// glyphs have been allocated or cloned. Longer runs use general shaping.
fn single_line(text: &str, font: &FontStack, spacing: f64, max_width: f64) -> Option<(PositionedLine, f64)> {
    const LIMIT: usize = 32;
    if text.len() > LIMIT * 4 || text.starts_with(unicode::is_whitespace) || text.ends_with(unicode::is_whitespace) {
        return None;
    }
    let mut run: [MaybeUninit<&Rc<Glyph>>; LIMIT] = [const { MaybeUninit::uninit() }; LIMIT];
    let mut len = 0;
    let mut width = 0.0;
    for c in text.chars() {
        if matches!(c, '\r' | '\n')
            || (!c.is_ascii()
                && (bidi::is_rtl(c)
                    || arabic::is_bare_mark(c)
                    || arabic::unshaped(c).is_some()
                    || (spacing != 0.0 && unicode::joins_previous(c))))
        {
            return None;
        }
        let Some(g) = font.get(c) else { continue };
        width += g.metrics.advance + spacing;
        if width > max_width || len >= LIMIT {
            return None;
        }
        run[len].write(g);
        len += 1;
    }
    if !(width > 0.0 && width <= max_width) {
        return None;
    }
    let mut glyphs = Vec::with_capacity(len);
    let mut x = 0.0;
    for slot in &run[..len] {
        // SAFETY: `run[0..len]` were all initialized in the loop above.
        let g = unsafe { slot.assume_init() };
        glyphs.push(PositionedGlyph {
            x,
            y: SHAPING_DEFAULT_OFFSET,
            vertical: false,
            scale: 1.0,
            section: 0,
            metrics: g.metrics,
            tex: Tex::Glyph(g.clone()),
        });
        x += g.metrics.advance + spacing;
    }
    Some((PositionedLine { glyphs, line_offset: 0.0 }, (width - spacing).max(0.0)))
}

/// Scripts written without spaces: Thai, Lao, Burmese and Khmer.
fn unspaced(c: char) -> bool {
    matches!(c as u32, 0xe00..=0xeff | 0x1000..=0x109f | 0x1780..=0x17ff)
}

fn has_unspaced_run(chars: &[char]) -> bool {
    chars.array_windows().any(|&[a, b]| unspaced(a) && unspaced(b))
}

/// Indices of `chars` where `breaker` starts a word of `text` inside a script without spaces.
/// `offsets` are the places of `chars` in `text`.
fn word_starts(breaker: WordBreaker, text: &str, chars: &[char], offsets: impl Iterator<Item = usize>) -> Vec<usize> {
    let starts = breaker(text);
    let pairs = chars.array_windows().zip(offsets.skip(1)).enumerate();
    pairs
        .filter(|(_, ([before, after], offset))| {
            unspaced(*before)
                && unspaced(*after)
                && starts.binary_search(offset).is_ok()
                && text.split_at_checked(*offset).is_some_and(|(a, b)| !unicode::splits_syllable(a, b))
        })
        .map(|(i, _)| i + 1)
        .collect()
}

/// The [`WordBreaker`] of the `word-breaks` feature.
#[cfg(feature = "word-breaks")]
pub(super) fn dictionary_words(text: &str) -> Vec<usize> {
    // The word segmenter splits these scripts alike, but its dictionary for Chinese and Japanese adds 1.5 MB.
    icu_segmenter::LineSegmenter::new_dictionary(Default::default()).segment_str(text).collect()
}

/// The declared faces, if they can affect this text. Other labels keep the PBF fast path.
#[cfg(feature = "font-faces")]
fn faces_for<'a>(
    text: TextInput<'_>,
    glyphs: &'a Glyphs,
    default_font_stack: &str,
) -> Option<&'a super::opentype::Faces> {
    let faces = glyphs.faces.as_deref()?;
    let needs = |stack: &str, s: &str| faces.declares(stack, s) || faces.may_use_local(stack, s, glyphs.stack(stack));
    let affected = match text {
        TextInput::Plain(s) => needs(default_font_stack, s),
        TextInput::Formatted(fmt) => fmt
            .sections
            .iter()
            .filter(|s| s.image.is_none())
            .any(|s| needs(s.font_stack.as_deref().unwrap_or(default_font_stack), &s.text)),
    };
    affected.then_some(faces)
}

/// `shapeText`. `None` when nothing could be placed (no glyphs available).
#[expect(clippy::too_many_arguments)]
pub fn shape_text<'a>(
    text: impl Into<TextInput<'a>>,
    glyphs: &Glyphs,
    images: &crate::sprite::ImageMap,
    default_font_stack: &str,
    max_width: f64,
    line_height: f64,
    text_anchor: &str,
    text_justify: &str,
    spacing: f64,
    translate: [f64; 2],
    writing_mode: WritingMode,
    allow_vertical_placement: bool,
    layout_text_size: f64,
    layout_text_size_this_zoom: f64,
    line_breaking: LineBreaking,
) -> Option<Shaping> {
    let text = text.into();
    let empty = match text {
        TextInput::Plain(s) => s.is_empty(),
        TextInput::Formatted(f) => {
            f.sections.is_empty() || matches!(f.sections.as_slice(), [s] if s.image.is_none() && s.text.is_empty())
        }
    };
    if empty {
        return None;
    }
    // Reuse glyph lookups for a single unstyled LTR line.
    // The full path below handles wrapping, trimming, bidi, images and marks.
    #[cfg(feature = "font-faces")]
    let faces = faces_for(text, glyphs, default_font_stack);
    #[cfg(not(feature = "font-faces"))]
    let faces: Option<()> = None;
    // A single text section without an OpenType face or a loaded PBF
    // stack cannot produce a glyph, even after wrapping or bidi reordering.
    let plain = if faces.is_none() {
        match text {
            TextInput::Plain(s) => Some((s, glyphs.stack(default_font_stack)?)),
            TextInput::Formatted(f) => match f.sections.as_slice() {
                [s] if s.image.is_none() => {
                    let font = glyphs.stack(s.font_stack.as_deref().unwrap_or(default_font_stack))?;
                    s.scale.is_none_or(|v| v == 1.0).then_some((s.text.as_str(), font))
                }
                _ => None,
            },
        }
    } else {
        None
    };
    if writing_mode == WritingMode::Horizontal
        && spacing >= 0.0
        && let Some((raw, font)) = plain
        && (line_breaking == LineBreaking::GlJs || !raw.contains(line_breaks::is_mandatory))
        && let Some((mut line, width)) = single_line(raw, font, spacing, max_width)
    {
        let justify = justification(text_justify);
        justify_line(&mut line, None, justify);
        let mut shaping = Shaping {
            lines: vec![line],
            top: translate[1],
            bottom: translate[1],
            left: translate[0],
            right: translate[0],
            text: raw.to_owned(),
            icons_in_text: false,
            verticalizable: false,
        };
        align(&mut shaping, text_anchor, justify, line_height, width, line_height.max(0.0), line_height);
        return Some(shaping);
    }
    let section_count = match text {
        TextInput::Plain(_) => 1,
        TextInput::Formatted(f) => f.sections.len(),
    };
    let mut ctx = Ctx {
        sections: Vec::with_capacity(section_count),
        #[cfg(feature = "font-faces")]
        has_pbf: glyphs.url.is_some(),
    };
    let mut input = Tagged { chars: Vec::new(), section: Vec::new() };
    let push_text_chars = |raw: &str, stack: &str, font: Option<&FontStack>, chars: &mut Vec<char>| {
        chars.reserve(raw.len());
        // The alef of a lam-alef ligature the font lacks, held back until the marks of the lam
        // (the bare ones after the ligature) are out.
        let mut alef = None;
        for c in raw.chars() {
            if !arabic::is_bare_mark(c) {
                chars.extend(alef.take());
            }
            // A font without this presentation form (Cairo has no mark forms, Lateef none at all)
            // gets the unjoined letter, where GL JS draws nothing.
            match arabic::unshaped(c).filter(|_| {
                #[cfg(feature = "font-faces")]
                if faces.is_some_and(|f| f.covers(stack, c)) {
                    return false;
                }
                #[cfg(not(feature = "font-faces"))]
                let _ = stack;
                font.and_then(|f| f.get(c)).is_none()
            }) {
                Some((a, b)) => {
                    chars.push(a);
                    alef = b;
                }
                None => chars.push(c),
            }
        }
        chars.extend(alef);
    };
    match text {
        TextInput::Plain(raw) => {
            let font = glyphs.stack(default_font_stack);
            push_text_chars(raw, default_font_stack, font, &mut input.chars);
            ctx.sections.push(Section {
                scale: 1.0,
                valign: 1.0,
                kind: SectionKind::Text { font },
                #[cfg(feature = "scene-capture")]
                cell: None,
                #[cfg(feature = "font-faces")]
                stack: default_font_stack,
                #[cfg(feature = "font-faces")]
                local: None,
            });
            input.section.resize(input.chars.len(), 0);
        }
        TextInput::Formatted(fmt) => {
            let mut image_cp = 0xE000u32;
            for s in &fmt.sections {
                let valign = match s.vertical_align.as_deref() {
                    Some("top") => 0.0,
                    Some("center") => 0.5,
                    _ => 1.0,
                };
                let kind = match &s.image {
                    Some(img) if !img.name.is_empty() => {
                        // Each image takes a private-use code point.
                        let c = char::from_u32(image_cp).unwrap_or('\u{e000}');
                        image_cp += 1;
                        input.chars.push(c);
                        SectionKind::Image { image: images.get(&img.name) }
                    }
                    Some(_) => continue,
                    None => {
                        let stack = s.font_stack.as_deref().unwrap_or(default_font_stack);
                        let font = glyphs.stack(stack);
                        push_text_chars(&s.text, stack, font, &mut input.chars);
                        SectionKind::Text { font }
                    }
                };
                let scale = if matches!(kind, SectionKind::Image { .. }) {
                    1.0
                } else {
                    s.scale.filter(|&v| v != 0.0).unwrap_or(1.0)
                };
                ctx.sections.push(Section {
                    scale,
                    valign,
                    kind,
                    #[cfg(feature = "scene-capture")]
                    cell: None,
                    #[cfg(feature = "font-faces")]
                    stack: s.font_stack.as_deref().unwrap_or(default_font_stack),
                    #[cfg(feature = "font-faces")]
                    local: None,
                });
                input.section.resize(input.chars.len(), ctx.sections.len() - 1);
            }
        }
    }
    if input.chars.iter().all(|&c| unicode::is_whitespace(c)) {
        return None;
    }
    #[cfg(feature = "font-faces")]
    let local = faces.map(|faces| {
        let original = input.chars.iter().collect::<String>();
        let offsets = ctx.local_glyphs(&mut input, &original, faces, writing_mode == WritingMode::Vertical);
        (original, offsets)
    });
    if writing_mode == WritingMode::Vertical {
        let replacements = unicode::verticalize_punctuation(&input.chars);
        if glyphs.has_faces() {
            for (i, c) in input.chars.iter_mut().enumerate() {
                if !ctx.sections[input.section[i]].has_alternate() {
                    *c = replacements[i];
                }
            }
        } else {
            input.chars = replacements;
        }
    }
    #[cfg(feature = "font-faces")]
    let (original, offsets) = local.unzip();
    #[cfg(not(feature = "font-faces"))]
    let (original, offsets) = (None::<String>, None::<Vec<usize>>);
    // Keep the PBF string allocation out of the line breaker's temporary storage.
    let breaks = ctx.line_breaks(
        &input,
        spacing,
        max_width,
        layout_text_size,
        || match glyphs.word_breaker() {
            Some(breaker) if has_unspaced_run(&input.chars) => match (&original, offsets) {
                (Some(text), Some(offsets)) => word_starts(breaker, text, &input.chars, offsets.into_iter()),
                _ => {
                    let text: String = input.chars.iter().collect();
                    word_starts(breaker, &text, &input.chars, text.char_indices().map(|(i, _)| i))
                }
            },
            _ => Vec::new(),
        },
        line_breaking,
    );
    let text = original.unwrap_or_else(|| input.chars.iter().collect());
    let mut lines = Vec::with_capacity(breaks.len());
    if bidi::contains_rtl(&input.chars) {
        // Lines are broken in logical order, then each is put in the order it is drawn.
        for line in bidi::reorder_lines(&input.chars, &breaks) {
            let (chars, section) = line.into_iter().map(|(c, from)| (c, input.section[from])).unzip();
            lines.push(Tagged { chars, section });
        }
    } else if breaks.as_slice() == [input.chars.len()] {
        lines.push(input);
    } else {
        let mut start = 0;
        for b in breaks {
            lines.push(Tagged { chars: input.chars[start..b].to_vec(), section: input.section[start..b].to_vec() });
            start = b;
        }
        if start < input.chars.len() {
            lines.push(Tagged { chars: input.chars[start..].to_vec(), section: input.section[start..].to_vec() });
        }
    }
    let mut shaping = Shaping {
        lines: Vec::with_capacity(lines.len()),
        top: translate[1],
        bottom: translate[1],
        left: translate[0],
        right: translate[0],
        text,
        icons_in_text: false,
        verticalizable: false,
    };
    shape_lines(
        &mut shaping,
        &mut ctx,
        lines,
        line_height,
        text_anchor,
        text_justify,
        writing_mode,
        allow_vertical_placement,
        spacing,
        layout_text_size_this_zoom,
    );
    if shaping.lines.iter().all(|l| l.glyphs.is_empty()) {
        return None;
    }
    Some(shaping)
}

/// `shape_text` in character cells: the same line breaking and alignment, with the output's column
/// counts for advances. Rows are one em high. Text keeps its logical order, as terminals reorder it.
#[cfg(feature = "scene-capture")]
pub fn shape_cells<'a>(
    text: impl Into<TextInput<'a>>,
    cells: &crate::scene::TextCells,
    max_width: f64,
    text_anchor: &str,
    text_justify: &str,
    translate: [f64; 2],
    line_breaking: LineBreaking,
) -> Option<(Shaping, crate::scene::CellText)> {
    let text = text.into();
    let column = ONE_EM * cells.size[0] / cells.size[1];
    // One section for each column count.
    let sections = (0..=2)
        .map(|n| Section {
            scale: 1.0,
            valign: 1.0,
            kind: SectionKind::Text { font: None },
            cell: Some(Rc::new(Glyph {
                bitmap: Vec::new(),
                bw: 0,
                bh: 0,
                metrics: Metrics { width: 0.0, height: 0.0, left: 0.0, top: 0.0, advance: n as f64 * column },
                double: false,
                reserved: false,
            })),
            #[cfg(feature = "font-faces")]
            stack: "",
            #[cfg(feature = "font-faces")]
            local: None,
        })
        .collect();
    let mut ctx = Ctx {
        sections,
        #[cfg(feature = "font-faces")]
        has_pbf: false,
    };
    let mut parts: Vec<(&'a str, char, usize)> = Vec::new();
    let mut push_parts = |mut rest: &'a str| {
        for (len, columns) in (cells.measure)(rest) {
            let (part, tail) = rest.split_at(len);
            rest = tail;
            if let Some(c) = part.chars().next() {
                parts.push((part, c, usize::from(columns.min(2))));
            }
        }
    };
    match text {
        TextInput::Plain(raw) => push_parts(raw),
        TextInput::Formatted(fmt) => {
            for s in fmt.sections.iter().filter(|s| s.image.is_none()) {
                push_parts(s.text.as_str());
            }
        }
    }
    let trim = |parts: &[(&str, char, usize)]| {
        let space = |p: &(&str, char, usize)| unicode::is_whitespace(p.1);
        let end = parts.iter().rposition(|p| !space(p)).map_or(0, |i| i + 1);
        parts[..end].iter().position(|p| !space(p)).unwrap_or(end)..end
    };
    let parts = &parts[trim(&parts)];
    if parts.iter().all(|p| p.2 == 0) {
        return None;
    }
    let tagged = |parts: &[(&str, char, usize)]| Tagged {
        chars: parts.iter().map(|p| p.1).collect(),
        section: parts.iter().map(|p| p.2).collect(),
    };
    let mut lines = Vec::new();
    let mut out = crate::scene::CellText::default();
    let mut start = 0;
    for end in ctx.line_breaks(&tagged(parts), 0.0, max_width, ONE_EM, Vec::new, line_breaking) {
        let line = &parts[start..end];
        start = end;
        let line = &line[trim(line)];
        let width = line.iter().map(|p| p.2).sum();
        out.width = out.width.max(width);
        out.lines.push((line.iter().filter(|p| p.2 > 0).map(|p| p.0).collect(), width));
        lines.push(tagged(line));
    }
    let mut shaping = Shaping {
        lines: Vec::with_capacity(lines.len()),
        top: translate[1],
        bottom: translate[1],
        left: translate[0],
        right: translate[0],
        text: parts.iter().map(|p| p.0).collect(),
        icons_in_text: false,
        verticalizable: false,
    };
    let mode = WritingMode::Horizontal;
    shape_lines(&mut shaping, &mut ctx, lines, ONE_EM, text_anchor, text_justify, mode, false, 0.0, ONE_EM);
    Some((shaping, out))
}

#[expect(clippy::too_many_arguments)]
fn shape_lines(
    shaping: &mut Shaping,
    ctx: &mut Ctx,
    lines: Vec<Tagged>,
    line_height: f64,
    text_anchor: &str,
    text_justify: &str,
    writing_mode: WritingMode,
    allow_vertical_placement: bool,
    spacing: f64,
    layout_text_size_this_zoom: f64,
) {
    let (mut x, mut y) = (0.0, 0.0);
    let (mut max_line_length, mut max_line_height): (f64, f64) = (0.0, 0.0);
    let justify = justification(text_justify);
    let size_factor = ONE_EM / layout_text_size_this_zoom;
    for mut line in lines {
        line.trim();
        let line_max_scale = line.section.iter().map(|&s| ctx.sections[s].scale).fold(0.0, f64::max);
        let mut positioned = PositionedLine::default();
        let mut image_offset: f64 = 0.0;
        if line.chars.is_empty() {
            y += line_height;
            shaping.lines.push(positioned);
            continue;
        }
        positioned.glyphs.reserve_exact(line.chars.len());
        // calculateLineContentSize
        let max_image = |k: usize| {
            line.section.iter().filter_map(|&s| ctx.sections[s].image().map(|i| display_size(i)[k])).fold(0.0, f64::max)
        };
        let content_height = (line_max_scale * ONE_EM).max(max_image(1) * size_factor);
        let content_width = (line_max_scale * ONE_EM).max(max_image(0) * size_factor);
        let line_verticals = (writing_mode == WritingMode::Vertical && !allow_vertical_placement)
            .then(|| line_verticals(&mut line, &ctx.sections));
        // The last glyph that is not a bare mark, which the marks after it are centered on.
        let mut base: Option<usize> = None;
        for i in 0..line.chars.len() {
            let c = line.chars[i];
            let si = line.section[i];
            let vertical = match &line_verticals {
                Some(v) => v[i],
                None => is_line_vertical(writing_mode, allow_vertical_placement, c),
            };
            if matches!(ctx.sections[si].kind, SectionKind::Image { .. }) {
                shaping.icons_in_text = true;
                ctx.sections[si].scale *= size_factor;
            }
            let section = &ctx.sections[si];
            let (tex, metrics, baseline_offset) = match section.kind {
                SectionKind::Text { .. } => {
                    let Some(g) = section.glyph(c, vertical) else { continue };
                    let offset = if vertical {
                        content_width - section.scale * ONE_EM
                    } else {
                        (content_height - section.scale * ONE_EM) * section.valign
                    };
                    (Tex::Glyph(g.clone()), g.metrics, offset)
                }
                SectionKind::Image { image } => {
                    let Some(img) = image else { continue };
                    let size = display_size(img);
                    let metrics = Metrics {
                        width: size[0],
                        height: size[1],
                        left: IMAGE_PADDING,
                        top: -BORDER as f64,
                        advance: if vertical { size[1] } else { size[0] },
                    };
                    let offset = if vertical {
                        content_width - size[1] * section.scale
                    } else {
                        (content_height - size[1] * section.scale) * section.valign
                    };
                    image_offset = image_offset
                        .max((if vertical { size[0] } else { size[1] }) * section.scale - ONE_EM * line_max_scale);
                    (Tex::Image(img.clone()), metrics, offset)
                }
            };
            let is_image = matches!(tex, Tex::Image(_));
            // A bare mark (one the font has no presentation form for, or one written on the lam of a
            // lam-alef ligature) has no anchor, as PBF glyphs carry no GPOS: centered over its letter
            // with no advance, as HarfBuzz places marks without GPOS.
            if let Some(b) = base.filter(|_| !vertical && arabic::is_bare_mark(c)) {
                let b = &positioned.glyphs[b];
                let center = b.x + (b.metrics.left + b.metrics.width / 2.0) * b.scale;
                positioned.glyphs.push(PositionedGlyph {
                    x: center - (metrics.left + metrics.width / 2.0) * section.scale,
                    y: y + SHAPING_DEFAULT_OFFSET + baseline_offset,
                    vertical,
                    scale: section.scale,
                    section: section.paint_index(si),
                    metrics,
                    tex,
                });
                continue;
            }
            // Letter spacing goes between letters, not between a letter and its marks.
            if base.is_some() && !vertical && !is_image && unicode::joins_previous(c) {
                x -= spacing;
            }
            base = Some(positioned.glyphs.len());
            positioned.glyphs.push(PositionedGlyph {
                x,
                y: y + SHAPING_DEFAULT_OFFSET + baseline_offset,
                vertical,
                scale: section.scale,
                section: section.paint_index(si),
                metrics,
                tex,
            });
            if vertical {
                shaping.verticalizable = true;
                x += (if is_image { metrics.advance } else { ONE_EM }) * section.scale + spacing;
            } else {
                x += metrics.advance * section.scale + spacing;
            }
        }
        if !positioned.glyphs.is_empty() {
            max_line_length = max_line_length.max(x - spacing);
            justify_line(&mut positioned, base, justify);
        }
        x = 0.0;
        positioned.line_offset = image_offset.max((line_max_scale - 1.0) * ONE_EM);
        let current_line_height = line_height * line_max_scale + image_offset;
        y += current_line_height;
        max_line_height = max_line_height.max(current_line_height);
        shaping.lines.push(positioned);
    }
    align(shaping, text_anchor, justify, line_height, max_line_length, max_line_height, y);
}

fn align(
    shaping: &mut Shaping,
    text_anchor: &str,
    justify: f64,
    line_height: f64,
    max_line_length: f64,
    max_line_height: f64,
    y: f64,
) {
    let n_lines = shaping.lines.len();
    let (h_align, v_align) = anchor_alignment(text_anchor);
    // align()
    let shift_x = (justify - h_align) * max_line_length;
    let shift_y = if max_line_height != line_height {
        -y * v_align - SHAPING_DEFAULT_OFFSET
    } else {
        -v_align * n_lines as f64 * line_height + 0.5 * line_height
    };
    for g in shaping.lines.iter_mut().flat_map(|l| l.glyphs.iter_mut()) {
        g.x += shift_x;
        g.y += shift_y;
    }
    shaping.top += -v_align * y;
    shaping.bottom = shaping.top + y;
    shaping.left += -h_align * max_line_length;
    shaping.right = shaping.left + max_line_length;
}

/// `isLineVertical`.
fn is_line_vertical(mode: WritingMode, allow_vertical_placement: bool, c: char) -> bool {
    !(mode != WritingMode::Vertical
        || (!allow_vertical_placement && !unicode::has_upright_vertical_orientation(c))
        || (allow_vertical_placement && (unicode::is_whitespace(c) || unicode::is_arabic(c))))
}

/// `runIsUpright`: numbers (with symbols) and short uppercase codes stand upright.
fn run_is_upright(run: &[char]) -> bool {
    let number = run.iter().any(|&c| unicode::is_decimal_digit(c))
        && run.iter().all(|&c| unicode::is_decimal_digit(c) || unicode::is_symbol_or_punctuation(c));
    let code = run.len() <= 3 && run.iter().all(|&c| unicode::is_uppercase_letter(c) || unicode::is_decimal_digit(c));
    number || code
}

fn upright_in_run(c: char) -> bool {
    (unicode::is_decimal_digit(c) || unicode::is_uppercase_letter(c)) && !unicode::is_arabic(c)
}

/// `determineLineVerticals` (line labels): which characters stand upright, replacing
/// punctuation surrounded by upright characters with its vertical form.
fn line_verticals(line: &mut Tagged, sections: &[Section]) -> Vec<bool> {
    let cps = &line.chars;
    let mut verticals: Vec<bool> = cps.iter().map(|&c| unicode::has_upright_vertical_orientation(c)).collect();
    let is_image = |i: usize| matches!(sections[line.section[i]].kind, SectionKind::Image { .. });
    let run_char = |v: &[bool], i: usize| !v[i] && !unicode::is_whitespace(cps[i]) && !is_image(i);
    let mut start = 0;
    while start < cps.len() {
        if !run_char(&verticals, start) {
            start += 1;
            continue;
        }
        let mut end = start;
        while end + 1 < cps.len() && run_char(&verticals, end + 1) {
            end += 1;
        }
        let run = &cps[start..=end];
        let upright = run_is_upright(run);
        let punctuation = run.iter().copied().all(unicode::is_symbol_or_punctuation);
        let sideways = !upright && run.iter().copied().any(unicode::has_rotated_vertical_orientation);
        for i in start..=end {
            verticals[i] = (upright && upright_in_run(cps[i]))
                || (sections[line.section[i]].has_alternate()
                    && (punctuation || (!sideways && !unicode::has_rotated_vertical_orientation(cps[i]))));
        }
        start = end + 1;
    }
    // verticalizeSurroundedPunctuation
    for (i, c) in line.chars.iter_mut().enumerate() {
        if verticals[i] {
            continue;
        }
        let Some(v) = unicode::verticalized(*c) else { continue };
        if (i == 0 || verticals[i - 1]) && (i == verticals.len() - 1 || verticals[i + 1]) {
            verticals[i] = true;
            if !sections[line.section[i]].has_alternate() {
                *c = v;
            }
        }
    }
    verticals
}

#[derive(Clone)]
pub struct PositionedIcon {
    pub image: Rc<StyleImage>,
    pub top: f64,
    pub bottom: f64,
    pub left: f64,
    pub right: f64,
    pub collision_padding: Option<[f64; 4]>,
}

/// `shapeIcon`.
pub fn shape_icon(image: Rc<StyleImage>, offset: [f64; 2], anchor: &str) -> PositionedIcon {
    let (h, v) = anchor_alignment(anchor);
    let size = display_size(&image);
    let x1 = offset[0] - size[0] * h;
    let y1 = offset[1] - size[1] * v;
    PositionedIcon { image, top: y1, bottom: y1 + size[1], left: x1, right: x1 + size[0], collision_padding: None }
}

/// `applyTextFit`: the icon box `[x1, y1, x2, y2]` honoring `textFitWidth/Height`.
pub fn apply_text_fit(icon: &PositionedIcon) -> [f64; 4] {
    let (mut left, mut top) = (icon.left, icon.top);
    let (mut width, mut height) = (icon.right - left, icon.bottom - top);
    let c = icon.image.content.unwrap_or([0.0; 4]);
    let (cw, ch) = (c[2] - c[0], c[3] - c[1]);
    let fit_w = icon.image.text_fit_width.as_deref().unwrap_or("stretchOrShrink");
    let fit_h = icon.image.text_fit_height.as_deref().unwrap_or("stretchOrShrink");
    let ratio = cw / ch;
    if fit_h == "proportional" {
        if (fit_w == "stretchOnly" && width / height < ratio) || fit_w == "proportional" {
            let w = (height * ratio).ceil();
            left *= w / width;
            width = w;
        }
    } else if fit_w == "proportional" && fit_h == "stretchOnly" && ratio != 0.0 && width / height > ratio {
        let h = (width / ratio).ceil();
        top *= h / height;
        height = h;
    }
    [left, top, left + width, top + height]
}

/// `fitIconToText`: sizes the icon so that, once drawn at `icon_size`, its content covers the text
/// plus `padding`. The icon is scaled by `icon-size` and the text is not, so the text extent and the
/// padding are divided by `icon_size` (`offset` is already in icon units).
pub fn fit_icon_to_text(
    icon: &PositionedIcon,
    text: &Shaping,
    fit: &str,
    padding: [f64; 4],
    offset: [f64; 2],
    font_scale: f64,
    icon_size: f64,
) -> PositionedIcon {
    let (text_scale, padding) = if icon_size > 0.0 {
        (font_scale / icon_size, padding.map(|p| p * (1.0 / icon_size)))
    } else {
        (font_scale, padding)
    };
    let image = icon.image.clone();
    let size = display_size(&image);
    let collision_padding = image.content.map(|c| {
        let r = image.pixel_ratio;
        [c[0] / r, c[1] / r, size[0] - c[2] / r, size[1] - c[3] / r]
    });
    let (tl, tr) = (text.left * text_scale, text.right * text_scale);
    let (left, right) = if fit == "width" || fit == "both" {
        (offset[0] + tl - padding[3], offset[0] + tr + padding[1])
    } else {
        let l = offset[0] + (tl + tr - size[0]) / 2.0;
        (l, l + size[0])
    };
    let (tt, tb) = (text.top * text_scale, text.bottom * text_scale);
    let (top, bottom) = if fit == "height" || fit == "both" {
        (offset[1] + tt - padding[0], offset[1] + tb + padding[2])
    } else {
        let t = offset[1] + (tt + tb - size[1]) / 2.0;
        (t, t + size[1])
    };
    PositionedIcon { image, top, right, bottom, left, collision_padding }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A font with bare Arabic letters and marks but none of their presentation forms.
    fn glyphs() -> Glyphs {
        let mut glyphs = Glyphs::new(None);
        for (c, width, advance) in [('\u{0645}', 18.0, 20.0), ('\u{062f}', 10.0, 12.0), ('\u{064e}', 6.0, 0.0)] {
            glyphs.insert("f", c, Metrics { width, height: 10.0, left: 1.0, top: 0.0, advance });
        }
        glyphs
    }

    #[test]
    fn shaped_labels_stay_within_the_budget() {
        let cache = Shaped::default();
        let shaping = |text: &str| Shaping {
            lines: vec![PositionedLine { glyphs: Vec::with_capacity(16), line_offset: 0. }],
            top: 0.,
            bottom: 0.,
            left: 0.,
            right: 0.,
            text: text.into(),
            icons_in_text: false,
            verticalizable: false,
        };
        let key = |n: u64| ShapeKey {
            font: "Test",
            anchor: "center",
            justify: "center",
            numbers: [n; 5],
            vertical: false,
            allow_vertical: false,
            line_breaking: LineBreaking::GlJs,
        };
        let mut most = 0;
        for i in 0..10_000 {
            let (text, n) = (format!("label {i}"), i % 5);
            let made = cache.get(key(n), &text, || Some(shaping(&text))).unwrap();
            assert_eq!(made.text, text);
            let (styles, labels, bytes) = cache.stats();
            assert!(styles <= 5 && bytes <= Shaped::MAX_BYTES);
            most = most.max(labels);
        }
        // None repeated, so it soon stopped storing them.
        assert!((100..5_000).contains(&most));
        assert_eq!(cache.stats(), (0, 0, 0));
        // It tries again later, and keeps a set of labels that does repeat.
        for i in 0..200_000 {
            let text = format!("label {}", i % 50);
            cache.get(key(0), &text, || Some(shaping(&text)));
        }
        assert_eq!(cache.stats().1, 50);
        cache.get(key(9), "kept", || None);
        assert!(cache.get(key(9), "kept", || panic!("shaped twice")).is_none());
    }

    #[test]
    fn single_line_matches_section_layout() {
        let mut glyphs = glyphs();
        for c in "秋葉原 A".chars() {
            glyphs.insert("f", c, Metrics { advance: if c.is_ascii() { 8.0 } else { 24.0 }, ..Metrics::default() });
        }
        let font = glyphs.stack("f").unwrap();
        assert!(single_line("秋葉原", font, 0., 72.).is_some());
        assert!(single_line("秋葉原", font, 0., 71.).is_none());
        assert!(single_line(&"A".repeat(32), font, 0., 512.).is_some());
        assert!(single_line(&"A".repeat(33), font, 0., 512.).is_none());
        for text in ["", "?", " 秋", "葉 ", "A\n原", "A\r原", "Aم"] {
            assert!(single_line(text, font, 0., 120.).is_none());
        }
        for (anchor, justify) in [("left", "right"), ("center", "center"), ("bottom-right", "left")] {
            let shape = |text: &Formatted| {
                shape_text(
                    text,
                    &glyphs,
                    &crate::sprite::ImageMap::default(),
                    "f",
                    120.,
                    28.8,
                    anchor,
                    justify,
                    0.75,
                    [2., -3.],
                    WritingMode::Horizontal,
                    false,
                    12.,
                    12.,
                    LineBreaking::GlJs,
                )
                .unwrap()
            };
            // A second section forces general shaping. The missing '?' contributes no advance.
            let mut text = Formatted::from("秋葉原 ?A".to_owned());
            let fast = shape(&text);
            let mut section = text.sections[0].clone();
            section.text.clear();
            text.sections.push(section);
            let full = shape(&text);
            let bounds = |s: &Shaping| [s.left, s.top, s.right, s.bottom];
            assert_eq!(bounds(&fast), bounds(&full));
            assert_eq!(fast.text, full.text);
            let positions = |s: &Shaping| s.lines[0].glyphs.iter().map(|g| (g.x, g.y, g.section)).collect::<Vec<_>>();
            assert_eq!(positions(&fast), positions(&full));
        }
    }

    fn shape(text: &str, anchor: &str, justify: &str) -> Shaping {
        let text = Formatted::from(arabic::shape(text).into_owned());
        let size = 24.0;
        shape_text(
            &text,
            &glyphs(),
            &crate::sprite::ImageMap::default(),
            "f",
            f64::INFINITY,
            ONE_EM * 1.2,
            anchor,
            justify,
            0.0,
            [0.0, 0.0],
            WritingMode::Horizontal,
            false,
            size,
            size,
            LineBreaking::GlJs,
        )
        .unwrap()
    }

    #[test]
    fn lam_alef_fallback_keeps_marks_on_the_lam() {
        let mut glyphs = glyphs();
        for c in ['\u{0644}', '\u{0627}'] {
            glyphs.insert("f", c, Metrics { width: 4.0, height: 10.0, left: 1.0, top: 0.0, advance: 6.0 });
        }
        // لَا without the ligature: alef, lam, then the fatha centered on the lam.
        let text = Formatted::from(arabic::shape("\u{0644}\u{064e}\u{0627}").into_owned());
        let shaping = shape_text(
            &text,
            &glyphs,
            &crate::sprite::ImageMap::default(),
            "f",
            f64::INFINITY,
            ONE_EM * 1.2,
            "left",
            "left",
            0.0,
            [0.0, 0.0],
            WritingMode::Horizontal,
            false,
            24.0,
            24.0,
            LineBreaking::GlJs,
        )
        .unwrap();
        let line = &shaping.lines[0].glyphs;
        let center = |g: &PositionedGlyph| g.x + g.metrics.left + g.metrics.width / 2.0;
        assert_eq!(line.len(), 3);
        assert_eq!((line[0].x, line[1].x), (0.0, 6.0));
        assert_eq!(center(&line[2]), center(&line[1]));
    }

    #[test]
    fn fallback_mark_does_not_move_the_line() {
        // مَد: the fatha falls back to a bare mark and follows the meem, which is drawn last.
        for (anchor, justify) in [("right", "right"), ("center", "center"), ("left", "left")] {
            let marked = shape("\u{0645}\u{064e}\u{062f}", anchor, justify);
            let plain = shape("\u{0645}\u{062f}", anchor, justify);
            let (marked, plain) = (&marked.lines[0].glyphs, &plain.lines[0].glyphs);
            assert_eq!(marked.len(), 3);
            // Dal and meem stand where they do without the mark.
            assert_eq!((marked[0].x, marked[1].x), (plain[0].x, plain[1].x), "{anchor}");
            // The mark is centered on the meem.
            let center = |g: &PositionedGlyph| g.x + g.metrics.left + g.metrics.width / 2.0;
            assert_eq!(center(&marked[2]), center(&marked[1]), "{anchor}");
        }
    }

    fn latin_cjk_glyphs() -> Glyphs {
        let mut glyphs = Glyphs::new(None);
        for c in (0x20u8..=0x7eu8).map(char::from) {
            glyphs.insert("f", c, Metrics { width: 8.0, height: 14.0, left: 1.0, top: 12.0, advance: 10.0 });
        }
        for c in "東京都渋谷区北海道札幌市中央区日本語テスト（）".chars() {
            glyphs.insert("f", c, Metrics { width: 22.0, height: 22.0, left: 1.0, top: 18.0, advance: 24.0 });
        }
        glyphs
    }

    fn make_image(w: usize, h: usize, pixel_ratio: f64) -> Rc<StyleImage> {
        StyleImage::solid_for_test(w, h, pixel_ratio)
    }

    fn text_sec(s: &str) -> crate::expression::value::FormattedSection {
        Formatted::from(s.to_owned()).sections.pop().unwrap()
    }

    fn img_sec(name: &str, available: bool, valign: Option<&str>) -> crate::expression::value::FormattedSection {
        let mut s = Formatted::from(String::new()).sections.pop().unwrap();
        s.image = Some(std::sync::Arc::new(crate::expression::value::ResolvedImage::new(name, available)));
        s.vertical_align = valign.map(str::to_owned);
        s
    }

    fn line_glyph_counts(s: &Shaping) -> Vec<usize> {
        s.lines.iter().map(|l| l.glyphs.len()).collect()
    }

    #[test]
    fn shape_text_returns_none_for_null_empty_whitespace_and_missing() {
        let g = latin_cjk_glyphs();
        let images = crate::sprite::ImageMap::default();
        let run = |fmt: &Formatted| {
            shape_text(
                fmt,
                &g,
                &images,
                "f",
                240.0,
                ONE_EM * 1.2,
                "center",
                "center",
                0.0,
                [0.0, 0.0],
                WritingMode::Horizontal,
                false,
                24.0,
                24.0,
                LineBreaking::GlJs,
            )
        };
        assert!(run(&Formatted::new(vec![])).is_none());
        assert!(run(&Formatted::from(String::new())).is_none());
        assert!(run(&Formatted::from("   ".to_owned())).is_none());
        assert!(run(&Formatted::from("\n\n\t ".to_owned())).is_none());
        // Code points absent from the font stack yield no positioned glyphs.
        assert!(run(&Formatted::from("\u{2603}\u{2604}".to_owned())).is_none());
        // Empty or unresolved image section yields None.
        assert!(run(&Formatted::new(vec![img_sec("", false, None)])).is_none());
        assert!(run(&Formatted::new(vec![img_sec("missing", false, None)])).is_none());
    }

    #[test]
    fn unicode_line_breaking_picks_even_lines_without_forbidden_starts() {
        let mut g = Glyphs::default();
        let texts = ["ロボット", "江東区3丁目", "AB\u{200b}CD EF", "A\u{2028}B"];
        for c in texts.iter().flat_map(|t| t.chars()) {
            g.insert("f", c, Metrics { advance: 24.0, ..Metrics::default() });
        }
        let images = crate::sprite::ImageMap::default();
        let lines = |text: &str, max_width: f64, mode| {
            let text = Formatted::from(text.to_owned());
            let shaping = shape_text(
                &text,
                &g,
                &images,
                "f",
                max_width,
                28.8,
                "center",
                "center",
                0.0,
                [0.0; 2],
                WritingMode::Horizontal,
                false,
                24.0,
                24.0,
                mode,
            );
            line_glyph_counts(&shaping.unwrap())
        };
        use LineBreaking::{GlJs, Unicode};
        // ロボ|ット starts a line with a small kana. ロ|ボッ|ト does not.
        assert_eq!(lines(texts[0], 48.0, GlJs), [2, 2]);
        assert_eq!(lines(texts[0], 48.0, Unicode), [1, 2, 1]);
        // The number stays with 丁目.
        assert_eq!(lines(texts[1], 72.0, Unicode), [3, 3]);
        // Zero width spaces are preferred to other breaks between words.
        assert_eq!(lines(texts[2], 96.0, Unicode), [3, 5]);
        // The separator breaks a line that would fit.
        assert_eq!(lines(texts[3], 240.0, GlJs).len(), 1);
        assert_eq!(lines(texts[3], 240.0, Unicode).len(), 2);
    }

    #[test]
    fn word_starts_ignores_invalid_cluster_offsets() {
        let text = "กขค";
        let starts = word_starts(|_| vec![1, usize::MAX], text, &['ก', 'ข', 'ค'], [0, 1, usize::MAX].into_iter());
        assert!(starts.is_empty());
    }

    #[test]
    fn word_breaker_wraps_scripts_without_spaces() {
        // The words of "โรงพยาบาล รามาธิบดี" and "😀โรงเรียนABC", with one break inside the Latin run.
        fn words(text: &str) -> Vec<usize> {
            let found = ["พยาบาล", "ธิบดี", "เรียน", "BC"].iter().filter_map(|w| text.find(w));
            found.collect()
        }
        let texts = ["โรงพยาบาลรามาธิบดี", "😀โรงเรียนABC", "ABCABC"];
        let mut g = Glyphs::default();
        for c in texts.iter().flat_map(|t| t.chars()) {
            g.insert("f", c, Metrics { advance: 24.0, ..Metrics::default() });
        }
        let images = crate::sprite::ImageMap::default();
        for mode in [LineBreaking::GlJs, LineBreaking::Unicode] {
            let mut lines = |text: &str, max_width: f64, breaker| {
                g.set_word_breaker(breaker);
                let (center, horizontal) = ("center", WritingMode::Horizontal);
                let shaping = shape_text(
                    TextInput::Plain(text),
                    &g,
                    &images,
                    "f",
                    max_width,
                    28.8,
                    center,
                    center,
                    0.0,
                    [0.0; 2],
                    horizontal,
                    false,
                    24.0,
                    24.0,
                    mode,
                );
                line_glyph_counts(&shaping.unwrap())
            };
            let default = if cfg!(feature = "word-breaks") { vec![3, 6, 9] } else { vec![18] };
            assert_eq!(lines(texts[0], 192.0, None), default);
            assert_eq!(lines(texts[0], 192.0, Some(words)), [3, 10, 5]);
            // Never before a vowel sign.
            let everywhere: fn(&str) -> Vec<usize> = |text| (0..text.len()).collect();
            assert_eq!(lines("โรพิรง", 96.0, Some(everywhere)), [4, 2]);
            // Only the breaks inside such a script count, after a character of two UTF-16 units too.
            assert_eq!(lines(texts[1], 120.0, Some(words)), [4, 8]);
            assert_eq!(lines(texts[2], 72.0, Some(words)), [6]);
            // A label that fits is not split, nor does it ask.
            assert_eq!(lines(texts[0], 480.0, Some(|_| panic!("asked"))), [18]);
        }
    }

    #[test]
    fn shape_text_breaks_before_opening_bracket() {
        let g = latin_cjk_glyphs();
        let images = crate::sprite::ImageMap::default();
        // "Hello(World)" = 12 chars * 10 = 120 > max_width 80 -> breaks before '(' into "Hello" (5) and "(World)" (7).
        let s = shape_text(
            &Formatted::from("Hello(World)".to_owned()),
            &g,
            &images,
            "f",
            80.0,
            ONE_EM * 1.2,
            "center",
            "center",
            0.0,
            [0.0, 0.0],
            WritingMode::Horizontal,
            false,
            24.0,
            24.0,
            LineBreaking::GlJs,
        )
        .unwrap();
        assert_eq!(line_glyph_counts(&s), vec![5, 7]);

        // Trailing '(' at the end of the string must not cause a break before it.
        let trailing = shape_text(
            &Formatted::from("Hello(".to_owned()),
            &g,
            &images,
            "f",
            40.0,
            ONE_EM * 1.2,
            "center",
            "center",
            0.0,
            [0.0, 0.0],
            WritingMode::Horizontal,
            false,
            24.0,
            24.0,
            LineBreaking::GlJs,
        )
        .unwrap();
        assert_eq!(line_glyph_counts(&trailing), vec![6]);

        // Breaking at space is preferred over breaking inside "(abc)" due to bracket penalties.
        let paren = shape_text(
            &Formatted::from("(abc) defgh".to_owned()),
            &g,
            &images,
            "f",
            70.0,
            ONE_EM * 1.2,
            "center",
            "center",
            0.0,
            [0.0, 0.0],
            WritingMode::Horizontal,
            false,
            24.0,
            24.0,
            LineBreaking::GlJs,
        )
        .unwrap();
        assert_eq!(line_glyph_counts(&paren), vec![5, 5]);
    }

    #[test]
    fn shape_text_prefers_zero_width_space_over_ideographic_breaks() {
        let g = latin_cjk_glyphs();
        let images = crate::sprite::ImageMap::default();
        // 8 CJK chars (width 192), max_width 120:
        // Without ZWSP -> balanced 4 + 4 split ("北海道札" / "幌市中央").
        let plain = shape_text(
            &Formatted::from("北海道札幌市中央".to_owned()),
            &g,
            &images,
            "f",
            120.0,
            ONE_EM * 1.2,
            "center",
            "center",
            0.0,
            [0.0, 0.0],
            WritingMode::Horizontal,
            false,
            24.0,
            24.0,
            LineBreaking::GlJs,
        )
        .unwrap();
        assert_eq!(line_glyph_counts(&plain), vec![4, 4]);

        // With ZWSP after "北海道" -> ideographic break carries +150 penalty, so ZWSP wins: 3 + 5.
        let zwsp = shape_text(
            &Formatted::from("北海道\u{200b}札幌市中央".to_owned()),
            &g,
            &images,
            "f",
            120.0,
            ONE_EM * 1.2,
            "center",
            "center",
            0.0,
            [0.0, 0.0],
            WritingMode::Horizontal,
            false,
            24.0,
            24.0,
            LineBreaking::GlJs,
        )
        .unwrap();
        assert_eq!(line_glyph_counts(&zwsp), vec![3, 5]);

        // Latin word with ZWSP breaks at ZWSP when exceeding max_width.
        let latin = shape_text(
            &Formatted::from("Super\u{200b}market".to_owned()),
            &g,
            &images,
            "f",
            70.0,
            ONE_EM * 1.2,
            "center",
            "center",
            0.0,
            [0.0, 0.0],
            WritingMode::Horizontal,
            false,
            24.0,
            24.0,
            LineBreaking::GlJs,
        )
        .unwrap();
        assert_eq!(line_glyph_counts(&latin), vec![5, 6]);
    }

    #[test]
    fn trim_keeps_characters_and_sections_aligned() {
        let mut line = Tagged { chars: "\u{feff}  A東 \t".chars().collect(), section: vec![0, 0, 1, 1, 2, 2, 3] };
        line.trim();
        assert_eq!(line.chars, ['A', '東']);
        assert_eq!(line.section, [1, 2]);
    }

    #[test]
    fn letter_spacing_keeps_marks_with_their_letter() {
        // Thai: a letter, a tone mark with no advance, sara am and the letter again.
        let mut g = Glyphs::new(None);
        for (c, advance) in [('น', 10.0), ('\u{e49}', 0.0), ('\u{e33}', 8.0)] {
            g.insert("f", c, Metrics { width: 10.0, height: 10.0, left: 0.0, top: 0.0, advance });
        }
        let images = crate::sprite::ImageMap::default();
        for breaking in [LineBreaking::GlJs, LineBreaking::Unicode] {
            let shaping = shape_text(
                &Formatted::from("น\u{e49}\u{e33}น".to_owned()),
                &g,
                &images,
                "f",
                34.0,
                ONE_EM,
                "top-left",
                "left",
                3.0,
                [0.0, 0.0],
                WritingMode::Horizontal,
                false,
                24.0,
                24.0,
                breaking,
            )
            .unwrap();
            assert_eq!(shaping.lines.len(), 1);
            let x: Vec<f64> = shaping.lines[0].glyphs.iter().map(|g| g.x).collect();
            assert_eq!(x, [0.0, 10.0, 10.0, 21.0]);
            assert_eq!(shaping.right - shaping.left, 31.0);
        }
    }

    #[test]
    fn shape_text_linebreak_and_newlines_in_middle() {
        let g = latin_cjk_glyphs();
        let images = crate::sprite::ImageMap::default();
        let lh = ONE_EM * 1.2;
        let shape = |text: &str, max_width: f64, anchor: &str, justify: &str, breaking: LineBreaking| {
            shape_text(
                &Formatted::from(text.to_owned()),
                &g,
                &images,
                "f",
                max_width,
                lh,
                anchor,
                justify,
                0.0,
                [0.0, 0.0],
                WritingMode::Horizontal,
                false,
                24.0,
                24.0,
                breaking,
            )
            .unwrap()
        };
        let run = |text: &str, max_width: f64, anchor: &str, justify: &str| {
            shape(text, max_width, anchor, justify, LineBreaking::GlJs)
        };

        // Explicit newline forces a break even with infinite max_width.
        let forced = run("abc\ndef", f64::INFINITY, "center", "center");
        assert_eq!(line_glyph_counts(&forced), vec![3, 3]);
        assert!((forced.bottom - forced.top - 2.0 * lh).abs() < 1e-9);

        // Double newline in the middle preserves an empty middle line (`newlines-in-middle`).
        let middle = run("foo\n\nbar", f64::INFINITY, "center", "center");
        assert_eq!(line_glyph_counts(&middle), vec![3, 0, 3]);
        assert!((middle.bottom - middle.top - 3.0 * lh).abs() < 1e-9);
        assert!((middle.lines[2].glyphs[0].y - middle.lines[0].glyphs[0].y - 2.0 * lh).abs() < 1e-9);

        // Whitespace-only line between newlines also stays empty.
        let middle_ws = run("foo\n  \nbar", f64::INFINITY, "center", "center");
        assert_eq!(line_glyph_counts(&middle_ws), vec![3, 0, 3]);

        // Outer blank lines take up space, as with `\n` between a missing and a present name.
        for breaking in [LineBreaking::GlJs, LineBreaking::Unicode] {
            let outer = shape("\n  foo  \n\n", 40.0, "top-left", "left", breaking);
            assert_eq!(line_glyph_counts(&outer), vec![0, 3, 0]);
            assert!((outer.bottom - outer.top - 3.0 * lh).abs() < 1e-9);
            assert!((outer.left - 0.0).abs() < 1e-9 && (outer.right - 30.0).abs() < 1e-9);
        }

        // Hyphen and slash break opportunities wrap cleanly.
        let hyphen = run("north-south", 70.0, "center", "center");
        assert_eq!(line_glyph_counts(&hyphen), vec![6, 5]);
        let slash = run("alpha/beta", 70.0, "center", "center");
        assert_eq!(line_glyph_counts(&slash), vec![6, 4]);
    }

    #[test]
    fn shape_text_inline_images_horizontal_and_vertical() {
        let g = latin_cjk_glyphs();
        let mut images = crate::sprite::ImageMap::default();
        // Display size: [20, 16] at 2x (40x32 px) and tall [16, 36] at 1x.
        images.insert("wide".into(), make_image(40, 32, 2.0));
        images.insert("tall".into(), make_image(16, 36, 1.0));

        // Horizontal: text + tall image + text at text-size 24 (size_factor = 1.0).
        // Tall image height 36 > ONE_EM (24) expands line_offset by 12 and total height to lh + 12.
        let lh = ONE_EM * 1.2;
        let horiz = shape_text(
            &Formatted::new(vec![text_sec("A"), img_sec("tall", true, Some("center")), text_sec("B")]),
            &g,
            &images,
            "f",
            240.0,
            lh,
            "center",
            "left",
            0.0,
            [0.0, 0.0],
            WritingMode::Horizontal,
            false,
            24.0,
            24.0,
            LineBreaking::GlJs,
        )
        .unwrap();
        assert!(horiz.icons_in_text);
        assert_eq!(line_glyph_counts(&horiz), vec![3]);
        assert!((horiz.lines[0].line_offset - 12.0).abs() < 1e-9);
        assert!((horiz.bottom - horiz.top - (lh + 12.0)).abs() < 1e-9);
        // Total advance = 10 ('A') + 16 (tall image) + 10 ('B') = 36.
        assert!((horiz.right - horiz.left - 36.0).abs() < 1e-9);
        // 'A' (valign=1.0, bottom) sits lower than center-aligned tall image (offset 0 vs 12).
        assert!(horiz.lines[0].glyphs[0].y > horiz.lines[0].glyphs[1].y);

        // Wrapping breaks after an inline image when exceeding max_width.
        let wrapped = shape_text(
            &Formatted::new(vec![
                img_sec("wide", true, None),
                img_sec("wide", true, None),
                img_sec("wide", true, None),
            ]),
            &g,
            &images,
            "f",
            45.0,
            lh,
            "center",
            "center",
            0.0,
            [0.0, 0.0],
            WritingMode::Horizontal,
            false,
            24.0,
            24.0,
            LineBreaking::GlJs,
        )
        .unwrap();
        assert_eq!(line_glyph_counts(&wrapped), vec![2, 1]);

        // Vertical writing mode with CJK + non-square image ("wide": display size [20, 16]).
        let vert = shape_text(
            &Formatted::new(vec![text_sec("東"), img_sec("wide", true, None), text_sec("京")]),
            &g,
            &images,
            "f",
            240.0,
            lh,
            "center",
            "left",
            0.0,
            [0.0, 0.0],
            WritingMode::Vertical,
            true,
            24.0,
            24.0,
            LineBreaking::GlJs,
        )
        .unwrap();
        assert!(vert.icons_in_text);
        assert!(vert.verticalizable);
        assert_eq!(line_glyph_counts(&vert), vec![3]);
        let img_glyph = &vert.lines[0].glyphs[1];
        assert!(img_glyph.vertical);
        // Vertical advance uses display height (16), not display width (20).
        assert!((img_glyph.metrics.advance - 16.0).abs() < 1e-9);
        // Total advance along column = 24 ('東') + 16 (wide image height) + 24 ('京') = 64.
        assert!((vert.right - vert.left - 64.0).abs() < 1e-9);
    }

    #[cfg(feature = "font-faces")]
    #[test]
    fn clusters_group_graphemes_spacing_marks_and_viramas() {
        assert!(clusters("").is_empty());
        assert_eq!(clusters("e\u{0301}東京"), vec!["e\u{0301}", "東", "京"]);
        assert_eq!(
            clusters("\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}"),
            vec!["\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}"]
        );
        // Khmer coeng (U+17D2) joins the following consonant into one cluster.
        assert_eq!(clusters("\u{1780}\u{17D2}\u{179A}"), vec!["\u{1780}\u{17D2}\u{179A}"]);
    }
}
