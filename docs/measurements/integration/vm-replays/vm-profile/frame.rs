//! Local ml2drender probe. See ../README.md for the fixture layout and build.
use crate::{Renderer, View, expression::plan::FilterGroup};

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "host")]
unsafe extern "C" {
    safe fn now() -> f64;
    safe fn log(ptr: *const u8, len: usize);
    safe fn read(ptr: *const u8, len: usize, dest: *mut u8) -> usize;
}

#[cfg(not(target_arch = "wasm32"))]
fn now() -> f64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_secs_f64() * 1000.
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

fn frame(r: &mut Renderer, view: View, round: usize, i: usize, mode: usize) -> Vec<u8> {
    FilterGroup::trial_mode(mode);
    #[cfg(feature = "trace")]
    crate::expression::filter_profile::take();
    let mut start = now();
    r.set_view(view);
    let mut prep = 0.;
    for _ in 0..32 {
        let needs = r.needs();
        prep += now() - start;
        if needs.is_empty() {
            break;
        }
        for res in needs {
            let url = res.url.split(['?', '#']).next().unwrap();
            let data = load(&url.replace('/', "%2F").replace(' ', "%20"));
            start = now();
            r.provide(&res.url, Some(&data));
            prep += now() - start;
        }
        start = now();
    }
    let start = now();
    let rgba = r.render().unwrap();
    let draw = now() - start;
    #[cfg(feature = "trace")]
    let counts = {
        let p = crate::expression::filter_profile::take();
        [p.matcher_inputs, p.trial_scans, p.trial_inputs]
    };
    #[cfg(not(feature = "trace"))]
    let counts = [0; 3];
    let [inputs, scans, rows] = counts;
    let line = format!("{round},{i},{mode},{prep:.6},{draw:.6},{inputs},{scans},{rows}");
    #[cfg(target_arch = "wasm32")]
    log(line.as_ptr(), line.len());
    #[cfg(not(target_arch = "wasm32"))]
    println!("{line}");
    rgba
}

#[unsafe(no_mangle)]
pub extern "C" fn probe_frames(rounds: usize) {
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
    for round in 0..rounds {
        let mut renderers = [(); 2].map(|()| Renderer::new(&style, origin).unwrap());
        for (i, &view) in path.iter().enumerate() {
            let a = (round + i) % 2;
            let x = frame(&mut renderers[a], view, round, i, a);
            let y = frame(&mut renderers[1 - a], view, round, i, 1 - a);
            assert!(x == y && x.len() == 512 * 512 * 4);
        }
    }
}
