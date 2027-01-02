//! Draw a still picture in horizontal bands that reuse one small buffer.
//!
//! The pixels of a large picture take more memory than what the map needs to draw them. An encoder that takes rows can
//! write the file from bands, so that only one band of pixels is ever held.

use crate::{
    Error, FrameOutput, FrameTiles, HashMap, LayerPass, LayerType, Renderer, draw_view, frame_cache::Change,
    layer_draw, render,
};
use std::rc::Rc;

/// Smaller pictures are drawn at once. Bands repeat a part of the work for each layer and save little there.
const LARGE: usize = 1 << 21;
/// The pixels of a band, 4 MiB. Blurred heatmaps and buildings are kept from one band to the next.
const BAND: usize = 1 << 20;

/// A file format whose encoder takes rows.
#[derive(Clone, Copy, Debug)]
pub enum RowFormat {
    Png,
    /// Lossy WebP with a quality of up to 100.
    Webp(u8),
}

impl RowFormat {
    /// For bindings: lossy WebP of a quality of up to 100, or PNG above.
    #[doc(hidden)]
    pub fn from_quality(quality: u32) -> Self {
        u8::try_from(quality).ok().filter(|q| *q <= 100).map_or(Self::Png, Self::Webp)
    }
}

/// A picture from [`Renderer::render_still`].
pub enum Still {
    /// The pieces of the finished file, in order.
    Encoded(Vec<Vec<u8>>),
    /// RGBA8 pixels that are left to encode.
    Pixels(FrameOutput),
}

impl Still {
    /// For bindings: the finished file with `true`, or the pixels with `false`.
    #[doc(hidden)]
    pub fn into_bytes(self) -> (Vec<u8>, bool) {
        match self {
            Self::Encoded(pieces) => (pieces.concat(), true),
            Self::Pixels(pixels) => (pixels.into_bytes(), false),
        }
    }
}

enum Encoder {
    /// With the finished pieces of the file. Joined while they come in, a large file would be there twice whenever its
    /// buffer grows.
    Png(Box<ml2d_png::RowEncoder>, Vec<Vec<u8>>),
    Webp(Box<ml2d_webp::LossyRowEncoder>),
}

impl Encoder {
    fn start(format: RowFormat, [w, h]: [usize; 2], opaque: bool) -> Result<Self, Error> {
        let (w, h) = (w as u32, h as u32);
        match format {
            RowFormat::Png => {
                ml2d_png::RowEncoder::start(w, h, opaque).map(|e| Self::Png(Box::new(e), Vec::new())).map_err(failed)
            }
            // The alpha channel is only written once a pixel needs it.
            RowFormat::Webp(quality) => {
                ml2d_webp::LossyRowEncoder::start(w, h, false, quality).map(|e| Self::Webp(Box::new(e))).map_err(failed)
            }
        }
    }

    fn push(&mut self, rows: &[u8]) -> Result<(), Error> {
        match self {
            Self::Png(e, pieces) => {
                e.push_rows(rows).map_err(failed)?;
                let mut piece = e.take().map_err(failed)?;
                piece.shrink_to_fit();
                pieces.push(piece);
                Ok(())
            }
            Self::Webp(e) => e.push_rows(rows).map_err(failed),
        }
    }

    fn finish(self) -> Result<Vec<Vec<u8>>, Error> {
        match self {
            Self::Png(e, mut pieces) => {
                pieces.push(e.finish().map_err(failed)?);
                Ok(pieces)
            }
            Self::Webp(e) => e.finish().map(|file| vec![file]).map_err(failed),
        }
    }
}

fn failed(e: impl std::fmt::Display) -> Error {
    Error::ImageEncoding(e.to_string())
}

impl Renderer {
    /// Like [`Self::render_output`], for a caller that wants a file. A large picture is encoded while it is drawn. The
    /// file is that of its pixels, except that a PNG has its data in several chunks.
    #[doc(hidden)]
    pub fn render_still(&mut self, oldest: u64, format: RowFormat) -> Result<Still, Error> {
        #[cfg(feature = "gpu-prototype")]
        self.forget_larger_picture();
        if let Some([w, h]) = self.still_size().filter(|[w, h]| w * h > LARGE)
            && let Some(file) = self.encode_bands(oldest, [w, h], BAND.div_ceil(w), format)?
        {
            return Ok(Still::Encoded(file));
        }
        self.render_output(oldest).map(Still::Pixels)
    }

    /// The size of a picture without its margin. `None` if nothing of its projection shows.
    pub(crate) fn still_size(&self) -> Option<[usize; 2]> {
        if self.active_warp().is_some_and(|w| w.is_empty()) {
            return None;
        }
        let view = draw_view::DrawView::new(self, &self.band_layers());
        Some(view.output_size().map(|v| v.saturating_sub(2 * view.margin)))
    }

    /// The file of a picture drawn in bands of `rows`. `None` if the view needs the whole picture at once.
    pub(crate) fn encode_bands(
        &mut self,
        oldest: u64,
        size: [usize; 2],
        rows: usize,
        format: RowFormat,
    ) -> Result<Option<Vec<Vec<u8>>>, Error> {
        // A PNG begins with whether it has an alpha channel. Most maps show in the first band if they need one. The
        // others start again.
        for alpha in [false, true] {
            let mut encoder: Option<(Encoder, bool)> = None;
            let mut result = Ok(());
            let mut late_alpha = false;
            let drawn = self.render_bands(oldest, rows, &mut |px| {
                let clear = matches!(format, RowFormat::Png) && px.iter().any(|p| p[3] != 255);
                let opaque = match &encoder {
                    None => !alpha && !clear,
                    Some((_, opaque)) => *opaque,
                };
                late_alpha = opaque && clear;
                if late_alpha {
                    return false;
                }
                result = match &mut encoder {
                    Some((e, _)) => e.push(px.as_flattened()),
                    None => Encoder::start(format, size, opaque)
                        .and_then(|e| encoder.insert((e, opaque)).0.push(px.as_flattened())),
                };
                result.is_ok()
            })?;
            result?;
            if !drawn {
                return Ok(None);
            }
            if !late_alpha {
                return encoder.map(|(e, _)| e.finish()).transpose();
            }
        }
        unreachable!("a picture with an alpha channel takes any pixel")
    }

    /// Hands straight RGBA rows to `sink`, top band first, until it returns false. Draws nothing and returns false for a
    /// view that needs the whole picture at once.
    #[doc(hidden)]
    pub fn render_bands(
        &mut self,
        oldest: u64,
        rows: usize,
        sink: &mut dyn FnMut(&[[u8; 4]]) -> bool,
    ) -> Result<bool, Error> {
        #[cfg(feature = "gpu-prototype")]
        self.forget_larger_picture();
        // Nothing of this projection shows. The ordinary path has no picture to draw either.
        if self.active_warp().is_some_and(|w| w.is_empty()) {
            return Ok(false);
        }
        #[cfg(feature = "scene-capture")]
        if self.scene_capture {
            return Ok(false);
        }
        let visible = self.band_layers();
        // Seen from above, the buildings in the clip decide how roofs are composited and how far shadows reach.
        // Map tiles are small, so bands would save little there.
        let extrusions = |(l, v): (&crate::style::Layer, &bool)| *v && *l.layer_type() == LayerType::FillExtrusion;
        if self.tiled() && self.style.layers.iter().zip(&visible).any(extrusions) {
            return Ok(false);
        }
        self.begin_bands(oldest)?;
        self.draw_bands(visible, rows, sink);
        Ok(true)
    }

    /// What a frame changes in the renderer before it draws.
    pub(crate) fn begin_bands(&mut self, oldest: u64) -> Result<(), Error> {
        self.validate_batches()?;
        if !self.frame_needs().is_empty() {
            return Err(Error::NotReady);
        }
        // No pixels are kept that a later frame could start from.
        self.change_pixels(Change::Scene);
        self.fades = None;
        self.raster_fades = None;
        self.step_paint_transitions(None);
        self.glyphs.store.settle();
        self.output_space.take();
        self.evict(oldest);
        Ok(())
    }

    pub(crate) fn band_layers(&self) -> Vec<bool> {
        let ctx = self.eval_context(self.transform.zoom);
        let shows = |l: &crate::style::Layer| {
            #[cfg(feature = "gpu-prototype")]
            if self.gpu.ground_pitch.is_some()
                && (*l.layer_type() == LayerType::FillExtrusion
                    || self.line_height(l).is_some()
                    || self.stands_apart(l))
            {
                return false;
            }
            self.draws_layer(l) && !l.is_hidden(&ctx)
        };
        self.style.layers.iter().map(shows).collect()
    }

    /// The bands of a renderer that `render_bands` has prepared.
    pub(crate) fn draw_bands(&self, mut visible: Vec<bool>, rows: usize, sink: &mut dyn FnMut(&[[u8; 4]]) -> bool) {
        let view = draw_view::DrawView::new(self, &visible);
        let [w, h] = view.output_size();
        let margin = view.margin;
        let warp = view.warp.as_deref();
        let map_ctx = self.ctx_for(view.camera.as_ref());
        let out_transform = view.warp.as_ref().map(|w| view.camera.reprojected(Rc::clone(w)));
        let out_ctx = out_transform.as_ref().map(|t| self.ctx_for(t));
        let ctx = out_ctx.as_ref().unwrap_or(&map_ctx);
        let clear = self.frame_clear(&visible, ctx, view.output_size());
        let mut frame = FrameTiles::default();
        // Labels are placed where they are on uneven ground, also those that are part of its picture.
        #[cfg(feature = "gpu-prototype")]
        let lifted = self.gpu.lifted_camera(&self.transform);
        #[cfg(feature = "gpu-prototype")]
        let lift_ctx = lifted.as_ref().map(|t| self.ctx_for(t));
        let place_ctx = cfg_select! {
            feature = "gpu-prototype" => lift_ctx.as_ref().unwrap_or(ctx),
            _ => ctx,
        };
        let placed = self.prepare_frame_symbols(&view, place_ctx, &mut frame, false, None, &mut visible);
        #[cfg(feature = "gpu-prototype")]
        if lifted.is_some() {
            self.gpu.placed.replace(Some(placed.clone()));
        }
        let boundary_aa_before =
            warp.filter(|w| !w.is_globe() && !w.all_valid).and_then(|_| {
                self.style.layers.iter().zip(&visible).enumerate().rev().find_map(|(i, (l, v))| {
                    (*v && crate::layer_traits::traits(l.layer_type()).surface).then_some(i + 1)
                })
            });
        let fog = warp.and_then(|_| self.fog(&visible, view.camera.zoom));
        let draw_fog = |i: usize, target: &mut render::raster::Target| {
            if let (Some((_, sky, view, opacity)), Some(warp)) = (fog.as_ref().filter(|(at, ..)| *at == i), warp) {
                sky.draw_fog(target, view, warp, *opacity);
            }
        };
        // The edge of a projection takes colors from the next row.
        let apron = usize::from(boundary_aa_before.is_some());
        let mut held_heatmaps = HashMap::default();
        #[cfg(feature = "cpu-extrusion")]
        let mut held_buildings = HashMap::default();
        let mut px: Vec<[u8; 4]> = Vec::new();
        let mut occ: Vec<u8> = Vec::new();
        let mut cropped: Vec<[u8; 4]> = Vec::new();
        let end = h.saturating_sub(margin);
        let step = rows.max(1);
        for first in (margin..end).step_by(step) {
            let last = (first + step).min(end);
            let (top, bottom) = (first.saturating_sub(apron), (last + apron).min(h));
            px.clear();
            // Four pixels at a time are drawn only where the buffer holds all four, and the rest round
            // differently. Spare pixels keep the end of a band on the same path as in the whole picture.
            let spare = if bottom < h { 3 } else { 0 };
            px.resize((bottom - top) * w + spare, clear.unwrap_or_default());
            let mut target = render::raster::Target::band(w, h, top, px);
            target.clip = [margin, top, w.saturating_sub(margin), bottom];
            occ.clear();
            target.occ.data = occ;
            let mut drawn = vec![false; self.style.layers.len()];
            if warp.is_none() {
                drawn = self.opaque_pass(&mut target, ctx, &visible, &mut frame, clear.is_some());
            } else if clear.is_some() {
                drawn[0] = true;
            }
            let top_opaque = drawn.iter().rposition(|&d| d).unwrap_or(0);
            let mut above = drawn.iter().filter(|&&d| d).count();
            let mut padding = Vec::new();
            let mut full = layer_draw::FullDraw {
                opaque: &drawn,
                placement_margin: view.placement.as_deref().map_or(0.0, crate::Transform::margin),
                warp,
                warped_pending: false,
                heatmaps: Vec::new(),
                #[cfg(feature = "cpu-extrusion")]
                held_buildings: Some(&mut held_buildings),
                held_heatmaps: Some(&mut held_heatmaps),
                last_bucket_use: if last == end { self.last_bucket_use(&visible) } else { Default::default() },
                index: None,
                padding: &mut padding,
                #[cfg(feature = "scene-capture")]
                scene: None,
            };
            for (i, layer) in self.style.layers.iter().enumerate() {
                above -= usize::from(drawn[i]);
                if boundary_aa_before == Some(i)
                    && let Some(warp) = warp
                {
                    render::heatmap::reapply(&mut target, &full.heatmaps);
                    warp.apply_boundary_aa(&mut target);
                }
                draw_fog(i, &mut target);
                if !visible[i] {
                    continue;
                }
                let raster = if *layer.layer_type() == LayerType::Raster {
                    let Some((src, params)) = self.raster_input(layer, &map_ctx) else { continue };
                    Some((src, params, self.layer_blend(layer)))
                } else {
                    None
                };
                target.layer = u8::MAX - above as u8;
                target.cull = i < top_opaque && !target.occ.is_empty();
                if !full.heatmaps.is_empty() {
                    render::heatmap::reapply(&mut target, &full.heatmaps);
                    target.opaque = render::raster::BitSet::zeroed(w * h);
                }
                if let (Some(warp), Some((src, params, blend))) = (warp, &raster) {
                    // Without a picture there is nothing to draw in Mercator either.
                    self.draw_projected_raster(&mut target, warp, src, i, params, *blend, None);
                    continue;
                }
                let pass = LayerPass::Full { draw: &mut full, raster: raster.as_ref() };
                self.draw_layer(&mut target, ctx, &mut frame, &placed, i, layer, None, pass);
            }
            target.cull = false;
            draw_fog(self.style.layers.len(), &mut target);
            render::heatmap::reapply(&mut target, &full.heatmaps);
            if let Some(warp) = warp {
                if boundary_aa_before == Some(self.style.layers.len()) {
                    warp.apply_boundary_aa(&mut target);
                }
                if let Some((sky, view)) = self.sky(view.camera.zoom) {
                    sky.draw(&mut target, &view, warp);
                }
                self.draw_atmosphere(&mut target, warp, view.camera.zoom);
            }
            target.finish_clip(clear.is_some());
            let kept = &target.px[first * w..last * w];
            let go_on = if margin == 0 {
                sink(kept)
            } else {
                cropped.clear();
                kept.chunks_exact(w).for_each(|row| cropped.extend_from_slice(&row[margin..w - margin]));
                sink(&cropped)
            };
            if !go_on {
                return;
            }
            px = target.px.data;
            occ = target.occ.data;
        }
    }
}
