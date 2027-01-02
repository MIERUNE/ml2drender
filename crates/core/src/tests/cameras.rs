//! Tile views, and cameras that share a renderer.

use super::*;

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
fn xyz_center_preserves_native_latitude_rounding() {
    // These rows expose a one-ULP difference between multiplying by 180 / pi
    // and multiplying by 180 then dividing by pi. Keep Rust's original operation.
    for (z, x, y) in [(14, 8802, 5375), (16, 35208, 21497)] {
        let world_y = (f64::from(y) + 0.5) / f64::from(1 << z);
        let camera = MercatorCamera::checked_tile(z, x, y, 512).unwrap();
        assert_eq!(camera.y, world_y);
        let view = View::tile(z as u8, x, y, 512);
        assert_eq!(view.center[1], tile::mercator_lat(world_y));
        assert_eq!(View::checked_tile(z, x, y, 512), Some(view));
    }
}

#[test]
fn checked_xyz_bounds() {
    let last = (1 << 30) - 1;
    let v = View::checked_tile(30, last, last, 256).unwrap();
    assert!(v.tiled);
    assert_eq!(v.zoom, 29.);
    for (z, x, y, size) in [(31, 0, 0, 1), (32, 0, 0, 1), (1, 2, 0, 1), (0, 0, 1, 1), (0, 0, 0, 0)] {
        assert!(View::checked_tile(z, x, y, size).is_none());
    }
}

#[test]
fn fit_lng_lat_matches_host_cameras() {
    // Reference cameras from the original host formulas. The bindings render these same cases.
    let cases: Vec<serde_json::Value> = serde_json::from_str(include_str!("../../tests/camera-cases.json")).unwrap();
    for case in cases {
        let bbox = serde_json::from_value(case["bbox"].clone()).unwrap();
        let v = View::fit_lng_lat(bbox, case["size"].as_u64().unwrap() as u32).unwrap();
        assert_eq!(case["width"], v.width);
        assert_eq!(case["height"], v.height);
        for i in 0..2 {
            assert!((v.center[i] - case["center"][i].as_f64().unwrap()).abs() < 1e-10, "{bbox:?}");
        }
        assert!((v.zoom - case["zoom"].as_f64().unwrap()).abs() < 1e-10, "{bbox:?}");
        assert!(!v.tiled);
    }
    for bbox in [[0., 86., 1., 90.], [10., 0., 10., 1.], [0., 1., 1., 0.], [180., 0., -180., 1.]] {
        assert!(View::fit_lng_lat(bbox, 256).is_none());
    }
    assert!(View::fit_lng_lat([0., 0., 1., 1.], 0).is_none());
}

/// Mostly two tiles at an odd size, whose short side is exactly n.5. Every binding renders these too,
/// as the platform's math library decides the last bits.
#[test]
fn box_sizes_do_not_depend_on_the_math_library() {
    let cases: Vec<serde_json::Value> = serde_json::from_str(include_str!("../../tests/box-sizes.json")).unwrap();
    for case in cases {
        let bbox: [f64; 4] = serde_json::from_value(case["bbox"].clone()).unwrap();
        let size = case["size"].as_u64().unwrap() as u32;
        let [width, height] = if case["projected"] == true {
            crate::reproject::ProjectedView::fit_size(bbox[2] - bbox[0], bbox[3] - bbox[1], size)
        } else {
            let v = View::fit_lng_lat(bbox, size).unwrap();
            [v.width, v.height]
        };
        assert_eq!(case["width"], width, "{case}");
        assert_eq!(case["height"], height, "{case}");
    }
    for i in 0..4 {
        let mut bbox = [0., 0., 10., 10.];
        bbox[i] = f64::NAN;
        assert!(View::fit_lng_lat(bbox, 256).is_none());
    }
}

#[test]
fn fitted_sides_apply_tolerance_in_css_pixels_without_changing_zoom() {
    // One tile across and two down at z5. The width should round up from 63.5.
    let v = View::fit_lng_lat([-180., 48.92249926375824, -168.75, 61.60639637138627], 127).unwrap();
    assert_eq!((v.width, v.height), (64, 127));
    assert!((v.zoom - (127.0_f64 / 32.0).log2()).abs() < 1e-10);

    // Preserve the scale and round normally outside the 0.001 CSS pixel tolerance.
    for (short, expected) in [(31.4989, 31), (31.4999, 32), (31.5, 32), (31.5001, 32)] {
        for units in [0.125, 8.] {
            let (dx, dy) = (short * units, 63. * units);
            assert_eq!(crate::view::fit_size(dx, dy, 63), (expected, 63, 1. / units));
            assert_eq!(crate::view::fit_size(dy, dx, 63), (63, expected, 1. / units));
        }
    }
}

#[test]
fn projected_camera_uses_css_pixels() {
    use crate::reproject::ProjectedView;

    assert_eq!(ProjectedView::fit_size(2., 1., 5), [5, 3]);
    assert_eq!(ProjectedView::fit_size(1., 100., 5), [1, 5]);
    assert_eq!(ProjectedView::camera_bbox([20., 40.], 1., 0.5, 100, 60), [7.5, 32.5, 32.5, 47.5]);
}

#[test]
fn adjacent_projected_tiles_show_the_same_layer_at_minzoom() {
    let crs = test_crs::projected("Popular Visualisation Pseudo Mercator", test_crs::WGS84, &[]);
    let style = r#"{"version":8,"sources":{},"layers":[
        {"id":"bg","type":"background","minzoom":14,"paint":{"background-color":"red"}}
    ]}"#;
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    let mut draw = |x, scale: f64| {
        let half = 6_378_137.0 * std::f64::consts::PI * scale;
        let grid = reproject::TileMatrixSet::Quad { origin: [-half, half], extent_at_zoom0: 2.0 * half };
        let view = reproject::ProjectedView::tile(&crs, &grid, 14, x, 6455, 512).unwrap();
        r.set_projected_view(&view).unwrap();
        (r.view.zoom, r.render().unwrap()[3])
    };
    // Subtracting the rounded bbox edges puts these neighbors just below and just above z14.
    assert_eq!([draw(1331, 1.0), draw(1332, 1.0)], [(14.0, 255); 2]);
    // A slightly coarser grid really is below minzoom.
    assert_eq!(draw(1332, 1.0 + 1e-8).1, 0);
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
    assert!(src.last_used().unwrap().borrow().len() <= MAX_CACHED_TILES + 16);
    assert!(src.buckets().unwrap().borrow().len() <= MAX_CACHED_TILES + 16);
}

#[test]
fn tile_view_labels_match_across_tile_borders() {
    // Overlapping icons around the border of the z2 tiles 1/1 and 2/1 (and lines with
    // icons along them across it); the GeoJSON tiles' buffer holds them all.
    let mut features = Vec::new();
    for i in 0..120 {
        let (lng, lat) = (((i * 37) % 41) as f64 / 41.0 * 16.0 - 8.0, ((i * 53) % 97) as f64 / 97.0 * 60.0 + 5.0);
        features.push(serde_json::json!({"type": "Feature", "properties": {}, "geometry": {"type": "Point", "coordinates": [lng, lat]}}));
    }
    for i in 0..6 {
        let lat = 10.0 + i as f64 * 10.0;
        features.push(serde_json::json!({"type": "Feature", "properties": {}, "geometry": {"type": "LineString", "coordinates": [[-40.0, lat], [40.0, lat + 3.0]]}}));
    }
    let style = serde_json::json!({"version": 8, "sprite": "/sprite", "sources": {"g": {"type": "geojson", "buffer": 512, "data": {"type": "FeatureCollection", "features": features}}}, "layers": [
        {"id": "lines", "type": "symbol", "source": "g", "filter": ["==", ["geometry-type"], "LineString"], "layout": {"icon-image": "marker", "icon-size": 2, "symbol-placement": "line", "symbol-spacing": 60}},
        {"id": "points", "type": "symbol", "source": "g", "filter": ["==", ["geometry-type"], "Point"], "layout": {"icon-image": "marker", "icon-size": 3}},
    ]})
    .to_string();
    let png = encode_png(&[0, 0, 0, 255].repeat(64), 8, 8).unwrap();
    let render = |tiled: bool, x: u32| {
        let mut r = Renderer::new(&style, View { tiled, ..View::tile(2, x, 1, 512) }).unwrap();
        for need in r.needs() {
            let json = r#"{"marker":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
            r.provide(&need.url, Some(if need.url.ends_with(".json") { json.as_bytes() } else { &png }));
        }
        assert!(r.needs().is_empty());
        r.render().unwrap()
    };
    // Rows where the left tile's last column and the right tile's first column disagree,
    // and rows where a label crosses the border.
    let seam = |tiled: bool| {
        let (left, right) = (render(tiled, 1), render(tiled, 2));
        let row = |rgba: &[u8], y: usize, x: usize| rgba[(y * 512 + x) * 4 + 3] > 0;
        let broken = (0..512).filter(|&y| row(&left, y, 511) != row(&right, y, 0)).count();
        let crossing = (0..512).filter(|&y| row(&left, y, 511) && row(&right, y, 0)).count();
        (broken, crossing)
    };
    let (broken, crossing) = seam(true);
    assert_eq!(broken, 0);
    assert!(crossing > 0);
    // Placed for the view alone (a camera, not a tile), labels are cut at its border.
    assert!(seam(false).0 > 0);
}

#[test]
fn labels_far_from_a_tile_are_skipped_without_a_trace() {
    // Colliding icons on 3 x 3 tiles, some of them drawn much larger than their collision box:
    // the box has the size at the next zoom.
    let mut seed = 5u64;
    let mut rand = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let features: Vec<_> = (0..300)
        .map(|i| {
            let (x, y) = (200.0 + rand() * 3.0, 119.0 + rand() * 3.0);
            let lat = (std::f64::consts::PI * (1.0 - 2.0 * y / 256.0)).sinh().atan().to_degrees();
            let point = serde_json::json!({"type": "Point", "coordinates": [x / 256.0 * 360.0 - 180.0, lat]});
            serde_json::json!({"type": "Feature", "properties": {"kind": i % 9, "large": 12}, "geometry": point})
        })
        .collect();
    let sources = serde_json::json!({"g": {"type": "geojson", "buffer": 512, "data": {"type": "FeatureCollection", "features": features}}});
    let layer = |id: &str, filter: serde_json::Value, size: serde_json::Value| serde_json::json!({"id": id, "type": "symbol", "source": "g", "filter": filter, "layout": {"icon-image": "marker", "icon-size": size}});
    let shrinking = serde_json::json!(["interpolate", ["linear"], ["zoom"], 7, ["get", "large"], 8, 1]);
    let style = serde_json::json!({"version": 8, "sprite": "/sprite", "sources": sources, "layers": [
        layer("small", serde_json::json!([">", ["get", "kind"], 1]), serde_json::json!(3)),
        layer("large", serde_json::json!(["==", ["get", "kind"], 0]), serde_json::json!(6)),
        layer("shrinking", serde_json::json!(["==", ["get", "kind"], 1]), shrinking),
    ]})
    .to_string();
    let png = encode_png(&[0, 0, 0, 100].repeat(64), 8, 8).unwrap();
    // Feature queries read the placement of all labels, so nothing is skipped.
    let render = |view: View, all: bool| {
        let mut r = Renderer::new(&style, view).unwrap();
        if all {
            r.enable_feature_queries();
        }
        for need in r.needs() {
            let json = r#"{"marker":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
            r.provide(&need.url, Some(if need.url.ends_with(".json") { json.as_bytes() } else { &png }));
        }
        assert!(r.needs().is_empty());
        let attempts = || {
            let mut n = 0;
            crate::cache_profile::record(|w| n = w.placement_attempts);
            n
        };
        let before = attempts();
        let rgba = r.render().unwrap();
        (rgba, attempts() - before)
    };
    for (x, y, bearing) in [(201, 120, 0.0), (200, 120, 0.0), (201, 121, 30.0)] {
        let view = View { bearing, ..View::tile(8, x, y, 256) };
        let ((skipping, some), (complete, every)) = (render(view, false), render(view, true));
        assert!(skipping.iter().any(|&v| v > 0));
        assert_eq!(skipping, complete, "tile {x}/{y}, bearing {bearing}");
        assert!(some * 4 < every * 3, "{some} of {every} labels placed");
    }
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
fn tile_view_line_center_labels_may_cross_the_border() {
    // An icon at the center of a line across the border of the z2 tiles 1/1 and 2/1 (0°).
    // Native keeps `line` labels inside the tile, not `line-center` ones: the icon is drawn,
    // cut at the border, in both tiles.
    let line = serde_json::json!({"type": "LineString", "coordinates": [[-6.0, 40.0], [6.0, 40.0]]});
    let style = serde_json::json!({"version": 8, "sprite": "/sprite", "sources": {"g": {"type": "geojson", "data": line}}, "layers": [
        {"id": "s", "type": "symbol", "source": "g", "layout": {"icon-image": "marker", "icon-size": 3, "symbol-placement": "line-center"}},
    ]})
    .to_string();
    let png = encode_png(&[0, 0, 0, 255].repeat(64), 8, 8).unwrap();
    for x in [1, 2] {
        let mut r = Renderer::new(&style, View::tile(2, x, 1, 512)).unwrap();
        for need in r.needs() {
            let json = r#"{"marker":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
            r.provide(&need.url, Some(if need.url.ends_with(".json") { json.as_bytes() } else { &png }));
        }
        let rgba = r.render().unwrap();
        let edge = if x == 1 { 511 } else { 0 };
        assert!((0..512).any(|y| rgba[(y * 512 + edge) * 4 + 3] > 0), "tile 2/{x}/1");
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
fn camera_round_trip_matches_fresh_renders() {
    use crate::projection::test_crs;
    use serde_json::json;

    // Keep the same source and layout across the antimeridian. The two sides
    // of the seam have different shapes so stale geometry is visible.
    let mut style = json!({
        "version": 8,
        "sources": {"s": {"type":"geojson", "data": {
            "type":"MultiPolygon", "coordinates":[
                [[[160,62],[180,62],[180,83],[160,62]]],
                [[[-180,65],[-154,72],[-174,82],[-180,65]]]
            ]
        }}},
        "layers": [
            {"id":"land","type":"fill","source":"s","paint":{"fill-color":"red"}},
            {"id":"border","type":"line","source":"s","paint":{"line-color":"blue","line-width":2}}
        ]
    });
    let a = View {
        center: [176., 72.],
        zoom: 1.,
        bearing: 0.,
        width: 192,
        height: 144,
        pixel_ratio: 2.,
        margin: 17,
        tiled: false,
    };
    let b = View { center: [-173., 78.], bearing: 37., ..a };
    let check = |name: &str, style: &str, set: &dyn Fn(&mut Renderer, bool)| {
        let fresh = |at_b| {
            let mut r = Renderer::new(style, if at_b { b } else { a }).unwrap();
            set(&mut r, at_b);
            let image = r.render().unwrap();
            assert!(image.as_chunks::<4>().0.iter().any(|px| px[0] > 0), "{name}: missing fill");
            assert!(image.as_chunks::<4>().0.iter().any(|px| px[2] > 0), "{name}: missing line");
            image
        };
        let (first, second) = (fresh(false), fresh(true));
        assert!(first != second, "{name}: the camera change must affect visible pixels");
        let mut reused = Renderer::new(style, a).unwrap();
        for (step, at_b, expected) in [("A", false, &first), ("B", true, &second), ("back to A", false, &first)] {
            set(&mut reused, at_b);
            let actual = reused.render().unwrap();
            assert_eq!(actual.len(), expected.len(), "{name} at {step}");
            if let Some(i) = actual.iter().zip(expected).position(|(x, y)| x != y) {
                panic!("{name} at {step}: byte {i} was {}, expected {}", actual[i], expected[i]);
            }
        }
    };
    let move_camera = |r: &mut Renderer, at_b| r.set_view(if at_b { b } else { a });
    check("Mercator", &style.to_string(), &move_camera);
    let mut ortho = reproject::ProjectedView::fit(
        &test_crs::projected("Orthographic", test_crs::WGS84, &[("Latitude of natural origin", 90.)]),
        [-4e6, -4e6, 4e6, 4e6],
        192,
        2.,
        17,
    );
    let north = ortho.clone();
    ortho.bearing = b.bearing;
    // Move the triangles from the polar disk to the horizon. Reusing
    // geometry from the first projection changes coverage at the limb.
    ortho.projjson = test_crs::projected("Orthographic", test_crs::WGS84, &[("Latitude of natural origin", 15.)]);
    ortho.bbox = [-4e6, 0., 4e6, 8e6];
    check("Orthographic", &style.to_string(), &|r, at_b| {
        r.set_projected_view(if at_b { &ortho } else { &north }).unwrap();
    });
    style["projection"] = json!({"type":"globe"});
    check("Globe", &style.to_string(), &move_camera);
}

/// Each copy of the world needs its own mesh in perspective, so the order of the copies must not matter.
#[test]
fn a_tilted_map_fills_a_shape_in_the_second_copy_of_the_world() {
    let line = serde_json::json!([[-130.91291062362274, -62.51527903508152], [0., 0.], [-132.2788369773651, 0.]]);
    let style = serde_json::json!({
        "version": 8, "sources": {"s": {"type": "geojson", "data": {"type": "LineString", "coordinates": line}}},
        "layers": [{"id": "f", "type": "fill", "source": "s", "paint": {"fill-color": "#f0a", "fill-antialias": false}}]
    });
    let view = View {
        center: [-158.0765977466316, 0.],
        zoom: 0.,
        bearing: 129.20963916643507,
        width: 60,
        height: 60,
        tiled: false,
        ..View::tile(0, 0, 0, 60)
    };
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    assert!(r.set_pitch(45.));
    let pixels = r.render().unwrap();
    let filled = pixels.as_chunks::<4>().0.iter().filter(|p| p[3] == 255).count();
    assert!(filled > 250, "{filled}");
}

/// A view of a red and blue pattern in a polygon that reaches `[west, south, east, north]` degrees from the center.
fn draw_stripes(
    layer: &serde_json::Value,
    [west, south, east, north]: [f64; 4],
    (zoom, pitch, [x, y], pixel_ratio): (f64, f64, [f64; 2], f64),
) -> Vec<u8> {
    let row: Vec<u8> = (0..32).flat_map(|x| if x < 16 { [255, 0, 0, 255] } else { [0, 0, 255, 255] }).collect();
    // Another color in a corner tells up from down.
    let png = [row.repeat(20), [0, 0, 255, 255].repeat(32 * 12)].concat();
    let png = encode_png(&png, 32, 32).unwrap();
    let (w, s, e, n) = (x - west, y - south, x + east, y + north);
    let style = serde_json::json!({
        "version": 8, "sprite": "/sprite",
        "sources": {"s": {"type": "geojson", "data": {"type": "Polygon",
            "coordinates": [[[w, s], [e, s], [e, n], [w, n], [w, s]]]}}},
        "layers": [layer]
    });
    let view = View {
        center: [x, y],
        zoom,
        bearing: 20.,
        width: 256,
        height: 256,
        pixel_ratio,
        tiled: false,
        ..View::tile(0, 0, 0, 256)
    };
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    assert!(r.set_pitch(pitch));
    for need in r.needs() {
        let json = br#"{"stripe":{"x":0,"y":0,"width":32,"height":32,"pixelRatio":1}}"#;
        r.provide(&need.url, Some(if need.url.ends_with(".json") { json } else { &png }));
    }
    r.render().unwrap()
}

/// The background has the same pattern, but finds the place on the ground for every pixel.
#[test]
fn a_tilted_map_shows_the_same_pattern_in_shapes_as_in_the_background() {
    let fill = serde_json::json!({"id": "f", "type": "fill", "source": "s",
        "paint": {"fill-pattern": "stripe", "fill-antialias": false}});
    let background = serde_json::json!({"id": "b", "type": "background", "paint": {"background-pattern": "stripe"}});
    for (zoom, pitch, center, ratio) in [
        (3.4, 45., [0., 0.], 1.),
        (3.4, 50., [30., 20.], 2.),
        (4.4, 60., [-175., -10.], 1.),
        (6.8, 60., [100., 30.], 1.),
        (4., 0.5, [12., 40.], 1.),
        (16.3, 50., [139.7, 35.6], 1.),
        (20.6, 60., [-122.4, 37.8], 1.),
    ] {
        // Some corners are behind the camera.
        let [a, b] = [&fill, &background].map(|l| draw_stripes(l, [90., 30., 90., 40.], (zoom, pitch, center, ratio)));
        let pixels = || a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0).filter(|(a, _)| a[3] == 255);
        let other = pixels().filter(|(a, b)| (a[0] > a[2]) != (b[0] > b[2])).count();
        assert!(pixels().count() > a.len() / 4 * 9 / 10);
        assert!(other < 20, "{other} pixels differ at zoom {zoom}");
    }
}

#[test]
fn outlines_of_a_tilted_map_continue_the_pattern_of_the_background() {
    let fill = |antialias: bool| {
        serde_json::json!({"id": "f", "type": "fill", "source": "s",
            "paint": {"fill-pattern": "stripe", "fill-antialias": antialias}})
    };
    let background = serde_json::json!({"id": "b", "type": "background", "paint": {"background-pattern": "stripe"}});
    for (zoom, pitch, center, ratio) in [
        (3.4, 45., [0., 0.], 1.),
        (4.4, 60., [-170., -10.], 1.),
        (6.8, 60., [100., 30.], 1.),
        (5.2, 50., [20., 12.], 2.),
    ] {
        // The far edge is in view.
        let d = 360. / 2f64.powf(zoom);
        let [with, without, below] = [fill(true), fill(false), background.clone()]
            .map(|layer| draw_stripes(&layer, [d, d * 0.3, d, d * 0.4], (zoom, pitch, center, ratio)));
        let [with, without, below] = [&with, &without, &below].map(|picture| picture.as_chunks::<4>().0);
        let red = |c: &[u8; 4]| c[0] > c[2];
        let outline = || with.iter().zip(without).zip(below).filter(|((a, b), _)| a != b && a[3] > 100);
        let other = outline().filter(|((a, _), c)| red(a) != red(c)).count();
        assert!(outline().count() > 100);
        assert!(other <= 12, "{other} of {} pixels differ at zoom {zoom}", outline().count());
    }
}
