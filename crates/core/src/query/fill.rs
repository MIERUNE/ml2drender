//! Fill coverage in output pixels. Flat views keep the original rings and
//! warped views keep the outlines or clipped triangles used by the rasterizer.

use super::{Bounds, FeatureIndex, LayerIndex, Point, Shape, tile::overlaps};

type Edge = [Point; 2];

pub(super) struct Polygon {
    pub(super) bounds: Bounds,
    edges: std::ops::Range<usize>,
    mask: usize,
}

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
        layer.end_polygon(start, clip);
    }

    pub(crate) fn fill_boundary(&mut self, screen: &[Point], edges: &[[u32; 2]]) {
        let clip = self.clip;
        let layer = self.active();
        let start = layer.edges.len();
        layer.edges.extend(edges.iter().map(|&[a, b]| [screen[a as usize], screen[b as usize]]));
        layer.end_polygon(start, clip);
    }

    pub(crate) fn fill_triangle(&mut self, [a, b, c]: [Point; 3]) {
        let clip = self.clip;
        let layer = self.active();
        let start = layer.edges.len();
        layer.edges.extend([[a, b], [b, c], [c, a]]);
        layer.end_polygon(start, clip);
    }
}

impl LayerIndex {
    fn end_polygon(&mut self, start: usize, clip: Bounds) {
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
        self.shapes.push(Shape::Fill(Polygon { bounds, edges: start..edges.len(), mask: self.masks.len() - 1 }));
    }
}

// Crossings use a half-open ray so that a shared vertex is counted only once.
// Applying the same parity test to all rings subtracts holes.
fn contains(edges: &[Edge], [x, y]: Point) -> bool {
    let mut inside = false;
    for &[[ax, ay], [bx, by]] in edges {
        if (ay > y) != (by > y) && x < ax + (y - ay) * (bx - ax) / (by - ay) {
            inside = !inside;
        }
    }
    inside
}

fn ccw(a: Point, b: Point, c: Point) -> bool {
    (c[1] - a[1]) * (b[0] - a[0]) > (b[1] - a[1]) * (c[0] - a[0])
}

pub(super) fn crosses(p: Point, q: Point, a: Point, b: Point) -> bool {
    ccw(p, a, b) != ccw(q, a, b) && ccw(p, q, a) != ccw(p, q, b)
}

fn intersects(edges: &[Edge], [l, t, r, b]: Bounds) -> bool {
    if l == r && t == b {
        return contains(edges, [l, t]);
    }
    let corners = [[l, t], [r, t], [r, b], [l, b]];
    // A box can enclose a polygon, lie inside it, or cross it with no
    // vertices of either shape in the other.
    edges.iter().any(|&[[x, y], _]| l <= x && x < r && t <= y && y < b)
        || corners.iter().any(|&p| contains(edges, p))
        || corners
            .iter()
            .zip(corners.iter().cycle().skip(1))
            .any(|(&p, &q)| edges.iter().any(|&[a, b]| crosses(p, q, a, b)))
}

impl Polygon {
    pub(super) fn intersects(&self, layer: &LayerIndex, clip: Bounds, query: Bounds) -> bool {
        let edges = &layer.edges[self.edges.clone()];
        layer.intersects_tile(self.mask, clip, self.bounds, query, |rect| intersects(edges, rect))
    }
}
