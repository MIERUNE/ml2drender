//! Prototype: prepare a frame of fills, extrusions, lines, circles and labels for a WebGPU executor in the host.
//!
//! The format is private and may change without notice. A frame is a little-endian `u32` with the
//! length of a JSON header (padded to four bytes), the header, and the bytes its writes refer to.
//! The executor must apply every frame's creates, writes and drops in order, even if it never
//! presents that frame: later frames contain only what changed since.
use crate::{
    Error, FeatureIndex, HashMap, Renderer,
    expression::style::LayerType,
    query::{LayerIndex, deferred},
    render::{
        self,
        gpu::{
            Classes, Geometry, HeldShades, HeldTile, Outline, PaintInputs, Replaced, Rule, Shade, Shades, TileShapes,
        },
        heatmap::gpu::{Heat, gpu_heatmap},
        raster::LayerBlend,
        raster_layer::gpu::{Picture, Pixels},
    },
    retained::MAX_QUERY_DELTA,
    style::Layer,
    symbol::draw::gpu::{HeldLabels, Sheet, TileLabels, gpu_labels},
    tile::RenderTile,
    tile_resolution::FrameTiles,
};
use serde_json::{Value as J, json};
use std::{
    rc::Rc,
    sync::{Arc, Weak},
};

pub(crate) mod camera;

type Key = (usize, RenderTile);
const TERRAIN: usize = usize::MAX;
const GROUND_EFFECTS: usize = usize::MAX - 1;

/// What the executor holds, so that a frame can send the difference.
#[derive(Default)]
pub(crate) struct Meshes {
    grid: Option<Arc<camera::HeightField>>,
    grid_mesh: Option<(u32, [usize; 2])>,
    grid_changed: bool,
    next: u32,
    live: HashMap<Key, (u32, HeldTile)>,
    dashes: Vec<Dashes>,
    sheet: Sheet,
    /// The executor's name of the sheet, and the words that its quads and texels have room for.
    sheet_room: Option<(u32, [usize; 2])>,
    /// By layer and tile, and whether they are text.
    labels: HashMap<(Key, bool), (u32, HeldLabels)>,
    /// By layer, those that `needs_pixels`.
    circles: HashMap<usize, (u32, Vec<[u32; 13]>)>,
    buildings: HashMap<usize, (u32, Vec<[u32; 4]>)>,
    /// By layer, the triangles of rasters, and the numbers of their paint.
    pictures: HashMap<usize, (u32, Vec<[u32; 5]>)>,
    numbers: HashMap<usize, (u32, Vec<[u32; 1]>)>,
    images: Vec<Image>,
    /// The hits of the last frame, by `Layer::index`.
    hits: HashMap<usize, LayerHits>,
}

enum Part {
    Grid(camera::GridView),
    Circles(Vec<[u32; 13]>),
    Buildings(Vec<[u32; 4]>),
    Background([f32; 4]),
    /// The tile's cover and its number there, if it does not own a rectangle of pixels.
    Shapes(Option<[usize; 2]>, Box<TileShapes>),
    Labels(TileLabels),
    /// The pipeline, and the cover and the number of the tiles that do not own all of their pixels.
    Pictures(&'static str, Vec<(Option<[usize; 2]>, Picture)>, Vec<f32>),
    /// Follows the kernels of its tiles.
    Heatmap(Vec<f32>),
}

/// A texture that the executor holds.
struct Image {
    id: u32,
    pixels: Pixels,
    used: bool,
}

/// A dash pattern that the executor holds.
struct Dashes {
    id: u32,
    key: Rc<render::DashKey>,
    rows: usize,
    full: bool,
    used: bool,
}

/// A layer's hits in output pixels, and where they are valid.
struct LayerHits {
    layer: String,
    tiles: Vec<(RenderTile, [usize; 4], [f64; 4], [f64; 2])>,
    /// All tiles of the source, if some of the layer's do not own a rectangle of pixels.
    cover: Vec<RenderTile>,
    index: Indexed,
}

enum Indexed {
    Now(Arc<LayerIndex>),
    /// Left out until someone asks. If the index of that frame is freed first, never built.
    Later(Weak<deferred::Deferred>),
}

impl Meshes {
    pub(crate) fn holds_any(&self) -> bool {
        !self.live.is_empty()
    }

    /// Keep hits that were built after their frame, so that the next edit replaces only its own.
    pub(crate) fn settle(&mut self, of: &Arc<deferred::Deferred>, layer: usize, built: &Arc<LayerIndex>) {
        if let Some(LayerHits { index, .. }) = self.hits.get_mut(&layer)
            && matches!(index, Indexed::Later(d) if std::ptr::eq(d.as_ptr(), Arc::as_ptr(of)))
        {
            *index = Indexed::Now(Arc::clone(built));
        }
    }
}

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
        if length == 0 {
            return;
        }
        self.writes.push(json!({"mesh":mesh,"buffer":buffer,"offset":offset,"start":start,"length":length}));
    }

    fn words(&mut self, mesh: u32, buffer: &str, at: usize, v: &[u32]) {
        self.write(mesh, buffer, at * 4, v.iter().map(|w| w.to_le_bytes()));
    }

    fn shades(&mut self, mesh: u32, channel: usize, at: usize, v: &[Shade]) {
        self.write(mesh, SHADE[channel], at * 16, v.iter().flatten().map(|c| c.to_le_bytes()));
    }
}

fn unsupported<T>(what: &str) -> Result<T, Error> {
    Err(Error::Unsupported(format!("GPU prototype: {what}")))
}

/// The buffers of each channel.
const CLASS: [&str; 3] = ["class0", "class1", "class2"];
const SHADE: [&str; 3] = ["shade0", "shade1", "shade2"];

/// Runs of fewer equal values than this are sent again, as a write has a cost of its own.
const GAP: usize = 4;

/// A stencil value that no interior leaves.
const NO_MARK: u32 = 255;

/// Write how a channel changed.
fn update(
    out: &mut Writer,
    resizes: &mut Vec<J>,
    (id, k): (u32, usize),
    held: &mut HeldShades,
    new: Shades,
    slots: usize,
) {
    match new {
        Shades::Slots(changed) => {
            for (slot, shade) in changed {
                if std::mem::replace(&mut held.shades[slot], shade) != shade {
                    out.shades(id, k, slot, &[shade]);
                }
            }
        }
        Shades::Palette(rule, shades, Classes::Slots(changed)) => {
            let (old, of) = held.classes.as_mut().expect("some classes are held");
            for (slot, class) in changed {
                if std::mem::replace(&mut of[slot], class) != class {
                    out.words(id, CLASS[k], slot, &[class]);
                }
            }
            *old = rule;
            for run in runs(shades.len(), |i| shades[i] != held.shades[i]) {
                out.shades(id, k, run.start, &shades[run]);
            }
            held.shades = shades;
        }
        all => {
            let new = complete(PaintInputs::Unknown, all, None);
            if new.classes.is_some() || held.classes.is_some() {
                for run in runs(slots, |i| class_of(&new.classes, i) != class_of(&held.classes, i)) {
                    let classes: Vec<u32> = run.clone().map(|i| class_of(&new.classes, i)).collect();
                    out.words(id, CLASS[k], run.start, &classes);
                }
            }
            if new.shades.len() == held.shades.len() {
                for run in runs(new.shades.len(), |i| new.shades[i] != held.shades[i]) {
                    out.shades(id, k, run.start, &new.shades[run]);
                }
            } else {
                resizes.push(json!({"mesh":id,"channel":k,"size":new.shades.len() * 16}));
                out.shades(id, k, 0, &new.shades);
            }
            *held = new;
        }
    }
}

/// Screen-space primitives share a single non-indexed vertex buffer per layer.
fn vertex_buffer<const N: usize>(
    out: &mut Writer,
    next: &mut u32,
    creates: &mut Vec<J>,
    drops: &mut Vec<u32>,
    old: Option<(u32, Vec<[u32; N]>)>,
    rows: &[[u32; N]],
) -> u32 {
    if let Some((id, previous)) = old {
        if previous.len() == rows.len() {
            update_records(out, id, "vertex", &previous, rows);
            return id;
        }
        drops.push(id);
    }
    *next += 1;
    creates.push(json!({"mesh":*next,"vertices":std::mem::size_of_val(rows)}));
    out.words(*next, "vertex", 0, rows.as_flattened());
    *next
}

/// Write the records of a buffer that differ. Those beyond the end of `old` are new.
fn update_records<const N: usize>(out: &mut Writer, id: u32, buffer: &str, old: &[[u32; N]], new: &[[u32; N]]) {
    let mut runs = runs(new.len(), |i| old.get(i) != Some(&new[i]));
    runs.dedup_by(|b, a| {
        let near = b.start - a.end < GAP;
        if near {
            a.end = b.end;
        }
        near
    });
    for run in runs {
        out.words(id, buffer, run.start * N, new[run].as_flattened());
    }
}

/// All values of a channel, those that did not change from `held`.
fn complete(inputs: PaintInputs, new: Shades, held: Option<&HeldShades>) -> HeldShades {
    let (shades, classes) = match new {
        Shades::All(shades) => (shades, None),
        Shades::Palette(rule, shades, Classes::All(of)) => (shades, Some((rule, of))),
        Shades::Palette(rule, shades, Classes::Slots(changed)) => {
            let mut of = held.and_then(|held| held.classes.as_ref()).expect("some classes are held").1.clone();
            changed.into_iter().for_each(|(slot, class)| of[slot] = class);
            (shades, Some((rule, of)))
        }
        Shades::Slots(changed) => {
            let mut shades = held.expect("some values are held").shades.clone();
            changed.into_iter().for_each(|(slot, shade)| shades[slot] = shade);
            (shades, None)
        }
    };
    HeldShades { inputs, shades, classes }
}

/// Which value each slot has: that of its class, or its own.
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
    /// render. A layer that it cannot draw is left out of both, and listed with the reason in the
    /// header's `skipped`.
    pub fn gpu_frame(&mut self) -> Result<Vec<u8>, Error> {
        self.gpu_frame_at_pitch(0.)
    }

    /// Install a regular Mercator grid of elevations in meters for WebGPU.
    /// Bounds are [west,south,east,north] in degrees at the outer sample centers.
    /// Rows run from north to south. Pass [0,0] and no samples to remove it.
    pub fn set_gpu_terrain(&mut self, bounds: [f64; 4], size: [usize; 2], samples: Vec<f32>) -> Result<(), Error> {
        self.gpu.grid = if size == [0, 0] && samples.is_empty() {
            None
        } else {
            Some(Arc::new(camera::HeightField::new(bounds, size, samples)?))
        };
        self.gpu.grid_changed = true;
        Ok(())
    }

    /// Tilt a north-up building scene towards the north by 0 to 60 degrees.
    pub fn gpu_frame_at_pitch(&mut self, pitch: f64) -> Result<Vec<u8>, Error> {
        if !(0.0..=60.).contains(&pitch) {
            return Err(Error::Unsupported("GPU pitch must be in 0..=60 degrees".into()));
        }

        if !self.frame_needs().is_empty() {
            return Err(Error::NotReady);
        }
        if self.active_warp().is_some() || self.view.margin != 0 {
            return unsupported("a projected view or a margin");
        }
        // Like `render`, show the values that paint transitions lead to.
        self.step_paint_transitions(None);
        self.glyphs.store.settle();
        let mut meshes = std::mem::take(&mut self.gpu);
        // A failed frame leaves what the executor holds as it was.
        let kept = meshes.sheet.wasteful().then(|| (std::mem::take(&mut meshes.sheet), meshes.sheet_room.take()));
        meshes.sheet.begin();
        let old_sheet = kept.as_ref().and_then(|(_, room)| *room).map(|(id, _)| id);
        let result = self.build_gpu_frame(&mut meshes, old_sheet, pitch);
        if result.is_err() {
            meshes.sheet.roll_back();
            if let Some((sheet, room)) = kept {
                (meshes.sheet, meshes.sheet_room) = (sheet, room);
            }
        }
        self.gpu = meshes;
        let (bytes, index, inputs) = result?;
        self.add_hit_inputs(inputs);
        self.feature_index = index;
        Ok(bytes)
    }

    #[allow(clippy::type_complexity)]
    fn build_gpu_frame(
        &self,
        meshes: &mut Meshes,
        old_sheet: Option<u32>,
        pitch: f64,
    ) -> Result<(Vec<u8>, Option<Box<FeatureIndex>>, Option<deferred::Inputs>), Error> {
        let [w, h] = self.transform.pixel_size();
        let clip = [0, 0, w, h];
        let ctx = self.ctx();
        let eval = self.eval_context(self.transform.zoom);
        let mut index = self.queries_enabled.then(|| Box::new(FeatureIndex::new(self.screen_camera())));
        if let Some(index) = &mut index {
            // Only a layer that would be indexed whole is left out, so unlike on the CPU an edit
            // at rest still patches the last hits.
            index.defer = self.defer_hits && self.keep_buckets && self.paint_transitions.is_empty();
        }
        let mut frame = FrameTiles::default();
        let mut clear = [0u8; 4];
        let mut tiles = Vec::new();
        let mut hits = HashMap::default();
        let camera = camera::Camera::new(&self.transform, pitch, meshes.grid.as_deref(), self.tiled());
        let mut drape = None;
        // The layers that this frame leaves out, by their position, and why.
        let mut refused: HashMap<usize, &str> = HashMap::default();
        let mut effects = render::Effects::default();
        let light = std::cell::OnceCell::new();
        let scene_light = || light.get_or_init(|| render::ExtrusionLight::new(self.style.light.as_deref(), &ctx));
        if pitch != 0. || meshes.grid.is_some() {
            if self.tiled() || self.transform.identity {
                return unsupported("pitch and terrain require a Mercator viewport");
            }
            let mut buildings = false;
            for (i, layer) in self.style.layers.iter().enumerate() {
                if layer.is_hidden(&eval) {
                    continue;
                }
                match layer.layer_type() {
                    LayerType::Background if i == 0 => {}
                    LayerType::Raster | LayerType::Hillshade | LayerType::ColorRelief | LayerType::Heatmap
                        if !buildings =>
                    {
                        drape = Some(camera.drape());
                    }
                    LayerType::FillExtrusion => {
                        buildings = true;
                        if scene_light().shadow > 0.
                            || layer.paint_properties().is_set("fill-extrusion-ambient-occlusion-ground-intensity")
                        {
                            drape = Some(camera.drape());
                        }
                    }
                    // Surface marks use the same depth-tested ground and inverse
                    // projection as roads, even when listed after a building.
                    LayerType::Circle | LayerType::Symbol => drape = Some(camera.drape()),
                    LayerType::Fill | LayerType::Line if !buildings => drape = Some(camera.drape()),
                    LayerType::Fill | LayerType::Line => _ = refused.insert(i, "ground layers above extrusions"),
                    _ => _ = refused.insert(i, "this layer type with pitch or terrain"),
                }
            }
            if let Some(view) = camera.grid_view() {
                if let Some(idx) = &mut index {
                    idx.grid_terrain(meshes.grid.as_ref().unwrap().clone(), view, drape);
                }
                tiles.push(((TERRAIN, render::dummy_tile()), Part::Grid(view)));
            } else {
                let ground = camera.ground_mesh(drape.is_some());
                if let Some(idx) = &mut index {
                    idx.terrain(&ground, drape);
                }
                if !ground.is_empty() {
                    tiles.push(((TERRAIN, render::dummy_tile()), Part::Buildings(ground)));
                }
            }
        }
        // All labels compete for room, so they are placed before any layer is prepared.
        let symbols = |(i, l): (usize, &Layer)| {
            *l.layer_type() == LayerType::Symbol && !l.is_hidden(&eval) && !refused.contains_key(&i)
        };
        let mut skipped = Vec::new();
        let mut covers: Vec<Vec<RenderTile>> = Vec::new();
        let placed =
            self.style.layers.iter().enumerate().any(symbols).then(|| self.place_symbols(&ctx, &mut frame, true));
        for (i, layer) in self.style.layers.iter().enumerate() {
            if layer.is_hidden(&eval) {
                continue;
            }
            let before = tiles.len();
            let mut prepare = || {
                if let Some(what) = refused.get(&i) {
                    return unsupported(what);
                }
                match layer.layer_type() {
                    LayerType::Background => {
                        if self.layer_blend(layer) != LayerBlend::Normal {
                            return unsupported("background blending");
                        }
                        if i == 0
                            && let Some(color) = render::background_clear(layer, &ctx, w, h)
                        {
                            clear = color;
                            return Ok(());
                        }
                        if drape.is_some() {
                            return unsupported("draped scenes require a solid background");
                        }
                        let Some(color) = render::background_color(layer, &ctx, w, h) else {
                            return unsupported("patterned or clipped background");
                        };
                        tiles.push(((layer.index, render::dummy_tile()), Part::Background(color)));
                    }
                    LayerType::Fill | LayerType::Line | LayerType::Circle | LayerType::FillExtrusion => {
                        if self.layer_opacity(layer).is_some_and(|o| o < 1.)
                            || self.layer_blend(layer) != LayerBlend::Normal
                        {
                            return unsupported("layer compositing");
                        }
                        let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else {
                            return Ok(());
                        };
                        let resolved = frame.get(self, name, src);
                        if *layer.layer_type() == LayerType::FillExtrusion {
                            let rows = self.with_tiles(resolved, &ctx, src, layer, (w, h, clip), |tiles| {
                                render::gpu_extrusions(
                                    layer,
                                    &ctx,
                                    tiles,
                                    clip,
                                    &camera,
                                    scene_light(),
                                    &mut effects,
                                    index.as_deref_mut(),
                                )
                            })?;
                            if !rows.is_empty() {
                                tiles.push(((layer.index, render::dummy_tile()), Part::Buildings(rows)));
                            }
                            return Ok(());
                        }
                        let held = |tile| meshes.live.get(&(layer.index, tile)).map(|(_, held)| held);
                        let state = &self.feature_state.log;
                        let mut in_pixels = Vec::new();
                        let shapes = self.with_tiles(resolved, &ctx, src, layer, (w, h, clip), |tiles| {
                            let shapes = match layer.layer_type() {
                                LayerType::Fill => render::gpu_fills(layer, &ctx, tiles, clip, state, held)?,
                                LayerType::Circle if render::needs_pixels(layer, &ctx, tiles) => {
                                    in_pixels = render::gpu_circles(layer, &ctx, tiles, clip, index.as_deref_mut());
                                    return Ok(Vec::new());
                                }
                                LayerType::Circle => render::gpu_points(layer, &ctx, tiles, clip, state, held)?,
                                _ => render::gpu_lines(layer, &ctx, tiles, clip, state, held)?,
                            };
                            if let Some(index) = &mut index {
                                let old = meshes.hits.get(&layer.index);
                                let cover = &resolved.tiles;
                                hits.insert(
                                    layer.index,
                                    layer_hits(index, (i, layer), &ctx, tiles, clip, (&shapes, cover), old),
                                );
                            }
                            Ok::<_, Error>(shapes)
                        })?;
                        if !in_pixels.is_empty() {
                            tiles.push(((layer.index, render::dummy_tile()), Part::Circles(in_pixels)));
                        }
                        if shapes.iter().any(|shapes| shapes.owned) && !covers.contains(&resolved.tiles) {
                            covers.push(resolved.tiles.clone());
                        }
                        let cover = covers.iter().position(|cover| *cover == resolved.tiles);
                        let owner = |shapes: &TileShapes| {
                            let tile = resolved.tiles.iter().position(|t| *t == shapes.tile)?;
                            shapes.owned.then_some([cover?, tile + 1])
                        };
                        tiles.extend(
                            shapes.into_iter().map(|s| ((layer.index, s.tile), Part::Shapes(owner(&s), s.into()))),
                        );
                    }
                    LayerType::Symbol => {
                        let placed = placed.as_ref().expect("labels are placed");
                        let Some(group) = placed.leaders[layer.layout_zoom_group_index()] else { return Ok(()) };
                        if placed.debug.get(group).is_some_and(|debug| debug.iter().any(|d| !d.is_empty())) {
                            return unsupported("collision boxes");
                        }
                        let buckets = &placed.layers[group].1;
                        let places = (&placed.placements[group][..], &placed.shown[group]);
                        let labels = gpu_labels(layer, &ctx, (w, h), buckets, places, &mut meshes.sheet)?;
                        tiles.extend(labels.into_iter().map(|l| ((layer.index, l.tile), Part::Labels(l))));
                        if let (Some(index), Some((name, src))) =
                            (&mut index, layer.source().and_then(|s| self.sources.get_key_value(s)))
                        {
                            let resolved = frame.get(self, name, src);
                            self.index_symbols(index, layer, &ctx, src, resolved, placed, ((w, h), clip));
                        }
                    }
                    LayerType::Raster | LayerType::Hillshade | LayerType::ColorRelief => {
                        if self.layer_blend(layer) != LayerBlend::Normal {
                            return unsupported("layer compositing");
                        }
                        let Some(src) = layer.source().and_then(|s| self.sources.get(s)) else { return Ok(()) };
                        let Some((pictures, numbers, cover)) = self.gpu_pictures(layer, &ctx, src, (w, h)) else {
                            return Ok(());
                        };
                        if pictures.is_empty() {
                            return Ok(());
                        }
                        let kind = match layer.layer_type() {
                            LayerType::Raster => "raster",
                            LayerType::Hillshade => "hillshade",
                            _ => "relief",
                        };
                        if pictures.iter().any(|p| p.owner.is_some()) && !covers.contains(&cover) {
                            covers.push(cover.clone());
                        }
                        let set = covers.iter().position(|c| *c == cover);
                        let owner = |p: &Picture| Some([set?, cover.iter().position(|t| Some(*t) == p.owner)? + 1]);
                        let pictures = pictures.into_iter().map(|p| (owner(&p), p)).collect();
                        tiles.push(((layer.index, render::dummy_tile()), Part::Pictures(kind, pictures, numbers)));
                    }
                    LayerType::Heatmap => {
                        if self.layer_opacity(layer).is_some_and(|o| o < 1.)
                            || self.layer_blend(layer) != LayerBlend::Normal
                        {
                            return unsupported("layer compositing");
                        }
                        let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else {
                            return Ok(());
                        };
                        let resolved = frame.get(self, name, src);
                        let held = |tile| meshes.live.get(&(layer.index, tile)).map(|(_, held)| held);
                        let states = &self.feature_state.log;
                        let heat = self.with_tiles(resolved, &ctx, src, layer, (w, h, clip), |tiles| {
                            gpu_heatmap(layer, &ctx, tiles, clip, states, held)
                        })?;
                        let Some((mut shapes, Heat { intensity, numbers })) = heat else { return Ok(()) };
                        shapes.iter_mut().for_each(|s| s.intensity = Some(intensity));
                        tiles.extend(shapes.into_iter().map(|s| ((layer.index, s.tile), Part::Shapes(None, s.into()))));
                        tiles.push(((layer.index, render::dummy_tile()), Part::Heatmap(numbers)));
                    }
                    _ => return unsupported("this layer type"),
                }
                Ok(())
            };
            match prepare() {
                Err(Error::Unsupported(reason)) => {
                    tiles.truncate(before);
                    hits.remove(&layer.index);
                    skipped.push(json!({"layer":layer.id(),"reason":reason}));
                }
                result => result?,
            }
        }
        // A single max mask for all casters, including layers above the first.
        if !effects.0.is_empty() {
            let first = tiles
                .iter()
                .position(|((id, _), p)| *id != TERRAIN && matches!(p, Part::Buildings(_)))
                .unwrap_or(tiles.len());
            tiles.insert(first, ((GROUND_EFFECTS, render::dummy_tile()), Part::Buildings(effects.0)));
        }
        let inputs = index.as_mut().and_then(|index| {
            index.finish();
            self.defer_hits(index, (&self.transform, (w, h), false), frame, false)
        });
        if let Some(inputs) = &inputs {
            for LayerHits { index, .. } in hits.values_mut() {
                if let Indexed::Later(id) = index {
                    *id = inputs.id();
                }
            }
        }

        let outside = |part: &Part| matches!(part, Part::Shapes(_, s) if s.outline == Outline::Outside);
        // The rest cannot fail. Only now change what the executor is told to hold.
        meshes.hits = hits;
        let mut out = Writer::default();
        let (mut creates, mut resizes, mut draws) = (Vec::new(), Vec::new(), Vec::new());
        let mut old = std::mem::take(&mut meshes.live);
        let mut old_grid = meshes.grid_mesh.take();
        let mut old_buildings = std::mem::take(&mut meshes.buildings);
        let mut old_circles = std::mem::take(&mut meshes.circles);
        let mut old_pictures = std::mem::take(&mut meshes.pictures);
        let mut old_numbers = std::mem::take(&mut meshes.numbers);
        let mut images = std::mem::take(&mut meshes.images);
        images.iter_mut().for_each(|image| image.used = false);
        let mut new_images = Vec::new();
        let mut old_labels = std::mem::take(&mut meshes.labels);
        let mut drops: Vec<u32> = old_sheet.into_iter().collect();
        let mut grows = Vec::new();
        let sizes = meshes.sheet.sizes();
        let added = meshes.sheet.take_new();
        if sizes[0] > 0 {
            let room = sizes.map(|n| (n + n / 2).max(1024));
            let bytes = |[quads, texels]: [usize; 2]| json!({"quads":quads * 4,"texels":texels * 4});
            let sheet = match &mut meshes.sheet_room {
                Some((id, held)) => {
                    if sizes.iter().zip(&*held).any(|(n, held)| n > held) {
                        // Leave the one that still fits as it is.
                        *held = [0, 1].map(|k| if sizes[k] > held[k] { room[k] } else { held[k] });
                        grows.push(json!({"mesh":*id,"sheet":bytes(*held)}));
                    }
                    *id
                }
                None => {
                    meshes.next += 1;
                    creates.push(json!({"mesh":meshes.next,"sheet":bytes(room)}));
                    meshes.sheet_room = Some((meshes.next, room));
                    meshes.next
                }
            };
            let quads = added.quads.as_flattened();
            for (buffer, end, new) in [("quads", sizes[0], quads), ("texels", sizes[1], &added.texels)] {
                if !new.is_empty() {
                    out.words(sheet, buffer, end - new.len(), new);
                }
            }
        }
        // The outlines of a layer follow the interiors of all its tiles.
        let (mut outlines, mut last, mut mark) = (Vec::new(), None, 0);
        let mut dashes = std::mem::take(&mut meshes.dashes);
        dashes.iter_mut().for_each(|dash| dash.used = false);
        let mut new_dashes = Vec::new();
        for (key, part) in tiles {
            if last.replace(key.0) != Some(key.0) {
                draws.append(&mut outlines);
                // After so many layers, it matters little if an old mark hides a pixel of an outline.
                mark = if outside(&part) { mark % (NO_MARK - 1) + 1 } else { mark };
            }
            let (owner, shapes) = match part {
                Part::Shapes(owner, shapes) => (owner, *shapes),
                Part::Background(color) => {
                    draws.push(json!({"kind":"background","mesh":0,"clip":clip,"toScreen":color,"mark":0,"pieces":[]}));
                    continue;
                }
                Part::Heatmap(numbers) => {
                    let numbers: Vec<_> = numbers.into_iter().map(|v| [v.to_bits()]).collect();
                    let old = old_numbers.remove(&key.0);
                    let id = vertex_buffer(&mut out, &mut meshes.next, &mut creates, &mut drops, old, &numbers);
                    draws.push(
                        json!({"kind":"heatmap","mesh":id,"clip":clip,"toScreen":[1,1,0,0],"mark":0,"pieces":[]}),
                    );
                    meshes.numbers.insert(key.0, (id, numbers));
                    continue;
                }
                Part::Pictures(kind, pictures, numbers) => {
                    let rows: Vec<[u32; 5]> =
                        pictures.iter().flat_map(|(_, p)| &p.vertices).map(|v| v.map(f32::to_bits)).collect();
                    let old = old_pictures.remove(&key.0);
                    let id = vertex_buffer(&mut out, &mut meshes.next, &mut creates, &mut drops, old, &rows);
                    meshes.pictures.insert(key.0, (id, rows));
                    let rows: Vec<_> = numbers.into_iter().map(|v| [v.to_bits()]).collect();
                    let old = old_numbers.remove(&key.0);
                    let numbers = vertex_buffer(&mut out, &mut meshes.next, &mut creates, &mut drops, old, &rows);
                    meshes.numbers.insert(key.0, (numbers, rows));
                    let mut first = 0;
                    for (owner, picture) in pictures {
                        let i = images.iter().position(|i| i.pixels.same(&picture.pixels)).unwrap_or_else(|| {
                            meshes.next += 1;
                            let (width, height, texels) = picture.pixels.read();
                            let start = out.payload.len();
                            out.payload.extend(texels.as_flattened());
                            new_images.push(json!({"image":meshes.next,"start":start,"width":width,"height":height}));
                            images.push(Image { id: meshes.next, pixels: picture.pixels.clone(), used: false });
                            images.len() - 1
                        });
                        images[i].used = true;
                        let count = picture.vertices.len();
                        draws.push(json!({"kind":kind,"mesh":id,"clip":clip,"toScreen":[1,1,0,0],"mark":0,
                            "turn":[1,0],"owner":owner,"pieces":[[first,count]],"picture":{"image":images[i].id,
                            "numbers":numbers,"nearest":picture.nearest,"place":picture.place}}));
                        first += count;
                    }
                    continue;
                }
                Part::Circles(rows) => {
                    let id = vertex_buffer(
                        &mut out,
                        &mut meshes.next,
                        &mut creates,
                        &mut drops,
                        old_circles.remove(&key.0),
                        &rows,
                    );
                    draws.push(json!({"kind":"circle","mesh":id,"clip":clip,"toScreen":[1,1,0,0],"mark":0,"pieces":[[0,rows.len()]]}));
                    meshes.circles.insert(key.0, (id, rows));
                    continue;
                }
                Part::Grid(view) => {
                    let grid = meshes.grid.as_ref().unwrap();
                    let [cols, rows] = grid.size;
                    let count = (cols - 1) * (rows - 1) * 6;
                    let id = if old_grid.is_some_and(|(_, size)| size == grid.size) {
                        old_grid.take().unwrap().0
                    } else {
                        meshes.next += 1;
                        creates.push(
                            json!({"mesh":meshes.next,"vertex":cols*rows*16,"index":count*4,"class":0,"shades":[]}),
                        );
                        out.words(meshes.next, "index", 0, &grid.indices());
                        meshes.grid_changed = true;
                        meshes.next
                    };
                    if meshes.grid_changed {
                        out.words(id, "vertex", 0, grid.vertices().as_flattened());
                        meshes.grid_changed = false;
                    }
                    meshes.grid_mesh = Some((id, grid.size));
                    draws.push(json!({"kind":"terrain","mesh":id,"clip":clip,"toScreen":[1,1,0,0],
                        "mark":0,"pieces":view.pieces(grid),"grid":view.uniforms()}));
                    continue;
                }
                Part::Buildings(rows) => {
                    let id = vertex_buffer(
                        &mut out,
                        &mut meshes.next,
                        &mut creates,
                        &mut drops,
                        old_buildings.remove(&key.0),
                        &rows,
                    );
                    let kind = match key.0 {
                        TERRAIN => "terrain",
                        GROUND_EFFECTS => "effects",
                        _ => "extrusion",
                    };
                    let mut draw = json!({"kind":kind,"mesh":id,"clip":clip,"toScreen":[1,1,0,0],"mark":0,"pieces":[[0,rows.len()]]});
                    if key.0 == GROUND_EFFECTS || (key.0 != TERRAIN && !camera.tiled) {
                        draw["rotation"] = json!(camera.rotation());
                        if key.0 != GROUND_EFFECTS {
                            draw["perspective"] = json!(camera.drape().0);
                        }
                    }
                    draws.push(draw);
                    meshes.buildings.insert(key.0, (id, rows));
                    continue;
                }
                Part::Labels(labels) => {
                    let key = (key, labels.is_text);
                    let before = old_labels.remove(&key);
                    let new = HeldLabels::arrange(&labels, before.as_ref().map(|(_, held)| held));
                    let (id, held) = match before {
                        // Buffers of another size are new ones, which leave the old frame alone.
                        Some((id, held)) if held.capacity == new.capacity => (id, Some(held)),
                        before => {
                            drops.extend(before.map(|(id, _)| id));
                            meshes.next += 1;
                            let [instance, record, paint] = new.capacity;
                            creates.push(json!({"mesh":meshes.next,
                                "label":{"instance":instance * 8,"record":record * 24,"paint":paint * 48}}));
                            (meshes.next, None)
                        }
                    };
                    let old = held.as_ref();
                    update_records(&mut out, id, "instance", old.map_or(&[], |h| &h.instances), &new.instances);
                    update_records(&mut out, id, "record", old.map_or(&[], |h| &h.records), &new.records);
                    update_records(&mut out, id, "paint", old.map_or(&[], |h| &h.paints), &new.paints);
                    for [halo, fill] in &labels.passes {
                        draws.push(json!({"mesh":id,"kind":"label","pieces":[[0, new.instances.len()]],"clip":clip,
                            "toScreen":labels.to_screen,"mark":0,"label":{"sheet":meshes.sheet_room.map(|(id, _)| id),
                            "gamma":labels.gamma,"linear":labels.linear,"halo":halo,"fill":fill}}));
                    }
                    meshes.labels.insert(key, (id, new));
                    continue;
                }
            };
            let before = old.remove(&key);
            let (id, held) = match shapes.geometry {
                Geometry::Slots(slots, layout) => {
                    let (id, mut held) = before.expect("slots change in a held tile");
                    held.layout = layout;
                    for Replaced { slot, at, mesh, hash } in slots {
                        let [vertices, indices] = at.map(|v| v as usize);
                        out.words(id, "vertex", vertices * shapes.stride, &mesh.vertices);
                        out.words(id, "index", indices, &mesh.indices);
                        held.hashes[slot] = hash;
                    }
                    let slots = held.hashes.len();
                    for (k, (held, (inputs, new))) in held.channels.iter_mut().zip(shapes.channels).enumerate() {
                        update(&mut out, &mut resizes, (id, k), held, new, slots);
                        held.inputs = inputs;
                    }
                    held.revision = shapes.revision;
                    (id, held)
                }
                Geometry::All(mesh, hashes, layout) => {
                    let known = |k: usize| before.as_ref().and_then(|b| b.1.channels.get(k));
                    let channels: Vec<_> =
                        (0..).zip(shapes.channels).map(|(k, (inputs, new))| complete(inputs, new, known(k))).collect();
                    // A new mesh leaves frames that still use the old one alone.
                    if let Some(before) = before {
                        old.insert(key, before);
                    }
                    meshes.next += 1;
                    let id = meshes.next;
                    let [vertices, indices] = layout.capacity;
                    let sizes: Vec<_> = channels.iter().map(|c| c.shades.len() * 16).collect();
                    creates.push(
                        json!({"mesh":id,"vertex":vertices as usize * shapes.stride * 4,"index":indices as usize * 4,
                        "class":hashes.len() * 4,"shades":sizes}),
                    );
                    out.words(id, "vertex", 0, &mesh.vertices);
                    out.words(id, "index", 0, &mesh.indices);
                    for (k, channel) in channels.iter().enumerate() {
                        let classes: Vec<u32> = (0..hashes.len()).map(|i| class_of(&channel.classes, i)).collect();
                        out.words(id, CLASS[k], 0, &classes);
                        out.shades(id, k, 0, &channel.shades);
                    }
                    (id, HeldTile { kind: shapes.kind, revision: shapes.revision, layout, hashes, channels })
                }
            };
            // An interior leaves its mark, and an outline avoids it.
            let (interior, avoid) = if shapes.outline == Outline::Outside { (mark, mark) } else { (0, NO_MARK) };
            let draw = |kind, pieces, mark| {
                json!({"mesh":id,"kind":kind,"pieces":pieces,"clip":shapes.clip,"toScreen":shapes.to_screen,
                    "mark":mark,"turn":shapes.turn,"owner":owner})
            };
            let mut interior = draw(shapes.kind, held.layout.pieces(usize::from(shapes.indexed)), interior);
            if let Some(scale) = shapes.dash {
                let i = dashes.iter().position(|dash| *dash.key == *scale.dash).unwrap_or_else(|| {
                    meshes.next += 1;
                    let (texture, full) = scale.dash.texture();
                    let start = out.payload.len();
                    out.payload.extend(&texture);
                    new_dashes.push(json!({"dash":meshes.next,"start":start,"length":texture.len()}));
                    let rows = texture.len() / 256;
                    dashes.push(Dashes { id: meshes.next, key: scale.dash.clone(), rows, full, used: false });
                    dashes.len() - 1
                });
                let dash = &mut dashes[i];
                dash.used = true;
                let length = dash.key.length();
                interior["dash"] = json!({"id":dash.id,"rows":dash.rows,"full":dash.full,"along":scale.along / length,
                    "offset":scale.offset,"soft":1. / self.transform.pixel_ratio / length});
            }
            if let Some(intensity) = shapes.intensity {
                interior["intensity"] = json!(intensity);
            }
            draws.push(interior);
            if shapes.outline != Outline::None {
                outlines.push(draw("outline", held.layout.pieces(0), avoid));
            }
            meshes.live.insert(key, (id, held));
        }
        draws.append(&mut outlines);
        drops.extend(old.into_values().map(|(id, _)| id));
        drops.extend(old_grid.map(|(id, _)| id));
        drops.extend(old_buildings.into_values().map(|(id, _)| id));
        drops.extend(old_circles.into_values().map(|(id, _)| id));
        drops.extend(old_pictures.into_values().map(|(id, _)| id));
        drops.extend(old_numbers.into_values().map(|(id, _)| id));
        let unused_images: Vec<u32> = images.iter().filter(|image| !image.used).map(|image| image.id).collect();
        images.retain(|image| image.used);
        meshes.images = images;
        drops.extend(old_labels.into_values().map(|(id, _)| id));
        drops.sort_unstable();
        let unused: Vec<u32> = dashes.iter().filter(|dash| !dash.used).map(|dash| dash.id).collect();
        dashes.retain(|dash| dash.used);
        meshes.dashes = dashes;
        // Where each tile is. One of a higher zoom owns the pixels that it shares with its parents.
        let quads = |cover: &Vec<RenderTile>| {
            let mut order: Vec<usize> = (0..cover.len()).collect();
            order.sort_by_key(|&i| cover[i].canonical.z);
            let quad = |i: usize| (i + 1, ctx.tile_corners(&cover[i]));
            order.into_iter().map(quad).collect::<Vec<_>>()
        };
        let covers: Vec<_> = covers.iter().map(quads).collect();
        let mut header =
            json!({"width":w,"height":h,"drape":drape.map(|d|d.0),"pixelRatio":self.transform.pixel_ratio,"clear":clear,"creates":creates,"grows":grows,"resizes":resizes,"writes":out.writes,
            "draws":draws,"drops":drops,"dashes":new_dashes,"unusedDashes":unused,"covers":covers,"skipped":skipped,"images":new_images,"unusedImages":unused_images})
            .to_string()
            .into_bytes();
        header.resize(header.len().next_multiple_of(4), b' ');
        let mut bytes = (header.len() as u32).to_le_bytes().to_vec();
        bytes.append(&mut header);
        bytes.append(&mut out.payload);
        Ok((bytes, index, inputs))
    }
}

/// Index the hits of a layer, or leave them for later if all are needed. The changes that updated its
/// triangles also say which hits to replace.
fn layer_hits(
    index: &mut FeatureIndex,
    (position, layer): (usize, &Layer),
    ctx: &render::Ctx,
    tiles: &[render::TileFeatures],
    clip: [usize; 4],
    (shapes, cover): (&[TileShapes], &[RenderTile]),
    old: Option<&LayerHits>,
) -> LayerHits {
    index.set_clip(clip);
    let place: Vec<_> = shapes.iter().map(|f| (f.tile, f.clip, f.to_screen, f.turn)).collect();
    let cover = if shapes.iter().any(|f| f.owned) { cover } else { &[] };
    let changed: Option<Vec<(RenderTile, usize)>> = shapes
        .iter()
        .map(|f| Some(f.features.as_ref()?.iter().map(|&i| (f.tile, i))))
        .collect::<Option<Vec<_>>>()
        .map(|c| c.into_iter().flatten().collect());
    let finish = |index| LayerHits { layer: layer.id().to_owned(), tiles: place.clone(), cover: cover.to_vec(), index };
    let old =
        old.filter(|o| o.layer == layer.id() && o.tiles == place && o.cover == cover).and_then(|o| match &o.index {
            Indexed::Now(index) => Some(index),
            _ => None,
        });
    if let (Some(old), Some(changed)) = (old, changed) {
        if changed.is_empty() {
            index.push_layer(old.clone());
            return finish(Indexed::Now(old.clone()));
        }
        let order: Vec<RenderTile> = tiles.iter().map(|tf| tf.tile).collect();
        if let Some((base, replaced)) = old.delta_base(&order) {
            let mut replaced = replaced.cloned().unwrap_or_default();
            replaced.extend(changed);
            if replaced.len() <= MAX_QUERY_DELTA {
                let mut subset: Vec<_> = replaced.iter().copied().collect();
                subset.sort_unstable_by_key(|(tile, i)| (order.iter().position(|t| t == tile), *i));
                index.begin_delta_layer(layer, clip, base, order, replaced);
                render::query_vector_layer(layer, ctx, tiles, clip, Some(&subset), index);
                return finish(Indexed::Now(index.finish_layer().expect("a layer was begun")));
            }
        }
    }
    if index.skip(position) {
        return finish(Indexed::Later(Weak::new()));
    }
    index.begin_layer(layer, clip);
    render::query_vector_layer(layer, ctx, tiles, clip, None, index);
    finish(Indexed::Now(index.finish_layer().expect("a layer was begun")))
}

#[cfg(test)]
mod tests;
