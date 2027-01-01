//! Raster and symbol fades.

use super::*;

#[test]
fn stationary_fades_track_state_changes() {
    for projection in ["mercator", "globe"] {
        check_fade_state_changes(projection);
    }
}

fn check_fade_state_changes(projection: &str) {
    let style = serde_json::json!({
        "version":8,"state":{"bg":{"default":"red"}},"sprite":"/sheet",
        "projection":{"type":projection},
        "sources":{"s":{"type":"geojson","data":{"type":"Feature","id":1,"properties":{},"geometry":{"type":"Point","coordinates":[0,0]}}}},
        "layers":[
            {"id":"bg","type":"background","paint":{"background-color":["global-state","bg"]}},
            {"id":"dot","type":"circle","source":"s","paint":{"circle-radius":24,"circle-color":["coalesce",["feature-state","color"],"red"]}},
            {"id":"i","type":"symbol","source":"s","minzoom":4,"layout":{"icon-image":"dot"}},
            {"id":"overlay","type":"circle","source":"s","paint":{"circle-color":"green","circle-opacity":0.3}}
        ]
    }).to_string();
    let view = View { width: 128, height: 128, tiled: false, ..View::tile(0, 0, 0, 512) };
    let make = || {
        let mut r = Renderer::new(&style, view).unwrap();
        r.provide("/sheet.json", Some(br#"{"dot":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
        r.provide("/sheet.png", Some(&encode_png(&[255; 256], 8, 8).unwrap()));
        r
    };
    let prime_fade = |r: &mut Renderer| {
        for (step, zoom) in [3., 4., 4.].into_iter().enumerate() {
            r.set_view(View { zoom, ..view });
            r.render_frame(0, Some(step as f64 / 5.)).unwrap();
        }
        assert!(r.kept.fade().is_some());
        assert!(r.fades.as_ref().unwrap().placed.is_some());
    };
    // A static render and a raster-only clock both retire the symbol clock.
    // Restarting it at the same camera must not revive the old background.
    for static_render in [false, true] {
        let mut r = make();
        prime_fade(&mut r);
        let settled = if static_render { r.render().unwrap() } else { r.render_frame_ms(0, Some(90.), 0.).unwrap().0 };
        assert!(r.kept.fade().is_none());
        assert!(r.fades.is_none());
        let (next, pending) = r.render_frame_ms(0, Some(110.), 180.).unwrap();
        assert!(!pending);
        assert_eq!(r.probe.path.get(), FramePath::Clear);
        assert!(next == settled);
    }

    // Updating global-state or feature-state during a stationary fade redraws immediately while
    // preserving fade animation history.
    for global in [false, true] {
        let mut r = make();
        prime_fade(&mut r);
        // Repeating empty state setters (as JS/WASM/Node/Python wrappers do on every draw)
        // must not drop the cached background or placements.
        r.set_global_state_json(None).unwrap();
        r.set_feature_states_json(None).unwrap();
        r.remove_feature_state("s", None, Some("1"), Some("color"));
        assert!(r.kept.fade().is_some());
        assert!(r.fades.as_ref().unwrap().placed.is_some());

        let x = if global {
            r.set_global_state_json(Some(r#"{"bg":"blue"}"#)).unwrap();
            10
        } else {
            r.set_feature_states_json(Some(r#"[{"source":"s","id":"1","state":{"color":"blue"}}]"#)).unwrap();
            80
        };
        let (pixels, pending) = r.render_frame(0, Some(0.6)).unwrap();
        assert!(pending);
        let offset = (64 * 128 + x) * 4;
        assert_eq!(&pixels[offset..offset + 4], &[0, 0, 255, 255], "global={global}");

        // A subsequent stationary frame repopulates the snapshot, and repeating the same
        // non-empty state keeps the refreshed stationary fade cache intact.
        let (pixels, pending) = r.render_frame(0, Some(0.65)).unwrap();
        assert!(pending);
        assert_eq!(&pixels[offset..offset + 4], &[0, 0, 255, 255], "global={global}");
        assert!(r.kept.fade().is_some(), "global={global}");
        assert!(r.fades.as_ref().unwrap().placed.is_some(), "global={global}");
        if global {
            r.set_global_state_json(Some(r#"{"bg":"blue"}"#)).unwrap();
        } else {
            r.set_feature_states_json(Some(r#"[{"source":"s","id":"1","state":{"color":"blue"}}]"#)).unwrap();
        }
        assert!(r.kept.fade().is_some(), "global={global}");
        assert!(r.fades.as_ref().unwrap().placed.is_some(), "global={global}");
    }

    // A JSON object and the typed color it serializes from have different paint semantics.
    {
        let mut r = make();
        let mut state = expression::Object::new();
        let blue = expression::Value::from(expression::color::Color::new(0., 0., 1., 1.));
        state.insert("color".into(), expression::Value::from_json(&blue.to_json()));
        r.set_feature_state("s", None, "1", &state);
        prime_fade(&mut r);
        state.insert("color".into(), blue);
        r.set_feature_state("s", None, "1", &state);
        let (pixels, _) = r.render_frame(0, Some(0.6)).unwrap();
        let offset = (64 * 128 + 80) * 4;
        assert_eq!(&pixels[offset..offset + 4], &[0, 0, 255, 255]);
        r.render_frame(0, Some(0.65)).unwrap();
        r.set_feature_state("s", None, "1", &state);
        assert!(r.kept.fade().is_some());
    }

    // Direct set/remove/clear feature-state APIs also invalidate on real changes and stay warm on no-ops.
    let mut r = make();
    prime_fade(&mut r);
    let mut obj = expression::Object::new();
    obj.insert("color".into(), expression::Value::String("blue".into()));
    r.set_feature_state("s", None, "1", &obj);
    let (pixels, pending) = r.render_frame(0, Some(0.6)).unwrap();
    assert!(pending);
    let offset = (64 * 128 + 80) * 4;
    assert_eq!(&pixels[offset..offset + 4], &[0, 0, 255, 255]);
    let (_, pending) = r.render_frame(0, Some(0.65)).unwrap();
    assert!(pending);
    assert!(r.kept.fade().is_some());
    r.set_feature_state("s", None, "1", &obj);
    assert!(r.kept.fade().is_some());

    r.remove_feature_state("s", None, Some("1"), Some("color"));
    let (pixels, pending) = r.render_frame(0, Some(0.8)).unwrap();
    assert!(pending);
    assert_eq!(&pixels[offset..offset + 4], &[255, 0, 0, 255]);

    r.set_feature_state("s", None, "1", &obj);
    r.render_frame(0, Some(0.9)).unwrap();
    r.clear_feature_states();
    let (pixels, _) = r.render_frame(0, Some(1.0)).unwrap();
    assert_eq!(&pixels[offset..offset + 4], &[255, 0, 0, 255]);
}

fn changing_icons() -> (Renderer, View) {
    let style = r#"{"version":8,"sprite":"/sheet",
            "sources":{"s":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
            "layers":[{"id":"i","type":"symbol","source":"s","layout":{
                "icon-image":["step",["zoom"],"red",4,"blue"]}}]}"#;
    let view = View { width: 128, height: 128, tiled: false, zoom: 3., ..View::tile(0, 0, 0, 512) };
    let mut r = Renderer::new(style, view).unwrap();
    r.provide("/sheet.json", Some(br#"{"red":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1},"blue":{"x":0,"y":8,"width":8,"height":8,"pixelRatio":1}}"#));
    let mut rgba = [255, 0, 0, 255].repeat(64);
    rgba.extend([0, 0, 255, 255].repeat(64));
    r.provide("/sheet.png", Some(&encode_png(&rgba, 8, 16).unwrap()));
    (r, view)
}

#[test]
fn changing_icons_interpolate_over_the_current_background() {
    let (mut r, view) = changing_icons();
    let mut draw = |zoom, time| {
        r.set_view(View { zoom, ..view });
        let (frame, _) = r.render_frame(0, Some(time)).unwrap();
        frame.as_chunks::<4>().0[64 * 128 + 64]
    };
    assert_eq!(draw(3., 0.), [255, 0, 0, 255]);
    assert_eq!(draw(4., 1.), [255, 0, 0, 255]);
    let mid = draw(4., 1.5);
    assert_eq!(mid[3], 255);
    assert!(mid[0].abs_diff(128) <= 1 && mid[2].abs_diff(128) <= 1, "{mid:?}");
    assert_eq!(draw(3., 1.5), mid);
    assert_eq!(draw(3., 2.), [255, 0, 0, 255]);
    draw(4., 3.);
    assert_eq!(draw(4., 4.), [0, 0, 255, 255]);
}

#[test]
fn zoom_keeps_targets_then_shortens_the_outgoing_fade() {
    let (mut r, view) = changing_icons();
    let mut draw = |zoom, time| {
        r.set_view(View { zoom, ..view });
        let (frame, pending) = r.render_frame(0, Some(time)).unwrap();
        (frame.as_chunks::<4>().0[64 * 128 + 64], pending)
    };
    let blue = [0, 0, 255, 255];
    let red = [255, 0, 0, 255];
    assert_eq!(draw(4.5, 0.), (blue, false));
    assert_eq!(draw(4.25, 0.25), (blue, false));
    // The target changes twice before a placement interval has elapsed.
    assert_eq!(draw(3.9, 0.5), (blue, true));
    assert_eq!(draw(4.1, 0.75).0, blue);
    assert_eq!(draw(3.75, 1.), (blue, true));
    // Zooming out 0.75 since the last commit advances the new fade by half.
    let (mid, pending) = draw(3.5, 1.25);
    assert!(pending && mid[3] == 255 && mid[0].abs_diff(128) <= 1 && mid[2].abs_diff(128) <= 1, "{mid:?}");
    assert_eq!(draw(3.5, 1.75), (red, false));
    // A stop must settle the deferred target even if the host skipped frames.
    assert_eq!(draw(3.75, 2.), (red, false));
    assert_eq!(draw(4.25, 2.25), (red, true));
    assert_eq!(draw(4.25, 3.25), (blue, false));
}

#[test]
fn zoom_uses_the_new_tile_anchor_for_an_unchanged_icon() {
    // The same point rounds to different screen pixels on the two source grids.
    let style = r#"{"version":8,"sprite":"/sheet",
        "sources":{"s":{"type":"geojson","data":{"type":"Point","coordinates":[0.4704,0]}}},
        "layers":[{"id":"i","type":"symbol","source":"s","layout":{"icon-image":"dot"}}]}"#;
    let view = View { width: 128, height: 128, tiled: false, zoom: 3., ..View::tile(0, 0, 0, 512) };
    let mut r = Renderer::new(style, view).unwrap();
    r.provide("/sheet.json", Some(br#"{"dot":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
    r.provide("/sheet.png", Some(&encode_png(&[255; 256], 8, 8).unwrap()));
    r.render_frame(0, Some(0.)).unwrap();
    r.set_view(View { zoom: 3.9, ..view });
    r.render_frame(0, Some(0.25)).unwrap();
    r.set_view(View { zoom: 4.1, ..view });
    let (moving, _) = r.render_frame(0, Some(0.5)).unwrap();
    let settled = r.render().unwrap();
    assert!(settled.contains(&255));
    assert!(moving == settled);
}

#[test]
fn clearing_cached_pixels_does_not_restart_a_deferred_zoom_fade() {
    let (mut cached, view) = changing_icons();
    let (mut fresh, _) = changing_icons();
    for (zoom, time) in [(4.5, 0.), (4.25, 0.), (3.5, 0.25), (3.5, 0.25), (3.5, 1.)] {
        cached.set_view(View { zoom, ..view });
        fresh.set_view(View { zoom, ..view });
        fresh.invalidate_frame();
        let (pixels, pending) = cached.render_frame(0, Some(time)).unwrap();
        let (expected, more) = fresh.render_frame(0, Some(time)).unwrap();
        assert_eq!(pending, more);
        assert!(pixels == expected, "zoom {zoom} at {time}");
    }
}

#[test]
fn zoom_does_not_hold_partial_placements_or_layers_past_minzoom() {
    let style = r#"{"version":8,"sprite":"/sheet",
        "sources":{"s":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
        "layers":[{"id":"i","type":"symbol","source":"s","minzoom":4,"layout":{"icon-image":"dot"}}]}"#;
    let view = View { width: 128, height: 128, tiled: false, zoom: 4., ..View::tile(0, 0, 0, 512) };
    let mut r = Renderer::new(style, view).unwrap();
    let draw = |r: &mut Renderer, zoom, time| {
        r.set_view(View { zoom, ..view });
        let (frame, pending) = r.render_frame(0, Some(time)).unwrap();
        (frame.as_chunks::<4>().0[64 * 128 + 64][3], pending)
    };
    assert_eq!(draw(&mut r, 4., 0.), (0, false));
    assert_eq!(draw(&mut r, 4.1, 0.25), (0, false));
    r.provide("/sheet.json", Some(br#"{"dot":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
    r.provide("/sheet.png", Some(&encode_png(&[255; 256], 8, 8).unwrap()));
    assert_eq!(draw(&mut r, 4.2, 0.5), (0, true));
    let (alpha, pending) = draw(&mut r, 4.3, 0.75);
    assert!(pending && alpha.abs_diff(64) <= 1, "{alpha}");
    assert_eq!(draw(&mut r, 4.3, 1.5), (255, false));
    assert_eq!(draw(&mut r, 4.2, 1.75), (255, false));
    let (alpha, pending) = draw(&mut r, 3.9, 2.);
    assert!(pending && alpha.abs_diff(204) <= 1, "{alpha}");
    assert_eq!(draw(&mut r, 3.9, 3.), (0, false));
}

#[test]
fn stationary_fades_match_full_redraw_with_overlays_and_reversal() {
    check_stationary_fades(false);
}

#[test]
fn globe_stationary_fades_match_full_redraw_with_overlays_and_reversal() {
    check_stationary_fades(true);
}

fn check_stationary_fades(globe: bool) {
    let mut style = serde_json::json!({
        "version":8,"sprite":"/sheet",
        "sources":{"s":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
        "layers":[
            {"id":"bg","type":"background","paint":{"background-color":["step",["zoom"],"blue",4,"red"]}},
            {"id":"base","type":"circle","source":"s","paint":{"circle-radius":8}},
            {"id":"i","type":"symbol","source":"s","minzoom":4,"layout":{"icon-image":"dot"}},
            {"id":"overlay","type":"circle","source":"s","paint":{"circle-color":"green","circle-opacity":0.3}}
        ]
    });
    let mut view = View { width: 128, height: 128, tiled: false, ..View::tile(0, 0, 0, 512) };
    if globe {
        style["projection"] = serde_json::json!({"type":"globe"});
        view = View { bearing: 37., pixel_ratio: 2., margin: 9, ..view };
    }
    let style = style.to_string();
    let make = || {
        let mut r = Renderer::new(&style, view).unwrap();
        let sheet = if globe { "/sheet@2x" } else { "/sheet" };
        r.provide(&format!("{sheet}.json"), Some(br#"{"dot":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
        r.provide(&format!("{sheet}.png"), Some(&encode_png(&[255; 256], 8, 8).unwrap()));
        r
    };
    let (mut cached, mut reference) = (make(), make());
    cached.enable_feature_queries();
    reference.enable_feature_queries();
    for (step, zoom) in [3., 4., 4., 4., 3., 3., 3., 4., 4., 4., 4., 4., 4., 4.].into_iter().enumerate() {
        let camera = View { zoom, ..view };
        cached.set_view(camera);
        reference.set_view(camera);
        assert_eq!(cached.active_warp().is_some_and(|w| w.is_globe()), globe);
        reference.invalidate_frame();
        let time = Some(step as f64 / 5.);
        let (pixels, pending) = cached.render_frame(0, time).unwrap();
        let (expected, more) = reference.render_frame(0, time).unwrap();
        assert_eq!(pending, more);
        assert!(pixels == expected, "frame {step}");
        let hits = cached.take_feature_index().unwrap();
        let query = r#"{"bounds":[64,64,64,64]}"#;
        let actual = hits.query_json(query).unwrap();
        assert_eq!(actual, reference.take_feature_index().unwrap().query_json(query).unwrap(), "frame {step}");
        assert!(actual.contains("base") && actual.contains("overlay"));
        if step == 3 {
            // Only the layer below the symbol comes from the saved index.
            let base = cached.kept.fade().unwrap();
            assert_eq!(base.queries.len(), 1);
            assert!(std::sync::Arc::ptr_eq(
                &base.queries[0],
                hits.snapshot_layers(&cached.style.layers)[1].as_ref().unwrap()
            ));
        }
        let fades = cached.fades.as_ref().unwrap();
        if step == 3 {
            assert_eq!(cached.probe.path.get(), FramePath::Fade);
            assert_eq!(reference.probe.path.get(), FramePath::Clear);
        }
        if step == 2 || step == 5 {
            let background = cached.kept.fade().unwrap();
            assert_eq!(background.pixels.len() * 4, pixels.len());
            assert!(fades.placed.is_some());
        }
        if step == 5 {
            // A late resource delivery invalidates both caches, even at
            // the same camera, without resetting the current animation.
            cached.provide("/late", None);
            let fades = cached.fades.as_ref().unwrap();
            assert!(fades.placed.is_none() && cached.kept.fade().is_none());
        }
        let fades = cached.fades.as_ref().unwrap();
        if step == 4 || !pending {
            assert!(cached.kept.fade().is_none());
            assert!(fades.placed.is_none());
        }
    }

    // At the physical pixel limit and one CSS column beyond it, only
    // the background copy is conditional on the memory budget.
    let limit = if globe { 1024 } else { 2048 };
    for width in [limit, limit + 1] {
        let mut r = make();
        for (step, zoom) in [3., 4., 4.].into_iter().enumerate() {
            r.set_view(View { width, height: limit, zoom, ..view });
            r.render_frame(0, Some(step as f64 / 5.)).unwrap();
        }
        let fades = r.fades.as_ref().unwrap();
        assert!(fades.pending && fades.placed.is_some());
        assert_eq!(r.kept.fade().is_some(), width == limit);
    }
}

// A state edit enables retained frames. At zoom 1 the red parent gives way to
// a blue child and a white icon appears at the center.
fn retained_zoom_fixture(raster_ms: f64) -> (Renderer, View, Vec<u8>) {
    let (style, red, blue, view) = raster_fade_fixture(Some(raster_ms));
    let mut style: J = serde_json::from_str(&style).unwrap();
    style["sprite"] = "/sheet".into();
    style["sources"]["s"] = serde_json::json!({"type":"geojson","data":{
        "type":"Feature","id":1,"properties":{},"geometry":{"type":"Point","coordinates":view.center}
    }});
    style["layers"].as_array_mut().unwrap().push(serde_json::json!({
        "id":"i","type":"symbol","source":"s","minzoom":1,"layout":{"icon-image":"dot"}
    }));
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    r.needs();
    r.provide("/tile/0/0/0", Some(&red));
    r.provide("/sheet.json", Some(br#"{"dot":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
    r.provide("/sheet.png", Some(&encode_png(&[255; 256], 8, 8).unwrap()));
    r.set_feature_states_json(Some(r#"[{"source":"s","id":1,"state":{"selected":true}}]"#)).unwrap();
    (r, View { zoom: 1., ..view }, blue)
}

#[test]
fn stopping_a_new_symbol_fade_draws_the_settled_icon() {
    for static_render in [true, false] {
        let (mut r, zoomed, blue) = retained_zoom_fixture(0.);
        r.render_frame_ms(0, Some(0.), 200.).unwrap();
        assert!(r.kept.retained().is_some());
        r.set_view(zoomed);
        r.needs();
        r.provide("/tile/1/0/0", Some(&blue));
        let (first, pending) = r.render_frame_ms(0, Some(100.), 200.).unwrap();
        assert!(pending);
        let center = |pixels: &[u8]| pixels.as_chunks::<4>().0[64 * 128 + 64];
        assert_eq!(center(&first), [0, 0, 255, 255]);
        assert!(r.retained_rgba().is_none());
        let settled = if static_render {
            r.render().unwrap()
        } else {
            let (pixels, pending) = r.render_frame_ms(0, Some(110.), 0.).unwrap();
            assert!(!pending);
            pixels
        };
        assert_eq!(center(&settled), [255; 4]);
        assert_eq!(center(r.retained_rgba().unwrap().0), [255; 4]);
    }
}

#[test]
fn starting_fade_clocks_on_a_retained_view_seeds_the_next_zoom() {
    for symbols in [false, true] {
        let (mut r, zoomed, blue) = retained_zoom_fixture(if symbols { 0. } else { 300. });
        // Start just one clock on the unchanged view.
        if symbols {
            r.render_frame_ms(0, Some(0.), 0.).unwrap();
        } else {
            r.render().unwrap();
        }
        assert!(r.kept.retained().is_some());
        let duration = if symbols { 200. } else { 0. };
        let (_, pending) = r.render_frame_ms(0, Some(10.), duration).unwrap();
        assert!(!pending);
        // Once the clock has started, unchanged frames can be reused as usual.
        let (next, _) = r.render_frame_ms_output(0, Some(20.), duration).unwrap();
        assert!(matches!(next, FrameOutput::Retained(_, Some(update)) if update.rects.is_empty()));
        r.set_view(zoomed);
        r.needs();
        r.provide("/tile/1/0/0", Some(&blue));
        let sample = |r: &mut Renderer, ms| {
            let (pixels, pending) = r.render_frame_ms(0, Some(ms), duration).unwrap();
            let index = if symbols { 64 * 128 + 64 } else { 0 };
            (pixels.as_chunks::<4>().0[index], pending)
        };
        let (start, end, ms) =
            if symbols { ([0, 0, 255, 255], [255; 4], duration) } else { ([255, 0, 0, 255], [0, 0, 255, 255], 300.) };
        assert_eq!(sample(&mut r, 100.), (start, true));
        let (mid, pending) = sample(&mut r, 100. + ms / 2.);
        assert!(pending && mid != start && mid != end);
        assert_eq!(sample(&mut r, 101. + ms), (end, false));
    }
}

#[test]
fn retention_waits_for_both_zoom_fades_in_either_order() {
    for (raster_ms, symbol_ms) in [(100., 300.), (300., 100.)] {
        let (mut r, zoomed, blue) = retained_zoom_fixture(raster_ms);
        r.render_frame_ms(0, Some(0.), symbol_ms).unwrap();
        r.set_view(zoomed);
        r.needs();
        r.provide("/tile/1/0/0", Some(&blue));
        for ms in [100., 250.] {
            let (_, pending) = r.render_frame_ms(0, Some(ms), symbol_ms).unwrap();
            assert!(pending);
            assert!(r.retained_rgba().is_none());
        }
        let (settled, pending) = r.render_frame_ms(0, Some(500.), symbol_ms).unwrap();
        assert!(!pending);
        // A draw entered during a symbol fade can require a further settled frame.
        let (again, pending) = r.render_frame_ms(0, Some(550.), symbol_ms).unwrap();
        assert!(!pending);
        assert_eq!(again, settled);
        assert_eq!(r.retained_rgba().unwrap().0, settled);
    }
}

#[test]
fn raster_crossfade_survives_retained_frames_and_offscreen_edits() {
    let (style, red, blue, view) = raster_fade_fixture(Some(300.0));
    let mut style: serde_json::Value = serde_json::from_str(&style).unwrap();
    let point = |lon: f64| {
        serde_json::json!({
            "type": "Feature", "id": 1, "properties": {},
            "geometry": {"type": "Point", "coordinates": [lon, 60.0]}
        })
    };
    style["sources"]["s"] = serde_json::json!({
        "type": "geojson", "data": {"type": "FeatureCollection", "features": [point(50.0)]}
    });
    style["layers"].as_array_mut().unwrap().push(serde_json::json!({
        "type": "circle", "source": "s", "id": "dot", "paint": {"circle-radius": 3}
    }));

    // Enable retention, then either zoom immediately or first redraw zero or two rectangles.
    let style = style.to_string();
    for (start, next) in [(60.0, None), (60.0, Some((70.0, 0))), (-115.0, Some((-65.0, 2)))] {
        let mut r = Renderer::new(&style, view).unwrap();
        assert_eq!(r.needs().len(), 1);
        r.provide("/tile/0/0/0", Some(&red));
        r.render_frame_ms(0, Some(0.0), 0.0).unwrap();
        r.update_geojson("s", &[point(start)], &[]).unwrap();
        r.render_frame_ms(0, Some(100.0), 0.0).unwrap();
        assert!(r.kept.retained().is_some());
        if let Some((lon, count)) = next {
            r.update_geojson("s", &[point(lon)], &[]).unwrap();
            assert_eq!(r.kept.retained().unwrap().dirty.as_ref().unwrap().len(), count);
            r.render_frame_ms(0, Some(200.0), 0.0).unwrap();
        }
        r.set_view(View { zoom: 1.0, ..view });
        assert_eq!(r.needs().len(), 1);
        r.provide("/tile/1/0/0", Some(&blue));
        for (ms, expected, pending) in
            [(500.0, [255, 0, 0, 255], true), (650.0, [128, 0, 128, 255], true), (801.0, [0, 0, 255, 255], false)]
        {
            let (pixels, animate) = r.render_frame_ms(0, Some(ms), 0.0).unwrap();
            assert_eq!(pixels.as_chunks::<4>().0[64 * 128 + 64], expected, "next={next:?} ms={ms}");
            assert_eq!(animate, pending, "next={next:?} ms={ms}");
            assert_eq!(r.kept.retained().is_some(), !pending, "next={next:?} ms={ms}");
        }
    }
}

#[test]
fn raster_crossfade_matches_gl_js_curve_and_cleans_up() {
    for (duration, symbol_fade_duration) in [(Some(300.0), 180.0), (None, 180.0), (Some(300.0), 0.0)] {
        let (style, red, blue, view) = raster_fade_fixture(duration);
        let mut r = Renderer::new(&style, view).unwrap();
        let center = |rgba: &[u8]| rgba.as_chunks::<4>().0[64 * 128 + 64];

        // Load and display parent tile (0/0/0) at zoom 0.
        assert_eq!(r.needs(), [Resource { url: "/tile/0/0/0".into() }]);
        r.provide("/tile/0/0/0", Some(&red));
        let (parent, animated) = r.render_frame_ms(0, Some(0.0), symbol_fade_duration).unwrap();
        assert_eq!(center(&parent), [255, 0, 0, 255]);
        assert!(!animated);

        // Zoom to 1 while child tile (1/0/0) is still pending: parent red shows as fallback.
        r.set_view(View { zoom: 1.0, ..view });
        assert_eq!(r.needs(), [Resource { url: "/tile/1/0/0".into() }]);
        let (pending, animated) = r.render_frame_ms(0, Some(500.0), symbol_fade_duration).unwrap();
        assert_eq!(center(&pending), [255, 0, 0, 255]);
        assert!(!animated);

        // Child arrives at t = 500 ms: crossfade over 300 ms independently of symbolFadeDuration.
        r.provide("/tile/1/0/0", Some(&blue));
        assert!(r.needs().is_empty());

        let expected = [
            (0.0, [255u8, 0, 0, 255], true),
            (75.0, [191, 0, 64, 255], true),
            (150.0, [128, 0, 128, 255], true),
            (225.0, [64, 0, 191, 255], true),
            (301.0, [0, 0, 255, 255], false),
        ];
        for (dt, want, want_animated) in expected {
            let (frame, animated) = r.render_frame_ms(0, Some(500.0 + dt), symbol_fade_duration).unwrap();
            let got = center(&frame);
            assert_eq!(animated, want_animated, "duration={duration:?} symbol_fade={symbol_fade_duration} dt={dt}");
            for ch in 0..4 {
                assert!(
                    got[ch].abs_diff(want[ch]) <= 1,
                    "duration={duration:?} symbol_fade={symbol_fade_duration} dt={dt}: got={got:?} want={want:?}"
                );
            }
        }
        // Completed fade entries are cleaned up; symbol fades remain unallocated when duration == 0.
        assert!(r.raster_fades.as_ref().unwrap().active.is_empty());
        if symbol_fade_duration == 0.0 {
            assert!(r.fades.is_none());
        }
    }
}

#[test]
fn raster_zoom_out_reverses_smoothly_and_settles() {
    let (style, red, blue, view) = raster_fade_fixture(Some(400.));
    let mut r = Renderer::new(&style, View { zoom: 1., ..view }).unwrap();
    let sample = |r: &mut Renderer, ms| {
        let (pixels, pending) = r.render_frame_ms(0, Some(ms), 0.).unwrap();
        (pixels.as_chunks::<4>().0[64 * 128 + 64], pending)
    };
    r.needs();
    r.provide("/tile/1/0/0", Some(&blue));
    assert_eq!(sample(&mut r, 0.), ([0, 0, 255, 255], false));
    r.set_view(view);
    assert_eq!(sample(&mut r, 100.), ([0, 0, 255, 255], false));
    r.provide("/tile/0/0/0", Some(&red));
    assert_eq!(sample(&mut r, 200.), ([0, 0, 255, 255], true));
    r.set_view(View { zoom: 1., ..view });
    assert_eq!(sample(&mut r, 200.), ([0, 0, 255, 255], false));
    r.set_view(view);
    assert_eq!(sample(&mut r, 200.), ([0, 0, 255, 255], true));
    assert_eq!(sample(&mut r, 300.), ([64, 0, 191, 255], true));
    r.set_view(View { zoom: 1., ..view });
    assert_eq!(sample(&mut r, 300.), ([64, 0, 191, 255], true));
    assert_eq!(sample(&mut r, 400.), ([0, 0, 255, 255], false));
    r.set_view(view);
    assert_eq!(sample(&mut r, 500.), ([0, 0, 255, 255], true));
    let mid = sample(&mut r, 700.);
    assert_eq!(mid, ([128, 0, 128, 255], true));
    assert_eq!(sample(&mut r, 700.), mid);
    assert_eq!(sample(&mut r, 900.), ([255, 0, 0, 255], false));
    assert_eq!(sample(&mut r, 901.), ([255, 0, 0, 255], false));
    assert!(r.raster_fades.as_ref().unwrap().rendered[&0].departing.is_empty());
    r.set_view(View { zoom: 1., ..view });
    assert_eq!(sample(&mut r, 1000.), ([255, 0, 0, 255], true));
    assert_eq!(sample(&mut r, 1100.), ([191, 0, 64, 255], true));
    r.set_view(view);
    assert_eq!(sample(&mut r, 1100.), ([191, 0, 64, 255], true));
    assert_eq!(sample(&mut r, 1200.), ([255, 0, 0, 255], false));
}

#[test]
fn raster_zoom_out_does_not_fade_a_child_from_an_old_pan() {
    let (style, red, blue, view) = raster_fade_fixture(Some(400.));
    let mut r = Renderer::new(&style, View { zoom: 1., ..view }).unwrap();
    r.needs();
    r.provide("/tile/1/0/0", Some(&blue));
    r.render_frame_ms(0, Some(0.), 0.).unwrap();
    r.set_view(View { center: [90., 60.], zoom: 1., ..view });
    r.needs();
    r.provide("/tile/1/1/0", Some(&blue));
    r.render_frame_ms(0, Some(10.), 0.).unwrap();
    r.set_view(View { center: [0., 60.], ..view });
    r.needs();
    r.provide("/tile/0/0/0", Some(&red));
    let (pixels, pending) = r.render_frame_ms(0, Some(20.), 0.).unwrap();
    assert!(pending);
    let row = &pixels.as_chunks::<4>().0[64 * 128..65 * 128];
    assert!(row[..64].iter().all(|p| *p == [255, 0, 0, 255]));
    assert!(row[64..].iter().all(|p| *p == [0, 0, 255, 255]));
}

#[test]
fn raster_zoom_out_does_not_evict_children_before_the_fade() {
    let (style, red, blue, view) = raster_fade_fixture(Some(400.));
    let mut style: serde_json::Value = serde_json::from_str(&style).unwrap();
    style["sources"]["r"]["maxzoom"] = serde_json::json!(4);
    let view = View { width: 1280, height: 1280, center: [0., 0.], pixel_ratio: 0.25, ..view };
    for depth in [1., 2.] {
        let mut r = Renderer::new(&style.to_string(), View { zoom: 2. + depth, ..view }).unwrap();
        let children = r.needs();
        assert!(children.len() > MAX_CACHED_TILES);
        for resource in children {
            r.provide(&resource.url, Some(&blue));
        }
        let (start, _) = r.render_frame_ms(0, Some(0.), 0.).unwrap();
        r.set_view(View { zoom: 2., ..view });
        for resource in r.needs() {
            r.provide(&resource.url, Some(&red));
        }
        // No departing child has been stamped at this zoom yet. Cancelling
        // here must leave even the oldest ones available for the retry.
        let count = r.sources["r"].tiles().unwrap().len();
        assert!(r.render_frame_ms_until(0, Some(90.), 0., Some(&|| true)).unwrap().is_none());
        assert_eq!(r.sources["r"].tiles().unwrap().len(), count);
        let (first, pending) = r.render_frame_ms(0, Some(100.), 0.).unwrap();
        assert!(pending);
        let center = |pixels: &[u8]| pixels.as_chunks::<4>().0[160 * 320 + 160];
        assert_eq!(center(&start), [0, 0, 255, 255]);
        assert_eq!(center(&first), center(&start));
        // All 16 previously visible tiles cover the middle of the new
        // view, including corners that would be evicted first.
        for y in [128, 191] {
            for x in [128, 191] {
                assert_eq!(first.as_chunks::<4>().0[y * 320 + x], [0, 0, 255, 255]);
            }
        }
        let (end, pending) = r.render_frame_ms(0, Some(500.), 0.).unwrap();
        assert!(!pending);
        assert_eq!(center(&end), [255, 0, 0, 255]);
    }
}

#[test]
fn raster_crossfade_zero_duration_switches_immediately() {
    let (style, red, blue, view) = raster_fade_fixture(Some(0.0));
    let mut r = Renderer::new(&style, view).unwrap();
    let center = |rgba: &[u8]| rgba.as_chunks::<4>().0[64 * 128 + 64];

    r.needs();
    r.provide("/tile/0/0/0", Some(&red));
    let (parent, animated) = r.render_frame_ms(0, Some(0.0), 180.0).unwrap();
    assert_eq!(center(&parent), [255, 0, 0, 255]);
    assert!(!animated);

    r.set_view(View { zoom: 1.0, ..view });
    r.needs();
    let (pending, animated) = r.render_frame_ms(0, Some(500.0), 180.0).unwrap();
    assert_eq!(center(&pending), [255, 0, 0, 255]);
    assert!(!animated);

    r.provide("/tile/1/0/0", Some(&blue));
    let (arrived, animated) = r.render_frame_ms(0, Some(500.0), 180.0).unwrap();
    assert_eq!(center(&arrived), [0, 0, 255, 255]);
    assert!(!animated);
    assert!(r.raster_fades.as_ref().unwrap().active.is_empty());
}

fn active_raster_fade() -> (Renderer, String) {
    let (style, red, blue, view) = raster_fade_fixture(Some(300.0));
    let mut r = Renderer::new(&style, view).unwrap();
    r.needs();
    r.provide("/tile/0/0/0", Some(&red));
    r.render_frame_ms(0, Some(0.0), 0.0).unwrap();
    r.set_view(View { zoom: 1.0, ..view });
    r.needs();
    r.render_frame_ms(0, Some(500.0), 0.0).unwrap();
    r.provide("/tile/1/0/0", Some(&blue));
    assert!(r.render_frame_ms(0, Some(500.0), 0.0).unwrap().1);

    (r, style)
}

#[test]
fn interrupted_raster_draw_keeps_the_previous_crossfade() {
    let (mut reference, _) = active_raster_fade();
    let expected = reference.render_frame_ms(0, Some(650.), 0.).unwrap();
    let mut completed = false;
    for stop in 1..=16 {
        let (mut r, _) = active_raster_fade();
        let polls = std::cell::Cell::new(0);
        let interrupt = || {
            polls.set(polls.get() + 1);
            polls.get() == stop
        };
        if r.render_frame_ms_until(0, Some(600.), 0., Some(&interrupt)).unwrap().is_some() {
            completed = true;
            break;
        }
        assert!(r.render_frame_ms(0, Some(650.), 0.).unwrap() == expected, "checkpoint {stop}");
    }
    assert!(completed);
}

#[test]
fn moving_raster_preserves_its_crossfade() {
    let (style, red, blue, view) = raster_fade_fixture(Some(300.0));
    let mut doc: J = serde_json::from_str(&style).unwrap();
    doc["layers"].as_array_mut().unwrap().push(serde_json::json!({
        "id":"hidden", "type":"background", "layout":{"visibility":"none"}
    }));
    let mut r = Renderer::new(&doc.to_string(), view).unwrap();
    r.needs();
    r.provide("/tile/0/0/0", Some(&red));
    r.render_frame_ms(0, Some(0.0), 0.0).unwrap();
    r.set_view(View { zoom: 1.0, ..view });
    r.needs();
    r.render_frame_ms(0, Some(500.0), 0.0).unwrap();
    r.provide("/tile/1/0/0", Some(&blue));
    assert!(r.render_frame_ms(0, Some(500.0), 0.0).unwrap().1);
    let before = r.render_frame_ms(0, Some(600.0), 0.0).unwrap();
    r.apply_layer_edits([LayerEdit::move_layer("r", None)]).unwrap();
    assert!(r.raster_fades.as_ref().unwrap().active.keys().any(|(i, _)| *i == 1));
    assert!(before == r.render_frame_ms(0, Some(600.0), 0.0).unwrap());
}

#[test]
fn set_style_keeps_a_raster_fade_while_its_layer_and_tiles_remain() {
    let (mut r, style) = active_raster_fade();
    let halfway = r.render_frame_ms(0, Some(650.0), 0.0).unwrap();
    assert!(halfway.1);
    let edit = |change: &dyn Fn(&mut J)| {
        let mut doc: J = serde_json::from_str(&style).unwrap();
        change(&mut doc);
        doc.to_string()
    };
    let draw = |next: &str| {
        let (mut r, _) = active_raster_fade();
        r.set_style(next).unwrap();
        r.needs();
        r.render_frame_ms(0, Some(650.0), 0.0).unwrap()
    };
    let kept = [
        style.clone(),
        edit(&|doc| doc["name"] = "renamed".into()),
        // The layer moves to another index.
        edit(&|doc| {
            let hidden = serde_json::json!({"id":"hidden", "type":"background", "layout":{"visibility":"none"}});
            doc["layers"].as_array_mut().unwrap().insert(0, hidden);
        }),
    ];
    for next in kept {
        assert!(draw(&next) == halfway, "{next}");
    }

    // A new layer identity or new tiles must not blend with the old picture.
    let renamed = edit(&|doc| {
        for layer in doc["layers"].as_array_mut().unwrap() {
            layer["id"] = format!("{}-next", layer["id"].as_str().unwrap()).into();
        }
    });
    let (settled, pending) = draw(&renamed);
    assert!(!pending);
    assert_eq!(settled.as_chunks::<4>().0[64 * 128 + 64], [0, 0, 255, 255]);
    let moved = edit(&|doc| {
        for source in doc["sources"].as_object_mut().unwrap().values_mut() {
            source["tiles"] = serde_json::json!(["/other/{z}/{x}/{y}"]);
        }
    });
    let (mut r, _) = active_raster_fade();
    r.set_style(&moved).unwrap();
    assert!(!r.needs().is_empty());
    let fades = r.raster_fades.as_ref().unwrap();
    assert!(fades.active.is_empty() && fades.rendered.values().all(|h| h.visible.is_empty()));
}

#[test]
fn legacy_frame_clock_clears_an_active_raster_fade() {
    let (mut r, _) = active_raster_fade();
    let (settled, pending) = r.render_frame(0, Some(1.0)).unwrap();
    assert!(!pending);
    assert_eq!(settled.as_chunks::<4>().0[64 * 128 + 64], [0, 0, 255, 255]);
    assert!(r.raster_fades.is_none());
}

#[test]
fn static_and_tiled_renders_never_fade_rasters() {
    let (style, red, blue, view) = raster_fade_fixture(Some(300.0));
    let center = |rgba: &[u8]| rgba.as_chunks::<4>().0[64 * 128 + 64];

    // Static render() never fades even after rendering the parent tile.
    let mut r = Renderer::new(&style, view).unwrap();
    r.needs();
    r.provide("/tile/0/0/0", Some(&red));
    assert_eq!(center(&r.render().unwrap()), [255, 0, 0, 255]);
    r.set_view(View { zoom: 1.0, ..view });
    r.needs();
    r.provide("/tile/1/0/0", Some(&blue));
    assert_eq!(center(&r.render().unwrap()), [0, 0, 255, 255]);
    assert!(r.raster_fades.is_none());

    // Static render() also resets an active render_frame fade sequence.
    let mut r = Renderer::new(&style, view).unwrap();
    r.needs();
    r.provide("/tile/0/0/0", Some(&red));
    r.render_frame_ms(0, Some(0.0), 0.0).unwrap();
    r.set_view(View { zoom: 1.0, ..view });
    r.needs();
    r.render_frame_ms(0, Some(500.0), 0.0).unwrap();
    r.provide("/tile/1/0/0", Some(&blue));
    assert_eq!(center(&r.render().unwrap()), [0, 0, 255, 255]);
    assert!(r.raster_fades.is_none());

    // Tiled views never fade even when drawn through render_frame().
    let tiled = View { tiled: true, ..view };
    let mut r = Renderer::new(&style, tiled).unwrap();
    r.needs();
    r.provide("/tile/0/0/0", Some(&red));
    let (parent, animated) = r.render_frame_ms(0, Some(0.0), 0.0).unwrap();
    assert_eq!(center(&parent), [255, 0, 0, 255]);
    assert!(!animated);
    r.set_view(View { zoom: 1.0, ..tiled });
    r.needs();
    r.provide("/tile/1/0/0", Some(&blue));
    let (child, animated) = r.render_frame_ms(0, Some(500.0), 0.0).unwrap();
    assert_eq!(center(&child), [0, 0, 255, 255]);
    assert!(!animated);
    assert!(r.raster_fades.is_none());
}

#[test]
fn globe_scanline_switches_between_settled_and_fading_tiles() {
    let (style, red, blue, view) = raster_fade_fixture(Some(300.));
    let mut style: J = serde_json::from_str(&style).unwrap();
    style["projection"] = serde_json::json!({"type":"globe"});
    let view = View { center: [0., 45.], ..view };
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    r.needs();
    r.provide("/tile/0/0/0", Some(&red));
    r.render_frame_ms(0, Some(0.), 0.).unwrap();

    r.set_view(View { zoom: 1., ..view });
    for res in r.needs() {
        if res.url != "/tile/1/1/0" {
            r.provide(&res.url, Some(&blue));
        }
    }
    r.render_frame_ms(0, Some(100.), 0.).unwrap();
    r.provide("/tile/1/1/0", Some(&blue));
    r.render_frame_ms(0, Some(300.), 0.).unwrap();
    let (rgba, pending) = r.render_frame_ms(0, Some(450.), 0.).unwrap();
    assert!(pending);
    let pixels = rgba.as_chunks::<4>().0;
    for y in [63, 64] {
        assert_eq!(pixels[y * 128 + 32], [0, 0, 255, 255]);
        assert_eq!(pixels[y * 128 + 96], [128, 0, 128, 255]);
    }
}

#[test]
fn raster_crossfade_works_in_globe_direct_path_and_alongside_symbol_fade() {
    let style = serde_json::json!({
        "version": 8,
        "projection": { "type": "globe" },
        "sources": {
            "r": { "type": "raster", "tiles": ["/tile/{z}/{x}/{y}"], "tileSize": 512, "maxzoom": 1 }
        },
        "layers": [{ "id": "r", "type": "raster", "source": "r", "paint": { "raster-fade-duration": 300 } }]
    })
    .to_string();
    let red = encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap();
    let blue = encode_png(&[0, 0, 255, 255].repeat(16), 4, 4).unwrap();
    let view = View {
        center: [-90.0, 45.0],
        zoom: 0.0,
        bearing: 0.0,
        width: 128,
        height: 128,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let mut r = Renderer::new(&style, view).unwrap();
    let center = |rgba: &[u8]| rgba.as_chunks::<4>().0[64 * 128 + 64];

    r.needs();
    r.provide("/tile/0/0/0", Some(&red));
    let (parent, animated) = r.render_frame_ms(0, Some(0.0), 0.0).unwrap();
    assert_eq!(center(&parent), [255, 0, 0, 255]);
    assert!(!animated);

    r.set_view(View { zoom: 1.0, ..view });
    for res in r.needs() {
        if res.url == "/tile/1/0/0" {
            continue;
        }
        r.provide(&res.url, Some(&red));
    }
    let (pending, animated) = r.render_frame_ms(0, Some(500.0), 0.0).unwrap();
    assert_eq!(center(&pending), [255, 0, 0, 255]);
    assert!(!animated);

    r.provide("/tile/1/0/0", Some(&blue));
    for (dt, want, want_animated) in
        [(0.0, [255u8, 0, 0, 255], true), (150.0, [128, 0, 128, 255], true), (301.0, [0, 0, 255, 255], false)]
    {
        let (frame, animated) = r.render_frame_ms(0, Some(500.0 + dt), 0.0).unwrap();
        let got = center(&frame);
        assert_eq!(animated, want_animated, "globe dt={dt}");
        for ch in 0..4 {
            assert!(got[ch].abs_diff(want[ch]) <= 1, "globe dt={dt}: got={got:?} want={want:?}");
        }
    }
    assert!(r.raster_fades.as_ref().unwrap().active.is_empty());

    // A stationary symbol fade must not freeze an animating raster layer beneath it.
    for projection in ["mercator", "globe"] {
        check_raster_under_fading_symbol(projection, view, &red, &blue);
    }
}

fn check_raster_under_fading_symbol(projection: &str, view: View, red: &[u8], blue: &[u8]) {
    let mixed_style = serde_json::json!({
        "version": 8,
        "projection": { "type": projection },
        "sprite": "/sheet",
        "sources": {
            "r": { "type": "raster", "tiles": ["/tile/{z}/{x}/{y}"], "tileSize": 512, "maxzoom": 1 },
            "s": { "type": "geojson", "data": { "type": "Point", "coordinates": [-90.0, 60.0] } }
        },
        "layers": [
            { "id": "r", "type": "raster", "source": "r", "paint": { "raster-fade-duration": 300 } },
            { "id": "i", "type": "symbol", "source": "s", "minzoom": 1, "layout": { "icon-image": "dot" } }
        ]
    })
    .to_string();
    let view = View { center: [-90.0, 60.0], zoom: 0.0, ..view };
    let mut r = Renderer::new(&mixed_style, view).unwrap();
    r.needs();
    r.provide("/sheet.json", Some(br#"{"dot":{"x":0,"y":0,"width":4,"height":4,"pixelRatio":1}}"#));
    r.provide("/sheet.png", Some(&encode_png(&[255; 64], 4, 4).unwrap()));
    r.provide("/tile/0/0/0", Some(red));
    r.render_frame_ms(0, Some(0.0), 200.0).unwrap();
    r.set_view(View { zoom: 1.0, ..view });
    for res in r.needs() {
        if res.url != "/tile/1/0/0" {
            r.provide(&res.url, Some(red));
        }
    }
    r.render_frame_ms(0, Some(500.0), 200.0).unwrap();
    r.provide("/tile/1/0/0", Some(blue));
    let corner = |rgba: &[u8]| rgba.as_chunks::<4>().0[4 * 128 + 4];
    let (f0, a0) = r.render_frame_ms(0, Some(500.0), 200.0).unwrap();
    assert!(a0);
    assert_eq!(corner(&f0), [255, 0, 0, 255]);
    let (f1, a1) = r.render_frame_ms(0, Some(650.0), 200.0).unwrap();
    assert!(a1);
    assert!(r.kept.fade().is_none());
    let got = corner(&f1);
    assert!(got[0].abs_diff(128) <= 1 && got[2].abs_diff(128) <= 1, "{got:?}");
    let (f2, a2) = r.render_frame_ms(0, Some(801.0), 200.0).unwrap();
    assert!(!a2);
    assert_eq!(corner(&f2), [0, 0, 255, 255]);
}

#[test]
fn set_style_preserves_compatible_symbol_fades_without_stale_queries() {
    let make_style = |bg: &str,
                      extra_below: bool,
                      include_symbol: bool,
                      placement: &str,
                      sprite: &str,
                      projection: &str| {
        let mut layers = vec![serde_json::json!({
            "id": "bg",
            "type": "background",
            "paint": { "background-color": bg }
        })];
        if extra_below {
            layers.push(serde_json::json!({
                "id": "filler",
                "type": "circle",
                "source": "s",
                "paint": { "circle-radius": 1, "circle-opacity": 0.0 }
            }));
        }
        if include_symbol {
            layers.push(serde_json::json!({
                "id": "i",
                "type": "symbol",
                "source": "s",
                "minzoom": 4,
                "layout": { "icon-image": "dot", "symbol-placement": placement }
            }));
        }
        serde_json::json!({
            "version": 8,
            "sprite": sprite,
            "projection": { "type": projection },
            "sources": {
                "s": {
                    "type": "geojson",
                    "data": { "type": "Feature", "id": 7, "properties": {}, "geometry": { "type": "Point", "coordinates": [0.0, 0.0] } }
                }
            },
            "layers": layers
        })
        .to_string()
    };
    let view = View { width: 128, height: 128, tiled: false, ..View::tile(0, 0, 0, 512) };
    let px = |rgba: &[u8], x: usize, y: usize| rgba.as_chunks::<4>().0[y * 128 + x];
    let sprite_png = encode_png(&[255; 256], 8, 8).unwrap();
    let new_renderer = |style: &str| {
        let mut r = Renderer::new(style, view).unwrap();
        r.enable_feature_queries();
        r.provide("/sheet.json", Some(br#"{"dot":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
        r.provide("/sheet.png", Some(&sprite_png));
        r
    };
    let symbol_hits = |r: &mut Renderer| -> usize {
        let idx = r.take_feature_index().unwrap();
        let json = idx.query_json(r#"{"bounds":[64,64,64,64],"layers":["i"]}"#).unwrap();
        serde_json::from_str::<serde_json::Value>(&json).unwrap().as_array().unwrap().len()
    };

    // 1. Incoming fade continues smoothly across set_style even when layer index shifts and background changes.
    {
        let s1 = make_style("#000000", false, true, "point", "/sheet", "mercator");
        let s2 = make_style("#0000ff", true, true, "point", "/sheet", "mercator");
        let mut r = new_renderer(&s1);
        r.set_view(View { zoom: 3.0, ..view });
        r.render_frame(0, Some(0.0)).unwrap();
        r.set_view(View { zoom: 4.0, ..view });
        let (f0, p0) = r.render_frame(0, Some(0.0)).unwrap();
        assert!(p0);
        assert_eq!(px(&f0, 64, 64), [0, 0, 0, 255]);
        assert_eq!(symbol_hits(&mut r), 1);

        // Halfway through fade-in (0.5): replace style with blue background and shifted symbol index.
        r.set_style(&s2).unwrap();
        let (f1, p1) = r.render_frame(0, Some(0.5)).unwrap();
        assert!(p1, "incoming fade must continue after compatible set_style");
        assert_eq!(px(&f1, 10, 10), [0, 0, 255, 255], "new background draws immediately");
        let mid = px(&f1, 64, 64);
        assert!(mid[0].abs_diff(128) <= 2 && mid[1].abs_diff(128) <= 2 && mid[2] == 255, "mid-fade pixel: {mid:?}");
        assert_eq!(symbol_hits(&mut r), 1);

        let (f2, p2) = r.render_frame(0, Some(1.0)).unwrap();
        assert!(!p2);
        assert_eq!(px(&f2, 64, 64), [255, 255, 255, 255]);
        assert_eq!(symbol_hits(&mut r), 1);
    }

    // 2. Outgoing fade continues over the new background while FeatureIndex reports zero hits for it.
    {
        let s1 = make_style("#000000", false, true, "point", "/sheet", "mercator");
        let s2 = make_style("#0000ff", true, true, "point", "/sheet", "mercator");
        let mut r = new_renderer(&s1);
        r.set_view(View { zoom: 4.0, ..view });
        r.render_frame(0, Some(0.0)).unwrap();
        r.set_view(View { zoom: 3.0, ..view });
        let (_, p0) = r.render_frame(0, Some(0.0)).unwrap();
        assert!(p0);
        assert_eq!(symbol_hits(&mut r), 0, "outgoing fading label is not pickable");

        r.set_style(&s2).unwrap();
        let (f1, p1) = r.render_frame(0, Some(0.5)).unwrap();
        assert!(p1, "outgoing fade must continue after compatible set_style");
        assert_eq!(px(&f1, 10, 10), [0, 0, 255, 255]);
        let mid = px(&f1, 64, 64);
        assert!(mid[0].abs_diff(128) <= 2 && mid[1].abs_diff(128) <= 2 && mid[2] == 255, "mid-fadeout pixel: {mid:?}");
        assert_eq!(symbol_hits(&mut r), 0, "no stale placement boxes leak into FeatureIndex");

        let (f2, p2) = r.render_frame(0, Some(1.0)).unwrap();
        assert!(!p2);
        assert_eq!(px(&f2, 64, 64), [0, 0, 255, 255]);
    }

    // 3. Removed symbol layer drops its outgoing fade cleanly.
    {
        let s1 = make_style("#000000", false, true, "point", "/sheet", "mercator");
        let s2 = make_style("#0000ff", false, false, "point", "/sheet", "mercator");
        let mut r = new_renderer(&s1);
        r.set_view(View { zoom: 4.0, ..view });
        r.render_frame(0, Some(0.0)).unwrap();
        r.set_view(View { zoom: 3.0, ..view });
        r.render_frame(0, Some(0.0)).unwrap();
        r.set_style(&s2).unwrap();
        let (f, pending) = r.render_frame(0, Some(0.5)).unwrap();
        assert!(!pending);
        assert_eq!(px(&f, 64, 64), [0, 0, 255, 255]);
    }

    // 4. Incompatible layout change (point -> line), sprite change, or projection switch retires fades.
    for (desc, s2) in [
        ("layout", make_style("#0000ff", false, true, "line", "/sheet", "mercator")),
        ("sprite", make_style("#0000ff", false, true, "point", "/sheet2", "mercator")),
        ("projection", make_style("#0000ff", false, true, "point", "/sheet", "globe")),
    ] {
        let s1 = make_style("#000000", false, true, "point", "/sheet", "mercator");
        let mut r = new_renderer(&s1);
        r.set_view(View { zoom: 4.0, ..view });
        r.render_frame(0, Some(0.0)).unwrap();
        r.set_view(View { zoom: 3.0, ..view });
        r.render_frame(0, Some(0.0)).unwrap();
        r.set_style(&s2).unwrap();
        if desc == "sprite" {
            r.provide("/sheet2.json", Some(br#"{"dot":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
            r.provide("/sheet2.png", Some(&sprite_png));
        }
        let (f, pending) = r.render_frame(0, Some(0.5)).unwrap();
        assert!(!pending, "{desc}: incompatible style change must retire outgoing fades");
        assert_eq!(px(&f, 64, 64), [0, 0, 255, 255], "{desc}");
        assert_eq!(symbol_hits(&mut r), 0, "{desc}");
    }
}
