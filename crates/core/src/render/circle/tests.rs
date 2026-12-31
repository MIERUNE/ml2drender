use super::CircleDisk;

#[test]
fn circle_stroke_threshold_and_antialiasing_use_css_pixels() {
    let disk = CircleDisk::new(3., 0.009, 0., 2.);
    assert_eq!(disk.edge, None);
    assert_eq!(disk.size, f64::from(3.009f32) * 2.);
    assert_eq!(disk.blur, 0.5 / 3.009);
    let disk = CircleDisk::new(3., 0.01, 0.4, 2.);
    assert_eq!(disk.edge, Some(3. / 3.01));
    assert_eq!(disk.blur, 0.4);
}

#[test]
fn circle_sort_key_orders_overlapping_points_across_tiles() {
    use crate::{Renderer, View};
    use serde_json::json;

    // Longitude zero is a tile boundary. Both rows use the same two tiles but need opposite draw orders.
    let point = |lng: f64, lat: f64, color: &str, rank: i32| {
        json!({
            "type":"Feature", "properties":{"color":color,"rank":rank},
            "geometry":{"type":"Point","coordinates":[lng,lat]}
        })
    };
    let mut style = json!({
        "version":8,
        "sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":[
            point(-0.5, 14., "red", 3), point(0.5, 14., "blue", 2),
            point(-0.5, 6., "red", 0), point(0.5, 6., "blue", 1)
        ]}}},
        "layers":[{"id":"points","source":"s","type":"circle",
            "layout":{"circle-sort-key":["get","rank"]},
            "paint":{"circle-radius":12,"circle-color":["get","color"]}}]
    });
    let view = View { center: [0., 10.], zoom: 2., tiled: false, ..View::tile(0, 0, 0, 128) };
    let render = |style: &serde_json::Value| Renderer::new(&style.to_string(), view).unwrap().render().unwrap();
    let pixels = render(&style);
    let center = |y: usize| &pixels[(128 * y + 64) * 4..][..4];
    assert_eq!(center(41), [255, 0, 0, 255]);
    assert_eq!(center(87), [0, 0, 255, 255]);

    // Picking must return the visible circle first, even when indexed after the draw.
    for defer in [false, true] {
        let mut renderer = Renderer::new(&style.to_string(), view).unwrap();
        renderer.enable_feature_queries();
        if defer {
            renderer.defer_feature_hits();
        }
        let (rgba, _) = renderer.render_frame(0, None).unwrap();
        assert!(rgba == pixels);
        let mut index = renderer.take_feature_index().unwrap();
        assert_eq!(index.awaits_hits(), defer);
        if defer {
            renderer.settle_hits();
            index.complete();
        }
        for (y, colors) in [(41, ["red", "blue"]), (87, ["blue", "red"])] {
            let req = json!({"bounds": [64, y, 64, y]});
            let hits: Vec<serde_json::Value> =
                serde_json::from_str(&index.query_json(&req.to_string()).unwrap()).unwrap();
            assert_eq!(hits.iter().map(|h| &h["properties"]["color"]).collect::<Vec<_>>(), colors);
        }
    }

    // Equal keys preserve the original tile and feature order.
    for feature in style["sources"]["s"]["data"]["features"].as_array_mut().unwrap() {
        feature["properties"]["rank"] = json!(1);
    }
    let tied = render(&style);
    style["layers"][0]["layout"] = json!({});
    assert!(tied == render(&style));
}

#[test]
fn shared_circle_paint_tracks_zoom_and_per_feature_opacity() {
    use crate::{Renderer, View};
    let mut style = serde_json::json!({
        "version":8,
        "sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{"r":4,"a":0.25},"geometry":{"type":"Point","coordinates":[-8,0]}},
            {"type":"Feature","properties":{"r":7,"a":0.75},"geometry":{"type":"Point","coordinates":[8,0]}}
        ]}}},
        "layers":[{"id":"c","source":"s","type":"circle","paint":{
            "circle-radius":["get","r"], "circle-opacity":["get","a"], "circle-color":"#0088ff",
            "circle-stroke-width":["interpolate",["linear"],["zoom"],2,1,3,5],
            "circle-stroke-color":"#ee8800", "circle-stroke-opacity":0.6
        }}]
    });
    let view = |zoom| View { center: [0., 0.], zoom, tiled: false, ..View::tile(0, 0, 0, 256) };
    let mut shared = Renderer::new(&style.to_string(), view(2.)).unwrap();
    let paint = &mut style["layers"][0]["paint"];
    paint["circle-stroke-opacity"] = serde_json::json!(["case", ["has", "r"], 0.6, 0.]);
    paint["circle-stroke-width"][4] = serde_json::json!(["case", ["has", "r"], 1, 0]);
    for z in [2., 2.75, 2.25, 2.] {
        let mut reference = Renderer::new(&style.to_string(), view(z)).unwrap();
        assert!(
            !reference.style.layers[0].paint(crate::expression::style::Paint::CircleStrokeWidth).is_feature_constant()
        );
        shared.set_view(view(z));
        let actual = shared.render().unwrap();
        assert!(actual.iter().any(|&v| v != 0));
        assert!(actual == reference.render().unwrap(), "zoom {z}");
    }
}

#[test]
fn circle_early_cull_matches_full_scan_and_queries() {
    use crate::{Renderer, View};
    let mut features = Vec::new();
    for i in 0..400 {
        let lng = -0.02 + (i % 20) as f64 * 0.002;
        let lat = 51.48 + (i / 20) as f64 * 0.002;
        features.push(serde_json::json!({
            "type": "Feature",
            "id": i + 1,
            "properties": {"c": if i % 2 == 0 { "#e63946" } else { "#1d3557" }, "k": (i * 7) % 13, "z": 0.0},
            "geometry": {"type": "Point", "coordinates": [lng, lat]}
        }));
    }
    features.push(serde_json::json!({
        "type": "Feature",
        "id": 901,
        "properties": {"c": "#2a9d8f", "k": 1, "z": 0.0},
        "geometry": {"type": "MultiPoint", "coordinates": [[-0.015, 51.49], [0.0, 51.5], [0.015, 51.51]]}
    }));
    features.push(serde_json::json!({
        "type": "Feature",
        "id": 902,
        "properties": {"c": "#f4a261", "k": 2, "z": 0.0},
        "geometry": {"type": "LineString", "coordinates": [[-0.01, 51.495], [0.0, 51.5], [0.01, 51.505]]}
    }));
    let fc = serde_json::json!({"type": "FeatureCollection", "features": features});
    let make_style = |radius: serde_json::Value, translate: [f64; 2], anchor: &str| {
        serde_json::json!({
            "version": 8,
            "sources": {"g": {"type": "geojson", "data": fc}},
            "layers": [{
                "id": "pts",
                "type": "circle",
                "source": "g",
                "layout": {"circle-sort-key": ["get", "k"]},
                "paint": {
                    "circle-radius": radius,
                    "circle-stroke-width": 1.5,
                    "circle-color": ["get", "c"],
                    "circle-opacity": 0.7,
                    "circle-stroke-color": "#111111",
                    "circle-translate": translate,
                    "circle-translate-anchor": anchor
                }
            }]
        })
        .to_string()
    };
    let cases = [
        (
            View {
                center: [0.0, 51.5],
                zoom: 14.95,
                bearing: 0.0,
                width: 16,
                height: 128,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            },
            [0.0, 0.0],
            "map",
        ),
        (
            View {
                center: [0.0, 51.5],
                zoom: 14.95,
                bearing: 37.0,
                width: 48,
                height: 96,
                pixel_ratio: 2.0,
                margin: 0,
                tiled: false,
            },
            [18.0, -14.0],
            "map",
        ),
        (
            View {
                center: [0.0, 51.5],
                zoom: 14.95,
                bearing: -52.0,
                width: 48,
                height: 96,
                pixel_ratio: 2.0,
                margin: 0,
                tiled: false,
            },
            [-15.0, 12.0],
            "viewport",
        ),
        (
            View {
                center: [0.0, 51.5],
                zoom: 12.0,
                bearing: 0.0,
                width: 256,
                height: 256,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            },
            [0.0, 0.0],
            "map",
        ),
    ];
    for (i, (view, tr, anchor)) in cases.into_iter().enumerate() {
        let culled_style = make_style(serde_json::json!(4.0), tr, anchor);
        let full_style = make_style(serde_json::json!(["+", 4.0, ["get", "z"]]), tr, anchor);
        let mut culled = Renderer::new(&culled_style, view).unwrap();
        let mut full = Renderer::new(&full_style, view).unwrap();
        culled.enable_feature_queries();
        full.enable_feature_queries();
        let rgba_c = culled.render().unwrap();
        let rgba_f = full.render().unwrap();
        assert!(rgba_c.iter().any(|&b| b != 0), "case {i} should draw visible circles");
        assert_eq!(rgba_c, rgba_f, "case {i} RGBA mismatch");
        let req = serde_json::json!({"bounds": [0.0, 0.0, view.width as f64, view.height as f64]}).to_string();
        let hits_c = culled.take_feature_index().unwrap().query_json(&req).unwrap();
        let hits_f = full.take_feature_index().unwrap().query_json(&req).unwrap();
        assert_eq!(hits_c, hits_f, "case {i} query mismatch");
    }
}
