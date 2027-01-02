//! Ambient occlusion of the ground around buildings.
use super::*;

/// AO emitter strength map over `ao_win`: either empty, a 1-byte sorted palette (`1..=K`,
/// `K <= 255`) preserving order for exact `max`, or raw `f32` fallback for `> 255` strengths.
pub(super) enum AoEmitter {
    Empty,
    Indexed { buf: Vec<u8>, palette: Vec<f32>, weak_rows: Vec<(usize, usize)> },
    F32(Vec<f32>),
}

impl AoEmitter {
    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    pub(super) fn code_for(
        &mut self,
        strength: f32,
        bbox: [f64; 4],
        (origin_x, origin_y): (f64, f64),
        ao_win: RoofWindow,
    ) -> u8 {
        if strength <= 0.0 {
            return 0;
        }
        if let Self::Indexed { palette, weak_rows, .. } = self {
            let code = (palette.partition_point(|&v| v < strength) + 1) as u8;
            if code < palette.len() as u8
                && !weak_rows.is_empty()
                && ao_win.x0 < ao_win.x1
                && ao_win.y0 < ao_win.y1
                && bbox.iter().all(|v| v.is_finite())
            {
                let bx0 = ((bbox[0] - origin_x).floor() - 1.0).clamp(ao_win.x0 as f64, ao_win.x1 as f64) as usize;
                let bx1 = ((bbox[2] - origin_x).ceil() + 1.0).clamp(ao_win.x0 as f64, ao_win.x1 as f64) as usize;
                let by0 = ((bbox[1] - origin_y).floor() - 1.0).clamp(ao_win.y0 as f64, ao_win.y1 as f64) as usize;
                let by1 = ((bbox[3] - origin_y).ceil() + 1.0).clamp(ao_win.y0 as f64, ao_win.y1 as f64) as usize;
                if bx0 < bx1 && by0 < by1 {
                    let lx0 = bx0 - ao_win.x0;
                    let lx1 = bx1 - ao_win.x0;
                    for (lo, hi) in &mut weak_rows[by0 - ao_win.y0..by1 - ao_win.y0] {
                        if lx0 < *lo {
                            *lo = lx0;
                        }
                        if lx1 > *hi {
                            *hi = lx1;
                        }
                    }
                }
            }
            code
        } else {
            0
        }
    }

    #[cold]
    #[inline(never)]
    fn write_f32_run(buf: &mut [f32], start: usize, len: usize, strength: f32) {
        for e in &mut buf[start..start + len] {
            if strength > *e {
                *e = strength;
            }
        }
    }

    #[cfg(simd)]
    #[inline]
    pub(super) fn write_run_simd<S: fearless_simd::Simd>(
        &mut self,
        simd: S,
        start: usize,
        len: usize,
        strength: f32,
        code: u8,
    ) {
        use fearless_simd::{prelude::*, u8x16};
        match self {
            Self::Empty => {}
            Self::Indexed { buf, .. } => {
                let slice = &mut buf[start..start + len];
                let (groups, tail) = slice.as_chunks_mut::<16>();
                if !groups.is_empty() {
                    let v = u8x16::splat(simd, code);
                    for g in groups {
                        *g = v.max(u8x16::from_slice(simd, g)).to_array();
                    }
                }
                for b in tail {
                    if code > *b {
                        *b = code;
                    }
                }
            }
            Self::F32(buf) => Self::write_f32_run(buf, start, len, strength),
        }
    }

    #[cfg(not(simd))]
    #[inline(always)]
    pub(super) fn write_run_scalar(&mut self, start: usize, len: usize, strength: f32, code: u8) {
        match self {
            Self::Empty => {}
            Self::Indexed { buf, .. } => {
                for b in &mut buf[start..start + len] {
                    if code > *b {
                        *b = code;
                    }
                }
            }
            Self::F32(buf) => Self::write_f32_run(buf, start, len, strength),
        }
    }
}

// A vertical distance above the radius cannot contribute. One byte per
// pixel suffices for the entire short-radius path, including the reverse scan.
fn distances_above_u8(emitters: &[u8], w: usize, limit: u8, target: u8, uniform: bool) -> Vec<u8> {
    let mut distance = vec![0u8; emitters.len()];
    let mut prev = vec![limit; w];
    #[cfg(simd)]
    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
        use fearless_simd::{prelude::*, u8x16};
        let zero = u8x16::splat(simd, 0);
        let one = u8x16::splat(simd, 1);
        let lim = u8x16::splat(simd, limit);
        let tgt = u8x16::splat(simd, target);
        for (row, src) in distance.chunks_exact_mut(w).zip(emitters.chunks_exact(w)) {
            let (dst_c, dst_t) = row.as_chunks_mut::<16>();
            let (prev_c, prev_t) = prev.as_chunks_mut::<16>();
            let (src_c, src_t) = src.as_chunks::<16>();
            if uniform {
                for ((d, p), s) in dst_c.iter_mut().zip(prev_c).zip(src_c) {
                    let sv = u8x16::from_slice(simd, s);
                    let pv = u8x16::from_slice(simd, p);
                    let next = pv.saturating_add(one).min(lim);
                    let out = sv.simd_eq(zero).select(next, zero).to_array();
                    *p = out;
                    *d = out;
                }
                for ((dst, d), &s) in dst_t.iter_mut().zip(prev_t).zip(src_t) {
                    *d = if s != 0 { 0 } else { (*d + 1).min(limit) };
                    *dst = *d;
                }
            } else {
                for ((d, p), s) in dst_c.iter_mut().zip(prev_c).zip(src_c) {
                    let sv = u8x16::from_slice(simd, s);
                    let pv = u8x16::from_slice(simd, p);
                    let next = pv.saturating_add(one).min(lim);
                    let out = sv.simd_eq(tgt).select(zero, next).to_array();
                    *p = out;
                    *d = out;
                }
                for ((dst, d), &s) in dst_t.iter_mut().zip(prev_t).zip(src_t) {
                    *d = if s == target { 0 } else { (*d + 1).min(limit) };
                    *dst = *d;
                }
            }
        }
    });
    #[cfg(not(simd))]
    for (row, src) in distance.chunks_exact_mut(w).zip(emitters.chunks_exact(w)) {
        for ((dst, d), &s) in row.iter_mut().zip(&mut prev).zip(src) {
            *d = if (uniform && s != 0) || s == target { 0 } else { (*d + 1).min(limit) };
            *dst = *d;
        }
    }
    distance
}

fn short_ao(distance: &[u8], w: usize, radius: f32, strength: f32, out: &mut [f32], window: RoofWindow) {
    debug_assert!(radius > 1.0 && radius <= 24.0);
    let limit = radius.ceil() as u16;
    let r = limit as usize - 1;
    let inv = 1.0 / radius;
    let far = limit * limit;
    let light: Vec<_> = (0..=far)
        .map(|d2| {
            let d2 = f32::from(d2);
            if d2 >= radius * radius {
                return 1.0;
            }
            let a = (1.0 - d2.sqrt() * inv).clamp(0.0, 1.0);
            1.0 - strength * a * a.sqrt()
        })
        .collect();
    // The center candidate is at most limit². For limit <= 15 this
    // fits in a byte, so saturating any larger sum cannot change the minimum.
    #[cfg(simd)]
    if limit <= 15 && window.width() >= 16 {
        return ao_rows_u8_simd(distance, w, r, &light, out, window);
    }
    ao_rows(distance, w, r, &light, out, window, nearest8);
}

#[cfg(simd)]
fn ao_rows_u8_simd(distance: &[u8], w: usize, r: usize, light: &[f32], out: &mut [f32], window: RoofWindow) {
    use crate::render::v128::{u8x16 as v_u8x16, u8x16_swizzle, v128_load, v128_store};
    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
        use fearless_simd::{prelude::*, u8x16};
        let limit = (r + 1) as u8;
        let limit_sq = limit * limit;
        let mut prev = vec![limit; w];
        let mut squared = vec![limit_sq; w + 2 * r];
        let one = u8x16::splat(simd, 1);
        let zero = u8x16::splat(simd, 0);
        let far_v = u8x16::splat(simd, limit_sq);
        let sq_lut = v_u8x16(0, 1, 4, 9, 16, 25, 36, 49, 64, 81, 100, 121, 144, 169, 196, 225);
        let light0 = [light[0]; 16];
        let ones16 = [1.0f32; 16];
        let dx2_lut: [u8x16<_>; 16] = std::array::from_fn(|dx| u8x16::splat(simd, (dx * dx) as u8));

        for (y, row) in distance.chunks_exact(w).enumerate().skip(window.y0).rev() {
            let (prev_c, prev_t) = prev.as_chunks_mut::<16>();
            let (row_c, row_t) = row.as_chunks::<16>();
            let (sq_c, sq_t) = squared[r..r + w].as_chunks_mut::<16>();
            for ((p, above), sq) in prev_c.iter_mut().zip(row_c).zip(sq_c) {
                let d = u8x16::from_slice(simd, above).min(u8x16::from_slice(simd, p).saturating_add(one));
                let d_arr = d.to_array();
                *p = d_arr;
                // SAFETY: `d_arr` and `sq` are `[u8; 16]` (16 bytes).
                unsafe {
                    let dv = v128_load(d_arr.as_ptr() as *const _);
                    v128_store(sq.as_mut_ptr() as *mut _, u8x16_swizzle(sq_lut, dv));
                }
            }
            for ((d, &above), v) in prev_t.iter_mut().zip(row_t).zip(sq_t) {
                *d = above.min(*d + 1);
                *v = *d * *d;
            }
            if y >= window.y1 {
                continue;
            }
            let offset = (y - window.y0) * window.width();
            let dst = &mut out[offset..offset + window.width()];
            let sq_win = &squared[window.x0..window.x1 + 2 * r];
            let scan = |x: usize| -> [f32; 16] {
                let load = |j: usize| u8x16::from_slice(simd, &sq_win[j..j + 16]);
                let mut best = load(x);
                if best.simd_eq(zero).all_true() {
                    return light0;
                }
                // `r <= 14 < 16`, so `[x - r .. x - r + 16]`, `[x .. x + 16]`, and `[x + r .. x + r + 16]`
                // cover the full `[x - r .. x + 16 + r)` neighborhood. If its minimum equals `limit_sq`,
                // no wall lies within radius `r` horizontally or vertically.
                if best.min(load(x - r)).min(load(x + r)).simd_eq(far_v).all_true() {
                    return ones16;
                }
                for dx in 1..=r {
                    let dx2 = dx2_lut[dx];
                    if best.simd_le(dx2).all_true() {
                        break;
                    }
                    let dy2 = load(x - dx).min(load(x + dx));
                    best = best.min(dy2.saturating_add(dx2));
                }
                if best.simd_eq(far_v).all_true() {
                    return ones16;
                }
                best.to_array().map(|d2| light[d2 as usize])
            };
            let (groups, tail) = dst.as_chunks_mut::<16>();
            for (i, group) in groups.iter_mut().enumerate() {
                *group = scan(i * 16 + r);
            }
            let mut done = groups.len() * 16;
            if done != 0 && tail.len() >= 4 {
                let last = dst.len() - 16;
                dst[last..].copy_from_slice(&scan(last + r));
                done = dst.len();
            }
            for (i, v) in dst.iter_mut().enumerate().skip(done) {
                let mut best = u16::from(sq_win[i + r]);
                for dx in 1..=r {
                    if best <= (dx * dx) as u16 {
                        break;
                    }
                    let dy2 = u16::from(sq_win[i + r - dx]).min(u16::from(sq_win[i + r + dx]));
                    best = best.min(dy2 + (dx * dx) as u16);
                }
                *v = light[best as usize];
            }
        }
    });
}

fn ao_rows<D>(
    distance: &[u8],
    w: usize,
    r: usize,
    light: &[f32],
    out: &mut [f32],
    window: RoofWindow,
    scan: impl Fn(&[D], usize, &[f32], &mut [f32]) -> usize,
) where
    D: Copy + From<u8> + Into<u16> + std::ops::Mul<Output = D>,
{
    let square = |d| D::from(d) * D::from(d);
    let limit = (r + 1) as u8;
    let mut prev = vec![limit; w];
    let mut squared = vec![square(limit); w + 2 * r];
    // Rows below the window still contribute vertical distances.
    for (y, row) in distance.chunks_exact(w).enumerate().skip(window.y0).rev() {
        for ((d, &above), v) in prev.iter_mut().zip(row).zip(&mut squared[r..r + w]) {
            *d = above.min(*d + 1);
            *v = square(*d);
        }
        if y >= window.y1 {
            continue;
        }
        let offset = (y - window.y0) * window.width();
        let dst = &mut out[offset..offset + window.width()];
        let squared = &squared[window.x0..window.x1 + 2 * r];
        let done = scan(squared, r, light, dst);
        for (i, v) in dst.iter_mut().enumerate().skip(done) {
            let mut best: u16 = squared[i + r].into();
            for dx in 1..=r {
                if best <= (dx * dx) as u16 {
                    break;
                }
                let dy2 = squared[i + r - dx].into().min(squared[i + r + dx].into());
                best = best.min(dy2 + (dx * dx) as u16);
            }
            *v = light[best as usize];
        }
    }
}

// Return the number of pixels written. Each lane starts with the
// nearest wall in its own column, then checks columns on either side.
#[cfg(simd)]
macro_rules! nearest_columns {
    ($name:ident, $word:ty, $vector:ident, $lanes:literal) => {
        #[inline]
        fn $name(squared: &[$word], r: usize, light: &[f32], dst: &mut [f32]) -> usize {
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                use fearless_simd::{prelude::*, $vector};
                let scan = |x: usize| {
                    let load = |j: usize| $vector::from_slice(simd, &squared[j..j + $lanes]);
                    let mut best = load(x);
                    for dx in 1..=r {
                        let dx2 = $vector::splat(simd, (dx * dx) as $word);
                        if best.simd_le(dx2).all_true() { break; }
                        let dy2 = load(x - dx).min(load(x + dx));
                        best = best.min(dy2.saturating_add(dx2));
                    }
                    best.to_array().map(|d2| light[d2 as usize])
                };
                let (groups, tail) = dst.as_chunks_mut::<$lanes>();
                for (i, group) in groups.iter_mut().enumerate() {
                    *group = scan(i * $lanes + r);
                }
                let done = groups.len() * $lanes;
                // Only squared is read, so overlapping the last complete
                // vector rewrites identical values without reading past the row.
                // One to three leftover pixels are cheaper to finish directly.
                if done != 0 && tail.len() >= 4 {
                    let last = dst.len() - $lanes;
                    dst[last..].copy_from_slice(&scan(last + r));
                    dst.len()
                } else {
                    done
                }
            })
        }
    };
}

#[cfg(simd)]
nearest_columns!(nearest8, u16, u16x8, 8);

#[cfg(not(simd))]
fn nearest8(_: &[u16], _: usize, _: &[f32], _: &mut [f32]) -> usize {
    0
}

#[cfg(simd)]
#[inline(always)]
fn skip_handled_u8(row: &[u8], handled: u8) -> usize {
    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
        use fearless_simd::{prelude::*, u8x16};
        let zero = u8x16::splat(simd, 0);
        let done = u8x16::splat(simd, handled);
        let mut n = 0;
        for group in row.as_chunks::<16>().0 {
            let s = u8x16::from_slice(simd, group);
            if !(s.simd_eq(zero) | s.simd_eq(done)).all_true() {
                break;
            }
            n += 16;
        }
        n
    })
}

pub(super) fn compute_ground_ao_emitter(
    emitter: AoEmitter,
    w: usize,
    h: usize,
    radius: f32,
    window: RoofWindow,
    strengths: AoStrengths,
) -> Vec<f32> {
    match emitter {
        AoEmitter::Empty => vec![1.0; window.width() * (window.y1 - window.y0)],
        AoEmitter::F32(emitters) => compute_ground_ao_window(emitters, w, h, radius, window, strengths),
        AoEmitter::Indexed { buf, palette, weak_rows } => {
            compute_ground_ao_indexed(buf, &palette, &weak_rows, w, h, radius, window, strengths)
        }
    }
}

struct AoKernel {
    inv: f32,
    r2: f32,
    r: usize,
    side: usize,
    kernel: Vec<(f32, f32)>,
    max_dx_for_dy: Vec<Option<usize>>,
}

impl AoKernel {
    pub(super) fn new(radius: f32, w: usize, h: usize) -> Self {
        let inv = 1.0 / radius;
        let r2 = radius * radius;
        let r = (radius.ceil() as usize).saturating_sub(1).min(w.max(h));
        let falloff = |dx: usize, dy: usize| {
            let d2 = (dx as f32) * (dx as f32) + (dy as f32) * (dy as f32);
            let a = if d2 < r2 { (1.0 - d2.sqrt() * inv).clamp(0.0, 1.0) } else { 0.0 };
            // Keep both factors so strength * a * sqrt(a) rounds as before.
            (a, a.sqrt())
        };
        let side = (r + 1).min(MAX_PAD_PX + 1);
        let mut kernel = Vec::with_capacity(side * side);
        for dy in 0..side {
            kernel.extend((0..side).map(|dx| falloff(dx, dy)));
        }
        let mut max_dx_for_dy = Vec::with_capacity(r + 1);
        for dy in 0..=r {
            let dy2 = (dy as f32) * (dy as f32);
            if dy2 >= r2 {
                max_dx_for_dy.push(None);
            } else {
                let mut mdx = ((r2 - dy2).sqrt().ceil() as usize).saturating_sub(1).min(w);
                while mdx > 0 && (mdx as f32) * (mdx as f32) + dy2 >= r2 {
                    mdx -= 1;
                }
                max_dx_for_dy.push(Some(mdx));
            }
        }
        Self { inv, r2, r, side, kernel, max_dx_for_dy }
    }

    #[inline]
    fn splat_run(&self, y: usize, start: usize, end: usize, s: f32, window: RoofWindow, out: &mut [f32]) {
        let win_w = window.width();
        let ny_lo = y.saturating_sub(self.r).max(window.y0);
        let ny_hi = y.saturating_add(self.r).min(window.y1 - 1);
        for ny in ny_lo..=ny_hi {
            let dy = y.abs_diff(ny);
            let Some(max_dx) = self.max_dx_for_dy[dy] else {
                continue;
            };
            let light = |dx: usize| {
                let (a, root) = if dx < self.side && dy < self.side {
                    self.kernel[dy * self.side + dx]
                } else {
                    let d2 = (dx as f32) * (dx as f32) + (dy as f32) * (dy as f32);
                    let a = if d2 < self.r2 { (1.0 - d2.sqrt() * self.inv).clamp(0.0, 1.0) } else { 0.0 };
                    (a, a.sqrt())
                };
                1.0 - s * a * root
            };
            let dst = &mut out[(ny - window.y0) * win_w..(ny - window.y0 + 1) * win_w];
            let center = light(0);
            let mid_lo = start.max(window.x0);
            let mid_hi = end.min(window.x1);
            if mid_lo < mid_hi {
                for v in &mut dst[mid_lo - window.x0..mid_hi - window.x0] {
                    *v = v.min(center);
                }
            }
            if max_dx > 0 {
                let left_lo = start.saturating_sub(max_dx).max(window.x0);
                let left_hi = start.min(window.x1);
                for nx in left_lo..left_hi {
                    let v = &mut dst[nx - window.x0];
                    *v = v.min(light(start - nx));
                }
                let right_lo = end.max(window.x0);
                let right_hi = end.saturating_add(max_dx).min(window.x1);
                for nx in right_lo..right_hi {
                    let v = &mut dst[nx - window.x0];
                    *v = v.min(light(nx - end + 1));
                }
            }
        }
    }
}

#[expect(clippy::too_many_arguments)]
pub(super) fn compute_ground_ao_indexed(
    emitters: Vec<u8>,
    palette: &[f32],
    weak_rows: &[(usize, usize)],
    w: usize,
    h: usize,
    radius: f32,
    window: RoofWindow,
    strengths: AoStrengths,
) -> Vec<f32> {
    let win_w = window.width();
    let len = win_w * (window.y1 - window.y0);
    let Some(&first_code) = emitters.iter().find(|&&c| c != 0) else {
        return vec![1.0; len];
    };
    let first = palette[first_code as usize - 1];
    let uniform = !strengths.mixed
        || palette.iter().all(|&s| (s - first).abs() <= 1e-4)
        || emitters.iter().all(|&c| c == 0 || (palette[c as usize - 1] - first).abs() <= 1e-4);
    if uniform && radius > 24.0 {
        let f32_buf: Vec<f32> = emitters.into_iter().map(|c| if c != 0 { first } else { 0.0 }).collect();
        return uniform_ao(f32_buf, w, radius, first, window);
    }
    let mut out = Vec::new();
    let mut handled_code = 0u8;
    if radius <= 24.0 && radius > 1.0 {
        let strong_code =
            if uniform || first == strengths.peak { first_code } else { emitters.iter().copied().max().unwrap_or(0) };
        let strong = palette[strong_code as usize - 1];
        let mut count = 0usize;
        let dense = emitters.chunks(2048).any(|chunk| {
            count += if uniform {
                chunk.iter().filter(|&&c| c != 0).count()
            } else {
                chunk.iter().filter(|&&c| c == strong_code).count()
            };
            count > emitters.len() / 16
        });
        if dense {
            let distance = distances_above_u8(&emitters, w, radius.ceil() as u8, strong_code, uniform);
            out = vec![0.0; len];
            short_ao(&distance, w, radius, strong, &mut out, window);
            if uniform {
                return out;
            }
            handled_code = strong_code;
        }
    }
    if out.is_empty() {
        out = vec![1.0; len];
    }
    let ak = AoKernel::new(radius, w, h);
    let y_lo = window.y0.saturating_sub(ak.r);
    let y_hi = window.y1.saturating_add(ak.r).min(h);
    let x_lo = window.x0.saturating_sub(ak.r);
    let x_hi = window.x1.saturating_add(ak.r).min(w);
    let use_weak_bounds = handled_code == palette.len() as u8 && weak_rows.len() == h;
    for y in y_lo..y_hi {
        let (rx_lo, rx_hi) = if use_weak_bounds {
            let (wx0, wx1) = weak_rows[y];
            if wx0 >= wx1 {
                continue;
            }
            (x_lo.max(wx0), x_hi.min(wx1))
        } else {
            (x_lo, x_hi)
        };
        if rx_lo >= rx_hi {
            continue;
        }
        let row = &emitters[y * w..(y + 1) * w];
        let mut x = rx_lo;
        while x < rx_hi {
            let code = row[x];
            if code == 0 || code == handled_code {
                x += 1;
                #[cfg(simd)]
                if x + 16 <= rx_hi {
                    x += skip_handled_u8(&row[x..rx_hi], handled_code);
                }
                continue;
            }
            let start = x;
            x += 1;
            while x < rx_hi && row[x] == code {
                x += 1;
            }
            let s = if uniform { first } else { palette[code as usize - 1] };
            ak.splat_run(y, start, x, s, window, &mut out);
        }
    }
    out
}

// Bounds on positive emitter strengths across shapes. Rasterization only
// selects a maximum, so each nonzero pixel inherits one of these strengths.
// The bounds may include offscreen or occluded walls.
#[derive(Default)]
pub(super) struct AoStrengths {
    pub(super) peak: f32,
    pub(super) mixed: bool,
}

impl AoStrengths {
    pub(super) fn include(&mut self, s: f32) {
        if s > 0. {
            self.mixed |= self.peak > 0. && self.peak != s;
            self.peak = self.peak.max(s);
        }
    }
}

#[cfg(test)]
pub(super) fn compute_ground_ao(
    emitters: Vec<f32>,
    w: usize,
    h: usize,
    radius: f32,
    strengths: AoStrengths,
) -> Vec<f32> {
    compute_ground_ao_window(emitters, w, h, radius, RoofWindow { x0: 0, y0: 0, x1: w, y1: h }, strengths)
}

/// Equal-strength emitters on a scanline form a segment. The nearest point
/// on it determines the strongest occlusion: directly above or below the
/// segment, or at one of its endpoints. Overlapping segments take the minimum
/// remaining light, including where walls have different strengths.
#[cold]
#[inline(never)]
pub(super) fn compute_ground_ao_window(
    mut emitters: Vec<f32>,
    w: usize,
    h: usize,
    radius: f32,
    window: RoofWindow,
    strengths: AoStrengths,
) -> Vec<f32> {
    let win_w = window.width();
    let len = win_w * (window.y1 - window.y0);
    let Some(&first) = emitters.iter().find(|&&s| s > 0.0) else {
        emitters.truncate(len);
        emitters.fill(1.0);
        return emitters;
    };
    let uniform = !strengths.mixed || emitters.iter().all(|&s| s <= 0.0 || (s - first).abs() <= 1e-4);
    if uniform && radius > 24.0 {
        return uniform_ao(emitters, w, radius, first, window);
    }
    if uniform && radius > 1.0 {
        let limit = radius.ceil() as u8;
        let mut distance = vec![0u8; emitters.len()];
        let mut prev = vec![limit; w];
        for (row, src) in distance.chunks_exact_mut(w).zip(emitters.chunks_exact(w)) {
            for ((dst, d), &s) in row.iter_mut().zip(&mut prev).zip(src) {
                *d = if s > 0.0 { 0 } else { (*d + 1).min(limit) };
                *dst = *d;
            }
        }
        emitters.truncate(len);
        short_ao(&distance, w, radius, first, &mut emitters, window);
        return emitters;
    }
    let mut out = vec![1.0; len];
    let ak = AoKernel::new(radius, w, h);
    let y_lo = window.y0.saturating_sub(ak.r);
    let y_hi = window.y1.saturating_add(ak.r).min(h);
    let x_lo = window.x0.saturating_sub(ak.r);
    let x_hi = window.x1.saturating_add(ak.r).min(w);
    for y in y_lo..y_hi {
        let row = &emitters[y * w..(y + 1) * w];
        let mut x = x_lo;
        while x < x_hi {
            let strength = row[x];
            if strength <= 0.0 {
                x += 1;
                continue;
            }
            let start = x;
            x += 1;
            while x < x_hi && row[x] == strength {
                x += 1;
            }
            let s = if uniform { first } else { strength };
            ak.splat_run(y, start, x, s, window, &mut out);
        }
    }
    out
}

/// For binary input two vertical scans give exact distances. Reuse that
/// buffer for squared distances and then for the horizontal EDT output.
fn uniform_ao(mut distance: Vec<f32>, w: usize, radius: f32, strength: f32, window: RoofWindow) -> Vec<f32> {
    let mut prev = vec![1e6f32; w];
    for row in distance.chunks_exact_mut(w) {
        for (v, d) in row.iter_mut().zip(&mut prev) {
            *d = if *v > 0.0 { 0.0 } else { *d + 1.0 };
            *v = *d;
        }
    }
    prev.fill(1e6);
    let mut sites = vec![0; w];
    let mut breaks = vec![0.0; w + 1];
    let mut squared = vec![0.0; w];
    let inv = 1.0 / radius;
    for (y, row) in distance.chunks_exact_mut(w).enumerate().skip(window.y0).rev() {
        for (v, d) in row.iter_mut().zip(&mut prev) {
            *d = v.min(*d + 1.0);
            *v = *d * *d;
        }
        if y >= window.y1 {
            continue;
        }
        edt_1d(row, &mut squared, &mut sites, &mut breaks);
        for (v, &d2) in row[window.x0..window.x1].iter_mut().zip(&squared[window.x0..window.x1]) {
            let a = (1.0 - d2.sqrt() * inv).clamp(0.0, 1.0);
            *v = if d2 < radius * radius { 1.0 - strength * a * a.sqrt() } else { 1.0 };
        }
    }
    // Compact in increasing row order so unread values are never overwritten.
    let width = window.width();
    for (i, y) in (window.y0..window.y1).enumerate() {
        let start = y * w + window.x0;
        distance.copy_within(start..start + width, i * width);
    }
    distance.truncate(width * (window.y1 - window.y0));
    distance
}

/// 1D squared Euclidean distance transform in O(n) via lower envelope of parabolas.
fn edt_1d(f: &[f32], out: &mut [f32], v: &mut [usize], z: &mut [f32]) {
    let n = f.len();
    if n == 0 {
        return;
    }
    let mut k = 0usize;
    v[0] = 0;
    z[0] = f32::NEG_INFINITY;
    z[1] = f32::INFINITY;
    for q in 1..n {
        let fq = f[q];
        if fq >= 1e11 {
            continue;
        }
        let qf = q as f32;
        loop {
            let vk = v[k];
            let vkf = vk as f32;
            let s = ((fq + qf * qf) - (f[vk] + vkf * vkf)) / (2.0 * (qf - vkf));
            if s <= z[k] {
                if k == 0 {
                    v[0] = q;
                    z[0] = f32::NEG_INFINITY;
                    z[1] = f32::INFINITY;
                    break;
                }
                k -= 1;
            } else {
                k += 1;
                v[k] = q;
                z[k] = s;
                z[k + 1] = f32::INFINITY;
                break;
            }
        }
    }
    let mut k = 0usize;
    for (q, dst) in out.iter_mut().enumerate().take(n) {
        let qf = q as f32;
        while z[k + 1] < qf {
            k += 1;
        }
        let d = qf - v[k] as f32;
        *dst = d * d + f[v[k]];
    }
}
