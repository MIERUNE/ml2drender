//! Tile patterns and partial world coverage for WebGPU.
use super::*;
use crate::render::{EXTENT, RenderTile, pattern};

/// A part of a background, as a square of tile units: its place and what fills it.
pub(crate) struct Sheeted {
    pub(crate) turn: [f64; 2],
    pub(crate) to_screen: [f64; 4],
    pub(crate) globe: Option<[f32; crate::render::globe::NUMBERS]>,
    /// `Channel::Image` with the numbers of `TilePattern`, or a color.
    pub(crate) fill: Result<(crate::render::gpu::Shade, [f32; 4], f64), [f32; 4]>,
}

/// A background that is not one color everywhere.
pub(crate) fn prepare(
    layer: &Layer,
    ctx: &Ctx,
    view: &crate::tile::Transform,
    shared: &crate::render::gpu::Shared,
) -> Vec<Sheeted> {
    let t = ctx.transform;
    let opacity = opacity(layer, ctx);
    if has_pattern(layer) {
        let name = pattern_name(layer, ctx);
        let image = shared.image(ctx, &name, opacity, f64::MIN_POSITIVE);
        if image[1] == 0. {
            return Vec::new();
        }
        if let Some(warp) = t.warp() {
            let [w, h] = warp.size.map(|n| n as f64 / EXTENT);
            let (origin, angle) = warp.pixel_grid();
            let (sin, cos) = angle.unwrap_or((0., 1.));
            let period = [image[1] % 4096., (image[1] / 4096.).floor()].map(|x| (x / image[2].abs()) as f64);
            let [x, y] = [0, 1].map(|k| (origin[k] / t.pixel_ratio).rem_euclid(period[k]) as f32);
            let offset = [cos as f32, sin as f32, x, y];
            return vec![Sheeted {
                turn: [1., 0.],
                globe: None,
                to_screen: [w, h, 0., 0.],
                fill: Ok((image, offset, -1. / t.pixel_ratio)),
            }];
        }
        // On a globe, larger tiles would end on this side of it, where the pattern does not go on.
        let z = t.zoom.floor().max(if ctx.globe.is_some() { 2. } else { 0. }) as u8;
        let tile = |(x, y, wrap): (i32, i32, i32)| {
            let canonical = crate::tile::TileId { z, x: x as u32, y: y as u32 };
            RenderTile { overscaled_z: z, wrap, canonical }
        };
        let mut tiles = view.covering_tiles(z as i32).into_iter().map(tile).collect();
        if let Some(globe) = ctx.globe {
            globe.once(&mut tiles);
        }
        let part = |tile: RenderTile| {
            let pattern = pattern::TilePattern::new(ctx, &tile);
            let (turn, to_screen) = crate::render::gpu::placement(ctx, &tile, [0.; 2]);
            let globe = ctx.globe.map(|globe| globe.numbers(&tile, [0.; 2]));
            Sheeted { turn, to_screen, globe, fill: Ok((image, pattern.corner(), pattern.tile_ratio)) }
        };
        return tiles.into_iter().map(part).collect();
    }
    // The world has an end in the north and in the south only.
    let color = solid(layer, ctx, opacity);
    if let Some(warp) = t.warp() {
        let [w, h] = warp.size.map(|n| n as f64 / EXTENT);
        return vec![Sheeted { turn: [1., 0.], to_screen: [w, h, 0., 0.], globe: None, fill: Err(color) }];
    }
    let (a, b) = (t.world_to_screen([0., 0.]), t.world_to_screen([t.world_size, 0.]));
    let side = [b[0] - a[0], b[1] - a[1]];
    let length = side[0].hypot(side[1]);
    let turn = side.map(|v| v / length);
    let [w, h] = t.pixel_size().map(|v| v as f64);
    // As many worlds side by side as the view may show.
    let middle = (w / 2. - a[0]) * turn[0] + (h / 2. - a[1]) * turn[1];
    let [first, last] = [-1., 1.].map(|k| ((middle + k * (w + h) / 2.) / length).floor() as i64);
    let world = |i: i64| {
        let at = i as f64 * length;
        let to_screen = [length / EXTENT, length / EXTENT, a[0] + at * turn[0], a[1] + at * turn[1]];
        Sheeted { turn, to_screen, globe: None, fill: Err(color) }
    };
    (first..=last).map(world).collect()
}
