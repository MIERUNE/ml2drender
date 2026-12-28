use super::*;
use crate::projection::test_crs;

#[test]
fn null_patterns_leave_solid_paint_intact() {
    let mut style = serde_json::json!({"version":8,"sources":{"s":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[-40,-40],[40,-40],[40,40],[-40,40],[-40,-40]]]}}},"layers":[
      {"id":"b","type":"background","paint":{"background-color":"red"}},
      {"id":"f","type":"fill","source":"s","paint":{"fill-color":"blue"}},
      {"id":"l","type":"line","source":"s","paint":{"line-color":"green","line-width":4}}
    ]});
    let draw =
        |s: &serde_json::Value| Renderer::new(&s.to_string(), View::tile(0, 0, 0, 512)).unwrap().render().unwrap();
    let pixels = draw(&style);
    for (i, key) in [
        (0, "background-pattern"),
        (1, "fill-pattern"),
        (1, "fill-outline-color"),
        (2, "line-gradient"),
        (2, "line-pattern"),
    ] {
        style["layers"][i]["paint"][key] = serde_json::Value::Null;
        assert!(draw(&style) == pixels, "{key}");
    }
    style["layers"][2]["paint"] = serde_json::json!({"line-width":0,"line-gap-width":4});
    let zero = draw(&style);
    style["layers"].as_array_mut().unwrap().pop();
    assert!(draw(&style) == zero);
}

#[test]
fn tile_view() {
    let v = View::tile(0, 0, 0, 512);
    assert_eq!((v.center, v.zoom), ([0.0, 0.0], 0.0));
    // 256px tiles sit one zoom level below 512px ones.
    let v = View::tile(1, 1, 0, 256);
    assert_eq!(v.zoom, 0.0);
    assert_eq!(v.center[0], 90.0);
    assert!((v.center[1] - 66.51326).abs() < 1e-5);
}

#[test]
fn zero_exaggeration_leaves_the_background_untouched() {
    let png = encode_png(&[1, 2, 3, 255].repeat(64 * 64), 64, 64).unwrap();
    for method in ["basic", "multidirectional", "standard", "combined", "igor"] {
        let style = serde_json::json!({"version":8,"sources":{"d":{"type":"raster-dem","tileSize":64,"tiles":["/d"]}},
            "layers":[{"id":"h","type":"hillshade","source":"d","paint":{"hillshade-method":method,"hillshade-exaggeration":0}}]});
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 64)).unwrap();
        for req in r.needs() {
            r.provide(&req.url, Some(&png));
        }
        assert!(r.render().unwrap().iter().all(|&b| b == 0), "{method}");
    }
}

#[test]
fn hillshade_requests_dem_and_renders_with_margin() {
    let style = r##"{"version":8,"sources":{"dem":{"type":"raster-dem","tiles":["/dem/{z}/{x}/{y}.png"],"tileSize":64,"maxzoom":10}},"layers":[{"id":"bg","type":"background","paint":{"background-color":"white"}},{"id":"shade","type":"hillshade","source":"dem"}]}"##;
    // A curved elevation surface must produce visible, varying shading. This exercises
    // the entire source/provide/draw path, rather than only the DEM slope calculation.
    let data: Vec<u8> = (0..64)
        .flat_map(|_| {
            (0..64).flat_map(|x| {
                let elevation = (x as f64 / 63.0 * std::f64::consts::PI).sin() * 4000.0;
                let packed = ((elevation + 10000.0) * 10.0).round() as u32;
                [(packed >> 16) as u8, (packed >> 8) as u8, packed as u8, 255]
            })
        })
        .collect();
    let png = encode_png(&data, 64, 64).unwrap();
    for margin in [0, 8] {
        let view = View { margin, ..View::tile(10, 512, 512, 64) };
        let mut renderer = Renderer::new(style, view).unwrap();
        assert!(!renderer.needs().is_empty(), "DEM tiles must be requested");
        for resource in renderer.needs() {
            renderer.provide(&resource.url, Some(&png));
        }
        assert!(renderer.needs().is_empty());
        let rgba = renderer.render().unwrap();
        assert_eq!(rgba.len(), 64 * 64 * 4);
        let center_row = &rgba[32 * 64 * 4..33 * 64 * 4];
        assert!(
            center_row.as_chunks::<4>().0.iter().any(|p| *p != [255; 4]),
            "Hillshade must change the white background"
        );
        assert!(
            center_row.as_chunks::<4>().0.iter().any(|p| p != &center_row[..4]),
            "A curved DEM must have varying shading"
        );
    }
}

#[test]
fn background_only() {
    let style = r##"{"version":8,"sources":{},"layers":[{"id":"bg","type":"background","paint":{"background-color":"#ff0000"}}]}"##;
    let mut r = Renderer::new(
        style,
        View {
            center: [0.0, 0.0],
            zoom: 0.0,
            bearing: 0.0,
            width: 4,
            height: 4,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        },
    )
    .unwrap();
    assert!(r.needs().is_empty());
    let px = r.render().unwrap();
    assert_eq!(&px[..4], &[255, 0, 0, 255]);
}

#[test]
fn solid_background_matches_normal_pass_under_translucent_layers() {
    let mut style = serde_json::json!({
        "version": 8,
        "sources": {"g":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
        "layers": [
            {"id":"base","type":"background","paint":{"background-color":"#123456"}},
            {"id":"wash","type":"background","paint":{"background-opacity":0.4}},
            {"id":"dot","type":"circle","source":"g","paint":{"circle-radius":12,"circle-opacity":0.6,"circle-color":"red"}}
        ]
    });
    let render = |style: &serde_json::Value| {
        let view =
            View { center: [0.0, 0.0], width: 64, height: 64, zoom: 2.0, bearing: 23.0, ..View::tile(0, 0, 0, 512) };
        Renderer::new(&style.to_string(), view).unwrap().render().unwrap()
    };
    let solid = render(&style);
    let pixels = solid.as_chunks::<4>().0;
    assert!(pixels.iter().all(|p| p[3] == 255));
    assert_ne!(pixels[0], pixels[32 * 64 + 32]);
    // A hidden first layer forces the ordinary background draw.
    style["layers"].as_array_mut().unwrap().insert(
        0,
        serde_json::json!({
            "id":"hidden","type":"background","layout":{"visibility":"none"}
        }),
    );
    assert_eq!(solid, render(&style));
}

#[test]
fn line_cache_matches_fresh_after_dpr_round_trip() {
    // At DPR 2 the 5 px line needs triangles. At DPR 1 it uses the segment painter.
    // Cover both the shared painter and per-feature paint, and both bucket creation orders.
    for width in [serde_json::json!(5), serde_json::json!(["get", "w"])] {
        let style = serde_json::json!({
            "version": 8,
            "sources": {"g": {"type": "geojson", "tolerance": 0, "data": {
                "type": "Feature", "properties": {"w":5},
                "geometry": {"type": "LineString", "coordinates": [[-53,-24],[4,32],[-31,7],[47,-28]]}
            }}},
            "layers": [{"id":"l","source":"g","type":"line",
                "layout":{"line-join":"round","line-cap":"round"}, "paint":{"line-width":width}}]
        })
        .to_string();
        let thin = View::tile(0, 0, 0, 512);
        let thick = View { pixel_ratio: 2., ..thin };
        let fresh = Renderer::new(&style, thin).unwrap().render().unwrap();
        assert!(fresh.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
        for first in [thin, thick] {
            let mut renderer = Renderer::new(&style, first).unwrap();
            renderer.render().unwrap();
            renderer.set_view(thick);
            renderer.render().unwrap();
            renderer.set_view(thin);
            let again = renderer.render().unwrap();
            let changed = again.as_chunks::<4>().0.iter().zip(fresh.as_chunks::<4>().0).filter(|(a, b)| a != b).count();
            assert_eq!(changed, 0, "width={width}, initial DPR={}", first.pixel_ratio);
        }
    }
}

#[test]
fn reused_renderer_matches_fresh_renders() {
    // Polygons and round-joined lines over the whole world, so that every tile has buckets.
    let mut features = Vec::new();
    for i in 0..64 {
        let (x, y) = (-178.0 + (i % 8) as f64 * 45.0, -82.0 + (i / 8) as f64 * 21.0);
        features.push(serde_json::json!({"type": "Feature", "properties": {"k": i % 3}, "geometry": {"type": "Polygon", "coordinates": [[[x, y], [x + 40.0, y + 3.0], [x + 15.0, y + 19.0], [x, y]]]}}));
        features.push(serde_json::json!({"type": "Feature", "properties": {"k": i % 3}, "geometry": {"type": "LineString", "coordinates": [[x, y], [x + 50.0, y + 15.0], [x + 10.0, y + 25.0]]}}));
    }
    let style = serde_json::json!({"version": 8, "sprite": "/sprite", "sources": {"g": {"type": "geojson", "maxzoom": 3, "data": {"type": "FeatureCollection", "features": features}}}, "layers": [
        {"id": "f", "type": "fill", "source": "g", "paint": {"fill-color": ["match", ["get", "k"], 0, "#c33", 1, "#3c3", "#33c"], "fill-opacity": 0.7}},
        {"id": "l", "type": "line", "source": "g", "layout": {"line-join": "round", "line-cap": "round"}, "paint": {"line-width": 3}},
        // Shares the fill buckets of "f" (same layout), drawn after another layer.
        {"id": "f2", "type": "fill", "source": "g", "paint": {"fill-color": "#000", "fill-opacity": 0.2}},
        // Line labels depend on the world copy; icon sizes on the sprite's pixel ratio.
        {"id": "s", "type": "symbol", "source": "g", "layout": {"icon-image": "marker", "symbol-placement": "line", "symbol-spacing": 40}},
    ]})
    .to_string();
    let png = encode_png(&[0, 0, 0, 255].repeat(64), 8, 8).unwrap();
    let render = |r: &mut Renderer| {
        for need in r.needs() {
            let ratio = if need.url.contains("@2x") { 2 } else { 1 };
            let json = format!(r#"{{"marker":{{"x":0,"y":0,"width":8,"height":8,"pixelRatio":{ratio}}}}}"#);
            r.provide(&need.url, Some(if need.url.ends_with(".json") { json.as_bytes() } else { &png }));
        }
        assert!(r.needs().is_empty());
        r.render().unwrap()
    };
    // The 64 z3 tiles exceed MAX_CACHED_TILES and are revisited after eviction. z4 views
    // overzoom the same z3 tiles, whose buckets differ by zoom.
    let tile = |z: u8, x: u32, y: u32| View { margin: 16, pixel_ratio: 0.25, ..View::tile(z, x, y, 512) };
    let mut views: Vec<View> = (0..64).map(|i| tile(3, i % 8, i / 8)).collect();
    views.extend((0..16).map(|i| tile(4, 4 + i % 4, 4 + i / 4)));
    views.extend((0..64).map(|i| tile(3, i % 8, i / 8)));
    views.push(View { pixel_ratio: 0.5, ..views[9] });
    views.push(View { pixel_ratio: 2.0, ..views[9] });
    // Another world copy of a cached tile.
    views.push(View { center: [views[9].center[0] + 360.0, views[9].center[1]], ..views[9] });
    let compiled = CompiledStyle::compile(&style).unwrap();
    let mut shared = Renderer::from_style(&compiled, views[0]);
    let mut drawn = 0;
    for (i, &view) in views.iter().enumerate() {
        shared.set_view(view);
        let rgba = render(&mut shared);
        assert_eq!(rgba, render(&mut Renderer::new(&style, view).unwrap()), "view {i}");
        let mut once = Renderer::from_style(&compiled, view);
        once.set_keep_buckets(false);
        assert_eq!(rgba, render(&mut once), "view {i} without keeping buckets");
        drawn += rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0) as usize;
    }
    assert!(drawn > views.len() / 2);
    let src = &shared.sources["g"];
    assert!(src.last_used.borrow().len() <= MAX_CACHED_TILES + 16);
    assert!(src.buckets.borrow().len() <= MAX_CACHED_TILES + 16);
}

#[test]
fn tile_view_margin_changes_nothing() {
    // Overlapping icons of two layers (one with sort keys) around a block of z12 tiles. A tile
    // drawn with its neighbors (a margin) places its labels from them; alone, from its buffer.
    let mut seed = 11u64;
    let mut rand = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let at = |x: f64, y: f64| {
        let n = 4096.0;
        [x / n * 360.0 - 180.0, (std::f64::consts::PI * (1.0 - 2.0 * y / n)).sinh().atan().to_degrees()]
    };
    let features: Vec<_> = (0..900)
        .map(|i| {
            let p = at(2199.0 + rand() * 5.0, 1342.0 + rand() * 5.0);
            let (size, dx, dy) = (1.5 + rand() * 4.5, (rand() - 0.5) * 16.0, (rand() - 0.5) * 6.0);
            serde_json::json!({"type": "Feature", "properties": {"rank": i % 5, "big": i % 7 == 0, "size": size, "offset": [dx, dy]}, "geometry": {"type": "Point", "coordinates": p}})
        })
        .collect();
    let style = serde_json::json!({"version": 8, "sprite": "/sprite", "sources": {"g": {"type": "geojson", "buffer": 512, "data": {"type": "FeatureCollection", "features": features}}}, "layers": [
        {"id": "big", "type": "symbol", "source": "g", "filter": ["get", "big"], "layout": {"icon-image": "marker", "icon-size": ["get", "size"], "icon-offset": ["get", "offset"]}},
        {"id": "small", "type": "symbol", "source": "g", "filter": ["!", ["get", "big"]], "layout": {"icon-image": "marker", "icon-size": ["get", "size"], "icon-offset": ["get", "offset"], "symbol-sort-key": ["get", "rank"]}},
    ]})
    .to_string();
    let png = encode_png(&[0, 0, 0, 255].repeat(64), 8, 8).unwrap();
    let render = |view: View| {
        let mut r = Renderer::new(&style, view).unwrap();
        for need in r.needs() {
            let json = r#"{"marker":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
            r.provide(&need.url, Some(if need.url.ends_with(".json") { json.as_bytes() } else { &png }));
        }
        assert!(r.needs().is_empty());
        r.render().unwrap()
    };
    for (x, y) in (0..16).map(|i| (2200 + i % 4, 1343 + i / 4)) {
        let alone = render(View::tile(12, x, y, 512));
        assert!(alone.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
        for margin in [64, 256] {
            assert!(alone == render(View { margin, ..View::tile(12, x, y, 512) }), "12/{x}/{y} margin {margin}");
        }
    }
}

#[test]
fn reused_renderer_matches_fresh_renders_of_tiles_and_cameras() {
    // Overlapping icons over z1 vector tiles drawn at z3, as tiles and as the same cameras:
    // overzoom slices keep more points for tiles, and their symbol buckets keep the anchors
    // in the buffer.
    let style = r#"{"version":8,"sprite":"/sprite","sources":{"v":{"type":"vector","tiles":["/{z}/{x}/{y}"],"maxzoom":1}},"layers":[{"id":"s","type":"symbol","source":"v","source-layer":"pts","layout":{"icon-image":"marker","icon-size":8}}]}"#;
    let png = encode_png(&[0, 0, 0, 255].repeat(64), 8, 8).unwrap();
    let points: Vec<Vec<[i32; 2]>> = (0..160).map(|i| vec![[(i * 37) % 4096, (i * 53 * 7) % 4096]]).collect();
    let feature = |geometry| mvt::Feature {
        id: None,
        ty: mvt::GeomType::Point,
        properties: Default::default(),
        geometry: mvt::Geometry::from_paths(geometry),
    };
    let tile = mvt::encode(&[mvt::Layer {
        name: "pts".into(),
        extent: 4096,
        features: points.into_iter().map(|p| feature(vec![p])).collect(),
    }]);
    let render = |r: &mut Renderer| {
        for need in r.needs() {
            let json = r#"{"marker":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
            let data = match need.url.as_str() {
                u if u.ends_with(".json") => json.as_bytes(),
                u if u.ends_with(".png") => &png,
                _ => &tile,
            };
            r.provide(&need.url, Some(data));
        }
        assert!(r.needs().is_empty());
        r.render().unwrap()
    };
    let fresh = |view: View| render(&mut Renderer::new(style, view).unwrap());
    let camera = |view: View| View { tiled: false, ..view };
    let (a, b) = (View::tile(3, 1, 1, 512), View::tile(3, 2, 1, 512));
    let mut shared = Renderer::new(style, camera(a)).unwrap();
    let camera_a = render(&mut shared);
    assert_eq!(camera_a, fresh(camera(a)));
    for view in [a, b] {
        shared.set_view(view);
        assert_eq!(render(&mut shared), fresh(view), "{view:?}");
    }
    shared.set_view(a);
    assert_ne!(render(&mut shared), camera_a, "tiles and cameras place the labels differently");
    shared.set_view(camera(a));
    assert_eq!(render(&mut shared), camera_a);
}

#[test]
fn overlapping_fills_match_with_and_without_opaque_pass() {
    use serde_json::json;

    // A hidden shader-blended layer cuts off the opaque pass without
    // drawing any pixels. Compare every opacity combination in style order.
    for flags in 0..16 {
        let mut layers = vec![json!({
            "id": "cutoff", "type": "fill", "source": "g", "layout": {"visibility": "none"}
        })];
        for (i, c) in ["red", "green", "blue", "yellow"].iter().enumerate() {
            let opacity = if flags & (1 << i) == 0 { 1.0 } else { 0.5 };
            let mut paint = json!({
                "fill-color": c, "fill-opacity": opacity, "fill-translate": [8 * i, 6 * i]
            });
            if i == 1 {
                paint["fill-outline-color"] = json!("black");
            }
            layers.push(json!({"id":i.to_string(),"type":"fill","source":"g","paint":paint}));
        }
        let mut style = json!({
            "version": 8,
            "sources": {"g": {"type": "geojson", "data": {
                "type": "Polygon",
                "coordinates": [[[-85,-50],[70,-40],[65,65],[-85,50],[-85,-50]]]
            }}},
            "layers": layers
        });
        for bearing in [0., 17.] {
            let mut render = |blend| {
                style["layers"][0]["paint"] = json!({"fill-layer-blend":blend});
                let mut r = Renderer::new(&style.to_string(), View { bearing, ..View::tile(0, 0, 0, 128) }).unwrap();
                assert_eq!(r.layer_blend(&r.style.layers[0]).in_shader(), blend == "multiply");
                r.render().unwrap()
            };
            let a = render("normal");
            let b = render("multiply");
            assert!(a.iter().any(|&v| v != 0));
            assert!(a == b, "flags {flags} bearing {bearing}");
        }
    }
}

#[test]
fn margin_builds_no_fill_or_line_buckets_for_tiles_with_no_pixel_inside() {
    // A polygon over the whole world, drawn as fill and line (and circles, which are not clipped
    // to tiles): the tiles read only for the margin get no fill or line buckets, and the
    // image is the same as without a margin.
    let style = r##"{"version":8,"sources":{"g":{"type":"geojson","maxzoom":2,"data":{"type":"Feature","properties":{},"geometry":{"type":"Polygon","coordinates":[[[-179,-80],[179,-80],[179,80],[-179,80],[-179,-80]]]}}}},"layers":[{"id":"f","type":"fill","source":"g","paint":{"fill-color":"rgba(200,0,0,0.5)","fill-outline-color":"#000"}},{"id":"l","type":"line","source":"g","paint":{"line-width":4}},{"id":"c","type":"circle","source":"g"}]}"##;
    let view = View::tile(2, 1, 1, 512);
    let render = |margin| {
        let mut r = Renderer::new(style, View { margin, ..view }).unwrap();
        assert!(r.needs().is_empty());
        let rgba = r.render().unwrap();
        let draw_keys =
            [0, 1].map(|i| render::BucketKey::Geometry { layout: r.style.layers[i].layout_group_index(), crs: None });
        let buckets: Vec<_> = r.sources["g"]
            .buckets
            .borrow()
            .iter()
            .map(|((_, canonical, _), b)| {
                let cache = b.borrow();
                (*canonical, draw_keys.map(|key| cache.contains_key(&key)))
            })
            .collect();
        (rgba, buckets)
    };
    let (plain, _) = render(0);
    let (padded, buckets) = render(32);
    assert_eq!(plain, padded);
    // The view's own tile; the others have pixels only in the margin.
    let inside = TileId { z: 2, x: 1, y: 1 };
    assert!(buckets.len() > 1, "the margin reads the neighboring tiles");
    for (tile, present) in buckets {
        assert_eq!(present, [tile == inside; 2], "{tile:?}");
    }
}

#[test]
fn rounded_fills_share_layout_but_keep_distinct_geometry() {
    let style = r#"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Polygon",
            "coordinates":[[[-90,60],[90,60],[90,-60],[-90,-60],[-90,60]]]}}},
            "layers":[
                {"id":"base","source":"g","type":"fill","paint":{"fill-color":"red"}},
                {"id":"rounded","source":"g","type":"fill","paint":{"fill-color":"blue",
                    "fill-rounded-corner-distance":["step",["zoom"],5000000,0.5,0]}}
            ]}"#;
    let view = View { zoom: 0.75, tiled: false, ..View::tile(0, 0, 0, 512) };
    let mut r = Renderer::new(style, view).unwrap();
    assert_eq!(r.style.layers[0].layout_group_index(), r.style.layers[1].layout_group_index());
    let pixels = r.render().unwrap();
    let pixel = |x: usize, y: usize| &pixels[(512 * y + x) * 4..][..4];
    // The tile is still at z0. The blue layer cuts away its corner, revealing red.
    assert_eq!(pixel(48, 82), &[255, 0, 0, 255]);
    assert_eq!(pixel(256, 256), &[0, 0, 255, 255]);
    r.set_keep_buckets(false);
    assert!(r.render().unwrap() == pixels);
    assert!(r.sources["g"].buckets.borrow().values().all(|b| b.borrow().is_empty()));
}

#[test]
fn bearing_filter_tracks_rotation_on_reused_tiles() {
    let style = r#"{"version":8,"sprite":"/sheet","sources":{"s":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
            "layers":[{"id":"i","type":"symbol","source":"s","filter":[">",["bearing"],45],"layout":{"icon-image":"dot"}}]}"#;
    let view = View { width: 128, height: 128, tiled: false, ..View::tile(0, 0, 0, 512) };
    let mut r = Renderer::new(style, view).unwrap();
    r.provide("/sheet.json", Some(br#"{"dot":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
    r.provide("/sheet.png", Some(&encode_png(&[255; 256], 8, 8).unwrap()));
    for (bearing, visible) in [(0., false), (90., true), (-90., false)] {
        r.set_view(View { bearing, ..view });
        assert_eq!(r.render().unwrap().iter().any(|&b| b != 0), visible);
    }
}

#[test]
fn dashed_line_ramping_from_zero_preserves_opaque_background() {
    let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"LineString","coordinates":[[-45,0],[45,0]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"line","source":"g","type":"line","paint":{"line-color":"#000","line-dasharray":[0.2,8],
            "line-width":["interpolate",["exponential",1.4],["zoom"],0.5,0,1,3]}}]}"##;
    let mut view = View::tile(0, 0, 0, 512);
    view.tiled = false;
    view.zoom = 0.99;
    let mut r = Renderer::new(style, view).unwrap();
    let image = r.render().unwrap();
    let pixels = image.as_chunks::<4>().0;
    assert!(pixels.iter().all(|p| p[3] == 255));
    assert!(pixels.iter().any(|p| p[0] < 240));
}

#[test]
fn skipped_rasters_preserve_pending_pixels() {
    use serde_json::json;
    let png = encode_png(&[60, 80, 120, 255].repeat(16), 4, 4).unwrap();
    let render = |projected: bool, extra: Option<J>| {
        let mut style = json!({"version":8,"sources":{
            "i":{"type":"image","url":"/i.png","coordinates":[[-90,60],[90,60],[90,-60],[-90,-60]]}},
            "layers":[{"id":"image","type":"raster","source":"i"}]});
        if let Some(extra) = extra {
            style["layers"].as_array_mut().unwrap().push(extra);
        }
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 64)).unwrap();
        if projected {
            r.set_projected_view(&reproject::ProjectedView {
                projjson: test_crs::projected("Popular Visualisation Pseudo Mercator", test_crs::WGS84, &[]),
                bbox: [-1e7, -1e7, 1e7, 1e7],
                bearing: 0.0,
                width: 64,
                height: 64,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            })
            .unwrap();
        }
        for need in r.needs() {
            r.provide(&need.url, Some(&png));
        }
        r.render().unwrap()
    };
    for projected in [false, true] {
        let expected = render(projected, None);
        assert!(expected.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0));
        for blend in ["normal", "multiply"] {
            for (source, opacity) in [("i", 0.0), ("i", 1e-50), ("missing", 1.0)] {
                let layer = json!({"id":"skip","type":"raster","source":source,
                    "paint":{"raster-opacity":opacity,"raster-layer-blend":blend}});
                assert!(render(projected, Some(layer)) == expected, "{projected} {blend} {source} {opacity}");
            }
        }
    }
}

#[test]
fn fill_opacity_underflow_preserves_every_background_pixel() {
    let render = |opacity: f64| {
        let style = serde_json::json!({"version":8,"sources":{
            "g":{"type":"geojson","data":{"type":"Polygon",
                "coordinates":[[[-60,-60],[60,-60],[60,60],[-60,60],[-60,-60]]]}}
        },"layers":[
            {"id":"bg","type":"background","paint":{"background-color":"#4781ab"}},
            {"id":"f","type":"fill","source":"g","paint":{
                "fill-color":"white","fill-layer-blend":"soft-light","fill-layer-opacity":opacity}}
        ]});
        Renderer::new(&style.to_string(), View::tile(0, 0, 0, 64)).unwrap().render().unwrap()
    };
    let background = render(0.0);
    assert!(render(1.0) != background);
    assert!(render(1e-50) == background);
}

#[test]
fn strict_validation_covers_what_compilation_tolerates() {
    let style = |source: J, color: &str| {
        serde_json::json!({
            "version": 8, "sources": {"s": source},
            "layers": [{"id": "dot", "type": "circle", "source": "s", "paint": {"circle-color": color}}],
        })
        .to_string()
    };
    let data =
        |coordinates: J| serde_json::json!({"type": "geojson", "data": {"type": "Point", "coordinates": coordinates}});
    let point = data(serde_json::json!([0, 0]));
    CompiledStyle::validate(&style(point.clone(), "red")).unwrap();
    let bad = [
        style(point.clone(), "nope"),
        style(data(serde_json::json!([0])), "red"),
        style(serde_json::json!({"type": "geojson"}), "red"),
        style(point, "red").replace(r#""source":"s""#, r#""source":"missing""#),
    ];
    for json in bad {
        assert!(CompiledStyle::validate(&json).is_err(), "{json}");
        CompiledStyle::compile(&json).unwrap();
    }
}
