//! Tile ownership and original geometry shared by line and fill queries.
use super::{Bounds, BucketFeature, FeatureIndex, TileFeatures};
use crate::render::raster::Mask;

pub(super) fn overlaps(a: Bounds, b: Bounds) -> bool {
    a[0] <= b[2] && a[1] <= b[3] && b[0] <= a[2] && b[1] <= a[3]
}

impl FeatureIndex {
    pub(crate) fn begin_tile(&mut self, mask: &Mask) {
        self.masks.push(mask.clone());
    }

    pub(crate) fn finish_cached_feature(&mut self, tile: &TileFeatures, f: &BucketFeature) {
        if self.records.last().map_or(0, |r| r.shapes.end) == self.shapes.len() {
            return;
        }
        // Filters and GeoJSON use the original tile geometry, before paint offsets or rounding.
        let mut owned = f.clone();
        if owned.feature.geometry().is_none() {
            owned.geometry = tile.scaled_geometry(f.index);
        }
        self.finish_feature(tile, &mut owned);
    }

    pub(super) fn intersects_tile(
        &self,
        mask: usize,
        bounds: Bounds,
        query: Bounds,
        test: impl Fn(Bounds) -> bool,
    ) -> bool {
        if !overlaps(bounds, query) {
            return false;
        }
        let mask = &self.masks[mask];
        let within = |[x0, y0, x1, y1]: [usize; 4]| {
            let l = query[0].max(x0 as f64);
            let t = query[1].max(y0 as f64);
            let r = query[2].min((x1 as f64).next_down());
            let b = query[3].min((y1 as f64).next_down());
            l <= r && t <= b && test([l, t, r, b])
        };
        let clip = self.clip.map(|n| n as usize);
        if let Some(rect) = mask.rectangle_clip(clip) {
            return within(rect);
        }
        // On rotated views, globes or partially covered parents, the tile's
        // stencil can own only part of the query. Test its horizontal spans.
        let x0 = query[0].max(bounds[0]) as usize;
        let y0 = query[1].max(bounds[1]) as usize;
        let x1 = clip[2].min(query[2].min(bounds[2]) as usize + 1);
        let y1 = clip[3].min(query[3].min(bounds[3]) as usize + 1);
        for y in y0..y1 {
            if let Some(row) = mask.clip_run(y, x0, x1) {
                if !row.is_empty() && within([row.start, y, row.end, y + 1]) {
                    return true;
                }
            } else {
                let mut x = x0;
                while x < x1 {
                    while x < x1 && !mask.get(x, y) {
                        x += 1;
                    }
                    let start = x;
                    while x < x1 && mask.get(x, y) {
                        x += 1;
                    }
                    if start < x && within([start, y, x, y + 1]) {
                        return true;
                    }
                }
            }
        }
        false
    }
}
