//! Image patterns (`*-pattern`): MapLibre's `get_pattern_pos` and pattern texture lookups.

use super::{Ctx, EXTENT, raster};
use crate::expression::Value;
use crate::image::{Filter, Level, Texture};
use crate::sprite::StyleImage;
use crate::tile::RenderTile;

/// GLSL `mod`.
fn gmod(x: f32, y: f32) -> f32 {
    x - y * (x / y).floor()
}

/// Name of the image a pattern property evaluated to.
pub fn image_name(v: &Value) -> Option<&str> {
    match v {
        Value::ResolvedImage(i) => Some(&i.name),
        Value::String(s) if !s.is_empty() => Some(s),
        _ => None,
    }
}

/// Per-tile pattern uniforms (`patternUniformValues`).
pub struct TilePattern {
    /// Pixels per tile unit at the integer tile zoom (`u_scale.x` / `u_tile_units_to_pixels`).
    pub tile_ratio: f64,
    pixel_upper: [f32; 2],
    pixel_lower: [f32; 2],
    /// In a projected output: the output's pixel grid (`Transform::pixel_grid`) and device
    /// pixels per pattern pixel. Patterns are laid out on the output's pixels there, one pattern
    /// pixel per CSS pixel (a Mercator map's scale at an integer zoom), instead of following the
    /// projected tiles. Not scaled by the view's zoom: that differs between neighboring tiles of a
    /// projected map (it follows the Mercator scale at each tile's center), and so would the pattern.
    screen: Option<(crate::reproject::PixelGrid, f64)>,
    /// See `on_ground`.
    ground: Option<Ground>,
}

/// Where a tile of a tilted flat map shows on the screen.
struct Ground {
    plane: crate::query::Plane,
    /// The tile position in the middle of the view, and the steps from there to the right and down without the tilt.
    tile: [[f64; 2]; 3],
}

impl TilePattern {
    pub fn new(ctx: &Ctx, tile: &RenderTile) -> TilePattern {
        let tile_zoom = ctx.transform.zoom.floor().max(0.0);
        let size_at_nearest = 512.0 * 2f64.powf(tile_zoom - tile.canonical.z as f64);
        let num_tiles = (1u64 << tile.overscaled_z) as f64;
        let px = size_at_nearest * (tile.canonical.x as f64 + tile.wrap as f64 * num_tiles);
        let py = size_at_nearest * tile.canonical.y as f64;
        // Split like the shader uniforms: `x >> 16` and `x & 0xFFFF` on int32.
        let split = |v: f64| {
            let i = v as i64 as i32;
            ((i >> 16) as f32, (i & 0xFFFF) as f32)
        };
        let ((ux, lx), (uy, ly)) = (split(px), split(py));
        let screen =
            ctx.transform.warp().filter(|w| !w.is_globe()).map(|w| (w.pixel_grid(), ctx.transform.pixel_ratio));
        TilePattern {
            tile_ratio: size_at_nearest / EXTENT,
            pixel_upper: [ux, uy],
            pixel_lower: [lx, ly],
            screen,
            ground: None,
        }
    }

    /// On a tilted flat map, take the position of a vertex from where it is drawn. A vertex behind the camera is drawn
    /// at another place than its own. `offset` is that of the layer in the world.
    pub(super) fn on_ground(mut self, ctx: &Ctx, tile: &RenderTile, offset: [f64; 2]) -> Self {
        let t = ctx.transform;
        self.ground =
            t.warp().and_then(|warp| Some((warp.plane()?, warp.globe_center()?))).map(|(plane, [lng, lat])| {
                let (corner, side) = (ctx.tile_to_world(tile)([0.; 2]), ctx.tile_px(tile));
                let center = [crate::tile::mercator_x(lng), crate::tile::mercator_y(lat)].map(|v| v * t.world_size);
                // Where steps of 32 pixels to the east and to the south lead without the tilt.
                let at = |x: f64, y: f64| plane.untilted(t.world_to_screen([center[0] + x, center[1] + y]));
                let (east, south) = (at(32., 0.), at(0., 32.));
                let scale = 32. * EXTENT / side / (east[0] * south[1] - east[1] * south[0]);
                let middle = [0, 1].map(|i| (center[i] - corner[i] - offset[i]) * EXTENT / side);
                let (right, down) = ([south[1] * scale, -east[1] * scale], [-south[0] * scale, east[0] * scale]);
                Ground { plane, tile: [middle, right, down] }
            });
        self
    }

    /// The integer part of the position of the tile's corner, as the shader reads it.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn corner(&self) -> [f32; 4] {
        [self.pixel_upper[0], self.pixel_upper[1], self.pixel_lower[0], self.pixel_lower[1]]
    }

    /// Whether this pattern is an affine function of screen pixels (non-globe projected output).
    #[inline]
    pub(super) fn is_screen_affine(&self) -> bool {
        self.screen.is_some()
    }

    /// Screen-space affine pattern plane `(v0, gx, gy)` where `v(x, y) = v0 + gx * x + gy * y`
    /// at output device pixel `(x, y)` (matching [`Self::pos`]).
    pub(super) fn screen_plane(&self, size: [f32; 2]) -> Option<([f64; 2], [f64; 2], [f64; 2])> {
        let ((origin, turn), k) = self.screen?;
        let (s, c) = turn.unwrap_or((0.0, 1.0));
        let [sx, sy] = [size[0] as f64, size[1] as f64];
        let v0 = [(origin[0] / k).rem_euclid(sx) / sx, (origin[1] / k).rem_euclid(sy) / sy];
        let gx = [c / (k * sx), -s / (k * sy)];
        let gy = [s / (k * sx), c / (k * sy)];
        Some((v0, gx, gy))
    }

    /// The pattern position of a vertex at tile position `pos`, drawn at output pixel `screen`.
    pub fn pos(&self, size: [f32; 2], pos: [f64; 2], screen: [f64; 2]) -> [f32; 2] {
        self.screen_pos(size, screen).unwrap_or_else(|| {
            let pos = self.ground.as_ref().map_or(pos, |Ground { plane, tile: [mid, right, down] }| {
                let [x, y] = plane.untilted(screen);
                [0, 1].map(|i| mid[i] + x * right[i] + y * down[i])
            });
            self.pattern_pos(size, pos)
        })
    }

    /// Projected patterns need only the screen pixel, so callers can skip inverse projection.
    pub(super) fn screen_pos(&self, size: [f32; 2], screen: [f64; 2]) -> Option<[f32; 2]> {
        let ((origin, turn), k) = self.screen?;
        let screen = match turn {
            Some((s, c)) => [screen[0] * c + screen[1] * s, screen[1] * c - screen[0] * s],
            None => screen,
        };
        Some(std::array::from_fn(|i| {
            let size = size[i] as f64;
            // The origin reduced to one repeat keeps the varying small (f32).
            ((screen[i] / k + (origin[i] / k).rem_euclid(size)) / size) as f32
        }))
    }

    /// `get_pattern_pos` for a vertex at tile position `pos` and pattern display size `size`.
    pub fn pattern_pos(&self, size: [f32; 2], pos: [f64; 2]) -> [f32; 2] {
        std::array::from_fn(|i| {
            let offset =
                gmod(gmod(gmod(self.pixel_upper[i], size[i]) * 256.0, size[i]) * 256.0 + self.pixel_lower[i], size[i]);
            ((self.tile_ratio as f32) * pos[i] as f32 + offset) / size[i]
        })
    }
}

pub fn display_size(img: &StyleImage) -> [f32; 2] {
    [(img.w as f64 / img.pixel_ratio) as f32, (img.h as f64 / img.pixel_ratio) as f32]
}

/// `texture(u_image, mix(tl / texsize, br / texsize, mod(v_pos, 1)))` on the padded image.
pub fn sample_fill(img: &StyleImage, v_pos: [f32; 2]) -> [f32; 4] {
    FillSampler::new(img, 1.0).sample_raw(v_pos)
}

/// Hoisted fill-pattern texture sampler: resolves the padded mip level and dimensions once per
/// draw instead of per pixel.
#[derive(Clone, Copy)]
pub(super) struct FillSampler<'a> {
    level: (&'a Level, Filter),
    w: f32,
    h: f32,
    pw: f32,
    ph: f32,
    opacity: f32,
    #[cfg(simd)]
    opaque: bool,
}

impl<'a> FillSampler<'a> {
    #[inline]
    pub(super) fn new(img: &'a StyleImage, opacity: f32) -> Self {
        let tex = img.pattern();
        let (pw, ph) = tex.size();
        let level = tex.level(Filter::Linear, Filter::Linear, 0.0);
        Self {
            level,
            w: img.w as f32,
            h: img.h as f32,
            pw: pw as f32,
            ph: ph as f32,
            opacity,
            #[cfg(simd)]
            opaque: tex.is_opaque(),
        }
    }

    #[inline(always)]
    pub(super) fn sample_raw(&self, v_pos: [f32; 2]) -> [f32; 4] {
        let u = (1.0 + gmod(v_pos[0], 1.0) * self.w) / self.pw;
        let v = (1.0 + gmod(v_pos[1], 1.0) * self.h) / self.ph;
        Texture::sample_level(self.level.0, self.level.1, u, v)
    }

    #[inline(always)]
    pub(super) fn shade(&self, v_pos: [f32; 2]) -> [f32; 4] {
        let c = self.sample_raw(v_pos);
        if self.opacity == 1.0 { c } else { c.map(|k| k * self.opacity) }
    }

    /// Shade a scanline run `xs` on row `y` with an affine pattern coordinate plane
    /// `v(x, y) = row_v + gx * (x + 0.5 - p0x)`, repeating `count` times for overlapping polygons.
    #[expect(clippy::too_many_arguments)]
    pub(super) fn draw_run(
        &self,
        target: &mut raster::Target,
        mask: Option<&raster::Mask>,
        y: usize,
        xs: std::ops::Range<usize>,
        row_v: [f64; 2],
        gx: [f64; 2],
        p0x: f64,
        count: usize,
        #[cfg(simd)] simd: &SimdFillSampler<'a>,
        #[cfg(simd)] k: &super::x4::K,
    ) {
        let (xs, mask) = match mask.and_then(|m| m.clip_run(y, xs.start, xs.end)) {
            Some(run) => (run, None),
            None => (xs, mask),
        };
        if xs.is_empty() || count == 0 {
            return;
        }
        let row_base = y * target.w;
        #[cfg(simd)]
        {
            use crate::render::v128::*;
            let row0_u = f64x2_splat(row_v[0]);
            let gx0 = f64x2_splat(gx[0]);
            let p0x_v = f64x2_splat(p0x);
            let dx_lo_off = f64x2(0.5, hoist(1.5));
            let dx_hi_off = f64x2(2.5, hoist(3.5));
            let layer_v = u32x4_splat(target.layer as u32);
            let bias = f32x4_splat(hoist(0.5_f32.next_down()));
            let mask255 = u32x4_splat(hoist(255));
            let mut x = xs.start;
            let x1 = xs.end;
            if gx[1] == 0.0 && simd.pw >= 2 && simd.ph >= 2 && simd.px.len() >= simd.pw * simd.ph {
                // North-up scanline: vertical pattern coordinate is constant across the whole row.
                let v_s = row_v[1] as f32;
                let frac_v = v_s - v_s.floor();
                let ty = 0.5 + frac_v * self.h;
                let ty0 = ty.floor();
                let fy_s = ty - ty0;
                let yi = (ty0 as i32).clamp(0, simd.ph as i32 - 2) as usize;
                // Skip the entire scanline when both sampled pattern rows are completely empty.
                if simd.ph <= 64 && ((simd.row_nonzero >> yi) & 3) == 0 {
                    return;
                }
                let fy = f32x4_splat(fy_s);
                let gy = f32x4_sub(k.one, fy);
                let px_row0 = &simd.px[yi * simd.pw..(yi + 1) * simd.pw];
                let px_row1 = &simd.px[(yi + 1) * simd.pw..(yi + 2) * simd.pw];
                let left = f64x2_splat(x as f64);
                let mut u_lo = f64x2_add(row0_u, f64x2_mul(gx0, f64x2_sub(f64x2_add(left, dx_lo_off), p0x_v)));
                let mut u_hi = f64x2_add(row0_u, f64x2_mul(gx0, f64x2_sub(f64x2_add(left, dx_hi_off), p0x_v)));
                let u_step4 = f64x2_splat(gx[0] * 4.0);
                let simd_end = x1.min(target.px.len().saturating_sub(row_base));
                // When a north-up run repeats an exact power-of-two period of `4..=64` screen
                // pixels with exact `f32` representation across the scanline, shade one period
                // once and stamp/blend it across the full 4px blocks.
                let periodic = if mask.is_none() && (simd.opaque_full || simd.unit_range) && gx[0] > 0.0 {
                    let p = (1.0 / gx[0]).round() as usize;
                    let period =
                        if p > 0 && p <= 64 && p.is_power_of_two() && gx[0] * p as f64 == 1.0 { p.max(4) } else { 0 };
                    if period != 0 && simd_end.saturating_sub(x) >= period + 4 {
                        let u_start = row_v[0] + gx[0] * (x as f64 + 0.5 - p0x);
                        let u_end = row_v[0] + gx[0] * (simd_end as f64 - 0.5 - p0x);
                        if (u_start * 1024.0).fract() == 0.0 && u_start.abs().max(u_end.abs()) < 8192.0 {
                            period
                        } else {
                            0
                        }
                    } else {
                        0
                    }
                } else {
                    0
                };
                if periodic != 0 {
                    if let Some(next_x) = simd.draw_periodic_run(
                        target, row_base, x, simd_end, periodic, u_lo, u_hi, u_step4, px_row0, px_row1, fy, gy, count,
                        layer_v, bias, mask255, k,
                    ) {
                        x = next_x;
                    } else {
                        return;
                    }
                } else {
                    while x < x1 && row_base + x + 4 <= target.px.len() {
                        let i = row_base + x;
                        let n = (x1 - x).min(4) as u32;
                        let mut keep = if n == 4 { simd.all_ones } else { u32x4_lt(k.lanes, u32x4_splat(n)) };
                        if target.cull {
                            let occ = super::x4::occlusion4(target, i);
                            keep = v128_and(keep, u32x4_le(occ, layer_v));
                        }
                        if let Some(m) = mask {
                            let lane = |j: usize| if j < n as usize && m.get(x + j, y) { u32::MAX } else { 0 };
                            keep = v128_and(keep, u32x4(lane(0), lane(1), lane(2), lane(3)));
                        }
                        if v128_any_true(keep) {
                            let u = u32x4_shuffle::<0, 1, 4, 5>(
                                f32x4_demote_f64x2_zero(u_lo),
                                f32x4_demote_f64x2_zero(u_hi),
                            );
                            if let Some(c) = simd.sample_const_row4(u, px_row0, px_row1, fy, gy, k) {
                                if simd.opaque_full && u32x4_all_true(keep) {
                                    super::x4::store_opaque_unit4(target, i, c, k.f255, bias, mask255);
                                } else if simd.unit_range {
                                    for _ in 0..count {
                                        super::x4::blend_unit4(target, i, c, keep, k.one, k.f255, bias, mask255);
                                    }
                                } else {
                                    for _ in 0..count {
                                        super::x4::blend(target, i, c, keep);
                                    }
                                }
                            }
                        }
                        u_lo = f64x2_add(u_lo, u_step4);
                        u_hi = f64x2_add(u_hi, u_step4);
                        x += 4;
                    }
                }
            } else {
                let row1_v = f64x2_splat(row_v[1]);
                let gx1 = f64x2_splat(gx[1]);
                let left = f64x2_splat(x as f64);
                let dx_lo = f64x2_sub(f64x2_add(left, dx_lo_off), p0x_v);
                let dx_hi = f64x2_sub(f64x2_add(left, dx_hi_off), p0x_v);
                let mut u_lo = f64x2_add(row0_u, f64x2_mul(gx0, dx_lo));
                let mut u_hi = f64x2_add(row0_u, f64x2_mul(gx0, dx_hi));
                let mut v_lo = f64x2_add(row1_v, f64x2_mul(gx1, dx_lo));
                let mut v_hi = f64x2_add(row1_v, f64x2_mul(gx1, dx_hi));
                let u_step4 = f64x2_splat(gx[0] * 4.0);
                let v_step4 = f64x2_splat(gx[1] * 4.0);
                while x < x1 && row_base + x + 4 <= target.px.len() {
                    let i = row_base + x;
                    let n = (x1 - x).min(4) as u32;
                    let mut keep = if n == 4 { simd.all_ones } else { u32x4_lt(k.lanes, u32x4_splat(n)) };
                    if target.cull {
                        let occ = super::x4::occlusion4(target, i);
                        keep = v128_and(keep, u32x4_le(occ, layer_v));
                    }
                    if let Some(m) = mask {
                        let lane = |j: usize| if j < n as usize && m.get(x + j, y) { u32::MAX } else { 0 };
                        keep = v128_and(keep, u32x4(lane(0), lane(1), lane(2), lane(3)));
                    }
                    if v128_any_true(keep) {
                        let vary = [
                            u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(u_lo), f32x4_demote_f64x2_zero(u_hi)),
                            u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(v_lo), f32x4_demote_f64x2_zero(v_hi)),
                        ];
                        let s = simd.shade4(&vary, k);
                        let draw = v128_and(s.draw, keep);
                        if v128_any_true(draw) {
                            if simd.opaque_full && u32x4_all_true(draw) {
                                super::x4::store_opaque_unit4(target, i, s.c, k.f255, bias, mask255);
                            } else if simd.unit_range {
                                for _ in 0..count {
                                    super::x4::blend_unit4(target, i, s.c, draw, k.one, k.f255, bias, mask255);
                                }
                            } else {
                                for _ in 0..count {
                                    super::x4::blend(target, i, s.c, draw);
                                }
                            }
                        }
                    }
                    u_lo = f64x2_add(u_lo, u_step4);
                    u_hi = f64x2_add(u_hi, u_step4);
                    v_lo = f64x2_add(v_lo, v_step4);
                    v_hi = f64x2_add(v_hi, v_step4);
                    x += 4;
                }
            }
            for x in x..x1 {
                if mask.is_some_and(|m| !m.get(x, y)) || !target.visible(row_base + x) {
                    continue;
                }
                let dx = x as f64 + 0.5 - p0x;
                let c = self.shade([(row_v[0] + gx[0] * dx) as f32, (row_v[1] + gx[1] * dx) as f32]);
                for _ in 0..count {
                    target.blend(row_base + x, c);
                }
            }
        }
        #[cfg(not(simd))]
        {
            for x in xs {
                let i = row_base + x;
                if !target.visible(i) || mask.is_some_and(|m| !m.get(x, y)) {
                    continue;
                }
                let dx = x as f64 + 0.5 - p0x;
                let c = self.shade([(row_v[0] + gx[0] * dx) as f32, (row_v[1] + gx[1] * dx) as f32]);
                for _ in 0..count {
                    target.blend(i, c);
                }
            }
        }
    }
}

/// WASM SIMD four-lane fill-pattern sampler matching `FillSampler::shade`.
///
/// Padded pattern textures have `pw = img.w + 2 >= 3` and `ph = img.h + 2 >= 3`, with wrapped
/// 1px borders. Computing texel coordinates `tx = 1 + frac(u) * w` directly avoids `/ pw * pw`
/// divisions and lets every bilinear 2x2 footprint stay strictly inside `0..pw-1` x `0..ph-1`.
#[cfg(simd)]
#[derive(Clone, Copy)]
pub(super) struct SimdFillSampler<'a> {
    px: &'a [[u8; 4]],
    pw: usize,
    ph: usize,
    w: crate::render::v128::v128,
    h: crate::render::v128::v128,
    half: crate::render::v128::v128,
    wmax_m1: crate::render::v128::v128,
    hmax_m1: crate::render::v128::v128,
    wi: crate::render::v128::v128,
    scale: crate::render::v128::v128,
    opacity: crate::render::v128::v128,
    full_opacity: bool,
    opaque_full: bool,
    unit_range: bool,
    row_nonzero: u64,
    all_ones: crate::render::v128::v128,
}

#[cfg(simd)]
impl<'a> SimdFillSampler<'a> {
    #[inline]
    pub(super) fn new(sampler: &FillSampler<'a>) -> Self {
        use crate::render::v128::*;
        let f = |x: f32| f32x4_splat(hoist(x));
        let l = sampler.level.0;
        let pw = l.w;
        let ph = l.h;
        let full_opacity = sampler.opacity == 1.0;
        let opaque_full = sampler.opaque && full_opacity;
        let row_nonzero = if opaque_full || ph > 64 || l.px.len() < pw * ph {
            u64::MAX
        } else {
            let mut bits = 0u64;
            for r in 0..ph {
                if l.px[r * pw..(r + 1) * pw].iter().any(|p| u32::from_ne_bytes(*p) != 0) {
                    bits |= 1u64 << r;
                }
            }
            bits
        };
        let scale = if full_opacity { 1.0 / 255.0 } else { (1.0 / 255.0) * sampler.opacity };
        Self {
            px: &l.px,
            pw,
            ph,
            w: f(sampler.w),
            h: f(sampler.h),
            half: f(0.5),
            wmax_m1: i32x4_splat(hoist((pw as i32 - 2).max(0))),
            hmax_m1: i32x4_splat(hoist((ph as i32 - 2).max(0))),
            wi: i32x4_splat(hoist(pw as i32)),
            scale: f(scale),
            opacity: f(sampler.opacity),
            full_opacity,
            opaque_full,
            unit_range: (0.0..=1.0).contains(&sampler.opacity),
            row_nonzero,
            all_ones: u32x4_splat(hoist(u32::MAX)),
        }
    }

    #[inline(always)]
    fn blend_rows(
        &self,
        [g00, g10, g01, g11]: [crate::render::v128::v128; 4],
        fx: crate::render::v128::v128,
        fy: crate::render::v128::v128,
        gy: crate::render::v128::v128,
        k: &super::x4::K,
    ) -> [crate::render::v128::v128; 4] {
        use crate::render::v128::*;
        let gx = f32x4_sub(k.one, fx);
        if self.opaque_full {
            let (t00, t10, t01, t11) = (
                k.channels_raw::<3>(g00),
                k.channels_raw::<3>(g10),
                k.channels_raw::<3>(g01),
                k.channels_raw::<3>(g11),
            );
            let ch = |c: usize| {
                let top = f32x4_add(f32x4_mul(t00[c], gx), f32x4_mul(t10[c], fx));
                let bot = f32x4_add(f32x4_mul(t01[c], gx), f32x4_mul(t11[c], fx));
                f32x4_mul(f32x4_add(f32x4_mul(top, gy), f32x4_mul(bot, fy)), self.scale)
            };
            return [ch(0), ch(1), ch(2), k.one];
        }
        let (t00, t10, t01, t11) =
            (k.channels_raw::<4>(g00), k.channels_raw::<4>(g10), k.channels_raw::<4>(g01), k.channels_raw::<4>(g11));
        std::array::from_fn(|c| {
            let top = f32x4_add(f32x4_mul(t00[c], gx), f32x4_mul(t10[c], fx));
            let bot = f32x4_add(f32x4_mul(t01[c], gx), f32x4_mul(t11[c], fx));
            f32x4_mul(f32x4_add(f32x4_mul(top, gy), f32x4_mul(bot, fy)), self.scale)
        })
    }

    /// Sample four pixels along a north-up scanline where `v` (and therefore `row0`, `row1`, `fy`)
    /// is constant across the whole row. Returns `None` when every sampled texel is transparent.
    #[inline(always)]
    fn sample_const_row4(
        &self,
        u: crate::render::v128::v128,
        row0: &[[u8; 4]],
        row1: &[[u8; 4]],
        fy: crate::render::v128::v128,
        gy: crate::render::v128::v128,
        k: &super::x4::K,
    ) -> Option<[crate::render::v128::v128; 4]> {
        use crate::render::v128::*;
        let frac_u = f32x4_sub(u, f32x4_floor(u));
        let x = f32x4_add(self.half, f32x4_mul(frac_u, self.w));
        let x0 = f32x4_floor(x);
        let fx = f32x4_sub(x, x0);
        let xi = i32x4_max(i32x4_min(i32x4_trunc_sat_f32x4(x0), self.wmax_m1), k.zero);
        let p0 = row0.as_ptr() as *const u8;
        let p1 = row1.as_ptr() as *const u8;
        // SAFETY: `row0` and `row1` each have length `pw >= 2`, and `0 <= xi <= pw - 2`.
        let pair64 = |ptr: *const u8, idx: u32| unsafe { (ptr.add(idx as usize * 4) as *const u64).read_unaligned() };
        let (i0, i1, i2, i3) = (
            u32x4_extract_lane::<0>(xi),
            u32x4_extract_lane::<1>(xi),
            u32x4_extract_lane::<2>(xi),
            u32x4_extract_lane::<3>(xi),
        );
        let ab01 = u64x2(pair64(p0, i0), pair64(p0, i1));
        let ab23 = u64x2(pair64(p0, i2), pair64(p0, i3));
        let cd01 = u64x2(pair64(p1, i0), pair64(p1, i1));
        let cd23 = u64x2(pair64(p1, i2), pair64(p1, i3));
        if !self.opaque_full && !v128_any_true(v128_or(v128_or(ab01, ab23), v128_or(cd01, cd23))) {
            return None;
        }
        let g = [
            u32x4_shuffle::<0, 2, 4, 6>(ab01, ab23),
            u32x4_shuffle::<1, 3, 5, 7>(ab01, ab23),
            u32x4_shuffle::<0, 2, 4, 6>(cd01, cd23),
            u32x4_shuffle::<1, 3, 5, 7>(cd01, cd23),
        ];
        Some(self.blend_rows(g, fx, fy, gy, k))
    }

    /// Shade one exact power-of-two period of a north-up scanline and stamp/blend it across all
    /// full 4px blocks in `x..simd_end`. Returns `None` if every pixel in the period is empty.
    #[inline(never)]
    #[expect(clippy::too_many_arguments)]
    fn draw_periodic_run(
        &self,
        target: &mut raster::Target,
        row_base: usize,
        mut x: usize,
        simd_end: usize,
        period: usize,
        mut u_lo: crate::render::v128::v128,
        mut u_hi: crate::render::v128::v128,
        u_step4: crate::render::v128::v128,
        px_row0: &[[u8; 4]],
        px_row1: &[[u8; 4]],
        fy: crate::render::v128::v128,
        gy: crate::render::v128::v128,
        count: usize,
        layer_v: crate::render::v128::v128,
        bias: crate::render::v128::v128,
        mask255: crate::render::v128::v128,
        k: &super::x4::K,
    ) -> Option<usize> {
        use crate::render::v128::*;
        let chunks = period >> 2;
        let phase_mask = chunks - 1;
        if self.opaque_full {
            let mut packed = [k.zero; 16];
            let alpha_ff = u32x4_splat(hoist(0xff00_0000));
            let to_u8 = |val: v128| i32x4_min(i32x4_trunc_sat_f32x4(f32x4_add(f32x4_mul(val, k.f255), bias)), mask255);
            for slot in &mut packed[..chunks] {
                let u = u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(u_lo), f32x4_demote_f64x2_zero(u_hi));
                if let Some(c) = self.sample_const_row4(u, px_row0, px_row1, fy, gy, k) {
                    *slot = v128_or(
                        v128_or(to_u8(c[0]), u32x4_shl(to_u8(c[1]), 8)),
                        v128_or(u32x4_shl(to_u8(c[2]), 16), alpha_ff),
                    );
                }
                u_lo = f64x2_add(u_lo, u_step4);
                u_hi = f64x2_add(u_hi, u_step4);
            }
            let mut phase = 0usize;
            if !target.cull {
                while x + 4 <= simd_end {
                    let dst = target.px[row_base + x..row_base + x + 4].as_mut_ptr() as *mut v128;
                    unsafe { v128_store(dst, packed[phase]) };
                    phase = (phase + 1) & phase_mask;
                    x += 4;
                }
            } else {
                while x + 4 <= simd_end {
                    let i = row_base + x;
                    let draw = u32x4_le(super::x4::occlusion4(target, i), layer_v);
                    if v128_any_true(draw) {
                        let dst = target.px[i..i + 4].as_mut_ptr() as *mut v128;
                        let orig = unsafe { v128_load(dst as *const v128) };
                        unsafe { v128_store(dst, v128_bitselect(packed[phase], orig, draw)) };
                    }
                    phase = (phase + 1) & phase_mask;
                    x += 4;
                }
            }
            return Some(x);
        }
        let mut stamp = [([k.zero; 4], k.zero); 16];
        let mut active = 0u32;
        for (j, slot) in stamp[..chunks].iter_mut().enumerate() {
            let u = u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(u_lo), f32x4_demote_f64x2_zero(u_hi));
            if let Some(c) = self.sample_const_row4(u, px_row0, px_row1, fy, gy, k) {
                *slot = (
                    [
                        f32x4_mul(c[0], k.f255),
                        f32x4_mul(c[1], k.f255),
                        f32x4_mul(c[2], k.f255),
                        f32x4_mul(c[3], k.f255),
                    ],
                    f32x4_sub(k.one, c[3]),
                );
                active |= 1u32 << j;
            }
            u_lo = f64x2_add(u_lo, u_step4);
            u_hi = f64x2_add(u_hi, u_step4);
        }
        if active == 0 {
            return None;
        }
        let mut phase = 0usize;
        let blend_premul = |orig: v128, s255: [v128; 4], inv: v128| {
            let ch = |src255: v128, dst_bits: v128| {
                let dst_f = f32x4_convert_u32x4(dst_bits);
                i32x4_min(i32x4_trunc_sat_f32x4(f32x4_add(f32x4_add(src255, f32x4_mul(dst_f, inv)), bias)), mask255)
            };
            let b0 = ch(s255[0], v128_and(orig, mask255));
            let b1 = ch(s255[1], v128_and(u32x4_shr(orig, 8), mask255));
            let b2 = ch(s255[2], v128_and(u32x4_shr(orig, 16), mask255));
            let b3 = ch(s255[3], u32x4_shr(orig, 24));
            v128_or(v128_or(b0, u32x4_shl(b1, 8)), v128_or(u32x4_shl(b2, 16), u32x4_shl(b3, 24)))
        };
        if !target.cull {
            while x + 4 <= simd_end {
                if (active >> phase) & 1 != 0 {
                    let (s255, inv) = stamp[phase];
                    let dst = target.px[row_base + x..row_base + x + 4].as_mut_ptr() as *mut v128;
                    for _ in 0..count {
                        let orig = unsafe { v128_load(dst as *const v128) };
                        unsafe { v128_store(dst, blend_premul(orig, s255, inv)) };
                    }
                }
                phase = (phase + 1) & phase_mask;
                x += 4;
            }
        } else {
            while x + 4 <= simd_end {
                if (active >> phase) & 1 != 0 {
                    let i = row_base + x;
                    let draw = u32x4_le(super::x4::occlusion4(target, i), layer_v);
                    if v128_any_true(draw) {
                        let (s255, inv) = stamp[phase];
                        let dst = target.px[i..i + 4].as_mut_ptr() as *mut v128;
                        for _ in 0..count {
                            let orig = unsafe { v128_load(dst as *const v128) };
                            let out = blend_premul(orig, s255, inv);
                            unsafe { v128_store(dst, v128_bitselect(out, orig, draw)) };
                        }
                    }
                }
                phase = (phase + 1) & phase_mask;
                x += 4;
            }
        }
        Some(x)
    }

    #[inline]
    pub(super) fn shade4(&self, v: &[crate::render::v128::v128; 2], k: &super::x4::K) -> super::x4::Shaded {
        use crate::render::v128::*;
        if self.pw < 2 || self.ph < 2 || self.px.len() < self.pw * self.ph {
            let frac_u = f32x4_sub(v[0], f32x4_floor(v[0]));
            let frac_v = f32x4_sub(v[1], f32x4_floor(v[1]));
            let u = f32x4_div(f32x4_add(k.one, f32x4_mul(frac_u, self.w)), f32x4_splat(self.pw as f32));
            let vv = f32x4_div(f32x4_add(k.one, f32x4_mul(frac_v, self.h)), f32x4_splat(self.ph as f32));
            let c = super::x4::sample_pixels((self.px, self.pw, self.ph, Filter::Linear), u, vv, k);
            let c = if self.full_opacity { c } else { c.map(|x| f32x4_mul(x, self.opacity)) };
            return super::x4::Shaded { draw: self.all_ones, c, uniform: None };
        }
        let frac_u = f32x4_sub(v[0], f32x4_floor(v[0]));
        let frac_v = f32x4_sub(v[1], f32x4_floor(v[1]));
        // `tx - 0.5 = (1.0 + frac_u * w) - 0.5 = 0.5 + frac_u * w`.
        let x = f32x4_add(self.half, f32x4_mul(frac_u, self.w));
        let y = f32x4_add(self.half, f32x4_mul(frac_v, self.h));
        let (x0, y0) = (f32x4_floor(x), f32x4_floor(y));
        let (fx, fy) = (f32x4_sub(x, x0), f32x4_sub(y, y0));
        let xi = i32x4_max(i32x4_min(i32x4_trunc_sat_f32x4(x0), self.wmax_m1), k.zero);
        let yi = i32x4_max(i32x4_min(i32x4_trunc_sat_f32x4(y0), self.hmax_m1), k.zero);
        let top = i32x4_add(i32x4_mul(yi, self.wi), xi);
        let ptr = self.px.as_ptr() as *const u8;
        // SAFETY: `self.pw >= 2`, `self.ph >= 2`, `self.px.len() >= pw * ph`,
        // and `0 <= xi <= pw - 2`, `0 <= yi <= ph - 2` in every lane.
        let ptr_bot = unsafe { ptr.add(self.pw * 4) };
        let pair64 = |base: *const u8, idx: u32| unsafe { (base.add(idx as usize * 4) as *const u64).read_unaligned() };
        let (i0, i1, i2, i3) = (
            u32x4_extract_lane::<0>(top),
            u32x4_extract_lane::<1>(top),
            u32x4_extract_lane::<2>(top),
            u32x4_extract_lane::<3>(top),
        );
        let ab01 = u64x2(pair64(ptr, i0), pair64(ptr, i1));
        let ab23 = u64x2(pair64(ptr, i2), pair64(ptr, i3));
        let cd01 = u64x2(pair64(ptr_bot, i0), pair64(ptr_bot, i1));
        let cd23 = u64x2(pair64(ptr_bot, i2), pair64(ptr_bot, i3));
        if !self.opaque_full && !v128_any_true(v128_or(v128_or(ab01, ab23), v128_or(cd01, cd23))) {
            return super::x4::Shaded { draw: k.zero, c: [k.zero; 4], uniform: None };
        }
        let g = [
            u32x4_shuffle::<0, 2, 4, 6>(ab01, ab23),
            u32x4_shuffle::<1, 3, 5, 7>(ab01, ab23),
            u32x4_shuffle::<0, 2, 4, 6>(cd01, cd23),
            u32x4_shuffle::<1, 3, 5, 7>(cd01, cd23),
        ];
        let c = self.blend_rows(g, fx, fy, f32x4_sub(k.one, fy), k);
        super::x4::Shaded { draw: self.all_ones, c, uniform: None }
    }
}

/// The line pattern lookup spans the padding: normalized `(x, y)` over the padded image.
pub fn sample_line(img: &StyleImage, x: f32, y: f32) -> [f32; 4] {
    img.pattern().sample(x, y, Filter::Linear, Filter::Linear, 0.0)
}

/// Match the low-zoom GL JS background mesh. Keep just two vertex rows.
/// Clip at the horizon before division and interpolate (u/w, v/w, 1/w).
pub(super) fn globe_background(
    target: &mut super::raster::Target,
    world: &crate::reproject::Warp,
    img: &StyleImage,
    world_px: f64,
    opacity: f32,
) -> bool {
    let Some(grid) = world.pattern_grid() else { return false };
    use crate::projection::PatternVertex as Vertex;
    let size = display_size(img);
    let sampler = FillSampler::new(img, opacity);
    #[cfg(simd)]
    let simd = SimdFillSampler::new(&sampler);
    #[cfg(simd)]
    let inv_size = {
        use super::v128::*;
        [f32x4_splat(hoist(1.0 / size[0])), f32x4_splat(hoist(1.0 / size[1]))]
    };
    let n = grid.cells();
    let mut upper = Vec::with_capacity(n + 1);
    let mut lower = Vec::with_capacity(n + 1);
    grid.row(0, &mut upper);
    let mut draw = |corners: [Vertex; 3]| {
        if corners.iter().all(|p| p.d < 0.) {
            return;
        }
        let mut ring = [corners[0]; 4];
        let mut len = 0;
        for k in 0..3 {
            let (a, b) = (corners[k], corners[(k + 1) % 3]);
            if a.d >= 0. {
                ring[len] = a;
                len += 1;
            }
            if (a.d < 0.) != (b.d < 0.) {
                // Always intersect from the visible end so neighbours agree exactly.
                let (a, b) = if a.d >= 0. { (a, b) } else { (b, a) };
                let t = a.d / (a.d - b.d);
                ring[len] = Vertex {
                    clip: [0, 1, 2].map(|j| a.clip[j] + t * (b.clip[j] - a.clip[j])),
                    uv: [0, 1].map(|j| a.uv[j] + t * (b.uv[j] - a.uv[j])),
                    d: 0.,
                };
                len += 1;
            }
        }
        for k in 2..len {
            let tri = [ring[0], ring[k - 1], ring[k]];
            let p = tri.map(|v| world.globe_clip_to_screen(v.clip));
            let [a, b, c] = p;
            if (b[0] - a[0]) * (c[1] - a[1]) <= (b[1] - a[1]) * (c[0] - a[0]) {
                continue;
            }
            let v = tri.map(|v| {
                let w = v.clip[2];
                [(v.uv[0] * world_px / w) as f32, (v.uv[1] * world_px / w) as f32, (1. / w) as f32]
            });
            let mut shade = |v: &[f32; 3]| {
                let pos = [v[0] / v[2] / size[0], v[1] / v[2] / size[1]];
                Some(sampler.shade(pos))
            };
            cfg_select! {
                simd => {
                    use super::v128::*;
                    let mut shade4 = |v: &[v128; 3], k: &super::x4::K| {
                        let inv_w = f32x4_div(k.one, v[2]);
                        let pos = [
                            f32x4_mul(f32x4_mul(v[0], inv_w), inv_size[0]),
                            f32x4_mul(f32x4_mul(v[1], inv_w), inv_size[1]),
                        ];
                        simd.shade4(&pos, k)
                    };
                    super::x4::triangle(target, None, p, v, &mut shade, &mut shade4);
                }
                _ => {
                    raster::triangle(target, None, p, v, &mut shade);
                }
            }
        }
    };
    for j in 1..=n {
        grid.row(j, &mut lower);
        for i in 0..n {
            draw([upper[i], upper[i + 1], lower[i]]);
            draw([lower[i], upper[i + 1], lower[i + 1]]);
        }
        std::mem::swap(&mut upper, &mut lower);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::raster::Target;

    #[test]
    fn fill_sampler_draw_run_matches_scalar_triangles() {
        let opaque = crate::sprite::StyleImage::solid_for_test(4, 4, 1.0);
        let mut sparse_px = vec![0u8; 8 * 8 * 4];
        // Leave rows 0, 1, 6, 7 completely empty and populate only a subset of columns on rows 2..5
        // to exercise empty-row skipping, periodic chunk masking, and transparent 4px fast skips.
        for y in 2..6 {
            for x in [1usize, 2, 6] {
                let off = (y * 8 + x) * 4;
                sparse_px[off..off + 4].copy_from_slice(&[(x * 30) as u8, (y * 40) as u8, 200, 140]);
            }
        }
        let sparse = crate::sprite::StyleImage::rgba_for_test(8, 8, sparse_px, 1.0);

        let cases: [(&StyleImage, f32, [f64; 2], [f64; 2], [f64; 2], usize, bool); 7] = [
            (&opaque, 1.0, [0.25, 0.0], [0.0, 0.25], [0.125, 0.25], 1, false),
            (&opaque, 1.0, [0.25, 0.0], [0.0, 0.25], [0.125, 0.25], 1, true),
            (&opaque, 0.6, [0.19, 0.0], [0.0, 0.19], [0.1, 0.2], 2, false),
            (&sparse, 1.0, [0.125, 0.0], [0.0, 0.125], [0.0, 0.0], 1, false),
            (&sparse, 0.75, [0.125, 0.0], [0.0, 0.125], [0.0, 0.0625], 2, true),
            (&sparse, 0.6, [0.17, 0.09], [-0.09, 0.17], [0.1, 0.2], 2, true),
            (&opaque, 0.6, [0.17, 0.09], [-0.09, 0.17], [0.1, 0.2], 2, true),
        ];

        for (img, opacity, gx, gy, v0, count, cull) in cases {
            let (w, h) = (32, 16);
            let mut actual = Target::cleared(w, h, [20, 40, 60, 200]);
            let mut expected = Target::cleared(w, h, [20, 40, 60, 200]);
            if cull {
                for t in [&mut actual, &mut expected] {
                    t.cull = true;
                    t.layer = 1;
                    t.occ = vec![0; w * h].into();
                    t.occ[3 * w + 5] = 2;
                    t.occ[5 * w + 12] = 2;
                    t.occ[7 * w + 9] = 2;
                    for x in 16..20 {
                        t.occ[4 * w + x] = 2;
                    }
                }
            }
            let p0 = [2.0, 1.0];
            let sampler = FillSampler::new(img, opacity);
            #[cfg(simd)]
            let (simd, k) = (SimdFillSampler::new(&sampler), crate::render::x4::K::new());
            for y in 2..14 {
                let dy = y as f64 + 0.5 - p0[1];
                let row_v = [v0[0] + gy[0] * dy, v0[1] + gy[1] * dy];
                sampler.draw_run(
                    &mut actual,
                    None,
                    y,
                    3..29,
                    row_v,
                    gx,
                    p0[0],
                    count,
                    #[cfg(simd)]
                    &simd,
                    #[cfg(simd)]
                    &k,
                );
                for x in 3..29 {
                    let i = y * w + x;
                    if !expected.visible(i) {
                        continue;
                    }
                    let dx = x as f64 + 0.5 - p0[0];
                    let c = sample_fill(img, [(row_v[0] + gx[0] * dx) as f32, (row_v[1] + gx[1] * dx) as f32])
                        .map(|v| v * opacity);
                    for _ in 0..count {
                        expected.blend(i, c);
                    }
                }
            }
            assert_eq!(actual.px, expected.px);
        }
    }
}
