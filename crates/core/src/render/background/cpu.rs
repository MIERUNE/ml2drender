//! Paint the background over the visible part of the map.
use super::*;
use crate::render::{EXTENT, Pass, RenderTile, Target, pattern};

#[cfg(feature = "scene-capture")]
pub(crate) fn capture(scene: &mut crate::Scene, i: usize, layer: &Layer, ctx: &Ctx, drawn: bool) {
    if has_pattern(layer) {
        if drawn {
            scene.require_raster(i);
        }
    } else {
        let opacity = opacity(layer, ctx);
        if opacity > 0.0 {
            scene.push_background(crate::scene::rgba8(solid(layer, ctx, opacity)));
        }
    }
}

/// Blend a solid translucent color over a flat pixel index range, row by row via SIMD `blend_run`.
#[inline]
fn blend_solid_range(target: &mut Target, range: std::ops::Range<usize>, c: raster::Rgba) {
    let w = target.w;
    if w == 0 || range.start >= range.end {
        return;
    }
    let mut pos = range.start;
    while pos < range.end {
        let y = pos / w;
        let x0 = pos - y * w;
        let row_end = (y + 1) * w;
        let end = range.end.min(row_end);
        let x1 = end - y * w;
        target.blend_run(None, y, x0..x1, c, 1);
        pos = end;
    }
}

/// Returns whether anything was drawn in `Pass::Opaque`.
pub(crate) fn draw(target: &mut Target, layer: &Layer, ctx: &Ctx, pass: Pass) -> bool {
    let tile = dummy_tile();
    let opacity = opacity(layer, ctx);
    if opacity == 0.0 {
        return false;
    }
    let t = ctx.transform;
    // A set pattern is cross-faded (evaluated at the integer zoom); with no resolvable image
    // MapLibre skips the layer.
    let image = if has_pattern(layer) {
        let v = pattern_name(layer, ctx);
        match pattern::image_name(&v).and_then(|n| ctx.images.get(n)) {
            Some(img) => Some(img),
            None => return false,
        }
    } else {
        None
    };
    let Some(img) = image else {
        let c = solid(layer, ctx, opacity);
        if pass == Pass::Opaque && c[3] != 1.0 {
            return false;
        }
        // In a projected output: wherever the projection has Mercator coordinates.
        if let Some(world) = t.warp().filter(|p| p.size == [target.w, target.h]) {
            if world.all_valid {
                match raster::opaque_pixel(c) {
                    Some(px) => target.cover_run(target.within(0..target.w * target.h), px),
                    None => {
                        for y in target.clip[1]..target.clip[3] {
                            target.blend_run(None, y, 0..target.w, c, 1);
                        }
                    }
                }
                return true;
            }
            // Solid backgrounds only need coverage. Patterns below also need coordinates.
            let opaque = raster::opaque_pixel(c);
            let draw = |run: std::ops::Range<usize>| {
                let run = target.within(run);
                if run.is_empty() {
                    return;
                }
                if let Some(px) = opaque {
                    target.cover_run(run, px);
                } else {
                    blend_solid_range(target, run, c);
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
                    None => {
                        for y in 0..target.h {
                            target.blend_run(None, y, 0..target.w, c, 1);
                        }
                    }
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
                            target.blend_run(None, y, cx0..cx1, c, 1);
                        }
                    }
                }
            }
            return true;
        }
        // `screen_to_world([x + 0.5, y + 0.5])[1]` is affine in `x`, so clip each row to `[0, world_size)`.
        let opaque = (c[3] == 1.0).then(|| raster::opaque_pixel(c)).flatten();
        let step_x = t.screen_to_world([1.5, 0.5])[1] - t.screen_to_world([0.5, 0.5])[1];
        for y in cy0..cy1 {
            let wy0 = t.screen_to_world([cx0 as f64 + 0.5, y as f64 + 0.5])[1];
            let (rx0, rx1) = if step_x == 0.0 {
                if (0.0..t.world_size).contains(&wy0) { (cx0, cx1) } else { continue }
            } else {
                let t0 = -wy0 / step_x;
                let t1 = (t.world_size - wy0) / step_x;
                let (lo, hi) = if step_x > 0.0 { (t0, t1) } else { (t1, t0) };
                let mut rx0 = cx0 + (lo.ceil().max(0.0) as usize).min(cx1 - cx0);
                let mut rx1 = cx0 + ((hi.ceil().max(0.0) as usize).min(cx1 - cx0));
                // Verify boundary endpoints against strict `[0, world_size)` to match floating-point ties exactly.
                while rx0 > cx0
                    && (0.0..t.world_size).contains(&t.screen_to_world([(rx0 - 1) as f64 + 0.5, y as f64 + 0.5])[1])
                {
                    rx0 -= 1;
                }
                while rx0 < rx1
                    && !(0.0..t.world_size).contains(&t.screen_to_world([rx0 as f64 + 0.5, y as f64 + 0.5])[1])
                {
                    rx0 += 1;
                }
                while rx1 < cx1
                    && (0.0..t.world_size).contains(&t.screen_to_world([rx1 as f64 + 0.5, y as f64 + 0.5])[1])
                {
                    rx1 += 1;
                }
                while rx1 > rx0
                    && !(0.0..t.world_size).contains(&t.screen_to_world([(rx1 - 1) as f64 + 0.5, y as f64 + 0.5])[1])
                {
                    rx1 -= 1;
                }
                (rx0, rx1)
            };
            if rx0 >= rx1 {
                continue;
            }
            if let Some(px) = opaque {
                let row = y * target.w;
                target.cover_run(row + rx0..row + rx1, px);
            } else if c[3] == 1.0 {
                let row = y * target.w;
                for x in rx0..rx1 {
                    target.cover(row + x, c);
                }
            } else {
                target.blend_run(None, y, rx0..rx1, c, 1);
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
            for (i, m) in world.pixel_world_rows(target.clip[1]..target.clip[3]) {
                if m[0].is_finite() && target.visible(i) {
                    // Within one repeat before `f32`, which holds a place in the world to 2 pixels at zoom 16.
                    let v = [0, 1].map(|k| {
                        let v = m[k] * world_px / size[k] as f64;
                        (v - v.floor()) as f32
                    });
                    target.blend(i, sampler.shade(v));
                }
            }
            return true;
        }
        let tp = pattern::TilePattern::new(ctx, &tile);
        if let Some((v0, gx, gy)) = tp.screen_plane(size)
            && gx.into_iter().chain(gy).all(f64::is_finite)
        {
            #[cfg(simd)]
            let (simd, k) = (pattern::SimdFillSampler::new(&sampler), crate::render::x4::K::new());
            let (w, [_, top, _, bottom]) = (target.w, target.clip);
            let mut draw_run = |run: std::ops::Range<usize>| {
                let run = target.within(run);
                let mut pos = run.start;
                while pos < run.end {
                    let y = pos / w;
                    let x0 = pos - y * w;
                    let end = run.end.min((y + 1) * w);
                    let x1 = end - y * w;
                    let dy = y as f64 + 0.5;
                    let row_v = [v0[0] + gy[0] * dy, v0[1] + gy[1] * dy];
                    sampler.draw_run(
                        target,
                        None,
                        y,
                        x0..x1,
                        row_v,
                        gx,
                        0.0,
                        1,
                        #[cfg(simd)]
                        &simd,
                        #[cfg(simd)]
                        &k,
                    );
                    pos = end;
                }
            };
            if world.all_valid {
                for y in top..bottom {
                    let row = y * w;
                    draw_run(row..row + w);
                }
            } else {
                world.for_each_covered_run(draw_run);
            }
            return true;
        }
        for (i, m) in world.pixel_world_rows(target.clip[1]..target.clip[3]) {
            if m[0].is_finite() && target.visible(i) {
                let screen = [(i % target.w) as f64 + 0.5, (i / target.w) as f64 + 0.5];
                let v = tp.pos(size, [0.0; 2], screen);
                target.blend(i, sampler.shade(v));
            }
        }
        return true;
    }
    #[cfg(simd)]
    let (simd, k) = (pattern::SimdFillSampler::new(&sampler), crate::render::x4::K::new());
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
                        #[cfg(simd)]
                        &simd,
                        #[cfg(simd)]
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
