//! Layers that write the pixels of the CPU target themselves.

use super::{CustomLayer, on_screen, values};
use crate::render::raster::Target;
use crate::render::{Ctx, TileFeatures};
use crate::{Renderer, style};
use std::ops::Range;
use std::sync::Arc;

#[cfg(test)]
mod tests;

/// Draws a layer type on the CPU, without the help of the renderer.
///
/// The picture can be drawn in parts, so each pixel must come out the same whatever [`Canvas::clip`] is. Equal points and
/// views must give equal pixels, which are kept and reused.
pub trait CustomPainter: Send + Sync {
    /// `tiles` has the points of each loaded tile, also of those around the clip.
    fn paint(&self, canvas: &mut Canvas, tiles: &[CustomPoints]);

    /// Whether `paint` leaves out the pixels outside [`Canvas::visible_runs`]. They already show an opaque layer above.
    /// The renderer otherwise saves and restores them, which costs a copy of the picture.
    fn skips_hidden(&self) -> bool {
        false
    }
}

/// The values of a property, one per point.
pub enum CustomValues {
    Numbers(Vec<f32>),
    /// Straight RGBA8.
    Colors(Vec<[u8; 4]>),
}

/// The points of one tile that are on the map and not behind the ground.
pub struct CustomPoints {
    /// Output pixels. Points can lie outside the picture.
    pub places: Vec<[f64; 2]>,
    /// In the order in which the type declares its properties.
    pub values: Vec<CustomValues>,
}

impl CustomPoints {
    /// The numbers of property `i`, or none if it holds colors.
    pub fn numbers(&self, i: usize) -> &[f32] {
        if let Some(CustomValues::Numbers(v)) = self.values.get(i) { v } else { &[] }
    }

    /// The colors of property `i`, or none if it holds numbers.
    pub fn colors(&self, i: usize) -> &[[u8; 4]] {
        if let Some(CustomValues::Colors(v)) = self.values.get(i) { v } else { &[] }
    }
}

/// The picture as the layers below left it.
pub struct Canvas<'a> {
    target: &'a mut Target,
    ctx: &'a Ctx<'a>,
}

impl Canvas<'_> {
    /// The pixels to draw: left, top, right, bottom.
    pub fn clip(&self) -> [usize; 4] {
        self.target.clip
    }

    /// Output pixels per CSS pixel.
    pub fn pixel_ratio(&self) -> f64 {
        self.ctx.transform.pixel_ratio
    }

    /// The pixels of row `y` inside the clip, premultiplied. Alpha must not fall, nor be below a color channel.
    pub fn row(&mut self, y: usize) -> &mut [[u8; 4]] {
        let [left, top, right, bottom] = self.target.clip;
        assert!((top..bottom).contains(&y), "row {y} is outside {top}..{bottom}");
        let start = y * self.target.w;
        &mut self.target.px[start + left..start + right]
    }

    /// The parts of row `y` within `xs` that no opaque layer above covers.
    pub fn visible_runs(&self, y: usize, xs: Range<usize>, mut run: impl FnMut(Range<usize>)) {
        let [left, top, right, bottom] = self.target.clip;
        let (mut x, end) = (xs.start.max(left), xs.end.min(right));
        if !(top..bottom).contains(&y) || x >= end {
            return;
        }
        if !self.target.cull {
            return run(x..end);
        }
        let row = y * self.target.w;
        while x < end {
            let skip = (x..end).position(|x| self.target.visible(row + x));
            let Some(start) = skip.map(|n| x + n) else { return };
            let stop = (start..end).position(|x| !self.target.visible(row + x)).map_or(end, |n| start + n);
            run(start..stop);
            x = stop;
        }
    }

    /// Where the centers of the pixels of row `y` inside the clip are on the map, in Web Mercator with the world from 0
    /// to 1 (y down). NaN outside the map.
    pub fn mercator_row(&self, y: usize, out: &mut Vec<[f64; 2]>) {
        let [left, _, right, _] = self.target.clip;
        out.clear();
        let t = self.ctx.transform;
        match t.warp() {
            Some(warp) => out.extend(warp.pixel_world_row(y, left, right)),
            None => out.extend(
                (left..right).map(|x| t.screen_to_world([x as f64 + 0.5, y as f64 + 0.5]).map(|v| v / t.world_size)),
            ),
        }
    }

    /// The pixel position of a point given in Web Mercator, if it is on the map and not behind the ground.
    pub fn place(&self, mercator: [f64; 2]) -> Option<[f64; 2]> {
        on_screen(self.ctx, mercator.map(|v| v * self.ctx.transform.world_size))
    }
}

impl Renderer {
    /// Let `painter` draw the layers of type `ty` on the CPU, or go back to geometry with `None`.
    #[doc(hidden)]
    pub fn set_custom_painter(&mut self, ty: &str, painter: Option<Arc<dyn CustomPainter>>) {
        match painter {
            Some(painter) => self.custom_geometry.painters.insert(ty.to_owned(), painter),
            None => self.custom_geometry.painters.remove(ty),
        };
        self.invalidate_frame();
    }
}

pub(super) fn draw(
    painter: &dyn CustomPainter,
    target: &mut Target,
    custom: &CustomLayer,
    layer: &style::Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
) {
    let tiles: Vec<CustomPoints> = tiles
        .iter()
        .filter_map(|tf| {
            let values = values(custom, layer, ctx, tf)?;
            let to_world = ctx.tile_to_world(&tf.tile);
            let all: Vec<_> = values.points.iter().map(|p| on_screen(ctx, to_world(p.map(f64::from)))).collect();
            fn kept<T: Copy>(column: Vec<T>, places: &[Option<[f64; 2]>]) -> Vec<T> {
                column.into_iter().zip(places).filter_map(|(v, p)| p.map(|_| v)).collect()
            }
            let values = values
                .columns
                .into_iter()
                .map(|column| match column {
                    CustomValues::Numbers(v) => CustomValues::Numbers(kept(v, &all)),
                    CustomValues::Colors(v) => CustomValues::Colors(kept(v, &all)),
                })
                .collect();
            let places: Vec<_> = all.into_iter().flatten().collect();
            (!places.is_empty()).then_some(CustomPoints { places, values })
        })
        .collect();
    let [left, top, right, bottom] = target.clip;
    if left >= right || top >= bottom {
        return;
    }
    let range = top * target.w..bottom * target.w;
    let saved = (target.cull && !painter.skips_hidden()).then(|| target.px[range.clone()].to_vec());
    painter.paint(&mut Canvas { target: &mut *target, ctx }, &tiles);
    if let Some(saved) = saved {
        for (i, px) in range.zip(saved) {
            if !target.visible(i) {
                target.px[i] = px;
            }
        }
    }
}
