//! Replaces edited features of a `FillBucket` without rebuilding the others.

use super::build::each_polygon;
use super::{FillBucket, FillPolygon};
use crate::render::patch::{MIN_UNUSED, replace};
use crate::render::{BucketPaths, Ctx, GeomType, Granularity, Layer, TileFeatures, point_bounds};

impl FillBucket {
    /// Read the stale features again. `None` if the bucket must be rebuilt: features joined or left
    /// it, one has another number of polygons, or replaced geometry takes up too much of it.
    pub(super) fn patched(mut self, layer: &Layer, ctx: &Ctx, tf: &TileFeatures, meters: f64) -> Option<Self> {
        let mut rounding = super::build::rounding(tf, meters);
        let loader = BucketPaths::loader(ctx, tf, Granularity::Fill);
        let mut rings = BucketPaths::default();
        #[cfg(feature = "gpu-prototype")]
        let mut changed = Vec::new();
        for index in self.edits.take_stale() {
            let position = self.features.binary_search_by_key(&index, |f| f.index).ok();
            let (i, feature) = match (position, ctx.prepare_bucket_feature(layer, tf, index)) {
                (Some(i), Some(feature)) => (i, feature),
                (None, None) => continue,
                _ => return None,
            };
            let group = self.groups.binary_search_by_key(&i, |&(i, _)| i).ok();
            if group.is_some() == (feature.ty == GeomType::Point) {
                return None;
            }
            self.features[i] = feature;
            let Some(group) = group else { continue };
            #[cfg(feature = "gpu-prototype")]
            changed.push(group);
            let mut polygons = self.groups[group].1.clone();
            rings.load_with_loader(tf, index, rounding.as_mut(), &loader);
            let mut fits = true;
            each_polygon(&rings, |polygon| match polygons.next() {
                Some(p) => self.replace_polygon(p, &rings, polygon),
                None => fits = false,
            });
            if !fits || !polygons.is_empty() {
                return None;
            }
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
        let mesh = |cell: &std::cell::OnceCell<std::ops::Range<usize>>| cell.get().map_or(0, |r| r.len());
        self.edits.unused += unused_points + unused_lens;
        self.unused_mesh += mesh(&old.triangles) + mesh(&old.outline);
        if let Some(all) = self.bounds.get_mut() {
            let [l, t, r, b] = point_bounds(self.points[points.clone()].iter());
            *all = [all[0].min(l), all[1].min(t), all[2].max(r), all[3].max(b)];
        }
        *old = FillPolygon::lazy(&self.points, points, ring_lens);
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
