//! Runs maplibre-gl-js render tests (fixtures/render) and reports pass rates.

mod flat;
#[cfg(feature = "font-faces")]
mod local;
#[cfg(feature = "font-faces")]
pub(crate) use local::ideographs_enabled;
mod metal;
mod structure;
mod video;

use crate::{Tally, find_files, pixelmatch, quality, read_json};
use ml2drender::expression;
use ml2drender::reproject::ProjectedView;
use ml2drender::{LayerEdit, Projection, Renderer, View};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

/// Operations with no effect on a static render.
const NOOP_OPERATIONS: &[&str] = &["wait", "idle", "sleep", "redraw"];
/// Operations replayed on one renderer in fixture order.
const CAMERA_OPERATIONS: &[&str] = &["setCenter", "setZoom", "setBearing"];
const LAYER_OPERATIONS: &[&str] = &["setLayoutProperty", "setPaintProperty", "setFilter", "setLayerZoomRange"];
const STATE_OPERATIONS: &[&str] = &["setFeatureState", "removeFeatureState", "setGlobalStateProperty"];

enum Outcome {
    Pass(f64),
    Fail(String),
    Skip(String),
}

/// Assign the next case to the first free worker. Each result stays in discovery
/// order, even when a large map takes longer than the cases that follow it.
fn run_cases<T: Sync, R: Send>(cases: &[T], run: impl Fn(&T) -> R + Sync) -> Vec<R> {
    // Each render owns its renderer, framebuffer and PNG comparison buffers.
    let workers = std::thread::available_parallelism().map_or(1, usize::from).min(4).min(cases.len());
    if workers <= 1 {
        return cases.iter().map(run).collect();
    }
    let mut slots: Vec<_> = cases.iter().map(|_| None).collect();
    let queue = std::sync::Mutex::new(cases.iter().zip(&mut slots));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let next = queue.lock().unwrap().next();
                    let Some((case, slot)) = next else { break };
                    *slot = Some(run(case));
                }
            });
        }
    });
    slots.into_iter().map(Option::unwrap).collect()
}

struct Suite {
    policy: quality::Policy,
    quality: Mutex<BTreeMap<String, Value>>,
    metal: Option<Result<metal::Metal, String>>,
    assets: PathBuf,
    reports: PathBuf,
    reuse: Option<Mutex<BTreeMap<String, Value>>>,
}

// Compare the entire framebuffer, including pixels outside a fixture's report crop.
fn compare_reuse(first: &[u8], again: &[u8]) -> Option<String> {
    if first.len() != again.len() {
        return Some(format!("RGBA length changed from {} to {}", first.len(), again.len()));
    }
    if first == again {
        return None;
    }
    let mut changed =
        first.as_chunks::<4>().0.iter().zip(again.as_chunks::<4>().0).enumerate().filter(|(_, (a, b))| a != b);
    let (index, (a, b)) = changed.next().unwrap();
    Some(format!("{} differing pixels on reuse, first at index {index} ({a:?} vs {b:?})", 1 + changed.count()))
}

// Some fixtures populate a completely empty map before drawing. Keep
// harness options and check the loaded sources and layers as usual.
fn initial_style(mut wrapper: Value, load_style: impl FnOnce(&str) -> Value) -> Value {
    let test = &wrapper["metadata"]["test"];
    let Some([load, steps @ .., wait]) = test["operations"].as_array().map(Vec::as_slice) else { return wrapper };
    if wait[0] != "wait"
        || wait.get(1).is_some()
        || test.get("fadeDuration").is_some_and(|d| d.as_f64() != Some(0.0))
        || wrapper["sources"] != json!({})
        || wrapper["layers"] != json!([])
    {
        return wrapper;
    }
    // No intermediate frame can observe the source without its layer.
    if let [layer] = steps
        && load[0] == "addSource"
        && let Some(id) = load[1].as_str().filter(|s| !s.is_empty())
        && load[2].is_object()
        && load.get(3).is_none()
        && layer[0] == "addLayer"
        && layer[1]["source"] == id
        && layer.get(2).is_none()
        && wrapper.get("transition").is_none_or(|v| v == &json!({"duration":0}))
    {
        let (id, source, layers) = (id.to_owned(), load[2].clone(), json!([layer[1]]));
        wrapper["sources"][id] = source;
        wrapper["layers"] = layers;
        wrapper["metadata"]["test"].as_object_mut().unwrap().remove("operations");
        return wrapper;
    }
    if load[0] != "setStyle"
        || load.get(2).is_some()
        || !steps.iter().all(|op| op[0].as_str().is_some_and(|name| CAMERA_OPERATIONS.contains(&name)))
        || wrapper
            .as_object()
            .unwrap()
            .keys()
            .any(|k| !matches!(k.as_str(), "version" | "metadata" | "sources" | "layers"))
    {
        return wrapper;
    }
    let Some(file) = load[1]
        .as_str()
        .and_then(|url| url.strip_prefix("local://styles/"))
        .filter(|name| name.ends_with(".json") && !name.contains(['/', '\\']))
    else {
        return wrapper;
    };
    let mut style = load_style(file);
    if steps.is_empty() {
        wrapper["metadata"]["test"].as_object_mut().unwrap().remove("operations");
    } else {
        wrapper["metadata"]["test"]["operations"].as_array_mut().unwrap().remove(0);
    }
    style["metadata"]["test"] = wrapper["metadata"]["test"].take();
    style
}

// The GL JS Mercator view matrix applies -roll, pitch and -bearing in
// that order. At zero pitch the two rotations share an axis. Combining
// them would change the value of the bearing expression.
fn reads_bearing(v: &Value) -> bool {
    match v {
        Value::Array(a) => a.first().is_some_and(|op| op == "bearing") || a.iter().any(reads_bearing),
        Value::Object(o) => o.values().any(reads_bearing),
        _ => false,
    }
}

fn canvas_png(path: &str) -> Option<&str> {
    let path = path.strip_prefix("./").unwrap_or(path);
    (path.ends_with(".png")
        && path.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_./".contains(&c))
        && path.split('/').all(|s| !matches!(s, "" | "." | "..")))
    .then_some(path)
}

fn static_view(test: &Value) -> bool {
    test.get("operations").is_none() && test.get("fadeDuration").is_none_or(|d| d.as_f64() == Some(0.))
}

fn static_fixture(style: &mut Value) {
    if !static_view(&style["metadata"]["test"]) {
        return;
    }
    if let Some(roll) = style["roll"].as_f64().filter(|&r| r != 0.)
        && style.get("pitch").is_none_or(|p| p.as_f64() == Some(0.))
        && style.get("projection").is_none_or(|p| p["type"] == "mercator")
        && !reads_bearing(&style["layers"])
    {
        style["bearing"] = json!(style["bearing"].as_f64().unwrap_or(0.) + roll);
        style.as_object_mut().unwrap().remove("roll");
    }
    video::use_still_frame(style);
    // The harness draws this PNG at its natural size into a canvas. For
    // a static frame both sources use the same image quad and raster paint.
    let canvas = &style["metadata"]["test"]["addFakeCanvas"];
    let (Some(id), Some(path)) = (canvas["id"].as_str(), canvas["image"].as_str()) else { return };
    let Some(path) = canvas_png(path) else { return };
    if id.is_empty() {
        return;
    }
    let url = format!("local://{path}");
    let id = id.to_owned();
    let Some(sources) = style.get_mut("sources").and_then(Value::as_object_mut) else { return };
    let mut used = false;
    for source in sources.values_mut() {
        if source["type"] == "canvas" && source["canvas"] == id && source.get("url").is_none() {
            let source = source.as_object_mut().unwrap();
            source.remove("canvas");
            source.remove("animate");
            source.insert("type".into(), json!("image"));
            source.insert("url".into(), json!(url));
            used = true;
        }
    }
    if used {
        style["metadata"]["test"].as_object_mut().unwrap().remove("addFakeCanvas");
    }
}

// The GL JS harness plays a PNG-backed canvas, draws one frame, pauses,
// then draws a second frame into the canvas before rendering the map.
fn canvas_update(style: &Value, size: impl Fn(&str) -> Option<(u32, u32)>) -> Option<Value> {
    let test = &style["metadata"]["test"];
    test.get("addFakeCanvas")?;
    let [wait, op] = test["operations"].as_array()?.as_slice() else { return None };
    let [name, id, playing, paused] = op.as_array()?.as_slice() else { return None };
    let id = id.as_str()?;
    let source = &style["sources"][id];
    // Replaying a URL change on one source cannot update a shared canvas.
    if wait != &json!(["wait"])
        || name != "updateFakeCanvas"
        || source["type"] != "canvas"
        || source["animate"] != false
        || style["sources"]
            .as_object()?
            .iter()
            .any(|(key, other)| key != id && other["type"] == "canvas" && other["canvas"] == source["canvas"])
        || style["layers"].as_array()?.iter().any(|l| {
            l["source"] == id && (l["type"] != "raster" || l["paint"]["raster-fade-duration"].as_f64() != Some(0.))
        })
    {
        return None;
    }
    let mut initial = style.clone();
    initial["metadata"]["test"].as_object_mut()?.remove("operations");
    static_fixture(&mut initial);
    if initial["sources"][id]["type"] != "image" {
        return None;
    }
    // CanvasSource.pause uploads the playing frame. A subsequent prepare
    // only replaces that texture if the canvas was resized while paused.
    let playing = canvas_png(playing.as_str()?)?;
    let paused = canvas_png(paused.as_str()?)?;
    let frame = if size(playing)? == size(paused)? { playing } else { paused };
    let mut next = initial.clone();
    next["sources"][id]["url"] = json!(format!("local://{frame}"));
    initial["metadata"]["test"]["operations"] = json!([wait, ["setStyle", next], ["wait"]]);
    Some(initial)
}

// A single local image installed before the first drawable frame can use
// the normal sprite path. Never collapse image replacement or layer edits.
struct InitialImage {
    name: String,
    file: PathBuf,
    ratio: f64,
    sdf: bool,
}

fn initial_image(style: &mut Value) -> Option<InitialImage> {
    let test = &style["metadata"]["test"];
    if style.get("sprite").is_some() || test.get("fadeDuration").is_some_and(|v| v.as_f64() != Some(0.)) {
        return None;
    }
    let ops = test["operations"].as_array()?;
    let (wait, setup) = ops.split_last()?;
    if wait != &json!(["wait"]) {
        return None;
    }
    let empty = style["layers"].as_array()?.is_empty();
    // Untimed waits before adding the first layer only settle an empty map.
    let mut setup = setup.iter().filter(|op| !(empty && op[0] == "wait" && op.get(1).is_none()));
    let image = setup.next()?;
    let (source, layer) = match (setup.next(), setup.next(), setup.next()) {
        (None, None, None) => (None, None),
        (Some(layer), None, None) if empty => (None, Some(layer)),
        (Some(source), Some(layer), None) if empty => (Some(source), Some(layer)),
        _ => return None,
    };
    if image[0] != "addImage" || image.get(4).is_some() {
        return None;
    }
    let file = structure::local_png(image[2].as_str()?)?;
    if let Some(options) = image.get(3) {
        for (key, value) in options.as_object()? {
            match key.as_str() {
                "pixelRatio" if value.as_f64()? > 0. => (),
                "sdf" if value.is_boolean() => (),
                _ => return None,
            }
        }
    }
    let image = InitialImage {
        name: image[1].as_str()?.to_owned(),
        file: file.to_owned(),
        ratio: image[3]["pixelRatio"].as_f64().unwrap_or(1.),
        sdf: image[3]["sdf"].as_bool().unwrap_or(false),
    };
    if let Some(layer) = layer {
        if layer[0] != "addLayer" || !layer[1].is_object() || layer.get(2).is_some() {
            return None;
        }
        let layer = layer[1].clone();
        if let Some(source) = source {
            let id = source[1].as_str()?.to_owned();
            if source[0] != "addSource"
                || source.get(3).is_some()
                || !source[2].is_object()
                || !style["sources"].as_object()?.is_empty()
                || layer["source"] != id
            {
                return None;
            }
            style["sources"][id] = source[2].clone();
        }
        style["layers"] = json!([layer]);
    }
    style["metadata"]["test"].as_object_mut()?.remove("operations");
    style["sprite"] = json!("local://fixture/image");
    Some(image)
}

impl InitialImage {
    fn provide(&self, r: &mut Renderer, assets: &Path, pixel_ratio: f64) -> Result<(), String> {
        let file = assets.join(&self.file);
        let png = fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let reader = png::Decoder::new(std::io::Cursor::new(&png)).read_info().map_err(|e| e.to_string())?;
        let (width, height) = reader.info().size();
        let entry = json!({(self.name.clone()): {"x":0,"y":0,"width":width,"height":height,
            "pixelRatio":self.ratio,"sdf":self.sdf}});
        let density = if pixel_ratio > 1. { "@2x" } else { "" };
        r.provide(&format!("local://fixture/image{density}.json"), Some(entry.to_string().as_bytes()));
        r.provide(&format!("local://fixture/image{density}.png"), Some(&png));
        Ok(())
    }
}

pub fn run(root: &Path, filter: Option<&str>) {
    let tests_dir = root.join("fixtures/render/tests");
    let reports = root.join("target/test-report/render");
    let metal_dir = std::env::var_os("ML2D_METAL_DIR").map(PathBuf::from);
    let suite = Suite {
        policy: quality::Policy::load(),
        quality: Mutex::default(),
        assets: root.join("fixtures/render/assets"),
        metal: metal::Metal::load(metal_dir, root, &reports, filter),
        reports,
        reuse: (std::env::var("ML2D_VERIFY_REUSE").as_deref() == Ok("1")).then(Mutex::default),
    };
    let exclusions = read_json(&crate::test_data().join("exclusions.json"));
    #[cfg(feature = "font-faces")]
    let exclusions = {
        let mut rules = exclusions;
        rules["style_properties"].as_object_mut().unwrap().remove("font-faces");
        if local::ideographs_enabled() {
            rules["test_options"].as_object_mut().unwrap().remove("localIdeographFontFamily");
        }
        rules
    };
    let out_dir = suite.reports.as_path();
    let _ = fs::remove_dir_all(out_dir);
    fs::create_dir_all(out_dir).unwrap();

    let mut overall = Tally::default();
    let mut by_layer: BTreeMap<String, Tally> = BTreeMap::new();
    let mut skip_reasons: BTreeMap<String, usize> = BTreeMap::new();
    let mut fail_reasons: BTreeMap<String, usize> = BTreeMap::new();
    let mut results = Vec::new();

    let cases: Vec<_> = find_files(&tests_dir, "style.json")
        .into_iter()
        .filter_map(|path| {
            let id = path.parent().unwrap().strip_prefix(&tests_dir).unwrap().to_string_lossy().replace('\\', "/");
            filter.is_none_or(|f| id.contains(f)).then_some((id, path))
        })
        .collect();
    let outcomes = run_cases(&cases, |(id, path)| {
        let mut style = initial_style(read_json(path), |file| read_json(&suite.assets.join("styles").join(file)));
        if let Some(updated) = canvas_update(&style, |path| {
            let file = fs::File::open(suite.assets.join(path)).ok()?;
            Some(png::Decoder::new(std::io::BufReader::new(file)).read_info().ok()?.info().size())
        }) {
            style = updated;
        } else {
            static_fixture(&mut style);
        }
        flat::use_converted_tiles(&mut style);
        if let Some(next) = flat::null_island(&style) {
            style["metadata"]["test"]["operations"] = json!([["setStyle", next], ["wait"]]);
        }
        let image = initial_image(&mut style);
        let mut layer_types: BTreeSet<String> = style["layers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l["type"].as_str().map(str::to_owned))
            .collect();
        for op in style["metadata"]["test"]["operations"].as_array().into_iter().flatten() {
            if op[0] == "addLayer"
                && let Some(ty) = op[1]["type"].as_str()
            {
                layer_types.insert(ty.into());
            }
            if op[0] == "setStyle" {
                for l in op[1]["layers"].as_array().into_iter().flatten() {
                    if let Some(t) = l["type"].as_str() {
                        layer_types.insert(t.to_owned());
                    }
                }
            }
        }
        let (outcome, hash) = match exclusion(&exclusions, &style) {
            Some(reason) => (Outcome::Skip(reason), None),
            None => run_one(path.parent().unwrap(), &style, image.as_ref(), &suite, &out_dir.join(id)),
        };
        (layer_types, outcome, hash)
    });
    for ((id, _), (layer_types, outcome, hash)) in cases.into_iter().zip(outcomes) {
        let (status, detail) = match &outcome {
            Outcome::Pass(d) => ("pass", json!(d)),
            Outcome::Fail(e) => ("fail", json!(e)),
            Outcome::Skip(r) => ("skip", json!(r)),
        };
        results.push(json!({"id": id, "status": status, "detail": detail, "layers": layer_types, "hash": hash}));
        match &outcome {
            Outcome::Skip(r) => *skip_reasons.entry(r.clone()).or_default() += 1,
            Outcome::Fail(e) => {
                let key = if e.starts_with("diff ") {
                    "pixel diff above allowed".to_string()
                } else {
                    e.lines().next().unwrap_or("").to_string()
                };
                *fail_reasons.entry(key).or_default() += 1
            }
            Outcome::Pass(_) => {}
        }
        overall.add(status);
        for t in layer_types {
            by_layer.entry(t).or_default().add(status);
        }
    }

    let upstream_count = results.len();
    let projected = run_projected(filter, &suite, out_dir, &mut results);

    let mut md = format!(
        "## Render tests\n\n{}\n\nProjected views (snapshots in crates/cli/tests/projected): {}\n\n| layer type | pass | fail | skip | pass rate (excl. skip) |\n|---|---|---|---|---|\n",
        overall.line(),
        projected.line()
    );
    for (t, tally) in &by_layer {
        md += &tally.row(t);
    }
    md += "\n(a test counts under every layer type it uses)\n\n### Skip reasons\n\n";
    for (r, n) in &skip_reasons {
        md += &format!("- {n}: {r}\n");
    }
    md += "\n### Fail reasons\n\n";
    for (r, n) in &fail_reasons {
        md += &format!("- {n}: {r}\n");
    }
    // A known difference from GL JS never excuses a difference between our own renders.
    let mut invalid = results.is_empty() || (filter.is_none() && overall.pass + overall.fail == 0);
    if invalid {
        md += "\nNo matching render tests or no runnable upstream cases.\n";
    }
    if let Some(reuse) = suite.reuse {
        let samples = reuse.into_inner().unwrap();
        let expected = overall.pass + overall.fail + projected.pass + projected.fail;
        md += &format!("\n### Renderer reuse\n\n{} of {expected} cases rendered twice.\n", samples.len());
        if samples.len() != expected {
            invalid = true;
            for result in &results {
                let id = result["id"].as_str().unwrap();
                if result["status"] != "skip" && !samples.contains_key(id) {
                    md += &format!("- `{id}` missing reuse check ({})\n", result["detail"]);
                }
            }
        }
        for (id, sample) in &samples {
            if let Some(error) = sample["error"].as_str() {
                invalid = true;
                md += &format!("- `{id}` {error}\n");
            }
        }
        fs::write(out_dir.join("reuse.json"), serde_json::to_string_pretty(&samples).unwrap()).unwrap();
    }
    let quality = suite.quality.lock().unwrap();
    fs::write(out_dir.join("hyab.json"), json!({"levels": pixelmatch::LEVELS,"cases": *quality}).to_string()).unwrap();
    invalid |= !quality::report(&suite.policy, &results, &quality, filter, &mut md);
    metal::report(suite.metal, out_dir, &results[..upstream_count], &mut md);
    print!("{md}");
    fs::write(out_dir.join("summary.md"), &md).unwrap();
    fs::write(out_dir.join("results.json"), serde_json::to_string_pretty(&results).unwrap()).unwrap();
    eprintln!("report: {}", out_dir.display());
    if invalid {
        std::process::exit(1);
    }
}

/// The outcome, and a hash of the compared RGBA (to check that an optimization keeps the output
/// bit for bit: compare `hash` in results.json before and after).
fn run_one(
    dir: &Path,
    style: &Value,
    image: Option<&InitialImage>,
    suite: &Suite,
    out_dir: &Path,
) -> (Outcome, Option<String>) {
    let mut hash = None;
    (compare_one(dir, style, image, suite, out_dir, &mut hash), hash)
}

fn compare_one(
    dir: &Path,
    style: &Value,
    image: Option<&InitialImage>,
    suite: &Suite,
    out_dir: &Path,
    hash: &mut Option<String>,
) -> Outcome {
    let t = &style["metadata"]["test"];
    let width = t["width"].as_u64().unwrap_or(512) as u32;
    let height = t["height"].as_u64().unwrap_or(512) as u32;
    // The harness passes `maxCanvasSize: [8192, 8192]`; MapLibre lowers the pixel ratio to fit.
    let requested_ratio = t["pixelRatio"].as_f64().unwrap_or(1.0);
    let fit = |size: u32| (8192.0 / (size as f64 * requested_ratio)).min(1.0);
    let pixel_ratio = requested_ratio * fit(width).min(fit(height));
    let allowed = t["allowed"].as_f64().unwrap_or(0.00025);
    let threshold = t["threshold"].as_f64().unwrap_or(0.1285);

    let num = |v: &Value| v.as_f64().unwrap_or(0.0);
    let view = View {
        center: [num(&style["center"][0]), num(&style["center"][1])],
        zoom: num(&style["zoom"]),
        bearing: num(&style["bearing"]),
        width,
        height,
        pixel_ratio,
        margin: 0,
        tiled: false,
    };
    let rgba = match render(style, view, None, image, suite, out_dir) {
        Ok(rgba) => rgba,
        Err(e) => return Outcome::Fail(e),
    };
    let (cw, ch) = ((width as f64 * pixel_ratio).round() as usize, (height as f64 * pixel_ratio).round() as usize);
    if rgba.len() != cw * ch * 4 {
        return Outcome::Fail(format!("renderer returned {} bytes, expected {cw}x{ch} RGBA", rgba.len()));
    }
    let w = t["reportWidth"].as_u64().map_or(cw, |v| v as usize).min(cw);
    let h = t["reportHeight"].as_u64().map_or(ch, |v| v as usize).min(ch);
    if w == 0 || h == 0 {
        return Outcome::Fail("empty comparison area".into());
    }
    let rgba = report_crop(rgba, cw, ch, w, h);
    *hash = Some(hash_rgba(&rgba));

    // The fewest mismatches decide the GL JS result. Break ties for diagnostics
    // like scripts/hyab.py, independently of directory iteration order.
    let mut best: Option<((usize, f64, String), Vec<u8>)> = None;
    let mut references = BTreeMap::new();
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !(name.starts_with("expected") && name.ends_with(".png")) {
            continue;
        }
        let Some((ew, eh, expected)) = decode_png(&entry.path()) else { continue };
        if (ew, eh) != (w, h) {
            continue;
        }
        let metrics = pixelmatch::measure(&rgba, &expected, w, h, threshold);
        // Record every valid candidate so PRs can use the base reference even if the winner changes.
        let key = (metrics.mismatches, metrics.sum, hash_rgba(&expected));
        references.insert(key.2.clone(), metrics.sample(w * h));
        if best.as_ref().is_none_or(|(prev, _)| &key < prev) {
            best = Some((key, expected));
        }
    }
    let Some(((count, _, _), expected)) = best else {
        return Outcome::Fail(format!("no expected*.png of size {w}x{h}"));
    };
    let diff = count as f64 / (w * h) as f64;
    let id = out_dir.strip_prefix(&suite.reports).unwrap().to_string_lossy().replace('\\', "/");
    let case = json!({"size":[w,h],"refs":references});
    if let Some(Ok(metal)) = &suite.metal {
        metal.compare(&id, [w, h], &rgba, (count, &expected), threshold);
    }
    if diff > allowed || !suite.policy.accepts(&id, &case) {
        write_report(out_dir, w, h, &rgba, &expected, threshold);
    }
    suite.quality.lock().unwrap().insert(id, case);
    if diff <= allowed {
        return Outcome::Pass(diff);
    }
    Outcome::Fail(format!("diff {diff:.5} > allowed {allowed}"))
}

// GL's readPixels takes the bottom-left corner. Pack a smaller crop forward
// in the existing framebuffer so pixel indices restart at the crop origin.
fn report_crop(mut rgba: Vec<u8>, cw: usize, ch: usize, w: usize, h: usize) -> Vec<u8> {
    if (w, h) != (cw, ch) {
        for row in 0..h {
            let start = (ch - h + row) * cw * 4;
            rgba.copy_within(start..start + w * 4, row * w * 4);
        }
        rgba.truncate(w * h * 4);
    }
    rgba
}

fn write_report(out_dir: &Path, w: usize, h: usize, actual: &[u8], expected: &[u8], threshold: f64) {
    fs::create_dir_all(out_dir).unwrap();
    let (diff, hyab) = pixelmatch::diff_images(actual, expected, w, h, threshold);
    for (name, img) in [("actual.png", actual), ("expected.png", expected), ("diff.png", &diff)] {
        encode_png(&out_dir.join(name), w, h, img);
    }
    write_png(&out_dir.join("hyab.png"), w, h, png::ColorType::Grayscale, &hyab);
}

/// SipHash with fixed keys: stable across runs and builds of the same toolchain.
fn hash_rgba(rgba: &[u8]) -> String {
    use std::hash::Hasher;
    #[allow(deprecated)]
    let mut h = std::hash::SipHasher::new();
    // Match the slice length prefix of existing 64-bit reports on wasm32, too.
    h.write(&(rgba.len() as u64).to_le_bytes());
    h.write(rgba);
    format!("{:016x}", h.finish())
}

/// Our own tests of projected views (no upstream render test has one): `tests/projected/style.json`
/// drawn in each CRS of `cases.json`, compared with the snapshot `<name>.png` like the render tests
/// (made by this renderer, so they catch changes, not errors). `UPDATE_SNAPSHOTS=1` rewrites those
/// that differ at all.
fn run_projected(filter: Option<&str>, suite: &Suite, out_dir: &Path, results: &mut Vec<Value>) -> Tally {
    let dir = crate::test_data().join("projected");
    let style = read_json(&dir.join("style.json"));
    let update = std::env::var_os("UPDATE_SNAPSHOTS").is_some();
    let mut tally = Tally::default();
    for case in read_json(&dir.join("cases.json")).as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let id = format!("projected/{name}");
        if filter.is_some_and(|f| !id.contains(f)) {
            continue;
        }
        let snapshot = dir.join(format!("{name}.png"));
        let (status, detail, hash) = match projected_one(&style, case, suite, &snapshot, update, &out_dir.join(&id)) {
            Ok((hash, None)) => ("pass", Value::Null, Some(hash)),
            Ok((hash, Some(e))) => ("fail", json!(e), Some(hash)),
            Err(e) => ("fail", json!(e), None),
        };
        if status == "fail" {
            eprintln!("{id}: {detail}");
        }
        tally.add(status);
        results.push(json!({"id": id, "status": status, "detail": detail, "hash": hash}));
    }
    tally
}

/// The hash of the render, and why it does not match the snapshot.
fn projected_one(
    style: &Value,
    case: &Value,
    suite: &Suite,
    snapshot: &Path,
    update: bool,
    out_dir: &Path,
) -> Result<(String, Option<String>), String> {
    let num = |v: &Value| v.as_f64().ok_or_else(|| format!("not a number: {v}"));
    let projjson = case["projjson"].to_string();
    let (width, height) = (num(&case["width"])? as u32, num(&case["height"])? as u32);
    // `extent` CRS units across the output, centered on `center` (longitude, latitude).
    let [x, y] = Projection::parse(&projjson)
        .map_err(|e| e.to_string())?
        .forward(num(&case["center"][0])?, num(&case["center"][1])?);
    let half = [num(&case["extent"])? / 2.0, num(&case["extent"])? * height as f64 / width as f64 / 2.0];
    let view = ProjectedView {
        projjson,
        bbox: [x - half[0], y - half[1], x + half[0], y + half[1]],
        bearing: case["bearing"].as_f64().unwrap_or(0.0),
        width,
        height,
        pixel_ratio: case["pixelRatio"].as_f64().unwrap_or(1.0),
        margin: 0,
        tiled: false,
    };
    let (w, h) =
        ((width as f64 * view.pixel_ratio).round() as usize, (height as f64 * view.pixel_ratio).round() as usize);
    let rgba = render(style, View::tile(0, 0, 0, 512), Some(&view), None, suite, out_dir)?;
    let hash = hash_rgba(&rgba);
    let expected = decode_png(snapshot).filter(|&(ew, eh, _)| (ew, eh) == (w, h)).map(|(_, _, px)| px);
    if expected.as_ref() == Some(&rgba) {
        return Ok((hash, None));
    }
    if update {
        encode_png(snapshot, w, h, &rgba);
        return Ok((hash, None));
    }
    let Some(expected) = expected else {
        return Ok((hash, Some(format!("no {w}x{h} snapshot (UPDATE_SNAPSHOTS=1 to write it)"))));
    };
    // The render tests' defaults: libm differs across systems (e.g. glibc versions) in the last bits,
    // which can move an edge pixel's coverage by a few levels.
    let (threshold, allowed) = (0.1285, 0.00025);
    let n = pixelmatch::count(&rgba, &expected, w, h, threshold);
    if n as f64 / (w * h) as f64 <= allowed {
        return Ok((hash, None));
    }
    write_report(out_dir, w, h, &rgba, &expected, threshold);
    Ok((hash, Some(format!("{n} pixels differ from the snapshot (UPDATE_SNAPSHOTS=1 to accept)"))))
}

fn compile_style(style: &Value) -> Result<ml2drender::CompiledStyle, String> {
    #[cfg(feature = "font-faces")]
    {
        local::compile(style)
    }
    #[cfg(not(feature = "font-faces"))]
    {
        ml2drender::CompiledStyle::compile(&style.to_string()).map_err(|e| e.to_string())
    }
}

fn new_renderer(
    style: &Value,
    view: View,
    projected: Option<&ProjectedView>,
    image: Option<&InitialImage>,
    suite: &Suite,
) -> Result<Renderer, String> {
    let mut r = Renderer::from_style(&compile_style(style)?, view);
    if let Some(p) = projected {
        r.set_projected_view(p).map_err(|e| e.to_string())?;
        // Our own views have no GL JS reference.
        r.set_text_quality(ml2drender::TextQuality::Sharp);
    } else {
        let t = &style["metadata"]["test"];
        r.set_line_breaking(ml2drender::LineBreaking::GlJs);
        r.set_cross_source_collisions(t["crossSourceCollisions"].as_bool().unwrap_or(true));
        r.set_collision_debug(t["collisionDebug"].as_bool().unwrap_or(false));
        if let Some(z) = t["maxZoom"].as_f64() {
            r.set_max_zoom(z);
        }
        r.set_pitch(style["pitch"].as_f64().unwrap_or(0.));
    }
    if let Some(image) = image {
        image.provide(&mut r, &suite.assets, view.pixel_ratio)?;
    }
    Ok(r)
}

// A second draw can repeat the same stale cache. Rebuild the final document
// from the initial style (or a leading inline replacement) and paint writes.
fn final_paint_style(style: &Value) -> Option<Value> {
    let ops = style["metadata"]["test"]["operations"].as_array()?;
    let (base, ops) = match ops.as_slice() {
        [first, rest @ ..] if first[0] == "setStyle" => (&first[1], rest),
        ops => (style, ops),
    };
    if !ops.iter().any(|op| op[0] == "setPaintProperty")
        || !ops.iter().all(|op| op[0] == "setPaintProperty" || op[0] == "wait")
        || ops.iter().any(|op| op[0] == "wait" && op.get(1).and_then(Value::as_f64).is_some())
    {
        return None;
    }
    let mut result = base.clone();
    let layers = result["layers"].as_array_mut()?;
    for op in ops.iter().filter(|op| op[0] == "setPaintProperty") {
        let layer = layers.iter_mut().find(|l| l["id"] == op[1])?;
        let key = op[2].as_str()?;
        if op[3].is_null() {
            if let Some(paint) = layer.get_mut("paint").and_then(Value::as_object_mut) {
                paint.remove(key);
            }
        } else {
            layer["paint"][key] = op[3].clone();
        }
    }
    // View and renderer options belong to the test even after setStyle.
    let mut test = style["metadata"]["test"].clone();
    test.as_object_mut()?.remove("operations");
    result["metadata"]["test"] = test;
    Some(result)
}

/// The host loop: answer `needs()` from the local assets until it is empty, then render.
fn render(
    style: &Value,
    view: View,
    projected: Option<&ProjectedView>,
    image: Option<&InitialImage>,
    suite: &Suite,
    out_dir: &Path,
) -> Result<Vec<u8>, String> {
    let edits = style["metadata"]["test"]["operations"].as_array().is_some_and(|ops| {
        ops.iter().any(|op| {
            op[0].as_str().is_some_and(|name| {
                LAYER_OPERATIONS.contains(&name)
                    || matches!(name, "setStyle" | "pauseTiles")
                    || structure::is_operation(name)
            })
        })
    });
    let mut r = new_renderer(style, view, projected, image, suite)?;
    if edits {
        // GL JS waits for load before replay. Populate caches even without a leading wait.
        load_resources(&mut r, suite)?;
        r.render().map_err(|e| e.to_string())?;
    }
    let final_clock = apply_operations(&mut r, style, view, suite)?;
    load_resources(&mut r, suite)?;
    let borders = flat::borders(style);
    let render_final = |r: &mut Renderer| match final_clock {
        Some((now_ms, fade_ms)) => r.render_frame_ms(0, Some(now_ms), fade_ms).map(|(rgba, _)| rgba),
        None if style["metadata"]["test"]["antialias"] == true => flat::multisample(r, style, view.pixel_ratio),
        None if style["metadata"]["test"]["showOverdrawInspector"] == true => r.render_overdraw(),
        None if let Some(borders) = &borders => r.render().map(|mut rgba| {
            borders.draw(&mut rgba, &suite.assets);
            rgba
        }),
        None => r.render(),
    };
    let Some(reuse) = &suite.reuse else {
        return render_final(&mut r).map_err(|e| e.to_string());
    };
    let start = Instant::now();
    let rgba = render_final(&mut r).map_err(|e| e.to_string())?;
    let first = start.elapsed();
    let id = out_dir.strip_prefix(&suite.reports).unwrap().to_string_lossy().replace('\\', "/");
    let start = Instant::now();
    let again = render_final(&mut r);
    let warm = start.elapsed();
    let mut error = match again {
        Err(e) => Some(e.to_string()),
        Ok(pixels) => compare_reuse(&rgba, &pixels),
    };
    let mut sample = json!({"first_us": first.as_micros(), "reuse_us": warm.as_micros()});
    if error.is_none()
        && let Some(final_style) = final_paint_style(style)
    {
        let mut fresh = new_renderer(&final_style, view, projected, image, suite)?;
        load_resources(&mut fresh, suite)?;
        let pixels = fresh.render().map_err(|e| e.to_string())?;
        error = compare_reuse(&rgba, &pixels).map(|e| format!("paint replay vs fresh style: {e}"));
        sample["fresh_paint"] = json!(true);
    }
    sample["error"] = json!(error);
    reuse.lock().unwrap().insert(id, sample);
    Ok(rgba)
}

fn update_camera(view: &mut View, op: &Value) -> Result<(), String> {
    let number = || op[1].as_f64().ok_or_else(|| format!("invalid camera operation: {op}"));
    match op[0].as_str() {
        Some("setCenter") => view.center = parse_center(op)?,
        Some("setZoom") => view.zoom = number()?,
        Some("setBearing") => view.bearing = number()?,
        _ => return Err(format!("unknown camera operation: {op}")),
    }
    Ok(())
}

fn parse_center(op: &Value) -> Result<[f64; 2], String> {
    let Some([x, y]) = op[1].as_array().map(Vec::as_slice) else { return Err(format!("invalid setCenter: {op}")) };
    match (x.as_f64(), y.as_f64()) {
        (Some(x), Some(y)) => Ok([x, y]),
        _ => Err(format!("invalid setCenter: {op}")),
    }
}

fn load_resources(r: &mut Renderer, suite: &Suite) -> Result<(), String> {
    let mut rounds = 0;
    loop {
        let needs = r.needs();
        if needs.is_empty() {
            break;
        }
        rounds += 1;
        if rounds > 32 {
            return Err(format!("needs() not settling after {rounds} rounds: {:?}", needs[0].url));
        }
        for res in needs {
            if let Some(tile) = res.url.strip_prefix("http://localhost:2901/") {
                let path = real_world_tile(&suite.assets, tile).ok_or_else(|| format!("invalid tile: {tile}"))?;
                let bytes = fs::read(&path)
                    .map_err(|e| format!("{}: {e} (run python3 scripts/fetch-real-world.py)", path.display()))?;
                r.provide(&res.url, Some(&bytes));
                continue;
            }
            if video::local_webm(&res.url) {
                let file = local_path(&res.url, &suite.assets).unwrap();
                let bytes = fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
                let frame = video::first_frame(&bytes).ok_or_else(|| format!("unsupported WebM frame: {}", res.url))?;
                r.provide(&res.url, Some(&frame));
                continue;
            }
            // The upstream test server answers 204 (empty body) for these, 404 otherwise.
            let bytes = if let Some(original) = flat::original_tile(&res.url) {
                if local_path(&original, &suite.assets).is_some_and(|p| p.is_file()) {
                    let path = local_path(&res.url, &suite.assets).unwrap();
                    Some(
                        fs::read(&path)
                            .map_err(|e| format!("{}: {e} (run node scripts/prepare-mlt.mjs)", path.display()))?,
                    )
                } else {
                    None
                }
            } else if res.url.contains("/sparse204/1-") {
                Some(vec![])
            } else {
                local_path(&res.url, &suite.assets).and_then(|p| fs::read(p).ok())
            };
            r.provide(&res.url, bytes.as_deref());
        }
    }
    Ok(())
}

fn layer_zoom_ranges(style: &Value) -> BTreeMap<&str, (Option<f64>, Option<f64>)> {
    let mut zoom_ranges: BTreeMap<&str, (Option<f64>, Option<f64>)> = BTreeMap::new();
    if let Some(layers) = style["layers"].as_array() {
        for layer in layers {
            if let Some(id) = layer["id"].as_str() {
                let parent = layer["ref"]
                    .as_str()
                    .and_then(|r| layers.iter().find(|p| p["id"].as_str() == Some(r) && p.get("ref").is_none()));
                let zoom = |k: &str| parent.and_then(|p| p[k].as_f64()).or_else(|| layer[k].as_f64());
                zoom_ranges.insert(id, (zoom("minzoom"), zoom("maxzoom")));
            }
        }
    }
    zoom_ranges
}

fn apply_operations(
    r: &mut Renderer,
    style: &Value,
    mut view: View,
    suite: &Suite,
) -> Result<Option<(f64, f64)>, String> {
    let t = &style["metadata"]["test"];
    let fade_ms = t.get("fadeDuration").and_then(Value::as_f64).unwrap_or(0.0);
    let Some(ops) = t["operations"].as_array() else {
        return Ok(None);
    };
    let has_timed_wait = ops.iter().any(|op| op[0] == "wait" && op.get(1).and_then(Value::as_f64).is_some());
    let timed_fade = fade_ms > 0.0 || has_timed_wait;
    let mut now_ms = 0.0;
    // Keep a mutable document only for source/layer changes. Do not reapply a
    // stale document after a layout or paint edit in a mixed sequence.
    let mut document = structure::document(style);
    let mut global_state = serde_json::Map::new();
    let settle = timed_fade
        || ops.iter().any(|op| {
            op[0].as_str().is_some_and(|name| {
                CAMERA_OPERATIONS.contains(&name)
                    || LAYER_OPERATIONS.contains(&name)
                    || name == "setStyle"
                    || structure::is_operation(name)
            })
        });
    let mut zoom_ranges = layer_zoom_ranges(style);
    let mut edits = Vec::new();
    for (index, op) in ops.iter().enumerate() {
        let Some(name) = op.get(0).and_then(Value::as_str) else { continue };
        match name {
            "pauseTiles" => {
                let id = op[1].as_str().ok_or("missing source ID")?;
                if !r.pause_geojson_tiles(id) {
                    return Err(format!("cannot pause GeoJSON tiles for {id}"));
                }
            }
            "addImage" => {
                let file = structure::image_path(op).ok_or("invalid image name or path")?;
                let bytes = fs::read(suite.assets.join(file)).map_err(|e| e.to_string())?;
                r.add_image(op[1].as_str().ok_or("invalid image name")?, &bytes, 1., false)
                    .map_err(|e| e.to_string())?;
            }
            "removeImage" => {
                r.remove_image(op[1].as_str().ok_or("invalid image name")?).map_err(|e| e.to_string())?;
            }
            "addLayer" | "removeLayer" | "addSource" | "removeSource" => {
                let next = document.as_mut().ok_or("missing style for structural edit")?;
                structure::apply(next, op)?;
                r.set_compiled_style(&compile_style(next)?);
            }
            "setStyle" => {
                let next = op.get(1).filter(|v| v.is_object()).ok_or_else(|| format!("invalid setStyle: {op}"))?;
                r.set_compiled_style(&compile_style(next)?);
                zoom_ranges = layer_zoom_ranges(next);
            }
            name if LAYER_OPERATIONS.contains(&name) => {
                let id = op[1].as_str().ok_or("expected a layer ID")?;
                let bound =
                    |v: &Value| if v.is_null() { Ok(None) } else { v.as_f64().map(Some).ok_or("invalid zoom bound") };
                edits.push(match name {
                    "setLayoutProperty" => LayerEdit::Layout {
                        id,
                        property: op[2].as_str().ok_or("expected a layout property")?,
                        value: op[3].clone(),
                    },
                    "setPaintProperty" => LayerEdit::Paint {
                        id,
                        property: op[2].as_str().ok_or("expected a paint property")?,
                        value: op[3].clone(),
                    },
                    "setFilter" => LayerEdit::Filter { id, filter: op[2].clone() },
                    "setLayerZoomRange" => {
                        // GL JS keeps the existing bound when null/undefined is passed.
                        let cur = zoom_ranges.get(id).copied().unwrap_or((None, None));
                        let min = bound(&op[2])?.or(cur.0);
                        let max = bound(&op[3])?.or(cur.1);
                        zoom_ranges.insert(id, (min, max));
                        LayerEdit::ZoomRange { id, min, max }
                    }
                    _ => unreachable!(),
                });
                // Commit adjacent edits before a wait, camera move or state change.
                let next = ops.get(index + 1).and_then(|op| op[0].as_str());
                if !next.is_some_and(|name| LAYER_OPERATIONS.contains(&name)) {
                    r.apply_layer_edits(edits.drain(..)).map_err(|e| e.to_string())?;
                }
            }
            "setGlobalStateProperty" => {
                let Some(key) = op.get(1).and_then(Value::as_str) else { continue };
                let value = op.get(2).cloned().unwrap_or(Value::Null);
                if value.is_null() {
                    global_state.remove(key);
                } else {
                    global_state.insert(key.to_owned(), value);
                }
                let json = serde_json::to_string(&global_state).map_err(|e| e.to_string())?;
                r.set_global_state_json(Some(&json)).map_err(|e| e.to_string())?;
            }
            "wait" | "idle" if settle && (index + 1 < ops.len() || op.get(1).is_some()) => {
                // Settle intermediate frames before the next state, fade step, or camera change.
                // The caller renders and measures the final frame.
                if let Some(ms) = op.get(1).and_then(Value::as_f64) {
                    now_ms += ms;
                }
                load_resources(r, suite)?;
                if timed_fade {
                    r.render_frame_ms(0, Some(now_ms), fade_ms).map_err(|e| e.to_string())?;
                } else {
                    r.render().map_err(|e| e.to_string())?;
                }
            }
            name if CAMERA_OPERATIONS.contains(&name) => {
                update_camera(&mut view, op)?;
                r.set_view(view);
            }
            "setFeatureState" => {
                let Some(target) = op.get(1).and_then(Value::as_object) else { continue };
                let Some(source) = target.get("source").and_then(Value::as_str) else { continue };
                let source_layer = target.get("sourceLayer").and_then(Value::as_str);
                let Some(id) = json_id_key(target.get("id")) else { continue };
                let Some(state) = op.get(2) else { continue };
                if let expression::Value::Object(obj) = expression::Value::from_json(state) {
                    r.set_feature_state(source, source_layer, &id, &obj);
                }
            }
            "removeFeatureState" => {
                let Some(target) = op.get(1).and_then(Value::as_object) else { continue };
                let Some(source) = target.get("source").and_then(Value::as_str) else { continue };
                let source_layer = target.get("sourceLayer").and_then(Value::as_str);
                let id = json_id_key(target.get("id"));
                let key = op.get(2).and_then(Value::as_str);
                r.remove_feature_state(source, source_layer, id.as_deref(), key);
            }
            _ => {}
        }
    }
    Ok(timed_fade.then_some((now_ms, fade_ms)))
}

fn json_id_key(id: Option<&Value>) -> Option<String> {
    match id? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => n
            .as_u64()
            .map(|u| u.to_string())
            .or_else(|| n.as_i64().map(|i| i.to_string()))
            .or_else(|| n.as_f64().filter(|x| x.is_finite()).map(expression::js::number_to_string)),
        _ => None,
    }
}

// GL JS serves @mapbox/mvt-fixtures on a separate port. These resources
// must exist, unlike ordinary tile requests that may intentionally return 404.
fn real_world_tile(assets: &Path, tile: &str) -> Option<PathBuf> {
    let (region, file) = tile.split_once('/')?;
    let stem = file.strip_suffix(".mvt")?;
    if region.is_empty()
        || !region.bytes().all(|c| c.is_ascii_lowercase())
        || !stem.bytes().all(|c| c.is_ascii_digit() || c == b'-')
    {
        return None;
    }
    Some(assets.with_file_name("real-world").join(region).join(file))
}

/// `local://x` and the upstream harness server `http://localhost:2900/x` both map to assets/x;
/// other `https://host/x` (fetched from the network upstream) to remote/host/x (scripts/fetch-fixtures.sh).
fn local_path(url: &str, assets: &Path) -> Option<std::path::PathBuf> {
    // The ideograph host supplies the kana and CJK punctuation page locally.
    // Keep the original PBFs for the other pages, including Latin.
    #[cfg(feature = "font-faces")]
    if let Some(glyph) = url.strip_prefix("local://ideograph-host/") {
        if glyph.ends_with("/12288-12543.pbf") {
            return None;
        }
        return Some(assets.join("glyphs").join(percent_decode(glyph)));
    }
    let (dir, rel) = match url.strip_prefix("local://").or_else(|| url.strip_prefix("http://localhost:2900/")) {
        Some(rel) => (assets.to_path_buf(), rel),
        None => (assets.parent()?.join("remote"), url.strip_prefix("https://")?),
    };
    let rel = rel.split(['?', '#']).next().unwrap();
    Some(dir.join(percent_decode(rel)))
}

#[cfg(all(test, feature = "font-faces"))]
#[test]
fn ideograph_host_only_intercepts_the_local_page() {
    let assets = Path::new("assets");
    let path = |url| local_path(url, assets);
    assert_eq!(path("local://ideograph-host/Sans/12288-12543.pbf"), None);
    assert_eq!(path("local://ideograph-host/Open%20Sans/0-255.pbf"), path("local://glyphs/Open%20Sans/0-255.pbf"));
    assert_eq!(path("local://glyphs/Sans/12288-12543.pbf"), Some(assets.join("glyphs/Sans/12288-12543.pbf")));
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn style_exclusion(ex: &Value, style: &Value, is_static: bool) -> Option<String> {
    let rule = |table: &str, key: &str| ex[table][key].as_str().map(|r| format!("{table}.{key}: {r}"));
    let nonzero = |v: &Value| v.as_f64().is_some_and(|x| x != 0.0);
    if style["pitch"].as_f64().is_some_and(|pitch| !(0.0..=60.).contains(&pitch)) {
        return Some("pitch beyond 60 (3D)".into());
    }
    if nonzero(&style["roll"]) {
        return Some("roll != 0 (3D)".into());
    }
    if style.get("projection").is_some_and(|p| match p.get("type") {
        None | Some(Value::Array(_)) => false,
        Some(Value::String(s)) => !matches!(s.as_str(), "mercator" | "globe" | "vertical-perspective" | "identity"),
        _ => true,
    }) {
        return Some("non-mercator projection".into());
    }
    let globe = matches!(style["projection"]["type"].as_str(), Some("globe" | "vertical-perspective"));
    if globe && style["layers"].as_array().is_some_and(|l| l.iter().any(|l| l["type"] == "fill-extrusion")) {
        return Some("fill-extrusion on a globe (3D)".into());
    }
    let atmosphere_only = style.get("sky").and_then(Value::as_object).is_some_and(|sky| {
        sky.len() == 1
            && sky.get("atmosphere-blend").is_some_and(|v| {
                v.as_f64() == Some(0.0) || globe && (v.is_number() || v.is_array() || v.get("stops").is_some())
            })
    });
    let layers = style["layers"].as_array().into_iter().flatten();
    let sources = style["sources"].as_object().into_iter().flat_map(|o| o.values());
    let checks = [
        layers.clone().find_map(|l| rule("layer_types", l["type"].as_str()?)),
        layers.clone().find_map(|l| l["layout"].as_object()?.keys().find_map(|k| rule("layout_properties", k))),
        sources.clone().find_map(|s| rule("source_types", s["type"].as_str()?)),
        sources.clone().find_map(|s| rule("source_encodings", s["encoding"].as_str()?)),
        style
            .as_object()?
            .keys()
            .filter(|k| match k.as_str() {
                "sky" => !atmosphere_only,
                "terrain" => !(is_static && flat::level_terrain(style)),
                _ => true,
            })
            .find_map(|k| rule("style_properties", k)),
    ];
    checks.into_iter().flatten().next()
}

fn exclusion(ex: &Value, style: &Value) -> Option<String> {
    let rule = |table: &str, key: &str| ex[table][key].as_str().map(|r| format!("{table}.{key}: {r}"));
    let t = &style["metadata"]["test"];
    if let Some(reason) = style_exclusion(ex, style, static_view(t)) {
        return Some(reason);
    }
    let ops = t["operations"].as_array().into_iter().flatten();
    if let Some(mut document) = structure::document(style) {
        for op in ops.clone() {
            match op[0].as_str() {
                Some("addImage" | "removeImage" | "wait") => (),
                Some(name) if CAMERA_OPERATIONS.contains(&name) => (),
                Some(name) if structure::is_operation(name) => {
                    if let Err(reason) = structure::apply(&mut document, op) {
                        return Some(reason);
                    }
                    if let Some(reason) = style_exclusion(ex, &document, false) {
                        return Some(reason);
                    }
                }
                _ => return Some("mixed structural and property/state updates".into()),
            }
        }
    }
    // Synchronous resource loading settles an idle wait before the next draw.
    // Symbol and raster fades advance together on the render_frame_ms clock.
    let has_timed_wait = ops.clone().any(|op| op[0] == "wait" && op.get(1).and_then(Value::as_f64).is_some());
    // The initial draw loads the source. Only camera changes and waits can
    // follow the pause, so the retained source cannot be replaced or edited.
    if ops.clone().any(|op| op[0] == "pauseTiles") {
        let mut sequence = ops.clone();
        let pause = sequence.next()?;
        if pause[0] != "pauseTiles"
            || pause.get(2).is_some()
            || !pause[1].as_str().is_some_and(|id| style["sources"][id]["type"] == "geojson")
            || has_timed_wait
            || t.get("fadeDuration").is_some_and(|v| v.as_f64() != Some(0.))
            || !sequence
                .all(|op| op[0].as_str().is_some_and(|name| name == "wait" || CAMERA_OPERATIONS.contains(&name)))
        {
            return Some("pauseTiles requires a GeoJSON source and untimed camera replay".into());
        }
    }
    let has_untimed_edit = ops.clone().any(|op| {
        op[0].as_str().is_some_and(|name| matches!(name, "addImage" | "removeImage") || structure::is_operation(name))
    });
    let static_replay = !(has_timed_wait && has_untimed_edit)
        && t.get("fadeDuration").is_none_or(|d| d.as_f64().is_some_and(|v| v.is_finite() && v >= 0.0))
        && ops.clone().all(|op| match op[0].as_str() {
            Some("pauseTiles") => true,
            Some("idle") => op.get(1).is_none(),
            Some("wait") => {
                op.get(1).is_none()
                    || (op[1] == "idle" && op.get(2).is_none())
                    || (op[1].as_f64().is_some_and(|ms| ms.is_finite() && ms >= 0.0) && op.get(2).is_none())
            }
            Some(name) if CAMERA_OPERATIONS.contains(&name) => {
                op.get(2).is_none_or(Value::is_null) && op.get(3).is_none()
            }
            Some("setLayoutProperty") => {
                op.get(3).is_some()
                    && op.get(4).is_none()
                    && op[2].as_str().is_some_and(|k| rule("layout_properties", k).is_none())
            }
            Some("setPaintProperty") => op.get(3).is_some() && op.get(4).is_none(),
            Some("setLayerZoomRange") => op.get(3).is_some() && op.get(4).is_none(),
            Some("setFilter") => op.get(2).is_some() && op.get(3).is_none(),
            Some("addImage") => structure::image_path(op).is_some(),
            Some("removeImage") => op[1].as_str().is_some_and(|id| !id.is_empty()) && op.get(2).is_none(),
            Some(name) if structure::is_operation(name) => true,
            Some("setStyle") => op.get(1).is_some_and(Value::is_object) && op.get(2).is_none(),
            Some(name) => STATE_OPERATIONS.contains(&name),
            None => false,
        });
    if let Some(op) = ops.clone().filter_map(|o| o[0].as_str()).find(|op| {
        !NOOP_OPERATIONS.contains(op)
            && !STATE_OPERATIONS.contains(op)
            && !(static_replay
                && (CAMERA_OPERATIONS.contains(op)
                    || LAYER_OPERATIONS.contains(op)
                    || matches!(*op, "setStyle" | "pauseTiles")
                    || structure::is_operation(op)))
    }) {
        return Some(format!("operation `{op}`: runtime style/camera changes out of scope"));
    }
    if let Some(reason) = ops.filter(|o| o[0] == "setStyle").find_map(|o| style_exclusion(ex, &o[1], false)) {
        return Some(reason);
    }
    t.as_object()
        .into_iter()
        .flat_map(|o| o.keys())
        .filter(|k| !(k.as_str() == "antialias" && flat::can_multisample(style)))
        .filter(|k| !(k.as_str() == "debug" && flat::borders(style).is_some()))
        .filter(|k| !(k.as_str() == "showOverdrawInspector" && flat::can_count_fragments(style)))
        .find_map(|k| rule("test_options", k))
}

/// Mismatched pixel count between two same-sized PNGs.
pub fn compare(a: &Path, b: &Path, threshold: Option<&str>) -> Result<usize, String> {
    let threshold = threshold
        .unwrap_or("0.1285")
        .parse::<f64>()
        .ok()
        .filter(|v| (0.0..=1.0).contains(v))
        .ok_or("expected a threshold between 0 and 1")?;
    let read = |path: &Path| decode_png(path).ok_or_else(|| format!("cannot decode {}", path.display()));
    compare_decoded(read(a)?, read(b)?, threshold)
}

type DecodedPng = (usize, usize, Vec<u8>);

fn compare_decoded((w, h, a): DecodedPng, (bw, bh, b): DecodedPng, threshold: f64) -> Result<usize, String> {
    if (w, h) != (bw, bh) {
        return Err(format!("image dimensions differ: {w}x{h} vs {bw}x{bh}"));
    }
    Ok(pixelmatch::count(&a, &b, w, h, threshold))
}

fn decode_png(path: &Path) -> Option<DecodedPng> {
    let mut dec = png::Decoder::new(std::io::BufReader::new(fs::File::open(path).ok()?));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    buf.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => {
            buf.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect()
        }
        png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return None, // EXPAND removes palettes
    };
    Some((info.width as usize, info.height as usize, rgba))
}

fn encode_png(path: &Path, w: usize, h: usize, rgba: &[u8]) {
    write_png(path, w, h, png::ColorType::Rgba, rgba);
}

fn write_png(path: &Path, w: usize, h: usize, color: png::ColorType, data: &[u8]) {
    let mut enc = png::Encoder::new(std::io::BufWriter::new(fs::File::create(path).unwrap()), w as u32, h as u32);
    enc.set_color(color);
    enc.write_header().unwrap().write_image_data(data).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(target_pointer_width = "64", target_endian = "little"))]
    #[test]
    fn rgba_hash_keeps_native_report_ids() {
        use std::hash::{Hash, Hasher};
        let pixels = [8_u8, 10, 25, 255];
        #[allow(deprecated)]
        let mut old = std::hash::SipHasher::new();
        pixels.as_slice().hash(&mut old);
        assert_eq!(hash_rgba(&pixels), format!("{:016x}", old.finish()));
    }

    #[test]
    fn atmosphere_requires_a_globe_without_other_sky_effects() {
        let rules = json!({"style_properties":{"sky":"sky","terrain":"terrain"}});
        let sky = json!({"projection":{"type":"globe"},"sky":{"atmosphere-blend":0.5}});
        assert_eq!(exclusion(&rules, &sky), None);
        let mut tilted = sky.clone();
        tilted["pitch"] = json!(60);
        assert_eq!(exclusion(&rules, &tilted), None);
        for change in [
            json!({"pitch":61}),
            json!({"terrain":{"source":"dem"}}),
            json!({"projection":{"type":"mercator"}}),
            json!({"sky":{"atmosphere-blend":0.5,"fog-color":"red"}}),
        ] {
            let mut style = sky.clone();
            style.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
            assert!(exclusion(&rules, &style).is_some());
        }
    }

    #[test]
    fn static_zero_exaggeration_keeps_other_exclusions() {
        let rules = json!({"style_properties":{"terrain":"terrain","sky":"sky"}});
        let style = json!({
            "projection":{"type":"globe"}, "pitch":60,
            "terrain":{"source":"dem","exaggeration":0},
            "sources":{"dem":{"type":"raster-dem"}},
            "layers":[{"type":"circle"}]
        });
        assert_eq!(exclusion(&rules, &style), None);
        for change in [
            json!({"terrain":{"source":"dem"}}),
            json!({"terrain":{"source":"dem","exaggeration":1}}),
            json!({"terrain":{"source":"dem","exaggeration":["zoom"]}}),
            json!({"sources":{"dem":{"type":"raster"}}}),
            json!({"layers":[{"type":"fill-extrusion"}]}),
            json!({"sky":{"fog-color":"red"}}),
            json!({"pitch":61}),
        ] {
            let mut other = style.clone();
            other.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
            assert!(exclusion(&rules, &other).is_some(), "{change}");
        }
    }

    #[test]
    fn below_minzoom_requires_a_fixed_top_down_camera_and_known_dem_range() {
        let rules = json!({"style_properties":{"terrain":"terrain"}});
        let style = json!({
            "zoom":2, "terrain":{"source":"dem","exaggeration":1},
            "sources":{"dem":{"type":"raster-dem","tiles":["local://{z}/{x}/{y}"],"tileSize":256,"minzoom":7}}
        });
        assert_eq!(exclusion(&rules, &style), None);
        for change in [
            json!({"zoom":6}),
            json!({"zoom":7}),
            json!({"pitch":1}),
            json!({"projection":{"type":"globe"}}),
            json!({"metadata":{"test":{"height":4096}}}),
            json!({"metadata":{"test":{"operations":[["setZoom",9]]}}}),
            json!({"metadata":{"test":{"fadeDuration":100}}}),
        ] {
            let mut other = style.clone();
            other.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
            assert!(exclusion(&rules, &other).is_some(), "{change}");
        }
        for (key, value) in [("minzoom", Value::Null), ("tileSize", json!(128)), ("url", json!("local://dem.json"))] {
            let mut other = style.clone();
            other["sources"]["dem"][key] = value;
            assert!(exclusion(&rules, &other).is_some(), "{key}");
        }
        // An inline replacement keeps the map's camera, regardless of the new style's zoom.
        let edit = json!({"zoom":9,"metadata":{"test":{"operations":[["setStyle",style]]}}});
        assert!(exclusion(&rules, &edit).is_some());
    }

    #[test]
    fn standalone_compare_rejects_equal_area_with_different_shapes() {
        let pixels = vec![255; 24];
        let image = (3, 2, pixels.clone());
        assert_eq!(compare_decoded(image.clone(), image.clone(), 0.0), Ok(0));
        let error = compare_decoded(image, (2, 3, pixels), 0.0).unwrap_err();
        assert!(error.contains("3x2 vs 2x3"));
    }

    #[test]
    fn comparison_crop_is_bottom_left_including_overlapping_rows() {
        let rgba: Vec<u8> = (0..12).flat_map(|i| [i; 4]).collect();
        for (w, h, expected) in
            [(3, 2, &[4, 5, 6, 8, 9, 10][..]), (3, 3, &[0, 1, 2, 4, 5, 6, 8, 9, 10]), (4, 1, &[8, 9, 10, 11])]
        {
            let crop = report_crop(rgba.clone(), 4, 3, w, h);
            assert_eq!(crop, expected.iter().flat_map(|&v| [v; 4]).collect::<Vec<_>>());
        }
        assert_eq!(report_crop(rgba.clone(), 4, 3, 4, 3), rgba);
    }

    fn empty_suite() -> Suite {
        Suite {
            policy: quality::Policy::load(),
            quality: Mutex::default(),
            metal: None,
            assets: PathBuf::new(),
            reports: PathBuf::new(),
            reuse: None,
        }
    }

    #[test]
    fn adjacent_edits_are_atomic_until_a_frame_or_state_change() {
        let suite = empty_suite();
        let view = View::tile(0, 0, 0, 16);
        let style = json!({"version":8,"sources":{},"layers":[
            {"id":"bg","type":"background","paint":{"background-color":"red"}}
        ]});
        for boundary in [
            None,
            Some(json!(["wait"])),
            Some(json!(["setBearing", 0])),
            Some(json!(["setGlobalStateProperty", "x", 1])),
        ] {
            let mut r = Renderer::new(&style.to_string(), view).unwrap();
            let initial = r.render().unwrap();
            let mut ops = vec![json!(["setLayerZoomRange", "bg", 1, 4])];
            let committed = boundary.is_some();
            ops.extend(boundary);
            ops.push(json!(["setLayoutProperty", "missing", "visibility", "none"]));
            let input = json!({"metadata":{"test":{"operations":ops}}});
            assert!(apply_operations(&mut r, &input, view, &suite).is_err());
            assert_eq!(r.render().unwrap() != initial, committed);
        }
    }

    #[test]
    fn paint_replay_draws_each_wait_and_matches_the_final_document() {
        let style = json!({"version":8,"sources":{},"layers":[
            {"id":"bg","type":"background","paint":{"background-color":"red","background-opacity":0.5}}
        ], "metadata":{"test":{"operations":[
            ["setPaintProperty","bg","background-color","green"], ["wait"],
            ["setPaintProperty","bg","background-opacity",null],
            ["setPaintProperty","bg","background-color","blue"], ["wait"]
        ]}}});
        let final_style = final_paint_style(&style).unwrap();
        assert_eq!(final_style["layers"][0]["paint"], json!({"background-color":"blue"}));
        let view = View::tile(0, 0, 0, 16);
        let suite = Suite { reuse: Some(Mutex::default()), ..empty_suite() };
        let actual = render(&style, view, None, None, &suite, Path::new("paint")).unwrap();
        assert_eq!(actual[..4], [0, 0, 255, 255]);
        let sample = &suite.reuse.unwrap().into_inner().unwrap()["paint"];
        assert_eq!(sample["fresh_paint"], true);
        assert_eq!(sample["error"], Value::Null);
    }

    #[test]
    fn paint_transition_keeps_the_fill_color_until_the_outline_is_set() {
        // The upstream wait-0 fixture uses black for both fill and outline.
        // Contrasting colors make a premature switch visible.
        let mut style = json!({"version":8,"sources":{"g":{"type":"geojson","data":{
            "type":"Polygon","coordinates":[[[-10,-10],[-10,10],[10,10],[10,-10],[-10,-10]]]
        }}},"layers":[{"id":"f","type":"fill","source":"g","paint":{"fill-color":"red"}}]});
        let view = View { tiled: false, ..View::tile(0, 0, 0, 512) };
        let draw = |s: &Value| render(s, view, None, None, &empty_suite(), Path::new("outline")).unwrap();
        let initial = draw(&style);
        let mut end = style.clone();
        end["layers"][0]["paint"]["fill-outline-color"] = json!("blue");
        let final_pixels = draw(&end);
        assert!(initial != final_pixels);
        for (ms, expected) in [(0, &initial), (300, &initial), (301, &final_pixels)] {
            style["metadata"] = json!({"test":{"operations":[
                ["wait"], ["setPaintProperty","f","fill-outline-color","blue"], ["wait",0], ["wait",ms]
            ]}});
            assert!(draw(&style) == *expected, "wrong outline at {ms} ms");
        }
    }

    #[test]
    fn paint_after_inline_style_matches_a_fresh_draw() {
        let next = json!({"version":8,"sources":{},"layers":[
            {"id":"bg","type":"background","paint":{"background-color":"red"}}
        ]});
        let style = json!({"version":8,"sources":{},"layers":[],"metadata":{"test":{
            "maxZoom":12,"operations":[["setStyle",next],["wait"],["setPaintProperty","bg","background-color","blue"],["wait"]]
        }}});
        let final_style = final_paint_style(&style).unwrap();
        assert_eq!(final_style["metadata"]["test"], json!({"maxZoom":12}));
        assert_eq!(final_style["layers"][0]["paint"]["background-color"], "blue");
        let suite = Suite { reuse: Some(Mutex::default()), ..empty_suite() };
        let pixels = render(&style, View::tile(0, 0, 0, 16), None, None, &suite, Path::new("replacement")).unwrap();
        assert_eq!(pixels[..4], [0, 0, 255, 255]);
        let sample = &suite.reuse.unwrap().into_inner().unwrap()["replacement"];
        assert_eq!(sample["fresh_paint"], true);
        assert_eq!(sample["error"], Value::Null);
    }

    #[test]
    fn set_layer_zoom_range_null_keeps_existing_bound() {
        let suite = empty_suite();
        let view = View::tile(0, 0, 0, 16);
        let style = json!({"version":8,"sources":{},"layers":[
            {"id":"bg","type":"background","minzoom":1,"paint":{"background-color":"red"}}
        ],"metadata":{"test":{"operations":[["setLayerZoomRange","bg",null,4]]}}});
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        let hidden = r.render().unwrap();
        apply_operations(&mut r, &style, view, &suite).unwrap();
        // minzoom=1 must stay intact at z0, matching GL JS setLayerZoomRange(id, null, 4).
        assert!(r.render().unwrap() == hidden);
    }

    #[test]
    fn set_style_replaces_zoom_bounds_between_edit_batches() {
        let suite = empty_suite();
        let view = View::tile(0, 0, 0, 16);
        let next = json!({"version":8,"sources":{},"layers":[
            {"id":"bg","type":"background","minzoom":0,"paint":{"background-color":"blue"}}
        ]});
        let style = json!({"version":8,"sources":{},"layers":[
            {"id":"bg","type":"background","minzoom":1,"paint":{"background-color":"red"}}
        ],"metadata":{"test":{"operations":[
            ["setLayerZoomRange","bg",2,4], ["setStyle",next], ["setLayerZoomRange","bg",null,4]
        ]}}});
        assert_eq!(exclusion(&json!({}), &style), None);
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        apply_operations(&mut r, &style, view, &suite).unwrap();
        let mut fresh = Renderer::new(&next.to_string(), view).unwrap();
        assert_eq!(r.render().unwrap(), fresh.render().unwrap());
    }

    #[test]
    fn flat_roll_adds_to_bearing_only_when_unobservable() {
        let style = json!({"roll":45,"bearing":30,"layers":[{"type":"symbol"}]});
        let mut flat = style.clone();
        static_fixture(&mut flat);
        assert_eq!(flat["bearing"], 75.);
        assert!(flat.get("roll").is_none());
        for other in [
            json!({"pitch":1}),
            json!({"projection":{"type":"globe"}}),
            json!({"projection":{"type":["global-state","projection"]}}),
            json!({"layers":[{"filter":[">",["bearing"],40]}]}),
            json!({"metadata":{"test":{"operations":[["setBearing",25]]}}}),
        ] {
            let mut unsupported = style.clone();
            unsupported.as_object_mut().unwrap().extend(other.as_object().unwrap().clone());
            let original = unsupported.clone();
            static_fixture(&mut unsupported);
            assert_eq!(unsupported, original);
            assert!(exclusion(&json!({}), &unsupported).is_some());
        }
    }

    #[test]
    fn fake_canvas_requires_a_matching_static_local_png() {
        let style = json!({
            "sources":{"photo":{"type":"canvas","animate":false,"canvas":"frame","coordinates":[[1,1],[2,1],[2,0],[1,0]]}},
            "metadata":{"test":{"addFakeCanvas":{"id":"frame","image":"./image/0.png"}}}
        });
        let mut converted = style.clone();
        static_fixture(&mut converted);
        let source = &converted["sources"]["photo"];
        assert_eq!(source["type"], "image");
        assert_eq!(source["url"], "local://image/0.png");
        assert_eq!(source["coordinates"], style["sources"]["photo"]["coordinates"]);
        assert!(source.get("canvas").is_none() && source.get("animate").is_none());
        assert!(converted["metadata"]["test"].get("addFakeCanvas").is_none());
        for file in ["/x.png", "../x.png", "image/%2E%2E/x.png", "image/../x.png", "https://example.com/x.png", "x.jpg"]
        {
            let mut invalid = style.clone();
            invalid["metadata"]["test"]["addFakeCanvas"]["image"] = json!(file);
            let original = invalid.clone();
            static_fixture(&mut invalid);
            assert_eq!(invalid, original);
        }
        let mut wrong_id = style.clone();
        wrong_id["metadata"]["test"]["addFakeCanvas"]["id"] = json!("other");
        let mut update = style.clone();
        update["metadata"]["test"]["operations"] = json!([["wait"], ["updateFakeCanvas", "photo", "a.png", "b.png"]]);
        for mut unsupported in [wrong_id, update] {
            let original = unsupported.clone();
            static_fixture(&mut unsupported);
            assert_eq!(unsupported, original);
        }
    }

    #[test]
    fn canvas_pause_keeps_the_playing_frame_unless_the_canvas_resizes() {
        let style = json!({
            "sources":{"s":{"type":"canvas","animate":false,"canvas":"frame"}},
            "layers":[{"type":"raster","source":"s","paint":{"raster-fade-duration":0}}],
            "metadata":{"test":{
                "addFakeCanvas":{"id":"frame","image":"./initial.png"},
                "operations":[["wait"],["updateFakeCanvas","s","./playing.png","./paused.png"]]
            }}
        });
        for (width, frame) in [(10, "local://playing.png"), (11, "local://paused.png")] {
            let replay = canvas_update(&style, |path| match path {
                "playing.png" => Some((10, 15)),
                "paused.png" => Some((width, 15)),
                _ => None,
            })
            .unwrap();
            assert_eq!(replay["sources"]["s"]["url"], "local://initial.png");
            let ops = &replay["metadata"]["test"]["operations"];
            assert_eq!(ops[0], json!(["wait"]));
            assert_eq!(ops[1][0], "setStyle");
            assert_eq!(ops[1][1]["sources"]["s"]["url"], frame);
            assert_eq!(ops[2], json!(["wait"]));
        }
        assert!(canvas_update(&style, |_| None).is_none());
        let mut shared = style.clone();
        shared["sources"]["other"] = style["sources"]["s"].clone();
        assert!(canvas_update(&shared, |_| panic!("unexpected PNG read")).is_none());
        for (pointer, value) in [
            ("/metadata/test/operations/1/2", json!("../bad.png")),
            ("/metadata/test/operations/1/3", json!("https://example.com/x.png")),
            ("/metadata/test/operations/0", json!(["wait", 0])),
            ("/sources/s/canvas", json!("other")),
            ("/layers/0/paint/raster-fade-duration", json!(300)),
        ] {
            let mut invalid = style.clone();
            *invalid.pointer_mut(pointer).unwrap() = value;
            assert!(canvas_update(&invalid, |_| panic!("unexpected PNG read")).is_none());
        }
    }

    #[test]
    fn initial_image_preserves_density_and_checks_added_layers() {
        let mut style = json!({"version":8, "sources":{}, "layers":[], "metadata":{"test":{"operations":[
            ["wait"], ["addImage","pin","./image/pin.png",{"pixelRatio":1.5,"sdf":true}], ["wait"],
            ["addSource","s",{"type":"geojson"}], ["wait"],
            ["addLayer",{"id":"pins","source":"s","type":"symbol"}], ["wait"]
        ]}}});
        let image = initial_image(&mut style).unwrap();
        assert_eq!(image.file, Path::new("image/pin.png"));
        assert_eq!(image.ratio, 1.5);
        assert!(image.sdf);
        assert_eq!(style["sources"]["s"]["type"], "geojson");
        assert_eq!(exclusion(&json!({}), &style), None);
        assert!(exclusion(&json!({"layer_types":{"symbol":"excluded"}}), &style).is_some());
    }

    #[test]
    fn image_replacement_runs_on_the_live_renderer() {
        let add = json!(["addImage", "pin", "image/pin.png"]);
        let mut style = json!({"version":8,"sources":{},"layers":[],"metadata":{"test":{
            "operations":[add, ["wait"], ["removeImage", "pin"], add, ["wait"]]
        }}});
        let original = style.clone();
        assert!(initial_image(&mut style).is_none());
        assert_eq!(style, original);
        assert_eq!(exclusion(&json!({}), &style), None);
    }

    #[test]
    fn unsupported_image_sequences_are_left_intact() {
        let add = json!(["addImage", "pin", "image/pin.png"]);
        for ops in [
            json!([add, ["wait"], ["removeImage", "pin", {}], add, ["wait"]]),
            json!([add, ["wait"], ["removeImage", ""]]),
            json!([add,["wait",50],["addLayer",{"id":"x"}],["wait"]]),
            json!([["addImage", "pin", "../pin.png"], ["wait"]]),
            json!([["addImage","pin","image/pin.png",{"pixelRatio":0}],["wait"]]),
            json!([["addImage","pin","image/pin.png",{"stretchX":[]}],["wait"]]),
        ] {
            let mut style = json!({"version":8,"sources":{},"layers":[],"metadata":{"test":{"operations":ops}}});
            let original = style.clone();
            assert!(initial_image(&mut style).is_none());
            assert_eq!(style, original);
            assert!(exclusion(&json!({}), &style).is_some());
        }
    }

    #[test]
    fn local_style_keeps_camera_operations_and_uses_packaged_tiles() {
        let wrapper = json!({"version":8, "sources":{}, "layers":[], "metadata":{"test":{"operations":[
            ["setStyle","local://styles/norway.json"], ["setZoom",12], ["setCenter",[10.8181,64.863174]], ["wait"]
        ]}}});
        let loaded = initial_style(wrapper, |_| json!({"version":8, "sources":{}, "layers":[]}));
        assert_eq!(
            loaded["metadata"]["test"]["operations"],
            json!([["setZoom", 12], ["setCenter", [10.8181, 64.863174]], ["wait"]])
        );
        assert_eq!(exclusion(&json!({}), &loaded), None);
        let assets = Path::new("render/assets");
        assert_eq!(
            real_world_tile(assets, "norway/12-1-2.mvt").unwrap(),
            Path::new("render/real-world/norway/12-1-2.mvt")
        );
        for bad in ["../a.mvt", "norway/../a.mvt", "norway//a.mvt"] {
            assert!(real_world_tile(assets, bad).is_none());
        }
    }

    #[test]
    fn only_an_empty_wrapper_can_load_a_local_style() {
        let wrapper = json!({"version":8, "sources":{}, "layers":[], "metadata":{"test":{
            "width":64, "allowed":0.001, "operations":[["setStyle","local://styles/map.json"],["wait"]]
        }}});
        let loaded = initial_style(wrapper.clone(), |file| {
            assert_eq!(file, "map.json");
            json!({"version":8, "sources":{}, "layers":[{"type":"fill-extrusion"}]})
        });
        assert_eq!(loaded["metadata"]["test"], json!({"width":64,"allowed":0.001}));
        let rules = json!({"layer_types":{"fill-extrusion":"3D"}});
        assert!(exclusion(&rules, &loaded).is_some());
        for (path, value) in [
            ("/layers", json!([{"type":"background"}])),
            ("/metadata/test/operations/0/1", json!("local://styles/../map.json")),
            ("/metadata/test/operations/0/1", json!({"version":8})),
            ("/metadata/test/operations/1", json!(["wait", 100])),
            ("/metadata/test/operations/1", json!(["setZoom", 2])),
        ] {
            let mut other = wrapper.clone();
            *other.pointer_mut(path).unwrap() = value;
            assert_eq!(initial_style(other.clone(), |_| panic!("unexpected load")), other);
        }
    }

    #[test]
    fn first_source_and_layer_require_an_empty_map_and_no_intermediate_frames() {
        let source = json!(["addSource","s",{"type":"geojson","data":"local://points.geojson"}]);
        let layer = json!(["addLayer",{"id":"dots","type":"circle","source":"s"}]);
        let wrapper = json!({"version":8,"sources":{},"layers":[],"transition":{"duration":0},
            "metadata":{"test":{"width":64,"operations":[source,layer,["wait"]]}}});
        let loaded = initial_style(wrapper.clone(), |_| unreachable!());
        assert_eq!(loaded["sources"]["s"], source[2]);
        assert_eq!(loaded["layers"], json!([layer[1]]));
        assert_eq!(loaded["metadata"]["test"], json!({"width":64}));
        assert!(exclusion(&json!({"source_types":{"geojson":"excluded"}}), &loaded).is_some());
        assert!(exclusion(&json!({"layer_types":{"circle":"excluded"}}), &loaded).is_some());
        let mut fading = wrapper.clone();
        fading["metadata"]["test"]["fadeDuration"] = json!(50);
        assert_eq!(initial_style(fading.clone(), |_| unreachable!()), fading);
        for (path, value) in [
            ("/sources", json!({"existing":source[2]})),
            ("/layers", json!([{"type":"background","id":"bg"}])),
            ("/transition/duration", json!(100)),
            ("/metadata/test/operations/0", json!(["addSource", "s", source[2], {}])),
            ("/metadata/test/operations/1/1/source", json!("other")),
            ("/metadata/test/operations/1", json!(["addLayer", layer[1], "before"])),
            ("/metadata/test/operations/2", json!(["wait", 50])),
            ("/metadata/test/operations", json!([source, ["wait"], layer, ["wait"]])),
        ] {
            let mut other = wrapper.clone();
            *other.pointer_mut(path).unwrap() = value;
            assert_eq!(initial_style(other.clone(), |_| unreachable!()), other);
        }
    }

    #[test]
    fn layer_replay_keeps_unsupported_operations_excluded() {
        let rules = json!({"layout_properties":{"symbol-height-offset":"3D"}});
        let mut style = json!({"metadata":{"test":{"operations":[["setZoom", 2], ["wait"],
            ["setFilter","a",null],["setLayoutProperty","a","visibility","none"],
            ["setLayerZoomRange","a",1,4],["wait"],["setPaintProperty","a","fill-color",null]]}}});
        assert_eq!(exclusion(&rules, &style), None);
        style["metadata"]["test"]["operations"][5] = json!(["wait", "idle"]);
        assert_eq!(exclusion(&rules, &style), None);
        style["metadata"]["test"]["operations"][5] =
            json!(["setPaintProperty", "a", "fill-opacity-transition", {"duration":100}]);
        assert_eq!(exclusion(&rules, &style), None);
        for op in [
            json!(["wait", -1]),
            json!(["wait", 100, {}]),
            json!(["wait", "render"]),
            json!(["wait", "idle", 100]),
            json!(["setPaintProperty", "a", "fill-opacity", 0, {}]),
            json!(["setFilter", "a", null, {}]),
            json!(["setLayoutProperty", "a", "symbol-height-offset", 5]),
        ] {
            style["metadata"]["test"]["operations"][5] = op;
            assert!(exclusion(&rules, &style).is_some());
        }
    }

    #[test]
    fn paused_geojson_keeps_the_filter_zoom_but_paint_uses_the_camera() {
        let mut style = json!({"version":8,"sources":{"g":{"type":"geojson","data":{
            "type":"Polygon","coordinates":[[[-10,-10],[-10,10],[10,10],[10,-10],[-10,-10]]]
        }}},"layers":[{"id":"land","type":"fill","source":"g","filter":["<",["zoom"],1],
            "paint":{"fill-color":"green","fill-antialias":false,
                     "fill-opacity":["interpolate",["linear"],["zoom"],0,0,2,1]}}],
            "metadata":{"test":{"operations":[["pauseTiles","g"],["setZoom",2],["wait"]]}}});
        let view = View { tiled: false, width: 64, height: 64, ..View::tile(0, 0, 0, 512) };
        let draw = |style: &Value| {
            assert_eq!(exclusion(&json!({}), style), None);
            render(style, view, None, None, &empty_suite(), Path::new("pause")).unwrap()
        };
        let paused = draw(&style);
        assert!(paused.as_chunks::<4>().0.iter().all(|c| *c == [0, 128, 0, 255]));
        style["metadata"]["test"]["operations"] = json!([["setZoom", 2], ["wait"]]);
        assert!(draw(&style).iter().all(|&v| v == 0));
        for ops in [
            json!([["pauseTiles", "missing"], ["setZoom", 2]]),
            json!([["pauseTiles", "g"], ["wait", 0]]),
            json!([["pauseTiles", "g"], ["setStyle", {}]]),
            json!([["setZoom", 1], ["pauseTiles", "g"]]),
        ] {
            style["metadata"]["test"]["operations"] = ops;
            assert!(exclusion(&json!({}), &style).is_some());
        }
        style["metadata"]["test"]["operations"] = json!([["pauseTiles", "g"], ["setZoom", 2]]);
        style["sources"]["g"]["type"] = json!("vector");
        assert!(exclusion(&json!({}), &style).is_some());
    }

    #[test]
    fn static_camera_and_fade_replay_rules() {
        let pan = json!(["setCenter", [175, -2.5]]);
        let mut style = json!({"projection":{"type":"globe"}, "metadata":{"test":{
            "operations":[["idle"], pan, ["wait", 100]]
        }}});
        let rules = json!({});
        assert_eq!(exclusion(&rules, &style), None);
        assert_eq!(parse_center(&pan).unwrap(), [175., -2.5]);
        assert!(parse_center(&json!(["setCenter", [12]])).is_err());
        assert!(parse_center(&json!(["setCenter", ["12", 0]])).is_err());
        let mut view = View::tile(0, 0, 0, 512);
        for op in [pan, json!(["setZoom", 2.5, null]), json!(["setBearing", 90])] {
            style["metadata"]["test"]["operations"][0] = op.clone();
            assert_eq!(exclusion(&rules, &style), None);
            update_camera(&mut view, &op).unwrap();
        }
        assert_eq!((view.center, view.zoom, view.bearing), ([175., -2.5], 2.5, 90.));
        assert!(update_camera(&mut view, &json!(["setZoom", "1"])).is_err());
        assert!(update_camera(&mut view, &json!(["setBearing"])).is_err());
        style["metadata"]["test"]["operations"][0] = json!(["setFeatureState", {}, {}]);
        assert_eq!(exclusion(&rules, &style), None);
        for op in [json!(["setZoom", 2, {}]), json!(["setPitch", 45]), json!(["wait", "100"]), json!(["idle", 50])] {
            style["metadata"]["test"]["operations"][0] = op;
            assert!(exclusion(&rules, &style).is_some());
        }
        style["metadata"]["test"]["operations"][0] = json!(["wait"]);
        style["metadata"]["test"]["fadeDuration"] = json!(100);
        assert_eq!(exclusion(&rules, &style), None);
        style["metadata"]["test"]["fadeDuration"] = json!(-1);
        assert!(exclusion(&rules, &style).is_some());
    }

    #[test]
    fn reuse_checks_every_channel_and_counts_pixels() {
        let first = [0; 12];
        assert_eq!(compare_reuse(&first, &first), None);
        assert!(compare_reuse(&first, &first[..8]).unwrap().contains("length"));
        let mut again = first;
        again[7] = 1;
        assert!(compare_reuse(&first, &again).unwrap().contains("index 1"));
        again[4..12].fill(2);
        assert!(compare_reuse(&first, &again).unwrap().starts_with("2 differing"));
    }

    #[test]
    fn worker_results_follow_input_order() {
        let cases: Vec<_> = (0..100).rev().collect();
        assert_eq!(run_cases(&cases, |n| *n), cases);
        assert!(run_cases(&[] as &[usize], |n| *n).is_empty());
        assert_eq!(run_cases(&[42], |n| *n), [42]);
    }

    #[test]
    fn set_style_exclusion_checks_target_style_and_options() {
        let rules = json!({"layer_types": {"fill-extrusion": "3D layer"}});
        let base = json!({
            "version": 8,
            "sources": {},
            "layers": [],
            "metadata": {"test": {"operations": [
                ["setStyle", {"version": 8, "sources": {}, "layers": [{"id": "bg", "type": "background"}]}],
                ["wait"]
            ]}}
        });
        assert_eq!(exclusion(&rules, &base), None);

        let mut with_3d = base.clone();
        with_3d["metadata"]["test"]["operations"][0][1]["layers"][0]["type"] = json!("fill-extrusion");
        assert!(exclusion(&rules, &with_3d).unwrap().contains("3D layer"));

        let mut with_opts = base.clone();
        with_opts["metadata"]["test"]["operations"][0] = json!(["setStyle", {"version": 8}, {"diff": false}]);
        assert!(exclusion(&rules, &with_opts).unwrap().contains("setStyle"));
    }
}
