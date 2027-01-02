//! Cached point geometry and edit tracking shared by GPU circles and heatmaps.
use super::{
    BucketFeature, Ctx, Edits, Layer, Rc, TileFeatures,
    bucket::BucketKey,
    changes::ChangeLog,
    gpu::{Mesh, Shapes},
    patch::replace,
};
use std::ops::Range;

/// What a layer makes of the points. A GPU keeps what it was sent until the bucket changes, so only a
/// layout property, whose edits rebuild the bucket, may decide what is drawn.
pub(super) trait PointLayer {
    const KIND: &'static str;
    const LAYER: &'static str;

    /// Whether the points of `feature` are drawn.
    fn draws(&self, _feature: &BucketFeature) -> bool {
        true
    }
}

/// The points of a tile as `L` draws them.
pub(super) struct Points<L>(pub(super) Rc<PointBucket>, pub(super) L);

/// The points that a tile owns. Only the GPU keeps them: the CPU draws few enough to read them again.
pub(super) struct PointBucket {
    /// In drawing order. A feature whose points all lie in the buffer stays, as it may be dragged in.
    features: Vec<BucketFeature>,
    /// Of each feature, in `points`.
    ranges: Vec<Range<usize>>,
    points: Vec<[f32; 2]>,
    pub(super) edits: Edits,
}

/// Marks a point. Spare room has none.
const POINT: u32 = 1 << 31;

impl PointBucket {
    fn new(layer: &Layer, ctx: &Ctx, tf: &TileFeatures, sort_key: Option<&'static str>) -> Self {
        let features = ctx.bucket_features(layer, tf, sort_key);
        let (mut points, mut ranges) = (Vec::with_capacity(features.len()), Vec::with_capacity(features.len()));
        for f in &features {
            let start = points.len();
            points.extend(tf.points_in_tile(f.index).map(|p| p.map(|v| v as f32)));
            ranges.push(start..points.len());
        }
        let patchable = sort_key.is_none_or(|key| layer.layout(key).is_constant());
        Self { features, ranges, points, edits: Edits::new(patchable) }
    }

    /// Read the stale features again. `None` if the bucket must be rebuilt.
    fn patched(mut self, layer: &Layer, ctx: &Ctx, tf: &TileFeatures) -> Option<Self> {
        let (mut new, mut changed) = (Vec::new(), Vec::new());
        for index in self.edits.take_stale() {
            let position = self.features.binary_search_by_key(&index, |f| f.index);
            let feature = ctx.prepare_bucket_feature(layer, tf, index);
            new.clear();
            if feature.is_some() {
                new.extend(tf.points_in_tile(index).map(|p| p.map(|v| v as f32)));
            }
            let slot = match (position, feature) {
                (Ok(slot), Some(feature)) => {
                    self.features[slot] = feature;
                    slot
                }
                // It keeps its place without any points.
                (Ok(slot), None) => slot,
                (Err(_), None) => continue,
                (Err(slot), Some(feature)) if slot == self.features.len() => {
                    self.features.push(feature);
                    self.ranges.push(self.points.len()..self.points.len());
                    slot
                }
                _ => return None,
            };
            let old = self.ranges[slot].clone();
            let (range, unused) = replace(&mut self.points, old, new.len(), new.iter().copied());
            self.ranges[slot] = range;
            self.edits.unused += unused;
            changed.push(slot);
        }
        if self.edits.is_sparse(self.points.len()) {
            return None;
        }
        self.edits.log.record(&changed);
        Some(self)
    }

    /// The points of a tile, with the edits since they were last used.
    pub(super) fn of(layer: &Layer, ctx: &Ctx, tf: &TileFeatures, sort_key: Option<&'static str>) -> Rc<Self> {
        let key = BucketKey::geometry(layer, ctx, &tf.tile);
        if let Some(bucket) = tf.cached_bucket::<Self>(key) {
            if !bucket.edits.is_stale() {
                return bucket;
            }
            drop(bucket);
            if let Some(bucket) = tf.take_bucket::<Self>(key).and_then(|b| b.patched(layer, ctx, tf)) {
                return tf.return_bucket(key, bucket);
            }
        }
        tf.bucket_keyed(key, || Self::new(layer, ctx, tf, sort_key))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.ranges.iter().all(Range::is_empty)
    }

    pub(super) fn features(&self) -> &[BucketFeature] {
        &self.features
    }

    pub(super) fn cache_bytes(&self) -> usize {
        use crate::vec_bytes as bytes;
        bytes(&self.features) + bytes(&self.ranges) + bytes(&self.points)
    }
}

impl<L: PointLayer> Shapes for Points<L> {
    const KIND: &'static str = L::KIND;
    const LAYER: &'static str = L::LAYER;
    /// The center, and the slot with a flag. The shader makes the corners.
    const STRIDE: usize = 3;
    const CLEARS: bool = true;
    const INDEXED: bool = false;
    const CLIPPED: bool = false;
    type Scratch = ();

    fn slots(&self) -> usize {
        self.0.features.len()
    }

    fn mesh_size(&self) -> [usize; 2] {
        [self.0.points.len(), 0]
    }

    fn feature(&self, slot: usize) -> &BucketFeature {
        &self.0.features[slot]
    }

    fn log(&self) -> &ChangeLog<usize> {
        &self.0.edits.log
    }

    fn add(&self, slot: usize, _: u32, mesh: &mut Mesh, _: &mut ()) {
        assert!((slot as u32) < POINT >> 1, "too many points in a tile");
        if !self.1.draws(self.feature(slot)) {
            return;
        }
        let points = &self.0.points[self.0.ranges[slot].clone()];
        mesh.vertices.extend(points.iter().flat_map(|p| [p[0].to_bits(), p[1].to_bits(), slot as u32 | POINT]));
    }
}
