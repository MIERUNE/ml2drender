//! Pixels kept from earlier frames may only save work. Drive two renderers through the same edits, camera moves,
//! deliveries and clock. One of them drops everything it kept before each draw. Their output must not differ.

use super::{cases, delivery::glyphs};
use crate::{CompiledStyle, FrameOutput, Renderer, Resource, View, encode_png, frame_bench::FramePath, tile};
use proptest::{prelude::*, sample::select, test_runner::TestCaseError};
use serde_json::{Value as J, json};

const COLORS: [&str; 4] = ["#f00", "#00f8", "#0a0", "#0000"];
const LAYERS: [&str; 8] = ["bg", "tiles", "fill", "line", "dots", "marker", "icon", "label"];

#[derive(Debug, Clone)]
struct Scene {
    /// Which of `LAYERS` exist.
    layers: [bool; 8],
    /// Draw the symbols between the other layers instead of on top.
    symbols_below: bool,
    transition: u32,
    symbol_fade: f64,
    queries: bool,
    pixel_ratio: f64,
    /// Hold back the resources until a `Deliver`.
    cold: bool,
    /// Allow layer and data edits, including edits that interrupt a pixel pan.
    edits: bool,
    /// Where the camera starts. Four tiles meet at 0, and 4.2 puts a side of the viewport there.
    center: [f64; 2],
}

#[derive(Debug, Clone)]
enum Op {
    /// Move from the start of the gesture by whole output pixels.
    Pan(i32, i32),
    /// End a gesture at its exact center.
    Settle,
    /// Rest at the exact center, this far from the snapped one. The next pan stays on the same pixel grid.
    Rest(f64),
    Move(f64, f64),
    Zoom(f64),
    Bearing(f64),
    /// The pitch and the roll. Steep ones show the sky and the fog.
    Tilt(f64, f64),
    Resize(u32),
    /// Color and visibility read this state.
    Global(usize, bool),
    Color(usize, usize),
    Opacity(usize, f64),
    Width(f64),
    Marker(f64, f64),
    Hover(usize, bool),
    /// Replace the whole style, with this color in the fill.
    Style(usize),
    Deliver(prop::sample::Index),
    DeliverAll,
    /// Replace the tiles in view while they are drawn. Version 0 is missing.
    Refresh(u8),
    /// Add or replace the runtime image that the icon prefers.
    Image(u8),
}

impl Op {
    fn edits(&self) -> bool {
        use Op::*;
        matches!(self, Color(..) | Opacity(..) | Width(_) | Marker(..) | Hover(..) | Style(_))
    }
}

/// The operations before a draw, the time since the previous one, and whether it is static.
type Step = (Vec<Op>, f64, bool);

fn scene() -> impl Strategy<Value = Scene> {
    (
        prop::array::uniform8(prop::bool::weighted(0.65)),
        prop::bool::weighted(0.15),
        select(vec![0, 300]),
        select(vec![0.0, 300.0]),
        any::<bool>(),
        select(vec![1.0, 1.5, 2.0]),
        prop::bool::weighted(0.3),
        any::<bool>(),
        (select(vec![0.0, 4.2, -4.2]), select(vec![0.0, 3.1, -3.1])),
    )
        .prop_map(|(layers, symbols_below, transition, symbol_fade, queries, pixel_ratio, cold, edits, center)| {
            Scene {
                layers,
                symbols_below,
                transition,
                symbol_fade,
                queries,
                pixel_ratio,
                cold,
                edits,
                center: center.into(),
            }
        })
}

fn op() -> impl Strategy<Value = Op> {
    let color = 0..COLORS.len();
    prop_oneof![
        8 => (-9i32..=9, -9i32..=9).prop_map(|(x, y)| Op::Pan(x, y)),
        1 => Just(Op::Settle),
        1 => (-2.0f64..2.0, -2.0f64..2.0).prop_map(|(x, y)| Op::Move(x, y)),
        1 => select(vec![-0.5, 0.5, 1.0]).prop_map(Op::Zoom),
        1 => select(vec![0.0, 30.0]).prop_map(Op::Bearing),
        1 => select(vec![(0.0, 0.0), (0.0, 0.0), (0.0, 20.0), (50.0, 0.0), (72.0, 0.0), (80.0, -30.0)])
            .prop_map(|(pitch, roll)| Op::Tilt(pitch, roll)),
        1 => select(vec![72, 96]).prop_map(Op::Resize),
        3 => (color.clone(), prop::bool::weighted(0.8)).prop_map(|(c, show)| Op::Global(c, show)),
        3 => (0..6usize, color.clone()).prop_map(|(layer, c)| Op::Color(layer, c)),
        1 => (0..6usize, select(vec![0.0, 0.4, 1.0])).prop_map(|(layer, o)| Op::Opacity(layer, o)),
        1 => (1.0f64..7.0).prop_map(Op::Width),
        3 => (-4.0f64..4.0, -3.0f64..3.0).prop_map(|(x, y)| Op::Marker(x, y)),
        2 => (0..3usize, any::<bool>()).prop_map(|(id, on)| Op::Hover(id, on)),
        1 => color.prop_map(Op::Style),
        3 => any::<prop::sample::Index>().prop_map(Op::Deliver),
        2 => Just(Op::DeliverAll),
        2 => (0..4u8).prop_map(Op::Refresh),
        1 => any::<u8>().prop_map(Op::Image),
    ]
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let ops = prop_oneof![2 => Just(Vec::new()), 3 => prop::collection::vec(op(), 1..3)];
    let step = (ops, select(vec![0.0, 16.0, 60.0, 150.0, 400.0]), prop::bool::weighted(0.05));
    prop::collection::vec(step, 2..24)
}

/// Drags that rest and go on, with the changes a host makes meanwhile.
fn drags() -> impl Strategy<Value = Vec<Step>> {
    let op = prop_oneof![
        6 => (-9i32..=9, -9i32..=9).prop_map(|(x, y)| Op::Pan(x, y)),
        4 => select(vec![0.0, 0.3, 3.0, 20.0, 150.0]).prop_map(Op::Rest),
        1 => Just(Op::DeliverAll),
        2 => op(),
    ];
    let step = (prop::collection::vec(op, 1..2), select(vec![0.0, 16.0, 400.0]), Just(false));
    prop::collection::vec(step, 4..24)
}

fn marker(x: f64, y: f64) -> J {
    json!({"type": "Feature", "id": 0, "properties": {}, "geometry": {"type": "Point", "coordinates": [x, y]}})
}

fn style(scene: &Scene, color: Option<usize>) -> String {
    let fill = color.map_or(json!(["global-state", "c"]), |c| json!(COLORS[c]));
    let feature = |id: usize, geometry: J| json!({"type": "Feature", "id": id, "properties": {"k": id, "name": "AB"}, "geometry": geometry});
    let shapes = [
        feature(0, json!({"type": "Polygon", "coordinates": [[[-3, -2], [1, -2.5], [0.5, 1.5], [-2.5, 2], [-3, -2]]]})),
        feature(1, json!({"type": "LineString", "coordinates": [[-4, 2], [0, -1], [3.5, 2.5]]})),
        feature(2, json!({"type": "Polygon", "coordinates": [[[1.5, 0], [3, 0], [3, 1], [1.5, 1], [1.5, 0]]]})),
    ];
    let points: Vec<J> = (0..3)
        .map(|i| feature(i, json!({"type": "Point", "coordinates": [i as f64 * 1.3 - 1.7, i as f64 * 0.9 - 1.0]})))
        .collect();
    let source =
        |features: &[J]| json!({"type": "geojson", "data": {"type": "FeatureCollection", "features": features}});
    let visibility = json!(["case", ["global-state", "show"], "visible", "none"]);
    let all = [
        json!({"id": "bg", "type": "background", "paint": {"background-color": "#eef"}}),
        json!({"id": "tiles", "type": "circle", "source": "tiles", "source-layer": "p", "paint": {"circle-color": "#909", "circle-radius": 4}}),
        json!({"id": "fill", "type": "fill", "source": "shapes", "filter": ["==", ["geometry-type"], "Polygon"],
            "paint": {"fill-color": fill, "fill-opacity": 0.7}}),
        json!({"id": "line", "type": "line", "source": "shapes", "layout": {"visibility": visibility},
            "paint": {"line-color": ["global-state", "c"], "line-width": 2.5}}),
        json!({"id": "dots", "type": "circle", "source": "points", "paint": {"circle-radius": 5,
            "circle-color": ["case", ["boolean", ["feature-state", "on"], false], "#fff", "#333"]}}),
        json!({"id": "marker", "type": "circle", "source": "marker", "paint": {"circle-radius": 4, "circle-color": "#f80"}}),
        json!({"id": "icon", "type": "symbol", "source": "points", "layout": {"icon-image": ["coalesce", ["image", "r"], ["image", "i"]]}}),
        json!({"id": "label", "type": "symbol", "source": "points",
            "layout": {"text-field": ["get", "name"], "text-font": ["f"], "text-size": 14, "text-offset": [0, 1]}}),
    ];
    let mut layers: Vec<J> = all.into_iter().zip(scene.layers).filter_map(|(layer, on)| on.then_some(layer)).collect();
    if scene.symbols_below {
        layers.sort_by_key(|l| l["type"] != "background" && l["type"] != "symbol");
    }
    json!({
        "version": 8, "sprite": "/sprite", "glyphs": "/glyphs/{fontstack}/{range}",
        "transition": {"duration": scene.transition, "delay": 0},
        "sky": {"sky-color": ["global-state", "c"], "fog-ground-blend": 0.1, "fog-color": "#fff"},
        "state": {"c": {"default": "#0a0"}, "show": {"default": true}},
        "sources": {
            "tiles": {"type": "vector", "tiles": ["/tiles/{z}/{x}/{y}"], "maxzoom": 5},
            "shapes": source(&shapes), "points": source(&points), "marker": source(&[marker(2.0, -1.5)])
        },
        "layers": layers
    })
    .to_string()
}

fn response(url: &str, version: u8) -> Option<Vec<u8>> {
    match url {
        "/sprite.json" => Some(br#"{"i":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#.to_vec()),
        "/sprite.png" => Some(encode_png(&[90, 0, 90, 255].repeat(64), 8, 8).unwrap()),
        _ if url.starts_with("/sprite") => None,
        _ if url.starts_with("/glyphs") => Some(glyphs()),
        _ if version == 0 => None,
        _ => {
            let hash = url.bytes().fold(version, |h, b| h.wrapping_mul(31).wrapping_add(b));
            let at = |n: u8| i32::from(hash.rotate_left(n.into())) * 16;
            Some(crate::vector_tests::points("p", &[[at(0), at(3)], [at(5), at(1)], [at(2), at(6)], [4090, at(4)]]))
        }
    }
}

/// How often each kind of kept pixels was available to a draw.
#[derive(Debug, Default)]
struct Reuse {
    repaints: usize,
    pans: usize,
    pan_backgrounds: usize,
    /// Backgrounds that a drag took over from the previous one.
    resumed_drags: usize,
    fade_backgrounds: usize,
}

/// The view of a gesture: where it began, and the offset in output pixels.
struct Camera {
    view: View,
    offset: [i32; 2],
}

impl Camera {
    fn logical(&self) -> View {
        let size = 512.0 * self.view.zoom.exp2() * self.view.pixel_ratio;
        let [x, y] = self.view.center;
        let [dx, dy] = self.offset.map(f64::from);
        View { center: [x + dx * 360.0 / size, tile::mercator_lat(tile::mercator_y(y) + dy / size)], ..self.view }
    }

    fn jump(&mut self, pair: &mut [Renderer; 2], change: impl FnOnce(&mut View)) {
        self.view = self.logical();
        self.offset = [0, 0];
        change(&mut self.view);
        pair.iter_mut().for_each(|r| r.set_view(self.view));
    }
}

/// Except in pixel pans, the distance to a stroke depends slightly on the edges of the redrawn area.
/// Each overlapping stroke may then round a premultiplied byte differently. The straight output
/// magnifies that where it is translucent. Everything else must match exactly.
fn close(scene: &Scene, a: &[u8], b: &[u8]) -> bool {
    let premultiplied = |px: &[u8], c: usize| (u32::from(px[c]) * u32::from(px[3]) + 127) / 255;
    let lines = scene.layers[3];
    a == b
        || lines && a[3].abs_diff(b[3]) <= 2 && (0..3).all(|c| premultiplied(a, c).abs_diff(premultiplied(b, c)) <= 2)
}

/// Both renderers must ask for their resources, since each accepts only what it asked for.
fn needs(pair: &mut [Renderer; 2]) -> Vec<Resource> {
    let [needs, expected] = pair.each_mut().map(|r| r.needs());
    assert_eq!(
        needs.iter().map(|n| &n.url).collect::<Vec<_>>(),
        expected.iter().map(|n| &n.url).collect::<Vec<_>>(),
        "needed resources"
    );
    needs
}

fn run(scene: &Scene, steps: &[Step], reuse: &mut Reuse) -> Result<(), TestCaseError> {
    let view = View {
        center: scene.center,
        zoom: 3.0,
        bearing: 0.0,
        width: 96,
        height: 72,
        pixel_ratio: scene.pixel_ratio,
        margin: 0,
        tiled: false,
    };
    let mut camera = Camera { view, offset: [0, 0] };
    let mut pair = [(); 2].map(|()| Renderer::new(&style(scene, None), view).unwrap());
    if scene.queries {
        pair.iter_mut().for_each(Renderer::enable_feature_queries);
    }
    let mut now = 0.0;
    let mut previous: Option<(Vec<u8>, usize)> = None;
    let deliver = |pair: &mut [Renderer; 2], url: &str| {
        let bytes = response(url, 1);
        pair.iter_mut().for_each(|r| r.provide(url, bytes.as_deref()));
    };
    let deliver_all = |pair: &mut [Renderer; 2]| {
        while let needs = needs(pair)
            && !needs.is_empty()
        {
            needs.iter().for_each(|need| deliver(pair, &need.url));
        }
    };
    if !scene.cold {
        deliver_all(&mut pair);
    }
    for (i, (ops, elapsed, fixed)) in steps.iter().enumerate() {
        let rested = pair[0].transform.pan.is_none();
        for op in ops.iter().filter(|op| scene.edits || !op.edits()) {
            let paint = |layer: usize, suffix: &str| {
                let kind = ["background", "circle", "fill", "line", "circle", "circle"][layer];
                (LAYERS[layer], format!("{kind}-{suffix}"))
            };
            let mut edit = |(layer, property): (&str, String), value: J| {
                if scene.layers[LAYERS.iter().position(|l| *l == layer).unwrap()] {
                    pair.iter_mut()
                        .for_each(|r| r.set_paint_property(layer, property.as_str(), value.clone()).unwrap());
                }
            };
            match *op {
                Op::Pan(dx, dy) => {
                    camera.offset = [camera.offset[0] + dx, camera.offset[1] + dy];
                    let (view, origin) = (camera.logical(), camera.view.center);
                    pair.iter_mut().for_each(|r| r.set_pixel_pan(view, origin, camera.offset));
                }
                Op::Rest(by) => {
                    let mut view = camera.logical();
                    view.center[0] += by * 360.0 / (512.0 * view.zoom.exp2() * view.pixel_ratio);
                    pair.iter_mut().for_each(|r| r.set_view(view));
                }
                Op::Settle => camera.jump(&mut pair, |_| ()),
                Op::Move(x, y) => camera.jump(&mut pair, |v| v.center = [v.center[0] + x, v.center[1] + y]),
                Op::Zoom(by) => camera.jump(&mut pair, |v| v.zoom = (v.zoom + by).clamp(2.0, 5.0)),
                Op::Bearing(bearing) => camera.jump(&mut pair, |v| v.bearing = bearing),
                Op::Tilt(pitch, roll) => {
                    camera.jump(&mut pair, |_| ());
                    pair.iter_mut().for_each(|r| assert!(r.set_pitch(pitch) && r.set_roll(roll)));
                }
                Op::Resize(width) => camera.jump(&mut pair, |v| v.width = width),
                Op::Global(c, show) => {
                    let state = json!({"c": COLORS[c], "show": show}).to_string();
                    pair.iter_mut().for_each(|r| r.set_global_state_json(Some(&state)).unwrap());
                }
                Op::Color(layer, c) => edit(paint(layer, "color"), json!(COLORS[c])),
                Op::Opacity(layer, opacity) => edit(paint(layer, "opacity"), json!(opacity)),
                Op::Width(width) => edit(("line", "line-width".into()), json!(width)),
                Op::Marker(x, y) => {
                    pair.iter_mut().for_each(|r| r.update_geojson("marker", &[marker(x, y)], &[]).unwrap());
                }
                Op::Hover(id, on) => {
                    let states = json!([{"source": "points", "id": id, "state": {"on": on}}]).to_string();
                    pair.iter_mut().for_each(|r| r.set_feature_states_json(Some(&states)).unwrap());
                }
                Op::Style(c) => {
                    let compiled = CompiledStyle::compile(&style(scene, Some(c))).unwrap();
                    pair.iter_mut().for_each(|r| r.set_compiled_style(&compiled));
                }
                Op::Deliver(pick) => {
                    let needs = needs(&mut pair);
                    if !needs.is_empty() {
                        deliver(&mut pair, &pick.get(&needs).url);
                    }
                }
                Op::DeliverAll => deliver_all(&mut pair),
                Op::Refresh(version) => {
                    pair.iter_mut().for_each(Renderer::expire);
                    let [stale, _] = pair.each_mut().map(|r| r.stale());
                    for Resource { url, .. } in stale {
                        let bytes = response(&url, version);
                        pair.iter_mut().for_each(|r| r.provide(&url, bytes.as_deref()));
                    }
                }
                Op::Image(red) => {
                    let png = encode_png(&[red, 90, 0, 255].repeat(100), 10, 10).unwrap();
                    pair.iter_mut().for_each(|r| {
                        // Fails the first time.
                        let _ = r.remove_image("r");
                        r.add_image("r", &png, 1.0, false).unwrap();
                    });
                }
            }
        }
        now += elapsed;
        // A static draw needs every resource.
        let fixed = *fixed && needs(&mut pair).is_empty();
        let [kept, cleared] = &mut pair;
        cleared.invalidate_frame();
        let draw = |r: &mut Renderer| {
            if fixed {
                (r.render_output(0).unwrap(), false)
            } else {
                r.render_frame_ms_output(0, Some(now), scene.symbol_fade).unwrap()
            }
        };
        let ((output, pending), (expected, expected_pending)) = (draw(kept), draw(cleared));
        let path = kept.probe.path.get();
        reuse.pan_backgrounds += usize::from(matches!(path, FramePath::Pan));
        reuse.resumed_drags += usize::from(rested && kept.transform.pan.is_some() && matches!(path, FramePath::Pan));
        reuse.fade_backgrounds += usize::from(matches!(path, FramePath::Fade));
        let (pixels, expected) = (output.as_bytes(), expected.as_bytes());
        if !pixels.chunks(4).zip(expected.chunks(4)).all(|(a, b)| close(scene, a, b)) {
            let width = camera.view.width as f64 * camera.view.pixel_ratio;
            let differ: Vec<_> = (pixels.chunks(4).zip(expected.chunks(4)).enumerate())
                .filter(|(_, (a, b))| !close(scene, a, b))
                .map(|(p, colors)| ([p % width.round() as usize, p / width.round() as usize], colors))
                .collect();
            let (count, first) = (differ.len(), &differ[..differ.len().min(4)]);
            return Err(TestCaseError::fail(format!(
                "draw {i}: {count} pixels depend on earlier frames, such as {first:?}"
            )));
        }
        prop_assert_eq!(pending, expected_pending, "draw {}: animation flag", i);
        if scene.queries {
            let query = format!(r#"{{"bounds":[0,0,{},{}]}}"#, camera.view.width, camera.view.height);
            let [hits, expected] = pair.each_mut().map(|r| r.take_feature_index().unwrap().query_json(&query).unwrap());
            prop_assert_eq!(hits, expected, "draw {}: queries", i);
        }
        // A host may patch its copy of the previous output instead of copying this one.
        let width = (camera.view.width as f64 * camera.view.pixel_ratio).round() as usize;
        if let FrameOutput::Retained(_, Some(update)) = &output {
            let (old, old_width) = previous.as_ref().expect("an update follows an output");
            prop_assert!(old.len() == pixels.len() && *old_width == width, "draw {}: update across sizes", i);
            let [dx, dy] = update.shift;
            reuse.repaints += 1;
            reuse.pans += usize::from([dx, dy] != [0, 0]);
            let (w, h) = (width as isize, (pixels.len() / 4 / width) as isize);
            for (p, pixel) in pixels.chunks(4).enumerate() {
                let (x, y) = ((p % width) as isize, (p / width) as isize);
                let inside =
                    |r: &[usize; 4]| (r[0]..r[2]).contains(&(x as usize)) && (r[1]..r[3]).contains(&(y as usize));
                if update.rects.iter().any(inside) {
                    continue;
                }
                let (sx, sy) = (x - dx, y - dy);
                prop_assert!((0..w).contains(&sx) && (0..h).contains(&sy), "draw {}: exposed pixel not reported", i);
                let source = (sy * w + sx) as usize * 4;
                prop_assert!(&old[source..source + 4] == pixel, "draw {}: change at {:?} not reported", i, [x, y]);
            }
        }
        previous = Some((pixels.to_vec(), width));
    }
    Ok(())
}

proptest! {
    #![proptest_config(cases(256))]

    #[test]
    fn kept_pixels_never_change_the_output(scene in scene(), steps in steps()) {
        run(&scene, &steps, &mut Reuse::default())?;
    }

    #[test]
    fn a_resting_drag_never_changes_the_output(scene in scene(), steps in drags()) {
        run(&scene, &steps, &mut Reuse::default())?;
    }
}

/// The property above means nothing if its sequences never keep pixels.
#[test]
fn random_sequences_reach_every_kind_of_reuse() {
    use proptest::{strategy::ValueTree, test_runner::TestRunner};
    let mut runner = TestRunner::deterministic();
    let mut reuse = Reuse::default();
    for _ in 0..64 {
        let (scene, steps) = (scene(), steps()).new_tree(&mut runner).unwrap().current();
        run(&scene, &steps, &mut reuse).unwrap();
    }
    for _ in 0..64 {
        let (scene, steps) = (scene(), drags()).new_tree(&mut runner).unwrap().current();
        run(&scene, &steps, &mut reuse).unwrap();
    }
    let Reuse { repaints, pans, pan_backgrounds, resumed_drags, fade_backgrounds } = reuse;
    eprintln!("{reuse:?}");
    assert!(repaints > 0 && pans > 0 && pan_backgrounds > 0 && resumed_drags > 0 && fade_backgrounds > 0, "{reuse:?}");
}

#[test]
fn returning_to_a_zoom_during_a_label_fade_matches_a_full_draw() {
    let scene = Scene {
        layers: [false, false, false, false, false, false, false, true],
        symbols_below: false,
        transition: 0,
        symbol_fade: 300.,
        queries: false,
        pixel_ratio: 2.,
        cold: false,
        edits: true,
        center: [-4.2, 0.],
    };
    let steps = [
        (vec![], 0., false),
        (vec![Op::Marker(0., 0.)], 0., false),
        (vec![Op::Zoom(-0.5)], 0., false),
        (vec![], 400., false),
        (vec![Op::Zoom(-0.5)], 0., false),
        (vec![], 0., false),
        (vec![Op::Zoom(1.)], 0., false),
    ];
    let mut reuse = Reuse::default();
    run(&scene, &steps, &mut reuse).unwrap();
    assert!(reuse.repaints > 0);
}
