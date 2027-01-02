//! Tile smoothness analysis, quadratic/cubic projection approximations, tile masks and clip culling.

use std::rc::Rc;

use super::densify::{
    BEND_PX, CUBIC_HALF, CUBIC_PX, Cubic, Granularity, PROJECTED_SEGMENT, SMOOTH_BUFFER, SMOOTH_GRID, SmoothGrid,
    Split, projected_step,
};
use super::raster::Mask;
use super::{Ctx, EXTENT};
use crate::hash::HashMap;
use crate::tile::RenderTile;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TileSmooth {
    Rough,
    Smooth,
    Flat,
}

/// Certified 2D quadratic approximation of `to_screen` over `[-SMOOTH_BUFFER, EXTENT + SMOOTH_BUFFER]`,
/// verified across the 25×25 smoothness grid to within 0.005 device pixels.
#[derive(Clone, Copy)]
pub(crate) struct TileScreenQuad {
    pub(super) c0: [f64; 2],
    pub(super) cu: [f64; 2],
    pub(super) cv: [f64; 2],
    pub(super) cuu: [f64; 2],
    pub(super) cvv: [f64; 2],
    pub(super) cuv: [f64; 2],
    /// When the linear fit alone stays within 0.005 px across the smoothness grid:
    /// `(origin_at_tile_0_0, dx_per_tile_unit, dy_per_tile_unit)`.
    pub(super) linear: Option<([f64; 2], [f64; 2], [f64; 2])>,
    /// Constant tile-to-screen rotation `(sin, cos)` when `linear` is locally conformal
    /// within `1e-3` radians (`<= 0.005 px` on a 10 px stroke).
    pub(super) conformal: Option<(f64, f64)>,
}

impl TileScreenQuad {
    /// Through the corners, the middles of the sides and the center of a `smooth_grid`. It may be far off elsewhere.
    fn through(warp: &crate::reproject::Warp, grid: &[[f64; 2]]) -> Self {
        let n = SMOOTH_GRID;
        let half = n / 2;
        let s = |i: usize, j: usize| warp.crs_to_screen(grid[j * (n + 1) + i]);
        let (smm, s0m, spm) = (s(0, 0), s(half, 0), s(n, 0));
        let (sm0, s00, sp0) = (s(0, half), s(half, half), s(n, half));
        let (smp, s0p, spp) = (s(0, n), s(half, n), s(n, n));
        Self {
            c0: s00,
            cu: [0.5 * (sp0[0] - sm0[0]), 0.5 * (sp0[1] - sm0[1])],
            cv: [0.5 * (s0p[0] - s0m[0]), 0.5 * (s0p[1] - s0m[1])],
            cuu: [0.5 * (sp0[0] + sm0[0]) - s00[0], 0.5 * (sp0[1] + sm0[1]) - s00[1]],
            cvv: [0.5 * (s0p[0] + s0m[0]) - s00[0], 0.5 * (s0p[1] + s0m[1]) - s00[1]],
            cuv: [0.25 * (spp[0] - smp[0] - spm[0] + smm[0]), 0.25 * (spp[1] - smp[1] - spm[1] + smm[1])],
            linear: None,
            conformal: None,
        }
    }

    /// The one that gives at `p` what this gives at `p` + `d` (tile units).
    pub(super) fn shifted(&self, d: [f64; 2]) -> Self {
        let [a, b] = d.map(|d| d / (EXTENT * 0.5 + SMOOTH_BUFFER));
        let each = |f: &dyn Fn(usize) -> f64| [f(0), f(1)];
        let linear = self
            .linear
            .map(|(s0, ex, ey)| ([s0[0] + d[0] * ex[0] + d[1] * ey[0], s0[1] + d[0] * ex[1] + d[1] * ey[1]], ex, ey));
        Self {
            c0: self.eval([EXTENT * 0.5 + d[0], EXTENT * 0.5 + d[1]]),
            cu: each(&|i| self.cu[i] + 2.0 * a * self.cuu[i] + b * self.cuv[i]),
            cv: each(&|i| self.cv[i] + 2.0 * b * self.cvv[i] + a * self.cuv[i]),
            linear,
            ..*self
        }
    }

    #[inline(always)]
    pub(crate) fn eval(&self, p: [f64; 2]) -> [f64; 2] {
        if let Some((s0, ex, ey)) = self.linear {
            return [s0[0] + p[0] * ex[0] + p[1] * ey[0], s0[1] + p[0] * ex[1] + p[1] * ey[1]];
        }
        const HALF: f64 = EXTENT * 0.5;
        const INV_SPAN: f64 = 1.0 / (EXTENT * 0.5 + SMOOTH_BUFFER);
        let u = (p[0] - HALF) * INV_SPAN;
        let v = (p[1] - HALF) * INV_SPAN;
        [
            self.c0[0] + u * (self.cu[0] + u * self.cuu[0] + v * self.cuv[0]) + v * (self.cv[0] + v * self.cvv[0]),
            self.c0[1] + u * (self.cu[1] + u * self.cuu[1] + v * self.cuv[1]) + v * (self.cv[1] + v * self.cvv[1]),
        ]
    }

    /// Constant `(sin, cos)` tile-to-screen rotation when the certified affine is conformal.
    #[inline(always)]
    pub(crate) fn conformal_rotation(&self) -> Option<(f64, f64)> {
        self.conformal
    }
}

/// The rotations (sin, cos) of `Transform::local_frame` on a grid over a tile, interpolated in
/// between: they vary slowly, and each costs two extra projections.
pub struct RotationGrid(Vec<(f64, f64)>);

impl RotationGrid {
    const N: usize = 8;

    /// At tile point `p` (tile units).
    pub fn at(&self, p: [f64; 2]) -> (f64, f64) {
        let n = Self::N;
        let g = |v: f64| (v / EXTENT * n as f64).clamp(0.0, n as f64 - 1e-9);
        let (gx, gy) = (g(p[0]), g(p[1]));
        let (i, j, fx, fy) = (gx as usize, gy as usize, gx.fract(), gy.fract());
        let at = |i: usize, j: usize| self.0[j * (n + 1) + i];
        let lerp = |k: fn((f64, f64)) -> f64| {
            (k(at(i, j)) * (1.0 - fx) + k(at(i + 1, j)) * fx) * (1.0 - fy)
                + (k(at(i, j + 1)) * (1.0 - fx) + k(at(i + 1, j + 1)) * fx) * fy
        };
        let (s, c) = (lerp(|r| r.0), lerp(|r| r.1));
        let len = (s * s + c * c).sqrt();
        if len > 0.0 { (s / len, c / len) } else { (0.0, 1.0) }
    }
}

/// Reject a polygon only when every vertex lies past the same clip edge.
/// Start with the first vertex so an on-screen polygon needs no extra scan.
/// Leave a pixel for antialiasing and subpixel rounding.
pub(super) fn outside_clip(screen: &[[f64; 2]], clip: [usize; 4]) -> bool {
    outside_clip_padded(screen, clip, 1.0)
}

/// Inverse of a tile's affine `to_screen` map (flat Mercator, or the linear part of a certified
/// [`TileScreenQuad`] padded by its quadratic deviation) for fast tile-space clip culling.
pub(super) struct TileClipInv {
    base: [f64; 4],
    pad_scale: [f64; 2],
    smooth_only: bool,
}

impl TileClipInv {
    pub(super) fn new(to_screen: &impl Fn([f64; 2]) -> [f64; 2], clip: [usize; 4]) -> Option<Self> {
        let s0 = to_screen([0.0, 0.0]);
        let s1 = to_screen([EXTENT, 0.0]);
        let s2 = to_screen([0.0, EXTENT]);
        Self::from_affine(s0, [s1[0] - s0[0], s1[1] - s0[1]], [s2[0] - s0[0], s2[1] - s0[1]], clip, [0.0, 0.0], false)
    }

    /// Conservative clip inverse over `[-SMOOTH_BUFFER, EXTENT + SMOOTH_BUFFER]` from a certified
    /// `TileScreenQuad`, expanding the screen clip by the exact bound on quadratic deviation plus
    /// `extra_pad_px`. Only bounds inside the smooth buffer may be culled with the result.
    pub(super) fn from_quad(q: TileScreenQuad, clip: [usize; 4], extra_pad_px: f64) -> Option<Self> {
        if !extra_pad_px.is_finite() || extra_pad_px < 0.0 {
            return None;
        }
        const HALF: f64 = EXTENT * 0.5;
        const INV_SPAN: f64 = 1.0 / (EXTENT * 0.5 + SMOOTH_BUFFER);
        let half_u = HALF * INV_SPAN;
        let span_u = EXTENT * INV_SPAN;
        let s0 = [q.c0[0] - half_u * (q.cu[0] + q.cv[0]), q.c0[1] - half_u * (q.cu[1] + q.cv[1])];
        let ex = [span_u * q.cu[0], span_u * q.cu[1]];
        let ey = [span_u * q.cv[0], span_u * q.cv[1]];
        let nl = [
            q.cuu[0].abs() + q.cvv[0].abs() + q.cuv[0].abs() + 0.005 + extra_pad_px,
            q.cuu[1].abs() + q.cvv[1].abs() + q.cuv[1].abs() + 0.005 + extra_pad_px,
        ];
        Self::from_affine(s0, ex, ey, clip, nl, true)
    }

    fn from_affine(
        s0: [f64; 2],
        ex: [f64; 2],
        ey: [f64; 2],
        clip: [usize; 4],
        pad_xy: [f64; 2],
        smooth_only: bool,
    ) -> Option<Self> {
        if clip[0] >= clip[2] || clip[1] >= clip[3] {
            return None;
        }
        let det = ex[0] * ey[1] - ex[1] * ey[0];
        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }
        let inv_det = EXTENT / det;
        let [l, t, r, b] = [
            clip[0] as f64 - pad_xy[0],
            clip[1] as f64 - pad_xy[1],
            clip[2] as f64 + pad_xy[0],
            clip[3] as f64 + pad_xy[1],
        ];
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for [sx, sy] in [[l, t], [r, t], [r, b], [l, b]] {
            let dx = sx - s0[0];
            let dy = sy - s0[1];
            let tx = (dx * ey[1] - dy * ey[0]) * inv_det;
            let ty = (ex[0] * dy - ex[1] * dx) * inv_det;
            if !(tx.is_finite() && ty.is_finite()) {
                return None;
            }
            min_x = min_x.min(tx);
            min_y = min_y.min(ty);
            max_x = max_x.max(tx);
            max_y = max_y.max(ty);
        }
        let pad_x = (ey[1].abs() + ey[0].abs()) * inv_det.abs();
        let pad_y = (ex[0].abs() + ex[1].abs()) * inv_det.abs();
        if !(pad_x.is_finite() && pad_y.is_finite()) {
            return None;
        }
        Some(Self { base: [min_x, min_y, max_x, max_y], pad_scale: [pad_x, pad_y], smooth_only })
    }

    #[inline]
    pub(super) fn smooth_only(&self) -> bool {
        self.smooth_only
    }

    #[inline]
    pub(super) fn padded(&self, pad_px: f64) -> Option<[f32; 4]> {
        if !pad_px.is_finite() || pad_px < 0.0 {
            return None;
        }
        let px = pad_px * self.pad_scale[0];
        let py = pad_px * self.pad_scale[1];
        Some([
            ((self.base[0] - px) as f32).next_down(),
            ((self.base[1] - py) as f32).next_down(),
            ((self.base[2] + px) as f32).next_up(),
            ((self.base[3] + py) as f32).next_up(),
        ])
    }
}

#[inline]
pub(super) fn bounds_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3]
}

pub(super) fn outside_clip_padded(screen: &[[f64; 2]], [left, top, right, bottom]: [usize; 4], pad: f64) -> bool {
    let Some(&[x, y]) = screen.first() else { return true };
    let (l, t) = (left as f64 - pad, top as f64 - pad);
    let (r, b) = (right as f64 + pad, bottom as f64 + pad);
    (x < l && screen.iter().all(|p| p[0] < l))
        || (x > r && screen.iter().all(|p| p[0] > r))
        || (y < t && screen.iter().all(|p| p[1] < t))
        || (y > b && screen.iter().all(|p| p[1] > b))
}

/// Tile masks of a projected output: each pixel belongs to the highest-zoom tile containing its
/// Mercator position (tile boundaries curve there, so they are not drawn as quads), unwrapped
/// to within 0.5 of `central_x` like the drawn geometry.
fn projected_masks(
    tiles: &[RenderTile],
    w: usize,
    h: usize,
    world: &crate::reproject::Warp,
    central_x: Option<f64>,
) -> Vec<Mask> {
    #[cfg(feature = "gpu-prototype")]
    let with_pixels = world.with_pixels();
    #[cfg(feature = "gpu-prototype")]
    let world = with_pixels.as_ref().unwrap_or(world);
    let mut zooms: Vec<u8> = tiles.iter().map(|t| t.canonical.z).collect();
    crate::sort_cold_by(&mut zooms, |a, b| b.cmp(a));
    zooms.dedup();
    // (z, x across world copies, y) → tile index.
    let index: HashMap<(u8, i64, i64), usize> = tiles
        .iter()
        .enumerate()
        .map(|(i, t)| {
            ((t.canonical.z, t.wrap as i64 * (1i64 << t.canonical.z) + t.canonical.x as i64, t.canonical.y as i64), i)
        })
        .collect();
    if let &[z] = zooms.as_slice() {
        let n = (1u64 << z) as f64;
        let mut last: Option<((i64, i64), u32)> = None;
        return Mask::from_owner_blocks(w, h, tiles.len(), |emit| {
            world.for_each_owner_block(
                z,
                |m| {
                    if m[0].is_nan() {
                        return u32::MAX;
                    }
                    let x = central_x.map_or(m[0], |c| m[0] - (m[0] - c).round());
                    let key = ((x * n).floor() as i64, (m[1] * n).floor() as i64);
                    match last {
                        Some((k, id)) if k == key => id,
                        _ => {
                            let id = index.get(&(z, key.0, key.1)).map_or(u32::MAX, |&i| i as u32);
                            last = Some((key, id));
                            id
                        }
                    }
                },
                emit,
            );
        });
    }
    // Neighboring pixels mostly fall in the same tiles: the last lookup per zoom.
    type Lookup = ((i64, i64), Option<usize>);
    let mut last: Vec<Option<Lookup>> = vec![None; zooms.len()];
    Mask::from_owner_blocks(w, h, tiles.len(), |emit| {
        world.for_each_owner_block(
            zooms.first().copied().unwrap_or(0),
            |m| {
                if m[0].is_nan() {
                    return u32::MAX;
                }
                let x = central_x.map_or(m[0], |c| m[0] - (m[0] - c).round());
                let found = zooms.iter().zip(&mut last).find_map(|(&z, last)| {
                    let n = (1u64 << z) as f64;
                    let key = ((x * n).floor() as i64, (m[1] * n).floor() as i64);
                    match *last {
                        Some((k, i)) if k == key => i,
                        _ => {
                            let i = index.get(&(z, key.0, key.1)).copied();
                            *last = Some((key, i));
                            i
                        }
                    }
                });
                found.map_or(u32::MAX, |i| i as u32)
            },
            emit,
        );
    })
}

/// Device pixels under which `bent` chords are not checked when drawing: they are most edges.
pub const BENT_MIN: f64 = 32.0;

/// Whether the projected segment `a`–`b` (tile units, drawn from `sa` to `sb`) strays from its chord by
/// over a quarter of the chord's length at its midpoint: it passes a singularity of the projection,
/// and its chord cuts across the map. Chords under `min` projected units are not checked: they can
/// only misdraw that much.
pub(super) fn bent(
    to_screen: impl Fn([f64; 2]) -> [f64; 2],
    a: [f64; 2],
    b: [f64; 2],
    sa: [f64; 2],
    sb: [f64; 2],
    min: f64,
) -> bool {
    let len2 = (sb[0] - sa[0]).powi(2) + (sb[1] - sa[1]).powi(2);
    if !(len2 >= min * min) {
        return false;
    }
    let m = to_screen([(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0]);
    let d = [(sa[0] + sb[0]) / 2.0 - m[0], (sa[1] + sb[1]) / 2.0 - m[1]];
    16.0 * (d[0] * d[0] + d[1] * d[1]) > len2
}

#[cfg(feature = "gpu-prototype")]
impl TileScreenQuad {
    /// What the shader needs to do the same as `eval`.
    pub(crate) fn numbers(&self) -> [f32; super::globe::NUMBERS] {
        let mut out = [0.; super::globe::NUMBERS];
        let terms = [self.c0, self.cu, self.cv, self.cuu, self.cvv, self.cuv];
        out[..12].iter_mut().zip(terms.as_flattened()).for_each(|(to, v)| *to = *v as f32);
        [out[12], out[13]] = [(EXTENT / 2.) as f32, (EXTENT / 2. + SMOOTH_BUFFER) as f32];
        out[27] = 3.;
        out
    }

    /// For `gpu::camera::TileCamera`: the terms over a tile from -1 to 1, with positions relative to `middle`.
    pub(crate) fn terms(&self, middle: [f64; 2]) -> [[f64; 2]; 6] {
        const A: f64 = EXTENT * 0.5 / (EXTENT * 0.5 + SMOOTH_BUFFER);
        let [linear, square] = [A, A * A].map(|k| move |v: [f64; 2]| v.map(|v| v * k));
        let c0 = [self.c0[0] - middle[0], self.c0[1] - middle[1]];
        [c0, linear(self.cu), linear(self.cv), square(self.cuu), square(self.cvv), square(self.cuv)]
    }

    /// Whether the projection turns every direction at a point of the tile by nearly the same angle.
    /// Web Mercator, which takes the ellipsoid for a sphere, is itself off by up to 0.7%. Within 1%, a direction is
    /// turned by at most 0.005 too much, which moves the edge of a stroke of 20 pixels by 0.05.
    pub(super) fn is_conformal(&self) -> bool {
        [[-1., -1.], [1., -1.], [1., 1.], [-1., 1.]].iter().all(|[u, v]| {
            let x = [0, 1].map(|i| self.cu[i] + 2. * u * self.cuu[i] + v * self.cuv[i]);
            let y = [0, 1].map(|i| self.cv[i] + 2. * v * self.cvv[i] + u * self.cuv[i]);
            (x[0] - y[1]).hypot(x[1] + y[0]) < 0.01 * x[0].hypot(x[1])
        })
    }
}

/// Where a level globe shows a tile.
#[derive(Clone)]
pub(super) struct GlobeTile {
    cubic: Rc<Cubic>,
    /// Close to `to_screen`, and how far off at most.
    pub(super) quad: (TileScreenQuad, f64),
    /// How far the width of a stroke is off by its share at most, in the picture. Away from the middle of a globe strokes get
    /// narrower, and differently in each direction.
    narrowing: f64,
}

impl GlobeTile {
    /// Tile units to output pixels, over the tile and its buffer.
    #[inline]
    pub(super) fn to_screen(&self, p: [f64; 2]) -> [f64; 2] {
        self.cubic.at(p.map(|v| (v - EXTENT / 2.0) / CUBIC_HALF))
    }

    /// Whether a stroke that reaches `reach` pixels from its centre line looks the same with its width kept.
    pub(super) fn keeps_width(&self, reach: f64) -> bool {
        reach * self.narrowing <= 0.02
    }
}

impl<'a> Ctx<'a> {
    /// `None` if the tile bends too much, or for another camera than a globe's without a tilt.
    pub(super) fn globe_tile(&self, tile: &RenderTile) -> Option<GlobeTile> {
        self.globe_tiles.borrow_mut().entry(*tile).or_insert_with(|| self.fit_globe_tile(tile)).clone()
    }

    fn fit_globe_tile(&self, tile: &RenderTile) -> Option<GlobeTile> {
        const ERROR_PX: f64 = 0.005;
        let warp = self.transform.warp().filter(|w| w.is_globe() && w.tilt().is_none())?;
        if tile.canonical.z == 0 || warp.world_range(tile).is_some() {
            return None;
        }
        let grid = &Self::smooth_grid(warp, tile)?.0;
        let quad = TileScreenQuad::through(warp, grid);
        let grid: Vec<_> = grid.iter().map(|&p| warp.crs_to_screen(p)).collect();
        let cubic = Rc::new(Cubic::fit(&grid));
        if cubic.error > ERROR_PX {
            return None;
        }
        let n = SMOOTH_GRID;
        let screen = |i: usize, j: usize| grid[j * (n + 1) + i];
        let at = |i: usize| EXTENT / 2.0 + CUBIC_HALF * (i as f64 / (n / 2) as f64 - 1.0);
        let to_world = self.tile_to_world(tile);
        let per_pixel = EXTENT / (self.tile_px(tile) * (at(2) - at(0)) * self.transform.pixel_ratio);
        let size = warp.output_size().map(|v| v as f64);
        let (mut off, mut narrowing) = (0.0f64, 0.0f64);
        for j in 0..=n {
            let world_y = (to_world([0.0, at(j)])[1] / self.transform.world_size).clamp(0.0, 1.0);
            let k = per_pixel * warp.globe_pitched_correction([0.5, world_y]);
            for i in 0..=n {
                let (p, q) = (screen(i, j), quad.eval([at(i), at(j)]));
                off = off.max((p[0] - q[0]).hypot(p[1] - q[1]));
                if !(1..n).contains(&i) || !(1..n).contains(&j) {
                    continue;
                }
                // Only the part of the tile that shows matters, up to the next node.
                let next = [screen(i + 1, j), screen(i, j + 1)];
                let near = next.iter().map(|q| (p[0] - q[0]).hypot(p[1] - q[1])).fold(0.0, f64::max);
                if (0..2).all(|a| p[a] >= -near && p[a] <= size[a] + near) {
                    // What one pixel to the east and to the south becomes.
                    let side = |a: [f64; 2], b: [f64; 2]| [(b[0] - a[0]) * k, (b[1] - a[1]) * k];
                    let (e, s) = (side(screen(i - 1, j), screen(i + 1, j)), side(screen(i, j - 1), screen(i, j + 1)));
                    for v in [e[0].hypot(e[1]) - 1.0, s[0].hypot(s[1]) - 1.0, e[0] * s[0] + e[1] * s[1]] {
                        narrowing = narrowing.max(v.abs());
                    }
                }
            }
        }
        (narrowing < 0.1).then_some(GlobeTile { cubic, quad: (quad, off), narrowing })
    }

    pub(super) fn tile_smooth_entry(&self, tile: &RenderTile) -> (TileSmooth, Option<TileScreenQuad>) {
        *self.smooth_tiles.borrow_mut().entry(*tile).or_insert_with(|| {
            self.transform.warp().map_or((TileSmooth::Rough, None), |warp| Self::grid_smoothness(warp, tile))
        })
    }

    pub(crate) fn smooth_tile(&self, tile: &RenderTile) -> bool {
        self.tile_smooth_entry(tile).0 != TileSmooth::Rough
    }

    pub(super) fn flat_tile(&self, tile: &RenderTile) -> bool {
        self.tile_smooth_entry(tile).0 == TileSmooth::Flat
    }

    /// The projection of a tile if the shader can do it. Its vertices then stay as they are while the camera moves.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn bend(&self, tile: &RenderTile, lines: bool) -> Option<TileScreenQuad> {
        if self.transform.warp()?.world_range(tile).is_some() {
            return None;
        }
        self.tile_screen_quad(tile).filter(|quad| !lines || quad.is_conformal())
    }

    pub(crate) fn tile_screen_quad(&self, tile: &RenderTile) -> Option<TileScreenQuad> {
        self.tile_smooth_entry(tile).1
    }

    /// Estimate smoothness across the buffered tile. Sample chords twice as long as
    /// PROJECTED_SEGMENT and allow 1/16 relative midpoint deviation (1/4 in bent).
    /// Known projection joins and failed samples keep the per-polygon checks.
    /// Additionally classify non-globe tiles as `Flat` when all coarse grid chords
    /// across the buffered tile stay within `tol / 8` of their midpoints, and fit a
    /// screen-space quadratic when certified to within 0.005 device pixels across the grid.
    #[cfg(test)]
    pub(super) fn grid_is_smooth(warp: &'a crate::reproject::Warp, tile: &RenderTile) -> bool {
        Self::grid_smoothness(warp, tile).0 != TileSmooth::Rough
    }

    /// The projection at a grid over the tile and its buffer, if it is smooth there.
    pub(super) fn smooth_grid(warp: &'a crate::reproject::Warp, tile: &RenderTile) -> Option<SmoothGrid> {
        let project = Self::tile_projector(warp, tile);
        // The grid can miss a jump at a latitude band boundary, even for very short edges.
        let id = tile.canonical;
        let ntiles = (1u64 << id.z) as f64;
        let pad = SMOOTH_BUFFER / EXTENT;
        let y = id.y as f64;
        if warp.crosses_latitude_join((y - pad) / ntiles, (y + 1.0 + pad) / ntiles) {
            return None;
        }
        let n = SMOOTH_GRID;
        let step = (EXTENT + 2.0 * SMOOTH_BUFFER) / n as f64;
        let at = |i: usize, j: usize| [i as f64 * step - SMOOTH_BUFFER, j as f64 * step - SMOOTH_BUFFER];
        let build = || {
            let grid: Vec<[f64; 2]> = (0..(n + 1) * (n + 1)).map(|k| project(at(k % (n + 1), k / (n + 1)))).collect();
            if grid.iter().any(|p| !(p[0].is_finite() && p[1].is_finite())) {
                return None;
            }
            let straight = |(i0, j0): (usize, usize), (i1, j1): (usize, usize)| {
                let (a, b) = (grid[j0 * (n + 1) + i0], grid[j1 * (n + 1) + i1]);
                let [x0, y0] = at(i0, j0);
                let [x1, y1] = at(i1, j1);
                let m = project([(x0 + x1) / 2.0, (y0 + y1) / 2.0]);
                let d = [(a[0] + b[0]) / 2.0 - m[0], (a[1] + b[1]) / 2.0 - m[1]];
                let len2 = (b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2);
                len2 > 0.0 && 256.0 * (d[0] * d[0] + d[1] * d[1]) <= len2
            };
            let is_smooth = (0..=n)
                .all(|j| (0..n).all(|i| straight((i, j), (i + 1, j)) && straight((j, i), (j, i + 1))))
                && (0..n).all(|j| (0..n).all(|i| straight((i, j), (i + 1, j + 1))));
            if !is_smooth {
                return None;
            }
            let cubic = Rc::new(Cubic::fit(&grid));
            Some(Rc::new((grid.into_boxed_slice(), cubic)))
        };
        if warp.is_globe() { build() } else { warp.grids.get(id, build) }
    }

    pub(super) fn grid_smoothness(
        warp: &'a crate::reproject::Warp,
        tile: &RenderTile,
    ) -> (TileSmooth, Option<TileScreenQuad>) {
        let Some(entry) = Self::smooth_grid(warp, tile) else {
            return (TileSmooth::Rough, None);
        };
        let grid = &entry.0;
        let id = tile.canonical;
        let ntiles = (1u64 << id.z) as f64;
        let n = SMOOTH_GRID;
        if warp.is_globe() || id.z == 0 {
            return (TileSmooth::Smooth, None);
        }
        let tol = warp.css_pixel(tile.overscaled_z as f64) * BEND_PX;
        let flat_lim2 = (tol * 0.125).powi(2);
        let grid_mid_ok = |(i0, j0): (usize, usize), (i1, j1): (usize, usize)| {
            let a = grid[j0 * (n + 1) + i0];
            let b = grid[j1 * (n + 1) + i1];
            let m = grid[((j0 + j1) / 2) * (n + 1) + (i0 + i1) / 2];
            let dx = (a[0] + b[0]) * 0.5 - m[0];
            let dy = (a[1] + b[1]) * 0.5 - m[1];
            dx * dx + dy * dy <= flat_lim2
        };
        let mut is_flat = true;
        for span in [24usize, 12, 6, 2] {
            let mut j = 0;
            while j <= n && is_flat {
                let mut i = 0;
                while i <= n && is_flat {
                    if i + span <= n && !grid_mid_ok((i, j), (i + span, j)) {
                        is_flat = false;
                    }
                    if j + span <= n && !grid_mid_ok((i, j), (i, j + span)) {
                        is_flat = false;
                    }
                    if i + span <= n
                        && j + span <= n
                        && (!grid_mid_ok((i, j), (i + span, j + span)) || !grid_mid_ok((i + span, j), (i, j + span)))
                    {
                        is_flat = false;
                    }
                    i += span;
                }
                j += span;
            }
        }
        let shift = warp.central_x().map_or(0.0, |c| (c - (id.x as f64 + 0.5) / ntiles).round());
        let quad = if tile.wrap as f64 == shift {
            let half = n / 2;
            let mut q = TileScreenQuad::through(warp, grid);
            const ERR2_MAX: f64 = 0.005 * 0.005;
            let mut lin_ok = q.cuu[0].abs() + q.cvv[0].abs() + q.cuv[0].abs() <= 0.005
                && q.cuu[1].abs() + q.cvv[1].abs() + q.cuv[1].abs() <= 0.005;
            let ok = (0..=n).all(|j| {
                let v = j as f64 / half as f64 - 1.0;
                (0..=n).all(|i| {
                    let u = i as f64 / half as f64 - 1.0;
                    let exact = warp.crs_to_screen(grid[j * (n + 1) + i]);
                    if lin_ok {
                        let lx = q.c0[0] + u * q.cu[0] + v * q.cv[0];
                        let ly = q.c0[1] + u * q.cu[1] + v * q.cv[1];
                        let ldx = exact[0] - lx;
                        let ldy = exact[1] - ly;
                        if ldx * ldx + ldy * ldy > ERR2_MAX {
                            lin_ok = false;
                        }
                    }
                    let approx = [
                        q.c0[0] + u * (q.cu[0] + u * q.cuu[0] + v * q.cuv[0]) + v * (q.cv[0] + v * q.cvv[0]),
                        q.c0[1] + u * (q.cu[1] + u * q.cuu[1] + v * q.cuv[1]) + v * (q.cv[1] + v * q.cvv[1]),
                    ];
                    let dx = exact[0] - approx[0];
                    let dy = exact[1] - approx[1];
                    dx * dx + dy * dy <= ERR2_MAX
                })
            });
            if ok && lin_ok {
                const HALF: f64 = EXTENT * 0.5;
                const INV_SPAN: f64 = 1.0 / (EXTENT * 0.5 + SMOOTH_BUFFER);
                let ex = [q.cu[0] * INV_SPAN, q.cu[1] * INV_SPAN];
                let ey = [q.cv[0] * INV_SPAN, q.cv[1] * INV_SPAN];
                let s0 = [q.c0[0] - HALF * (ex[0] + ey[0]), q.c0[1] - HALF * (ex[1] + ey[1])];
                q.linear = Some((s0, ex, ey));
                let len2 = ex[0] * ex[0] + ex[1] * ex[1];
                let err_x = ey[0] + ex[1];
                let err_y = ey[1] - ex[0];
                if len2 > 0.0 && err_x * err_x + err_y * err_y <= (1e-3 * 1e-3) * len2 {
                    let inv_len = 1.0 / len2.sqrt();
                    q.conformal = Some((ex[1] * inv_len, ex[0] * inv_len));
                }
            }
            ok.then_some(q)
        } else {
            None
        };
        (if is_flat { TileSmooth::Flat } else { TileSmooth::Smooth }, quad)
    }

    /// `Transform::local_frame`'s rotations over a tile (see `RotationGrid`), built once per render.
    pub fn rotations(&self, tile: &RenderTile) -> Rc<RotationGrid> {
        Rc::clone(self.rotations.borrow_mut().entry(*tile).or_insert_with(|| {
            let to_world = self.tile_to_world(tile);
            let step = EXTENT / RotationGrid::N as f64;
            let n = RotationGrid::N;
            Rc::new(RotationGrid(
                (0..=n)
                    .flat_map(|j| (0..=n).map(move |i| [i as f64 * step, j as f64 * step]))
                    .map(|q| self.transform.local_frame(to_world(q)).1)
                    .collect(),
            ))
        }))
    }

    pub fn tile_px(&self, tile: &RenderTile) -> f64 {
        self.transform.world_size / (1u64 << tile.canonical.z) as f64
    }

    /// World CSS-pixel origin of a tile.
    pub fn tile_origin(&self, tile: &RenderTile) -> [f64; 2] {
        let s = self.tile_px(tile);
        [tile.canonical.x as f64 * s + tile.wrap as f64 * self.transform.world_size, tile.canonical.y as f64 * s]
    }

    /// Tile units (EXTENT) → CRS coordinates of a projected output, `None` for Mercator, and `BEND_PX`
    /// in CRS units plus the initial step in tile units. Use the copy nearest the central
    /// meridian (on the map), whatever the camera (it is for buckets, which outlive it).
    pub fn tile_to_crs(
        &self,
        tile: &RenderTile,
        granularity: Granularity,
    ) -> Option<(impl Fn([f64; 2]) -> [f64; 2] + use<'a>, f64, Split)> {
        let warp = self.transform.warp()?;
        let exact = Self::tile_projector(warp, tile);
        let cubic = self.tile_cubic(warp, tile);
        let project = move |p: [f64; 2]| match &cubic {
            Some(c) if (p[0] - EXTENT / 2.0).abs().max((p[1] - EXTENT / 2.0).abs()) <= CUBIC_HALF => {
                c.at([(p[0] - EXTENT / 2.0) / CUBIC_HALF, (p[1] - EXTENT / 2.0) / CUBIC_HALF])
            }
            _ => exact(p),
        };
        // A globe is split as MapLibre GL JS splits it, to draw the same chords.
        if warp.is_globe() {
            let cell = self.globe_cell(granularity, tile.canonical.z);
            return Some((project, f64::INFINITY, Split::Grid { cell, unit: 1.0 }));
        }
        let step = self.adaptive_step(tile);
        Some((project, warp.css_pixel(tile.overscaled_z as f64) * BEND_PX, Split::Even(step)))
    }

    /// `Granularity::cell` for the map that is drawn. A tilted flat map does not bend, and rounding the ends of short
    /// pieces would turn them, and with them the offset of a line.
    pub(super) fn globe_cell(&self, granularity: Granularity, z: u8) -> f64 {
        match self.transform.warp() {
            Some(warp) if warp.globeness() == 0. => f64::INFINITY,
            _ => granularity.cell(z),
        }
    }

    /// The bicubic that stands in for the projection over a tile and its buffer, if one is close enough.
    /// Kept for the render: a view can have more tiles than `Warp::grids` holds.
    pub(super) fn tile_cubic(&self, warp: &'a crate::reproject::Warp, tile: &RenderTile) -> Option<Rc<Cubic>> {
        if warp.is_globe() || tile.canonical.z == 0 {
            return None;
        }
        let px = warp.css_pixel(tile.overscaled_z as f64);
        let mut cubics = self.cubics.borrow_mut();
        let cubic =
            cubics.entry(tile.canonical).or_insert_with(|| Self::smooth_grid(warp, tile).map(|g| Rc::clone(&g.1)));
        cubic.as_ref().filter(|c| c.error < px * CUBIC_PX).cloned()
    }

    /// The first step (tile units) of a tile split by how its segments bend.
    pub(super) fn adaptive_step(&self, tile: &RenderTile) -> f64 {
        if tile.canonical.z > 0 && self.smooth_tile(tile) {
            projected_step(tile.canonical.z)
        } else {
            PROJECTED_SEGMENT
        }
    }

    /// The longest triangle edge (tile units) `subdivide` leaves in a globe tile's fills.
    pub(super) fn globe_fill_step(&self, tile: &RenderTile) -> f64 {
        (Granularity::Fill.cell(tile.canonical.z) * 1.5).max(self.adaptive_step(tile))
    }

    pub(super) fn shares_globe_buckets(&self, tile: &RenderTile) -> bool {
        tile.canonical.z > 0 && self.transform.warp().is_some_and(|w| w.is_globe() && w.globeness() == 1.0)
    }

    /// Whether a globe bucket with these vertex bounds (tile units) is the same for every camera
    /// that passes this test. Projection affects a bucket only where geometry meets the horizon or
    /// an edge of up to `step` bends, and neither happens within `globe_safe_radius_sq`.
    ///
    /// The bounds are within that spherical cap if their corners are. Away from the camera's
    /// meridian the distance only grows, up to half a turn. Along a meridian its cosine is a
    /// sinusoid of latitude, which is concave between two latitudes where it is positive.
    pub(super) fn globe_bucket_fits(&self, tile: &RenderTile, [left, top, right, bottom]: [f64; 4], step: f64) -> bool {
        if left > right {
            return true;
        }
        let Some((warp, center)) = self.transform.warp().and_then(|w| Some((w, w.central_x()?))) else { return false };
        let n = (1u64 << tile.canonical.z) as f64;
        let step = step / (EXTENT * n);
        let safe_r2 = warp.globe_safe_radius_sq(step);
        let (x, y) = (tile.canonical.x as f64, tile.canonical.y as f64);
        let shift = (center - (x + 0.5) / n).round();
        let xs = [left, right].map(|v| (x + v / EXTENT) / n + shift);
        let ys = [top, bottom].map(|v| (y + v / EXTENT) / n);
        step <= 0.125
            && xs.iter().all(|x| (x - center).abs() <= 0.5)
            && ys.iter().all(|y| (0.0..=1.0).contains(y))
            && xs.iter().all(|&x| {
                ys.iter().all(|&y| {
                    let p = warp.world_to_crs([x, y]);
                    p[0] * p[0] + p[1] * p[1] < safe_r2
                })
            })
    }

    pub(super) fn tile_projector(
        warp: &'a crate::reproject::Warp,
        tile: &RenderTile,
    ) -> impl Fn([f64; 2]) -> [f64; 2] + use<'a> {
        let n = (1u64 << tile.canonical.z) as f64;
        let (x, y) = (tile.canonical.x as f64, tile.canonical.y as f64);
        let shift = warp.tile_wrap(tile);
        move |p: [f64; 2]| warp.world_to_crs([(x + p[0] / EXTENT) / n + shift, (y + p[1] / EXTENT) / n])
    }

    /// Tile units (EXTENT) → world CSS pixels.
    pub fn tile_to_world(&self, tile: &RenderTile) -> impl Fn([f64; 2]) -> [f64; 2] + use<> {
        let o = self.tile_origin(tile);
        let s = self.tile_px(tile) / EXTENT;
        move |p| [o[0] + p[0] * s, o[1] + p[1] * s]
    }

    /// How large things look at a point of the world, compared with the middle of the view.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn scale_at(&self, world: [f64; 2]) -> f64 {
        let t = self.transform;
        t.warp()
            .filter(|w| w.perspective_marks())
            .map_or(1., |w| w.globe_perspective_scale(world.map(|v| v / t.world_size)))
    }

    pub fn tile_mask(&self, tile: &RenderTile, w: usize, h: usize) -> Mask {
        let f = self.tile_to_world(tile);
        let q =
            [[0.0, 0.0], [EXTENT, 0.0], [EXTENT, EXTENT], [0.0, EXTENT]].map(|p| self.transform.world_to_screen(f(p)));
        Mask::from_quad(w, h, q)
    }

    /// A tile owns its quad except where a higher-zoom child covers it. The whole
    /// ordered tile set matters: layers can share masks only for the same coverage.
    pub fn masks(&self, tiles: &[RenderTile], w: usize, h: usize) -> Rc<Vec<Mask>> {
        let mut cache = self.masks.borrow_mut();
        let by_tiles = cache.entry((w, h)).or_default();
        if let Some(cached) = by_tiles.get(tiles) {
            return Rc::clone(cached);
        }
        let warp = self.transform.warp().filter(|p| p.size == [w, h]);
        #[cfg(feature = "gpu-prototype")]
        let kept = warp.filter(|warp| warp.lacks_pixels());
        #[cfg(feature = "gpu-prototype")]
        if let Some((_, masks)) = kept.and_then(|p| p.owned.borrow().iter().find(|(of, _)| of == tiles).cloned()) {
            return masks;
        }
        let masks = Rc::new(match warp {
            // Upright markers are owned by their anchors. They never read tile
            // masks, and computing those would build another inverse pixel grid.
            #[cfg(feature = "gpu-prototype")]
            Some(world) if world.relief().is_some() => tiles.iter().map(|_| Mask::empty()).collect(),
            Some(world) => projected_masks(tiles, w, h, world, self.transform.central_x()),
            None => self.quad_masks(tiles, w, h),
        });
        by_tiles.insert(tiles.to_vec(), Rc::clone(&masks));
        #[cfg(feature = "gpu-prototype")]
        if let Some(warp) = kept {
            let mut owned = warp.owned.borrow_mut();
            // Those of a few sources.
            if owned.len() == 8 {
                owned.remove(0);
            }
            owned.push((tiles.to_vec(), Rc::clone(&masks)));
        }
        masks
    }

    fn quad_masks(&self, tiles: &[RenderTile], w: usize, h: usize) -> Vec<Mask> {
        let quads: Vec<Mask> = tiles.iter().map(|t| self.tile_mask(t, w, h)).collect();
        if tiles.array_windows().all(|[a, b]| a.canonical.z == b.canonical.z) {
            return quads;
        }
        // Subtract the original child quads even when a child has children of its own.
        let mut masks = quads.clone();
        for (t, mask) in tiles.iter().zip(&mut masks) {
            for (u, child) in tiles.iter().zip(&quads) {
                if u.canonical.z > t.canonical.z
                    && u.wrap == t.wrap
                    && u.canonical.parent_at(t.canonical.z) == t.canonical
                {
                    mask.subtract(child);
                }
            }
        }
        masks
    }

    /// The corners of a tile in output pixels, clockwise from the top left.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn tile_corners(&self, tile: &RenderTile) -> [[f64; 2]; 4] {
        let to_world = self.tile_to_world(tile);
        [[0., 0.], [EXTENT, 0.], [EXTENT, EXTENT], [0., EXTENT]].map(|p| self.transform.world_to_screen(to_world(p)))
    }

    /// Raster and DEM tiles at one zoom abut. Only fallback parents need clipping.
    pub fn raster_masks(
        &self,
        resolved: &[(RenderTile, crate::tile::TileId)],
        w: usize,
        h: usize,
    ) -> Option<Rc<Vec<Mask>>> {
        let zoom = resolved.first()?.0.canonical.z;
        if resolved.iter().all(|(tile, _)| tile.canonical.z == zoom) {
            return None;
        }
        let tiles: Vec<_> = resolved.iter().map(|&(tile, _)| tile).collect();
        Some(self.masks(&tiles, w, h))
    }

    /// Whether each tile's mask (`masks`) has a pixel in the area `inside`. A tile with none cannot
    /// change a pixel there in the layers clipped to the masks (fill, line), e.g. a tile read only
    /// for the labels of a margin.
    pub fn tiles_inside(&self, tiles: &[RenderTile], w: usize, h: usize, inside: [usize; 4]) -> Rc<Vec<bool>> {
        let mut cache = self.tiles_inside.borrow_mut();
        let by_tiles = cache.entry((w, h, inside)).or_default();
        if let Some(cached) = by_tiles.get(tiles) {
            return Rc::clone(cached);
        }
        let found = Rc::new(self.masks(tiles, w, h).iter().map(|m| m.has_pixel_inside(inside)).collect::<Vec<_>>());
        by_tiles.insert(tiles.to_vec(), Rc::clone(&found));
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_clip_inv_from_quad_is_conservative_over_smooth_buffer() {
        let q = TileScreenQuad {
            c0: [240.0, 180.0],
            cu: [310.0, 42.0],
            cv: [-38.0, 295.0],
            cuu: [4.5, -2.0],
            cvv: [-1.5, 3.2],
            cuv: [2.8, -3.5],
            linear: None,
            conformal: None,
        };
        let clip = [100, 80, 420, 360];
        let inv = TileClipInv::from_quad(q, clip, 0.5).expect("invertible quad");
        assert!(inv.smooth_only());
        let area = inv.padded(1.0).unwrap();
        let lo = -SMOOTH_BUFFER;
        let hi = EXTENT + SMOOTH_BUFFER;
        for iy in 0..=40 {
            let y = lo + (hi - lo) * (iy as f64 / 40.0);
            for ix in 0..=40 {
                let x = lo + (hi - lo) * (ix as f64 / 40.0);
                let s = q.eval([x, y]);
                let in_clip = s[0] >= clip[0] as f64 - 1.0
                    && s[0] <= clip[2] as f64 + 1.0
                    && s[1] >= clip[1] as f64 - 1.0
                    && s[1] <= clip[3] as f64 + 1.0;
                if in_clip {
                    assert!(
                        x as f32 >= area[0] && x as f32 <= area[2] && y as f32 >= area[1] && y as f32 <= area[3],
                        "point ({x}, {y}) -> {s:?} inside clip {clip:?} must be inside {area:?}",
                    );
                }
            }
        }
    }

    #[test]
    fn bent_skips_midpoint_projection_for_non_finite_endpoints() {
        let calls = std::cell::Cell::new(0usize);
        let to_screen = |p: [f64; 2]| {
            calls.set(calls.get() + 1);
            p
        };
        assert!(!bent(to_screen, [0.0, 0.0], [100.0, 0.0], [f64::NAN; 2], [f64::NAN; 2], BENT_MIN));
        assert!(!bent(to_screen, [0.0, 0.0], [100.0, 0.0], [0.0, 0.0], [f64::NAN; 2], BENT_MIN));
        assert!(!bent(to_screen, [0.0, 0.0], [100.0, 0.0], [f64::NAN; 2], [100.0, 0.0], BENT_MIN));
        assert_eq!(calls.get(), 0);
    }
}
