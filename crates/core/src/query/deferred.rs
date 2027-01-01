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
pub(crate) struct Deferred {
    /// Stable slots of all style layers, in draw order.
    order: Vec<usize>,
    built: OnceLock<Built>,
}

struct Built {
    origin: [u32; 2],
    layers: Vec<Arc<LayerIndex>>,
}

/// Lives with the scrolling pixels, including across drags on the same grid.
/// Replaced tiles invalidate it. No extra tiles are fetched for the border.
pub(crate) struct PanHits {
    last_query: [i32; 2],
    saved: Option<PaddedLayers>,
}

impl PanHits {
    pub(crate) fn is_padded(&self) -> bool {
        self.saved.is_some()
    }
}

struct PaddedLayers {
    offset: [i32; 2],
    layers: Vec<(usize, Arc<LayerIndex>)>,
    tiles: Vec<(String, Vec<crate::RenderTile>)>,
}

/// What a frame was drawn from, apart from the state that [`Renderer::settle_hits`] protects.
pub(crate) struct Inputs {
    hits: Arc<Deferred>,
    /// Draw positions of the missing layers.
    layers: Vec<usize>,
    transform: Transform,
    #[cfg(feature = "cpu-extrusion")]
    tiled: bool,
    size: (usize, usize),
    /// The layers that face the camera of a map with terrain, that camera and the size of its view.
    #[cfg(feature = "gpu-prototype")]
    lifted: Option<(Vec<usize>, Transform, (usize, usize))>,
    tiles: Vec<(String, ResolvedTiles)>,
    /// Whether the retained frame lacks the same layers.
    retained: bool,
    scrolling: bool,
}

#[cfg(feature = "gpu-prototype")]
impl Inputs {
    pub(crate) fn id(&self) -> std::sync::Weak<Deferred> {
        Arc::downgrade(&self.hits)
    }

    pub(crate) fn lift(&mut self, layers: Vec<usize>, camera: Transform, size: (usize, usize)) {
        self.lifted = Some((layers, camera, size));
    }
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
        self.vector_origin = built.origin;
        let built = &built.layers;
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
        scrolling: bool,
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
        Some(Inputs {
            hits,
            layers,
            transform: transform.clone(),
            #[cfg(feature = "cpu-extrusion")]
            tiled: self.tiled(),
            size,
            #[cfg(feature = "gpu-prototype")]
            lifted: None,
            tiles: frame.into_tiles(),
            scrolling,
            retained,
        })
    }

    /// Replace the inputs of the last frame, except while its index is still in use.
    #[inline(never)]
    pub(crate) fn keep_hit_inputs(&mut self, inputs: Option<Inputs>) {
        self.hit_inputs.retain_mut(|old| {
            old.retained = false;
            old.scrolling = false;
            Arc::strong_count(&old.hits) > 1
        });
        self.hit_inputs.extend(inputs);
    }

    /// Add the inputs of a GPU frame. The retained CPU frame stays, and may still need its own.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn add_hit_inputs(&mut self, inputs: Option<Inputs>) {
        self.hit_inputs.retain(|old| old.retained || Arc::strong_count(&old.hits) > 1);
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
        let mut background = self.kept.take_pan();
        for inputs in std::mem::take(&mut self.hit_inputs) {
            let mut frame = frame.as_deref_mut().filter(|_| inputs.retained);
            if frame.is_none() && Arc::strong_count(&inputs.hits) == 1 {
                continue;
            }
            if inputs.scrolling
                && let Some(cache) = frame
                    .as_deref_mut()
                    .map(|f| &mut f.pan_hits)
                    .or_else(|| background.as_mut().filter(|b| b.pending.is_none()).map(|b| &mut b.pan_hits))
                && let Some(built) = self.pan_layer_hits(&inputs, cache)
            {
                let _ = inputs.hits.built.set(built);
                continue;
            }
            let built = self.build_hits(&inputs, &inputs.transform, inputs.size);
            if let Some(frame) = frame {
                frame.set_hits(&built);
            }
            #[cfg(feature = "gpu-prototype")]
            for (i, layer) in &built {
                self.gpu.settle(&inputs.hits, self.style.layers[*i].index, layer);
            }
            let _ =
                inputs.hits.built.set(Built { origin: [0, 0], layers: built.into_iter().map(|(_, l)| l).collect() });
        }
        if let Some(background) = background {
            self.kept.keep_pan(background);
        }
    }

    fn build_hits(
        &self,
        inputs: &Inputs,
        transform: &Transform,
        size: (usize, usize),
    ) -> Vec<(usize, Arc<LayerIndex>)> {
        let ctx = self.ctx_for(transform);
        #[cfg(feature = "cpu-extrusion")]
        let ctx = {
            let mut ctx = ctx;
            ctx.tiled = inputs.tiled;
            ctx
        };
        let mut index = FeatureIndex::default();
        #[cfg(feature = "gpu-prototype")]
        {
            index.hides_marks = self.gpu.hides_marks;
        }
        let mut built = Vec::new();
        #[cfg(feature = "gpu-prototype")]
        let lifted = inputs.lifted.as_ref().map(|(layers, camera, size)| (layers, self.ctx_for(camera), *size));
        for &i in &inputs.layers {
            let layer = &self.style.layers[i];
            #[cfg(feature = "gpu-prototype")]
            let lifted = lifted.as_ref().filter(|(layers, ..)| layers.contains(&i));
            #[cfg(feature = "gpu-prototype")]
            let (ctx, size) = lifted.map_or((&ctx, size), |(_, ctx, size)| (ctx, *size));
            #[cfg(not(feature = "gpu-prototype"))]
            let ctx = &ctx;
            if let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s))
                && let Some((_, tiles)) = inputs.tiles.iter().find(|(n, _)| n == name)
            {
                self.index_vector_layer(&mut index, layer, ctx, src, tiles, size);
                #[cfg(feature = "gpu-prototype")]
                if lifted.is_some() {
                    index.set_upright();
                }
                built.extend(index.finish_layer().map(|l| (i, l)));
            }
        }
        built
    }

    fn pan_layer_hits(&self, inputs: &Inputs, cache: &mut Option<Box<PanHits>>) -> Option<Built> {
        let pan = inputs.transform.pan?;
        let (w, h) = inputs.size;
        let border = (w.min(h) / 6).min(64);
        let m = border as i32;
        if border == 0 || pan.offset.iter().any(|v| v.checked_sub(m).is_none()) {
            return None;
        }
        // A one-off click, or queries spaced farther apart than the border,
        // should only pay for the visible area.
        let Some(history) = cache else {
            *cache = Some(Box::new(PanHits { last_query: pan.offset, saved: None }));
            return None;
        };
        let previous = std::mem::replace(&mut history.last_query, pan.offset);
        let fits = history.saved.as_ref().is_some_and(|old| {
            old.offset.iter().zip(pan.offset).all(|(a, b)| a.abs_diff(b) <= m as u32)
                && old.layers.iter().map(|(i, _)| i).eq(&inputs.layers)
                && old.tiles.len() == inputs.tiles.len()
                && old.tiles.iter().all(|(name, ids)| inputs.tiles.iter().any(|(n, t)| n == name && t.tiles == *ids))
        });
        if !fits {
            history.saved = None;
            if previous.iter().zip(pan.offset).any(|(a, b)| a.abs_diff(b) > m as u32) {
                return None;
            }
            // Shift both directions of the transform. Raw feature culling uses
            // the inverse (center), while indexing uses the forward pan offset.
            let mut t = inputs.transform.clone();
            let mut padded = pan;
            padded.offset = pan.offset.map(|v| v - m);
            t.center = padded.center(t.pixel_ratio);
            t.pan = Some(padded);
            history.saved = Some(PaddedLayers {
                offset: pan.offset,
                layers: self.build_hits(inputs, &t, (w + 2 * border, h + 2 * border)),
                tiles: inputs.tiles.iter().map(|(n, t)| (n.clone(), t.tiles.clone())).collect(),
            });
        }
        let old = history.saved.as_ref()?;
        Some(Built {
            origin: std::array::from_fn(|i| (m + (pan.offset[i] - old.offset[i])) as u32),
            layers: old.layers.iter().map(|(_, l)| l.clone()).collect(),
        })
    }
}
