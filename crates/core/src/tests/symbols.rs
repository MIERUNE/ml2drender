use super::*;
use crate::camera::synthetic_glyph_range;
use crate::projection::test_crs;

#[test]
fn is_supported_script_applies_to_filters_paint_and_symbol_layout() {
    let view = View {
        center: [0.0, 0.0],
        zoom: 0.0,
        bearing: 0.0,
        width: 64,
        height: 64,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    // Filter + PropertyPlan paint: Devanagari is unsupported (filtered out / painted blue),
    // Arabic is supported (kept / painted red).
    let filter_style = serde_json::json!({
        "version": 8,
        "sources": {"g": {"type": "geojson", "data": {"type": "FeatureCollection", "features": [
            {"type": "Feature", "properties": {"name": "देवनागरी"}, "geometry": {"type": "Point", "coordinates": [-10, 0]}},
            {"type": "Feature", "properties": {"name": "سلام۳۹"}, "geometry": {"type": "Point", "coordinates": [10, 0]}}
        ]}}},
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "#000000"}},
            {"id": "c", "type": "circle", "source": "g",
                "filter": ["is-supported-script", ["get", "name"]],
                "paint": {"circle-radius": 8, "circle-color": "#ff0000"}}
        ]
    });
    let mut r = Renderer::new(&filter_style.to_string(), view).unwrap();
    let rgba = r.render().unwrap();
    fn px(buf: &[u8], x: usize, y: usize) -> &[u8] {
        &buf[(y * 64 + x) * 4..][..4]
    }
    // Left point (-10, 0) was filtered out; right point (10, 0) was kept.
    assert_eq!(px(&rgba, 18, 32)[0], 0);
    assert_eq!(px(&rgba, 46, 32)[0], 255);

    // Line paint via PropertyPlan: supported -> red, unsupported -> blue.
    let line_style = serde_json::json!({
        "version": 8,
        "sources": {"g": {"type": "geojson", "data": {"type": "FeatureCollection", "features": [
            {"type": "Feature", "properties": {"name": "देवनागरी"}, "geometry": {"type": "LineString", "coordinates": [[-15, 10], [15, 10]]}},
            {"type": "Feature", "properties": {"name": "سلام۳۹"}, "geometry": {"type": "LineString", "coordinates": [[-15, -10], [15, -10]]}}
        ]}}},
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "#000000"}},
            {"id": "l", "type": "line", "source": "g",
                "paint": {
                    "line-width": 6,
                    "line-color": ["case", ["is-supported-script", ["get", "name"]], "#ff0000", "#0000ff"]
                }}
        ]
    });
    let mut r = Renderer::new(&line_style.to_string(), view).unwrap();
    let rgba = r.render().unwrap();
    let has_red = rgba.as_chunks::<4>().0.iter().any(|p| p[0] > 200 && p[2] < 20);
    let has_blue = rgba.as_chunks::<4>().0.iter().any(|p| p[2] > 200 && p[0] < 20);
    assert!(has_red && has_blue, "line paint should distinguish supported and unsupported scripts");

    // Symbol text-field: unsupported Devanagari falls back to ASCII, so glyph discovery asks
    // for 0-255.pbf instead of 2304-2559.pbf.
    let symbol_style = serde_json::json!({
        "version": 8,
        "glyphs": "local://glyphs/{fontstack}/{range}.pbf",
        "sources": {"g": {"type": "geojson", "data": {"type": "FeatureCollection", "features": [
            {"type": "Feature", "properties": {"name": "देवनागरी"}, "geometry": {"type": "Point", "coordinates": [0, 0]}}
        ]}}},
        "layers": [{
            "id": "s", "type": "symbol", "source": "g",
            "layout": {
                "text-field": ["case", ["is-supported-script", ["get", "name"]], ["get", "name"], "Fallback"],
                "text-font": ["Noto Sans Regular"]
            }
        }]
    });
    let r = Renderer::new(&symbol_style.to_string(), view).unwrap();
    let urls: Vec<_> = r.needs().into_iter().map(|n| n.url).collect();
    assert_eq!(urls, vec!["local://glyphs/Noto Sans Regular/0-255.pbf"]);
}

#[test]
fn sprite_requests_follow_density_not_exact_pixel_ratio() {
    let style = r#"{"version":8,"sprite":"/sheet","sources":{},"layers":[{"id":"b","type":"background","paint":{"background-pattern":"red"}}]}"#;
    let view = View::tile(0, 0, 0, 128);
    let mut r = Renderer::new(style, View { pixel_ratio: 2., ..view }).unwrap();
    assert_eq!(r.needs().len(), 2);
    r.provide("/sheet@2x.json", Some(br#"{"red":{"x":0,"y":0,"width":4,"height":4,"pixelRatio":2}}"#));
    r.set_view(View { pixel_ratio: 1.25, ..view });
    assert_eq!(r.needs(), [Resource { url: "/sheet@2x.png".into() }]);
    r.provide("/sheet@2x.png", Some(&encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap()));
    for pixel_ratio in [1.5, 2.] {
        r.set_view(View { pixel_ratio, ..view });
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap().as_chunks::<4>().0.contains(&[255, 0, 0, 255]));
    }
    r.set_view(view);
    let mut urls: Vec<_> = r.needs().into_iter().map(|resource| resource.url).collect();
    urls.sort();
    assert_eq!(urls, ["/sheet.json", "/sheet.png"]);
}

#[test]
fn background_pattern_resolves_the_first_available_sprite() {
    let style = r#"{"version":8,"sprite":"/sheet","sources":{},"layers":[{"type":"background","id":"b","paint":{"background-pattern":["coalesce",["image","absent"],["image","red"],["image","missing"]]}}]}"#;
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 128)).unwrap();
    r.provide("/sheet.json", Some(br#"{"red":{"x":0,"y":0,"width":4.0,"height":4.0,"pixelRatio":1}}"#));
    r.provide("/sheet.png", Some(&encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap()));
    assert!(r.needs().is_empty());
    assert!(r.render().unwrap().as_chunks::<4>().0.contains(&[255, 0, 0, 255]));
}

#[test]
fn projected_symbol_cache_tracks_output_density_when_the_picture_is_downscaled() {
    let style = r#"{"version":8,"sprite":"/sheet","sources":{"g":{"type":"geojson","data":{"type":"Point","coordinates":[0,84]}}},"layers":[{"id":"marker","source":"g","type":"symbol","layout":{"icon-image":"red"}}]}"#;
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 64)).unwrap();
    let view = reproject::ProjectedView {
        projjson: test_crs::projected("Orthographic", test_crs::WGS84, &[("Latitude of natural origin", 90.)]),
        bbox: [-900000., -900000., 900000., 900000.],
        bearing: 0.,
        width: 96,
        height: 96,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    };
    r.set_projected_view(&view).unwrap();
    assert!(r.transform.pixel_ratio < view.pixel_ratio);
    r.provide("/sheet.json", Some(br#"{"red":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
    r.provide("/sheet.png", Some(&encode_png(&[255, 0, 0, 255].repeat(64), 8, 8).unwrap()));
    let img = r.render_frame(0, None).unwrap().0;
    assert!(img.as_chunks::<4>().0.contains(&[255, 0, 0, 255]));
    let mut found = false;
    for buckets in r.sources["g"].buckets.borrow().values() {
        for key in buckets.borrow().keys() {
            if let render::BucketKey::Symbol { pixel_ratio, .. } = key {
                found = true;
                assert_eq!(f64::from_bits(*pixel_ratio), view.pixel_ratio);
            }
        }
    }
    assert!(found);
}

#[test]
fn empty_projected_view_preserves_the_active_sprite_density() {
    let style = r#"{"version":8,"sprite":"/sheet","sources":{},"layers":[{"id":"b","type":"background","paint":{"background-pattern":"red"}}]}"#;
    let crs = test_crs::projected("Orthographic", test_crs::WGS84, &[]);
    let png = encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap();
    for (ratio, suffix, other) in [(1., "", 2.), (2., "@2x", 1.)] {
        let view = View { pixel_ratio: ratio, tiled: false, ..View::tile(0, 0, 0, 64) };
        let mut r = Renderer::new(style, view).unwrap();
        r.provide(
            &format!("/sheet{suffix}.json"),
            Some(br#"{"red":{"x":0,"y":0,"width":4,"height":4,"pixelRatio":1}}"#),
        );
        r.provide(&format!("/sheet{suffix}.png"), Some(&png));
        let first = r.render().unwrap();
        assert!(first.as_chunks::<4>().0.contains(&[255, 0, 0, 255]));
        let empty = reproject::ProjectedView {
            projjson: crs.clone(),
            bbox: [9e6, 9e6, 10e6, 10e6],
            bearing: 0.,
            width: 64,
            height: 64,
            pixel_ratio: other,
            margin: 0,
            tiled: false,
        };
        r.set_projected_view(&empty).unwrap();
        assert!(r.needs().is_empty());
        let blank = r.render().unwrap();
        assert_eq!(blank.len(), (64 * other as usize).pow(2) * 4);
        assert!(blank.iter().all(|&byte| byte == 0));
        r.set_view(view);
        assert!(r.needs().is_empty());
        assert_eq!(r.render().unwrap(), first);

        // Even a style change while the view is empty must leave the
        // new sprite sources aligned with the last usable camera.
        r.set_projected_view(&empty).unwrap();
        r.set_style(&style.replace("/sheet", "/new")).unwrap();
        r.set_view(view);
        let urls: Vec<_> = r.needs().into_iter().map(|need| need.url).collect();
        assert_eq!(urls, [format!("/new{suffix}.json"), format!("/new{suffix}.png")]);
    }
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

fn point_symbol_renderer(layout: serde_json::Value, paint: serde_json::Value) -> Renderer {
    let style = serde_json::json!({"version":8,"sprite":"/sheet","glyphs":"/glyphs/{fontstack}/{range}",
        "sources":{"s":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
        "layers":[{"id":"i","type":"symbol","source":"s","layout":layout,"paint":paint}]});
    let view = View { zoom: 0.75, bearing: 90., width: 128, height: 128, tiled: false, ..View::tile(0, 0, 0, 512) };
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    r.provide("/sheet.json", Some(br#"{"bar":{"x":0,"y":0,"width":16,"height":8,"pixelRatio":1}}"#));
    r.provide("/sheet.png", Some(&encode_png(&[255; 512], 16, 8).unwrap()));
    // A blank 4x4 glyph with a 24-unit advance. Only the fitted icon contributes pixels.
    if r.needs().iter().any(|n| n.url == "/glyphs/Test/0-255") {
        let mut glyph = vec![10, 116, 26, 114, 8, 65, 18, 100];
        glyph.extend([0; 100]);
        glyph.extend([24, 4, 32, 4, 40, 0, 48, 8, 56, 24]);
        r.provide("/glyphs/Test/0-255", Some(&glyph));
    }
    r
}

fn point_symbol_pixels(layout: serde_json::Value, paint: serde_json::Value) -> Vec<u8> {
    let mut r = point_symbol_renderer(layout, paint);
    let pixels = r.render().unwrap();
    assert!(pixels.iter().any(|&v| v != 0));
    pixels
}

#[test]
fn collision_grid_follows_bucket_retention() {
    let mut r = point_symbol_renderer(serde_json::json!({"icon-image":"bar"}), serde_json::json!({}));
    let reference = r.render().unwrap();
    assert!(reference.as_chunks::<4>().0.iter().any(|px| px[3] != 0));
    assert!(r.collision.borrow().is_some());

    r.set_keep_buckets(false);
    for _ in 0..3 {
        assert!(r.render().unwrap() == reference);
        assert!(r.collision.borrow().is_none());
        r.trim_tiles(false);
    }
    r.set_keep_buckets(true);
    assert!(r.render().unwrap() == reference);
    assert!(r.collision.borrow().is_some());
}

#[test]
fn fitted_icon_follows_variable_text_anchor() {
    use serde_json::json;
    let render = |rotation, translation, icon_translation| {
        point_symbol_pixels(
            json!({"icon-image":"bar","icon-text-fit":"both","icon-rotation-alignment":"viewport",
            "text-field":"A","text-font":["Test"],"text-variable-anchor":["left"],"text-rotation-alignment":rotation}),
            json!({"text-translate":[translation,0],"text-translate-anchor":"viewport","icon-translate":[icon_translation,0]}),
        )
    };
    let reference = render("map", 12, 0);
    assert!(reference != render("viewport", 12, 0));
    let untranslated = render("map", 0, 0);
    for (before, after) in untranslated.as_chunks::<512>().0.iter().zip(reference.as_chunks::<512>().0) {
        assert_eq!(&before[..116 * 4], &after[12 * 4..]);
    }
    assert!(reference == render("map", 12, 24));
}

#[test]
fn shared_icons_follow_sprite_updates_and_preserve_feature_templates() {
    use serde_json::json;
    let style = |icon: J| {
        json!({
            "version": 8,
            "sources": {"s": {"type":"geojson", "data":{"type":"FeatureCollection", "features":[
                {"type":"Feature","properties":{"kind":"a"},"geometry":{"type":"Point","coordinates":[-45,0]}},
                {"type":"Feature","properties":{"kind":"b"},"geometry":{"type":"Point","coordinates":[45,0]}}
            ]}}},
            "layers":[{"id":"pins","source":"s","type":"symbol","layout":{"icon-image":icon}}]
        })
        .to_string()
    };
    let render = |icon| {
        let mut r = Renderer::new(&style(icon), View::tile(0, 0, 0, 512)).unwrap();
        let png = |color: [u8; 4]| encode_png(&color.repeat(64), 8, 8).unwrap();
        r.add_image("pin-a", &png([255, 0, 0, 255]), 1., false).unwrap();
        r.add_image("pin-b", &png([0, 0, 255, 255]), 1., false).unwrap();
        r
    };
    let mut mixed = render(json!("pin-{kind}"));
    let pixels = mixed.render().unwrap();
    for (x, color) in [(192, [255, 0, 0, 255]), (320, [0, 0, 255, 255])] {
        let offset = (256 * 512 + x) * 4;
        assert_eq!(&pixels[offset..offset + 4], &color);
    }
    assert!(pixels == render(json!(["image", ["concat", "pin-", ["get", "kind"]]])).render().unwrap());
    let mut fallback = render(json!(["coalesce", ["image", "pin-b"], ["image", "pin-a"]]));
    let blue = fallback.render().unwrap();
    assert!(blue == render(json!("pin-b")).render().unwrap());
    fallback.remove_image("pin-b").unwrap();
    let red = fallback.render().unwrap();
    assert!(red != blue);
    assert!(red == render(json!("pin-a")).render().unwrap());
}

#[test]
fn shared_symbol_paint_tracks_sdf_size_changes() {
    use serde_json::json;
    let render = |opacity: J| {
        let style = json!({
            "version": 8,
            "sources": {"s": {"type":"geojson", "data":{"type":"FeatureCollection", "features":[
                {"type":"Feature","properties":{"size":1},"geometry":{"type":"Point","coordinates":[-45,0]}},
                {"type":"Feature","properties":{"size":2},"geometry":{"type":"Point","coordinates":[45,0]}}
            ]}}},
            "layers":[{"id":"pins","source":"s","type":"symbol",
                "layout":{"icon-image":"pin","icon-size":["get","size"]},
                "paint":{"icon-opacity":opacity,"icon-color":"red"}}]
        });
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
        // A distance close to the SDF edge gives different coverage at each size.
        let png = encode_png(&[180; 8 * 8 * 4], 8, 8).unwrap();
        r.add_image("pin", &png, 1., true).unwrap();
        r.render().unwrap()
    };
    let pixels = render(json!(0.75));
    let alpha = |x: usize| pixels[(256 * 512 + x) * 4 + 3];
    assert_ne!(alpha(192), alpha(320));
    assert!(pixels == render(json!(["case", ["has", "size"], 0.75, 0.5])));
}

#[test]
fn icon_rotation_uses_fractional_display_zoom() {
    use serde_json::json;
    let render =
        |alignment| point_symbol_pixels(json!({"icon-image":"bar","icon-rotation-alignment":alignment}), json!({}));
    let expected = render(json!("map"));
    assert!(expected != render(json!("viewport")));
    // Only a fractional camera zoom can select the map-aligned interval.
    assert!(expected == render(json!(["step", ["zoom"], "viewport", 0.5, "map", 1, "viewport"])));
}

#[test]
fn upright_line_icons_remain_visible_on_steep_lines() {
    for coords in [[[0, -60], [1, 60]], [[1, 60], [0, -60]]] {
        let style = serde_json::json!({"version":8,"sprite":"/sheet","sources":{"s":{"type":"geojson","data":{"type":"LineString","coordinates":coords}}},
            "layers":[{"id":"i","type":"symbol","source":"s","layout":{"symbol-placement":"line-center","icon-image":"dot","icon-rotation-alignment":"map","icon-keep-upright":true,"icon-allow-overlap":true}}]});
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
        r.provide("/sheet.json", Some(br#"{"dot":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
        r.provide("/sheet.png", Some(&encode_png(&[255; 256], 8, 8).unwrap()));
        assert!(r.render().unwrap().iter().any(|&b| b != 0), "{coords:?}");
    }
}

#[test]
fn margin_renders_icon_anchored_in_neighbor_tile_and_crops_output() {
    // The anchor is just east of this view's right edge (longitude 0). With no
    // GeoJSON tile buffer, only loading the neighboring tile can recover the icon.
    let style = r#"{"version":8,"sprite":"/sprite","sources":{"p":{"type":"geojson","buffer":0,"maxzoom":2,"data":{"type":"Point","coordinates":[1,40]}}},"layers":[{"id":"s","type":"symbol","source":"p","layout":{"icon-image":"marker","icon-allow-overlap":true}}]}"#;
    let png = encode_png(&[255, 0, 0, 255].repeat(32 * 32), 32, 32).unwrap();
    for ratio in [1.0, 1.25, 1.5, 2.0] {
        for margin in [0, 31] {
            let view = View { margin, pixel_ratio: ratio, ..View::tile(2, 1, 1, 512) };
            let mut renderer = Renderer::new(style, view).unwrap();
            let suffix = if ratio > 1.0 { "@2x" } else { "" };
            renderer.provide(
                &format!("/sprite{suffix}.json"),
                Some(br#"{"marker":{"x":0,"y":0,"width":32,"height":32,"pixelRatio":1}}"#),
            );
            renderer.provide(&format!("/sprite{suffix}.png"), Some(&png));
            assert!(renderer.needs().is_empty());
            let rgba = renderer.render().unwrap();
            let size = (512.0 * ratio).round() as usize;
            assert_eq!(rgba.len(), size * size * 4);
            // Cropping a padded Vec would leave the larger allocation attached.
            assert_eq!(rgba.capacity(), rgba.len());
            let visible = rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0);
            assert_eq!(visible, margin > 0, "ratio={ratio}, margin={margin}");
            if margin > 0 {
                assert!(rgba.chunks_exact(size * 4).any(|row| row[(size - 1) * 4 + 3] > 0));
            }
        }
    }
}

#[test]
fn projected_view_projects_fills_and_symbols() {
    // A 2°–8° square and an icon at (5°, 5°), both projected.
    let style = r##"{"version":8,"sprite":"/sprite","sources":{"g":{"type":"geojson","data":{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{},"geometry":{"type":"Polygon","coordinates":[[[2,2],[8,2],[8,8],[2,8],[2,2]]]}},
            {"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[5,5]}}]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"f","type":"fill","source":"g","filter":["==","$type","Polygon"],"paint":{"fill-color":"#f00"}},
            {"id":"s","type":"symbol","source":"g","filter":["==","$type","Point"],"layout":{"icon-image":"marker"}}]}"##;
    let png = encode_png(&[0, 0, 255, 255].repeat(64), 8, 8).unwrap();
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    let render = |r: &mut Renderer, view: Option<&reproject::ProjectedView>| {
        if let Some(view) = view {
            r.set_projected_view(view).unwrap();
        }
        for need in r.needs() {
            let json = br#"{"marker":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
            r.provide(&need.url, Some(if need.url.ends_with(".json") { json } else { &png }));
        }
        r.render().unwrap()
    };
    let at = |rgba: &[u8], w: usize, x: f64, y: f64| -> [u8; 4] {
        let i = (y as usize * w + x as usize) * 4;
        rgba[i..i + 4].try_into().unwrap()
    };
    let (red, white, blue) = ([255, 0, 0, 255], [255, 255, 255, 255], [0, 0, 255, 255]);
    // Longlat 0°–10°, 10 px per degree: the square spans pixels 20–80 on both axes.
    // A margin renders more around the box and is cropped.
    for margin in [0, 16] {
        let ll = reproject::ProjectedView {
            projjson: test_crs::geographic(),
            bbox: [0.0, 0.0, 10.0, 10.0],
            bearing: 0.0,
            width: 100,
            height: 100,
            pixel_ratio: 1.0,
            margin,
            tiled: false,
        };
        let rgba = render(&mut r, Some(&ll));
        assert_eq!(rgba.len(), 100 * 100 * 4);
        for (x, y, c) in [
            (18.5, 30.5, white),
            (21.5, 30.5, red),
            (78.5, 70.5, red),
            (81.5, 70.5, white),
            (30.5, 18.5, white),
            (30.5, 21.5, red),
            (70.5, 81.5, white),
        ] {
            assert_eq!(at(&rgba, 100, x, y), c, "margin {margin} ({x}, {y})");
        }
        // The 8 px icon is centered on (5°, 5°), axis-aligned and unscaled.
        for (x, y, c) in [
            (46.5, 46.5, blue),
            (53.5, 53.5, blue),
            (45.5, 50.5, red),
            (54.5, 50.5, red),
            (50.5, 45.5, red),
            (50.5, 54.5, red),
        ] {
            assert_eq!(at(&rgba, 100, x, y), c, "margin {margin} icon ({x}, {y})");
        }
    }
    // Wholly past the pole: transparent, without fetching. Straddling the Mercator limit:
    // drawn up to the pole.
    let pole = reproject::ProjectedView {
        projjson: test_crs::geographic(),
        bbox: [0.0, 95.0, 10.0, 105.0],
        bearing: 0.0,
        width: 10,
        height: 10,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    assert_eq!(render(&mut r, Some(&pole)), vec![0; 10 * 10 * 4]);
    let edge = reproject::ProjectedView {
        projjson: test_crs::geographic(),
        bbox: [0.0, 80.0, 10.0, 90.0],
        bearing: 0.0,
        width: 10,
        height: 10,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let rgba = render(&mut r, Some(&edge));
    assert_eq!((at(&rgba, 10, 5.5, 1.5), at(&rgba, 10, 5.5, 8.5)), (white, white));
    // UTM 31N (central meridian 3°), 2 km per CSS px at pixel ratio 2: the icon stays a
    // 16-device-pixel square at the projected point.
    let utm = test_crs::projected(
        "Transverse Mercator",
        test_crs::WGS84,
        &[
            ("Longitude of natural origin", 3.0),
            ("Scale factor at natural origin", 0.9996),
            ("False easting", 500_000.0),
        ],
    );
    let p = reproject::ProjectedView {
        projjson: utm.clone(),
        bbox: [300_000.0, 0.0, 1_100_000.0, 1_000_000.0],
        bearing: 0.0,
        width: 400,
        height: 500,
        pixel_ratio: 2.0,
        margin: 0,
        tiled: false,
    };
    let rgba = render(&mut r, Some(&p));
    let (w, h) = (800, 1000);
    assert_eq!(rgba.len(), w * h * 4);
    let warp = r.active_warp().unwrap();
    let lat = 5f64;
    let [cx, cy] = warp.world_to_screen([tile::mercator_x(5.0), tile::mercator_y(lat)]);
    for (dx, dy, c) in [
        (-6.0, -6.0, blue),
        (6.0, 6.0, blue),
        (-6.0, 6.0, blue),
        (-10.0, 0.0, red),
        (10.0, 0.0, red),
        (0.0, -10.0, red),
        (0.0, 10.0, red),
    ] {
        assert_eq!(at(&rgba, w, cx + dx, cy + dy), c, "UTM icon ({dx}, {dy}) around ({cx}, {cy})");
    }
    // Back to a Mercator camera.
    r.set_view(View::tile(0, 0, 0, 64));
    assert!(r.projected.is_none());
    assert_eq!(render(&mut r, None).len(), 64 * 64 * 4);
}

#[test]
fn line_labels_ignore_variable_point_anchors() {
    let range = synthetic_glyph_range(&['A'], 12, 12, -10, 14);
    let render = |placement: &str, extra_layout: serde_json::Value| -> Vec<u8> {
        let mut layout = serde_json::json!({
            "symbol-placement": placement,
            "text-field": "AAA",
            "text-font": ["Test Font"],
            "text-size": 24,
            "text-allow-overlap": true
        });
        if let Some(obj) = extra_layout.as_object() {
            for (k, v) in obj {
                layout[k] = v.clone();
            }
        }
        let style = serde_json::json!({
            "version": 8,
            "glyphs": "/glyphs/{fontstack}/{range}",
            "sources": {
                "line": {
                    "type": "geojson",
                    "data": {
                        "type": "Feature",
                        "properties": {},
                        "geometry": {"type": "LineString", "coordinates": [[-90.0, 0.0], [90.0, 0.0]]}
                    }
                }
            },
            "layers": [{
                "id": "labels",
                "type": "symbol",
                "source": "line",
                "layout": layout,
                "paint": {"text-color": "#ff0000"}
            }]
        });
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 256)).unwrap();
        assert_eq!(r.needs().into_iter().map(|n| n.url).collect::<Vec<_>>(), ["/glyphs/Test Font/0-255"]);
        r.provide("/glyphs/Test Font/0-255", Some(&range));
        assert!(r.needs().is_empty());
        r.render().unwrap()
    };

    for placement in ["line", "line-center"] {
        let baseline = render(placement, serde_json::json!({}));
        let lit = baseline.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
        assert!(lit > 0, "{placement}: baseline line label drew no pixels");

        let with_var_anchor =
            render(placement, serde_json::json!({"text-variable-anchor": ["top", "bottom", "left", "right"]}));
        assert_eq!(with_var_anchor, baseline, "{placement}: text-variable-anchor hid or altered line label");

        let with_var_offset =
            render(placement, serde_json::json!({"text-variable-anchor-offset": ["top", [0, 1], "bottom", [0, -1]]}));
        assert_eq!(with_var_offset, baseline, "{placement}: text-variable-anchor-offset hid or altered line label");
    }
}

#[test]
fn forced_edge_label_picks_writing_mode_in_order() {
    let range = synthetic_glyph_range(&['中'], 10, 10, -10, 12);
    let render = |modes: &[&str]| -> Vec<u8> {
        let style = serde_json::json!({
            "version": 8,
            "glyphs": "/glyphs/{fontstack}/{range}",
            "sources": {
                "pt": {
                    "type": "geojson",
                    "data": {"type": "Point", "coordinates": [-150.0, 0.0]}
                }
            },
            "layers": [{
                "id": "labels",
                "type": "symbol",
                "source": "pt",
                "layout": {
                    "text-field": "中中",
                    "text-font": ["Test Font"],
                    "text-size": 24,
                    "text-padding": 64,
                    "text-allow-overlap": true,
                    "symbol-avoid-edges": true,
                    "text-writing-mode": modes
                },
                "paint": {"text-color": "#000000"}
            }]
        });
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
        let urls: Vec<String> = r.needs().into_iter().map(|n| n.url).collect();
        assert_eq!(urls.len(), 1);
        r.provide(&urls[0], Some(&range));
        assert!(r.needs().is_empty());
        r.render().unwrap()
    };

    let horiz_only = render(&["horizontal"]);
    let vert_only = render(&["vertical"]);
    let horiz_lit = horiz_only.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
    let vert_lit = vert_only.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
    assert!(horiz_lit > 0 && vert_lit > 0);
    assert_ne!(horiz_only, vert_only);

    // When neither orientation fits inside the tile edges under text-allow-overlap + symbol-avoid-edges,
    // pick the first writing mode in text-writing-mode order rather than drawing both simultaneously.
    assert_eq!(render(&["horizontal", "vertical"]), horiz_only);
    assert_eq!(render(&["vertical", "horizontal"]), vert_only);
}
