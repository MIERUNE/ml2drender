//! Immutable picking data, detached from the renderer and the tile cache.
mod fill;
mod line;
mod symbol;
mod tile;

use crate::{
    Error, HashMap, J, LayerRequirements, PropertyKeys, RenderTile, Renderer, ScreenCamera,
    expression::{self as ex, analysis::Dependencies as D},
    hash::HashSet,
    mvt::FeatureId,
    render::{BucketFeature, CircleGrid, Ctx, TileFeatures, circle_triangles},
    style::Layer,
    symbol::placement::QueryBox,
};
use serde_core::{
    Deserialize, Serialize, Serializer,
    ser::{SerializeMap, SerializeSeq, SerializeStruct},
};
use std::{rc::Rc, sync::Arc};

// A new consumer must retain the same properties as a freshly compiled style.
pub(super) fn supports_layer(ty: &crate::LayerType) -> bool {
    use crate::LayerType;
    matches!(ty, LayerType::Circle | LayerType::Fill | LayerType::Line | LayerType::Symbol)
}

// Opt in before decoding. A query can read attributes unused by any style expression.
pub(super) fn retain_properties(reqs: &mut Rc<HashMap<String, LayerRequirements>>) -> bool {
    if !reqs.values().any(|r| r.queryable && r.keys != PropertyKeys::All) {
        return false;
    }
    for req in Rc::make_mut(reqs).values_mut().filter(|r| r.queryable) {
        req.keys = PropertyKeys::All;
    }
    true
}

impl Renderer {
    /// Collect circle, fill, line and symbol hits on subsequent style-camera draws. Call before `needs`.
    pub fn enable_feature_queries(&mut self) {
        if self.queries_enabled {
            return;
        }
        self.queries_enabled = true;
        self.invalidate_frame();
        for src in self.sources.values_mut() {
            // Existing constant-paint fill and line buckets can lack individual feature IDs.
            src.buckets.get_mut().clear();
            if !src.all_layers && retain_properties(&mut src.requirements) {
                src.clear_tiles();
                *self.glyph_plan.get_mut() = None;
            }
        }
    }

    /// Take the index immediately after a successful draw. It outlives this renderer.
    pub fn take_feature_index(&mut self) -> Option<Box<FeatureIndex>> {
        self.feature_index.take()
    }
}

type Bounds = [f64; 4];
type Point = [f64; 2];

struct LayerInfo {
    id: String,
    kind: &'static str,
    source: String,
    source_layer: Option<String>,
}

struct Record {
    tile: RenderTile,
    index: usize,
    id: Option<FeatureId>,
    feature: ex::Feature,
    shape: crate::render::StoredShape,
    shapes: std::ops::Range<usize>,
}

// Serialize each match directly into the response. A viewport query can
// return every record, including all its attributes and coordinates.
struct QueryHit<'a> {
    layer: &'a str,
    layer_type: &'static str,
    source: &'a str,
    properties: &'a ex::Properties,
    occurrence: (u8, u8, u32, u32, usize),
    source_layer: Option<&'a str>,
    geometry: Option<GeometryJson<'a>>,
    id: Option<&'a FeatureId>,
}

struct ValueJson<'a>(&'a ex::Value);

impl Serialize for ValueJson<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            ex::Value::Null => serializer.serialize_unit(),
            ex::Value::Bool(b) => serializer.serialize_bool(*b),
            ex::Value::Number(n) => {
                if n.is_finite() {
                    serializer.serialize_f64(*n)
                } else {
                    serializer.serialize_unit()
                }
            }
            ex::Value::String(s) => serializer.serialize_str(s),
            ex::Value::Array(items) => serializer.collect_seq(items.iter().map(ValueJson)),
            ex::Value::Object(entries) => {
                serializer.collect_map(entries.iter().map(|(k, v)| (k.as_ref(), ValueJson(v))))
            }
            other => other.to_json().serialize(serializer),
        }
    }
}

struct PropertyRefJson<'a>(ex::PropertyRef<'a>);

impl Serialize for PropertyRefJson<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            ex::PropertyRef::Null => serializer.serialize_unit(),
            ex::PropertyRef::Bool(b) => serializer.serialize_bool(b),
            ex::PropertyRef::Number(n) => {
                if n.is_finite() {
                    serializer.serialize_f64(n)
                } else {
                    serializer.serialize_unit()
                }
            }
            ex::PropertyRef::String(s) => serializer.serialize_str(s.as_str()),
            ex::PropertyRef::Other(v) => ValueJson(v).serialize(serializer),
            other => other.to_value().to_json().serialize(serializer),
        }
    }
}

struct PropertiesJson<'a>(&'a ex::Properties);

impl Serialize for PropertiesJson<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            ex::Properties::Object(o) => {
                let mut map = serializer.serialize_map(Some(o.len()))?;
                for (k, v) in o.iter() {
                    map.serialize_entry(k.as_ref(), &ValueJson(v))?;
                }
                map.end()
            }
            ex::Properties::Tags(tags) => {
                let table = tags.table();
                let pairs = tags.pairs();
                if pairs.len() <= 16 {
                    // Match `Properties::to_object` (first-seen key order, last valid pair wins)
                    // without allocating a dictionary for ordinary MVT features.
                    let mut map = serializer.serialize_map(None)?;
                    for (idx, (k, v)) in pairs.clone().enumerate() {
                        let (Some(key), Some(mut val)) = (table.key(k), table.value(v)) else { continue };
                        let seen_before = pairs
                            .clone()
                            .take(idx)
                            .any(|(pk, pv)| table.key(pk) == Some(key) && table.value(pv).is_some());
                        if seen_before {
                            continue;
                        }
                        for (nk, nv) in pairs.clone().skip(idx + 1) {
                            if table.key(nk) == Some(key)
                                && let Some(next) = table.value(nv)
                            {
                                val = next;
                            }
                        }
                        map.serialize_entry(key, &PropertyRefJson(val))?;
                    }
                    map.end()
                } else {
                    let mut entries: indexmap::IndexMap<&str, ex::PropertyRef<'_>> =
                        indexmap::IndexMap::with_capacity(pairs.len());
                    for (k, v) in pairs {
                        if let (Some(key), Some(val)) = (table.key(k), table.value(v)) {
                            entries.insert(key, val);
                        }
                    }
                    let mut map = serializer.serialize_map(Some(entries.len()))?;
                    for (k, v) in entries {
                        map.serialize_entry(k, &PropertyRefJson(v))?;
                    }
                    map.end()
                }
            }
            other => {
                let obj = other.to_object();
                let mut map = serializer.serialize_map(Some(obj.len()))?;
                for (k, v) in obj.iter() {
                    map.serialize_entry(k.as_ref(), &ValueJson(v))?;
                }
                map.end()
            }
        }
    }
}

struct FeatureIdJson<'a>(&'a FeatureId);

impl Serialize for FeatureIdJson<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            FeatureId::Mvt(n) if *n > (1 << 53) - 1 => serializer.collect_str(n),
            FeatureId::Mvt(n) => serializer.serialize_f64(*n as f64),
            FeatureId::Number(n) => {
                if n.is_finite() {
                    serializer.serialize_f64(*n)
                } else {
                    serializer.serialize_unit()
                }
            }
            FeatureId::Other(v) => ValueJson(v).serialize(serializer),
        }
    }
}

impl Serialize for QueryHit<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let len = 5
            + usize::from(self.source_layer.is_some())
            + usize::from(self.geometry.is_some())
            + usize::from(self.id.is_some());
        let mut s = serializer.serialize_struct("QueryHit", len)?;
        s.serialize_field("layer", self.layer)?;
        s.serialize_field("layerType", self.layer_type)?;
        s.serialize_field("source", self.source)?;
        s.serialize_field("properties", &PropertiesJson(self.properties))?;
        s.serialize_field("occurrence", &self.occurrence)?;
        if let Some(source_layer) = self.source_layer {
            s.serialize_field("sourceLayer", source_layer)?;
        }
        if let Some(geometry) = &self.geometry {
            s.serialize_field("geometry", geometry)?;
        }
        if let Some(id) = self.id {
            s.serialize_field("id", &FeatureIdJson(id))?;
        }
        s.end()
    }
}

struct SeqOf<F>(F);

impl<F, I, T> Serialize for SeqOf<F>
where
    F: Fn() -> I,
    I: IntoIterator<Item = T>,
    T: Serialize,
{
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq((self.0)())
    }
}

struct GeometryJson<'a> {
    record: &'a Record,
    ty: ex::GeometryType,
    identity: bool,
}

impl Serialize for GeometryJson<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let host = self.record.shape.input();
        let tile = self.record.tile.canonical;
        let n = (1u64 << tile.z) as f64;
        let identity = self.identity;
        let to_coords = move |p: [f64; 2]| {
            let x = (tile.x as f64 + p[0] / crate::render::EXTENT) / n;
            let y = (tile.y as f64 + p[1] / crate::render::EXTENT) / n;
            if identity { [180. * x - 90., 90. - 180. * y] } else { [360. * x - 180., crate::tile::mercator_lat(y)] }
        };
        let mut s = serializer.serialize_struct("Geometry", 2)?;
        match self.ty {
            ex::GeometryType::Point => {
                let mut pts = host.paths().flatten().map(to_coords);
                match (pts.next(), pts.next()) {
                    (Some(p), None) => {
                        s.serialize_field("type", "Point")?;
                        s.serialize_field("coordinates", &p)?;
                    }
                    _ => {
                        s.serialize_field("type", "MultiPoint")?;
                        s.serialize_field("coordinates", &SeqOf(|| host.paths().flatten().map(to_coords)))?;
                    }
                }
            }
            ex::GeometryType::LineString => {
                let count = host.paths().count();
                if count == 1 {
                    s.serialize_field("type", "LineString")?;
                    s.serialize_field(
                        "coordinates",
                        &SeqOf(|| host.paths().next().into_iter().flatten().map(to_coords)),
                    )?;
                } else {
                    s.serialize_field("type", "MultiLineString")?;
                    s.serialize_field(
                        "coordinates",
                        &SeqOf(|| host.paths().map(|path| SeqOf(move || path.clone().map(to_coords)))),
                    )?;
                }
            }
            ex::GeometryType::Polygon => {
                let paths: Vec<Vec<Point>> = host.paths().map(|p| p.collect()).collect();
                let polygons = crate::render::classify_ring_indices(&paths, usize::MAX);
                let paths = paths.as_slice();
                match polygons.as_slice() {
                    [rings] => {
                        s.serialize_field("type", "Polygon")?;
                        s.serialize_field(
                            "coordinates",
                            &SeqOf(|| rings.iter().map(|&i| SeqOf(move || paths[i].iter().copied().map(to_coords)))),
                        )?;
                    }
                    _ => {
                        s.serialize_field("type", "MultiPolygon")?;
                        s.serialize_field(
                            "coordinates",
                            &SeqOf(|| {
                                polygons.iter().map(|rings| {
                                    SeqOf(move || {
                                        rings
                                            .iter()
                                            .map(move |&i| SeqOf(move || paths[i].iter().copied().map(to_coords)))
                                    })
                                })
                            }),
                        )?;
                    }
                }
            }
            _ => unreachable!("GeometryJson constructed only for Point, LineString, Polygon"),
        }
        s.end()
    }
}

struct Circle {
    center: [f64; 2],
    radius: f64,
    grid: Option<Box<CircleGrid>>,
}

enum Shape {
    Circle(Circle),
    Fill(fill::Polygon),
    Line(line::Line),
    Symbol(QueryBox),
}

impl Shape {
    fn bounds(&self) -> Bounds {
        match self {
            Self::Circle(Circle { center: [x, y], radius: r, .. }) => [x - r, y - r, x + r, y + r],
            Self::Fill(polygon) => polygon.bounds,
            Self::Line(line) => line.bounds,
            Self::Symbol(hit) => hit.bounds,
        }
    }

    fn intersects(&self, layer: &LayerIndex, clip: Bounds, bounds: Bounds) -> bool {
        match self {
            Self::Circle(circle) => circle.intersects(bounds),
            Self::Fill(polygon) => polygon.intersects(layer, clip, bounds),
            Self::Line(line) => line.intersects(layer, clip, bounds),
            Self::Symbol(hit) => hit.intersects(bounds),
        }
    }
}

impl Circle {
    fn intersects(&self, [left, top, right, bottom]: Bounds) -> bool {
        let [x, y] = self.center;
        let dx = x - x.clamp(left, right);
        let dy = y - y.clamp(top, bottom);
        dx * dx + dy * dy < self.radius * self.radius
            && self.grid.as_ref().is_none_or(|grid| {
                circle_triangles(grid).any(|(p, uv)| intersects_triangle(p, uv, [left, top, right, bottom]))
            })
    }
}

// Clip the projected triangle to the query, carrying its unit-disk coordinates.
// Every triangle lies in one quadrant, so the nearest point to the origin is
// on a clipped edge. A point query can leave an edge of length zero.
fn intersects_triangle(p: [[f64; 2]; 3], uv: [[f32; 2]; 3], bounds: Bounds) -> bool {
    let mut polygon = [[0.0f64; 4]; 7];
    for i in 0..3 {
        polygon[i] = [p[i][0], p[i][1], uv[i][0] as f64, uv[i][1] as f64];
    }
    let mut len = 3usize;
    let mut clipped = [[0.0f64; 4]; 7];
    for (i, edge) in bounds.into_iter().enumerate() {
        let axis = i % 2;
        let inside = |v: [f64; 4]| if i < 2 { v[axis] >= edge } else { v[axis] <= edge };
        if len == 0 {
            return false;
        }
        let mut a = polygon[len - 1];
        let mut clen = 0usize;
        for &b in &polygon[..len] {
            if inside(a) != inside(b) {
                let t = (edge - a[axis]) / (b[axis] - a[axis]);
                clipped[clen] = std::array::from_fn(|k| a[k] + t * (b[k] - a[k]));
                clen += 1;
            }
            if inside(b) {
                clipped[clen] = b;
                clen += 1;
            }
            a = b;
        }
        polygon = clipped;
        len = clen;
    }
    let poly = &polygon[..len];
    poly.iter().zip(poly.iter().cycle().skip(1)).any(|(a, b)| {
        let (u, v) = (a[2], a[3]);
        let (du, dv) = (b[2] - u, b[3] - v);
        let len2 = du * du + dv * dv;
        let t = if len2 == 0. { 0. } else { (-(u * du + v * dv) / len2).clamp(0., 1.) };
        (u + t * du).powi(2) + (v + t * dv).powi(2) < 1.
    })
}

/// Shared immutable base + tombstone set for O(1) differential picking updates when a few
/// features in a large layer change on a fixed camera (without cloning the base `LayerIndex`
/// while the previously presented frame still holds an `Arc` to it).
struct DeltaBase {
    base: Arc<LayerIndex>,
    tile_order: Vec<RenderTile>,
    tombstones: HashSet<(RenderTile, usize)>,
}

/// Immutable per-layer picking geometry in output device pixels, shared across frames
/// when only other layers change on a fixed camera.
pub(crate) struct LayerIndex {
    pub(crate) style_layer: usize,
    info: LayerInfo,
    records: Vec<Record>,
    shapes: Vec<Shape>,
    edges: Vec<[Point; 2]>,
    line_points: Vec<Point>,
    masks: Vec<crate::render::raster::Mask>,
    cells: HashMap<(u32, u32), Vec<usize>>,
    large: Vec<usize>,
    delta: Option<Box<DeltaBase>>,
}

impl LayerIndex {
    fn new(layer: &Layer) -> Self {
        Self {
            style_layer: layer.index,
            info: LayerInfo {
                id: layer.id().to_owned(),
                kind: match layer.layer_type() {
                    crate::LayerType::Fill => "fill",
                    crate::LayerType::Line => "line",
                    crate::LayerType::Circle => "circle",
                    crate::LayerType::Symbol => "symbol",
                    _ => unreachable!("unsupported query layer"),
                },
                source: layer.source().unwrap_or_default().to_owned(),
                source_layer: layer.source_layer().map(String::from),
            },
            records: Vec::new(),
            shapes: Vec::new(),
            edges: Vec::new(),
            line_points: Vec::new(),
            masks: Vec::new(),
            cells: HashMap::default(),
            large: Vec::new(),
            delta: None,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.records.is_empty() && self.delta.as_ref().is_none_or(|d| d.base.records.is_empty())
    }

    #[cfg(test)]
    pub(crate) fn delta_base_ptr(&self) -> Option<*const LayerIndex> {
        self.delta.as_ref().map(|d| Arc::as_ptr(&d.base))
    }

    /// Return `(base_arc, existing_tombstones)` for extending a delta patch without chaining bases.
    /// Returns `None` if `tile_order` differs from an existing delta base.
    pub(crate) fn delta_base<'a>(
        self: &'a Arc<Self>,
        tile_order: &[RenderTile],
    ) -> Option<(Arc<Self>, Option<&'a HashSet<(RenderTile, usize)>>)> {
        match &self.delta {
            None => Some((Arc::clone(self), None)),
            Some(d) if d.tile_order.as_slice() == tile_order => Some((Arc::clone(&d.base), Some(&d.tombstones))),
            Some(_) => None,
        }
    }

    fn candidates(&self, bounds: Bounds) -> impl DoubleEndedIterator<Item = usize> {
        let [x0, y0, x1, y1] = cells(bounds);
        // A full scan is already in paint order and needs no ID buffer.
        let mut all = 0..0;
        let mut ids = Vec::new();
        if u64::from(x1 - x0 + 1) * u64::from(y1 - y0 + 1) >= self.cells.len() as u64 {
            all = 0..self.records.len();
        } else {
            ids.extend_from_slice(&self.large);
            for y in y0..=y1 {
                for x in x0..=x1 {
                    if let Some(cell) = self.cells.get(&(x, y)) {
                        ids.extend_from_slice(cell);
                    }
                }
            }
            ids.sort_unstable();
            ids.dedup();
        }
        all.chain(ids)
    }
}

/// A single draw's geometry in output device pixels, in paint order.
/// Only matching attributes cross the host boundary.
#[derive(Default)]
pub struct FeatureIndex {
    css: [f64; 2],
    identity: bool,
    clip: Bounds,
    layers: Vec<Arc<LayerIndex>>,
    building: Option<LayerIndex>,
}

fn cells(bounds: Bounds) -> [u32; 4] {
    bounds.map(|v| (v / 64.) as u32)
}

impl FeatureIndex {
    pub(crate) fn new(camera: Option<ScreenCamera>) -> Self {
        let css = camera.map_or([0.; 2], |c| [c.view.width as f64, c.view.height as f64]);
        let identity = camera.is_some_and(|c| c.projection == crate::ScreenProjection::Identity);
        Self { css, identity, ..Self::default() }
    }

    pub(crate) fn set_clip(&mut self, clip: [usize; 4]) {
        self.clip = clip.map(|v| v as f64);
    }

    pub(crate) fn begin_layer(&mut self, layer: &Layer, clip: [usize; 4]) {
        self.finish();
        self.clip = clip.map(|v| v as f64);
        self.building = Some(LayerIndex::new(layer));
    }

    pub(crate) fn begin_delta_layer(
        &mut self,
        layer: &Layer,
        clip: [usize; 4],
        base: Arc<LayerIndex>,
        tile_order: Vec<RenderTile>,
        tombstones: HashSet<(RenderTile, usize)>,
    ) {
        self.finish();
        self.clip = clip.map(|v| v as f64);
        let mut idx = LayerIndex::new(layer);
        idx.delta = Some(Box::new(DeltaBase { base, tile_order, tombstones }));
        self.building = Some(idx);
    }

    pub(crate) fn finish_layer(&mut self) -> Option<Arc<LayerIndex>> {
        let built = Arc::new(self.building.take()?);
        self.layers.push(Arc::clone(&built));
        Some(built)
    }

    pub(crate) fn finish(&mut self) {
        if let Some(built) = self.building.take() {
            self.layers.push(Arc::new(built));
        }
    }

    pub(crate) fn push_layer(&mut self, layer: Arc<LayerIndex>) {
        self.finish();
        self.layers.push(layer);
    }

    pub(crate) fn snapshot_layers(&self, total_layers: usize) -> Vec<Option<Arc<LayerIndex>>> {
        debug_assert!(self.building.is_none());
        let mut out = vec![None; total_layers];
        for layer in &self.layers {
            if let Some(slot) = out.get_mut(layer.style_layer) {
                *slot = Some(Arc::clone(layer));
            }
        }
        out
    }

    fn active(&mut self) -> &mut LayerIndex {
        self.building.as_mut().expect("active query layer")
    }

    pub(crate) fn circle(&mut self, center: [f64; 2], radius: f64) {
        let circle = Circle { center, radius, grid: None };
        if radius > 0. && radius.is_finite() && circle.intersects(self.clip) {
            self.active().shapes.push(Shape::Circle(circle));
        }
    }

    pub(crate) fn globe_circle(&mut self, center: [f64; 2], grid: CircleGrid) {
        let radius =
            grid.iter().flatten().flatten().map(|p| (p[0] - center[0]).hypot(p[1] - center[1])).fold(0., f64::max);
        let circle = Circle { center, radius, grid: Some(Box::new(grid)) };
        if radius > 0. && circle.intersects(self.clip) {
            self.active().shapes.push(Shape::Circle(circle));
        }
    }

    pub(crate) fn finish_feature(&mut self, tf: &TileFeatures, f: &BucketFeature) {
        let layer = self.active();
        let start = layer.records.last().map_or(0, |r| r.shapes.end);
        let shapes = start..layer.shapes.len();
        if shapes.is_empty() {
            return;
        }
        let id = layer.records.len();
        // Cap cell references even for very large strokes and multipoints.
        let mut remaining = 64;
        for shape in &layer.shapes[shapes.clone()] {
            let [x0, y0, x1, y1] = cells(shape.bounds());
            let count = (1 + u64::from(x1 - x0)).saturating_mul(1 + u64::from(y1 - y0));
            if count > remaining {
                layer.large.push(id);
                break;
            }
            remaining -= count;
            for y in y0..=y1 {
                for x in x0..=x1 {
                    layer.cells.entry((x, y)).or_default().push(id);
                }
            }
        }
        // Keep the original tile geometry for matching records, before paint
        // offsets, line merging or corner rounding. The index outlives the tile.
        let mut feature = f.feature.clone();
        let shape = crate::render::HostShape {
            geometry: &tf.layer.features[f.index].geometry,
            ty: f.ty,
            scale: crate::render::EXTENT / tf.layer.extent as f64,
            tile: Ctx::canonical(&tf.tile),
        }
        .store();
        // As in GL JS, the MVT query filter sees the wire ID even when
        // the returned feature uses a promoted ID for feature-state.
        if layer.info.source_layer.is_some() {
            feature.id = tf.layer.features[f.index].id.as_ref().map(FeatureId::to_value);
        }
        layer.records.push(Record { tile: tf.tile, index: f.index, id: f.id.clone(), feature, shape, shapes });
    }

    fn geometry<'a>(&self, record: &'a Record) -> Option<GeometryJson<'a>> {
        let ty = record.feature.geometry_type?;
        match ty {
            ex::GeometryType::Point | ex::GeometryType::LineString | ex::GeometryType::Polygon => {
                Some(GeometryJson { record, ty, identity: self.identity })
            }
            _ => None,
        }
    }

    /// Query a CSS rectangle `bounds: [left, top, right, bottom]` with optional
    /// `layers` and a style `filter`. A point is a zero-area rectangle.
    pub fn query_json(&self, request: &str) -> Result<String, Error> {
        debug_assert!(self.building.is_none());
        let json_error = |e: serde_json::Error| Error::Style(e.to_string());
        let q: J = serde_json::from_str(request).map_err(json_error)?;
        let [x0, y0, x1, y1] =
            Bounds::deserialize(&q["bounds"]).map_err(|_| Error::Style("expected four finite query bounds".into()))?;
        let layers = q.get("layers").map(Vec::<&str>::deserialize).transpose().map_err(json_error)?;
        let filter = q
            .get("filter")
            .map(|spec| ex::compile_filter(spec, None))
            .transpose()
            .map_err(|e| Error::Style(e.to_string()))?;
        let allowed = D::FEATURE_PROPERTIES | D::FEATURE_ID | D::GEOMETRY_TYPE | D::GEOMETRY | D::ZOOM;
        if filter.as_ref().is_some_and(|f| !allowed.contains(f.dependencies())) {
            return Err(Error::Unsupported("query filter requires unavailable frame inputs".into()));
        }
        let [w, h] = self.css;
        let [l, t, r, b] = self.clip;
        if self.layers.iter().all(|layer| layer.is_empty())
            || w <= 0.
            || h <= 0.
            || x0.max(0.) > x1.min(w)
            || y0.max(0.) > y1.min(h)
        {
            return Ok("[]".into());
        }
        let x = |p: f64| l + p.clamp(0., w) * (r - l) / w;
        let y = |p: f64| t + p.clamp(0., h) * (b - t) / h;
        let bounds = [x(x0), y(y0), x(x1), y(y1)];
        let mut seen = HashSet::default();
        let mut output = Vec::new();
        let mut serializer = serde_json::Serializer::new(&mut output);
        let mut hits = serializer.serialize_seq(None).map_err(json_error)?;
        for layer in self.layers.iter().rev() {
            if layer.is_empty() || layers.as_ref().is_some_and(|ids| !ids.contains(&layer.info.id.as_str())) {
                continue;
            }
            seen.clear();
            let mut emit = |src: &LayerIndex, id: usize| -> Result<(), Error> {
                let record = &src.records[id];
                if !src.shapes[record.shapes.clone()].iter().any(|shape| shape.intersects(src, self.clip, bounds)) {
                    return Ok(());
                }
                let tile = RenderTile { wrap: 0, ..record.tile };
                if !seen.insert((tile, record.index)) {
                    return Ok(());
                }
                if let Some(filter) = &filter {
                    let host = record.shape.input();
                    let row = ex::spatial::SpatialRow::new(record.index, &host);
                    let ctx = ex::EvalContext::at_zoom(tile.overscaled_z as f64).with_feature(&record.feature);
                    if !filter.evaluate_spatial(&ctx, &row).is_truthy() {
                        return Ok(());
                    }
                }
                let t = tile.canonical;
                hits.serialize_element(&QueryHit {
                    layer: &src.info.id,
                    layer_type: src.info.kind,
                    source: &src.info.source,
                    properties: &record.feature.properties,
                    occurrence: (tile.overscaled_z, t.z, t.x, t.y, record.index),
                    source_layer: src.info.source_layer.as_deref(),
                    geometry: self.geometry(record),
                    id: record.id.as_ref(),
                })
                .map_err(json_error)
            };
            if let Some(delta) = &layer.delta {
                let rank = |tile: RenderTile| delta.tile_order.iter().position(|&t| t == tile).unwrap_or(usize::MAX);
                let key = |r: &Record| (rank(r.tile), r.index);
                let mut base_it = delta
                    .base
                    .candidates(bounds)
                    .rev()
                    .filter(|&id| {
                        let r = &delta.base.records[id];
                        !delta.tombstones.contains(&(r.tile, r.index))
                    })
                    .peekable();
                let mut patch_it = layer.candidates(bounds).rev().peekable();
                loop {
                    match (base_it.peek().copied(), patch_it.peek().copied()) {
                        (Some(b), Some(p)) => {
                            if key(&layer.records[p]) >= key(&delta.base.records[b]) {
                                patch_it.next();
                                emit(layer, p)?;
                            } else {
                                base_it.next();
                                emit(&delta.base, b)?;
                            }
                        }
                        (Some(b), None) => {
                            base_it.next();
                            emit(&delta.base, b)?;
                        }
                        (None, Some(p)) => {
                            patch_it.next();
                            emit(layer, p)?;
                        }
                        (None, None) => break,
                    }
                }
            } else {
                for id in layer.candidates(bounds).rev() {
                    emit(layer, id)?;
                }
            }
        }
        SerializeSeq::end(hits).map_err(json_error)?;
        Ok(String::from_utf8(output).expect("JSON is UTF-8"))
    }
}

#[cfg(test)]
mod proptests;

#[cfg(test)]
mod spatial_tests {
    use crate::{Renderer, View};
    use serde_json::{Value, json};

    #[test]
    fn detached_query_uses_geometry_after_a_filter_only_bucket_is_gone() {
        let within =
            json!(["within", {"type":"Polygon","coordinates":[[[-60,-20],[60,-20],[60,20],[-60,20],[-60,-20]]]}]);
        let style = json!({
            "version":8,
            "sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":
                ([0,40,90].map(|lon|json!({"type":"Feature","id":lon,"properties":{},"geometry":{"type":"Point","coordinates":[lon,0]}})))
            }}},
            "layers":[{"id":"points","type":"circle","source":"s","filter":within}]
        });
        let index = {
            let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
            r.enable_feature_queries();
            assert!(r.needs().is_empty());
            r.render().unwrap();
            r.take_feature_index().unwrap()
        };
        let hits = |filter: Value| {
            let request = json!({"bounds":[0,0,512,512],"filter":filter});
            serde_json::from_str::<Vec<Value>>(&index.query_json(&request.to_string()).unwrap()).unwrap()
        };
        assert_eq!(hits(within).len(), 2);
        let near = hits(json!(["<",["distance",{"type":"Point","coordinates":[0,0]}],1000]));
        assert_eq!(near.len(), 1);
        assert_eq!(near[0]["id"].as_f64(), Some(0.));
    }

    #[test]
    fn streamed_properties_and_ids_match_materialized_json() {
        use super::{FeatureIdJson, PropertiesJson};
        use crate::{expression as ex, mvt::FeatureId};
        use std::sync::Arc;

        struct OldProperties<'a>(&'a ex::Properties);
        impl serde_core::Serialize for OldProperties<'_> {
            fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_map(self.0.to_object().iter().map(|(k, v)| (k.as_ref(), v.to_json())))
            }
        }
        let check_props = |props: &ex::Properties| {
            let streamed = serde_json::to_string(&PropertiesJson(props)).unwrap();
            let materialized = serde_json::to_string(&OldProperties(props)).unwrap();
            assert_eq!(streamed, materialized);
        };

        // Small tag list with duplicate keys, out-of-bounds indices, and non-finite numbers.
        let keys: Vec<Arc<str>> = ["b", "a", "c", "bad"].into_iter().map(Arc::from).collect();
        let values = vec![
            ex::TagValue::String("first".into()),
            ex::TagValue::Number(1.5),
            ex::TagValue::Bool(true),
            ex::TagValue::Null,
            ex::TagValue::Number(f64::NAN),
            ex::TagValue::String("last".into()),
        ];
        // b="first", a=1.5, invalid value index, b="last", c=true, bad=NaN, a=null
        let tags = vec![0, 0, 1, 1, 0, 99, 0, 5, 2, 2, 3, 4, 1, 3];
        let table = Arc::new(ex::TagTable::from_tags(keys, values, tags));
        check_props(&ex::Properties::tags(table, 0..14));

        // Wide tag list (> 16 pairs) taking the IndexMap path, also with duplicates.
        let wide_keys: Vec<Arc<str>> = (0..20).map(|i| Arc::from(format!("k{i}"))).collect();
        let wide_values: Vec<ex::TagValue> = (0..20).map(|i| ex::TagValue::Number(i as f64)).collect();
        let mut wide_tags = Vec::new();
        for i in 0..20u32 {
            wide_tags.extend([i, i]);
        }
        wide_tags.extend([2, 19]);
        let wide_len = wide_tags.len() as u32;
        let wide_table = Arc::new(ex::TagTable::from_tags(wide_keys, wide_values, wide_tags));
        check_props(&ex::Properties::tags(wide_table, 0..wide_len));

        // FeatureIdJson parity including > 2^53 MVT IDs.
        for id in [
            FeatureId::Mvt(42),
            FeatureId::Mvt((1u64 << 53) + 7),
            FeatureId::Number(3.25),
            FeatureId::Number(f64::INFINITY),
            FeatureId::from(ex::Value::String("abc".into())),
        ] {
            let expected = match &id {
                FeatureId::Mvt(n) if *n > (1 << 53) - 1 => serde_json::Value::String(n.to_string()),
                _ => id.to_value().to_json(),
            };
            assert_eq!(serde_json::to_string(&FeatureIdJson(&id)).unwrap(), serde_json::to_string(&expected).unwrap());
        }
    }
}
