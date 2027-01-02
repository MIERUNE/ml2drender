//! Replaces edited features of a `LineBucket` without rebuilding the others.

use super::{Builder, FeatureLines, Joints, LineBucket, LineGeom, pack_tile_bounds, trim_path};
use crate::render::patch::replace;
use crate::render::{BucketPaths, Ctx, GeomType, Granularity, Layer, TileFeatures, point_bounds};

impl LineBucket {
    /// Read the stale features again. `None` if the bucket must be rebuilt: lines came between others,
    /// or replaced geometry takes up too much of it.
    pub(super) fn patched(mut self, layer: &Layer, ctx: &Ctx, tf: &TileFeatures) -> Option<Self> {
        let loader = BucketPaths::loader(ctx, tf, Granularity::Line);
        let mut paths = BucketPaths::default();
        let shared = Joints::shared(layer, ctx, &tf.tile);
        let geom = self.geom.get_mut();
        let (mut raw_points, mut raw_starts) = (Vec::new(), Vec::new());
        #[cfg(feature = "gpu-prototype")]
        let mut changed = Vec::new();
        for index in self.edits.take_stale() {
            let position = self.features.binary_search_by_key(&index, |f| f.index);
            let feature = ctx.prepare_bucket_feature(layer, tf, index);
            let ty = feature.as_ref().map_or(GeomType::Point, |f| f.ty);
            let (is_polygon, is_line) = (ty == GeomType::Polygon, ty != GeomType::Point);
            let i = match (position, feature) {
                (Ok(i), Some(feature)) => {
                    self.features[i] = feature;
                    i
                }
                // It keeps its place without any lines.
                (Ok(i), None) => i,
                (Err(_), None) => continue,
                (Err(i), Some(feature)) if i == self.features.len() => {
                    self.features.push(feature);
                    i
                }
                _ => return None,
            };
            if is_line {
                paths.load_with_loader(tf, index, None, &loader);
            }
            let (slot, known) = match geom.lines().binary_search_by_key(&i, |fl| fl.feature_index()) {
                Ok(slot) => (slot, true),
                Err(slot) => (slot, false),
            };
            let last = slot == geom.lines().len();
            let bounds = match geom {
                LineGeom::Raw(raw) => {
                    raw_points.clear();
                    raw_starts.clear();
                    for path in paths.iter().filter(|_| is_line) {
                        if let Some(range) = trim_path(path, is_polygon) {
                            raw_starts.push(raw_points.len() as u32);
                            raw_points.extend_from_slice(&path[range]);
                        }
                    }
                    if !known {
                        if raw_points.is_empty() {
                            continue;
                        }
                        let (points, starts) = (raw.points.plain_mut()?.len(), raw.path_starts.len());
                        if !last {
                            return None;
                        }
                        raw.lines.push(FeatureLines::new(i, is_polygon, points..points, starts..starts, [0; 4]));
                    }
                    let fl = &mut raw.lines[slot];
                    self.edits.unused += fl.replace_vertices(raw.points.plain_mut()?, &raw_points);
                    self.edits.unused += fl.replace_paths(&mut raw.path_starts, &raw_starts);
                    fl.bounds = pack_tile_bounds(raw_points.iter().copied());
                    point_bounds(raw_points.iter())
                }
                LineGeom::Tessellated(tess) => {
                    if !tess.clips.is_empty()
                        || !tess.linesofar_f64.is_empty()
                        || tf.layer.features[index].properties.contains_key(crate::geojson::CLIP_START)
                    {
                        return None;
                    }
                    let local;
                    let joints = match &shared {
                        Some(joints) => joints,
                        None => {
                            local = Joints::new(layer, ctx, Some(&self.features[i]), &tf.tile);
                            &local
                        }
                    };
                    let mut b = Builder::default();
                    b.line_length = tf.layer.features[index].geometry.line_length();
                    for path in paths.iter().filter(|_| is_line) {
                        joints.add_line(&mut b, path, is_polygon, self.overscaling);
                    }
                    if !b.linesofar_f64.is_empty() {
                        return None;
                    }
                    if !known {
                        if b.vertices.is_empty() {
                            continue;
                        }
                        if !last {
                            return None;
                        }
                        let (vertices, starts) = (tess.vertices.len(), tess.line_starts.len());
                        tess.lines.push(FeatureLines::new(i, is_polygon, vertices..vertices, starts..starts, [0; 4]));
                    }
                    let fl = &mut tess.lines[slot];
                    self.edits.unused += fl.replace_vertices(&mut tess.vertices, &b.vertices);
                    // Both have one entry for each path.
                    let mut same = *fl;
                    same.replace_paths(&mut tess.line_scales, &b.line_scales);
                    self.edits.unused += fl.replace_paths(&mut tess.line_starts, &b.line_starts);
                    tess.crs.take();
                    fl.bounds = pack_tile_bounds(b.vertices.iter().map(|v| v.pos));
                    #[cfg(feature = "gpu-prototype")]
                    changed.push(slot);
                    point_bounds(b.vertices.iter().map(|v| &v.pos))
                }
            };
            geom.set_polygon(slot, is_polygon);
            let ([l, t, r, b], all) = (bounds, self.bounds);
            self.bounds = [all[0].min(l), all[1].min(t), all[2].max(r), all[3].max(b)];
        }
        let len = match geom {
            LineGeom::Raw(raw) => raw.points.len(),
            LineGeom::Tessellated(tess) => tess.vertices.len(),
        };
        if self.edits.is_sparse(len) {
            return None;
        }
        // Only triangles are drawn from the log.
        #[cfg(feature = "gpu-prototype")]
        self.edits.log.record(&changed);
        Some(self)
    }
}

impl super::FeatureLines {
    /// Returns how many elements are left unused.
    fn replace_vertices<T: Copy>(&mut self, storage: &mut Vec<T>, new: &[T]) -> usize {
        let old = self.vertices_start as usize..self.vertices_end as usize;
        let (range, unused) = replace(storage, old, new.len(), new.iter().copied());
        self.vertices_start = u32::try_from(range.start).expect("too many line vertices");
        self.vertices_end = u32::try_from(range.end).expect("too many line vertices");
        unused
    }

    fn replace_paths<T: Copy>(&mut self, storage: &mut Vec<T>, new: &[T]) -> usize {
        let old = self.lines_start as usize..self.lines_end as usize;
        let (range, unused) = replace(storage, old, new.len(), new.iter().copied());
        self.lines_start = u32::try_from(range.start).expect("too many line paths");
        self.lines_end = u32::try_from(range.end).expect("too many line paths");
        unused
    }
}

impl LineGeom {
    fn set_polygon(&mut self, slot: usize, polygon: bool) {
        let lines = match self {
            Self::Raw(raw) => &mut raw.lines,
            Self::Tessellated(tess) => &mut tess.lines,
        };
        let fl = &mut lines[slot];
        fl.feature = fl.feature_index() as u32 | if polygon { super::POLYGON_FLAG } else { 0 };
    }
}
