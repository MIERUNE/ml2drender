//! Raster layers (raster tiles and image sources): MapLibre's `raster` shaders.

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
use super::raster;
use super::raster::{Mask, Target};
use super::{Ctx, EXTENT, num};
use crate::image::{Filter, Texture};
use crate::style::Layer;
use crate::tile::RenderTile;

type P = [f64; 2];

/// Raster paint uniforms (`rasterUniformValues`).
pub struct RasterParams {
    opacity: f32,
    brightness_low: f32,
    brightness_high: f32,
    saturation: f32,
    contrast: f32,
    spin: [f32; 3],
    mag: Filter,
}

impl RasterParams {
    pub fn new(layer: &Layer, ctx: &Ctx) -> Option<RasterParams> {
        let t = super::dummy_tile();
        let p = |n: &str| ctx.paint(layer, n, None, &t);
        let opacity = num(&p("raster-opacity")) as f32;
        if opacity == 0.0 {
            return None;
        }
        let hue = num(&p("raster-hue-rotate")).to_radians();
        let (s, c) = hue.sin_cos();
        let sat = num(&p("raster-saturation"));
        let con = num(&p("raster-contrast"));
        let nearest = p("resampling").as_str() == Some("nearest") || p("raster-resampling").as_str() == Some("nearest");
        Some(RasterParams {
            opacity,
            brightness_low: num(&p("raster-brightness-min")) as f32,
            brightness_high: num(&p("raster-brightness-max")) as f32,
            saturation: (if sat > 0.0 { 1.0 - 1.0 / (1.001 - sat) } else { -sat }) as f32,
            contrast: (if con > 0.0 { 1.0 / (1.0 - con) } else { 1.0 + con }) as f32,
            spin: [
                ((2.0 * c + 1.0) / 3.0) as f32,
                ((-(3f64.sqrt()) * s - c + 1.0) / 3.0) as f32,
                ((3f64.sqrt() * s - c + 1.0) / 3.0) as f32,
            ],
            mag: if nearest { Filter::Nearest } else { Filter::Linear },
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

pub fn draw_quad(target: &mut Target, ctx: &Ctx, q: &Quad, tex: &Texture, params: &RasterParams, mask: Option<&Mask>) {
    let to_world = ctx.tile_to_world(&q.tile);
    let off = ctx.transform.aligned_offset();
    let [tl, tr, br, bl] = q.corners;
    let w = q.warp;
    // Vertex shader for a mesh vertex at fractional tile position `f`.
    let vertex = |f: P| -> (P, [f64; 3]) {
        let lerp = |a: P, b: P, t: f64| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
        let bilinear = lerp(lerp(tl, tr, f[0]), lerp(bl, br, f[0]), f[1]);
        let den = w[0] * f[0] + w[1] * f[1] + 1.0;
        let across = [tr[0] - tl[0] + w[0] * tr[0], tr[1] - tl[1] + w[0] * tr[1]];
        let down = [bl[0] - tl[0] + w[1] * bl[0], bl[1] - tl[1] + w[1] * bl[1]];
        let projective =
            [(across[0] * f[0] + down[0] * f[1] + tl[0]) / den, (across[1] * f[0] + down[1] * f[1] + tl[1]) / den];
        let pos = lerp(projective, bilinear, w[2]);
        let wp = to_world(pos);
        let ratio = 1.0 / den + (1.0 - 1.0 / den) * w[2];
        (wp, [f[0] * ratio, f[1] * ratio, ratio])
    };
    let (tw, th) = tex.size();
    let neutral = params.neutral_color();
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let shade4 = simd::Shade::new(params, neutral);
    let mut draw = |p: [P; 3], v: [[f32; 3]; 3]| {
        let lambda = mip_lambda(p, v, tw as f64, th as f64);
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
    };
    if let Some(globe) = ctx.transform.warp().filter(|w| w.is_globe()) {
        let g = (128usize >> q.tile.canonical.z).max(32);
        let inv_world = 1.0 / ctx.transform.world_size;
        let row = |y: usize| {
            (0..=g).map(move |x| {
                let (wp, uv) = vertex([x as f64 / g as f64, y as f64 / g as f64]);
                let (clip, d) =
                    globe.globe_rotate_clip([wp[0] * inv_world, wp[1] * inv_world], 0., 0.).expect("globe warp");
                ClipVertex { clip, d, uv }
            })
        };
        // Keep two rows of the image grid, sharing each projected vertex across cells.
        let mut top: Vec<_> = row(0).collect();
        let mut bottom = Vec::with_capacity(g + 1);
        for y in 1..=g {
            bottom.extend(row(y));
            for x in 0..g {
                for triangle in [[top[x], bottom[x], top[x + 1]], [top[x + 1], bottom[x], bottom[x + 1]]] {
                    clip_image(triangle, |tri| {
                        draw(
                            tri.map(|v| globe.globe_clip_to_screen(v.clip)),
                            tri.map(|v| v.uv.map(|u| (u / v.clip[2]) as f32)),
                        );
                    });
                }
            }
            std::mem::swap(&mut top, &mut bottom);
            bottom.clear();
        }
        return;
    }
    let screen_vertex = |f| {
        let (wp, uv) = vertex(f);
        (ctx.transform.world_to_screen([wp[0] + off[0], wp[1] + off[1]]), uv.map(|v| v as f32))
    };
    let g = if q.subdivided { 16 } else { 1 };
    let verts: Vec<(P, [f32; 3])> = (0..=g)
        .flat_map(|y| (0..=g).map(move |x| [x as f64 / g as f64, y as f64 / g as f64]))
        .map(screen_vertex)
        .collect();
    for y in 0..g {
        for x in 0..g {
            let v0 = y * (g + 1) + x;
            let (v1, v2, v3) = (v0 + 1, v0 + g + 1, v0 + g + 2);
            for tri in [[v1, v0, v2], [v1, v2, v3]] {
                let p = tri.map(|i| verts[i].0);
                let v = tri.map(|i| verts[i].1);
                draw(p, v);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct ClipVertex {
    clip: [f64; 3],
    uv: [f64; 3],
    d: f64,
}

// Interpolate both homogeneous positions and texture coordinates before dividing by w.
// One plane cuts a triangle into at most a quadrilateral.
fn clip_image(tri: [ClipVertex; 3], mut emit: impl FnMut([ClipVertex; 3])) {
    if tri.iter().all(|v| v.d >= 0.) {
        emit(tri);
        return;
    }
    let mut ring = [tri[0]; 4];
    let mut n = 0;
    for i in 0..3 {
        let (a, b) = (tri[i], tri[(i + 1) % 3]);
        if a.d >= 0. {
            ring[n] = a;
            n += 1;
        }
        if (a.d < 0.) != (b.d < 0.) {
            let (a, b) = if a.d < 0. { (a, b) } else { (b, a) };
            let t = a.d / (a.d - b.d);
            let mix = |a: [f64; 3], b: [f64; 3]| [0, 1, 2].map(|k| a[k] + t * (b[k] - a[k]));
            ring[n] = ClipVertex { clip: mix(a.clip, b.clip), uv: mix(a.uv, b.uv), d: 0. };
            n += 1;
        }
    }
    for i in 2..n {
        emit([ring[0], ring[i - 1], ring[i]]);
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
    tiles: &[(crate::tile::TileId, &'a Texture)],
    params: &RasterParams,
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
    let single_zoom = (zooms.len() == 1).then_some(zooms[0]);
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
        {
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
                    if let Some((_, scale, fx, fy, tx, ty, tex)) = hit {
                        let lambda = pixel_lambda(row, col, p, &prev, &curr, &next, has_next, scale, tex);
                        let u = (fx - tx as f64).clamp(0.0, 1.0) as f32;
                        let v = (fy - ty as f64).clamp(0.0, 1.0) as f32;
                        let texel = tex.sample(u, v, params.mag, Filter::Linear, lambda);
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
    fn image_horizon_interpolates_before_perspective_division() {
        let a = ClipVertex { clip: [0., 0., 2.], uv: [0., 0., 1.], d: 1. };
        let b = ClipVertex { clip: [8., 0., 6.], uv: [2., 0., 2.], d: -3. };
        let c = ClipVertex { clip: [0., 8., 2.], uv: [0., 1., 1.], d: 1. };
        let mut triangles = Vec::new();
        clip_image([a, b, c], |t| triangles.push(t));
        assert_eq!(triangles.len(), 2);
        let vertices: Vec<_> = triangles.iter().flatten().collect();
        assert!(vertices.iter().all(|v| v.d >= 0.));
        assert!(vertices.iter().any(|v| v.clip == [2., 0., 3.] && v.uv == [0.5, 0., 1.25]));
        assert!(vertices.iter().any(|v| v.clip == [2., 6., 3.] && v.uv == [0.5, 0.75, 1.25]));
        clip_image([b, b, b], |_| panic!("back face was drawn"));
        let mut count = 0;
        clip_image([a, b, b], |_| count += 1);
        assert_eq!(count, 1);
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
}
