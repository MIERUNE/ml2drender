//! Which pixels and placements survive a change to the renderer.
//!
//! A static tile can keep a prefix below the first label. A glyph-only preview
//! can keep the same background across deliveries, but must place labels again.
//! A settled interactive frame also contains labels, so neither exception applies.
//! Tile eviction and raster crossfade history have independent lifetimes.

use super::{LayerType, OutputReservation, PanBackground, PreparedBase, Renderer, RetainedFrame, Scroll, symbol};

/// A full frame includes labels and has straight alpha. A prefix or background
/// has premultiplied alpha and needs a full placement pass above it.
pub(super) enum FramePlan<'a> {
    Repaint(Box<RetainedFrame>),
    Draw { start: Start<'a>, keep_frame: bool, seed_pan: Option<Box<PanBackground>> },
}

pub(super) enum Start<'a> {
    Clear,
    Prepare(usize, OutputReservation),
    Prepared(Box<PreparedBase>),
    Scroll(Box<PanBackground>, Scroll),
    Fade(usize, &'a [[u8; 4]]),
}

/// Take these before borrowing the camera for DrawView. The fade background
/// is borrowed from the animation clock and can survive many draws.
pub(super) struct Candidates {
    prepared: Option<Box<PreparedBase>>,
    pan: Option<Box<PanBackground>>,
    retained: Option<Box<RetainedFrame>>,
}

impl Candidates {
    pub(super) fn plan<'a>(
        self,
        renderer: &Renderer,
        [w, h]: [usize; 2],
        prepare: Option<(usize, OutputReservation)>,
        symbols: Option<&'a symbol::fade::Fades>,
        raster_clock: bool,
    ) -> FramePlan<'a> {
        if let Some((stop, reservation)) = prepare {
            return FramePlan::Draw { start: Start::Prepare(stop, reservation), keep_frame: false, seed_pan: None };
        }

        let animated = symbols.is_some() || raster_clock;
        let prepared =
            self.prepared.filter(|base| base.ticket == renderer.clock && !animated && !renderer.queries_enabled);
        // This is permission to save. Placement and drawing can still start
        // a fade, so check both clocks again before committing the frame.
        let keep_frame = !symbols.is_some_and(|f| f.pending) && renderer.dirty_region_eligible(w, h);
        if let Some(mut frame) = self.retained
            && keep_frame
            && prepared.is_none()
            && renderer.prepare_redraw(&mut frame, w, h, renderer.queries_enabled, symbols.is_some())
        {
            return FramePlan::Repaint(frame);
        }

        // The first eligible pan has no pixels yet. Record its background
        // at the symbol boundary even if a stationary fade supplied the pixels.
        let mut seed_pan = None;
        if let Some(mut base) = self.pan
            && animated
            && (!renderer.preview || renderer.glyph_preview)
            && let Some(shift) = base.pending.take()
        {
            if !base.pixels.is_empty() {
                return FramePlan::Draw { start: Start::Scroll(base, shift), keep_frame, seed_pan: None };
            }
            seed_pan = Some(base);
        }
        let start = if let Some(base) = prepared {
            Start::Prepared(base)
        } else if let Some((stop, pixels)) = symbols.and_then(|f| f.background.as_ref())
            && renderer.can_use_fade_pixels()
        {
            Start::Fade(*stop, pixels)
        } else {
            Start::Clear
        };
        FramePlan::Draw { start, keep_frame, seed_pan }
    }
}

impl Renderer {
    pub(super) fn take_frame_candidates(&mut self) -> Candidates {
        Candidates {
            prepared: self.prepared_base.take(),
            pan: self.pan_background.take(),
            retained: self.retained_frame.take(),
        }
    }

    fn can_use_fade_pixels(&self) -> bool {
        #[cfg(feature = "scene-capture")]
        if self.scene_capture {
            return false;
        }
        !self.queries_enabled
    }

    /// Only a direct globe has no intermediate picture to restore. A heatmap
    /// carries extra compositing state, and the stationary copy is capped at 16 MiB.
    pub(super) fn can_save_fade_pixels(
        &self,
        fades: &symbol::fade::Fades,
        start: usize,
        direct: bool,
        pixels: usize,
    ) -> bool {
        ((fades.stationary && fades.pending) || (self.glyph_preview && fades.waiting_for_glyphs))
            && start == 0
            && self.can_use_fade_pixels()
            && direct
            && pixels <= 4 * 1024 * 1024
            && !self.style.layers.iter().any(|l| l.layer_type() == &LayerType::Heatmap)
    }
}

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
        self.pan_background = None;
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

    /// Glyphs alone cannot change the layers below the first symbol. A shared URL
    /// that also supplies scene data is invalidated separately by provide_resource.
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
