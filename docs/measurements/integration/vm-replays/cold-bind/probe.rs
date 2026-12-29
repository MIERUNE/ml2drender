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

use crate::expression::{
    Environment, Expression,
    plan::{FilterGroup, FilterPlan},
};
use std::{cell::RefCell, sync::Arc};

type Group = (f64, Vec<Arc<Expression>>);
thread_local! {
    static FRAMES: RefCell<Vec<Vec<Group>>> = const { RefCell::new(Vec::new()) };
}

#[unsafe(no_mangle)]
pub extern "C" fn replay(frame: usize) -> f64 {
    const REPEATS: usize = 12;
    // 0 and 16 bind the recorded misses. 21 replays every warm match.
    if frame == 21 {
        let start = now();
        for _ in 0..REPEATS {
            FilterGroup::replay(|_, matches| {
                std::hint::black_box(matches);
            });
        }
        return (now() - start) / REPEATS as f64;
    }
    FRAMES.with_borrow(|frames| {
        let mut total = 0.;
        for _ in 0..REPEATS {
            let plans: Vec<_> =
                frames[frame].iter().map(|(z, filters)| (Environment::at_zoom(*z), FilterPlan::new(filters))).collect();
            let start = now();
            for (env, plan) in &plans {
                std::hint::black_box(plan.scan(env));
            }
            total += now() - start;
            std::hint::black_box(plans);
        }
        total / REPEATS as f64
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn probe_frames(_: usize) {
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
    #[cfg(feature = "trace")]
    crate::expression::filter_profile::take();
    for view in path {
        FilterPlan::capture(true);
        r.set_view(view);
        for _ in 0..32 {
            let needs = r.needs();
            if needs.is_empty() {
                break;
            }
            for res in needs {
                let url = res.url.split(['?', '#']).next().unwrap();
                let data = load(&url.replace('/', "%2F").replace(' ', "%20"));
                r.provide(&res.url, Some(&data));
            }
        }
        buf.extend(r.render().unwrap());
        FRAMES.with_borrow_mut(|f| f.push(FilterPlan::capture(false)));
    }
    #[cfg(feature = "trace")]
    eprintln!("render {:?}", crate::expression::filter_profile::take());
    assert_eq!(buf.len(), 21 * 512 * 512 * 4);
    let count = FilterGroup::replay(|n, matches| {
        buf.extend((n as u32).to_le_bytes());
        for slot in 0..n {
            let hits = matches.features(slot);
            buf.extend((hits.len() as u32).to_le_bytes());
            for &index in hits {
                buf.extend((index as u32).to_le_bytes());
            }
        }
    });
    assert_eq!(count, 26028);
    #[cfg(feature = "trace")]
    eprintln!("match {:?}", crate::expression::filter_profile::take());
    FRAMES.with_borrow(|f| {
        for (i, n, count) in [(0, 9, 304), (16, 2, 294)] {
            assert_eq!(f[i].len(), n);
            assert_eq!(f[i].iter().map(|(_, filters)| filters.len()).sum::<usize>(), count);
            assert!(f[i].iter().all(|(z, _)| *z == if i == 0 { 14. } else { 15. }));
        }
    });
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
