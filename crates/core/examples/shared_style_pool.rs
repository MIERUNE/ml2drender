//! Native worker-pool benchmark for `docs/issues/shared-compiled-styles.md`.
//!
//! Compares three worker-pool strategies across 1, 2, 4, and 8 worker threads on a skewed mix of
//! Bright-v9 style variants rendering 512px Berlin XYZ tiles:
//!
//! - `shared`: one `Arc<CompiledStyle>` per style shared across the process; any idle worker pulls
//!   the next request from a shared queue and draws with `IsolatedRenderer::from_style`.
//! - `per-worker`: each worker compiles and caches its own `CompiledStyle` map on demand while
//!   pulling from the shared queue.
//! - `routed`: requests are pinned to `worker = style_id % workers` so each style is compiled once
//!   on its owning worker, exposing head-of-line queuing under skewed popularity.
//!
//! Timing runs keep the counting allocator disabled (a read-only `AtomicBool` fast path with zero
//! cross-core cache-line bouncing), followed by a dedicated memory pass that records peak pool heap
//! delta and retained heap at a worker barrier before caches are dropped.

use ml2d_render::{CompiledStyle, IsolatedRenderer, View};
use serde_json::Value as J;
use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Barrier, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

struct CountingAlloc;

static COUNTING: AtomicBool = AtomicBool::new(false);
static LIVE: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.load(Relaxed) {
            let now = LIVE.fetch_add(layout.size() as isize, Relaxed) + layout.size() as isize;
            if now > 0 {
                PEAK.fetch_max(now as usize, Relaxed);
            }
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if COUNTING.load(Relaxed) {
            LIVE.fetch_sub(layout.size() as isize, Relaxed);
        }
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING.load(Relaxed) {
            let diff = new_size as isize - layout.size() as isize;
            let now = LIVE.fetch_add(diff, Relaxed) + diff;
            if now > 0 {
                PEAK.fetch_max(now as usize, Relaxed);
            }
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

fn start_counting() {
    LIVE.store(0, Relaxed);
    PEAK.store(0, Relaxed);
    COUNTING.store(true, Relaxed);
}

fn live_bytes() -> usize {
    LIVE.load(Relaxed).max(0) as usize
}

fn stop_counting() -> (usize, usize) {
    COUNTING.store(false, Relaxed);
    (PEAK.load(Relaxed), live_bytes())
}

#[derive(Clone, Copy)]
struct Request {
    style_id: usize,
    z: u8,
    x: u32,
    y: u32,
}

fn load_assets(assets: &Path) -> Arc<HashMap<String, Vec<u8>>> {
    let mut map = HashMap::new();
    let mut visit = |prefix: &str, dir: &Path| {
        fn walk(base: &Path, dir: &Path, prefix: &str, out: &mut HashMap<String, Vec<u8>>) {
            let Ok(entries) = fs::read_dir(dir) else { return };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(base, &path, prefix, out);
                } else if let Ok(bytes) = fs::read(&path) {
                    let rel = path.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
                    out.insert(format!("local://{prefix}{rel}"), bytes);
                }
            }
        }
        walk(dir, dir, prefix, &mut map);
    };
    visit("tiles/", &assets.join("tiles"));
    visit("glyphs/", &assets.join("glyphs"));
    visit("sprites/", &assets.join("sprites"));
    Arc::new(map)
}

fn build_styles(assets: &Path, count: usize) -> Vec<String> {
    let base_text = fs::read_to_string(assets.join("styles/bright-v9.json")).expect("bright-v9.json");
    let mut base: J = serde_json::from_str(&base_text).unwrap();
    base["sources"]["maplibre"] = serde_json::json!({
        "type": "vector",
        "tiles": ["local://tiles/{z}-{x}-{y}.mvt"],
        "maxzoom": 14
    });
    base["sprite"] = serde_json::json!("local://sprites/bright-v9");
    base["glyphs"] = serde_json::json!("local://glyphs/{fontstack}/{range}.pbf");
    (0..count)
        .map(|i| {
            let mut s = base.clone();
            let tint = format!(
                "#{:02x}{:02x}{:02x}",
                0xc0 + ((i as u8 * 7) % 60),
                0xc0 + ((i as u8 * 13) % 60),
                0xc0 + ((i as u8 * 19) % 60),
            );
            if let Some(layers) = s["layers"].as_array_mut() {
                for layer in layers {
                    if layer["type"] == "background" {
                        layer["paint"]["background-color"] = serde_json::json!(tint);
                    }
                }
            }
            s.to_string()
        })
        .collect()
}

/// Deterministic skewed request stream (style 0 ~40%, style 1 ~15%, style 2 ~10%, style 3 ~5%,
/// remaining styles share 30% with every style guaranteed to appear).
fn build_requests(total: usize, style_count: usize) -> Vec<Request> {
    let tiles: &[(u8, u32, u32)] = &[
        (14, 8802, 5374),
        (14, 8802, 5375),
        (14, 8803, 5374),
        (14, 8803, 5375),
        (15, 17604, 10748),
        (15, 17605, 10748),
        (15, 17604, 10749),
        (15, 17605, 10749),
    ];
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next_u64 = || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x2545_f491_4f6c_1dd1)
    };
    let tail_styles = style_count.saturating_sub(4).max(1);
    let mut tail_cursor = 0usize;
    (0..total)
        .map(|i| {
            let r = (next_u64() % 1000) as usize;
            let style_id = if r < 400 {
                0
            } else if r < 550 {
                1 % style_count
            } else if r < 650 {
                2 % style_count
            } else if r < 700 {
                3 % style_count
            } else {
                let s = 4 + (tail_cursor % tail_styles);
                tail_cursor += 1;
                s % style_count
            };
            let (z, x, y) = tiles[i % tiles.len()];
            Request { style_id, z, x, y }
        })
        .collect()
}

fn render_one(r: &mut IsolatedRenderer, req: Request, assets: &HashMap<String, Vec<u8>>) -> u64 {
    r.set_view(View::tile(req.z, req.x, req.y, 512));
    loop {
        let needs = r.needs();
        if needs.is_empty() {
            break;
        }
        for res in needs {
            let bytes = assets.get(&res.url).map(Vec::as_slice);
            r.provide(&res.url, bytes);
        }
    }
    let rgba = r.render_retaining(0).expect("render tile");
    rgba.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

#[derive(Clone, Copy)]
enum Mode {
    Shared,
    PerWorker,
    Routed,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Mode::Shared => "shared",
            Mode::PerWorker => "per-worker",
            Mode::Routed => "routed",
        }
    }
}

#[derive(Clone)]
struct RunMetrics {
    total_ms: f64,
    tiles_per_sec_per_core: f64,
    first_image_ms: f64,
    svc_p50_ms: f64,
    svc_p99_ms: f64,
    peak_mib: f64,
    retained_mib: f64,
    compiles: usize,
    checksum: u64,
}

fn run_batch(
    mode: Mode,
    workers: usize,
    styles_json: &[String],
    requests: &[Request],
    assets: &Arc<HashMap<String, Vec<u8>>>,
    measure_mem: bool,
) -> RunMetrics {
    let styles_json = Arc::new(styles_json.to_vec());
    let compiles = Arc::new(AtomicUsize::new(0));
    let retained_bytes = Arc::new(AtomicUsize::new(0));
    let results: Arc<Mutex<Vec<(usize, f64, f64, u64)>>> = Arc::new(Mutex::new(Vec::with_capacity(requests.len())));
    let barrier = Arc::new(Barrier::new(workers));

    if measure_mem {
        start_counting();
    }
    let start = Instant::now();

    match mode {
        Mode::Shared => {
            let compiled: Arc<Vec<OnceLock<Arc<CompiledStyle>>>> =
                Arc::new((0..styles_json.len()).map(|_| OnceLock::new()).collect());
            let queue: Arc<Mutex<VecDeque<(usize, Request)>>> =
                Arc::new(Mutex::new(requests.iter().copied().enumerate().collect()));
            thread::scope(|s| {
                for tid in 0..workers {
                    let compiled = Arc::clone(&compiled);
                    let compiles = Arc::clone(&compiles);
                    let styles_json = Arc::clone(&styles_json);
                    let queue = Arc::clone(&queue);
                    let results = Arc::clone(&results);
                    let assets = Arc::clone(assets);
                    let barrier = Arc::clone(&barrier);
                    let retained_bytes = Arc::clone(&retained_bytes);
                    s.spawn(move || {
                        loop {
                            let item = queue.lock().unwrap().pop_front();
                            let Some((idx, req)) = item else { break };
                            let req_start = Instant::now();
                            let style = compiled[req.style_id].get_or_init(|| {
                                compiles.fetch_add(1, Relaxed);
                                Arc::new(CompiledStyle::compile_fixed(&styles_json[req.style_id]).unwrap())
                            });
                            let mut renderer = IsolatedRenderer::from_style(style);
                            renderer.set_keep_buckets(false);
                            let hash = render_one(&mut renderer, req, &assets);
                            drop(renderer);
                            let svc_ms = req_start.elapsed().as_secs_f64() * 1000.0;
                            let done_at = start.elapsed().as_secs_f64() * 1000.0;
                            results.lock().unwrap().push((idx, svc_ms, done_at, hash));
                        }
                        barrier.wait();
                        if measure_mem && tid == 0 {
                            retained_bytes.store(live_bytes(), Relaxed);
                        }
                        barrier.wait();
                    });
                }
            });
            drop(compiled);
        }
        Mode::PerWorker => {
            let queue: Arc<Mutex<VecDeque<(usize, Request)>>> =
                Arc::new(Mutex::new(requests.iter().copied().enumerate().collect()));
            thread::scope(|s| {
                for tid in 0..workers {
                    let compiles = Arc::clone(&compiles);
                    let styles_json = Arc::clone(&styles_json);
                    let queue = Arc::clone(&queue);
                    let results = Arc::clone(&results);
                    let assets = Arc::clone(assets);
                    let barrier = Arc::clone(&barrier);
                    let retained_bytes = Arc::clone(&retained_bytes);
                    s.spawn(move || {
                        let mut local_styles: HashMap<usize, CompiledStyle> = HashMap::new();
                        loop {
                            let item = queue.lock().unwrap().pop_front();
                            let Some((idx, req)) = item else { break };
                            let req_start = Instant::now();
                            let style = local_styles.entry(req.style_id).or_insert_with(|| {
                                compiles.fetch_add(1, Relaxed);
                                CompiledStyle::compile_fixed(&styles_json[req.style_id]).unwrap()
                            });
                            let mut renderer = IsolatedRenderer::from_style(style);
                            renderer.set_keep_buckets(false);
                            let hash = render_one(&mut renderer, req, &assets);
                            drop(renderer);
                            let svc_ms = req_start.elapsed().as_secs_f64() * 1000.0;
                            let done_at = start.elapsed().as_secs_f64() * 1000.0;
                            results.lock().unwrap().push((idx, svc_ms, done_at, hash));
                        }
                        barrier.wait();
                        if measure_mem && tid == 0 {
                            retained_bytes.store(live_bytes(), Relaxed);
                        }
                        barrier.wait();
                        drop(local_styles);
                    });
                }
            });
        }
        Mode::Routed => {
            let mut per_worker_queues: Vec<Vec<(usize, Request)>> = vec![Vec::new(); workers];
            for (idx, &req) in requests.iter().enumerate() {
                per_worker_queues[req.style_id % workers].push((idx, req));
            }
            thread::scope(|s| {
                for (tid, q) in per_worker_queues.into_iter().enumerate() {
                    let compiles = Arc::clone(&compiles);
                    let styles_json = Arc::clone(&styles_json);
                    let results = Arc::clone(&results);
                    let assets = Arc::clone(assets);
                    let barrier = Arc::clone(&barrier);
                    let retained_bytes = Arc::clone(&retained_bytes);
                    s.spawn(move || {
                        let mut local_styles: HashMap<usize, CompiledStyle> = HashMap::new();
                        barrier.wait();
                        for (idx, req) in q {
                            let req_start = Instant::now();
                            let style = local_styles.entry(req.style_id).or_insert_with(|| {
                                compiles.fetch_add(1, Relaxed);
                                CompiledStyle::compile_fixed(&styles_json[req.style_id]).unwrap()
                            });
                            let mut renderer = IsolatedRenderer::from_style(style);
                            renderer.set_keep_buckets(false);
                            let hash = render_one(&mut renderer, req, &assets);
                            drop(renderer);
                            let svc_ms = req_start.elapsed().as_secs_f64() * 1000.0;
                            let done_at = start.elapsed().as_secs_f64() * 1000.0;
                            results.lock().unwrap().push((idx, svc_ms, done_at, hash));
                        }
                        barrier.wait();
                        if measure_mem && tid == 0 {
                            retained_bytes.store(live_bytes(), Relaxed);
                        }
                        barrier.wait();
                        drop(local_styles);
                    });
                }
            });
        }
    }

    let wall = start.elapsed();
    let (peak, _) = if measure_mem { stop_counting() } else { (0, 0) };
    let rows = results.lock().unwrap();
    summarize(wall, &rows, peak, retained_bytes.load(Relaxed), compiles.load(Relaxed))
}

/// Open-loop paced arrival benchmark: requests arrive at a fixed interval across `workers`,
/// measuring client-observed end-to-end latency (`wait + compile + render`).
fn run_open_loop(
    mode: Mode,
    workers: usize,
    arrival_interval: Duration,
    styles_json: &[String],
    requests: &[Request],
    assets: &Arc<HashMap<String, Vec<u8>>>,
) -> (f64, f64, f64, u64) {
    let styles_json = Arc::new(styles_json.to_vec());
    let results: Arc<Mutex<Vec<(usize, f64, f64, u64)>>> = Arc::new(Mutex::new(Vec::with_capacity(requests.len())));
    let start = Instant::now();

    match mode {
        Mode::Shared | Mode::PerWorker => {
            let compiled: Arc<Vec<OnceLock<Arc<CompiledStyle>>>> =
                Arc::new((0..styles_json.len()).map(|_| OnceLock::new()).collect());
            let q: Arc<(Mutex<(VecDeque<(usize, Request, Instant)>, bool)>, Condvar)> =
                Arc::new((Mutex::new((VecDeque::new(), false)), Condvar::new()));
            let ready = Arc::new(Barrier::new(workers + 1));

            thread::scope(|s| {
                for _ in 0..workers {
                    let compiled = Arc::clone(&compiled);
                    let styles_json = Arc::clone(&styles_json);
                    let q = Arc::clone(&q);
                    let results = Arc::clone(&results);
                    let assets = Arc::clone(assets);
                    let ready = Arc::clone(&ready);
                    s.spawn(move || {
                        let mut local_styles: HashMap<usize, CompiledStyle> = HashMap::new();
                        ready.wait();
                        loop {
                            let item = {
                                let (lock, cvar) = &*q;
                                let mut guard = lock.lock().unwrap();
                                loop {
                                    if let Some(it) = guard.0.pop_front() {
                                        break Some(it);
                                    }
                                    if guard.1 {
                                        break None;
                                    }
                                    guard = cvar.wait(guard).unwrap();
                                }
                            };
                            let Some((idx, req, arrived_at)) = item else { break };
                            let hash = match mode {
                                Mode::Shared => {
                                    let style = compiled[req.style_id].get_or_init(|| {
                                        Arc::new(CompiledStyle::compile_fixed(&styles_json[req.style_id]).unwrap())
                                    });
                                    let mut renderer = IsolatedRenderer::from_style(style);
                                    renderer.set_keep_buckets(false);
                                    render_one(&mut renderer, req, &assets)
                                }
                                Mode::PerWorker => {
                                    let style = local_styles.entry(req.style_id).or_insert_with(|| {
                                        CompiledStyle::compile_fixed(&styles_json[req.style_id]).unwrap()
                                    });
                                    let mut renderer = IsolatedRenderer::from_style(style);
                                    renderer.set_keep_buckets(false);
                                    render_one(&mut renderer, req, &assets)
                                }
                                Mode::Routed => unreachable!(),
                            };
                            let e2e_ms = arrived_at.elapsed().as_secs_f64() * 1000.0;
                            let done_at = start.elapsed().as_secs_f64() * 1000.0;
                            results.lock().unwrap().push((idx, e2e_ms, done_at, hash));
                        }
                    });
                }

                ready.wait();
                let t0 = Instant::now();
                for (idx, &req) in requests.iter().enumerate() {
                    let target = t0 + arrival_interval * (idx as u32);
                    while Instant::now() < target {
                        thread::yield_now();
                    }
                    let arrived = Instant::now();
                    let (lock, cvar) = &*q;
                    lock.lock().unwrap().0.push_back((idx, req, arrived));
                    cvar.notify_one();
                }
                {
                    let (lock, cvar) = &*q;
                    lock.lock().unwrap().1 = true;
                    cvar.notify_all();
                }
            });
        }
        Mode::Routed => {
            let queues: Vec<Arc<(Mutex<(VecDeque<(usize, Request, Instant)>, bool)>, Condvar)>> =
                (0..workers).map(|_| Arc::new((Mutex::new((VecDeque::new(), false)), Condvar::new()))).collect();
            let ready = Arc::new(Barrier::new(workers + 1));

            thread::scope(|s| {
                for q in &queues {
                    let styles_json = Arc::clone(&styles_json);
                    let q = Arc::clone(q);
                    let results = Arc::clone(&results);
                    let assets = Arc::clone(assets);
                    let ready = Arc::clone(&ready);
                    s.spawn(move || {
                        let mut local_styles: HashMap<usize, CompiledStyle> = HashMap::new();
                        ready.wait();
                        loop {
                            let item = {
                                let (lock, cvar) = &*q;
                                let mut guard = lock.lock().unwrap();
                                loop {
                                    if let Some(it) = guard.0.pop_front() {
                                        break Some(it);
                                    }
                                    if guard.1 {
                                        break None;
                                    }
                                    guard = cvar.wait(guard).unwrap();
                                }
                            };
                            let Some((idx, req, arrived_at)) = item else { break };
                            let style = local_styles
                                .entry(req.style_id)
                                .or_insert_with(|| CompiledStyle::compile_fixed(&styles_json[req.style_id]).unwrap());
                            let mut renderer = IsolatedRenderer::from_style(style);
                            renderer.set_keep_buckets(false);
                            let hash = render_one(&mut renderer, req, &assets);
                            let e2e_ms = arrived_at.elapsed().as_secs_f64() * 1000.0;
                            let done_at = start.elapsed().as_secs_f64() * 1000.0;
                            results.lock().unwrap().push((idx, e2e_ms, done_at, hash));
                        }
                    });
                }

                ready.wait();
                let t0 = Instant::now();
                for (idx, &req) in requests.iter().enumerate() {
                    let target = t0 + arrival_interval * (idx as u32);
                    while Instant::now() < target {
                        thread::yield_now();
                    }
                    let arrived = Instant::now();
                    let (lock, cvar) = &*queues[req.style_id % workers];
                    lock.lock().unwrap().0.push_back((idx, req, arrived));
                    cvar.notify_one();
                }
                for q in &queues {
                    let (lock, cvar) = &**q;
                    lock.lock().unwrap().1 = true;
                    cvar.notify_all();
                }
            });
        }
    }

    let rows = results.lock().unwrap();
    let mut e2e: Vec<f64> = rows.iter().map(|r| r.1).collect();
    e2e.sort_by(f64::total_cmp);
    let pct = |p: f64| e2e[((e2e.len() - 1) as f64 * p).round() as usize];
    let first = rows.iter().map(|r| r.2).fold(f64::INFINITY, f64::min);
    let mut ordered: Vec<(usize, u64)> = rows.iter().map(|r| (r.0, r.3)).collect();
    ordered.sort_by_key(|&(i, _)| i);
    let checksum = ordered.iter().fold(0_u64, |acc, &(_, h)| acc.rotate_left(7) ^ h);
    (pct(0.50), pct(0.99), first, checksum)
}

fn summarize(
    wall: Duration,
    rows: &[(usize, f64, f64, u64)],
    peak: usize,
    retained: usize,
    compiles: usize,
) -> RunMetrics {
    let total_ms = wall.as_secs_f64() * 1000.0;
    let first_image_ms = rows.iter().map(|r| r.2).fold(f64::INFINITY, f64::min);
    let mut lat: Vec<f64> = rows.iter().map(|r| r.1).collect();
    lat.sort_by(f64::total_cmp);
    let pct = |p: f64| lat[((lat.len() - 1) as f64 * p).round() as usize];
    let mut ordered: Vec<(usize, u64)> = rows.iter().map(|r| (r.0, r.3)).collect();
    ordered.sort_by_key(|&(i, _)| i);
    let checksum = ordered.iter().fold(0_u64, |acc, &(_, h)| acc.rotate_left(7) ^ h);
    RunMetrics {
        total_ms,
        tiles_per_sec_per_core: rows.len() as f64 / wall.as_secs_f64(), // caller divides by workers
        first_image_ms,
        svc_p50_ms: pct(0.50),
        svc_p99_ms: pct(0.99),
        peak_mib: peak as f64 / (1024.0 * 1024.0),
        retained_mib: retained as f64 / (1024.0 * 1024.0),
        compiles,
        checksum,
    }
}

fn median(mut xs: Vec<f64>) -> f64 {
    xs.sort_by(f64::total_cmp);
    xs[xs.len() / 2]
}

fn run_breakdown(style_json: &str, assets: &HashMap<String, Vec<u8>>) {
    let tile_a = Request { style_id: 0, z: 14, x: 8802, y: 5374 };
    let tile_b = Request { style_id: 0, z: 14, x: 8803, y: 5375 };

    let mut compile_ms = Vec::new();
    let mut cold_total_ms = Vec::new();
    let mut cold_sprite_ms = Vec::new();
    let mut cold_glyph_ms = Vec::new();
    let mut cold_tile_ms = Vec::new();
    let mut cold_render_ms = Vec::new();
    let mut warm_total_ms = Vec::new();
    let mut warm_glyph_ms = Vec::new();
    let mut warm_tile_ms = Vec::new();
    let mut warm_render_ms = Vec::new();

    for _ in 0..15 {
        let t0 = Instant::now();
        let style = CompiledStyle::compile_fixed(style_json).unwrap();
        compile_ms.push(t0.elapsed().as_secs_f64() * 1000.0);

        let mut r = IsolatedRenderer::from_style(&style);
        r.set_keep_buckets(false);
        let t_cold = Instant::now();
        let (sp, gl, tl, rd) = render_timed(&mut r, tile_a, assets);
        cold_total_ms.push(t_cold.elapsed().as_secs_f64() * 1000.0);
        cold_sprite_ms.push(sp);
        cold_glyph_ms.push(gl);
        cold_tile_ms.push(tl);
        cold_render_ms.push(rd);

        let t_warm = Instant::now();
        let (_sp2, gl2, tl2, rd2) = render_timed(&mut r, tile_b, assets);
        warm_total_ms.push(t_warm.elapsed().as_secs_f64() * 1000.0);
        warm_glyph_ms.push(gl2);
        warm_tile_ms.push(tl2);
        warm_render_ms.push(rd2);
    }

    // Measure retained heap of 1 CompiledStyle vs 1 warm IsolatedRenderer (after rendering 2 tiles).
    start_counting();
    let style = CompiledStyle::compile_fixed(style_json).unwrap();
    let style_live = live_bytes();
    let mut r = IsolatedRenderer::from_style(&style);
    r.set_keep_buckets(false);
    let _ = render_one(&mut r, tile_a, assets);
    let _ = render_one(&mut r, tile_b, assets);
    let with_renderer_live = live_bytes();
    let renderer_extra = with_renderer_live.saturating_sub(style_live);
    drop(r);
    drop(style);
    let _ = stop_counting();

    println!("\n### Single-thread warm-up breakdown (Bright-v9, 512px Berlin z14, median of 15)");
    println!("| Phase | Time (ms) | Notes |");
    println!("| --- | ---: | --- |");
    println!(
        "| `CompiledStyle::compile_fixed` | {:.2} | Retained heap: {:.1} KiB |",
        median(compile_ms),
        style_live as f64 / 1024.0
    );
    println!(
        "| Fresh `IsolatedRenderer::from_style` total (tile A) | {:.2} | Includes sprite + glyph + tile + render |",
        median(cold_total_ms)
    );
    println!("|   `provide` sprite (JSON + PNG) | {:.2} | Re-decoded per fresh renderer |", median(cold_sprite_ms));
    println!("|   `provide` glyphs (SDF PBF) | {:.2} | Re-decoded per fresh renderer |", median(cold_glyph_ms));
    println!("|   `provide` vector tile (MVT) | {:.2} | Per-tile MVT decode |", median(cold_tile_ms));
    println!("|   `render_retaining(0)` | {:.2} | Bucket build + layout + rasterize |", median(cold_render_ms));
    println!(
        "| Warm `IsolatedRenderer` second distinct tile (tile B) | {:.2} | Retained extra heap (sprites + glyphs + tiles): {:.1} KiB |",
        median(warm_total_ms),
        renderer_extra as f64 / 1024.0
    );
    println!("|   `provide` extra glyphs | {:.2} | Only new glyph ranges |", median(warm_glyph_ms));
    println!("|   `provide` vector tile (MVT) | {:.2} | Per-tile MVT decode |", median(warm_tile_ms));
    println!("|   `render_retaining(0)` | {:.2} | Bucket build + layout + rasterize |", median(warm_render_ms));
}

fn render_timed(r: &mut IsolatedRenderer, req: Request, assets: &HashMap<String, Vec<u8>>) -> (f64, f64, f64, f64) {
    let mut sp = 0.0;
    let mut gl = 0.0;
    let mut tl = 0.0;
    r.set_view(View::tile(req.z, req.x, req.y, 512));
    loop {
        let needs = r.needs();
        if needs.is_empty() {
            break;
        }
        for res in needs {
            let bytes = assets.get(&res.url).map(Vec::as_slice);
            let t = Instant::now();
            r.provide(&res.url, bytes);
            let dt = t.elapsed().as_secs_f64() * 1000.0;
            if res.url.starts_with("local://sprites/") {
                sp += dt;
            } else if res.url.starts_with("local://glyphs/") {
                gl += dt;
            } else if res.url.starts_with("local://tiles/") {
                tl += dt;
            }
        }
    }
    let t = Instant::now();
    let _ = r.render_retaining(0).expect("render tile");
    let rd = t.elapsed().as_secs_f64() * 1000.0;
    (sp, gl, tl, rd)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let style_count = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(32);
    let req_count = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(320);
    let repeats = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(3);
    let assets = PathBuf::from("fixtures/render/assets");
    let asset_map = load_assets(&assets);
    let styles_json = build_styles(&assets, style_count);
    let requests = build_requests(req_count, style_count);

    // Warm up CPU clocks and instruction caches before timed runs.
    let _ = run_batch(Mode::Shared, 8, &styles_json, &requests[..64.min(req_count)], &asset_map, false);

    println!(
        "### Saturated pool benchmark ({style_count} Bright-v9 styles, {req_count} skewed 512px Berlin tiles, 40% style 0, median of {repeats} runs)"
    );
    println!(
        "| Mode | Workers | Tiles/s/core | Total (ms) | First img (ms) | Svc p50 (ms) | Svc p99 (ms) | Peak pool heap (MiB) | Retained heap (MiB) | Compiles |"
    );
    println!("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |");

    let modes = [Mode::Shared, Mode::PerWorker, Mode::Routed];
    let mut ref_checksum = None;
    let mut shared_8_tps = 0.0;

    for workers in [1, 2, 4, 8] {
        let mut collected: [Vec<RunMetrics>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        for rep in 0..repeats {
            for offset in 0..3 {
                let mi = (rep + offset) % 3;
                let mut m = run_batch(modes[mi], workers, &styles_json, &requests, &asset_map, false);
                m.tiles_per_sec_per_core /= workers as f64;
                if let Some(expected) = ref_checksum {
                    assert_eq!(m.checksum, expected, "RGBA mismatch in {} w={}", modes[mi].name(), workers);
                } else {
                    ref_checksum = Some(m.checksum);
                }
                collected[mi].push(m);
            }
        }
        // Dedicated memory pass (isolated from timing so atomic counters do not distort speed).
        let mem: Vec<RunMetrics> =
            modes.iter().map(|&mode| run_batch(mode, workers, &styles_json, &requests, &asset_map, true)).collect();

        for (mi, &mode) in modes.iter().enumerate() {
            let runs = &collected[mi];
            let tps_core = median(runs.iter().map(|r| r.tiles_per_sec_per_core).collect());
            if matches!(mode, Mode::Shared) && workers == 8 {
                shared_8_tps = tps_core * 8.0;
            }
            println!(
                "| {} | {} | {:.1} | {:.1} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} | {} |",
                mode.name(),
                workers,
                tps_core,
                median(runs.iter().map(|r| r.total_ms).collect()),
                median(runs.iter().map(|r| r.first_image_ms).collect()),
                median(runs.iter().map(|r| r.svc_p50_ms).collect()),
                median(runs.iter().map(|r| r.svc_p99_ms).collect()),
                mem[mi].peak_mib,
                mem[mi].retained_mib,
                mem[mi].compiles,
            );
        }
    }

    // Open-loop paced arrival at 60% of 8-worker shared throughput (so shared/per-worker stay below
    // saturation while routed's hot worker 0 is overloaded by the 40%+ hot-style stream).
    let target_tps = (shared_8_tps * 0.60).max(50.0);
    let interval = Duration::from_secs_f64(1.0 / target_tps);
    println!(
        "\n### Open-loop paced arrival (8 workers, {:.0} req/s ≈ 60% of shared 8-worker capacity, {req_count} tiles, median of {repeats} runs)",
        target_tps
    );
    println!("| Mode | E2E p50 (ms) | E2E p99 (ms) | First img (ms) |");
    println!("| --- | ---: | ---: | ---: |");
    let mut ol: [Vec<(f64, f64, f64)>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for rep in 0..repeats {
        for offset in 0..3 {
            let mi = (rep + offset) % 3;
            let (p50, p99, first, checksum) =
                run_open_loop(modes[mi], 8, interval, &styles_json, &requests, &asset_map);
            assert_eq!(checksum, ref_checksum.unwrap(), "open-loop RGBA mismatch in {}", modes[mi].name());
            ol[mi].push((p50, p99, first));
        }
    }
    for (mi, &mode) in modes.iter().enumerate() {
        println!(
            "| {} | {:.2} | {:.2} | {:.2} |",
            mode.name(),
            median(ol[mi].iter().map(|x| x.0).collect()),
            median(ol[mi].iter().map(|x| x.1).collect()),
            median(ol[mi].iter().map(|x| x.2).collect()),
        );
    }

    run_breakdown(&styles_json[0], &asset_map);
    println!("\nAll runs produced identical RGBA checksum {:016x}.", ref_checksum.unwrap());
}
