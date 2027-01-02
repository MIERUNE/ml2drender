#![no_main]
//! Rejected edits must leave the old image unchanged. Export the edited source as projected MVT.
use ml2d_render::{Renderer, View, reproject::ProjectedView};

const STYLE: &str = r#"{"version":8,"projection":{"type":"globe"},
    "sources":{"s":{"type":"geojson","data":{"type":"Feature","id":1,"properties":{},
        "geometry":{"type":"LineString","coordinates":[[-30,0],[0,20],[30,0]]}}}},
    "layers":[{"id":"l","type":"line","source":"s","paint":{"line-width":3}}]}"#;

#[unsafe(no_mangle)]
pub extern "C" fn LLVMFuzzerTestOneInput(data: *const u8, size: usize) -> i32 {
    if size == 0 {
        return -1;
    }
    // SAFETY: libFuzzer supplies a readable buffer for this call.
    let bytes = unsafe { std::slice::from_raw_parts(data, size) };
    let Ok(edits) = std::str::from_utf8(bytes) else { return -1 };
    if !edits.trim_start().starts_with(['[', '{']) {
        return -1;
    }
    let view =
        View { tiled: false, bearing: (size % 360) as f64, width: 32 + (size % 33) as u32, ..View::tile(0, 0, 0, 48) };
    let mut renderer = Renderer::new(STYLE, view).unwrap();
    let before = renderer.render().unwrap();
    if renderer.apply_layer_edits_json(edits).is_err() {
        assert!(renderer.render().unwrap() == before);
        return 0;
    }
    if !renderer.needs().is_empty() {
        return 0;
    }
    let _ = renderer.render();
    let mut projected =
        ProjectedView::fit(include_str!("../crates/epsg/data/4326.json"), [-60., -30., 60., 30.], 64, 1., 0);
    projected.bearing = view.bearing;
    renderer.set_projected_view(&projected).unwrap();
    if renderer.set_export_source(Some("s")).is_ok() && renderer.needs().is_empty() {
        let _ = renderer.export_tile(0);
    }
    0
}
