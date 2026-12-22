//! Fill coverage in output pixels. Flat views keep the original rings and
//! warped views keep the outlines or clipped triangles used by the rasterizer.

use super::{Bounds, BucketFeature, FeatureIndex, Shape, TileFeatures};
use crate::render::raster::Mask;

type Point = [f64; 2];
type Edge = [Point; 2];

#[derive(Default)]
pub(super) struct Fills {
    edges: Vec<Edge>,
    masks: Vec<Mask>,
}

pub(super) struct Polygon {
    pub(super) bounds: Bounds,
    edges: std::ops::Range<usize>,
    mask: usize,
}

fn overlaps(a: Bounds, b: Bounds) -> bool {
    a[0] <= b[2] && a[1] <= b[3] && b[0] <= a[2] && b[1] <= a[3]
}

impl FeatureIndex {
    pub(crate) fn begin_fill_tile(&mut self, mask: &Mask) {
        self.fills.masks.push(mask.clone());
    }

    pub(crate) fn fill_rings(&mut self, mut screen: &[Point], lengths: &[usize]) {
        let start = self.fills.edges.len();
        for &len in lengths {
            let (ring, rest) = screen.split_at(len);
            screen = rest;
            if len >= 3 {
                self.fills.edges.extend(ring.iter().zip(ring.iter().cycle().skip(1)).map(|(&a, &b)| [a, b]));
            }
        }
        self.end_polygon(start);
    }

    pub(crate) fn fill_boundary(&mut self, screen: &[Point], edges: &[[u32; 2]]) {
        let start = self.fills.edges.len();
        self.fills.edges.extend(edges.iter().map(|&[a, b]| [screen[a as usize], screen[b as usize]]));
        self.end_polygon(start);
    }

    pub(crate) fn fill_triangle(&mut self, [a, b, c]: [Point; 3]) {
        let start = self.fills.edges.len();
        self.fills.edges.extend([[a, b], [b, c], [c, a]]);
        self.end_polygon(start);
    }

    fn end_polygon(&mut self, start: usize) {
        let edges = &mut self.fills.edges;
        let mut bounds = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        for &[x, y] in edges[start..].iter().flatten() {
            if !x.is_finite() || !y.is_finite() {
                edges.truncate(start);
                return;
            }
            bounds = [bounds[0].min(x), bounds[1].min(y), bounds[2].max(x), bounds[3].max(y)];
        }
        if bounds[0] >= bounds[2] || bounds[1] >= bounds[3] || !overlaps(bounds, self.clip) {
            edges.truncate(start);
            return;
        }
        self.shapes.push(Shape::Fill(Polygon { bounds, edges: start..edges.len(), mask: self.fills.masks.len() - 1 }));
    }

    pub(crate) fn finish_fill(&mut self, tile: &TileFeatures, f: &BucketFeature) {
        if self.records.last().map_or(0, |r| r.shapes.end) == self.shapes.len() {
            return;
        }
        // Fill buckets are cached. Keep their original, untranslated tile geometry
        // for spatial filters and GeoJSON even when drawing used rounded corners.
        let mut owned = f.clone();
        if owned.feature.geometry().is_none() {
            owned.geometry = tile.scaled_geometry(f.index);
        }
        self.finish_feature(tile, &mut owned);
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
            .any(|(&p, &q)| edges.iter().any(|&[a, b]| ccw(p, a, b) != ccw(q, a, b) && ccw(p, q, a) != ccw(p, q, b)))
}

impl Polygon {
    pub(super) fn intersects(&self, index: &FeatureIndex, query: Bounds) -> bool {
        if !overlaps(self.bounds, query) {
            return false;
        }
        let mask = &index.fills.masks[self.mask];
        let edges = &index.fills.edges[self.edges.clone()];
        let within = |[x0, y0, x1, y1]: [usize; 4]| {
            let l = query[0].max(x0 as f64);
            let t = query[1].max(y0 as f64);
            let r = query[2].min((x1 as f64).next_down());
            let b = query[3].min((y1 as f64).next_down());
            l <= r && t <= b && intersects(edges, [l, t, r, b])
        };
        let clip = index.clip.map(|n| n as usize);
        if let Some(rect) = mask.rectangle_clip(clip) {
            return within(rect);
        }
        // On rotated views, globes or partially covered parents, the tile's
        // stencil can own only part of the query. Test its horizontal spans.
        let x0 = query[0].max(self.bounds[0]) as usize;
        let y0 = query[1].max(self.bounds[1]) as usize;
        let x1 = clip[2].min(query[2].min(self.bounds[2]) as usize + 1);
        let y1 = clip[3].min(query[3].min(self.bounds[3]) as usize + 1);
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
