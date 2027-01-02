//! Optional 2x SDFs produced by the host. This is an immutable snapshot at
//! compile time: inline source filters may run before the first needs() call.
use super::{FontFaces, Variants};
use crate::hash::HashMap;
use crate::symbol::glyphs::{FontStack, Glyph, Metrics};
use crate::symbol::{shaping, unicode};
use std::rc::Rc;
use std::sync::Arc;

#[derive(Clone, Default)]
struct Atlas {
    stacks: HashMap<String, HashMap<String, Arc<Glyph>>>,
    // is-supported-script has no font stack. Index whole clusters, not
    // individual marks that happen to be part of another cluster.
    // Shared with the style's is-supported-script check.
    clusters: Arc<std::collections::BTreeSet<String>>,
}

/// A host's pre-rasterized glyphs keyed by font stack and grapheme.
/// Clones share the data until the next insertion.
#[derive(Clone, Default)]
pub struct LocalGlyphs(Arc<Atlas>);

impl LocalGlyphs {
    /// Supply one horizontal glyph. Metrics are at 24 px per em, the SDF
    /// at 48 px per em with six texels of padding on each side. Positions
    /// use the same baseline as GL JS StyleGlyph. Reject inconsistent data.
    pub fn insert(&mut self, stack: &str, text: &str, metrics: Metrics, sdf: &[u8]) -> Result<(), &'static str> {
        check_key(stack, text)?;
        let side = |x: f64| (0.0..=250.0).contains(&x) && (2. * x).fract() == 0.;
        if !side(metrics.width)
            || !side(metrics.height)
            || ![metrics.left, metrics.top, metrics.advance].iter().all(|v| v.abs() <= 512.)
            || sdf.len() != ((2. * metrics.width) as usize + 12) * ((2. * metrics.height) as usize + 12)
        {
            return Err("invalid local glyph metrics or bitmap length");
        }
        let glyph = Glyph::local(sdf, metrics).ok_or("invalid local glyph bitmap")?;
        self.put(stack, text, glyph);
        Ok(())
    }

    /// Rasterize one grapheme from `font` in Rust instead of taking a host
    /// bitmap. The layout matches [`Self::insert`]. Returns `Ok(false)` when
    /// the font lacks a glyph for any part of the grapheme.
    pub fn insert_from_font(&mut self, stack: &str, text: &str, font: &LocalFont) -> Result<bool, &'static str> {
        check_key(stack, text)?;
        let glyph = font.face.draw(&mut font.scale.borrow_mut(), text, false, false);
        Ok(glyph.map(|g| self.put(stack, text, g)).is_some())
    }

    fn put(&mut self, stack: &str, text: &str, glyph: Glyph) {
        let atlas = Arc::make_mut(&mut self.0);
        if !unicode::is_supported_script(text) {
            Arc::make_mut(&mut atlas.clusters).insert(text.to_owned());
        }
        atlas.stacks.entry(stack.to_owned()).or_default().insert(text.to_owned(), Arc::new(glyph));
    }

    pub(super) fn has_stack(&self, stack: &str) -> bool {
        self.0.stacks.contains_key(stack)
    }

    pub(super) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub(super) fn lookup(&self, stack: &str, text: &str) -> Option<Rc<Glyph>> {
        let g = self.0.stacks.get(stack)?.get(text)?;
        Some(Rc::new(Glyph {
            bitmap: g.bitmap.clone(),
            bw: g.bw,
            bh: g.bh,
            metrics: g.metrics,
            double: g.double,
            reserved: g.reserved,
        }))
    }
}

fn check_key(stack: &str, text: &str) -> Result<(), &'static str> {
    if stack.trim().is_empty()
        || text.is_empty()
        || text.len() > 256
        || text.chars().any(char::is_control)
        || shaping::clusters(text).len() != 1
    {
        return Err("expected a font stack and a single grapheme");
    }
    Ok(())
}

/// A decoded OpenType, TrueType or WOFF2 font for [`LocalGlyphs::insert_from_font`].
pub struct LocalFont {
    face: super::raster::Face,
    scale: std::cell::RefCell<swash::scale::ScaleContext>,
}

impl LocalFont {
    /// GL JS fixture host only. A last-resort face retains the missing glyph's advance.
    #[cfg(feature = "render-tests")]
    #[doc(hidden)]
    pub fn fixture_face(mut self, scale: f32, bold: bool, last_resort: bool) -> Self {
        assert!((0.5..=1.).contains(&scale));
        self.face.fixture = Some(super::raster::FixtureRaster { scale, bold, last_resort });
        self
    }

    pub fn new(bytes: &[u8]) -> Option<Self> {
        let face = super::raster::Face::new(super::decode::sfnt(bytes, super::MAX_FONT_BYTES)?.into(), &[])?;
        Some(Self { face, scale: Default::default() })
    }

    /// Rasterize unhinted outlines on a quarter-texel vertical grid. Useful
    /// for canvas-style fallbacks that preserve fractional stem positions.
    /// This changes the ink mask, never the shaped advances.
    #[must_use]
    pub fn with_unhinted_outlines(mut self) -> Self {
        self.face.host_rasterizer().hints = None;
        self
    }

    /// Thicken a regular face when the requested heavier weight is missing.
    /// Apply a 0.03 em stroke and increase edge coverage without changing advances.
    #[must_use]
    pub fn with_synthetic_bold(mut self) -> Self {
        self.face.host_rasterizer().synthetic_bold = true;
        self
    }

    /// Whether the font maps every code point of `text` to a glyph.
    pub fn covers(&self, text: &str) -> bool {
        text.chars().all(|c| self.face.covers(c as u32))
    }
}

impl FontFaces {
    pub(crate) fn attach(style: &mut crate::style::Style, glyphs: &LocalGlyphs) {
        if glyphs.0.stacks.is_empty() {
            return;
        }
        let original = style.font_faces.take();
        let declarations = original.as_ref().map(|f| f.declarations.clone()).unwrap_or_default();
        let clusters = Arc::clone(&glyphs.0.clusters);
        let fallback = original.as_ref().map(|f| Arc::clone(&f.supported_script));
        let supported_script = Arc::new(move |text: &str| {
            let supports =
                |s: &str| fallback.as_ref().map_or_else(|| unicode::is_supported_script(s), |check| check(s));
            supports(text) || shaping::clusters(text).into_iter().all(|s| supports(s) || clusters.contains(s))
        });
        style.font_faces = Some(Arc::new(Self { declarations, supported_script, local: Some(glyphs.clone()) }));
    }
}

impl super::Faces {
    // Complete ASCII ranges never use a host SDF. Keep the single-line
    // shaping fast path even when the host knows this stack.
    pub(in crate::symbol) fn may_use_local(&self, stack: &str, text: &str, font: Option<&FontStack>) -> bool {
        self.local.as_ref().is_some_and(|host| host.has_stack(stack))
            && (!text.is_ascii() || font.is_none_or(|f| f.range_failed(0)))
    }

    pub(in crate::symbol) fn fallback(
        &self,
        stack: &str,
        text: &str,
        font: Option<&FontStack>,
        has_pbf: bool,
    ) -> Option<Variants> {
        let host = self.local.as_ref()?;
        let c = text.chars().next()?;
        // On progressive frames the stack may not exist yet. Only fall back
        // for an ordinary character after its range request has failed.
        if has_pbf
            && c.len_utf8() == text.len()
            && unicode::pbf_supports(c)
            && font.is_none_or(|f| !f.range_failed(c as u32 / 256))
        {
            return None;
        }
        let normal = host.lookup(stack, text)?;
        // Wait for the same face chosen by requests(), even without a PBF URL.
        if self.has_declarations()
            && self.candidates(stack, c as u32).next().is_some_and(|id| matches!(self.faces[id], super::State::Pending))
        {
            return None;
        }
        Some(Variants { normal, alternate: None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::symbol::glyphs::Glyphs;
    use crate::{CompiledStyle, Renderer, View};
    use serde_json::json;
    use std::collections::BTreeSet;

    fn metrics() -> Metrics {
        Metrics { width: 8., height: 8., left: 0., top: -14., advance: 10. }
    }

    fn insert(host: &mut LocalGlyphs, text: &str, alpha: u8) {
        host.insert("Test", text, metrics(), &[alpha; 28 * 28]).unwrap();
    }

    fn spec(text: &str) -> serde_json::Value {
        json!({"version":8,"sources":{"p":{"type":"geojson","data":{"type":"FeatureCollection",
            "features":[{"type":"Feature","properties":{"name":text},"geometry":{"type":"Point","coordinates":[0,0]}}]}}},
            "layers":[{"id":"label","source":"p","type":"symbol","layout":{"text-font":["Test"],
            "text-field":["get","name"],"text-size":24}}]})
    }

    #[test]
    fn strict_dimensions_and_single_cluster() {
        let mut atlas = LocalGlyphs::default();
        let data = [255; 28 * 28];
        for bad in ["", "AB", "\n", "x\u{0}"] {
            assert!(atlas.insert("Test", bad, metrics(), &data).is_err());
        }
        for width in [-1., f64::NAN, f64::INFINITY, 8.125, 1.0e20] {
            assert!(atlas.insert("Test", "A", Metrics { width, ..metrics() }, &data).is_err());
        }
        assert!(atlas.insert("Test", "A", metrics(), &data[..50]).is_err());
        assert!(atlas.insert("Test", "A", Metrics { left: f64::NAN, ..metrics() }, &data).is_err());
        insert(&mut atlas, "दे", 255);
        assert!(atlas.lookup("Other", "दे").is_none());
        assert!(atlas.lookup("Test", "द").is_none());
        assert!(atlas.lookup("Test", "दे").unwrap().double);
    }

    #[test]
    fn host_coverage_before_inline_filters_and_no_stale_glyphs() {
        let mut spec = spec("दे");
        spec["sources"]["p"]["filter"] = json!(["is-supported-script", ["get", "name"]]);
        let json = spec.to_string();
        let mut atlas = LocalGlyphs::default();
        insert(&mut atlas, "दे", 255);
        let first = CompiledStyle::compile_with_local_glyphs(&json, &atlas).unwrap();
        assert!((first.style.script_check())("दे"));
        assert!(!(first.style.script_check())("दि"));
        insert(&mut atlas, "दे", 0);
        let second = CompiledStyle::compile_with_local_glyphs(&json, &atlas).unwrap();
        let mut r = Renderer::from_style(&first, View::tile(0, 0, 0, 128));
        assert!(r.needs().is_empty());
        let visible = r.render().unwrap();
        assert!(visible.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
        r.set_compiled_style(&second);
        let empty = r.render().unwrap();
        assert!(empty.as_chunks::<4>().0.iter().all(|p| p[3] == 0));
        r.set_compiled_style(&first);
        assert_eq!(r.render().unwrap(), visible);
        r.set_style(&json).unwrap();
        assert_eq!(r.render().unwrap(), empty);
    }

    #[test]
    fn preview_waits_for_a_pbf_range_before_using_a_host_glyph() {
        let mut spec = spec("A");
        spec["glyphs"] = json!("/{fontstack}/{range}.pbf");
        let mut atlas = LocalGlyphs::default();
        insert(&mut atlas, "A", 255);
        let compiled = CompiledStyle::compile_with_local_glyphs(&spec.to_string(), &atlas).unwrap();
        let view = View { tiled: false, ..View::tile(0, 0, 0, 128) };
        for bytes in [Some(&[][..]), None] {
            let mut renderer = Renderer::from_style(&compiled, view);
            let url = renderer.needs().into_iter().find(|r| r.url.ends_with(".pbf")).unwrap().url;
            let (pending, _) = renderer.render_frame(0, None).unwrap();
            renderer.provide(&url, bytes);
            assert!(renderer.needs().is_empty());
            let settled = renderer.render().unwrap();
            let visible = |rgba: &[u8]| rgba.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
            assert_eq!(visible(&settled) > 0, bytes.is_none());
            assert_eq!(visible(&pending), 0, "a pending range is not a failed range");
        }
    }

    #[test]
    fn failed_range_allows_fallback_but_successful_range_does_not() {
        let mut spec = spec("A");
        spec["glyphs"] = json!("/{fontstack}/{range}.pbf");
        let mut atlas = LocalGlyphs::default();
        insert(&mut atlas, "A", 255);
        insert(&mut atlas, "Ā", 255);
        insert(&mut atlas, "दे", 255);
        let compiled = CompiledStyle::compile_with_local_glyphs(&spec.to_string(), &atlas).unwrap();
        for bytes in [None, Some(&[][..])] {
            let mut glyphs = Glyphs::from_style(&compiled.style);
            glyphs.provide(("Test".to_owned(), 0), &BTreeSet::from([65]), bytes);
            let faces = glyphs.faces.as_ref().unwrap();
            let font = glyphs.stack("Test");
            assert_eq!(faces.fallback("Test", "A", font, true).is_some(), bytes.is_none());
            assert!(faces.fallback("Test", "Ā", font, true).is_none()); // range 1 is still pending
            assert!(faces.fallback("Test", "दे", font, true).is_some()); // PBF cannot serve the cluster
        }
    }

    #[test]
    fn declared_font_selection_still_precedes_host_glyphs() {
        let mut spec = spec("A");
        spec["font-faces"] = json!({"Test":[{"url":"declared.ttf","unicode-range":["U+0041"]}]});
        let mut atlas = LocalGlyphs::default();
        insert(&mut atlas, "A", 255);
        let style = CompiledStyle::compile_with_local_glyphs(&spec.to_string(), &atlas).unwrap();
        let view = View { tiled: false, ..View::tile(0, 0, 0, 128) };
        let mut r = Renderer::from_style(&style, view);
        assert!(r.needs().iter().any(|n| n.url == "declared.ttf"));
        let (pending, _) = r.render_frame(0, None).unwrap();
        assert!(pending.as_chunks::<4>().0.iter().all(|p| p[3] == 0));
        r.provide("declared.ttf", None);
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap().as_chunks::<4>().0.iter().any(|p| p[3] > 0));
    }

    #[test]
    fn host_rasterization_preserves_advances_and_default_masks() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/render/assets/fonts/arimo/files/arimo-latin-400-normal.woff2");
        let bytes = std::fs::read(path).unwrap();
        let font = || LocalFont::new(&bytes).unwrap();
        let draw = |face: LocalFont| {
            let mut glyphs = LocalGlyphs::default();
            assert_eq!(glyphs.insert_from_font("Host", "e", &face), Ok(true));
            glyphs.lookup("Host", "e").unwrap()
        };
        let normal = draw(font());
        let unhinted = draw(font().with_unhinted_outlines());
        let bold = draw(font().with_synthetic_bold());
        assert_eq!(normal.metrics.advance, unhinted.metrics.advance);
        assert_eq!(normal.metrics.advance, bold.metrics.advance);
        assert_ne!(normal.bitmap, unhinted.bitmap);
        let ink = |g: &Glyph| g.bitmap.iter().filter(|&&p| p >= 192).count();
        assert!(ink(&bold) > ink(&normal));
        assert_eq!(normal.bitmap, draw(font()).bitmap);
        assert_eq!(
            draw(font().with_synthetic_bold().with_unhinted_outlines()).bitmap,
            draw(font().with_unhinted_outlines().with_synthetic_bold()).bitmap
        );
    }

    #[test]
    fn rust_rasterized_glyphs_use_the_host_layout() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "../../fixtures/render/assets/fonts/noto-sans-devanagari/files/noto-sans-devanagari-devanagari-400-normal.woff2",
        );
        let font = LocalFont::new(&std::fs::read(path).unwrap()).unwrap();
        assert!(LocalFont::new(b"not a font").is_none());
        assert!(font.covers("दे") && !font.covers("A"));
        let mut atlas = LocalGlyphs::default();
        assert!(atlas.insert_from_font("Test", "AB", &font).is_err());
        assert_eq!(atlas.insert_from_font("Test", "A", &font), Ok(false));
        assert_eq!(atlas.insert_from_font("Test", "दे", &font), Ok(true));
        let glyph = atlas.lookup("Test", "दे").unwrap();
        // Same bitmap and metrics as a declared font face draws for this cluster.
        let drawn = font.face.draw(&mut Default::default(), "दे", false, false).unwrap();
        assert!(glyph.double && glyph.bitmap == drawn.bitmap && glyph.metrics == drawn.metrics);
        let style = CompiledStyle::compile_with_local_glyphs(&spec("दे").to_string(), &atlas).unwrap();
        let mut r = Renderer::from_style(&style, View::tile(0, 0, 0, 128));
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap().as_chunks::<4>().0.iter().any(|p| p[3] > 0));
    }

    #[test]
    fn text_quality_narrows_the_edge_and_switches_back() {
        // A horizontal distance ramp so the edge width decides partial coverage.
        let ramp: Vec<u8> = (0..28 * 28).map(|i| ((i % 28) * 255 / 27) as u8).collect();
        let mut atlas = LocalGlyphs::default();
        atlas.insert("Test", "दे", metrics(), &ramp).unwrap();
        for globe in [false, true] {
            let mut spec = spec("दे");
            if globe {
                spec["projection"] = json!({"type":"globe"});
                spec["layers"][0]["layout"]["text-pitch-alignment"] = json!("map");
                spec["sources"]["p"]["data"]["features"][0]["geometry"]["coordinates"] = json!([24, 12]);
            }
            let style = CompiledStyle::compile_with_local_glyphs(&spec.to_string(), &atlas).unwrap();
            let view = View { zoom: 0., tiled: false, ..View::tile(0, 0, 0, 128) };
            let mut r = Renderer::from_style(&style, view);
            assert_eq!(r.projection.is_active(), globe);
            assert!(r.needs().is_empty());
            // Distance from fully transparent or opaque, summed over the image.
            let partial =
                |img: &[u8]| img.as_chunks::<4>().0.iter().map(|p| u32::from(p[3].min(255 - p[3]))).sum::<u32>();
            let gljs = r.render().unwrap();
            r.set_text_quality(crate::TextQuality::Sharp);
            let sharp = r.render().unwrap();
            assert!(
                partial(&sharp) < partial(&gljs),
                "globe={globe}, sharp={}, gljs={}",
                partial(&sharp),
                partial(&gljs)
            );
            r.set_text_quality(crate::TextQuality::GlJs);
            assert_eq!(r.render().unwrap(), gljs);
        }
    }
}
