//! Picking hits built after the draw: on the first query, or just before their inputs change.
//! Most frames of a pan or zoom are replaced before anyone queries them.
use super::{FeatureIndex, LayerIndex};
use crate::{
    Renderer,
    retained::RetainedFrame,
    tile::Transform,
    tile_resolution::{FrameTiles, ResolvedTiles},
};
use std::sync::{Arc, OnceLock};

/// The vector layers missing from a [`FeatureIndex`]. An index can move to another thread, so the
/// tiles stay in the renderer.
pub(super) struct Deferred {
    /// Stable slots of all style layers, in draw order.
    order: Vec<usize>,
    built: OnceLock<Vec<Arc<LayerIndex>>>,
}

/// What a frame was drawn from, apart from the state that [`Renderer::settle_hits`] protects.
pub(crate) struct Inputs {
    hits: Arc<Deferred>,
    /// Draw positions of the missing layers.
    layers: Vec<usize>,
    transform: Transform,
    size: (usize, usize),
    tiles: Vec<(String, ResolvedTiles)>,
    /// Whether the retained frame lacks the same layers.
    retained: bool,
}

impl FeatureIndex {
    /// Leave a vector layer out if this frame defers them.
    pub(crate) fn skip(&mut self, position: usize) -> bool {
        if self.defer {
            self.finish();
            self.skipped.push(position);
        }
        self.defer
    }

    /// Whether to call [`Renderer::settle_hits`] before the next query.
    pub fn awaits_hits(&self) -> bool {
        self.deferred.as_ref().is_some_and(|d| d.built.get().is_none())
    }

    /// Insert the layers built since the draw.
    pub fn complete(&mut self) {
        let Some(built) = self.deferred.as_ref().and_then(|d| d.built.get()) else { return };
        let order = self.deferred.as_ref().map_or(&[][..], |d| &d.order);
        let mut layers = Vec::with_capacity(self.layers.len() + built.len());
        for slot in order {
            layers.extend(built.iter().chain(&self.layers).find(|l| l.style_layer == *slot).cloned());
        }
        self.layers = layers;
        self.deferred = None;
    }
}

impl Renderer {
    /// Opt in to build circle, fill and line hits only when needed. Call [`Renderer::settle_hits`]
    /// before querying an index that [awaits hits](FeatureIndex::awaits_hits), and before dropping
    /// a renderer whose indexes stay in use.
    pub fn defer_feature_hits(&mut self) {
        self.defer_hits = true;
    }

    /// Whether the next frame can leave out its vector hits. After an edit at rest the following
    /// edit would need them, and patching the last ones is cheaper.
    pub(crate) fn can_defer_hits(&self) -> bool {
        self.defer_hits
            && self.camera_moved
            && self.keep_buckets
            && !self.projection.is_active()
            && self.paint_transitions.is_empty()
    }

    #[inline(never)]
    pub(crate) fn defer_hits(
        &self,
        index: &mut FeatureIndex,
        (transform, size, retained): (&Transform, (usize, usize), bool),
        frame: FrameTiles,
    ) -> Option<Inputs> {
        index.defer = false;
        if index.skipped.is_empty() {
            return None;
        }
        index.set_clip([0, 0, size.0, size.1]);
        let order = self.style.layers.iter().map(|l| l.index).collect();
        let hits = Arc::new(Deferred { order, built: OnceLock::new() });
        index.deferred = Some(Arc::clone(&hits));
        let layers = std::mem::take(&mut index.skipped);
        Some(Inputs { hits, layers, transform: transform.clone(), size, tiles: frame.into_tiles(), retained })
    }

    /// Replace the inputs of the last frame, except while its index is still in use.
    #[inline(never)]
    pub(crate) fn keep_hit_inputs(&mut self, inputs: Option<Inputs>) {
        self.hit_inputs.retain_mut(|old| {
            old.retained = false;
            Arc::strong_count(&old.hits) > 1
        });
        self.hit_inputs.extend(inputs);
    }

    /// Build the hits that indexes still in use left out. Everything but the camera must be as drawn,
    /// so whatever changes the style, its state, images or sources calls this first.
    pub fn settle_hits(&mut self) {
        if !self.hit_inputs.is_empty() {
            let mut frame = self.kept.take_retained();
            self.settle_hits_with(frame.as_deref_mut());
            if let Some(frame) = frame {
                self.kept.settle(frame);
            }
        }
    }

    #[inline(never)]
    pub(crate) fn settle_hits_with(&mut self, mut frame: Option<&mut RetainedFrame>) {
        for inputs in std::mem::take(&mut self.hit_inputs) {
            let frame = frame.as_deref_mut().filter(|_| inputs.retained);
            if frame.is_none() && Arc::strong_count(&inputs.hits) == 1 {
                continue;
            }
            let ctx = self.ctx_for(&inputs.transform);
            let mut index = FeatureIndex::default();
            let mut built = Vec::new();
            for &i in &inputs.layers {
                let layer = &self.style.layers[i];
                if let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s))
                    && let Some((_, tiles)) = inputs.tiles.iter().find(|(n, _)| n == name)
                {
                    self.index_vector_layer(&mut index, layer, &ctx, src, tiles, inputs.size);
                    built.extend(index.finish_layer().map(|l| (i, l)));
                }
            }
            if let Some(frame) = frame {
                frame.set_hits(&built);
            }
            let _ = inputs.hits.built.set(built.into_iter().map(|(_, l)| l).collect());
        }
    }
}
