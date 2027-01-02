//! Shade tile quads or sample slopes directly through the view projection.
use super::*;
use crate::render::direct::finite_diff_xy;
use crate::reproject::in_cap;

/// Draw one tile's hillshade, preparing its slopes only if a pixel is drawn (a tile in the
/// cropped margin only lends its border to its neighbors).
pub(in crate::render::dem) fn draw(
    target: &mut Target,
    ctx: &Ctx,
    tile: &RenderTile,
    dem: &DemTile,
    params: &HillshadeParams,
    mask: Option<&Mask>,
) {
    let identity = ctx.transform.identity;
    // GL JS interpolates the latitude across the tile, which makes slopes up to 55% too gentle at
    // low zooms. Take it from the Mercator position, as projected views do.
    let row_scale = (!identity).then(|| RowScale::new(tile.canonical));
    // The slopes texture is `dim + 2` texels square.
    let (sw, sh) = ((dem.dim() + 2) as f32, (dem.dim() + 2) as f32);
    // Raster sources are not reparsed when overzoomed: their tiles keep `overscaledZ` = the
    // canonical zoom.
    let zoom = tile.canonical.z as f64;
    let mut shade = |v: &[f32; 2]| {
        let tp = [(v[0] * (sw - 2.0) + 1.0) / sw, (v[1] * (sh - 2.0) + 1.0) / sh];
        let px = dem.slopes(zoom, identity).sample(tp[0], tp[1], params.filter, params.filter, 0.0);
        let scale_factor = row_scale.as_ref().map_or(1.0, |s| s.at(v[1]));
        let deriv = [(px[0] - 128.0 / 255.0) * 8.0 / scale_factor, (px[1] - 128.0 / 255.0) * 8.0 / scale_factor];
        Some(params.shade(deriv))
    };
    #[cfg(simd)]
    {
        #[cold]
        #[inline(never)]
        fn init_slopes(dem: &DemTile, zoom: f64, identity: bool, filter: Filter) -> (&crate::image::Level, Filter) {
            dem.slopes(zoom, identity).level(filter, filter, 0.0)
        }
        let (pts, uv) = quad_geometry(ctx, tile);
        let (a, b) = ([1, 0, 2], [1, 2, 3]);
        let tri = |t: [usize; 3]| (t.map(|i| pts[i]), t.map(|i| uv[i]));
        let s4 = simd::Standard::new(params, row_scale, sw, sh);
        let level_cache: core::cell::Cell<Option<(&crate::image::Level, Filter)>> = core::cell::Cell::new(None);
        let get_level = || match level_cache.get() {
            Some(l) => l,
            None => {
                let l = init_slopes(dem, zoom, identity, params.filter);
                level_cache.set(Some(l));
                l
            }
        };
        let mut shade4 =
            |v: &[crate::render::v128::v128; 2], k: &crate::render::x4::K| s4.shade_level(get_level(), v, k);
        if let Some(q) = raster::convex_quad(a, b, &pts) {
            if let Some(quad) = raster::QuadSetup::new(target.clip, q, tri(a), tri(b)) {
                let k = crate::render::x4::K::new();
                quad.setup.runs(|y, x0, x1| {
                    let (cut, l, r) = quad.row(y, x0, x1);
                    if params.method != 4
                        && params.filter == Filter::Linear
                        && l.gx[1] == 0.0
                        && l.row == r.row
                        && l.gx == r.gx
                        && l.p0x == r.p0x
                    {
                        let (x0, x1, row_mask) = match mask.and_then(|m| m.clip_run(y, x0, x1)) {
                            Some(run) if run.is_empty() => return,
                            Some(run) => (run.start, run.end, None),
                            None => (x0, x1, mask),
                        };
                        if row_mask.is_none() {
                            let (lvl, _) = get_level();
                            if lvl.w >= 2 && lvl.h >= 2 && lvl.px.len() >= lvl.w * lvl.h {
                                s4.draw_const_row(target, lvl, y, x0, x1, l, &k, &mut shade);
                                return;
                            }
                        }
                    }
                    crate::render::x4::row_pub(target, mask, &k, y, x0, x1, cut, l, r, &mut shade, &mut shade4);
                });
            }
        } else {
            for t in [a, b] {
                let (p, v) = tri(t);
                crate::render::x4::triangle(target, mask, p, v, &mut shade, &mut shade4);
            }
        }
    }
    #[cfg(not(simd))]
    draw_quad(target, ctx, tile, mask, &mut shade);
}

/// Directly sample DEM tiles for `hillshade` at each output pixel of a projected or globe `warp`,
/// bypassing the intermediate Mercator picture, using exact spherical `sech(π(1-2y))` metric slope
/// scaling, and (for non-globe `anchor: "viewport"`) rotating slopes into the local viewport frame
/// via the polar decomposition of the projection's Jacobian.
pub(in crate::render::dem) fn draw_direct<'a>(
    dst: &mut Target,
    warp: &crate::reproject::Warp,
    tiles: &[(crate::tile::TileId, &'a DemTile)],
    params: &HillshadeParams,
) -> bool {
    if tiles.is_empty() {
        return false;
    }
    let Some((inner_w, inner_h, m)) = inner_dims(warp) else {
        return false;
    };
    let grid = DirectTiles::build(tiles, |&dem| dem);
    let globe = warp.is_globe();
    let local_vp = params.local_viewport && !globe;
    let rows = dst.inner_rows(m, inner_h);
    let mut prev: Vec<[f64; 2]> = Vec::new();
    let mut curr: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    let mut next: Vec<[f64; 2]> = Vec::new();
    if local_vp {
        prev.reserve(inner_w);
        next.reserve(inner_w);
        if rows.start > 0 {
            warp.fill_inner_world_row(m + rows.start - 1, &mut prev);
        }
        warp.fill_inner_world_row(m + rows.start, &mut curr);
    }
    let cos_lut = mercator_cos_lat_lut();
    // No DEM covers a polar cap. Stretching the slopes of Mercator's last row over it would turn the
    // cliff where the data ends into a dark disc.
    let flat = params.shade([0.0; 2]);
    type SlopeTile<'t> = (&'t Texture, &'t crate::image::Level, crate::image::Filter, f32, f32);
    let mut cursor = TileCursor::<SlopeTile<'a>>::new();
    let load_slope = |id: TileId, dem: &'a DemTile| -> SlopeTile<'a> {
        let tex = dem.slopes(id.z as f64, false);
        let (lvl, filter) = tex.level(params.filter, params.filter, 0.0);
        let sw = (dem.dim() + 2) as f32;
        (tex, lvl, filter, (sw - 2.0) / sw, 1.0 / sw)
    };
    #[cfg(simd)]
    let simd_std = Some((simd::Standard::new(params, None, 1.0, 1.0), crate::render::x4::K::new()));
    #[cfg(simd)]
    let (bias_h, mask255_h, layer_v_h) = {
        use crate::render::v128::*;
        (f32x4_splat(hoist(0.5_f32.next_down())), i32x4_splat(hoist(255)), u32x4_splat(dst.layer as u32))
    };
    let local_turn = |row: usize,
                      col: usize,
                      p: [f64; 2],
                      prev: &[[f64; 2]],
                      curr: &[[f64; 2]],
                      next: &[[f64; 2]],
                      has_next: bool|
     -> (f32, f32) {
        if col > 0 && col + 1 < inner_w && row > 0 && has_next {
            let (l, r, u, d) = (curr[col - 1], curr[col + 1], prev[col], next[col]);
            if l[0].is_finite() && r[0].is_finite() && u[0].is_finite() && d[0].is_finite() {
                let dmx = r[0] - l[0];
                let dmy_x = d[0] - u[0];
                if dmx.abs() < 0.5 && dmy_x.abs() < 0.5 {
                    let rx = dmx + (d[1] - u[1]);
                    let ry = (r[1] - l[1]) - dmy_x;
                    let len2 = rx * rx + ry * ry;
                    if len2 > 1e-24 {
                        let inv = 1.0 / len2.sqrt();
                        return ((rx * inv) as f32, (ry * inv) as f32);
                    }
                }
            }
        }
        let (dm_dx, dm_dy) = finite_diff_xy(row, col, inner_w, p, prev, curr, next, has_next);
        let rx = dm_dx[0] + dm_dy[1];
        let ry = dm_dx[1] - dm_dy[0];
        let len2 = rx * rx + ry * ry;
        if len2 > 1e-24 {
            let inv = 1.0 / len2.sqrt();
            ((rx * inv) as f32, (ry * inv) as f32)
        } else {
            (params.fallback_turn[0], params.fallback_turn[1])
        }
    };
    for row in rows {
        let y = m + row;
        let has_next = local_vp && row + 1 < inner_h;
        if local_vp {
            if has_next {
                warp.fill_inner_world_row(y + 1, &mut next);
            } else {
                next.clear();
            }
        } else {
            warp.fill_inner_world_row(y, &mut curr);
        }
        let row_base = y * dst.w + m;
        let mut col = 0usize;
        let blend_scalar = |dst: &mut Target, cursor: &mut TileCursor<SlopeTile<'a>>, c_idx: usize| {
            if !dst.visible(row_base + c_idx) {
                return;
            }
            let p = curr[c_idx];
            let Some((mx, my)) = world_unit(p, globe) else { return };
            let Some(hit) = cursor.resolve(&grid, mx, my, load_slope) else { return };
            if in_cap(p[1]) {
                dst.blend(row_base + c_idx, flat);
                return;
            }
            let (tex, _, _, a, b) = hit.value;
            let (u, v) = hit.uv();
            let px = tex.sample(u * a + b, v * a + b, params.filter, params.filter, 0.0);
            let inv_scale = 8.0 / mercator_cos_lat_with(cos_lut, my);
            let mut deriv = [(px[0] - 128.0 / 255.0) * inv_scale, (px[1] - 128.0 / 255.0) * inv_scale];
            if local_vp {
                let (cos_t, sin_t) = local_turn(row, c_idx, p, &prev, &curr, &next, has_next);
                deriv = [deriv[0] * cos_t + deriv[1] * sin_t, -deriv[0] * sin_t + deriv[1] * cos_t];
            }
            dst.blend(row_base + c_idx, params.shade(deriv));
        };
        #[cfg(simd)]
        if let Some((ref s4, ref k)) = simd_std {
            use crate::render::v128::*;
            while col + 4 <= inner_w {
                let i = row_base + col;
                let keep =
                    if dst.cull { u32x4_le(crate::render::x4::occlusion4(dst, i), layer_v_h) } else { k.all_ones };
                if !v128_any_true(keep) {
                    col += 4;
                    continue;
                }
                let mut ok = true;
                let mut shared: Option<(TileId, &'a crate::image::Level, crate::image::Filter)> = None;
                let mut tx = [0.0f32; 4];
                let mut ty = [0.0f32; 4];
                let mut inv = [0.0f32; 4];
                for j in 0..4 {
                    let p = curr[col + j];
                    let Some((mx, my)) = world_unit(p, globe).filter(|_| !in_cap(p[1])) else {
                        ok = false;
                        break;
                    };
                    let Some(hit) = cursor.resolve(&grid, mx, my, load_slope) else {
                        ok = false;
                        break;
                    };
                    let (_, lvl, filter, a, b) = hit.value;
                    if let Some((id, _, _)) = shared {
                        if id != hit.id {
                            ok = false;
                            break;
                        }
                    } else {
                        shared = Some((hit.id, lvl, filter));
                    }
                    let (u, v) = hit.uv();
                    let w = lvl.w as f32;
                    let h = lvl.h as f32;
                    tx[j] = (u * a + b) * w;
                    ty[j] = (v * a + b) * h;
                    inv[j] = 8.0 / mercator_cos_lat_with(cos_lut, my);
                }
                if ok && let Some((_, lvl, filter)) = shared {
                    let rot = local_vp.then(|| {
                        let mut ct = [0.0f32; 4];
                        let mut st = [0.0f32; 4];
                        for j in 0..4 {
                            let (c, s) = local_turn(row, col + j, curr[col + j], &prev, &curr, &next, has_next);
                            ct[j] = c;
                            st[j] = s;
                        }
                        (f32x4(ct[0], ct[1], ct[2], ct[3]), f32x4(st[0], st[1], st[2], st[3]))
                    });
                    s4.blend_direct(
                        lvl,
                        filter,
                        f32x4(tx[0], tx[1], tx[2], tx[3]),
                        f32x4(ty[0], ty[1], ty[2], ty[3]),
                        f32x4(inv[0], inv[1], inv[2], inv[3]),
                        rot,
                        dst,
                        i,
                        keep,
                        bias_h,
                        mask255_h,
                        k,
                    );
                    col += 4;
                    continue;
                }
                // Boundary/seam quad: fall back to scalar for these 4 pixels.
                for j in 0..4 {
                    blend_scalar(dst, &mut cursor, col + j);
                }
                col += 4;
            }
        }
        while col < inner_w {
            blend_scalar(dst, &mut cursor, col);
            col += 1;
        }
        if local_vp {
            std::mem::swap(&mut prev, &mut curr);
            std::mem::swap(&mut curr, &mut next);
        }
    }
    true
}

#[cfg(feature = "scene-capture")]
pub(in crate::render::dem) fn capture(scene: &mut crate::Scene, i: usize, target: &Target, drawn: bool) {
    use crate::SceneItem;
    if (target.w, target.h) == (scene.width, scene.height)
        && scene.items.iter().all(|item| {
            matches!(item, SceneItem::Background { .. } | SceneItem::Fill { .. } | SceneItem::FillTriangles { .. })
        })
    {
        // Keep a single shaded base below vector strokes and labels.
        let pixels = target.px.data.iter().map(|&[r, g, b, _]| [r, g, b]).collect();
        scene.items.push(SceneItem::Terrain { pixels });
    } else if drawn {
        scene.require_raster(i);
    }
}
