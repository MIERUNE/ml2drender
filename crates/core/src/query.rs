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
use serde_json::json;
use std::rc::Rc;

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
                src.tiles.clear();
                src.other_density.clear();
                src.vector_layers.get_mut().clear();
                src.slice_last_used.get_mut().clear();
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
    layer: usize,
    tile: RenderTile,
    index: usize,
    id: Option<FeatureId>,
    feature: ex::Feature,
    shapes: std::ops::Range<usize>,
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

    fn intersects(&self, index: &FeatureIndex, bounds: Bounds) -> bool {
        match self {
            Self::Circle(circle) => circle.intersects(bounds),
            Self::Fill(polygon) => polygon.intersects(index, bounds),
            Self::Line(line) => line.intersects(index, bounds),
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
    let mut polygon: Vec<[f64; 4]> = (0..3).map(|i| [p[i][0], p[i][1], uv[i][0] as f64, uv[i][1] as f64]).collect();
    let mut clipped = Vec::new();
    for (i, edge) in bounds.into_iter().enumerate() {
        let axis = i % 2;
        let inside = |v: [f64; 4]| if i < 2 { v[axis] >= edge } else { v[axis] <= edge };
        let Some(mut a) = polygon.last().copied() else { return false };
        for &b in &polygon {
            if inside(a) != inside(b) {
                let t = (edge - a[axis]) / (b[axis] - a[axis]);
                clipped.push(std::array::from_fn(|k| a[k] + t * (b[k] - a[k])));
            }
            if inside(b) {
                clipped.push(b);
            }
            a = b;
        }
        std::mem::swap(&mut polygon, &mut clipped);
        clipped.clear();
    }
    polygon.iter().zip(polygon.iter().cycle().skip(1)).any(|(a, b)| {
        let (u, v) = (a[2], a[3]);
        let (du, dv) = (b[2] - u, b[3] - v);
        let len2 = du * du + dv * dv;
        let t = if len2 == 0. { 0. } else { (-(u * du + v * dv) / len2).clamp(0., 1.) };
        (u + t * du).powi(2) + (v + t * dv).powi(2) < 1.
    })
}

/// A single draw's geometry in output device pixels, in paint order.
/// Only matching attributes cross the host boundary.
#[derive(Default)]
pub struct FeatureIndex {
    css: [f64; 2],
    identity: bool,
    clip: Bounds,
    layers: Vec<LayerInfo>,
    records: Vec<Record>,
    shapes: Vec<Shape>,
    edges: Vec<[Point; 2]>,
    line_points: Vec<Point>,
    masks: Vec<crate::render::raster::Mask>,
    cells: HashMap<(u32, u32), Vec<usize>>,
    large: Vec<usize>,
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

    pub(crate) fn begin_layer(&mut self, layer: &Layer, clip: [usize; 4]) {
        self.clip = clip.map(|v| v as f64);
        self.layers.push(LayerInfo {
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
        });
    }

    pub(crate) fn circle(&mut self, center: [f64; 2], radius: f64) {
        let circle = Circle { center, radius, grid: None };
        if radius > 0. && radius.is_finite() && circle.intersects(self.clip) {
            self.shapes.push(Shape::Circle(circle));
        }
    }

    pub(crate) fn globe_circle(&mut self, center: [f64; 2], grid: CircleGrid) {
        let radius =
            grid.iter().flatten().flatten().map(|p| (p[0] - center[0]).hypot(p[1] - center[1])).fold(0., f64::max);
        let circle = Circle { center, radius, grid: Some(Box::new(grid)) };
        if radius > 0. && circle.intersects(self.clip) {
            self.shapes.push(Shape::Circle(circle));
        }
    }

    pub(crate) fn finish_feature(&mut self, tf: &TileFeatures, f: &mut BucketFeature) {
        let start = self.records.last().map_or(0, |r| r.shapes.end);
        let shapes = start..self.shapes.len();
        if shapes.is_empty() {
            return;
        }
        let id = self.records.len();
        // Cap cell references even for very large strokes and multipoints.
        let mut remaining = 64;
        for shape in &self.shapes[shapes.clone()] {
            let [x0, y0, x1, y1] = cells(shape.bounds());
            let count = (1 + u64::from(x1 - x0)).saturating_mul(1 + u64::from(y1 - y0));
            if count > remaining {
                self.large.push(id);
                break;
            }
            remaining -= count;
            for y in y0..=y1 {
                for x in x0..=x1 {
                    self.cells.entry((x, y)).or_default().push(id);
                }
            }
        }
        // The temporary draw bucket is finished with this feature. Move its
        // tile coordinates and shared properties into the index.
        let mut feature = std::mem::take(&mut f.feature);
        // As in GL JS, the MVT query filter sees the wire ID even when
        // the returned feature uses a promoted ID for feature-state.
        if self.layers.last().is_some_and(|layer| layer.source_layer.is_some()) {
            feature.id = tf.layer.features[f.index].id.as_ref().map(FeatureId::to_value);
        }
        if feature.geometry().is_none() {
            feature = feature.with_geometry(std::mem::take(&mut f.geometry));
        }
        self.records.push(Record {
            layer: self.layers.len() - 1,
            tile: tf.tile,
            index: f.index,
            id: f.id.take(),
            feature,
            shapes,
        });
    }

    fn geometry(&self, record: &Record) -> Option<J> {
        let paths = record.feature.geometry()?;
        let tile = record.tile.canonical;
        let n = (1u64 << tile.z) as f64;
        let to_coords = |p: &[f64; 2]| {
            let x = (tile.x as f64 + p[0] / crate::render::EXTENT) / n;
            let y = (tile.y as f64 + p[1] / crate::render::EXTENT) / n;
            if self.identity {
                [180. * x - 90., 90. - 180. * y]
            } else {
                [360. * x - 180., crate::tile::mercator_lat(y)]
            }
        };
        if record.feature.geometry_type == Some(ex::GeometryType::Polygon) {
            let mut polygons: Vec<Vec<Vec<_>>> = crate::render::classify_ring_indices(paths, usize::MAX)
                .into_iter()
                .map(|polygon| polygon.into_iter().map(|i| paths[i].iter().map(to_coords).collect()).collect())
                .collect();
            return Some(if polygons.len() == 1 {
                json!({"type":"Polygon", "coordinates":polygons.pop().unwrap()})
            } else {
                json!({"type":"MultiPolygon", "coordinates":polygons})
            });
        }
        if record.feature.geometry_type == Some(ex::GeometryType::LineString) {
            let mut lines: Vec<Vec<_>> = paths.iter().map(|path| path.iter().map(to_coords).collect()).collect();
            return Some(if lines.len() == 1 {
                json!({"type":"LineString", "coordinates":lines.pop().unwrap()})
            } else {
                json!({"type":"MultiLineString", "coordinates":lines})
            });
        }
        if record.feature.geometry_type != Some(ex::GeometryType::Point) {
            return None;
        }
        let coords: Vec<_> = paths.iter().flatten().map(to_coords).collect();
        Some(match coords.as_slice() {
            [p] => json!({"type":"Point", "coordinates":p}),
            _ => json!({"type":"MultiPoint", "coordinates":coords}),
        })
    }

    fn candidates(&self, bounds: Bounds) -> Vec<usize> {
        let [x0, y0, x1, y1] = cells(bounds);
        if u64::from(x1 - x0 + 1) * u64::from(y1 - y0 + 1) >= self.cells.len() as u64 {
            return (0..self.records.len()).collect();
        }
        let mut ids = self.large.clone();
        for y in y0..=y1 {
            for x in x0..=x1 {
                if let Some(cell) = self.cells.get(&(x, y)) {
                    ids.extend_from_slice(cell);
                }
            }
        }
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// Query a CSS rectangle `bounds: [left, top, right, bottom]` with optional
    /// `layers` and a style `filter`. A point is a zero-area rectangle.
    pub fn query_json(&self, request: &str) -> Result<String, Error> {
        let q: J = serde_json::from_str(request).map_err(|e| Error::Style(e.to_string()))?;
        let [x0, y0, x1, y1]: Bounds = serde_json::from_value(q["bounds"].clone())
            .map_err(|_| Error::Style("expected four finite query bounds".into()))?;
        let layers = q
            .get("layers")
            .map(|v| serde_json::from_value::<Vec<String>>(v.clone()))
            .transpose()
            .map_err(|e| Error::Style(e.to_string()))?;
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
        if self.records.is_empty() || w <= 0. || h <= 0. || x0.max(0.) > x1.min(w) || y0.max(0.) > y1.min(h) {
            return Ok("[]".into());
        }
        let x = |p: f64| l + p.clamp(0., w) * (r - l) / w;
        let y = |p: f64| t + p.clamp(0., h) * (b - t) / h;
        let bounds = [x(x0), y(y0), x(x1), y(y1)];
        let mut seen = HashSet::default();
        let mut hits = Vec::new();
        for id in self.candidates(bounds).into_iter().rev() {
            let record = &self.records[id];
            let layer = &self.layers[record.layer];
            if layers.as_ref().is_some_and(|ids| !ids.contains(&layer.id))
                || !self.shapes[record.shapes.clone()].iter().any(|shape| shape.intersects(self, bounds))
            {
                continue;
            }
            let tile = RenderTile { wrap: 0, ..record.tile };
            if !seen.insert((record.layer, tile, record.index)) {
                continue;
            }
            if let Some(filter) = &filter {
                let ctx = ex::EvalContext::at_zoom(tile.overscaled_z as f64)
                    .with_feature(&record.feature)
                    .with_canonical(Ctx::canonical(&tile));
                if !filter.evaluate(&ctx).is_truthy() {
                    continue;
                }
            }
            let properties = record
                .feature
                .properties
                .to_object()
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_json()))
                .collect::<serde_json::Map<_, _>>();
            let t = tile.canonical;
            let mut hit = json!({
                "layer": layer.id, "layerType": layer.kind, "source": layer.source, "properties": properties,
                "occurrence": [tile.overscaled_z,t.z,t.x,t.y,record.index],
            });
            if let Some(name) = &layer.source_layer {
                hit["sourceLayer"] = json!(name);
            }
            if let Some(geometry) = self.geometry(record) {
                hit["geometry"] = geometry;
            }
            if let Some(id) = &record.id {
                hit["id"] = match id {
                    FeatureId::Mvt(n) if *n > (1 << 53) - 1 => json!(n.to_string()),
                    _ => id.to_value().to_json(),
                };
            }
            hits.push(hit);
        }
        Ok(J::Array(hits).to_string())
    }
}
