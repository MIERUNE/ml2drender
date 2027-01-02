//! Tiles of a projected CRS, whose vertices stay while the camera moves.
use super::*;
use crate::proptests::cases;
use crate::render::EXTENT;
use crate::reproject::ProjectedView;
use crate::tile::RenderTile;
use ml2d_projection::test_crs::{GRS80, WGS84, projected};
use proptest::prelude::*;

struct Random(u64);

impl Random {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1_u64 << 53) as f64
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() * n as f64) as usize
    }
}

/// The plane rectangular CRS of the parcels, and one that is not conformal.
fn crs(conformal: bool) -> String {
    let middle = view().center;
    let origin = [("Latitude of natural origin", middle[1] + 0.3), ("Longitude of natural origin", middle[0] + 0.4)];
    if conformal {
        projected("Transverse Mercator", GRS80, &[origin[0], origin[1], ("Scale factor at natural origin", 0.9999)])
    } else {
        projected("Lambert Azimuthal Equal Area", WGS84, &[origin[0], ("Longitude of natural origin", middle[0] - 40.)])
    }
}

/// `unit` is the units of the CRS for each pixel.
fn camera(crs: &str, [dx, dy]: [f64; 2], unit: f64, bearing: f64) -> ProjectedView {
    let [x, y] = ml2d_projection::Projection::parse(crs).unwrap().forward(view().center[0], view().center[1]);
    let half = 256. * unit;
    ProjectedView {
        projjson: crs.to_owned(),
        bbox: [x + dx - half, y + dy - half, x + dx + half, y + dy + half],
        width: 512,
        height: 512,
        pixel_ratio: 1.,
        margin: 0,
        bearing,
        tiled: false,
    }
}

fn styles() -> Vec<J> {
    let state = json!(["case", ["boolean", ["feature-state", "on"], false], "#0f0", "rgba(255,0,0,0.5)"]);
    vec![
        json!({"id":"areas","type":"fill","source":"s","paint":{"fill-color":state}}),
        json!({"id":"edges","type":"line","source":"s","paint":{"line-width":3,"line-color":"#00f"}}),
        json!({"id":"dashes","type":"line","source":"s","paint":{"line-width":2,"line-dasharray":[3, 2]}}),
    ]
}

/// Like `==`, but how far a dash is along its line can have another last bit.
fn assert_same(actual: &Gpu, expected: &Gpu, what: &str) {
    for key in ["covers", "skipped", "groups"] {
        assert_eq!(actual.header[key], expected.header[key], "{what}");
    }
    let (draws, others) = (&actual.header["draws"], &expected.header["draws"]);
    let (shown, wanted) = (actual.scene(), expected.scene());
    assert_eq!(shown.len(), wanted.len(), "{what}");
    for (i, (a, b)) in shown.iter().zip(&wanted).enumerate() {
        assert_eq!(draws[i]["globe"], others[i]["globe"], "{what}");
        assert!((&a.0, &a.1, a.2.len()) == (&b.0, &b.1, b.2.len()), "{what}: draw {i}");
        let dashed = draws[i]["kind"] == "dash";
        for ((corners, shades), (wanted, wanted_shades)) in a.2.iter().zip(&b.2) {
            assert!(shades == wanted_shades, "{what}: colors of draw {i}");
            for (v, w) in corners.iter().zip(wanted) {
                let same = (0..v.len()).all(|k| {
                    let [a, b] = [v[k], w[k]].map(f32::from_bits);
                    v[k] == w[k] || dashed && k == 3 && (a - b).abs() < 1e-3
                });
                assert!(same, "{what}: {} of draw {i}: {v:?} {w:?}", draws[i]["kind"]);
            }
        }
    }
}

fn random_changes(seed: u64, conformal: bool) {
    let crs = crs(conformal);
    let mut random = Random(seed * 7919);
    let (mut features, mut layers, mut states) = (parcels(), styles(), json!([]));
    // What the camera does not leave on the GPU, and a layer without tiles of its own shape.
    layers.extend([
        json!({"id":"moved","type":"fill","source":"s","filter":["==", ["get", "kind"], 1],
            "paint":{"fill-color":"rgba(0,0,255,0.3)","fill-translate":[9, 4]}}),
        json!({"id":"dots","type":"circle","source":"s","paint":{"circle-radius":["+", 3, ["get", "kind"]]}}),
    ]);
    let mut at = camera(&crs, [0., 0.], 20., 0.);
    let mut r = renderer(&features, &layers, view());
    r.enable_feature_queries();
    // Every other seed asks for the hits of a frame only after the next change.
    let later = seed.is_multiple_of(2);
    if later {
        r.defer_feature_hits();
    }
    let mut asked: Option<(Box<FeatureIndex>, Vec<Vec<J>>)> = None;
    r.set_projected_view(&at).unwrap();
    let mut gpu = Gpu::default();
    let mut awaited = 0;
    for step in 0..40 {
        let what = random.below(9);
        match what {
            0 | 1 => {
                let i = random.below(features.len());
                let id = features[i]["id"].as_u64().unwrap() as usize;
                features[i] = regular(id, place(id % 400), 0.001 + random.next() * 0.005, 3 + random.below(6));
                r.update_geojson("s", &[features[i].clone()], &[]).unwrap();
            }
            // Some go, and others come behind the rest.
            7 | 8 => {
                let gone: Vec<J> =
                    (0..random.below(4)).map(|_| features.remove(random.below(features.len()))["id"].clone()).collect();
                let new: Vec<J> = (0..random.below(4))
                    .map(|k| regular(1000 + step * 4 + k, place(random.below(400)), 0.004, 3 + k))
                    .collect();
                r.update_geojson("s", &new, &gone).unwrap();
                features.extend(new);
            }
            2 => {
                let on: Vec<J> = (0..random.below(5))
                    .map(|_| json!({"source":"s","id":random.below(400),"state":{"on":true}}))
                    .collect();
                states = json!(on);
                r.set_feature_states_json(Some(&states.to_string())).unwrap();
            }
            3 => {
                let (layer, name, value) = [
                    (1, "line-width", json!(1 + random.below(5))),
                    (2, "line-width", json!(["+", 1, ["get", "kind"]])),
                    (2, "line-dasharray", json!([1 + random.below(4), 2])),
                    (2, "line-offset", json!(random.below(4))),
                ][random.below(4)]
                .clone();
                layers[layer]["paint"][name] = value.clone();
                let edit = json!([{"type":"paint","id":layers[layer]["id"],"property":name,"value":value}]);
                r.apply_layer_edits_json(&edit.to_string()).unwrap();
            }
            _ => {
                let unit = if what == 4 { 10. + random.next() * 20. } else { (at.bbox[2] - at.bbox[0]) / 512. };
                let turn = if what == 5 { random.next() * 360. } else { at.bearing };
                let d = [0, 1].map(|_| (random.next() - 0.5) * 2000.);
                at = camera(&crs, d, unit, turn);
                r.set_projected_view(&at).unwrap();
            }
        }
        gpu.apply(&r.gpu_frame().unwrap());
        let mut fresh = renderer(&features, &layers, view());
        fresh.enable_feature_queries();
        fresh.set_feature_states_json(Some(&states.to_string())).unwrap();
        fresh.set_projected_view(&at).unwrap();
        let mut expected = Gpu::default();
        expected.apply(&fresh.gpu_frame().unwrap());
        assert_same(&gpu, &expected, &format!("seed {seed}, step {step}, change {what}"));
        let index = fresh.take_feature_index().unwrap();
        let wanted = hits(&mut fresh, index);
        assert!(wanted.iter().any(|hit| !hit.is_empty()), "something to hit");
        let index = r.take_feature_index().unwrap();
        // A frame without a change for the hits keeps those that it has.
        assert!(!index.awaits_hits() || later);
        awaited += usize::from(index.awaits_hits());
        let (index, wanted) = match asked.take() {
            Some(before) => {
                asked = Some((index, wanted));
                before
            }
            None if later => {
                asked = Some((index, wanted));
                continue;
            }
            None => (index, wanted),
        };
        assert!(hits(&mut r, index) == wanted, "hits of step {step} of seed {seed}");
    }
    assert!(!later || awaited > 20, "{awaited}");
}

#[test]
fn changes_in_a_projected_view_equal_a_new_renderer() {
    std::thread::scope(|scope| {
        (1..=4).for_each(|seed| _ = scope.spawn(move || random_changes(seed, true)));
        (5..=6).for_each(|seed| _ = scope.spawn(move || random_changes(seed, false)));
    });
}

#[test]
fn a_camera_that_moves_sends_no_vertices() {
    for conformal in [true, false] {
        let crs = crs(conformal);
        let mut r = renderer(&parcels(), &styles(), view());
        let mut gpu = Gpu::default();
        let mut sent = Vec::new();
        for (d, unit, bearing) in [(0., 6., 0.), (61.3, 6., 0.), (-95.7, 6., 0.), (0., 6., 11.), (0., 6.1, 11.)] {
            r.set_projected_view(&camera(&crs, [d, -d], unit, bearing)).unwrap();
            gpu.apply(&r.gpu_frame().unwrap());
            let kinds: BTreeMap<_, _> = (gpu.header["draws"].as_array().unwrap().iter())
                .map(|d| (d["mesh"].as_u64(), d["kind"].as_str().unwrap().to_owned()))
                .collect();
            let mut kinds: Vec<_> = (gpu.header["writes"].as_array().unwrap().iter())
                .filter(|write| write["buffer"] == "vertex")
                .map(|write| kinds[&write["mesh"].as_u64()].clone())
                .collect();
            kinds.sort_unstable();
            kinds.dedup();
            sent.push(kinds);
        }
        // Distances along dashes depend on the scale, and only a conformal projection turns a line as a whole.
        let moved: &[&str] = if conformal { &[] } else { &["dash", "line"] };
        let scaled: &[&str] = if conformal { &["dash"] } else { moved };
        assert_eq!(sent[1..], [moved, moved, moved, scaled], "{conformal}");
    }
}

/// `bend` of the shader, in its precision: where a point is, and where one a pixel to its right is from there.
fn bend(g: &[f32], p: [f64; 2]) -> [[f32; 2]; 2] {
    let [u, v] = p.map(|p| (p as f32 - g[12]) / g[13]);
    let of = |i: usize| {
        let [c, cu, cv, cuu, cvv, cuv] = [0, 2, 4, 6, 8, 10].map(|k| g[k + i]);
        let at = c + u * (cu + u * cuu + v * cuv) + v * (cv + v * cvv);
        (at, cu + 2. * u * cuu + v * cuv, cv + 2. * v * cvv + u * cuv)
    };
    let [x, y] = [of(0), of(1)];
    let [a, b] = [x.1 + y.2, y.1 - x.2];
    [[x.0, y.0], [a / a.hypot(b), b / a.hypot(b)]]
}

/// How far in pixels the shader is from the projection: a point of a tile, and the edge of a stroke 10 pixels from it.
/// The second is only for lines that the shader places. The third is for a point of a building, and the fourth how far
/// a part of a box is outside its bounds. `None` if all vertices are output pixels. `up` takes parents of the tiles,
/// as above the last zoom of a source.
fn distance(
    (which, from, unit, bearing, _): (usize, [f64; 2], f64, f64, u32),
    up: u8,
    at: &[[f64; 2]],
) -> Option<[f64; 4]> {
    let (projjson, middle, scale) = outlines::crs(which);
    let half = 128. * unit * scale;
    let [x, y] = [0, 1].map(|i| middle[i] + from[i] * half);
    let mut r = renderer(&[], &[], view());
    let bbox = [x - half, y - half, x + half, y + half];
    let view =
        ProjectedView { projjson, bbox, width: 256, height: 256, pixel_ratio: 1., margin: 0, bearing, tiled: false };
    r.set_projected_view(&view).ok()?;
    let transform = r.transform.reprojected(Rc::clone(r.active_warp().unwrap()));
    if !transform.warp().unwrap().shows_plain_tiles() {
        return None;
    }
    let ctx = r.ctx_for(&transform);
    let z = r.transform.covering_zoom(512., false);
    let tiles: std::collections::BTreeSet<RenderTile> = (r.transform.covering_tiles(z).into_iter())
        .filter(|t| (0..1 << z).contains(&t.1))
        .map(|(x, y, wrap)| {
            let id = crate::tile::TileId { z: z as u8, x: x as u32, y: y as u32 };
            RenderTile { overscaled_z: z as u8, wrap, canonical: id.parent_at((z as u8).saturating_sub(up)) }
        })
        .collect();
    let camera = super::camera::Camera::new(&transform, 0., None, false);
    let focal = camera.drape().parameters[2];
    let mut worst = None;
    for tile in &tiles {
        let Some(bend_of) = ctx.bend(tile, false) else { continue };
        let strokes = ctx.bend(tile, true).is_some();
        let numbers = bend_of.numbers();
        let exact = |p: [f64; 2]| transform.world_to_screen(ctx.tile_to_world(tile)(p));
        let tilt = camera.bent(tile, &bend_of);
        // Where a point of a building is in the picture, up to four fifths of the way to the camera.
        let shown = |[x, y, w]: [f64; 3]| [x, y].map(|v| v * focal / w + 128.);
        let raised = |[x, y]: [f64; 2], h: f64| {
            let [u, v] = ctx.tile_to_world(tile)([x, y]);
            camera.eye([u, v, h]).map(shown)
        };
        for pair in at.as_chunks::<2>().0 {
            let [p, q] = pair.map(|p| p.map(|v| v * EXTENT));
            let [low, high] = [pair[0][0], pair[1][1]].map(|v| v * 0.8 * focal / camera.meter());
            let corner = |pick: fn(f64, f64) -> f64| [pick(p[0], q[0]), pick(p[1], q[1]), pick(low, high)];
            let bounds = tilt.bounds([corner(f64::min), corner(f64::max)].map(|c| c.map(|v| v as f32)));
            for (i, j) in (0..=4).flat_map(|i| (0..=4).map(move |j| (i, j))) {
                let [a, b] = [i, j].map(|i| f64::from(i) / 4.);
                let at = [p[0] + (q[0] - p[0]) * a, p[1] + (q[1] - p[1]) * b];
                for h in [low, high] {
                    let Some(to) = raised(at, h).filter(|to| to.iter().all(|v| (-64. ..320.).contains(v))) else {
                        continue;
                    };
                    let [x, y] = shown(tilt.transform([at[0], at[1], h]));
                    let out = (bounds[0] - to[0]).max(bounds[1] - to[1]).max(to[0] - bounds[2]).max(to[1] - bounds[3]);
                    let [d, e, f, g] = worst.unwrap_or([0_f64; 4]);
                    worst = Some([d, e, f.max((x - to[0]).hypot(y - to[1])), g.max(out)]);
                }
            }
        }
        for p in at.iter().map(|p| p.map(|v| (v * 1.25 - 0.125) * EXTENT)) {
            let to = exact(p);
            // Far from the picture, nothing shows.
            if to.iter().any(|v| !(-64. ..320.).contains(v)) {
                continue;
            }
            let [point, right] = bend(&numbers, p).map(|v| v.map(f64::from));
            // Parallels and meridians can turn a little differently. The direction is between both.
            let [[ax, ay], [bx, by]] = [[4., 0.], [0., 4.]].map(|d: [f64; 2]| {
                let [a, b] = [-1., 1.].map(|s| exact([p[0] + s * d[0], p[1] + s * d[1]]));
                [b[0] - a[0], b[1] - a[1]]
            });
            let [a, b] = [ax + by, ay - bx];
            let turned = [a, b].map(|v| v / a.hypot(b));
            let apart = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
            let [d, e, f, g] = worst.unwrap_or([0_f64; 4]);
            let stroke = if strokes { 10. * apart(right, turned) } else { 0. };
            worst = Some([d.max(apart(point, to)), e.max(stroke), f, g]);
        }
    }
    worst
}

proptest! {
    #![proptest_config(cases(96))]

    #[test]
    fn the_shader_puts_vertices_where_the_projection_does(
        view in outlines::views(), up in 0..6u8, at in prop::collection::vec([0.0..1.0f64, 0.0..1.0], 64),
    ) {
        if let Some([point, stroke, raised, outside]) = distance(view, up, &at) {
            // Rust accepts a tile within 0.005.
            prop_assert!(point < 0.01 && stroke < 0.01, "{point} {stroke}");
            // The camera enlarges a distance at these heights up to five times.
            prop_assert!(raised < 0.05 && outside < 0.05, "{raised} {outside}");
        }
    }
}

#[test]
fn the_shader_places_some_tiles_of_every_projection() {
    let found =
        |which: usize, unit: f64| distance((which, [0.3, -0.2], unit, 20., 0), 0, &[[0.5; 2], [0.3, 0.8]]).is_some();
    let count = |unit: f64| (0..5).filter(|&which| found(which, unit)).count();
    assert_eq!(count(1.), 5);
    assert_eq!(count(1e4), 0);
}

#[test]
fn hits_asked_later_equal_those_of_the_frame_in_every_projected_view() {
    let layers = [
        json!({"id":"areas","type":"fill","source":"s","paint":{"fill-color":"#f00"}}),
        json!({"id":"moved","type":"fill","source":"s","filter":["==", ["get", "kind"], 1],
            "paint":{"fill-color":"#00f","fill-translate":[9, 4]}}),
        json!({"id":"edges","type":"line","source":"s","paint":{"line-width":3}}),
        json!({"id":"dots","type":"circle","source":"s","paint":{"circle-radius":4}}),
    ];
    let mut found = [0; 4];
    for (conformal, unit, pitch) in [(true, 20., 0.), (true, 20., 40.), (false, 20., 40.), (true, 400., 0.)] {
        let crs = crs(conformal);
        let [mut eager, mut later] = [(); 2].map(|()| {
            let mut r = renderer(&parcels(), &layers, view());
            r.enable_feature_queries();
            r
        });
        later.defer_feature_hits();
        let mut held = Vec::new();
        for d in [0., 300., 600.] {
            let [wanted, index] = [&mut eager, &mut later].map(|r| {
                r.set_projected_view(&camera(&crs, [d, -d], unit, 15.)).unwrap();
                r.gpu_frame_at_pitch(pitch).unwrap();
                r.take_feature_index().unwrap()
            });
            assert!(index.awaits_hits() && !wanted.awaits_hits());
            held.push((index, hits(&mut eager, wanted)));
        }
        for (index, wanted) in held {
            for (found, layer) in found.iter_mut().zip(&layers) {
                *found += wanted.iter().flatten().filter(|hit| hit["layer"] == layer["id"]).count();
            }
            assert!(hits(&mut later, index) == wanted, "{conformal} {unit} {pitch}");
        }
    }
    assert!(found.iter().all(|n| *n > 0), "{found:?}");
}

fn buildings() -> Vec<J> {
    (0..80).map(|i| regular(i * 5, place(i * 5), 0.002 + (i % 7) as f64 * 0.0004, 3 + i % 6)).collect()
}

fn building_layer(translate: f64) -> J {
    json!({"id":"towers","type":"fill-extrusion","source":"s",
        "layout":{"fill-extrusion-roof-shape":["match", ["get", "kind"], 0, "flat", 1, "gabled", "dome"]},
        "paint":{"fill-extrusion-height":["+", 300, ["*", 200, ["get", "kind"]]],"fill-extrusion-color":"#a86",
        "fill-extrusion-opacity":["case", ["boolean", ["feature-state", "on"], false], 0.5, 1],
        "fill-extrusion-translate":[translate, 0]}})
}

/// The draws of buildings without the numbers of their meshes, and their vertices.
fn surfaces(gpu: &Gpu) -> Vec<(J, Vec<u8>)> {
    let draws = gpu.header["draws"].as_array().unwrap().iter().filter(|d| d["kind"] == "extrusion");
    let mut all: Vec<_> = draws
        .map(|draw| {
            let (mut draw, mesh) = (draw.clone(), draw["mesh"].as_u64().unwrap());
            draw.as_object_mut().unwrap().remove("mesh");
            let used = draw["pieces"][0][1].as_u64().unwrap() as usize * 16;
            (draw, gpu.meshes[&mesh].values().next().unwrap()[..used].to_vec())
        })
        .collect();
    all.sort_by_key(|(draw, _)| draw.to_string());
    all
}

/// Buildings that the shader places hide and are hit where those are that the CPU projects.
#[test]
fn buildings_in_units_of_their_tile_are_where_the_crs_has_them() {
    for conformal in [true, false] {
        let crs = crs(conformal);
        // A move that no picture shows leaves the projection to the CPU.
        let [mut held, mut placed] = [0., 1e-9].map(|d| {
            let mut r = renderer(&buildings(), &[building_layer(d)], view());
            r.enable_feature_queries();
            r
        });
        let mut pictures = [(); 2].map(|()| Gpu::default());
        for (d, unit, bearing) in [(0., 20., 0.), (400., 14., 0.), (-700., 25., 73.), (0., 30., 200.)] {
            let [first, second] = &mut pictures;
            let [a, b] = [(&mut held, first), (&mut placed, second)].map(|(r, gpu)| {
                r.set_projected_view(&camera(&crs, [d, -d], unit, bearing)).unwrap();
                gpu.apply(&r.gpu_frame().unwrap());
                let index = r.take_feature_index().unwrap();
                (surfaces(gpu), hits(r, index))
            });
            let bent = |drawn: &[(J, Vec<u8>)]| drawn.iter().filter(|(d, _)| d["bend"].is_array()).count();
            assert_eq!([bent(&a.0), bent(&b.0)], [a.0.len(), 0], "{conformal} {d} {unit} {bearing}");
            assert!(a.1.iter().filter(|hits| !hits.is_empty()).count() > 20, "something to hit");
            let other = a.1.iter().zip(&b.1).filter(|(a, b)| a != b).count();
            assert_eq!(other, 0, "{conformal} {d} {unit} {bearing}");
        }
    }
}

#[test]
fn projected_buildings_stay_and_equal_those_of_a_new_renderer() {
    for conformal in [true, false] {
        let crs = crs(conformal);
        let (mut features, mut random) = (buildings(), Random(77));
        let mut r = renderer(&features, &[building_layer(0.)], view());
        r.enable_feature_queries();
        let mut gpu = Gpu::default();
        let (mut at, mut states) = (camera(&crs, [0., 0.], 20., 0.), json!([]));
        for step in 0..25 {
            let moves = step > 0 && random.below(2) == 0;
            if moves {
                let turn = random.next() * 360.;
                at = camera(&crs, [0, 1].map(|_| (random.next() - 0.5) * 100.), 19.5 + random.next(), turn);
            } else if random.below(2) == 0 {
                let i = random.below(features.len());
                let id = features[i]["id"].as_u64().unwrap() as usize;
                features[i] = regular(id, place(id), 0.001 + random.next() * 0.003, 3 + random.below(6));
                r.update_geojson("s", &[features[i].clone()], &[]).unwrap();
            } else {
                states = json!([{"source":"s","id":random.below(80) * 5,"state":{"on":true}}]);
                r.set_feature_states_json(Some(&states.to_string())).unwrap();
            }
            r.set_projected_view(&at).unwrap();
            let frame = r.gpu_frame().unwrap();
            gpu.apply(&frame);
            let writes = gpu.header["writes"].as_array().unwrap();
            assert!(!moves || writes.is_empty(), "step {step} sends {writes:?}");
            let mut fresh = renderer(&features, &[building_layer(0.)], view());
            fresh.enable_feature_queries();
            fresh.set_feature_states_json(Some(&states.to_string())).unwrap();
            fresh.set_projected_view(&at).unwrap();
            let mut expected = Gpu::default();
            expected.apply(&fresh.gpu_frame().unwrap());
            assert!(surfaces(&gpu) == surfaces(&expected), "{conformal}, step {step}");
            let [index, wanted] = [&mut r, &mut fresh].map(|r| {
                let index = r.take_feature_index().unwrap();
                hits(r, index)
            });
            assert!(index == wanted, "hits of {conformal}, step {step}");
        }
    }
}
