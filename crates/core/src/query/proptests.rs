//! The grid only speeds up queries, and hits agree with the drawn pixels.

use super::{Bounds, FeatureIndex};
use crate::{
    Renderer, ScreenCamera, ScreenProjection, View,
    projection::test_crs,
    proptests::cases,
    reproject::{ProjectedView, TileMatrixSet},
};
use proptest::prelude::*;
use serde_json::{Value as J, json};
use std::ops::RangeInclusive;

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

fn draw(geometries: &[J], space: Space, view: View, tilt: [f64; 2], layers: J) -> (Vec<u8>, FeatureIndex) {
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
    assert!(r.set_pitch(tilt[0]) && r.set_roll(tilt[1]));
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
    // From 11 to 12, a globe turns into a flat map.
    let zoom = prop_oneof![9 => 0.0f64..5.0, 1 => 11.0f64..12.0];
    (center, -60.0f64..60.0, zoom, -180.0f64..180.0).prop_map(|(lng, lat, zoom, bearing)| View {
        center: [lng, lat],
        zoom,
        bearing,
        tiled: false,
        ..View::tile(0, 0, 0, SIZE)
    })
}

/// A pitch and a roll. Steep ones show the horizon.
fn tilts() -> impl Strategy<Value = [f64; 2]> {
    let pitch =
        prop_oneof![2 => Just(0.0), 2 => 0.0f64..60.0, 2 => 60.0f64..crate::MAX_PITCH, 1 => Just(crate::MAX_PITCH)];
    let roll = prop_oneof![2 => Just(0.0), 1 => -180.0f64..180.0];
    (pitch, roll).prop_map(Into::into)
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
        tilt in tilts(),
        boxes in prop::collection::vec((-20.0f64..276.0, -20.0f64..276.0, 0.0f64..90.0, 0.0f64..90.0), 1..12),
    ) {
        let (_, mut index) = draw(&geometries, space, view, tilt, json!([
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
    fn hits_match_the_drawn_pixels(
        geometries in prop::collection::vec(geometry(), 1..5),
        space in spaces(),
        view in views(),
        tilt in tilts(),
        kind in prop::sample::select(vec!["fill", "line", "circle"]),
        translate in prop_oneof![Just([0, 0]), [-30i32..=30, -30i32..=30]],
        offset in prop_oneof![Just(0), -20i32..=20],
        // The first pixel, and how many more are to its right and below.
        boxes in prop::collection::vec(
            (1usize..255, 1usize..255, prop_oneof![Just([0, 0]), [0usize..16, 0usize..16]]), 1024
        ),
    ) {
        let tilt = if matches!(space, Space::Mercator | Space::Globe) { tilt } else { [0.0; 2] };
        // Strokes that reach over the curved edge of the map are not always hit there. Where the whole globe
        // shows, nor are strokes shifted so far that their middle is beyond the edge.
        prop_assume!(kind != "line" || space != Space::EqualEarth);
        let (translate, offset) = if space == Space::Globe && view.zoom < 1.0 { ([0, 0], 0) } else { (translate, offset) };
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
        let (pixels, index) = draw(&geometries, space, view, tilt, json!([{
            "id": "l", "type": kind, "source": "s", "filter": filter, "layout": layout, "paint": paint
        }]));
        let alpha = |x: usize, y: usize| pixels[(y * SIZE as usize + x) * 4 + 3];
        // Long lines bend in degrees, and hits follow the bend a little less closely than strokes.
        let reach = if kind == "line" && space == Space::Geographic { 2 } else { 1 };
        // At the edge of a globe, a pixel covers so much ground that a thin stroke can miss it.
        let camera = ScreenCamera { view, projection: ScreenProjection::Globe(1.0), pitch: tilt[0], roll: tilt[1] };
        let at_edge = |[x, y]: [f64; 2]| {
            let around = [[0., 1.], [1., 0.], [0.7, 0.7], [0.7, -0.7]].map(|d| d.map(|v: f64| v * 10.));
            let on = |u: f64, v: f64| camera.unproject([x + u, y + v]).is_some();
            space == Space::Globe && !around.into_iter().all(|[u, v]| on(u, v) && on(-u, -v))
        };
        // Far away on a tilted map, a stroke can be so flat that it passes between the middles of the pixels.
        let projection = if space == Space::Globe { ScreenProjection::Globe(1.0) } else { ScreenProjection::Mercator };
        let camera = ScreenCamera { projection, ..camera };
        let on_map = |x: f64, y: f64| {
            let [lng, lat] = camera.unproject([x, y])?;
            Some([crate::tile::mercator_x(lng), crate::tile::mercator_y(lat)])
        };
        let flat = |[x, y]: [f64; 2]| {
            let width = 12. / (512. * view.zoom.exp2());
            tilt[0] > 0. && [[0.5, 0.], [0., 0.5]].into_iter().any(|[u, v]| {
                match (on_map(x - u, y - v), on_map(x + u, y + v)) {
                    (Some(a), Some(b)) => ((a[0] - b[0]) - (a[0] - b[0]).round()).hypot(a[1] - b[1]) > width,
                    _ => true,
                }
            })
        };
        for (x, y, [w, h]) in boxes {
            let [right, bottom] = [x + w, y + h].map(|v| v.min(254));
            let all = |xs: RangeInclusive<usize>, ys: RangeInclusive<usize>, value: u8| {
                ys.into_iter().all(|y| xs.clone().all(|x| alpha(x, y) == value))
            };
            // Only pixels whose neighbors agree are clearly inside or outside.
            let near = |from: usize, to: usize| from.saturating_sub(reach)..=(to + reach).min(SIZE as usize - 1);
            let bounds = [x, y, right, bottom].map(|v| v as f64 + 0.5);
            let hit = query(&index, bounds) != "[]";
            let [l, t, r, b] = bounds;
            if (y..=bottom).any(|y| (x..=right).any(|x| all(near(x, x), near(y, y), 255))) {
                prop_assert!(hit, "no hit on a drawn {} in {:?}", kind, bounds);
            } else if all(near(x, right), near(y, bottom), 0)
                // Boxes also find the thin parts of areas that show between the middles of the pixels.
                && !(kind == "fill" && [w, h] != [0, 0])
                && !(kind == "line"
                    && [[l, t], [r, t], [l, b], [r, b]].into_iter().any(|p| at_edge(p) || [w, h] != [0, 0] && flat(p)))
            {
                prop_assert!(!hit, "a hit on nothing for {} in {:?}", kind, bounds);
            }
        }
    }
}

#[test]
fn strokes_close_to_a_steep_camera_are_hit_at_their_edge() {
    let line = json!({"type": "LineString", "coordinates": [[-115.675, 45.522], [-179.057, 25.396]]});
    let (center, zoom, bearing) = ([121.3765, 52.3155], 0.94509, -90.1388);
    let view = View { center, zoom, bearing, tiled: false, ..View::tile(0, 0, 0, SIZE) };
    let layers = json!([{"id": "l", "type": "line", "source": "s", "paint": {
        "line-width": 12, "line-offset": 17, "line-translate": [0, -13]
    }}]);
    let (pixels, index) = draw(&[line], Space::Mercator, view, [84.2431, -50.6927], layers);
    for y in 150..210 {
        let (mut drawn, mut hit) = (0.0, 0.0);
        for x in 0..60 {
            let at = [x as f64 + 0.5, y as f64 + 0.5];
            drawn += f64::from(pixels[(y * SIZE as usize + x) * 4 + 3]) / 255.0;
            hit += f64::from(u8::from(query(&index, [at[0], at[1], at[0], at[1]]) != "[]"));
        }
        assert!(drawn > 1.0 && (drawn - hit).abs() <= 1.5, "row {y}: {drawn} drawn, {hit} hit");
    }
}

#[test]
fn areas_up_to_the_horizon_have_no_gaps() {
    // A part of the area is beyond the horizon, so its hits are tested in triangles.
    let area = json!({"type": "Polygon", "coordinates": [[
        [28.268285308642017, 9.439239801132066], [35.24591441448044, 33.9918575658611],
        [9.690043854422253, 22.21057978516953], [15.224376343620195, 0.688827734618684],
        [27.577302303016964, 8.488183284836913], [28.268285308642017, 9.439239801132066]
    ]]});
    let center = [9.92515823751105, 16.33367291305033];
    let (zoom, bearing) = (4.645022629143458, -14.801764468240249);
    let view = View { center, zoom, bearing, tiled: false, ..View::tile(0, 0, 0, SIZE) };
    let layers = json!([{"id": "l", "type": "fill", "source": "s", "paint": {"fill-antialias": false}}]);
    let (pixels, index) = draw(&[area], Space::Globe, view, [85.0, 0.0], layers);
    let drawn = (0..SIZE as usize * SIZE as usize).filter(|i| pixels[i * 4 + 3] == 255);
    let missed: Vec<_> = drawn
        .map(|i| [(i % SIZE as usize) as f64 + 0.5, (i / SIZE as usize) as f64 + 0.5])
        .filter(|&[x, y]| query(&index, [x, y, x, y]) == "[]")
        .collect();
    assert!(missed.is_empty(), "{missed:?}");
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
    let (pixels, index) = draw(&[line], Space::Globe, view, [0.0; 2], layers);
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

#[test]
fn globe_line_hits_are_as_wide_as_the_stroke() {
    // Wide close to a tilted camera, and narrow towards the edge of the globe.
    let meridian = json!({"type": "LineString", "coordinates": [[0.0, -40.0], [0.0, 80.0]]});
    let layers = json!([{"id": "l", "type": "line", "source": "s", "paint": {"line-width": 12}}]);
    for (center, zoom, pitch, rows) in [([0.0, 0.0], 3.0, 80.0, [140, 250]), ([-70.0, 0.0], 0.0, 0.0, [125, 130])] {
        let view = View { center, zoom, tiled: false, ..View::tile(0, 0, 0, SIZE) };
        let (pixels, index) = draw(std::slice::from_ref(&meridian), Space::Globe, view, [pitch, 0.0], layers.clone());
        for y in rows {
            let row = (0..SIZE as usize).map(|x| {
                let [px, py] = [x as f64 + 0.5, y as f64 + 0.5];
                (pixels[(y * SIZE as usize + x) * 4 + 3], query(&index, [px, py, px, py]) != "[]")
            });
            let (drawn, hit) =
                row.fold((0.0, 0.0), |(d, h), (a, hit)| (d + f64::from(a) / 255.0, h + f64::from(u8::from(hit))));
            assert!(drawn > 1.0 && (drawn - hit).abs() <= 1.5, "pitch {pitch}, row {y}: {drawn} drawn, {hit} hit");
        }
    }
}
