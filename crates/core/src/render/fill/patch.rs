//! Replaces edited features of a `FillBucket` without rebuilding the others.

use super::build::each_polygon;
use super::{FillBucket, FillPolygon};
use crate::render::{BucketPaths, Ctx, GeomType, Granularity, Layer, TileFeatures, point_bounds};

/// More edited features than this rebuild the bucket.
const MAX_STALE: usize = 256;
/// Replaced data that may stay in a bucket whatever its size, in elements.
const MIN_UNUSED: usize = 4096;

/// What edits leave behind in a bucket.
#[derive(Default)]
pub(super) struct Edits {
    /// Whether features can be replaced: the bucket keeps every feature, in source order, and its
    /// geometry does not depend on a projection.
    patchable: bool,
    /// Features of the source layer that changed since they were last read.
    stale: std::cell::RefCell<Vec<usize>>,
    /// Elements that no polygon refers to any more: points and ring lengths, and lazy meshes.
    unused: usize,
    unused_mesh: usize,
    #[cfg(feature = "gpu-prototype")]
    pub(super) log: super::changes::ChangeLog<usize>,
}

impl Edits {
    pub(super) fn new(patchable: bool) -> Self {
        Self { patchable, ..Default::default() }
    }
}

/// Overwrite `range` if `new` fits, and append it otherwise. Returns its place, and how many
/// elements of the old one are left unused.
fn replace<T: Copy>(
    storage: &mut Vec<T>,
    range: std::ops::Range<usize>,
    len: usize,
    new: impl Iterator<Item = T>,
) -> (std::ops::Range<usize>, usize) {
    if len <= range.len() {
        let place = range.start..range.start + len;
        storage[place.clone()].iter_mut().zip(new).for_each(|(old, new)| *old = new);
        return (place, range.len() - len);
    }
    if storage.capacity() - storage.len() < len {
        // Doubling a large bucket for one feature would waste more than it saves.
        storage.reserve_exact(len + storage.len() / 16);
    }
    let start = storage.len();
    storage.extend(new);
    (start..storage.len(), range.len())
}

impl FillBucket {
    /// Note that `features` of the source layer changed in place. Returns `false` if the bucket
    /// must be rebuilt.
    pub(in crate::render) fn mark_stale(&self, features: &[usize]) -> bool {
        if !self.edits.patchable {
            return false;
        }
        let mut stale = self.edits.stale.borrow_mut();
        for &feature in features {
            if !stale.contains(&feature) {
                stale.push(feature);
            }
        }
        stale.len() <= MAX_STALE
    }

    pub(super) fn is_stale(&self) -> bool {
        !self.edits.stale.borrow().is_empty()
    }

    /// Read the stale features again. `None` if the bucket must be rebuilt: features joined or left
    /// it, one has another number of polygons, or replaced geometry takes up too much of it.
    pub(super) fn patched(mut self, layer: &Layer, ctx: &Ctx, tf: &TileFeatures) -> Option<Self> {
        let loader = BucketPaths::loader(ctx, tf, Granularity::Fill);
        let mut rings = BucketPaths::default();
        #[cfg(feature = "gpu-prototype")]
        let mut changed = Vec::new();
        for index in self.edits.stale.take() {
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
            rings.load_with_loader(tf, index, None, &loader);
            let mut fits = true;
            each_polygon(&rings, |polygon| match polygons.next() {
                Some(p) => self.replace_polygon(p, &rings, polygon),
                None => fits = false,
            });
            if !fits || !polygons.is_empty() {
                return None;
            }
        }
        if self.edits.unused > MIN_UNUSED.max(self.points.len() / 4) {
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
        self.edits.unused_mesh += mesh(&old.triangles) + mesh(&old.outline);
        let [l, t, r, b] = point_bounds(self.points[points.clone()].iter());
        let all = self.bounds;
        self.bounds = [all[0].min(l), all[1].min(t), all[2].max(r), all[3].max(b)];
        *old = FillPolygon::lazy(&self.points, points, ring_lens);
    }

    /// Drop the lazy meshes once most of their storage is unused. Drawing makes the visible ones again.
    fn trim_mesh(&mut self) {
        let (triangles, outline) = (self.triangles.get_mut(), self.outline.get_mut());
        if self.edits.unused_mesh <= MIN_UNUSED.max((triangles.len() + outline.len()) / 2) {
            return;
        }
        triangles.clear();
        outline.clear();
        for polygon in &mut self.polygons {
            polygon.triangles.take();
            polygon.outline.take();
        }
        self.edits.unused_mesh = 0;
    }
}
