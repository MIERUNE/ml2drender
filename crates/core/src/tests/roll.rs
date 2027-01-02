use crate::{Renderer, View};
use serde_json::{Value, json};

const SIZE: usize = 256;

fn view(bearing: f64) -> View {
    View {
        center: [0.0001, 0.00005],
        zoom: 17.,
        bearing,
        width: SIZE as u32,
        height: SIZE as u32,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    }
}

fn square([x, y]: [f64; 2], r: f64, color: &str, height: f64) -> Value {
    json!({"type": "Feature", "properties": {"c": color, "h": height}, "geometry": {"type": "Polygon",
        "coordinates": [[[x - r, y - r], [x + r, y - r], [x + r, y + r], [x - r, y + r], [x - r, y - r]]]}})
}

fn style(projection: &str) -> Value {
    json!({
        "version": 8,
        "projection": {"type": projection},
        "light": {"anchor": "viewport", "position": [1.15, 210, 45], "shadow-intensity": 0.9},
        "sky": {"fog-ground-blend": 0.2},
        "sources": {
            "s": {"type": "geojson", "data": {"type": "FeatureCollection", "features": [
                square([-0.0004, 0.0004], 0.0002, "#f00", 0.),
                square([0.0005, 0.0002], 0.0003, "#0a0", 0.),
                square([0.0001, -0.0005], 0.0002, "#00f", 40.)]}},
            "l": {"type": "geojson", "data": {"type": "LineString",
                "coordinates": [[-0.001, -0.0002], [0.0003, 0.0001], [0.0004, 0.001]]}}
        },
        "layers": [
            {"id": "b", "type": "background", "paint": {"background-color": "#eee"}},
            {"id": "f", "type": "fill", "source": "s",
                "paint": {"fill-color": ["get", "c"], "fill-translate": [9, 4], "fill-translate-anchor": "viewport"}},
            {"id": "l", "type": "line", "source": "l", "paint": {"line-width": 7, "line-color": "#808"}},
            {"id": "c", "type": "circle", "source": "l", "paint": {"circle-radius": 9, "circle-color": "#088",
                "circle-pitch-alignment": "map"}},
            {"id": "e", "type": "fill-extrusion", "source": "s", "filter": [">", ["get", "h"], 0],
                "paint": {"fill-extrusion-color": ["get", "c"], "fill-extrusion-height": ["get", "h"],
                    "fill-extrusion-ambient-occlusion-intensity": 0.5}}
        ]
    })
}

fn draw(style: &Value, view: View, pitch: f64, roll: f64) -> Vec<[u8; 4]> {
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    assert!(r.set_pitch(pitch) && r.set_roll(roll));
    assert!(r.needs().is_empty());
    r.render().unwrap().as_chunks::<4>().0.to_vec()
}

/// The share of pixels that differ by more than rounding and antialiasing.
fn differing(a: &[[u8; 4]], b: &[[u8; 4]]) -> f64 {
    assert_eq!(a.len(), b.len());
    let far = |(p, q): (&[u8; 4], &[u8; 4])| p.iter().zip(q).any(|(x, y)| x.abs_diff(*y) > 24);
    a.iter().zip(b).filter(|&pair| far(pair)).count() as f64 / a.len() as f64
}

/// A square picture turned against a clockwise roll.
fn turned(level: &[[u8; 4]], roll: f64) -> Vec<[u8; 4]> {
    let last = SIZE - 1;
    (0..SIZE * SIZE)
        .map(|i| {
            let (x, y) = (i % SIZE, i / SIZE);
            let (x, y) = match roll {
                90. => (last - y, x),
                180. => (last - x, last - y),
                _ => (y, last - x),
            };
            level[y * SIZE + x]
        })
        .collect()
}

#[test]
fn a_roll_turns_the_finished_picture() {
    for projection in ["mercator", "vertical-perspective"] {
        let style = style(projection);
        for (bearing, pitch) in [(0., 0.), (35., 0.), (0., 50.), (-120., 60.), (50., 80.)] {
            let level = draw(&style, view(bearing), pitch, 0.);
            for roll in [90., 180., -90.] {
                let rolled = draw(&style, view(bearing), pitch, roll);
                let turned = turned(&level, roll);
                let share = differing(&rolled, &turned);
                assert!(share < 0.002, "{projection} {bearing} {pitch} {roll}: {share}");
                assert!(differing(&rolled, &level) > 0.05);
            }
        }
    }
}

#[test]
fn a_roll_of_a_level_map_is_a_bearing_that_expressions_do_not_see() {
    let mut style = style("mercator");
    style["light"]["anchor"] = "map".into();
    style["layers"][1]["paint"]["fill-translate-anchor"] = "map".into();
    assert!(draw(&style, view(20.), 0., 30.) == draw(&style, view(50.), 0., 0.));
    style["layers"][1]["paint"]["fill-translate-anchor"] = "viewport".into();
    assert!(draw(&style, view(20.), 0., 30.) != draw(&style, view(50.), 0., 0.));
}

#[test]
fn a_reused_renderer_rolls_like_a_new_one() {
    for projection in ["mercator", "vertical-perspective"] {
        let style = style(projection);
        let mut r = Renderer::new(&style.to_string(), view(0.)).unwrap();
        for (bearing, pitch, roll) in
            [(0., 0., 0.), (0., 0., 15.), (0., 40., 15.), (70., 40., -100.), (70., 40., 0.), (70., 0., 0.)]
        {
            r.set_view(view(bearing));
            assert!(r.set_pitch(pitch) && r.set_roll(roll));
            assert!(r.needs().is_empty());
            let reused = r.render().unwrap();
            assert!(reused.as_chunks::<4>().0 == draw(&style, view(bearing), pitch, roll), "{bearing} {pitch} {roll}");
        }
    }
    let mut r = Renderer::new(&style("mercator").to_string(), view(0.)).unwrap();
    assert!(!r.set_roll(f64::NAN) && !r.set_roll(f64::INFINITY));
}

#[test]
fn map_tiles_do_not_roll() {
    let style = style("mercator");
    let tile = View { tiled: true, ..view(0.) };
    assert!(draw(&style, tile, 40., 70.) == draw(&style, tile, 0., 0.));
}

#[test]
fn the_screen_camera_finds_what_a_rolled_view_draws() {
    for projection in ["mercator", "vertical-perspective"] {
        for (bearing, pitch, roll) in [(0., 0., 40.), (30., 50., 75.), (-100., 60., -160.), (10., 85., 20.)] {
            let at = [0.0004, -0.0001];
            let mut style = style(projection);
            style["sources"]["l"]["data"] = json!({"type": "Point", "coordinates": at});
            style["layers"] = json!([{"id": "c", "type": "circle", "source": "l", "paint": {"circle-radius": 6}}]);
            style.as_object_mut().unwrap().remove("sky");
            let mut r = Renderer::new(&style.to_string(), view(bearing)).unwrap();
            assert!(r.set_pitch(pitch) && r.set_roll(roll));
            assert!(r.needs().is_empty());
            let pixels = r.render().unwrap();
            let [mut x, mut y, mut sum] = [0.; 3];
            for (i, p) in pixels.as_chunks::<4>().0.iter().enumerate() {
                let a = f64::from(p[3]);
                x += a * ((i % SIZE) as f64 + 0.5);
                y += a * ((i / SIZE) as f64 + 0.5);
                sum += a;
            }
            let drawn = [x / sum, y / sum];
            let camera = r.screen_camera().unwrap();
            let found = camera.project(at).unwrap();
            assert!((0..2).all(|i| (drawn[i] - found[i]).abs() < 0.3), "{drawn:?} {found:?}");
            let back = camera.unproject(found).unwrap();
            assert!((0..2).all(|i| (back[i] - at[i]).abs() < 1e-8), "{back:?}");
        }
    }
}

#[test]
fn a_roll_that_shows_the_horizon_keeps_the_map_below_it() {
    // Turned on its side, the view is four times as far across as it is high.
    for roll in [90., -90., 60.] {
        let wide = View { width: 1024, height: 256, ..view(0.) };
        let mut style = style("mercator");
        style.as_object_mut().unwrap().remove("sky");
        let pixels = draw(&style, wide, 60., roll);
        let at = |x: usize, y: usize| pixels[y * 1024 + x];
        assert_eq!(at(512, 128)[3], 255);
        // The feet of the camera are to the right with a positive roll.
        let near = if roll > 0. { 1000 } else { 24 };
        assert_eq!(at(near, 128)[3], 255, "{roll}");
        let share = pixels.iter().filter(|p| p[3] == 255).count() as f64 / pixels.len() as f64;
        assert!(share > 0.6, "{roll}: {share}");
    }
}

#[test]
fn a_roll_that_shows_the_horizon_asks_for_few_tiles() {
    let style = json!({"version": 8,
        "sources": {"v": {"type": "vector", "tiles": ["https://t.example/{z}/{x}/{y}"], "maxzoom": 17}},
        "layers": [{"id": "f", "type": "fill", "source": "v", "source-layer": "a"}]});
    for (width, height) in [(1024, 256), (2048, 256), (1024, 1024)] {
        for (pitch, roll) in [(60., 0.), (60., 45.), (60., 90.), (85., 0.), (85., 45.), (85., 90.)] {
            let mut r = Renderer::new(&style.to_string(), View { width, height, ..view(0.) }).unwrap();
            assert!(r.set_pitch(pitch) && r.set_roll(roll));
            let count = r.needs().len();
            assert!((1..100).contains(&count), "{width}x{height} {pitch} {roll}: {count}");
        }
    }
}

#[test]
fn a_roll_turns_the_air_around_a_globe() {
    let style = json!({
        "version": 8,
        "projection": {"type": "vertical-perspective"},
        "light": {"anchor": "map", "position": [1.5, 120, 70]},
        "sky": {"atmosphere-blend": 1},
        "sources": {},
        "layers": [{"id": "b", "type": "background", "paint": {"background-color": "#246"}}]
    });
    let far = View { center: [20., 30.], zoom: 0., ..view(25.) };
    for pitch in [0., 45.] {
        let level = draw(&style, far, pitch, 0.);
        for roll in [90., 180., -90.] {
            let rolled = draw(&style, far, pitch, roll);
            let share = differing(&rolled, &turned(&level, roll));
            assert!(share < 0.002, "{pitch} {roll}: {share}");
            assert!(differing(&rolled, &level) > 0.02, "{pitch} {roll}");
        }
    }
}

#[test]
fn shadows_end_with_the_map_below_the_horizon() {
    let wide = View { width: 1024, height: 256, ..view(0.) };
    let mut style = style("mercator");
    style.as_object_mut().unwrap().remove("sky");
    style["sources"]["s"]["data"]["features"].as_array_mut().unwrap().push(square([0.002, 0.], 0.0003, "#00f", 60.));
    let pixels = draw(&style, wide, 60., 90.);
    let mut plain = style.clone();
    plain["light"]["shadow-intensity"] = 0.into();
    let plain = draw(&plain, wide, 60., 90.);
    let changed = pixels.iter().zip(&plain).filter(|(a, b)| a != b).count();
    assert!(changed > 1000, "{changed}");
    // The map leaves the same pixels empty, and nothing is darkened there.
    assert!(pixels.iter().zip(&plain).all(|(a, b)| (a[3] == 0) == (b[3] == 0)));
}

#[test]
fn standard_render_draws_terrain_and_height_mode_lines() {
    // 1. GeoJSON heightMode ("absolute" vs "ground") elevated line via standard Renderer::render().
    let line_style = |mode: &str, height: f64| {
        json!({
            "version": 8,
            "sources": {
                "elev": {
                    "type": "geojson",
                    "heightMode": mode,
                    "data": {
                        "type": "Feature",
                        "properties": {},
                        "geometry": {
                            "type": "LineString",
                            "coordinates": [[-0.001, 0.0, height], [0.001, 0.0, height]]
                        }
                    }
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#ffffff"}},
                {"id": "elev-line", "type": "line", "source": "elev", "paint": {"line-color": "#ff0000", "line-width": 6}}
            ]
        })
    };
    let flat = draw(&line_style("ground", 0.), view(0.), 50., 0.);
    let lifted = draw(&line_style("absolute", 80.), view(0.), 50., 0.);
    assert!(lifted.iter().any(|p| p[0] > 200 && p[1] < 50 && p[2] < 50), "elevated line should draw red pixels");
    assert!(differing(&flat, &lifted) > 0.005, "heightMode=absolute should shift the line on pitched views");

    // 2. Terrain style via standard Renderer::render() (using a synthetic terrarium DEM tile).
    let dem_rgba = [128u8, 50, 0, 255].repeat(4 * 4);
    let dem_png = crate::encode_png(&dem_rgba, 4, 4).unwrap();
    let terrain_style = json!({
        "version": 8,
        "terrain": {"source": "dem", "exaggeration": 1.0},
        "sources": {
            "dem": {"type": "raster-dem", "tiles": ["local://dem/{z}/{x}/{y}.png"], "tileSize": 256, "encoding": "terrarium", "maxzoom": 14},
            "box": {"type": "geojson", "data": square([0.0001, 0.00005], 0.0003, "#00f", 30.)}
        },
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "#eeeeee"}},
            {"id": "bldg", "type": "fill-extrusion", "source": "box",
                "paint": {"fill-extrusion-color": "#0000ff", "fill-extrusion-height": 30}}
        ]
    });
    let mut r = Renderer::new(&terrain_style.to_string(), view(0.)).unwrap();
    assert!(r.set_pitch(45.));
    for _ in 0..8 {
        let needs = r.needs();
        if needs.is_empty() {
            break;
        }
        for res in needs {
            r.provide(&res.url, Some(&dem_png));
        }
    }
    assert!(r.needs().is_empty());
    let pixels = r.render().unwrap();
    let blue = pixels.as_chunks::<4>().0.iter().filter(|p| p[2] > 150 && p[0] < 80).count();
    assert!(blue > 500, "terrain + fill-extrusion should render via standard render(), got {blue} blue pixels");
}
