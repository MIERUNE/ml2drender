//! Dash atlas (`LineAtlas.addDash`) and line-gradient ramp (`renderColorRamp`) textures.

use crate::render::Ctx;
use crate::render::raster::{self, Rgba};
use crate::style::Layer;

pub(super) const LINE_ATLAS_WIDTH: usize = 256;

// Layout needs to know whether a line is dashed before we know whether the tile has any lines.
pub(super) struct DashEntry {
    pub(super) lengths: Vec<f64>,
    pub(super) round: bool,
    pub(super) texture: std::cell::OnceCell<Dash>,
}

impl DashEntry {
    pub(super) fn texture(&self) -> &Dash {
        self.texture.get_or_init(|| make_dash(&self.lengths, self.round))
    }
}

/// One line-atlas entry (`LineAtlas.addDash`): a signed-distance row (or 2n+1 rows for
/// round caps) of `LINE_ATLAS_WIDTH` texels (plus a wrapped copy of texel 0 at index
/// `LINE_ATLAS_WIDTH` for branchless adjacent loads), values offset by 128.
pub(in crate::render) struct Dash {
    pub(super) rows: Vec<[u8; LINE_ATLAS_WIDTH + 1]>,
    pub(super) n: usize,
    full: bool,
    /// Sum of the dasharray, in line widths.
    pub(super) length: f64,
}

struct DashRange {
    left: f64,
    right: f64,
    is_dash: bool,
    zero_length: bool,
}

fn dash_ranges(dasharray: &[f64], stretch: f64) -> Vec<DashRange> {
    let odd = dasharray.len() % 2 == 1;
    let mut ranges = Vec::with_capacity(dasharray.len());
    ranges.push(DashRange {
        left: if odd { -dasharray[dasharray.len() - 1] * stretch } else { 0.0 },
        right: dasharray[0] * stretch,
        is_dash: true,
        zero_length: dasharray[0] == 0.0,
    });
    let mut current = dasharray[0];
    let mut is_dash = true;
    for &d in &dasharray[1..] {
        is_dash = !is_dash;
        let left = current * stretch;
        current += d;
        ranges.push(DashRange { left, right: current * stretch, is_dash, zero_length: d == 0.0 });
    }
    ranges
}

pub(in crate::render) fn make_dash(dasharray: &[f64], round: bool) -> Dash {
    let n = if round { 7 } else { 0 };
    let length: f64 = dasharray.iter().sum();
    let w = LINE_ATLAS_WIDTH;
    let mut rows = vec![[0u8; LINE_ATLAS_WIDTH + 1]; 2 * n + 1];
    if length != 0.0 && !dasharray.is_empty() {
        let stretch = w as f64 / length;
        let mut ranges = dash_ranges(dasharray, stretch);
        let clamp = |v: f64| v.clamp(0.0, 255.0) as u8;
        if round {
            let half = stretch / 2.0;
            for y in -(n as i64)..=n as i64 {
                let row = &mut rows[(n as i64 + y) as usize];
                let dist_middle = y as f64 / n as f64 * (half + 1.0);
                let mut ci = 0;
                for (x, out) in row[..w].iter_mut().enumerate() {
                    let x = x as f64;
                    if x / ranges[ci].right > 1.0 && ci + 1 < ranges.len() {
                        ci += 1;
                    }
                    let r = &ranges[ci];
                    let min_dist = (x - r.left).abs().min((x - r.right).abs());
                    let sd = if r.is_dash {
                        let edge = half - dist_middle.abs();
                        (min_dist * min_dist + edge * edge).sqrt()
                    } else {
                        half - (min_dist * min_dist + dist_middle * dist_middle).sqrt()
                    };
                    *out = clamp(sd + 128.0);
                }
                row[w] = row[0];
            }
        } else {
            // Merge adjacent runs exposed by removing zero-length dashes or gaps.
            ranges.retain(|r| !r.zero_length);
            ranges.dedup_by(|next, prev| {
                if next.is_dash != prev.is_dash {
                    return false;
                }
                prev.right = next.right;
                true
            });
            if let (Some(first), Some(last)) = (ranges.first(), ranges.last())
                && first.is_dash == last.is_dash
            {
                let (fl, lr) = (last.left - w as f64, first.right + w as f64);
                let last_i = ranges.len() - 1;
                ranges[0].left = fl;
                ranges[last_i].right = lr;
            }
            let mut ci = 0;
            for (x, out) in rows[0][..w].iter_mut().enumerate() {
                let x = x as f64;
                if x / ranges[ci].right > 1.0 && ci + 1 < ranges.len() {
                    ci += 1;
                }
                let r = &ranges[ci];
                let min_dist = (x - r.left).abs().min((x - r.right).abs());
                *out = clamp(if r.is_dash { min_dist } else { -min_dist } + 128.0);
            }
            rows[0][w] = rows[0][0];
        }
    }
    // Removing zero-length gaps can leave a single continuous dash, e.g. [2, 0].
    let full = !round && rows[0][..w].iter().all(|&v| v == 255);
    Dash { rows, n, full, length }
}

impl Dash {
    pub(super) fn is_solid(&self, gamma: f32, floorwidth: f32) -> bool {
        // Even a full row can attenuate a thin stroke when smoothstep ends above 1.
        self.full && gamma > 0.0 && floorwidth > 0.0 && gamma / floorwidth <= 0.5
    }

    pub(in crate::render) fn coverage(&self, phase: f32, across: f32, gamma: f32) -> f32 {
        let sdf = self.sample(phase, self.n as f32 * (1.0 - across));
        raster::smoothstep(0.5 - gamma, 0.5 + gamma, sdf)
    }

    /// `coverage` in four lanes, bit for bit, for `|phase| < 4e6` and `across` in -1..=1.
    #[cfg(simd)]
    #[inline(always)]
    pub(in crate::render) fn coverage4(
        &self,
        phase: crate::render::v128::v128,
        across: crate::render::v128::v128,
        gamma: f32,
    ) -> crate::render::v128::v128 {
        use crate::render::v128::*;
        let one = f32x4_splat(1.0);
        let tx = f32x4_sub(f32x4_mul(phase, f32x4_splat(LINE_ATLAS_WIDTH as f32)), f32x4_splat(0.5));
        let x0 = f32x4_floor(tx);
        let fx = f32x4_sub(tx, x0);
        let gx = f32x4_sub(one, fx);
        let idx = v128_and(i32x4_trunc_sat_f32x4(x0), u32x4_splat((LINE_ATLAS_WIDTH - 1) as u32));
        let columns = [
            u32x4_extract_lane::<0>(idx) as usize,
            u32x4_extract_lane::<1>(idx) as usize,
            u32x4_extract_lane::<2>(idx) as usize,
            u32x4_extract_lane::<3>(idx) as usize,
        ];
        let row = |y: [usize; 4]| {
            let pair = |k: usize| {
                let (row, a) = (&self.rows[y[k]], columns[k]);
                u32::from(row[a]) | u32::from(row[a + 1]) << 8
            };
            let pairs = u32x4(pair(0), pair(1), pair(2), pair(3));
            let left = f32x4_convert_u32x4(v128_and(pairs, u32x4_splat(0xff)));
            let right = f32x4_convert_u32x4(u32x4_shr(pairs, 8));
            f32x4_add(f32x4_mul(left, gx), f32x4_mul(right, fx))
        };
        let value = if self.n == 0 {
            row([0; 4])
        } else {
            let r = f32x4_mul(f32x4_splat(self.n as f32), f32x4_sub(one, across));
            let last = 2 * self.n;
            let r = f32x4_pmin(f32x4_pmax(r, f32x4_splat(0.0)), f32x4_splat(last as f32));
            let y0 = i32x4_trunc_sat_f32x4(r);
            let fy = f32x4_sub(r, f32x4_convert_i32x4(y0));
            let y0 = [
                u32x4_extract_lane::<0>(y0) as usize,
                u32x4_extract_lane::<1>(y0) as usize,
                u32x4_extract_lane::<2>(y0) as usize,
                u32x4_extract_lane::<3>(y0) as usize,
            ];
            let y1 = y0.map(|y| (y + 1).min(last));
            f32x4_add(f32x4_mul(row(y0), f32x4_sub(one, fy)), f32x4_mul(row(y1), fy))
        };
        let sdf = f32x4_div(value, f32x4_splat(255.0));
        let (e0, e1) = (0.5 - gamma, 0.5 + gamma);
        let t = f32x4_div(f32x4_sub(sdf, f32x4_splat(e0)), f32x4_splat(e1 - e0));
        let t = f32x4_clamp01(t, f32x4_splat(0.0), one);
        f32x4_mul(f32x4_mul(t, t), f32x4_sub(f32x4_splat(3.0), f32x4_mul(f32x4_splat(2.0), t)))
    }

    #[inline]
    pub(super) fn is_flat(&self) -> bool {
        self.n == 0
    }

    /// Flat-cap (`n == 0`) coverage with hoisted 0..255-scaled smoothstep edge
    /// `e0_255 = (0.5 - gamma) * 255.0` and `inv_span_255 = 1.0 / (2.0 * gamma * 255.0)`.
    #[inline]
    pub(super) fn coverage_flat(&self, phase: f32, e0_255: f32, inv_span_255: f32) -> f32 {
        let tx = phase * LINE_ATLAS_WIDTH as f32 - 0.5;
        let x0 = tx.floor();
        let fx = tx - x0;
        let a = ((x0 as i64) & (LINE_ATLAS_WIDTH as i64 - 1)) as usize;
        let row = &self.rows[0];
        let va = row[a] as f32;
        let sdf255 = va + (row[a + 1] as f32 - va) * fx;
        let t = ((sdf255 - e0_255) * inv_span_255).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }

    /// Round-cap (`n > 0`) coverage with hoisted 0..255-scaled smoothstep edge.
    #[inline]
    pub(super) fn coverage_round(&self, phase: f32, across: f32, e0_255: f32, inv_span_255: f32) -> f32 {
        let tx = phase * LINE_ATLAS_WIDTH as f32 - 0.5;
        let x0 = tx.floor();
        let fx = tx - x0;
        let a = ((x0 as i64) & (LINE_ATLAS_WIDTH as i64 - 1)) as usize;
        let rows = self.rows.as_slice();
        let max_y = rows.len() - 1;
        let r = (self.n as f32 * (1.0 - across)).clamp(0.0, max_y as f32);
        let y0 = (r as usize).min(max_y);
        let y1 = (y0 + 1).min(max_y);
        let fy = r - y0 as f32;
        let r0 = &rows[y0];
        let r1 = &rows[y1];
        let t0 = r0[a] as f32;
        let top = t0 + (r0[a + 1] as f32 - t0) * fx;
        let b0 = r1[a] as f32;
        let bot = b0 + (r1[a + 1] as f32 - b0) * fx;
        let sdf255 = top + (bot - top) * fy;
        let t = ((sdf255 - e0_255) * inv_span_255).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }

    /// Four-lane flat-cap (`n == 0`) coverage for `|phase| < 4e6` (so `x0` fits in `i32`).
    #[cfg(simd)]
    #[inline]
    pub(super) fn coverage_flat4(
        &self,
        phase: crate::render::v128::v128,
        e0_255: crate::render::v128::v128,
        inv_span_255: crate::render::v128::v128,
    ) -> crate::render::v128::v128 {
        use crate::render::v128::*;
        let zero = f32x4_splat(0.0);
        let one = f32x4_splat(1.0);
        let tx = f32x4_sub(f32x4_mul(phase, f32x4_splat(LINE_ATLAS_WIDTH as f32)), f32x4_splat(0.5));
        let x0 = f32x4_floor(tx);
        let fx = f32x4_sub(tx, x0);
        let idx = v128_and(i32x4_trunc_sat_f32x4(x0), u32x4_splat((LINE_ATLAS_WIDTH - 1) as u32));
        let row = self.rows[0].as_ptr();
        // SAFETY: `self.rows[0]` has length `LINE_ATLAS_WIDTH + 1` (257) and `a <= 255`,
        // so `a..a + 2` is strictly in-bounds.
        let read = |a: u32| unsafe { (row.add(a as usize) as *const u16).read_unaligned().to_le() as u32 };
        let pairs = u32x4(
            read(u32x4_extract_lane::<0>(idx)),
            read(u32x4_extract_lane::<1>(idx)),
            read(u32x4_extract_lane::<2>(idx)),
            read(u32x4_extract_lane::<3>(idx)),
        );
        let va = f32x4_convert_u32x4(v128_and(pairs, u32x4_splat(0xff)));
        let vb = f32x4_convert_u32x4(u32x4_shr(pairs, 8));
        let sdf255 = f32x4_add(va, f32x4_mul(f32x4_sub(vb, va), fx));
        let t = f32x4_clamp01(f32x4_mul(f32x4_sub(sdf255, e0_255), inv_span_255), zero, one);
        f32x4_mul(f32x4_mul(t, t), f32x4_sub(f32x4_splat(3.0), f32x4_mul(f32x4_splat(2.0), t)))
    }

    /// Four-lane round-cap (`n > 0`) coverage for `|phase| < 4e6`.
    /// Returns `None` when every sampled atlas byte is guaranteed below `e0_255` (dash gap).
    #[cfg(simd)]
    #[inline]
    pub(super) fn coverage_round4(
        &self,
        phase: crate::render::v128::v128,
        across: crate::render::v128::v128,
        e0_255: crate::render::v128::v128,
        inv_span_255: crate::render::v128::v128,
        cutoff_positive: bool,
        cutoff_u8: crate::render::v128::v128,
    ) -> Option<crate::render::v128::v128> {
        use crate::render::v128::*;
        let zero = f32x4_splat(0.0);
        let one = f32x4_splat(1.0);
        let tx = f32x4_sub(f32x4_mul(phase, f32x4_splat(LINE_ATLAS_WIDTH as f32)), f32x4_splat(0.5));
        let x0 = f32x4_floor(tx);
        let fx = f32x4_sub(tx, x0);
        let idx = v128_and(i32x4_trunc_sat_f32x4(x0), u32x4_splat((LINE_ATLAS_WIDTH - 1) as u32));
        let a = [
            u32x4_extract_lane::<0>(idx) as usize,
            u32x4_extract_lane::<1>(idx) as usize,
            u32x4_extract_lane::<2>(idx) as usize,
            u32x4_extract_lane::<3>(idx) as usize,
        ];
        let rows = self.rows.as_slice();
        let max_y = rows.len() - 1;
        let r = f32x4_pmin(
            f32x4_pmax(f32x4_mul(f32x4_splat(self.n as f32), f32x4_sub(one, across)), zero),
            f32x4_splat(max_y as f32),
        );
        let y0_i = u32x4_trunc_sat_f32x4(r);
        let fy = f32x4_sub(r, f32x4_convert_u32x4(y0_i));
        let y0 = [
            (u32x4_extract_lane::<0>(y0_i) as usize).min(max_y),
            (u32x4_extract_lane::<1>(y0_i) as usize).min(max_y),
            (u32x4_extract_lane::<2>(y0_i) as usize).min(max_y),
            (u32x4_extract_lane::<3>(y0_i) as usize).min(max_y),
        ];
        let mut packed = [0u32; 4];
        for k in 0..4 {
            let ak = a[k];
            let r0 = rows[y0[k]].as_ptr();
            let r1 = rows[(y0[k] + 1).min(max_y)].as_ptr();
            // SAFETY: Every row has length `LINE_ATLAS_WIDTH + 1` (257) and `ak <= 255`.
            let (top, bot) = unsafe {
                (
                    (r0.add(ak) as *const u16).read_unaligned().to_le() as u32,
                    (r1.add(ak) as *const u16).read_unaligned().to_le() as u32,
                )
            };
            packed[k] = top | (bot << 16);
        }
        let w = u32x4(packed[0], packed[1], packed[2], packed[3]);
        if cutoff_positive && !v128_any_true(u8x16_sub_sat(w, cutoff_u8)) {
            return None;
        }
        let mask8 = u32x4_splat(0xff);
        let t0 = f32x4_convert_u32x4(v128_and(w, mask8));
        let t1 = f32x4_convert_u32x4(v128_and(u32x4_shr(w, 8), mask8));
        let b0 = f32x4_convert_u32x4(v128_and(u32x4_shr(w, 16), mask8));
        let b1 = f32x4_convert_u32x4(u32x4_shr(w, 24));
        let top = f32x4_add(t0, f32x4_mul(f32x4_sub(t1, t0), fx));
        let bot = f32x4_add(b0, f32x4_mul(f32x4_sub(b1, b0), fx));
        let sdf255 = f32x4_add(top, f32x4_mul(f32x4_sub(bot, top), fy));
        let t = f32x4_clamp01(f32x4_mul(f32x4_sub(sdf255, e0_255), inv_span_255), zero, one);
        Some(f32x4_mul(f32x4_mul(t, t), f32x4_sub(f32x4_splat(3.0), f32x4_mul(f32x4_splat(2.0), t))))
    }

    /// Bilinear `REPEAT` sample at texture x `u` (0..1 per period) and row offset `r` in
    /// 0..=2n, returning 0..1.
    #[inline]
    pub(super) fn sample(&self, u: f32, r: f32) -> f32 {
        let w = LINE_ATLAS_WIDTH as f32;
        let tx = u * w - 0.5;
        let x0 = tx.floor();
        let fx = tx - x0;
        let a = ((x0 as i64) & (LINE_ATLAS_WIDTH as i64 - 1)) as usize;
        let row = |y: usize| {
            let r = &self.rows[y];
            r[a] as f32 * (1.0 - fx) + r[a + 1] as f32 * fx
        };
        // Branch on the atlas shape, which is constant across the stroke. A round cap
        // can hit row zero too, but testing its coordinate would branch per pixel.
        if self.n == 0 && !r.is_nan() {
            return row(0) / 255.0;
        }
        let r = r.clamp(0.0, (2 * self.n) as f32);
        let y0 = r as usize; // Clamped to nonnegative rows, so truncation gives the floor.
        let y1 = (y0 + 1).min(2 * self.n);
        let fy = r - y0 as f32;
        (row(y0) * (1.0 - fy) + row(y1) * fy) / 255.0
    }
}

/// A color ramp row per line clip (`renderColorRamp`), stored like MapLibre's texture:
/// unpremultiplied bytes, premultiplied with rounding on upload.
pub(super) struct Gradient {
    pub(super) width: usize,
    pub(super) rows: Vec<Vec<[u8; 4]>>,
    pub(super) nearest: bool,
}

impl Gradient {
    pub(super) fn new(layer: &Layer, ctx: &Ctx, clips: &[(f64, f64)], width: usize) -> Gradient {
        let prop = layer.paint(crate::expression::style::Paint::LineGradient);
        let nearest = prop.is_step();
        let rows = clips
            .iter()
            .map(|&(start, end)| {
                (0..width)
                    .map(|i| {
                        let t = i as f64 / (width - 1) as f64;
                        let c = prop
                            .evaluate_color(&ctx.eval_context(f64::NAN).with_line_progress(start * (1.0 - t) + end * t))
                            .unwrap_or(crate::expression::color::Color::TRANSPARENT);
                        let [red, green, blue, alpha] = c.premultiplied_rgba();
                        let a = (alpha * 255.0).round();
                        let un = |v: f64| {
                            if alpha == 0.0 { 0.0 } else { (v * 255.0 / alpha).round().clamp(0.0, 255.0) }
                        };
                        let pm = |v: f64| (un(v) * a / 255.0).round() as u8;
                        [pm(red), pm(green), pm(blue), a as u8]
                    })
                    .collect()
            })
            .collect();
        Gradient { width, rows, nearest }
    }

    /// `CLAMP_TO_EDGE` sample of row `split` (1-based) at `u`.
    pub(super) fn sample(&self, u: f32, split: usize) -> Rgba {
        let Some(row) = split.checked_sub(1).and_then(|r| self.rows.get(r)) else {
            return [0.0; 4];
        };
        // A zero-length clip has no normalized progress. Use its first texel.
        // Clamp before scaling so interpolation and the adjacent index stay finite.
        let u = if u.is_nan() { 0.0 } else { u.clamp(0.0, 1.0) };
        let w = self.width as f32;
        let texel = |i: i64| row[i.clamp(0, self.width as i64 - 1) as usize].map(|v| v as f32 / 255.0);
        if self.nearest {
            return texel((u * w).floor() as i64);
        }
        let t = u * w - 0.5;
        let i0 = t.floor();
        let f = t - i0;
        let (a, b) = (texel(i0 as i64), texel(i0 as i64 + 1));
        std::array::from_fn(|k| a[k] * (1.0 - f) + b[k] * f)
    }
}
