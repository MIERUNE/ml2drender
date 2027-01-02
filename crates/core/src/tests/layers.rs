//! Painting of the other layer types.

use super::*;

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
fn null_patterns_leave_solid_paint_intact() {
    let mut style = serde_json::json!({"version":8,"sources":{"s":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[-40,-40],[40,-40],[40,40],[-40,40],[-40,-40]]]}}},"layers":[
      {"id":"b","type":"background","paint":{"background-color":"red"}},
      {"id":"f","type":"fill","source":"s","paint":{"fill-color":"blue"}},
      {"id":"l","type":"line","source":"s","paint":{"line-color":"green","line-width":4}}
    ]});
    let draw =
        |s: &serde_json::Value| Renderer::new(&s.to_string(), View::tile(0, 0, 0, 512)).unwrap().render().unwrap();
    let pixels = draw(&style);
    for (i, key) in [
        (0, "background-pattern"),
        (1, "fill-pattern"),
        (1, "fill-outline-color"),
        (2, "line-gradient"),
        (2, "line-pattern"),
    ] {
        style["layers"][i]["paint"][key] = serde_json::Value::Null;
        assert!(draw(&style) == pixels, "{key}");
    }
    style["layers"][2]["paint"] = serde_json::json!({"line-width":0,"line-gap-width":4});
    let zero = draw(&style);
    style["layers"].as_array_mut().unwrap().pop();
    assert!(draw(&style) == zero);
}

#[test]
fn zero_exaggeration_leaves_the_background_untouched() {
    let png = encode_png(&[1, 2, 3, 255].repeat(64 * 64), 64, 64).unwrap();
    for method in ["basic", "multidirectional", "standard", "combined", "igor"] {
        let style = serde_json::json!({"version":8,"sources":{"d":{"type":"raster-dem","tileSize":64,"tiles":["/d"]}},
            "layers":[{"id":"h","type":"hillshade","source":"d","paint":{"hillshade-method":method,"hillshade-exaggeration":0}}]});
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 64)).unwrap();
        for req in r.needs() {
            r.provide(&req.url, Some(&png));
        }
        assert!(r.render().unwrap().iter().all(|&b| b == 0), "{method}");
    }
}

#[test]
fn hillshade_requests_dem_and_renders_with_margin() {
    let style = r##"{"version":8,"sources":{"dem":{"type":"raster-dem","tiles":["/dem/{z}/{x}/{y}.png"],"tileSize":64,"maxzoom":10}},"layers":[{"id":"bg","type":"background","paint":{"background-color":"white"}},{"id":"shade","type":"hillshade","source":"dem"}]}"##;
    // A curved elevation surface must produce visible, varying shading. This exercises
    // the entire source/provide/draw path, rather than only the DEM slope calculation.
    let data: Vec<u8> = (0..64)
        .flat_map(|_| {
            (0..64).flat_map(|x| {
                let elevation = (x as f64 / 63.0 * std::f64::consts::PI).sin() * 4000.0;
                let packed = ((elevation + 10000.0) * 10.0).round() as u32;
                [(packed >> 16) as u8, (packed >> 8) as u8, packed as u8, 255]
            })
        })
        .collect();
    let png = encode_png(&data, 64, 64).unwrap();
    for margin in [0, 8] {
        let view = View { margin, ..View::tile(10, 512, 512, 64) };
        let mut renderer = Renderer::new(style, view).unwrap();
        assert!(!renderer.needs().is_empty(), "DEM tiles must be requested");
        for resource in renderer.needs() {
            renderer.provide(&resource.url, Some(&png));
        }
        assert!(renderer.needs().is_empty());
        let rgba = renderer.render().unwrap();
        assert_eq!(rgba.len(), 64 * 64 * 4);
        let center_row = &rgba[32 * 64 * 4..33 * 64 * 4];
        assert!(
            center_row.as_chunks::<4>().0.iter().any(|p| *p != [255; 4]),
            "Hillshade must change the white background"
        );
        assert!(
            center_row.as_chunks::<4>().0.iter().any(|p| p != &center_row[..4]),
            "A curved DEM must have varying shading"
        );
    }
}

#[test]
fn background_only() {
    let style = r##"{"version":8,"sources":{},"layers":[{"id":"bg","type":"background","paint":{"background-color":"#ff0000"}}]}"##;
    let mut r = Renderer::new(
        style,
        View {
            center: [0.0, 0.0],
            zoom: 0.0,
            bearing: 0.0,
            width: 4,
            height: 4,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        },
    )
    .unwrap();
    assert!(r.needs().is_empty());
    let px = r.render().unwrap();
    assert_eq!(&px[..4], &[255, 0, 0, 255]);
}

#[test]
fn solid_background_matches_normal_pass_under_translucent_layers() {
    let mut style = serde_json::json!({
        "version": 8,
        "sources": {"g":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
        "layers": [
            {"id":"base","type":"background","paint":{"background-color":"#123456"}},
            {"id":"wash","type":"background","paint":{"background-opacity":0.4}},
            {"id":"dot","type":"circle","source":"g","paint":{"circle-radius":12,"circle-opacity":0.6,"circle-color":"red"}}
        ]
    });
    let render = |style: &serde_json::Value| {
        let view =
            View { center: [0.0, 0.0], width: 64, height: 64, zoom: 2.0, bearing: 23.0, ..View::tile(0, 0, 0, 512) };
        Renderer::new(&style.to_string(), view).unwrap().render().unwrap()
    };
    let solid = render(&style);
    let pixels = solid.as_chunks::<4>().0;
    assert!(pixels.iter().all(|p| p[3] == 255));
    assert_ne!(pixels[0], pixels[32 * 64 + 32]);
    // A hidden first layer forces the ordinary background draw.
    style["layers"].as_array_mut().unwrap().insert(
        0,
        serde_json::json!({
            "id":"hidden","type":"background","layout":{"visibility":"none"}
        }),
    );
    assert_eq!(solid, render(&style));
}

#[test]
fn opaque_depth_budget_preserves_painter_order() {
    use serde_json::json;
    // A clear at layer zero takes no depth. The hidden second layer can
    // disable the entire opaque pass for the reference renderer.
    for count in [1, 254, 255, 256, 300] {
        let mut layers = vec![
            json!({"id":"base","type":"background","paint":{"background-color":"white"}}),
            json!({"id":"stop","type":"fill","source":"g","layout":{"visibility":"none"}}),
        ];
        for i in 0..count {
            // Lower layers still show on the left when the depth budget runs out.
            let x = if i == 0 {
                -14
            } else if i == 1 {
                -7
            } else {
                6
            };
            let color = if i == 0 {
                "red"
            } else if i == 1 {
                "blue"
            } else {
                "green"
            };
            layers.push(json!({
                "id":format!("solid{i}"),"type":"fill","source":"g",
                "paint":{"fill-color":color,"fill-translate":[x,0]}
            }));
            if i % 3 == 0 {
                layers.push(json!({
                    "id":format!("wash{i}"),"type":"fill","source":"g",
                    "paint":{"fill-color":"purple","fill-opacity":0.1}
                }));
            }
        }
        let mut style = json!({
            "version":8, "layers":layers,
            "sources":{"g":{"type":"geojson","data":{"type":"Polygon",
                "coordinates":[[[-60,-55],[65,-35],[60,55],[-60,55],[-60,-55]]]}}}
        });
        let mut render = |blend| {
            style["layers"][1]["paint"] = json!({"fill-layer-blend":blend});
            let mut renderer = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 64)).unwrap();
            assert_eq!(renderer.layer_blend(&renderer.style.layers[1]).in_shader(), blend == "multiply");
            renderer.render().unwrap()
        };
        let pixels = render("normal");
        assert!(pixels.as_chunks::<4>().0.contains(&[255, 0, 0, 255]));
        let reference = render("multiply");
        assert!(pixels == reference, "opaque layers: {count}");
    }
}

#[test]
fn overlapping_fills_match_with_and_without_opaque_pass() {
    use serde_json::json;

    // A hidden shader-blended layer cuts off the opaque pass without
    // drawing any pixels. Compare every opacity combination in style order.
    for flags in 0..16 {
        let mut layers = vec![json!({
            "id": "cutoff", "type": "fill", "source": "g", "layout": {"visibility": "none"}
        })];
        for (i, c) in ["red", "green", "blue", "yellow"].iter().enumerate() {
            let opacity = if flags & (1 << i) == 0 { 1.0 } else { 0.5 };
            let mut paint = json!({
                "fill-color": c, "fill-opacity": opacity, "fill-translate": [8 * i, 6 * i]
            });
            if i == 1 {
                paint["fill-outline-color"] = json!("black");
            }
            layers.push(json!({"id":i.to_string(),"type":"fill","source":"g","paint":paint}));
        }
        let mut style = json!({
            "version": 8,
            "sources": {"g": {"type": "geojson", "data": {
                "type": "Polygon",
                "coordinates": [[[-85,-50],[70,-40],[65,65],[-85,50],[-85,-50]]]
            }}},
            "layers": layers
        });
        for bearing in [0., 17.] {
            let mut render = |blend| {
                style["layers"][0]["paint"] = json!({"fill-layer-blend":blend});
                let mut r = Renderer::new(&style.to_string(), View { bearing, ..View::tile(0, 0, 0, 128) }).unwrap();
                assert_eq!(r.layer_blend(&r.style.layers[0]).in_shader(), blend == "multiply");
                r.render().unwrap()
            };
            let a = render("normal");
            let b = render("multiply");
            assert!(a.iter().any(|&v| v != 0));
            assert!(a == b, "flags {flags} bearing {bearing}");
        }
    }
}

#[test]
fn opaque_cover_skips_hidden_fill_buckets_but_preserves_queries() {
    use serde_json::json;

    let source = json!({"type": "geojson", "maxzoom": 2, "data": {
        "type": "Polygon", "coordinates": [[[-179,-80],[179,-80],[179,80],[-179,80],[-179,-80]]]
    }});
    let style = json!({
        "version": 8, "sources": {"base": source, "cover": source},
        "layers": [
            {"id":"base", "type":"fill", "source":"base", "paint":{"fill-color":"red"}},
            {"id":"cover", "type":"fill", "source":"cover", "paint":{"fill-color":"blue"}}
        ]
    });
    let view = View::tile(2, 1, 1, 512);
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    let has_bucket = |r: &Renderer| {
        let key = render::BucketKey::Geometry { layout: r.style.layers[0].layout_group_index(), crs: None, copy: 0 };
        r.sources["base"].buckets().unwrap().borrow().values().any(|b| b.borrow().contains_key(&key))
    };
    let pixels = r.render().unwrap();
    assert!(pixels.as_chunks::<4>().0.iter().all(|p| *p == [0, 0, 255, 255]));
    assert!(!has_bucket(&r));
    r.enable_feature_queries();
    let (queried, _) = r.render_frame(0, None).unwrap();
    assert!(pixels == queried);
    assert!(has_bucket(&r));
    let index = r.take_feature_index().unwrap();
    let hits = index.query_json(r#"{"bounds":[256,256,256,256]}"#).unwrap();
    let hits: Vec<serde_json::Value> = serde_json::from_str(&hits).unwrap();
    assert!(hits.iter().any(|hit| hit["layer"] == "base"));
}

#[test]
fn margin_builds_no_fill_or_line_buckets_for_tiles_with_no_pixel_inside() {
    // A polygon over the whole world, drawn as fill and line (and circles, which are not clipped
    // to tiles): the tiles read only for the margin get no fill or line buckets, and the
    // image is the same as without a margin.
    let style = r##"{"version":8,"sources":{"g":{"type":"geojson","maxzoom":2,"data":{"type":"Feature","properties":{},"geometry":{"type":"Polygon","coordinates":[[[-179,-80],[179,-80],[179,80],[-179,80],[-179,-80]]]}}}},"layers":[{"id":"f","type":"fill","source":"g","paint":{"fill-color":"rgba(200,0,0,0.5)","fill-outline-color":"#000"}},{"id":"l","type":"line","source":"g","paint":{"line-width":4}},{"id":"c","type":"circle","source":"g"}]}"##;
    let view = View::tile(2, 1, 1, 512);
    let render = |margin| {
        let mut r = Renderer::new(style, View { margin, ..view }).unwrap();
        assert!(r.needs().is_empty());
        let rgba = r.render().unwrap();
        let draw_keys = [0, 1].map(|i| render::BucketKey::Geometry {
            layout: r.style.layers[i].layout_group_index(),
            crs: None,
            copy: 0,
        });
        let buckets: Vec<_> = r.sources["g"]
            .buckets()
            .unwrap()
            .borrow()
            .iter()
            .map(|((_, canonical, _), b)| {
                let cache = b.borrow();
                (*canonical, draw_keys.map(|key| cache.contains_key(&key)))
            })
            .collect();
        (rgba, buckets)
    };
    let (plain, _) = render(0);
    let (padded, buckets) = render(32);
    assert_eq!(plain, padded);
    // The view's own tile; the others have pixels only in the margin.
    let inside = TileId { z: 2, x: 1, y: 1 };
    assert!(buckets.len() > 1, "the margin reads the neighboring tiles");
    for (tile, present) in buckets {
        assert_eq!(present, [tile == inside; 2], "{tile:?}");
    }
}

#[test]
fn rounded_fills_share_layout_but_keep_distinct_geometry() {
    let style = r#"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Polygon",
            "coordinates":[[[-90,60],[90,60],[90,-60],[-90,-60],[-90,60]]]}}},
            "layers":[
                {"id":"base","source":"g","type":"fill","paint":{"fill-color":"red"}},
                {"id":"rounded","source":"g","type":"fill","paint":{"fill-color":"blue",
                    "fill-rounded-corner-distance":["step",["zoom"],5000000,0.5,0]}}
            ]}"#;
    let view = View { zoom: 0.75, tiled: false, ..View::tile(0, 0, 0, 512) };
    let mut r = Renderer::new(style, view).unwrap();
    assert_eq!(r.style.layers[0].layout_group_index(), r.style.layers[1].layout_group_index());
    let pixels = r.render().unwrap();
    let pixel = |x: usize, y: usize| &pixels[(512 * y + x) * 4..][..4];
    // The tile is still at z0. The blue layer cuts away its corner, revealing red.
    assert_eq!(pixel(48, 82), &[255, 0, 0, 255]);
    assert_eq!(pixel(256, 256), &[0, 0, 255, 255]);
    r.set_keep_buckets(false);
    assert!(r.render().unwrap() == pixels);
    assert!(r.sources["g"].buckets().unwrap().borrow().values().all(|b| b.borrow().is_empty()));
}

#[test]
fn dashed_line_ramping_from_zero_preserves_opaque_background() {
    let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"LineString","coordinates":[[-45,0],[45,0]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"line","source":"g","type":"line","paint":{"line-color":"#000","line-dasharray":[0.2,8],
            "line-width":["interpolate",["exponential",1.4],["zoom"],0.5,0,1,3]}}]}"##;
    let mut view = View::tile(0, 0, 0, 512);
    view.tiled = false;
    view.zoom = 0.99;
    let mut r = Renderer::new(style, view).unwrap();
    let image = r.render().unwrap();
    let pixels = image.as_chunks::<4>().0;
    assert!(pixels.iter().all(|p| p[3] == 255));
    assert!(pixels.iter().any(|p| p[0] < 240));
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
fn line_metrics_leave_dashes_in_units_of_the_line_width() {
    use serde_json::json;
    let draw = |metrics: bool, coordinates: J, zoom: f64, center: [f64; 2], gradient: bool| {
        let mut paint = json!({"line-width":8,"line-dasharray":[2,2]});
        if gradient {
            paint["line-gradient"] = json!(["interpolate", ["linear"], ["line-progress"], 0, "#000", 1, "#000"]);
        }
        let style = json!({"version":8,"sources":{"g":{"type":"geojson","lineMetrics":metrics,
            "data":{"type":"LineString","coordinates":coordinates}}},
            "layers":[{"id":"l","type":"line","source":"g","paint":paint}]});
        let view = View { center, zoom, width: 512, height: 64, ..View::tile(0, 0, 0, 512) };
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        r.render().unwrap()
    };
    // Within one tile a line has the same dashes with and without metrics.
    let line = || json!([[-120, 0], [100, 0]]);
    let plain = draw(false, line(), 0.0, [0.0, 0.0], false);
    assert!(plain == draw(true, line(), 0.0, [0.0, 0.0], false));
    // Every dash and gap is 16 px long, also across tiles and far from the start of a long line.
    for (zoom, center) in [(0.0, [0.0, 0.0]), (3.0, [0.0, 0.0]), (6.0, [90.0, 0.0]), (18.0, [170.0, 0.0])] {
        let image = draw(true, json!([[-179, 0], [179, 0]]), zoom, center, true);
        let row: Vec<bool> = (8..504).map(|x| image[(32 * 512 + x) * 4 + 3] > 127).collect();
        let runs: Vec<usize> = row.chunk_by(|a, b| a == b).map(<[bool]>::len).collect();
        assert!(runs.len() > 28, "zoom {zoom}: {runs:?}");
        assert!(runs[1..runs.len() - 1].iter().all(|n| (15..=17).contains(n)), "zoom {zoom}: {runs:?}");
    }
}

#[test]
fn image_sources_follow_projection_wrapping() {
    // The viewport spans three worlds, each 128 pixels wide.
    let view = View { width: 384, height: 64, tiled: false, ..View::tile(0, 0, 0, 128) };
    let png = encode_png(&[255; 4 * 4 * 4], 4, 4).unwrap();
    for (projection, expected) in [("identity", [0, 255, 0]), ("mercator", [255; 3])] {
        let style = serde_json::json!({
            "version": 8,
            "projection": {"type": projection},
            "sources": {"i": {"type": "image", "url": "/i.png",
                "coordinates": [[-45, 45], [45, 45], [45, -45], [-45, -45]]}},
            "layers": [{"id": "image", "type": "raster", "source": "i"}]
        });
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        r.provide("/i.png", Some(&png));
        let pixels = r.render().unwrap();
        let alpha = [64, 192, 320].map(|x| pixels[(32 * 384 + x) * 4 + 3]);
        assert_eq!(alpha, expected, "{projection}");
    }
}

#[test]
fn skipped_rasters_preserve_pending_pixels() {
    use serde_json::json;
    let png = encode_png(&[60, 80, 120, 255].repeat(16), 4, 4).unwrap();
    let render = |projected: bool, extra: Option<J>| {
        let mut style = json!({"version":8,"sources":{
            "i":{"type":"image","url":"/i.png","coordinates":[[-90,60],[90,60],[90,-60],[-90,-60]]}},
            "layers":[{"id":"image","type":"raster","source":"i"}]});
        if let Some(extra) = extra {
            style["layers"].as_array_mut().unwrap().push(extra);
        }
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 64)).unwrap();
        if projected {
            r.set_projected_view(&reproject::ProjectedView {
                projjson: test_crs::projected("Popular Visualisation Pseudo Mercator", test_crs::WGS84, &[]),
                bbox: [-1e7, -1e7, 1e7, 1e7],
                bearing: 0.0,
                width: 64,
                height: 64,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            })
            .unwrap();
        }
        for need in r.needs() {
            r.provide(&need.url, Some(&png));
        }
        r.render().unwrap()
    };
    for projected in [false, true] {
        let expected = render(projected, None);
        assert!(expected.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0));
        for blend in ["normal", "multiply"] {
            for (source, opacity) in [("i", 0.0), ("i", 1e-50), ("missing", 1.0)] {
                let layer = json!({"id":"skip","type":"raster","source":source,
                    "paint":{"raster-opacity":opacity,"raster-layer-blend":blend}});
                assert!(render(projected, Some(layer)) == expected, "{projected} {blend} {source} {opacity}");
            }
        }
    }
}

#[test]
fn fill_opacity_underflow_preserves_every_background_pixel() {
    let render = |opacity: f64| {
        let style = serde_json::json!({"version":8,"sources":{
            "g":{"type":"geojson","data":{"type":"Polygon",
                "coordinates":[[[-60,-60],[60,-60],[60,60],[-60,60],[-60,-60]]]}}
        },"layers":[
            {"id":"bg","type":"background","paint":{"background-color":"#4781ab"}},
            {"id":"f","type":"fill","source":"g","paint":{
                "fill-color":"white","fill-layer-blend":"soft-light","fill-layer-opacity":opacity}}
        ]});
        Renderer::new(&style.to_string(), View::tile(0, 0, 0, 64)).unwrap().render().unwrap()
    };
    let background = render(0.0);
    assert!(render(1.0) != background);
    assert!(render(1e-50) == background);
}

#[test]
fn strict_validation_covers_what_compilation_tolerates() {
    let style = |source: J, color: &str| {
        serde_json::json!({
            "version": 8, "sources": {"s": source},
            "layers": [{"id": "dot", "type": "circle", "source": "s", "paint": {"circle-color": color}}],
        })
        .to_string()
    };
    let data =
        |coordinates: J| serde_json::json!({"type": "geojson", "data": {"type": "Point", "coordinates": coordinates}});
    let point = data(serde_json::json!([0, 0]));
    CompiledStyle::validate(&style(point.clone(), "red")).unwrap();
    let bad = [
        style(point.clone(), "nope"),
        style(data(serde_json::json!([0])), "red"),
        style(serde_json::json!({"type": "geojson"}), "red"),
        style(point, "red").replace(r#""source":"s""#, r#""source":"missing""#),
    ];
    for json in bad {
        assert!(CompiledStyle::validate(&json).is_err(), "{json}");
        CompiledStyle::compile(&json).unwrap();
    }
}

#[test]
fn strict_validation_closes_only_the_sections_without_extensions() {
    use serde_json::json;
    let corners = json!([[0, 1], [1, 1], [1, 0], [0, 0]]);
    let tiles = json!(["t/{z}/{x}/{y}"]);
    let source = |s: J| json!({"version": 8, "sources": {"a.b": s}, "layers": []});
    let root = |key: &str, value: J| {
        let mut style = json!({"version": 8, "sources": {}, "layers": []});
        style[key] = value;
        style
    };
    let geojson = json!({"type": "geojson", "data": {"type": "FeatureCollection", "features": []}});
    let with = |mut s: J, key: &str, value: J| {
        s[key] = value;
        source(s)
    };
    let image = json!({"type": "image", "url": "i.png", "coordinates": corners});
    let video = json!({"type": "video", "urls": ["v.mp4"], "coordinates": corners});
    let vector = json!({"type": "vector", "tiles": tiles});
    let rejected = [
        (root("transition", json!({"duration": 0, "extra": 1})), "transition.extra"),
        (with(geojson.clone(), "extra", json!(1)), r#"sources["a.b"].extra"#),
        (with(image.clone(), "extra", json!(1)), r#"sources["a.b"].extra"#),
        (with(video.clone(), "extra", json!(1)), r#"sources["a.b"].extra"#),
        (source(json!({"type": "wat"})), r#"sources["a.b"].type"#),
        (with(vector.clone(), "promoteId", json!({"a": 42})), r#"sources["a.b"].promoteId"#),
    ];
    for (style, path) in rejected {
        let json = style.to_string();
        let message = CompiledStyle::validate(&json).unwrap_err().to_string();
        assert!(message.contains(path), "{message}");
        assert_eq!(CompiledStyle::validate_overlay(&json).unwrap_err().to_string(), message);
        assert!(CompiledStyle::compile_using(&json, true, crate::style::Style::parse_with_filters).is_err(), "{json}");
        // Independent renders stay lenient.
        CompiledStyle::compile(&json).unwrap();
    }
    let accepted = [
        root("extra", json!(1)),
        // Looks like a field of a closed section once formatted as a path.
        root("transition.extra", json!(1)),
        root(r#"sources["a"].extra"#, json!(1)),
        root("transition", json!({"duration": 0, "delay": 0})),
        root("state", json!({"foo": 2})),
        with(geojson, "heightMode", json!("ground")),
        source(image),
        source(video),
        with(vector.clone(), "extra", json!(1)),
        with(vector.clone(), "promoteId", json!(1)),
        source(json!({"type": "vector", "tiles": tiles, "minzoom": 10, "maxzoom": 2})),
        source(json!({"type": "raster", "tiles": tiles, "extra": 1})),
        source(json!({"type": "raster-dem", "tiles": tiles, "extra": 1})),
    ];
    for style in accepted {
        let json = style.to_string();
        CompiledStyle::validate(&json).unwrap();
        CompiledStyle::compile_using(&json, true, crate::style::Style::parse_with_filters).unwrap();
    }
}

#[test]
fn hillshade_does_not_stretch_the_last_dem_row_over_a_polar_cap() {
    // A 4,000 m plateau (terrarium) that ends in a cliff to 0 m at both of Mercator's edges.
    let rgba: Vec<u8> = (0..64 * 64)
        .flat_map(|i| if (1..63).contains(&(i / 64)) { [143, 160, 0, 255] } else { [128, 0, 0, 255] })
        .collect();
    let dem = ml2d_png::encode_rgba8(&rgba, 64, 64).unwrap();
    for method in ["standard", "igor", "combined"] {
        let style = serde_json::json!({"version":8, "projection":{"type":"globe"},
            "sources":{"dem":{"type":"raster-dem","tiles":["/dem/{z}/{x}/{y}.png"],"tileSize":64,"maxzoom":0,"encoding":"terrarium"}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"white"}},
                {"id":"shade","type":"hillshade","source":"dem","paint":{"hillshade-method":method,"hillshade-shadow-color":"black"}}]});
        for lat in [89., -89.] {
            let view = View { center: [0., lat], zoom: 0., width: 256, height: 256, ..View::tile(0, 0, 0, 256) };
            let mut r = Renderer::new(&style.to_string(), view).unwrap();
            for need in r.needs() {
                r.provide(&need.url, Some(&dem));
            }
            let out = r.render().unwrap();
            let pixel = |x: usize, y: usize| <[u8; 4]>::try_from(&out[(y * 256 + x) * 4..][..4]).unwrap();
            assert_eq!(pixel(128, 128), [255; 4], "{method} {lat}");
            // The cliff itself still shades a ring around the cap.
            assert!((128..256).any(|x| pixel(x, 128)[0] < 230), "{method} {lat}");
        }
    }
}

#[test]
fn dem_layers_share_tiles_in_any_order() {
    // Heights that differ at every edge, so that a border not filled from the neighbors shows.
    let tile = |x: u32, y: u32| {
        let rgba: Vec<u8> = (0..64 * 64u32)
            .flat_map(|i| [128 + (x + y) as u8, ((i % 64 + x * 64) * 3) as u8, ((i / 64 + y * 64) * 5) as u8, 255])
            .collect();
        ml2d_png::encode_rgba8(&rgba, 64, 64).unwrap()
    };
    let relief = serde_json::json!({"id":"relief","type":"color-relief","source":"dem","paint":{"color-relief-opacity":0.5,
        "color-relief-color":["interpolate",["linear"],["elevation"],0,"blue",300,"lime",800,"red"]}});
    let shade = serde_json::json!({"id":"shade","type":"hillshade","source":"dem"});
    let draw = |layers: serde_json::Value, cached: bool| {
        let style = serde_json::json!({"version":8,"sources":{"dem":{"type":"raster-dem","tiles":["{z}/{x}/{y}"],
            "tileSize":64,"maxzoom":2,"encoding":"terrarium"}},"layers":layers});
        let view = View { center: [0., 0.], zoom: 0., width: 256, height: 256, ..View::tile(0, 0, 0, 256) };
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        r.set_keep_buckets(cached);
        for need in r.needs() {
            let id: Vec<u32> = need.url.split('/').map(|n| n.parse().unwrap()).collect();
            r.provide(&need.url, Some(&tile(id[1], id[2])));
        }
        let first = r.render().unwrap();
        assert_eq!(first, r.render().unwrap());
        first
    };
    let both = |cached| draw(serde_json::json!([relief, shade]), cached);
    // Slopes made from the shared elevations, or from a copy that is dropped.
    let alone = draw(serde_json::json!([shade]), true);
    let mut hidden = relief.clone();
    hidden["paint"]["color-relief-opacity"] = 0.into();
    assert_eq!(alone, draw(serde_json::json!([hidden, shade]), true));
    assert_ne!(alone, both(true));
    assert_eq!(both(true), both(false));
}

#[test]
fn dem_borders_follow_the_drawn_neighbors() {
    // Every view has other neighbors at the edges, and the world copies of one tile differ too.
    let style = serde_json::json!({"version":8,"sources":{"dem":{"type":"raster-dem","tiles":["{z}/{x}/{y}"],
            "tileSize":64,"encoding":"terrarium"}},
        "layers":[{"id":"relief","type":"color-relief","source":"dem","paint":{"color-relief-opacity":0.5,
            "color-relief-color":["interpolate",["linear"],["elevation"],0,"blue",300,"lime",800,"red"]}},
            {"id":"shade","type":"hillshade","source":"dem"}]})
    .to_string();
    let load = |r: &mut Renderer| {
        for need in r.needs() {
            let id: Vec<u32> = need.url.split('/').map(|n| n.parse().unwrap()).collect();
            let rgba: Vec<u8> = (0..64 * 64u32)
                .flat_map(|i| [128 + (id[1] + id[2]) as u8, ((i % 64 + id[1] * 64) * 3) as u8, (i / 64 * 5) as u8, 255])
                .collect();
            r.provide(&need.url, Some(&ml2d_png::encode_rgba8(&rgba, 64, 64).unwrap()));
        }
    };
    let views = [(0., 0., 0.), (60., 20., 1.), (175., 0., 1.), (0., 0., -3.), (-60., -20., 1.), (0., 0., 0.)]
        .map(|(lng, lat, zoom)| View { center: [lng, lat], zoom, width: 160, height: 96, ..View::tile(0, 0, 0, 256) });
    for keep in [true, false] {
        let mut reused = Renderer::new(&style, views[0]).unwrap();
        reused.set_keep_buckets(keep);
        for view in views {
            reused.set_view(view);
            load(&mut reused);
            let mut fresh = Renderer::new(&style, view).unwrap();
            load(&mut fresh);
            assert_eq!(reused.render().unwrap(), fresh.render().unwrap(), "{keep} {view:?}");
        }
    }
}
