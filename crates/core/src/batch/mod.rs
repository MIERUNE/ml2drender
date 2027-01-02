//! Features in a projected CRS stored without cutting them into tiles.
//!
//! This module owns the backend-neutral source data, revisioned edits, coordinate accessors,
//! CRS-to-screen placement and lazy spatial grid. Backends (CPU, WebGPU) consume [`Batch`]
//! independently without coupling storage to GPU vertex encoding or tile masks.
mod grid;

pub(crate) use grid::Grid;

use crate::{
    Error, HashMap, Renderer, expression as ex,
    mvt::{FeatureId, GeomType},
    render::{BucketFeature, changes::ChangeLog},
    reproject::Warp,
    source::{SourceKind, SourceStorage},
};
use serde_core::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::Value as J;
use std::{cell::OnceCell, fmt, ops::Range, sync::Arc};

pub(crate) type P = [f64; 2];

pub(crate) const NOWHERE: [f64; 4] = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];

pub(crate) fn union(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

/// Canonicalize a PROJJSON string by ignoring whitespace and object key order while preserving
/// every other field conservatively so distinct datums or BoundCRS definitions never alias.
pub(crate) fn canonical_projjson(raw: &str) -> Result<String, Error> {
    let value: J = serde_json::from_str(raw).map_err(|_| Error::Style("invalid batch CRS".into()))?;
    let mut out = String::with_capacity(raw.len());
    write_canonical_json(&value, &mut out);
    Ok(out)
}

fn write_canonical_json(value: &J, out: &mut String) {
    match value {
        J::Object(map) => {
            out.push('{');
            let mut entries: Vec<(&str, &J)> = map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            entries.sort_unstable_by_key(|&(k, _)| k);
            for (i, (k, v)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).expect("string serialization"));
                out.push(':');
                write_canonical_json(v, out);
            }
            out.push('}');
        }
        J::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out);
            }
            out.push(']');
        }
        _ => out.push_str(&serde_json::to_string(value).expect("scalar serialization")),
    }
}

pub(crate) struct Row {
    feature: BucketFeature,
    /// Lines, or the rings of polygons, in the CRS.
    paths: Vec<Vec<P>>,
    /// The first ring of each polygon.
    polygons: Vec<usize>,
    multi: bool,
    /// Of `paths`: west, south, east, north.
    bounds: [f64; 4],
}

impl Row {
    /// What a removed feature leaves behind, and a place for a new one.
    pub(crate) fn blank() -> Arc<Self> {
        static BLANK: std::sync::OnceLock<Arc<Row>> = std::sync::OnceLock::new();
        Arc::clone(BLANK.get_or_init(|| {
            let feature = ex::Feature::new(ex::Properties::default());
            let feature =
                BucketFeature { spatial: None, feature, id: None, ty: GeomType::Unknown, sort_key: 0., index: 0 };
            Arc::new(Self { feature, paths: Vec::new(), polygons: Vec::new(), multi: false, bounds: NOWHERE })
        }))
    }

    #[inline]
    pub(crate) fn feature(&self) -> &BucketFeature {
        &self.feature
    }

    #[inline]
    pub(crate) fn geom_type(&self) -> GeomType {
        self.feature.ty
    }

    #[inline]
    pub(crate) fn is_live(&self) -> bool {
        self.feature.ty != GeomType::Unknown
    }

    #[inline]
    pub(crate) fn is_multi(&self) -> bool {
        self.multi
    }

    #[inline]
    pub(crate) fn bounds(&self) -> [f64; 4] {
        self.bounds
    }

    #[inline]
    pub(crate) fn id_key(&self) -> Option<String> {
        self.feature.id.as_ref().map(|id| id.state_key().into_owned())
    }

    #[inline]
    #[cfg_attr(not(feature = "gpu-prototype"), allow(dead_code))]
    pub(crate) fn point_count(&self) -> usize {
        self.paths.iter().map(Vec::len).sum()
    }

    #[inline]
    pub(crate) fn paths(&self) -> impl Iterator<Item = &[P]> + Clone {
        self.paths.iter().map(Vec::as_slice)
    }

    #[inline]
    pub(crate) fn paths_slice(&self) -> &[Vec<P>] {
        &self.paths
    }

    /// The rings of each area. As in a tile, a fill also closes lines, each of which is an area here.
    #[inline]
    pub(crate) fn areas(&self) -> impl Iterator<Item = &[Vec<P>]> {
        let lines = if self.polygons.is_empty() { self.paths.len() } else { 0 };
        let ends = self.polygons.iter().skip(1).copied().chain([self.paths.len()]);
        let polygons = self.polygons.iter().zip(ends).map(|(&start, end)| &self.paths[start..end]);
        polygons.chain((0..lines).map(|i| &self.paths[i..=i]))
    }

    pub(crate) fn parse(f: &J) -> Result<Self, Error> {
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
        let bounds = paths.iter().flatten().fold(NOWHERE, |b, p| union(b, [p[0], p[1], p[0], p[1]]));
        let feature = BucketFeature { spatial: None, feature, id, ty, sort_key: 0., index: 0 };
        Ok(Self { feature, paths, polygons, multi: kind.starts_with("Multi"), bounds })
    }
}

/// A list whose copies share all but the edited parts.
#[derive(Clone)]
pub(crate) struct Parts<T>(Vec<Arc<Vec<T>>>);

pub(crate) const PART: usize = 256;

impl<T: Clone> Parts<T> {
    pub(crate) fn new(items: Vec<T>) -> Self {
        let mut parts = Self(Vec::new());
        parts.extend(items);
        parts
    }

    pub(crate) fn extend(&mut self, items: impl IntoIterator<Item = T>) {
        for item in items {
            match self.0.last_mut().filter(|last| last.len() < PART) {
                Some(last) => Arc::make_mut(last).push(item),
                None => self.0.push(Arc::new(vec![item])),
            }
        }
    }

    #[cfg_attr(not(feature = "gpu-prototype"), allow(dead_code))]
    pub(crate) fn truncate(&mut self, len: usize) {
        self.0.truncate(len.div_ceil(PART));
        if !len.is_multiple_of(PART) {
            Arc::make_mut(self.0.last_mut().unwrap()).truncate(len % PART);
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.0.last().map_or(0, |last| (self.0.len() - 1) * PART + last.len())
    }

    #[inline]
    pub(crate) fn get(&self, i: usize) -> &T {
        &self.0[i / PART][i % PART]
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> + Clone {
        self.0.iter().flat_map(|part| part.iter())
    }

    pub(crate) fn edit(&mut self, i: usize) -> &mut T {
        &mut Arc::make_mut(&mut self.0[i / PART])[i % PART]
    }
}

pub(crate) type Rows = Parts<Arc<Row>>;

/// How many slots share their change log. Small in tests, so that they have several.
pub(crate) const CHUNK: usize = if cfg!(test) { 32 } else { 4096 };

pub(crate) fn place_in_chunk(slot: usize) -> (usize, usize) {
    (slot / CHUNK, slot % CHUNK)
}

#[cfg_attr(not(feature = "gpu-prototype"), allow(dead_code))]
pub(crate) fn slots_of(chunk: usize, len: usize) -> Range<usize> {
    chunk * CHUNK..((chunk + 1) * CHUNK).min(len)
}

/// The features of a source in a projected CRS, in drawing order.
///
/// The spatial [`Grid`] is built lazily on first query so one-shot renders without queries
/// never pay its allocation or build cost.
pub(crate) struct Batch {
    canonical_crs: String,
    revision: u32,
    /// Each feature keeps its slot, so that an edit of one leaves the others in place. Removed
    /// features and room for new ones are blank rows.
    rows: Rows,
    /// By `FeatureId::state_key`.
    slots: HashMap<String, usize>,
    /// The first slot that was never used.
    next: usize,
    /// For each chunk, by slot within it. A new log means the batch was compacted/rearranged.
    logs: Vec<ChangeLog<usize>>,
    grid: OnceCell<Arc<Grid>>,
}

impl Batch {
    fn new(canonical_crs: String, rows: Vec<Arc<Row>>) -> Self {
        let mut batch = Self {
            canonical_crs,
            revision: 0,
            rows: Rows::new(Vec::new()),
            slots: HashMap::default(),
            next: 0,
            logs: Vec::new(),
            grid: OnceCell::new(),
        };
        batch.arrange(rows);
        batch
    }

    #[inline]
    pub(crate) fn canonical_crs(&self) -> &str {
        &self.canonical_crs
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn revision(&self) -> u32 {
        self.revision
    }

    #[inline]
    pub(crate) fn rows(&self) -> &Rows {
        &self.rows
    }

    #[inline]
    pub(crate) fn logs(&self) -> &[ChangeLog<usize>] {
        &self.logs
    }

    /// Return the spatial grid only if it was already built by an earlier query.
    #[inline]
    pub(crate) fn grid_if_built(&self) -> Option<&Arc<Grid>> {
        self.grid.get()
    }

    /// Build the spatial grid on first query and reuse it across subsequent queries and edits.
    pub(crate) fn grid(&self) -> &Arc<Grid> {
        self.grid.get_or_init(|| Arc::new(Grid::new(self.rows.iter().map(|row| row.bounds()))))
    }

    #[cfg(test)]
    pub(crate) fn is_grid_built(&self) -> bool {
        self.grid.get().is_some()
    }

    /// Give every feature a new slot, with room for more.
    fn arrange(&mut self, rows: Vec<Arc<Row>>) {
        self.next = rows.len();
        self.slots = rows.iter().enumerate().filter_map(|(i, r)| Some((r.id_key()?, i))).collect();
        self.rows = Rows::new(rows);
        self.rows.extend(std::iter::repeat_n(Row::blank(), 64));
        self.logs = std::iter::repeat_with(ChangeLog::default).take(self.rows.len().div_ceil(CHUNK)).collect();
        self.grid.take();
    }

    /// Room for more at the end. Only the last chunk needs new buffers.
    fn grow(&mut self) {
        let len = self.rows.len();
        let more = (len % CHUNK).max(64).min(CHUNK - len % CHUNK);
        self.rows.extend(std::iter::repeat_n(Row::blank(), more));
        self.logs.resize_with(self.rows.len().div_ceil(CHUNK), ChangeLog::default);
    }

    fn set(&mut self, slot: usize, row: Arc<Row>) {
        let old = self.rows.edit(slot);
        let old_bounds = old.bounds();
        let new_bounds = row.bounds();
        *old = row;
        if let Some(grid) = self.grid.get_mut() {
            let grid = Arc::make_mut(grid);
            grid.remove(slot, old_bounds);
            grid.insert(slot, new_bounds);
        }
    }

    fn edit(&mut self, upsert: Vec<Arc<Row>>, remove: &[String]) {
        let mut changed = Vec::new();
        for id in remove {
            if let Some(slot) = self.slots.remove(id) {
                self.set(slot, Row::blank());
                changed.push(slot);
            }
        }
        for row in upsert {
            let id = row.id_key().expect("checked before");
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
            let live = self.rows.iter().filter(|r| r.is_live()).cloned().collect();
            self.arrange(live);
        } else if self.grid.get().is_some_and(|grid| self.slots.len() > 4 * grid.made_for.max(64)) {
            self.grid.take();
        }
    }
}

/// From the CRS, relative to `origin` with the y axis pointing down, to output pixels.
#[derive(Clone, Copy)]
pub(crate) struct Placement {
    pub(crate) turn: [f64; 2],
    pub(crate) to_screen: [f64; 4],
    pub(crate) origin: P,
}

impl Placement {
    pub(crate) fn new(warp: &Warp, origin: P) -> Result<Self, Error> {
        let b = warp.pixels_to_crs();
        // The pixels of one unit to the east and one to the south.
        let det = b[1][0] * b[2][1] - b[2][0] * b[1][1];
        let east = [b[2][1] / det, -b[1][1] / det];
        let south = [b[2][0] / det, -b[1][0] / det];
        let scale = [east[0].hypot(east[1]), south[0].hypot(south[1])];
        let north_up = east[1] == 0. && east[0] > 0.;
        if !north_up && (scale[0] / scale[1] - 1.).abs() > 1e-9 {
            return Err(Error::Unsupported("untiled features in a turned and stretched view".into()));
        }
        let at = warp.crs_to_screen(origin);
        let turn = if north_up { [1., 0.] } else { east.map(|v| v / scale[0]) };
        Ok(Self { turn, to_screen: [scale[0], scale[1], at[0], at[1]], origin })
    }

    /// Output pixels of a point relative to `origin` (with y pointing down).
    #[inline]
    pub(crate) fn place(&self, [x, y]: P) -> P {
        let ([c, s], [sx, sy, ox, oy]) = (self.turn, self.to_screen);
        [(x * c - y * s) * sx + ox, (x * s + y * c) * sy + oy]
    }

    /// Output pixels of a CRS point `(east, north)`.
    #[inline]
    pub(crate) fn place_crs(&self, p: P) -> P {
        self.place([p[0] - self.origin[0], self.origin[1] - p[1]])
    }

    /// Inverse of [`Self::place`].
    #[inline]
    pub(crate) fn locate(&self, [u, v]: P) -> P {
        let ([c, s], [sx, sy, ox, oy]) = (self.turn, self.to_screen);
        let [x, y] = [(u - ox) / sx, (v - oy) / sy];
        [x * c + y * s, -x * s + y * c]
    }
}

/// Renderer-owned revision counter and staged multi-part import state.
///
/// Keeping these outside individual [`Source`] entries ensures that removing and re-adding a source
/// never resets revisions back to zero and incomplete multi-part imports never become visible.
#[derive(Default)]
pub(crate) struct BatchState {
    importing: Option<Import>,
    serial: u32,
}

impl BatchState {
    fn advance(&mut self) -> Result<u32, Error> {
        self.serial = self.serial.checked_add(1).ok_or_else(|| Error::Style("batch revision exhausted".into()))?;
        Ok(self.serial)
    }

    pub(crate) fn retain_import(&mut self, keep: impl Fn(&str) -> bool) {
        if self.importing.as_ref().is_some_and(|import| !keep(&import.source)) {
            self.importing = None;
        }
    }
}

struct Import {
    source: String,
    crs: String,
    rows: Vec<Arc<Row>>,
}

impl Renderer {
    /// Attach projected features to a GeoJSON source for direct CPU and WebGPU rendering.
    /// Each feature has a unique string or safe integer ID. Coordinates use the
    /// projected view's CRS (east, north). Returns the revision for the next edit.
    pub fn set_batch(&mut self, source: &str, projjson: &str, features: &J) -> Result<u32, Error> {
        self.install_batch(source, projjson, parse_rows(features)?)
    }

    /// Replace existing IDs in place, append new ones and remove IDs. All
    /// validation precedes mutation. A stale revision requires a fresh snapshot.
    pub fn edit_batch(&mut self, source: &str, base: u32, upsert: &J, remove: &J) -> Result<u32, Error> {
        self.patch_batch(source, base, parse_rows(upsert)?, remove)
    }

    /// Read a snapshot or a revision-checked patch. A host can also send
    /// begin, append*, commit for one source. Intermediate revisions are zero.
    /// Dropping a renderer or interrupting the sequence discards staged rows.
    #[doc(hidden)]
    pub fn batch_json(&mut self, json: &[u8]) -> Result<u32, Error> {
        self.apply_batch_json(json)
    }

    /// Show the GeoJSON tiles of `source` again.
    pub fn remove_batch(&mut self, source: &str) {
        self.batch_state.retain_import(|id| id != source);
        let mut removed = false;
        if let Some(src) = self.sources.get_mut(source)
            && matches!(src.storage, SourceStorage::Batch(_))
        {
            src.storage = SourceStorage::empty_geojson();
            removed = true;
        }
        #[cfg(feature = "gpu-prototype")]
        self.gpu.batches.retain_meshes(|id| id != source);
        if removed {
            self.invalidate_frame();
        }
    }

    pub(crate) fn batch_placement(&self, batch: &Batch) -> Result<Placement, Error> {
        if self.pitch > 0.0 {
            return Err(Error::Unsupported("untiled features with pitch".into()));
        }
        let Some(crate::ActiveProjection::Projected(view, warp)) = self.projection.active() else {
            return Err(Error::Unsupported("untiled features outside of their CRS".into()));
        };
        if warp.canonical_crs(&view.projjson)? != batch.canonical_crs() {
            return Err(Error::Unsupported("untiled features outside of their CRS".into()));
        }
        Placement::new(warp, warp.middle())
    }

    /// Validate all visible batch-backed layers before CPU drawing so unsupported CRS, layer
    /// types, or paint/layout properties fail explicitly rather than silently dropping features.
    pub(crate) fn validate_batch_layers(&self) -> Result<(), Error> {
        if !self.sources.values().any(|s| s.batch().is_some()) {
            return Ok(());
        }
        let ctx = self.ctx();
        let eval = self.eval_context(self.transform.zoom);
        for layer in &self.style.layers {
            if !self.draws_layer(layer) || layer.is_hidden(&eval) {
                continue;
            }
            let Some(batch) = layer.source().and_then(|s| self.sources.get(s)).and_then(|s| s.batch()) else {
                continue;
            };
            self.batch_placement(batch)?;
            match layer.layer_type() {
                crate::LayerType::Fill => crate::render::fill::validate_batch(layer, &ctx)?,
                crate::LayerType::Line => crate::render::line::validate_batch(layer, &ctx, self.queries_enabled)?,
                _ => return Err(Error::Unsupported("untiled features of this layer type".into())),
            }
        }
        Ok(())
    }

    pub(crate) fn install_batch(&mut self, source: &str, projjson: &str, rows: Vec<Arc<Row>>) -> Result<u32, Error> {
        let Some(src) = self.sources.get(source) else {
            return Err(Error::Style(format!("expected a GeoJSON source for untiled features: {source}")));
        };
        if src.kind != SourceKind::GeoJson {
            return Err(Error::Style(format!("expected a GeoJSON source for untiled features: {source}")));
        }
        ml2d_projection::Projection::parse(projjson).map_err(|_| Error::Style("invalid batch CRS".into()))?;
        let canonical = canonical_projjson(projjson)?;
        let mut batch = Batch::new(canonical, rows);
        // The slot map already indexes every ID. Avoid a second full set of keys.
        if batch.slots.len() != batch.next {
            return Err(Error::Style("duplicate batch feature ID".into()));
        }
        let revision = self.batch_state.advance()?;
        batch.revision = revision;
        self.batch_state.importing = None;
        self.sources.get_mut(source).unwrap().storage = SourceStorage::Batch(Box::new(batch));
        #[cfg(feature = "gpu-prototype")]
        self.gpu.batches.retain_meshes(|id| id != source);
        self.invalidate_frame();
        Ok(revision)
    }

    pub(crate) fn patch_batch(
        &mut self,
        source: &str,
        base: u32,
        rows: Vec<Arc<Row>>,
        remove: &J,
    ) -> Result<u32, Error> {
        let batch = self
            .sources
            .get(source)
            .and_then(|s| s.batch())
            .ok_or_else(|| Error::Style(format!("no untiled features in {source}")))?;
        if batch.revision != base {
            return Err(Error::Style(format!("stale batch revision for {source}")));
        }
        let mut ids: crate::hash::HashSet<_> = rows.iter().filter_map(|r| r.id_key()).collect();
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
        let revision = self.batch_state.advance()?;
        self.batch_state.importing = None;
        let batch = self.sources.get_mut(source).and_then(|s| s.batch_mut()).unwrap();
        batch.edit(rows, &removed);
        batch.revision = revision;
        self.invalidate_frame();
        Ok(revision)
    }

    pub(crate) fn apply_batch_json(&mut self, json: &[u8]) -> Result<u32, Error> {
        // Take before decoding so even a malformed part aborts the import.
        let pending = self.batch_state.importing.take();
        let Request { source, crs, features, base, upsert, remove, part } =
            serde_json::from_slice(json).map_err(|e| Error::Style(e.to_string()))?;
        if let Some(part) = part {
            let invalid = || Error::Style("invalid batch import sequence".into());
            if base.is_some() || upsert.is_some() || remove.is_some() {
                return Err(invalid());
            }
            match (part, pending, crs, features) {
                (Part::Begin, None, Some(crs), None) => {
                    self.batch_state.importing = Some(Import { source, crs, rows: Vec::new() });
                }
                (Part::Append, Some(mut import), None, Some(rows)) if import.source == source => {
                    import.rows.extend(rows);
                    self.batch_state.importing = Some(import);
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

    // An ID can be reused by a new source. Its predecessor's pending import and
    // GPU meshes must not reappear when that happens.
    pub(crate) fn retain_batches(&mut self, keep: impl Fn(&str) -> bool) {
        self.batch_state.retain_import(&keep);
        #[cfg(feature = "gpu-prototype")]
        self.gpu.batches.retain_meshes(&keep);
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn batch_revision(&self, source: &str) -> u32 {
        self.sources[source].batch().expect("batch in source").revision()
    }
}

pub(crate) fn parse_rows(features: &J) -> Result<Vec<Arc<Row>>, Error> {
    let features = features.as_array().ok_or_else(|| Error::Style("expected an array of features".into()))?;
    features.iter().map(|feature| Row::parse(feature).map(Arc::new)).collect()
}

fn feature_id(id: &J) -> Result<FeatureId, Error> {
    if id.is_string() || id.as_f64().is_some_and(|n| n.fract() == 0. && n.abs() <= 9_007_199_254_740_991.) {
        Ok(FeatureId::from(ex::Value::from_json(id)))
    } else {
        Err(Error::Style("untiled features require string or safe integer IDs".into()))
    }
}

enum Part {
    Begin,
    Append,
    Commit,
    Abort,
}

impl<'de> Deserialize<'de> for Part {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct PartVisitor;
        impl Visitor<'_> for PartVisitor {
            type Value = Part;
            fn expecting(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt.write_str("begin, append, commit or abort")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Part, E> {
                match v {
                    "begin" => Ok(Part::Begin),
                    "append" => Ok(Part::Append),
                    "commit" => Ok(Part::Commit),
                    "abort" => Ok(Part::Abort),
                    other => Err(E::unknown_variant(other, &["begin", "append", "commit", "abort"])),
                }
            }
        }
        d.deserialize_str(PartVisitor)
    }
}

// Deserialize each feature straight into its final row without requiring `serde` derive.
// Only one temporary GeoJSON tree is live, even when the array comes before the CRS or source.
// No renderer state changes until the entire request has been validated.
struct Request {
    source: String,
    part: Option<Part>,
    crs: Option<String>,
    features: Option<Vec<Arc<Row>>>,
    base: Option<u32>,
    upsert: Option<Vec<Arc<Row>>>,
    remove: Option<J>,
}

struct RowSeq(Vec<Arc<Row>>);

impl<'de> Deserialize<'de> for RowSeq {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Features;
        impl<'de> Visitor<'de> for Features {
            type Value = RowSeq;
            fn expecting(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt.write_str("an array of features")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<RowSeq, A::Error> {
                let mut rows = Vec::new();
                while let Some(feature) = seq.next_element::<J>()? {
                    rows.push(Arc::new(Row::parse(&feature).map_err(de::Error::custom)?));
                }
                Ok(RowSeq(rows))
            }
        }
        d.deserialize_seq(Features)
    }
}

impl<'de> Deserialize<'de> for Request {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct RequestVisitor;
        impl<'de> Visitor<'de> for RequestVisitor {
            type Value = Request;
            fn expecting(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt.write_str("a batch request object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Request, A::Error> {
                let mut source = None;
                let mut part = None;
                let mut crs = None;
                let mut features = None;
                let mut base = None;
                let mut upsert = None;
                let mut remove = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "source" => {
                            if source.is_some() {
                                return Err(de::Error::duplicate_field("source"));
                            }
                            source = Some(map.next_value::<String>()?);
                        }
                        "part" => {
                            if part.is_some() {
                                return Err(de::Error::duplicate_field("part"));
                            }
                            part = Some(map.next_value::<Part>()?);
                        }
                        "crs" => {
                            if crs.is_some() {
                                return Err(de::Error::duplicate_field("crs"));
                            }
                            crs = Some(map.next_value::<String>()?);
                        }
                        "features" => {
                            if features.is_some() {
                                return Err(de::Error::duplicate_field("features"));
                            }
                            features = Some(map.next_value::<RowSeq>()?.0);
                        }
                        "base" => {
                            if base.is_some() {
                                return Err(de::Error::duplicate_field("base"));
                            }
                            base = Some(map.next_value::<u32>()?);
                        }
                        "upsert" => {
                            if upsert.is_some() {
                                return Err(de::Error::duplicate_field("upsert"));
                            }
                            upsert = Some(map.next_value::<RowSeq>()?.0);
                        }
                        "remove" => {
                            if remove.is_some() {
                                return Err(de::Error::duplicate_field("remove"));
                            }
                            remove = Some(map.next_value::<J>()?);
                        }
                        _ => {
                            let _ = map.next_value::<de::IgnoredAny>()?;
                        }
                    }
                }
                let source = source.ok_or_else(|| de::Error::missing_field("source"))?;
                Ok(Request { source, part, crs, features, base, upsert, remove })
            }
        }
        d.deserialize_map(RequestVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Renderer, View};
    use serde_json::json;

    fn sample_crs() -> String {
        crate::projection::test_crs::projected(
            "Transverse Mercator",
            crate::projection::test_crs::WGS84,
            &[("Longitude of natural origin", 139.83333333333334), ("Latitude of natural origin", 36.0)],
        )
    }

    fn sample_square(id: u64, x: f64, y: f64) -> J {
        json!({
            "type": "Feature",
            "id": id,
            "properties": { "name": format!("p-{id}") },
            "geometry": {
                "type": "Polygon",
                "coordinates": [[[x, y], [x + 10.0, y], [x + 10.0, y + 10.0], [x, y + 10.0], [x, y]]]
            }
        })
    }

    #[test]
    fn canonical_projjson_ignores_whitespace_and_key_order_only() {
        let a = r#"{ "name": "test", "type": "ProjectedCRS", "nested": { "b": 2, "a": 1 } }"#;
        let b = r#"{"nested":{"a":1,"b":2},"type":"ProjectedCRS","name":"test"}"#;
        let different_datum = r#"{"nested":{"a":1,"b":2},"type":"ProjectedCRS","name":"other"}"#;
        assert_eq!(canonical_projjson(a).unwrap(), canonical_projjson(b).unwrap());
        assert_ne!(canonical_projjson(a).unwrap(), canonical_projjson(different_datum).unwrap());
    }

    #[test]
    fn batch_grid_is_lazy_and_tracks_edits_once_built() {
        let style = json!({
            "version": 8,
            "sources": { "s": { "type": "geojson", "data": { "type": "FeatureCollection", "features": [] } } },
            "layers": []
        })
        .to_string();
        let mut r = Renderer::new(&style, View::tile(0, 0, 0, 256)).unwrap();
        let crs = sample_crs();
        // Spread enough features across space so the grid partitions into multiple cells.
        let initial: Vec<J> =
            (0..36).map(|i| sample_square(i + 1, (i % 6) as f64 * 100., (i / 6) as f64 * 100.)).collect();
        let rev1 = r.install_batch("s", &crs, parse_rows(&json!(initial)).unwrap()).unwrap();
        let batch = r.sources["s"].batch().unwrap();
        assert!(!batch.is_grid_built(), "grid must stay unbuilt without queries");

        // Editing before any query must also leave the grid unbuilt.
        let rev2 = r
            .patch_batch("s", rev1, parse_rows(&json!([sample_square(100, 700., 700.)])).unwrap(), &json!([]))
            .unwrap();
        assert_ne!(rev1, rev2);
        let batch = r.sources["s"].batch().unwrap();
        assert!(!batch.is_grid_built(), "edits before first query must not allocate grid");

        // First query builds the grid.
        let grid = batch.grid();
        assert!(batch.is_grid_built());
        assert!(grid.candidates([-1., -1., 11., 11.]).unwrap().contains(&0));

        // Subsequent edits update the built grid in place.
        let rev3 =
            r.patch_batch("s", rev2, parse_rows(&json!([sample_square(1, 500., 500.)])).unwrap(), &json!([])).unwrap();
        assert_ne!(rev2, rev3);
        let batch = r.sources["s"].batch().unwrap();
        assert!(batch.is_grid_built());
        assert!(!batch.grid().candidates([-1., -1., 11., 11.]).unwrap().contains(&0));
        assert!(batch.grid().candidates([499., 499., 511., 511.]).unwrap().contains(&0));

        // Removing the batch restores GeoJSON storage cleanly.
        r.remove_batch("s");
        assert!(r.sources["s"].batch().is_none());
    }

    #[test]
    fn replacing_source_preserves_monotonic_revisions_without_gpu_feature() {
        let style = json!({
            "version": 8,
            "sources": { "s": { "type": "geojson", "data": { "type": "FeatureCollection", "features": [] } } },
            "layers": []
        })
        .to_string();
        let mut r = Renderer::new(&style, View::tile(0, 0, 0, 256)).unwrap();
        let crs = sample_crs();
        let rev1 = r.install_batch("s", &crs, parse_rows(&json!([sample_square(1, 0., 0.)])).unwrap()).unwrap();
        let empty = json!({"type":"geojson","data":{"type":"FeatureCollection","features":[]}});
        let patch = json!({"baseRevision":0,"revision":1,"edits":[
            {"type":"remove-source","id":"s"},
            {"type":"add-source","id":"s","source":empty}
        ]});
        r.apply_layer_edits_json(&patch.to_string()).unwrap();
        assert!(r.sources["s"].batch().is_none());
        assert!(r.patch_batch("s", rev1, Vec::new(), &json!([1])).is_err());

        let rev2 = r.install_batch("s", &crs, parse_rows(&json!([sample_square(1, 0., 0.)])).unwrap()).unwrap();
        assert!(rev2 > rev1, "revision must not reset after source recreation");
    }

    #[test]
    fn multipart_import_hides_staged_rows_until_commit() {
        let style = json!({
            "version": 8,
            "sources": { "s": { "type": "geojson", "data": { "type": "FeatureCollection", "features": [] } } },
            "layers": []
        })
        .to_string();
        let mut r = Renderer::new(&style, View::tile(0, 0, 0, 256)).unwrap();
        let crs = sample_crs();
        let begin = serde_json::to_vec(&json!({"part":"begin","source":"s","crs":crs})).unwrap();
        let append =
            serde_json::to_vec(&json!({"part":"append","source":"s","features":[sample_square(1, 0., 0.)]})).unwrap();
        let abort = serde_json::to_vec(&json!({"part":"abort","source":"s"})).unwrap();
        let commit = serde_json::to_vec(&json!({"part":"commit","source":"s"})).unwrap();

        assert_eq!(r.apply_batch_json(&begin).unwrap(), 0);
        assert_eq!(r.apply_batch_json(&append).unwrap(), 0);
        assert!(r.sources["s"].batch().is_none(), "staged rows must stay invisible before commit");
        assert_eq!(r.apply_batch_json(&abort).unwrap(), 0);
        assert!(r.apply_batch_json(&commit).is_err());
        assert!(r.sources["s"].batch().is_none());

        assert_eq!(r.apply_batch_json(&begin).unwrap(), 0);
        assert_eq!(r.apply_batch_json(&append).unwrap(), 0);
        let rev = r.apply_batch_json(&commit).unwrap();
        assert!(rev > 0);
        assert_eq!(r.sources["s"].batch().unwrap().revision(), rev);
    }

    fn epsg6677_crs() -> String {
        crate::projection::test_crs::projected(
            "Transverse Mercator",
            crate::projection::test_crs::WGS84,
            &[
                ("Latitude of natural origin", 36.0),
                ("Longitude of natural origin", 139.83333333333334),
                ("Scale factor at natural origin", 0.9999),
                ("False easting", 0.0),
                ("False northing", 0.0),
            ],
        )
    }

    fn projected_view(
        crs: &str,
        bbox: [f64; 4],
        size: u32,
        pixel_ratio: f64,
        bearing: f64,
    ) -> crate::reproject::ProjectedView {
        let mut v = crate::reproject::ProjectedView::fit(crs, bbox, size, pixel_ratio, 0);
        v.bearing = bearing;
        v
    }

    #[test]
    fn cpu_batch_fill_and_line_match_fresh_render_after_edits_and_picking() {
        let crs = epsg6677_crs();
        // Two parcels sharing a corner at (0, 0) plus a road line.
        let make_features = |shared: [f64; 2]| {
            json!([
                {
                    "type": "Feature",
                    "id": 1,
                    "properties": { "kind": "a", "color": "#2a7" },
                    "geometry": { "type": "Polygon", "coordinates": [[[-30., -30.], [shared[0], -30.], shared, [-30., shared[1]], [-30., -30.]]] }
                },
                {
                    "type": "Feature",
                    "id": 2,
                    "properties": { "kind": "b", "color": "#36c" },
                    "geometry": { "type": "Polygon", "coordinates": [[shared, [30., shared[1]], [30., 30.], [shared[0], 30.], shared]] }
                },
                {
                    "type": "Feature",
                    "id": 3,
                    "properties": { "kind": "road", "width": 3.0 },
                    "geometry": { "type": "LineString", "coordinates": [[-40., -10.], shared, [40., 15.]] }
                }
            ])
        };
        let style = json!({
            "version": 8,
            "sources": { "parcels": { "type": "geojson", "data": { "type": "FeatureCollection", "features": [] } } },
            "layers": [
                { "id": "bg", "type": "background", "paint": { "background-color": "#f8f8f5" } },
                {
                    "id": "parcel-fill",
                    "type": "fill",
                    "source": "parcels",
                    "filter": ["==", ["geometry-type"], "Polygon"],
                    "paint": { "fill-color": ["get", "color"], "fill-opacity": 0.65, "fill-outline-color": "#111" }
                },
                {
                    "id": "parcel-line",
                    "type": "line",
                    "source": "parcels",
                    "filter": ["==", ["geometry-type"], "LineString"],
                    "layout": { "line-join": "round", "line-cap": "round" },
                    "paint": { "line-color": "#c22", "line-width": ["get", "width"], "line-opacity": 0.85 }
                }
            ]
        })
        .to_string();

        for (bearing, dpr) in [(0.0, 1.0), (23.0, 2.0), (0.0, 3.125)] {
            let view = projected_view(&crs, [-50., -50., 50., 50.], 96, dpr, bearing);
            // 1) Query-free render must NOT build the spatial grid.
            let mut no_query = Renderer::new(&style, View::tile(0, 0, 0, 96)).unwrap();
            no_query.set_projected_view(&view).unwrap();
            no_query.set_batch("parcels", &crs, &make_features([0., 0.])).unwrap();
            let px_no_query = no_query.render().unwrap();
            assert!(
                !no_query.sources["parcels"].batch().unwrap().is_grid_built(),
                "query-free draw must not build grid"
            );

            // 2) Queryable render + edit + undo must match fresh render in pixels and ordered hits.
            let mut r = Renderer::new(&style, View::tile(0, 0, 0, 96)).unwrap();
            r.set_projected_view(&view).unwrap();
            r.enable_feature_queries();
            let rev1 = r.set_batch("parcels", &crs, &make_features([0., 0.])).unwrap();
            let px1 = r.render().unwrap();
            assert_eq!(px1, px_no_query, "queryable and query-free pixels must match (bearing={bearing}, dpr={dpr})");
            assert!(r.sources["parcels"].batch().unwrap().is_grid_built());
            let _ = r.take_feature_index();

            let moved = make_features([8.25, -6.5]);
            let rev2 = r.edit_batch("parcels", rev1, &moved, &json!([])).unwrap();
            let px_moved = r.render().unwrap();
            assert_ne!(px_moved, px1, "moving shared vertex must change pixels");
            let idx_moved = r.take_feature_index().unwrap();

            let mut fresh = Renderer::new(&style, View::tile(0, 0, 0, 96)).unwrap();
            fresh.set_projected_view(&view).unwrap();
            fresh.enable_feature_queries();
            fresh.set_batch("parcels", &crs, &moved).unwrap();
            let px_fresh = fresh.render().unwrap();
            let idx_fresh = fresh.take_feature_index().unwrap();
            assert_eq!(px_moved, px_fresh, "edited CPU batch must match fresh render (bearing={bearing}, dpr={dpr})");
            for b in [[0., 0., 96., 96.], [44., 44., 52., 52.], [20., 60., 36., 76.]] {
                let q = json!({ "bounds": b }).to_string();
                assert_eq!(idx_moved.query_json(&q).unwrap(), idx_fresh.query_json(&q).unwrap());
            }

            // Undo back to [0, 0] matches initial pixels exactly.
            let _rev3 = r.edit_batch("parcels", rev2, &make_features([0., 0.]), &json!([])).unwrap();
            let px_undo = r.render().unwrap();
            assert_eq!(px_undo, px1, "undo must restore byte-identical pixels");
        }
    }

    #[test]
    fn cpu_batch_interleaves_with_tiled_layers_and_translucent_blending() {
        let crs = epsg6677_crs();
        let view = projected_view(&crs, [-100., -100., 100., 100.], 64, 1.0, 0.0);
        // Bottom tiled polygon covers the whole view (in lng/lat around origin 139.83333333, 36.0).
        let tiled_bg = json!({
            "type": "FeatureCollection",
            "features": [{
                "type": "Feature",
                "id": 10,
                "properties": { "src": "tiled-bottom" },
                "geometry": { "type": "Polygon", "coordinates": [[[139.82, 35.99], [139.85, 35.99], [139.85, 36.01], [139.82, 36.01], [139.82, 35.99]]] }
            }]
        });
        // Top tiled line crosses the middle horizontally.
        let tiled_top = json!({
            "type": "FeatureCollection",
            "features": [{
                "type": "Feature",
                "id": 20,
                "properties": { "src": "tiled-top" },
                "geometry": { "type": "LineString", "coordinates": [[139.82, 36.0], [139.85, 36.0]] }
            }]
        });
        let batch_poly = json!([{
            "type": "Feature",
            "id": 1,
            "properties": { "src": "batch-mid" },
            "geometry": { "type": "Polygon", "coordinates": [[[-60., -60.], [60., -60.], [60., 60.], [-60., 60.], [-60., -60.]]] }
        }]);
        let style = json!({
            "version": 8,
            "sources": {
                "tile-bottom": { "type": "geojson", "data": tiled_bg },
                "batch-mid": { "type": "geojson", "data": { "type": "FeatureCollection", "features": [] } },
                "tile-top": { "type": "geojson", "data": tiled_top }
            },
            "layers": [
                { "id": "bottom", "type": "fill", "source": "tile-bottom", "paint": { "fill-color": "#0000ff", "fill-opacity": 1.0 } },
                { "id": "mid", "type": "fill", "source": "batch-mid", "paint": { "fill-color": "#ff0000", "fill-opacity": 0.5 } },
                { "id": "top", "type": "line", "source": "tile-top", "paint": { "line-color": "#00ff00", "line-width": 4.0, "line-opacity": 1.0 } }
            ]
        })
        .to_string();

        let mut r = Renderer::new(&style, View::tile(0, 0, 0, 64)).unwrap();
        r.set_projected_view(&view).unwrap();
        r.enable_feature_queries();
        r.set_batch("batch-mid", &crs, &batch_poly).unwrap();
        let rgba = r.render().unwrap();
        let px = |x: usize, y: usize| {
            let o = (y * 64 + x) * 4;
            [rgba[o], rgba[o + 1], rgba[o + 2], rgba[o + 3]]
        };
        // Corner (2, 2): only bottom blue tiled fill.
        assert_eq!(px(2, 2), [0, 0, 255, 255]);
        // Inside mid batch fill but away from top line (20, 20): red(0.5) over blue(1.0) -> purple.
        let mid_px = px(20, 20);
        assert!(mid_px[0] > 100 && mid_px[2] > 100 && mid_px[1] < 10, "expected blended purple, got {mid_px:?}");
        // Center (32, 32): top green tiled line overwrites mid batch fill.
        let top_px = px(32, 32);
        assert!(top_px[1] > 200 && top_px[0] < 30, "expected top green line, got {top_px:?}");

        // Query at center must return top -> mid -> bottom in reverse draw order.
        let idx = r.take_feature_index().unwrap();
        let hits: Vec<J> = serde_json::from_str(&idx.query_json(r#"{"bounds":[32,32,32,32]}"#).unwrap()).unwrap();
        let layers: Vec<&str> = hits.iter().map(|h| h["layer"].as_str().unwrap()).collect();
        assert_eq!(layers, vec!["top", "mid", "bottom"]);
    }

    #[test]
    fn cpu_batch_refuses_unsupported_crs_layers_and_paint_explicitly() {
        let crs = epsg6677_crs();
        let view = projected_view(&crs, [-50., -50., 50., 50.], 64, 1.0, 0.0);
        let sq = json!([sample_square(1, 0., 0.)]);
        let make_renderer = |layer: J| {
            let style = json!({
                "version": 8,
                "sources": { "s": { "type": "geojson", "data": { "type": "FeatureCollection", "features": [] } } },
                "layers": [layer]
            })
            .to_string();
            let mut r = Renderer::new(&style, View::tile(0, 0, 0, 64)).unwrap();
            r.set_batch("s", &crs, &sq).unwrap();
            r
        };

        // 1. Mercator view (no projected view) -> explicit error.
        let mut r = make_renderer(json!({"id":"f","type":"fill","source":"s","paint":{"fill-color":"#f00"}}));
        assert!(matches!(r.render(), Err(Error::Unsupported(_))));

        // 2. Different CRS -> explicit error.
        let other = projected_view(&crate::projection::test_crs::geographic(), [139., 35., 140., 36.], 64, 1.0, 0.0);
        r.set_projected_view(&other).unwrap();
        assert!(matches!(r.render(), Err(Error::Unsupported(_))));

        // 3. Matching CRS succeeds.
        r.set_projected_view(&view).unwrap();
        assert!(r.render().is_ok());

        // 4. Unsupported layer type (circle) -> explicit error.
        let mut r = make_renderer(json!({"id":"c","type":"circle","source":"s","paint":{"circle-radius":4}}));
        r.set_projected_view(&view).unwrap();
        assert!(matches!(r.render(), Err(Error::Unsupported(_))));

        // 5. Unsupported paint/layout on fill & line -> explicit errors.
        for layer in [
            json!({"id":"f","type":"fill","source":"s","paint":{"fill-translate":[2,0]}}),
            json!({"id":"f","type":"fill","source":"s","layout":{"fill-sort-key":1}}),
            json!({"id":"l","type":"line","source":"s","paint":{"line-dasharray":[2,2]}}),
            json!({"id":"l","type":"line","source":"s","paint":{"line-translate":[2,0]}}),
            json!({"id":"l","type":"line","source":"s","layout":{"line-sort-key":1}}),
        ] {
            let mut r = make_renderer(layer);
            r.set_projected_view(&view).unwrap();
            assert!(matches!(r.render(), Err(Error::Unsupported(_))));
        }

        // 6. line-offset with queries -> explicit error (allowed without queries).
        let mut r = make_renderer(json!({"id":"l","type":"line","source":"s","paint":{"line-offset":2.0}}));
        r.set_projected_view(&view).unwrap();
        assert!(r.render().is_ok());
        r.enable_feature_queries();
        assert!(matches!(r.render(), Err(Error::Unsupported(_))));
    }

    #[test]
    fn cpu_batch_single_edit_in_large_collection_keeps_untouched_rows_and_matches_fresh() {
        let crs = epsg6677_crs();
        let view = projected_view(&crs, [-20., -20., 60., 60.], 64, 1.0, 0.0);
        let style = json!({
            "version": 8,
            "sources": { "s": { "type": "geojson", "data": { "type": "FeatureCollection", "features": [] } } },
            "layers": [{ "id": "f", "type": "fill", "source": "s", "paint": { "fill-color": "#38a", "fill-opacity": 0.8 } }]
        })
        .to_string();

        // 4,096 features spread far across the CRS; only a handful intersect the viewport.
        let mut all: Vec<J> =
            (0..4096).map(|i| sample_square(i + 1, (i % 64) as f64 * 40.0, (i / 64) as f64 * 40.0)).collect();
        let mut r = Renderer::new(&style, View::tile(0, 0, 0, 64)).unwrap();
        r.set_projected_view(&view).unwrap();
        r.enable_feature_queries();
        let rev = r.set_batch("s", &crs, &json!(all)).unwrap();
        let untouched_ptr = Arc::as_ptr(r.sources["s"].batch().unwrap().rows().get(4095));
        let _ = r.render().unwrap();
        let _ = r.take_feature_index();

        // Move only feature #1.
        let edited = sample_square(1, 15.0, 15.0);
        all[0] = edited.clone();
        r.edit_batch("s", rev, &json!([edited]), &json!([])).unwrap();
        // Untouched rows remain shared without re-parsing or copying.
        assert_eq!(Arc::as_ptr(r.sources["s"].batch().unwrap().rows().get(4095)), untouched_ptr);

        let px = r.render().unwrap();
        let idx = r.take_feature_index().unwrap();

        let mut fresh = Renderer::new(&style, View::tile(0, 0, 0, 64)).unwrap();
        fresh.set_projected_view(&view).unwrap();
        fresh.enable_feature_queries();
        fresh.set_batch("s", &crs, &json!(all)).unwrap();
        assert_eq!(px, fresh.render().unwrap());
        let fresh_idx = fresh.take_feature_index().unwrap();
        assert_eq!(
            idx.query_json(r#"{"bounds":[0,0,64,64]}"#).unwrap(),
            fresh_idx.query_json(r#"{"bounds":[0,0,64,64]}"#).unwrap()
        );
    }
}
