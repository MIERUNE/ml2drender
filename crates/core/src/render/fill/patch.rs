//! Replaces edited features of a `FillBucket` without rebuilding the others.

use super::build::each_polygon;
use super::{FillBucket, FillPolygon};
use crate::render::patch::{MIN_UNUSED, replace};
use crate::render::{BucketPaths, Ctx, GeomType, Granularity, Layer, TileFeatures, point_bounds};

impl FillBucket {
    /// Read the stale features again. `None` if the bucket must be rebuilt: features or polygons came
    /// between others, or replaced geometry takes up too much of it.
    pub(super) fn patched(mut self, layer: &Layer, ctx: &Ctx, tf: &TileFeatures, meters: f64) -> Option<Self> {
        let mut rounding = super::build::rounding(tf, meters);
        let loader = BucketPaths::loader(ctx, tf, Granularity::Fill);
        let mut rings = BucketPaths::default();
        #[cfg(feature = "gpu-prototype")]
        let mut changed = Vec::new();
        for index in self.edits.take_stale() {
            let position = self.features.binary_search_by_key(&index, |f| f.index);
            let feature = ctx.prepare_bucket_feature(layer, tf, index);
            let filled = feature.as_ref().is_some_and(|f| f.ty != GeomType::Point);
            let i = match (position, feature) {
                (Ok(i), Some(feature)) => {
                    self.features[i] = feature;
                    i
                }
                // It keeps its place without any polygons.
                (Ok(i), None) => i,
                (Err(_), None) => continue,
                (Err(i), Some(feature)) if i == self.features.len() => {
                    self.features.push(feature);
                    i
                }
                _ => return None,
            };
            let group = match self.groups.binary_search_by_key(&i, |&(i, _)| i) {
                Ok(group) => group,
                Err(_) if !filled => continue,
                Err(group) if group == self.groups.len() => {
                    self.groups.push((i, self.polygons.len()..self.polygons.len()));
                    group
                }
                Err(_) => return None,
            };
            #[cfg(feature = "gpu-prototype")]
            changed.push(group);
            let old = self.groups[group].1.clone();
            // Up to the next feature, as this one can have had more polygons before.
            let room = self.groups.get(group + 1).map(|(_, next)| next.start);
            let (mut next, mut fits) = (old.start, true);
            if filled {
                rings.load_with_loader(tf, index, rounding.as_mut(), &loader);
                each_polygon(&rings, |polygon| {
                    if next == self.polygons.len() {
                        self.polygons.push(FillPolygon::lazy(&[], 0..0, 0..0));
                    }
                    fits &= room.is_none_or(|end| next < end);
                    if fits {
                        self.replace_polygon(next, &rings, polygon);
                        next += 1;
                    }
                });
            }
            if !fits {
                return None;
            }
            for i in next..old.end {
                self.discard(i);
                self.polygons[i] = FillPolygon::lazy(&[], 0..0, 0..0);
            }
            self.groups[group].1 = old.start..next;
        }
        if self.edits.is_sparse(self.points.len()) {
            return None;
        }
        self.trim_mesh();
        #[cfg(feature = "gpu-prototype")]
        self.edits.log.record(&changed);
        Some(self)
    }

    fn replace_polygon(&mut self, i: usize, rings: &BucketPaths, polygon: &[usize]) {
        let old = &mut self.polygons[i];
        let count = polygon.iter().map(|&j| rings.path(j).len()).sum();
        let new = polygon.iter().flat_map(|&j| rings.path(j)).copied();
        let (points, unused_points) = replace(&mut self.points, old.points.clone(), count, new);
        let lens = polygon.iter().map(|&j| rings.path(j).len());
        let (ring_lens, unused_lens) = replace(&mut self.ring_lens, old.ring_lens.clone(), polygon.len(), lens);
        self.edits.unused += unused_points + unused_lens;
        self.unused_mesh += old.mesh_len();
        if let Some(all) = self.bounds.get_mut() {
            let [l, t, r, b] = point_bounds(self.points[points.clone()].iter());
            *all = [all[0].min(l), all[1].min(t), all[2].max(r), all[3].max(b)];
        }
        *old = FillPolygon::lazy(&self.points, points, ring_lens);
    }

    /// Count what polygon `i` leaves unused.
    fn discard(&mut self, i: usize) {
        let old = &self.polygons[i];
        self.edits.unused += old.points.len() + old.ring_lens.len();
        self.unused_mesh += old.mesh_len();
    }

    /// Drop the lazy meshes once most of their storage is unused. Drawing makes the visible ones again.
    fn trim_mesh(&mut self) {
        let (triangles, outline) = (self.triangles.get_mut(), self.outline.get_mut());
        if self.unused_mesh <= MIN_UNUSED.max((triangles.len() + outline.len()) / 2) {
            return;
        }
        triangles.clear();
        outline.clear();
        for polygon in &mut self.polygons {
            polygon.triangles.take();
            polygon.outline.take();
        }
        self.unused_mesh = 0;
    }
}

impl FillPolygon {
    /// What its lazy meshes take up.
    fn mesh_len(&self) -> usize {
        self.triangles.get().map_or(0, |r| r.len()) + self.outline.get().map_or(0, super::Outline::stored_len)
    }
}
