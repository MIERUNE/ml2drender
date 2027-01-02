//! Terrain in views so steep that they show fog and the sky.
use crate::{Renderer, View};
use proptest::prelude::*;
use serde_json::json;

const SIZE: [u32; 2] = [160, 120];

fn style() -> String {
    let lines: Vec<_> = (0..40)
        .map(|i| f64::from(i) * 0.1)
        .flat_map(|d| [json!([[136., 34. + d], [143., 34. + d]]), json!([[137.5 + d, 33.], [137.5 + d, 39.]])])
        .collect();
    json!({
        "version": 8,
        "sky": {"sky-color": "#199ef3", "horizon-color": "#f0e8d0", "fog-color": "#d8dce8", "fog-ground-blend": 0.5},
        "sources": {
            "roads": {"type": "geojson", "data": {"type": "MultiLineString", "coordinates": lines}},
            "land": {"type": "geojson", "data": {"type": "Polygon", "coordinates": [
                [[139.6, 35.55], [140.4, 35.55], [140.4, 37.5], [139.6, 37.5], [139.6, 35.55]]
            ]}}
        },
        "layers": [
            {"id": "ground", "type": "background", "paint": {"background-color": "#e8e4d0"}},
            {"id": "land", "type": "fill", "source": "land", "paint": {"fill-color": "#70b060"}},
            {"id": "roads", "type": "line", "source": "roads", "paint": {"line-color": "#804020", "line-width": 4}}
        ]
    })
    .to_string()
}

fn view(zoom: f64, bearing: f64) -> View {
    let [width, height] = SIZE;
    View { center: [139.7, 35.6], zoom, bearing, width, height, tiled: false, ..View::tile(0, 0, 0, 512) }
}

fn terrain(view: View, pitch: f64, height: impl Fn(f64, f64) -> f64) -> Vec<[u8; 4]> {
    let mut r = Renderer::new(&style(), view).unwrap();
    let n = 128;
    let at = |i: usize| (height(i as f64 % n as f64 / (n - 1) as f64, (i / n) as f64 / (n - 1) as f64)) as f32;
    r.set_terrain([138.2, 34.1, 141.2, 37.1], [n; 2], (0..n * n).map(at).collect()).unwrap();
    r.prepare_perspective_at_pitch(pitch).unwrap();
    assert!(r.needs().is_empty());
    r.render_at_pitch(pitch).unwrap().as_chunks().0.to_vec()
}

fn flat(view: View, pitch: f64) -> Vec<[u8; 4]> {
    let mut r = Renderer::new(&style(), view).unwrap();
    assert!(r.set_pitch(pitch) && r.needs().is_empty());
    r.render().unwrap().as_chunks().0.to_vec()
}

proptest! {
    #[test]
    fn level_terrain_looks_like_the_flat_map_up_to_the_sky(
        zoom in 9.0..14., bearing in -180.0..180., pitch in prop_oneof![Just(85.), 60.0..85.],
    ) {
        let view = view(zoom, bearing);
        let (got, expected) = (terrain(view, pitch, |_, _| 0.), flat(view, pitch));
        let far = |(a, b): (&[u8; 4], &[u8; 4])| a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > 16);
        let wrong = got.iter().zip(&expected).filter(|&pair| far(pair)).count();
        prop_assert!(wrong <= got.len() / 200, "{} of {} pixels differ", wrong, got.len());
    }
}

#[test]
fn mountains_hide_the_sky() {
    let (view, pitch) = (view(10., 0.), 80.);
    let [w, h] = SIZE.map(|n| n as usize);
    let rows_of_sky = |picture: &[[u8; 4]]| {
        let level = flat(view, pitch);
        (0..h).take_while(|y| picture[y * w + w / 2] == level[y * w + w / 2]).count()
    };
    let wall = terrain(view, pitch, |_, y| if (0.35..0.4).contains(&y) { 6000. } else { 0. });
    let level = terrain(view, pitch, |_, _| 0.);
    assert!(wall.iter().all(|px| px[3] == 255));
    // The horizon is a third of the view from the top.
    assert!(rows_of_sky(&level) > h / 4, "{}", rows_of_sky(&level));
    assert!(rows_of_sky(&wall) < h / 8, "{}", rows_of_sky(&wall));
    // The end of the map is not the end of the terrain, which would stand in front of the sky.
    let far = terrain(view, pitch, |_, y| if (0.2..0.3).contains(&y) { 6000. } else { 0. });
    assert_eq!(rows_of_sky(&far), rows_of_sky(&level));
}

#[test]
fn raised_lines_without_terrain_stand_before_the_sky() {
    let (view, pitch) = (view(10., 0.), 80.);
    let mut style: serde_json::Value = serde_json::from_str(&style()).unwrap();
    style["sources"]["wire"] = json!({"type": "geojson", "heightMode": "absolute", "data": {
        "type": "LineString", "coordinates": [[139.69, 35.7, 3000.], [139.71, 35.7, 3000.]]
    }});
    style["layers"].as_array_mut().unwrap().push(json!({"id": "wire", "type": "line", "source": "wire"}));
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    r.prepare_perspective_at_pitch(pitch).unwrap();
    assert!(r.needs().is_empty());
    let got = r.render_at_pitch(pitch).unwrap();
    let expected = flat(view, pitch);
    let far = |(a, b): (&[u8; 4], &[u8; 4])| a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > 16);
    let wrong = got.as_chunks().0.iter().zip(&expected).filter(|&pair| far(pair)).count();
    assert!((1..expected.len() / 50).contains(&wrong), "{wrong}");
}
