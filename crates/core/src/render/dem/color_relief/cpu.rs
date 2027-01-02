//! Sample elevations and map them through the color ramp.
#[cfg(simd)]
use super::simd::RowElCache;
use super::*;

/// Draw one tile of a color-relief layer.
pub(in crate::render::dem) fn draw(
    target: &mut Target,
    ctx: &Ctx,
    tile: &RenderTile,
    dem: &Dem,
    ramp: &ColorRamp,
    mask: Option<&Mask>,
) {
    let stride = dem.stride as f32;
    let scale = (stride - 4.0) / stride;
    let eps = 2.0 / stride;
    let mut shade = |v: &[f32; 2]| Some(ramp.sample(dem, (v[0] * scale + eps) * stride, (v[1] * scale + eps) * stride));
    #[cfg(simd)]
    {
        use crate::render::v128::*;
        use crate::render::x4;
        let f = |x: f32| f32x4_splat(hoist(x));
        let u = dem.unpack;
        let (scale_v, eps_v) = (f(scale), f(eps));
        let (u0, u1, u2, u3) = (f(u[0]), f(u[1]), f(u[2]), f(u[3]));
        let mut last = 0usize;
        let mut shade4 = |v: &[v128; 2], k: &x4::K| {
            let u_coord = f32x4_add(f32x4_mul(v[0], scale_v), eps_v);
            let v_coord = f32x4_add(f32x4_mul(v[1], scale_v), eps_v);
            let px = x4::sample_pixels_raw::<3>((&dem.data, dem.stride, dem.stride, ramp.filter), u_coord, v_coord, k);
            let el =
                f32x4_sub(f32x4_add(f32x4_add(f32x4_mul(px[0], u0), f32x4_mul(px[1], u1)), f32x4_mul(px[2], u2)), u3);
            ramp.shade_el4::<false>(el, &mut last, k)
        };
        let (pts, uv) = quad_geometry(ctx, tile);
        let (a, b) = ([1, 0, 2], [1, 2, 3]);
        let tri = |t: [usize; 3]| (t.map(|i| pts[i]), t.map(|i| uv[i]));
        if let Some(q) = raster::convex_quad(a, b, &pts) {
            if let Some(quad) = raster::QuadSetup::new(target.clip, q, tri(a), tri(b)) {
                let k = x4::K::new();
                let can_const =
                    ramp.filter == Filter::Linear && dem.stride >= 2 && dem.data.len() >= dem.stride * dem.stride;
                let mut el_cache = can_const.then(|| RowElCache::new(dem.stride));
                quad.setup.runs(|y, x0, x1| {
                    let (cut, l, r) = quad.row(y, x0, x1);
                    if can_const && l.gx[1] == 0.0 && l.row == r.row && l.gx == r.gx && l.p0x == r.p0x {
                        let (x0, x1, row_mask) = match mask.and_then(|m| m.clip_run(y, x0, x1)) {
                            Some(run) if run.is_empty() => return,
                            Some(run) => (run.start, run.end, None),
                            None => (x0, x1, mask),
                        };
                        if row_mask.is_none()
                            && let Some(cache) = el_cache.as_mut()
                        {
                            ramp.draw_const_row(target, dem, cache, y, x0, x1, l, &k, &mut shade);
                            return;
                        }
                    }
                    x4::row_pub(target, mask, &k, y, x0, x1, cut, l, r, &mut shade, &mut shade4);
                });
            }
        } else {
            for t in [a, b] {
                let (p, v) = tri(t);
                x4::triangle(target, mask, p, v, &mut shade, &mut shade4);
            }
        }
    }
    #[cfg(not(simd))]
    draw_quad(target, ctx, tile, mask, &mut shade);
}

/// Directly sample DEM tiles for `color-relief` at each output pixel of a projected or globe `warp`,
/// bypassing the intermediate Mercator picture and double bilinear resampling.
pub(in crate::render::dem) fn draw_direct<'a>(
    dst: &mut Target,
    warp: &crate::reproject::Warp,
    tiles: &[(crate::tile::TileId, &'a DemTile)],
    ramp: &ColorRamp,
) -> bool {
    if tiles.is_empty() || ramp.opacity == 0.0 {
        return false;
    }
    let Some((inner_w, inner_h, m)) = inner_dims(warp) else {
        return false;
    };
    let grid = DirectTiles::build(tiles, |&dem| dem.elevations());
    let globe = warp.is_globe();
    let mut row_world: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    let mut cursor = TileCursor::<&'a Dem>::new();
    #[cfg(simd)]
    let k_simd = crate::render::x4::K::new();
    #[cfg(simd)]
    let (bias_cr, mask255_cr, layer_v_cr) = {
        use crate::render::v128::*;
        (f32x4_splat(hoist(0.5_f32.next_down())), i32x4_splat(hoist(255)), u32x4_splat(dst.layer as u32))
    };
    for row in dst.inner_rows(m, inner_h) {
        let y = m + row;
        warp.fill_inner_world_row(y, &mut row_world);
        let row_base = y * dst.w + m;
        let mut col = 0usize;
        let blend_scalar = |dst: &mut Target, cursor: &mut TileCursor<&'a Dem>, c_idx: usize| {
            if !dst.visible(row_base + c_idx) {
                return;
            }
            let Some((mx, my)) = world_unit(row_world[c_idx], globe) else { return };
            let Some(hit) = cursor.resolve(&grid, mx, my, |_, d| d) else { return };
            let dem = hit.value;
            let (u, v) = hit.uv();
            let dim = dem.dim as f32;
            let s = u * dim + 2.0;
            let t = v * dim + 2.0;
            dst.blend(row_base + c_idx, ramp.sample(dem, s, t));
        };
        #[cfg(simd)]
        {
            use crate::render::v128::*;
            use crate::render::x4;
            let f = f32x4_splat;
            let mut last = 0usize;
            while col + 4 <= inner_w {
                let i = row_base + col;
                let keep = if dst.cull { u32x4_le(x4::occlusion4(dst, i), layer_v_cr) } else { k_simd.all_ones };
                if !v128_any_true(keep) {
                    col += 4;
                    continue;
                }
                let mut ok = true;
                let mut shared: Option<(TileId, &Dem)> = None;
                let mut tx = [0.0f32; 4];
                let mut ty = [0.0f32; 4];
                for j in 0..4 {
                    let Some((mx, my)) = world_unit(row_world[col + j], globe) else {
                        ok = false;
                        break;
                    };
                    let Some(hit) = cursor.resolve(&grid, mx, my, |_, d| d) else {
                        ok = false;
                        break;
                    };
                    let dem = hit.value;
                    if let Some((id, _)) = shared {
                        if id != hit.id {
                            ok = false;
                            break;
                        }
                    } else {
                        shared = Some((hit.id, dem));
                    }
                    let (u, v) = hit.uv();
                    let dim = dem.dim as f32;
                    tx[j] = u * dim + 2.0;
                    ty[j] = v * dim + 2.0;
                }
                if ok && let Some((_, dem)) = shared {
                    let px = x4::sample_texels_raw::<3>(
                        (&dem.data, dem.stride, dem.stride, ramp.filter),
                        f32x4(tx[0], tx[1], tx[2], tx[3]),
                        f32x4(ty[0], ty[1], ty[2], ty[3]),
                        &k_simd,
                    );
                    let u = dem.unpack;
                    let part = |i: usize| f32x4_mul(px[i], f(u[i]));
                    let el = f32x4_sub(f32x4_add(f32x4_add(part(0), part(1)), part(2)), f(u[3]));
                    if ramp.simd.all_opaque && (!dst.cull || u32x4_all_true(keep)) {
                        ramp.store_opaque_el4(dst, i, el, &mut last, bias_cr, &k_simd);
                    } else {
                        let s = ramp.shade_el4::<false>(el, &mut last, &k_simd);
                        if let Some(px) = s.uniform
                            && (!dst.cull || u32x4_all_true(keep))
                        {
                            dst.px[i..i + 4].fill(px);
                        } else {
                            x4::blend_unit4(dst, i, s.c, keep, k_simd.one, k_simd.f255, bias_cr, mask255_cr);
                        }
                    }
                    col += 4;
                    continue;
                }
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
    }
    true
}
