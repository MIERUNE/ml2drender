//! Rasterize the globe mesh in bands and select mip levels along each row.
use super::sampling::{globe_pixel_rho2, globe_texture_run};
use super::*;

/// Sample tiled raster textures on a pure-globe view (`z < 3`) by projecting GL JS's 128-cell
/// world mesh, rasterizing in 32-row horizontal bands with exact linear span clipping, and
/// streaming directly to the mipmap sampler without allocating a full-screen coordinate table.
#[expect(clippy::too_many_arguments)]
pub(super) fn draw_globe_mesh_tiled<'a>(
    dst: &mut Target,
    mesh: crate::reproject::GlobeScreenMesh,
    margin: usize,
    inner_w: usize,
    inner_h: usize,
    grid: &DirectTiles<&'a Texture>,
    params: &RasterParams,
    neutral: bool,
    all_opaque: bool,
) {
    const BAND: usize = 32;
    let grid_n = mesh.globe.grid_n;
    let verts = project_globe_mesh_vertices(mesh);
    let num_bands = inner_h.div_ceil(BAND);
    let mut band_bins: Vec<Vec<u32>> = (0..num_bands).map(|_| Vec::with_capacity(1024)).collect();
    bin_globe_triangles(&verts, grid_n, inner_w, inner_h, BAND, &mut band_bins);

    let band_rows = (BAND + 2).min(inner_h);
    let mut band = vec![[f64::NAN; 2]; band_rows * inner_w];
    let mut tile_cursor = TileCursor::<&'a Texture>::new();

    #[cfg(simd)]
    let (s4, k_simd) = (simd::Shade::new(params, neutral), crate::render::x4::K::new());
    #[cfg(simd)]
    let direct_store = all_opaque && params.opacity == 1.0 && !dst.cull;
    #[cfg(simd)]
    let bias = crate::render::v128::f32x4_splat(crate::render::v128::hoist(0.5_f32.next_down()));
    #[cfg(not(simd))]
    let _ = all_opaque;

    // Track the written span of each row, including halo rows used by mip selection.
    let mut spans = [(inner_w, 0usize); BAND + 2];
    let rows = dst.inner_rows(margin, inner_h);
    for (b_idx, bin) in band_bins.iter().enumerate() {
        let band_y0 = b_idx * BAND;
        let band_y1 = (band_y0 + BAND).min(inner_h);
        if band_y1 <= rows.start || band_y0 >= rows.end {
            continue;
        }
        let buf_y0 = band_y0.saturating_sub(1);
        let buf_y1 = (band_y1 + 1).min(inner_h);
        // Clear only previously written pixels. Holes between spans must stay NaN.
        for (row, span) in band.chunks_exact_mut(inner_w).zip(&mut spans) {
            let (lo, hi) = *span;
            if lo < hi {
                row[lo..hi].fill([f64::NAN; 2]);
                *span = (inner_w, 0);
            }
        }
        rasterize_globe_band(&verts, grid_n, bin, inner_w, buf_y0..buf_y1, &mut band, &mut spans);

        for row in band_y0.max(rows.start)..band_y1.min(rows.end) {
            let local = row - buf_y0;
            let (lo, hi) = spans[local];
            if lo >= hi {
                continue;
            }
            let curr_row = &band[local * inner_w..(local + 1) * inner_w];
            let prev_row = if row > 0 { &band[(local - 1) * inner_w..local * inner_w] } else { &[] };
            let next_row = if row + 1 < inner_h { &band[(local + 1) * inner_w..(local + 2) * inner_w] } else { &[] };
            let has_next = row + 1 < inner_h;
            let row_base = (margin + row) * dst.w + margin;

            #[cfg(simd)]
            {
                use crate::render::v128::*;
                let mut run_start = 0usize;
                let mut run_len = 0usize;
                let mut run_lvl: Option<(&crate::image::Level, Filter)> = None;
                let mut us = [0.0f32; 4];
                let mut vs = [0.0f32; 4];
                let flush = |dst: &mut Target,
                             start: usize,
                             len: usize,
                             lvl: (&crate::image::Level, Filter),
                             us: [f32; 4],
                             vs: [f32; 4]| {
                    if len == 4 {
                        let (uv, vv) = (f32x4(us[0], us[1], us[2], us[3]), f32x4(vs[0], vs[1], vs[2], vs[3]));
                        let c = if all_opaque {
                            s4.shade_uv_opaque(lvl, uv, vv, &k_simd)
                        } else {
                            s4.shade_uv(lvl, uv, vv, &k_simd)
                        };
                        if direct_store {
                            crate::render::x4::store_opaque_rgb4(
                                dst,
                                row_base + start,
                                [c[0], c[1], c[2]],
                                k_simd.f255,
                                bias,
                                k_simd.alpha_ff,
                            );
                        } else {
                            crate::render::x4::blend_row4(dst, row_base + start, c);
                        }
                    } else {
                        for j in 0..len {
                            let texel = Texture::sample_level(lvl.0, lvl.1, us[j], vs[j]);
                            dst.blend(row_base + start + j, params.shade(texel, neutral));
                        }
                    }
                };
                let mut cursor = lo;
                while cursor < hi {
                    let col = cursor;
                    if run_len == 0
                        && has_next
                        && col + 4 <= hi
                        && let Some((z, tx, ty, tex)) = tile_cursor.last()
                        && grid.single_zoom == Some(z)
                        && let Some((u, v, rho2)) = globe_texture_run::<false>(
                            curr_row,
                            next_row,
                            prev_row,
                            col,
                            (z, tx, ty),
                            tex.size(),
                            params.mag,
                        )
                    {
                        flush(dst, col, 4, tex.level_from_rho2(params.mag, Filter::Linear, rho2), u, v);
                        cursor += 4;
                        continue;
                    }
                    cursor += 1;
                    let p = curr_row[col];
                    if !p[0].is_finite() {
                        continue;
                    }
                    let mx = wrap_unit(p[0]);
                    let my = p[1].clamp(0.0, 1.0 - 1e-12);
                    let Some(hit) = tile_cursor.resolve(grid, mx, my, |_, tex| tex) else {
                        continue;
                    };
                    let rho2 = globe_pixel_rho2(
                        row, col, inner_w, p, prev_row, curr_row, next_row, has_next, hit.scale, hit.value,
                    );
                    let lvl = hit.value.level_from_rho2(params.mag, Filter::Linear, rho2);
                    let same_lvl = run_lvl.is_some_and(|cur| std::ptr::eq(cur.0, lvl.0) && cur.1 == lvl.1);
                    if run_len > 0 && (!same_lvl || run_start + run_len != col) {
                        flush(dst, run_start, run_len, run_lvl.unwrap(), us, vs);
                        run_len = 0;
                    }
                    if run_len == 0 {
                        run_start = col;
                        run_lvl = Some(lvl);
                    }
                    let (u, v) = hit.uv();
                    us[run_len] = u;
                    vs[run_len] = v;
                    run_len += 1;
                    if run_len == 4 {
                        flush(dst, run_start, 4, lvl, us, vs);
                        run_len = 0;
                    }
                }
                if run_len > 0 {
                    flush(dst, run_start, run_len, run_lvl.unwrap(), us, vs);
                }
            }
            #[cfg(not(simd))]
            {
                let mut col = lo;
                while col < hi {
                    if has_next
                        && col + 4 <= hi
                        && let Some((z, tx, ty, tex)) = tile_cursor.last()
                        && grid.single_zoom == Some(z)
                        && let Some((u, v, rho2)) = globe_texture_run::<false>(
                            curr_row,
                            next_row,
                            prev_row,
                            col,
                            (z, tx, ty),
                            tex.size(),
                            params.mag,
                        )
                    {
                        let (lvl, filter) = tex.level_from_rho2(params.mag, Filter::Linear, rho2);
                        for j in 0..4 {
                            let texel = Texture::sample_level(lvl, filter, u[j], v[j]);
                            dst.blend(row_base + col + j, params.shade(texel, neutral));
                        }
                        col += 4;
                        continue;
                    }
                    let p = curr_row[col];
                    col += 1;
                    if !p[0].is_finite() {
                        continue;
                    }
                    let mx = wrap_unit(p[0]);
                    let my = p[1].clamp(0.0, 1.0 - 1e-12);
                    let Some(hit) = tile_cursor.resolve(grid, mx, my, |_, tex| tex) else {
                        continue;
                    };
                    let rho2 = globe_pixel_rho2(
                        row,
                        col - 1,
                        inner_w,
                        p,
                        prev_row,
                        curr_row,
                        next_row,
                        has_next,
                        hit.scale,
                        hit.value,
                    );
                    let (lvl, filter) = hit.value.level_from_rho2(params.mag, Filter::Linear, rho2);
                    let (u, v) = hit.uv();
                    let texel = Texture::sample_level(lvl, filter, u, v);
                    dst.blend(row_base + col - 1, params.shade(texel, neutral));
                }
            }
        }
    }
}

fn project_globe_mesh_vertices(mesh: crate::reproject::GlobeScreenMesh) -> Vec<[f64; 4]> {
    let g = mesh.globe;
    let n = g.grid_n;
    let inv_n = 1.0 / n as f64;
    let longs: Vec<(f64, f64)> =
        (0..=n).map(|i| ((i as f64 * inv_n - 0.5) * std::f64::consts::TAU - g.lon_0_rad).sin_cos()).collect();
    let mut verts = Vec::with_capacity((n + 3) * (n + 1));
    let [ox, oy] = mesh.origin;
    let [ax, ay] = mesh.axis_x;
    let [bx, by] = mesh.axis_y;
    for j in -1..=(n as isize + 1) {
        let (sinphi, cosphi) = if j == -1 {
            (1.0, 0.0)
        } else if j == n as isize + 1 {
            (-1.0, 0.0)
        } else {
            let v = j as f64 * inv_n;
            ((1.0 - 2.0 * v) * std::f64::consts::PI).sinh().atan().sin_cos()
        };
        for &(sinlam, coslam) in &longs {
            let zp = sinphi * g.sinph0 + cosphi * g.cosph0 * coslam;
            let q = g.dist / (g.dist + g.radius * (1.0 - zp));
            let x_crs = g.radius * cosphi * sinlam * q;
            let y_crs = g.radius * (sinphi * g.cosph0 - cosphi * g.sinph0 * coslam) * q;
            let sx = ox + ax * x_crs + bx * y_crs;
            let sy = oy + ay * x_crs + by * y_crs;
            verts.push([sx, sy, q, (zp - g.horizon_z) * q]);
        }
    }
    verts
}

fn bin_globe_triangles(
    verts: &[[f64; 4]],
    grid_n: usize,
    inner_w: usize,
    inner_h: usize,
    band_h: usize,
    bins: &mut [Vec<u32>],
) {
    let cols = grid_n + 1;
    let rows = grid_n + 2;
    let w_hi = inner_w as f64 - 0.5;
    let h_hi = inner_h as f64 - 0.5;
    let max_band = bins.len() - 1;
    for j in 0..rows {
        let top = &verts[j * cols..(j + 1) * cols];
        let bot = &verts[(j + 1) * cols..(j + 2) * cols];
        for i in 0..grid_n {
            let (va, vb, vc, ve) = (top[i], top[i + 1], bot[i], bot[i + 1]);
            for (half, (a, b, c)) in [(0u32, (va, vb, vc)), (1u32, (ve, vc, vb))] {
                if a[3].max(b[3]).max(c[3]) < 0.0 {
                    continue;
                }
                let det = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
                if det <= 1e-12 {
                    continue;
                }
                let min_x = a[0].min(b[0]).min(c[0]);
                let max_x = a[0].max(b[0]).max(c[0]);
                if max_x < 0.5 || min_x > w_hi {
                    continue;
                }
                let min_y = a[1].min(b[1]).min(c[1]);
                let max_y = a[1].max(b[1]).max(c[1]);
                if max_y < 0.5 || min_y > h_hi {
                    continue;
                }
                let y0 = (min_y - 0.5 - 1e-6).ceil().max(0.0) as usize;
                let y1 = ((max_y - 0.5 + 1e-6).floor() as isize + 1).clamp(0, inner_h as isize) as usize;
                if y0 >= y1 {
                    continue;
                }
                let b_lo = y0.saturating_sub(1) / band_h;
                let b_hi = (y1.min(inner_h - 1) / band_h).min(max_band);
                let code = (j as u32) | ((i as u32) << 10) | (half << 20);
                for bin in &mut bins[b_lo..=b_hi] {
                    bin.push(code);
                }
            }
        }
    }
}

fn rasterize_globe_band(
    verts: &[[f64; 4]],
    grid_n: usize,
    bin: &[u32],
    inner_w: usize,
    rows: std::ops::Range<usize>,
    band: &mut [[f64; 2]],
    spans: &mut [(usize, usize)],
) {
    let (buf_y0, buf_y1) = (rows.start, rows.end);
    let cols = grid_n + 1;
    let inv_n = 1.0 / grid_n as f64;
    let band_min = buf_y0 as f64;
    let band_max = buf_y1 as f64;
    let w_hi = inner_w as f64 - 0.5;
    for &code in bin {
        let j = (code & 0x3ff) as usize;
        let i = ((code >> 10) & 0x3ff) as usize;
        let half = code >> 20;
        let top = j * cols + i;
        let bot = (j + 1) * cols + i;
        let u0 = i as f64 * inv_n;
        let u1 = (i + 1) as f64 * inv_n;
        let v0 = ((j as isize - 1) as f64 * inv_n).clamp(0.0, 1.0);
        let v1 = (j as f64 * inv_n).clamp(0.0, 1.0);
        let ((a, au, av), (b, bu, bv), (c, cu, cv)) = if half == 0 {
            ((verts[top], u0, v0), (verts[top + 1], u1, v0), (verts[bot], u0, v1))
        } else {
            ((verts[bot + 1], u1, v1), (verts[bot], u0, v1), (verts[top + 1], u1, v0))
        };
        let y0 = ((a[1].min(b[1]).min(c[1]) - 0.5 - 1e-6).ceil().max(band_min)) as usize;
        let y1 = (((a[1].max(b[1]).max(c[1]) - 0.5 + 1e-6).floor() + 1.0).min(band_max).max(0.0)) as usize;
        if y0 >= y1 {
            continue;
        }
        let det = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        let inv_det = 1.0 / det;
        let dh_dx = (c[1] - a[1]) * inv_det;
        let dh_dy = -(c[0] - a[0]) * inv_det;
        let h0 = -a[0] * dh_dx - a[1] * dh_dy;
        let dk_dx = -(b[1] - a[1]) * inv_det;
        let dk_dy = (b[0] - a[0]) * inv_det;
        let k0 = -a[0] * dk_dx - a[1] * dk_dy;

        let plane = |fa: f64, fb: f64, fc: f64| -> (f64, f64, f64) {
            let db = fb - fa;
            let dc = fc - fa;
            let dx = db * dh_dx + dc * dk_dx;
            let dy = db * dh_dy + dc * dk_dy;
            (fa - a[0] * dx - a[1] * dy, dx, dy)
        };
        let (q0, q_dx, q_dy) = plane(a[2], b[2], c[2]);
        let (uq0, uq_dx, uq_dy) = plane(au * a[2], bu * b[2], cu * c[2]);
        let (vq0, vq_dx, vq_dy) = plane(av * a[2], bv * b[2], cv * c[2]);
        let (zq0, zq_dx, zq_dy) = plane(a[3], b[3], c[3]);

        let w0 = 1.0 - h0 - k0;
        let dw_dx = -(dh_dx + dk_dx);
        let dw_dy = -(dh_dy + dk_dy);
        let inv_dh_dx = if dh_dx.abs() > 1e-15 { 1.0 / dh_dx } else { 0.0 };
        let inv_dk_dx = if dk_dx.abs() > 1e-15 { 1.0 / dk_dx } else { 0.0 };
        let inv_dw_dx = if dw_dx.abs() > 1e-15 { 1.0 / dw_dx } else { 0.0 };
        let inv_dz_dx = if zq_dx.abs() > 1e-15 { 1.0 / zq_dx } else { 0.0 };
        let edges = [(h0, dh_dy, inv_dh_dx), (k0, dk_dy, inv_dk_dx), (w0, dw_dy, inv_dw_dx), (zq0, zq_dy, inv_dz_dx)];

        for y in y0..y1 {
            let yc = y as f64 + 0.5;
            let mut x_lo = 0.5f64;
            let mut x_hi = w_hi;
            let mut empty = false;
            for &(e0, ey, inv_ex) in &edges {
                let val = e0 + ey * yc + 1e-10;
                if inv_ex > 0.0 {
                    x_lo = x_lo.max(-val * inv_ex);
                } else if inv_ex < 0.0 {
                    x_hi = x_hi.min(-val * inv_ex);
                } else if val < 0.0 {
                    empty = true;
                    break;
                }
            }
            if empty || x_lo > x_hi {
                continue;
            }
            let x0 = (x_lo - 0.5).ceil() as usize;
            let x1 = ((x_hi - 0.5).floor() as usize + 1).min(inner_w);
            if x0 >= x1 {
                continue;
            }
            let xc = x0 as f64 + 0.5;
            let q = q0 + q_dy * yc + q_dx * xc;
            let uq = uq0 + uq_dy * yc + uq_dx * xc;
            let vq = vq0 + vq_dy * yc + vq_dx * xc;
            let (lo, hi) = &mut spans[y - buf_y0];
            *lo = (*lo).min(x0);
            *hi = (*hi).max(x1);
            let row_base = (y - buf_y0) * inner_w;
            write_globe_span(&mut band[row_base + x0..row_base + x1], q, q_dx, [uq, vq], [uq_dx, vq_dx]);
        }
    }
}

/// Keep the same sequence of f64 additions as the scalar walk. Advancing by twice
/// the slope can move a nearest sample across a texel boundary.
#[inline]
fn write_globe_span(slots: &mut [P], mut q: f64, dq: f64, mut uv: P, duv: P) {
    #[cfg(simd)]
    let slots = if slots.len() >= 2 {
        use fearless_simd::{Level, f64x2, prelude::*};
        let (pairs, tail) = slots.as_chunks_mut::<2>();
        fearless_simd::dispatch!(Level::baseline(), simd => {
            let mut pos = f64x2::simd_from(simd, uv);
            let step = f64x2::simd_from(simd, duv);
            let one = f64x2::splat(simd, 1.0);
            for [a, b] in pairs {
                let q1 = q + dq;
                let [ia, ib] = (one / f64x2::simd_from(simd, [q, q1])).to_array();
                let next = pos + step;
                *a = (pos * f64x2::splat(simd, ia)).to_array();
                *b = (next * f64x2::splat(simd, ib)).to_array();
                q = q1 + dq;
                pos = next + step;
            }
            uv = pos.to_array();
        });
        tail
    } else {
        slots
    };
    for slot in slots {
        let inv_q = 1.0 / q;
        *slot = [uv[0] * inv_q, uv[1] * inv_q];
        q += dq;
        uv[0] += duv[0];
        uv[1] += duv[1];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globe_span_preserves_scalar_steps_and_odd_tail() {
        for len in [0, 1, 2, 3, 64, 257] {
            let mut pixels = vec![[0.; 2]; len];
            let (mut q, dq) = (1.3, -0.001);
            let (mut uv, duv) = ([0.1, 0.7], [0.002, -0.0003]);
            write_globe_span(&mut pixels, q, dq, uv, duv);
            for p in pixels {
                assert_eq!(p, uv.map(|v| v * (1.0 / q)));
                q += dq;
                uv[0] += duv[0];
                uv[1] += duv[1];
            }
        }
    }

    #[test]
    fn globe_band_spans_enclose_written_pixels_including_halo_rows() {
        let verts = [[2., 10., 1., 1.], [6., 10., 1., 1.], [2., 14., 1., 1.], [6., 14., 1., 1.]];
        let mut band = [[f64::NAN; 2]; 8 * 5];
        let mut spans = [(8, 0); 5];
        rasterize_globe_band(&verts, 1, &[0], 8, 10..15, &mut band, &mut spans);
        assert_eq!(spans, [(2, 6), (2, 5), (2, 4), (2, 3), (8, 0)]);
        for (row, (lo, hi)) in band.as_chunks::<8>().0.iter().zip(spans) {
            for (x, p) in row.iter().enumerate() {
                assert_eq!(p[0].is_finite(), (lo..hi).contains(&x));
            }
        }
    }

    #[test]
    fn globe_base_run_respects_tile_and_filter_boundaries() {
        let row = |step: f64| -> [P; 4] { std::array::from_fn(|i| [0.75 + i as f64 * step / 512., 0.25]) };
        let size = (256, 256);
        let r = row(1.);
        let tile = (1, 1, 0);
        let (u, v, rho2) = globe_texture_run::<false>(&r, &r, &[], 0, tile, size, Filter::Nearest).unwrap();
        assert_eq!(rho2, 0.);
        assert_eq!(u, [0.5, 0.5 + 1. / 256., 0.5 + 2. / 256., 0.5 + 3. / 256.]);
        assert_eq!(v, [0.5; 4]);
        let wide = row(1.25);
        assert!(globe_texture_run::<false>(&wide, &wide, &[], 0, tile, size, Filter::Nearest).is_none());
        assert!(globe_texture_run::<false>(&wide, &wide, &[], 0, tile, size, Filter::Linear).is_some());
        let minified = row(1.5);
        assert!(globe_texture_run::<false>(&minified, &minified, &[], 0, tile, size, Filter::Linear).is_none());
        assert!(globe_texture_run::<false>(&r, &r, &[], 0, tile, (256, 128), Filter::Linear).is_none());
        let seam = r.map(|[x, y]| [x - 0.25 - 3. / 512., y]);
        assert!(globe_texture_run::<false>(&seam, &seam, &[], 0, (1, 0, 0), size, Filter::Linear).is_none());
        for y in [f64::NAN, 0.25 + 2. / 512.] {
            let mut below = r;
            below[3][1] = y;
            assert!(globe_texture_run::<false>(&r, &below, &[], 0, tile, size, Filter::Linear).is_none());
        }
    }

    #[test]
    fn globe_run_accepts_neighboring_world_copies_only_when_wrapping() {
        // Powers of two keep the shifted longitudes and their differences exact.
        for step in [0.5, 2.0, 4.0] {
            let d = step / 1024.0;
            let row =
                |shift: f64, y: f64| -> [P; 6] { std::array::from_fn(|i| [shift + 0.25 + i as f64 * d, 0.5 + y * d]) };
            let run = |shift| {
                let (above, pixels, below) = (row(shift, 1.0), row(shift, 2.0), row(shift, 3.0));
                let tile = (1, 0, 1);
                (
                    globe_texture_run::<true>(&pixels, &below, &above, 1, tile, (512, 512), Filter::Linear),
                    globe_texture_run::<false>(&pixels, &below, &above, 1, tile, (512, 512), Filter::Linear),
                )
            };
            let (home, plain) = run(0.0);
            assert!(home.is_some() && home == plain);
            for shift in [-1.0, 1.0] {
                assert_eq!(run(shift), (home, None));
            }
        }
    }

    #[test]
    fn globe_mip_run_matches_per_pixel_selection() {
        let img = crate::image::Image { w: 16, h: 16, data: vec![128; 16 * 16 * 4] };
        let tex = Texture::new(&img, true);
        let row: [P; 4] = std::array::from_fn(|i| [0.25 + i as f64 / 16., 0.5]);
        let shift = |d: f64| row.map(|[x, y]| [x + d / 16., y + d / 16.]);
        let (above, below) = (shift(-1.5), shift(2.));
        for mag in [Filter::Nearest, Filter::Linear] {
            let (u, v, rho2) = globe_texture_run::<false>(&row, &below, &above, 0, (0, 0, 0), tex.size(), mag).unwrap();
            let (level, filter) = tex.level_from_rho2(mag, Filter::Linear, rho2);
            for (i, &p) in row.iter().enumerate() {
                let exact = globe_pixel_rho2(1, i, 4, p, &above, &row, &below, true, 1., &tex);
                let (expected, f) = tex.level_from_rho2(mag, Filter::Linear, exact);
                assert!(std::ptr::eq(level, expected) && filter == f);
                assert_eq!([u[i], v[i]], p.map(|x| x as f32));
            }
        }
        // rho² = 8 is included. A single lane at 2 or above 8, a hole,
        // a polar sample or an antimeridian shortcut invalidates the proof.
        let run = |r: &[P; 4], a: &[P; 4], b: &[P; 4]| {
            globe_texture_run::<false>(r, b, a, 0, (0, 0, 0), tex.size(), Filter::Linear)
        };
        assert!(globe_texture_run::<false>(&row, &below, &[], 0, (0, 0, 0), tex.size(), Filter::Linear).is_none());
        for i in 0..4 {
            let mut near = above;
            near[i] = shift(-1.)[i];
            assert!(run(&row, &near, &below).is_none());
            let mut far = below;
            far[i] = shift(2.01)[i];
            assert!(run(&row, &above, &far).is_none());
            let mut hole = below;
            hole[i] = [f64::NAN; 2];
            assert!(run(&row, &above, &hole).is_none());
        }
        let pole = row.map(|[x, _]| [x, 0.]);
        assert!(run(&pole, &above, &pole.map(|[x, _]| [x, 0.125])).is_none());
        let wrap = row.map(|[x, y]| [x + 1., y]);
        assert!(run(&row, &wrap, &below).is_none());
    }

    #[test]
    fn globe_reduced_levels_use_both_neighbors_on_the_minifying_axis() {
        let img = crate::image::Image { w: 128, h: 128, data: vec![128; 128 * 128 * 4] };
        let tex = Texture::new(&img, true);
        let run = |row: &[P], above: &[P], below: &[P]| {
            globe_texture_run::<false>(row, below, above, 1, (0, 0, 0), tex.size(), Filter::Nearest)
        };
        // Diagonal differences put rho² exactly at each inclusive upper bound.
        for step in [2., 4., 8.] {
            let d = step / 128.;
            let row: [P; 6] = std::array::from_fn(|i| [0.25 + i as f64 * d; 2]);
            let flat = [row[0]; 6];
            let up = [[0.25 - d; 2]; 6];
            let down = [[0.25 + d; 2]; 6];
            for (r, a, b) in [(&row, &row, &row), (&flat, &up, &down)] {
                let (_, _, rho2) = run(r, a, b).unwrap();
                assert_eq!(rho2, 2. * step * step);
                for i in 1..=4 {
                    assert_eq!(globe_pixel_rho2(1, i, 6, r[i], a, r, b, true, 1., &tex), rho2);
                }
            }
            // A shorter side outside the run can change one end's level.
            for (i, j) in [(0, 1), (5, 4)] {
                let mut mixed = row;
                mixed[i] = [(row[i][0] + row[j][0]) * 0.5; 2];
                assert!(run(&mixed, &row, &row).is_none());
                mixed[i] = [f64::NAN; 2];
                assert!(run(&mixed, &row, &row).is_none());
            }
        }
    }

    #[test]
    fn globe_mesh_vertices_match_rotate_clip_across_bearings_margins_and_dpr() {
        for (center, zoom, bearing, width, height, pixel_ratio, margin) in [
            ([15.0, 0.0], 1.0, 0.0, 512, 512, 1.0, 0),
            ([15.0, 80.0], -0.5, 37.0, 400, 300, 2.0, 16),
            ([-179.0, -60.0], 2.0, 145.0, 256, 384, 1.5, 8),
        ] {
            let view = crate::View { center, zoom, bearing, width, height, pixel_ratio, margin, tiled: false };
            let (warp, _) = crate::reproject::Warp::new_globe(&view, 1.0);
            let mesh = warp.globe_screen_mesh().expect("z < 3 pure globe should use mesh");
            let verts = project_globe_mesh_vertices(mesh);
            let n = mesh.globe.grid_n;
            let m = warp.margin as f64;
            for j in [0usize, 1, 32, 64, 96, n + 1, n + 2] {
                let v = if j == 0 {
                    -8.0
                } else if j == n + 2 {
                    9.0
                } else {
                    (j - 1) as f64 / n as f64
                };
                for i in [0usize, 17, 64, 111, n] {
                    let u = i as f64 / n as f64;
                    let (clip, z) = warp.globe_rotate_clip([u, v], 0.0, 0.0).unwrap();
                    let ref_scr = warp.globe_clip_to_screen(clip);
                    let ref_q = mesh.globe.dist / clip[2];
                    let got = verts[j * (n + 1) + i];
                    assert!(
                        (got[0] - (ref_scr[0] - m)).abs() < 1e-9
                            && (got[1] - (ref_scr[1] - m)).abs() < 1e-9
                            && (got[2] - ref_q).abs() < 1e-11
                            && (got[3] - z * ref_q).abs() < 1e-11,
                        "mismatch at ({i},{j}) for {center:?} b={bearing} dpr={pixel_ratio} m={margin}: got={got:?} ref=({:?}, {ref_q}, {})",
                        [ref_scr[0] - m, ref_scr[1] - m],
                        z * ref_q,
                    );
                }
            }
        }
    }
}
