//! Which pixels and placements survive a change to the renderer.
//!
//! A static tile can keep a prefix below the first label. A glyph-only preview
//! can keep the same background across deliveries, but must place labels again.
//! A settled interactive frame also contains labels, so neither exception applies.
//! Tile eviction and raster crossfade history have independent lifetimes.

use super::{LayerType, OutputReservation, Renderer, RetainedFrame, coalesce_within_budget};

impl Renderer {
    // Keep fade history for cross-tile matching, but never reuse pixels
    // across changes to the camera, resources or rendering options.
    // State setters must also invalidate placements and background pixels,
    // even when a paint-only update leaves all geometry buckets valid.
    pub(super) fn invalidate_frame(&mut self) {
        self.prepared_base = None;
        self.invalidate_placement();
    }

    fn invalidate_placement(&mut self) {
        self.retained_frame = None;
        if let Some(fades) = &mut self.fades {
            fades.invalidate_frame();
        }
    }

    /// Changes to symbol layout or images also retire the previous matching history.
    /// The caller knows whether outstanding glyph requests still apply.
    pub(super) fn reset_symbol_layout(&mut self) {
        *self.glyph_plan.get_mut() = None;
        self.fades = None;
        self.invalidate_frame();
    }

    pub(super) fn glyph_source_changed(&mut self) {
        self.glyph_urls.get_mut().clear();
        *self.glyph_plan.get_mut() = None;
        self.invalidate_placement();
    }

    /// Local, external and URL-backed glyphs all affect the same placement.
    pub(super) fn glyphs_arrived(&mut self) {
        if let Some(fades) = &mut self.fades
            && fades.waiting_for_glyphs
        {
            self.retained_frame = None;
            fades.placed = None;
        } else {
            self.invalidate_placement();
        }
    }

    /// Coalesce dirty rectangles, enforce the count/area budget, invalidate staged base caches,
    /// and re-install `rf` on `self`. Returning `false` drops `rf` so the next render draws fresh.
    pub(super) fn finish_dirty_rects(&mut self, mut rf: Box<RetainedFrame>, mut rects: Vec<[usize; 4]>) -> bool {
        if !coalesce_within_budget(&mut rects, rf.w, rf.h) {
            return false;
        }
        self.prepared_base = None;
        if let Some(fades) = &mut self.fades {
            fades.background = None;
        }
        rf.dirty = Some(rects);
        self.retained_frame = Some(rf);
        true
    }

    /// Release the waiting output of a cancelled draw on a retained renderer.
    #[doc(hidden)]
    pub fn discard_base(&mut self, ticket: u64) {
        if self.prepared_base.as_ref().is_some_and(|base| base.ticket == ticket) {
            self.prepared_base = None;
        }
    }

    /// Paint the portion below labels while a static tile waits for glyphs.
    #[doc(hidden)]
    pub fn prepare_base(&mut self) -> bool {
        // A pixel-only prefix cannot replay the geometry into a captured scene.
        #[cfg(feature = "scene-capture")]
        if self.scene_capture {
            return false;
        }
        if !self.tiled()
            || self.projected.is_some()
            || self.export.is_some()
            || self.queries_enabled
            || !self.paint_transitions.is_empty()
            || self.fades.is_some()
            || self.raster_fades.is_some()
            || self.prepared_base.is_some()
            || (self.view.width as f64 * self.view.pixel_ratio).round()
                * (self.view.height as f64 * self.view.pixel_ratio).round()
                > 1_048_576.
            || !self.frame_needs().glyph_only
        {
            return false;
        }
        let ctx = self.eval_context(self.transform.zoom);
        // Heatmaps carry state across layers that a pixel snapshot cannot restore.
        let mut stop = None;
        for (i, layer) in self.style.layers.iter().enumerate() {
            if layer.is_hidden(&ctx) {
                continue;
            }
            match layer.layer_type() {
                LayerType::Symbol => {
                    stop.get_or_insert(i);
                }
                LayerType::Heatmap => return false,
                _ => {}
            }
        }
        let Some(stop) = stop.filter(|i| *i > 0) else { return false };
        // Another renderer may have started since this draw reserved its frame.
        // Never allocate a second waiting output or queue behind the first one.
        let reservation = self
            .output_space
            .as_mut()
            .and_then(std::cell::OnceCell::get_mut)
            .and_then(|space| space.reservation.take())
            .or_else(OutputReservation::acquire);
        let Some(reservation) = reservation else { return false };
        self.render_inner(None, None, None, Some((stop, reservation))).is_ok() && self.prepared_base.is_some()
    }
}
