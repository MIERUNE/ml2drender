//! Tiles exported for other renderers.

use super::*;

#[test]
fn vector_selection_spans_zooms_and_export_reloads_omitted_attributes() {
    use expression::{Properties, Value};
    let style = r#"{"version":8,"sources":{"s":{"type":"vector","tiles":["/s/{z}/{x}/{y}"],
            "promoteId":{"p":"fid"}}},"layers":[
            {"id":"low","source":"s","source-layer":"p","type":"circle","filter":["has","low"]},
            {"id":"high","source":"s","source-layer":"p","type":"symbol","minzoom":12,"layout":{"icon-image":"{high}"}},
            {"id":"dynamic","source":"s","source-layer":"d","type":"circle","filter":["has",["to-string",["get","low"]]]}
        ]}"#;
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    let layer = |name: &str| mvt::Layer {
        name: name.into(),
        extent: 4096,
        features: vec![mvt::Feature {
            ty: mvt::GeomType::Point,
            id: None,
            geometry: mvt::Geometry::Point([100, 200]),
            properties: Properties::Object(std::sync::Arc::new(
                ["unused", "low", "high", "fid", geojson::CLIP_START, geojson::CLIP_END]
                    .into_iter()
                    .map(|k| (k.into(), Value::from(k)))
                    .collect(),
            )),
        }],
    };
    let bytes = mvt::encode(&[layer("p"), layer("d"), layer("other")]);
    for export in [false, true] {
        if export {
            r.set_export_source(Some("s")).unwrap();
        }
        let needs = r.needs();
        assert!(!needs.is_empty());
        for need in needs {
            r.provide(&need.url, Some(&bytes));
        }
        let tiles = r.tile_layers(&r.sources["s"]);
        let (_, Some(layers), _) = &tiles[0] else { panic!() };
        assert_eq!(layers.iter().count(), if export { 3 } else { 2 });
        for layer in layers.iter() {
            let props = &layer.features[0].properties;
            assert_eq!(props.get("unused").is_some(), export || layer.name != "p");
            for k in ["low", "high", "fid", geojson::CLIP_START, geojson::CLIP_END] {
                std::assert_matches!(props.get(k), Some(expression::PropertyRef::String(s)) if s.as_str() == k);
            }
        }
    }
}

#[test]
fn exports_sources_as_projected_vector_tiles() {
    // Longlat 0°–10° on 4096 units: (x°, y°) is at (409.6 x, 409.6 (10 - y)).
    let view = reproject::ProjectedView {
        projjson: test_crs::geographic(),
        bbox: [0.0, 0.0, 10.0, 10.0],
        bearing: 0.0,
        width: 512,
        height: 512,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let near = |p: [i32; 2], lng: f64, lat: f64| {
        (p[0] as f64 - 409.6 * lng).abs() < 2.0 && (p[1] as f64 - 409.6 * (10.0 - lat)).abs() < 2.0
    };
    let style = r#"{"version":8,"sources":{
            "g":{"type":"geojson","data":{"type":"FeatureCollection","features":[
                {"type":"Feature","properties":{"k":"square"},"geometry":{"type":"Polygon","coordinates":[[[2,2],[8,2],[8,8],[2,8],[2,2]]]}}]}},
            "v":{"type":"vector","tiles":["t/{z}/{x}/{y}"]}},
            "layers":[{"id":"l","type":"line","source":"v","source-layer":"used"}]}"#;
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    r.set_projected_view(&view).unwrap();
    assert!(r.set_export_source(Some("nope")).is_err());

    r.set_export_source(Some("g")).unwrap();
    assert!(r.needs().is_empty());
    let layers = mvt::decode(&r.export_tile(0).unwrap(), |_| true).unwrap();
    assert_eq!(layers.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["g"]);
    let f = &layers[0].features[0];
    std::assert_matches!(f.properties.get("k").and_then(|v| v.as_str()), Some("square"));
    let ring = f.geometry.iter().next().unwrap();
    for (lng, lat) in [(2.0, 2.0), (8.0, 2.0), (8.0, 8.0), (2.0, 8.0)] {
        assert!(ring.iter().any(|&p| near(p, lng, lat)), "corner ({lng}, {lat}) in {ring:?}");
    }
    assert!(ring.iter().all(|&p| (800..=3280).contains(&p[0]) && (800..=3280).contains(&p[1])));

    // A vector source keeps the layers no style layer uses, and only its own tiles are needed.
    r.set_export_source(Some("v")).unwrap();
    let needs = r.needs();
    assert!(!needs.is_empty() && needs.iter().all(|n| n.url.starts_with("t/")));
    for n in needs {
        let zxy: Vec<u32> = n.url[2..].split('/').map(|v| v.parse().unwrap()).collect();
        let (z, x, y) = (2f64.powi(zxy[0] as i32), zxy[1] as f64, zxy[2] as f64);
        let at = |lng: f64, lat: f64| {
            [
                ((tile::mercator_x(lng) * z - x) * 4096.0).round() as i32,
                ((tile::mercator_y(lat) * z - y) * 4096.0).round() as i32,
            ]
        };
        let feature = |ty, geometry| mvt::Feature {
            id: None,
            ty,
            properties: Default::default(),
            geometry: mvt::Geometry::from_paths(geometry),
        };
        let layer = |name: &str, f| mvt::Layer { name: name.into(), extent: 4096, features: vec![f] };
        // A square across 0°, a tile boundary at every zoom: each tile has its part, with a buffer,
        // and an id of its own (like OpenMapTiles' oceans).
        let square = [vec![at(-3.0, 2.0), at(-3.0, 8.0), at(3.0, 8.0), at(3.0, 2.0), at(-3.0, 2.0)]];
        let square: Vec<Vec<[f64; 2]>> =
            square.iter().map(|r| r.iter().map(|p| [p[0] as f64, p[1] as f64]).collect()).collect();
        let clip = |axis| mvt::clip_axis(&square, mvt::GeomType::Polygon, -128.0, 4224.0, axis);
        let square: Vec<Vec<[i32; 2]>> = mvt::clip_axis(&clip(0), mvt::GeomType::Polygon, -128.0, 4224.0, 1)
            .iter()
            .map(|r| r.iter().map(|p| [p[0].round() as i32, p[1].round() as i32]).collect())
            .collect();
        let tile = mvt::encode(&[
            layer("used", feature(mvt::GeomType::LineString, vec![vec![at(1.0, 5.0), at(9.0, 5.0)]])),
            layer("other", feature(mvt::GeomType::Point, vec![vec![at(5.0, 5.0)]])),
            layer(
                "polygon",
                mvt::Feature {
                    id: Some(mvt::FeatureId::Number(zxy[1] as f64)),
                    ..feature(mvt::GeomType::Polygon, square)
                },
            ),
        ]);
        r.provide(&n.url, Some(&tile));
    }
    assert!(r.needs().is_empty());
    let layers = mvt::decode(&r.export_tile(0).unwrap(), |_| true).unwrap();
    let get = |name: &str| layers.iter().find(|l| l.name == name).unwrap();
    assert!(get("other").features.iter().flat_map(|f| f.geometry.iter().flatten()).all(|&p| near(p, 5.0, 5.0)));
    // Cut at the source's tile seams; together the line still runs from 1° to 9°.
    let line: Vec<[i32; 2]> = get("used").features.iter().flat_map(|f| f.geometry.iter().flatten().copied()).collect();
    assert!(line.iter().all(|&p| (p[1] as f64 - 409.6 * 5.0).abs() < 3.0));
    let xs = line.iter().map(|p| p[0]);
    assert!(near([xs.clone().min().unwrap(), 2048], 1.0, 5.0) && near([xs.max().unwrap(), 2048], 9.0, 5.0));
    // The square's parts are merged back: one ring, no edge along the tile boundary, and the
    // orientation of an MVT outer ring (positive area in y-down coordinates).
    let polygon = &get("polygon").features;
    assert_eq!((polygon.len(), polygon[0].geometry.iter().len()), (1, 1), "{polygon:?}");
    assert!(polygon[0].id.is_none(), "the pieces' ids differ");
    let ring = polygon[0].geometry.iter().next().unwrap();
    assert!(!ring.array_windows().any(|[a, b]| a[0] == 0 && b[0] == 0), "{ring:?}");
    assert!(ring.iter().any(|&p| near(p, 3.0, 8.0)) && ring.iter().any(|&p| near(p, 3.0, 2.0)));
    let area: i64 = ring.array_windows().map(|[a, b]| a[0] as i64 * b[1] as i64 - b[0] as i64 * a[1] as i64).sum();
    assert!(area > 0, "{ring:?}");

    // Rendering again needs the style's resources, not the export's.
    r.set_export_source(None).unwrap();
    r.render().unwrap();
}

#[test]
fn dem_export_writes_nan_elevations_as_zero() {
    let view = reproject::ProjectedView {
        projjson: test_crs::geographic(),
        bbox: [0.0, 0.0, 10.0, 10.0],
        bearing: 0.0,
        width: 16,
        height: 16,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    // The red factor overflows f32, and infinity times a zero channel is NaN.
    let style = r#"{"version":8,"sources":{"d":{"type":"raster-dem","tiles":["d/{z}/{x}/{y}"],
            "tileSize":256,"encoding":"custom","redFactor":1e39}},"layers":[]}"#;
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    r.set_projected_view(&view).unwrap();
    r.set_export_source(Some("d")).unwrap();
    let tile = encode_png(&[0, 0, 0, 255].repeat(256 * 256), 256, 256).unwrap();
    for n in r.needs() {
        r.provide(&n.url, Some(&tile));
    }
    let img = image::Image::decode(&r.export_tile(0).unwrap()).unwrap();
    assert!(img.data.chunks(4).all(|p| p == [128, 0, 0, 255]));
}

#[test]
fn exports_rasters_images_and_dems_on_the_output_grid() {
    // Longlat 0°–10° on 100 px: pixel x is at longitude (x + 0.5) / 10.
    let view = reproject::ProjectedView {
        projjson: test_crs::geographic(),
        bbox: [0.0, 0.0, 10.0, 10.0],
        bearing: 0.0,
        width: 100,
        height: 100,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let style = r#"{"version":8,"sources":{
            "r":{"type":"raster","tiles":["r/{z}/{x}/{y}"],"tileSize":256},
            "i":{"type":"image","url":"image.png","coordinates":[[2,8],[8,8],[8,2],[2,2]]},
            "d":{"type":"raster-dem","tiles":["d/{z}/{x}/{y}"],"tileSize":256}},"layers":[]}"#;
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    r.set_projected_view(&view).unwrap();
    let red = encode_png(&[255, 0, 0, 255].repeat(256 * 256), 256, 256).unwrap();
    let mut export = |source: &str| {
        r.set_export_source(Some(source)).unwrap();
        for n in r.needs() {
            let tile = if n.url.starts_with("d/") {
                // Mapbox-encoded DEM, 100 m per degree of longitude (≥ 0 here).
                let zxy: Vec<f64> = n.url[2..].split('/').map(|v| v.parse().unwrap()).collect();
                let mut px = Vec::with_capacity(256 * 256 * 4);
                for _ in 0..256 {
                    for x in 0..256 {
                        let lng = (zxy[1] + (x as f64 + 0.5) / 256.0) / 2f64.powf(zxy[0]) * 360.0 - 180.0;
                        let v = ((lng * 100.0 + 10000.0) * 10.0).round() as u32;
                        px.extend_from_slice(&[(v >> 16) as u8, (v >> 8) as u8, v as u8, 255]);
                    }
                }
                encode_png(&px, 256, 256).unwrap()
            } else {
                red.clone()
            };
            r.provide(&n.url, Some(&tile));
        }
        assert!(r.needs().is_empty());
        let img = image::Image::decode(&r.export_tile(0).unwrap()).unwrap();
        assert_eq!((img.w, img.h), (100, 100));
        img.data
    };
    let at = |data: &[u8], x: usize, y: usize| -> [u8; 4] { data[(y * 100 + x) * 4..][..4].try_into().unwrap() };
    let raster = export("r");
    assert!(raster.chunks(4).all(|p| p == [255, 0, 0, 255]));
    // The image covers 2°–8°.
    let image = export("i");
    assert_eq!(at(&image, 50, 50), [255, 0, 0, 255]);
    assert_eq!(at(&image, 15, 50)[3], 0);
    assert_eq!(at(&image, 25, 50), [255, 0, 0, 255]);
    assert_eq!(at(&image, 50, 90)[3], 0);
    // Terrarium elevations of each pixel's longitude.
    let dem = export("d");
    for (x, y) in [(5, 5), (37, 60), (94, 98)] {
        let p = at(&dem, x, y);
        let elevation = p[0] as f64 * 256.0 + p[1] as f64 + p[2] as f64 / 256.0 - 32768.0;
        let lng = (x as f64 + 0.5) / 10.0;
        assert!((elevation - lng * 100.0).abs() < 1.0, "({x}, {y}): {elevation} vs {}", lng * 100.0);
    }
}

#[test]
fn exports_follow_the_edge_of_a_geostationary_view() {
    let polygon = |w: f64, s: f64, e: f64, n: f64| {
        format!(
            r#"{{"type":"geojson","data":{{"type":"Polygon","coordinates":[[[{w},{s}],[{e},{s}],[{e},{n}],[{w},{n}],[{w},{s}]]]}}}}"#
        )
    };
    let style = format!(
        r#"{{"version":8,"sources":{{"band":{},"world":{},"line":{{"type":"geojson","data":{{"type":"LineString","coordinates":[[30,0],[100,0]]}}}}}},"layers":[]}}"#,
        polygon(30.0, -10.0, 100.0, 10.0),
        r#"{"type":"geojson","data":{"type":"Polygon","coordinates":[[[-180,-85],[180,-85],[180,85],[-180,85],[-180,-85]],[[130,-10],[130,10],[150,10],[150,-10],[130,-10]]]}}"#,
    );
    let r = 5_500_000.0;
    let view = reproject::ProjectedView {
        projjson: test_crs::himawari(),
        bbox: [-r, -r, r, r],
        bearing: 0.0,
        width: 512,
        height: 512,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let mut renderer = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
    renderer.set_projected_view(&view).unwrap();
    let mut export = |source: &str| {
        renderer.set_export_source(Some(source)).unwrap();
        assert!(renderer.needs().is_empty());
        let layers = mvt::decode(&renderer.export_tile(0).unwrap(), |_| true).unwrap();
        layers.into_iter().flat_map(|l| l.features).flat_map(|f| f.geometry.to_vec()).collect::<Vec<_>>()
    };
    let dist = |p: [i32; 2]| ((p[0] as f64 - 2048.0).powi(2) + (p[1] as f64 - 2048.0).powi(2)).sqrt();
    let area = |ring: &[[i32; 2]]| {
        ring.array_windows().map(|[a, b]| a[0] as f64 * b[1] as f64 - b[0] as f64 * a[1] as f64).sum::<f64>() / 2.0
    };
    // The world, all of it off the map but around it, is the disk the satellite sees, with its
    // hole after it (readers take the first ring's orientation for outer rings).
    let world = export("world");
    assert_eq!(world.len(), 2);
    assert!(area(&world[0]) > 0.0 && area(&world[1]) < 0.0, "{world:?}");
    let limb = world[0].iter().map(|&p| dist(p)).fold(0.0, f64::max);
    assert!((1900.0..2048.0).contains(&limb), "{limb}");
    assert!(world[0].iter().all(|&p| dist(p) > 0.99 * limb), "{:?}", world[0]);
    let disk = std::f64::consts::PI * limb * limb;
    assert!((area(&world[0]) / disk - 1.0).abs() < 0.01, "{} vs {disk}", area(&world[0]));
    // A band across the west limb follows it between its edges, inside the disk.
    let band = export("band");
    assert_eq!(band.len(), 1, "{band:?}");
    assert!(band[0].iter().all(|&p| dist(p) <= limb + 2.0));
    assert!(band[0].iter().filter(|&&p| dist(p) > limb - 2.0).count() >= 3, "{:?}", band[0]);
    // Around the equator on the west limb (vertices half a pixel off the edge apart).
    assert!(band[0].iter().any(|&p| dist(p) > limb - 5.0 && p[0] < 2048 && (p[1] - 2048).abs() < 150), "{:?}", band[0]);
    assert!(area(&band[0]) > 0.0);
    // A line ends at the limb (its parts in each source tile).
    let line = export("line");
    let west = line.iter().flatten().map(|p| p[0]).min().unwrap() as f64;
    assert!((west - (2048.0 - limb)).abs() < 3.0, "{west} vs {limb}");
}

#[test]
fn exports_follow_the_limb_of_a_polar_orthographic_view() {
    // The north pole seen from above: the world up to Mercator's 85° is the disk of the
    // northern hemisphere less the cap around the pole, one ring that walks around the limb and
    // the cap, joined along the antimeridian (a slit in the map, straight up from the pole).
    let style = r#"{"version":8,"sources":{"world":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[-180,-85],[180,-85],[180,85],[-180,85],[-180,-85]]]}}},"layers":[]}"#;
    let r = 6_500_000.0;
    let view = reproject::ProjectedView {
        projjson: test_crs::projected("Orthographic", test_crs::WGS84, &[("Latitude of natural origin", 90.0)]),
        bbox: [-r, -r, r, r],
        bearing: 0.0,
        width: 512,
        height: 512,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let mut renderer = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    renderer.set_projected_view(&view).unwrap();
    renderer.set_export_source(Some("world")).unwrap();
    assert!(renderer.needs().is_empty());
    let layers = mvt::decode(&renderer.export_tile(0).unwrap(), |_| true).unwrap();
    let rings: Vec<_> = layers.into_iter().flat_map(|l| l.features).flat_map(|f| f.geometry.to_vec()).collect();
    let dist = |p: &[i32; 2]| ((p[0] as f64 - 2048.0).powi(2) + (p[1] as f64 - 2048.0).powi(2)).sqrt();
    let area = |ring: &[[i32; 2]]| {
        ring.array_windows().map(|[a, b]| a[0] as f64 * b[1] as f64 - b[0] as f64 * a[1] as f64).sum::<f64>() / 2.0
    };
    assert_eq!(rings.len(), 1, "{rings:?}");
    // The equator on the limb (the semi-major axis), 85°N, and the slit between them.
    let limb = 6_378_137.0 / r * 2048.0;
    let cap = 6_378_137.0 * 85f64.to_radians().cos() / r * 2048.0;
    let on = |p: &[i32; 2]| (dist(p) - limb).abs() < 3.0 || (dist(p) - cap).abs() < 3.0 || p[0] == 2048 && p[1] < 2048;
    assert!(rings[0].iter().all(on), "{:?}", rings[0]);
    let disk = std::f64::consts::PI * (limb * limb - cap * cap);
    assert!((area(&rings[0]) / disk - 1.0).abs() < 0.01, "{} vs {disk}", area(&rings[0]));
}

#[test]
fn export_vector_merges_cut_polygons_regardless_of_property_order() {
    use expression::{Object, Properties, Value};
    let view = reproject::ProjectedView {
        projjson: test_crs::geographic(),
        bbox: [-5.0, 0.0, 5.0, 10.0],
        bearing: 0.0,
        width: 512,
        height: 512,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let style = r#"{"version":8,"sources":{"v":{"type":"vector","tiles":["t/{z}/{x}/{y}"]}},"layers":[]}"#;
    let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
    r.set_projected_view(&view).unwrap();
    r.set_export_source(Some("v")).unwrap();
    let needs = r.needs();
    assert!(!needs.is_empty());
    let props_with = |entries: &[(&str, Value)]| {
        let mut obj = Object::new();
        for (k, v) in entries {
            obj.insert((*k).into(), v.clone());
        }
        Properties::Object(std::sync::Arc::new(obj))
    };
    for n in needs {
        let zxy: Vec<u32> = n.url[2..].split('/').map(|v| v.parse().unwrap()).collect();
        let (z, x, y) = (2f64.powi(zxy[0] as i32), zxy[1] as f64, zxy[2] as f64);
        let at = |lng: f64, lat: f64| {
            [
                ((tile::mercator_x(lng) * z - x) * 4096.0).round() as i32,
                ((tile::mercator_y(lat) * z - y) * 4096.0).round() as i32,
            ]
        };
        let clip_rect = |y0: f64, y1: f64| {
            let rect = [vec![at(-3.0, y0), at(-3.0, y1), at(3.0, y1), at(3.0, y0), at(-3.0, y0)]];
            let rect: Vec<Vec<[f64; 2]>> =
                rect.iter().map(|r| r.iter().map(|p| [p[0] as f64, p[1] as f64]).collect()).collect();
            let c0 = mvt::clip_axis(&rect, mvt::GeomType::Polygon, -128.0, 4224.0, 0);
            mvt::clip_axis(&c0, mvt::GeomType::Polygon, -128.0, 4224.0, 1)
                .iter()
                .map(|r| r.iter().map(|p| [p[0].round() as i32, p[1].round() as i32]).collect())
                .collect()
        };
        // Same logical properties in opposite key orders across the 0° tile seam, plus a distinct polygon.
        let reordered = if zxy[1].is_multiple_of(2) {
            props_with(&[("a", Value::Number(1.0)), ("b", Value::from("same"))])
        } else {
            props_with(&[("b", Value::from("same")), ("a", Value::Number(1.0))])
        };
        let distinct = props_with(&[("a", Value::Number(2.0)), ("b", Value::from("other"))]);
        let tile = mvt::encode(&[mvt::Layer {
            name: "poly".into(),
            extent: 4096,
            features: vec![
                mvt::Feature {
                    id: Some(mvt::FeatureId::Number(zxy[1] as f64)),
                    ty: mvt::GeomType::Polygon,
                    properties: reordered,
                    geometry: mvt::Geometry::from_paths(clip_rect(1.0, 4.0)),
                },
                mvt::Feature {
                    id: Some(mvt::FeatureId::Number((zxy[1] + 10) as f64)),
                    ty: mvt::GeomType::Polygon,
                    properties: distinct,
                    geometry: mvt::Geometry::from_paths(clip_rect(6.0, 9.0)),
                },
            ],
        }]);
        r.provide(&n.url, Some(&tile));
    }
    let layers = mvt::decode(&r.export_tile(0).unwrap(), |_| true).unwrap();
    let poly = layers.iter().find(|l| l.name == "poly").unwrap();
    assert_eq!(poly.features.len(), 2, "{:?}", poly.features);
    for f in &poly.features {
        assert_eq!(f.geometry.iter().len(), 1, "{f:?}");
    }
}
