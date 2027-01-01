//! Raster layers (raster tiles and image sources): MapLibre's `raster` shaders.

use super::direct::{DirectTiles, TileCursor, finite_diff_xy, inner_dims, world_diff, world_unit, wrap_unit};
use super::raster;
use super::raster::{Mask, Target};
use super::{Ctx, EXTENT, num};
use crate::image::{Filter, Texture};
use crate::style::Layer;
use crate::tile::{RenderTile, TileId};

#[cfg(feature = "gpu-prototype")]
pub(crate) mod gpu;

type P = [f64; 2];

/// Parent fallback texture blended underneath a newly loaded child tile during `raster-fade-duration`.
pub struct ParentFade {
    pub tex: std::rc::Rc<Texture>,
    /// Ancestor tile ID (`parent_id.z < child.z`).
    pub parent_id: TileId,
    /// Crossfade progress in `[0.0, 1.0)`: `0.0` shows parent, `1.0` shows child.
    pub t: f32,
}

impl ParentFade {
    /// The scale and the corner of a child in the parent.
    fn part(&self, child: &TileId) -> Option<[f64; 3]> {
        let parent = self.parent_id;
        let dz = child.z.checked_sub(parent.z).filter(|&d| d > 0)?;
        let scale = 1.0 / (1u64 << dz) as f64;
        let corner = |child: u32, parent: u32| (child as u64 - ((parent as u64) << dz)) as f64 * scale;
        Some([scale, corner(child.x, parent.x), corner(child.y, parent.y)])
    }

    #[inline]
    fn mix(&self, parent: [f32; 4], child: [f32; 4]) -> [f32; 4] {
        let inv = 1.0 - self.t;
        std::array::from_fn(|i| parent[i] * inv + child[i] * self.t)
    }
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
    /// Default raster layer paint uniforms (`raster-opacity: 1`, neutral color, linear resampling).
    pub const fn default_paint() -> RasterParams {
        RasterParams {
            opacity: 1.0,
            brightness_low: 0.0,
            brightness_high: 1.0,
            saturation: 0.0,
            contrast: 1.0,
            spin: [1.0, 0.0, 0.0],
            mag: Filter::Linear,
            fade_duration: 300.0,
        }
    }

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

    /// The vertex at the fractional position `f` in tile units, and `[u, v, 1] / w`.
    fn at(&self, f: P) -> (P, [f32; 3]) {
        let [tl, tr, br, bl] = self.corners;
        let w = self.warp;
        let lerp = |a: P, b: P, t: f64| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
        let bilinear = lerp(lerp(tl, tr, f[0]), lerp(bl, br, f[0]), f[1]);
        let den = w[0] * f[0] + w[1] * f[1] + 1.0;
        let across = [tr[0] - tl[0] + w[0] * tr[0], tr[1] - tl[1] + w[0] * tr[1]];
        let down = [bl[0] - tl[0] + w[1] * bl[0], bl[1] - tl[1] + w[1] * bl[1]];
        let projective =
            [(across[0] * f[0] + down[0] * f[1] + tl[0]) / den, (across[1] * f[0] + down[1] * f[1] + tl[1]) / den];
        let ratio = 1.0 / den + (1.0 - 1.0 / den) * w[2];
        (lerp(projective, bilinear, w[2]), [(f[0] * ratio) as f32, (f[1] * ratio) as f32, ratio as f32])
    }

    /// How many times each side is divided, and the vertices row by row: their place in output pixels
    /// and `[u, v, 1] / w`.
    fn vertices(&self, ctx: &Ctx) -> (usize, Vec<(P, [f32; 3])>) {
        let to_world = ctx.tile_to_world(&self.tile);
        let off = ctx.transform.aligned_offset();
        let vertex = |f: P| -> (P, [f32; 3]) {
            let (pos, uvq) = self.at(f);
            let wp = to_world(pos);
            (ctx.transform.world_to_screen([wp[0] + off[0], wp[1] + off[1]]), uvq)
        };
        let g: usize = if self.subdivided { 16 } else { 1 };
        let verts = (0..=g)
            .flat_map(|y| (0..=g).map(move |x| [x as f64 / g as f64, y as f64 / g as f64]))
            .map(vertex)
            .collect();
        (g, verts)
    }
}

/// At 1:1 scale both filters return the original texel at its center.
/// Small power-of-two dimensions make those normalized UVs exact in f32.
/// With neutral paint and full alpha the shader rounds back to the same bytes.
fn copy_aligned(target: &mut Target, pts: [P; 4], level: &crate::image::Level) -> bool {
    let [x, y] = pts[0];
    let (w, h) = (level.w, level.h);
    if !w.is_power_of_two() || !h.is_power_of_two() || w.max(h) > 8192 || x.fract() != 0.0 || y.fract() != 0.0 {
        return false;
    }
    let (right, bottom) = (x + w as f64, y + h as f64);
    if pts != [[x, y], [right, y], [x, bottom], [right, bottom]] {
        return false;
    }
    // Float-to-usize casts clip negative coordinates to the framebuffer.
    let [left, top, stop, end] = target.clip;
    let (x0, x1) = (left.max(x as usize), stop.min(right as usize));
    let (y0, y1) = (top.max(y as usize), end.min(bottom as usize));
    if x0 >= x1 || y0 >= y1 {
        return true;
    }
    let len = x1 - x0;
    let src = (y0 as f64 - y) as usize * w + (x0 as f64 - x) as usize;
    let dst = y0 * target.w + x0;
    for row in 0..y1 - y0 {
        let a = src + row * w;
        let b = dst + row * target.w;
        target.px[b..b + len].copy_from_slice(&level.px[a..a + len]);
    }
    true
}

pub fn draw_quad(
    target: &mut Target,
    ctx: &Ctx,
    q: &Quad,
    tex: &Texture,
    params: &RasterParams,
    mask: Option<&Mask>,
    fade: Option<&ParentFade>,
) {
    let (g, verts) = q.vertices(ctx);
    let (tw, th) = tex.size();
    let neutral = params.neutral_color();
    let fade_uv = fade.and_then(|f| {
        let [scale, ox, oy] = f.part(&q.tile.canonical)?;
        let (pw, ph) = f.tex.size();
        Some((f, scale, ox, oy, pw as f64 * scale, ph as f64 * scale))
    });
    // Standard unwarped tile quad (`warp == [0, 0, 1]`, `g == 1`): `ratio == 1.0` everywhere, so
    // interpolate 2 varyings `[u, v]` directly without per-pixel perspective division and draw as
    // a single convex quad.
    if !q.subdivided && q.warp == [0.0, 0.0, 1.0] {
        let pts = [verts[0].0, verts[1].0, verts[2].0, verts[3].0];
        let uv2 = [[0.0f32, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
        let (a, b) = ([1, 0, 2], [1, 2, 3]);
        let lambda = mip_lambda(a.map(|i| verts[i].0), a.map(|i| verts[i].1), tw as f64, th as f64);
        let level = tex.level(params.mag, Filter::Linear, lambda);
        if let Some((f, scale, ox, oy, ptw, pth)) = fade_uv {
            let parent_lambda = mip_lambda(a.map(|i| verts[i].0), a.map(|i| verts[i].1), ptw, pth);
            let parent_level = f.tex.level(params.mag, Filter::Linear, parent_lambda);
            let mut shade = |t: &[f32; 2]| {
                let child_texel = Texture::sample_level(level.0, level.1, t[0], t[1]);
                let pu = (ox + t[0] as f64 * scale) as f32;
                let pv = (oy + t[1] as f64 * scale) as f32;
                let parent_texel = Texture::sample_level(parent_level.0, parent_level.1, pu, pv);
                Some(params.shade(f.mix(parent_texel, child_texel), neutral))
            };
            #[cfg(simd)]
            {
                let shade4 = simd::Shade::new(params, neutral);
                let fade4 = simd::Fade::new(ox as f32, oy as f32, scale as f32, f.t);
                let tri = |t: [usize; 3]| (t.map(|i| pts[i]), t.map(|i| uv2[i]));
                let mut run4 = |t: &[crate::render::v128::v128; 2], k: &super::x4::K| {
                    let c = shade4.shade_fade_uv(level, parent_level, t[0], t[1], &fade4, k);
                    super::x4::Shaded { draw: k.all_ones, c, uniform: None }
                };
                if let Some(q) = raster::convex_quad(a, b, &pts) {
                    if let Some(quad) = raster::QuadSetup::new(target.clip, q, tri(a), tri(b)) {
                        let k = super::x4::K::new();
                        quad.setup.runs(|y, x0, x1| {
                            let (cut, l, r) = quad.row(y, x0, x1);
                            super::x4::row_pub(target, mask, &k, y, x0, x1, cut, l, r, &mut shade, &mut run4);
                        });
                    }
                } else {
                    for t in [a, b] {
                        let (p, v) = tri(t);
                        super::x4::triangle(target, mask, p, v, &mut shade, &mut run4);
                    }
                }
                return;
            }
            #[cfg(not(simd))]
            {
                for t in [a, b] {
                    raster::triangle(target, mask, t.map(|i| pts[i]), t.map(|i| uv2[i]), &mut shade);
                }
                return;
            }
        }
        let opaque = neutral && tex.is_opaque();
        if opaque
            && params.opacity == 1.0
            && mask.is_none()
            && !target.cull
            && !target.counting_fragments()
            && copy_aligned(target, pts, level.0)
        {
            return;
        }
        let mut shade = |t: &[f32; 2]| {
            let texel = Texture::sample_level(level.0, level.1, t[0], t[1]);
            if opaque {
                let channel = |v: f32| ((v - 0.5) + 0.5) * params.opacity;
                Some([channel(texel[0]), channel(texel[1]), channel(texel[2]), params.opacity])
            } else {
                Some(params.shade(texel, neutral))
            }
        };
        #[cfg(simd)]
        {
            let shade4 = simd::Shade::new(params, neutral);
            let tri = |t: [usize; 3]| (t.map(|i| pts[i]), t.map(|i| uv2[i]));
            if let Some(q) = raster::convex_quad(a, b, &pts) {
                if let Some(quad) = raster::QuadSetup::new(target.clip, q, tri(a), tri(b)) {
                    let k = super::x4::K::new();
                    let full_opaque = opaque
                        && params.opacity == 1.0
                        && level.1 == Filter::Linear
                        && level.0.w >= 2
                        && level.0.h >= 2
                        && level.0.px.len() >= level.0.w * level.0.h;
                    let mut run4 = |t: &[crate::render::v128::v128; 2], k: &super::x4::K| {
                        let c = if opaque {
                            shade4.shade_uv_opaque(level, t[0], t[1], k)
                        } else {
                            shade4.shade_uv(level, t[0], t[1], k)
                        };
                        super::x4::Shaded { draw: k.all_ones, c, uniform: None }
                    };
                    quad.setup.runs(|y, x0, x1| {
                        let (cut, l, r) = quad.row(y, x0, x1);
                        if full_opaque {
                            if l.gx[1] == 0.0 && l.row == r.row && l.gx == r.gx && l.p0x == r.p0x {
                                let (x0, x1, row_mask) = match mask.and_then(|m| m.clip_run(y, x0, x1)) {
                                    Some(run) if run.is_empty() => return,
                                    Some(run) => (run.start, run.end, None),
                                    None => (x0, x1, mask),
                                };
                                if row_mask.is_none() {
                                    simd::draw_opaque_const_row(target, level.0, y, x0, x1, l, &k, &mut shade);
                                    return;
                                }
                            } else {
                                simd::draw_opaque_row(target, mask, level.0, y, x0, x1, cut, l, r, &k, &mut shade);
                                return;
                            }
                        }
                        super::x4::row_pub(target, mask, &k, y, x0, x1, cut, l, r, &mut shade, &mut run4);
                    });
                }
            } else {
                let mut run4 = |t: &[crate::render::v128::v128; 2], k: &super::x4::K| {
                    let c = if opaque {
                        shade4.shade_uv_opaque(level, t[0], t[1], k)
                    } else {
                        shade4.shade_uv(level, t[0], t[1], k)
                    };
                    super::x4::Shaded { draw: k.all_ones, c, uniform: None }
                };
                for t in [a, b] {
                    let (p, v) = tri(t);
                    super::x4::triangle(target, mask, p, v, &mut shade, &mut run4);
                }
            }
            return;
        }
        #[cfg(not(simd))]
        {
            for t in [a, b] {
                raster::triangle(target, mask, t.map(|i| pts[i]), t.map(|i| uv2[i]), &mut shade);
            }
            return;
        }
    }
    #[cfg(simd)]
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
                    let level = tex.level(params.mag, Filter::Linear, lambda);
                    let parent_level = f.tex.level(params.mag, Filter::Linear, parent_lambda);
                    let mut shade = |t: &[f32; 3]| {
                        let u = t[0] / t[2];
                        let vv = t[1] / t[2];
                        let child_texel = Texture::sample_level(level.0, level.1, u, vv);
                        let pu = (ox + u as f64 * scale) as f32;
                        let pv = (oy + vv as f64 * scale) as f32;
                        let parent_texel = Texture::sample_level(parent_level.0, parent_level.1, pu, pv);
                        let mixed = f.mix(parent_texel, child_texel);
                        Some(params.shade(mixed, neutral))
                    };
                    #[cfg(simd)]
                    {
                        let fade4 = simd::Fade::new(ox as f32, oy as f32, scale as f32, f.t);
                        super::x4::triangle(target, mask, p, v, &mut shade, &mut |t, k| {
                            shade4.shade_fade(level, parent_level, t, &fade4, k)
                        });
                    }
                    #[cfg(not(simd))]
                    raster::triangle(target, mask, p, v, &mut shade);
                    continue;
                }
                let mut shade = |t: &[f32; 3]| {
                    let texel = tex.sample(t[0] / t[2], t[1] / t[2], params.mag, Filter::Linear, lambda);
                    Some(params.shade(texel, neutral))
                };
                #[cfg(simd)]
                {
                    let level = tex.level(params.mag, Filter::Linear, lambda);
                    super::x4::triangle(target, mask, p, v, &mut shade, &mut |t, k| shade4.shade(level, t, k));
                }
                #[cfg(not(simd))]
                raster::triangle(target, mask, p, v, &mut shade);
            }
        }
    }
}

/// The raster fragment shader for four pixels of a row at once (WASM SIMD): the perspective
/// division, `Texture::sample` and `RasterParams::shade` with the same operations in the same
/// order per lane, so the image is bit for bit the scalar one.
#[cfg(simd)]
mod simd {
    use super::super::x4;
    use super::RasterParams;
    use crate::image::{Filter, Level};
    use crate::render::v128::*;

    /// `ParentFade` coordinates and crossfade weight as vectors.
    pub struct Fade {
        ox: v128,
        oy: v128,
        scale: v128,
        t: v128,
        inv_t: v128,
    }

    impl Fade {
        pub fn new(ox: f32, oy: f32, scale: f32, t: f32) -> Fade {
            let f = |x: f32| f32x4_splat(hoist(x));
            Fade { ox: f(ox), oy: f(oy), scale: f(scale), t: f(t), inv_t: f(1.0 - t) }
        }
    }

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
            let f = |x: f32| f32x4_splat(hoist(x));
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

        /// Child and parent texture levels sampled at perspective varyings `t`, crossfaded, and shaded.
        #[inline]
        pub fn shade_fade(
            &self,
            child: (&Level, Filter),
            parent: (&Level, Filter),
            t: &[v128; 3],
            fade: &Fade,
            k: &x4::K,
        ) -> x4::Shaded {
            let c = self.shade_fade_uv(child, parent, f32x4_div(t[0], t[2]), f32x4_div(t[1], t[2]), fade, k);
            x4::Shaded { draw: u32x4_splat(u32::MAX), c, uniform: None }
        }

        /// Fast path for neutral color adjustments on an opaque texture (`alpha == 255` everywhere):
        /// samples only RGB channels and skips alpha unpacking, interpolation, and division.
        #[inline]
        pub fn shade_uv_opaque(&self, level: (&Level, Filter), u: v128, v: v128, k: &x4::K) -> [v128; 4] {
            let rgb = x4::sample_rgb(level, u, v, k);
            let channel = |v| f32x4_mul(f32x4_add(f32x4_sub(v, self.half), self.half), self.opacity);
            [channel(rgb[0]), channel(rgb[1]), channel(rgb[2]), self.opacity]
        }

        /// Child and parent texture levels sampled at `(u, v)`, crossfaded with `fade`, and shaded.
        #[inline]
        pub fn shade_fade_uv(
            &self,
            child: (&Level, Filter),
            parent: (&Level, Filter),
            u: v128,
            v: v128,
            fade: &Fade,
            k: &x4::K,
        ) -> [v128; 4] {
            let child_texel = x4::sample(child, u, v, k);
            let pu = f32x4_add(fade.ox, f32x4_mul(u, fade.scale));
            let pv = f32x4_add(fade.oy, f32x4_mul(v, fade.scale));
            let parent_texel = x4::sample(parent, pu, pv, k);
            let mixed: [v128; 4] = std::array::from_fn(|i| {
                f32x4_add(f32x4_mul(parent_texel[i], fade.inv_t), f32x4_mul(child_texel[i], fade.t))
            });
            self.shade_texel(mixed, k)
        }

        /// The texture `level` sampled at normalized coordinates `(u, v)` and shaded.
        #[inline]
        pub fn shade_uv(&self, level: (&Level, Filter), u: v128, v: v128, k: &x4::K) -> [v128; 4] {
            let texel = x4::sample(level, u, v, k);
            self.shade_texel(texel, k)
        }

        #[inline]
        fn shade_texel(&self, texel: [v128; 4], k: &x4::K) -> [v128; 4] {
            let a = texel[3];
            if self.neutral && i32x4_all_true(f32x4_eq(a, k.one)) {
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

    /// Compute the subrange `start..end` of 4-pixel blocks within `0..n_blocks` where every pixel
    /// evaluates strictly inside `[1.0, dim - 2]` in texel space (guaranteeing `0 <= floor(t - 0.5) < dim - 1`
    /// even after `f64` incremental stepping across up to 16,384 blocks).
    #[inline]
    pub(super) fn interior_block_range(
        row: f64,
        gx: f64,
        p0x: f64,
        x0: usize,
        n_blocks: usize,
        scale: f64,
        dim: usize,
    ) -> (usize, usize) {
        if dim < 4 || n_blocks == 0 || n_blocks > 16_384 || !row.is_finite() || !gx.is_finite() {
            return (0, 0);
        }
        let lo_b = 1.0_f64;
        let hi_b = (dim - 2) as f64;
        let eval = |x: usize| (row + gx * (x as f64 + 0.5 - p0x)) * scale;
        let v_first = eval(x0);
        let v_last = eval(x0 + n_blocks * 4 - 1);
        if !v_first.is_finite() || !v_last.is_finite() {
            return (0, 0);
        }
        if v_first >= lo_b && v_first <= hi_b && v_last >= lo_b && v_last <= hi_b {
            return (0, n_blocks);
        }
        let slope = gx * scale;
        if slope == 0.0 {
            return (0, 0);
        }
        let t_a = (lo_b - v_first) / slope;
        let t_b = (hi_b - v_first) / slope;
        let (t_min, t_max) = if t_a <= t_b { (t_a, t_b) } else { (t_b, t_a) };
        if !t_min.is_finite() || !t_max.is_finite() || t_max < 3.0 {
            return (0, 0);
        }
        let mut b0 = (t_min.max(0.0).ceil() as usize).div_ceil(4);
        let mut b1 = (((t_max - 3.0).floor() as usize) / 4 + 1).min(n_blocks);
        let ok = |x: usize| {
            let v = eval(x);
            v.is_finite() && v >= lo_b && v <= hi_b
        };
        while b0 < b1 && (!ok(x0 + b0 * 4) || !ok(x0 + b0 * 4 + 3)) {
            b0 += 1;
        }
        while b0 < b1 && (!ok(x0 + (b1 - 1) * 4) || !ok(x0 + (b1 - 1) * 4 + 3)) {
            b1 -= 1;
        }
        if b0 < b1 { (b0, b1) } else { (0, 0) }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn step_const_row_checked(
        slice: &mut [[u8; 4]],
        row0: &[[u8; 4]],
        row1: &[[u8; 4]],
        wmax: v128,
        wf: v128,
        pow2_w: bool,
        fy: v128,
        gy: v128,
        u_lo: &mut v128,
        u_hi: &mut v128,
        u_step4: v128,
        bias: v128,
        k: &x4::K,
    ) {
        let half = k.half;
        let alpha_ff = k.alpha_ff;
        for dst in slice.as_chunks_mut::<4>().0 {
            let u = u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(*u_lo), f32x4_demote_f64x2_zero(*u_hi));
            let tx = if pow2_w { u } else { f32x4_mul(u, wf) };
            let raw = x4::sample_const_row_raw::<3>(row0, row1, wmax, tx, fy, gy, k);
            let ch = |v| f32x4_add(f32x4_sub(f32x4_mul(v, k.inv255), half), half);
            x4::store_opaque_rgb4_block(dst, [ch(raw[0]), ch(raw[1]), ch(raw[2])], k.f255, bias, alpha_ff);
            *u_lo = f64x2_add(*u_lo, u_step4);
            *u_hi = f64x2_add(*u_hi, u_step4);
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn step_linear_checked(
        slice: &mut [[u8; 4]],
        lvl: &Level,
        pow2: bool,
        lo: &mut [v128; 2],
        hi: &mut [v128; 2],
        step4: [v128; 2],
        bias: v128,
        k: &x4::K,
    ) {
        let wf = f32x4_splat(hoist(lvl.w as f32));
        let hf = f32x4_splat(hoist(lvl.h as f32));
        let half = k.half;
        let alpha_ff = k.alpha_ff;
        for dst in slice.as_chunks_mut::<4>().0 {
            let u = u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[0]), f32x4_demote_f64x2_zero(hi[0]));
            let v = u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[1]), f32x4_demote_f64x2_zero(hi[1]));
            let (tx, ty) = if pow2 { (u, v) } else { (f32x4_mul(u, wf), f32x4_mul(v, hf)) };
            let raw = x4::sample_linear_texels_raw::<3>(&lvl.px, lvl.w, lvl.h, tx, ty, k);
            let ch = |val| f32x4_add(f32x4_sub(f32x4_mul(val, k.inv255), half), half);
            x4::store_opaque_rgb4_block(dst, [ch(raw[0]), ch(raw[1]), ch(raw[2])], k.f255, bias, alpha_ff);
            lo[0] = f64x2_add(lo[0], step4[0]);
            hi[0] = f64x2_add(hi[0], step4[0]);
            lo[1] = f64x2_add(lo[1], step4[1]);
            hi[1] = f64x2_add(hi[1], step4[1]);
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn blend_const_row_tail(
        t: &mut super::Target,
        i: usize,
        n: u32,
        row0: &[[u8; 4]],
        row1: &[[u8; 4]],
        wmax: v128,
        wf: v128,
        pow2_w: bool,
        fy: v128,
        gy: v128,
        u_lo: v128,
        u_hi: v128,
        k: &x4::K,
    ) {
        let keep = u32x4_lt(k.lanes, u32x4_splat(n));
        let u = u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(u_lo), f32x4_demote_f64x2_zero(u_hi));
        let tx = if pow2_w { u } else { f32x4_mul(u, wf) };
        let raw = x4::sample_const_row_raw::<3>(row0, row1, wmax, tx, fy, gy, k);
        let ch = |v| f32x4_add(f32x4_sub(f32x4_mul(v, k.inv255), k.half), k.half);
        x4::blend(t, i, [ch(raw[0]), ch(raw[1]), ch(raw[2]), k.one], keep);
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn blend_linear_tail(
        t: &mut super::Target,
        i: usize,
        n: u32,
        lvl: &Level,
        pow2: bool,
        lo: [v128; 2],
        hi: [v128; 2],
        k: &x4::K,
    ) {
        let keep = u32x4_lt(k.lanes, u32x4_splat(n));
        let u = u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[0]), f32x4_demote_f64x2_zero(hi[0]));
        let v = u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[1]), f32x4_demote_f64x2_zero(hi[1]));
        let (tx, ty) = if pow2 {
            (u, v)
        } else {
            (f32x4_mul(u, f32x4_splat(lvl.w as f32)), f32x4_mul(v, f32x4_splat(lvl.h as f32)))
        };
        let raw = x4::sample_linear_texels_raw::<3>(&lvl.px, lvl.w, lvl.h, tx, ty, k);
        let ch = |val| f32x4_add(f32x4_sub(f32x4_mul(val, k.inv255), k.half), k.half);
        x4::blend(t, i, [ch(raw[0]), ch(raw[1]), ch(raw[2]), k.one], keep);
    }

    /// North-up unmasked scanline fast path for opaque neutral rasters at full opacity
    /// (`gx[1] == 0`, `Filter::Linear`): hoists vertical lookup and row slices once per row and
    /// stores opaque RGB pixels inline without reading the destination framebuffer.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub(super) fn draw_opaque_const_row(
        t: &mut super::Target,
        lvl: &Level,
        y: usize,
        x0: usize,
        x1: usize,
        plane: super::raster::RowPlane<2>,
        k: &x4::K,
        shade: &mut impl FnMut(&[f32; 2]) -> Option<super::raster::Rgba>,
    ) {
        let v1 = plane.row[1] as f32;
        let ty = v1 * lvl.h as f32;
        let yf = ty - 0.5;
        let y0 = yf.floor();
        let fy_s = yf - y0;
        let yi = (y0 as i32).clamp(-1, lvl.h as i32);
        let r0_idx = yi.clamp(0, lvl.h as i32 - 1) as usize;
        let r1_idx = (yi + 1).clamp(0, lvl.h as i32 - 1) as usize;
        let row0 = &lvl.px[r0_idx * lvl.w..(r0_idx + 1) * lvl.w];
        let row1 = &lvl.px[r1_idx * lvl.w..(r1_idx + 1) * lvl.w];
        let fy = f32x4_splat(fy_s);
        let gy = f32x4_sub(k.one, fy);
        let wmax = i32x4_splat(lvl.w as i32 - 1);
        let wf = f32x4_splat(hoist(lvl.w as f32));
        let half = k.half;
        let bias = f32x4_splat(hoist(0.5_f32.next_down()));
        let alpha_ff = k.alpha_ff;
        let pow2_w = lvl.w.is_power_of_two();
        let u_scale = if pow2_w { lvl.w as f64 } else { 1.0 };

        let row_u = f64x2_splat(plane.row[0] * u_scale);
        let gx_u = f64x2_splat(plane.gx[0] * u_scale);
        let p0x = f64x2_splat(plane.p0x);
        let left = f64x2_splat(x0 as f64);
        let dx_lo = f64x2_sub(f64x2_add(left, f64x2(0.5, hoist(1.5))), p0x);
        let dx_hi = f64x2_sub(f64x2_add(left, f64x2(2.5, hoist(3.5))), p0x);
        let mut u_lo = f64x2_add(row_u, f64x2_mul(gx_u, dx_lo));
        let mut u_hi = f64x2_add(row_u, f64x2_mul(gx_u, dx_hi));
        let u_step4 = f64x2_splat(plane.gx[0] * u_scale * 4.0);

        let row_base = y * t.w;
        let mut x = x0;
        if !t.cull {
            let n_blocks = (x1.saturating_sub(x0) / 4).min(t.px.len().saturating_sub(row_base + x0) / 4);
            let (in_start, in_end) = if pow2_w {
                interior_block_range(plane.row[0], plane.gx[0], plane.p0x, x0, n_blocks, lvl.w as f64, lvl.w)
            } else {
                (0, 0)
            };
            let dst_blocks = &mut t.px[row_base + x0..row_base + x0 + n_blocks * 4];
            if in_start > 0 {
                step_const_row_checked(
                    &mut dst_blocks[..in_start * 4],
                    row0,
                    row1,
                    wmax,
                    wf,
                    pow2_w,
                    fy,
                    gy,
                    &mut u_lo,
                    &mut u_hi,
                    u_step4,
                    bias,
                    k,
                );
            }
            for dst in dst_blocks[in_start * 4..in_end * 4].as_chunks_mut::<4>().0 {
                let tx = u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(u_lo), f32x4_demote_f64x2_zero(u_hi));
                // SAFETY: `interior_block_range` verified every lane in `in_start..in_end` has `0 <= xi < lvl.w - 1`.
                let raw = unsafe { x4::sample_const_row_interior_raw::<3>(row0, row1, tx, fy, gy, k) };
                let ch = |v| f32x4_add(f32x4_sub(f32x4_mul(v, k.inv255), half), half);
                x4::store_opaque_rgb4_block(dst, [ch(raw[0]), ch(raw[1]), ch(raw[2])], k.f255, bias, alpha_ff);
                u_lo = f64x2_add(u_lo, u_step4);
                u_hi = f64x2_add(u_hi, u_step4);
            }
            if in_end < n_blocks {
                step_const_row_checked(
                    &mut dst_blocks[in_end * 4..],
                    row0,
                    row1,
                    wmax,
                    wf,
                    pow2_w,
                    fy,
                    gy,
                    &mut u_lo,
                    &mut u_hi,
                    u_step4,
                    bias,
                    k,
                );
            }
            x += n_blocks * 4;
            if x < x1 && row_base + x + 4 <= t.px.len() {
                blend_const_row_tail(
                    t,
                    row_base + x,
                    (x1 - x) as u32,
                    row0,
                    row1,
                    wmax,
                    wf,
                    pow2_w,
                    fy,
                    gy,
                    u_lo,
                    u_hi,
                    k,
                );
                x = x1;
            }
        } else {
            let layer_v = u32x4_splat(t.layer as u32);
            while x < x1 && row_base + x + 4 <= t.px.len() {
                let i = row_base + x;
                let n = (x1 - x).min(4) as u32;
                let mut keep = if n == 4 { k.all_ones } else { u32x4_lt(k.lanes, u32x4_splat(n)) };
                keep = v128_and(keep, u32x4_le(x4::occlusion4(t, i), layer_v));
                if v128_any_true(keep) {
                    let u = u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(u_lo), f32x4_demote_f64x2_zero(u_hi));
                    let tx = if pow2_w { u } else { f32x4_mul(u, wf) };
                    let raw = x4::sample_const_row_raw::<3>(row0, row1, wmax, tx, fy, gy, k);
                    let ch = |v| f32x4_add(f32x4_sub(f32x4_mul(v, k.inv255), half), half);
                    let rgb = [ch(raw[0]), ch(raw[1]), ch(raw[2])];
                    if u32x4_all_true(keep) {
                        x4::store_opaque_rgb4(t, i, rgb, k.f255, bias, alpha_ff);
                    } else {
                        x4::blend(t, i, [rgb[0], rgb[1], rgb[2], k.one], keep);
                    }
                }
                u_lo = f64x2_add(u_lo, u_step4);
                u_hi = f64x2_add(u_hi, u_step4);
                x += 4;
            }
        }
        for x in x..x1 {
            if !t.visible(row_base + x) {
                continue;
            }
            let dx = x as f64 + 0.5 - plane.p0x;
            let vary = [(plane.row[0] + plane.gx[0] * dx) as f32, v1];
            if let Some(c) = shade(&vary) {
                t.blend(row_base + x, c);
            }
        }
    }

    /// General (rotated) scanline fast path for opaque neutral rasters at full opacity
    /// (`Filter::Linear`): samples 3 channels directly and stores unmasked 4-pixel blocks inline
    /// without out-of-line shader/blend calls or framebuffer reads.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub(super) fn draw_opaque_row(
        t: &mut super::Target,
        mask: Option<&super::Mask>,
        lvl: &Level,
        y: usize,
        x0: usize,
        x1: usize,
        cut: usize,
        l: super::raster::RowPlane<2>,
        r: super::raster::RowPlane<2>,
        k: &x4::K,
        shade: &mut impl FnMut(&[f32; 2]) -> Option<super::raster::Rgba>,
    ) {
        let (x0, x1, mask) = match mask.and_then(|m| m.clip_run(y, x0, x1)) {
            Some(run) if run.is_empty() => return,
            Some(run) => (run.start, run.end, None),
            None => (x0, x1, mask),
        };
        let row_base = y * t.w;
        // Fast path for unmasked, unculled single-plane rows (the common parallelogram quad case).
        if mask.is_none() && !t.cull && (x0 >= cut || x1 <= cut) {
            let p = if x0 < cut { l } else { r };
            let n_blocks = (x1.saturating_sub(x0) / 4).min(t.px.len().saturating_sub(row_base + x0) / 4);
            let mut x = x0;
            if n_blocks > 0 || (x < x1 && row_base + x + 4 <= t.px.len()) {
                let pow2 = lvl.w.is_power_of_two() && lvl.h.is_power_of_two();
                let (u_scale, v_scale) = if pow2 { (lvl.w as f64, lvl.h as f64) } else { (1.0, 1.0) };
                let left = f64x2_splat(x0 as f64);
                let p0x = f64x2_splat(p.p0x);
                let dx_lo = f64x2_sub(f64x2_add(left, f64x2(0.5, hoist(1.5))), p0x);
                let dx_hi = f64x2_sub(f64x2_add(left, f64x2(2.5, hoist(3.5))), p0x);
                let (r0, g0) = (f64x2_splat(p.row[0] * u_scale), f64x2_splat(p.gx[0] * u_scale));
                let (r1, g1) = (f64x2_splat(p.row[1] * v_scale), f64x2_splat(p.gx[1] * v_scale));
                let mut lo = [f64x2_add(r0, f64x2_mul(g0, dx_lo)), f64x2_add(r1, f64x2_mul(g1, dx_lo))];
                let mut hi = [f64x2_add(r0, f64x2_mul(g0, dx_hi)), f64x2_add(r1, f64x2_mul(g1, dx_hi))];
                let step4 = [f64x2_splat(p.gx[0] * u_scale * 4.0), f64x2_splat(p.gx[1] * v_scale * 4.0)];

                let w_shift = lvl.w.trailing_zeros();
                let half = k.half;
                let bias = f32x4_splat(hoist(0.5_f32.next_down()));
                let alpha_ff = k.alpha_ff;

                if n_blocks > 0 {
                    let (in_start, in_end) = if pow2 {
                        let (bx0, bx1) =
                            interior_block_range(p.row[0], p.gx[0], p.p0x, x0, n_blocks, lvl.w as f64, lvl.w);
                        let (by0, by1) =
                            interior_block_range(p.row[1], p.gx[1], p.p0x, x0, n_blocks, lvl.h as f64, lvl.h);
                        let s = bx0.max(by0);
                        let e = bx1.min(by1);
                        if s < e { (s, e) } else { (0, 0) }
                    } else {
                        (0, 0)
                    };

                    let dst_blocks = &mut t.px[row_base + x0..row_base + x0 + n_blocks * 4];
                    if in_start > 0 {
                        step_linear_checked(
                            &mut dst_blocks[..in_start * 4],
                            lvl,
                            pow2,
                            &mut lo,
                            &mut hi,
                            step4,
                            bias,
                            k,
                        );
                    }
                    for dst in dst_blocks[in_start * 4..in_end * 4].as_chunks_mut::<4>().0 {
                        let tx =
                            u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[0]), f32x4_demote_f64x2_zero(hi[0]));
                        let ty =
                            u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[1]), f32x4_demote_f64x2_zero(hi[1]));
                        // SAFETY: `pow2` is true and `interior_block_range` verified every lane in `in_start..in_end` is strictly interior.
                        let raw = unsafe {
                            x4::sample_linear_interior_pow2_raw::<3>(&lvl.px, lvl.w, lvl.h, w_shift, tx, ty, k)
                        };
                        let ch = |val| f32x4_add(f32x4_sub(f32x4_mul(val, k.inv255), half), half);
                        x4::store_opaque_rgb4_block(dst, [ch(raw[0]), ch(raw[1]), ch(raw[2])], k.f255, bias, alpha_ff);
                        lo[0] = f64x2_add(lo[0], step4[0]);
                        hi[0] = f64x2_add(hi[0], step4[0]);
                        lo[1] = f64x2_add(lo[1], step4[1]);
                        hi[1] = f64x2_add(hi[1], step4[1]);
                    }
                    if in_end < n_blocks {
                        step_linear_checked(&mut dst_blocks[in_end * 4..], lvl, pow2, &mut lo, &mut hi, step4, bias, k);
                    }
                    x += n_blocks * 4;
                }
                if x < x1 && row_base + x + 4 <= t.px.len() {
                    blend_linear_tail(t, row_base + x, (x1 - x) as u32, lvl, pow2, lo, hi, k);
                    x = x1;
                }
            }
            for x in x..x1 {
                let dx = x as f64 + 0.5 - p.p0x;
                let vary = [(p.row[0] + p.gx[0] * dx) as f32, (p.row[1] + p.gx[1] * dx) as f32];
                if let Some(c) = shade(&vary) {
                    t.blend(row_base + x, c);
                }
            }
            return;
        }
        let init_plane = |p: &super::raster::RowPlane<2>, x: usize| {
            let left = f64x2_splat(x as f64);
            let p0x = f64x2_splat(p.p0x);
            let dx_lo = f64x2_sub(f64x2_add(left, f64x2(0.5, hoist(1.5))), p0x);
            let dx_hi = f64x2_sub(f64x2_add(left, f64x2(2.5, hoist(3.5))), p0x);
            let (r0, g0) = (f64x2_splat(p.row[0]), f64x2_splat(p.gx[0]));
            let (r1, g1) = (f64x2_splat(p.row[1]), f64x2_splat(p.gx[1]));
            (
                [f64x2_add(r0, f64x2_mul(g0, dx_lo)), f64x2_add(r1, f64x2_mul(g1, dx_lo))],
                [f64x2_add(r0, f64x2_mul(g0, dx_hi)), f64x2_add(r1, f64x2_mul(g1, dx_hi))],
                [f64x2_splat(p.gx[0] * 4.0), f64x2_splat(p.gx[1] * 4.0)],
            )
        };
        let mut on_left = x0 < cut;
        let (mut lo, mut hi, mut step4) = init_plane(if on_left { &l } else { &r }, x0);
        let half = f32x4_splat(hoist(0.5));
        let bias = f32x4_splat(hoist(0.5_f32.next_down()));
        let alpha_ff = k.alpha_ff;
        let layer_v = u32x4_splat(t.layer as u32);
        let mut x = x0;
        while x < x1 && row_base + x + 4 <= t.px.len() {
            let i = row_base + x;
            let n = (x1 - x).min(4) as u32;
            let mut keep = if n == 4 { k.all_ones } else { u32x4_lt(k.lanes, u32x4_splat(n)) };
            if t.cull {
                keep = v128_and(keep, u32x4_le(x4::occlusion4(t, i), layer_v));
            }
            if let Some(m) = mask {
                let lane = |j: usize| if j < n as usize && m.get(x + j, y) { u32::MAX } else { 0 };
                keep = v128_and(keep, u32x4(lane(0), lane(1), lane(2), lane(3)));
            }
            let left_vary = if on_left && x + 4 > cut {
                let a = [
                    u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[0]), f32x4_demote_f64x2_zero(hi[0])),
                    u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[1]), f32x4_demote_f64x2_zero(hi[1])),
                ];
                (lo, hi, step4) = init_plane(&r, x);
                on_left = false;
                Some(a)
            } else {
                None
            };
            if v128_any_true(keep) {
                let cur = [
                    u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[0]), f32x4_demote_f64x2_zero(hi[0])),
                    u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(lo[1]), f32x4_demote_f64x2_zero(hi[1])),
                ];
                let [u, v] = match left_vary {
                    Some(a) => {
                        let left = u32x4_lt(k.lanes, u32x4_splat((cut - x) as u32));
                        [v128_bitselect(a[0], cur[0], left), v128_bitselect(a[1], cur[1], left)]
                    }
                    None => cur,
                };
                let raw = x4::sample_linear_raw::<3>(&lvl.px, lvl.w, lvl.h, u, v, k);
                let ch = |val| f32x4_add(f32x4_sub(f32x4_mul(val, k.inv255), half), half);
                let rgb = [ch(raw[0]), ch(raw[1]), ch(raw[2])];
                if u32x4_all_true(keep) {
                    x4::store_opaque_rgb4(t, i, rgb, k.f255, bias, alpha_ff);
                } else {
                    x4::blend(t, i, [rgb[0], rgb[1], rgb[2], k.one], keep);
                }
            }
            lo[0] = f64x2_add(lo[0], step4[0]);
            hi[0] = f64x2_add(hi[0], step4[0]);
            lo[1] = f64x2_add(lo[1], step4[1]);
            hi[1] = f64x2_add(hi[1], step4[1]);
            x += 4;
        }
        for x in x..x1 {
            if mask.is_some_and(|m| !m.get(x, y)) || !t.visible(row_base + x) {
                continue;
            }
            let p = if x < cut { &l } else { &r };
            let dx = x as f64 + 0.5 - p.p0x;
            let vary = [(p.row[0] + p.gx[0] * dx) as f32, (p.row[1] + p.gx[1] * dx) as f32];
            if let Some(c) = shade(&vary) {
                t.blend(row_base + x, c);
            }
        }
    }
}

/// Sample tiled raster textures directly at each output pixel of a projected or globe `warp`,
/// bypassing the intermediate Mercator picture and using per-pixel Jacobian mipmap LOD.
pub fn draw_direct_tiled<'a>(
    dst: &mut Target,
    warp: &crate::reproject::Warp,
    tiles: &[(TileId, &'a Texture)],
    params: &RasterParams,
    fades: &crate::hash::HashMap<TileId, ParentFade>,
) -> bool {
    if tiles.is_empty() {
        return false;
    }
    let Some((inner_w, inner_h, m)) = inner_dims(warp) else {
        return false;
    };
    let grid = DirectTiles::build(tiles, |&tex| tex);
    let globe = warp.is_globe();
    let neutral = params.neutral_color();
    let all_opaque = neutral && tiles.iter().all(|(_, tex)| tex.is_opaque());
    if fades.is_empty()
        && let Some(mesh) = warp.globe_screen_mesh()
    {
        draw_globe_mesh_tiled(dst, mesh, m, inner_w, inner_h, &grid, params, neutral, all_opaque);
        return true;
    }
    let mut prev: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    let mut curr: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    let mut next: Vec<[f64; 2]> = Vec::with_capacity(inner_w);
    warp.fill_inner_world_row(m, &mut curr);
    // Resolve the parent on a cursor miss, including transitions to a tile with no fade.
    let mut cursor = TileCursor::<(&'a Texture, Option<&ParentFade>)>::new();
    let load = |id: TileId, tex: &'a Texture| (tex, fades.get(&id));
    #[cfg(simd)]
    let (s4, k_simd) = (simd::Shade::new(params, neutral), super::x4::K::new());
    #[cfg(simd)]
    let direct_store = all_opaque && params.opacity == 1.0 && !dst.cull;
    #[cfg(simd)]
    let bias = crate::render::v128::f32x4_splat(crate::render::v128::hoist(0.5_f32.next_down()));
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
        #[cfg(simd)]
        if fades.is_empty() {
            use crate::render::v128::*;
            let interior_row = row > 0 && has_next;
            while col + 4 <= inner_w {
                if interior_row
                    && let Some((z, tx, ty, (tex, _))) = cursor.last()
                    && grid.single_zoom == Some(z)
                    && let Some((u, v, rho2)) =
                        globe_texture_run::<true>(&curr, &next, &prev, col, (z, tx, ty), tex.size(), params.mag)
                {
                    let level = tex.level_from_rho2(params.mag, Filter::Linear, rho2);
                    let (uv, vv) = (f32x4(u[0], u[1], u[2], u[3]), f32x4(v[0], v[1], v[2], v[3]));
                    let c = if all_opaque {
                        s4.shade_uv_opaque(level, uv, vv, &k_simd)
                    } else {
                        s4.shade_uv(level, uv, vv, &k_simd)
                    };
                    if direct_store {
                        super::x4::store_opaque_rgb4(
                            dst,
                            row_base + col,
                            [c[0], c[1], c[2]],
                            k_simd.f255,
                            bias,
                            k_simd.alpha_ff,
                        );
                    } else {
                        super::x4::blend_row4(dst, row_base + col, c);
                    }
                    col += 4;
                    continue;
                }
                // Select each pixel's level once, then shade the four together if they share it.
                let samples: [Option<((&'a crate::image::Level, Filter), f32, f32)>; 4] = std::array::from_fn(|j| {
                    let p = curr[col + j];
                    let (mx, my) = world_unit(p, globe)?;
                    let hit = cursor.resolve(&grid, mx, my, load)?;
                    let (tex, _) = hit.value;
                    let rho2 =
                        globe_pixel_rho2(row, col + j, inner_w, p, &prev, &curr, &next, has_next, hit.scale, tex);
                    let (u, v) = hit.uv();
                    Some((tex.level_from_rho2(params.mag, Filter::Linear, rho2), u, v))
                });
                if let [Some((level, u0, v0)), Some((l1, u1, v1)), Some((l2, u2, v2)), Some((l3, u3, v3))] = samples
                    && [l1, l2, l3].iter().all(|l| std::ptr::eq(l.0, level.0) && l.1 == level.1)
                {
                    let (uv, vv) = (f32x4(u0, u1, u2, u3), f32x4(v0, v1, v2, v3));
                    let c = if all_opaque {
                        s4.shade_uv_opaque(level, uv, vv, &k_simd)
                    } else {
                        s4.shade_uv(level, uv, vv, &k_simd)
                    };
                    if direct_store {
                        super::x4::store_opaque_rgb4(
                            dst,
                            row_base + col,
                            [c[0], c[1], c[2]],
                            k_simd.f255,
                            bias,
                            k_simd.alpha_ff,
                        );
                    } else {
                        super::x4::blend_row4(dst, row_base + col, c);
                    }
                } else {
                    for (j, sample) in samples.into_iter().enumerate() {
                        if let Some(((level, filter), u, v)) = sample {
                            let texel = Texture::sample_level(level, filter, u, v);
                            dst.blend(row_base + col + j, params.shade(texel, neutral));
                        }
                    }
                }
                col += 4;
            }
        }
        #[cfg(not(simd))]
        if fades.is_empty() && row > 0 && has_next {
            while col + 4 <= inner_w {
                if let Some((z, tx, ty, (tex, _))) = cursor.last()
                    && grid.single_zoom == Some(z)
                    && let Some((u, v, rho2)) =
                        globe_texture_run::<true>(&curr, &next, &prev, col, (z, tx, ty), tex.size(), params.mag)
                {
                    let (level, filter) = tex.level_from_rho2(params.mag, Filter::Linear, rho2);
                    for j in 0..4 {
                        let texel = Texture::sample_level(level, filter, u[j], v[j]);
                        dst.blend(row_base + col + j, params.shade(texel, neutral));
                    }
                    col += 4;
                    continue;
                }
                let p = curr[col];
                if let Some((mx, my)) = world_unit(p, globe)
                    && let Some(hit) = cursor.resolve(&grid, mx, my, load)
                {
                    let (tex, _) = hit.value;
                    let rho2 = globe_pixel_rho2(row, col, inner_w, p, &prev, &curr, &next, has_next, hit.scale, tex);
                    let (u, v) = hit.uv();
                    let (level, filter) = tex.level_from_rho2(params.mag, Filter::Linear, rho2);
                    let texel = Texture::sample_level(level, filter, u, v);
                    dst.blend(row_base + col, params.shade(texel, neutral));
                }
                col += 1;
            }
        }
        while col < inner_w {
            let p = curr[col];
            if let Some((mx, my)) = world_unit(p, globe)
                && let Some(hit) = cursor.resolve(&grid, mx, my, load)
            {
                let (tex, fade) = hit.value;
                let rho2 = globe_pixel_rho2(row, col, inner_w, p, &prev, &curr, &next, has_next, hit.scale, tex);
                let (u, v) = hit.uv();
                let (level, filter) = tex.level_from_rho2(params.mag, Filter::Linear, rho2);
                let mut texel = Texture::sample_level(level, filter, u, v);
                if let Some(fade) = fade {
                    let p_scale = (1u32 << fade.parent_id.z) as f64;
                    let pu = (mx * p_scale - fade.parent_id.x as f64).clamp(0.0, 1.0) as f32;
                    let pv = (my * p_scale - fade.parent_id.y as f64).clamp(0.0, 1.0) as f32;
                    let p_rho2 =
                        globe_pixel_rho2(row, col, inner_w, p, &prev, &curr, &next, has_next, p_scale, &fade.tex);
                    let (level, filter) = fade.tex.level_from_rho2(params.mag, Filter::Linear, p_rho2);
                    let parent_texel = Texture::sample_level(level, filter, pu, pv);
                    texel = fade.mix(parent_texel, texel);
                }
                dst.blend(row_base + col, params.shade(texel, neutral));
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
    let neutral = params.neutral_color();
    image_samples(warp, corners, warp_params, tex, |i, u, v, lambda| {
        let texel = tex.sample(u, v, params.mag, Filter::Linear, lambda);
        dst.blend(i, params.shade(texel, neutral));
    })
}

/// Both backends invert the same quad and choose the mip level from its local scale.
fn image_samples(
    warp: &crate::reproject::Warp,
    corners: [P; 4],
    warp_params: [f64; 3],
    tex: &Texture,
    mut sample: impl FnMut(usize, f32, f32, f32),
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
        let row_base = y * w + m;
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
            let lambda = if my <= 1e-9 || my >= 1.0 - 1e-8 {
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
            sample(row_base + col, u as f32, v as f32, lambda);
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
    grid: &DirectTiles<&'a Texture>,
    params: &RasterParams,
    neutral: bool,
    all_opaque: bool,
) {
    const BAND: usize = 32;
    let grid_n = mesh.globe.grid_n;
    let verts = project_globe_mesh_vertices(mesh);
    let num_bands = inner_h.div_ceil(BAND);
    let mut band_bins: Vec<Vec<u32>> = (0..num_bands).map(|_| Vec::with_capacity(1024)).collect();
    bin_globe_triangles(&verts, grid_n, inner_w, inner_h, BAND, &mut band_bins);

    let band_rows = (BAND + 2).min(inner_h);
    let mut band = vec![[f64::NAN; 2]; band_rows * inner_w];
    let mut tile_cursor = TileCursor::<&'a Texture>::new();

    #[cfg(simd)]
    let (s4, k_simd) = (simd::Shade::new(params, neutral), super::x4::K::new());
    #[cfg(simd)]
    let direct_store = all_opaque && params.opacity == 1.0 && !dst.cull;
    #[cfg(simd)]
    let bias = crate::render::v128::f32x4_splat(crate::render::v128::hoist(0.5_f32.next_down()));
    #[cfg(not(simd))]
    let _ = all_opaque;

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

            #[cfg(simd)]
            {
                use crate::render::v128::*;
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
                        let (uv, vv) = (f32x4(us[0], us[1], us[2], us[3]), f32x4(vs[0], vs[1], vs[2], vs[3]));
                        let c = if all_opaque {
                            s4.shade_uv_opaque(lvl, uv, vv, &k_simd)
                        } else {
                            s4.shade_uv(lvl, uv, vv, &k_simd)
                        };
                        if direct_store {
                            super::x4::store_opaque_rgb4(
                                dst,
                                row_base + start,
                                [c[0], c[1], c[2]],
                                k_simd.f255,
                                bias,
                                k_simd.alpha_ff,
                            );
                        } else {
                            super::x4::blend_row4(dst, row_base + start, c);
                        }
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
                        && let Some((z, tx, ty, tex)) = tile_cursor.last()
                        && grid.single_zoom == Some(z)
                        && let Some((u, v, rho2)) = globe_texture_run::<false>(
                            curr_row,
                            next_row,
                            prev_row,
                            col,
                            (z, tx, ty),
                            tex.size(),
                            params.mag,
                        )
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
                    let Some(hit) = tile_cursor.resolve(grid, mx, my, |_, tex| tex) else {
                        continue;
                    };
                    let rho2 = globe_pixel_rho2(
                        row, col, inner_w, p, prev_row, curr_row, next_row, has_next, hit.scale, hit.value,
                    );
                    let lvl = hit.value.level_from_rho2(params.mag, Filter::Linear, rho2);
                    let same_lvl = run_lvl.is_some_and(|cur| std::ptr::eq(cur.0, lvl.0) && cur.1 == lvl.1);
                    if run_len > 0 && (!same_lvl || run_start + run_len != col) {
                        flush(dst, run_start, run_len, run_lvl.unwrap(), us, vs);
                        run_len = 0;
                    }
                    if run_len == 0 {
                        run_start = col;
                        run_lvl = Some(lvl);
                    }
                    let (u, v) = hit.uv();
                    us[run_len] = u;
                    vs[run_len] = v;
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
            #[cfg(not(simd))]
            {
                let mut col = lo;
                while col < hi {
                    if has_next
                        && col + 4 <= hi
                        && let Some((z, tx, ty, tex)) = tile_cursor.last()
                        && grid.single_zoom == Some(z)
                        && let Some((u, v, rho2)) = globe_texture_run::<false>(
                            curr_row,
                            next_row,
                            prev_row,
                            col,
                            (z, tx, ty),
                            tex.size(),
                            params.mag,
                        )
                    {
                        let (lvl, filter) = tex.level_from_rho2(params.mag, Filter::Linear, rho2);
                        for j in 0..4 {
                            let texel = Texture::sample_level(lvl, filter, u[j], v[j]);
                            dst.blend(row_base + col + j, params.shade(texel, neutral));
                        }
                        col += 4;
                        continue;
                    }
                    let p = curr_row[col];
                    col += 1;
                    if !p[0].is_finite() {
                        continue;
                    }
                    let mx = wrap_unit(p[0]);
                    let my = p[1].clamp(0.0, 1.0 - 1e-12);
                    let Some(hit) = tile_cursor.resolve(grid, mx, my, |_, tex| tex) else {
                        continue;
                    };
                    let rho2 = globe_pixel_rho2(
                        row,
                        col - 1,
                        inner_w,
                        p,
                        prev_row,
                        curr_row,
                        next_row,
                        has_next,
                        hit.scale,
                        hit.value,
                    );
                    let (lvl, filter) = hit.value.level_from_rho2(params.mag, Filter::Linear, rho2);
                    let (u, v) = hit.uv();
                    let texel = Texture::sample_level(lvl, filter, u, v);
                    dst.blend(row_base + col - 1, params.shade(texel, neutral));
                }
            }
        }
    }
}

// Return a representative rho² only when all four samples agree on the
// level and filter. Try the base level before consulting the row above.
// `WRAP` also accepts longitudes in neighboring world copies.
#[inline(always)]
fn globe_texture_run<const WRAP: bool>(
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
        let (u, v, rho2) = globe_texture_run::<false>(&r, &r, &[], 0, tile, size, Filter::Nearest).unwrap();
        assert_eq!(rho2, 0.);
        assert_eq!(u, [0.5, 0.5 + 1. / 256., 0.5 + 2. / 256., 0.5 + 3. / 256.]);
        assert_eq!(v, [0.5; 4]);
        let wide = row(1.25);
        assert!(globe_texture_run::<false>(&wide, &wide, &[], 0, tile, size, Filter::Nearest).is_none());
        assert!(globe_texture_run::<false>(&wide, &wide, &[], 0, tile, size, Filter::Linear).is_some());
        let minified = row(1.5);
        assert!(globe_texture_run::<false>(&minified, &minified, &[], 0, tile, size, Filter::Linear).is_none());
        assert!(globe_texture_run::<false>(&r, &r, &[], 0, tile, (256, 128), Filter::Linear).is_none());
        let seam = r.map(|[x, y]| [x - 0.25 - 3. / 512., y]);
        assert!(globe_texture_run::<false>(&seam, &seam, &[], 0, (1, 0, 0), size, Filter::Linear).is_none());
        for y in [f64::NAN, 0.25 + 2. / 512.] {
            let mut below = r;
            below[3][1] = y;
            assert!(globe_texture_run::<false>(&r, &below, &[], 0, tile, size, Filter::Linear).is_none());
        }
    }

    #[test]
    fn globe_run_accepts_neighboring_world_copies_only_when_wrapping() {
        // Powers of two keep the shifted longitudes and their differences exact.
        for step in [0.5, 2.0, 4.0] {
            let d = step / 1024.0;
            let row =
                |shift: f64, y: f64| -> [P; 6] { std::array::from_fn(|i| [shift + 0.25 + i as f64 * d, 0.5 + y * d]) };
            let run = |shift| {
                let (above, pixels, below) = (row(shift, 1.0), row(shift, 2.0), row(shift, 3.0));
                let tile = (1, 0, 1);
                (
                    globe_texture_run::<true>(&pixels, &below, &above, 1, tile, (512, 512), Filter::Linear),
                    globe_texture_run::<false>(&pixels, &below, &above, 1, tile, (512, 512), Filter::Linear),
                )
            };
            let (home, plain) = run(0.0);
            assert!(home.is_some() && home == plain);
            for shift in [-1.0, 1.0] {
                assert_eq!(run(shift), (home, None));
            }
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
            let (u, v, rho2) = globe_texture_run::<false>(&row, &below, &above, 0, (0, 0, 0), tex.size(), mag).unwrap();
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
        let run = |r: &[P; 4], a: &[P; 4], b: &[P; 4]| {
            globe_texture_run::<false>(r, b, a, 0, (0, 0, 0), tex.size(), Filter::Linear)
        };
        assert!(globe_texture_run::<false>(&row, &below, &[], 0, (0, 0, 0), tex.size(), Filter::Linear).is_none());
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
            globe_texture_run::<false>(row, below, above, 1, (0, 0, 0), tex.size(), Filter::Nearest)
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
    fn aligned_copy_matches_raster_triangles_and_respects_clip() {
        let level =
            crate::image::Level { w: 32, h: 8, px: (0..=255u8).map(|v| [v, 255 - v, v.rotate_left(3), 255]).collect() };
        let params = RasterParams::default_paint();
        let uv = [[0., 0.], [1., 0.], [0., 1.], [1., 1.]];
        for [x, y] in [[0., 0.], [-9., -3.], [14., 5.], [-32., 1.]] {
            let pts = [[x, y], [x + 32., y], [x, y + 8.], [x + 32., y + 8.]];
            for clip in [[0, 0, 32, 8], [3, 1, 29, 7]] {
                let blank = || {
                    let mut t = Target::cleared(32, 8, [1, 2, 3, 64]);
                    t.clip = clip;
                    t
                };
                let mut got = blank();
                assert!(copy_aligned(&mut got, pts, &level));
                for filter in [Filter::Nearest, Filter::Linear] {
                    let mut expected = blank();
                    for tri in [[1, 0, 2], [1, 2, 3]] {
                        raster::triangle(&mut expected, None, tri.map(|i| pts[i]), tri.map(|i| uv[i]), &mut |t| {
                            Some(params.shade(Texture::sample_level(&level, filter, t[0], t[1]), true))
                        });
                    }
                    assert_eq!(got.px, expected.px);
                }
            }
        }
    }

    #[test]
    fn aligned_copy_rejects_subpixel_and_transformed_quads() {
        let level = crate::image::Level { w: 2, h: 2, px: vec![[255; 4]; 4] };
        let mut dst = Target::cleared(4, 4, [0; 4]);
        let pts = [[0., 0.], [2., 0.], [0., 2.], [2., 2.]];
        for q in [
            pts.map(|[x, y]| [x + 0.25, y]),
            pts.map(|[x, y]| [2. - y, x]),
            pts.map(|[x, y]| [x * 2., y]),
            [pts[0], pts[1], pts[2], [2., 2.0f64.next_up()]],
        ] {
            assert!(!copy_aligned(&mut dst, q, &level));
        }
        assert_eq!(dst.px, [[0; 4]; 16]);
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

    #[test]
    fn default_paint_matches_parsed_raster_layer() {
        let style = crate::style::Style::parse(serde_json::json!({
            "version": 8,
            "sources": { "r": { "type": "raster", "tiles": ["https://example.invalid/{z}/{x}/{y}.png"] } },
            "layers": [{ "id": "r", "type": "raster", "source": "r" }]
        }));
        let r = crate::Renderer::new(
            r#"{"version":8,"sources":{"r":{"type":"raster","tiles":["https://example.invalid/{z}/{x}/{y}.png"]}},"layers":[{"id":"r","type":"raster","source":"r"}]}"#,
            crate::View::tile(0, 0, 0, 256),
        )
        .unwrap();
        let parsed = RasterParams::new(&style.layers[0], &r.ctx()).unwrap();
        let default = RasterParams::default_paint();
        assert_eq!(default.opacity, parsed.opacity);
        assert_eq!(default.brightness_low, parsed.brightness_low);
        assert_eq!(default.brightness_high, parsed.brightness_high);
        assert_eq!(default.saturation, parsed.saturation);
        assert_eq!(default.contrast, parsed.contrast);
        assert_eq!(default.spin, parsed.spin);
        assert!(matches!((default.mag, parsed.mag), (Filter::Linear, Filter::Linear)));
        assert_eq!(default.fade_duration, parsed.fade_duration);
        assert!(default.neutral_color());
    }

    #[cfg(simd)]
    #[test]
    fn interior_block_range_guarantees_in_bounds_bilinear_indices() {
        let cases = [
            // (dim, x0, n_blocks, row, gx, p0x)
            (256usize, 0usize, 64usize, 0.0f64, 1.0 / 256.0, 0.0f64),
            (256, 3, 60, 1.0, -1.0 / 256.0, 3.0),
            (256, 10, 40, -0.05, 1.1 / 160.0, 10.0),
            (256, 0, 64, 0.5, 0.0, 0.0),
            (256, 0, 64, 0.001, 0.0, 0.0),
            (4, 0, 16, 0.0, 0.25, 0.0),
            (3, 0, 16, 0.5, 0.01, 0.0),
            (256, 0, 0, 0.5, 0.01, 0.0),
            (256, 0, 64, f64::NAN, 0.01, 0.0),
            (256, 0, 64, 0.5, f64::INFINITY, 0.0),
        ];
        for (dim, x0, n_blocks, row, gx, p0x) in cases {
            let (b0, b1) = simd::interior_block_range(row, gx, p0x, x0, n_blocks, dim as f64, dim);
            assert!(b0 <= b1 && b1 <= n_blocks);
            for b in b0..b1 {
                for lane in 0..4 {
                    let x = x0 + b * 4 + lane;
                    let tx = ((row + gx * (x as f64 + 0.5 - p0x)) * dim as f64) as f32;
                    let xi = (tx - 0.5).floor() as i32;
                    assert!(
                        xi >= 0 && xi < dim as i32 - 1,
                        "out of bounds xi={xi} at dim={dim} x={x} tx={tx} range=({b0},{b1})"
                    );
                }
            }
        }
    }

    #[cfg(simd)]
    #[test]
    fn parent_fade_simd_matches_scalar() {
        use crate::render::v128::*;
        let mk_tex = |seed: u8| {
            let mut px = Vec::with_capacity(8 * 8);
            for y in 0..8u8 {
                for x in 0..8u8 {
                    let a = 120u8.saturating_add((x.wrapping_mul(17) ^ y.wrapping_mul(31) ^ seed) % 136);
                    let r = ((x.wrapping_mul(29).wrapping_add(seed) as u16) * a as u16 / 255) as u8;
                    let g = ((y.wrapping_mul(37).wrapping_add(seed) as u16) * a as u16 / 255) as u8;
                    let b = (((x ^ y).wrapping_mul(41).wrapping_add(seed) as u16) * a as u16 / 255) as u8;
                    px.push([r, g, b, a]);
                }
            }
            Texture::from_premultiplied(8, 8, px, false)
        };
        let child_tex = mk_tex(13);
        let parent_tex = std::rc::Rc::new(mk_tex(97));
        let k = crate::render::x4::K::new();
        let params_list = [
            RasterParams::default_paint(),
            RasterParams {
                opacity: 0.72,
                brightness_low: 0.1,
                brightness_high: 0.85,
                saturation: 0.35,
                contrast: 1.25,
                spin: [0.8, 0.15, 0.05],
                mag: Filter::Linear,
                fade_duration: 300.0,
            },
        ];
        for params in &params_list {
            let neutral = params.neutral_color();
            let shade4 = simd::Shade::new(params, neutral);
            for t in [0.0f32, 0.25, 0.63, 0.99] {
                let fade =
                    ParentFade { tex: std::rc::Rc::clone(&parent_tex), parent_id: TileId { z: 2, x: 1, y: 1 }, t };
                let [scale, ox, oy] = fade.part(&TileId { z: 4, x: 5, y: 6 }).unwrap();
                let fade4 = simd::Fade::new(ox as f32, oy as f32, scale as f32, t);
                let us = [0.05f32, 0.31, 0.67, 0.94];
                let vs = [0.12f32, 0.44, 0.78, 0.89];
                let child_lvl = child_tex.level(params.mag, Filter::Linear, 0.0);
                let parent_lvl = parent_tex.level(params.mag, Filter::Linear, 0.0);
                let out = shade4.shade_fade_uv(
                    child_lvl,
                    parent_lvl,
                    f32x4(us[0], us[1], us[2], us[3]),
                    f32x4(vs[0], vs[1], vs[2], vs[3]),
                    &fade4,
                    &k,
                );
                let got: [[f32; 4]; 4] = std::array::from_fn(|c| {
                    [
                        f32x4_extract_lane::<0>(out[c]),
                        f32x4_extract_lane::<1>(out[c]),
                        f32x4_extract_lane::<2>(out[c]),
                        f32x4_extract_lane::<3>(out[c]),
                    ]
                });
                for lane in 0..4 {
                    let ct = Texture::sample_level(child_lvl.0, child_lvl.1, us[lane], vs[lane]);
                    let pu = (ox + us[lane] as f64 * scale) as f32;
                    let pv = (oy + vs[lane] as f64 * scale) as f32;
                    let pt = Texture::sample_level(parent_lvl.0, parent_lvl.1, pu, pv);
                    let expected = params.shade(fade.mix(pt, ct), neutral);
                    for c in 0..4 {
                        assert!(
                            (got[c][lane] - expected[c]).abs() < 1e-5,
                            "neutral={neutral} t={t} lane={lane} c={c}: got={} expected={}",
                            got[c][lane],
                            expected[c]
                        );
                    }
                }
            }
        }
    }
}
