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

/// One tile layer with a feature for each point.
pub(crate) fn points(layer: &str, points: &[[i32; 2]]) -> Vec<u8> {
    let feature = |(i, &p): (usize, &[i32; 2])| mvt::Feature {
        ty: mvt::GeomType::Point,
        id: Some(mvt::FeatureId::Mvt(i as u64)),
        geometry: mvt::Geometry::from_paths(vec![vec![p]]),
        properties: Properties::default(),
    };
    mvt::encode(&[mvt::Layer {
        name: layer.into(),
        extent: 4096,
        features: points.iter().enumerate().map(feature).collect(),
    }])
}

fn request(r: &Renderer) -> String {
    let needs = r.needs();
    assert_eq!(needs.len(), 1, "{needs:?}");
    needs[0].url.clone()
}

#[test]
fn symbol_queries_keep_original_tile_ids_and_unstyled_properties() {
    let style = json!({
        "version": 8, "sprite": "/sheet",
        "sources": {"s": {"type": "vector", "tiles": ["/{z}/{x}/{y}"], "promoteId":"key"}},
        "layers": [{"id":"icons","type":"symbol","source":"s","source-layer":"p","layout":{"icon-image":"dot"}}]
    });
    let data =
        tile(mvt::GeomType::Point, vec![[2048, 2048]], &[("key", Value::from("poi")), ("name", Value::from("Park"))]);
    let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
    r.provide("/sheet.json", Some(br#"{"dot":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
    r.provide("/sheet.png", Some(&encode_png(&[255; 256], 8, 8).unwrap()));
    r.provide(&request(&r), Some(&data));
    let plain = r.render().unwrap();
    r.enable_feature_queries();
    r.provide(&request(&r), Some(&data));
    assert_eq!(r.render().unwrap(), plain);
    let index = r.take_feature_index().unwrap();
    drop(r);
    let request = json!({"bounds":[256,256,256,256],"filter":["==",["id"],7]});
    let hits: Vec<J> = serde_json::from_str(&index.query_json(&request.to_string()).unwrap()).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["id"], "poi");
    assert_eq!(hits[0]["sourceLayer"], "p");
    assert_eq!(hits[0]["properties"]["name"], "Park");
    assert_eq!(hits[0]["geometry"], json!({"type":"Point","coordinates":[0.,0.]}));
}

#[test]
fn symbol_queries_follow_current_placement_during_fades() {
    let style = json!({
        "version": 8, "sprite":"/sheet",
        "sources":{"s":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
        "layers":[{"id":"poi","type":"symbol","source":"s","minzoom":4,"layout":{"icon-image":"dot"}}]
    });
    let view = View { width: 128, height: 128, tiled: false, ..View::tile(0, 0, 0, 512) };
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    r.enable_feature_queries();
    r.provide("/sheet.json", Some(br#"{"dot":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
    r.provide("/sheet.png", Some(&encode_png(&[255; 256], 8, 8).unwrap()));
    let draw = |r: &mut Renderer, now, visible, hit| {
        let (pixels, _) = r.render_frame_ms(0, Some(now), 100.).unwrap();
        let index = r.take_feature_index().unwrap();
        assert_eq!(pixels[(64 * 128 + 64) * 4 + 3] != 0, visible, "pixels at {now}");
        assert_eq!(index.query_json(r#"{"bounds":[64,64,64,64]}"#).unwrap() != "[]", hit, "query at {now}");
    };
    draw(&mut r, 0., false, false);
    r.set_view(View { zoom: 4., ..view });
    draw(&mut r, 10., false, true);
    draw(&mut r, 60., true, true);
    draw(&mut r, 110., true, true);
    r.set_view(view);
    draw(&mut r, 120., true, false);
    draw(&mut r, 170., true, false);
    draw(&mut r, 230., false, false);
}

#[test]
fn circle_queries_retain_unstyled_attributes_and_exact_ids_only_when_requested() {
    let mut style = json!({"version":8,"sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"]}},
        "layers":[{"id":"dots","type":"circle","source":"s","source-layer":"p"}]});
    let data = mvt::encode(&[mvt::Layer {
        name: "p".into(),
        extent: 4096,
        features: vec![mvt::Feature {
            ty: mvt::GeomType::Point,
            id: Some(mvt::FeatureId::Mvt(u64::MAX)),
            geometry: mvt::Geometry::Point([2048, 2048]),
            properties: Properties::Object(std::sync::Arc::new(
                [("label".into(), Value::from("007"))].into_iter().collect(),
            )),
        }],
    }]);
    let mut renderer = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
    renderer.provide(&request(&renderer), Some(&data));
    let pixels = renderer.render().unwrap();
    assert!(renderer.take_feature_index().is_none());
    renderer.enable_feature_queries();
    renderer.provide(&request(&renderer), Some(&data));
    assert_eq!(renderer.render().unwrap(), pixels);
    let index = renderer.take_feature_index().unwrap();
    assert!(renderer.take_feature_index().is_none());
    style["sources"]["s"]["promoteId"] = json!("label");
    renderer.set_style(&style.to_string()).unwrap();
    assert!(renderer.needs().is_empty());
    renderer.render().unwrap();
    let promoted = renderer.take_feature_index().unwrap();
    drop(renderer);
    let query = |index: &FeatureIndex| {
        let request = json!({"bounds":[256,256,256,256],"filter":["==",["get","label"],"007"]});
        let hits: J = serde_json::from_str(&index.query_json(&request.to_string()).unwrap()).unwrap();
        assert_eq!(hits.as_array().unwrap().len(), 1);
        assert_eq!(hits[0]["properties"], json!({"label":"007"}));
        assert_eq!(hits[0]["sourceLayer"], "p");
        assert_eq!(hits[0]["geometry"], json!({"type":"Point","coordinates":[0.0,0.0]}));
        hits[0]["id"].clone()
    };
    assert_eq!(query(&index), u64::MAX.to_string());
    assert_eq!(query(&promoted), "007");
    let by_id = json!({"bounds":[256,256,256,256],"filter":["==",["id"],"007"]});
    assert_eq!(promoted.query_json(&by_id.to_string()).unwrap(), "[]");
}

#[test]
fn circle_queries_keep_buffered_points_without_drawing_them() {
    let style = json!({
        "version":8, "sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"]}},
        "layers":[{"id":"dots","type":"circle","source":"s","source-layer":"p"}]
    });
    let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
    r.enable_feature_queries();
    let data = tile(mvt::GeomType::Point, vec![[2048, 2048], [4096, 2048]], &[]);
    r.provide(&request(&r), Some(&data));
    let rgba = r.render().unwrap();
    let alpha = |x: usize| rgba[(256 * 512 + x) * 4 + 3];
    assert!(alpha(256) > 0);
    assert_eq!(alpha(511), 0);

    let index = r.take_feature_index().unwrap();
    drop(r);
    let result = index.query_json(r#"{"bounds":[256,256,256,256]}"#).unwrap();
    let hits: Vec<J> = serde_json::from_str(&result).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["geometry"], json!({"type":"MultiPoint","coordinates":[[0.,0.],[180.,0.]]}));
    assert_eq!(index.query_json(r#"{"bounds":[511,256,511,256]}"#).unwrap(), "[]");
}

#[test]
fn point_and_viewport_queries_preserve_paint_order_and_escaped_properties() {
    let top = "駅 \"A\"";
    let properties = json!({"name":"a\nb", "meta":{"labels":["東京", null, true]}});
    let style = json!({
        "version": 8,
        "sources": {"s": {"type":"geojson","data":{
            "type":"Feature","properties":properties,"geometry":{"type":"Point","coordinates":[0,0]}
        }}},
        "layers":[{"id":"base","type":"circle","source":"s"}, {"id":top,"type":"circle","source":"s"}]
    });
    let mut renderer = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
    renderer.enable_feature_queries();
    renderer.render().unwrap();
    let index = renderer.take_feature_index().unwrap();
    // The circle crosses four cells. A point reads one cell, the viewport scans all records.
    let point = index.query_json(r#"{"bounds":[256,256,256,256]}"#).unwrap();
    let all = index.query_json(r#"{"bounds":[0,0,512,512]}"#).unwrap();
    assert_eq!(point, all);
    let hit = |layer: &str| {
        json!({
            "layer":layer, "layerType":"circle", "source":"s", "properties":properties,
            "occurrence":[0,0,0,0,0], "geometry":{"type":"Point","coordinates":[0.0,0.0]}
        })
    };
    assert_eq!(serde_json::from_str::<J>(&all).unwrap(), json!([hit(top), hit("base")]));
    let filtered = json!({"bounds":[0,0,512,512], "layers":[top]});
    let result = index.query_json(&filtered.to_string()).unwrap();
    assert_eq!(serde_json::from_str::<J>(&result).unwrap(), json!([hit(top)]));
}

#[test]
fn constant_fills_keep_tile_order_and_skip_points() {
    let square = |x| {
        json!({"type":"Feature","properties":{"x":x},"geometry":{"type":"Polygon",
        "coordinates":[[[x,-10],[x+10,-10],[x+10,10],[x,10],[x,-10]]]}})
    };
    let point = json!({"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[0,0]}});
    let mut style = json!({"version":8,"sources":{"s":{"type":"geojson","data":{
        "type":"FeatureCollection","features":[point, square(-20), square(10)]}}},
        "layers":[{"id":"area","type":"fill","source":"s","paint":{"fill-opacity":0.5}}]});
    let draw = |style: &J, queryable: bool| {
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
        r.set_keep_buckets(false);
        if queryable {
            r.enable_feature_queries();
        }
        r.render().unwrap()
    };
    let both = draw(&style, false);
    assert!(both == draw(&style, true));
    let alpha = |pixels: &[u8], x: usize| pixels[(256 * 512 + x) * 4 + 3];
    assert!(alpha(&both, 235) > 0 && alpha(&both, 277) > 0);
    style["layers"][0]["filter"] = json!([">", ["get", "x"], 0]);
    let filtered = draw(&style, false);
    assert!(filtered == draw(&style, true));
    assert_eq!(alpha(&filtered, 235), 0);
    assert_eq!(alpha(&filtered, 277), alpha(&both, 277));
}

#[test]
fn fill_queries_rebuild_constant_paint_buckets_on_opt_in() {
    let square = |id, x| {
        json!({"type":"Feature","id":id,"properties":{},"geometry":{"type":"Polygon",
            "coordinates":[[[x,-10],[x+10,-10],[x+10,10],[x,10],[x,-10]]]}})
    };
    let style = json!({"version":8,"sources":{"s":{"type":"geojson","data":{
        "type":"FeatureCollection","features":[square(1,-20), square(2,10)]}}},
        "layers":[{"id":"area","type":"fill","source":"s"}]});
    let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
    let pixels = r.render().unwrap();
    assert!(r.take_feature_index().is_none());
    r.enable_feature_queries();
    assert_eq!(r.render().unwrap(), pixels);
    let index = r.take_feature_index().unwrap();
    for (x, id) in [(235, 1.), (277, 2.)] {
        let request = json!({"bounds":[x,256,x,256]});
        let hits: Vec<J> = serde_json::from_str(&index.query_json(&request.to_string()).unwrap()).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["id"].as_f64(), Some(id));
    }
}

#[test]
fn fill_queries_follow_the_drawn_translation_during_a_transition() {
    let data = json!({"type":"Polygon","coordinates":[[[-3,-3],[3,-3],[3,3],[-3,3],[-3,-3]]]});
    let style = json!({
        "version": 8,
        "sources": {"s": {"type": "geojson", "data": data}},
        "layers": [{"id": "area", "type": "fill", "source": "s", "paint": {
            "fill-translate": [0, 0], "fill-translate-transition": {"duration": 1000}
        }}]
    });
    let view = View { tiled: false, ..View::tile(0, 0, 0, 512) };
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    r.enable_feature_queries();
    r.render().unwrap();
    r.apply_layer_edits([LayerEdit::Paint { id: "area", property: "fill-translate", value: json!([32, 0]) }]).unwrap();
    let mut frames = Vec::new();
    for now in [0., 500., 1000.] {
        let (pixels, pending) = r.render_frame_ms(0, Some(now), 0.).unwrap();
        assert_eq!(pending, now < 1000.);
        frames.push((pixels, r.take_feature_index().unwrap()));
    }
    // Each detached index keeps its own translation after the transition settles.
    for ((pixels, index), center) in frames.iter().zip([256, 272, 288]) {
        for x in [256, 272, 288] {
            let request = json!({"bounds":[x,256,x,256]});
            let hits: Vec<J> = serde_json::from_str(&index.query_json(&request.to_string()).unwrap()).unwrap();
            assert_eq!(hits.len(), usize::from(x == center), "center={center}, x={x}");
            assert_eq!(pixels[(256 * 512 + x) * 4 + 3] > 0, x == center);
        }
    }
}

#[test]
fn fill_queries_clip_buffered_geometry_to_the_owning_tile() {
    check_query_tile_ownership("fill", json!({"fill-antialias":false}), |x| {
        (
            mvt::GeomType::Polygon,
            vec![[x - 256, 1792], [x + 256, 1792], [x + 256, 2304], [x - 256, 2304], [x - 256, 1792]],
        )
    });
}

#[test]
fn line_queries_keep_both_sides_of_the_globe_antimeridian() {
    let style = json!({
        "version": 8, "projection": {"type": "globe"},
        "sources": {"s": {"type": "geojson", "data": {"type":"LineString","coordinates":[[158,0],[185,0]]}}},
        "layers": [{"id": "road", "type": "line", "source": "s", "paint": {"line-width": 4}}]
    });
    let view = View { center: [180., 0.], width: 192, height: 160, tiled: false, ..View::tile(0, 0, 0, 512) };
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    r.enable_feature_queries();
    for (lon, left, right) in [(180., 90, 100), (-180., 90, 100), (165., 110, 121)] {
        r.set_view(View { center: [lon, 0.], ..view });
        let pixels = r.render().unwrap();
        let index = r.take_feature_index().unwrap();
        for x in left..=right {
            assert!(pixels[(80 * 192 + x) * 4 + 3] > 127);
            let query = json!({"bounds":[x,80,x,80]});
            let hits: Vec<J> = serde_json::from_str(&index.query_json(&query.to_string()).unwrap()).unwrap();
            assert_eq!(hits.len(), 1, "lon={lon} x={x}");
        }
    }
}

#[test]
fn line_queries_follow_animated_width_and_offset() {
    let style = json!({
        "version": 8, "transition": {"duration": 1000},
        "sources": {"s": {"type": "geojson", "data": {"type":"LineString","coordinates":[[-20,0],[20,0]]}}},
        "layers": [{"id": "road", "type": "line", "source": "s", "paint": {"line-width": 4, "line-offset": 0}}]
    });
    let view = View { tiled: false, ..View::tile(0, 0, 0, 512) };
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    r.enable_feature_queries();
    r.render().unwrap();
    r.apply_layer_edits([
        LayerEdit::Paint { id: "road", property: "line-width", value: json!(12) },
        LayerEdit::Paint { id: "road", property: "line-offset", value: json!(16) },
    ])
    .unwrap();
    for (now, offset, radius) in [(0., 0, 2), (500., 8, 4), (1000., 16, 6)] {
        let (pixels, pending) = r.render_frame_ms(0, Some(now), 0.).unwrap();
        assert_eq!(pending, now < 1000.);
        let index = r.take_feature_index().unwrap();
        for y in 248..280 {
            let py = y as f64 + 0.5;
            let expected = (py - (256 + offset) as f64).abs() < radius as f64;
            let query = json!({"bounds":[256,py,256,py]});
            assert_eq!(index.query_json(&query.to_string()).unwrap() != "[]", expected, "time={now} y={y}");
            assert_eq!(pixels[(y * 512 + 256) * 4 + 3] >= 128, expected, "time={now} y={y}");
        }
    }
}

#[test]
fn line_queries_clip_buffered_geometry_to_the_owning_tile() {
    check_query_tile_ownership("line", json!({"line-width":16}), |x| {
        (mvt::GeomType::LineString, vec![[x - 256, 2048], [x + 256, 2048]])
    });
}

fn check_query_tile_ownership(kind: &str, paint: J, geometry: impl Fn(i32) -> (mvt::GeomType, Vec<[i32; 2]>)) {
    let style = json!({"version":8,"sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"]}},
        "layers":[{"id":"layer","type":kind,"source":"s","source-layer":"p","paint":paint}]});
    // Both buffered fragments cover the same geometry across the tile boundary.
    // A point selects one owner, while a box across the seam keeps both fragments.
    let view = View {
        width: 128,
        height: 128,
        zoom: 1.,
        center: [0., crate::tile::mercator_lat(0.25)],
        margin: 12,
        pixel_ratio: 1.5,
        tiled: false,
        ..View::tile(0, 0, 0, 512)
    };
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    r.enable_feature_queries();
    for need in r.needs() {
        let (x, side) = match need.url.as_str() {
            "/1/0/0" => (4096, "west"),
            "/1/1/0" => (0, "east"),
            _ => panic!("unexpected tile {}", need.url),
        };
        let (ty, path) = geometry(x);
        let data = tile(ty, path, &[("side", Value::from(side))]);
        r.provide(&need.url, Some(&data));
    }
    for bearing in [0., 32.] {
        r.set_view(View { bearing, ..view });
        let rgba = r.render().unwrap();
        let index = r.take_feature_index().unwrap();
        let query = |x0: f64, x1: f64| {
            let request = json!({"bounds":[x0,64,x1,64]});
            serde_json::from_str::<Vec<J>>(&index.query_json(&request.to_string()).unwrap()).unwrap()
        };
        for (x, side) in [(58., "west"), (70., "east")] {
            let hits = query(x, x);
            assert_eq!(hits.len(), 1, "{hits:?}");
            assert_eq!(hits[0]["properties"]["side"], side);
            assert_eq!(hits[0]["sourceLayer"], "p");
            assert_eq!(hits[0]["layerType"], kind);
            assert_eq!(rgba[(96 * 192 + (1.5 * x) as usize) * 4 + 3], 255);
        }
        assert_eq!(query(58., 70.).len(), 2);
        assert_eq!(query(56., 58.).len(), 1);
    }
}

#[test]
fn query_keeps_matching_ids_from_distinct_tiles() {
    let style = json!({"version":8,"sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"]}},
        "layers":[{"id":"dots","type":"circle","source":"s","source-layer":"p"}]});
    let view = View { width: 1024, height: 1024, zoom: 1., tiled: false, ..View::tile(0, 0, 0, 512) };
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    r.enable_feature_queries();
    let data = tile(mvt::GeomType::Point, vec![[2048, 2048]], &[]);
    for need in r.needs() {
        r.provide(&need.url, Some(&data));
    }
    r.render().unwrap();
    let index = r.take_feature_index().unwrap();
    let hits: Vec<J> = serde_json::from_str(&index.query_json(r#"{"bounds":[0,0,1024,1024]}"#).unwrap()).unwrap();
    assert_eq!(hits.len(), 4);
    assert!(hits.iter().all(|hit| hit["id"].as_f64() == Some(7.)), "{hits:?}");
    let keys: BTreeSet<_> = hits.iter().map(|hit| hit["occurrence"].to_string()).collect();
    assert_eq!(keys.len(), 4);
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
        let layer = layers.iter().next().unwrap();
        assert_eq!(layer.features[0].id.as_ref().unwrap().wire_id(), Some(7));
        let tf = render::TileFeatures { tile: *rt, mask: &render::raster::Mask::empty(), layer, buckets: None };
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
    assert_eq!(
        tiles[0].1.as_ref().unwrap().iter().next().unwrap().features[0].geometry.to_vec(),
        vec![vec![[4096, 4096]]]
    );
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
    let layers = r.place_symbols(&r.ctx(), &mut FrameTiles::default(), false).layers;
    let label = &layers[0].1[0].features[0];
    assert_eq!(label.sort_key(), Some(7.));
    std::assert_matches!(label.f.feature.id, Some(Value::Number(42.)));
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
        let pixels = r.render_frame(0, None).unwrap().0;
        let center = 256 >> (5 - z);
        let pixel = pixels.as_chunks::<4>().0[center * 512 + center];
        assert_eq!(pixel, if z >= 2 { [0, 255, 0, 255] } else { [0; 4] }, "z{z}");
        assert_eq!(request(&r), url);
    }
}

#[test]
fn set_style_reuses_compatible_vector_tiles_and_refetches_expanded_keys() {
    let style_a = json!({
        "version": 8,
        "sources": {"s": {"type": "vector", "url": "/tj.json"}},
        "layers": [{
            "id": "dots", "type": "circle", "source": "s", "source-layer": "p",
            "paint": {
                "circle-radius": 10,
                "circle-color": ["case", ["==", ["get", "a"], 1], "#ff0000", "#000000"]
            }
        }]
    })
    .to_string();
    let style_same_keys = json!({
        "version": 8,
        "sources": {"s": {"type": "vector", "url": "/tj.json"}},
        "layers": [{
            "id": "dots", "type": "circle", "source": "s", "source-layer": "p",
            "paint": {
                "circle-radius": 10,
                "circle-color": ["case", ["==", ["get", "a"], 1], "#00ff00", "#000000"]
            }
        }]
    })
    .to_string();
    let style_new_key = json!({
        "version": 8,
        "sources": {"s": {"type": "vector", "url": "/tj.json"}},
        "layers": [{
            "id": "dots", "type": "circle", "source": "s", "source-layer": "p",
            "paint": {
                "circle-radius": 10,
                "circle-color": ["case", ["==", ["get", "b"], 2], "#0000ff", "#000000"]
            }
        }]
    })
    .to_string();

    let view = View::tile(0, 0, 0, 128);
    let tilejson = br#"{"tiles":["/{z}/{x}/{y}"],"minzoom":0,"maxzoom":0}"#;
    let mvt = tile(mvt::GeomType::Point, vec![[2048, 2048]], &[("a", Value::Number(1.)), ("b", Value::Number(2.))]);

    let mut r = Renderer::new(&style_a, view).unwrap();
    assert_eq!(request(&r), "/tj.json");
    r.provide("/tj.json", Some(tilejson));
    assert_eq!(request(&r), "/0/0/0");
    r.provide("/0/0/0", Some(&mvt));
    assert!(r.needs().is_empty());
    let px_a = r.render().unwrap();
    let center = (64 * 128 + 64) * 4;
    assert_eq!(&px_a[center..center + 4], &[255, 0, 0, 255]);

    // Switching to a style with the same remote TileJSON and covered property keys reuses
    // both the resolved TileJSON and the decoded vector tile without refetching.
    r.set_style(&style_same_keys).unwrap();
    assert!(r.needs().is_empty());
    let px_same = r.render().unwrap();
    assert_eq!(&px_same[center..center + 4], &[0, 255, 0, 255]);

    // Adding a previously omitted property key keeps the resolved TileJSON but refetches the tile.
    r.set_style(&style_new_key).unwrap();
    assert_eq!(request(&r), "/0/0/0");
    r.provide("/0/0/0", Some(&mvt));
    assert!(r.needs().is_empty());
    let px_new = r.render().unwrap();
    assert_eq!(&px_new[center..center + 4], &[0, 0, 255, 255]);

    // Matches a fresh renderer bit for bit.
    let mut fresh = Renderer::new(&style_new_key, view).unwrap();
    assert_eq!(request(&fresh), "/tj.json");
    fresh.provide("/tj.json", Some(tilejson));
    assert_eq!(request(&fresh), "/0/0/0");
    fresh.provide("/0/0/0", Some(&mvt));
    assert_eq!(px_new, fresh.render().unwrap());
}

#[test]
fn set_compiled_style_keeps_runtime_state_only_for_compatible_sources() {
    let style = json!({
        "version":8, "state":{"bg":{"default":"red"}},
        "sources":{"s":{"type":"geojson","data":{"type":"Feature","id":1,"properties":{},
            "geometry":{"type":"Point","coordinates":[0,0]}}}},
        "layers":[
            {"id":"bg","type":"background","paint":{"background-color":["global-state","bg"]}},
            {"id":"dot","type":"circle","source":"s","paint":{
                "circle-color":["coalesce",["feature-state","color"],"red"],"circle-radius":10}}
        ]
    });
    let compiled = CompiledStyle::compile(&style.to_string()).unwrap();
    let mut r = Renderer::from_style(&compiled, View::tile(0, 0, 0, 128));
    r.set_global_state_json(Some(r#"{"bg":"blue"}"#)).unwrap();
    r.set_feature_states_json(Some(r#"[{"source":"s","id":"1","state":{"color":"lime"}}]"#)).unwrap();
    r.set_compiled_style(&compiled);
    let pixels = r.render().unwrap();
    assert_eq!(&pixels[..4], &[0, 0, 255, 255]);
    assert_eq!(pixels.as_chunks::<4>().0[64 * 128 + 64], [0, 255, 0, 255]);

    // Reusing an ID for another source type must not resurrect the old feature state.
    r.set_style(r#"{"version":8,"sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"]}},"layers":[]}"#).unwrap();
    r.set_compiled_style(&compiled);
    let pixels = r.render().unwrap();
    assert_eq!(&pixels[..4], &[0, 0, 255, 255]);
    assert_eq!(pixels.as_chunks::<4>().0[64 * 128 + 64], [255, 0, 0, 255]);
}

#[test]
fn set_style_reuses_sprites_switches_projection_and_is_atomic_on_error() {
    let view = View {
        center: [0., 0.],
        zoom: 0.,
        bearing: 0.,
        width: 128,
        height: 128,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    };
    let mercator = json!({
        "version": 8,
        "sprite": "/sheet",
        "sources": {"g": {"type": "geojson", "data": {"type": "Point", "coordinates": [0, 0]}}},
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "#008000"}},
            {"id": "ic", "type": "symbol", "source": "g", "layout": {"icon-image": "dot"}}
        ]
    })
    .to_string();
    let globe_same_sprite = json!({
        "version": 8,
        "sprite": "/sheet",
        "projection": {"type": "globe"},
        "sources": {"g": {"type": "geojson", "data": {"type": "Point", "coordinates": [0, 0]}}},
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "#008000"}},
            {"id": "ic", "type": "symbol", "source": "g", "layout": {"icon-image": "dot"}}
        ]
    })
    .to_string();

    let sprite_json = br#"{"dot":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
    let sprite_png = encode_png(&[255, 0, 0, 255].repeat(64), 8, 8).unwrap();

    let mut r = Renderer::new(&mercator, view).unwrap();
    r.provide("/sheet.json", Some(sprite_json));
    r.provide("/sheet.png", Some(&sprite_png));
    assert!(r.needs().is_empty());
    let before = r.render().unwrap();

    // Invalid JSON leaves the active style and cached resources intact.
    assert!(r.set_style("{not json").is_err());
    assert!(r.needs().is_empty());
    assert_eq!(r.render().unwrap(), before);

    // Switching to globe with the same sprite keeps the fetched sprite and updates projection.
    r.set_style(&globe_same_sprite).unwrap();
    assert!(r.needs().is_empty());
    let actual_globe = r.render().unwrap();
    let mut fresh_globe = Renderer::new(&globe_same_sprite, view).unwrap();
    fresh_globe.provide("/sheet.json", Some(sprite_json));
    fresh_globe.provide("/sheet.png", Some(&sprite_png));
    let expected_globe = fresh_globe.render().unwrap();
    assert_ne!(before[..4], expected_globe[..4]);
    assert_eq!(actual_globe, expected_globe);

    // Switching back to mercator restores the initial output bit for bit.
    r.set_style(&mercator).unwrap();
    assert!(r.needs().is_empty());
    assert_eq!(r.render().unwrap(), before);
}

#[test]
fn raising_layer_maxzoom_refreshes_overzoom_slices_without_reloading_data() {
    let style = json!({"version":8,"sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"],"maxzoom":0}},
    "layers":[
        {"id":"dots","type":"circle","source":"s","source-layer":"p","maxzoom":1,
         "paint":{"circle-color":"red","circle-radius":5}},
        {"id":"other","type":"circle","source":"s","source-layer":"q"}
    ]});
    let view = View::tile(2, 1, 1, 512);
    let data = tile(mvt::GeomType::Point, vec![[1536, 1536]], &[]);
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    r.provide(&request(&r), Some(&data));
    let initial = r.render().unwrap();
    assert!(initial.iter().all(|b| *b == 0));
    assert!(!r.sources["s"].vector_layers().unwrap().borrow().is_empty());
    assert!(!r.sources["s"].slice_last_used().unwrap().borrow().is_empty());
    r.set_layer_zoom_range("dots", None, None).unwrap();
    assert!(r.sources["s"].slice_last_used().unwrap().borrow().is_empty());
    assert!(r.needs().is_empty());
    assert_eq!(r.render().unwrap().as_chunks::<4>().0[256 * 512 + 256], [255, 0, 0, 255]);
    r.set_layer_zoom_range("dots", None, Some(1.)).unwrap();
    assert!(r.render().unwrap() == initial);
}

#[test]
fn paint_edits_request_discarded_mvt_attributes_once() {
    let mut style = json!({"version":8,"sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"]}},
        "layers":[{"id":"dots","type":"circle","source":"s","source-layer":"p",
        "paint":{"circle-color":"red"}}]});
    let view = View::tile(0, 0, 0, 64);
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    let data = tile(mvt::GeomType::Point, vec![[2048, 2048]], &[("rank", Value::Number(5.))]);
    r.provide(&request(&r), Some(&data));
    let original = r.render().unwrap();
    for rank in [5, 3] {
        let color = json!(["case", ["==", ["get", "rank"], rank], "blue", "red"]);
        r.set_paint_property("dots", "circle-color", color.clone()).unwrap();
        if rank == 5 {
            r.provide(&request(&r), Some(&data));
        }
        assert!(r.needs().is_empty());
        style["layers"][0]["paint"]["circle-color"] = color;
        let mut fresh = Renderer::new(&style.to_string(), view).unwrap();
        fresh.provide(&request(&fresh), Some(&data));
        let actual = r.render().unwrap();
        assert!(actual == fresh.render().unwrap());
        assert_eq!(actual == original, rank == 3);
    }
}

#[test]
fn editing_widens_mvt_key_selection_only_when_needed() {
    let style = json!({"version":8,"sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"],"promoteId":"fid"}},
        "layers":[{"id":"dots","type":"circle","source":"s","source-layer":"p",
        "paint":{"circle-color":["case",["==",["id"],42],"#00ff00","#ff0000"]}}]});
    let view = View::tile(0, 0, 0, 64);
    let compiled = CompiledStyle::compile(&style.to_string()).unwrap();
    let mut r = Renderer::from_style(&compiled, view);
    let data =
        tile(mvt::GeomType::Point, vec![[2048, 2048]], &[("fid", Value::Number(42.)), ("rank", Value::Number(5.))]);
    r.provide(&request(&r), Some(&data));
    let initial = r.render().unwrap();
    assert_eq!(initial.as_chunks::<4>().0[32 * 64 + 32], [0, 255, 0, 255]);
    r.set_filter("dots", json!(["has", "fid"])).unwrap();
    assert!(r.needs().is_empty());
    assert!(r.render().unwrap() == initial);
    for rank in [3, 5] {
        let filter = json!(["==", ["get", "rank"], rank]);
        r.set_filter("dots", filter.clone()).unwrap();
        if rank == 3 {
            assert!(!compiled.sources["s"].requirements["p"].keys.contains("rank"));
            assert!(r.sources["s"].requirements().unwrap()["p"].keys.contains("rank"));
            r.provide(&request(&r), Some(&data));
        }
        assert!(r.needs().is_empty());
        let mut next = style.clone();
        next["layers"][0]["filter"] = filter;
        let mut fresh = Renderer::new(&next.to_string(), view).unwrap();
        fresh.provide(&request(&fresh), Some(&data));
        let actual = r.render().unwrap();
        assert!(actual == fresh.render().unwrap());
        assert_eq!(actual == initial, rank == 5);
    }
}

fn stale(r: &Renderer) -> Vec<String> {
    r.stale().into_iter().map(|n| n.url).collect()
}

#[test]
fn refreshing_a_parent_drops_only_its_slice_tickets() {
    let style = r#"{"version":8,"sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"],"maxzoom":1}},
        "layers":[{"type":"circle","id":"dots","source":"s","source-layer":"p"}]}"#;
    // One view straddles two parents at z1. Both contribute slices at z3.
    let view = View { center: [0., 55.], zoom: 3., tiled: false, ..View::tile(0, 0, 0, 128) };
    let mut r = Renderer::new(style, view).unwrap();
    let bytes = points("p", &[[512, 2560], [3584, 2560]]);
    for need in r.needs() {
        r.provide(&need.url, Some(&bytes));
    }
    r.render().unwrap();
    assert_eq!(r.sources["s"].slice_last_used().unwrap().borrow().len(), 2);
    r.expire();
    assert_eq!(stale(&r), ["/1/0/0", "/1/1/0"]);
    r.provide("/1/0/0", Some(&bytes));
    // Only the eastern parent still has slices from the current frame.
    r.trim_tiles(true);
    assert_eq!(request(&r), "/1/0/0");
    assert_eq!(stale(&r), ["/1/1/0"]);
    r.trim_tiles(false);
    assert!(r.sources["s"].tiled().unwrap().stale_tiles.is_empty());
}

#[test]
fn eviction_removes_expiry_markers_with_their_tiles() {
    let style = r#"{"version":8,"sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"]}},
        "layers":[{"type":"circle","id":"dots","source":"s","source-layer":"p"}]}"#;
    let view = |x| View { pixel_ratio: 0.125, ..View::tile(5, x, 0, 512) };
    let mut r = Renderer::new(style, view(0)).unwrap();
    let bytes = points("p", &[[2048, 2048]]);
    for i in 0..=MAX_CACHED_TILES {
        r.set_view(view(i as u32));
        r.provide(&request(&r), Some(&bytes));
        if i == MAX_CACHED_TILES {
            r.expire();
        }
        r.render().unwrap();
    }
    let src = &r.sources["s"];
    let tiled = src.tiled().unwrap();
    assert_eq!(tiled.tiles.len(), MAX_CACHED_TILES);
    assert_eq!(tiled.stale_tiles.len(), tiled.tiles.len());
    assert!(tiled.tiles.keys().all(|id| tiled.stale_tiles.contains(id)));
}

/// A renderer with refreshed content must match a new one, and must never lose the old picture.
#[test]
fn expired_resources_stay_until_their_replacement_arrives() {
    let layers = json!([
        {"id": "remote", "type": "circle", "source": "v", "source-layer": "p", "paint": {"circle-radius": 12, "circle-color": "red"}},
        {"id": "points", "type": "circle", "source": "g", "paint": {"circle-radius": 6, "circle-color": "blue"}},
        {"id": "picture", "type": "raster", "source": "i", "paint": {"raster-opacity": 0.5}}
    ]);
    let style = json!({
        "version": 8, "layers": layers,
        "sources": {
            "v": {"type": "vector", "url": "/tj"},
            "g": {"type": "geojson", "data": "/points"},
            "i": {"type": "image", "url": "/image", "coordinates": [[0, 60], [60, 60], [60, 0], [0, 0]]}
        }
    })
    .to_string();
    let view = View::tile(0, 0, 0, 128);
    let dot = |x| tile(mvt::GeomType::Point, vec![[x, 2048]], &[]);
    let point = |x: f64| json!({"type": "Point", "coordinates": [x, 0]}).to_string().into_bytes();
    let image = |c: [u8; 4]| encode_png(&c.repeat(16), 4, 4).unwrap();
    let tj = |path: &str| json!({"tiles": [path], "maxzoom": 0}).to_string().into_bytes();
    let load = |files: &[(&str, Vec<u8>)]| {
        let mut r = Renderer::new(&style, view).unwrap();
        while !r.needs().is_empty() {
            for need in r.needs() {
                r.provide(&need.url, Some(&files.iter().find(|(url, _)| *url == need.url).unwrap().1));
            }
        }
        r
    };
    let old = [("/tj", tj("/a")), ("/a", dot(1000)), ("/points", point(-90.0)), ("/image", image([0, 255, 0, 255]))];
    let new = [("/tj", tj("/b")), ("/b", dot(3000)), ("/points", point(90.0)), ("/image", image([9, 9, 9, 255]))];
    let (before, after) = (load(&old).render().unwrap(), load(&new).render().unwrap());
    assert_ne!(before, after);

    let mut r = load(&old);
    assert_eq!(r.render().unwrap(), before);
    assert!(stale(&r).is_empty());
    r.expire();
    assert!(r.needs().is_empty());
    assert_eq!(r.render().unwrap(), before);
    // The document comes first because it can change the tile URLs.
    assert_eq!(stale(&r), ["/image", "/points", "/tj"]);
    r.provide("/tj", Some(&new[0].1));
    assert_eq!(r.render().unwrap(), before);
    assert_eq!(stale(&r), ["/b", "/image", "/points"]);
    for (url, bytes) in &new[1..] {
        r.provide(url, Some(bytes));
        assert!(r.needs().is_empty());
        r.render().unwrap();
    }
    assert!(stale(&r).is_empty());
    assert_eq!(r.render().unwrap(), after);

    // An unchanged document keeps its tiles. A style replacement keeps their age.
    r.expire();
    r.set_style(&style.replace("red", "lime")).unwrap();
    r.provide("/tj", Some(&new[0].1));
    assert!(stale(&r).contains(&"/b".to_owned()));
    // A different grid cannot reuse them.
    r.expire();
    r.provide("/tj", Some(&json!({"tiles": ["/c"], "maxzoom": 0, "scheme": "tms"}).to_string().into_bytes()));
    assert!(r.needs().iter().any(|n| n.url == "/c"));
}

/// A tile that was missing can appear, and one that existed can go away.
#[test]
fn expired_tiles_follow_changes_in_availability() {
    let style = json!({
        "version": 8, "sources": {"r": {"type": "raster", "tiles": ["/{z}/{x}/{y}"], "tileSize": 256}},
        "layers": [{"id": "r", "type": "raster", "source": "r"}]
    });
    let view = View { center: [90.0, 45.0], zoom: 1.0, width: 64, height: 64, ..View::tile(0, 0, 0, 64) };
    let view = View { tiled: false, zoom: 0.0, ..view };
    let png = |c: [u8; 4]| encode_png(&c.repeat(16), 4, 4).unwrap();
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    let pixel = |r: &mut Renderer| r.render().unwrap().as_chunks::<4>().0[32 * 64 + 32];
    let tiles: Vec<String> = r.needs().into_iter().map(|n| n.url).collect();
    for url in &tiles {
        r.provide(url, None);
    }
    r.provide(&request(&r), Some(&png([255, 0, 0, 255])));
    assert_eq!(pixel(&mut r), [255, 0, 0, 255]);
    r.expire();
    let expired = stale(&r);
    assert!(tiles.iter().all(|url| expired.contains(url)) && expired.contains(&"/0/0/0".to_owned()));
    for url in &tiles {
        r.provide(url, Some(&png([0, 0, 255, 255])));
    }
    assert_eq!(pixel(&mut r), [0, 0, 255, 255]);
    r.expire();
    assert_eq!(stale(&r).len(), tiles.len());
    for url in &tiles {
        r.provide(url, None);
    }
    assert_eq!(pixel(&mut r), [255, 0, 0, 255]);
}

/// A missing ancestor between the wanted tile and the one drawn can appear too.
#[test]
fn expired_missing_ancestors_are_requested_again() {
    let style = json!({
        "version": 8, "sources": {"r": {"type": "raster", "tiles": ["/{z}/{x}/{y}"], "tileSize": 64}},
        "layers": [{"id": "r", "type": "raster", "source": "r"}]
    });
    let mut r = Renderer::new(&style.to_string(), View::tile(2, 0, 0, 64)).unwrap();
    let png = |c: [u8; 4]| encode_png(&c.repeat(16), 4, 4).unwrap();
    while let Some(need) = r.needs().first() {
        r.provide(&need.url, (need.url == "/0/0/0").then(|| png([255, 0, 0, 255])).as_deref());
    }
    assert_eq!(r.render().unwrap()[..4], [255, 0, 0, 255]);
    r.expire();
    assert!(stale(&r).contains(&"/1/0/0".to_owned()));
    r.provide("/1/0/0", Some(&png([0, 0, 255, 255])));
    assert_eq!(r.render().unwrap()[..4], [0, 0, 255, 255]);
}

#[test]
fn a_tile_reloaded_for_export_replaces_what_was_built_from_the_last_one() {
    let square = |x: i32| vec![[x, 1024], [x + 512, 1024], [x + 512, 1536], [x, 1536], [x, 1024]];
    for (kind, layer) in [("fill", "p"), ("line", "p"), ("circle", "p")] {
        let paint = json!({format!("{kind}-color"): ["match", ["get", "c"], "a", "red", "blue"]});
        let style = json!({"version":8,"sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"]}},
            "layers":[{"id":"a","type":kind,"source":"s","source-layer":layer,"paint":paint}]})
        .to_string();
        let data = |x: i32, c: &str| tile(mvt::GeomType::Polygon, square(x), &[("c", Value::from(c))]);
        let view = View::tile(0, 0, 0, 256);
        let mut r = Renderer::new(&style, view).unwrap();
        r.provide(&request(&r), Some(&data(512, "a")));
        let old = r.render().unwrap();
        // The export needs layers the style does not use, so the tile is requested again.
        r.set_export_source(Some("s")).unwrap();
        r.provide(&request(&r), Some(&data(2560, "b")));
        r.set_export_source(None).unwrap();
        assert!(r.needs().is_empty());
        let mut fresh = Renderer::new(&style, view).unwrap();
        fresh.provide(&request(&fresh), Some(&data(2560, "b")));
        let expected = fresh.render().unwrap();
        assert!(old != expected);
        assert!(r.render().unwrap() == expected, "{kind}");
    }
}
