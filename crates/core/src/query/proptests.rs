//! The grid only speeds up queries, and hits agree with the drawn pixels.

use super::{Bounds, FeatureIndex};
use crate::{
    Renderer, View,
    projection::test_crs,
    proptests::cases,
    reproject::{ProjectedView, TileMatrixSet},
};
use proptest::prelude::*;
use serde_json::{Value as J, json};

const SIZE: u32 = 256;

pub(crate) fn geometry() -> impl Strategy<Value = J> {
    let position = || (-190.0f64..190.0, -80.0f64..80.0).prop_map(|(x, y)| json!([x, y]));
    let line = || prop::collection::vec(position(), 2..6);
    prop_oneof![
        position().prop_map(|p| json!({"type": "Point", "coordinates": p})),
        line().prop_map(|p| json!({"type": "MultiPoint", "coordinates": p})),
        line().prop_map(|p| json!({"type": "LineString", "coordinates": p})),
        // A star-shaped ring never crosses itself. Fill and query disagree on crossings, as in GL JS.
        (-150.0f64..150.0, -45.0f64..45.0, prop::collection::vec(1.0f64..35.0, 3..9)).prop_map(|(x, y, radii)| {
            let step = std::f64::consts::TAU / radii.len() as f64;
            let mut ring: Vec<_> = radii
                .iter()
                .enumerate()
                .map(|(i, r)| json!([x + r * (i as f64 * step).cos(), y + r * (i as f64 * step).sin()]))
                .collect();
            ring.push(ring[0].clone());
            json!({"type": "Polygon", "coordinates": [ring]})
        }),
    ]
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Space {
    Mercator,
    Globe,
    Identity,
    Geographic,
    EqualEarth,
}

pub(crate) fn spaces() -> impl Strategy<Value = Space> {
    use Space::*;
    prop::sample::select(vec![Mercator, Globe, Identity, Geographic, EqualEarth])
}

fn draw(geometries: &[J], space: Space, view: View, layers: J) -> (Vec<u8>, FeatureIndex) {
    let features: Vec<J> = geometries
        .iter()
        .enumerate()
        .map(|(i, g)| json!({"type": "Feature", "id": i, "properties": {}, "geometry": g}))
        .collect();
    let style = json!({
        "version": 8, "projection": {"type": match space {
            Space::Globe => "globe",
            Space::Identity => "identity",
            _ => "mercator",
        }},
        "sources": {"s": {"type": "geojson", "data": {"type": "FeatureCollection", "features": features}}},
        "layers": layers
    });
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    r.enable_feature_queries();
    let crs = match space {
        Space::Geographic => Some((test_crs::geographic(), 180.0)),
        Space::EqualEarth => Some((test_crs::projected("Equal Earth", test_crs::WGS84, &[]), 17_243_959.06)),
        _ => None,
    };
    if let Some((crs, half)) = crs {
        let grid = TileMatrixSet::Quad { origin: [-half, half], extent_at_zoom0: 2.0 * half };
        r.set_projected_view(&ProjectedView::camera(&crs, &grid, &view).unwrap()).unwrap();
    }
    assert!(r.needs().is_empty());
    let pixels = r.render().unwrap();
    (pixels, *r.take_feature_index().unwrap())
}

pub(crate) fn views() -> impl Strategy<Value = View> {
    // A host that pans on and on passes longitudes of other worlds.
    let world = prop_oneof![6 => Just(0.0), 1 => Just(-360.0), 1 => Just(360.0)];
    let center = (-180.0f64..180.0, world).prop_map(|(lng, world)| lng + world);
    (center, -60.0f64..60.0, 0.0f64..5.0, -180.0f64..180.0).prop_map(|(lng, lat, zoom, bearing)| View {
        center: [lng, lat],
        zoom,
        bearing,
        tiled: false,
        ..View::tile(0, 0, 0, SIZE)
    })
}

fn query(index: &FeatureIndex, bounds: Bounds) -> String {
    index.query_json(&json!({"bounds": bounds}).to_string()).unwrap()
}

proptest! {
    #![proptest_config(cases(256))]

    #[test]
    fn grid_queries_match_a_full_scan(
        geometries in prop::collection::vec(geometry(), 1..12),
        space in spaces(),
        view in views(),
        boxes in prop::collection::vec((-20.0f64..276.0, -20.0f64..276.0, 0.0f64..90.0, 0.0f64..90.0), 1..12),
    ) {
        let (_, mut index) = draw(&geometries, space, view, json!([
            {"id": "fill", "type": "fill", "source": "s"},
            {"id": "line", "type": "line", "source": "s", "paint": {"line-width": 9, "line-offset": 5}},
            {"id": "circle", "type": "circle", "source": "s", "paint": {"circle-radius": 40}}
        ]));
        let boxes: Vec<Bounds> = boxes.into_iter()
            .flat_map(|(x, y, w, h)| [[x, y, x, y], [x, y, x + w, y + h]])
            .collect();
        let by_grid: Vec<String> = boxes.iter().map(|&b| query(&index, b)).collect();
        // Without cells, every query scans all records.
        for layer in &mut index.layers {
            std::sync::Arc::get_mut(layer).unwrap().cells.clear();
        }
        for (&bounds, hits) in boxes.iter().zip(&by_grid) {
            prop_assert_eq!(hits, &query(&index, bounds), "{:?}", bounds);
        }
    }

    #[test]
    fn point_hits_match_the_drawn_pixels(
        geometries in prop::collection::vec(geometry(), 1..5),
        space in spaces(),
        view in views(),
        kind in prop::sample::select(vec!["fill", "line", "circle"]),
        translate in prop_oneof![Just([0, 0]), [-30i32..=30, -30i32..=30]],
        offset in prop_oneof![Just(0), -20i32..=20],
        points in prop::collection::vec((1usize..255, 1usize..255), 1024),
    ) {
        // Strokes that reach over the curved edge of the map are not always hit there, nor are shifted ones near the
        // edge of a globe.
        prop_assume!(kind != "line" || space != Space::EqualEarth);
        let (translate, offset) = if space == Space::Globe { ([0, 0], 0) } else { (translate, offset) };
        let mut geometries = geometries;
        if kind == "line" && space == Space::Geographic {
            // The same at the straight sides of this map.
            let lines = geometries.iter_mut().map(|g| &mut g["coordinates"]);
            for p in lines.flat_map(|c| if c[0][0].is_array() { &mut c[0] } else { c }.as_array_mut().into_iter().flatten()) {
                if let Some(x) = p[0].as_f64() {
                    p[0] = json!(x * 0.9);
                }
            }
        }
        if kind == "line" && offset != 0 {
            // Hits and strokes round off the inside of a sharp corner differently, so keep to straight lines.
            for g in &mut geometries {
                let positions = match g["type"].as_str() {
                    Some("Polygon") => g["coordinates"][0].as_array(),
                    Some("Point") => None,
                    _ => g["coordinates"].as_array(),
                };
                if let Some([a, b, ..]) = positions.map(Vec::as_slice) {
                    *g = json!({"type": "LineString", "coordinates": [a, b]});
                }
            }
        }
        let mut paint = match kind {
            "fill" => json!({"fill-antialias": false}),
            "line" => json!({"line-width": 12, "line-offset": offset}),
            _ => json!({"circle-radius": 14}),
        };
        paint[format!("{kind}-translate")] = json!(translate);
        let filter = if kind == "fill" { json!(["==", ["geometry-type"], "Polygon"]) } else { json!(true) };
        // Line hits ignore cap and join styles. Round ones draw the same area.
        let layout = if kind == "line" { json!({"line-cap": "round", "line-join": "round"}) } else { json!({}) };
        let (pixels, index) = draw(&geometries, space, view, json!([{
            "id": "l", "type": kind, "source": "s", "filter": filter, "layout": layout, "paint": paint
        }]));
        let alpha = |x: usize, y: usize| pixels[(y * SIZE as usize + x) * 4 + 3];
        // Long lines bend in degrees, and hits follow the bend a little less closely than strokes.
        let reach = if kind == "line" && space == Space::Geographic { 2 } else { 1 };
        for (x, y) in points {
            // Only pixels whose neighbors agree are clearly inside or outside.
            let near = |v: usize| v.saturating_sub(reach)..=(v + reach).min(SIZE as usize - 1);
            let around: Vec<u8> = near(y).flat_map(|y| near(x).map(move |x| (x, y))).map(|(x, y)| alpha(x, y)).collect();
            let [px, py] = [x as f64 + 0.5, y as f64 + 0.5];
            let hit = query(&index, [px, py, px, py]) != "[]";
            if around.iter().all(|&a| a == 255) {
                prop_assert!(hit, "no hit on a drawn {} at {},{}", kind, x, y);
            } else if around.iter().all(|&a| a == 0) && !(space == Space::Globe && kind == "line") {
                // A globe narrows the drawn line toward its edge, but not the hit area.
                prop_assert!(!hit, "a hit on nothing for {} at {},{}", kind, x, y);
            }
        }
    }
}

#[test]
fn projected_line_hits_follow_pixel_offsets_and_translations() {
    use crate::{projection::test_crs, reproject::ProjectedView};

    // At 60° N a vertical Mercator step projects to about half its height in degrees.
    // Also turn a sloping line where the projection changes its direction relative to the map.
    for (offset, dy, lat, slope, bearing) in [(16, 0, 60., 0., 0.), (0, 16, 60., 0., 0.), (20, -8, 75., 2.5, 30.)] {
        let mut view = ProjectedView::fit(&test_crs::geographic(), [0., lat - 5., 20., lat + 5.], 200, 1.5, 0);
        view.bearing = bearing;
        let style = json!({
            "version": 8,
            "sources": {"s": {"type": "geojson", "data": {
                "type": "LineString", "coordinates": [[5, lat + slope], [15, lat - slope]]
            }}},
            "layers": [{"id": "l", "type": "line", "source": "s", "paint": {
                "line-width": 4, "line-offset": offset, "line-translate": [0, dy]
            }}]
        });
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
        r.enable_feature_queries();
        #[cfg(feature = "scene-capture")]
        r.enable_scene_capture();
        r.set_projected_view(&view).unwrap();
        let pixels = r.render().unwrap();
        let index = r.take_feature_index().unwrap();
        // Compare the middle column away from antialiased edges, in CSS pixels.
        let width = (view.width as f64 * view.pixel_ratio) as usize;
        let mut painted = 0;
        for (row, pixels) in pixels.chunks_exact(width * 4).enumerate() {
            let alpha = pixels[width / 2 * 4 + 3];
            if alpha == 0 || alpha == 255 {
                let x = (width as f64 / 2. + 0.5) / view.pixel_ratio;
                let y = (row as f64 + 0.5) / view.pixel_ratio;
                let hit = query(&index, [x, y, x, y]) != "[]";
                assert_eq!(hit, alpha == 255, "offset {offset}, translation {dy}, y {y}");
                painted += usize::from(alpha == 255);
            }
        }
        assert!(painted > 0);
        #[cfg(feature = "scene-capture")]
        if slope == 0. {
            let scene = r.take_scene().unwrap();
            let crate::SceneItem::Line { paths, .. } = &scene.items[0] else { panic!("expected a line") };
            // The captured centre line is 16 CSS pixels below the middle of the view.
            assert!(paths.iter().flatten().all(|p| (p[1] / view.pixel_ratio - 66.).abs() < 0.1));
        }
    }
}

#[test]
fn globe_line_hits_cross_the_antimeridian_with_the_stroke() {
    // The line ends just east of the antimeridian, and its round cap is drawn on both sides.
    let line = json!({"type": "LineString", "coordinates": [[-178.5, 0.0], [-150.0, 0.0]]});
    let view = View { center: [180.0, 0.0], tiled: false, ..View::tile(0, 0, 0, SIZE) };
    let layers = json!([{
        "id": "l", "type": "line", "source": "s", "layout": {"line-cap": "round"}, "paint": {"line-width": 12}
    }]);
    let (pixels, index) = draw(&[line], Space::Globe, view, layers);
    let mut west = 0;
    for x in 110..150 {
        let hit = query(&index, [x as f64 + 0.5, 128.5, x as f64 + 0.5, 128.5]) != "[]";
        match pixels[(128 * SIZE as usize + x) * 4 + 3] {
            255 => {
                assert!(hit, "no hit at {x}");
                west += u32::from(x < 128);
            }
            0 => assert!(!hit, "a hit on nothing at {x}"),
            _ => {}
        }
    }
    assert!(west > 0);
}
