//! Projected tile export (`Renderer::set_export_source` / `Renderer::export_tile`) for
//! vector/GeoJSON, raster/image, and raster-dem sources.

use crate::source::{Source, SourceKind};
use crate::{
    ActiveProjection, Error, Renderer, crop, encode_png, expression, hash, mvt, render, reproject, sort_usize_by,
};
use std::rc::Rc;

/// The union of polygon rings (MVT orientation: outer rings positive in y-down coordinates, holes
/// negative): its polygons, each an outer ring and its holes, closed, in the same orientation.
pub(crate) fn union(rings: Vec<Vec<[f64; 2]>>) -> Vec<Vec<Vec<[f64; 2]>>> {
    use i_overlay::core::fill_rule::FillRule;
    use i_overlay::float::simplify::SimplifyShape;
    let open: Vec<Vec<[f64; 2]>> = rings
        .into_iter()
        .map(|mut r| {
            if r.len() > 1 && r[0] == r[r.len() - 1] {
                r.pop();
            }
            r
        })
        .collect();
    let mut shapes = open.simplify_shape(FillRule::NonZero);
    for r in shapes.iter_mut().flatten() {
        r.push(r[0]);
    }
    shapes
}

// The pieces of polygons the source tiles cut, by layer and properties (ids need not be the
// same in each tile), with the longest segment of their tiles and their id if they share it.
struct CutPolygon {
    rings: Vec<Vec<[f64; 2]>>,
    segment: f64,
    id: Option<u64>,
}

pub(crate) struct CutKey(pub(crate) usize, pub(crate) std::sync::Arc<expression::Object>);

fn is_json_value(value: &expression::Value) -> bool {
    matches!(
        value,
        expression::Value::Null
            | expression::Value::Bool(_)
            | expression::Value::Number(_)
            | expression::Value::String(_)
            | expression::Value::Array(_)
            | expression::Value::Object(_)
    )
}

fn hash_object(obj: &expression::Object, state: &mut impl std::hash::Hasher) {
    use std::hash::{Hash, Hasher};
    let mut acc = 0u64;
    for (k, v) in obj.iter() {
        let mut entry = hash::FxHasher::default();
        k.hash(&mut entry);
        hash_value(v, &mut entry);
        acc = acc.wrapping_add(entry.finish());
    }
    obj.len().hash(state);
    acc.hash(state);
}

fn eq_object(a: &expression::Object, b: &expression::Object) -> bool {
    a.len() == b.len() && a.iter().all(|(k, va)| b.get(k.as_ref()).is_some_and(|vb| eq_value(va, vb)))
}

fn hash_value(value: &expression::Value, state: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    match value {
        expression::Value::Null => 0u8.hash(state),
        expression::Value::Bool(b) => {
            1u8.hash(state);
            b.hash(state);
        }
        expression::Value::Number(n) if n.is_finite() => {
            2u8.hash(state);
            (if *n == 0.0 { 0.0f64.to_bits() } else { n.to_bits() }).hash(state);
        }
        expression::Value::Number(_) => 0u8.hash(state),
        expression::Value::String(s) => {
            3u8.hash(state);
            s.hash(state);
        }
        expression::Value::Array(items) => {
            4u8.hash(state);
            items.len().hash(state);
            for item in items.iter() {
                hash_value(item, state);
            }
        }
        expression::Value::Object(entries) => {
            5u8.hash(state);
            hash_object(entries, state);
        }
        other => {
            6u8.hash(state);
            other.to_json().to_string().hash(state);
        }
    }
}

fn eq_value(a: &expression::Value, b: &expression::Value) -> bool {
    match (a, b) {
        (expression::Value::Null, expression::Value::Null) => true,
        (expression::Value::Null, expression::Value::Number(n))
        | (expression::Value::Number(n), expression::Value::Null) => !n.is_finite(),
        (expression::Value::Bool(a), expression::Value::Bool(b)) => a == b,
        (expression::Value::Number(a), expression::Value::Number(b)) => {
            if a.is_finite() && b.is_finite() {
                a == b
            } else {
                !a.is_finite() && !b.is_finite()
            }
        }
        (expression::Value::String(a), expression::Value::String(b)) => a == b,
        (expression::Value::Array(a), expression::Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| eq_value(x, y))
        }
        (expression::Value::Object(a), expression::Value::Object(b)) => std::sync::Arc::ptr_eq(a, b) || eq_object(a, b),
        (a, b) if !is_json_value(a) && !is_json_value(b) => a.to_json() == b.to_json(),
        _ => false,
    }
}

impl PartialEq for CutKey {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0 && (std::sync::Arc::ptr_eq(&self.1, &other.1) || eq_object(&self.1, &other.1))
    }
}

impl Eq for CutKey {}

impl std::hash::Hash for CutKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.hash(state);
        hash_object(&self.1, state);
    }
}

impl Renderer {
    /// With a source, `needs()` asks for the data (only) that `export_tile` takes from it; with
    /// `None`, for what `render` draws. A vector source's tiles keep all their layers from then on.
    pub fn set_export_source(&mut self, source: Option<&str>) -> Result<(), Error> {
        if source.is_some() || self.export.is_some() {
            self.invalidate_frame();
        }
        if let Some(id) = source {
            let src = self.sources.get_mut(id).filter(|s| s.kind.is_exportable());
            let src = src.ok_or_else(|| Error::Unsupported(format!("no source {id:?} to export")))?;
            self.output_space.disarm();
            if src.enable_all_layers() {
                // Decoded with the style's layers only.
                self.glyphs.invalidate_plan();
            }
        }
        self.export = source.map(String::from);
        Ok(())
    }

    /// The export source (`set_export_source`) in the projected view, as the source type of the same
    /// data on the output's grid takes it:
    /// - vector / GeoJSON: a vector tile (MVT, extent 4096) of its layers as they are (a GeoJSON
    ///   source's named after it), projected;
    /// - raster / image: a PNG of the output's size, the source drawn by a raster layer with default
    ///   paint;
    /// - raster-dem: a PNG of the output's size, its elevations (interpolated bilinearly) in the
    ///   `terrarium` encoding.
    ///
    /// Keeps the cached tiles of tickets `oldest` and later, like `render_retaining` (0: those of
    /// the current view).
    pub fn export_tile(&mut self, oldest: u64) -> Result<Vec<u8>, Error> {
        let Some(id) = self.export.clone() else { return Err(Error::Unsupported("no export source set".into())) };
        let Some(ActiveProjection::Projected(_, warp)) = self.projection.active() else {
            return Err(Error::Unsupported("export needs a projected view".into()));
        };
        let warp = Rc::clone(warp);
        if !self.needs().is_empty() {
            return Err(Error::NotReady);
        }
        self.evict(oldest);
        let src = &self.sources[&id];
        let (w, h) = (warp.size[0] - 2 * warp.margin, warp.size[1] - 2 * warp.margin);
        match src.kind {
            SourceKind::Vector | SourceKind::GeoJson if warp.is_empty() => Ok(vec![]),
            SourceKind::Vector | SourceKind::GeoJson => Ok(self.export_vector(&id, src, &warp)),
            _ if warp.is_empty() => encode_png(&vec![0; w * h * 4], w as u32, h as u32),
            SourceKind::RasterDem => {
                let rgba = crop(self.export_dem(src, &warp), warp.size[0], warp.margin);
                encode_png(&rgba, w as u32, h as u32)
            }
            _ => {
                // The Mercator picture of the source, warped.
                let t = &self.transform;
                let [mw, mh] = t.pixel_size();
                let mut picture = render::raster::Target::new(mw, mh);
                let ctx = self.ctx();
                let params = render::raster_layer::RasterParams::default_paint();
                self.draw_raster(&mut picture, &params, &ctx, src, 0, None);
                let mut out = render::raster::Target::new(warp.size[0], warp.size[1]);
                warp.composite(&mut picture, t, &mut out);
                encode_png(&crop(out.into_unpremultiplied(), warp.size[0], warp.margin), w as u32, h as u32)
            }
        }
    }

    /// Terrarium-encoded RGBA of the raster-dem source `src` at each pixel of `warp` (margins
    /// included); elevation 0 off the map.
    fn export_dem(&self, src: &Source, warp: &reproject::Warp) -> Vec<u8> {
        let resolved = self.resolve(src).0;
        let dems = self.backfilled_dems(src, &resolved, false);
        // Highest zoom first, for the fallback parents of missing tiles.
        let mut order: Vec<usize> = (0..resolved.len()).filter(|&i| dems[i].is_some()).collect();
        sort_usize_by(&mut order, |a, b| resolved[b].0.canonical.z.cmp(&resolved[a].0.canonical.z));
        let mut rgba = Vec::with_capacity(warp.size[0] * warp.size[1] * 4);
        let mut last = 0;
        for m in warp.pixel_world() {
            let mut elevation = 0.0;
            if m[0].is_finite() {
                // Usually the tile of the previous pixel.
                let found = std::iter::once(last).chain(0..order.len()).filter(|&k| k < order.len()).find_map(|k| {
                    let t = resolved[order[k]].0;
                    let n = (1u64 << t.canonical.z) as f64;
                    let (x, y) =
                        ((m[0] * n - t.wrap as f64 * n - t.canonical.x as f64), (m[1] * n - t.canonical.y as f64));
                    ((0.0..1.0).contains(&x) && (0.0..1.0).contains(&y)).then_some((k, x, y))
                });
                if let Some((k, x, y)) = found {
                    last = k;
                    let dem = dems[order[k]].as_ref().unwrap().elevations();
                    let d = dem.dim() as f64;
                    elevation = dem.elevation_at(x * d, y * d);
                }
            }
            // Terrarium: (r * 256 + g + b / 256) - 32768. `clamp` keeps NaN, which would
            // encode as -32768 m, so write it as 0 m like a pixel without data.
            let elevation = if elevation.is_nan() { 0.0 } else { elevation };
            let v = (elevation + 32768.0).clamp(0.0, 65535.0 + 255.0 / 256.0);
            rgba.extend_from_slice(&[
                (v / 256.0).floor() as u8,
                (v % 256.0).floor() as u8,
                ((v.fract()) * 256.0).floor() as u8,
                255,
            ]);
        }
        rgba
    }

    /// The vector tile of a vector or GeoJSON source `src` (see `export_tile`).
    fn export_vector(&self, id: &str, src: &Source, warp: &reproject::Warp) -> Vec<u8> {
        const EXTENT: f64 = 4096.0;
        const BUFFER: f64 = 128.0;
        let mut layers: Vec<mvt::Layer> = Vec::new();
        let mut cut = hash::IndexMap::<CutKey, CutPolygon>::default();
        for (rt, tl, _) in self.tile_layers(src) {
            let n = (1u64 << rt.canonical.z) as f64;
            let segment = 1.0 / n / 32.0;
            let (ox, oy) = (rt.wrap as f64 * n + rt.canonical.x as f64, rt.canonical.y as f64);
            for l in tl.iter().flat_map(|ls| ls.iter()) {
                let name = if src.kind == SourceKind::GeoJson { id } else { &l.name };
                let e = l.extent as f64;
                let index = match layers.iter().position(|o| o.name == name) {
                    Some(i) => i,
                    None => {
                        layers.push(mvt::Layer { name: name.to_owned(), extent: EXTENT as u32, features: vec![] });
                        layers.len() - 1
                    }
                };
                for f in &l.features {
                    let mut geom: Vec<Vec<[f64; 2]>> =
                        f.geometry.iter().map(|r| r.iter().map(|p| [p[0] as f64, p[1] as f64]).collect()).collect();
                    let crosses_edge = if f.ty == mvt::GeomType::Polygon {
                        let (mut lo, mut hi) = ([f64::MAX; 2], [f64::MIN; 2]);
                        for p in geom.iter().flatten() {
                            (lo, hi) = ([lo[0].min(p[0]), lo[1].min(p[1])], [hi[0].max(p[0]), hi[1].max(p[1])]);
                        }
                        // In the buffer only: the neighbor the polygon is in draws it.
                        if hi[0] <= 0.0 || hi[1] <= 0.0 || lo[0] >= e || lo[1] >= e {
                            continue;
                        }
                        lo[0] < 0.0 || lo[1] < 0.0 || hi[0] > e || hi[1] > e
                    } else {
                        // Clip points and lines to the tile so that neighbors do not overlap.
                        for axis in 0..2 {
                            reproject::clip_if_needed(&mut geom, f.ty, 0.0, e, axis);
                        }
                        if geom.is_empty() {
                            continue;
                        }
                        false
                    };
                    for p in geom.iter_mut().flatten() {
                        *p = [(ox + p[0] / e) / n, (oy + p[1] / e) / n];
                    }
                    if crosses_edge {
                        // Merge cut pieces below so the tile boundaries add no edges.
                        let props = f.properties.to_object();
                        let id = f.id.as_ref().and_then(mvt::FeatureId::wire_id);
                        let entry = cut.entry(CutKey(index, props)).or_insert_with(|| CutPolygon {
                            rings: Vec::new(),
                            segment,
                            id,
                        });
                        entry.rings.extend(geom);
                        entry.segment = entry.segment.max(segment);
                        if entry.id != id {
                            entry.id = None;
                        }
                        continue;
                    }
                    let geometry = warp.project(f.ty, geom, segment, EXTENT, BUFFER);
                    if !geometry.is_empty() {
                        layers[index].features.push(mvt::Feature {
                            id: f.id.clone(),
                            ty: f.ty,
                            properties: f.properties.clone(),
                            geometry: mvt::Geometry::Ready(geometry),
                        });
                    }
                }
            }
        }
        for (CutKey(index, props), polygon) in cut {
            let properties = expression::Properties::Object(props);
            // A feature for each polygon of the union, so that separate features stay apart.
            for shape in union(polygon.rings) {
                let geometry = warp.project(mvt::GeomType::Polygon, shape, polygon.segment, EXTENT, BUFFER);
                if !geometry.is_empty() {
                    layers[index].features.push(mvt::Feature {
                        id: polygon.id.map(mvt::FeatureId::Mvt),
                        ty: mvt::GeomType::Polygon,
                        properties: properties.clone(),
                        geometry: mvt::Geometry::Ready(geometry),
                    });
                }
            }
        }
        mvt::encode(&layers)
    }
}
