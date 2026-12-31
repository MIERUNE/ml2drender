//! Which pixels and placements survive a change to the renderer.
//!
//! A static tile can keep a prefix below the first label. A glyph-only preview
//! can keep the same background across deliveries, but must place labels again.
//! A settled interactive frame also contains labels, so neither exception applies.
//! Tile eviction and raster crossfade history have independent lifetimes.

use super::{
    LayerType, OutputReservation, PreparedBase, Renderer, RetainedFrame, Transform, View,
    retained::{PanBackground, Scroll},
    symbol,
};

// Keep the hits and pixels below the first symbol together. Symbols and
// overlays still get fresh query records above this prefix.
pub(super) struct FadeBackground {
    pub stop: usize,
    pub pixels: Vec<[u8; 4]>,
    pub queries: Vec<std::sync::Arc<crate::query::LayerIndex>>,
}

/// Policy flags controlling when settled frames are retained for partial redraws.
#[derive(Default)]
pub(super) struct RetainedPolicy {
    pub(super) seen_interactive_edit: bool,
    pub(super) retain_for_view: bool,
    pub(super) redraw_transitions: bool,
}

impl RetainedPolicy {
    pub(super) fn should_retain(&self) -> bool {
        self.seen_interactive_edit || self.retain_for_view
    }

    pub(super) fn allows_transition_reuse(&self) -> bool {
        !self.redraw_transitions
    }

    pub(super) fn on_camera_rebuild(&mut self) {
        self.retain_for_view = false;
    }

    pub(super) fn mark_interactive_edit(&mut self) {
        self.seen_interactive_edit = true;
    }

    pub(super) fn opt_in_view(&mut self) {
        self.retain_for_view = true;
    }

    pub(super) fn set_redraw_transitions(&mut self, redraw: bool) {
        self.redraw_transitions = redraw;
    }
}

/// Only reusable pixels live here. Matching history, collision placement and
/// the reservation for an empty output buffer have different lifetimes.
#[derive(Default)]
pub(super) struct KeptPixels {
    prepared: Option<Box<PreparedBase>>,
    pan: Option<Box<PanBackground>>,
    fade: Option<Box<FadeBackground>>,
    retained: Option<Box<RetainedFrame>>,
}

pub(super) enum Change {
    Scene,
    GlyphSource,
    GlyphArrival,
    Preview { glyph_wait: bool },
    Repaint(Box<RetainedFrame>),
    TransitionStep,
    FirstClock,
    EndFade,
    EmptyProjection,
}

impl KeptPixels {
    pub(super) fn retained(&self) -> Option<&RetainedFrame> {
        self.retained.as_deref()
    }

    /// The caller either installs the dirty frame or falls back to a full draw.
    pub(super) fn take_retained(&mut self) -> Option<Box<RetainedFrame>> {
        self.retained.take()
    }

    pub(super) fn settle(&mut self, frame: Box<RetainedFrame>) {
        self.retained = Some(frame);
    }

    pub(super) fn prepare(&mut self, base: PreparedBase) {
        self.prepared = Some(Box::new(base));
    }

    pub(super) fn save_backgrounds(&mut self, pan: Option<Box<PanBackground>>, fade: Option<FadeBackground>) {
        if pan.is_some() || !self.pan.as_ref().is_some_and(|b| b.resting.is_some()) {
            self.pan = pan;
        }
        if let Some(background) = fade {
            self.fade = Some(Box::new(background));
        }
    }

    /// Temporarily detach the background while settling queries. This must
    /// preserve resting pixels even if the current view is not a drag.
    pub(super) fn take_pan(&mut self) -> Option<Box<PanBackground>> {
        self.pan.take()
    }

    /// The background of a drag that is going on or resting. Other pans keep theirs only
    /// until something changes.
    pub(super) fn take_drag(&mut self, transform: &Transform) -> Option<Box<PanBackground>> {
        self.take_pan().filter(|b| transform.pan.is_some() || b.resting.is_some())
    }

    /// Keep the background of a drag across a delivery that only changed the tiles it recorded.
    pub(super) fn keep_pan(&mut self, pan: Box<PanBackground>) {
        self.pan = Some(pan);
    }

    #[cfg(test)]
    pub(super) fn pan(&self) -> Option<&PanBackground> {
        self.pan.as_deref()
    }

    #[cfg(test)]
    pub(super) fn prepared(&self) -> Option<&PreparedBase> {
        self.prepared.as_deref()
    }

    #[cfg(test)]
    pub(super) fn fade(&self) -> Option<&FadeBackground> {
        self.fade.as_deref()
    }
}

pub(super) struct PanCandidates {
    old_t: Transform,
    background: Option<Box<PanBackground>>,
    saved_rf: Option<Box<RetainedFrame>>,
}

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
    /// The background, its shift, and more pixels to repaint after it.
    Scroll(Box<PanBackground>, Scroll, Vec<[usize; 4]>),
    Fade(&'a FadeBackground),
}

/// Take these before borrowing the camera for DrawView. The fade background
/// stays in KeptPixels and can be borrowed across many draws.
pub(super) struct Candidates {
    prepared: Option<Box<PreparedBase>>,
    pan: Option<Box<PanBackground>>,
    retained: Option<Box<RetainedFrame>>,
}

impl Candidates {
    pub(super) fn plan<'a>(
        self,
        renderer: &'a Renderer,
        [w, h]: [usize; 2],
        prepare: Option<(usize, OutputReservation)>,
        symbols: Option<&symbol::fade::Fades>,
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
        // Save only the background while panning. Once the gesture ends,
        // an edited map can retain a settled frame for partial redraws again.
        let mut seed_pan = None;
        if let Some(mut base) = self.pan
            && animated
            && (!renderer.preview || renderer.glyph_preview || renderer.transform.pan.is_some())
            // Without a shift the pixels already match this camera.
            && let Some(shift) =
                base.pending.take().or_else(|| renderer.transform.pan.is_some().then(|| Scroll::new((0, 0))))
        {
            let arrived = std::mem::take(&mut base.arrived);
            if !base.pixels.is_empty() {
                if let Some(rects) = renderer.arrived_rects(&arrived, w, h) {
                    let start = Start::Scroll(base, shift, rects);
                    return FramePlan::Draw { start, keep_frame: false, seed_pan: None };
                }
                base.pixels.clear();
            }
            seed_pan = Some(base);
        }
        let start = if let Some(base) = prepared {
            Start::Prepared(base)
        } else if let Some(base) = symbols.and(renderer.kept.fade.as_deref())
            && renderer.can_use_fade_pixels()
        {
            Start::Fade(base)
        } else {
            Start::Clear
        };
        FramePlan::Draw { start, keep_frame: keep_frame && seed_pan.is_none(), seed_pan }
    }
}

impl Renderer {
    pub(super) fn take_frame_candidates(&mut self) -> Candidates {
        Candidates {
            prepared: self.kept.prepared.take(),
            pan: self.kept.pan.take_if(|b| b.resting.is_none()),
            retained: self.kept.retained.take(),
        }
    }

    fn can_use_fade_pixels(&self) -> bool {
        #[cfg(feature = "scene-capture")]
        {
            !self.scene_capture
        }
        #[cfg(not(feature = "scene-capture"))]
        {
            true
        }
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
    // A camera rebuild invalidates the old frame. Only a potential translation
    // can carry these candidates across it, and the new transform must agree.
    pub(super) fn take_pan_candidates(&mut self) -> PanCandidates {
        PanCandidates {
            old_t: self.transform.clone(),
            background: self.kept.pan.take(),
            saved_rf: self.kept.retained.take(),
        }
    }

    pub(super) fn restore_pan(&mut self, pan: PanCandidates, view: View) {
        let PanCandidates { mut old_t, mut background, mut saved_rf } = pan;
        if self.pixel_pan.is_some() {
            if let Some(resting) = background.as_mut().and_then(|b| b.resting.take()) {
                old_t = resting;
                // The settled frame shows the exact view instead.
                saved_rf = None;
                if old_t.pan == self.transform.pan {
                    // The drag starts where the last one ended.
                    let stop = self.scrollable_layers(view.zoom, true);
                    self.kept.pan = background.filter(|b| Some(b.stop) == stop);
                    return;
                }
            }
        } else if let Some(b) = background.as_mut()
            && b.pending.is_none()
            && !b.pixels.is_empty()
            && !self.projection.is_active()
        {
            if old_t.pan.is_some() {
                b.resting = Some(old_t.clone());
            }
            // The last move of a fast drag may only be drawn at rest. From more than half a
            // viewport away, the next drag could not use these pixels.
            let t = &self.transform;
            let near = |a: &Transform| (0..2).all(|i| (a.center[i] - t.center[i]).abs() <= [t.width, t.height][i] / 2.);
            if b.resting.as_ref().is_some_and(near) {
                self.kept.pan = background;
                return;
            }
            // These pixels belong to the resting camera, not to `old_t`.
            if b.resting.is_some() {
                background = None;
            }
        }
        if !self.projection.is_active()
            && let Some(shift) = self.scroll_blit_shift(&old_t)
            && let Some(stop) = self.scrollable_layers(view.zoom, self.pixel_pan.is_some())
        {
            // With symbols, direct pixel pans can rebuild hits over the whole viewport.
            // Ordinary camera changes still favor an edited map's settled frame.
            if stop == self.style.layers.len() {
                self.retained_policy.opt_in_view();
                if let Some(rf) = saved_rf
                    && let Some(scroll) = self.pan_scroll(&old_t, shift)
                {
                    let _ = self.try_scroll_blit(rf, scroll);
                }
            } else if (self.pixel_pan.is_some()
                || (!self.retained_policy.seen_interactive_edit && !self.queries_enabled))
                && (self.fades.is_some() || self.raster_fades.is_some())
                && self.can_retain_pixels(
                    (view.width as f64 * view.pixel_ratio).round() as usize,
                    (view.height as f64 * view.pixel_ratio).round() as usize,
                )
            {
                let base = background
                    .filter(|b| b.stop == stop && b.pending.is_none())
                    .and_then(|mut b| {
                        b.pending = Some(self.pan_scroll(&old_t, shift)?);
                        Some(b)
                    })
                    .unwrap_or_else(|| {
                        Box::new(PanBackground {
                            pan_hits: None,
                            stop,
                            pixels: Vec::new(),
                            pending: Some(Scroll::new(shift)),
                            arrived: Vec::new(),
                            resting: None,
                        })
                    });
                self.kept.pan = Some(base);
            }
        }
    }

    pub(super) fn invalidate_frame(&mut self) {
        self.change_pixels(Change::Scene);
    }

    /// Invalidate placement together with its pixels, preserving cross-tile
    /// matching history. A bounded repaint replaces every other candidate.
    pub(super) fn change_pixels(&mut self, change: Change) {
        let waiting = || self.fades.as_ref().is_some_and(|f| f.waiting_for_glyphs);
        let kept = &mut self.kept;
        match change {
            Change::Scene => {
                *kept = KeptPixels::default();
                self.invalidate_placement();
            }
            Change::GlyphArrival if waiting() => {
                kept.retained = None;
                if let Some(fades) = &mut self.fades {
                    fades.placed = None;
                }
            }
            Change::GlyphSource | Change::GlyphArrival => {
                // Glyphs only change the labels above the background of a drag.
                let pan = kept.take_drag(&self.transform);
                *kept = KeptPixels { prepared: kept.prepared.take(), pan, ..Default::default() };
                self.invalidate_placement();
            }
            Change::Preview { glyph_wait: true } if waiting() => {}
            Change::Preview { .. } => {
                // A missing tile shows resident data cut to its own area, so that a drag can go on
                // shifting the background. `provide_resource` decides what an arrival changes.
                let pan = kept.take_drag(&self.transform);
                *kept = KeptPixels { pan, ..Default::default() };
                self.invalidate_placement();
            }
            Change::Repaint(frame) => *kept = KeptPixels { retained: Some(frame), ..Default::default() },
            Change::TransitionStep => kept.pan = None,
            Change::FirstClock => kept.retained = None,
            Change::EndFade => kept.fade = None,
            Change::EmptyProjection => {
                kept.prepared = None;
                kept.pan = None;
                kept.fade = None;
            }
        }
    }

    fn invalidate_placement(&mut self) {
        if let Some(fades) = &mut self.fades {
            fades.invalidate_frame();
        }
    }

    /// Changes to symbol layout or images also retire the previous matching history.
    /// The caller knows whether outstanding glyph requests still apply.
    pub(super) fn reset_symbol_layout(&mut self) {
        self.glyphs.invalidate_plan();
        self.fades = None;
        self.invalidate_frame();
    }

    pub(super) fn glyph_source_changed(&mut self) {
        self.glyphs.clear_requests();
        self.change_pixels(Change::GlyphSource);
    }

    /// Glyphs alone cannot change the layers below the first symbol. A shared URL
    /// that also supplies scene data is invalidated separately by provide_resource.
    pub(super) fn glyphs_arrived(&mut self) {
        self.change_pixels(Change::GlyphArrival);
    }

    /// Release the waiting output of a cancelled draw on a retained renderer.
    #[doc(hidden)]
    pub fn discard_base(&mut self, ticket: u64) {
        if self.kept.prepared.as_ref().is_some_and(|base| base.ticket == ticket) {
            self.kept.prepared = None;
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
            || self.projection.is_active()
            || self.export.is_some()
            || self.queries_enabled
            || !self.paint_transitions.is_empty()
            || self.fades.is_some()
            || self.raster_fades.is_some()
            || self.kept.prepared.is_some()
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
        let reservation = self.output_space.take_reservation().or_else(OutputReservation::acquire);
        let Some(reservation) = reservation else { return false };
        self.render_inner(None, None, None, Some((stop, reservation)), None).is_some() && self.kept.prepared.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_lifetimes_do_not_depend_on_other_caches_being_empty() {
        // Deliberately populate all slots, including combinations excluded
        // by today's planner. Each change must retire stale pixels on its own.
        let frame = || {
            RetainedFrame::settled(Default::default(), (0, 0), Default::default(), None, Vec::new(), Default::default())
        };
        let mut dirty = frame();
        dirty.dirty = Some(vec![[0, 0, 1, 1]]);
        let cases: [(_, &[&str]); 9] = [
            (Change::Scene, &[]),
            (Change::GlyphSource, &["prepared"]),
            (Change::GlyphArrival, &["prepared"]),
            (Change::Preview { glyph_wait: false }, &[]),
            (Change::TransitionStep, &["prepared", "fade", "retained"]),
            (Change::EndFade, &["prepared", "pan", "retained"]),
            (Change::FirstClock, &["prepared", "pan", "fade"]),
            (Change::EmptyProjection, &["retained"]),
            (Change::Repaint(dirty), &["dirty"]),
        ];
        for (change, expected) in cases {
            let mut r = Renderer::new(r#"{"version":8,"sources":{},"layers":[]}"#, View::tile(0, 0, 0, 512)).unwrap();
            r.kept.prepare(PreparedBase {
                ticket: 0,
                next_layer: 0,
                pixels: Vec::new(),
                _reservation: OutputReservation::acquire().unwrap(),
            });
            r.kept.pan = Some(Box::new(PanBackground {
                pan_hits: None,
                stop: 0,
                pixels: vec![[0; 4]],
                pending: None,
                arrived: Vec::new(),
                resting: None,
            }));
            r.kept.fade = Some(Box::new(FadeBackground { stop: 0, pixels: vec![[0; 4]], queries: Vec::new() }));
            r.kept.settle(frame());
            r.change_pixels(change);
            let KeptPixels { prepared, pan, fade, retained } = &r.kept;
            let mut actual = Vec::new();
            if prepared.is_some() {
                actual.push("prepared");
            }
            if pan.is_some() {
                actual.push("pan");
            }
            if fade.is_some() {
                actual.push("fade");
            }
            if let Some(rf) = retained {
                actual.push(if rf.dirty.is_some() { "dirty" } else { "retained" });
            }
            assert_eq!(actual, expected);
        }
    }
}
