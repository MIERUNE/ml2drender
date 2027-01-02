//! Partial redraws and pans that reuse pixels.

use super::*;

#[test]
fn dirty_region_wrapped_geojson_matches_fresh_render() {
    for queries in [false, true] {
        for sign in [1.0, -1.0] {
            let view = View {
                center: [170.0 * sign, 0.0],
                zoom: 0.0,
                bearing: 0.0,
                width: 512,
                height: 256,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            };
            let point = |lon: f64| {
                serde_json::json!({
                    "type": "Feature", "id": 7, "properties": {},
                    "geometry": {"type": "Point", "coordinates": [lon * sign, 0.0]}
                })
            };
            let open = |lon| {
                let style = serde_json::json!({
                    "version": 8,
                    "sources": {"s": {"type": "geojson", "data": {
                        "type": "FeatureCollection", "features": [point(lon)]
                    }}},
                    "layers": [{"type": "circle", "source": "s", "id": "dots", "paint": {"circle-radius": 5}}]
                });
                let mut renderer = Renderer::new(&style.to_string(), view).unwrap();
                if queries {
                    renderer.enable_feature_queries();
                }
                renderer
            };
            let mut r = open(-50.0);
            r.render().unwrap();
            for lon in [-40.0, -30.0] {
                r.update_geojson("s", &[point(lon)], &[]).unwrap();
                let mut fresh = open(lon);
                assert!(r.render().unwrap() == fresh.render().unwrap(), "sign={sign} queries={queries} lon={lon}");
                if queries {
                    let query = r#"{"bounds":[0,0,512,256]}"#;
                    assert_eq!(
                        r.take_feature_index().unwrap().query_json(query).unwrap(),
                        fresh.take_feature_index().unwrap().query_json(query).unwrap()
                    );
                }
            }
        }
    }
}

#[test]
fn dirty_region_geojson_updates_match_fresh_renders_and_skip_cold_retention() {
    let mut static_pts = Vec::new();
    for i in 0..400 {
        let lng = -0.015 + (i % 20) as f64 * 0.0015;
        let lat = 51.485 + (i / 20) as f64 * 0.0015;
        static_pts.push(serde_json::json!({
            "type": "Feature",
            "id": i + 1,
            "properties": {"c": if i % 2 == 0 { "#3a86ff" } else { "#8338ec" }},
            "geometry": {"type": "Point", "coordinates": [lng, lat]}
        }));
    }
    let bg_polys = serde_json::json!({
        "type": "FeatureCollection",
        "features": [
            {"type": "Feature", "id": 1, "properties": {}, "geometry": {"type": "Polygon", "coordinates": [[[-0.02, 51.48], [0.02, 51.48], [0.02, 51.52], [-0.02, 51.52], [-0.02, 51.48]]]}},
            {"type": "Feature", "id": 2, "properties": {}, "geometry": {"type": "Polygon", "coordinates": [[[-0.006, 51.494], [0.006, 51.494], [0.006, 51.506], [-0.006, 51.506], [-0.006, 51.494]]]}}
        ]
    });
    let bg_pts = serde_json::json!({"type": "FeatureCollection", "features": static_pts});
    let make_marker = |lng: f64, lat: f64| {
        serde_json::json!({
            "type": "Feature",
            "id": "m1",
            "properties": {},
            "geometry": {"type": "Point", "coordinates": [lng, lat]}
        })
    };
    let make_style = |opaque_bg: bool, marker: serde_json::Value| {
        let mut layers = Vec::new();
        if opaque_bg {
            layers
                .push(serde_json::json!({"id": "bg", "type": "background", "paint": {"background-color": "#f1faee"}}));
        }
        layers.extend([
                serde_json::json!({"id": "land", "type": "fill", "source": "polys", "paint": {"fill-color": "#e9edc9", "fill-outline-color": "#606c38"}}),
                serde_json::json!({"id": "park", "type": "fill", "source": "polys", "paint": {"fill-color": "#ccd5ae", "fill-opacity": 0.6}}),
                serde_json::json!({"id": "pts", "type": "circle", "source": "pts", "paint": {"circle-radius": 3.0, "circle-opacity": 0.65, "circle-color": ["get", "c"]}}),
                serde_json::json!({"id": "marker", "type": "circle", "source": "marker", "paint": {"circle-radius": 8.0, "circle-color": "#e63946", "circle-opacity": 0.75, "circle-stroke-width": 2.0, "circle-stroke-color": "#1d3557"}}),
                serde_json::json!({"id": "road", "type": "line", "source": "edit_line", "paint": {"line-color": "#fb8500", "line-width": 3.0, "line-opacity": 0.8}}),
            ]);
        serde_json::json!({
                "version": 8,
                "sources": {
                    "polys": {"type": "geojson", "data": bg_polys},
                    "pts": {"type": "geojson", "data": bg_pts},
                    "marker": {"type": "geojson", "data": {"type": "FeatureCollection", "features": [marker]}},
                    "edit_line": {"type": "geojson", "data": {"type": "FeatureCollection", "features": [
                        {"type": "Feature", "id": "l1", "properties": {}, "geometry": {"type": "LineString", "coordinates": [[-0.0012, 51.5008], [0.0012, 51.5012]]}}
                    ]}}
                },
                "layers": layers
            })
            .to_string()
    };

    let views = [
        (
            true,
            View {
                center: [0.0, 51.5],
                zoom: 14.95,
                bearing: 0.0,
                width: 128,
                height: 128,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            },
        ),
        (
            false,
            View {
                center: [0.0, 51.5],
                zoom: 14.95,
                bearing: 31.0,
                width: 96,
                height: 96,
                pixel_ratio: 2.0,
                margin: 0,
                tiled: false,
            },
        ),
    ];
    let stops = [
        [0.0, 51.5],
        [0.0005, 51.5003], // small overlapping move
        [-0.004, 51.497],  // far jump (2 disjoint dirty rects)
        [0.003, 51.502],   // another far jump
        [0.0, 51.5],       // return to start
    ];
    for (opaque_bg, view) in views {
        let mut r = Renderer::new(&make_style(opaque_bg, make_marker(stops[0][0], stops[0][1])), view).unwrap();
        // Cold render before any edit retains nothing (zero overhead).
        let first = r.render().unwrap();
        assert!(r.kept.retained().is_none());
        assert_eq!(
            first,
            Renderer::new(&make_style(opaque_bg, make_marker(stops[0][0], stops[0][1])), view)
                .unwrap()
                .render()
                .unwrap()
        );

        for (step, &[lng, lat]) in stops.iter().enumerate().skip(1) {
            r.update_geojson("marker", &[make_marker(lng, lat)], &[]).unwrap();
            if step >= 2 {
                assert!(
                    r.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some(),
                    "step {step} should use dirty region"
                );
            }
            let got = r.render().unwrap();
            assert!(r.kept.retained().is_some());
            let expected =
                Renderer::new(&make_style(opaque_bg, make_marker(lng, lat)), view).unwrap().render().unwrap();
            assert_eq!(got, expected, "opaque_bg={opaque_bg} step={step}");
        }

        // Multiple updates before a single render + editing a short line layer.
        let moved_line = serde_json::json!({
            "type": "Feature", "id": "l1", "properties": {},
            "geometry": {"type": "LineString", "coordinates": [[-0.0010, 51.5014], [0.0010, 51.5006]]}
        });
        r.update_geojson("marker", &[make_marker(0.002, 51.499)], &[]).unwrap();
        r.update_geojson("marker", &[make_marker(-0.002, 51.501)], &[]).unwrap();
        r.update_geojson("edit_line", std::slice::from_ref(&moved_line), &[]).unwrap();
        assert!(r.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some());
        let got = r.render().unwrap();
        let mut expected_r = Renderer::new(&make_style(opaque_bg, make_marker(-0.002, 51.501)), view).unwrap();
        expected_r.update_geojson("edit_line", &[moved_line], &[]).unwrap();
        assert_eq!(got, expected_r.render().unwrap(), "multi-edit opaque_bg={opaque_bg}");

        // View change and keep_buckets(false) drop retained frame immediately.
        r.set_view(View { zoom: view.zoom + 0.1, ..view });
        assert!(r.kept.retained().is_none());
        r.set_keep_buckets(false);
        r.update_geojson("marker", &[make_marker(0.0, 51.5)], &[]).unwrap();
        let _ = r.render().unwrap();
        assert!(r.kept.retained().is_none());
    }
}

#[test]
fn dirty_region_queries_reuse_untouched_layers_and_match_fresh_renders() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<FeatureIndex>();

    let mut bg_features = Vec::new();
    for i in 0..80 {
        let lng = -0.008 + (i % 10) as f64 * 0.0018;
        let lat = 51.495 + (i / 10) as f64 * 0.0012;
        bg_features.push(serde_json::json!({
            "type": "Feature",
            "id": i + 1,
            "properties": { "kind": if i % 2 == 0 { "even" } else { "odd" } },
            "geometry": { "type": "Point", "coordinates": [lng, lat] }
        }));
    }
    let make_marker = |id: &str, lng: f64, lat: f64, tag: &str| {
        serde_json::json!({
            "type": "Feature",
            "id": id,
            "properties": { "tag": tag },
            "geometry": { "type": "Point", "coordinates": [lng, lat] }
        })
    };
    let make_poly = |dx: f64, dy: f64| {
        serde_json::json!({
            "type": "Feature",
            "id": "p1",
            "properties": { "tag": "poly" },
            "geometry": {
                "type": "Polygon",
                "coordinates": [[
                    [0.0002 + dx, 51.4996 + dy],
                    [0.0005 + dx, 51.4996 + dy],
                    [0.0005 + dx, 51.4999 + dy],
                    [0.0002 + dx, 51.4999 + dy],
                    [0.0002 + dx, 51.4996 + dy]
                ]]
            }
        })
    };
    let make_line = |dy: f64| {
        serde_json::json!({
            "type": "Feature",
            "id": "l1",
            "properties": { "tag": "line" },
            "geometry": {
                "type": "LineString",
                "coordinates": [[-0.0006, 51.5004 + dy], [-0.0002, 51.5005 + dy]]
            }
        })
    };
    let make_style = |markers: Vec<J>, poly: J, line: J| {
        serde_json::json!({
            "version": 8,
            "sources": {
                "bg": { "type": "geojson", "data": { "type": "FeatureCollection", "features": bg_features } },
                "edit_poly": { "type": "geojson", "data": { "type": "FeatureCollection", "features": [poly] } },
                "edit_line": { "type": "geojson", "data": { "type": "FeatureCollection", "features": [line] } },
                "marker": { "type": "geojson", "data": { "type": "FeatureCollection", "features": markers } }
            },
            "layers": [
                { "id": "bg-fill", "type": "background", "paint": { "background-color": "#eef2f5" } },
                { "id": "bg-pts", "type": "circle", "source": "bg", "paint": { "circle-radius": 4, "circle-color": "#2b6cb0" } },
                { "id": "poly", "type": "fill", "source": "edit_poly", "paint": { "fill-color": "#38a169", "fill-opacity": 0.6 } },
                { "id": "line", "type": "line", "source": "edit_line", "paint": { "line-color": "#d69e2e", "line-width": 3 } },
                { "id": "marker", "type": "circle", "source": "marker", "paint": { "circle-radius": 6, "circle-color": "#e53e3e", "circle-stroke-width": 1.5, "circle-stroke-color": "#ffffff" } }
            ]
        })
        .to_string()
    };

    let views = [
        View {
            center: [0.0, 51.5],
            zoom: 14.95,
            bearing: 0.0,
            width: 128,
            height: 128,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        },
        View {
            center: [0.0, 51.5],
            zoom: 14.95,
            bearing: 27.0,
            width: 96,
            height: 96,
            pixel_ratio: 2.0,
            margin: 0,
            tiled: false,
        },
    ];

    for view in views {
        let full_bounds = serde_json::json!({ "bounds": [0, 0, view.width, view.height] }).to_string();
        let marker_only = serde_json::json!({
            "bounds": [0, 0, view.width, view.height],
            "layers": ["marker"]
        })
        .to_string();
        let filtered = serde_json::json!({
            "bounds": [0, 0, view.width, view.height],
            "filter": ["==", ["get", "kind"], "even"]
        })
        .to_string();
        let center_pt = serde_json::json!({
            "bounds": [view.width as f64 / 2.0, view.height as f64 / 2.0, view.width as f64 / 2.0, view.height as f64 / 2.0]
        })
        .to_string();

        let init_markers = vec![make_marker("m1", 0.0, 51.5, "a")];
        let init_poly = make_poly(0.0, 0.0);
        let init_line = make_line(0.0);
        let mut r =
            Renderer::new(&make_style(init_markers.clone(), init_poly.clone(), init_line.clone()), view).unwrap();
        r.enable_feature_queries();

        // Cold render retains nothing before the first edit.
        let _ = r.render().unwrap();
        assert!(r.kept.retained().is_none());
        let detached_initial = r.take_feature_index().unwrap();
        let detached_initial_hits = detached_initial.query_json(&full_bounds).unwrap();

        // First edit engages retention on full render.
        let m1_step1 = make_marker("m1", 0.0006, 51.5002, "b");
        r.update_geojson("marker", std::slice::from_ref(&m1_step1), &[]).unwrap();
        let px1 = r.render().unwrap();
        let idx1 = r.take_feature_index().unwrap();
        let idx1_hits = idx1.query_json(&full_bounds).unwrap();
        let bg_arc_1 =
            std::sync::Arc::clone(r.kept.retained().unwrap().query_layers.as_ref().unwrap()[1].as_ref().unwrap());
        let poly_arc_1 =
            std::sync::Arc::clone(r.kept.retained().unwrap().query_layers.as_ref().unwrap()[2].as_ref().unwrap());
        let line_arc_1 =
            std::sync::Arc::clone(r.kept.retained().unwrap().query_layers.as_ref().unwrap()[3].as_ref().unwrap());

        // Second edit uses dirty region and reuses untouched background/poly/line LayerIndex Arcs in O(1).
        let m1_step2 = make_marker("m1", -0.003, 51.498, "c");
        let m2_step2 = make_marker("m2", 0.002, 51.501, "d");
        r.update_geojson("marker", &[m1_step2.clone(), m2_step2.clone()], &[]).unwrap();
        assert!(r.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some());
        let px2 = r.render().unwrap();
        let idx2 = r.take_feature_index().unwrap();
        let retained_layers_2 = r.kept.retained().unwrap().query_layers.as_ref().unwrap();
        assert!(std::sync::Arc::ptr_eq(&bg_arc_1, retained_layers_2[1].as_ref().unwrap()));
        assert!(std::sync::Arc::ptr_eq(&poly_arc_1, retained_layers_2[2].as_ref().unwrap()));
        assert!(std::sync::Arc::ptr_eq(&line_arc_1, retained_layers_2[3].as_ref().unwrap()));

        let mut fresh2 = Renderer::new(
            &make_style(vec![m1_step2.clone(), m2_step2.clone()], init_poly.clone(), init_line.clone()),
            view,
        )
        .unwrap();
        fresh2.enable_feature_queries();
        assert_eq!(px2, fresh2.render().unwrap());
        let fresh_idx2 = fresh2.take_feature_index().unwrap();
        for req in [&full_bounds, &marker_only, &filtered, &center_pt] {
            assert_eq!(idx2.query_json(req).unwrap(), fresh_idx2.query_json(req).unwrap(), "req={req}");
        }

        // Edit fill + line + remove marker in one frame; bg-pts Arc is still reused in O(1).
        let poly3 = make_poly(0.0001, -0.0001);
        let line3 = make_line(-0.0001);
        r.update_geojson("edit_poly", std::slice::from_ref(&poly3), &[]).unwrap();
        r.update_geojson("edit_line", std::slice::from_ref(&line3), &[]).unwrap();
        r.update_geojson("marker", &[], &[serde_json::json!("m1")]).unwrap();
        assert!(r.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some());
        let px3 = r.render().unwrap();
        let idx3 = r.take_feature_index().unwrap();
        let retained_layers_3 = r.kept.retained().unwrap().query_layers.as_ref().unwrap();
        assert!(std::sync::Arc::ptr_eq(&bg_arc_1, retained_layers_3[1].as_ref().unwrap()));

        let mut fresh3 = Renderer::new(&make_style(vec![m2_step2], poly3, line3), view).unwrap();
        fresh3.enable_feature_queries();
        assert_eq!(px3, fresh3.render().unwrap());
        let fresh_idx3 = fresh3.take_feature_index().unwrap();
        for req in [&full_bounds, &marker_only, &filtered, &center_pt] {
            assert_eq!(idx3.query_json(req).unwrap(), fresh_idx3.query_json(req).unwrap(), "step3 req={req}");
        }

        // Earlier detached FeatureIndexes remain completely unaffected by later edits.
        assert_eq!(detached_initial.query_json(&full_bounds).unwrap(), detached_initial_hits);
        assert_eq!(idx1.query_json(&full_bounds).unwrap(), idx1_hits);
        let mut fresh1 = Renderer::new(&make_style(vec![m1_step1], init_poly, init_line), view).unwrap();
        fresh1.enable_feature_queries();
        assert_eq!(px1, fresh1.render().unwrap());
        assert_eq!(idx1_hits, fresh1.take_feature_index().unwrap().query_json(&full_bounds).unwrap());
    }
}

#[test]
fn dirty_region_feature_state_hover_reuses_all_query_layers_and_matches_fresh_renders() {
    let mut pts = Vec::new();
    for i in 0..64 {
        let lng = -0.006 + (i % 8) as f64 * 0.0017;
        let lat = 51.496 + (i / 8) as f64 * 0.0011;
        pts.push(serde_json::json!({
            "type": "Feature",
            "id": i + 1,
            "properties": { "idx": i + 1 },
            "geometry": { "type": "Point", "coordinates": [lng, lat] }
        }));
    }
    let polys = serde_json::json!([
        {
            "type": "Feature", "id": "p1", "properties": {},
            "geometry": { "type": "Polygon", "coordinates": [[
                [-0.0008, 51.4995], [-0.0003, 51.4995], [-0.0003, 51.4999], [-0.0008, 51.4999], [-0.0008, 51.4995]
            ]] }
        },
        {
            "type": "Feature", "id": "p2", "properties": {},
            "geometry": { "type": "Polygon", "coordinates": [[
                [0.0003, 51.5002], [0.0008, 51.5002], [0.0008, 51.5006], [0.0003, 51.5006], [0.0003, 51.5002]
            ]] }
        }
    ]);
    let lines = serde_json::json!([
        {
            "type": "Feature", "id": "l1", "properties": {},
            "geometry": { "type": "LineString", "coordinates": [[-0.0006, 51.5006], [-0.0001, 51.5008]] }
        }
    ]);
    let style = serde_json::json!({
        "version": 8,
        "sources": {
            "pts": { "type": "geojson", "data": { "type": "FeatureCollection", "features": pts } },
            "polys": { "type": "geojson", "data": { "type": "FeatureCollection", "features": polys } },
            "lines": { "type": "geojson", "data": { "type": "FeatureCollection", "features": lines } }
        },
        "layers": [
            { "id": "bg", "type": "background", "paint": { "background-color": "#f7fafc" } },
            {
                "id": "poly-hover", "type": "fill", "source": "polys",
                "paint": {
                    "fill-color": "#38a169",
                    "fill-opacity": ["case", ["boolean", ["feature-state", "hover"], false], 0.7, 0.0]
                }
            },
            {
                "id": "line-hover", "type": "line", "source": "lines",
                "paint": {
                    "line-width": 3,
                    "line-color": ["case", ["boolean", ["feature-state", "hover"], false], "#dd6b20", "#718096"]
                }
            },
            {
                "id": "pt-hover", "type": "circle", "source": "pts",
                "paint": {
                    "circle-radius": 5,
                    "circle-stroke-width": 1.5,
                    "circle-color": ["case", ["boolean", ["feature-state", "hover"], false], "#e53e3e", "#2b6cb0"],
                    "circle-stroke-color": "#ffffff"
                }
            }
        ]
    })
    .to_string();

    let views = [
        View {
            center: [0.0, 51.5],
            zoom: 14.95,
            bearing: 0.0,
            width: 128,
            height: 128,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        },
        View {
            center: [0.0, 51.5],
            zoom: 14.95,
            bearing: 29.0,
            width: 96,
            height: 96,
            pixel_ratio: 2.0,
            margin: 0,
            tiled: false,
        },
    ];

    for queryable in [true, false] {
        for view in views {
            let mut r = Renderer::new(&style, view).unwrap();
            if queryable {
                r.enable_feature_queries();
            }
            // Cold render retains nothing before any feature-state mutation.
            let _ = r.render().unwrap();
            assert!(r.kept.retained().is_none());

            let full_req = serde_json::json!({ "bounds": [0, 0, view.width, view.height] }).to_string();
            let mut rev =
                r.sync_feature_states_json(0, r#"[{"source":"pts","id":35,"state":{"hover":true}}]"#).unwrap();
            let _ = r.render().unwrap();
            let idx1 = r.take_feature_index();
            assert!(r.kept.retained().is_some());
            let saved_arcs: Option<Vec<_>> = r
                .kept
                .retained()
                .unwrap()
                .query_layers
                .as_ref()
                .map(|qls| qls.iter().map(|opt| opt.as_ref().map(std::sync::Arc::clone)).collect());

            // Move hover from pt 35 -> pt 36 + hover-reveal hidden polygon p1 + line l1.
            rev = r
                .sync_feature_states_json(
                    rev,
                    r#"[
                            {"source":"pts","id":35,"state":null},
                            {"source":"pts","id":36,"state":{"hover":true}},
                            {"source":"polys","id":"p1","state":{"hover":true}},
                            {"source":"lines","id":"l1","state":{"hover":true}}
                        ]"#,
                )
                .unwrap();
            assert!(rev > 0);
            assert!(
                r.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some(),
                "queryable={queryable} bearing={} should use dirty region",
                view.bearing
            );
            let px2 = r.render().unwrap();
            let idx2 = r.take_feature_index();
            if let Some(before_arcs) = &saved_arcs {
                let after_arcs = r.kept.retained().unwrap().query_layers.as_ref().unwrap();
                for (a, b) in before_arcs.iter().zip(after_arcs.iter()) {
                    match (a, b) {
                        (Some(a), Some(b)) => assert!(std::sync::Arc::ptr_eq(a, b)),
                        (None, None) => {}
                        _ => panic!("layer index presence changed"),
                    }
                }
            }
            let mut fresh2 = Renderer::new(&style, view).unwrap();
            if queryable {
                fresh2.enable_feature_queries();
            }
            fresh2
                .set_feature_states_json(Some(
                    r#"[
                            {"source":"pts","id":36,"state":{"hover":true}},
                            {"source":"polys","id":"p1","state":{"hover":true}},
                            {"source":"lines","id":"l1","state":{"hover":true}}
                        ]"#,
                ))
                .unwrap();
            assert_eq!(px2, fresh2.render().unwrap(), "px2 mismatch queryable={queryable}");
            if let (Some(i2), Some(fi2)) = (idx2, fresh2.take_feature_index()) {
                assert_eq!(i2.query_json(&full_req).unwrap(), fi2.query_json(&full_req).unwrap());
            }

            // Clear all feature states (mouseleave) also uses dirty region.
            r.clear_feature_states();
            assert!(r.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some());
            let px3 = r.render().unwrap();
            let fresh3 = Renderer::new(&style, view).unwrap().render().unwrap();
            assert_eq!(px3, fresh3, "px3 mismatch queryable={queryable}");
            assert_ne!(px2, px3);
            drop(idx1);
        }
    }

    // Geometry-changing feature-state (`circle-radius` depends on feature-state) uses dirty
    // regions covering both pre- and post-mutation radii, and refreshes only that layer's index.
    let growing_style = serde_json::json!({
        "version": 8,
        "sources": {
            "polys": { "type": "geojson", "data": polys },
            "pts": { "type": "geojson", "data": { "type": "FeatureCollection", "features": pts } }
        },
        "layers": [
            { "id": "bg", "type": "background", "paint": { "background-color": "#ffffff" } },
            { "id": "bg-poly", "type": "fill", "source": "polys", "paint": { "fill-color": "#e2e8f0" } },
            {
                "id": "pt-grow", "type": "circle", "source": "pts",
                "paint": {
                    "circle-radius": ["case", ["boolean", ["feature-state", "hover"], false], 12, 4],
                    "circle-color": ["case", ["boolean", ["feature-state", "hover"], false], "#e53e3e", "#2b6cb0"]
                }
            }
        ]
    })
    .to_string();
    let view = views[0];
    let full_req = serde_json::json!({ "bounds": [0, 0, view.width, view.height] }).to_string();
    let mut r = Renderer::new(&growing_style, view).unwrap();
    r.enable_feature_queries();
    r.set_feature_states_json(Some(r#"[{"source":"pts","id":28,"state":{"hover":true}}]"#)).unwrap();
    let _ = r.render().unwrap();
    let _ = r.take_feature_index();
    let saved_poly =
        std::sync::Arc::clone(r.kept.retained().unwrap().query_layers.as_ref().unwrap()[1].as_ref().unwrap());
    r.set_feature_states_json(Some(r#"[{"source":"pts","id":36,"state":{"hover":true}}]"#)).unwrap();
    assert!(r.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some());
    let got = r.render().unwrap();
    let idx = r.take_feature_index().unwrap();
    let after_poly = r.kept.retained().unwrap().query_layers.as_ref().unwrap()[1].as_ref().unwrap();
    assert!(std::sync::Arc::ptr_eq(&saved_poly, after_poly), "untouched fill layer index should be reused");
    let mut fresh = Renderer::new(&growing_style, view).unwrap();
    fresh.enable_feature_queries();
    fresh.set_feature_states_json(Some(r#"[{"source":"pts","id":36,"state":{"hover":true}}]"#)).unwrap();
    assert_eq!(got, fresh.render().unwrap());
    let fresh_idx = fresh.take_feature_index().unwrap();
    assert_eq!(idx.query_json(&full_req).unwrap(), fresh_idx.query_json(&full_req).unwrap());
}

#[test]
fn dirty_region_data_driven_and_feature_state_sizes_match_fresh_renders() {
    let view = View {
        center: [0.0, 51.5],
        zoom: 14.5,
        bearing: 17.0,
        width: 256,
        height: 256,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let style = serde_json::json!({
        "version": 8,
        "sources": {
            "roads": {
                "type": "geojson",
                "tolerance": 0,
                "data": {
                    "type": "FeatureCollection",
                    "features": [
                        {
                            "type": "Feature",
                            "id": 1,
                            "properties": {"class": "primary"},
                            "geometry": {"type": "LineString", "coordinates": [[-0.001, 51.499], [0.0, 51.500], [0.001, 51.499]]}
                        },
                        {
                            "type": "Feature",
                            "id": 2,
                            "properties": {"class": "minor"},
                            "geometry": {"type": "LineString", "coordinates": [[-0.001, 51.5015], [0.001, 51.5015]]}
                        }
                    ]
                }
            },
            "pts": {
                "type": "geojson",
                "data": {
                    "type": "FeatureCollection",
                    "features": [
                        {"type": "Feature", "id": 10, "properties": {"sz": 4}, "geometry": {"type": "Point", "coordinates": [-0.001, 51.5]}},
                        {"type": "Feature", "id": 11, "properties": {"sz": 7}, "geometry": {"type": "Point", "coordinates": [0.001, 51.5]}}
                    ]
                }
            }
        },
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "#f8fafc"}},
            {
                "id": "dd-roads",
                "type": "line",
                "source": "roads",
                "layout": {"line-join": "round", "line-cap": "round"},
                "paint": {
                    "line-width": ["match", ["get", "class"], "primary", 8, "minor", 3, 2],
                    "line-color": ["case", ["boolean", ["feature-state", "hover"], false], "#dd6b20", "#4a5568"]
                }
            },
            {
                "id": "grow-roads",
                "type": "line",
                "source": "roads",
                "layout": {"line-join": "miter", "line-miter-limit": 2},
                "paint": {
                    "line-width": ["case", ["boolean", ["feature-state", "wide"], false], 10, 0],
                    "line-color": "#e53e3e"
                }
            },
            {
                "id": "grow-pts",
                "type": "circle",
                "source": "pts",
                "paint": {
                    "circle-radius": ["case", ["boolean", ["feature-state", "active"], false], 11, ["get", "sz"]],
                    "circle-color": ["case", ["boolean", ["feature-state", "active"], false], "#38a169", "#3182ce"]
                }
            }
        ]
    })
    .to_string();

    let full_req = serde_json::json!({ "bounds": [0, 0, view.width, view.height] }).to_string();
    for queryable in [true, false] {
        let mut r = Renderer::new(&style, view).unwrap();
        if queryable {
            r.enable_feature_queries();
        }
        let _ = r.render().unwrap();
        // Step 1: initial feature-state (enables frame retention).
        let mut rev = r.sync_feature_states_json(0, r#"[{"source":"roads","id":1,"state":{"hover":true}}]"#).unwrap();
        let _ = r.render().unwrap();
        let _ = r.take_feature_index();
        let saved_dd_road =
            r.kept.retained().unwrap().query_layers.as_ref().map(|qls| std::sync::Arc::clone(qls[1].as_ref().unwrap()));

        // Step 2: hover data-driven road 2 (no feature-state size change -> ALL LayerIndex reused!).
        rev = r
            .sync_feature_states_json(
                rev,
                r#"[{"source":"roads","id":1,"state":null},{"source":"roads","id":2,"state":{"hover":true}}]"#,
            )
            .unwrap();
        assert!(r.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some());
        let px2 = r.render().unwrap();
        let idx2 = r.take_feature_index();
        if let Some(saved) = &saved_dd_road {
            let after = r.kept.retained().unwrap().query_layers.as_ref().unwrap()[1].as_ref().unwrap();
            assert!(std::sync::Arc::ptr_eq(saved, after), "data-driven line-width color hover must reuse LayerIndex");
        }
        let mut fresh2 = Renderer::new(&style, view).unwrap();
        if queryable {
            fresh2.enable_feature_queries();
        }
        fresh2.set_feature_states_json(Some(r#"[{"source":"roads","id":2,"state":{"hover":true}}]"#)).unwrap();
        assert_eq!(px2, fresh2.render().unwrap(), "step 2 queryable={queryable}");
        if let (Some(i2), Some(fi2)) = (idx2, fresh2.take_feature_index()) {
            assert_eq!(i2.query_json(&full_req).unwrap(), fi2.query_json(&full_req).unwrap());
        }

        // Step 3: widen road 1 from 0 -> 10 AND grow pt 10 from 4 -> 11 via set_feature_state.
        let mut wide = expression::Object::new();
        wide.insert("wide".into(), expression::Value::Bool(true));
        r.set_feature_state("roads", None, "1", &wide);
        let mut active = expression::Object::new();
        active.insert("active".into(), expression::Value::Bool(true));
        r.set_feature_state("pts", None, "10", &active);
        assert!(r.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some());
        let px3 = r.render().unwrap();
        let idx3 = r.take_feature_index();
        if let Some(saved) = &saved_dd_road {
            let after = r.kept.retained().unwrap().query_layers.as_ref().unwrap()[1].as_ref().unwrap();
            assert!(std::sync::Arc::ptr_eq(saved, after), "untouched dd-roads LayerIndex must stay reused");
        }
        let mut fresh3 = Renderer::new(&style, view).unwrap();
        if queryable {
            fresh3.enable_feature_queries();
        }
        fresh3
            .set_feature_states_json(Some(
                r#"[{"source":"roads","id":2,"state":{"hover":true}},{"source":"roads","id":1,"state":{"wide":true}},{"source":"pts","id":10,"state":{"active":true}}]"#,
            ))
            .unwrap();
        assert_eq!(px3, fresh3.render().unwrap(), "step 3 queryable={queryable}");
        if let (Some(i3), Some(fi3)) = (idx3, fresh3.take_feature_index()) {
            assert_eq!(i3.query_json(&full_req).unwrap(), fi3.query_json(&full_req).unwrap());
        }

        // Step 4: shrink road 1 back 10 -> 0 via remove_feature_state AND clear all via clear_feature_states.
        r.remove_feature_state("roads", None, Some("1"), Some("wide"));
        assert!(r.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some());
        let px4 = r.render().unwrap();
        let mut fresh4 = Renderer::new(&style, view).unwrap();
        if queryable {
            fresh4.enable_feature_queries();
        }
        fresh4
            .set_feature_states_json(Some(
                r#"[{"source":"roads","id":2,"state":{"hover":true}},{"source":"pts","id":10,"state":{"active":true}}]"#,
            ))
            .unwrap();
        assert_eq!(px4, fresh4.render().unwrap(), "step 4 queryable={queryable}");

        r.clear_feature_states();
        assert!(r.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some());
        let px5 = r.render().unwrap();
        let idx5 = r.take_feature_index();
        let mut fresh5 = Renderer::new(&style, view).unwrap();
        if queryable {
            fresh5.enable_feature_queries();
        }
        assert_eq!(px5, fresh5.render().unwrap(), "step 5 queryable={queryable}");
        if let (Some(i5), Some(fi5)) = (idx5, fresh5.take_feature_index()) {
            assert_eq!(i5.query_json(&full_req).unwrap(), fi5.query_json(&full_req).unwrap());
        }
        let _ = rev;
    }
}

#[test]
fn dirty_region_offscreen_miter_tip_matches_fresh_render() {
    // Reproduces the picking-vs-paint bounds mismatch: a width-12 miter corner at x = -7
    // lies outside the picking radius (6px), so `query::LayerIndex` drops the line even
    // though its miter spike paints 18 pixels inside x >= 0.
    let view = View {
        center: [20.0, 20.0],
        zoom: 3.0,
        bearing: 0.0,
        width: 256,
        height: 256,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let point = |x: f64, y: f64| -> [f64; 2] {
        let lat =
            ((std::f64::consts::PI / 9.0).tan().asinh() - (y - 128.0) * std::f64::consts::PI / 2048.0).sinh().atan();
        [20.0 + (x - 128.0) * 360.0 / 4096.0, lat.to_degrees()]
    };
    for tip in [-7.0, 10.0] {
        let style = serde_json::json!({
            "version": 8,
            "sources": {
                "g": {
                    "type": "geojson",
                    "tolerance": 0,
                    "data": {
                        "type": "Feature",
                        "id": 1,
                        "properties": {},
                        "geometry": {
                            "type": "LineString",
                            "coordinates": [point(tip - 50.0, 98.0), point(tip, 128.0), point(tip - 50.0, 158.0)]
                        }
                    }
                }
            },
            "layers": [{
                "id": "l",
                "type": "line",
                "source": "g",
                "layout": {"line-join": "miter", "line-miter-limit": 2},
                "paint": {
                    "line-width": 12,
                    "line-color": ["case", ["boolean", ["feature-state", "hover"], false], "#ff0000", "#0000ff"]
                }
            }]
        })
        .to_string();
        for queryable in [true, false] {
            let mut r = Renderer::new(&style, view).unwrap();
            if queryable {
                r.enable_feature_queries();
            }
            for (step, hover) in [false, true, false, true].into_iter().enumerate() {
                let states = serde_json::json!([{"source": "g", "id": 1, "state": {"hover": hover}}]).to_string();
                r.set_feature_states_json(Some(&states)).unwrap();
                if step >= 2 {
                    assert!(
                        r.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some(),
                        "tip={tip} queryable={queryable} step={step} should use dirty region"
                    );
                }
                let got = r.render().unwrap();
                let mut fresh = Renderer::new(&style, view).unwrap();
                if queryable {
                    fresh.enable_feature_queries();
                }
                fresh.set_feature_states_json(Some(&states)).unwrap();
                let expected = fresh.render().unwrap();
                assert!(expected.iter().any(|&v| v != 0), "tip={tip} should paint visible pixels");
                assert_eq!(got, expected, "tip={tip} queryable={queryable} hover={hover}");
            }
        }
    }
}

#[test]
fn dirty_region_offscreen_fill_outline_and_missing_pattern_hover_match_fresh_render() {
    let mut pat = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut pat, 4, 4);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&[40, 140, 220, 255].repeat(16)).unwrap();
    }
    let view = View {
        center: [0.0, 51.5],
        zoom: 14.0,
        bearing: 0.0,
        width: 128,
        height: 128,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let t = Transform::new(view.center, view.zoom, view.bearing, 128.0, 128.0, 1.0);
    let to_lnglat = |sx: f64, sy: f64| -> [f64; 2] {
        let w = t.screen_to_world([sx, sy]);
        let lng = w[0] / t.world_size * 360.0 - 180.0;
        let lat = (std::f64::consts::PI * (1.0 - 2.0 * w[1] / t.world_size)).sinh().atan().to_degrees();
        [lng, lat]
    };
    // Polygon 1 sits at x in [-20, -0.25]: outside strict picking clip [0, 128],
    // yet its 1px AA outline paints into pixel column x = 0.
    // Polygon 2 sits in the center and switches fill-pattern from "" (skipped by picking)
    // to "checker" on hover.
    let style = serde_json::json!({
        "version": 8,
        "sources": {
            "polys": {
                "type": "geojson",
                "tolerance": 0,
                "data": {
                    "type": "FeatureCollection",
                    "features": [
                        {
                            "type": "Feature",
                            "id": 1,
                            "properties": {},
                            "geometry": {
                                "type": "Polygon",
                                "coordinates": [[
                                    to_lnglat(-20.0, 20.0),
                                    to_lnglat(-0.25, 20.0),
                                    to_lnglat(-0.25, 100.0),
                                    to_lnglat(-20.0, 100.0),
                                    to_lnglat(-20.0, 20.0)
                                ]]
                            }
                        },
                        {
                            "type": "Feature",
                            "id": 2,
                            "properties": {},
                            "geometry": {
                                "type": "Polygon",
                                "coordinates": [[
                                    to_lnglat(40.0, 40.0),
                                    to_lnglat(72.0, 40.0),
                                    to_lnglat(72.0, 72.0),
                                    to_lnglat(40.0, 72.0),
                                    to_lnglat(40.0, 40.0)
                                ]]
                            }
                        }
                    ]
                }
            }
        },
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "#ffffff"}},
            {
                "id": "edge-fill",
                "type": "fill",
                "source": "polys",
                "filter": ["==", ["id"], 1],
                "paint": {
                    "fill-color": ["case", ["boolean", ["feature-state", "hover"], false], "#e53e3e", "#3182ce"]
                }
            },
            {
                "id": "pat-fill",
                "type": "fill",
                "source": "polys",
                "filter": ["==", ["id"], 2],
                "paint": {
                    "fill-pattern": ["case", ["boolean", ["feature-state", "hover"], false], "checker", ""]
                }
            }
        ]
    })
    .to_string();

    for queryable in [true, false] {
        let mut r = Renderer::new(&style, view).unwrap();
        r.add_image("checker", &pat, 1.0, false).unwrap();
        if queryable {
            r.enable_feature_queries();
        }
        let seq = [
            serde_json::json!([]),
            serde_json::json!([{"source": "polys", "id": 1, "state": {"hover": true}}]),
            serde_json::json!([{"source": "polys", "id": 2, "state": {"hover": true}}]),
            serde_json::json!([{"source": "polys", "id": 1, "state": {"hover": true}}]),
            serde_json::json!([]),
        ];
        for (step, state_val) in seq.iter().enumerate() {
            let states = state_val.to_string();
            r.set_feature_states_json(Some(&states)).unwrap();
            if step >= 2 {
                assert!(
                    r.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some(),
                    "queryable={queryable} step={step} should use dirty region"
                );
            }
            let got = r.render().unwrap();
            let mut fresh = Renderer::new(&style, view).unwrap();
            fresh.add_image("checker", &pat, 1.0, false).unwrap();
            if queryable {
                fresh.enable_feature_queries();
            }
            fresh.set_feature_states_json(Some(&states)).unwrap();
            assert_eq!(got, fresh.render().unwrap(), "queryable={queryable} step={step}");
            // The pattern also decides whether queries find polygon 2.
            let everything = r#"{"bounds":[0,0,128,128]}"#;
            let query = |r: &mut Renderer| r.take_feature_index().map(|i| i.query_json(everything).unwrap());
            let hits = query(&mut r);
            assert_eq!(hits, query(&mut fresh), "queryable={queryable} step={step}");
            assert_eq!(hits.is_some_and(|h| h.contains("pat-fill")), queryable && step == 2);
        }
    }
}

#[test]
fn dirty_region_fill_pattern_outline_does_not_bleed_outside_clip() {
    let mut pat = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut pat, 4, 4);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        let mut rgba = Vec::with_capacity(4 * 4 * 4);
        for y in 0..4u8 {
            for x in 0..4u8 {
                let c = if (x + y) % 2 == 0 { [80, 120, 200, 180] } else { [200, 160, 80, 220] };
                rgba.extend_from_slice(&c);
            }
        }
        w.write_image_data(&rgba).unwrap();
    }
    let make_marker = |lng: f64, lat: f64| {
        serde_json::json!({
            "type": "Feature",
            "id": "m1",
            "properties": {},
            "geometry": {"type": "Point", "coordinates": [lng, lat]}
        })
    };
    let make_style = |marker: serde_json::Value| {
        serde_json::json!({
            "version": 8,
            "sources": {
                "polys": {
                    "type": "geojson",
                    "data": {
                        "type": "FeatureCollection",
                        "features": [{
                            "type": "Feature",
                            "id": 1,
                            "properties": {},
                            "geometry": {
                                "type": "Polygon",
                                "coordinates": [[
                                    [-0.004, 51.496],
                                    [0.004, 51.497],
                                    [0.003, 51.504],
                                    [-0.003, 51.503],
                                    [-0.004, 51.496]
                                ]]
                            }
                        }]
                    }
                },
                "marker": {
                    "type": "geojson",
                    "data": {"type": "FeatureCollection", "features": [marker]}
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#f4f4f4"}},
                {"id": "pat", "type": "fill", "source": "polys", "paint": {"fill-pattern": "checker"}},
                {"id": "marker", "type": "circle", "source": "marker", "paint": {"circle-radius": 6.0, "circle-color": "#e63946"}}
            ]
        })
        .to_string()
    };
    let view = View {
        center: [0.0, 51.5],
        zoom: 14.5,
        bearing: 0.0,
        width: 128,
        height: 128,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let stops = [[0.0, 51.5], [0.001, 51.5005], [-0.001, 51.499], [0.002, 51.501]];
    let mut r = Renderer::new(&make_style(make_marker(stops[0][0], stops[0][1])), view).unwrap();
    r.add_image("checker", &pat, 1.0, false).unwrap();
    let _ = r.render().unwrap();
    for (step, &[lng, lat]) in stops.iter().enumerate().skip(1) {
        r.update_geojson("marker", &[make_marker(lng, lat)], &[]).unwrap();
        if step >= 2 {
            assert!(
                r.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some(),
                "step {step} should use dirty region"
            );
        }
        let got = r.render().unwrap();
        let mut fresh = Renderer::new(&make_style(make_marker(lng, lat)), view).unwrap();
        fresh.add_image("checker", &pat, 1.0, false).unwrap();
        assert_eq!(got, fresh.render().unwrap(), "step {step} fill-pattern outline bled outside dirty rect");
    }
}

#[test]
fn dirty_region_geojson_in_place_tile_and_query_delta_match_fresh_renders() {
    let mut pts = Vec::with_capacity(320);
    let mut polys = Vec::with_capacity(320);
    let mut lines = Vec::with_capacity(320);
    for i in 0..320usize {
        let lng = 0.002 + (i % 20) as f64 * 0.00035;
        let lat = 51.501 + (i / 20) as f64 * 0.00025;
        let show = i % 3 != 0;
        pts.push(serde_json::json!({
            "type": "Feature",
            "id": i + 1,
            "properties": {"show": show, "tag": i},
            "geometry": {"type": "Point", "coordinates": [lng, lat]}
        }));
        let d = 0.00012;
        polys.push(serde_json::json!({
            "type": "Feature",
            "id": i + 1,
            "properties": {"show": show},
            "geometry": {"type": "Polygon", "coordinates": [[[lng, lat], [lng + d, lat], [lng + d, lat + d], [lng, lat + d], [lng, lat]]]}
        }));
        lines.push(serde_json::json!({
            "type": "Feature",
            "id": i + 1,
            "properties": {"show": show},
            "geometry": {"type": "LineString", "coordinates": [[lng, lat], [lng + d, lat + d]]}
        }));
    }
    let make_style = |pts: &[serde_json::Value], polys: &[serde_json::Value], lines: &[serde_json::Value]| {
        serde_json::json!({
            "version": 8,
            "sources": {
                "pts": {"type": "geojson", "data": {"type": "FeatureCollection", "features": pts}},
                "polys": {"type": "geojson", "data": {"type": "FeatureCollection", "features": polys}},
                "lines": {"type": "geojson", "data": {"type": "FeatureCollection", "features": lines}}
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#ffffff"}},
                {"id": "poly-l", "type": "fill", "source": "polys", "filter": ["==", ["get", "show"], true], "paint": {"fill-color": "#68d391", "fill-opacity": 0.7}},
                {"id": "line-l", "type": "line", "source": "lines", "filter": ["==", ["get", "show"], true], "paint": {"line-color": "#ed8936", "line-width": 2.5}},
                {"id": "pt-l", "type": "circle", "source": "pts", "filter": ["==", ["get", "show"], true], "paint": {"circle-radius": 4.0, "circle-color": "#3182ce"}}
            ]
        })
        .to_string()
    };
    let view = View {
        center: [0.0055, 51.503],
        zoom: 14.0,
        bearing: 23.0,
        width: 192,
        height: 192,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let full_req = serde_json::json!({"bounds": [0, 0, view.width, view.height]}).to_string();

    for queryable in [true, false] {
        let mut cur_pts = pts.clone();
        let mut cur_polys = polys.clone();
        let mut cur_lines = lines.clone();
        let mut r = Renderer::new(&make_style(&cur_pts, &cur_polys, &cur_lines), view).unwrap();
        if queryable {
            r.enable_feature_queries();
        }
        // Cold render allocates no geojson_tile_rows ordinal tables.
        let _ = r.render().unwrap();
        assert!(r.sources["pts"].geojson_tile_rows().unwrap().borrow().is_empty());

        // Step 1: the initial edit finds the row ordinals of the tile and patches it, and the frame is retained.
        let p1 = serde_json::json!({"type":"Feature","id":100,"properties":{"show":true,"tag":999},"geometry":{"type":"Point","coordinates":[0.0052,51.5028]}});
        cur_pts[99] = p1.clone();
        r.update_geojson("pts", &[p1], &[]).unwrap();
        let _ = r.render().unwrap();
        let held_idx = r.take_feature_index();
        assert!(!r.sources["pts"].geojson_tile_rows().unwrap().borrow().is_empty());

        // Step 2: the first edit of polys/lines already takes the delta path, and so does the second.
        let poly1 = serde_json::json!({"type":"Feature","id":101,"properties":{"show":true},"geometry":{"type":"Polygon","coordinates":[[[0.0050,51.5025],[0.0052,51.5025],[0.0052,51.5027],[0.0050,51.5027],[0.0050,51.5025]]]}});
        let line1 = serde_json::json!({"type":"Feature","id":102,"properties":{"show":true},"geometry":{"type":"LineString","coordinates":[[0.0048,51.5024],[0.0051,51.5027]]}});
        cur_polys[100] = poly1.clone();
        cur_lines[101] = line1.clone();
        r.update_geojson("polys", &[poly1], &[]).unwrap();
        r.update_geojson("lines", &[line1], &[]).unwrap();
        let _ = r.render().unwrap();
        let held_idx2 = r.take_feature_index();
        let base_ptrs: Option<Vec<*const query::LayerIndex>> =
            r.kept.retained().and_then(|rf| rf.query_layers.as_ref()).map(|qls| {
                let base = |i: usize| {
                    let layer: &std::sync::Arc<query::LayerIndex> = qls[i].as_ref().unwrap();
                    layer.delta_base_ptr().unwrap_or(std::sync::Arc::as_ptr(layer))
                };
                [1, 2, 3].map(base).to_vec()
            });

        // Step 3: in-place edits on all 3 sources (including filter match -> no-match on id=100,
        // and filter no-match -> match on id=103 which had 102 % 3 == 0 -> show=false).
        let p2a = serde_json::json!({"type":"Feature","id":100,"properties":{"show":false,"tag":1000},"geometry":{"type":"Point","coordinates":[0.0054,51.5030]}});
        let p2b = serde_json::json!({"type":"Feature","id":103,"properties":{"show":true,"tag":1001},"geometry":{"type":"Point","coordinates":[0.0056,51.5031]}});
        let poly2 = serde_json::json!({"type":"Feature","id":101,"properties":{"show":true},"geometry":{"type":"Polygon","coordinates":[[[0.0051,51.5026],[0.0053,51.5026],[0.0053,51.5028],[0.0051,51.5028],[0.0051,51.5026]]]}});
        let line2 = serde_json::json!({"type":"Feature","id":102,"properties":{"show":true},"geometry":{"type":"LineString","coordinates":[[0.0049,51.5025],[0.0053,51.5028]]}});
        cur_pts[99] = p2a.clone();
        cur_pts[102] = p2b.clone();
        cur_polys[100] = poly2.clone();
        cur_lines[101] = line2.clone();
        r.update_geojson("pts", &[p2a, p2b], &[]).unwrap();
        r.update_geojson("polys", &[poly2], &[]).unwrap();
        r.update_geojson("lines", &[line2], &[]).unwrap();
        assert!(r.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some());
        let px3 = r.render().unwrap();
        let idx3 = r.take_feature_index();
        if let Some(expected_bases) = &base_ptrs {
            let qls = r.kept.retained().unwrap().query_layers.as_ref().unwrap();
            for (slot, &layer_idx) in [1, 2, 3].iter().enumerate() {
                assert_eq!(
                    qls[layer_idx].as_ref().unwrap().delta_base_ptr(),
                    Some(expected_bases[slot]),
                    "layer {layer_idx} should share base LayerIndex via delta overlay"
                );
            }
        }
        let mut fresh3 = Renderer::new(&make_style(&cur_pts, &cur_polys, &cur_lines), view).unwrap();
        if queryable {
            fresh3.enable_feature_queries();
        }
        assert_eq!(px3, fresh3.render().unwrap(), "step 3 rgba queryable={queryable}");
        if let (Some(i3), Some(fi3)) = (idx3, fresh3.take_feature_index()) {
            assert_eq!(i3.query_json(&full_req).unwrap(), fi3.query_json(&full_req).unwrap());
        }

        // Step 4: repeated drag on the same feature reuses the EXACT same delta base (no chaining).
        let p3 = serde_json::json!({"type":"Feature","id":103,"properties":{"show":true,"tag":1002},"geometry":{"type":"Point","coordinates":[0.0058,51.5032]}});
        cur_pts[102] = p3.clone();
        r.update_geojson("pts", &[p3], &[]).unwrap();
        let px4 = r.render().unwrap();
        let idx4 = r.take_feature_index();
        if let Some(expected_bases) = &base_ptrs {
            let qls = r.kept.retained().unwrap().query_layers.as_ref().unwrap();
            assert_eq!(qls[3].as_ref().unwrap().delta_base_ptr(), Some(expected_bases[2]));
        }
        let mut fresh4 = Renderer::new(&make_style(&cur_pts, &cur_polys, &cur_lines), view).unwrap();
        if queryable {
            fresh4.enable_feature_queries();
        }
        assert_eq!(px4, fresh4.render().unwrap(), "step 4 rgba queryable={queryable}");
        if let (Some(i4), Some(fi4)) = (idx4, fresh4.take_feature_index()) {
            assert_eq!(i4.query_json(&full_req).unwrap(), fi4.query_json(&full_req).unwrap());
        }

        // Step 5: removal matches fresh render + query.
        cur_pts.remove(102);
        r.update_geojson("pts", &[], &[serde_json::json!(103)]).unwrap();
        let px5 = r.render().unwrap();
        let idx5 = r.take_feature_index();
        let mut fresh5 = Renderer::new(&make_style(&cur_pts, &cur_polys, &cur_lines), view).unwrap();
        if queryable {
            fresh5.enable_feature_queries();
        }
        assert_eq!(px5, fresh5.render().unwrap(), "step 5 rgba queryable={queryable}");
        if let (Some(i5), Some(fi5)) = (idx5, fresh5.take_feature_index()) {
            let hits =
                |index: Box<FeatureIndex>| crate::query::hits_without_index(&index.query_json(&full_req).unwrap());
            assert_eq!(hits(i5), hits(fi5));
        }
        drop((held_idx, held_idx2));
    }
}

#[test]
fn dirty_region_feature_state_size_and_pattern_use_delta_layer_index() {
    let pts: Vec<serde_json::Value> = (0..320)
        .map(|i| {
            let lng = 0.002 + (i % 20) as f64 * 0.00035;
            let lat = 51.501 + (i / 20) as f64 * 0.00025;
            serde_json::json!({"type":"Feature","id":i + 1,"properties":{},"geometry":{"type":"Point","coordinates":[lng,lat]}})
        })
        .collect();
    let lines: Vec<serde_json::Value> = (0..320)
        .map(|i| {
            let lng = 0.002 + (i % 20) as f64 * 0.00035;
            let lat = 51.501 + (i / 20) as f64 * 0.00025;
            serde_json::json!({"type":"Feature","id":i + 1,"properties":{},"geometry":{"type":"LineString","coordinates":[[lng,lat],[lng + 0.00018,lat + 0.0001]]}})
        })
        .collect();
    let polys: Vec<serde_json::Value> = (0..320)
        .map(|i| {
            let lng = 0.002 + (i % 20) as f64 * 0.00035;
            let lat = 51.501 + (i / 20) as f64 * 0.00025;
            let d = 0.00012;
            serde_json::json!({"type":"Feature","id":i + 1,"properties":{"pat":i != 10},"geometry":{"type":"Polygon","coordinates":[[[lng,lat],[lng+d,lat],[lng+d,lat+d],[lng,lat+d],[lng,lat]]]}})
        })
        .collect();
    let make_style = |polys: &[serde_json::Value]| {
        serde_json::json!({
            "version": 8,
            "sprite": "https://example.test/sprite",
            "sources": {
                "pts": {"type": "geojson", "data": {"type": "FeatureCollection", "features": pts}},
                "lines": {"type": "geojson", "data": {"type": "FeatureCollection", "features": lines}},
                "polys": {"type": "geojson", "data": {"type": "FeatureCollection", "features": polys}}
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#ffffff"}},
                {"id": "poly-l", "type": "fill", "source": "polys", "paint": {
                    "fill-pattern": ["case", ["any", ["get", "pat"], ["boolean", ["feature-state", "lit"], false]], "checker", ""]
                }},
                {"id": "line-l", "type": "line", "source": "lines", "paint": {
                    "line-color": "#008800",
                    "line-width": ["case", ["boolean", ["feature-state", "wide"], false], 10, 0]
                }},
                {"id": "pt-l", "type": "circle", "source": "pts", "paint": {
                    "circle-color": "#0000cc",
                    "circle-radius": ["case",
                        ["boolean", ["feature-state", "hide"], false], 0,
                        ["boolean", ["feature-state", "big"], false], 12,
                        4
                    ]
                }}
            ]
        })
        .to_string()
    };
    let sprite_json = br#"{"checker":{"width":2,"height":2,"x":0,"y":0,"pixelRatio":1}}"#;
    let sprite_png = encode_png(&[255, 0, 0, 255, 0, 0, 255, 255, 0, 0, 255, 255, 255, 0, 0, 255], 2, 2).unwrap();
    let provide_sprite = |r: &mut Renderer| {
        for res in r.needs() {
            if res.url.ends_with(".json") {
                r.provide(&res.url, Some(sprite_json));
            } else if res.url.ends_with(".png") {
                r.provide(&res.url, Some(&sprite_png));
            }
        }
    };

    let view = View {
        center: [0.0055, 51.503],
        zoom: 14.0,
        bearing: 17.0,
        width: 256,
        height: 256,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let full_req = r#"{"bounds":[0,0,256,256]}"#;
    let mut cur_polys = polys.clone();
    let mut r = Renderer::new(&make_style(&cur_polys), view).unwrap();
    r.enable_feature_queries();
    provide_sprite(&mut r);

    // Seed initial state so line-l has a non-empty base LayerIndex too.
    r.set_feature_states_json(Some(r#"[{"source":"lines","id":2,"state":{"wide":true}}]"#)).unwrap();
    let px0 = r.render().unwrap();
    let held_idx0 = r.take_feature_index().unwrap();
    let held_q0 = held_idx0.query_json(full_req).unwrap();
    let base_ptrs: Vec<*const query::LayerIndex> = {
        let rf = r.kept.retained().unwrap();
        assert!(
            rf.layer_max_pad[2].is_finite() && rf.layer_max_pad[2] > 10.0,
            "line-l observed max pad should be finite and reflect initial wide line: {:?}",
            rf.layer_max_pad[2]
        );
        assert!(
            rf.layer_max_pad[3].is_finite() && rf.layer_max_pad[3] >= 5.5 && rf.layer_max_pad[3] < 8.0,
            "pt-l observed initial max pad should reflect r=4: {:?}",
            rf.layer_max_pad[3]
        );
        let qls = rf.query_layers.as_ref().unwrap();
        (1..=3).map(|i| std::sync::Arc::as_ptr(qls[i].as_ref().unwrap())).collect()
    };

    // Trigger first edit to retain frame & exercise feature-state size/pattern delta updates.
    let mut states = vec![
        serde_json::json!({"source":"lines","id":2,"state":{"wide":true}}),
        serde_json::json!({"source":"pts","id":105,"state":{"big":true}}),
        serde_json::json!({"source":"lines","id":105,"state":{"wide":true}}),
        serde_json::json!({"source":"polys","id":11,"state":{"lit":true}}),
    ];
    let mut s_big = expression::Object::new();
    s_big.insert("big".into(), expression::Value::Bool(true));
    r.set_feature_state("pts", None, "105", &s_big);
    let mut s_wide = expression::Object::new();
    s_wide.insert("wide".into(), expression::Value::Bool(true));
    r.set_feature_state("lines", None, "105", &s_wide);
    let mut s_lit = expression::Object::new();
    s_lit.insert("lit".into(), expression::Value::Bool(true));
    r.set_feature_state("polys", None, "11", &s_lit);
    assert!(r.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some());
    let px1 = r.render().unwrap();
    assert_ne!(px1, px0);
    let idx1 = r.take_feature_index().unwrap();
    {
        let rf = r.kept.retained().unwrap();
        assert!(
            rf.layer_max_pad[3].is_finite() && rf.layer_max_pad[3] >= 13.5,
            "pt-l max pad must grow after feature-state circle-radius hover (4->12): {:?}",
            rf.layer_max_pad[3]
        );
        let qls = rf.query_layers.as_ref().unwrap();
        for (k, layer_idx) in (1..=3).enumerate() {
            assert_eq!(
                qls[layer_idx].as_ref().unwrap().delta_base_ptr(),
                Some(base_ptrs[k]),
                "layer {layer_idx} should delta-update over its immutable base"
            );
        }
    }
    assert_eq!(held_idx0.query_json(full_req).unwrap(), held_q0, "previous FeatureIndex must stay immutable");
    let check = |label: &str,
                 got_px: &[u8],
                 got_idx: &FeatureIndex,
                 polys_now: &[serde_json::Value],
                 st: &[serde_json::Value]| {
        let mut fresh = Renderer::new(&make_style(polys_now), view).unwrap();
        fresh.enable_feature_queries();
        provide_sprite(&mut fresh);
        fresh.set_feature_states_json(Some(&serde_json::to_string(st).unwrap())).unwrap();
        assert_eq!(got_px, fresh.render().unwrap().as_slice(), "{label}: RGBA mismatch");
        assert_eq!(
            got_idx.query_json(full_req).unwrap(),
            fresh.take_feature_index().unwrap().query_json(full_req).unwrap(),
            "{label}: queryRenderedFeatures mismatch"
        );
    };
    check("step 1 (grow circle, widen line 0->10, light fill-pattern)", &px1, &idx1, &cur_polys, &states);

    // Step 2: hide circle (12 -> 0), shrink line (10 -> 0), turn off fill-pattern ("checker" -> "").
    let mut s_hide = expression::Object::new();
    s_hide.insert("hide".into(), expression::Value::Bool(true));
    r.set_feature_state("pts", None, "105", &s_hide);
    r.remove_feature_state("lines", None, Some("105"), Some("wide"));
    r.remove_feature_state("polys", None, Some("11"), Some("lit"));
    states = vec![
        serde_json::json!({"source":"lines","id":2,"state":{"wide":true}}),
        serde_json::json!({"source":"pts","id":105,"state":{"big":true,"hide":true}}),
    ];
    assert!(r.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some());
    let px2 = r.render().unwrap();
    let idx2 = r.take_feature_index().unwrap();
    {
        let qls = r.kept.retained().unwrap().query_layers.as_ref().unwrap();
        for (k, layer_idx) in (1..=3).enumerate() {
            assert_eq!(qls[layer_idx].as_ref().unwrap().delta_base_ptr(), Some(base_ptrs[k]));
        }
    }
    check("step 2 (hide circle, shrink line 10->0, hide fill-pattern)", &px2, &idx2, &cur_polys, &states);

    // Step 3: combine update_geojson AND feature-state fill-pattern change on the same fill layer.
    // First edit enables geojson_tile_rows; second edit patches in place alongside feature-state.
    let poly_at = |id: usize, lng: f64, lat: f64| {
        let d = 0.00012;
        serde_json::json!({"type":"Feature","id":id,"properties":{"pat":true},"geometry":{"type":"Polygon","coordinates":[[[lng,lat],[lng+d,lat],[lng+d,lat+d],[lng,lat+d],[lng,lat]]]}})
    };
    let moved_a = poly_at(106, 0.0056, 51.5031);
    cur_polys[105] = moved_a.clone();
    r.update_geojson("polys", &[moved_a], &[]).unwrap();
    let _ = r.render().unwrap();
    let poly_base_after_ordinals =
        std::sync::Arc::as_ptr(r.kept.retained().unwrap().query_layers.as_ref().unwrap()[1].as_ref().unwrap());
    let moved_b = poly_at(106, 0.0058, 51.5032);
    cur_polys[105] = moved_b.clone();
    r.update_geojson("polys", &[moved_b], &[]).unwrap();
    r.set_feature_state("polys", None, "11", &s_lit);
    states.push(serde_json::json!({"source":"polys","id":11,"state":{"lit":true}}));
    assert!(r.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some());
    let px3 = r.render().unwrap();
    let idx3 = r.take_feature_index().unwrap();
    {
        let qls = r.kept.retained().unwrap().query_layers.as_ref().unwrap();
        assert_eq!(qls[1].as_ref().unwrap().delta_base_ptr(), Some(poly_base_after_ordinals));
    }
    check("step 3 (combined update_geojson + feature-state fill-pattern)", &px3, &idx3, &cur_polys, &states);

    // Step 4: data-driven circle-radius and line-width GeoJSON edits stay on dirty regions +
    // DeltaBase + PaintPadHint even when a feature grows its size via update_geojson.
    let mut dd_pts: Vec<serde_json::Value> = (0..320)
        .map(|i| {
            let lng = 0.002 + (i % 20) as f64 * 0.00035;
            let lat = 51.501 + (i / 20) as f64 * 0.00025;
            serde_json::json!({"type":"Feature","id":i + 1,"properties":{"sz": 2.0 + (i % 4) as f64},"geometry":{"type":"Point","coordinates":[lng,lat]}})
        })
        .collect();
    let mut dd_lines: Vec<serde_json::Value> = (0..320)
        .map(|i| {
            let lng = 0.002 + (i % 20) as f64 * 0.00035;
            let lat = 51.501 + (i / 20) as f64 * 0.00025;
            serde_json::json!({"type":"Feature","id":i + 1,"properties":{"w": 1.5 + (i % 3) as f64},"geometry":{"type":"LineString","coordinates":[[lng,lat],[lng + 0.00018,lat + 0.0001]]}})
        })
        .collect();
    let mut marker = vec![
        serde_json::json!({"type":"Feature","id":1,"properties":{"sz":5.0},"geometry":{"type":"Point","coordinates":[0.0055,51.503]}}),
    ];
    let make_dd_style = |p: &[serde_json::Value], l: &[serde_json::Value], m: &[serde_json::Value]| {
        serde_json::json!({
            "version": 8,
            "sources": {
                "pts": {"type": "geojson", "data": {"type": "FeatureCollection", "features": p}},
                "lines": {"type": "geojson", "data": {"type": "FeatureCollection", "features": l}},
                "marker": {"type": "geojson", "data": {"type": "FeatureCollection", "features": m}}
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#ffffff"}},
                {"id": "line-l", "type": "line", "source": "lines", "paint": {
                    "line-color": "#008800",
                    "line-width": ["get", "w"]
                }},
                {"id": "pt-l", "type": "circle", "source": "pts", "paint": {
                    "circle-color": "#0000cc",
                    "circle-radius": ["get", "sz"]
                }},
                {"id": "mk-l", "type": "circle", "source": "marker", "paint": {
                    "circle-color": "#cc0000",
                    "circle-radius": ["get", "sz"]
                }}
            ]
        })
        .to_string()
    };
    let mut rd = Renderer::new(&make_dd_style(&dd_pts, &dd_lines, &marker), view).unwrap();
    rd.enable_feature_queries();
    let _ = rd.render().unwrap();
    // Warmup edit to enable retention & geojson_tile_rows.
    let p_warm = serde_json::json!({"type":"Feature","id":105,"properties":{"sz":4.0},"geometry":{"type":"Point","coordinates":[0.0055,51.503]}});
    dd_pts[104] = p_warm.clone();
    rd.update_geojson("pts", &[p_warm], &[]).unwrap();
    let l_warm = serde_json::json!({"type":"Feature","id":105,"properties":{"w":3.0},"geometry":{"type":"LineString","coordinates":[[0.0055,51.503],[0.0057,51.5031]]}});
    dd_lines[104] = l_warm.clone();
    rd.update_geojson("lines", &[l_warm], &[]).unwrap();
    let _ = rd.render().unwrap();
    let dd_bases: Vec<*const query::LayerIndex> = {
        let qls = rd.kept.retained().unwrap().query_layers.as_ref().unwrap();
        [1, 2].into_iter().map(|i| std::sync::Arc::as_ptr(qls[i].as_ref().unwrap())).collect()
    };
    // Move AND grow data-driven point (sz 4 -> 18), line (w 3 -> 12), and small 1-feature marker (sz 5 -> 14).
    let p_big = serde_json::json!({"type":"Feature","id":105,"properties":{"sz":18.0},"geometry":{"type":"Point","coordinates":[0.0058,51.5032]}});
    dd_pts[104] = p_big.clone();
    rd.update_geojson("pts", &[p_big], &[]).unwrap();
    let l_big = serde_json::json!({"type":"Feature","id":105,"properties":{"w":12.0},"geometry":{"type":"LineString","coordinates":[[0.0056,51.5031],[0.0058,51.5032]]}});
    dd_lines[104] = l_big.clone();
    rd.update_geojson("lines", &[l_big], &[]).unwrap();
    let m_big = serde_json::json!({"type":"Feature","id":1,"properties":{"sz":14.0},"geometry":{"type":"Point","coordinates":[0.0053,51.5029]}});
    marker[0] = m_big.clone();
    rd.update_geojson("marker", &[m_big], &[]).unwrap();
    assert!(rd.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some());
    let dd_px = rd.render().unwrap();
    let dd_idx = rd.take_feature_index().unwrap();
    {
        let rf = rd.kept.retained().unwrap();
        assert!(rf.layer_max_pad[1] >= 15.5, "line-l max_pad must grow for w=12: {}", rf.layer_max_pad[1]);
        assert!(rf.layer_max_pad[2] >= 19.5, "pt-l max_pad must grow for sz=18: {}", rf.layer_max_pad[2]);
        assert!(rf.layer_max_pad[3] >= 15.5, "mk-l max_pad must grow for sz=14: {}", rf.layer_max_pad[3]);
        let qls = rf.query_layers.as_ref().unwrap();
        assert_eq!(qls[1].as_ref().unwrap().delta_base_ptr(), Some(dd_bases[0]));
        assert_eq!(qls[2].as_ref().unwrap().delta_base_ptr(), Some(dd_bases[1]));
    }
    let mut fresh_dd = Renderer::new(&make_dd_style(&dd_pts, &dd_lines, &marker), view).unwrap();
    fresh_dd.enable_feature_queries();
    assert_eq!(dd_px, fresh_dd.render().unwrap(), "step 4 dd GeoJSON RGBA mismatch");
    assert_eq!(
        dd_idx.query_json(full_req).unwrap(),
        fresh_dd.take_feature_index().unwrap().query_json(full_req).unwrap(),
        "step 4 dd GeoJSON query mismatch"
    );
}

#[test]
fn dirty_region_symbol_pin_updates_independent_and_colliding_labels() {
    let base_pins = vec![
        serde_json::json!({"type":"Feature","id":1,"properties":{},"geometry":{"type":"Point","coordinates":[0.0055,51.5030]}}),
        serde_json::json!({"type":"Feature","id":2,"properties":{},"geometry":{"type":"Point","coordinates":[0.0068,51.5036]}}),
    ];
    let sprite_json = br#"{"pin-a":{"width":12,"height":12,"x":0,"y":0,"pixelRatio":1},"pin-b":{"width":12,"height":12,"x":12,"y":0,"pixelRatio":1}}"#;
    let mut rgba = vec![0u8; 24 * 12 * 4];
    for y in 0..12 {
        for x in 0..24 {
            let off = (y * 24 + x) * 4;
            rgba[off..off + 4].copy_from_slice(if x < 12 { &[220, 40, 40, 255] } else { &[40, 80, 220, 255] });
        }
    }
    let sprite_png = encode_png(&rgba, 24, 12).unwrap();
    let provide = |r: &mut Renderer| {
        for res in r.needs() {
            if res.url.ends_with(".json") {
                r.provide(&res.url, Some(sprite_json));
            } else if res.url.ends_with(".png") {
                r.provide(&res.url, Some(&sprite_png));
            }
        }
    };
    let view = View {
        center: [0.0055, 51.503],
        zoom: 14.0,
        bearing: 0.0,
        width: 256,
        height: 256,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let full_req = r#"{"bounds":[0,0,256,256]}"#;

    for independent in [true, false] {
        let make_style = |lng: f64, lat: f64| {
            serde_json::json!({
                "version": 8,
                "sprite": "https://example.test/sprite",
                "sources": {
                    "base": {"type": "geojson", "data": {"type": "FeatureCollection", "features": base_pins}},
                    "pin": {"type": "geojson", "data": {"type": "FeatureCollection", "features": [
                        {"type":"Feature","id":10,"properties":{},"geometry":{"type":"Point","coordinates":[lng,lat]}}
                    ]}}
                },
                "layers": [
                    {"id": "bg", "type": "background", "paint": {"background-color": "#ffffff"}},
                    {"id": "base-sym", "type": "symbol", "source": "base", "layout": {"icon-image": "pin-b"}},
                    {"id": "pin-dot", "type": "circle", "source": "pin", "paint": {"circle-radius": 5, "circle-color": "#22aa44"}},
                    {"id": "pin-sym", "type": "symbol", "source": "pin", "layout": {
                        "icon-image": "pin-a",
                        "icon-allow-overlap": independent,
                        "icon-ignore-placement": independent
                    }}
                ]
            })
            .to_string()
        };
        let mut r = Renderer::new(&make_style(0.0040, 51.5025), view).unwrap();
        r.enable_feature_queries();
        provide(&mut r);
        let _ = r.render().unwrap();
        // Warmup edit to enter retained-frame mode.
        let warm = serde_json::json!({"type":"Feature","id":10,"properties":{},"geometry":{"type":"Point","coordinates":[0.0042,51.5026]}});
        r.update_geojson("pin", &[warm], &[]).unwrap();
        let _ = r.render().unwrap();

        // Move pin directly onto base pin 1 (causing collision hide when !independent),
        // then move it away again (revealing base pin 1 again!).
        for (step, (lng, lat)) in [(0.0055, 51.5030), (0.0068, 51.5036), (0.0044, 51.5027)].into_iter().enumerate() {
            let next = serde_json::json!({"type":"Feature","id":10,"properties":{},"geometry":{"type":"Point","coordinates":[lng,lat]}});
            r.update_geojson("pin", &[next], &[]).unwrap();
            assert!(
                r.kept.retained().is_some_and(|rf| !rf.dirty_symbol_layers.is_empty()),
                "independent={independent} step={step} should track dirty symbol layer"
            );
            let px = r.render().unwrap();
            let idx = r.take_feature_index().unwrap();
            let mut fresh = Renderer::new(&make_style(lng, lat), view).unwrap();
            fresh.enable_feature_queries();
            provide(&mut fresh);
            assert_eq!(px, fresh.render().unwrap(), "independent={independent} step={step} RGBA mismatch");
            assert_eq!(
                idx.query_json(full_req).unwrap(),
                fresh.take_feature_index().unwrap().query_json(full_req).unwrap(),
                "independent={independent} step={step} query mismatch"
            );
        }
    }
}

#[test]
fn retained_translucent_pixels_are_converted_once_across_pans() {
    let style = r##"{
        "version": 8, "sources": {},
        "layers": [{"id":"bg", "type":"background",
                    "paint":{"background-color":"#e37423", "background-opacity":0.5}}]
    }"##;
    let view = |dx: f64, dy: f64| View {
        center: [dx * 360.0 / 8192.0, tile::mercator_lat(0.5 + dy / 8192.0)],
        zoom: 4.0,
        bearing: 0.0,
        width: 79,
        height: 61,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let mut r = Renderer::new(style, view(0.0, 0.0)).unwrap();
    let expected = r.render().unwrap();
    assert!(expected[0] > expected[3] && expected[3] > 0);
    r.set_view(view(1.0, 0.0));
    assert_eq!(r.render().unwrap(), expected);
    // Exercise a narrow strip, full-width rows, then both strips at once.
    for (dx, dy) in [(4.0, 0.0), (4.0, 3.0), (-1.0, -1.0)] {
        r.set_view(view(dx, dy));
        assert!(r.kept.retained().unwrap().dirty.is_some());
        assert_eq!(r.render().unwrap(), expected);
        assert_eq!(r.kept.retained().unwrap().rgba(), expected);
        assert_eq!(r.render().unwrap(), expected);
    }
}

#[test]
fn pixel_pan_uses_an_absolute_origin_and_restores_the_logical_view() {
    let style = r#"{"version":8,"sources":{"p":{"type":"geojson","data":{"type":"Point","coordinates":[13.405,52.52]}}},
        "layers":[{"id":"dot","type":"circle","source":"p","paint":{"circle-radius":6}}]}"#;
    let view = View {
        center: [13.405, 52.52],
        zoom: 15.25,
        bearing: 0.,
        width: 160,
        height: 120,
        pixel_ratio: 2.,
        margin: 0,
        tiled: false,
    };
    for pixel_ratio in [1., 1.25, 1.5, 2.] {
        let view = View { pixel_ratio, ..view };
        let mut r = Renderer::new(style, view).unwrap();
        let start = r.transform.center;
        let size = r.transform.world_size;
        let mut logical = view;
        for (i, offset) in [[0, 0], [4, 1], [25, 9], [-6, -12], [3, 7]].into_iter().enumerate() {
            let [x, y] = offset.map(|n| n as f64 / view.pixel_ratio);
            logical.center =
                [view.center[0] + (x + 0.2) * 360. / size, tile::mercator_lat((start[1] + y - 0.1) / size)];
            r.set_pixel_pan(logical, view.center, offset);
            assert_eq!(r.transform.center, [start[0] + x, start[1] + y]);
            let ticket = r.clock;
            r.set_pixel_pan(logical, view.center, offset);
            assert_eq!(r.clock, ticket);
            if i >= 2 {
                assert!(r.kept.retained().is_some_and(|rf| rf.dirty.is_some()), "ratio {pixel_ratio}, step {i}");
            }
            let (pixels, _) = r.render_frame_ms(0, Some(i as f64 * 16.), 180.).unwrap();
            let mut fresh = Renderer::new(style, logical).unwrap();
            fresh.set_pixel_pan(logical, view.center, offset);
            assert!(pixels == fresh.render().unwrap());
        }
        // No pointer movement between the final sample and moveend.
        r.set_view(logical);
        let mut fresh = Renderer::new(style, logical).unwrap();
        assert_eq!(r.transform.center, fresh.transform.center);
        assert!(r.render().unwrap() == fresh.render().unwrap());

        // A stale origin must not move a new camera.
        r.set_pixel_pan(logical, [0., 0.], [3, 7]);
        assert_eq!(r.transform.center, fresh.transform.center);
        assert!(r.pixel_pan.is_none());
    }
}

#[test]
fn fractional_dpr_pan_reuses_roads_and_patterned_fills_below_symbols() {
    let style = serde_json::json!({
        "version": 8,
        "sources": {"area": {"type":"geojson","data":{"type":"Polygon",
            "coordinates":[[[-0.16,0.07],[0.18,0.04],[0.13,-0.05],[-0.16,0.07]]]}}},
        "layers": [
            {"id":"bg","type":"background","paint":{"background-color":"white"}},
            {"id":"fill","type":"fill","source":"area","paint":{"fill-pattern":"stripes"}},
            {"id":"road","type":"line","source":"area","paint":{"line-width":2.5,"line-color":"blue"}},
            {"id":"verge","type":"line","source":"area","paint":{
                "line-width":1.2,"line-offset":4,"line-opacity":0.4}},
            {"id":"pin","type":"symbol","source":"area","layout":{"icon-image":"stripes"}}
        ]
    })
    .to_string();
    let initial = View {
        center: [0., 0.],
        zoom: 8.,
        bearing: 0.,
        width: 128,
        height: 96,
        pixel_ratio: 1.5,
        margin: 0,
        tiled: false,
    };
    let make = || {
        let mut r = Renderer::new(&style, initial).unwrap();
        let png = encode_png(&[255, 0, 0, 255, 0, 255, 0, 255].repeat(32), 8, 8).unwrap();
        r.add_image("stripes", &png, 1., false).unwrap();
        r
    };
    for queryable in [false, true] {
        let mut r = make();
        let mut reference = make();
        if queryable {
            r.enable_feature_queries();
            reference.enable_feature_queries();
        }
        let size = r.transform.world_size * initial.pixel_ratio;
        for (i, [dx, dy]) in [[0, 0], [5, 1], [19, 7], [-12, -8], [0, 0]].into_iter().enumerate() {
            let v = View { center: [dx as f64 * 360. / size, tile::mercator_lat(0.5 + dy as f64 / size)], ..initial };
            r.set_pixel_pan(v, initial.center, [dx, dy]);
            reference.set_pixel_pan(v, initial.center, [dx, dy]);
            reference.kept = Default::default();
            assert_eq!(r.kept.pan().is_some_and(|b| !b.pixels.is_empty()), i >= 2);
            let time = Some(i as f64 * 16.);
            let (pixels, pending) = r.render_frame_ms(0, time, 180.).unwrap();
            let (expected, fading) = reference.render_frame_ms(0, time, 180.).unwrap();
            assert_eq!(pending, fading);
            assert!(pixels == expected, "pan step {i}");
            assert_eq!(r.probe.path.get(), if i >= 2 { FramePath::Pan } else { FramePath::Clear });
            assert_eq!(reference.probe.path.get(), FramePath::Clear);
            if queryable {
                let hits = r.take_feature_index().unwrap();
                let full = reference.take_feature_index().unwrap();
                for req in [r#"{"bounds":[0,0,128,96]}"#, r#"{"bounds":[64,48,64,48]}"#, r#"{"bounds":[0,0,12,96]}"#] {
                    assert_eq!(hits.query_json(req).unwrap(), full.query_json(req).unwrap(), "step {i}, {req}");
                }
            }
            if i >= 2 {
                let bg = &r.kept.pan().unwrap().pixels;
                assert!(bg.contains(&[0, 0, 255, 255]));
                assert!(bg.iter().any(|p| p[0] != p[1]));
            }
        }
    }
}

#[test]
fn pixel_pan_repaints_circles_from_arriving_and_departing_tiles() {
    let initial = View {
        center: [0., 0.],
        zoom: 8.,
        bearing: 0.,
        width: 128,
        height: 96,
        pixel_ratio: 1.5,
        margin: 0,
        tiled: false,
    };
    let size = 512. * 256. * initial.pixel_ratio;
    let center = |x: i32, y: i32| [x as f64 * 360. / size, tile::mercator_lat(0.5 + y as f64 / size)];
    // At (+/-96, +/-72) a tile corner leaves the viewport. The circle's
    // center is outside the overlap but its translated stroke reaches inside.
    for sign in [1, -1] {
        for (radius, bounded) in
            [(serde_json::json!(6), true), (serde_json::json!(["get", "size"]), false), (serde_json::json!(200), false)]
        {
            let style = serde_json::json!({
                "version": 8,
                "sources": {"points": {"type":"geojson", "data":{
                    "type":"Feature", "properties":{"size":6},
                    "geometry":{"type":"Point","coordinates":center(-sign, -sign)}
                }}},
                "layers": [{"id":"dot","type":"circle","source":"points","paint":{
                    "circle-radius":radius, "circle-color":"blue", "circle-opacity":0.6,
                    "circle-stroke-width":2, "circle-translate":[8*sign, 6*sign]
                }}]
            })
            .to_string();
            let mut r = Renderer::new(&style, initial).unwrap();
            let mut reference = Renderer::new(&style, initial).unwrap();
            for (i, [x, y]) in
                [[92, 68], [94, 70], [98, 70], [94, 70], [94, 74], [94, 70], [98, 74], [94, 70]].into_iter().enumerate()
            {
                let offset = [x * sign, y * sign];
                let v = View { center: center(offset[0], offset[1]), ..initial };
                r.set_pixel_pan(v, initial.center, offset);
                reference.set_pixel_pan(v, initial.center, offset);
                reference.kept = Default::default();
                let reused = r.kept.retained().is_some_and(|frame| frame.dirty.is_some());
                assert_eq!(reused, bounded && i >= 2, "step {i} at {offset:?} for {radius}");
                let time = Some(i as f64 * 16.);
                let (pixels, _) = r.render_frame_ms(0, time, 180.).unwrap();
                let (full, _) = reference.render_frame_ms(0, time, 180.).unwrap();
                assert!(pixels == full, "step {i} at {offset:?} for {radius}");
                assert_eq!(full.iter().any(|&v| v != 0), x < 96 && y < 72, "visible at {offset:?}");
            }
        }
    }
}

#[test]
fn pixel_pan_draws_the_exact_view_if_no_pixels_can_be_reused() {
    let layers = |order: [usize; 2]| {
        let layers = [
            serde_json::json!({"id":"road","type":"line","source":"s"}),
            serde_json::json!({"id":"pin","type":"symbol","source":"s","layout":{"icon-image":"pin"}}),
        ];
        serde_json::json!({
            "version": 8,
            "sources": {"s":{"type":"geojson","data":{"type":"LineString","coordinates":[[-1,-1],[1,1]]}}},
            "layers": order.map(|i| &layers[i])
        })
        .to_string()
    };
    let initial = View {
        center: [0., 0.],
        zoom: 9.,
        bearing: 0.,
        width: 128,
        height: 96,
        pixel_ratio: 1.5,
        margin: 0,
        tiled: false,
    };
    let lng = |x: f64| x * 360. / (512. * 512. * initial.pixel_ratio);
    let moved = View { center: [lng(5.3), 0.], ..initial };
    // Geometry above a symbol prevents scrolling in either query mode.
    for (order, queries, snaps) in
        [([0, 1], false, true), ([1, 0], false, false), ([0, 1], true, true), ([1, 0], true, false)]
    {
        let make = || {
            let mut r = Renderer::new(&layers(order), initial).unwrap();
            if queries {
                r.enable_feature_queries();
            }
            r
        };
        let mut r = make();
        r.render_frame_ms(0, Some(0.), 180.).unwrap();
        r.set_pixel_pan(moved, initial.center, [5, 0]);
        assert_eq!(r.pixel_pan.is_some(), snaps, "{order:?} {queries}");
        let clock = r.clock;
        r.set_pixel_pan(moved, initial.center, [5, 0]);
        assert_eq!(r.clock, clock, "the same sample changes nothing");
        if !snaps {
            let mut exact = make();
            exact.set_view(moved);
            assert_eq!(r.transform.center, exact.transform.center);
            assert!(r.render().unwrap() == exact.render().unwrap());
        }
    }
    // The size limit counts output pixels: 2560 x 1440 CSS pixels fit at a ratio of 2.
    for (width, height, snaps) in [(2560, 1440, true), (3840, 2160, false)] {
        let [initial, moved] = [initial, moved].map(|v| View { width, height, pixel_ratio: 2., ..v });
        let mut r = Renderer::new(&layers([0, 1]), initial).unwrap();
        r.set_pixel_pan(View { center: [lng(5. * 1.5 / 2.), 0.], ..moved }, initial.center, [5, 0]);
        assert_eq!(r.pixel_pan.is_some(), snaps, "{width} x {height}");
    }
}

#[test]
fn pixel_pan_keeps_the_background_when_a_new_tile_only_needs_glyphs() {
    let initial = View {
        center: [0., 0.],
        zoom: 8.,
        bearing: 0.,
        width: 128,
        height: 96,
        pixel_ratio: 1.5,
        margin: 0,
        tiled: false,
    };
    let lng = |x: i32| x as f64 * 360. / (512. * 256. * initial.pixel_ratio);
    let style = serde_json::json!({
        "version":8, "glyphs":"/{fontstack}/{range}",
        "sources":{"g":{"type":"geojson","buffer":0,"data":{"type":"Point","coordinates":[lng(1),0]}}},
        "layers":[
            {"id":"dot","type":"circle","source":"g","paint":{"circle-radius":7, "circle-translate":[-7,0]}},
            {"id":"label","type":"symbol","source":"g","layout":{"text-field":"A","text-font":["Test Font"]}}
        ]
    })
    .to_string();
    let mut r = Renderer::new(&style, initial).unwrap();
    let mut reference = Renderer::new(&style, initial).unwrap();
    let url = "/Test Font/0-255";
    for (i, dx) in [-102, -100, -94, -90, -80, -102].into_iter().enumerate() {
        let v = View { center: [lng(dx), 0.], ..initial };
        for renderer in [&mut r, &mut reference] {
            renderer.set_pixel_pan(v, initial.center, [dx, 0]);
        }
        reference.kept = Default::default();
        let time = Some(i as f64 * 16.);
        let (pixels, pending) = r.render_frame_ms(0, time, 180.).unwrap();
        let (full, fading) = reference.render_frame_ms(0, time, 180.).unwrap();
        assert_eq!(pending, fading);
        assert!(pixels == full, "step {i}");
        assert_eq!(r.kept.pan().is_some_and(|b| !b.pixels.is_empty()), i > 0, "step {i}");
        assert_eq!(pixels.iter().any(|&v| v != 0), dx > -96);
        if i == 2 {
            assert_eq!(r.needs(), [Resource { url: url.into() }]);
            assert!(r.fades.as_ref().unwrap().waiting_for_glyphs);
            r.provide(url, None);
            reference.provide(url, None);
            assert!(r.kept.pan().is_some());
        } else {
            assert!(r.needs().is_empty());
        }
    }
}

/// Vector tiles arrive during a drag in any order, next to parents, children and slices that stand in for them.
#[test]
fn pixel_pans_while_tiles_load_match_full_redraws() {
    for defer in [false, true] {
        check_pan_during_delivery(defer);
    }
}

fn check_pan_during_delivery(defer: bool) {
    let polygon = |ty, path: &[[i32; 2]]| mvt::Feature {
        ty,
        id: Some(mvt::FeatureId::Mvt(1)),
        geometry: mvt::Geometry::from_paths(vec![path.to_vec()]),
        properties: Default::default(),
    };
    let tile = |seed: i32| {
        let edge = 300 + seed * 37 % 1500;
        let points = [[40, 60], [4090, 2000], [2048, 4000], [edge, edge]];
        let square = [[-80, edge], [4176, edge], [4176, 3000], [-80, 3000]];
        let layer = |name: &str, features| mvt::Layer { name: name.into(), extent: 4096, features };
        mvt::encode(&[
            layer("area", vec![polygon(mvt::GeomType::Polygon, &square)]),
            layer("road", vec![polygon(mvt::GeomType::LineString, &[[-80, edge], [2000, 100 + edge], [4176, 900]])]),
            layer("dot", points.iter().map(|&p| polygon(mvt::GeomType::Point, &[p])).collect()),
        ])
    };
    let (mut reused, mut loads) = (0, 0);
    for (maxzoom, ratio, start) in [(14, 1.0, 7.0), (14, 1.5, 8.0), (7, 2.0, 7.0), (14, 1.0, 9.0), (7, 1.25, 8.0)] {
        let style = serde_json::json!({
            "version": 8,
            "sources": {"s": {"type": "vector", "tiles": ["/{z}/{x}/{y}"], "maxzoom": maxzoom}},
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#b84f24", "background-opacity": 0.5}},
                {"id": "area", "type": "fill", "source": "s", "source-layer": "area",
                    "paint": {"fill-color": "green", "fill-opacity": 0.4}},
                {"id": "road", "type": "line", "source": "s", "source-layer": "road",
                    "paint": {"line-width": 7, "line-opacity": 0.6}},
                {"id": "dot", "type": "circle", "source": "s", "source-layer": "dot",
                    "paint": {"circle-radius": 11, "circle-color": "blue", "circle-opacity": 0.5, "circle-translate": [6, -4]}},
                {"id": "top", "type": "symbol", "source": "s", "source-layer": "dot", "layout": {"icon-image": "pin"}}
            ]
        })
        .to_string();
        let origin = View {
            center: [0.4, 0.3],
            zoom: 8.0,
            bearing: 0.0,
            width: 420,
            height: 300,
            pixel_ratio: ratio,
            margin: 0,
            tiled: false,
        };
        let make = || {
            let mut r = Renderer::new(&style, View { zoom: start, ..origin }).unwrap();
            r.enable_feature_queries();
            r.add_image("pin", &encode_png(&[255, 0, 0, 255].repeat(64), 8, 8).unwrap(), 1.0, false).unwrap();
            for Resource { url } in r.needs() {
                r.provide(&url, Some(&tile(3)));
            }
            r
        };
        let (mut r, mut reference) = (make(), make());
        if defer {
            r.defer_feature_hits();
        }
        let mut waiting: Vec<String> = Vec::new();
        let mut random = 7_u32;
        let mut next = |n: u32| {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (random >> 16) % n
        };
        let world = 512.0 * 256.0;
        for step in 0..60 {
            // Move right, then back up and to the left. Some frames only draw arrivals.
            let k = if step % 4 == 3 { step - 1 } else { step };
            let offset = if k < 35 { [k * 17, -k * 3] } else { [35 * 17 - (k - 35) * 29, -105 - (k - 35) * 11] };
            let start = Transform::new(origin.center, origin.zoom, 0., 420., 300., ratio);
            let center = [0, 1].map(|i| start.center[i] + offset[i] as f64 / ratio);
            let view =
                View { center: [center[0] / world * 360.0 - 180.0, tile::mercator_lat(center[1] / world)], ..origin };
            for renderer in [&mut r, &mut reference] {
                if step == 0 {
                    renderer.set_view(origin);
                } else {
                    renderer.set_pixel_pan(view, origin.center, offset);
                }
            }
            let mut i = 0;
            while i < waiting.len() {
                if next(5) != 0 {
                    i += 1;
                    continue;
                }
                let url = waiting.swap_remove(i);
                let data = (next(6) != 0).then(|| tile(url.bytes().map(i32::from).sum()));
                r.provide(&url, data.as_deref());
                reference.provide(&url, data.as_deref());
            }
            // Keep the reference's fade history, but force a full redraw.
            reference.kept = Default::default();
            let time = Some(step as f64 * 16.0);
            let loading = !r.needs().is_empty();
            for Resource { url } in r.needs() {
                if !waiting.contains(&url) {
                    waiting.push(url);
                }
            }
            assert_eq!(r.needs(), reference.needs());
            let (pixels, pending) = r.render_frame_ms(0, time, 180.0).unwrap();
            let (expected, fading) = reference.render_frame_ms(0, time, 180.0).unwrap();
            assert_eq!(pending, fading);
            assert!(pixels == expected, "maxzoom {maxzoom}, ratio {ratio}, step {step}");
            let query = r#"{"bounds":[0,0,420,300]}"#;
            let hits = |r: &mut Renderer| {
                let mut index = r.take_feature_index().unwrap();
                r.settle_hits();
                index.complete();
                index.query_json(query).unwrap()
            };
            assert_eq!(hits(&mut r), hits(&mut reference), "step {step}");
            loads += usize::from(loading);
            reused += usize::from(loading && r.probe.path.get() == frame_bench::FramePath::Pan);
        }
    }
    // Loading must not turn a drag into full redraws.
    assert!(reused * 3 > loads * 2, "{reused} of {loads}");
}

fn symbol_pan_view(x: f64, y: f64) -> View {
    View {
        center: [x * 360.0 / 262144.0, tile::mercator_lat(0.5 + y / 262144.0)],
        zoom: 8.0,
        bearing: 0.0,
        width: 128,
        height: 96,
        pixel_ratio: 2.0,
        margin: 0,
        tiled: false,
    }
}

fn symbol_pan_renderer() -> Renderer {
    let style = serde_json::json!({
        "version": 8,
        "sources": {"points": {"type": "geojson", "data": {
            "type": "FeatureCollection",
            "features": [
                {"type":"Feature","id":1,"properties":{},"geometry":{"type":"Point","coordinates":[0,0]}},
                {"type":"Feature","id":2,"properties":{},"geometry":{"type":"Point","coordinates":[0.18,0]}}
            ]
        }}},
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "#b84f24", "background-opacity": 0.5}},
            {"id": "dot", "type": "circle", "source": "points", "paint": {"circle-radius": 9,
                "circle-color":["case",["boolean",["feature-state","hover"],false],"lime","blue"]}},
            {"id": "top", "type":"symbol", "source":"points", "layout": {"icon-image":"pin"}}
        ]
    })
    .to_string();
    let mut r = Renderer::new(&style, symbol_pan_view(0.0, 0.0)).unwrap();
    let png = encode_png(&[255, 0, 0, 255].repeat(64), 8, 8).unwrap();
    r.add_image("pin", &png, 1.0, false).unwrap();
    r
}

#[test]
fn interrupting_a_frame_keeps_displayed_hits_and_fade_history() {
    let make = || {
        let mut r = symbol_pan_renderer();
        r.enable_feature_queries();
        r.render_frame_ms(0, Some(0.), 180.).unwrap();
        r
    };
    let req = r#"{"bounds":[0,0,128,96]}"#;
    let mut reference = make();
    let first = reference.take_feature_index().unwrap().query_json(req).unwrap();
    let next = symbol_pan_view(-32., 0.);
    reference.set_view(next);
    let expected = reference.render_frame_ms(0, Some(64.), 180.).unwrap();
    let hits = reference.take_feature_index().unwrap().query_json(req).unwrap();
    // Try every checkpoint, including the final one after the layer pass.
    for stop in 1..=32 {
        let mut r = make();
        r.set_view(symbol_pan_view(100., 0.));
        let polls = std::cell::Cell::new(0);
        let interrupt = || {
            polls.set(polls.get() + 1);
            polls.get() == stop
        };
        if r.render_frame_ms_until(0, Some(32.), 180., Some(&interrupt)).unwrap().is_some() {
            assert!(polls.get() > 4);
            return;
        }
        assert_eq!(r.take_feature_index().unwrap().query_json(req).unwrap(), first);
        r.set_view(next);
        assert!(r.render_frame_ms(0, Some(64.), 180.).unwrap() == expected, "checkpoint {stop}");
        assert_eq!(r.take_feature_index().unwrap().query_json(req).unwrap(), hits);
    }
    panic!("no completed frame");
}

#[test]
fn progressive_pan_keeps_only_pixels_below_symbols() {
    let view = symbol_pan_view;
    let make = symbol_pan_renderer;
    let mut r = make();
    let mut reference = make();
    let mut reused = 0;
    for (i, (x, y)) in [(0., 0.), (2., 0.), (12., 0.), (24., 4.), (3., 0.), (0., 0.)].into_iter().enumerate() {
        let v = view(x, y);
        r.set_view(v);
        reference.set_view(v);
        // Keep the reference's fade history, but force a full redraw.
        reference.kept = Default::default();
        if r.kept.pan().is_some_and(|b| !b.pixels.is_empty()) {
            reused += 1;
        }
        let time = Some(i as f64 * 16.);
        let (pixels, pending) = r.render_frame_ms(0, time, 180.).unwrap();
        let (expected, fading) = reference.render_frame_ms(0, time, 180.).unwrap();
        assert_eq!(pending, fading);
        assert!(pixels == expected, "pan step {i}");
        assert!(pixels.as_chunks::<4>().0.contains(&[255, 0, 0, 255]));
        if i > 0 {
            let base = r.kept.pan().unwrap();
            assert!(base.pixels.contains(&[0, 0, 255, 255]));
            assert!(!base.pixels.contains(&[255, 0, 0, 255]));
            assert!(r.kept.retained().is_none());
        }
    }
    // Inverse Mercator may not round-trip the two vertical shifts exactly.
    assert!(reused >= 2);

    // A small residual is enough to change the rounding of circle edges.
    r.set_view(view(1.000001, 0.));
    assert!(r.kept.pan().unwrap().pixels.is_empty());
    r.render_frame_ms(0, Some(100.), 180.).unwrap();

    // An intermediate camera that was never drawn cannot be the next baseline.
    r.set_view(view(5., 0.));
    r.set_view(view(7., 0.));
    assert!(r.kept.pan().unwrap().pixels.is_empty());
    r.render_frame_ms(0, Some(120.), 180.).unwrap();
    r.set_view(view(9., 0.));
    r.set_feature_states_json(Some(r#"[{"source":"points","id":1,"state":{"hover":true}}]"#)).unwrap();
    assert!(r.kept.pan().is_none());
    let (pixels, _) = r.render_frame_ms(0, Some(140.), 180.).unwrap();
    assert!(pixels.as_chunks::<4>().0.contains(&[0, 255, 0, 255]));

    // At x=128 the west tile leaves the viewport. Its circles may have
    // reached into the overlap, so a strip repaint would leave stale pixels.
    let mut r = make();
    for (i, x) in [124., 126., 129., 125.].into_iter().enumerate() {
        r.set_view(view(x, 0.));
        if i >= 2 {
            assert!(r.kept.pan().unwrap().pixels.is_empty());
        }
        r.render_frame_ms(0, Some(i as f64 * 16.), 180.).unwrap();
    }

    let mut r = make();
    r.enable_feature_queries();
    r.render_frame_ms(0, Some(0.), 180.).unwrap();
    r.set_view(view(2., 0.));
    assert!(r.kept.pan().is_none());
}

#[test]
fn the_next_pixel_pan_goes_on_from_the_resting_background() {
    for queryable in [false, true] {
        check_resting_drag(queryable);
    }
}

fn check_resting_drag(queryable: bool) {
    let origin = symbol_pan_view(0., 0.).center;
    let pan = |r: &mut Renderer, x: i32| r.set_pixel_pan(symbol_pan_view(x as f64 + 0.3, 0.), origin, [x, 0]);
    let rest = |r: &mut Renderer, x: f64| r.set_view(symbol_pan_view(x, 0.));
    type Move<'a> = &'a dyn Fn(&mut Renderer);
    // What happens between two drags, and whether the second one can use the background.
    let cases: [(&str, &[Move], i32, bool); 8] = [
        ("rest", &[&|r| rest(r, 4.3)], 6, true),
        ("same place", &[&|r| rest(r, 4.3)], 4, true),
        ("a last move", &[&|r| rest(r, 24.3), &|r| rest(r, 25.6)], 27, true),
        ("a jump", &[&|r| rest(r, 4.3), &|r| rest(r, 140.)], 142, false),
        ("too far", &[&|r| rest(r, 4.3)], 150, false),
        (
            "another zoom",
            &[&|r| r.set_view(View { zoom: 7.5, ..symbol_pan_view(4.3, 0.) }), &|r| rest(r, 4.3)],
            6,
            false,
        ),
        (
            "an edit",
            &[&|r| rest(r, 4.3), &|r| r.set_paint_property("dot", "circle-radius", serde_json::json!(5)).unwrap()],
            6,
            false,
        ),
        (
            "another grid",
            &[&|r| rest(r, 4.3), &|r| {
                r.set_pixel_pan(symbol_pan_view(6., 0.), symbol_pan_view(4.3, 0.).center, [2, 0])
            }],
            6,
            false,
        ),
    ];
    for (name, between, end, reused) in cases {
        let mut pair = [symbol_pan_renderer(), symbol_pan_renderer()];
        if queryable {
            for r in &mut pair {
                r.enable_feature_queries();
            }
            pair[0].defer_feature_hits();
        }
        let mut time = 0.;
        let mut step = |change: Move| {
            pair.iter_mut().for_each(&change);
            pair[1].invalidate_frame();
            time += 16.;
            let [kept, full] = pair.each_mut().map(|r| r.render_frame_ms(0, Some(time), 180.).unwrap());
            assert!(kept == full, "{name} at {time}");
            if queryable {
                let [kept, full] = pair.each_mut().map(|r| {
                    let mut index = r.take_feature_index().unwrap();
                    r.settle_hits();
                    index.complete();
                    index
                });
                for req in [r#"{"bounds":[0,0,128,96]}"#, r#"{"bounds":[56,48,56,48]}"#] {
                    assert_eq!(kept.query_json(req).unwrap(), full.query_json(req).unwrap(), "{name} at {time}");
                }
            }
            pair[0].probe.path.get()
        };
        let steps: &[i32] = if queryable { &[0, 1, 2, 3, 4] } else { &[0, 2, 4] };
        for &x in steps {
            step(&|r| pan(r, x));
        }
        for change in between {
            assert_ne!(step(change), FramePath::Pan, "{name}");
        }
        assert_eq!(step(&|r| pan(r, end)) == FramePath::Pan, reused, "{name}");
    }
}

#[test]
fn pixel_pans_across_feature_edits_match_full_redraws() {
    for queryable in [false, true] {
        let mut r = symbol_pan_renderer();
        let mut reference = symbol_pan_renderer();
        if queryable {
            r.enable_feature_queries();
            reference.enable_feature_queries();
        }
        let origin = symbol_pan_view(0., 0.).center;
        // Both hover changes cancel a pending shift. Each subsequent move
        // must seed a fresh background before the next one can scroll it.
        for (step, x) in [0, 4, 8, 12, 16, 20, 16, 12, 8, 4, 0, 0, 0, 0, 4].into_iter().enumerate() {
            for renderer in [&mut r, &mut reference] {
                if step < 11 {
                    renderer.set_pixel_pan(symbol_pan_view(x as f64, 0.), origin, [x, 0]);
                } else {
                    renderer.set_view(symbol_pan_view(x as f64, 0.));
                }
                match step {
                    3 | 12 => renderer
                        .set_feature_states_json(Some(r#"[{"source":"points","id":1,"state":{"hover":true}}]"#))
                        .unwrap(),
                    7 | 13 => renderer.set_feature_states_json(None).unwrap(),
                    _ => (),
                }
            }
            reference.invalidate_frame();
            let time = Some(step as f64 * 16.);
            let (pixels, pending) = r.render_frame_ms(0, time, 180.).unwrap();
            let (full, fading) = reference.render_frame_ms(0, time, 180.).unwrap();
            assert!(pixels == full, "step {step}, queryable {queryable}");
            assert_eq!(pending, fading);
            assert_eq!(reference.probe.path.get(), FramePath::Clear);
            let path = match step {
                2 | 5 | 6 | 9 | 10 => FramePath::Pan,
                12 | 13 => FramePath::Repaint,
                _ => FramePath::Clear,
            };
            assert_eq!(r.probe.path.get(), path, "step {step}, queryable {queryable}");
            // Step 11 ends the drag and keeps its background until the next edit.
            let background = matches!(step, 1 | 2 | 4..=6 | 8..=11);
            assert_eq!(r.kept.pan().is_some(), background, "step {step}");
            assert_eq!(r.kept.retained().is_some(), step >= 3 && (!background || step == 11), "step {step}");
            if queryable {
                let req = r#"{"bounds":[0,0,128,96]}"#;
                assert_eq!(
                    r.take_feature_index().unwrap().query_json(req).unwrap(),
                    reference.take_feature_index().unwrap().query_json(req).unwrap(),
                    "step {step}"
                );
            }
        }
    }
}

#[test]
fn queryable_pixel_pan_rebuilds_hits_across_tile_boundaries() {
    let view = symbol_pan_view;
    let make = symbol_pan_renderer;
    // Direct pans also index the overlap. An older displayed frame keeps
    // its own hits while the new view crosses a tile boundary and returns.
    let mut reference = make();
    reference.enable_feature_queries();
    let mut r = make();
    r.enable_feature_queries();
    let origin = view(0., 0.).center;
    let mut first = None;
    let mut reused = 0;
    let at_center = r#"{"bounds":[64,48,64,48]}"#;
    // A fade tick can repeat the last sample between pointer moves.
    for (i, x) in [0, 4, 12, 12, 16, 48, 90, 124, 132, 138, 124, 72, 19, 0].into_iter().enumerate() {
        let v = view(x as f64, 0.);
        for renderer in [&mut r, &mut reference] {
            renderer.set_pixel_pan(v, origin, [x, 0]);
        }
        reference.kept = Default::default();
        reused += usize::from(r.kept.pan().is_some_and(|b| !b.pixels.is_empty()));
        let time = Some(i as f64 * 16.);
        let (actual, pending) = r.render_frame_ms(0, time, 180.).unwrap();
        let (expected, fading) = reference.render_frame_ms(0, time, 180.).unwrap();
        assert!(actual == expected, "pixels at {x}");
        assert_eq!(pending, fading);
        if (2..=4).contains(&i) {
            assert_eq!(r.probe.path.get(), FramePath::Pan, "step {i}");
        }
        assert!(r.kept.retained().is_none());
        let hits = r.take_feature_index().unwrap();
        let full = reference.take_feature_index().unwrap();
        for req in [at_center, r#"{"bounds":[0,0,128,96]}"#, r#"{"bounds":[0,0,8,96]}"#] {
            assert_eq!(hits.query_json(req).unwrap(), full.query_json(req).unwrap(), "step {i}, {req}");
        }
        if i == 0 {
            let saved = hits.query_json(at_center).unwrap();
            first = Some((hits, saved));
        } else if let Some((previous, saved)) = &first {
            assert_eq!(&previous.query_json(at_center).unwrap(), saved);
        }
    }
    assert!(reused >= 6);
}

#[test]
fn pixel_pan_replaces_parent_slices_across_preview_boundaries() {
    let initial = View { zoom: 0., ..symbol_pan_view(0., 0.) };
    let make = || {
        let style = r#"{"version":8,"sources":{"v":{"type":"vector","tiles":["/v/{z}/{x}/{y}"]}},
            "layers":[{"id":"dots","type":"circle","source":"v","source-layer":"points","paint":{"circle-radius":9}},
                      {"id":"label","type":"symbol","source":"v","source-layer":"points","layout":{"icon-image":"pin"}}]}"#;
        let bytes = mvt::encode(&[mvt::Layer {
            name: "points".into(),
            extent: 4096,
            features: vec![mvt::Feature {
                id: Some(mvt::FeatureId::Mvt(1)),
                ty: mvt::GeomType::Point,
                properties: Default::default(),
                geometry: mvt::Geometry::from_paths(vec![vec![[1984, 2040]]]),
            }],
        }]);
        let mut r = Renderer::new(style, initial).unwrap();
        r.enable_feature_queries();
        assert_eq!(r.needs()[0].url, "/v/0/0/0");
        r.provide("/v/0/0/0", Some(&bytes));
        r
    };
    let mut r = make();
    let mut full = make();
    // Reuse the z0 parent, cross the z2 boundary, then replace a slice
    // with an empty tile while the other requests are still pending.
    for (i, x) in [-146, -144, -140, -140, -124, -120, -116, -112, -108].into_iter().enumerate() {
        let view = View { zoom: 2., center: [x as f64 * 360. / 4096., 0.], ..initial };
        for renderer in [&mut r, &mut full] {
            if i == 6 {
                renderer.provide("/v/2/1/1", None);
            }
            renderer.set_pixel_pan(view, initial.center, [x, 0]);
        }
        full.kept = Default::default();
        let time = Some(i as f64 * 16.);
        let (pixels, pending) = r.render_frame_ms(0, time, 180.).unwrap();
        let (expected, fading) = full.render_frame_ms(0, time, 180.).unwrap();
        assert!(pixels == expected, "pixels at step {i}");
        assert_eq!(pending, fading);
        // Even the crossing at step 4 can reuse the overlapping pixels.
        // The arriving tile at step 6 may exceed the partial repaint budget.
        if i >= 2 && i != 6 {
            assert_eq!(r.probe.path.get(), FramePath::Pan, "step {i}");
        }
        let req = r#"{"bounds":[0,0,128,96]}"#;
        let hits = r.take_feature_index().unwrap().query_json(req).unwrap();
        assert_eq!(hits, full.take_feature_index().unwrap().query_json(req).unwrap());
        assert_eq!(hits == "[]", i >= 6, "step {i}");
    }
}

/// Liberty and Bright draw road arrows below bridges and buildings, but only from z16.
#[test]
fn pixel_pan_ignores_hidden_symbols_once_they_faded_out() {
    let style = serde_json::json!({
        "version": 8,
        "sources": {"points": {"type": "geojson", "data": {"type": "Point", "coordinates": [0, 0]}}},
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "white"}},
            {"id": "arrow", "type": "symbol", "source": "points", "minzoom": 8.5,
                "layout": {"icon-image": "pin", "icon-allow-overlap": true}},
            {"id": "dot", "type": "circle", "source": "points", "paint": {"circle-radius": 3, "circle-color": "blue"}},
            {"id": "top", "type": "symbol", "source": "points",
                "layout": {"icon-image": "pin", "icon-offset": [0, 16], "icon-allow-overlap": true}}
        ]
    })
    .to_string();
    let make = || {
        let mut r = Renderer::new(&style, View { zoom: 9.0, ..symbol_pan_view(0., 0.) }).unwrap();
        r.add_image("pin", &encode_png(&[255, 0, 0, 255].repeat(64), 8, 8).unwrap(), 1.0, false).unwrap();
        r
    };
    let (mut r, mut reference) = (make(), make());
    let origin = symbol_pan_view(0., 0.);
    let mut reused = Vec::new();
    for i in 0..12 {
        let time = Some(i as f64 * 40.);
        for r in [&mut r, &mut reference] {
            if i == 0 {
                r.set_view(View { zoom: 9.0, ..origin });
            } else {
                r.set_pixel_pan(symbol_pan_view(i as f64, 0.), origin.center, [2 * i, 0]);
            }
        }
        // Keep the reference's fade history, but force a full redraw.
        reference.kept = Default::default();
        reused.push(r.kept.pan().is_some_and(|b| !b.pixels.is_empty()));
        let (pixels, pending) = r.render_frame_ms(0, time, 180.).unwrap();
        let (expected, fading) = reference.render_frame_ms(0, time, 180.).unwrap();
        assert_eq!(pending, fading);
        assert!(pixels == expected, "pan step {i}");
    }
    // The arrow fades out for 180 ms below the dot, then only the top icon remains.
    assert!(!reused[..6].contains(&true), "{reused:?}");
    assert!(reused[8..].iter().all(|&r| r), "{reused:?}");
}

#[test]
fn progressive_pan_reuses_pixels_with_empty_fade_histories() {
    let view = |x: f64| View {
        center: [x * 360.0 / (512.0 * 256.0 * 2.0), 0.0],
        zoom: 8.0,
        bearing: 0.0,
        width: 128,
        height: 96,
        pixel_ratio: 2.0,
        margin: 0,
        tiled: false,
    };
    let mut style = serde_json::json!({
        "version": 8,
        "sources": {"points": {"type": "geojson", "data": {"type": "Point", "coordinates": [0.0, 0.0]}}},
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "white"}},
            {"id": "dot", "type": "circle", "source": "points", "paint": {"circle-color": "blue"}}
        ]
    });
    for duration in [0.0, 180.0] {
        let json = style.to_string();
        let mut r = Renderer::new(&json, view(0.0)).unwrap();
        for (i, x) in [0.0, 1.0, 3.0, -2.0, -2.25].into_iter().enumerate() {
            r.set_view(view(x));
            let reuse = r.kept.retained().is_some_and(|frame| frame.dirty.is_some());
            assert_eq!(reuse, matches!(i, 2 | 3), "step {i}, duration {duration}");
            let (pixels, pending) = r.render_frame_ms(0, Some(i as f64 * 16.0), duration).unwrap();
            assert!(!pending);
            assert_eq!(pixels, Renderer::new(&json, view(x)).unwrap().render().unwrap());
        }
    }

    // An empty fade history does not make antialiased edges translation invariant.
    style["layers"].as_array_mut().unwrap().push(serde_json::Value::Null);
    for ty in ["fill", "line"] {
        style["layers"][2] = serde_json::json!({"id": "edge", "type": ty, "source": "points"});
        let mut r = Renderer::new(&style.to_string(), view(0.0)).unwrap();
        r.render_frame_ms(0, Some(0.0), 180.0).unwrap();
        r.set_view(view(1.0));
        assert!(!r.retained_policy.retain_for_view);
    }
}

#[test]
fn scroll_blit_integer_pans_match_fresh_renders() {
    let mut pts = Vec::new();
    let mut polys = Vec::new();
    let mut lines = Vec::new();
    for i in 0..400 {
        let lng = 0.001 + (i % 20) as f64 * 0.00045;
        let lat = 51.499 + (i / 20) as f64 * 0.00035;
        pts.push(serde_json::json!({"type":"Feature","id":i+1,"properties":{},"geometry":{"type":"Point","coordinates":[lng,lat]}}));
        let d = 0.00018;
        polys.push(serde_json::json!({"type":"Feature","id":i+1,"properties":{},"geometry":{"type":"Polygon","coordinates":[[[lng,lat],[lng+d,lat],[lng+d,lat+d],[lng,lat+d],[lng,lat]]]}}));
        lines.push(serde_json::json!({"type":"Feature","id":i+1,"properties":{},"geometry":{"type":"LineString","coordinates":[[lng,lat],[lng+d,lat+d]]}}));
    }
    let style = serde_json::json!({
        "version": 8,
        "sources": {
            "pts": {"type": "geojson", "data": {"type": "FeatureCollection", "features": pts}},
            "polys": {"type": "geojson", "data": {"type": "FeatureCollection", "features": polys}},
            "lines": {"type": "geojson", "data": {"type": "FeatureCollection", "features": lines}}
        },
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "#ffffff"}},
            {"id": "poly-l", "type": "fill", "source": "polys", "paint": {"fill-color": "#68d391", "fill-opacity": 0.6}},
            {"id": "line-l", "type": "line", "source": "lines", "paint": {"line-color": "#ed8936", "line-width": 2.0}},
            {"id": "pt-l", "type": "circle", "source": "pts", "paint": {"circle-radius": 3.5, "circle-color": "#3182ce", "circle-opacity": 0.65}}
        ]
    })
    .to_string();

    let pan_by = |base: View, dx_px: f64, dy_px: f64| -> View {
        let t = Transform::new(
            base.center,
            base.zoom,
            base.bearing,
            base.width as f64,
            base.height as f64,
            base.pixel_ratio,
        );
        let (sin, cos) = (-t.bearing_rad).sin_cos();
        let dcx = (-dx_px / base.pixel_ratio) * cos - (-dy_px / base.pixel_ratio) * sin;
        let dcy = (-dx_px / base.pixel_ratio) * sin + (-dy_px / base.pixel_ratio) * cos;
        let cx = (t.center[0] + dcx) / t.world_size;
        let cy = (t.center[1] + dcy) / t.world_size;
        let lng = cx * 360.0 - 180.0;
        let lat = tile::mercator_lat(cy);
        View { center: [lng, lat], ..base }
    };

    let full_req = r#"{"bounds":[0,0,256,256]}"#;
    for (bearing, queryable) in [(0.0, false), (0.0, true), (20.0, false)] {
        let v0 = View {
            center: [0.0055, 51.503],
            zoom: 14.0,
            bearing,
            width: 256,
            height: 256,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(&style, v0).unwrap();
        if queryable {
            r.enable_feature_queries();
        }
        // Frame 0: cold render does NOT retain RetainedFrame.
        let _ = r.render().unwrap();
        assert!(r.kept.retained().is_none());
        // A pan with no reusable pixels must not enable retention.
        r.set_view(pan_by(v0, -256.0, 0.0));
        r.render().unwrap();
        assert!(r.kept.retained().is_none());
        r.set_view(v0);
        r.render().unwrap();
        assert!(r.kept.retained().is_none());
        // First small pan enables retention.
        let mut cur = pan_by(v0, -8.0, 0.0);
        r.set_view(cur);
        let _ = r.render().unwrap();
        assert!(r.kept.retained().is_some());

        // Subsequent integer pans (east, west, south, north, diagonal) must hit scroll blitting
        // and match a fresh render within at most 1/255 ULP rounding (0 diff on circles).
        for (dx, dy) in [(-8.0, 0.0), (12.0, 0.0), (0.0, -6.0), (0.0, 10.0), (-8.0, 6.0)] {
            cur = pan_by(cur, dx, dy);
            r.set_view(cur);
            assert!(
                r.kept.retained().and_then(|rf| rf.dirty.as_ref()).is_some(),
                "bearing={bearing} q={queryable} pan ({dx},{dy}) should use scroll blit"
            );
            let px = r.render().unwrap();
            let idx = r.take_feature_index();
            let mut fresh = Renderer::new(&style, cur).unwrap();
            if queryable {
                fresh.enable_feature_queries();
            }
            let fpx = fresh.render().unwrap();
            let max_ch_diff = px.iter().zip(&fpx).map(|(&a, &b)| a.abs_diff(b)).max().unwrap_or(0);
            let diff_px =
                px.as_chunks::<4>().0.iter().zip(fpx.as_chunks::<4>().0.iter()).filter(|(a, b)| a != b).count();
            assert!(
                max_ch_diff <= 1 && diff_px <= 2,
                "bearing={bearing} q={queryable} pan ({dx},{dy}) mismatch: max_ch_diff={max_ch_diff}, diff_px={diff_px}"
            );
            if queryable {
                let got = idx.unwrap();
                let exp = fresh.take_feature_index().unwrap();
                assert_eq!(got.query_json(full_req).unwrap(), exp.query_json(full_req).unwrap());
            }
        }
        // Fractional pan (+8.5px) must NOT scroll blit (no blur) and matches fresh byte-for-byte.
        cur = pan_by(cur, -8.5, 0.0);
        r.set_view(cur);
        assert!(r.kept.retained().is_none(), "fractional pan must drop retained frame");
        let px = r.render().unwrap();
        assert_eq!(px, Renderer::new(&style, cur).unwrap().render().unwrap());
        assert!(r.kept.retained().is_none(), "fractional pan must not re-arm retention");

        // At half overlap we still retain. One more pixel on either axis disqualifies the next pan.
        for (dx, dy, retain) in [(128.0, 0.0, true), (128.0, 1.0, false), (0.0, 1.0, true), (0.0, 256.0, false)] {
            cur = pan_by(cur, dx, dy);
            r.set_view(cur);
            r.render().unwrap();
            assert_eq!(r.kept.retained().is_some(), retain, "pan ({dx},{dy})");
        }
    }
}

/// Three separate shapes and a layer of many points over a background.
fn recolor_style(duration: f64) -> serde_json::Value {
    let feature = |id: usize, kind: &str, coordinates: serde_json::Value| serde_json::json!({"type": "Feature", "id": id, "properties": {"r": 2 + id % 5}, "geometry": {"type": kind, "coordinates": coordinates}});
    let source = |features: Vec<serde_json::Value>| serde_json::json!({"type": "geojson", "data": {"type": "FeatureCollection", "features": features}});
    let at = |x: f64, y: f64| [x * 0.001, 51.5 + y * 0.0006];
    let square = |x: f64, y: f64| {
        serde_json::json!([[at(x, y), at(x + 0.6, y), at(x + 0.6, y + 0.6), at(x, y + 0.6), at(x, y)]])
    };
    serde_json::json!({
        "version": 8,
        "transition": {"duration": duration, "delay": 0},
        "sources": {
            "area": source(vec![feature(1, "Polygon", square(-2.0, 1.0)), feature(2, "Polygon", square(1.2, -1.8))]),
            "road": source(vec![feature(1, "LineString", serde_json::json!([at(-1.0, -1.0), at(0.0, 0.2), at(0.3, -1.0)]))]),
            "dots": source((0..5).map(|i| feature(i, "Point", serde_json::json!(at(i as f64 * 0.3, 1.6)))).collect()),
            "many": source((0..100).map(|i| feature(i, "Point", serde_json::json!(at((i % 10) as f64 * 0.5 - 2.2, (i / 10) as f64 * 0.5 - 2.2)))).collect()),
        },
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "#eef"}},
            {"id": "many", "type": "circle", "source": "many", "paint": {"circle-radius": 2, "circle-color": "#99f"}},
            {"id": "area", "type": "fill", "source": "area", "paint": {"fill-color": "#0a0"}},
            {"id": "road", "type": "line", "source": "road", "paint": {"line-color": "#a50", "line-width": 4}},
            {"id": "dots", "type": "circle", "source": "dots", "paint": {
                "circle-color": "#a0a", "circle-radius": ["get", "r"], "circle-stroke-width": 1, "circle-stroke-color": "#fff",
                "circle-opacity": ["case", ["boolean", ["feature-state", "on"], false], 0.4, 1]}},
        ]
    })
}

fn recolor_view() -> View {
    View {
        center: [0.0, 51.5],
        zoom: 14.9,
        bearing: 0.0,
        width: 160,
        height: 160,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    }
}

fn dirty_share(r: &Renderer) -> Option<f64> {
    let rects = r.kept.retained()?.dirty.as_ref()?;
    Some(rects.iter().map(|r| (r[2] - r[0]) * (r[3] - r[1])).sum::<usize>() as f64 / (160.0 * 160.0))
}

#[test]
fn partial_redraw_restores_the_same_background_as_a_full_draw() {
    for color in ["#345678", "rgba(12,34,56,0.5)"] {
        let mut style = recolor_style(0.);
        style["layers"][0]["paint"]["background-color"] = serde_json::json!(color);
        let mut r = Renderer::new(&style.to_string(), recolor_view()).unwrap();
        r.set_paint_property("area", "fill-color", "red").unwrap();
        r.render().unwrap();
        r.set_paint_property("area", "fill-opacity", 0.).unwrap();
        let partial = r.render_output(0).unwrap();
        assert_eq!(r.probe.path.get(), FramePath::Repaint);
        assert!(matches!(&partial, FrameOutput::Retained(_, Some(update)) if !update.rects.is_empty()));
        r.invalidate_frame();
        assert!(partial.as_bytes() == r.render().unwrap(), "{color}");
    }
}

#[test]
fn repaint_after_reordering_matches_full_draw_and_picking() {
    let mut style = recolor_style(0.);
    // A second background must blend at its position in the layer stack.
    style["layers"].as_array_mut().unwrap().insert(
        2,
        serde_json::json!({
            "id": "wash", "type": "background",
            "paint": {"background-color": "#123456", "background-opacity": 0.25}
        }),
    );
    let mut r = Renderer::new(&style.to_string(), recolor_view()).unwrap();
    r.enable_feature_queries();
    r.render().unwrap();
    for edit in [LayerEdit::move_layer("dots", Some("wash")), LayerEdit::remove_layer("many")] {
        r.apply_layer_edits([edit]).unwrap();
        r.set_paint_property("dots", "circle-color", "#111").unwrap();
        let before = r.render().unwrap();

        r.set_paint_property("dots", "circle-color", "#f00").unwrap();
        let partial = r.render_output(0).unwrap();
        assert_eq!(r.probe.path.get(), FramePath::Repaint);
        assert!(partial.as_bytes() != before);
        let bounds = r#"{"bounds":[0,0,160,160]}"#;
        let hits = r.take_feature_index().unwrap().query_json(bounds).unwrap();

        r.invalidate_frame();
        assert!(partial.as_bytes() == r.render().unwrap());
        let fresh = r.take_feature_index().unwrap().query_json(bounds).unwrap();
        assert!(fresh.contains("dots") && fresh.contains("area"));
        assert!(hits == fresh, "repaint must preserve all hits in style order");
    }
}

#[test]
fn recoloring_a_small_layer_repaints_only_its_shapes() {
    let mut r = Renderer::new(&recolor_style(0.0).to_string(), recolor_view()).unwrap();
    r.render().unwrap();
    r.set_paint_property("area", "fill-color", "#111").unwrap();
    assert!(r.kept.retained().is_none(), "the first edit draws the whole frame");
    r.render().unwrap();
    for (layer, property, value) in [
        ("area", "fill-color", serde_json::json!("#f00")),
        ("area", "fill-opacity", serde_json::json!(0)),
        ("area", "fill-opacity", serde_json::json!(0.5)),
        ("road", "line-color", serde_json::json!("#00f")),
        ("dots", "circle-stroke-color", serde_json::json!("#000")),
    ] {
        r.set_paint_property(layer, property, value).unwrap();
        let share = dirty_share(&r).unwrap_or_else(|| panic!("{layer} {property} redraws the frame"));
        assert!(share > 0.0 && share < 0.2, "{layer} {property}: {share}");
        let pixels = r.render().unwrap();
        r.invalidate_frame();
        assert!(pixels == r.render().unwrap(), "{layer} {property}");
    }
    // These cover the view, or can move the painted edge.
    for (layer, property, value) in [
        ("bg", "background-color", serde_json::json!("#fff")),
        ("many", "circle-color", serde_json::json!("#000")),
        ("road", "line-width", serde_json::json!(9)),
    ] {
        r.set_paint_property(layer, property, value).unwrap();
        assert!(r.kept.retained().is_none(), "{layer} {property}");
        r.render().unwrap();
    }
}

#[test]
fn color_transitions_repaint_in_place_until_they_end() {
    let mut r = Renderer::new(&recolor_style(300.0).to_string(), recolor_view()).unwrap();
    r.render_frame_ms(0, Some(0.0), 0.0).unwrap();
    for (layer, property, in_place) in [("area", "fill-color", true), ("many", "circle-color", false)] {
        r.set_paint_property(layer, property, "#000").unwrap();
        let start = if in_place { 1000.0 } else { 2000.0 };
        let mut previous = Vec::new();
        for step in 0..=4 {
            let (pixels, pending) = r.render_frame_ms(0, Some(start + step as f64 * 100.0), 0.0).unwrap();
            assert_eq!(pending, step < 3, "{layer} {step}");
            // A layer across the whole view gives up after its first step.
            assert_eq!(r.kept.retained().is_some(), in_place || step == 0 || step >= 3, "{layer} {step}");
            assert_eq!(pixels == previous, step == 4, "{layer} {step}");
            previous = pixels;
        }
    }
}

/// Every frame must equal one that never reuses pixels, including what queries find.
#[test]
fn recolored_frames_match_full_redraws() {
    let colors = ["#f00", "#0f08", "#00f", "#0000", "#fff"];
    let mut in_place = 0;
    for seed in 0..24u64 {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut random = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as usize
        };
        let style = recolor_style([0.0, 300.0][random(2)]).to_string();
        let mut view = View { bearing: [0.0, 31.0][random(2)], pixel_ratio: [1.0, 1.5][random(2)], ..recolor_view() };
        let mut pair = [(); 2].map(|()| Renderer::new(&style, view).unwrap());
        if random(2) == 0 {
            pair.iter_mut().for_each(Renderer::enable_feature_queries);
        }
        let mut now = 0.0;
        for step in 0..60 {
            let color = serde_json::json!(colors[random(colors.len())]);
            let number = serde_json::json!([0.0, 0.3, 1.0][random(3)]);
            let (kind, lng) = (random(16), random(9) as f64 * 0.0005 - 0.002);
            for r in &mut pair {
                match kind {
                    0 | 1 => r.set_paint_property("area", "fill-color", color.clone()),
                    2 => r.set_paint_property("area", "fill-opacity", number.clone()),
                    3 | 4 => r.set_paint_property("road", "line-color", color.clone()),
                    5 => r.set_paint_property("road", "line-opacity", number.clone()),
                    6 => r.set_paint_property("dots", "circle-color", color.clone()),
                    7 => r.set_paint_property("dots", "circle-stroke-opacity", number.clone()),
                    8 => r.set_paint_property("many", "circle-color", color.clone()),
                    9 => r.set_paint_property("road", "line-width", 2.0 + lng.abs() * 4000.0),
                    10 => r.set_paint_property("area", "fill-outline-color", color.clone()),
                    11 => r.set_layout_property("dots", "visibility", if lng > 0.0 { "none" } else { "visible" }),
                    12 => r.update_geojson(
                        "dots",
                        &[serde_json::json!({"type": "Feature", "id": 1, "properties": {"r": 6}, "geometry": {"type": "Point", "coordinates": [lng, 51.5]}})],
                        &[],
                    ),
                    13 => r.set_feature_states_json(Some(
                        &serde_json::json!([{"source": "dots", "id": 2, "state": {"on": lng > 0.0}}]).to_string(),
                    )),
                    _ => Ok(()),
                }
                .unwrap();
            }
            if kind == 14 {
                view.center[0] = lng;
                pair.iter_mut().for_each(|r| r.set_view(view));
            }
            now += [0.0, 40.0, 90.0, 400.0][random(4)];
            let clock = (random(12) != 0).then_some(now);
            let [r, full] = &mut pair;
            full.invalidate_frame();
            let changed = !r.paint_transitions.is_empty() || dirty_share(r).is_some();
            let held = r.kept.retained().is_some();
            let actual = r.render_frame_ms(0, clock, 0.0).unwrap();
            let expected = full.render_frame_ms(0, clock, 0.0).unwrap();
            in_place += usize::from(held && changed && r.kept.retained().is_some());
            assert!(actual == expected, "seed {seed} step {step} kind {kind} clock {clock:?}");
            if let (Some(a), Some(b)) = (r.take_feature_index(), full.take_feature_index()) {
                let request = serde_json::json!({"bounds": [0, 0, 160, 160]}).to_string();
                assert_eq!(a.query_json(&request).unwrap(), b.query_json(&request).unwrap(), "seed {seed} step {step}");
            }
        }
    }
    assert!(in_place > 300, "{in_place} frames reused pixels");
}

/// A color can change without an interactive edit. Pans during its transition must not
/// carry an earlier color along below the symbols.
#[test]
fn pans_during_a_color_transition_match_full_redraws() {
    let style = |color: serde_json::Value| {
        serde_json::json!({
            "version": 8,
            "transition": {"duration": 300, "delay": 0},
            "state": {"color": {"default": "#f00"}},
            "sources": {"area": {"type": "geojson", "data": {"type": "Polygon",
                "coordinates": [[[-0.16, 0.07], [0.18, 0.04], [0.13, -0.05], [-0.16, 0.07]]]}}},
            "layers": [
                {"id": "fill", "type": "fill", "source": "area", "paint": {"fill-color": color}},
                {"id": "pin", "type": "symbol", "source": "area", "layout": {"icon-image": "pin"}}
            ]
        })
        .to_string()
    };
    let initial = View {
        center: [0., 0.],
        zoom: 8.,
        bearing: 0.,
        width: 128,
        height: 96,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    };
    for replace_style in [false, true] {
        let first =
            if replace_style { serde_json::json!("#f00") } else { serde_json::json!(["global-state", "color"]) };
        let make = || {
            let mut r = Renderer::new(&style(first.clone()), initial).unwrap();
            let png = encode_png(&[0, 255, 0, 255].repeat(16), 4, 4).unwrap();
            r.add_image("pin", &png, 1., false).unwrap();
            r
        };
        let mut pair = [make(), make()];
        let size = pair[0].transform.world_size;
        let mut reused = 0;
        for step in 0..14 {
            if step == 4 {
                for r in &mut pair {
                    if replace_style {
                        r.set_compiled_style(&CompiledStyle::compile(&style(serde_json::json!("#00f"))).unwrap());
                    } else {
                        let state = std::collections::BTreeMap::from([("color", "#00f")]);
                        r.set_global_state_json(Some(&serde_json::to_string(&state).unwrap())).unwrap();
                    }
                }
            }
            let v = View { center: [step as f64 * 360. / size, 0.], ..initial };
            let mut frames = Vec::new();
            for (i, r) in pair.iter_mut().enumerate() {
                r.set_pixel_pan(v, initial.center, [step, 0]);
                if i == 1 {
                    r.invalidate_frame();
                }
                frames.push(r.render_frame_ms(0, Some(step as f64 * 50.), 180.).unwrap());
                if i == 1 || frames.last().unwrap().1 {
                    assert_ne!(r.probe.path.get(), FramePath::Pan, "step {step}");
                }
                reused += usize::from(r.probe.path.get() == FramePath::Pan);
            }
            assert_eq!(frames[0].1, frames[1].1, "replace {replace_style}, step {step}");
            assert!(frames[0].0 == frames[1].0, "replace {replace_style}, step {step}");
        }
        assert!(reused > 0, "replace {replace_style}");
    }
}

#[test]
fn scattered_changes_up_to_the_limit_match_fresh_renders() {
    const COUNT: usize = 324;
    let point = |i: usize, moved: bool| {
        let (x, y) = ((i % 18) as f64 * 14. - 119. + f64::from(moved) * 3., (i / 18) as f64 * 14. - 119.);
        serde_json::json!({"type": "Feature", "id": i, "properties": {}, "geometry": {"type": "Point", "coordinates": [x * 0.02, y * 0.02]}})
    };
    let style = |points: &[serde_json::Value]| {
        serde_json::json!({
            "version": 8,
            "sources": {"s": {"type": "geojson", "data": {"type": "FeatureCollection", "features": points}}},
            "layers": [
                {"id": "b", "type": "background", "paint": {"background-color": "#fff"}},
                {"id": "c", "type": "circle", "source": "s", "paint": {
                    "circle-radius": 3, "circle-opacity": 0.6,
                    "circle-color": ["case", ["boolean", ["feature-state", "on"], false], "#f00", "#08f"]
                }}
            ]
        })
        .to_string()
    };
    let view = View {
        zoom: (360_f64 / 0.02 / 512.).log2(),
        width: 256,
        height: 256,
        center: [0., 0.],
        bearing: 0.,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    };
    let whole = r#"{"bounds":[0,0,256,256]}"#;
    let make = |points: &[serde_json::Value]| {
        let mut r = Renderer::new(&style(points), view).unwrap();
        r.enable_feature_queries();
        r
    };
    // Every tenth feature, so that no two dirty rectangles touch.
    let ids = |n: usize| (0..n).map(|i| i * 10 + 5);
    for (n, partial) in [(9, true), (MAX_DIRTY_CHANGES, true), (MAX_DIRTY_CHANGES + 1, false)] {
        for states in [false, true] {
            let mut points: Vec<_> = (0..COUNT).map(|i| point(i, false)).collect();
            let mut r = make(&points);
            r.render().unwrap();
            // The first edit keeps the frame that later ones repaint.
            let first = point(COUNT - 1, true);
            points[COUNT - 1] = first.clone();
            r.update_geojson("s", &[first], &[]).unwrap();
            r.render().unwrap();
            let on = states.then(|| {
                let list: Vec<_> =
                    ids(n).map(|i| serde_json::json!({"source": "s", "id": i, "state": {"on": true}})).collect();
                serde_json::to_string(&list).unwrap()
            });
            if on.is_some() {
                r.set_feature_states_json(on.as_deref()).unwrap();
            } else {
                let moved: Vec<_> = ids(n).map(|i| point(i, true)).collect();
                for (i, p) in ids(n).zip(&moved) {
                    points[i] = p.clone();
                }
                r.update_geojson("s", &moved, &[]).unwrap();
            }
            let dirty = r.kept.retained().and_then(|rf| rf.dirty.as_ref()).map(Vec::len);
            assert_eq!(dirty, partial.then_some(n), "{n} changes, states {states}");
            let pixels = r.render().unwrap();
            let mut fresh = make(&points);
            fresh.set_feature_states_json(on.as_deref()).unwrap();
            assert!(pixels == fresh.render().unwrap(), "{n} changes, states {states}");
            let hits = |r: &mut Renderer| r.take_feature_index().unwrap().query_json(whole).unwrap();
            assert_eq!(hits(&mut r), hits(&mut fresh), "{n} changes, states {states}");
        }
    }
}

#[test]
fn picking_deltas_match_fresh_draws_across_a_rebuild() {
    let points: Vec<_> = (0..324)
        .map(|i| {
            let (x, y) = ((i % 18) as f64 * 14. - 119., (i / 18) as f64 * 14. - 119.);
            serde_json::json!({"type": "Feature", "id": i, "properties": {}, "geometry": {"type": "Point", "coordinates": [x * 0.02, y * 0.02]}})
        })
        .collect();
    let style = serde_json::json!({
        "version": 8,
        "sources": {"s": {"type": "geojson", "data": {"type": "FeatureCollection", "features": points}}},
        "layers": [{"id": "c", "type": "circle", "source": "s", "paint": {
            "circle-radius": ["case", ["boolean", ["feature-state", "on"], false], 6, 2]
        }}]
    })
    .to_string();
    let view = View {
        zoom: (360_f64 / 0.02 / 512.).log2(),
        width: 256,
        height: 256,
        center: [0., 0.],
        bearing: 0.,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    };
    let make = || {
        let mut r = Renderer::new(&style, view).unwrap();
        r.enable_feature_queries();
        r
    };
    let hits = |r: &mut Renderer| r.take_feature_index().unwrap().query_json(r#"{"bounds":[0,0,256,256]}"#).unwrap();
    let mut r = make();
    r.render().unwrap();
    let (mut bases, mut patched) = (std::collections::BTreeSet::new(), 0);
    // Each step switches 12 features on and the previous 12 off, until every feature has changed.
    for step in 0..30 {
        let on: Vec<_> = (0..12)
            .map(|k| serde_json::json!({"source": "s", "id": (step * 12 + k) % 324, "state": {"on": true}}))
            .collect();
        let on = serde_json::to_string(&on).unwrap();
        r.set_feature_states_json(Some(&on)).unwrap();
        let pixels = r.render().unwrap();
        let layers = r.kept.retained().and_then(|rf| rf.query_layers.as_ref());
        if let Some(base) = layers.and_then(|l| l[0].as_ref()).and_then(|l| l.delta_base_ptr()) {
            bases.insert(base);
            patched += 1;
        }
        let mut fresh = make();
        fresh.set_feature_states_json(Some(&on)).unwrap();
        assert!(pixels == fresh.render().unwrap(), "step {step}");
        assert_eq!(hits(&mut r), hits(&mut fresh), "step {step}");
    }
    // Tiles overlap here, so a feature has four rows and the base is rebuilt every fifth step.
    assert!(patched >= 20, "patched {patched} of 30 steps");
    assert!(bases.len() >= 2, "never rebuilt the base");
}

#[test]
fn padded_query_pan_preserves_hits_at_edges_and_older_snapshots() {
    let style = r#"{"version":8,"sources":{"s":{"type":"geojson","maxzoom":0,"data":{
        "type":"FeatureCollection","features":[
        {"type":"Feature","id":4,"properties":{},"geometry":{"type":"Point","coordinates":[-63,0]}},
        {"type":"Feature","id":1,"properties":{},"geometry":{"type":"Point","coordinates":[60,0]}},
        {"type":"Feature","id":2,"properties":{},"geometry":{"type":"LineString","coordinates":[[-60,-30],[-60,30]]}},
        {"type":"Feature","id":3,"properties":{},"geometry":{"type":"Polygon","coordinates":[[[-9,-9],[9,-9],[9,9],[-9,9],[-9,-9]]]}}
        ]}}},"layers":[
        {"id":"area","type":"fill","source":"s","filter":["==","$type","Polygon"]},
        {"id":"road","type":"line","source":"s","filter":["==","$type","LineString"],"paint":{
            "line-width":["case",["boolean",["feature-state","hover"],false],18,6] }},
        {"id":"dot","type":"circle","source":"s","filter":["==","$type","Point"],"paint":{"circle-radius":3}}]}"#;
    let whole = r#"{"bounds":[0,0,160,120]}"#;
    for pixel_ratio in [1., 1.25, 1.5, 2.] {
        let initial = View {
            center: [0., 0.],
            zoom: 0.,
            width: 160,
            height: 120,
            bearing: 0.,
            pixel_ratio,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(style, initial).unwrap();
        r.enable_feature_queries();
        r.defer_feature_hits();
        let mut saved = Vec::new();
        let mut prev = None;
        let mut shared = 0;
        for (i, x) in [0, 1, 2, 3, 6, 8, 13, 17, 22, 26, 30, 20, 8, 0, -5, -10, -20, -30].into_iter().enumerate() {
            let view = View { center: [f64::from(x) * 360. / (512. * pixel_ratio), 0.], ..initial };
            let mut fresh = Renderer::new(style, view).unwrap();
            fresh.enable_feature_queries();
            for renderer in [&mut r, &mut fresh] {
                renderer.set_pixel_pan(view, initial.center, [x, 0]);
            }
            let time = Some(i as f64 * 16.);
            assert!(r.render_frame_ms(0, time, 180.).unwrap().0 == fresh.render_frame_ms(0, time, 180.).unwrap().0);
            let mut index = r.take_feature_index().unwrap();
            r.settle_hits();
            index.complete();
            let expected = fresh.take_feature_index().unwrap();
            for req in
                [whole, r#"{"bounds":[0,0,5,120]}"#, r#"{"bounds":[155,0,160,120]}"#, r#"{"bounds":[80,60,80,60]}"#]
            {
                assert_eq!(
                    index.query_json(req).unwrap(),
                    expected.query_json(req).unwrap(),
                    "dpr {pixel_ratio} x {x} {req}"
                );
            }
            let current = index.test_layer("area").unwrap();
            if prev.as_ref().is_some_and(|old| std::sync::Arc::ptr_eq(old, current)) {
                shared += 1;
            }
            prev = Some(current.clone());
            saved.push((index, expected.query_json(whole).unwrap()));
        }
        assert!(shared > 5, "no reuse at DPR {pixel_ratio}");
        // A size edit after a pan must not mix the padded layers with a
        // viewport-space index, even for layers unaffected by the edit.
        let mut fresh = Renderer::new(style, initial).unwrap();
        fresh.enable_feature_queries();
        fresh.set_pixel_pan(r.view, initial.center, [-30, 0]);
        for renderer in [&mut r, &mut fresh] {
            renderer.set_feature_states_json(Some(r#"[{"source":"s","id":2,"state":{"hover":true}}]"#)).unwrap();
        }
        assert!(r.render_frame_ms(0, Some(320.), 0.).unwrap().0 == fresh.render_frame_ms(0, Some(320.), 0.).unwrap().0);
        let mut actual = r.take_feature_index().unwrap();
        r.settle_hits();
        actual.complete();
        let expected = fresh.take_feature_index().unwrap();
        for req in [whole, r#"{"bounds":[80,60,80,60]}"#, r#"{"bounds":[0,0,10,120]}"#] {
            assert_eq!(actual.query_json(req).unwrap(), expected.query_json(req).unwrap());
        }
        for (index, ref_hits) in saved {
            assert_eq!(index.query_json(whole).unwrap(), ref_hits);
        }
    }
}

#[test]
fn deferred_pan_shares_geometry_but_not_symbol_placement() {
    let mut r = symbol_pan_renderer();
    let mut reference = symbol_pan_renderer();
    r.enable_feature_queries();
    r.defer_feature_hits();
    reference.enable_feature_queries();
    let origin = symbol_pan_view(0., 0.).center;
    let mut saved = Vec::new();
    let mut shared = 0;
    let mut previous = None;
    for (i, x) in [0, 4, 8, 12, 20, 0, -8, -16, -32, 0, 48, 90, 124, 132, 138, 124, 72, 19, 0].into_iter().enumerate() {
        let v = symbol_pan_view(x as f64, 0.);
        for renderer in [&mut r, &mut reference] {
            renderer.set_pixel_pan(v, origin, [x, 0]);
        }
        reference.kept = Default::default();
        let time = Some(i as f64 * 16.);
        assert!(r.render_frame_ms(0, time, 180.).unwrap() == reference.render_frame_ms(0, time, 180.).unwrap());
        let mut index = r.take_feature_index().unwrap();
        let expected = reference.take_feature_index().unwrap();
        if i % 5 != 0 {
            r.settle_hits();
            index.complete();
            let current = index.test_layer("dot").unwrap();
            if let Some((old, symbol)) = &previous {
                if std::sync::Arc::ptr_eq(old, current) {
                    shared += 1;
                }
                if let Some(now) = index.test_layer("top") {
                    assert!(!std::sync::Arc::ptr_eq(symbol, now));
                }
            }
            previous = index.test_layer("top").map(|l| (current.clone(), l.clone()));
        }
        saved.push((index, expected));
    }
    assert!(shared >= 3, "only {shared} reuses");
    r.settle_hits();
    drop(r);
    let mut saw_symbol = false;
    for (mut index, expected) in saved {
        index.complete();
        for x in 0..=128 {
            let req = format!(r#"{{"bounds":[{x},48,{x},48]}}"#);
            let hits = expected.query_json(&req).unwrap();
            saw_symbol |= hits.contains("top");
            assert_eq!(index.query_json(&req).unwrap(), hits);
        }
    }
    assert!(saw_symbol);
}

#[test]
fn pan_only_adds_a_border_for_repeated_nearby_queries() {
    let mut r = symbol_pan_renderer();
    r.enable_feature_queries();
    r.defer_feature_hits();
    let origin = symbol_pan_view(0., 0.).center;
    // The 192-device-pixel height allows a 32-pixel border.
    for (i, (x, query, padded)) in [
        (0, false, false),
        (4, false, false),
        (8, false, false),
        (12, true, false),
        (56, true, false),
        (60, true, true),
        (64, false, true),
        (112, true, false),
    ]
    .into_iter()
    .enumerate()
    {
        r.set_pixel_pan(symbol_pan_view(x as f64, 0.), origin, [x, 0]);
        r.render_frame_ms(0, Some(i as f64 * 16.), 180.).unwrap();
        let mut index = r.take_feature_index().unwrap();
        if query {
            assert!(index.awaits_hits());
            r.settle_hits();
            index.complete();
        }
        let cache = r.kept.pan().and_then(|b| b.pan_hits.as_ref());
        assert_eq!(cache.is_some_and(|c| c.is_padded()), padded, "x {x}");
    }
}

#[test]
fn first_edits_patch_tiles_and_match_fresh_renders() {
    // Two neighboring tiles, each with more features than a tile that is made again.
    let d = 360.0 / f64::from(1 << 14);
    let square = |id: usize, x: f64, y: f64| {
        let (x, y, s) = (x * d, y * d, 0.02 * d);
        serde_json::json!({"type": "Feature", "id": id, "properties": {}, "geometry": {"type": "Polygon",
            "coordinates": [[[x, y], [x + s, y], [x + s, y + s], [x, y + s], [x, y]]]}})
    };
    let mut features: Vec<_> =
        (0..1600).map(|i| square(i, (i % 40) as f64 / 20.0 - 0.99, (i / 40) as f64 / 41.0)).collect();
    let style = |features: &[serde_json::Value]| {
        serde_json::json!({"version": 8,
            "sources": {"s": {"type": "geojson", "data": {"type": "FeatureCollection", "features": features}}},
            "layers": [
                {"id": "fill", "type": "fill", "source": "s", "paint": {"fill-opacity": 0.5,
                    "fill-color": ["match", ["id"], 5, "red", 30, "blue", "#888"]}},
                {"id": "line", "type": "line", "source": "s", "paint": {"line-color": "#204060"}}]})
        .to_string()
    };
    let view = View {
        center: [0.0, 0.5 * d],
        zoom: 14.0,
        bearing: 0.0,
        width: 900,
        height: 400,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let all = serde_json::json!({"bounds": [0, 0, view.width, view.height]}).to_string();
    let mut r = Renderer::new(&style(&features), view).unwrap();
    r.enable_feature_queries();
    r.render().unwrap();
    // Within the left tile, from there into the right one that no edit has touched, within that, and back.
    for (step, (id, x)) in [(5, -0.7), (5, 0.3), (30, 0.6), (5, -0.4)].into_iter().enumerate() {
        features[id] = square(id, x, 0.5);
        r.update_geojson("s", &[features[id].clone()], &[]).unwrap();
        let tiles = r.sources["s"].geojson_tile_rows().unwrap().borrow().len();
        assert_eq!(
            tiles,
            [1, 1, 2, 2][step],
            "only a tile where a feature comes between others is made again, step {step}"
        );
        let pixels = r.render().unwrap();
        let mut fresh = Renderer::new(&style(&features), view).unwrap();
        fresh.enable_feature_queries();
        assert_eq!(pixels, fresh.render().unwrap(), "step {step}");
        let (a, b) = (r.take_feature_index().unwrap(), fresh.take_feature_index().unwrap());
        let hits = |index: Box<FeatureIndex>| crate::query::hits_without_index(&index.query_json(&all).unwrap());
        assert_eq!(hits(a), hits(b), "step {step}");
    }
}
