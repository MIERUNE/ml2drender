//! Prototype: prepare a frame of solid fills for a WebGPU executor in the host.
//!
//! The format is private and may change without notice. A frame is a little-endian `u32` with the
//! length of a JSON header (padded to four bytes), the header, and the bytes its writes refer to.
//! The executor must apply every frame's creates, writes and drops in order, even if it never
//! presents that frame: later frames contain only what changed since.
use crate::{
    Error, FeatureIndex, HashMap, Renderer,
    expression::style::LayerType,
    render::{
        self,
        gpu::{TileMesh, gpu_fills},
        raster::LayerBlend,
    },
    tile::RenderTile,
    tile_resolution::FrameTiles,
};
use serde_json::{Value as J, json};

type Key = (usize, RenderTile);

/// What the executor holds, so that a frame can send the difference.
#[derive(Default)]
pub(crate) struct Meshes {
    next: u32,
    live: HashMap<Key, (u32, TileMesh)>,
}

const VERTEX: usize = 12;

#[derive(Default)]
struct Writer {
    payload: Vec<u8>,
    writes: Vec<J>,
}

impl Writer {
    /// Write to `offset` of a buffer. `offset` and the length are multiples of four.
    fn write(&mut self, mesh: u32, buffer: &str, offset: usize, bytes: impl Iterator<Item = [u8; 4]>) {
        let start = self.payload.len();
        self.payload.extend(bytes.flatten());
        let length = self.payload.len() - start;
        self.writes.push(json!({"mesh":mesh,"buffer":buffer,"offset":offset,"start":start,"length":length}));
    }

    fn vertices(&mut self, mesh: u32, at: usize, v: &[([f32; 2], u32)]) {
        let words = v.iter().flat_map(|(p, slot)| [p[0].to_le_bytes(), p[1].to_le_bytes(), slot.to_le_bytes()]);
        self.write(mesh, "vertex", at * VERTEX, words);
    }

    fn indices(&mut self, mesh: u32, at: usize, v: &[u32]) {
        self.write(mesh, "index", at * 4, v.iter().map(|i| i.to_le_bytes()));
    }

    fn colors(&mut self, mesh: u32, at: usize, v: &[[f32; 4]]) {
        self.write(mesh, "color", at * 16, v.iter().flatten().map(|c| c.to_le_bytes()));
    }
}

/// Runs of slots for which `changed` holds.
fn runs(n: usize, changed: impl Fn(usize) -> bool) -> Vec<std::ops::Range<usize>> {
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    for i in (0..n).filter(|&i| changed(i)) {
        match out.last_mut() {
            Some(last) if last.end == i => last.end += 1,
            _ => out.push(i..i + 1),
        }
    }
    out
}

impl Renderer {
    /// Prepare the current view for a GPU without painting pixels, and publish its hits like a
    /// render. Fails for anything but an opaque background and solid fills without antialiasing in
    /// a north-up Mercator view. Render on the CPU then.
    pub fn gpu_frame(&mut self) -> Result<Vec<u8>, Error> {
        if !self.frame_needs().is_empty() {
            return Err(Error::NotReady);
        }
        let unsupported = |what: &str| Err(Error::Unsupported(format!("GPU prototype: {what}")));
        if self.active_warp().is_some() || self.view.margin != 0 {
            return unsupported("a projected view or a margin");
        }
        let mut meshes = std::mem::take(&mut self.gpu);
        let result = self.build_gpu_frame(&mut meshes);
        // A failed frame leaves the executor's buffers as they were.
        self.gpu = meshes;
        let (bytes, index) = result?;
        self.feature_index = index;
        Ok(bytes)
    }

    #[allow(clippy::type_complexity)]
    fn build_gpu_frame(&self, meshes: &mut Meshes) -> Result<(Vec<u8>, Option<Box<FeatureIndex>>), Error> {
        let unsupported = |what: &str| Err(Error::Unsupported(format!("GPU prototype: {what}")));
        let [w, h] = self.transform.pixel_size();
        let clip = [0, 0, w, h];
        let ctx = self.ctx();
        let eval = self.eval_context(self.transform.zoom);
        let mut index = self.queries_enabled.then(|| Box::new(FeatureIndex::new(self.screen_camera())));
        let mut frame = FrameTiles::default();
        let mut clear = [0u8; 4];
        let mut tiles = Vec::new();
        for (i, layer) in self.style.layers.iter().enumerate() {
            if layer.is_hidden(&eval) {
                continue;
            }
            match layer.layer_type() {
                LayerType::Background if i == 0 => match render::background_clear(layer, &ctx, w, h) {
                    Some(color) => clear = color,
                    None => return unsupported("a translucent or patterned background"),
                },
                LayerType::Fill => {
                    if self.layer_opacity(layer).is_some_and(|o| o < 1.)
                        || self.layer_blend(layer) != LayerBlend::Normal
                    {
                        return unsupported("layer compositing");
                    }
                    let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else {
                        continue;
                    };
                    let resolved = frame.get(self, name, src);
                    let fills = self.with_tiles(resolved, &ctx, src, layer, (w, h, clip), |tiles| {
                        gpu_fills(layer, &ctx, tiles, clip)
                    })?;
                    tiles.extend(fills.into_iter().map(|fill| ((layer.index, fill.tile), fill)));
                    if let Some(index) = &mut index {
                        self.index_vector_layer(index, layer, &ctx, src, resolved, (w, h));
                    }
                }
                _ => return unsupported("a layer that is not a fill"),
            }
        }
        if let Some(index) = &mut index {
            index.finish();
        }

        // Everything is supported. Only now change what the executor is told to hold.
        let mut out = Writer::default();
        let (mut creates, mut draws) = (Vec::new(), Vec::new());
        let mut old = std::mem::take(&mut meshes.live);
        for (key, fill) in tiles {
            let mesh = fill.mesh;
            let id = match old.remove(&key) {
                Some((id, before)) if before.slots == mesh.slots => {
                    for run in runs(mesh.slots.len(), |i| {
                        let range = mesh.slots[i].vertices.clone();
                        mesh.vertices[range.clone()] != before.vertices[range]
                    }) {
                        let range = mesh.slots[run.start].vertices.start..mesh.slots[run.end - 1].vertices.end;
                        out.vertices(id, range.start, &mesh.vertices[range]);
                    }
                    for run in runs(mesh.slots.len(), |i| {
                        let range = mesh.slots[i].indices.clone();
                        mesh.indices[range.clone()] != before.indices[range]
                    }) {
                        let range = mesh.slots[run.start].indices.start..mesh.slots[run.end - 1].indices.end;
                        out.indices(id, range.start, &mesh.indices[range]);
                    }
                    for run in runs(mesh.slots.len(), |i| mesh.colors[i] != before.colors[i]) {
                        out.colors(id, run.start, &mesh.colors[run]);
                    }
                    id
                }
                before => {
                    // Ranges moved. A new mesh leaves frames that still use the old one alone.
                    if let Some(before) = before {
                        old.insert(key, before);
                    }
                    meshes.next += 1;
                    let id = meshes.next;
                    creates.push(json!({"mesh":id,"vertex":mesh.vertices.len() * VERTEX,
                        "index":mesh.indices.len() * 4,"color":mesh.colors.len() * 16}));
                    out.vertices(id, 0, &mesh.vertices);
                    out.indices(id, 0, &mesh.indices);
                    out.colors(id, 0, &mesh.colors);
                    id
                }
            };
            draws.push(json!({"mesh":id,"count":mesh.indices.len(),"clip":fill.clip,"toScreen":fill.to_screen}));
            meshes.live.insert(key, (id, mesh));
        }
        let mut drops: Vec<u32> = old.into_values().map(|(id, _)| id).collect();
        drops.sort_unstable();
        let mut header = json!({"width":w,"height":h,"clear":clear,"creates":creates,"writes":out.writes,
            "draws":draws,"drops":drops})
        .to_string()
        .into_bytes();
        header.resize(header.len().next_multiple_of(4), b' ');
        let mut bytes = (header.len() as u32).to_le_bytes().to_vec();
        bytes.append(&mut header);
        bytes.append(&mut out.payload);
        Ok((bytes, index))
    }
}

#[cfg(test)]
mod tests {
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

    impl Gpu {
        fn apply(&mut self, frame: &[u8]) {
            let n = u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize;
            let header: J = serde_json::from_slice(&frame[4..4 + n]).unwrap();
            let payload = &frame[4 + n..];
            for c in header["creates"].as_array().unwrap() {
                let sizes = ["vertex", "index", "color"].map(|k| (k.into(), vec![0; c[k].as_u64().unwrap() as usize]));
                assert!(self.meshes.insert(c["mesh"].as_u64().unwrap(), sizes.into()).is_none());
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

        /// What it would draw, independent of mesh names.
        fn scene(&self) -> Vec<(J, J, &BTreeMap<String, Vec<u8>>)> {
            let draws = self.header["draws"].as_array().unwrap();
            assert_eq!(draws.len(), self.meshes.len(), "no mesh leaks");
            draws
                .iter()
                .map(|d| (d["clip"].clone(), d["toScreen"].clone(), &self.meshes[&d["mesh"].as_u64().unwrap()]))
                .collect()
        }
    }

    fn parcel(id: usize, x: f64, corner: f64) -> J {
        json!({"type":"Feature","id":id,"properties":{"key":id},"geometry":{"type":"Polygon",
            "coordinates":[[[x,0.],[x+0.02,0.],[x+corner,0.02],[x,0.02],[x,0.]]]}})
    }

    fn style(features: &[J], opacity: f64) -> String {
        json!({"version":8,"sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":features}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
                {"id":"parcels","type":"fill","source":"s","layout":{"fill-sort-key":["get","key"]},
                "paint":{"fill-antialias":false,"fill-opacity":opacity,
                    "fill-color":["match",["id"],1,"#f00",2,"#0f0","#00f"]}}]})
        .to_string()
    }

    fn view() -> View {
        View {
            center: [0.05, 0.01],
            zoom: 12.,
            bearing: 0.,
            width: 256,
            height: 256,
            pixel_ratio: 1.,
            margin: 0,
            tiled: false,
        }
    }

    #[test]
    fn frames_send_the_edited_feature_and_reproduce_a_fresh_one() {
        let mut features: Vec<J> = (0..50).map(|i| parcel(i, i as f64 * 0.002, 0.02)).collect();
        let mut r = Renderer::new(&style(&features, 0.5), view()).unwrap();
        let mut gpu = Gpu::default();
        gpu.apply(&r.gpu_frame().unwrap());
        let all = gpu.written;
        gpu.apply(&r.gpu_frame().unwrap());
        assert_eq!(gpu.written, 0, "an unchanged frame uploads nothing");
        for corner in [0.03, 0.025, 0.02] {
            features[20] = parcel(20, 0.04, corner);
            r.update_geojson("s", &features[20..21], &[]).unwrap();
            gpu.apply(&r.gpu_frame().unwrap());
            assert!(gpu.written > 0 && gpu.written < all / 20, "{} of {all}", gpu.written);
            let mut fresh = Gpu::default();
            fresh.apply(&Renderer::new(&style(&features, 0.5), view()).unwrap().gpu_frame().unwrap());
            assert!(gpu.scene() == fresh.scene());
        }
        // The ordinary renderer still sees every edit.
        let cpu = r.render().unwrap();
        assert!(cpu == Renderer::new(&style(&features, 0.5), view()).unwrap().render().unwrap());
    }

    #[test]
    fn an_unsupported_frame_leaves_the_buffers_in_step() {
        let mut features: Vec<J> = (0..5).map(|i| parcel(i, i as f64 * 0.01, 0.02)).collect();
        let mut r = Renderer::new(&style(&features, 0.5), view()).unwrap();
        let mut gpu = Gpu::default();
        gpu.apply(&r.gpu_frame().unwrap());
        r.set_view(View { bearing: 30., ..view() });
        assert!(matches!(r.gpu_frame(), Err(Error::Unsupported(_))));
        features[2] = parcel(2, 0.02, 0.03);
        r.update_geojson("s", &features[2..3], &[]).unwrap();
        r.set_view(view());
        gpu.apply(&r.gpu_frame().unwrap());
        let mut fresh = Gpu::default();
        fresh.apply(&Renderer::new(&style(&features, 0.5), view()).unwrap().gpu_frame().unwrap());
        assert!(gpu.scene() == fresh.scene());
    }
}
