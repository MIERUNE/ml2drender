//! Raster layers (raster tiles and image sources): MapLibre's `raster` shaders.

use super::direct::{DirectTiles, TileCursor, finite_diff_xy, inner_dims, world_diff, world_unit, wrap_unit};
use super::raster;
use super::raster::{Mask, Target};
use super::{Ctx, EXTENT, num};
use crate::image::{Filter, Texture};
use crate::style::Layer;
use crate::tile::{RenderTile, TileId};

mod cpu;
mod globe;
#[cfg(feature = "gpu-prototype")]
pub(crate) mod gpu;
mod projected;
mod sampling;
#[cfg(simd)]
mod simd;
#[cfg(test)]
mod tests;

pub(crate) use cpu::draw_quad;
pub(crate) use projected::{draw_direct_image, draw_direct_tiled};

type P = [f64; 2];

/// Parent fallback texture blended underneath a newly loaded child tile during `raster-fade-duration`.
pub struct ParentFade {
    pub tex: std::sync::Arc<Texture>,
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

/// The copies of an image in each world that may be visible.
pub(crate) fn image_quads(
    coordinates: &[[f64; 2]; 4],
    ctx: &Ctx,
    (w, h): (usize, usize),
) -> Option<impl Iterator<Item = Quad> + use<>> {
    let (id, corners) = crate::image_tile(coordinates, ctx.transform.identity)?;
    let warp = crate::image_warp(&corners);
    let parallelogram = warp == [0.0, 0.0, 1.0] && {
        let [tl, tr, br, bl] = corners;
        tl[0] + br[0] == tr[0] + bl[0] && tl[1] + br[1] == tr[1] + bl[1]
    };
    let wraps = if ctx.transform.identity {
        0..=0
    } else {
        let corners_world = [[0.0, 0.0], [w as f64, 0.0], [0.0, h as f64], [w as f64, h as f64]]
            .map(|p| ctx.transform.screen_to_world(p));
        let ws = ctx.transform.world_size;
        let (x0, x1) =
            corners_world.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), p| (a.min(p[0]), b.max(p[0])));
        (x0 / ws).floor() as i32 - 1..=(x1 / ws).floor() as i32 + 1
    };
    Some(wraps.map(move |wrap| {
        let tile = RenderTile { overscaled_z: id.z, wrap, canonical: id };
        Quad { tile, corners, warp, subdivided: warp[2] > 0.0 && !parallelogram }
    }))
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
