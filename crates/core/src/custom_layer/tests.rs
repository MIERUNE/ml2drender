use super::*;
use crate::View;
use crate::render::raster;
use crate::reproject::ProjectedView;
use proptest::prelude::*;
use serde_json::json;

#[path = "../../../../examples/custom-layer/wind-barbs.rs"]
mod barbs;

const TYPE: &str = "com.example:wind-barbs";

fn wind(points: &[([f64; 2], f64, f64)]) -> J {
    json!({"type":"FeatureCollection","features": points.iter().enumerate().map(|(i, (at, from, knots))| json!({
        "type":"Feature","id":i,"properties":{"from":from,"knots":knots},"geometry":{"type":"Point","coordinates":at}
    })).collect::<Vec<_>>()})
}

fn style(data: J, paint: J) -> String {
    json!({
        "version":8, "sources":{"wind":{"type":"geojson","data":data}},
        PROPERTY:{TYPE:{"paint":[
            {"name":"com.example:from","type":"number","default":0},
            {"name":"com.example:knots","type":"number","default":0},
            {"name":"com.example:width","type":"number","default":1.5},
            {"name":"com.example:color","type":"color","default":"#000"},
        ]}},
        "layers":[
            {"id":"land","type":"background","paint":{"background-color":"#fff"}},
            {"id":"barbs","type":TYPE,"source":"wind","paint":paint},
        ],
    })
    .to_string()
}

fn paint() -> J {
    json!({"com.example:from":["get","from"],"com.example:knots":["get","knots"]})
}

/// Draws after answering what is asked for. Returns the picture and the number of answers.
fn draw(r: &mut Renderer) -> (Vec<u8>, usize) {
    let mut built = 0;
    loop {
        let needs = r.needs();
        if needs.is_empty() {
            return (r.render().unwrap(), built);
        }
        for need in needs {
            let input = r.custom_layer_input(&need.url).expect("only custom layers ask");
            r.provide(&need.url, Some(&barbs::build(&input)));
            built += 1;
        }
    }
}

/// The picture drawn a few rows at a time.
pub(super) fn in_bands(r: &mut Renderer, rows: usize) -> Vec<u8> {
    let mut all = Vec::new();
    let drawn = r.render_bands(0, rows, &mut |px| {
        all.extend_from_slice(px.as_flattened());
        true
    });
    assert!(drawn.unwrap());
    all
}

fn view(center: [f64; 2], zoom: f64) -> View {
    View { center, zoom, bearing: 0., width: 128, height: 128, pixel_ratio: 1., margin: 0, tiled: false }
}

fn dark(picture: &[u8], w: usize, [x0, y0, x1, y1]: [usize; 4]) -> usize {
    (y0..y1).flat_map(|y| (x0..x1).map(move |x| 4 * (y * w + x))).filter(|&i| picture[i] < 128).count()
}

#[test]
fn draws_toward_the_wind_and_turns_with_the_map() {
    let style = style(wind(&[([0.1, 0.1], 0., 50.)]), paint());
    let at = view([0.1, 0.1], 5.);
    let mut r = Renderer::new(&style, at).unwrap();
    let (north, built) = draw(&mut r);
    assert!(built > 0);
    // The staff goes up from the middle and the pennant to its right.
    assert!(dark(&north, 128, [60, 36, 80, 64]) > 40);
    assert_eq!(dark(&north, 128, [0, 66, 128, 128]), 0);
    // With east up, north is on the left.
    r.set_view(View { bearing: 90., ..at });
    let (turned, built) = draw(&mut r);
    assert_eq!(built, 0, "a turn needs no new geometry");
    assert!(dark(&turned, 128, [36, 46, 64, 68]) > 40);
    assert_eq!(dark(&turned, 128, [66, 0, 128, 128]), 0);
}

#[test]
fn follows_north_in_a_projected_view() {
    // Sinusoidal: meridians away from the middle lean.
    let crs = json!({"type":"ProjectedCRS","name":"sinusoidal",
        "base_crs":{"name":"sphere","datum":{"type":"GeodeticReferenceFrame","name":"s","ellipsoid":{"name":"s","radius":6371000}},
            "coordinate_system":{"subtype":"ellipsoidal","axis":[
                {"name":"Longitude","abbreviation":"lon","direction":"east","unit":"degree"},
                {"name":"Latitude","abbreviation":"lat","direction":"north","unit":"degree"}]}},
        "conversion":{"name":"s","method":{"name":"Sinusoidal"},"parameters":[
            {"name":"Longitude of natural origin","value":0,"unit":"degree"},
            {"name":"False easting","value":0,"unit":"metre"},{"name":"False northing","value":0,"unit":"metre"}]},
        "coordinate_system":{"subtype":"Cartesian","axis":[
            {"name":"Easting","abbreviation":"E","direction":"east","unit":"metre"},
            {"name":"Northing","abbreviation":"N","direction":"north","unit":"metre"}]}});
    let (lng, lat) = (100f64, 45f64);
    let center = [6371000. * lng.to_radians() * lat.to_radians().cos(), 6371000. * lat.to_radians()];
    let mut r = Renderer::new(&style(wind(&[([lng, lat], 0., 50.)]), paint()), view([0., 0.], 0.)).unwrap();
    r.set_projected_view(&ProjectedView {
        projjson: crs.to_string(),
        bbox: [center[0] - 1e6, center[1] - 1e6, center[0] + 1e6, center[1] + 1e6],
        width: 128,
        height: 128,
        pixel_ratio: 1.,
        bearing: 0.,
        margin: 0,
        tiled: false,
    })
    .unwrap();
    let (picture, _) = draw(&mut r);
    // North leans to the left here.
    assert!(dark(&picture, 128, [30, 40, 62, 64]) > 20);
    assert_eq!(dark(&picture, 128, [0, 68, 128, 128]), 0);
}

#[test]
fn asks_again_only_for_changed_values() {
    let data = wind(&[([0.1, 0.1], 0., 50.)]);
    let at = view([0.1, 0.1], 5.);
    let mut r = Renderer::new(&style(data.clone(), paint()), at).unwrap();
    let (before, _) = draw(&mut r);
    assert_eq!(draw(&mut r), (before.clone(), 0));
    r.set_view(View { zoom: 5.4, ..at });
    assert_eq!(draw(&mut r).1, 0, "the values do not depend on the zoom");
    r.set_view(at);
    r.update_geojson(
        "wind",
        &[json!({"type":"Feature","id":0,"properties":{"from":180,"knots":50},
        "geometry":{"type":"Point","coordinates":[0.1,0.1]}})],
        &[],
    )
    .unwrap();
    let (edited, built) = draw(&mut r);
    assert!(built > 0 && edited != before);
    let mut fresh = Renderer::new(&style(wind(&[([0.1, 0.1], 180., 50.)]), paint()), at).unwrap();
    assert_eq!(draw(&mut fresh).0, edited);
}

#[test]
fn reports_a_missing_implementation_and_bad_geometry() {
    let style = style(wind(&[([0.1, 0.1], 0., 50.)]), paint());
    for (answer, message) in [
        (None, "no implementation"),
        (Some(vec![1, 0, 0, 0, 9, 0, 0, 0]), "length"),
        (Some(vec![7, 0, 0, 0, 0, 0, 0, 0]), "version"),
    ] {
        let mut r = Renderer::new(&style, view([0.1, 0.1], 5.)).unwrap();
        for need in r.needs() {
            r.provide(&need.url, answer.as_deref());
        }
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap().iter().all(|&v| v == 255), "the other layers are drawn");
        let failures = r.take_failures();
        assert!(!failures.is_empty() && failures.iter().all(|f| f.message.contains(message)), "{failures:?}");
    }
}

#[test]
fn rejects_wrong_declarations() {
    let data = || wind(&[]);
    for (paint, message) in [
        (json!({"com.example:knot":1}), "unknown paint property"),
        (json!({"com.example:knots":["get"]}), "com.example:knots"),
        (json!({"com.example:color":"blurple"}), "com.example:color"),
    ] {
        let error = Renderer::new(&style(data(), paint), view([0., 0.], 1.)).err().unwrap().to_string();
        assert!(error.contains(message), "{error}");
    }
}

/// Coverage of a polygon by its definition, one pixel at a time.
fn reference(q: [[f64; 2]; 4], color: Rgba, size: usize) -> Vec<[u8; 4]> {
    let center = |k: usize| q.iter().map(|p| p[k]).sum::<f64>() / 4.;
    let center = [center(0), center(1)];
    let mut px = vec![[255; 4]; size * size];
    for (i, px) in px.iter_mut().enumerate() {
        let p = [(i % size) as f64 + 0.5, (i / size) as f64 + 0.5];
        let d: [f64; 4] = std::array::from_fn(|i| {
            let (a, b) = (q[i], q[(i + 1) % 4]);
            let cross = |p: [f64; 2]| (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
            let length = (b[0] - a[0]).hypot(b[1] - a[1]);
            if length < 1e-9 { 1. } else { (cross(p) / length * cross(center).signum() + 0.5).clamp(0., 1.) }
        });
        let coverage = (d[0] + d[2] - 1.).max(0.) * (d[1] + d[3] - 1.).max(0.);
        // Sharp corners are cut one pixel outside the corners.
        let inside = (0..2).all(|k| {
            let v = q.map(|c| c[k]);
            let (low, high) =
                (v.into_iter().fold(f64::INFINITY, f64::min), v.into_iter().fold(f64::NEG_INFINITY, f64::max));
            p[k] > low - 1. && p[k] < high + 1.
        });
        if coverage > 0. && inside {
            *px = raster::blend_pixel(*px, color.map(|v| v * coverage as f32));
        }
    }
    px
}

proptest! {
    #![proptest_config(crate::proptests::cases(256))]

    #[test]
    fn rows_match_single_pixels(
        at in prop::array::uniform2(-4f64..36.), size in prop::array::uniform2(0.1f64..30.), angle in 0f64..7.,
        triangle: bool, flip: bool, alpha in 0.1f32..1.,
    ) {
        let (sin, cos) = angle.sin_cos();
        let [w, h] = size;
        let mut q = [[0., 0.], [w, 0.], if triangle { [0., h] } else { [w, h] }, [0., h]]
            .map(|[x, y]: [f64; 2]| [at[0] + x * cos - y * sin, at[1] + x * sin + y * cos]);
        if flip {
            q.reverse();
        }
        let color = [0.2 * alpha, 0.1 * alpha, 0., alpha];
        let mut target = Target::cleared(32, 32, [255; 4]);
        draw_convex(&mut target, q, color);
        let expected = reference(q, color, 32);
        for (i, (a, b)) in target.px.iter().zip(&expected).enumerate() {
            let worst = (0..4).map(|k| a[k].abs_diff(b[k])).max().unwrap();
            prop_assert!(worst <= 1, "pixel {} {}: {a:?} {b:?}", i % 32, i / 32);
        }
    }

    #[test]
    fn a_reused_renderer_matches_a_fresh_one(
        points in prop::collection::vec((prop::array::uniform2(-20f64..20.), 0f64..360., 0f64..120.), 1..6),
        centers in prop::collection::vec((prop::array::uniform2(-20f64..20.), 2f64..6., -180f64..180.), 1..4),
        rows in 1usize..50,
    ) {
        let style = style(wind(&points), paint());
        let mut reused = Renderer::new(&style, view([0., 0.], 1.)).unwrap();
        for (center, zoom, bearing) in centers {
            let at = View { bearing, ..view(center, zoom) };
            reused.set_view(at);
            let mut fresh = Renderer::new(&style, at).unwrap();
            let picture = draw(&mut fresh).0;
            prop_assert!(draw(&mut reused).0 == picture);
            prop_assert!(in_bands(&mut fresh, rows) == picture);
        }
    }

    #[test]
    fn any_answer_is_read_or_refused(bytes in prop::collection::vec(any::<u8>(), 0..200), count in 0u32..5) {
        let mut framed = [VERSION.to_le_bytes(), count.to_le_bytes()].concat();
        framed.extend(bytes);
        let _ = read_shapes(&framed);
    }
}
