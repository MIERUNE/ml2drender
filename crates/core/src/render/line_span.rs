//! Portable SIMD for solid line spans. Interpolation and blending follow the scalar
//! rasterizer's operation order.

use super::super::simd::{blend, clamp01, line_alpha};
use super::{LineParams, Plane, raster};
use fearless_simd::prelude::*;
use fearless_simd::{Level, dispatch, f32x4, f64x2, mask32x4, u32x4};

// A run can end within the last four-pixel group. Mask those lanes, and
// preserve their original pixels when writing back.
#[expect(clippy::too_many_arguments)]
pub(super) fn run(
    t: &mut raster::Target,
    start: usize,
    len: usize,
    x0: usize,
    row: [f64; 2],
    gx: [f64; 2],
    p0x: f64,
    lp: &LineParams,
) {
    dispatch!(Level::baseline(), simd => run_span(simd, t, start, len, x0, row, gx, p0x, lp));
}

#[expect(clippy::too_many_arguments)]
#[inline(always)]
fn run_span<S: Simd>(
    simd: S,
    t: &mut raster::Target,
    start: usize,
    len: usize,
    x0: usize,
    row: [f64; 2],
    gx: [f64; 2],
    p0x: f64,
    lp: &LineParams,
) {
    let row = row.map(|v| f64x2::splat(simd, v));
    let gx = gx.map(|v| f64x2::splat(simd, v));
    let half = f64x2::splat(simd, 0.5);
    let p0 = f64x2::splat(simd, p0x);
    let color = lp.c.map(|v| f32x4::splat(simd, v));
    let pixel = lp.pixel;
    let outset = f32x4::splat(simd, lp.outset);
    let inset = f32x4::splat(simd, lp.inset - lp.blur2);
    let blur = f32x4::splat(simd, lp.blur2);
    let one = f32x4::splat(simd, 1.0);
    let lanes = u32x4::from_slice(simd, &[0, 1, 2, 3]);
    let layer = u32x4::splat(simd, u32::from(t.layer));

    for offset in (0..len).step_by(4) {
        let i = start + offset;
        let keep = visible_lanes(simd, t, i, len - offset, lanes, layer);
        if !keep.any_true() {
            continue;
        }
        let x = (x0 + offset) as f64;
        let dx_lo = (f64x2::from_slice(simd, &[x, x + 1.0]) + half) - p0;
        let dx_hi = (f64x2::from_slice(simd, &[x + 2.0, x + 3.0]) + half) - p0;
        let v = [0, 1].map(|m| (row[m] + gx[m] * dx_lo).narrow(row[m] + gx[m] * dx_hi));
        let alpha = clamp01(simd, line_alpha(v, outset, inset, blur));
        let dest: &mut [[u8; 4]; 4] = (&mut t.px[i..i + 4]).try_into().unwrap();
        if let Some(pixel) = pixel
            && keep.all_true()
            && alpha.simd_eq(one).all_true()
        {
            dest.fill(pixel);
        } else {
            blend(simd, dest, color.map(|c| c * alpha), keep);
        }
    }
}

/// `run` with the varyings of `l` left of `cut` and of `r` from it on.
#[expect(clippy::too_many_arguments)]
pub(super) fn run2(
    t: &mut raster::Target,
    start: usize,
    len: usize,
    x0: usize,
    cut: usize,
    l: Plane,
    r: Plane,
    lp: &LineParams,
) {
    dispatch!(Level::baseline(), simd => run_span2(simd, t, start, len, x0, cut, l, r, lp));
}

#[expect(clippy::too_many_arguments)]
#[inline(always)]
fn run_span2<S: Simd>(
    simd: S,
    t: &mut raster::Target,
    start: usize,
    len: usize,
    x0: usize,
    cut: usize,
    l: Plane,
    r: Plane,
    lp: &LineParams,
) {
    let half = f64x2::splat(simd, 0.5);
    let planes = [l, r].map(|p| {
        (p.row.map(|v| f64x2::splat(simd, v)), p.gx.map(|v| f64x2::splat(simd, v)), f64x2::splat(simd, p.p0x))
    });
    let color = lp.c.map(|v| f32x4::splat(simd, v));
    let pixel = lp.pixel;
    let outset = f32x4::splat(simd, lp.outset);
    let inset = f32x4::splat(simd, lp.inset - lp.blur2);
    let blur = f32x4::splat(simd, lp.blur2);
    let one = f32x4::splat(simd, 1.0);
    let lanes = u32x4::from_slice(simd, &[0, 1, 2, 3]);
    let layer = u32x4::splat(simd, u32::from(t.layer));
    let eval = |k: usize, x: f64| {
        let (row, gx, p0) = planes[k];
        let dx_lo = (f64x2::from_slice(simd, &[x, x + 1.0]) + half) - p0;
        let dx_hi = (f64x2::from_slice(simd, &[x + 2.0, x + 3.0]) + half) - p0;
        [0, 1].map(|m| (row[m] + gx[m] * dx_lo).narrow(row[m] + gx[m] * dx_hi))
    };

    for offset in (0..len).step_by(4) {
        let i = start + offset;
        let keep = visible_lanes(simd, t, i, len - offset, lanes, layer);
        if !keep.any_true() {
            continue;
        }
        let xi = x0 + offset;
        let x = xi as f64;
        let v = if xi + 4 <= cut {
            eval(0, x)
        } else if xi >= cut {
            eval(1, x)
        } else {
            let left = lanes.simd_lt(u32x4::splat(simd, (cut - xi) as u32));
            let (a, b) = (eval(0, x), eval(1, x));
            [left.select(a[0], b[0]), left.select(a[1], b[1])]
        };
        let alpha = clamp01(simd, line_alpha(v, outset, inset, blur));
        let dest: &mut [[u8; 4]; 4] = (&mut t.px[i..i + 4]).try_into().unwrap();
        if let Some(pixel) = pixel
            && keep.all_true()
            && alpha.simd_eq(one).all_true()
        {
            dest.fill(pixel);
        } else {
            blend(simd, dest, color.map(|c| c * alpha), keep);
        }
    }
}

#[inline(always)]
fn visible_lanes<S: Simd>(
    simd: S,
    target: &raster::Target,
    index: usize,
    remaining: usize,
    lanes: u32x4<S>,
    layer: u32x4<S>,
) -> mask32x4<S> {
    let mut keep = lanes.simd_lt(u32x4::splat(simd, remaining.min(4) as u32));
    if target.cull {
        let occ: [u8; 4] = target.occ[index..index + 4].try_into().unwrap();
        keep &= u32x4::from_slice(simd, &occ.map(u32::from)).simd_le(layer);
    }
    keep
}
