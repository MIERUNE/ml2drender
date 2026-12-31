//! Per-frame cameras and raster targets. Source coverage always uses the padded camera.

use super::{Data, FrameSpace, LayerType, PreparedBase, Renderer, Transform, render, reproject::Warp, style};
use render::raster::Target;
use std::borrow::Cow;
use std::rc::Rc;

pub(super) struct DrawView<'a> {
    pub camera: Cow<'a, Transform>,
    pub size: [usize; 2],
    pub warp: Option<Rc<Warp>>,
    // Only needed when placement and drawing use different margins.
    pub placement: Option<Cow<'a, Transform>>,
    pub margin: usize,
}

impl<'a> DrawView<'a> {
    pub fn new(renderer: &'a Renderer, visible: &[bool]) -> Self {
        let mut camera = Cow::Borrowed(&renderer.transform);
        let mut warp = renderer.active_warp().cloned();
        let mut placement = None;
        // Heatmaps need samples beyond the output edges. Other layers can draw
        // directly into an unpadded target while labels keep the full view.
        let needs_margin =
            renderer.style.layers.iter().zip(visible).any(|(l, v)| *v && l.layer_type() == &LayerType::Heatmap);
        if !needs_margin {
            match &warp {
                Some(w) if w.margin != 0 => {
                    placement = Some(Cow::Owned(renderer.transform.reprojected(Rc::clone(w))));
                    warp = Some(Rc::new(w.without_margin()));
                }
                None if renderer.view.margin != 0 => {
                    placement = Some(Cow::Borrowed(&renderer.transform));
                    camera.to_mut().set_margin(0);
                }
                _ => {}
            }
        }
        let size = camera.pixel_size();
        let margin = match &warp {
            Some(w) => w.margin,
            None if needs_margin => (renderer.view.margin as f64 * camera.pixel_ratio).round() as usize,
            None => 0,
        };
        Self { camera, size, warp, placement, margin }
    }

    pub fn output_size(&self) -> [usize; 2] {
        self.warp.as_ref().map_or(self.size, |w| w.size)
    }

    pub fn targets(
        &self,
        mercator_drawn: bool,
        prefix: Option<Box<PreparedBase>>,
        background: Option<&[[u8; 4]]>,
        space: Option<FrameSpace>,
        clear: Option<[u8; 4]>,
    ) -> (Target, Option<Target>) {
        let [ow, oh] = self.output_size();
        // Release a mismatched reservation before allocating either target.
        let reserved = space.filter(|v| v.pixels.capacity() == ow * oh);
        let output = || {
            if let Some(pixels) = background {
                if let Some(FrameSpace { pixels: mut buf, depth, .. }) = reserved {
                    buf.clear();
                    buf.extend_from_slice(pixels);
                    let mut target = Target::from_pixels(ow, oh, buf);
                    target.occ = depth;
                    return target;
                }
                return Target::from_pixels(ow, oh, pixels.to_vec());
            }
            let clear = clear.unwrap_or_default();
            if let Some(FrameSpace { mut pixels, depth, .. }) = reserved {
                pixels.resize(ow * oh, clear);
                let mut target = Target::from_pixels(ow, oh, pixels);
                target.occ = depth;
                target
            } else {
                Target::cleared(ow, oh, clear)
            }
        };
        let [w, h] = self.size;
        let (mut target, mut out) = match (prefix, self.warp.is_some()) {
            (Some(base), projected) => (Target::from_pixels(w, h, base.pixels), projected.then(output)),
            (None, false) => (output(), None),
            (None, true) => {
                let intermediate = if mercator_drawn { Target::new(w, h) } else { Target::new(0, 0) };
                (intermediate, Some(output()))
            }
        };
        // Clip only the final output. A warp can sample the entire intermediate picture.
        let m = self.margin;
        out.as_mut().unwrap_or(&mut target).clip = [m, m, ow.saturating_sub(m), oh.saturating_sub(m)];
        (target, out)
    }
}

impl Renderer {
    /// Layers that can paint straight into a projected output, without a Mercator picture.
    pub(super) fn draws_directly(&self, layer: &style::Layer) -> bool {
        match layer.layer_type() {
            LayerType::Raster => layer
                .source()
                .and_then(|id| self.sources.get(id))
                .is_some_and(|src| matches!(src.data, Data::Tiled(_) | Data::Image { .. })),
            LayerType::Symbol
            | LayerType::Fill
            | LayerType::Line
            | LayerType::Circle
            | LayerType::Background
            | LayerType::Heatmap
            | LayerType::Hillshade
            | LayerType::ColorRelief => true,
            _ => false,
        }
    }

    pub(super) fn frame_clear(&self, visible: &[bool], ctx: &render::Ctx, [w, h]: [usize; 2]) -> Option<[u8; 4]> {
        let layer = self.style.layers.first()?;
        if visible[0] && layer.layer_type() == &LayerType::Background {
            render::background_clear(layer, ctx, w, h)
        } else {
            None
        }
    }
}
