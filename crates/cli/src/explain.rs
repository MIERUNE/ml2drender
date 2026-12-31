//! `ml2drender explain`: why a label does or does not show in a view.
use crate::term::tty::{ResourceLoader, load_style_source};
use ml2drender::{LabelOutcome, LabelReport, LocalGlyph, Renderer, View};
use std::fmt::Write;
use std::path::{Path, PathBuf};

pub const USAGE: &str = "usage: ml2drender explain <style.json|url> <label> [--center <lng,lat>] [--zoom <z>] \
     [--bearing <deg>] [--size <width>x<height>] [--assets <dir>]";

struct Options {
    style: String,
    label: String,
    center: Option<[f64; 2]>,
    zoom: Option<f64>,
    bearing: Option<f64>,
    size: [u32; 2],
    assets: PathBuf,
}

fn pair<T: std::str::FromStr>(value: &str, separator: char) -> Option<[T; 2]> {
    let (a, b) = value.split_once(separator)?;
    Some([a.trim().parse().ok()?, b.trim().parse().ok()?])
}

fn finite(value: &str) -> Option<f64> {
    value.parse::<f64>().ok().filter(|n| n.is_finite())
}

fn parse(root: &Path, args: &[String]) -> Option<Options> {
    let [style, label, rest @ ..] = args else { return None };
    let mut o = Options {
        style: style.clone(),
        label: label.clone(),
        center: None,
        zoom: None,
        bearing: None,
        size: [512, 512],
        assets: root.join("fixtures/render/assets"),
    };
    for option in rest.chunks(2) {
        let [key, value] = option else { return None };
        match key.as_str() {
            "--center" => {
                let [lng, lat] = pair::<f64>(value, ',')?;
                if !lng.is_finite() || !lat.is_finite() {
                    return None;
                }
                o.center = Some([lng, lat]);
            }
            "--zoom" => o.zoom = Some(finite(value)?),
            "--bearing" => o.bearing = Some(finite(value)?),
            "--size" => {
                let [w, h] = pair::<u32>(value, 'x')?;
                if w == 0 || h == 0 {
                    return None;
                }
                o.size = [w, h];
            }
            "--assets" => o.assets = value.into(),
            _ => return None,
        }
    }
    Some(o)
}

pub fn run(root: &Path, args: &[String]) {
    let Some(options) = parse(root, args) else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    match explain(&options) {
        Ok(text) => print!("{text}"),
        Err(e) => {
            eprintln!("explain: {e}");
            std::process::exit(1);
        }
    }
}

fn explain(o: &Options) -> Result<String, String> {
    let (json, dir) = load_style_source(&o.style, Some(&o.assets))?;
    let style: serde_json::Value = serde_json::from_str(&json).map_err(|e| format!("invalid style: {e}"))?;
    let number = |key: &str| style[key].as_f64().unwrap_or(0.0);
    let center = || [0, 1].map(|i| style["center"][i].as_f64().unwrap_or(0.0));
    let zoom = o.zoom.unwrap_or_else(|| number("zoom"));
    let view = View {
        center: o.center.unwrap_or_else(center),
        zoom,
        bearing: o.bearing.unwrap_or_else(|| number("bearing")),
        width: o.size[0],
        height: o.size[1],
        tiled: false,
        ..View::tile(0, 0, 0, 512)
    };
    let mut renderer = Renderer::new(&json, view).map_err(|e| format!("{e:?}"))?;
    renderer.enable_label_reports();
    // As in a browser, the host draws ideographs and kana. Their boxes only depend on the metrics.
    renderer.set_local_ideographs(true);
    let blank = vec![0; 56 * 56];
    let mut loader = ResourceLoader::new(Some(o.assets.clone()), dir, None);
    for _ in 0..32 {
        let needs = renderer.needs();
        let ideographs = renderer.local_glyph_needs();
        for (font, codepoints) in &ideographs {
            let glyph = |&codepoint: &u32| LocalGlyph {
                codepoint,
                width: 22.0,
                height: 22.0,
                left: 1.0,
                top: -1.0,
                advance: 24.0,
                sdf: &blank,
            };
            renderer.provide_local_glyphs(font, &codepoints.iter().map(glyph).collect::<Vec<_>>());
        }
        if needs.is_empty() && ideographs.is_empty() {
            let reports = renderer.explain_label(&o.label).map_err(|e| format!("{e:?}"))?;
            let mut text = describe(&o.label, zoom, &reports);
            if style["glyphs"].is_null() {
                text += "note: the style has no glyphs, so only fonts it declares can draw text\n";
            }
            return Ok(text);
        }
        for resource in needs {
            let (bytes, error) = loader.fetch_blocking(&resource.url);
            if let Some(error) = error {
                return Err(error);
            }
            renderer.provide(&resource.url, bytes.as_deref());
        }
    }
    Err("the style keeps asking for resources".into())
}

/// What to say of an outcome, and how close the label came to showing: a feature that shows
/// somewhere needs no other explanation, and a layer that filters it out says the least.
fn reason(outcome: &LabelOutcome) -> (u8, String) {
    match outcome {
        LabelOutcome::Shown => (0, "shown".into()),
        LabelOutcome::Transparent => (1, "not visible: text-opacity is 0".into()),
        LabelOutcome::Blocked(by) => {
            let mut text = String::from("hidden: ");
            for (i, b) in by.iter().enumerate() {
                let part = if b.icon { "its icon" } else { "it" };
                let _ = match (i, b.text.is_empty()) {
                    (0, false) => write!(text, "{part} collides with {:?} of layer {}", b.text, b.layer),
                    (0, true) => write!(text, "{part} collides with an icon of layer {}", b.layer),
                    (_, false) => write!(text, ", {:?} of {}", b.text, b.layer),
                    (_, true) => write!(text, ", an icon of {}", b.layer),
                };
                if let (0, Some([x1, y1, x2, y2])) = (i, b.bounds) {
                    let _ = write!(text, " at {:.0},{:.0}", (x1 + x2) / 2.0, (y1 + y2) / 2.0);
                }
            }
            (2, text)
        }
        LabelOutcome::TileEdge => (3, "hidden: it would cross the edge of its tile".into()),
        LabelOutcome::BehindGlobe => (4, "hidden: it is behind the globe".into()),
        LabelOutcome::MissingGlyphs => (5, "hidden: its font has none of its characters".into()),
        LabelOutcome::NoRoom => (6, "hidden: its line is too short or too bent for the label".into()),
        LabelOutcome::Outside => (7, "outside the image".into()),
        LabelOutcome::LayerHidden => (8, "the layer is hidden at this zoom".into()),
        LabelOutcome::EmptyText => (9, "text-field is empty for this feature".into()),
        LabelOutcome::Filtered => (10, "not selected by the filter".into()),
    }
}

fn describe(name: &str, zoom: f64, reports: &[LabelReport]) -> String {
    if reports.is_empty() {
        return format!(
            "{name:?}: no feature of a symbol layer has this label or name in the tiles of this view (zoom {zoom})\n"
        );
    }
    // The same feature comes from several tiles and goes to several layers.
    type Key<'a> = (&'a str, Option<&'a str>, Option<&'a str>);
    let mut features: Vec<(Key, Vec<&LabelReport>)> = Vec::new();
    for r in reports {
        let key = (r.source.as_str(), r.source_layer.as_deref(), r.feature_id.as_deref());
        match features.iter_mut().find(|(k, _)| *k == key) {
            Some((_, list)) => list.push(r),
            None => features.push((key, vec![r])),
        }
    }
    features.sort_by_key(|(_, list)| list.iter().map(|r| reason(&r.outcome).0).min());
    let mut out = String::new();
    for ((source, source_layer, id), list) in features {
        let _ = write!(out, "{name:?} in {source}");
        let _ = source_layer.map(|l| write!(out, "/{l}"));
        let _ = id.map(|id| write!(out, " (id {id})"));
        out.push('\n');
        // Per reason, its layers and the first anchor.
        let mut lines: Vec<(u8, String, Vec<&str>, Option<[f64; 2]>, usize)> = Vec::new();
        for r in list {
            let (rank, mut text) = reason(&r.outcome);
            if rank < 8 && r.text.split_whitespace().ne(name.split_whitespace()) {
                let _ = write!(text, " (label {:?})", r.text);
            }
            match lines.iter_mut().find(|l| l.1 == text) {
                Some(line) => {
                    line.4 += 1;
                    if !line.2.contains(&r.layer.as_str()) {
                        line.2.push(&r.layer);
                    }
                }
                None => lines.push((rank, text, vec![&r.layer], r.anchor, 1)),
            }
        }
        lines.sort_by_key(|l| l.0);
        for (rank, text, layers, anchor, count) in lines {
            let _ = write!(out, "  {}: {text}", layers.join(", "));
            if let Some([x, y]) = anchor {
                let _ = write!(out, " [anchor {x:.0},{y:.0}]");
            }
            if count > 1 && rank < 8 {
                let _ = write!(out, " x{count}");
            }
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_rejects_non_finite_and_zero_size() {
        let root = Path::new(".");
        let call = |extra: &[&str]| {
            let mut args = vec!["style.json".to_string(), "Tokyo".to_string()];
            args.extend(extra.iter().map(|s| (*s).to_string()));
            parse(root, &args)
        };
        assert!(call(&["--center", "NaN,0"]).is_none());
        assert!(call(&["--center", "0,inf"]).is_none());
        assert!(call(&["--zoom", "NaN"]).is_none());
        assert!(call(&["--zoom", "inf"]).is_none());
        assert!(call(&["--bearing", "-inf"]).is_none());
        assert!(call(&["--size", "0x512"]).is_none());
        assert!(call(&["--size", "512x0"]).is_none());
        let ok = call(&["--center", "139.7,35.6", "--zoom", "10", "--bearing", "15", "--size", "256x128"]).unwrap();
        assert_eq!(ok.size, [256, 128]);
    }
}
