//! Solid backgrounds and patterns share paint evaluation across passes and backends.
mod cpu;
#[cfg(feature = "gpu-prototype")]
pub(crate) mod gpu;

use super::{Ctx, Layer, Transform, Value, color, dummy_tile, num, raster};
use crate::expression::style::Paint;
#[cfg(feature = "scene-capture")]
pub(crate) use cpu::capture;
pub(crate) use cpu::draw;

pub(crate) fn has_pattern(layer: &Layer) -> bool {
    layer.paint_properties().is_set(Paint::BackgroundPattern)
}

fn opacity(layer: &Layer, ctx: &Ctx) -> f64 {
    num(&ctx.paint(layer, Paint::BackgroundOpacity, None, &dummy_tile()))
}

fn solid(layer: &Layer, ctx: &Ctx, opacity: f64) -> [f32; 4] {
    color(&ctx.paint(layer, Paint::BackgroundColor, None, &dummy_tile()), opacity)
}

fn pattern_name(layer: &Layer, ctx: &Ctx) -> Value {
    ctx.eval(layer.paint(Paint::BackgroundPattern), None, &dummy_tile(), ctx.transform.zoom.floor())
}

fn covers_view(t: &Transform, w: usize, h: usize) -> bool {
    // Drawn over the covering tiles, i.e. only within the world's vertical extent. The world
    // position is affine in the pixel, so the corner pixels bound it; a margin absorbs rounding.
    let corners = [[0.5, 0.5], [w as f64 - 0.5, 0.5], [0.5, h as f64 - 0.5], [w as f64 - 0.5, h as f64 - 0.5]];
    let margin = t.world_size * 1e-9;
    corners.iter().all(|&p| {
        let wy = t.screen_to_world(p)[1];
        wy >= margin && wy < t.world_size - margin
    })
}

/// Clear a target directly to a solid bottom background.
pub(crate) fn clear(layer: &Layer, ctx: &Ctx, w: usize, h: usize) -> Option<[u8; 4]> {
    raster::opaque_pixel(solid_color(layer, ctx, w, h)?)
}

pub(crate) fn solid_color(layer: &Layer, ctx: &Ctx, w: usize, h: usize) -> Option<[f32; 4]> {
    let covered = match ctx.transform.warp() {
        Some(world) => world.all_valid,
        #[cfg(feature = "gpu-prototype")]
        None if ctx.globe.is_some() => ctx.globe.is_some_and(|globe| globe.covers_view),
        None => covers_view(ctx.transform, w, h),
    };
    covered.then(|| paint(layer, ctx)).flatten()
}

pub(crate) fn paint(layer: &Layer, ctx: &Ctx) -> Option<[f32; 4]> {
    (!has_pattern(layer)).then(|| solid(layer, ctx, opacity(layer, ctx)))
}
