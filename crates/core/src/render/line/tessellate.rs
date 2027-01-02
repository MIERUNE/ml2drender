//! Line geometry extrusion and tessellation: port of MapLibre's `LineBucket.addLine`.

use crate::render::EXTENT;
use std::ops::Range;

pub(in crate::render) const EXTRUDE_SCALE: f64 = 63.0;
const COS_HALF_SHARP_CORNER: f64 = 0.7933533402912352; // cos(75° / 2)
const SHARP_CORNER_OFFSET: f64 = 15.0;
const DEG_PER_TRIANGLE: f64 = 20.0;
pub(in crate::render) const MAX_OFFSET_MITER_LENGTH: f64 = 2.0;
const OFFSET_FALLBACK_START: f64 = 3.0;
const OFFSET_FALLBACK_END: f64 = 8.0;
const MAX_LINE_DISTANCE: f64 = 32768.0; // 2^(15 - 1) / LINE_DISTANCE_SCALE (1/2)

pub(super) type P = [f64; 2];

pub(super) fn sub(a: P, b: P) -> P {
    [a[0] - b[0], a[1] - b[1]]
}
pub(super) fn add(a: P, b: P) -> P {
    [a[0] + b[0], a[1] + b[1]]
}
pub(super) fn mult(a: P, k: f64) -> P {
    [a[0] * k, a[1] * k]
}
pub(super) fn mag(a: P) -> f64 {
    (a[0] * a[0] + a[1] * a[1]).sqrt()
}
pub(super) fn unit(a: P) -> P {
    let m = mag(a);
    [a[0] / m, a[1] / m]
}
pub(super) fn perp(a: P) -> P {
    [-a[1], a[0]]
}
pub(super) fn dist(a: P, b: P) -> f64 {
    mag(sub(a, b))
}

/// `Math.round(63 * v)` as stored in the vertex attributes: the extrude bytes go into a
/// `Uint8Array` offset by 128 (decoded as `byte - 128`), `a_offset_normal` into an `Int8Array`.
/// Both wrap to the same signed byte; the shader divides it by 63 again.
#[inline]
fn quantize(v: f64) -> i8 {
    let x = EXTRUDE_SCALE * v;
    // As in js::round, ties go toward positive infinity. The integer cast
    // discards the sign of zero and narrowing to i8 keeps the low byte.
    let lower = x.floor();
    let rounded = if x - lower >= 0.5 { lower + 1.0 } else { lower };
    rounded as i64 as i8
}

const FLAG_ROUND: u32 = 1 << 31;
const FLAG_UP: u32 = 1 << 30;
const FLAG_SOURCE_POINT: u32 = 1 << 29;
const LINESOFAR_MASK: u32 = (1 << 29) - 1;

#[derive(Clone, Copy)]
pub(super) struct Vertex {
    pub(super) pos: [f64; 2],
    /// Extrude vector and offset normal, quantized like the byte attributes (`quantize`).
    pub(super) extrude: [i8; 2],
    pub(super) offset: [i8; 2],
    /// Packed flags (`round`, `up`, `source_point`) in the top 3 bits and non-negative
    /// `linesofar / 2` in the low 29 bits (up to `LINESOFAR_MASK - 1`, or `LINESOFAR_MASK`
    /// when `linesofar_f64` holds the exact `f64`).
    packed: u32,
}

impl Vertex {
    #[inline(always)]
    pub(super) fn round(self) -> bool {
        self.packed & FLAG_ROUND != 0
    }

    #[inline(always)]
    pub(super) fn up(self) -> bool {
        self.packed & FLAG_UP != 0
    }

    #[inline(always)]
    pub(super) fn source_point(self) -> bool {
        self.packed & FLAG_SOURCE_POINT != 0
    }

    #[inline(always)]
    pub(super) fn set_source_point(&mut self) {
        self.packed |= FLAG_SOURCE_POINT;
    }

    #[inline(always)]
    fn inline_linesofar(self) -> f64 {
        ((self.packed & LINESOFAR_MASK) as f64) * 2.0
    }
}

#[derive(Default)]
pub(super) struct Builder {
    pub(super) vertices: Vec<Vertex>,
    /// Parallel `(uv_x, split)` gradient coordinates, populated only when at least one feature
    /// carries `lineMetrics` clips (empty = 0 heap bytes for all non-gradient line buckets).
    pub(super) gradients: Vec<(f32, u32)>,
    /// Parallel exact `linesofar` values, populated only if a vertex exceeds the 29-bit inline
    /// half-distance range (e.g. a very long `lineMetrics` line at high zoom).
    pub(super) linesofar_f64: Vec<f64>,
    /// Index of each line's first vertex, relative to `vertex_base`.
    pub(super) line_starts: Vec<u32>,
    /// Each line's `linesofar` per unit of distance. Rounding and simplifying a `lineMetrics` part
    /// change its length a little, and this keeps its ends where the whole line has them.
    pub(super) line_scales: Vec<f64>,
    pub(super) vertex_base: usize,
    distance: f64,
    /// `lineMetrics` clip of the current feature (geojson-vt start/end fractions).
    pub(super) clip: Option<(f64, f64)>,
    pub(super) clips: Vec<(f64, f64)>,
    /// Tile units of the whole line that `clip` is a part of, or 0 if unknown.
    pub(super) line_length: f64,
    total_distance: f64,
    scaled_distance: f64,
    pub(super) max_line_length: f64,
    /// The distance at which a ring starts. By default that is the length of its last piece, as in
    /// GL JS, so that dashes would move with the cells at which a globe cuts it.
    pub(super) lead: Option<f64>,
}

#[derive(Clone, Copy)]
pub(super) struct LineSlice<'a> {
    pub(super) vertices: &'a [Vertex],
    pub(super) gradients: &'a [(f32, u32)],
    pub(super) linesofar_f64: &'a [f64],
    pub(super) line_starts: &'a [u32],
    pub(super) line_scales: &'a [f64],
    pub(super) bounds: [i16; 4],
}

pub(super) fn path_ranges(starts: &[u32], len: usize) -> impl Iterator<Item = Range<usize>> + Clone + '_ {
    starts.iter().enumerate().map(move |(i, &start)| {
        let end = starts.get(i + 1).map_or(len, |&next| next as usize);
        start as usize..end
    })
}

impl<'a> LineSlice<'a> {
    #[inline(always)]
    pub(super) fn linesofar(self, i: usize) -> f64 {
        if self.linesofar_f64.is_empty() { self.vertices[i].inline_linesofar() } else { self.linesofar_f64[i] }
    }

    #[inline(always)]
    pub(super) fn gradient(self, i: usize) -> (f32, u32) {
        self.gradients.get(i).copied().unwrap_or((0.0, 0))
    }

    pub(super) fn path_ranges(self) -> impl Iterator<Item = Range<usize>> + Clone + 'a {
        path_ranges(self.line_starts, self.vertices.len())
    }

    pub(super) fn paths(self) -> impl Iterator<Item = &'a [Vertex]> + Clone + 'a {
        self.path_ranges().map(move |range| &self.vertices[range])
    }

    /// Recover each centre line without the extra vertices for joins, caps and distance resets.
    pub(super) fn source_paths(self) -> impl Iterator<Item = impl Iterator<Item = P> + 'a> + Clone + 'a {
        self.paths().map(|path| path.iter().filter(|v| v.source_point()).map(|v| v.pos))
    }

    /// A fan at a round join can advance the same side repeatedly. Replay
    /// each strip in emission order and reset both sides between paths.
    pub(super) fn triangles(self) -> impl Iterator<Item = [usize; 3]> + 'a {
        self.path_ranges().flat_map(move |range| {
            let mut sides = [None; 2];
            range.filter_map(move |i| {
                let [left, right] = sides;
                sides[self.vertices[i].up() as usize] = Some(i);
                Some([left?, i, right?])
            })
        })
    }
}

/// Raw and tessellated paths ignore duplicate endpoints and degenerate lines.
pub(super) fn trim_path(vertices: &[P], is_polygon: bool) -> Option<Range<usize>> {
    let mut len = vertices.len();
    while len >= 2 && vertices[len - 1] == vertices[len - 2] {
        len -= 1;
    }
    let mut first = 0;
    while first < len.saturating_sub(1) && vertices[first] == vertices[first + 1] {
        first += 1;
    }
    if len < first + if is_polygon { 3 } else { 2 } {
        return None;
    }
    Some(first..len)
}

impl Builder {
    #[cfg(any(test, feature = "gpu-prototype"))]
    pub(super) fn as_slice(&self) -> LineSlice<'_> {
        LineSlice {
            vertices: &self.vertices,
            gradients: &self.gradients,
            linesofar_f64: &self.linesofar_f64,
            line_starts: &self.line_starts,
            line_scales: &self.line_scales,
            bounds: [i16::MIN, i16::MIN, i16::MAX, i16::MAX],
        }
    }

    #[expect(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn add_half_vertex(&mut self, p: P, ex: f64, ey: f64, ox: f64, oy: f64, round: bool, up: bool) {
        let packed = self.pack_distance::<1>() | if round { FLAG_ROUND } else { 0 } | if up { FLAG_UP } else { 0 };
        self.vertices.push(Vertex {
            pos: p,
            extrude: [quantize(ex), quantize(ey)],
            offset: [quantize(ox), quantize(oy)],
            packed,
        });
    }

    /// Both sides of a strip share the distance and gradient. A join fan adds one side at a time.
    #[inline]
    fn pack_distance<const N: usize>(&mut self) -> u32 {
        let total = if self.clip.is_none() && self.gradients.is_empty() {
            self.scaled_distance
        } else {
            self.push_gradient::<N>()
        };
        // Store half the distance inline until a vertex needs the parallel table.
        let half = (total * 0.5) as i64;
        let inline = (0..LINESOFAR_MASK as i64).contains(&half);
        if !inline || !self.linesofar_f64.is_empty() {
            self.push_exact_distance::<N>(half);
        }
        if inline { half as u32 } else { LINESOFAR_MASK }
    }

    #[cold]
    fn push_exact_distance<const N: usize>(&mut self, half: i64) {
        if self.linesofar_f64.is_empty() {
            self.linesofar_f64.reserve(self.vertices.len() + N);
            self.linesofar_f64.extend(self.vertices.iter().map(|v| v.inline_linesofar()));
        }
        self.linesofar_f64.extend_from_slice(&[half as f64 * 2.0; N]);
    }

    /// Keep the gradient table aligned even when only some features have lineMetrics.
    #[inline(never)]
    fn push_gradient<const N: usize>(&mut self) -> f64 {
        if self.gradients.is_empty() {
            self.gradients.resize(self.vertices.len(), (0.0, 0));
        }
        // A collapsed clip has a constant color and no distance along its ramp.
        let uv_x = match self.clip {
            Some((s, e)) if e != s => ((self.scaled_distance - s) / (e - s)) as f32,
            _ => 0.0,
        };
        self.gradients.extend_from_slice(&[(uv_x, self.clips.len() as u32); N]);
        // Store distances in tile units even where lineMetrics gives a fraction of the whole line.
        if self.clip.is_some() { self.scaled_distance * self.whole_length() } else { self.scaled_distance }
    }

    #[expect(clippy::too_many_arguments)]
    fn add_current_vertex(
        &mut self,
        p: P,
        normal: P,
        end_left: f64,
        end_right: f64,
        round: bool,
        offset_normal: Option<P>,
        fallback: f64,
    ) {
        let on = offset_normal.unwrap_or(normal);
        let lx = normal[0] + normal[1] * end_left;
        let ly = normal[1] - normal[0] * end_left;
        let rx = -normal[0] + normal[1] * end_right;
        let ry = -normal[1] - normal[0] * end_right;
        let ox = on[0] + (normal[0] - on[0]) * fallback;
        let oy = on[1] + (normal[1] - on[1]) * fallback;
        let packed = self.pack_distance::<2>() | if round { FLAG_ROUND } else { 0 };
        // Quantize each sign separately because Math.round breaks ties toward positive infinity.
        self.vertices.extend_from_slice(&[
            Vertex { pos: p, extrude: [lx, ly].map(quantize), offset: [ox, oy].map(quantize), packed },
            Vertex {
                pos: p,
                extrude: [rx, ry].map(quantize),
                offset: [-ox, -oy].map(quantize),
                packed: packed | FLAG_UP,
            },
        ]);
        // The distance attribute has limited bits; restart it on long lines.
        if self.distance > MAX_LINE_DISTANCE / 2.0 && self.total_distance == 0.0 {
            self.distance = 0.0;
            self.update_scaled_distance();
            self.add_current_vertex(p, normal, end_left, end_right, round, offset_normal, fallback);
        }
    }

    fn whole_length(&self) -> f64 {
        match self.clip {
            Some((s, e)) if self.line_length == 0.0 && e > s => self.total_distance / (e - s),
            _ => self.line_length,
        }
    }

    fn update_scaled_distance(&mut self) {
        self.scaled_distance = match self.clip {
            Some((s, e)) => s + (e - s) * self.distance / self.total_distance,
            None => self.distance,
        };
    }

    fn update_distance(&mut self, a: P, b: P) {
        self.distance += dist(a, b);
        self.update_scaled_distance();
    }

    #[expect(clippy::too_many_arguments)]
    pub(super) fn add_line(
        &mut self,
        vertices: &[P],
        is_polygon: bool,
        join: &str,
        cap: &str,
        mut miter_limit: f64,
        round_limit: f64,
        overscaling: f64,
    ) {
        let Some(range) = trim_path(vertices, is_polygon) else { return };
        let vertices = &vertices[range];
        let len = vertices.len();
        self.line_starts
            .push(u32::try_from(self.vertices.len() - self.vertex_base).expect("too many line vertices in feature"));
        self.distance = 0.0;
        self.scaled_distance = 0.0;
        self.total_distance = 0.0;
        if let Some(c) = self.clip {
            // The current 1-based ramp index is clips.len(). Consecutive paths
            // often cover the same [0, 1] interval and can share the last row.
            if self.clips.last() != Some(&c) {
                self.clips.push(c);
            }
            self.total_distance = vertices.array_windows().map(|&[a, b]| dist(a, b)).sum();
            self.update_scaled_distance();
            self.max_line_length = self.max_line_length.max(self.total_distance);
        }
        self.line_scales.push(match self.clip {
            Some((s, e)) => (e - s) * self.whole_length() / self.total_distance,
            None => 1.0,
        });
        if join == "bevel" {
            miter_limit = 1.05;
        }
        let sharp_corner_offset = sharp_corner_offset(overscaling);
        let mut current: Option<P> = None;
        let mut prev_vertex: Option<P>;
        let mut prev_normal: Option<P> = None;
        let mut next_normal: Option<P> = None;
        if is_polygon {
            current = Some(vertices[len - 2]);
            next_normal = Some(perp(unit(sub(vertices[0], vertices[len - 2]))));
        }
        let mut prev: Option<P> = None;
        for i in 0..len {
            let next_vertex =
                if i == len - 1 { if is_polygon { Some(vertices[1]) } else { None } } else { Some(vertices[i + 1]) };
            if next_vertex.is_some_and(|n| n == vertices[i]) {
                continue;
            }
            if next_normal.is_some() {
                prev_normal = next_normal;
            }
            if current.is_some() {
                prev = current;
            }
            prev_vertex = prev;
            let mut cur = vertices[i];
            next_normal = match next_vertex {
                Some(n) => Some(perp(unit(sub(n, cur)))),
                None => prev_normal,
            };
            let pn = prev_normal.unwrap_or(next_normal.unwrap());
            prev_normal = Some(pn);
            let nn = next_normal.unwrap();
            let mut join_normal = add(pn, nn);
            if join_normal != [0.0, 0.0] {
                join_normal = unit(join_normal);
            }
            let cos_angle = pn[0] * nn[0] + pn[1] * nn[1];
            let cos_half = join_normal[0] * nn[0] + join_normal[1] * nn[1];
            let miter_length = if cos_half != 0.0 { 1.0 / cos_half } else { f64::INFINITY };
            let approx_angle = 2.0 * (2.0 - 2.0 * cos_half).sqrt();
            let is_sharp = cos_half < COS_HALF_SHARP_CORNER && prev_vertex.is_some() && next_vertex.is_some();
            let turns_left = pn[0] * nn[1] - pn[1] * nn[0] > 0.0;
            let offset_normal = mult(join_normal, miter_length.min(MAX_OFFSET_MITER_LENGTH));
            let fallback = offset_fallback(miter_length);

            if is_sharp && i > 0 {
                let pv = prev_vertex.unwrap();
                let l = dist(cur, pv);
                if l > 2.0 * sharp_corner_offset {
                    let d = mult(sub(cur, pv), sharp_corner_offset / l);
                    let new_prev = sub(cur, [d[0].round(), d[1].round()]);
                    self.update_distance(pv, new_prev);
                    self.add_current_vertex(
                        new_prev,
                        pn,
                        0.0,
                        0.0,
                        false,
                        Some(offset_near_join(pn, offset_normal)),
                        fallback,
                    );
                    prev_vertex = Some(new_prev);
                }
            }
            let middle = prev_vertex.is_some() && next_vertex.is_some();
            let mut cj = if middle {
                join
            } else if is_polygon {
                "butt"
            } else {
                cap
            };
            if middle && cj == "round" {
                if miter_length < round_limit {
                    cj = "miter";
                } else if miter_length <= 2.0 {
                    cj = "fakeround";
                }
            }
            if cj == "miter" && miter_length > miter_limit {
                cj = "bevel";
            }
            if cj == "bevel" {
                if miter_length > 2.0 {
                    cj = "flipbevel";
                }
                if miter_length < miter_limit {
                    cj = "miter";
                }
            }
            if let Some(pv) = prev_vertex {
                match self.lead.filter(|_| i == 0) {
                    Some(lead) => {
                        self.distance = lead;
                        self.update_scaled_distance();
                    }
                    None => self.update_distance(pv, cur),
                }
            }
            let on = Some(offset_normal);
            let first_vertex = self.vertices.len();
            match cj {
                "miter" => {
                    join_normal = mult(join_normal, miter_length);
                    self.add_current_vertex(cur, join_normal, 0.0, 0.0, false, on, 0.0);
                }
                "flipbevel" => {
                    if miter_length > 100.0 {
                        join_normal = mult(nn, -1.0);
                    } else {
                        let bevel_length = miter_length * mag(add(pn, nn)) / mag(sub(pn, nn));
                        join_normal = mult(perp(join_normal), bevel_length * if turns_left { -1.0 } else { 1.0 });
                    }
                    self.add_current_vertex(cur, join_normal, 0.0, 0.0, false, on, fallback);
                    self.add_current_vertex(cur, mult(join_normal, -1.0), 0.0, 0.0, false, on, fallback);
                }
                "bevel" | "fakeround" => {
                    let offset = -(miter_length * miter_length - 1.0).sqrt();
                    let (oa, ob) = if turns_left { (offset, 0.0) } else { (0.0, offset) };
                    if prev_vertex.is_some() {
                        self.add_current_vertex(cur, pn, oa, ob, false, on, 0.0);
                    }
                    if cj == "fakeround" {
                        let n = ((approx_angle * 180.0 / std::f64::consts::PI) / DEG_PER_TRIANGLE).round() as i64;
                        for m in 1..n {
                            let mut t = m as f64 / n as f64;
                            if t != 0.5 {
                                let t2 = t - 0.5;
                                let a = 1.0904 + cos_angle * (-3.2452 + cos_angle * (3.55645 - cos_angle * 1.43519));
                                let b = 0.848013 + cos_angle * (-1.06021 + cos_angle * 0.215638);
                                t += t * t2 * (t - 1.0) * (a * t2 * t2 + b);
                            }
                            let e = mult(unit(add(mult(sub(nn, pn), t), pn)), if turns_left { -1.0 } else { 1.0 });
                            let (ox, oy) = if turns_left {
                                (-offset_normal[0], -offset_normal[1])
                            } else {
                                (offset_normal[0], offset_normal[1])
                            };
                            self.add_half_vertex(cur, e[0], e[1], ox, oy, false, turns_left);
                        }
                    }
                    if next_vertex.is_some() {
                        self.add_current_vertex(cur, nn, -oa, -ob, false, on, 0.0);
                    }
                }
                "butt" => self.add_current_vertex(cur, join_normal, 0.0, 0.0, false, on, 0.0),
                "square" => {
                    let o = if prev_vertex.is_some() { 1.0 } else { -1.0 };
                    self.add_current_vertex(cur, join_normal, o, o, false, on, 0.0);
                }
                "round" => {
                    if prev_vertex.is_some() {
                        self.add_current_vertex(cur, pn, 0.0, 0.0, false, on, fallback);
                        self.add_current_vertex(cur, pn, 1.0, 1.0, true, on, fallback);
                    }
                    if next_vertex.is_some() {
                        self.add_current_vertex(cur, nn, -1.0, -1.0, true, on, fallback);
                        self.add_current_vertex(cur, nn, 0.0, 0.0, false, on, fallback);
                    }
                }
                _ => {}
            }
            // A cached strip must yield the same solid centerline as the raw path,
            // even after a wider stroke has forced tessellation.
            if let Some(v) = self.vertices.get_mut(first_vertex) {
                v.set_source_point();
            }
            if is_sharp && i < len - 1 {
                let nv = next_vertex.unwrap();
                let l = dist(cur, nv);
                if l > 2.0 * sharp_corner_offset {
                    let d = mult(sub(nv, cur), sharp_corner_offset / l);
                    let new_cur = add(cur, [d[0].round(), d[1].round()]);
                    self.update_distance(cur, new_cur);
                    self.add_current_vertex(
                        new_cur,
                        nn,
                        0.0,
                        0.0,
                        false,
                        Some(offset_near_join(nn, offset_normal)),
                        fallback,
                    );
                    cur = new_cur;
                }
            }
            current = Some(cur);
        }
    }
}

/// Call `emit` with the points of a path and the distances that `Builder::add_line` gives its
/// vertices there, without building the strip. Consecutive calls can repeat a point where the
/// distance restarts.
pub(super) fn walk_distances(vertices: &[P], is_polygon: bool, overscaling: f64, mut emit: impl FnMut(P, f64)) {
    let Some(range) = trim_path(vertices, is_polygon) else { return };
    let vertices = &vertices[range];
    let len = vertices.len();
    let corner = sharp_corner_offset(overscaling);
    let mut distance = 0.0;
    let mut visit = |step: f64, p: P| {
        distance += step;
        // Stored as an integer of half the distance.
        emit(p, ((distance * 0.5) as i64 as f64) * 2.0);
        if distance > MAX_LINE_DISTANCE / 2.0 {
            distance = 0.0;
            emit(p, 0.0);
        }
    };
    // A segment and its length.
    let segment = |a: P, b: P| (sub(b, a), dist(a, b));
    let is_sharp = |(a, a_len): (P, f64), (b, b_len): (P, f64)| {
        // Most corners turn by less than 60 degrees, which needs no unit vectors.
        if a[0] * b[0] + a[1] * b[1] > 0.5 * a_len * b_len {
            return false;
        }
        let (a, b) = (perp(unit(a)), perp(unit(b)));
        let mut join = add(a, b);
        if join != [0.0, 0.0] {
            join = unit(join);
        }
        join[0] * b[0] + join[1] * b[1] < COS_HALF_SHARP_CORNER
    };
    // The segment before the current point, and where its undrawn part starts: at its first point or
    // at an extra one near a sharp corner.
    let mut before = is_polygon.then(|| segment(vertices[len - 2], vertices[0]));
    let mut from = is_polygon.then(|| (vertices[len - 2], before.unwrap().1));
    for (i, &cur) in vertices.iter().enumerate() {
        let next = if i < len - 1 { Some(vertices[i + 1]) } else { is_polygon.then(|| vertices[1]) };
        if next == Some(cur) {
            continue;
        }
        let after = next.map(|next| segment(cur, next));
        let sharp = before.zip(after).is_some_and(|(a, b)| is_sharp(a, b));
        // The extra point on the way to a point at a distance of `l`.
        let near = |end: P, l: f64| {
            (sharp && l > 2.0 * corner).then(|| {
                let d = mult(sub(end, cur), corner / l);
                [cur[0] + d[0].round(), cur[1] + d[1].round()]
            })
        };
        if let Some((start, rest)) = from {
            let extra = if i > 0 { near(start, rest) } else { None };
            if let Some(p) = extra {
                visit(dist(start, p), p);
            }
            visit(extra.map_or(rest, |p| dist(p, cur)), cur);
        } else {
            visit(0.0, cur);
        }
        let Some((next, after)) = next.zip(after) else { break };
        before = Some(after);
        from = Some((cur, after.1));
        if i < len - 1
            && let Some(p) = near(next, after.1)
        {
            visit(dist(cur, p), p);
            from = Some((p, dist(p, next)));
        }
    }
}

/// How much larger a tile is drawn than the source's last zoom level intends.
pub(super) fn overscaling(tile: &crate::tile::RenderTile) -> f64 {
    2f64.powi(tile.overscaled_z as i32 - tile.canonical.z as i32)
}

/// Tile units from a sharp corner to the extra vertices that `add_line` puts on its segments.
pub(super) fn sharp_corner_offset(overscaling: f64) -> f64 {
    if overscaling <= 16.0 { SHARP_CORNER_OFFSET * EXTENT / (512.0 * overscaling) } else { 0.0 }
}

/// How far an offset hairpin turns from its shortened corner to the normals of its segments.
pub(in crate::render) fn offset_fallback(miter_length: f64) -> f64 {
    ((miter_length - OFFSET_FALLBACK_START) / (OFFSET_FALLBACK_END - OFFSET_FALLBACK_START)).clamp(0.0, 1.0)
}

/// `offsetNormalNearJoin`: the vector `line-offset` moves a vertex on a segment close to a join
/// along, `normal` being the segment's unit normal and `offset_normal` the join's. The vertex moves
/// along the segment as far as the offset corner does, or a corner offset past it folds the offset
/// line back on itself, and stays one `line-offset` away from the segment.
pub(in crate::render) fn offset_near_join(normal: P, offset_normal: P) -> P {
    let across = offset_normal[0] * normal[0] + offset_normal[1] * normal[1];
    let mut along = sub(offset_normal, mult(normal, across));
    let max_along = (MAX_OFFSET_MITER_LENGTH * MAX_OFFSET_MITER_LENGTH - 1.0).sqrt();
    let len = (along[0] * along[0] + along[1] * along[1]).sqrt();
    if len > max_along {
        along = mult(along, max_along / len);
    }
    add(along, normal)
}

/// `addOffsetDistances`: per vertex, how much longer the `line-offset` line is than the line up to
/// it, per unit of offset (times the line's `linesofar` per distance if `scaled`), scaled by `k`.
/// Between two vertices of a segment, the offset line is longer by the change in how
/// far their offset vectors reach along it; the vertices of a join share a position and add nothing.
pub(super) fn for_each_offset_vertex(
    b: LineSlice<'_>,
    scaled: bool,
    k: f64,
    mut emit: impl FnMut(usize, &Vertex, f64),
) {
    for (idx, range) in b.path_ranges().enumerate() {
        let scale = if scaled { b.line_scales[idx] } else { 1.0 };
        let mut d = 0.0;
        let mut prev: Option<(P, P)> = None;
        for i in range {
            let v = &b.vertices[i];
            let side = if v.up() { -1.0 } else { 1.0 };
            let o = v.offset.map(|o| side * o as f64 / EXTRUDE_SCALE);
            if let Some((p, po)) = prev {
                let (dx, dy) = (v.pos[0] - p[0], v.pos[1] - p[1]);
                if dx != 0.0 || dy != 0.0 {
                    d += ((o[0] - po[0]) * dx + (o[1] - po[1]) * dy) / (dx * dx + dy * dy).sqrt();
                }
            }
            emit(i, v, d * scale * k);
            prev = Some((v.pos, o));
        }
    }
}

pub(super) fn offset_distances_into(b: LineSlice<'_>, scaled: bool, k: f64, out: &mut Vec<f64>) {
    out.clear();
    out.reserve(b.vertices.len());
    for_each_offset_vertex(b, scaled, k, |_, _, distance| out.push(distance));
}

#[cfg(test)]
pub(super) fn offset_distances(b: LineSlice<'_>, scaled: bool) -> Vec<f64> {
    let mut out = Vec::new();
    offset_distances_into(b, scaled, 1.0, &mut out);
    out
}

#[test]
fn quantize_matches_js_round_wrapping() {
    let check = |v: f64| {
        let rounded = crate::expression::js::round(EXTRUDE_SCALE * v) as i64;
        let expected = (rounded.wrapping_add(128).rem_euclid(256) - 128) as i8;
        assert_eq!(quantize(v), expected, "v={v}");
    };
    for k in -512..=512 {
        let tie = (k as f64 + 0.5) / EXTRUDE_SCALE;
        for v in [tie.next_down(), tie, tie.next_up()] {
            check(v);
        }
    }
    for v in [-0.0, 0.0, 1e16, -1e16, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        check(v);
    }
}

#[test]
fn distance_tables_stay_aligned_after_an_overflow_and_a_clip() {
    let mut b = Builder::default();
    let limit = LINESOFAR_MASK as f64 * 2.0;
    let single = |b: &mut Builder, d| {
        b.scaled_distance = d;
        b.add_half_vertex([0.0; 2], 0.0, 0.0, 0.0, 0.0, true, false);
    };
    let pair = |b: &mut Builder, d| {
        b.scaled_distance = d;
        b.add_current_vertex([0.0; 2], [0.5, 0.0], 0.0, 0.0, true, None, 0.0);
    };
    single(&mut b, limit - 1.0);
    assert!(b.linesofar_f64.is_empty());
    pair(&mut b, limit);
    assert_eq!(b.linesofar_f64, [limit - 2.0, limit, limit]);
    let [left, right] = [b.vertices[1], b.vertices[2]];
    assert!(left.round() && right.round() && !left.up() && right.up());
    assert_eq!([left.offset, right.offset], [[32, 0], [-31, 0]]);
    b.clip = Some((0.25, 0.75));
    b.clips.push(b.clip.unwrap());
    b.line_length = 100.0;
    pair(&mut b, 0.5);
    b.clip = None;
    single(&mut b, 7.0);
    assert_eq!(b.linesofar_f64, [limit - 2.0, limit, limit, 50.0, 50.0, 6.0]);
    assert_eq!(b.gradients, [(0.0, 0), (0.0, 0), (0.0, 0), (0.5, 1), (0.5, 1), (0.0, 1)]);
}
