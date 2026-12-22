//! Host glyphs. By default they are drawn from the fixture fonts in Rust.
//! The same font stack table is used for the entire suite.
//! No fixture IDs, placement data or reference images are passed to the renderer.
use ml2drender::{CompiledStyle, LocalFont, LocalGlyphMetrics, LocalGlyphs};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Entry {
    text: String,
    width: usize,
    height: usize,
    data: Vec<u8>,
    metrics: GlyphMetrics,
}

#[derive(Deserialize)]
struct GlyphMetrics {
    width: f64,
    height: f64,
    left: f64,
    top: f64,
    advance: f64,
}

/// Glyphs drawn in Rust from the OFL fonts that scripts/fetch-font-faces.py
/// installs. Each grapheme comes from the first listed font that covers it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FontEntry {
    fonts: Vec<String>,
    #[serde(default)]
    unhinted: bool,
    #[serde(default)]
    synthetic_bold: bool,
    text: Vec<String>,
}

/// crates/cli/tests/local-glyphs.json
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    stacks: BTreeMap<String, FontEntry>,
}

fn config() -> Config {
    serde_json::from_str(include_str!("../../tests/local-glyphs.json")).expect("invalid tests/local-glyphs.json")
}

// ML2D_LOCAL_GLYPHS replaces all fonts (an empty value disables them).
// ML2D_LOCAL_GLYPH_OVERLAY replaces only the supplied stack/grapheme pairs.
fn load() -> Result<Option<LocalGlyphs>, String> {
    let (path, mut out) = match (std::env::var_os("ML2D_LOCAL_GLYPHS"), std::env::var_os("ML2D_LOCAL_GLYPH_OVERLAY")) {
        (Some(_), Some(_)) => return Err("choose a replacement or an overlay for local glyphs".into()),
        (Some(path), None) if path.is_empty() => return Ok(None),
        (Some(path), None) => (path, LocalGlyphs::default()),
        (None, Some(path)) => (path, load_fonts()?),
        (None, None) => return load_fonts().map(Some),
    };
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let input: BTreeMap<String, Vec<Entry>> =
        serde_json::from_reader(std::io::BufReader::new(file)).map_err(|e| e.to_string())?;
    for (stack, entries) in input {
        for g in entries {
            let GlyphMetrics { width, height, left, top, advance } = g.metrics;
            if g.width as f64 != 2. * width + 12. || g.height as f64 != 2. * height + 12. {
                return Err("invalid 2x glyph dimensions".to_owned());
            }
            let metrics = LocalGlyphMetrics { width, height, left, top, advance };
            out.insert(&stack, &g.text, metrics, &g.data)?;
        }
    }
    Ok(Some(out))
}

fn load_fonts() -> Result<LocalGlyphs, String> {
    let assets = crate::workspace().join("fixtures/render/assets");
    let mut out = LocalGlyphs::default();
    for (stack, entry) in config().stacks {
        let fonts = entry
            .fonts
            .iter()
            .map(|f| {
                let bytes = std::fs::read(assets.join(f)).map_err(|e| format!("{f}: {e}"))?;
                let font = LocalFont::new(&bytes).ok_or_else(|| format!("{f}: unsupported font"))?;
                let font = if entry.unhinted { font.with_unhinted_outlines() } else { font };
                Ok::<_, String>(if entry.synthetic_bold { font.with_synthetic_bold() } else { font })
            })
            .collect::<Result<Vec<_>, _>>()?;
        for text in &entry.text {
            let font =
                fonts.iter().find(|f| f.covers(text)).ok_or_else(|| format!("{stack}: no font covers {text:?}"))?;
            if !out.insert_from_font(&stack, text, font)? {
                return Err(format!("{stack}: cannot draw {text:?}"));
            }
        }
    }
    Ok(out)
}

pub(super) fn compile(json: &str) -> Result<CompiledStyle, String> {
    thread_local! {
        static LOCAL: Result<Option<LocalGlyphs>, String> = load();
    }
    LOCAL.with(|atlas| {
        match atlas.as_ref().map_err(Clone::clone)? {
            Some(a) => CompiledStyle::compile_with_local_glyphs(json, a),
            None => CompiledStyle::compile(json),
        }
        .map_err(|e| e.to_string())
    })
}
