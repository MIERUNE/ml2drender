//! Four-lane elevation interpolation and color ramp lookup.
use super::*;
use crate::render::v128::*;
use crate::render::x4;

fn f(x: f32) -> v128 {
    f32x4_splat(hoist(x))
}

pub struct RampInterval {
    pub valid: bool,
    pub el_l: v128,
    pub el_r: v128,
    pub span: v128,
    pub index: v128,
    pub base: [v128; 4],
    pub end: [v128; 4],
}

pub struct ColorRampSimd {
    pub opacity: v128,
    pub lo_strict: bool,
    pub hi_strict: bool,
    pub lo0: v128,
    pub hi_last: v128,
    pub first_color: [v128; 4],
    pub first_uniform: Option<[u8; 4]>,
    pub last_color: [v128; 4],
    pub last_uniform: Option<[u8; 4]>,
    pub all_opaque: bool,
    pub intervals: Vec<RampInterval>,
}

impl ColorRampSimd {
    pub fn new(stops: &[f32], colors: &[[u8; 4]], opacity: f32) -> Self {
        let n = stops.len();
        let color_vec = |c: [u8; 4]| c.map(|b| f(b as f32 / 255.0));
        let intervals = (0..n - 1)
            .map(|idx| {
                let (a, b) = (stops[idx], stops[idx + 1]);
                let ca = colors[idx];
                let cb = colors[idx + 1];
                RampInterval {
                    valid: a < b,
                    el_l: f(a),
                    el_r: f(b),
                    span: f(b - a),
                    index: f(idx as f32),
                    base: color_vec(ca),
                    end: color_vec(cb),
                }
            })
            .collect();
        Self {
            opacity: f(opacity),
            lo_strict: stops[0] < stops[1],
            hi_strict: stops[n - 2] < stops[n - 1],
            lo0: f(stops[0]),
            hi_last: f(stops[n - 1]),
            first_color: colors[0].map(|b| f(b as f32 / 255.0 * opacity)),
            first_uniform: raster::opaque_pixel(colors[0].map(|b| b as f32 / 255.0 * opacity)),
            last_color: colors[n - 1].map(|b| f(b as f32 / 255.0 * opacity)),
            last_uniform: raster::opaque_pixel(colors[n - 1].map(|b| b as f32 / 255.0 * opacity)),
            all_opaque: opacity == 1.0 && colors.iter().all(|c| c[3] == 255),
            intervals,
        }
    }
}

impl ColorRamp {
    #[cold]
    #[inline(never)]
    fn shade_mixed4(&self, el: crate::render::v128::v128, k: &x4::K) -> x4::Shaded {
        let pixels = x4::lanes(el).map(|el| self.interpolate(el));
        let c = std::array::from_fn(|i| f32x4(pixels[0][i], pixels[1][i], pixels[2][i], pixels[3][i]));
        x4::Shaded { c, draw: k.all_ones, uniform: None }
    }

    #[inline(always)]
    pub(super) fn shade_el4<const OPAQUE: bool>(
        &self,
        el: crate::render::v128::v128,
        last: &mut usize,
        k: &x4::K,
    ) -> x4::Shaded {
        let s = &self.simd;
        // Fast path 1: all 4 lanes below the first stop or above the last stop.
        if s.lo_strict && u32x4_all_true(f32x4_le(el, s.lo0)) {
            return x4::Shaded { c: s.first_color, draw: k.all_ones, uniform: s.first_uniform };
        }
        if s.hi_strict && u32x4_all_true(f32x4_ge(el, s.hi_last)) {
            return x4::Shaded { c: s.last_color, draw: k.all_ones, uniform: s.last_uniform };
        }
        // Fast path 2: all 4 lanes fall in the same non-degenerate stop interval (check cached
        // `last` first, then lane 0's interval).
        let mut idx = *last;
        let hit = s
            .intervals
            .get(idx)
            .filter(|iv| iv.valid && u32x4_all_true(v128_and(f32x4_ge(el, iv.el_l), f32x4_lt(el, iv.el_r))))
            .or_else(|| {
                let e0 = f32x4_extract_lane::<0>(el);
                let stops = &self.elevations;
                let (mut l, mut r) = (0usize, stops.len() - 1);
                while r - l > 1 {
                    let m = (l + r) / 2;
                    if e0 < stops[m] {
                        r = m;
                    } else {
                        l = m;
                    }
                }
                idx = l;
                s.intervals
                    .get(l)
                    .filter(|iv| iv.valid && u32x4_all_true(v128_and(f32x4_ge(el, iv.el_l), f32x4_lt(el, iv.el_r))))
            });
        if let Some(iv) = hit {
            *last = idx;
            // Match lookup's normalized texture coordinates and interpolate before
            // scaling to bytes. Folding the rounding bias into a stop loses a ULP.
            let count = self.elevations.len();
            let l = iv.index;
            let half = f32x4_splat(0.5);
            let ratio = f32x4_div(f32x4_sub(el, iv.el_l), iv.span);
            let pos = f32x4_add(f32x4_add(l, ratio), half);
            // Scaling by a power of two and back is exact for these texel centers.
            let t = if count.is_power_of_two() && count <= 1 << 23 {
                // All centers and both ends of this interval are exactly
                // representable. The ordered inputs keep t within the interval.
                f32x4_sub(pos, half)
            } else {
                let n = f32x4_splat(count as f32);
                let t = f32x4_sub(f32x4_mul(f32x4_div(pos, n), n), half);
                if !u32x4_all_true(v128_and(f32x4_ge(t, l), f32x4_le(t, f32x4_add(l, k.one)))) {
                    return self.shade_mixed4(el, k);
                }
                t
            };
            let frac = f32x4_sub(t, l);
            let g = f32x4_sub(k.one, frac);
            let c = std::array::from_fn(|i| {
                let value = f32x4_add(f32x4_mul(iv.base[i], g), f32x4_mul(iv.end[i], frac));
                if OPAQUE { value } else { f32x4_mul(value, s.opacity) }
            });
            return x4::Shaded { c, draw: k.all_ones, uniform: None };
        }
        // Mixed stops across the 4 lanes: fall back to per-lane lookup.
        self.shade_mixed4(el, k)
    }

    #[inline(always)]
    pub(super) fn store_opaque_el4(
        &self,
        t: &mut Target,
        i: usize,
        el: crate::render::v128::v128,
        last: &mut usize,
        bias: crate::render::v128::v128,
        k: &x4::K,
    ) {
        let shaded = self.shade_el4::<true>(el, last, k);
        if let Some(px) = shaded.uniform {
            t.px[i..i + 4].fill(px);
        } else {
            let [r, g, b, _] = shaded.c;
            x4::store_opaque_rgb4(t, i, [r, g, b], k.f255, bias, k.alpha_ff);
        }
    }

    /// Fast path for a north-up unmasked scanline (`gx[1] == 0`, `Filter::Linear`): hoists
    /// vertical texel lookup and pre-unpacked elevation rows once per source row and stores
    /// opaque colors inline.
    #[expect(clippy::too_many_arguments)]
    #[inline(never)]
    pub(super) fn draw_const_row(
        &self,
        t: &mut Target,
        dem: &Dem,
        el_cache: &mut RowElCache,
        y: usize,
        x0: usize,
        x1: usize,
        plane: raster::RowPlane<2>,
        k: &x4::K,
        shade: &mut impl FnMut(&[f32; 2]) -> Option<Rgba>,
    ) {
        let f = |x: f32| f32x4_splat(hoist(x));
        let stride = dem.stride as f32;
        let v1 = plane.row[1] as f32;
        let ty = v1 * (stride - 4.0) + 2.0;
        let yf = ty - 0.5;
        let y0 = yf.floor();
        let fy_s = yf - y0;
        let yi = (y0 as i32).clamp(-1, dem.stride as i32);
        let r0_idx = yi.clamp(0, dem.stride as i32 - 1) as usize;
        let r1_idx = (yi + 1).clamp(0, dem.stride as i32 - 1) as usize;
        let (row0_el, row1_el) = el_cache.rows(dem, r0_idx, r1_idx);
        let row0 = &dem.data[r0_idx * dem.stride..(r0_idx + 1) * dem.stride];
        let row1 = &dem.data[r1_idx * dem.stride..(r1_idx + 1) * dem.stride];
        let fy = f32x4_splat(fy_s);
        let gy = f32x4_sub(k.one, fy);
        let wmax = i32x4_splat(dem.stride as i32 - 1);
        let u = dem.unpack;
        let (u0, u1, u2, u3) = (f(u[0]), f(u[1]), f(u[2]), f(u[3]));
        let bias = f(0.5_f32.next_down());
        let max255 = i32x4_splat(hoist(255));
        let all_opaque = self.simd.all_opaque;
        let layer_v = u32x4_splat(t.layer as u32);

        let dim_f = (dem.stride - 4) as f64;
        let row_tx_s = plane.row[0] * dim_f + 2.0;
        let gx_tx_s = plane.gx[0] * dim_f;
        let row_tx = f64x2_splat(row_tx_s);
        let gx_tx = f64x2_splat(gx_tx_s);
        let p0x = f64x2_splat(plane.p0x);
        let left = f64x2_splat(x0 as f64);
        let dx_lo = f64x2_sub(f64x2_add(left, f64x2(0.5, hoist(1.5))), p0x);
        let dx_hi = f64x2_sub(f64x2_add(left, f64x2(2.5, hoist(3.5))), p0x);
        let mut tx_lo = f64x2_add(row_tx, f64x2_mul(gx_tx, dx_lo));
        let mut tx_hi = f64x2_add(row_tx, f64x2_mul(gx_tx, dx_hi));
        let tx_step4 = f64x2_splat(gx_tx_s * 4.0);

        let row_base = y * t.w;
        let mut row_last = 0usize;
        let vec_end = x1.min(t.px.len().saturating_sub(row_base));
        let (first, end) =
            x4::interior_block_range(row_tx_s, gx_tx_s, plane.p0x, x0, vec_end.saturating_sub(x0) / 4, 1.0, dem.stride);
        let (int_lo, int_hi) = (x0 + first * 4, x0 + end * 4);
        let mut x = x0;
        let step_general =
            |t: &mut Target, x: &mut usize, tx_lo: &mut v128, tx_hi: &mut v128, row_last: &mut usize, limit: usize| {
                while *x < limit && row_base + *x + 4 <= t.px.len() {
                    let i = row_base + *x;
                    let n = (x1 - *x).min(4) as u32;
                    let mut keep = if n == 4 { k.all_ones } else { u32x4_lt(k.lanes, u32x4_splat(n)) };
                    if t.cull {
                        keep = v128_and(keep, u32x4_le(x4::occlusion4(t, i), layer_v));
                    }
                    if v128_any_true(keep) {
                        let tx = u32x4_shuffle::<0, 1, 4, 5>(
                            f32x4_demote_f64x2_zero(*tx_lo),
                            f32x4_demote_f64x2_zero(*tx_hi),
                        );
                        let px = x4::sample_const_row_raw::<3>(row0, row1, wmax, tx, fy, gy, k);
                        let el = f32x4_sub(
                            f32x4_add(f32x4_add(f32x4_mul(px[0], u0), f32x4_mul(px[1], u1)), f32x4_mul(px[2], u2)),
                            u3,
                        );
                        let s = self.shade_el4::<false>(el, row_last, k);
                        let all_keep = u32x4_all_true(keep);
                        match s.uniform {
                            Some(px) if all_keep => t.px[i..i + 4].fill(px),
                            _ if all_opaque && all_keep => {
                                x4::store_opaque_unit4(t, i, s.c, k.f255, bias, max255);
                            }
                            _ => x4::blend(t, i, s.c, keep),
                        }
                    }
                    *tx_lo = f64x2_add(*tx_lo, tx_step4);
                    *tx_hi = f64x2_add(*tx_hi, tx_step4);
                    *x += 4;
                }
            };

        step_general(t, &mut x, &mut tx_lo, &mut tx_hi, &mut row_last, int_lo);

        if x < int_hi {
            if all_opaque && !t.cull {
                while x < int_hi {
                    let tx =
                        u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(tx_lo), f32x4_demote_f64x2_zero(tx_hi));
                    let Some(el) = x4::sample_const_row_f32_interior(row0_el, row1_el, tx, fy, gy, k) else { break };
                    self.store_opaque_el4(t, row_base + x, el, &mut row_last, bias, k);
                    tx_lo = f64x2_add(tx_lo, tx_step4);
                    tx_hi = f64x2_add(tx_hi, tx_step4);
                    x += 4;
                }
            } else {
                while x < int_hi {
                    let i = row_base + x;
                    let keep = if t.cull { u32x4_le(x4::occlusion4(t, i), layer_v) } else { k.all_ones };
                    if v128_any_true(keep) {
                        let tx =
                            u32x4_shuffle::<0, 1, 4, 5>(f32x4_demote_f64x2_zero(tx_lo), f32x4_demote_f64x2_zero(tx_hi));
                        let Some(el) = x4::sample_const_row_f32_interior(row0_el, row1_el, tx, fy, gy, k) else {
                            break;
                        };
                        if all_opaque && u32x4_all_true(keep) {
                            self.store_opaque_el4(t, i, el, &mut row_last, bias, k);
                        } else {
                            let s = self.shade_el4::<false>(el, &mut row_last, k);
                            x4::blend(t, i, s.c, keep);
                        }
                    }
                    tx_lo = f64x2_add(tx_lo, tx_step4);
                    tx_hi = f64x2_add(tx_hi, tx_step4);
                    x += 4;
                }
            }
        }

        step_general(t, &mut x, &mut tx_lo, &mut tx_hi, &mut row_last, x1);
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
}

/// Two-row cache of unpacked `f32` DEM elevations for north-up `color-relief` scanlines.
pub(super) struct RowElCache {
    r0_idx: usize,
    r1_idx: usize,
    r0: Vec<f32>,
    r1: Vec<f32>,
}

impl RowElCache {
    pub(super) fn new(stride: usize) -> Self {
        Self { r0_idx: usize::MAX, r1_idx: usize::MAX, r0: vec![0.0; stride], r1: vec![0.0; stride] }
    }

    fn unpack(dem: &Dem, idx: usize, dst: &mut [f32]) {
        let src = &dem.data[idx * dem.stride..(idx + 1) * dem.stride];
        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
            crate::render::simd::dem_unpack_row(simd, src, dst, dem.unpack));
    }

    #[inline]
    fn rows(&mut self, dem: &Dem, r0_idx: usize, r1_idx: usize) -> (&[f32], &[f32]) {
        if r0_idx == self.r0_idx && r1_idx == self.r1_idx {
            return (&self.r0, &self.r1);
        }
        if r0_idx == self.r1_idx {
            std::mem::swap(&mut self.r0, &mut self.r1);
            self.r0_idx = r0_idx;
            if r1_idx == r0_idx {
                self.r1_idx = usize::MAX;
                return (&self.r0, &self.r0);
            }
            Self::unpack(dem, r1_idx, &mut self.r1);
            self.r1_idx = r1_idx;
            return (&self.r0, &self.r1);
        }
        if r0_idx != self.r0_idx {
            Self::unpack(dem, r0_idx, &mut self.r0);
            self.r0_idx = r0_idx;
        }
        if r1_idx == r0_idx {
            return (&self.r0, &self.r0);
        }
        if r1_idx != self.r1_idx {
            Self::unpack(dem, r1_idx, &mut self.r1);
            self.r1_idx = r1_idx;
        }
        (&self.r0, &self.r1)
    }
}
