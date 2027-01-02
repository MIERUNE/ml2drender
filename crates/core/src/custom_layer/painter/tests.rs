use super::super::tests::in_bands;
use super::*;
use crate::View;
use crate::custom_layer::PROPERTY;
use crate::reproject::ProjectedView;
use proptest::prelude::*;
use serde_json::{Value as J, json};
use std::f64::consts::PI;
use std::sync::Mutex;

#[path = "../../../../../examples/custom-layer/glow.rs"]
mod glow;

const TYPE: &str = "com.example:glow";

type Light = ([f64; 2], f64, [u8; 3]);

fn points(lights: &[Light]) -> J {
    json!({"type":"FeatureCollection","features": lights.iter().enumerate().map(|(i, (at, radius, [r, g, b]))| json!({
        "type":"Feature","id":i,"properties":{"radius":radius,"color":format!("rgb({r},{g},{b})")},
        "geometry":{"type":"Point","coordinates":at}
    })).collect::<Vec<_>>()})
}

/// Lights between a ground and, if asked for, an opaque square and a marker above them.
fn style(lights: &[Light], ground: &str, roof: Option<[f64; 4]>, marker: Option<[f64; 2]>) -> String {
    let [w, s, e, n] = roof.unwrap_or_default();
    json!({
        "version":8,
        "sources":{
            "lights":{"type":"geojson","data":points(lights)},
            "roof":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[w,s],[e,s],[e,n],[w,n],[w,s]]]}},
            "marker":{"type":"geojson","data":{"type":"FeatureCollection",
                "features":[place(marker.unwrap_or_default())]}},
        },
        PROPERTY:{TYPE:{"paint":[
            {"name":"com.example:radius","type":"number","default":10},
            {"name":"com.example:color","type":"color","default":"#fff"},
        ]}},
        "layers":[
            {"id":"ground","type":"background","paint":{"background-color":ground}},
            {"id":"glow","type":TYPE,"source":"lights",
             "paint":{"com.example:radius":["get","radius"],"com.example:color":["get","color"]}},
            {"id":"roof","type":"fill","source":"roof","paint":{"fill-color":"#246"},
             "layout":{"visibility":if roof.is_some() { "visible" } else { "none" }}},
            {"id":"marker","type":"circle","source":"marker","paint":{"circle-radius":4,"circle-color":"#f0f"},
             "layout":{"visibility":if marker.is_some() { "visible" } else { "none" }}},
        ],
    })
    .to_string()
}

fn place(at: [f64; 2]) -> J {
    json!({"type":"Feature","id":1,"properties":{},"geometry":{"type":"Point","coordinates":at}})
}

fn view(center: [f64; 2], zoom: f64) -> View {
    View { center, zoom, bearing: 0., width: 96, height: 80, pixel_ratio: 1., margin: 0, tiled: false }
}

fn renderer(style: &str, view: View, painter: impl CustomPainter + 'static) -> Renderer {
    let mut r = Renderer::new(style, view).unwrap();
    r.set_custom_painter(TYPE, Some(Arc::new(painter)));
    assert!(r.needs().is_empty(), "a painter needs no geometry");
    r
}

fn at(picture: &[u8], x: usize, y: usize) -> [u8; 4] {
    picture.as_chunks().0[y * 96 + x]
}

#[test]
fn lights_add_up_over_the_ground_and_stay_below_the_roof() {
    let lights = [([0., 0.], 20., [100, 0, 0]), ([0., 0.], 20., [100, 50, 0])];
    // The roof covers the right half.
    let style = style(&lights, "#000010", Some([0.5, -80., 80., 80.]), None);
    for painter in [glow::PLAIN, glow::TUNED] {
        let mut r = renderer(&style, view([0., 0.], 4.), painter);
        let picture = r.render().unwrap();
        let [red, green, blue, alpha] = at(&picture, 47, 39);
        assert!((190..=200).contains(&red) && (45..=50).contains(&green) && blue == 16 && alpha == 255);
        assert_eq!(at(&picture, 20, 39), [0, 0, 16, 255]);
        assert_eq!(at(&picture, 62, 39), [0x22, 0x44, 0x66, 255]);
        // Without the painter the layer waits for geometry again.
        r.set_custom_painter(TYPE, None);
        assert!(!r.needs().is_empty());
    }
}

#[cfg(feature = "gpu-prototype")]
#[test]
fn the_gpu_reports_a_layer_that_only_draws_on_the_cpu() {
    let style = style(&[([0., 0.], 20., [100, 0, 0])], "#000", None, None);
    let mut r = renderer(&style, view([0., 0.], 4.), glow::TUNED);
    let frame = r.gpu_frame().unwrap().to_bytes();
    let length = u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize;
    let header: J = serde_json::from_slice(&frame[4..4 + length]).unwrap();
    assert_eq!(
        header["skipped"],
        json!([{"layer":"glow","reason":"GPU prototype: a custom layer that only draws on the CPU"}])
    );
}

/// Stripes that follow the map: every pixel is a function of its own place.
struct Stripes;

fn stripe([x, y]: [f64; 2]) -> [u8; 4] {
    let byte = |v: f64| ((v * 4000.).rem_euclid(256.)) as u8;
    [byte(x), byte(y), 0, 255]
}

impl CustomPainter for Stripes {
    fn paint(&self, canvas: &mut Canvas, _: &[CustomPoints]) {
        let [left, top, _, bottom] = canvas.clip();
        let mut places = Vec::new();
        for y in top..bottom {
            canvas.mercator_row(y, &mut places);
            for (x, &place) in places.iter().enumerate().filter(|(_, p)| p[0].is_finite()) {
                let [sx, sy] = canvas.place(place).unwrap();
                let (x, y) = ((left + x) as f64 + 0.5, y as f64 + 0.5);
                assert!((sx - x).hypot(sy - y) < 0.05, "{x} {y} came back as {sx} {sy}");
            }
            for (px, &place) in canvas.row(y).iter_mut().zip(&places) {
                if place[0].is_finite() {
                    *px = stripe(place);
                }
            }
        }
    }
}

fn close(a: [u8; 4], b: [u8; 4]) -> bool {
    a.into_iter().zip(b).all(|(a, b)| a.abs_diff(b).min(a.wrapping_sub(b)).min(b.wrapping_sub(a)) <= 1)
}

#[test]
fn rows_know_their_place_on_a_turned_map() {
    let style = style(&[([0., 0.], 1., [0; 3])], "#000", None, None);
    let v = View { bearing: 30., ..view([0., 0.], 2.) };
    let picture = renderer(&style, v, Stripes).render().unwrap();
    let (sin, cos) = 30f64.to_radians().sin_cos();
    for (i, &px) in picture.as_chunks().0.iter().enumerate() {
        let [x, y] = [(i % 96) as f64 - 47.5, (i / 96) as f64 - 39.5];
        // Up on the screen is 30 degrees east of north.
        let place = [x * cos - y * sin, x * sin + y * cos].map(|v| 0.5 + v / 2048.);
        assert!(close(px, stripe(place)), "{i}: {px:?} {:?}", stripe(place));
    }
}

#[test]
fn rows_know_their_place_in_a_projected_view() {
    let axis = |name: &str, unit: &str| json!({"name":name,"abbreviation":&name[..1],"direction":name,"unit":unit});
    let crs = json!({"type":"ProjectedCRS","name":"plate carree",
        "base_crs":{"name":"sphere","datum":{"type":"GeodeticReferenceFrame","name":"s",
                "ellipsoid":{"name":"s","radius":6371000}},
            "coordinate_system":{"subtype":"ellipsoidal","axis":[axis("east", "degree"), axis("north", "degree")]}},
        "conversion":{"name":"s","method":{"name":"Sinusoidal"},"parameters":[
            {"name":"Longitude of natural origin","value":0,"unit":"degree"},
            {"name":"False easting","value":0,"unit":"metre"},{"name":"False northing","value":0,"unit":"metre"}]},
        "coordinate_system":{"subtype":"Cartesian","axis":[axis("east", "metre"), axis("north", "metre")]}});
    let [left, bottom, right, top] = [1e6, 3e6, 3.4e6, 5e6];
    let style = style(&[([0., 0.], 1., [0; 3])], "#000", None, None);
    let mut r = Renderer::new(&style, view([0., 0.], 0.)).unwrap();
    r.set_custom_painter(TYPE, Some(Arc::new(Stripes)));
    r.set_projected_view(&ProjectedView {
        projjson: crs.to_string(),
        bbox: [left, bottom, right, top],
        width: 96,
        height: 80,
        pixel_ratio: 1.,
        bearing: 0.,
        margin: 0,
        tiled: false,
    })
    .unwrap();
    assert!(r.needs().is_empty());
    let picture = r.render().unwrap();
    for (i, &px) in picture.as_chunks().0.iter().enumerate() {
        let east = left + ((i % 96) as f64 + 0.5) * (right - left) / 96.;
        let lat = (top - ((i / 96) as f64 + 0.5) * (top - bottom) / 80.) / 6371000.;
        let lng = east / 6371000. / lat.cos();
        let place = [0.5 + lng / (2. * PI), 0.5 - (PI / 4. + lat / 2.).tan().ln() / (2. * PI)];
        assert!(close(px, stripe(place)), "{i}: {px:?} {:?}", stripe(place));
    }
}

#[test]
fn a_moved_marker_paints_only_around_it() {
    struct Record(Arc<Mutex<Vec<[usize; 4]>>>);
    impl CustomPainter for Record {
        fn paint(&self, canvas: &mut Canvas, _: &[CustomPoints]) {
            self.0.lock().unwrap().push(canvas.clip());
        }
    }
    let clips = Arc::new(Mutex::new(Vec::new()));
    let style = style(&[([0., 0.], 9., [9; 3])], "#000", None, Some([0., 0.]));
    let mut r = renderer(&style, view([0., 0.], 4.), Record(clips.clone()));
    // Pictures are kept from the first edit on.
    r.render().unwrap();
    r.update_geojson("marker", &[place([0.5, 0.])], &[]).unwrap();
    r.render().unwrap();
    clips.lock().unwrap().clear();
    r.update_geojson("marker", &[place([1., 0.])], &[]).unwrap();
    assert!(r.needs().is_empty());
    r.render().unwrap();
    let clips = clips.lock().unwrap();
    assert!(!clips.is_empty() && clips.iter().all(|[l, t, r, b]| (r - l) * (b - t) < 96 * 80 / 4), "{clips:?}");
}

#[test]
fn whole_pixel_pans_draw_lights_of_new_tiles() {
    // Pictures move only if no tile is empty.
    let corners = [[-5., 5.], [5., 5.], [-5., -5.], [5., -5.]].map(|at| (at, 0., [0; 3]));
    // This light is in a tile east of the first view and reaches farther west than a circle would.
    let style = style(&[&[([0.1, 0.1], 40., [200, 90, 10])], &corners[..]].concat(), "#102030", None, None);
    let start = view([-2., 0.], 5.);
    let mut r = renderer(&style, start, glow::TUNED);
    let size = r.transform.world_size;
    for (i, x) in (0..80).step_by(5).enumerate() {
        let moved = View { center: [start.center[0] + f64::from(x) * 360. / size, 0.], ..start };
        r.set_pixel_pan(moved, start.center, [x, 0]);
        assert!(r.needs().is_empty());
        let (picture, _) = r.render_frame_ms(0, Some(i as f64 * 16.), 0.).unwrap();
        let mut fresh = renderer(&style, moved, glow::TUNED);
        fresh.set_pixel_pan(moved, start.center, [x, 0]);
        assert!(picture == fresh.render().unwrap(), "{x}");
    }
}

fn lights() -> impl Strategy<Value = Vec<Light>> {
    // Radii of zero, and below and above the size of the picture.
    let radius = prop_oneof![Just(0.), 0.1f64..3., 3f64..40., 40f64..150.];
    prop::collection::vec((prop::array::uniform2(-20f64..20.), radius, any::<[u8; 3]>()), 1..8)
}

fn views() -> impl Strategy<Value = View> {
    (prop::array::uniform2(-20f64..20.), 1f64..6., prop_oneof![Just(0.), -180f64..180.], 1f64..2.5)
        .prop_map(|(center, zoom, bearing, pixel_ratio)| View { bearing, pixel_ratio, ..view(center, zoom) })
}

proptest! {
    #![proptest_config(crate::proptests::cases(256))]

    #[test]
    fn the_tuned_painter_matches_the_plain_one(
        lights in lights(), view in views(), ground in prop::sample::select(vec!["#102030", "rgba(200,100,0,0.4)"]),
        roof in prop::option::of((-25f64..20., -25f64..20., 0.1f64..30., 0.1f64..30.)),
    ) {
        let style = style(&lights, ground, roof.map(|(w, s, dx, dy)| [w, s, w + dx, s + dy]), None);
        let plain = renderer(&style, view, glow::PLAIN).render().unwrap();
        prop_assert!(plain == renderer(&style, view, glow::TUNED).render().unwrap());
    }

    #[test]
    fn bands_match_the_whole_picture(
        lights in lights(), view in views(), rows in 1usize..50, tuned: bool,
        roof in prop::option::of((-25f64..20., -25f64..20., 0.1f64..30., 0.1f64..30.)),
    ) {
        let style = style(&lights, "#102030", roof.map(|(w, s, dx, dy)| [w, s, w + dx, s + dy]), None);
        let mut r = renderer(&style, view, if tuned { glow::TUNED } else { glow::PLAIN });
        prop_assert!(in_bands(&mut r, rows) == r.render().unwrap());
    }

    // A moved marker draws only the pixels around it again, and the lights with them. A changed light has no known reach.
    #[test]
    fn edits_match_a_fresh_picture(
        lights in lights(), view in views(),
        edits in prop::collection::vec((prop::array::uniform2(-20f64..20.), prop::option::of(1f64..40.)), 2..5),
    ) {
        let mut lights = lights;
        let mut r = renderer(&style(&lights, "#102030", None, Some([0.; 2])), view, glow::TUNED);
        r.render().unwrap();
        for (marker, light) in edits {
            r.update_geojson("marker", &[place(marker)], &[]).unwrap();
            if let Some(radius) = light {
                lights[0] = (marker, radius, [200, 90, 10]);
                r.update_geojson("lights", &[points(&lights)["features"][0].clone()], &[]).unwrap();
            }
            prop_assert!(r.needs().is_empty());
            let fresh = renderer(&style(&lights, "#102030", None, Some(marker)), view, glow::TUNED).render().unwrap();
            prop_assert!(r.render().unwrap() == fresh);
        }
    }
}
