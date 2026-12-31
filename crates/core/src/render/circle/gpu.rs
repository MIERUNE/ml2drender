//! Prototype: the circles of one tile for a GPU, in tile units.
use super::*;
use crate::Error;
use crate::feature_state::FeatureStateKey;
use crate::render::{
    Edits,
    bucket::BucketKey,
    changes::ChangeLog,
    gpu::{HeldTile, Mesh, Shade, Shapes, TileShapes, tile_shapes},
    patch::replace,
};
use crate::tile::RenderTile;
use std::ops::Range;

/// The points that a tile owns. Only the GPU keeps them: the CPU draws few enough to read them again.
pub(crate) struct CircleBucket {
    /// In drawing order. A feature whose points all lie in the buffer stays, as it may be dragged in.
    features: Vec<BucketFeature>,
    /// Of each feature, in `points`.
    ranges: Vec<Range<usize>>,
    points: Vec<[f32; 2]>,
    pub(in crate::render) edits: Edits,
}

/// Marks a point. Spare room has none.
const POINT: u32 = 1 << 31;

/// How far a circle reaches, its soft edge, and where its stroke starts, for the shader.
pub(in crate::render) fn disk([radius, stroke_width, blur]: [f64; 3], pixel_ratio: f64) -> Shade {
    let [radius, stroke_width, blur] = [radius, stroke_width, blur].map(|v| v as f32);
    let total = radius + stroke_width;
    let size = (f64::from(total) * pixel_ratio) as f32;
    // Without an extent the rest may not be a number.
    if !(size > 0. && size.is_finite()) {
        return [if size < 0. { size } else { 0. }, 0., 0., 0.];
    }
    let edge = if stroke_width < 0.01 { -1. } else { radius / total };
    [size, (1. / pixel_ratio as f32 / total).max(blur), edge, 0.]
}

/// Whether circles must be placed in pixels: a tile's own buffer supports neither a rotated view nor
/// circles of another tile between its own.
pub(crate) fn needs_pixels(layer: &Layer, ctx: &Ctx, tiles: &[TileFeatures]) -> bool {
    ctx.transform.bearing_rad != 0.
        || tiles.len() > 1 && !layer.layout(ex::style::Layout::CircleSortKey).is_feature_constant()
}

impl CircleBucket {
    fn new(layer: &Layer, ctx: &Ctx, tf: &TileFeatures) -> Self {
        let sort_key = (*layer.layer_type() == ex::style::LayerType::Circle).then_some("circle-sort-key");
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

    /// The circles of a tile, with the edits since they were last used.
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

    pub(in crate::render) fn with_points(layer: &Layer, ctx: &Ctx, tf: &TileFeatures) -> Option<Rc<Self>> {
        Some(Self::of(layer, ctx, tf)).filter(|bucket| !bucket.points.is_empty())
    }

    #[cfg(test)]
    pub(in crate::render) fn cache_bytes(&self) -> usize {
        use crate::cache_profile::bytes;
        bytes(&self.features) + bytes(&self.ranges) + bytes(&self.points)
    }
}

impl Shapes for CircleBucket {
    const KIND: &'static str = "point";
    const LAYER: &'static str = "circle";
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
        assert!((slot as u32) < POINT >> 1, "too many circles in a tile");
        let points = &self.points[self.ranges[slot].clone()];
        mesh.vertices.extend(points.iter().flat_map(|p| [p[0].to_bits(), p[1].to_bits(), slot as u32 | POINT]));
    }
}

/// The circles of `layer` and how they differ from what is `held`. Not for those that `needs_pixels`.
pub(crate) fn gpu_points<'a>(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    states: &ChangeLog<FeatureStateKey>,
    held: impl Fn(RenderTile) -> Option<&'a HeldTile>,
) -> Result<Vec<TileShapes>, Error> {
    tile_shapes(layer, ctx, tiles, clip, states, held, |tf| CircleBucket::with_points(layer, ctx, tf))
}
