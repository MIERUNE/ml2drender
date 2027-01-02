//! GeoJSON source tiling, ported from `@maplibre/geojson-vt` (convert, simplify, clip,
//! wrap, tile, transform) with MapLibre's options (extent 8192, buffer/tolerance scaled by 16).

use crate::expression::{Object, Properties, Value};
use crate::mvt::{Feature, GeomType, Geometry, Layer};
use serde_json::Value as J;
use std::borrow::Cow;
use std::rc::Rc;
use std::sync::Arc;

/// Whether `name` is the `type` of a GeoJSON object.
pub(crate) fn is_type(name: &str) -> bool {
    matches!(
        name,
        "FeatureCollection"
            | "Feature"
            | "Point"
            | "MultiPoint"
            | "LineString"
            | "MultiLineString"
            | "Polygon"
            | "MultiPolygon"
            | "GeometryCollection"
    )
}

mod stream;
pub(crate) use stream::{Builder, Count, Features, Rows};
mod updates;
pub(super) use updates::{Dirty, Update};

pub const EXTENT: f64 = 8192.0;
pub const CLIP_START: &str = "geojsonvt_clip_start";
pub const CLIP_END: &str = "geojsonvt_clip_end";

/// Units for the optional third coordinate of a GeoJSON line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum HeightMode {
    #[default]
    None,
    Ground,
    Absolute,
}

impl HeightMode {
    pub(crate) fn read(source: &J) -> Self {
        match source.get("heightMode").and_then(J::as_str) {
            Some("ground") => Self::Ground,
            Some("absolute") => Self::Absolute,
            _ => Self::None,
        }
    }
}

/// A line or ring: `[x, y, importance]` in unit mercator space, plus metrics.
/// Elevated lines retain all their vertices, including vertical bends that
/// would disappear under 2D simplification. Their third slot holds meters.
#[derive(Debug, Clone)]
struct Slice {
    elevated: bool,
    points: Vec<[f64; 3]>,
    /// Length (lines) or absolute area (rings) in unit space.
    size: f64,
    /// Distance along the original line where this slice starts/ends (line metrics).
    start: f64,
    end: f64,
}

#[derive(Debug, Clone)]
enum Geom {
    Point([f64; 2]),
    Points(Vec<[f64; 3]>),
    Lines(Vec<Slice>),
    /// Polygons, each a list of rings (outer first).
    Polygons(Vec<Vec<Slice>>),
}

#[derive(Debug, Clone)]
struct GFeature {
    // Several geometries and wrapped copies can share one collection position.
    row: usize,
    id: Option<Value>,
    geom: Geom,
    props: Arc<Object>,
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
}

#[derive(Clone)]
pub struct Options {
    pub maxzoom: u8,
    /// In tile units (extent 8192).
    pub buffer: f64,
    pub tolerance: f64,
    pub generate_id: bool,
    pub promote_id: Option<String>,
    // A layer-keyed override applies only when the property exists.
    pub layer_promote_id: Option<String>,
    pub line_metrics: bool,
    pub(crate) height_mode: HeightMode,
    /// `cluster: true`: point clustering instead of tiling.
    pub cluster: Option<crate::supercluster::Options>,
    /// True for the built-in `identity` projection (`[-90..90]×[-90..90]`, no wrapping).
    pub identity: bool,
}

impl Options {
    fn sq_tolerance(&self) -> f64 {
        (self.tolerance / ((1u64 << self.maxzoom) as f64 * EXTENT)).powi(2)
    }
}

type Parts = [Vec<GFeature>; 3];

/// `[min_x, min_y, -max_x, -max_y]` rounded down, so that one comparison per lane rejects a feature
/// without reading it. The exact test follows in `TileClip::emit`.
#[derive(Clone, Copy)]
struct Bounds([f32; 4]);

fn round_down(v: f64) -> f32 {
    let f = v as f32;
    if f as f64 > v { f.next_down() } else { f }
}

const BOUNDS_CHUNK: usize = 64;

impl Bounds {
    fn new(f: &GFeature) -> Self {
        Self([f.min_x, f.min_y, -f.max_x, -f.max_y].map(round_down))
    }

    #[inline]
    fn union(self, other: Self) -> Self {
        Self([
            self.0[0].min(other.0[0]),
            self.0[1].min(other.0[1]),
            self.0[2].min(other.0[2]),
            self.0[3].min(other.0[3]),
        ])
    }

    #[inline]
    fn touches(self, limit: [f32; 4]) -> bool {
        (self.0[0] <= limit[0]) & (self.0[1] <= limit[1]) & (self.0[2] <= limit[2]) & (self.0[3] <= limit[3])
    }
}

#[derive(Clone)]
pub struct GeoJsonIndex {
    features: Rc<Parts>,
    bounds: Rc<[Vec<Bounds>; 3]>,
    chunks: Rc<[Vec<Bounds>; 3]>,
    options: Options,
    cluster: Option<Arc<crate::supercluster::ClusterIndex>>,
    // Only features with no center-world geometry need a separately retained ID.
    hidden: Option<Rc<Vec<(usize, updates::Id)>>>,
    edits: Option<Box<updates::Rows>>,
}

fn project_x(lng: f64) -> f64 {
    lng / 360.0 + 0.5
}

fn project_y(lat: f64) -> f64 {
    let sin = (lat * std::f64::consts::PI / 180.0).sin();
    let y = 0.5 - 0.25 * ((1.0 + sin) / (1.0 - sin)).ln() / std::f64::consts::PI;
    y.clamp(0.0, 1.0)
}

fn simplify(coords: &mut [[f64; 3]], first: usize, last: usize, sq_tolerance: f64) {
    let mut stack = vec![(first, last)];
    while let Some((first, last)) = stack.pop() {
        let mut max_sq = sq_tolerance;
        let mid = first + ((last - first) >> 1);
        let mut min_pos_to_mid = last - first;
        let mut index = None;
        let ([ax, ay, _], [bx, by, _]) = (coords[first], coords[last]);
        for i in first + 1..last {
            let d = sq_seg_dist(coords[i][0], coords[i][1], ax, ay, bx, by);
            if d > max_sq {
                index = Some(i);
                max_sq = d;
            } else if d == max_sq {
                let pos = i.abs_diff(mid);
                if pos < min_pos_to_mid {
                    index = Some(i);
                    min_pos_to_mid = pos;
                }
            }
        }
        if max_sq > sq_tolerance
            && let Some(index) = index
        {
            coords[index][2] = max_sq;
            if index - first > 1 {
                stack.push((first, index));
            }
            if last - index > 1 {
                stack.push((index, last));
            }
        }
    }
}

fn sq_seg_dist(px: f64, py: f64, mut x: f64, mut y: f64, bx: f64, by: f64) -> f64 {
    let (mut dx, mut dy) = (bx - x, by - y);
    if dx != 0.0 || dy != 0.0 {
        let t = ((px - x) * dx + (py - y) * dy) / (dx * dx + dy * dy);
        if t > 1.0 {
            x = bx;
            y = by;
        } else if t > 0.0 {
            x += dx * t;
            y += dy * t;
        }
    }
    dx = px - x;
    dy = py - y;
    dx * dx + dy * dy
}

fn position(v: &J) -> Option<[f64; 2]> {
    Some([v.get(0)?.as_f64()?, v.get(1)?.as_f64()?])
}

// Borrow the same geometry fields from a JSON tree or a streamed feature.
struct GeometryRef<'a> {
    kind: Option<&'a str>,
    data: &'a J,
}

impl<'a> GeometryRef<'a> {
    fn read(g: &'a J) -> Self {
        let kind = g["type"].as_str();
        let data = if kind == Some("GeometryCollection") { &g["geometries"] } else { &g["coordinates"] };
        Self { kind, data }
    }

    fn valid(self) -> bool {
        fn coordinates(value: &J, depth: u8) -> bool {
            if depth == 0 {
                return position(value).is_some();
            }
            value.as_array().is_some_and(|items| items.iter().all(|v| coordinates(v, depth - 1)))
        }
        let depth = match self.kind {
            Some("Point") => 0,
            Some("LineString" | "MultiPoint") => 1,
            Some("Polygon" | "MultiLineString") => 2,
            Some("MultiPolygon") => 3,
            Some("GeometryCollection") => {
                return self.data.as_array().is_some_and(|items| items.iter().all(|g| GeometryRef::read(g).valid()));
            }
            _ => return false,
        };
        coordinates(self.data, depth)
    }
}

/// Check the structure the tiler consumes before replacing a working source.
/// The full style parser is lenient and can otherwise turn malformed data into
/// an empty index. The patch has already passed serde_json's nesting limit.
pub(crate) fn valid_update(data: &J) -> bool {
    fn feature(f: &J) -> bool {
        f["type"] == "Feature"
            && (f["properties"].is_null() || f["properties"].is_object())
            && f.get("geometry").is_some_and(|g| g.is_null() || GeometryRef::read(g).valid())
    }
    match data["type"].as_str() {
        Some("FeatureCollection") => data["features"].as_array().is_some_and(|items| items.iter().all(feature)),
        Some("Feature") => feature(data),
        _ => GeometryRef::read(data).valid(),
    }
}

fn convert_line(ring: &J, sq_tolerance: f64, is_polygon: bool, options: &Options) -> Option<Slice> {
    let identity = options.identity;
    let elevated = options.height_mode != HeightMode::None;
    let ring = ring.as_array()?;
    let mut points = Vec::with_capacity(ring.len());
    let mut size = 0.0;
    let (mut x0, mut y0) = (0.0, 0.0);
    for (j, p) in ring.iter().enumerate() {
        let [lng, lat] = position(p)?;
        let (x, y) = if identity {
            (crate::tile::identity_x(lng), crate::tile::identity_y(lat))
        } else {
            (project_x(lng), project_y(lat))
        };
        let height = if elevated { p.get(2).and_then(J::as_f64).unwrap_or(0.) } else { 0. };
        points.push([x, y, height]);
        if j > 0 {
            size += if is_polygon { (x0 * y - x * y0) / 2.0 } else { ((x - x0).powi(2) + (y - y0).powi(2)).sqrt() };
        }
        x0 = x;
        y0 = y;
    }
    if points.is_empty() {
        return None;
    }
    if !elevated {
        let last = points.len() - 1;
        points[0][2] = 1.0;
        if sq_tolerance > 0.0 && last > 1 {
            simplify(&mut points, 0, last, sq_tolerance);
        }
        points[last][2] = 1.0;
    }
    Some(Slice { elevated, points, size: size.abs(), start: 0.0, end: size.abs() })
}

impl GeoJsonIndex {
    pub fn new(data: &J, mut options: Options) -> GeoJsonIndex {
        options.maxzoom = options.maxzoom.min(crate::tile::MAX_TILE_ZOOM);
        let sq_tolerance = options.sq_tolerance();
        let mut features = match data["type"].as_str() {
            Some("FeatureCollection") => Vec::with_capacity(data["features"].as_array().map_or(0, Vec::len)),
            Some(_) => Vec::with_capacity(1),
            None => Vec::new(),
        };
        let mut add = |f: &J, geometry: &J, index: usize| {
            convert_feature(&mut features, f, geometry, index, sq_tolerance, &options);
        };
        match data["type"].as_str() {
            Some("FeatureCollection") => {
                for (i, f) in data["features"].as_array().into_iter().flatten().enumerate() {
                    add(f, &f["geometry"], i);
                }
            }
            Some("Feature") => add(data, &data["geometry"], 0),
            Some(_) => add(&J::Null, data, 0),
            None => {}
        }
        Self::from_features(features, options)
    }

    /// Index a downloaded document, and whether it has a GeoJSON type. The features of a
    /// collection that `keep` accepts are converted one at a time, because the JSON tree of a
    /// whole collection takes many times the memory of the document. `None` if it is not JSON.
    pub(crate) fn read(
        bytes: &[u8],
        mut options: Options,
        keep: &mut dyn FnMut(&J) -> bool,
    ) -> Option<(GeoJsonIndex, bool)> {
        options.maxzoom = options.maxzoom.min(crate::tile::MAX_TILE_ZOOM);
        let mut features = Vec::new();
        let mut json = serde_json::Deserializer::from_slice(bytes);
        let seed = stream::Document { features: &mut features, options: &options, keep: &mut *keep };
        // Documents of another shape take the general path, which also finds the syntax errors.
        let rest = serde_core::de::DeserializeSeed::deserialize(seed, &mut json).and_then(|rest| {
            json.end()?;
            Ok(rest)
        });
        match rest {
            Ok(rest) if rest["type"] == "FeatureCollection" => {
                features.shrink_to_fit();
                Some((Self::from_features(features, options), true))
            }
            Ok(rest) => {
                drop(features);
                let known = rest["type"].as_str().is_some_and(is_type);
                Some((Self::new(&rest, options), known))
            }
            Err(_) => {
                drop(features);
                let mut data: J = serde_json::from_slice(bytes).ok()?;
                if data["type"] == "FeatureCollection"
                    && let Some(features) = data.get_mut("features").and_then(J::as_array_mut)
                {
                    features.retain(keep);
                }
                let known = data["type"].as_str().is_some_and(is_type);
                Some((Self::new(&data, options), known))
            }
        }
    }

    fn from_features(features: Vec<GFeature>, mut options: Options) -> GeoJsonIndex {
        let mut features = wrap(features, &options);
        let cluster = options.cluster.take().map(|o| {
            // geojson-vt's `isClustered`. The identity square includes all four edges.
            // Mercator keeps one copy per point since `getTile` wraps at the antimeridian.
            let is_clustered = |x, y| {
                if o.identity { (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) } else { (0.0..1.0).contains(&x) }
            };
            // The cluster index serves all future tiles, including unclustered leaves.
            let mut points = Vec::new();
            for f in std::mem::take(&mut features).into_iter().flatten() {
                match f.geom {
                    Geom::Point([x, y]) if is_clustered(x, y) => {
                        points.push(crate::supercluster::Point { id: f.id, xy: [x, y], props: f.props });
                    }
                    Geom::Points(ps) => {
                        for [x, y, _] in ps {
                            if is_clustered(x, y) {
                                points.push(crate::supercluster::Point {
                                    id: f.id.clone(),
                                    xy: [x, y],
                                    props: f.props.clone(),
                                });
                            }
                        }
                    }
                    _ => continue,
                }
            }
            Arc::new(crate::supercluster::ClusterIndex::new(points, o))
        });
        let bounds: [Vec<Bounds>; 3] = std::array::from_fn(|i| features[i].iter().map(Bounds::new).collect());
        let chunks = Rc::new(std::array::from_fn(|i| {
            bounds[i]
                .chunks(BOUNDS_CHUNK)
                .map(|chunk| chunk.iter().copied().reduce(Bounds::union).expect("nonempty chunk"))
                .collect()
        }));
        GeoJsonIndex {
            features: Rc::new(features),
            bounds: Rc::new(bounds),
            chunks,
            options,
            cluster,
            hidden: None,
            edits: None,
        }
    }

    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn height_mode(&self) -> HeightMode {
        self.options.height_mode
    }

    pub fn maxzoom(&self) -> u8 {
        self.options.maxzoom
    }

    pub(crate) fn cluster(&self) -> Option<Arc<crate::supercluster::ClusterIndex>> {
        self.cluster.as_ref().map(Arc::clone)
    }

    /// The tile `z/x/y` as a single vector tile layer with extent 8192.
    pub fn tile(&self, z: u8, x: u32, y: u32) -> Layer {
        if let Some(c) = &self.cluster {
            let mut layer = c.tile(z, x, y);
            // Clustering may generate new IDs. Apply promotion after that step,
            // keeping the cluster ID when the requested property is absent.
            if let Some(key) = self.options.promote_id.as_ref().or(self.options.layer_promote_id.as_ref()) {
                for feature in &mut layer.features {
                    if let Some(value) = feature.properties.get(key) {
                        feature.id = Some(promoted_id(value.to_value()).into());
                    }
                }
            }
            return layer;
        }
        let clip = TileClip::new(z, x, y, &self.options);
        let mut scratch = ClipScratch::default();
        let mut features = Vec::new();
        self.visit(&clip, |_, source| clip.emit(source, &mut scratch, |f| features.push(f)));
        Layer { name: String::new(), extent: EXTENT as u32, features }
    }

    /// Visit an unchanged slice of `self.features[world]` starting at `start`, skipping whole
    /// `BOUNDS_CHUNK` blocks whose union bounds lie outside `limit`.
    fn visit_unchanged<F: FnMut(usize, &GFeature)>(
        &self,
        world: usize,
        start: usize,
        run: &[GFeature],
        limit: [f32; 4],
        f: &mut F,
    ) {
        let bounds = &self.bounds[world][start..start + run.len()];
        let chunks = &self.chunks[world];
        let mut pos = 0usize;
        let len = run.len();
        let rem = start % BOUNDS_CHUNK;
        if rem != 0 {
            let lead = (BOUNDS_CHUNK - rem).min(len);
            if chunks[start / BOUNDS_CHUNK].touches(limit) {
                for (source, &b) in run[..lead].iter().zip(&bounds[..lead]) {
                    if b.touches(limit) {
                        f(world, source);
                    }
                }
            }
            pos = lead;
        }
        while pos < len {
            let end = (pos + BOUNDS_CHUNK).min(len);
            if chunks[(start + pos) / BOUNDS_CHUNK].touches(limit) {
                for (source, &b) in run[pos..end].iter().zip(&bounds[pos..end]) {
                    if b.touches(limit) {
                        f(world, source);
                    }
                }
            }
            pos = end;
        }
    }

    /// Visit the features whose bounds may touch the tile, in drawing order.
    fn visit(&self, clip: &TileClip, mut f: impl FnMut(usize, &GFeature)) {
        let Some(rows) = &self.edits else { return self.visit_original(clip, f) };
        let limit = clip.limit();
        for (world, start, run) in rows.runs(&self.features) {
            match start {
                Some(start) => self.visit_unchanged(world, start, run, limit, &mut f),
                None => run.iter().for_each(|source| f(world, source)),
            }
        }
    }

    /// Like `visit`, but without the edits.
    fn visit_original(&self, clip: &TileClip, mut f: impl FnMut(usize, &GFeature)) {
        for (world, run) in self.features.iter().enumerate() {
            if !run.is_empty() {
                self.visit_unchanged(world, 0, run, clip.limit(), &mut f);
            }
        }
    }

    /// The `(world, row)` ordinals of a tile that was made before the first edit, and that no edit has touched
    /// until now. Only features that an edit has touched can differ from the original ones in such a tile.
    pub(crate) fn original_rows(&self, tile: crate::tile::TileId) -> Vec<(u8, usize)> {
        let clip = TileClip::new(tile.z, tile.x, tile.y, &self.options);
        let mut scratch = ClipScratch::default();
        let mut ordinals = Vec::new();
        self.visit_original(&clip, |world, source| {
            clip.emit(source, &mut scratch, |_| ordinals.push((world as u8, source.row)));
        });
        ordinals
    }

    /// The tile `z/x/y` as a single vector tile layer with extent 8192, plus an optional
    /// per-feature `(world, row)` ordinal table when edits are active on a large non-clustered tile
    /// (enabling O(log N) in-place tile patching on subsequent `update_geojson` calls without
    /// adding any allocation to cold or small renders). An edit gets those of older tiles from `original_rows`.
    pub(crate) fn tile_with_rows(&self, z: u8, x: u32, y: u32) -> (Layer, Option<Vec<(u8, usize)>>) {
        if self.cluster.is_none() && !self.options.line_metrics && self.edits.is_some() {
            let clip = TileClip::new(z, x, y, &self.options);
            let mut scratch = ClipScratch::default();
            let mut ordinals = Vec::new();
            let mut features = Vec::new();
            self.visit(&clip, |world, source| {
                clip.emit(source, &mut scratch, |f| {
                    features.push(f);
                    ordinals.push((world as u8, source.row));
                });
            });
            let layer = Layer { name: String::new(), extent: EXTENT as u32, features };
            let ordinals = (layer.features.len() > PATCHED_TILE).then_some(ordinals);
            return (layer, ordinals);
        }
        (self.tile(z, x, y), None)
    }

    /// Patch `changed_rows` in the cached tile `layer`, where every other feature keeps its index. Rows
    /// that are gone leave vacant features, and those after the last one are added at the end.
    /// Appends each patched `(tile, feat_idx)` to `patched_out`. Returns `false` and changes nothing if
    /// a feature would have to come between others, or if too many are vacant.
    pub(crate) fn try_patch_tile(
        &self,
        tile: crate::tile::TileId,
        layer: &mut Layer,
        ordinals: &mut Vec<(u8, usize)>,
        changed_rows: &[usize],
        patched_out: &mut Vec<(crate::tile::TileId, usize)>,
    ) -> bool {
        let (Some(rows), true) = (&self.edits, self.cluster.is_none() && !self.options.line_metrics) else {
            return false;
        };
        if ordinals.len() != layer.features.len() {
            return false;
        }
        let clip = TileClip::new(tile.z, tile.x, tile.y, &self.options);
        let mut scratch = ClipScratch::default();
        let mut replacements: Vec<(usize, Feature)> = Vec::new();
        let mut added: Vec<((u8, usize), Feature)> = Vec::new();
        let mut vacated = 0;
        for &row in changed_rows {
            for world in 0..3usize {
                let key = (world as u8, row);
                let start = ordinals.partition_point(|&o| o < key);
                let end = start + ordinals[start..].partition_point(|&o| o == key);
                let mut next = start;
                for source in rows.row_features(world, row, &self.features) {
                    clip.emit(source, &mut scratch, |f| {
                        if next < end {
                            replacements.push((next, f));
                            next += 1;
                        } else {
                            added.push((key, f));
                        }
                    });
                }
                for i in (next..end).filter(|&i| !layer.features[i].is_vacant()) {
                    replacements.push((i, Feature::vacant()));
                    vacated += 1;
                }
            }
        }
        added.sort_by_key(|(key, _)| *key);
        if added.first().is_some_and(|(key, _)| ordinals.last().is_some_and(|last| key < last)) {
            return false;
        }
        let vacant = || layer.features.iter().filter(|f| f.is_vacant()).count() + vacated;
        if vacated > 0 && vacant() > PATCHED_TILE.max(layer.features.len() / 4) {
            return false;
        }
        for (idx, f) in replacements {
            layer.features[idx] = f;
            patched_out.push((tile, idx));
        }
        if layer.features.capacity() - layer.features.len() < added.len() {
            layer.features.reserve_exact(added.len() + layer.features.len() / 16);
        }
        for (key, f) in added {
            patched_out.push((tile, layer.features.len()));
            layer.features.push(f);
            ordinals.push(key);
        }
        true
    }
}

/// Tiles with more features are patched by an edit, instead of made again.
pub(crate) const PATCHED_TILE: usize = 256;
/// Edits of more rows make the tiles again.
pub(crate) const MAX_PATCHED_ROWS: usize = 1024;

#[derive(Default)]
struct ClipScratch {
    pts: Vec<[i32; 2]>,
    ring: Vec<[f64; 3]>,
}

struct TileClip {
    x: u32,
    y: u32,
    z2: f64,
    x0: f64,
    x1: f64,
    y0: f64,
    y1: f64,
    tolerance: f64,
    sq: f64,
    line_metrics: bool,
}

impl TileClip {
    fn new(z: u8, x: u32, y: u32, options: &Options) -> Self {
        let z2 = (1u64 << z.min(crate::tile::MAX_TILE_ZOOM)) as f64;
        let b = options.buffer / EXTENT;
        let (x0, x1) = ((x as f64 - b) / z2, (x as f64 + 1.0 + b) / z2);
        let (y0, y1) = ((y as f64 - b) / z2, (y as f64 + 1.0 + b) / z2);
        let tolerance = if z == options.maxzoom { 0.0 } else { options.tolerance / (z2 * EXTENT) };
        Self { x, y, z2, x0, x1, y0, y1, tolerance, sq: tolerance * tolerance, line_metrics: options.line_metrics }
    }

    /// What the bounds of a feature in the tile have to touch.
    fn limit(&self) -> [f32; 4] {
        [-self.x1, -self.y1, self.x0, self.y0].map(|v| -round_down(v))
    }

    // Only measured lines emit more than one feature per clipped geometry.
    fn emit(&self, source: &GFeature, scratch: &mut ClipScratch, mut emit: impl FnMut(Feature)) {
        if let Geom::Point([px, py]) = source.geom {
            if px >= self.x0 && px < self.x1 && py >= self.y0 && py < self.y1 {
                let p = [
                    (EXTENT * (px * self.z2 - self.x as f64)).round() as i32,
                    (EXTENT * (py * self.z2 - self.y as f64)).round() as i32,
                ];
                emit(Feature {
                    id: source.id.clone().map(Into::into),
                    ty: GeomType::Point,
                    properties: Properties::Object(source.props.clone()),
                    geometry: Geometry::Point(p),
                });
            }
            return;
        }
        if source.max_x < self.x0 || source.min_x >= self.x1 || source.max_y < self.y0 || source.min_y >= self.y1 {
            return;
        }
        let f: Cow<'_, GFeature> =
            if source.min_x >= self.x0 && source.max_x < self.x1 && source.min_y >= self.y0 && source.max_y < self.y1 {
                Cow::Borrowed(source)
            } else {
                let Some(horizontal) = clip(source, self.x0, self.x1, Axis::X, self.line_metrics) else { return };
                match clip(&horizontal, self.y0, self.y1, Axis::Y, self.line_metrics) {
                    Some(Cow::Borrowed(_)) => horizontal,
                    Some(Cow::Owned(owned)) => Cow::Owned(owned),
                    None => return,
                }
            };

        let Self { x, y, z2, tolerance, sq, .. } = *self;
        let tp = |p: &[f64; 3]| -> [i32; 2] {
            [(EXTENT * (p[0] * z2 - x as f64)).round() as i32, (EXTENT * (p[1] * z2 - y as f64)).round() as i32]
        };
        let add_line = |out: &mut crate::mvt::PathBuilder,
                        scratch: &mut ClipScratch,
                        s: &Slice,
                        is_polygon: bool,
                        is_outer: bool| {
            if s.elevated {
                if is_polygon && needs_rewind(&s.points, is_outer) {
                    out.push(s.points.iter().rev().map(tp));
                } else {
                    out.push(s.points.iter().map(tp));
                }
                return;
            }
            if tolerance > 0.0 && s.size < if is_polygon { sq } else { tolerance } {
                return;
            }
            if tolerance == 0.0 {
                if is_polygon {
                    if needs_rewind(&s.points, is_outer) {
                        out.push(s.points.iter().rev().map(tp));
                    } else {
                        out.push(s.points.iter().map(tp));
                    }
                } else {
                    out.push(s.points.iter().map(tp));
                }
                return;
            }
            if is_polygon {
                scratch.ring.clear();
                scratch.ring.extend(s.points.iter().filter(|p| p[2] > sq).copied());
                rewind(&mut scratch.ring, is_outer);
                out.push(scratch.ring.iter().map(tp));
            } else {
                scratch.pts.clear();
                scratch.pts.extend(s.points.iter().filter(|p| p[2] > sq).map(tp));
                out.push(scratch.pts.iter().copied());
            }
        };
        let (ty, geometry) = match &f.geom {
            Geom::Point([px, py]) => (GeomType::Point, Geometry::Point(tp(&[*px, *py, 0.0]))),
            Geom::Points(ps) => match ps.as_slice() {
                [] => return,
                [p] => (GeomType::Point, Geometry::Point(tp(p))),
                _ => (GeomType::Point, Geometry::Ready(ps.iter().map(|p| [tp(p)]).collect())),
            },
            Geom::Lines(lines) if self.line_metrics => {
                for l in lines {
                    let mut g = crate::mvt::PathBuilder::default();
                    add_line(&mut g, scratch, l, false, false);
                    let mut g = g.finish();
                    if g.is_empty() {
                        continue;
                    }
                    #[cfg(feature = "gpu-prototype")]
                    if l.elevated {
                        g.z = l.points.iter().map(|p| p[2] as f32).collect();
                    }
                    g.line_length = l.size * self.z2 * EXTENT;
                    let mut props = (*f.props).clone();
                    // At zero tolerance a repeated point can survive simplification.
                    let (start, end) = if l.size == 0.0 { (0.0, 0.0) } else { (l.start / l.size, l.end / l.size) };
                    props.insert(CLIP_START.into(), Value::Number(start));
                    props.insert(CLIP_END.into(), Value::Number(end));
                    emit(Feature {
                        id: f.id.clone().map(Into::into),
                        ty: GeomType::LineString,
                        properties: Properties::Object(Arc::new(props)),
                        geometry: Geometry::Ready(g),
                    });
                }
                return;
            }
            Geom::Lines(lines) => {
                let mut g = crate::mvt::PathBuilder::default();
                for l in lines {
                    add_line(&mut g, scratch, l, false, false);
                }
                let g = g.finish();
                #[cfg(feature = "gpu-prototype")]
                let g = if lines.first().is_some_and(|l| l.elevated) {
                    let mut g = g;
                    g.z = lines.iter().flat_map(|l| l.points.iter().map(|p| p[2] as f32)).collect();
                    g
                } else {
                    g
                };
                (GeomType::LineString, Geometry::Ready(g))
            }
            Geom::Polygons(polys) => {
                let mut g = crate::mvt::PathBuilder::default();
                for poly in polys {
                    for (i, r) in poly.iter().enumerate() {
                        add_line(&mut g, scratch, r, true, i == 0);
                    }
                }
                let g = g.finish();
                #[cfg(feature = "gpu-prototype")]
                let g = if polys.iter().flatten().next().is_some_and(|r| r.elevated) {
                    let mut g = g;
                    let mut heights = Vec::new();
                    for poly in polys {
                        for (i, r) in poly.iter().enumerate() {
                            let mut z = r.points.iter().map(|p| p[2] as f32);
                            if needs_rewind(&r.points, i == 0) {
                                heights.extend(z.rev());
                            } else {
                                heights.extend(&mut z);
                            }
                        }
                    }
                    g.z = heights.into_boxed_slice();
                    g
                } else {
                    g
                };
                (GeomType::Polygon, Geometry::Ready(g))
            }
        };
        if matches!(&geometry, Geometry::Ready(paths) if paths.is_empty()) {
            return;
        }
        emit(Feature {
            id: f.id.clone().map(Into::into),
            ty,
            properties: Properties::Object(f.props.clone()),
            geometry,
        });
    }
}

fn needs_rewind(ring: &[[f64; 3]], clockwise: bool) -> bool {
    let len = ring.len();
    let mut area = 0.0;
    let mut j = len.wrapping_sub(1);
    for i in 0..len {
        area += (ring[i][0] - ring[j][0]) * (ring[i][1] + ring[j][1]);
        j = i;
    }
    (area > 0.0) == clockwise
}

fn rewind(ring: &mut [[f64; 3]], clockwise: bool) {
    if needs_rewind(ring, clockwise) {
        ring.reverse();
    }
}

pub(crate) fn promoted_id(value: Value) -> Value {
    match value {
        Value::Bool(b) => Value::Number(u8::from(b) as f64),
        other => other,
    }
}

fn empty_props() -> Arc<Object> {
    static EMPTY: std::sync::OnceLock<Arc<Object>> = std::sync::OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::new(Object::default())))
}

fn feature_properties(properties: &J) -> Arc<Object> {
    match properties {
        J::Object(map) if !map.is_empty() => match Value::from_json(properties) {
            Value::Object(o) => o,
            _ => empty_props(),
        },
        _ => empty_props(),
    }
}

fn feature_id(props: &Object, index: usize, o: &Options, raw: impl FnOnce() -> Option<Value>) -> Option<Value> {
    if let Some(p) = &o.promote_id {
        props.get(p.as_str()).cloned().map(promoted_id)
    } else if let Some(value) = o.layer_promote_id.as_ref().and_then(|key| props.get(key.as_str())) {
        Some(promoted_id(value.clone()))
    } else if o.generate_id {
        Some(Value::Number(index as f64))
    } else {
        raw()
    }
}

fn convert_feature(out: &mut Vec<GFeature>, f: &J, geometry: &J, index: usize, sq_tolerance: f64, o: &Options) {
    if geometry.is_null() {
        return;
    }
    let props = feature_properties(&f["properties"]);
    let id = feature_id(&props, index, o, || f.get("id").filter(|v| !v.is_null()).map(Value::from_json));
    // All members of a GeometryCollection share the parent feature's properties and ID.
    GeometryRef::read(geometry).convert(sq_tolerance, o, 0, &mut |geom| {
        out.push(with_bbox(index, id.clone(), geom, Arc::clone(&props)));
    });
}

fn project_position([x, y]: [f64; 2], identity: bool) -> [f64; 2] {
    if identity { [crate::tile::identity_x(x), crate::tile::identity_y(y)] } else { [project_x(x), project_y(y)] }
}

impl GeometryRef<'_> {
    fn convert(self, sq_tolerance: f64, o: &Options, depth: usize, emit: &mut impl FnMut(Geom)) {
        if depth > 1024 {
            return;
        }
        if self.kind == Some("GeometryCollection") {
            for g in self.data.as_array().into_iter().flatten() {
                GeometryRef::read(g).convert(sq_tolerance, o, depth + 1, emit);
            }
            return;
        }
        let coords = self.data;
        if coords.as_array().is_none_or(|c| c.is_empty()) {
            return;
        }
        let point = |p: &J| {
            position(p).map(|xy| {
                let [x, y] = project_position(xy, o.identity);
                [x, y, 0.0]
            })
        };
        let lines = |ls: &J, poly: bool| -> Vec<Slice> {
            ls.as_array().into_iter().flatten().filter_map(|l| convert_line(l, sq_tolerance, poly, o)).collect()
        };
        let geom = match self.kind {
            Some("Point") => match point(coords) {
                Some([x, y, _]) => Geom::Point([x, y]),
                None => Geom::Points(Vec::new()),
            },
            Some("MultiPoint") => Geom::Points(coords.as_array().into_iter().flatten().filter_map(point).collect()),
            Some("LineString") => Geom::Lines(convert_line(coords, sq_tolerance, false, o).into_iter().collect()),
            Some("MultiLineString") if o.line_metrics => {
                for l in lines(coords, false) {
                    emit(Geom::Lines(vec![l]));
                }
                return;
            }
            Some("MultiLineString") => Geom::Lines(lines(coords, false)),
            Some("Polygon") => Geom::Polygons(vec![lines(coords, true)]),
            Some("MultiPolygon") => Geom::Polygons(
                coords.as_array().into_iter().flatten().map(|p| lines(p, true)).filter(|p| !p.is_empty()).collect(),
            ),
            _ => return,
        };
        emit(geom);
    }
}

fn with_bbox(row: usize, id: Option<Value>, geom: Geom, props: Arc<Object>) -> GFeature {
    if let Geom::Point([x, y]) = geom {
        return GFeature { row, id, geom, props, min_x: x, max_x: x, min_y: y, max_y: y };
    }
    let (mut min_x, mut max_x, mut min_y, mut max_y) =
        (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY);
    let mut upd = |p: &[f64; 3]| {
        min_x = min_x.min(p[0]);
        max_x = max_x.max(p[0]);
        min_y = min_y.min(p[1]);
        max_y = max_y.max(p[1]);
    };
    match &geom {
        Geom::Point(_) => unreachable!(),
        Geom::Points(ps) => ps.iter().for_each(&mut upd),
        Geom::Lines(ls) => ls.iter().flat_map(|l| &l.points).for_each(&mut upd),
        Geom::Polygons(ps) => ps.iter().flatten().flat_map(|l| &l.points).for_each(&mut upd),
    }
    GFeature { row, id, geom, props, min_x, max_x, min_y, max_y }
}

// Keep the three world copies in drawing order when substituting a single row.
fn wrap(features: Vec<GFeature>, options: &Options) -> Parts {
    if !options.identity {
        let b = options.buffer / EXTENT;
        let metrics = options.line_metrics;
        let copies = |start, end, dx| {
            features
                .iter()
                .filter_map(|f| clip(f, start, end, Axis::X, metrics))
                .map(|f| shift(f.into_owned(), dx))
                .collect::<Vec<_>>()
        };
        let left = copies(-1.0 - b, b, 1.0);
        let right = copies(1.0 - b, 2.0 + b, -1.0);
        if !left.is_empty() || !right.is_empty() {
            let center = features
                .into_iter()
                .filter_map(|f| match clip(&f, -b, 1.0 + b, Axis::X, metrics)? {
                    Cow::Borrowed(_) => Some(f),
                    Cow::Owned(clipped) => Some(clipped),
                })
                .collect();
            return [left, center, right];
        }
    }
    [Vec::new(), features, Vec::new()]
}

fn shift(mut f: GFeature, dx: f64) -> GFeature {
    let mv = |p: &mut [f64; 3]| p[0] += dx;
    match &mut f.geom {
        Geom::Point(p) => p[0] += dx,
        Geom::Points(ps) => ps.iter_mut().for_each(mv),
        Geom::Lines(ls) => ls.iter_mut().flat_map(|l| &mut l.points).for_each(mv),
        Geom::Polygons(ps) => ps.iter_mut().flatten().flat_map(|l| &mut l.points).for_each(mv),
    }
    f.min_x += dx;
    f.max_x += dx;
    f
}

#[derive(Clone, Copy, PartialEq)]
enum Axis {
    X,
    Y,
}

/// Borrow geometry fully inside the interval. Only crossing features need new coordinates.
fn clip(f: &GFeature, start: f64, end: f64, axis: Axis, track_metrics: bool) -> Option<Cow<'_, GFeature>> {
    let (min, max) = if axis == Axis::X { (f.min_x, f.max_x) } else { (f.min_y, f.max_y) };
    if min >= start && max < end {
        return Some(Cow::Borrowed(f));
    }
    if max < start || min >= end {
        return None;
    }
    let a = |p: &[f64; 3]| if axis == Axis::X { p[0] } else { p[1] };
    let geom = match &f.geom {
        Geom::Point([x, y]) => {
            let v = if axis == Axis::X { *x } else { *y };
            if v >= start && v <= end { Geom::Point([*x, *y]) } else { return None }
        }
        Geom::Points(ps) => Geom::Points(ps.iter().filter(|p| a(p) >= start && a(p) <= end).copied().collect()),
        Geom::Lines(ls) => {
            let mut nl = Vec::new();
            for l in ls {
                clip_line(l, &mut nl, start, end, axis, false, track_metrics);
            }
            Geom::Lines(nl)
        }
        Geom::Polygons(ps) => Geom::Polygons(
            ps.iter()
                .map(|poly| {
                    let mut np = Vec::new();
                    for r in poly {
                        clip_line(r, &mut np, start, end, axis, true, false);
                    }
                    np
                })
                .filter(|p| !p.is_empty())
                .collect(),
        ),
    };
    let empty = match &geom {
        Geom::Point(_) => false,
        Geom::Points(p) => p.is_empty(),
        Geom::Lines(l) => l.is_empty(),
        Geom::Polygons(p) => p.is_empty(),
    };
    (!empty).then(|| Cow::Owned(with_bbox(f.row, f.id.clone(), geom, f.props.clone())))
}

fn clip_line(g: &Slice, out: &mut Vec<Slice>, start: f64, end: f64, axis: Axis, is_polygon: bool, track_metrics: bool) {
    let new_slice = || Slice { elevated: g.elevated, points: vec![], size: g.size, start: g.start, end: g.end };
    let mut slice = new_slice();
    let pts = &g.points;
    let ax_of = |p: &[f64; 3]| if axis == Axis::X { p[0] } else { p[1] };
    let intersect = |s: &mut Slice, p: &[f64; 3], q: &[f64; 3], v: f64| -> f64 {
        let z = |t: f64| if g.elevated { p[2] + (q[2] - p[2]) * t } else { 1. };
        if axis == Axis::X {
            let t = (v - p[0]) / (q[0] - p[0]);
            s.points.push([v, p[1] + (q[1] - p[1]) * t, z(t)]);
            t
        } else {
            let t = (v - p[1]) / (q[1] - p[1]);
            s.points.push([p[0] + (q[0] - p[0]) * t, v, z(t)]);
            t
        }
    };
    let measure = track_metrics && !is_polygon;
    let mut len = g.start;
    let mut t = 0.0;
    for i in 0..pts.len().saturating_sub(1) {
        let (p, q) = (&pts[i], &pts[i + 1]);
        let (a, b) = (ax_of(p), ax_of(q));
        let seg_len = if measure { ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2)).sqrt() } else { 0.0 };
        let mut exited = false;
        if a < start {
            if b >= start {
                t = intersect(&mut slice, p, q, start);
                if measure {
                    slice.start = len + seg_len * t;
                }
            }
        } else if a > end {
            if b <= end {
                t = intersect(&mut slice, p, q, end);
                if measure {
                    slice.start = len + seg_len * t;
                }
            }
        } else {
            slice.points.push(*p);
        }
        if b < start && a >= start {
            t = intersect(&mut slice, p, q, start);
            exited = true;
        }
        if b > end && a <= end {
            t = intersect(&mut slice, p, q, end);
            exited = true;
        }
        if !is_polygon && exited {
            if measure {
                slice.end = len + seg_len * t;
            }
            out.push(std::mem::replace(&mut slice, new_slice()));
        }
        if measure {
            len += seg_len;
        }
    }
    if let Some(last) = pts.last() {
        let a = ax_of(last);
        if a >= start && a <= end {
            slice.points.push(*last);
        }
    }
    if is_polygon && slice.points.len() >= 2 {
        let (f, l) = (slice.points[0], slice.points[slice.points.len() - 1]);
        if f[0] != l[0] || f[1] != l[1] {
            slice.points.push(f);
        }
    }
    if !slice.points.is_empty() {
        out.push(slice);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_bounds_never_shrink() {
        for v in [0.1, 0.3, 1.0 / 3.0, 0.7, 1.0, 0.5 + f64::EPSILON, 1.0 - f64::EPSILON] {
            assert!(f64::from(round_down(v)) <= v && f64::from(-round_down(-v)) >= v);
        }
    }
    use crate::geojson_index;
    use serde_json::json;

    #[test]
    fn nested_collection_keeps_member_order_and_parent_metadata() {
        let data = json!({
            "type":"Feature", "id":7, "properties":{"key":42},
            "geometry":{"type":"GeometryCollection","geometries":[
                {"type":"Point","coordinates":[0,0]},
                {"type":"GeometryCollection","geometries":[
                    {"type":"LineString","coordinates":[[0,0],[90,0]]},
                    {"type":"Point","coordinates":[90,0]}
                ]}
            ]}
        });
        let index = geojson_index(&data, &json!({"promoteId":"key","buffer":0}));
        let tile = index.tile(0, 0, 0);
        assert_eq!(tile.features.len(), 3);
        std::assert_matches!(tile.features[0].geometry, Geometry::Point([4096, 4096]));
        assert_eq!(tile.features[1].geometry.to_vec(), [vec![[4096, 4096], [6144, 4096]]]);
        std::assert_matches!(tile.features[2].geometry, Geometry::Point([6144, 4096]));
        for feature in &tile.features {
            assert_eq!(feature.id.as_ref().unwrap().wire_id(), Some(42));
            let Properties::Object(props) = &feature.properties else { panic!() };
            assert!(Arc::ptr_eq(props, &index.features[1][0].props));
        }
    }

    #[test]
    fn measured_lines_split_at_tile_exits_without_changing_other_geometry() {
        let data = json!({"type":"Feature", "id":7, "properties":{}, "geometry":{
            "type":"GeometryCollection","geometries":[
                {"type":"Point","coordinates":[-45,45]},
                {"type":"LineString","coordinates":[[-90,45],[90,45],[-90,45]]},
                {"type":"Polygon","coordinates":[[[-90,10],[10,10],[10,50],[-90,50],[-90,10]]]}
            ]
        }});
        let tile = |metrics| geojson_index(&data, &json!({"lineMetrics":metrics,"buffer":0})).tile(1, 0, 0);
        let plain = tile(false).features;
        let measured = tile(true).features;
        assert_eq!(plain.len(), 3);
        assert_eq!(measured.len(), 4);
        assert_eq!(plain[0].geometry.to_vec(), measured[0].geometry.to_vec());
        assert_eq!(plain[2].geometry.to_vec(), measured[3].geometry.to_vec());
        let paths = plain[1].geometry.to_vec();
        assert_eq!(paths.len(), 2);
        for (i, (start, end)) in [(0.0, 0.25), (0.75, 1.0)].into_iter().enumerate() {
            let f = &measured[1 + i];
            assert_eq!(f.geometry.to_vec(), &paths[i..=i]);
            assert_eq!(f.id.as_ref().unwrap().wire_id(), Some(7));
            let Properties::Object(props) = &f.properties else { panic!() };
            assert_eq!(props[CLIP_START].as_f64(), Some(start));
            assert_eq!(props[CLIP_END].as_f64(), Some(end));
        }
    }

    #[test]
    fn failed_patch_keeps_earlier_rows_and_output_intact() {
        let point = |id: i32, x: i32| {
            json!({"type":"Feature","id":id,"properties":{},
            "geometry":{"type":"Point","coordinates":[x,45]}})
        };
        let data = json!({"type":"FeatureCollection","features":[point(1,-90),point(2,-80)]});
        let mut index = geojson_index(&data, &json!({"buffer":0}));
        index.enable_updates(&data);
        let mut layer = index.tile(1, 0, 0);
        index.commit_update(index.prepare_update(&[point(1, -45), point(2, -70)], &[]).unwrap());
        let tile = crate::tile::TileId { z: 1, x: 0, y: 0 };
        let mut patched = vec![(tile, 42)];
        assert!(!index.try_patch_tile(tile, &mut layer, &mut vec![(1, 0), (1, 2)], &[0, 1], &mut patched));
        assert_eq!(patched, [(tile, 42)]);
        std::assert_matches!(layer.features[0].geometry, Geometry::Point([4096, _]));
    }

    #[test]
    fn rows_of_a_tile_from_before_the_first_edit_match_its_features() {
        // Some parts lie outside a tile, across its edge, in two worlds or in several rows of it.
        let features: Vec<J> = (0..400)
            .map(|i| {
                let (x, y) = (f64::from(i % 40) * 9.0 - 178.0, f64::from(i / 40) * 12.0 - 55.0);
                let geometry = match i % 4 {
                    0 => json!({"type":"Point","coordinates":[x,y]}),
                    1 => json!({"type":"MultiPoint","coordinates":[[x,y],[-x,-y]]}),
                    2 => json!({"type":"Polygon","coordinates":[[[x,y],[x+20.,y],[x+20.,y+9.],[x,y]]]}),
                    _ => json!({"type":"GeometryCollection","geometries":[
                        {"type":"LineString","coordinates":[[x,y],[x+15.,y+30.]]}, {"type":"Point","coordinates":[x,y]}]}),
                };
                json!({"type":"Feature","id":i,"properties":{},"geometry":geometry})
            })
            .collect();
        let data = json!({"type":"FeatureCollection","features":features});
        let mut index = geojson_index(&data, &json!({}));
        index.enable_updates(&data);
        let before: Vec<_> = [(0, 0, 0), (1, 0, 0), (1, 1, 1), (2, 3, 1)]
            .map(|(z, x, y)| (crate::tile::TileId { z, x, y }, index.tile(z, x, y)))
            .into();
        // The edit replaces a feature, which the rows of an older tile have to ignore.
        index.commit_update(index.prepare_update(&[], &[]).unwrap());
        let (layer, rows) = index.tile_with_rows(0, 0, 0);
        assert!(layer.features.len() > PATCHED_TILE);
        assert_eq!(rows.unwrap(), index.original_rows(before[0].0));
        let moved = json!({"type":"Feature","id":1,"properties":{},"geometry":null});
        index.commit_update(index.prepare_update(&[moved], &[]).unwrap());
        for (tile, layer) in &before {
            let rows = index.original_rows(*tile);
            assert!(rows.is_sorted());
            let ids = layer.features.iter().map(|f| f.id.as_ref().unwrap().wire_id().unwrap() as usize);
            assert!(ids.eq(rows.iter().map(|&(_, row)| row)), "{tile:?}");
        }
    }

    #[test]
    fn multipoint_clips_both_axes_without_changing_the_source() {
        let data = json!({"type":"MultiPoint","coordinates":[[-90,45],[90,45],[-90,-45]],"id":7});
        let index = geojson_index(&data, &json!({"buffer":0}));
        let nw = index.tile(1, 0, 0);
        assert_eq!(nw.features.len(), 1);
        std::assert_matches!(nw.features[0].geometry, Geometry::Point([4096, _]));
        assert!(nw.features[0].id.is_none());
        assert!(index.tile(1, 1, 1).features.is_empty());
        assert_eq!(index.tile(0, 0, 0).features[0].geometry.iter().len(), 3);
    }

    #[test]
    fn world_copies_keep_tile_order_and_do_not_duplicate_cluster_inputs() {
        let data = json!({"type":"MultiPoint","coordinates":[[-179,0],[179,0]]});
        let tile = geojson_index(&data, &json!({})).tile(0, 0, 0);
        assert_eq!(tile.features.len(), 3);
        std::assert_matches!(tile.features[0].geometry, Geometry::Point([8215, 4096]));
        assert_eq!(tile.features[1].geometry.to_vec(), [vec![[23, 4096]], vec![[8169, 4096]]]);
        std::assert_matches!(tile.features[2].geometry, Geometry::Point([-23, 4096]));

        let index = geojson_index(&data, &json!({"cluster":true,"generateId":true}));
        assert!(index.features.iter().all(Vec::is_empty));
        let tile = index.tile(0, 0, 0);
        let ids: Vec<_> = tile.features.iter().map(|f| f.id.as_ref().unwrap().wire_id().unwrap()).collect();
        assert_eq!(ids, [0, 1, 1, 0]);
    }

    #[test]
    fn chunked_visit_and_fast_paths_handle_multi_chunk_and_edits() {
        // 150 features span 3 chunks (64 + 64 + 22); mix points, interior/clipped lines, and CW/CCW polygons.
        let mut features = Vec::new();
        for i in 0..150usize {
            let lng = -160.0 + (i as f64) * 2.0;
            let lat = -40.0 + ((i % 20) as f64) * 4.0;
            let geom = match i % 3 {
                0 => json!({"type": "Point", "coordinates": [lng, lat]}),
                1 => {
                    json!({"type": "LineString", "coordinates": [[lng, lat], [lng + 0.5, lat + 0.25], [lng + 1.0, lat]]})
                }
                _ => {
                    let ring = if i % 6 == 2 {
                        vec![[lng, lat], [lng + 0.8, lat], [lng + 0.8, lat + 0.8], [lng, lat + 0.8], [lng, lat]]
                    } else {
                        vec![[lng, lat], [lng, lat + 0.8], [lng + 0.8, lat + 0.8], [lng + 0.8, lat], [lng, lat]]
                    };
                    json!({"type": "Polygon", "coordinates": [ring]})
                }
            };
            features.push(json!({"type": "Feature", "id": i, "properties": {}, "geometry": geom}));
        }
        let data = json!({"type": "FeatureCollection", "features": features});
        for tolerance in [0.0, 3.75] {
            let mut index = geojson_index(&data, &json!({"maxzoom": 4, "tolerance": tolerance, "buffer": 128}));
            // Check both unedited and mid-chunk edited visits across multiple tiles and zooms.
            for &(z, x, y) in &[(2, 0, 1), (2, 1, 1), (2, 2, 2), (4, 4, 8)] {
                let tile = index.tile(z, x, y);
                let clip = TileClip::new(z, x, y, &index.options);
                let mut scratch = ClipScratch::default();
                let mut expected = Vec::new();
                for f in index.features.iter().flatten() {
                    clip.emit(f, &mut scratch, |out| expected.push(out));
                }
                assert_eq!(tile.features.len(), expected.len());
                for (a, b) in tile.features.iter().zip(&expected) {
                    assert_eq!(
                        a.id.as_ref().and_then(crate::mvt::FeatureId::wire_id),
                        b.id.as_ref().and_then(crate::mvt::FeatureId::wire_id)
                    );
                    assert_eq!(a.ty, b.ty);
                    assert_eq!(a.geometry.to_vec(), b.geometry.to_vec());
                }
            }
            // Edit a row mid-chunk (row 70) so visit_unchanged exercises leading unaligned slice.
            index.enable_updates(&data);
            let moved = json!({"type": "Feature", "id": 70, "properties": {}, "geometry": {"type": "Point", "coordinates": [-10.0, 10.0]}});
            let update = index.prepare_update(&[moved], &[]).unwrap();
            index.commit_update(update);
            let tile = index.tile(2, 1, 1);
            assert!(tile.features.iter().any(|f| f.id.as_ref().and_then(crate::mvt::FeatureId::wire_id) == Some(70)));
        }
    }
}
