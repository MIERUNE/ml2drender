//! Rasterize circles into the CPU target and optionally capture the scene.
use super::*;
#[cfg(simd)]
use crate::render::x4;
use crate::render::{Target, raster};

pub(crate) fn draw(
    target: &mut Target,
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    mut index: Option<&mut crate::FeatureIndex>,
    pad_hint: Option<PaintPadHint<'_>>,
    #[cfg(feature = "scene-capture")] mut scene: Option<&mut crate::Scene>,
) {
    if let Some(index) = &mut index {
        index.begin_layer(layer, target.clip);
    }
    let dpr = ctx.transform.pixel_ratio;
    let clip = target.clip;
    #[cfg(feature = "scene-capture")]
    let capturing = scene.is_some();
    let globe_warp = ctx.transform.warp().filter(|w| w.is_globe());
    let pitch_with_map = globe_warp.is_some()
        && ctx.paint(layer, crate::expression::style::Paint::CirclePitchAlignment, None, &dummy_tile()).as_str()
            == Some("map");
    let scale_with_map = globe_warp.is_some()
        && ctx.paint(layer, crate::expression::style::Paint::CirclePitchScale, None, &dummy_tile()).as_str()
            != Some("viewport");
    let draw_feature = |tf: &TileFeatures,
                        to_world: &dyn Fn([f64; 2]) -> [f64; 2],
                        tr: [f64; 2],
                        f: &BucketFeature,
                        p: CirclePaint| {
        let CirclePaint { radius, blur, stroke_width, fill, stroke } = p;
        let CircleDisk { size: base_size, blur, edge } = CircleDisk::new(radius, stroke_width, blur, dpr);
        let aa_blur = -blur;
        // The color where `opacity_t` is 1 and `color_t` 0 (see `shade`), with its visibility.
        let interior: Rgba = std::array::from_fn(|k| 1.0 * (fill[k] + (stroke[k] - fill[k]) * 0.0));
        let interior = interior.iter().any(|&x| x >= 0.5 / 255.0).then_some(interior);
        let opaque_interior = interior.and_then(raster::opaque_pixel);
        let core_norm = edge.unwrap_or(1.0) + aa_blur;
        let core_r = if aa_blur.is_finite() && aa_blur < 0.0 && core_norm > 0.0 && core_norm.is_finite() {
            (core_norm as f64 - 1e-5).max(0.0)
        } else {
            0.0
        };
        let core_r2 = core_r * core_r;
        #[cfg(simd)]
        let circle4 = x4::Circle::new(fill, stroke, edge, aa_blur, interior);
        for pt in tf.points_in_tile(f.index) {
            let w = to_world(pt);
            let Some(c) = ctx.transform.on_map(w) else {
                continue;
            };
            let shifted = [w[0] + tr[0], w[1] + tr[1]];
            let c = if tr == [0.0; 2] { c } else { ctx.transform.world_to_screen(shifted) };
            if !c[0].is_finite() {
                continue;
            }
            let shade_at = |len2: f32| {
                // Outside the unit circle `opacity_t` is 0 (`aa_blur` < 0), so nothing is drawn.
                if len2 >= 1.0 {
                    return None;
                }
                let len = len2.sqrt();
                // `smoothstep(0, aa_blur, x)` is 1 for x <= aa_blur < 0: x / aa_blur >= 1.
                if edge.is_none() && aa_blur.is_finite() && len - 1.0 <= aa_blur {
                    return interior;
                }
                let opacity_t = raster::smoothstep(0.0, aa_blur, len - 1.0);
                let color_t = edge.map_or(0., |r| raster::smoothstep(aa_blur, 0., len - r));
                let c: Rgba = std::array::from_fn(|k| opacity_t * (fill[k] + (stroke[k] - fill[k]) * color_t));
                (c.iter().any(|&x| x >= 0.5 / 255.0)).then_some(c)
            };
            let mut shade = |e: &[f32; 2]| shade_at(e[0] * e[0] + e[1] * e[1]);
            if let Some(warp) = globe_warp
                && pitch_with_map
            {
                // `circle-pitch-alignment: map` on a globe: subdivide `[-1, 1]^2` onto the
                // sphere's surface tangent frame (`granularitySettingsGlobe.circle = 3`).
                let m = [shifted[0] / ctx.transform.world_size, shifted[1] / ctx.transform.world_size];
                let persp = warp.globe_perspective_scale(m);
                let mut angle_scale = (radius + stroke_width) as f64 / warp.globe_radius_px().max(1e-6);
                if !scale_with_map {
                    angle_scale /= persp;
                }
                const N: usize = CIRCLE_STEPS;
                let mut grid = [[None; N + 1]; N + 1];
                for gy in 0..=N {
                    let ey = -1.0 + 2.0 * gy as f64 / N as f64;
                    for gx in 0..=N {
                        let ex = -1.0 + 2.0 * gx as f64 / N as f64;
                        grid[gy][gx] = warp.globe_rotate_to_screen(m, ex * angle_scale, ey * angle_scale);
                    }
                }
                for (p, uv) in circle_triangles(&grid) {
                    raster::triangle(target, None, p, uv, &mut shade);
                }
                if let Some(index) = &mut index {
                    index.circle(Hit::globe(c, grid));
                }
                continue;
            }
            let size = match globe_warp {
                Some(warp) if scale_with_map => {
                    let m = [shifted[0] / ctx.transform.world_size, shifted[1] / ctx.transform.world_size];
                    base_size * warp.globe_perspective_scale(m)
                }
                _ => base_size,
            };
            if let Some(index) = &mut index {
                index.circle(Hit::flat(c, size));
            }
            #[cfg(feature = "scene-capture")]
            if let Some(scene) = scene.as_deref_mut() {
                scene.push_circle(
                    c,
                    f64::from(radius) * dpr,
                    crate::scene::rgba8(fill),
                    crate::scene::rgba8(stroke),
                    f64::from(stroke_width) * dpr,
                );
            }
            if !(size > 0.0 && size.is_finite()) {
                continue;
            }
            // Analytic chord + solid core strip rasterizer: skips the 21.5% outside-circle square
            // corners, fills the alpha==1 core with a single run (`replace_run`/`blend_run`), and
            // shades only the narrow AA fringes. Keep 4-wide SIMD for large heavily-blurred circles
            // where most of the disk is fringe.
            #[cfg(simd)]
            let use_strips = core_r >= 0.45 || size <= 6.0;
            #[cfg(not(simd))]
            let use_strips = true;
            if use_strips {
                let clip = target.clip;
                let y0 = ((c[1] - size - 0.5).ceil() as i64).max(clip[1] as i64);
                let y1 = ((c[1] + size - 0.5).floor() as i64 + 1).min(clip[3] as i64);
                if y0 >= y1 {
                    continue;
                }
                let inv_size = 1.0 / size;
                let w = target.w;
                let shade_range = |target: &mut Target, row_base: usize, xs: std::ops::Range<usize>, ey2: f32| {
                    for x in xs {
                        let i = row_base + x;
                        if !target.visible(i) {
                            continue;
                        }
                        let ex = ((x as f64 + 0.5 - c[0]) * inv_size) as f32;
                        if let Some(col) = shade_at(ex * ex + ey2) {
                            target.blend(i, col);
                        }
                    }
                };
                for y in y0..y1 {
                    let ey = ((y as f64 + 0.5 - c[1]) * inv_size) as f32;
                    let ey2 = ey * ey;
                    if ey2 >= 1.0 {
                        continue;
                    }
                    let half_outer = (1.0 - ey2 as f64).sqrt() * size + 1e-4;
                    let ox0 = ((c[0] - half_outer - 0.5).ceil() as i64).clamp(clip[0] as i64, clip[2] as i64) as usize;
                    let ox1 = ((c[0] + half_outer - 0.5).floor() as i64 + 1).clamp(ox0 as i64, clip[2] as i64) as usize;
                    if ox0 >= ox1 {
                        continue;
                    }
                    let yu = y as usize;
                    let row_base = yu * w;
                    let ey_f64 = ey as f64;
                    if core_r > 0.0 && ey_f64.abs() < core_r {
                        let half_core = (core_r2 - ey_f64 * ey_f64).sqrt() * size;
                        let ix0 = ((c[0] - half_core - 0.5).ceil() as i64).clamp(ox0 as i64, ox1 as i64) as usize;
                        let ix1 = ((c[0] + half_core - 0.5).floor() as i64 + 1).clamp(ix0 as i64, ox1 as i64) as usize;
                        shade_range(target, row_base, ox0..ix0, ey2);
                        if ix0 < ix1 {
                            if let Some(px) = opaque_interior {
                                target.replace_run(row_base + ix0..row_base + ix1, px);
                            } else if let Some(ic) = interior {
                                target.blend_run(None, yu, ix0..ix1, ic, 1);
                            }
                        }
                        shade_range(target, row_base, ix1..ox1, ey2);
                    } else {
                        shade_range(target, row_base, ox0..ox1, ey2);
                    }
                }
                continue;
            }
            let q = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
            let pos = q.map(|e| [c[0] + e[0] * size, c[1] + e[1] * size]);
            let v = q.map(|e| [e[0] as f32, e[1] as f32]);
            #[cfg(simd)]
            {
                let mut shade4 = |e: &[crate::render::v128::v128; 2], k: &x4::K| circle4.shade(e, k);
                x4::triangle(target, None, [pos[0], pos[1], pos[2]], [v[0], v[1], v[2]], &mut shade, &mut shade4);
                x4::triangle(target, None, [pos[0], pos[2], pos[3]], [v[0], v[2], v[3]], &mut shade, &mut shade4);
            }
            #[cfg(not(simd))]
            {
                raster::triangle(target, None, [pos[0], pos[1], pos[2]], [v[0], v[1], v[2]], &mut shade);
                raster::triangle(target, None, [pos[0], pos[2], pos[3]], [v[0], v[2], v[3]], &mut shade);
            }
        }
        if let Some(index) = &mut index {
            index.finish_feature(tf, f);
        }
    };
    visit_circles(
        layer,
        ctx,
        tiles,
        clip,
        pad_hint,
        #[cfg(feature = "scene-capture")]
        capturing,
        draw_feature,
    );
}
