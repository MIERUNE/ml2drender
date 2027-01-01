//! Turning the globe together with its data must not change the picture, wherever the antimeridian ends up.

use super::cases;
use crate::{Renderer, View};
use proptest::prelude::*;
use serde_json::{Value as J, json};

const SIZE: u32 = 128;

fn layer(kind: usize) -> J {
    let heatmap = |mode: &str| {
        json!({"id": "l", "type": "heatmap", "source": "s", "layout": {"heatmap-geometry-mode": mode}, "paint": {
            "heatmap-radius": 12,
            "heatmap-color": ["interpolate", ["linear"], ["heatmap-density"], 0, "black", 1, "white"]
        }})
    };
    match kind {
        0 => json!({"id": "l", "type": "fill", "source": "s", "paint": {"fill-color": "white"}}),
        1 => json!({"id": "l", "type": "line", "source": "s", "paint": {"line-color": "white", "line-width": 6}}),
        2 => {
            json!({"id": "l", "type": "circle", "source": "s", "paint": {"circle-color": "white", "circle-radius": 6}})
        }
        3 => heatmap("point"),
        4 => heatmap("line"),
        _ => heatmap("polygon"),
    }
}

fn draw(kind: usize, view: View, turn: f64, at: [f64; 2], radii: &[f64]) -> Vec<u8> {
    let step = std::f64::consts::TAU / radii.len() as f64;
    // Long edges would follow the rounded vertices differently, so add some between the corners.
    let corner = |i: usize| {
        let (sin, cos) = (i as f64 * step).sin_cos();
        let r = radii[i % radii.len()];
        [turn + at[0] + r * cos, at[1] + r * sin]
    };
    let ring: Vec<[f64; 2]> = (0..radii.len())
        .flat_map(|i| {
            let (a, b) = (corner(i), corner(i + 1));
            (0..8).map(move |k| [0, 1].map(|c| a[c] + (b[c] - a[c]) * f64::from(k) / 8.0))
        })
        .chain([corner(0)])
        .collect();
    let geometry = match kind {
        2 | 3 => json!({"type": "MultiPoint", "coordinates": ring}),
        1 | 4 => json!({"type": "LineString", "coordinates": ring}),
        _ => json!({"type": "Polygon", "coordinates": [ring]}),
    };
    let style = json!({
        "version": 8, "projection": {"type": "globe"},
        "sources": {"s": {"type": "geojson", "tolerance": 0, "data": geometry}},
        "layers": [{"id": "bg", "type": "background", "paint": {"background-color": "black"}}, layer(kind)]
    });
    let view = View { center: [view.center[0] + turn, view.center[1]], ..view };
    Renderer::new(&style.to_string(), view).unwrap().render().unwrap()
}

proptest! {
    #![proptest_config(cases(96))]

    #[test]
    fn turning_the_globe_keeps_the_picture(
        kind in 0usize..6,
        turn in -180.0f64..180.0,
        at in [-40.0f64..40.0, -40.0f64..40.0],
        radii in prop::collection::vec(5.0f64..30.0, 3..8),
        lat in -40.0f64..40.0,
        zoom in 0.0f64..3.0,
        bearing in -180.0f64..180.0,
    ) {
        let view = View {
            center: [0.0, lat], zoom, bearing, width: SIZE, height: SIZE, pixel_ratio: 1.0, margin: 0, tiled: false,
        };
        let [a, b] = [0.0, turn].map(|turn| draw(kind, view, turn, at, &radii));
        // Tiles cut and round the shapes elsewhere, which moves antialiased edges a little.
        let differ = a.chunks(4).zip(b.chunks(4)).filter(|(a, b)| a[0].abs_diff(b[0]) > 64).count();
        prop_assert!(differ <= 40, "{differ} pixels of layer kind {kind} differ");
    }
}

#[test]
fn fill_outside_the_view_stays_outside_after_a_turn() {
    // At zero longitude the clipped polygon doubles back along a tile buffer
    // across the horizon. Rejoining it around the globe used to paint half the view.
    let view = View {
        center: [0., 30.387642692832898],
        zoom: 2.2058319644754287,
        bearing: 0.,
        width: SIZE,
        height: SIZE,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    };
    let at = [-32.13312374567316, -17.08260380396024];
    let radii = [8.088186332314073, 23.51025773384109, 5., 5., 5., 23.114394542491183];
    for turn in [0., 6.9185771111671786] {
        let pixels = draw(0, view, turn, at, &radii);
        let count = pixels.as_chunks::<4>().0.iter().filter(|p| p[0] > 0).count();
        assert_eq!(count, 0, "turn = {turn}");
    }
}
