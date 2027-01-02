//! Shadows of buildings along the rays of the sun, in the pixels of the output.
use super::*;

/// Inline storage for a ray's active shadow intervals; spills to a Vec only beyond 4 disjoint spans.
#[derive(Default)]
pub(super) struct SmallSpans {
    buf: [[f32; 2]; 4],
    len: usize,
    extra: Vec<[f32; 2]>,
}

impl SmallSpans {
    #[inline]
    fn clear(&mut self) {
        self.len = 0;
        self.extra.clear();
    }

    #[inline]
    fn as_slice(&self) -> &[[f32; 2]] {
        if self.extra.is_empty() { &self.buf[..self.len] } else { &self.extra }
    }

    #[inline]
    fn push(&mut self, lo: f32, hi: f32) {
        if self.extra.is_empty() {
            for span in &mut self.buf[..self.len] {
                if lo <= span[1] + 0.05 && hi >= span[0] - 0.05 {
                    span[0] = span[0].min(lo);
                    span[1] = span[1].max(hi);
                    return;
                }
            }
            if self.len < 4 {
                self.buf[self.len] = [lo, hi];
                self.len += 1;
            } else {
                self.extra.extend_from_slice(&self.buf);
                self.extra.push([lo, hi]);
            }
        } else {
            for span in &mut self.extra {
                if lo <= span[1] + 0.05 && hi >= span[0] - 0.05 {
                    span[0] = span[0].min(lo);
                    span[1] = span[1].max(hi);
                    return;
                }
            }
            self.extra.push([lo, hi]);
        }
    }

    #[inline]
    fn retain_above(&mut self, cutoff: f32) {
        if self.extra.is_empty() {
            let mut dst = 0;
            for src in 0..self.len {
                if self.buf[src][1] > cutoff {
                    self.buf[dst] = self.buf[src];
                    dst += 1;
                }
            }
            self.len = dst;
        } else {
            self.extra.retain(|&[_, hi]| hi > cutoff);
            if self.extra.len() <= 4 {
                self.len = self.extra.len();
                self.buf[..self.len].copy_from_slice(&self.extra);
                self.extra.clear();
            }
        }
    }
}

/// March parallel rays one row at a time. The horizon lives in ray coordinates.
/// Only two rows of heights are needed even for horizontal light.
pub(super) struct ShadowSweep {
    width: usize,
    rows: usize,
    pub(super) across: bool,
    forward: bool,
    pub(super) slope: f64,
    dh_step: f32,
    pub(super) inv_k: f32,
    k: f32,
}

impl ShadowSweep {
    pub(super) fn new(bw: usize, bh: usize, [sx, sy]: [f64; 2], k: f32) -> Self {
        let across = sx.abs() >= sy.abs();
        let (width, rows, major, minor) = if across { (bh, bw, sx, sy) } else { (bw, bh, sy, sx) };
        let mut slope = minor / major.abs();
        // Cardinal and exact 45-degree angles can land 1 ULP off 0 or ±1 after trig/bearing
        // subtraction; snap them so `shared_steps()` stays on the batched SIMD wavefront.
        if slope.abs() <= 1e-12 {
            slope = 0.0;
        } else if (slope.abs() - 1.0).abs() <= 1e-12 {
            slope = slope.signum();
        }
        Self {
            width,
            rows,
            across,
            forward: major >= 0.,
            slope,
            dh_step: (1. + slope * slope).sqrt() as f32 * k,
            k,
            inv_k: 1. / k.max(1e-4),
        }
    }

    // Ray zero starts at the first pixel. Leave enough room on either
    // side for a one-pixel shift per step and the DDA's endpoint padding.
    pub(super) fn origin(&self) -> usize {
        self.rows + 2
    }

    pub(super) fn ray_count(&self) -> usize {
        self.width + 2 * self.origin() + 1
    }

    pub(super) fn shared_steps(&self) -> bool {
        // Adding a ray's integer origin can change round() at a half pixel,
        // or flip which side of a corner is visited first. Keep those directions
        // on the original per-ray DDA. Axis and diagonal steps are exact.
        if self.slope == 0. || self.slope.abs() == 1. {
            return true;
        }
        // The ray clipper treats nearly axial angles as exactly axial.
        if self.slope.abs() < 1e-9 {
            return false;
        }
        let eps = (self.width + self.rows) as f64 * f64::EPSILON * 8.;
        (1..self.rows).all(|step| {
            let d = self.slope * step as f64;
            let f = (d - d.round()).abs();
            let prev = self.slope * (step - 1) as f64;
            let corner = prev.round() != d.round() && ((prev + d) - (prev.round() + d.round())).abs() <= eps;
            !corner && (f == 0. || f > eps) && f < 0.5 - eps
        })
    }

    pub(super) fn row(&self, step: usize) -> usize {
        if self.forward { step } else { self.rows - 1 - step }
    }

    // Advance a full row of rays at once. Entries in the two height rows
    // include a halo for the two splat taps and the DDA corner sample.
    fn run(&self, heights: &[f32], mask: Option<&[bool]>) -> Vec<f32> {
        cfg_select! {
            simd => fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
                self.run_simd(simd, [heights], [1.], mask)),
            _ => self.run_scalar(heights, mask),
        }
    }

    #[cfg(simd)]
    fn run_simd<S: fearless_simd::Simd, const N: usize>(
        &self,
        simd: S,
        heights: [&[f32]; N],
        alpha: [f32; N],
        mask: Option<&[bool]>,
    ) -> Vec<f32> {
        use fearless_simd::{f32x4, prelude::*};
        let w = self.width;
        let transposed_h = heights.map(|h| self.across.then(|| transpose_f32_simd(simd, h, w, self.rows)));
        let src_h: [&[f32]; N] = std::array::from_fn(|k| transposed_h[k].as_deref().unwrap_or(heights[k]));
        let mut dst_sh = vec![0.0f32; w * self.rows];

        let mut horizons = alpha.map(|_| vec![f32::NEG_INFINITY; self.ray_count()]);
        let mut previous = alpha.map(|_| vec![f32::NEG_INFINITY; w + 6]);
        let mut current = previous.clone();
        let mut levels = alpha.map(|_| vec![0.; w + 1]);
        let mut last = 0.0f64;
        let splat = |v| f32x4::splat(simd, v);
        let zero_v = splat(0.0);
        let one_v = splat(1.0);
        let neg_inf_v = splat(f32::NEG_INFINITY);
        let bias_v = splat(0.05);
        let inv_k_v = splat(self.inv_k);

        for step in 0..self.rows {
            let row = self.row(step);
            let x = step as f64 * self.slope;
            let low = x.floor();
            let frac = (x - low) as f32;
            let left = 1. - frac;
            let d = step as f32 * self.dh_step;
            let d_prev = d - self.dh_step;
            let near = x.round();
            let before = last.round();
            let t = if near == before { 0.5 } else { ((0.5 * (before + near) - last) / (x - last)).clamp(0., 1.) };
            let first = t.min(0.5) as f32 * self.dh_step;
            let second = t.max(0.5) as f32 * self.dh_step;
            // Include one ray to the left: it splats into pixel zero.
            let start = (self.origin() as isize - 1 - low as isize) as usize;
            let d_v = splat(d);
            for level in 0..N {
                let prev = &previous[level];
                let curr = &mut current[level];
                let incoming = &mut levels[level];
                let h_row = &src_h[level][row * w..(row + 1) * w];
                let (src_c, _) = h_row.as_chunks::<4>();
                let (dst_c, _) = curr[3..3 + w].as_chunks_mut::<4>();
                for (s, d) in src_c.iter().zip(dst_c.iter_mut()) {
                    let v = f32x4::from_slice(simd, s);
                    *d = v.simd_gt(zero_v).select(v, neg_inf_v).to_array();
                }
                let tail = src_c.len() * 4;
                for (h, &z) in curr[3 + tail..3 + w].iter_mut().zip(&h_row[tail..]) {
                    *h = if z > 0. { z } else { f32::NEG_INFINITY };
                }
                let rays = &mut horizons[level][start..start + w + 1];
                // The first ray starts one pixel before the visible row, at
                // index 2 in the three-pixel halo. Align both nearest samples
                // with that ray, including a possible intermediate corner.
                let old = (2. + before - low) as usize;
                let cur = (2. + near - low) as usize;
                let mid = if t < 0.5 { &prev[cur..] } else { &curr[old..] };
                let prior = &prev[old..old + w + 1];
                let next = &curr[cur..cur + w + 1];
                let middle = &mid[..w + 1];

                let d_prev_v = splat(d_prev);
                let first_v = splat(first);
                let second_v = splat(second);
                let d_prev_first = splat(d_prev + first);
                let d_prev_second = splat(d_prev + second);
                let mut i = 0;
                if N > 1 || mask.is_some() {
                    while i + 4 <= rays.len() {
                        let load = |v: &[f32]| f32x4::from_slice(simd, &v[i..i + 4]);
                        let mut h = load(rays).max_precise(load(prior) + d_prev_first);
                        if before != near {
                            h = h.max_precise(load(middle) + d_prev_second);
                        }
                        incoming[i..i + 4].copy_from_slice(&h.to_array());
                        let top = h.max_precise(load(next) + d_v);
                        rays[i..i + 4].copy_from_slice(&top.to_array());
                        i += 4;
                    }
                } else if before != near {
                    while i + 4 <= rays.len() {
                        let load = |v: &[f32]| f32x4::from_slice(simd, &v[i..i + 4]);
                        let h = load(rays)
                            .max_precise(load(prior) + d_prev_v + first_v)
                            .max_precise(load(middle) + d_prev_v + second_v);
                        incoming[i..i + 4].copy_from_slice(&h.to_array());
                        let top = h.max_precise(load(next) + d_v);
                        rays[i..i + 4].copy_from_slice(&top.to_array());
                        i += 4;
                    }
                } else {
                    while i + 4 <= rays.len() {
                        let load = |v: &[f32]| f32x4::from_slice(simd, &v[i..i + 4]);
                        let h = load(rays).max_precise(load(prior) + d_prev_v + first_v);
                        incoming[i..i + 4].copy_from_slice(&h.to_array());
                        let top = h.max_precise(load(next) + d_v);
                        rays[i..i + 4].copy_from_slice(&top.to_array());
                        i += 4;
                    }
                }
                for i in i..=w {
                    let mut h = rays[i];
                    // Match the order of additions in the two scalar paths:
                    // interval rays compute the exit distance before adding height.
                    if N > 1 || mask.is_some() {
                        h = h.max(prior[i] + (d_prev + first));
                        if before != near {
                            h = h.max(middle[i] + (d_prev + second));
                        }
                    } else {
                        h = h.max(prior[i] + d_prev + first);
                        if before != near {
                            h = h.max(middle[i] + d_prev + second);
                        }
                    }
                    incoming[i] = h;
                    rays[i] = h.max(next[i] + d);
                }
                // Only the outgoing edge can still receive a splat after a ray ends.
                let edge = if self.slope > 0. { w } else { 0 };
                let ray = edge as isize - 1 - low as isize;
                if step >= ray_step_bounds(ray, self.slope, self.rows, w as isize).1 {
                    incoming[edge] = f32::NEG_INFINITY;
                }
                if let Some(mask) = mask {
                    for (v, &skip) in incoming.iter_mut().zip(&mask[start..]) {
                        if skip {
                            *v = f32::NEG_INFINITY;
                        }
                    }
                }
            }
            let curr = &current[0];
            let incoming = &levels[0];
            // Gather the contributions from adjacent rays in splat order.
            let sh_row = &mut dst_sh[row * w..(row + 1) * w];
            let d_bias_v = splat(d + 0.05);
            let frac_v = splat(frac);
            let left_v = splat(left);
            let mut i = 0;
            while i + 4 <= w {
                let inc0 = f32x4::from_slice(simd, &incoming[i..i + 4]);
                let inc1 = f32x4::from_slice(simd, &incoming[i + 1..i + 5]);
                if !inc0.max_precise(inc1).simd_gt(d_bias_v).any_true() {
                    i += 4;
                    continue;
                }
                let z = f32x4::from_slice(simd, &curr[3 + i..7 + i]).max_precise(zero_v) + d_v;
                // Take the strongest contribution on each ray before filtering
                // between rays. The receiver height always comes from all roofs.
                let coverage = |v| crate::render::simd::clamp01(simd, (v - z - bias_v) * inv_k_v);
                let mut cov0 = coverage(inc0) * splat(alpha[0]);
                let mut cov1 = coverage(inc1) * splat(alpha[0]);
                for level in 1..N {
                    let load = |j| f32x4::from_slice(simd, &levels[level][j..j + 4]);
                    let weight = splat(alpha[level]);
                    cov0 = cov0.max_precise(coverage(load(i)) * weight);
                    cov1 = cov1.max_precise(coverage(load(i + 1)) * weight);
                }
                let value = (cov0 * frac_v + cov1 * left_v).min_precise(one_v);
                sh_row[i..i + 4].copy_from_slice(&value.to_array());
                i += 4;
            }
            for i in i..w {
                let z = curr[3 + i].max(0.) + d;
                let coverage = |j: usize| {
                    (0..N)
                        .map(|level| ((levels[level][j] - z - 0.05) * self.inv_k).clamp(0., 1.) * alpha[level])
                        .fold(0., f32::max)
                };
                sh_row[i] = (coverage(i) * frac + coverage(i + 1) * left).min(1.);
            }
            std::mem::swap(&mut previous, &mut current);
            last = x;
        }
        // Release the transposed height buffer before allocating the final shadow buffer.
        drop(transposed_h);
        if self.across { transpose_f32_simd(simd, &dst_sh, self.rows, w) } else { dst_sh }
    }

    #[cfg(not(simd))]
    fn run_scalar(&self, heights: &[f32], mask: Option<&[bool]>) -> Vec<f32> {
        let mut shadow = vec![0.; heights.len()];
        let w = self.width;
        let mut horizon = vec![f32::NEG_INFINITY; self.ray_count()];
        let mut prev = vec![f32::NEG_INFINITY; w + 6];
        let mut curr = prev.clone();
        let mut incoming = vec![0.; w + 1];
        let mut result = vec![0.; w];
        let mut last = 0.0f64;
        for step in 0..self.rows {
            let row = self.row(step);
            for (i, h) in curr[3..3 + w].iter_mut().enumerate() {
                let z = if self.across { heights[i * self.rows + row] } else { heights[row * w + i] };
                *h = if z > 0. { z } else { f32::NEG_INFINITY };
            }
            let x = step as f64 * self.slope;
            let low = x.floor();
            let frac = (x - low) as f32;
            let left = 1. - frac;
            let d = step as f32 * self.dh_step;
            let d_prev = d - self.dh_step;
            let near = x.round();
            let before = last.round();
            let t = if near == before { 0.5 } else { ((0.5 * (before + near) - last) / (x - last)).clamp(0., 1.) };
            let first = t.min(0.5) as f32 * self.dh_step;
            let second = t.max(0.5) as f32 * self.dh_step;
            let start = (self.origin() as isize - 1 - low as isize) as usize;
            let rays = &mut horizon[start..start + w + 1];
            let old = (2. + before - low) as usize;
            let cur = (2. + near - low) as usize;
            let mid = if t < 0.5 { &prev[cur..] } else { &curr[old..] };
            let prior = &prev[old..old + w + 1];
            let next = &curr[cur..cur + w + 1];
            let middle = &mid[..w + 1];
            for i in 0..=w {
                let mut h = rays[i];
                if mask.is_some() {
                    h = h.max(prior[i] + (d_prev + first));
                    if before != near {
                        h = h.max(middle[i] + (d_prev + second));
                    }
                } else {
                    h = h.max(prior[i] + d_prev + first);
                    if before != near {
                        h = h.max(middle[i] + d_prev + second);
                    }
                }
                incoming[i] = h;
                rays[i] = h.max(next[i] + d);
            }
            let edge = if self.slope > 0. { w } else { 0 };
            let ray = edge as isize - 1 - low as isize;
            if step >= ray_step_bounds(ray, self.slope, self.rows, w as isize).1 {
                incoming[edge] = f32::NEG_INFINITY;
            }
            if let Some(mask) = mask {
                for (v, &skip) in incoming.iter_mut().zip(&mask[start..]) {
                    if skip {
                        *v = f32::NEG_INFINITY;
                    }
                }
            }
            for i in 0..w {
                let z = curr[3 + i].max(0.) + d;
                let coverage = |v: f32| ((v - z - 0.05) * self.inv_k).clamp(0., 1.);
                result[i] = (coverage(incoming[i]) * frac + coverage(incoming[i + 1]) * left).min(1.);
            }
            if self.across {
                for (i, &v) in result.iter().enumerate() {
                    shadow[i * self.rows + row] = v;
                }
            } else {
                shadow[row * w..(row + 1) * w].copy_from_slice(&result);
            }
            std::mem::swap(&mut prev, &mut curr);
            last = x;
        }
        shadow
    }

    /// Row-major hybrid SIMD wavefront for scenes with elevated structures.
    /// Rays without active elevated spans stay on the 4-wide SIMD grounded horizon path;
    /// only rays carrying floating spans use compact inline interval lists, with sequential
    /// memory access to `heights`, `columns`, and `shadow`.
    fn run_intervals(&self, heights: &[f32], columns: &ShadowColumns) -> Vec<f32> {
        cfg_select! {
            simd => fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
                self.run_intervals_simd(simd, heights, columns)),
            _ => self.run_intervals_scalar(heights, columns),
        }
    }

    #[cfg(simd)]
    fn run_intervals_simd<S: fearless_simd::Simd>(
        &self,
        simd: S,
        heights: &[f32],
        columns: &ShadowColumns,
    ) -> Vec<f32> {
        use fearless_simd::{f32x4, prelude::*};
        const BIAS: f32 = 0.05;
        let w = self.width;
        let k = self.k;
        let inv_k = self.inv_k;
        let transposed_h = self.across.then(|| transpose_f32_simd(simd, heights, w, self.rows));
        let src_h = transposed_h.as_deref().unwrap_or(heights);
        let mut dst_sh = vec![0.0f32; w * self.rows];

        let n_rays = self.ray_count();
        let mut horizon = vec![f32::NEG_INFINITY; n_rays];
        let mut elev_idx = vec![0u32; n_rays];
        let mut pool: Vec<SmallSpans> = Vec::new();
        let mut free_pool: Vec<u32> = Vec::new();

        let mut prev_h = vec![f32::NEG_INFINITY; w + 6];
        let mut curr_h = prev_h.clone();
        let mut prev_c = vec![Column::default(); w + 6];
        let mut curr_c = prev_c.clone();
        let mut last = 0.0f64;

        let splat = |v| f32x4::splat(simd, v);
        let zero_v = splat(0.0);
        let one_v = splat(1.0);
        let neg_inf_v = splat(f32::NEG_INFINITY);
        let bias_v = splat(BIAS);
        let inv_k_v = splat(inv_k);

        let cast_into = |r: usize,
                         top: f32,
                         col: Column,
                         dist: f32,
                         horizon: &mut [f32],
                         elev_idx: &mut [u32],
                         pool: &mut Vec<SmallSpans>,
                         free_pool: &mut Vec<u32>| {
            if top <= 0.0 {
                return;
            }
            let e = elev_idx[r];
            if e == 0 && col.0 == 0 {
                let hi = top + dist;
                if hi > horizon[r] {
                    horizon[r] = hi;
                }
                return;
            }
            let slot = if e != 0 {
                (e - 1) as usize
            } else {
                let s = if let Some(idx) = free_pool.pop() {
                    pool[idx as usize].clear();
                    idx as usize
                } else {
                    let idx = pool.len();
                    pool.push(SmallSpans::default());
                    idx
                };
                if horizon[r] > f32::NEG_INFINITY {
                    pool[s].push(0.0, horizon[r]);
                }
                elev_idx[r] = (s + 1) as u32;
                s
            };
            columns.for_each(col, top, |lo, hi| pool[slot].push(lo + dist, hi + dist));
        };

        for step in 0..self.rows {
            let row = self.row(step);
            let h_row = &src_h[row * w..(row + 1) * w];
            let (src_ch, _) = h_row.as_chunks::<4>();
            let (dst_ch, _) = curr_h[3..3 + w].as_chunks_mut::<4>();
            for (s, d) in src_ch.iter().zip(dst_ch.iter_mut()) {
                let v = f32x4::from_slice(simd, s);
                *d = v.simd_gt(zero_v).select(v, neg_inf_v).to_array();
            }
            let tail = src_ch.len() * 4;
            for (h, &z) in curr_h[3 + tail..3 + w].iter_mut().zip(&h_row[tail..]) {
                *h = if z > 0.0 { z } else { f32::NEG_INFINITY };
            }
            if self.across {
                for (i, dst_c) in curr_c[3..3 + w].iter_mut().enumerate() {
                    *dst_c = columns.heads[i * self.rows + row];
                }
            } else {
                curr_c[3..3 + w].copy_from_slice(&columns.heads[row * w..(row + 1) * w]);
            }

            let x = step as f64 * self.slope;
            let low = x.floor();
            let frac = (x - low) as f32;
            let left = 1.0 - frac;
            let d = step as f32 * self.dh_step;
            let d_prev = d - self.dh_step;
            let near = x.round();
            let before = last.round();
            let t = if near == before { 0.5 } else { ((0.5 * (before + near) - last) / (x - last)).clamp(0.0, 1.0) };
            let first = t.min(0.5) as f32 * self.dh_step;
            let second = t.max(0.5) as f32 * self.dh_step;
            let d_first = d_prev + first;
            let d_second = d_prev + second;
            let start = (self.origin() as isize - 1 - low as isize) as usize;
            let old = (2.0 + before - low) as usize;
            let cur = (2.0 + near - low) as usize;
            let corner = before != near;
            let (mid_h, mid_c) =
                if t < 0.5 { (&prev_h[cur..], &prev_c[cur..]) } else { (&curr_h[old..], &curr_c[old..]) };
            let prior_h = &prev_h[old..old + w + 1];
            let prior_c = &prev_c[old..old + w + 1];
            let next_h = &curr_h[cur..cur + w + 1];
            let next_c = &curr_c[cur..cur + w + 1];
            let middle_h = &mid_h[..w + 1];
            let middle_c = &mid_c[..w + 1];
            let cutoff = d - k + BIAS;

            // Phase 2: advance rays through the subpixel transition and prune expired intervals.
            let d_first_v = splat(d_first);
            let d_second_v = splat(d_second);
            let mut i = 0usize;
            while i <= w {
                if i + 4 <= w + 1
                    && elev_idx[start + i..start + i + 4] == [0; 4]
                    && prior_c[i..i + 4] == [Column::default(); 4]
                    && (!corner || middle_c[i..i + 4] == [Column::default(); 4])
                {
                    let mut h = f32x4::from_slice(simd, &horizon[start + i..start + i + 4])
                        .max_precise(f32x4::from_slice(simd, &prior_h[i..i + 4]) + d_first_v);
                    if corner {
                        h = h.max_precise(f32x4::from_slice(simd, &middle_h[i..i + 4]) + d_second_v);
                    }
                    horizon[start + i..start + i + 4].copy_from_slice(&h.to_array());
                    i += 4;
                    continue;
                }
                let r = start + i;
                cast_into(r, prior_h[i], prior_c[i], d_first, &mut horizon, &mut elev_idx, &mut pool, &mut free_pool);
                if corner {
                    cast_into(
                        r,
                        middle_h[i],
                        middle_c[i],
                        d_second,
                        &mut horizon,
                        &mut elev_idx,
                        &mut pool,
                        &mut free_pool,
                    );
                }
                let e = elev_idx[r];
                if e != 0 {
                    let slot = (e - 1) as usize;
                    pool[slot].retain_above(cutoff);
                    match pool[slot].as_slice() {
                        [] => {
                            horizon[r] = f32::NEG_INFINITY;
                            elev_idx[r] = 0;
                            free_pool.push(slot as u32);
                        }
                        &[[lo, hi]] if lo <= d => {
                            horizon[r] = hi;
                            elev_idx[r] = 0;
                            free_pool.push(slot as u32);
                        }
                        _ => {}
                    }
                }
                i += 1;
            }

            // Phase 3: evaluate coverage on pixels `0..w` before casting the current row.
            let edge = if self.slope > 0.0 { w } else { 0 };
            let edge_ray = edge as isize - 1 - low as isize;
            let skip_edge = step >= ray_step_bounds(edge_ray, self.slope, self.rows, w as isize).1;
            let saved_edge = if skip_edge {
                let r = start + edge;
                let prev = (horizon[r], elev_idx[r]);
                horizon[r] = f32::NEG_INFINITY;
                elev_idx[r] = 0;
                Some((r, prev))
            } else {
                None
            };

            let sh_row = &mut dst_sh[row * w..(row + 1) * w];
            let d_v = splat(d);
            let d_bias_v = splat(d + BIAS);
            let frac_v = splat(frac);
            let left_v = splat(left);
            let mut p = 0usize;
            while p < w {
                if p + 4 <= w && elev_idx[start + p..start + p + 5] == [0; 5] {
                    let inc0 = f32x4::from_slice(simd, &horizon[start + p..start + p + 4]);
                    let inc1 = f32x4::from_slice(simd, &horizon[start + p + 1..start + p + 5]);
                    if inc0.max_precise(inc1).simd_gt(d_bias_v).any_true() {
                        let z = f32x4::from_slice(simd, &curr_h[3 + p..7 + p]).max_precise(zero_v) + d_v;
                        let cov0 = crate::render::simd::clamp01(simd, (inc0 - z - bias_v) * inv_k_v);
                        let cov1 = crate::render::simd::clamp01(simd, (inc1 - z - bias_v) * inv_k_v);
                        let val = (cov0 * frac_v + cov1 * left_v).min_precise(one_v);
                        sh_row[p..p + 4].copy_from_slice(&val.to_array());
                    }
                    p += 4;
                    continue;
                }
                let z = curr_h[3 + p].max(0.0) + d;
                let ray_cov = |r: usize| -> f32 {
                    let e = elev_idx[r];
                    if e == 0 {
                        ((horizon[r] - z - BIAS) * inv_k).clamp(0.0, 1.0)
                    } else {
                        self.interval_coverage(pool[(e - 1) as usize].as_slice(), z)
                    }
                };
                sh_row[p] = (ray_cov(start + p) * frac + ray_cov(start + p + 1) * left).min(1.0);
                p += 1;
            }

            if let Some((r, (h_old, e_old))) = saved_edge {
                horizon[r] = h_old;
                elev_idx[r] = e_old;
            }

            // Phase 4: cast the current row's solid intervals at distance `d`.
            let mut i = 0usize;
            while i <= w {
                if i + 4 <= w + 1
                    && elev_idx[start + i..start + i + 4] == [0; 4]
                    && next_c[i..i + 4] == [Column::default(); 4]
                {
                    let cur_v = f32x4::from_slice(simd, &horizon[start + i..start + i + 4]);
                    let cast_v = f32x4::from_slice(simd, &next_h[i..i + 4]) + d_v;
                    horizon[start + i..start + i + 4].copy_from_slice(&cur_v.max_precise(cast_v).to_array());
                    i += 4;
                    continue;
                }
                cast_into(start + i, next_h[i], next_c[i], d, &mut horizon, &mut elev_idx, &mut pool, &mut free_pool);
                i += 1;
            }

            std::mem::swap(&mut prev_h, &mut curr_h);
            std::mem::swap(&mut prev_c, &mut curr_c);
            last = x;
        }
        // Release the transposed height buffer before allocating the final shadow buffer.
        drop(transposed_h);
        if self.across { transpose_f32_simd(simd, &dst_sh, self.rows, w) } else { dst_sh }
    }

    #[cfg(not(simd))]
    fn run_intervals_scalar(&self, heights: &[f32], columns: &ShadowColumns) -> Vec<f32> {
        const BIAS: f32 = 0.05;
        let mut shadow = vec![0.0f32; heights.len()];
        let w = self.width;
        let k = self.k;
        let inv_k = self.inv_k;
        let n_rays = self.ray_count();
        let mut horizon = vec![f32::NEG_INFINITY; n_rays];
        let mut elev_idx = vec![0u32; n_rays];
        let mut pool: Vec<SmallSpans> = Vec::new();
        let mut free_pool: Vec<u32> = Vec::new();

        let mut prev_h = vec![f32::NEG_INFINITY; w + 6];
        let mut curr_h = prev_h.clone();
        let mut prev_c = vec![Column::default(); w + 6];
        let mut curr_c = prev_c.clone();
        let mut result = vec![0.0f32; w];
        let mut last = 0.0f64;

        let cast_into = |r: usize,
                         top: f32,
                         col: Column,
                         dist: f32,
                         horizon: &mut [f32],
                         elev_idx: &mut [u32],
                         pool: &mut Vec<SmallSpans>,
                         free_pool: &mut Vec<u32>| {
            if top <= 0.0 {
                return;
            }
            let e = elev_idx[r];
            if e == 0 && col.0 == 0 {
                let hi = top + dist;
                if hi > horizon[r] {
                    horizon[r] = hi;
                }
                return;
            }
            let slot = if e != 0 {
                (e - 1) as usize
            } else {
                let s = if let Some(idx) = free_pool.pop() {
                    pool[idx as usize].clear();
                    idx as usize
                } else {
                    let idx = pool.len();
                    pool.push(SmallSpans::default());
                    idx
                };
                if horizon[r] > f32::NEG_INFINITY {
                    pool[s].push(0.0, horizon[r]);
                }
                elev_idx[r] = (s + 1) as u32;
                s
            };
            columns.for_each(col, top, |lo, hi| pool[slot].push(lo + dist, hi + dist));
        };

        for step in 0..self.rows {
            let row = self.row(step);
            for i in 0..w {
                let idx = if self.across { i * self.rows + row } else { row * w + i };
                let z = heights[idx];
                curr_h[3 + i] = if z > 0.0 { z } else { f32::NEG_INFINITY };
                curr_c[3 + i] = columns.heads[idx];
            }

            let x = step as f64 * self.slope;
            let low = x.floor();
            let frac = (x - low) as f32;
            let left = 1.0 - frac;
            let d = step as f32 * self.dh_step;
            let d_prev = d - self.dh_step;
            let near = x.round();
            let before = last.round();
            let t = if near == before { 0.5 } else { ((0.5 * (before + near) - last) / (x - last)).clamp(0.0, 1.0) };
            let first = t.min(0.5) as f32 * self.dh_step;
            let second = t.max(0.5) as f32 * self.dh_step;
            let d_first = d_prev + first;
            let d_second = d_prev + second;
            let start = (self.origin() as isize - 1 - low as isize) as usize;
            let old = (2.0 + before - low) as usize;
            let cur = (2.0 + near - low) as usize;
            let corner = before != near;
            let (mid_h, mid_c) =
                if t < 0.5 { (&prev_h[cur..], &prev_c[cur..]) } else { (&curr_h[old..], &curr_c[old..]) };
            let prior_h = &prev_h[old..old + w + 1];
            let prior_c = &prev_c[old..old + w + 1];
            let next_h = &curr_h[cur..cur + w + 1];
            let next_c = &curr_c[cur..cur + w + 1];
            let middle_h = &mid_h[..w + 1];
            let middle_c = &mid_c[..w + 1];
            let cutoff = d - k + BIAS;

            for i in 0..=w {
                let r = start + i;
                cast_into(r, prior_h[i], prior_c[i], d_first, &mut horizon, &mut elev_idx, &mut pool, &mut free_pool);
                if corner {
                    cast_into(
                        r,
                        middle_h[i],
                        middle_c[i],
                        d_second,
                        &mut horizon,
                        &mut elev_idx,
                        &mut pool,
                        &mut free_pool,
                    );
                }
                let e = elev_idx[r];
                if e != 0 {
                    let slot = (e - 1) as usize;
                    pool[slot].retain_above(cutoff);
                    match pool[slot].as_slice() {
                        [] => {
                            horizon[r] = f32::NEG_INFINITY;
                            elev_idx[r] = 0;
                            free_pool.push(slot as u32);
                        }
                        &[[lo, hi]] if lo <= d => {
                            horizon[r] = hi;
                            elev_idx[r] = 0;
                            free_pool.push(slot as u32);
                        }
                        _ => {}
                    }
                }
            }

            let edge = if self.slope > 0.0 { w } else { 0 };
            let edge_ray = edge as isize - 1 - low as isize;
            let skip_edge = step >= ray_step_bounds(edge_ray, self.slope, self.rows, w as isize).1;
            let saved_edge = if skip_edge {
                let r = start + edge;
                let prev = (horizon[r], elev_idx[r]);
                horizon[r] = f32::NEG_INFINITY;
                elev_idx[r] = 0;
                Some((r, prev))
            } else {
                None
            };

            for p in 0..w {
                let z = curr_h[3 + p].max(0.0) + d;
                let ray_cov = |r: usize| -> f32 {
                    let e = elev_idx[r];
                    if e == 0 {
                        ((horizon[r] - z - BIAS) * inv_k).clamp(0.0, 1.0)
                    } else {
                        self.interval_coverage(pool[(e - 1) as usize].as_slice(), z)
                    }
                };
                result[p] = (ray_cov(start + p) * frac + ray_cov(start + p + 1) * left).min(1.0);
            }

            if let Some((r, (h_old, e_old))) = saved_edge {
                horizon[r] = h_old;
                elev_idx[r] = e_old;
            }

            if self.across {
                for (i, &v) in result.iter().enumerate() {
                    shadow[i * self.rows + row] = v;
                }
            } else {
                shadow[row * w..(row + 1) * w].copy_from_slice(&result);
            }

            for i in 0..=w {
                cast_into(start + i, next_h[i], next_c[i], d, &mut horizon, &mut elev_idx, &mut pool, &mut free_pool);
            }

            std::mem::swap(&mut prev_h, &mut curr_h);
            std::mem::swap(&mut prev_c, &mut curr_c);
            last = x;
        }
        shadow
    }

    #[cfg(test)]
    pub(super) fn elevated_rays(&self, columns: &ShadowColumns) -> Vec<bool> {
        let mut mask = vec![false; self.ray_count()];
        // Project just the endpoints. Each run of nonzero column
        // heads projects onto a continuous range of rays, since the minor
        // coordinate moves by at most one pixel per step.
        let stride = if self.across { self.rows } else { self.width };
        for (y, row) in columns.heads.chunks_exact(stride).enumerate() {
            let ray = |x: usize| {
                let (major, minor) = if self.across { (x, y) } else { (y, x) };
                let shift = (self.row(major) as f64 * self.slope).round() as isize;
                ((minor + self.origin()) as isize - shift) as usize
            };
            let mut x = 0;
            while x < stride {
                if x + 4 <= stride && row[x..x + 4] == [Column::default(); 4] {
                    x += 4;
                    continue;
                }
                if row[x].0 == 0 {
                    x += 1;
                    continue;
                }
                let start = ray(x);
                x += 1;
                while x < stride && row[x].0 != 0 {
                    x += 1;
                }
                let end = ray(x - 1);
                // Corner crossings may also sample the adjacent rays.
                mask[start.min(end) - 1..=start.max(end) + 1].fill(true);
            }
        }
        mask
    }

    pub(super) fn columns(&self, _shapes: &[FeatureShape], elevated: bool, mixed: bool) -> Option<ShadowColumns> {
        let n = self.width * self.rows;
        // With two weights and no air gaps we need only one additional
        // height per sample. The ordinary horizon includes both classes.
        #[cfg(simd)]
        if mixed && !elevated && self.shared_steps() && self.k >= 1e-4 && _shapes.iter().all(|s| s.base == 0.) {
            let first = _shapes[0].opacity;
            if let Some(second) = _shapes.iter().map(|s| s.opacity).find(|&a| a != first)
                && _shapes.iter().all(|s| s.opacity == first || s.opacity == second)
            {
                let weights = [first.min(second), first.max(second)];
                let mut columns = ShadowColumns::new(0);
                columns.stronger = Some((weights, vec![0.; n]));
                return Some(columns);
            }
        }
        ShadowColumns::for_shadows(n, true, elevated, mixed)
    }

    pub(super) fn shadows(&self, heights: &[f32], columns: Option<&ShadowColumns>) -> Vec<f32> {
        if let Some(columns) = columns {
            #[cfg(simd)]
            if let Some((alpha, stronger)) = &columns.stronger {
                return fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
                    self.run_simd(simd, [heights, stronger], *alpha, None));
            }
            if columns.weighted.is_none() && self.shared_steps() && self.k >= 1e-4 {
                self.run_intervals(heights, columns)
            } else {
                let mut shadow = vec![0.; heights.len()];
                self.interval_rays(heights, columns, &mut shadow, None);
                shadow
            }
        } else if self.shared_steps() {
            self.run(heights, None)
        } else {
            let mut shadow = vec![0.; heights.len()];
            self.horizon_rays(heights, &mut shadow);
            shadow
        }
    }

    /// Per-ray DDA for grounded geometry at ambiguous crossings.
    ///
    /// Each parallel ray tracks its exact continuous minor coordinate (`minor_ex`) and checks the exact
    /// intermediate corner pixel whenever it crosses both a column and row boundary (`t_x = 0.5` vs
    /// `t_minor`), recording the exact subpixel exit distance `d_exit` along the ray. Shadow coverage is
    /// then linearly splatted across the two straddling pixels `(y_floor, y_floor + 1)` so horizontal,
    /// vertical, and arbitrary-angle shadow edges stay smooth with zero periodic sawtooth ripples.
    pub(super) fn horizon_rays(&self, height_buf: &[f32], shadow: &mut [f32]) {
        let Self { across: x_major, forward: pos_dir, rows: maj_len, width: min_len, slope, dh_step, inv_k, .. } =
            *self;
        let bias = 0.05f32;
        let bw = if x_major { maj_len } else { min_len };
        let min_i = min_len as isize;
        let shift_max = (maj_len as f64 * slope.abs()).ceil() as isize + 2;
        let read_h = |maj: usize, min: isize| -> f32 {
            if min < 0 || min >= min_i {
                return 0.0;
            }
            let idx = if x_major { (min as usize) * bw + maj } else { maj * bw + (min as usize) };
            height_buf[idx].max(0.0)
        };

        for m0 in -shift_max..=(min_i + shift_max) {
            let (s_start, s_end) = ray_step_bounds(m0, slope, maj_len, min_i);
            if s_start >= s_end {
                continue;
            }
            let mut max_k = f32::NEG_INFINITY;
            let mut prev_maj = 0usize;
            let mut prev_min = 0isize;
            let mut prev_ex = 0.0f64;
            let mut prev_h = 0.0f32;
            let mut has_prev = false;

            for step in s_start..s_end {
                let maj = if pos_dir { step } else { maj_len - 1 - step };
                let min_ex = m0 as f64 + step as f64 * slope;
                let min_near = min_ex.round() as isize;
                let d = step as f32 * dh_step;

                // True 2D DDA transition from previous pixel to current pixel: check exact horizontal/
                // vertical face crossing so walls at arbitrary slopes exit at exact subpixel `d_exit`.
                if has_prev {
                    let d_prev = d - dh_step;
                    if min_near != prev_min {
                        let edge = 0.5 * (prev_min + min_near) as f64;
                        let t_min = ((edge - prev_ex) / (min_ex - prev_ex)).clamp(0.0, 1.0);
                        let (t_first, t_second, mid_h) = if t_min < 0.5 {
                            (t_min as f32, 0.5f32, read_h(prev_maj, min_near))
                        } else {
                            (0.5f32, t_min as f32, read_h(maj, prev_min))
                        };
                        if prev_h > 0.0 {
                            max_k = max_k.max(prev_h + d_prev + t_first * dh_step);
                        }
                        if mid_h > 0.0 {
                            max_k = max_k.max(mid_h + d_prev + t_second * dh_step);
                        }
                    } else if prev_h > 0.0 {
                        max_k = max_k.max(prev_h + d_prev + 0.5 * dh_step);
                    }
                }

                // No receiver is below ground. Even the lowest one cannot
                // be shadowed once the horizon has dropped to its height.
                if max_k - d > bias {
                    // Linearly splat shadow coverage across the two pixels straddling `min_ex` so
                    // consecutive rays blend smoothly without a periodic sawtooth jump.
                    let m_lo = min_ex.floor() as isize;
                    let frac = (min_ex - m_lo as f64) as f32;
                    let w_lo = 1.0 - frac;
                    let w_hi = frac;

                    for &(m_pix, weight) in &[(m_lo, w_lo), (m_lo + 1, w_hi)] {
                        if weight <= 0.0 || m_pix < 0 || m_pix >= min_i {
                            continue;
                        }
                        let h = read_h(maj, m_pix);
                        let cur_k = h + d;
                        let excess = max_k - cur_k;
                        if excess > bias {
                            let cov = ((excess - bias) * inv_k).min(1.0);
                            let idx = if x_major { (m_pix as usize) * bw + maj } else { maj * bw + (m_pix as usize) };
                            shadow[idx] += cov * weight;
                        }
                    }
                }
                let cur_h = read_h(maj, min_near);
                if cur_h > 0.0 {
                    max_k = max_k.max(cur_h + d);
                }
                prev_maj = maj;
                prev_min = min_near;
                prev_ex = min_ex;
                prev_h = cur_h;
                has_prev = true;
            }
        }
        for s in shadow {
            if *s > 1.0 {
                *s = 1.0;
            }
        }
    }

    #[inline]
    fn interval_coverage(&self, spans: &[[f32; 2]], z: f32) -> f32 {
        // The minimum and maximum commute with the nonnegative scale.
        // Most rays meet only one building or one building and a deck.
        let depth = |&[lo, hi]: &[f32; 2]| (hi - z - 0.05).min(z - lo + self.k);
        let best = match spans {
            [] => return 0.,
            [one] => depth(one),
            [one, two] => depth(one).max(depth(two)),
            _ => spans.iter().map(depth).fold(0., f32::max),
        };
        (best * self.inv_k).clamp(0., 1.)
    }

    #[inline]
    fn weighted_coverage(&self, spans: &[ShadowSpan], z: f32) -> f32 {
        spans.iter().map(|span| span.coverage(z, self.k, self.inv_k)).fold(0., f32::max)
    }

    #[inline]
    pub(super) fn interval_pair(&self, spans: &[ShadowSpan], a: f32, b: f32) -> [f32; 2] {
        if a == b {
            return [self.weighted_coverage(spans, a); 2];
        }
        // Two receivers times two intervals fill one vector. The two
        // intervals can be separated by air, so evaluate them independently.
        #[cfg(simd)]
        if let &[first, second] = spans {
            return fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                use fearless_simd::{f32x4, prelude::*};
                let pairs = |x, y| f32x4::from_slice(simd, &[x, x, y, y]);
                let z = f32x4::from_slice(simd, &[a, b, a, b]);
                let top = pairs(first.hi, second.hi) - z - f32x4::splat(simd, 0.05);
                let bottom = z - pairs(first.lo, second.lo) + f32x4::splat(simd, self.k);
                let c = top.min_precise(bottom) * f32x4::splat(simd, self.inv_k);
                let [l0, r0, l1, r1] = (crate::render::simd::clamp01(simd, c) * pairs(first.alpha, second.alpha)).to_array();
                [l0.max(l1), r0.max(r1)]
            });
        }
        [self.weighted_coverage(spans, a), self.weighted_coverage(spans, b)]
    }

    /// Sweep disjoint intervals for floating structures that let light through underneath.
    pub(super) fn interval_rays(
        &self,
        height_buf: &[f32],
        columns: &ShadowColumns,
        shadow: &mut [f32],
        mask: Option<&[bool]>,
    ) {
        let k = self.k;
        let Self { across: x_major, forward: pos_dir, rows: maj_len, width: min_len, slope, dh_step, .. } = *self;
        let bias = 0.05f32;
        let bw = if x_major { maj_len } else { min_len };
        let min_i = min_len as isize;
        let shift_max = (maj_len as f64 * slope.abs()).ceil() as isize + 2;
        let mut spans: Vec<ShadowSpan> = Vec::with_capacity(8);

        // Keep the sampled column for both the center and exit of each pixel.
        let pixel = |maj: usize, min: isize| {
            if min < 0 || min >= min_i {
                return (0.0, Column::default());
            }
            let idx = if x_major { (min as usize) * bw + maj } else { maj * bw + (min as usize) };
            (height_buf[idx], columns.heads[idx])
        };

        let cast = |spans: &mut Vec<ShadowSpan>, (top, column): (f32, Column), d: f32| {
            if top <= 0. {
                return;
            }
            let mut add = |mut span: ShadowSpan| {
                span.lo += d;
                span.hi += d;
                // Only merge equal weights. Otherwise a short dark building
                // could cast its shadow as far as a taller pale one.
                for old in spans.iter_mut() {
                    if span.alpha == old.alpha && span.lo <= old.hi + 0.05 && span.hi >= old.lo - 0.05 {
                        old.lo = old.lo.min(span.lo);
                        old.hi = old.hi.max(span.hi);
                        return;
                    }
                }
                spans.push(span);
            };
            if let Some(casters) = &columns.weighted {
                casters.visit(column, add);
            } else {
                columns.for_each(column, top, |lo, hi| add(ShadowSpan { lo, hi, alpha: 1. }));
            }
        };

        for m0 in -shift_max..=(min_i + shift_max) {
            if mask.is_some_and(|m| !m[(m0 + self.origin() as isize) as usize]) {
                continue;
            }
            let (s_start, s_end) = ray_step_bounds(m0, slope, maj_len, min_i);
            if s_start >= s_end {
                continue;
            }
            spans.clear();
            let mut prev_maj = 0usize;
            let mut prev_min = 0isize;
            let mut prev_ex = 0.0f64;
            let mut prev_pixel = (0.0, Column::default());
            let mut has_prev = false;

            for step in s_start..s_end {
                let maj = if pos_dir { step } else { maj_len - 1 - step };
                let min_ex = m0 as f64 + step as f64 * slope;
                let min_near = min_ex.round() as isize;
                let d = step as f32 * dh_step;

                // 2D DDA transition: record exact subpixel exit span of `prev` and intermediate corner pixel.
                if has_prev {
                    let d_prev = d - dh_step;
                    if min_near != prev_min {
                        let edge = 0.5 * (prev_min + min_near) as f64;
                        let t_min = ((edge - prev_ex) / (min_ex - prev_ex)).clamp(0.0, 1.0);
                        let (t_first, t_second, mid_pixel) = if t_min < 0.5 {
                            (t_min as f32, 0.5f32, pixel(prev_maj, min_near))
                        } else {
                            (0.5f32, t_min as f32, pixel(maj, prev_min))
                        };
                        cast(&mut spans, prev_pixel, d_prev + t_first * dh_step);
                        cast(&mut spans, mid_pixel, d_prev + t_second * dh_step);
                    } else {
                        cast(&mut spans, prev_pixel, d_prev + 0.5 * dh_step);
                    }
                }

                if !spans.is_empty() {
                    // Preserve insertion order when removing expired intervals.
                    spans.retain(|span| span.hi > d - k + bias);

                    let m_lo = min_ex.floor() as isize;
                    let frac = (min_ex - m_lo as f64) as f32;
                    let index = |minor: isize| {
                        if x_major { minor as usize * bw + maj } else { maj * bw + minor as usize }
                    };
                    if m_lo >= 0 && m_lo + 1 < min_i && frac > 0. && frac < 1. {
                        let i = index(m_lo);
                        let j = index(m_lo + 1);
                        let a = height_buf[i].max(0.) + d;
                        let b = height_buf[j].max(0.) + d;
                        let [left, right] = self.interval_pair(&spans, a, b);
                        shadow[i] += left * (1. - frac);
                        shadow[j] += right * frac;
                    } else {
                        for (m, weight) in [(m_lo, 1. - frac), (m_lo + 1, frac)] {
                            if weight > 0. && m >= 0 && m < min_i {
                                let i = index(m);
                                shadow[i] += self.weighted_coverage(&spans, height_buf[i].max(0.) + d) * weight;
                            }
                        }
                    }
                }

                prev_pixel = pixel(maj, min_near);
                cast(&mut spans, prev_pixel, d);
                prev_maj = maj;
                prev_min = min_near;
                prev_ex = min_ex;
                has_prev = true;
            }
        }
        for s in shadow {
            if *s > 1.0 {
                *s = 1.0;
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ShadowSpan {
    pub(super) lo: f32,
    pub(super) hi: f32,
    pub(super) alpha: f32,
}

impl ShadowSpan {
    pub(super) fn coverage(self, z: f32, drop: f32, scale: f32) -> f32 {
        let depth = (self.hi - z - 0.05).min(z - self.lo + drop);
        (depth * scale).clamp(0., 1.) * self.alpha
    }
}

/// Mixed-opacity columns use one-based links in place of the opaque gap encoding.
/// A cell may contain both a building and an elevated deck.
#[derive(Default)]
pub(super) struct Casters(pub(super) Vec<(ShadowSpan, Column)>);

impl Casters {
    fn visit(&self, mut head: Column, mut f: impl FnMut(ShadowSpan)) {
        while head.0 != 0 {
            let (span, next) = self.0[head.0 as usize - 1];
            f(span);
            head = next;
        }
    }
}

/// The top of each column is the visible roof. Store the other end in one word:
/// a nonnegative f32 base, or an index into the gap pool tagged with the sign bit.
/// Each air gap costs 12 bytes. Single solids need no pool entry.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Column(pub(super) u32);

impl Column {
    const GAP: u32 = 1 << 31;

    pub(super) fn base(z: f32) -> Self {
        Self(z.abs().to_bits())
    }

    fn gap(self) -> Option<usize> {
        (self.0 & Self::GAP != 0).then_some((self.0 & !Self::GAP) as usize)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Gap {
    upper_base: f32,
    lower_top: f32,
    below: Column,
}

pub(super) struct ShadowColumns {
    #[cfg(simd)]
    pub(super) stronger: Option<([f32; 2], Vec<f32>)>,
    pub(super) weighted: Option<Casters>,
    pub(super) heads: Vec<Column>,
    pub(super) gaps: Vec<Gap>,
    free: Column,
}

impl ShadowColumns {
    pub(super) fn new(n: usize) -> Self {
        Self {
            #[cfg(simd)]
            stronger: None,
            weighted: None,
            heads: vec![Column::default(); n],
            gaps: Vec::new(),
            free: Column::default(),
        }
    }

    pub(super) fn for_shadows(n: usize, casts: bool, elevated: bool, mixed: bool) -> Option<Self> {
        if !casts || (!elevated && !mixed) {
            return None;
        }
        let mut columns = Self::new(n);
        if mixed {
            columns.weighted = Some(Casters::default());
        }
        Some(columns)
    }

    pub(super) fn caster(&mut self, idx: usize, top: f32, shape: &FeatureShape, hi: f32) {
        #[cfg(simd)]
        if let Some(([_, high], heights)) = &mut self.stronger {
            if shape.opacity == *high {
                heights[idx] = heights[idx].max(hi);
            }
            return;
        }
        if let Some(casters) = &mut self.weighted {
            if hi > 0. {
                let span = ShadowSpan { lo: shape.base, hi, alpha: shape.opacity };
                casters.0.push((span, self.heads[idx]));
                self.heads[idx] = Column(casters.0.len() as u32);
            }
        } else {
            self.insert(idx, top, shape.base, hi);
        }
    }

    fn gap(&mut self, upper_base: f32, lower_top: f32, below: Column) -> Column {
        let gap = Gap { upper_base, lower_top, below };
        let idx = if let Some(idx) = self.free.gap() {
            self.free = self.gaps[idx].below;
            self.gaps[idx] = gap;
            idx
        } else {
            let idx = self.gaps.len();
            assert!(idx < Column::GAP as usize);
            self.gaps.push(gap);
            idx
        };
        Column(Column::GAP | idx as u32)
    }

    /// Union [lo, hi] with the occupied heights by subtracting it from the air gaps.
    pub(super) fn insert(&mut self, idx: usize, top: f32, lo: f32, hi: f32) {
        if top <= 0.0 {
            self.heads[idx] = Column::base(lo);
            return;
        }
        if hi <= 0.0 {
            return;
        }
        let mut column = self.heads[idx];
        if lo > top {
            self.heads[idx] = self.gap(lo, top, column);
            return;
        }

        let mut parent: Option<usize> = None;
        let replacement = loop {
            let Some(i) = column.gap() else {
                let base = f32::from_bits(column.0);
                break if hi < base { self.gap(base, hi, Column::base(lo)) } else { Column::base(base.min(lo)) };
            };
            let gap = self.gaps[i];
            if lo >= gap.upper_base {
                break column;
            }
            if hi < gap.upper_base {
                if lo > gap.lower_top {
                    // A new deck entirely inside the gap leaves air on both sides.
                    self.gaps[i].upper_base = lo;
                    break self.gap(gap.upper_base, hi, column);
                }
                self.gaps[i].lower_top = gap.lower_top.max(hi);
                parent = Some(i);
            } else if lo > gap.lower_top {
                self.gaps[i].upper_base = lo;
                break column;
            } else {
                // The solid fills this gap completely. Reuse the slot on the next split.
                self.gaps[i].below = self.free;
                self.free = column;
            }
            column = gap.below;
        };
        if let Some(prev) = parent {
            self.gaps[prev].below = replacement;
        } else {
            self.heads[idx] = replacement;
        }
    }

    #[inline]
    pub(super) fn for_each(&self, mut column: Column, mut top: f32, mut visit: impl FnMut(f32, f32)) {
        while let Some(i) = column.gap() {
            let gap = self.gaps[i];
            visit(gap.upper_base, top);
            top = gap.lower_top;
            column = gap.below;
        }
        visit(f32::from_bits(column.0), top);
    }
}

#[cfg(simd)]
#[inline(never)]
fn transpose_f32_simd_into<S: fearless_simd::Simd>(simd: S, src: &[f32], rows: usize, cols: usize, dst: &mut [f32]) {
    use fearless_simd::{f32x4, prelude::*, u64x2};
    let mut y = 0;
    while y + 4 <= rows {
        let mut x = 0;
        while x + 4 <= cols {
            let r0 = f32x4::from_slice(simd, &src[y * cols + x..y * cols + x + 4]);
            let r1 = f32x4::from_slice(simd, &src[(y + 1) * cols + x..(y + 1) * cols + x + 4]);
            let r2 = f32x4::from_slice(simd, &src[(y + 2) * cols + x..(y + 2) * cols + x + 4]);
            let r3 = f32x4::from_slice(simd, &src[(y + 3) * cols + x..(y + 3) * cols + x + 4]);
            let p0 = u64x2::from_bytes(r0.zip_low(r1).to_bytes());
            let p1 = u64x2::from_bytes(r0.zip_high(r1).to_bytes());
            let p2 = u64x2::from_bytes(r2.zip_low(r3).to_bytes());
            let p3 = u64x2::from_bytes(r2.zip_high(r3).to_bytes());
            dst[x * rows + y..x * rows + y + 4]
                .copy_from_slice(&f32x4::from_bytes(p0.zip_low(p2).to_bytes()).to_array());
            dst[(x + 1) * rows + y..(x + 1) * rows + y + 4]
                .copy_from_slice(&f32x4::from_bytes(p0.zip_high(p2).to_bytes()).to_array());
            dst[(x + 2) * rows + y..(x + 2) * rows + y + 4]
                .copy_from_slice(&f32x4::from_bytes(p1.zip_low(p3).to_bytes()).to_array());
            dst[(x + 3) * rows + y..(x + 3) * rows + y + 4]
                .copy_from_slice(&f32x4::from_bytes(p1.zip_high(p3).to_bytes()).to_array());
            x += 4;
        }
        for yy in y..y + 4 {
            for xx in x..cols {
                dst[xx * rows + yy] = src[yy * cols + xx];
            }
        }
        y += 4;
    }
    for yy in y..rows {
        for xx in 0..cols {
            dst[xx * rows + yy] = src[yy * cols + xx];
        }
    }
}

#[cfg(simd)]
pub(super) fn transpose_f32_simd<S: fearless_simd::Simd>(simd: S, src: &[f32], rows: usize, cols: usize) -> Vec<f32> {
    let mut dst = vec![0.0f32; rows * cols];
    transpose_f32_simd_into(simd, src, rows, cols, &mut dst);
    dst
}

#[inline]
pub(super) fn ray_step_bounds(start: isize, slope: f64, steps: usize, limit: isize) -> (usize, usize) {
    if slope.abs() < 1e-9 {
        return if start >= 0 && start < limit { (0, steps) } else { (0, 0) };
    }
    let a = (-0.5 - start as f64) / slope;
    let b = (limit as f64 - 0.5 - start as f64) / slope;
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let s0 = (lo.floor() - 1.0).clamp(0.0, steps as f64) as usize;
    let s1 = (hi.ceil() + 2.0).clamp(0.0, steps as f64) as usize;
    (s0, s1)
}

/// A depth-aware 3x3 tent. A ground pixel never borrows a roof's shadow,
/// and roofs only share shadows within a two metre height difference.
pub(super) fn smooth_shadows_depth_aware(
    mut raw: Vec<f32>,
    height_buf: &[f32],
    bw: usize,
    bh: usize,
    bounds: [usize; 4],
) -> Vec<f32> {
    if bw < 3 || bh < 3 {
        return raw;
    }
    cfg_select! {
        simd => fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
            smooth_rows(simd, &mut raw, height_buf, bw, bh, bounds)),
        _ => smooth_rows_scalar(&mut raw, height_buf, bw, bh, bounds),
    }
    raw
}

#[cfg(simd)]
fn smooth_rows<S: fearless_simd::Simd>(
    simd: S,
    raw: &mut [f32],
    height_buf: &[f32],
    bw: usize,
    bh: usize,
    [x0, y0, x1, y1]: [usize; 4],
) {
    // Delay writeback by one row so all nine taps see unfiltered shadows.
    let mut pending = vec![0.0; x1 - x0];
    let mut next = vec![0.0; x1 - x0];
    for y in y0..y1 {
        let row = y * bw;
        let mut x = x0;
        while x < x1 {
            if x > 0 && y > 0 && y + 1 < bh && x + 4 <= x1.min(bw - 1) {
                let count = (x1.min(bw - 1) - x) / 4 * 4;
                let start = row - bw + x - 1;
                let dst = &mut next[x - x0..x - x0 + count];
                smooth4(simd, &raw[start..], &height_buf[start..], bw, dst);
                x += count;
                continue;
            }
            next[x - x0] = smooth_scalar_pixel(raw, height_buf, bw, bh, x, y);
            x += 1;
        }
        if y > y0 {
            raw[row - bw + x0..row - bw + x1].copy_from_slice(&pending);
        }
        std::mem::swap(&mut pending, &mut next);
    }
    let last = (y1 - 1) * bw;
    raw[last + x0..last + x1].copy_from_slice(&pending);
}

#[cfg(not(simd))]
fn smooth_rows_scalar(raw: &mut [f32], height_buf: &[f32], bw: usize, bh: usize, [x0, y0, x1, y1]: [usize; 4]) {
    let mut pending = vec![0.0; x1 - x0];
    let mut next = vec![0.0; x1 - x0];
    for y in y0..y1 {
        let row = y * bw;
        for x in x0..x1 {
            next[x - x0] = smooth_scalar_pixel(raw, height_buf, bw, bh, x, y);
        }
        if y > y0 {
            raw[row - bw + x0..row - bw + x1].copy_from_slice(&pending);
        }
        std::mem::swap(&mut pending, &mut next);
    }
    let last = (y1 - 1) * bw;
    raw[last + x0..last + x1].copy_from_slice(&pending);
}

#[inline]
fn smooth_scalar_pixel(raw: &[f32], height_buf: &[f32], bw: usize, bh: usize, x: usize, y: usize) -> f32 {
    let i = y * bw + x;
    let h = height_buf[i];
    let mut sum = 0.0;
    let mut acc = 0.0;
    let mut weights = 0.0;
    for ny in y.saturating_sub(1)..=(y + 1).min(bh - 1) {
        for nx in x.saturating_sub(1)..=(x + 1).min(bw - 1) {
            let j = ny * bw + nx;
            sum += raw[j];
            let other = height_buf[j];
            if (h < 0.0) == (other < 0.0) && (h - other).abs() <= 2.0 {
                let weight = if nx == x { 2.0 } else { 1.0 } * if ny == y { 2.0 } else { 1.0 };
                acc += raw[j] * weight;
                weights += weight;
            }
        }
    }
    if sum == 9.0 { 1.0 } else { acc / weights }
}

#[cfg(simd)]
#[inline(always)]
fn smooth4<S: fearless_simd::Simd>(simd: S, raw: &[f32], height: &[f32], w: usize, out: &mut [f32]) {
    use fearless_simd::{f32x4, prelude::*};
    let splat = |v| f32x4::splat(simd, v);
    let zero = splat(0.0);
    for (i, dst) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = i * 4;
        let taps = |src: &[f32]| {
            let row = |pos| {
                let r = &src[pos..pos + 6];
                [0, 1, 2].map(|j| f32x4::from_slice(simd, &r[j..j + 4]))
            };
            [row(x), row(x + w), row(x + 2 * w)]
        };
        // Preserve scalar addition order, including the fully shadowed shortcut.
        let [[a, b, c], [d, e, f], [g, h, i]] = taps(raw);
        let total = a + b + c + d + e + f + g + h + i;
        if total.simd_eq(zero).all_true() {
            *dst = [0.; 4];
            continue;
        }
        let full = total.simd_eq(splat(9.0));
        if full.all_true() {
            *dst = [1.; 4];
            continue;
        }
        let [[aa, bb, cc], [dd, center, ff], [gg, hh, ii]] = taps(height);
        let ground = center.simd_lt(zero);
        let same = |h: f32x4<S>, w| {
            let keep = !(ground ^ h.simd_lt(zero)) & (h - center).abs().simd_le(splat(2.0));
            keep.select(splat(w), zero)
        };
        let (wa, wb, wc, wd) = (same(aa, 1.), same(bb, 2.), same(cc, 1.), same(dd, 2.));
        let (wf, wg, wh, wi) = (same(ff, 2.), same(gg, 1.), same(hh, 2.), same(ii, 1.));
        let weights = wa + wb + wc + wd + splat(4.) + wf + wg + wh + wi;
        let acc = a * wa + b * wb + c * wc + d * wd + e * splat(4.) + f * wf + g * wg + h * wh + i * wi;
        *dst = full.select(splat(1.0), acc / weights).to_array();
    }
}
