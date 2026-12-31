//! Texture sampling shared by the globe mesh and direct reprojection.
use super::*;

// Return a representative rho² only when all four samples agree on the
// level and filter. Try the base level before consulting the row above.
// `WRAP` also accepts longitudes in neighboring world copies.
#[inline(always)]
pub(super) fn globe_texture_run<const WRAP: bool>(
    pixels: &[P],
    below: &[P],
    above: &[P],
    col: usize,
    tile: (u8, u32, u32),
    size: (usize, usize),
    mag: Filter,
) -> Option<([f32; 4], [f32; 4], f64)> {
    if size.0 != size.1 {
        return None;
    }
    let row: &[P; 4] = pixels[col..col + 4].try_into().unwrap();
    let below: &[P; 4] = below[col..col + 4].try_into().unwrap();
    let scale = (1u32 << tile.0) as f64;
    let s = scale * size.0 as f64;
    let ss = s * s;
    let bound = |limit| globe_bounded_uv::<WRAP>(row, below, (scale, tile.1, tile.2), ss, limit);
    if let Some((u, v)) = bound(if mag == Filter::Linear { 2. } else { 1. }) {
        return Some((u, v, 0.));
    }
    // The first pixel suggests a mip. Check the upper bound for all
    // four pixels, then prove the strict lower bound on either axis.
    let above = above.get(col..col + 4)?;
    let first = diff_norm2(row[0], below[0]).max(diff_norm2(row[0], row[1])) * ss;
    let limit = if first <= 8. {
        8.
    } else if first <= 32. {
        32.
    } else {
        128.
    };
    let (u, v) = bound(limit)?;
    let lower = limit * 0.25;
    if row.iter().any(|p| p[1] <= 1e-9 || p[1] >= 1. - 1e-8) {
        return None;
    }
    // On each axis the sampler uses the shorter of the two wrapped
    // distances. Four pixels share five horizontal differences.
    let far = |a, b| diff_norm2(a, b) * ss > lower;
    if !(0..4).all(|i| far(row[i], below[i]) && far(above[i], row[i])) {
        let span = pixels.get(col.checked_sub(1)?..col + 5)?;
        if !span.windows(2).all(|pair| far(pair[0], pair[1])) {
            return None;
        }
    }
    Some((u, v, limit))
}

// The square-tile sampler takes the smaller derivative on each axis.
// Each horizontal pair and the neighbor below give upper bounds, since
// wrapping a longitude can only shorten the distance.
#[inline(always)]
fn globe_bounded_uv<const WRAP: bool>(
    row: &[P; 4],
    below: &[P; 4],
    (scale, tx, ty): (f64, u32, u32),
    ss: f64,
    limit: f64,
) -> Option<([f32; 4], [f32; 4])> {
    let close = |a: P, b: P| {
        let dx = a[0] - b[0];
        let dy = a[1] - b[1];
        (dx * dx + dy * dy) * ss <= limit
    };
    if !close(row[0], row[1]) || !close(row[2], row[3]) {
        return None;
    }
    let mut u = [0.; 4];
    let mut v = [0.; 4];
    for i in 0..4 {
        let [x, y] = row[i];
        let a = if WRAP { wrap_unit(x) } else { x } * scale - tx as f64;
        let b = y * scale - ty as f64;
        if !(0.0..1.0).contains(&a) || !(0.0..1.0).contains(&b) || y > 1.0 - 1e-12 || !close(row[i], below[i]) {
            return None;
        }
        u[i] = a as f32;
        v[i] = b as f32;
    }
    Some((u, v))
}

#[inline(always)]
fn diff_norm2(a: [f64; 2], b: [f64; 2]) -> f64 {
    let [dx, dy] = world_diff(a, b);
    dx * dx + dy * dy
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn globe_pixel_rho2(
    row: usize,
    col: usize,
    inner_w: usize,
    p: [f64; 2],
    prev: &[[f64; 2]],
    curr: &[[f64; 2]],
    next: &[[f64; 2]],
    has_next: bool,
    scale: f64,
    tex: &Texture,
) -> f64 {
    if p[1] <= 1e-9 || p[1] >= 1.0 - 1e-8 {
        return 0.0;
    }
    let (tw, th) = tex.size();
    if tw == th {
        let has_left = col > 0 && curr[col - 1][0].is_finite();
        let has_right = col + 1 < inner_w && curr[col + 1][0].is_finite();
        let has_up = row > 0 && prev[col][0].is_finite();
        let has_down = has_next && next[col][0].is_finite();
        let dx2 = match (has_left, has_right) {
            (true, true) => diff_norm2(curr[col - 1], p).min(diff_norm2(p, curr[col + 1])),
            (false, true) => diff_norm2(p, curr[col + 1]),
            (true, false) => diff_norm2(curr[col - 1], p),
            (false, false) => 0.0,
        };
        let dy2 = match (has_up, has_down) {
            (true, true) => diff_norm2(prev[col], p).min(diff_norm2(p, next[col])),
            (false, true) => diff_norm2(p, next[col]),
            (true, false) => diff_norm2(prev[col], p),
            (false, false) => 0.0,
        };
        let s = scale * tw as f64;
        dx2.max(dy2) * (s * s)
    } else {
        let (dm_dx, dm_dy) = finite_diff_xy(row, col, inner_w, p, prev, curr, next, has_next);
        let (sx, sy) = (scale * tw as f64, scale * th as f64);
        let (dx_x, dx_y) = (dm_dx[0] * sx, dm_dx[1] * sy);
        let (dy_x, dy_y) = (dm_dy[0] * sx, dm_dy[1] * sy);
        (dx_x * dx_x + dx_y * dx_y).max(dy_x * dy_x + dy_y * dy_y)
    }
}
