use super::*;
use crate::View;
use std::collections::{BTreeMap, BTreeSet};

mod batches;
mod outlines;
mod projected;

#[test]
fn surface_uploads_batch_sparse_words_and_dense_runs() {
    let mut gpu = Gpu::default();
    let mut old = vec![[0; 4]; 960];
    let mut new = old.clone();
    for stage in 0..4 {
        for i in (0..200).step_by(10).chain((400..800).step_by(10)) {
            match stage {
                0 if i < 200 => new[i][3] = 1,
                1 => new[i][2] = 42,
                2 => new[i] = [2; 4],
                3 => new[i] = [0; 4],
                _ => {}
            }
        }
        let mut out = Writer::default();
        let rows = Arc::new(new.clone());
        out.update_surface(1, new.len(), &old, &rows, &rows);
        let creates = if stage == 0 { vec![json!({"mesh":1, "vertices":960*16})] } else { vec![] };
        let header = json!({"creates":creates, "writes":out.writes, "drops":[], "resizes":[], "grows":[]});
        gpu.apply(&out.finish(&header));
        let writes = header["writes"].as_array().unwrap();
        assert_eq!(writes.len(), [20, 1, 2, 2][stage]);
        if stage == 1 {
            assert_eq!(writes[0]["scatterEnd"], 791 * 16);
            assert_eq!(gpu.written, 60 * 8);
        }
        let expected: Vec<_> = new.as_flattened().iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(gpu.meshes[&1]["vertex"], expected);
        old.clone_from(&new);
    }
}

#[test]
fn interleaved_surface_uploads_keep_their_frame_and_vertex_offsets() {
    let rows = Arc::new(vec![[0; 4], [1, 2, 3, 4], [5, 6, 7, 8]]);
    let mut out = Writer::default();
    out.words(1, "index", 0, &[0]);
    out.surface(2, &rows, 1..2);
    out.surface(2, &rows, 2..3);
    // Images share the payload but have their own entries in the header.
    assert_eq!(out.len(), 36);
    let tex = crate::image::Texture::from_premultiplied(1, 1, vec![9_u32.to_le_bytes()], false);
    out.run(Run::Pixels(Pixels::Image(Arc::new(tex), 0).upload()));
    out.surface(3, &rows, 1..3);
    out.words(4, "index", 0, &[10]);
    assert_eq!(out.payload.len(), 8);
    assert_eq!(json!(out.writes[1]), json!({"mesh":2,"buffer":"vertex","offset":16,"start":4,"length":16}));
    assert_eq!(out.writes[2].start, 20);
    assert_eq!(out.writes[3].start, 40);
    assert_eq!(out.writes[4].start, 72);

    let frame = out.finish(&json!({})).to_bytes();
    assert_eq!(&frame[..8], b"\x04\0\0\0{}  ");
    let expected: Vec<_> = (0_u32..=9).chain(1..=8).chain([10]).flat_map(u32::to_le_bytes).collect();
    assert_eq!(frame[8..], expected);
}

#[test]
fn frame_parts_keep_grid_and_surface_allocations_and_order() {
    let mut out = Writer::default();
    let rows = Arc::new(vec![[0; 4], [1, 2, 3, 4]]);
    let grid = vec![[5, 6, 7, 8]];
    let row_ptr = rows[1].as_ptr();
    let grid_ptr = grid[0].as_ptr();
    out.surface(1, &rows, 1..2);
    out.owned_words(2, "vertex", 12, grid.into_flattened());
    out.words(3, "index", 0, &[9]);
    assert_eq!(json!(out.writes[1]), json!({"mesh":2,"buffer":"vertex","offset":48,"start":16,"length":16}));
    let frame = out.finish(&json!({}));
    drop(rows);
    let pointers: Vec<_> = frame
        .parts()
        .filter_map(|part| match part {
            GpuFramePart::Words(words) => Some(words.as_ptr()),
            GpuFramePart::Bytes(_) => None,
        })
        .collect();
    assert_eq!(pointers, [row_ptr, grid_ptr]);
    assert_eq!(&frame.to_bytes()[8..], (1_u32..=9).flat_map(u32::to_le_bytes).collect::<Vec<_>>());
}

#[test]
fn frame_keeps_only_the_uploaded_mip_slopes_and_elevations() {
    use crate::image::{Image, Texture};
    use crate::render::dem::{Dem, DemTile, SharedDem};

    fn send_sync<T: Send + Sync>() {}
    send_sync::<GpuFrame>();

    let img = Image { w: 8, h: 8, data: [128, 7, 15, 255].repeat(64) };
    let tex = Arc::new(Texture::new(&img, true));
    let dem = Dem::new(&img, "mapbox", [0.; 4]).unwrap();
    let tile = Rc::new(DemTile::new(Rc::new(SharedDem::new(dem)), vec![]));
    let pointers = [
        tex.mip_level(1).px.as_flattened().as_ptr(),
        tile.slopes(4., false).mip_level(0).px.as_flattened().as_ptr(),
        tile.elevations().rows().2.as_flattened().as_ptr(),
    ];
    let mut out = Writer::default();
    for pixels in [Pixels::Image(tex, 1), Pixels::Slopes(tile.clone(), 4., false), Pixels::Heights(tile)] {
        out.run(Run::Pixels(pixels.upload()));
    }
    assert!(out.payload.is_empty());
    assert_eq!(out.len(), (4 * 4 + 10 * 10 + 12 * 12) * 4);
    let frame = out.finish(&json!({}));
    let mut rows = frame.parts().skip(1).filter_map(|part| match part {
        GpuFramePart::Bytes(bytes) if !bytes.is_empty() => Some(bytes),
        _ => None,
    });
    for (ptr, side) in pointers.into_iter().zip([4, 10, 12]) {
        let bytes = rows.next().unwrap();
        assert_eq!(bytes.as_ptr(), ptr);
        assert_eq!(bytes.len(), side * side * 4);
    }
    assert!(rows.next().is_none());
}

#[test]
fn globe_transition_splits_marks_without_changing_the_original_placement() {
    use crate::render::globe::GlobeCamera;
    let view = View { center: [45., 0.], zoom: 2., ..view() };
    let camera = GlobeCamera::new(&view, &Warp::new_globe(&view, 0.5).0);
    let mut numbers = camera.numbers(&render::dummy_tile(), [0.; 2]);
    let turn = [0., 1.];
    let place = [1., 1., 0., 0.];
    let mut draw = Draw::Label {
        mesh: 1,
        kind: "label",
        pieces: [[0, 1]],
        clip: [0, 0, 512, 512],
        to_screen: place,
        mark: 0,
        upright: true,
        globe: Some(Numbers::boxed(numbers)),
        turn: Some(turn),
        label: header::Label { sheet: None, gamma: 1., linear: true, halo: false, fill: true, axes: None },
    };
    let other = draw.other_side(&camera).unwrap();
    GlobeCamera::is_mark(&mut numbers);
    assert_eq!(json!(draw)["globe"], json!(numbers.as_slice()));
    assert_eq!(json!(draw)["toScreen"], json!(place));
    let mut shifted = place;
    assert!(camera.other_side(&mut numbers, turn, &mut shifted));
    assert_eq!(json!(other)["globe"], json!(numbers.as_slice()));
    assert_eq!(json!(other)["toScreen"], json!(shifted));
}

/// Stands in for the executor: buffers by mesh, and the last header.
#[derive(Default)]
struct Gpu {
    meshes: BTreeMap<u64, BTreeMap<String, Vec<u8>>>,
    index16: BTreeSet<u64>,
    modes: BTreeMap<u64, Vec<u32>>,
    packed: BTreeMap<u64, Vec<bool>>,
    header: J,
    written: usize,
}

/// The vertices of a triangle or of an edge without their slot, and its shades.
type Triangle = ([Vec<u32>; 3], Vec<u8>);

impl Gpu {
    fn apply(&mut self, frame: &GpuFrame) {
        let frame = &frame.to_bytes();
        let n = u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize;
        let header: J = serde_json::from_slice(&frame[4..4 + n]).unwrap();
        let payload = &frame[4 + n..];
        for c in header["creates"].as_array().unwrap() {
            let bytes = |size: &J| vec![0; size.as_u64().unwrap() as usize];
            if let Some(size) = c.get("vertices") {
                let mesh = BTreeMap::from([("vertex".into(), bytes(size))]);
                assert!(self.meshes.insert(c["mesh"].as_u64().unwrap(), mesh).is_none());
                continue;
            }
            if let Some(sizes) = c.get("sheet").or(c.get("label")).and_then(J::as_object) {
                let mesh = sizes.iter().map(|(k, size)| (k.clone(), bytes(size))).collect();
                assert!(self.meshes.insert(c["mesh"].as_u64().unwrap(), mesh).is_none());
                continue;
            }
            let id = c["mesh"].as_u64().unwrap();
            let mut mesh = BTreeMap::from(["vertex", "index"].map(|k| (k.to_string(), bytes(&c[k]))));
            let modes: Vec<u32> = c
                .get("modes")
                .and_then(J::as_array)
                .map(|a| a.iter().map(|m| m.as_u64().unwrap() as u32).collect())
                .unwrap_or_else(|| vec![0; c["shades"].as_array().unwrap().len()]);
            for (k, size) in c["shades"].as_array().unwrap().iter().enumerate() {
                if modes[k] == CLASS_INDEXED {
                    mesh.insert(CLASS[k].into(), bytes(&c["class"]));
                }
                mesh.insert(SHADE[k].into(), bytes(size));
            }
            if c.get("index16").and_then(J::as_bool).unwrap_or(false) {
                self.index16.insert(id);
            }
            if let Some(packed) = c.get("packed") {
                self.packed.insert(id, serde_json::from_value(packed.clone()).unwrap());
            }
            self.modes.insert(id, modes);
            assert!(self.meshes.insert(id, mesh).is_none());
        }
        for g in header["grows"].as_array().unwrap() {
            let mesh = self.meshes.get_mut(&g["mesh"].as_u64().unwrap()).unwrap();
            for (k, size) in g["sheet"].as_object().unwrap() {
                let buffer = mesh.get_mut(k).unwrap();
                assert!(buffer.len() <= size.as_u64().unwrap() as usize);
                buffer.resize(size.as_u64().unwrap() as usize, 0);
            }
        }
        for r in header["resizes"].as_array().unwrap() {
            let id = r["mesh"].as_u64().unwrap();
            let k = r["channel"].as_u64().unwrap() as usize;
            let mesh = self.meshes.get_mut(&id).unwrap();
            if let Some(size) = r.get("size").and_then(J::as_u64) {
                *mesh.get_mut(SHADE[k]).unwrap() = vec![0; size as usize];
                self.packed.get_mut(&id).unwrap()[k] = r["packed"].as_bool().unwrap();
            }
            if let Some(mode) = r.get("classMode").and_then(J::as_u64) {
                let mode = mode as u32;
                self.modes.get_mut(&id).unwrap()[k] = mode;
                if mode == CLASS_INDEXED {
                    mesh.insert(CLASS[k].into(), vec![0; r["classSize"].as_u64().unwrap() as usize]);
                } else {
                    mesh.remove(CLASS[k]);
                }
            }
        }
        for w in header["writes"].as_array().unwrap() {
            let [offset, start, length] = ["offset", "start", "length"].map(|k| w[k].as_u64().unwrap() as usize);
            let mesh = self.meshes.get_mut(&w["mesh"].as_u64().unwrap()).unwrap();
            let dest = mesh.get_mut(w["buffer"].as_str().unwrap()).unwrap();
            let data = &payload[start..start + length];
            if let Some(end) = w["scatterEnd"].as_u64() {
                let mut previous = offset;
                assert_eq!(length % 8, 0);
                for pair in data.as_chunks::<8>().0 {
                    let at = u32::from_le_bytes(pair[..4].try_into().unwrap()) as usize * 4;
                    assert!(at >= previous && at + 4 <= end as usize);
                    dest[at..at + 4].copy_from_slice(&pair[4..]);
                    previous = at + 4;
                }
            } else {
                dest[offset..offset + length].copy_from_slice(data);
            }
        }
        for id in header["drops"].as_array().unwrap() {
            let id = id.as_u64().unwrap();
            self.meshes.remove(&id).unwrap();
            self.index16.remove(&id);
            self.modes.remove(&id);
            self.packed.remove(&id);
        }
        self.written = payload.len();
        self.header = header;
    }

    /// What each draw shows, whatever the room between features.
    fn scene(&self) -> Vec<(J, J, Vec<Triangle>)> {
        let draws = self.header["draws"].as_array().unwrap();
        let used = draws
            .iter()
            .flat_map(|d| [&d["mesh"], &d["label"]["sheet"], &d["sheet"], &d["pattern"]["mesh"]])
            .filter_map(J::as_u64);
        let held: BTreeSet<u64> = self.meshes.iter().filter(|(_, m)| !m.contains_key("quads")).map(|m| *m.0).collect();
        let used: BTreeSet<u64> = used.collect();
        assert!(used.is_superset(&held) && self.meshes.len() <= held.len() + 1, "no mesh leaks");
        let word = |b: &[u8], i: usize| -> [u8; 4] { b[i * 4..i * 4 + 4].try_into().unwrap() };
        let at = |d: &J| json!([d["toScreen"], d["turn"], d["owner"]]);
        // What is in the sheet instead of where it is.
        let texels = |d: &J, at: f64, words: usize| -> Vec<u8> {
            let Some(sheet) = d["sheet"].as_u64().filter(|_| words > 0) else { return Vec::new() };
            self.meshes[&sheet]["texels"][at as usize * 4..][..words * 4].to_vec()
        };
        let dash = |d: &J, dash: &[f64]| texels(d, dash[0], dash[1].abs() as usize * 64);
        let image = |d: &J, image: &[f64]| {
            let [w, h] = [image[1] as usize % 4096, image[1] as usize / 4096];
            texels(d, image[0], if w > 0 { (w + 2) * (h + 2) } else { 0 })
        };
        let floats = |b: &[u8]| -> Vec<f64> { (0..4).map(|i| f32::from_le_bytes(word(b, i)).into()).collect() };
        let draw = |d: &J| {
            if d["kind"] == "sheets" || d["kind"] == "world" {
                let color: Vec<f64> = serde_json::from_value(d["color"].clone()).unwrap();
                let pixels = if d["kind"] == "sheets" { image(d, &color) } else { Vec::new() };
                let what = json!([at(d), color[1], color[2], color[3], d["repeat"]]);
                return (d["clip"].clone(), what, vec![([vec![], vec![], vec![]], pixels)]);
            }
            if d["kind"] == "background" {
                return (d["clip"].clone(), at(d), vec![]);
            }
            let mesh_id = d["mesh"].as_u64().unwrap();
            let mesh = &self.meshes[&mesh_id];
            let is_index16 = self.index16.contains(&mesh_id);
            let read_index = |buf: &[u8], i: usize| -> usize {
                if is_index16 {
                    u16::from_le_bytes(buf[i * 2..i * 2 + 2].try_into().unwrap()) as usize
                } else {
                    u32::from_le_bytes(word(buf, i)) as usize
                }
            };
            let class_idx = |k: usize, slot: usize| -> usize {
                match self.modes.get(&mesh_id).and_then(|m| m.get(k).copied()).unwrap_or(CLASS_INDEXED) {
                    CLASS_SHARED => 0,
                    CLASS_DIRECT => slot,
                    _ => u32::from_le_bytes(word(&mesh[CLASS[k]], slot)) as usize,
                }
            };
            let kind_str = d["kind"].as_str().unwrap();
            let shade_stride = |k: usize| if self.packed[&mesh_id][k] { 4 } else { 16 };
            let (stride, channels) = match kind_str {
                "heatmap" => {
                    return (d["clip"].clone(), J::Null, vec![([vec![], vec![], vec![]], mesh["vertex"].clone())]);
                }
                "line" => (4, 2),
                "dash" | "linePattern" => (6, 3),
                "gradient" => (8, 3),
                "fillPattern" => (3, if mesh.contains_key(SHADE[2]) { 3 } else { 2 }),
                _ => (3, 1),
            };
            let pieces: Vec<[usize; 2]> = serde_json::from_value(d["pieces"].clone()).unwrap();
            if !d["grid"].is_null() {
                let visible = pieces.iter().flat_map(|&[first, count]| (first / 3)..(first + count) / 3);
                let triangles = visible.map(|tri| {
                    let points = [0, 1, 2].map(|k| {
                        let i = read_index(&mesh["index"], tri * 3 + k);
                        [0, 1, 2, 3].map(|j| u32::from_le_bytes(word(&mesh["vertex"], 4 * i + j))).to_vec()
                    });
                    (points, Vec::new())
                });
                return (d["clip"].clone(), d["grid"].clone(), triangles.collect());
            }
            if d["kind"] == "circle" || d["kind"] == "extrusion" || d["kind"] == "terrain" || d["kind"] == "effects" {
                let row = match d["kind"].as_str().unwrap() {
                    "circle" => 32,
                    "extrusion" if !d["globe"].is_null() => 24,
                    _ => 16,
                };
                let used = pieces[0][1] * row;
                assert!(used <= mesh["vertex"].len(), "used={used} > vertex.len={}", mesh["vertex"].len());
                let camera = json!([d["rotation"], d["perspective"], d["heights"], d["sun"], d["light"]]);
                let mut shown = vec![([vec![], vec![], vec![]], mesh["vertex"][..used].to_vec())];
                let pattern = &d["pattern"];
                if let Some(id) = pattern["mesh"].as_u64() {
                    let records = &self.meshes[&id]["vertex"];
                    // On a globe, the place of the pattern is in the first two.
                    let first = if d["globe"].is_null() { 0 } else { 2 };
                    shown.push(([vec![], vec![], vec![]], records[..first * 16].to_vec()));
                    // A record for each face, with the pixels instead of where they are.
                    shown.extend((first..first + pieces[0][1] / 3).map(|i| {
                        let record = [0, 1, 2, 3].map(|k| u32::from_le_bytes(word(records, i * 4 + k)));
                        let pixels = image(d, &[record[0].into(), (record[1] & 0xff_ffff).into()]);
                        ([record[1..].to_vec(), vec![], vec![]], pixels)
                    }));
                }
                let place = json!([camera, pattern["corner"], pattern["along"], pattern["rise"]]);
                return (d["clip"].clone(), place, shown);
            }
            if d["kind"] == "point" || d["kind"] == "kernel" {
                let circles = pieces.iter().flat_map(|&[first, count]| first..first + count);
                let circles = circles.filter_map(|v| {
                    let [x, y, flags] = [0, 1, 2].map(|i| u32::from_le_bytes(word(&mesh["vertex"], v * 3 + i)));
                    let shade = |k: usize| {
                        let slot = (flags & 0x3fff_ffff) as usize;
                        let class = class_idx(k, slot);
                        let stride = shade_stride(k);
                        mesh[SHADE[k]][class * stride..][..stride].iter().copied()
                    };
                    let shades = (0..3).filter(|k| mesh.contains_key(SHADE[*k])).flat_map(shade).collect();
                    (flags >> 31 == 1).then(|| ([vec![x, y], vec![], vec![]], shades))
                });
                return (d["clip"].clone(), at(d), circles.collect());
            }
            if d["kind"] == "label" {
                let read = |b: &[u8], at: usize, n: usize| -> Vec<u32> {
                    (at * n..(at + 1) * n).map(|i| u32::from_le_bytes(word(b, i))).collect()
                };
                let sheet = &self.meshes[&d["label"]["sheet"].as_u64().unwrap()];
                let quads = (0..pieces[0][1]).map(|i| {
                    let at = read(&mesh["instance"], i, 2);
                    let mut quad = read(&sheet["quads"], at[0] as usize, 14);
                    // The pixels themselves instead of where they are.
                    let (size, texels) =
                        ((quad[10] & 0xffff) * (quad[10] >> 16), std::mem::take(&mut quad[9]) as usize);
                    let words = if quad[11] == 0 { size.div_ceil(4) } else { size } as usize;
                    quad.extend((texels..texels + words).map(|i| u32::from_le_bytes(word(&sheet["texels"], i))));
                    let mut record = read(&mesh["record"], (at[1] & 0x1fff_ffff) as usize, 6);
                    quad.push(at[1] >> 29);
                    let paint = read(&mesh["paint"], std::mem::take(&mut record[3]) as usize, 6);
                    ([quad, record, paint], Vec::new())
                });
                let mut label = d["label"].clone();
                label["sheet"] = J::Null;
                return (d["clip"].clone(), json!([d["toScreen"], label]), quads.collect());
            }
            let [vertex, index] = ["vertex", "index"].map(|k| &mesh[k]);
            if d["kind"] == "outline" || d["kind"] == "outlinePattern" {
                // The interior has shown the images.
                let k = usize::from(mesh.contains_key(SHADE[1 + usize::from(d["kind"] == "outlinePattern")]));
                let read = |v: usize| [0, 1, 2].map(|i| u32::from_le_bytes(word(vertex, v * 3 + i)));
                let edges = pieces.iter().flat_map(|&[first, count]| first..first + count);
                let edges = edges.map(|v| (v, read(v))).filter(|(_, [.., flags])| flags >> 31 == 1);
                let edges = edges.map(|(v, [x, y, flags])| {
                    let [xx, yy, next] = read(v + 1);
                    assert_eq!(next & 0x3fff_ffff, flags & 0x3fff_ffff, "an edge stays within its slot");
                    let slot = (flags & 0x3fff_ffff) as usize;
                    let class = class_idx(k, slot);
                    let stride = shade_stride(k);
                    ([vec![x, y], vec![xx, yy], vec![]], mesh[SHADE[k]][class * stride..][..stride].to_vec())
                });
                return (d["clip"].clone(), json!([d["toScreen"], d["mark"]]), edges.collect());
            }
            let triangles = pieces.iter().flat_map(|&[first, count]| (first / 3)..(first + count) / 3);
            let corner = |i: usize| {
                let v = read_index(index, i) * stride;
                let mut words: Vec<u32> = (v..v + stride).map(|i| u32::from_le_bytes(word(vertex, i))).collect();
                let slot = words[stride - 1] & 0x3fff_ffff;
                words[stride - 1] &= !0x3fff_ffff;
                (words, slot as usize)
            };
            let triangles = triangles.filter_map(|t| {
                let c = [0, 1, 2].map(|k| corner(t * 3 + k));
                assert!(c.iter().all(|(_, slot)| *slot == c[0].1), "a triangle stays within its slot");
                (c[0].0 != c[1].0 || c[1].0 != c[2].0).then(|| {
                    let shade = |k: usize| {
                        let class = class_idx(k, c[0].1);
                        let stride = shade_stride(k);
                        let shade = &mesh[SHADE[k]][class * stride..][..stride];
                        if stride == 4 {
                            return shade.to_vec();
                        }
                        let own = floats(shade);
                        let place = match kind_str {
                            "fillPattern" if k == channels - 1 => Some((0, image(d, &own))),
                            "linePattern" if k == 0 => Some((0, image(d, &own))),
                            "dash" | "gradient" if k == 2 && own[2] != 0. => Some((4, dash(d, &own[1..]))),
                            _ => None,
                        };
                        let mut shade = shade.to_vec();
                        if let Some((at, pixels)) = place {
                            shade[at..at + 4].fill(0);
                            shade.extend(pixels);
                        }
                        shade
                    };
                    let shades = (0..channels).flat_map(shade).collect();
                    (c.map(|c| c.0), shades)
                })
            });
            let mut repeat = d["repeat"].clone();
            let numbers = |v: &J| serde_json::from_value::<Vec<f64>>(v.clone()).ok();
            if let Some(all) = numbers(&repeat["dash"]) {
                repeat["dash"][0] = json!(dash(d, &all));
            }
            let triangles: Vec<Triangle> = triangles.collect();
            if let Some(ramp) = numbers(&repeat["gradient"]) {
                let rows = triangles.iter().flat_map(|t| &t.0).map(|v| v[6]).filter(|row| *row != u32::MAX).max();
                repeat["gradient"][0] =
                    json!(texels(d, ramp[0], rows.map_or(0, |n| n as usize + 1) * ramp[1] as usize));
            }
            (d["clip"].clone(), json!([d["toScreen"], d["mark"], repeat]), triangles)
        };
        draws.iter().map(draw).collect()
    }
}

fn parcel(id: usize, ring: &[[f64; 2]]) -> J {
    let ring: Vec<_> = ring.iter().chain(&ring[..1]).collect();
    json!({"type":"Feature","id":id,"properties":{"key":id,"kind":id % 3},
        "geometry":{"type":"Polygon","coordinates":[ring]}})
}

/// The boundary of a parcel, along which a gradient can run.
fn path(mut feature: J) -> J {
    if feature["geometry"]["type"] == "Polygon" {
        feature["geometry"] = json!({"type":"LineString","coordinates":feature["geometry"]["coordinates"][0]});
    }
    feature
}

/// A regular polygon.
fn regular(id: usize, [x, y]: [f64; 2], r: f64, corners: usize) -> J {
    let angle = |i: usize| i as f64 / corners as f64 * std::f64::consts::TAU;
    parcel(id, &(0..corners).map(|i| [x + r * angle(i).cos(), y + r * angle(i).sin()]).collect::<Vec<_>>())
}

/// Bytes of a vertex of a fill.
const VERTEX: usize = 12;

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

fn fill(paint: &J, layout: &J) -> J {
    json!({"id":"parcels","type":"fill","source":"s","layout":layout,"paint":paint})
}

fn line() -> J {
    json!({"id":"lines","type":"line","source":"s","layout":{"line-join":"round"},"paint":{"line-width":4,
        "line-opacity":0.5,"line-color":["match",["get","kind"],0,"#800","#008"]}})
}

fn style(features: &[J], paint: &J, layout: &J) -> String {
    document(features, &[fill(paint, layout)])
}

fn document(features: &[J], layers: &[J]) -> String {
    let graded = layers.iter().any(|l| l["id"] == "graded");
    let features: Vec<_> = features.iter().map(|f| if graded { path(f.clone()) } else { f.clone() }).collect();
    let background = json!({"id":"bg","type":"background","paint":{"background-color":"#fff"}});
    let layers: Vec<_> = [&background].into_iter().chain(layers).collect();
    json!({"version":8,"glyphs":"/{fontstack}/{range}","sources":{"s":{"type":"geojson","lineMetrics":graded,"data":{"type":"FeatureCollection","features":features}}},
        "layers":layers})
    .to_string()
}

fn view() -> View {
    View { center: [0.044, 0.044], zoom: 12., width: 512, height: 512, tiled: false, ..View::tile(0, 0, 0, 512) }
}

/// Images for patterns.
const IMAGES: [(&str, usize, usize, bool); 3] = [("hatch", 6, 4, false), ("cross", 5, 9, false), ("shape", 8, 8, true)];

/// A renderer that has the glyphs and images of the labels.
fn renderer(features: &[J], layers: &[J], view: View) -> Renderer {
    let mut r = Renderer::new(&document(features, layers), view).unwrap();
    for (name, w, h, sdf) in IMAGES {
        let pixels: Vec<u8> = (0..w * h).flat_map(|i| [(i * 7 % 200) as u8, 0, 40, 255 - (i % 5 * 20) as u8]).collect();
        r.add_image_rgba(name, &pixels, [w, h], &json!({"sdf":sdf}).to_string()).unwrap();
    }
    if layers.iter().any(|l| l["type"] == "symbol") {
        let options = |sdf: bool| json!({"sdf":sdf}).to_string();
        let pixels = |k: usize| (0..8 * 8 * 4).map(|i| (i * k % 251) as u8).collect::<Vec<_>>();
        r.add_image_rgba("dot", &pixels(7), [8, 8], &options(false)).unwrap();
        r.add_image_rgba("mark", &pixels(5), [8, 8], &options(true)).unwrap();
        for need in r.needs() {
            let glyphs =
                crate::camera::synthetic_glyph_range(&"AB0123456789".chars().collect::<Vec<_>>(), 8, 10, 10, 9);
            r.provide(&need.url, Some(&glyphs));
        }
        assert!(r.needs().is_empty());
    }
    r
}

struct Scene {
    features: Vec<J>,
    layers: Vec<J>,
    states: J,
    view: View,
    r: Renderer,
    gpu: Gpu,
    /// Indexes to ask later, with the hits of their own frame. `None` asks at once.
    later: Option<Vec<(Box<FeatureIndex>, Vec<Vec<J>>)>>,
    shown: usize,
}

/// The hits at a grid of points.
fn hits(r: &mut Renderer, mut index: Box<FeatureIndex>) -> Vec<Vec<J>> {
    if index.awaits_hits() {
        r.settle_hits();
    }
    index.complete();
    // A box finds all buildings in it, and a point only the nearest one.
    let point = |x: usize, y: usize| {
        let at = |d| index.query_json(&json!({"bounds":[x, y, x + d, y + d]}).to_string()).unwrap();
        [1, 0].map(|d| crate::query::hits_without_index(&at(d))).concat()
    };
    (0..512).step_by(24).flat_map(|x| (0..512).step_by(24).map(move |y| (x, y))).map(|(x, y)| point(x, y)).collect()
}

#[track_caller]
fn assert_hits(r: &mut Renderer, index: Box<FeatureIndex>, expected: &[Vec<J>]) {
    for (i, (actual, expected)) in hits(r, index).iter().zip(expected).enumerate() {
        assert_eq!(actual, expected, "hits at point {i}");
    }
}

impl Scene {
    fn new(layout: J) -> Self {
        Self::with(vec![fill(&paint(), &layout)])
    }

    fn with(layers: Vec<J>) -> Self {
        let features = parcels();
        let r = renderer(&features, &layers, view());
        let mut scene =
            Self { features, layers, states: json!([]), view: view(), r, gpu: Gpu::default(), later: None, shown: 0 };
        scene.r.enable_feature_queries();
        // Tiles record where their features come from once a source has been edited.
        scene.edit(scene.features[0].clone());
        scene.show();
        scene
    }

    fn edit(&mut self, feature: J) {
        let graded = self.layers.iter().any(|l| l["id"] == "graded");
        let shape = if graded { path(feature.clone()) } else { feature.clone() };
        self.r.update_geojson("s", &[shape], &[]).unwrap();
        let id = &feature["id"];
        match self.features.iter_mut().find(|f| f["id"] == *id) {
            Some(old) => *old = feature,
            None => self.features.push(feature),
        }
    }

    fn remove(&mut self, id: usize) {
        self.features.retain(|f| f["id"] != id);
        self.r.update_geojson("s", &[], &[json!(id)]).unwrap();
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

    /// Edit the layer whose type starts the name.
    fn set_paint(&mut self, name: &str, value: J) {
        let ty = match name.split('-').next().unwrap() {
            "text" | "icon" => "symbol",
            "fill" if name.starts_with("fill-extrusion") => "fill-extrusion",
            ty => ty,
        };
        let layer = self.layers.iter_mut().find(|l| l["type"] == ty).unwrap();
        layer["paint"][name] = value.clone();
        let id = layer["id"].clone();
        self.r
            .apply_layer_edits_json(&json!([{"type":"paint","id":id,"property":name,"value":value}]).to_string())
            .unwrap();
    }

    /// Prepare a frame, compare it with a new renderer, and return the size of its uploads.
    #[track_caller]
    fn show(&mut self) -> usize {
        self.gpu.apply(&self.r.gpu_frame().unwrap());
        let mut fresh = renderer(&self.features, &self.layers, self.view);
        fresh.enable_feature_queries();
        fresh.hide_marks_behind_buildings(self.r.gpu.hides_marks);
        fresh.set_feature_states_json(Some(&self.states.to_string())).unwrap();
        let mut expected = Gpu::default();
        expected.apply(&fresh.gpu_frame().unwrap());
        assert!(self.gpu.scene() == expected.scene(), "triangles or colors differ");
        assert_eq!(self.gpu.header["covers"], expected.header["covers"]);
        assert_eq!(self.gpu.header["skipped"], expected.header["skipped"]);
        assert_eq!(self.gpu.header["groups"], expected.header["groups"]);
        let index = self.r.take_feature_index().unwrap();
        let expected = fresh.take_feature_index().unwrap();
        let expected = hits(&mut fresh, expected);
        self.shown += 1;
        match &mut self.later {
            // Hold some indexes for a few changes, and free others without asking.
            Some(later) if self.shown % 3 == 1 => later.push((index, expected)),
            Some(_) if self.shown % 3 == 2 => {}
            _ => assert_hits(&mut self.r, index, &expected),
        }
        if self.later.as_ref().is_some_and(|l| l.len() > 1) {
            self.ask_first();
        }
        self.gpu.written
    }

    #[track_caller]
    fn ask_first(&mut self) {
        let (index, expected) = self.later.as_mut().unwrap().remove(0);
        assert_hits(&mut self.r, index, &expected);
    }

    /// Buildings hide the marks behind them.
    fn hide(mut self) -> Self {
        self.r.hide_marks_behind_buildings(true);
        self.show();
        self
    }

    fn defer(mut self) -> Self {
        self.r.defer_feature_hits();
        self.later = Some(Vec::new());
        self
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
    let fresh = document(&scene.features, &scene.layers);
    assert!(cpu == Renderer::new(&fresh, view()).unwrap().render().unwrap());
}

#[test]
fn a_feature_that_outgrows_its_place_gets_room_for_the_next_edit() {
    let mut scene = Scene::new(json!({}));
    let edit = |scene: &mut Scene, corners| {
        scene.edit(regular(210, place(210), 0.004, corners));
        scene.show()
    };
    assert_eq!(edit(&mut scene, 3), 5 * VERTEX + 24, "the last vertex and the second triangle are cleared");
    // It moves behind the others, with room for two hexagons: 14 vertices and 24 indices.
    assert_eq!(edit(&mut scene, 6), 14 * VERTEX + 24 * 4);
    for corners in [7, 9, 10, 5] {
        assert_eq!(edit(&mut scene, corners), 14 * VERTEX + 24 * 4);
    }
    // A tile in too many pieces moves to a new mesh, where the feature keeps its room.
    let mut whole = 0;
    for id in (0..140).step_by(2) {
        scene.edit(regular(id, place(id), 0.004, 5));
        whole += usize::from(scene.show() > 400 * mesh_bytes(4));
    }
    assert_eq!(whole, 1);
    assert_eq!(edit(&mut scene, 10), 14 * VERTEX + 24 * 4);
}

#[test]
fn added_and_removed_features_leave_the_others_in_the_buffers() {
    let mut scene = Scene::new(json!({}));
    let all = scene.features.len();
    for id in 1000..1010 {
        scene.edit(regular(id, place(id - 900), 0.004, 4));
        // Its triangles with room to grow, and the classes of all features.
        assert!(scene.show() <= 2 * mesh_bytes(4) + (all + 10) * 4 + 64);
        assert_eq!(scene.gpu.header["draws"][0]["pieces"].as_array().unwrap().len(), 1);
    }
    for id in [3, 1004, 210] {
        scene.remove(id);
        assert!(scene.show() <= 2 * mesh_bytes(4) + 4);
    }
    // Put back, they come last.
    scene.edit(regular(210, place(210), 0.004, 4));
    assert!(scene.show() <= 2 * mesh_bytes(4) + (all + 11) * 4 + 64);
    // Values of their own, instead of classes.
    scene.set_paint("fill-color", json!(["interpolate", ["linear"], ["get", "key"], 0, "#f00", 400, "#00f"]));
    scene.show();
    scene.edit(regular(1010, place(77), 0.004, 4));
    assert!(scene.show() <= 2 * mesh_bytes(4) + (all + 12) * 16 + 64);
    scene.edit(regular(1010, place(78), 0.004, 4));
    assert!(scene.show() <= 2 * mesh_bytes(4) + 16);
}

#[test]
fn features_that_move_together_and_then_alone_match_a_new_renderer() {
    // More than a small delta of hits holds, and as many as a tile replaces or more.
    for (layers, ids, counts) in [(both(), 0, [300, 300, 1, 2]), (vec![circle()], 1000, [600, 1100, 1, 600])] {
        let mut scene = if ids == 0 { Scene::with(layers) } else { dots(circle()) };
        for (step, count) in counts.into_iter().enumerate() {
            let shifted = |id: usize| {
                let [x, y] = if ids == 0 { place(id) } else { [(id % 40) as f64 * 0.002 - 0.04, 0.02] };
                [x + 0.0005 * (step + 1) as f64, y]
            };
            let moved: Vec<J> = (ids..ids + count)
                .map(|id| if ids == 0 { regular(id, shifted(id), 0.003, 4) } else { point(id, shifted(id)) })
                .collect();
            scene.r.update_geojson("s", &moved, &[]).unwrap();
            for f in moved {
                let at = scene.features.iter().position(|old| old["id"] == f["id"]).unwrap();
                scene.features[at] = f;
            }
            scene.show();
        }
    }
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
    // Direct mode needs no class buffer upload.
    assert_eq!(scene.show(), 400 * 16);
    scene.set_paint("fill-color", json!(["step", ["get", "key"], "#f00", 200, "#00f"]));
    assert_eq!(scene.show(), 3 * 16 + 400 * 4);
    scene.set_paint("fill-color", json!("#123"));
    scene.set_paint("fill-opacity", json!(0.5));
    assert_eq!(scene.show(), 16, "shared mode drops the class buffer and uploads one color");
    scene.set_paint("fill-opacity", json!(0.6));
    assert_eq!(scene.show(), 16);
    assert_eq!(scene.show(), 0);
}

#[test]
fn a_single_translucent_slot_promotes_the_palette_and_preserves_coverage_precision() {
    let paint = json!({"fill-antialias":false,"fill-color":"red",
        "fill-opacity":["case",["boolean",["feature-state","dim"],false],0.125,1]});
    let mut r = Renderer::new(&style(&parcels(), &paint, &json!({})), view()).unwrap();
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame().unwrap());
    let id = gpu.header["creates"][0]["mesh"].as_u64().unwrap();
    assert!(gpu.packed[&id][0]);
    r.set_feature_states_json(Some(r#"[{"source":"s","id":7,"state":{"dim":true}}]"#)).unwrap();
    gpu.apply(&r.gpu_frame().unwrap());
    assert!(!gpu.packed[&id][0]);
    assert!(gpu.meshes[&id]["shade0"].as_chunks::<16>().0.iter().any(|s| s[12..] == 0.125_f32.to_le_bytes()));
    r.clear_feature_states();
    gpu.apply(&r.gpu_frame().unwrap());
    assert!(gpu.packed[&id][0]);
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
    assert_eq!(frame(&mut r), 4);
    r.set_global_state_json(Some(r#"{"mode":"dark"}"#)).unwrap();
    assert_eq!(frame(&mut r), 399 * 4);
    assert_eq!(frame(&mut r), 0);
    r.clear_feature_states();
    assert_eq!(frame(&mut r), 4);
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
            assert_eq!(gpu.written, slots * 4, "{id}");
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
    for (state, default, bytes) in [("#0f0", "#0f0", 4), ("null", "#f00", 4), ("null", "#f00", 0)] {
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
    assert!(matches!(scene.r.gpu_frame_at_pitch(86.), Err(Error::Unsupported(_))));
    scene.r.render().unwrap();
    scene.edit(regular(100, place(100), 0.004, 4));
    scene.r.set_view(view());
    assert_eq!(scene.show(), 2 * mesh_bytes(4));
}

/// What another executor needs after the first one is lost.
#[test]
fn a_reset_makes_the_next_frame_complete() {
    let line = json!({"id":"edges","type":"line","source":"s","paint":{"line-width":3}});
    let layers = [fill(&json!({"fill-color":"#a00"}), &json!({})), line, circle(), labels().remove(1)];
    let features = parcels();
    let mut r = renderer(&features, &layers, view());
    r.enable_feature_queries();
    let mut first = Gpu::default();
    first.apply(&r.gpu_frame().unwrap());
    let shown = r.take_feature_index().unwrap();
    first.apply(&r.gpu_frame().unwrap());
    assert_eq!(first.written, 0, "nothing changed");

    r.reset_gpu();
    let mut second = Gpu::default();
    second.apply(&r.gpu_frame().unwrap());
    let mut fresh = renderer(&features, &layers, view());
    fresh.enable_feature_queries();
    let mut expected = Gpu::default();
    expected.apply(&fresh.gpu_frame().unwrap());
    assert!(second.written > 0);
    assert_eq!(second.written, expected.written);
    assert_eq!(second.meshes, expected.meshes);

    // The hits on screen still answer, like those of the new frame.
    let index = fresh.take_feature_index().unwrap();
    let expected = hits(&mut fresh, index);
    assert_hits(&mut r, shown, &expected);
    let index = r.take_feature_index().unwrap();
    assert_hits(&mut r, index, &expected);
}

#[test]
fn a_rebuilt_bucket_uploads_what_differs() {
    let mut scene = Scene::new(json!({"fill-sort-key":["-",0,["get","key"]]}));
    scene.edit(regular(210, place(210), 0.004, 4));
    assert_eq!(scene.show(), mesh_bytes(4), "sorted fills are always rebuilt");
    assert_eq!(scene.show(), 0);
}

/// The size of the writes to each buffer of the last frame.
fn written(scene: &Scene) -> BTreeMap<String, u64> {
    let mut sizes = BTreeMap::new();
    for w in scene.gpu.header["writes"].as_array().unwrap() {
        *sizes.entry(w["buffer"].as_str().unwrap().to_owned()).or_default() += w["length"].as_u64().unwrap();
    }
    sizes
}

#[track_caller]
fn assert_written<const N: usize>(scene: &mut Scene, expected: [(&str, u64); N]) {
    scene.show();
    assert_eq!(written(scene), expected.map(|(k, v)| (k.to_owned(), v)).into());
}

#[test]
fn a_thin_cpu_line_and_its_hits_survive_gpu_tessellation() {
    let features = [path(regular(1, view().center, 0.01, 4))];
    let mut layer = line();
    layer["paint"]["line-width"] = json!(1);
    let layers = [layer];
    let mut r = renderer(&features, &layers, view());
    r.enable_feature_queries();
    let before = r.render().unwrap();
    // The rightmost vertex is about 58 pixels east of the centre at z12.
    let query = r#"{"bounds":[312,254,316,258]}"#;
    let expected = r.take_feature_index().unwrap().query_json(query).unwrap();
    assert_ne!(expected, "[]");
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame().unwrap());
    let mut fresh = renderer(&features, &layers, view());
    let mut reference = Gpu::default();
    reference.apply(&fresh.gpu_frame().unwrap());
    let scene = gpu.scene();
    assert!(scene.iter().any(|(_, _, triangles)| !triangles.is_empty()));
    assert!(scene == reference.scene());
    assert_eq!(r.take_feature_index().unwrap().query_json(query).unwrap(), expected);
    assert!(r.render().unwrap() == before);
}

#[test]
fn the_color_and_the_width_of_a_line_change_apart() {
    let mut scene = Scene::with(vec![line()]);
    scene.set_paint("line-width", json!(6));
    assert_written(&mut scene, [("shade1", 16)]);
    scene.set_paint("line-color", json!(["match", ["get", "kind"], 0, "#080", "#008"]));
    assert_written(&mut scene, [("shade0", 16)]);
    let by_key = |far: u32| json!(["interpolate", ["linear"], ["get", "key"], 0, 1, 400, far]);
    scene.set_paint("line-width", by_key(9));
    assert_written(&mut scene, [("shade1", 400 * 16)]);
    scene.set_paint("line-opacity", json!(0.7));
    assert_written(&mut scene, [("shade0", 2 * 16)]);
    scene.set_paint("line-color", by_key_color());
    assert_written(&mut scene, [("shade0", 400 * 16)]);
    // The plan of the colors outlives an edit of the widths.
    let plan = |scene: &Scene, k: usize| {
        let layer = scene.r.style.layers.iter().find(|l| l.id() == "lines").unwrap();
        layer.gpu_plans[k].get().cloned()
    };
    let before = [0, 1].map(|k| plan(&scene, k).unwrap());
    scene.set_paint("line-width", by_key(5));
    assert!(std::sync::Arc::ptr_eq(&before[0], &plan(&scene, 0).unwrap()));
    assert!(plan(&scene, 1).is_none());
    // The first line keeps its width.
    assert_written(&mut scene, [("shade1", 399 * 16)]);
    // One feature changes its width. Its color changes too, but not its shape.
    let mut changed = scene.features[210].clone();
    changed["properties"]["key"] = json!(50);
    scene.edit(changed);
    assert_written(&mut scene, [("shade0", 16), ("shade1", 16)]);
    for (name, value) in [("line-gap-width", 3), ("line-offset", 2), ("line-blur", 1), ("line-width", 0)] {
        scene.set_paint(name, json!(value));
        scene.show();
        assert!(written(&scene).keys().all(|k| k.ends_with('1')), "{name}");
    }
}

fn by_key_color() -> J {
    json!(["interpolate", ["linear"], ["get", "key"], 0, "#f00", 400, "#00f"])
}

#[test]
fn an_edit_updates_a_polygon_and_its_boundary() {
    let mut scene = Scene::with(both());
    let mut edit = |corners, r| {
        scene.edit(regular(210, place(210), r, corners));
        scene.show()
    };
    for corners in [4, 5, 6, 5, 4, 9, 3] {
        let n = edit(corners, 0.004);
        assert!((1..3000).contains(&n), "{n} bytes for {corners} corners");
    }
    // The triangles of a line are drawn after those of all polygons.
    let kinds: Vec<_> = scene.gpu.header["draws"].as_array().unwrap().iter().map(|d| d["kind"].clone()).collect();
    assert_eq!(kinds, ["fill", "line"]);
}

#[test]
fn a_feature_state_changes_a_width_and_its_hits() {
    let mut scene = Scene::with(vec![line()]);
    scene.set_paint("line-width", json!(["case", ["boolean", ["feature-state", "on"], false], 20, 2]));
    scene.show();
    for ids in [&[210][..], &[210, 7], &[7], &[]] {
        scene.select(ids);
        let changed = scene.show();
        assert_eq!(changed, 16, "one line changes at a time");
    }
}

#[test]
fn sorted_lines_and_joints_by_feature_match() {
    let mut sorted = line();
    sorted["layout"] = json!({"line-sort-key":["-",0,["get","key"]],
        "line-join":["match",["get","kind"],0,"miter","round"]});
    let mut scene = Scene::with(vec![sorted]);
    scene.edit(regular(210, place(210), 0.004, 4));
    let n = scene.show();
    assert!((1..1500).contains(&n), "{n}");
    let mut changed = scene.features[210].clone();
    changed["geometry"] = json!({"type":"MultiLineString","coordinates":[[[0.03, 0.03], [0.05, 0.06]], [[0.06, 0.03], [0.06, 0.06], [0.07, 0.07]]]});
    scene.edit(changed);
    scene.show();
}

#[test]
fn a_layer_that_a_shader_cannot_draw_is_left_out() {
    let mut layers = both();
    layers.push(json!({"id":"houses","type":"fill-extrusion","source":"s","paint":{"fill-extrusion-height":20}}));
    let mut scene = Scene::with(layers);
    // A tile of an image has roofs in pixels, which have no place for a pattern.
    scene.set_view(View { tiled: true, ..view() });
    scene.show();
    let whole = scene.gpu.header["draws"].as_array().unwrap().len();
    for (value, skipped) in [(json!("hatch"), 1), (J::Null, 0), (json!("cross"), 1), (J::Null, 0)] {
        scene.set_paint("fill-extrusion-pattern", value);
        // The other layers are drawn, and their features are found.
        scene.show();
        let list = scene.gpu.header["skipped"].as_array().unwrap();
        assert_eq!(list.len(), skipped);
        assert!(
            list.iter().all(|s| s["layer"] == "houses" && s["reason"].as_str().unwrap().contains("pattern")),
            "{list:?}"
        );
        assert_eq!(scene.gpu.header["draws"].as_array().unwrap().len(), whole - skipped);
        let index = scene.r.take_feature_index();
        assert!(index.is_none(), "the hits were taken");
    }
}

#[test]
fn a_layer_is_put_on_the_others_as_a_whole() {
    let mut scene = Scene::with(vec![outlined(), line()]);
    let groups = |scene: &Scene| scene.gpu.header["groups"].clone();
    assert_eq!(groups(&scene), json!([]));
    scene.set_paint("line-layer-opacity", json!(0.5));
    assert_eq!(scene.show(), 0, "nothing in the layer changes");
    assert_eq!(groups(&scene), json!([{"first":2,"end":3,"opacity":0.5,"blend":"normal"}]));
    scene.set_paint("fill-layer-blend", json!("multiply"));
    assert_eq!(scene.show(), 0);
    let fill = json!({"first":0,"end":2,"opacity":1.0,"blend":"multiply"});
    assert_eq!(groups(&scene), json!([fill, {"first":2,"end":3,"opacity":0.5,"blend":"normal"}]));
    // Like on the CPU, a layer without opacity is not there to be found.
    scene.set_paint("line-layer-opacity", json!(0));
    scene.show();
    assert_eq!(groups(&scene), json!([fill]));
    scene.set_paint("line-layer-opacity", json!(1));
    scene.show();
    assert_eq!(groups(&scene), json!([fill]));
}

fn patterned(name: &str) -> J {
    let mut layer = if name.starts_with("fill") { outlined() } else { line() };
    layer["paint"][name] = match name {
        "line-gradient" => gradient("#f00"),
        _ => json!(["match", ["get", "kind"], 0, "hatch", "cross"]),
    };
    if name == "line-gradient" {
        layer["id"] = json!("graded");
    }
    layer
}

fn gradient(end: &str) -> J {
    json!(["interpolate", ["linear"], ["line-progress"], 0, "#00f", 1, end])
}

#[test]
fn a_pattern_is_sent_once() {
    for (name, layer) in [("fill-pattern", patterned("fill-pattern")), ("line-pattern", patterned("line-pattern"))] {
        let mut scene = Scene::with(vec![layer]);
        assert_eq!(scene.show(), 0);
        scene.set_paint(name, json!("cross"));
        let n = scene.show();
        assert!(n <= 16 * 3 + 400 * 4, "{name}: {n}, the image is there already");
        scene.set_paint(name, json!("shape"));
        let n = scene.show();
        assert!((1..=16 * 3 + 400 * 4 + 400).contains(&n), "{name}: {n}, only the new image");
        scene.edit(regular(210, place(210), 0.004, 4));
        let n = scene.show();
        assert!((1..3000).contains(&n), "{name}: {n}");
        // Without its image, a feature is not shown.
        scene.set_paint(name, json!(["match", ["get", "kind"], 0, "missing", "hatch"]));
        scene.show();
    }
}

#[test]
fn raster_crossfade_continues_across_cpu_and_gpu_frames() {
    let (style, red, blue, view) = crate::tests::raster_fade_fixture(Some(300.));
    let mut r = Renderer::new(&style, view).unwrap();
    let cpu = |r: &mut Renderer, now| {
        let (pixels, _) = r.render_frame_ms(0, Some(now), 0.).unwrap();
        pixels.as_chunks::<4>().0[64 * 128 + 64]
    };
    let mut gpu = Gpu::default();
    let mut picture = |r: &mut Renderer, now| {
        gpu.apply(&r.gpu_frame_ms(0., 0, Some(now), 0.).unwrap());
        let [draw] = gpu.header["draws"].as_array().unwrap().as_slice() else { panic!("expected one tile") };
        draw["picture"].clone()
    };
    assert_eq!(r.needs().len(), 1);
    r.provide("/tile/0/0/0", Some(&red));
    assert_eq!(cpu(&mut r, 0.), [255, 0, 0, 255]);
    r.set_view(View { zoom: 1., ..view });
    assert_eq!(r.needs().len(), 1);
    let fallback = picture(&mut r, 500.);
    assert!(fallback["under"].is_null());
    r.provide("/tile/1/0/0", Some(&blue));
    assert_eq!(cpu(&mut r, 500.), [255, 0, 0, 255]);
    let fading = picture(&mut r, 575.);
    assert_eq!(fading["under"]["image"], fallback["image"]);
    assert_eq!(fading["under"]["place"], json!([0.5, 0., 0., 0.25]));
    assert_eq!(cpu(&mut r, 650.), [128, 0, 128, 255]);
    let done = picture(&mut r, 801.);
    assert_eq!(done["image"], fading["image"]);
    assert!(done["under"].is_null());
}

#[test]
fn an_image_that_changes_is_sent_again() {
    let mut scene = Scene::with(vec![patterned("fill-pattern")]);
    let replace = |r: &mut Renderer, k: usize| {
        let pixels: Vec<u8> = (0..6 * 4 * 4).map(|i| if i % 4 == 3 { 255 } else { (i * k % 200) as u8 }).collect();
        r.remove_image("hatch").unwrap();
        r.add_image_rgba("hatch", &pixels, [6, 4], "{}").unwrap();
    };
    for k in [3, 5, 3] {
        replace(&mut scene.r, k);
        scene.gpu.apply(&scene.r.gpu_frame().unwrap());
        assert!((1..3000).contains(&scene.gpu.written), "{}", scene.gpu.written);
        let mut fresh = renderer(&scene.features, &scene.layers, scene.view);
        replace(&mut fresh, k);
        let mut expected = Gpu::default();
        expected.apply(&fresh.gpu_frame().unwrap());
        assert!(scene.gpu.scene() == expected.scene(), "the pixels differ");
    }
}

#[test]
fn patterns_of_buildings_send_only_what_changed() {
    let by_kind = json!(["match", ["get", "kind"], 0, "hatch", 1, "missing", "cross"]);
    let mut scene = Scene::with(vec![json!({"id":"houses","type":"fill-extrusion","source":"s",
        "paint":{"fill-extrusion-height":["coalesce", ["get", "height"], 200],"fill-extrusion-pattern":by_kind}})]);
    let whole =
        |scene: &Scene| scene.r.gpu.extrusions.values().map(|m| (m.rows.len() + m.patterns.len()) * 16).sum::<usize>();
    assert_eq!(scene.show(), 0);
    scene.set_view(View { center: [0.0441, 0.0439], ..view() });
    assert_eq!(scene.show(), 0, "a pan");
    scene.set_view(View { zoom: 12.3, bearing: 20., ..view() });
    assert_eq!(scene.show(), 0, "a turn");
    // The same number of faces, and another image, which is there already.
    let id = (0..400).find(|i| scene.features[*i]["properties"]["kind"] == 0).unwrap();
    let mut changed = scene.features[id].clone();
    changed["properties"]["kind"] = json!(2);
    scene.edit(changed.clone());
    let n = scene.show();
    assert!((1..500).contains(&n) && n < whole(&scene) / 20, "{n} bytes for an image");
    changed["properties"]["height"] = json!(260);
    scene.edit(changed);
    let n = scene.show();
    assert!((1..500).contains(&n), "{n} bytes for a height");
    // Images that nobody shows leave the buildings as they are, and one that changes does not.
    let pixels: Vec<u8> = (0..5 * 9 * 4).map(|i| if i % 4 == 3 { 255 } else { (i * 3 % 200) as u8 }).collect();
    scene.r.add_image_rgba("other", &pixels, [5, 9], "{}").unwrap();
    assert_eq!(scene.show(), 0);
    scene.r.remove_image("cross").unwrap();
    scene.r.add_image_rgba("cross", &pixels, [5, 9], "{}").unwrap();
    scene.gpu.apply(&scene.r.gpu_frame().unwrap());
    let mut fresh = renderer(&scene.features, &scene.layers, scene.view);
    fresh.remove_image("cross").unwrap();
    fresh.add_image_rgba("cross", &pixels, [5, 9], "{}").unwrap();
    let mut expected = Gpu::default();
    expected.apply(&fresh.gpu_frame().unwrap());
    assert!(scene.gpu.scene() == expected.scene(), "the pixels differ");
}

#[test]
fn walls_in_two_tiles_have_one_pattern() {
    // A parcel that lies whole in the buffers of both tiles.
    let edge = 360. / 4096.;
    let parcel = parcel(1, &[[edge - 0.006, 0.03], [edge + 0.006, 0.03], [edge + 0.006, 0.05], [edge - 0.006, 0.05]]);
    let layer = json!({"id":"b","type":"fill-extrusion","source":"s",
        "paint":{"fill-extrusion-height":900,"fill-extrusion-pattern":"cross"}});
    let mut r = renderer(&[parcel], &[layer], View { center: [edge, 0.04], ..view() });
    r.gpu_frame().unwrap();
    // How far along the pattern the walls across the edge are there, by tile.
    let mut at = Vec::new();
    for ((_, tile), mesh) in &r.gpu.extrusions {
        let (rows, records) = (mesh.rows.packed(), mesh.patterns.packed());
        for (face, record) in rows.as_chunks::<3>().0.iter().zip(records.iter()).filter(|(f, _)| f[2][0] == WALL_TAG) {
            let [a, d] = [face[0], face[1]].map(|v| f32::from_bits(v[0]));
            let side = if tile.canonical.x == 2048 { 8192. } else { 0. };
            for (x, along) in [(a, record[3] & 0xffff), (d, record[3] >> 16)] {
                if x == side && a != d {
                    let first = tile.canonical.x - (record[1] >> 24 & 1);
                    at.push((face[0][1], first, along, tile.canonical.x));
                }
            }
        }
    }
    at.sort_unstable();
    assert_eq!(at.len(), 4, "{at:?}");
    for pair in at.as_chunks::<2>().0 {
        assert_eq!((pair[0].0, pair[0].1, pair[0].2), (pair[1].0, pair[1].1, pair[1].2));
        assert_ne!(pair[0].3, pair[1].3);
    }
}

fn patterned_globe(features: &[J], paint: J, view: View) -> Renderer {
    patterned_view("vertical-perspective", features, paint, view)
}

/// A renderer with patterned buildings.
fn patterned_view(projection: &str, features: &[J], paint: J, view: View) -> Renderer {
    let mut style: J = serde_json::from_str(&document(
        features,
        &[json!({"id":"b","type":"fill-extrusion","source":"s","paint":paint})],
    ))
    .unwrap();
    style["projection"] = json!({"type":projection});
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    for (name, w, h, sdf) in IMAGES {
        let pixels: Vec<u8> = (0..w * h).flat_map(|i| [(i * 7 % 200) as u8, 0, 40, 255]).collect();
        r.add_image_rgba(name, &pixels, [w, h], &json!({"sdf":sdf}).to_string()).unwrap();
    }
    r
}

#[test]
fn patterns_on_a_globe_send_only_what_changed() {
    let paint = json!({"fill-extrusion-height":200,
        "fill-extrusion-pattern":["match", ["get", "kind"], 0, "hatch", 1, "missing", "cross"]});
    let view = View { zoom: 12., ..view() };
    let mut features = parcels();
    let mut r = patterned_globe(&features, paint.clone(), view);
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame().unwrap());
    assert_eq!(gpu.header["skipped"], json!([]));
    let whole = gpu.written;
    let id = features.iter().position(|f| f["properties"]["kind"] == 0).unwrap();
    features[id]["properties"]["kind"] = json!(2);
    for (name, bytes) in [("an image", 1..1000), ("at rest", 0..1), ("a turn", 0..1)] {
        match name {
            "an image" => r.update_geojson("s", &[features[id].clone()], &[]).unwrap(),
            "a turn" => r.set_view(View { bearing: 1., ..view }),
            _ => {}
        }
        gpu.apply(&r.gpu_frame().unwrap());
        assert!(bytes.contains(&gpu.written) && gpu.written < whole / 20, "{} of {whole} bytes, {name}", gpu.written);
        let view = if name == "a turn" { View { bearing: 1., ..view } } else { view };
        let mut expected = Gpu::default();
        expected.apply(&patterned_globe(&features, paint.clone(), view).gpu_frame().unwrap());
        assert!(gpu.scene() == expected.scene(), "{name}");
    }
}

#[test]
fn software_views_leave_out_buildings_without_their_image() {
    // The left one has an image, and the right one does not.
    let block = |id, kind, x: f64| {
        let mut block = parcel(id, &[[x, 0.03], [x + 0.02, 0.03], [x + 0.02, 0.05], [x, 0.05]]);
        block["properties"]["kind"] = json!(kind);
        block
    };
    let paint = json!({"fill-extrusion-height":200,"fill-extrusion-opacity":0.5,
        "fill-extrusion-pattern":["match", ["get", "kind"], 0, "cross", "missing"]});
    let view = View { center: [0.044, 0.04], ..view() };
    for flat in [false, true] {
        let kind = if flat { "mercator" } else { "vertical-perspective" };
        let mut r = patterned_view(kind, &[block(1, 0, 0.014), block(2, 1, 0.054)], paint.clone(), view);
        if flat {
            r.set_terrain([-1., -1., 1., 1.], [2, 2], vec![0.; 4]).unwrap();
        }
        r.enable_feature_queries();
        let pixels = r.render_at_pitch(30.).unwrap();
        let index = r.take_feature_index().unwrap();
        let pixel = |x: usize| &pixels[(256 * 512 + x) * 4..][..4];
        for (x, shows) in [(256 - 114, true), (256 + 114, false)] {
            // There is only ground between the two.
            assert_eq!(pixel(x) != pixel(256), shows, "{x}");
            let hits = index.query_json(&json!({"bounds":[x,256,x,256]}).to_string()).unwrap();
            assert_eq!(hits != "[]", shows, "{hits}");
        }
    }
}

/// Flat maps draw buildings tile by tile, and a map on a grid of heights draws meshes. Level ground shows the same.
#[test]
#[cfg(feature = "cpu-extrusion")]
fn buildings_on_level_ground_look_like_those_of_a_flat_map() {
    let square = [[-4., -3.], [4., -3.], [4., 3.], [-4., 3.]];
    // The middle of this one does not see all of its edges.
    let bent = [[-4., -4.], [4., -4.], [4., -1.6], [-1.6, -1.6], [-1.6, 4.], [-4., 4.]];
    let view = View { center: [0.044, 0.044], zoom: 15.5, width: 384, height: 384, ..view() };
    let mut shares = Vec::new();
    let plain_light = json!({});
    let shadow = json!({"shadow-intensity":0.6});
    let sky = json!({"shadow-intensity":0.8,"intensity":0.7,"ambient-intensity":0.2,"position":[1.15,120,50]});
    for (ring, shape, light, occlusion) in [
        (&square[..], "flat", &shadow, 0.),
        (&square, "flat", &sky, 0.),
        (&square, "flat", &plain_light, 0.9),
        // Here a shadow and the occlusion by walls overlap.
        (&square, "gabled", &shadow, 0.9),
        (&square, "round", &plain_light, 0.),
        (&square, "dome", &plain_light, 0.),
        (&bent, "dome", &plain_light, 0.),
        (&bent, "pyramidal", &plain_light, 0.),
    ] {
        let features: Vec<_> = (0..9)
            .map(|i| {
                let [x, y] = [i % 3, i / 3].map(|k| 0.044 + (f64::from(k) - 1.) * 2e-3);
                parcel(i as usize, &ring.iter().map(|p| [x + p[0] * 1e-4, y + p[1] * 1e-4]).collect::<Vec<_>>())
            })
            .collect();
        let layers = [
            json!({"id":"ground","type":"background","paint":{"background-color":"#eee"}}),
            json!({"id":"b","type":"fill-extrusion","source":"s","layout":{"fill-extrusion-roof-shape":shape},"paint":{
                "fill-extrusion-color":"#c0a080","fill-extrusion-height":90,
                "fill-extrusion-ambient-occlusion-ground-radius":40,
                "fill-extrusion-ambient-occlusion-ground-intensity":occlusion}}),
        ];
        let mut style: J = serde_json::from_str(&document(&features, &layers)).unwrap();
        style["light"] = light.clone();
        let draw = |grid: bool| {
            let mut r = Renderer::new(&style.to_string(), view).unwrap();
            if grid {
                r.set_terrain([-1., -1., 1., 1.], [2, 2], vec![0.; 4]).unwrap();
            }
            r.render_at_pitch(50.).unwrap()
        };
        let (flat, mesh) = (draw(false), draw(true));
        let apart = |p: &[u8; 4], q: &[u8; 4]| p.iter().zip(q).any(|(a, b)| a.abs_diff(*b) > 12);
        let pixels = |p: &[u8]| p.as_chunks::<4>().0.to_vec();
        let far = pixels(&flat).iter().zip(&pixels(&mesh)).filter(|(p, q)| apart(p, q)).count();
        let plain = pixels(&flat).iter().filter(|p| **p != [238, 238, 238, 255]).count();
        assert!(plain > 12_000, "{plain}");
        shares.push((far as f64 / plain as f64, shape, light, occlusion));
    }
    // Only the smooth edges of the shadows and roofs may differ.
    assert!(shares.iter().all(|(share, ..)| *share < 0.03), "{shares:#?}");
}

#[test]
fn walls_in_two_tiles_have_one_pattern_on_a_globe() {
    let edge = 360. / 4096.;
    let parcel = parcel(1, &[[edge - 0.006, 0.03], [edge + 0.006, 0.03], [edge + 0.006, 0.05], [edge - 0.006, 0.05]]);
    let paint = json!({"fill-extrusion-height":900,"fill-extrusion-pattern":"cross"});
    let mut r = patterned_globe(&[parcel], paint, View { center: [edge, 0.04], ..view() });
    r.gpu_frame().unwrap();
    // How far along the pattern the walls across the edge are there, by place and tile.
    let mut at = BTreeSet::new();
    for (key, (_, _, rows)) in &r.gpu.globe_buildings {
        let records = r.gpu.buildings[&(*key, Rows::Patterns)].2.packed().into_owned();
        assert_eq!(records.len(), 2 + rows.len() / 3);
        for (corners, record) in rows.as_chunks::<3>().0.iter().zip(&records[2..]) {
            let x = key.1.canonical.x;
            let side = if x == 2048 { 8192. } else { 0. };
            let on_edge = |c: &&[u32; 6]| f32::from_bits(c[0]) == side;
            // Not the roofs, and not a wall along the edge.
            if record[1] >> 26 & 1 == 1 {
                for c in corners.iter().filter(on_edge) {
                    at.insert((c[1], x - (record[1] >> 24 & 1), c[5] >> 16, x));
                }
            }
        }
    }
    let at: Vec<_> = at.into_iter().collect();
    assert_eq!(at.len(), 4, "{at:?}");
    for pair in at.as_chunks::<2>().0 {
        assert_eq!((pair[0].0, pair[0].1, pair[0].2), (pair[1].0, pair[1].1, pair[1].2));
        assert_ne!(pair[0].3, pair[1].3);
    }
}

#[test]
fn a_gradient_changes_apart_from_the_lines() {
    let mut scene = Scene::with(vec![patterned("line-gradient")]);
    assert_eq!(scene.gpu.header["draws"][0]["kind"], "gradient");
    assert_eq!(scene.show(), 0);
    scene.set_paint("line-gradient", gradient("#0f0"));
    let ramp = scene.show();
    assert!((1..100_000).contains(&ramp), "{ramp}, only the new colors");
    scene.set_paint("line-gradient", gradient("#f00"));
    scene.show();
    // Colors that nobody uses any more do not pile up.
    let size = |scene: &Scene| {
        let sheet = scene.gpu.header["draws"][0]["sheet"].as_u64().unwrap();
        scene.gpu.meshes[&sheet]["texels"].len()
    };
    let mut most = 0;
    for i in 0..60 {
        scene.set_paint("line-gradient", gradient(&format!("#{:06x}", i * 4001 + 1)));
        scene.gpu.apply(&scene.r.gpu_frame().unwrap());
        most = most.max(size(&scene));
    }
    scene.show();
    assert!(most < 24 << 20, "{most}");
}

#[test]
fn dashes_by_feature_share_their_rows() {
    let mut scene = Scene::with(vec![dashed()]);
    let by_kind = |a: J, b: J| json!(["match", ["get", "kind"], 0, ["literal", a], ["literal", b]]);
    scene.set_paint("line-dasharray", by_kind(json!([2, 1]), json!([3, 1])));
    scene.show();
    scene.set_paint("line-dasharray", by_kind(json!([3, 1]), json!([2, 1])));
    let n = scene.show();
    assert!(n <= 400 * 16, "{n}, both rows are there already");
    scene.set_paint("line-width", json!(6));
    scene.show();
}

/// The CPU shows nothing either.
#[test]
fn dashes_without_a_length_hide_the_line() {
    for value in [json!([0, 0]), json!(["match", ["get", "kind"], 0, ["literal", [0, 0]], ["literal", [0, 0]]])] {
        let mut layer = line();
        layer["paint"]["line-dasharray"] = value;
        let mut scene = Scene::with(vec![layer]);
        let shown = scene.r.render().unwrap();
        let empty = renderer(&scene.features, &[], view()).render().unwrap();
        let differ = shown.iter().zip(&empty).filter(|(a, b)| a != b).count();
        assert_eq!(differ, 0);
    }
}

#[test]
fn hits_are_indexed_when_asked_and_then_patched() {
    let mut scene = Scene::with(both()).defer();
    let frame = |scene: &mut Scene| {
        scene.r.gpu_frame().unwrap();
        scene.r.take_feature_index().unwrap()
    };
    let pan = |scene: &mut Scene, dx: f64| scene.set_view(View { center: [0.044 + dx, 0.044], ..view() });
    let edit = |scene: &mut Scene, r: f64| scene.edit(regular(210, place(210), r, 4));
    assert!(!frame(&mut scene).awaits_hits(), "nothing changed");
    pan(&mut scene, 0.001);
    let held = frame(&mut scene);
    assert!(held.awaits_hits());
    // The edit builds the hits of the frame in use, and patches them for the next.
    edit(&mut scene, 0.004);
    assert!(!held.awaits_hits());
    assert!(!frame(&mut scene).awaits_hits());
    // Nobody can ask for the hits of this frame any more, so they are never built.
    pan(&mut scene, 0.002);
    drop(frame(&mut scene));
    edit(&mut scene, 0.002);
    let last = frame(&mut scene);
    assert!(last.awaits_hits());
    scene.r.settle_hits();
    assert!(!last.awaits_hits());
    edit(&mut scene, 0.003);
    assert!(!frame(&mut scene).awaits_hits());
    // A new width moves the hits of the lines only.
    scene.set_paint("line-width", json!(9));
    assert!(frame(&mut scene).awaits_hits());
}

#[test]
fn a_gpu_frame_leaves_the_later_hits_of_the_cpu_frame_alone() {
    let mut scene = Scene::with(both()).defer();
    scene.r.render().unwrap();
    for step in 1..4 {
        scene.set_view(View { center: [0.044 + step as f64 * 0.001, 0.044], ..view() });
        scene.r.render().unwrap();
        drop(scene.r.take_feature_index());
        scene.r.gpu_frame().unwrap();
        scene.edit(regular(210, place(210), 0.002 + step as f64 * 0.001, 4));
        let pixels = scene.r.render().unwrap();
        let index = scene.r.take_feature_index().unwrap();
        let mut fresh = Renderer::new(&document(&scene.features, &scene.layers), scene.view).unwrap();
        fresh.enable_feature_queries();
        assert!(pixels == fresh.render().unwrap());
        let expected = fresh.take_feature_index().unwrap();
        let expected = hits(&mut fresh, expected);
        assert_hits(&mut scene.r, index, &expected);
    }
}

/// The colors on the way from one to another, whatever the slots are.
#[test]
fn paint_moves_with_time() {
    let mut scene = Scene::with(both());
    let at = |scene: &mut Scene, now: f64| {
        scene.gpu.apply(&scene.r.gpu_frame_ms(0., 0, Some(now), 300.).unwrap());
        (scene.gpu.written, scene.gpu.header["pending"] == true)
    };
    assert_eq!(at(&mut scene, 0.), (0, false));
    scene.set_paint("line-color", json!("#0f0"));
    let (first, pending) = at(&mut scene, 1000.);
    assert!(pending && first <= 400 * 20, "{first}");
    let (next, pending) = at(&mut scene, 1100.);
    assert!(pending && (1..=400 * 20).contains(&next), "{next}, every feature has its own color on the way");
    let (last, pending) = at(&mut scene, 1400.);
    assert!(!pending && last > 0);
    assert_eq!(at(&mut scene, 1500.), (0, false));
    assert!(scene.show() == 0, "a frame without a time shows the same");
    // One color for all needs only itself.
    scene.set_paint("line-color", json!("#00f"));
    at(&mut scene, 2000.);
    assert_eq!(at(&mut scene, 2100.), (16, true));
    // A frame without a time ends the transition.
    scene.show();
    assert_eq!(scene.gpu.header["pending"], false);
}

/// The CPU indexes what it draws, so its hits have the size on the way.
#[test]
fn hits_grow_with_a_size_in_transition() {
    let by_kind = |small: f64, large: f64| json!(["match", ["get", "kind"], 0, small, large]);
    let dots = json!({"id":"dots","type":"circle","source":"s","paint":{"circle-radius":2}});
    for (layer, name, sizes) in [
        (dots.clone(), "circle-radius", [json!(22), json!(3)]),
        (dots.clone(), "circle-radius", [by_kind(20., 10.), json!(4)]),
        (dots, "circle-stroke-width", [json!(20), json!(0)]),
        (line(), "line-width", [json!(24), json!(2)]),
        (line(), "line-width", [by_kind(20., 10.), json!(4)]),
    ] {
        let mut scene = Scene::with(vec![layer.clone()]);
        let mut cpu = renderer(&scene.features, &[layer], scene.view);
        cpu.enable_feature_queries();
        let check = |scene: &mut Scene, cpu: &mut Renderer, now: f64| {
            scene.r.gpu_frame_ms(0., 0, Some(now), 300.).unwrap();
            cpu.render_frame_ms(0, Some(now), 300.).unwrap();
            let expected = cpu.take_feature_index().unwrap();
            let expected = hits(cpu, expected);
            let index = scene.r.take_feature_index().unwrap();
            hits(&mut scene.r, index) == expected
        };
        assert!(check(&mut scene, &mut cpu, 0.));
        for (k, size) in sizes.into_iter().enumerate() {
            let id = scene.layers[0]["id"].clone();
            scene.set_paint(name, size.clone());
            let edit = json!([{"type":"paint","id":id,"property":name,"value":size}]).to_string();
            cpu.apply_layer_edits_json(&edit).unwrap();
            let start = 1000. * (k + 1) as f64;
            for after in [0., 100., 500.] {
                assert!(check(&mut scene, &mut cpu, start + after), "{name} {size} after {after} ms");
            }
        }
    }
}

#[test]
fn labels_fade_with_time() {
    let mut scene = Scene::with(labels());
    let at = |scene: &mut Scene, now: f64| {
        scene.gpu.apply(&scene.r.gpu_frame_ms(0., 0, Some(now), 300.).unwrap());
        (written(scene), scene.gpu.header["pending"] == true)
    };
    at(&mut scene, 0.);
    scene.set_view(View { zoom: 12.6, ..view() });
    assert!(at(&mut scene, 1000.).1);
    // New labels are sent once they show at all.
    at(&mut scene, 1100.);
    let (sizes, pending) = at(&mut scene, 1170.);
    assert!(pending && sizes.keys().all(|k| k == "paint"), "{sizes:?}, only the opacities change");
    assert!(!at(&mut scene, 1500.).1);
    scene.show();
}

/// Independent sequences, so that they run at the same time.
macro_rules! random_changes {
    ($($name:ident: $scene:expr, $seed:expr;)*) => {$(
        #[test]
        fn $name() {
            random_changes($scene, $seed);
        }
    )*};
}

fn dashed() -> J {
    let mut layer = line();
    layer["paint"]["line-dasharray"] = json!([2, 1]);
    layer
}

#[test]
fn dashes_change_apart_from_the_lines() {
    let mut scene = Scene::with(vec![dashed()]);
    let kind = |scene: &Scene| scene.gpu.header["draws"][0]["kind"].clone();
    assert_eq!(kind(&scene), "dash");
    scene.set_paint("line-dasharray", json!([3, 1, 1]));
    assert_eq!(scene.show(), 256, "only the new pattern is sent");
    scene.set_paint("line-dasharray", json!([2, 1]));
    assert_eq!(scene.show(), 0, "the old pattern is still there");
    // The width scales the dashes too.
    scene.set_paint("line-width", json!(6));
    assert_written(&mut scene, [("shade1", 16), ("shade2", 16)]);
    scene.set_paint("line-color", json!(["match", ["get", "kind"], 0, "#080", "#008"]));
    assert_written(&mut scene, [("shade0", 16)]);
    // Between integer zooms, the stroke grows but the dashes keep their width.
    scene.set_paint("line-width", json!(["interpolate", ["linear"], ["zoom"], 12, 6, 13, 10]));
    scene.show();
    scene.set_view(View { zoom: 12.5, ..view() });
    assert_written(&mut scene, [("shade1", 16)]);
    let moved = |scene: &mut Scene, r| {
        scene.edit(regular(210, place(210), r, 4));
        scene.show()
    };
    let n = moved(&mut scene, 0.004);
    assert!((1..3000).contains(&n), "{n}");
    // A solid line has other vertices.
    scene.set_paint("line-dasharray", json!(null));
    assert!(scene.show() > 100_000);
    assert_eq!(kind(&scene), "line");
    scene.set_paint("line-dasharray", json!([2, 1]));
    assert!(scene.show() > 100_000);
}

#[test]
fn a_channel_that_comes_back_has_no_old_values() {
    let by_kind = |a, b| json!(["match", ["get", "kind"], 0, a, b]);
    let by_key = |far: f64| json!(["interpolate", ["linear"], ["get", "key"], 0, 0.1, 400, far]);
    let mut dash = Scene::with(vec![dashed()]);
    dash.set_paint("line-width", by_key(9.));
    dash.show();
    dash.set_paint("line-dasharray", json!(null));
    dash.set_paint("line-width", by_key(3.));
    dash.show();
    dash.set_paint("line-dasharray", json!([2, 1]));
    dash.show();
    let mut fill = Scene::with(vec![outlined()]);
    fill.set_paint("fill-opacity", by_key(0.9));
    fill.set_paint("fill-outline-color", by_kind("#f00", "#00f"));
    fill.show();
    fill.set_paint("fill-outline-color", json!(null));
    fill.set_paint("fill-opacity", by_key(0.3));
    fill.show();
    fill.set_paint("fill-outline-color", by_kind("#f00", "#00f"));
    fill.show();
}

fn outlined() -> J {
    let mut paint = paint();
    paint["fill-antialias"] = json!(true);
    fill(&paint, &json!({}))
}

#[test]
fn an_outline_needs_no_upload_of_its_own() {
    let mut scene = Scene::with(vec![outlined(), line()]);
    let kinds = |scene: &Scene| -> Vec<(J, J)> {
        let draws = scene.gpu.header["draws"].as_array().unwrap();
        draws.iter().map(|d| (d["kind"].clone(), d["mark"].clone())).collect()
    };
    assert_eq!(kinds(&scene), [("fill".into(), 0.into()), ("outline".into(), 255.into()), ("line".into(), 0.into())]);
    scene.set_paint("fill-antialias", json!(false));
    assert_eq!(scene.show(), 0);
    assert_eq!(kinds(&scene).len(), 2);
    scene.set_paint("fill-antialias", json!(true));
    assert_eq!(scene.show(), 0);
    // An opaque color hides the outline inside.
    scene.set_paint("fill-color", json!("#123"));
    scene.set_paint("fill-opacity", json!(1));
    scene.show();
    assert_eq!(kinds(&scene)[..2], [("fill".into(), 1.into()), ("outline".into(), 1.into())]);
    // The first color of its own needs a buffer. The next one changes a single value.
    scene.set_paint("fill-outline-color", json!("#f00"));
    scene.show();
    assert_eq!(kinds(&scene)[1].1, 255);
    scene.set_paint("fill-outline-color", json!("#0f0"));
    assert_written(&mut scene, [("shade1", 4)]);
    scene.set_paint("fill-color", json!("#321"));
    assert_written(&mut scene, [("shade0", 4)]);
    let mut scene = Scene::with(vec![outlined()]);
    scene.edit(regular(210, place(210), 0.004, 4));
    assert_eq!(scene.show(), mesh_bytes(4));
}

#[test]
fn outlines_follow_holes_parts_and_open_rings() {
    let mut scene = Scene::with(vec![outlined()]);
    let edges = |scene: &Scene| scene.gpu.scene()[1].2.len();
    let before = edges(&scene);
    let square = |r: f64| {
        let [x, y] = place(210);
        json!([[x - r, y - r], [x + r, y - r], [x + r, y + r], [x - r, y + r], [x - r, y - r]])
    };
    let hole = |r: f64| {
        let mut ring = square(r);
        ring.as_array_mut().unwrap().reverse();
        ring
    };
    let mut change = |geometry: J| {
        let mut f = scene.features[210].clone();
        f["geometry"] = geometry;
        scene.edit(f);
        scene.show();
        edges(&scene) as i64 - before as i64
    };
    assert_eq!(change(json!({"type":"Polygon","coordinates":[square(0.004), hole(0.002)]})), 4);
    assert_eq!(change(json!({"type":"MultiPolygon","coordinates":[[square(0.004), hole(0.003)], [square(0.001)]]})), 8);
    // A fill closes the ring of a line.
    let [x, y] = place(210);
    let line = json!([[x, y], [x + 0.004, y], [x + 0.004, y + 0.004]]);
    assert_eq!(change(json!({"type":"LineString","coordinates":line})), -1);
    assert_eq!(change(json!({"type":"Polygon","coordinates":[square(0.003)]})), 0);
}

fn both() -> Vec<J> {
    vec![fill(&paint(), &json!({})), line()]
}

/// Labels over parcels, most of which find no room.
fn labels() -> Vec<J> {
    let symbols = json!({"id":"labels","type":"symbol","source":"s",
        "layout":{"text-field":["concat","A",["get","key"]],"text-font":["Test Font"],"text-size":10,"icon-image":"dot",
            "text-anchor":"top","text-offset":[0,0.5]},
        "paint":{"text-color":["match",["get","kind"],0,"#800","#008"],"text-halo-color":"#fff","text-halo-width":1}});
    vec![fill(&paint(), &json!({})), symbols]
}

#[test]
fn shared_label_layout_preserves_each_layers_hits_on_cpu_and_gpu() {
    let mut layers = labels();
    let mut copy = layers[1].clone();
    copy["id"] = json!("copy");
    copy["paint"]["text-color"] = json!("#090");
    let mut hidden = line();
    hidden["paint"]["line-layer-opacity"] = json!(0);
    layers.extend([hidden, copy]);
    let mut r = renderer(&[regular(0, view().center, 0.003, 4)], &layers, view());
    r.enable_feature_queries();
    let query = |r: &mut Renderer| {
        let mut index = r.take_feature_index().unwrap();
        r.settle_hits();
        index.complete();
        let hits: Vec<J> = serde_json::from_str(&index.query_json(r#"{"bounds":[220,220,292,292]}"#).unwrap()).unwrap();
        hits.into_iter().map(|hit| hit["layer"].clone()).collect::<Vec<_>>()
    };
    r.render().unwrap();
    let cpu = query(&mut r);
    assert_eq!(cpu, ["copy", "labels", "parcels"]);
    r.gpu_frame().unwrap();
    assert_eq!(query(&mut r), cpu);
}

#[test]
fn labels_send_what_changed() {
    let mut scene = Scene::with(labels());
    let kinds: Vec<_> = scene.gpu.scene().iter().map(|(.., quads)| quads.len()).collect();
    assert!(kinds.len() == 3 && kinds[1] > 20 && kinds[2] > 60, "{kinds:?}");
    assert_eq!(scene.show(), 0);
    scene.set_paint("text-color", json!(["match", ["get", "kind"], 0, "#080", "#008"]));
    assert_written(&mut scene, [("paint", 24)]);
    // The first label is always placed.
    scene.edit(regular(0, [0.0041, 0.004], 0.003, 4));
    let fill = mesh_bytes(4);
    let sent = scene.show() - fill;
    assert_eq!(sent, 2 * 24, "the positions of its icon and its text");
    let of_labels = |scene: &mut Scene, x| {
        scene.set_view(View { center: [x, 0.044], ..view() });
        scene.show();
        let sizes = written(scene);
        ["instance", "record", "paint", "quads", "texels"].iter().filter_map(|k| sizes.get(*k)).sum::<u64>()
    };
    assert_eq!(of_labels(&mut scene, 0.0445), 0, "the same labels are placed");
    let panned = of_labels(&mut scene, 0.08);
    assert!((1..12_000).contains(&panned), "{panned}");
}

/// Labels are placed again only when placement could read something else.
#[test]
fn an_unchanged_placement_is_used_again() {
    let mut layers = labels();
    let global = |key: &str, default: J| json!(["coalesce", ["global-state", key], default]);
    layers[1]["layout"]["text-allow-overlap"] = global("overlap", json!(false));
    layers[1]["paint"]["text-color"] = global("ink", json!("#123"));
    let mut scene = Scene::with(layers);
    let reused = |scene: &mut Scene| {
        crate::cache_profile::WORK.take();
        scene.gpu.apply(&scene.r.gpu_frame().unwrap());
        let work = crate::cache_profile::WORK.take();
        assert!(work.reused_placements <= 1);
        assert_eq!(work.reused_placements == 0, work.placement_attempts > 0);
        // Whatever was reused must be what a new renderer places.
        scene.show();
        work.reused_placements == 1
    };
    assert!(reused(&mut scene));
    for (name, value, kept) in [
        ("text-color", json!("#080"), true),
        ("text-opacity", json!(["match", ["get", "kind"], 0, 0.5, 1]), true),
        ("text-halo-width", json!(2), true),
        ("fill-color", json!("#0ff"), true),
        ("text-translate", json!([9, 4]), false),
        ("text-translate", json!([9, 4]), true),
        ("icon-translate", json!([0, 7]), false),
        ("icon-translate-anchor", json!("viewport"), true),
    ] {
        scene.set_paint(name, value);
        assert_eq!(reused(&mut scene), kept, "{name}");
    }
    scene.select(&[3, 4]);
    assert!(reused(&mut scene), "a feature state");
    scene.edit(regular(0, [0.0041, 0.004], 0.003, 4));
    assert!(!reused(&mut scene), "a moved label");
    for view in
        [View { center: [0.0441, 0.044], ..view() }, View { zoom: 12.2, ..view() }, View { width: 500, ..view() }]
    {
        scene.set_view(view);
        assert!(!reused(&mut scene), "a new view");
    }
    assert!(reused(&mut scene));
    // The style itself never changes here.
    for (state, kept) in [(json!({"ink":"#f00"}), true), (json!({"overlap":true}), false), (json!({}), false)] {
        scene.r.set_global_state_json(Some(&state.to_string())).unwrap();
        crate::cache_profile::WORK.take();
        scene.gpu.apply(&scene.r.gpu_frame().unwrap());
        assert_eq!(crate::cache_profile::WORK.take().reused_placements == 1, kept, "{state}");
    }
    let edit = json!([{"type":"layout","id":"labels","property":"text-optional","value":true}]);
    scene.r.apply_layer_edits_json(&edit.to_string()).unwrap();
    scene.layers[1]["layout"]["text-optional"] = json!(true);
    assert!(!reused(&mut scene), "a new layout");
}

/// Tests compare each placement with one of all labels, and each list of shown labels with a search.
#[test]
fn labels_far_from_the_view_are_left_out() {
    let layout = [
        json!({}),
        json!({"text-offset":[0,14],"text-padding":9}),
        json!({"text-variable-anchor":["top","left","bottom"],"text-radial-offset":12}),
        json!({"text-rotation-alignment":"map","text-rotate":["*",10,["get","kind"]],"icon-rotation-alignment":"map"}),
        json!({"text-writing-mode":["vertical","horizontal"],"symbol-z-order":"viewport-y"}),
        json!({"symbol-sort-key":["%",["get","key"],7],"text-size":30}),
    ];
    for (layout, all) in layout.into_iter().map(|l| (l, false)).chain([
        // Labels that always show keep their place in the buffers.
        (json!({"text-allow-overlap":true}), true),
        (json!({"icon-allow-overlap":true,"text-optional":true}), true),
    ]) {
        let mut layers = vec![labels().remove(1)];
        layers[0]["filter"] = json!(["==", ["geometry-type"], "Point"]);
        layers[0]["layout"].as_object_mut().unwrap().extend(layout.as_object().unwrap().clone());
        layers[0]["paint"]["text-translate"] = json!([40, -30]);
        let points: Vec<J> =
            (0..2500).map(|i| point(i, [(i % 50) as f64 * 0.002 - 0.01, (i / 50) as f64 * 0.002 - 0.01])).collect();
        // Most of a tile of the source lies outside the view.
        let close = View { zoom: 12.9, width: 200, height: 160, ..view() };
        let mut r = renderer(&points, &layers, close);
        r.enable_feature_queries();
        r.gpu_frame().unwrap();
        let mut replaced = 0;
        for step in 0..12 {
            let x = 0.044 + step as f64 * 0.0041;
            let bearing = if step % 3 == 2 { 35. } else { 0. };
            r.set_view(View { center: [x, 0.044], zoom: 12.9 - step as f64 * 0.05, bearing, ..close });
            // A label moves into the view from the far corner of its tile.
            r.update_geojson("s", &[point(357 + step, [x.min(0.08), 0.0443])], &[]).unwrap();
            crate::cache_profile::WORK.take();
            r.gpu_frame().unwrap();
            let work = crate::cache_profile::WORK.take();
            let attempts = work.placement_attempts;
            replaced += work.patches;
            let placed = r.last_placement.borrow();
            let total: usize = placed.as_ref().unwrap().instances();
            assert!(attempts > 0 && (attempts < total || all), "{attempts} of {total} for {layout}");
        }
        assert!(replaced > 0, "no label was replaced in its tile for {layout}");
    }
}

#[test]
fn labels_of_all_kinds_match_a_new_renderer() {
    for (layout, paint) in [
        (json!({"icon-image":"mark"}), json!({"icon-color":"#f00","icon-halo-color":"#0f0","icon-halo-width":2})),
        (json!({"icon-size":1.5,"text-letter-spacing":-0.1}), json!({"text-halo-width":2})),
        (json!({"icon-text-fit":"both","text-variable-anchor":["top","left"]}), json!({"text-translate":[3,4]})),
        (json!({"text-field":["format","A",{"text-color":"#f00"},["image","dot"],"B",{"font-scale":2}]}), json!({})),
        (json!({"text-allow-overlap":true,"icon-allow-overlap":true}), json!({})),
        (json!({"text-allow-overlap":true,"symbol-sort-key":["get","kind"]}), json!({"text-halo-width":2})),
        (json!({"text-size":["interpolate",["linear"],["zoom"],12,["+",8,["get","kind"]],13,20]}), json!({})),
    ] {
        let mut layers = labels();
        for (part, values) in [("layout", layout), ("paint", paint)] {
            layers[1][part].as_object_mut().unwrap().extend(values.as_object().unwrap().clone());
        }
        let mut scene = Scene::with(layers);
        for step in 1..4 {
            scene.set_view(View { center: [0.044 + step as f64 * 0.0031, 0.044], ..view() });
            scene.show();
            scene.edit(regular(step, place(step), 0.002, 4));
            scene.show();
        }
        scene.set_view(View { zoom: 12.4, ..view() });
        scene.show();
    }
}

#[test]
fn rotating_and_following_a_line_match_fresh_labels() {
    let mut scene = Scene::with(labels());
    let long = json!({"type":"LineString","coordinates":[[0.01, 0.04], [0.08, 0.042]]});
    scene.edit(json!({"type":"Feature","id":1000,"properties":{"key":1,"kind":1},"geometry":long}));
    scene.show();
    for (name, value) in [("text-rotate", json!(30)), ("icon-rotate", json!(30)), ("symbol-placement", json!("line"))] {
        for change in [value, J::Null] {
            let edit = json!([{"type":"layout","id":"labels","property":name,"value":change}]);
            scene.r.apply_layer_edits_json(&edit.to_string()).unwrap();
            if change.is_null() {
                scene.layers[1]["layout"].as_object_mut().unwrap().remove(name);
            } else {
                scene.layers[1]["layout"][name] = change;
            }
            scene.show();
            assert_eq!(scene.show(), 0);
        }
    }
}

random_changes! {
    label_changes_match_a_new_renderer_1: Scene::with(labels()), 20;
    label_changes_match_a_new_renderer_2: Scene::with(labels()), 21;
    label_changes_match_a_new_renderer_3: Scene::with(labels()).defer(), 22;
    fill_changes_match_a_new_renderer_1: Scene::with(vec![fill(&paint(), &json!({}))]), 1;
    fill_changes_match_a_new_renderer_2: Scene::with(vec![fill(&paint(), &json!({}))]), 2;
    fill_changes_match_a_new_renderer_3: Scene::with(vec![fill(&paint(), &json!({}))]), 3;
    line_changes_match_a_new_renderer_1: Scene::with(vec![line()]), 4;
    line_changes_match_a_new_renderer_2: Scene::with(vec![line()]), 5;
    line_changes_match_a_new_renderer_3: Scene::with(vec![line()]), 6;
    polygon_and_boundary_changes_match_a_new_renderer_1: Scene::with(both()), 7;
    polygon_and_boundary_changes_match_a_new_renderer_2: Scene::with(both()), 8;
    polygon_and_boundary_changes_match_a_new_renderer_3: Scene::with(both()), 9;
    dash_changes_match_a_new_renderer_1: Scene::with(vec![dashed()]), 17;
    dash_changes_match_a_new_renderer_2: Scene::with(vec![dashed()]).defer(), 18;
    dash_changes_match_a_new_renderer_3: Scene::with(vec![outlined(), dashed()]), 19;
    pattern_changes_match_a_new_renderer_1: Scene::with(vec![patterned("fill-pattern")]), 27;
    pattern_changes_match_a_new_renderer_2: Scene::with(vec![patterned("line-pattern")]), 28;
    pattern_changes_match_a_new_renderer_3: Scene::with(vec![patterned("fill-pattern"), line()]).defer(), 29;
    gradient_changes_match_a_new_renderer_1: Scene::with(vec![patterned("line-gradient")]), 30;
    gradient_changes_match_a_new_renderer_2: Scene::with(vec![patterned("line-gradient")]).defer(), 31;
    outline_changes_match_a_new_renderer_1: Scene::with(vec![outlined()]), 14;
    outline_changes_match_a_new_renderer_2: Scene::with(vec![outlined()]), 15;
    outline_changes_match_a_new_renderer_3: Scene::with(vec![outlined(), line()]).defer(), 16;
    circle_changes_match_a_new_renderer_1: Scene::with(vec![circle()]), 23;
    circle_changes_match_a_new_renderer_2: Scene::with(vec![circle()]), 24;
    circle_changes_match_a_new_renderer_3: Scene::with(vec![sorted_circle()]), 25;
    circle_changes_match_a_new_renderer_4: Scene::with(vec![fill(&paint(), &json!({})), circle()]).defer(), 26;
    changes_with_later_hits_match_a_new_renderer_1: Scene::with(vec![fill(&paint(), &json!({}))]).defer(), 10;
    changes_with_later_hits_match_a_new_renderer_2: Scene::with(vec![line()]).defer(), 11;
    changes_with_later_hits_match_a_new_renderer_3: Scene::with(both()).defer(), 12;
    changes_with_later_hits_match_a_new_renderer_4: Scene::with(both()).defer(), 13;
    changes_below_and_above_buildings_match_a_new_renderer_1: Scene::with(town()), 14;
    changes_below_and_above_buildings_match_a_new_renderer_2: Scene::with(town()).defer(), 15;
    changes_of_hidden_marks_match_a_new_renderer_1: Scene::with(labelled_town()).hide(), 20;
    changes_of_hidden_marks_match_a_new_renderer_2: Scene::with(labelled_town()).hide().defer(), 21;
}

fn random_changes(mut scene: Scene, seed: u64) {
    let types: Vec<String> = scene.layers.iter().map(|l| l["type"].as_str().unwrap().to_owned()).collect();
    let (mut state, mut small) = (seed.wrapping_mul(0x2545_f491_4f6c_dd1d), 0);
    let mut random = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 33) as usize % n
    };
    let outlined = scene.layers[0]["paint"]["fill-antialias"] == true;
    let paints = scene.layers[0]["paint"].clone();
    let repeats = ["fill-pattern", "line-pattern", "line-gradient"].into_iter().find(|name| !paints[name].is_null());
    for step in 0..50 {
        let mut structural = false;
        for _ in 0..1 + random(3) {
            if let Some(name) = repeats.filter(|_| random(4) == 0) {
                let by_kind = json!(["match", ["get", "kind"], 0, "missing", 1, "shape", "hatch"]);
                let on = json!(["case", ["boolean", ["feature-state", "on"], false], "cross", "hatch"]);
                let images = [J::Null, json!("hatch"), by_kind, on][random(4)].clone();
                let gradients = [J::Null, gradient("#0f0"), gradient("#f0f"), gradient("#f00")][random(4)].clone();
                scene.set_paint(name, if name == "line-gradient" { gradients } else { images });
                structural = true;
                continue;
            }
            let ty = &types[random(types.len())];
            if ty == "symbol" && random(2) == 0 {
                let on = json!(["case", ["boolean", ["feature-state", "on"], false], "#f00", "#333"]);
                let by_kind = json!(["match", ["get", "kind"], 0, "#800", 1, "#080", "#008"]);
                let color = [json!("#123"), by_kind, on][random(3)].clone();
                let number =
                    [json!(0), json!(1), json!(0.5), json!(["match", ["get", "kind"], 0, 1, 0.3])][random(4)].clone();
                match random(7) {
                    6 => scene.set_paint("text-translate", json!([random(3) * 5, 0])),
                    0 => scene.set_paint("text-color", color),
                    1 => scene.set_paint("text-halo-color", color),
                    2 => scene.set_paint("text-halo-width", number),
                    3 => scene.set_paint("text-opacity", number),
                    4 => scene.set_paint("icon-opacity", number),
                    _ => scene.set_view(View { zoom: 12. + random(3) as f64 * 0.3, ..view() }),
                }
                continue;
            }
            let ty = if ty == "symbol" { &types[0] } else { ty };
            match random(if ["line", "circle", "fill-extrusion"].contains(&ty.as_str()) || outlined { 30 } else { 26 })
            {
                26.. if ty == "fill-extrusion" => {
                    let on = json!(["case", ["boolean", ["feature-state", "on"], false], 300, 20]);
                    let height = [json!(0), json!(100), json!(["get", "key"]), on][random(4)].clone();
                    let by_kind = json!(["match", ["get", "kind"], 0, "missing", 1, "cross", "hatch"]);
                    match random(4) {
                        0 => scene.set_paint("fill-extrusion-base", json!([0, 10][random(2)])),
                        1 => scene
                            .set_paint("fill-extrusion-pattern", [J::Null, json!("hatch"), by_kind][random(3)].clone()),
                        _ => scene.set_paint("fill-extrusion-height", height),
                    }
                }
                26.. if ty == "circle" => {
                    let on = json!(["case", ["boolean", ["feature-state", "on"], false], 12, 2]);
                    let number = [json!(0), json!(3), json!(["get", "kind"]), on][random(4)].clone();
                    match random(6) {
                        0 | 1 => scene.set_paint("circle-radius", number),
                        2 | 3 => scene.set_paint("circle-stroke-width", number),
                        4 => scene.set_paint("circle-blur", json!([0., 0.3, 1.][random(3)])),
                        _ => {
                            let by_kind = json!(["match", ["get", "kind"], 0, "#800", "#008"]);
                            scene.set_paint(
                                "circle-stroke-color",
                                [json!("#123"), by_kind, by_key_color()][random(3)].clone(),
                            );
                        }
                    }
                }
                26.. if ty == "fill" => match random(4) {
                    0 => scene.set_paint("fill-antialias", json!([true, false][random(2)])),
                    1 => scene.set_paint("fill-color", json!("#0ff")),
                    _ => {
                        let on = json!(["case", ["boolean", ["feature-state", "on"], false], "#f00", "#333"]);
                        let by_kind = json!(["match", ["get", "kind"], 0, "#800", "#008"]);
                        scene.set_paint(
                            "fill-outline-color",
                            [json!(null), json!("#000"), by_kind, on][random(4)].clone(),
                        );
                    }
                },
                29.. if random(2) == 0 => {
                    let by_zoom = json!(["step", ["zoom"], ["literal", [2, 1]], 12.2, ["literal", [1, 2, 3]]]);
                    let dashes = [json!(null), json!([3, 1]), json!([2, 0]), by_zoom];
                    scene.set_paint("line-dasharray", dashes[random(4)].clone());
                }
                26.. => {
                    let on = json!(["case", ["boolean", ["feature-state", "on"], false], 12, 2]);
                    let (name, values) = match random(4) {
                        0 | 1 => ("line-width", [json!(3), json!(0), json!(["get", "kind"]), on]),
                        2 => ("line-offset", [json!(0), json!(0), json!(-4), json!(["get", "kind"])]),
                        _ => ("line-gap-width", [json!(0), json!(0), json!(5), json!(["get", "kind"])]),
                    };
                    scene.set_paint(name, values[random(4)].clone());
                }
                0 => scene.set_paint(&format!("{ty}-opacity"), json!([0.3, 0.5, 1.][random(3)])),
                1 => scene.set_paint(&format!("{ty}-translate"), json!([random(3) * 5, 0])),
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
                    scene.set_paint(&format!("{ty}-color"), colors[random(8)].clone());
                }
                5 => {
                    let kept = scene.view;
                    scene.set_view(View { bearing: 20., ..kept });
                    scene.show();
                    scene.set_view(kept);
                }
                _ => {
                    let id = scene.features[random(scene.features.len())]["id"].as_u64().unwrap() as usize;
                    let at = place(if id < 400 { id } else { random(400) });
                    scene.edit(regular(id, at, 0.002 + random(4) as f64 * 0.001, 3 + random(6)));
                }
            }
        }
        let written = scene.show();
        small += usize::from(!structural && written > 0 && written < 3000);
    }
    // Circles that sort across tiles are sent again when their number changes, and so are buildings.
    let whole = scene.layers[0]["layout"].get("circle-sort-key").is_some() || types.contains(&"fill-extrusion".into());
    assert!(small > 4 || whole, "{small} steps were small");
}

/// Buildings on the parcels, between layers that send only what changed.
fn town() -> Vec<J> {
    let mut layers = both();
    layers.push(json!({"id":"houses","type":"fill-extrusion","source":"s","paint":{"fill-extrusion-color":"#ac0",
        "fill-extrusion-height":["+",20,["*",40,["get","kind"]]],"fill-extrusion-opacity":0.5}}));
    layers.push(circle());
    layers
}

fn labelled_town() -> Vec<J> {
    let mut layers = town();
    layers.push(labels().remove(1));
    layers
}

/// A circle at each corner of the parcels.
fn circle() -> J {
    json!({"id":"dots","type":"circle","source":"s","paint":{"circle-radius":4,"circle-opacity":0.5,
        "circle-color":["match",["get","kind"],0,"#800","#008"]}})
}

fn heatmap() -> J {
    json!({"id":"heat","type":"heatmap","source":"s","paint":{"heatmap-radius":20,
        "heatmap-weight":["interpolate",["linear"],["get","key"],0,0,400,1]}})
}

fn sorted_circle() -> J {
    let mut layer = circle();
    layer["layout"] = json!({"circle-sort-key":["get","kind"]});
    layer
}

fn point(id: usize, at: [f64; 2]) -> J {
    json!({"id":id,"type":"Feature","properties":{"key":id,"kind":id % 3},"geometry":{"type":"Point","coordinates":at}})
}

/// Enough points for their tiles to be patched, where four tiles meet.
fn dots(layer: J) -> Scene {
    let mut layer = layer;
    layer["filter"] = json!(["==", ["geometry-type"], "Point"]);
    let mut scene = Scene::with(vec![layer]);
    let points = (1000..2600).map(|id| point(id, [(id % 40) as f64 * 0.002 - 0.04, (id / 40) as f64 * 0.002 - 0.09]));
    let points: Vec<J> = points.collect();
    scene.r.update_geojson("s", &points, &[]).unwrap();
    scene.features.extend(points);
    scene.set_view(View { center: [0.0003, 0.0004], ..view() });
    scene.show();
    scene
}

/// Bytes of a point: its place in the tile, and its slot.
const DOT: usize = 12;

#[test]
fn circles_send_what_changed() {
    let mut scene = dots(circle());
    let tiles = |scene: &Scene| scene.gpu.header["draws"].as_array().unwrap().len();
    assert_eq!(tiles(&scene), 4);
    assert_eq!(scene.show(), 0);
    scene.edit(point(1710, [0.0201, -0.0061]));
    assert_eq!(scene.show(), DOT);
    // The same tiles, seen from elsewhere.
    scene.set_view(View { center: [0.0013, 0.0024], ..view() });
    assert_eq!(scene.show(), 0);
    scene.set_view(View { center: [0.0013, 0.0024], zoom: 12.4, ..view() });
    assert_eq!(scene.show(), 0);
    scene.set_paint("circle-translate", json!([3, 1]));
    assert_eq!(scene.show(), 0);
    scene.set_paint("circle-color", json!(["match", ["get", "kind"], 0, "#080", "#008"]));
    assert_written(&mut scene, [("shade0", 4 * 16)]);
    scene.set_paint("circle-radius", json!(6));
    assert_written(&mut scene, [("shade1", 4 * 16)]);
    scene.set_paint("circle-radius", json!(["case", ["boolean", ["feature-state", "on"], false], 12, 6]));
    scene.show();
    scene.select(&[1710]);
    // It is in the buffers of the other tiles too.
    assert_written(&mut scene, [("shade1", 4 * 16)]);
    scene.set_paint("circle-stroke-width", json!(2));
    scene.show();
    scene.set_paint("circle-stroke-color", json!("#f00"));
    assert_written(&mut scene, [("shade2", 4 * 16)]);
}

#[test]
fn circle_stroke_channel_survives_until_the_transition_ends() {
    let mut layer = circle();
    layer["paint"]["circle-stroke-width"] = json!(2);
    layer["paint"]["circle-stroke-color"] = json!("#f00");
    let mut scene = Scene::with(vec![layer]);
    let at = |scene: &mut Scene, now: f64| {
        scene.gpu.apply(&scene.r.gpu_frame_ms(0., 0, Some(now), 300.).unwrap());
        let draws = scene.gpu.scene();
        let (_, shades) = &draws[0].2[0];
        // The fill, disk parameters and optional stroke each occupy one vec4f.
        shades[2 * 16..].to_vec()
    };
    let red = [1_f32, 0., 0., 1.].map(f32::to_le_bytes).concat();
    assert_eq!(at(&mut scene, 0.), red);
    scene.r.set_paint_property("dots", "circle-stroke-width", J::Null).unwrap();
    at(&mut scene, 1000.);
    assert_eq!(at(&mut scene, 1100.), red);
    assert!(at(&mut scene, 1400.).is_empty());
}

#[test]
fn a_heatmap_sends_what_changed() {
    let mut scene = dots(heatmap());
    assert_eq!(scene.show(), 0);
    scene.edit(point(1710, [0.0201, -0.0061]));
    assert_eq!(scene.show(), DOT);
    for (name, value, limit) in [
        ("heatmap-intensity", json!(2), 0),
        ("heatmap-opacity", json!(0.5), 4),
        ("heatmap-color", json!(["interpolate", ["linear"], ["heatmap-density"], 0, "#fff", 1, "#000"]), 4096),
        // Its points no longer have classes.
        ("heatmap-weight", json!(1), 15000),
    ] {
        scene.set_paint(name, value);
        let sent = scene.show();
        assert!(sent <= limit, "{name}: {sent} bytes");
    }
}

#[test]
fn a_heatmap_of_points_and_paths_changes_its_geometry_mode() {
    // The points of a tile stay kernels, whatever its polygons become.
    let mut scene = Scene::with(vec![heatmap()]);
    let dot = point(1710, [0.0003, 0.0004]);
    scene.r.update_geojson("s", std::slice::from_ref(&dot), &[]).unwrap();
    scene.features.push(dot);
    scene.show();
    for mode in ["line", "polygon", "point", "line"] {
        scene.layers[0]["layout"] = json!({"heatmap-geometry-mode":mode});
        scene.r.set_layout_property("heat", "heatmap-geometry-mode", mode).unwrap();
        scene.show();
        let draws = scene.gpu.header["draws"].as_array().unwrap();
        assert_eq!(draws.last().unwrap()["spans"] == 0, mode == "point");
        let shown = scene.gpu.scene();
        let kernels: usize =
            draws.iter().zip(&shown).filter(|(d, _)| d["kind"] == "kernel").map(|(_, s)| s.2.len()).sum();
        assert_eq!(kernels == 1, mode != "point", "{mode}: {kernels} kernels");
    }
}

#[test]
fn a_change_of_paint_keeps_the_circles_of_a_tile() {
    let mut scene = dots(circle());
    let work = |scene: &mut Scene| {
        crate::cache_profile::WORK.take();
        scene.gpu.apply(&scene.r.gpu_frame().unwrap());
        let work = crate::cache_profile::WORK.take();
        (work.builds, work.patches)
    };
    for (name, value) in
        [("circle-color", json!("#0f0")), ("circle-radius", json!(["get", "kind"])), ("circle-blur", json!(1))]
    {
        scene.set_paint(name, value);
        assert_eq!(work(&mut scene), (0, 0), "{name}");
    }
    scene.edit(point(1710, [0.0201, -0.0061]));
    assert_eq!(work(&mut scene), (0, 4));
    // Paint that reads the geometry needs buckets that keep it.
    scene
        .set_paint("circle-radius", json!(["case", ["within", {"type":"Polygon","coordinates":[[[-0.01,-0.01],[0.01,-0.01],[0.01,0.01],[-0.01,0.01],[-0.01,-0.01]]]}], 9, 3]));
    assert_eq!(work(&mut scene), (4, 0));
    scene.show();
}

#[test]
fn a_circle_moves_between_tiles() {
    let mut scene = dots(circle());
    // The buffers of both tiles have room for it.
    for (x, most) in [(0.0002, 3000), (-0.0002, 100), (0.0002, 100), (-0.0004, 100), (0.0101, 60_000)] {
        scene.edit(point(1700, [x, 0.0102]));
        let written = scene.show();
        assert!(written <= most, "{x}: {written}");
    }
    let mut parts = point(1700, [0., 0.]);
    for count in [3, 1, 7, 2] {
        let at: Vec<_> = (0..count).map(|i| [0.003 * i as f64 - 0.004, 0.0021]).collect();
        parts["geometry"] = json!({"type":"MultiPoint","coordinates":at});
        scene.edit(parts.clone());
        scene.show();
    }
}

#[test]
fn faint_circles_show() {
    let mut scene = Scene::with(vec![circle()]);
    for opacity in [
        json!(0.0001),
        json!(0.005),
        json!(["match", ["get", "kind"], 0, 0.005, 0.5]),
        json!(["*", 0.001, ["get", "key"]]),
    ] {
        scene.set_paint("circle-opacity", opacity.clone());
        scene.show();
        let shown = scene.gpu.scene();
        assert!(shown[0].2.iter().any(|(_, shades)| {
            (f32::from_le_bytes(shades[12..16].try_into().unwrap()) - opacity.as_f64().unwrap_or(0.005) as f32).abs()
                < 1e-7
        }));
    }
}

/// Such circles share one buffer in pixels.
#[test]
fn circles_that_sort_across_tiles_keep_their_order() {
    let mut scene = dots(sorted_circle());
    let kinds = |scene: &Scene| -> Vec<J> {
        scene.gpu.header["draws"].as_array().unwrap().iter().map(|d| d["kind"].clone()).collect()
    };
    assert_eq!(kinds(&scene), ["circle"]);
    assert_eq!(scene.show(), 0);
    scene.edit(point(1700, [0.0101, 0.0102]));
    scene.show();
    scene.edit(point(1700, [0.0102, 0.0102]));
    assert_eq!(scene.show(), 32);
    // One tile needs no such order.
    scene.set_view(View { center: [0.044, 0.044], width: 256, height: 256, ..view() });
    scene.show();
    assert_eq!(kinds(&scene), ["point"]);
    scene.set_view(View { center: [0.0003, 0.0004], ..view() });
    scene.show();
    assert_eq!(kinds(&scene), ["circle"]);
}

#[test]
fn circles_release_empty_layers() {
    let mut dots = circle();
    dots["filter"] = json!(["==", ["geometry-type"], "Point"]);
    let tint = json!({"id":"tint","type":"background","paint":{"background-opacity":0.25}});
    let mut scene = Scene::with(vec![dots, tint]);
    scene.edit(point(1000, [0.044, 0.044]));
    assert!(scene.show() > 0);
    assert_eq!(scene.show(), 0);
    scene.edit(point(1000, [10., 0.044]));
    assert_eq!(scene.show(), 0);
    assert!(scene.gpu.meshes.is_empty());
}

/// The mesh of a layer of buildings in the only tile that has some.
fn building(r: &Renderer) -> Rc<render::ExtrusionMesh> {
    let mut meshes = r.gpu.extrusions.values().filter(|m| !m.rows.is_empty());
    let mesh = Rc::clone(meshes.next().unwrap());
    assert!(meshes.next().is_none());
    mesh
}

/// Where shadows fall, in device pixels from the middle of the flat map.
fn shadows(gpu: &Gpu) -> Vec<[f64; 2]> {
    let draws = gpu.header["draws"].as_array().unwrap().iter().filter(|d| d["kind"] == "effects");
    draws
        .flat_map(|d| {
            let [c, s, dx, dy]: [f64; 4] = serde_json::from_value(d["rotation"].clone()).unwrap();
            let sun: [f64; 2] = serde_json::from_value(d["sun"].clone()).unwrap();
            let vertices = &gpu.meshes[&d["mesh"].as_u64().unwrap()]["vertex"];
            vertices.as_chunks::<16>().0.iter().map(move |v| {
                let [x, y, h] = [0, 4, 8].map(|i| f64::from(f32::from_le_bytes(v[i..i + 4].try_into().unwrap())));
                let (x, y) = (x + sun[0] * h, y + sun[1] * h);
                [x * c - y * s + dx, x * s + y * c + dy]
            })
        })
        .collect()
}

#[test]
fn null_roof_attributes_use_the_same_mesh_as_omitted_properties() {
    let mut feature = regular(1, [0.044, 0.044], 0.01, 4);
    feature["properties"] = json!({"rise":null,"direction":null});
    let mesh = |layer: &J| {
        let mut r = renderer(std::slice::from_ref(&feature), std::slice::from_ref(layer), view());
        let mut gpu = Gpu::default();
        gpu.apply(&r.gpu_frame().unwrap());
        gpu.meshes.first_key_value().unwrap().1["vertex"].clone()
    };
    let mut layer = json!({"id":"house","source":"s","type":"fill-extrusion",
        "layout":{"fill-extrusion-roof-shape":"skillion"},"paint":{"fill-extrusion-height":600}});
    let default = mesh(&layer);
    layer["layout"]["fill-extrusion-roof-direction"] = json!(["get", "direction"]);
    layer["paint"]["fill-extrusion-roof-height"] = json!(["get", "rise"]);
    assert!(mesh(&layer) == default);
    layer["paint"]["fill-extrusion-roof-height"] = json!(0);
    assert!(mesh(&layer) != default);
}

#[test]
fn sparse_building_edits_match_fresh_buffers_and_picking() {
    let layer = json!({"id":"blocks","source":"s","type":"fill-extrusion",
        "layout":{"fill-extrusion-rounded-corner-distance":12,
                  "fill-extrusion-roof-shape":["coalesce",["get","profile"],"flat"]},
        "paint":{"fill-extrusion-height":["coalesce",["get","height"],100],
                 "fill-extrusion-color":["case",["==",["get","kind"],1],"#480","#abc"],
                 "fill-extrusion-ambient-occlusion-ground-radius":12,
                 "fill-extrusion-ambient-occlusion-ground-intensity":0.6}});
    let mut scene = Scene::with(vec![layer]).defer();
    let update = |scene: &mut Scene, id: usize, height: usize, profile: &str| {
        let mut f = scene.features[id].clone();
        f["properties"] = json!({"height":height,"profile":profile,"kind":height % 3});
        scene.edit(f);
    };
    // Change distant records together, including the first and last. Neither
    // the offsets of the walls nor the geometry of old query frames may move.
    for id in [399, 0, 217] {
        update(&mut scene, id, 130, "flat");
    }
    let bytes = scene.show();
    assert!(bytes > 0 && bytes < scene.r.gpu.extrusions.values().map(|m| m.rows.len()).sum::<usize>() * 16 / 2);
    // Changing roof topology or removing the walls requires repacking.
    for (height, profile) in [(0, "flat"), (120, "gabled"), (117, "gabled"), (160, "flat"), (140, "flat")] {
        update(&mut scene, 217, height, profile);
        assert!(scene.show() > 0);
    }
    while scene.later.as_ref().is_some_and(|held| !held.is_empty()) {
        scene.ask_first();
    }
}

#[test]
fn building_delta_picks_respect_occlusion_ties_and_old_frames() {
    let layers = [json!({"id":"houses","source":"s","type":"fill-extrusion",
        "paint":{"fill-extrusion-height":["coalesce",["get","height"],10]}})];
    let mut features = parcels();
    for (id, f) in features[..2].iter_mut().enumerate() {
        *f = regular(id, view().center, 0.003, 4);
        f["properties"]["height"] = json!(500);
    }
    let mut r = renderer(&features, &layers, view());
    r.enable_feature_queries();
    r.update_geojson("s", &features[..1], &[]).unwrap();
    r.gpu_frame().unwrap();
    let initial = r.take_feature_index().unwrap();
    let buffers = building(&r).metadata_buffers();
    let base = initial.test_layer("houses").unwrap().building_base();
    let point = r#"{"bounds":[256,256,256,256]}"#;
    let rectangle = r#"{"bounds":[245,245,270,270]}"#;
    let mut held = Vec::new();
    // A tie with the unmodified first building must still prefer that building.
    for (id, h) in [(1, 600), (1, 500), (0, 300), (1, 200), (0, 500)] {
        features[id]["properties"]["height"] = json!(h);
        r.update_geojson("s", &features[id..=id], &[]).unwrap();
        r.gpu_frame().unwrap();
        let index = r.take_feature_index().unwrap();
        assert_eq!(buffers, building(&r).metadata_buffers());
        assert_eq!(index.test_layer("houses").unwrap().building_base(), base);
        let mut fresh = renderer(&features, &layers, view());
        fresh.enable_feature_queries();
        fresh.gpu_frame().unwrap();
        held.push((index, fresh.take_feature_index().unwrap()));
    }
    r.gpu_frame_at_pitch(35.).unwrap();
    let tilted = r.take_feature_index().unwrap();
    assert_eq!(tilted.test_layer("houses").unwrap().building_base(), base);
    assert!(tilted.test_layer("houses").unwrap().has_building_changes());
    assert_ne!(initial.query_json(point).unwrap(), "[]");
    for (snapshot, fresh) in held {
        for q in [point, rectangle] {
            assert_eq!(snapshot.query_json(q).unwrap(), fresh.query_json(q).unwrap());
        }
    }
}

#[test]
fn extrusion_depth_tracks_height_edits_and_frame_queries() {
    let buildings = json!({"id":"houses","source":"s","type":"fill-extrusion",
        "paint":{"fill-extrusion-height":["get","height"],"fill-extrusion-opacity":0.5,"fill-extrusion-base":["get","base"],
        "fill-extrusion-color":["get","color"]}});
    let block = |id: usize, height: f64| {
        let mut f = regular(id, [0.044, 0.044], 0.01, 4);
        f["properties"] = json!({"height":height,"base":0,"color":"#ac0"});
        f
    };
    let mut r = renderer(&[block(1, 200.), block(2, 100.)], &[buildings], view());
    r.enable_feature_queries();
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame().unwrap());
    assert!(!gpu.scene().is_empty());
    let initial = r.take_feature_index().unwrap();
    gpu.apply(&r.gpu_frame().unwrap());
    assert_eq!(gpu.written, 0);
    r.update_geojson("s", &[block(1, 20.)], &[]).unwrap();
    gpu.apply(&r.gpu_frame().unwrap());
    assert!(gpu.written > 0);
    let query = |index: &FeatureIndex| {
        let hits: J = serde_json::from_str(&index.query_json(r#"{"bounds":[256,256,256,256]}"#).unwrap()).unwrap();
        assert_eq!(hits.as_array().unwrap().len(), 1);
        hits[0]["id"].as_f64().unwrap()
    };
    assert_eq!(query(&r.take_feature_index().unwrap()), 2.);
    assert_eq!(query(&initial), 1.);
}

#[test]
fn contact_edits_keep_the_mesh_but_geometry_edits_replace_it() {
    let layer = json!({"id":"houses","source":"s","type":"fill-extrusion",
        "layout":{"fill-extrusion-rounded-corner-distance":20},
        "paint":{"fill-extrusion-height":150,"fill-extrusion-ambient-occlusion-ground-radius":10,
                 "fill-extrusion-ambient-occlusion-ground-intensity":0.6}});
    let mut r = renderer(&[regular(1, [0.044, 0.044], 0.01, 4)], &[layer], view());
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame_at_pitch(30.).unwrap());
    let held = building(&r);
    for (key, value) in [("intensity", 0.4), ("radius", 25.)] {
        let property = format!("fill-extrusion-ambient-occlusion-ground-{key}");
        r.apply_layer_edits_json(
            &json!([{"type":"paint","id":"houses","property":property,"value":value}]).to_string(),
        )
        .unwrap();
        gpu.apply(&r.gpu_frame_at_pitch(30.).unwrap());
        assert_eq!(gpu.written, 0);
        assert!(Rc::ptr_eq(&held, &building(&r)));
    }
    r.update_geojson("s", &[regular(1, [0.048, 0.044], 0.01, 4)], &[]).unwrap();
    gpu.apply(&r.gpu_frame_at_pitch(30.).unwrap());
    assert!(gpu.written > 0);
    assert!(!Rc::ptr_eq(&held, &building(&r)));
}

#[test]
fn pitch_keeps_building_vertices_and_picks_with_each_frames_camera() {
    let layer = json!({"id":"houses","source":"s","type":"fill-extrusion",
        "paint":{"fill-extrusion-height":["global-state","h"]}});
    let mut r = renderer(&[regular(1, [0.044, 0.044], 0.01, 4)], &[layer], view());
    r.enable_feature_queries();
    let mut gpu = Gpu::default();
    r.set_global_state_json(Some(r#"{"h":3000}"#)).unwrap();
    gpu.apply(&r.gpu_frame().unwrap());
    let original = r.take_feature_index().unwrap();
    let held = building(&r);
    gpu.apply(&r.gpu_frame_at_pitch(45.).unwrap());
    let tilted = r.take_feature_index().unwrap();
    assert_eq!(gpu.written, 0);
    assert!(Rc::ptr_eq(&held, &building(&r)));
    r.set_global_state_json(Some(r#"{"h":20}"#)).unwrap();
    gpu.apply(&r.gpu_frame_at_pitch(45.).unwrap());
    assert!(gpu.written > 0);
    let low = r.take_feature_index().unwrap();
    for query in [r#"{"bounds":[256,145,256,145]}"#, r#"{"bounds":[252,141,260,149]}"#] {
        assert_eq!(original.query_json(query).unwrap(), "[]");
        assert_ne!(tilted.query_json(query).unwrap(), "[]");
        assert_eq!(low.query_json(query).unwrap(), "[]");
    }
}

#[test]
fn tiled_extrusions_keep_roofs_in_place_and_preserve_feature_inputs_without_queries() {
    let buildings = json!({"id":"houses","type":"fill-extrusion","source":"s","paint":{
        "fill-extrusion-color":["match",["get","key"],1,"#ff0000","#0000ff"],
        "fill-extrusion-height":["get","meters"]}});
    let mut a = regular(1, [0.026, 0.044], 0.005, 4);
    let mut b = regular(2, [0.056, 0.044], 0.005, 4);
    let mut previous = None;
    for z in [10., 1000.] {
        a["properties"]["meters"] = json!(z);
        b["properties"]["meters"] = json!(z);
        let mut r = renderer(&[a.clone(), b.clone()], std::slice::from_ref(&buildings), View { tiled: true, ..view() });
        let mut gpu = Gpu::default();
        gpu.apply(&r.gpu_frame().unwrap());
        let (_, mesh) = gpu.meshes.first_key_value().unwrap();
        let data = mesh["vertex"].as_chunks::<16>().0;
        assert_eq!(data.len(), 12);
        for expected in [[255, 10, 10, 255], [11, 11, 255, 255]] {
            assert!(data.iter().any(|v| v[12..] == expected));
        }
        let screen = data.iter().map(|v| v[..8].to_vec()).collect::<Vec<_>>();
        if let Some(old) = previous.replace(screen.clone()) {
            assert_eq!(screen, old);
        }
    }
}

#[test]
fn roof_edits_keep_flat_meshes_and_use_the_latest_direction_for_new_slopes() {
    let mut features = [regular(1, view().center, 0.008, 4)];
    features[0]["properties"]["profile"] = json!("flat");
    let mut layer = json!({"id":"houses","source":"s","type":"fill-extrusion",
        "layout":{"fill-extrusion-rounded-corner-distance":12,
                  "fill-extrusion-roof-shape":["get","profile"],"fill-extrusion-roof-direction":15},
        "paint":{"fill-extrusion-height":300,"fill-extrusion-roof-height":45}});
    let mut r = renderer(&features, &[layer.clone()], view());
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame_at_pitch(42.).unwrap());
    let first = building(&r);
    let property = "fill-extrusion-roof-direction";
    for value in [70, 125] {
        r.set_layout_property("houses", property, json!(value)).unwrap();
        layer["layout"][property] = json!(value);
        gpu.apply(&r.gpu_frame_at_pitch(42.).unwrap());
        assert!(Rc::ptr_eq(&first, &building(&r)));
        assert_eq!(gpu.written, 0);
    }
    r.set_paint_property("houses", "fill-extrusion-roof-height", json!(125)).unwrap();
    layer["paint"]["fill-extrusion-roof-height"] = json!(125);
    gpu.apply(&r.gpu_frame_at_pitch(42.).unwrap());
    assert!(Rc::ptr_eq(&first, &building(&r)));
    features[0]["properties"]["profile"] = json!("gabled");
    r.update_geojson("s", &features, &[]).unwrap();
    for direction in [None, Some(65)] {
        if let Some(direction) = direction {
            r.set_layout_property("houses", property, json!(direction)).unwrap();
            layer["layout"][property] = json!(direction);
        }
        gpu.apply(&r.gpu_frame_at_pitch(42.).unwrap());
        assert!(gpu.written > 0);
        let mut fresh = renderer(&features, &[layer.clone()], view());
        let mut expected = Gpu::default();
        expected.apply(&fresh.gpu_frame_at_pitch(42.).unwrap());
        assert_eq!(gpu.scene(), expected.scene());
    }
}

#[test]
fn roof_direction_edits_keep_shared_and_split_footprints_distinct() {
    let features = [regular(1, view().center, 0.008, 4)];
    let houses = |id: &str| {
        json!({"id":id,"source":"s","type":"fill-extrusion",
        "layout":{"fill-extrusion-roof-shape":"flat","fill-extrusion-roof-direction":10},
        "paint":{"fill-extrusion-height":300,"fill-extrusion-roof-height":125}})
    };
    let mut layers = [houses("left"), houses("right")];
    let mut r = renderer(&features, &layers, view());
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame_at_pitch(42.).unwrap());
    for (key, value, shared) in [
        ("fill-extrusion-roof-direction", json!(50), false),
        ("fill-extrusion-roof-direction", json!(70), false),
        ("fill-extrusion-roof-direction", json!(10), true),
        ("fill-extrusion-roof-shape", json!("gabled"), false),
        ("fill-extrusion-roof-direction", json!(135), false),
    ] {
        layers[0]["layout"][key] = value.clone();
        r.set_layout_property("left", key, value).unwrap();
        assert_eq!(r.style.layers[1].bucket_id == r.style.layers[2].bucket_id, shared);
        gpu.apply(&r.gpu_frame_at_pitch(42.).unwrap());
        let mut fresh = renderer(&features, &layers, view());
        let mut expected = Gpu::default();
        expected.apply(&fresh.gpu_frame_at_pitch(42.).unwrap());
        assert!(gpu.scene() == expected.scene());
    }
}

#[test]
fn local_terrain_edits_patch_only_moved_foundations() {
    let features = [regular(1, [0.022, 0.022], 0.004, 4), regular(2, [0.066, 0.066], 0.003, 5)];
    let layers = [json!({"id":"houses","source":"s","type":"fill-extrusion",
        "layout":{"fill-extrusion-rounded-corner-distance":12},
        "paint":{"fill-extrusion-height":350}})];
    let open = || {
        let mut r = renderer(&features, &layers, view());
        r.enable_feature_queries();
        r
    };
    let bounds = [0., 0., 0.088, 0.088];
    let mut samples = vec![0.; 81];
    let mut r = open();
    let mut gpu = Gpu::default();
    r.set_gpu_terrain(bounds, [9, 9], samples.clone()).unwrap();
    gpu.apply(&r.gpu_frame_at_pitch(42.).unwrap());
    let first = building(&r);
    // The intermediate grid is never drawn. A distant edit changes no foundation.
    r.set_gpu_terrain(bounds, [9, 9], vec![200.; 81]).unwrap();
    samples[0] = 200.;
    r.set_gpu_terrain(bounds, [9, 9], samples.clone()).unwrap();
    gpu.apply(&r.gpu_frame_at_pitch(42.).unwrap());
    assert!(Rc::ptr_eq(&first, &building(&r)));
    assert_eq!(gpu.written, 3 * 16); // corner, east and south normals
    let held = r.take_feature_index().unwrap();
    let probe = r#"{"bounds":[128,340,128,340]}"#;
    let previous = held.query_json(probe).unwrap();
    for elevation in [180., -50., 0.] {
        samples[6 * 9 + 2] = elevation;
        r.set_gpu_terrain(bounds, [9, 9], samples.clone()).unwrap();
        gpu.apply(&r.gpu_frame_at_pitch(42.).unwrap());
        let grid_id = r.gpu.grid_mesh[0].unwrap().0;
        let grid: Vec<_> = gpu.header["writes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|w| w["mesh"] == grid_id)
            .map(|w| (w["offset"].as_u64().unwrap(), w["length"].as_u64().unwrap()))
            .collect();
        assert_eq!(grid, [((5 * 9 + 2) * 16, 16), ((6 * 9 + 1) * 16, 48), ((7 * 9 + 2) * 16, 16)]);
        let index = r.take_feature_index().unwrap();
        assert!(index.test_layer("houses").unwrap().has_building_changes());
        let mut fresh = open();
        fresh.set_gpu_terrain(bounds, [9, 9], samples.clone()).unwrap();
        let mut expected = Gpu::default();
        expected.apply(&fresh.gpu_frame_at_pitch(42.).unwrap());
        assert!(gpu.scene() == expected.scene());
        let reference = fresh.take_feature_index().unwrap();
        for x in (80..440).step_by(16) {
            for y in (64..448).step_by(16) {
                let q = format!(r#"{{"bounds":[{x},{y},{x},{y}]}}"#);
                assert_eq!(index.query_json(&q).unwrap(), reference.query_json(&q).unwrap());
            }
        }
        assert_eq!(held.query_json(probe).unwrap(), previous);
    }
    r.set_gpu_terrain(bounds, [9, 9], samples).unwrap();
    gpu.apply(&r.gpu_frame_at_pitch(42.).unwrap());
    assert_eq!(gpu.written, 0);
}

#[test]
fn terrain_patches_preserve_clamped_and_relocated_foundations() {
    let layers = [json!({"id":"homes","source":"s","type":"fill-extrusion",
        "paint":{"fill-extrusion-height":120}})];
    let features =
        [regular(1, [0.01, 0.01], 0.002, 4), regular(2, [0.044, 0.044], 0.002, 4), regular(3, [0.08, 0.08], 0.002, 4)];
    let open = || renderer(&features, &layers, view());
    let mut r = open();
    let mut gpu = Gpu::default();
    let mut samples = vec![0.; 13 * 9];
    let bounds = [0.02, 0.02, 0.068, 0.068];
    // The outer buildings sample clamped corners. Move the grid beneath
    // them without changing any heights, then move it back and edit it.
    for (extent, edits) in [
        (bounds, &[][..]),
        (bounds, &[(8 * 13, 95.)][..]),
        (bounds, &[(12, 130.)][..]),
        ([0., 0., 0.088, 0.088], &[][..]),
        (bounds, &[(4 * 13 + 6, 70.), (5 * 13 + 5, -15.)][..]),
        (bounds, &[(0, 25.), (8 * 13 + 12, 50.)][..]),
    ] {
        for &(i, z) in edits {
            samples[i] = z;
        }
        let mut fresh = open();
        let mut expected = Gpu::default();
        for (renderer, target) in [(&mut r, &mut gpu), (&mut fresh, &mut expected)] {
            renderer.set_gpu_terrain(extent, [13, 9], samples.clone()).unwrap();
            target.apply(&renderer.gpu_frame_at_pitch(42.).unwrap());
        }
        assert!(gpu.scene() == expected.scene());
        if extent != bounds {
            let id = r.gpu.grid_mesh[0].unwrap().0;
            assert!(gpu.header["writes"].as_array().unwrap().iter().all(|w| w["mesh"] != id));
        }
    }
}

#[test]
fn terrain_changes_are_atomic_and_pitch_does_not_leak_to_the_next_frame() {
    let layer = json!({"id":"towers","source":"s","type":"fill-extrusion","paint":{"fill-extrusion-height":220}});
    let mut r = renderer(&[regular(1, [0.044, 0.044], 0.01, 4)], &[layer], view());
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame().unwrap());
    let flat = gpu.scene();
    let bounds = [-0.02, -0.02, 0.1, 0.1];
    r.set_gpu_terrain(bounds, [2, 2], vec![400., 0., 0., 300.]).unwrap();
    gpu.apply(&r.gpu_frame_at_pitch(60.).unwrap());
    let hills = gpu.scene();
    assert_ne!(hills, flat);
    for p in [f64::NAN, -0.1, 60.1] {
        assert!(r.gpu_frame_at_pitch(p).is_err());
    }
    assert!(r.set_gpu_terrain(bounds, [2, 2], vec![1.; 3]).is_err());
    assert!(r.set_gpu_terrain(bounds, [2, 2], vec![f32::NAN; 4]).is_err());
    assert!(r.set_gpu_terrain([0.; 4], [2, 2], vec![0.; 4]).is_err());
    gpu.apply(&r.gpu_frame_at_pitch(60.).unwrap());
    assert_eq!(gpu.scene(), hills);
    assert_eq!(gpu.written, 0);
    r.set_gpu_terrain([0.; 4], [0, 0], vec![]).unwrap();
    gpu.apply(&r.gpu_frame().unwrap());
    assert_eq!(gpu.scene(), flat);
}

#[test]
fn buildings_hide_the_marks_behind_them_if_asked() {
    // 80 pixels high in the middle of the view, and marks behind it, in it, before it and beside it.
    let tower = json!({"id":"tower","type":"fill-extrusion","source":"s","paint":{"fill-extrusion-height":1500}});
    let points = json!(["==", ["geometry-type"], "Point"]);
    let mut dots = circle();
    let mut sorted = sorted_circle();
    sorted["id"] = json!("sorted");
    let mut names = labels().remove(1);
    names["layout"]["text-allow-overlap"] = json!(true);
    names["layout"]["icon-allow-overlap"] = json!(true);
    for layer in [&mut dots, &mut sorted, &mut names] {
        layer["filter"] = points.clone();
    }
    let spots = [[0.044, 0.051], [0.044, 0.044], [0.044, 0.037], [0.056, 0.051]];
    let mut features = vec![regular(9, [0.044, 0.044], 0.0045, 4)];
    features.extend(spots.iter().enumerate().map(|(i, &at)| point(i + 1, at)));
    for layers in [vec![tower.clone(), dots.clone(), sorted.clone(), names.clone()], vec![dots, sorted, names, tower]] {
        for defer in [false, true] {
            let mut r = renderer(&features, &layers, view());
            r.enable_feature_queries();
            if defer {
                r.defer_feature_hits();
            }
            let mut gpu = Gpu::default();
            let mut show = |r: &mut Renderer, hide: bool, pitch: f64| {
                r.hide_marks_behind_buildings(hide);
                gpu.apply(&r.gpu_frame_at_pitch(pitch).unwrap());
                assert_eq!(gpu.header["hidesMarks"], hide);
                (r.take_feature_index().unwrap(), gpu.scene())
            };
            let found = |r: &mut Renderer, mut index: Box<FeatureIndex>| {
                r.settle_hits();
                index.complete();
                ["dots", "sorted", "labels"].map(|layer| {
                    let query = json!({"bounds":[0,0,512,512],"layers":[layer]}).to_string();
                    let hits: Vec<J> = serde_json::from_str(&index.query_json(&query).unwrap()).unwrap();
                    let mut ids: Vec<_> =
                        hits.iter().map(|hit| hit["properties"]["key"].as_f64().unwrap() as u64).collect();
                    ids.sort_unstable();
                    ids
                })
            };
            let all = [(); 3].map(|()| vec![1, 2, 3, 4]);
            let (first, plain) = show(&mut r, false, 50.);
            // The hits of a frame stay those of its picture.
            let (hidden, _) = show(&mut r, true, 50.);
            assert_eq!(found(&mut r, first), all);
            assert_eq!(found(&mut r, hidden), [(); 3].map(|()| vec![2, 3, 4]));
            let (again, scene) = show(&mut r, false, 50.);
            assert_eq!(found(&mut r, again), all);
            assert!(scene == plain, "the numbers of the marks are the same as before");
            // From above, the tower only leans away from the middle.
            let (above, _) = show(&mut r, true, 0.);
            assert_eq!(found(&mut r, above), all);
        }
    }
}

#[test]
fn query_layer_filters_do_not_reveal_an_occluded_roof() {
    let layer =
        |id: &str, z: usize| json!({"id":id,"source":"s","type":"fill-extrusion","paint":{"fill-extrusion-height":z}});
    let mut r = renderer(&[regular(1, [0.044, 0.044], 0.01, 4)], &[layer("tall", 220), layer("low", 20)], view());
    r.enable_feature_queries();
    r.gpu_frame_at_pitch(30.).unwrap();
    let frame = r.take_feature_index().unwrap();
    let query =
        |layer: &str| frame.query_json(&json!({"bounds":[256,256,256,256],"layers":[layer]}).to_string()).unwrap();
    assert_eq!(query("low"), "[]");
    assert_ne!(query("tall"), "[]");
}

#[test]
fn the_presented_ground_keeps_its_projection_and_does_not_reorder_overlays() {
    let shape = regular(1, [0.044, 0.0234], 0.002, 4);
    let park = fill(&json!({"fill-color":"green"}), &json!({}));
    let mut r = renderer(std::slice::from_ref(&shape), std::slice::from_ref(&park), view());
    r.enable_feature_queries();
    r.defer_feature_hits();
    let mut gpu = Gpu::default();
    let level = [-0.3, -0.3, 0.4, 0.4];
    r.set_gpu_terrain(level, [2, 2], vec![0.; 4]).unwrap();
    gpu.apply(&r.gpu_frame_at_pitch(45.).unwrap());
    assert!(gpu.header["drape"].is_array());
    let mut old = r.take_feature_index().unwrap();
    r.set_gpu_terrain([0.; 4], [0, 0], vec![]).unwrap();
    // A plane needs no picture of the map.
    gpu.apply(&r.gpu_frame_at_pitch(45.).unwrap());
    assert!(gpu.header["drape"].is_null());
    gpu.apply(&r.gpu_frame().unwrap());
    assert!(gpu.header["drape"].is_null());
    let mut current = r.take_feature_index().unwrap();
    let hit = |idx: &mut FeatureIndex, y: usize| {
        idx.complete();
        let hits = idx.query_json(&json!({"bounds":[256,y,256,y]}).to_string()).unwrap();
        hits != "[]"
    };
    r.settle_hits();
    assert!(hit(&mut old, 351));
    assert!(!hit(&mut old, 376));
    assert!(!hit(&mut current, 351));
    assert!(hit(&mut current, 376));
    let houses = json!({"id":"towers","source":"s","type":"fill-extrusion","paint":{"fill-extrusion-height":220}});
    let mut r = renderer(&[shape], &[houses, park], view());
    gpu = Gpu::default();
    gpu.apply(&r.gpu_frame_at_pitch(30.).unwrap());
    assert_eq!(gpu.header["skipped"], json!([]));
    r.set_gpu_terrain(level, [2, 2], vec![0.; 4]).unwrap();
    gpu.apply(&r.gpu_frame_at_pitch(30.).unwrap());
    assert_eq!(gpu.header["skipped"][0]["layer"], "parcels");
    r.set_gpu_terrain([0.; 4], [0, 0], vec![]).unwrap();
    gpu.apply(&r.gpu_frame().unwrap());
    assert_eq!(gpu.header["skipped"], json!([]));
}

#[test]
fn map_light_turns_with_the_footprint_and_viewport_light_stays_fixed() {
    let footprint = regular(1, view().center, 0.002, 4);
    let layer = json!({"id":"towers","source":"s","type":"fill-extrusion","paint":{"fill-extrusion-height":800}});
    let mut style: J = serde_json::from_str(&document(&[footprint], &[layer])).unwrap();
    let mut shadow = |anchor: &str, bearing| {
        style["light"] = json!({"anchor":anchor,"position":[1.,0.,45.],"shadow-intensity":1.});
        let mut r = Renderer::new(&style.to_string(), View { bearing, ..view() }).unwrap();
        let mut gpu = Gpu::default();
        gpu.apply(&r.gpu_frame_at_pitch(35.).unwrap());
        assert_eq!(gpu.header["skipped"], json!([]));
        let effect = gpu.header["draws"].as_array().unwrap().iter().find(|d| d["kind"] == "effects").unwrap();
        assert!(!effect["sun"].is_null());
        let mut far = [0_f64; 2];
        for [x, y] in shadows(&gpu) {
            far = [far[0].max(x), far[1].max(y)];
        }
        far
    };
    // A light from the north casts south. Looking east rotates south to the right.
    for [x, y] in [shadow("map", 0.), shadow("viewport", 90.)] {
        assert!(y > x + 30., "{x}, {y}");
    }
    let [x, y] = shadow("map", 90.);
    assert!(x > y + 30., "{x}, {y}");
}

#[test]
fn a_rotated_pitched_frame_keeps_its_circle_hits_after_returning_to_flat() {
    let layer = json!({"id":"pins","source":"s","type":"circle","paint":{"circle-radius":8}});
    let mut r = renderer(&[point(42, [0.0646, 0.044])], &[layer], View { bearing: 90., ..view() });
    r.enable_feature_queries();
    r.defer_feature_hits();
    r.gpu_frame_at_pitch(45.).unwrap();
    let mut old = r.take_feature_index().unwrap();
    r.set_view(view());
    r.gpu_frame().unwrap();
    let mut flat = r.take_feature_index().unwrap();
    let ids = |idx: &mut FeatureIndex, x: usize, y: usize| {
        idx.complete();
        let hits: J = serde_json::from_str(&idx.query_json(&json!({"bounds":[x,y,x,y]}).to_string()).unwrap()).unwrap();
        hits.as_array().unwrap().iter().map(|h| h["id"].as_f64().unwrap()).collect::<Vec<_>>()
    };
    r.settle_hits();
    assert_eq!(ids(&mut old, 256, 180), [42.]);
    assert!(ids(&mut old, 376, 256).is_empty());
    assert_eq!(ids(&mut flat, 376, 256), [42.]);
    assert!(ids(&mut flat, 256, 180).is_empty());
}

#[test]
fn map_fixed_buildings_shadows_and_grid_reuse_buffers_across_turns() {
    let layer = json!({"id":"homes","type":"fill-extrusion","source":"s","paint":{
        "fill-extrusion-height":450,"fill-extrusion-ambient-occlusion-ground-radius":2,
        "fill-extrusion-ambient-occlusion-ground-intensity":0.5}});
    let mut doc: J = serde_json::from_str(&document(&[regular(1, view().center, 0.002, 4)], &[layer])).unwrap();
    doc["light"] = json!({"anchor":"map","shadow-intensity":0.4});
    let mut r = Renderer::new(&doc.to_string(), view()).unwrap();
    r.enable_feature_queries();
    r.set_gpu_terrain([-0.3, -0.3, 0.4, 0.4], [129, 129], vec![0.; 129 * 129]).unwrap();
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame().unwrap());
    let first = gpu.scene();
    let held = building(&r);
    assert_eq!(first.len(), 3);
    assert!(first[0].2.len() < 128 * 128 / 2);
    for (pitch, bearing) in [(42., 0.), (42., 29.), (60., 90.), (0., 0.)] {
        r.set_view(View { bearing, ..view() });
        gpu.apply(&r.gpu_frame_at_pitch(pitch).unwrap());
        assert_eq!(gpu.written, 0);
        let scene = gpu.scene();
        assert!(Rc::ptr_eq(&held, &building(&r)));
        assert_eq!(scene == first, pitch == 0.);
        assert!(!scene[0].2.is_empty());
        let index = r.take_feature_index().unwrap();
        assert_ne!(index.query_json(r#"{"bounds":[256,256,256,256]}"#).unwrap(), "[]");
    }
    r.set_gpu_terrain([-0.3, -0.3, 0.4, 0.4], [129, 129], vec![15.; 129 * 129]).unwrap();
    gpu.apply(&r.gpu_frame().unwrap());
    assert!(!Rc::ptr_eq(&held, &building(&r)));
}

#[test]
fn static_mesh_keeps_paint_slots_and_rebuilds_when_a_filter_swaps_features() {
    use crate::expression::{Object, Properties, Value};
    use crate::mvt::{Feature, FeatureId, GeomType, Geometry, Layer, encode};

    let features = (0..20)
        .map(|i| {
            let x = 100 + 180 * i;
            let ring = vec![[x, 100], [x + 100, 100], [x + 100, 200], [x, 200], [x, 100]];
            let mut props = Object::default();
            props.insert("kind".into(), Value::Number((i % 3) as f64));
            Feature {
                id: Some(FeatureId::Mvt(i as u64)),
                ty: GeomType::Polygon,
                geometry: Geometry::from_paths(vec![ring]),
                properties: Properties::Object(Arc::new(props)),
            }
        })
        .collect();
    let tile = encode(&[Layer { name: "l".into(), extent: 4096, features }]);
    let render = |filter: J, color: J| {
        let style = json!({"version":8, "sources":{"v":{"type":"vector","tiles":["https://example.test/{z}/{x}/{y}"]}},
            "layers":[{"id":"f","type":"fill","source":"v","source-layer":"l","filter":filter,
                "paint":{"fill-antialias":false,"fill-color":color}}]});
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 256)).unwrap();
        for need in r.needs() {
            r.provide(&need.url, Some(&tile));
        }
        r
    };
    let first = json!(["<", ["id"], 10]);
    let second = json!([">=", ["id"], 10]);
    let classes = json!(["match", ["get", "kind"], 0, "#f00", 1, "#0f0", "#00f"]);
    // Keep the same attribute dependency so both paints use one slot per feature.
    let mut r = render(first, json!(["rgb", ["*", ["get", "kind"], 100], 100, 150]));
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame().unwrap());
    let (id, held) = r.gpu.live.values().next().unwrap();
    assert!(!held.layout.editable());
    assert_eq!(held.hashes.capacity(), 0);
    assert_eq!(gpu.header["creates"][0]["class"], 40);
    let id = u64::from(*id);
    r.set_paint_property("f", "fill-color", classes.clone()).unwrap();
    gpu.apply(&r.gpu_frame().unwrap());
    assert_eq!(gpu.header["creates"], json!([]));
    assert!(gpu.header["writes"].as_array().unwrap().iter().all(|w| w["buffer"] != "vertex" && w["buffer"] != "index"));
    assert_eq!(gpu.meshes[&id]["class0"].len(), 40);
    let before = gpu.scene();

    r.set_filter("f", second.clone()).unwrap();
    gpu.apply(&r.gpu_frame().unwrap());
    assert_ne!(gpu.scene(), before);
    let mut fresh = Gpu::default();
    fresh.apply(&render(second, classes).gpu_frame().unwrap());
    assert_eq!(gpu.scene(), fresh.scene());
    gpu.apply(&r.gpu_frame().unwrap());
    assert_eq!(gpu.written, 0);
}

#[test]
fn compact_buffers_use_index16_elide_class_buffers_and_switch_modes() {
    // Static vector tile: exact vertex/index sizing (no +1024 padding), uint16 indices,
    // and elided class0 buffer for constant color.
    let vec_style = json!({
        "version": 8,
        "sources": {"v": {"type": "vector", "tiles": ["https://example.test/{z}/{x}/{y}.pbf"], "minzoom": 0, "maxzoom": 14}},
        "layers": [{
            "id": "f", "type": "fill", "source": "v", "source-layer": "l",
            "paint": {"fill-color": "#336699", "fill-antialias": false}
        }]
    })
    .to_string();
    let mut vr = Renderer::new(&vec_style, View::tile(0, 0, 0, 256)).unwrap();
    let ring = vec![[100, 100], [500, 100], [500, 500], [100, 500], [100, 100]];
    let tile = crate::mvt::encode(&[crate::mvt::Layer {
        name: "l".into(),
        extent: 4096,
        features: vec![crate::mvt::Feature {
            id: Some(crate::mvt::FeatureId::Mvt(1)),
            ty: crate::mvt::GeomType::Polygon,
            geometry: crate::mvt::Geometry::from_paths(vec![ring]),
            properties: crate::expression::Properties::default(),
        }],
    }]);
    for need in vr.needs() {
        vr.provide(&need.url, Some(&tile));
    }
    let mut vgpu = Gpu::default();
    vgpu.apply(&vr.gpu_frame().unwrap());
    let create = &vgpu.header["creates"][0];
    assert_eq!(create["index16"], true);
    // Single quad: 5 vertices * 12 B = 60 B (no +1024 padding), 6 u16 indices = 12 B.
    assert_eq!(create["vertex"], 60);
    assert_eq!(create["index"], 12);
    assert_eq!(create["modes"], json!([CLASS_SHARED]));
    assert_eq!(create["shades"], json!([4]));
    assert!(vgpu.header["writes"].as_array().unwrap().iter().all(|w| w["buffer"] != "class0"));

    // Dynamic paint mode transitions on an editable GeoJSON tile without rebuilding the mesh:
    // Classes -> Direct -> Shared -> Classes.
    let features: Vec<J> = (0..10).map(|i| regular(i, place(i), 0.003, 4)).collect();
    let initial = json!(["match", ["get", "kind"], 0, "#f00", 1, "#0f0", "#00f"]);
    let layer = json!({"id":"f","type":"fill","source":"s","paint":{"fill-antialias":false,"fill-color":initial}});
    let mut r = Renderer::new(&document(&features, &[layer]), view()).unwrap();
    r.enable_feature_queries();
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame().unwrap());
    let id = gpu.header["creates"][0]["mesh"].as_u64().unwrap();
    assert_eq!(gpu.modes[&id], vec![CLASS_INDEXED]);
    assert!(gpu.meshes[&id].contains_key("class0"));

    let check_matches_fresh = |r: &mut Renderer, gpu: &mut Gpu, paint_val: J| {
        r.set_paint_property("f", "fill-color", paint_val.clone()).unwrap();
        gpu.apply(&r.gpu_frame().unwrap());
        let layer =
            json!({"id":"f","type":"fill","source":"s","paint":{"fill-antialias":false,"fill-color":paint_val}});
        let mut fresh = Renderer::new(&document(&features, &[layer]), view()).unwrap();
        let mut fresh_gpu = Gpu::default();
        fresh_gpu.apply(&fresh.gpu_frame().unwrap());
        assert_eq!(gpu.scene(), fresh_gpu.scene());
    };
    check_matches_fresh(&mut r, &mut gpu, json!(["rgb", ["*", ["get", "key"], 20], 100, 150]));
    assert_eq!(gpu.modes[&id], vec![CLASS_DIRECT]);
    assert!(!gpu.meshes[&id].contains_key("class0"));

    check_matches_fresh(&mut r, &mut gpu, json!("#112233"));
    assert_eq!(gpu.modes[&id], vec![CLASS_SHARED]);
    assert!(!gpu.meshes[&id].contains_key("class0"));

    check_matches_fresh(&mut r, &mut gpu, json!(["match", ["get", "kind"], 0, "#00f", 1, "#ff0", "#f0f"]));
    assert_eq!(gpu.modes[&id], vec![CLASS_INDEXED]);
    assert!(gpu.meshes[&id].contains_key("class0"));

    // The last sample of a 256 by 256 grid uses the largest u16 index.
    for (w, h, index16) in [(129, 129, true), (256, 256, true), (257, 256, false)] {
        r.set_gpu_terrain([-0.3, -0.3, 0.4, 0.4], [w, h], vec![0.; w * h]).unwrap();
        gpu.apply(&r.gpu_frame().unwrap());
        let grid = gpu.header["creates"].as_array().unwrap().iter().find(|c| c["shades"] == json!([])).unwrap();
        assert_eq!(grid["index16"], index16);
        let bytes = if index16 { 2 } else { 4 };
        assert_eq!(grid["index"], (w - 1) * (h - 1) * 6 * bytes);
        let indices = &gpu.meshes[&grid["mesh"].as_u64().unwrap()]["index"];
        let last = ((w * h - 1) as u32).to_le_bytes();
        assert_eq!(&indices[indices.len() - 2 * bytes..indices.len() - bytes], &last[..bytes]);
    }
}

#[test]
fn one_instance_per_wall_preserves_the_projection_and_pick_triangles() {
    let layer = json!({"id":"homes","type":"fill-extrusion","source":"s","paint":{
        "fill-extrusion-height":200,"fill-extrusion-vertical-gradient":true}});
    let mut r = renderer(&[regular(1, [0.044, 0.044], 0.01, 4)], &[layer], view());
    r.enable_feature_queries();
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame().unwrap());
    let mesh = building(&r);
    let surface = &*mesh.rows.packed();
    let instances = surface.as_chunks::<3>().0;
    let walls: Vec<_> = instances.iter().filter(|r| r[2][0] == WALL_TAG).collect();
    assert_eq!(walls.len(), 4);
    assert_eq!(instances.len(), 6);
    assert_eq!(extrusion_triangles(surface).count(), 10);
    for wall in walls {
        let [a, d, c] = *wall;
        let mut triangles = extrusion_triangles(wall);
        assert_eq!(triangles.next(), Some([a, [d[0], d[1], a[2], a[3]], d]));
        assert_eq!(triangles.next(), Some([a, d, [a[0], a[1], c[1], c[2]]]));
        assert!(triangles.next().is_none());
    }
    gpu.apply(&r.gpu_frame_at_pitch(35.).unwrap());
    assert_eq!(gpu.written, 0);
}

#[test]
fn building_tree_preserves_depth_ties_box_order_and_detached_frames() {
    // Enough coincident roofs to split the tree, and one outside the first viewport.
    let layer = json!({"id":"homes","type":"fill-extrusion","source":"s",
        "paint":{"fill-extrusion-height":100}});
    let home = View { width: 192, height: 192, ..view() };
    let away = View { center: [0.071, 0.044], ..home };
    let mut features: Vec<_> = (0..17).map(|id| regular(id, home.center, 0.003, 4)).collect();
    features.push(regular(17, away.center, 0.003, 4));
    let mut r = renderer(&features, &[layer], home);
    r.enable_feature_queries();
    let at = |r: &mut Renderer, view| {
        r.set_view(view);
        r.gpu_frame().unwrap();
        r.take_feature_index().unwrap()
    };
    let first = at(&mut r, home);
    let original = building(&r);
    let moved = at(&mut r, away);
    assert!(Rc::ptr_eq(&original, &building(&r)));
    r.update_geojson("s", &[regular(17, home.center, 0.003, 4)], &[]).unwrap();
    let edited = at(&mut r, away);
    drop(r);
    let ids = |index: &FeatureIndex, query: &str| {
        let hits: Vec<J> = serde_json::from_str(&index.query_json(query).unwrap()).unwrap();
        hits.iter().map(|hit| hit["id"].as_f64().unwrap() as usize).collect::<Vec<_>>()
    };
    let point = r#"{"bounds":[96,96,96,96]}"#;
    assert!(ids(&edited, point).is_empty());
    assert_eq!(ids(&moved, point), [17]);
    assert_eq!(ids(&first, point), [0]);
    assert!(ids(&first, r#"{"bounds":[96,96,96,96],"filter":["==","key",1]}"#).is_empty());
    assert_eq!(ids(&first, r#"{"bounds":[92,92,100,100]}"#), (0..17).rev().collect::<Vec<_>>());
    assert_eq!(ids(&first, r#"{"bounds":[0,0,192,192],"filter":["==","kind",2]}"#), [14, 11, 8, 5, 2]);
}

#[test]
fn moved_building_outside_original_tree_is_pickable_after_pan() {
    let layers = [json!({"id":"homes","type":"fill-extrusion","source":"s",
        "paint":{"fill-extrusion-height":100}})];
    let mut features = parcels();
    let mut r = renderer(&features, &layers, view());
    r.enable_feature_queries();
    r.update_geojson("s", &features[..1], &[]).unwrap();
    r.gpu_frame().unwrap();
    let initial = r.take_feature_index().unwrap();
    let base = initial.test_layer("homes").unwrap().building_base();

    // The new viewport excludes the entire original tree, including the
    // old footprint. Only the replacement makes this tile visible to queries.
    let center = [0.081, 0.044];
    features[0] = regular(0, center, 0.003, 4);
    features[0]["properties"]["kind"] = json!(42);
    r.update_geojson("s", &features[..1], &[]).unwrap();
    r.gpu_frame().unwrap();
    let moved = r.take_feature_index().unwrap();
    let away = View { center, width: 32, height: 32, ..view() };
    r.set_view(away);
    r.gpu_frame().unwrap();
    let panned = r.take_feature_index().unwrap();
    drop(r);
    for index in [&moved, &panned] {
        let layer = index.test_layer("homes").unwrap();
        assert_eq!(layer.building_base(), base);
        assert!(layer.has_building_changes());
    }
    let mut fresh = renderer(&features, &layers, away);
    fresh.enable_feature_queries();
    fresh.gpu_frame().unwrap();
    let expected = fresh.take_feature_index().unwrap();
    for q in [r#"{"bounds":[16,16,16,16]}"#, r#"{"bounds":[0,0,32,32],"filter":["==","kind",42]}"#] {
        let hits = panned.query_json(q).unwrap();
        assert_ne!(hits, "[]");
        assert_eq!(hits, expected.query_json(q).unwrap());
    }
    let old = r#"{"bounds":[23,489,23,489]}"#;
    assert_ne!(initial.query_json(old).unwrap(), "[]");
    assert_eq!(moved.query_json(old).unwrap(), "[]");
}

#[test]
fn building_styles_follow_state_zoom_and_replaced_declarations() {
    let mut layer = json!({"id":"tower","type":"fill-extrusion","source":"s","paint":{
        "fill-extrusion-height":["case",["boolean",["feature-state","on"],false],600,100],
        "fill-extrusion-color":["interpolate",["linear"],["zoom"],12,"#f00",13,"#00f"]}});
    let features = [regular(1, view().center, 0.007, 4)];
    let mut r = renderer(&features, std::slice::from_ref(&layer), view());
    let frame = |r: &mut Renderer| {
        r.gpu_frame().unwrap();
        building(r)
    };
    let initial = frame(&mut r);
    r.set_view(View { center: [0.045, 0.044], ..view() });
    assert!(Rc::ptr_eq(&initial, &frame(&mut r)));
    r.set_feature_states_json(Some(r#"[{"source":"s","id":1,"state":{"on":true}}]"#)).unwrap();
    assert_ne!(initial.rows.packed(), frame(&mut r).rows.packed());
    r.clear_feature_states();
    assert_eq!(initial.rows.packed(), frame(&mut r).rows.packed());
    r.set_view(View { zoom: 12.25, ..view() });
    let zoomed = frame(&mut r);
    assert_ne!(initial.rows.packed(), zoomed.rows.packed());
    layer["paint"]["fill-extrusion-height"] = json!(450);
    let replacement = document(&features, &[layer]);
    r.set_style(&replacement).unwrap();
    let replaced = frame(&mut r);
    assert_ne!(zoomed.rows.packed(), replaced.rows.packed());
    let mut fresh = Renderer::new(&replacement, View { zoom: 12.25, ..view() }).unwrap();
    assert_eq!(replaced.rows.packed(), frame(&mut fresh).rows.packed());
}

#[test]
fn building_styles_advance_through_the_last_frame_of_a_transition() {
    let layer = json!({"id":"tower","type":"fill-extrusion","source":"s","paint":{
        "fill-extrusion-height":200,"fill-extrusion-color":"#f00"}});
    let mut r = renderer(&[regular(1, view().center, 0.007, 4)], &[layer], view());
    let at = |r: &mut Renderer, now| {
        r.gpu_frame_ms(0., 0, Some(now), 0.).unwrap();
        building(r)
    };
    let red = at(&mut r, 0.);
    r.apply_layer_edits_json(r##"[{"type":"paint","id":"tower","property":"fill-extrusion-color","value":"#00f"}]"##)
        .unwrap();
    at(&mut r, 1000.);
    let middle = at(&mut r, 1100.);
    assert_ne!(red.rows.packed(), middle.rows.packed());
    let blue = at(&mut r, 1400.);
    assert_ne!(middle.rows.packed(), blue.rows.packed());
    assert!(Rc::ptr_eq(&blue, &at(&mut r, 1500.)));
}

#[test]
fn flat_buildings_keep_vertices_and_update_picks_when_panning() {
    let layers = [json!({"id":"tower","type":"fill-extrusion","source":"s",
        "paint":{"fill-extrusion-height":700}})];
    let features = [regular(1, [0.044, 35.693], 0.007, 4)];
    let start = View { center: [0.044, 35.693], pixel_ratio: 2., ..view() };
    let mut r = renderer(&features, &layers, start);
    r.enable_feature_queries();
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame_at_pitch(40.).unwrap());
    let first = r.take_feature_index().unwrap();
    let held = building(&r);
    let mut last = Vec::new();
    for center in [[0.055, 35.693], [0.055, 35.681], start.center] {
        let moved = View { center, ..start };
        r.set_view(moved);
        gpu.apply(&r.gpu_frame_at_pitch(40.).unwrap());
        assert_eq!(gpu.written, 0);
        assert!(Rc::ptr_eq(&held, &building(&r)));

        let mut fresh = renderer(&features, &layers, moved);
        fresh.enable_feature_queries();
        let mut expected = Gpu::default();
        expected.apply(&fresh.gpu_frame_at_pitch(40.).unwrap());
        assert_eq!(gpu.header["draws"], expected.header["draws"]);
        let fresh_index = fresh.take_feature_index().unwrap();
        let current = hits(&mut fresh, fresh_index);
        assert_ne!(last, current);
        let index = r.take_feature_index().unwrap();
        assert_hits(&mut r, index, &current);
        last = current;
    }
    assert_hits(&mut r, first, &last);
}

#[test]
fn buildings_send_only_new_tiles_when_the_view_moves_or_zooms() {
    let layer = |shape: &str| {
        json!({"id":"houses","source":"s","type":"fill-extrusion",
        "layout":{"fill-extrusion-roof-shape":shape,"fill-extrusion-rounded-corner-distance":5},
        "paint":{"fill-extrusion-height":300,"fill-extrusion-ambient-occlusion-wall-intensity":0.5,
            "fill-extrusion-ambient-occlusion-wall-radius":40,"fill-extrusion-ambient-occlusion-ground-intensity":0.5,
            "fill-extrusion-ambient-occlusion-ground-radius":20,"fill-extrusion-translate":[7,-4]}})
    };
    // One in each of the four tiles around the corner, and one in a fifth.
    let at = [[0.02, 0.02], [-0.02, 0.02], [0.02, -0.02], [-0.02, -0.02], [0.13, 0.02]];
    let features: Vec<_> = (0..5).map(|i| regular(i, at[i], 0.002, 4)).collect();
    let home = View { center: [0., 0.], ..view() };
    for (shape, hills) in [("flat", false), ("gabled", false), ("dome", true)] {
        let mut doc: J = serde_json::from_str(&document(&features, &[layer(shape)])).unwrap();
        doc["light"] = json!({"anchor":"map","position":[1.,30.,45.],"shadow-intensity":0.4});
        let start = |view: View| {
            let mut r = Renderer::new(&doc.to_string(), view).unwrap();
            if hills {
                r.set_gpu_terrain([-0.3, -0.3, 0.3, 0.3], [2, 2], vec![400., 0., 0., 300.]).unwrap();
            }
            r.enable_feature_queries();
            r
        };
        let mut r = start(home);
        let mut gpu = Gpu::default();
        gpu.apply(&r.gpu_frame().unwrap());
        let whole = gpu.written;
        let mut check = |view: View, pitch: f64| {
            r.set_view(view);
            gpu.apply(&r.gpu_frame_at_pitch(pitch).unwrap());
            let mut fresh = start(view);
            let mut expected = Gpu::default();
            expected.apply(&fresh.gpu_frame_at_pitch(pitch).unwrap());
            assert!(gpu.scene() == expected.scene(), "{shape}: triangles or places differ");
            // A draped map answers only points.
            let [kept, new] = [&mut r, &mut fresh].map(|r| r.take_feature_index().unwrap());
            let mut found = 0;
            for (x, y) in (0..512).step_by(8).flat_map(|x| (0..512).step_by(8).map(move |y| (x, y))) {
                let [kept, new] =
                    [&kept, &new].map(|i| i.query_json(&json!({"bounds":[x, y, x, y]}).to_string()).unwrap());
                assert_eq!(kept, new, "{shape}: hits at {x}, {y}");
                found += usize::from(new != "[]");
            }
            assert!(found > 0);
            gpu.written
        };
        let moved = |x: f64, y: f64| View { center: [x, y], ..home };
        assert_eq!(check(moved(0.003, -0.002), 0.), 0);
        assert_eq!(check(View { pixel_ratio: 1.5, zoom: 12.8, ..home }, 0.), 0);
        assert_eq!(check(View { zoom: 12.4, bearing: 20., ..moved(0.003, 0.004) }, 40.), 0);
        let entered = check(moved(0.05, 0.), 0.);
        assert!((1..whole / 3).contains(&entered), "{shape}: {entered} of {whole}");
    }
}

#[test]
fn building_patches_across_four_tiles() {
    let center = [360. / 4096., 0.];
    let view = View { center, zoom: 16.6, pixel_ratio: 2., ..view() };
    let unit = 360. / (512. * 131072.);
    let mut features: Vec<_> = (0..1024)
        .map(|i| {
            let x = (i % 32) as f64 * 16. - 256.;
            let y = (i / 32) as f64 * 16. - 256.;
            let point = |dx: f64, dy: f64| [center[0] + (x + dx) * unit, -(y + dy) * unit];
            let mut f = parcel(i, &[point(0., 0.), point(11., 0.), point(11., 10.), point(0., 10.)]);
            f["properties"] = json!({"meters":6+i%38, "profile":"flat"});
            f
        })
        .collect();
    let layer = json!({"id":"blocks","source":"s","type":"fill-extrusion",
        "layout":{"fill-extrusion-rounded-corner-distance":2,"fill-extrusion-roof-shape":["get","profile"]},
        "paint":{"fill-extrusion-height":["get","meters"],
                 "fill-extrusion-ambient-occlusion-ground-radius":12,
                 "fill-extrusion-ambient-occlusion-ground-intensity":0.6}});
    let open = |features: &[J]| {
        let mut style: J = serde_json::from_str(&document(features, std::slice::from_ref(&layer))).unwrap();
        style["light"] = json!({"shadow-intensity":0.6});
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        r.enable_feature_queries();
        r
    };
    let mut r = open(&features);
    let mut gpu = Gpu::default();
    // Include buffered features that clip to zero rows, a corner crossing
    // and a topology change that has to repack the affected tiles.
    for (id, h) in [(8, 105), (8, 96), (528, 91), (8, 90), (528, 0), (528, 75)] {
        features[id]["properties"]["meters"] = json!(h);
        r.update_geojson("s", &features[id..=id], &[]).unwrap();
        gpu.apply(&r.gpu_frame_at_pitch(42.).unwrap());
        let index = r.take_feature_index().unwrap();
        if matches!(h, 96 | 91 | 90) {
            assert!(index.test_layer("blocks").unwrap().has_building_changes());
        }
        let mut fresh = open(&features);
        let mut expected = Gpu::default();
        expected.apply(&fresh.gpu_frame_at_pitch(42.).unwrap());
        assert!(gpu.scene() == expected.scene());
        let reference = fresh.take_feature_index().unwrap();
        for x in (4..512).step_by(16) {
            for y in (4..512).step_by(16) {
                let q = format!(r#"{{"bounds":[{x},{y},{x},{y}]}}"#);
                assert_eq!(index.query_json(&q).unwrap(), reference.query_json(&q).unwrap());
            }
        }
    }
}

#[test]
fn an_edited_building_leaves_other_tiles_alone() {
    let layer = json!({"id":"houses","source":"s","type":"fill-extrusion","paint":{"fill-extrusion-height":300}});
    let at = [[0.02, 0.02], [-0.02, 0.02], [0.02, -0.02], [-0.02, -0.02]];
    let features: Vec<_> = (0..4).map(|i| regular(i, at[i], 0.002, 4)).collect();
    let mut r = renderer(&features, &[layer], View { center: [0., 0.], ..view() });
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame().unwrap());
    let whole = gpu.written;
    r.update_geojson("s", &[regular(2, [0.021, -0.02], 0.002, 5)], &[]).unwrap();
    gpu.apply(&r.gpu_frame().unwrap());
    assert!((1..whole / 2).contains(&gpu.written), "{} of {whole}", gpu.written);
}

#[test]
fn extrusion_lighting_wall_ao_and_gradient_update_without_uploading_geometry() {
    let layer = json!({"id":"houses","source":"s","type":"fill-extrusion",
        "layout":{"fill-extrusion-roof-shape":"gabled"},
        "paint":{"fill-extrusion-height":300,"fill-extrusion-color":"#10a080",
            "fill-extrusion-roof-color":"#d77f40","fill-extrusion-roof-height":120,
            "fill-extrusion-ambient-occlusion-wall-intensity":0.5,
            "fill-extrusion-ambient-occlusion-wall-radius":40}});
    let mut doc: J = serde_json::from_str(&document(&[regular(1, [0.044, 0.044], 0.01, 4)], &[layer])).unwrap();
    doc["light"] = json!({"anchor":"viewport","position":[1.,90.,45.],"intensity":0.5,
        "ambient-intensity":0.5,"ambient-color":"#ffffff","color":"#ffffff"});
    let mut r = Renderer::new(&doc.to_string(), view()).unwrap();
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame_at_pitch(35.).unwrap());
    let held = building(&r);
    // Wall AO no longer splits each wall horizontally into two instances.
    let wall_instances = held.rows.packed().as_chunks::<3>().0.iter().filter(|row| row[2][0] == WALL_TAG).count();
    assert_eq!(wall_instances, 6);

    // Viewport-anchored light bearing rotation keeps the mesh and uploads 0 bytes.
    r.set_view(View { bearing: 45., ..view() });
    gpu.apply(&r.gpu_frame_at_pitch(35.).unwrap());
    assert_eq!(gpu.written, 0);
    assert!(Rc::ptr_eq(&held, &building(&r)));

    // Wall AO intensity/radius and vertical-gradient edits update only draw uniforms.
    for (property, value) in [
        ("fill-extrusion-ambient-occlusion-wall-intensity", json!(0.9)),
        ("fill-extrusion-ambient-occlusion-wall-radius", json!(120)),
        ("fill-extrusion-vertical-gradient", json!(false)),
        ("fill-extrusion-vertical-gradient", json!(true)),
    ] {
        r.apply_layer_edits_json(
            &json!([{"type":"paint","id":"houses","property":property,"value":value}]).to_string(),
        )
        .unwrap();
        gpu.apply(&r.gpu_frame_at_pitch(35.).unwrap());
        assert_eq!(gpu.written, 0, "{property}");
        assert!(Rc::ptr_eq(&held, &building(&r)), "{property}");
    }
}

#[test]
fn wall_ao_edits_update_only_the_target_layers_uniforms_across_tiles() {
    let features = [regular(1, [-0.02, 0.02], 0.002, 4), regular(2, [0.02, 0.02], 0.002, 5)];
    let layer = |id: &str, color: &str, amount: f64, radius: f64| {
        json!({
            "id": id, "source":"s", "type":"fill-extrusion",
            "paint":{"fill-extrusion-color":color, "fill-extrusion-height":120,
                "fill-extrusion-ambient-occlusion-wall-radius":radius,
                "fill-extrusion-ambient-occlusion-wall-intensity":amount}
        })
    };
    let make = |amount, radius| {
        renderer(
            &features,
            &[layer("a", "#f00", amount, radius), layer("b", "#00f", 0.3, 15.)],
            View { center: [0., 0.02], ..view() },
        )
    };
    let mut r = make(0.4, 10.);
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame_at_pitch(40.).unwrap());
    let held = r.gpu.extrusions.clone();
    // Edit the radius while intensity is zero, then vary intensity at zero radius.
    for (amount, radius) in [(0.7, 10.), (0., 10.), (0., 20.), (0.2, 20.), (0.2, 0.), (0.8, 0.), (0.8, 10.)] {
        r.set_paint_property("a", "fill-extrusion-ambient-occlusion-wall-intensity", amount).unwrap();
        r.set_paint_property("a", "fill-extrusion-ambient-occlusion-wall-radius", radius).unwrap();
        gpu.apply(&r.gpu_frame_at_pitch(40.).unwrap());
        assert_eq!(gpu.written, 0);
        assert!(held.iter().all(|(key, mesh)| Rc::ptr_eq(mesh, &r.gpu.extrusions[key])));
        let uniforms: Vec<_> = gpu.header["draws"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| d["kind"] == "extrusion")
            .map(|d| (d["light"]["ambient"][3].as_f64().unwrap(), d["light"]["direct"][3].as_f64().unwrap()))
            .collect();
        assert_eq!(uniforms, [(amount, radius), (amount, radius), (0.3, 15.), (0.3, 15.)]);
        let mut fresh = Gpu::default();
        fresh.apply(&make(amount, radius).gpu_frame_at_pitch(40.).unwrap());
        assert_eq!(gpu.scene(), fresh.scene());
    }
}

fn polygon_tile() -> Vec<u8> {
    crate::mvt::encode(&[crate::mvt::Layer {
        name: "l".into(),
        extent: 4096,
        features: vec![crate::mvt::Feature {
            id: Some(crate::mvt::FeatureId::Mvt(1)),
            ty: crate::mvt::GeomType::Polygon,
            geometry: crate::mvt::Geometry::from_paths(vec![vec![
                [100, 100],
                [500, 100],
                [500, 500],
                [100, 500],
                [100, 100],
            ]]),
            properties: crate::expression::Properties::default(),
        }],
    }])
}

#[test]
fn zoom_out_reuses_child_meshes_until_the_parent_arrives() {
    let style = json!({
        "version": 8,
        "sources": {"v": {"type": "vector", "tiles": ["/{z}/{x}/{y}"]}},
        "layers": [
            {"id": "road", "type": "line", "source": "v", "source-layer": "l", "minzoom": 4},
            {"id": "building", "type": "fill", "source": "v", "source-layer": "l", "maxzoom": 4}
        ]
    })
    .to_string();
    let tile = polygon_tile();
    let mut r = Renderer::new(&style, View::tile(4, 4, 4, 512)).unwrap();
    // Only the line is visible when the child loads. The fill first appears in the preview.
    assert_eq!(r.needs(), [crate::Resource { url: "/4/4/4".into() }]);
    r.provide("/4/4/4", Some(&tile));
    let parent = View::tile(3, 2, 2, 512);
    r.set_view(parent);
    assert_eq!(r.needs(), [crate::Resource { url: "/3/2/2".into() }]);
    let mut gpu = Gpu::default();
    let preview = |r: &mut Renderer| r.gpu_frame_ms(0., 0, None, 0.).unwrap();
    gpu.apply(&preview(&mut r));
    let child = gpu.scene();
    assert!(!child.is_empty() && gpu.written > 0);
    gpu.apply(&preview(&mut r));
    assert_eq!(gpu.written, 0);
    assert_eq!(gpu.scene(), child);

    r.provide("/3/2/2", Some(&tile));
    gpu.apply(&preview(&mut r));
    let mut fresh = Renderer::new(&style, parent).unwrap();
    assert_eq!(fresh.needs(), [crate::Resource { url: "/3/2/2".into() }]);
    fresh.provide("/3/2/2", Some(&tile));
    let mut expected = Gpu::default();
    expected.apply(&fresh.gpu_frame().unwrap());
    assert_ne!(gpu.scene(), child);
    assert_eq!(gpu.scene(), expected.scene());
}

#[test]
fn preview_waits_for_sprites_to_cache_geometry_and_for_labels_to_finish() {
    let style = json!({
        "version": 8, "sprite": "/sheet", "glyphs": "/{fontstack}/{range}",
        "sources": {
            "v": {"type": "vector", "tiles": ["/v/{z}/{x}/{y}"]},
            "w": {"type": "vector", "tiles": ["/w/{z}/{x}/{y}"]}
        },
        "layers": [
            {"id": "area", "type": "fill", "source": "v", "source-layer": "l"},
            {"id": "name", "type": "symbol", "source": "v", "source-layer": "l",
             "layout": {"text-field": "A", "text-font": ["Test Font"]}},
            {"id": "waiting", "type": "fill", "source": "w", "source-layer": "l"}
        ]
    })
    .to_string();
    let mut r = Renderer::new(&style, View::tile(2, 1, 1, 512)).unwrap();
    assert!(r.needs().iter().any(|n| n.url == "/v/2/1/1"));
    r.provide("/v/2/1/1", Some(&polygon_tile()));
    let buckets = |r: &Renderer| {
        let cache = r.sources["v"].buckets().unwrap().borrow();
        let tile = cache.values().next().unwrap().borrow();
        (tile.len(), tile.keys().any(|k| matches!(k, crate::render::BucketKey::Symbol { .. })))
    };
    r.gpu_frame_ms(0., 0, None, 0.).unwrap();
    assert_eq!(buckets(&r), (0, false));
    r.provide("/sheet.json", Some(b"{}"));
    r.provide("/sheet.png", Some(&crate::encode_png(&[255; 4], 1, 1).unwrap()));
    r.gpu_frame_ms(0., 0, None, 0.).unwrap();
    assert_eq!(buckets(&r), (1, false));
    assert!(r.needs().iter().any(|n| n.url == "/w/2/1/1"));
    r.provide("/w/2/1/1", None);
    for resource in r.needs() {
        r.provide(&resource.url, None);
    }
    r.gpu_frame().unwrap();
    assert_eq!(buckets(&r), (2, true));
}

#[test]
fn gpu_frame_evicts_old_tiles_beyond_cache_limit() {
    let vec_style = json!({
        "version": 8,
        "sources": {"v": {"type": "vector", "tiles": ["https://example.test/{z}/{x}/{y}.pbf"], "minzoom": 0, "maxzoom": 14}},
        "layers": [{
            "id": "f", "type": "fill", "source": "v", "source-layer": "l",
            "paint": {"fill-color": "#336699", "fill-antialias": false}
        }]
    })
    .to_string();
    let tile_bytes = polygon_tile();
    let mut r = Renderer::new(&vec_style, View::tile(4, 0, 0, 256)).unwrap();
    for x in 0..12u32 {
        r.set_view(View::tile(4, x, 0, 256));
        for need in r.needs() {
            r.provide(&need.url, Some(&tile_bytes));
        }
        r.gpu_frame().unwrap();
    }
    let cached = r.sources["v"].tiled().unwrap().tiles.len();
    assert!(cached <= crate::source::MAX_CACHED_TILES, "expected <= MAX_CACHED_TILES, got {cached}");
}

#[test]
fn images_far_away_have_coarser_tiles_without_gaps_or_overlaps() {
    let tiled = |kind: &str, more: J| {
        let mut source = json!({"type":kind,"tiles":["https://a/{z}/{x}/{y}"],"tileSize":256});
        source.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        source
    };
    let style = json!({"version":8,"sources":{"photo":tiled("raster", json!({})),"low":tiled("raster", json!({"maxzoom":9})),
        "high":tiled("raster", json!({"minzoom":13})),"hills":tiled("raster-dem", json!({})),
        "roads":{"type":"vector","tiles":["https://a/{z}/{x}/{y}"]}},"layers":[]});
    let mut most = 0;
    for (pitch, bearing, zoom) in
        [(0., 20., 12.), (45., 0., 12.4), (60., 0., 12.), (60., 33., 12.4), (60., -140., 11.6)]
    {
        let view = View { center: [179.99, 35.], zoom, bearing, width: 1024, height: 768, ..View::tile(0, 0, 0, 512) };
        let mut r = Renderer::new(&style.to_string(), View { tiled: false, ..view }).unwrap();
        r.set_gpu_pitch(pitch);
        let camera = r.screen_camera().unwrap();
        for (name, src) in &r.sources {
            let tiles = r.covering(src);
            let zooms: BTreeSet<_> = tiles.iter().map(|t| t.canonical.z).collect();
            match &**name {
                "photo" | "hills" => {
                    most = most.max(zooms.len());
                    assert!(pitch > 0. || zooms.len() == 1);
                }
                "low" => assert_eq!(zooms, [9].into()),
                _ => assert_eq!(zooms.len(), 1),
            }
            for (x, y) in (0..=16).flat_map(|x| (0..=12).map(move |y| (f64::from(x) * 64., f64::from(y) * 64.))) {
                let [lng, lat] = camera.unproject([x.clamp(1., 1023.), y.clamp(1., 767.)]).unwrap();
                let at = [crate::tile::mercator_x(lng), crate::tile::mercator_y(lat)];
                let found = tiles.iter().filter(|t| {
                    let n = 2f64.powi(t.canonical.z.into());
                    let place = [f64::from(t.canonical.x) + f64::from(t.wrap) * n, f64::from(t.canonical.y)];
                    (0..2).all(|i| (place[i]..place[i] + 1.).contains(&(at[i] * n)))
                });
                assert_eq!(found.count(), 1, "{name} at {x}, {y} with a pitch of {pitch}");
            }
        }
    }
    // The top of the view is up to 2.4 times as far away as the center.
    assert!((2..=3).contains(&most));
}

/// Two marked points on both sides of a ridge that runs from west to east, or without its heights.
struct Ridge {
    r: Renderer,
    gpu: Gpu,
}

const FRONT: [f64; 2] = [0.044, 0.04];
const BEHIND: [f64; 2] = [0.045, 0.057];

impl Ridge {
    fn new(layers: &[J], height: f32) -> Self {
        let mut r = renderer(&[point(1, FRONT), point(2, BEHIND)], layers, view());
        r.enable_feature_queries();
        let samples = (0..129).flat_map(|row| [height * (1. - (row as f32 - 64.).abs() / 4.).max(0.); 2]).collect();
        r.set_gpu_terrain([-0.15, -0.15, 0.25, 0.25], [2, 129], samples).unwrap();
        Self { r, gpu: Gpu::default() }
    }

    fn edit(&mut self, at: [f64; 2]) {
        self.r.update_geojson("s", &[point(2, at)], &[]).unwrap();
    }

    /// The layers and features that a box around the view finds, and the bytes sent.
    fn show(&mut self) -> (Vec<String>, usize) {
        self.gpu.apply(&self.r.gpu_frame_at_pitch(60.).unwrap());
        assert_eq!(self.gpu.header["skipped"], json!([]));
        let mut index = self.r.take_feature_index().unwrap();
        self.r.settle_hits();
        index.complete();
        let found = index.query_json(&json!({"bounds":[0,0,512,512]}).to_string()).unwrap();
        let found: J = serde_json::from_str(&found).unwrap();
        let name = |hit: &J| format!("{} {}", hit["layer"].as_str().unwrap(), hit["id"].as_f64().unwrap());
        let mut names: Vec<String> = found.as_array().unwrap().iter().map(name).collect();
        names.sort();
        (names, self.gpu.written)
    }
}

#[test]
fn a_ridge_hides_the_marks_behind_it_with_their_hits() {
    let sorted = json!({"id":"sorted","type":"circle","source":"s","layout":{"circle-sort-key":["get","kind"]}});
    let layers = [circle(), sorted, labels().remove(1)];
    let front = ["dots 1", "labels 1", "sorted 1"];
    let all = ["dots 1", "dots 2", "labels 1", "labels 2", "sorted 1", "sorted 2"];
    for later in [false, true] {
        let mut level = Ridge::new(&layers, 0.);
        assert_eq!(level.show().0, all);
        let mut hills = Ridge::new(&layers, 2500.);
        if later {
            hills.r.defer_feature_hits();
        }
        assert_eq!(hills.show().0, front);
        assert!(hills.gpu.header["drape"].is_null(), "nothing lies on the ground");
        let draws = hills.gpu.header["draws"].as_array().unwrap().clone();
        let marks: Vec<_> = draws.iter().filter(|d| d["kind"] == "circle" || d["kind"] == "label").collect();
        assert!(marks.len() >= 3 && marks.iter().all(|d| d["upright"] == true), "{draws:?}");
        // It comes over the ridge and goes back.
        hills.edit([0.056, 0.042]);
        assert_eq!(hills.show().0, all);
        hills.edit(BEHIND);
        assert_eq!(hills.show().0, front);
    }
}

#[test]
fn software_terrain_labels_share_ridge_visibility_and_hits() {
    for mixed in [false, true] {
        let mut layer = labels().remove(1);
        if mixed {
            layer["layout"]["text-pitch-alignment"] = json!("map");
        }
        let mut scene = Ridge::new(&[layer], 2500.);
        let query = |r: &mut Renderer| {
            let mut index = r.take_feature_index().unwrap();
            r.settle_hits();
            index.complete();
            let mut hits = Vec::new();
            for y in (0..512).step_by(2) {
                for x in [256, 262] {
                    let query = json!({"bounds":[x,y,x,y]}).to_string();
                    let found = index.query_json(&query).unwrap();
                    if found != "[]" {
                        let parsed: Vec<J> = serde_json::from_str(&found).unwrap();
                        assert!(parsed.iter().all(|f| f["id"].as_f64() == Some(1.)), "{found}");
                        hits.push((x, y, found));
                    }
                }
            }
            hits
        };
        let still = scene.r.render_at_pitch(60.).unwrap();
        let cpu = query(&mut scene.r);
        assert!(!cpu.is_empty());
        assert!(scene.r.render_at_pitch_ms(60., 0, 100., 0.).unwrap().0 == still);
        assert_eq!(query(&mut scene.r), cpu);
        scene.r.gpu_frame_at_pitch(60.).unwrap();
        assert_eq!(query(&mut scene.r), cpu);
    }
}

#[test]
fn software_terrain_has_the_marks_and_hits_of_the_gpu() {
    let mut dots = circle();
    dots["paint"]["circle-radius"] = json!(12);
    let mut flat = dots.clone();
    flat["id"] = json!("flat");
    flat["paint"]["circle-pitch-alignment"] = json!("map");
    let mut lying = labels().remove(1);
    lying["id"] = json!("lying");
    lying["layout"]["text-pitch-alignment"] = json!("map");
    lying["layout"]["text-allow-overlap"] = json!(true);
    let sets = [vec![dots.clone()], vec![labels().remove(1)], vec![flat, dots, lying, labels().remove(1)]];
    for (layers, pitch) in sets.iter().flat_map(|layers| [0., 35., 60.].map(|pitch| (layers, pitch))) {
        let hits = |r: &mut Renderer| {
            let mut index = r.take_feature_index().unwrap();
            r.settle_hits();
            index.complete();
            let at = |i: usize| [(i % 48) as f64 * 11., (i / 48) as f64 * 11.];
            let hits = (0..48 * 48).map(|i| {
                let [x, y] = at(i);
                index.query_json(&json!({"bounds":[x,y,x,y]}).to_string()).unwrap()
            });
            hits.collect::<Vec<_>>()
        };
        let mut gpu = Ridge::new(layers, 2500.);
        gpu.r.gpu_frame_at_pitch(pitch).unwrap();
        let expected = hits(&mut gpu.r);
        assert!(expected.iter().any(|hit| hit != "[]"), "pitch {pitch}, {layers:?}");
        let mut cpu = Ridge::new(layers, 2500.).r;
        cpu.prepare_perspective_at_pitch(pitch).unwrap();
        let first = cpu.render_at_pitch(pitch).unwrap();
        let found = hits(&mut cpu);
        assert!(found == expected, "pitch {pitch}, {} layers", layers.len());
        // The same camera uses the placement again. A new renderer has none.
        assert!(cpu.render_at_pitch(pitch).unwrap() == first);
        assert_eq!(hits(&mut cpu), found);
        // Frames without the ground have none of it.
        cpu.set_terrain([0.; 4], [0, 0], Vec::new()).unwrap();
        cpu.set_gpu_pitch(0.);
        let mut fresh = Ridge::new(layers, 2500.).r;
        fresh.set_terrain([0.; 4], [0, 0], Vec::new()).unwrap();
        assert!(cpu.render().unwrap() == fresh.render().unwrap(), "pitch {pitch}, {} layers", layers.len());
    }
}

#[test]
fn a_hill_hides_marks_in_software_pictures() {
    let red = |r: &mut Renderer| {
        r.prepare_perspective_at_pitch(60.).unwrap();
        let px = r.render_at_pitch(60.).unwrap();
        px.as_chunks::<4>().0.iter().filter(|p| p[0] > 200 && p[1] < 60 && p[2] < 60).count()
    };
    let mut layer = circle();
    layer["paint"] = json!({"circle-color":"#f00","circle-radius":12});
    for globe in [false, true] {
        let scene = |height: f32| {
            let mut r = Ridge::new(std::slice::from_ref(&layer), height).r;
            if globe {
                let features = [point(1, FRONT), point(2, BEHIND)];
                let mut style: J = serde_json::from_str(&document(&features, std::slice::from_ref(&layer))).unwrap();
                style["projection"] = json!({"type":"vertical-perspective"});
                r.set_style(&style.to_string()).unwrap();
            }
            r
        };
        let (level, hills) = (red(&mut scene(0.)), red(&mut scene(2500.)));
        assert!(hills > 0 && hills * 4 < level * 3, "{hills} of {level}, globe: {globe}");
    }
}

#[test]
fn marks_that_lie_on_terrain_are_in_the_picture_of_the_ground() {
    let mut flat = circle();
    flat["paint"]["circle-pitch-alignment"] = json!("map");
    let mut label = labels().remove(1);
    label["layout"]["text-pitch-alignment"] = json!("map");
    // Icons still face the viewer where only the text lies on the ground.
    for (layer, upright) in [(flat, 0), (label, 1)] {
        let mut scene = Ridge::new(&[layer], 2500.);
        scene.gpu.apply(&scene.r.gpu_frame_at_pitch(60.).unwrap());
        assert!(scene.gpu.header["drape"].is_array());
        let draws = scene.gpu.header["draws"].as_array().unwrap();
        assert_eq!(draws.iter().filter(|d| d["upright"] == true).count(), upright, "{draws:?}");
        assert!(draws.iter().any(|d| d["kind"] != "terrain" && d["upright"] != true), "{draws:?}");
    }
}

#[test]
fn a_camera_over_terrain_moves_without_sending_circles() {
    let mut scene = Ridge::new(&[circle()], 2500.);
    scene.show();
    assert_eq!(scene.show().1, 0);
    for view in [View { center: [0.0445, 0.0437], ..view() }, View { bearing: 25., ..view() }] {
        scene.r.set_view(view);
        assert_eq!(scene.show().1, 0);
    }
}

#[test]
fn a_placement_over_the_same_terrain_is_used_again() {
    let mut scene = Ridge::new(&labels()[1..], 2500.);
    let reused = |scene: &mut Ridge| {
        crate::cache_profile::WORK.take();
        scene.show();
        crate::cache_profile::WORK.take().reused_placements == 1
    };
    assert!(!reused(&mut scene));
    assert!(reused(&mut scene));
    scene.r.set_gpu_terrain([-0.15, -0.15, 0.25, 0.25], [2, 2], vec![0.; 4]).unwrap();
    assert!(!reused(&mut scene), "the ridge is gone");
    assert_eq!(scene.show().0, ["labels 1", "labels 2"]);
}

/// Hills on a globe, with something of each kind on them.
fn round_hills(exaggeration: f64, view: View) -> Renderer {
    let square = |id: usize, x: f64, y: f64, size: f64| {
        let ring = [[x, y], [x + size, y], [x + size, y + size], [x, y + size], [x, y]];
        json!({"type":"Feature","id":id,"properties":{},"geometry":{"type":"Polygon","coordinates":[ring]}})
    };
    let around = |i: usize, step: f64| {
        [0, 1].map(|k| view.center[k] + ([i % 9, i / 9][k] as f64 - 4.) * step * 360. / 2f64.powf(view.zoom))
    };
    let data = |features: Vec<J>| json!({"type":"geojson","data":{"type":"FeatureCollection","features":features}});
    let squares: Vec<J> =
        (0..81).map(|i| (i, around(i, 0.1))).map(|(i, [x, y])| square(i, x, y, 20. / 2f64.powf(view.zoom))).collect();
    let spots: Vec<J> = (0..81).map(|i| (i, around(i, 0.1))).map(|(i, at)| {
        json!({"type":"Feature","id":500 + i,"properties":{},"geometry":{"type":"Point","coordinates":at}})
    }).collect();
    let mut style = json!({"version":8,"projection":{"type":"vertical-perspective"},
        "sources":{"hills":{"type":"raster-dem","encoding":"mapbox","tileSize":256,"tiles":["https://a/{z}/{x}/{y}"]},
            "s":data(squares),"p":data(spots)},
        "layers":[{"id":"sky","type":"background","paint":{"background-color":"white"}},
            {"id":"land","type":"fill","source":"s","paint":{"fill-color":"red"}},
            {"id":"edges","type":"line","source":"s"},
            {"id":"town","type":"fill-extrusion","source":"s","filter":["==",["%",["id"],7],0],"paint":{"fill-extrusion-height":300}},
            {"id":"dots","type":"circle","source":"p","paint":{"circle-radius":6}}]});
    if exaggeration > 0. {
        style["terrain"] = json!({"source":"hills","exaggeration":exaggeration});
    }
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    r.enable_feature_queries();
    r
}

/// Give all elevations, which have a period of a tile, and prepare a frame.
fn climb(r: &mut Renderer, gpu: &mut Gpu, pitch: f64) {
    let data = (0..64 * 64)
        .flat_map(|i| {
            let at = |v: usize| ((v as f64 + 0.5) / 64. * std::f64::consts::TAU).sin();
            let code = ((500. + 400. * at(i % 64) * at(i / 64) + 10000.) * 10.).round() as u32;
            [(code >> 16) as u8, (code >> 8) as u8, code as u8, 255]
        })
        .collect::<Vec<u8>>();
    let png = crate::encode_png(&data, 64, 64).unwrap();
    r.set_gpu_pitch(pitch);
    for _ in 0..8 {
        r.settle_gpu_ground();
        let needs = r.needs();
        assert!(needs.len() < 100, "{} tiles are far more than the view shows", needs.len());
        for need in needs {
            r.provide(&need.url, Some(&png));
        }
    }
    gpu.apply(&r.gpu_frame_at_pitch(pitch).unwrap());
}

#[test]
fn a_globe_shows_the_terrain_of_its_style() {
    for (zoom, lat, bearing, pitch) in
        [(1., 20., 0., 0.), (5., 35., 30., 50.), (12., 47., -100., 60.), (3., 75., 0., 40.), (10., 0., 0., 0.)]
    {
        let view = View { center: [139., lat], zoom, bearing, tiled: false, ..view() };
        let mut r = round_hills(3., view);
        let mut gpu = Gpu::default();
        climb(&mut r, &mut gpu, pitch);
        let draws = gpu.header["draws"].as_array().unwrap();
        let kinds: BTreeSet<_> = draws.iter().map(|d| d["kind"].as_str().unwrap()).collect();
        assert_eq!(gpu.header["skipped"], json!([]), "{zoom}");
        assert!(
            ["terrain", "fill", "line", "extrusion", "point"].iter().all(|k| kinds.contains(k)),
            "{zoom} {kinds:?}"
        );
        assert!(gpu.header["bent"].is_array() && gpu.header["drape"].is_array());
        // At rest, nothing is sent again.
        climb(&mut r, &mut gpu, pitch);
        assert_eq!(gpu.written, 0, "{zoom}");
    }
}

#[test]
fn a_globe_with_terrain_moves() {
    let at = |zoom, center, bearing| View { center, zoom, bearing, tiled: false, ..view() };
    for (exaggeration, cameras) in [
        (
            3.,
            vec![
                (at(13., [139.7, 35.6], 0.), 55.),
                (at(13., [139.703, 35.602], 0.), 55.),
                (at(13.4, [139.7, 35.6], 70.), 40.),
                (at(13., [139.7, 35.6], 0.), 0.),
            ],
        ),
        (
            1e-9,
            vec![
                (at(1., [139.7, 35.6], 0.), 0.),
                (at(2.4, [139.7, 35.6], 30.), 0.),
                (at(5., [139.7, 35.6], 0.), 50.),
                (at(3., [100., 72.], 0.), 40.),
                (at(2.4, [139., 80.], 0.), 20.),
            ],
        ),
        (
            200.,
            vec![
                (at(4.6, [139.7, 35.6], 0.), 55.),
                (at(4.6, [141., 35.], 0.), 55.),
                (at(2.5, [139.7, 35.6], 0.), 0.),
                (at(4., [30., 78.], 0.), 45.),
            ],
        ),
        (3., vec![(at(0.5, [139.7, 35.6], 0.), 60.)]),
        // Any turn of the longitude, on a globe and in a transition from it.
        (
            3.,
            vec![
                (at(13., [139.7, 35.6], 0.), 0.),
                (at(11.3, [180., 35.6], 0.), 0.),
                (at(11.6, [-180., 35.6], 0.), 45.),
                (at(11.6, [499.7, 35.6], 30.), 45.),
                (at(7.9, [200., 10.], 0.), 45.),
                (at(7.9, [-220.3, 35.6], 0.), 0.),
            ],
        ),
    ] {
        let mut r = round_hills(exaggeration, cameras[0].0);
        let mut gpu = Gpu::default();
        for (view, pitch) in cameras {
            r.set_view(view);
            climb(&mut r, &mut gpu, pitch);
            // From far away, the picture of the ground cannot have all that a tilted camera sees.
            let level = gpu.header["skipped"].as_array().unwrap().iter().any(|s| s["layer"] == "terrain");
            assert_eq!(level, view.zoom < 1., "{exaggeration} {} {pitch}", view.zoom);
            assert_eq!(gpu.header["bent"].is_array(), !level);
        }
    }
}

#[test]
fn an_edit_on_a_globe_with_terrain_has_the_hits_of_a_new_map() {
    let view = View { center: [139.7, 35.6], zoom: 12., tiled: false, ..view() };
    let edit = |i: i32| {
        let (id, [x, y]) = (30 + i % 3 * 10, [139.68 + f64::from(i) * 0.004, 35.6]);
        let ring = [[x, y], [x + 0.02, y], [x + 0.02, y + 0.02], [x, y]];
        json!({"type":"Feature","id":id,"properties":{},"geometry":{"type":"Polygon","coordinates":[ring]}})
    };
    for pitch in [0., 60.] {
        let (mut r, mut gpu) = (round_hills(3., view), Gpu::default());
        climb(&mut r, &mut gpu, pitch);
        for i in 0..5 {
            r.update_geojson("s", &[edit(i)], &[]).unwrap();
            gpu.apply(&r.gpu_frame_at_pitch(pitch).unwrap());
            // An edit can make room for more, and then sends its tile.
            assert!(gpu.written < 20_000, "{} bytes for one feature", gpu.written);
        }
        let index = r.take_feature_index().unwrap();
        let (mut fresh, mut other) = (round_hills(3., view), Gpu::default());
        fresh.update_geojson("s", &(2..5).map(edit).collect::<Vec<_>>(), &[]).unwrap();
        climb(&mut fresh, &mut other, pitch);
        let expected = fresh.take_feature_index().unwrap();
        let mut found = 0;
        for at in (0..32 * 32).map(|i| [i % 32, i / 32].map(|v| v * 16 + 5)) {
            let query = json!({"bounds":[at[0], at[1], at[0], at[1]]}).to_string();
            let hits = expected.query_json(&query).unwrap();
            assert_eq!(index.query_json(&query).unwrap(), hits, "{pitch} {at:?}");
            found += usize::from(hits != "[]");
        }
        assert!(found > 100, "{found}");
    }
}

#[test]
fn an_edit_on_a_globe_bends_only_what_changed_for_its_hits() {
    let view = View { center: [10., 20.], zoom: 2., width: 512, height: 512, tiled: false, ..view() };
    // Enough in each tile for it to be patched.
    let cell = |i: usize| [(i % 100) as f64 * 3.6 - 180., (i / 100) as f64 * 3.5 - 70.];
    let square = |i: usize, dx: f64, kind: usize| {
        let mut f = regular(i, [cell(i)[0] + 1.8 + dx, cell(i)[1] + 1.7], 1.6, 4);
        f["properties"] = json!({"kind":kind});
        f
    };
    let new = |features: &[J]| {
        let shown = json!(["!=", ["get", "kind"], 9]);
        let mut style: J = serde_json::from_str(&document(
            features,
            &[
                json!({"id":"land","type":"fill","source":"s","filter":shown,"paint":{"fill-color":"red"}}),
                json!({"id":"edges","type":"line","source":"s","paint":{"line-width":["+",2,["get","kind"]]}}),
            ],
        ))
        .unwrap();
        style["projection"] = json!({"type":"globe"});
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        r.enable_feature_queries();
        r
    };
    let mut features: Vec<J> = (0..4000).map(|i| square(i, 0., i % 3)).collect();
    let mut r = new(&features);
    r.gpu_frame().unwrap();
    r.take_feature_index().unwrap().query_json(r#"{"bounds":[0,0,512,512]}"#).unwrap();
    let mut points = 0;
    // One in view that moves, hides and comes back, and one that is behind the globe.
    for (i, dx, kind) in [(2553, 3., 1), (2553, 3., 9), (2553, -2., 2), (2451, 2., 0), (2599, 1., 1)] {
        features[i] = square(i, dx, kind);
        r.update_geojson("s", &[features[i].clone()], &[]).unwrap();
        crate::cache_profile::WORK.take();
        r.gpu_frame().unwrap();
        let index = r.take_feature_index().unwrap();
        let work = crate::cache_profile::WORK.take();
        assert_eq!(work.builds, 0, "the other features of the tile stay as they are");
        points += work.projected_points;
        let mut fresh = new(&features);
        fresh.gpu_frame().unwrap();
        let expected = fresh.take_feature_index().unwrap();
        let mut found = 0;
        for at in (0..32 * 32).map(|i| [i % 32, i / 32].map(|v| v * 16 + 5)) {
            let query = json!({"bounds":[at[0], at[1], at[0], at[1]]}).to_string();
            let hits = expected.query_json(&query).unwrap();
            assert_eq!(index.query_json(&query).unwrap(), hits, "{i} {dx} {kind} {at:?}");
            found += usize::from(hits != "[]");
        }
        assert!(found > 300, "{found}");
    }
    assert!(points < 20_000, "{points} points were projected");
}

#[test]
fn software_perspective_shares_mesh_hits_and_restores_flat_frames() {
    let layer = json!({"id":"tower","source":"s","type":"fill-extrusion",
        "paint":{"fill-extrusion-color":"red","fill-extrusion-height":3000}});
    let mut r = renderer(&[regular(1, [0.044, 0.044], 0.01, 4)], &[layer], view());
    r.enable_feature_queries();
    let flat = r.render().unwrap();
    let at = (145 * 512 + 256) * 4;
    assert_eq!(&flat[at..at + 4], &[255; 4]);
    let tilted = r.render_at_pitch(45.).unwrap();
    assert_ne!(&tilted[at..at + 4], &[255; 4]);
    let q = r#"{"bounds":[256,145,256,145]}"#;
    let hits = r.take_feature_index().unwrap().query_json(q).unwrap();
    assert_ne!(hits, "[]");
    r.gpu_frame_at_pitch(45.).unwrap();
    assert_eq!(hits, r.take_feature_index().unwrap().query_json(q).unwrap());
    r.set_terrain([-0.02, -0.02, 0.1, 0.1], [2, 2], vec![2000., 0., 0., 500.]).unwrap();
    assert!(r.render_at_pitch(45.).unwrap() != tilted);
    r.set_terrain([0.; 4], [0, 0], vec![]).unwrap();
    r.set_gpu_pitch(0.);
    assert!(r.render().unwrap() == flat);
    assert!(r.render_at_pitch(f64::NAN).is_err());
}

#[test]
fn software_perspective_has_a_scratch_budget() {
    let v = View { width: 4096, height: 4096, ..view() };
    let mut r = renderer(&[], &[], v);
    r.set_terrain([-1., -1., 1., 1.], [2, 2], vec![0.; 4]).unwrap();
    std::assert_matches!(r.render_at_pitch(45.), Err(Error::Unsupported(s)) if s.contains("32 MiB"));
    r.set_view(view());
    assert!(!r.set_gpu_pitch(0.));
    r.gpu_frame_at_pitch(60.).unwrap();
    assert_eq!(r.render_at_pitch(45.).unwrap().len(), 512 * 512 * 4);
}

#[test]
fn software_globe_pitch_and_terrain_move_the_map_and_hits() {
    let doc = json!({"version":8,"projection":{"type":"globe"},
       "sources":{"s":{"type":"geojson","data":{"type":"Feature","id":7,"properties":{},
       "geometry":{"type":"Point","coordinates":[0.,0.012]}}}},
       "layers":[{"id":"dot","type":"circle","source":"s","paint":{"circle-radius":8,"circle-color":"red"}}]});
    let mut r =
        Renderer::new(&doc.to_string(), View { center: [0., 0.], width: 256, height: 256, zoom: 11.4, ..view() })
            .unwrap();
    r.enable_feature_queries();
    let mut gpu = Gpu::default();
    for zoom in [11.4, 11.] {
        r.set_view(View { center: [0., 0.], width: 256, height: 256, zoom, ..view() });
        let mut positions = Vec::new();
        for high in [false, true, false] {
            if high {
                r.set_terrain([-0.2, -0.024, 0.2, 0.024], [2, 5], vec![0., 0., 1200., 1200., 0., 0., 0., 0., 0., 0.])
                    .unwrap();
            } else {
                r.set_terrain([0.; 4], [0, 0], vec![]).unwrap();
            }
            let pixels = r.render_at_pitch(45.).unwrap();
            let rows: Vec<_> = (0..256).filter(|y| pixels[(y * 256 + 128) * 4 + 3] > 200).collect();
            assert!(!rows.is_empty(), "{zoom} {high}");
            let y = rows[rows.len() / 2];
            positions.push(y);
            let query = json!({"bounds":[128,y,128,y]}).to_string();
            assert!(r.take_feature_index().unwrap().query_json(&query).unwrap().contains("dot"));
            gpu.apply(&r.gpu_frame_at_pitch(45.).unwrap());
            assert_eq!(gpu.header["skipped"], json!([]));
            assert_eq!(gpu.header["bent"].is_array(), high);
            assert!(r.take_feature_index().unwrap().query_json(&query).unwrap().contains("dot"));
        }
        assert!(positions[1] + 8 < positions[0], "{positions:?}");
        assert_eq!(positions[0], positions[2]);
    }
}

#[test]
fn software_globe_lines_follow_altitude_and_terrain() {
    for zoom in [11., 11.5, 12.] {
        let [ground, absolute] = ["ground", "absolute"].map(|mode| {
            let doc = json!({"version":8,"projection":{"type":"globe"},
                "sources":{"s":{"type":"geojson","heightMode":mode,"data":{
                    "type":"LineString","coordinates":[[-0.02,0.002,1200.],[0.02,0.002,1200.]]}}},
                "layers":[{"id":"bridge","type":"line","source":"s","paint":{"line-color":"red","line-width":8}}]});
            let mut r =
                Renderer::new(&doc.to_string(), View { center: [0., 0.], width: 256, height: 256, zoom, ..view() })
                    .unwrap();
            r.enable_feature_queries();
            r.set_terrain([-0.2, -0.2, 0.2, 0.2], [2, 2], vec![600.; 4]).unwrap();
            let pixels = r.render_at_pitch(45.).unwrap();
            let y = (0..256)
                .find(|y| {
                    let i = (y * 256 + 130) * 4;
                    pixels[i] > 220 && pixels[i + 1] < 30
                })
                .unwrap()
                + 3;
            let q = json!({"bounds":[130,y,130,y]}).to_string();
            let hits = r.take_feature_index().unwrap().query_json(&q).unwrap();
            assert!(hits.contains("bridge"), "{zoom} {mode} {y} {hits}");
            let mut gpu = Gpu::default();
            gpu.apply(&r.gpu_frame_at_pitch(45.).unwrap());
            assert_eq!(gpu.header["skipped"], json!([]));
            assert_eq!(r.take_feature_index().unwrap().query_json(&q).unwrap(), hits);
            y
        });
        assert!(ground + 6 < absolute, "{zoom} {ground} {absolute}");
    }
}

#[test]
fn software_globe_buildings_follow_zoom_and_visibility() {
    let layer = json!({"id":"tower","source":"s","type":"fill-extrusion",
        "paint":{"fill-extrusion-color":"red","fill-extrusion-height":160,"fill-extrusion-opacity":0.5}});
    let mut doc: J = serde_json::from_str(&document(&[regular(7, view().center, 0.003, 4)], &[layer])).unwrap();
    let q = r#"{"bounds":[128,128,128,128]}"#;
    for (projection, min, hidden) in [
        ("globe", 0., false),
        ("globe", 14., false),
        ("vertical-perspective", 0., false),
        ("vertical-perspective", 0., true),
    ] {
        doc["projection"] = json!({"type":projection});
        doc["layers"][1]["minzoom"] = json!(min);
        doc["layers"][1]["layout"] = json!({"visibility":if hidden { "none" } else { "visible" }});
        let mut r = Renderer::new(&doc.to_string(), view()).unwrap();
        r.enable_feature_queries();
        let mut gpu = Gpu::default();
        for zoom in [11., 11.5, 12., 14., 11.] {
            r.set_view(View { width: 256, height: 256, zoom, bearing: 31., ..view() });
            let visible = !hidden && zoom >= min;
            let label = (projection, min, hidden, zoom);
            assert_eq!(
                r.set_gpu_pitch(45.),
                !visible || (cfg!(feature = "cpu-extrusion") && projection == "globe" && zoom >= 12.),
                "{label:?}"
            );
            let pixels = r.render_at_pitch(45.).unwrap();
            let center = (128 * 256 + 128) * 4;
            let pixel = &pixels[center..center + 4];
            if visible {
                assert!(pixel[0] > pixel[1] && (126..=140).contains(&pixel[1]), "{label:?} {pixel:?}");
            } else {
                assert_eq!(pixel, [255; 4], "{label:?}");
            }
            let hits = r.take_feature_index().unwrap().query_json(q).unwrap();
            assert_eq!(hits.contains("tower"), visible, "{label:?} {hits}");
            gpu.apply(&r.gpu_frame_at_pitch(45.).unwrap());
            assert_eq!(gpu.header["skipped"], json!([]));
            assert_eq!(r.take_feature_index().unwrap().query_json(q).unwrap(), hits, "{label:?}");
        }
    }
}

#[test]
fn software_globe_buildings_stand_on_the_terrain_with_or_without_queries() {
    let layer = json!({"id":"tower","source":"s","type":"fill-extrusion",
        "paint":{"fill-extrusion-color":"red","fill-extrusion-height":500}});
    let mut doc: J = serde_json::from_str(&document(&[regular(7, [0., 0.012], 0.003, 4)], &[layer])).unwrap();
    doc["projection"] = json!({"type":"globe"});
    let mut r =
        Renderer::new(&doc.to_string(), View { center: [0., 0.], width: 256, height: 256, zoom: 11.4, ..view() })
            .unwrap();
    let mut positions = Vec::new();
    for high in [false, true] {
        if high {
            r.set_terrain([-0.2, -0.024, 0.2, 0.024], [2, 5], vec![0., 0., 1200., 1200., 0., 0., 0., 0., 0., 0.])
                .unwrap();
        }
        let pixels = r.render_at_pitch(45.).unwrap();
        r.enable_feature_queries();
        assert_eq!(r.render_at_pitch_ms(45., 0, 100., 0.).unwrap().0, pixels);
        let rows: Vec<_> = (0..256).filter(|y| pixels[(y * 256 + 128) * 4 + 1] < 80).collect();
        assert!(rows.len() > 12, "{high} {rows:?}");
        let y = rows[rows.len() / 2];
        positions.push(y);
        let q = json!({"bounds":[128,y,128,y]}).to_string();
        let hits = r.take_feature_index().unwrap().query_json(&q).unwrap();
        assert!(hits.contains("tower"), "{high} {y} {hits}");
        r.gpu_frame_at_pitch(45.).unwrap();
        assert_eq!(r.take_feature_index().unwrap().query_json(&q).unwrap(), hits);
    }
    assert!(positions[1] + 8 < positions[0], "{positions:?}");
}

#[test]
fn software_projected_buildings_use_the_output_extent() {
    let layer = json!({"id":"tower","source":"s","type":"fill-extrusion",
        "paint":{"fill-extrusion-color":"red","fill-extrusion-height":2000}});
    let mut r = renderer(&[regular(1, [0.044, 0.044], 0.006, 4)], &[layer], view());
    let mut crs = crate::reproject::ProjectedView::fit(
        &ml2d_projection::test_crs::geographic(),
        [0.004, 0.024, 0.084, 0.064],
        256,
        2.,
        0,
    );
    crs.bearing = 19.;
    r.set_projected_view(&crs).unwrap();
    r.enable_feature_queries();
    assert_eq!(r.set_gpu_pitch(0.), cfg!(feature = "cpu-extrusion"));
    assert!(!r.set_gpu_pitch(40.));
    for terrain in [false, true] {
        if terrain {
            r.set_terrain([-0.05, -0.05, 0.15, 0.15], [2, 2], vec![300.; 4]).unwrap();
        }
        let pixels = r.render_at_pitch(40.).unwrap();
        assert_eq!(pixels.len(), 512 * 256 * 4);
        let q = r#"{"bounds":[128,34,128,34]}"#;
        let offset = (68 * 512 + 256) * 4;
        assert!(pixels[offset] > pixels[offset + 1]);
        let hits = r.take_feature_index().unwrap().query_json(q).unwrap();
        assert!(hits.contains("tower"));
        r.gpu_frame_at_pitch(40.).unwrap();
        assert_eq!(r.take_feature_index().unwrap().query_json(q).unwrap(), hits);
    }
}

#[test]
fn software_perspective_uses_shared_patterned_buildings_and_restores_pitch() {
    let layers = [json!({"id":"tower","source":"s","type":"fill-extrusion",
        "paint":{"fill-extrusion-pattern":"hatch","fill-extrusion-height":1200,
            "fill-extrusion-opacity":["case",["==",["id"],1],0.25,0.75]}})];
    let features = [regular(1, [0.026, 0.044], 0.01, 4), regular(2, [0.062, 0.044], 0.01, 4)];
    let mut r = renderer(&features, &layers, view());
    r.enable_feature_queries();
    assert!(r.set_pitch(20.));
    let original = r.render().unwrap();
    let pixels = r.render_at_pitch(55.).unwrap();
    assert!(pixels != original);
    let query = r#"{"bounds":[0,0,512,512]}"#;
    let hits = r.take_feature_index().unwrap().query_json(query).unwrap();
    assert_ne!(hits, "[]");
    assert_eq!(r.screen_camera().unwrap().pitch, 20.);
    assert!(r.render().unwrap() == original);
    if cfg!(feature = "cpu-extrusion") {
        assert!(r.set_pitch(55.));
        assert!(r.render().unwrap() == pixels);
        assert_eq!(r.take_feature_index().unwrap().query_json(query).unwrap(), hits);
    }
    // Prepare the same tile cover that render_at_pitch will draw.
    r.set_pitch(0.);
    r.prepare_perspective_at_pitch(55.).unwrap();
    assert_eq!(r.screen_camera().unwrap().pitch, 55.);
    assert!(r.render_at_pitch(55.).unwrap() == pixels);
}

#[test]
fn software_terrain_shows_the_map_as_far_as_the_ground() {
    let layers = [
        json!({"id":"all","type":"background","paint":{"background-color":"blue"}}),
        json!({"id":"area","source":"s","type":"fill","paint":{"fill-color":"red"}}),
        json!({"id":"edge","source":"s","type":"line","paint":{"line-color":"white","line-width":3}}),
    ];
    let features = [regular(1, [0.044, 0.064], 0.02, 40), regular(2, [0.044, 0.15], 0.03, 5)];
    let mut r = renderer(&features, &layers, view());
    let bounds = [-3., -3., 3., 3.];
    for (pitch, bearing) in [(30., 0.), (60., 25.)] {
        r.set_view(View { bearing, ..view() });
        r.set_terrain([0.; 4], [0, 0], vec![]).unwrap();
        let level = r.render_at_pitch(pitch).unwrap();
        // The same picture, whether it is drawn or laid on level ground at any height.
        r.set_terrain(bounds, [2, 2], vec![700.; 4]).unwrap();
        let laid = r.render_at_pitch(pitch).unwrap();
        let off = level.iter().zip(&laid).map(|(a, b)| a.abs_diff(*b)).max();
        assert!(off <= Some(1), "{pitch} {off:?}");
        // Hills and valleys show what is outside the level view, not the color of ground without a map.
        let n = 97;
        let wave = |i: usize| (i as f32 * 2.1).sin();
        let hills = (0..n * n).map(|i| 1500. * wave(i % n) * wave(i / n)).collect();
        r.set_terrain([-0.5, -0.5, 0.6, 0.6], [n, n], hills).unwrap();
        let hilly = r.render_at_pitch(pitch).unwrap();
        assert!(hilly != laid);
        let bare = hilly.as_chunks::<4>().0.iter().filter(|p| **p == [202, 219, 184, 255]).count();
        assert_eq!(bare, 0, "{pitch}");
        assert!(r.render_at_pitch(pitch).unwrap() == hilly);
    }
}

#[test]
fn software_terrain_circle_and_symbol_hits_follow_style_order() {
    let dot = json!({"id":"marker","type":"circle","source":"s",
        "paint":{"circle-radius":11,"circle-color":"red","circle-pitch-scale":"viewport"}});
    let icon = json!({"id":"pin","type":"symbol","source":"s",
        "layout":{"icon-image":"dot","icon-allow-overlap":true}});
    for projected in [false, true] {
        for top in ["marker", "pin"] {
            let mut layers = [dot.clone(), icon.clone()];
            if top == "marker" {
                layers.reverse();
            }
            let mut r =
                renderer(&[point(7, [0., 0.])], &layers, View { center: [0., 0.], width: 256, height: 256, ..view() });
            if projected {
                let mut v = crate::reproject::ProjectedView::fit(
                    &ml2d_projection::test_crs::geographic(),
                    [-0.03, -0.03, 0.03, 0.03],
                    256,
                    2.,
                    0,
                );
                v.bearing = 23.;
                r.set_projected_view(&v).unwrap();
            }
            r.enable_feature_queries();
            r.set_terrain([-0.06, -0.06, 0.06, 0.06], [2, 2], vec![500.; 4]).unwrap();
            let query = |r: &mut Renderer| {
                let index = r.take_feature_index().unwrap();
                let q = |x| {
                    let hits = index.query_json(&json!({"bounds":[x,128,x,128]}).to_string()).unwrap();
                    serde_json::from_str::<Vec<J>>(&hits).unwrap()
                };
                let found = q(128);
                assert_eq!(found.len(), 2, "{projected} {top} {found:?}");
                assert_eq!(found[0]["layer"], top);
                assert_eq!(q(138)[0]["layer"], "marker");
                assert!(q(141).is_empty());
                found
            };
            let pixels = r.render_at_pitch(55.).unwrap();
            let cpu = query(&mut r);
            let dpr = if projected { 2 } else { 1 };
            let red = |x, y| {
                let k = (y * 256 * dpr + x) * dpr * 4;
                pixels[k] == 255 && pixels[k + 1] == 0 && pixels[k + 2] == 0
            };
            assert!(red(128usize, 137usize) && red(137, 128));
            assert!(!red(128, 142) && !red(142, 128));
            r.gpu_frame_at_pitch(55.).unwrap();
            assert_eq!(cpu, query(&mut r));
        }
    }
}

#[test]
fn projected_terrain_ridge_hides_upright_circles_and_icons() {
    let layers = [
        json!({"id":"marker","type":"circle","source":"s","paint":{"circle-radius":7,"circle-color":"red"}}),
        json!({"id":"pin","type":"symbol","source":"s","layout":{"icon-image":"dot"}}),
    ];
    let mut r = renderer(&[point(7, [0., 0.02])], &layers, View { center: [0., 0.], ..view() });
    let v = crate::reproject::ProjectedView::fit(
        &ml2d_projection::test_crs::geographic(),
        [-0.04, -0.04, 0.04, 0.04],
        256,
        1.,
        0,
    );
    r.set_projected_view(&v).unwrap();
    r.enable_feature_queries();
    let mut gpu = Gpu::default();
    for ridge in [false, true, false] {
        let mut samples = vec![0.; 18];
        if ridge {
            samples[6..8].fill(3000.);
        }
        r.set_terrain([-0.1, -0.04, 0.1, 0.04], [2, 9], samples).unwrap();
        let pixels = r.render_at_pitch(55.).unwrap();
        let red = pixels.as_chunks::<4>().0.iter().filter(|p| **p == [255, 0, 0, 255]).count();
        assert_eq!(red > 0, !ridge, "{ridge} {red}");
        let query = |r: &mut Renderer| {
            let index = r.take_feature_index().unwrap();
            (0..256)
                .filter_map(|y| {
                    let hits = index.query_json(&json!({"bounds":[128,y,128,y]}).to_string()).unwrap();
                    (hits != "[]").then_some((y, hits))
                })
                .collect::<Vec<_>>()
        };
        let cpu = query(&mut r);
        assert_eq!(cpu.is_empty(), ridge, "{cpu:?}");
        if !ridge {
            assert!(cpu.iter().any(|(_, h)| h.contains("pin") && h.contains("marker")));
        }
        gpu.apply(&r.gpu_frame_at_pitch(55.).unwrap());
        assert_eq!(gpu.header["skipped"], json!([]));
        assert_eq!(query(&mut r), cpu);
    }
}

#[test]
fn software_perspective_samples_style_dem() {
    let doc = json!({"version":8,"terrain":{"source":"h","exaggeration":2},
        "sources":{"h":{"type":"raster-dem","encoding":"terrarium","tiles":["/dem"],"maxzoom":0}},
        "layers":[{"id":"bg","type":"background"}]});
    let mut r = Renderer::new(&doc.to_string(), view()).unwrap();
    r.prepare_perspective();
    assert!(r.needs().iter().any(|n| n.url == "/dem"));
    r.provide("/dem", Some(&crate::encode_png(&[128, 50, 0, 255].repeat(64), 8, 8).unwrap()));
    r.render_at_pitch(30.).unwrap();
    let grid = r.gpu.ground().0.unwrap().clone();
    assert!(grid.vertices(0..grid.vertex_count()).iter().all(|v| f32::from_bits(v[2]) == 100.));
    r.gpu_frame_at_pitch(30.).unwrap();
    // GPU reach can require a wider lattice than the software drape.
    let center = r.transform.center.map(|v| v / r.transform.world_size);
    assert_eq!(r.gpu.grid.as_ref().unwrap().sample(center), grid.sample(center));
}

#[test]
fn software_perspective_height_modes_and_camera_filters() {
    let line = |mode: &str| {
        let doc = json!({"version":8,"sources":{"s":{"type":"geojson","heightMode":mode,
            "data":{"type":"LineString","coordinates":[[0.01,0.044],[0.044,0.044,1500],[0.08,0.044]]}}},
            "layers":[{"id":"bridge","type":"line","source":"s","paint":{"line-color":"blue","line-width":8}}]});
        crate::CompiledStyle::validate(&doc.to_string()).unwrap();
        let mut r = Renderer::new(&doc.to_string(), view()).unwrap();
        r.enable_feature_queries();
        assert_eq!(r.set_gpu_pitch(45.), mode == "none");
        r.set_terrain([-0.02, -0.02, 0.1, 0.1], [2, 2], vec![500.; 4]).unwrap();
        let px = r.render_at_pitch(45.).unwrap();
        let y = (0..512).find(|&j| px[(j * 512 + 256) * 4 + 2] > 200).unwrap();
        let q = json!({"bounds":[256.5,y as f64+0.5,256.5,y as f64+0.5]}).to_string();
        let hits = r.take_feature_index().unwrap().query_json(&q).unwrap();
        assert_ne!(hits, "[]", "{mode} at {y}");
        r.gpu_frame_at_pitch(45.).unwrap();
        assert_eq!(hits, r.take_feature_index().unwrap().query_json(&q).unwrap());
        y
    };
    let [relative, absolute, none] = ["ground", "absolute", "none"].map(line);
    assert!(relative < absolute && absolute < none, "{relative} {absolute} {none}");

    let layer = json!({"id":"marks","source":"s","type":"symbol",
        "filter":["all",[">",["pitch"],30],[">",["distance-from-camera"],1.01]],
        "layout":{"icon-image":"dot","icon-allow-overlap":true}});
    let features = [point(1, [0.044, 0.064]), point(2, [0.044, 0.024])];
    let mut r = renderer(&features, &[layer], view());
    let blank = r.render_at_pitch(0.).unwrap();
    let visible = r.render_at_pitch(45.).unwrap();
    assert!(blank.iter().all(|&c| c == 255));
    assert!(visible[..visible.len() / 2].iter().any(|&c| c < 250));
    assert!(visible[visible.len() / 2..].iter().all(|&c| c == 255));
    assert!(r.render_at_pitch(0.).unwrap() == blank);
}

#[test]
fn elevated_line_clips_at_the_near_plane() {
    let t = crate::tile::Transform::new([0., 0.], 12., 0., 512., 512., 1.);
    let cam = camera::Camera::new(&t, 45., None, false);
    let [x, y] = t.center;
    let end = [x + 50., y, 100000.];
    assert!(cam.line_segment([end, end], false).is_none());
    let [a, b] = cam.line_segment([[x, y, 0.], end], false).unwrap();
    assert_eq!(a[..2], [256., 256.]);
    assert_eq!(b[2], 0.);
    assert!(b[1] < 0.);
}

#[test]
fn projected_output_retains_its_own_point_and_box_queries() {
    let doc = json!({"version":8,"sources":{"s":{"type":"geojson","data":{
        "type":"Point","coordinates":[1.02,1.02]}}},
        "layers":[{"id":"point","type":"circle","source":"s","paint":{"circle-radius":8}}]});
    let mut r = Renderer::new(&doc.to_string(), view()).unwrap();
    r.enable_feature_queries();
    r.defer_feature_hits();
    let projected = crate::reproject::ProjectedView {
        projjson: ml2d_projection::test_crs::geographic(),
        bbox: [1., 1., 1.04, 1.04],
        width: 96,
        height: 96,
        pixel_ratio: 2.,
        margin: 0,
        bearing: 25.,
        tiled: false,
    };
    r.set_projected_view(&projected).unwrap();
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame().unwrap());
    assert_eq!(gpu.header["width"], 192);
    assert!(gpu.header["output"]["coordinates"].is_null());
    assert_eq!(gpu.header["draws"][0]["kind"], "circle");
    let mut idx = r.take_feature_index().unwrap();
    r.set_view(view());
    r.settle_hits();
    idx.complete();
    let at = |x| idx.query_json(&json!({"bounds":[x,48,x,48]}).to_string()).unwrap();
    assert!(idx.query_json(r#"{"bounds":[39,39,57,57]}"#).unwrap().contains("point"));
    assert_eq!(idx.query_json(r#"{"bounds":[0,0,6,6]}"#).unwrap(), "[]");
    assert!(at(48).contains("point"));
    assert_eq!(at(2), "[]");
}

#[test]
fn projected_crs_uses_output_geometry_on_flat_and_raised_ground() {
    let styles = [
        json!({"id":"land","type":"fill","source":"s","paint":{"fill-color":"red"}}),
        json!({"id":"edge","type":"line","source":"s","paint":{"line-width":2}}),
    ];
    let mut r = renderer(&[regular(1, [0.044, 0.044], 0.01, 4)], &styles, view());
    r.enable_feature_queries();
    let crs = crate::reproject::ProjectedView {
        projjson: ml2d_projection::test_crs::geographic(),
        bbox: [0.024, 0.024, 0.064, 0.064],
        width: 96,
        height: 96,
        pixel_ratio: 1.,
        margin: 0,
        bearing: 17.,
        tiled: false,
    };
    r.set_projected_view(&crs).unwrap();
    let mut gpu = Gpu::default();
    gpu.apply(&r.gpu_frame_at_pitch(10.).unwrap());
    gpu.apply(&r.gpu_frame().unwrap());
    assert_eq!(gpu.header["skipped"], json!([]));
    for kind in ["fill", "line"] {
        assert!(
            gpu.header["draws"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["kind"] == kind && d["toScreen"] == json!([1., 1., 0., 0.]))
        );
    }
    let idx = r.take_feature_index().unwrap();
    assert!(idx.query_json(r#"{"bounds":[48,48,48,48]}"#).unwrap().contains("land"));
    r.set_view(view());
    gpu.apply(&r.gpu_frame().unwrap());
    r.set_projected_view(&crs).unwrap();
    r.set_gpu_terrain([-1., -1., 1., 1.], [2, 2], vec![1.; 4]).unwrap();
    gpu.apply(&r.gpu_frame_at_pitch(45.).unwrap());
    assert_eq!(gpu.header["skipped"], json!([]));
    assert_eq!(gpu.header["projectedDrape"], true);
    let idx = r.take_feature_index().unwrap();
    assert!(idx.query_json(r#"{"bounds":[48,48,48,48]}"#).unwrap().contains("land"));
}

#[test]
fn projected_style_dem_and_buildings_follow_the_output_camera() {
    let view = View { center: [0., 0.], ..view() };
    let mut r = round_hills(1., view);
    let mut gpu = Gpu::default();
    use ml2d_projection::test_crs::{WGS84, projected};
    let mut crs = crate::reproject::ProjectedView::fit(
        &projected("Equal Earth", WGS84, &[]),
        [-4000., -4000., 4000., 4000.],
        256,
        1.,
        0,
    );
    for (bearing, pitch) in [(0., 0.), (32., 55.), (0., 0.)] {
        crs.bearing = bearing;
        r.set_projected_view(&crs).unwrap();
        climb(&mut r, &mut gpu, pitch);
        assert_eq!(gpu.header["skipped"], json!([]));
        assert_eq!(gpu.header["projectedDrape"], true);
        let draws = gpu.header["draws"].as_array().unwrap();
        for kind in ["terrain", "extrusion", "line", "fill"] {
            // Only an untilted view leaves buildings in units of their tile, with a place of their own.
            let held = kind == "extrusion" && pitch == 0.;
            let placed = |d: &J| d["rotation"].is_null() != held && d["bend"].is_null() != held;
            assert!(draws.iter().any(|d| d["kind"] == kind && placed(d)), "{kind}");
        }
        assert_eq!(r.gpu.extrusions.is_empty(), pitch != 0.);
        let idx = r.take_feature_index().unwrap();
        let hits = idx.query_json(r#"{"bounds":[128,128,128,128]}"#).unwrap();
        assert_ne!(hits, "[]");
    }
}

#[test]
fn projected_pitch_expands_the_cover_and_updates_hits_before_drawing() {
    // Only the tilted view crosses the equator into a new row of raster tiles.
    let doc = json!({"version":8,"sources":{
        "s":{"type":"geojson","data":{"type":"Point","coordinates":[0.,0.5]}},
        "r":{"type":"raster","tiles":["/r/{z}/{x}/{y}"],"tileSize":512}},
        "layers":[{"id":"photo","type":"raster","source":"r"},
                  {"id":"north","type":"circle","source":"s","paint":{"circle-radius":5}}]});
    let mut r = Renderer::new(&doc.to_string(), view()).unwrap();
    r.enable_feature_queries();
    r.reuse_projected_views(true);
    let mut crs = crate::reproject::ProjectedView {
        projjson: ml2d_projection::test_crs::geographic(),
        bbox: [-1., -2.5, 1., -0.5],
        width: 256,
        height: 256,
        pixel_ratio: 2.,
        margin: 0,
        bearing: 0.,
        tiled: false,
    };
    r.set_projected_view(&crs).unwrap();
    let mut gpu = Gpu::default();
    let flat = r.view.height;
    for (step, pitch) in [0., 60., 0., 60.].into_iter().enumerate() {
        assert!(r.set_gpu_pitch(pitch));
        r.set_projected_view(&crs).unwrap();
        let cover = r.view.height;
        if pitch == 0. {
            assert_eq!(cover, flat);
        } else {
            assert!(cover > 2 * flat);
        }
        if step == 1 {
            assert!(!r.needs().is_empty());
        }
        loop {
            let needs = r.needs();
            if needs.is_empty() {
                break;
            }
            for resource in needs {
                r.provide(&resource.url, None);
            }
        }
        gpu.apply(&r.gpu_frame_at_pitch(pitch).unwrap());
        assert_eq!(gpu.header["skipped"], json!([]));
        // The point is one viewport height north of center. Derive its CSS
        // location independently of Warp and compare the published hit index.
        let y = 128. - 128. * 384. / (384. + 256. * 60f64.to_radians().sin());
        let idx = r.take_feature_index().unwrap();
        let hit = idx.query_json(&json!({"bounds":[128.,y,128.,y]}).to_string()).unwrap();
        assert_eq!(hit.contains("north"), pitch == 60., "{pitch}: {hit}");
    }
    crs.tiled = true;
    r.set_projected_view(&crs).unwrap();
    assert!(!r.set_gpu_pitch(30.));
    assert!(matches!(r.gpu_frame_at_pitch(30.), Err(Error::Unsupported(_))));
}

/// Hills on a globe or in its transition, which have more of the map in front of the camera than level ground.
fn globe_hills(globeness: f64, view: View) -> Renderer {
    let data = json!({"type":"FeatureCollection","features":(0..40).map(|i| {
        let [x, y] = [0, 1].map(|k| view.center[k] + ([i % 8, i / 8][k] as f64 - 4.) * 90. / 2f64.powf(view.zoom));
        let s = 50. / 2f64.powf(view.zoom);
        json!({"type":"Feature","id":i + 1,"properties":{},"geometry":{"type":"Polygon",
            "coordinates":[[[x, y], [x + s, y], [x + s, y + s], [x, y + s], [x, y]]]}})
    }).collect::<Vec<_>>()});
    let end = view.zoom / (1. - globeness);
    let blend = json!(["interpolate", ["linear"], ["zoom"], 0, "vertical-perspective", end, "mercator"]);
    let projection = if globeness == 1. { json!("vertical-perspective") } else { blend };
    let style = json!({"version":8,"projection":{"type":projection},
        "sky":{"atmosphere-blend":1},
        "sources":{"s":{"type":"geojson","data":data}},
        "layers":[{"id":"all","type":"background","paint":{"background-color":"blue"}},
            {"id":"area","type":"fill","source":"s","paint":{"fill-color":"red"}},
            {"id":"edge","type":"line","source":"s","paint":{"line-color":"white","line-width":3}}]});
    Renderer::new(&style.to_string(), view).unwrap()
}

/// The lowest and the highest place are parts of the height of the camera.
fn hills_around(view: &View, pitch: f64, low: f64, high: f64) -> ([f64; 4], [u32; 2], Vec<f32>) {
    let n = 65;
    let reach = (1200. / 2f64.powf(view.zoom)).min(80.);
    let [x, y] = view.center;
    let altitude = super::bent::Eye::tilted(view, 1., pitch.to_radians().sin_cos().into()).altitude();
    let [low, high] = [low, high].map(|part| (part * altitude) as f32);
    let wave = |i: usize| (i as f32 * 1.1).sin();
    let at = |i: usize| low + (high - low) * (0.5 + 0.5 * wave(i % n) * wave(i / n));
    ([x - reach, y - reach / 2., x + reach, y + reach / 2.], [n as u32; 2], (0..n * n).map(at).collect())
}

#[test]
fn a_larger_picture_of_a_globe_is_the_same_within_the_view() {
    for (globeness, zoom, pitch, bearing) in
        [(1., 6., 60., 25.), (1., 3., 45., 0.), (1., 7., 0., 40.), (0.6, 9., 50., 200.)]
    {
        let view = View { center: [10., 40.], zoom, bearing, width: 200, height: 160, pixel_ratio: 1., ..view() };
        let mut r = globe_hills(globeness, view);
        assert!(r.set_pitch(pitch));
        let level = r.render().unwrap();
        let (bounds, size, heights) = hills_around(&view, pitch, 0., 0.4);
        r.set_terrain(bounds, size.map(|n| n as _), heights).unwrap();
        r.prepare_perspective_at_pitch(pitch).unwrap();
        r.settle_gpu_ground();
        let more = r.gpu.larger;
        assert!(more.iter().sum::<f64>() > 20., "{globeness} {zoom} {more:?}");
        let [left, top, right, bottom] = more.map(|n| n as usize);
        r.gpu.ground_pitch = Some(pitch);
        let picture = r.render().unwrap();
        r.gpu.ground_pitch = None;
        let w = 200 + left + right;
        assert_eq!(picture.len(), w * (160 + top + bottom) * 4);
        let inside = picture.chunks(w * 4).skip(top).take(160).flat_map(|row| &row[left * 4..(left + 200) * 4]);
        // A plain picture has the size of the view again.
        assert!(r.render().unwrap() == level);
        let off: Vec<u8> = level.iter().zip(inside).map(|(a, b)| a.abs_diff(*b)).filter(|d| *d > 2).collect();
        // Edges can fall on the other side of a pixel, since places in the picture are interpolated.
        assert!(off.len() < 400, "{globeness} {zoom} {} {:?}", off.len(), off.iter().max());
    }
}

#[test]
fn the_picture_of_a_globe_has_all_ground_that_shows() {
    for (globeness, zoom, pitch, bearing) in
        [(1., 7., 60., 25.), (1., 5., 30., 0.), (1., 7., 0., 40.), (0.6, 9., 50., 200.), (0.1, 9., 60., 10.)]
    {
        let view = View { center: [10., 40.], zoom, bearing, width: 200, height: 160, pixel_ratio: 1., ..view() };
        for (low, high) in [(0., 0.4), (-0.4, 0.), (-0.2, 0.2)] {
            let mut r = globe_hills(globeness, view);
            let (bounds, size, heights) = hills_around(&view, pitch, low, high);
            r.set_terrain(bounds, size.map(|n| n as _), heights).unwrap();
            r.prepare_perspective_at_pitch(pitch).unwrap();
            r.settle_gpu_ground();
            let ground = r.software_globe_ground().unwrap();
            let [left, top, right, bottom] = r.gpu.larger;
            let (mut shown, mut without) = (0, 0);
            for (x, y) in (0..160).step_by(4).flat_map(|y| (0..200).step_by(4).map(move |x| (x, y))) {
                let Some((m, _)) = ground.pick([x as f64 + 0.5, y as f64 + 0.5]) else { continue };
                let [u, v] = ground.in_picture(m);
                shown += 1;
                let inside = (0. ..200. + left + right).contains(&u) && (0. ..160. + top + bottom).contains(&v);
                without += usize::from(!inside);
            }
            assert!(shown > 1000, "{shown}");
            assert_eq!(without, 0, "{globeness} {zoom} {pitch} {low} {high} {:?} of {shown}", r.gpu.larger);
            r.render_at_pitch(pitch).unwrap();
        }
    }
}

/// Mountains that are higher than what the tiles are chosen for.
#[test]
fn the_picture_of_a_globe_with_mountains_has_all_ground_that_shows() {
    let view = View { center: [10., 40.], zoom: 10., bearing: 20., width: 1024, height: 768, ..view() };
    let mut r = globe_hills(1., view);
    let (bounds, size, heights) = hills_around(&view, 60., 0.3, -0.9);
    r.set_terrain(bounds, size.map(|n| n as _), heights).unwrap();
    r.prepare_perspective_at_pitch(60.).unwrap();
    r.settle_gpu_ground();
    let ground = r.software_globe_ground().unwrap();
    let [left, top, right, bottom] = r.gpu.larger;
    assert!(left + top + right + bottom > 100.);
    let (w, h) = (1024. + left + right, 768. + top + bottom);
    for (x, y) in (0..=48).flat_map(|y| (0..=64).map(move |x| (x, y))) {
        let Some((m, _)) = ground.pick([x as f64 * 15.9 + 0.5, y as f64 * 15.9 + 0.5]) else { continue };
        let [u, v] = ground.in_picture(m);
        assert!((0. ..w).contains(&u) && (0. ..h).contains(&v), "{x} {y} {u} {v} {:?}", r.gpu.larger);
    }
}

/// Hills in an explicit CRS.
fn projected_hills(pitch: f64, bearing: f64, low: f64, high: f64) -> (Renderer, crate::reproject::ProjectedView) {
    let square = |i: usize| {
        let [x, y] = [i % 8, i / 8].map(|k| 0.018 * (k as f64 - 4.));
        let s = 0.01;
        json!({"type":"Feature","id":i + 1,"properties":{},"geometry":{"type":"Polygon",
            "coordinates":[[[x, y], [x + s, y], [x + s, y + s], [x, y + s], [x, y]]]}})
    };
    let features: Vec<J> = (0..64).map(square).collect();
    let layers = [
        json!({"id":"all","type":"background","paint":{"background-color":"blue"}}),
        json!({"id":"area","source":"s","type":"fill","paint":{"fill-color":"red"}}),
        json!({"id":"edge","source":"s","type":"line","paint":{"line-color":"white","line-width":3}}),
    ];
    let mut r = renderer(&features, &layers, view());
    let crs = ml2d_projection::test_crs::geographic();
    let mut v = crate::reproject::ProjectedView::fit(&crs, [-0.03, -0.02, 0.03, 0.02], 240, 1., 0);
    v.bearing = bearing;
    r.set_projected_view(&v).unwrap();
    // Meters of the height of the camera.
    let altitude = 1.5 * 0.04 * 111_320. * pitch.to_radians().cos();
    let n = 97;
    let wave = |i: usize| (i as f64 * 1.3).sin();
    let at = |i: usize| ((low + (high - low) * (0.5 + 0.5 * wave(i % n) * wave(i / n))) * altitude) as f32;
    r.set_terrain([-0.3, -0.3, 0.3, 0.3], [n as _; 2], (0..n * n).map(at).collect()).unwrap();
    (r, v)
}

#[test]
fn software_terrain_in_a_crs_shows_the_map_as_far_as_the_ground() {
    let bare = |picture: &[u8]| picture.as_chunks::<4>().0.iter().filter(|p| **p == [202, 219, 184, 255]).count();
    for (pitch, bearing) in [(0., 30.), (30., 0.), (60., 25.), (60., 200.)] {
        for (low, high) in [(0., 0.4), (-0.4, 0.), (-0.2, 0.2), (0.3, 0.3)] {
            let (mut r, view) = projected_hills(pitch, bearing, low, high);
            let hilly = r.render_at_pitch(pitch).unwrap();
            assert_eq!(hilly.len(), view.width as usize * view.height as usize * 4);
            assert_eq!(bare(&hilly), 0, "{pitch} {bearing} {low} {high}");
            assert!(r.render_at_pitch(pitch).unwrap() == hilly);
            // Nor does the renderer keep the size of the picture.
            assert_eq!(r.gpu.larger, [0.; 4]);
            let (mut fresh, _) = projected_hills(pitch, bearing, low, high);
            fresh.prepare_perspective_at_pitch(pitch).unwrap();
            fresh.settle_gpu_ground();
            assert_eq!(fresh.gpu.larger == [0.; 4], low == high, "{:?}", fresh.gpu.larger);
            assert!(fresh.render_at_pitch(pitch).unwrap() == hilly);
        }
    }
}

#[test]
fn a_larger_picture_of_a_crs_is_the_same_within_the_view() {
    for (pitch, bearing) in [(0., 30.), (45., 0.), (60., 205.)] {
        let (mut r, view) = projected_hills(pitch, bearing, -0.2, 0.3);
        r.set_gpu_pitch(pitch);
        let level = r.render().unwrap();
        r.prepare_perspective_at_pitch(pitch).unwrap();
        r.settle_gpu_ground();
        let [left, top, right, bottom] = r.gpu.larger.map(|n| n as usize);
        r.gpu.ground_pitch = Some(pitch);
        let picture = r.render().unwrap();
        r.gpu.ground_pitch = None;
        let [width, height] = [view.width, view.height].map(|n| n as usize);
        let w = width + left + right;
        assert_eq!(picture.len(), w * (height + top + bottom) * 4);
        assert!(left + top + right + bottom > 20);
        let inside = picture.chunks(w * 4).skip(top).take(height).flat_map(|row| &row[left * 4..(left + width) * 4]);
        // A plain picture has the size of the view again.
        assert!(r.render().unwrap() == level);
        let off = level.iter().zip(inside).filter(|(a, b)| a.abs_diff(**b) > 2).count();
        assert!(off < 400, "{pitch} {off}");
    }
}

#[test]
fn a_larger_picture_finds_what_it_shows() {
    let check = |r: &mut Renderer, pitch: f64, width: usize, name: &str| {
        r.enable_feature_queries();
        let pixels = r.render_at_pitch(pitch).unwrap();
        let index = r.take_feature_index().unwrap();
        let (mut seen, height) = ([0; 2], pixels.len() / 4 / width);
        for (x, y) in (1..height).step_by(5).flat_map(|y| (1..width).step_by(5).map(move |x| (x, y))) {
            // Not next to an edge.
            let color = |x: usize, y: usize| &pixels[(y * width + x) * 4..][..4];
            let red = color(x, y) == [255, 0, 0, 255];
            let around = [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)];
            let inside = around.iter().all(|&(u, v)| u < width && v < height && color(u, v) == color(x, y));
            if !inside || !(red || color(x, y) == [0, 0, 255, 255]) {
                continue;
            }
            let at = [x as f64 + 0.5, y as f64 + 0.5];
            let found = index.query_json(&json!({"bounds":[at[0],at[1],at[0],at[1]]}).to_string()).unwrap();
            assert_eq!(found.contains("area"), red, "{name} {pitch} {at:?} {found}");
            seen[usize::from(red)] += 1;
        }
        assert!(seen.iter().all(|n| *n > 50), "{name} {seen:?}");
    };
    for (pitch, bearing) in [(0., 30.), (60., 25.), (45., 200.)] {
        let (mut r, view) = projected_hills(pitch, bearing, -0.2, 0.3);
        check(&mut r, pitch, view.width as usize, "CRS");
        for (globeness, zoom) in [(1., 7.), (0.6, 9.)] {
            let view = View {
                center: [10., 40.],
                zoom,
                bearing,
                width: 200,
                height: 160,
                pixel_ratio: 1.,
                ..super::tests::view()
            };
            let mut r = globe_hills(globeness, view);
            let (bounds, size, heights) = hills_around(&view, pitch, -0.2, 0.3);
            r.set_terrain(bounds, size.map(|n| n as _), heights).unwrap();
            check(&mut r, pitch, 200, "globe");
        }
    }
}

#[test]
fn a_host_that_prepares_no_larger_picture_gets_one_without_its_edges() {
    let style = json!({"version":8,"sources":{"v":{"type":"vector","maxzoom":22,"tiles":["https://t/{z}/{x}/{y}"]}},
        "layers":[{"id":"all","type":"background","paint":{"background-color":"blue"}},
            {"id":"a","type":"fill","source":"v","source-layer":"a"}]});
    let crs = ml2d_projection::test_crs::geographic();
    // Level ground ends just before the next row of tiles.
    let projected = crate::reproject::ProjectedView::fit(&crs, [-0.03, -0.038, 0.03, 0.002], 800, 1., 0);
    for globe in [false, true] {
        let mut style = style.clone();
        let view = View { center: [10., 40.], zoom: 7., bearing: 25., width: 200, height: 160, ..view() };
        if globe {
            style["projection"] = json!({"type":"vertical-perspective"});
        }
        let fetch = |r: &mut Renderer| {
            for _ in 0..8 {
                r.settle_gpu_ground();
                for need in r.needs() {
                    r.provide(&need.url, None);
                }
            }
        };
        let make = || {
            let mut r = Renderer::new(&style.to_string(), view).unwrap();
            let (bounds, size, heights) = if globe {
                hills_around(&view, 60., -0.2, 0.3)
            } else {
                r.set_projected_view(&projected).unwrap();
                let hills = (0..97 * 97).map(|i| ((i % 97) as f32 * 1.3).sin() * 700.).collect();
                ([-0.3, -0.3, 0.3, 0.3], [97; 2], hills)
            };
            r.set_terrain(bounds, size.map(|n| n as _), heights).unwrap();
            r
        };
        let mut r = make();
        r.set_gpu_pitch(60.);
        fetch(&mut r);
        let plain = r.render_at_pitch(60.).unwrap();
        // It does show the edges with the tiles of the larger picture.
        let mut r = make();
        r.prepare_perspective_at_pitch(60.).unwrap();
        fetch(&mut r);
        assert!(r.gpu.larger != [0.; 4]);
        let whole = r.render_at_pitch(60.).unwrap();
        assert!(r.gpu.larger != [0.; 4]);
        // A globe needs the same tiles for both.
        assert_eq!(whole == plain, globe);
    }
}
