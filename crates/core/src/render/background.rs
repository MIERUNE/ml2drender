//! Background layer solid-clear fast path and pattern/color drawing.

use super::{Ctx, EXTENT, Layer, RenderTile, Target, Transform, color, dummy_tile, num, pattern, raster};

/// Which part of a layer to draw. MapLibre draws opaque backgrounds and fill interiors in a
/// top-down opaque pass, then everything else bottom-up (`Target::occ` stands in for the depth
/// buffer that lets the opaque pass skip what it hides).
#[derive(Clone, Copy, PartialEq)]
pub enum Pass {
    /// Everything, in style order (no occlusion buffer).
    All,
    /// Only the opaque-pass part; the draw function returns whether there was one.
    Opaque,
    /// Everything but the opaque-pass part, which was drawn already.
    Translucent,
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
pub fn background_clear(layer: &Layer, ctx: &Ctx, w: usize, h: usize) -> Option<[u8; 4]> {
    let covered = match ctx.transform.warp() {
        Some(world) => world.all_valid,
        None => covers_view(ctx.transform, w, h),
    };
    if layer.paint_properties().is_set(crate::expression::style::Paint::BackgroundPattern) || !covered {
        return None;
    }
    let tile = dummy_tile();
    let opacity = num(&ctx.paint(layer, crate::expression::style::Paint::BackgroundOpacity, None, &tile));
    raster::opaque_pixel(color(
        &ctx.paint(layer, crate::expression::style::Paint::BackgroundColor, None, &tile),
        opacity,
    ))
}

/// Returns whether anything was drawn in `Pass::Opaque`.
pub fn draw_background(target: &mut Target, layer: &Layer, ctx: &Ctx, pass: Pass) -> bool {
    let tile = dummy_tile();
    let opacity = num(&ctx.paint(layer, crate::expression::style::Paint::BackgroundOpacity, None, &tile));
    if opacity == 0.0 {
        return false;
    }
    let t = ctx.transform;
    // A set pattern is cross-faded (evaluated at the integer zoom); with no resolvable image
    // MapLibre skips the layer.
    let image = if layer.paint_properties().is_set(crate::expression::style::Paint::BackgroundPattern) {
        let v = ctx.eval(layer.paint(crate::expression::style::Paint::BackgroundPattern), None, &tile, t.zoom.floor());
        match pattern::image_name(&v).and_then(|n| ctx.images.get(n)) {
            Some(img) => Some(img),
            None => return false,
        }
    } else {
        None
    };
    let Some(img) = image else {
        let c = color(&ctx.paint(layer, crate::expression::style::Paint::BackgroundColor, None, &tile), opacity);
        if pass == Pass::Opaque && c[3] != 1.0 {
            return false;
        }
        // In a projected output: wherever the projection has Mercator coordinates.
        if let Some(world) = t.warp().filter(|p| p.size == [target.w, target.h]) {
            if world.all_valid {
                match raster::opaque_pixel(c) {
                    Some(px) => target.cover_run(0..target.w * target.h, px),
                    None => (0..target.w * target.h).for_each(|i| {
                        if target.visible(i) {
                            target.blend(i, c);
                        }
                    }),
                }
                return true;
            }
            // Solid backgrounds only need coverage. Patterns below also need coordinates.
            let opaque = raster::opaque_pixel(c);
            let draw = |run: std::ops::Range<usize>| {
                if let Some(px) = opaque {
                    target.cover_run(run, px);
                } else {
                    for i in run {
                        if target.visible(i) {
                            target.blend(i, c);
                        }
                    }
                }
            };
            if world.globeness() == 1.0 {
                world.globe_coverage().iter().cloned().for_each(draw);
            } else {
                world.for_each_covered_run(draw);
            }
            return true;
        }
        let [cx0, cy0, cx1, cy1] = target.clip;
        let full_clip = cx0 == 0 && cy0 == 0 && cx1 == target.w && cy1 == target.h;
        if covers_view(t, target.w, target.h) {
            if full_clip {
                match raster::opaque_pixel(c) {
                    Some(px) => target.cover_run(0..target.w * target.h, px),
                    None => (0..target.w * target.h).for_each(|i| {
                        if target.visible(i) {
                            target.blend(i, c);
                        }
                    }),
                }
            } else {
                match raster::opaque_pixel(c) {
                    Some(px) => {
                        for y in cy0..cy1 {
                            let row = y * target.w;
                            target.cover_run(row + cx0..row + cx1, px);
                        }
                    }
                    None => {
                        for y in cy0..cy1 {
                            let row = y * target.w;
                            for i in row + cx0..row + cx1 {
                                if target.visible(i) {
                                    target.blend(i, c);
                                }
                            }
                        }
                    }
                }
            }
            return true;
        }
        for y in cy0..cy1 {
            for x in cx0..cx1 {
                let wy = t.screen_to_world([x as f64 + 0.5, y as f64 + 0.5])[1];
                if (0.0..t.world_size).contains(&wy) {
                    if c[3] == 1.0 {
                        target.cover(y * target.w + x, c);
                    } else if target.visible(y * target.w + x) {
                        target.blend(y * target.w + x, c);
                    }
                }
            }
        }
        return true;
    };
    if pass == Pass::Opaque {
        return false;
    }
    let size = pattern::display_size(img);
    let sampler = pattern::FillSampler::new(img, opacity as f32);
    // In a projected output: the pattern on the output's pixels (or Mercator world for globe), wherever there is map.
    if let Some(world) = t.warp().filter(|p| p.size == [target.w, target.h]) {
        if world.is_globe() {
            let world_px = 512.0 * 2f64.powf(t.zoom.floor().max(0.0));
            if pattern::globe_background(target, world, img, world_px, opacity as f32) {
                return true;
            }
            for (i, m) in world.pixel_world().enumerate() {
                if m[0].is_finite() && target.visible(i) {
                    let v = [(m[0] * world_px) as f32 / size[0], (m[1] * world_px) as f32 / size[1]];
                    target.blend(i, sampler.shade(v));
                }
            }
            return true;
        }
        let tp = pattern::TilePattern::new(ctx, &tile);
        for (i, m) in world.pixel_world().enumerate() {
            if m[0].is_finite() && target.visible(i) {
                let screen = [(i % target.w) as f64 + 0.5, (i / target.w) as f64 + 0.5];
                let v = tp.pos(size, [0.0; 2], screen);
                target.blend(i, sampler.shade(v));
            }
        }
        return true;
    }
    #[cfg(any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        target_arch = "x86_64",
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon")
    ))]
    let (simd, k) = (pattern::SimdFillSampler::new(&sampler), super::x4::K::new());
    // Pattern: one quad per covering tile at the integer zoom.
    let z = t.zoom.floor().max(0.0) as i32;
    for (x, y, wrap) in t.covering_tiles(z) {
        let rt = RenderTile {
            overscaled_z: z as u8,
            wrap,
            canonical: crate::tile::TileId { z: z as u8, x: x as u32, y: y as u32 },
        };
        let tp = pattern::TilePattern::new(ctx, &rt);
        let to_world = ctx.tile_to_world(&rt);
        let corners = [[0.0, 0.0], [EXTENT, 0.0], [0.0, EXTENT], [EXTENT, EXTENT]];
        let screen = corners.map(|p| t.world_to_screen(to_world(p)));
        let vary = corners.map(|p| tp.pattern_pos(size, p));
        let p0 = screen[0];
        let e1 = [screen[1][0] - p0[0], screen[1][1] - p0[1]];
        let e2 = [screen[2][0] - p0[0], screen[2][1] - p0[1]];
        let det = e1[0] * e2[1] - e1[1] * e2[0];
        if det != 0.0
            && det.is_finite()
            && let Some(setup) = raster::Setup::quad(target.clip, [screen[0], screen[1], screen[3], screen[2]])
        {
            let v0 = vary[0];
            let gx: [f64; 2] = std::array::from_fn(|j| {
                ((vary[1][j] - v0[j]) as f64 * e2[1] - (vary[2][j] - v0[j]) as f64 * e1[1]) / det
            });
            let gy: [f64; 2] = std::array::from_fn(|j| {
                ((vary[2][j] - v0[j]) as f64 * e1[0] - (vary[1][j] - v0[j]) as f64 * e2[0]) / det
            });
            if gx.into_iter().chain(gy).all(f64::is_finite) {
                setup.runs(|y, x0, x1| {
                    let dy = y as f64 + 0.5 - p0[1];
                    let row_v = [v0[0] as f64 + gy[0] * dy, v0[1] as f64 + gy[1] * dy];
                    sampler.draw_run(
                        target,
                        None,
                        y,
                        x0..x1,
                        row_v,
                        gx,
                        p0[0],
                        1,
                        #[cfg(any(
                            all(target_arch = "wasm32", target_feature = "simd128"),
                            target_arch = "x86_64",
                            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon")
                        ))]
                        &simd,
                        #[cfg(any(
                            all(target_arch = "wasm32", target_feature = "simd128"),
                            target_arch = "x86_64",
                            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon")
                        ))]
                        &k,
                    );
                });
                continue;
            }
        }
        let mut shade = |v: &[f32; 2]| Some(sampler.shade(*v));
        for tri in [[1, 0, 2], [1, 2, 3]] {
            raster::triangle(target, None, tri.map(|i| screen[i]), tri.map(|i| vary[i]), &mut shade);
        }
    }
    true
}
