//! Sprite coordinates and light for patterned roofs and walls.
use super::{Ctx, Layer, LightParams};
use crate::render::{EXTENT, pattern};
use crate::sprite::StyleImage;
use crate::tile::{RenderTile, Transform};
use std::rc::Rc;

type Point = [f64; 2];

pub(super) struct Pattern<'a> {
    transform: &'a Transform,
    image: Rc<StyleImage>,
    size: [f32; 2],
    grid: pattern::TilePattern,
    origin: Point,
    units: f64,
    height_factor: f64,
}

impl<'a> Pattern<'a> {
    pub(super) fn new(ctx: &Ctx<'a>, layer: &Layer, tile: &RenderTile, image: &Rc<StyleImage>) -> Self {
        let translation = ctx.translate(layer, "fill-extrusion", tile);
        let origin = ctx.tile_origin(tile);
        Self {
            transform: ctx.transform,
            image: Rc::clone(image),
            size: pattern::display_size(image),
            grid: pattern::TilePattern::new(ctx, tile),
            origin: [origin[0] + translation[0], origin[1] + translation[1]],
            units: EXTENT / ctx.tile_px(tile),
            // Overscaling doubles both the tile size and 2^zoom.
            height_factor: -((1u64 << tile.canonical.z) as f64) / (512. * 8.),
        }
    }

    // Undo the roof projection before calling this. Subtract the layer translation
    // too, so the pattern moves with the building.
    pub(super) fn roof(&self, p: Point, light: [f32; 3]) -> [f32; 4] {
        let uv = self.grid.screen_pos(self.size, p).unwrap_or_else(|| {
            let world = self.transform.screen_to_world(p);
            let tile = [0, 1].map(|k| (world[k] - self.origin[k]) * self.units);
            self.grid.pattern_pos(self.size, tile)
        });
        self.sample(uv, light)
    }

    pub(super) fn wall(&self, along: f64, height: f64, light: [f32; 3]) -> [f32; 4] {
        let uv = self.grid.pattern_pos(self.size, [along, height * self.height_factor]);
        self.sample(uv, light)
    }

    fn sample(&self, uv: [f32; 2], light: [f32; 3]) -> [f32; 4] {
        let [r, g, b, a] = pattern::sample_fill(&self.image, uv);
        [r * light[0], g * light[1], b * light[2], a]
    }
}

impl LightParams {
    // fill_extrusion_pattern.vertex.glsl modulates premultiplied texels with
    // the light alone. The extrusion's solid paint does not tint the image.
    pub(super) fn pattern_light(&self, facing: f32, gradient: f32, shadow: f32) -> [f32; 3] {
        let low = 1. - self.intensity;
        let high = (0.5 + self.intensity).max(1.);
        let direct = (high - low) * facing * (1. - shadow * self.shadow_intensity);
        std::array::from_fn(|c| ((low + direct) * gradient * self.color[c]).clamp(self.darkest(c), 1.))
    }
}
