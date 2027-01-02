//! Projected features in stable draw order, independent of backend buffers.
mod cpu;
mod grid;
pub(crate) mod style;
mod update;
#[cfg(feature = "gpu-prototype")]
use crate::render::changes::ChangeLog;
use crate::{
    ActiveProjection, Error, HashMap, ProjectionState, expression as ex,
    mvt::{FeatureId, GeomType},
    render::BucketFeature,
    reproject::Warp,
};
use serde_json::Value as J;
use std::sync::{Arc, OnceLock};
pub(crate) use update::BatchState;
use update::feature_id;

pub(crate) use grid::Grid;
pub(crate) type P = [f64; 2];

#[cfg(any(test, feature = "batch-columns"))]
struct Coordinates {
    offsets: Vec<usize>,
    xy: Vec<P>,
}

/// JSON edits own their paths. Imported rows hold a range of paths in an
/// immutable page, so editing one row never copies the remaining coordinates.
enum Geometry {
    Owned {
        paths: Vec<Vec<P>>,
        polygons: Vec<usize>,
    },
    #[cfg(any(test, feature = "batch-columns"))]
    Page {
        coords: Arc<Coordinates>,
        parts: std::ops::Range<usize>,
    },
}

impl Geometry {
    fn len(&self) -> usize {
        match self {
            Self::Owned { paths, .. } => paths.len(),
            #[cfg(any(test, feature = "batch-columns"))]
            Self::Page { parts, .. } => parts.len(),
        }
    }

    fn path(&self, i: usize) -> &[P] {
        match self {
            Self::Owned { paths, .. } => &paths[i],
            #[cfg(any(test, feature = "batch-columns"))]
            Self::Page { coords, parts } => {
                let k = parts.start + i;
                &coords.xy[coords.offsets[k]..coords.offsets[k + 1]]
            }
        }
    }

    fn paths(&self) -> impl ExactSizeIterator<Item = &[P]> {
        (0..self.len()).map(|i| self.path(i))
    }
}

pub(crate) struct Row {
    feature: BucketFeature,
    geometry: Geometry,
    multi: bool,
    /// Of `paths`: west, south, east, north.
    bounds: [f64; 4],
}

pub(crate) const NOWHERE: [f64; 4] = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];

pub(crate) fn union(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

impl Row {
    pub(crate) fn points(&self) -> &[P] {
        if self.feature.ty == GeomType::Point { self.geometry.path(0) } else { &[] }
    }

    pub(crate) fn paths(&self) -> impl ExactSizeIterator<Item = &[P]> {
        self.geometry.paths()
    }

    pub(crate) fn feature(&self) -> &BucketFeature {
        &self.feature
    }

    pub(crate) fn bounds(&self) -> [f64; 4] {
        self.bounds
    }

    pub(crate) fn overlaps(&self, [west, south, east, north]: [f64; 4], pad: f64) -> bool {
        let b = self.bounds;
        b[0] <= east + pad && b[2] >= west - pad && b[1] <= north + pad && b[3] >= south - pad
    }

    pub(crate) fn multi(&self) -> bool {
        self.multi
    }

    /// What a removed feature leaves behind, and a place for a new one.
    fn blank() -> Arc<Self> {
        static BLANK: std::sync::OnceLock<Arc<Row>> = std::sync::OnceLock::new();
        Arc::clone(BLANK.get_or_init(|| {
            let feature = ex::Feature::new(ex::Properties::default());
            let feature =
                BucketFeature { spatial: None, feature, id: None, ty: GeomType::Unknown, sort_key: 0., index: 0 };
            Arc::new(Self {
                feature,
                geometry: Geometry::Owned { paths: Vec::new(), polygons: Vec::new() },
                multi: false,
                bounds: NOWHERE,
            })
        }))
    }

    /// The rings of each area. As in a tile, a fill also closes lines, each of which is an area here.
    pub(crate) fn areas(&self) -> impl Iterator<Item = impl Iterator<Item = &[P]>> {
        let starts: &[usize] = match &self.geometry {
            Geometry::Owned { polygons, .. } => polygons,
            // A polygon page has one exterior per row, followed by its holes.
            #[cfg(any(test, feature = "batch-columns"))]
            Geometry::Page { .. } => {
                if self.feature.ty == GeomType::Polygon {
                    &[0]
                } else {
                    &[]
                }
            }
        };
        let len = self.geometry.len();
        let lines = if starts.is_empty() { len } else { 0 };
        let ends = starts.iter().skip(1).copied().chain([len]);
        let polygons = starts.iter().zip(ends).map(|(&start, end)| start..end);
        polygons.chain((0..lines).map(|i| i..i + 1)).map(|rings| rings.map(|i| self.geometry.path(i)))
    }

    fn parse(f: &J) -> Result<Self, Error> {
        let invalid = |what: &str| Error::Style(format!("untiled features: {what}"));
        if f["type"] != "Feature" || (!f["properties"].is_null() && !f["properties"].is_object()) {
            return Err(invalid("expected a GeoJSON feature"));
        }
        let geometry = &f["geometry"];
        let kind = geometry["type"].as_str().ok_or_else(|| invalid("a feature without a geometry"))?;
        let coordinates = geometry["coordinates"].as_array().ok_or_else(|| invalid("no coordinates"))?;
        let point = |p: &J| Some([p.get(0)?.as_f64()?, p.get(1)?.as_f64()?]);
        let path = |v: &J| -> Result<Vec<P>, Error> {
            let points = v.as_array().ok_or_else(|| invalid("a line is not an array"))?;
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
            "Point" => {
                paths.push(vec![point(&geometry["coordinates"]).ok_or_else(|| invalid("invalid point"))?]);
                GeomType::Point
            }
            "MultiPoint" => {
                paths.push(path(&geometry["coordinates"])?);
                GeomType::Point
            }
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
        let properties = match ex::Value::from_json(&f["properties"]) {
            ex::Value::Object(o) => ex::Properties::Object(o),
            _ => ex::Properties::default(),
        };
        Self::from_parts(
            feature_id(&f["id"])?,
            properties,
            ty,
            Geometry::Owned { paths, polygons },
            kind.starts_with("Multi"),
        )
    }

    fn from_parts(
        id: FeatureId,
        properties: ex::Properties,
        ty: GeomType,
        geometry: Geometry,
        multi: bool,
    ) -> Result<Self, Error> {
        if geometry.len() == 0
            || geometry.paths().any(|p| match ty {
                GeomType::Point => p.is_empty(),
                GeomType::Polygon => p.len() < 4 || p.first() != p.last(),
                _ => p.len() < 2,
            })
        {
            return Err(Error::Style("untiled features: expected points, a line or a closed polygon ring".into()));
        }
        let id = Some(id);
        let mut feature = ex::Feature::new(properties);
        feature.id = id.as_ref().map(FeatureId::to_value);
        feature.geometry_type = Some(match ty {
            GeomType::Point => ex::GeometryType::Point,
            GeomType::Polygon => ex::GeometryType::Polygon,
            _ => ex::GeometryType::LineString,
        });
        let bounds = geometry.paths().flatten().fold(NOWHERE, |b, p| union(b, [p[0], p[1], p[0], p[1]]));
        let feature = BucketFeature { spatial: None, feature, id, ty, sort_key: 0., index: 0 };
        Ok(Self { feature, geometry, multi, bounds })
    }
}

/// A list whose copies share all but the edited parts.
#[derive(Clone)]
pub(crate) struct Parts<T>(Vec<Arc<Vec<T>>>);

const PART: usize = 256;

impl<T: Clone> Parts<T> {
    pub(crate) fn new(items: impl IntoIterator<Item = T>) -> Self {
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

    pub(crate) fn len(&self) -> usize {
        self.0.last().map_or(0, |last| (self.0.len() - 1) * PART + last.len())
    }

    pub(crate) fn get(&self, i: usize) -> &T {
        &self.0[i / PART][i % PART]
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> + Clone {
        self.0.iter().flat_map(|part| part.iter())
    }

    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn truncate(&mut self, len: usize) {
        self.0.truncate(len.div_ceil(PART));
        if !len.is_multiple_of(PART) {
            Arc::make_mut(self.0.last_mut().unwrap()).truncate(len % PART);
        }
    }

    pub(crate) fn edit(&mut self, i: usize) -> &mut T {
        &mut Arc::make_mut(&mut self.0[i / PART])[i % PART]
    }
}

pub(crate) type Rows = Parts<Arc<Row>>;

/// How many slots share their buffers. Small in tests, so that they have several.
pub(crate) const CHUNK: usize = if cfg!(test) { 32 } else { 4096 };

pub(crate) fn place_in_chunk(slot: usize) -> (usize, usize) {
    (slot / CHUNK, slot % CHUNK)
}

/// Validated input, independent of the host's wire format.
struct BatchUpdate {
    upsert: Vec<Arc<Row>>,
    remove: Vec<String>,
}

/// The features of a source, in drawing order.
pub(crate) struct Batch {
    crs: String,
    revision: u32,
    /// Each feature keeps its slot, so that an edit of one leaves the vertices of the others. Removed
    /// features and room for new ones are blank rows.
    pub(crate) rows: Rows,
    /// By `FeatureId::state_key`.
    slots: HashMap<String, usize>,
    /// The first slot that was never used.
    next: usize,
    /// Each chunk reports the slots changed since the consumer last visited it.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) logs: Vec<ChangeLog<usize>>,
    // Frames share this cell until an edit separates their snapshots.
    pub(crate) grid: Arc<OnceLock<Grid>>,
}

impl Batch {
    // The layout engine evaluates style at integer zoom. No source coordinates
    // are encoded in this key or rounded to tile units.
    pub(crate) fn label_key(zoom: f64) -> crate::tile::RenderTile {
        let mut key = crate::render::dummy_tile();
        let z = zoom.floor().clamp(0., 30.) as u8;
        key.canonical.z = z;
        key.overscaled_z = z;
        key
    }

    fn new(crs: String, rows: Vec<Arc<Row>>) -> Self {
        let mut batch = Self {
            crs,
            revision: 0,
            rows: Rows::new(Vec::new()),
            slots: HashMap::default(),
            next: 0,
            #[cfg(feature = "gpu-prototype")]
            logs: Vec::new(),
            grid: Arc::default(),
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
        #[cfg(feature = "gpu-prototype")]
        {
            self.logs = std::iter::repeat_with(ChangeLog::default).take(self.rows.len().div_ceil(CHUNK)).collect();
        }
        self.grid = Arc::default();
    }

    /// Room for more at the end. Only the last chunk needs new buffers.
    fn grow(&mut self) {
        let len = self.rows.len();
        let more = (len % CHUNK).max(64).min(CHUNK - len % CHUNK);
        self.rows.extend(std::iter::repeat_n(Row::blank(), more));
        #[cfg(feature = "gpu-prototype")]
        {
            self.logs.resize_with(self.rows.len().div_ceil(CHUNK), ChangeLog::default);
        }
    }

    fn set(&mut self, slot: usize, row: Arc<Row>) {
        let old = self.rows.edit(slot);
        if let Some(grid) = Arc::make_mut(&mut self.grid).get_mut() {
            grid.remove(slot, old.bounds);
            grid.insert(slot, row.bounds);
        }
        *old = row;
    }

    fn edit(&mut self, update: BatchUpdate) {
        let BatchUpdate { upsert, remove } = update;
        #[cfg(feature = "gpu-prototype")]
        let mut changed = Vec::new();
        for id in &remove {
            if let Some(slot) = self.slots.remove(id) {
                self.set(slot, Row::blank());
                #[cfg(feature = "gpu-prototype")]
                changed.push(slot);
            }
        }
        for row in upsert {
            let id = key(&row).expect("checked before");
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
            #[cfg(feature = "gpu-prototype")]
            changed.push(slot);
        }
        #[cfg(feature = "gpu-prototype")]
        {
            changed.sort_unstable();
            changed.dedup();
            for slots in changed.chunk_by(|a, b| a / CHUNK == b / CHUNK) {
                self.logs[slots[0] / CHUNK].record(&slots.iter().map(|slot| slot % CHUNK).collect::<Vec<_>>());
            }
        }
        if self.next > CHUNK && self.slots.len() < self.next / 4 && self.slots.len() + 64 < self.next {
            // Mostly removed features.
            let live = self.rows.iter().filter(|r| r.feature.ty != GeomType::Unknown).cloned().collect();
            self.arrange(live);
        } else if self.grid.get().is_some_and(|grid| self.slots.len() > 4 * grid.made_for.max(64)) {
            self.grid = Arc::default();
        }
    }
}

fn key(row: &Row) -> Option<String> {
    row.feature.id.as_ref().map(|id| id.state_key().into_owned())
}

// Compare the entire definition, including datum metadata that the projection math ignores.
fn crs_key(json: &str) -> Result<String, Error> {
    let mut value: J = serde_json::from_str(json).map_err(|_| Error::Style("invalid batch CRS".into()))?;
    value.sort_all_objects();
    Ok(value.to_string())
}

impl Batch {
    pub(crate) fn label_placement(
        &self,
        projection: &ProjectionState,
        layer: &crate::style::Layer,
        ctx: &crate::render::Ctx,
        queries: bool,
    ) -> Result<Placement, Error> {
        let coverage = self.warp(projection)?;
        style::validate_layer(layer, ctx, queries)?;
        // The CPU can draw with a smaller margin than the source coverage.
        let warp = ctx.transform.warp().unwrap_or(coverage);
        Placement::new(warp, warp.middle())
    }

    pub(crate) fn warp<'a>(&self, projection: &'a ProjectionState) -> Result<&'a Warp, Error> {
        if let Some(ActiveProjection::Projected(view, warp)) = projection.active()
            && projection.batch_crs.get_or_init(|| crs_key(&view.projjson).ok()).as_ref() == Some(&self.crs)
        {
            return Ok(warp);
        }
        Err(Error::Unsupported("untiled features outside of their CRS".into()))
    }
}

/// From the CRS, relative to a place near the camera and with the y axis pointing down, to output pixels.
#[derive(Clone, Copy)]
pub(crate) struct Placement {
    pub(crate) turn: [f64; 2],
    pub(crate) to_screen: [f64; 4],
    /// That place.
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

    pub(crate) fn screen(&self, [x, y]: P) -> P {
        self.place([x - self.origin[0], self.origin[1] - y])
    }

    /// Output pixels of a point relative to `origin`.
    pub(crate) fn place(&self, [x, y]: P) -> P {
        let ([c, s], [sx, sy, ox, oy]) = (self.turn, self.to_screen);
        [(x * c - y * s) * sx + ox, (x * s + y * c) * sy + oy]
    }

    /// A conservative CRS envelope shared by draw culling and picking, padded in device pixels.
    pub(crate) fn crs_bounds(&self, bounds: [f64; 4], radius: f64) -> [f64; 4] {
        let [l, t, r, b] = bounds;
        let corners = [[l, t], [r, t], [r, b], [l, b]].map(|p| self.locate(p));
        let pad = radius / self.to_screen[0].min(self.to_screen[1]);
        let range = |k: usize, sign: f64, origin: f64| {
            let values = corners.map(|c| c[k] * sign);
            let [low, high] = [
                values.iter().copied().fold(f64::INFINITY, f64::min),
                values.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            ];
            [origin + low - pad, origin + high + pad]
        };
        let ([west, east], [south, north]) = (range(0, 1., self.origin[0]), range(1, -1., self.origin[1]));
        [west, south, east, north]
    }

    /// And back.
    pub(crate) fn locate(&self, [u, v]: P) -> P {
        let ([c, s], [sx, sy, ox, oy]) = (self.turn, self.to_screen);
        let [x, y] = [(u - ox) / sx, (v - oy) / sy];
        [x * c + y * s, -x * s + y * c]
    }
}

/// How far lines reach from their center in device pixels.
#[derive(Clone)]
pub(crate) enum Reach {
    Same(f32),
    /// By slot of the chunk, and at least the largest one.
    Each {
        of: Arc<Vec<f32>>,
        most: f32,
    },
}

impl Reach {
    /// Record the width directly in the snapshot. Constant-width layers need no per-row array.
    pub(crate) fn record(&mut self, slot: usize, width: f32) {
        if let Self::Same(old) = *self {
            if slot == 0 || width == old {
                *self = Self::Same(width);
                return;
            }
            *self = Self::Each { of: Arc::new(vec![old; CHUNK]), most: old };
        }
        if let Self::Each { of, most } = self {
            Arc::make_mut(of)[slot] = width;
            *most = most.max(width);
        }
    }
}

/// What a frame showed of a batch.
pub(crate) struct BatchHits {
    pub(crate) rows: Rows,
    pub(crate) shown: Parts<bool>,
    /// Of all features, also those that are not shown.
    pub(crate) grid: Arc<OnceLock<Grid>>,
    pub(crate) place: Placement,
    /// By chunk. `None` for fills.
    pub(crate) reach: Option<Vec<Reach>>,
    pub(crate) zoom: f64,
}

#[cfg(test)]
mod tests;
