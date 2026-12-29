//! Global state and feature state.

use super::*;

// GL JS evaluates GeoJSON source filters and cluster expressions without global state
// (`geojson_worker_source.ts`), so `global-state` reads null even with a declared default.
#[test]
fn geojson_filter_reads_global_state_as_null_for_inline_and_provided_data() {
    use serde_json::json;
    let points = json!({"type":"FeatureCollection","features":[
        {"type":"Feature","geometry":{"type":"Point","coordinates":[0,0]},"properties":{}}
    ]});
    let render = |remote: bool, filter: J| {
        let data = if remote { json!("points.geojson") } else { points.clone() };
        let style = json!({"version":8,"state":{"scale":{"default":3}},
            "sources":{"g":{"type":"geojson","data":data,"filter":filter}},
            "layers":[{"id":"pt","type":"circle","source":"g",
                "paint":{"circle-radius":10,"circle-color":"red"}}]});
        let mut renderer = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 128)).unwrap();
        if remote {
            renderer.provide("points.geojson", Some(points.to_string().as_bytes()));
        }
        renderer.render().unwrap()
    };
    let present = render(false, json!(true));
    let absent = render(false, json!(false));
    assert_ne!(present, absent);
    for remote in [false, true] {
        assert!(render(remote, json!(["==", ["global-state", "scale"], 3])) == absent);
        assert!(render(remote, json!(["==", ["coalesce", ["global-state", "scale"], -1], -1])) == present);
    }
}

#[test]
fn geojson_cluster_map_and_reduce_read_global_state_as_null() {
    let style = serde_json::json!({"version":8,"layers":[],
    "state":{"factor":{"default":3},"offset":{"default":7}},
    "sources":{"g":{"type":"geojson","cluster":true,
        "clusterProperties":{"total":[
            ["+",["accumulated"],["get","total"],["coalesce",["global-state","offset"],100]],
            ["coalesce",["global-state","factor"],-1]
        ]},
        "data":{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[0,0]}},
            {"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[0.1,0]}}
        ]}
    }}});
    let compiled = CompiledStyle::compile(&style.to_string()).unwrap();
    let Data::GeoJson { index, .. } = &compiled.sources["g"].data else { panic!() };
    let tile = index.tile(0, 0, 0);
    assert_eq!(tile.features.len(), 1);
    // Both points map to -1 and the reducer adds the 100 fallback: -1 + -1 + 100.
    assert_eq!(tile.features[0].properties.get("total").and_then(|v| v.as_f64()), Some(98.));
}

#[test]
fn global_state_overrides_and_restores_defaults_on_reused_renderer() {
    let style = serde_json::json!({
        "version": 8,
        "state": {
            "color": { "default": "#ff0000" },
            "show": { "default": true }
        },
        "sources": {
            "g": {
                "type": "geojson",
                "data": {
                    "type": "Feature",
                    "geometry": { "type": "Point", "coordinates": [0, 0] },
                    "properties": {}
                }
            }
        },
        "layers": [
            { "id": "bg", "type": "background", "paint": { "background-color": "#000000" } },
            {
                "id": "pt",
                "type": "circle",
                "source": "g",
                "filter": ["global-state", "show"],
                "paint": {
                    "circle-radius": 8,
                    "circle-color": ["global-state", "color"]
                }
            }
        ]
    })
    .to_string();
    let view = View {
        center: [0.0, 0.0],
        zoom: 0.0,
        bearing: 0.0,
        width: 32,
        height: 32,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let center_px = |rgba: &[u8]| -> [u8; 4] { rgba[(16 * 32 + 16) * 4..][..4].try_into().unwrap() };

    let mut r = Renderer::new(&style, view).unwrap();
    let default_img = r.render().unwrap();
    assert_eq!(center_px(&default_img), [255, 0, 0, 255]);

    // Override paint color via global-state on the same renderer.
    r.set_global_state_json(Some(r##"{"color":"#00ff00"}"##)).unwrap();
    let green_img = r.render().unwrap();
    assert_eq!(center_px(&green_img), [0, 255, 0, 255]);

    // Override filter expression via global-state; must invalidate cached bucket.
    r.set_global_state_json(Some(r##"{"show":false}"##)).unwrap();
    let hidden_img = r.render().unwrap();
    assert_eq!(center_px(&hidden_img), [0, 0, 0, 255]);

    // Clearing global-state restores style defaults identically to a fresh renderer.
    r.set_global_state_json(None).unwrap();
    let restored_img = r.render().unwrap();
    assert_eq!(restored_img, default_img);
}

#[test]
fn global_state_paint_only_keeps_buckets_and_glyph_plan() {
    let style = serde_json::json!({
        "version": 8,
        "glyphs": "/glyphs/{fontstack}/{range}",
        "state": {
            "fill": { "default": "#ff0000" },
            "line": { "default": "#00ff00" },
            "text": { "default": "#0000ff" }
        },
        "sources": {
            "g": {
                "type": "geojson",
                "data": {
                    "type": "FeatureCollection",
                    "features": [
                        {
                            "type": "Feature",
                            "geometry": {
                                "type": "Polygon",
                                "coordinates": [[[-20, -20], [20, -20], [20, 20], [-20, 20], [-20, -20]]]
                            },
                            "properties": {}
                        },
                        {
                            "type": "Feature",
                            "geometry": {
                                "type": "LineString",
                                "coordinates": [[-20, 0], [20, 0]]
                            },
                            "properties": {}
                        },
                        {
                            "type": "Feature",
                            "geometry": { "type": "Point", "coordinates": [0, 0] },
                            "properties": { "label": "A" }
                        }
                    ]
                }
            }
        },
        "layers": [
            {
                "id": "poly",
                "type": "fill",
                "source": "g",
                "paint": { "fill-color": ["global-state", "fill"] }
            },
            {
                "id": "road",
                "type": "line",
                "source": "g",
                "paint": { "line-color": ["global-state", "line"], "line-width": 8 }
            },
            {
                "id": "lbl",
                "type": "symbol",
                "source": "g",
                "layout": {
                    "text-field": ["get", "label"],
                    "text-font": ["Test Font"],
                    "text-allow-overlap": true
                },
                "paint": { "text-color": ["global-state", "text"] }
            }
        ]
    })
    .to_string();
    let view = View {
        center: [0.0, 0.0],
        zoom: 1.0,
        bearing: 0.0,
        width: 64,
        height: 64,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let glyph_a = synthetic_glyph_range(&['A'], 16, 16, 16, 18);
    let provide_glyphs = |r: &mut Renderer| {
        for res in r.needs() {
            assert_eq!(res.url, "/glyphs/Test Font/0-255");
            r.provide(&res.url, Some(&glyph_a));
        }
        assert!(r.needs().is_empty());
    };
    let bucket_for = |r: &Renderer, layer_idx: usize| -> Rc<dyn std::any::Any> {
        let layout = r.style.layers[layer_idx].layout_group_index();
        let cache = r.sources["g"].buckets().unwrap().borrow();
        let tile = cache.values().next().unwrap().borrow();
        tile.iter().find_map(|(k, v)| (k.layout_group() == layout).then(|| Rc::clone(v))).expect("bucket should exist")
    };

    let mut r = Renderer::new(&style, view).unwrap();
    provide_glyphs(&mut r);
    let default_img = r.render().unwrap();
    assert!(r.glyphs.plan().is_some());
    let fill_b = bucket_for(&r, 0);
    let line_b = bucket_for(&r, 1);
    let sym_b = bucket_for(&r, 2);

    // Paint-only global-state change updates pixels while retaining every bucket and glyph_plan.
    let override_json = r##"{"fill":"#112233","line":"#445566","text":"#ffffff"}"##;
    r.set_global_state_json(Some(override_json)).unwrap();
    assert!(r.glyphs.plan().is_some());
    assert!(r.needs().is_empty());
    let updated_img = r.render().unwrap();
    assert_ne!(updated_img, default_img);
    assert!(Rc::ptr_eq(&fill_b, &bucket_for(&r, 0)));
    assert!(Rc::ptr_eq(&line_b, &bucket_for(&r, 1)));
    assert!(Rc::ptr_eq(&sym_b, &bucket_for(&r, 2)));

    let mut fresh = Renderer::new(&style, view).unwrap();
    fresh.set_global_state_json(Some(override_json)).unwrap();
    provide_glyphs(&mut fresh);
    assert_eq!(updated_img, fresh.render().unwrap());

    // Reverting paint-only overrides restores default pixels and still retains every bucket.
    r.set_global_state(None);
    assert!(r.glyphs.plan().is_some());
    assert_eq!(r.render().unwrap(), default_img);
    assert!(Rc::ptr_eq(&fill_b, &bucket_for(&r, 0)));
    assert!(Rc::ptr_eq(&line_b, &bucket_for(&r, 1)));
    assert!(Rc::ptr_eq(&sym_b, &bucket_for(&r, 2)));
}

#[test]
fn global_state_layout_and_filter_invalidate_only_affected_buckets() {
    let style = serde_json::json!({
        "version": 8,
        "glyphs": "/glyphs/{fontstack}/{range}",
        "state": {
            "tag": { "default": "keep" },
            "cap": { "default": "butt" },
            "lang": { "default": "en" }
        },
        "sources": {
            "a": {
                "type": "geojson",
                "data": {
                    "type": "FeatureCollection",
                    "features": [
                        {
                            "type": "Feature",
                            "geometry": {
                                "type": "Polygon",
                                "coordinates": [[[-25, -25], [-5, -25], [-5, -5], [-25, -5], [-25, -25]]]
                            },
                            "properties": { "tag": "keep" }
                        },
                        {
                            "type": "Feature",
                            "geometry": {
                                "type": "LineString",
                                "coordinates": [[-10, 10], [10, 10]]
                            },
                            "properties": {}
                        },
                        {
                            "type": "Feature",
                            "geometry": { "type": "Point", "coordinates": [0, 0] },
                            "properties": { "name_en": "A", "name_ja": "あ" }
                        }
                    ]
                }
            },
            "b": {
                "type": "geojson",
                "data": {
                    "type": "Feature",
                    "geometry": {
                        "type": "Polygon",
                        "coordinates": [[[5, -25], [25, -25], [25, -5], [5, -5], [5, -25]]]
                    },
                    "properties": {}
                }
            }
        },
        "layers": [
            {
                "id": "a-fill",
                "type": "fill",
                "source": "a",
                "filter": ["==", ["get", "tag"], ["global-state", "tag"]],
                "paint": { "fill-color": "#ff0000" }
            },
            {
                "id": "a-line",
                "type": "line",
                "source": "a",
                "layout": { "line-cap": ["global-state", "cap"] },
                "paint": { "line-color": "#00ff00", "line-width": 12 }
            },
            {
                "id": "a-sym",
                "type": "symbol",
                "source": "a",
                "layout": {
                    "text-field": ["case", ["==", ["global-state", "lang"], "ja"], ["get", "name_ja"], ["get", "name_en"]],
                    "text-font": ["Test Font"],
                    "text-allow-overlap": true
                },
                "paint": { "text-color": "#0000ff" }
            },
            {
                "id": "b-fill",
                "type": "fill",
                "source": "b",
                "paint": { "fill-color": "#ffff00" }
            }
        ]
    })
    .to_string();
    let view = View {
        center: [0.0, 0.0],
        zoom: 1.0,
        bearing: 0.0,
        width: 64,
        height: 64,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let glyph_en = synthetic_glyph_range(&['A'], 16, 16, 16, 18);
    let glyph_ja = synthetic_glyph_range(&['あ'], 12, 12, 14, 16);
    let provide = |r: &mut Renderer| -> Vec<String> {
        let needs = r.needs();
        let urls: Vec<String> = needs.iter().map(|n| n.url.clone()).collect();
        for url in &urls {
            let data = match url.as_str() {
                "/glyphs/Test Font/0-255" => &glyph_en,
                "/glyphs/Test Font/12288-12543" => &glyph_ja,
                other => panic!("unexpected resource {other}"),
            };
            r.provide(url, Some(data));
        }
        assert!(r.needs().is_empty());
        urls
    };
    let bucket_for = |r: &Renderer, src: &str, layer_idx: usize| -> Rc<dyn std::any::Any> {
        let layout = r.style.layers[layer_idx].layout_group_index();
        let cache = r.sources[src].buckets().unwrap().borrow();
        let tile = cache.values().next().unwrap().borrow();
        tile.iter().find_map(|(k, v)| (k.layout_group() == layout).then(|| Rc::clone(v))).expect("bucket should exist")
    };
    let fresh_render = |state: Option<&str>| {
        let mut f = Renderer::new(&style, view).unwrap();
        f.set_global_state_json(state).unwrap();
        provide(&mut f);
        f.render().unwrap()
    };

    let mut r = Renderer::new(&style, view).unwrap();
    assert_eq!(provide(&mut r), ["/glyphs/Test Font/0-255"]);
    let default_img = r.render().unwrap();
    assert!(r.style.layers[2].text_field_plan.get().is_some());
    let a_fill_0 = bucket_for(&r, "a", 0);
    let a_line_0 = bucket_for(&r, "a", 1);
    let a_sym_0 = bucket_for(&r, "a", 2);
    let b_fill_0 = bucket_for(&r, "b", 3);

    // Changing `cap` (a-line layout) invalidates only a-line, preserving a-fill, a-sym, and b-fill.
    let s1 = r#"{"cap":"round"}"#;
    r.set_global_state_json(Some(s1)).unwrap();
    assert!(r.glyphs.plan().is_some());
    assert!(r.needs().is_empty());
    let img1 = r.render().unwrap();
    assert_ne!(img1, default_img);
    assert_eq!(img1, fresh_render(Some(s1)));
    assert!(Rc::ptr_eq(&a_fill_0, &bucket_for(&r, "a", 0)));
    let a_line_1 = bucket_for(&r, "a", 1);
    assert!(!Rc::ptr_eq(&a_line_0, &a_line_1));
    assert!(Rc::ptr_eq(&a_sym_0, &bucket_for(&r, "a", 2)));
    assert!(Rc::ptr_eq(&b_fill_0, &bucket_for(&r, "b", 3)));

    // Changing `tag` (a-fill filter) invalidates only a-fill, preserving a-line, a-sym, and b-fill.
    let s2 = r#"{"cap":"round","tag":"other"}"#;
    r.set_global_state_json(Some(s2)).unwrap();
    assert!(r.glyphs.plan().is_some());
    let img2 = r.render().unwrap();
    assert_ne!(img2, img1);
    assert_eq!(img2, fresh_render(Some(s2)));
    let a_fill_1 = bucket_for(&r, "a", 0);
    assert!(!Rc::ptr_eq(&a_fill_0, &a_fill_1));
    assert!(Rc::ptr_eq(&a_line_1, &bucket_for(&r, "a", 1)));
    assert!(Rc::ptr_eq(&a_sym_0, &bucket_for(&r, "a", 2)));
    assert!(Rc::ptr_eq(&b_fill_0, &bucket_for(&r, "b", 3)));

    // Changing `lang` (a-sym text-field layout) invalidates a-sym and glyph_plan, keeping all other buckets.
    let s3 = r#"{"cap":"round","tag":"other","lang":"ja"}"#;
    r.set_global_state_json(Some(s3)).unwrap();
    assert!(r.glyphs.plan().is_none());
    assert_eq!(provide(&mut r), ["/glyphs/Test Font/12288-12543"]);
    let img3 = r.render().unwrap();
    assert_ne!(img3, img2);
    assert_eq!(img3, fresh_render(Some(s3)));
    assert!(Rc::ptr_eq(&a_fill_1, &bucket_for(&r, "a", 0)));
    assert!(Rc::ptr_eq(&a_line_1, &bucket_for(&r, "a", 1)));
    let a_sym_1 = bucket_for(&r, "a", 2);
    assert!(!Rc::ptr_eq(&a_sym_0, &a_sym_1));
    assert!(Rc::ptr_eq(&b_fill_0, &bucket_for(&r, "b", 3)));

    // Reverting to defaults invalidates the three affected buckets on `a`, leaves `b` intact,
    // and matches the initial default render byte-for-byte.
    r.set_global_state(None);
    assert!(r.glyphs.plan().is_none());
    assert!(r.needs().is_empty()); // 0-255 glyphs remain cached.
    assert_eq!(r.render().unwrap(), default_img);
    assert!(!Rc::ptr_eq(&a_fill_1, &bucket_for(&r, "a", 0)));
    assert!(!Rc::ptr_eq(&a_line_1, &bucket_for(&r, "a", 1)));
    assert!(!Rc::ptr_eq(&a_sym_1, &bucket_for(&r, "a", 2)));
    assert!(Rc::ptr_eq(&b_fill_0, &bucket_for(&r, "b", 3)));
}

#[test]
fn global_state_visibility_updates_layers_and_symbol_glyph_plan() {
    let style = serde_json::json!({
        "version": 8,
        "glyphs": "/glyphs/{fontstack}/{range}",
        "state": {
            "fill_vis": { "default": "visible" },
            "sym_vis": { "default": "none" }
        },
        "sources": {
            "a": {
                "type": "geojson",
                "data": {
                    "type": "Feature",
                    "geometry": {
                        "type": "Polygon",
                        "coordinates": [[[-20, -20], [20, -20], [20, 20], [-20, 20], [-20, -20]]]
                    },
                    "properties": {}
                }
            },
            "b": {
                "type": "geojson",
                "data": {
                    "type": "Feature",
                    "geometry": { "type": "Point", "coordinates": [0, 0] },
                    "properties": {}
                }
            }
        },
        "layers": [
            {
                "id": "poly",
                "type": "fill",
                "source": "a",
                "layout": { "visibility": ["global-state", "fill_vis"] },
                "paint": { "fill-color": "#ff0000" }
            },
            {
                "id": "lbl",
                "type": "symbol",
                "source": "b",
                "layout": {
                    "visibility": ["global-state", "sym_vis"],
                    "text-field": "A",
                    "text-font": ["Test Font"],
                    "text-allow-overlap": true
                },
                "paint": { "text-color": "#0000ff" }
            }
        ]
    })
    .to_string();
    let view = View {
        center: [0.0, 0.0],
        zoom: 1.0,
        bearing: 0.0,
        width: 64,
        height: 64,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let glyph_a = synthetic_glyph_range(&['A'], 16, 16, 16, 18);
    let provide = |r: &mut Renderer| -> Vec<String> {
        let needs = r.needs();
        let urls: Vec<String> = needs.iter().map(|n| n.url.clone()).collect();
        for url in &urls {
            assert_eq!(url, "/glyphs/Test Font/0-255");
            r.provide(url, Some(&glyph_a));
        }
        assert!(r.needs().is_empty());
        urls
    };
    let fresh_render = |state: Option<&str>| {
        let mut f = Renderer::new(&style, view).unwrap();
        f.set_global_state_json(state).unwrap();
        provide(&mut f);
        f.render().unwrap()
    };
    let bucket_for = |r: &Renderer, src: &str, layer_idx: usize| -> Rc<dyn std::any::Any> {
        let layout = r.style.layers[layer_idx].layout_group_index();
        let cache = r.sources[src].buckets().unwrap().borrow();
        let tile = cache.values().next().unwrap().borrow();
        tile.iter().find_map(|(k, v)| (k.layout_group() == layout).then(|| Rc::clone(v))).expect("bucket should exist")
    };

    let mut r = Renderer::new(&style, view).unwrap();
    assert!(r.needs().is_empty());
    let default_img = r.render().unwrap();
    let fill_b = bucket_for(&r, "a", 0);

    // Showing the hidden symbol layer clears glyph_plan so needs() discovers its glyphs,
    // without invalidating the unrelated fill bucket.
    let s1 = r#"{"sym_vis":"visible"}"#;
    r.set_global_state_json(Some(s1)).unwrap();
    assert!(r.glyphs.plan().is_none());
    assert_eq!(provide(&mut r), ["/glyphs/Test Font/0-255"]);
    let both_img = r.render().unwrap();
    assert_ne!(both_img, default_img);
    assert_eq!(both_img, fresh_render(Some(s1)));
    assert!(Rc::ptr_eq(&fill_b, &bucket_for(&r, "a", 0)));
    let sym_b = bucket_for(&r, "b", 1);

    // Hiding the fill layer updates visibility cleanly while keeping both cached buckets.
    let s2 = r#"{"fill_vis":"none","sym_vis":"visible"}"#;
    r.set_global_state_json(Some(s2)).unwrap();
    let sym_only_img = r.render().unwrap();
    assert_ne!(sym_only_img, both_img);
    assert_eq!(sym_only_img, fresh_render(Some(s2)));
    assert!(Rc::ptr_eq(&fill_b, &bucket_for(&r, "a", 0)));
    assert!(Rc::ptr_eq(&sym_b, &bucket_for(&r, "b", 1)));

    // Restoring defaults hides the symbol layer and shows the fill layer again.
    r.set_global_state(None);
    assert_eq!(r.render().unwrap(), default_img);
    assert!(Rc::ptr_eq(&fill_b, &bucket_for(&r, "a", 0)));
    assert!(Rc::ptr_eq(&sym_b, &bucket_for(&r, "b", 1)));
}

#[test]
fn sparse_feature_state_is_atomic_and_bound_to_the_applied_selection() {
    let style = r#"{"version":8,"sources":{},"layers":[]}"#;
    let make = || Renderer::new(style, View::tile(0, 0, 0, 64)).unwrap();
    let mut r = make();
    let initial = r#"[
            {"source":"s","id":1,"state":{"a":true}},
            {"source":"s","id":"1","state":{"b":false}},
            {"source":"s","sourceLayer":"","id":1,"state":{"c":true}},
            {"source":"s","sourceLayer":"land","id":1,"state":{"d":true}}
        ]"#;
    let first = r.sync_feature_states_json(0, initial).unwrap();
    assert_ne!(first, 0);
    assert_eq!(r.feature_state.states()["s"].geojson["1"].len(), 2);
    let before = r.feature_state.states().clone();
    for bad in [
        r#"[{"source":"s","id":"1","state":null},{"source":"s","id":1}]"#,
        r#"[{"source":"s","id":1,"state":{}},{"source":"","id":1,"state":null}]"#,
        r#"[{"source":"s","id":1,"state":false}]"#,
    ] {
        assert!(r.sync_feature_states_json(first, bad).is_err());
        assert!(feature_states_eq(r.feature_state.states(), &before));
        assert_eq!(r.feature_state.revision(), first);
    }
    assert!(r.sync_feature_states_json(0, r#"[{"source":"s","id":1,"state":null}]"#).is_err());
    let patch = r#"[
            {"source":"s","id":"1","state":{"b":true}},
            {"source":"s","sourceLayer":"","id":1,"state":null},
            {"source":"t","id":1,"state":{}}
        ]"#;
    let second = r.sync_feature_states_json(first, patch).unwrap();
    assert_ne!(second, first);
    assert_eq!(r.sync_feature_states_json(first, initial).unwrap(), 0);
    let mut fresh = make();
    fresh
        .set_feature_states_json(Some(
            r#"[
            {"source":"s","id":1,"state":{"b":true}},
            {"source":"s","sourceLayer":"land","id":1,"state":{"d":true}},
            {"source":"t","id":"1","state":{}}
        ]"#,
        ))
        .unwrap();
    assert!(feature_states_eq(r.feature_state.states(), fresh.feature_state.states()));
    let third = r.sync_feature_states_json(0, initial).unwrap();
    assert!(feature_states_eq(r.feature_state.states(), &before));
    r.remove_feature_state("s", None, Some("1"), None);
    assert_eq!(r.sync_feature_states_json(third, patch).unwrap(), 0);
    let fourth = r.sync_feature_states_json(0, initial).unwrap();
    r.set_style(style).unwrap();
    assert_eq!(r.sync_feature_states_json(fourth, patch).unwrap(), 0);
    assert!(r.feature_state.states().is_empty());
}

#[test]
fn feature_state_overrides_and_removal_on_reused_renderer() {
    let style = serde_json::json!({
        "version": 8,
        "sources": {
            "g": {
                "type": "geojson",
                "promoteId": "key",
                "data": {
                    "type": "FeatureCollection",
                    "features": [
                        {
                            "type": "Feature",
                            "geometry": { "type": "Point", "coordinates": [-10, 0] },
                            "properties": { "key": "9007199254740992" }
                        },
                        {
                            "type": "Feature",
                            "geometry": { "type": "Point", "coordinates": [10, 0] },
                            "properties": { "key": "9007199254740993" }
                        }
                    ]
                }
            }
        },
        "layers": [
            { "id": "bg", "type": "background", "paint": { "background-color": "#000000" } },
            {
                "id": "pt",
                "type": "circle",
                "source": "g",
                "paint": {
                    "circle-radius": 6,
                    "circle-color": ["coalesce", ["feature-state", "color"], "#ffffff"]
                }
            }
        ]
    })
    .to_string();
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
    let px = |rgba: &[u8], x: usize, y: usize| -> [u8; 4] { rgba[(y * 64 + x) * 4..][..4].try_into().unwrap() };
    // At zoom 0 (world = 512px), 10 deg = 512 * 10 / 360 ~= 14.22px from center (32, 32).
    let (lx, rx) = (18usize, 46usize);

    let mut r = Renderer::new(&style, view).unwrap();
    let base = r.render().unwrap();
    assert_eq!(px(&base, lx, 32), [255, 255, 255, 255]);
    assert_eq!(px(&base, rx, 32), [255, 255, 255, 255]);

    // Set state for promoted string IDs that would collide as f64.
    let colors = r##"[{"source":"g","id":"9007199254740992","state":{"color":"#ff0000"}},{"source":"g","id":"9007199254740993","state":{"color":"#0000ff"}}]"##;
    r.set_feature_states_json(Some(colors)).unwrap();
    let colored = r.render().unwrap();
    assert_eq!(px(&colored, lx, 32), [255, 0, 0, 255]);
    assert_eq!(px(&colored, rx, 32), [0, 0, 255, 255]);

    // Remove only one feature's key; the other retains its state.
    r.remove_feature_state("g", None, Some("9007199254740992"), Some("color"));
    let partial = r.render().unwrap();
    assert_eq!(px(&partial, lx, 32), [255, 255, 255, 255]);
    assert_eq!(px(&partial, rx, 32), [0, 0, 255, 255]);

    // The JSON applied before a direct edit is applied again, not skipped as unchanged.
    r.set_feature_states_json(Some(colors)).unwrap();
    assert_eq!(r.render().unwrap(), colored);
    let expression::Value::Object(green) = expression::Value::from_json(&serde_json::json!({ "color": "#00ff00" }))
    else {
        unreachable!()
    };
    r.set_feature_state("g", None, "9007199254740993", &green);
    assert_eq!(px(&r.render().unwrap(), rx, 32), [0, 255, 0, 255]);
    r.set_feature_states_json(Some(colors)).unwrap();
    assert_eq!(r.render().unwrap(), colored);
    r.remove_feature_state("g", None, Some("9007199254740992"), Some("color"));

    // Clearing feature states matches the original render bit for bit.
    r.set_feature_states_json(Some(colors)).unwrap();
    r.set_feature_states_json(None).unwrap();
    assert_eq!(r.render().unwrap(), base);
    r.set_feature_states_json(Some(colors)).unwrap();
    assert_eq!(r.render().unwrap(), colored);

    // A style without the source drops its states; the same JSON then applies them again.
    r.set_style(r#"{"version":8,"sources":{},"layers":[]}"#).unwrap();
    r.set_style(&style).unwrap();
    assert_eq!(r.render().unwrap(), base);
    r.set_feature_states_json(Some(colors)).unwrap();
    assert_eq!(r.render().unwrap(), colored);
}

#[test]
fn property_plan_dependencies_gate_feature_state_lookups() {
    use expression::analysis::Dependencies;
    let style = serde_json::json!({
        "version": 8,
        "sources": {
            "g": {
                "type": "geojson",
                "data": {
                    "type": "FeatureCollection",
                    "features": [
                        {
                            "type": "Feature",
                            "id": 1,
                            "properties": {"c": "red", "w": 6, "r": 12},
                            "geometry": {"type": "Polygon", "coordinates": [[[-10, -10], [10, -10], [10, 10], [-10, 10], [-10, -10]]]}
                        },
                        {
                            "type": "Feature",
                            "id": 2,
                            "properties": {"c": "green", "w": 4, "r": 8},
                            "geometry": {"type": "LineString", "coordinates": [[-10, 0], [10, 0]]}
                        },
                        {
                            "type": "Feature",
                            "id": 3,
                            "properties": {"c": "blue", "w": 4, "r": 10},
                            "geometry": {"type": "Point", "coordinates": [0, 0]}
                        }
                    ]
                }
            }
        },
        "layers": [
            {"id": "fill-plain", "type": "fill", "source": "g", "paint": {"fill-color": ["get", "c"]}},
            {"id": "fill-state", "type": "fill", "source": "g", "paint": {"fill-color": ["coalesce", ["feature-state", "color"], ["get", "c"]]}},
            {"id": "line-plain", "type": "line", "source": "g", "paint": {"line-color": ["get", "c"], "line-width": ["get", "w"]}},
            {"id": "line-state", "type": "line", "source": "g", "paint": {"line-color": ["coalesce", ["feature-state", "color"], ["get", "c"]], "line-width": ["get", "w"]}},
            {"id": "circle-plain", "type": "circle", "source": "g", "paint": {"circle-color": ["get", "c"], "circle-radius": ["get", "r"]}},
            {"id": "circle-state", "type": "circle", "source": "g", "paint": {"circle-color": ["coalesce", ["feature-state", "color"], ["get", "c"]], "circle-radius": ["get", "r"]}}
        ]
    })
    .to_string();
    let view = View { center: [0.0, 0.0], zoom: 2.0, tiled: false, ..View::tile(0, 0, 0, 128) };
    let mut r = Renderer::new(&style, view).unwrap();
    let base = r.render().unwrap();
    assert!(!r.style.layers[0].fill_plan.get().unwrap().dependencies().contains(Dependencies::FEATURE_STATE));
    assert!(r.style.layers[1].fill_plan.get().unwrap().dependencies().contains(Dependencies::FEATURE_STATE));
    assert!(!r.style.layers[2].line_plan.get().unwrap().dependencies().contains(Dependencies::FEATURE_STATE));
    assert!(r.style.layers[3].line_plan.get().unwrap().dependencies().contains(Dependencies::FEATURE_STATE));
    assert!(!r.style.layers[4].circle_plan.get().unwrap().dependencies().contains(Dependencies::FEATURE_STATE));
    assert!(r.style.layers[5].circle_plan.get().unwrap().dependencies().contains(Dependencies::FEATURE_STATE));

    r.set_feature_states_json(Some(
        r#"[{"source":"g","id":1,"state":{"color":"yellow"}},{"source":"g","id":2,"state":{"color":"cyan"}},{"source":"g","id":3,"state":{"color":"magenta"}}]"#,
    ))
    .unwrap();
    let hovered = r.render().unwrap();
    assert_ne!(hovered, base);
    let center = (64 * 128 + 64) * 4;
    assert_eq!(&hovered[center..center + 4], &[255, 0, 255, 255]);
}

#[test]
fn state_updates_preserve_reference_identity_key_order_and_projection() {
    use expression::{GlobalState, Object, Value};
    use serde_json::json;
    use std::sync::Arc;

    let view = View {
        center: [0., 0.],
        zoom: 0.,
        bearing: 0.,
        width: 128,
        height: 128,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    };
    let states = |shared: bool| -> Object {
        let x = Value::from_json(&json!([1]));
        let y = if shared { x.clone() } else { Value::from_json(&json!([1])) };
        [("x".into(), x), ("y".into(), y)].into_iter().collect()
    };
    let snapshot = |shared: bool| GlobalState::from(Arc::new(states(shared)));

    // 1. global-state array reference identity observed by `==`
    {
        let doc = json!({"version":8,"sources":{},"state":{"x":{"default":0},"y":{"default":0}},"layers":[
            {"id":"bg","type":"background","paint":{"background-color":
                ["case",["==",["global-state","x"],["global-state","y"]],"red","blue"]}}]});
        let make = || Renderer::new(&doc.to_string(), view).unwrap();
        let mut reused = make();
        assert_eq!(reused.style.state_readers.len(), 1);
        reused.set_global_state(Some(snapshot(true)));
        let initial = reused.render().unwrap();
        let mut fresh = make();
        fresh.set_global_state(Some(snapshot(false)));
        let reference = fresh.render().unwrap();
        assert_eq!(&initial[..4], &[255, 0, 0, 255]);
        assert_eq!(&reference[..4], &[0, 0, 255, 255]);
        reused.set_global_state(Some(snapshot(false)));
        assert_eq!(reused.render().unwrap(), reference);
    }

    // 2. feature-state array reference identity observed by `==`
    {
        let doc = json!({"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Feature","id":1,
            "geometry":{"type":"Point","coordinates":[0,0]},"properties":{}}}},"layers":[
            {"id":"pt","type":"circle","source":"g","paint":{"circle-radius":10,"circle-color":
                ["case",["==",["feature-state","x"],["feature-state","y"]],"red","blue"]}}]});
        let make = || Renderer::new(&doc.to_string(), view).unwrap();
        let mut reused = make();
        assert!(reused.style.state_readers.is_empty());
        reused.set_feature_state("g", None, "1", &states(true));
        let initial = reused.render().unwrap();
        let mut fresh = make();
        fresh.set_feature_state("g", None, "1", &states(false));
        let reference = fresh.render().unwrap();
        let center = (64 * 128 + 64) * 4;
        assert_eq!(&initial[center..center + 4], &[255, 0, 0, 255]);
        assert_eq!(&reference[center..center + 4], &[0, 0, 255, 255]);
        reused.set_feature_state("g", None, "1", &states(false));
        assert_eq!(reused.render().unwrap(), reference);
    }

    // 3. JSON object key order change observed by `to-string`
    {
        let doc = json!({"version":8,"sources":{},"state":{"v":{"default":""}},"layers":[
            {"id":"bg","type":"background","paint":{"background-color":
                ["case",["==",["to-string",["global-state","v"]],r#"{"a":1,"b":2}"#],"red","blue"]}}]});
        let make = || Renderer::new(&doc.to_string(), view).unwrap();
        let next = r#"{"v":{"b":2,"a":1}}"#;
        let mut reused = make();
        reused.set_global_state_json(Some(r#"{"v":{"a":1,"b":2}}"#)).unwrap();
        let initial = reused.render().unwrap();
        let mut fresh = make();
        fresh.set_global_state_json(Some(next)).unwrap();
        let reference = fresh.render().unwrap();
        assert_eq!(&initial[..4], &[255, 0, 0, 255]);
        assert_eq!(&reference[..4], &[0, 0, 255, 255]);
        reused.set_global_state_json(Some(next)).unwrap();
        assert_eq!(reused.render().unwrap(), reference);
    }

    // 4. `projection.type` reading `global-state`
    {
        let make = |name: &str| {
            Renderer::new(
                &json!({"version":8,"sources":{},"state":{"p":{"default":name}},
                    "projection":{"type":["global-state","p"]},
                    "layers":[{"id":"bg","type":"background","paint":{"background-color":"green"}}]
                })
                .to_string(),
                view,
            )
            .unwrap()
        };
        let mut reused = make("mercator");
        assert!(reused.style.projection_state_keys.contains("p"));
        let initial = reused.render().unwrap();
        let globe = make("globe").render().unwrap();
        assert_ne!(initial[..4], globe[..4]);
        reused.set_global_state_json(Some(r#"{"p":"globe"}"#)).unwrap();
        assert_eq!(reused.render().unwrap(), globe);
        reused.set_global_state(None);
        assert_eq!(reused.render().unwrap(), initial);
    }
}
