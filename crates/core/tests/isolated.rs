#![cfg(not(target_arch = "wasm32"))]

use ml2d_render::{CompiledStyle, IsolatedRenderer};

#[test]
fn standalone_renderer_moves_while_the_host_keeps_a_query_index() {
    let style = r#"{"version":8,"sources":{"p":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
        "layers":[{"id":"p","type":"circle","source":"p"}]}"#;
    let mut renderer = IsolatedRenderer::new(style).unwrap();
    renderer.enable_feature_queries();
    let first = renderer.render_retaining(0).unwrap();
    let index = renderer.take_feature_index().unwrap();
    let draw = std::thread::spawn(move || renderer.render_retaining(0).unwrap());
    drop(index);
    assert_eq!(draw.join().unwrap(), first);
}

#[test]
fn compiled_style_is_shared_across_worker_threads() {
    use std::sync::Arc;
    let style_json = r##"{
        "version": 8,
        "projection": {"type": "globe"},
        "sky": {"atmosphere-blend": 0.5},
        "sources": {
            "p": {"type": "geojson", "data": {
                "type": "FeatureCollection",
                "features": [
                    {"type": "Feature", "id": 1, "properties": {"c": "#ff3300", "r": 12}, "geometry": {"type": "Point", "coordinates": [0, 0]}},
                    {"type": "Feature", "id": 2, "properties": {"c": "#0055ff", "r": 8}, "geometry": {"type": "Point", "coordinates": [20, 10]}}
                ]
            }}
        },
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "#e8eef2"}},
            {"id": "pts", "type": "circle", "source": "p", "paint": {"circle-color": ["get", "c"], "circle-radius": ["get", "r"]}}
        ]
    }"##;
    let compiled = Arc::new(CompiledStyle::compile(style_json).unwrap());
    let expected = IsolatedRenderer::new(style_json).unwrap().render_retaining(0).unwrap();
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let compiled = Arc::clone(&compiled);
            std::thread::spawn(move || {
                let mut r = IsolatedRenderer::from_style(&compiled);
                if i % 2 == 1 {
                    r.enable_feature_queries();
                }
                let out = r.render_retaining(0).unwrap();
                // Editing one worker's renderer must detach without affecting others.
                if i == 0 {
                    r.apply_layer_edits_json(
                        r##"[{"type":"paint","id":"bg","property":"background-color","value":"#112233"}]"##,
                    )
                    .unwrap();
                    assert_ne!(r.render_retaining(0).unwrap(), out);
                }
                out
            })
        })
        .collect();
    for h in handles {
        assert_eq!(h.join().unwrap(), expected);
    }
    assert_eq!(IsolatedRenderer::from_style(&compiled).render_retaining(0).unwrap(), expected);
}
