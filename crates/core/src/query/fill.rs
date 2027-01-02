//! Store fill rings, boundaries and triangles in the shared feature index.

use super::{Bounds, FeatureIndex, LayerIndex, Point, Shape, tile::overlaps};

pub(super) struct Polygon {
    pub(super) bounds: Bounds,
    edges: std::ops::Range<usize>,
    mask: usize,
    /// Whether it is one of the triangles of an area.
    part: bool,
}

/// How close to the edge of a triangle a point still hits it, in output pixels. Rounding can leave a gap between two
/// triangles that share an edge.
const SEAM: f64 = 0.05;

impl FeatureIndex {
    pub(crate) fn fill_rings(&mut self, mut screen: &[Point], lengths: &[usize]) {
        let clip = self.clip;
        let layer = self.active();
        let start = layer.edges.len();
        for &len in lengths {
            let (ring, rest) = screen.split_at(len);
            screen = rest;
            if len >= 3 {
                layer.edges.extend(ring.iter().zip(ring.iter().cycle().skip(1)).map(|(&a, &b)| [a, b]));
            }
        }
        layer.end_polygon(start, clip, false);
    }

    pub(crate) fn fill_boundary(&mut self, screen: &[Point], edges: &[[u32; 2]]) {
        let clip = self.clip;
        let layer = self.active();
        let start = layer.edges.len();
        layer.edges.extend(edges.iter().map(|&[a, b]| [screen[a as usize], screen[b as usize]]));
        layer.end_polygon(start, clip, false);
    }

    pub(crate) fn fill_triangle(&mut self, [a, b, c]: [Point; 3]) {
        let clip = self.clip;
        let layer = self.active();
        let start = layer.edges.len();
        layer.edges.extend([[a, b], [b, c], [c, a]]);
        layer.end_polygon(start, clip, true);
    }
}

impl LayerIndex {
    fn end_polygon(&mut self, start: usize, clip: Bounds, part: bool) {
        let edges = &mut self.edges;
        let mut bounds = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        for &[x, y] in edges[start..].iter().flatten() {
            if !x.is_finite() || !y.is_finite() {
                edges.truncate(start);
                return;
            }
            bounds = [bounds[0].min(x), bounds[1].min(y), bounds[2].max(x), bounds[3].max(y)];
        }
        if bounds[0] >= bounds[2] || bounds[1] >= bounds[3] || !overlaps(bounds, clip) {
            edges.truncate(start);
            return;
        }
        self.shapes.push(Shape::Fill(Polygon { bounds, edges: start..edges.len(), mask: self.masks.len() - 1, part }));
    }
}

impl Polygon {
    pub(super) fn intersects(&self, layer: &LayerIndex, clip: Bounds, query: Bounds) -> bool {
        let edges = &layer.edges[self.edges.clone()];
        layer.intersects_tile(self.mask, clip, self.bounds, query, |rect| {
            crate::render::fill::intersects(edges, rect)
                || self.part && edges.iter().any(|&[a, b]| crate::render::line::intersects(a, b, SEAM, rect))
        })
    }
}
