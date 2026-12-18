//! SDF glyph ranges (`glyphs` URL, PBF): parsing and the per-fontstack store.
//!
//! Like MapLibre's `GlyphManager` with a glyphs URL and no `font-faces`/local fonts: each
//! codepoint comes from the 256-codepoint range file of its font stack. A range that fails to
//! load leaves its glyphs missing (MapLibre would draw them with the browser's fonts instead).
//!
//! Only the glyphs of the code points the text needs are kept from a range file (CJK text uses
//! a few glyphs from each of many ranges); a range is needed again when text needs one of its
//! code points that was not looked up yet.

use crate::hash::HashMap;
use crate::pbf::Reader;
use std::collections::BTreeSet;
use std::rc::Rc;

/// SDF border around each glyph bitmap (`GLYPH_PBF_BORDER`).
pub const BORDER: i32 = 3;

#[derive(Debug, Clone, Copy, Default)]
pub struct Metrics {
    pub width: f64,
    pub height: f64,
    pub left: f64,
    pub top: f64,
    pub advance: f64,
}

#[derive(Debug)]
pub struct Glyph {
    /// Alpha SDF with two zero texels around the logical bitmap on each side.
    pub bitmap: Vec<u8>,
    pub bw: usize,
    pub bh: usize,
    pub metrics: Metrics,
}

fn zigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

fn parse_glyph(data: &[u8]) -> Option<(u32, Glyph)> {
    let mut r = Reader { buf: data, pos: 0 };
    let (mut id, mut bytes, mut m) = (0u32, &[][..], Metrics::default());
    while let Some((field, wire)) = r.field() {
        match (field, wire) {
            (1, 0) => id = r.varint()? as u32,
            (2, 2) => bytes = r.bytes()?,
            (3, 0) => m.width = r.varint()? as f64,
            (4, 0) => m.height = r.varint()? as f64,
            (5, 0) => m.left = zigzag(r.varint()?) as f64,
            (6, 0) => m.top = zigzag(r.varint()?) as f64,
            (7, 0) => m.advance = r.varint()? as f64,
            (_, w) => r.skip(w)?,
        }
    }
    let (bw, bh) =
        ((m.width as usize).checked_add(2 * BORDER as usize)?, (m.height as usize).checked_add(2 * BORDER as usize)?);
    // Even an empty glyph (a space) gets a zero-filled bitmap and so an atlas rect and a quad.
    // Clamp the origin of a 2x2 sample once. Outside the logical rect both taps see zeros.
    let stride = bw.checked_add(4)?;
    let mut bitmap = vec![0; stride.checked_mul(bh.checked_add(4)?)?];
    for (src, row) in bytes.chunks(bw).zip(bitmap.chunks_exact_mut(stride).skip(2).take(bh)) {
        row[2..2 + src.len()].copy_from_slice(src);
    }
    Some((id, Glyph { bitmap, bw, bh, metrics: m }))
}

/// The code point (`id`) of a glyph message.
fn glyph_id(data: &[u8]) -> Option<u32> {
    let mut r = Reader { buf: data, pos: 0 };
    let mut id = 0;
    while let Some((field, wire)) = r.field() {
        if (field, wire) == (1, 0) {
            id = r.varint()? as u32;
        } else {
            r.skip(wire)?;
        }
    }
    Some(id)
}

/// `parseGlyphPbf`: glyphs → stacks (field 1) → glyph (field 3), for the code points in `wanted`.
pub fn parse(data: &[u8], wanted: &BTreeSet<u32>) -> HashMap<u32, Rc<Glyph>> {
    let mut out = HashMap::default();
    let mut r = Reader { buf: data, pos: 0 };
    while let Some((field, wire)) = r.field() {
        let Some(stack) = (if (field, wire) == (1, 2) { r.bytes() } else { r.skip(wire).map(|_| &[][..]) }) else {
            break;
        };
        let mut s = Reader { buf: stack, pos: 0 };
        while let Some((field, wire)) = s.field() {
            if (field, wire) == (3, 2) {
                let Some(bytes) = s.bytes() else { break };
                if glyph_id(bytes).is_some_and(|id| wanted.contains(&id))
                    && let Some((id, g)) = parse_glyph(bytes)
                {
                    out.insert(id, Rc::new(g));
                }
            } else if s.skip(wire).is_none() {
                break;
            }
        }
    }
    out
}

/// A provided range file.
#[derive(Default)]
struct Range {
    /// The code points looked up in it, found or not.
    looked_up: BTreeSet<u32>,
    /// The file failed to load: its glyphs are missing.
    failed: bool,
}

/// Requests are grouped by range. Shaping only needs a single code point lookup
/// once the section's font stack has been resolved.
#[derive(Default)]
pub(super) struct FontStack {
    ranges: HashMap<u32, Range>,
    glyphs: HashMap<u32, Rc<Glyph>>,
}

impl FontStack {
    pub fn get(&self, c: char) -> Option<&Rc<Glyph>> {
        self.glyphs.get(&(c as u32))
    }
}

#[derive(Default)]
pub struct Glyphs {
    pub url: Option<String>,
    stacks: HashMap<String, FontStack>,
}

/// The code points of text by font stack.
pub type Dependencies = std::collections::BTreeMap<String, BTreeSet<u32>>;

/// A range file to fetch: its key and the code points to keep from it.
pub type RangeNeed = ((String, u32), BTreeSet<u32>);

impl Glyphs {
    pub fn new(url: Option<&str>) -> Glyphs {
        Glyphs { url: url.map(String::from), stacks: HashMap::default() }
    }

    pub fn range_url(&self, stack: &str, range: u32) -> Option<String> {
        let begin = range * 256;
        Some(self.url.as_ref()?.replace("{fontstack}", stack).replace("{range}", &format!("{begin}-{}", begin + 255)))
    }

    /// URLs of the ranges with code points in `deps` not looked up yet.
    pub fn needs(&self, deps: &Dependencies) -> Vec<(String, RangeNeed)> {
        // A presentation form its range turned out not to have is drawn as the letters it stands for
        // (`shape_text`), which are only asked for then, so fonts that have the forms fetch nothing more.
        let mut fallback = Dependencies::new();
        for (stack, cps) in deps {
            let Some(font) = self.stacks.get(stack) else { continue };
            for &cp in cps.range(0xFB50..=0xFEFF) {
                let missing = font
                    .ranges
                    .get(&(cp / 256))
                    .is_some_and(|r| r.failed || (r.looked_up.contains(&cp) && !font.glyphs.contains_key(&cp)));
                if let Some((a, b)) = char::from_u32(cp).filter(|_| missing).and_then(super::arabic::unshaped) {
                    let to = fallback.entry(stack.clone()).or_default();
                    to.extend(std::iter::once(a).chain(b).map(|c| c as u32));
                }
            }
        }
        let merged;
        let deps = if fallback.is_empty() {
            deps
        } else {
            let mut all = deps.clone();
            for (stack, cps) in fallback {
                all.entry(stack).or_default().extend(cps);
            }
            merged = all;
            &merged
        };
        let mut out: Vec<(String, RangeNeed)> = Vec::new();
        for (stack, cps) in deps {
            let font = self.stacks.get(stack);
            for &cp in cps {
                let range = cp / 256;
                if font.and_then(|f| f.ranges.get(&range)).is_some_and(|r| r.failed || r.looked_up.contains(&cp)) {
                    continue;
                }
                // `deps` is sorted, so a range's code points are adjacent.
                match out.last_mut() {
                    Some((_, ((name, n), wanted))) if name == stack && *n == range => {
                        wanted.insert(cp);
                    }
                    _ => {
                        let Some(url) = self.range_url(stack, range) else { continue };
                        out.push((url, ((stack.clone(), range), BTreeSet::from([cp]))));
                    }
                }
            }
        }
        out
    }

    /// The range file `key` (`None`: failed to load), keeping the glyphs of `wanted`.
    pub fn provide(&mut self, key: (String, u32), wanted: &BTreeSet<u32>, bytes: Option<&[u8]>) {
        let font = self.stacks.entry(key.0).or_default();
        let range = font.ranges.entry(key.1).or_default();
        let wanted: BTreeSet<u32> = wanted.difference(&range.looked_up).copied().collect();
        if range.failed || wanted.is_empty() {
            return;
        }
        match bytes {
            Some(bytes) => font.glyphs.extend(parse(bytes, &wanted)),
            None if range.looked_up.is_empty() => range.failed = true,
            None => {}
        }
        range.looked_up.extend(wanted);
    }

    pub(super) fn stack(&self, stack: &str) -> Option<&FontStack> {
        self.stacks.get(stack)
    }

    #[cfg(test)]
    pub fn get(&self, stack: &str, c: char) -> Option<&Rc<Glyph>> {
        self.stack(stack)?.get(c)
    }

    /// A blank glyph with `metrics`, for tests of text layout.
    #[cfg(test)]
    pub fn insert(&mut self, stack: &str, c: char, metrics: Metrics) {
        let cp = c as u32;
        let glyph = Glyph { bitmap: Vec::new(), bw: 0, bh: 0, metrics };
        self.stacks.entry(stack.to_string()).or_default().glyphs.insert(cp, Rc::new(glyph));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shaping_keeps_stacks_separate_across_range_requests() {
        let mut glyphs = Glyphs::new(Some("{fontstack}/{range}"));
        let deps =
            Dependencies::from([("A".into(), BTreeSet::from([65, 66, 0x3042])), ("B".into(), BTreeSet::from([65]))]);
        let requests = glyphs.needs(&deps);
        assert_eq!(
            requests.iter().map(|(url, _)| url.as_str()).collect::<Vec<_>>(),
            ["A/0-255", "A/12288-12543", "B/0-255"]
        );
        for (_, (key, wanted)) in requests {
            // A range containing just "A", with a different advance in each stack.
            let advance = if key.0 == "A" { 8 } else { 13 };
            let bytes = [10, 6, 26, 4, 8, 65, 56, advance];
            let data = (key.1 == 0).then_some(&bytes[..]);
            glyphs.provide(key, &wanted, data);
        }
        assert!(glyphs.needs(&deps).is_empty());
        assert_eq!(glyphs.stack("A").unwrap().get('A').unwrap().metrics.advance, 8.);
        assert_eq!(glyphs.stack("B").unwrap().get('A').unwrap().metrics.advance, 13.);
        assert!(glyphs.stack("A").unwrap().get('B').is_none());
        assert!(glyphs.stack("A").unwrap().get('あ').is_none());
    }

    #[test]
    fn fallback_letters_once_forms_are_missing() {
        let mut glyphs = Glyphs::new(Some("{fontstack}/{range}.pbf"));
        // بَ shaped: beh isolated and fatha isolated form.
        let deps = Dependencies::from([("f".to_string(), BTreeSet::from([0xFE8F, 0xFE76]))]);
        let urls = |g: &Glyphs| g.needs(&deps).into_iter().map(|(url, _)| url).collect::<Vec<_>>();
        assert_eq!(urls(&glyphs), ["f/65024-65279.pbf"]);
        // The range has beh's form but not the fatha's: the bare fatha is asked for next.
        let font = glyphs.stacks.entry("f".to_string()).or_default();
        let range = font.ranges.entry(0xFE).or_default();
        range.looked_up.extend([0xFE8F, 0xFE76]);
        font.glyphs.insert(0xFE8F, Rc::new(Glyph { bitmap: vec![], bw: 0, bh: 0, metrics: Metrics::default() }));
        let needs = glyphs.needs(&deps);
        assert_eq!(needs.len(), 1);
        assert_eq!(needs[0].0, "f/1536-1791.pbf");
        assert_eq!(needs[0].1.1, BTreeSet::from([0x064E]));
    }

    #[test]
    fn glyph_padding_keeps_source_rows_and_zero_fills_missing_texels() {
        // A one-pixel glyph with a three-pixel SDF border and a partial second row.
        let (_, glyph) = parse_glyph(&[24, 1, 32, 1, 18, 8, 1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        assert_eq!((glyph.bw, glyph.bh), (7, 7));
        let mut expected = vec![0; 11 * 11];
        expected[24..31].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7]);
        expected[35] = 8;
        assert_eq!(glyph.bitmap, expected);
    }

    #[test]
    fn parse_fixture_range() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/render/assets/glyphs/Open Sans Semibold,Arial Unicode MS Bold/0-255.pbf"
        );
        let Ok(bytes) = std::fs::read(path) else { return };
        let glyphs = parse(&bytes, &(0..256).collect());
        let a = &glyphs[&('A' as u32)];
        assert!(a.metrics.advance > 0.0 && a.bitmap.iter().any(|&v| v > 192));
        assert_eq!(a.bitmap.len(), (a.bw + 4) * (a.bh + 4));
        assert_eq!(glyphs[&(' ' as u32)].bw, 6);
    }
}
