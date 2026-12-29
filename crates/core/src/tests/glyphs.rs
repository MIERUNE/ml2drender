//! Glyph requests and the static base drawn before them.

use super::*;

#[test]
fn glyph_requests_follow_staged_sources_and_failed_ranges() {
    let style = r#"{"version":8,"glyphs":"/glyphs/{fontstack}/{range}","sources":{"a":{"type":"geojson","data":"/a"},"b":{"type":"geojson","data":"/b"}},"layers":[{"id":"a","type":"symbol","source":"a","layout":{"text-field":["get","name"],"text-font":["Test Font"]}},{"id":"b","type":"symbol","source":"b","layout":{"text-field":["get","name"],"text-font":["Test Font"]}}]}"#;
    let mut renderer = Renderer::new(style, View::tile(0, 0, 0, 128)).unwrap();
    let urls = |r: &Renderer| r.needs().into_iter().map(|n| n.url).collect::<Vec<_>>();
    assert_eq!(urls(&renderer), ["/a", "/b"]);
    renderer.provide(
        "/a",
        Some(br#"{"type":"Feature","properties":{"name":"A"},"geometry":{"type":"Point","coordinates":[0,0]}}"#),
    );
    let expected = ["/b", "/glyphs/Test Font/0-255"];
    assert_eq!(urls(&renderer), expected);
    assert_eq!(urls(&renderer), expected);
    renderer.provide("/glyphs/Test Font/0-255", None);
    assert_eq!(urls(&renderer), ["/b"]);
    // Later source data can introduce a range after earlier glyphs have settled.
    renderer.provide(
        "/b",
        Some(
            r#"{"type":"Feature","properties":{"name":"あ"},"geometry":{"type":"Point","coordinates":[0,0]}}"#
                .as_bytes(),
        ),
    );
    assert_eq!(urls(&renderer), ["/glyphs/Test Font/12288-12543"]);
    renderer.provide("/glyphs/Test Font/12288-12543", None);
    assert!(renderer.needs().is_empty());
    assert!(renderer.render().is_ok());
}

#[test]
fn glyph_preview_reuses_geometry_but_does_not_cache_partial_labels() {
    let style = serde_json::json!({
        "version":8, "sprite":"/sheet", "glyphs":"/{fontstack}/{range}",
        "sources":{"g":{"type":"geojson","data":{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[45,40]}},
            {"type":"Feature","properties":{},"geometry":{"type":"Polygon","coordinates":[[[44,39],[46,39],[46,41],[44,41],[44,39]]]}}
        ]}}},
        "layers":[
            {"id":"area","source":"g","type":"fill"},
            {"id":"labels","source":"g","type":"symbol","layout":{"text-field":"A","text-font":["Test Font"]}}
        ]
    });
    let view = View { center: [45., 40.], width: 128, height: 128, tiled: false, ..View::tile(2, 2, 1, 512) };
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    // While a sprite is missing, even non-symbol layers may depend on
    // incomplete image lookups. Keep their preview buckets temporary.
    r.render_frame(0, None).unwrap();
    assert!(r.sources["g"].buckets.borrow().values().all(|b| b.borrow().is_empty()));
    r.provide("/sheet.json", Some(b"{}"));
    r.provide("/sheet.png", Some(&encode_png(&[255; 4], 1, 1).unwrap()));
    let geometry = |r: &Renderer| {
        let cache = r.sources["g"].buckets.borrow();
        let buckets = cache.values().next().unwrap().borrow();
        assert_eq!(buckets.len(), 1);
        let (key, bucket) = buckets.iter().next().unwrap();
        assert!(matches!(key, render::BucketKey::Geometry { .. }));
        Rc::clone(bucket)
    };
    let (first, _) = r.render_frame(0, None).unwrap();
    assert!(first.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
    let before = geometry(&r);
    r.set_view(View { center: [45.1, 40.], ..view });
    r.render_frame(0, None).unwrap();
    assert!(Rc::ptr_eq(&before, &geometry(&r)));
    assert_eq!(r.needs(), [Resource { url: "/Test Font/0-255".into() }]);
    r.provide("/Test Font/0-255", None);
    assert!(r.needs().is_empty());
    r.render_frame(0, None).unwrap();
    let cache = r.sources["g"].buckets.borrow();
    let buckets = cache.values().next().unwrap().borrow();
    assert!(buckets.values().any(|b| Rc::ptr_eq(&before, b)));
    assert!(buckets.keys().any(|k| matches!(k, render::BucketKey::Symbol { .. })));
}

#[test]
fn glyph_previews_reuse_labels_but_reposition_on_delivery() {
    for projection in ["mercator", "globe"] {
        for queryable in [false, true] {
            check_glyph_previews(projection, queryable);
        }
    }
}

fn check_glyph_previews(projection: &str, queryable: bool) {
    let style = serde_json::json!({
        "version":8, "state":{"bg":{"default":"red"}}, "glyphs":"/{fontstack}/{range}",
        "projection":{"type":projection},
        "sources":{"g":{"type":"geojson","data":{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{"name":"AĀȀ"},"geometry":{"type":"Point","coordinates":[45,40]}},
            {"type":"Feature","properties":{"name":"A"},"geometry":{"type":"Point","coordinates":[45,38]}}
        ]}}},
        "layers":[
            {"id":"bg","type":"background","paint":{"background-color":["global-state","bg"]}},
            {"id":"marker","type":"circle","source":"g","paint":{"circle-color":"green"}},
            {"id":"label","type":"symbol","source":"g",
             "layout":{"text-field":["get","name"],"text-font":["Test Font"],"text-allow-overlap":true}}
        ]
    });
    let view = View { center: [45., 40.], width: 128, height: 128, tiled: false, ..View::tile(2, 2, 1, 512) };
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    if queryable {
        r.enable_feature_queries();
    }
    assert_eq!(r.needs().len(), 3);
    let snapshot = |r: &Renderer| r.kept.fade().map(|base| base.pixels.as_ptr());
    let draw = |r: &mut Renderer, t| r.render_frame(0, Some(t)).unwrap().0;
    let empty = draw(&mut r, 0.);
    assert!(snapshot(&r).is_none());
    assert!(r.glyph_plan.borrow().as_ref().unwrap().labels.is_empty());
    r.provide("/Test Font/256-511", None);
    assert!(draw(&mut r, 0.1) == empty);
    let saved = snapshot(&r).unwrap();
    let before = r.take_feature_index();
    assert!(r.fades.as_ref().unwrap().placed.is_some());
    let label_ptr = |r: &Renderer| {
        r.glyph_plan.borrow().as_ref().unwrap().labels.values().find(|v| !v.is_empty()).unwrap().as_ptr()
    };
    let labels = label_ptr(&r);

    // The complete label must appear even though the background stays unchanged.
    let url = "/Test Font/0-255";
    // A single opaque 1x1 glyph with a 3 px border.
    let field = |n: u8, bytes: &[u8]| [&[n << 3 | 2, bytes.len() as u8][..], bytes].concat();
    let glyph = field(3, &[&[1 << 3, b'A'][..], &field(2, &[255; 49]), &[3 << 3, 1, 4 << 3, 1, 7 << 3, 2]].concat());
    r.provide(url, Some(&field(1, &glyph)));
    assert!(r.fades.as_ref().unwrap().placed.is_none());
    assert_eq!(snapshot(&r).unwrap(), saved);
    assert_eq!(r.needs().len(), 1);
    draw(&mut r, 0.2);
    assert_eq!(r.probe.path.get(), FramePath::Fade);
    let placement = |r: &Renderer| Rc::clone(&r.fades.as_ref().unwrap().placed.as_ref().unwrap().layers[0].1[0]);
    assert_eq!(label_ptr(&r), labels);
    let placed = placement(&r);
    assert!(draw(&mut r, 1.3) != empty);
    assert!(Rc::ptr_eq(&placement(&r), &placed));
    assert_eq!(snapshot(&r).unwrap(), saved);
    if queryable {
        // The saved background is shared, while each frame owns its symbol hits.
        let query = r#"{"bounds":[0,0,128,128]}"#;
        let old = before.unwrap().query_json(query).unwrap();
        let new = r.take_feature_index().unwrap().query_json(query).unwrap();
        assert!(old.contains("marker") && !old.contains("label"));
        assert!(new.contains("marker") && new.contains("label"));
    }

    r.set_global_state_json(Some(r#"{"bg":"blue"}"#)).unwrap();
    assert!(snapshot(&r).is_none());
    assert_eq!(&draw(&mut r, 1.4)[..4], &[0, 0, 255, 255]);
    draw(&mut r, 1.5);
    assert!(snapshot(&r).is_some());
    r.set_view(View { center: [46., 40.], ..view });
    assert!(snapshot(&r).is_none());
    draw(&mut r, 1.6);
    draw(&mut r, 1.7);
    assert!(snapshot(&r).is_some());
    r.provide("/Test Font/512-767", None);
    assert!(r.needs().is_empty());
    draw(&mut r, 3.);
    draw(&mut r, 5.);
    assert!(snapshot(&r).is_none());
    assert!(r.glyph_plan.borrow().as_ref().unwrap().labels.is_empty());
}

/// Labels waiting for glyphs keep their place, so nothing shows there only to vanish later.
#[test]
fn pending_labels_reserve_their_place() {
    let style = serde_json::json!({
        "version":8, "glyphs":"/{fontstack}/{range}",
        "sources":{"g":{"type":"geojson","data":{"type":"Point","coordinates":[45,40]}}},
        "layers":[
            {"id":"below","type":"symbol","source":"g","layout":{"text-field":"A","text-font":["Test Font"]}},
            {"id":"above","type":"symbol","source":"g","layout":{"text-field":"AĀ","text-font":["Test Font"]}}
        ]
    });
    let view = View { center: [45., 40.], width: 128, height: 128, tiled: false, ..View::tile(2, 2, 1, 512) };
    let field = |n: u8, bytes: &[u8]| [&[n << 3 | 2, bytes.len() as u8][..], bytes].concat();
    // An opaque 1x1 glyph with a 3 px border.
    let range = |id: &[u8]| {
        let glyph = [&[1 << 3][..], id, &field(2, &[255; 49]), &[3 << 3, 1, 4 << 3, 1, 7 << 3, 2]].concat();
        field(1, &field(3, &glyph))
    };
    for arrives in [true, false] {
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        r.enable_feature_queries();
        let shown = |r: &mut Renderer| {
            let (rgba, _) = r.render_frame(0, None).unwrap();
            let index = r.take_feature_index().unwrap();
            let hits = index.query_json(r#"{"bounds":[0,0,128,128]}"#).unwrap();
            let hits: Vec<serde_json::Value> = serde_json::from_str(&hits).unwrap();
            let layers: Vec<_> = hits.iter().map(|h| h["layer"].as_str().unwrap().to_owned()).collect();
            assert_eq!(rgba.iter().any(|&v| v > 0), !layers.is_empty());
            layers
        };
        assert_eq!(r.needs().len(), 2);
        assert!(shown(&mut r).is_empty());
        r.provide("/Test Font/0-255", Some(&range(b"A")));
        assert_eq!(r.needs().len(), 1);
        assert!(shown(&mut r).is_empty(), "neither a part of the label nor the one it will displace");
        // Ā is U+0100, the varint 0x80 0x02.
        r.provide("/Test Font/256-511", arrives.then(|| range(&[0x80, 2])).as_deref());
        assert!(r.needs().is_empty());
        assert_eq!(shown(&mut r), ["above"]);
        // Nothing of the reservation stays behind.
        let mut fresh = Renderer::new(&style.to_string(), view).unwrap();
        fresh.needs();
        fresh.provide("/Test Font/0-255", Some(&range(b"A")));
        fresh.provide("/Test Font/256-511", arrives.then(|| range(&[0x80, 2])).as_deref());
        assert_eq!(r.render().unwrap(), fresh.render().unwrap());
    }
}

#[test]
fn live_edits_invalidate_glyph_previews() {
    let style = serde_json::json!({
        "version":8, "glyphs":"/{fontstack}/{range}", "transition":{"duration":0},
        "sources":{"g":{"type":"geojson","data":{"type":"Point","coordinates":[45,40]}}},
        "layers":[
            {"id":"bg","type":"background","paint":{"background-color":"red"}},
            {"id":"label","type":"symbol","source":"g",
             "layout":{"text-field":"A","text-font":["Test Font"]}}
        ]
    });
    let view = View { center: [45., 40.], width: 128, height: 128, tiled: false, ..View::tile(2, 2, 1, 512) };
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    let draw = |r: &mut Renderer, ms| r.render_frame_ms(0, Some(ms), 180.).unwrap().0;
    let cached = |r: &Renderer| r.fades.as_ref().is_some_and(|f| r.kept.fade().is_some() && f.placed.is_some());
    assert_eq!(r.needs(), [Resource { url: "/Test Font/0-255".into() }]);
    draw(&mut r, 0.);
    assert_eq!(&draw(&mut r, 16.)[..4], &[255, 0, 0, 255]);
    assert!(cached(&r));

    // A live paint edit must be visible even before any glyphs arrive.
    r.set_paint_property("bg", "background-color", serde_json::json!("blue")).unwrap();
    assert!(!cached(&r));
    assert_eq!(&draw(&mut r, 32.)[..4], &[0, 0, 255, 255]);
    draw(&mut r, 48.);
    assert!(cached(&r));

    // Changing the text replaces the pending ranges and the prepared labels.
    r.set_layout_property("label", "text-field", serde_json::json!("Ȁ")).unwrap();
    assert!(!cached(&r));
    assert_eq!(r.needs(), [Resource { url: "/Test Font/512-767".into() }]);
    draw(&mut r, 64.);
    r.provide("/Test Font/512-767", None);
    assert!(r.needs().is_empty());
    assert_eq!(&draw(&mut r, 80.)[..4], &[0, 0, 255, 255]);
    assert!(!cached(&r));
}

#[test]
fn glyph_previews_follow_raster_crossfades() {
    let (style, red, blue, view) = raster_fade_fixture(Some(300.));
    let mut style: serde_json::Value = serde_json::from_str(&style).unwrap();
    style["glyphs"] = serde_json::json!("/{fontstack}/{range}");
    style["sources"]["g"] = serde_json::json!({"type":"geojson","data":{"type":"Point","coordinates":view.center}});
    style["layers"].as_array_mut().unwrap().push(serde_json::json!({
        "id":"label","type":"symbol","source":"g","layout":{"text-field":"A","text-font":["Test Font"]}
    }));
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    let draw = |r: &mut Renderer, ms| {
        let (rgba, _) = r.render_frame_ms(0, Some(ms), 180.).unwrap();
        rgba.as_chunks::<4>().0[64 * 128 + 64]
    };
    r.needs();
    r.provide("/tile/0/0/0", Some(&red));
    assert_eq!(draw(&mut r, 0.), [255, 0, 0, 255]);
    r.set_view(View { zoom: 1., ..view });
    assert_eq!(draw(&mut r, 500.), [255, 0, 0, 255]);
    r.provide("/tile/1/0/0", Some(&blue));
    assert_eq!(r.needs(), [Resource { url: "/Test Font/0-255".into() }]);

    // The camera stays still and the only outstanding resource is a PBF.
    // The tiles below the label nevertheless keep blending over time.
    assert_eq!(draw(&mut r, 500.), [255, 0, 0, 255]);
    let mid = draw(&mut r, 650.);
    assert!(mid[0].abs_diff(128) <= 1 && mid[2].abs_diff(128) <= 1);
    assert_eq!(draw(&mut r, 801.), [0, 0, 255, 255]);
    assert_eq!(draw(&mut r, 817.), [0, 0, 255, 255]);
    assert!(r.kept.fade().is_none());
}

#[test]
fn glyph_preview_does_not_force_label_discovery_on_subsequent_pans() {
    let style = serde_json::json!({
        "version":8, "glyphs":"/{fontstack}/{range}",
        "sources":{"g":{"type":"geojson","data":{"type":"Point","coordinates":[45,40]}}},
        "layers":[{"id":"label","type":"symbol","source":"g",
            "layout":{"text-field":"A","text-font":["Test Font"],"text-allow-overlap":true}}]
    });
    let view = View { center: [45., 40.], width: 128, height: 128, tiled: false, ..View::tile(2, 2, 1, 512) };
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    let url = "/Test Font/0-255";
    let pending = [Resource { url: url.into() }];
    assert_eq!(r.needs(), pending);
    let (preview, _) = r.render_frame(0, None).unwrap();
    assert!(preview.iter().all(|&x| x == 0));
    assert_eq!(r.needs(), pending);
    // A single opaque 1x1 glyph with a 3 px border.
    let field = |n: u8, bytes: &[u8]| [&[n << 3 | 2, bytes.len() as u8][..], bytes].concat();
    let glyph = field(3, &[&[1 << 3, b'A'][..], &field(2, &[255; 49]), &[3 << 3, 1, 4 << 3, 1, 7 << 3, 2]].concat());
    r.provide(url, Some(&field(1, &glyph)));
    let (complete, _) = r.render_frame(0, None).unwrap();
    assert!(complete.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
    for lon in [46., 45.] {
        r.set_view(View { center: [lon, 40.], ..view });
        assert!(r.needs().is_empty());
        assert!(r.glyph_plan.borrow().as_ref().unwrap().labels.is_empty());
        let (pixels, _) = r.render_frame(0, None).unwrap();
        assert_eq!(pixels == complete, lon == 45.);
    }
    r.trim_tiles(false);
    assert!(r.needs().is_empty());
    assert_eq!(r.glyph_plan.borrow().as_ref().unwrap().labels.len(), 1);
}

#[test]
fn labels_follow_the_view_until_their_bucket_is_built() {
    let layer = serde_json::json!({
        "id":"base", "source":"g", "type":"symbol", "filter":["==",["get","kind"],1],
        "layout":{"text-field":["get","name"],"text-font":["Test Font"],"text-transform":"uppercase"}
    });
    let style = serde_json::json!({
        "version":8, "glyphs":"/{fontstack}/{range}",
        "sources":{"g":{"type":"geojson","data":{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{"kind":0,"name":"あ"},"geometry":{"type":"Point","coordinates":[45,40]}},
            {"type":"Feature","properties":{"kind":1,"name":"a"},"geometry":{"type":"Point","coordinates":[45,40]}}
        ]}}},
        "layers":[layer]
    });
    let view = View { center: [45., 40.], width: 128, height: 128, tiled: false, ..View::tile(2, 2, 1, 512) };
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    let requests = r.needs();
    assert_eq!(requests, r.needs());
    assert_eq!(requests, [Resource { url: "/Test Font/0-255".into() }]);
    {
        let plan = r.glyph_plan.borrow();
        let plan = plan.as_ref().unwrap();
        assert_eq!(plan.labels.len(), 1);
        let labels = plan.labels.values().next().unwrap();
        assert_eq!(labels.len(), 1);
        assert_eq!(labels[0].text.as_ref().unwrap().formatted.sections[0].text, "A");
        assert!(labels[0].geometry.is_empty());
    }
    // The response belongs to the old view. Only the glyphs can survive the switch.
    r.set_view(View { center: [-45., 40.], ..view });
    r.provide(&requests[0].url, None);
    assert!(r.needs().is_empty());
    assert!(r.glyph_plan.borrow().as_ref().unwrap().labels.is_empty());
    r.set_view(view);
    assert!(r.needs().is_empty());
    assert_eq!(r.glyph_plan.borrow().as_ref().unwrap().labels.len(), 1);
    let pixels = r.render().unwrap();
    assert!(r.glyph_plan.borrow().as_ref().unwrap().labels.is_empty());
    r.set_view(View { center: [-45., 40.], ..view });
    r.set_view(view);
    assert!(r.needs().is_empty());
    assert!(r.glyph_plan.borrow().as_ref().unwrap().labels.is_empty());
    assert_eq!(r.render().unwrap(), pixels);
    r.trim_tiles(false);
    assert!(r.needs().is_empty());
    assert_eq!(r.glyph_plan.borrow().as_ref().unwrap().labels.len(), 1);
}

#[test]
fn export_bucket_does_not_suppress_first_glyph_request() {
    let style = r#"{"version":8,"glyphs":"/glyphs/{fontstack}/{range}","sources":{"a":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},"layers":[{"id":"a","type":"symbol","source":"a","layout":{"text-field":"A","text-font":["Test Font"]}}]}"#;
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    r.set_export_source(Some("a")).unwrap();
    assert!(r.needs().is_empty());
    r.render().unwrap();
    r.set_export_source(None).unwrap();
    assert_eq!(r.needs(), [Resource { url: "/glyphs/Test Font/0-255".into() }]);
}

#[test]
fn editing_a_label_discovers_new_glyphs_and_reuses_previous_ranges() {
    use serde_json::json;
    let style = json!({"version":8,"glyphs":"/glyphs/{fontstack}/{range}",
        "sources":{"s":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
        "layers":[{"id":"label","type":"symbol","source":"s","layout":{"text-field":"A","text-font":["Test Font"]}}]
    });
    let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 256)).unwrap();
    let draw = |r: &mut Renderer, c, size, range| {
        let needs = r.needs();
        assert_eq!(needs.len(), 1);
        assert_eq!(needs[0].url, format!("/glyphs/Test Font/{range}"));
        r.provide(&needs[0].url, Some(&synthetic_glyph_range(&[c], size, size, 16, 18)));
        r.render().unwrap()
    };
    let latin = draw(&mut r, 'A', 16, "0-255");
    assert!(latin.iter().any(|&c| c != 0));
    r.set_layout_property("label", "text-field", json!("あ")).unwrap();
    let kana = draw(&mut r, 'あ', 12, "12288-12543");
    assert!(kana.iter().any(|&c| c != 0) && kana != latin);
    r.set_layout_property("label", "text-field", json!("A")).unwrap();
    assert!(r.needs().is_empty());
    assert!(r.render().unwrap() == latin);
}

#[test]
fn glyph_ranges_are_requested_again_for_code_points_not_kept() {
    // A range file with glyphs "A" and "B" (1x1 px).
    let field = |n: u8, bytes: &[u8]| [&[n << 3 | 2, bytes.len() as u8][..], bytes].concat();
    let glyph = |c: u8| field(3, &[&[1 << 3, c][..], &field(2, &[0; 49]), &[3 << 3, 1, 4 << 3, 1, 7 << 3, 2]].concat());
    let range = field(1, &[glyph(b'A'), glyph(b'B')].concat());
    let style = r#"{"version":8,"glyphs":"/glyphs/{fontstack}/{range}","sources":{"a":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},"layers":[{"id":"a","type":"symbol","source":"a","layout":{"text-field":["step",["zoom"],"A",1,"B"],"text-font":["Test Font"]}}]}"#;
    let mut renderer = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    let urls = |r: &Renderer| r.needs().into_iter().map(|n| n.url).collect::<Vec<_>>();
    assert_eq!(urls(&renderer), ["/glyphs/Test Font/0-255"]);
    renderer.provide("/glyphs/Test Font/0-255", Some(&range));
    assert!(renderer.needs().is_empty());
    assert!(renderer.glyphs.get("Test Font", 'A').is_some());
    assert!(renderer.glyphs.get("Test Font", 'B').is_none());
    renderer.render().unwrap();
    renderer.set_view(View::tile(2, 1, 1, 512));
    assert_eq!(urls(&renderer), ["/glyphs/Test Font/0-255"]);
    renderer.provide("/glyphs/Test Font/0-255", Some(&range));
    assert!(renderer.needs().is_empty());
    assert!(renderer.glyphs.get("Test Font", 'B').is_some());
}

#[test]
fn glyph_requests_follow_camera_clamping_after_discovery() {
    let style = r#"{"version":8,"glyphs":"/glyphs/{fontstack}/{range}","sources":{"a":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},"layers":[{"id":"a","type":"symbol","source":"a","layout":{"text-field":["step",["zoom"],"A",1,"あ"],"text-font":["Test Font"]}}]}"#;
    let view = View { center: [0.0, 0.0], zoom: 2.0, width: 128, height: 128, ..View::tile(0, 0, 0, 128) };
    let mut renderer = Renderer::new(style, view).unwrap();
    assert_eq!(renderer.needs()[0].url, "/glyphs/Test Font/12288-12543");
    renderer.provide("/glyphs/Test Font/12288-12543", None);
    assert!(renderer.needs().is_empty());
    renderer.set_max_zoom(0.0);
    assert_eq!(renderer.needs()[0].url, "/glyphs/Test Font/0-255");
}

#[cfg(feature = "scene-capture")]
#[test]
fn cell_capture_skips_external_glyphs_and_pixel_only_prefixes() {
    let style = serde_json::json!({
        "version": 8, "glyphs": "/{fontstack}/{range}",
        "sources": {"g":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
        "layers": [
            {"id":"bg","type":"background"},
            {"id":"label","type":"symbol","source":"g","layout":{"text-field":"A"}}
        ]
    });
    let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 128)).unwrap();
    r.set_external_glyphs(true);
    assert!(r.prepare_base());
    r.enable_scene_capture();
    assert!(r.kept.prepared().is_none());
    assert!(!r.prepare_base());
    assert_eq!(r.glyph_needs().len(), 1);
    r.set_text_cells(Some(TextCells {
        size: [4., 8.],
        measure: Box::new(|s| s.chars().map(|c| (c.len_utf8(), 1)).collect()),
    }));
    assert!(r.glyph_needs().is_empty());
    assert!(r.frame_needs().glyphs.is_empty());
    r.render().unwrap();
    let scene = r.take_scene().unwrap();
    assert!(scene.items.iter().any(|item| matches!(item, SceneItem::Background { .. })));
    assert!(scene.items.iter().any(|item| matches!(item, SceneItem::CellLabel { .. })));
    r.set_scene_capture(false);
    assert_eq!(r.glyph_needs().len(), 1);
}

#[test]
fn static_base_survives_glyphs_but_not_a_new_view() {
    let mut style = serde_json::json!({
        "version":8, "glyphs":"/{fontstack}/{range}",
        "sources":{"g":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
        "layers":[
            {"id":"bg","type":"background","paint":{"background-color":"rgba(50,70,30,0.6)"}},
            {"id":"dot","type":"circle","source":"g","paint":{"circle-radius":20}},
            {"id":"label","type":"symbol","source":"g",
             "layout":{"text-field":"A","text-font":["Test Font"],"text-allow-overlap":true}}
        ]
    });
    let make = |view: View, style: &serde_json::Value| {
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        r.set_external_glyphs(true);
        assert_eq!(r.glyph_needs().len(), 1);
        r
    };
    let font = synthetic_glyph_range(&['A'], 16, 16, 16, 18);
    let supply = |r: &mut Renderer| r.provide_glyphs("Test Font", &[65], Some(&font));
    for pixel_ratio in [1., 2.] {
        let view = View { pixel_ratio, margin: 8, ..View::tile(0, 0, 0, 128) };
        let mut r = make(view, &style);
        assert!(r.prepare_base());
        assert_eq!(r.probe.path.get(), FramePath::Prepare);
        assert!(!r.prepare_base());
        supply(&mut r);
        assert!(r.kept.prepared().is_some());
        let mut reference = make(view, &style);
        supply(&mut reference);
        assert!(r.render().unwrap() == reference.render().unwrap());
        assert_eq!(r.probe.path.get(), FramePath::Prepared);
        assert_eq!(reference.probe.path.get(), FramePath::Clear);
        assert!(r.kept.prepared().is_none());

        let mut r = make(view, &style);
        assert!(r.prepare_base());
        let next = View { center: [20., 0.], ..view };
        r.set_view(next);
        assert!(r.kept.prepared().is_none());
        supply(&mut r);
        let mut reference = make(next, &style);
        supply(&mut reference);
        assert!(r.render().unwrap() == reference.render().unwrap());
    }
    style["layers"].as_array_mut().unwrap().swap(1, 2);
    // The dot above the label must still be painted after placement.
    let view = View::tile(0, 0, 0, 128);
    let mut r = make(view, &style);
    assert!(r.prepare_base());
    assert_eq!(r.kept.prepared().unwrap().next_layer, 1);
    supply(&mut r);
    let mut reference = make(view, &style);
    supply(&mut reference);
    assert!(r.render().unwrap() == reference.render().unwrap());
}

#[test]
fn static_base_survives_multiple_range_responses() {
    let style = serde_json::json!({
        "version":8, "glyphs":"/{fontstack}/{range}",
        "sources":{"g":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
        "layers":[
            {"id":"bg","type":"background","paint":{"background-color":"#234567"}},
            {"id":"label","type":"symbol","source":"g",
             "layout":{"text-field":"A字","text-font":["Test"],"text-allow-overlap":true}}
        ]
    });
    let make = || Renderer::new(&style.to_string(), View::tile(0, 0, 0, 128)).unwrap();
    let font = synthetic_glyph_range(&['A'], 16, 16, 16, 18);
    let mut r = make();
    let mut reference = make();
    let ranges = r.needs();
    assert_eq!(ranges.len(), 2);
    assert_eq!(reference.needs().len(), 2);
    assert!(r.prepare_base());
    for range in ranges {
        let data = range.url.ends_with("/0-255").then_some(font.as_slice());
        reference.provide(&range.url, data);
        r.provide(&range.url, data);
        assert!(r.kept.prepared().is_some());
    }
    assert!(r.needs().is_empty());
    assert!(r.render().unwrap() == reference.render().unwrap());
    assert!(r.kept.prepared().is_none());

    // A switch to host glyphs retires outstanding range URLs, but keeps the static pixels.
    let mut switched = make();
    assert_eq!(switched.needs().len(), 2);
    assert!(switched.prepare_base());
    let pixels = switched.kept.prepared().unwrap().pixels.as_ptr();
    switched.set_external_glyphs(true);
    assert!(switched.glyph_urls.borrow().is_empty());
    assert!(switched.needs().is_empty());
    assert_eq!(switched.glyph_needs().len(), 1);
    switched.provide_glyphs("Test", &['A' as u32, '字' as u32], Some(&font));
    assert_eq!(switched.kept.prepared().unwrap().pixels.as_ptr(), pixels);
    assert!(switched.render().unwrap() == reference.render().unwrap());
}

#[test]
fn static_base_only_crosses_proven_empty_icons() {
    let view = View::tile(0, 0, 0, 128);
    let font = synthetic_glyph_range(&['A'], 16, 16, 16, 18);
    for (filtered, matches, stop) in [(true, false, 4), (true, true, 2), (false, false, 2)] {
        let mut style = serde_json::json!({
            "version":8, "glyphs":"/{fontstack}/{range}",
            "sources":{"g":{"type":"geojson","data":{
                "type":"Feature","properties":{"arrow":matches},
                "geometry":{"type":"Point","coordinates":[0,0]}
            }}},
            "layers":[
                {"id":"bg","type":"background","paint":{"background-color":"red"}},
                {"id":"dot","type":"circle","source":"g","filter":["has","arrow"]},
                {"id":"arrow","type":"symbol","source":"g","filter":["==",["get","arrow"],true],
                 "layout":{"icon-image":"arrow"}},
                {"id":"overlay","type":"background","paint":{"background-color":"blue"}},
                {"id":"label","type":"symbol","source":"g",
                 "layout":{"text-field":"A","text-font":["Test Font"],"text-allow-overlap":true}},
                {"id":"top","type":"background","paint":{"background-color":"green"}}
            ]
        });
        if !filtered {
            style["layers"][1].as_object_mut().unwrap().remove("filter");
        }
        let make = || {
            let mut r = Renderer::new(&style.to_string(), view).unwrap();
            r.set_keep_buckets(false);
            r.set_external_glyphs(true);
            assert_eq!(r.glyph_needs().len(), 1);
            r
        };
        let finish = |mut r: Renderer| {
            r.provide_glyphs("Test Font", &[65], Some(&font));
            r.render().unwrap()
        };
        let mut r = make();
        assert!(r.prepare_base());
        let base = r.kept.prepared().unwrap();
        assert_eq!(base.next_layer, stop);
        assert_eq!(base.pixels[0], if stop == 4 { [0, 0, 255, 255] } else { [255, 0, 0, 255] });
        assert!(finish(r) == finish(make()));
    }
}

#[test]
fn static_base_stops_for_an_icon_on_either_tile() {
    let view = View { center: [0., 40.], height: 256, ..View::tile(2, 1, 1, 512) };
    let font = synthetic_glyph_range(&['A'], 16, 16, 16, 18);
    let icon = encode_png(&[255, 0, 0, 255].repeat(16 * 16), 16, 16).unwrap();
    for arrow_lon in [Some(-20), Some(20), None] {
        // The dot warms the shared filter on both sides of longitude zero.
        let point = |lon: i32| {
            serde_json::json!({
                "type":"Feature","properties":{"arrow":Some(lon) == arrow_lon},
                "geometry":{"type":"Point","coordinates":[lon,40]}
            })
        };
        let style = serde_json::json!({
            "version":8, "glyphs":"/{fontstack}/{range}",
            "sources":{"g":{"type":"geojson","buffer":0,"data":{
                "type":"FeatureCollection","features":[point(-20),point(20)]
            }}},
            "layers":[
                {"id":"dot","type":"circle","source":"g","filter":["has","arrow"]},
                {"id":"arrow","type":"symbol","source":"g","filter":["==",["get","arrow"],true],
                 "layout":{"icon-image":"arrow","icon-allow-overlap":true}},
                {"id":"label","type":"symbol","source":"g",
                 "layout":{"text-field":"A","text-font":["Test Font"]}}
            ]
        })
        .to_string();
        let make = || {
            let mut r = Renderer::new(&style, view).unwrap();
            r.set_keep_buckets(false);
            r.add_image("arrow", &icon, 1., false).unwrap();
            r.set_external_glyphs(true);
            assert_eq!(r.glyph_needs().len(), 1);
            assert_eq!(r.tile_layers(&r.sources["g"]).len(), 2);
            r
        };
        let finish = |mut r: Renderer| {
            r.provide_glyphs("Test Font", &[65], Some(&font));
            r.render().unwrap()
        };
        let mut r = make();
        assert!(r.prepare_base());
        assert_eq!(r.kept.prepared().unwrap().next_layer, if arrow_lon.is_some() { 1 } else { 2 });
        let pixels = finish(r);
        assert!(pixels == finish(make()));
        let red = pixels.as_chunks::<4>().0.iter().position(|px| *px == [255, 0, 0, 255]);
        assert_eq!(red.map(|i| i % 512 >= 256), arrow_lon.map(|lon| lon > 0));
    }
}

#[test]
fn external_glyphs_match_range_rendering_at_1x_and_2x() {
    let style = serde_json::json!({
        "version": 8,
        "glyphs": "{fontstack}/{range}.pbf",
        "sources": {
            "p": {
                "type": "geojson",
                "data": { "type": "Point", "coordinates": [0.0, 0.0] }
            }
        },
        "layers": [{
            "id": "lbl",
            "type": "symbol",
            "source": "p",
            "layout": {
                "text-field": "Aあ",
                "text-font": ["font"],
                "text-allow-overlap": true
            }
        }]
    })
    .to_string();

    let make_pbf = |cps: &[u32]| -> Vec<u8> {
        let varint = |mut n: u32| {
            let mut v = Vec::new();
            loop {
                let b = (n & 0x7f) as u8;
                n >>= 7;
                if n == 0 {
                    v.push(b);
                    break;
                }
                v.push(b | 0x80);
            }
            v
        };
        let field = |tag: u8, payload: &[u8]| {
            let mut out = vec![tag];
            out.extend(varint(payload.len() as u32));
            out.extend_from_slice(payload);
            out
        };
        let mut stack_body = Vec::new();
        for &cp in cps {
            let w = 8u8;
            let bmp = vec![255u8; (w as usize + 6) * 22];
            let mut g = vec![8];
            g.extend(varint(cp));
            g.extend(field(18, &bmp));
            g.extend([24, w, 32, 16, 40, 0, 48, 0, 56, w + 2]);
            stack_body.extend(field(26, &g));
        }
        field(10, &stack_body)
    };
    let combined = make_pbf(&['A' as u32, 'あ' as u32]);
    let range_ascii = make_pbf(&['A' as u32]);
    let range_kana = make_pbf(&['あ' as u32]);

    let cache = symbol::glyph_cache::GlyphCache::new(1 << 20);
    for (i, pixel_ratio) in [1.0, 2.0].into_iter().enumerate() {
        let mut view = View::tile(0, 0, 0, 128);
        view.pixel_ratio = pixel_ratio;

        // Range-based reference.
        let mut ref_r = Renderer::new(&style, view).unwrap();
        for res in ref_r.needs() {
            let data = if res.url.contains("0-255") { &range_ascii[..] } else { &range_kana[..] };
            ref_r.provide(&res.url, Some(data));
        }
        let expected = ref_r.render().unwrap();

        // External codepoint-based loading with shared GlyphCache.
        let mut ext_r = Renderer::new(&style, view).unwrap();
        ext_r.set_external_glyphs(true);
        ext_r.set_glyph_cache(&cache);
        assert!(ext_r.needs().is_empty(), "range URLs must be omitted in external mode");
        let glyph_needs = ext_r.glyph_needs();
        if i == 0 {
            assert_eq!(glyph_needs, vec![("font".to_string(), vec!['A' as u32, 'あ' as u32])]);
            assert!(matches!(ext_r.render(), Err(Error::NotReady)));
            ext_r.provide_glyphs("font", &['A' as u32, 'あ' as u32], Some(&combined));
            assert!(ext_r.glyph_needs().is_empty());
        } else {
            // @2x hits the shared cache populated by @1x with zero glyph requests.
            assert!(glyph_needs.is_empty());
        }
        let actual = ext_r.render().unwrap();
        assert_eq!(actual, expected, "pixel_ratio={pixel_ratio}");
        assert!(actual.iter().any(|&v| v != 0));
    }
}

#[test]
fn host_draws_ideographs_and_other_text_is_downloaded() {
    let style = serde_json::json!({
        "version": 8, "glyphs": "{fontstack}/{range}.pbf",
        "sources": {"p": {"type": "geojson", "data": {"type": "Point", "coordinates": [0.0, 0.0]}}},
        "layers": [{"id": "l", "type": "symbol", "source": "p", "layout": {"text-field": "A\u{3042}\u{6f22}", "text-font": ["font"]}}]
    })
    .to_string();
    let sdf = vec![255; 44 * 44];
    let glyph = |cp: char, sdf| LocalGlyph {
        codepoint: cp as u32,
        width: 16.0,
        height: 16.0,
        left: 0.0,
        top: -8.0,
        advance: 24.0,
        sdf,
    };
    for external in [false, true] {
        let mut r = Renderer::new(&style, View::tile(0, 0, 0, 128)).unwrap();
        r.set_external_glyphs(external);
        r.set_local_ideographs(true);
        let urls: Vec<_> = r.needs().into_iter().map(|n| n.url).collect();
        if external {
            assert!(urls.is_empty());
            assert_eq!(r.glyph_needs(), [("font".to_string(), vec!['A' as u32])]);
            r.provide_glyphs("font", &['A' as u32], None);
        } else {
            assert_eq!(urls, ["font/0-255.pbf"]);
            r.provide("font/0-255.pbf", None);
        }
        assert_eq!(r.local_glyph_needs(), [("font".to_string(), vec!['\u{3042}' as u32, '\u{6f22}' as u32])]);
        assert!(matches!(r.render(), Err(Error::NotReady)));
        // A bitmap of the wrong size leaves the character out, without asking again.
        r.provide_local_glyphs("font", &[glyph('\u{3042}', &sdf), glyph('\u{6f22}', &sdf[1..])]);
        assert!(r.local_glyph_needs().is_empty() && r.needs().is_empty() && r.glyph_needs().is_empty());
        let one = r.render().unwrap();
        assert!(one.iter().any(|&v| v != 0));
        let mut both = Renderer::new(&style, View::tile(0, 0, 0, 128)).unwrap();
        both.set_local_ideographs(true);
        both.provide("font/0-255.pbf", None);
        for n in both.needs() {
            both.provide(&n.url, None);
        }
        both.provide_local_glyphs("font", &[glyph('\u{3042}', &sdf), glyph('\u{6f22}', &sdf)]);
        assert_ne!(both.render().unwrap(), one);
    }
}

#[test]
fn shared_symbol_layout_group_deduplicates_glyph_plan_across_pans() {
    let style = serde_json::json!({
        "version": 8,
        "glyphs": "/{fontstack}/{range}.pbf",
        "sources": {
            "g": {"type": "geojson", "data": {"type": "Point", "coordinates": [0, 0]}}
        },
        "layers": [
            {
                "id": "label-fill",
                "type": "symbol",
                "source": "g",
                "layout": {"text-field": "A", "text-font": ["Test"], "text-allow-overlap": true},
                "paint": {"text-color": "#000000"}
            },
            {
                "id": "label-glow",
                "type": "symbol",
                "source": "g",
                "layout": {"text-field": "A", "text-font": ["Test"], "text-allow-overlap": true},
                "paint": {"text-color": "#ff0000", "text-opacity": 0.5}
            }
        ]
    })
    .to_string();
    let font = synthetic_glyph_range(&['A'], 16, 16, 16, 18);
    let v0 = View { center: [0.0, 0.0], zoom: 1.0, tiled: false, ..View::tile(0, 0, 0, 128) };
    let v1 = View { center: [10.0, 0.0], ..v0 };

    let mut r = Renderer::new(&style, v0).unwrap();
    // Both layers share one layout zoom group, so only the group leader populates `plan.labels`.
    assert_eq!(r.needs().into_iter().map(|n| n.url).collect::<Vec<_>>(), ["/Test/0-255.pbf"]);
    let planned_layers: std::collections::BTreeSet<usize> =
        r.glyph_plan.borrow().as_ref().unwrap().labels.keys().map(|&(idx, _)| idx).collect();
    assert_eq!(planned_layers.len(), 1);

    r.provide("/Test/0-255.pbf", Some(&font));
    let _ = r.render().unwrap();

    // Panning to a nearby view reuses the leader's cached `SymbolBucket` with zero relayout for
    // either layer in the shared group.
    r.set_view(v1);
    assert!(r.needs().is_empty());
    assert!(r.glyph_plan.borrow().as_ref().unwrap().labels.is_empty());
    let panned = r.render().unwrap();

    let mut fresh = Renderer::new(&style, v1).unwrap();
    for need in fresh.needs() {
        fresh.provide(&need.url, Some(&font));
    }
    assert_eq!(panned, fresh.render().unwrap());
}
