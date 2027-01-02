//! Features without tiles, in the plane rectangular CRS of Tokyo.
use super::*;
use crate::reproject::ProjectedView;
use ml2d_projection::test_crs;

fn crs() -> String {
    test_crs::projected(
        "Transverse Mercator",
        test_crs::GRS80,
        &[
            ("Latitude of natural origin", 36.),
            ("Longitude of natural origin", 139. + 50. / 60.),
            ("Scale factor at natural origin", 0.9999),
            ("False easting", 0.),
            ("False northing", 0.),
        ],
    )
}

const CENTER: [f64; 2] = [-7234.567, -35421.321];
const SIZE: f64 = 512.;

/// `unit` is the meters of a pixel.
fn camera([x, y]: [f64; 2], unit: f64, bearing: f64) -> ProjectedView {
    let half = SIZE / 2. * unit;
    ProjectedView {
        projjson: crs(),
        bbox: [x - half, y - half, x + half, y + half],
        width: SIZE as u32,
        height: SIZE as u32,
        pixel_ratio: 1.,
        margin: 0,
        bearing,
        tiled: false,
    }
}

pub(super) struct Random(pub(super) u64);

impl Random {
    pub(super) fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1_u64 << 53) as f64
    }

    pub(super) fn below(&mut self, n: usize) -> usize {
        (self.next() * n as f64) as usize
    }
}

/// A polygon with a hole, two polygons, or a line, within some meters of `p`.
fn feature(id: usize, [x, y]: [f64; 2], random: &mut Random) -> J {
    let r = 5. + random.next() * 25.;
    let corners = 3 + random.below(9);
    let mut ring = |x: f64, y: f64, r: f64, turn: f64| -> Vec<[f64; 2]> {
        let points: Vec<_> = (0..corners)
            .map(|i| {
                let a = turn * i as f64 / corners as f64 * std::f64::consts::TAU;
                let r = r * (0.7 + 0.3 * random.next());
                [x + r * a.cos(), y + r * a.sin()]
            })
            .collect();
        points.iter().chain(&points[..1]).copied().collect()
    };
    let geometry = match id % 3 {
        0 => json!({"type":"Polygon","coordinates":[ring(x, y, r, 1.), ring(x, y, r / 3., -1.)]}),
        1 => json!({"type":"MultiPolygon","coordinates":[[ring(x, y, r, 1.)], [ring(x + 3. * r, y, r, 1.)]]}),
        _ => json!({"type":"LineString","coordinates":ring(x, y, r, 1.)[1..]}),
    };
    json!({"type":"Feature","id":id,"properties":{"key":id,"kind":corners % 3},"geometry":geometry})
}

fn features(n: usize, random: &mut Random) -> Vec<J> {
    (0..n).map(|id| feature(id, [0, 1].map(|k| CENTER[k] + (random.next() - 0.5) * 800.), random)).collect()
}

/// Tiles below and above the batch, which has an area and two line layers.
fn layers() -> Vec<J> {
    let color = json!(["match", ["get", "kind"], 0, "#f00", 1, "#0f0", "#00f"]);
    vec![
        json!({"id":"below","type":"fill","source":"tiles","paint":{"fill-color":"#ccc"}}),
        json!({"id":"areas","type":"fill","source":"batch","filter":["!=",["get","kind"],2],
            "paint":{"fill-color":color,"fill-opacity":0.5}}),
        json!({"id":"lines","type":"line","source":"batch","layout":{"line-join":"round"},
            "paint":{"line-width":["+",1,["get","kind"]],"line-color":color}}),
        json!({"id":"thin","type":"line","source":"batch","paint":{"line-width":2}}),
        json!({"id":"above","type":"line","source":"tiles","paint":{"line-width":3}}),
    ]
}

fn start(batch: &[J], layers: &[J], view: &ProjectedView) -> Renderer {
    let projection = ml2d_projection::Projection::parse(&crs()).unwrap();
    let corner = |dx: f64, dy: f64| projection.inverse([CENTER[0] + dx, CENTER[1] + dy]).unwrap();
    let ring = [corner(-60., -60.), corner(60., -60.), corner(60., 60.), corner(-60., 60.), corner(-60., -60.)];
    let none = json!({"type":"FeatureCollection","features":[]});
    let style = json!({"version":8,"sources":{
        "tiles":{"type":"geojson","data":{"type":"Polygon","coordinates":[ring]}},
        "batch":{"type":"geojson","data":none}
    },"layers":layers});
    let mut r = Renderer::new(&style.to_string(), super::view()).unwrap();
    r.enable_feature_queries();
    r.set_gpu_batch("batch", &crs(), &json!(batch)).unwrap();
    r.set_projected_view(view).unwrap();
    r
}

/// The vertices of each draw in output pixels, with their flags and shades.
fn in_pixels(gpu: &Gpu) -> Vec<(String, Vec<(Vec<[f64; 2]>, Vec<u32>, Vec<u8>)>)> {
    let draws = gpu.header["draws"].as_array().unwrap();
    let scene = gpu.scene();
    let all = draws
        .iter()
        .zip(scene)
        .map(|(d, (.., triangles))| {
            let [a, b, c, e]: [f64; 4] = serde_json::from_value(d["toScreen"].clone()).unwrap();
            let [cos, sin]: [f64; 2] = serde_json::from_value(d["turn"].clone()).unwrap_or([1., 0.]);
            let place = |v: &Vec<u32>| {
                let [x, y] = match serde_json::from_value::<[i32; 2]>(d["anchor"].clone()) {
                    Ok(anchor) => [0, 1].map(|k| f64::from((v[k] as i32).checked_sub(anchor[k]).unwrap())),
                    Err(_) => [v[0], v[1]].map(|v| f64::from(f32::from_bits(v))),
                };
                [(x * cos - y * sin) * a + c, (x * sin + y * cos) * b + e]
            };
            let triangles = triangles.iter().map(|(corners, shades)| {
                let corners: Vec<_> = corners.iter().filter(|v| !v.is_empty()).collect();
                (
                    corners.iter().map(|v| place(v)).collect(),
                    corners.iter().flat_map(|v| &v[2..]).copied().collect(),
                    shades.clone(),
                )
            });
            (d["kind"].as_str().unwrap().to_owned(), triangles.collect())
        })
        .collect::<Vec<_>>();
    // Edits can lead to other chunks, which are drawn one after the other.
    let mut out: Vec<(String, Vec<_>)> = Vec::new();
    for (kind, triangles) in all {
        match out.last_mut().filter(|last| last.0 == kind) {
            Some(last) => last.1.extend(triangles),
            None => out.push((kind, triangles)),
        }
    }
    out
}

/// What a new renderer with the same features draws, up to the rounding of vertices that count from another place or in other units.
#[track_caller]
fn assert_same(gpu: &Gpu, r: &mut Renderer, fresh: &mut Renderer) {
    let mut expected = Gpu::default();
    expected.apply(&fresh.gpu_frame().unwrap());
    assert_eq!(gpu.header["skipped"], json!([]));
    let (a, b) = (in_pixels(gpu), in_pixels(&expected));
    assert_eq!(a.len(), b.len());
    for ((kind, a), (other, b)) in a.iter().zip(&b) {
        assert_eq!(kind, other);
        assert_eq!(a.len(), b.len(), "triangles of {kind}");
        for (a, b) in a.iter().zip(b) {
            assert!(a.1 == b.1 && a.2 == b.2, "flags or shades of {kind}");
            for (p, q) in a.0.iter().zip(&b.0) {
                assert!((p[0] - q[0]).hypot(p[1] - q[1]) < 1e-2, "{kind}: {p:?} {q:?}");
            }
        }
    }
    let [a, b] = [r, fresh].map(|r| r.take_feature_index().unwrap());
    let step = if cfg!(debug_assertions) { 80 } else { 16 };
    for (x, y) in (0..512).step_by(step).flat_map(|x| (0..512).step_by(step).map(move |y| (x, y))) {
        for d in [0, 5] {
            assert_eq!(hits(&a, [x, y, x + d, y + d]), hits(&b, [x, y, x + d, y + d]), "at {x}, {y}");
        }
    }
}

/// Without the slots, which depend on the edits.
fn hits(index: &FeatureIndex, bounds: [usize; 4]) -> Vec<J> {
    let found = index.query_json(&json!({"bounds":bounds}).to_string()).unwrap();
    let mut found: Vec<J> = serde_json::from_str(&found).unwrap();
    found.iter_mut().for_each(|hit| _ = hit.as_object_mut().unwrap().remove("occurrence"));
    found
}

fn writes(gpu: &Gpu, buffer: &str) -> u64 {
    let writes = gpu.header["writes"].as_array().unwrap().iter();
    writes.filter(|w| w["buffer"].as_str().unwrap().starts_with(buffer)).map(|w| w["length"].as_u64().unwrap()).sum()
}

/// Only the batch, as tiles make new vertices in a projected CRS.
fn alone() -> Vec<J> {
    layers().into_iter().filter(|l| l["source"] == "batch").collect()
}

#[test]
fn a_camera_moves_batches_without_vertices() {
    let mut random = Random(1);
    let batch = features(300, &mut random);
    let mut gpu = Gpu::default();
    let mut r = start(&batch, &alone(), &camera(CENTER, 1., 0.));
    gpu.apply(&r.gpu_frame().unwrap());
    let built = r.gpu.batches.built();
    for (dx, unit, bearing) in [(7.3, 1., 0.), (7.3, 0.4, 0.), (7.3, 0.4, 33.), (-90., 2.5, 270.)] {
        let view = camera([CENTER[0] + dx, CENTER[1] - dx], unit, bearing);
        r.set_projected_view(&view).unwrap();
        gpu.apply(&r.gpu_frame().unwrap());
        assert_eq!(gpu.written, 0);
        assert_eq!(gpu.header["creates"], json!([]));
        assert_same(&gpu, &mut r, &mut start(&batch, &alone(), &view));
    }
    assert_eq!(r.gpu.batches.built(), built);
}

#[test]
fn batches_keep_the_order_of_layers() {
    let mut random = Random(2);
    let mut gpu = Gpu::default();
    let mut r = start(&features(30, &mut random), &layers(), &camera(CENTER, 1., 0.));
    gpu.apply(&r.gpu_frame().unwrap());
    assert_eq!(gpu.header["skipped"], json!([]));
    let draws = gpu.header["draws"].as_array().unwrap();
    let moved = |d: &&J| d["toScreen"] != json!([1., 1., 0., 0.]);
    let first = draws.iter().position(|d| moved(&d)).unwrap();
    let last = draws.iter().rposition(|d| moved(&d)).unwrap();
    assert!(first > 0 && last + 1 < draws.len());
    assert!(draws[first..=last].iter().all(|d| moved(&d)));
    // Where all of them are, the first hit is the top one.
    let p = CENTER;
    let square = json!([{"type":"Feature","id":1,"properties":{"kind":0},"geometry":{"type":"Polygon","coordinates":
        [[[p[0]-60.,p[1]-60.],[p[0]+60.,p[1]-60.],[p[0]+60.,p[1]+60.],[p[0]-60.,p[1]+60.],[p[0]-60.,p[1]-60.]]]}}]);
    r.set_gpu_batch("batch", &crs(), &square).unwrap();
    gpu.apply(&r.gpu_frame().unwrap());
    let index = r.take_feature_index().unwrap();
    let ids = |x: usize| {
        hits(&index, [x, 256, x + 2, 258]).iter().map(|h| h["layer"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
    };
    assert_eq!(ids(195), ["above", "thin", "lines", "areas", "below"]);
    assert_eq!(ids(256), ["areas", "below"]);
}

#[test]
fn edits_equal_a_new_renderer() {
    // Debug builds still cover the same edit patterns with a coarser pick grid.
    for seed in 1..=6 {
        random_edits(seed);
    }
}

fn random_edits(seed: u64) {
    {
        let mut random = Random(seed * 7919);
        let mut batch = features(120, &mut random);
        let mut styles = layers();
        let mut view = camera(CENTER, 1., 0.);
        let mut next = batch.len();
        let mut r = start(&batch, &styles, &view);
        let mut gpu = Gpu::default();
        gpu.apply(&r.gpu_frame().unwrap());
        for _ in 0..60 {
            for _ in 0..=random.below(3) {
                let place = [0, 1].map(|k| CENTER[k] + (random.next() - 0.5) * 500.);
                match random.below(9) {
                    0..=2 if !batch.is_empty() => {
                        let at = random.below(batch.len());
                        let id = batch[at]["id"].as_u64().unwrap() as usize;
                        batch[at] = feature(id, place, &mut random);
                        r.edit_gpu_batch("batch", r.batch_revision("batch"), &json!([batch[at]]), &json!([])).unwrap();
                    }
                    3 | 4 => {
                        // Sometimes more than there is room for, or far away.
                        let n = if random.below(8) == 0 { 90 } else { 1 + random.below(3) };
                        let away = if random.below(8) == 0 { 5000. } else { 0. };
                        let new: Vec<_> =
                            (next..next + n).map(|id| feature(id, [place[0] + away, place[1]], &mut random)).collect();
                        next += n;
                        r.edit_gpu_batch("batch", r.batch_revision("batch"), &json!(new), &json!([])).unwrap();
                        batch.extend(new);
                    }
                    5 if !batch.is_empty() => {
                        let old = batch.remove(random.below(batch.len()));
                        r.edit_gpu_batch(
                            "batch",
                            r.batch_revision("batch"),
                            &json!([]),
                            &json!([old["id"], "unknown"]),
                        )
                        .unwrap();
                    }
                    6 => {
                        view = camera(place, 0.3 + random.next(), [0., 0., 45., 200.][random.below(4)]);
                        r.set_projected_view(&view).unwrap();
                    }
                    7 => {
                        let filter = json!(["!=", ["get", "kind"], random.below(4)]);
                        styles[1]["filter"] = filter.clone();
                        let edit = json!([{"type":"filter","id":"areas","filter":filter}]);
                        r.apply_layer_edits_json(&edit.to_string()).unwrap();
                    }
                    _ => {
                        let width = [json!(2), json!(["+", 1, ["get", "kind"]]), json!(["get", "kind"])]
                            [random.below(3)]
                        .clone();
                        styles[2]["paint"]["line-width"] = width.clone();
                        let edit = json!([{"type":"paint","id":"lines","property":"line-width","value":width}]);
                        r.apply_layer_edits_json(&edit.to_string()).unwrap();
                    }
                }
            }
            if random.below(4) == 0 {
                // A frame can also show several rounds of edits.
                continue;
            }
            gpu.apply(&r.gpu_frame().unwrap());
            let mut fresh = start(&batch, &styles, &view);
            assert_same(&gpu, &mut r, &mut fresh);
        }
    }
}

#[test]
fn only_what_vertices_depend_on_rebuilds_them() {
    let mut random = Random(5);
    let batch = features(1000, &mut random);
    let mut gpu = Gpu::default();
    let mut r = start(&batch, &alone(), &camera(CENTER, 1., 0.));
    gpu.apply(&r.gpu_frame().unwrap());
    let slots = r.gpu.batches.built() / 3;
    let mut after = |r: &mut Renderer, edit: J| {
        let before = r.gpu.batches.built();
        r.apply_layer_edits_json(&json!([edit]).to_string()).unwrap();
        gpu.apply(&r.gpu_frame().unwrap());
        (r.gpu.batches.built() - before, writes(&gpu, "vertex"), writes(&gpu, "shade") + writes(&gpu, "class"))
    };
    let paint = |id: &str, name: &str, value: J| json!({"type":"paint","id":id,"property":name,"value":value});
    for (id, name, value) in [
        ("areas", "fill-color", json!("#123456")),
        ("areas", "fill-opacity", json!(0.25)),
        ("areas", "fill-outline-color", json!("#fff")),
        ("lines", "line-width", json!(["get", "kind"])),
        ("lines", "line-blur", json!(1)),
        ("lines", "line-gap-width", json!(["get", "kind"])),
        ("lines", "line-color", json!(["rgb", ["%", ["get", "key"], 255], 0, 0])),
    ] {
        let (built, vertices, shades) = after(&mut r, paint(id, name, value));
        // An outline color is a channel of its own, for which there is no room yet.
        let expected = if name == "fill-outline-color" { slots } else { 0 };
        assert_eq!(built, expected, "{name}");
        assert_eq!(vertices > 0, expected > 0, "{name}");
        assert!(shades > 0, "{name}");
    }
    // The same vertices are found again, and not sent.
    let (built, vertices, _) = after(&mut r, json!({"type":"filter","id":"areas","filter":["<",["get","kind"],2]}));
    assert_eq!((built, vertices), (slots, 0));
    let (built, vertices, _) =
        after(&mut r, json!({"type":"layout","id":"lines","property":"line-join","value":"bevel"}));
    assert!(built >= slots && vertices > 0);
}

#[test]
fn a_moved_shared_vertex_rebuilds_its_two_features_only() {
    let mut batch = features(1000, &mut Random(6));
    let [x, y] = CENTER;
    // In different chunks. The ring of one starts at the shared vertex.
    let ring = |dx: f64| json!([CENTER, [x + dx, y], [x + dx, y + 12.], [x, y + 12.], CENTER]);
    let other = |dx: f64| json!([[x + dx, y], [x + dx, y + 12.], [x, y + 12.], CENTER, [x + dx, y]]);
    for (id, ring) in [(5, ring(-12.)), (903, other(12.))] {
        batch[id] = json!({"type":"Feature","id":id,"properties":{"kind":1},
            "geometry":{"type":"Polygon","coordinates":[ring]}});
    }
    let view = camera(CENTER, 1., 17.);
    let mut gpu = Gpu::default();
    let mut r = start(&batch, &alone(), &view);
    gpu.apply(&r.gpu_frame().unwrap());
    let whole = gpu.written;
    let built = r.gpu.batches.built();
    let to = [x + 0.125, y - 0.75];
    let moves = [("5", 0, 0, to), ("903", 0, 3, to), ("5", 0, 0, to)];
    r.move_batch_vertices("batch", r.batch_revision("batch"), moves).unwrap();
    gpu.apply(&r.gpu_frame().unwrap());
    assert_eq!(r.gpu.batches.built() - built, 2 * 3, "two features for each layer");
    assert_eq!(gpu.header["creates"], json!([]));
    assert!(gpu.written < whole / 100, "{} of {whole}", gpu.written);
    for (id, at) in [(5, 0), (5, 4), (903, 3)] {
        batch[id]["geometry"]["coordinates"][0][at] = json!(to);
    }
    assert_same(&gpu, &mut r, &mut start(&batch, &alone(), &view));
}

#[test]
fn an_edit_sends_its_feature_only() {
    let mut random = Random(6);
    let batch = features(1000, &mut random);
    let mut gpu = Gpu::default();
    let mut r = start(&batch, &alone(), &camera(CENTER, 1., 0.));
    gpu.apply(&r.gpu_frame().unwrap());
    let whole = gpu.written;
    for round in 0..4 {
        let before = r.gpu.batches.built();
        let moved = match round {
            0 | 1 => feature(300, CENTER, &mut random),
            2 => feature(1000, CENTER, &mut random),
            _ => J::Null,
        };
        let (new, old) = if moved.is_null() { (json!([]), json!([300])) } else { (json!([moved]), json!([])) };
        r.edit_gpu_batch("batch", r.batch_revision("batch"), &new, &old).unwrap();
        gpu.apply(&r.gpu_frame().unwrap());
        assert_eq!(r.gpu.batches.built() - before, 3, "once for each layer");
        assert_eq!(gpu.header["creates"], json!([]));
        assert!(gpu.written < whole / 100, "{} of {whole}", gpu.written);
    }
}

#[test]
fn a_feature_across_tiles_is_one_hit_with_its_own_coordinates() {
    // Over 20 km, which is many tiles at this scale, with more digits than a tile keeps.
    let line = json!([
        [CENTER[0] - 10000.123456789, CENTER[1]],
        [CENTER[0], CENTER[1] + 0.000123456],
        [CENTER[0] + 10000., CENTER[1]]
    ]);
    let batch = [
        json!({"type":"Feature","id":"road","properties":{"kind":1},"geometry":{"type":"LineString","coordinates":line}}),
    ];
    let mut r = start(&batch, &alone(), &camera(CENTER, 1., 20.));
    r.gpu_frame().unwrap();
    let index = r.take_feature_index().unwrap();
    let found = hits(&index, [0, 0, 512, 512]);
    assert_eq!(found.iter().map(|h| &h["layer"]).collect::<Vec<_>>(), ["thin", "lines", "areas"]);
    for hit in &found {
        assert_eq!(hit["id"], "road");
        assert_eq!(hit["geometry"]["coordinates"], line);
    }
}

#[test]
fn features_far_apart_stay_in_place() {
    // Pixels of a meter at zoom 22 in Tokyo.
    let unit = 1. / 66.;
    let far = [CENTER[0] + 180_000.321, CENTER[1] - 90_000.123];
    for of in [0, 1] {
        let mut random = Random(9);
        let mut batch = [feature(0, CENTER, &mut random), feature(3, far, &mut random)];
        // Which the layer shows.
        batch.iter_mut().for_each(|f| f["properties"]["kind"] = json!(0));
        let middle = [CENTER, far][of];
        let view = camera(middle, unit, 0.);
        let mut r = start(&batch, &alone()[..1], &view);
        let mut gpu = Gpu::default();
        gpu.apply(&r.gpu_frame().unwrap());
        let warp = r.projection.active();
        let Some(crate::ActiveProjection::Projected(_, warp)) = warp else { panic!("a projected view") };
        let rings: Vec<Vec<[f64; 2]>> = serde_json::from_value(batch[of]["geometry"]["coordinates"].clone()).unwrap();
        let drawn: Vec<[f64; 2]> = in_pixels(&gpu).iter().flat_map(|d| &d.1).flat_map(|t| t.0.clone()).collect();
        for p in rings.concat() {
            let q = warp.crs_to_screen(p);
            let off = drawn.iter().map(|d| (d[0] - q[0]).hypot(d[1] - q[1])).fold(f64::INFINITY, f64::min);
            assert!(off < 0.02, "{off} px");
        }
    }
}

#[test]
fn many_edits_send_their_chunks_only() {
    let mut random = Random(11);
    let n = 64 * crate::batch::CHUNK;
    let batch = features(n, &mut random);
    let mut gpu = Gpu::default();
    let mut r = start(&batch, &alone(), &camera(CENTER, 1., 0.));
    gpu.apply(&r.gpu_frame().unwrap());
    let whole = gpu.written;
    // All features of four chunks get more corners than they have room for.
    let chunk = crate::batch::CHUNK;
    let moved: Vec<J> = (4 * chunk..8 * chunk)
        .map(|id| {
            let ring: Vec<_> = (0..=40).map(|i| f64::from(i % 40) / 40. * std::f64::consts::TAU).collect();
            let ring: Vec<_> = ring.iter().map(|a| [CENTER[0] + 9. * a.cos(), CENTER[1] + 9. * a.sin()]).collect();
            json!({"type":"Feature","id":id,"properties":{"key":id,"kind":1},"geometry":{"type":"Polygon","coordinates":[ring]}})
        })
        .collect();
    let built = r.gpu.batches.built();
    r.edit_gpu_batch("batch", r.batch_revision("batch"), &json!(moved), &json!([])).unwrap();
    gpu.apply(&r.gpu_frame().unwrap());
    assert!(gpu.written < whole / 2, "{} of {whole}", gpu.written);
    assert!(r.gpu.batches.built() - built <= 3 * 2 * 4 * chunk);
    let mut all = batch;
    all[4 * chunk..8 * chunk].clone_from_slice(&moved);
    assert_same(&gpu, &mut r, &mut start(&all, &alone(), &camera(CENTER, 1., 0.)));
    // New features only send the last chunk, and removing most of them packs the rest.
    let new: Vec<J> = (n..n + 100).map(|id| feature(id, CENTER, &mut random)).collect();
    r.edit_gpu_batch("batch", r.batch_revision("batch"), &json!(new), &json!([])).unwrap();
    gpu.apply(&r.gpu_frame().unwrap());
    assert!(gpu.written < whole / 4, "{} of {whole}", gpu.written);
    all.extend(new);
    let gone: Vec<J> = all.drain(..n - 200).map(|f| f["id"].clone()).collect();
    r.edit_gpu_batch("batch", r.batch_revision("batch"), &json!([]), &json!(gone)).unwrap();
    gpu.apply(&r.gpu_frame().unwrap());
    assert_same(&gpu, &mut r, &mut start(&all, &alone(), &camera(CENTER, 1., 0.)));
}

#[test]
fn the_grid_finds_what_a_scan_finds() {
    for seed in 1..=20 {
        let mut random = Random(seed * 104_729);
        let mut some = |far: f64| {
            let size = if random.below(20) == 0 { 400. } else { 8. };
            let [x, y, w, h] = [far, far, size, size].map(|v| v * random.next());
            [x, y, x + w, y + h]
        };
        let mut all: Vec<[f64; 4]> = (0..500).map(|_| some(1000.)).collect();
        all[7] = crate::batch::NOWHERE;
        let mut grid = crate::batch::Grid::new(all.iter().copied());
        for round in 0..200 {
            let slot = round * 7 % all.len();
            // Also beyond the grid.
            let new = some(1500.);
            grid.remove(slot, all[slot]);
            grid.insert(slot, new);
            all[slot] = new;
            let q = some(1400.);
            let meets = |b: &[f64; 4]| b[0] <= q[2] && b[2] >= q[0] && b[1] <= q[3] && b[3] >= q[1];
            let scan: Vec<u32> = (0..all.len() as u32).rev().filter(|&i| meets(&all[i as usize])).collect();
            if let Some(found) = grid.candidates(q) {
                let found: Vec<u32> = found.into_iter().filter(|&i| meets(&all[i as usize])).collect();
                assert_eq!(found, scan);
            }
        }
    }
}

#[test]
fn other_views_and_paint_are_refused_by_name() {
    let mut random = Random(4);
    let batch = features(5, &mut random);
    let reasons = |gpu: &mut Gpu, r: &mut Renderer| {
        gpu.apply(&r.gpu_frame().unwrap());
        gpu.header["skipped"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["reason"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let mut gpu = Gpu::default();
    let mut r = start(&batch, &alone()[..1], &camera(CENTER, 1., 0.));
    assert!(reasons(&mut gpu, &mut r).is_empty());
    let other =
        ProjectedView { projjson: test_crs::geographic(), bbox: [139., 35., 140., 36.], ..camera(CENTER, 1., 0.) };
    r.set_projected_view(&other).unwrap();
    assert!(reasons(&mut gpu, &mut r)[0].contains("CRS"));
    let dashed = json!({"id":"d","type":"line","source":"batch","paint":{"line-dasharray":[1,2]}});
    let mut r = start(&batch, &[dashed], &camera(CENTER, 1., 0.));
    assert!(reasons(&mut Gpu::default(), &mut r)[0].contains("dashes"));
}

#[test]
fn retiring_a_source_invalidates_its_batch_and_revision() {
    let rows = features(3, &mut Random(99));
    let view = camera(CENTER, 1., 0.);
    let mut r = start(&rows, &[], &view);
    let base = r.batch_revision("batch");
    let empty = json!({"type":"geojson","data":{"type":"FeatureCollection","features":[]}});
    let patch = json!({"baseRevision":0,"revision":1,"edits":[
        {"type":"remove-source","id":"batch"},
        {"type":"add-source","id":"batch","source":empty}
    ]});
    r.apply_layer_edits_json(&patch.to_string()).unwrap();
    assert!(r.edit_gpu_batch("batch", base, &json!([]), &json!([1])).is_err());
    let next = r.set_gpu_batch("batch", &crs(), &json!(rows)).unwrap();
    assert_ne!(base, next);
    r.set_style(r#"{"version":8,"sources":{},"layers":[]}"#).unwrap();
    assert!(r.edit_gpu_batch("batch", next, &json!([]), &json!([1])).is_err());
}

#[test]
fn snapshot_parts_are_atomic_and_never_mix_sources() {
    let mut random = Random(54);
    let rows = features(90, &mut random);
    let view = camera(CENTER, 1., 37.);
    let mut r = start(&rows[..2], &alone(), &view);
    let base = r.batch_revision("batch");
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame().unwrap());
    let part = |value: J| serde_json::to_vec(&value).unwrap();
    let begin = part(json!({"part":"begin","source":"batch","crs":crs()}));
    let first = part(json!({"part":"append","source":"batch","features":rows[..64]}));
    let end = part(json!({"part":"commit","source":"batch"}));
    for bad in [
        part(json!({"part":"append","source":"tiles","features":rows[64..]})),
        part(json!({"part":"append","source":"batch","features":[null]})),
        part(json!({"part":"commit","source":"tiles"})),
        first[..first.len() - 1].to_vec(),
    ] {
        assert_eq!(r.gpu_batch_json(&begin).unwrap(), 0);
        assert_eq!(r.gpu_batch_json(&first).unwrap(), 0);
        assert!(r.gpu_batch_json(&bad).is_err());
        assert!(r.gpu_batch_json(&end).is_err());
    }
    r.gpu_batch_json(&begin).unwrap();
    r.gpu_batch_json(&first).unwrap();
    r.gpu_batch_json(&first).unwrap();
    assert!(r.gpu_batch_json(&end).is_err());
    assert_eq!(r.batch_revision("batch"), base);
    r.gpu_batch_json(&begin).unwrap();
    r.gpu_batch_json(&first).unwrap();
    gpu.apply(&r.gpu_frame().unwrap());
    assert_eq!(gpu.written, 0);
    r.gpu_batch_json(&part(json!({"part":"append","source":"batch","features":rows[64..]}))).unwrap();
    assert_ne!(r.gpu_batch_json(&end).unwrap(), base);
    gpu.apply(&r.gpu_frame().unwrap());
    assert_same(&gpu, &mut r, &mut start(&rows, &alone(), &view));
}

#[test]
fn streamed_snapshots_and_patches_match_native_rows() {
    let mut random = Random(19);
    let mut rows = features(147, &mut random);
    let view = camera(CENTER, 1., 37.);
    let mut renderer = start(&[], &alone(), &view);
    let mut gpu = Gpu::default();
    let input = json!({"features":rows, "source":"batch", "crs":crs()});
    let base = renderer.gpu_batch_json(&serde_json::to_vec(&input).unwrap()).unwrap();
    gpu.apply(&renderer.gpu_frame().unwrap());
    assert_same(&gpu, &mut renderer, &mut start(&rows, &alone(), &view));

    // Drop the final brace after the decoder has already consumed all rows.
    let mut truncated =
        serde_json::to_vec(&json!({"source":"batch","base":base,"upsert":rows,"remove":[200]})).unwrap();
    truncated.pop();
    assert!(renderer.gpu_batch_json(&truncated).is_err());
    assert_eq!(renderer.batch_revision("batch"), base);
    rows[5] = feature(5, CENTER, &mut random);
    rows.remove(6);
    let patch = json!({"upsert":[rows[5]], "remove":[6], "base":base, "source":"batch"});
    renderer.gpu_batch_json(&serde_json::to_vec(&patch).unwrap()).unwrap();
    gpu.apply(&renderer.gpu_frame().unwrap());
    assert_same(&gpu, &mut renderer, &mut start(&rows, &alone(), &view));
}

#[test]
fn edits_are_atomic_and_reject_stale_revisions_even_after_replacement() {
    let mut random = Random(77);
    let features = features(6, &mut random);
    let view = camera(CENTER, 1., 0.);
    let mut r = start(&features, &alone(), &view);
    let base = r.batch_revision("batch");
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame().unwrap());
    let edit = |v: J| serde_json::to_vec(&v).unwrap();
    for invalid in [
        json!({"source":"batch","base":base,"remove":[1],"upsert":[null]}),
        json!({"source":"batch","base":base,"remove":[1],"upsert":[features[1]]}),
        json!({"source":"batch","base":base,"remove":[1,"1"]}),
        json!({"source":"batch","base":base,"upsert":false}),
        json!({"source":"batch","base":base,"upsert":[features[0],features[0]]}),
        json!({"source":"batch","base":base,"upsert":null,"remove":[3]}),
        json!({"source":"batch","base":base,"upsert":[features[0]],"remove":null}),
        json!({"source":"batch","base":null,"crs":crs(),"features":[]}),
        json!({"source":"batch","base":base,"features":null,"remove":[3]}),
        json!({"source":"batch","base":base,"remove":[null]}),
        json!({"source":"batch","crs":crs(),"features":[features[1],features[1]]}),
        json!({"source":"batch","crs":crs(),"features":[],"base":base}),
        json!({"source":"batch","upsert":[features[0]]}),
    ] {
        assert!(r.gpu_batch_json(&edit(invalid)).is_err());
        assert_eq!(r.batch_revision("batch"), base);
    }
    gpu.apply(&r.gpu_frame().unwrap());
    assert_eq!(gpu.written, 0);
    let delta = edit(json!({"source":"batch","base":base,"remove":[3]}));
    let revision = r.gpu_batch_json(&delta).unwrap();
    assert!(r.gpu_batch_json(&delta).is_err());
    r.reset_gpu();
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame().unwrap());
    let mut removed = features.clone();
    removed.remove(3);
    assert_same(&gpu, &mut r, &mut start(&removed, &alone(), &view));
    let next = r.set_gpu_batch("batch", &crs(), &json!(features)).unwrap();
    assert_ne!(revision, next);
    assert!(r.edit_gpu_batch("batch", revision, &json!([]), &json!([2])).is_err());
    gpu.apply(&r.gpu_frame().unwrap());
    assert_same(&gpu, &mut r, &mut start(&features, &alone(), &view));
}

#[test]
fn batch_grid_is_lazy_and_belongs_to_the_displayed_rows() {
    let line = |y: f64| {
        json!({"type":"Feature","id":1,"properties":{"kind":1},
        "geometry":{"type":"LineString","coordinates":[[CENTER[0]-20.,CENTER[1]+y],[CENTER[0]+20.,CENTER[1]+y]]}})
    };
    let mut r = start(&[line(0.)], &alone(), &camera(CENTER, 1., 0.));
    let built = |r: &Renderer| r.sources["batch"].batch().unwrap().grid.get().is_some();
    assert!(!built(&r));
    r.gpu_frame().unwrap();
    let previous = r.take_feature_index().unwrap();
    assert!(!built(&r));
    let base = r.batch_revision("batch");
    let rev = r.edit_gpu_batch("batch", base, &json!([line(100.)]), &json!([])).unwrap();
    assert!(!built(&r));
    let here = [250, 250, 262, 262];
    assert!(!hits(&previous, here).is_empty());
    assert!(!built(&r));
    r.gpu_frame().unwrap();
    let current = r.take_feature_index().unwrap();
    assert!(hits(&current, here).is_empty());
    assert!(built(&r));
    let there = [250, 150, 262, 162];
    let shown = hits(&current, there);
    assert!(!shown.is_empty());
    r.edit_gpu_batch("batch", rev, &json!([]), &json!([1])).unwrap();
    assert!(built(&r));
    r.gpu_frame().unwrap();
    assert!(hits(&r.take_feature_index().unwrap(), there).is_empty());
    r.remove_gpu_batch("batch");
    assert!(r.sources["batch"].batch().is_none());
    assert_eq!(hits(&current, there), shown);
    assert!(!hits(&previous, here).is_empty());
}

#[test]
fn batch_crs_ignores_json_formatting_but_preserves_metadata() {
    let mut view = camera(CENTER, 1., 0.);
    let mut r = start(&features(4, &mut Random(15)), &alone(), &view);
    let mut definition: J = serde_json::from_str(&view.projjson).unwrap();
    let fields =
        definition.as_object().unwrap().iter().rev().map(|(k, v)| format!("\n  {k:?} : {v}")).collect::<Vec<_>>();
    view.projjson = format!("{{ {} }}", fields.join(", "));
    r.set_projected_view(&view).unwrap();
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame().unwrap());
    assert_eq!(gpu.header["skipped"], json!([]));
    definition["base_crs"]["datum"]["name"] = json!("different datum");
    view.projjson = definition.to_string();
    r.set_projected_view(&view).unwrap();
    gpu.apply(&r.gpu_frame().unwrap());
    assert!(gpu.header["skipped"][0]["reason"].as_str().unwrap().contains("CRS"));
}

#[test]
fn batch_detach_restores_geojson_and_discarded_imports_cannot_commit() {
    let mut r = start(&features(3, &mut Random(99)), &alone(), &camera(CENTER, 1., 0.));
    let rev = r.batch_revision("batch");
    let style = json!({"version":8,"sources":{"batch":{"type":"geojson","data":{"type":"FeatureCollection","features":[]}}},"layers":alone()});
    r.set_style(&style.to_string()).unwrap();
    assert_eq!(r.batch_revision("batch"), rev);
    let begin = serde_json::to_vec(&json!({"source":"batch","part":"begin","crs":crs()})).unwrap();
    r.gpu_batch_json(&begin).unwrap();
    r.remove_gpu_batch("batch");
    assert!(matches!(r.sources["batch"].storage, crate::source::SourceStorage::GeoJson { .. }));
    assert!(r.gpu_batch_json(br#"{"source":"batch","part":"commit"}"#).is_err());
    r.gpu_frame().unwrap();
    assert!(r.set_gpu_batch("batch", &crs(), &json!([])).unwrap() > rev);
    r.gpu_batch_json(&begin).unwrap();
    r.set_style(r#"{"version":8,"sources":{},"layers":[]}"#).unwrap();
    r.set_style(&style.to_string()).unwrap();
    assert!(r.gpu_batch_json(br#"{"source":"batch","part":"commit"}"#).is_err());
}

#[test]
fn replacing_a_wide_batch_restores_local_precision_without_a_query_grid() {
    let view = camera(CENTER, 0.001, 17.);
    let layers = alone();
    let empty = json!({"type":"FeatureCollection","features":[]});
    let style = json!({"version":8,"sources":{"batch":{"type":"geojson","data":empty}},"layers":layers});
    let mut r = Renderer::new(&style.to_string(), super::view()).unwrap();
    r.set_projected_view(&view).unwrap();
    let line = |dx: f64| {
        json!([{"type":"Feature","id":"line","properties":{"kind":1},
        "geometry":{"type":"LineString","coordinates":[[CENTER[0]-dx,CENTER[1]],[CENTER[0]+dx,CENTER[1]+0.0312345]]}}])
    };
    let mut gpu = Gpu::default();
    r.set_gpu_batch("batch", &crs(), &line(300_000.)).unwrap();
    gpu.apply(&r.gpu_frame().unwrap());
    let local = line(0.123456);
    r.set_gpu_batch("batch", &crs(), &local).unwrap();
    gpu.apply(&r.gpu_frame().unwrap());
    assert!(r.take_feature_index().is_none());
    assert!(r.sources["batch"].batch().unwrap().grid.get().is_none());
    let mut fresh = start(local.as_array().unwrap(), &layers, &view);
    let mut reference = Gpu::default();
    reference.apply(&fresh.gpu_frame().unwrap());
    assert_eq!(gpu.header["skipped"], json!([]));
    assert!(!in_pixels(&reference).is_empty());
    assert_eq!(in_pixels(&gpu), in_pixels(&reference));
}

#[test]
fn cpu_and_gpu_order_tile_and_batch_hits_after_edits() {
    let p = CENTER;
    let parcel = |dx: f64| {
        let x = p[0] + dx;
        json!({"type":"Feature","id":1,"properties":{"kind":0},"geometry":{"type":"Polygon","coordinates":
            [[[x-60.,p[1]-60.],[x+60.,p[1]-60.],[x+60.,p[1]+60.],[x-60.,p[1]+60.],[x-60.,p[1]-60.]]]}})
    };
    let view = camera(p, 1., 0.);
    let mut r = start(&[parcel(0.)], &layers(), &view);
    let mut revision = r.batch_revision("batch");
    for dx in [0., 40., 0.] {
        revision = r.edit_batch("batch", revision, &json!([parcel(dx)]), &json!([])).unwrap();
        let pixels = r.render().unwrap();
        let cpu = r.take_feature_index().unwrap();
        let mut fresh = start(&[parcel(dx)], &layers(), &view);
        assert!(pixels == fresh.render().unwrap());
        r.gpu_frame().unwrap();
        let gpu = r.take_feature_index().unwrap();
        for x in [195, 235, 256, 315, 355] {
            let bounds = [x, 256, x + 2, 258];
            let cpu_hits = hits(&cpu, bounds);
            let gpu_hits = hits(&gpu, bounds);
            let ids = |h: &[J]| h.iter().map(|v| (v["layer"].clone(), v["id"].clone())).collect::<Vec<_>>();
            assert_eq!(ids(&cpu_hits), ids(&gpu_hits), "{dx} {x}");
            if x == 195 && dx == 0. {
                assert_eq!(
                    cpu_hits.iter().map(|h| h["layer"].as_str().unwrap()).collect::<Vec<_>>(),
                    ["above", "thin", "lines", "areas", "below"]
                );
            }
        }
    }
}
