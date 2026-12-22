//! Immutable picking data, detached from the renderer and the tile cache.
use crate::{
    Error, HashMap, J, LayerRequirements, PropertyKeys, RenderTile, Renderer, ScreenCamera,
    expression::{self as ex, analysis::Dependencies as D},
    hash::HashSet,
    mvt::FeatureId,
    render::{BucketFeature, Ctx},
    style::Layer,
};
use serde_json::json;
use std::rc::Rc;

// Opt in before decoding. A query can read attributes unused by any style expression.
pub(super) fn retain_properties(reqs: &mut Rc<HashMap<String, LayerRequirements>>) -> bool {
    if !reqs.values().any(|r| r.circles && r.keys != PropertyKeys::All) {
        return false;
    }
    for req in Rc::make_mut(reqs).values_mut().filter(|r| r.circles) {
        req.keys = PropertyKeys::All;
    }
    true
}

impl Renderer {
    /// Collect circle hits on subsequent style-camera draws. Call before `needs`.
    pub fn enable_feature_queries(&mut self) {
        if self.queries_enabled {
            return;
        }
        self.queries_enabled = true;
        self.invalidate_frame();
        for src in self.sources.values_mut() {
            if !src.all_layers && retain_properties(&mut src.requirements) {
                src.tiles.clear();
                src.other_density.clear();
                src.vector_layers.get_mut().clear();
                src.slice_last_used.get_mut().clear();
                src.buckets.get_mut().clear();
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

struct LayerInfo {
    id: String,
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
}

impl Circle {
    fn intersects(&self, [left, top, right, bottom]: Bounds) -> bool {
        let [x, y] = self.center;
        let dx = x - x.clamp(left, right);
        let dy = y - y.clamp(top, bottom);
        dx * dx + dy * dy <= self.radius * self.radius
    }
}

/// A single draw's circle geometry in output device pixels, in paint order.
/// Only matching attributes cross the host boundary.
#[derive(Default)]
pub struct FeatureIndex {
    css: [f64; 2],
    clip: Bounds,
    layers: Vec<LayerInfo>,
    records: Vec<Record>,
    circles: Vec<Circle>,
    cells: HashMap<(u32, u32), Vec<usize>>,
    large: Vec<usize>,
}

fn cells(bounds: Bounds) -> [u32; 4] {
    bounds.map(|v| (v / 64.) as u32)
}

impl FeatureIndex {
    pub(crate) fn new(camera: Option<ScreenCamera>) -> Self {
        let css = camera.map_or([0.; 2], |c| [c.view.width as f64, c.view.height as f64]);
        Self { css, ..Self::default() }
    }

    pub(crate) fn begin_layer(&mut self, layer: &Layer, clip: [usize; 4]) {
        self.clip = clip.map(|v| v as f64);
        self.layers.push(LayerInfo {
            id: layer.id().to_owned(),
            source: layer.source().unwrap_or_default().to_owned(),
            source_layer: layer.source_layer().map(String::from),
        });
    }

    pub(crate) fn circle(&mut self, center: [f64; 2], radius: f64) {
        let circle = Circle { center, radius };
        if radius > 0. && radius.is_finite() && circle.intersects(self.clip) {
            self.circles.push(circle);
        }
    }

    pub(crate) fn finish_feature(&mut self, tile: RenderTile, f: &BucketFeature) {
        let start = self.records.last().map_or(0, |r| r.shapes.end);
        let shapes = start..self.circles.len();
        if shapes.is_empty() {
            return;
        }
        let id = self.records.len();
        // Cap cell references even for very large strokes and multipoints.
        let mut remaining = 64;
        for c in &self.circles[shapes.clone()] {
            let [x, y] = c.center;
            let r = c.radius;
            let [x0, y0, x1, y1] = cells([x - r, y - r, x + r, y + r]);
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
        let mut feature = f.feature.clone();
        if feature.geometry().is_none() {
            feature = feature.with_geometry(f.geometry.clone());
        }
        self.records.push(Record {
            layer: self.layers.len() - 1,
            tile,
            index: f.index,
            id: f.id.clone(),
            feature,
            shapes,
        });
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
                || !self.circles[record.shapes.clone()].iter().any(|c| c.intersects(bounds))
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
                "layer": layer.id, "source": layer.source, "properties": properties,
                "occurrence": [tile.overscaled_z,t.z,t.x,t.y,record.index],
            });
            if let Some(name) = &layer.source_layer {
                hit["sourceLayer"] = json!(name);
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
