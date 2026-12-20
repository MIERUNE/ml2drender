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
            let texel = x4::sample(level, f32x4_div(t[0], t[2]), f32x4_div(t[1], t[2]), k);
            let a = texel[3];
            if self.neutral && i32x4_all_true(f32x4_eq(a, f32x4_splat(1.0))) {
                let channel = |v| f32x4_mul(f32x4_add(f32x4_sub(v, self.half), self.half), self.opacity);
                let c = [channel(texel[0]), channel(texel[1]), channel(texel[2]), self.opacity];
                return x4::Shaded { draw: u32x4_splat(u32::MAX), c, uniform: None };
            }
            let lit = f32x4_gt(a, self.zero);
            let c: [v128; 3] = std::array::from_fn(|i| v128_bitselect(f32x4_div(texel[i], a), texel[i], lit));
            let alpha = f32x4_mul(a, self.opacity);
            if self.neutral {
                let [r, g, b] = c.map(|v| f32x4_mul(f32x4_add(f32x4_sub(v, self.half), self.half), alpha));
                return x4::Shaded { draw: u32x4_splat(u32::MAX), c: [r, g, b, alpha], uniform: None };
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
            x4::Shaded { draw: u32x4_splat(u32::MAX), c: [rgb[0], rgb[1], rgb[2], alpha], uniform: None }
        }
    }
}

/// Sample tiled raster textures directly at each output pixel of a projected or globe `warp`,
/// bypassing the intermediate Mercator picture and using per-pixel Jacobian mipmap LOD.
pub fn draw_direct_tiled(
    dst: &mut Target,
    warp: &crate::reproject::Warp,
    tiles: &[(crate::tile::TileId, &Texture)],
    params: &RasterParams,
) -> bool {
    if tiles.is_empty() {
        return false;
    }
    let mut zooms: Vec<u8> = tiles.iter().map(|(id, _)| id.z).collect();
    zooms.sort_unstable_by(|a, b| b.cmp(a));
    zooms.dedup();
    let mut by_id: crate::hash::HashMap<(u8, u32, u32), &Texture> = crate::hash::HashMap::default();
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
        dx -= dx.round();
        [dx, b[1] - a[1]]
    };
    let single_zoom = (zooms.len() == 1).then_some(zooms[0]);
    let mut last_tile: Option<(u8, u32, u32, &Texture)> = None;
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
            let my = if globe {
                p[1].clamp(0.0, 1.0 - 1e-12)
            } else if (0.0..1.0).contains(&p[1]) {
                p[1]
            } else {
                continue;
            };
            let mx = p[0].rem_euclid(1.0);
            let smaller = |a: [f64; 2], b: [f64; 2]| {
                if a[0] * a[0] + a[1] * a[1] <= b[0] * b[0] + b[1] * b[1] { a } else { b }
            };
            let dm_dx =
                match (col > 0 && curr[col - 1][0].is_finite(), col + 1 < inner_w && curr[col + 1][0].is_finite()) {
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
            let hit = if let Some(z) = single_zoom {
                let n = 1u32 << z;
                let scale = n as f64;
                let fx = mx * scale;
                let fy = my * scale;
                let tx = (fx.floor() as u32) % n;
                let ty = (fy.floor() as u32).min(n - 1);
                let tex = match last_tile {
                    Some((lz, lx, ly, t)) if lz == z && lx == tx && ly == ty => Some(t),
                    _ => by_id.get(&(z, tx, ty)).copied().inspect(|&t| last_tile = Some((z, tx, ty, t))),
                };
                tex.map(|t| (scale, fx, fy, tx, ty, t))
            } else {
                zooms.iter().find_map(|&z| {
                    let n = 1u32 << z;
                    let scale = n as f64;
                    let fx = mx * scale;
                    let fy = my * scale;
                    let tx = (fx.floor() as u32) % n;
                    let ty = (fy.floor() as u32).min(n - 1);
                    let tex = match last_tile {
                        Some((lz, lx, ly, t)) if lz == z && lx == tx && ly == ty => Some(t),
                        _ => by_id.get(&(z, tx, ty)).copied().inspect(|&t| last_tile = Some((z, tx, ty, t))),
                    }?;
                    Some((scale, fx, fy, tx, ty, tex))
                })
            };
            let Some((scale, fx, fy, tx, ty, tex)) = hit else { continue };
            let (tw, th) = tex.size();
            let sx = scale * tw as f64;
            let sy = scale * th as f64;
            let at_pole = globe && (p[1] <= 1e-9 || p[1] >= 1.0 - 1e-8);
            let lambda = if at_pole {
                0.0
            } else {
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
            let u = (fx - tx as f64).clamp(0.0, 1.0) as f32;
            let v = (fy - ty as f64).clamp(0.0, 1.0) as f32;
            let texel = tex.sample(u, v, params.mag, Filter::Linear, lambda);
            dst.blend(row_base + col, params.shade(texel, neutral));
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
