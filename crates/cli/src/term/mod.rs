//! Interactive terminal map prototype (RGBA -> Braille / ASCII) over `ml2drender::Renderer`.
//!
//! Host owns terminal I/O, input coalescing, resource loading, and progressive redraws via
//! `Renderer::render_frame_ms`. Core stays untouched.

#[cfg(not(target_os = "wasi"))]
mod braille;
#[cfg(not(target_os = "wasi"))]
mod camera;
#[cfg(not(target_os = "wasi"))]
mod input;
#[cfg(not(target_os = "wasi"))]
mod tty;

#[cfg(not(target_os = "wasi"))]
use braille::{CellGrid, RenderMode, render_rgba_into_grid, write_diff, write_snapshot};
#[cfg(not(target_os = "wasi"))]
use camera::{Camera, Viewport};
#[cfg(not(target_os = "wasi"))]
use input::{InputEvent, Key, MouseButton, MouseKind};
#[cfg(not(target_os = "wasi"))]
use ml2drender::{FeatureIndex, Renderer, ScreenCamera, ScreenProjection};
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
struct Options {
    style: String,
    center: Option<[f64; 2]>,
    zoom: Option<f64>,
    bearing: Option<f64>,
    size: Option<(u16, u16)>,
    aspect: Option<f64>,
    mode: RenderMode,
    mono: bool,
    once: bool,
    stats: bool,
    assets: Option<PathBuf>,
}

#[cfg(not(target_os = "wasi"))]
fn usage() -> &'static str {
    "usage: ml2drender term <style.json|url> [options]\n\
     options:\n  \
       --center <lng,lat>     initial center\n  \
       --zoom <z>             initial zoom\n  \
       --bearing <deg>        initial bearing in degrees\n  \
       --size <cols>x<rows>   override terminal size (e.g. 120x40)\n  \
       --aspect <w/h>         cell width/height ratio (default: probe or 0.5)\n  \
       --mode <braille|ascii> initial render mode (default: braille)\n  \
       --mono                 monochrome output without ANSI colors\n  \
       --once                 render one frame to stdout and exit\n  \
       --stats                print timing/byte stats on stderr in --once mode\n  \
       --assets <dir>         directory for local:// resources (default: fixtures/render/assets)\n\
     controls:\n  \
       wheel / +/-            zoom (wheel anchors at cursor)\n  \
       left drag / arrows / wasd  pan\n  \
       right drag / [ ]       rotate around center (r resets bearing)\n  \
       click / double-click   inspect feature / zoom in at cursor\n  \
       b / l / m / q          toggle Braille, labels, monochrome, quit"
}

#[cfg(not(target_os = "wasi"))]
fn parse_args(root: &Path, args: &[String]) -> Result<Options, String> {
    let mut style: Option<String> = None;
    let mut center = None;
    let mut zoom = None;
    let mut bearing = None;
    let mut size = None;
    let mut aspect = None;
    let mut mode = RenderMode::Braille;
    let mut mono = false;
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
                let mut parts = v.split(',');
                let lng: f64 =
                    parts.next().and_then(|s| s.parse().ok()).ok_or_else(|| format!("invalid --center: {v}"))?;
                let lat: f64 =
                    parts.next().and_then(|s| s.parse().ok()).ok_or_else(|| format!("invalid --center: {v}"))?;
                center = Some([lng, lat]);
            }
            "--zoom" => {
                let v = next(&mut i, "--zoom")?;
                zoom = Some(v.parse().map_err(|_| format!("invalid --zoom: {v}"))?);
            }
            "--bearing" => {
                let v = next(&mut i, "--bearing")?;
                bearing = Some(v.parse().map_err(|_| format!("invalid --bearing: {v}"))?);
            }
            "--size" => {
                let v = next(&mut i, "--size")?;
                let mut parts = v.split(['x', 'X', ',']);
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
                aspect = Some(v.parse().map_err(|_| format!("invalid --aspect: {v}"))?);
            }
            "--mode" => {
                let v = next(&mut i, "--mode")?;
                mode = match v {
                    "braille" => RenderMode::Braille,
                    "ascii" => RenderMode::Ascii,
                    _ => return Err(format!("invalid --mode: {v} (expected braille or ascii)")),
                };
            }
            "--mono" => mono = true,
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
    Ok(Options { style, center, zoom, bearing, size, aspect, mode, mono, once, stats, assets })
}

#[cfg(not(target_os = "wasi"))]
struct SymbolLayerVisibility {
    id: String,
    original: Value,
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
            if layer.get("type").and_then(Value::as_str) == Some("symbol")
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
    let (style_json, style_dir) = match tty::load_style_source(&opts.style, opts.assets.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("term: {e}");
            std::process::exit(1);
        }
    };
    let (def_center, def_zoom, def_bearing, symbol_layers) = match extract_style_defaults(&style_json) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("term: {e}");
            std::process::exit(1);
        }
    };
    let camera = Camera::new(
        opts.center.unwrap_or(def_center),
        opts.zoom.unwrap_or(def_zoom),
        opts.bearing.unwrap_or(def_bearing),
    );
    if opts.once {
        if let Err(e) = run_once(&style_json, style_dir, &opts, camera) {
            eprintln!("term: {e}");
            std::process::exit(1);
        }
    } else if let Err(e) = run_interactive(&style_json, style_dir, &opts, camera, &symbol_layers) {
        eprintln!("term: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "wasi"))]
fn run_once(style_json: &str, style_dir: Option<PathBuf>, opts: &Options, camera: Camera) -> Result<(), String> {
    let (cols, rows) = opts.size.unwrap_or_else(tty::query_terminal_size);
    let vp = Viewport::new(0, 0, cols, rows, opts.aspect.unwrap_or(0.5));
    let mut renderer = Renderer::new(style_json, camera.view(&vp)).map_err(|e| format!("renderer init: {e:?}"))?;
    let mut loader = tty::ResourceLoader::new(opts.assets.clone(), style_dir, None);

    let load_start = Instant::now();
    let mut fetched = 0usize;
    for _ in 0..16 {
        let needs = renderer.needs();
        if needs.is_empty() {
            break;
        }
        for res in needs {
            let (bytes, _err) = loader.fetch_blocking(&res.url);
            fetched += 1;
            renderer.provide(&res.url, bytes.as_deref());
        }
    }
    let load_ms = load_start.elapsed().as_secs_f64() * 1000.0;

    let render_start = Instant::now();
    let (rgba, _animating) = renderer.render_frame_ms(0, None, 0.0).map_err(|e| format!("render: {e:?}"))?;
    let render_ms = render_start.elapsed().as_secs_f64() * 1000.0;

    let (img_w, img_h) = vp.render_size();
    let conv_start = Instant::now();
    let mut grid = CellGrid::new(cols, rows);
    render_rgba_into_grid(&rgba, img_w as usize, img_h as usize, &mut grid, 0, 0, cols, rows, opts.mode, opts.mono);
    let mut out = String::with_capacity(usize::from(cols) * usize::from(rows) * 20);
    write_snapshot(&grid, &mut out);
    let conv_ms = conv_start.elapsed().as_secs_f64() * 1000.0;

    io::stdout().write_all(out.as_bytes()).map_err(|e| format!("stdout: {e}"))?;
    io::stdout().flush().map_err(|e| format!("stdout flush: {e}"))?;

    if opts.stats {
        eprintln!(
            "term --once: {}x{} cells ({}x{} px, aspect={:.2}, mode={}, mono={}) | resources={} ({:.1}ms) | render={:.1}ms | convert={:.1}ms | bytes={}",
            cols,
            rows,
            img_w,
            img_h,
            vp.cell_aspect,
            opts.mode.label(),
            opts.mono,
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
    mut camera: Camera,
    symbol_layers: &[SymbolLayerVisibility],
) -> Result<(), String> {
    let _guard = tty::TtyGuard::enter().map_err(|e| format!("tty: {e}"))?;

    let cell_aspect = opts.aspect.or_else(tty::probe_cell_aspect).unwrap_or(0.5);
    let (mut term_cols, mut term_rows) = opts.size.unwrap_or_else(tty::query_terminal_size);
    let mut vp = make_viewport(term_cols, term_rows, cell_aspect);

    let mut renderer = Renderer::new(style_json, camera.view(&vp)).map_err(|e| format!("renderer init: {e:?}"))?;
    renderer.enable_feature_queries();

    let (tx, rx) = mpsc::channel();
    tty::spawn_input_reader(tx.clone());
    let mut loader = tty::ResourceLoader::new(opts.assets.clone(), style_dir, Some(tx));

    let mut mode = opts.mode;
    let mut mono = opts.mono;
    let mut labels_on = true;
    let mut dirty = true;
    let mut needs_refresh = true;
    let mut animating = false;
    let mut prev_grid: Option<CellGrid> = None;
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
            let t0 = Instant::now();
            match renderer.render_frame_ms(0, Some(now_ms), 250.0) {
                Ok((rgba, pending_anim)) => {
                    last_render_ms = t0.elapsed().as_secs_f64() * 1000.0;
                    animating = pending_anim;
                    last_feature_index = renderer.take_feature_index();
                    last_screen_cam = renderer.screen_camera();

                    let c0 = Instant::now();
                    let (img_w, img_h) = vp.render_size();
                    let mut grid = CellGrid::new(term_cols, term_rows);
                    render_rgba_into_grid(
                        &rgba,
                        img_w as usize,
                        img_h as usize,
                        &mut grid,
                        vp.origin_col,
                        vp.origin_row,
                        vp.cols,
                        vp.rows,
                        mode,
                        mono,
                    );
                    if term_rows >= 2 {
                        let status = format_status(
                            &camera,
                            mode,
                            mono,
                            labels_on,
                            last_render_ms,
                            last_convert_ms,
                            last_bytes,
                            loader.in_flight_count(),
                            inspect_msg.as_deref().or(last_error.as_deref()),
                        );
                        let (fg, bg) = if mono { (None, None) } else { (Some([235, 235, 235]), Some([30, 34, 42])) };
                        grid.write_status_row(term_rows - 1, &status, fg, bg);
                    }
                    write_diff(prev_grid.as_ref(), &grid, &mut ansi_buf, true);
                    last_convert_ms = c0.elapsed().as_secs_f64() * 1000.0;
                    last_bytes = ansi_buf.len();
                    total_bytes += last_bytes;
                    frame_count += 1;

                    let mut stdout = io::stdout().lock();
                    stdout.write_all(ansi_buf.as_bytes()).map_err(|e| format!("stdout: {e}"))?;
                    stdout.flush().map_err(|e| format!("stdout flush: {e}"))?;
                    prev_grid = Some(grid);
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
                prev_grid = None;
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
                        last_error = Some(err);
                    }
                    loader.complete_async(&url, bytes.clone());
                    renderer.provide(&url, bytes.as_deref());
                    needs_refresh = true;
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
                        Key::Char('m') => {
                            mono = !mono;
                            prev_grid = None;
                            dirty = true;
                        }
                        Key::Char('l') => {
                            labels_on = !labels_on;
                            for sym in symbol_layers {
                                let val = if labels_on { sym.original.clone() } else { Value::String("none".into()) };
                                let _ = renderer.set_layout_property(&sym.id, "visibility", val);
                            }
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
fn fallback_screen_camera(camera: &Camera, vp: &Viewport) -> ScreenCamera {
    ScreenCamera { view: camera.view(vp), projection: ScreenProjection::Mercator }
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
    mode: RenderMode,
    mono: bool,
    labels: bool,
    render_ms: f64,
    conv_ms: f64,
    bytes: usize,
    pending: usize,
    extra: Option<&str>,
) -> String {
    let mut s = format!(
        " z={:.2} {:.4},{:.4} b={:.0} | {}{} lbl:{} | {:.1}+{:.1}ms {}B",
        cam.zoom,
        cam.center[1],
        cam.center[0],
        cam.bearing,
        mode.label(),
        if mono { "/mono" } else { "" },
        if labels { "on" } else { "off" },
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
