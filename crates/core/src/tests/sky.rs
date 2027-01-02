use crate::{Renderer, View};
use serde_json::{Value, json};

const SIZE: usize = 200;

fn view(zoom: f64) -> View {
    View {
        center: [20., 30.],
        zoom,
        bearing: 20.,
        width: SIZE as u32,
        height: SIZE as u32,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    }
}

fn style(projection: &str, sky: Value) -> Value {
    json!({
        "version": 8,
        "projection": {"type": projection},
        "sky": sky,
        "transition": {"duration": 1000},
        "sources": {"p": {"type": "geojson", "data": {"type": "Point", "coordinates": [20., 30.]}}},
        "layers": [
            {"id": "b", "type": "background", "paint": {"background-color": "#a40"}},
            {"id": "c", "type": "circle", "source": "p", "paint": {"circle-radius": 9, "circle-color": "#00f"}}
        ]
    })
}

fn renderer(style: &Value, zoom: f64, pitch: f64) -> Renderer {
    let mut r = Renderer::new(&style.to_string(), view(zoom)).unwrap();
    assert!(r.set_pitch(pitch));
    assert!(r.needs().is_empty());
    r
}

fn draw(style: &Value, zoom: f64, pitch: f64) -> Vec<[u8; 4]> {
    renderer(style, zoom, pitch).render().unwrap().as_chunks::<4>().0.to_vec()
}

#[test]
fn a_map_without_its_horizon_in_view_does_not_change() {
    for (projection, zoom, pitches) in
        [("mercator", 14., vec![0., 30., 55., 60.]), ("globe", 1., vec![0., 60.]), ("globe", 9., vec![0., 30.])]
    {
        // The atmosphere is not the sky, and shows around a globe from far away.
        let [with, without] = [json!({"sky-color": "#f0f", "atmosphere-blend": 0}), json!({"atmosphere-blend": 0})]
            .map(|s| style(projection, s));
        for pitch in pitches {
            assert!(draw(&with, zoom, pitch) == draw(&without, zoom, pitch), "{projection} {zoom} {pitch}");
        }
    }
}

#[test]
fn the_sky_fills_all_that_the_map_leaves_empty() {
    for projection in ["mercator", "vertical-perspective"] {
        for (zoom, pitch) in [(14., 80.), (18.5, 85.), (20.5, 85.)] {
            let clear =
                json!({"atmosphere-blend": 0, "sky-color": "#08f", "horizon-color": "#08f", "fog-ground-blend": 1});
            let pixels = draw(&style(projection, clear), zoom, pitch);
            let blue = pixels.iter().filter(|p| p[2] > 200 && p[0] < 50).count();
            assert!(pixels.iter().all(|p| p[3] == 255), "{projection} {zoom} {pitch}");
            assert!(blue > SIZE * 10, "{projection} {zoom} {pitch}: {blue}");
        }
    }
}

#[test]
fn fog_covers_the_ground_and_not_what_stands_on_it() {
    for projection in ["mercator", "vertical-perspective"] {
        let fog = |blend: f64| {
            let sky =
                json!({"atmosphere-blend": 0, "fog-color": "#fff", "horizon-color": "#fff", "fog-ground-blend": blend});
            let mut style = style(projection, sky);
            // A mark near the horizon.
            style["sources"]["p"]["data"]["coordinates"] = json!([20.0035, 30.0085]);
            draw(&style, 14., 80.)
        };
        let (foggy, clear) = (fog(0.), fog(1.));
        let blue = |px: &[[u8; 4]]| px.iter().filter(|p| **p == [0, 0, 255, 255]).count();
        assert!(blue(&clear) > 60 && blue(&foggy) == blue(&clear), "{projection} {} {}", blue(&clear), blue(&foggy));
        // The fog gets thicker in the distance, and starts at the middle of the view.
        let column = |px: &[[u8; 4]]| (0..SIZE).map(|y| px[y * SIZE + 20][2]).collect::<Vec<_>>();
        let (foggy, clear) = (column(&foggy), column(&clear));
        assert_eq!(foggy[SIZE * 3 / 4..], clear[SIZE * 3 / 4..], "{projection}");
        let ground: Vec<_> = foggy.iter().zip(&clear).filter(|(_, c)| **c == 0).map(|(f, _)| *f).collect();
        assert!(ground.is_sorted_by(|a, b| a >= b) && ground[2] > 150, "{projection} {ground:?}");
    }
}

#[test]
fn the_sky_and_the_fog_change_gradually_with_the_style() {
    let sky = |color: &str, blend: f64| {
        style("mercator", json!({"sky-color": color, "fog-ground-blend": blend, "sky-horizon-blend": 0}))
    };
    let (from, to) = (sky("#000", 0.9), sky("#fff", 0.1));
    let mut r = renderer(&from, 14., 80.);
    r.render_frame_ms(0, Some(0.), 0.).unwrap();
    r.set_style(&to.to_string()).unwrap();
    let mut frame = |t: f64| {
        let (rgba, pending) = r.render_frame_ms(0, Some(t), 0.).unwrap();
        (rgba.as_chunks::<4>().0.to_vec(), pending)
    };
    assert!(frame(0.) == (draw(&from, 14., 80.), true));
    let (middle, pending) = frame(500.);
    // The blend is a number, so halfway it is exactly that of a style in between. So is the gray.
    assert!(pending && middle[0][0].abs_diff(128) <= 1);
    assert!(middle[SIZE * 60..] == draw(&sky("#808080", 0.5), 14., 80.)[SIZE * 60..]);
    assert!(frame(1000.) == (draw(&to, 14., 80.), false));
}
