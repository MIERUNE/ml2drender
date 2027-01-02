//! WebGPU consumer of projected [`Batch`] sources.
//!
//! Keeps GPU-specific vertex quantization (`origin`, `unit`, integer `anchor`), per-layer
//! [`BatchMesh`] filtering, and `chunk_tile` buffer keys out of the backend-neutral [`crate::batch`]
//! source storage.

use crate::{
    ActiveProjection, Error, HashMap, Renderer,
    batch::{Batch, CHUNK, NOWHERE, P, Parts, Placement, Row, Rows, parse_rows, slots_of, union},
    expression::{self as ex, GlobalState, analysis::Dependencies as D, style::LayerType},
    query::batch::{BatchHits, Reach},
    render::{
        Ctx,
        changes::{ChangeLog, Changes, Revision},
        gpu::{HeldTile, Shades, Shared, TileShapes},
    },
    reproject::Warp,
    style::Layer,
    tile::{RenderTile, TileId},
};
use serde_json::Value as J;
use std::{cell::Cell, ops::Range, sync::Arc};

/// Vertices are less than this many units from the origin, so that the difference of two fits into an `i32`.
const FARTHEST: f64 = (1_u32 << 30) as f64;

/// What stands for a chunk where WebGPU buffer caches key by a tile.
pub(crate) fn chunk_tile(chunk: usize) -> RenderTile {
    RenderTile { overscaled_z: u8::MAX, wrap: chunk as i32, canonical: TileId { z: 0, x: 0, y: 0 } }
}

fn origin_and_unit(rows: &Rows) -> (P, f64) {
    let b = rows.iter().fold(NOWHERE, |b, row| union(b, row.bounds()));
    if b[0] <= b[2] {
        let origin = [f64::midpoint(b[0], b[2]), f64::midpoint(b[1], b[3])];
        // Edits can go twice as far. Coordinates have no more than 16 digits anyway.
        let least = origin[0].abs().max(origin[1].abs()).max(1e-3) * 1e-7;
        let reach = ((b[2] - b[0]).max(b[3] - b[1]) / 2.).max(least);
        let unit = (2. * reach / FARTHEST).log2().ceil().exp2();
        (origin, unit)
    } else {
        ([0.; 2], 1.)
    }
}

fn exceeds_quantized_range(origin: P, unit: f64, b: [f64; 4]) -> bool {
    b[0] <= b[2]
        && (origin[0] - b[0]).max(b[2] - origin[0]).max(origin[1] - b[1]).max(b[3] - origin[1]) >= FARTHEST * unit
}

/// GPU placement adding integer anchor quantization on top of the shared [`Placement`].
#[derive(Clone, Copy)]
pub(crate) struct GpuPlacement {
    pub(crate) place: Placement,
    /// The origin in units of a vertex.
    pub(crate) anchor: [i32; 2],
    pub(crate) unit: f64,
}

impl GpuPlacement {
    fn new(warp: &Warp, [x, y]: P, unit: f64) -> Result<Self, Error> {
        let middle = warp.middle();
        let middle = [middle[0] - x, y - middle[1]];
        let anchor = middle.map(|v| (v / unit).round().clamp(-FARTHEST, FARTHEST));
        let origin = [x + anchor[0] * unit, y - anchor[1] * unit];
        let place = Placement::new(warp, origin)?;
        Ok(Self { place, anchor: anchor.map(|v| v as i32), unit })
    }
}

/// All that the vertices of a layer depend on besides the features themselves. A change of anything else,
/// like a color, an opacity, a width, a blur, an offset, a feature state or the camera, rebuilds nothing.
struct MeshKey {
    /// For the filter, and for how lines are joined. Compiled expressions are compared by address, which
    /// this keeps from being used again.
    layer: ex::style::Layer,
    /// The integer zoom, if the filter or the layout reads it.
    zoom: Option<i32>,
    /// If they read it.
    state: Option<GlobalState>,
}

const LINE_LAYOUT: [ex::style::Layout; 4] = {
    use ex::style::Layout::*;
    [LineJoin, LineCap, LineMiterLimit, LineRoundLimit]
};

fn layout_of(layer: &ex::style::Layer) -> &'static [ex::style::Layout] {
    if *layer.layer_type() == LayerType::Line { &LINE_LAYOUT } else { &[] }
}

impl MeshKey {
    fn new(layer: &Layer, ctx: &Ctx) -> Result<Self, Error> {
        let layout = layout_of(layer).iter().map(|&k| layer.layout(k).dependencies());
        let reads = layout.chain(layer.filter().map(|f| f.dependencies())).fold(D::default(), |a, b| a | b);
        let known = D::FEATURE_PROPERTIES | D::FEATURE_ID | D::GEOMETRY_TYPE | D::ZOOM | D::GLOBAL_STATE;
        if !known.contains(reads) {
            return Err(Error::Unsupported("GPU prototype: this filter or layout of untiled features".into()));
        }
        Ok(Self {
            layer: (**layer).clone(),
            zoom: reads.contains(D::ZOOM).then_some(ctx.transform.zoom.floor() as i32),
            state: ctx.global_state.filter(|_| reads.contains(D::GLOBAL_STATE)).cloned(),
        })
    }

    fn same(&self, other: &Self) -> bool {
        let (a, b) = (&self.layer, &other.layer);
        let value = |&k: &ex::style::Layout| {
            let (a, b) = (a.layout(k), b.layout(k));
            match (a.input_independent_value(), b.input_independent_value()) {
                (Some(a), Some(b)) => a.structural_eq(&b),
                (None, None) => a.as_expression().zip(b.as_expression()).is_some_and(|(a, b)| std::ptr::eq(a, b)),
                _ => false,
            }
        };
        let filter = match (a.filter(), b.filter()) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        filter
            && a.layer_type() == b.layer_type()
            && layout_of(a).iter().all(value)
            && self.zoom == other.zoom
            && GlobalState::changed_keys(self.state.as_ref(), other.state.as_ref()).next().is_none()
    }
}

/// A batch as one WebGPU layer shows it. Triangles are made from the rows when they are sent, and not kept.
pub(crate) struct BatchMesh {
    key: MeshKey,
    /// Of the chunks of the batch.
    seen: Vec<Revision>,
    pub(crate) rows: Rows,
    origin: P,
    unit: f64,
    /// Whether the filter accepts each slot. The mesh of the others is empty.
    shown: Parts<bool>,
    /// For each chunk, by slot within it.
    logs: Vec<ChangeLog<usize>>,
    /// How many slots were turned into triangles so far.
    pub(crate) built: Cell<usize>,
    /// How far lines reach in each chunk, for hits.
    reach: Vec<Reach>,
}

/// Some consecutive slots of a mesh.
#[derive(Clone, Copy)]
pub(crate) struct Chunk<'a> {
    mesh: &'a BatchMesh,
    index: usize,
}

impl<'a> Chunk<'a> {
    fn range(self) -> Range<usize> {
        slots_of(self.index, self.mesh.rows.len())
    }

    pub(crate) fn len(self) -> usize {
        self.range().len()
    }

    pub(crate) fn row(self, slot: usize) -> &'a Row {
        self.mesh.rows.get(self.index * CHUNK + slot)
    }

    pub(crate) fn rows(self) -> impl Iterator<Item = &'a Row> {
        self.range().map(move |slot| &**self.mesh.rows.get(slot))
    }

    pub(crate) fn log(self) -> &'a ChangeLog<usize> {
        &self.mesh.logs[self.index]
    }

    /// The row of a slot that turns into triangles, if the layer shows it.
    pub(crate) fn build(self, slot: usize) -> Option<&'a Row> {
        self.mesh.built.set(self.mesh.built.get() + 1);
        self.mesh.shown.get(self.index * CHUNK + slot).then(|| self.row(slot))
    }

    /// The first two words of a vertex.
    pub(crate) fn vertex(self, [x, y]: P) -> [u32; 2] {
        let ([ox, oy], unit) = (self.mesh.origin, self.mesh.unit);
        [x - ox, oy - y].map(|v| (v / unit).round() as i32 as u32)
    }
}

impl BatchMesh {
    pub(crate) fn chunks(&self) -> impl Iterator<Item = Chunk<'_>> {
        (0..self.logs.len()).map(|index| Chunk { mesh: self, index })
    }

    fn update(old: Option<Self>, batch: &Batch, layer: &Layer, ctx: &Ctx) -> Result<Self, Error> {
        let key = MeshKey::new(layer, ctx)?;
        let env = ctx.eval_environment(ctx.transform.zoom.floor());
        let rows = batch.rows();
        let batch_logs = batch.logs();
        let shows = |slot: usize| {
            let row = rows.get(slot);
            let accepts =
                |f: &Arc<ex::Expression>| f.evaluate(&env.context().with_feature(&row.feature().feature)).is_truthy();
            row.is_live() && layer.filter().is_none_or(accepts)
        };
        let len = rows.len();
        let built = old.as_ref().map_or(0, |old| old.built.get());
        let Some(mut mesh) = old.filter(|old| old.key.same(&key)) else {
            let (origin, unit) = origin_and_unit(rows);
            return Ok(Self {
                key,
                seen: batch_logs.iter().map(ChangeLog::now).collect(),
                rows: rows.clone(),
                origin,
                unit,
                shown: Parts::new((0..len).map(shows).collect()),
                logs: batch_logs.iter().map(|_| ChangeLog::default()).collect(),
                built: Cell::new(built),
                reach: vec![Reach::Same(0.); batch_logs.len()],
            });
        };
        mesh.key = key;
        mesh.seen.truncate(batch_logs.len());
        let new = |i: usize, log: &ChangeLog<usize>| mesh.seen.get(i) != Some(&log.now());
        if mesh.rows.len() == len && !batch_logs.iter().enumerate().any(|(i, log)| new(i, log)) {
            return Ok(mesh);
        }
        let shown = &mut mesh.shown;
        if len < shown.len() {
            shown.truncate(len);
        } else {
            shown.extend(std::iter::repeat_n(false, len - shown.len()));
        }
        mesh.logs.resize_with(batch_logs.len(), ChangeLog::default);
        mesh.reach.resize(batch_logs.len(), Reach::Same(0.));
        let mut recenter = false;
        for (i, log) in batch_logs.iter().enumerate() {
            match mesh.seen.get(i).map_or(Changes::Rebuilt, |&seen| log.since(seen)) {
                Changes::Unchanged => {}
                Changes::Updated(slots) => {
                    for &slot_in_chunk in &slots {
                        let slot = i * CHUNK + slot_in_chunk;
                        *shown.edit(slot) = shows(slot);
                        if exceeds_quantized_range(mesh.origin, mesh.unit, rows.get(slot).bounds()) {
                            recenter = true;
                        }
                    }
                    mesh.logs[i].record(&slots);
                }
                Changes::Rebuilt => {
                    slots_of(i, len).for_each(|slot| *shown.edit(slot) = shows(slot));
                    mesh.logs[i] = ChangeLog::default();
                    recenter = true;
                }
            }
        }
        if recenter {
            (mesh.origin, mesh.unit) = origin_and_unit(rows);
            mesh.logs = std::iter::repeat_with(ChangeLog::default).take(batch_logs.len()).collect();
        }
        mesh.seen = batch_logs.iter().map(ChangeLog::now).collect();
        mesh.rows.clone_from(rows);
        Ok(mesh)
    }

    /// Follow the strokes that a frame is about to send. Doing so again changes nothing, in case it fails.
    fn follow(&mut self, chunk: usize, strokes: &Shades, pixel_ratio: f64) {
        // `render::line::strip::Stroke` adds half a device pixel for a smooth edge.
        let reach = |s: &[f32; 4]| if s[0] > 0. { s[0] * pixel_ratio as f32 - 0.5 } else { 0. };
        let held = &mut self.reach[chunk];
        match strokes {
            Shades::Palette(_, shades, _) => *held = Reach::Same(reach(&shades[0])),
            Shades::All(all) => {
                let all: Vec<f32> = all.iter().map(reach).collect();
                *held = Reach::Each { most: all.iter().copied().fold(0., f32::max), of: Arc::new(all) };
            }
            Shades::Slots(slots) if slots.is_empty() => {}
            Shades::Slots(slots) => {
                let Reach::Each { of, most } = held else { unreachable!("all strokes came before") };
                let of = Arc::make_mut(of);
                for (slot, s) in slots {
                    // Features behind the others come with their strokes.
                    of.resize(of.len().max(slot + 1), 0.);
                    of[*slot] = reach(s);
                    *most = most.max(of[*slot]);
                }
            }
        }
    }
}

/// GPU-side retained per-layer meshes for [`Batch`] sources.
#[derive(Default)]
pub(crate) struct Batches {
    /// By `Layer::index`.
    meshes: HashMap<usize, BatchMesh>,
}

impl Batches {
    pub(crate) fn retain_meshes(&mut self, keep: impl Fn(&str) -> bool) {
        self.meshes.retain(|_, mesh| mesh.key.layer.source().is_some_and(&keep));
    }

    /// The draws of a layer, one for each chunk, and its hits if `query` asks for them.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare<'h>(
        &mut self,
        batch: &Batch,
        layer: &Layer,
        ctx: &Ctx,
        view: Option<&ActiveProjection>,
        clip: [usize; 4],
        shared: &Shared,
        held: impl Fn(RenderTile) -> Option<&'h HeldTile>,
        query: bool,
    ) -> Result<(Vec<TileShapes>, Option<BatchHits>), Error> {
        let unsupported = |what: &str| Err(Error::Unsupported(format!("GPU prototype: untiled features {what}")));
        let Some(ActiveProjection::Projected(view, warp)) = view else { return unsupported("outside of their CRS") };
        if warp.canonical_crs(&view.projjson)? != batch.canonical_crs() {
            return unsupported("outside of their CRS");
        }
        let ty = layer.layer_type();
        if !matches!(ty, LayerType::Fill | LayerType::Line) {
            return unsupported("of this layer type");
        }
        let mesh = BatchMesh::update(self.meshes.remove(&layer.index), batch, layer, ctx)?;
        let mesh = self.meshes.entry(layer.index).insert_entry(mesh).into_mut();
        let gpu_place = GpuPlacement::new(warp, mesh.origin, mesh.unit)?;
        let at = (&gpu_place, clip);
        let shapes = if *ty == LayerType::Fill {
            crate::render::fill::gpu::prepare_batch(layer, ctx, mesh, at, shared, held)?
        } else {
            let (shapes, offset) = crate::render::line::gpu::prepare_batch(layer, ctx, mesh, at, shared, held)?;
            if query && offset {
                return unsupported("with both line-offset and queries");
            }
            for (chunk, shapes) in shapes.iter().enumerate() {
                mesh.follow(chunk, &shapes.channels[1].1, ctx.transform.pixel_ratio);
            }
            shapes
        };
        let hits = query.then(|| BatchHits {
            rows: mesh.rows.clone(),
            shown: Some(mesh.shown.clone()),
            grid: Arc::clone(batch.grid()),
            place: gpu_place.place,
            reach: (*ty == LayerType::Line).then(|| mesh.reach.clone()),
            zoom: ctx.transform.zoom,
        });
        Ok((shapes, hits))
    }

    #[cfg(test)]
    pub(super) fn built(&self) -> usize {
        self.meshes.values().map(|mesh| mesh.built.get()).sum()
    }
}

impl Renderer {
    /// Attach projected features to a GeoJSON source for subsequent WebGPU frames.
    /// Each feature has a unique string or safe integer ID. Coordinates use the
    /// projected view's CRS (east, north). Returns the revision for the next edit.
    pub fn set_gpu_batch(&mut self, source: &str, projjson: &str, features: &J) -> Result<u32, Error> {
        self.install_batch(source, projjson, parse_rows(features)?)
    }

    /// Replace existing IDs in place, append new ones and remove IDs. All
    /// validation precedes mutation. A stale revision requires a fresh snapshot.
    pub fn edit_gpu_batch(&mut self, source: &str, base: u32, upsert: &J, remove: &J) -> Result<u32, Error> {
        self.patch_batch(source, base, parse_rows(upsert)?, remove)
    }

    /// Read a snapshot or a revision-checked patch. A host can also send
    /// begin, append*, commit for one source. Intermediate revisions are zero.
    /// Dropping a renderer or interrupting the sequence discards staged rows.
    #[doc(hidden)]
    pub fn gpu_batch_json(&mut self, json: &[u8]) -> Result<u32, Error> {
        self.apply_batch_json(json)
    }

    /// Show the tiles of `source` again.
    pub fn remove_gpu_batch(&mut self, source: &str) {
        self.remove_batch(source);
    }
}
