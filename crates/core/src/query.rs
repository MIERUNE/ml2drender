//! Immutable picking data, detached from the renderer and the tile cache.
pub(crate) mod batch;
pub(crate) mod deferred;
#[cfg(feature = "gpu-prototype")]
mod extrusion;
#[cfg(feature = "gpu-prototype")]
pub(crate) use extrusion::BuildingTile;
mod fill;
mod line;
mod source;
#[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
mod surface;
mod symbol;
mod tile;

pub(crate) use line::Plane;
pub(crate) use source::SourceSnapshot;

use crate::{
    ActiveProjection, Error, HashMap, J, LayerRequirements, PropertyKeys, RenderTile, Renderer, ScreenCamera,
    expression::{self as ex, analysis::Dependencies as D},
    hash::HashSet,
    mvt::FeatureId,
    render::{BucketFeature, Ctx, TileFeatures, circle},
    style::Layer,
    symbol::placement::QueryBox,
};
use serde_core::{
    Deserialize, Serialize, Serializer,
    ser::{SerializeSeq, SerializeStruct},
};
use std::{rc::Rc, sync::Arc};

// A new consumer must retain the same properties as a freshly compiled style.
pub(super) fn supports_layer(ty: &crate::LayerType) -> bool {
    crate::layer_traits::traits(ty).queryable
}

pub(super) fn needs_properties(ty: &crate::LayerType) -> bool {
    crate::layer_traits::traits(ty).hit_properties
}

// Opt in before decoding. A query can read attributes unused by any style expression.
pub(super) fn retain_properties(reqs: &mut Arc<HashMap<String, LayerRequirements>>) -> bool {
    if !reqs.values().any(|r| r.keys != PropertyKeys::All) {
        return false;
    }
    for req in Arc::make_mut(reqs).values_mut() {
        req.keys = PropertyKeys::All;
    }
    true
}

impl Renderer {
    /// Collect circle, fill, line and symbol hits on subsequent draws. Call before `needs`.
    pub fn enable_feature_queries(&mut self) {
        if self.queries_enabled {
            return;
        }
        self.queries_enabled = true;
        self.forget_draw_zooms();
        self.invalidate_frame();
        for src in self.sources.values_mut() {
            // Existing constant-paint fill and line buckets can lack individual feature IDs.
            src.clear_buckets();
            if !src.all_layers()
                && let Some(req) = src.requirements_mut()
                && retain_properties(req)
            {
                src.clear_tiles();
                self.glyphs.invalidate_plan();
            }
        }
    }

    pub(super) fn new_feature_index(&self) -> Option<Box<FeatureIndex>> {
        self.queries_enabled.then(|| {
            Box::new(match self.projection.active() {
                // An explicit CRS has no style camera. Use the requested CSS
                // viewport, independent of the Mercator camera for tile coverage.
                Some(ActiveProjection::Projected(view, _)) => {
                    FeatureIndex { css: [view.width as f64, view.height as f64], ..FeatureIndex::default() }
                }
                _ => FeatureIndex::new(self.screen_camera()),
            })
        })
    }

    /// Take the index immediately after a successful draw. It outlives this renderer.
    pub fn take_feature_index(&mut self) -> Option<Box<FeatureIndex>> {
        self.feature_index.take()
    }
}

pub(crate) type Bounds = [f64; 4];
pub(crate) type Point = [f64; 2];

fn ccw(a: Point, b: Point, c: Point) -> bool {
    (c[1] - a[1]) * (b[0] - a[0]) > (b[1] - a[1]) * (c[0] - a[0])
}

pub(crate) fn crosses(p: Point, q: Point, a: Point, b: Point) -> bool {
    ccw(p, a, b) != ccw(q, a, b) && ccw(p, q, a) != ccw(p, q, b)
}

struct LayerInfo {
    id: String,
    kind: &'static str,
    source: String,
    source_layer: Option<String>,
}

enum RecordShape {
    Tile(crate::render::StoredShape),
    Projected(std::sync::Arc<crate::batch::Row>),
}

struct Record {
    tile: RenderTile,
    index: usize,
    id: Option<FeatureId>,
    feature: ex::Feature,
    shape: RecordShape,
    // Indices in LayerIndex.shapes, or rows in a building surface.
    shapes: std::ops::Range<usize>,
}

impl Record {
    fn new(tf: &TileFeatures, f: &BucketFeature, wire_id: bool, shapes: std::ops::Range<usize>) -> Self {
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
        if wire_id {
            feature.id = tf.layer.features[f.index].id.as_ref().map(FeatureId::to_value);
        }
        Self { tile: tf.tile, index: f.index, id: f.id.clone(), feature, shape: RecordShape::Tile(shape), shapes }
    }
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
    geometry: Option<Geometry>,
    id: Option<J>,
}

struct PropertiesJson<'a>(&'a ex::Properties);

impl Serialize for PropertiesJson<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.to_object().iter().map(|(k, v)| (k.as_ref(), v.to_json())))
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
        if let Some(id) = &self.id {
            s.serialize_field("id", id)?;
        }
        s.end()
    }
}

enum Geometry {
    Point(Point),
    MultiPoint(Vec<Point>),
    LineString(Vec<Point>),
    MultiLineString(Vec<Vec<Point>>),
    Polygon(Vec<Vec<Point>>),
    MultiPolygon(Vec<Vec<Vec<Point>>>),
}

impl Serialize for Geometry {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("Geometry", 2)?;
        match self {
            Self::Point(coords) => {
                s.serialize_field("type", "Point")?;
                s.serialize_field("coordinates", coords)?;
            }
            Self::MultiPoint(coords) => {
                s.serialize_field("type", "MultiPoint")?;
                s.serialize_field("coordinates", coords)?;
            }
            Self::LineString(coords) => {
                s.serialize_field("type", "LineString")?;
                s.serialize_field("coordinates", coords)?;
            }
            Self::MultiLineString(coords) => {
                s.serialize_field("type", "MultiLineString")?;
                s.serialize_field("coordinates", coords)?;
            }
            Self::Polygon(coords) => {
                s.serialize_field("type", "Polygon")?;
                s.serialize_field("coordinates", coords)?;
            }
            Self::MultiPolygon(coords) => {
                s.serialize_field("type", "MultiPolygon")?;
                s.serialize_field("coordinates", coords)?;
            }
        }
        s.end()
    }
}

enum Shape {
    Circle(circle::Hit),
    Fill(fill::Polygon),
    Line(line::Line),
    Symbol(QueryBox),
    #[cfg(feature = "cpu-extrusion")]
    Surface(surface::Triangle, Option<Arc<crate::render::extrusion::TileRoof>>),
}

impl Shape {
    fn bounds(&self) -> Bounds {
        match self {
            Self::Circle(circle) => circle.bounds(),
            Self::Fill(polygon) => polygon.bounds,
            Self::Line(line) => line.bounds,
            Self::Symbol(hit) => hit.bounds,
            #[cfg(feature = "cpu-extrusion")]
            Self::Surface(tri, _) => surface::bounds(*tri),
        }
    }

    fn intersects(&self, layer: &LayerIndex, clip: Bounds, bounds: Bounds) -> bool {
        match self {
            Self::Circle(circle) => circle.intersects(bounds),
            Self::Fill(polygon) => polygon.intersects(layer, clip, bounds),
            Self::Line(line) => line.intersects(layer, clip, bounds),
            Self::Symbol(hit) => hit.intersects(bounds),
            #[cfg(feature = "cpu-extrusion")]
            Self::Surface(tri, _) => surface::intersects(*tri, bounds),
        }
    }
}

/// Shared immutable base + tombstone set for O(1) differential picking updates when a few
/// features in a large layer change on a fixed camera (without cloning the base `LayerIndex`
/// while the previously presented frame still holds an `Arc` to it).
struct DeltaBase {
    base: Arc<LayerIndex>,
    tile_order: Vec<RenderTile>,
    tombstones: HashSet<(RenderTile, usize)>,
}

/// Immutable per-layer picking geometry. Buildings retain tile-space boxes
/// with this frame's camera. Other shapes are in output device pixels.
pub(crate) struct LayerIndex {
    pub(crate) style_layer: usize,
    info: LayerInfo,
    #[cfg(feature = "gpu-prototype")]
    buildings: Vec<extrusion::Placement>,
    /// Of features without tiles, instead of records.
    batch: Option<Box<crate::batch::BatchHits>>,
    records: Vec<Record>,
    shapes: Vec<Shape>,
    edges: Vec<[Point; 2]>,
    line_points: Vec<Point>,
    ground: Option<line::Ground>,
    /// It faces the camera, unlike what is on the picture of the ground.
    #[cfg(feature = "gpu-prototype")]
    upright: bool,
    /// Where each circle or label stands, if a building may hide it: the output pixel, and how large things look there.
    #[cfg(feature = "gpu-prototype")]
    stands: Vec<[f32; 3]>,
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
                    #[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
                    crate::LayerType::FillExtrusion => "fill-extrusion",
                    crate::LayerType::Fill => "fill",
                    crate::LayerType::Line => "line",
                    crate::LayerType::Circle => "circle",
                    crate::LayerType::Symbol => "symbol",
                    _ => unreachable!("unsupported query layer"),
                },
                source: layer.source().unwrap_or_default().to_owned(),
                source_layer: layer.source_layer().map(String::from),
            },
            #[cfg(feature = "gpu-prototype")]
            buildings: Vec::new(),
            batch: None,
            records: Vec::new(),
            shapes: Vec::new(),
            edges: Vec::new(),
            line_points: Vec::new(),
            ground: None,
            #[cfg(feature = "gpu-prototype")]
            upright: false,
            #[cfg(feature = "gpu-prototype")]
            stands: Vec::new(),
            masks: Vec::new(),
            cells: HashMap::default(),
            large: Vec::new(),
            delta: None,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        #[cfg(feature = "gpu-prototype")]
        if !self.buildings.is_empty() {
            return false;
        }
        self.batch.is_none() && self.records.is_empty() && self.delta.as_ref().is_none_or(|d| d.base.records.is_empty())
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
    #[cfg(feature = "gpu-prototype")]
    terrain: Option<extrusion::Terrain>,
    #[cfg(feature = "gpu-prototype")]
    drape: Option<crate::gpu::camera::Drape>,
    /// What the picture of the ground, in which the flat layers are, has more than the view on each side.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) ground_margin: [f64; 2],
    /// Whether buildings hide the circles and labels behind them, as never on the CPU, and how large things look where
    /// the next one stands.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) hides_marks: bool,
    #[cfg(feature = "gpu-prototype")]
    pub(crate) scale_there: f64,
    css: [f64; 2],
    identity: bool,
    clip: Bounds,
    layers: Vec<Arc<LayerIndex>>,
    building: Option<LayerIndex>,
    sources: HashMap<String, SourceSnapshot>,
    /// Collect vector layers in `skipped` instead of indexing them.
    pub(crate) defer: bool,
    skipped: Vec<usize>,
    deferred: Option<Arc<deferred::Deferred>>,
    // Device-pixel origin of the viewport in the deferred vector layers.
    // Symbols are always placed in the current viewport.
    vector_origin: [u32; 2],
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

    #[cfg(test)]
    pub(crate) fn test_layer(&self, id: &str) -> Option<&Arc<LayerIndex>> {
        self.layers.iter().find(|l| l.info.id == id)
    }

    pub(crate) fn set_clip(&mut self, clip: [usize; 4]) {
        self.clip = clip.map(|v| v as f64);
    }

    pub(crate) fn begin_layer(&mut self, layer: &Layer, clip: [usize; 4]) {
        self.finish();
        self.clip = clip.map(|v| v as f64);
        self.building = Some(LayerIndex::new(layer));
    }

    /// The hits of a layer whose features have no tiles.
    pub(crate) fn batch_layer(&mut self, layer: &Layer, clip: [usize; 4], hits: crate::batch::BatchHits) {
        self.begin_layer(layer, clip);
        self.active().batch = Some(Box::new(hits));
        self.finish();
    }

    /// The layer that was begun last is in pixels of the view and not in those of the picture of the ground.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn set_upright(&mut self) {
        if let Some(layer) = &mut self.building {
            layer.upright = true;
        }
    }

    /// By the position of each layer in the style.
    #[cfg(feature = "gpu-prototype")]
    #[cfg(feature = "cpu")]
    pub(crate) fn sort_layers(&mut self, order: &HashMap<&str, usize>) {
        self.layers.sort_by_key(|layer| order.get(layer.info.id.as_str()));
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

    /// Share the layers painted so far in paint order, including the last one.
    pub(crate) fn snapshot_prefix(&mut self) -> Vec<Arc<LayerIndex>> {
        self.finish();
        self.layers.clone()
    }

    pub(crate) fn attach_sources(&mut self, sources: HashMap<String, SourceSnapshot>) {
        self.sources = sources;
    }

    // Picking records follow draw order but skip layers without a query pass.
    // A layer's stable slot survives moves and can exceed the layer count after
    // removals. Align the two ordered lists before caching by draw position.
    pub(crate) fn snapshot_layers(&self, layers: &[Layer]) -> Vec<Option<Arc<LayerIndex>>> {
        debug_assert!(self.building.is_none());
        let mut records = self.layers.iter().peekable();
        let snapshot = layers
            .iter()
            .map(|layer| records.next_if(|record| record.style_layer == layer.index).map(Arc::clone))
            .collect();
        debug_assert!(records.next().is_none());
        snapshot
    }

    fn active(&mut self) -> &mut LayerIndex {
        self.building.as_mut().expect("active query layer")
    }

    pub(crate) fn circle(&mut self, circle: circle::Hit) {
        if circle.visible(self.clip) {
            #[cfg(feature = "gpu-prototype")]
            let center = circle.center();
            self.active().shapes.push(Shape::Circle(circle));
            #[cfg(feature = "gpu-prototype")]
            self.stand(center);
        }
    }

    pub(crate) fn finish_feature(&mut self, tf: &TileFeatures, f: &BucketFeature) {
        let wire = self.active().info.source_layer.is_some();
        self.finish_record(|shapes| Record::new(tf, f, wire, shapes));
    }

    fn finish_record(&mut self, record: impl FnOnce(std::ops::Range<usize>) -> Record) {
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
        layer.records.push(record(shapes));
    }

    fn geometry(&self, record: &Record) -> Option<Geometry> {
        let shape = match &record.shape {
            RecordShape::Tile(shape) => shape,
            RecordShape::Projected(row) => return Some(batch::geometry(row)),
        };
        let paths: Vec<Vec<Point>> = shape.input().paths().map(|p| p.collect()).collect();
        geometry_from_paths(record.feature.geometry_type?, &paths, record.tile.canonical, self.identity)
    }

    /// Query rendered features (default / `op: "rendered"`), loaded source features (`op: "source"`),
    /// or cluster inspection (`op: "clusterExpansionZoom" | "clusterChildren" | "clusterLeaves"`).
    pub fn query_json(&self, request: &str) -> Result<String, Error> {
        debug_assert!(self.building.is_none() && self.deferred.is_none());
        let json_error = |e: serde_json::Error| Error::Style(e.to_string());
        let q: J = serde_json::from_str(request).map_err(json_error)?;
        match q.get("op").and_then(J::as_str) {
            None | Some("rendered") => {}
            Some("source") => return self.query_source_value(&q),
            Some("clusterExpansionZoom") => return self.cluster_expansion_zoom_value(&q),
            Some("clusterChildren") => return self.cluster_children_value(&q),
            Some("clusterLeaves") => return self.cluster_leaves_value(&q),
            Some(other) => return Err(Error::Unsupported(format!("unknown query operation: {other}"))),
        }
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
        #[cfg(feature = "gpu-prototype")]
        let [r, b] = [r - 2. * self.ground_margin[0], b - 2. * self.ground_margin[1]];
        let x = |p: f64| l + p.clamp(0., w) * (r - l) / w;
        let y = |p: f64| t + p.clamp(0., h) * (b - t) / h;
        let bounds = [x(x0), y(y0), x(x1), y(y1)];
        let mut seen = HashSet::default();
        let mut output = Vec::new();
        let mut serializer = serde_json::Serializer::new(&mut output);
        let mut hits = serializer.serialize_seq(None).map_err(json_error)?;
        #[cfg(feature = "gpu-prototype")]
        let (nearest, ground_point) = if bounds[0] == bounds[2] && bounds[1] == bounds[3] {
            let (ground, map) = self.ground_at(bounds, [r * 0.5, b * 0.5]);
            (self.visible_building(bounds, ground), map)
        } else if self.drape.is_some() {
            return Err(Error::Unsupported("draped features require a point query".into()));
        } else {
            (None, None)
        };
        #[cfg(feature = "cpu-extrusion")]
        let cpu_hit = self.cpu_building(bounds);
        let order = self.layers.iter().enumerate().rev();
        // What stands on the terrain shows above all that is in the picture of the ground.
        #[cfg(feature = "gpu-prototype")]
        let on_ground = |layer: &LayerIndex| {
            self.drape.is_some()
                && layer.buildings.is_empty()
                && !layer.upright
                && matches!(layer.info.kind, "fill" | "line" | "circle" | "symbol")
        };
        #[cfg(feature = "gpu-prototype")]
        let order = order.clone().filter(|(_, l)| !on_ground(l)).chain(order.filter(|(_, l)| on_ground(l)));
        for (_i, layer) in order {
            if layer.is_empty() || layers.as_ref().is_some_and(|ids| !ids.contains(&layer.info.id.as_str())) {
                continue;
            }
            // Reuse the flat vector index only at the nearest visible surface.
            #[cfg(feature = "gpu-prototype")]
            let bounds = if on_ground(layer) {
                let Some([u, v]) = ground_point.filter(|_| nearest.is_none()) else { continue };
                [u, v, u, v]
            } else {
                bounds
            };
            if let Some(batch) = &layer.batch {
                batch.query(&layer.info, bounds, filter.as_ref(), |hit| {
                    hits.serialize_element(hit).map_err(json_error)
                })?;
                continue;
            }
            let origin = self.vector_origin;
            let (clip, bounds) = if origin == [0, 0] || layer.info.kind == "symbol" {
                (self.clip, bounds)
            } else {
                let shift = |rect: Bounds| std::array::from_fn(|i| rect[i] + f64::from(origin[i % 2]));
                (shift(self.clip), shift(bounds))
            };
            seen.clear();
            let mut emit_record = |info: &LayerInfo, record: &Record| -> Result<(), Error> {
                let tile = RenderTile { wrap: 0, ..record.tile };
                if !seen.insert((tile, record.index)) {
                    return Ok(());
                }
                if let Some(filter) = &filter {
                    let ctx = ex::EvalContext::at_zoom(tile.overscaled_z as f64).with_feature(&record.feature);
                    let accepted = match &record.shape {
                        RecordShape::Tile(shape) => {
                            let host = shape.input();
                            filter.evaluate_spatial(&ctx, &ex::spatial::SpatialRow::new(record.index, &host))
                        }
                        RecordShape::Projected(_) => {
                            if filter.dependencies().contains(D::GEOMETRY) {
                                return Err(Error::Unsupported(
                                    "a query filter that reads the geometry of untiled features".into(),
                                ));
                            }
                            filter.evaluate(&ctx)
                        }
                    };
                    if !accepted.is_truthy() {
                        return Ok(());
                    }
                }
                let t = tile.canonical;
                hits.serialize_element(&QueryHit {
                    layer: &info.id,
                    layer_type: info.kind,
                    source: &info.source,
                    properties: &record.feature.properties,
                    occurrence: (tile.overscaled_z, t.z, t.x, t.y, record.index),
                    source_layer: info.source_layer.as_deref(),
                    geometry: self.geometry(record),
                    id: record.id.as_ref().map(|id| match id {
                        FeatureId::Mvt(n) if *n > (1 << 53) - 1 => J::String(n.to_string()),
                        _ => id.to_value().to_json(),
                    }),
                })
                .map_err(json_error)
            };
            #[cfg(feature = "cpu-extrusion")]
            if layer.info.kind == "fill-extrusion"
                && !layer.records.is_empty()
                && bounds[0] == bounds[2]
                && bounds[1] == bounds[3]
            {
                if let Some((_, record)) = cpu_hit.filter(|&(i, _)| i == _i) {
                    emit_record(&layer.info, record)?;
                }
                continue;
            }
            #[cfg(feature = "gpu-prototype")]
            if !layer.buildings.is_empty() {
                if bounds[0] == bounds[2] && bounds[1] == bounds[3] {
                    if let Some((_, record)) = nearest.filter(|&(i, _)| i == _i) {
                        emit_record(&layer.info, record)?;
                    }
                } else {
                    for placement in layer.buildings.iter().rev() {
                        placement.query_box(bounds, |record| emit_record(&layer.info, record))?;
                    }
                }
                continue;
            }
            let mut emit = |src: &LayerIndex, id: usize| -> Result<(), Error> {
                let record = &src.records[id];
                let shows = cfg_select! {
                    feature = "gpu-prototype" => |i: usize| {
                        !self.hides_marks
                            || on_ground(layer)
                            || !src.stands.get(i).is_some_and(|&at| self.is_behind_building(at))
                    },
                    _ => |_: usize| true,
                };
                if record.shapes.clone().any(|i| src.shapes[i].intersects(src, clip, bounds) && shows(i)) {
                    emit_record(&src.info, record)?;
                }
                Ok(())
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

fn geometry_from_paths(
    geom_type: ex::GeometryType,
    paths: &[Vec<Point>],
    tile: crate::TileId,
    identity: bool,
) -> Option<Geometry> {
    let n = (1u64 << tile.z) as f64;
    let to_coords = |p: &[f64; 2]| {
        let x = (tile.x as f64 + p[0] / crate::render::EXTENT) / n;
        let y = (tile.y as f64 + p[1] / crate::render::EXTENT) / n;
        if identity { [180. * x - 90., 90. - 180. * y] } else { [360. * x - 180., crate::tile::mercator_lat(y)] }
    };
    let line = |path: &Vec<Point>| path.iter().map(to_coords).collect();
    Some(match geom_type {
        ex::GeometryType::Polygon => {
            let polygons = crate::render::classify_ring_indices(paths, usize::MAX);
            let polygon = |rings: &Vec<usize>| rings.iter().map(|&i| line(&paths[i])).collect();
            match polygons.as_slice() {
                [rings] => Geometry::Polygon(polygon(rings)),
                _ => Geometry::MultiPolygon(polygons.iter().map(polygon).collect()),
            }
        }
        ex::GeometryType::LineString => match paths {
            [path] => Geometry::LineString(line(path)),
            _ => Geometry::MultiLineString(paths.iter().map(line).collect()),
        },
        ex::GeometryType::Point => {
            let mut points = paths.iter().flatten().map(to_coords).peekable();
            match points.next() {
                Some(p) if points.peek().is_none() => Geometry::Point(p),
                first => Geometry::MultiPoint(first.into_iter().chain(points).collect()),
            }
        }
        _ => return None,
    })
}

/// Hits without the index of each feature in its tile, which an edit of other features leaves alone.
/// It must still tell the hits of a layer apart.
#[cfg(test)]
pub(crate) fn hits_without_index(hits: &str) -> Vec<serde_json::Value> {
    let mut hits: Vec<serde_json::Value> = serde_json::from_str(hits).unwrap();
    let mut seen = crate::hash::HashSet::default();
    for hit in &mut hits {
        assert!(seen.insert(format!("{} {}", hit["layer"], hit["occurrence"])), "the same hit twice");
        hit["occurrence"].as_array_mut().unwrap().pop();
    }
    hits
}

#[cfg(test)]
pub(crate) mod proptests;

#[cfg(test)]
mod spatial_tests {
    use crate::{Renderer, View};
    use serde_json::{Value, json};

    #[test]
    fn projected_hits_use_the_output_css_viewport() {
        use crate::{projection::test_crs, reproject::ProjectedView};

        let style = json!({
            "version":8,
            "sources":{"s":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
            "layers":[{"id":"bottom","type":"circle","source":"s"},{"id":"top","type":"circle","source":"s"}]
        });
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
        r.enable_feature_queries();
        r.set_projected_view(&ProjectedView {
            projjson: test_crs::projected("Equal Earth", test_crs::WGS84, &[]),
            bbox: [-300000., -225000., 100000., 75000.],
            width: 200,
            height: 150,
            pixel_ratio: 1.5,
            margin: 4,
            bearing: 0.,
            tiled: false,
        })
        .unwrap();
        let rgba = r.render().unwrap();
        // The origin is three quarters across and one quarter down the output.
        assert_ne!(rgba[(56 * 300 + 225) * 4 + 3], 0);
        let index = r.take_feature_index().unwrap();
        let hits = index.query_json(r#"{"bounds":[150,37.5,150,37.5]}"#).unwrap();
        let hits: Vec<Value> = serde_json::from_str(&hits).unwrap();
        assert_eq!(hits.iter().map(|h| &h["layer"]).collect::<Vec<_>>(), ["top", "bottom"]);
        assert_eq!(index.query_json(r#"{"bounds":[225,56,225,56]}"#).unwrap(), "[]");
    }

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
}
