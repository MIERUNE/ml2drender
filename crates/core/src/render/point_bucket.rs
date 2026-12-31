//! Cached point geometry and edit tracking shared by GPU circles and heatmaps.
use super::{
    BucketFeature, Ctx, Edits, Layer, Rc, TileFeatures,
    bucket::BucketKey,
    changes::ChangeLog,
    gpu::{Mesh, Shapes},
    patch::replace,
};
use std::{marker::PhantomData, ops::Range};

/// Each layer supplies its shader, translation prefix and optional feature ordering.
/// The tile cache stores the points directly, without an extra wrapper for heatmaps.
pub(super) trait PointLayer: 'static {
    const KIND: &'static str;
    const LAYER: &'static str;
    const SORT_KEY: Option<&'static str>;
}

/// The points that a tile owns. Only the GPU keeps them: the CPU draws few enough to read them again.
pub(super) struct PointBucket<L> {
    layer: PhantomData<L>,
    /// In drawing order. A feature whose points all lie in the buffer stays, as it may be dragged in.
    features: Vec<BucketFeature>,
    /// Of each feature, in `points`.
    ranges: Vec<Range<usize>>,
    points: Vec<[f32; 2]>,
    pub(super) edits: Edits,
}

/// Marks a point. Spare room has none.
const POINT: u32 = 1 << 31;

impl<L: PointLayer> PointBucket<L> {
    fn new(layer: &Layer, ctx: &Ctx, tf: &TileFeatures) -> Self {
        let features = ctx.bucket_features(layer, tf, L::SORT_KEY);
        let (mut points, mut ranges) = (Vec::with_capacity(features.len()), Vec::with_capacity(features.len()));
        for f in &features {
            let start = points.len();
            points.extend(tf.points_in_tile(f.index).map(|p| p.map(|v| v as f32)));
            ranges.push(start..points.len());
        }
        let patchable = L::SORT_KEY.is_none_or(|key| layer.layout(key).is_constant());
        Self { layer: PhantomData, features, ranges, points, edits: Edits::new(patchable) }
    }

    /// Read the stale features again. `None` if the bucket must be rebuilt.
    fn patched(mut self, layer: &Layer, ctx: &Ctx, tf: &TileFeatures) -> Option<Self> {
        let (mut new, mut changed) = (Vec::new(), Vec::new());
        for index in self.edits.take_stale() {
            let position = self.features.binary_search_by_key(&index, |f| f.index).ok();
            let (slot, feature) = match (position, ctx.prepare_bucket_feature(layer, tf, index)) {
                (Some(slot), Some(feature)) => (slot, feature),
                (None, None) => continue,
                _ => return None,
            };
            new.clear();
            new.extend(tf.points_in_tile(index).map(|p| p.map(|v| v as f32)));
            let old = self.ranges[slot].clone();
            let (range, unused) = replace(&mut self.points, old, new.len(), new.iter().copied());
            self.ranges[slot] = range;
            self.edits.unused += unused;
            self.features[slot] = feature;
            changed.push(slot);
        }
        if self.edits.is_sparse(self.points.len()) {
            return None;
        }
        self.edits.log.record(&changed);
        Some(self)
    }

    /// The points of a tile, with the edits since they were last used.
    fn of(layer: &Layer, ctx: &Ctx, tf: &TileFeatures) -> Rc<Self> {
        let key = BucketKey::geometry(layer, ctx);
        if let Some(bucket) = tf.cached_bucket::<Self>(key) {
            if !bucket.edits.is_stale() {
                return bucket;
            }
            drop(bucket);
            if let Some(bucket) = tf.take_bucket::<Self>(key).and_then(|b| b.patched(layer, ctx, tf)) {
                return tf.return_bucket(key, bucket);
            }
        }
        tf.bucket_keyed(key, || Self::new(layer, ctx, tf))
    }

    pub(super) fn with_points(layer: &Layer, ctx: &Ctx, tf: &TileFeatures) -> Option<Rc<Self>> {
        Some(Self::of(layer, ctx, tf)).filter(|bucket| !bucket.points.is_empty())
    }

    pub(super) fn cache_bytes(&self) -> usize {
        use crate::vec_bytes as bytes;
        bytes(&self.features) + bytes(&self.ranges) + bytes(&self.points)
    }
}

impl<L: PointLayer> Shapes for PointBucket<L> {
    const KIND: &'static str = L::KIND;
    const LAYER: &'static str = L::LAYER;
    /// The center, and the slot with a flag. The shader makes the corners.
    const STRIDE: usize = 3;
    const CLEARS: bool = true;
    const INDEXED: bool = false;
    const CLIPPED: bool = false;
    type Scratch = ();

    fn slots(&self) -> usize {
        self.features.len()
    }

    fn feature(&self, slot: usize) -> &BucketFeature {
        &self.features[slot]
    }

    fn log(&self) -> &ChangeLog<usize> {
        &self.edits.log
    }

    fn add(&self, slot: usize, _: u32, mesh: &mut Mesh, _: &mut ()) {
        assert!((slot as u32) < POINT >> 1, "too many points in a tile");
        let points = &self.points[self.ranges[slot].clone()];
        mesh.vertices.extend(points.iter().flat_map(|p| [p[0].to_bits(), p[1].to_bits(), slot as u32 | POINT]));
    }
}
