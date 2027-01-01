//! Projected vector geometry clipping, horizon splitting, polar caps and MVT ring ordering.

use super::{POLE, Warp, densify_capped};
use crate::{mvt, tile};

impl Warp {
    /// Geometry in Mercator coordinates (world = 1) in this view's output scaled to `extent` (margins
    /// excluded): clipped to the projection's side of its antimeridian, split into segments up to
    /// `segment` long and more where they curve (`render::densify`), projected, then clipped to the
    /// output with `buffer` around.
    /// Lines end where they leave the projection's domain (e.g. a geostationary view's far side), and
    /// polygons follow its edge from where they leave to where they come back (see `rejoin`).
    pub(crate) fn project(
        &self,
        ty: mvt::GeomType,
        geom: Vec<Vec<[f64; 2]>>,
        segment: f64,
        extent: f64,
        buffer: f64,
    ) -> mvt::FlatPaths {
        let m = self.margin as f64;
        let scale = [extent / (self.size[0] as f64 - 2.0 * m), extent / (self.size[1] as f64 - 2.0 * m)];
        let mut projected = self.project_screen(ty, geom, crate::render::Split::Even(segment));
        for r in &mut projected {
            for p in r.iter_mut() {
                *p = [(p[0] - m) * scale[0], (p[1] - m) * scale[1]];
            }
        }
        for axis in 0..2 {
            clip_if_needed(&mut projected, ty, -buffer, extent + buffer, axis);
        }
        projected.iter().map(|r| r.iter().map(|p| [p[0].round() as i32, p[1].round() as i32])).collect()
    }

    /// `project` in output device pixels (margins included), unclipped.
    pub(crate) fn project_screen(
        &self,
        ty: mvt::GeomType,
        mut geom: Vec<Vec<[f64; 2]>>,
        split: crate::render::Split,
    ) -> Vec<Vec<[f64; 2]>> {
        use mvt::GeomType;
        let visible_y = self.globe_visible_y_range();
        if let Some([lo, hi]) = visible_y {
            let all_below = geom.iter().flatten().all(|p| p[1] > hi);
            let all_above = geom.iter().flatten().all(|p| p[1] < lo);
            if all_below || all_above {
                return Vec::new();
            }
        }
        let caps = if ty == GeomType::Polygon { self.polar_caps(&geom) } else { Vec::new() };
        let capped = !caps.is_empty();
        if capped {
            geom.extend(caps);
            geom = crate::union(geom).into_iter().flatten().collect();
        }
        if let Some(c) = self.central_x {
            let polygon = ty == GeomType::Polygon;
            let cut = polygon && geom.iter().flatten().any(|p| (p[0] - c).abs() > 0.5);
            clip_if_needed(&mut geom, ty, c - 0.5, c + 0.5, 0);
            // `clip_axis` joins a ring's crossings in ring order, so a ring that crosses the
            // antimeridian several times runs back and forth along it. Multi-ring tile polygons
            // (outer + holes clipped to the same tile edge) also share opposite-direction border
            // segments that cause `rejoin` to produce self-overlapping rings across the limb.
            // A single ring can also double back on a tile buffer edge. The two crossings
            // of the horizon then differ by roundoff and can trace the entire globe.
            if polygon
                && (cut || geom.len() > 1 || self.globe && geom.first().is_some_and(|ring| retraces_border(ring)))
            {
                geom = crate::union(geom).into_iter().flatten().collect();
            }
            // Points on the antimeridian, a hair inside it: its two sides can project to the same line
            // (e.g. from an azimuthal projection's pole to its rim), where `rejoin` would take a ring
            // leaving the map on one side and entering on the other for one coming back to itself.
            // The union also rounds coordinates, some past the cut: `on_map` would take those for
            // leaving the map, and `rejoin` would walk an outline the antimeridian of a polar
            // projection (a slit through the map) is not part of.
            for p in geom.iter_mut().flatten() {
                p[0] = p[0].clamp(c - 0.5 + 1e-9, c + 0.5 - 1e-9);
            }
        }
        // `render::BEND_PX` in CRS units of the output's device pixels.
        let b = self.bbox;
        let tol = ((b[2] - b[0]) / self.full_size[0] as f64).min((b[3] - b[1]) / self.full_size[1] as f64)
            * crate::render::BEND_PX;
        let limit = if ty == GeomType::Polygon { self.fill_limit() } else { None };
        // Off the map past the limit, so that edges are not bent towards an edge at infinity.
        let to_crs = |p: [f64; 2]| {
            let crs = self.world_to_crs(p);
            if limit.is_none_or(|l| l.contains(self.crs_to_screen(crs))) { crs } else { [f64::NAN; 2] }
        };
        let densify = |line: &[[f64; 2]]| match split {
            crate::render::Split::Even(segment) => crate::render::densify(line, segment, tol, to_crs),
            crate::render::Split::Grid { cell, unit } => {
                let max_d = if cell.is_finite() { cell * std::f64::consts::SQRT_2 } else { 0.0 };
                let safe_r2 = if max_d > 0.0 { self.globe_safe_radius_sq(max_d) } else { 0.0 };
                crate::render::densify_grid_bounded(line, cell, unit, (safe_r2, max_d * max_d), visible_y, to_crs)
            }
        };
        // Output pixels, as `world_to_screen`.
        let mut projected: Vec<Vec<[f64; 2]>> = Vec::new();
        match ty {
            GeomType::Point => projected.extend(geom.iter().flatten().filter_map(|&p| self.on_map(p)).map(|s| vec![s])),
            GeomType::LineString => {
                for line in &geom {
                    if let Some([lo, hi]) = visible_y
                        && (line.iter().all(|p| p[1] > hi) || line.iter().all(|p| p[1] < lo))
                    {
                        continue;
                    }
                    projected.extend(self.visible_runs(&densify(line), false, None).into_iter().map(|r| r.points));
                }
            }
            GeomType::Polygon => {
                let (mut runs, mut hidden) = (Vec::new(), Vec::new());
                for ring in &geom {
                    if let Some([lo, hi]) = visible_y
                        && (ring.iter().all(|p| p[1] > hi) || ring.iter().all(|p| p[1] < lo))
                    {
                        continue;
                    }
                    let ring = if capped { densify_capped(ring, &densify, to_crs, tol) } else { densify(ring) };
                    let mut parts = self.visible_runs(&ring, true, limit);
                    match parts.as_slice() {
                        [] => hidden.push(ring),
                        // Wholly visible.
                        [r] if r.enter.is_none() => projected.push(parts.pop().unwrap().points),
                        _ => runs.extend(parts),
                    }
                }
                if !runs.is_empty() || !hidden.is_empty() {
                    projected.extend(self.rejoin(runs, &hidden, limit));
                }
            }
            GeomType::Unknown => {}
        }
        if ty == GeomType::Polygon {
            projected = mvt_order(projected);
        }
        projected
    }

    /// Rectangles (Mercator) from where `rings` are cut off at the north or south edge of the tiles
    /// (or of their buffer) to the pole, as GL JS extends fills on a globe. Empty if the view has no
    /// polar cap there.
    pub(crate) fn polar_caps(&self, rings: &[Vec<[f64; 2]>]) -> Vec<Vec<[f64; 2]>> {
        let mut caps = Vec::new();
        for (side, sign) in [(0, 1.0), (1, -1.0)] {
            if !self.caps[side] {
                continue;
            }
            // Distance past the edge, whichever side it is on.
            let past = |p: [f64; 2]| if side == 0 { -p[1] } else { p[1] - 1.0 };
            let top = rings.iter().flatten().map(|&p| past(p)).fold(f64::MIN, f64::max);
            // Below the edge, or a cap already.
            if !(-1e-9..1.0).contains(&top) {
                continue;
            }
            // Every end of an edge along the cut switches between inside and outside: collinear
            // points, holes and rings running back along it cancel out.
            let mut ends: Vec<f64> = rings
                .iter()
                .flat_map(|r| r.windows(2))
                .filter(|e| e.iter().all(|&p| top - past(p) < 1e-7))
                .flat_map(|e| [e[0][0], e[1][0]])
                .collect();
            crate::sort_cold_by(&mut ends, f64::total_cmp);
            let edge = if side == 0 { -top } else { 1.0 + top };
            let pole = edge - sign * POLE;
            for &[x0, x1] in ends.as_chunks::<2>().0 {
                if x1 - x0 > 1e-12 {
                    // The winding does not matter: the parts do not overlap.
                    caps.push(vec![[x0, edge], [x1, edge], [x1, pole], [x0, pole], [x0, edge]]);
                }
            }
        }
        caps
    }

    /// The parts of `line` (Mercator) on the map, in output pixels, each starting and ending on the
    /// domain's edge where it enters or leaves it. A `ring` (closed) that is wholly on the map is
    /// one run with no `enter`; otherwise its runs wrap around its start.
    /// `limit` cuts the map short (`fill_limit`).
    fn visible_runs(&self, line: &[[f64; 2]], ring: bool, limit: Option<Disk>) -> Vec<Run> {
        let on: Vec<Option<[f64; 2]>> = line.iter().map(|&p| self.within(p, limit)).collect();
        let n = if ring { line.len().saturating_sub(1) } else { line.len() };
        if (ring || n > 1) && on[..n].iter().all(Option::is_some) {
            return vec![Run { points: on.into_iter().flatten().collect(), enter: None, leave: None }];
        }
        // Rings start at a point off the map, so that no run wraps.
        let first = if ring { (0..n).find(|&i| on[i].is_none()).unwrap_or(0) } else { 0 };
        let (mut runs, mut run): (Vec<Run>, Option<Run>) = (Vec::new(), None);
        for k in 0..if ring { n + 1 } else { n } {
            let (i, prev) = ((first + k) % n.max(1), (first + k + n.max(1) - 1) % n.max(1));
            match (on[i], run.as_mut()) {
                (Some(s), Some(r)) => r.points.push(s),
                (Some(s), None) => {
                    // Entering: from the domain's edge, unless the line starts here.
                    let enter = (ring || k > 0).then(|| self.edge_between(line[i], line[prev], ring, limit));
                    run = Some(Run { points: enter.into_iter().chain([s]).collect(), enter, leave: None });
                }
                (None, Some(r)) => {
                    let leave = self.edge_between(line[prev], line[i], ring, limit);
                    r.points.push(leave);
                    r.leave = Some(leave);
                    runs.extend(run.take());
                }
                (None, None) => {}
            }
        }
        runs.extend(run);
        runs.retain(|r| r.points.len() > 1);
        runs
    }

    /// Output pixel position of the domain's edge between Mercator points `inside` (on the map) and
    /// `outside`.
    fn edge_between(
        &self,
        mut inside: [f64; 2],
        mut outside: [f64; 2],
        nudge_globe_rim: bool,
        limit: Option<Disk>,
    ) -> [f64; 2] {
        let mut s = self.on_map(inside).unwrap_or([f64::NAN; 2]);
        for _ in 0..crate::render::EDGE_STEPS {
            let mid = [(inside[0] + outside[0]) / 2.0, (inside[1] + outside[1]) / 2.0];
            match self.within(mid, limit) {
                Some(p) => (inside, s) = (mid, p),
                None => outside = mid,
            }
        }
        if nudge_globe_rim
            && self.globe
            && let Some(c) = self.domain_center()
        {
            let (dx, dy) = (s[0] - c[0], s[1] - c[1]);
            let len = dx.hypot(dy);
            if len > 1e-6 {
                return [s[0] + dx / len, s[1] + dy / len];
            }
        }
        s
    }

    /// The projection's center (`Projection::center`) in output pixels, around which its domain is
    /// taken to be star-shaped, like GL JS does for `addProjection`.
    fn domain_center(&self) -> Option<[f64; 2]> {
        self.central_x?;
        let [lng, lat] = self.proj.center();
        Some(self.crs_to_screen(self.proj.forward_continuous(lng, lat))).filter(|s| s[0].is_finite())
    }

    /// Where polygons are cut in a projection whose domain has its edge at infinity: a circle well
    /// outside the output. Followed out to the edge itself, rings take thousands of points at
    /// coordinates whose size leaves the triangulation no precision for what is in the output.
    fn fill_limit(&self) -> Option<Disk> {
        if !self.proj.edge_at_infinity() {
            return None;
        }
        let center = self.domain_center()?;
        // Of the whole frame, so that a cropped warp cuts the same.
        let o = self.offset as f64;
        let [w, h] = self.full_size.map(|n| n as f64);
        let corner = [[0.0, 0.0], [w, 0.0], [0.0, h], [w, h]]
            .iter()
            .map(|p| (p[0] - o - center[0]).hypot(p[1] - o - center[1]))
            .fold(0.0, f64::max);
        Some(Disk { center, radius: 2.0 * corner })
    }

    /// `on_map` of a point within `limit`.
    fn within(&self, p: [f64; 2], limit: Option<Disk>) -> Option<[f64; 2]> {
        self.on_map(p).filter(|&s| limit.is_none_or(|l| l.contains(s)))
    }

    /// The domain's edge in direction `angle` (radians, y down) from `center`, in output pixels: the
    /// projection's, where geometry leaves the map, not Mercator's (whose polar caps would cut off
    /// e.g. a polar view's center).
    fn edge_at(&self, center: [f64; 2], angle: f64, limit: Option<Disk>) -> [f64; 2] {
        let d = [angle.cos(), angle.sin()];
        let o = self.offset as f64;
        let at = |r: f64| [center[0] + d[0] * r, center[1] + d[1] * r];
        if let Some(l) = limit {
            return at(l.radius);
        }
        let on = |r: f64| {
            let p = at(r);
            self.on_projection(p[0] + o, p[1] + o)
        };
        let (mut lo, mut hi) = (0.0, 1.0);
        while on(hi) && hi < 1e15 {
            (lo, hi) = (hi, hi * 2.0);
        }
        for _ in 0..50 {
            let mid = (lo + hi) / 2.0;
            if on(mid) { lo = mid } else { hi = mid }
        }
        // On a globe, fill polygons are clipped pixel-for-pixel by the tile mask (built from exact
        // `pixel_world`); nudging rim vertices outward avoids chord-sagitta gaps on the limb.
        at(if self.globe { lo + 1.0 } else { lo })
    }

    /// Rings of a polygon from the `runs` of its rings that leave the map, each joined to the next
    /// along the domain's edge, clockwise on screen (the polygon's inside stays on the right, as an
    /// MVT ring keeps it), like d3-geo's clipping. With no runs, the whole edge if the `hidden` rings
    /// (Mercator) enclose the map.
    fn rejoin(&self, runs: Vec<Run>, hidden: &[Vec<[f64; 2]>], limit: Option<Disk>) -> Vec<Vec<[f64; 2]>> {
        use std::f64::consts::TAU;
        let Some(center) = self.domain_center() else {
            // ponytail: no center to walk the edge around (not seen in supported projections):
            // runs closed with a chord.
            return runs.into_iter().map(|r| r.points).collect();
        };
        let angle = |p: [f64; 2]| (p[1] - center[1]).atan2(p[0] - center[0]);
        // Points along the edge from `a` to `b` (exclusive), less than half a pixel off it.
        let arc = |a: [f64; 2], b: [f64; 2]| -> Vec<[f64; 2]> {
            let (ta, sweep) = (angle(a), (angle(b) - angle(a)).rem_euclid(TAU));
            let radius = ((a[0] - center[0]).powi(2) + (a[1] - center[1]).powi(2)).sqrt();
            // ponytail: at most 16384 points a turn, half a pixel off the edge up to a radius of ~10^7 px.
            let steps = ((sweep * radius.sqrt() / 2.0).ceil() as usize).clamp(1, 16384);
            (1..steps).map(|k| self.edge_at(center, ta + sweep * k as f64 / steps as f64, limit)).collect()
        };
        if runs.is_empty() {
            let c = [
                self.central_x.unwrap_or(0.5),
                tile::mercator_y(self.proj.center()[1].clamp(-tile::MAX_LAT, tile::MAX_LAT)),
            ];
            if hidden.iter().map(|r| winding(r, c)).sum::<i32>() == 0 {
                return vec![];
            }
            let start = self.edge_at(center, 0.0, limit);
            let mut ring: Vec<[f64; 2]> = std::iter::once(start)
                .chain((1..64).map(|k| self.edge_at(center, TAU * k as f64 / 64.0, limit)))
                .collect();
            // Refined like an arc between each pair.
            ring = ring
                .iter()
                .zip(ring.iter().cycle().skip(1))
                .flat_map(|(&a, &b)| std::iter::once(a).chain(arc(a, b)))
                .collect();
            ring.push(start);
            return vec![ring];
        }
        let mut used = vec![false; runs.len()];
        let mut rings = Vec::new();
        for start in 0..runs.len() {
            if used[start] {
                continue;
            }
            let mut ring = Vec::new();
            let mut i = start;
            loop {
                used[i] = true;
                ring.extend_from_slice(&runs[i].points);
                let leave = runs[i].leave.unwrap_or(runs[i].points[runs[i].points.len() - 1]);
                // The next run entering clockwise from here.
                let next = (0..runs.len())
                    .filter(|&k| !used[k] || k == start)
                    .filter_map(|k| Some((k, runs[k].enter?)))
                    .min_by(|a, b| {
                        let d = |p: [f64; 2]| (angle(p) - angle(leave)).rem_euclid(TAU);
                        d(a.1).total_cmp(&d(b.1))
                    });
                let Some((j, enter)) = next else { break };
                ring.extend(arc(leave, enter));
                if j == start {
                    break;
                }
                i = j;
            }
            ring.push(ring[0]);
            rings.push(ring);
        }
        rings
    }
}

/// A circle in output pixels.
#[derive(Clone, Copy)]
struct Disk {
    center: [f64; 2],
    radius: f64,
}

impl Disk {
    fn contains(&self, p: [f64; 2]) -> bool {
        (p[0] - self.center[0]).powi(2) + (p[1] - self.center[1]).powi(2) <= self.radius * self.radius
    }
}

/// A part of a line or ring on the map (see `Warp::visible_runs`), with where it enters and leaves
/// it (output pixels) if it does.
struct Run {
    points: Vec<[f64; 2]>,
    enter: Option<[f64; 2]>,
    leave: Option<[f64; 2]>,
}

/// Keep the original buffers only when clipping would also preserve the path structure.
/// The clipper drops empty paths, splits multipoints and closes open polygon rings.
pub(crate) fn clip_if_needed(paths: &mut Vec<Vec<[f64; 2]>>, ty: mvt::GeomType, lo: f64, hi: f64, axis: usize) {
    let unchanged = paths.iter().all(|path| {
        let normalized = match ty {
            mvt::GeomType::Point => path.len() == 1,
            mvt::GeomType::LineString => !path.is_empty(),
            mvt::GeomType::Polygon => !path.is_empty() && path.first() == path.last(),
            mvt::GeomType::Unknown => false,
        };
        normalized && path.iter().all(|p| p[axis] >= lo && p[axis] <= hi)
    });
    if unchanged {
        return;
    }
    // Reject only when all parts lie beyond the same edge. A segment
    // with endpoints on opposite sides may still cross the entire tile.
    if let Some(first) = paths.iter().flatten().next()
        && ((first[axis] < lo && paths.iter().flatten().all(|p| p[axis] < lo))
            || (first[axis] > hi && paths.iter().flatten().all(|p| p[axis] > hi)))
    {
        paths.clear();
        return;
    }
    *paths = mvt::clip_axis(paths, ty, lo, hi, axis);
}

/// Whether a closed ring reverses along a horizontal or vertical clip edge.
/// Ignore repeated vertices, including at the join between the last and first edges.
fn retraces_border(ring: &[[f64; 2]]) -> bool {
    let Some((&first, rest)) = ring.split_first() else { return false };
    let Some(&last) = rest.iter().rev().find(|&&p| p != first) else { return false };
    let (mut a, mut b) = (last, first);
    for &c in rest {
        if b == c {
            continue;
        }
        if (a[0] == b[0] && b[0] == c[0] && (a[1] < b[1]) == (c[1] < b[1]))
            || (a[1] == b[1] && b[1] == c[1] && (a[0] < b[0]) == (c[0] < b[0]))
        {
            return true;
        }
        (a, b) = (b, c);
    }
    false
}

/// Polygon rings in MVT order, each outer ring (positive area in y-down coordinates) followed by
/// the holes it contains, which readers tell apart by that order (vector-tile-js `classifyRings`).
/// Holes in no outer ring and rings without area are left out. Before clipping: rings clipped to
/// the same box share edges along it, where a point can be in either.
pub(super) fn mvt_order(rings: Vec<Vec<[f64; 2]>>) -> Vec<Vec<[f64; 2]>> {
    type Ring = Vec<[f64; 2]>;
    let area = |r: &[[f64; 2]]| r.windows(2).map(|w| w[0][0] * w[1][1] - w[1][0] * w[0][1]).sum::<f64>();
    let bounds = |r: &[[f64; 2]]| {
        r.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, p| {
            [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]
        })
    };
    if let [r] = rings.as_slice() {
        return if area(r) > 0.0 { rings } else { Vec::new() };
    }
    // Outer rings with their area, bounds and holes.
    let mut outers: Vec<(f64, [f64; 4], Ring, Vec<Ring>)> = Vec::new();
    let mut holes: Vec<Ring> = Vec::new();
    for r in rings {
        match area(&r) {
            a if a > 0.0 => outers.push((a, bounds(&r), r, Vec::new())),
            a if a < 0.0 => holes.push(r),
            _ => {}
        }
    }
    for hole in holes {
        // Pick a probe point strictly inside `hole`: `hole[0]` may lie on a shared tile-clip edge
        // of an outer ring (e.g. overzoom-sliced tiles), where `winding` can be 0.
        let probe = interior_point(&hole).unwrap_or(hole[0]);
        let inside = (0..outers.len())
            .filter(|&i| {
                let b = outers[i].1;
                probe[0] >= b[0]
                    && probe[0] <= b[2]
                    && probe[1] >= b[1]
                    && probe[1] <= b[3]
                    && winding(&outers[i].2, probe) != 0
            })
            .min_by(|&i, &j| outers[i].0.total_cmp(&outers[j].0));
        if let Some(i) = inside {
            outers[i].3.push(hole);
        }
    }
    outers.into_iter().flat_map(|(_, _, outer, holes)| std::iter::once(outer).chain(holes)).collect()
}

/// A point strictly inside a simple closed ring (the centroid of its first non-degenerate ear),
/// avoiding vertices that may lie on a shared tile-clip boundary.
fn interior_point(ring: &[[f64; 2]]) -> Option<[f64; 2]> {
    let n = if ring.len() > 1 && ring.first() == ring.last() { ring.len() - 1 } else { ring.len() };
    if n < 3 {
        return None;
    }
    let mut earcut = earcut::Earcut::new();
    let mut indices: Vec<usize> = Vec::new();
    earcut.earcut_slice(&ring[..n], &[], &mut indices);
    for t in indices.as_chunks::<3>().0 {
        let (a, b, c) = (ring[t[0]], ring[t[1]], ring[t[2]]);
        let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if area.abs() > 1e-12 {
            return Some([(a[0] + b[0] + c[0]) / 3.0, (a[1] + b[1] + c[1]) / 3.0]);
        }
    }
    None
}

/// Winding number of a closed ring around `p`.
fn winding(ring: &[[f64; 2]], p: [f64; 2]) -> i32 {
    ring.windows(2)
        .map(|w| {
            let (a, b) = (w[0], w[1]);
            let cross = (b[0] - a[0]) * (p[1] - a[1]) - (p[0] - a[0]) * (b[1] - a[1]);
            match (a[1] <= p[1], b[1] <= p[1]) {
                (true, false) if cross > 0.0 => 1,
                (false, true) if cross < 0.0 => -1,
                _ => 0,
            }
        })
        .sum()
}

#[test]
fn retraced_clip_edges_can_cross_the_ring_join() {
    let a = [0., 0.];
    let b = [2., 0.];
    let c = [1., 0.];
    let d = [1., 1.];
    assert!(retraces_border(&[b, b, c, d, a, b, b]));
    assert!(retraces_border(&[a, c, d, d, c, a]));
    assert!(!retraces_border(&[a, c, c, b, d, a]));
    assert!(!retraces_border(&[a, a, a]));
}
