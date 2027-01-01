//! Views in other coordinate systems.

use super::*;

#[test]
fn interleaved_projected_cameras_reuse_only_matching_meshes() {
    let style = r#"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[1.01,1.01],[1.025,1.01],[1.025,1.025],[1.01,1.025],[1.01,1.01]]]}}},"layers":[{"id":"a","type":"fill","source":"g"}]}"#;
    let a = reproject::ProjectedView {
        projjson: test_crs::geographic(),
        bbox: [1., 1., 1.04, 1.04],
        bearing: 0.,
        width: 96,
        height: 96,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    };
    let b = reproject::ProjectedView { bearing: 23., margin: 3, pixel_ratio: 2., ..a.clone() };
    let make = || Renderer::new(style, View::tile(0, 0, 0, 128)).unwrap();
    let mut r = make();
    r.set_projected_view(&a).unwrap();
    let camera = r.view;
    let first = Rc::clone(r.active_warp().unwrap());
    let expected = r.render().unwrap();
    assert!(expected.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
    r.reuse_projected_views(true);
    r.set_projected_view(&b).unwrap();
    assert!(Rc::ptr_eq(&first.grids, &r.active_warp().unwrap().grids));
    let mut fresh = make();
    fresh.set_projected_view(&b).unwrap();
    assert!(r.render().unwrap() == fresh.render().unwrap());
    let bad = reproject::ProjectedView { projjson: "{}".into(), ..a.clone() };
    assert!(r.set_projected_view(&bad).is_err());
    r.set_projected_view(&a).unwrap();
    assert_eq!(r.view, camera);
    assert!(Rc::ptr_eq(&first, r.active_warp().unwrap()));
    assert!(r.render().unwrap() == expected);
    for n in 1..=5 {
        r.set_projected_view(&reproject::ProjectedView { bearing: n as f64, ..a.clone() }).unwrap();
    }
    assert_eq!(r.projection.suspended().unwrap().len(), 3);
    r.set_projected_view(&a).unwrap();
    assert!(!Rc::ptr_eq(&first, r.active_warp().unwrap()));
    let other = reproject::ProjectedView { projjson: format!("{} ", a.projjson), ..a };
    r.set_projected_view(&other).unwrap();
    assert!(!Rc::ptr_eq(&first.grids, &r.active_warp().unwrap().grids));
    assert!(r.projection.suspended().unwrap().is_empty());
    r.reuse_projected_views(false);
    assert!(r.projection.suspended().is_none());
}

#[test]
fn buffered_symbols_on_smooth_polar_tiles_stay_in_their_world() {
    let mut r = Renderer::new(r#"{"version":8,"sources":{},"layers":[]}"#, View::tile(0, 0, 0, 64)).unwrap();
    r.set_projected_view(&reproject::ProjectedView {
        projjson: test_crs::projected("Orthographic", test_crs::WGS84, &[("Latitude of natural origin", 90.)]),
        bbox: [-900000., -900000., 900000., 900000.],
        bearing: 0.,
        width: 96,
        height: 96,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    })
    .unwrap();
    let t = r.transform.reprojected(r.active_warp().unwrap().clone());
    let ctx = r.ctx_for(&t);
    for (x, edge, sign) in [(0, 0., -1.), (4095, render::EXTENT, 1.)] {
        let tile = RenderTile { canonical: TileId { z: 12, x, y: 128 }, overscaled_z: 12, wrap: 0 };
        assert!(ctx.tile_screen_quad(&tile).is_some());
        let proj = symbol::placement::TileProjection::new(&ctx, &tile, 0.);
        assert!(proj.in_domain([edge - sign, 4096.]));
        assert!(!proj.in_domain([edge + sign, 4096.]));
    }
}

#[test]
fn projected_symbol_cache_tracks_output_density_when_the_picture_is_downscaled() {
    let style = r#"{"version":8,"sprite":"/sheet","sources":{"g":{"type":"geojson","data":{"type":"Point","coordinates":[0,84]}}},"layers":[{"id":"marker","source":"g","type":"symbol","layout":{"icon-image":"red"}}]}"#;
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 64)).unwrap();
    let view = reproject::ProjectedView {
        projjson: test_crs::projected("Orthographic", test_crs::WGS84, &[("Latitude of natural origin", 90.)]),
        bbox: [-900000., -900000., 900000., 900000.],
        bearing: 0.,
        width: 96,
        height: 96,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    };
    r.set_projected_view(&view).unwrap();
    assert!(r.transform.pixel_ratio < view.pixel_ratio);
    r.provide("/sheet.json", Some(br#"{"red":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
    r.provide("/sheet.png", Some(&encode_png(&[255, 0, 0, 255].repeat(64), 8, 8).unwrap()));
    let img = r.render_frame(0, None).unwrap().0;
    assert!(img.as_chunks::<4>().0.contains(&[255, 0, 0, 255]));
    let mut found = false;
    for buckets in r.sources["g"].buckets().unwrap().borrow().values() {
        for key in buckets.borrow().keys() {
            if let render::BucketKey::Symbol { pixel_ratio, .. } = key {
                found = true;
                assert_eq!(f64::from_bits(*pixel_ratio), view.pixel_ratio);
            }
        }
    }
    assert!(found);
}

#[test]
fn empty_projected_view_preserves_the_active_sprite_density() {
    let style = r#"{"version":8,"sprite":"/sheet","sources":{},"layers":[{"id":"b","type":"background","paint":{"background-pattern":"red"}}]}"#;
    let crs = test_crs::projected("Orthographic", test_crs::WGS84, &[]);
    let png = encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap();
    for (ratio, suffix, other) in [(1., "", 2.), (2., "@2x", 1.)] {
        let view = View { pixel_ratio: ratio, tiled: false, ..View::tile(0, 0, 0, 64) };
        let mut r = Renderer::new(style, view).unwrap();
        r.provide(
            &format!("/sheet{suffix}.json"),
            Some(br#"{"red":{"x":0,"y":0,"width":4,"height":4,"pixelRatio":1}}"#),
        );
        r.provide(&format!("/sheet{suffix}.png"), Some(&png));
        let first = r.render().unwrap();
        assert!(first.as_chunks::<4>().0.contains(&[255, 0, 0, 255]));
        let empty = reproject::ProjectedView {
            projjson: crs.clone(),
            bbox: [9e6, 9e6, 10e6, 10e6],
            bearing: 0.,
            width: 64,
            height: 64,
            pixel_ratio: other,
            margin: 0,
            tiled: false,
        };
        r.set_projected_view(&empty).unwrap();
        assert!(r.needs().is_empty());
        let blank = r.render().unwrap();
        assert_eq!(r.probe.path.get(), FramePath::Empty);
        assert_eq!(blank.len(), (64 * other as usize).pow(2) * 4);
        assert!(blank.iter().all(|&byte| byte == 0));
        r.set_view(view);
        assert!(r.needs().is_empty());
        assert_eq!(r.render().unwrap(), first);

        // Even a style change while the view is empty must leave the
        // new sprite sources aligned with the last usable camera.
        r.set_projected_view(&empty).unwrap();
        r.set_style(&style.replace("/sheet", "/new")).unwrap();
        r.set_view(view);
        let urls: Vec<_> = r.needs().into_iter().map(|need| need.url).collect();
        assert_eq!(urls, [format!("/new{suffix}.json"), format!("/new{suffix}.png")]);
    }
}

#[test]
fn projected_tile_views_join_and_margin_changes_nothing() {
    // Overlapping icons around the border of the tiles 2/1/1 and 2/2/1 of a longlat grid. A
    // projected view's size includes its margin: the tile's border is inside it.
    let features: Vec<_> = (0..120)
        .map(|i| {
            let (lng, lat) = (((i * 37) % 41) as f64 / 41.0 * 16.0 - 8.0, ((i * 53) % 97) as f64 / 97.0 * 60.0 + 5.0);
            serde_json::json!({"type": "Feature", "properties": {}, "geometry": {"type": "Point", "coordinates": [lng, lat]}})
        })
        .collect();
    let style = serde_json::json!({"version": 8, "sprite": "/sprite", "sources": {"g": {"type": "geojson", "buffer": 512, "data": {"type": "FeatureCollection", "features": features}}}, "layers": [
        {"id": "points", "type": "symbol", "source": "g", "layout": {"icon-image": "marker", "icon-size": 3}},
    ]})
    .to_string();
    let png = encode_png(&[0, 0, 0, 255].repeat(64), 8, 8).unwrap();
    let grid = reproject::TileMatrixSet::Quad { origin: [-180.0, 180.0], extent_at_zoom0: 360.0 };
    let render = |x: u32, margin: u32| {
        let view = reproject::ProjectedView::tile(&test_crs::geographic(), &grid, 2, x, 1, 512).unwrap();
        let mut r = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&reproject::ProjectedView { margin, ..view }).unwrap();
        for need in r.needs() {
            let json = r#"{"marker":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
            r.provide(&need.url, Some(if need.url.ends_with(".json") { json.as_bytes() } else { &png }));
        }
        assert!(r.needs().is_empty());
        r.render().unwrap()
    };
    let (left, right) = (render(1, 0), render(2, 0));
    let row = |rgba: &[u8], y: usize, x: usize| rgba[(y * 512 + x) * 4 + 3] > 0;
    assert!((0..512).all(|y| row(&left, y, 511) == row(&right, y, 0)));
    assert!((0..512).any(|y| row(&left, y, 511)));
    assert!(left == render(1, 64), "tile 2/1/1");
    assert!(right == render(2, 64), "tile 2/2/1");
}

#[test]
fn projected_compact_margin_matches_zero_margin_with_bearing_and_data_driven_paint() {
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
                            "properties": {"c": "#cc4422", "o": 0.75},
                            "geometry": {"type": "Polygon", "coordinates": [[[8.0, 48.0], [16.0, 48.0], [16.0, 54.0], [8.0, 54.0], [8.0, 48.0]]]}
                        },
                        {
                            "type": "Feature",
                            "properties": {"c": "#2266cc", "r": 6.0},
                            "geometry": {"type": "Point", "coordinates": [12.0, 51.0]}
                        }
                    ]
                }
            }
        },
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "#eef4f8"}},
            {"id": "poly", "type": "fill", "source": "g", "filter": ["==", ["geometry-type"], "Polygon"],
                "paint": {"fill-color": ["get", "c"], "fill-opacity": ["get", "o"], "fill-outline-color": "#112233"}},
            {"id": "pt", "type": "circle", "source": "g", "filter": ["==", ["geometry-type"], "Point"],
                "paint": {"circle-color": ["get", "c"], "circle-radius": ["get", "r"], "circle-stroke-width": 1.5}}
        ]
    })
    .to_string();
    let crs = test_crs::projected(
        "Lambert Azimuthal Equal Area",
        test_crs::WGS84,
        &[
            ("Latitude of natural origin", 52.0),
            ("Longitude of natural origin", 10.0),
            ("False easting", 4321000.0),
            ("False northing", 3210000.0),
        ],
    );
    let render = |margin| {
        let mut r = Renderer::new(&style, View::tile(0, 0, 0, 64)).unwrap();
        r.set_projected_view(&reproject::ProjectedView {
            projjson: crs.clone(),
            bbox: [4_100_000.0, 2_800_000.0, 4_800_000.0, 3_500_000.0],
            bearing: 17.0,
            width: 63,
            height: 63,
            pixel_ratio: 1.5,
            margin,
            tiled: false,
        })
        .unwrap();
        r.render().unwrap()
    };
    let zero = render(0);
    let padded = render(13);
    assert!(zero.iter().any(|&b| b != 0));
    assert!(zero == padded);
}

#[test]
fn projected_fill_rounds_outer_and_hole_before_subdivision() {
    let style = r#"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Polygon",
            "coordinates":[[[-90,60],[90,60],[90,-60],[-90,-60],[-90,60]],
                           [[-45,30],[-45,-30],[45,-30],[45,30],[-45,30]]]}}},
            "layers":[{"id":"a","type":"fill","source":"g","paint":{
                "fill-antialias":false,"fill-rounded-corner-distance":5000000}}]}"#;
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    r.set_projected_view(&reproject::ProjectedView {
        projjson: test_crs::geographic(),
        bbox: [-180., -90., 180., 90.],
        bearing: 0.,
        width: 720,
        height: 360,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    })
    .unwrap();
    let pixels = r.render().unwrap();
    let alpha = |x: usize, y: usize| pixels[(720 * y + x) * 4 + 3];
    assert_eq!(alpha(185, 65), 0); // Inside the original outer corner.
    assert_eq!(alpha(272, 122), 255); // Inside the original hole corner.
    assert_eq!(alpha(360, 180), 0);
}

#[test]
fn projected_geometry_is_released_after_the_last_shared_layer() {
    let style = r#"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[-70,0],[60,15],[40,60],[-70,0]]]}}},"layers":[
            {"id":"a","type":"fill","source":"g"},
            {"id":"b","type":"fill","source":"g","paint":{"fill-opacity":0.5}},
            {"id":"c","type":"line","source":"g"}
        ]}"#;
    let view = reproject::ProjectedView {
        projjson: test_crs::geographic(),
        bbox: [-180., -90., 180., 90.],
        bearing: 0.,
        width: 512,
        height: 256,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    };
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    r.set_projected_view(&view).unwrap();
    assert!(r.needs().is_empty());
    let count =
        |r: &Renderer| r.sources["g"].buckets().unwrap().borrow().values().map(|b| b.borrow().len()).sum::<usize>();
    let expected = r.render().unwrap();
    assert!(count(&r) >= 2);
    r.set_keep_buckets(false);
    assert!(r.render().unwrap() == expected);
    assert_eq!(count(&r), 0);
}

#[test]
fn projected_bearing_matches_the_mercator_camera() {
    // EPSG:3857 as a projected view draws what the Mercator camera of the same bearing does:
    // fills, their patterns, lines, circles and icons that rotate with the map.
    let style = r##"{"version":8,"sprite":"/sprite","sources":{"g":{"type":"geojson","data":{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{},"geometry":{"type":"Polygon","coordinates":[[[-40,-10],[30,-25],[45,30],[-10,45],[-40,-10]]]}},
            {"type":"Feature","properties":{},"geometry":{"type":"LineString","coordinates":[[-60,40],[0,10],[60,-45]]}},
            {"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[-30,-20]}}]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"f","type":"fill","source":"g","filter":["==","$type","Polygon"],"paint":{"fill-pattern":"marker"}},
            {"id":"l","type":"line","source":"g","filter":["==","$type","LineString"],"paint":{"line-width":6,"line-color":"#080"}},
            {"id":"c","type":"circle","source":"g","filter":["==","$type","Point"],"paint":{"circle-radius":20,"circle-color":"#00f"}},
            {"id":"s","type":"symbol","source":"g","filter":["==","$type","Point"],"layout":{"icon-image":"marker","icon-size":3,"icon-rotation-alignment":"map"}}]}"##;
    // An 8 px image without symmetry: black, with a red and a (smaller) yellow corner.
    let mut image = Vec::new();
    for i in 0..64 {
        image.extend(match (i % 8, i / 8) {
            (x, y) if x < 4 && y < 4 => [255, 0, 0, 255],
            (x, y) if x >= 6 && y < 2 => [255, 255, 0, 255],
            _ => [0, 0, 0, 255],
        });
    }
    let png = encode_png(&image, 8, 8).unwrap();
    let render = |r: &mut Renderer| {
        for need in r.needs() {
            let json = br#"{"marker":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
            r.provide(&need.url, Some(if need.url.ends_with(".json") { json } else { &png }));
        }
        r.render().unwrap()
    };
    // Zoom 1 on 256 px: 128 px of 2πR / 1024 m around the origin.
    let h = 128.0 * 2.0 * std::f64::consts::PI * 6378137.0 / 1024.0;
    let different = |bearing: f64, projected_bearing: f64| {
        let camera = View {
            center: [0.0, 0.0],
            zoom: 1.0,
            bearing,
            width: 256,
            height: 256,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let expected = render(&mut Renderer::new(style, camera).unwrap());
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        let view = reproject::ProjectedView {
            projjson: test_crs::projected("Popular Visualisation Pseudo Mercator", test_crs::WGS84, &[]),
            bbox: [-h, -h, h, h],
            bearing: projected_bearing,
            width: 256,
            height: 256,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        r.set_projected_view(&view).unwrap();
        let actual = render(&mut r);
        let far = |(a, b): (&[u8], &[u8])| a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > 64);
        expected.chunks(4).zip(actual.chunks(4)).filter(|&p| far(p)).count() as f64 / (256.0 * 256.0)
    };
    for bearing in [0.0, 30.0, -135.0] {
        let d = different(bearing, bearing);
        assert!(d < 0.001, "bearing {bearing}: {:.2}% of the pixels differ", d * 100.0);
    }
    // Not by accident: another bearing is another picture.
    assert!(different(30.0, 0.0) > 0.1);
}

#[test]
fn changing_projections_keep_only_geometry_drawn_again() {
    let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Polygon",
            "coordinates":[[[2,2],[8,2],[8,8],[2,8],[2,2]]]}}},"layers":[
            {"id":"f","type":"fill","source":"g","paint":{"fill-color":"#f00"}},
            {"id":"l","type":"line","source":"g","paint":{"line-color":"#00f"}}]}"##;
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    r.set_keep_buckets(true);
    r.reuse_projected_views(true);
    let mut draw = |lng: f64| {
        let e = 1e6;
        let projjson = test_crs::projected(
            "Azimuthal Equidistant",
            test_crs::WGS84,
            &[("Latitude of natural origin", 5.), ("Longitude of natural origin", lng)],
        );
        let view = reproject::ProjectedView::fit(&projjson, [-e, -e, e, e], 64, 1., 0);
        r.set_projected_view(&view).unwrap();
        r.render().unwrap();
        // Another camera in the same CRS is no return to it.
        r.set_projected_view(&reproject::ProjectedView { bearing: 10.0, ..view }).unwrap();
        r.render().unwrap();
        let kept: std::collections::HashSet<_> = r
            .sources
            .values()
            .flat_map(|s| {
                s.buckets()
                    .unwrap()
                    .borrow()
                    .values()
                    .flat_map(|b| b.borrow().keys().copied().collect::<Vec<_>>())
                    .collect::<Vec<_>>()
            })
            .filter_map(|k| match k {
                render::BucketKey::Geometry { crs, .. } => crs,
                _ => None,
            })
            .collect();
        (kept.len(), kept.contains(&r.active_warp().unwrap().crs_key))
    };
    assert_eq!(draw(5.0), (1, true));
    // The steps of a drag are dropped.
    for i in 0..10 {
        assert_eq!(draw(6.0 + i as f64 / 10.0), (1, true));
    }
    // Taking turns keeps both once each has come back.
    assert_eq!([draw(5.0), draw(7.0), draw(5.0), draw(7.0)], [(1, true), (1, true), (1, true), (2, true)]);
    assert_eq!([draw(5.0), draw(5.0), draw(7.0)], [(2, true); 3]);
    // Up to a limit.
    for i in 0..20 {
        let (kept, current) = draw(10.0 + (i % 6) as f64);
        assert!(kept <= MAX_RECENT_CRS && current);
    }
    for i in 0..12 {
        draw(20.0 + (i % 4) as f64);
    }
    assert_eq!(draw(20.0), (4, true));
}

#[test]
fn projected_view_projects_fills_and_symbols() {
    // A 2°–8° square and an icon at (5°, 5°), both projected.
    let style = r##"{"version":8,"sprite":"/sprite","sources":{"g":{"type":"geojson","data":{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{},"geometry":{"type":"Polygon","coordinates":[[[2,2],[8,2],[8,8],[2,8],[2,2]]]}},
            {"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[5,5]}}]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"f","type":"fill","source":"g","filter":["==","$type","Polygon"],"paint":{"fill-color":"#f00"}},
            {"id":"s","type":"symbol","source":"g","filter":["==","$type","Point"],"layout":{"icon-image":"marker"}}]}"##;
    let png = encode_png(&[0, 0, 255, 255].repeat(64), 8, 8).unwrap();
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    let render = |r: &mut Renderer, view: Option<&reproject::ProjectedView>| {
        if let Some(view) = view {
            r.set_projected_view(view).unwrap();
        }
        for need in r.needs() {
            let json = br#"{"marker":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
            r.provide(&need.url, Some(if need.url.ends_with(".json") { json } else { &png }));
        }
        r.render().unwrap()
    };
    let at = |rgba: &[u8], w: usize, x: f64, y: f64| -> [u8; 4] {
        let i = (y as usize * w + x as usize) * 4;
        rgba[i..i + 4].try_into().unwrap()
    };
    let (red, white, blue) = ([255, 0, 0, 255], [255, 255, 255, 255], [0, 0, 255, 255]);
    // Longlat 0°–10°, 10 px per degree: the square spans pixels 20–80 on both axes.
    // A margin renders more around the box and is cropped.
    for margin in [0, 16] {
        let ll = reproject::ProjectedView {
            projjson: test_crs::geographic(),
            bbox: [0.0, 0.0, 10.0, 10.0],
            bearing: 0.0,
            width: 100,
            height: 100,
            pixel_ratio: 1.0,
            margin,
            tiled: false,
        };
        let rgba = render(&mut r, Some(&ll));
        assert_eq!(rgba.len(), 100 * 100 * 4);
        for (x, y, c) in [
            (18.5, 30.5, white),
            (21.5, 30.5, red),
            (78.5, 70.5, red),
            (81.5, 70.5, white),
            (30.5, 18.5, white),
            (30.5, 21.5, red),
            (70.5, 81.5, white),
        ] {
            assert_eq!(at(&rgba, 100, x, y), c, "margin {margin} ({x}, {y})");
        }
        // The 8 px icon is centered on (5°, 5°), axis-aligned and unscaled.
        for (x, y, c) in [
            (46.5, 46.5, blue),
            (53.5, 53.5, blue),
            (45.5, 50.5, red),
            (54.5, 50.5, red),
            (50.5, 45.5, red),
            (50.5, 54.5, red),
        ] {
            assert_eq!(at(&rgba, 100, x, y), c, "margin {margin} icon ({x}, {y})");
        }
    }
    // Wholly past the pole: transparent, without fetching. Straddling the Mercator limit:
    // drawn up to the pole.
    let pole = reproject::ProjectedView {
        projjson: test_crs::geographic(),
        bbox: [0.0, 95.0, 10.0, 105.0],
        bearing: 0.0,
        width: 10,
        height: 10,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    assert_eq!(render(&mut r, Some(&pole)), vec![0; 10 * 10 * 4]);
    let edge = reproject::ProjectedView {
        projjson: test_crs::geographic(),
        bbox: [0.0, 80.0, 10.0, 90.0],
        bearing: 0.0,
        width: 10,
        height: 10,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let rgba = render(&mut r, Some(&edge));
    assert_eq!((at(&rgba, 10, 5.5, 1.5), at(&rgba, 10, 5.5, 8.5)), (white, white));
    // UTM 31N (central meridian 3°), 2 km per CSS px at pixel ratio 2: the icon stays a
    // 16-device-pixel square at the projected point.
    let utm = test_crs::projected(
        "Transverse Mercator",
        test_crs::WGS84,
        &[
            ("Longitude of natural origin", 3.0),
            ("Scale factor at natural origin", 0.9996),
            ("False easting", 500_000.0),
        ],
    );
    let p = reproject::ProjectedView {
        projjson: utm.clone(),
        bbox: [300_000.0, 0.0, 1_100_000.0, 1_000_000.0],
        bearing: 0.0,
        width: 400,
        height: 500,
        pixel_ratio: 2.0,
        margin: 0,
        tiled: false,
    };
    let rgba = render(&mut r, Some(&p));
    let (w, h) = (800, 1000);
    assert_eq!(rgba.len(), w * h * 4);
    let warp = r.active_warp().unwrap();
    let lat = 5f64;
    let [cx, cy] = warp.world_to_screen([tile::mercator_x(5.0), tile::mercator_y(lat)]);
    for (dx, dy, c) in [
        (-6.0, -6.0, blue),
        (6.0, 6.0, blue),
        (-6.0, 6.0, blue),
        (-10.0, 0.0, red),
        (10.0, 0.0, red),
        (0.0, -10.0, red),
        (0.0, 10.0, red),
    ] {
        assert_eq!(at(&rgba, w, cx + dx, cy + dy), c, "UTM icon ({dx}, {dy}) around ({cx}, {cy})");
    }
    // Back to a Mercator camera.
    r.set_view(View::tile(0, 0, 0, 64));
    assert!(!r.projection.is_active());
    assert_eq!(render(&mut r, None).len(), 64 * 64 * 4);
}

#[test]
fn geostationary_full_disk_hides_the_far_side() {
    // Icons that always show, one under the satellite (140.7°E) and one on the far side.
    let style = r##"{"version":8,"sprite":"/sprite","sources":{"p":{"type":"geojson","data":{"type":"MultiPoint","coordinates":[[140.7,0],[-40,0]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"s","type":"symbol","source":"p","layout":{"icon-image":"marker","icon-allow-overlap":true,"icon-ignore-placement":true}}]}"##;
    let png = encode_png(&[0, 0, 255, 255].repeat(64), 8, 8).unwrap();
    let r = 5_500_000.0;
    let view = reproject::ProjectedView {
        projjson: test_crs::himawari(),
        bbox: [-r, -r, r, r],
        bearing: 0.0,
        width: 128,
        height: 128,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let mut renderer = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    renderer.set_projected_view(&view).unwrap();
    for need in renderer.needs() {
        let json = br#"{"marker":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
        renderer.provide(&need.url, Some(if need.url.ends_with(".json") { json } else { &png }));
    }
    let rgba = renderer.render().unwrap();
    let at = |x: usize, y: usize| -> [u8; 4] { rgba[(y * 128 + x) * 4..][..4].try_into().unwrap() };
    // The disk (about 0.8 of the box wide) is drawn, space around it is empty, the icon under
    // the satellite is at the center and the one on the far side nowhere.
    assert_eq!((at(64, 64), at(64, 20), at(2, 2)), ([0, 0, 255, 255], [255, 255, 255, 255], [0, 0, 0, 0]));
    assert_eq!(rgba.as_chunks::<4>().0.iter().filter(|p| **p == [0, 0, 255, 255]).count(), 64);
}

#[test]
fn geometry_around_the_antipode_stays_off_the_map() {
    // LAEA Europe's antipode (52°S, 170°W) maps to the rim of its disk, far outside Europe:
    // a polygon around it and lines through it must not be drawn across the view as chords.
    let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{},"geometry":{"type":"Polygon","coordinates":[[[-176,-58],[-164,-58],[-164,-46],[-176,-46],[-176,-58]]]}},
            {"type":"Feature","properties":{},"geometry":{"type":"MultiLineString","coordinates":[[[-170,-80],[-170,-20]],[[-180,-52],[180,-52]]]}}]}}},
            "layers":[{"id":"f","type":"fill","source":"g","paint":{"fill-color":"#f00"}},
            {"id":"l","type":"line","source":"g","paint":{"line-color":"#00f","line-width":3}}]}"##;
    let view = reproject::ProjectedView {
        projjson: test_crs::projected(
            "Lambert Azimuthal Equal Area",
            test_crs::GRS80,
            &[
                ("Latitude of natural origin", 52.0),
                ("Longitude of natural origin", 10.0),
                ("False easting", 4_321_000.0),
                ("False northing", 3_210_000.0),
            ],
        ),
        bbox: [1_000_000.0, 0.0, 8_000_000.0, 7_000_000.0],
        bearing: 0.0,
        width: 64,
        height: 64,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let mut renderer = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    renderer.set_projected_view(&view).unwrap();
    assert!(renderer.needs().is_empty());
    assert!(renderer.render().unwrap().iter().all(|&v| v == 0));
}

#[test]
fn projected_vectors_keep_screen_pixel_sizes_and_tile_seams() {
    let render = |style: &str, view: &reproject::ProjectedView| -> (Vec<u8>, Renderer) {
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(view).unwrap();
        assert!(r.needs().is_empty());
        (r.render().unwrap(), r)
    };
    // 50–60° from Himawari's nadir the disk is compressed about 2× radially; a 6 px meridian line
    // and a 6 px circle there keep their screen sizes.
    let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{},"geometry":{"type":"LineString","coordinates":[[200.7,-30],[200.7,30]]}},
            {"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[190,25]}}]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"l","type":"line","source":"g","filter":["==","$type","LineString"],"paint":{"line-color":"#00f","line-width":6}},
            {"id":"c","type":"circle","source":"g","filter":["==","$type","Point"],"paint":{"circle-color":"#f00","circle-radius":6}}]}"##;
    let r = 5_500_000.0;
    let geos = reproject::ProjectedView {
        projjson: test_crs::himawari(),
        bbox: [-r, -r, r, r],
        bearing: 0.0,
        width: 256,
        height: 256,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let (rgba, renderer) = render(style, &geos);
    // Buckets split for projected views are cached apart from Mercator ones.
    let mut shared = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    for mercator in [false, true, false] {
        let rgba_shared = if mercator {
            shared.set_view(View::tile(1, 1, 0, 256));
            let fresh = Renderer::new(style, View::tile(1, 1, 0, 256)).unwrap().render().unwrap();
            assert_eq!(shared.render().unwrap(), fresh);
            continue;
        } else {
            shared.set_projected_view(&geos).unwrap();
            shared.render().unwrap()
        };
        assert!(rgba_shared == rgba);
    }
    let warp = renderer.active_warp().unwrap();
    let at = |x: usize, y: usize| -> [u8; 4] { rgba[(y * 256 + x) * 4..][..4].try_into().unwrap() };
    let run = |x0: usize, y0: usize, dx: usize, dy: usize, hit: &dyn Fn([u8; 4]) -> bool| {
        (0..256)
            .filter(|&k| {
                let (x, y) = (x0 + dx * k, y0 + dy * k);
                x < 256 && y < 256 && hit(at(x, y))
            })
            .count()
    };
    let blue = |p: [u8; 4]| p[2] > 200 && p[0] < 128;
    let red = |p: [u8; 4]| p[0] > 200 && p[2] < 128;
    let [lx, ly] = warp.world_to_screen([tile::mercator_x(200.7 - 360.0), tile::mercator_y(0.0)]);
    assert!(lx > 200.0 && lx < 250.0, "line toward the eastern limb: {lx}");
    let line = run(0, ly as usize, 1, 0, &blue);
    assert!((5..=7).contains(&line), "line {line} px wide at ({lx}, {ly})");
    let [cx, cy] = warp.world_to_screen([tile::mercator_x(190.0 - 360.0), tile::mercator_y(25.0)]);
    let (across, down) = (run(0, cy as usize, 1, 0, &red), run(cx as usize, 0, 0, 1, &red));
    assert!((11..=13).contains(&across) && (11..=13).contains(&down), "circle {across}×{down} px at ({cx}, {cy})");
    // A polygon over many tiles of a Japan Plane Rectangular view: no seams between tiles.
    let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[130,30],[150,30],[150,42],[130,42],[130,30]]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},{"id":"f","type":"fill","source":"g","paint":{"fill-color":"#f00"}}]}"##;
    let jgd = reproject::ProjectedView {
        projjson: test_crs::projected(
            "Transverse Mercator",
            test_crs::GRS80,
            &[
                ("Latitude of natural origin", 36.0),
                ("Longitude of natural origin", 139.833333333333),
                ("Scale factor at natural origin", 0.9999),
            ],
        ),
        bbox: [41_000.0, -30_000.0, 101_000.0, 30_000.0],
        bearing: 0.0,
        width: 256,
        height: 256,
        pixel_ratio: 2.0,
        margin: 0,
        tiled: false,
    };
    let (rgba, renderer) = render(style, &jgd);
    let tiles = renderer.resolve(&renderer.sources["g"]).0.len();
    assert!(tiles > 1, "{tiles} tiles");
    assert!(rgba.as_chunks::<4>().0.iter().all(|p| *p == [255, 0, 0, 255]));
}

#[test]
fn projected_dashes_restart_at_each_line_of_a_feature() {
    // Two lines meeting end to start: dashed as one MultiLineString or as two features, each
    // line's dashes count from its own start.
    let render = |data: &str| {
        let style = format!(
            r##"{{"version":8,"sources":{{"g":{{"type":"geojson","data":{data}}}}},
                "layers":[{{"id":"l","type":"line","source":"g","paint":{{"line-color":"#00f","line-width":2,"line-dasharray":[3,2]}}}}]}}"##
        );
        let view = reproject::ProjectedView {
            projjson: test_crs::geographic(),
            bbox: [-1.0, -1.0, 11.0, 11.0],
            bearing: 0.0,
            width: 120,
            height: 120,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        assert!(r.needs().is_empty());
        r.render().unwrap()
    };
    let (a, b) = ([[0.0, 0.0], [10.0, 0.0]], [[10.0, 0.0], [10.0, 10.0]]);
    let multi = render(&format!(r#"{{"type":"MultiLineString","coordinates":[{a:?},{b:?}]}}"#));
    let separate = render(&format!(
        r#"{{"type":"FeatureCollection","features":[{{"type":"Feature","properties":{{}},"geometry":{{"type":"LineString","coordinates":{a:?}}}}},{{"type":"Feature","properties":{{}},"geometry":{{"type":"LineString","coordinates":{b:?}}}}}]}}"#
    ));
    assert!(multi.iter().any(|&v| v != 0));
    assert!(multi == separate);
}

#[test]
fn small_projected_world_views_warp_the_whole_raster() {
    // A world image in a 64×32 Equal Earth world: its Mercator zoom is below the minimum
    // (-2), and the picture must still cover the whole view.
    let style = r##"{"version":8,"sources":{"i":{"type":"image","url":"/i.png","coordinates":[[-180,85],[180,85],[180,-85],[-180,-85]]}},
            "layers":[{"id":"r","type":"raster","source":"i","paint":{"raster-fade-duration":0}}]}"##;
    let png = encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap();
    let e = 17_243_959.06;
    let view = reproject::ProjectedView {
        projjson: test_crs::projected("Equal Earth", test_crs::WGS84, &[]),
        bbox: [-e, -e / 2.0, e, e / 2.0],
        bearing: 0.0,
        width: 64,
        height: 32,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    r.set_projected_view(&view).unwrap();
    for need in r.needs() {
        r.provide(&need.url, Some(&png));
    }
    let rgba = r.render().unwrap();
    // Along the equator, from 150°W to 150°E.
    for x in 6..58 {
        assert_eq!(rgba[(16 * 64 + x) * 4 + 3], 255, "x {x}");
    }
}

#[test]
fn projected_rasters_blend_with_the_layers_drawn_directly() {
    // A gray image multiplied over a fill: the fill is drawn into the output, the image is
    // warped from the Mercator picture, and the blend needs both.
    let style = r##"{"version":8,"sources":{
            "g":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[-60,-60],[0,-60],[0,60],[-60,60],[-60,-60]]]}},
            "i":{"type":"image","url":"/i.png","coordinates":[[-90,60],[90,60],[90,-60],[-90,-60]]}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"f","type":"fill","source":"g","paint":{"fill-color":"#00f"}},
            {"id":"r","type":"raster","source":"i","paint":{"raster-fade-duration":0,"raster-layer-blend":"multiply"}}]}"##;
    let png = encode_png(&[128, 128, 128, 255].repeat(16), 4, 4).unwrap();
    let render = |r: &mut Renderer| {
        for need in r.needs() {
            r.provide(&need.url, Some(&png));
        }
        r.render().unwrap()
    };
    let camera = View {
        center: [0.0, 0.0],
        zoom: 0.0,
        bearing: 0.0,
        width: 64,
        height: 64,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let expected = render(&mut Renderer::new(style, camera).unwrap());
    let h = 32.0 * 2.0 * std::f64::consts::PI * 6378137.0 / 512.0;
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    r.set_projected_view(&reproject::ProjectedView {
        projjson: test_crs::projected("Popular Visualisation Pseudo Mercator", test_crs::WGS84, &[]),
        bbox: [-h, -h, h, h],
        bearing: 0.0,
        width: 64,
        height: 64,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    })
    .unwrap();
    let actual = render(&mut r);
    // Inside the fill and the image: blue times gray.
    let p = (32 * 64 + 20) * 4;
    assert_eq!(&expected[p..p + 4], &[0, 0, 128, 255]);
    let far =
        expected.chunks(4).zip(actual.chunks(4)).filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 16));
    assert!(far.count() < 64);
}

#[test]
fn projected_dashes_follow_the_offset_line() {
    // Dashes along a zigzag offset by 20 px: measured along the offset line (longer or shorter
    // than the line at each turn), as in the Mercator camera. Without it, ~350 px differ.
    let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"LineString","coordinates":[[-60,-30],[-20,30],[20,-30],[60,30]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"l","type":"line","source":"g","paint":{"line-width":3,"line-color":"#000","line-dasharray":[2,2],"line-offset":20}}]}"##;
    let render = |r: &mut Renderer| {
        for need in r.needs() {
            r.provide(&need.url, None);
        }
        r.render().unwrap()
    };
    let camera = View {
        center: [0.0, 0.0],
        zoom: 0.0,
        bearing: 0.0,
        width: 512,
        height: 512,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let expected = render(&mut Renderer::new(style, camera).unwrap());
    let h = std::f64::consts::PI * 6378137.0;
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    r.set_projected_view(&reproject::ProjectedView {
        projjson: test_crs::projected("Popular Visualisation Pseudo Mercator", test_crs::WGS84, &[]),
        bbox: [-h, -h, h, h],
        bearing: 0.0,
        width: 512,
        height: 512,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    })
    .unwrap();
    let actual = render(&mut r);
    let far =
        expected.chunks(4).zip(actual.chunks(4)).filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 64));
    assert!(far.count() < 200);
}

#[test]
fn coarse_projected_pictures_still_cover_the_view() {
    // Near the pole the Mercator picture would be far larger than the output: it is drawn at a
    // lower pixel ratio, still covering the view up to 85°N.
    let style = r##"{"version":8,"sources":{"i":{"type":"image","url":"/i.png","coordinates":[[-180,85],[180,85],[180,60],[-180,60]]}},
            "layers":[{"id":"r","type":"raster","source":"i","paint":{"raster-fade-duration":0}}]}"##;
    let png = encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap();
    let view = reproject::ProjectedView {
        projjson: test_crs::projected(
            "Polar Stereographic (variant B)",
            test_crs::WGS84,
            &[("Latitude of standard parallel", 70.0), ("Longitude of origin", -45.0)],
        ),
        bbox: [0.0, -500e3, 500e3, 0.0],
        bearing: 0.0,
        width: 256,
        height: 256,
        pixel_ratio: 2.0,
        margin: 0,
        tiled: false,
    };
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    r.set_projected_view(&view).unwrap();
    assert!(r.transform.pixel_ratio < 2.0);
    for need in r.needs() {
        r.provide(&need.url, Some(&png));
    }
    let rgba = r.render().unwrap();
    // The pole (top-left corner) is off the image, about 700 km from it (83.6°N) is not.
    assert_eq!(rgba[3], 0);
    assert_eq!(rgba[(510 * 512 + 510) * 4..][..4], [255, 0, 0, 255]);
}

#[test]
fn projected_lines_across_the_antimeridian_stay_at_the_edges() {
    // Equal Earth's antimeridian is at 180°: a line from 170°E to 170°W shows at both edges of
    // the world, never across it.
    let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"LineString","coordinates":[[170,10],[190,10]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"l","type":"line","source":"g","paint":{"line-color":"#00f","line-width":4}}]}"##;
    let (w, h) = (512usize, 256usize);
    let e = 17_243_959.06;
    let view = reproject::ProjectedView {
        projjson: test_crs::projected("Equal Earth", test_crs::WGS84, &[]),
        bbox: [-e, -e / 2.0, e, e / 2.0],
        bearing: 0.0,
        width: w as u32,
        height: h as u32,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    r.set_projected_view(&view).unwrap();
    assert!(r.needs().is_empty());
    let rgba = r.render().unwrap();
    let [_, y] = r.active_warp().unwrap().world_to_screen([tile::mercator_x(175.0), tile::mercator_y(10.0)]);
    let blue: Vec<usize> = (0..w)
        .filter(|&x| {
            let p = &rgba[(y as usize * w + x) * 4..][..4];
            p[2] > 200 && p[0] < 128
        })
        .collect();
    assert!(blue.iter().any(|&x| x < w / 10) && blue.iter().any(|&x| x > w * 9 / 10), "{blue:?}");
    assert!(blue.iter().all(|&x| x < w / 10 || x > w * 9 / 10), "line across the map: {blue:?}");
}

#[test]
fn projected_lines_curve_near_the_antipode() {
    // In ESRI:54032 the 15th parallel east of 120°E bends around the rim: a segment straight in
    // Mercator (as tiles simplify it) follows its projected curve, not chords across the rim.
    let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"LineString","coordinates":[[120,15],[179,15]]}}},
            "layers":[{"id":"l","type":"line","source":"g","paint":{"line-color":"#00f","line-width":2}}]}"##;
    let crs = test_crs::projected("Azimuthal Equidistant", test_crs::WGS84, &[]);
    let (n, e) = (512usize, 20_020_000.0);
    let view = reproject::ProjectedView {
        projjson: crs.clone(),
        bbox: [-e, -e, e, e],
        bearing: 0.0,
        width: n as u32,
        height: n as u32,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    r.set_projected_view(&view).unwrap();
    assert!(r.needs().is_empty());
    let rgba = r.render().unwrap();
    let p = projection::Projection::parse(&crs).unwrap();
    let curve: Vec<[f64; 2]> = (0..=5900)
        .map(|i| p.forward(120.0 + i as f64 / 100.0, 15.0))
        .map(|[x, y]| [(x + e) / (2.0 * e) * n as f64, (e - y) / (2.0 * e) * n as f64])
        .collect();
    let blue: Vec<(usize, usize)> =
        (0..n * n).map(|i| (i % n, i / n)).filter(|&(x, y)| rgba[(y * n + x) * 4 + 3] > 128).collect();
    assert!(blue.len() > 100, "{blue:?}");
    let off = |(x, y): (usize, usize)| {
        curve.iter().map(|c| (c[0] - x as f64 - 0.5).hypot(c[1] - y as f64 - 0.5)).fold(f64::MAX, f64::min)
    };
    assert!(
        blue.iter().all(|&q| off(q) < 2.5),
        "{:?}",
        blue.iter().map(|&q| (q, off(q))).filter(|v| v.1 >= 2.5).collect::<Vec<_>>()
    );
}

#[test]
fn projected_world_fill_covers_the_disk() {
    // A polygon over the whole world (an ocean), whose tile reaches into the buffer past the
    // antimeridian, fills a disk-shaped map to its edge: in ESRI:54032 that edge is around the
    // antipode, where tile triangles spread around the rim; in geos part of the tile's buffer
    // edge is on the map between ends off it.
    let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[-180,-89.9],[180,-89.9],[180,89.9],[-180,89.9],[-180,-89.9]]]}}},
            "layers":[{"id":"f","type":"fill","source":"g","paint":{"fill-color":"#00f","fill-antialias":false}}]}"##;
    let geos = test_crs::projected(
        "Geostationary Satellite (Sweep Y)",
        test_crs::WGS84,
        &[("Longitude of natural origin", 140.7), ("Satellite Height", 35785863.0)],
    );
    let aeqd = test_crs::projected("Azimuthal Equidistant", test_crs::WGS84, &[]);
    for (crs, e) in [(aeqd, 20_020_000.0), (geos, 5_600_000.0)] {
        let n = 256usize;
        let view = reproject::ProjectedView {
            projjson: crs.clone(),
            bbox: [-e, -e, e, e],
            bearing: 0.0,
            width: n as u32,
            height: n as u32,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        assert!(r.needs().is_empty());
        let rgba = r.render().unwrap();
        let p = projection::Projection::parse(&crs).unwrap();
        let radius = (-180..180)
            .flat_map(|lon| (-90..=90).map(move |lat| (lon, lat)))
            .map(|(lon, lat)| p.forward(lon as f64, lat as f64))
            .filter(|q| q[0].is_finite())
            .map(|q| q[0].hypot(q[1]))
            .fold(0.0, f64::max);
        let r = radius / (2.0 * e) * n as f64;
        // Points on the map.
        let missing: Vec<(usize, usize)> = (-360..360)
            .flat_map(|lon| (-179..=179).map(move |lat| (lon as f64 / 2.0, lat as f64 / 2.0)))
            .map(|(lon, lat)| p.forward(lon, lat))
            .filter(|q| q[0].is_finite() && q[0].hypot(q[1]) / (2.0 * e) * (n as f64) < r - 2.0)
            .map(|q| (((q[0] + e) / (2.0 * e) * n as f64) as usize, ((e - q[1]) / (2.0 * e) * n as f64) as usize))
            .filter(|&(x, y)| rgba[(y * n + x) * 4 + 3] < 255)
            .collect();
        assert!(missing.is_empty(), "{e}: {} missing, e.g. {:?}", missing.len(), &missing[..missing.len().min(8)]);
    }
}

#[test]
fn projected_worlds_blend_what_the_buffer_repeats_once() {
    // The zoom 0 tile's buffer repeats what is within 90° of its edges.
    let layers = [
        r##"{"id":"l","type":"line","source":"g","paint":{"line-color":"#000","line-width":2,"line-opacity":0.5}}"##,
        r##"{"id":"l","type":"line","source":"g","paint":{"line-color":"#000","line-width":5,"line-opacity":0.5}}"##,
        r##"{"id":"l","type":"fill","source":"g","paint":{"fill-color":"#000","fill-antialias":false,"fill-opacity":0.5}}"##,
    ];
    let (n, e) = (256usize, 12_000_000.0);
    for (layer, longitude) in layers.iter().flat_map(|l| [0.0, -61.0, 135.0].map(|lon| (l, lon))) {
        let squares: Vec<String> = (0..12)
            .map(|i| -175 + 30 * i)
            .map(|x| format!("[[[{x},45],[{0},45],[{0},60],[{x},60],[{x},45]]]", x + 15))
            .collect();
        let style = format!(
            r##"{{"version":8,"sources":{{"g":{{"type":"geojson","data":{{"type":"MultiPolygon","coordinates":[{}]}}}}}},"layers":[{layer}]}}"##,
            squares.join(",")
        );
        let view = reproject::ProjectedView {
            projjson: test_crs::projected(
                "Azimuthal Equidistant",
                test_crs::WGS84,
                &[("Latitude of natural origin", 90.0), ("Longitude of natural origin", longitude)],
            ),
            bbox: [-e, -e, e, e],
            bearing: 0.0,
            width: n as u32,
            height: n as u32,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        let rgba = r.render().unwrap();
        let alphas = || rgba.iter().skip(3).step_by(4);
        assert!(alphas().filter(|&&a| (126..=129).contains(&a)).count() > 300, "{layer} {longitude}");
        let twice = alphas().filter(|&&a| a > 140).count();
        // Only where the two ends meet.
        assert!(twice <= 24, "{layer} {longitude}: {twice}");
    }
}

#[test]
fn projected_fills_stay_inside_their_outline_near_the_antipode() {
    // Long curved shapes there, whose triangles turn over.
    let mut sq = Vec::new();
    for l in (-172..180).step_by(15) {
        for a in (-50..=50).step_by(25) {
            sq.push(format!("[[[{l},{a}],[{0},{a}],[{0},{1}],[{l},{1}],[{l},{a}]]]", l + 6, a + 8));
        }
    }
    let style = format!(
        r##"{{"version":8,"sources":{{"g":{{"type":"geojson","data":{{"type":"MultiPolygon","coordinates":[{}]}}}}}},"layers":[{{"id":"l","type":"fill","source":"g","paint":{{"fill-color":"#000","fill-antialias":false,"fill-opacity":0.5}}}}]}}"##,
        sq.join(",")
    );
    let e = 20_020_000.0;
    let view = reproject::ProjectedView {
        projjson: test_crs::projected(
            "Azimuthal Equidistant",
            test_crs::WGS84,
            &[("Latitude of natural origin", 44.0)],
        ),
        bbox: [-e, -e, e, e],
        bearing: 0.0,
        width: 500,
        height: 500,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let mut r = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
    r.set_projected_view(&view).unwrap();
    let rgba = r.render().unwrap();
    let twice = rgba.iter().skip(3).step_by(4).filter(|&&a| a > 140).count();
    assert!(twice <= 24, "{twice}");
}

#[test]
fn projected_patterns_cover_what_solid_fills_cover() {
    // A solid fill follows its projected rings, and a pattern needs their triangles.
    let mut red = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut red, 1, 1);
        enc.set_color(png::ColorType::Rgba);
        enc.write_header().unwrap().write_image_data(&[255, 0, 0, 255]).unwrap();
    }
    let e = 9_000_000.0;
    for (method, translate) in [("Orthographic", 0), ("Robinson", 0), ("Azimuthal Equidistant", 9)] {
        let drawn = ["\"fill-color\":\"#f00\"", "\"fill-pattern\":\"red\""].map(|paint| {
            let style = format!(
                r##"{{"version":8,"sources":{{"g":{{"type":"geojson","data":{{"type":"MultiPolygon","coordinates":[
                        [[[-40,-30],[40,-30],[60,50],[-40,50],[-40,-30]],[[-20,-10],[0,30],[20,-10],[-20,-10]]],
                        [[[150,-20],[210,-20],[210,20],[150,20],[150,-20]]]
                    ]}}}}}},"layers":[{{"id":"l","type":"fill","source":"g","paint":{{{paint},"fill-antialias":false,"fill-translate":[{translate},0]}}}}]}}"##
            );
            let mut r = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
            r.add_image("red", &red, 1.0, false).unwrap();
            // The second view reuses the buckets of the first.
            [0.0, 3_000_000.0].map(|x| {
                let view = reproject::ProjectedView {
                    projjson: test_crs::projected(method, test_crs::WGS84, &[]),
                    bbox: [x - e, -e, x + e, e],
                    bearing: 20.0,
                    width: 300,
                    height: 300,
                    pixel_ratio: 1.0,
                    margin: 0,
                    tiled: false,
                };
                r.set_projected_view(&view).unwrap();
                r.render().unwrap()
            })
        });
        for (solid, pattern) in drawn[0].iter().zip(&drawn[1]) {
            // The pattern's own colors are not compared.
            let [solid, pattern] = [solid, pattern].map(|px| px.iter().skip(3).step_by(4).map(|&a| a > 0));
            assert!(solid.clone().filter(|&c| c).count() > 10_000, "{method}");
            assert_eq!(solid.zip(pattern).filter(|(a, b)| a != b).count(), 0, "{method}");
        }
    }
}

#[test]
fn projected_strips_keep_their_width_where_the_map_is_stretched() {
    // Toward the antipode an azimuthal equidistant map stretches parallels far more than
    // meridians, and turns directions between them. A solid line, painted from its center line,
    // and one with hardly any gaps, painted as a strip, are as wide.
    let area = |paint: &str| {
        let line: Vec<String> = (0..=60).map(|i| format!("[{},{}]", 100 + i, -60.0 + 0.5 * i as f64)).collect();
        let style = format!(
            r##"{{"version":8,"sources":{{"g":{{"type":"geojson","data":{{"type":"LineString","coordinates":[{}]}}}}}},"layers":[{{"id":"l","type":"line","source":"g","paint":{{"line-color":"#000",{paint}}}}}]}}"##,
            line.join(",")
        );
        let e = 20_020_000.0;
        let view = reproject::ProjectedView {
            projjson: test_crs::projected(
                "Azimuthal Equidistant",
                test_crs::WGS84,
                &[("Latitude of natural origin", 44.0)],
            ),
            bbox: [-e, -e, e, e],
            bearing: 0.0,
            width: 500,
            height: 500,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        r.render().unwrap().iter().skip(3).step_by(4).map(|&a| a as f64 / 255.0).sum::<f64>()
    };
    let (center, strip) = (area(r#""line-width":4"#), area(r#""line-width":4,"line-dasharray":[1000,0.01]"#));
    assert!(center > 100.0, "{center}");
    assert!((strip / center - 1.0).abs() < 0.03, "{center} {strip}");
}

#[test]
fn projected_lines_to_the_antipode_stop_at_the_edge() {
    // An ellipsoidal azimuthal equidistant (ESRI:54032) maps the last 0.6° of the equator before
    // the antipode onto a quarter of its outline: the equator (vertices every degree, like
    // demotiles') stops at the left and right edges instead of cutting across to the top, and
    // its dashes, measured along the projected line, are unaffected by its ends off the map.
    let style = r##"{"version":8,"sources":{"g":{"type":"geojson","tolerance":0,"data":{"type":"LineString","coordinates":[[-180,0],[-179,0],[179,0],[180,0]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"l","type":"line","source":"g","paint":{"line-color":"#00f","line-width":4,"line-dasharray":[4,2]}}]}"##;
    let n = 256usize;
    let e = 20_020_000.0;
    let view = reproject::ProjectedView {
        projjson: test_crs::projected("Azimuthal Equidistant", test_crs::WGS84, &[]),
        bbox: [-e, -e, e, e],
        bearing: 0.0,
        width: n as u32,
        height: n as u32,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    r.set_projected_view(&view).unwrap();
    assert!(r.needs().is_empty());
    let rgba = r.render().unwrap();
    let blue: Vec<(usize, usize)> = (0..n * n)
        .map(|i| (i % n, i / n))
        .filter(|&(x, y)| rgba[(y * n + x) * 4 + 2] > 200 && rgba[(y * n + x) * 4] < 128)
        .collect();
    assert!(blue.iter().any(|&(x, _)| x < n / 10) && blue.iter().any(|&(x, _)| x > n * 9 / 10), "{blue:?}");
    assert!(blue.iter().all(|&(_, y)| y.abs_diff(n / 2) < 8), "line off the equator: {blue:?}");
}

#[test]
fn projected_lines_reach_the_edge_of_the_map() {
    // An orthographic globe at zoom 0: the meridian 150°W leaves it at 20.3°S, past the edge of
    // its z5 Mercator row (11.2°S) where its segment at that zoom (1/32 of the tile) ends. The
    // segment across the edge is drawn up to the edge, not left out.
    let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"LineString","coordinates":[[-150,85],[-150,-85]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"l","type":"line","source":"g","paint":{"line-color":"#000","line-width":2}}]}"##;
    let crs = test_crs::projected(
        "Orthographic",
        test_crs::WGS84,
        &[("Latitude of natural origin", 35.0), ("Longitude of natural origin", 135.0)],
    );
    let p = projection::Projection::parse(&crs).unwrap();
    let (n, e) = (256usize, 12_900_000.0);
    let [cx, cy] = p.forward(135.0, 35.0);
    let view = reproject::ProjectedView {
        projjson: crs.clone(),
        bbox: [cx - e / 2.0, cy - e / 2.0, cx + e / 2.0, cy + e / 2.0],
        bearing: 0.0,
        width: n as u32,
        height: n as u32,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    r.set_projected_view(&view).unwrap();
    assert!(r.needs().is_empty());
    let rgba = r.render().unwrap();
    for lat in [-5.0, -12.0, -15.0, -18.0, -20.0] {
        let [x, y] = p.forward(-150.0, lat);
        let (px, py) =
            (((x - cx) / e * n as f64 + n as f64 / 2.0) as usize, ((cy - y) / e * n as f64 + n as f64 / 2.0) as usize);
        // Black on the map within a pixel (off the map is transparent).
        let dark = (py - 1..=py + 1).any(|y| {
            (px - 1..=px + 1).any(|x| {
                let c = &rgba[(y * n + x) * 4..][..4];
                c[3] == 255 && c[0] < 128
            })
        });
        assert!(dark, "150°W at {lat}° ({px}, {py}) not drawn");
    }
}

#[test]
fn projected_rasters_cover_views_near_a_pole() {
    // A polar view whose Mercator picture is taller than the world near it: MapLibre's camera
    // would move it back to the middle, off the output's Mercator positions.
    let style = r##"{"version":8,"sources":{"r":{"type":"raster","tiles":["/{z}/{x}/{y}"],"tileSize":256,"maxzoom":0}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#f00"}},
            {"id":"r","type":"raster","source":"r","paint":{"raster-fade-duration":0}}]}"##;
    let crs = test_crs::projected(
        "Polar Stereographic (variant B)",
        test_crs::WGS84,
        &[("Latitude of standard parallel", 70.0), ("Longitude of origin", -45.0)],
    );
    let (n, e) = (128usize, 9_000_000.0);
    let view = reproject::ProjectedView {
        projjson: crs,
        bbox: [-e / 2.0, -e / 2.0, e / 2.0, e / 2.0],
        bearing: 30.0,
        width: n as u32,
        height: n as u32,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    r.set_projected_view(&view).unwrap();
    let png = encode_png(&[0, 0, 0, 255].repeat(64), 8, 8).unwrap();
    for need in r.needs() {
        r.provide(&need.url, Some(&png));
    }
    assert!(r.needs().is_empty());
    let rgba = r.render().unwrap();
    // The raster everywhere, its last row stretched to the pole, never the bare background.
    let red = rgba.chunks(4).filter(|c| c == &[255, 0, 0, 255]).count();
    assert_eq!(red, 0, "{red} of {} pixels without the raster", n * n);
}

#[test]
fn fills_of_a_polar_view_do_not_depend_on_its_meridian() {
    // The corners of a tile as wide as half the world can project to any order around the pole.
    let stars: Vec<f64> = (0..12).map(|i| i as f64 * 30.0 - 165.0).collect();
    let polygons: Vec<String> = stars
        .iter()
        .map(|c| {
            // Small enough not to be subdivided: those are filled row by row.
            let ring = (0..=16).map(|i| {
                let (sin, cos) = (i as f64 / 8.0 * std::f64::consts::PI).sin_cos();
                let r = if i % 2 == 0 { 1.2 } else { 1.0 };
                format!("[{},{}]", c + r * cos, 50.0 + r * sin)
            });
            format!("[[{}]]", ring.collect::<Vec<_>>().join(","))
        })
        .collect();
    let style = format!(
        r##"{{"version":8,"sources":{{"g":{{"type":"geojson","data":{{"type":"MultiPolygon","coordinates":[{}]}}}}}},
            "layers":[{{"id":"f","type":"fill","source":"g","paint":{{"fill-color":"#00f"}}}}]}}"##,
        polygons.join(",")
    );
    for lng in (0..180).step_by(20) {
        let crs = test_crs::projected(
            "Azimuthal Equidistant",
            test_crs::WGS84,
            &[("Latitude of natural origin", 90.0), ("Longitude of natural origin", lng as f64 + 1.0)],
        );
        let half = 6.5e6;
        let view = reproject::ProjectedView {
            projjson: crs.clone(),
            bbox: [-half, -half, half, half],
            bearing: 0.0,
            width: 500,
            height: 500,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        assert!(r.needs().is_empty());
        let rgba = r.render().unwrap();
        let proj = projection::Projection::parse(&crs).unwrap();
        for &star in &stars {
            let [x, y] = proj.forward(star, 50.0);
            let pixel = |v: f64| ((v + half) / (2.0 * half) * 500.0) as usize;
            let i = pixel(-y) * 500 + pixel(x);
            assert_eq!(rgba[i * 4..][..4], [0, 0, 255, 255], "{star} around {lng}");
        }
    }
}

#[test]
fn projected_fills_reach_the_pole() {
    // Half-transparent fills over the whole world but a sector (0..90°E), on a red background: past
    // Mercator's edge they go on to the pole, blended once, with no line where the tiles end.
    let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"MultiPolygon","coordinates":[
            [[[-180,-90],[0,-90],[0,90],[-180,90],[-180,-90]]],[[[90,-90],[180,-90],[180,90],[90,90],[90,-90]]]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#f00"}},
            {"id":"f","type":"fill","source":"g","paint":{"fill-color":"#00f","fill-opacity":0.5}}]}"##;
    let stere = |lat: f64, lon: f64| {
        test_crs::projected(
            "Polar Stereographic (variant B)",
            test_crs::WGS84,
            &[("Latitude of standard parallel", lat), ("Longitude of origin", lon)],
        )
    };
    let laea = |lat: f64| {
        test_crs::projected(
            "Lambert Azimuthal Equal Area",
            test_crs::WGS84,
            &[("Latitude of natural origin", lat), ("Longitude of natural origin", 20.0)],
        )
    };
    let equal_earth = test_crs::projected("Equal Earth", test_crs::WGS84, &[]);
    let n = 200usize;
    for (crs, side) in [
        (stere(70.0, -45.0), 1.0),
        (stere(-71.0, 0.0), -1.0),
        (laea(90.0), 1.0),
        (laea(60.0), 1.0),
        (equal_earth.clone(), 1.0),
        (equal_earth, -1.0),
    ] {
        let p = projection::Projection::parse(&crs).unwrap();
        let c = p.forward(-60.0, side * 88.0);
        for (e, bearing) in [(1_500e3, 0.0), (1_500e3, 40.0), (100e3, 0.0)] {
            let view = reproject::ProjectedView {
                projjson: crs.clone(),
                bbox: [c[0] - e, c[1] - e, c[0] + e, c[1] + e],
                bearing,
                width: n as u32,
                height: n as u32,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            };
            let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
            r.set_projected_view(&view).unwrap();
            assert!(r.needs().is_empty());
            let rgba = r.render().unwrap();
            let (sin, cos) = f64::to_radians(-bearing).sin_cos();
            let mut seen = 0;
            for (i, px) in rgba.chunks(4).enumerate() {
                let (dx, dy) = ((i % n) as f64 + 0.5 - 100.0, (i / n) as f64 + 0.5 - 100.0);
                let (x, y) = (dx * cos + dy * sin, dy * cos - dx * sin);
                let u = 2.0 * e / n as f64;
                // Leave out the sector's sides, where the outline is.
                let near = |d: f64| p.inverse([c[0] + (x + d) * u, c[1] - (y + d) * u]);
                let Some([lng, lat]) = near(0.0) else { continue };
                let lng = (lng + 180.0).rem_euclid(360.0) - 180.0;
                let side_px = [-180.0, 0.0, 90.0, 180.0]
                    .iter()
                    .map(|m| {
                        let q = p.forward_continuous(*m, lat);
                        (q[0] - c[0] - x * u).hypot(q[1] - c[1] + y * u) / u
                    })
                    .fold(f64::MAX, f64::min);
                if side_px < 4.0 || near(3.0).is_none() || near(-3.0).is_none() {
                    continue;
                }
                seen += usize::from(lat.abs() > 85.1);
                let expected: [u8; 2] = if (0.0..90.0).contains(&lng) { [255, 0] } else { [128, 128] };
                assert!(
                    px[0].abs_diff(expected[0]) <= 1 && px[2].abs_diff(expected[1]) <= 1 && px[3] == 255,
                    "{px:?} at {lng:.2}, {lat:.2} (pixel {}, {}), {e} m, bearing {bearing}, {crs}",
                    i % n,
                    i / n
                );
            }
            assert!(seen > 0);
        }
    }
}

#[test]
fn views_of_a_pole_ask_for_few_tiles() {
    // Every tile along Mercator's edge meets at the pole: 2^z of them.
    let style = r##"{"version":8,"sources":{"v":{"type":"vector","tiles":["/{z}/{x}/{y}"],"maxzoom":14}},
            "layers":[{"id":"f","type":"fill","source":"v","source-layer":"a"}]}"##;
    let crs = test_crs::projected(
        "Polar Stereographic (variant B)",
        test_crs::WGS84,
        &[("Latitude of standard parallel", 70.0), ("Longitude of origin", -45.0)],
    );
    for e in [100e3, 1e3, 10.0] {
        let view = reproject::ProjectedView {
            projjson: crs.clone(),
            bbox: [-e, -e, e, e],
            bearing: 0.0,
            width: 512,
            height: 512,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        let needs = r.needs();
        assert!((1..=16).contains(&needs.len()), "{} tiles", needs.len());
    }
}

#[test]
fn color_relief_uses_the_dem_precision_in_every_view() {
    let view = View { width: 64, height: 64, tiled: false, ..View::tile(0, 0, 0, 512) };
    let projected = reproject::ProjectedView {
        projjson: test_crs::geographic(),
        bbox: [-10., -10., 10., 10.],
        bearing: 0.,
        width: 64,
        height: 64,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    };
    // Mapbox DEM rounds to tenths of a meter. Both 0 and 0.04 become 0.
    for (lo, hi, blue, expected) in [
        (0., 0.04, 161, 255),   // above the collapsed interval
        (0., 0.04, 160, 0),     // exactly on it
        (0., 0.04, 159, 0),     // below it
        (0.04, 0.14, 161, 255), // 0.1 is the upper stop after packing
    ] {
        let style = serde_json::json!({
            "version": 8,
            "sources": {"s": {"type":"raster-dem","tiles":["/dem/{z}/{x}/{y}"],"tileSize":64,"maxzoom":0}},
            "layers": [{"id":"r","type":"color-relief","source":"s","paint":{
                "color-relief-color":["interpolate",["linear"],["elevation"],lo,"black",hi,"white"]
            }}]
        });
        let png = encode_png(&[1, 134, blue, 255].repeat(64 * 64), 64, 64).unwrap();
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        for use_projection in [false, true] {
            if use_projection {
                r.set_projected_view(&projected).unwrap();
            }
            for need in r.needs() {
                r.provide(&need.url, Some(&png));
            }
            let pixels = r.render().unwrap();
            let center = pixels.as_chunks::<4>().0[32 * 64 + 32];
            assert_eq!(center, [expected, expected, expected, 255], "{lo} {hi} {blue} {use_projection}");
        }
    }
}

#[test]
fn color_relief_packs_half_steps_before_converting_to_shader_precision() {
    let view = View { center: [11., 17.], zoom: 2., width: 64, height: 64, tiled: false, ..View::tile(0, 0, 0, 64) };
    let projected = reproject::ProjectedView {
        projjson: test_crs::geographic(),
        bbox: [9., 15., 13., 19.],
        bearing: 0.,
        width: 64,
        height: 64,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    };
    // Both tiles encode a flat 100 m surface. At 99.95 m the Mapbox scale must still be 0.1 in f64.
    for (encoding, rgb, low, high) in
        [("mapbox", [1, 138, 136, 255], 99.95, 100.15), ("terrarium", [128, 100, 0, 255], 99.999, 100.003)]
    {
        let png = encode_png(&rgb.repeat(64 * 64), 64, 64).unwrap();
        for (a, b, expected) in [(low, high, 0), (99., 101., 128)] {
            for mode in ["mercator", "globe", "projected"] {
                let projection = if mode == "globe" { "globe" } else { "mercator" };
                let style = serde_json::json!({
                    "version": 8, "projection": {"type": projection},
                    "sources": {"dem": {"type":"raster-dem", "encoding":encoding,
                        "tiles":["/dem/{z}/{x}/{y}.png"], "tileSize":64, "maxzoom":1}},
                    "layers": [{"id":"relief","type":"color-relief","source":"dem","paint":{
                        "color-relief-color":["interpolate",["linear"],["elevation"],a,"black",b,"white"],
                        "resampling":"nearest"
                    }}]
                });
                let mut renderer = Renderer::new(&style.to_string(), view).unwrap();
                if mode == "projected" {
                    renderer.set_projected_view(&projected).unwrap();
                }
                for need in renderer.needs() {
                    renderer.provide(&need.url, Some(&png));
                }
                let rgba = renderer.render().unwrap();
                let center = (32 * 64 + 32) * 4;
                assert_eq!(
                    &rgba[center..center + 4],
                    &[expected, expected, expected, 255],
                    "{encoding} {mode} {a}..{b}"
                );
            }
        }
    }
}

#[test]
fn projected_dem_hillshade_and_color_relief_render_directly() {
    let crs = test_crs::projected(
        "Polar Stereographic (variant B)",
        test_crs::WGS84,
        &[("Latitude of standard parallel", 70.0), ("Longitude of origin", -45.0)],
    );
    // High-frequency terrain so z1 slopes stay well above 8-bit quantization across the polar disk.
    let data: Vec<u8> = (0..64)
        .flat_map(|y| {
            (0..64).flat_map(move |x| {
                let elevation = ((x as f64 / 4.0 * std::f64::consts::PI).sin()
                    + (y as f64 / 4.0 * std::f64::consts::PI).cos())
                    * 40_000.0
                    + 50_000.0;
                let packed = ((elevation + 10000.0) * 10.0).round() as u32;
                [(packed >> 16) as u8, (packed >> 8) as u8, packed as u8, 255]
            })
        })
        .collect();
    let png = encode_png(&data, 64, 64).unwrap();
    let render = |anchor: &str, margin: u32, exaggeration: f64| {
        let style = format!(
            r##"{{"version":8,"sources":{{"dem":{{"type":"raster-dem","tiles":["/dem/{{z}}/{{x}}/{{y}}.png"],"tileSize":64,"maxzoom":1}}}},
                "layers":[
                    {{"id":"bg","type":"background","paint":{{"background-color":"#ffffff"}}}},
                    {{"id":"relief","type":"color-relief","source":"dem","paint":{{
                        "color-relief-color":["interpolate",["linear"],["elevation"],0,"#225522",50000,"#ccaa66",100000,"#ffffff"]
                    }}}},
                    {{"id":"shade","type":"hillshade","source":"dem","paint":{{
                        "hillshade-exaggeration":{exaggeration},
                        "hillshade-illumination-anchor":"{anchor}"
                    }}}}
                ]}}"##
        );
        let e = 9_000_000.0;
        let view = reproject::ProjectedView {
            projjson: crs.clone(),
            bbox: [-e / 2.0, -e / 2.0, e / 2.0, e / 2.0],
            bearing: 30.0,
            width: 96,
            height: 96,
            pixel_ratio: 1.0,
            margin,
            tiled: false,
        };
        let mut r = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        for need in r.needs() {
            r.provide(&need.url, Some(&png));
        }
        assert!(r.needs().is_empty());
        r.render().unwrap()
    };
    let relief_only = render("viewport", 0, 0.0);
    let vp0 = render("viewport", 0, 0.8);
    let vp16 = render("viewport", 16, 0.8);
    let map0 = render("map", 0, 0.8);
    assert_ne!(vp0, relief_only, "direct hillshade must shade over direct color-relief");
    assert_eq!(vp0, vp16, "direct DEM margin must not alter the cropped projected output");
    assert_ne!(vp0, map0, "viewport anchor must track local meridian convergence on polar views");
}

#[test]
fn projected_boundary_aa_smooths_horizon_and_preserves_margin_parity() {
    let ortho = test_crs::projected(
        "Orthographic",
        test_crs::WGS84,
        &[("Latitude of natural origin", 35.0), ("Longitude of natural origin", 135.0)],
    );
    let style = r##"{"version":8,"sources":{},"layers":[{"id":"bg","type":"background","paint":{"background-color":"#ffffff"}}]}"##;
    let render = |margin: u32| {
        let e = 7_000_000.0;
        let view = reproject::ProjectedView {
            projjson: ortho.clone(),
            bbox: [-e, -e, e, e],
            bearing: 0.0,
            width: 128,
            height: 128,
            pixel_ratio: 1.0,
            margin,
            tiled: false,
        };
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        r.render().unwrap()
    };
    let img0 = render(0);
    let img16 = render(16);
    assert_eq!(img0, img16, "boundary AA must match identically with and without margin");
    let alphas: std::collections::HashSet<u8> = img0.chunks(4).map(|p| p[3]).collect();
    let intermediate = alphas.iter().filter(|&&a| a > 0 && a < 255).count();
    assert!(alphas.contains(&0), "exterior pixels must remain transparent");
    assert!(alphas.contains(&255), "interior pixels must remain opaque");
    assert!(intermediate >= 4, "orthographic horizon must have multi-level subpixel AA, got {alphas:?}");

    // An empty visible marker layer before a surface layer must not run boundary AA early
    // or change the final silhouette.
    let interleaved = r##"{"version":8,"sources":{"e":{"type":"geojson","data":{"type":"FeatureCollection","features":[]}}},"layers":[{"id":"c","type":"circle","source":"e","paint":{"circle-color":"#ff0000","circle-radius":3}},{"id":"bg","type":"background","paint":{"background-color":"#ffffff"}}]}"##;
    let e = 7_000_000.0;
    let view = reproject::ProjectedView {
        projjson: ortho,
        bbox: [-e, -e, e, e],
        bearing: 0.0,
        width: 128,
        height: 128,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let mut r = Renderer::new(interleaved, View::tile(0, 0, 0, 512)).unwrap();
    r.set_projected_view(&view).unwrap();
    assert_eq!(r.render().unwrap(), img0, "empty circle before background must not alter boundary AA");
}

#[test]
fn projected_views_west_of_an_eastern_central_meridian_draw() {
    // Equal Earth Asia-Pacific (central meridian 150°E): a view of the Americas (west of 0°,
    // more than 180° from 150°E in raw longitude) still draws.
    let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[-120,0],[-80,0],[-80,40],[-120,40],[-120,0]]]}}},
            "layers":[{"id":"f","type":"fill","source":"g","paint":{"fill-color":"#f00"}},
            {"id":"c","type":"circle","source":"g","paint":{"circle-color":"#00f","circle-radius":3}}]}"##;
    let crs = test_crs::projected("Equal Earth", test_crs::WGS84, &[("Longitude of natural origin", 150.0)]);
    let [x, y] = projection::Projection::parse(&crs).unwrap().forward(-100.0, 20.0);
    let d = 300_000.0;
    let view = reproject::ProjectedView {
        projjson: crs.clone(),
        bbox: [x - d, y - d, x + d, y + d],
        bearing: 0.0,
        width: 64,
        height: 64,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    r.set_projected_view(&view).unwrap();
    assert!(r.needs().is_empty());
    let rgba = r.render().unwrap();
    assert!(rgba.as_chunks::<4>().0.iter().all(|p| *p == [255, 0, 0, 255]));
}

#[test]
fn projected_patterns_and_dashes_repeat_evenly_on_the_output() {
    // An 8 px pattern (red | blue halves) and 8 px dashes, across Himawari's disk: the period
    // on the output is the same near the limb (where the disk is compressed) as at the center.
    let row: Vec<u8> = (0..8).flat_map(|x| if x < 4 { [255, 0, 0, 255] } else { [0, 0, 255, 255] }).collect();
    let png = encode_png(&row.repeat(8), 8, 8).unwrap();
    let r = 5_500_000.0;
    let view = reproject::ProjectedView {
        projjson: test_crs::himawari(),
        bbox: [-r, -r, r, r],
        bearing: 0.0,
        width: 256,
        height: 256,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let render_view = |style: &str, view: &reproject::ProjectedView| -> Vec<u8> {
        let mut renderer = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        renderer.set_projected_view(view).unwrap();
        for need in renderer.needs() {
            let json = br#"{"stripe":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
            renderer.provide(&need.url, Some(if need.url.ends_with(".json") { json } else { &png }));
        }
        renderer.render().unwrap()
    };
    let render = |style: &str| render_view(style, &view);
    // Color changes along the equator's row in a span of 48 px. Like on a Mercator map, the
    // pattern and the dashes are 8 px at the integer zoom, so larger at this one.
    let changes = |rgba: &[u8], x0: usize, is_a: &dyn Fn(&[u8]) -> bool| {
        let row = |x: usize| is_a(&rgba[(128 * 256 + x) * 4..][..4]);
        (x0..x0 + 48).filter(|&x| row(x) != row(x + 1)).count()
    };
    let red = |p: &[u8]| p[0] > p[2];
    let fill = render(
        r##"{"version":8,"sprite":"/sprite","sources":{"g":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[60,-60],[220,-60],[220,60],[60,60],[60,-60]]]}}},
            "layers":[{"id":"f","type":"fill","source":"g","paint":{"fill-pattern":"stripe"}},{"id":"b","type":"background","paint":{"background-pattern":"stripe"}}]}"##,
    );
    let (limb, center) = (changes(&fill, 12, &red), changes(&fill, 104, &red));
    assert!(center >= 4 && limb.abs_diff(center) <= 1, "fill-pattern changes: limb {limb}, center {center}");
    // Split into two tiles (each with its own Mercator zoom), the pattern runs on across the seam.
    let half =
        |x0: f64, x1: f64| reproject::ProjectedView { bbox: [x0, -r, x1, r], bearing: 0.0, width: 128, ..view.clone() };
    let style = r##"{"version":8,"sprite":"/sprite","sources":{},"layers":[{"id":"b","type":"background","paint":{"background-pattern":"stripe"}}]}"##;
    let (whole, left, right) = (render(style), render_view(style, &half(-r, 0.0)), render_view(style, &half(0.0, r)));
    let tiled = |x: usize| {
        if x < 128 { &left[(128 * 128 + x) * 4..][..4] } else { &right[(128 * 128 + x - 128) * 4..][..4] }
    };
    let differ = (0..256).filter(|&x| red(&whole[(128 * 256 + x) * 4..][..4]) != red(tiled(x))).count();
    assert!(differ <= 2, "{differ} pixels of the equator differ between tiled and whole renders");
    let dashes = render(
        r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"LineString","coordinates":[[60,0],[220,0]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},{"id":"l","type":"line","source":"g","paint":{"line-color":"#f00","line-width":2,"line-dasharray":[2,2]}}]}"##,
    );
    let dash = |p: &[u8]| p[1] < 128;
    let (limb, center) = (changes(&dashes, 12, &dash), changes(&dashes, 104, &dash));
    assert!(center >= 4 && limb.abs_diff(center) <= 1, "dash changes: limb {limb}, center {center}");
}

#[test]
fn projected_rasters_read_no_finer_tiles_than_show() {
    // A conformal projection at zoom 7 near 80°N shrinks Mercator nearly six times.
    let view = reproject::ProjectedView {
        projjson: test_crs::projected(
            "Polar Stereographic (variant B)",
            test_crs::WGS84,
            &[("Latitude of standard parallel", 90.0), ("Longitude of origin", 0.0)],
        ),
        bbox: [-160e3, -1260e3, 160e3, -940e3],
        bearing: 0.0,
        width: 512,
        height: 512,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let tiles = |kind: &str, minzoom: u8, pixel_ratio: f64| {
        let style = serde_json::json!({"version":8,
            "sources":{"s":{"type":kind,"tiles":["{z}/{x}/{y}"],"tileSize":512,"minzoom":minzoom}},
            "layers":[{"id":"l","type":if kind == "raster" { "raster" } else { "hillshade" },"source":"s"}]});
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&reproject::ProjectedView { pixel_ratio, ..view.clone() }).unwrap();
        let needs = r.needs();
        let zoom = |url: &str| url.split('/').next().unwrap().parse::<u8>().unwrap();
        (zoom(&needs[0].url), needs.len())
    };
    let (shown, count) = tiles("raster", 0, 1.0);
    let (picture, all) = tiles("raster-dem", 0, 1.0);
    assert!(shown < picture && count * 2 < all, "{shown} ({count}) {picture} ({all})");
    // A denser output shows more.
    assert_eq!(tiles("raster", 0, 2.0).0, shown + 1);
    // A source without coarser tiles is still drawn.
    assert_eq!(tiles("raster", picture, 1.0).0, picture);
}
