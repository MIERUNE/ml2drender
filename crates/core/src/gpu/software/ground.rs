//! Lay a picture of the map on the ground that a perspective camera shows.
//!
//! The triangles of the ground only leave their depth. Every pixel then looks up the map once, however many triangles
//! cover it, and these are so small that the work of each would count.
use super::{Camera, Map, Pixel, Strip, sample};
use crate::render::raster::for_each_run_in;

/// Pixels at a time.
const RUN: usize = 64;

/// The ground as far as it has been drawn.
pub(super) struct Ground {
    strip: Strip,
    /// The inverse of the distance from the camera, which is 1 in the center of the view. Zero without ground.
    near: Vec<f32>,
    /// The light times that, if it counts.
    light: Vec<f32>,
}

impl Ground {
    pub(super) fn new(strip: Strip, lit: bool) -> Self {
        let n = strip.len();
        Self { strip, near: vec![0.; n], light: vec![0.; if lit { n } else { 0 }] }
    }

    /// A triangle of `Camera::ground_vertices`.
    pub(super) fn add(&mut self, tri: [[u32; 4]; 3]) {
        self.add_lit(tri.map(|v| v.map(f32::from_bits)));
    }

    /// The same with the places, the depths and the light of its corners.
    pub(super) fn add_lit(&mut self, tri: [[f32; 4]; 3]) {
        let v = tri.map(|v| v.map(f64::from));
        let p = v.map(|[x, y, ..]| [x, y]);
        let [ax, ay] = [p[1][0] - p[0][0], p[1][1] - p[0][1]];
        let [bx, by] = [p[2][0] - p[0][0], p[2][1] - p[0][1]];
        let area = ax * by - ay * bx;
        // Both are linear on the screen.
        let along = |values: [f64; 3]| {
            let (a, b) = (values[1] - values[0], values[2] - values[0]);
            [values[0], (a * by - b * ay) / area, (b * ax - a * bx) / area]
        };
        let near = v.map(|[_, _, z, _]| (1. - z) / Camera::NEAR);
        let [n0, nx, ny] = along(near);
        let lit = !self.light.is_empty();
        let [l0, lx, ly] = if lit { along([0, 1, 2].map(|i| v[i][3] * near[i])) } else { [0.; 3] };
        let strip = self.strip;
        for_each_run_in(strip.clip(), p, |y, x0, x1| {
            let row = strip.start(y) + x0..strip.start(y) + x1;
            let (dx, dy) = (x0 as f64 + 0.5 - p[0][0], y as f64 + 0.5 - p[0][1]);
            let (n, step) = ((n0 + nx * dx + ny * dy) as f32, nx as f32);
            if !lit {
                let slice = &mut self.near[row];
                #[cfg(simd)]
                let start = {
                    let (chunks, _) = slice.as_chunks_mut::<4>();
                    if !chunks.is_empty() {
                        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                            use fearless_simd::{f32x4, prelude::*};
                            let lanes = f32x4::from_slice(simd, &[0., 1., 2., 3.]);
                            let base_v = f32x4::splat(simd, n);
                            let step_v = f32x4::splat(simd, step);
                            let step4 = f32x4::splat(simd, 4.);
                            let mut idx = lanes;
                            for chunk in chunks.iter_mut() {
                                let cur = f32x4::from_slice(simd, chunk);
                                let cand = base_v + step_v * idx;
                                *chunk = cur.max_precise(cand).to_array();
                                idx += step4;
                            }
                        });
                    }
                    chunks.len() * 4
                };
                #[cfg(not(simd))]
                let start = 0;
                for (i, near) in slice[start..].iter_mut().enumerate() {
                    *near = near.max(n + step * (start + i) as f32);
                }
                return;
            }
            let (l, turn) = ((l0 + lx * dx + ly * dy) as f32, lx as f32);
            let near_slice = &mut self.near[row.clone()];
            let light_slice = &mut self.light[row];
            #[cfg(simd)]
            let start = {
                let (n_chunks, _) = near_slice.as_chunks_mut::<4>();
                let (l_chunks, _) = light_slice.as_chunks_mut::<4>();
                if !n_chunks.is_empty() {
                    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                        use fearless_simd::{f32x4, prelude::*};
                        let lanes = f32x4::from_slice(simd, &[0., 1., 2., 3.]);
                        let n_base = f32x4::splat(simd, n);
                        let n_step = f32x4::splat(simd, step);
                        let l_base = f32x4::splat(simd, l);
                        let l_step = f32x4::splat(simd, turn);
                        let step4 = f32x4::splat(simd, 4.);
                        let mut idx = lanes;
                        for (nc, lc) in n_chunks.iter_mut().zip(l_chunks.iter_mut()) {
                            let cur_n = f32x4::from_slice(simd, nc);
                            let cand_n = n_base + n_step * idx;
                            let closer = cand_n.simd_gt(cur_n);
                            let cur_l = f32x4::from_slice(simd, lc);
                            let cand_l = l_base + l_step * idx;
                            *nc = closer.select(cand_n, cur_n).to_array();
                            *lc = closer.select(cand_l, cur_l).to_array();
                            idx += step4;
                        }
                    });
                }
                n_chunks.len() * 4
            };
            #[cfg(not(simd))]
            let start = 0;
            for (i, (near, light)) in near_slice[start..].iter_mut().zip(&mut light_slice[start..]).enumerate() {
                let k = (start + i) as f32;
                let n = n + step * k;
                if n > *near {
                    (*near, *light) = (n, l + turn * k);
                }
            }
        });
    }

    /// Put the picture on it, and return the depth of the ground. `rows` gives the places of a row in the picture from
    /// its y. Where the picture does not reach, the ground is `bare`, or there is none. `strength` is that of the light.
    pub(super) fn paint<P: Places>(
        mut self,
        rows: impl Fn(f64) -> P,
        map: Map,
        bare: Option<Pixel>,
        strength: f64,
        output: &mut [Pixel],
    ) -> Vec<f32> {
        let w = self.strip.w;
        let mut at = [[0f32; RUN]; 2];
        for y in self.strip.top..self.strip.bottom {
            let row = rows(y as f64 + 0.5);
            for x in (0..w).step_by(RUN) {
                let n = RUN.min(w - x);
                let run = self.strip.start(y) + x..self.strip.start(y) + x + n;
                let near = &mut self.near[run.clone()];
                if near.iter().all(|n| *n <= 0.) {
                    near.fill(f32::INFINITY);
                    continue;
                }
                row.places(x, near, &mut at);
                let out = &mut output[run.clone()];
                #[cfg(simd)]
                paint_look_up_simd(map, bare, near, &at, out);
                #[cfg(not(simd))]
                for (i, out) in out.iter_mut().enumerate() {
                    if near[i] > 0. {
                        paint_one(map, bare, &mut near[i], [at[0][i], at[1][i]], out);
                    }
                }
                if !self.light.is_empty() {
                    let lights = &self.light[run];
                    #[cfg(simd)]
                    let start = {
                        let (o_chunks, _) = out.as_chunks_mut::<4>();
                        let (n_chunks, _) = near.as_chunks::<4>();
                        let (l_chunks, _) = lights.as_chunks::<4>();
                        if !o_chunks.is_empty() {
                            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                                use fearless_simd::{f32x4, i32x4, prelude::*, u32x4};
                                let zero = f32x4::splat(simd, 0.);
                                let one = f32x4::splat(simd, 1.);
                                let half = f32x4::splat(simd, 0.5);
                                let str_v = f32x4::splat(simd, strength as f32);
                                let mask255 = u32x4::splat(simd, 255);
                                let max255 = i32x4::splat(simd, 255);
                                let alpha_mask = u32x4::splat(simd, 0xff00_0000);
                                for ((oc, nc), lc) in o_chunks.iter_mut().zip(n_chunks).zip(l_chunks) {
                                    let nv = f32x4::from_slice(simd, nc);
                                    let keep = nv.simd_gt(zero);
                                    if !keep.any_true() {
                                        continue;
                                    }
                                    let lv = f32x4::from_slice(simd, lc);
                                    let scale = one + (lv / nv - one) * str_v;
                                    let old = u32x4::from_slice(simd, &oc.map(u32::from_le_bytes));
                                    let mut lit = old & alpha_mask;
                                    for shift in [0u32, 8, 16] {
                                        let ch = ((old >> shift) & mask255).to_float::<f32x4<_>>();
                                        let v = (ch * scale + half).max_precise(zero);
                                        let b = v.to_int_precise::<i32x4<_>>().min(max255).bitcast::<u32x4<_>>();
                                        lit |= b << shift;
                                    }
                                    *oc = keep.select(lit, old).to_array().map(u32::to_le_bytes);
                                }
                            });
                        }
                        o_chunks.len() * 4
                    };
                    #[cfg(not(simd))]
                    let start = 0;
                    for ((out, near), light) in out[start..].iter_mut().zip(&near[start..]).zip(&lights[start..]) {
                        if *near > 0. {
                            let scale = 1. + (light / near - 1.) * strength as f32;
                            for c in &mut out[..3] {
                                *c = (f32::from(*c) * scale + 0.5) as u8;
                            }
                        }
                    }
                }
                #[cfg(simd)]
                let start = {
                    let (n_chunks, _) = near.as_chunks_mut::<4>();
                    if !n_chunks.is_empty() {
                        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                            use fearless_simd::{f32x4, prelude::*};
                            let zero = f32x4::splat(simd, 0.);
                            let one = f32x4::splat(simd, 1.);
                            let near_k = f32x4::splat(simd, Camera::NEAR as f32);
                            let inf = f32x4::splat(simd, f32::INFINITY);
                            for nc in n_chunks.iter_mut() {
                                let nv = f32x4::from_slice(simd, nc);
                                let pos = nv.simd_gt(zero);
                                *nc = pos.select(one - nv * near_k, inf).to_array();
                            }
                        });
                    }
                    n_chunks.len() * 4
                };
                #[cfg(not(simd))]
                let start = 0;
                for near in &mut near[start..] {
                    *near = if *near > 0. { 1. - *near * Camera::NEAR as f32 } else { f32::INFINITY };
                }
            }
        }
        self.near
    }
}

#[cfg(simd)]
fn paint_look_up_simd(map: Map, bare: Option<Pixel>, near: &mut [f32], at: &[[f32; RUN]; 2], out: &mut [Pixel]) {
    let n = out.len();
    let full = n / 4 * 4;
    let Map { pixels: texels, top: first, size: [w, h] } = map;
    if full > 0 && w >= 2 && h >= 2 {
        let (wf, hf) = (w as f32, h as f32);
        let (w_in, h_in) = (w - 1, h - 1);
        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
            use fearless_simd::{f32x4, i32x4, prelude::*, u32x4};
            let zero = f32x4::splat(simd, 0.);
            let half = f32x4::splat(simd, 0.5);
            let mask255 = u32x4::splat(simd, 255);
            let alpha_ff = u32x4::splat(simd, 0xff00_0000);
            for base in (0..full).step_by(4) {
                let nc = &near[base..base + 4];
                if nc[0] > 0. && nc[1] > 0. && nc[2] > 0. && nc[3] > 0. {
                    let xs = &at[0][base..base + 4];
                    let ys = &at[1][base..base + 4];
                    let mut fast = true;
                    let mut idx = [0usize; 4];
                    let mut uf = [0f32; 4];
                    let mut vf = [0f32; 4];
                    for k in 0..4 {
                        let (x, y) = (xs[k], ys[k]);
                        if !(x >= 0. && y >= 0. && x < wf && y < hf) {
                            fast = false;
                            break;
                        }
                        let (left, top) = ((x - 0.5).max(0.), (y - 0.5).max(0.));
                        let (i, j) = (left as usize, top as usize);
                        if i >= w_in || j >= h_in {
                            fast = false;
                            break;
                        }
                        idx[k] = (j - first) * w + i;
                        uf[k] = left - i as f32;
                        vf[k] = top - j as f32;
                    }
                    if fast {
                        let a = idx.map(|i| texels[i]);
                        let b = idx.map(|i| texels[i + 1]);
                        let c = idx.map(|i| texels[i + w]);
                        let d = idx.map(|i| texels[i + w + 1]);
                        let pa = u32x4::from_slice(simd, &a.map(u32::from_le_bytes));
                        let pb = u32x4::from_slice(simd, &b.map(u32::from_le_bytes));
                        let pc = u32x4::from_slice(simd, &c.map(u32::from_le_bytes));
                        let pd = u32x4::from_slice(simd, &d.map(u32::from_le_bytes));
                        if ((pa & pb & pc & pd) & alpha_ff).simd_eq(alpha_ff).all_true() {
                            if (pa.simd_eq(pb) & pc.simd_eq(pd) & pa.simd_eq(pc)).all_true() {
                                out[base..base + 4].copy_from_slice(&a);
                                continue;
                            }
                            let u = f32x4::from_slice(simd, &uf);
                            let v = f32x4::from_slice(simd, &vf);
                            let mut packed = alpha_ff;
                            for shift in [0u32, 8, 16] {
                                let ca = ((pa >> shift) & mask255).to_float::<f32x4<_>>();
                                let cb = ((pb >> shift) & mask255).to_float::<f32x4<_>>();
                                let cc = ((pc >> shift) & mask255).to_float::<f32x4<_>>();
                                let cd = ((pd >> shift) & mask255).to_float::<f32x4<_>>();
                                let top = ca + (cb - ca) * u;
                                let bot = cc + (cd - cc) * u;
                                let val = (top + (bot - top) * v + half).max_precise(zero);
                                let ch = val.to_int_precise::<i32x4<_>>().bitcast::<u32x4<_>>();
                                packed |= ch << shift;
                            }
                            out[base..base + 4].copy_from_slice(&packed.to_array().map(u32::to_le_bytes));
                            continue;
                        }
                    }
                }
                for i in base..base + 4 {
                    if near[i] > 0. {
                        paint_one(map, bare, &mut near[i], [at[0][i], at[1][i]], &mut out[i]);
                    }
                }
            }
        });
    }
    let start = if w >= 2 && h >= 2 { full } else { 0 };
    for i in start..n {
        if near[i] > 0. {
            paint_one(map, bare, &mut near[i], [at[0][i], at[1][i]], &mut out[i]);
        }
    }
}

/// Without a color there is no ground.
#[inline]
fn paint_one(map: Map, bare: Option<Pixel>, near: &mut f32, at: [f32; 2], out: &mut Pixel) {
    match look_up(map, at).or(bare) {
        Some(pixel) => *out = pixel,
        None => *near = 0.,
    }
}

/// `None` outside the picture.
#[inline]
fn look_up(map: Map, [x, y]: [f32; 2]) -> Option<Pixel> {
    let [w, h] = map.size;
    // Also without a place.
    if !(x >= 0. && y >= 0. && x < w as f32 && y < h as f32) {
        return None;
    }
    let (left, top) = ((x - 0.5).max(0.), (y - 0.5).max(0.));
    let (i, j) = (left as usize, top as usize);
    if i + 1 >= w || j + 1 >= h {
        return Some(sample(map, [x, y].map(f64::from)));
    }
    let (upper, lower) = (&map.row(j)[i..][..2], &map.row(j + 1)[i..][..2]);
    let [a, b, c, d] = [upper[0], upper[1], lower[0], lower[1]];
    // Most of a map has one color.
    if a == b && c == d && a == c {
        return Some(a);
    }
    if [a, b, c, d].iter().any(|p| p[3] < 255) {
        return Some(sample(map, [x, y].map(f64::from)));
    }
    let (u, v) = (left - i as f32, top - j as f32);
    let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let channel = |k: usize| {
        let [a, b, c, d] = [a, b, c, d].map(|p| f32::from(p[k]));
        (mix(mix(a, b, u), mix(c, d, u), v) + 0.5) as u8
    };
    Some([channel(0), channel(1), channel(2), 255])
}

/// Where the pixels of a row look up the picture of the ground.
pub(in crate::gpu) trait Places {
    /// Of pixels from `x` on with the inverse of their distance, which is 1 in the center of the view. Not finite where
    /// the picture has no such place.
    fn places<const N: usize>(&self, x: usize, near: &[f32], at: &mut [[f32; N]; 2]);
}

/// The same for a flat map.
pub(in crate::gpu) struct Row {
    /// The middle of the view.
    pub(in crate::gpu) middle: f64,
    /// The point of the picture with the center of the view.
    pub(in crate::gpu) center: [f64; 2],
    /// The divisor, from 1 and `near`.
    pub(in crate::gpu) below: [f64; 2],
    /// What it divides for y.
    pub(in crate::gpu) above: [f64; 2],
}

impl Places for Row {
    fn places<const N: usize>(&self, x: usize, near: &[f32], at: &mut [[f32; N]; 2]) {
        let [b0, b1] = self.below.map(|v| v as f32);
        let [a0, a1] = self.above.map(|v| v as f32);
        let [cx, cy] = self.center.map(|v| v as f32);
        let first = (x as f64 + 0.5 - self.middle) as f32;
        let [xs, ys] = at;
        #[cfg(simd)]
        let start = {
            let n = near.len();
            let (n_chunks, _) = near.as_chunks::<4>();
            if !n_chunks.is_empty() {
                let (x_chunks, _) = xs[..n].as_chunks_mut::<4>();
                let (y_chunks, _) = ys[..n].as_chunks_mut::<4>();
                fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                    use fearless_simd::{f32x4, prelude::*};
                    let b0v = f32x4::splat(simd, b0);
                    let b1v = f32x4::splat(simd, b1);
                    let a0v = f32x4::splat(simd, a0);
                    let a1v = f32x4::splat(simd, a1);
                    let cxv = f32x4::splat(simd, cx);
                    let cyv = f32x4::splat(simd, cy);
                    let zero = f32x4::splat(simd, 0.);
                    let one = f32x4::splat(simd, 1.);
                    let nan = f32x4::splat(simd, f32::NAN);
                    let step4 = f32x4::splat(simd, 4.);
                    let mut fx = f32x4::splat(simd, first) + f32x4::from_slice(simd, &[0., 1., 2., 3.]);
                    for ((nc, xc), yc) in n_chunks.iter().zip(x_chunks.iter_mut()).zip(y_chunks.iter_mut()) {
                        let nv = f32x4::from_slice(simd, nc);
                        let below = b0v + b1v * nv;
                        let part = below.simd_gt(zero).select(one / below, nan);
                        *xc = (cxv + fx * part).to_array();
                        *yc = (cyv + (a0v + a1v * nv) * part).to_array();
                        fx += step4;
                    }
                });
            }
            n_chunks.len() * 4
        };
        #[cfg(not(simd))]
        let start = 0;
        for (i, ((near, x), y)) in near[start..].iter().zip(&mut xs[start..]).zip(&mut ys[start..]).enumerate() {
            let below = b0 + b1 * near;
            let part = if below > 0. { 1. / below } else { f32::NAN };
            *x = cx + (first + (start + i) as f32) * part;
            *y = cy + (a0 + a1 * near) * part;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        View,
        gpu::{
            bent::{Bent, Eye},
            camera::HeightField,
        },
        tile::Transform,
    };
    use proptest::{prelude::*, test_runner::TestCaseError};
    use std::sync::Arc;

    #[test]
    fn rows_agree_with_single_points() {
        let t = Transform::new([10., 45.], 12., 20., 300., 200., 2.);
        for pitch in [0., 35., 60.] {
            let drape = Camera::new(&t, pitch, None, false).drape();
            let center = [300., 200.];
            for drape in [drape, drape.of_tilted([5., 60., 8., 90.])] {
                let mut found = 0;
                for y in (0..400).step_by(37) {
                    let near: Vec<f32> = (0..RUN).map(|i| 0.2 + i as f32 * 0.03).collect();
                    let mut at = [[0.; RUN]; 2];
                    let row = drape.row(center, y as f64 + 0.5);
                    row.places(250, &near, &mut at);
                    for (i, near) in near.iter().enumerate() {
                        let screen = [250.5 + i as f64, y as f64 + 0.5];
                        let depth = 1. - f64::from(*near) * Camera::NEAR;
                        let Some(p) = drape.map_point(center, screen, depth) else { continue };
                        found += 1;
                        assert!((0..2).all(|k| (f64::from(at[k][i]) - p[k]).abs() < 2e-3), "{pitch} {y} {near} {p:?}");
                    }
                }
                assert!(found > 100, "{pitch} {found}");
            }
        }
    }

    #[test]
    fn ground_paint_matches_scalar_lookup_and_lighting() {
        let [w, h] = [47, 35];
        let map: Vec<Pixel> = (0..w * h)
            .map(|i| {
                let x = (i % w) as u8;
                let y = (i / w) as u8;
                [x.wrapping_mul(5), y.wrapping_mul(7), (x ^ y).wrapping_mul(3), 255]
            })
            .collect();
        let map = Map { pixels: &map, top: 0, size: [w, h] };
        let t = Transform::new([10., 45.], 12., 15., w as f64, h as f64, 1.);
        let drape = Camera::new(&t, 45., None, false).drape();
        let mut ground = Ground::new(Strip::whole([w, h]), true);
        let tri = |pts: [[f32; 4]; 3]| pts.map(|v| v.map(f32::to_bits));
        ground.add(tri([[0., 0., 0.85, 0.8], [w as f32, 0., 0.8, 1.2], [0., h as f32, 0.7, 0.9]]));
        ground.add(tri([[w as f32, 0., 0.8, 1.2], [w as f32, h as f32, 0.65, 1.1], [0., h as f32, 0.7, 0.9]]));
        let mut expected = vec![[12, 34, 56, 255]; w * h];
        let center = [w as f64 * 0.5, h as f64 * 0.5];
        let strength = 0.6;
        let mut expected_depth = vec![f32::INFINITY; w * h];
        for y in 0..h {
            let row = drape.row(center, y as f64 + 0.5);
            for x in (0..w).step_by(RUN) {
                let n = RUN.min(w - x);
                let run = y * w + x..y * w + x + n;
                let mut at = [[0f32; RUN]; 2];
                row.places(x, &ground.near[run.clone()], &mut at);
                for i in 0..n {
                    let k = y * w + x + i;
                    let near = ground.near[k];
                    if near > 0. {
                        let mut px = look_up(map, [at[0][i], at[1][i]]).unwrap_or([9, 8, 7, 255]);
                        let scale = 1. + (ground.light[k] / near - 1.) * strength as f32;
                        for c in &mut px[..3] {
                            *c = (f32::from(*c) * scale + 0.5) as u8;
                        }
                        expected[k] = px;
                        expected_depth[k] = 1. - near * Camera::NEAR as f32;
                    }
                }
            }
        }
        let mut actual = vec![[12, 34, 56, 255]; w * h];
        let actual_depth = ground.paint(|y| drape.row(center, y), map, Some([9, 8, 7, 255]), strength, &mut actual);
        assert_eq!(actual, expected);
        assert_eq!(actual_depth, expected_depth);
    }

    /// Hills of a height in pixels around the center of a view.
    fn hills(center: [f64; 2], world: f64, height: f64, phase: f64) -> HeightField {
        const SIDE: usize = 97;
        let step = 2000. / world / SIDE as f64;
        let origin = [center[0] - step * 48., (center[1] - step * 48.).clamp(0., 1. - step * 96.)];
        let at =
            |i: usize| height * ((i % SIDE) as f64 * 0.37 + phase).sin() * ((i / SIDE) as f64 * 0.29 + phase).cos();
        HeightField::on([origin, [step; 2]], [SIDE; 2], (0..SIDE * SIDE).map(|i| at(i) as f32).collect())
    }

    /// Clip a projected screen-space triangle to `[0, w] × [0, h]`, keeping `(x, y, z)`.
    fn clip_viewport(tri: [[f32; 4]; 3], [w, h]: [f64; 2]) -> ([[f64; 3]; 8], usize) {
        let mut poly = [[0.; 3]; 8];
        for (dst, src) in poly.iter_mut().zip(tri) {
            *dst = [f64::from(src[0]), f64::from(src[1]), f64::from(src[2])];
        }
        let mut count = 3;
        let sides: [fn([f64; 3], [f64; 2]) -> f64; 4] =
            [|p, _| p[0], |p, _| p[1], |p, [w, _]| w - p[0], |p, [_, h]| h - p[1]];
        for inside in sides {
            let (before, corners) = (poly, count);
            count = 0;
            for k in 0..corners {
                let (a, b) = (before[(k + corners - 1) % corners], before[k]);
                let (from, to) = (inside(a, [w, h]), inside(b, [w, h]));
                if (from >= 0.) != (to >= 0.) {
                    let t = from / (from - to);
                    poly[count] = std::array::from_fn(|n| a[n] + (b[n] - a[n]) * t);
                    count += 1;
                }
                if to >= 0. {
                    poly[count] = b;
                    count += 1;
                }
            }
        }
        (poly, count)
    }

    /// By how much the places that the pixels of triangles look up are outside the view on each side, also where others
    /// are in front. Returns `(pixels, viewport)` where `pixels` samples rasterized pixel centers and `viewport` also
    /// includes corners of triangles clipped to the continuous `[0, w] × [0, h]` viewport (including the half-pixel rim
    /// outside pixel centers).
    fn outside<P: Places>(triangles: &[[f32; 4]], rows: impl Fn(f64) -> P) -> ([f64; 4], [f64; 4]) {
        let [w, h] = [190, 150];
        let mut pixels = [f64::NEG_INFINITY; 4];
        let mut viewport = [f64::NEG_INFINITY; 4];
        let record = |target: &mut [f64; 4], [x, y]: [f64; 2]| {
            for (most, over) in target.iter_mut().zip([-x, -y, x - w as f64, y - h as f64]) {
                *most = most.max(over);
            }
        };
        for tri in triangles.as_chunks::<3>().0 {
            let mut ground = Ground::new(Strip::whole([w, h]), false);
            ground.add_lit(*tri);
            let y = tri.map(|p| p[1].clamp(0., h as f32) as usize);
            let [first, last] = [y.into_iter().min().unwrap(), y.into_iter().max().unwrap().min(h - 1)];
            for (i, near) in (first * w..(last + 1) * w).map(|i| (i, ground.near[i])).filter(|(_, near)| *near > 0.) {
                let mut at = [[0.; 1]; 2];
                rows((i / w) as f64 + 0.5).places(i % w, &[near], &mut at);
                let pt = at.map(|v| f64::from(v[0]));
                record(&mut pixels, pt);
                record(&mut viewport, pt);
            }
            let (poly, count) = clip_viewport(*tri, [w as f64, h as f64]);
            for &[x, y, z] in &poly[..count] {
                let near = ((1. - z) / Camera::NEAR) as f32;
                if near > 0. {
                    let mut at = [[0.; 1]; 2];
                    let col = (x.floor().max(0.) as usize).min(w - 1);
                    rows(y).places(col, &[near], &mut at);
                    record(&mut viewport, at.map(|v| f64::from(v[0])));
                }
            }
        }
        (pixels, viewport)
    }

    /// The pixels at the edge look up places that are some pixels from those of the edge itself, and more in front of
    /// the camera.
    fn check(more: [f64; 4], (pixels, viewport): ([f64; 4], [f64; 4])) -> Result<(), TestCaseError> {
        for (more, (pixels, viewport)) in more.into_iter().zip(pixels.into_iter().zip(viewport)) {
            prop_assert!(pixels <= more + 0.5, "{more} {pixels}");
            prop_assert!(more <= viewport.max(0.) + 8. + 0.08 * more + 4., "{more} {viewport}");
        }
        Ok(())
    }

    fn views() -> impl Strategy<Value = (View, f64, f64, f64)> {
        let center = (-179.9..179.9, -75.0..75.);
        let camera = (2.0..13., -180.0..180., prop_oneof![Just(0.), 0.0..60.]);
        (center, camera, 0.0..60., 0.0..6.).prop_map(|((lng, lat), (zoom, bearing, pitch), height, phase)| {
            let size = View::tile(0, 0, 0, 128);
            let view = View { center: [lng, lat], zoom, bearing, width: 190, height: 150, tiled: false, ..size };
            (view, pitch, height, phase)
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: ProptestConfig::default().cases / 4, ..Default::default() })]

        #[test]
        fn a_flat_map_needs_what_its_pixels_look_up((view, pitch, height, phase) in views()) {
            let t = Transform::new(view.center, view.zoom, view.bearing, 190., 150., 1.);
            let level = Camera::new(&t, pitch, None, false);
            let grid = hills(t.center.map(|v| v / t.world_size), t.world_size, height / level.meter(), phase);
            let camera = Camera::new(&t, pitch, Some(&grid), false);
            let triangles: Vec<_> = camera.ground_mesh(false).iter().map(|v| v.map(f32::from_bits)).collect();
            let drape = camera.drape().of_tilted([0.; 4]);
            check(camera.more(), outside(&triangles, |y| drape.row([95., 75.], y)))?;
        }

        #[test]
        fn a_globe_needs_what_its_pixels_look_up((view, pitch, height, phase) in views()) {
            let bent = globe(view, pitch, height, phase, [0.; 4]);
            let mut triangles = Vec::new();
            bent.triangles(|[x, y, z], _| triangles.push([x, y, z, 0.]));
            check(bent.more(), outside(&triangles, |y| bent.places(y).unwrap()))?;
        }
    }

    /// A steep hill peeking above the first pixel center (`y < 0.5`) still needs its sea-level margin in `more()`.
    #[test]
    fn globe_margin_covers_hill_peeking_above_first_pixel_center() {
        let size = View::tile(0, 0, 0, 128);
        let view = View {
            center: [0., 0.],
            zoom: 11.354487808051653,
            bearing: -5.1229210929034865,
            width: 190,
            height: 150,
            tiled: false,
            ..size
        };
        let bent = globe(view, 50.426633325324005, 39.662190445547985, 0., [0.; 4]);
        let mut triangles = Vec::new();
        bent.triangles(|[x, y, z], _| triangles.push([x, y, z, 0.]));
        check(bent.more(), outside(&triangles, |y| bent.places(y).unwrap())).unwrap();
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: ProptestConfig::default().cases / 4, ..Default::default() })]

        /// The places that follow from the depth are those that every triangle carries along. It only carries them
        /// exactly from corner to corner, which shows for hills that are high for the globe, so these are at most 19 km.
        #[test]
        fn a_globe_looks_up_what_its_triangles_show((view, pitch, height, phase) in views()) {
            let radius = 512. * 2f64.powf(view.zoom) / std::f64::consts::TAU;
            let height = height.min(radius * 0.003);
            // All that shows, and a bit more for places at the edge. Of two hills, the other way shows the farther one
            // where the picture lacks the nearer one.
            let more = globe(view, pitch, height, phase, [0.; 4]).more().map(|n| n + 8.);
            let picture = [190. + more[0] + more[2], 150. + more[1] + more[3]].map(|n| n as usize);
            prop_assume!(picture[0] * picture[1] < 4 << 20);
            let bent = globe(view, pitch, height, phase, more);
            let strip = Strip::whole([190, 150]);
            let wave = |v: usize| (128. + 100. * (v as f64 * 0.1).sin()) as u8;
            let map: Vec<Pixel> = (0..picture[0] * picture[1])
                .map(|i| [wave(i % picture[0]), wave(i / picture[0]), 128, 255]).collect();
            let map = Map { pixels: &map, top: 0, size: picture };
            let draw = |draw: fn(&Bent, Strip, Map, f64, &mut [Pixel], &mut Vec<f32>)| {
                let (mut pixels, mut depth) = (vec![[0; 4]; 190 * 150], vec![f32::INFINITY; 190 * 150]);
                draw(&bent, strip, map, 0.5, &mut pixels, &mut depth);
                (pixels, depth)
            };
            let (fast, near) = draw(super::super::globe_terrain);
            let (plain, far) = draw(|a, b, c, d, e, f| super::super::transition_terrain(a, b, c, d, e, f));
            let differs = |i: &usize| {
                fast[*i].iter().zip(plain[*i]).any(|(a, b)| a.abs_diff(b) > 2) || (near[*i] - far[*i]).abs() > 1e-4
            };
            let count = (0..190 * 150).filter(differs).count();
            prop_assert!(count <= 200, "{count} pixels");
        }

        /// Bands of a globe have all rows of the picture that they look up, also for hills that are high for it and
        /// for few large triangles.
        #[test]
        fn bands_of_a_globe_keep_what_they_look_up(
            (view, pitch, height, phase) in views(),
            (globeness, side) in (prop_oneof![2 => Just(1.), 1 => 0.1..0.9], prop_oneof![Just(3usize), Just(9), Just(97)]),
            rows in 20usize..60,
        ) {
            let eye = Eye::tilted(&view, globeness, pitch.to_radians().sin_cos().into());
            let center = [crate::tile::mercator_x(view.center[0]), crate::tile::mercator_y(view.center[1])];
            let step = (1200. / (512. * 2f64.powf(view.zoom))).min(0.9) / (side - 1) as f64;
            let origin = center.map(|c| (c - step * (side / 2) as f64).clamp(0., 1. - step * (side - 1) as f64));
            let heights = (0..side * side).map(|i| (height / eye.meter() * (i as f64 * 1.7 + phase).sin()) as f32);
            let grid = Arc::new(HeightField::on([origin, [step; 2]], [side; 2], heights.collect()));
            let more = Bent::with_picture(eye.clone(), &grid, None, Some([0.; 4])).unwrap().more().map(|n| n.min(600.));
            let bent = Bent::with_picture(eye, &grid, None, Some(more)).unwrap();
            let picture = [190. + more[0] + more[2], 150. + more[1] + more[3]].map(|n| n as usize);
            let map: Vec<Pixel> = (0..picture[0] * picture[1])
                .map(|i| [(i % picture[0]) as u8, (i / picture[0]) as u8, (i / 7) as u8, 255]).collect();
            let draw = |strip: Strip, map: Map| {
                let n = 190 * (strip.bottom - strip.top);
                let (mut pixels, mut depth) = (vec![[0; 4]; n], vec![f32::INFINITY; n]);
                super::super::globe_terrain(&bent, strip, map, 0.5, &mut pixels, &mut depth);
                (pixels, depth)
            };
            let (whole, far) = draw(Strip::whole([190, 150]), Map { pixels: &map, top: 0, size: picture });
            let needs = super::super::bands::ground_reach(&bent, rows, [190, 150], picture[1]).rows(75. + more[1], None);
            for (i, [first, last]) in needs.into_iter().enumerate() {
                let (top, bottom) = (i * rows, ((i + 1) * rows).min(150));
                let first = first.min(last);
                let kept = Map { pixels: &map[first * picture[0]..last * picture[0]], top: first, size: picture };
                let (pixels, depth) = draw(Strip { w: 190, top, bottom }, kept);
                prop_assert!(pixels == whole[top * 190..bottom * 190] && depth == far[top * 190..bottom * 190]);
            }
        }
    }

    fn globe(view: View, pitch: f64, height: f64, phase: f64, more: [f64; 4]) -> Bent {
        let eye = Eye::tilted(&view, 1., pitch.to_radians().sin_cos().into());
        let center = [crate::tile::mercator_x(view.center[0]), crate::tile::mercator_y(view.center[1])];
        let world = 512. * 2f64.powf(view.zoom);
        let grid = hills(center, world, height / eye.meter(), phase);
        Bent::with_picture(eye, &Arc::new(grid), None, Some(more)).unwrap()
    }
}

#[cfg(all(test, simd, not(target_arch = "wasm32")))]
mod proptests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn looked_up_runs_match_single_pixels(
            size in [1usize..7, 1usize..7],
            texels in prop::collection::vec(any::<Pixel>(), 36),
            // All opaque and all alike have their own paths.
            (opaque, alike) in any::<(bool, bool)>(),
            bare in any::<Option<Pixel>>(),
            places in prop::collection::vec((prop_oneof![4 => 0.1f32..1., 1 => Just(0.)],
                prop_oneof![8 => -0.5f32..7.5, 1 => Just(f32::NAN), 1 => Just(0.)], -0.5f32..7.5), 1..RUN),
        ) {
            let map: Vec<Pixel> = (0..size[0] * size[1])
                .map(|i| {
                    let [r, g, b, a] = texels[if alike { 0 } else { i }];
                    [r, g, b, if opaque { 255 } else { a }]
                })
                .collect();
            let map = Map { pixels: &map, top: 0, size };
            let mut out = vec![[9; 4]; places.len()];
            let mut at = [[0.; RUN]; 2];
            for (i, &(_, x, y)) in places.iter().enumerate() {
                (at[0][i], at[1][i]) = (x, y);
            }
            let mut near: Vec<f32> = places.iter().map(|p| p.0).collect();
            let color = |&(near, x, y): &(f32, f32, f32)| {
                if near > 0. { look_up(map, [x, y]).or(bare) } else { None }
            };
            let expected: Vec<Pixel> = places.iter().map(|p| color(p).unwrap_or([9; 4])).collect();
            let ground: Vec<f32> = places.iter().map(|p| if color(p).is_some() { p.0 } else { 0. }).collect();
            paint_look_up_simd(map, bare, &mut near, &at, &mut out);
            prop_assert_eq!(near, ground);
            prop_assert_eq!(out, expected);
        }

        #[test]
        fn added_triangles_match_single_pixels(
            faces in prop::collection::vec(prop::array::uniform3(
                (-20f32..60., -10f32..20., 0.1f32..0.99, 0f32..2.)), 1..4),
            lit in any::<bool>(),
        ) {
            let [w, h] = [37, 11];
            let mut ground = Ground::new(Strip::whole([w, h]), lit);
            let (mut nearest, mut light) = (ground.near.clone(), ground.light.clone());
            for face in faces {
                let v = face.map(|(x, y, z, l)| [x, y, z, l]);
                ground.add(v.map(|v| v.map(f32::to_bits)));
                let v = v.map(|v| v.map(f64::from));
                let [[ax, ay], [bx, by]] = [1, 2].map(|k| [v[k][0] - v[0][0], v[k][1] - v[0][1]]);
                let area = ax * by - ay * bx;
                let plane = |c: [f64; 3]| {
                    let (a, b) = (c[1] - c[0], c[2] - c[0]);
                    [c[0], (a * by - b * ay) / area, (b * ax - a * bx) / area]
                };
                let near = v.map(|v| (1. - v[2]) / Camera::NEAR);
                let planes = [plane(near), plane([0, 1, 2].map(|i| v[i][3] * near[i]))];
                for_each_run_in([0, 0, w, h], v.map(|v| [v[0], v[1]]), |y, x0, x1| {
                    let (dx, dy) = (x0 as f64 + 0.5 - v[0][0], y as f64 + 0.5 - v[0][1]);
                    for x in x0..x1 {
                        let [n, l] =
                            planes.map(|[c, a, b]| (c + a * dx + b * dy) as f32 + a as f32 * (x - x0) as f32);
                        if n > nearest[y * w + x] {
                            nearest[y * w + x] = n;
                            if lit {
                                light[y * w + x] = l;
                            }
                        }
                    }
                });
            }
            prop_assert_eq!(ground.near, nearest);
            prop_assert_eq!(ground.light, light);
        }
    }
}
