//! Moving a line must move both the stroke and its local query hits.

use super::{
    LineBucket, LineGeom,
    strip::{KEEP_HIDDEN, TRIANGLES_ONLY},
};
use crate::{
    Renderer, View, frame_bench::FramePath, projection::test_crs, proptests::cases, reproject::ProjectedView, tile,
};
use proptest::prelude::*;
use serde_json::{Value as J, json};

const SIZE: u32 = 128;

fn line(id: usize, [x, y]: [f64; 2]) -> J {
    json!({"type":"Feature", "id":id, "properties":{}, "geometry":{
        "type":"LineString", "coordinates":[[x - 5., y], [x + 5., y]]
    }})
}

#[derive(Debug, Clone, Copy)]
struct Scene {
    bearing: f64,
    ratio: f64,
    width: f64,
    projected: bool,
}

impl Scene {
    fn open(self, moving: &J, padding: usize) -> Renderer {
        // Put the moving line after a visible feature, so its vertex range starts above zero.
        let mut features = vec![line(0, [0., 24.]), moving.clone()];
        features.extend((0..padding).map(|i| line(i + 2, [100., 0.])));
        let style = json!({
            "version":8,
            "sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":features}}},
            "layers":[{"id":"l","type":"line","source":"s","paint":{"line-width":self.width}}]
        });
        let view = View {
            center: [0., 0.],
            zoom: 0.,
            bearing: self.bearing,
            pixel_ratio: self.ratio,
            width: SIZE,
            height: SIZE,
            tiled: false,
            margin: 0,
        };
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        if self.projected {
            r.set_projected_view(&ProjectedView {
                projjson: test_crs::geographic(),
                bbox: [-45., -45., 45., 45.],
                width: view.width,
                height: view.height,
                pixel_ratio: view.pixel_ratio,
                bearing: view.bearing,
                tiled: false,
                margin: 0,
            })
            .unwrap();
        }
        r.enable_feature_queries();
        r
    }

    fn point(self, r: &Renderer, [x, y]: [f64; 2]) -> [f64; 2] {
        if let Some(warp) = r.active_warp() {
            warp.world_to_screen([tile::mercator_x(x), tile::mercator_y(y)]).map(|p| p / self.ratio)
        } else {
            r.screen_camera().unwrap().project([x, y]).unwrap()
        }
    }
}

fn packed(r: &Renderer) -> bool {
    let buckets = r.sources["s"].buckets().unwrap().borrow();
    let tile = buckets.values().next().unwrap().borrow();
    let bucket = tile.values().find_map(|b| b.downcast_ref::<LineBucket>()).unwrap();
    let geom = bucket.geom.borrow();
    let LineGeom::Raw(raw) = &*geom else { panic!("expected a thin line") };
    raw.points.is_packed()
}

fn compare(scene: Scene, moves: &[[f64; 2]]) -> Result<(), TestCaseError> {
    // Extra offscreen lines on the same z0 tile trigger coordinate packing in projected
    // views or the >256-row in-place edit path in Mercator. The fresh source needs neither.
    let padding = if scene.projected { 18 } else { 256 };
    let mut prev = [0., -10.];
    let mut edited = scene.open(&line(1, prev), padding);
    edited.render().unwrap();
    for (step, &[x, y]) in moves.iter().enumerate() {
        let next = line(1, [x, y]);
        let mut fresh = scene.open(&next, 0);
        edited.update_geojson("s", &[next], &[]).unwrap();
        let actual = edited.render().unwrap();
        let expected = fresh.render().unwrap();
        prop_assert!(actual == expected, "pixels differ at step {step}");
        if scene.projected {
            prop_assert!(packed(&edited));
            prop_assert!(!packed(&fresh));
        } else if step > 0 {
            // The first edit starts retaining pixels and tracking row ordinals.
            prop_assert_eq!(edited.probe.path.get(), FramePath::Repaint);
            let layers = edited.kept.retained().unwrap().query_layers.as_ref().unwrap();
            prop_assert!(layers[0].as_ref().unwrap().delta_base_ptr().is_some());
        }
        let a = edited.take_feature_index().unwrap();
        let b = fresh.take_feature_index().unwrap();
        for (pos, hit) in [(prev, false), ([x, y], true), ([0., 24.], true)] {
            let [u, v] = scene.point(&fresh, pos);
            let [col, row] = [u, v].map(|p| (p * scene.ratio) as usize);
            let stride = (SIZE as f64 * scene.ratio) as usize;
            let alpha = actual[(row * stride + col) * 4 + 3];
            prop_assert_eq!(alpha > 0, hit, "step {}, pixel ({}, {})", step, col, row);
            for d in [0., 2.] {
                let request = json!({"bounds":[u-d,v-d,u+d,v+d]}).to_string();
                let hits = a.query_json(&request).unwrap();
                prop_assert_eq!(hits != "[]", hit, "step {}, bounds {}", step, request);
                prop_assert_eq!(hits, b.query_json(&request).unwrap(), "step {}, bounds {}", step, request);
            }
        }
        prev = [x, y];
    }
    Ok(())
}

proptest! {
    #![proptest_config(cases(12))]
    #[test]
    fn edited_line_pixels_and_local_hits_match_fresh(
        bearing in -180.0..180.0f64,
        ratio in prop::sample::select(vec![1., 1.5, 2.]),
        width in 1.0..4.0f64,
        positions in prop::collection::vec((-12.0..12.0f64, 5.0..14.0f64), 2..5),
    ) {
        // Alternate sides to keep the old and new query boxes disjoint.
        let moves: Vec<_> = positions.into_iter().enumerate()
            .map(|(i, (x, y))| [x, if i % 2 == 0 { y } else { -y }])
            .collect();
        for projected in [false, true] {
            compare(Scene { bearing, ratio, width, projected }, &moves)?;
        }
    }
}

/// The pixels of a tilted view of `lines`, in longitude and latitude steps of `reach` degrees around the center.
fn tilted(view: &View, [pitch, roll]: [f64; 2], globe: bool, paint: &J, cap: &str, lines: &[Vec<[f64; 2]>]) -> Vec<u8> {
    // Much of the line lies outside the view, which shows about 360 / 2^zoom degrees.
    let reach = 1500. / view.zoom.exp2();
    let at = |[x, y]: [f64; 2]| {
        [view.center[0] + x * reach.min(170.), (view.center[1] + y * reach.min(80.)).clamp(-84., 84.)]
    };
    let lines: Vec<Vec<_>> = lines.iter().map(|l| l.iter().map(|&p| at(p)).collect()).collect();
    let style = json!({
        "version":8,
        "projection":{"type": if globe { "globe" } else { "mercator" }},
        "sources":{"s":{"type":"geojson","data":{
            "type":"Feature","properties":{},"geometry":{"type":"MultiLineString","coordinates":lines}
        }}},
        "layers":[{"id":"l","type":"line","source":"s","layout":{"line-cap":cap,"line-join":if cap == "butt" { "miter" } else { "round" }},"paint":paint}]
    });
    let mut r = Renderer::new(&style.to_string(), *view).unwrap();
    assert!(r.set_pitch(pitch));
    r.set_roll(roll);
    r.set_view(*view);
    r.render().unwrap()
}

proptest! {
    #![proptest_config(cases(48))]
    /// Leaving out what the picture does not show, and what a solid stroke does not need, changes no pixel.
    #[test]
    fn tilted_lines_match_the_plain_way(
        center in (prop_oneof![-180.0..180.0f64, Just(180.), Just(-179.99)], -80.0..80.0f64),
        zoom in 0.0..16.0f64,
        bearing in -180.0..180.0f64,
        tilt in (1.0..85.0f64, prop_oneof![Just(0.), -180.0..180.0f64]),
        globe in any::<bool>(),
        (width, blur, offset) in (0.3..40.0f64, prop_oneof![Just(0.), 0.0..8.0f64], prop_oneof![Just(0.), -20.0..20.0f64]),
        (gap, translate) in (prop_oneof![Just(0.), 0.0..10.0f64], prop_oneof![Just([0., 0.]), Just([90., -70.])]),
        dashed in prop::bool::weighted(0.25),
        round in any::<bool>(),
        ratio in prop::sample::select(vec![1., 2.]),
        lines in prop::collection::vec(prop::collection::vec([-1.0..1.0f64, -1.0..1.0f64], 2..6), 1..5),
    ) {
        let view = View {
            center: [center.0, center.1], zoom, bearing, pixel_ratio: ratio, width: 96, height: 80, tiled: false, margin: 0,
        };
        let mut paint = json!({
            "line-width":width, "line-blur":blur, "line-offset":offset, "line-gap-width":gap,
            "line-translate":translate, "line-color":"rgba(200, 40, 90, 0.7)"
        });
        if dashed {
            paint["line-dasharray"] = json!([2, 1]);
        }
        let cap = if round { "round" } else { "butt" };
        let draw = || tilted(&view, tilt.into(), globe, &paint, cap, &lines);
        let actual = draw();
        KEEP_HIDDEN.set(true);
        let expected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(draw));
        KEEP_HIDDEN.set(false);
        let expected = expected.unwrap();
        prop_assert!(actual == expected, "{} bytes differ", actual.iter().zip(&expected).filter(|(a, b)| a != b).count());
    }
}

#[test]
fn tilted_lines_show_in_part() {
    // A cross through the center reaches far past all sides, and behind the camera.
    let view = View {
        center: [139.7, 35.7],
        zoom: 12.,
        bearing: 20.,
        pixel_ratio: 1.,
        width: 96,
        height: 80,
        tiled: false,
        margin: 0,
    };
    let cross = [vec![[-1., 0.], [1., 0.]], vec![[0., -1.], [0., 1.]]];
    for globe in [false, true] {
        let pixels = tilted(&view, [60., 0.], globe, &json!({"line-width":6}), "butt", &cross);
        let drawn = pixels.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
        assert!((200..96 * 80 / 2).contains(&drawn), "{drawn}");
    }
}

/// A drawn level globe with `lines` in steps of half the view from its center. `plain` draws triangles.
fn globe(view: &View, paint: &J, cap: &str, plain: bool, lines: &[Vec<[f64; 2]>]) -> (Renderer, Vec<u8>) {
    let reach = 360. / 512. / view.zoom.exp2() * f64::from(view.width) / 2.;
    let at = |[x, y]: [f64; 2]| {
        [view.center[0] + x * reach, (view.center[1] + y * reach * view.center[1].to_radians().cos()).clamp(-85., 85.)]
    };
    let lines: Vec<Vec<_>> = lines.iter().map(|l| l.iter().map(|&p| at(p)).collect()).collect();
    let mut paint = paint.clone();
    if plain {
        // Only strokes that are not translated take the short way.
        paint["line-translate"] = json!([0, 1e-9]);
    }
    let style = json!({
        "version":8,
        "projection":{"type":"vertical-perspective"},
        "sources":{"s":{"type":"geojson","data":{
            "type":"Feature","properties":{},"geometry":{"type":"MultiLineString","coordinates":lines}
        }}},
        "layers":[{"id":"l","type":"line","source":"s","layout":{"line-cap":cap,"line-join":"round"},"paint":paint}]
    });
    let mut r = Renderer::new(&style.to_string(), *view).unwrap();
    let pixels = r.render().unwrap();
    (r, pixels)
}

proptest! {
    #![proptest_config(cases(64))]
    /// Strokes drawn from their centre lines look like their triangles. A flat end may take in one more pixel.
    #[test]
    fn thin_lines_of_a_globe_match_their_triangles(
        center in (-180.0..180.0f64, -80.0..80.0f64),
        zoom in 3.0..18.0f64,
        bearing in -180.0..180.0f64,
        (width, blur) in (0.3..6.0f64, prop_oneof![Just(0.), 0.0..2.0f64]),
        round in any::<bool>(),
        ratio in prop::sample::select(vec![1., 2.]),
        // Joins differ by design, as on a flat map.
        line in (prop::array::uniform2(-1.5..1.5f64), prop::array::uniform2(-1.5..1.5f64)),
    ) {
        let view = View {
            center: [center.0, center.1], zoom, bearing, pixel_ratio: ratio, width: 256, height: 192, tiled: false, margin: 0,
        };
        let paint = json!({"line-width":width, "line-blur":blur, "line-color":"#000"});
        let cap = if round { "round" } else { "butt" };
        let lines = [vec![line.0, line.1]];
        let [thin, plain] = [false, true].map(|plain| globe(&view, &paint, cap, plain, &lines).1);
        let far = thin.as_chunks::<4>().0.iter().zip(plain.as_chunks::<4>().0).filter(|(a, b)| a[3].abs_diff(b[3]) > 16);
        let ends = if round { 0 } else { 2 };
        let far = far.count();
        prop_assert!(far <= ends, "{far} pixels differ");
    }
}

#[test]
fn a_globe_draws_thin_lines_without_triangles() {
    let raw = |zoom: f64, width: f64, plain: bool| {
        let view = View {
            center: [139.7, 35.7],
            zoom,
            bearing: 20.,
            pixel_ratio: 1.,
            width: 256,
            height: 192,
            tiled: false,
            margin: 0,
        };
        let (r, pixels) = globe(&view, &json!({"line-width":width}), "butt", plain, &[vec![[-0.5, 0.], [0.5, 0.2]]]);
        assert!(pixels.iter().any(|&v| v > 0));
        let buckets = r.sources["s"].buckets().unwrap().borrow();
        buckets
            .values()
            .flat_map(|tile| {
                let raw = |b: &std::rc::Rc<dyn std::any::Any>| {
                    b.downcast_ref::<LineBucket>()
                        .map(|b| matches!(&*b.geom.borrow(), LineGeom::Raw(raw) if !raw.lines.is_empty()))
                };
                tile.borrow().values().filter_map(raw).collect::<Vec<_>>()
            })
            .any(|raw| raw)
    };
    assert!(raw(10., 2., false));
    assert!(!raw(10., 2., true));
    assert!(!raw(10., 20., false));
    // The globe bends too much here.
    assert!(!raw(2., 2., false));
}

/// Draw with `draw` as it is, and from triangles alone.
fn with_triangles(draw: impl Fn() -> Vec<u8>) -> [Vec<u8>; 2] {
    let actual = draw();
    TRIANGLES_ONLY.set(true);
    let expected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(&draw));
    TRIANGLES_ONLY.set(false);
    [actual, expected.unwrap()]
}

/// How many pixels differ by more than `limit` in alpha.
fn differing([a, b]: &[Vec<u8>; 2], limit: u8) -> usize {
    a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0).filter(|(a, b)| a[3].abs_diff(b[3]) > limit).count()
}

proptest! {
    #![proptest_config(cases(96))]
    /// Strokes on the ground under a tilted camera look like their triangles. A flat end may take in one more pixel.
    #[test]
    fn thin_tilted_lines_match_their_triangles(
        center in (-170.0..170.0f64, -75.0..75.0f64),
        zoom in 4.0..18.0f64,
        bearing in -180.0..180.0f64,
        tilt in (1.0..85.0f64, prop_oneof![Just(0.), -180.0..180.0f64]),
        (width, blur) in (0.3..8.0f64, prop_oneof![Just(0.), 0.0..2.0f64]),
        translate in prop_oneof![Just([0., 0.]), Just([9., -7.])],
        round in any::<bool>(),
        ratio in prop::sample::select(vec![1., 2.]),
        // Joins differ by design, as on a flat map.
        line in (prop::array::uniform2(-0.2..0.2f64), prop::array::uniform2(-0.2..0.2f64)),
    ) {
        let view = View {
            center: [center.0, center.1], zoom, bearing, pixel_ratio: ratio, width: 256, height: 192, tiled: false, margin: 0,
        };
        let paint = json!({"line-width":width, "line-blur":blur, "line-translate":translate, "line-color":"#000"});
        let cap = if round { "round" } else { "butt" };
        let lines = [vec![line.0, line.1]];
        let both = with_triangles(|| tilted(&view, [tilt.0, tilt.1], false, &paint, cap, &lines));
        let [near, far] = [16, 48].map(|limit| differing(&both, limit));
        prop_assert!(near <= 4 && far <= if round { 0 } else { 2 }, "{near} and {far} pixels differ");
    }
}

#[test]
fn a_tilted_map_draws_thin_lines_without_triangles() {
    let view = View {
        center: [139.7, 35.7],
        zoom: 12.3,
        bearing: 20.,
        pixel_ratio: 1.,
        width: 256,
        height: 192,
        tiled: false,
        margin: 0,
    };
    // Turns of many sizes, and a part far from the camera.
    let lines = [
        vec![[-0.1, 0.05], [-0.05, 0.], [0., 0.03], [0.01, -0.02], [0.012, 0.02], [0.1, 0.01]],
        vec![[-0.1, 0.15], [0., 0.2], [0.1, 0.15]],
    ];
    for cap in ["round", "butt"] {
        let draw = |width: f64| {
            let paint = json!({"line-width":width, "line-color":"rgba(0, 0, 0, 0.5)"});
            with_triangles(|| tilted(&view, [60., 0.], false, &paint, cap, &lines))
        };
        let both = draw(3.);
        let drawn = both[1].as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
        assert!(both[0] != both[1], "{cap}: drawn from triangles");
        let far = differing(&both, 24);
        assert!(far * 50 < drawn, "{cap}: {far} of {drawn} pixels differ");
        let wide = draw(20.);
        assert!(wide[0] == wide[1], "{cap}: a wide stroke changed");
    }
}
