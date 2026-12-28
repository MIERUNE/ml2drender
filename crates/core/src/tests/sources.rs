use super::*;

#[test]
fn promoted_geojson_ids_reach_filters_even_on_cluster_leaves() {
    use serde_json::json;
    for (value, expected) in [(json!(true), json!(1)), (json!(false), json!(0)), (json!("007"), json!("007"))] {
        for promote in [json!("fid"), json!({"_geojsonTileLayer":"fid"})] {
            for cluster in [true, false] {
                let style = json!({"version":8,"sources":{"s":{"type":"geojson",
                    "promoteId":promote,"cluster":cluster,"generateId":cluster,
                    "data":{"type":"Feature","id":77,"properties":{"fid":value},
                    "geometry":{"type":"Point","coordinates":[0,0]}}}},
                    "layers":[{"id":"p","type":"circle","source":"s","filter":["==",["id"],expected]}]});
                let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 128)).unwrap();
                assert!(r.render().unwrap().iter().any(|&v| v != 0), "{style}");
            }
        }
    }
}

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
fn geojson_id_fallbacks_preserve_unmapped_ids_and_cluster_ids() {
    use serde_json::json;
    let point = json!({"type":"Feature","id":77,"properties":{},"geometry":{"type":"Point","coordinates":[0,0]}});
    for promote in [json!({"roads":"fid"}), json!({"_geojsonTileLayer":"fid"})] {
        let tile = geojson_index(&point, &json!({"promoteId":promote})).tile(0, 0, 0);
        assert_eq!(tile.features[0].id.as_ref().unwrap().wire_id(), Some(77));
    }
    let data = json!({"type":"FeatureCollection","features":[point,point]});
    let tile = geojson_index(&data, &json!({"cluster":true,"promoteId":"fid","generateId":true})).tile(0, 0, 0);
    assert_eq!(tile.features.len(), 1);
    let cluster = &tile.features[0];
    assert!(
        cluster.properties.get("cluster_id").unwrap().to_value().strict_eq(&cluster.id.as_ref().unwrap().to_value())
    );
}

#[test]
fn tilejson_supplies_metadata_even_with_inline_templates() {
    let style = r#"{"version":8,"sources":{"s":{"type":"vector","url":"/meta","tiles":["/inline/{z}/{x}/{y}"]}},"layers":[{"id":"a","type":"line","source":"s","source-layer":"a"}]}"#;
    let mut r = Renderer::new(style, View::tile(2, 1, 1, 512)).unwrap();
    assert_eq!(r.needs(), [Resource { url: "/meta".into() }]);
    r.provide("/meta", Some(br#"{"scheme":"tms","tiles":["/remote"]}"#));
    assert_eq!(r.needs(), [Resource { url: "/inline/2/1/2".into() }]);
    let empty = style.replace("/meta", "");
    let r = Renderer::new(&empty, View::tile(2, 1, 1, 512)).unwrap();
    assert_eq!(r.needs(), [Resource { url: "/inline/2/1/1".into() }]);
}

#[test]
fn empty_resources_and_degenerate_images_are_transparent() {
    let style = r#"{"version":8,"sprite":"","sources":{"s":{"type":"image","coordinates":[[0,0],[0,0],[0,0],[0,0]]}},"layers":[{"id":"r","type":"raster","source":"s"}]}"#;
    let view = View::tile(0, 0, 0, 128);
    let mut r = Renderer::new(style, view).unwrap();
    assert!(r.needs().is_empty());
    assert!(r.render().unwrap().iter().all(|b| *b == 0));
    let mut r = Renderer::new(&style.replace("\"coordinates\"", "\"url\":\"/img\",\"coordinates\""), view).unwrap();
    r.provide("/img", Some(&encode_png(&[255; 16], 2, 2).unwrap()));
    assert!(r.render().unwrap().iter().all(|b| *b == 0));
}

#[test]
fn vector_keys_cover_all_consumers_and_dynamic_lookups() {
    let style = serde_json::json!({
        "version":8, "sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"]}},
        "layers":[
            {"id":"low","type":"line","source":"s","source-layer":"roads","maxzoom":10,
             "filter":["==","class","main"],"paint":{"line-width":["get","width"]}},
            {"id":"high","type":"symbol","source":"s","source-layer":"roads","minzoom":10,
             "layout":{"text-field":"{name}"}},
            {"id":"dynamic","type":"circle","source":"s","source-layer":"places",
             "paint":{"circle-radius":["get",["string",["get","key"]]]}}
        ]
    });
    let compiled = CompiledStyle::compile(&style.to_string()).unwrap();
    let layers = &compiled.sources["s"].requirements;
    assert_eq!(layers["roads"].keys, PropertyKeys::Known(["class", "width", "name"].map(String::from).into()));
    assert_eq!(layers["places"].keys, PropertyKeys::All);
}

#[test]
fn geojson_source_filter_keeps_order_and_assigns_ids_after_filtering() {
    use serde_json::json;
    let point = |id| {
        json!({"type":"Feature", "id":id, "properties":{"original":id},
        "geometry":{"type":"Point","coordinates":[id,0]}})
    };
    let data = json!({"type":"FeatureCollection","features":[point(1),point(7),point(2),point(4)]});
    let url = "local.geojson";
    for remote in [false, true] {
        let source_data = if remote { json!(url) } else { data.clone() };
        let style = json!({"version":8,"sources":{"g":{"type":"geojson","data":source_data,
            "filter":[">",["id"],2],"generateId":true}},
            "layers":[{"id":"points","type":"circle","source":"g"}]});
        let mut renderer = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 128)).unwrap();
        if remote {
            renderer.provide(url, Some(data.to_string().as_bytes()));
        }
        let Data::GeoJson { index, .. } = &renderer.sources["g"].data else { panic!() };
        let tile = index.tile(0, 0, 0);
        assert_eq!(tile.features.len(), 2);
        for (i, original) in [7., 4.].into_iter().enumerate() {
            let feature = &tile.features[i];
            assert_eq!(feature.id.as_ref().unwrap().wire_id(), Some(i as u64));
            assert_eq!(feature.properties.get("original").unwrap().as_f64(), Some(original));
        }
    }
}

#[test]
fn source_filter_precedes_clustering_and_property_reduction() {
    let data = serde_json::json!({
        "type": "FeatureCollection",
        "features": [
            {"type":"Feature","properties":{"keep":true,"amount":3},"geometry":{"type":"Point","coordinates":[0,0]}},
            {"type":"Feature","properties":{"keep":true,"amount":5},"geometry":{"type":"Point","coordinates":[0.1,0]}},
            {"type":"Feature","properties":{"keep":false,"amount":100},"geometry":{"type":"Point","coordinates":[0.2,0]}}
        ]
    });
    let mut source = serde_json::json!({
        "type": "geojson", "filter": ["==", ["get", "keep"], true],
        "cluster": true, "clusterProperties": {
            "total": ["+", ["get", "amount"]],
            "peak": ["max", ["get", "amount"]]
        }
    });
    let clustered = geojson_index(&data, &source).tile(0, 0, 0);
    assert_eq!(clustered.features.len(), 1);
    let props = &clustered.features[0].properties;
    assert_eq!(props.get("point_count").and_then(|v| v.as_f64()), Some(2.0));
    assert_eq!(props.get("total").and_then(|v| v.as_f64()), Some(8.0));
    assert_eq!(props.get("peak").and_then(|v| v.as_f64()), Some(5.0));
    // Source filtering also applies when clustering is disabled.
    source["cluster"] = J::Bool(false);
    let unclustered = geojson_index(&data, &source).tile(0, 0, 0);
    assert_eq!(unclustered.features.len(), 2);
}

#[test]
fn tile_ratio_routes_late_responses_to_the_requested_density() {
    let style = r#"{"version":8,"sources":{"s":{"type":"raster","tiles":["/t{ratio}"],"tileSize":512}},"layers":[{"id":"r","type":"raster","source":"s"}]}"#;
    let view = View::tile(0, 0, 0, 512);
    let mut r = Renderer::new(style, view).unwrap();
    assert_eq!(r.needs(), [Resource { url: "/t".into() }]);
    r.set_view(View { pixel_ratio: 1.5, ..view });
    assert_eq!(r.needs(), [Resource { url: "/t@2x".into() }]);
    let red = encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap();
    r.provide("/t", Some(&red));
    assert_eq!(r.needs(), [Resource { url: "/t@2x".into() }]);
    r.provide("/t@2x", Some(&[]));
    r.set_view(View { pixel_ratio: 2., ..view });
    assert!(r.needs().is_empty());
    assert!(r.render().unwrap().iter().all(|&v| v == 0));
    r.set_view(view);
    assert!(r.needs().is_empty());
    assert!(r.render().unwrap().as_chunks::<4>().0.contains(&[255, 0, 0, 255]));
    r.trim_tiles(false);
    assert_eq!(r.needs(), [Resource { url: "/t".into() }]);
    let mut fixed = Renderer::new(&style.replace("{ratio}", ""), view).unwrap();
    fixed.needs();
    fixed.provide("/t", Some(&[]));
    fixed.set_view(View { pixel_ratio: 2., ..view });
    assert!(fixed.needs().is_empty());
}

#[test]
fn a_tilejson_url_is_fetched_beside_inline_tiles() {
    let style = r#"{"version":8,"sources":{"a":{"type":"raster","url":"tj.json","tiles":["inline/{z}/{x}/{y}"]}},"layers":[{"id":"a","type":"raster","source":"a"}]}"#;
    let mut r = Renderer::new(style, View::tile(2, 1, 1, 512)).unwrap();
    let urls = |r: &Renderer| r.needs().into_iter().map(|n| n.url).collect::<Vec<_>>();
    assert_eq!(urls(&r), ["tj.json"]);
    // The document supplies `maxzoom`; the style's `tiles` win over the document's.
    r.provide("tj.json", Some(br#"{"tiles":["doc/{z}/{x}/{y}"],"maxzoom":0}"#));
    assert_eq!(urls(&r), ["inline/0/0/0"]);
    // An empty `url` is no document to fetch.
    let style = style.replace("tj.json", "");
    assert_eq!(urls(&Renderer::new(&style, View::tile(2, 1, 1, 512)).unwrap()), ["inline/2/1/1"]);
}

#[test]
fn an_image_source_without_a_url_requests_nothing() {
    let style = r#"{"version":8,"sources":{"a":{"type":"image","coordinates":[[-10,10],[10,10],[10,-10],[-10,-10]]}},"layers":[{"id":"a","type":"raster","source":"a"}]}"#;
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 64)).unwrap();
    assert!(r.needs().is_empty());
    r.render().unwrap();
}

#[test]
fn tilejson_tile_size_and_encoding() {
    // The TileJSON may carry `tileSize`/`encoding` (e.g. terrarium DEMs); the style wins.
    let tj = serde_json::json!({"tiles": ["t/{z}/{x}/{y}.webp"], "tileSize": 512, "encoding": "terrarium"});
    let resolve = |src| TileJson::resolve(VmSource::from_json(src).tiled().unwrap(), Some(&tj));
    let from_tilejson = resolve(serde_json::json!({"type": "raster-dem", "url": "x"}));
    assert_eq!((from_tilejson.tile_size, from_tilejson.encoding), (512.0, DemEncoding::Terrarium));
    let overridden = resolve(serde_json::json!({"type":"raster-dem", "tileSize": 256, "encoding": "mapbox"}));
    assert_eq!((overridden.tile_size, overridden.encoding), (256.0, DemEncoding::Mapbox));
}

#[test]
fn overlapping_renders_keep_each_others_tiles() {
    // Render 1 is given its tiles, then renders 2.. draw many other tiles meanwhile: with
    // ticket 1 still in progress, its tiles stay; without (oldest = the current ticket, or 0 for
    // none), they are evicted.
    let style = r#"{"version":8,"sources":{"v":{"type":"vector","tiles":["t/{z}/{x}/{y}"]}},"layers":[{"id":"f","type":"fill","source":"v","source-layer":"l"}]}"#;
    let provide_all = |r: &mut Renderer| {
        for need in r.needs() {
            r.provide(&need.url, None);
        }
    };
    for (retain, zero) in [(true, false), (false, false), (false, true)] {
        let mut r = Renderer::new(style, View::tile(3, 0, 0, 512)).unwrap();
        r.set_ticket(1);
        provide_all(&mut r);
        for ticket in 2..20 {
            r.set_view(View::tile(3, ticket as u32 % 8, ticket as u32 / 8 + 2, 512));
            r.set_ticket(ticket);
            provide_all(&mut r);
            let oldest = if retain {
                1
            } else if zero {
                0
            } else {
                ticket
            };
            r.render_retaining(oldest).unwrap();
        }
        r.set_view(View::tile(3, 0, 0, 512));
        r.set_ticket(1);
        assert_eq!(r.needs().is_empty(), retain, "retain {retain}, zero {zero}");
    }
}

#[test]
fn compiled_style_keeps_requests_and_export_selection_independent() {
    let json = r#"{"version":8,"sources":{"v":{"type":"vector","url":"/v"}},
            "layers":[{"id":"a","type":"line","source":"v","source-layer":"roads"}]}"#;
    let style = CompiledStyle::compile(json).unwrap();
    let view = View::tile(0, 0, 0, 128);
    let mut a = Renderer::from_style(&style, view);
    let mut b = Renderer::from_style(&style, view);
    drop(style);
    assert!(Rc::ptr_eq(&a.style, &b.style));
    assert_eq!(a.needs()[0].url, "/v");
    a.provide("/v", None);
    a.set_export_source(Some("v")).unwrap();
    assert!(a.sources["v"].all_layers);
    assert!(!b.sources["v"].all_layers);
    assert_eq!(b.needs()[0].url, "/v");
    b.provide("/v", Some(br#"{"tiles":["/tiles/{z}/{x}/{y}"]}"#));
    assert_eq!(b.needs()[0].url, "/tiles/0/0/0");
}

#[test]
fn providing_a_complete_response_ends_the_previous_partial_transfer() {
    let style = r#"{"version":8,"sources":{"g":{"type":"geojson","data":"/points"}},"layers":[{"id":"p","source":"g","type":"circle"}]}"#;
    let bytes = br#"{"type":"Point","coordinates":[0,0]}"#;
    let view = View::tile(0, 0, 0, 128);
    let mut fresh = Renderer::new(style, view).unwrap();
    assert_eq!(fresh.needs()[0].url, "/points");
    fresh.provide("/points", Some(bytes));
    let expected = fresh.render().unwrap();
    assert!(expected.iter().any(|&b| b != 0));
    for replacement in [None, Some(bytes.as_slice())] {
        let mut r = Renderer::new(style, view).unwrap();
        assert_eq!(r.needs()[0].url, "/points");
        r.provide_part("/points", &bytes[..4], bytes.len());
        assert_eq!(r.needs()[0].url, "/points");
        r.provide("/points", replacement);
        assert!(r.needs().is_empty());
        assert!(!r.parts.contains_key("/points"));
        // A refreshed GeoJSON source requests the same URL again.
        r.set_style(style).unwrap();
        assert_eq!(r.needs()[0].url, "/points");
        for chunk in bytes.chunks(12) {
            r.provide_part("/points", chunk, bytes.len());
        }
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap() == expected, "restart failed, replacement = {}", replacement.is_some());
    }
}

#[test]
fn provide_accepts_tiles_requested_before_a_view_change() {
    let style = r#"{"version":8,"sources":{"v":{"type":"vector","tiles":["/{z}/{x}/{y}"],"maxzoom":2}},"layers":[{"id":"l","type":"line","source":"v","source-layer":"lines"}]}"#;
    let (a, b) = (View::tile(2, 0, 0, 512), View::tile(2, 3, 3, 512));
    let mut renderer = Renderer::new(style, a).unwrap();
    let requested = renderer.needs();
    assert!(!requested.is_empty());
    renderer.set_view(b);
    for r in &requested {
        renderer.provide(&r.url, None);
    }
    renderer.set_view(a);
    assert!(renderer.needs().is_empty());
}

#[test]
fn tile_view_needs_only_its_own_tile() {
    // The edges of about two in five of these views round to just inside a neighboring row.
    let style = r#"{"version":8,"sources":{"v":{"type":"vector","tiles":["/{z}/{x}/{y}"],"maxzoom":14}},
            "layers":[{"id":"l","type":"line","source":"v","source-layer":"l"}]}"#;
    for z in [5u8, 14, 16, 18] {
        let n = 1u32 << z;
        for i in 0..40 {
            let (x, y) = (n / 3 + i % 4, n / 3 + i);
            if y >= n {
                break;
            }
            for size in [256, 512] {
                let r = Renderer::new(style, View::tile(z, x, y, size)).unwrap();
                // A 256 px tile is a quarter of the 512 px tile one zoom level lower.
                let d = z - (z - u8::from(size == 256)).min(14);
                let own = format!("/{}/{}/{}", z - d, x >> d, y >> d);
                let needs: Vec<_> = r.needs().into_iter().map(|n| n.url).collect();
                assert_eq!(needs, [own], "{z}/{x}/{y} at {size}");
            }
        }
    }
}

#[test]
fn margin_fetches_neighbor_tiles_without_moving_camera() {
    let style = r#"{"version":8,"sources":{"v":{"type":"vector","tiles":["/{z}/{x}/{y}"],"maxzoom":2}},"layers":[{"id":"s","type":"symbol","source":"v","source-layer":"points","layout":{"text-field":"label"}}]}"#;
    let view = View::tile(2, 1, 0, 512);
    let plain = Renderer::new(style, view).unwrap();
    let mut padded = Renderer::new(style, View { margin: 32, ..view }).unwrap();
    assert_eq!(plain.transform.center, padded.transform.center);
    assert!(!plain.needs().iter().any(|r| r.url == "/2/2/0"));
    assert!(padded.needs().iter().any(|r| r.url == "/2/2/0"));
    padded.set_max_zoom(20.0);
    assert_eq!(plain.transform.center, padded.transform.center);
}

#[test]
fn zero_length_geojson_line_has_finite_clip_metrics() {
    let style = r#"{"version":8,"sources":{"g":{"type":"geojson","lineMetrics":true,
            "tolerance":0,"data":{"type":"LineString","coordinates":[[0,0],[0,0]]}}},
            "layers":[{"id":"l","type":"line","source":"g"}]}"#;
    let r = Renderer::new(style, View::tile(0, 0, 0, 64)).unwrap();
    let Data::GeoJson { index: g, .. } = &r.sources["g"].data else { unreachable!() };
    let tile = g.tile(0, 0, 0);
    for key in [geojson::CLIP_START, geojson::CLIP_END] {
        assert_eq!(tile.features[0].properties.get(key).unwrap().to_value().as_f64(), Some(0.0));
    }
}

#[test]
fn coverage_limits_geojson_maxzoom_and_tile_size() {
    // GeoJSON maxzoom >= 64 must not overflow shift arithmetic during index construction or rendering.
    let geo_style = r#"{
            "version": 8,
            "sources": {
                "g": {
                    "type": "geojson",
                    "maxzoom": 64,
                    "data": {"type": "Point", "coordinates": [0, 0]}
                }
            },
            "layers": [{"id": "c", "type": "circle", "source": "g"}]
        }"#;
    let mut r = Renderer::new(geo_style, View::tile(0, 0, 0, 64)).unwrap();
    assert_eq!(r.render().unwrap().len(), 64 * 64 * 4);

    // Sub-pixel tileSize falls back to 512 px; z=30 with 256 px tiles on the antimeridian stays
    // clamped to MAX_TILE_ZOOM (30) and covers 4 tiles across both sides of the antimeridian.
    for size in [0.0, 0.5] {
        let src = VmSource::from_json(serde_json::json!({"type":"vector","tiles":["/{z}/{x}/{y}"], "tileSize":size}));
        assert_eq!(TileJson::resolve(src.tiled().unwrap(), None).tile_size, 512.0);
    }

    let tiled_style = r#"{
            "version": 8,
            "sources": {"v": {"type": "vector", "tiles": ["/{z}/{x}/{y}"], "tileSize": 256, "maxzoom": 64}},
            "layers": [{"id": "f", "type": "fill", "source": "v", "source-layer": "l"}]
        }"#;
    let view = View {
        center: [180.0, 0.0],
        zoom: 30.0,
        bearing: 0.0,
        width: 256,
        height: 256,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let mut tr = Renderer::new(tiled_style, view).unwrap();
    tr.set_max_zoom(30.0);
    tr.set_view(view);
    let tiles = tr.covering(&tr.sources["v"]);
    assert_eq!(tiles.len(), 4);
    assert!(tiles.iter().all(|t| t.canonical.z == tile::MAX_TILE_ZOOM));
    assert_eq!(tiles.iter().filter(|t| t.wrap == 0).count(), 2);
    assert_eq!(tiles.iter().filter(|t| t.wrap == 1).count(), 2);
}
