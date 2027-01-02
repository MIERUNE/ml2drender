//! Sources, tile data and requests.

use super::*;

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
fn overzoom_keeps_shared_layers_and_exports() {
    let layers = |tile_size: u32, export: bool| {
        let style = serde_json::json!({
            "version":8, "sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"],"maxzoom":1,"tileSize":tile_size}},
            "layers":[
                {"id":"low","type":"fill","source":"s","source-layer":"land","maxzoom":1.5},
                {"id":"3d","type":"fill-extrusion","source":"s","source-layer":"buildings"},
                {"id":"road","type":"line","source":"s","source-layer":"roads","maxzoom":1.5},
                {"id":"labels","type":"symbol","source":"s","source-layer":"roads","minzoom":1.5}
            ]
        });
        let mut r = Renderer::new(&style.to_string(), View::tile(2, 1, 1, tile_size)).unwrap();
        let src = r.sources.get_mut("s").unwrap();
        src.set_all_layers(export);
        let data =
            ["land", "roads", "buildings"].map(|name| mvt::Layer { name: name.into(), extent: 4096, features: vec![] });
        src.tiled_mut()
            .unwrap()
            .tiles
            .insert(TileId { z: 1, x: 0, y: 0 }, Some(TileData::Vector(std::sync::Arc::new(Vec::from(data).into()))));
        let slice = r
            .tile_layers(&r.sources["s"])
            .into_iter()
            .find(|(rt, _, _)| rt.canonical == TileId { z: 2, x: 1, y: 1 })
            .unwrap()
            .1
            .unwrap();
        let VectorLayers::Overzoom(cache) = &slice else { panic!() };
        let initialized = || cache.layers.iter().filter(|(_, cell)| cell.get().is_some()).count();
        assert_eq!(initialized(), 0);
        assert!(slice.named("missing").is_none());
        assert_eq!(initialized(), 0);
        let before = slice.bytes();
        assert_eq!(initialized(), 0, "weighing a slice must not decode it");
        let roads = slice.named("roads").unwrap();
        assert!(slice.bytes() > before);
        assert!(std::ptr::eq(roads, slice.named("roads").unwrap()));
        assert_eq!(initialized(), 1);
        let names = slice.iter().map(|l| l.name.clone()).collect::<Vec<_>>();
        assert_eq!(initialized(), names.len());
        names
    };
    // The synthetic parent already contains every layer, including ones
    // without a consumer. Only the low-zoom land fill expires at z2.
    assert_eq!(layers(512, false), ["roads", "buildings"]);
    assert_eq!(layers(256, false), ["land", "roads", "buildings"]);
    assert_eq!(layers(512, true), ["land", "roads", "buildings"]);
}

#[test]
fn overzoom_slices_are_shared_but_sources_and_children_are_distinct() {
    let style = r#"{"version":8,"sources":{"a":{"type":"vector","tiles":["/a/{z}/{x}/{y}"],"maxzoom":1},"b":{"type":"vector","tiles":["/b/{z}/{x}/{y}"],"maxzoom":1}},"layers":[]}"#;
    let view = View { width: 1024, tiled: false, ..View::tile(2, 1, 1, 512) };
    let mut renderer = Renderer::new(style, view).unwrap();
    let parent = TileId { z: 1, x: 0, y: 0 };
    let child = TileId { z: 2, x: 1, y: 1 };
    for (id, x) in [("a", 3072), ("b", 2560)] {
        let layer = mvt::Layer {
            name: "points".into(),
            extent: 4096,
            features: vec![mvt::Feature {
                id: None,
                ty: mvt::GeomType::Point,
                properties: Default::default(),
                geometry: mvt::Geometry::from_paths(vec![vec![[x, 3072]]]),
            }],
        };
        renderer
            .sources
            .get_mut(id)
            .unwrap()
            .tiled_mut()
            .unwrap()
            .tiles
            .insert(parent, Some(TileData::Vector(std::sync::Arc::new(vec![layer].into()))));
    }
    let layers = |id: &str, tile: TileId| {
        renderer
            .tile_layers(&renderer.sources[id])
            .into_iter()
            .find(|(t, _, _)| t.canonical == tile)
            .unwrap()
            .1
            .unwrap()
    };
    let a = layers("a", child);
    assert!(a.shares_storage(&layers("a", child)));
    assert_eq!(a.iter().next().unwrap().features[0].geometry.to_vec(), vec![vec![[4096, 4096]]]);
    let b = layers("b", child);
    assert!(!a.shares_storage(&b));
    assert_eq!(b.iter().next().unwrap().features[0].geometry.to_vec(), vec![vec![[2048, 4096]]]);

    // A sibling uses the same parent but needs its own clipping and coordinates.
    let sibling = layers("a", TileId { z: 2, x: 0, y: 1 });
    assert!(!a.shares_storage(&sibling));
    assert!(sibling.iter().next().unwrap().features.is_empty());

    // Once zoom is clamped to the source zoom, use the original decoded tile.
    renderer.set_max_zoom(1.0);
    let unsliced = renderer
        .tile_layers(&renderer.sources["a"])
        .into_iter()
        .find(|(t, _, _)| t.canonical == parent)
        .unwrap()
        .1
        .unwrap();
    assert_eq!(unsliced.iter().next().unwrap().features[0].geometry.to_vec(), vec![vec![[3072, 3072]]]);
}

#[test]
fn overzoom_evicts_children_without_refetching_their_parent() {
    let style = r#"{"version":8,"sources":{"s":{"type":"vector","tiles":["/s/{z}/{x}/{y}"],"maxzoom":0}},"layers":[{"type":"line","id":"l","source":"s","source-layer":"lines","paint":{"line-width":32}}]}"#;
    let bytes = mvt::encode(&[mvt::Layer {
        name: "lines".into(),
        extent: 4096,
        features: vec![mvt::Feature {
            id: None,
            ty: mvt::GeomType::LineString,
            properties: Default::default(),
            geometry: mvt::Geometry::from_paths(vec![vec![[128, 512], [896, 512]]]),
        }],
    }]);
    let view = |i: u32| View { pixel_ratio: 0.125, ..View::tile(2, i % 4, i / 4, 512) };
    let mut renderer = Renderer::new(style, view(0)).unwrap();
    for need in renderer.needs() {
        renderer.provide(&need.url, Some(&bytes));
    }
    renderer.set_ticket(1);
    let first = renderer.render().unwrap();
    assert!(first.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
    for i in 1..16 {
        renderer.set_view(view(i));
        renderer.set_ticket(u64::from(i) + 1);
        renderer.render_retaining(1).unwrap();
    }
    // Keep slices needed by overlapping renders until the oldest ticket advances.
    let src = &renderer.sources["s"];
    assert!(src.slice_last_used().unwrap().borrow().len() > MAX_CACHED_TILES);
    renderer.render().unwrap();
    let src = &renderer.sources["s"];
    assert_eq!(src.tiles().unwrap().len(), 1);
    assert!(src.vector_layers().unwrap().borrow().len() <= MAX_CACHED_TILES);
    assert!(src.buckets().unwrap().borrow().len() <= MAX_CACHED_TILES);
    assert!(!src.slice_last_used().unwrap().borrow().keys().any(|(_, tile)| *tile == TileId { z: 2, x: 0, y: 0 }));
    renderer.set_view(view(0));
    assert!(renderer.needs().is_empty());
    assert_eq!(renderer.render().unwrap(), first);

    // A single new slice must also evict the oldest unpinned child.
    let src = &renderer.sources["s"];
    assert_eq!(src.slice_last_used().unwrap().borrow().len(), MAX_CACHED_TILES);
    assert!(src.vector_layers().unwrap().borrow().len() <= MAX_CACHED_TILES);
    assert!(src.buckets().unwrap().borrow().len() <= MAX_CACHED_TILES);

    renderer.trim_tiles(true);
    let src = &renderer.sources["s"];
    assert_eq!(src.tiles().unwrap().len(), 1);
    assert!(src.vector_layers().unwrap().borrow().is_empty());
    assert!(src.buckets().unwrap().borrow().is_empty());
    assert!(src.slice_last_used().unwrap().borrow().is_empty());
    assert_eq!(renderer.render().unwrap(), first);
    renderer.trim_tiles(false);
    assert!(renderer.sources["s"].tiles().unwrap().is_empty());
    assert!(!renderer.needs().is_empty());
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
fn host_pixels_replace_only_color_decoding() {
    let rgba = [200, 30, 40, 128, 0, 40, 110, 255].repeat(8);
    let png = encode_png(&rgba, 4, 4).unwrap();
    let render = |style: &str, deliver: &dyn Fn(&mut Renderer, &str)| {
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 64)).unwrap();
        for url in r.needs() {
            deliver(&mut r, &url.url);
        }
        assert!(r.needs().is_empty());
        r.render().unwrap()
    };
    let raster = r#"{"version":8,"sources":{"s":{"type":"raster","tiles":["/t"],"tileSize":512}},"layers":[{"id":"r","type":"raster","source":"s"}]}"#;
    let image = r#"{"version":8,"sources":{"s":{"type":"image","url":"/t","coordinates":[[-90,60],[90,60],[90,-60],[-90,-60]]}},"layers":[{"id":"r","type":"raster","source":"s"}]}"#;
    for style in [raster, image] {
        let expected = render(style, &|r, url| r.provide(url, Some(&png)));
        assert!(expected.iter().any(|&x| x != 0));
        // The bytes are not an image, so a match proves that the pixels were used.
        let pixels = render(style, &|r, url| {
            assert!(r.wants_pixels(url));
            assert!(!r.wants_pixels("/other"));
            r.provide_decoded(url, b"?", 4, 4, &rgba);
            assert!(!r.wants_pixels(url));
        });
        assert_eq!(pixels, expected);
        for (w, h) in [(0, 4), (4, 5), (usize::MAX, 4)] {
            assert_eq!(render(style, &|r, url| r.provide_decoded(url, &png, w, h, &rgba)), expected);
        }
    }
    let dem = r#"{"version":8,"sources":{"s":{"type":"raster-dem","tiles":["/t"]}},"layers":[{"id":"h","type":"hillshade","source":"s"}]}"#;
    let height_rgba: Vec<u8> = (0..64u8).flat_map(|i| [1, i * 3, i, 255]).collect();
    let heights_png = encode_png(&height_rgba, 8, 8).unwrap();
    let heights_webp = encode_webp(&height_rgba, 8, 8).unwrap();
    assert!(is_simple_lossless_webp(&heights_webp));
    let expected = render(dem, &|r, url| r.provide(url, Some(&heights_png)));
    // PNG DEM ignores host pixels and decodes from bytes.
    let from_png = render(dem, &|r, url| {
        assert!(!r.wants_pixels(url));
        assert!(r.wants_dem_pixels(url));
        r.provide_decoded(url, &heights_png, 4, 4, &rgba);
        assert!(!r.wants_dem_pixels(url));
    });
    assert_eq!(from_png, expected);
    // Simple lossless WebP (VP8L) DEM uses host-decoded RGBA pixels directly.
    let fake_vp8l_header = b"RIFF\x10\x00\x00\x00WEBPVP8L\x00\x00\x00\x00";
    let from_vp8l_pixels = render(dem, &|r, url| {
        assert!(r.wants_dem_pixels(url));
        r.provide_decoded(url, fake_vp8l_header, 8, 8, &height_rgba);
    });
    assert_eq!(from_vp8l_pixels, expected);
    // Wrong dimensions (non-square) on VP8L DEM fall back to decoding the WebP bytes.
    let from_vp8l_fallback = render(dem, &|r, url| {
        r.provide_decoded(url, &heights_webp, 4, 8, &[0u8; 4 * 8 * 4]);
    });
    assert_eq!(from_vp8l_fallback, expected);
}

#[test]
fn tile_ratio_routes_late_responses_to_the_requested_density() {
    let style = r#"{"version":8,"sources":{"s":{"type":"raster","tiles":["/t{ratio}"],"tileSize":512}},"layers":[{"id":"r","type":"raster","source":"s"}]}"#;
    let view = View::tile(0, 0, 0, 512);
    let mut r = Renderer::new(style, view).unwrap();
    assert_eq!(r.needs(), [Resource { url: "/t".into() }]);
    r.set_view(View { pixel_ratio: 1.5, ..view });
    assert_eq!(r.needs(), [Resource { url: "/t@2x".into() }]);
    assert!(r.progressive_needs().1.is_empty(), "the pending 1x tile cannot fill a 2x gap");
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
fn geojson_points_without_meshes_count_toward_eviction() {
    let style = serde_json::json!({
        "version": 8, "sources": {"g": {"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
        "layers": [{"id":"dots","source":"g","type":"circle"}]
    });
    let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 256)).unwrap();
    r.render().unwrap();
    let src = r.sources.get_mut("g").unwrap();
    let bytes = src.cached_bytes();
    assert!(bytes >= size_of::<mvt::Feature>());
    let id = TileId { z: 0, x: 0, y: 0 };
    assert_eq!(src.evict_entry(source::EvictEntry::GeoJson(id)), bytes);
    assert_eq!(src.cached_bytes(), 0);
}

#[test]
fn extrusion_only_attribution_follows_supported_views() {
    let mut style = serde_json::json!({
        "version": 8,
        "sources": {"s":{"type":"vector","tiles":["/{z}/{x}/{y}"],"attribution":"Survey"}},
        "layers": [{"id":"roofs","type":"fill-extrusion","source":"s","source-layer":"buildings",
            "paint":{"fill-extrusion-height":15}}]
    });
    let view = View::tile(2, 1, 1, 512);
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    // Resource discovery runs before the host chooses a CPU render or a GPU frame.
    if cfg!(any(feature = "cpu-extrusion", feature = "gpu-prototype")) {
        assert_eq!(r.attributions(), [Attribution { source: "s", html: "Survey" }]);
        assert!(!r.needs().is_empty());
    } else {
        assert!(r.attributions().is_empty());
        assert!(r.needs().is_empty());
    }
    style["projection"] = serde_json::json!({"type":"globe"});
    r.set_style(&style.to_string()).unwrap();
    // Only WebGPU frames draw buildings on a globe.
    assert_eq!(r.attributions().is_empty(), !cfg!(feature = "gpu-prototype"));
    assert_eq!(r.needs().is_empty(), !cfg!(feature = "gpu-prototype"));
}

#[test]
fn attributions_follow_visible_layers_and_tilejson_refresh() {
    let style = serde_json::json!({
        "version": 8,
        "state": {"show": {"default": "visible"}},
        "sources": {
            "a": {"type":"raster","url":"meta","attribution":"style"},
            "b": {"type":"raster","url":"meta"},
            "empty": {"type":"raster","url":"meta","attribution":""},
            "hidden": {"type":"raster","tiles":["unused"],"attribution":"hidden"},
            "g": {"type":"geojson","data":{"type":"Point","coordinates":[0,0]},"attribution":"style"}
        },
        "layers": [
            {"id":"off","type":"raster","source":"hidden","layout":{"visibility":"none"}},
            {"id":"later","type":"raster","source":"a","minzoom":8},
            {"id":"first","type":"raster","source":"b","layout":{"visibility":["global-state","show"]}},
            {"id":"point","type":"circle","source":"g"},
            {"id":"second","type":"raster","source":"a"},
            {"id":"repeat","type":"raster","source":"a"},
            {"id":"empty","type":"raster","source":"empty"}
        ]
    })
    .to_string();
    let mut r = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
    assert_eq!(r.needs(), [Resource { url: "meta".into() }]);
    r.provide("meta", Some(br#"{"tiles":["tile"],"attribution":" <b>original</b> "}"#));
    r.needs();
    r.provide("tile", None);
    r.render().unwrap();
    let expected = [
        Attribution { source: "b", html: " <b>original</b> " },
        Attribution { source: "g", html: "style" },
        Attribution { source: "a", html: "style" },
    ];
    assert_eq!(r.attributions(), expected);
    r.set_style(&style).unwrap();
    assert!(r.needs().is_empty());
    assert_eq!(r.attributions(), expected);
    r.expire();
    r.provide("meta", Some(br#"{"tiles":["tile"],"attribution":"updated"}"#));
    assert!(r.needs().is_empty());
    assert_eq!(r.attributions()[0], Attribution { source: "b", html: "updated" });
    r.set_global_state_json(Some(r#"{"show":"none"}"#)).unwrap();
    assert_eq!(r.attributions(), expected[1..]);
    r.set_global_state_json(None).unwrap();
    r.expire();
    r.provide("meta", None);
    // A failed refresh drops the document, leaving only the style credits.
    assert_eq!(r.attributions(), expected[1..]);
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
    let resolve = |src| TileJson::resolve(VmSource::from_json(src).tiled().unwrap(), Some(&tj)).0;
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
fn a_stalled_render_keeps_only_its_own_tiles() {
    // Render 1 waits for one of its tiles while renders 2.. finish. Tile 3/0/0 is also in render 2's
    // view, whose request delivers it.
    let style = r#"{"version":8,"sources":{"v":{"type":"vector","tiles":["t/{z}/{x}/{y}"]}},"layers":[{"id":"f","type":"fill","source":"v","source-layer":"l"}]}"#;
    let urls = |r: &Renderer| r.needs().into_iter().map(|n| n.url.to_string()).collect::<Vec<_>>();
    let wide = View { width: 1024, ..View::tile(3, 0, 0, 512) };
    let mut r = Renderer::new(style, wide).unwrap();
    r.set_ticket(1);
    let waiting = urls(&r);
    assert!(waiting.len() > 1 && waiting.contains(&"t/3/0/0".to_string()), "{waiting:?}");
    for ticket in 2..40 {
        let i = ticket as u32 - 2;
        r.set_view(View::tile(3, i % 8, i / 8, 512));
        r.set_ticket(ticket);
        for url in urls(&r) {
            r.provide(&url, None);
        }
        r.render_retaining(1).unwrap();
        r.end_ticket(ticket);
        // A late delivery for a render that is over does not bring its protection back.
        r.set_ticket(ticket);
    }
    let kept = r.sources["v"].tiles().unwrap();
    assert!(kept.len() <= MAX_CACHED_TILES + waiting.len() + 1, "{}", kept.len());
    r.set_view(wide);
    r.set_ticket(1);
    assert!(!urls(&r).contains(&"t/3/0/0".to_string()), "a tile of the stalled render was dropped");
    for url in urls(&r) {
        r.provide(&url, None);
    }
    r.render_retaining(1).unwrap();
    r.end_ticket(1);
    r.set_view(View::tile(3, 7, 7, 512));
    r.set_ticket(40);
    for url in urls(&r) {
        r.provide(&url, None);
    }
    r.render_retaining(40).unwrap();
    assert!(r.sources["v"].tiles().unwrap().len() <= MAX_CACHED_TILES);
    assert!(r.ended_tickets.is_empty());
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
    assert!(Arc::ptr_eq(&a.style, &b.style));
    assert_eq!(a.needs()[0].url, "/v");
    a.provide("/v", None);
    a.set_export_source(Some("v")).unwrap();
    assert!(a.sources["v"].all_layers());
    assert!(!b.sources["v"].all_layers());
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
        assert_eq!(TileJson::resolve(src.tiled().unwrap(), None).0.tile_size, 512.0);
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

#[test]
fn unreadable_resources_are_reported_once_and_drawn_as_before() {
    let html = b"\n<!doctype html><title>Sign in</title>" as &[u8];
    let style = |source: serde_json::Value, layer: serde_json::Value| {
        let mut layer = layer;
        layer["id"] = "l".into();
        layer["source"] = "s".into();
        serde_json::json!({
            "version": 8, "sprite": "sprite", "glyphs": "glyphs/{fontstack}/{range}",
            "sources": { "s": source }, "layers": [layer]
        })
        .to_string()
    };
    let tiles = |kind: &str| serde_json::json!({ "type": kind, "tiles": ["t/{z}/{x}/{y}"], "tileSize": 512 });
    let fill = serde_json::json!({ "type": "fill", "source-layer": "a" });
    let point = serde_json::json!({ "type": "geojson", "data": { "type": "Point", "coordinates": [0, 0] } });
    let text = serde_json::json!({ "type": "symbol", "layout": { "text-field": "A", "text-font": ["F"] } });
    let icon = serde_json::json!({ "type": "symbol", "layout": { "icon-image": "x" } });
    let corners = [[-90, 45], [90, 45], [90, -45], [-90, -45]];
    let cases: Vec<(&str, String, &[u8])> = vec![
        ("vector", style(tiles("vector"), fill.clone()), b"not a tile"),
        ("raster", style(tiles("raster"), serde_json::json!({ "type": "raster" })), b"not an image"),
        ("raster-dem", style(tiles("raster-dem"), serde_json::json!({ "type": "hillshade" })), b"not an image"),
        ("tilejson", style(serde_json::json!({ "type": "vector", "url": "t.json" }), fill), b"{\"error\":\"no\"}"),
        (
            "geojson",
            style(serde_json::json!({ "type": "geojson", "data": "g" }), serde_json::json!({ "type": "fill" })),
            b"{\"error\":\"no\"}",
        ),
        (
            "image",
            style(
                serde_json::json!({ "type": "image", "url": "i", "coordinates": corners }),
                serde_json::json!({ "type": "raster" }),
            ),
            b"not an image",
        ),
        ("sprite", style(point.clone(), icon), b"\x00"),
        ("glyphs", style(point, text), b"not glyphs"),
    ];
    let draw = |style: &str, kind: &str, body: Option<&[u8]>| {
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 64)).unwrap();
        let mut found = vec![];
        for _ in 0..4 {
            for need in r.needs() {
                let tested = match kind {
                    "sprite" | "glyphs" => need.url.starts_with(kind),
                    _ => !need.url.starts_with("sprite"),
                };
                r.provide(&need.url, body.filter(|_| tested));
                let failures = r.take_failures();
                assert!(failures.iter().all(|f| f.url == need.url && f.message.contains(&need.url)));
                assert!(r.take_failures().is_empty(), "each failure is taken once");
                found.extend(failures);
            }
        }
        (r.render().unwrap(), found)
    };
    for (kind, style, garbage) in cases {
        let (missing, none) = draw(&style, kind, None);
        assert_eq!(none, [], "{kind}: a missing resource is not a failure");
        for body in [html, garbage] {
            let (pixels, found) = draw(&style, kind, Some(body));
            assert!(!found.is_empty() && found.iter().all(|f| f.kind == kind), "{kind}: {found:?}");
            assert_eq!(found[0].message.contains("HTML"), body == html, "{found:?}");
            assert!(pixels == missing, "{kind}");
        }
    }
    // Empty bodies are valid: no features, a transparent tile, no glyphs.
    for kind in ["vector", "raster"] {
        let layer = serde_json::json!({ "type": if kind == "vector" { "fill" } else { kind }, "source-layer": "a" });
        assert_eq!(draw(&style(tiles(kind), layer), kind, Some(b"")).1, []);
    }

    // A host that never asks for the failures keeps a bounded number of them.
    let raster = style(tiles("raster"), serde_json::json!({ "type": "raster" }));
    let mut r = Renderer::new(&raster, View { width: 8192, height: 8192, ..View::tile(5, 16, 16, 512) }).unwrap();
    for _ in 0..2 {
        for need in r.needs() {
            r.provide(&need.url, Some(html));
        }
    }
    assert_eq!(r.take_failures().len(), 100);
}
