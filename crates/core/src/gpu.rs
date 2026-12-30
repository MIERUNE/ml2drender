//! Prototype: prepare a frame of solid fills for a WebGPU executor in the host.
//!
//! The format is private and may change without notice. A frame is a little-endian `u32` with the
//! length of a JSON header (padded to four bytes), the header, and the bytes its writes refer to.
//! The executor must apply every frame's creates, writes and drops in order, even if it never
//! presents that frame: later frames contain only what changed since.
use crate::{
    Error, FeatureIndex, HashMap, Renderer,
    expression::style::LayerType,
    query::LayerIndex,
    render::{
        self,
        gpu::{Classes, Colors, Geometry, HeldTile, Rule, TileFill, Vertex, gpu_fills},
        raster::LayerBlend,
    },
    retained::MAX_QUERY_DELTA,
    style::Layer,
    tile::RenderTile,
    tile_resolution::FrameTiles,
};
use serde_json::{Value as J, json};
use std::sync::Arc;

type Key = (usize, RenderTile);

/// What the executor holds, so that a frame can send the difference.
#[derive(Default)]
pub(crate) struct Meshes {
    next: u32,
    live: HashMap<Key, (u32, HeldTile)>,
    /// The hits of the last frame, by `Layer::index`.
    hits: HashMap<usize, LayerHits>,
}

/// A layer's hits in output pixels, and where they are valid.
struct LayerHits {
    layer: String,
    tiles: Vec<(RenderTile, [usize; 4], [f64; 4])>,
    index: Arc<LayerIndex>,
}

impl Meshes {
    pub(crate) fn holds_any(&self) -> bool {
        !self.live.is_empty()
    }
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

    fn vertices(&mut self, mesh: u32, at: usize, v: &[Vertex]) {
        let words = v.iter().flat_map(|(p, slot)| [p[0].to_le_bytes(), p[1].to_le_bytes(), slot.to_le_bytes()]);
        self.write(mesh, "vertex", at * VERTEX, words);
    }

    fn indices(&mut self, mesh: u32, at: usize, v: &[u32]) {
        self.write(mesh, "index", at * 4, v.iter().map(|i| i.to_le_bytes()));
    }

    fn classes(&mut self, mesh: u32, at: usize, v: impl Iterator<Item = u32>) {
        self.write(mesh, "class", at * 4, v.map(u32::to_le_bytes));
    }

    fn colors(&mut self, mesh: u32, at: usize, v: &[[f32; 4]]) {
        self.write(mesh, "color", at * 16, v.iter().flatten().map(|c| c.to_le_bytes()));
    }
}

/// Which color each slot has: that of its class, or its own.
fn class_of(classes: &Option<(Rule, Vec<u32>)>, slot: usize) -> u32 {
    classes.as_ref().map_or(slot as u32, |(_, of)| of[slot])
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
        // Like `render`, show the values that paint transitions lead to.
        self.step_paint_transitions(None);
        let mut meshes = std::mem::take(&mut self.gpu);
        // A failed frame leaves what the executor holds as it was.
        let result = self.build_gpu_frame(&mut meshes);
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
        let mut hits = HashMap::default();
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
                    let held = |tile| meshes.live.get(&(layer.index, tile)).map(|(_, held)| held);
                    let state = &self.feature_state.log;
                    let fills = self.with_tiles(resolved, &ctx, src, layer, (w, h, clip), |tiles| {
                        let fills = gpu_fills(layer, &ctx, tiles, clip, state, held)?;
                        if let Some(index) = &mut index {
                            let old = meshes.hits.get(&layer.index);
                            hits.insert(layer.index, layer_hits(index, layer, &ctx, tiles, clip, &fills, old));
                        }
                        Ok::<_, Error>(fills)
                    })?;
                    tiles.extend(fills.into_iter().map(|fill| ((layer.index, fill.tile), fill)));
                }
                _ => return unsupported("a layer that is not a fill"),
            }
        }
        if let Some(index) = &mut index {
            index.finish();
        }

        // Everything is supported. Only now change what the executor is told to hold.
        meshes.hits = hits;
        let mut out = Writer::default();
        let (mut creates, mut resizes, mut draws) = (Vec::new(), Vec::new(), Vec::new());
        let mut old = std::mem::take(&mut meshes.live);
        for (key, fill) in tiles {
            let before = old.remove(&key);
            let (id, held) = match fill.geometry {
                Geometry::Slots(slots) => {
                    let (id, mut held) = before.expect("slots change in a held tile");
                    for (slot, mesh, hash) in slots {
                        let [vertices, indices] = held.starts[slot].map(|v| v as usize);
                        out.vertices(id, vertices, &mesh.vertices);
                        out.indices(id, indices, &mesh.indices);
                        held.hashes[slot] = hash;
                    }
                    match fill.colors {
                        Colors::Slots(colors) => {
                            for (slot, color) in colors {
                                if std::mem::replace(&mut held.colors[slot], color) != color {
                                    out.colors(id, slot, &[color]);
                                }
                            }
                        }
                        Colors::Palette(rule, colors, Classes::Slots(changed)) => {
                            let of = &mut held.classes.as_mut().expect("some classes are held").1;
                            for (slot, class) in changed {
                                if std::mem::replace(&mut of[slot], class) != class {
                                    out.classes(id, slot, [class].into_iter());
                                }
                            }
                            held.classes.as_mut().unwrap().0 = rule;
                            for run in runs(colors.len(), |i| colors[i] != held.colors[i]) {
                                out.colors(id, run.start, &colors[run]);
                            }
                            held.colors = colors;
                        }
                        all => {
                            let (classes, colors) = match all {
                                Colors::Palette(rule, colors, Classes::All(of)) => (Some((rule, of)), colors),
                                Colors::All(colors) => (None, colors),
                                _ => unreachable!(),
                            };
                            let differs = |i| class_of(&classes, i) != class_of(&held.classes, i);
                            if classes.is_some() || held.classes.is_some() {
                                for run in runs(held.hashes.len(), differs) {
                                    out.classes(id, run.start, run.map(|i| class_of(&classes, i)));
                                }
                            }
                            if colors.len() == held.colors.len() {
                                for run in runs(colors.len(), |i| colors[i] != held.colors[i]) {
                                    out.colors(id, run.start, &colors[run]);
                                }
                            } else {
                                resizes.push(json!({"mesh":id,"color":colors.len() * 16}));
                                out.colors(id, 0, &colors);
                            }
                            held.colors = colors;
                            held.classes = classes;
                        }
                    }
                    (id, HeldTile { revision: fill.revision, paint: fill.paint, ..held })
                }
                Geometry::All(starts, mesh, hashes) => {
                    let (colors, classes) = match fill.colors {
                        Colors::All(colors) => (colors, None),
                        Colors::Palette(rule, colors, Classes::All(of)) => (colors, Some((rule, of))),
                        Colors::Palette(rule, colors, Classes::Slots(changed)) => {
                            let held = before.as_ref().and_then(|b| b.1.classes.as_ref());
                            let mut of = held.expect("some classes are held").1.clone();
                            changed.into_iter().for_each(|(slot, class)| of[slot] = class);
                            (colors, Some((rule, of)))
                        }
                        Colors::Slots(changed) => {
                            let mut colors = before.as_ref().expect("some colors are held").1.colors.clone();
                            changed.into_iter().for_each(|(slot, color)| colors[slot] = color);
                            (colors, None)
                        }
                    };
                    // A new mesh leaves frames that still use the old one alone.
                    if let Some(before) = before {
                        old.insert(key, before);
                    }
                    meshes.next += 1;
                    let id = meshes.next;
                    creates.push(json!({"mesh":id,"vertex":mesh.vertices.len() * VERTEX,
                        "index":mesh.indices.len() * 4,"class":hashes.len() * 4,"color":colors.len() * 16}));
                    out.vertices(id, 0, &mesh.vertices);
                    out.indices(id, 0, &mesh.indices);
                    out.classes(id, 0, (0..hashes.len()).map(|i| class_of(&classes, i)));
                    out.colors(id, 0, &colors);
                    (id, HeldTile { revision: fill.revision, paint: fill.paint, starts, hashes, colors, classes })
                }
            };
            let count = held.starts.last().map_or(0, |end| end[1]);
            draws.push(json!({"mesh":id,"count":count,"clip":fill.clip,"toScreen":fill.to_screen}));
            meshes.live.insert(key, (id, held));
        }
        let mut drops: Vec<u32> = old.into_values().map(|(id, _)| id).collect();
        drops.sort_unstable();
        let mut header =
            json!({"width":w,"height":h,"clear":clear,"creates":creates,"resizes":resizes,"writes":out.writes,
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

/// Index the hits of a layer. The changes that updated its triangles also say which hits to replace.
fn layer_hits(
    index: &mut FeatureIndex,
    layer: &Layer,
    ctx: &render::Ctx,
    tiles: &[render::TileFeatures],
    clip: [usize; 4],
    fills: &[TileFill],
    old: Option<&LayerHits>,
) -> LayerHits {
    index.set_clip(clip);
    let place: Vec<_> = fills.iter().map(|f| (f.tile, f.clip, f.to_screen)).collect();
    let changed: Option<Vec<(RenderTile, usize)>> = fills
        .iter()
        .map(|f| Some(f.features.as_ref()?.iter().map(|&i| (f.tile, i))))
        .collect::<Option<Vec<_>>>()
        .map(|c| c.into_iter().flatten().collect());
    let finish = |index| LayerHits { layer: layer.id().to_owned(), tiles: place.clone(), index };
    if let (Some(old), Some(changed)) = (old.filter(|o| o.layer == layer.id() && o.tiles == place), changed) {
        if changed.is_empty() {
            index.push_layer(old.index.clone());
            return finish(old.index.clone());
        }
        let order: Vec<RenderTile> = tiles.iter().map(|tf| tf.tile).collect();
        if let Some((base, replaced)) = old.index.delta_base(&order) {
            let mut replaced = replaced.cloned().unwrap_or_default();
            replaced.extend(changed);
            if replaced.len() <= MAX_QUERY_DELTA {
                let mut subset: Vec<_> = replaced.iter().copied().collect();
                subset.sort_unstable_by_key(|(tile, i)| (order.iter().position(|t| t == tile), *i));
                index.begin_delta_layer(layer, clip, base, order, replaced);
                render::query_vector_layer(layer, ctx, tiles, clip, Some(&subset), index);
                return finish(index.finish_layer().expect("a layer was begun"));
            }
        }
    }
    index.begin_layer(layer, clip);
    render::query_vector_layer(layer, ctx, tiles, clip, None, index);
    finish(index.finish_layer().expect("a layer was begun"))
}

#[cfg(test)]
mod tests;
