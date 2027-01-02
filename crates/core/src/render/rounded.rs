//! MapLibre GL JS round_polygon_corners.ts, for 2D fills.
use super::EXTENT;
use crate::{expression::js::round, tile::TileId};
use std::f64::consts::{FRAC_PI_6, TAU};

type Point = [f64; 2];

pub(super) fn tile_units(meters: f64, tile: TileId) -> f64 {
    let n = 2f64.powi(tile.z.into());
    let latitude = crate::tile::mercator_lat((tile.y as f64 + 0.5) / n);
    meters * (n * EXTENT) / (TAU * 6_371_008.8 * latitude.to_radians().cos())
}

// Axis-aligned cuts in the tile buffer must meet the adjacent tile unchanged.
fn boundary(a: Point, b: Point) -> bool {
    (0..2).any(|i| a[i] == b[i] && !(0.0..=EXTENT).contains(&a[i]))
}

pub(super) fn ring(points: &[Point], distance: f64, out: &mut Vec<Point>) {
    out.clear();
    let closed = points.first() == points.last() && !points.is_empty();
    let n = points.len() - usize::from(closed);
    if n < 3 {
        out.extend_from_slice(points);
        return;
    }
    let mut prev = points[n - 1];
    let mut cut = boundary(prev, points[0]);
    for i in 0..n {
        let p = points[i];
        let next = points[(i + 1) % n];
        let next_cut = boundary(p, next);
        if cut || next_cut {
            out.push(p);
        } else {
            corner(out, prev, p, next, distance);
        }
        prev = p;
        cut = next_cut;
    }
    // Snap before triangulation so collapsed arcs cannot create spikes.
    for p in out.iter_mut() {
        *p = p.map(round);
    }
    out.dedup();
    if out.len() > 1 && out.first() == out.last() {
        out.pop();
    }
    if out.len() < 3 {
        out.clear();
        out.extend_from_slice(points);
    } else if closed {
        out.push(out[0]);
    }
}

fn corner(out: &mut Vec<Point>, prev: Point, p: Point, next: Point, distance: f64) {
    let sub = |a: Point, b: Point| [a[0] - b[0], a[1] - b[1]];
    let dot = |a: Point, b: Point| a[0] * b[0] + a[1] * b[1];
    let a = sub(prev, p);
    let b = sub(next, p);
    let (la, lb) = (dot(a, a).sqrt(), dot(b, b).sqrt());
    if la.min(lb) < 1e-6 {
        out.push(p);
        return;
    }
    let a = a.map(|x| x / la);
    let b = b.map(|x| x / lb);
    let cosine = dot(a, b);
    if cosine.abs() > 5f64.to_radians().cos() {
        out.push(p);
        return;
    }
    // The distance is measured along the edges, not the radius of the arc.
    let d = distance.min(0.2 * la.min(lb));
    let bisector = [a[0] + b[0], a[1] + b[1]];
    let scale = d / ((1.0 + cosine) * 0.5).sqrt() / dot(bisector, bisector).sqrt();
    let center = bisector.map(|x| x * scale);
    let start = sub(a.map(|x| x * d), center);
    let end = sub(b.map(|x| x * d), center);
    let sweep = (start[0] * end[1] - start[1] * end[0]).atan2(dot(start, end));
    let segments = ((sweep.abs() / FRAC_PI_6 - 1e-6).ceil() as usize).max(2);
    for i in 0..=segments {
        let (sin, cos) = (sweep * (i as f64 / segments as f64)).sin_cos();
        out.push([
            p[0] + center[0] + start[0] * cos - start[1] * sin,
            p[1] + center[1] + start[0] * sin + start[1] * cos,
        ]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn square_matches_gl_js_at_tile_center_and_limits_tangent_distance() {
        let square = [[0., 0.], [10., 0.], [10., 10.], [0., 10.], [0., 0.]];
        let tile = TileId { z: 10, x: 500, y: 300 };
        let mut out = Vec::new();
        ring(&square, tile_units(0.1, tile), &mut out);
        assert_eq!(out, square);
        ring(&square, tile_units(2., tile), &mut out);
        assert_eq!(
            out,
            [
                [0, 1],
                [0, 0],
                [1, 0],
                [9, 0],
                [10, 0],
                [10, 1],
                [10, 9],
                [10, 10],
                [9, 10],
                [1, 10],
                [0, 10],
                [0, 9],
                [0, 1]
            ]
            .map(|p| p.map(f64::from))
        );
        ring(&square, tile_units(1000., tile), &mut out);
        assert_eq!(
            out,
            [
                [0, 2],
                [0, 1],
                [1, 0],
                [2, 0],
                [8, 0],
                [9, 0],
                [10, 1],
                [10, 2],
                [10, 8],
                [10, 9],
                [9, 10],
                [8, 10],
                [2, 10],
                [1, 10],
                [0, 9],
                [0, 8],
                [0, 2]
            ]
            .map(|p| p.map(f64::from))
        );
    }

    #[test]
    fn open_ring_keeps_both_ends_of_clip_edge_sharp() {
        let points = [[1000., -100.], [3000., -100.], [3000., 4000.], [1000., 4000.]];
        let mut out = Vec::new();
        ring(&points, 50., &mut out);
        assert_eq!(&out[..2], &points[..2]);
        assert_eq!(out[2], [3000., 3950.]);
        assert_eq!(out.last(), Some(&[1000., 3950.]));
        assert!(out.array_windows().all(|[a, b]| a != b));
    }
}
