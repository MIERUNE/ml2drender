//! WebGPU meshes and camera-relative integer vertex encoding for projected features.
use crate::{
    Error, HashMap, ProjectionState,
    batch::{Batch, BatchHits, CHUNK, NOWHERE, P, Parts, Reach, Row, Rows, union},
    expression::{self as ex, GlobalState, analysis::Dependencies as D, style::LayerType},
    mvt::GeomType,
    render::{
        Ctx,
        changes::{ChangeLog, Changes, Revision},
        gpu::{HeldTile, Shades, Shared, TileShapes},
    },
    reproject::Warp,
    style::Layer,
    tile::{RenderTile, TileId},
};
use std::{cell::Cell, ops::Range, sync::Arc};

/// What stands for a chunk where others have a tile.
pub(crate) fn chunk_tile(chunk: usize) -> RenderTile {
    RenderTile { overscaled_z: u8::MAX, wrap: chunk as i32, canonical: TileId { z: 0, x: 0, y: 0 } }
}

fn slots_of(chunk: usize, len: usize) -> Range<usize> {
    chunk * CHUNK..((chunk + 1) * CHUNK).min(len)
}

/// Vertices are less than this many units from the origin, so that the difference of two fits into an `i32`.
const FARTHEST: f64 = (1_u32 << 30) as f64;

#[derive(Clone, Copy)]
struct Encoding {
    origin: P,
    unit: f64,
}

impl Encoding {
    fn recenter(rows: &Rows) -> Self {
        let b = rows.iter().fold(NOWHERE, |b, row| union(b, row.bounds()));
        if b[0] > b[2] {
            return Self { origin: [0.; 2], unit: 1. };
        }
        let origin = [f64::midpoint(b[0], b[2]), f64::midpoint(b[1], b[3])];
        let least = origin[0].abs().max(origin[1].abs()).max(1e-3) * 1e-7;
        let reach = ((b[2] - b[0]).max(b[3] - b[1]) / 2.).max(least);
        Self { origin, unit: (2. * reach / FARTHEST).log2().ceil().exp2() }
    }

    fn fits(self, b: [f64; 4]) -> bool {
        let [x, y] = self.origin;
        (x - b[0]).max(b[2] - x).max(y - b[1]).max(b[3] - y) < FARTHEST * self.unit
    }

    fn placement(self, warp: &Warp) -> Result<Placement, Error> {
        let Self { origin: [x, y], unit } = self;
        let [mx, my] = warp.middle();
        let anchor = [mx - x, y - my].map(|v| (v / unit).round().clamp(-FARTHEST, FARTHEST));
        let origin = [x + anchor[0] * unit, y - anchor[1] * unit];
        Ok(Placement { screen: crate::batch::Placement::new(warp, origin)?, anchor: anchor.map(|v| v as i32), unit })
    }
}

pub(crate) struct Placement {
    pub(crate) screen: crate::batch::Placement,
    pub(crate) anchor: [i32; 2],
    pub(crate) unit: f64,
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

/// A batch as one layer shows it. Triangles are made from the rows when they are sent, and not kept.
pub(crate) struct BatchMesh {
    key: MeshKey,
    /// Of the chunks of the batch.
    seen: Vec<Revision>,
    pub(crate) rows: Rows,
    encoding: Encoding,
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
        let ([ox, oy], unit) = (self.mesh.encoding.origin, self.mesh.encoding.unit);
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
        let shows = |slot: usize| {
            let row = batch.rows.get(slot);
            let accepts =
                |f: &Arc<ex::Expression>| f.evaluate(&env.context().with_feature(&row.feature().feature)).is_truthy();
            row.feature().ty != GeomType::Unknown && layer.filter().is_none_or(accepts)
        };
        let len = batch.rows.len();
        let built = old.as_ref().map_or(0, |old| old.built.get());
        let Some(mut mesh) = old.filter(|old| old.key.same(&key)) else {
            return Ok(Self {
                key,
                seen: batch.logs.iter().map(ChangeLog::now).collect(),
                rows: batch.rows.clone(),
                encoding: Encoding::recenter(&batch.rows),
                shown: Parts::new((0..len).map(shows).collect()),
                logs: batch.logs.iter().map(|_| ChangeLog::default()).collect(),
                built: Cell::new(built),
                reach: vec![Reach::Same(0.); batch.logs.len()],
            });
        };
        mesh.key = key;
        mesh.seen.truncate(batch.logs.len());
        let new = |i: usize, log: &ChangeLog<usize>| mesh.seen.get(i) != Some(&log.now());
        if mesh.rows.len() == len && !batch.logs.iter().enumerate().any(|(i, log)| new(i, log)) {
            return Ok(mesh);
        }
        let shown = &mut mesh.shown;
        if len < shown.len() {
            shown.truncate(len);
        } else {
            shown.extend(std::iter::repeat_n(false, len - shown.len()));
        }
        mesh.logs.resize_with(batch.logs.len(), ChangeLog::default);
        mesh.reach.resize(batch.logs.len(), Reach::Same(0.));
        // Test only edited rows. A change of encoding invalidates every vertex buffer.
        let mut far = false;
        let mut replaced = false;
        let mut update_slot = |slot| {
            far |= !mesh.encoding.fits(batch.rows.get(slot).bounds());
            *shown.edit(slot) = shows(slot);
        };
        for (i, log) in batch.logs.iter().enumerate() {
            match mesh.seen.get(i).map_or(Changes::Rebuilt, |&seen| log.since(seen)) {
                Changes::Unchanged => {}
                Changes::Updated(slots) => {
                    slots.iter().map(|slot| i * CHUNK + slot).for_each(&mut update_slot);
                    mesh.logs[i].record(&slots);
                }
                Changes::Rebuilt => {
                    // A new snapshot or compacted batch can have a much smaller extent.
                    // Use the same fine vertex units as a fresh renderer.
                    replaced |= i == 0;
                    slots_of(i, len).for_each(&mut update_slot);
                    mesh.logs[i] = ChangeLog::default();
                }
            }
        }
        mesh.seen = batch.logs.iter().map(ChangeLog::now).collect();
        mesh.rows.clone_from(&batch.rows);
        if replaced || far {
            mesh.encoding = Encoding::recenter(&batch.rows);
            mesh.logs.iter_mut().for_each(|log| *log = ChangeLog::default());
        }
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

#[derive(Default)]
pub(super) struct BatchMeshes {
    /// By `Layer::index`.
    meshes: HashMap<usize, BatchMesh>,
}

impl crate::Renderer {
    // Committed data follows the source. Only staging and GPU caches
    // outlive that storage and need explicit retirement on source changes.
    pub(crate) fn retain_batch_resources(&mut self, keep: impl Fn(&str) -> bool) {
        self.batch_state.retain(&keep);
        self.gpu.batches.meshes.retain(|_, mesh| mesh.key.layer.source().is_some_and(&keep));
    }
}

impl BatchMeshes {
    /// The draws of a layer, one for each chunk, and its hits if `query` asks for them.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare<'h>(
        &mut self,
        batch: &Batch,
        layer: &Layer,
        ctx: &Ctx,
        view: &ProjectionState,
        clip: [usize; 4],
        shared: &Shared,
        held: impl Fn(RenderTile) -> Option<&'h HeldTile>,
        query: bool,
    ) -> Result<(Vec<TileShapes>, Option<BatchHits>), Error> {
        let unsupported = |what: &str| Err(Error::Unsupported(format!("GPU prototype: untiled features {what}")));
        let warp = batch.warp(view)?;
        let ty = layer.layer_type();
        if !matches!(ty, LayerType::Fill | LayerType::Line) {
            return unsupported("of this layer type");
        }
        let mesh = BatchMesh::update(self.meshes.remove(&layer.index), batch, layer, ctx)?;
        let mesh = self.meshes.entry(layer.index).insert_entry(mesh).into_mut();
        let place = mesh.encoding.placement(warp)?;
        let at = (&place, clip);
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
            shown: mesh.shown.clone(),
            grid: Arc::clone(&batch.grid),
            place: place.screen,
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
