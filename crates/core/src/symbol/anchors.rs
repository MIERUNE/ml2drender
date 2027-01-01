//! Symbol anchor geometry: line clipping, anchors along lines (`get_anchors.ts`,
//! `check_max_angle.ts`, `clip_line.ts`), line merging and the pole of inaccessibility.

use crate::expression::js::round as js_round;
use std::collections::VecDeque;
use std::ops::Range;

pub type P = [f64; 2];

/// Scratch buffers reused across line features of one symbol bucket.
#[derive(Default)]
pub struct LineScratch {
    pub clip_pts: Vec<P>,
    pub clip_ranges: Vec<Range<usize>>,
    pub anchors: Vec<Anchor>,
    pub recent: VecDeque<(f64, f64)>,
}

#[derive(Debug, Clone, Copy)]
pub struct Anchor {
    pub x: f64,
    pub y: f64,
    /// Index of the line segment the anchor is on (line placement).
    pub segment: Option<usize>,
}

pub fn dist(a: P, b: P) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

/// `Point.angleTo`.
fn angle_to(a: P, b: P) -> f64 {
    (a[1] - b[1]).atan2(a[0] - b[0])
}

fn round(p: P) -> P {
    [js_round(p[0]), js_round(p[1])]
}

/// Whether every path has at least two vertices and lies wholly inside `[x1, x2) x [y1, y2)`.
pub fn all_inside(lines: &[Vec<P>], x1: f64, y1: f64, x2: f64, y2: f64) -> bool {
    !lines.is_empty()
        && lines
            .iter()
            .all(|line| line.len() >= 2 && line.iter().all(|&p| p[0] >= x1 && p[0] < x2 && p[1] >= y1 && p[1] < y2))
}

/// `clipLine`: clip lines to `[x1, x2) x [y1, y2)`, writing contiguous clipped runs into reused
/// `pts` and `ranges` buffers without per-line heap allocations.
pub fn clip_line_into(
    lines: &[Vec<P>],
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    pts: &mut Vec<P>,
    ranges: &mut Vec<Range<usize>>,
) {
    pts.clear();
    ranges.clear();
    for line in lines {
        if line.len() < 2 {
            continue;
        }
        if line.iter().all(|&p| p[0] >= x1 && p[0] < x2 && p[1] >= y1 && p[1] < y2) {
            let start = pts.len();
            pts.extend_from_slice(line);
            ranges.push(start..pts.len());
            continue;
        }
        let mut active = false;
        for i in 0..line.len() - 1 {
            let (mut p0, mut p1) = (line[i], line[i + 1]);
            let at_x = |p0: P, p1: P, x: f64| round([x, p0[1] + (p1[1] - p0[1]) * ((x - p0[0]) / (p1[0] - p0[0]))]);
            let at_y = |p0: P, p1: P, y: f64| round([p0[0] + (p1[0] - p0[0]) * ((y - p0[1]) / (p1[1] - p0[1])), y]);
            if p0[0] < x1 && p1[0] < x1 {
                continue;
            } else if p0[0] < x1 {
                p0 = at_x(p0, p1, x1);
            } else if p1[0] < x1 {
                p1 = at_x(p0, p1, x1);
            }
            if p0[1] < y1 && p1[1] < y1 {
                continue;
            } else if p0[1] < y1 {
                p0 = at_y(p0, p1, y1);
            } else if p1[1] < y1 {
                p1 = at_y(p0, p1, y1);
            }
            if p0[0] >= x2 && p1[0] >= x2 {
                continue;
            } else if p0[0] >= x2 {
                p0 = at_x(p0, p1, x2);
            } else if p1[0] >= x2 {
                p1 = at_x(p0, p1, x2);
            }
            if p0[1] >= y2 && p1[1] >= y2 {
                continue;
            } else if p0[1] >= y2 {
                p0 = at_y(p0, p1, y2);
            } else if p1[1] >= y2 {
                p1 = at_y(p0, p1, y2);
            }
            if active && *pts.last().unwrap() == p0 {
                pts.push(p1);
                ranges.last_mut().unwrap().end = pts.len();
            } else {
                let start = pts.len();
                pts.push(p0);
                pts.push(p1);
                ranges.push(start..pts.len());
                active = true;
            }
        }
    }
}

/// `clipLine`: clip lines to `[x1, x2) x [y1, y2)`, rounding the cut points.
pub fn clip_line(lines: &[Vec<P>], x1: f64, y1: f64, x2: f64, y2: f64) -> Vec<Vec<P>> {
    let mut pts = Vec::new();
    let mut ranges = Vec::new();
    clip_line_into(lines, x1, y1, x2, y2, &mut pts, &mut ranges);
    ranges.into_iter().map(|r| pts[r].to_vec()).collect()
}

fn line_length(line: &[P]) -> f64 {
    line.windows(2).map(|w| dist(w[0], w[1])).sum()
}

/// `checkMaxAngle`: whether the label fits along the line without bending too sharply.
#[cfg(test)]
pub fn check_max_angle(line: &[P], anchor: &Anchor, label_length: f64, window_size: f64, max_angle: f64) -> bool {
    let mut recent = std::collections::VecDeque::new();
    check_max_angle_with_buf(line, anchor, label_length, window_size, max_angle, &mut recent)
}

fn check_max_angle_with_buf(
    line: &[P],
    anchor: &Anchor,
    label_length: f64,
    window_size: f64,
    max_angle: f64,
    recent: &mut std::collections::VecDeque<(f64, f64)>,
) -> bool {
    let Some(segment) = anchor.segment else { return true };
    if label_length == 0.0 {
        return true;
    }
    let mut p = [anchor.x, anchor.y];
    let mut index = segment as isize + 1;
    let mut anchor_distance = 0.0;
    while anchor_distance > -label_length / 2.0 {
        index -= 1;
        if index < 0 {
            return false;
        }
        anchor_distance -= dist(line[index as usize], p);
        p = line[index as usize];
    }
    let mut index = index as usize;
    anchor_distance += dist(line[index], line[index + 1]);
    index += 1;
    if anchor_distance >= label_length / 2.0 {
        return true;
    }
    recent.clear();
    let mut recent_delta = 0.0;
    let mut prev_angle = angle_to(line[index - 1], line[index]);
    while anchor_distance < label_length / 2.0 {
        let current = line[index];
        let Some(&next) = line.get(index + 1) else { return false };
        let next_angle = angle_to(current, next);
        let delta = prev_angle - next_angle;
        prev_angle = next_angle;
        let delta =
            (((delta + 3.0 * std::f64::consts::PI) % (std::f64::consts::PI * 2.0)) - std::f64::consts::PI).abs();
        recent.push_back((anchor_distance, delta));
        recent_delta += delta;
        // A negative window (from a negative text size) drops every corner.
        while let Some(&(distance, delta)) = recent.front()
            && anchor_distance - distance > window_size
        {
            recent.pop_front();
            recent_delta -= delta;
        }
        if recent_delta > max_angle {
            return false;
        }
        index += 1;
        anchor_distance += dist(current, next);
    }
    true
}

/// `getCenterAnchor` (`symbol-placement: line-center`), reusing `recent`.
pub fn center_anchor_with_buf(
    line: &[P],
    max_angle: f64,
    angle_window_size: f64,
    label_length: f64,
    recent: &mut VecDeque<(f64, f64)>,
) -> Option<Anchor> {
    let center = line_length(line) / 2.0;
    let mut prev = 0.0;
    for i in 0..line.len().saturating_sub(1) {
        let (a, b) = (line[i], line[i + 1]);
        let d = dist(a, b);
        if prev + d > center {
            let t = (center - prev) / d;
            let p = round([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]);
            let anchor = Anchor { x: p[0], y: p[1], segment: Some(i) };
            return (angle_window_size == 0.0
                || check_max_angle_with_buf(line, &anchor, label_length, angle_window_size, max_angle, recent))
            .then_some(anchor);
        }
        prev += d;
    }
    None
}

/// `getAnchors` (`symbol-placement: line`), reusing caller-owned `anchors` and `recent` buffers.
#[allow(clippy::too_many_arguments)]
pub fn line_anchors_into(
    line: &[P],
    spacing: f64,
    max_angle: f64,
    angle_window_size: f64,
    shaped_label_length: f64,
    box_scale: f64,
    overscaling: f64,
    extent: f64,
    anchors: &mut Vec<Anchor>,
    recent: &mut VecDeque<(f64, f64)>,
) {
    anchors.clear();
    let label_length = shaped_label_length * box_scale;
    let continued = line[0][0] == 0.0 || line[0][0] == extent || line[0][1] == 0.0 || line[0][1] == extent;
    let mut spacing = spacing;
    if spacing - label_length < spacing / 4.0 {
        spacing = label_length + spacing / 4.0;
    }
    // The walk below advances by `spacing` and never ends otherwise.
    if !(spacing > 0.0) {
        return;
    }
    let length = line_length(line);
    // Any anchor needs `marked >= label_length / 2` and `marked + label_length / 2 <= length`.
    if length < label_length {
        return;
    }
    let fixed_extra_offset = 24.0 * 2.0;
    let offset = if !continued {
        ((shaped_label_length / 2.0 + fixed_extra_offset) * box_scale * overscaling) % spacing
    } else {
        (spacing / 2.0 * overscaling) % spacing
    };
    resample_into(
        line,
        length,
        offset,
        spacing,
        angle_window_size,
        max_angle,
        label_length,
        continued,
        false,
        extent,
        anchors,
        recent,
    );
}

#[allow(clippy::too_many_arguments)]
fn resample_into(
    line: &[P],
    length: f64,
    offset: f64,
    spacing: f64,
    window: f64,
    max_angle: f64,
    label_length: f64,
    continued: bool,
    middle: bool,
    extent: f64,
    anchors: &mut Vec<Anchor>,
    recent: &mut VecDeque<(f64, f64)>,
) {
    if !(spacing > 0.0) {
        return;
    }
    let half = label_length / 2.0;
    let mut distance = 0.0;
    let mut marked = offset - spacing;
    for i in 0..line.len().saturating_sub(1) {
        let (a, b) = (line[i], line[i + 1]);
        let d = dist(a, b);
        while marked + spacing < distance + d {
            marked += spacing;
            let t = (marked - distance) / d;
            let (x, y) = (a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t);
            if x >= 0.0 && x < extent && y >= 0.0 && y < extent && marked - half >= 0.0 && marked + half <= length {
                let p = round([x, y]);
                let anchor = Anchor { x: p[0], y: p[1], segment: Some(i) };
                if window == 0.0 || check_max_angle_with_buf(line, &anchor, label_length, window, max_angle, recent) {
                    anchors.push(anchor);
                }
            }
        }
        distance += d;
    }
    if !middle && anchors.is_empty() && !continued {
        resample_into(
            line,
            length,
            distance / 2.0,
            spacing,
            window,
            max_angle,
            label_length,
            continued,
            true,
            extent,
            anchors,
            recent,
        );
    }
}

/// Canonicalize NaNs while keeping `-0.0` distinct from `+0.0` (matching `f64::Display`).
#[inline]
fn coord_bits(v: f64) -> u64 {
    if v.is_nan() { f64::NAN.to_bits() } else { v.to_bits() }
}

/// Join equally labelled parts in input order. A chain belongs to the feature
/// that started it, even when a later part is prepended or bridges two chains.
pub fn merge_lines<'a>(items: impl IntoIterator<Item = (Option<std::borrow::Cow<'a, str>>, &'a mut Vec<Vec<P>>)>) {
    use crate::hash::HashMap;
    use std::borrow::Cow;
    const NONE: u32 = u32::MAX;
    struct Chain {
        owner: usize,
        head: u32,
        tail: u32,
        len: usize,
    }
    type Key = (u32, u64, u64);
    let key = |id: u32, p: P| -> Key { (id, coord_bits(p[0]), coord_bits(p[1])) };
    let iter = items.into_iter();
    let cap = iter.size_hint().0;
    let mut text_ids: HashMap<Cow<'a, str>, u32> = HashMap::default();
    let mut left: HashMap<Key, usize> = HashMap::default();
    let mut right: HashMap<Key, usize> = HashMap::default();
    let mut parts: Vec<Vec<P>> = Vec::new();
    let mut next: Vec<u32> = Vec::new();
    let mut owners: Vec<&'a mut Vec<Vec<P>>> = Vec::new();
    // A consumed chain has `head == NONE`.
    let mut chains: Vec<Chain> = Vec::new();
    let mut reserved = false;
    for (text, geometry) in iter {
        let Some(t) = text.filter(|t| !t.is_empty()) else {
            continue;
        };
        if geometry.is_empty() {
            continue;
        }
        if !reserved {
            reserved = true;
            text_ids.reserve(cap / 2);
            left.reserve(cap);
            right.reserve(cap);
            parts.reserve(cap);
            next.reserve(cap);
            owners.reserve(cap);
            chains.reserve(cap);
        }
        let owner = owners.len();
        let next_id = text_ids.len() as u32;
        let text_id = *text_ids.entry(t).or_insert(next_id);
        for line in geometry.drain(..) {
            let line_len = line.len();
            let fi = parts.len() as u32;
            parts.push(line);
            next.push(NONE);
            if line_len == 0 {
                chains.push(Chain { owner, head: fi, tail: fi, len: 0 });
                continue;
            }
            let line = &parts[fi as usize];
            let (lk, rk) = (key(text_id, line[0]), key(text_id, line[line_len - 1]));
            if let Some(ri) = right.remove(&lk) {
                if let Some(&li) = left.get(&rk)
                    && ri != li
                {
                    // Bridge `ri` -> `fi` -> `li`.
                    left.remove(&rk);
                    left.remove(&lk);
                    right.remove(&rk);
                    next[chains[ri].tail as usize] = fi;
                    next[fi as usize] = chains[li].head;
                    chains[ri].tail = chains[li].tail;
                    chains[ri].len += line_len - 1 + chains[li].len - 1;
                    chains[li].head = NONE;
                    let end = key(text_id, *parts[chains[ri].tail as usize].last().unwrap());
                    right.insert(end, ri);
                } else {
                    right.insert(rk, ri);
                    next[chains[ri].tail as usize] = fi;
                    chains[ri].tail = fi;
                    chains[ri].len += line_len - 1;
                }
            } else if let Some(li) = left.remove(&rk) {
                left.insert(lk, li);
                next[fi as usize] = chains[li].head;
                chains[li].head = fi;
                chains[li].len += line_len - 1;
            } else {
                let ci = chains.len();
                chains.push(Chain { owner, head: fi, tail: fi, len: line_len });
                left.insert(lk, ci);
                right.insert(rk, ci);
            }
        }
        owners.push(geometry);
    }
    for chain in chains {
        if chain.head == NONE {
            continue;
        }
        let mut pts = std::mem::take(&mut parts[chain.head as usize]);
        let mut cur = next[chain.head as usize];
        if cur != NONE {
            pts.reserve_exact(chain.len - pts.len());
            while cur != NONE {
                pts.extend_from_slice(&parts[cur as usize][1..]);
                cur = next[cur as usize];
            }
        }
        owners[chain.owner].push(pts);
    }
}

fn dist_to_segment_sq(p: P, a: P, b: P) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let mut q = a;
    if dx != 0.0 || dy != 0.0 {
        let t = ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / (dx * dx + dy * dy);
        if t > 1.0 {
            q = b;
        } else if t > 0.0 {
            q = [a[0] + dx * t, a[1] + dy * t];
        }
    }
    (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2)
}

fn point_to_polygon_dist(p: P, polygon: &[Vec<P>]) -> f64 {
    let mut inside = false;
    let mut min = f64::INFINITY;
    for ring in polygon {
        let n = ring.len();
        let mut j = n.wrapping_sub(1);
        for i in 0..n {
            let (a, b) = (ring[i], ring[j]);
            if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0] {
                inside = !inside;
            }
            min = min.min(dist_to_segment_sq(p, a, b));
            j = i;
        }
    }
    (if inside { 1.0 } else { -1.0 }) * min.sqrt()
}

/// `findPoleOfInaccessibility` (polylabel).
pub fn pole_of_inaccessibility(polygon: &[Vec<P>], precision: f64) -> P {
    struct Cell {
        p: P,
        h: f64,
        d: f64,
        max: f64,
    }
    let cell = |x: f64, y: f64, h: f64| {
        let d = point_to_polygon_dist([x, y], polygon);
        Cell { p: [x, y], h, d, max: d + h * std::f64::consts::SQRT_2 }
    };
    let ring = &polygon[0];
    let (mut min_x, mut min_y, mut max_x, mut max_y) =
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for p in ring {
        min_x = min_x.min(p[0]);
        min_y = min_y.min(p[1]);
        max_x = max_x.max(p[0]);
        max_y = max_y.max(p[1]);
    }
    let size = (max_x - min_x).min(max_y - min_y);
    if size == 0.0 {
        return [min_x, min_y];
    }
    let h = size / 2.0;
    // ponytail: linear-scan max queue; a binary heap if polygons get huge.
    let mut queue: Vec<Cell> = Vec::new();
    let mut x = min_x;
    while x < max_x {
        let mut y = min_y;
        while y < max_y {
            queue.push(cell(x + h, y + h, h));
            y += size;
        }
        x += size;
    }
    // getCentroidCell
    let (mut area, mut cx, mut cy) = (0.0, 0.0, 0.0);
    let n = ring.len();
    let mut j = n.wrapping_sub(1);
    for i in 0..n {
        let (a, b) = (ring[i], ring[j]);
        let f = a[0] * b[1] - b[0] * a[1];
        cx += (a[0] + b[0]) * f;
        cy += (a[1] + b[1]) * f;
        area += f * 3.0;
        j = i;
    }
    let centroid = cell(cx / area, cy / area, 0.0);
    let mut best = Cell { ..centroid };
    let centroid_d = best.d;
    let centroid_p = best.p;
    while !queue.is_empty() {
        // tinyqueue pops the max `max` (ties: heap order; first found here).
        let i = (0..queue.len()).fold(0, |bi, i| if queue[i].max > queue[bi].max { i } else { bi });
        let c = queue.swap_remove(i);
        if c.d > best.d || best.d == 0.0 || best.d.is_nan() {
            best = Cell { ..c };
        }
        if c.max - best.d <= precision {
            continue;
        }
        let h = c.h / 2.0;
        queue.push(cell(c.p[0] - h, c.p[1] - h, h));
        queue.push(cell(c.p[0] + h, c.p[1] - h, h));
        queue.push(cell(c.p[0] - h, c.p[1] + h, h));
        queue.push(cell(c.p[0] + h, c.p[1] + h, h));
    }
    if centroid_d > 0.0 && best.d - centroid_d <= precision {
        return centroid_p;
    }
    best.p
}

/// `PathInterpolator`.
pub struct PathInterpolator<'a> {
    points: &'a [P],
    distances: Vec<f64>,
    pub length: f64,
    pub padded_length: f64,
    padding: f64,
}

impl<'a> PathInterpolator<'a> {
    pub fn new(points: &'a [P], padding: f64) -> Self {
        let mut distances = vec![0.0];
        for i in 1..points.len() {
            distances.push(distances[i - 1] + dist(points[i], points[i - 1]));
        }
        let length = *distances.last().unwrap();
        let padding = padding.min(length * 0.5);
        PathInterpolator { points, distances, length, padded_length: length - padding * 2.0, padding }
    }

    pub fn lerp(&self, t: f64) -> P {
        if self.points.len() == 1 {
            return self.points[0];
        }
        let t = t.clamp(0.0, 1.0);
        let mut i = 1;
        let target = t * self.padded_length + self.padding;
        while i < self.distances.len() - 1 && self.distances[i] < target {
            i += 1;
        }
        let (d0, d1) = (self.distances[i - 1], self.distances[i]);
        let len = d1 - d0;
        let st = if len > 0.0 { (target - d0) / len } else { 0.0 };
        let (a, b) = (self.points[i - 1], self.points[i]);
        [a[0] * (1.0 - st) + b[0] * st, a[1] * (1.0 - st) + b[1] * st]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negative_windows_and_nonpositive_spacing_end_without_anchors_or_panics() {
        let line = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [20.0, 10.0]];
        let anchor = Anchor { x: 10.0, y: 5.0, segment: Some(1) };
        assert!(check_max_angle(&line, &anchor, 12.0, -1.0, 4.0));
        assert!(!check_max_angle(&line, &anchor, 12.0, 100.0, 1.0));
        for spacing in [0.0, -25.0, f64::NAN] {
            let mut out = Vec::new();
            let mut recent = VecDeque::new();
            resample_into(
                &line,
                line_length(&line),
                0.0,
                spacing,
                0.0,
                0.0,
                0.0,
                false,
                false,
                4096.0,
                &mut out,
                &mut recent,
            );
            assert!(out.is_empty());
        }
    }

    #[test]
    fn clip_and_merge() {
        let clipped = clip_line(&[vec![[-10.0, 5.0], [10.0, 5.0], [10.0, 20.0]]], 0.0, 0.0, 8.0, 8.0);
        assert_eq!(clipped, vec![vec![[0.0, 5.0], [8.0, 5.0]]]);
        let mut a = vec![segment(0, 1)];
        let mut b = vec![segment(2, 3), segment(10, 11)];
        let mut c = vec![segment(1, 2)];
        merge_lines([&mut a, &mut b, &mut c].map(|g| (Some("a".into()), g)));
        assert_eq!(a, [vec![[0.0, 0.0], [1.0, 0.0], [2.0, 0.0], [3.0, 0.0]]]);
        assert_eq!(b, [segment(10, 11)]);
        assert!(c.is_empty());
    }

    fn segment(from: i32, to: i32) -> Vec<P> {
        vec![[from as f64, 0.0], [to as f64, 0.0]]
    }

    #[test]
    fn merge_each_part_and_keep_unrelated_lines_in_order() {
        let mut a = vec![segment(0, 1)];
        let mut b = vec![segment(1, 2), segment(5, 6), segment(4, 5), segment(9, 10)];
        let mut c = vec![segment(6, 7)];
        let mut icon = vec![segment(7, 8)];
        let mut other = vec![segment(7, 8)];
        merge_lines([
            (Some("a".into()), &mut a),
            (Some("a".into()), &mut b),
            (Some("a".into()), &mut c),
            (None, &mut icon),
            (Some("b".into()), &mut other),
        ]);
        assert_eq!(a, [vec![[0., 0.], [1., 0.], [2., 0.]]]);
        assert_eq!(b, [vec![[4., 0.], [5., 0.], [6., 0.], [7., 0.]], segment(9, 10)]);
        assert!(c.is_empty());
        assert_eq!(icon, [segment(7, 8)]);
        assert_eq!(other, [segment(7, 8)]);
    }

    #[test]
    fn pole_of_square() {
        let sq = vec![vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0], [0.0, 0.0]]];
        let p = pole_of_inaccessibility(&sq, 0.1);
        assert!((p[0] - 5.0).abs() < 0.2 && (p[1] - 5.0).abs() < 0.2);
    }

    #[test]
    fn merge_lines_bridges_chains_and_handles_closed_loops() {
        let mut a = vec![segment(0, 1), segment(1, 2)];
        let mut b = vec![segment(3, 4), segment(4, 5)];
        let mut bridge = vec![segment(2, 3)];
        merge_lines([(Some("r".into()), &mut a), (Some("r".into()), &mut b), (Some("r".into()), &mut bridge)]);
        assert_eq!(a, [vec![[0., 0.], [1., 0.], [2., 0.], [3., 0.], [4., 0.], [5., 0.]]]);
        assert!(b.is_empty());
        assert!(bridge.is_empty());

        let mut loop_a = vec![vec![[0., 0.], [1., 0.]]];
        let mut loop_b = vec![vec![[1., 0.], [1., 1.]]];
        let mut loop_c = vec![vec![[1., 1.], [0., 0.]]];
        merge_lines([
            (Some("ring".into()), &mut loop_a),
            (Some("ring".into()), &mut loop_b),
            (Some("ring".into()), &mut loop_c),
        ]);
        assert_eq!(loop_a, [vec![[0., 0.], [1., 0.], [1., 1.], [0., 0.]]]);
        assert!(loop_b.is_empty());
        assert!(loop_c.is_empty());
    }

    #[test]
    fn merge_only_lines_with_the_same_nonempty_text() {
        let mut a = vec![segment(0, 1)];
        let mut b = vec![segment(1, 2)];
        let mut empty = vec![segment(2, 3)];
        let mut also_empty = vec![segment(3, 4)];
        let mut other = vec![segment(2, 3)];
        merge_lines([
            (Some("Main St".into()), &mut a),
            (Some("Main St".into()), &mut b),
            (Some("".into()), &mut empty),
            (Some("".into()), &mut also_empty),
            (Some("Main".into()), &mut other),
        ]);
        assert_eq!(a, [vec![[0., 0.], [1., 0.], [2., 0.]]]);
        assert!(b.is_empty());
        assert_eq!(empty, [segment(2, 3)]);
        assert_eq!(also_empty, [segment(3, 4)]);
        assert_eq!(other, [segment(2, 3)]);
    }

    #[test]
    fn clip_line_interior_and_degenerate_inputs() {
        let interior = vec![[1.0, 2.0], [3.0, 4.0], [7.5, 7.5]];
        assert_eq!(
            clip_line(&[interior.clone(), vec![[1.0, 1.0]], vec![]], 0.0, 0.0, 8.0, 8.0),
            vec![interior.clone()]
        );
        // Boundary `x == x2` is outside `[x1, x2)` and must not hit the interior fast path.
        assert!(clip_line(&[vec![[8.0, 1.0], [8.0, 5.0]]], 0.0, 0.0, 8.0, 8.0).is_empty());
        assert!(all_inside(&[interior], 0.0, 0.0, 8.0, 8.0));
        assert!(!all_inside(&[vec![[8.0, 1.0], [8.0, 5.0]]], 0.0, 0.0, 8.0, 8.0));
        assert!(!all_inside(&[vec![[1.0, 1.0]]], 0.0, 0.0, 8.0, 8.0));
        assert!(!all_inside(&[], 0.0, 0.0, 8.0, 8.0));
    }

    #[test]
    fn line_anchors_into_skips_short_lines_and_reuses_buffers() {
        let mut scratch = LineScratch::default();
        let short = [[10.0, 10.0], [20.0, 10.0]];
        line_anchors_into(&short, 50.0, 1.0, 10.0, 20.0, 1.0, 1.0, 4096.0, &mut scratch.anchors, &mut scratch.recent);
        assert!(scratch.anchors.is_empty());

        let long = [[10.0, 10.0], [400.0, 10.0]];
        line_anchors_into(&long, 100.0, 1.0, 10.0, 20.0, 1.0, 1.0, 4096.0, &mut scratch.anchors, &mut scratch.recent);
        assert!(!scratch.anchors.is_empty());
        let prev_len = scratch.anchors.len();
        // Second call clears previous anchors without leaking across lines.
        line_anchors_into(&short, 50.0, 1.0, 10.0, 20.0, 1.0, 1.0, 4096.0, &mut scratch.anchors, &mut scratch.recent);
        assert!(scratch.anchors.is_empty() && prev_len > 0);
    }
}
