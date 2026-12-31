//! Hits built after the draw must equal those built with it, whatever changes in between.
use super::*;
use serde_json::json;

/// All hits in draw order, then those at a grid of points.
fn hits(index: &FeatureIndex) -> Vec<String> {
    let points = (0..16).flat_map(|x| (0..13).map(move |y| [x * 16, y * 16, x * 16, y * 16]));
    std::iter::once([0, 0, 512, 512])
        .chain(points)
        .map(|bounds| index.query_json(&json!({"bounds": bounds}).to_string()).unwrap())
        .collect()
}

fn style() -> serde_json::Value {
    let square = |id: u32, x: f64, y: f64| {
        json!({"type":"Feature","id":id,"properties":{"n":id},"geometry":{"type":"Polygon","coordinates":
            [[[x,y],[x+20.,y],[x+20.,y+20.],[x,y+20.],[x,y]]]}})
    };
    json!({
        "version": 8, "sprite": "/sheet", "state": {"width": {"default": 2}},
        "sources": {
            "g": {"type": "geojson", "data": {"type": "FeatureCollection", "features": [
                square(1, -30., -10.), square(2, 5., 5.),
                {"type":"Feature","id":3,"properties":{"n":3},"geometry":
                    {"type":"LineString","coordinates":[[-60,-30],[60,30]]}},
                {"type":"Feature","id":4,"properties":{"n":4},"geometry":{"type":"Point","coordinates":[10,-20]}}
            ]}},
            "v": {"type": "vector", "tiles": ["/{z}/{x}/{y}"], "maxzoom": 2}
        },
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "white"}},
            {"id": "tiles", "type": "circle", "source": "v", "source-layer": "pts", "paint": {"circle-radius": 30}},
            {"id": "sheet", "type": "fill", "source": "g", "paint": {"fill-pattern": "dot"}},
            {"id": "image", "type": "fill", "source": "g", "paint": {"fill-pattern": "pin"}},
            {"id": "label", "type": "symbol", "source": "g", "layout": {"icon-image": "pin"}},
            {"id": "line", "type": "line", "source": "g", "paint": {"line-width": ["global-state", "width"]}},
            {"id": "point", "type": "circle", "source": "g", "filter": ["==", ["geometry-type"], "Point"], "paint":
                {"circle-radius": ["case", ["boolean", ["feature-state", "big"], false], 40, 5]}}
        ]
    })
}

fn view(x: f64) -> View {
    View { center: [x, 0.], width: 256, height: 200, tiled: false, ..View::tile(1, 0, 0, 512) }
}

fn provide_sheet(r: &mut Renderer, at: &str) {
    r.provide(&format!("/sheet{at}.json"), Some(br#"{"dot":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
    r.provide(&format!("/sheet{at}.png"), Some(&encode_png(&[90; 256], 8, 8).unwrap()));
}

fn provide_tiles(r: &mut Renderer) {
    let point = mvt::Feature {
        id: None,
        ty: mvt::GeomType::Point,
        properties: Default::default(),
        geometry: mvt::Geometry::from_paths(vec![vec![[300, 300]], vec![[3800, 3800]]]),
    };
    let tile = mvt::encode(&[mvt::Layer { name: "pts".into(), extent: 4096, features: vec![point] }]);
    for url in r.needs().into_iter().map(|n| n.url).filter(|u| !u.contains("sheet")).collect::<Vec<_>>() {
        r.provide(&url, Some(&tile));
    }
}

fn add_pin(r: &mut Renderer) {
    r.add_image_rgba("pin", &[200; 256], [8, 8], "{}").unwrap();
}

fn set_big(r: &mut Renderer, big: bool) {
    let state = json!([{"source": "g", "id": 4, "state": {"big": big}}]);
    r.set_feature_states_json(Some(&state.to_string())).unwrap();
}

fn make(defer: bool) -> Renderer {
    let mut r = Renderer::new(&style().to_string(), view(0.)).unwrap();
    r.enable_feature_queries();
    if defer {
        r.defer_feature_hits();
    }
    r
}

fn draw(r: &mut Renderer) -> (Vec<u8>, Box<FeatureIndex>) {
    let (pixels, _) = r.render_frame(0, None).unwrap();
    (pixels, r.take_feature_index().unwrap())
}

fn query(r: &mut Renderer, index: &mut FeatureIndex) -> Vec<String> {
    if index.awaits_hits() {
        r.settle_hits();
    }
    index.complete();
    hits(index)
}

type Change = (&'static str, bool, fn(&mut Renderer));

/// What can change between a draw and a query of it, and whether that changes the hits of the
/// next draw.
fn changes() -> Vec<Change> {
    fn edit(r: &mut Renderer, edits: serde_json::Value) {
        r.apply_layer_edits_json(&json!({"baseRevision": 0, "revision": 1, "edits": edits}).to_string()).unwrap();
    }
    fn projected() -> reproject::ProjectedView {
        reproject::ProjectedView {
            projjson: test_crs::geographic(),
            bbox: [-40., -30., 40., 30.],
            bearing: 0.,
            width: 256,
            height: 192,
            pixel_ratio: 1.,
            margin: 0,
            tiled: false,
        }
    }
    vec![
        ("nothing", false, |_| {}),
        ("pan", true, |r| r.set_view(view(50.))),
        ("zoom", true, |r| r.set_view(View { zoom: 2.5, ..view(20.) })),
        ("resize", true, |r| r.set_view(View { width: 90, height: 60, ..view(20.) })),
        ("density", true, |r| r.set_view(View { pixel_ratio: 2., ..view(20.) })),
        ("projection", true, |r| r.set_projected_view(&projected()).unwrap()),
        ("style", true, |r| {
            let mut next = style();
            next["layers"].as_array_mut().unwrap().truncate(4);
            r.set_style(&next.to_string()).unwrap();
        }),
        ("globe style", true, |r| {
            let mut next = style();
            next["projection"] = json!({"type": "globe"});
            r.set_style(&next.to_string()).unwrap();
        }),
        ("filter", true, |r| r.set_filter("line", json!(["==", ["id"], 3])).unwrap()),
        ("zoom range", true, |r| r.set_layer_zoom_range("line", Some(9.), None).unwrap()),
        ("source", true, |r| {
            edit(
                r,
                json!([
                    {"type": "remove-layer", "id": "tiles"}, {"type": "remove-source", "id": "v"}
                ]),
            )
        }),
        ("features", true, |r| r.update_geojson("g", &[], &[json!(2)]).unwrap()),
        ("feature state", true, |r| set_big(r, true)),
        ("cleared state", false, Renderer::clear_feature_states),
        ("global state", true, |r| r.set_global_state_json(Some(r#"{"width":60}"#)).unwrap()),
        ("new image", true, add_pin),
        ("removed image", true, |r| {
            let _ = r.remove_image("pin");
        }),
        ("replaced images", true, |r| {
            r.sync_images_json(0, "[]", &[]).unwrap();
        }),
        ("late sprite", true, |r| provide_sheet(r, "")),
        ("late tiles", true, provide_tiles),
        ("glyph-free redraw", false, |r| r.set_collision_debug(true)),
        ("no buckets", false, |r| r.set_keep_buckets(false)),
    ]
}

#[test]
fn hits_built_late_match_the_draw_whatever_changed() {
    for (name, affects, change) in changes() {
        for ready in [false, true] {
            let mut pair = [make(false), make(true)];
            let mut shown = Vec::new();
            for r in &mut pair {
                if ready {
                    provide_sheet(r, "");
                    add_pin(r);
                    provide_tiles(r);
                }
                draw(r);
                r.set_view(view(20.));
                if ready {
                    provide_tiles(r);
                }
                shown.push(draw(r));
            }
            let (deferred, eager) = (shown.pop().unwrap(), shown.pop().unwrap());
            assert!(deferred.1.awaits_hits() && !eager.1.awaits_hits());
            assert_eq!(deferred.0, eager.0, "{name}");
            let expected = hits(&eager.1);
            if ready && matches!(name, "new image" | "late sprite" | "late tiles") {
                continue;
            }
            // The host shows this frame until it has drawn the next one.
            let mut index = deferred.1;
            pair.iter_mut().for_each(change);
            let [eager, r] = &mut pair;
            // Draw first on one path, query first on the other.
            if ready {
                assert_eq!(query(r, &mut index), expected, "{name}");
            }
            let (pixels, mut next) = draw(r);
            let (expected_pixels, expected_next) = draw(eager);
            assert_eq!(query(r, &mut index), expected, "{name}, ready={ready}");
            assert_eq!(pixels, expected_pixels, "{name}, ready={ready}");
            let expected_next = hits(&expected_next);
            assert_eq!(query(r, &mut next), expected_next, "{name}, ready={ready}");
            if ready || matches!(name, "new image" | "late sprite" | "late tiles") {
                assert_eq!(expected != expected_next, affects, "{name}, ready={ready}");
            }
        }
    }
}

/// Partial redraws patch the hits of the last frame, also when nothing has queried them.
#[test]
fn edits_after_a_pan_patch_hits_built_late() {
    for (queried, all_layers) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut pair = [make(false), make(true)];
        for r in &mut pair {
            if !all_layers {
                let mut next = style();
                next["layers"].as_array_mut().unwrap().retain(|l| l["type"] == "line" || l["type"] == "circle");
                r.set_style(&next.to_string()).unwrap();
            }
            provide_sheet(r, "");
            add_pin(r);
            provide_tiles(r);
        }
        for step in 0..20_u32 {
            let [eager, r] = &mut pair;
            for r in [&mut *eager, &mut *r] {
                match step % 5 {
                    1 => {}
                    // 3 pixels per step. Without patterns and labels this shifts the last frame.
                    0 => r.set_view(view(f64::from(step) * 3. * 360. / 1024.)),
                    2 => set_big(r, step % 2 == 1),
                    3 => {
                        let x = f64::from(step) * 3.;
                        let moved = json!({"type":"Feature","id":4,"properties":{"n":step},
                            "geometry":{"type":"Point","coordinates":[x, 5.]}});
                        r.update_geojson("g", &[moved], &[]).unwrap();
                    }
                    _ => r.set_filter("line", json!(["!=", ["id"], step % 3])).unwrap(),
                }
                provide_tiles(r);
            }
            let (pixels, expected) = draw(eager);
            let (actual, mut index) = draw(r);
            assert!(actual == pixels, "pixels at {step}");
            if step % 5 == 0 && step > 5 {
                assert_eq!(r.probe.path.get() == FramePath::Repaint, !all_layers);
            }
            assert_eq!(index.awaits_hits(), step % 5 == 0, "step {step}");
            if queried || step % 5 != 0 {
                assert_eq!(query(r, &mut index), hits(&expected), "step {step}");
            }
        }
    }
}

#[test]
fn only_frames_still_in_use_keep_their_inputs() {
    let mut r = make(true);
    let mut held = Vec::new();
    for i in 0..5 {
        r.set_view(view(f64::from(i)));
        held.push(draw(&mut r).1);
        assert_eq!(r.hit_inputs.len(), i as usize + 1);
    }
    held.drain(..4);
    r.set_view(view(9.));
    let last = draw(&mut r).1;
    assert_eq!(r.hit_inputs.len(), 2);
    r.settle_hits();
    assert!(r.hit_inputs.is_empty() && !last.awaits_hits() && !held[0].awaits_hits());
    // An index can outlive its settled renderer.
    drop(r);
    let mut last = last;
    last.complete();
    assert!(hits(&last)[0].contains("line"));
}
