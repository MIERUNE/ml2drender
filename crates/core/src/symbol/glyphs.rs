//! SDF glyph ranges (`glyphs` URL, PBF): parsing and the per-fontstack store.
//!
//! The optional `font-faces` renderer handles declared characters first. Each remaining
//! codepoint comes from the 256-codepoint range file of its font stack. A range that fails to
//! load leaves its glyphs missing (MapLibre would draw them with the browser's fonts instead).
//!
//! Only the glyphs of the code points the text needs are kept from a range file (CJK text uses
//! a few glyphs from each of many ranges). When text needs one of its code points that was not looked
//! up yet, the range comes from `GlyphFiles`, or is needed again if it is not there.

use super::glyph_cache::GlyphCache;
use super::glyph_files::GlyphFiles;
use super::ideographs::is_ideograph;
use crate::hash::HashMap;
use crate::pbf::Reader;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

/// SDF border around each glyph bitmap (`GLYPH_PBF_BORDER`).
pub const BORDER: i32 = 3;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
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
    /// Drawn at 48 px per em, with a border twice as wide (`isDoubleResolution`).
    pub double: bool,
    /// Only stands in for a glyph that has not arrived. See [`Glyphs::reserve`].
    pub reserved: bool,
}

fn zigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

/// Fast membership test for `glyphs::parse`: a stack 256-bit bitset when all wanted codepoints
/// lie in one 256-codepoint range (every standard PBF range request), else `BTreeSet` with
/// min/max bounds rejection.
struct WantedSet<'a> {
    min: u32,
    max: u32,
    /// `Some((base, bits))` when every codepoint fits in `base..base + 256`.
    bits: Option<(u32, [u64; 4])>,
    set: &'a BTreeSet<u32>,
}

impl<'a> WantedSet<'a> {
    fn new(set: &'a BTreeSet<u32>) -> Option<Self> {
        let (&min, &max) = (set.first()?, set.last()?);
        let base = min & !255;
        let bits = (max < base + 256).then(|| {
            let mut words = [0u64; 4];
            for &cp in set {
                let off = (cp - base) as usize;
                words[off >> 6] |= 1u64 << (off & 63);
            }
            (base, words)
        });
        Some(Self { min, max, bits, set })
    }

    #[inline(always)]
    fn contains(&self, id: u32) -> bool {
        if id < self.min || id > self.max {
            return false;
        }
        match self.bits {
            Some((base, words)) => {
                let off = (id - base) as usize;
                (words[off >> 6] >> (off & 63)) & 1 != 0
            }
            None => self.set.contains(&id),
        }
    }
}

enum OrderedGlyph<'a> {
    /// Validated ordered layout whose ID is not in `wanted` (no trailing overrides possible).
    Skipped,
    /// Validated ordered layout whose ID is in `wanted`.
    Matched(u32, &'a [u8], Metrics),
    /// Non-standard field layout: caller must fall back to general protobuf parsing.
    Fallback,
}

// Common encoding in the font fixtures: ordered fields and five one-byte metrics.
// Check the entire suffix before trusting the ID: protobuf permits later overrides.
#[inline]
fn ordered_fields<'a>(data: &'a [u8], wanted: &WantedSet<'_>) -> OrderedGlyph<'a> {
    let Some(rest) = data.strip_prefix(&[8]) else { return OrderedGlyph::Fallback };
    let mut r = Reader { buf: rest, pos: 0 };
    let Some(id_raw) = r.varint() else { return OrderedGlyph::Fallback };
    let id = id_raw as u32;
    if r.buf.get(r.pos) != Some(&18) {
        return OrderedGlyph::Fallback;
    }
    r.pos += 1;
    let Some(bitmap) = r.bytes() else { return OrderedGlyph::Fallback };
    let &[24, width, 32, height, 40, left, 48, top, 56, advance] = &r.buf[r.pos..] else {
        return OrderedGlyph::Fallback;
    };
    if width | height | left | top | advance >= 128 {
        return OrderedGlyph::Fallback;
    }
    if !wanted.contains(id) {
        return OrderedGlyph::Skipped;
    }
    OrderedGlyph::Matched(
        id,
        bitmap,
        Metrics {
            width: width as f64,
            height: height as f64,
            left: zigzag(left as u64) as f64,
            top: zigzag(top as u64) as f64,
            advance: advance as f64,
        },
    )
}

fn fields(data: &[u8]) -> Option<(u32, &[u8], Metrics)> {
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
    Some((id, bytes, m))
}

/// Largest glyph side accepted from a PBF. The bitmap is allocated from the declared
/// size whatever the data length, and SDF glyphs are rendered at 24 px.
const MAX_SIDE: f64 = 256.0;

fn make_glyph(bytes: &[u8], m: Metrics) -> Option<Glyph> {
    if m.width > MAX_SIDE || m.height > MAX_SIDE {
        return None;
    }
    let (bw, bh) =
        ((m.width as usize).checked_add(2 * BORDER as usize)?, (m.height as usize).checked_add(2 * BORDER as usize)?);
    padded_glyph(bytes, m, bw, bh)
}

fn padded_glyph(bytes: &[u8], metrics: Metrics, bw: usize, bh: usize) -> Option<Glyph> {
    // Even an empty glyph (a space) gets a zero-filled bitmap and so an atlas rect and a quad.
    // Clamp the origin of a 2x2 sample once. Outside the logical rect both taps see zeros.
    let stride = bw.checked_add(4)?;
    let mut bitmap = vec![0; stride.checked_mul(bh.checked_add(4)?)?];
    for (src, row) in bytes.chunks(bw).zip(bitmap.chunks_exact_mut(stride).skip(2).take(bh)) {
        row[2..2 + src.len()].copy_from_slice(src);
    }
    Some(Glyph { bitmap, bw, bh, metrics, double: false, reserved: false })
}

impl Glyph {
    /// An estimated advance without a bitmap, which reserves room in a preview. See [`Glyphs::reserve`].
    fn reserved(cp: u32) -> Self {
        // Ideographs fill the em. Other letters take about half of it.
        let advance = if cp >= 0x2e80 { 24. } else { 13. };
        Glyph {
            bitmap: Vec::new(),
            bw: 0,
            bh: 0,
            metrics: Metrics { advance, ..Default::default() },
            double: false,
            reserved: true,
        }
    }

    pub(super) fn local(sdf: &[u8], metrics: Metrics) -> Option<Self> {
        // Bitmap dimensions include a double-resolution border on both sides.
        let bw = (2. * metrics.width) as usize + 4 * BORDER as usize;
        let bh = (2. * metrics.height) as usize + 4 * BORDER as usize;
        let mut glyph = padded_glyph(sdf, metrics, bw, bh)?;
        glyph.double = true;
        Some(glyph)
    }
}

/// `parseGlyphPbf`: glyphs → stacks (field 1) → glyph (field 3), for the code points in `wanted`.
pub fn parse(data: &[u8], wanted: &BTreeSet<u32>) -> HashMap<u32, Rc<Glyph>> {
    let mut out = HashMap::default();
    let Some(wanted) = WantedSet::new(wanted) else { return out };
    let mut r = Reader { buf: data, pos: 0 };
    while let Some((field, wire)) = r.field() {
        let Some(stack) = (if (field, wire) == (1, 2) { r.bytes() } else { r.skip(wire).map(|_| &[][..]) }) else {
            break;
        };
        let mut s = Reader { buf: stack, pos: 0 };
        while let Some((field, wire)) = s.field() {
            if (field, wire) == (3, 2) {
                let Some(bytes) = s.bytes() else { break };
                let matched = match ordered_fields(bytes, &wanted) {
                    OrderedGlyph::Skipped => None,
                    OrderedGlyph::Matched(id, bitmap, metrics) => Some((id, bitmap, metrics)),
                    OrderedGlyph::Fallback => fields(bytes).filter(|(id, _, _)| wanted.contains(*id)),
                };
                if let Some((id, bitmap, metrics)) = matched
                    && let Some(g) = make_glyph(bitmap, metrics)
                {
                    #[cfg(test)]
                    crate::cache_profile::record(|c| c.decoded_glyphs += 1);
                    out.insert(id, Rc::new(g));
                }
            } else if s.skip(wire).is_none() {
                break;
            }
        }
    }
    out
}

/// Whether `data` is a whole protobuf message, as a range file without any of the wanted glyphs also is.
pub fn is_complete(data: &[u8]) -> bool {
    let mut r = Reader { buf: data, pos: 0 };
    while r.pos < data.len() {
        if r.field().and_then(|(_, wire)| r.skip(wire)).is_none() {
            return false;
        }
    }
    true
}

const PRESENTATION_FORMS: std::ops::RangeInclusive<u32> = 0xFB50..=0xFEFF;

/// The letters to draw instead of an Arabic presentation form.
fn unshaped(cp: u32) -> impl Iterator<Item = u32> {
    let letters = char::from_u32(cp).and_then(super::arabic::unshaped);
    letters.into_iter().flat_map(|(a, b)| std::iter::once(a).chain(b)).map(|c| c as u32)
}

/// A provided range file.
#[derive(Default)]
struct Range {
    /// The code points looked up in it, found or not.
    looked_up: BTreeSet<u32>,
    /// The file failed to load: its glyphs are missing.
    failed: bool,
}

/// A glyph drawn by the host with the device's fonts. Metrics use a 24 px em and exclude the padding.
/// `sdf` has 48 px per em and six texels of padding on each side.
#[derive(Debug, Clone, Copy)]
pub struct LocalGlyph<'a> {
    pub codepoint: u32,
    pub width: f64,
    pub height: f64,
    pub left: f64,
    pub top: f64,
    pub advance: f64,
    pub sdf: &'a [u8],
}

impl LocalGlyph<'_> {
    fn decode(&self) -> Option<Glyph> {
        let &Self { width, height, left, top, advance, sdf, .. } = self;
        let side = |v: f64| (0.0..=250.0).contains(&v) && (2. * v).fract() == 0.;
        let valid = side(width)
            && side(height)
            && [left, top, advance].iter().all(|v| v.abs() <= 512.)
            && sdf.len() == ((2. * width) as usize + 12) * ((2. * height) as usize + 12);
        valid.then(|| Glyph::local(sdf, Metrics { width, height, left, top, advance })).flatten()
    }
}

/// Where the missing code points of a request come from.
#[derive(Clone, Copy, PartialEq)]
enum Provider {
    /// PBF glyphs, by range URL or from the host.
    Download,
    /// Ideographs the host draws.
    Host,
}

/// Requests are grouped by range. Shaping only needs a single code point lookup
/// once the section's font stack has been resolved.
pub(super) struct FontStack {
    ranges: HashMap<u32, Range>,
    /// Direct lookup table for ASCII code points (`0..128`), avoiding HashMap probes on the hot path.
    ascii: [Option<Rc<Glyph>>; 128],
    glyphs: HashMap<u32, Rc<Glyph>>,
}

impl Default for FontStack {
    fn default() -> Self {
        Self { ranges: HashMap::default(), ascii: std::array::from_fn(|_| None), glyphs: HashMap::default() }
    }
}

impl FontStack {
    #[cfg(feature = "font-faces")]
    pub(super) fn range_failed(&self, range: u32) -> bool {
        self.ranges.get(&range).is_some_and(|r| r.failed)
    }

    #[inline(always)]
    pub fn get(&self, c: char) -> Option<&Rc<Glyph>> {
        let cp = c as u32;
        if cp < 128 { self.ascii[cp as usize].as_ref() } else { self.glyphs.get(&cp) }
    }

    #[inline(always)]
    pub fn get_ascii(&self, b: u8) -> Option<&Rc<Glyph>> {
        self.ascii.get(b as usize).and_then(Option::as_ref)
    }

    fn contains_cp(&self, cp: u32) -> bool {
        if cp < 128 { self.ascii[cp as usize].is_some() } else { self.glyphs.contains_key(&cp) }
    }

    fn insert_glyph(&mut self, cp: u32, glyph: Rc<Glyph>) {
        if cp < 128 {
            self.ascii[cp as usize] = Some(glyph);
        } else {
            self.glyphs.insert(cp, glyph);
        }
    }

    fn insert_if_absent(&mut self, cp: u32, make: impl FnOnce() -> Rc<Glyph>) {
        if cp < 128 {
            self.ascii[cp as usize].get_or_insert_with(make);
        } else {
            self.glyphs.entry(cp).or_insert_with(make);
        }
    }

    fn extend_glyphs(&mut self, iter: impl IntoIterator<Item = (u32, Rc<Glyph>)>) {
        for (cp, g) in iter {
            self.insert_glyph(cp, g);
        }
    }

    fn remove_if_reserved(&mut self, cp: u32) {
        if cp < 128 {
            if self.ascii[cp as usize].as_ref().is_some_and(|g| g.reserved) {
                self.ascii[cp as usize] = None;
            }
        } else if self.glyphs.get(&cp).is_some_and(|g| g.reserved) {
            self.glyphs.remove(&cp);
        }
    }

    #[cfg(test)]
    fn values(&self) -> impl Iterator<Item = &Rc<Glyph>> {
        self.ascii.iter().flatten().chain(self.glyphs.values())
    }

    /// Ask for the original letters only once a presentation form is known to be missing.
    fn fallback_letters(&self, cps: &BTreeSet<u32>) -> BTreeSet<u32> {
        let mut fallback = BTreeSet::new();
        for &cp in cps.range(PRESENTATION_FORMS) {
            let missing = self
                .ranges
                .get(&(cp / 256))
                .is_some_and(|r| r.failed || (r.looked_up.contains(&cp) && !self.contains_cp(cp)));
            if missing {
                fallback.extend(unshaped(cp));
            }
        }
        fallback
    }
}

#[derive(Default)]
pub struct Glyphs {
    pub url: Option<String>,
    /// True when the host supplies glyph PBFs by font stack and code points via `provide_codepoints`.
    external: bool,
    stacks: HashMap<String, FontStack>,
    /// The host draws ideographs instead of supplying them as PBF.
    local_ideographs: bool,
    /// Glyphs shared with other renderers.
    cache: Option<GlyphCache>,
    /// Range files provided before, unless `discard_files`.
    files: RefCell<GlyphFiles>,
    discard_files: bool,
    /// Glyphs [`needs`](Self::needs) took from `cache` or `files` (`None`: missing in the font), held here so that
    /// eviction cannot take them back, until [`settle`](Self::settle) moves them to `stacks`.
    taken: RefCell<HashMap<String, HashMap<u32, Option<Rc<Glyph>>>>>,
    /// The code points [`reserve`](Self::reserve) stands in for.
    reserved: Vec<(String, Vec<u32>)>,
    #[cfg(feature = "font-faces")]
    pub(super) faces: Option<Box<super::opentype::Faces>>,
    /// Carried over to faces created by later style updates.
    #[cfg_attr(not(feature = "font-faces"), allow(dead_code))]
    linear_sdf: bool,
    /// Finds words in labels too long for one line.
    word_breaker: Option<crate::WordBreaker>,
    /// Labels shaped for earlier tiles from the glyphs of `stacks`.
    pub(super) shaped: super::shaping::Shaped,
}

/// The code points of text by font stack.
pub type Dependencies = std::collections::BTreeMap<String, BTreeSet<u32>>;

/// A range file to fetch: its key and the code points to keep from it.
pub type RangeNeed = ((String, u32), BTreeSet<u32>);

impl Glyphs {
    #[cfg(test)]
    pub(crate) fn bitmap_stats(&self) -> (usize, usize) {
        self.stacks
            .values()
            .flat_map(|stack| stack.values())
            .fold((0, 0), |(count, size), g| (count + 1, size + g.bitmap.capacity()))
    }

    #[cfg(test)]
    pub fn new(url: Option<&str>) -> Glyphs {
        Glyphs { url: url.map(String::from), ..Self::default() }
    }

    pub fn from_style(style: &crate::style::Style) -> Self {
        Self {
            url: style.glyphs.clone(),
            #[cfg(feature = "font-faces")]
            faces: style.font_faces.as_ref().map(|decl| Box::new(super::opentype::Faces::new(decl))),
            ..Self::default()
        }
    }

    pub(crate) fn update_style(&mut self, style: &crate::style::Style) {
        if self.url != style.glyphs {
            self.url.clone_from(&style.glyphs);
            self.stacks.clear();
            self.taken.get_mut().clear();
            self.files.get_mut().clear();
            self.shaped.clear();
        }
        #[cfg(feature = "font-faces")]
        match &style.font_faces {
            None => self.faces = None,
            Some(decl) if self.faces.as_ref().is_some_and(|faces| faces.matches(decl)) => {}
            Some(decl) => {
                let mut faces = super::opentype::Faces::new(decl);
                faces.set_linear(self.linear_sdf);
                self.faces = Some(Box::new(faces));
            }
        }
    }

    /// Encode glyphs drawn from declared fonts with linear coverage. Returns
    /// whether glyphs already drawn were dropped.
    pub(crate) fn set_linear_sdf(&mut self, linear: bool) -> bool {
        self.linear_sdf = linear;
        #[cfg(feature = "font-faces")]
        if let Some(faces) = self.faces.as_mut() {
            faces.set_linear(linear);
            return true;
        }
        false
    }

    pub(super) fn word_breaker(&self) -> Option<crate::WordBreaker> {
        #[cfg(feature = "word-breaks")]
        let default = Some(super::shaping::dictionary_words as crate::WordBreaker);
        #[cfg(not(feature = "word-breaks"))]
        let default = None;
        self.word_breaker.or(default)
    }

    pub(crate) fn set_word_breaker(&mut self, breaker: Option<crate::WordBreaker>) {
        self.word_breaker = breaker;
        self.shaped.clear();
    }

    pub(crate) fn has_faces(&self) -> bool {
        #[cfg(feature = "font-faces")]
        {
            self.faces.is_some()
        }
        #[cfg(not(feature = "font-faces"))]
        {
            false
        }
    }

    /// Whether to keep range files for text that needs more of their glyphs later.
    pub(crate) fn set_keep_files(&mut self, keep: bool) {
        self.discard_files = !keep;
        if !keep {
            self.files.get_mut().clear();
        }
    }

    pub fn set_external(&mut self, external: bool) {
        self.external = external;
    }

    pub fn external(&self) -> bool {
        self.external
    }

    pub fn set_local_ideographs(&mut self, local: bool) {
        self.local_ideographs = local;
    }

    pub fn local_ideographs(&self) -> bool {
        self.local_ideographs
    }

    pub fn enabled(&self) -> bool {
        self.external || self.url.is_some() || self.has_faces()
    }

    pub fn requests(&self, deps: &Dependencies, _urls: &mut BTreeSet<String>) -> Vec<(String, RangeNeed)> {
        #[cfg(feature = "font-faces")]
        if let Some(faces) = &self.faces
            && faces.has_declarations()
        {
            let remaining = faces.requests(deps, _urls);
            return if self.url.is_some() { self.needs(&remaining) } else { Vec::new() };
        }
        self.needs(deps)
    }

    pub fn requests_by_font(&self, deps: &Dependencies, _urls: &mut BTreeSet<String>) -> Vec<(String, Vec<u32>)> {
        #[cfg(feature = "font-faces")]
        if let Some(faces) = &self.faces
            && faces.has_declarations()
        {
            let remaining = faces.requests(deps, _urls);
            return self.needs_by_font(&remaining);
        }
        self.needs_by_font(deps)
    }

    /// Missing ideographs that the host draws, by font stack. Declared fonts come first.
    pub fn local_requests(&self, deps: &Dependencies) -> Vec<(String, Vec<u32>)> {
        if !self.local_ideographs {
            return Vec::new();
        }
        #[cfg(feature = "font-faces")]
        if let Some(faces) = &self.faces
            && faces.has_declarations()
        {
            let remaining = faces.requests(deps, &mut BTreeSet::new());
            return self.missing_codepoints("", &remaining, Provider::Host);
        }
        self.missing_codepoints("", deps, Provider::Host)
    }

    #[cfg(feature = "font-faces")]
    pub fn provide_font(&mut self, url: &str, bytes: Option<&[u8]>) {
        if let Some(faces) = self.faces.as_mut() {
            faces.provide(url, bytes);
        }
    }

    #[cfg(feature = "font-faces")]
    pub fn pending_font(&self, url: &str) -> bool {
        self.faces.as_ref().is_some_and(|faces| faces.pending(url).is_some())
    }

    #[cfg(feature = "font-faces")]
    pub fn provide_font_part(&mut self, url: &str, part: &[u8], last: bool) {
        if let Some(faces) = self.faces.as_mut() {
            faces.provide_part(url, part, last);
        }
    }

    pub fn range_url(&self, stack: &str, range: u32) -> Option<String> {
        let begin = range * 256;
        Some(self.url.as_ref()?.replace("{fontstack}", stack).replace("{range}", &format!("{begin}-{}", begin + 255)))
    }

    fn missing_codepoints(&self, cache_url: &str, deps: &Dependencies, from: Provider) -> Vec<(String, Vec<u32>)> {
        let mut out: Vec<(String, Vec<u32>)> = Vec::new();
        if from == Provider::Host {
            // A failed download of the same range says nothing about the device's fonts.
            for (stack, cps) in deps {
                let ranges = self.stacks.get(stack).map(|f| &f.ranges);
                let known =
                    |cp: u32| ranges.and_then(|r| r.get(&(cp / 256))).is_some_and(|r| r.looked_up.contains(&cp));
                let missing: Vec<u32> = cps.iter().copied().filter(|&cp| is_ideograph(cp) && !known(cp)).collect();
                if !missing.is_empty() {
                    out.push((stack.clone(), missing));
                }
            }
            return out;
        }
        let mut taken = self.taken.borrow_mut();
        for (stack, cps) in deps {
            let font = self.stacks.get(stack);
            let known = |cp: u32| {
                (self.local_ideographs && is_ideograph(cp))
                    || font
                        .and_then(|f| f.ranges.get(&(cp / 256)))
                        .is_some_and(|r| r.failed || r.looked_up.contains(&cp))
            };
            let mut fallback = font.map(|f| f.fallback_letters(cps)).unwrap_or_default();
            if self.cache.is_some() || !self.files.borrow().is_empty() {
                let taken = taken.entry(stack.clone()).or_default();
                let take = |taken: &mut HashMap<_, _>, cps: &BTreeSet<u32>| {
                    let unknown = |taken: &HashMap<_, _>| -> Vec<u32> {
                        cps.iter().copied().filter(|cp| !known(*cp) && !taken.contains_key(cp)).collect()
                    };
                    if let Some(cache) = &self.cache {
                        cache.get(cache_url, stack, unknown(taken).into_iter(), |cp, glyph| {
                            taken.insert(cp, glyph);
                        });
                    }
                    self.take_from_files(cache_url, stack, &unknown(taken), taken);
                };
                take(taken, cps);
                let missing = |cp: &&u32| taken.get(cp).is_some_and(Option::is_none);
                fallback.extend(cps.range(PRESENTATION_FORMS).filter(missing).flat_map(|&cp| unshaped(cp)));
                take(taken, &fallback);
            }
            let taken = taken.get(stack);
            // The sorted union keeps each range adjacent without copying the original dependencies.
            let missing: Vec<u32> = cps
                .union(&fallback)
                .copied()
                .filter(|&cp| !known(cp) && !taken.is_some_and(|t| t.contains_key(&cp)))
                .collect();
            if !missing.is_empty() {
                out.push((stack.clone(), missing));
            }
        }
        out
    }

    /// Decode those of the sorted `cps` whose range file is still here into `taken`.
    fn take_from_files(&self, cache_url: &str, stack: &str, cps: &[u32], taken: &mut HashMap<u32, Option<Rc<Glyph>>>) {
        let mut files = self.files.borrow_mut();
        for cps in cps.chunk_by(|a, b| a / 256 == b / 256) {
            let Some(bytes) = files.get(stack, cps[0] / 256) else { continue };
            let glyphs = parse(bytes, &cps.iter().copied().collect());
            if let Some(cache) = &self.cache {
                cache.insert(cache_url, stack, cps.iter().map(|cp| (*cp, glyphs.get(cp).cloned())));
            }
            for cp in cps {
                taken.insert(*cp, glyphs.get(cp).cloned());
            }
        }
    }

    /// Missing code points grouped by font stack (across 256-codepoint ranges).
    pub fn needs_by_font(&self, deps: &Dependencies) -> Vec<(String, Vec<u32>)> {
        if !self.external && self.url.is_none() {
            return Vec::new();
        }
        self.missing_codepoints(self.url.as_deref().unwrap_or(""), deps, Provider::Download)
    }

    /// URLs of the ranges with code points in `deps` not looked up yet.
    pub fn needs(&self, deps: &Dependencies) -> Vec<(String, RangeNeed)> {
        let mut out: Vec<(String, RangeNeed)> = Vec::new();
        let Some(url) = &self.url else { return out };
        for (stack, cps) in self.missing_codepoints(url, deps, Provider::Download) {
            for cp in cps {
                let range = cp / 256;
                match out.last_mut() {
                    Some((_, ((name, n), wanted))) if *name == stack && *n == range => {
                        wanted.insert(cp);
                    }
                    _ => {
                        let Some(range_url) = self.range_url(&stack, range) else { continue };
                        out.push((range_url, ((stack.clone(), range), BTreeSet::from([cp]))));
                    }
                }
            }
        }
        out
    }

    /// Provide glyph PBF bytes for arbitrary code points of `stack` (may span multiple 256-codepoint
    /// ranges). `None` means the fetch failed: the code points are marked looked up in this
    /// renderer so it stops asking, without recording them in the shared cache.
    pub fn provide_codepoints(&mut self, stack: &str, wanted: &[u32], bytes: Option<&[u8]>) {
        self.settle();
        let font = self.stacks.entry(stack.to_owned()).or_default();
        let mut pending = BTreeSet::new();
        for &cp in wanted {
            if !font.ranges.get(&(cp / 256)).is_some_and(|r| r.failed || r.looked_up.contains(&cp)) {
                pending.insert(cp);
            }
        }
        if pending.is_empty() {
            return;
        }
        if let Some(bytes) = bytes {
            let glyphs = parse(bytes, &pending);
            if let Some(cache) = &self.cache {
                let cache_url = self.url.as_deref().unwrap_or("");
                cache.insert(cache_url, stack, pending.iter().map(|cp| (*cp, glyphs.get(cp).cloned())));
            }
            font.extend_glyphs(glyphs);
        }
        for cp in pending {
            font.ranges.entry(cp / 256).or_default().looked_up.insert(cp);
        }
    }

    /// Provide ideographs of `stack` drawn by the host. They stay out of the shared cache, whose
    /// entries stand for the bytes of a URL. Invalid glyphs are left out of the text.
    pub fn provide_local(&mut self, stack: &str, glyphs: &[LocalGlyph]) {
        self.settle();
        let font = self.stacks.entry(stack.to_owned()).or_default();
        for local in glyphs {
            let cp = local.codepoint;
            if font.ranges.entry(cp / 256).or_default().looked_up.insert(cp)
                && let Some(glyph) = local.decode()
            {
                font.insert_glyph(cp, Rc::new(glyph));
            }
        }
    }

    /// The range file `key` (`None`: failed to load), keeping the glyphs of `wanted`.
    pub fn provide(&mut self, key: (String, u32), wanted: &BTreeSet<u32>, bytes: Option<&[u8]>) {
        self.settle();
        if let Some(bytes) = bytes
            && !self.discard_files
            && is_complete(bytes)
        {
            self.files.get_mut().insert(&key.0, key.1, bytes);
        }
        let stack = key.0.clone();
        let font = self.stacks.entry(key.0).or_default();
        let (failed, empty_looked_up, wanted) = {
            let range = font.ranges.entry(key.1).or_default();
            (
                range.failed,
                range.looked_up.is_empty(),
                wanted.difference(&range.looked_up).copied().collect::<BTreeSet<u32>>(),
            )
        };
        if failed || wanted.is_empty() {
            return;
        }
        match bytes {
            Some(bytes) => {
                let glyphs = parse(bytes, &wanted);
                if let (Some(cache), Some(url)) = (&self.cache, &self.url) {
                    cache.insert(url, &stack, wanted.iter().map(|cp| (*cp, glyphs.get(cp).cloned())));
                }
                font.extend_glyphs(glyphs);
            }
            None if empty_looked_up => font.ranges.entry(key.1).or_default().failed = true,
            None => {}
        }
        font.ranges.entry(key.1).or_default().looked_up.extend(wanted);
    }

    /// Look for glyphs in `cache` before asking for them, and add those provided.
    pub(crate) fn set_cache(&mut self, cache: GlyphCache) {
        self.cache = Some(cache);
    }

    /// Move the glyphs taken from the cache to where layout reads them. Call before layout.
    pub(crate) fn settle(&mut self) {
        for (stack, glyphs) in self.taken.get_mut().drain().filter(|(_, glyphs)| !glyphs.is_empty()) {
            let font = self.stacks.entry(stack).or_default();
            for (cp, glyph) in glyphs {
                font.ranges.entry(cp / 256).or_default().looked_up.insert(cp);
                font.extend_glyphs(glyph.map(|g| (cp, g)));
            }
        }
    }

    /// Stand in for the glyphs of `deps` that have not arrived, so that layout keeps the room their
    /// labels need. Call [`release`](Self::release) after layout.
    pub(crate) fn reserve(&mut self, deps: &Dependencies) {
        self.settle();
        let missing = self.missing_codepoints(self.url.as_deref().unwrap_or(""), deps, Provider::Download);
        self.settle();
        for (stack, cps) in missing {
            let font = self.stacks.entry(stack.clone()).or_default();
            for &cp in &cps {
                font.insert_if_absent(cp, || Rc::new(Glyph::reserved(cp)));
            }
            self.reserved.push((stack, cps));
        }
    }

    pub(crate) fn release(&mut self) {
        for (stack, cps) in self.reserved.drain(..) {
            let Some(font) = self.stacks.get_mut(&stack) else { continue };
            for cp in cps {
                font.remove_if_reserved(cp);
            }
        }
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
        let glyph = Glyph { bitmap: Vec::new(), bw: 0, bh: 0, double: false, reserved: false, metrics };
        self.stacks.entry(stack.to_string()).or_default().insert_glyph(cp, Rc::new(glyph));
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
    fn other_letters_of_a_provided_file_need_no_request() {
        // The file has "A" and "B".
        let file = [10, 12, 26, 4, 8, 65, 56, 8, 26, 4, 8, 66, 56, 9];
        let text = |s: &str| Dependencies::from([("f".into(), s.chars().map(|c| c as u32).collect())]);
        let mut glyphs = Glyphs::new(Some("{fontstack}/{range}"));
        for (_, (key, wanted)) in glyphs.needs(&text("A")) {
            glyphs.provide(key, &wanted, Some(&file));
        }
        assert!(glyphs.get("f", 'B').is_none());
        assert!(glyphs.needs(&text("ABC")).is_empty());
        glyphs.settle();
        assert_eq!(glyphs.get("f", 'B').unwrap().metrics.advance, 9.);
        assert!(glyphs.get("f", 'C').is_none());
        // Other files and fonts are still needed.
        assert_eq!(glyphs.needs(&text("ABĀ")).len(), 1);
        // A host that keeps little downloads the file again.
        glyphs.set_keep_files(false);
        assert_eq!(glyphs.needs(&text("ABD")).len(), 1);
    }

    #[test]
    fn shared_glyphs_need_no_request() {
        let cache = GlyphCache::new(1 << 20);
        let renderer = || {
            let mut glyphs = Glyphs::new(Some("{fontstack}/{range}"));
            glyphs.set_cache(cache.clone());
            glyphs
        };
        let urls = |g: &Glyphs, deps: &Dependencies| g.needs(deps).into_iter().map(|(url, _)| url).collect::<Vec<_>>();
        let provide = |g: &mut Glyphs, deps: &Dependencies, bytes: Option<&[u8]>| {
            for (_, (key, wanted)) in g.needs(deps) {
                g.provide(key, &wanted, bytes);
            }
        };
        // The file has only "A".
        let file = Some(&[10, 6, 26, 4, 8, 65, 56, 8][..]);
        let ab = Dependencies::from([("f".into(), BTreeSet::from([65, 66]))]);
        let mut first = renderer();
        provide(&mut first, &ab, file);

        // Eviction after needs() does not take back what it found.
        let mut second = renderer();
        assert!(second.needs(&ab).is_empty());
        cache.clear();
        assert!(second.needs(&ab).is_empty());
        second.settle();
        assert!(second.needs(&ab).is_empty());
        assert!(Rc::ptr_eq(first.get("f", 'A').unwrap(), second.get("f", 'A').unwrap()));
        assert!(second.get("f", 'B').is_none());
        assert_eq!(urls(&renderer(), &ab), ["f/0-255"]);

        // Only characters that were asked for are known. C was not.
        provide(&mut renderer(), &ab, file);
        let abc = Dependencies::from([("f".into(), BTreeSet::from([65, 66, 67]))]);
        let needs = renderer().needs(&abc);
        assert_eq!(needs[0].1.1, BTreeSet::from([67]));

        // A failed download says nothing about the font.
        let kana = Dependencies::from([("f".into(), BTreeSet::from([0x3042]))]);
        provide(&mut renderer(), &kana, None);
        assert_eq!(urls(&renderer(), &kana), ["f/12288-12543"]);

        // A form known to be missing asks for its letter at once.
        let form = Dependencies::from([("f".into(), BTreeSet::from([0xFE8F]))]);
        let mut arabic = renderer();
        provide(&mut arabic, &form, file);
        assert_eq!(urls(&arabic, &form), ["f/1536-1791"]);
        assert_eq!(urls(&renderer(), &form), ["f/1536-1791"]);
        provide(&mut arabic, &form, file);
        assert!(renderer().needs(&form).is_empty());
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
        font.insert_glyph(
            0xFE8F,
            Rc::new(Glyph {
                bitmap: vec![],
                bw: 0,
                bh: 0,
                double: false,
                reserved: false,
                metrics: Metrics::default(),
            }),
        );
        let needs = glyphs.needs(&deps);
        assert_eq!(needs.len(), 1);
        assert_eq!(needs[0].0, "f/1536-1791.pbf");
        assert_eq!(needs[0].1.1, BTreeSet::from([0x064E]));
    }

    #[test]
    fn external_codepoints_span_ranges_share_cache_and_retry_failures() {
        let cache = GlyphCache::new(1 << 20);
        let mk = || {
            let mut g = Glyphs::new(Some("{fontstack}/{range}.pbf"));
            g.set_external(true);
            g.set_cache(cache.clone());
            g
        };
        // One PBF containing glyphs from two different 256-codepoint ranges: 'A' (65) and 'あ' (0x3042).
        let pbf_glyph = |cp: u32, adv: u8| -> Vec<u8> {
            let mut varint = Vec::new();
            let mut n = cp;
            loop {
                let b = (n & 0x7f) as u8;
                n >>= 7;
                if n == 0 {
                    varint.push(b);
                    break;
                }
                varint.push(b | 0x80);
            }
            let mut entry = vec![8];
            entry.extend(varint);
            entry.extend([56, adv]);
            let mut msg = vec![26, entry.len() as u8];
            msg.extend(entry);
            msg
        };
        let mut stack_body = pbf_glyph(65, 8);
        stack_body.extend(pbf_glyph(0x3042, 24));
        let mut multi_range = vec![10, stack_body.len() as u8];
        multi_range.extend(stack_body);

        let deps = Dependencies::from([("f".into(), BTreeSet::from([65, 66, 0x3042]))]);
        let mut first = mk();
        assert_eq!(first.needs_by_font(&deps), vec![("f".into(), vec![65, 66, 0x3042])]);
        first.provide_codepoints("f", &[65, 66, 0x3042], Some(&multi_range));
        assert!(first.needs_by_font(&deps).is_empty());
        assert_eq!(first.get("f", 'A').unwrap().metrics.advance, 8.0);
        assert_eq!(first.get("f", 'あ').unwrap().metrics.advance, 24.0);
        assert!(first.get("f", 'B').is_none());

        // Second renderer hits the shared cache for all three (including known-missing 'B')
        // and only asks for the unrequested 'C'.
        let mut second = mk();
        assert!(second.needs_by_font(&deps).is_empty());
        let with_c = Dependencies::from([("f".into(), BTreeSet::from([65, 66, 67, 0x3042]))]);
        assert_eq!(second.needs_by_font(&with_c), vec![("f".into(), vec![67])]);

        // Failed external fetch stops asking in this renderer without poisoning the shared cache
        // or failing other code points in the same 256-codepoint range.
        second.provide_codepoints("f", &[67], None);
        assert!(second.needs_by_font(&with_c).is_empty());
        let with_d = Dependencies::from([("f".into(), BTreeSet::from([67, 68]))]);
        assert_eq!(second.needs_by_font(&with_d), vec![("f".into(), vec![68])]);
        let third = mk();
        assert_eq!(third.needs_by_font(&with_c), vec![("f".into(), vec![67])]);

        // External glyphs work even when the style has no `glyphs` URL template.
        let mut no_url = Glyphs::new(None);
        no_url.set_external(true);
        assert!(no_url.enabled());
        assert_eq!(no_url.needs_by_font(&deps), vec![("f".into(), vec![65, 66, 0x3042])]);
        no_url.provide_codepoints("f", &[65, 66, 0x3042], Some(&multi_range));
        assert!(no_url.needs_by_font(&deps).is_empty());
        assert_eq!(no_url.get("f", 'あ').unwrap().metrics.advance, 24.0);

        // Missing Arabic presentation form triggers unshaped fallback in the next round.
        let mut arabic = mk();
        let form = Dependencies::from([("f".into(), BTreeSet::from([0xFE8F]))]);
        assert_eq!(arabic.needs_by_font(&form), vec![("f".into(), vec![0xFE8F])]);
        arabic.provide_codepoints("f", &[0xFE8F], Some(&[]));
        assert_eq!(arabic.needs_by_font(&form), vec![("f".into(), vec![0x0628])]);
    }

    #[test]
    fn missing_ligature_merges_with_its_stacks_requested_letters() {
        let mut glyphs = Glyphs::new(Some("{fontstack}/{range}"));
        // Lam-alef is unavailable in A. B still needs to try the presentation form.
        glyphs.provide(("A".into(), 0xfe), &BTreeSet::from([0xfefb]), None);
        let deps = Dependencies::from([
            ("A".into(), BTreeSet::from([0x0627, 0x0645, 0xfefb])),
            ("B".into(), BTreeSet::from([0xfefb])),
        ]);
        let requests = glyphs.needs(&deps);
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].1, (("A".into(), 6), BTreeSet::from([0x0627, 0x0644, 0x0645])));
        assert_eq!(requests[1].1, (("B".into(), 0xfe), BTreeSet::from([0xfefb])));
    }

    #[test]
    fn ordered_glyph_matches_generic_fields() {
        // Multibyte ID and bitmap length, negative left bearing, positive top.
        let mut data = vec![8, 128, 156, 1, 18, 128, 1];
        data.extend(0..128);
        data.extend([24, 10, 32, 2, 40, 3, 48, 8, 56, 12]);
        let (expected, pixels, metrics) = fields(&data).unwrap();
        let wanted_hit = BTreeSet::from([expected]);
        let hit = WantedSet::new(&wanted_hit).unwrap();
        let OrderedGlyph::Matched(id, bitmap, m) = ordered_fields(&data, &hit) else {
            panic!("expected ordered glyph match");
        };
        assert_eq!((id, bitmap), (expected, pixels));
        let values = |m: Metrics| [m.width, m.height, m.left, m.top, m.advance];
        assert_eq!(values(m), values(metrics));
        assert_eq!(values(m), [10., 2., -2., 4., 12.]);
        let wanted_miss = BTreeSet::from([expected + 1]);
        let miss = WantedSet::new(&wanted_miss).unwrap();
        assert!(matches!(ordered_fields(&data, &miss), OrderedGlyph::Skipped));
        // Multi-range wanted set falls back from 256-bit mask to BTreeSet cleanly.
        let multi = BTreeSet::from([65, expected]);
        let multi_set = WantedSet::new(&multi).unwrap();
        assert!(multi_set.bits.is_none());
        assert!(matches!(ordered_fields(&data, &multi_set), OrderedGlyph::Matched(id, _, _) if id == expected));
        for end in 0..data.len() {
            assert!(matches!(ordered_fields(&data[..end], &hit), OrderedGlyph::Fallback));
        }
    }

    #[test]
    fn fallback_respects_field_order_overrides_and_multibyte_metrics() {
        let want_both = BTreeSet::from([1, 2]);
        let wanted = WantedSet::new(&want_both).unwrap();
        for data in [
            &[8, 1, 18, 1, 42, 24, 1, 32, 1, 40, 0, 48, 0, 56, 7, 8, 2][..],
            &[18, 1, 42, 56, 7, 8, 2],
            &[8, 2, 18, 1, 42, 24, 1, 32, 1, 40, 128, 1, 48, 0, 56, 7],
            &[8, 2, 18, 1, 42, 24, 1, 32, 1, 40, 0, 48, 0, 56, 128],
        ] {
            assert!(matches!(ordered_fields(data, &wanted), OrderedGlyph::Fallback));
            let mut pbf = vec![10, data.len() as u8 + 2, 26, data.len() as u8];
            pbf.extend_from_slice(data);
            assert!(parse(&pbf, &BTreeSet::from([1])).is_empty());
            let glyphs = parse(&pbf, &BTreeSet::from([2]));
            if data.last() == Some(&128) {
                assert!(glyphs.is_empty());
            } else {
                let glyph = &glyphs[&2];
                assert_eq!(glyph.metrics.advance, 7.);
                assert_eq!(glyph.bitmap[2 * (glyph.bw + 4) + 2], 42);
            }
        }
    }

    #[test]
    fn glyph_padding_keeps_source_rows_and_zero_fills_missing_texels() {
        // A one-pixel glyph with a three-pixel SDF border and a partial second row.
        let (_, bytes, metrics) = fields(&[24, 1, 32, 1, 18, 8, 1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        let glyph = make_glyph(bytes, metrics).unwrap();
        assert_eq!((glyph.bw, glyph.bh), (7, 7));
        let mut expected = vec![0; 11 * 11];
        expected[24..31].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7]);
        expected[35] = 8;
        assert_eq!(glyph.bitmap, expected);
    }

    #[test]
    fn oversized_glyphs_are_dropped_before_allocating() {
        // Width and height 1,000,000 without a bitmap.
        let (_, bytes, metrics) = fields(&[24, 192, 132, 61, 32, 192, 132, 61]).unwrap();
        assert_eq!((metrics.width, metrics.height), (1e6, 1e6));
        assert!(make_glyph(bytes, metrics).is_none());
        let (_, bytes, metrics) = fields(&[24, 128, 2, 32, 128, 2]).unwrap();
        assert_eq!(make_glyph(bytes, metrics).unwrap().bw, 262);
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
