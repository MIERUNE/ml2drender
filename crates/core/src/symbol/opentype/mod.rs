//! Optional local SDF generation from style-declared font files. The host
//! supplies bytes through the same URL protocol used for glyph ranges.
mod decode;
mod light;
mod local;
pub use local::{LocalFont, LocalGlyphs};
#[cfg(test)]
mod quality;
mod raster;
mod sdf;

use super::arabic;
use super::glyphs::{Dependencies, Glyph};
use crate::hash::{HashMap, IndexMap};
use raster::Face;
use serde_json::Value;
use std::{cell::RefCell, collections::BTreeSet, ops::RangeInclusive, rc::Rc, sync::Arc};
use swash::scale::ScaleContext;

const EM: f32 = 48.;
const MAX_SIDE: i32 = 250;
const MAX_FONT_BYTES: usize = 32 << 20;
const TOTAL_FONT_BYTES: usize = 96 << 20;
const CACHE_BYTES: usize = 4 << 20;

#[derive(PartialEq)]
struct Declaration {
    face: usize,
    /// Ascending and disjoint. Subset fonts list over a hundred ranges per file.
    ranges: Vec<RangeInclusive<u32>>,
}

impl Declaration {
    fn includes(&self, cp: u32) -> bool {
        let after = self.ranges.partition_point(|r| *r.start() <= cp);
        self.ranges.is_empty() || after > 0 && self.ranges[after - 1].contains(&cp)
    }
}

#[derive(Default)]
struct Declarations {
    families: HashMap<String, Vec<Declaration>>,
    urls: IndexMap<String, ()>,
    /// Each file once per distinct `font-variation-settings`.
    faces: IndexMap<(usize, Variations), ()>,
}

/// Axis values by tag, from the proposed `font-variation-settings` of a face
/// (maplibre-style-spec#2103). Unsupported axes are ignored and values clamped.
/// Values are `f32` bits so that a face can be looked up.
type Variations = Vec<([u8; 4], u32)>;

fn parse_variations(value: Option<&Value>) -> Variations {
    let entries = value.and_then(Value::as_object).into_iter().flatten();
    let mut settings: Variations = entries
        .filter_map(|(tag, value)| {
            let tag = <[u8; 4]>::try_from(tag.as_bytes()).ok()?;
            let value = value.as_f64()? as f32;
            (tag.iter().all(|b| (b' '..=b'~').contains(b)) && value.is_finite()).then_some((tag, value.to_bits()))
        })
        .collect();
    crate::sort_cold_by(&mut settings, |a, b| a.0.cmp(&b.0));
    settings
}

fn parse_range(s: &str) -> Option<RangeInclusive<u32>> {
    fn hex(s: &str) -> Option<u32> {
        if !(1..=6).contains(&s.len()) || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(s, 16).ok()
    }
    let s = s.strip_prefix("U+").or_else(|| s.strip_prefix("u+"))?;
    let (start, end) = if let Some((a, b)) = s.split_once('-') {
        (hex(a)?, hex(b)?)
    } else if s.ends_with('?') && s.len() <= 6 {
        let prefix = s.trim_end_matches('?');
        let bits = 4 * (s.len() - prefix.len());
        let start = if prefix.is_empty() { 0 } else { hex(prefix)? << bits };
        (start, start + (1 << bits) - 1)
    } else {
        let cp = hex(s)?;
        (cp, cp)
    };
    let end = end.min(0x10ffff);
    (start <= end).then_some(start..=end)
}

fn merge_ranges(mut ranges: Vec<RangeInclusive<u32>>) -> Vec<RangeInclusive<u32>> {
    crate::sort_cold_by(&mut ranges, |a, b| a.start().cmp(b.start()));
    ranges.dedup_by(|next, last| {
        let joined = *next.start() <= *last.end();
        if joined {
            *last = *last.start()..=*last.end().max(next.end());
        }
        joined
    });
    ranges
}

pub(crate) struct FontFaces {
    local: Option<LocalGlyphs>,
    declarations: Arc<Declarations>,
    pub supported_script: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

impl FontFaces {
    pub fn parse(value: &Value) -> Option<Self> {
        let mut result = Declarations::default();
        for (name, faces) in value.as_object()? {
            let entries = faces.as_array().map(Vec::as_slice).unwrap_or(std::slice::from_ref(faces));
            for entry in entries {
                let Some(url) = entry.as_str().or_else(|| entry["url"].as_str()).filter(|u| !u.is_empty()) else {
                    continue;
                };
                let ranges = match entry.get("unicode-range") {
                    None => Vec::new(),
                    Some(Value::Array(items)) if items.is_empty() => Vec::new(),
                    Some(Value::Array(items)) => {
                        let valid: Vec<_> = items.iter().filter_map(|s| parse_range(s.as_str()?)).collect();
                        if valid.is_empty() {
                            continue;
                        }
                        merge_ranges(valid)
                    }
                    _ => continue,
                };
                let (file, _) = result.urls.insert_full(url.to_owned(), ());
                let variations = parse_variations(entry.get("font-variation-settings"));
                let (face, _) = result.faces.insert_full((file, variations), ());
                result.families.entry(name.clone()).or_default().push(Declaration { face, ranges });
            }
        }
        if result.urls.is_empty() {
            return None;
        }
        // Evaluate this before fetching. A filter can be the only reason to
        // discover the font in the first place. The expression has no font stack.
        let declarations = Arc::new(result);
        let available = declarations.clone();
        let supported_script = Arc::new(move |text: &str| {
            text.is_ascii()
                || text.chars().all(|c| {
                    super::unicode::pbf_supports(c)
                        || available.families.values().flatten().any(|decl| decl.includes(c as u32))
                })
        });
        Some(Self { declarations, supported_script, local: None })
    }
}

enum State {
    Pending,
    Failed,
    Ready(Box<Face>),
}

type CacheKey = (usize, String, bool);

struct CachedGlyph {
    glyph: Option<Rc<Glyph>>,
    referenced: bool,
}

impl CachedGlyph {
    fn bytes(&self) -> usize {
        self.glyph.as_ref().map_or(0, |g| g.bitmap.capacity())
    }
}

#[derive(Default)]
struct Cache {
    scale: ScaleContext,
    // A bucket owns its glyphs by Rc. Eviction only drops the lookup table's reference.
    entries: IndexMap<CacheKey, CachedGlyph>,
    hand: usize,
    bytes: usize,
}

#[derive(Hash)]
struct Lookup<'a>(usize, &'a str, bool);
impl indexmap::Equivalent<CacheKey> for Lookup<'_> {
    fn equivalent(&self, k: &CacheKey) -> bool {
        self.0 == k.0 && self.1 == k.1 && self.2 == k.2
    }
}

impl Cache {
    // Second chance: each hit can delay eviction by one sweep. Swap removal
    // avoids shifting the entire map on each miss once the budget is full.
    fn evict(&mut self) {
        loop {
            if self.hand >= self.entries.len() {
                self.hand = 0;
            }
            let (_, entry) = self.entries.get_index_mut(self.hand).unwrap();
            let index = self.hand;
            self.hand += 1;
            if !std::mem::take(&mut entry.referenced) {
                let (_, old) = self.entries.swap_remove_index(index).unwrap();
                self.bytes -= old.bytes();
                return;
            }
        }
    }

    fn glyph(&mut self, face: &Face, id: usize, text: &str, normal: Option<&Glyph>, linear: bool) -> Option<Rc<Glyph>> {
        let vertical = normal.is_some();
        if let Some(entry) = self.entries.get_mut(&Lookup(id, text, vertical)) {
            entry.referenced = true;
            return entry.glyph.clone();
        }
        // Compare to the exact glyph selected for this cluster, even when
        // the caller retains the only remaining reference to it.
        let glyph = face
            .draw(&mut self.scale, text, vertical, linear)
            .filter(|g| normal.is_none_or(|n| g.metrics != n.metrics || g.bitmap != n.bitmap))
            .map(Rc::new);
        let entry = CachedGlyph { glyph: glyph.clone(), referenced: false };
        let size = entry.bytes();
        if size <= CACHE_BYTES {
            while self.bytes + size > CACHE_BYTES || self.entries.len() >= 8192 {
                self.evict();
            }
            self.entries.insert((id, text.to_owned(), vertical), entry);
            self.bytes += size;
        }
        glyph
    }
}

pub(crate) struct Variants {
    pub normal: Rc<Glyph>,
    pub alternate: Option<Rc<Glyph>>,
}

// Layout already substituted Arabic presentation forms for PBF lookup.
// A declaration can instead cover the original Arabic letters, including
// both components of a lam-alef ligature.
fn covers_form(cp: u32, covers: impl Fn(u32) -> bool) -> bool {
    covers(cp)
        || char::from_u32(cp)
            .and_then(arabic::unshaped)
            .is_some_and(|(a, b)| covers(a as u32) && b.is_none_or(|b| covers(b as u32)))
}

pub(crate) struct Faces {
    local: Option<LocalGlyphs>,
    declarations: Arc<Declarations>,
    /// Parallel to the declared faces. Faces of one file change state together.
    faces: Vec<State>,
    /// Files arriving in parts, by URL index.
    streams: crate::hash::HashMap<usize, decode::Stream>,
    remaining: usize,
    cache: RefCell<Cache>,
    /// Encode declared-font glyphs with linear coverage (`TextQuality::Sharp`).
    linear: bool,
}

impl Faces {
    pub(super) fn matches(&self, style: &FontFaces) -> bool {
        match (&self.local, &style.local) {
            (None, None) => {}
            (Some(a), Some(b)) if a.same(b) => {}
            _ => return false,
        }
        let next = &style.declarations;
        // Declarations refer to faces, and faces to files, by position.
        Arc::ptr_eq(&self.declarations, next)
            || (self.declarations.urls.keys().eq(next.urls.keys())
                && self.declarations.faces.keys().eq(next.faces.keys())
                && self.declarations.families == next.families)
    }

    pub fn new(style: &FontFaces) -> Self {
        let declarations = &style.declarations;
        Self {
            local: style.local.clone(),
            faces: (0..declarations.faces.len()).map(|_| State::Pending).collect(),
            streams: Default::default(),
            declarations: declarations.clone(),
            remaining: TOTAL_FONT_BYTES,
            cache: RefCell::default(),
            linear: false,
        }
    }

    /// Switch the SDF encoding of declared-font glyphs. Drawn glyphs are
    /// dropped; buckets that hold them must be rebuilt by the caller.
    pub fn set_linear(&mut self, linear: bool) {
        if self.linear != linear {
            self.linear = linear;
            *self.cache.get_mut() = Cache::default();
        }
    }

    fn stack<'a>(&'a self, stack: &'a str) -> impl Iterator<Item = &'a Declaration> {
        stack.split(',').filter_map(|name| self.declarations.families.get(name.trim())).flatten()
    }

    fn candidates<'a>(&'a self, stack: &'a str, cp: u32) -> impl Iterator<Item = usize> + 'a {
        self.stack(stack).filter_map(move |decl| {
            if !covers_form(cp, |cp| decl.includes(cp)) {
                return None;
            }
            match &self.faces[decl.face] {
                State::Failed => None,
                State::Ready(font) if !covers_form(cp, |cp| font.covers(cp)) => None,
                _ => Some(decl.face),
            }
        })
    }

    pub fn covers(&self, stack: &str, c: char) -> bool {
        self.candidates(stack, c as u32).any(|id| matches!(self.faces[id], State::Ready(_)))
    }

    pub(super) fn has_declarations(&self) -> bool {
        !self.declarations.urls.is_empty()
    }

    /// Whether a face of the stack is declared for any character of the text.
    pub fn declares(&self, stack: &str, text: &str) -> bool {
        self.has_declarations()
            && self.stack(stack).any(|decl| text.chars().any(|c| covers_form(c as u32, |cp| decl.includes(cp))))
    }

    /// Include each selected file once and only ask PBF for uncovered text.
    pub fn requests(&self, deps: &Dependencies, out: &mut BTreeSet<String>) -> Dependencies {
        let mut remaining = Dependencies::new();
        for (stack, cps) in deps {
            for &cp in cps {
                if let Some(id) = self.candidates(stack, cp).next() {
                    if matches!(self.faces[id], State::Pending) {
                        let url = &self
                            .declarations
                            .urls
                            .get_index(self.declarations.faces.get_index(id).unwrap().0.0)
                            .unwrap()
                            .0;
                        if !out.contains(url.as_str()) {
                            out.insert(url.to_string());
                        }
                    }
                } else {
                    remaining.entry(stack.clone()).or_default().insert(cp);
                }
            }
        }
        remaining
    }

    pub fn provide(&mut self, url: &str, bytes: Option<&[u8]>) {
        let Some(id) = self.pending(url) else { return };
        self.streams.remove(&id);
        let data = bytes.and_then(|data| decode::sfnt(data, self.remaining.min(MAX_FONT_BYTES)));
        self.install(id, data);
    }

    /// The URL index of a declared file that has not been provided yet.
    pub fn pending(&self, url: &str) -> Option<usize> {
        let id = self.declarations.urls.get_index_of(url)?;
        let face = self.declarations.faces.keys().position(|f| f.0 == id)?;
        matches!(self.faces[face], State::Pending).then_some(id)
    }

    /// Decode a declared file as its parts arrive. Only the decoded font and
    /// small decoder buffers are held for untransformed WOFF2 files.
    pub fn provide_part(&mut self, url: &str, part: &[u8], last: bool) {
        let Some(id) = self.pending(url) else { return };
        let limit = self.remaining.min(MAX_FONT_BYTES);
        self.streams.entry(id).or_insert_with(|| decode::Stream::new(limit)).push(part);
        if last {
            let data = self.streams.remove(&id).and_then(decode::Stream::finish);
            self.install(id, data);
        }
    }

    fn install(&mut self, id: usize, data: Option<Vec<u8>>) {
        // Another file may have finished while this one was streaming.
        let data = data.filter(|d| d.len() <= self.remaining).map(Arc::new);
        let mut used = false;
        for (state, (file, variations)) in self.faces.iter_mut().zip(self.declarations.faces.keys()) {
            if *file == id {
                let face = data.as_ref().and_then(|d| Face::new(d.clone(), variations));
                used |= face.is_some();
                *state = face.map_or(State::Failed, |f| State::Ready(Box::new(f)));
            }
        }
        // The faces of a file share its bytes.
        if let Some(data) = data.filter(|_| used) {
            self.remaining -= data.len();
        }
    }

    pub fn glyph(&self, stack: &str, text: &str, vertical: bool) -> Option<Variants> {
        if text.len() > 256 {
            return None;
        }
        let cp = text.chars().next()?;
        if cp.is_control() {
            return None;
        }
        let mut cache = self.cache.borrow_mut();
        // A cmap hit for the base does not guarantee that this face can shape
        // every mark. Try other loaded faces before splitting the cluster.
        for id in self.candidates(stack, cp as u32) {
            let State::Ready(face) = &self.faces[id] else { continue };
            let Some(normal) = cache.glyph(face, id, text, None, self.linear) else { continue };
            let alternate = if vertical && text.len() == cp.len_utf8() {
                cache.glyph(face, id, text, Some(&normal), self.linear)
            } else {
                None
            };
            return Some(Variants { normal, alternate });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Renderer, View};
    use serde_json::json;

    #[test]
    fn unicode_ranges_cover_scalars_intervals_and_trailing_wildcards() {
        assert_eq!(parse_range("U+0301"), Some(0x301..=0x301));
        assert_eq!(parse_range("u+0041-5a"), Some(65..=90));
        assert_eq!(parse_range("U+1F6??"), Some(0x1f600..=0x1f6ff));
        assert_eq!(parse_range("U+??????"), Some(0..=0x10ffff));
        for bad in ["", "41", "U+", "U+00?0", "U+41-3F", "U+110000", "U+1234567", "U+1-"] {
            assert!(parse_range(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn unsorted_and_overlapping_ranges_keep_their_union() {
        let ranges = [5..=9, 1..=2, 7..=7, 8..=12, 2..=3, 20..=20];
        let decl = Declaration { face: 0, ranges: merge_ranges(ranges.to_vec()) };
        assert_eq!(decl.ranges, [1..=3, 5..=12, 20..=20]);
        for cp in 0..30 {
            assert_eq!(decl.includes(cp), ranges.iter().any(|r| r.contains(&cp)), "{cp}");
        }
    }

    #[test]
    fn variable_fonts_default_to_regular_weight() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/render/assets/fonts/montserrat/files/montserrat-latin-wght-normal.woff2");
        let sfnt = decode::sfnt(&std::fs::read(path).unwrap(), MAX_FONT_BYTES).unwrap();
        let face = Face::new(sfnt.into(), &[]).unwrap();
        // The font defaults to weight 100, where H is 816 units wide. It has 813 at 400.
        let glyph = face.draw(&mut ScaleContext::default(), "H", false, false).unwrap();
        assert!((glyph.metrics.advance - 24. * 0.813).abs() < 0.01, "{}", glyph.metrics.advance);
        // The bar is about 1 px thick at 100 and 2 px at 400 on the 24 px grid.
        let ink = glyph.bitmap.iter().filter(|&&a| a >= 191).count();
        assert!(ink > 200, "{ink}");
    }

    #[test]
    fn variation_settings_select_instances_of_one_file() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/render/assets/fonts");
        let font = std::fs::read(root.join("montserrat/files/montserrat-latin-wght-normal.woff2")).unwrap();
        let faces = |settings: &[Value]| {
            let entry = |s: &Value| json!({"url": "/variable", "font-variation-settings": s});
            let families: serde_json::Map<_, _> =
                settings.iter().enumerate().map(|(i, s)| (i.to_string(), json!([entry(s)]))).collect();
            let mut faces = Faces::new(&FontFaces::parse(&Value::Object(families)).unwrap());
            let deps = (0..settings.len()).map(|i| (i.to_string(), [72].into_iter().collect())).collect();
            let mut urls = BTreeSet::new();
            assert!(faces.requests(&deps, &mut urls).is_empty());
            assert_eq!(urls.into_iter().collect::<Vec<_>>(), ["/variable"]);
            faces.provide("/variable", Some(&font));
            assert!(faces.pending("/variable").is_none());
            faces
        };
        let settings = [
            json!(null),
            json!({"wght": 400}),
            json!({"wght": 100}),
            json!({"wght": 700}),
            json!({"wght": 900}),
            // Values clamp. Unsupported axes and malformed entries are ignored.
            json!({"wght": 5000, "XXXX": 1, "weight": 100, "wdth": "wide"}),
        ];
        let all = faces(&settings);
        let glyph = |i: usize| all.glyph(&i.to_string(), "H", false).unwrap().normal;
        // Advances of the static instances, in thousandths of an em.
        for (i, advance) in [813., 813., 816., 808., 804., 804.].into_iter().enumerate() {
            let drawn = glyph(i).metrics.advance;
            assert!((drawn - 24. * advance / 1000.).abs() < 0.01, "{}: {drawn}", settings[i]);
        }
        assert!(glyph(0).bitmap == glyph(1).bitmap && glyph(4).bitmap == glyph(5).bitmap);
        let ink = |i| glyph(i).bitmap.iter().filter(|&&a| a >= 191).count();
        assert!(ink(2) < ink(1) && ink(1) < ink(3) && ink(3) < ink(4));
        // One copy of the file counts against the budget.
        assert_eq!(all.remaining, faces(&settings[..1]).remaining);
    }

    #[test]
    fn variation_settings_are_part_of_the_declaration() {
        let parse = |weight: f64| {
            FontFaces::parse(&json!({"A": [{"url": "/v", "font-variation-settings": {"wght": weight}}]})).unwrap()
        };
        assert!(Faces::new(&parse(400.)).matches(&parse(400.)));
        assert!(!Faces::new(&parse(400.)).matches(&parse(700.)));
    }

    fn style() -> Value {
        json!({
            "version":8,
            "font-faces":{
                "Primary":[
                    {"url":"/ignore", "unicode-range":["malformed"]},
                    {"url":"/first","unicode-range":["U+0041-005A"]},
                    {"url":"/second","unicode-range":["U+004?"]}
                ],
                "Backup":[{"url":"/first", "unicode-range":["U+41"]}],
                "Unused":"/unused"
            },
            "sources":{"a":{"type":"geojson","data":{
                "type":"Feature","properties":{"name":"ABC"},
                "geometry":{"type":"Point","coordinates":[0,0]}
            }}},
            "layers":[{"id":"label","type":"symbol","source":"a",
                "layout":{"text-font":["Primary","Backup"],"text-field":["get","name"]}}]
        })
    }

    fn urls(r: &Renderer) -> Vec<String> {
        r.needs().into_iter().map(|n| n.url).collect()
    }

    #[test]
    fn parts_render_like_whole_files() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/render/assets");
        let font = std::fs::read(root.join("font/NotoSerifCJKjp-Regular.woff2")).unwrap();
        let mut spec = style();
        spec["font-faces"] = json!({"Primary":"/cjk"});
        spec["sources"]["a"] = json!({"type":"geojson","data":"/points"});
        let points = json!({"type":"Feature","properties":{"name":"東京"},
            "geometry":{"type":"Point","coordinates":[0,0]}})
        .to_string();
        let draw = |parts: Option<usize>| {
            let mut r = Renderer::new(&spec.to_string(), View::tile(0, 0, 0, 128)).unwrap();
            let mut rounds = 0;
            while !r.needs().is_empty() {
                for url in urls(&r) {
                    let bytes = if url == "/cjk" { &font[..] } else { points.as_bytes() };
                    match parts {
                        None => r.provide(&url, Some(bytes)),
                        Some(n) => bytes.chunks(n).for_each(|part| r.provide_part(&url, part, bytes.len())),
                    }
                }
                rounds += 1;
                assert!(rounds < 4);
            }
            r.render().unwrap()
        };
        let whole = draw(None);
        assert!(whole.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
        assert!(draw(Some(1 << 20)) == whole);
        assert!(draw(Some(17)) == whole);
        // Parts beyond the announced total fail the file and leave the label undrawn.
        let mut r = Renderer::new(&spec.to_string(), View::tile(0, 0, 0, 128)).unwrap();
        r.provide("/points", Some(points.as_bytes()));
        assert_eq!(urls(&r), ["/cjk"]);
        r.provide_part("/cjk", &font[..10], 5);
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap() != whole);
    }

    #[test]
    fn text_quality_redraws_declared_glyphs() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/render/assets");
        let font = std::fs::read(root.join("font/NotoSerifCJKjp-Regular.woff2")).unwrap();
        let mut spec = style();
        spec["font-faces"] = json!({"Primary":"/cjk"});
        spec["sources"]["a"] = json!({"type":"geojson","data":"/points"});
        let points = json!({"type":"Feature","properties":{"name":"東京"},
            "geometry":{"type":"Point","coordinates":[0,0]}})
        .to_string();
        let load = |quality| {
            let mut r = Renderer::new(&spec.to_string(), View::tile(0, 0, 0, 128)).unwrap();
            r.set_text_quality(quality);
            while !r.needs().is_empty() {
                for url in urls(&r) {
                    r.provide(&url, Some(if url == "/cjk" { &font[..] } else { points.as_bytes() }));
                }
            }
            r
        };
        let ink = |img: &[u8]| img.as_chunks::<4>().0.iter().map(|p| u32::from(p[3])).sum::<u32>();
        let mut r = load(crate::TextQuality::GlJs);
        let gljs = r.render().unwrap();
        // Buckets laid out with GL JS glyphs must not survive the switch.
        r.set_text_quality(crate::TextQuality::Sharp);
        let sharp = r.render().unwrap();
        assert!(sharp == load(crate::TextQuality::Sharp).render().unwrap());
        // Linear coverage does not thicken strokes.
        assert!(ink(&sharp) < ink(&gljs), "{} {}", ink(&sharp), ink(&gljs));
        r.set_text_quality(crate::TextQuality::GlJs);
        assert!(r.render().unwrap() == gljs);
    }

    #[test]
    fn script_filter_can_discover_a_declared_font_before_it_loads() {
        let mut spec = style();
        spec["sources"]["a"]["data"]["properties"]["name"] = json!("देव");
        spec["layers"][0]["filter"] = json!(["is-supported-script", ["get", "name"]]);
        let render = |spec: &Value| Renderer::new(&spec.to_string(), View::tile(0, 0, 0, 128)).unwrap();
        assert!(urls(&render(&spec)).is_empty());
        spec["font-faces"]["Primary"] = json!([{"url":"/indic","unicode-range":["U+09??"]}]);
        assert_eq!(urls(&render(&spec)), ["/indic"]);
    }

    #[test]
    fn inline_geojson_filters_can_use_declared_fonts() {
        let mut spec = style();
        let mut point = spec["sources"]["a"]["data"].take();
        point["properties"]["name"] = json!("देव");
        spec["sources"]["a"]["data"] = json!({"type":"FeatureCollection","features":[point]});
        spec["sources"]["a"]["filter"] = json!(["is-supported-script", ["get", "name"]]);
        spec["font-faces"] = json!({"Primary":[{"url":"/indic","unicode-range":["U+09??"]}]});
        let render = |spec: &Value| Renderer::new(&spec.to_string(), View::tile(0, 0, 0, 128)).unwrap();
        assert_eq!(urls(&render(&spec)), ["/indic"]);
        spec["sources"]["a"]["filter"] = json!(["!", ["is-supported-script", ["get", "name"]]]);
        assert!(urls(&render(&spec)).is_empty());
    }

    #[test]
    fn only_text_with_declared_characters_uses_faces() {
        let faces = Faces::new(&FontFaces::parse(&style()["font-faces"]).unwrap());
        assert!(faces.declares("Primary,Backup", "xyzA"));
        assert!(faces.declares("Unused", "あ"));
        assert!(!faces.declares("Primary", "xyz"));
        assert!(!faces.declares("Other", "ABC"));
    }

    #[test]
    fn style_replacement_checks_font_files_even_with_the_same_glyph_template() {
        let mut spec = style();
        let mut r = Renderer::new(&spec.to_string(), View::tile(0, 0, 0, 128)).unwrap();
        assert_eq!(urls(&r), ["/first"]);
        r.provide("/first", None);
        let after_failure = urls(&r);
        assert!(!after_failure.contains(&"/first".to_owned()));
        r.set_style(&spec.to_string()).unwrap();
        assert_eq!(urls(&r), after_failure);
        spec["font-faces"]["Primary"] = json!("/replacement");
        r.set_style(&spec.to_string()).unwrap();
        assert_eq!(urls(&r), ["/replacement"]);
        spec.as_object_mut().unwrap().remove("font-faces");
        r.set_style(&spec.to_string()).unwrap();
        assert!(urls(&r).is_empty());
    }

    #[test]
    fn editing_a_shared_style_reselects_fonts_only_for_the_edited_renderer() {
        let compiled = crate::CompiledStyle::compile(&style().to_string()).unwrap();
        let view = View::tile(0, 0, 0, 128);
        let mut edited = Renderer::from_style(&compiled, view);
        let other = Renderer::from_style(&compiled, view);
        assert_eq!(urls(&edited), ["/first"]);
        edited.set_layout_property("label", "text-font", json!(["Unused"])).unwrap();
        assert_eq!(urls(&edited), ["/unused"]);
        assert_eq!(urls(&other), ["/first"]);
    }

    #[test]
    fn files_are_demand_loaded_without_a_glyph_template() {
        let mut r = Renderer::new(&style().to_string(), View::tile(0, 0, 0, 128)).unwrap();
        assert_eq!(urls(&r), ["/first"]);
        assert_eq!(urls(&r), ["/first"]);
        r.provide("/first", None);
        assert_eq!(urls(&r), ["/second"]);
        r.provide("/second", Some(b"wOF2"));
        assert!(urls(&r).is_empty());
        assert!(r.render().is_ok());
    }

    #[test]
    fn fallback_shapes_the_whole_cluster_in_one_face() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/render/assets/fonts");
        let primary =
            std::fs::read(assets.join("noto-sans-khmer/files/noto-sans-khmer-khmer-400-normal.woff2")).unwrap();
        let backup =
            std::fs::read(assets.join("noto-sans-hebrew/files/noto-sans-hebrew-latin-400-normal.woff2")).unwrap();
        let draw = |name: &str, stack: &[&str]| {
            let mut spec = style();
            spec["font-faces"] = json!({"First":"/khmer", "Second":"/latin"});
            spec["sources"]["a"]["data"]["properties"]["name"] = json!(name);
            spec["layers"][0]["layout"]["text-font"] = json!(stack);
            let mut r = Renderer::new(&spec.to_string(), View::tile(0, 0, 0, 128)).unwrap();
            for _ in 0..2 {
                for url in urls(&r) {
                    r.provide(
                        &url,
                        Some(match url.as_str() {
                            "/khmer" => &primary,
                            "/latin" => &backup,
                            _ => unreachable!(),
                        }),
                    );
                }
            }
            assert!(urls(&r).is_empty());
            r.render().unwrap()
        };
        // Khmer covers A but lacks the combining acute. The second font has both.
        let combined = draw("A\u{301}", &["Second"]);
        assert!(combined.as_chunks::<4>().0.iter().any(|px| px[3] != 0));
        assert!(combined != draw("A", &["First"]));
        assert!(combined == draw("A\u{301}", &["First", "Second"]));
    }

    #[test]
    fn alternate_comparison_survives_eviction_of_the_normal_bitmap() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/render/assets/fonts/noto-sans-hebrew/files/noto-sans-hebrew-latin-400-normal.woff2");
        let bytes = std::fs::read(path).unwrap();
        let face = Face::new(decode::sfnt(&bytes, MAX_FONT_BYTES).unwrap().into(), &[]).unwrap();
        let mut cache = Cache::default();
        let normal = cache.glyph(&face, 0, "A", None, false).unwrap();
        let _other = cache.glyph(&face, 0, "B", None, false).unwrap();
        assert!(Rc::ptr_eq(&normal, &cache.glyph(&face, 0, "A", None, false).unwrap()));
        // The repeated A gets a second chance, then even it is evicted.
        cache.evict();
        assert!(cache.entries.contains_key(&Lookup(0, "A", false)));
        assert_eq!(cache.bytes, normal.bitmap.capacity());
        cache.evict();
        assert!(cache.entries.is_empty());
        assert_eq!(cache.bytes, 0);
        assert!(cache.glyph(&face, 0, "A", Some(&normal), false).is_none());
        assert_eq!(cache.bytes, 0);
    }

    #[test]
    fn arabic_base_range_is_considered_for_contextual_forms() {
        let mut spec = style();
        spec["font-faces"] = json!({"Primary":[{"url":"/arabic","unicode-range":["U+0600-06FF"]}]});
        spec["sources"]["a"]["data"]["properties"]["name"] = json!("بلا");
        spec["glyphs"] = json!("/pbf/{range}");
        let mut r = Renderer::new(&spec.to_string(), View::tile(0, 0, 0, 128)).unwrap();
        assert_eq!(urls(&r), ["/arabic"]);
        r.provide("/arabic", None);
        // A failed face still allows the original PBF presentation form lookup.
        assert_eq!(urls(&r), ["/pbf/65024-65279"]);
    }

    #[test]
    fn uncovered_characters_and_failed_files_fall_back_to_pbf() {
        let mut spec = style();
        spec["glyphs"] = json!("/pbf/{fontstack}/{range}");
        spec["sources"]["a"]["data"]["properties"]["name"] = json!("ABCあ");
        let mut r = Renderer::new(&spec.to_string(), View::tile(0, 0, 0, 128)).unwrap();
        let japanese = "/pbf/Primary,Backup/12288-12543";
        assert_eq!(urls(&r), ["/first", japanese]);
        r.provide(japanese, None);
        r.provide("/first", Some(b"OTTO"));
        assert_eq!(urls(&r), ["/second"]);
        r.provide("/second", None);
        let latin = "/pbf/Primary,Backup/0-255";
        assert_eq!(urls(&r), [latin]);
        r.provide(latin, None);
        assert!(urls(&r).is_empty());
        assert!(r.render().is_ok());
    }
}

#[cfg(test)]
mod hostile_input {
    use crate::{Renderer, View};
    use serde_json::json;

    fn font() -> Vec<u8> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/render/assets/fonts");
        std::fs::read(root.join("noto-sans-devanagari/files/noto-sans-devanagari-devanagari-400-normal.woff2")).unwrap()
    }

    fn render(text: &str, mode: &str, bytes: &[u8]) -> Vec<u8> {
        let spec = json!({"version":8,"font-faces":{"F":"/f"},
            "sources":{"a":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
            "layers":[{"id":"t","type":"symbol","source":"a","layout":{"text-font":["F"],"text-field":text,
              "text-writing-mode":[mode],"text-size":30}}]});
        let mut r = Renderer::new(&spec.to_string(), View::tile(0, 0, 0, 128)).unwrap();
        for n in r.needs() {
            r.provide(&n.url, Some(bytes));
        }
        r.render().unwrap()
    }

    #[test]
    fn damaged_fonts_fall_back_without_panicking() {
        let good = font();
        assert!(render("कि", "horizontal", &good).chunks(4).any(|p| p[3] != 0));
        let mut seed = 1u64;
        for i in 0..400 {
            let mut bad = good.clone();
            for _ in 0..1 + i % 4 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                // Half of the cases damage the header and table directory.
                let at = (seed >> 33) as usize % if i % 2 == 0 { 200 } else { bad.len() };
                bad[at] ^= (seed >> 8) as u8 | 1;
            }
            render("कि नमस्ते", "horizontal", &bad);
        }
        for len in [0, 4, 47, 48, 60, 100, good.len() / 2, good.len() - 1] {
            render("कि", "horizontal", &good[..len]);
        }
    }

    #[test]
    fn oversized_and_orphaned_clusters_render() {
        let good = font();
        let marks: String = std::iter::once('क').chain(std::iter::repeat_n('\u{094D}', 2000)).collect();
        let chain = "क्".repeat(3000);
        for text in [marks.as_str(), &chain, "\u{094D}\u{093F}", "（क）", "क\u{200D}", "\u{0903}"] {
            for mode in ["horizontal", "vertical"] {
                render(text, mode, &good);
            }
        }
    }
}
