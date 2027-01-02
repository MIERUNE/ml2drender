//! Rasterize roofs into heights, owners and the 3 x 3 samples that they cover of each pixel.
use super::*;

pub(super) struct FeatureShape {
    pub(super) faces: std::ops::Range<usize>,
    pub(super) bbox: [f64; 4],
    pub(super) height: f32,
    pub(super) base: f32,
    pub(super) eaves: f32,
    pub(super) opacity: f32,
    pub(super) color: [u8; 3],
    pub(super) roof_shape: RoofShape,
    /// Oriented bounding box frame `(center, axis_u, axis_v, half_u, half_v)` for pitched roofs.
    pub(super) frame: RoofFrame,
    /// Exact radial wedge decomposition of the outer footprint for `pyramidal` and `dome`.
    pub(super) radial: Option<RadialFootprint>,
}

#[derive(Clone, Copy)]
pub(super) struct RoofWindow {
    pub(super) x0: usize,
    pub(super) y0: usize,
    pub(super) x1: usize,
    pub(super) y1: usize,
}

impl RoofWindow {
    pub(super) fn width(self) -> usize {
        self.x1 - self.x0
    }

    pub(super) fn index(self, x: usize, y: usize) -> usize {
        (y - self.y0) * self.width() + (x - self.x0)
    }

    // Return the paired height and material indices. The one-pixel border
    // includes every neighbor of a visible pixel inside the padded image.
    // Bit 4 (0x10) of the 3x3 coverage mask is the pixel center sample, which
    // is set iff `height_buf >= 0.0`.
    pub(super) fn edge_neighbor(
        self,
        i: usize,
        v: usize,
        x: usize,
        stride: usize,
        coverage: &[u16],
        ids: &[u32],
    ) -> (usize, usize) {
        let roof = (coverage[v] & 0x10) != 0;
        let w = self.width();
        for (valid, j, u) in [
            (x > 0, i.wrapping_sub(1), v.wrapping_sub(1)),
            (x + 1 < w, i + 1, v + 1),
            (v >= w, i.wrapping_sub(stride), v.wrapping_sub(w)),
            (v + w < ids.len(), i + stride, v + w),
        ] {
            if valid && ((coverage[u] & 0x10) == 0) == roof && (roof || ids[u] == ids[v]) {
                return (j, u);
            }
        }
        (i, v)
    }
}

#[cfg(simd)]
#[inline(always)]
pub(super) fn mark_pixel_row_simd<S: fearless_simd::Simd>(simd: S, sub: [(usize, usize); 3], cov_row: &mut [u16]) {
    let mut min_a = usize::MAX;
    let mut max_b = 0usize;
    for &(sk, ek) in &sub {
        if sk < ek {
            if sk < min_a {
                min_a = sk;
            }
            if ek > max_b {
                max_b = ek;
            }
        }
    }
    if min_a >= max_b {
        return;
    }
    let lo = min_a / 3;
    let hi = max_b.div_ceil(3);
    let all_nonempty = sub[0].0 < sub[0].1 && sub[1].0 < sub[1].1 && sub[2].0 < sub[2].1;
    let full_lo = if all_nonempty { sub[0].0.max(sub[1].0).max(sub[2].0).div_ceil(3) } else { hi };
    let full_hi = if all_nonempty { sub[0].1.min(sub[1].1).min(sub[2].1) / 3 } else { lo };
    if full_lo < full_hi {
        for x in lo..full_lo {
            cov_row[x] |= pixel_submask(x, sub[0].0, sub[0].1)
                | (pixel_submask(x, sub[1].0, sub[1].1) << 3)
                | (pixel_submask(x, sub[2].0, sub[2].1) << 6);
        }
        cov_row[full_lo..full_hi].fill(0x1ff);
        for x in full_hi..hi {
            cov_row[x] |= pixel_submask(x, sub[0].0, sub[0].1)
                | (pixel_submask(x, sub[1].0, sub[1].1) << 3)
                | (pixel_submask(x, sub[2].0, sub[2].1) << 6);
        }
    } else if hi - lo <= 8 {
        for x in lo..hi {
            cov_row[x] |= pixel_submask(x, sub[0].0, sub[0].1)
                | (pixel_submask(x, sub[1].0, sub[1].1) << 3)
                | (pixel_submask(x, sub[2].0, sub[2].1) << 6);
        }
    } else {
        for (k, &(sk, ek)) in sub.iter().enumerate() {
            if sk < ek {
                mark_run_simd(simd, sk, ek, 3 * k, cov_row);
            }
        }
    }
}

#[cfg(not(simd))]
#[inline(always)]
pub(super) fn mark_pixel_row_scalar(sub: [(usize, usize); 3], cov_row: &mut [u16]) {
    let mut min_a = usize::MAX;
    let mut max_b = 0usize;
    for &(sk, ek) in &sub {
        if sk < ek {
            if sk < min_a {
                min_a = sk;
            }
            if ek > max_b {
                max_b = ek;
            }
        }
    }
    if min_a >= max_b {
        return;
    }
    let lo = min_a / 3;
    let hi = max_b.div_ceil(3);
    let all_nonempty = sub[0].0 < sub[0].1 && sub[1].0 < sub[1].1 && sub[2].0 < sub[2].1;
    let full_lo = if all_nonempty { sub[0].0.max(sub[1].0).max(sub[2].0).div_ceil(3) } else { hi };
    let full_hi = if all_nonempty { sub[0].1.min(sub[1].1).min(sub[2].1) / 3 } else { lo };
    if full_lo < full_hi {
        for x in lo..full_lo {
            cov_row[x] |= pixel_submask(x, sub[0].0, sub[0].1)
                | (pixel_submask(x, sub[1].0, sub[1].1) << 3)
                | (pixel_submask(x, sub[2].0, sub[2].1) << 6);
        }
        cov_row[full_lo..full_hi].fill(0x1ff);
        for x in full_hi..hi {
            cov_row[x] |= pixel_submask(x, sub[0].0, sub[0].1)
                | (pixel_submask(x, sub[1].0, sub[1].1) << 3)
                | (pixel_submask(x, sub[2].0, sub[2].1) << 6);
        }
    } else if hi - lo <= 8 {
        for x in lo..hi {
            cov_row[x] |= pixel_submask(x, sub[0].0, sub[0].1)
                | (pixel_submask(x, sub[1].0, sub[1].1) << 3)
                | (pixel_submask(x, sub[2].0, sub[2].1) << 6);
        }
    } else {
        for (k, &(sk, ek)) in sub.iter().enumerate() {
            if sk < ek {
                mark_run(sk, ek, 3 * k, cov_row);
            }
        }
    }
}

// Each run is one of three subrows. The two ends can cover part of
// a pixel, all samples between them form a contiguous strip.
#[cfg(any(test, not(simd)))]
#[inline]
pub(super) fn mark_run(start: usize, end: usize, shift: usize, masks: &mut [u16]) {
    let first = start / 3;
    let last = (end - 1) / 3;
    let left = 7u16 << (start % 3) & 7;
    let right = 7u16 >> (2 - (end - 1) % 3);
    if first == last {
        masks[first] |= (left & right) << shift;
    } else {
        masks[first] |= left << shift;
        masks[last] |= right << shift;
        let middle = &mut masks[first + 1..last];
        let bits = 7 << shift;
        #[cfg(simd)]
        let middle = {
            let (groups, tail) = middle.as_chunks_mut::<8>();
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => mark_groups(simd, groups, bits));
            tail
        };
        for m in middle {
            *m |= bits;
        }
    }
}

#[cfg(simd)]
#[inline]
fn mark_run_simd<S: fearless_simd::Simd>(simd: S, start: usize, end: usize, shift: usize, masks: &mut [u16]) {
    let first = start / 3;
    let last = (end - 1) / 3;
    let left = 7u16 << (start % 3) & 7;
    let right = 7u16 >> (2 - (end - 1) % 3);
    if first == last {
        masks[first] |= (left & right) << shift;
    } else {
        masks[first] |= left << shift;
        masks[last] |= right << shift;
        let middle = &mut masks[first + 1..last];
        let bits = 7 << shift;
        let (groups, tail) = middle.as_chunks_mut::<8>();
        mark_groups(simd, groups, bits);
        for m in tail {
            *m |= bits;
        }
    }
}

#[cfg(simd)]
#[inline(always)]
fn mark_groups<S: fearless_simd::Simd>(simd: S, groups: &mut [[u16; 8]], bits: u16) {
    use fearless_simd::{prelude::*, u16x8};
    let bits = u16x8::splat(simd, bits);
    for group in groups {
        *group = (u16x8::from_slice(simd, group) | bits).to_array();
    }
}

// A subrow that misses the center can still own the edge color. In the
// common cases four adjacent samples either all have centers already or
// all start a new silhouette. Only overlapping fringes need height lookups.
#[cfg(any(test, not(simd)))]
#[inline]
pub(super) fn fringe_owners(owners: &mut [u32], heights: &[f32], masks: &[u16], shapes: &[FeatureShape], id: u32) {
    cfg_select! {
        simd => fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
            fringe_owners_simd(simd, owners, heights, masks, shapes, id)),
        _ => {
            for ((owner, &height), &mask) in owners.iter_mut().zip(heights).zip(masks) {
                if height < 0.0 && (mask == 0 || shapes[id as usize].height >= shapes[*owner as usize].height) {
                    *owner = id;
                }
            }
        }
    }
}

#[cfg(simd)]
fn fringe_owners_simd<S: fearless_simd::Simd>(
    simd: S,
    owners: &mut [u32],
    heights: &[f32],
    masks: &[u16],
    shapes: &[FeatureShape],
    id: u32,
) {
    use fearless_simd::{f32x4, prelude::*, u32x4};
    let update = |owner: &mut u32, height: f32, mask: u16| {
        if height < 0.0 && (mask == 0 || shapes[id as usize].height >= shapes[*owner as usize].height) {
            *owner = id;
        }
    };
    let (groups, owners) = owners.as_chunks_mut::<4>();
    let (z, heights) = heights.as_chunks::<4>();
    let (coverage, masks) = masks.as_chunks::<4>();
    let new = u32x4::splat(simd, id);
    let zero = f32x4::splat(simd, 0.);
    for ((dst, h), mask) in groups.iter_mut().zip(z).zip(coverage) {
        let edge = f32x4::from_slice(simd, h).simd_lt(zero);
        if !edge.any_true() {
            continue;
        }
        if *mask == [0; 4] {
            *dst = edge.select(new, u32x4::from_slice(simd, dst)).to_array();
        } else {
            for i in 0..4 {
                update(&mut dst[i], h[i], mask[i]);
            }
        }
    }
    for ((owner, &height), &mask) in owners.iter_mut().zip(heights).zip(masks) {
        update(owner, height, mask);
    }
}

/// Flat, grounded roofs need just a height and material per center sample.
/// Equal heights keep the last material.
#[cfg(simd)]
#[inline(always)]
fn flat_centers<S: fearless_simd::Simd>(simd: S, heights: &mut [f32], owners: &mut [u32], z: f32, id: u32) {
    use fearless_simd::{f32x4, prelude::*, u32x4};
    let z = f32x4::splat(simd, z);
    let id = u32x4::splat(simd, id);
    for (h, owner) in heights.as_chunks_mut::<4>().0.iter_mut().zip(owners.as_chunks_mut::<4>().0) {
        let old = f32x4::from_slice(simd, h);
        let keep = z.simd_ge(old);
        *h = keep.select(z, old).to_array();
        *owner = keep.select(id, u32x4::from_slice(simd, owner)).to_array();
    }
}

#[inline]
fn raise_span<#[cfg(simd)] S: fearless_simd::Simd>(#[cfg(simd)] simd: S, slice: &mut [f32], height: f32) {
    #[cfg(simd)]
    let slice = {
        use fearless_simd::{f32x4, prelude::*};
        let (chunks, tail) = slice.as_chunks_mut::<4>();
        let z = f32x4::splat(simd, height);
        for c in chunks {
            *c = z.max_precise(f32x4::from_slice(simd, c)).to_array();
        }
        tail
    };
    for h in slice {
        if height > *h {
            *h = height;
        }
    }
}

#[expect(clippy::too_many_arguments)]
pub(super) fn rasterize_roof<#[cfg(simd)] S: fearless_simd::Simd>(
    #[cfg(simd)] simd: S,
    shapes: &[FeatureShape],
    faces: &[RoofFace],
    window: RoofWindow,
    ao_win: RoofWindow,
    ao_strength: f32,
    ao_code: u8,
    m_per_px: f64,
    (origin_x, origin_y, bw, bh): (f64, f64, usize, usize),
    height_buf: &mut [f32],
    mut columns: Option<&mut ShadowColumns>,
    ao_emitter: &mut AoEmitter,
    slopes: &mut Slopes,
    roof_ids: &mut [u32],
    coverage: &mut [u16],
    id: u32,
) {
    let shape = &shapes[id as usize];
    let flat = shape.roof_shape == RoofShape::Flat || shape.height <= shape.eaves + 1e-4;
    let rise = shape.height - shape.eaves;
    let frame = shape.frame;
    let track_ao = !ao_emitter.is_empty() && ao_strength > 0.0;
    let in_window = shape.bbox[2] > origin_x + window.x0 as f64
        && shape.bbox[0] < origin_x + window.x1 as f64
        && shape.bbox[3] > origin_y + window.y0 as f64
        && shape.bbox[1] < origin_y + window.y1 as f64;

    if !in_window {
        // Padding-only caster (and perspective shadow-field strips): no coverage/material/normals
        // needed, so rasterize at 1x resolution with banded scan conversion and SIMD row fills.
        let clip = [0, 0, bw, bh];
        let project = |p: [f64; 2]| [bw as f64 - (p[0] - origin_x), p[1] - origin_y];
        let shape_height = shape.height;
        let mut run = |y: usize, left: usize, right: usize| {
            let (x0, x1) = (bw - right, bw - left);
            let row = y * bw;
            if track_ao && (ao_win.y0..ao_win.y1).contains(&y) {
                let ax0 = x0.max(ao_win.x0);
                let ax1 = x1.min(ao_win.x1);
                if ax0 < ax1 {
                    let ai = ao_win.index(ax0, y);
                    cfg_select! {
                        simd => ao_emitter.write_run_simd(simd, ai, ax1 - ax0, ao_strength, ao_code),
                        _ => ao_emitter.write_run_scalar(ai, ax1 - ax0, ao_strength, ao_code),
                    }
                }
            }
            if flat && columns.is_none() {
                raise_span(
                    #[cfg(simd)]
                    simd,
                    &mut height_buf[row + x0..row + x1],
                    shape_height,
                );
                return;
            }
            for x in x0..x1 {
                let idx = row + x;
                let z = if flat {
                    shape_height
                } else {
                    eval_pitched_roof(
                        shape.roof_shape,
                        frame,
                        shape.radial.as_ref(),
                        [x as f64 + 0.5 + origin_x, y as f64 + 0.5 + origin_y],
                        shape.eaves,
                        rise,
                        m_per_px,
                    )
                    .0
                };
                if let Some(cols) = columns.as_deref_mut() {
                    cols.caster(idx, height_buf[idx], shape, z);
                }
                if z >= height_buf[idx] {
                    height_buf[idx] = z;
                }
            }
        };
        for &face in faces {
            match face {
                RoofFace::Triangle(t) => {
                    if let Some(setup) = raster::Setup::new(clip, t.map(project)) {
                        setup.runs_banded(&mut run);
                    }
                }
                RoofFace::Quad(q) => {
                    if let Some(setup) = raster::Setup::quad(clip, q.map(project)) {
                        setup.runs_banded(&mut run);
                    }
                }
            }
        }
        return;
    }

    #[cfg(simd)]
    rasterize_roof_simd(
        simd,
        shapes,
        faces,
        window,
        ao_win,
        ao_strength,
        ao_code,
        m_per_px,
        (origin_x, origin_y, bw, bh),
        height_buf,
        columns,
        ao_emitter,
        slopes,
        roof_ids,
        coverage,
        id,
    );
    #[cfg(not(simd))]
    rasterize_roof_scalar(
        shapes,
        faces,
        window,
        ao_win,
        ao_strength,
        ao_code,
        m_per_px,
        (origin_x, origin_y, bw, bh),
        height_buf,
        columns,
        ao_emitter,
        slopes,
        roof_ids,
        coverage,
        id,
    );
}

#[inline]
fn pixel_submask(px: usize, a: usize, b: usize) -> u16 {
    let s = 3 * px;
    let lo = a.max(s);
    let hi = b.min(s + 3);
    if lo < hi { (7u16 << (lo - s)) & (7u16 >> (s + 3 - hi)) } else { 0 }
}

#[cfg(simd)]
#[expect(clippy::too_many_arguments)]
fn rasterize_roof_simd<S: fearless_simd::Simd>(
    simd: S,
    shapes: &[FeatureShape],
    faces: &[RoofFace],
    window: RoofWindow,
    ao_win: RoofWindow,
    ao_strength: f32,
    ao_code: u8,
    m_per_px: f64,
    (origin_x, origin_y, bw, bh): (f64, f64, usize, usize),
    height_buf: &mut [f32],
    mut columns: Option<&mut ShadowColumns>,
    ao_emitter: &mut AoEmitter,
    slopes: &mut Slopes,
    roof_ids: &mut [u32],
    coverage: &mut [u16],
    id: u32,
) {
    let shape = &shapes[id as usize];
    let flat = shape.roof_shape == RoofShape::Flat || shape.height <= shape.eaves + 1e-4;
    let rise = shape.height - shape.eaves;
    let frame = shape.frame;
    let track_ao = !ao_emitter.is_empty() && ao_strength > 0.0;
    let win_w = window.width();
    let wx0_3 = 3 * window.x0;
    let wx1_3 = 3 * window.x1;
    let shape_height = shape.height;

    let mut flush_row = |y: usize, sub: [(usize, usize); 3]| {
        let row = y * bw;
        let (s1, e1) = sub[1];
        let (c_lo, c_hi) = if s1 < e1 { ((s1 + 1) / 3, (e1 + 1) / 3) } else { (0, 0) };
        let visible_y = (window.y0..window.y1).contains(&y);

        // 1. Update silhouette ownership and 3x3 subpixel coverage once per pixel row.
        if visible_y {
            let mut a = [0usize; 3];
            let mut b = [0usize; 3];
            let mut min_a = usize::MAX;
            let mut max_b = 0usize;
            for k in 0..3 {
                let (sk, ek) = sub[k];
                if sk < ek {
                    let ak = sk.max(wx0_3);
                    let bk = ek.min(wx1_3);
                    if ak < bk {
                        a[k] = ak;
                        b[k] = bk;
                        if ak < min_a {
                            min_a = ak;
                        }
                        if bk > max_b {
                            max_b = bk;
                        }
                    }
                }
            }
            if min_a < max_b {
                let lo = min_a / 3;
                let hi = max_b.div_ceil(3);
                let base = window.index(window.x0, y);
                let mut fringe = |xs: std::ops::Range<usize>| {
                    let len = xs.end - xs.start;
                    let range = base + (xs.start - window.x0)..base + (xs.end - window.x0);
                    if len < 4 {
                        for ((owner, &height), &mask) in roof_ids[range.clone()]
                            .iter_mut()
                            .zip(&height_buf[row + xs.start..row + xs.end])
                            .zip(&coverage[range])
                        {
                            if height < 0.0 && (mask == 0 || shape_height >= shapes[*owner as usize].height) {
                                *owner = id;
                            }
                        }
                    } else {
                        fringe_owners_simd(
                            simd,
                            &mut roof_ids[range.clone()],
                            &height_buf[row + xs.start..row + xs.end],
                            &coverage[range],
                            shapes,
                            id,
                        );
                    }
                };
                // Pixels whose center is covered by this face have `z >= 0 > -1`, so the center
                // pass below unconditionally wins ownership over any empty-center fringe write.
                if c_lo < c_hi {
                    let cm_lo = c_lo.clamp(lo, hi);
                    let cm_hi = c_hi.clamp(lo, hi);
                    if lo < cm_lo {
                        fringe(lo..cm_lo);
                    }
                    if cm_hi < hi {
                        fringe(cm_hi..hi);
                    }
                } else {
                    fringe(lo..hi);
                }

                // Combine the 3 subrow masks in one pass: interior pixels fill 0x1ff directly.
                let all_nonempty = a[0] < b[0] && a[1] < b[1] && a[2] < b[2];
                let full_lo = if all_nonempty { a[0].max(a[1]).max(a[2]).div_ceil(3) } else { hi };
                let full_hi = if all_nonempty { b[0].min(b[1]).min(b[2]) / 3 } else { lo };
                let cov_row = &mut coverage[base..base + win_w];
                if full_lo < full_hi {
                    for x in lo..full_lo {
                        cov_row[x - window.x0] |= pixel_submask(x, a[0], b[0])
                            | (pixel_submask(x, a[1], b[1]) << 3)
                            | (pixel_submask(x, a[2], b[2]) << 6);
                    }
                    cov_row[full_lo - window.x0..full_hi - window.x0].fill(0x1ff);
                    for x in full_hi..hi {
                        cov_row[x - window.x0] |= pixel_submask(x, a[0], b[0])
                            | (pixel_submask(x, a[1], b[1]) << 3)
                            | (pixel_submask(x, a[2], b[2]) << 6);
                    }
                } else if hi - lo <= 8 {
                    for x in lo..hi {
                        cov_row[x - window.x0] |= pixel_submask(x, a[0], b[0])
                            | (pixel_submask(x, a[1], b[1]) << 3)
                            | (pixel_submask(x, a[2], b[2]) << 6);
                    }
                } else {
                    for k in 0..3 {
                        if a[k] < b[k] {
                            mark_run_simd(simd, a[k] - wx0_3, b[k] - wx0_3, 3 * k, cov_row);
                        }
                    }
                }
            }
        }

        // 2. Center sample height, shadow column, AO emitter, and material ownership.
        if c_lo >= c_hi {
            return;
        }
        // Update AO emitters once across the contiguous covered run in `ao_win`.
        if track_ao && (ao_win.y0..ao_win.y1).contains(&y) {
            let ax0 = c_lo.max(ao_win.x0);
            let ax1 = c_hi.min(ao_win.x1);
            if ax0 < ax1 {
                ao_emitter.write_run_simd(simd, ao_win.index(ax0, y), ax1 - ax0, ao_strength, ao_code);
            }
        }
        if flat && slopes.is_empty() && visible_y && !columns.as_ref().is_some_and(|c| c.weighted.is_some()) {
            let win_lo = c_lo.max(window.x0);
            let win_hi = c_hi.min(window.x1);
            // A lower roof can still be the highest caster of the stronger opacity.
            // Update this plane independently of the visible material, including the padding.
            if let Some(([_, high], stronger)) = columns.as_deref_mut().and_then(|c| c.stronger.as_mut())
                && shape.opacity == *high
            {
                raise_span(simd, &mut stronger[row + c_lo..row + c_hi], shape_height);
            }
            if let Some(cols) = columns.as_deref_mut().filter(|c| c.stronger.is_none()) {
                if win_lo < win_hi {
                    let count = (win_hi - win_lo) / 4 * 4;
                    let mut x = win_lo;
                    let end = win_lo + count;
                    while x < end {
                        let i = row + x;
                        let vi = window.index(x, y);
                        if shape.base == 0.0 && cols.heads[i..i + 4] == [Column::default(); 4] {
                            flat_centers(simd, &mut height_buf[i..i + 4], &mut roof_ids[vi..vi + 4], shape_height, id);
                        } else if shape.base > 0.0
                            && height_buf[i] <= 0.0
                            && height_buf[i + 1] <= 0.0
                            && height_buf[i + 2] <= 0.0
                            && height_buf[i + 3] <= 0.0
                        {
                            cols.heads[i..i + 4].fill(Column::base(shape.base));
                            height_buf[i..i + 4].fill(shape_height);
                            roof_ids[vi..vi + 4].fill(id);
                        } else {
                            for dx in 0..4 {
                                let idx = i + dx;
                                cols.insert(idx, height_buf[idx], shape.base, shape_height);
                                if shape_height >= height_buf[idx] {
                                    height_buf[idx] = shape_height;
                                    roof_ids[vi + dx] = id;
                                }
                            }
                        }
                        x += 4;
                    }
                    for xs in [c_lo..win_lo, end..c_hi] {
                        for x in xs {
                            let idx = row + x;
                            cols.insert(idx, height_buf[idx], shape.base, shape_height);
                            if shape_height >= height_buf[idx] {
                                height_buf[idx] = shape_height;
                                if (window.x0..window.x1).contains(&x) {
                                    roof_ids[window.index(x, y)] = id;
                                }
                            }
                        }
                    }
                } else {
                    for x in c_lo..c_hi {
                        let idx = row + x;
                        cols.insert(idx, height_buf[idx], shape.base, shape_height);
                        if shape_height >= height_buf[idx] {
                            height_buf[idx] = shape_height;
                        }
                    }
                }
            } else if win_lo < win_hi {
                // Fast grounded flat path: 4-wide SIMD inside `window`, tight branch-free tails.
                let count = (win_hi - win_lo) / 4 * 4;
                if count > 0 {
                    let i = row + win_lo;
                    let vi = window.index(win_lo, y);
                    flat_centers(simd, &mut height_buf[i..i + count], &mut roof_ids[vi..vi + count], shape_height, id);
                }
                let tail_start = win_lo + count;
                if tail_start < win_hi {
                    let vi_base = window.index(tail_start, y);
                    for (dx, x) in (tail_start..win_hi).enumerate() {
                        let h = &mut height_buf[row + x];
                        if shape_height >= *h {
                            *h = shape_height;
                            roof_ids[vi_base + dx] = id;
                        }
                    }
                }
                for x in c_lo..win_lo {
                    let h = &mut height_buf[row + x];
                    if shape_height >= *h {
                        *h = shape_height;
                    }
                }
                for x in win_hi..c_hi {
                    let h = &mut height_buf[row + x];
                    if shape_height >= *h {
                        *h = shape_height;
                    }
                }
            } else {
                for x in c_lo..c_hi {
                    let h = &mut height_buf[row + x];
                    if shape_height >= *h {
                        *h = shape_height;
                    }
                }
            }
            return;
        }
        for x in c_lo..c_hi {
            let idx = row + x;
            let (z, normal) = if flat {
                (shape_height, [0.0f32, 0.0, 1.0])
            } else {
                eval_pitched_roof(
                    shape.roof_shape,
                    frame,
                    shape.radial.as_ref(),
                    [x as f64 + 0.5 + origin_x, y as f64 + 0.5 + origin_y],
                    shape.eaves,
                    rise,
                    m_per_px,
                )
            };
            if let Some(cols) = columns.as_deref_mut() {
                cols.caster(idx, height_buf[idx], shape, z);
            }
            if z >= height_buf[idx] {
                height_buf[idx] = z;
                if visible_y && (window.x0..window.x1).contains(&x) {
                    let vi = window.index(x, y);
                    slopes.set(vi, normal);
                    roof_ids[vi] = id;
                }
            }
        }
    };

    for face in faces {
        face.pixel_rows((origin_x, origin_y, bw, bh), &mut flush_row);
    }
}

#[cfg(not(simd))]
#[expect(clippy::too_many_arguments)]
fn rasterize_roof_scalar(
    shapes: &[FeatureShape],
    faces: &[RoofFace],
    window: RoofWindow,
    ao_win: RoofWindow,
    ao_strength: f32,
    ao_code: u8,
    m_per_px: f64,
    (origin_x, origin_y, bw, bh): (f64, f64, usize, usize),
    height_buf: &mut [f32],
    mut columns: Option<&mut ShadowColumns>,
    ao_emitter: &mut AoEmitter,
    slopes: &mut Slopes,
    roof_ids: &mut [u32],
    coverage: &mut [u16],
    id: u32,
) {
    let shape = &shapes[id as usize];
    let flat = shape.roof_shape == RoofShape::Flat || shape.height <= shape.eaves + 1e-4;
    let rise = shape.height - shape.eaves;
    let frame = shape.frame;
    let track_ao = !ao_emitter.is_empty() && ao_strength > 0.0;
    let win_w = window.width();
    let wx0_3 = 3 * window.x0;
    let wx1_3 = 3 * window.x1;

    let mut flush_row = |y: usize, sub: [(usize, usize); 3]| {
        let row = y * bw;
        let (s1, e1) = sub[1];
        let (c_lo, c_hi) = if s1 < e1 { ((s1 + 1) / 3, (e1 + 1) / 3) } else { (0, 0) };
        let visible_y = (window.y0..window.y1).contains(&y);

        if visible_y {
            let mut a = [0usize; 3];
            let mut b = [0usize; 3];
            let mut min_a = usize::MAX;
            let mut max_b = 0usize;
            for k in 0..3 {
                let (sk, ek) = sub[k];
                if sk < ek {
                    let ak = sk.max(wx0_3);
                    let bk = ek.min(wx1_3);
                    if ak < bk {
                        a[k] = ak;
                        b[k] = bk;
                        if ak < min_a {
                            min_a = ak;
                        }
                        if bk > max_b {
                            max_b = bk;
                        }
                    }
                }
            }
            if min_a < max_b {
                let lo = min_a / 3;
                let hi = max_b.div_ceil(3);
                let base = window.index(window.x0, y);
                let mut fringe = |xs: std::ops::Range<usize>| {
                    let range = base + (xs.start - window.x0)..base + (xs.end - window.x0);
                    fringe_owners(
                        &mut roof_ids[range.clone()],
                        &height_buf[row + xs.start..row + xs.end],
                        &coverage[range],
                        shapes,
                        id,
                    );
                };
                if c_lo < c_hi {
                    let cm_lo = c_lo.clamp(lo, hi);
                    let cm_hi = c_hi.clamp(lo, hi);
                    if lo < cm_lo {
                        fringe(lo..cm_lo);
                    }
                    if cm_hi < hi {
                        fringe(cm_hi..hi);
                    }
                } else {
                    fringe(lo..hi);
                }
                let all_nonempty = a[0] < b[0] && a[1] < b[1] && a[2] < b[2];
                let full_lo = if all_nonempty { a[0].max(a[1]).max(a[2]).div_ceil(3) } else { hi };
                let full_hi = if all_nonempty { b[0].min(b[1]).min(b[2]) / 3 } else { lo };
                let cov_row = &mut coverage[base..base + win_w];
                if full_lo < full_hi {
                    for x in lo..full_lo {
                        cov_row[x - window.x0] |= pixel_submask(x, a[0], b[0])
                            | (pixel_submask(x, a[1], b[1]) << 3)
                            | (pixel_submask(x, a[2], b[2]) << 6);
                    }
                    cov_row[full_lo - window.x0..full_hi - window.x0].fill(0x1ff);
                    for x in full_hi..hi {
                        cov_row[x - window.x0] |= pixel_submask(x, a[0], b[0])
                            | (pixel_submask(x, a[1], b[1]) << 3)
                            | (pixel_submask(x, a[2], b[2]) << 6);
                    }
                } else if hi - lo <= 8 {
                    for x in lo..hi {
                        cov_row[x - window.x0] |= pixel_submask(x, a[0], b[0])
                            | (pixel_submask(x, a[1], b[1]) << 3)
                            | (pixel_submask(x, a[2], b[2]) << 6);
                    }
                } else {
                    for k in 0..3 {
                        if a[k] < b[k] {
                            mark_run(a[k] - wx0_3, b[k] - wx0_3, 3 * k, cov_row);
                        }
                    }
                }
            }
        }

        if c_lo >= c_hi {
            return;
        }
        if track_ao && (ao_win.y0..ao_win.y1).contains(&y) {
            let ax0 = c_lo.max(ao_win.x0);
            let ax1 = c_hi.min(ao_win.x1);
            if ax0 < ax1 {
                ao_emitter.write_run_scalar(ao_win.index(ax0, y), ax1 - ax0, ao_strength, ao_code);
            }
        }
        for x in c_lo..c_hi {
            let idx = row + x;
            let (z, normal) = if flat {
                (shape.height, [0.0f32, 0.0, 1.0])
            } else {
                eval_pitched_roof(
                    shape.roof_shape,
                    frame,
                    shape.radial.as_ref(),
                    [x as f64 + 0.5 + origin_x, y as f64 + 0.5 + origin_y],
                    shape.eaves,
                    rise,
                    m_per_px,
                )
            };
            if let Some(cols) = columns.as_deref_mut() {
                cols.caster(idx, height_buf[idx], shape, z);
            }
            if z >= height_buf[idx] {
                height_buf[idx] = z;
                if visible_y && (window.x0..window.x1).contains(&x) {
                    let vi = window.index(x, y);
                    slopes.set(vi, normal);
                    roof_ids[vi] = id;
                }
            }
        }
    };

    for face in faces {
        face.pixel_rows((origin_x, origin_y, bw, bh), &mut flush_row);
    }
}
