//! Sample tiled and image sources directly in the output projection.
use super::sampling::{globe_pixel_rho2, globe_texture_run, row_shrinks, sample_anisotropic, wants_anisotropy};
use super::*;

/// Sample tiled raster textures directly at each output pixel of a projected or globe `warp`,
/// bypassing the intermediate Mercator picture and using per-pixel Jacobian mipmap LOD.
pub(crate) fn draw_direct_tiled<'a>(
    dst: &mut Target,
    warp: &crate::reproject::Warp,
    tiles: &[(TileId, &'a Texture)],
    params: &RasterParams,
    fades: &crate::hash::HashMap<TileId, ParentFade>,
) -> bool {
    if tiles.is_empty() {
        return false;
    }
    let Some((inner_w, inner_h, m)) = inner_dims(warp) else {
        return false;
    };
    let grid = DirectTiles::build(tiles, |&tex| tex);
    let globe = warp.is_globe();
    let tilted = wants_anisotropy(warp);
    let neutral = params.neutral_color();
    let all_opaque = neutral && tiles.iter().all(|(_, tex)| tex.is_opaque());
    if fades.is_empty()
        && !tilted
        && let Some(mesh) = warp.globe_screen_mesh()
    {
        super::globe::draw_globe_mesh_tiled(dst, mesh, m, inner_w, inner_h, &grid, params, neutral, all_opaque);
        return true;
    }
    // The most texels along the whole world.
    let texels = |&(id, tex): &(TileId, &Texture)| tex.size().0.max(tex.size().1) as f64 * (1u64 << id.z) as f64;
    let texels = tiles.iter().map(texels).fold(0.0, f64::max);
    let mut prev: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    let mut curr: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    let mut next: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    let rows = dst.inner_rows(m, inner_h);
    if rows.start > 0 {
        warp.fill_inner_world_row(m + rows.start - 1, &mut prev);
    }
    warp.fill_inner_world_row(m + rows.start, &mut curr);
    // Resolve the parent on a cursor miss, including transitions to a tile with no fade.
    let mut cursor = TileCursor::<(&'a Texture, Option<&ParentFade>)>::new();
    let load = |id: TileId, tex: &'a Texture| (tex, fades.get(&id));
    #[cfg(simd)]
    let (s4, k_simd) = (simd::Shade::new(params, neutral), crate::render::x4::K::new());
    #[cfg(simd)]
    let direct_store = all_opaque && params.opacity == 1.0 && !dst.cull;
    #[cfg(simd)]
    let bias = crate::render::v128::f32x4_splat(crate::render::v128::hoist(0.5_f32.next_down()));
    for row in rows.clone() {
        let y = m + row;
        let has_next = row + 1 < inner_h;
        if has_next {
            warp.fill_inner_world_row(y + 1, &mut next);
        } else {
            next.clear();
        }
        let anisotropic = tilted && row_shrinks(&curr, if has_next { &next } else { &prev }, texels);
        let row_base = y * dst.w + m;
        let mut col = 0usize;
        #[cfg(simd)]
        if fades.is_empty() && !anisotropic {
            use crate::render::v128::*;
            let interior_row = row > 0 && has_next;
            while col + 4 <= inner_w {
                if interior_row
                    && let Some((z, tx, ty, (tex, _))) = cursor.last()
                    && grid.single_zoom == Some(z)
                    && let Some((u, v, rho2)) =
                        globe_texture_run::<true>(&curr, &next, &prev, col, (z, tx, ty), tex.size(), params.mag)
                {
                    let level = tex.level_from_rho2(params.mag, Filter::Linear, rho2);
                    let (uv, vv) = (f32x4(u[0], u[1], u[2], u[3]), f32x4(v[0], v[1], v[2], v[3]));
                    let c = if all_opaque {
                        s4.shade_uv_opaque(level, uv, vv, &k_simd)
                    } else {
                        s4.shade_uv(level, uv, vv, &k_simd)
                    };
                    if direct_store {
                        crate::render::x4::store_opaque_rgb4(
                            dst,
                            row_base + col,
                            [c[0], c[1], c[2]],
                            k_simd.f255,
                            bias,
                            k_simd.alpha_ff,
                        );
                    } else {
                        crate::render::x4::blend_row4(dst, row_base + col, c);
                    }
                    col += 4;
                    continue;
                }
                // Select each pixel's level once, then shade the four together if they share it.
                let samples: [Option<((&'a crate::image::Level, Filter), f32, f32)>; 4] = std::array::from_fn(|j| {
                    let p = curr[col + j];
                    let (mx, my) = world_unit(p, globe)?;
                    let hit = cursor.resolve(&grid, mx, my, load)?;
                    let (tex, _) = hit.value;
                    let rho2 =
                        globe_pixel_rho2(row, col + j, inner_w, p, &prev, &curr, &next, has_next, hit.scale, tex);
                    let (u, v) = hit.uv();
                    Some((tex.level_from_rho2(params.mag, Filter::Linear, rho2), u, v))
                });
                if let [Some((level, u0, v0)), Some((l1, u1, v1)), Some((l2, u2, v2)), Some((l3, u3, v3))] = samples
                    && [l1, l2, l3].iter().all(|l| std::ptr::eq(l.0, level.0) && l.1 == level.1)
                {
                    let (uv, vv) = (f32x4(u0, u1, u2, u3), f32x4(v0, v1, v2, v3));
                    let c = if all_opaque {
                        s4.shade_uv_opaque(level, uv, vv, &k_simd)
                    } else {
                        s4.shade_uv(level, uv, vv, &k_simd)
                    };
                    if direct_store {
                        crate::render::x4::store_opaque_rgb4(
                            dst,
                            row_base + col,
                            [c[0], c[1], c[2]],
                            k_simd.f255,
                            bias,
                            k_simd.alpha_ff,
                        );
                    } else {
                        crate::render::x4::blend_row4(dst, row_base + col, c);
                    }
                } else {
                    for (j, sample) in samples.into_iter().enumerate() {
                        if let Some(((level, filter), u, v)) = sample {
                            let texel = Texture::sample_level(level, filter, u, v);
                            dst.blend(row_base + col + j, params.shade(texel, neutral));
                        }
                    }
                }
                col += 4;
            }
        }
        #[cfg(not(simd))]
        if fades.is_empty() && !anisotropic && row > 0 && has_next {
            while col + 4 <= inner_w {
                if let Some((z, tx, ty, (tex, _))) = cursor.last()
                    && grid.single_zoom == Some(z)
                    && let Some((u, v, rho2)) =
                        globe_texture_run::<true>(&curr, &next, &prev, col, (z, tx, ty), tex.size(), params.mag)
                {
                    let (level, filter) = tex.level_from_rho2(params.mag, Filter::Linear, rho2);
                    for j in 0..4 {
                        let texel = Texture::sample_level(level, filter, u[j], v[j]);
                        dst.blend(row_base + col + j, params.shade(texel, neutral));
                    }
                    col += 4;
                    continue;
                }
                let p = curr[col];
                if let Some((mx, my)) = world_unit(p, globe)
                    && let Some(hit) = cursor.resolve(&grid, mx, my, load)
                {
                    let (tex, _) = hit.value;
                    let rho2 = globe_pixel_rho2(row, col, inner_w, p, &prev, &curr, &next, has_next, hit.scale, tex);
                    let (u, v) = hit.uv();
                    let (level, filter) = tex.level_from_rho2(params.mag, Filter::Linear, rho2);
                    let texel = Texture::sample_level(level, filter, u, v);
                    dst.blend(row_base + col, params.shade(texel, neutral));
                }
                col += 1;
            }
        }
        while col < inner_w {
            let p = curr[col];
            if let Some((mx, my)) = world_unit(p, globe)
                && let Some(hit) = cursor.resolve(&grid, mx, my, load)
            {
                let (tex, fade) = hit.value;
                // Sample `tex`, which covers the world `1 / scale` wide, at `(u, v)`.
                let sample = |tex: &Texture, scale: f64, u: f32, v: f32| {
                    if anisotropic {
                        let (dx, dy) = finite_diff_xy(row, col, inner_w, p, &prev, &curr, &next, has_next);
                        return sample_anisotropic(
                            tex,
                            params.mag,
                            [u, v],
                            dx.map(|d| d * scale),
                            dy.map(|d| d * scale),
                        );
                    }
                    let rho2 = globe_pixel_rho2(row, col, inner_w, p, &prev, &curr, &next, has_next, scale, tex);
                    let (level, filter) = tex.level_from_rho2(params.mag, Filter::Linear, rho2);
                    Texture::sample_level(level, filter, u, v)
                };
                let (u, v) = hit.uv();
                let mut texel = sample(tex, hit.scale, u, v);
                if let Some(fade) = fade {
                    let p_scale = (1u32 << fade.parent_id.z) as f64;
                    let pu = (mx * p_scale - fade.parent_id.x as f64).clamp(0.0, 1.0) as f32;
                    let pv = (my * p_scale - fade.parent_id.y as f64).clamp(0.0, 1.0) as f32;
                    let parent_texel = sample(&fade.tex, p_scale, pu, pv);
                    texel = fade.mix(parent_texel, texel);
                }
                dst.blend(row_base + col, params.shade(texel, neutral));
            }
            col += 1;
        }
        std::mem::swap(&mut prev, &mut curr);
        std::mem::swap(&mut curr, &mut next);
    }
    true
}

/// Sample an image source directly at each output pixel of a projected or globe `warp`,
/// inverting its projective/bilinear Mercator quad without an intermediate Mercator picture.
pub(crate) fn draw_direct_image(
    dst: &mut Target,
    warp: &crate::reproject::Warp,
    corners: [P; 4],
    warp_params: [f64; 3],
    tex: &Texture,
    params: &RasterParams,
) -> bool {
    let neutral = params.neutral_color();
    #[cfg(simd)]
    let (shade4, k) = (simd::Shade::new(params, neutral), crate::render::x4::K::new());
    const LANES: usize = if cfg!(simd) { 4 } else { 1 };
    let rows = dst.clip[1]..dst.clip[3];
    image_sample_batches::<LANES>(warp, rows, corners, warp_params, tex, |i, samples| {
        let samples =
            samples.map(|s| s.map(|(u, v, lambda)| (tex.level_index(params.mag, Filter::Linear, lambda), u, v)));
        #[cfg(simd)]
        if let [Some((level, u0, v0)), Some((l1, u1, v1)), Some((l2, u2, v2)), Some((l3, u3, v3))] = samples
            && level == l1
            && level == l2
            && level == l3
        {
            use crate::render::{v128::f32x4, x4};
            let (u, v) = (f32x4(u0, u1, u2, u3), f32x4(v0, v1, v2, v3));
            let level = (tex.mip_level(level.0), level.1);
            // The original image path normalizes each texel before interpolation.
            if let Some(texel) = x4::sample_icon(level, u, v, &k) {
                x4::blend(dst, i, shade4.shade_texel(texel, &k), k.all_ones);
            }
            return;
        }
        for (j, hit) in samples.into_iter().enumerate() {
            if let Some(((index, filter), u, v)) = hit {
                let texel = Texture::sample_level(tex.mip_level(index), filter, u, v);
                dst.blend(i + j, params.shade(texel, neutral));
            }
        }
    })
}

#[cfg(feature = "gpu-prototype")]
pub(super) fn image_samples(
    warp: &crate::reproject::Warp,
    corners: [P; 4],
    warp_params: [f64; 3],
    tex: &Texture,
    mut sample: impl FnMut(usize, f32, f32, f32),
) -> bool {
    image_sample_batches::<1>(warp, 0..warp.size[1], corners, warp_params, tex, |i, [hit]| {
        if let Some((u, v, lambda)) = hit {
            sample(i, u, v, lambda);
        }
    })
}

/// Invert the same quad and compute the local scale for both backends.
/// Pad partial batches with missing samples so they never cross a row boundary.
fn image_sample_batches<const LANES: usize>(
    warp: &crate::reproject::Warp,
    rows: std::ops::Range<usize>,
    corners: [P; 4],
    warp_params: [f64; 3],
    tex: &Texture,
    mut emit: impl FnMut(usize, [Option<(f32, f32, f32)>; LANES]),
) -> bool {
    let [tl, tr, br, bl] = corners;
    let [wx, wy, blend] = warp_params;
    let min_x = corners.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
    let max_x = corners.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
    let min_y = corners.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
    let max_y = corners.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
    if !(min_x.is_finite() && max_x.is_finite() && min_y.is_finite() && max_y.is_finite())
        || max_x <= min_x
        || max_y <= min_y
    {
        return false;
    }
    let ([w, h], m) = (warp.size, warp.margin);
    let inner_w = w.saturating_sub(2 * m);
    let inner_h = h.saturating_sub(2 * m);
    if inner_w == 0 || inner_h == 0 {
        return false;
    }
    let across = [tr[0] - tl[0] + wx * tr[0], tr[1] - tl[1] + wx * tr[1]];
    let down = [bl[0] - tl[0] + wy * bl[0], bl[1] - tl[1] + wy * bl[1]];
    // Inverse of the projective homography H: [across, down, tl; wx, wy, 1].
    let (a00, a01, a02) = (across[0], down[0], tl[0]);
    let (a10, a11, a12) = (across[1], down[1], tl[1]);
    let (a20, a21, a22) = (wx, wy, 1.0);
    let c00 = a11 * a22 - a12 * a21;
    let c01 = -(a10 * a22 - a12 * a20);
    let c02 = a10 * a21 - a11 * a20;
    let det_h = a00 * c00 + a01 * c01 + a02 * c02;
    let inv_h = (det_h.abs() > 1e-18).then(|| {
        let c10 = -(a01 * a22 - a02 * a21);
        let c11 = a00 * a22 - a02 * a20;
        let c12 = -(a00 * a21 - a01 * a20);
        let c20 = a01 * a12 - a02 * a11;
        let c21 = -(a00 * a12 - a02 * a10);
        let c22 = a00 * a11 - a01 * a10;
        [
            [c00 / det_h, c10 / det_h, c20 / det_h],
            [c01 / det_h, c11 / det_h, c21 / det_h],
            [c02 / det_h, c12 / det_h, c22 / det_h],
        ]
    });
    let parallelogram =
        (tl[0] + br[0] - tr[0] - bl[0]).abs() <= 1e-12 && (tl[1] + br[1] - tr[1] - bl[1]).abs() <= 1e-12;
    let exact_homography = (blend == 0.0 || parallelogram) && inv_h.is_some();
    // Forward map P(u, v) and its Jacobian dP/d(u, v) = [[dx/du, dx/dv], [dy/du, dy/dv]].
    let eval_pos_jac = |u: f64, v: f64| -> ([f64; 2], [[f64; 2]; 2]) {
        let den = wx * u + wy * v + 1.0;
        let inv_d = 1.0 / den;
        let px = (across[0] * u + down[0] * v + tl[0]) * inv_d;
        let py = (across[1] * u + down[1] * v + tl[1]) * inv_d;
        let p_du = [(across[0] - px * wx) * inv_d, (across[1] - py * wx) * inv_d];
        let p_dv = [(down[0] - px * wy) * inv_d, (down[1] - py * wy) * inv_d];
        if blend == 0.0 {
            return ([px, py], [[p_du[0], p_dv[0]], [p_du[1], p_dv[1]]]);
        }
        let bx = (1.0 - v) * (tl[0] + (tr[0] - tl[0]) * u) + v * (bl[0] + (br[0] - bl[0]) * u);
        let by = (1.0 - v) * (tl[1] + (tr[1] - tl[1]) * u) + v * (bl[1] + (br[1] - bl[1]) * u);
        let b_du =
            [(1.0 - v) * (tr[0] - tl[0]) + v * (br[0] - bl[0]), (1.0 - v) * (tr[1] - tl[1]) + v * (br[1] - bl[1])];
        let b_dv = [
            (bl[0] - tl[0]) + ((br[0] - bl[0]) - (tr[0] - tl[0])) * u,
            (bl[1] - tl[1]) + ((br[1] - bl[1]) - (tr[1] - tl[1])) * u,
        ];
        let mix = |a: f64, b: f64| a + (b - a) * blend;
        (
            [mix(px, bx), mix(py, by)],
            [[mix(p_du[0], b_du[0]), mix(p_dv[0], b_dv[0])], [mix(p_du[1], b_du[1]), mix(p_dv[1], b_dv[1])]],
        )
    };
    let invert = |x: f64, y: f64| -> Option<(f64, f64)> {
        if let Some(inv) = inv_h {
            let w_den = inv[2][0] * x + inv[2][1] * y + inv[2][2];
            if exact_homography {
                if w_den <= 0.0 {
                    return None;
                }
                let u = (inv[0][0] * x + inv[0][1] * y + inv[0][2]) / w_den;
                let v = (inv[1][0] * x + inv[1][1] * y + inv[1][2]) / w_den;
                return ((0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v)).then_some((u, v));
            }
            let (mut u, mut v) = if w_den.abs() > 1e-12 {
                (
                    ((inv[0][0] * x + inv[0][1] * y + inv[0][2]) / w_den).clamp(-0.5, 1.5),
                    ((inv[1][0] * x + inv[1][1] * y + inv[1][2]) / w_den).clamp(-0.5, 1.5),
                )
            } else {
                (0.5, 0.5)
            };
            for _ in 0..6 {
                let (p, j) = eval_pos_jac(u, v);
                let (rx, ry) = (p[0] - x, p[1] - y);
                if rx.abs() + ry.abs() < 1e-13 {
                    break;
                }
                let det = j[0][0] * j[1][1] - j[0][1] * j[1][0];
                if det.abs() < 1e-18 {
                    return None;
                }
                u -= (j[1][1] * rx - j[0][1] * ry) / det;
                v -= (-j[1][0] * rx + j[0][0] * ry) / det;
            }
            let (p, _) = eval_pos_jac(u, v);
            if (p[0] - x).abs() + (p[1] - y).abs() < 1e-9 && (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
                Some((u, v))
            } else {
                None
            }
        } else {
            let (mut u, mut v) = (0.5, 0.5);
            for _ in 0..8 {
                let (p, j) = eval_pos_jac(u, v);
                let (rx, ry) = (p[0] - x, p[1] - y);
                if rx.abs() + ry.abs() < 1e-13 {
                    break;
                }
                let det = j[0][0] * j[1][1] - j[0][1] * j[1][0];
                if det.abs() < 1e-18 {
                    return None;
                }
                u -= (j[1][1] * rx - j[0][1] * ry) / det;
                v -= (-j[1][0] * rx + j[0][0] * ry) / det;
            }
            let (p, _) = eval_pos_jac(u, v);
            ((p[0] - x).abs() + (p[1] - y).abs() < 1e-9 && (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v))
                .then_some((u, v))
        }
    };
    let globe = warp.is_globe();
    let (tw, th) = tex.size();
    let (tw_f, th_f) = (tw as f64, th as f64);
    let mut prev: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    let mut curr: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    let mut next: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    let first = rows.start.max(m) - m;
    let rows = first..(rows.end.min(m + inner_h).max(m) - m).max(first);
    if rows.start > 0 {
        warp.fill_inner_world_row(m + rows.start - 1, &mut prev);
    }
    warp.fill_inner_world_row(m + rows.start, &mut curr);
    let diff = |a: [f64; 2], b: [f64; 2]| -> [f64; 2] {
        let mut dx = b[0] - a[0];
        if dx > 0.5 {
            dx -= 1.0;
        } else if dx < -0.5 {
            dx += 1.0;
        }
        [dx, b[1] - a[1]]
    };
    let smaller = |a: [f64; 2], b: [f64; 2]| {
        if a[0] * a[0] + a[1] * a[1] <= b[0] * b[0] + b[1] * b[1] { a } else { b }
    };
    let mut drawn = false;
    for row in rows.clone() {
        let y = m + row;
        let has_next = row + 1 < inner_h;
        if has_next {
            warp.fill_inner_world_row(y + 1, &mut next);
        } else {
            next.clear();
        }
        let row_base = y * w + m;
        let sample = |col: usize| {
            let p = *curr.get(col)?;
            if !(p[0].is_finite() && p[1].is_finite()) {
                return None;
            }
            if !globe && !(0.0..=1.0).contains(&p[1]) {
                return None;
            }
            let my = p[1];
            if my < min_y || my > max_y {
                return None;
            }
            let k_min = (min_x - p[0]).ceil() as i32;
            let k_max = (max_x - p[0]).floor() as i32;
            let mut hit = None;
            for k in k_min..=k_max {
                if let Some(uv) = invert(p[0] + k as f64, my) {
                    hit = Some(uv);
                    break;
                }
            }
            let (u, v) = hit?;
            let lambda = if my <= 1e-9 || my >= 1.0 - 1e-8 {
                0.0
            } else {
                let dm_dx = match (
                    col > 0 && curr[col - 1][0].is_finite(),
                    col + 1 < inner_w && curr[col + 1][0].is_finite(),
                ) {
                    (true, true) => smaller(diff(curr[col - 1], p), diff(p, curr[col + 1])),
                    (false, true) => diff(p, curr[col + 1]),
                    (true, false) => diff(curr[col - 1], p),
                    (false, false) => [0.0, 0.0],
                };
                let dm_dy = match (row > 0 && prev[col][0].is_finite(), has_next && next[col][0].is_finite()) {
                    (true, true) => smaller(diff(prev[col], p), diff(p, next[col])),
                    (false, true) => diff(p, next[col]),
                    (true, false) => diff(prev[col], p),
                    (false, false) => [0.0, 0.0],
                };
                let (_, j) = eval_pos_jac(u, v);
                let det = j[0][0] * j[1][1] - j[0][1] * j[1][0];
                if det.abs() <= 1e-18 {
                    0.0
                } else {
                    let du_dx = (j[1][1] * dm_dx[0] - j[0][1] * dm_dx[1]) / det * tw_f;
                    let dv_dx = (-j[1][0] * dm_dx[0] + j[0][0] * dm_dx[1]) / det * th_f;
                    let du_dy = (j[1][1] * dm_dy[0] - j[0][1] * dm_dy[1]) / det * tw_f;
                    let dv_dy = (-j[1][0] * dm_dy[0] + j[0][0] * dm_dy[1]) / det * th_f;
                    let rho2 = (du_dx * du_dx + dv_dx * dv_dx).max(du_dy * du_dy + dv_dy * dv_dy);
                    if rho2 <= 1.0 {
                        0.0
                    } else if rho2 <= 2.0 {
                        0.25
                    } else {
                        0.5 * rho2.log2() as f32
                    }
                }
            };
            Some((u as f32, v as f32, lambda))
        };
        for col in (0..inner_w).step_by(LANES) {
            let samples = std::array::from_fn(|j| sample(col + j));
            if samples.iter().any(Option::is_some) {
                emit(row_base + col, samples);
                drawn = true;
            }
        }
        std::mem::swap(&mut prev, &mut curr);
        std::mem::swap(&mut curr, &mut next);
    }
    drawn
}
