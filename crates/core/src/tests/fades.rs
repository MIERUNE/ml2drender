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
        assert!(r.fades.as_ref().unwrap().background.is_some());
        assert!(r.fades.as_ref().unwrap().placed.is_some());
    };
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
        assert!(r.fades.as_ref().unwrap().background.is_some());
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
        assert!(r.fades.as_ref().unwrap().background.is_some(), "global={global}");
        assert!(r.fades.as_ref().unwrap().placed.is_some(), "global={global}");
        if global {
            r.set_global_state_json(Some(r#"{"bg":"blue"}"#)).unwrap();
        } else {
            r.set_feature_states_json(Some(r#"[{"source":"s","id":"1","state":{"color":"blue"}}]"#)).unwrap();
        }
        assert!(r.fades.as_ref().unwrap().background.is_some(), "global={global}");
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
        assert!(r.fades.as_ref().unwrap().background.is_some());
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
    assert!(r.fades.as_ref().unwrap().background.is_some());
    r.set_feature_state("s", None, "1", &obj);
    assert!(r.fades.as_ref().unwrap().background.is_some());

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

#[test]
fn changing_icons_interpolate_over_the_current_background() {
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
        let fades = cached.fades.as_ref().unwrap();
        if step == 2 || step == 5 {
            let (_, background) = fades.background.as_ref().unwrap();
            assert_eq!(background.len() * 4, pixels.len());
            assert!(fades.placed.is_some());
        }
        if step == 5 {
            // A late resource delivery invalidates both caches, even at
            // the same camera, without resetting the current animation.
            cached.provide("/late", None);
            let fades = cached.fades.as_ref().unwrap();
            assert!(fades.placed.is_none() && fades.background.is_none());
        }
        let fades = cached.fades.as_ref().unwrap();
        if step == 4 || !pending {
            assert!(fades.background.is_none());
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
        assert_eq!(fades.background.is_some(), width == limit);
    }
}
