use super::*;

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
    assert!(r.fades.as_ref().unwrap().background.is_none());
}

fn raster_fade_fixture(duration: Option<f64>) -> (String, Vec<u8>, Vec<u8>, View) {
    let mut paint = serde_json::Map::new();
    if let Some(d) = duration {
        paint.insert("raster-fade-duration".into(), serde_json::json!(d));
    }
    let style = serde_json::json!({
        "version": 8,
        "sources": {
            "r": { "type": "raster", "tiles": ["/tile/{z}/{x}/{y}"], "tileSize": 512, "maxzoom": 1 }
        },
        "layers": [{ "id": "r", "type": "raster", "source": "r", "paint": paint }]
    })
    .to_string();
    let red = encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap();
    let blue = encode_png(&[0, 0, 255, 255].repeat(16), 4, 4).unwrap();
    let view = View {
        center: [-90.0, 60.0],
        zoom: 0.0,
        bearing: 0.0,
        width: 128,
        height: 128,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    (style, red, blue, view)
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
        assert!(r.retained_frame.is_some());
        if let Some((lon, count)) = next {
            r.update_geojson("s", &[point(lon)], &[]).unwrap();
            assert_eq!(r.retained_frame.as_ref().unwrap().dirty.as_ref().unwrap().len(), count);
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
            assert_eq!(r.retained_frame.is_some(), !pending, "next={next:?} ms={ms}");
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
    assert!(r.fades.as_ref().unwrap().background.is_none());
    let got = corner(&f1);
    assert!(got[0].abs_diff(128) <= 1 && got[2].abs_diff(128) <= 1, "{got:?}");
    let (f2, a2) = r.render_frame_ms(0, Some(801.0), 200.0).unwrap();
    assert!(!a2);
    assert_eq!(corner(&f2), [0, 0, 255, 255]);
}
