//! Analytic horizon limb outlines and subpixel projection-domain boundary anti-aliasing.

use super::{GRID, Warp};
use crate::render::raster::Target;

/// One pixel straddling a non-globe projection's domain boundary (`1..=15` of 16 subpixel samples).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BoundaryPixel {
    pub(super) idx: usize,
    neighbor: Option<usize>,
    pub(super) cov16: u8,
    pub(super) center_inside: bool,
}

/// The outline of MapLibre GL JS's tile mesh along a globe's horizon (`Projection::globe_limb_mesh`),
/// in device pixels of `full_size`, as `Warp::merc` takes them.
#[derive(Debug)]
pub(super) struct Limb {
    center: [f64; 2],
    /// Squared radius within which every point is on the mesh.
    pub(super) inner: f64,
    /// The triangles by their direction from `center`, and those too wide for that.
    sectors: Vec<Vec<[[f64; 2]; 3]>>,
    wide: Vec<[[f64; 2]; 3]>,
}

impl Limb {
    pub(super) fn new(warp: &Warp) -> Option<Limb> {
        let to_pixel = |p: [f64; 2]| warp.crs_to_full_pixel(p);
        let center = to_pixel([0.0, 0.0]);
        let radius = |r: f64| {
            let p = to_pixel([r, 0.0]);
            (p[0] - center[0]).hypot(p[1] - center[1])
        };
        // Nothing to cut when the mesh covers the full view (and the nodes around it).
        let far = [0.0, warp.full_size[0] as f64]
            .into_iter()
            .flat_map(|x| [0.0, warp.full_size[1] as f64].map(|y| (x - center[0]).hypot(y - center[1])))
            .fold(0.0, f64::max)
            + 2.0 * GRID as f64;
        let (triangles, inner) = warp.proj.globe_limb_mesh(|inner| radius(inner) > far)?;
        let count = 512;
        let mut limb =
            Limb { center, inner: radius(inner).powi(2), sectors: vec![Vec::new(); count], wide: Vec::new() };
        for t in triangles {
            let t = t.map(to_pixel);
            if (t[1][0] - t[0][0]) * (t[2][1] - t[0][1]) == (t[1][1] - t[0][1]) * (t[2][0] - t[0][0]) {
                continue;
            }
            let angle = |p: [f64; 2]| (p[1] - center[1]).atan2(p[0] - center[0]);
            let first = angle(t[0]);
            let (mut lo, mut hi) = (0.0f64, 0.0f64);
            for p in &t[1..] {
                let turn =
                    (angle(*p) - first + std::f64::consts::PI).rem_euclid(std::f64::consts::TAU) - std::f64::consts::PI;
                (lo, hi) = (lo.min(turn), hi.max(turn));
            }
            if !(hi - lo < std::f64::consts::FRAC_PI_2) {
                limb.wide.push(t);
                continue;
            }
            let (a, b) = (limb.sector(first + lo) + count - 1, limb.sector(first + hi) + count + 1);
            let b = if b < a { b + count } else { b };
            for i in a..=b {
                limb.sectors[i % count].push(t);
            }
        }
        Some(limb)
    }

    fn sector(&self, angle: f64) -> usize {
        let n = self.sectors.len();
        ((angle.rem_euclid(std::f64::consts::TAU) / std::f64::consts::TAU * n as f64) as usize).min(n - 1)
    }

    pub(super) fn contains(&self, x: f64, y: f64) -> bool {
        let (dx, dy) = (x - self.center[0], y - self.center[1]);
        if dx * dx + dy * dy < self.inner {
            return true;
        }
        let inside = |t: &[[f64; 2]; 3]| {
            let side = |a: [f64; 2], b: [f64; 2]| (b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0]);
            let s = [side(t[0], t[1]), side(t[1], t[2]), side(t[2], t[0])];
            s.iter().all(|&v| v >= 0.0) || s.iter().all(|&v| v <= 0.0)
        };
        self.sectors[self.sector(dy.atan2(dx))].iter().chain(&self.wide).any(inside)
    }
}

impl Warp {
    /// Pixel to update, inward neighbor and coverage for the GPU edge pass.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn gpu_boundary(&self) -> impl ExactSizeIterator<Item = [u32; 3]> + '_ {
        self.boundary_pixels().iter().map(|p| {
            let neighbor = if p.center_inside { p.idx } else { p.neighbor.unwrap_or(p.idx) };
            [p.idx as u32, neighbor as u32, p.cov16 as u32]
        })
    }

    /// Cached subpixel boundary entries (`0 < cov < 1`) for non-globe bounded projections.
    pub(super) fn boundary_pixels(&self) -> &[BoundaryPixel] {
        let slot = usize::from(self.offset != 0);
        self.boundary_aa[slot].get_or_init(|| self.compute_boundary_aa()).as_slice()
    }

    pub(super) fn compute_boundary_aa(&self) -> Vec<BoundaryPixel> {
        self.sample_boundary(self.orthographic_sphere())
    }

    pub(super) fn sample_boundary(&self, sphere: Option<(f64, [f64; 2])>) -> Vec<BoundaryPixel> {
        if self.globe || self.all_valid || self.is_empty() {
            return Vec::new();
        }
        let ([w, h], m, o) = (self.size, self.margin, self.offset);
        let (x_min, x_max, y_min, y_max) = (m, w.saturating_sub(m), m, h.saturating_sub(m));
        if x_min >= x_max || y_min >= y_max {
            return Vec::new();
        }
        let mut out = Vec::new();
        // Track the projection's own domain boundary (horizon / outer meridians), not the ±85.05°
        // Web Mercator cutoff of a projection without polar caps.
        // On a sphere the orthographic domain is a disk. Rotation preserves the cell's
        // half-diagonal. The larger axis scale bounds it in CRS units, even for a
        // non-square pixel. Leave a guard for rounding at the horizon.
        let horizon = sphere.filter(|_| self.perspective.is_none()).map(|(r, [lon, lat])| {
            let [l, b, right, t] = self.bbox;
            let dx = (right - l).abs() / self.full_size[0] as f64;
            let dy = (t - b).abs() / self.full_size[1] as f64;
            let guard = self.bbox.iter().fold(r, |m, v| m.max(v.abs())) * 1e-10;
            let pad = GRID as f64 * std::f64::consts::FRAC_1_SQRT_2 * dx.max(dy) + guard;
            (self.proj.forward(lon, lat), (r - pad).max(0.0).powi(2), (r + pad).powi(2))
        });
        let in_dom = |fx: f64, fy: f64| self.on_projection(fx, fy);
        let has_map = |fx: f64, fy: f64| self.lnglat(fx, fy).is_some();
        let j_start = (y_min + o) / GRID;
        let j_end = (y_max + o).div_ceil(GRID);
        let i_start = (x_min + o) / GRID;
        let i_end = (x_max + o).div_ceil(GRID);
        let mut corners = [false; (GRID + 1) * (GRID + 1)];
        for j in j_start..j_end {
            let cy0 = j * GRID;
            let py0 = cy0.saturating_sub(o).max(y_min);
            let py1 = (cy0 + GRID).saturating_sub(o).min(y_max);
            if py0 >= py1 {
                continue;
            }
            for i in i_start..i_end {
                let cx0 = i * GRID;
                let px0 = cx0.saturating_sub(o).max(x_min);
                let px1 = (cx0 + GRID).saturating_sub(o).min(x_max);
                if px0 >= px1 {
                    continue;
                }
                if let Some(([ox, oy], inner, outer)) = horizon {
                    let [x, y] = self.pixel_crs((cx0 + GRID / 2) as f64, (cy0 + GRID / 2) as f64);
                    let d2 = (x - ox).powi(2) + (y - oy).powi(2);
                    if d2 < inner || d2 > outer {
                        continue;
                    }
                }
                // Fast skip for cells strictly inside or outside (4 corners, 4 edge midpoints, and center agree).
                let k = j * self.cols + i;
                let [a, b, c, d] =
                    [self.nodes[k], self.nodes[k + 1], self.nodes[k + self.cols], self.nodes[k + self.cols + 1]];
                let finite = [a, b, c, d].iter().filter(|p| p[0].is_finite()).count();
                if finite % 4 == 0 {
                    let [x0f, y0f] = [cx0 as f64, cy0 as f64];
                    let [xmf, ymf] = [x0f + GRID as f64 * 0.5, y0f + GRID as f64 * 0.5];
                    let [x1f, y1f] = [x0f + GRID as f64, y0f + GRID as f64];
                    let uniform = |inside: bool| {
                        [(xmf, ymf), (xmf, y0f), (xmf, y1f), (x0f, ymf), (x1f, ymf)]
                            .iter()
                            .all(|&(x, y)| in_dom(x, y) == inside)
                    };
                    // Mesh nodes past the Mercator cutoff are NaN inside the domain too: test the corners themselves.
                    let empty = || {
                        uniform(false)
                            && ![(x0f, y0f), (x1f, y0f), (x0f, y1f), (x1f, y1f)].iter().any(|&(x, y)| in_dom(x, y))
                    };
                    if if finite == 4 { uniform(true) } else { empty() } {
                        continue;
                    }
                }
                // Populate pixel-corner grid for this cell's inner sub-rectangle.
                let cw = px1 - px0 + 1;
                let ch = py1 - py0 + 1;
                for dy in 0..ch {
                    let fy = (py0 + dy + o) as f64;
                    for dx in 0..cw {
                        corners[dy * cw + dx] = in_dom((px0 + dx + o) as f64, fy);
                    }
                }
                for y in py0..py1 {
                    let dy = y - py0;
                    let fy = (y + o) as f64;
                    for x in px0..px1 {
                        let dx = x - px0;
                        let fx = (x + o) as f64;
                        let c00 = corners[dy * cw + dx];
                        let c10 = corners[dy * cw + dx + 1];
                        let c01 = corners[(dy + 1) * cw + dx];
                        let c11 = corners[(dy + 1) * cw + dx + 1];
                        let center_inside = in_dom(fx + 0.5, fy + 0.5);
                        if c00 == center_inside && c10 == center_inside && c01 == center_inside && c11 == center_inside
                        {
                            continue;
                        }
                        // 4×4 stratified subpixel coverage.
                        let mut inside = 0u8;
                        for sy in 0..4 {
                            let py = fy + (sy as f64 + 0.5) * 0.25;
                            for sx in 0..4 {
                                if in_dom(fx + (sx as f64 + 0.5) * 0.25, py) {
                                    inside += 1;
                                }
                            }
                        }
                        if (inside == 0 && !center_inside) || (inside == 16 && center_inside) {
                            continue;
                        }
                        let neighbor = if !center_inside {
                            const DIRS: [(isize, isize); 8] =
                                [(-1, 0), (1, 0), (0, -1), (0, 1), (-1, -1), (1, -1), (-1, 1), (1, 1)];
                            DIRS.iter().find_map(|&(ox, oy)| {
                                let nx = x as isize + ox;
                                let ny = y as isize + oy;
                                if nx < x_min as isize
                                    || nx >= x_max as isize
                                    || ny < y_min as isize
                                    || ny >= y_max as isize
                                {
                                    return None;
                                }
                                let (nx, ny) = (nx as usize, ny as usize);
                                has_map((nx + o) as f64 + 0.5, (ny + o) as f64 + 0.5).then_some(ny * w + nx)
                            })
                        } else {
                            None
                        };
                        out.push(BoundaryPixel { idx: y * w + x, neighbor, cov16: inside, center_inside });
                    }
                }
            }
        }
        out
    }

    /// Conflation-free subpixel anti-aliasing along non-globe projection domain boundaries.
    /// No-op for globe projections and full-coverage views (`all_valid == true`).
    pub(crate) fn apply_boundary_aa(&self, target: &mut Target) {
        let drawn = target.clip[1] * target.w..target.clip[3] * target.w;
        let held = |i: &usize| drawn.contains(i);
        let pixels = self.boundary_pixels();
        if pixels.is_empty() {
            return;
        }
        // Snapshot pre-scaled neighbor colors before mutating any `center_inside` boundary pixel.
        let saved: Vec<[u8; 4]> =
            pixels.iter().map(|bp| bp.neighbor.filter(held).map_or([0; 4], |ni| target.px[ni])).collect();
        for (bp, bg_u8) in pixels.iter().zip(saved).filter(|(bp, _)| drawn.contains(&bp.idx)) {
            let cov = bp.cov16 as f32 * (1.0 / 16.0);
            if bp.center_inside {
                let p = target.px[bp.idx];
                if p[3] != 0 {
                    target.px[bp.idx] = p.map(|c| (c as f32 * cov).round() as u8);
                }
            } else {
                let fg_u8 = target.px[bp.idx];
                let fg = fg_u8.map(|c| c as f32 * (1.0 / 255.0));
                let bg = bg_u8.map(|c| c as f32 * (1.0 / 255.0));
                // Preserve material opacity on translucent layers that span both sides of the
                // horizon (e.g. a 50%-opaque heatmap or fill) while still capping overhangs
                // and borrowing uncovered surface color from the inward neighbor.
                let max_a = fg[3].max(bg[3]) * cov;
                if fg[3] > max_a {
                    let s = max_a / fg[3];
                    target.px[bp.idx] = fg.map(|c| (c * s * 255.0).round().clamp(0.0, 255.0) as u8);
                } else if fg[3] < max_a && bg[3] > 0.0 {
                    let s = (max_a - fg[3]) / bg[3];
                    target.px[bp.idx] =
                        std::array::from_fn(|k| ((fg[k] + bg[k] * s) * 255.0).round().clamp(0.0, 255.0) as u8);
                }
            }
        }
    }
}
