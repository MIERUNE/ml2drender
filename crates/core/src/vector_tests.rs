use super::*;
use expression::{Properties, Value};
use serde_json::json;

fn tile(ty: mvt::GeomType, path: Vec<[i32; 2]>, props: &[(&str, Value)]) -> Vec<u8> {
    mvt::encode(&[mvt::Layer {
        name: "p".into(),
        extent: 4096,
        features: vec![mvt::Feature {
            ty,
            id: Some(mvt::FeatureId::Mvt(7)),
            geometry: mvt::Geometry::from_paths(vec![path]),
            properties: Properties::Object(std::sync::Arc::new(
                props.iter().map(|(k, v)| ((*k).into(), v.clone())).collect(),
            )),
        }],
    }])
}

fn request(r: &Renderer) -> String {
    let needs = r.needs();
    assert_eq!(needs.len(), 1, "{needs:?}");
    needs[0].url.clone()
}

#[test]
fn filters_and_sort_keys_use_wire_id_but_paint_uses_promoted_id() {
    for (promote, expected) in [
        (json!("fid"), json!(42)),
        (json!({"p":"fid"}), json!(42)),
        (json!("flag"), json!(1)),
        (json!("name"), json!("007")),
        (json!("missing"), J::Null),
        (json!({"other":"fid"}), J::Null),
        (J::Null, json!(7)),
    ] {
        let style = json!({"version":8,"sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"],"promoteId":promote}},
            "layers":[{"id":"dots","type":"circle","source":"s","source-layer":"p",
            "filter":["==",["id"],7],"layout":{"circle-sort-key":["id"]},
            "paint":{"circle-color":["case",["==",["id"],expected],"#00ff00","#ff0000"]}}]});
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
        let data = tile(
            mvt::GeomType::Point,
            vec![[2048, 2048]],
            &[("fid", Value::Number(42.)), ("flag", Value::Bool(true)), ("name", Value::from("007"))],
        );
        r.provide(&request(&r), Some(&data));
        let rgba = r.render().unwrap();
        assert_eq!(rgba.as_chunks::<4>().0[256 * 512 + 256], [0, 255, 0, 255], "{style}");
        let source = &r.sources["s"];
        let tiles = r.tile_layers(source);
        let (rt, Some(layers), _) = &tiles[0] else { panic!() };
        assert_eq!(layers[0].features[0].id.as_ref().unwrap().wire_id(), Some(7));
        let tf =
            render::TileFeatures { tile: *rt, mask: &render::raster::Mask::empty(), layer: &layers[0], buckets: None };
        assert_eq!(r.ctx().bucket_features(&r.style.layers[0], &tf, Some("circle-sort-key"))[0].sort_key, 7.);
    }
}

#[test]
fn sparse_parent_is_sliced_to_the_child_and_keeps_cluster_attributes() {
    let style = json!({"version":8,"sources":{"s":{"type":"vector","url":"meta","promoteId":"fid"}},
        "layers":[{"id":"dots","type":"circle","source":"s","source-layer":"p",
        "paint":{"circle-color":["case",["==",["id"],42],"#00ff00","#ff0000"]}}]});
    let mut r = Renderer::new(&style.to_string(), View::tile(4, 2, 2, 512)).unwrap();
    r.provide("meta", Some(br#"{"tiles":["/{z}/{x}/{y}"],"maxzoom":3,"sparse":true}"#));
    assert_eq!(request(&r), "/3/1/1");
    r.provide("/3/1/1", None);
    assert_eq!(request(&r), "/2/0/0");
    let data = tile(
        mvt::GeomType::Point,
        vec![[2560, 2560]],
        &[("cluster", Value::Bool(true)), ("cluster_id", Value::from("42"))],
    );
    r.provide("/2/0/0", Some(&data));
    let rgba = r.render().unwrap();
    assert_eq!(rgba.as_chunks::<4>().0[256 * 512 + 256], [0, 255, 0, 255]);
    let tiles = r.tile_layers(&r.sources["s"]);
    assert_eq!(tiles[0].0.canonical, TileId { z: 4, x: 2, y: 2 });
    assert_eq!(tiles[0].1.as_ref().unwrap()[0].features[0].geometry.to_vec(), vec![vec![[4096, 4096]]]);
}

#[test]
fn sparse_search_stops_at_minzoom_or_ten_parents_and_only_on_missing_tiles() {
    for (sparse, min, empty, last) in
        [(true, 0, false, 2), (true, 9, false, 9), (false, 0, false, 12), (true, 0, true, 12)]
    {
        let style = json!({"version":8,"sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"],"sparse":sparse,"minzoom":min,"maxzoom":12}},
            "layers":[{"id":"p","type":"circle","source":"s","source-layer":"p"}]});
        let mut r = Renderer::new(&style.to_string(), View::tile(18, 0, 0, 512)).unwrap();
        for z in (last..=12).rev() {
            let url = request(&r);
            assert_eq!(url, format!("/{z}/0/0"));
            r.provide(&url, empty.then_some(&[][..]));
        }
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap().iter().all(|&v| v == 0));
    }
}

#[test]
fn offset_dashes_match_sliced_geometry_when_overscaled() {
    let style = r#"{"version":8,"sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"],"maxzoom":0}},
        "layers":[{"id":"p","type":"line","source":"s","source-layer":"p","paint":{"line-width":4,"line-offset":9,"line-dasharray":[2,3]}}]}"#;
    // Use a 3-4-5 bend. Its segment lengths are exact in both grids and it
    // avoids the extra vertices inserted at sharp corners before quantization.
    for z in [1, 2, 4] {
        let path = [[16, 96], [128, 96], [200, 192]].map(|p| p.map(|v| v << (4 - z)));
        let data = tile(mvt::GeomType::LineString, path.into(), &[]);
        let draw = |max_zoom| {
            let mut r = Renderer::new(style, View::tile(z, 0, 0, 512)).unwrap();
            r.set_max_zoom(max_zoom);
            r.provide(&request(&r), Some(&data));
            r.render().unwrap()
        };
        let sliced = draw(22.);
        assert!(sliced.iter().any(|&c| c != 0));
        let overscaled = draw(f64::from(z));
        assert_eq!(overscaled.iter().zip(&sliced).filter(|(a, b)| a != b).count(), 0, "z{z}");
    }
}

#[test]
fn symbol_text_and_sort_key_use_wire_id_before_promotion() {
    let style = r#"{"version":8,"glyphs":"/glyphs/{fontstack}/{range}",
        "sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"],"promoteId":{"p":"fid"}}},
        "layers":[{"id":"labels","type":"symbol","source":"s","source-layer":"p",
        "layout":{"text-field":["case",["==",["id"],7],"A","あ"],"text-font":["Test"],"symbol-sort-key":["id"]}}]}"#;
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    let data = tile(mvt::GeomType::Point, vec![[2048, 2048]], &[("fid", Value::Number(42.))]);
    r.provide(&request(&r), Some(&data));
    let glyphs = request(&r);
    assert!(glyphs.ends_with("/0-255"), "{glyphs}");
    r.provide(&glyphs, None);
    assert!(r.needs().is_empty());
    let layers = r.place_symbols(&r.ctx(), &mut FrameTiles::default()).layers;
    let label = &layers[0].1[0].features[0];
    assert_eq!(label.sort_key, Some(7.));
    assert!(matches!(label.f.feature.id, Some(Value::Number(42.))));
}

#[test]
fn zoom_out_preview_keeps_vector_data_while_intermediate_requests_are_pending() {
    let style = json!({"version":8,"sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"]}},
        "layers":[{"id":"dots","type":"circle","source":"s","source-layer":"p",
        "paint":{"circle-color":"#00ff00"}}]});
    let view = |z: u8| {
        let mut v = View::tile(z, 1 << (z - 1), 1 << (z - 1), 512);
        v.tiled = false;
        v
    };
    let mut r = Renderer::new(&style.to_string(), view(5)).unwrap();
    let data = tile(mvt::GeomType::Point, vec![[2048, 2048]], &[]);
    r.provide(&request(&r), Some(&data));
    for z in (1..=4).rev() {
        r.set_view(view(z));
        let url = format!("/{z}/{0}/{0}", 1 << (z - 1));
        assert_eq!(request(&r), url);
        let pixels = r.render_frame(0, None, 0.0).unwrap().0;
        let center = 256 >> (5 - z);
        let pixel = pixels.as_chunks::<4>().0[center * 512 + center];
        assert_eq!(pixel, if z >= 2 { [0, 255, 0, 255] } else { [0; 4] }, "z{z}");
        assert_eq!(request(&r), url);
    }
}
