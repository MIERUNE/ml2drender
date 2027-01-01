//! Store projected paths in the shared feature index, splitting at projection breaks.
use super::{Bounds, FeatureIndex, LayerIndex, Point, Shape, tile::overlaps};

pub(super) struct Line {
    pub(super) bounds: Bounds,
    points: std::ops::Range<usize>,
    radius: f64,
    mask: usize,
}

impl FeatureIndex {
    /// A break in the projection must never create a segment across the map.
    pub(crate) fn line_path(&mut self, points: impl Iterator<Item = Option<Point>>, radius: f64) {
        if !radius.is_finite() || radius <= 0. {
            return;
        }
        let clip = self.clip;
        let layer = self.active();
        let empty = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        let mut bounds = empty;
        let mut start = layer.line_points.len();
        for point in points.chain([None]) {
            if let Some([x, y]) = point
                && x.is_finite()
                && y.is_finite()
            {
                bounds = [bounds[0].min(x), bounds[1].min(y), bounds[2].max(x), bounds[3].max(y)];
                layer.line_points.push([x, y]);
                continue;
            }
            let [l, t, r, b] = bounds;
            let bounds_px = [l - radius, t - radius, r + radius, b + radius];
            let end = layer.line_points.len();
            if end - start >= 2 && overlaps(bounds_px, clip) {
                layer.shapes.push(Shape::Line(Line {
                    bounds: bounds_px,
                    points: start..end,
                    radius,
                    mask: layer.masks.len() - 1,
                }));
                start = end;
            } else {
                layer.line_points.truncate(start);
            }
            bounds = empty;
        }
    }
}

impl Line {
    pub(super) fn intersects(&self, layer: &LayerIndex, clip: Bounds, query: Bounds) -> bool {
        let points = &layer.line_points[self.points.clone()];
        layer.intersects_tile(self.mask, clip, self.bounds, query, |rect| {
            points.windows(2).any(|pair| crate::render::line::intersects(pair[0], pair[1], self.radius, rect))
        })
    }
}
