//! Heatmap layers (`draw_heatmap.ts`): Gaussian kernels added into a quarter-resolution RGBA16F
//! framebuffer (`ONE, ONE` blending, half-float storage), then upsampled with LINEAR filtering
//! through the `heatmap-color` ramp.

use super::ramp_texel;
use super::raster::{self, BitSet, Rgba, Target};
use super::{Ctx, EXTENT, TileFeatures, num};
use crate::expression::style::Paint;
use crate::style::Layer;

mod geometry;

#[cfg(feature = "gpu-prototype")]
pub(crate) mod gpu;

const GAUSS_COEF: f32 = 0.398_942_3;
const ZERO: f32 = 1.0 / 255.0 / 16.0;

/// Round to the nearest half float (ties to even), as an RGBA16F attachment stores it.
#[inline(always)]
fn f16(x: f32) -> f32 {
    let bits = x.to_bits();
    let sign = bits & 0x8000_0000;
    let abs = bits & 0x7fff_ffff;
    // 65520.0 (0x477f_f000) is the exact midpoint above max finite f16 (65504.0), rounding to inf.
    if abs >= 0x477f_f000 {
        return if abs > 0x7f80_0000 { x } else { f32::from_bits(sign | 0x7f80_0000) };
    }
    // Normal f16 range (`>= 2^-14`): round the bottom 13 mantissa bits with ties-to-even.
    if abs >= 0x3880_0000 {
        let rounded = abs + 0x0000_0fff + ((abs >> 13) & 1);
        return f32::from_bits(sign | (rounded & !0x0000_1fff));
    }
    // Subnormal f16 range (`< 2^-14`, step `2^-24`): adding 0.5 aligns 1 ULP to `2^-24`
    // so IEEE-754 hardware rounding performs exact ties-to-even quantization.
    let a = f32::from_bits(abs);
    let r = (a + 0.5_f32) - 0.5_f32;
    f32::from_bits(sign | r.to_bits())
}

/// The `heatmap-color` ramp: 256 texels over `heatmap-density` 0..1 (`renderColorRamp`),
/// pre-normalized to `[0.0, 1.0]` per channel.
fn color_ramp(layer: &Layer, ctx: &Ctx) -> [[f32; 4]; 256] {
    let prop = layer.paint(Paint::HeatmapColor);
    let base = ctx.eval_context(ctx.transform.zoom);
    std::array::from_fn(|i| {
        let g = base.clone().with_heatmap_density(i as f64 / 255.0);
        match prop.evaluate_color(&g) {
            Some(c) => ramp_texel(&c).map(|v| v as f32 / 255.0),
            None => [0.0; 4],
        }
    })
}

/// Retained quarter-resolution heatmap data used only to reapply a heatmap over later
/// opaque-pass pixels (`0.25 B/px` + 4 KB ramp, vs `16 B/px` for a full-res RGBA buffer).
pub struct HeatmapResult {
    w4: usize,
    h4: usize,
    density: Vec<f32>,
    ramp: [[f32; 4]; 256],
    opacity: f32,
    empty: Rgba,
    globe_mask: Option<BitSet>,
    has_alpha: std::cell::Cell<bool>,
}

impl HeatmapResult {
    #[cfg(feature = "scene-capture")]
    pub(crate) fn has_alpha(&self) -> bool {
        self.has_alpha.get()
    }

    #[inline]
    fn color_at(&self, d: f32) -> Rgba {
        if d == 0.0 {
            return self.empty;
        }
        let tx = d * 256.0 - 0.5;
        let i0 = tx.floor();
        let f = tx - i0;
        let c = |i: i64| self.ramp[i.clamp(0, 255) as usize];
        let (a, b) = (c(i0 as i64), c(i0 as i64 + 1));
        std::array::from_fn(|k| (a[k] * (1.0 - f) + b[k] * f) * self.opacity)
    }

    pub(crate) fn blend_all(&self, target: &mut Target) {
        let non_zero = |c: Rgba| c[0] != 0.0 || c[1] != 0.0 || c[2] != 0.0 || c[3] != 0.0;
        let empty_non_zero = non_zero(self.empty);
        if self.density.is_empty() {
            if !empty_non_zero {
                return;
            }
            self.has_alpha.set(self.empty[3] > 0.0);
            match &self.globe_mask {
                Some(mask) => {
                    for (word_idx, &word) in mask.words().iter().enumerate() {
                        let mut w = word;
                        let base = word_idx << 6;
                        while w != 0 {
                            let i = base + w.trailing_zeros() as usize;
                            w &= w - 1;
                            if target.within(i..i + 1).contains(&i) {
                                target.blend(i, self.empty);
                            }
                        }
                    }
                }
                None => {
                    for y in target.clip[1]..target.clip[3] {
                        target.blend_run(None, y, 0..target.w, self.empty, 1);
                    }
                }
            }
            return;
        }
        let (w4, h4) = (self.w4, self.h4);
        let xs: Vec<_> = (0..target.w).map(|x| sample_axis(x, target.w, w4)).collect();
        let mut has_alpha = false;
        for y in target.clip[1]..target.clip[3] {
            let (y0, y1, fy) = sample_axis(y, target.h, h4);
            let a = &self.density[y0 * w4..(y0 + 1) * w4];
            let b = &self.density[y1 * w4..(y1 + 1) * w4];
            let row_base = y * target.w;
            let start = cfg_select! {
                simd => {{
                    let has_mask = self.globe_mask.is_some();
                    let cull = target.cull;
                    if !has_mask {
                        let full = xs.len() / 4 * 4;
                        if full > 0 {
                            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                                use fearless_simd::{f32x4, mask32x4, prelude::*};
                                let one = f32x4::splat(simd, 1.0);
                                let fy_v = f32x4::splat(simd, fy);
                                let inv_fy_v = f32x4::splat(simd, 1.0 - fy);
                                let empty_v = self.empty.map(|c| f32x4::splat(simd, c));
                                let all_keep = mask32x4::splat(simd, true);
                                let layer = target.layer;
                                for base in (0..full).step_by(4) {
                                    let [(x00, x10, fx0), (x01, x11, fx1), (x02, x12, fx2), (x03, x13, fx3)] =
                                        [xs[base], xs[base + 1], xs[base + 2], xs[base + 3]];
                                    let a0 = [a[x00], a[x01], a[x02], a[x03]];
                                    let a1 = [a[x10], a[x11], a[x12], a[x13]];
                                    let b0 = [b[x00], b[x01], b[x02], b[x03]];
                                    let b1 = [b[x10], b[x11], b[x12], b[x13]];
                                    if a0 == [0.0; 4] && a1 == [0.0; 4] && b0 == [0.0; 4] && b1 == [0.0; 4] {
                                        if empty_non_zero {
                                            has_alpha |= self.empty[3] > 0.0;
                                            let keep = if cull {
                                                let occ = &target.occ[row_base + base..row_base + base + 4];
                                                mask32x4::from_slice(
                                                    simd,
                                                    &[
                                                        if occ[0] <= layer { -1 } else { 0 },
                                                        if occ[1] <= layer { -1 } else { 0 },
                                                        if occ[2] <= layer { -1 } else { 0 },
                                                        if occ[3] <= layer { -1 } else { 0 },
                                                    ],
                                                )
                                            } else {
                                                all_keep
                                            };
                                            if keep.any_true() {
                                                let dst = &mut target.px[row_base + base..row_base + base + 4]
                                                    .as_chunks_mut::<4>()
                                                    .0[0];
                                                super::simd::blend(simd, dst, empty_v, keep);
                                            }
                                        }
                                        continue;
                                    }
                                    let fx_v = f32x4::from_slice(simd, &[fx0, fx1, fx2, fx3]);
                                    let inv_fx_v = one - fx_v;
                                    let top = f32x4::from_slice(simd, &a0) * inv_fx_v
                                        + f32x4::from_slice(simd, &a1) * fx_v;
                                    let bot = f32x4::from_slice(simd, &b0) * inv_fx_v
                                        + f32x4::from_slice(simd, &b1) * fx_v;
                                    let d = (top * inv_fy_v + bot * fy_v).to_array();
                                    let c = d.map(|di| self.color_at(di));
                                    let mut draw = [0i32; 4];
                                    let mut any_draw = false;
                                    for k in 0..4 {
                                        if non_zero(c[k]) && (!cull || target.occ[row_base + base + k] <= layer) {
                                            has_alpha |= c[k][3] > 0.0;
                                            draw[k] = -1;
                                            any_draw = true;
                                        }
                                    }
                                    if any_draw {
                                        let color_v = std::array::from_fn(|ch| {
                                            f32x4::from_slice(simd, &[c[0][ch], c[1][ch], c[2][ch], c[3][ch]])
                                        });
                                        let dst = &mut target.px[row_base + base..row_base + base + 4]
                                            .as_chunks_mut::<4>()
                                            .0[0];
                                        super::simd::blend(simd, dst, color_v, mask32x4::from_slice(simd, &draw));
                                    }
                                }
                            });
                        }
                        full
                    } else {
                        0
                    }
                }}
                _ => 0,
            };
            for (dx, &(x0, x1, fx)) in xs[start..].iter().enumerate() {
                let x = start + dx;
                let idx = row_base + x;
                if let Some(mask) = &self.globe_mask
                    && !mask.get(idx)
                {
                    continue;
                }
                let (a0, a1, b0, b1) = (a[x0], a[x1], b[x0], b[x1]);
                if a0 == 0.0 && a1 == 0.0 && b0 == 0.0 && b1 == 0.0 {
                    if empty_non_zero {
                        has_alpha |= self.empty[3] > 0.0;
                        target.blend(idx, self.empty);
                    }
                    continue;
                }
                let d = (a0 * (1.0 - fx) + a1 * fx) * (1.0 - fy) + (b0 * (1.0 - fx) + b1 * fx) * fy;
                let c = self.color_at(d);
                if non_zero(c) {
                    has_alpha |= c[3] > 0.0;
                    target.blend(idx, c);
                }
            }
        }
        self.has_alpha.set(has_alpha);
    }

    fn blend_masked(&self, target: &mut Target, only: &BitSet) {
        let non_zero = |c: Rgba| c[0] != 0.0 || c[1] != 0.0 || c[2] != 0.0 || c[3] != 0.0;
        let empty_non_zero = non_zero(self.empty);
        let (tw, th, w4, h4) = (target.w, target.h, self.w4, self.h4);
        for (word_idx, &word) in only.words().iter().enumerate() {
            let mut w = word;
            let base = word_idx << 6;
            while w != 0 {
                let idx = base + w.trailing_zeros() as usize;
                w &= w - 1;
                if !target.within(idx..idx + 1).contains(&idx) {
                    continue;
                }
                if let Some(mask) = &self.globe_mask
                    && !mask.get(idx)
                {
                    continue;
                }
                if self.density.is_empty() {
                    if empty_non_zero {
                        target.blend(idx, self.empty);
                    }
                    continue;
                }
                let x = idx % tw;
                let y = idx / tw;
                let (x0, x1, fx) = sample_axis(x, tw, w4);
                let (y0, y1, fy) = sample_axis(y, th, h4);
                let a = &self.density[y0 * w4..(y0 + 1) * w4];
                let b = &self.density[y1 * w4..(y1 + 1) * w4];
                let d = (a[x0] * (1.0 - fx) + a[x1] * fx) * (1.0 - fy) + (b[x0] * (1.0 - fx) + b[x1] * fx) * fy;
                let c = self.color_at(d);
                if non_zero(c) {
                    target.blend(idx, c);
                }
            }
        }
    }
}

#[inline]
fn sample_axis(p: usize, size: usize, texels: usize) -> (usize, usize, f32) {
    let u = (p as f32 + 0.5) / size as f32 * texels as f32 - 0.5;
    let i = u.floor() as i64;
    let clamp = |x: i64| x.clamp(0, texels as i64 - 1) as usize;
    (clamp(i), clamp(i + 1), u - u.floor())
}

/// Draw a heatmap directly into `target` without allocating a full-resolution RGBA buffer.
/// Returns compact quarter-resolution data if the heatmap drew anything (to reapply over later
/// opaque-pass pixels).
pub fn draw_heatmap(target: &mut Target, layer: &Layer, ctx: &Ctx, tiles: &[TileFeatures]) -> Option<HeatmapResult> {
    let t = ctx.transform;
    let dummy = super::dummy_tile();
    let opacity = num(&ctx.paint(layer, Paint::HeatmapOpacity, None, &dummy)) as f32;
    if opacity == 0.0 {
        return None;
    }
    let intensity = num(&ctx.paint(layer, Paint::HeatmapIntensity, None, &dummy)) as f32;
    let mode = geometry::Mode::of(layer, ctx);
    // The offscreen framebuffer is a quarter of the canvas (sizes truncated like GLsizei).
    let (w4, h4) = (target.w / 4, target.h / 4);
    if w4 == 0 || h4 == 0 {
        return None;
    }
    let (sx, sy) = (w4 as f64 / target.w as f64, h4 as f64 / target.h as f64);
    let mut density: Vec<f32> = Vec::new();
    let mut any_density = false;
    let globe_warp = t.warp().filter(|w| w.is_globe());
    let axis_aligned = globe_warp.is_none() && (t.is_projected() || t.bearing_rad == 0.0);
    // A transition can still depend on a feature through the previous value.
    let shared = |key| !ctx.has_paint_transition_key(layer.index, key) && layer.paint(key).is_feature_constant();
    let shared_weight = shared(Paint::HeatmapWeight);
    let shared_radius = shared(Paint::HeatmapRadius);
    // On a globe, all world-wrap copies of a canonical tile map onto the same sphere; splat points once.
    // Lines and polygons are cut at the antimeridian opposite the view, so each copy draws its own part.
    let mut seen_tiles = crate::hash::HashSet::default();
    // Reuse up to four vertices across all 18 triangles per globe point.
    // Allocate only when a triangle reaches the visible hemisphere.
    let mut clipped: Vec<([f64; 2], [f32; 2])> = Vec::new();
    let mut gx_buf: Vec<f32> = Vec::new();
    for tf in tiles {
        let repeated = globe_warp.is_some_and(|w| w.globeness() >= 0.9999) && !seen_tiles.insert(tf.tile.canonical);
        let features = ctx.bucket_features(layer, tf, None);
        if features.is_empty() {
            continue;
        }
        let to_world = ctx.tile_to_world(&tf.tile);
        let extrude_scale = EXTENT / ctx.tile_px(&tf.tile);
        let kernel = |f| {
            let weight = num(&ctx.paint(layer, Paint::HeatmapWeight, f, &tf.tile)) as f32;
            // Kernel extent where it falls to `ZERO`, in units of the radius.
            let s = (-2.0 * (ZERO / weight / intensity / GAUSS_COEF).ln()).sqrt() / 3.0;
            (s, weight * intensity)
        };
        let radius = |f| num(&ctx.paint(layer, Paint::HeatmapRadius, f, &tf.tile)) as f32;
        let tile_kernel = shared_weight.then(|| kernel(None));
        let tile_radius = shared_radius.then(|| radius(None));
        for f in &features {
            let (s, weight) = tile_kernel.unwrap_or_else(|| kernel(Some(f)));
            if mode.extended(f.ty) {
                let radius = tile_radius.unwrap_or_else(|| radius(Some(f)));
                geometry::visit::<false>(ctx, tf, f.index, mode, radius, weight, |kernel| {
                    if density.is_empty() {
                        density.resize(w4 * h4, 0.);
                    }
                    kernel.add(&mut density, [w4, h4], [sx, sy], &mut gx_buf);
                    any_density = true;
                });
                continue;
            }
            if repeated || !s.is_finite() {
                continue;
            }
            let val0 = weight * GAUSS_COEF;
            let radius = tile_radius.unwrap_or_else(|| radius(Some(f)));
            for p in tf.points_in_tile(f.index) {
                if let Some(warp) = globe_warp {
                    if density.is_empty() {
                        density.resize(w4 * h4, 0.0);
                    }
                    // GL JS `heatmap.vertex.glsl` (`GLOBE`) + `CircleBucket` (`granularity = 3`: `[0, 2, 5, 7]/7*2-1`),
                    // clipped in clip space against the globe horizon plane (`clip_d >= 0`).
                    let wp = to_world(p);
                    let m = [wp[0] / t.world_size, wp[1] / t.world_size];
                    // In a transition the flat part differs between copies of the world.
                    if warp.globeness() < 0.9999 && warp.central_x().is_some_and(|c| (m[0] - c).abs() > 0.5) {
                        continue;
                    }
                    let angle_scale = (radius * s) as f64 / warp.globe_radius_px().max(1e-6);
                    const EXTRUDES: [f64; 4] = [-1.0, -3.0 / 7.0, 3.0 / 7.0, 1.0];
                    const N: usize = 3;
                    let mut grid = [[([0.0f64; 3], -1.0f64); N + 1]; N + 1];
                    for (gy, &ey) in EXTRUDES.iter().enumerate() {
                        for (gx, &ex) in EXTRUDES.iter().enumerate() {
                            if let Some(c) = warp.globe_rotate_clip(m, ex * angle_scale, ey * angle_scale) {
                                grid[gy][gx] = c;
                            }
                        }
                    }
                    let mut splat_clip = |verts: [([f64; 3], f64, [f32; 2]); 3]| {
                        if verts.iter().all(|v| v.1 < 0.0) {
                            return;
                        }
                        clipped.clear();
                        for i in 0..3 {
                            let a = verts[i];
                            let b = verts[(i + 1) % 3];
                            if a.1 >= 0.0 {
                                let pt = warp.globe_clip_to_screen(a.0);
                                clipped.push(([pt[0] * sx, pt[1] * sy], a.2));
                            }
                            if (a.1 >= 0.0) != (b.1 >= 0.0) {
                                let t = a.1 / (a.1 - b.1);
                                let c = [
                                    a.0[0] + (b.0[0] - a.0[0]) * t,
                                    a.0[1] + (b.0[1] - a.0[1]) * t,
                                    a.0[2] + (b.0[2] - a.0[2]) * t,
                                ];
                                let tf = t as f32;
                                let v = [a.2[0] + (b.2[0] - a.2[0]) * tf, a.2[1] + (b.2[1] - a.2[1]) * tf];
                                let pt = warp.globe_clip_to_screen(c);
                                clipped.push(([pt[0] * sx, pt[1] * sy], v));
                            }
                        }
                        if clipped.len() < 3 {
                            return;
                        }
                        for k in 1..clipped.len() - 1 {
                            let tri = [clipped[0].0, clipped[k].0, clipped[k + 1].0];
                            let vary = [clipped[0].1, clipped[k].1, clipped[k + 1].1];
                            raster::for_each_pixel(w4, h4, tri, |x, y, b| {
                                let v = [0, 1].map(|j| {
                                    (vary[0][j] as f64 * b[0] + vary[1][j] as f64 * b[1] + vary[2][j] as f64 * b[2])
                                        as f32
                                });
                                let d = -0.5 * 3.0 * 3.0 * (v[0] * v[0] + v[1] * v[1]);
                                let i = y * w4 + x;
                                let next = f16(density[i] + f16(val0 * d.exp()));
                                if next != 0.0 {
                                    density[i] = next;
                                    any_density = true;
                                }
                            });
                        }
                    };
                    for gy in 0..N {
                        let (vy0, vy1) = (EXTRUDES[gy] as f32 * s, EXTRUDES[gy + 1] as f32 * s);
                        for gx in 0..N {
                            let (vx0, vx1) = (EXTRUDES[gx] as f32 * s, EXTRUDES[gx + 1] as f32 * s);
                            let v00 = (grid[gy][gx].0, grid[gy][gx].1, [vx0, vy0]);
                            let v10 = (grid[gy][gx + 1].0, grid[gy][gx + 1].1, [vx1, vy0]);
                            let v11 = (grid[gy + 1][gx + 1].0, grid[gy + 1][gx + 1].1, [vx1, vy1]);
                            let v01 = (grid[gy + 1][gx].0, grid[gy + 1][gx].1, [vx0, vy1]);
                            splat_clip([v00, v11, v10]);
                            splat_clip([v00, v01, v11]);
                        }
                    }
                    continue;
                }
                // Quad vertices (extrude -1/1 per axis), indices (0, 3, 1), (0, 2, 3).
                let corners = [[-1.0f32, -1.0], [1.0, -1.0], [-1.0, 1.0], [1.0, 1.0]];
                // Projected: the kernel is extruded in screen pixels around the projected point.
                let center = match t.is_projected() {
                    true => match t.on_map(to_world(p)) {
                        Some(c) => Some(c),
                        None => continue,
                    },
                    false => None,
                };
                let pos = corners.map(|e| {
                    let d = match center {
                        Some(c) => {
                            let off = (s * radius) as f64 * t.pixel_ratio;
                            [c[0] + e[0] as f64 * off, c[1] + e[1] as f64 * off]
                        }
                        None => {
                            let off = (s * radius) as f64 * extrude_scale;
                            t.world_to_screen(to_world([p[0] + e[0] as f64 * off, p[1] + e[1] as f64 * off]))
                        }
                    };
                    [d[0] * sx, d[1] * sy]
                });
                let min_x = pos[0][0].min(pos[1][0]).min(pos[2][0]).min(pos[3][0]);
                let max_x = pos[0][0].max(pos[1][0]).max(pos[2][0]).max(pos[3][0]);
                let min_y = pos[0][1].min(pos[1][1]).min(pos[2][1]).min(pos[3][1]);
                let max_y = pos[0][1].max(pos[1][1]).max(pos[2][1]).max(pos[3][1]);
                if max_x < 0.0 || min_x >= w4 as f64 || max_y < 0.0 || min_y >= h4 as f64 {
                    continue;
                }
                if density.is_empty() {
                    density.resize(w4 * h4, 0.0);
                }
                if axis_aligned && pos[1][0] > pos[0][0] && pos[2][1] > pos[0][1] {
                    // Axis-aligned Gaussian kernel: factor `exp(-4.5 * (vx² + vy²))` into
                    // `exp(-4.5 * vx²) * exp(-4.5 * vy²)` (O(rx + ry) exp() calls vs O(rx * ry)).
                    let x0 = (min_x - 0.5).ceil().max(0.0) as usize;
                    let x1 = (max_x - 0.5).ceil().clamp(0.0, w4 as f64) as usize;
                    let y0 = ((min_y - 0.5).floor() + 1.0).max(0.0) as usize;
                    let y1 = ((max_y - 0.5).floor() + 1.0).clamp(0.0, h4 as f64) as usize;
                    if x0 < x1 && y0 < y1 {
                        let inv_w = 2.0 / (max_x - min_x);
                        let inv_h = 2.0 / (max_y - min_y);
                        gx_buf.clear();
                        gx_buf.extend((x0..x1).map(|x| {
                            let vx = ((x as f64 + 0.5 - min_x) * inv_w - 1.0) as f32 * s;
                            (-4.5 * vx * vx).exp()
                        }));
                        for y in y0..y1 {
                            let vy = ((y as f64 + 0.5 - min_y) * inv_h - 1.0) as f32 * s;
                            let wy = val0 * (-4.5 * vy * vy).exp();
                            let row = &mut density[y * w4 + x0..y * w4 + x1];
                            for (dst, &wx) in row.iter_mut().zip(&gx_buf) {
                                let next = f16(*dst + f16(wy * wx));
                                if next != 0.0 {
                                    *dst = next;
                                    any_density = true;
                                }
                            }
                        }
                    }
                    continue;
                }
                let vary = corners.map(|e| [e[0] * s, e[1] * s]);
                for tri in [[0, 3, 1], [0, 2, 3]] {
                    raster::for_each_pixel(w4, h4, tri.map(|i| pos[i]), |x, y, b| {
                        let v = [0, 1].map(|k| {
                            (vary[tri[0]][k] as f64 * b[0]
                                + vary[tri[1]][k] as f64 * b[1]
                                + vary[tri[2]][k] as f64 * b[2]) as f32
                        });
                        let d = -0.5 * 3.0 * 3.0 * (v[0] * v[0] + v[1] * v[1]);
                        let i = y * w4 + x;
                        let next = f16(density[i] + f16(val0 * d.exp()));
                        if next != 0.0 {
                            density[i] = next;
                            any_density = true;
                        }
                    });
                }
            }
        }
    }
    // Apply opacity after interpolation, matching the shader's rounding for translucent layers.
    let ramp = color_ramp(layer, ctx);
    let empty = ramp[0].map(|v| v * opacity);
    if !any_density && empty == [0.0; 4] {
        return None;
    }
    let globe_mask = globe_warp.filter(|w| w.size == [target.w, target.h]).map(|w| {
        let mut mask = BitSet::zeroed(target.w * target.h);
        for (i, world) in w.pixel_world().enumerate() {
            if world[0].is_finite() {
                mask.set(i);
            }
        }
        mask
    });
    let result = HeatmapResult {
        w4,
        h4,
        density: if any_density { density } else { Vec::new() },
        ramp,
        opacity,
        empty,
        globe_mask,
        has_alpha: Default::default(),
    };
    result.blend_all(target);
    Some(result)
}

/// Blend the heatmaps again over the pixels the last layer wrote in the opaque pass.
pub fn reapply(target: &mut Target, heatmaps: &[std::rc::Rc<HeatmapResult>]) {
    let only = std::mem::take(&mut target.opaque);
    if only.any() {
        for hm in heatmaps {
            hm.blend_masked(target, &only);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::f16;

    #[test]
    fn shared_kernel_matches_feature_paint_and_keeps_the_zero_density_color() {
        use crate::{Renderer, View};
        use serde_json::json;

        let mut style = json!({
            "version": 8,
            "sources": {"s": {"type": "geojson", "data": {
                "type": "Feature", "properties": {"w": 2, "r": 16},
                "geometry": {"type": "MultiPoint", "coordinates": [[-15, 0], [15, 0]]}
            }}},
            "layers": [{"id":"heat","type":"heatmap","source":"s","paint":{
                "heatmap-color":["interpolate",["linear"],["heatmap-density"],0,"red",1,"blue"],
                "heatmap-weight":2, "heatmap-radius":16
            }}]
        });
        let view = View { width: 129, height: 131, tiled: false, ..View::tile(0, 0, 0, 512) };
        let draw = |s: &serde_json::Value| Renderer::new(&s.to_string(), view).unwrap().render().unwrap();
        let reference = draw(&style);
        assert_eq!(&reference[..4], &[255, 0, 0, 255]);
        assert!(reference.as_chunks::<4>().0.iter().any(|p| p[2] > 0));
        for (name, key) in [("heatmap-weight", "w"), ("heatmap-radius", "r")] {
            let mut dynamic = style.clone();
            dynamic["layers"][0]["paint"][name] = json!(["get", key]);
            assert!(draw(&dynamic) == reference);
            dynamic["sources"]["s"]["data"]["properties"][key] = json!(0);
            assert!(draw(&dynamic) != reference);
        }
        style["layers"][0]["paint"]["heatmap-weight"] = json!(0);
        assert!(draw(&style).as_chunks::<4>().0.iter().all(|&p| p == [255, 0, 0, 255]));
    }

    #[test]
    fn empty_heatmap_handles_transparent_and_custom_zero_ramps() {
        use crate::{Renderer, View};
        use serde_json::json;

        let empty_source = json!({"type": "geojson", "data": {"type": "FeatureCollection", "features": []}});
        let transparent = json!({
            "version": 8,
            "sources": {"s": empty_source},
            "layers": [{"id": "heat", "type": "heatmap", "source": "s", "paint": {
                "heatmap-color": ["interpolate", ["linear"], ["heatmap-density"], 0, "rgba(0,0,0,0)", 1, "blue"]
            }}]
        });
        let view = View { width: 64, height: 64, tiled: false, ..View::tile(0, 0, 0, 512) };
        let rgba = Renderer::new(&transparent.to_string(), view).unwrap().render().unwrap();
        assert!(rgba.iter().all(|&b| b == 0));

        // On a globe with a non-transparent zero-density color, only pixels inside the globe disc are colored.
        let globe_custom = json!({
            "version": 8,
            "projection": {"type": "globe"},
            "sources": {"s": empty_source},
            "layers": [{"id": "heat", "type": "heatmap", "source": "s", "paint": {
                "heatmap-color": ["interpolate", ["linear"], ["heatmap-density"], 0, "red", 1, "blue"]
            }}]
        });
        let globe_view = View {
            center: [0.0, 0.0],
            zoom: 0.0,
            bearing: 0.0,
            width: 256,
            height: 256,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let globe_rgba = Renderer::new(&globe_custom.to_string(), globe_view).unwrap().render().unwrap();
        // Corner pixel (0, 0) is space outside the globe; center pixel (128, 128) is on the globe.
        assert_eq!(&globe_rgba[..4], &[0, 0, 0, 0]);
        let center = (128 * 256 + 128) * 4;
        assert_eq!(&globe_rgba[center..center + 4], &[255, 0, 0, 255]);
    }

    #[test]
    fn heatmap_reapplies_over_opaque_fill_and_matches_separable_gaussian() {
        use crate::{Renderer, View};
        use serde_json::json;

        let pts = json!({
            "type": "FeatureCollection",
            "features": [
                {"type": "Feature", "properties": {}, "geometry": {"type": "Point", "coordinates": [0.0, 0.0]}},
                {"type": "Feature", "properties": {}, "geometry": {"type": "Point", "coordinates": [0.0004, -0.0003]}}
            ]
        });
        let poly = json!({
            "type": "Feature",
            "properties": {},
            "geometry": {"type": "Polygon", "coordinates": [[[-0.002, -0.002], [0.002, -0.002], [0.002, 0.002], [-0.002, 0.002], [-0.002, -0.002]]]}
        });
        // Opaque fill ABOVE heatmap in style order is drawn in the opaque pass, so `reapply`
        // must re-blend the heatmap over non-occluded pixels while keeping the fill opaque on top.
        let style = json!({
            "version": 8,
            "sources": {
                "p": {"type": "geojson", "data": pts},
                "f": {"type": "geojson", "data": poly}
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#ffffff"}},
                {"id": "base", "type": "fill", "source": "f", "paint": {"fill-color": "#204060"}},
                {"id": "heat", "type": "heatmap", "source": "p", "paint": {
                    "heatmap-radius": 24,
                    "heatmap-opacity": 0.75,
                    "heatmap-color": ["interpolate", ["linear"], ["heatmap-density"],
                        0, "rgba(0,0,0,0)", 0.5, "rgba(255,128,0,0.8)", 1, "rgba(255,0,0,1)"]
                }}
            ]
        });
        let view = View {
            center: [0.0, 0.0],
            zoom: 15.0,
            bearing: 0.0,
            width: 128,
            height: 128,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let img = Renderer::new(&style.to_string(), view).unwrap().render().unwrap();
        // Center pixel sits over the opaque fill (#204060 = [32, 64, 96]) AND the heatmap peak:
        // red rises well above blue, and matches a non-opaque-pass base within rounding.
        let c = (64 * 128 + 64) * 4;
        assert!(
            img[c] > 90 && img[c] > img[c + 2] + 30,
            "expected heatmap blended over opaque fill at center, got {:?}",
            &img[c..c + 4]
        );
        let mut translucent_base = style.clone();
        translucent_base["layers"][1]["paint"]["fill-opacity"] = json!(0.999);
        let ref_img = Renderer::new(&translucent_base.to_string(), view).unwrap().render().unwrap();
        let max_reapply_diff = img.iter().zip(&ref_img).map(|(&a, &b)| a.abs_diff(b)).max().unwrap_or(0);
        assert!(max_reapply_diff <= 2, "opaque-pass heatmap differed from translucent base by {max_reapply_diff}");
        // Compare against a 180-degree rotated view (takes the non-axis-aligned triangle path) for point at origin.
        let mut rot_view = view;
        rot_view.bearing = 180.0;
        let single_style = json!({
            "version": 8,
            "sources": {"p": {"type": "geojson", "data": {"type": "Feature", "properties": {}, "geometry": {"type": "Point", "coordinates": [0.0, 0.0]}}}},
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#ffffff"}},
                {"id": "heat", "type": "heatmap", "source": "p", "paint": {
                    "heatmap-radius": 20,
                    "heatmap-color": ["interpolate", ["linear"], ["heatmap-density"], 0, "rgba(0,0,0,0)", 1, "rgba(0,0,255,1)"]
                }}
            ]
        });
        let a = Renderer::new(&single_style.to_string(), view).unwrap().render().unwrap();
        let b = Renderer::new(&single_style.to_string(), rot_view).unwrap().render().unwrap();
        let mut max_diff = 0i32;
        for y in 0..128 {
            for x in 0..128 {
                let ia = (y * 128 + x) * 4;
                let ib = ((127 - y) * 128 + (127 - x)) * 4;
                for ch in 0..4 {
                    max_diff = max_diff.max((i32::from(a[ia + ch]) - i32::from(b[ib + ch])).abs());
                }
            }
        }
        assert!(max_diff <= 2, "separable Gaussian differed from triangle path by {max_diff}");
    }

    #[test]
    fn half_float_rounding() {
        fn reference(x: f32) -> f32 {
            let a = x.abs();
            if !a.is_finite() || a >= 65520.0 {
                return if x.is_nan() { x } else { f32::INFINITY.copysign(x) };
            }
            let step = if a < 2f32.powi(-14) { 2f32.powi(-24) } else { 2f32.powi(a.log2().floor() as i32 - 10) };
            (x / step).round_ties_even() * step
        }
        assert_eq!(f16(1.0), 1.0);
        assert_eq!(f16(1.0 + 1.0 / 4096.0), 1.0);
        assert_eq!(f16(1.0 + 3.0 / 2048.0), 1.0 + 2.0 / 1024.0);
        assert_eq!(f16(1e-9), 0.0);
        assert!(f16(f32::NAN).is_nan());
        for v in [0.0f32, -0.0, f32::INFINITY, f32::NEG_INFINITY, 65504.0, 65520.0, 65536.0] {
            assert_eq!(f16(v).to_bits(), reference(v).to_bits(), "{v}");
        }
        for exp in -25i32..16 {
            let base = 2.0f32.powi(exp);
            for m in [0u32, 1, 2, 3, 511, 512, 1022, 1023] {
                let b = (base * (1.0 + m as f32 / 1024.0)).to_bits();
                for delta in [-0x2000i32, -0x1001, -0x1000, -0x0fff, -1, 0, 1, 0x0fff, 0x1000, 0x1001, 0x2000] {
                    let Some(nb) = b.checked_add_signed(delta) else { continue };
                    if nb <= 0x7fff_ffff {
                        let v = f32::from_bits(nb);
                        assert_eq!(f16(v).to_bits(), reference(v).to_bits(), "v={v} ({nb:#x})");
                        assert_eq!(f16(-v).to_bits(), reference(-v).to_bits(), "v=-{v} ({nb:#x})");
                    }
                }
            }
        }
    }
}
