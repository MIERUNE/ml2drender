//! Shared tile lookup and world-coordinate finite differences for direct projected/globe sampling
//! (used by tiled rasters, hillshade and color-relief layers).

use crate::{hash::HashMap, tile::TileId};

#[inline(always)]
pub(super) fn wrap_unit(x: f64) -> f64 {
    if (0.0..1.0).contains(&x) { x } else { x - x.floor() }
}

/// Convert a Mercator world point to unit `[0, 1)` coordinates, clamping `y` inside the Mercator
/// domain on a globe and rejecting off-domain points otherwise.
#[inline(always)]
pub(super) fn world_unit(p: [f64; 2], globe: bool) -> Option<(f64, f64)> {
    if !(p[0].is_finite() && p[1].is_finite()) {
        return None;
    }
    let my = if globe {
        p[1].clamp(0.0, 1.0 - 1e-12)
    } else if (0.0..1.0).contains(&p[1]) {
        p[1]
    } else {
        return None;
    };
    Some((wrap_unit(p[0]), my))
}

/// Shortest signed difference `b - a` in unit Mercator coordinates across the antimeridian.
#[inline(always)]
pub(super) fn world_diff(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    let mut dx = b[0] - a[0];
    if dx > 0.5 {
        dx -= 1.0;
    } else if dx < -0.5 {
        dx += 1.0;
    }
    [dx, b[1] - a[1]]
}

#[inline(always)]
fn smaller(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    if a[0] * a[0] + a[1] * a[1] <= b[0] * b[0] + b[1] * b[1] { a } else { b }
}

/// One-sided minimum-length finite differences `(dm/dx, dm/dy)` around `curr[col]`.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub(super) fn finite_diff_xy(
    row: usize,
    col: usize,
    inner_w: usize,
    p: [f64; 2],
    prev: &[[f64; 2]],
    curr: &[[f64; 2]],
    next: &[[f64; 2]],
    has_next: bool,
) -> ([f64; 2], [f64; 2]) {
    let dm_dx = match (col > 0 && curr[col - 1][0].is_finite(), col + 1 < inner_w && curr[col + 1][0].is_finite()) {
        (true, true) => smaller(world_diff(curr[col - 1], p), world_diff(p, curr[col + 1])),
        (false, true) => world_diff(p, curr[col + 1]),
        (true, false) => world_diff(curr[col - 1], p),
        (false, false) => [0.0, 0.0],
    };
    let dm_dy = match (row > 0 && prev[col][0].is_finite(), has_next && next[col][0].is_finite()) {
        (true, true) => smaller(world_diff(prev[col], p), world_diff(p, next[col])),
        (false, true) => world_diff(p, next[col]),
        (true, false) => world_diff(prev[col], p),
        (false, false) => [0.0, 0.0],
    };
    (dm_dx, dm_dy)
}

/// Inner pixel dimensions `(inner_w, inner_h, margin)` of a `Warp`, or `None` when empty.
#[inline(always)]
pub(super) fn inner_dims(warp: &crate::reproject::Warp) -> Option<(usize, usize, usize)> {
    let ([w, h], m) = (warp.size, warp.margin);
    let inner_w = w.saturating_sub(2 * m);
    let inner_h = h.saturating_sub(2 * m);
    (inner_w > 0 && inner_h > 0).then_some((inner_w, inner_h, m))
}

/// Zoom-descending tile index for direct per-pixel sampling.
pub(super) struct DirectTiles<T> {
    pub(super) zooms: Vec<u8>,
    pub(super) single_zoom: Option<u8>,
    pub(super) by_id: HashMap<(u8, u32, u32), T>,
}

impl<T: Copy> DirectTiles<T> {
    pub(super) fn build<S>(tiles: &[(TileId, S)], mut value: impl FnMut(&S) -> T) -> Self {
        let mut zooms: Vec<u8> = tiles.iter().map(|(id, _)| id.z).collect();
        crate::sort_cold_by(&mut zooms, |a, b| b.cmp(a));
        zooms.dedup();
        let single_zoom = (zooms.len() == 1).then_some(zooms[0]);
        let mut by_id: HashMap<(u8, u32, u32), T> = HashMap::default();
        for (id, item) in tiles {
            by_id.insert((id.z, id.x, id.y), value(item));
        }
        Self { zooms, single_zoom, by_id }
    }
}

pub(super) struct TileHit<V> {
    pub(super) z: u8,
    pub(super) scale: f64,
    pub(super) fx: f64,
    pub(super) fy: f64,
    pub(super) tx: u32,
    pub(super) ty: u32,
    pub(super) value: V,
}

impl<V> TileHit<V> {
    #[inline(always)]
    pub(super) fn uv(&self) -> (f32, f32) {
        ((self.fx - self.tx as f64).clamp(0.0, 1.0) as f32, (self.fy - self.ty as f64).clamp(0.0, 1.0) as f32)
    }
}

/// One-entry tile lookup cache reused across consecutive pixels of a scanline.
pub(super) struct TileCursor<V> {
    last: Option<(u8, u32, u32, V)>,
}

impl<V: Copy> TileCursor<V> {
    #[inline(always)]
    pub(super) const fn new() -> Self {
        Self { last: None }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[inline(always)]
    pub(super) fn last(&self) -> Option<(u8, u32, u32, V)> {
        self.last
    }

    #[inline(always)]
    fn resolve_zoom<T: Copy>(
        &mut self,
        grid: &DirectTiles<T>,
        z: u8,
        mx: f64,
        my: f64,
        load: impl FnOnce(u8, T) -> V,
    ) -> Option<TileHit<V>> {
        let n = 1u32 << z;
        let mask = n - 1;
        let scale = n as f64;
        let fx = mx * scale;
        let fy = my * scale;
        let tx = (fx as u32) & mask;
        let ty = (fy as u32).min(mask);
        let value = match self.last {
            Some((lz, lx, ly, v)) if lz == z && lx == tx && ly == ty => v,
            _ => {
                let raw = grid.by_id.get(&(z, tx, ty)).copied()?;
                let v = load(z, raw);
                self.last = Some((z, tx, ty, v));
                v
            }
        };
        Some(TileHit { z, scale, fx, fy, tx, ty, value })
    }

    #[inline(always)]
    pub(super) fn resolve<T: Copy>(
        &mut self,
        grid: &DirectTiles<T>,
        mx: f64,
        my: f64,
        mut load: impl FnMut(u8, T) -> V,
    ) -> Option<TileHit<V>> {
        if let Some(z) = grid.single_zoom {
            self.resolve_zoom(grid, z, mx, my, load)
        } else {
            grid.zooms.iter().find_map(|&z| self.resolve_zoom(grid, z, mx, my, &mut load))
        }
    }
}
