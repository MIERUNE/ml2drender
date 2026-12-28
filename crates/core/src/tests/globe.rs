use super::*;

#[test]
fn camera_round_trip_matches_fresh_renders() {
    use crate::projection::test_crs;
    use serde_json::json;

    // Keep the same source and layout across the antimeridian. The two sides
    // of the seam have different shapes so stale geometry is visible.
    let mut style = json!({
        "version": 8,
        "sources": {"s": {"type":"geojson", "data": {
            "type":"MultiPolygon", "coordinates":[
                [[[160,62],[180,62],[180,83],[160,62]]],
                [[[-180,65],[-154,72],[-174,82],[-180,65]]]
            ]
        }}},
        "layers": [
            {"id":"land","type":"fill","source":"s","paint":{"fill-color":"red"}},
            {"id":"border","type":"line","source":"s","paint":{"line-color":"blue","line-width":2}}
        ]
    });
    let a = View {
        center: [176., 72.],
        zoom: 1.,
        bearing: 0.,
        width: 192,
        height: 144,
        pixel_ratio: 2.,
        margin: 17,
        tiled: false,
    };
    let b = View { center: [-173., 78.], bearing: 37., ..a };
    let check = |name: &str, style: &str, set: &dyn Fn(&mut Renderer, bool)| {
        let fresh = |at_b| {
            let mut r = Renderer::new(style, if at_b { b } else { a }).unwrap();
            set(&mut r, at_b);
            let image = r.render().unwrap();
            assert!(image.as_chunks::<4>().0.iter().any(|px| px[0] > 0), "{name}: missing fill");
            assert!(image.as_chunks::<4>().0.iter().any(|px| px[2] > 0), "{name}: missing line");
            image
        };
        let (first, second) = (fresh(false), fresh(true));
        assert!(first != second, "{name}: the camera change must affect visible pixels");
        let mut reused = Renderer::new(style, a).unwrap();
        for (step, at_b, expected) in [("A", false, &first), ("B", true, &second), ("back to A", false, &first)] {
            set(&mut reused, at_b);
            let actual = reused.render().unwrap();
            assert_eq!(actual.len(), expected.len(), "{name} at {step}");
            if let Some(i) = actual.iter().zip(expected).position(|(x, y)| x != y) {
                panic!("{name} at {step}: byte {i} was {}, expected {}", actual[i], expected[i]);
            }
        }
    };
    let move_camera = |r: &mut Renderer, at_b| r.set_view(if at_b { b } else { a });
    check("Mercator", &style.to_string(), &move_camera);
    let mut ortho = reproject::ProjectedView::fit(
        &test_crs::projected("Orthographic", test_crs::WGS84, &[("Latitude of natural origin", 90.)]),
        [-4e6, -4e6, 4e6, 4e6],
        192,
        2.,
        17,
    );
    let north = ortho.clone();
    ortho.bearing = b.bearing;
    // Move the triangles from the polar disk to the horizon. Reusing
    // geometry from the first projection changes coverage at the limb.
    ortho.projjson = test_crs::projected("Orthographic", test_crs::WGS84, &[("Latitude of natural origin", 15.)]);
    ortho.bbox = [-4e6, 0., 4e6, 8e6];
    check("Orthographic", &style.to_string(), &|r, at_b| {
        r.set_projected_view(if at_b { &ortho } else { &north }).unwrap();
    });
    style["projection"] = json!({"type":"globe"});
    check("Globe", &style.to_string(), &move_camera);
}

#[test]
fn zoom_round_trip_matches_fresh_renders_across_globe_transition() {
    // The same z10 GeoJSON tile supplies multiple overscaled zooms. The
    // filtered fill must enter at z12 and disappear again on the way back.
    let mut style = serde_json::json!({
        "version": 8,
        "sources": {"s": {"type": "geojson", "maxzoom": 10, "data": {
            "type": "Polygon", "coordinates": [[
                [139.744,35.676], [139.756,35.676], [139.756,35.684],
                [139.744,35.684], [139.744,35.676]
            ]]
        }}},
        "layers": [
            {"id":"land", "type":"fill", "source":"s", "paint":{"fill-color":"red"}},
            {"id":"detail", "type":"fill", "source":"s", "filter":[">=",["zoom"],12],
             "paint":{"fill-color":"blue"}}
        ]
    });
    let view = |zoom| View {
        center: [139.75, 35.68],
        zoom,
        bearing: 23.,
        width: 160,
        height: 128,
        pixel_ratio: 1.,
        margin: 8,
        tiled: false,
    };
    for globe in [false, true] {
        if globe {
            style["projection"] = serde_json::json!({"type":"globe"});
        }
        let json = style.to_string();
        let mut reused = Renderer::new(&json, view(11.)).unwrap();
        for zoom in [11., 11.5, 12., 11.5, 11.] {
            let camera = view(zoom);
            reused.set_view(camera);
            let expected_warp = (globe && zoom < 12.).then_some(12. - zoom);
            assert_eq!(reused.active_warp().map(|w| w.globeness()), expected_warp, "globe={globe}, zoom={zoom}");
            let fresh = Renderer::new(&json, camera).unwrap().render().unwrap();
            let center = ((camera.height / 2 * camera.width + camera.width / 2) * 4) as usize;
            let color = if zoom >= 12. { [0, 0, 255, 255] } else { [255, 0, 0, 255] };
            assert_eq!(&fresh[center..center + 4], &color, "globe={globe}, zoom={zoom}");
            let actual = reused.render().unwrap();
            assert!(actual == fresh, "globe={globe}, zoom={zoom}");
        }
    }
}

#[test]
fn patterned_globe_covers_the_disk_once() {
    let style = r##"{"version":8,"sprite":"/sheet","projection":{"type":"globe"},"sources":{},"layers":[{"id":"bg","type":"background","paint":{"background-pattern":"white","background-opacity":0.5}}]}"##;
    let solid = style.replace("background-pattern", "background-color").replace(r#""sprite":"/sheet","#, "");
    for (center, bearing, zoom) in
        [([0., 0.], 0., 2.), ([177., 3.], 23., 1.5), ([50., 65.], 0., 2.), ([0., 0.], 0., 3.)]
    {
        let view = View { center, zoom, bearing, width: 512, height: 512, pixel_ratio: 1., margin: 8, tiled: false };
        let mut r = Renderer::new(style, view).unwrap();
        r.provide("/sheet.json", Some(br#"{"white":{"x":0,"y":0,"width":4,"height":4,"pixelRatio":1}}"#));
        r.provide("/sheet.png", Some(&encode_png(&[255; 64], 4, 4).unwrap()));
        let expected = Renderer::new(&solid, view).unwrap().render().unwrap();
        let actual = r.render().unwrap();
        // The four transparent padding corners can reduce alpha by up to
        // one quarter under bilinear sampling. Two draws would exceed 128.
        let errors = actual
            .as_chunks::<4>()
            .0
            .iter()
            .zip(expected.as_chunks::<4>().0)
            .filter(|(a, b)| if b[3] == 0 { a[3] != 0 } else { !(96..=128).contains(&a[3]) })
            .count();
        assert_eq!(errors, 0, "{view:?}");
    }
}

#[test]
fn globe_background_ends_at_the_outline_of_the_tile_mesh() {
    // MapLibre GL JS draws the globe as flat triangles between points on the sphere, cut at
    // the horizon plane: their outline is a polygon just inside the horizon's circle. Its
    // `projection/globe/text-variable-anchor/base` (this view) covers 180,444 pixels; the
    // circle has 100 more pixel centers.
    let style = r##"{"version":8,"projection":{"type":"globe"},"sources":{},"layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}}]}"##;
    let view = View {
        center: [0.0, 0.0],
        zoom: 2.0,
        bearing: 0.0,
        width: 512,
        height: 512,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let covered = |view: View| {
        let rgba = Renderer::new(style, view).unwrap().render().unwrap();
        rgba.as_chunks::<4>().0.iter().map(|p| p[3] == 255).collect::<Vec<_>>()
    };
    let disk = covered(view);
    // Translucent backgrounds must blend exactly once, including where runs meet.
    let translucent = style.replace("#fff", "rgba(255,255,255,0.5)");
    let mut renderer = Renderer::new(&translucent, View { margin: 16, ..view }).unwrap();
    for _ in 0..2 {
        let rgba = renderer.render().unwrap();
        for (pixel, &inside) in rgba.as_chunks::<4>().0.iter().zip(&disk) {
            assert_eq!(pixel[3], if inside { 128 } else { 0 });
        }
    }
    assert_eq!(disk.iter().filter(|&&v| v).count(), 180_444);
    let radius = 2048.0 / std::f64::consts::TAU;
    let limb = radius * (768.0 / (768.0 + 2.0 * radius)).sqrt();
    let circle = (0..512 * 512).filter(|i| ((i % 512) as f64 - 255.5).hypot((i / 512) as f64 - 255.5) <= limb);
    assert_eq!(circle.count(), 180_544);
    assert!(
        (0..512 * 512).filter(|&i| disk[i]).all(|i| ((i % 512) as f64 - 255.5).hypot((i / 512) as f64 - 255.5) <= limb)
    );
    // The outline turns with the bearing: a quarter turn of this view maps it onto itself.
    let turned = covered(View { bearing: 90.0, ..view });
    assert!((0..512 * 512).all(|i| disk[i] == turned[(511 - i % 512) * 512 + i / 512]));
    // Away from the horizon nothing changes.
    assert!(covered(View { zoom: 6.0, ..view }).iter().all(|&v| v));
    // A margin is drawn and cropped away: the outline stays where it is.
    for zoom in [1.0, 2.0, 2.9] {
        let plain = covered(View { zoom, ..view });
        let padded = covered(View { zoom, margin: 40, ..view });
        assert_eq!(plain.len(), padded.len());
        assert_eq!(plain.iter().zip(&padded).filter(|(a, b)| a != b).count(), 0, "zoom {zoom}");
    }
    let rotated = View { zoom: 2.0, bearing: 37.0, width: 256, height: 256, pixel_ratio: 2.0, ..view };
    assert_eq!(covered(rotated), covered(View { margin: 32, ..rotated }));
}

#[test]
fn globe_zoom_releases_previous_camera_geometry() {
    use render::BucketKey;
    let style = r#"{"version":8,"projection":{"type":"globe"},
            "sources":{"g":{"type":"geojson","data":{"type":"Polygon",
                "coordinates":[[[139,33],[142,33],[142,36],[139,36],[139,33]]]}}},
            "layers":[
                {"id":"fill","type":"fill","source":"g"},
                {"id":"round","type":"fill","source":"g","paint":{"fill-rounded-corner-distance":10000}},
                {"id":"line","type":"line","source":"g"},
                {"id":"label","type":"symbol","source":"g","layout":{"icon-image":"missing"}}
            ]}"#;
    let view =
        View { center: [140.57, 34.32], zoom: 2.87, width: 128, height: 96, tiled: false, ..View::tile(2, 3, 1, 128) };
    let mut r = Renderer::new(style, view).unwrap();
    let mut symbol = None;
    for delta in [0., 0.04, 0.08, 0.03, -0.03, -0.07, 0.] {
        let camera = View { zoom: view.zoom + delta, ..view };
        r.set_view(camera);
        assert!(r.needs().is_empty());
        let pixels = r.render().unwrap();
        assert!(pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
        let mut fresh = Renderer::new(style, camera).unwrap();
        assert!(fresh.needs().is_empty());
        assert!(pixels == fresh.render().unwrap());
        let mut count = [0; 3];
        for buckets in r.sources["g"].buckets.borrow().values() {
            for (key, bucket) in buckets.borrow().iter() {
                count[match key {
                    BucketKey::Geometry { .. } | BucketKey::Globe { .. } => 0,
                    BucketKey::RoundedFill { .. } => 1,
                    BucketKey::Symbol { .. } => {
                        let first = symbol.get_or_insert_with(|| Rc::clone(bucket));
                        assert!(Rc::ptr_eq(first, bucket));
                        2
                    }
                }] += 1;
            }
        }
        assert_eq!(count, [2, 1, 1], "zoom {}", camera.zoom);
    }
}

#[test]
fn globe_cameras_share_buckets_inside_the_horizon() {
    use render::BucketKey;
    // Large and small shapes in every part of the world, some with holes.
    let mut features = Vec::new();
    for (i, lng) in (-180..180).step_by(30).enumerate() {
        for (j, lat) in (-80..80).step_by(20).enumerate() {
            let ring = |inset: f64| {
                let (w, s) = (lng as f64 + inset, lat as f64 + inset);
                let (e, n) = (lng as f64 + 27. - inset, lat as f64 + 17. - inset);
                serde_json::json!([[w, s], [e, s + 1.], [e - 2., n], [w + 3., n - 1.], [w, s]])
            };
            let rings = if (i + j) % 2 == 0 { vec![ring(0.), ring(5.)] } else { vec![ring(1.)] };
            features.push(serde_json::json!({"type": "Feature", "properties": {},
                "geometry": {"type": "Polygon", "coordinates": rings}}));
        }
    }
    let style = serde_json::json!({
        "version": 8, "projection": {"type": "globe"},
        "sources": {"g": {"type": "geojson", "data": {"type": "FeatureCollection", "features": features}}},
        "layers": [
            {"id": "fill", "type": "fill", "source": "g",
             "paint": {"fill-color": "#36a", "fill-opacity": 0.6, "fill-outline-color": "#123"}},
            {"id": "line", "type": "line", "source": "g", "paint": {"line-color": "#c42", "line-width": 3}}
        ]
    })
    .to_string();
    let view = |zoom, lng, lat, bearing| View {
        zoom,
        center: [lng, lat],
        bearing,
        width: 240,
        height: 240,
        tiled: false,
        ..View::tile(0, 0, 0, 512)
    };
    let shared = |r: &Renderer| {
        let cache = r.sources["g"].buckets.borrow();
        cache.values().any(|b| b.borrow().keys().any(|k| matches!(k, BucketKey::Globe { .. })))
    };
    let mut r = Renderer::new(&style, view(4., 10., 20., 0.)).unwrap();
    let mut reused = 0;
    // Pan and zoom so that tiles move toward, across and away from the horizon.
    for i in 0..60 {
        let t = i as f64;
        let camera = match i % 3 {
            0 => view(5. + (t * 0.1).sin(), 10. + t * 0.1, 20. + t * 0.1, 0.),
            1 => view(2.2 + (t * 0.3).sin(), 10. + t * 3., 60. - t * 2., t * 7.),
            _ => view(3.1, 170. + t * 0.5, -50. + t, 0.),
        };
        r.set_view(camera);
        cache_profile::record(|c| c.hits = 0);
        assert!(r.needs().is_empty());
        let pixels = r.render().unwrap();
        // Every camera here differs, so any cached bucket was shared.
        cache_profile::record(|c| reused += c.hits);
        let mut fresh = Renderer::new(&style, camera).unwrap();
        assert!(fresh.needs().is_empty());
        assert!(pixels == fresh.render().unwrap(), "camera {i}");
    }
    assert!(reused > 0 && shared(&r));
    // Mercator cannot use them, so they are released with the globe.
    r.set_view(view(13., 10., 20., 0.));
    assert!(!shared(&r));
}

#[test]
fn globe_fill_redraw_keeps_subdivided_outline_vertices() {
    // A hole can make the triangulator skip collinear grid points. Subdivision
    // then adds vertices on the boundary, beyond the original ring vertices.
    let bytes = mvt::encode(&[mvt::Layer {
        name: "land".into(),
        extent: 8192,
        features: vec![mvt::Feature {
            id: None,
            ty: mvt::GeomType::Polygon,
            properties: Default::default(),
            geometry: mvt::Geometry::from_paths(vec![
                vec![[0, 0], [8192, 0], [8192, 8192], [0, 8192], [0, 0]],
                vec![[256, 256], [256, 768], [768, 768], [768, 256], [256, 256]],
            ]),
        }],
    }]);
    let style = r#"{"version":8,"projection":{"type":"globe"},
            "sources":{"v":{"type":"vector","tiles":["/{z}/{x}/{y}"]}},
            "layers":[{"id":"f","type":"fill","source":"v","source-layer":"land","paint":{"fill-antialias":false}}]}"#;
    let view = View { center: [0., 0.], tiled: false, ..View::tile(4, 8, 8, 512) };
    let mut renderer = Renderer::new(style, view).unwrap();
    for need in renderer.needs() {
        renderer.provide(&need.url, (need.url == "/4/8/8").then_some(&bytes[..]));
    }
    let first = renderer.render().unwrap();
    assert!(first.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
    assert!(first == renderer.render().unwrap());
}

#[test]
fn globe_fill_redraw_and_edge_cache_match_fresh_renders() {
    // Exercises both on-map translucent globe fills (ring-outline scan) and horizon-crossing
    // fills (`edge_cache` keyed by screen mapping, tile wrap, and fill-translate).
    let style = r##"{
            "version": 8,
            "projection": {"type": "globe"},
            "sources": {
                "g": {
                    "type": "geojson",
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            {"type": "Feature", "properties": {"kind": "world"}, "geometry": {"type": "Polygon", "coordinates": [[[-180, -85], [180, -85], [180, 85], [-180, 85], [-180, -85]]]}},
                            {"type": "Feature", "properties": {"kind": "box"}, "geometry": {"type": "Polygon", "coordinates": [[[-30, -20], [30, -20], [30, 30], [-30, 30], [-30, -20]]]}}
                        ]
                    }
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#fff"}},
                {"id": "world", "type": "fill", "source": "g", "filter": ["==", ["get", "kind"], "world"], "paint": {"fill-color": "#2266cc", "fill-opacity": 0.6}},
                {"id": "world-shifted", "type": "fill", "source": "g", "filter": ["==", ["get", "kind"], "world"], "paint": {"fill-color": "#cc6622", "fill-opacity": 0.3, "fill-translate": [12, -8]}},
                {"id": "box", "type": "fill", "source": "g", "filter": ["==", ["get", "kind"], "box"], "paint": {"fill-color": "#0000ff", "fill-layer-opacity": 0.5}}
            ]
        }"##;
    let views = [
        View {
            center: [0.0, 0.0],
            zoom: 1.0,
            bearing: 0.0,
            width: 256,
            height: 256,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        },
        // Same camera redraw (hits both ring-outline scan and edge_cache).
        View {
            center: [0.0, 0.0],
            zoom: 1.0,
            bearing: 0.0,
            width: 256,
            height: 256,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        },
        // Bearing, margin, DPR, and polar camera shifts must invalidate edge_cache cleanly.
        View {
            center: [0.0, 0.0],
            zoom: 1.0,
            bearing: 35.0,
            width: 256,
            height: 256,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        },
        View {
            center: [0.0, 0.0],
            zoom: 1.0,
            bearing: 35.0,
            width: 256,
            height: 256,
            pixel_ratio: 1.0,
            margin: 24,
            tiled: false,
        },
        View {
            center: [0.0, 0.0],
            zoom: 1.0,
            bearing: 35.0,
            width: 128,
            height: 128,
            pixel_ratio: 2.0,
            margin: 0,
            tiled: false,
        },
        View {
            center: [0.0, 85.0],
            zoom: 0.5,
            bearing: 0.0,
            width: 256,
            height: 256,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        },
    ];
    let mut reused = Renderer::new(style, views[0]).unwrap();
    for (i, &v) in views.iter().enumerate() {
        reused.set_view(v);
        let got = reused.render().unwrap();
        let expected = Renderer::new(style, v).unwrap().render().unwrap();
        assert_eq!(got, expected, "view {i} diverged from fresh render");
    }
}

#[test]
fn style_globe_projection_renders_disk_and_transitions_to_mercator() {
    let globe_style = r##"{
            "version": 8,
            "projection": { "type": "globe" },
            "sources": {},
            "layers": [{ "id": "bg", "type": "background", "paint": { "background-color": "#00ff00" } }]
        }"##;
    let view = |zoom: f64| View {
        center: [0.0, 0.0],
        zoom,
        bearing: 0.0,
        width: 128,
        height: 128,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let mut r = Renderer::new(globe_style, view(0.0)).unwrap();
    assert_eq!(r.style.globeness(0.0), 1.0);
    assert!((r.style.globeness(11.5) - 0.5).abs() < 1e-9);
    assert_eq!(r.style.globeness(12.0), 0.0);

    // At zoom 0, globe renders a circular disk inside 128x128: center is green, corner is transparent.
    let img = r.render().unwrap();
    fn px(buf: &[u8], x: usize, y: usize) -> &[u8] {
        &buf[(y * 128 + x) * 4..][..4]
    }
    assert_eq!(px(&img, 64, 64), [0, 255, 0, 255]);
    assert_eq!(px(&img, 0, 0), [0, 0, 0, 0]);

    // At zoom 13, `"globe"` transitions to flat Web Mercator: corners are green too.
    r.set_view(view(13.0));
    let merc = r.render().unwrap();
    assert_eq!(px(&merc, 64, 64), [0, 255, 0, 255]);
    assert_eq!(px(&merc, 0, 0), [0, 255, 0, 255]);

    // Explicit `set_projected_view` overrides style globe, and `set_view` restores it.
    let crs = projection::test_crs::projected("Mercator (variant A)", projection::test_crs::WGS84, &[]);
    let pv = reproject::ProjectedView::fit(&crs, [-1e6, -1e6, 1e6, 1e6], 128, 1.0, 0);
    r.set_projected_view(&pv).unwrap();
    let proj = r.render().unwrap();
    assert_eq!(px(&proj, 0, 0), [0, 255, 0, 255]);

    r.set_view(view(0.0));
    let back = r.render().unwrap();
    assert_eq!(px(&back, 64, 64), [0, 255, 0, 255]);
    assert_eq!(px(&back, 0, 0), [0, 0, 0, 0]);

    // `"vertical-perspective"` stays spherical at every zoom.
    let vp_style = globe_style.replace("\"globe\"", "\"vertical-perspective\"");
    let vp = Renderer::new(&vp_style, view(13.0)).unwrap();
    assert_eq!(vp.style.globeness(13.0), 1.0);
}
