//! Raster layers (raster tiles and image sources): MapLibre's `raster` shaders.

use super::raster;
use super::raster::{Mask, Target};
use super::{Ctx, EXTENT, num};
use crate::image::{Filter, Texture};
use crate::style::Layer;
use crate::tile::{RenderTile, TileId};

type P = [f64; 2];

/// Parent fallback texture blended underneath a newly loaded child tile during `raster-fade-duration`.
#[derive(Clone, Copy)]
pub struct ParentFade<'a> {
    pub tex: &'a Texture,
    /// Ancestor tile ID (`parent_id.z < child.z`).
    pub parent_id: TileId,
    /// Crossfade progress in `[0.0, 1.0)`: `0.0` shows parent, `1.0` shows child.
    pub t: f32,
}

/// Raster paint uniforms (`rasterUniformValues`).
pub struct RasterParams {
    opacity: f32,
    brightness_low: f32,
    brightness_high: f32,
    saturation: f32,
    contrast: f32,
    spin: [f32; 3],
    mag: Filter,
    pub fade_duration: f64,
}

impl RasterParams {
    pub fn new(layer: &Layer, ctx: &Ctx) -> Option<RasterParams> {
        let t = super::dummy_tile();
        let p = |n: crate::expression::style::Paint| ctx.paint(layer, n, None, &t);
        let opacity = num(&p(crate::expression::style::Paint::RasterOpacity)) as f32;
        if opacity == 0.0 {
            return None;
        }
        let hue = num(&p(crate::expression::style::Paint::RasterHueRotate)).to_radians();
        let (s, c) = hue.sin_cos();
        let sat = num(&p(crate::expression::style::Paint::RasterSaturation));
        let con = num(&p(crate::expression::style::Paint::RasterContrast));
        let nearest = p(crate::expression::style::Paint::Resampling).as_str() == Some("nearest")
            || p(crate::expression::style::Paint::RasterResampling).as_str() == Some("nearest");
        Some(RasterParams {
            opacity,
            brightness_low: num(&p(crate::expression::style::Paint::RasterBrightnessMin)) as f32,
            brightness_high: num(&p(crate::expression::style::Paint::RasterBrightnessMax)) as f32,
            saturation: (if sat > 0.0 { 1.0 - 1.0 / (1.001 - sat) } else { -sat }) as f32,
            contrast: (if con > 0.0 { 1.0 / (1.0 - con) } else { 1.0 + con }) as f32,
            spin: [
                ((2.0 * c + 1.0) / 3.0) as f32,
                ((-(3f64.sqrt()) * s - c + 1.0) / 3.0) as f32,
                ((3f64.sqrt() * s - c + 1.0) / 3.0) as f32,
            ],
            mag: if nearest { Filter::Nearest } else { Filter::Linear },
            fade_duration: num(&p(crate::expression::style::Paint::RasterFadeDuration)).max(0.0),
        })
    }

    fn neutral_color(&self) -> bool {
        self.spin == [1.0, 0.0, 0.0]
            && self.saturation == 0.0
            && self.contrast == 1.0
            && self.brightness_low == 0.0
            && self.brightness_high == 1.0
    }

    /// Fragment shader on a premultiplied texel.
    fn shade(&self, texel: [f32; 4], neutral: bool) -> [f32; 4] {
        if neutral && texel[3] == 1.0 {
            // Even unit contrast rounds dark samples when subtracting 0.5.
            // Translucent texels also need the original division by alpha.
            let channel = |v: f32| ((v - 0.5) + 0.5) * self.opacity;
            return [channel(texel[0]), channel(texel[1]), channel(texel[2]), self.opacity];
        }
        let a = texel[3];
        let mut c = [texel[0], texel[1], texel[2]];
        if a > 0.0 {
            c = c.map(|v| v / a);
        }
        let alpha = a * self.opacity;
        if neutral {
            let [r, g, b] = c.map(|v| ((v - 0.5) + 0.5) * alpha);
            return [r, g, b, alpha];
        }
        let w = self.spin;
        let mut rgb = [
            c[0] * w[0] + c[1] * w[1] + c[2] * w[2],
            c[0] * w[2] + c[1] * w[0] + c[2] * w[1],
            c[0] * w[1] + c[1] * w[2] + c[2] * w[0],
        ];
        let average = (c[0] + c[1] + c[2]) / 3.0;
        rgb = rgb.map(|v| {
            let v = v + (average - v) * self.saturation;
            let v = (v - 0.5) * self.contrast + 0.5;
            (self.brightness_low + (self.brightness_high - self.brightness_low) * v) * alpha
        });
        [rgb[0], rgb[1], rgb[2], alpha]
    }
}

/// A textured quad in tile units of `tile`: corners top-left, top-right, bottom-right,
/// bottom-left, and the image warp (`[perspective x, perspective y, bilinear blend]`).
pub struct Quad {
    pub tile: RenderTile,
    pub corners: [P; 4],
    pub warp: [f64; 3],
    pub subdivided: bool,
}

impl Quad {
    pub fn tile(tile: RenderTile) -> Quad {
        Quad {
            tile,
            corners: [[0.0, 0.0], [EXTENT, 0.0], [EXTENT, EXTENT], [0.0, EXTENT]],
            warp: [0.0, 0.0, 1.0],
            subdivided: false,
        }
    }
}

pub fn draw_quad(
    target: &mut Target,
    ctx: &Ctx,
    q: &Quad,
    tex: &Texture,
    params: &RasterParams,
    mask: Option<&Mask>,
    fade: Option<ParentFade<'_>>,
) {
    let to_world = ctx.tile_to_world(&q.tile);
    let off = ctx.transform.aligned_offset();
    let [tl, tr, br, bl] = q.corners;
    let w = q.warp;
    // Vertex shader for a mesh vertex at fractional tile position `f`.
    let vertex = |f: P| -> (P, [f32; 3]) {
        let lerp = |a: P, b: P, t: f64| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
        let bilinear = lerp(lerp(tl, tr, f[0]), lerp(bl, br, f[0]), f[1]);
        let den = w[0] * f[0] + w[1] * f[1] + 1.0;
        let across = [tr[0] - tl[0] + w[0] * tr[0], tr[1] - tl[1] + w[0] * tr[1]];
        let down = [bl[0] - tl[0] + w[1] * bl[0], bl[1] - tl[1] + w[1] * bl[1]];
        let projective =
            [(across[0] * f[0] + down[0] * f[1] + tl[0]) / den, (across[1] * f[0] + down[1] * f[1] + tl[1]) / den];
        let pos = lerp(projective, bilinear, w[2]);
        let wp = to_world(pos);
        let s = ctx.transform.world_to_screen([wp[0] + off[0], wp[1] + off[1]]);
        let ratio = 1.0 / den + (1.0 - 1.0 / den) * w[2];
        (s, [(f[0] * ratio) as f32, (f[1] * ratio) as f32, ratio as f32])
    };
    let g = if q.subdivided { 16 } else { 1 };
    let verts: Vec<(P, [f32; 3])> =
        (0..=g).flat_map(|y| (0..=g).map(move |x| [x as f64 / g as f64, y as f64 / g as f64])).map(vertex).collect();
    let (tw, th) = tex.size();
    let neutral = params.neutral_color();
    let fade_uv = fade.and_then(|f| {
        let child = q.tile.canonical;
        let dz = child.z.checked_sub(f.parent_id.z).filter(|&d| d > 0)?;
        let scale = 1.0 / (1u64 << dz) as f64;
        let ox = (child.x as u64 - ((f.parent_id.x as u64) << dz)) as f64 * scale;
        let oy = (child.y as u64 - ((f.parent_id.y as u64) << dz)) as f64 * scale;
        let (pw, ph) = f.tex.size();
        Some((f, scale, ox, oy, pw as f64 * scale, ph as f64 * scale))
    });
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let shade4 = simd::Shade::new(params, neutral);
    for y in 0..g {
        for x in 0..g {
            let v0 = y * (g + 1) + x;
            let (v1, v2, v3) = (v0 + 1, v0 + g + 1, v0 + g + 2);
            for tri in [[v1, v0, v2], [v1, v2, v3]] {
                let p = tri.map(|i| verts[i].0);
                let v = tri.map(|i| verts[i].1);
                let lambda = mip_lambda(p, v, tw as f64, th as f64);
                if let Some((f, scale, ox, oy, ptw, pth)) = fade_uv {
                    let parent_lambda = mip_lambda(p, v, ptw, pth);
                    let k = f.t;
                    let inv = 1.0 - k;
                    let mut shade = |t: &[f32; 3]| {
                        let u = t[0] / t[2];
                        let vv = t[1] / t[2];
                        let child_texel = tex.sample(u, vv, params.mag, Filter::Linear, lambda);
                        let pu = (ox + u as f64 * scale) as f32;
                        let pv = (oy + vv as f64 * scale) as f32;
                        let parent_texel = f.tex.sample(pu, pv, params.mag, Filter::Linear, parent_lambda);
                        let mixed = [
                            parent_texel[0] * inv + child_texel[0] * k,
                            parent_texel[1] * inv + child_texel[1] * k,
                            parent_texel[2] * inv + child_texel[2] * k,
                            parent_texel[3] * inv + child_texel[3] * k,
                        ];
                        Some(params.shade(mixed, neutral))
                    };
                    raster::triangle(target, mask, p, v, &mut shade);
                    continue;
                }
                let mut shade = |t: &[f32; 3]| {
                    let texel = tex.sample(t[0] / t[2], t[1] / t[2], params.mag, Filter::Linear, lambda);
                    Some(params.shade(texel, neutral))
                };
                #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
                {
                    let level = tex.level(params.mag, Filter::Linear, lambda);
                    super::x4::triangle(target, mask, p, v, &mut shade, &mut |t, k| shade4.shade(level, t, k));
                }
                #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
                raster::triangle(target, mask, p, v, &mut shade);
            }
        }
    }
}

/// The raster fragment shader for four pixels of a row at once (WASM SIMD): the perspective
/// division, `Texture::sample` and `RasterParams::shade` with the same operations in the same
/// order per lane, so the image is bit for bit the scalar one.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
mod simd {
    use super::super::x4;
    use super::RasterParams;
    use crate::image::{Filter, Level};
    use core::arch::wasm32::*;

    /// `RasterParams` as vectors.
    pub struct Shade {
        neutral: bool,
        zero: v128,
        half: v128,
        three: v128,
        opacity: v128,
        spin: [v128; 3],
        saturation: v128,
        contrast: v128,
        low: v128,
        /// `brightness_high - brightness_low`.
        range: v128,
    }

    impl Shade {
        pub fn new(p: &RasterParams, neutral: bool) -> Shade {
            let f = |x: f32| f32x4_splat(std::hint::black_box(x));
            Shade {
                neutral,
                zero: f(0.0),
                half: f(0.5),
                three: f(3.0),
                opacity: f(p.opacity),
                spin: p.spin.map(f),
                saturation: f(p.saturation),
                contrast: f(p.contrast),
                low: f(p.brightness_low),
                range: f(p.brightness_high - p.brightness_low),
            }
        }

        /// The texture `level` (`Texture::level`) sampled at varyings `t` and shaded.
        #[inline]
        pub fn shade(&self, level: (&Level, Filter), t: &[v128; 3], k: &x4::K) -> x4::Shaded {
            let c = self.shade_uv(level, f32x4_div(t[0], t[2]), f32x4_div(t[1], t[2]), k);
            x4::Shaded { draw: u32x4_splat(u32::MAX), c, uniform: None }
        }

        /// The texture `level` sampled at normalized coordinates `(u, v)` and shaded.
        #[inline]
        pub fn shade_uv(&self, level: (&Level, Filter), u: v128, v: v128, k: &x4::K) -> [v128; 4] {
            let texel = x4::sample(level, u, v, k);
            let a = texel[3];
            if self.neutral && i32x4_all_true(f32x4_eq(a, f32x4_splat(1.0))) {
                let channel = |v| f32x4_mul(f32x4_add(f32x4_sub(v, self.half), self.half), self.opacity);
                return [channel(texel[0]), channel(texel[1]), channel(texel[2]), self.opacity];
            }
            let lit = f32x4_gt(a, self.zero);
            let c: [v128; 3] = std::array::from_fn(|i| v128_bitselect(f32x4_div(texel[i], a), texel[i], lit));
            let alpha = f32x4_mul(a, self.opacity);
            if self.neutral {
                let [r, g, b] = c.map(|v| f32x4_mul(f32x4_add(f32x4_sub(v, self.half), self.half), alpha));
                return [r, g, b, alpha];
            }
            let w = self.spin;
            let dot = |x: v128, y: v128, z: v128| {
                f32x4_add(f32x4_add(f32x4_mul(c[0], x), f32x4_mul(c[1], y)), f32x4_mul(c[2], z))
            };
            let rgb = [dot(w[0], w[1], w[2]), dot(w[2], w[0], w[1]), dot(w[1], w[2], w[0])];
            let average = f32x4_div(f32x4_add(f32x4_add(c[0], c[1]), c[2]), self.three);
            let rgb = rgb.map(|v| {
                let v = f32x4_add(v, f32x4_mul(f32x4_sub(average, v), self.saturation));
                let v = f32x4_add(f32x4_mul(f32x4_sub(v, self.half), self.contrast), self.half);
                f32x4_mul(f32x4_add(self.low, f32x4_mul(self.range, v)), alpha)
            });
            [rgb[0], rgb[1], rgb[2], alpha]
        }
    }
}

#[inline(always)]
fn wrap_unit(x: f64) -> f64 {
    if (0.0..1.0).contains(&x) { x } else { x - x.floor() }
}

/// Sample tiled raster textures directly at each output pixel of a projected or globe `warp`,
/// bypassing the intermediate Mercator picture and using per-pixel Jacobian mipmap LOD.
pub fn draw_direct_tiled<'a>(
    dst: &mut Target,
    warp: &crate::reproject::Warp,
    tiles: &[(TileId, &'a Texture)],
    params: &RasterParams,
    fades: &crate::hash::HashMap<TileId, ParentFade<'a>>,
) -> bool {
    if tiles.is_empty() {
        return false;
    }
    let mut zooms: Vec<u8> = tiles.iter().map(|(id, _)| id.z).collect();
    zooms.sort_unstable_by(|a, b| b.cmp(a));
    zooms.dedup();
    let mut by_id: crate::hash::HashMap<(u8, u32, u32), &'a Texture> = crate::hash::HashMap::default();
    for &(id, tex) in tiles {
        by_id.insert((id.z, id.x, id.y), tex);
    }
    let ([w, h], m) = (warp.size, warp.margin);
    let inner_w = w.saturating_sub(2 * m);
    let inner_h = h.saturating_sub(2 * m);
    if inner_w == 0 || inner_h == 0 {
        return false;
    }
    let globe = warp.is_globe();
    let neutral = params.neutral_color();
    let single_zoom = (zooms.len() == 1).then_some(zooms[0]);
    if fades.is_empty()
        && let Some(mesh) = warp.globe_screen_mesh()
    {
        draw_globe_mesh_tiled(dst, mesh, m, inner_w, inner_h, &zooms, single_zoom, &by_id, params, neutral);
        return true;
    }
    let mut prev: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    let mut curr: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    let mut next: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    warp.fill_inner_world_row(m, &mut curr);
    let diff = |a: [f64; 2], b: [f64; 2]| -> [f64; 2] {
        let mut dx = b[0] - a[0];
        if dx > 0.5 {
            dx -= 1.0;
        } else if dx < -0.5 {
            dx += 1.0;
        }
        [dx, b[1] - a[1]]
    };
    let smaller = |a: [f64; 2], b: [f64; 2]| {
        if a[0] * a[0] + a[1] * a[1] <= b[0] * b[0] + b[1] * b[1] { a } else { b }
    };
    let mut last_tile: Option<(u8, u32, u32, &'a Texture)> = None;
    let resolve = |z: u8,
                   mx: f64,
                   my: f64,
                   last_tile: &mut Option<(u8, u32, u32, &'a Texture)>|
     -> Option<(u8, f64, f64, f64, u32, u32, &'a Texture)> {
        let n = 1u32 << z;
        let mask = n - 1;
        let scale = n as f64;
        let fx = mx * scale;
        let fy = my * scale;
        let tx = (fx as u32) & mask;
        let ty = (fy as u32).min(mask);
        let tex = match *last_tile {
            Some((lz, lx, ly, t)) if lz == z && lx == tx && ly == ty => Some(t),
            _ => by_id.get(&(z, tx, ty)).copied().inspect(|&t| *last_tile = Some((z, tx, ty, t))),
        }?;
        Some((z, scale, fx, fy, tx, ty, tex))
    };
    let pixel_lambda = |row: usize,
                        col: usize,
                        p: [f64; 2],
                        prev: &[[f64; 2]],
                        curr: &[[f64; 2]],
                        next: &[[f64; 2]],
                        has_next: bool,
                        scale: f64,
                        tex: &Texture|
     -> f32 {
        let at_pole = globe && (p[1] <= 1e-9 || p[1] >= 1.0 - 1e-8);
        if at_pole {
            return 0.0;
        }
        let dm_dx = match (col > 0 && curr[col - 1][0].is_finite(), col + 1 < inner_w && curr[col + 1][0].is_finite()) {
            (true, true) => smaller(diff(curr[col - 1], p), diff(p, curr[col + 1])),
            (false, true) => diff(p, curr[col + 1]),
            (true, false) => diff(curr[col - 1], p),
            (false, false) => [0.0, 0.0],
        };
        let dm_dy = match (row > 0 && prev[col][0].is_finite(), has_next && next[col][0].is_finite()) {
            (true, true) => smaller(diff(prev[col], p), diff(p, next[col])),
            (false, true) => diff(p, next[col]),
            (true, false) => diff(prev[col], p),
            (false, false) => [0.0, 0.0],
        };
        let (tw, th) = tex.size();
        let sx = scale * tw as f64;
        let sy = scale * th as f64;
        let dx_x = dm_dx[0] * sx;
        let dx_y = dm_dx[1] * sy;
        let dy_x = dm_dy[0] * sx;
        let dy_y = dm_dy[1] * sy;
        let rho2 = (dx_x * dx_x + dx_y * dx_y).max(dy_x * dy_x + dy_y * dy_y);
        if rho2 <= 1.0 {
            0.0
        } else if rho2 <= 2.0 {
            0.25
        } else {
            0.5 * rho2.log2() as f32
        }
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let (s4, k_simd) = (simd::Shade::new(params, neutral), super::x4::K::new());
    for row in 0..inner_h {
        let y = m + row;
        let has_next = row + 1 < inner_h;
        if has_next {
            warp.fill_inner_world_row(y + 1, &mut next);
        } else {
            next.clear();
        }
        let row_base = y * dst.w + m;
        let mut col = 0usize;
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        if fades.is_empty() {
            use core::arch::wasm32::*;
            let interior_row = row > 0 && has_next;
            while col + 4 <= inner_w {
                let mut ok = true;
                let mut shared_tile: Option<(u8, u32, u32, &'a Texture)> = None;
                let mut shared_level: Option<(&'a crate::image::Level, Filter)> = None;
                let mut us = [0.0f32; 4];
                let mut vs = [0.0f32; 4];
                // Fast path: 4 interior pixels in a single zoom tile with magnified/1:1 Jacobian (lambda == 0).
                if let Some(z) = single_zoom
                    && interior_row
                    && col > 0
                    && col + 4 < inner_w
                {
                    let (p0, p1, p2, p3) = (curr[col], curr[col + 1], curr[col + 2], curr[col + 3]);
                    let all_ok = p0[0].is_finite()
                        && p1[0].is_finite()
                        && p2[0].is_finite()
                        && p3[0].is_finite()
                        && if globe {
                            p0[1].is_finite() && p1[1].is_finite() && p2[1].is_finite() && p3[1].is_finite()
                        } else {
                            (0.0..1.0).contains(&p0[1])
                                && (0.0..1.0).contains(&p1[1])
                                && (0.0..1.0).contains(&p2[1])
                                && (0.0..1.0).contains(&p3[1])
                        };
                    if all_ok {
                        let n = 1u32 << z;
                        let mask = n - 1;
                        let scale = n as f64;
                        let mx0 = wrap_unit(p0[0]);
                        let mx3 = wrap_unit(p3[0]);
                        let my0 = if globe { p0[1].clamp(0.0, 1.0 - 1e-12) } else { p0[1] };
                        let my3 = if globe { p3[1].clamp(0.0, 1.0 - 1e-12) } else { p3[1] };
                        let (fx0, fy0) = (mx0 * scale, my0 * scale);
                        let (fx3, fy3) = (mx3 * scale, my3 * scale);
                        let (tx0, ty0) = ((fx0 as u32) & mask, (fy0 as u32).min(mask));
                        let (tx3, ty3) = ((fx3 as u32) & mask, (fy3 as u32).min(mask));
                        if tx0 == tx3
                            && ty0 == ty3
                            && (p3[0] - p0[0]).abs() < 0.25
                            && let Some(tex) = match last_tile {
                                Some((lz, lx, ly, t)) if lz == z && lx == tx0 && ly == ty0 => Some(t),
                                _ => {
                                    by_id.get(&(z, tx0, ty0)).copied().inspect(|&t| last_tile = Some((z, tx0, ty0, t)))
                                }
                            }
                        {
                            let mx1 = wrap_unit(p1[0]);
                            let mx2 = wrap_unit(p2[0]);
                            let my1 = if globe { p1[1].clamp(0.0, 1.0 - 1e-12) } else { p1[1] };
                            let my2 = if globe { p2[1].clamp(0.0, 1.0 - 1e-12) } else { p2[1] };
                            let (fx1, fy1) = (mx1 * scale, my1 * scale);
                            let (fx2, fy2) = (mx2 * scale, my2 * scale);
                            let same_mid = ((fx1 as u32) & mask) == tx0
                                && ((fy1 as u32).min(mask)) == ty0
                                && ((fx2 as u32) & mask) == tx0
                                && ((fy2 as u32).min(mask)) == ty0;
                            if same_mid {
                                // Check whether all 4 pixels are guaranteed magnified (rho2 <= 1.0 => lambda = 0).
                                let (tw, th) = tex.size();
                                let (sx, sy) = (scale * tw as f64, scale * th as f64);
                                let pl = curr[col - 1];
                                let pr = curr[col + 4];
                                let mut mag_all = pl[0].is_finite() && pr[0].is_finite();
                                if mag_all {
                                    let steps_x = [
                                        [p0[0] - pl[0], p0[1] - pl[1]],
                                        [p1[0] - p0[0], p1[1] - p0[1]],
                                        [p2[0] - p1[0], p2[1] - p1[1]],
                                        [p3[0] - p2[0], p3[1] - p2[1]],
                                        [pr[0] - p3[0], pr[1] - p3[1]],
                                    ];
                                    for d in steps_x {
                                        let a = d[0] * sx;
                                        let b = d[1] * sy;
                                        if d[0].abs() >= 0.5 || a * a + b * b > 1.0 {
                                            mag_all = false;
                                            break;
                                        }
                                    }
                                }
                                if mag_all {
                                    for j in 0..4 {
                                        let c_idx = col + j;
                                        let (pu, pd, pm) = (prev[c_idx], next[c_idx], curr[c_idx]);
                                        if !(pu[0].is_finite() && pd[0].is_finite()) {
                                            mag_all = false;
                                            break;
                                        }
                                        let du = [pm[0] - pu[0], pm[1] - pu[1]];
                                        let dd = [pd[0] - pm[0], pd[1] - pm[1]];
                                        if du[0].abs() >= 0.5 || dd[0].abs() >= 0.5 {
                                            mag_all = false;
                                            break;
                                        }
                                        let nu = (du[0] * sx).powi(2) + (du[1] * sy).powi(2);
                                        let nd = (dd[0] * sx).powi(2) + (dd[1] * sy).powi(2);
                                        if nu.min(nd) > 1.0 {
                                            mag_all = false;
                                            break;
                                        }
                                    }
                                }
                                if mag_all {
                                    let lvl = tex.level(params.mag, Filter::Linear, 0.0);
                                    let tx_f = tx0 as f64;
                                    let ty_f = ty0 as f64;
                                    let c = s4.shade_uv(
                                        lvl,
                                        f32x4(
                                            (fx0 - tx_f).clamp(0.0, 1.0) as f32,
                                            (fx1 - tx_f).clamp(0.0, 1.0) as f32,
                                            (fx2 - tx_f).clamp(0.0, 1.0) as f32,
                                            (fx3 - tx_f).clamp(0.0, 1.0) as f32,
                                        ),
                                        f32x4(
                                            (fy0 - ty_f).clamp(0.0, 1.0) as f32,
                                            (fy1 - ty_f).clamp(0.0, 1.0) as f32,
                                            (fy2 - ty_f).clamp(0.0, 1.0) as f32,
                                            (fy3 - ty_f).clamp(0.0, 1.0) as f32,
                                        ),
                                        &k_simd,
                                    );
                                    super::x4::blend_row4(dst, row_base + col, c);
                                    col += 4;
                                    continue;
                                }
                            }
                        }
                    }
                }
                for j in 0..4 {
                    let c_idx = col + j;
                    let p = curr[c_idx];
                    if !(p[0].is_finite() && p[1].is_finite()) {
                        ok = false;
                        break;
                    }
                    let my = if globe {
                        p[1].clamp(0.0, 1.0 - 1e-12)
                    } else if (0.0..1.0).contains(&p[1]) {
                        p[1]
                    } else {
                        ok = false;
                        break;
                    };
                    let mx = wrap_unit(p[0]);
                    let hit = if let Some(z) = single_zoom {
                        resolve(z, mx, my, &mut last_tile)
                    } else {
                        zooms.iter().find_map(|&z| resolve(z, mx, my, &mut last_tile))
                    };
                    let Some((z, scale, fx, fy, tx, ty, tex)) = hit else {
                        ok = false;
                        break;
                    };
                    if let Some((sz, sx, sy, _)) = shared_tile {
                        if sz != z || sx != tx || sy != ty {
                            ok = false;
                            break;
                        }
                    } else {
                        shared_tile = Some((z, tx, ty, tex));
                    }
                    let lambda = pixel_lambda(row, c_idx, p, &prev, &curr, &next, has_next, scale, tex);
                    let lvl = tex.level(params.mag, Filter::Linear, lambda);
                    if let Some((l0, f0)) = shared_level {
                        if !std::ptr::eq(l0, lvl.0) || f0 != lvl.1 {
                            ok = false;
                            break;
                        }
                    } else {
                        shared_level = Some(lvl);
                    }
                    us[j] = (fx - tx as f64).clamp(0.0, 1.0) as f32;
                    vs[j] = (fy - ty as f64).clamp(0.0, 1.0) as f32;
                }
                if ok && let Some(lvl) = shared_level {
                    let c =
                        s4.shade_uv(lvl, f32x4(us[0], us[1], us[2], us[3]), f32x4(vs[0], vs[1], vs[2], vs[3]), &k_simd);
                    super::x4::blend_row4(dst, row_base + col, c);
                    col += 4;
                    continue;
                }
                for j in 0..4 {
                    let c_idx = col + j;
                    let p = curr[c_idx];
                    if !(p[0].is_finite() && p[1].is_finite()) {
                        continue;
                    }
                    let my = if globe {
                        p[1].clamp(0.0, 1.0 - 1e-12)
                    } else if (0.0..1.0).contains(&p[1]) {
                        p[1]
                    } else {
                        continue;
                    };
                    let mx = wrap_unit(p[0]);
                    let hit = if let Some(z) = single_zoom {
                        resolve(z, mx, my, &mut last_tile)
                    } else {
                        zooms.iter().find_map(|&z| resolve(z, mx, my, &mut last_tile))
                    };
                    let Some((_, scale, fx, fy, tx, ty, tex)) = hit else { continue };
                    let lambda = pixel_lambda(row, c_idx, p, &prev, &curr, &next, has_next, scale, tex);
                    let u = (fx - tx as f64).clamp(0.0, 1.0) as f32;
                    let v = (fy - ty as f64).clamp(0.0, 1.0) as f32;
                    let texel = tex.sample(u, v, params.mag, Filter::Linear, lambda);
                    dst.blend(row_base + c_idx, params.shade(texel, neutral));
                }
                col += 4;
            }
        }
        while col < inner_w {
            let p = curr[col];
            if p[0].is_finite() && p[1].is_finite() {
                let my_opt = if globe {
                    Some(p[1].clamp(0.0, 1.0 - 1e-12))
                } else if (0.0..1.0).contains(&p[1]) {
                    Some(p[1])
                } else {
                    None
                };
                if let Some(my) = my_opt {
                    let mx = wrap_unit(p[0]);
                    let hit = if let Some(z) = single_zoom {
                        resolve(z, mx, my, &mut last_tile)
                    } else {
                        zooms.iter().find_map(|&z| resolve(z, mx, my, &mut last_tile))
                    };
                    if let Some((z, scale, fx, fy, tx, ty, tex)) = hit {
                        let lambda = pixel_lambda(row, col, p, &prev, &curr, &next, has_next, scale, tex);
                        let u = (fx - tx as f64).clamp(0.0, 1.0) as f32;
                        let v = (fy - ty as f64).clamp(0.0, 1.0) as f32;
                        let mut texel = tex.sample(u, v, params.mag, Filter::Linear, lambda);
                        if let Some(fade) = fades.get(&TileId { z, x: tx, y: ty }) {
                            let p_scale = (1u32 << fade.parent_id.z) as f64;
                            let pu = (mx * p_scale - fade.parent_id.x as f64).clamp(0.0, 1.0) as f32;
                            let pv = (my * p_scale - fade.parent_id.y as f64).clamp(0.0, 1.0) as f32;
                            let p_lambda = pixel_lambda(row, col, p, &prev, &curr, &next, has_next, p_scale, fade.tex);
                            let parent_texel = fade.tex.sample(pu, pv, params.mag, Filter::Linear, p_lambda);
                            let k = fade.t;
                            let inv = 1.0 - k;
                            texel = [
                                parent_texel[0] * inv + texel[0] * k,
                                parent_texel[1] * inv + texel[1] * k,
                                parent_texel[2] * inv + texel[2] * k,
                                parent_texel[3] * inv + texel[3] * k,
                            ];
                        }
                        dst.blend(row_base + col, params.shade(texel, neutral));
                    }
                }
            }
            col += 1;
        }
        std::mem::swap(&mut prev, &mut curr);
        std::mem::swap(&mut curr, &mut next);
    }
    true
}

/// Sample an image source directly at each output pixel of a projected or globe `warp`,
/// inverting its projective/bilinear Mercator quad without an intermediate Mercator picture.
pub fn draw_direct_image(
    dst: &mut Target,
    warp: &crate::reproject::Warp,
    corners: [P; 4],
    warp_params: [f64; 3],
    tex: &Texture,
    params: &RasterParams,
) -> bool {
    let [tl, tr, br, bl] = corners;
    let [wx, wy, blend] = warp_params;
    let min_x = corners.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
    let max_x = corners.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
    let min_y = corners.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
    let max_y = corners.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
    if !(min_x.is_finite() && max_x.is_finite() && min_y.is_finite() && max_y.is_finite())
        || max_x <= min_x
        || max_y <= min_y
    {
        return false;
    }
    let ([w, h], m) = (warp.size, warp.margin);
    let inner_w = w.saturating_sub(2 * m);
    let inner_h = h.saturating_sub(2 * m);
    if inner_w == 0 || inner_h == 0 {
        return false;
    }
    let across = [tr[0] - tl[0] + wx * tr[0], tr[1] - tl[1] + wx * tr[1]];
    let down = [bl[0] - tl[0] + wy * bl[0], bl[1] - tl[1] + wy * bl[1]];
    // Inverse of the projective homography H: [across, down, tl; wx, wy, 1].
    let (a00, a01, a02) = (across[0], down[0], tl[0]);
    let (a10, a11, a12) = (across[1], down[1], tl[1]);
    let (a20, a21, a22) = (wx, wy, 1.0);
    let c00 = a11 * a22 - a12 * a21;
    let c01 = -(a10 * a22 - a12 * a20);
    let c02 = a10 * a21 - a11 * a20;
    let det_h = a00 * c00 + a01 * c01 + a02 * c02;
    let inv_h = (det_h.abs() > 1e-18).then(|| {
        let c10 = -(a01 * a22 - a02 * a21);
        let c11 = a00 * a22 - a02 * a20;
        let c12 = -(a00 * a21 - a01 * a20);
        let c20 = a01 * a12 - a02 * a11;
        let c21 = -(a00 * a12 - a02 * a10);
        let c22 = a00 * a11 - a01 * a10;
        [
            [c00 / det_h, c10 / det_h, c20 / det_h],
            [c01 / det_h, c11 / det_h, c21 / det_h],
            [c02 / det_h, c12 / det_h, c22 / det_h],
        ]
    });
    let parallelogram =
        (tl[0] + br[0] - tr[0] - bl[0]).abs() <= 1e-12 && (tl[1] + br[1] - tr[1] - bl[1]).abs() <= 1e-12;
    let exact_homography = (blend == 0.0 || parallelogram) && inv_h.is_some();
    // Forward map P(u, v) and its Jacobian dP/d(u, v) = [[dx/du, dx/dv], [dy/du, dy/dv]].
    let eval_pos_jac = |u: f64, v: f64| -> ([f64; 2], [[f64; 2]; 2]) {
        let den = wx * u + wy * v + 1.0;
        let inv_d = 1.0 / den;
        let px = (across[0] * u + down[0] * v + tl[0]) * inv_d;
        let py = (across[1] * u + down[1] * v + tl[1]) * inv_d;
        let p_du = [(across[0] - px * wx) * inv_d, (across[1] - py * wx) * inv_d];
        let p_dv = [(down[0] - px * wy) * inv_d, (down[1] - py * wy) * inv_d];
        if blend == 0.0 {
            return ([px, py], [[p_du[0], p_dv[0]], [p_du[1], p_dv[1]]]);
        }
        let bx = (1.0 - v) * (tl[0] + (tr[0] - tl[0]) * u) + v * (bl[0] + (br[0] - bl[0]) * u);
        let by = (1.0 - v) * (tl[1] + (tr[1] - tl[1]) * u) + v * (bl[1] + (br[1] - bl[1]) * u);
        let b_du =
            [(1.0 - v) * (tr[0] - tl[0]) + v * (br[0] - bl[0]), (1.0 - v) * (tr[1] - tl[1]) + v * (br[1] - bl[1])];
        let b_dv = [
            (bl[0] - tl[0]) + ((br[0] - bl[0]) - (tr[0] - tl[0])) * u,
            (bl[1] - tl[1]) + ((br[1] - bl[1]) - (tr[1] - tl[1])) * u,
        ];
        let mix = |a: f64, b: f64| a + (b - a) * blend;
        (
            [mix(px, bx), mix(py, by)],
            [[mix(p_du[0], b_du[0]), mix(p_dv[0], b_dv[0])], [mix(p_du[1], b_du[1]), mix(p_dv[1], b_dv[1])]],
        )
    };
    let invert = |x: f64, y: f64| -> Option<(f64, f64)> {
        if let Some(inv) = inv_h {
            let w_den = inv[2][0] * x + inv[2][1] * y + inv[2][2];
            if exact_homography {
                if w_den <= 0.0 {
                    return None;
                }
                let u = (inv[0][0] * x + inv[0][1] * y + inv[0][2]) / w_den;
                let v = (inv[1][0] * x + inv[1][1] * y + inv[1][2]) / w_den;
                return ((0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v)).then_some((u, v));
            }
            let (mut u, mut v) = if w_den.abs() > 1e-12 {
                (
                    ((inv[0][0] * x + inv[0][1] * y + inv[0][2]) / w_den).clamp(-0.5, 1.5),
                    ((inv[1][0] * x + inv[1][1] * y + inv[1][2]) / w_den).clamp(-0.5, 1.5),
                )
            } else {
                (0.5, 0.5)
            };
            for _ in 0..6 {
                let (p, j) = eval_pos_jac(u, v);
                let (rx, ry) = (p[0] - x, p[1] - y);
                if rx.abs() + ry.abs() < 1e-13 {
                    break;
                }
                let det = j[0][0] * j[1][1] - j[0][1] * j[1][0];
                if det.abs() < 1e-18 {
                    return None;
                }
                u -= (j[1][1] * rx - j[0][1] * ry) / det;
                v -= (-j[1][0] * rx + j[0][0] * ry) / det;
            }
            let (p, _) = eval_pos_jac(u, v);
            if (p[0] - x).abs() + (p[1] - y).abs() < 1e-9 && (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
                Some((u, v))
            } else {
                None
            }
        } else {
            let (mut u, mut v) = (0.5, 0.5);
            for _ in 0..8 {
                let (p, j) = eval_pos_jac(u, v);
                let (rx, ry) = (p[0] - x, p[1] - y);
                if rx.abs() + ry.abs() < 1e-13 {
                    break;
                }
                let det = j[0][0] * j[1][1] - j[0][1] * j[1][0];
                if det.abs() < 1e-18 {
                    return None;
                }
                u -= (j[1][1] * rx - j[0][1] * ry) / det;
                v -= (-j[1][0] * rx + j[0][0] * ry) / det;
            }
            let (p, _) = eval_pos_jac(u, v);
            ((p[0] - x).abs() + (p[1] - y).abs() < 1e-9 && (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v))
                .then_some((u, v))
        }
    };
    let globe = warp.is_globe();
    let neutral = params.neutral_color();
    let (tw, th) = tex.size();
    let (tw_f, th_f) = (tw as f64, th as f64);
    let mut prev: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    let mut curr: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    let mut next: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    warp.fill_inner_world_row(m, &mut curr);
    let diff = |a: [f64; 2], b: [f64; 2]| -> [f64; 2] {
        let mut dx = b[0] - a[0];
        if dx > 0.5 {
            dx -= 1.0;
        } else if dx < -0.5 {
            dx += 1.0;
        }
        [dx, b[1] - a[1]]
    };
    let smaller = |a: [f64; 2], b: [f64; 2]| {
        if a[0] * a[0] + a[1] * a[1] <= b[0] * b[0] + b[1] * b[1] { a } else { b }
    };
    let mut drawn = false;
    for row in 0..inner_h {
        let y = m + row;
        let has_next = row + 1 < inner_h;
        if has_next {
            warp.fill_inner_world_row(y + 1, &mut next);
        } else {
            next.clear();
        }
        let row_base = y * dst.w + m;
        for col in 0..inner_w {
            let p = curr[col];
            if !(p[0].is_finite() && p[1].is_finite()) {
                continue;
            }
            if !globe && !(0.0..=1.0).contains(&p[1]) {
                continue;
            }
            let my = p[1];
            if my < min_y || my > max_y {
                continue;
            }
            let k_min = (min_x - p[0]).ceil() as i32;
            let k_max = (max_x - p[0]).floor() as i32;
            let mut hit = None;
            for k in k_min..=k_max {
                if let Some(uv) = invert(p[0] + k as f64, my) {
                    hit = Some(uv);
                    break;
                }
            }
            let Some((u, v)) = hit else { continue };
            let lambda = if globe && (my <= 1e-9 || my >= 1.0 - 1e-8) {
                0.0
            } else {
                let dm_dx = match (
                    col > 0 && curr[col - 1][0].is_finite(),
                    col + 1 < inner_w && curr[col + 1][0].is_finite(),
                ) {
                    (true, true) => smaller(diff(curr[col - 1], p), diff(p, curr[col + 1])),
                    (false, true) => diff(p, curr[col + 1]),
                    (true, false) => diff(curr[col - 1], p),
                    (false, false) => [0.0, 0.0],
                };
                let dm_dy = match (row > 0 && prev[col][0].is_finite(), has_next && next[col][0].is_finite()) {
                    (true, true) => smaller(diff(prev[col], p), diff(p, next[col])),
                    (false, true) => diff(p, next[col]),
                    (true, false) => diff(prev[col], p),
                    (false, false) => [0.0, 0.0],
                };
                let (_, j) = eval_pos_jac(u, v);
                let det = j[0][0] * j[1][1] - j[0][1] * j[1][0];
                if det.abs() <= 1e-18 {
                    0.0
                } else {
                    let du_dx = (j[1][1] * dm_dx[0] - j[0][1] * dm_dx[1]) / det * tw_f;
                    let dv_dx = (-j[1][0] * dm_dx[0] + j[0][0] * dm_dx[1]) / det * th_f;
                    let du_dy = (j[1][1] * dm_dy[0] - j[0][1] * dm_dy[1]) / det * tw_f;
                    let dv_dy = (-j[1][0] * dm_dy[0] + j[0][0] * dm_dy[1]) / det * th_f;
                    let rho2 = (du_dx * du_dx + dv_dx * dv_dx).max(du_dy * du_dy + dv_dy * dv_dy);
                    if rho2 <= 1.0 {
                        0.0
                    } else if rho2 <= 2.0 {
                        0.25
                    } else {
                        0.5 * rho2.log2() as f32
                    }
                }
            };
            let texel = tex.sample(u as f32, v as f32, params.mag, Filter::Linear, lambda);
            dst.blend(row_base + col, params.shade(texel, neutral));
            drawn = true;
        }
        std::mem::swap(&mut prev, &mut curr);
        std::mem::swap(&mut curr, &mut next);
    }
    drawn
}

/// Sample tiled raster textures on a pure-globe view (`z < 3`) by projecting GL JS's 128-cell
/// world mesh, rasterizing in 32-row horizontal bands with exact linear span clipping, and
/// streaming directly to the mipmap sampler without allocating a full-screen coordinate table.
#[allow(clippy::too_many_arguments)]
fn draw_globe_mesh_tiled<'a>(
    dst: &mut Target,
    mesh: crate::reproject::GlobeScreenMesh,
    margin: usize,
    inner_w: usize,
    inner_h: usize,
    zooms: &[u8],
    single_zoom: Option<u8>,
    by_id: &crate::hash::HashMap<(u8, u32, u32), &'a Texture>,
    params: &RasterParams,
    neutral: bool,
) {
    const BAND: usize = 32;
    let grid_n = mesh.globe.grid_n;
    let verts = project_globe_mesh_vertices(mesh);
    let num_bands = inner_h.div_ceil(BAND);
    let mut band_bins: Vec<Vec<u32>> = (0..num_bands).map(|_| Vec::with_capacity(1024)).collect();
    bin_globe_triangles(&verts, grid_n, inner_w, inner_h, BAND, &mut band_bins);

    let band_rows = (BAND + 2).min(inner_h);
    let mut band = vec![[f64::NAN; 2]; band_rows * inner_w];
    let mut last_tile: Option<(u8, u32, u32, &'a Texture)> = None;
    let resolve = |z: u8,
                   mx: f64,
                   my: f64,
                   last_tile: &mut Option<(u8, u32, u32, &'a Texture)>|
     -> Option<(f64, f64, f64, u32, u32, &'a Texture)> {
        let n = 1u32 << z;
        let mask = n - 1;
        let scale = n as f64;
        let fx = mx * scale;
        let fy = my * scale;
        let tx = (fx as u32) & mask;
        let ty = (fy as u32).min(mask);
        let tex = match *last_tile {
            Some((lz, lx, ly, t)) if lz == z && lx == tx && ly == ty => Some(t),
            _ => by_id.get(&(z, tx, ty)).copied().inspect(|&t| *last_tile = Some((z, tx, ty, t))),
        }?;
        Some((scale, fx, fy, tx, ty, tex))
    };

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let (s4, k_simd) = (simd::Shade::new(params, neutral), super::x4::K::new());

    // Track the written span of each row, including halo rows used by mip selection.
    let mut spans = [(inner_w, 0usize); BAND + 2];
    for (b_idx, bin) in band_bins.iter().enumerate() {
        let band_y0 = b_idx * BAND;
        let band_y1 = (band_y0 + BAND).min(inner_h);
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

        for row in band_y0..band_y1 {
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

            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            {
                use core::arch::wasm32::*;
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
                        let c = s4.shade_uv(
                            lvl,
                            f32x4(us[0], us[1], us[2], us[3]),
                            f32x4(vs[0], vs[1], vs[2], vs[3]),
                            &k_simd,
                        );
                        super::x4::blend_row4(dst, row_base + start, c);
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
                        && let Some((z, tx, ty, tex)) = last_tile
                        && single_zoom == Some(z)
                        && let Some((u, v, rho2)) =
                            globe_texture_run(curr_row, next_row, prev_row, col, (z, tx, ty), tex.size(), params.mag)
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
                    let hit = if let Some(z) = single_zoom {
                        resolve(z, mx, my, &mut last_tile)
                    } else {
                        zooms.iter().find_map(|&z| resolve(z, mx, my, &mut last_tile))
                    };
                    let Some((scale, fx, fy, tx, ty, tex)) = hit else {
                        continue;
                    };
                    let rho2 =
                        globe_pixel_rho2(row, col, inner_w, p, prev_row, curr_row, next_row, has_next, scale, tex);
                    let lvl = tex.level_from_rho2(params.mag, Filter::Linear, rho2);
                    let same_lvl = run_lvl.is_some_and(|cur| std::ptr::eq(cur.0, lvl.0) && cur.1 == lvl.1);
                    if run_len > 0 && (!same_lvl || run_start + run_len != col) {
                        flush(dst, run_start, run_len, run_lvl.unwrap(), us, vs);
                        run_len = 0;
                    }
                    if run_len == 0 {
                        run_start = col;
                        run_lvl = Some(lvl);
                    }
                    us[run_len] = (fx - tx as f64).clamp(0.0, 1.0) as f32;
                    vs[run_len] = (fy - ty as f64).clamp(0.0, 1.0) as f32;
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
            #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
            {
                for (col, &p) in curr_row.iter().enumerate().take(hi).skip(lo) {
                    if !p[0].is_finite() {
                        continue;
                    }
                    let mx = wrap_unit(p[0]);
                    let my = p[1].clamp(0.0, 1.0 - 1e-12);
                    let hit = if let Some(z) = single_zoom {
                        resolve(z, mx, my, &mut last_tile)
                    } else {
                        zooms.iter().find_map(|&z| resolve(z, mx, my, &mut last_tile))
                    };
                    let Some((scale, fx, fy, tx, ty, tex)) = hit else {
                        continue;
                    };
                    let rho2 =
                        globe_pixel_rho2(row, col, inner_w, p, prev_row, curr_row, next_row, has_next, scale, tex);
                    let (lvl, filter) = tex.level_from_rho2(params.mag, Filter::Linear, rho2);
                    let u = (fx - tx as f64).clamp(0.0, 1.0) as f32;
                    let v = (fy - ty as f64).clamp(0.0, 1.0) as f32;
                    let texel = Texture::sample_level(lvl, filter, u, v);
                    dst.blend(row_base + col, params.shade(texel, neutral));
                }
            }
        }
    }
}

// Return a representative rho² only when all four samples agree on the
// level and filter. Try the base level before consulting the row above.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn globe_texture_run(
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
    let bound = |limit| globe_bounded_uv(row, below, (scale, tile.1, tile.2), ss, limit);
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
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn globe_bounded_uv(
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
        let a = x * scale - tx as f64;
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
fn diff_unit(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    let mut dx = b[0] - a[0];
    if dx > 0.5 {
        dx -= 1.0;
    } else if dx < -0.5 {
        dx += 1.0;
    }
    [dx, b[1] - a[1]]
}

#[inline(always)]
fn diff_norm2(a: [f64; 2], b: [f64; 2]) -> f64 {
    let [dx, dy] = diff_unit(a, b);
    dx * dx + dy * dy
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn globe_pixel_rho2(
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
    let has_left = col > 0 && curr[col - 1][0].is_finite();
    let has_right = col + 1 < inner_w && curr[col + 1][0].is_finite();
    let has_up = row > 0 && prev[col][0].is_finite();
    let has_down = has_next && next[col][0].is_finite();
    if tw == th {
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
        let smaller = |a: [f64; 2], b: [f64; 2]| {
            if a[0] * a[0] + a[1] * a[1] <= b[0] * b[0] + b[1] * b[1] { a } else { b }
        };
        let dm_dx = match (has_left, has_right) {
            (true, true) => smaller(diff_unit(curr[col - 1], p), diff_unit(p, curr[col + 1])),
            (false, true) => diff_unit(p, curr[col + 1]),
            (true, false) => diff_unit(curr[col - 1], p),
            (false, false) => [0.0, 0.0],
        };
        let dm_dy = match (has_up, has_down) {
            (true, true) => smaller(diff_unit(prev[col], p), diff_unit(p, next[col])),
            (false, true) => diff_unit(p, next[col]),
            (true, false) => diff_unit(prev[col], p),
            (false, false) => [0.0, 0.0],
        };
        let (sx, sy) = (scale * tw as f64, scale * th as f64);
        let (dx_x, dx_y) = (dm_dx[0] * sx, dm_dx[1] * sy);
        let (dy_x, dy_y) = (dm_dy[0] * sx, dm_dy[1] * sy);
        (dx_x * dx_x + dx_y * dx_y).max(dy_x * dy_x + dy_y * dy_y)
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
            let mut q = q0 + q_dy * yc + q_dx * xc;
            let mut uq = uq0 + uq_dy * yc + uq_dx * xc;
            let mut vq = vq0 + vq_dy * yc + vq_dx * xc;
            let (lo, hi) = &mut spans[y - buf_y0];
            *lo = (*lo).min(x0);
            *hi = (*hi).max(x1);
            let row_base = (y - buf_y0) * inner_w;
            for slot in &mut band[row_base + x0..row_base + x1] {
                let inv_q = 1.0 / q;
                *slot = [uq * inv_q, vq * inv_q];
                q += q_dx;
                uq += uq_dx;
                vq += vq_dx;
            }
        }
    }
}

/// log2 of texels per screen pixel for an (affine) triangle.
fn mip_lambda(p: [P; 3], v: [[f32; 3]; 3], tw: f64, th: f64) -> f32 {
    let t = v.map(|v| [v[0] as f64 / v[2] as f64 * tw, v[1] as f64 / v[2] as f64 * th]);
    let (e1, e2) = ([p[1][0] - p[0][0], p[1][1] - p[0][1]], [p[2][0] - p[0][0], p[2][1] - p[0][1]]);
    let (t1, t2) = ([t[1][0] - t[0][0], t[1][1] - t[0][1]], [t[2][0] - t[0][0], t[2][1] - t[0][1]]);
    let det = e1[0] * e2[1] - e1[1] * e2[0];
    if det == 0.0 {
        return 0.0;
    }
    // d(tex)/d(screen x) and d(tex)/d(screen y).
    let dx = [(t1[0] * e2[1] - t2[0] * e1[1]) / det, (t1[1] * e2[1] - t2[1] * e1[1]) / det];
    let dy = [(t2[0] * e1[0] - t1[0] * e2[0]) / det, (t2[1] * e1[0] - t1[1] * e2[0]) / det];
    let rho = (dx[0].hypot(dx[1])).max(dy[0].hypot(dy[1]));
    rho.log2() as f32
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let (u, v, rho2) = globe_texture_run(&r, &r, &[], 0, tile, size, Filter::Nearest).unwrap();
        assert_eq!(rho2, 0.);
        assert_eq!(u, [0.5, 0.5 + 1. / 256., 0.5 + 2. / 256., 0.5 + 3. / 256.]);
        assert_eq!(v, [0.5; 4]);
        let wide = row(1.25);
        assert!(globe_texture_run(&wide, &wide, &[], 0, tile, size, Filter::Nearest).is_none());
        assert!(globe_texture_run(&wide, &wide, &[], 0, tile, size, Filter::Linear).is_some());
        let minified = row(1.5);
        assert!(globe_texture_run(&minified, &minified, &[], 0, tile, size, Filter::Linear).is_none());
        assert!(globe_texture_run(&r, &r, &[], 0, tile, (256, 128), Filter::Linear).is_none());
        let seam = r.map(|[x, y]| [x - 0.25 - 3. / 512., y]);
        assert!(globe_texture_run(&seam, &seam, &[], 0, (1, 0, 0), size, Filter::Linear).is_none());
        for y in [f64::NAN, 0.25 + 2. / 512.] {
            let mut below = r;
            below[3][1] = y;
            assert!(globe_texture_run(&r, &below, &[], 0, tile, size, Filter::Linear).is_none());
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
            let (u, v, rho2) = globe_texture_run(&row, &below, &above, 0, (0, 0, 0), tex.size(), mag).unwrap();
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
        let run =
            |r: &[P; 4], a: &[P; 4], b: &[P; 4]| globe_texture_run(r, b, a, 0, (0, 0, 0), tex.size(), Filter::Linear);
        assert!(globe_texture_run(&row, &below, &[], 0, (0, 0, 0), tex.size(), Filter::Linear).is_none());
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
            globe_texture_run(row, below, above, 1, (0, 0, 0), tex.size(), Filter::Nearest)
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
    fn neutral_raster_preserves_shader_rounding() {
        let mut p = RasterParams {
            opacity: 1.0,
            brightness_low: 0.0,
            brightness_high: 1.0,
            saturation: 0.0,
            contrast: 1.0,
            spin: [1.0, 0.0, 0.0],
            mag: Filter::Linear,
            fade_duration: 0.0,
        };
        assert!(p.neutral_color());
        for opacity in [0.0, 0.37, 1.0] {
            p.opacity = opacity;
            for a in [0.0, 1.0 / 255.0, 0.37, 0.5, 254.0 / 255.0, 1.0] {
                for i in 0..=1024 {
                    let v = i as f32 / 1024.0;
                    let texel = [a * v, a * v * 0.01, a * (1.0 - v), a];
                    assert_eq!(
                        p.shade(texel, p.neutral_color()).map(f32::to_bits),
                        p.shade(texel, false).map(f32::to_bits)
                    );
                }
            }
        }
        p.spin = [1.0, 0.01, 0.0];
        assert!(!p.neutral_color());
    }

    #[test]
    fn direct_image_inverts_projective_and_bilinear_quads() {
        // 2x2 texture: TL=red, TR=green, BL=blue, BR=white.
        let img = crate::image::Image {
            w: 2,
            h: 2,
            data: vec![
                255, 0, 0, 255, 0, 255, 0, 255, // top row
                0, 0, 255, 255, 255, 255, 255, 255, // bottom row
            ],
        };
        let tex = Texture::new(&img, false);
        let params = RasterParams {
            opacity: 1.0,
            brightness_low: 0.0,
            brightness_high: 1.0,
            saturation: 0.0,
            contrast: 1.0,
            spin: [1.0, 0.0, 0.0],
            mag: Filter::Nearest,
            fade_duration: 0.0,
        };
        let view = crate::View {
            center: [0.0, 0.0],
            zoom: -1.5,
            bearing: 0.0,
            width: 64,
            height: 64,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let (warp, _) = crate::reproject::Warp::new_globe(&view, 1.0);
        // Non-parallelogram quad centered over [0, 0].
        let coords = [[-60.0, 45.0], [55.0, 40.0], [65.0, -40.0], [-65.0, -30.0]];
        let corners = coords.map(|c| [crate::tile::mercator_x(c[0]), crate::tile::mercator_y(c[1])]);
        let [px, py, _] = crate::image_warp(&corners);
        // Pure projective (blend = 0) and blended (blend = 0.5) both sample the 4 quadrants cleanly.
        for blend in [0.0, 0.5] {
            let mut dst = Target::new(64, 64);
            assert!(draw_direct_image(&mut dst, &warp, corners, [px, py, blend], &tex, &params));
            // Pixels near the 4 quadrants inside the quad have distinct quadrant colors.
            assert_eq!(dst.px[24 * 64 + 24], [255, 0, 0, 255], "TL red (blend={blend})");
            assert_eq!(dst.px[24 * 64 + 40], [0, 255, 0, 255], "TR green (blend={blend})");
            assert_eq!(dst.px[40 * 64 + 24], [0, 0, 255, 255], "BL blue (blend={blend})");
            assert_eq!(dst.px[40 * 64 + 40], [255, 255, 255, 255], "BR white (blend={blend})");
            // Corners outside the globe remain transparent.
            assert_eq!(dst.px[0], [0, 0, 0, 0]);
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

    #[test]
    fn level_from_rho2_matches_level_from_lambda() {
        let img = crate::image::Image { w: 256, h: 256, data: vec![128; 256 * 256 * 4] };
        let tex = Texture::new(&img, true);
        for mag in [Filter::Nearest, Filter::Linear] {
            for rho2 in [
                0.0f64, 0.25, 0.999999, 1.0, 1.000001, 1.5, 2.0, 2.0001, 7.999, 8.0, 8.001, 31.99, 32.0, 32.01, 127.9,
                128.0, 128.1, 512.0, 2048.0, 8192.0, 32768.0, 1e9,
            ] {
                let lambda = if rho2 <= 1.0 {
                    0.0
                } else if rho2 <= 2.0 {
                    0.25
                } else {
                    0.5 * rho2.log2() as f32
                };
                let (l1, f1) = tex.level(mag, Filter::Linear, lambda);
                let (l2, f2) = tex.level_from_rho2(mag, Filter::Linear, rho2);
                assert!(std::ptr::eq(l1, l2) && f1 == f2, "mismatch at rho2={rho2}");
            }
        }
    }
}
