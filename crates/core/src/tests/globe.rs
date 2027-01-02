//! The globe.

use super::*;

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
        for buckets in r.sources["g"].buckets().unwrap().borrow().values() {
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
        let cache = r.sources["g"].buckets().unwrap().borrow();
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
fn globe_tiles_are_those_in_view() {
    tiles_are_those_in_view(0.);
}

#[test]
fn tilted_globe_tiles_are_those_in_view() {
    tiles_are_those_in_view(35.);
    tiles_are_those_in_view(60.);
}

fn tiles_are_those_in_view(pitch: f64) {
    let (mut kept, mut seen_tiles, mut all) = (0, 0, 0);
    for center in [[13.4, 52.52], [178., -20.], [-100., 88.], [0., 0.], [40., -75.]] {
        for (zoom, bearing) in [(0.4, 0.), (1.7, 200.), (2.6, 20.), (4.3, 0.), (6.8, 45.), (9.5, 100.)] {
            let view =
                View { center, zoom, bearing, width: 400, height: 300, tiled: false, ..View::tile(0, 0, 0, 512) };
            let warp = crate::reproject::Warp::new_tilted_globe(&view, 1., pitch).0;
            let z = zoom as i32 + 1;
            let n = 2f64.powi(z);
            let mut seen = std::collections::BTreeSet::new();
            for [x, y] in warp.pixel_world().filter(|p| p[0].is_finite()) {
                let row = (y * n).floor().clamp(0., n - 1.);
                seen.insert(((x * n).floor().rem_euclid(n) as i64, row as i64));
            }
            let shows = |x: i64, y: i64| {
                let (x, y) = (x as f64, y as f64);
                warp.globe_shows([x / n, y / n, (x + 1.) / n, (y + 1.) / n], 0.)
            };
            for &(x, y) in &seen {
                assert!(shows(x, y), "{z}/{x}/{y} at {center:?}, {zoom}, {pitch}");
                // The same in every copy of the world.
                assert!(shows(x + n as i64, y) && shows(x - n as i64, y));
            }
            if z <= 6 {
                let n = n as i64;
                kept += (0..n * n).filter(|i| shows(i % n, i / n)).count();
                seen_tiles += seen.len();
                all += n * n;
            }
        }
    }
    assert!(kept < seen_tiles * 3 / 2 && kept * 4 < all as usize, "{kept} kept, {seen_tiles} seen of {all}");
}

#[test]
fn globe_pattern_shares_a_fill_without_triangles() {
    // The color draws from the rings alone. The pattern above it reads the same bucket.
    let style = r##"{"version":8,"sprite":"/sheet","projection":{"type":"globe"},
        "sources":{"g":{"type":"geojson","data":{"type":"Polygon","coordinates":[
            [[-30,-20],[30,-20],[10,5],[30,30],[-30,30],[-30,-20]],
            [[-20,-10],[-20,20],[-5,20],[-5,-10],[-20,-10]]]}}},
        "layers":[
            {"id":"color","type":"fill","source":"g","paint":{"fill-color":"#f00","fill-antialias":false}},
            {"id":"top","type":"fill","source":"g","paint":{"fill-pattern":"white","fill-antialias":false}}]}"##;
    let plain = style.replace(r#""fill-pattern":"white""#, r##""fill-color":"#fff""##);
    let white = [255; 4];
    for (zoom, bearing) in [(2., 0.), (3.4, 20.)] {
        let view = View { zoom, bearing, center: [3., 4.], tiled: false, ..View::tile(0, 0, 0, 512) };
        let render = |style: &str| {
            let mut r = Renderer::new(style, view).unwrap();
            r.provide("/sheet.json", Some(br#"{"white":{"x":0,"y":0,"width":4,"height":4,"pixelRatio":1}}"#));
            r.provide("/sheet.png", Some(&encode_png(&[255; 64], 4, 4).unwrap()));
            r.render().unwrap()
        };
        let (actual, expected) = (render(style), render(&plain));
        let pairs = || actual.as_chunks::<4>().0.iter().zip(expected.as_chunks::<4>().0);
        // The pattern's transparent padding lets a little of the color through.
        let covered = |p: &[u8; 4]| p[0] == 255 && p[3] == 255;
        let wrong = pairs().filter(|(a, b)| covered(a) != (**b == white)).count();
        assert!(wrong < 20, "{wrong} pixels at {zoom}");
        assert!(pairs().filter(|(a, _)| a[1] > 180).count() > 20_000);
    }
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
fn moved_edge_triangles_match_fresh_renders() {
    use projection::test_crs::{WGS84, projected};
    // Land across the edge of the map, and the antimeridian.
    let style = r##"{"version": 8, "sources": {"g": {"type": "geojson", "data": {"type": "FeatureCollection", "features": [
            {"type": "Feature", "properties": {}, "geometry": {"type": "Polygon", "coordinates": [[[-178, -80], [178, -80], [178, 80], [60, 30], [-178, 80], [-178, -80]]]}},
            {"type": "Feature", "properties": {}, "geometry": {"type": "Polygon", "coordinates": [[[150, -20], [210, -20], [210, 30], [150, 30], [150, -20]]]}}
        ]}}}, "layers": [
            {"id": "a", "type": "fill", "source": "g", "paint": {"fill-color": "#2266cc", "fill-opacity": 0.6}},
            {"id": "b", "type": "fill", "source": "g", "paint": {"fill-color": "#cc6622", "fill-opacity": 0.3, "fill-translate": [12, -8]}}
        ]}"##;
    for (method, lat) in [
        ("Orthographic", Some(35.0)),
        ("Azimuthal Equidistant", Some(30.0)),
        ("Lambert Azimuthal Equal Area", Some(-20.0)),
        ("Gnomonic", Some(40.0)),
        ("Robinson", None),
    ] {
        let mut params = vec![("Longitude of natural origin", 40.0)];
        params.extend(lat.map(|v| ("Latitude of natural origin", v)));
        let projjson = projected(method, WGS84, &params);
        // Pans, then a zoom, a bearing and pans with it, ending at a zoom too slow to notice in one step.
        let view = |[x, y]: [f64; 2], half: f64, bearing: f64| reproject::ProjectedView {
            projjson: projjson.clone(),
            bbox: [x - half, y - half, x + half, y + half],
            bearing,
            width: 96,
            height: 96,
            pixel_ratio: 1.0,
            margin: 4,
            tiled: false,
        };
        let mut views = vec![
            view([0.0, 0.0], 9e6, 0.0),
            view([1.2345e6, -7.7e5], 9e6, 0.0),
            view([3.1e6, 2.3e6], 9e6, 0.0),
            view([3.1e6, 2.3e6], 7e6, 0.0),
            view([3.1e6, 2.3e6], 7e6, 25.0),
            view([-2.0e6, 1.1e6], 7e6, 25.0),
        ];
        if method == "Orthographic" {
            views.extend((1..=20).map(|i| view([-2.0e6, 1.1e6], 7e6 * (1.0 + 2e-5 * i as f64), 25.0)));
        }
        let start = View::tile(0, 0, 0, 96);
        let mut reused = Renderer::new(style, start).unwrap();
        let last = views.len() - 1;
        for (i, v) in views.iter().enumerate() {
            reused.set_projected_view(v).unwrap();
            let got = reused.render().unwrap();
            if i > 5 && i != last {
                continue;
            }
            let mut fresh = Renderer::new(style, start).unwrap();
            fresh.set_projected_view(v).unwrap();
            let expected = fresh.render().unwrap();
            let off = got.iter().zip(&expected).map(|(a, b)| a.abs_diff(*b)).max();
            assert!(off <= Some(1), "{method} view {i}: {off:?}");
        }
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

/// A renderer with one mark, east of the center of the view.
fn one_mark(kind: &str, projection: serde_json::Value, paint: serde_json::Value) -> Renderer {
    let style = serde_json::json!({
        "version": 8, "projection": {"type": projection},
        "sources": {"s": {"type": "geojson", "data": {"type": "Point", "coordinates": [40, 30]}}},
        "layers": [{"id": "mark", "type": kind, "source": "s", "paint": paint}]
    });
    let view = View {
        center: [0., 10.],
        zoom: 1.,
        bearing: 20.,
        width: 256,
        height: 256,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    };
    Renderer::new(&style.to_string(), view).unwrap()
}

#[test]
fn marks_on_the_ground_stay_at_their_place_in_transition() {
    let middle = |kind, projection: &serde_json::Value, paint: serde_json::Value| {
        let pixels = one_mark(kind, projection.clone(), paint).render().unwrap();
        let mut sum = [0.; 3];
        for (i, p) in pixels.as_chunks::<4>().0.iter().enumerate() {
            let a = f64::from(p[3]);
            sum = [sum[0] + a * (i % 256) as f64, sum[1] + a * (i / 256) as f64, sum[2] + a];
        }
        assert!(sum[2] > 0., "{kind} shows");
        [sum[0] / sum[2], sum[1] / sum[2]]
    };
    let transition =
        |end: f64| serde_json::json!(["interpolate", ["linear"], ["zoom"], 0, "vertical-perspective", end, "mercator"]);
    for projection in [serde_json::json!("globe"), transition(2.), transition(10.)] {
        let expected = middle("circle", &projection, serde_json::json!({"circle-radius": 8}));
        for (kind, paint) in [
            ("circle", serde_json::json!({"circle-radius": 8, "circle-pitch-alignment": "map"})),
            ("heatmap", serde_json::json!({"heatmap-radius": 10})),
        ] {
            let at = middle(kind, &projection, paint);
            let off = (at[0] - expected[0]).hypot(at[1] - expected[1]);
            assert!(off < 1.5, "{kind} with {projection} is {off} pixels away");
        }
    }
}

#[cfg(feature = "gpu-prototype")]
#[test]
fn hits_of_circles_on_a_globe_are_those_of_the_picture() {
    for paint in [
        serde_json::json!({"circle-radius": 24}),
        serde_json::json!({"circle-radius": 24, "circle-pitch-scale": "viewport"}),
        serde_json::json!({"circle-radius": 24, "circle-pitch-alignment": "map"}),
    ] {
        let mut r = one_mark("circle", serde_json::json!("globe"), paint.clone());
        r.enable_feature_queries();
        let hits = |r: &mut Renderer, gpu| {
            if gpu {
                r.gpu_frame().unwrap();
            } else {
                r.render().unwrap();
            }
            let index = r.take_feature_index().unwrap();
            (0..256 * 256)
                .step_by(5)
                .filter(|i| {
                    let (x, y) = (i % 256, i / 256);
                    let query = serde_json::json!({"bounds": [x, y, x, y]});
                    index.query_json(&query.to_string()).unwrap() != "[]"
                })
                .collect::<Vec<_>>()
        };
        let expected = hits(&mut r, false);
        assert!(expected.len() > 40);
        assert_eq!(hits(&mut r, true), expected, "{paint}");
    }
}

#[cfg(feature = "gpu-prototype")]
#[test]
fn hits_of_fills_in_transition_are_where_the_ground_is() {
    // The first two reach across the end of the world behind the globe.
    let areas = [[-81., 62., 15., 85.05], [-81., 10., 15., 55.], [100., -60., 170., 70.]];
    let fill = |(id, [w, s, e, n]): (usize, [f64; 4])| {
        serde_json::json!({"type": "Feature", "id": id, "properties": {},
            "geometry": {"type": "Polygon", "coordinates": [[[w, s], [e, s], [e, n], [w, n], [w, s]]]}})
    };
    let style = serde_json::json!({
        "version": 8,
        "projection": {"type": ["interpolate", ["linear"], ["zoom"], 0, "vertical-perspective", 5, "mercator"]},
        "sources": {"s": {"type": "geojson", "data": {"type": "FeatureCollection",
            "features": areas.into_iter().enumerate().map(fill).collect::<Vec<_>>()}}},
        "layers": [{"id": "l", "type": "fill", "source": "s"}],
    });
    let (mut seen, mut wrong) = ([0; 3], Vec::new());
    for (center, zoom, bearing) in
        [([139., 60.], 0.5, 0.), ([139., 82.], 0.5, 0.), ([-100., 70.], 0.5, 40.), ([-60., 20.], 1.6, 0.)]
    {
        let view = View { center, zoom, bearing, width: 256, height: 256, pixel_ratio: 1., margin: 0, tiled: false };
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        r.enable_feature_queries();
        r.gpu_frame().unwrap();
        let index = r.take_feature_index().unwrap();
        let warp = r.active_warp().unwrap();
        for (lng, lat) in (-180..180).step_by(4).flat_map(|x| (-76..=76).step_by(4).map(move |y| (x as f64, y as f64)))
        {
            // Not where a pixel more or less matters.
            let near = |[w, s, e, n]: [f64; 4], pad: f64| {
                (w - pad..e + pad).contains(&lng) && (s - pad..n + pad).contains(&lat)
            };
            let turn = (lng - center[0] + 540.).rem_euclid(360.) - 180.;
            let at = |turn: f64, lat| warp.world_to_screen([tile::mercator_x(center[0] + turn), tile::mercator_y(lat)]);
            let [x, y] = at(turn, lat).map(f64::floor);
            let around = [(3., 0.), (-3., 0.), (0., 3.), (0., -3.)];
            if areas.iter().any(|&a| near(a, 3.) != near(a, -3.))
                || !around.iter().all(|(dx, dy)| at(turn + dx, lat + dy)[0].is_finite())
                || !(0. ..256.).contains(&x)
                || !(0. ..256.).contains(&y)
            {
                continue;
            }
            let expected: Vec<usize> = (0..3).filter(|&i| near(areas[i], 0.)).collect();
            expected.iter().for_each(|&i| seen[i] += 1);
            let out = index.query_json(&serde_json::json!({"bounds": [x, y, x, y]}).to_string()).unwrap();
            let hits: Vec<serde_json::Value> = serde_json::from_str(&out).unwrap();
            let hits: Vec<_> = hits.iter().map(|hit| hit["id"].as_f64().unwrap() as usize).collect();
            if hits != expected {
                wrong.push(([lng, lat], [x, y], center, hits, expected));
            }
        }
    }
    assert!(seen.iter().all(|&n| n > 20), "{seen:?}");
    // Masks of tiles have small gaps near a pole.
    assert!(wrong.len() <= 5, "{wrong:?}");
}

/// A view of a tilted camera, and the features found at each pixel that has one.
fn draw_tilted(style: &serde_json::Value, view: View, pitch: f64) -> (Vec<[u8; 4]>, crate::FeatureIndex) {
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    assert!(r.set_pitch(pitch));
    r.enable_feature_queries();
    assert!(r.needs().is_empty());
    let pixels = r.render().unwrap().as_chunks::<4>().0.to_vec();
    r.settle_hits();
    let mut index = r.take_feature_index().unwrap();
    index.complete();
    (pixels, *index)
}

fn hits_at(index: &crate::FeatureIndex, x: usize, y: usize) -> Vec<serde_json::Value> {
    let [x, y] = [x, y].map(|v| v as f64 + 0.5);
    serde_json::from_str(&index.query_json(&serde_json::json!({"bounds": [x, y, x, y]}).to_string()).unwrap()).unwrap()
}

#[test]
fn lines_that_go_on_behind_a_tilted_camera_show_up_to_it() {
    // Both ends are far away, and the overzoomed tile has no point of the line in between.
    let line = |coordinates| {
        serde_json::json!({"type": "Feature", "properties": {},
            "geometry": {"type": "LineString", "coordinates": coordinates}})
    };
    for (projection, bearing, paint) in [
        ("mercator", 0., serde_json::json!({})),
        ("mercator", 50., serde_json::json!({})),
        ("mercator", -130., serde_json::json!({"line-gradient": ["step", ["line-progress"], "red", 2, "blue"]})),
        ("vertical-perspective", 0., serde_json::json!({})),
        ("vertical-perspective", 140., serde_json::json!({})),
    ] {
        let mut paint = paint;
        paint["line-width"] = 12.into();
        paint["line-color"] = "red".into();
        let style = serde_json::json!({
            "version": 8,
            "projection": {"type": projection},
            "sources": {"s": {"type": "geojson", "maxzoom": 14, "lineMetrics": true,
                "data": line(serde_json::json!([[50.001, -1.], [50.001, 1.]]))}},
            "layers": [{"id": "l", "type": "line", "source": "s", "paint": paint}],
        });
        let view = View {
            center: [50.001, -0.0006],
            zoom: 18.,
            bearing,
            width: 128,
            height: 128,
            pixel_ratio: 1.,
            margin: 0,
            tiled: false,
        };
        let (pixels, index) = draw_tilted(&style, view, 60.);
        // Through the middle and out of the view on both sides, without a gap.
        let (sin, cos) = bearing.to_radians().sin_cos();
        for step in -60..=60 {
            // On the screen the map is half as high, and the line is straight.
            let (dx, dy) = (-sin, -cos * 0.5);
            let k = f64::from(step) / dx.abs().max(dy.abs());
            let (x, y) = ((64. + k * dx) as usize, (64. + k * dy) as usize);
            assert_eq!(pixels[y * 128 + x], [255, 0, 0, 255], "{projection} {bearing} {x} {y}");
            assert_eq!(hits_at(&index, x, y).len(), 1, "{projection} {bearing} {x} {y}");
        }
    }
}

#[test]
fn fills_reach_the_pole_next_to_a_tilted_camera() {
    let sector = |i: usize| {
        let [w, e] = [i, i + 1].map(|i| -180. + 22.5 * i as f64);
        serde_json::json!({"type": "Feature", "properties": {"i": i, "c": if i.is_multiple_of(2) { "red" } else { "blue" }},
            "geometry": {"type": "Polygon",
                "coordinates": [[[w, 60.], [e, 60.], [e, 85.051129], [w, 85.051129], [w, 60.]]]}})
    };
    let style = serde_json::json!({
        "version": 8,
        "projection": {"type": "globe"},
        "sources": {"s": {"type": "geojson", "data": {"type": "FeatureCollection",
            "features": (0..16).map(sector).collect::<Vec<_>>()}}},
        "layers": [
            {"id": "b", "type": "background", "paint": {"background-color": "lime"}},
            {"id": "l", "type": "fill", "source": "s", "paint": {"fill-color": ["get", "c"], "fill-antialias": false}},
        ],
    });
    // At 8 the edge of Mercator is far behind the camera.
    for (lat, zoom, bearing, pitch) in
        [(85., 3., 0., 60.), (89.9, 8., 0., 60.), (89.9, 8., 180., 60.), (89., 4., 40., 50.), (89., 4., 0., 0.)]
    {
        let view = View {
            center: [30., lat],
            zoom,
            bearing,
            width: 128,
            height: 256,
            pixel_ratio: 1.,
            margin: 0,
            tiled: false,
        };
        let warp = crate::reproject::Warp::new_tilted_globe(&view, 1., pitch).0;
        let (pixels, index) = draw_tilted(&style, view, pitch);
        let mut ground = Vec::new();
        for y in 0..256 {
            let mut row = Vec::new();
            warp.fill_inner_world_row(y, &mut row);
            ground.extend(row);
        }
        let (mut seen, mut wrong) = (0, 0);
        for (i, px) in pixels.iter().enumerate() {
            let (x, y) = (i % 128, i / 128);
            let lng = ground[i][0];
            if lng.is_nan() {
                continue;
            }
            assert_ne!(*px, [0, 255, 0, 255], "{lat} {zoom} {bearing} {pitch}: {x} {y}");
            // Away from the sides, which meet at the pole.
            let along = lng.rem_euclid(1.) * 16.;
            if !(0.1..0.9).contains(&along.fract()) {
                continue;
            }
            seen += 1;
            let sector = along as usize;
            let color = if sector.is_multiple_of(2) { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
            let found = i % 11 != 0
                || hits_at(&index, x, y).iter().any(|hit| hit["properties"]["i"].as_f64() == Some(sector as f64));
            wrong += usize::from(*px != color || !found);
        }
        assert!(seen > 10_000, "{seen}");
        assert!(wrong < 30, "{wrong} at {lat} {zoom} {bearing} {pitch}");
    }
}

#[test]
fn a_slight_tilt_does_not_move_the_offset_of_a_line() {
    // At zoom 0 a globe splits its lines into short pieces. Those of a flat map stay whole.
    let style = serde_json::json!({
        "version": 8,
        "sources": {"s": {"type": "geojson", "data": {"type": "LineString",
            "coordinates": [[-15.4, 16.9], [-50.8, 37.3]]}}},
        "layers": [{"id": "l", "type": "line", "source": "s", "layout": {"line-cap": "round"},
            "paint": {"line-width": 12, "line-offset": 19}}],
    });
    let view = View {
        center: [-33., 27.],
        zoom: 0.34,
        bearing: 0.,
        width: 256,
        height: 256,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    };
    let [level, tilted] = [0., 0.01].map(|pitch| draw_tilted(&style, view, pitch).0);
    let far = level.iter().zip(&tilted).filter(|(a, b)| a[3].abs_diff(b[3]) > 64).count();
    assert!(level.iter().filter(|p| p[3] == 255).count() > 500 && far == 0, "{far}");
}
