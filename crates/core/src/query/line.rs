//! Store projected paths in the shared feature index, splitting at projection breaks.
use super::{Bounds, FeatureIndex, LayerIndex, Point, Shape, tile::overlaps};

pub(super) struct Line {
    pub(super) bounds: Bounds,
    points: std::ops::Range<usize>,
    radius: f64,
    mask: usize,
}

/// The camera of a tilted flat map. Its lines are as wide as on the map, and so thinner in the distance.
#[derive(Clone, Copy)]
pub(crate) struct Plane {
    /// The middle of the output.
    pub(crate) center: Point,
    /// Its distance from the camera.
    pub(crate) focal: f64,
    /// The sine and cosine of the pitch.
    pub(crate) pitch: [f64; 2],
}

impl Plane {
    /// Where a point of the output is without the pitch.
    fn untilted(&self, [x, y]: Point) -> Point {
        let [u, v] = [x - self.center[0], y - self.center[1]];
        let [sin, cos] = self.pitch;
        let part = 1. / (1. + v * sin / cos / self.focal);
        [u * part, v * part / cos]
    }

    /// How much larger the map is at most than without the pitch.
    fn most(&self) -> f64 {
        1. + self.center[1] * self.pitch[0] / self.pitch[1] / self.focal
    }
}

impl FeatureIndex {
    /// Take the following lines of the layer for those of a tilted map.
    pub(crate) fn line_plane(&mut self, plane: Option<Plane>) {
        self.active().plane = plane;
    }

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
            let reach = radius * layer.plane.map_or(1., |plane| plane.most());
            let bounds_px = [l - reach, t - reach, r + reach, b + reach];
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
            if let Some(plane) = layer.plane
                && rect[0] == rect[2]
                && rect[1] == rect[3]
            {
                let [x, y] = plane.untilted([rect[0], rect[1]]);
                let near = |pair: &[Point]| {
                    crate::render::line::intersects(
                        plane.untilted(pair[0]),
                        plane.untilted(pair[1]),
                        self.radius,
                        [x, y, x, y],
                    )
                };
                return points.windows(2).any(near);
            }
            points.windows(2).any(|pair| crate::render::line::intersects(pair[0], pair[1], self.radius, rect))
        })
    }
}
