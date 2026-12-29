//! Local ml2drender probe. See README.md for the fixture layout and build.
use crate::{Renderer, View};

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "host")]
unsafe extern "C" {
    safe fn now() -> f64;
    safe fn log(ptr: *const u8, len: usize);
    safe fn read(ptr: *const u8, len: usize, dest: *mut u8) -> usize;
}

#[cfg(not(target_arch = "wasm32"))]
fn now() -> f64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: the OS receives a writable, aligned timespec for this call.
    let status = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
    assert_eq!(status, 0);
    t.tv_sec as f64 * 1000. + t.tv_nsec as f64 / 1e6
}

fn load(key: &str) -> Vec<u8> {
    assert!(key == "americana.json" || key.starts_with("https:%2F%2F"));
    assert!(!key.contains(['/', '\\']) && !key.contains(".."));
    #[cfg(target_arch = "wasm32")]
    {
        let n = read(key.as_ptr(), key.len(), std::ptr::null_mut());
        let mut buf = vec![0; n];
        assert_eq!(read(key.as_ptr(), key.len(), buf.as_mut_ptr()), n);
        buf
    }
    #[cfg(not(target_arch = "wasm32"))]
    std::fs::read(std::path::Path::new(&std::env::args().nth(1).unwrap()).join(key)).unwrap()
}

use crate::expression::{CanonicalTileId, Environment, Feature, Value, plan::PropertyPlan};
use std::cell::{Cell, RefCell};

struct Scan {
    plan: PropertyPlan,
    zoom: f64,
    tiles: Vec<(CanonicalTileId, Vec<Feature>)>,
}
thread_local! {
    static CAPTURE: Cell<bool> = const { Cell::new(false) };
    static SCANS: RefCell<Vec<Scan>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn capturing() -> bool {
    CAPTURE.get()
}

pub(crate) fn begin(plan: PropertyPlan, zoom: f64) {
    SCANS.with_borrow_mut(|s| s.push(Scan { plan, zoom, tiles: Vec::new() }));
}
pub(crate) fn tile(id: CanonicalTileId, features: Vec<Feature>) {
    SCANS.with_borrow_mut(|s| s.last_mut().unwrap().tiles.push((id, features)));
}

fn pass(scans: &[Scan], mut sink: impl FnMut(&[Value])) {
    for group in scans {
        let env = Environment::at_zoom(group.zoom);
        let mut scan = group.plan.scan(&env);
        for (_, rows) in &group.tiles {
            for f in rows {
                sink(scan.evaluate(f));
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn replay(iterations: usize) -> f64 {
    if iterations == 0 {
        return render(false).1;
    }
    SCANS.with_borrow(|groups| {
        let start = now();
        for _ in 0..iterations {
            pass(groups, |row| {
                std::hint::black_box(row);
            });
        }
        (now() - start) / iterations as f64
    })
}

fn render(capture: bool) -> (Vec<u8>, f64) {
    CAPTURE.set(capture);
    let mut style: serde_json::Value = serde_json::from_slice(&load("americana.json")).unwrap();
    style["sources"] = serde_json::json!({"openmaptiles": {
        "type":"vector", "maxzoom":14,
        "tiles":["https://tiles.openstreetmap.us/vector/openmaptiles/{z}/{x}/{y}.mvt"]
    }});
    style["layers"].as_array_mut().unwrap().retain(|layer| layer["source"] != "dem");
    let style = style.to_string();
    let mut origin = View::tile(14, 8801, 5374, 512);
    origin.tiled = false;
    let mut path = vec![origin; 5];
    for i in 1..=8 {
        let mut v = origin;
        v.center[0] += 360. / 16384. * i as f64 * 0.375;
        path.push(v);
    }
    let mut v = path[12];
    for i in 1..=8 {
        v.zoom = 14. + i as f64 * 0.25;
        path.push(v);
    }
    let mut r = Renderer::new(&style, origin).unwrap();
    let mut buf = Vec::new();
    let mut elapsed = 0.;
    #[cfg(feature = "trace")]
    crate::expression::filter_profile::take();
    for view in path {
        let mut start = now();
        r.set_view(view);
        for _ in 0..32 {
            let needs = r.needs();
            elapsed += now() - start;
            if needs.is_empty() {
                break;
            }
            for res in needs {
                let url = res.url.split(['?', '#']).next().unwrap();
                let data = load(&url.replace('/', "%2F").replace(' ', "%20"));
                start = now();
                r.provide(&res.url, Some(&data));
                elapsed += now() - start;
            }
            start = now();
        }
        start = now();
        let image = r.render().unwrap();
        elapsed += now() - start;
        if capture {
            buf.extend(image);
        } else {
            std::hint::black_box(image);
        }
    }
    CAPTURE.set(false);
    (buf, elapsed)
}

#[unsafe(no_mangle)]
pub extern "C" fn probe_frames(_: usize) {
    let (mut buf, _) = render(true);
    #[cfg(feature = "trace")]
    eprintln!("render {:?}", crate::expression::filter_profile::take());
    assert_eq!(buf.len(), 21 * 512 * 512 * 4);
    SCANS.with_borrow(|groups| {
        let mut count = 0;
        pass(groups, |row| {
            count += 1;
            for v in &row[..5] {
                buf.extend(v.as_f64().unwrap().to_le_bytes());
            }
            for c in row[5].as_color().unwrap().premultiplied_rgba() {
                buf.extend(c.to_le_bytes());
            }
        });
        assert_eq!(count, 16913);
    });
    #[cfg(feature = "trace")]
    eprintln!("paint {:?}", crate::expression::filter_profile::take());
    #[cfg(target_arch = "wasm32")]
    log(buf.as_ptr(), buf.len());
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::io::{BufRead, Write};
        std::fs::File::create_new("out.bin").unwrap().write_all(&buf).unwrap();
        println!("ready");
        for line in std::io::stdin().lock().lines() {
            let n = line.unwrap().parse::<usize>().unwrap();
            println!("{}", replay(n));
        }
    }
}
