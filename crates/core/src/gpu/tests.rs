use super::*;
use crate::View;
use std::collections::BTreeMap;

/// Stands in for the executor: buffers by mesh, and the last header.
#[derive(Default)]
struct Gpu {
    meshes: BTreeMap<u64, BTreeMap<String, Vec<u8>>>,
    header: J,
    written: usize,
}

/// A triangle in output pixels, with its color.
type Triangle = ([[f32; 2]; 3], [u8; 16]);

impl Gpu {
    fn apply(&mut self, frame: &[u8]) {
        let n = u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize;
        let header: J = serde_json::from_slice(&frame[4..4 + n]).unwrap();
        let payload = &frame[4 + n..];
        for c in header["creates"].as_array().unwrap() {
            let sizes =
                ["vertex", "index", "class", "color"].map(|k| (k.into(), vec![0; c[k].as_u64().unwrap() as usize]));
            assert!(self.meshes.insert(c["mesh"].as_u64().unwrap(), sizes.into()).is_none());
        }
        for r in header["resizes"].as_array().unwrap() {
            let mesh = self.meshes.get_mut(&r["mesh"].as_u64().unwrap()).unwrap();
            *mesh.get_mut("color").unwrap() = vec![0; r["color"].as_u64().unwrap() as usize];
        }
        for w in header["writes"].as_array().unwrap() {
            let [offset, start, length] = ["offset", "start", "length"].map(|k| w[k].as_u64().unwrap() as usize);
            let mesh = self.meshes.get_mut(&w["mesh"].as_u64().unwrap()).unwrap();
            mesh.get_mut(w["buffer"].as_str().unwrap()).unwrap()[offset..offset + length]
                .copy_from_slice(&payload[start..start + length]);
        }
        for id in header["drops"].as_array().unwrap() {
            self.meshes.remove(&id.as_u64().unwrap()).unwrap();
        }
        self.written = payload.len();
        self.header = header;
    }

    /// What each draw shows, whatever the room between features.
    fn scene(&self) -> Vec<(J, J, Vec<Triangle>)> {
        let draws = self.header["draws"].as_array().unwrap();
        assert_eq!(draws.len(), self.meshes.len(), "no mesh leaks");
        let word = |b: &[u8], i: usize| -> [u8; 4] { b[i * 4..i * 4 + 4].try_into().unwrap() };
        let draw = |d: &J| {
            let mesh = &self.meshes[&d["mesh"].as_u64().unwrap()];
            let [vertex, index, class, color] = ["vertex", "index", "class", "color"].map(|k| &mesh[k]);
            assert_eq!(d["count"].as_u64().unwrap() as usize, index.len() / 4);
            let corner = |i: usize| {
                let v = u32::from_le_bytes(word(index, i)) as usize * 3;
                let p = [v, v + 1].map(|i| f32::from_le_bytes(word(vertex, i)));
                (p, u32::from_le_bytes(word(vertex, v + 2)) as usize)
            };
            let triangles = (0..index.len() / 12).filter_map(|t| {
                let c = [0, 1, 2].map(|k| corner(t * 3 + k));
                assert!(c.iter().all(|(_, slot)| *slot == c[0].1), "a triangle stays within its slot");
                (c[0].0 != c[1].0 || c[1].0 != c[2].0).then(|| {
                    (
                        c.map(|c| c.0),
                        color[u32::from_le_bytes(word(class, c[0].1)) as usize * 16..][..16].try_into().unwrap(),
                    )
                })
            });
            (d["clip"].clone(), d["toScreen"].clone(), triangles.collect())
        };
        draws.iter().map(draw).collect()
    }
}

fn parcel(id: usize, ring: &[[f64; 2]]) -> J {
    let ring: Vec<_> = ring.iter().chain(&ring[..1]).collect();
    json!({"type":"Feature","id":id,"properties":{"key":id,"kind":id % 3},
        "geometry":{"type":"Polygon","coordinates":[ring]}})
}

/// A regular polygon.
fn regular(id: usize, [x, y]: [f64; 2], r: f64, corners: usize) -> J {
    let angle = |i: usize| i as f64 / corners as f64 * std::f64::consts::TAU;
    parcel(id, &(0..corners).map(|i| [x + r * angle(i).cos(), y + r * angle(i).sin()]).collect::<Vec<_>>())
}

const COLUMNS: usize = 20;
fn place(id: usize) -> [f64; 2] {
    [0.004 + (id % COLUMNS) as f64 * 0.0036, 0.004 + (id / COLUMNS) as f64 * 0.0036]
}

/// Overlapping parcels in one z12 tile, enough for it to be patched.
fn parcels() -> Vec<J> {
    (0..400).map(|i| regular(i, place(i), 0.003, 4)).collect()
}

fn paint() -> J {
    json!({"fill-antialias":false,"fill-opacity":0.5,"fill-color":["match",["get","kind"],0,"#f00",1,"#0f0","#00f"]})
}

fn style(features: &[J], paint: &J, layout: &J) -> String {
    json!({"version":8,"sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":features}}},
        "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"parcels","type":"fill","source":"s","layout":layout,"paint":paint}]})
    .to_string()
}

fn view() -> View {
    View { center: [0.044, 0.044], zoom: 12., width: 512, height: 512, tiled: false, ..View::tile(0, 0, 0, 512) }
}

struct Scene {
    features: Vec<J>,
    paint: J,
    layout: J,
    states: J,
    view: View,
    r: Renderer,
    gpu: Gpu,
}

impl Scene {
    fn new(layout: J) -> Self {
        let (features, paint) = (parcels(), paint());
        let r = Renderer::new(&style(&features, &paint, &layout), view()).unwrap();
        let mut scene = Self { features, paint, layout, states: json!([]), view: view(), r, gpu: Gpu::default() };
        scene.r.enable_feature_queries();
        // Tiles record where their features come from once a source has been edited.
        scene.edit(scene.features[0].clone());
        scene.show();
        scene
    }

    fn edit(&mut self, feature: J) {
        self.r.update_geojson("s", std::slice::from_ref(&feature), &[]).unwrap();
        let id = &feature["id"];
        match self.features.iter_mut().find(|f| f["id"] == *id) {
            Some(old) => *old = feature,
            None => self.features.push(feature),
        }
    }

    /// Turn on exactly these features.
    fn select(&mut self, ids: &[usize]) {
        self.states = ids.iter().map(|id| json!({"source":"s","id":id,"state":{"on":true}})).collect();
        self.r.set_feature_states_json(Some(&self.states.to_string())).unwrap();
    }

    fn set_view(&mut self, view: View) {
        self.view = view;
        self.r.set_view(view);
    }

    fn set_paint(&mut self, name: &str, value: J) {
        self.paint[name] = value.clone();
        self.r
            .apply_layer_edits_json(&json!([{"type":"paint","id":"parcels","property":name,"value":value}]).to_string())
            .unwrap();
    }

    /// Prepare a frame, compare it with a new renderer, and return the size of its uploads.
    #[track_caller]
    fn show(&mut self) -> usize {
        let hits = |r: &mut Renderer| -> Vec<String> {
            let index = r.take_feature_index().unwrap();
            let point =
                |x: usize, y: usize| index.query_json(&json!({"bounds":[x, y, x + 1, y + 1]}).to_string()).unwrap();
            (0..512)
                .step_by(24)
                .flat_map(|x| (0..512).step_by(24).map(move |y| (x, y)))
                .map(|(x, y)| point(x, y))
                .collect()
        };
        self.gpu.apply(&self.r.gpu_frame().unwrap());
        let mut fresh = Renderer::new(&style(&self.features, &self.paint, &self.layout), self.view).unwrap();
        fresh.enable_feature_queries();
        fresh.set_feature_states_json(Some(&self.states.to_string())).unwrap();
        let mut expected = Gpu::default();
        expected.apply(&fresh.gpu_frame().unwrap());
        assert!(self.gpu.scene() == expected.scene(), "triangles or colors differ");
        for (i, (actual, expected)) in hits(&mut self.r).iter().zip(hits(&mut fresh)).enumerate() {
            assert_eq!(*actual, expected, "hits at point {i}");
        }
        self.gpu.written
    }
}

/// Bytes of a feature's vertices with its closing point, and of its triangles.
fn mesh_bytes(corners: usize) -> usize {
    (corners + 1) * VERTEX + (corners - 2) * 12
}

#[test]
fn an_edit_uploads_one_feature() {
    let mut scene = Scene::new(json!({}));
    assert_eq!(scene.show(), 0, "an unchanged frame uploads nothing");
    for r in [0.004, 0.002, 0.005] {
        scene.edit(regular(210, place(210), r, 4));
        assert_eq!(scene.show(), mesh_bytes(4));
    }
    // The ordinary renderer still sees every edit.
    let cpu = scene.r.render().unwrap();
    let fresh = style(&scene.features, &scene.paint, &scene.layout);
    assert!(cpu == Renderer::new(&fresh, view()).unwrap().render().unwrap());
}

#[test]
fn a_feature_that_outgrows_its_place_gets_room_for_the_next_edit() {
    let mut scene = Scene::new(json!({}));
    let edit = |scene: &mut Scene, corners| {
        scene.edit(regular(210, place(210), 0.004, corners));
        scene.show()
    };
    assert_eq!(edit(&mut scene, 3), 4 * VERTEX + 24, "the second triangle is cleared");
    assert!(edit(&mut scene, 6) > 400 * mesh_bytes(4), "the tile moves to a new mesh");
    // Room for two hexagons: 14 vertices and 24 indices.
    for corners in [7, 9, 10, 5] {
        assert_eq!(edit(&mut scene, corners), (corners + 1) * VERTEX + 24 * 4);
    }
    // Other features keep their place, and a neighbor that grows does not take the room back.
    scene.edit(regular(211, place(211), 0.004, 5));
    assert!(scene.show() > 400 * mesh_bytes(4));
    assert_eq!(edit(&mut scene, 10), 11 * VERTEX + 24 * 4);
}

#[test]
fn colors_are_evaluated_again_only_when_their_inputs_change() {
    let mut scene = Scene::new(json!({}));
    // A third of the parcels share the color that changes.
    scene.set_paint("fill-color", json!(["match", ["get", "kind"], 0, "#f00", 1, "#ff0", "#00f"]));
    assert_eq!(scene.show(), 16);
    let mut changed = scene.features[210].clone();
    changed["properties"]["kind"] = json!(1);
    scene.edit(changed);
    assert_eq!(scene.show(), 4, "the geometry is the same, but not the class");
    scene.set_view(View { zoom: 12.5, ..view() });
    assert_eq!(scene.show(), 0);
    scene.set_paint("fill-opacity", json!(["interpolate", ["linear"], ["zoom"], 12, 0.2, 13, 0.4]));
    assert_eq!(scene.show(), 3 * 16);
    scene.set_view(View { zoom: 12.25, ..view() });
    assert_eq!(scene.show(), 3 * 16, "the opacity depends on the zoom");
    scene.set_paint("fill-color", json!(["interpolate", ["linear"], ["get", "key"], 0, "#f00", 400, "#00f"]));
    // Each parcel has its own color, and then a class again. Some indices stay the same.
    assert_eq!(scene.show(), 400 * 16 + 397 * 4);
    scene.set_paint("fill-color", json!(["step", ["get", "key"], "#f00", 200, "#00f"]));
    assert_eq!(scene.show(), 3 * 16 + 399 * 4);
    scene.set_paint("fill-color", json!("#123"));
    scene.set_paint("fill-opacity", json!(0.5));
    assert_eq!(scene.show(), 16 + 200 * 4, "one color and one class for all");
    scene.set_paint("fill-opacity", json!(0.6));
    assert_eq!(scene.show(), 16);
    assert_eq!(scene.show(), 0);
}

#[test]
fn feature_and_global_state_change_colors() {
    let features = parcels();
    let paint = json!({"fill-antialias":false,"fill-color":["case",["boolean",["feature-state","on"],false],"#f00",
        ["case",["==",["global-state","mode"],"dark"],"#111","#eee"]]});
    let mut r = Renderer::new(&style(&features, &paint, &json!({})), view()).unwrap();
    r.enable_feature_queries();
    let mut gpu = Gpu::default();
    let mut frame = |r: &mut Renderer| {
        gpu.apply(&r.gpu_frame().unwrap());
        gpu.written
    };
    frame(&mut r);
    r.set_feature_states_json(Some(r#"[{"source":"s","id":7,"state":{"on":true}}]"#)).unwrap();
    assert_eq!(frame(&mut r), 16);
    r.set_global_state_json(Some(r#"{"mode":"dark"}"#)).unwrap();
    assert_eq!(frame(&mut r), 399 * 16);
    assert_eq!(frame(&mut r), 0);
    r.clear_feature_states();
    assert_eq!(frame(&mut r), 16);
}

#[test]
fn state_keys_find_their_features() {
    let mut features = parcels();
    for (i, id) in [json!("7"), json!("07"), json!(1.5), json!(-3), json!(9007199254740993u64)].into_iter().enumerate()
    {
        features[20 + i]["id"] = id;
    }
    let paint =
        json!({"fill-antialias":false,"fill-color":["case",["boolean",["feature-state","on"],false],"#f00","#eee"]});
    let mut r = Renderer::new(&style(&features, &paint, &json!({})), view()).unwrap();
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame().unwrap());
    let on = json!({"on":true});
    // The number and the string 7 have the same key.
    for (id, slots) in
        [(json!(7), 2), (json!("07"), 1), (json!(1.5), 1), (json!(-3), 1), (json!(12), 1), (json!(5000), 0)]
    {
        for state in [json!([{"source":"s","id":id,"state":on}]), json!([])] {
            r.set_feature_states_json(Some(&state.to_string())).unwrap();
            gpu.apply(&r.gpu_frame().unwrap());
            assert_eq!(gpu.written, slots * 16, "{id}");
            let mut fresh = Renderer::new(&style(&features, &paint, &json!({})), view()).unwrap();
            fresh.set_feature_states_json(Some(&state.to_string())).unwrap();
            let mut expected = Gpu::default();
            expected.apply(&fresh.gpu_frame().unwrap());
            assert!(gpu.scene() == expected.scene());
        }
    }
}

#[test]
fn a_theme_changes_the_palette_only() {
    let ink = json!(["match", ["get", "kind"], 0, ["global-state", "ink"], "#999"]);
    let mut doc: J =
        serde_json::from_str(&style(&parcels(), &json!({"fill-antialias":false,"fill-color":ink}), &json!({})))
            .unwrap();
    doc["state"] = json!({"ink":{"default":"#f00"}});
    let mut r = Renderer::new(&doc.to_string(), view()).unwrap();
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame().unwrap());
    for (state, default, bytes) in [("#0f0", "#0f0", 16), ("null", "#f00", 16), ("null", "#f00", 0)] {
        let state = if state == "null" { J::Null } else { json!(state) };
        r.set_global_state_json(Some(&json!({"ink":state}).to_string())).unwrap();
        gpu.apply(&r.gpu_frame().unwrap());
        assert_eq!(gpu.written, bytes);
        doc["state"]["ink"]["default"] = json!(default);
        let mut expected = Gpu::default();
        expected.apply(&Renderer::new(&doc.to_string(), view()).unwrap().gpu_frame().unwrap());
        assert!(gpu.scene() == expected.scene());
    }
}

#[test]
fn a_failed_frame_loses_no_change() {
    let mut scene = Scene::new(json!({}));
    scene.edit(regular(210, place(210), 0.004, 4));
    scene.r.set_view(View { bearing: 30., ..view() });
    // The bucket is patched while preparing the frame that fails.
    assert!(matches!(scene.r.gpu_frame(), Err(Error::Unsupported(_))));
    scene.r.render().unwrap();
    scene.edit(regular(100, place(100), 0.004, 4));
    scene.r.set_view(view());
    assert_eq!(scene.show(), 2 * mesh_bytes(4));
}

#[test]
fn a_rebuilt_bucket_uploads_what_differs() {
    let mut scene = Scene::new(json!({"fill-sort-key":["-",0,["get","key"]]}));
    scene.edit(regular(210, place(210), 0.004, 4));
    assert_eq!(scene.show(), mesh_bytes(4), "sorted fills are always rebuilt");
    assert_eq!(scene.show(), 0);
}

#[test]
fn any_sequence_of_changes_matches_a_new_renderer() {
    let (mut state, mut small) = (0x2545_f491_4f6c_dd1du64, 0);
    let mut random = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 33) as usize % n
    };
    let mut scene = Scene::new(json!({}));
    for step in 0..150 {
        let mut structural = false;
        for _ in 0..1 + random(3) {
            match random(26) {
                0 => scene.set_paint("fill-opacity", json!([0.3, 0.5, 1.][random(3)])),
                1 => scene.set_paint("fill-translate", json!([random(3) * 5, 0])),
                2 => {
                    let dx = random(3) as f64 * 0.01;
                    scene.set_view(View { center: [0.044 + dx, 0.044], ..view() });
                }
                3 => {
                    scene.edit(regular(1000 + step, place(random(400)), 0.003, 4));
                    structural = true;
                }
                4 => {
                    let gone = scene.features.remove(random(scene.features.len()));
                    scene.r.update_geojson("s", &[], &[gone["id"].clone()]).unwrap();
                    structural = true;
                }
                22..=25 => {
                    let ids: Vec<usize> = (0..[1, 1, 3, 30][random(4)]).map(|_| random(400)).collect();
                    scene.select(&ids);
                }
                20 | 21 => {
                    let colors = [
                        paint()["fill-color"].clone(),
                        json!(["match", ["get", "kind"], 0, "#ff0", 1, "#0f0", "#00f"]),
                        json!(["match", ["get", "kind"], 1, "#f00", 0, "#0f0", "#00f"]),
                        json!(["step", ["get", "key"], "#f00", 200, "#00f"]),
                        json!(["interpolate", ["linear"], ["get", "key"], 0, "#f00", 400, "#00f"]),
                        json!("#0ff"),
                        json!(["case", ["boolean", ["feature-state", "on"], false], "#fff", "#00f"]),
                        json!([
                            "case",
                            ["boolean", ["feature-state", "on"], false],
                            "#fff",
                            ["==", ["get", "kind"], 1],
                            "#f00",
                            "#00f"
                        ]),
                    ];
                    scene.set_paint("fill-color", colors[random(8)].clone());
                }
                5 => {
                    let kept = scene.view;
                    scene.r.set_view(View { bearing: 20., ..kept });
                    scene.r.gpu_frame().unwrap_err();
                    scene.r.set_view(kept);
                }
                _ => {
                    let id = scene.features[random(scene.features.len())]["id"].as_u64().unwrap() as usize;
                    let at = place(if id < 400 { id } else { random(400) });
                    scene.edit(regular(id, at, 0.002 + random(4) as f64 * 0.001, 3 + random(6)));
                }
            }
        }
        let written = scene.show();
        small += usize::from(!structural && written > 0 && written < 2000);
    }
    assert!(small > 15, "{small} steps were small");
}
