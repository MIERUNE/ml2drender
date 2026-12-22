//! Optional host glyphs. The same font stack table is used for the entire suite.
//! No fixture IDs, placement data or reference images are passed to the renderer.
use ml2drender::{CompiledStyle, LocalGlyphMetrics, LocalGlyphs};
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

fn load() -> Result<Option<LocalGlyphs>, String> {
    let Some(path) = std::env::var_os("ML2D_LOCAL_GLYPHS") else { return Ok(None) };
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let input: BTreeMap<String, Vec<Entry>> =
        serde_json::from_reader(std::io::BufReader::new(file)).map_err(|e| e.to_string())?;
    let mut out = LocalGlyphs::default();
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
