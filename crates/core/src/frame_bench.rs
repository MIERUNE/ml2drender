//! Same-binary control for per-frame tile resolution. Run with an offline
//! OpenFreeMap snapshot (the layout used by scripts/bench.ts).
//!
//! ML2D_OMT=/path/to/snapshot cargo test --release -p ml2drender frame_tile_pairs -- --ignored --nocapture
//! Set ML2D_AA=1 for two shared arms. Use ML2D_STYLE to change the style.
//! Set ML2D_LABELS=1 to isolate glyph discovery with frame reuse enabled in both arms.
//! Time needs() and render() separately, excluding set_view, reads and provide.
//! The diagnostic pass counts lookups across both stages and is excluded from timings.
use super::*;
use std::{cell::Cell, env, fs, path::Path};

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn now() -> u128 {
    let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: clock_gettime writes a timespec to the valid output pointer on success.
    let result = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, time.as_mut_ptr()) };
    assert_eq!(result, 0, "{}", std::io::Error::last_os_error());
    // SAFETY: the call succeeded.
    let time = unsafe { time.assume_init() };
    time.tv_sec as u128 * 1_000_000_000 + time.tv_nsec as u128
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn now() -> u128 {
    use std::{sync::OnceLock, time::Instant};
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos()
}

/// The pixels actually used to start the most recent draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum FramePath {
    #[default]
    Clear,
    Empty,
    Prepare,
    Prepared,
    Pan,
    Fade,
    Repaint,
}

#[derive(Default)]
pub(super) struct Probe {
    pub path: Cell<FramePath>,
    pub recheck_labels: bool,
    pub uncached: bool,
    pub count: bool,
    requests: Cell<usize>,
    hits: Cell<usize>,
    labels: Cell<usize>,
    warm: Cell<usize>,
}

impl Probe {
    pub(super) fn request(&self, hit: bool) {
        self.requests.set(self.requests.get() + 1);
        self.hits.set(self.hits.get() + usize::from(hit));
    }

    // An existing symbol bucket is a reuse opportunity, not proof that
    // glyph dependencies are unchanged.
    pub(super) fn labels(
        &self,
        renderer: &Renderer,
        layer: &style::Layer,
        tile: RenderTile,
        buckets: &render::TileBuckets,
        n: usize,
    ) {
        if !self.count {
            return;
        }
        self.labels.set(self.labels.get() + n);
        let key = renderer.symbol_key(layer, tile);
        if buckets.borrow().contains_key(&key) {
            self.warm.set(self.warm.get() + n);
        }
    }
}

fn supply(renderer: &mut Renderer, root: &Path, requests: &mut Vec<Vec<Resource>>) -> u128 {
    let mut ns = 0;
    loop {
        let start = now();
        let needs = renderer.needs();
        ns += now() - start;
        if needs.is_empty() {
            return ns;
        }
        requests.push(needs.clone());
        for resource in needs {
            let url = resource.url;
            assert!(url.starts_with("https://") && !url.contains('\\'));
            let file = url.replace('/', "%2F");
            let data = fs::read(root.join(&file))
                .or_else(|_| fs::read(root.join(file.replace("%20", " "))))
                .unwrap_or_else(|_| panic!("missing snapshot resource {url}"));
            assert!(!data.is_empty(), "empty snapshot resource {url}");
            renderer.provide(&url, Some(&data));
        }
    }
}

#[test]
#[ignore = "requires ML2D_OMT and a release build"]
fn frame_tile_pairs() {
    let root = std::path::PathBuf::from(env::var_os("ML2D_OMT").expect("set ML2D_OMT"));
    let style = env::var("ML2D_STYLE").unwrap_or_else(|_| "americana".into());
    let json = fs::read_to_string(root.join("styles").join(format!("{style}.json"))).unwrap();
    let cache = root.join("cache");
    let labels = env::var("ML2D_LABELS").as_deref() == Ok("1");
    let aa = env::var("ML2D_AA").as_deref() == Ok("1");
    let clock = if cfg!(any(target_os = "macos", target_os = "linux")) { "thread CPU" } else { "wall" };
    let control = if aa {
        "shared"
    } else if labels {
        "recheck labels"
    } else {
        "uncached"
    };
    println!("A={control} B=shared, {clock} time per 64 views");
    let mut ratios = [Vec::new(), Vec::new()];
    for round in 0..=9 {
        // Compile independently to avoid sharing interior caches between arms.
        let mut renderers = [!aa, false].map(|uncached| {
            let mut r = Renderer::new(&json, View::tile(14, 14549, 6449, 512)).unwrap();
            r.probe.uncached = uncached && !labels;
            r.probe.recheck_labels = uncached && labels;
            r.probe.count = round == 0;
            r
        });
        let mut needs = [[0u128; 2]; 2];
        let mut times = [[0u128; 2]; 2];
        let mut counts = [[0usize; 4]; 2];
        // Revisit each row before advancing. It fits in the eight-tile cache.
        for y in 6449..6457 {
            for pass in 0..2 {
                for x in 14549..14557 {
                    let view = View::tile(14, x, y, 512);
                    let mut requests = [Vec::new(), Vec::new()];
                    let mut first = None;
                    let k = (x as usize + round + pass) % 2;
                    for j in [k, 1 - k] {
                        let r = &mut renderers[j];
                        r.set_view(view);
                        needs[pass][j] += supply(r, &cache, &mut requests[j]);
                        let start = now();
                        let pixels = r.render().unwrap();
                        times[pass][j] += now() - start;
                        if let Some(ref expected) = first {
                            assert!(expected == &pixels, "RGBA mismatch at round {round}, pass {pass}, {x}/{y}");
                        } else {
                            first = Some(pixels);
                        }
                    }
                    assert_eq!(requests[0], requests[1], "resource mismatch at round {round}, pass {pass}, {x}/{y}");
                }
                if round == 0 {
                    let p = &renderers[1].probe;
                    for (sum, counter) in counts[pass].iter_mut().zip([&p.requests, &p.hits, &p.labels, &p.warm]) {
                        *sum += counter.take();
                    }
                }
            }
        }
        for (pass, name) in ["first", "revisit"].into_iter().enumerate() {
            if round == 0 {
                let [requests, hits, rows, warm] = counts[pass];
                println!(
                    "{name}: frame tile hits {hits}/{requests}, prepared label rows with existing bucket {warm}/{rows}"
                );
                continue;
            }
            let [a, b] = times[pass].map(|ns| ns as f64 / 1e6);
            let delta = 100. * (b / a - 1.);
            ratios[pass].push(delta);
            let [na, nb] = needs[pass].map(|ns| ns as f64 / 1e6);
            println!("{name} pair {round}: needs {na:.3}/{nb:.3} ms, render {a:.3}/{b:.3} ms ({delta:+.2}%)");
        }
    }
    for (name, mut samples) in ["first", "revisit"].into_iter().zip(ratios) {
        samples.sort_by(f64::total_cmp);
        println!(
            "{style} {name}: median {:+.2}%, faster {}/{}",
            samples[samples.len() / 2],
            samples.iter().filter(|&&v| v < 0.).count(),
            samples.len()
        );
    }
}

/// Isolate the repeated lookups from decoding, glyphs and rasterization.
#[test]
#[ignore = "run in release mode with --nocapture"]
fn frame_tile_lookup_cost() {
    let json = r#"{"version":8,"sources":{"points":{"type":"geojson","data":{"type":"FeatureCollection","features":[]}}},"layers":[{"id":"p","type":"circle","source":"points"}]}"#;
    let arms = [true, false].map(|uncached| {
        let mut r = Renderer::new(json, View::tile(14, 14552, 6452, 512)).unwrap();
        r.probe.uncached = uncached;
        assert!(r.needs().is_empty());
        assert!(!r.tile_layers(&r.sources["points"]).is_empty());
        r
    });
    const FRAMES: usize = 1000;
    const LOOKUPS: usize = 128;
    let mut samples = [Vec::new(), Vec::new()];
    for i in 0..9 {
        for j in [i % 2, 1 - i % 2] {
            let r = &arms[j];
            let src = &r.sources["points"];
            let start = now();
            for _ in 0..FRAMES {
                let mut frame = FrameTiles::default();
                for _ in 0..LOOKUPS {
                    std::hint::black_box(frame.get(r, "points", src));
                }
            }
            samples[j].push((now() - start) as f64 / (FRAMES * LOOKUPS) as f64);
        }
    }
    for (name, mut times) in ["uncached", "shared"].into_iter().zip(samples) {
        times.sort_by(f64::total_cmp);
        println!("{name}: {LOOKUPS} lookups/frame, median {:.1} ns/lookup", times[times.len() / 2]);
    }
}
