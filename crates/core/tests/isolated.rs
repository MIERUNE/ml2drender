#![cfg(not(target_arch = "wasm32"))]

use ml2drender::IsolatedRenderer;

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
