//! Projected (PROJJSON) warped-tile path drawing and tile-edge-anchored dash spacing.

use super::LineGeom;
use super::tessellate::P;
use crate::render::raster::{self, Target};
use crate::render::{BENT_MIN, EXTENT, bent, line_segment};

/// How far a thin line may move when a projected view leaves out some of its points. World views
/// have many segments per pixel, and each costs a join and a few rows.
const SIMPLIFY_PX: f64 = 0.05;

/// A tile in a PROJJSON view, for `PathPainter`.
pub(super) struct WarpedTile<'a> {
    warp: &'a crate::reproject::Warp,
    /// Mercator (world = 1) of the tile's corner, and its size.
    origin: P,
    size: f64,
    /// Whether this is the copy of the tile on the map, the same for every camera.
    pub(super) cacheable: bool,
    /// `Warp::world_range`.
    range: Option<[f64; 2]>,
}

impl<'a> WarpedTile<'a> {
    pub(super) fn new(warp: &'a crate::reproject::Warp, tile: &crate::tile::RenderTile) -> Self {
        let size = 1.0 / (1u64 << tile.canonical.z) as f64;
        let (x, y) = (tile.canonical.x as f64, tile.canonical.y as f64);
        Self {
            warp,
            origin: [x * size + tile.wrap as f64, y * size],
            size: size / EXTENT,
            cacheable: tile.wrap as f64 == warp.tile_wrap(tile),
            range: warp.world_range(tile),
        }
    }

    pub(super) fn to_crs(&self, p: P) -> P {
        self.warp.world_to_crs([self.origin[0] + p[0] * self.size, self.origin[1] + p[1] * self.size])
    }

    /// Draw feature `i` of a bucket, leaving out what the triangle strip leaves out: segments to
    /// points off the map, and those across a singularity of the projection (`bent`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_feature(
        &self,
        painter: &line_segment::PathPainter,
        target: &mut Target,
        mask: Option<&raster::Mask>,
        geom: &LineGeom,
        i: usize,
        path: &mut Vec<(P, P)>,
        scratch: &mut line_segment::Scratch,
    ) {
        let cache = self.cacheable;
        let screen = |p: P, crs: Option<P>| (p, self.warp.crs_to_screen(crs.unwrap_or_else(|| self.to_crs(p))));
        match geom {
            LineGeom::Raw(raw) => {
                let fl = raw.lines[i];
                let crs = cache.then(|| raw.points.crs(|p| self.to_crs(p)));
                for range in raw.ranges(fl) {
                    path.clear();
                    raw.points.extend_mapped(range, path, |k, p| screen(p, crs.map(|c| c.get(k))));
                    self.draw_path(painter, target, mask, path, fl.is_polygon(), scratch);
                }
            }
            LineGeom::Tessellated(tess) => {
                let fl = tess.lines[i];
                let mut crs = cache.then(|| {
                    let c = tess.crs_points(|p| self.to_crs(p));
                    c.points.iter(c.starts[i] as usize..c.points.len())
                });
                let (mut last, mut at) = (None, None);
                for vertices in tess.slice(fl).paths() {
                    path.clear();
                    for v in vertices {
                        if last.replace(v.pos) != Some(v.pos) {
                            at = crs.as_mut().and_then(Iterator::next);
                        }
                        if v.source_point() {
                            path.push(screen(v.pos, at));
                        }
                    }
                    self.draw_path(painter, target, mask, path, fl.is_polygon(), scratch);
                }
            }
        }
    }

    /// Draw a path of tile points with their places on the screen.
    fn draw_path(
        &self,
        painter: &line_segment::PathPainter,
        target: &mut Target,
        mask: Option<&raster::Mask>,
        path: &[(P, P)],
        is_polygon: bool,
        scratch: &mut line_segment::Scratch,
    ) {
        let [lo, hi] = self.range.unwrap_or([f64::NEG_INFINITY, f64::INFINITY]);
        let outside = |p: P| !(lo..=hi).contains(&p[0]);
        if !path.iter().any(|p| outside(p.0)) {
            // A line along one edge of the tile is there again along the other. If both are the map's
            // cut, one mask has them both.
            let twice = |p: &(P, P)| self.range == Some([0.0, EXTENT]) && p.0[0] == hi;
            if !path.iter().all(twice) {
                self.draw_part(painter, target, mask, path, [false; 2], is_polygon, scratch);
            }
            return;
        }
        // The parts inside the range, without caps where they leave it.
        let mut part: Vec<(P, P)> = Vec::new();
        let mut cut = false;
        for &[a, b] in path.array_windows::<2>() {
            let (a, b) = (a.0, b.0);
            let dx = b[0] - a[0];
            let (mut t0, mut t1) = (0.0f64, 1.0f64);
            if dx == 0.0 {
                if outside(a) {
                    t1 = -1.0;
                }
            } else {
                let (u, v) = ((lo - a[0]) / dx, (hi - a[0]) / dx);
                (t0, t1) = (t0.max(u.min(v)), t1.min(u.max(v)));
            }
            if t0 >= t1 {
                continue;
            }
            let at = |t: f64| {
                let p = if t == 0.0 {
                    a
                } else if t == 1.0 {
                    b
                } else {
                    [(a[0] + dx * t).clamp(lo, hi), a[1] + (b[1] - a[1]) * t]
                };
                (p, self.warp.crs_to_screen(self.to_crs(p)))
            };
            if part.is_empty() {
                cut = t0 > 0.0 || a != path[0].0;
                part.push(at(t0));
            }
            part.push(at(t1));
            if t1 < 1.0 {
                self.draw_part(painter, target, mask, &part, [cut, true], false, scratch);
                part.clear();
            }
        }
        if !part.is_empty() {
            let last = part.last().map(|p| p.0) != path.last().map(|p| p.0);
            self.draw_part(painter, target, mask, &part, [cut, last], false, scratch);
        }
    }

    /// `draw_path` for a part inside `range`. An end where the path was `cut` has no cap.
    #[allow(clippy::too_many_arguments)]
    fn draw_part(
        &self,
        painter: &line_segment::PathPainter,
        target: &mut Target,
        mask: Option<&raster::Mask>,
        path: &[(P, P)],
        cut: [bool; 2],
        is_polygon: bool,
        scratch: &mut line_segment::Scratch,
    ) {
        let visible = |s: P| s[0].is_finite() && s[1].is_finite();
        let joined = |&[(a, sa), (b, sb)]: &[(P, P); 2]| {
            visible(sa) && visible(sb) && !bent(|q| self.warp.crs_to_screen(self.to_crs(q)), a, b, sa, sb, BENT_MIN)
        };
        let mut start = 0;
        // Where a ring that is cut somewhere ends up: its first part continues its last one.
        let mut first = 0;
        let ring = is_polygon && path.len() > 2 && path[0].0 == path[path.len() - 1].0;
        for (k, pair) in path.array_windows::<2>().enumerate() {
            if joined(pair) {
                continue;
            }
            if start == 0 && ring {
                first = k + 1;
            } else {
                scratch.clear_pts();
                path[start..=k].iter().for_each(|p| scratch.push_visible(p.1));
                scratch.simplify(SIMPLIFY_PX);
                painter.draw_run(target, mask, is_polygon, [cut[0] || start > 0, true], scratch, None);
            }
            start = k + 1;
        }
        scratch.clear_pts();
        path[start..].iter().chain(&path[..first]).for_each(|p| scratch.push_visible(p.1));
        scratch.simplify(SIMPLIFY_PX);
        painter.draw_run(target, mask, is_polygon, [start > 0 || cut[0], first > 0 || cut[1]], scratch, None);
    }
}

/// Projected: the dash / pattern position (in repeats, `k` per device pixel) of each line point.
/// Tiles clip lines at their own buffer, so counting from the clipped start would break the pattern
/// at tile edges: instead it starts at each crossing of the tile edge, stretched to a whole number
/// of repeats between crossings. Lines without crossings count from their start as usual.
pub(super) fn edge_anchored_into(
    points: &[(P, P, f64)],
    starts: &[usize],
    k: f64,
    out: &mut Vec<f64>,
    anchors: &mut Vec<f64>,
) {
    let inside = |p: P| (0.0..=EXTENT).contains(&p[0]) && (0.0..=EXTENT).contains(&p[1]);
    // Where a → b (one inside the tile, one outside) crosses the tile edge, as a fraction of a → b.
    let crossing = |a: P, b: P| {
        let (mut t0, mut t1) = (0.0f64, 1.0f64);
        for i in 0..2 {
            let d = b[i] - a[i];
            if d != 0.0 {
                let (u, v) = (-a[i] / d, (EXTENT - a[i]) / d);
                t0 = t0.max(u.min(v));
                t1 = t1.min(u.max(v));
            }
        }
        if inside(a) { t1 } else { t0 }
    };
    out.clear();
    out.reserve(points.len());
    for (l, &s) in starts.iter().enumerate() {
        let line = &points[s..starts.get(l + 1).copied().unwrap_or(points.len())];
        anchors.clear();
        anchors.extend(
            line.windows(2)
                .filter(|w| inside(w[0].0) != inside(w[1].0))
                .map(|w| (w[0].2 + (w[1].2 - w[0].2) * crossing(w[0].0, w[1].0)) * k),
        );
        if anchors.is_empty() {
            out.extend(line.iter().map(|p| p.2 * k));
            continue;
        }
        // Repeats from anchor i to i + 1, and the stretch that makes them whole.
        let span = |i: usize| {
            let len = anchors[i + 1] - anchors[i];
            if len > 0.0 {
                let n = len.round().max(1.0);
                (n, n / len)
            } else {
                (0.0, 1.0)
            }
        };
        let (mut i, mut base) = (0, 0.0);
        for p in line {
            let x = p.2 * k;
            while i + 1 < anchors.len() && x >= anchors[i + 1] {
                base += span(i).0;
                i += 1;
            }
            let stretch = if x < anchors[i] || i + 1 == anchors.len() { 1.0 } else { span(i).1 };
            out.push(base + (x - anchors[i]) * stretch);
        }
    }
}

#[cfg(test)]
pub(super) fn edge_anchored(points: &[(P, P, f64)], starts: &[usize], k: f64) -> Vec<f64> {
    let (mut out, mut anchors) = (Vec::new(), Vec::new());
    edge_anchored_into(points, starts, k, &mut out, &mut anchors);
    out
}
