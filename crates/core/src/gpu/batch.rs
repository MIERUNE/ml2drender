//! Prototype: features of a projected CRS that are drawn without cutting them into tiles.
//!
//! Three stages, each with its own reason to change:
//! - [`Batch`]: IDs, attributes and `f64` coordinates of the CRS. Changes with an edit.
//! - [`BatchMesh`]: which features a layer shows. Changes with [`MeshKey`] and the edited features.
//! - [`Placement`]: the camera. Changes with every pan, and touches no vertex.
//!
//! Vertices are whole numbers of a small unit. The shader subtracts a place near the camera from them before it
//! turns them into `f32`, which is exact, so that one origin is enough for features that are far apart.
//!
//! Features are drawn in chunks of consecutive slots, which keeps their order. Each has its own buffers, so that many
//! edits in a few chunks leave the others alone.
mod grid;

pub(crate) use grid::Grid;

use crate::{
    ActiveProjection, Error, HashMap, Renderer,
    expression::{self as ex, GlobalState, analysis::Dependencies as D, style::LayerType},
    mvt::{FeatureId, GeomType},
    query::batch::{BatchHits, Reach},
    render::{
        BucketFeature, Ctx,
        changes::{ChangeLog, Changes, Revision},
        gpu::{HeldTile, Shades, Shared, TileShapes},
    },
    reproject::Warp,
    style::Layer,
    tile::{RenderTile, TileId},
};
use serde::{Deserialize, Deserializer};
use serde_json::Value as J;
use std::{cell::Cell, ops::Range, sync::Arc};

pub(crate) type P = [f64; 2];

#[derive(Clone)]
pub(crate) struct Row {
    pub(crate) feature: BucketFeature,
    /// Lines, or the rings of polygons, in the CRS.
    pub(crate) paths: Vec<Vec<P>>,
    /// The first ring of each polygon.
    pub(crate) polygons: Vec<usize>,
    pub(crate) multi: bool,
    /// Of `paths`: west, south, east, north.
    pub(crate) bounds: [f64; 4],
}

pub(super) const NOWHERE: [f64; 4] = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];

fn union(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

fn path_bounds(paths: &[Vec<P>]) -> [f64; 4] {
    paths.iter().flatten().fold(NOWHERE, |b, p| union(b, [p[0], p[1], p[0], p[1]]))
}

impl Row {
    /// What a removed feature leaves behind, and a place for a new one.
    fn blank() -> Arc<Self> {
        static BLANK: std::sync::OnceLock<Arc<Row>> = std::sync::OnceLock::new();
        Arc::clone(BLANK.get_or_init(|| {
            let feature = ex::Feature::new(ex::Properties::default());
            let feature =
                BucketFeature { spatial: None, feature, id: None, ty: GeomType::Unknown, sort_key: 0., index: 0 };
            Arc::new(Self { feature, paths: Vec::new(), polygons: Vec::new(), multi: false, bounds: NOWHERE })
        }))
    }

    /// The rings of each area. As in a tile, a fill also closes lines, each of which is an area here.
    pub(crate) fn areas(&self) -> impl Iterator<Item = &[Vec<P>]> {
        let lines = if self.polygons.is_empty() { self.paths.len() } else { 0 };
        let ends = self.polygons.iter().skip(1).copied().chain([self.paths.len()]);
        let polygons = self.polygons.iter().zip(ends).map(|(&start, end)| &self.paths[start..end]);
        polygons.chain((0..lines).map(|i| &self.paths[i..=i]))
    }

    fn parse(f: &J) -> Result<Self, Error> {
        let invalid = |what: &str| Error::Style(format!("untiled features: {what}"));
        if f["type"] != "Feature" || (!f["properties"].is_null() && !f["properties"].is_object()) {
            return Err(invalid("expected a GeoJSON feature"));
        }
        let geometry = &f["geometry"];
        let kind = geometry["type"].as_str().ok_or_else(|| invalid("a feature without a geometry"))?;
        let coordinates = geometry["coordinates"].as_array().ok_or_else(|| invalid("no coordinates"))?;
        let path = |v: &J| -> Result<Vec<P>, Error> {
            let points = v.as_array().ok_or_else(|| invalid("a line is not an array"))?;
            let point = |p: &J| Some([p.get(0)?.as_f64()?, p.get(1)?.as_f64()?]);
            points.iter().map(|p| point(p).ok_or_else(|| invalid("a position is not two numbers"))).collect()
        };
        let (mut paths, mut polygons) = (Vec::new(), Vec::new());
        let mut polygon = |rings: &J| -> Result<(), Error> {
            if rings.as_array().is_none_or(Vec::is_empty) {
                return Err(invalid("missing exterior ring"));
            }
            polygons.push(paths.len());
            for ring in rings.as_array().ok_or_else(|| invalid("a polygon is not an array"))? {
                paths.push(path(ring)?);
            }
            Ok(())
        };
        let ty = match kind {
            "Polygon" => polygon(&geometry["coordinates"]).map(|()| GeomType::Polygon)?,
            "MultiPolygon" => {
                coordinates.iter().try_for_each(polygon)?;
                GeomType::Polygon
            }
            "LineString" => {
                paths.push(path(&geometry["coordinates"])?);
                GeomType::LineString
            }
            "MultiLineString" => {
                paths = coordinates.iter().map(path).collect::<Result<_, _>>()?;
                GeomType::LineString
            }
            _ => return Err(Error::Unsupported(format!("untiled features: {kind}"))),
        };
        if paths.is_empty()
            || paths.iter().any(|p| match ty {
                GeomType::Polygon => p.len() < 4 || p.first() != p.last(),
                _ => p.len() < 2,
            })
        {
            return Err(invalid("expected a line or a closed polygon ring"));
        }
        let properties = match ex::Value::from_json(&f["properties"]) {
            ex::Value::Object(o) => ex::Properties::Object(o),
            _ => ex::Properties::default(),
        };
        let id = Some(feature_id(&f["id"])?);
        let mut feature = ex::Feature::new(properties);
        feature.id = id.as_ref().map(FeatureId::to_value);
        feature.geometry_type =
            Some(if ty == GeomType::Polygon { ex::GeometryType::Polygon } else { ex::GeometryType::LineString });
        let bounds = path_bounds(&paths);
        let feature = BucketFeature { spatial: None, feature, id, ty, sort_key: 0., index: 0 };
        Ok(Self { feature, paths, polygons, multi: kind.starts_with("Multi"), bounds })
    }
}

/// A list whose copies share all but the edited parts.
#[derive(Clone)]
pub(crate) struct Parts<T>(Vec<Arc<Vec<T>>>);

const PART: usize = 256;

impl<T: Clone> Parts<T> {
    fn new(items: Vec<T>) -> Self {
        let mut parts = Self(Vec::new());
        parts.extend(items);
        parts
    }

    fn extend(&mut self, items: impl IntoIterator<Item = T>) {
        for item in items {
            match self.0.last_mut().filter(|last| last.len() < PART) {
                Some(last) => Arc::make_mut(last).push(item),
                None => self.0.push(Arc::new(vec![item])),
            }
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.0.last().map_or(0, |last| (self.0.len() - 1) * PART + last.len())
    }

    pub(crate) fn get(&self, i: usize) -> &T {
        &self.0[i / PART][i % PART]
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> + Clone {
        self.0.iter().flat_map(|part| part.iter())
    }

    fn edit(&mut self, i: usize) -> &mut T {
        &mut Arc::make_mut(&mut self.0[i / PART])[i % PART]
    }
}

pub(crate) type Rows = Parts<Arc<Row>>;

/// How many slots share their buffers. Small in tests, so that they have several.
pub(super) const CHUNK: usize = if cfg!(test) { 32 } else { 4096 };

/// What stands for a chunk where others have a tile.
pub(crate) fn chunk_tile(chunk: usize) -> RenderTile {
    RenderTile { overscaled_z: u8::MAX, wrap: chunk as i32, canonical: TileId { z: 0, x: 0, y: 0 } }
}

pub(crate) fn place_in_chunk(slot: usize) -> (usize, usize) {
    (slot / CHUNK, slot % CHUNK)
}

fn slots_of(chunk: usize, len: usize) -> Range<usize> {
    chunk * CHUNK..((chunk + 1) * CHUNK).min(len)
}

/// Vertices are less than this many units from the origin, so that the difference of two fits into an `i32`.
const FARTHEST: f64 = (1_u32 << 30) as f64;

/// The features of a source, in drawing order.
pub(crate) struct Batch {
    projjson: String,
    revision: u32,
    /// Each feature keeps its slot, so that an edit of one leaves the vertices of the others. Removed
    /// features and room for new ones are blank rows.
    rows: Rows,
    /// By `FeatureId::state_key`.
    slots: HashMap<String, usize>,
    /// The first slot that was never used.
    next: usize,
    /// Vertices count from here, in steps of `unit`.
    origin: P,
    /// A power of two in units of the CRS.
    unit: f64,
    /// For each chunk, by slot within it. A new log means another origin.
    logs: Vec<ChangeLog<usize>>,
    grid: Arc<Grid>,
}

impl Batch {
    fn vertex(&self, (id, path, vertex): (&str, usize, usize)) -> Result<(usize, P), Error> {
        let invalid = || Error::Style(format!("unknown batch vertex {id}/{path}/{vertex}"));
        let &slot = self.slots.get(id).ok_or_else(invalid)?;
        let row = self.rows.get(slot);
        let line = row.paths.get(path).ok_or_else(invalid)?;
        // A polygon's repeated endpoint is addressed by its first vertex only.
        if vertex >= line.len() - usize::from(row.feature.ty == GeomType::Polygon) {
            return Err(invalid());
        }
        Ok((slot, line[vertex]))
    }

    fn new(projjson: &str, rows: Vec<Arc<Row>>) -> Self {
        let mut batch = Self {
            projjson: projjson.to_owned(),
            revision: 0,
            rows: Rows::new(Vec::new()),
            slots: HashMap::default(),
            next: 0,
            origin: [0.; 2],
            unit: 1.,
            logs: Vec::new(),
            grid: Arc::new(Grid::new(std::iter::empty())),
        };
        batch.arrange(rows);
        batch
    }

    /// Give every feature a new slot, with room for more.
    fn arrange(&mut self, rows: Vec<Arc<Row>>) {
        self.next = rows.len();
        self.slots = rows.iter().enumerate().filter_map(|(i, r)| Some((key(r)?, i))).collect();
        self.rows = Rows::new(rows);
        self.rows.extend(std::iter::repeat_n(Row::blank(), 64));
        self.recenter();
    }

    /// Room for more at the end. Only the last chunk needs new buffers.
    fn grow(&mut self) {
        let len = self.rows.len();
        let more = (len % CHUNK).max(64).min(CHUNK - len % CHUNK);
        self.rows.extend(std::iter::repeat_n(Row::blank(), more));
        self.logs.resize_with(self.rows.len().div_ceil(CHUNK), ChangeLog::default);
    }

    fn recenter(&mut self) {
        let b = self.rows.iter().fold(NOWHERE, |b, row| union(b, row.bounds));
        if b[0] <= b[2] {
            self.origin = [f64::midpoint(b[0], b[2]), f64::midpoint(b[1], b[3])];
            // Edits can go twice as far. Coordinates have no more than 16 digits anyway.
            let least = self.origin[0].abs().max(self.origin[1].abs()).max(1e-3) * 1e-7;
            let reach = ((b[2] - b[0]).max(b[3] - b[1]) / 2.).max(least);
            self.unit = (2. * reach / FARTHEST).log2().ceil().exp2();
        }
        self.logs = std::iter::repeat_with(ChangeLog::default).take(self.rows.len().div_ceil(CHUNK)).collect();
        self.index();
    }

    fn index(&mut self) {
        self.grid = Arc::new(Grid::new(self.rows.iter().map(|row| row.bounds)));
    }

    fn set(&mut self, slot: usize, row: Arc<Row>) {
        let old = self.rows.edit(slot);
        let grid = Arc::make_mut(&mut self.grid);
        grid.remove(slot, old.bounds);
        grid.insert(slot, row.bounds);
        *old = row;
    }

    fn edit(&mut self, upsert: Vec<Arc<Row>>, remove: &[String]) {
        let mut changed = Vec::new();
        for id in remove {
            if let Some(slot) = self.slots.remove(id) {
                self.set(slot, Row::blank());
                changed.push(slot);
            }
        }
        let mut far = false;
        for row in upsert {
            let id = key(&row).expect("checked before");
            let b = row.bounds;
            let [x, y] = self.origin;
            far |= (x - b[0]).max(b[2] - x).max(y - b[1]).max(b[3] - y) >= FARTHEST * self.unit;
            let slot = if let Some(&slot) = self.slots.get(&id) {
                slot
            } else {
                if self.next == self.rows.len() {
                    self.grow();
                }
                self.next += 1;
                self.slots.insert(id, self.next - 1);
                self.next - 1
            };
            self.set(slot, row);
            changed.push(slot);
        }
        changed.sort_unstable();
        changed.dedup();
        for slots in changed.chunk_by(|a, b| a / CHUNK == b / CHUNK) {
            self.logs[slots[0] / CHUNK].record(&slots.iter().map(|slot| slot % CHUNK).collect::<Vec<_>>());
        }
        if self.next > CHUNK && self.slots.len() < self.next / 4 && self.slots.len() + 64 < self.next {
            // Mostly removed features.
            let live = self.rows.iter().filter(|r| r.feature.ty != GeomType::Unknown).cloned().collect();
            self.arrange(live);
        } else if far {
            self.recenter();
        } else if self.slots.len() > 4 * self.grid.made_for.max(64) {
            self.index();
        }
    }
}

fn key(row: &Row) -> Option<String> {
    row.feature.id.as_ref().map(|id| id.state_key().into_owned())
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
        let shows = |slot: usize| {
            let row = batch.rows.get(slot);
            let accepts =
                |f: &Arc<ex::Expression>| f.evaluate(&env.context().with_feature(&row.feature.feature)).is_truthy();
            row.feature.ty != GeomType::Unknown && layer.filter().is_none_or(accepts)
        };
        let len = batch.rows.len();
        let built = old.as_ref().map_or(0, |old| old.built.get());
        let Some(mut mesh) = old.filter(|old| old.key.same(&key)) else {
            return Ok(Self {
                key,
                seen: batch.logs.iter().map(ChangeLog::now).collect(),
                rows: batch.rows.clone(),
                origin: batch.origin,
                unit: batch.unit,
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
            shown.0.truncate(len.div_ceil(PART));
            if !len.is_multiple_of(PART) {
                Arc::make_mut(shown.0.last_mut().unwrap()).truncate(len % PART);
            }
        } else {
            shown.extend(std::iter::repeat_n(false, len - shown.len()));
        }
        mesh.logs.resize_with(batch.logs.len(), ChangeLog::default);
        mesh.reach.resize(batch.logs.len(), Reach::Same(0.));
        for (i, log) in batch.logs.iter().enumerate() {
            match mesh.seen.get(i).map_or(Changes::Rebuilt, |&seen| log.since(seen)) {
                Changes::Unchanged => {}
                Changes::Updated(slots) => {
                    slots.iter().map(|slot| i * CHUNK + slot).for_each(|slot| *shown.edit(slot) = shows(slot));
                    mesh.logs[i].record(&slots);
                }
                Changes::Rebuilt => {
                    slots_of(i, len).for_each(|slot| *shown.edit(slot) = shows(slot));
                    mesh.logs[i] = ChangeLog::default();
                }
            }
        }
        mesh.seen = batch.logs.iter().map(ChangeLog::now).collect();
        mesh.rows.clone_from(&batch.rows);
        (mesh.origin, mesh.unit) = (batch.origin, batch.unit);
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

/// From the CRS, relative to a place near the camera and with the y axis pointing down, to output pixels.
#[derive(Clone, Copy)]
pub(crate) struct Placement {
    pub(crate) turn: [f64; 2],
    pub(crate) to_screen: [f64; 4],
    /// That place.
    pub(crate) origin: P,
    /// The same in units of a vertex.
    pub(crate) anchor: [i32; 2],
    pub(crate) unit: f64,
}

impl Placement {
    fn new(warp: &Warp, [x, y]: P, unit: f64) -> Result<Self, Error> {
        let b = warp.pixels_to_crs();
        // The pixels of one unit to the east and one to the south.
        let det = b[1][0] * b[2][1] - b[2][0] * b[1][1];
        let east = [b[2][1] / det, -b[1][1] / det];
        let south = [b[2][0] / det, -b[1][0] / det];
        let scale = [east[0].hypot(east[1]), south[0].hypot(south[1])];
        let north_up = east[1] == 0. && east[0] > 0.;
        if !north_up && (scale[0] / scale[1] - 1.).abs() > 1e-9 {
            return Err(Error::Unsupported("GPU prototype: untiled features in a turned and stretched view".into()));
        }
        let middle = warp.middle();
        let middle = [middle[0] - x, y - middle[1]];
        let anchor = middle.map(|v| (v / unit).round().clamp(-FARTHEST, FARTHEST));
        let origin = [x + anchor[0] * unit, y - anchor[1] * unit];
        let at = warp.crs_to_screen(origin);
        let turn = if north_up { [1., 0.] } else { east.map(|v| v / scale[0]) };
        Ok(Self { turn, to_screen: [scale[0], scale[1], at[0], at[1]], origin, anchor: anchor.map(|v| v as i32), unit })
    }

    /// Output pixels of a point relative to `origin`.
    pub(crate) fn place(&self, [x, y]: P) -> P {
        let ([c, s], [sx, sy, ox, oy]) = (self.turn, self.to_screen);
        [(x * c - y * s) * sx + ox, (x * s + y * c) * sy + oy]
    }

    /// And back.
    pub(crate) fn locate(&self, [u, v]: P) -> P {
        let ([c, s], [sx, sy, ox, oy]) = (self.turn, self.to_screen);
        let [x, y] = [(u - ox) / sx, (v - oy) / sy];
        [x * c + y * s, -x * s + y * c]
    }
}

#[derive(Default)]
pub(crate) struct Batches {
    /// A multi-part snapshot stays invisible until its final validation.
    importing: Option<Import>,
    /// Shared by replacements and edits, so an old patch cannot target a new batch.
    serial: u32,
    /// By source.
    data: HashMap<String, Batch>,
    /// By `Layer::index`.
    meshes: HashMap<usize, BatchMesh>,
}

impl Batches {
    #[cfg(test)]
    pub(super) fn revision(&self, source: &str) -> u32 {
        self.data[source].revision
    }

    pub(super) fn has(&self, source: &str) -> bool {
        self.data.contains_key(source)
    }

    /// The draws of a layer, one for each chunk, and its hits if `query` asks for them.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare<'h>(
        &mut self,
        source: &str,
        layer: &Layer,
        ctx: &Ctx,
        view: Option<&ActiveProjection>,
        clip: [usize; 4],
        shared: &Shared,
        held: impl Fn(RenderTile) -> Option<&'h HeldTile>,
        query: bool,
    ) -> Result<(Vec<TileShapes>, Option<BatchHits>), Error> {
        let unsupported = |what: &str| Err(Error::Unsupported(format!("GPU prototype: untiled features {what}")));
        let batch = &self.data[source];
        let Some(ActiveProjection::Projected(view, warp)) = view else { return unsupported("outside of their CRS") };
        if view.projjson != batch.projjson {
            return unsupported("outside of their CRS");
        }
        let place = Placement::new(warp, batch.origin, batch.unit)?;
        let ty = layer.layer_type();
        if !matches!(ty, LayerType::Fill | LayerType::Line) {
            return unsupported("of this layer type");
        }
        let mesh = BatchMesh::update(self.meshes.remove(&layer.index), batch, layer, ctx)?;
        let mesh = self.meshes.entry(layer.index).insert_entry(mesh).into_mut();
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
            place,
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
        self.install_batch(source, projjson, parse(features)?)
    }

    fn install_batch(&mut self, source: &str, projjson: &str, rows: Vec<Arc<Row>>) -> Result<u32, Error> {
        if !matches!(self.sources.get(source).map(|s| &s.storage), Some(crate::source::SourceStorage::GeoJson { .. })) {
            return Err(Error::Style(format!("expected a GeoJSON source for untiled features: {source}")));
        }
        ml2d_projection::Projection::parse(projjson).map_err(|_| Error::Style("invalid batch CRS".into()))?;
        let batches = &mut self.gpu.batches;
        let mut batch = Batch::new(projjson, rows);
        // The slot map already indexes every ID. Avoid a second full set of keys.
        if batch.slots.len() != batch.next {
            return Err(Error::Style("duplicate batch feature ID".into()));
        }
        batch.revision = batches.advance()?;
        let revision = batch.revision;
        batches.importing = None;
        batches.data.insert(source.to_owned(), batch);
        Ok(revision)
    }

    /// Replace existing IDs in place, append new ones and remove IDs. All
    /// validation precedes mutation. A stale revision requires a fresh snapshot.
    pub fn edit_gpu_batch(&mut self, source: &str, base: u32, upsert: &J, remove: &J) -> Result<u32, Error> {
        self.patch_batch(source, base, parse(upsert)?, remove)
    }

    /// Read one original position in the projected CRS. Addresses are the source's
    /// feature state key, flattened path number and vertex number, all before tiling.
    pub fn gpu_batch_vertex(&self, source: &str, base: u32, address: (&str, usize, usize)) -> Result<[f64; 2], Error> {
        Ok(self.gpu.batches.checked(source, base)?.vertex(address)?.1)
    }

    /// Replace several positions with one CRS coordinate in a single revision.
    /// The caller explicitly selects the vertices. A ring's closing copy follows
    /// vertex zero. No feature JSON, property updates or full batch scan.
    pub fn set_gpu_batch_vertices<'a>(
        &mut self,
        source: &str,
        base: u32,
        vertices: impl IntoIterator<Item = (&'a str, usize, usize)>,
        xy: [f64; 2],
    ) -> Result<u32, Error> {
        let batch = self.gpu.batches.checked(source, base)?;
        if !xy.into_iter().all(f64::is_finite) {
            return Err(Error::Style("non-finite batch coordinate".into()));
        }
        // Stage at most one row per affected feature. Failure leaves the live
        // batch intact and any hit index still on screen keeps its original rows.
        let mut changed = HashMap::<usize, Row>::default();
        for (id, path, vertex) in vertices {
            let (slot, old) = batch.vertex((id, path, vertex))?;
            if old == xy {
                continue;
            }
            let row = changed.entry(slot).or_insert_with(|| (**batch.rows.get(slot)).clone());
            let line = &mut row.paths[path];
            line[vertex] = xy;
            if vertex == 0 && row.feature.ty == GeomType::Polygon {
                *line.last_mut().unwrap() = xy;
            }
        }
        if changed.is_empty() {
            return Ok(base);
        }
        let rows = changed
            .into_values()
            .map(|mut row| {
                row.bounds = path_bounds(&row.paths);
                Arc::new(row)
            })
            .collect();
        self.apply_batch_patch(source, rows, &[])
    }

    fn patch_batch(&mut self, source: &str, base: u32, rows: Vec<Arc<Row>>, remove: &J) -> Result<u32, Error> {
        let batches = &mut self.gpu.batches;
        batches.checked(source, base)?;
        let mut ids: crate::hash::HashSet<_> = rows.iter().filter_map(|r| key(r)).collect();
        if ids.len() != rows.len() {
            return Err(Error::Style("duplicate batch feature ID".into()));
        }
        let mut removed = Vec::new();
        for value in remove.as_array().ok_or_else(|| Error::Style("expected an array of IDs".into()))? {
            let id = feature_id(value)?.state_key().into_owned();
            if !ids.insert(id.clone()) {
                return Err(Error::Style(format!("duplicate batch edit for ID {id}")));
            }
            removed.push(id);
        }
        self.apply_batch_patch(source, rows, &removed)
    }

    fn apply_batch_patch(&mut self, source: &str, rows: Vec<Arc<Row>>, removed: &[String]) -> Result<u32, Error> {
        let batches = &mut self.gpu.batches;
        let revision = batches.advance()?;
        batches.importing = None;
        let batch = batches.data.get_mut(source).unwrap();
        batch.edit(rows, removed);
        batch.revision = revision;
        Ok(revision)
    }

    /// Read a snapshot or a revision-checked patch. A host can also send
    /// begin, append*, commit for one source. Intermediate revisions are zero.
    /// Dropping a renderer or interrupting the sequence discards staged rows.
    #[doc(hidden)]
    pub fn gpu_batch_json(&mut self, json: &[u8]) -> Result<u32, Error> {
        // Take before decoding so even a malformed part aborts the import.
        let pending = self.gpu.batches.importing.take();
        let Request { source, crs, features, base, upsert, remove, part } =
            serde_json::from_slice(json).map_err(|e| Error::Style(e.to_string()))?;
        if let Some(part) = part {
            let invalid = || Error::Style("invalid batch import sequence".into());
            if base.is_some() || upsert.is_some() || remove.is_some() {
                return Err(invalid());
            }
            match (part, pending, crs, features) {
                (Part::Begin, None, Some(crs), None) => {
                    self.gpu.batches.importing = Some(Import { source, crs, rows: Vec::new() });
                }
                (Part::Append, Some(mut import), None, Some(rows)) if import.source == source => {
                    import.rows.extend(rows);
                    self.gpu.batches.importing = Some(import);
                }
                (Part::Commit, Some(import), None, None) if import.source == source => {
                    return self.install_batch(&source, &import.crs, import.rows);
                }
                (Part::Abort, _, None, None) => {}
                _ => return Err(invalid()),
            }
            return Ok(0);
        }
        match (crs, features, base) {
            (Some(crs), Some(rows), None) if upsert.is_none() && remove.is_none() => {
                self.install_batch(&source, &crs, rows)
            }
            (None, None, Some(base)) if upsert.is_some() || remove.is_some() => {
                let remove = remove.unwrap_or_else(|| J::Array(Vec::new()));
                self.patch_batch(&source, base, upsert.unwrap_or_default(), &remove)
            }
            _ => Err(Error::Style("expected a batch snapshot or a revisioned edit".into())),
        }
    }

    /// Show the tiles of `source` again.
    pub fn remove_gpu_batch(&mut self, source: &str) {
        self.retain_gpu_batches(|id| id != source);
    }

    // An ID can be reused by a new source. Its predecessor's geometry and
    // pending patches must not reappear when that happens.
    pub(crate) fn retain_gpu_batches(&mut self, keep: impl Fn(&str) -> bool) {
        let batches = &mut self.gpu.batches;
        if batches.importing.as_ref().is_some_and(|import| !keep(&import.source)) {
            batches.importing = None;
        }
        batches.data.retain(|id, _| keep(id));
        batches.meshes.retain(|_, mesh| mesh.key.layer.source().is_some_and(&keep));
    }
}

impl Batches {
    fn checked(&self, source: &str, base: u32) -> Result<&Batch, Error> {
        let batch = self.data.get(source).ok_or_else(|| Error::Style(format!("no untiled features in {source}")))?;
        if batch.revision != base {
            return Err(Error::Style(format!("stale batch revision for {source}")));
        }
        Ok(batch)
    }

    fn advance(&mut self) -> Result<u32, Error> {
        self.serial = self.serial.checked_add(1).ok_or_else(|| Error::Style("batch revision exhausted".into()))?;
        Ok(self.serial)
    }
}

fn feature_id(id: &J) -> Result<FeatureId, Error> {
    if id.is_string() || id.as_f64().is_some_and(|n| n.fract() == 0. && n.abs() <= 9_007_199_254_740_991.) {
        Ok(FeatureId::from(ex::Value::from_json(id)))
    } else {
        Err(Error::Style("untiled features require string or safe integer IDs".into()))
    }
}

fn parse(features: &J) -> Result<Vec<Arc<Row>>, Error> {
    let features = features.as_array().ok_or_else(|| Error::Style("expected an array of features".into()))?;
    features.iter().map(|feature| Row::parse(feature).map(Arc::new)).collect()
}

struct Import {
    source: String,
    crs: String,
    rows: Vec<Arc<Row>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Part {
    Begin,
    Append,
    Commit,
    Abort,
}

// Deserialize each feature straight into its final row. Only one temporary
// GeoJSON tree is live, even when the array comes before the CRS or source.
// No renderer state changes until the entire request has been validated.
#[derive(Deserialize)]
struct Request {
    source: String,
    #[serde(default, deserialize_with = "present")]
    part: Option<Part>,
    #[serde(default, deserialize_with = "present")]
    crs: Option<String>,
    #[serde(default, deserialize_with = "read_rows")]
    features: Option<Vec<Arc<Row>>>,
    #[serde(default, deserialize_with = "present")]
    base: Option<u32>,
    #[serde(default, deserialize_with = "read_rows")]
    upsert: Option<Vec<Arc<Row>>>,
    #[serde(default, deserialize_with = "present")]
    remove: Option<J>,
}

// An explicit null must not silently turn an invalid patch into a snapshot.
fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

fn read_rows<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<Arc<Row>>>, D::Error> {
    struct Features;

    impl<'de> serde::de::Visitor<'de> for Features {
        type Value = Vec<Arc<Row>>;

        fn expecting(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            fmt.write_str("an array of features")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut rows = Vec::new();
            while let Some(feature) = seq.next_element::<J>()? {
                rows.push(Arc::new(Row::parse(&feature).map_err(serde::de::Error::custom)?));
            }
            Ok(rows)
        }
    }

    d.deserialize_seq(Features).map(Some)
}
