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

mod updates;
pub(super) use updates::Update;

pub const EXTENT: f64 = 8192.0;
pub const CLIP_START: &str = "geojsonvt_clip_start";
pub const CLIP_END: &str = "geojsonvt_clip_end";

/// A line or ring: `[x, y, importance]` in unit mercator space, plus metrics.
#[derive(Debug, Clone)]
struct Slice {
    points: Vec<[f64; 3]>,
    /// Length (lines) or absolute area (rings) in unit space.
    size: f64,
    /// Distance along the original line where this slice starts/ends (line metrics).
    start: f64,
    end: f64,
}

#[derive(Debug, Clone)]
enum Geom {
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
    /// `cluster: true`: point clustering instead of tiling.
    pub cluster: Option<crate::supercluster::Options>,
    /// True for the built-in `identity` projection (`[-90..90]×[-90..90]`, no wrapping).
    pub identity: bool,
}

type Parts = [Vec<GFeature>; 3];

#[derive(Clone)]
pub struct GeoJsonIndex {
    features: Rc<Parts>,
    options: Options,
    cluster: Option<Rc<crate::supercluster::ClusterIndex>>,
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

/// Check the structure the tiler consumes before replacing a working source.
/// The full style parser is lenient and can otherwise turn malformed data into
/// an empty index. The patch has already passed serde_json's nesting limit.
pub(crate) fn valid_update(data: &J) -> bool {
    fn coordinates(value: &J, depth: u8) -> bool {
        if depth == 0 {
            return position(value).is_some();
        }
        value.as_array().is_some_and(|items| items.iter().all(|v| coordinates(v, depth - 1)))
    }
    fn geometry(g: &J) -> bool {
        let depth = match g["type"].as_str() {
            Some("Point") => 0,
            Some("LineString" | "MultiPoint") => 1,
            Some("Polygon" | "MultiLineString") => 2,
            Some("MultiPolygon") => 3,
            Some("GeometryCollection") => {
                return g["geometries"].as_array().is_some_and(|items| items.iter().all(geometry));
            }
            _ => return false,
        };
        coordinates(&g["coordinates"], depth)
    }
    fn feature(f: &J) -> bool {
        f["type"] == "Feature"
            && (f["properties"].is_null() || f["properties"].is_object())
            && f.get("geometry").is_some_and(|g| g.is_null() || geometry(g))
    }
    match data["type"].as_str() {
        Some("FeatureCollection") => data["features"].as_array().is_some_and(|items| items.iter().all(feature)),
        Some("Feature") => feature(data),
        _ => geometry(data),
    }
}

fn convert_line(ring: &J, sq_tolerance: f64, is_polygon: bool, identity: bool) -> Option<Slice> {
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
        points.push([x, y, 0.0]);
        if j > 0 {
            size += if is_polygon { (x0 * y - x * y0) / 2.0 } else { ((x - x0).powi(2) + (y - y0).powi(2)).sqrt() };
        }
        x0 = x;
        y0 = y;
    }
    if points.is_empty() {
        return None;
    }
    let last = points.len() - 1;
    points[0][2] = 1.0;
    if sq_tolerance > 0.0 && last > 1 {
        simplify(&mut points, 0, last, sq_tolerance);
    }
    points[last][2] = 1.0;
    Some(Slice { points, size: size.abs(), start: 0.0, end: size.abs() })
}

impl GeoJsonIndex {
    pub fn new(data: &J, mut options: Options) -> GeoJsonIndex {
        options.maxzoom = options.maxzoom.min(crate::tile::MAX_TILE_ZOOM);
        let mut features = Vec::new();
        let sq_tolerance = (options.tolerance / ((1u64 << options.maxzoom) as f64 * EXTENT)).powi(2);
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
        let mut features = wrap(features, &options);
        // Clustering only takes the points; other geometries are dropped. Only the positions inside
        // the world: `getTile` looks across the antimeridian by itself, so a world copy would be
        // counted twice (geojson-vt `isClustered`).
        let cluster = options.cluster.take().map(|o| {
            // The cluster index serves all future tiles, including unclustered leaves.
            let mut points = Vec::new();
            for f in std::mem::take(&mut features).into_iter().flatten() {
                let Geom::Points(ps) = f.geom else { continue };
                for [x, y, _] in ps {
                    if (0.0..1.0).contains(&x) {
                        points.push(crate::supercluster::Point {
                            id: f.id.clone(),
                            xy: [x, y],
                            props: f.props.clone(),
                        });
                    }
                }
            }
            Rc::new(crate::supercluster::ClusterIndex::new(points, o))
        });
        GeoJsonIndex { features: Rc::new(features), options, cluster, hidden: None, edits: None }
    }

    pub fn maxzoom(&self) -> u8 {
        self.options.maxzoom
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
        match &self.edits {
            None => self.tile_features(z, x, y, self.features.iter().flatten()),
            Some(rows) => self.tile_features(z, x, y, rows.features(&self.features)),
        }
    }

    /// The tile `z/x/y` as a single vector tile layer with extent 8192, plus an optional
    /// per-feature `(world, row)` ordinal table when edits are active on a large non-clustered tile
    /// (enabling O(log N) in-place tile patching on subsequent `update_geojson` calls without
    /// adding any allocation to cold or small renders).
    pub(crate) fn tile_with_rows(&self, z: u8, x: u32, y: u32) -> (Layer, Option<Vec<(u8, usize)>>) {
        if self.cluster.is_none()
            && !self.options.line_metrics
            && let Some(rows) = &self.edits
        {
            let mut ordinals = Vec::new();
            let layer = self.tile_features_with_ordinals(
                z,
                x,
                y,
                rows.features_with_ordinals(&self.features),
                Some(&mut ordinals),
            );
            let ordinals = (layer.features.len() > 256).then_some(ordinals);
            return (layer, ordinals);
        }
        (self.tile(z, x, y), None)
    }

    /// Attempt to patch `changed_rows` in place inside an existing cached tile `layer`.
    /// Succeeds only when every changed `(world, row)` produces the exact same number of clipped
    /// tile features as before (preserving every other feature's `feat_idx` in `layer.features`).
    /// On success, appends each patched `(tile, feat_idx)` to `patched_out` and returns `true`.
    /// On failure, leaves `layer` completely unmodified and returns `false`.
    pub(crate) fn try_patch_tile(
        &self,
        tile: crate::tile::TileId,
        layer: &mut Layer,
        ordinals: &[(u8, usize)],
        changed_rows: &[usize],
        patched_out: &mut Vec<(crate::tile::TileId, usize)>,
    ) -> bool {
        let (Some(rows), true) = (&self.edits, self.cluster.is_none() && !self.options.line_metrics) else {
            return false;
        };
        if ordinals.len() != layer.features.len() {
            return false;
        }
        let z2 = (1u64 << tile.z.min(crate::tile::MAX_TILE_ZOOM)) as f64;
        let b = self.options.buffer / EXTENT;
        let (x0, x1) = ((tile.x as f64 - b) / z2, (tile.x as f64 + 1.0 + b) / z2);
        let (y0, y1) = ((tile.y as f64 - b) / z2, (tile.y as f64 + 1.0 + b) / z2);
        let tolerance = if tile.z == self.options.maxzoom { 0.0 } else { self.options.tolerance / (z2 * EXTENT) };
        let sq = tolerance * tolerance;
        let mut replacements: Vec<(usize, Feature)> = Vec::new();
        for &row in changed_rows {
            for world in 0..3usize {
                let key = (world as u8, row);
                let start = ordinals.partition_point(|&o| o < key);
                let end = start + ordinals[start..].partition_point(|&o| o == key);
                let mut clipped = Vec::new();
                for source in rows.row_features(world, row, &self.features) {
                    if let Some(f) =
                        self.clip_feature_for_tile(tile.x, tile.y, z2, x0, x1, y0, y1, tolerance, sq, source)
                    {
                        clipped.push(f);
                    }
                }
                if clipped.len() != end - start {
                    return false;
                }
                for (offset, f) in clipped.into_iter().enumerate() {
                    replacements.push((start + offset, f));
                }
            }
        }
        for (idx, f) in replacements {
            layer.features[idx] = f;
            patched_out.push((tile, idx));
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn clip_feature_for_tile(
        &self,
        x: u32,
        y: u32,
        z2: f64,
        x0: f64,
        x1: f64,
        y0: f64,
        y1: f64,
        tolerance: f64,
        sq: f64,
        source: &GFeature,
    ) -> Option<Feature> {
        let tp = |p: &[f64; 3]| -> [i32; 2] {
            [(EXTENT * (p[0] * z2 - x as f64)).round() as i32, (EXTENT * (p[1] * z2 - y as f64)).round() as i32]
        };
        let add_line = |out: &mut crate::mvt::PathBuilder, s: &Slice, is_polygon: bool, is_outer: bool| {
            if tolerance > 0.0 && s.size < if is_polygon { sq } else { tolerance } {
                return;
            }
            let points = s.points.iter().filter(|p| tolerance == 0.0 || p[2] > sq);
            if is_polygon {
                let mut ring: Vec<_> = points.copied().collect();
                rewind(&mut ring, is_outer);
                out.push(ring.iter().map(tp));
            } else {
                out.push(points.map(tp));
            }
        };
        if source.max_y < y0 || source.min_y >= y1 {
            return None;
        }
        let horizontal = clip(source, x0, x1, Axis::X, self.options.line_metrics)?;
        let f = clip(&horizontal, y0, y1, Axis::Y, self.options.line_metrics)?;
        let (ty, geometry) = match &f.geom {
            Geom::Points(ps) => match ps.as_slice() {
                [] => return None,
                [p] => (GeomType::Point, Geometry::Point(tp(p))),
                _ => (GeomType::Point, Geometry::Ready(ps.iter().map(|p| [tp(p)]).collect())),
            },
            Geom::Lines(lines) => {
                let mut g = crate::mvt::PathBuilder::default();
                for l in lines {
                    add_line(&mut g, l, false, false);
                }
                (GeomType::LineString, Geometry::Ready(g.finish()))
            }
            Geom::Polygons(polys) => {
                let mut g = crate::mvt::PathBuilder::default();
                for poly in polys {
                    for (i, r) in poly.iter().enumerate() {
                        add_line(&mut g, r, true, i == 0);
                    }
                }
                (GeomType::Polygon, Geometry::Ready(g.finish()))
            }
        };
        if matches!(&geometry, Geometry::Ready(paths) if paths.is_empty()) {
            return None;
        }
        Some(Feature {
            id: f.id.clone().map(Into::into),
            ty,
            properties: Properties::Object(f.props.clone()),
            geometry,
        })
    }

    fn tile_features_with_ordinals<'a>(
        &self,
        z: u8,
        x: u32,
        y: u32,
        input: impl Iterator<Item = ((u8, usize), &'a GFeature)>,
        mut ordinals: Option<&mut Vec<(u8, usize)>>,
    ) -> Layer {
        let z2 = (1u64 << z.min(crate::tile::MAX_TILE_ZOOM)) as f64;
        let b = self.options.buffer / EXTENT;
        let (x0, x1) = ((x as f64 - b) / z2, (x as f64 + 1.0 + b) / z2);
        let (y0, y1) = ((y as f64 - b) / z2, (y as f64 + 1.0 + b) / z2);
        let tolerance = if z == self.options.maxzoom { 0.0 } else { self.options.tolerance / (z2 * EXTENT) };
        let sq = tolerance * tolerance;
        let mut features = Vec::new();
        for (ord, source) in input {
            if let Some(f) = self.clip_feature_for_tile(x, y, z2, x0, x1, y0, y1, tolerance, sq, source) {
                features.push(f);
                if let Some(ords) = ordinals.as_deref_mut() {
                    ords.push(ord);
                }
            }
        }
        Layer { name: String::new(), extent: EXTENT as u32, features }
    }

    fn tile_features<'a>(&self, z: u8, x: u32, y: u32, input: impl Iterator<Item = &'a GFeature>) -> Layer {
        if !self.options.line_metrics {
            return self.tile_features_with_ordinals(z, x, y, input.map(|f| ((0, 0), f)), None);
        }
        let z2 = (1u64 << z.min(crate::tile::MAX_TILE_ZOOM)) as f64;
        let b = self.options.buffer / EXTENT;
        let (x0, x1) = ((x as f64 - b) / z2, (x as f64 + 1.0 + b) / z2);
        let (y0, y1) = ((y as f64 - b) / z2, (y as f64 + 1.0 + b) / z2);
        let tolerance = if z == self.options.maxzoom { 0.0 } else { self.options.tolerance / (z2 * EXTENT) };
        let sq = tolerance * tolerance;
        let tp = |p: &[f64; 3]| -> [i32; 2] {
            [(EXTENT * (p[0] * z2 - x as f64)).round() as i32, (EXTENT * (p[1] * z2 - y as f64)).round() as i32]
        };
        let add_line = |out: &mut crate::mvt::PathBuilder, s: &Slice, is_polygon: bool, is_outer: bool| {
            if tolerance > 0.0 && s.size < if is_polygon { sq } else { tolerance } {
                return;
            }
            let points = s.points.iter().filter(|p| tolerance == 0.0 || p[2] > sq);
            if is_polygon {
                let mut ring: Vec<_> = points.copied().collect();
                rewind(&mut ring, is_outer);
                out.push(ring.iter().map(tp));
            } else {
                out.push(points.map(tp));
            }
        };
        let mut features = Vec::new();
        for source in input {
            if source.max_y < y0 || source.min_y >= y1 {
                continue;
            }
            let Some(horizontal) = clip(source, x0, x1, Axis::X, true) else { continue };
            let Some(f) = clip(&horizontal, y0, y1, Axis::Y, true) else { continue };
            let (ty, geometry) = match &f.geom {
                Geom::Points(ps) => match ps.as_slice() {
                    [] => continue,
                    [p] => (GeomType::Point, Geometry::Point(tp(p))),
                    _ => (GeomType::Point, Geometry::Ready(ps.iter().map(|p| [tp(p)]).collect())),
                },
                Geom::Lines(lines) => {
                    for l in lines {
                        let mut g = crate::mvt::PathBuilder::default();
                        add_line(&mut g, l, false, false);
                        let g = g.finish();
                        if g.is_empty() {
                            continue;
                        }
                        let mut props = (*f.props).clone();
                        // At zero tolerance a repeated point can survive simplification.
                        let (start, end) = if l.size == 0.0 { (0.0, 0.0) } else { (l.start / l.size, l.end / l.size) };
                        props.insert(CLIP_START.into(), Value::Number(start));
                        props.insert(CLIP_END.into(), Value::Number(end));
                        features.push(Feature {
                            id: f.id.clone().map(Into::into),
                            ty: GeomType::LineString,
                            properties: Properties::Object(Arc::new(props)),
                            geometry: Geometry::Ready(g),
                        });
                    }
                    continue;
                }
                Geom::Polygons(polys) => {
                    let mut g = crate::mvt::PathBuilder::default();
                    for poly in polys {
                        for (i, r) in poly.iter().enumerate() {
                            add_line(&mut g, r, true, i == 0);
                        }
                    }
                    (GeomType::Polygon, Geometry::Ready(g.finish()))
                }
            };
            if matches!(&geometry, Geometry::Ready(paths) if paths.is_empty()) {
                continue;
            }
            features.push(Feature {
                id: f.id.clone().map(Into::into),
                ty,
                properties: Properties::Object(f.props.clone()),
                geometry,
            });
        }
        Layer { name: String::new(), extent: EXTENT as u32, features }
    }
}

fn rewind(ring: &mut [[f64; 3]], clockwise: bool) {
    let len = ring.len();
    let mut area = 0.0;
    let mut j = len.wrapping_sub(1);
    for i in 0..len {
        area += (ring[i][0] - ring[j][0]) * (ring[i][1] + ring[j][1]);
        j = i;
    }
    if (area > 0.0) == clockwise {
        ring.reverse();
    }
}

pub(crate) fn promoted_id(value: Value) -> Value {
    match value {
        Value::Bool(b) => Value::Number(u8::from(b) as f64),
        other => other,
    }
}

fn convert_feature(out: &mut Vec<GFeature>, f: &J, geometry: &J, index: usize, sq_tolerance: f64, o: &Options) {
    if geometry.is_null() {
        return;
    }
    let props = match Value::from_json(&f["properties"]) {
        Value::Object(o) => o,
        _ => Default::default(),
    };
    let id = if let Some(p) = &o.promote_id {
        props.get(p.as_str()).cloned().map(promoted_id)
    } else if let Some(value) = o.layer_promote_id.as_ref().and_then(|key| props.get(key.as_str())) {
        Some(promoted_id(value.clone()))
    } else if o.generate_id {
        Some(Value::Number(index as f64))
    } else {
        f.get("id").filter(|v| !v.is_null()).map(Value::from_json)
    };
    // All members of a GeometryCollection share the parent feature's properties and ID.
    convert_geometry(geometry, sq_tolerance, o, 0, &mut |geom| {
        out.push(with_bbox(index, id.clone(), geom, Arc::clone(&props)));
    });
}

fn convert_geometry(geometry: &J, sq_tolerance: f64, o: &Options, depth: usize, emit: &mut impl FnMut(Geom)) {
    if depth > 1024 {
        return;
    }
    if geometry["type"] == "GeometryCollection" {
        for g in geometry["geometries"].as_array().into_iter().flatten() {
            convert_geometry(g, sq_tolerance, o, depth + 1, emit);
        }
        return;
    }
    let coords = &geometry["coordinates"];
    if coords.as_array().is_none_or(|c| c.is_empty()) {
        return;
    }
    let point = |p: &J| {
        position(p).map(|[x, y]| {
            if o.identity {
                [crate::tile::identity_x(x), crate::tile::identity_y(y), 0.0]
            } else {
                [project_x(x), project_y(y), 0.0]
            }
        })
    };
    let lines = |ls: &J, poly: bool| -> Vec<Slice> {
        ls.as_array().into_iter().flatten().filter_map(|l| convert_line(l, sq_tolerance, poly, o.identity)).collect()
    };
    let geom = match geometry["type"].as_str() {
        Some("Point") => Geom::Points(point(coords).into_iter().collect()),
        Some("MultiPoint") => Geom::Points(coords.as_array().into_iter().flatten().filter_map(point).collect()),
        Some("LineString") => Geom::Lines(convert_line(coords, sq_tolerance, false, o.identity).into_iter().collect()),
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

fn with_bbox(row: usize, id: Option<Value>, geom: Geom, props: Arc<Object>) -> GFeature {
    let (mut min_x, mut max_x, mut min_y, mut max_y) =
        (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY);
    let mut upd = |p: &[f64; 3]| {
        min_x = min_x.min(p[0]);
        max_x = max_x.max(p[0]);
        min_y = min_y.min(p[1]);
        max_y = max_y.max(p[1]);
    };
    match &geom {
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
        Geom::Points(p) => p.is_empty(),
        Geom::Lines(l) => l.is_empty(),
        Geom::Polygons(p) => p.is_empty(),
    };
    (!empty).then(|| Cow::Owned(with_bbox(f.row, f.id.clone(), geom, f.props.clone())))
}

fn clip_line(g: &Slice, out: &mut Vec<Slice>, start: f64, end: f64, axis: Axis, is_polygon: bool, track_metrics: bool) {
    let new_slice = || Slice { points: vec![], size: g.size, start: g.start, end: g.end };
    let mut slice = new_slice();
    let pts = &g.points;
    let ax_of = |p: &[f64; 3]| if axis == Axis::X { p[0] } else { p[1] };
    let intersect = |s: &mut Slice, p: &[f64; 3], q: &[f64; 3], v: f64| -> f64 {
        if axis == Axis::X {
            let t = (v - p[0]) / (q[0] - p[0]);
            s.points.push([v, p[1] + (q[1] - p[1]) * t, 1.0]);
            t
        } else {
            let t = (v - p[1]) / (q[1] - p[1]);
            s.points.push([p[0] + (q[0] - p[0]) * t, v, 1.0]);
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
        assert!(matches!(tile.features[0].geometry, Geometry::Point([4096, 4096])));
        assert_eq!(tile.features[1].geometry.to_vec(), [vec![[4096, 4096], [6144, 4096]]]);
        assert!(matches!(tile.features[2].geometry, Geometry::Point([6144, 4096])));
        for feature in &tile.features {
            assert_eq!(feature.id.as_ref().unwrap().wire_id(), Some(42));
            let Properties::Object(props) = &feature.properties else { panic!() };
            assert!(Arc::ptr_eq(props, &index.features[1][0].props));
        }
    }

    #[test]
    fn multipoint_clips_both_axes_without_changing_the_source() {
        let data = json!({"type":"MultiPoint","coordinates":[[-90,45],[90,45],[-90,-45]],"id":7});
        let index = geojson_index(&data, &json!({"buffer":0}));
        let nw = index.tile(1, 0, 0);
        assert_eq!(nw.features.len(), 1);
        assert!(matches!(nw.features[0].geometry, Geometry::Point([4096, _])));
        assert!(nw.features[0].id.is_none());
        assert!(index.tile(1, 1, 1).features.is_empty());
        assert_eq!(index.tile(0, 0, 0).features[0].geometry.iter().len(), 3);
    }

    #[test]
    fn world_copies_keep_tile_order_and_do_not_duplicate_cluster_inputs() {
        let data = json!({"type":"MultiPoint","coordinates":[[-179,0],[179,0]]});
        let tile = geojson_index(&data, &json!({})).tile(0, 0, 0);
        assert_eq!(tile.features.len(), 3);
        assert!(matches!(tile.features[0].geometry, Geometry::Point([8215, 4096])));
        assert_eq!(tile.features[1].geometry.to_vec(), [vec![[23, 4096]], vec![[8169, 4096]]]);
        assert!(matches!(tile.features[2].geometry, Geometry::Point([-23, 4096])));

        let index = geojson_index(&data, &json!({"cluster":true,"generateId":true}));
        assert!(index.features.iter().all(Vec::is_empty));
        let tile = index.tile(0, 0, 0);
        let ids: Vec<_> = tile.features.iter().map(|f| f.id.as_ref().unwrap().wire_id().unwrap()).collect();
        assert_eq!(ids, [0, 1, 1, 0]);
    }
}
