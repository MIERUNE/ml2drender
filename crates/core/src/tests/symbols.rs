//! Symbol layout, placement and icons.

use super::*;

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
        assert!(r.collision.borrow().is_none() && r.last_placement.borrow().is_none());
        r.trim_tiles(false);
    }
    r.set_keep_buckets(true);
    assert!(r.render().unwrap() == reference);
    assert!(r.collision.borrow().is_some() && r.last_placement.borrow().is_some());
    r.trim_tiles(false);
    assert!(r.last_placement.borrow().is_none());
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

#[test]
fn switching_line_breaking_matches_a_fresh_renderer() {
    let style = serde_json::json!({
        "version": 8, "glyphs": "/{fontstack}/{range}",
        "sources": {"p": {"type": "geojson", "data": {"type": "Point", "coordinates": [0, 0]}}},
        "layers": [{"id": "l", "type": "symbol", "source": "p", "layout": {
            "text-field": "ロボット", "text-font": ["NotoCJK"], "text-max-width": 2
        }}]
    })
    .to_string();
    let path = "/../../fixtures/render/assets/glyphs/NotoCJK/12288-12543.pbf";
    let Ok(pbf) = std::fs::read(format!("{}{path}", env!("CARGO_MANIFEST_DIR"))) else {
        panic!("run scripts/fetch-fixtures.sh first");
    };
    let new = |mode| {
        let mut r = Renderer::new(&style, View::tile(0, 0, 0, 128)).unwrap();
        r.set_line_breaking(mode);
        for need in r.needs() {
            r.provide(&need.url, Some(&pbf));
        }
        r
    };
    let gl_js = new(LineBreaking::GlJs).render().unwrap();
    let unicode = new(LineBreaking::Unicode).render().unwrap();
    assert!(gl_js != unicode && gl_js.iter().any(|&v| v != 0));
    let mut r = new(LineBreaking::GlJs);
    for (mode, expected) in [
        (LineBreaking::GlJs, &gl_js),
        (LineBreaking::Unicode, &unicode),
        (LineBreaking::Unicode, &unicode),
        (LineBreaking::GlJs, &gl_js),
    ] {
        r.set_line_breaking(mode);
        assert!(r.render().unwrap() == *expected, "{mode:?}");
    }
}

#[test]
fn wide_inline_images_on_lines_collide_up_to_their_edges() {
    use serde_json::json;
    // A 200 px wide image on a line, on top of 4 px icons. Icons under the image have no room.
    let icons_drawn = |anchor: &str, east_to_west: bool| {
        let line = if east_to_west { [[170, 0], [-170, 0]] } else { [[-170, 0], [170, 0]] };
        let at = [-230, -190, -90, -20, 20, 90, 190, 230];
        let icons: Vec<J> = at
            .iter()
            .map(|&x| json!({"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[x as f64 * 360. / 512., 0]}}))
            .collect();
        let style = json!({"version":8,
            "sources":{
                "icons":{"type":"geojson","data":{"type":"FeatureCollection","features":icons}},
                "line":{"type":"geojson","data":{"type":"LineString","coordinates":line}}},
            "layers":[
                {"id":"icons","type":"symbol","source":"icons","layout":{"icon-image":"dot"}},
                {"id":"wide","type":"symbol","source":"line","paint":{"text-opacity":0.01},
                    "layout":{"symbol-placement":"line-center","text-field":["format",["image","wide"],{}],"text-anchor":anchor}}]});
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
        r.add_image("dot", &encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap(), 1., false).unwrap();
        r.add_image("wide", &encode_png(&[0, 0, 255, 255].repeat(200 * 16), 200, 16).unwrap(), 1., false).unwrap();
        let pixels = r.render().unwrap();
        at.into_iter().filter(|x| pixels[((256 * 512 + 256 + x) * 4) as usize] > 128).collect::<Vec<i32>>()
    };
    for east_to_west in [false, true] {
        assert_eq!(icons_drawn("center", east_to_west), [-230, -190, 190, 230]);
        // Kept upright, the image starts at its anchor and covers 200 px to the right.
        assert_eq!(icons_drawn("left", east_to_west), [-230, -190, -90, -20, 230]);
        assert_eq!(icons_drawn("right", east_to_west), [-230, 20, 90, 190, 230]);
    }
}

#[test]
fn direct_text_field_get_matches_vm_evaluation_across_types_and_edits() {
    use serde_json::json;
    let range = synthetic_glyph_range(
        &[
            '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '.', '-', 'a', 'b', 'c', 'e', 'f', 'l', 'r', 's', 't',
            'u', 'A', 'B', 'C', 'E', 'F', 'L', 'R', 'S', 'T', 'U', '[', ']', ',', '"', '{', '}', ':', 'n',
        ],
        8,
        10,
        -8,
        10,
    );
    let data = json!({
        "type": "FeatureCollection",
        "features": [
            {"type": "Feature", "properties": {"v": "abc"}, "geometry": {"type": "Point", "coordinates": [-120.0, 40.0]}},
            {"type": "Feature", "properties": {"v": 42}, "geometry": {"type": "Point", "coordinates": [-60.0, 40.0]}},
            {"type": "Feature", "properties": {"v": true}, "geometry": {"type": "Point", "coordinates": [0.0, 40.0]}},
            {"type": "Feature", "properties": {"v": null}, "geometry": {"type": "Point", "coordinates": [60.0, 40.0]}},
            {"type": "Feature", "properties": {}, "geometry": {"type": "Point", "coordinates": [120.0, 40.0]}},
            {"type": "Feature", "properties": {"v": [1, 2], "alt": "BC"}, "geometry": {"type": "Point", "coordinates": [-60.0, -40.0]}},
            {"type": "Feature", "properties": {"v": {"a": 1}, "alt": "DE"}, "geometry": {"type": "Point", "coordinates": [60.0, -40.0]}}
        ]
    });
    let make_style = |text_field: J, transform: &str| {
        json!({
            "version": 8,
            "glyphs": "/glyphs/{fontstack}/{range}",
            "sources": {"pts": {"type": "geojson", "data": data}},
            "layers": [{
                "id": "lbl",
                "type": "symbol",
                "source": "pts",
                "layout": {
                    "text-field": text_field,
                    "text-font": ["Test Font"],
                    "text-transform": transform,
                    "text-allow-overlap": true
                },
                "paint": {"text-color": "#111111"}
            }]
        })
        .to_string()
    };
    let render = |r: &mut Renderer| {
        for need in r.needs() {
            r.provide(&need.url, Some(&range));
        }
        assert!(r.needs().is_empty());
        r.render().unwrap()
    };
    let view = View::tile(0, 0, 0, 256);

    for transform in ["none", "uppercase"] {
        // `["concat", ["to-string", ["get", "v"]]]` bypasses the `DirectGet` extractor and goes through the VM.
        let mut reference =
            Renderer::new(&make_style(json!(["concat", ["to-string", ["get", "v"]]]), transform), view).unwrap();
        assert!(reference.style.layers[0].text_field_get.is_none());
        let expected = render(&mut reference);
        assert!(expected.as_chunks::<4>().0.iter().any(|p| p[3] > 0));

        for expr in [json!(["get", "v"]), json!(["to-string", ["get", "v"]])] {
            let mut r = Renderer::new(&make_style(expr, transform), view).unwrap();
            assert_eq!(r.style.layers[0].text_field_get.as_deref(), Some("v"));
            assert_eq!(render(&mut r), expected);
            // Editing `text-field` must keep `text_field_get` synchronized with the new expression.
            r.set_layout_property("lbl", "text-field", json!(["get", "alt"])).unwrap();
            assert_eq!(r.style.layers[0].text_field_get.as_deref(), Some("alt"));
            let edited = render(&mut r);
            let mut fresh =
                Renderer::new(&make_style(json!(["concat", ["to-string", ["get", "alt"]]]), transform), view).unwrap();
            assert_eq!(edited, render(&mut fresh));

            r.set_layout_property("lbl", "text-field", json!(["concat", "a", ["get", "alt"]])).unwrap();
            assert!(r.style.layers[0].text_field_get.is_none());
            let edited_concat = render(&mut r);
            let mut fresh_concat =
                Renderer::new(&make_style(json!(["concat", "a", ["get", "alt"]]), transform), view).unwrap();
            assert_eq!(edited_concat, render(&mut fresh_concat));
        }
    }
}
