//! Interactive terminal map prototype (RGBA -> Braille / ASCII) over `ml2drender::Renderer`.
//!
//! Host owns terminal I/O, input coalescing, resource loading, and progressive redraws via
//! `Renderer::render_frame_ms`. Vector paths and labels come from scene capture.

#[cfg(not(target_os = "wasi"))]
mod braille;
#[cfg(not(target_os = "wasi"))]
mod camera;
#[cfg(not(target_os = "wasi"))]
mod color;
#[cfg(not(target_os = "wasi"))]
use color::Palette;
#[cfg(not(target_os = "wasi"))]
mod input;
#[cfg(not(target_os = "wasi"))]
mod scene_render;
#[cfg(not(target_os = "wasi"))]
pub(crate) mod tty;

#[cfg(not(target_os = "wasi"))]
use braille::{CellGrid, RenderMode, render_rgba_into_grid, write_diff_with_scratch, write_snapshot};
#[cfg(not(target_os = "wasi"))]
use camera::{Camera, Viewport};
#[cfg(not(target_os = "wasi"))]
use input::{InputEvent, Key, MouseButton, MouseKind};
#[cfg(not(target_os = "wasi"))]
use ml2drender::{FeatureIndex, Renderer, ScreenCamera, ScreenProjection};
#[cfg(not(target_os = "wasi"))]
use scene_render::{SceneScratch, overlay_scene_labels_with_scratch, render_scene_vectors_with_scratch};
#[cfg(not(target_os = "wasi"))]
use serde_json::Value;
#[cfg(not(target_os = "wasi"))]
use std::io::{self, Write};
use std::path::Path;
#[cfg(not(target_os = "wasi"))]
use std::path::PathBuf;
#[cfg(not(target_os = "wasi"))]
use std::sync::mpsc;
#[cfg(not(target_os = "wasi"))]
use std::time::{Duration, Instant};

#[cfg(target_os = "wasi")]
pub fn run(_root: &Path, _args: &[String]) {
    eprintln!("term subcommand is not supported on WASI");
    std::process::exit(2);
}

#[cfg(not(target_os = "wasi"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TermBackend {
    /// Direct vector paths (Background/Fill/Line/Circle) -> Braille + whole-cell Unicode/emoji labels.
    Vector,
    /// RGBA -> Braille (preserves raster/DEM/hillshade) + whole-cell Unicode/emoji labels overlaid.
    Hybrid,
    /// Step 1 raw RGBA -> Braille/ASCII without direct vector or label capture.
    Rgba,
}

#[cfg(not(target_os = "wasi"))]
impl TermBackend {
    fn for_frame(self, scene: Option<&ml2drender::Scene>) -> Self {
        if self == Self::Vector
            && scene.is_some_and(|s| {
                s.items.iter().any(|item| matches!(item, ml2drender::SceneItem::RequiresRaster { .. }))
            })
        {
            Self::Hybrid
        } else {
            self
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Vector => Self::Hybrid,
            Self::Hybrid => Self::Rgba,
            Self::Rgba => Self::Vector,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Vector => "vector",
            Self::Hybrid => "hybrid",
            Self::Rgba => "rgba",
        }
    }
}

#[cfg(not(target_os = "wasi"))]
struct Options {
    style: String,
    globe: bool,
    hillshade: bool,
    center: Option<[f64; 2]>,
    zoom: Option<f64>,
    bearing: Option<f64>,
    size: Option<(u16, u16)>,
    aspect: Option<f64>,
    mode: RenderMode,
    backend: Option<TermBackend>,
    mono: bool,
    palette: Palette,
    ordered: bool,
    once: bool,
    stats: bool,
    assets: Option<PathBuf>,
}

#[cfg(not(target_os = "wasi"))]
fn usage() -> &'static str {
    "usage: ml2drender term <style.json|url> [options]\n\
     options:\n  \
       --hillshade                    add Mapterhorn if the style has no hillshade\n  \
       --globe                        start on a globe (default zoom: 0)\n  \
       --center <lng,lat>             initial center\n  \
       --zoom <z>                     initial zoom\n  \
       --bearing <deg>                initial bearing in degrees\n  \
       --size <cols>x<rows>           override terminal size (e.g. 120x40)\n  \
       --aspect <w/h>                 cell width/height ratio (default: probe or 0.5)\n  \
       --mode <braille|ascii|smooth>  glyph mode (default: braille)\n  \
       --backend <vector|hybrid|rgba> terminal backend (vector falls back to hybrid for raster or unsupported paint)\n  \
       --color <auto|truecolor|256|16|mono> terminal palette (default: auto)\n  \
       --dither <none|ordered> background dithering for indexed colors\n  \
       --mono                         monochrome output without ANSI colors\n  \
       --once                         render one frame to stdout and exit\n  \
       --stats                        print timing/byte stats on stderr in --once mode\n  \
       --assets <dir>                 directory for local:// resources (default: fixtures/render/assets)\n\
     controls:\n  \
       wheel / +/-                    zoom (wheel anchors at cursor)\n  \
       left drag / arrows / wasd      pan\n  \
       right drag / [ ]               rotate around center (r resets bearing)\n  \
       click / double-click           inspect feature / zoom in at cursor\n  \
       g                              switch globe / Mercator\n  \
       R                              retry failed downloads\n  \
       b / v / l / m / q              cycle glyphs, backend, labels, monochrome, quit"
}

#[cfg(not(target_os = "wasi"))]
fn parse_args(root: &Path, args: &[String]) -> Result<Options, String> {
    let mut style: Option<String> = None;
    let mut globe = false;
    let mut hillshade = false;
    let mut center = None;
    let mut zoom = None;
    let mut bearing = None;
    let mut size = None;
    let mut aspect = None;
    let mut mode = RenderMode::Braille;
    let mut backend = None;
    let mut palette = Palette::parse("auto")?;
    let mut ordered = false;
    let mut once = false;
    let mut stats = false;
    let mut assets = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let next = |i: &mut usize, flag: &str| -> Result<&str, String> {
            *i += 1;
            args.get(*i).map(String::as_str).ok_or_else(|| format!("missing value for {flag}"))
        };
        match a {
            "-h" | "--help" => return Err(usage().to_string()),
            "--center" => {
                let v = next(&mut i, "--center")?;
                let mut parts = v.splitn(2, ',');
                let lng: f64 = parts
                    .next()
                    .and_then(|s| s.parse().ok())
                    .filter(|n: &f64| n.is_finite())
                    .ok_or_else(|| format!("invalid --center: {v}"))?;
                let lat: f64 = parts
                    .next()
                    .and_then(|s| s.parse().ok())
                    .filter(|n: &f64| n.is_finite())
                    .ok_or_else(|| format!("invalid --center: {v}"))?;
                center = Some([lng, lat]);
            }
            "--zoom" => {
                let v = next(&mut i, "--zoom")?;
                let z: f64 =
                    v.parse().ok().filter(|n: &f64| n.is_finite()).ok_or_else(|| format!("invalid --zoom: {v}"))?;
                zoom = Some(z);
            }
            "--bearing" => {
                let v = next(&mut i, "--bearing")?;
                let b: f64 =
                    v.parse().ok().filter(|n: &f64| n.is_finite()).ok_or_else(|| format!("invalid --bearing: {v}"))?;
                bearing = Some(b);
            }
            "--size" => {
                let v = next(&mut i, "--size")?;
                let mut parts = v.splitn(2, ['x', 'X', ',']);
                let cols: u16 =
                    parts.next().and_then(|s| s.parse().ok()).ok_or_else(|| format!("invalid --size: {v}"))?;
                let rows: u16 =
                    parts.next().and_then(|s| s.parse().ok()).ok_or_else(|| format!("invalid --size: {v}"))?;
                if cols == 0 || rows == 0 {
                    return Err(format!("invalid --size: {v}"));
                }
                size = Some((cols, rows));
            }
            "--aspect" => {
                let v = next(&mut i, "--aspect")?;
                let a: f64 = v
                    .parse()
                    .ok()
                    .filter(|&n: &f64| n.is_finite() && n > 0.0)
                    .ok_or_else(|| format!("invalid --aspect: {v}"))?;
                aspect = Some(a);
            }
            "--mode" => {
                let v = next(&mut i, "--mode")?;
                mode = match v {
                    "braille" => RenderMode::Braille,
                    "ascii" => RenderMode::Ascii,
                    "smooth" => RenderMode::Smooth,
                    _ => return Err(format!("invalid --mode: {v} (expected braille, ascii or smooth)")),
                };
            }
            "--backend" => {
                let v = next(&mut i, "--backend")?;
                backend = Some(match v {
                    "vector" => TermBackend::Vector,
                    "hybrid" => TermBackend::Hybrid,
                    "rgba" => TermBackend::Rgba,
                    _ => return Err(format!("invalid --backend: {v} (expected vector, hybrid, or rgba)")),
                });
            }
            "--hillshade" => hillshade = true,
            "--globe" => globe = true,
            "--mono" => palette = Palette::Mono,
            "--color" => palette = Palette::parse(next(&mut i, "--color")?)?,
            "--dither" => {
                ordered = match next(&mut i, "--dither")? {
                    "none" => false,
                    "ordered" => true,
                    v => return Err(format!("invalid --dither: {v} (expected none or ordered)")),
                }
            }
            "--once" => once = true,
            "--stats" => stats = true,
            "--assets" => assets = Some(PathBuf::from(next(&mut i, "--assets")?)),
            other if other.starts_with('-') => return Err(format!("unknown option: {other}\n{}", usage())),
            other => {
                if style.is_some() {
                    return Err(format!("unexpected argument: {other}\n{}", usage()));
                }
                style = Some(other.to_string());
            }
        }
        i += 1;
    }

    let style = style.ok_or_else(|| usage().to_string())?;
    let default_assets = root.join("fixtures/render/assets");
    let assets = assets.or_else(|| default_assets.is_dir().then_some(default_assets));
    let mono = palette == Palette::Mono;
    if mono {
        palette = Palette::TrueColor;
    }
    Ok(Options {
        style,
        globe,
        hillshade,
        center,
        zoom: zoom.or(globe.then_some(0.0)),
        bearing,
        size,
        aspect,
        mode,
        backend,
        mono,
        palette,
        ordered,
        once,
        stats,
        assets,
    })
}

#[cfg(not(target_os = "wasi"))]
struct SymbolLayerVisibility {
    id: String,
    original: Value,
}

#[cfg(not(target_os = "wasi"))]
fn add_hillshade(json: &mut String) -> Result<bool, String> {
    let mut doc: Value = serde_json::from_str(json).map_err(|e| format!("invalid style JSON: {e}"))?;
    // Respect the style's source, paint, ordering and visibility even if the
    // user also requested the fallback from the command line.
    if doc["layers"].as_array().is_some_and(|layers| layers.iter().any(|l| l["type"] == "hillshade")) {
        return Ok(false);
    }
    let id = "terminal-mapterhorn";
    let sources = doc.get_mut("sources").and_then(Value::as_object_mut).ok_or("expected style sources")?;
    if sources.contains_key(id) {
        return Err(format!("source {id} already exists"));
    }
    sources.insert(
        id.into(),
        serde_json::json!({
            "type":"raster-dem", "encoding":"terrarium", "tileSize":512, "maxzoom":12,
            "tiles":["https://tiles.mapterhorn.com/{z}/{x}/{y}.webp"],
            "attribution":"<a href='https://mapterhorn.com/attribution'>© Mapterhorn</a>"
        }),
    );
    let layers = doc.get_mut("layers").and_then(Value::as_array_mut).ok_or("expected style layers")?;
    if layers.iter().any(|l| l["id"] == id) {
        return Err(format!("layer {id} already exists"));
    }
    let at = layers
        .iter()
        .position(|l| matches!(l["type"].as_str(), Some("line" | "circle" | "symbol")))
        .unwrap_or(layers.len());
    layers.insert(at, serde_json::json!({
        "id":id, "type":"hillshade", "source":id,
        "paint":{"hillshade-exaggeration":0.5, "hillshade-highlight-color":"#d2deb3", "hillshade-shadow-color":"#030a12"}
    }));
    *json = doc.to_string();
    Ok(true)
}

#[cfg(not(target_os = "wasi"))]
fn projected_style(json: &str, globe: bool) -> Result<String, String> {
    let mut doc: Value = serde_json::from_str(json).map_err(|e| format!("invalid style JSON: {e}"))?;
    let root = doc.as_object_mut().ok_or("style must be a JSON object")?;
    root.insert("projection".into(), serde_json::json!({"type": if globe {"globe"} else {"mercator"}}));
    Ok(doc.to_string())
}

#[cfg(not(target_os = "wasi"))]
fn globe_requested(style_json: &str) -> bool {
    serde_json::from_str::<Value>(style_json)
        .ok()
        .is_some_and(|doc| matches!(doc["projection"]["type"].as_str(), Some("globe" | "vertical-perspective")))
}

#[cfg(not(target_os = "wasi"))]
fn is_globe(cam: Option<ScreenCamera>) -> bool {
    matches!(cam.map(|c| c.projection), Some(ScreenProjection::Globe(_)))
}

#[cfg(not(target_os = "wasi"))]
fn set_labels(renderer: &mut Renderer, layers: &[SymbolLayerVisibility], visible: bool) {
    for sym in layers {
        let val = if visible { sym.original.clone() } else { Value::String("none".into()) };
        let _ = renderer.set_layout_property(&sym.id, "visibility", val);
    }
}

#[cfg(not(target_os = "wasi"))]
fn extract_style_defaults(style_json: &str) -> Result<([f64; 2], f64, f64, Vec<SymbolLayerVisibility>), String> {
    let doc: Value = serde_json::from_str(style_json).map_err(|e| format!("invalid style JSON: {e}"))?;
    let center = doc
        .get("center")
        .and_then(|c| c.as_array())
        .filter(|a| a.len() >= 2)
        .and_then(|a| Some([a[0].as_f64()?, a[1].as_f64()?]))
        .unwrap_or([0.0, 0.0]);
    let zoom = doc.get("zoom").and_then(Value::as_f64).unwrap_or(2.0);
    let bearing = doc.get("bearing").and_then(Value::as_f64).unwrap_or(0.0);
    let mut symbol_layers = Vec::new();
    if let Some(layers) = doc.get("layers").and_then(Value::as_array) {
        for layer in layers {
            let ty = layer.get("type").and_then(Value::as_str);
            if ty == Some("symbol")
                && let Some(id) = layer.get("id").and_then(Value::as_str)
            {
                let original = layer
                    .get("layout")
                    .and_then(|l| l.get("visibility"))
                    .cloned()
                    .unwrap_or_else(|| Value::String("visible".into()));
                symbol_layers.push(SymbolLayerVisibility { id: id.to_string(), original });
            }
        }
    }
    Ok((center, zoom, bearing, symbol_layers))
}

#[cfg(not(target_os = "wasi"))]
pub fn run(root: &Path, args: &[String]) {
    let opts = match parse_args(root, args) {
        Ok(o) => o,
        Err(msg) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
    };
    let (style_json, style_dir) = match tty::load_style_source(&opts.style, opts.assets.as_deref())
        .and_then(|(mut json, dir)| {
            if opts.hillshade {
                add_hillshade(&mut json)?;
            }
            Ok((json, dir))
        })
        .and_then(|(json, dir)| if opts.globe { Ok((projected_style(&json, true)?, dir)) } else { Ok((json, dir)) })
    {
        Ok(s) => s,
        Err(e) => {
            eprintln!("term: {e}");
            std::process::exit(1);
        }
    };
    if style_json.contains("https://tiles.mapterhorn.com/") {
        eprintln!("Terrain © Mapterhorn https://mapterhorn.com/attribution");
    }
    let (def_center, def_zoom, def_bearing, symbol_layers) = match extract_style_defaults(&style_json) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("term: {e}");
            std::process::exit(1);
        }
    };
    let backend = opts.backend.unwrap_or(TermBackend::Vector);
    let camera = Camera::new(
        opts.center.unwrap_or(def_center),
        opts.zoom.unwrap_or(def_zoom),
        opts.bearing.unwrap_or(def_bearing),
    );
    if opts.once {
        if let Err(e) = run_once(&style_json, style_dir, &opts, backend, camera) {
            eprintln!("term: {e}");
            std::process::exit(1);
        }
    } else if let Err(e) = run_interactive(&style_json, style_dir, &opts, backend, camera, &symbol_layers) {
        eprintln!("term: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "wasi"))]
fn run_once(
    style_json: &str,
    style_dir: Option<PathBuf>,
    opts: &Options,
    backend: TermBackend,
    camera: Camera,
) -> Result<(), String> {
    let mode = opts.mode;
    let (cols, rows) = opts.size.unwrap_or_else(tty::query_terminal_size);
    let vp = Viewport::new(0, 0, cols, rows, opts.aspect.unwrap_or(0.5));
    let mut renderer = Renderer::new(style_json, camera.view(&vp)).map_err(|e| format!("renderer init: {e:?}"))?;
    renderer.set_text_cells(Some(text_cells(&vp)));
    if backend != TermBackend::Rgba {
        renderer.enable_scene_capture();
    }
    let mut loader = tty::ResourceLoader::new(opts.assets.clone(), style_dir, None);

    let load_start = Instant::now();
    let mut fetched = 0usize;
    for _ in 0..16 {
        let needs = renderer.needs();
        if needs.is_empty() {
            break;
        }
        for res in needs {
            let (bytes, error) = loader.fetch_blocking(&res.url);
            if let Some(err) = error {
                return Err(err);
            }
            fetched += 1;
            renderer.provide(&res.url, bytes.as_deref());
        }
    }
    let load_ms = load_start.elapsed().as_secs_f64() * 1000.0;

    let render_start = Instant::now();
    let (rgba, _animating) = renderer.render_frame_ms(0, None, 0.0).map_err(|e| format!("render: {e:?}"))?;
    let scene = renderer.take_scene();
    let backend = backend.for_frame(scene.as_ref());
    let render_ms = render_start.elapsed().as_secs_f64() * 1000.0;

    let (img_w, img_h) = vp.render_size();
    let conv_start = Instant::now();
    let mut grid = CellGrid::new(cols, rows);
    grid.palette = opts.palette;
    let mut scratch = SceneScratch::default();
    let labels_placed = render_to_grid(
        &rgba,
        scene.as_ref(),
        is_globe(renderer.screen_camera()),
        img_w as usize,
        img_h as usize,
        &mut grid,
        &vp,
        backend,
        mode,
        opts.mono,
        true,
        &mut scratch,
    );
    let mut out = String::with_capacity(usize::from(cols) * usize::from(rows) * 20);
    grid.quantize(opts.ordered);
    write_snapshot(&grid, &mut out);
    let conv_ms = conv_start.elapsed().as_secs_f64() * 1000.0;

    io::stdout().write_all(out.as_bytes()).map_err(|e| format!("stdout: {e}"))?;
    io::stdout().flush().map_err(|e| format!("stdout flush: {e}"))?;

    if opts.stats {
        eprintln!(
            "term --once: {}x{} cells ({}x{} px, aspect={:.2}, backend={}, mode={}, mono={}) | labels={} | resources={} ({:.1}ms) | render={:.1}ms | convert={:.1}ms | bytes={}",
            cols,
            rows,
            img_w,
            img_h,
            vp.cell_aspect,
            backend.label(),
            mode.label(),
            opts.mono,
            labels_placed,
            fetched,
            load_ms,
            render_ms,
            conv_ms,
            out.len(),
        );
    }
    Ok(())
}

#[cfg(not(target_os = "wasi"))]
#[allow(clippy::too_many_arguments)]
fn render_to_grid(
    rgba: &[u8],
    scene: Option<&ml2drender::Scene>,
    globe: bool,
    img_w: usize,
    img_h: usize,
    grid: &mut CellGrid,
    vp: &Viewport,
    backend: TermBackend,
    mode: RenderMode,
    mono: bool,
    labels_on: bool,
    scratch: &mut SceneScratch,
) -> usize {
    match (backend, scene) {
        (TermBackend::Vector, Some(scene)) => {
            render_scene_vectors_with_scratch(
                scene,
                globe.then_some(rgba),
                grid,
                vp.origin_col,
                vp.origin_row,
                vp.cols,
                vp.rows,
                mode,
                mono,
                scratch,
            );
            if labels_on {
                overlay_scene_labels_with_scratch(
                    scene,
                    grid,
                    vp.origin_col,
                    vp.origin_row,
                    vp.cols,
                    vp.rows,
                    mono,
                    scratch,
                )
            } else {
                0
            }
        }
        (TermBackend::Hybrid, Some(scene)) => {
            render_rgba_into_grid(rgba, img_w, img_h, grid, vp.origin_col, vp.origin_row, vp.cols, vp.rows, mode, mono);
            if labels_on {
                overlay_scene_labels_with_scratch(
                    scene,
                    grid,
                    vp.origin_col,
                    vp.origin_row,
                    vp.cols,
                    vp.rows,
                    mono,
                    scratch,
                )
            } else {
                0
            }
        }
        _ => {
            render_rgba_into_grid(rgba, img_w, img_h, grid, vp.origin_col, vp.origin_row, vp.cols, vp.rows, mode, mono);
            0
        }
    }
}

#[cfg(not(target_os = "wasi"))]
struct DragState {
    button: MouseButton,
    start_col: u16,
    start_row: u16,
    prev_px: [f64; 2],
    moved: bool,
    anchor_ll: Option<[f64; 2]>,
    projection: ScreenProjection,
}

#[cfg(not(target_os = "wasi"))]
struct LastClick {
    at: Instant,
    col: u16,
    row: u16,
}

#[cfg(not(target_os = "wasi"))]
fn run_interactive(
    style_json: &str,
    style_dir: Option<PathBuf>,
    opts: &Options,
    mut backend: TermBackend,
    mut camera: Camera,
    symbol_layers: &[SymbolLayerVisibility],
) -> Result<(), String> {
    let _guard = tty::TtyGuard::enter().map_err(|e| format!("tty: {e}"))?;

    let credit_mapterhorn = style_json.contains("https://tiles.mapterhorn.com/");
    let cell_aspect = opts.aspect.or_else(tty::probe_cell_aspect).unwrap_or(0.5);
    let (mut term_cols, mut term_rows) = opts.size.unwrap_or_else(tty::query_terminal_size);
    let mut vp = make_viewport(term_cols, term_rows, cell_aspect);

    let mut renderer = Renderer::new(style_json, camera.view(&vp)).map_err(|e| format!("renderer init: {e:?}"))?;
    renderer.enable_feature_queries();
    renderer.set_text_cells(Some(text_cells(&vp)));
    renderer.set_scene_capture(backend != TermBackend::Rgba);

    let (tx, rx) = mpsc::channel();
    tty::spawn_input_reader(tx.clone());
    let mut loader = tty::ResourceLoader::new(opts.assets.clone(), style_dir, Some(tx));

    // A globe style flattens at high zoom. Keep the requested projection
    // independent of the current frame's effective projection.
    let mut globe = globe_requested(style_json);
    let mut mode = opts.mode;
    let mut mono = opts.mono;
    let mut displayed_backend = backend;
    let mut labels_on = true;
    let mut dirty = true;
    let mut needs_refresh = true;
    let mut animating = false;
    let mut prev_grid = CellGrid::new(term_cols, term_rows);
    let mut cur_grid = CellGrid::new(term_cols, term_rows);
    let mut has_prev = false;
    let mut scene_scratch = SceneScratch::default();
    let mut dirty_scratch = Vec::new();
    let mut ansi_buf = String::new();
    let mut last_feature_index: Option<Box<FeatureIndex>> = None;
    let mut last_screen_cam: Option<ScreenCamera> = renderer.screen_camera();
    let mut inspect_msg: Option<String> = None;
    let mut last_error: Option<String> = None;
    let mut drag: Option<DragState> = None;
    let mut last_click: Option<LastClick> = None;

    let started = Instant::now();
    let mut last_size_check = Instant::now();
    let mut last_render_ms = 0.0;
    let mut last_convert_ms = 0.0;
    let mut last_bytes = 0usize;
    let mut total_bytes = 0usize;
    let mut frame_count = 0u64;

    loop {
        if needs_refresh {
            dispatch_needs(&mut renderer, &mut loader);
            needs_refresh = false;
        }

        if dirty {
            renderer.set_view(camera.view(&vp));
            dispatch_needs(&mut renderer, &mut loader);

            let now_ms = started.elapsed().as_secs_f64() * 1000.0;
            // Whole-cell terminal labels cannot alpha-fade; skip the 250ms symbol fade loop.
            let symbol_fade_ms = if backend == TermBackend::Rgba { 250.0 } else { 0.0 };
            let t0 = Instant::now();
            match renderer.render_frame_ms(0, Some(now_ms), symbol_fade_ms) {
                Ok((rgba, pending_anim)) => {
                    last_render_ms = t0.elapsed().as_secs_f64() * 1000.0;
                    animating = pending_anim;
                    last_feature_index = renderer.take_feature_index();
                    last_screen_cam = renderer.screen_camera();
                    let scene = renderer.take_scene();
                    displayed_backend = backend.for_frame(scene.as_ref());
                    let backend = displayed_backend;

                    let c0 = Instant::now();
                    let (img_w, img_h) = vp.render_size();
                    cur_grid.reset(term_cols, term_rows, opts.palette);
                    let labels_placed = render_to_grid(
                        &rgba,
                        scene.as_ref(),
                        is_globe(last_screen_cam),
                        img_w as usize,
                        img_h as usize,
                        &mut cur_grid,
                        &vp,
                        backend,
                        mode,
                        mono,
                        labels_on,
                        &mut scene_scratch,
                    );
                    if term_rows >= 2 {
                        let mut status = format_status(
                            &camera,
                            last_screen_cam,
                            globe,
                            backend,
                            mode,
                            mono,
                            labels_on,
                            labels_placed,
                            last_render_ms,
                            last_convert_ms,
                            last_bytes,
                            loader.in_flight_count(),
                            inspect_msg.as_deref().or(last_error.as_deref()),
                        );
                        if credit_mapterhorn {
                            status.push_str(" © Mapterhorn");
                        }
                        let (fg, bg) = if mono { (None, None) } else { (Some([235, 235, 235]), Some([30, 34, 42])) };
                        cur_grid.write_status_row(term_rows - 1, &status, fg, bg);
                    }
                    cur_grid.quantize(opts.ordered);
                    write_diff_with_scratch(
                        has_prev.then_some(&prev_grid),
                        &cur_grid,
                        &mut ansi_buf,
                        &mut dirty_scratch,
                        true,
                    );
                    last_convert_ms = c0.elapsed().as_secs_f64() * 1000.0;
                    last_bytes = ansi_buf.len();
                    total_bytes += last_bytes;
                    frame_count += 1;

                    let mut stdout = io::stdout().lock();
                    stdout.write_all(ansi_buf.as_bytes()).map_err(|e| format!("stdout: {e}"))?;
                    stdout.flush().map_err(|e| format!("stdout flush: {e}"))?;
                    std::mem::swap(&mut prev_grid, &mut cur_grid);
                    has_prev = true;
                }
                Err(e) => {
                    last_error = Some(format!("render err: {e:?}"));
                }
            }
            dirty = false;
        }

        // Wait for the next input, arriving resource, animation tick, or resize check.
        let timeout = if animating {
            Duration::from_millis(33)
        } else if loader.in_flight_count() > 0 {
            Duration::from_millis(50)
        } else {
            Duration::from_millis(180)
        };

        let mut batch = Vec::new();
        match rx.recv_timeout(timeout) {
            Ok(ev) => {
                batch.push(ev);
                while let Ok(more) = rx.try_recv() {
                    batch.push(more);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if animating {
                    dirty = true;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        // Check for terminal resize periodically when size is not pinned by --size.
        if opts.size.is_none() && last_size_check.elapsed() >= Duration::from_millis(180) {
            last_size_check = Instant::now();
            let (new_cols, new_rows) = tty::query_terminal_size();
            if (new_cols, new_rows) != (term_cols, term_rows) {
                term_cols = new_cols;
                term_rows = new_rows;
                vp = make_viewport(term_cols, term_rows, cell_aspect);
                renderer.set_text_cells(Some(text_cells(&vp)));
                has_prev = false;
                dirty = true;
            }
        }

        // Coalesce bursty wheel and drag events before mutating camera and redrawing.
        let mut wheel_steps: f64 = 0.0;
        let mut wheel_cell: Option<(u16, u16)> = None;
        let mut pending_drag: Option<(MouseButton, u16, u16)> = None;
        let mut quit = false;

        for ev in batch {
            match ev {
                tty::HostEvent::Resource { url, bytes, error } => {
                    if let Some(err) = error {
                        loader.fail_async(url);
                        last_error = Some(format!("R to retry: {err}"));
                    } else {
                        renderer.provide(&url, bytes.as_deref());
                        loader.complete_async(url, bytes);
                        needs_refresh = true;
                    }
                    dirty = true;
                }
                tty::HostEvent::Input(InputEvent::Key(key)) => {
                    let (rw, rh) = vp.render_size();
                    let pan_step_x = f64::from(rw) * 0.15;
                    let pan_step_y = f64::from(rh) * 0.15;
                    let cam_now = last_screen_cam.unwrap_or_else(|| fallback_screen_camera(&camera, &vp));
                    match key {
                        Key::CtrlC | Key::Esc | Key::Char('q') => {
                            quit = true;
                            break;
                        }
                        Key::Up | Key::Char('w') => {
                            camera.pan_by_px(&vp, cam_now, 0.0, -pan_step_y);
                            dirty = true;
                        }
                        Key::Down | Key::Char('s') => {
                            camera.pan_by_px(&vp, cam_now, 0.0, pan_step_y);
                            dirty = true;
                        }
                        Key::Left | Key::Char('a') => {
                            camera.pan_by_px(&vp, cam_now, -pan_step_x, 0.0);
                            dirty = true;
                        }
                        Key::Right | Key::Char('d') => {
                            camera.pan_by_px(&vp, cam_now, pan_step_x, 0.0);
                            dirty = true;
                        }
                        Key::Char('+') | Key::Char('=') => {
                            let center_px = [f64::from(rw) * 0.5, f64::from(rh) * 0.5];
                            camera.zoom_at_px(&vp, cam_now, center_px, 0.5);
                            dirty = true;
                        }
                        Key::Char('-') | Key::Char('_') => {
                            let center_px = [f64::from(rw) * 0.5, f64::from(rh) * 0.5];
                            camera.zoom_at_px(&vp, cam_now, center_px, -0.5);
                            dirty = true;
                        }
                        Key::Char('[') => {
                            camera.rotate_by(-15.0);
                            dirty = true;
                        }
                        Key::Char(']') => {
                            camera.rotate_by(15.0);
                            dirty = true;
                        }
                        Key::Char('r') => {
                            camera.bearing = 0.0;
                            dirty = true;
                        }
                        Key::Char('b') => {
                            mode = mode.toggle();
                            dirty = true;
                        }
                        Key::Char('R') => {
                            loader.retry_failed();
                            last_error = None;
                            dirty = true;
                        }
                        Key::Char('g') => {
                            globe = !globe;
                            let json = projected_style(style_json, globe)?;
                            renderer.set_style(&json).map_err(|e| format!("projection: {e:?}"))?;
                            if !labels_on {
                                set_labels(&mut renderer, symbol_layers, false);
                            }
                            last_screen_cam = renderer.screen_camera();
                            last_feature_index = None;
                            inspect_msg = None;
                            pending_drag = None;
                            drag = None;
                            last_click = None;
                            dirty = true;
                        }
                        Key::Char('v') => {
                            backend = displayed_backend.next();
                            renderer.set_scene_capture(backend != TermBackend::Rgba);
                            dirty = true;
                        }
                        Key::Char('m') => {
                            mono = !mono;
                            has_prev = false;
                            dirty = true;
                        }
                        Key::Char('l') => {
                            labels_on = !labels_on;
                            set_labels(&mut renderer, symbol_layers, labels_on);
                            dirty = true;
                        }
                        Key::Char(_) => {}
                    }
                }
                tty::HostEvent::Input(InputEvent::Mouse(m)) => match m.kind {
                    MouseKind::WheelUp => {
                        wheel_steps += 1.0;
                        wheel_cell = Some((m.col, m.row));
                    }
                    MouseKind::WheelDown => {
                        wheel_steps -= 1.0;
                        wheel_cell = Some((m.col, m.row));
                    }
                    MouseKind::Down(btn) => {
                        if let Some(px) = vp.cell_center_px(m.col, m.row) {
                            let sc = last_screen_cam.unwrap_or_else(|| fallback_screen_camera(&camera, &vp));
                            drag = Some(DragState {
                                button: btn,
                                start_col: m.col,
                                start_row: m.row,
                                prev_px: px,
                                moved: false,
                                anchor_ll: if btn == MouseButton::Left { sc.unproject(px) } else { None },
                                projection: sc.projection,
                            });
                        }
                    }
                    MouseKind::Drag(btn) => {
                        pending_drag = Some((btn, m.col, m.row));
                    }
                    MouseKind::Up(btn) => {
                        if let Some((dbtn, dc, dr)) = pending_drag.take() {
                            apply_drag(&mut drag, &mut camera, &vp, dbtn, dc, dr, &mut dirty);
                        }
                        if let Some(state) = drag.take()
                            && state.button == btn
                            && btn == MouseButton::Left
                            && !state.moved
                            && m.col.abs_diff(state.start_col) <= 1
                            && m.row.abs_diff(state.start_row) <= 1
                        {
                            let now = Instant::now();
                            let is_double = last_click.as_ref().is_some_and(|prev| {
                                now.duration_since(prev.at) <= Duration::from_millis(350)
                                    && prev.col.abs_diff(m.col) <= 1
                                    && prev.row.abs_diff(m.row) <= 1
                            });
                            if is_double {
                                last_click = None;
                                if let Some(px) = vp.cell_center_px(m.col, m.row) {
                                    let sc = last_screen_cam.unwrap_or_else(|| fallback_screen_camera(&camera, &vp));
                                    camera.zoom_at_px(&vp, sc, px, 1.0);
                                    inspect_msg = None;
                                    dirty = true;
                                }
                            } else {
                                last_click = Some(LastClick { at: now, col: m.col, row: m.row });
                                inspect_msg = inspect_cell(&vp, last_feature_index.as_deref(), m.col, m.row);
                                dirty = true;
                            }
                        }
                    }
                },
            }
        }

        if quit {
            break;
        }

        if let Some((btn, col, row)) = pending_drag {
            apply_drag(&mut drag, &mut camera, &vp, btn, col, row, &mut dirty);
        }

        if wheel_steps != 0.0
            && let Some((col, row)) = wheel_cell
            && let Some(anchor_px) = vp.cell_center_px(col, row)
        {
            // Fractional zoom per wheel notch, capped so fast trackpad bursts stay controlled.
            let delta_z = (wheel_steps * 0.35).clamp(-1.5, 1.5);
            let sc = last_screen_cam.unwrap_or_else(|| fallback_screen_camera(&camera, &vp));
            camera.zoom_at_px(&vp, sc, anchor_px, delta_z);
            dirty = true;
        }
    }

    drop(_guard);
    if frame_count > 0 {
        eprintln!(
            "term session: {} frames, total={} B (avg={} B/frame), last render={:.1}ms, convert={:.1}ms",
            frame_count,
            total_bytes,
            total_bytes / frame_count as usize,
            last_render_ms,
            last_convert_ms,
        );
    }
    Ok(())
}

#[cfg(not(target_os = "wasi"))]
fn make_viewport(cols: u16, rows: u16, cell_aspect: f64) -> Viewport {
    let pane_rows = if rows >= 2 { rows - 1 } else { rows };
    Viewport::new(0, 0, cols, pane_rows, cell_aspect)
}

#[cfg(not(target_os = "wasi"))]
fn text_cells(vp: &Viewport) -> ml2drender::TextCells {
    let (w, h) = vp.render_size();
    ml2drender::TextCells {
        size: [f64::from(w) / f64::from(vp.cols), f64::from(h) / f64::from(vp.rows)],
        measure: Box::new(scene_render::measure_text),
    }
}

#[cfg(not(target_os = "wasi"))]
fn fallback_screen_camera(camera: &Camera, vp: &Viewport) -> ScreenCamera {
    ScreenCamera { view: camera.view(vp), projection: ScreenProjection::Mercator, pitch: 0., roll: 0. }
}

#[cfg(not(target_os = "wasi"))]
fn dispatch_needs(renderer: &mut Renderer, loader: &mut tty::ResourceLoader) {
    // Cached local/previous responses can immediately unlock the next stage (e.g. TileJSON -> tiles).
    for _ in 0..8 {
        let needs = renderer.needs();
        if needs.is_empty() {
            break;
        }
        let mut provided_any = false;
        for res in needs {
            if let Some(cached) = loader.request_async(&res.url) {
                renderer.provide(&res.url, cached.as_deref());
                provided_any = true;
            }
        }
        if !provided_any {
            break;
        }
    }
}

#[cfg(not(target_os = "wasi"))]
fn apply_drag(
    drag: &mut Option<DragState>,
    camera: &mut Camera,
    vp: &Viewport,
    btn: MouseButton,
    col: u16,
    row: u16,
    dirty: &mut bool,
) {
    let Some(state) = drag.as_mut() else { return };
    if state.button != btn {
        return;
    }
    let cur_px = vp.term_cell_center_px(col, row);
    if col != state.start_col || row != state.start_row {
        state.moved = true;
    }
    match btn {
        MouseButton::Left => {
            if let Some(anchor_ll) = state.anchor_ll {
                camera.anchor_point_at_px(vp, state.projection, anchor_ll, cur_px);
                *dirty = true;
            }
        }
        MouseButton::Right => {
            camera.rotate_drag(vp, state.prev_px, cur_px);
            state.prev_px = cur_px;
            *dirty = true;
        }
        MouseButton::Middle => {}
    }
}

#[cfg(not(target_os = "wasi"))]
fn inspect_cell(vp: &Viewport, index: Option<&FeatureIndex>, col: u16, row: u16) -> Option<String> {
    let bounds = vp.cell_bounds_px(col, row)?;
    let index = index?;
    let req = serde_json::json!({ "bounds": bounds }).to_string();
    let json = index.query_json(&req).ok()?;
    let hits: Vec<Value> = serde_json::from_str(&json).ok()?;
    let Some(top) = hits.first() else {
        return Some("no feature".into());
    };
    let layer = top.get("layer").and_then(Value::as_str).unwrap_or("?");
    let mut parts = Vec::new();
    if let Some(props) = top.get("properties").and_then(Value::as_object) {
        for key in ["name", "name:en", "class", "type", "subclass", "ref"] {
            if let Some(v) = props.get(key)
                && !v.is_null()
            {
                let text = v.as_str().map(String::from).unwrap_or_else(|| v.to_string());
                parts.push(format!("{key}={text}"));
                if parts.len() >= 3 {
                    break;
                }
            }
        }
        if parts.is_empty() {
            for (k, v) in props.iter().take(2) {
                let text = v.as_str().map(String::from).unwrap_or_else(|| v.to_string());
                parts.push(format!("{k}={text}"));
            }
        }
    }
    if parts.is_empty() {
        Some(format!("hit({}): {layer}", hits.len()))
    } else {
        Some(format!("hit({}): {layer} [{}]", hits.len(), parts.join(", ")))
    }
}

#[cfg(not(target_os = "wasi"))]
#[allow(clippy::too_many_arguments)]
fn format_status(
    cam: &Camera,
    screen: Option<ScreenCamera>,
    globe: bool,
    backend: TermBackend,
    mode: RenderMode,
    mono: bool,
    labels: bool,
    labels_placed: usize,
    render_ms: f64,
    conv_ms: f64,
    bytes: usize,
    pending: usize,
    extra: Option<&str>,
) -> String {
    let projection = match screen.map(|s| s.projection) {
        Some(ScreenProjection::Globe(_)) => "globe",
        Some(ScreenProjection::Identity) => "identity",
        _ if globe => "globe (flat)",
        _ => "mercator",
    };
    let mut s = format!(
        " {projection} z={:.2} {:.4},{:.4} b={:.0} | {}/{}{} lbl:{}{} | {:.1}+{:.1}ms {}B",
        cam.zoom,
        cam.center[1],
        cam.center[0],
        cam.bearing,
        backend.label(),
        mode.label(),
        if mono { "/mono" } else { "" },
        if labels { "on" } else { "off" },
        if labels && backend != TermBackend::Rgba { format!("({labels_placed})") } else { String::new() },
        render_ms,
        conv_ms,
        bytes,
    );
    if pending > 0 {
        s.push_str(&format!(" load:{pending}"));
    }
    if let Some(msg) = extra {
        s.push_str(" | ");
        s.push_str(msg);
    }
    s
}

#[cfg(all(test, not(target_os = "wasi")))]
#[test]
fn center_and_size_require_exactly_two_values() {
    let parse = |flag: &str, value: &str| parse_args(Path::new("."), &["style.json".into(), flag.into(), value.into()]);
    assert_eq!(parse("--center", "-73.5,40").unwrap().center, Some([-73.5, 40.0]));
    for size in ["80x24", "80X24", "80,24"] {
        assert_eq!(parse("--size", size).unwrap().size, Some((80, 24)));
    }
    for (flag, value) in [
        ("--center", "139"),
        ("--center", "139,35,12"),
        ("--center", "139,35,"),
        ("--size", "80"),
        ("--size", "80x24x2"),
        ("--size", "80X24,"),
    ] {
        assert_eq!(parse(flag, value).err(), Some(format!("invalid {flag}: {value}")));
    }
}

#[cfg(all(test, not(target_os = "wasi")))]
#[test]
fn braille_is_default_for_all_palettes() {
    let parse = |flags: &[&str]| {
        let mut args = vec!["style.json".to_owned()];
        args.extend(flags.iter().map(|s| s.to_string()));
        parse_args(Path::new("."), &args).unwrap()
    };
    for color in ["auto", "truecolor", "256", "16", "mono"] {
        assert_eq!(parse(&["--color", color]).mode, RenderMode::Braille);
    }
    assert_eq!(parse(&["--mode", "smooth"]).mode, RenderMode::Smooth);
}

#[cfg(all(test, not(target_os = "wasi")))]
#[test]
fn globe_start_and_projection_round_trip() {
    let parse = |flags: &[&str]| {
        let mut args = vec!["style.json".to_owned(), "--globe".to_owned()];
        args.extend(flags.iter().map(|s| s.to_string()));
        parse_args(Path::new("."), &args).unwrap()
    };
    assert!(parse(&[]).globe);
    assert_eq!(parse(&[]).zoom, Some(0.0));
    assert_eq!(parse(&["--zoom", "2.5"]).zoom, Some(2.5));
    let json = r#"{"version":8,"sources":{},"layers":[{"id":"bg","type":"background"}]}"#;
    let vp = Viewport::new(0, 0, 110, 50, 0.5);
    let view = Camera::new([135., 35.], 1.5, 12.).view(&vp);
    let mut renderer = Renderer::new(json, view).unwrap();
    for globe in [true, false, true] {
        let style = projected_style(json, globe).unwrap();
        assert_eq!(globe_requested(&style), globe);
        renderer.set_style(&style).unwrap();
        let screen = renderer.screen_camera().unwrap();
        assert_eq!(is_globe(Some(screen)), globe);
        assert_eq!(screen.view.center, view.center);
        assert_eq!(screen.view.zoom, view.zoom);
        assert_eq!(screen.view.bearing, view.bearing);
    }
}

#[cfg(all(test, not(target_os = "wasi")))]
#[test]
fn vector_fallback_tracks_visible_layers() {
    use serde_json::json;
    for (ty, paint) in [("fill", json!({"fill-layer-opacity":0.25})), ("line", json!({"line-dasharray":[2,4]}))] {
        let style = json!({"version":8, "sources":{"s":{"type":"geojson","data":{
            "type":"Polygon","coordinates":[[[-8,-5],[8,-5],[8,5],[-8,5],[-8,-5]]]
        }}}, "layers":[{"id":"test","minzoom":1,"type":ty,"source":"s","paint":paint}]});
        let view = |zoom| Camera::new([0., 0.], zoom, 0.).view(&Viewport::new(0, 0, 60, 20, 0.5));
        let mut r = Renderer::new(&style.to_string(), view(0.)).unwrap();
        r.enable_scene_capture();
        for (zoom, expected) in [(0., TermBackend::Vector), (1., TermBackend::Hybrid), (0., TermBackend::Vector)] {
            r.set_view(view(zoom));
            r.render().unwrap();
            let scene = r.take_scene().unwrap();
            assert_eq!(TermBackend::Vector.for_frame(Some(&scene)), expected);
            assert_eq!(TermBackend::Rgba.for_frame(Some(&scene)), TermBackend::Rgba);
        }
    }
}

#[cfg(all(test, not(target_os = "wasi")))]
#[test]
fn vector_fallback_requires_drawn_pixels() {
    use serde_json::json;
    let view = Camera::new([0., 0.], 1., 0.).view(&Viewport::new(0, 0, 60, 20, 0.5));
    let png = ml2drender::encode_png(&[128, 200, 0, 255].repeat(256 * 256), 256, 256).unwrap();
    let tiled = |ty: &str| json!({"type":ty,"tileSize":256,"tiles":["https://example.org/{z}/{x}/{y}.png"]});
    let polygon = json!({"type":"geojson","data":{"type":"Polygon","coordinates":[[[-8,-5],[8,-5],[8,5],[-8,-5]]]}});
    let point = json!({"type":"geojson","data":{"type":"Point","coordinates":[0,0]}});
    let none = json!(["==", ["get", "missing"], true]);
    let all = json!(true);
    let (vector, hybrid) = (TermBackend::Vector, TermBackend::Hybrid);
    for globe in [false, true] {
        for (ty, source, paint, filter, loaded, expected) in [
            ("raster", tiled("raster"), json!({}), None, true, hybrid),
            ("raster", tiled("raster"), json!({}), None, false, vector),
            ("raster", tiled("raster"), json!({"raster-opacity":0}), None, true, vector),
            (
                "color-relief",
                tiled("raster-dem"),
                json!({"color-relief-color":["interpolate",["linear"],["elevation"],0,"#000",9000,"#fff"]}),
                None,
                true,
                hybrid,
            ),
            (
                "color-relief",
                tiled("raster-dem"),
                json!({"color-relief-color":["interpolate",["linear"],["elevation"],0,"#000",9000,"#fff"]}),
                None,
                false,
                vector,
            ),
            (
                "color-relief",
                tiled("raster-dem"),
                json!({"color-relief-color":["interpolate",["linear"],["elevation"],0,"#000",9000,"#fff"],"color-relief-opacity":0}),
                None,
                true,
                vector,
            ),
            ("hillshade", tiled("raster-dem"), json!({}), None, false, vector),
            ("line", polygon.clone(), json!({"line-dasharray":[2,4]}), Some(&all), true, hybrid),
            ("line", polygon.clone(), json!({"line-dasharray":[2,4]}), Some(&none), true, vector),
            ("line", polygon.clone(), json!({"line-dasharray":[2,4],"line-opacity":0}), Some(&all), true, vector),
            ("fill", polygon.clone(), json!({"fill-layer-opacity":0.25}), Some(&all), true, hybrid),
            ("fill", polygon.clone(), json!({"fill-layer-opacity":0.25}), Some(&none), true, vector),
            ("fill", polygon.clone(), json!({"fill-pattern":"missing"}), Some(&all), true, vector),
            ("heatmap", point.clone(), json!({}), Some(&all), true, hybrid),
            ("heatmap", point.clone(), json!({}), Some(&none), true, vector),
        ] {
            let mut layer = json!({"id":"test","type":ty,"source":"s","paint":paint});
            if let Some(filter) = filter {
                layer["filter"] = filter.clone();
            }
            let style = json!({"version":8,"sources":{"s":source},"layers":[layer]}).to_string();
            let mut r = Renderer::new(&projected_style(&style, globe).unwrap(), view).unwrap();
            r.enable_scene_capture();
            loop {
                let needs = r.needs();
                if needs.is_empty() {
                    break;
                }
                for resource in needs {
                    r.provide(&resource.url, loaded.then_some(png.as_slice()));
                }
            }
            r.render().unwrap();
            let scene = r.take_scene().unwrap();
            assert_eq!(vector.for_frame(Some(&scene)), expected, "globe {globe}, {ty} {paint} {filter:?} {loaded}");
        }
    }
}

#[cfg(all(test, not(target_os = "wasi")))]
#[test]
fn captured_text_stays_out_of_the_frame() {
    use serde_json::json;
    // One solid 10 x 10 glyph for "A" in a glyph range.
    let field = |tag: u8, bytes: &[u8]| {
        let mut out = vec![tag << 3 | 2];
        let mut n = bytes.len();
        while n >= 128 {
            out.push(n as u8 | 128);
            n >>= 7;
        }
        out.push(n as u8);
        out.extend(bytes);
        out
    };
    let mut glyph = vec![1 << 3, 65];
    glyph.extend(field(2, &[255; 16 * 16]));
    glyph.extend([3 << 3, 10, 4 << 3, 10, 5 << 3, 0, 6 << 3, 0, 7 << 3, 12]);
    let stack = [field(1, b"Test"), field(2, b"0-255"), field(3, &glyph)].concat();
    let glyphs = field(1, &stack);

    let render = |text: bool, capture: &[bool]| {
        let mut layers = vec![json!({"id":"bg","type":"background","paint":{"background-color":"#fff"}})];
        if text {
            layers.push(json!({"id":"label","type":"symbol","source":"s",
                "layout":{"text-field":"A","text-font":["Test"],"text-size":32}}));
        }
        let style = json!({"version":8,"glyphs":"https://example.org/{fontstack}/{range}.pbf",
            "sources":{"s":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},"layers":layers});
        let view = Camera::new([0., 0.], 1., 0.).view(&Viewport::new(0, 0, 60, 20, 0.5));
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        let mut last = None;
        for &enabled in capture {
            r.set_scene_capture(enabled);
            for resource in r.needs() {
                r.provide(&resource.url, Some(&glyphs));
            }
            let rgba = r.render().unwrap();
            last = Some((rgba, r.take_scene()));
        }
        last.unwrap()
    };
    let (blank, _) = render(false, &[false]);
    let (with_text, _) = render(true, &[false]);
    assert_ne!(with_text, blank);
    let (captured, scene) = render(true, &[true]);
    assert_eq!(captured, blank);
    let labels = scene.unwrap().items.iter().filter(|i| matches!(i, ml2drender::SceneItem::Label { .. })).count();
    assert_eq!(labels, 1);
    // Switching to the RGBA backend restores the glyphs, and switching back removes them.
    assert_eq!(render(true, &[true, false]).0, with_text);
    assert_eq!(render(true, &[false, true, false, true]).0, blank);
}

#[cfg(all(test, not(target_os = "wasi")))]
#[test]
fn mapterhorn_shades_the_base_before_vector_strokes() {
    let mut style = r##"{"version":8,"sources":{"roads":{"type":"geojson","data":{
        "type":"LineString","coordinates":[[138.6,35.36],[138.85,35.36]]}}},
        "layers":[{"id":"land","type":"background","paint":{"background-color":"#122139"}},
        {"id":"road","type":"line","source":"roads","paint":{"line-color":"#38dc5c","line-width":3}}]}"##
        .to_owned();
    assert!(add_hillshade(&mut style).unwrap());
    assert!(!add_hillshade(&mut style).unwrap());
    let vp = Viewport::new(0, 0, 64, 24, 0.5);
    let view = Camera::new([138.727, 35.36], 9., 0.).view(&vp);
    // A ridge encoded as Terrarium RGB, with a peak every 32 pixels.
    let data: Vec<_> = (0..512 * 512).flat_map(|i: usize| [128, (i % 32).abs_diff(16) as u8 * 12, 0, 255]).collect();
    let webp = ml2drender::encode_webp(&data, 512, 512).unwrap();
    for globe in [false, true] {
        let mut renderer = Renderer::new(&projected_style(&style, globe).unwrap(), view).unwrap();
        renderer.enable_scene_capture();
        let needs = renderer.needs();
        assert!(!needs.is_empty());
        for resource in needs {
            assert!(resource.url.starts_with("https://tiles.mapterhorn.com/9/"));
            renderer.provide(&resource.url, Some(&webp));
        }
        let rgba = renderer.render().unwrap();
        let scene = renderer.take_scene().unwrap();
        assert_eq!(TermBackend::Vector.for_frame(Some(&scene)), TermBackend::Vector);
        let mut grid = CellGrid::new(64, 24);
        scene_render::render_scene_vectors(
            &scene,
            globe.then_some(&rgba),
            &mut grid,
            0,
            0,
            64,
            24,
            RenderMode::Braille,
            false,
        );
        assert!(grid.cells[..64].windows(2).any(|w| w[0].bg != w[1].bg));
        assert!(grid.cells.iter().any(|c| c.fg == Some([56, 220, 92])));
        assert!(grid.cells.iter().all(|c| c.bg != Some([56, 220, 92])));
    }
}

#[cfg(all(test, not(target_os = "wasi")))]
#[test]
fn style_hillshade_takes_precedence_over_mapterhorn() {
    let json = r#"{"version":8,"sources":{"dem":{"type":"raster-dem","tiles":["https://example.org/{z}/{x}/{y}.png"]}},
        "layers":[{"id":"relief","type":"hillshade","source":"dem","paint":{"hillshade-exaggeration":0.3}}]}"#;
    let mut style = json.to_owned();
    assert!(!add_hillshade(&mut style).unwrap());
    assert_eq!(style, json);
    let renderer = Renderer::new(&style, ml2drender::View::tile(0, 0, 0, 512)).unwrap();
    let needs = renderer.needs();
    assert!(!needs.is_empty());
    assert!(needs.iter().all(|r| r.url.starts_with("https://example.org/")));
}

#[cfg(all(test, not(target_os = "wasi")))]
#[test]
fn high_zoom_globe_can_switch_to_mercator_before_zooming_out() {
    let base = r#"{"version":8,"sources":{},"layers":[{"id":"bg","type":"background"}]}"#;
    let json = projected_style(base, true).unwrap();
    let mut renderer = Renderer::new(&json, ml2drender::View::tile(14, 0, 0, 128)).unwrap();
    assert!(!is_globe(renderer.screen_camera()));
    let requested = globe_requested(&json);
    assert!(requested);
    renderer.set_style(&projected_style(&json, !requested).unwrap()).unwrap();
    renderer.set_view(ml2drender::View::tile(0, 0, 0, 128));
    assert!(!is_globe(renderer.screen_camera()));
}

#[cfg(all(test, not(target_os = "wasi")))]
#[test]
fn terrain_snapshot_excludes_later_opaque_fills() {
    let style = serde_json::json!({
        "version":8,
        "sources":{
            "dem":{"type":"raster-dem","tiles":["https://example.org/{z}/{x}/{y}.png"]},
            "area":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[-20.,-20.],[20.,-20.],[20.,20.],[-20.,20.],[-20.,-20.]]]}}
        },
        "layers":[
            {"id":"base","type":"background","paint":{"background-color":"#112233"}},
            {"id":"shade","type":"hillshade","source":"dem"},
            {"id":"above","type":"fill","source":"area","paint":{"fill-color":"#ff0000"}}
        ]
    });
    let mut renderer = Renderer::new(&style.to_string(), ml2drender::View::tile(0, 0, 0, 128)).unwrap();
    renderer.enable_scene_capture();
    for r in renderer.needs() {
        renderer.provide(&r.url, None);
    }
    let rgba = renderer.render().unwrap();
    let scene = renderer.take_scene().unwrap();
    let mid = scene.width * (scene.height / 2) + scene.width / 2;
    let base = scene
        .items
        .iter()
        .find_map(|item| match item {
            ml2drender::SceneItem::Terrain { pixels } => Some(pixels[mid]),
            _ => None,
        })
        .unwrap();
    assert_eq!(base, [17, 34, 51]);
    assert_eq!(&rgba[4 * mid..4 * mid + 4], &[255, 0, 0, 255]);
}

#[cfg(all(test, not(target_os = "wasi")))]
#[test]
#[ignore = "run in release mode with --nocapture"]
fn term_frame_bench() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
    let assets = root.join("fixtures/render/assets");

    let cases: &[(&str, &str, bool, Option<[f64; 2]>, Option<f64>, RenderMode, Palette, usize)] = &[
        (
            "tokyo-braille-tc",
            "examples/terminal/tokyo.json",
            false,
            None,
            None,
            RenderMode::Braille,
            Palette::TrueColor,
            80,
        ),
        (
            "tokyo-smooth-tc",
            "examples/terminal/tokyo.json",
            false,
            None,
            None,
            RenderMode::Smooth,
            Palette::TrueColor,
            80,
        ),
        (
            "tokyo-braille-256",
            "examples/terminal/tokyo.json",
            false,
            None,
            None,
            RenderMode::Braille,
            Palette::Xterm,
            80,
        ),
        (
            "proj-braille-tc",
            "crates/cli/tests/projected/style.json",
            false,
            Some([0., 20.]),
            Some(1.5),
            RenderMode::Braille,
            Palette::TrueColor,
            40,
        ),
        (
            "proj-globe-braille-tc",
            "crates/cli/tests/projected/style.json",
            true,
            Some([0., 20.]),
            Some(1.5),
            RenderMode::Braille,
            Palette::TrueColor,
            30,
        ),
        (
            "proj-globe-smooth-tc",
            "crates/cli/tests/projected/style.json",
            true,
            Some([0., 20.]),
            Some(1.5),
            RenderMode::Smooth,
            Palette::TrueColor,
            30,
        ),
    ];

    let vp = Viewport::new(0, 0, 160, 50, 0.5);
    let (img_w, img_h) = vp.render_size();

    for &(name, rel_path, globe, center_ov, zoom_ov, mode, palette, frames) in cases {
        let style_path = root.join(rel_path);
        let (mut style_json, style_dir) = tty::load_style_source(style_path.to_str().unwrap(), Some(&assets)).unwrap();
        if globe {
            style_json = projected_style(&style_json, true).unwrap();
        }
        let (def_c, def_z, def_b, _) = extract_style_defaults(&style_json).unwrap();
        let base_cam = Camera::new(center_ov.unwrap_or(def_c), zoom_ov.unwrap_or(def_z), def_b);

        let load_all = |r: &mut Renderer, loader: &mut tty::ResourceLoader| {
            for _ in 0..16 {
                let needs = r.needs();
                if needs.is_empty() {
                    break;
                }
                for res in needs {
                    let (bytes, _) = loader.fetch_blocking(&res.url);
                    r.provide(&res.url, bytes.as_deref());
                }
            }
        };

        // Measure core render WITHOUT scene capture (warm frames)
        let mut r_no_scene = Renderer::new(&style_json, base_cam.view(&vp)).unwrap();
        let mut loader = tty::ResourceLoader::new(Some(assets.clone()), style_dir.clone(), None);
        load_all(&mut r_no_scene, &mut loader);
        let _ = r_no_scene.render_frame_ms(0, None, 0.0).unwrap();
        let t0 = Instant::now();
        for f in 0..frames {
            let mut cam = base_cam;
            let step = if f % 2 == 0 { 1.0 } else { -1.0 } * ((f / 2) % 4 + 1) as f64;
            cam.center[0] += step * (0.04 / 2f64.powf(cam.zoom));
            r_no_scene.set_view(cam.view(&vp));
            load_all(&mut r_no_scene, &mut loader);
            let _ = r_no_scene.render_frame_ms(0, None, 0.0).unwrap();
        }
        let rgba_only_ms = t0.elapsed().as_secs_f64() * 1000.0 / frames as f64;

        // Measure full pipeline WITH scene capture (warm frames)
        let mut r = Renderer::new(&style_json, base_cam.view(&vp)).unwrap();
        r.set_text_cells(Some(text_cells(&vp)));
        r.set_scene_capture(true);
        load_all(&mut r, &mut loader);
        let _ = r.render_frame_ms(0, None, 0.0).unwrap();
        let _ = r.take_scene();

        let mut prev_grid = CellGrid::new(160, 50);
        let mut cur_grid = CellGrid::new(160, 50);
        let mut has_prev = false;
        let mut scratch = SceneScratch::default();
        let mut dirty = Vec::new();
        let mut ansi = String::new();

        let mut sum_render = 0.0;
        let mut sum_vec = 0.0;
        let mut sum_lbl = 0.0;
        let mut sum_quant = 0.0;
        let mut sum_diff = 0.0;
        let mut sum_diff_bytes = 0usize;
        let mut full_bytes = 0usize;
        let mut items_last = 0usize;

        for f in 0..frames {
            let mut cam = base_cam;
            let step = if f % 2 == 0 { 1.0 } else { -1.0 } * ((f / 2) % 4 + 1) as f64;
            cam.center[0] += step * (0.04 / 2f64.powf(cam.zoom));
            r.set_view(cam.view(&vp));
            load_all(&mut r, &mut loader);

            let tr = Instant::now();
            let (rgba, _) = r.render_frame_ms(0, None, 0.0).unwrap();
            let scene = r.take_scene().unwrap();
            sum_render += tr.elapsed().as_secs_f64() * 1000.0;
            items_last = scene.items.len();

            cur_grid.reset(160, 50, palette);
            let tv = Instant::now();
            render_scene_vectors_with_scratch(
                &scene,
                is_globe(r.screen_camera()).then_some(rgba.as_slice()),
                &mut cur_grid,
                0,
                0,
                160,
                50,
                mode,
                false,
                &mut scratch,
            );
            sum_vec += tv.elapsed().as_secs_f64() * 1000.0;

            let tl = Instant::now();
            let _ = overlay_scene_labels_with_scratch(&scene, &mut cur_grid, 0, 0, 160, 50, false, &mut scratch);
            sum_lbl += tl.elapsed().as_secs_f64() * 1000.0;

            let tq = Instant::now();
            cur_grid.quantize(false);
            sum_quant += tq.elapsed().as_secs_f64() * 1000.0;

            let td = Instant::now();
            write_diff_with_scratch(has_prev.then_some(&prev_grid), &cur_grid, &mut ansi, &mut dirty, true);
            sum_diff += td.elapsed().as_secs_f64() * 1000.0;
            if has_prev {
                sum_diff_bytes += ansi.len();
            } else {
                full_bytes = ansi.len();
            }

            std::mem::swap(&mut prev_grid, &mut cur_grid);
            has_prev = true;
        }
        let n = frames as f64;
        let avg_diff_bytes = sum_diff_bytes / (frames - 1).max(1);
        eprintln!(
            "{name:22} ({img_w}x{img_h}) | items={items_last:4} | rgba_only={rgba_only_ms:5.2}ms core+scene={:5.2}ms | vec={:4.2}ms lbl={:4.2}ms q={:4.2}ms diff={:4.2}ms | full={full_bytes:6}B pan_diff={avg_diff_bytes:6}B",
            sum_render / n,
            sum_vec / n,
            sum_lbl / n,
            sum_quant / n,
            sum_diff / n,
        );
    }
}

#[cfg(all(test, not(target_os = "wasi")))]
mod cell_tests {
    use super::*;
    use ml2drender::{CellText, SceneItem};
    use serde_json::json;

    struct Shown {
        cell: [usize; 2],
        text: CellText,
        grid: CellGrid,
    }

    /// Point features as (name, longitude, latitude).
    fn points(items: &[(&str, f64, f64)]) -> Value {
        let features: Vec<_> = items
            .iter()
            .map(|(name, x, y)| {
                json!({"type":"Feature","properties":{"name":name},
                       "geometry":{"type":"Point","coordinates":[x, y]}})
            })
            .collect();
        json!({"type":"FeatureCollection","features":features})
    }

    fn style(data: Value, layout: Value) -> Value {
        let mut all = json!({"text-field":["get","name"]});
        all.as_object_mut().unwrap().extend(layout.as_object().unwrap().clone());
        json!({"version":8,"glyphs":"https://example.org/{fontstack}/{range}.pbf",
               "sources":{"s":{"type":"geojson","data":data}},
               "layers":[{"id":"label","type":"symbol","source":"s","layout":all}]})
    }

    fn renderer(style: &Value, vp: &Viewport, zoom: f64) -> Renderer {
        let mut r = Renderer::new(&style.to_string(), Camera::new([0., 0.], zoom, 0.).view(vp)).unwrap();
        r.enable_feature_queries();
        r.set_text_cells(Some(text_cells(vp)));
        r.enable_scene_capture();
        r
    }

    /// Draws, and checks that every cell of a label and no other cell picks its feature.
    fn draw(r: &mut Renderer, vp: &Viewport) -> Vec<Shown> {
        assert!(r.needs().is_empty(), "cell labels need no glyphs");
        r.render().unwrap();
        let index = r.take_feature_index().unwrap();
        let scene = r.take_scene().unwrap();
        let mut grid = CellGrid::new(vp.cols, vp.rows);
        let count = scene_render::overlay_scene_labels(&scene, &mut grid, 0, 0, vp.cols, vp.rows, false);
        let shown: Vec<_> = scene
            .items
            .iter()
            .filter_map(|item| match item {
                SceneItem::CellLabel { cell, text, .. } => {
                    Some(Shown { cell: *cell, text: (**text).clone(), grid: grid.clone() })
                }
                _ => None,
            })
            .collect();
        assert_eq!(count, shown.len(), "the terminal rejects nothing that core placed");
        for row in 0..vp.rows {
            for col in 0..vp.cols {
                let at = |s: &&Shown, pad: usize| {
                    let ([c, r], w, h) = (s.cell, s.text.width, s.text.lines.len());
                    (c.saturating_sub(pad)..c + w + pad).contains(&usize::from(col))
                        && (r..r + h).contains(&usize::from(row))
                };
                let owners: Vec<_> = shown.iter().filter(|s| at(s, 0)).collect();
                assert!(owners.len() <= 1, "labels overlap at {col},{row}");
                if !owners.is_empty() {
                    assert_eq!(shown.iter().filter(|s| at(s, 1)).count(), 1, "no gap beside {col},{row}");
                }
                let bounds = vp.cell_bounds_px(col, row).unwrap();
                let hits: Vec<Value> =
                    serde_json::from_str(&index.query_json(&json!({"bounds":bounds}).to_string()).unwrap()).unwrap();
                let names: Vec<_> = hits.iter().map(|h| h["properties"]["name"].as_str().unwrap()).collect();
                let expected: Vec<String> = owners
                    .iter()
                    .map(|s| s.text.lines.iter().map(|l| l.0.replace(' ', "")).collect::<String>())
                    .collect();
                let names: Vec<_> = names.iter().map(|n| n.replace([' ', '\n', '\u{200b}'], "")).collect();
                assert_eq!(names, expected, "picking at {col},{row}");
            }
        }
        shown
    }

    fn lines(s: &Shown) -> Vec<&str> {
        s.text.lines.iter().map(|l| l.0.as_str()).collect()
    }

    #[test]
    fn wraps_with_the_shared_line_breaker() {
        let vp = Viewport::new(0, 0, 60, 20, 0.5);
        for (text, width, expected) in [
            ("Shinjuku Gyoen National Garden", 10., vec!["Shinjuku Gyoen", "National Garden"]),
            ("北海道札幌市中央", 5., vec!["北海道札", "幌市中央"]),
            ("北海道\u{200b}札幌市中央", 5., vec!["北海道", "札幌市中央"]),
            ("東京\n駅", 10., vec!["東京", "駅"]),
            ("🇯🇵か\u{3099}👨‍👩‍👧", 1., vec!["🇯🇵", "か\u{3099}", "👨‍👩‍👧"]),
        ] {
            let s = style(points(&[(text, 0., 0.)]), json!({"text-max-width":width}));
            let mut r = renderer(&s, &vp, 1.);
            assert!(r.needs().is_empty());
            r.render().unwrap();
            let scene = r.take_scene().unwrap();
            let SceneItem::CellLabel { text, .. } = &scene.items[0] else { panic!("no label") };
            assert_eq!(text.lines.iter().map(|l| l.0.as_str()).collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn a_rejected_label_leaves_room_for_another_candidate() {
        let vp = Viewport::new(0, 0, 60, 20, 0.5);
        // The wide label comes last and loses to its neighbors.
        let data = points(&[("A", -4., 0.), ("B", 4., 0.), ("LongLabel", 0., 0.)]);
        let shown = draw(&mut renderer(&style(data.clone(), json!({})), &vp, 1.), &vp);
        assert_eq!(shown.iter().map(lines).collect::<Vec<_>>(), [["A"], ["B"]]);
        // With other anchors it fits above or below them.
        let layout = json!({"text-variable-anchor":["center","top","bottom"],"text-radial-offset":1});
        let shown = draw(&mut renderer(&style(data, layout), &vp, 1.), &vp);
        assert_eq!(shown.len(), 3);
        assert_ne!(shown[2].cell[1], shown[0].cell[1]);
    }

    #[test]
    fn aligns_lines_to_the_placed_anchor() {
        let vp = Viewport::new(0, 0, 60, 20, 0.5);
        for (anchor, column) in [("left", 0), ("center", 2), ("right", 4)] {
            let layout = json!({"text-variable-anchor":[anchor],"text-justify":"auto"});
            let shown = draw(&mut renderer(&style(points(&[("abcdef\nxy", 0., 0.)]), layout), &vp, 1.), &vp);
            let Shown { cell: [col, row], grid, .. } = &shown[0];
            assert_eq!(grid.get((col + column) as u16, (row + 1) as u16).ch, 'x', "{anchor}");
        }
    }

    #[test]
    fn dense_labels_never_overlap_and_pick_their_own_cells() {
        // A fixed linear congruential sequence keeps failures reproducible.
        let mut seed = 7u64;
        let mut next = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        let words = ["Tokyo", "東京駅", "Central Park", "🚉大手町", "x", "札幌市\u{200b}中央区役所前"];
        for case in 0..24 {
            let names: Vec<String> =
                (0..40).map(|i| format!("{}{case}-{i}", words[next(words.len() as u64) as usize])).collect();
            let items: Vec<_> =
                names.iter().map(|n| (n.as_str(), next(400) as f64 / 10. - 15., next(240) as f64 / 10. - 9.)).collect();
            let layout = match case % 3 {
                0 => json!({}),
                1 => json!({"text-variable-anchor":["left","right","top","bottom"],"text-radial-offset":0.6}),
                _ => json!({"text-anchor":"bottom-left","text-max-width":3,"text-offset":[0.3,-0.4]}),
            };
            let aspect = [0.5, 0.45, 0.6][case % 3];
            let vp = Viewport::new(0, 0, 61 + case as u16, 23, aspect);
            let mut s = style(points(&items), layout);
            if case % 4 == 3 {
                s["projection"] = json!({"type":"globe"});
            }
            let zoom = 0.7 + case as f64 * 0.09;
            let mut r = renderer(&s, &vp, zoom);
            r.set_view(Camera::new([5., 3.], zoom, case as f64 * 17.).view(&vp));
            assert!(draw(&mut r, &vp).len() > 3);
        }
    }

    #[test]
    fn line_and_polygon_labels_use_cells() {
        let vp = Viewport::new(0, 0, 60, 20, 0.5);
        let line = json!({"type":"Feature","properties":{"name":"Main Street"},
            "geometry":{"type":"LineString","coordinates":[[-60,-20],[0,0],[60,20]]}});
        let area = json!({"type":"Feature","properties":{"name":"Park"},
            "geometry":{"type":"Polygon","coordinates":[[[-20,-20],[20,-20],[20,20],[-20,20],[-20,-20]]]}});
        for (data, placement, text) in
            [(&line, "line", "Main Street"), (&line, "line-center", "Main Street"), (&area, "point", "Park")]
        {
            let s = style(data.clone(), json!({"symbol-placement":placement}));
            let shown = draw(&mut renderer(&s, &vp, 1.), &vp);
            assert!(!shown.is_empty(), "{placement}");
            assert!(shown.iter().all(|s| lines(s) == [text]), "{placement}");
        }
    }

    #[test]
    fn changing_cells_or_capture_rebuilds_labels() {
        let s = style(points(&[("北海道札幌市中央", 0., 0.)]), json!({"text-max-width":4}));
        let vp = Viewport::new(0, 0, 60, 20, 0.5);
        let mut r = renderer(&s, &vp, 1.);
        let narrow = draw(&mut r, &vp).remove(0);
        // Cells as wide as they are tall fit half as many columns in an em.
        let square = Viewport::new(0, 0, 60, 20, 1.);
        r.set_view(Camera::new([0., 0.], 1., 0.).view(&square));
        r.set_text_cells(Some(text_cells(&square)));
        let wide = draw(&mut r, &square).remove(0);
        assert!(wide.text.lines.len() > narrow.text.lines.len());
        let fresh = draw(&mut renderer(&s, &square, 1.), &square).remove(0);
        assert_eq!((wide.cell, &wide.text), (fresh.cell, &fresh.text));
        // Without capture the same renderer goes back to glyphs.
        r.set_scene_capture(false);
        assert!(!r.needs().is_empty());
    }

    #[cfg(not(target_os = "wasi"))]
    #[test]
    fn parse_args_rejects_non_finite_and_non_positive_values() {
        let root = Path::new(".");
        let parse = |extra: &[&str]| {
            let mut args = vec!["style.json".to_string()];
            args.extend(extra.iter().map(|s| (*s).to_string()));
            parse_args(root, &args)
        };
        assert!(parse(&["--center", "NaN,0"]).is_err());
        assert!(parse(&["--center", "0,inf"]).is_err());
        assert!(parse(&["--zoom", "NaN"]).is_err());
        assert!(parse(&["--zoom", "-inf"]).is_err());
        assert!(parse(&["--bearing", "inf"]).is_err());
        assert!(parse(&["--aspect", "0"]).is_err());
        assert!(parse(&["--aspect", "-0.5"]).is_err());
        assert!(parse(&["--aspect", "NaN"]).is_err());
        assert!(parse(&["--aspect", "inf"]).is_err());
        assert!(parse(&["--center", "139.7,35.6", "--zoom", "10", "--bearing", "15", "--aspect", "0.5"]).is_ok());
    }
}
