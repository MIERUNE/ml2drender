//! Line layers: port of MapLibre's `LineBucket.addLine` geometry and the `line` shader.

use super::raster::{self, Rgba, Target};
use super::{BucketFeature, Ctx, EXTENT, Subset, TileFeatures, color, num, subset_in_tile};
use crate::expression::{Value, style::Paint};
use crate::mvt::GeomType;
use crate::style::Layer;
use std::ops::Range;
use std::rc::Rc;

const EXTRUDE_SCALE: f64 = 63.0;
const COS_HALF_SHARP_CORNER: f64 = 0.7933533402912352; // cos(75° / 2)
const SHARP_CORNER_OFFSET: f64 = 15.0;
const DEG_PER_TRIANGLE: f64 = 20.0;
const MAX_OFFSET_MITER_LENGTH: f64 = 2.0;
const OFFSET_FALLBACK_START: f64 = 3.0;
const OFFSET_FALLBACK_END: f64 = 8.0;
const MAX_LINE_DISTANCE: f64 = 32768.0; // 2^(15 - 1) / LINE_DISTANCE_SCALE (1/2)
const LINE_ATLAS_WIDTH: usize = 256;

#[derive(Clone, Copy)]
struct Vertex {
    pos: [f64; 2],
    /// Extrude vector and offset normal, quantized like the byte attributes (`quantize`).
    extrude: [i8; 2],
    offset: [i8; 2],
    round: bool,
    up: bool,
    /// One vertex per original point, excluding sharp-corner inserts and join fans.
    source_point: bool,
    linesofar: f64,
    /// Gradient texture coordinates: progress within the clip, and its row (1-based). The
    /// shader reads the progress as f32.
    uv_x: f32,
    split: u32,
}

#[derive(Default)]
struct Builder {
    vertices: Vec<Vertex>,
    /// Index of each line's first vertex, relative to `vertex_base`.
    line_starts: Vec<u32>,
    /// Each line's `linesofar` per unit of distance (`lineMetrics` clips scale it).
    line_scales: Vec<f64>,
    vertex_base: usize,
    distance: f64,
    /// `lineMetrics` clip of the current feature (geojson-vt start/end fractions).
    clip: Option<(f64, f64)>,
    clips: Vec<(f64, f64)>,
    total_distance: f64,
    scaled_distance: f64,
    max_line_length: f64,
}

#[derive(Clone, Copy)]
struct LineSlice<'a> {
    vertices: &'a [Vertex],
    line_starts: &'a [u32],
    line_scales: &'a [f64],
}

fn path_ranges(starts: &[u32], len: usize) -> impl Iterator<Item = Range<usize>> + Clone + '_ {
    starts.iter().enumerate().map(move |(i, &start)| {
        let end = starts.get(i + 1).map_or(len, |&next| next as usize);
        start as usize..end
    })
}

impl<'a> LineSlice<'a> {
    fn paths(self) -> impl Iterator<Item = &'a [Vertex]> + 'a {
        path_ranges(self.line_starts, self.vertices.len()).map(move |range| &self.vertices[range])
    }

    /// A fan at a round join can advance the same side repeatedly. Replay
    /// each strip in emission order and reset both sides between paths.
    fn triangles(self) -> impl Iterator<Item = [usize; 3]> + 'a {
        path_ranges(self.line_starts, self.vertices.len()).flat_map(move |range| {
            let mut sides = [None; 2];
            range.filter_map(move |i| {
                let [left, right] = sides;
                sides[self.vertices[i].up as usize] = Some(i);
                Some([left?, i, right?])
            })
        })
    }
}

type P = [f64; 2];

fn sub(a: P, b: P) -> P {
    [a[0] - b[0], a[1] - b[1]]
}
fn add(a: P, b: P) -> P {
    [a[0] + b[0], a[1] + b[1]]
}
fn mult(a: P, k: f64) -> P {
    [a[0] * k, a[1] * k]
}
fn mag(a: P) -> f64 {
    (a[0] * a[0] + a[1] * a[1]).sqrt()
}
fn unit(a: P) -> P {
    let m = mag(a);
    [a[0] / m, a[1] / m]
}
fn perp(a: P) -> P {
    [-a[1], a[0]]
}
fn dist(a: P, b: P) -> f64 {
    mag(sub(a, b))
}
fn js_round(v: f64) -> f64 {
    crate::expression::js::round(v)
}

/// `Math.round(63 * v)` as stored in the vertex attributes: the extrude bytes go into a
/// `Uint8Array` offset by 128 (decoded as `byte - 128`), `a_offset_normal` into an `Int8Array`.
/// Both wrap to the same signed byte; the shader divides it by 63 again.
fn quantize(v: f64) -> i8 {
    ((js_round(EXTRUDE_SCALE * v) as i64 + 128).rem_euclid(256) - 128) as i8
}

impl Builder {
    #[cfg(test)]
    fn as_slice(&self) -> LineSlice<'_> {
        LineSlice { vertices: &self.vertices, line_starts: &self.line_starts, line_scales: &self.line_scales }
    }

    #[allow(clippy::too_many_arguments)]
    fn add_half_vertex(&mut self, p: P, ex: f64, ey: f64, ox: f64, oy: f64, round: bool, up: bool) {
        let total =
            if self.clip.is_some() { self.scaled_distance * (MAX_LINE_DISTANCE - 1.0) } else { self.scaled_distance };
        // Stored as an integer of half the distance (LINE_DISTANCE_SCALE), decoded times two.
        let linesofar = ((total * 0.5) as i64 as f64) * 2.0;
        // A collapsed clip has a constant color and no distance along its ramp.
        let uv_x = match self.clip {
            Some((s, e)) if e != s => ((self.scaled_distance - s) / (e - s)) as f32,
            _ => 0.0,
        };
        let split = self.clips.len() as u32;
        self.vertices.push(Vertex {
            pos: p,
            extrude: [quantize(ex), quantize(ey)],
            offset: [quantize(ox), quantize(oy)],
            round,
            up,
            source_point: false,
            linesofar,
            uv_x,
            split,
        });
    }

    #[allow(clippy::too_many_arguments)]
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
        self.add_half_vertex(p, lx, ly, ox, oy, round, false);
        self.add_half_vertex(p, rx, ry, -ox, -oy, round, true);
        // The distance attribute has limited bits; restart it on long lines.
        if self.distance > MAX_LINE_DISTANCE / 2.0 && self.total_distance == 0.0 {
            self.distance = 0.0;
            self.update_scaled_distance();
            self.add_current_vertex(p, normal, end_left, end_right, round, offset_normal, fallback);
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

    #[allow(clippy::too_many_arguments)]
    fn add_line(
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
            self.clips.push(c);
            self.total_distance = vertices.windows(2).map(|w| dist(w[0], w[1])).sum();
            self.update_scaled_distance();
            self.max_line_length = self.max_line_length.max(self.total_distance);
        }
        self.line_scales.push(match self.clip {
            Some((s, e)) => (e - s) * (MAX_LINE_DISTANCE - 1.0) / self.total_distance,
            None => 1.0,
        });
        if join == "bevel" {
            miter_limit = 1.05;
        }
        let sharp_corner_offset =
            if overscaling <= 16.0 { SHARP_CORNER_OFFSET * EXTENT / (512.0 * overscaling) } else { 0.0 };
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
            let fallback = ((miter_length - OFFSET_FALLBACK_START) / (OFFSET_FALLBACK_END - OFFSET_FALLBACK_START))
                .clamp(0.0, 1.0);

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
                self.update_distance(pv, cur);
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
                v.source_point = true;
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

/// `offsetNormalNearJoin`: the vector `line-offset` moves a vertex on a segment close to a join
/// along, `normal` being the segment's unit normal and `offset_normal` the join's. The vertex moves
/// along the segment as far as the offset corner does, or a corner offset past it folds the offset
/// line back on itself, and stays one `line-offset` away from the segment.
fn offset_near_join(normal: P, offset_normal: P) -> P {
    let across = offset_normal[0] * normal[0] + offset_normal[1] * normal[1];
    let mut along = sub(offset_normal, mult(normal, across));
    let max_along = (MAX_OFFSET_MITER_LENGTH * MAX_OFFSET_MITER_LENGTH - 1.0).sqrt();
    let len = (along[0] * along[0] + along[1] * along[1]).sqrt();
    if len > max_along {
        along = mult(along, max_along / len);
    }
    add(along, normal)
}

// Layout needs to know whether a line is dashed before we know whether the tile has any lines.
struct DashEntry {
    lengths: Vec<f64>,
    round: bool,
    texture: std::cell::OnceCell<Dash>,
}

impl DashEntry {
    fn texture(&self) -> &Dash {
        self.texture.get_or_init(|| make_dash(&self.lengths, self.round))
    }
}

/// One line-atlas entry (`LineAtlas.addDash`): a signed-distance row (or 2n+1 rows for
/// round caps) of `LINE_ATLAS_WIDTH` texels, values offset by 128.
pub(super) struct Dash {
    rows: Vec<[u8; LINE_ATLAS_WIDTH]>,
    n: usize,
    full: bool,
    /// Sum of the dasharray, in line widths.
    length: f64,
}

struct DashRange {
    left: f64,
    right: f64,
    is_dash: bool,
    zero_length: bool,
}

fn dash_ranges(dasharray: &[f64], stretch: f64) -> Vec<DashRange> {
    let odd = dasharray.len() % 2 == 1;
    let mut ranges = Vec::with_capacity(dasharray.len());
    ranges.push(DashRange {
        left: if odd { -dasharray[dasharray.len() - 1] * stretch } else { 0.0 },
        right: dasharray[0] * stretch,
        is_dash: true,
        zero_length: dasharray[0] == 0.0,
    });
    let mut current = dasharray[0];
    let mut is_dash = true;
    for &d in &dasharray[1..] {
        is_dash = !is_dash;
        let left = current * stretch;
        current += d;
        ranges.push(DashRange { left, right: current * stretch, is_dash, zero_length: d == 0.0 });
    }
    ranges
}

fn make_dash(dasharray: &[f64], round: bool) -> Dash {
    let n = if round { 7 } else { 0 };
    let length: f64 = dasharray.iter().sum();
    let w = LINE_ATLAS_WIDTH;
    let mut rows = vec![[0u8; LINE_ATLAS_WIDTH]; 2 * n + 1];
    if length != 0.0 && !dasharray.is_empty() {
        let stretch = w as f64 / length;
        let mut ranges = dash_ranges(dasharray, stretch);
        let clamp = |v: f64| v.clamp(0.0, 255.0) as u8;
        if round {
            let half = stretch / 2.0;
            for y in -(n as i64)..=n as i64 {
                let row = &mut rows[(n as i64 + y) as usize];
                let dist_middle = y as f64 / n as f64 * (half + 1.0);
                let mut ci = 0;
                for (x, out) in row.iter_mut().enumerate() {
                    let x = x as f64;
                    if x / ranges[ci].right > 1.0 && ci + 1 < ranges.len() {
                        ci += 1;
                    }
                    let r = &ranges[ci];
                    let min_dist = (x - r.left).abs().min((x - r.right).abs());
                    let sd = if r.is_dash {
                        let edge = half - dist_middle.abs();
                        (min_dist * min_dist + edge * edge).sqrt()
                    } else {
                        half - (min_dist * min_dist + dist_middle * dist_middle).sqrt()
                    };
                    *out = clamp(sd + 128.0);
                }
            }
        } else {
            // Merge adjacent runs exposed by removing zero-length dashes or gaps.
            ranges.retain(|r| !r.zero_length);
            ranges.dedup_by(|next, prev| {
                if next.is_dash != prev.is_dash {
                    return false;
                }
                prev.right = next.right;
                true
            });
            if let (Some(first), Some(last)) = (ranges.first(), ranges.last())
                && first.is_dash == last.is_dash
            {
                let (fl, lr) = (last.left - w as f64, first.right + w as f64);
                let last_i = ranges.len() - 1;
                ranges[0].left = fl;
                ranges[last_i].right = lr;
            }
            let mut ci = 0;
            for (x, out) in rows[0].iter_mut().enumerate() {
                let x = x as f64;
                if x / ranges[ci].right > 1.0 && ci + 1 < ranges.len() {
                    ci += 1;
                }
                let r = &ranges[ci];
                let min_dist = (x - r.left).abs().min((x - r.right).abs());
                *out = clamp(if r.is_dash { min_dist } else { -min_dist } + 128.0);
            }
        }
    }
    // Removing zero-length gaps can leave a single continuous dash, e.g. [2, 0].
    let full = !round && rows[0].iter().all(|&v| v == 255);
    Dash { rows, n, full, length }
}

impl Dash {
    fn is_solid(&self, gamma: f32, floorwidth: f32) -> bool {
        // Even a full row can attenuate a thin stroke when smoothstep ends above 1.
        self.full && gamma > 0.0 && floorwidth > 0.0 && gamma / floorwidth <= 0.5
    }

    pub(super) fn coverage(&self, phase: f32, across: f32, gamma: f32) -> f32 {
        let sdf = self.sample(phase, self.n as f32 * (1.0 - across));
        raster::smoothstep(0.5 - gamma, 0.5 + gamma, sdf)
    }

    /// Bilinear `REPEAT` sample at texture x `u` (0..1 per period) and row offset `r` in
    /// 0..=2n, returning 0..1.
    #[inline]
    fn sample(&self, u: f32, r: f32) -> f32 {
        let w = LINE_ATLAS_WIDTH as f32;
        let tx = u * w - 0.5;
        let x0 = tx.floor();
        let fx = tx - x0;
        let a = (x0 as i64).rem_euclid(LINE_ATLAS_WIDTH as i64) as usize;
        // Wrap the next texel in integer space. If x0 is too large for f32 to represent
        // x0 + 1 exactly, tx has no fractional bits and the second texel has zero weight.
        let b = (a + 1) % LINE_ATLAS_WIDTH;
        let row = |y: usize| self.rows[y][a] as f32 * (1.0 - fx) + self.rows[y][b] as f32 * fx;
        // Branch on the atlas shape, which is constant across the stroke. A round cap
        // can hit row zero too, but testing its coordinate would branch per pixel.
        if self.n == 0 && !r.is_nan() {
            return row(0) / 255.0;
        }
        let r = r.clamp(0.0, (2 * self.n) as f32);
        let y0 = r as usize; // Clamped to nonnegative rows, so truncation gives the floor.
        let y1 = (y0 + 1).min(2 * self.n);
        let fy = r - y0 as f32;
        (row(y0) * (1.0 - fy) + row(y1) * fy) / 255.0
    }
}

/// A color ramp row per line clip (`renderColorRamp`), stored like MapLibre's texture:
/// unpremultiplied bytes, premultiplied with rounding on upload.
struct Gradient {
    width: usize,
    rows: Vec<Vec<[u8; 4]>>,
    nearest: bool,
}

impl Gradient {
    fn new(layer: &Layer, ctx: &Ctx, clips: &[(f64, f64)], width: usize) -> Gradient {
        let prop = layer.paint(crate::expression::style::Paint::LineGradient);
        let nearest = prop.is_step();
        let rows = clips
            .iter()
            .map(|&(start, end)| {
                (0..width)
                    .map(|i| {
                        let t = i as f64 / (width - 1) as f64;
                        let c = prop
                            .evaluate_color(&ctx.eval_context(f64::NAN).with_line_progress(start * (1.0 - t) + end * t))
                            .unwrap_or(crate::expression::color::Color::TRANSPARENT);
                        let [red, green, blue, alpha] = c.premultiplied_rgba();
                        let a = (alpha * 255.0).round();
                        let un = |v: f64| {
                            if alpha == 0.0 { 0.0 } else { (v * 255.0 / alpha).round().clamp(0.0, 255.0) }
                        };
                        let pm = |v: f64| (un(v) * a / 255.0).round() as u8;
                        [pm(red), pm(green), pm(blue), a as u8]
                    })
                    .collect()
            })
            .collect();
        Gradient { width, rows, nearest }
    }

    /// `CLAMP_TO_EDGE` sample of row `split` (1-based) at `u`.
    fn sample(&self, u: f32, split: usize) -> Rgba {
        let Some(row) = split.checked_sub(1).and_then(|r| self.rows.get(r)) else {
            return [0.0; 4];
        };
        // A zero-length clip has no normalized progress. Use its first texel.
        // Clamp before scaling so interpolation and the adjacent index stay finite.
        let u = if u.is_nan() { 0.0 } else { u.clamp(0.0, 1.0) };
        let w = self.width as f32;
        let texel = |i: i64| row[i.clamp(0, self.width as i64 - 1) as usize].map(|v| v as f32 / 255.0);
        if self.nearest {
            return texel((u * w).floor() as i64);
        }
        let t = u * w - 0.5;
        let i0 = t.floor();
        let f = t - i0;
        let (a, b) = (texel(i0 as i64), texel(i0 as i64 + 1));
        std::array::from_fn(|k| a[k] * (1.0 - f) + b[k] * f)
    }
}

const POLYGON_FLAG: u32 = 1 << 31;
const UNBOUNDED_I16: [i16; 4] = [i16::MIN, i16::MIN, i16::MAX, i16::MAX];

fn pack_tile_bounds(points: impl Iterator<Item = P>) -> [i16; 4] {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for [x, y] in points {
        if !(x.is_finite() && y.is_finite()) {
            return UNBOUNDED_I16;
        }
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    if min_x > max_x {
        return UNBOUNDED_I16;
    }
    let lo = f64::from(i16::MIN);
    let hi = f64::from(i16::MAX);
    let (l, t, r, b) = (min_x.floor(), min_y.floor(), max_x.ceil(), max_y.ceil());
    if l < lo || t < lo || r > hi || b > hi {
        return UNBOUNDED_I16;
    }
    [l as i16, t as i16, r as i16, b as i16]
}

#[inline]
fn bounds_i16_overlap(a: [i16; 4], b: [f32; 4]) -> bool {
    a == UNBOUNDED_I16
        || (f32::from(a[0]) <= b[2] && b[0] <= f32::from(a[2]) && f32::from(a[1]) <= b[3] && b[1] <= f32::from(a[3]))
}

/// Ranges within a bucket, in raw points or tessellated vertices and their path starts.
#[derive(Clone, Copy)]
struct FeatureLines {
    feature: u32,
    vertices_start: u32,
    vertices_end: u32,
    lines_start: u32,
    lines_end: u32,
    /// Outward-rounded tile-coordinate AABB `[left, top, right, bottom]` (`UNBOUNDED_I16` if out of range).
    bounds: [i16; 4],
}

impl FeatureLines {
    fn new(index: usize, polygon: bool, vertices: Range<usize>, lines: Range<usize>, bounds: [i16; 4]) -> Self {
        let index = u32::try_from(index).expect("too many line features");
        assert!(index & POLYGON_FLAG == 0, "too many line features");
        Self {
            feature: index | if polygon { POLYGON_FLAG } else { 0 },
            vertices_start: u32::try_from(vertices.start).expect("too many line vertices"),
            vertices_end: u32::try_from(vertices.end).expect("too many line vertices"),
            lines_start: u32::try_from(lines.start).expect("too many line paths"),
            lines_end: u32::try_from(lines.end).expect("too many line paths"),
            bounds,
        }
    }

    #[inline]
    fn feature_index(self) -> usize {
        (self.feature & !POLYGON_FLAG) as usize
    }

    #[inline]
    fn is_polygon(self) -> bool {
        (self.feature & POLYGON_FLAG) != 0
    }
}

/// Integral tile coordinates with an escape for exact, nonintegral values.
struct PackedPath {
    words: Box<[[i16; 2]]>,
    exceptions: Box<[P]>,
}

impl PackedPath {
    fn encode(points: &[P]) -> Option<Self> {
        // Keep small paths and buckets with more than 25% escapes uncompressed.
        if points.len() < 32 {
            return None;
        }
        let mut words = Vec::with_capacity(points.len());
        let mut exceptions = Vec::new();
        for &p in points {
            let q = p.map(|x| x as i16);
            if q[0] != i16::MIN && q.map(|x| f64::from(x).to_bits()) == p.map(f64::to_bits) {
                words.push(q);
            } else {
                let i = u16::try_from(exceptions.len()).ok()?;
                if exceptions.len() >= points.len() / 4 {
                    return None;
                }
                words.push([i16::MIN, i as i16]);
                exceptions.push(p);
            }
        }
        Some(Self { words: words.into_boxed_slice(), exceptions: exceptions.into_boxed_slice() })
    }

    #[inline]
    fn get(&self, k: usize) -> P {
        let [x, y] = self.words[k];
        if x == i16::MIN { self.exceptions[y as u16 as usize] } else { [x as f64, y as f64] }
    }
}

/// Raw tile points and the corresponding positions in the bucket's CRS.
/// Packing is only worthwhile when projection has already produced the offsets.
/// Other draws borrow the tile points directly and may compute the offsets later.
enum RawPoints {
    Plain { points: Vec<P>, crs: std::cell::OnceCell<super::CrsOffsets> },
    Packed { path: PackedPath, crs: super::CrsOffsets },
}

impl Default for RawPoints {
    fn default() -> Self {
        Self::Plain { points: Vec::new(), crs: Default::default() }
    }
}

impl RawPoints {
    fn new(mut points: Vec<P>, crs: Option<super::CrsOffsets>) -> Self {
        let offsets = std::cell::OnceCell::new();
        if let Some(mut crs) = crs {
            debug_assert_eq!(points.len(), crs.len());
            crs.shrink_to_fit();
            if let Some(path) = PackedPath::encode(&points) {
                return Self::Packed { path, crs };
            }
            let _ = offsets.set(crs);
        }
        points.shrink_to_fit();
        Self::Plain { points, crs: offsets }
    }

    fn slice<'a>(&'a self, range: Range<usize>, scratch: &'a mut Vec<P>) -> &'a [P] {
        match self {
            Self::Plain { points, .. } => &points[range],
            Self::Packed { path, .. } => {
                scratch.clear();
                scratch.extend(range.map(|k| path.get(k)));
                scratch
            }
        }
    }

    fn crs(&self, project: impl Fn(P) -> P) -> &super::CrsOffsets {
        match self {
            Self::Plain { points, crs } => crs.get_or_init(|| points.iter().copied().map(project).collect()),
            Self::Packed { crs, .. } => crs,
        }
    }

    /// Project straight into the draw buffer without unpacking a second copy.
    fn extend_screen(&self, out: &mut Vec<(P, P)>, range: Range<usize>, screen: impl Fn(usize, P) -> (P, P)) {
        match self {
            Self::Plain { points, .. } => out.extend(range.map(|k| screen(k, points[k]))),
            Self::Packed { path, .. } => out.extend(range.map(|k| screen(k, path.get(k)))),
        }
    }

    #[cfg(test)]
    fn cache_bytes(&self) -> usize {
        match self {
            Self::Plain { points, crs } => {
                crate::cache_profile::bytes(points) + crs.get().map_or(0, super::CrsOffsets::cache_bytes)
            }
            Self::Packed { path, crs } => {
                size_of_val(&*path.words) + size_of_val(&*path.exceptions) + crs.cache_bytes()
            }
        }
    }
}

#[derive(Default)]
struct RawLines {
    points: RawPoints,
    /// Start index of each path relative to its feature's first point.
    path_starts: Vec<u32>,
    lines: Vec<FeatureLines>,
}

impl RawLines {
    fn paths<'a>(&'a self, fl: FeatureLines, scratch: &'a mut Vec<P>) -> impl Iterator<Item = &'a [P]> + Clone {
        let range = fl.vertices_start as usize..fl.vertices_end as usize;
        let points = self.points.slice(range, scratch);
        let starts = &self.path_starts[fl.lines_start as usize..fl.lines_end as usize];
        path_ranges(starts, points.len()).map(move |range| &points[range])
    }

    /// The paths' ranges in `points`.
    fn ranges(&self, fl: FeatureLines) -> impl Iterator<Item = Range<usize>> + Clone + '_ {
        let base = fl.vertices_start as usize;
        let starts = &self.path_starts[fl.lines_start as usize..fl.lines_end as usize];
        path_ranges(starts, fl.vertices_end as usize - base).map(move |r| base + r.start..base + r.end)
    }
}

struct TessellatedLines {
    /// Flattened vertices and per-line metadata for all features in this bucket.
    vertices: Vec<Vertex>,
    /// First vertex index of each line, relative to its feature's vertex slice.
    line_starts: Vec<u32>,
    line_scales: Vec<f64>,
    /// Built line ranges, by index into `features`.
    lines: Vec<FeatureLines>,
    /// `lineMetrics` clips of all lines; the gradient texture covers the whole tile bucket.
    clips: Vec<(f64, f64)>,
    max_line_length: f64,
    /// The vertices in the CRS of the bucket's key, from the first projected draw.
    crs: std::cell::OnceCell<CrsPoints>,
}

/// One point for each run of vertices at the same place, and where each of `lines` starts in them.
struct CrsPoints {
    points: super::CrsOffsets,
    starts: Box<[u32]>,
}

impl TessellatedLines {
    fn crs_points(&self, to_crs: impl Fn(P) -> P) -> &CrsPoints {
        self.crs.get_or_init(|| {
            let mut points = super::CrsOffsets::default();
            let starts = self.lines.iter().map(|&fl| {
                let start = points.len() as u32;
                let mut last = None;
                for v in self.slice(fl).vertices {
                    if last.replace(v.pos) != Some(v.pos) {
                        points.push(to_crs(v.pos));
                    }
                }
                start
            });
            let starts = starts.collect();
            points.shrink_to_fit();
            CrsPoints { points, starts }
        })
    }

    fn from_builder(mut b: Builder, mut lines: Vec<FeatureLines>) -> Self {
        // The bucket outlives this render. Drop the growth slack once for the whole tile.
        b.vertices.shrink_to_fit();
        b.line_starts.shrink_to_fit();
        b.line_scales.shrink_to_fit();
        b.clips.shrink_to_fit();
        lines.shrink_to_fit();
        Self {
            vertices: b.vertices,
            line_starts: b.line_starts,
            line_scales: b.line_scales,
            lines,
            clips: b.clips,
            max_line_length: b.max_line_length,
            crs: Default::default(),
        }
    }

    fn slice(&self, fl: FeatureLines) -> LineSlice<'_> {
        LineSlice {
            vertices: &self.vertices[fl.vertices_start as usize..fl.vertices_end as usize],
            line_starts: &self.line_starts[fl.lines_start as usize..fl.lines_end as usize],
            line_scales: &self.line_scales[fl.lines_start as usize..fl.lines_end as usize],
        }
    }
}

enum LineGeom {
    /// Compact raw polylines for thin-line segment rasterization; promoted in-place
    /// to `Tessellated` only if a draw needs triangles (thick, dashed, pattern, gradient,
    /// offset, or warped projection).
    Raw(RawLines),
    Tessellated(TessellatedLines),
}

/// Raw and tessellated paths ignore duplicate endpoints and degenerate lines.
fn trim_path(vertices: &[P], is_polygon: bool) -> Option<Range<usize>> {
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

/// A line layer's features in one tile (`LineBucket`).
struct LineBucket {
    features: Vec<BucketFeature>,
    geom: std::cell::RefCell<LineGeom>,
    overscaling: f64,
    bounds: [f64; 4],
}

impl super::GeometryBucket for LineBucket {
    fn bounds(&self) -> [f64; 4] {
        self.bounds
    }
}

#[cfg(test)]
pub(super) fn cache_bytes(bucket: &dyn std::any::Any) -> usize {
    use crate::cache_profile::bytes;
    let b = bucket.downcast_ref::<LineBucket>().expect("unsupported replay bucket");
    bytes(&b.features)
        + match &*b.geom.borrow() {
            LineGeom::Raw(g) => g.points.cache_bytes() + bytes(&g.path_starts) + bytes(&g.lines),
            LineGeom::Tessellated(g) => {
                bytes(&g.vertices)
                    + bytes(&g.line_starts)
                    + bytes(&g.line_scales)
                    + bytes(&g.lines)
                    + bytes(&g.clips)
                    + g.crs.get().map_or(0, |c| c.points.cache_bytes() + std::mem::size_of_val(&*c.starts))
            }
        }
}

impl LineBucket {
    fn is_empty(&self) -> bool {
        match &*self.geom.borrow() {
            LineGeom::Raw(raw) => raw.lines.is_empty(),
            LineGeom::Tessellated(tess) => tess.lines.is_empty(),
        }
    }

    fn ensure_tessellated(&self, layer: &Layer, ctx: &Ctx, tile: &crate::tile::RenderTile) {
        let mut geom = self.geom.borrow_mut();
        if matches!(&*geom, LineGeom::Tessellated(_)) {
            return;
        }
        let LineGeom::Raw(raw) = std::mem::replace(&mut *geom, LineGeom::Raw(RawLines::default())) else {
            unreachable!();
        };
        let l = |name| ctx.layout(layer, name, None, tile);
        let join = l(crate::expression::style::Layout::LineJoin);
        let cap = l(crate::expression::style::Layout::LineCap);
        let miter = num(&l(crate::expression::style::Layout::LineMiterLimit));
        let round = num(&l(crate::expression::style::Layout::LineRoundLimit));
        let join_str = join.as_str().unwrap_or("miter");
        let cap_str = cap.as_str().unwrap_or("butt");
        let mut b = Builder::default();
        let mut lines = Vec::with_capacity(raw.lines.len());
        let mut unpacked = Vec::new();
        for fl in &raw.lines {
            let vertices_start = b.vertices.len();
            let lines_start = b.line_starts.len();
            b.vertex_base = vertices_start;
            for path in raw.paths(*fl, &mut unpacked) {
                b.add_line(path, fl.is_polygon(), join_str, cap_str, miter, round, self.overscaling);
            }
            if b.vertices.len() > vertices_start {
                lines.push(FeatureLines::new(
                    fl.feature_index(),
                    fl.is_polygon(),
                    vertices_start..b.vertices.len(),
                    lines_start..b.line_starts.len(),
                    fl.bounds,
                ));
            }
        }
        drop(raw);
        *geom = LineGeom::Tessellated(TessellatedLines::from_builder(b, lines));
    }

    fn new(layer: &Layer, ctx: &Ctx, tf: &TileFeatures, prefer_raw: bool) -> Self {
        let mut features = ctx.bucket_features(layer, tf, Some("line-sort-key"));
        let mut paths = super::BucketPaths::default();
        let overscaling = 2f64.powi(tf.tile.overscaled_z as i32 - tf.tile.canonical.z as i32);
        let shared_layout = ["line-join", "line-cap", "line-miter-limit", "line-round-limit"]
            .iter()
            .all(|&name| layer.layout(name).is_feature_constant());

        // Raw polylines avoid `Builder::add_line` and store ~10× less memory when no feature
        // carries `lineMetrics` clips (which `line-gradient` needs during tessellation).
        let can_raw = prefer_raw
            && shared_layout
            && !features
                .iter()
                .filter(|f| matches!(f.ty, GeomType::LineString | GeomType::Polygon))
                .any(|f| f.feature.properties.contains_key(crate::geojson::CLIP_START));

        if can_raw {
            let mut points = Vec::new();
            let mut path_starts = Vec::new();
            let mut lines = Vec::new();
            // Densifying has projected most points. Keep them for the first draw, unless a cubic
            // stood in for the projection.
            let warp = ctx.transform.warp().filter(|w| !w.is_globe() && ctx.tile_cubic(w, &tf.tile).is_none());
            let mut crs = super::CrsOffsets::default();
            for (i, f) in
                features.iter().enumerate().filter(|(_, f)| matches!(f.ty, GeomType::LineString | GeomType::Polygon))
            {
                let is_polygon = f.ty == GeomType::Polygon;
                let points_start = points.len();
                let paths_start = path_starts.len();
                paths.load(ctx, tf, f);
                for (k, line) in paths.iter().enumerate() {
                    if let Some(range) = trim_path(line, is_polygon) {
                        if let Some(warp) = warp {
                            let project = Ctx::tile_projector(warp, &tf.tile);
                            for (&q, &p) in paths.path_crs(k)[range.clone()].iter().zip(&line[range.clone()]) {
                                crs.push(if q == super::UNPROJECTED { project(p) } else { q });
                            }
                        }
                        path_starts
                            .push(u32::try_from(points.len() - points_start).expect("too many line points in feature"));
                        points.extend_from_slice(&line[range]);
                    }
                }
                if points.len() > points_start {
                    let bounds = pack_tile_bounds(points[points_start..].iter().copied());
                    lines.push(FeatureLines::new(
                        i,
                        is_polygon,
                        points_start..points.len(),
                        paths_start..path_starts.len(),
                        bounds,
                    ));
                }
            }
            compact_features(&mut features, &mut lines, ctx.keeps_bucket_features(layer));
            path_starts.shrink_to_fit();
            lines.shrink_to_fit();
            let bounds = super::point_bounds(points.iter());
            let raw = RawLines { points: RawPoints::new(points, warp.map(|_| crs)), path_starts, lines };
            return Self { features, geom: std::cell::RefCell::new(LineGeom::Raw(raw)), overscaling, bounds };
        }

        let layout = |f| {
            let l = |name| ctx.layout(layer, name, f, &tf.tile);
            (
                l(crate::expression::style::Layout::LineJoin),
                l(crate::expression::style::Layout::LineCap),
                num(&l(crate::expression::style::Layout::LineMiterLimit)),
                num(&l(crate::expression::style::Layout::LineRoundLimit)),
            )
        };
        let shared = shared_layout.then(|| layout(None));
        let mut b = Builder::default();
        let mut lines = Vec::new();
        for (i, f) in
            features.iter().enumerate().filter(|(_, f)| matches!(f.ty, GeomType::LineString | GeomType::Polygon))
        {
            let props = &f.feature.properties;
            b.clip = match (props.get(crate::geojson::CLIP_START), props.get(crate::geojson::CLIP_END)) {
                (Some(s), Some(e)) => Some((num(&s.to_value()), num(&e.to_value()))),
                _ => None,
            };
            let local;
            let (join, cap, miter, round) = match &shared {
                Some(values) => values,
                None => {
                    local = layout(Some(f));
                    &local
                }
            };
            let vertices_start = b.vertices.len();
            let lines_start = b.line_starts.len();
            b.vertex_base = vertices_start;
            paths.load(ctx, tf, f);
            for line in paths.iter() {
                b.add_line(
                    line,
                    f.ty == GeomType::Polygon,
                    join.as_str().unwrap_or("miter"),
                    cap.as_str().unwrap_or("butt"),
                    *miter,
                    *round,
                    overscaling,
                );
            }
            if b.vertices.len() > vertices_start {
                let bounds = pack_tile_bounds(b.vertices[vertices_start..].iter().map(|v| v.pos));
                lines.push(FeatureLines::new(
                    i,
                    f.ty == GeomType::Polygon,
                    vertices_start..b.vertices.len(),
                    lines_start..b.line_starts.len(),
                    bounds,
                ));
            }
        }
        compact_features(&mut features, &mut lines, ctx.keeps_bucket_features(layer));
        Self {
            features,
            bounds: super::point_bounds(b.vertices.iter().map(|v| &v.pos)),
            geom: std::cell::RefCell::new(LineGeom::Tessellated(TessellatedLines::from_builder(b, lines))),
            overscaling,
        }
    }
}

// Apply the GL JS query offset at the intersection of neighboring offset
// segments. Keep endpoints on their own normal and ignore repeated vertices.
fn offset_path(points: impl Iterator<Item = P>, offset: f64) -> impl Iterator<Item = (P, P)> {
    let mut last = None;
    let mut points = points.filter(move |&p| last.replace(p) != Some(p)).peekable();
    let mut incoming = [0., 0.];
    std::iter::from_fn(move || {
        let point = points.next()?;
        if offset == 0. {
            return Some((point, [0., 0.]));
        }
        let outgoing = points.peek().map_or([0., 0.], |&p| perp(unit(sub(p, point))));
        let sum = add(incoming, outgoing);
        incoming = outgoing;
        let len = mag(sum);
        let normal = if len == 0. { [0., 0.] } else { mult(sum, 1. / len) };
        let dot = normal[0] * outgoing[0] + normal[1] * outgoing[1];
        Some((point, mult(normal, if dot == 0. { offset } else { offset / dot })))
    })
}

impl LineBucket {
    // Index each source path once before any thin-line drawing or fallback.
    // Tessellation can insert extra vertices at sharp corners and round joins.
    #[allow(clippy::too_many_arguments)]
    fn capture(
        &self,
        index: &mut crate::FeatureIndex,
        layer: &Layer,
        ctx: &Ctx,
        tf: &TileFeatures,
        tr: P,
        shared: Option<LinePaint>,
        subset: Subset,
    ) {
        index.begin_tile(tf.mask);
        let transform = ctx.transform;
        let to_world = ctx.tile_to_world(&tf.tile);
        let globe = transform.warp().filter(|w| w.is_globe());
        let world_range = if globe.is_none() { transform.warp().and_then(|w| w.world_range(&tf.tile)) } else { None };
        let px_scale = world_range.map(|_| EXTENT / ctx.tile_px(&tf.tile));
        let dimensions = |f: &BucketFeature| {
            let value = |key| num(&ctx.paint(layer, key, Some(f), &tf.tile));
            let (width, gap, offset) = match shared {
                Some(p) => (p.width, p.gap, p.offset),
                None => (value(Paint::LineWidth), value(Paint::LineGapWidth), value(Paint::LineOffset)),
            };
            let half = if gap > 0. { gap / 2. + width } else { width / 2. };
            (if width > 0. { half * transform.pixel_ratio } else { 0. }, offset)
        };
        let project = |(p, delta): (P, P)| {
            let w = to_world(p);
            let shift = if let Some(warp) = globe
                && delta != [0., 0.]
            {
                let correction = warp.globe_pitched_correction(mult(w, 1. / transform.world_size));
                add(tr, mult(delta, correction))
            } else {
                add(tr, delta)
            };
            // The z0 antimeridian clip is local to this tile. The camera can
            // display a wrapped copy whose world x lies outside [0, world_size].
            // A globe draws the buffer where a stroke crosses the antimeridian. The tile
            // masks keep the two sides apart.
            if let (Some([lo, hi]), Some(scale)) = (world_range, px_scale)
                && !(lo..=hi).contains(&(p[0] + shift[0] * scale))
            {
                return None;
            }
            transform.on_map(add(w, shift))
        };
        let geom = self.geom.borrow();
        let lines = match &*geom {
            LineGeom::Raw(raw) => &raw.lines,
            LineGeom::Tessellated(tess) => &tess.lines,
        };
        let mut unpacked = Vec::new();
        let mut add_feature = |fl: FeatureLines| {
            let f = &self.features[fl.feature_index()];
            let (radius, offset) = dimensions(f);
            match &*geom {
                LineGeom::Raw(raw) => {
                    for path in raw.paths(fl, &mut unpacked) {
                        index.line_path(offset_path(path.iter().copied(), offset).map(project), radius);
                    }
                }
                LineGeom::Tessellated(tess) => {
                    for vertices in tess.slice(fl).paths() {
                        let path = vertices.iter().filter(|v| v.source_point).map(|v| v.pos);
                        index.line_path(offset_path(path, offset).map(project), radius);
                    }
                }
            }
            index.finish_feature(tf, f);
        };
        let Some(subset) = subset else {
            return lines.iter().copied().for_each(add_feature);
        };
        for (_, source_index) in subset {
            if let Ok(feature) = self.features.binary_search_by_key(source_index, |f| f.index)
                && let Ok(i) = lines.binary_search_by_key(&feature, |fl| fl.feature_index())
            {
                add_feature(lines[i]);
            }
        }
    }

    #[cfg(feature = "scene-capture")]
    #[allow(clippy::too_many_arguments)]
    fn capture_scene(
        &self,
        scene: &mut crate::Scene,
        layer: &Layer,
        ctx: &Ctx,
        tf: &TileFeatures,
        tr: P,
        shared: Option<LinePaint>,
        clip: [usize; 4],
    ) {
        let transform = ctx.transform;
        let to_world = ctx.tile_to_world(&tf.tile);
        let globe = transform.warp().filter(|w| w.is_globe());
        let project = |(p, delta): (P, P)| {
            let w = to_world(p);
            let shift = if let Some(warp) = globe
                && delta != [0., 0.]
            {
                let correction = warp.globe_pitched_correction(mult(w, 1. / transform.world_size));
                add(tr, mult(delta, correction))
            } else {
                add(tr, delta)
            };
            if globe.is_some()
                && tf.tile.canonical.z == 0
                && !(0.0..=EXTENT).contains(&(p[0] + shift[0] * EXTENT / ctx.tile_px(&tf.tile)))
            {
                return None;
            }
            transform.on_map(add(w, shift))
        };
        let paint_of = |f: &BucketFeature| -> Option<LinePaint> {
            if let Some(p) = shared {
                return Some(p);
            }
            let p = |name| ctx.paint(layer, name, Some(f), &tf.tile);
            let opacity = num(&p(Paint::LineOpacity));
            if opacity < MIN_OPACITY {
                return None;
            }
            Some(LinePaint {
                opacity,
                width: num(&p(Paint::LineWidth)),
                gap: num(&p(Paint::LineGapWidth)),
                offset: num(&p(Paint::LineOffset)),
                blur: num(&p(Paint::LineBlur)),
                c: color(&p(Paint::LineColor), opacity),
            })
        };
        match &*self.geom.borrow() {
            LineGeom::Raw(raw) => {
                let mut unpacked = Vec::new();
                for &fl in &raw.lines {
                    let f = &self.features[fl.feature_index()];
                    let Some(lp) = paint_of(f) else { continue };
                    let w = lp.width * transform.pixel_ratio;
                    let c = crate::scene::rgba8(lp.c);
                    for path in raw.paths(fl, &mut unpacked) {
                        scene.push_line(c, w, offset_path(path.iter().copied(), lp.offset).map(project), clip);
                    }
                }
            }
            LineGeom::Tessellated(tess) => {
                for &fl in &tess.lines {
                    let f = &self.features[fl.feature_index()];
                    let Some(lp) = paint_of(f) else { continue };
                    let w = lp.width * transform.pixel_ratio;
                    let c = crate::scene::rgba8(lp.c);
                    for vertices in tess.slice(fl).paths() {
                        let path = vertices.iter().filter(|v| v.source_point).map(|v| v.pos);
                        scene.push_line(c, w, offset_path(path, lp.offset).map(project), clip);
                    }
                }
            }
        }
    }
}

// Feature-independent paint reads only one feature for the whole layout group.
fn compact_features(features: &mut Vec<BucketFeature>, lines: &mut [FeatureLines], keep_all: bool) {
    if lines.is_empty() {
        features.clear();
    } else if !keep_all {
        let first = lines[0];
        features.swap(0, first.feature_index());
        features.truncate(1);
        for fl in lines {
            fl.feature &= POLYGON_FLAG;
        }
    }
    features.shrink_to_fit();
}

const MIN_OPACITY: f64 = 0.01;

impl LineGeom {
    fn len(&self) -> usize {
        match self {
            LineGeom::Raw(raw) => raw.lines.len(),
            LineGeom::Tessellated(tess) => tess.lines.len(),
        }
    }
}

/// How far a thin line may move when a projected view leaves out some of its points. World views
/// have many segments per pixel, and each costs a join and a few rows.
const SIMPLIFY_PX: f64 = 0.05;

/// A tile in a PROJJSON view, for `PathPainter`.
struct WarpedTile<'a> {
    warp: &'a crate::reproject::Warp,
    /// Mercator (world = 1) of the tile's corner, and its size.
    origin: P,
    size: f64,
    /// Whether this is the copy of the tile on the map, the same for every camera.
    cacheable: bool,
    /// `Warp::world_range`.
    range: Option<[f64; 2]>,
}

impl<'a> WarpedTile<'a> {
    fn new(warp: &'a crate::reproject::Warp, tile: &crate::tile::RenderTile) -> Self {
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

    fn to_crs(&self, p: P) -> P {
        self.warp.world_to_crs([self.origin[0] + p[0] * self.size, self.origin[1] + p[1] * self.size])
    }

    /// Draw feature `i` of a bucket, leaving out what the triangle strip leaves out: segments to
    /// points off the map, and those across a singularity of the projection (`bent`).
    #[allow(clippy::too_many_arguments)]
    fn draw_feature(
        &self,
        painter: &super::line_segment::PathPainter,
        target: &mut Target,
        mask: Option<&raster::Mask>,
        geom: &LineGeom,
        i: usize,
        path: &mut Vec<(P, P)>,
        scratch: &mut super::line_segment::Scratch,
    ) {
        let cache = self.cacheable;
        let screen = |p: P, crs: Option<P>| (p, self.warp.crs_to_screen(crs.unwrap_or_else(|| self.to_crs(p))));
        match geom {
            LineGeom::Raw(raw) => {
                let fl = raw.lines[i];
                let crs = cache.then(|| raw.points.crs(|p| self.to_crs(p)));
                for range in raw.ranges(fl) {
                    path.clear();
                    raw.points.extend_screen(path, range, |k, p| screen(p, crs.map(|c| c.get(k))));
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
                        if v.source_point {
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
        painter: &super::line_segment::PathPainter,
        target: &mut Target,
        mask: Option<&raster::Mask>,
        path: &[(P, P)],
        is_polygon: bool,
        scratch: &mut super::line_segment::Scratch,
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
        painter: &super::line_segment::PathPainter,
        target: &mut Target,
        mask: Option<&raster::Mask>,
        path: &[(P, P)],
        cut: [bool; 2],
        is_polygon: bool,
        scratch: &mut super::line_segment::Scratch,
    ) {
        let visible = |s: P| s[0].is_finite() && s[1].is_finite();
        let joined = |&[(a, sa), (b, sb)]: &[(P, P); 2]| {
            visible(sa)
                && visible(sb)
                && !super::bent(|q| self.warp.crs_to_screen(self.to_crs(q)), a, b, sa, sb, super::BENT_MIN)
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

fn shared_line_dims(layer: &Layer, ctx: &Ctx) -> Option<LinePaint> {
    (!ctx.has_paint_transition(layer.index)
        && [Paint::LineWidth, Paint::LineGapWidth, Paint::LineOffset]
            .iter()
            .all(|&k| layer.paint(k).is_feature_constant()))
    .then(|| {
        let dummy = super::dummy_tile();
        LinePaint {
            opacity: 1.0,
            width: num(&ctx.paint(layer, Paint::LineWidth, None, &dummy)),
            gap: num(&ctx.paint(layer, Paint::LineGapWidth, None, &dummy)),
            offset: num(&ctx.paint(layer, Paint::LineOffset, None, &dummy)),
            blur: 0.0,
            c: [0.0; 4],
        }
    })
}

pub(super) fn query_line(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    subset: Subset,
    index: &mut crate::FeatureIndex,
) {
    let shared_dims = shared_line_dims(layer, ctx);
    for tf in tiles {
        let subset = subset_in_tile(subset, tf.tile);
        if subset.is_some_and(<[_]>::is_empty) {
            continue;
        }
        let tile_clip = tf.mask.rectangle_clip(clip).unwrap_or(clip);
        if tile_clip[0] >= tile_clip[2] || tile_clip[1] >= tile_clip[3] {
            continue;
        }
        let cached = tf.cached_geometry::<LineBucket>(layer, ctx, 0.0, false);
        if cached.as_deref().is_some_and(LineBucket::is_empty) {
            continue;
        }
        if cached.is_none() && ctx.known_empty(layer, tf.tile) {
            tf.store_geometry(layer, ctx, 0.0, false, LineBucket::new(layer, ctx, tf, true));
            continue;
        }
        let bucket = match cached {
            Some(bucket) => bucket,
            None => {
                let bucket = tf.store_geometry(layer, ctx, 0.0, false, LineBucket::new(layer, ctx, tf, true));
                if bucket.is_empty() {
                    continue;
                }
                bucket
            }
        };
        let tr = ctx.translate(layer, "line", &tf.tile);
        bucket.capture(index, layer, ctx, tf, tr, shared_dims, subset);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn draw_line(
    target: &mut Target,
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    source_maxzoom: u8,
    map_max_zoom: f64,
    has_gradient: bool,
    has_pattern: bool,
    mut queries: Option<&mut crate::FeatureIndex>,
    mut pad_hint: Option<super::PaintPadHint<'_>>,
    #[cfg(feature = "scene-capture")] mut scene: Option<&mut crate::Scene>,
) {
    if let Some(index) = &mut queries {
        index.begin_layer(layer, target.clip);
    }
    let dpr = ctx.transform.pixel_ratio;
    let keys = [
        Paint::LineOpacity,
        Paint::LineWidth,
        Paint::LineGapWidth,
        Paint::LineOffset,
        Paint::LineBlur,
        Paint::LineColor,
    ];
    let transitioning = ctx.has_paint_transition(layer.index);
    let shared_paint = !transitioning && keys.iter().all(|&key| layer.paint(key).is_feature_constant());
    let shared_dims = shared_line_dims(layer, ctx);
    let shared_layout = ["line-join", "line-cap", "line-miter-limit", "line-round-limit"]
        .iter()
        .all(|&name| layer.layout(name).is_feature_constant());
    let pattern_prop = layer.paint(Paint::LinePattern);
    let const_pattern = (has_pattern && pattern_prop.is_feature_constant()).then(|| {
        let dummy = super::dummy_tile();
        let v = ctx.eval(pattern_prop, None, &dummy, ctx.transform.zoom.floor());
        super::pattern::image_name(&v).and_then(|n| ctx.images.get(n))
    });
    let floor_zoom = ctx.transform.zoom.floor();
    let const_floor_width = (!transitioning && layer.paint(Paint::LineWidth).is_feature_constant()).then(|| {
        let dummy = super::dummy_tile();
        num(&ctx.eval_paint(layer, layer.paint(Paint::LineWidth), None, &dummy, floor_zoom))
    });
    let env = ctx.eval_environment(ctx.transform.zoom);
    let mut scan = None;
    // Dash textures by dasharray and cap (MapLibre's LineAtlas).
    let mut dashes = Vec::new();
    let dash = layer.paint(crate::expression::style::Paint::LineDasharray);
    let shared_dash = dash.is_feature_constant();
    let is_mercator = ctx.transform.warp().is_none();
    let projected = ctx.transform.warp().filter(|w| !w.is_globe());
    let bounded_projection = projected.is_some_and(|w| w.bounded_aspect());
    let can_thin_base = !target.counting_fragments() && !has_gradient && !has_pattern && dpr > 0.0 && dpr.is_finite();
    let can_thin_layer = can_thin_base && is_mercator;
    let mut seg_scratch = super::line_segment::Scratch::default();
    let mut vertex_scratch = VertexScratch::default();
    let mut warped_scratch = Vec::new();
    let mut unpacked = Vec::new();
    for tf in tiles {
        let (tile_clip, tile_row_mask) = match tf.mask.rectangle_clip(target.clip) {
            Some(clip) => (clip, None),
            None => (target.clip, Some(tf.mask)),
        };
        if tile_clip[0] >= tile_clip[2] || tile_clip[1] >= tile_clip[3] {
            continue;
        }
        // An empty layout stays empty until its bucket is invalidated. Skip
        // translation, paint, dash textures and thin-line setup on that tile.
        let cached = tf.cached_geometry::<LineBucket>(layer, ctx, 0.0, false);
        if cached.as_deref().is_some_and(LineBucket::is_empty) {
            continue;
        }
        // The group's filter pass may already show that no feature matches. Do not start one here:
        // a transparent layer below never needs it.
        if cached.is_none() && ctx.known_empty(layer, tf.tile) {
            tf.store_geometry(layer, ctx, 0.0, false, LineBucket::new(layer, ctx, tf, true));
            continue;
        }
        let tile_smooth = bounded_projection && ctx.smooth_tile(&tf.tile);
        let tile_quad = if tile_smooth { ctx.tile_screen_quad(&tf.tile) } else { None };
        let tr = ctx.translate(layer, "line", &tf.tile);
        let can_thin_tile = can_thin_layer || (can_thin_base && tile_quad.is_some() && tr == [0.0, 0.0]);
        // Layout lives in the bucket. Paint can change at fractional zooms even when the bucket is reused.
        let paint = |f: Option<&BucketFeature>| {
            let p = |name| ctx.paint(layer, name, f, &tf.tile);
            let opacity = num(&p(crate::expression::style::Paint::LineOpacity));
            if opacity < MIN_OPACITY {
                return None;
            }
            Some(LinePaint {
                opacity,
                width: num(&p(crate::expression::style::Paint::LineWidth)),
                gap: num(&p(crate::expression::style::Paint::LineGapWidth)),
                offset: num(&p(crate::expression::style::Paint::LineOffset)),
                blur: num(&p(crate::expression::style::Paint::LineBlur)),
                c: color(&p(crate::expression::style::Paint::LineColor), opacity),
            })
        };
        let shared = shared_paint.then(|| paint(None)).flatten();
        let transparent = shared_paint && shared.is_none();
        if transparent && queries.is_none() {
            continue;
        }
        // Patterns take over the whole layer. Dashes use the integer camera zoom.
        let dash_index = |dashes: &mut Vec<DashEntry>, f: Option<&BucketFeature>| {
            let Value::Array(a) = ctx.eval_paint(layer, dash, f, &tf.tile, floor_zoom) else {
                return None;
            };
            if a.is_empty() {
                return None;
            }
            // A non-data-driven dasharray uses the layer's cap only if that is constant too.
            let round = (!shared_dash || layer.layout(crate::expression::style::Layout::LineCap).is_feature_constant())
                && ctx.layout(layer, crate::expression::style::Layout::LineCap, f, &tf.tile).as_str() == Some("round");
            let found = dashes.iter().position(|d| {
                d.round == round && d.lengths.len() == a.len() && d.lengths.iter().copied().eq(a.iter().map(num))
            });
            Some(found.unwrap_or_else(|| {
                dashes.push(DashEntry { lengths: a.iter().map(num).collect(), round, texture: Default::default() });
                dashes.len() - 1
            }))
        };
        // Resolve the index once for a feature-independent dash (including solid lines).
        let tile_dash = if has_pattern { Some(None) } else { shared_dash.then(|| dash_index(&mut dashes, None)) };
        let thin_layout_for = |feature: Option<&BucketFeature>| {
            let l = |name| ctx.layout(layer, name, feature, &tf.tile);
            super::line_segment::ThinLayout {
                cap: super::line_segment::Cap::parse(l(crate::expression::style::Layout::LineCap).as_str()),
                join: super::line_segment::Join::parse(l(crate::expression::style::Layout::LineJoin).as_str()),
                miter_limit: num(&l(crate::expression::style::Layout::LineMiterLimit)),
                round_limit: num(&l(crate::expression::style::Layout::LineRoundLimit)),
            }
        };
        let warped = projected.map(|warp| WarpedTile::new(warp, &tf.tile));
        let can_thin_warped = can_thin_base && warped.is_some() && tr == [0.0, 0.0];
        let shared_thin_layout = ((can_thin_tile || can_thin_warped) && shared_layout).then(|| thin_layout_for(None));
        let thin_painter_for = |values: LinePaint, layout: super::line_segment::ThinLayout| {
            if values.gap != 0.0
                || values.offset != 0.0
                || !(values.width > 0.0 && values.width.is_finite())
                || !(values.blur >= 0.0 && values.blur.is_finite())
                || !layout.is_eligible()
                || !values.c.iter().all(|v| (0.0..=1.0).contains(v))
            {
                return None;
            }
            let outset_px = values.width * 0.5 * dpr + 0.5;
            let blur_px = values.blur * dpr + 1.0;
            if outset_px <= super::line_segment::MAX_OUTSET_PX
                && outset_px > 0.0
                && blur_px > 0.0
                && (blur_px as f32).is_normal()
            {
                Some(super::line_segment::PathPainter::new(tile_clip, layout, values.c, outset_px, blur_px))
            } else {
                None
            }
        };
        let shared_thin_painter = if tile_dash == Some(None)
            && let (Some(values), Some(layout)) = (shared, shared_thin_layout)
        {
            thin_painter_for(values, layout)
        } else {
            None
        };
        let prefer_raw = (can_thin_tile || can_thin_warped)
            && tile_dash == Some(None)
            && shared_thin_layout.is_some_and(|l| l.is_eligible())
            && (shared.is_none() || shared_thin_painter.is_some());

        let bucket = match cached {
            Some(bucket) => bucket,
            None => {
                let bucket = tf.store_geometry(layer, ctx, 0.0, false, LineBucket::new(layer, ctx, tf, prefer_raw));
                if bucket.is_empty() {
                    continue;
                }
                bucket
            }
        };
        if let Some(index) = &mut queries {
            bucket.capture(index, layer, ctx, tf, tr, shared.or(shared_dims), None);
        }
        if matches!(const_pattern, Some(None)) {
            continue;
        }
        #[cfg(feature = "scene-capture")]
        if let Some(scene) = scene.as_deref_mut()
            && !transparent
        {
            // A data-driven dash is unresolved here and may differ by feature.
            if has_pattern || has_gradient || tile_dash != Some(None) {
                scene.require_raster(layer.index);
            } else {
                bucket.capture_scene(scene, layer, ctx, tf, tr, shared, tile_clip);
            }
        }
        if transparent {
            continue;
        }
        let to_world = ctx.tile_to_world(&tf.tile);
        let clip_inv = is_mercator
            .then(|| {
                super::TileClipInv::new(
                    &|p| {
                        let w = to_world(p);
                        ctx.transform.world_to_screen([w[0] + tr[0], w[1] + tr[1]])
                    },
                    tile_clip,
                )
            })
            .flatten();
        let tile_affine = can_thin_layer.then(|| {
            let w0 = to_world([0.0, 0.0]);
            let w1 = to_world([EXTENT, 0.0]);
            let s0 = ctx.transform.world_to_screen([w0[0] + tr[0], w0[1] + tr[1]]);
            let s1 = ctx.transform.world_to_screen([w1[0] + tr[0], w1[1] + tr[1]]);
            let ex = [(s1[0] - s0[0]) / EXTENT, (s1[1] - s0[1]) / EXTENT];
            super::line_segment::TileAffine::new(s0, ex)
        });
        let quad_thin = (!can_thin_layer && can_thin_tile).then_some(tile_quad).flatten();

        // Fast path: every feature in this tile shares one thin solid painter.
        if let (Some(painter), Some(affine)) = (shared_thin_painter.as_ref(), tile_affine) {
            let thin_clip =
                shared.and_then(|v| clip_inv.as_ref().and_then(|inv| inv.padded((v.width * 0.5 + v.blur) * dpr + 2.5)));
            if let Some(tc) = thin_clip
                && bucket.bounds[0] <= bucket.bounds[2]
                && !super::bounds_overlap(
                    [
                        (bucket.bounds[0] as f32).next_down(),
                        (bucket.bounds[1] as f32).next_down(),
                        (bucket.bounds[2] as f32).next_up(),
                        (bucket.bounds[3] as f32).next_up(),
                    ],
                    tc,
                )
            {
                continue;
            }
            match &*bucket.geom.borrow() {
                LineGeom::Raw(raw) => {
                    for &fl in &raw.lines {
                        if let Some(tc) = thin_clip
                            && !bounds_i16_overlap(fl.bounds, tc)
                        {
                            continue;
                        }
                        for path in raw.paths(fl, &mut unpacked) {
                            painter.draw_raw_path(
                                target,
                                tile_row_mask,
                                affine,
                                path,
                                fl.is_polygon(),
                                &mut seg_scratch,
                            );
                        }
                    }
                }
                LineGeom::Tessellated(tess) => {
                    for &fl in &tess.lines {
                        if let Some(tc) = thin_clip
                            && !bounds_i16_overlap(fl.bounds, tc)
                        {
                            continue;
                        }
                        let slice = tess.slice(fl);
                        let is_polygon = fl.is_polygon();
                        for path in slice.paths() {
                            seg_scratch.clear_pts();
                            for v in path {
                                if v.source_point {
                                    let sp = affine.apply(v.pos);
                                    if sp[0].is_finite() && sp[1].is_finite() {
                                        seg_scratch.push_pt(sp);
                                    }
                                }
                            }
                            painter.draw_path(target, tile_row_mask, is_polygon, &mut seg_scratch, None);
                        }
                    }
                }
            }
            continue;
        }
        // Raw means untessellated. BucketPaths::load has already refined curved edges.
        let mut fallback_from = 0usize;
        if let (Some(painter), Some(q)) = (shared_thin_painter.as_ref(), quad_thin)
            && let LineGeom::Raw(raw) = &*bucket.geom.borrow()
        {
            for &fl in &raw.lines {
                if !painter.draw_quad_raw_feature(
                    target,
                    tile_row_mask,
                    q,
                    raw.paths(fl, &mut unpacked),
                    fl.is_polygon(),
                    &mut seg_scratch,
                ) {
                    break;
                }
                fallback_from += 1;
            }
            if fallback_from == raw.lines.len() {
                continue;
            }
        }

        let thin_warp = warped.as_ref().filter(|_| can_thin_warped);
        if let (Some(painter), Some(warped)) = (shared_thin_painter.as_ref(), thin_warp) {
            let geom = bucket.geom.borrow();
            for i in fallback_from..geom.len() {
                warped.draw_feature(painter, target, tile_row_mask, &geom, i, &mut warped_scratch, &mut seg_scratch);
            }
            continue;
        }

        // Conservative flat-Mercator clip box when stroke geometry is feature-constant, or when
        // a retained-frame dirty-region redraw supplies an observed upper-bound padding.
        let const_line_layout = (clip_inv.is_some()
            && layer.layout(crate::expression::style::Layout::LineJoin).is_feature_constant()
            && layer.layout(crate::expression::style::Layout::LineMiterLimit).is_feature_constant()
            && layer.layout(crate::expression::style::Layout::LineRoundLimit).is_feature_constant())
        .then(|| {
            let join = ctx.layout(layer, crate::expression::style::Layout::LineJoin, None, &tf.tile);
            let miter = num(&ctx.layout(layer, crate::expression::style::Layout::LineMiterLimit, None, &tf.tile));
            let round = num(&ctx.layout(layer, crate::expression::style::Layout::LineRoundLimit, None, &tf.tile));
            (join, miter, round)
        });
        let tile_miter = const_line_layout.as_ref().map(|(join, limit, _)| {
            if join.as_str() == Some("miter") { limit.max(2.0) } else { limit.clamp(2.0, 4.0) }
        });
        let const_line_clip = tile_miter
            .filter(|_| {
                !transitioning
                    && [Paint::LineWidth, Paint::LineGapWidth, Paint::LineOffset, Paint::LineBlur]
                        .iter()
                        .all(|&k| layer.paint(k).is_feature_constant())
            })
            .and_then(|miter| {
                let (w, g, o, b) = match shared {
                    Some(p) => (p.width, p.gap, p.offset, p.blur),
                    None => (
                        num(&ctx.paint(layer, Paint::LineWidth, None, &tf.tile)),
                        num(&ctx.paint(layer, Paint::LineGapWidth, None, &tf.tile)),
                        num(&ctx.paint(layer, Paint::LineOffset, None, &tf.tile)),
                        num(&ctx.paint(layer, Paint::LineBlur, None, &tf.tile)),
                    ),
                };
                if ![w, g, o, b, miter].iter().all(|v| v.is_finite()) || w < 0.0 || g < 0.0 || b < 0.0 {
                    return None;
                }
                clip_inv.as_ref()?.padded((w + g + b + o.abs()) * miter * dpr + 2.5)
            });
        let effective_line_clip = const_line_clip.or_else(|| match &pad_hint {
            Some(super::PaintPadHint::Clip(pad)) if !transitioning && pad.is_finite() => {
                clip_inv.as_ref()?.padded(*pad)
            }
            _ => None,
        });
        let observe_line_pad = matches!(pad_hint, Some(super::PaintPadHint::Observe(_))) && const_line_clip.is_none();
        if observe_line_pad
            && (transitioning || const_line_layout.is_none())
            && let Some(super::PaintPadHint::Observe(max_pad)) = &mut pad_hint
        {
            **max_pad = f64::INFINITY;
        }
        // Start on the first drawable tile and reuse the scan at this paint zoom.
        if !shared_paint && !transitioning && scan.is_none() {
            let plan = layer.line_plan.get_or_init(|| Rc::new(layer.property_plan(keys)));
            scan = Some(super::PaintScan::new(ctx, layer, plan, &env));
        }
        let mut feature_paint = |f: &BucketFeature| {
            let values = if shared.is_some() {
                shared
            } else if transitioning {
                paint(Some(f))
            } else {
                let scan = scan.as_mut().expect("line scan initialized");
                let row = scan.evaluate(f);
                let opacity = num(&row[0]);
                let values = if opacity < MIN_OPACITY {
                    None
                } else {
                    let [width, gap, offset, blur] = [1, 2, 3, 4].map(|i| num(&row[i]));
                    Some(LinePaint { opacity, width, gap, offset, blur, c: color(&row[5], opacity) })
                };
                #[cfg(test)]
                assert_eq!(values, paint(Some(f)), "{}", layer.id());
                values
            };
            if observe_line_pad
                && let Some(v) = values
                && let Some(super::PaintPadHint::Observe(max_pad)) = &mut pad_hint
                && let Some((join, miter, round)) = &const_line_layout
            {
                let p1 = super::line_paint_pad_px(v.width, v.gap, v.offset, v.blur, join.as_str(), *miter, *round, dpr);
                let p2 = tile_miter
                    .map(|m| (v.width.max(0.0) + v.gap.max(0.0) + v.blur.max(0.0) + v.offset.abs()) * m * dpr + 2.5);
                match (p1, p2) {
                    (Some(a), Some(b)) if b.is_finite() => **max_pad = max_pad.max(a.max(b)),
                    _ => **max_pad = f64::INFINITY,
                }
            }
            values
        };
        if let Some(tc) = effective_line_clip
            && bucket.bounds[0] <= bucket.bounds[2]
            && !super::bounds_overlap(
                [
                    (bucket.bounds[0] as f32).next_down(),
                    (bucket.bounds[1] as f32).next_down(),
                    (bucket.bounds[2] as f32).next_up(),
                    (bucket.bounds[3] as f32).next_up(),
                ],
                tc,
            )
        {
            continue;
        }
        let feature_off_clip = |fl: FeatureLines, values: LinePaint| -> bool {
            let Some(inv) = &clip_inv else { return false };
            let Some(miter) = tile_miter else { return false };
            let pad = (values.width.max(0.0) + values.gap.max(0.0) + values.blur.max(0.0) + values.offset.abs())
                * miter
                * dpr
                + 2.5;
            inv.padded(pad).is_some_and(|tc| !bounds_i16_overlap(fl.bounds, tc))
        };

        // Fast path for data-driven paint on a `Raw` bucket: stay raw if every feature is thin/zero.
        if let (Some(affine), Some(thin_layout)) = (tile_affine, shared_thin_layout)
            && matches!(&*bucket.geom.borrow(), LineGeom::Raw(_))
        {
            let geom = bucket.geom.borrow();
            let LineGeom::Raw(raw) = &*geom else { unreachable!() };
            let mut all_handled = true;
            for (li, &fl) in raw.lines.iter().enumerate() {
                if let Some(tc) = effective_line_clip
                    && !bounds_i16_overlap(fl.bounds, tc)
                {
                    continue;
                }
                let f = &bucket.features[fl.feature_index()];
                let Some(values) = feature_paint(f) else { continue };
                if values.width == 0.0 || (const_line_clip.is_none() && feature_off_clip(fl, values)) {
                    continue;
                }
                let index = tile_dash.unwrap_or_else(|| dash_index(&mut dashes, Some(f)));
                if index.is_none()
                    && let Some(painter) = thin_painter_for(values, thin_layout)
                {
                    for path in raw.paths(fl, &mut unpacked) {
                        painter.draw_raw_path(target, tile_row_mask, affine, path, fl.is_polygon(), &mut seg_scratch);
                    }
                } else {
                    fallback_from = li;
                    all_handled = false;
                    break;
                }
            }
            if all_handled {
                continue;
            }
        }

        if let (Some(warped), Some(thin_layout)) = (thin_warp, shared_thin_layout)
            && matches!(&*bucket.geom.borrow(), LineGeom::Raw(_))
        {
            let geom = bucket.geom.borrow();
            let LineGeom::Raw(raw) = &*geom else { unreachable!() };
            let mut all_handled = true;
            for (li, &fl) in raw.lines.iter().enumerate() {
                let f = &bucket.features[fl.feature_index()];
                let Some(values) = feature_paint(f) else { continue };
                if values.width == 0.0 {
                    continue;
                }
                let index = tile_dash.unwrap_or_else(|| dash_index(&mut dashes, Some(f)));
                let Some(painter) = index.is_none().then(|| thin_painter_for(values, thin_layout)).flatten() else {
                    fallback_from = li;
                    all_handled = false;
                    break;
                };
                warped.draw_feature(&painter, target, tile_row_mask, &geom, li, &mut warped_scratch, &mut seg_scratch);
            }
            if all_handled {
                continue;
            }
        }

        bucket.ensure_tessellated(layer, ctx, &tf.tile);
        let geom = bucket.geom.borrow();
        let LineGeom::Tessellated(tess) = &*geom else { unreachable!() };
        let tileratio = 512.0 * 2f64.powf(floor_zoom.max(0.0) - tf.tile.canonical.z as f64) / EXTENT;
        let gradient = has_gradient.then(|| {
            let step = layer.paint(crate::expression::style::Paint::LineGradient).is_step();
            let width = if step {
                let overzoom = if tf.tile.canonical.z == source_maxzoom {
                    (2f64.powf(map_max_zoom - tf.tile.canonical.z as f64)).ceil()
                } else {
                    1.0
                };
                let coverage = tess.max_line_length / EXTENT * 1024.0 * overzoom;
                (coverage.max(1.0) as u64).next_power_of_two().clamp(256, MAX_TEXTURE_SIZE) as usize
            } else {
                256
            };
            Gradient::new(layer, ctx, &tess.clips, width)
        });
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        let line_mask = solid_line_mask(tf.mask, target.clip);
        let rotations = std::cell::LazyCell::new(|| ctx.rotations(&tf.tile));
        let crs = tile_quad
            .is_none()
            .then(|| warped.as_ref().filter(|w| w.cacheable))
            .flatten()
            .map(|w| tess.crs_points(|p| w.to_crs(p)));
        for (i, &fl) in tess.lines.iter().enumerate().skip(fallback_from) {
            if let Some(tc) = effective_line_clip
                && !bounds_i16_overlap(fl.bounds, tc)
            {
                continue;
            }
            let f = &bucket.features[fl.feature_index()];
            let Some(values) = feature_paint(f) else { continue };
            if values.width == 0.0 || (const_line_clip.is_none() && feature_off_clip(fl, values)) {
                continue;
            }
            let index = tile_dash.unwrap_or_else(|| dash_index(&mut dashes, Some(f)));
            if let Some(affine) = tile_affine
                && (index.is_none() || values.width * dpr <= 3.0)
                && let Some(layout) = shared_thin_layout.or_else(|| index.map(|_| thin_layout_for(Some(f))))
                && (index.is_none() || layout.cap != super::line_segment::Cap::Square)
                && let Some(painter) = thin_painter_for(values, layout)
            {
                // Keep the tessellated distances for the atlas, including tile-edge restarts.
                let dash = index.and_then(|i| {
                    let texture = dashes[i].texture();
                    let width = dash_width(ctx, layer, f, tf, floor_zoom, values.width, const_floor_width);
                    let gamma = (1.0 / dpr / texture.length) as f32;
                    (!texture.is_solid(gamma, width as f32)).then_some(super::line_segment::DashPaint {
                        texture,
                        gamma: gamma / width as f32,
                        scale: tileratio / texture.length / width,
                    })
                });
                let slice = tess.slice(fl);
                for path in slice.paths() {
                    seg_scratch.clear_pts();
                    let mut previous = None;
                    for v in path {
                        // Dashes need the strip distances, including coincident restarts.
                        if dash.is_none() && !v.source_point {
                            continue;
                        }
                        let key = (v.pos, dash.map(|_| v.linesofar));
                        if previous == Some(key) {
                            continue;
                        }
                        previous = Some(key);
                        let sp = affine.apply(v.pos);
                        if sp[0].is_finite() && sp[1].is_finite() {
                            if let Some(distance) = key.1 {
                                seg_scratch.push_dash(sp, distance);
                            } else {
                                seg_scratch.push_pt(sp);
                            }
                        }
                    }
                    painter.draw_path(target, tile_row_mask, fl.is_polygon(), &mut seg_scratch, dash);
                }
                continue;
            }
            if let Some(warped) = thin_warp
                && index.is_none()
                && let Some(layout) = shared_thin_layout
                && let Some(painter) = thin_painter_for(values, layout)
            {
                warped.draw_feature(&painter, target, tile_row_mask, &geom, i, &mut warped_scratch, &mut seg_scratch);
                continue;
            }
            draw_feature(
                target,
                &mut vertex_scratch,
                layer,
                ctx,
                tf,
                #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
                line_mask,
                f,
                values,
                index.map(|i| dashes[i].texture()),
                tileratio,
                tess.slice(fl),
                &to_world,
                tr,
                dpr,
                gradient.as_ref(),
                has_pattern,
                const_pattern,
                const_floor_width,
                shared_thin_layout,
                projected.map(|_| rotations.as_ref()),
                tile_smooth,
                tile_quad,
                crs.map(|c| c.points.iter(c.starts[i] as usize..c.points.len())),
            );
        }
    }
}

// Triangle setup already restricts every span to the target clip. Only a
// rectangle covering that whole clip can skip the per-row tile mask test.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
fn solid_line_mask(mask: &raster::Mask, clip: [usize; 4]) -> Option<&raster::Mask> {
    (mask.rectangle_clip(clip) != Some(clip)).then_some(mask)
}

const MAX_TEXTURE_SIZE: u64 = 16384;

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq))]
struct LinePaint {
    opacity: f64,
    width: f64,
    gap: f64,
    offset: f64,
    blur: f64,
    c: Rgba,
}

// A stroke can grow from zero between integer zooms. Avoid infinite texture coordinates.
fn dash_width(
    ctx: &Ctx,
    layer: &Layer,
    f: &BucketFeature,
    tf: &TileFeatures,
    floor_zoom: f64,
    width: f64,
    const_floor_width: Option<f64>,
) -> f64 {
    if floor_zoom == ctx.transform.zoom {
        return width;
    }
    let w = const_floor_width.unwrap_or_else(|| {
        num(&ctx.eval_paint(
            layer,
            layer.paint(crate::expression::style::Paint::LineWidth),
            Some(f),
            &tf.tile,
            floor_zoom,
        ))
    });
    if w > 0.0 { w } else { width }
}

/// Buffers reused across the tessellated features of one layer.
#[derive(Default)]
struct VertexScratch {
    screen: Vec<P>,
    extruded_x: Vec<f32>,
    // Tile position, projected position and distance along the projected line in device pixels.
    points: Vec<(P, P, f64)>,
    starts: Vec<usize>,
    point_of: Vec<u32>,
    broken: Vec<bool>,
    turns: Vec<(f64, f64)>,
    thin_pts: Vec<(P, f64, f64)>,
    thin_paths: Vec<(usize, usize)>,
    thin_ends: Vec<End>,
    along: Vec<f64>,
    along_anchors: Vec<f64>,
    dash_shift: Vec<f64>,
}

/// The rotation (sin, cos) from tile to screen of a line at each of its `points` (tile and projected
/// position). It follows the line itself: a projection that is not conformal turns every direction
/// differently, and a line widened along the turned tile normal would be too thin.
fn line_rotations(points: &[(P, P, f64)], fallback: &super::RotationGrid, out: &mut Vec<(f64, f64)>) {
    // The directions of the segment from `a` to `b` in both spaces.
    let step = |a: &(P, P, f64), b: &(P, P, f64)| {
        let unit = |a: P, b: P| {
            let d = [b[0] - a[0], b[1] - a[1]];
            let l = (d[0] * d[0] + d[1] * d[1]).sqrt();
            (l > 0.0 && l.is_finite()).then(|| [d[0] / l, d[1] / l])
        };
        unit(a.0, b.0).zip(unit(a.1, b.1))
    };
    let segments = points.len().saturating_sub(1);
    let closed = segments > 1 && points[0].0 == points[segments].0;
    out.clear();
    let mut before = if closed { step(&points[segments - 1], &points[segments]) } else { None };
    for (i, p) in points.iter().enumerate() {
        let after = match points.get(i + 1) {
            Some(q) => step(p, q),
            None if closed => step(&points[0], &points[1]),
            None => None,
        };
        // Between both segments at a join, unless it turns back.
        let both = before
            .zip(after)
            .map(|((t0, s0), (t1, s1))| ([t0[0] + t1[0], t0[1] + t1[1]], [s0[0] + s1[0], s0[1] + s1[1]]));
        let long = |v: P| v[0] * v[0] + v[1] * v[1] > 0.01;
        out.push(match both.filter(|&(t, s)| long(t) && long(s)).or(after).or(before) {
            Some((t, s)) => {
                let (sin, cos) = (t[0] * s[1] - t[1] * s[0], t[0] * s[0] + t[1] * s[1]);
                let l = (sin * sin + cos * cos).sqrt();
                (sin / l, cos / l)
            }
            None => fallback.at(p.0),
        });
        before = after;
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_feature(
    target: &mut Target,
    scratch: &mut VertexScratch,
    layer: &Layer,
    ctx: &Ctx,
    tf: &TileFeatures,
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))] line_mask: Option<&raster::Mask>,
    f: &BucketFeature,
    paint: LinePaint,
    dash: Option<&Dash>,
    tileratio: f64,
    b: LineSlice<'_>,
    to_world: &impl Fn(P) -> P,
    tr: P,
    dpr: f64,
    gradient: Option<&Gradient>,
    has_pattern: bool,
    const_pattern: Option<Option<&std::rc::Rc<crate::sprite::StyleImage>>>,
    const_floor_width: Option<f64>,
    shared_thin_layout: Option<super::line_segment::ThinLayout>,
    rotations: Option<&super::RotationGrid>,
    tile_smooth: bool,
    tile_quad: Option<super::TileScreenQuad>,
    crs: Option<impl Iterator<Item = P>>,
) {
    let LinePaint { opacity, width, gap, offset, blur, c } = paint;
    let floor_zoom = ctx.transform.zoom.floor();
    let pattern = if has_pattern {
        let img = match const_pattern {
            Some(img) => img,
            None => {
                let prop = layer.paint(crate::expression::style::Paint::LinePattern);
                let v = ctx.eval_paint(layer, prop, Some(f), &tf.tile, tf.tile.overscaled_z as f64);
                super::pattern::image_name(&v).and_then(|n| ctx.images.get(n))
            }
        };
        match img {
            Some(img) => Some(img),
            None => return,
        }
    } else {
        None
    };
    // Vertex shader.
    let aa = 1.0 / dpr / 2.0;
    let gapwidth = gap / 2.0;
    let halfwidth = width / 2.0;
    let offset = -offset;
    let inset = gapwidth + if gapwidth > 0.0 { aa } else { 0.0 };
    let outset =
        gapwidth + halfwidth * if gapwidth > 0.0 { 2.0 } else { 1.0 } + if halfwidth == 0.0 { 0.0 } else { aa };
    let globe_warp = ctx.transform.warp().filter(|w| w.is_globe());
    let world_range = ctx.transform.warp().and_then(|w| w.world_range(&tf.tile));
    let clip_antimeridian = world_range.is_some();
    let [world_lo, world_hi] = world_range.unwrap_or_default().map(|x| x as f32);
    // Choose the vertex loop once per line so the Mercator path has no
    // projected-distance bookkeeping or per-vertex rotation lookup.
    let extrude = |v: &Vertex| {
        let normal_y = if v.up { 1.0 } else { -1.0 };
        let w = to_world(v.pos);
        let [ex, ey] = v.extrude.map(|e| e as f64 / EXTRUDE_SCALE);
        let [nx, ny] = v.offset.map(|o| o as f64 / EXTRUDE_SCALE);
        let ox = offset * nx * normal_y + outset * ex;
        let oy = offset * ny * normal_y + outset * ey;
        (w, ox, oy)
    };
    let blur2 = (blur + 1.0 / dpr) as f32;
    let (outset_f, inset_f) = (outset as f32, inset as f32);
    // Dash texture x per vertex: distance in pixels at the integer tile zoom, in dash periods.
    let floorwidth = if dash.is_none() && pattern.is_none() {
        width
    } else {
        dash_width(ctx, layer, f, tf, floor_zoom, width, const_floor_width)
    };
    let (sdfgamma, scale_x) = match (&dash, pattern) {
        // The gradient variant of the shader omits the device pixel ratio.
        (Some(d), _) => {
            ((if gradient.is_some() { 1.0 } else { 1.0 / dpr } / d.length) as f32, tileratio / d.length / floorwidth)
        }
        // Pattern: x = linesofar / pattern_size.x * aspect (in pattern repeats).
        (None, Some(img)) => {
            let ds = super::pattern::display_size(img);
            let pattern_size_x = ds[0] as f64 / tileratio;
            let aspect = ds[1] as f64 / floorwidth;
            (0.0, aspect / pattern_size_x)
        }
        (None, None) => (0.0, 0.0),
    };
    let floorwidth_f = floorwidth as f32;
    let dash = dash.filter(|d| !d.is_solid(sdfgamma, floorwidth_f));
    // Thin Mercator lines: shade each segment from the distance to its centre line instead of
    // rasterizing the extruded strip triangle by triangle.
    let radius = outset * ctx.transform.pixel_ratio;
    if !target.counting_fragments()
        && radius > 0.0
        && radius <= THIN_MAX_PX
        && rotations.is_none()
        && globe_warp.is_none()
        && ctx.transform.warp().is_none()
        && pattern.is_none()
        && gradient.is_none()
        && offset == 0.0
        && gapwidth == 0.0
    {
        let thin_opts = if let Some(layout) = shared_thin_layout {
            let cap_round = match layout.cap {
                super::line_segment::Cap::Butt => Some(false),
                super::line_segment::Cap::Round => Some(true),
                super::line_segment::Cap::Square => None,
            };
            cap_round.map(|cap_round| {
                let join = match layout.join {
                    super::line_segment::Join::Round => Join::Round(layout.round_limit),
                    super::line_segment::Join::Bevel => Join::Miter(1.05),
                    super::line_segment::Join::Miter => Join::Miter(layout.miter_limit),
                };
                (cap_round, join)
            })
        } else {
            let l = |name| ctx.layout(layer, name, Some(f), &tf.tile);
            let cap_round = match l(crate::expression::style::Layout::LineCap).as_str() {
                Some("butt") | None => Some(false),
                Some("round") => Some(true),
                _ => None,
            };
            cap_round.map(|cap_round| {
                let join = match l(crate::expression::style::Layout::LineJoin).as_str() {
                    Some("round") => Join::Round(num(&l(crate::expression::style::Layout::LineRoundLimit))),
                    Some("bevel") => Join::Miter(1.05),
                    _ => Join::Miter(num(&l(crate::expression::style::Layout::LineMiterLimit))),
                };
                (cap_round, join)
            })
        };
        if let Some((cap_round, join)) = thin_opts {
            let thin = ThinLine {
                outset,
                inset,
                blur2,
                c,
                cap_round,
                polygon: f.ty == GeomType::Polygon,
                join,
                dash: dash.map(|d| (d, sdfgamma, floorwidth_f, scale_x)),
            };
            if thin.draw(
                target,
                tf.mask,
                ctx,
                b,
                to_world,
                tr,
                &mut scratch.thin_pts,
                &mut scratch.thin_paths,
                &mut scratch.thin_ends,
            ) {
                return;
            }
        }
    }
    let near_tile = |p: [f64; 2]| {
        (-super::SMOOTH_BUFFER..=EXTENT + super::SMOOTH_BUFFER).contains(&p[0])
            && (-super::SMOOTH_BUFFER..=EXTENT + super::SMOOTH_BUFFER).contains(&p[1])
    };
    let all_near = rotations.is_some() && tile_smooth && b.vertices.iter().all(|v| near_tile(v.pos));
    let needs_along = rotations.is_some() && scale_x != 0.0;
    let needs_broken = rotations.is_some() && !all_near;
    let VertexScratch {
        screen,
        extruded_x,
        points,
        starts,
        point_of,
        broken,
        turns,
        along,
        along_anchors,
        dash_shift,
        ..
    } = scratch;
    screen.clear();
    if clip_antimeridian && globe_warp.is_none() {
        let tile_px = ctx.tile_px(&tf.tile);
        extruded_x.clear();
        extruded_x.extend(b.vertices.iter().map(|v| (v.pos[0] + (extrude(v).1 + tr[0]) * EXTENT / tile_px) as f32));
    }
    if let Some(rotations) = rotations {
        let mut crs = crs.zip(ctx.transform.warp()).map(|(points, warp)| (points, warp, None));
        let mut project_pt = |pos: [f64; 2], w: [f64; 2]| {
            if let Some((points, warp, last)) = &mut crs {
                // Paths can meet at one point, which `CrsPoints` has once.
                return match last {
                    Some((p, s)) if *p == pos => *s,
                    _ => {
                        let s = warp.crs_to_screen(points.next().expect("a CRS point for each vertex"));
                        *last = Some((pos, s));
                        s
                    }
                };
            }
            match tile_quad {
                Some(q) if near_tile(pos) => q.eval(pos),
                _ => ctx.transform.world_to_screen(w),
            }
        };
        // Track projected distance for dashes and patterns. Adjacent paths can share an endpoint.
        points.clear();
        starts.clear();
        point_of.clear();
        screen.reserve(b.vertices.len());
        point_of.reserve(b.vertices.len());
        for path in b.paths() {
            let start = points.len();
            starts.push(start);
            for v in path {
                match points[start..].last() {
                    Some(&(p, ..)) if p == v.pos => {}
                    last => {
                        let c = project_pt(v.pos, extrude(v).0);
                        let d = last.map_or(0.0, |&(_, prev, d)| {
                            // Steps to or from a point off the map (not drawn) add nothing.
                            let step = ((c[0] - prev[0]).powi(2) + (c[1] - prev[1]).powi(2)).sqrt();
                            d + if step.is_finite() { step } else { 0.0 }
                        });
                        points.push((v.pos, c, d));
                    }
                }
                point_of.push(points.len() as u32 - 1);
            }
            line_rotations(&points[start..], rotations, turns);
            let mut shift = None;
            for (v, &i) in path.iter().zip(&point_of[screen.len()..]) {
                let (pos, c, _) = points[i as usize];
                let (sin, cos) = turns[i as usize - start];
                let (_, ox, oy) = extrude(v);
                let [tx, ty] = match shift {
                    Some((at, t)) if at == i => t,
                    _ => {
                        let t = if tr == [0.0, 0.0] {
                            tr
                        } else {
                            let (sin, cos) = rotations.at(pos);
                            [tr[0] * cos - tr[1] * sin, tr[0] * sin + tr[1] * cos]
                        };
                        shift = Some((i, t));
                        t
                    }
                };
                screen.push([c[0] + (ox * cos - oy * sin + tx) * dpr, c[1] + (ox * sin + oy * cos + ty) * dpr]);
            }
        }
    } else if let Some(warp) = globe_warp {
        // Globe: extrude in world space scaled by `projectLineThickness(tileY)` and project onto
        // the sphere, matching MapLibre GL JS `line.vertex.glsl`.
        let g = warp.globeness();
        let planet_scale = warp.planet_scale();
        let ws = ctx.transform.world_size;
        let tile_px = ctx.tile_px(&tf.tile);
        if clip_antimeridian {
            extruded_x.clear();
            extruded_x.reserve(b.vertices.len());
        }
        let cos_lut = super::dem::mercator_cos_lat_lut();
        screen.extend(b.vertices.iter().map(|v| {
            let (w, ox, oy) = extrude(v);
            let my = (w[1] / ws).clamp(0.0, 1.0);
            let cos_lat = super::dem::mercator_cos_lat_with(cos_lut, my) as f64;
            let adj = (1.0 - g) + g * (planet_scale / cos_lat.max(1e-6));
            let dx = ox * adj + tr[0];
            let dy = oy * adj + tr[1];
            if clip_antimeridian {
                extruded_x.push((v.pos[0] + dx * super::EXTENT / tile_px) as f32);
            }
            [w[0] + dx, w[1] + dy]
        }));
        ctx.transform.world_to_screen_batch(screen);
    } else {
        screen.extend(b.vertices.iter().map(|v| {
            let (w, ox, oy) = extrude(v);
            ctx.transform.world_to_screen([w[0] + ox + tr[0], w[1] + oy + tr[1]])
        }));
    }
    // In Mercator the extruded, translated vertices bound the whole strip.
    // Keep the existing smooth-tile restriction for projected views.
    if (!ctx.transform.is_projected() || all_near)
        && super::outside_clip_padded(screen, target.clip, 1.0 + blur2 as f64)
    {
        return;
    }
    // Projected: the distance on the output, in pixels of the integer zoom like `linesofar * tileratio`.
    let has_along = needs_along;
    if has_along {
        edge_anchored_into(
            points,
            starts,
            scale_x / tileratio / dpr / 2f64.powf(ctx.transform.zoom - floor_zoom.max(0.0)),
            along,
            along_anchors,
        );
    }
    // Dashes are measured along the offset line, longer or shorter than the line at its turns
    // (`a_offset_distance`): the dash texture x to subtract per vertex. `offset / u_ratio` is the
    // offset in tile units; projected, it is the offset in pixels of the integer zoom.
    let has_dash_shift = dash.is_some() && offset != 0.0;
    if has_dash_shift {
        let k = if has_along {
            offset / tileratio / 2f64.powf(ctx.transform.zoom - floor_zoom.max(0.0)) * scale_x
        } else {
            // GL JS scales tileSize by the overscale factor, so u_ratio
            // uses the canonical tile width in screen pixels.
            offset * EXTENT / ctx.tile_px(&tf.tile) * scale_x
        };
        offset_distances_into(b, !has_along, k, dash_shift);
    }
    let opacity_f = opacity as f32;
    // Projected: segments across a singularity of the projection are left out (see `bent`).
    broken.clear();
    if needs_broken {
        broken.extend(points.windows(2).map(|w| {
            super::bent(|q| ctx.transform.world_to_screen(to_world(q)), w[0].0, w[1].0, w[0].1, w[1].1, super::BENT_MIN)
        }));
    }
    // Solid lines use a SIMD kernel, for single triangles and for pairs making up a quad.
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let solid = (dash.is_none() && pattern.is_none() && gradient.is_none())
        .then(|| super::x4::Line::new(c, outset_f, inset_f, blur2));
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let scalar = |v: &[f32; 2]| super::x4::Line::shade_scalar(c, outset_f, inset_f, blur2, v);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let draw_tri = |target: &mut raster::Target, l4: &super::x4::Line, tri, vary| {
        super::x4::triangle(target, line_mask, tri, vary, &mut { scalar }, &mut |v, k| l4.shade(v, k));
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let draw_quad = |target: &mut raster::Target, l4: &super::x4::Line, q, a, b| {
        super::x4::quad(target, line_mask, q, a, b, &mut { scalar }, &mut |v, k| l4.shade(v, k));
    };
    #[cfg(any(
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    ))]
    let solid = if dash.is_none() && pattern.is_none() && gradient.is_none() {
        super::kernel::LineParams::new(c, outset_f, inset_f, blur2)
    } else {
        None
    };
    #[cfg(any(
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    ))]
    let draw_tri = |target: &mut raster::Target, lp: &super::kernel::LineParams, tri, vary| {
        super::kernel::triangle_line(target, Some(tf.mask), tri, vary, lp);
    };
    #[cfg(any(
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    ))]
    let draw_quad = |target: &mut raster::Target, lp: &super::kernel::LineParams, q, a, b| {
        super::kernel::quad_line(target, Some(tf.mask), q, a, b, lp);
    };
    // A solid triangle waiting for the next one, to be drawn together as a quad if they make one.
    #[cfg(any(
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64",
        all(target_arch = "wasm32", target_feature = "simd128")
    ))]
    let mut pending: Option<([usize; 3], [[f64; 2]; 3], [[f32; 2]; 3])> = None;
    #[cfg(any(
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64",
        all(target_arch = "wasm32", target_feature = "simd128")
    ))]
    let flush = |target: &mut raster::Target, pending: &mut Option<([usize; 3], [[f64; 2]; 3], [[f32; 2]; 3])>| {
        if let Some((_, tri, vary)) = pending.take()
            && let Some(s) = &solid
        {
            draw_tri(target, s, tri, vary);
        }
    };
    for t in b.triangles() {
        if !broken.is_empty() {
            let k = t.map(|i| point_of[i] as usize);
            let (lo, hi) = (k.iter().min().unwrap(), k.iter().max().unwrap());
            if hi > lo && broken[*lo] {
                continue;
            }
        }
        let tri = [screen[t[0]], screen[t[1]], screen[t[2]]];
        #[cfg(feature = "render-tests")]
        if target.counting_fragments() {
            target.count_triangle(tf.mask, tri);
            continue;
        }
        if globe_warp.is_some() && !tri.iter().all(|p| p[0].is_finite() && p[1].is_finite()) {
            continue;
        }
        let tx = if clip_antimeridian { t.map(|i| extruded_x[i]) } else { [0.0; 3] };
        let straddles_x = if clip_antimeridian {
            if tx.iter().all(|&x| x < world_lo) || tx.iter().all(|&x| x > world_hi) {
                continue;
            }
            tx.iter().any(|&x| !(world_lo..=world_hi).contains(&x))
        } else {
            false
        };
        // All three vertices of a triangle share the split row.
        let split = b.vertices[t[0]].split as usize;
        let mut shade = |v: &[f32; 5]| {
            if straddles_x && !(world_lo..=world_hi).contains(&v[4]) {
                return None;
            }
            let d = (v[0] * v[0] + v[1] * v[1]).sqrt() * outset_f;
            let mut alpha = ((d - (inset_f - blur2)).min(outset_f - d) / blur2).clamp(0.0, 1.0);
            if let Some(dash) = &dash {
                alpha *= dash.coverage(v[2], v[1], sdfgamma / floorwidth_f);
            }
            if let Some(img) = pattern {
                let x = v[2] - v[2].floor();
                let color = super::pattern::sample_line(img, x, 0.5 * v[1] + 0.5);
                return Some(color.map(|k| k * alpha * opacity_f));
            }
            match gradient {
                Some(g) => Some(g.sample(v[3], split).map(|k| k * alpha * opacity_f)),
                None => Some(c.map(|k| k * alpha)),
            }
        };
        let vary = [0, 1, 2].map(|k| {
            let i = t[k];
            let v = &b.vertices[i];
            let x = if has_along { along[point_of[i] as usize] } else { v.linesofar * scale_x }
                - if has_dash_shift { dash_shift[i] } else { 0.0 };
            [if v.round { 1.0 } else { 0.0 }, if v.up { 1.0 } else { -1.0 }, x as f32, v.uv_x, tx[k]]
        });
        #[cfg(any(
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64",
            all(target_arch = "wasm32", target_feature = "simd128")
        ))]
        if !straddles_x && let Some(s) = &solid {
            // Only (round, up) are read: the other varyings are left out.
            let vary = vary.map(|v| [v[0], v[1]]);
            if let Some((pt, ptri, pvary)) = pending
                && let Some(q) = raster::convex_quad(pt, t, screen)
            {
                pending = None;
                draw_quad(target, s, q, (ptri, pvary), (tri, vary));
                continue;
            }
            flush(target, &mut pending);
            pending = Some((t, tri, vary));
            continue;
        }
        #[cfg(any(
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64",
            all(target_arch = "wasm32", target_feature = "simd128")
        ))]
        flush(target, &mut pending);
        raster::triangle(target, Some(tf.mask), tri, vary, &mut shade);
    }
    #[cfg(any(
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64",
        all(target_arch = "wasm32", target_feature = "simd128")
    ))]
    flush(target, &mut pending);
}

/// Device-pixel half widths up to which `ThinLine` replaces the triangle strip.
const THIN_MAX_PX: f64 = 2.0;

/// A thin solid or dashed Mercator line, drawn per segment. Each pixel belongs to exactly one
/// segment: the one between the bisectors of its joins. Its distance to that segment gives the
/// same alpha as the line shader. Joins follow the strip's choice of miter, bevel or round.
struct ThinLine<'a> {
    outset: f64,
    inset: f64,
    blur2: f32,
    c: Rgba,
    cap_round: bool,
    /// Polygon outlines wrap around with a join; line strings keep both caps even when closed.
    polygon: bool,
    join: Join,
    dash: Option<(&'a Dash, f32, f32, f64)>,
}

/// The layout join with its limit: `bevel` is a miter limited to 1.05.
#[derive(Clone, Copy)]
enum Join {
    Miter(f64),
    Round(f64),
}

/// How one end of a segment meets its neighbour or ends the line.
#[derive(Clone, Copy)]
enum End {
    /// Butt cap: cut at the end point.
    Butt,
    RoundCap,
    /// Split the disc at the bisector so translucent joins blend only once.
    RoundJoin(P),
    /// Join owned up to the bisector `m`, extended as a miter whose tip lies `r * tan(half angle)`
    /// (the second field) beyond the join along either segment.
    Miter(P, f64),
    /// Miter cut where the distance from the join along `outer` exceeds `limit`.
    Bevel(P, P, f64),
}

impl ThinLine<'_> {
    #[allow(clippy::too_many_arguments)]
    fn draw(
        &self,
        target: &mut Target,
        mask: &raster::Mask,
        ctx: &Ctx,
        b: LineSlice<'_>,
        to_world: &impl Fn(P) -> P,
        tr: P,
        pts: &mut Vec<(P, f64, f64)>,
        paths: &mut Vec<(usize, usize)>,
        ends: &mut Vec<End>,
    ) -> bool {
        let k = ctx.transform.pixel_ratio;
        let r = self.outset * k;
        let project = |pos: P| {
            let w = to_world(pos);
            ctx.transform.world_to_screen([w[0] + tr[0], w[1] + tr[1]])
        };
        if !thin_points_into(b, project, pts, paths) {
            return false;
        }
        ends.clear();
        ends.reserve(pts.len());
        for &(s, e) in paths.iter() {
            let first = ends.len();
            if !self.ends(&pts[s..e], r, ends) {
                return false;
            }
            debug_assert_eq!(ends.len() - first, e - s);
        }
        let solid = raster::opaque_pixel(self.c);
        for &(s, e) in paths.iter() {
            for i in s..e - 1 {
                let (a, _, la) = pts[i];
                let (bp, lb, _) = pts[i + 1];
                self.segment(target, mask, a, bp, la, lb, [ends[i], ends[i + 1]], k, r, solid);
            }
        }
        true
    }

    /// One join per vertex shared by adjacent segments, or false if a join folds back (flip bevel).
    fn ends(&self, pts: &[(P, f64, f64)], r: f64, out: &mut Vec<End>) -> bool {
        let n = pts.len();
        let closed = self.polygon && n > 2 && pts[0].0 == pts[n - 1].0;
        if self.polygon && !closed {
            return false;
        }
        let dir = |i: usize| {
            let d = sub(pts[i + 1].0, pts[i].0);
            let l = mag(d);
            if l > 0.0 { [d[0] / l, d[1] / l] } else { [0.0, 0.0] }
        };
        let cap = if self.cap_round { End::RoundCap } else { End::Butt };
        // The join at point `i`, between directions `u0` and `u1`.
        let join = |u0: P, u1: P| -> Option<End> {
            let m = add(u0, u1);
            let cos_half = ((1.0 + u0[0] * u1[0] + u0[1] * u1[1]) / 2.0).max(0.0).sqrt();
            let miter_length = if cos_half > 0.0 { 1.0 / cos_half } else { f64::INFINITY };
            // `tan(half angle)`: how far the miter tip lies beyond the join along either segment.
            let tan_half = (miter_length * miter_length - 1.0).max(0.0).sqrt();
            let turn = sub(u1, u0);
            let tl = mag(turn);
            let outer = if tl > 0.0 { [-turn[0] / tl, -turn[1] / tl] } else { [0.0, 0.0] };
            if m[0].abs() + m[1].abs() < 1e-9 {
                return None;
            }
            Some(match self.join {
                Join::Round(limit) if miter_length >= limit => End::RoundJoin(m),
                Join::Round(_) => End::Miter(m, tan_half),
                Join::Miter(limit) if miter_length <= limit => End::Miter(m, tan_half),
                Join::Miter(_) if miter_length <= 2.0 => End::Bevel(m, outer, r * cos_half),
                Join::Miter(_) => return None,
            })
        };
        let mut prev = dir(0);
        if prev == [0.0, 0.0] {
            return false;
        }
        let edge = if closed {
            let Some(end) = join(dir(n - 2), prev) else { return false };
            end
        } else {
            cap
        };
        out.push(edge);
        for i in 1..n - 1 {
            let next = dir(i);
            if next == [0.0, 0.0] {
                return false;
            }
            let Some(end) = join(prev, next) else { return false };
            out.push(end);
            prev = next;
        }
        out.push(edge);
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn segment(
        &self,
        t: &mut Target,
        mask: &raster::Mask,
        a: P,
        b: P,
        la: f64,
        lb: f64,
        [start, finish]: [End; 2],
        k: f64,
        r: f64,
        solid: Option<[u8; 4]>,
    ) {
        let d = sub(b, a);
        let len = mag(d);
        let u = [d[0] / len, d[1] / len];
        let n = [-u[1], u[0]];
        // How far each end reaches beyond its point along the line: a miter reaches
        // `r * tan(half angle)` (unbounded for a large `line-miter-limit`); a bevel stays within
        // `r` because its cut passes through the two strip corners.
        let reach = |e: End| match e {
            End::Butt => 0.0,
            End::RoundJoin(_) | End::RoundCap => r,
            End::Miter(_, tan_half) => r * tan_half,
            End::Bevel(..) => r,
        };
        let (e0, e1) = (reach(start), reach(finish));
        let corners = [
            [a[0] - u[0] * e0 + n[0] * r, a[1] - u[1] * e0 + n[1] * r],
            [b[0] + u[0] * e1 + n[0] * r, b[1] + u[1] * e1 + n[1] * r],
            [b[0] + u[0] * e1 - n[0] * r, b[1] + u[1] * e1 - n[1] * r],
            [a[0] - u[0] * e0 - n[0] * r, a[1] - u[1] * e0 - n[1] * r],
        ];
        let [cx0, cy0, cx1, cy1] = t.clip;
        let ymin = corners.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
        let ymax = corners.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
        let y0 = ((ymin - 0.5).ceil().max(cy0 as f64)) as i64;
        let y1 = ((ymax - 0.5).floor().min(cy1 as f64 - 1.0)) as i64;
        // Rows of a segment beside the target or tile would all come out empty. The extra pixel
        // covers rounding where the edges are intersected with a row.
        let [mx0, my0, mx1, my1] = mask.outer_bounds();
        let (y0, y1) = (y0.max(my0 as i64), y1.min(my1 as i64 - 1));
        let xmin = corners.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
        let xmax = corners.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
        if y0 > y1 || xmax + 1.0 < cx0.max(mx0) as f64 || xmin - 1.0 > cx1.min(mx1) as f64 {
            return;
        }
        let (outset_f, inset_f, blur2) = (self.outset as f32, self.inset as f32, self.blur2);
        let inv_k = 1.0 / k;
        // Edges as (y range, x at y = 0, dx/dy).
        let edges: [(f64, f64, f64, f64); 4] = std::array::from_fn(|e| {
            let (p, q) = (corners[e], corners[(e + 1) % 4]);
            let slope = (q[0] - p[0]) / (q[1] - p[1]);
            (p[1].min(q[1]), p[1].max(q[1]), p[0] - p[1] * slope, slope)
        });
        // Ownership and bevel cuts as half planes `dot(p - v, m) >= c` (or `> c` reversed below).
        let mut planes: [(P, P, f64); 4] = [([0.0; 2], [0.0; 2], 0.0); 4];
        let mut np = 0;
        let mut plane = |v: P, m: P, c: f64| {
            planes[np] = (v, m, c);
            np += 1;
        };
        let neg = |m: P| [-m[0], -m[1]];
        match start {
            End::Butt => plane(a, u, 0.0),
            End::RoundCap => {}
            End::RoundJoin(m) | End::Miter(m, _) => plane(a, m, 0.0),
            End::Bevel(m, outer, limit) => {
                plane(a, m, 0.0);
                plane(a, neg(outer), -limit);
            }
        }
        match finish {
            End::Butt => plane(b, neg(u), 0.0),
            End::RoundCap => {}
            End::RoundJoin(m) | End::Miter(m, _) => plane(b, neg(m), 0.0),
            End::Bevel(m, outer, limit) => {
                plane(b, neg(m), 0.0);
                plane(b, neg(outer), -limit);
            }
        }
        let planes = &planes[..np];
        let (round0, round1) =
            (matches!(start, End::RoundJoin(_) | End::RoundCap), matches!(finish, End::RoundJoin(_) | End::RoundCap));
        let dash = self.dash.map(|(dash, sdfgamma, floorwidth, scale_x)| {
            let (lo, hi) = (0.5 - sdfgamma / floorwidth, 0.5 + sdfgamma / floorwidth);
            (dash, lo, hi, scale_x, (lb - la) / len, dash.n as f32)
        });
        let plain = !round0 && !round1 && dash.is_none() && !t.cull;
        let coverage = |dist: f64| {
            let dd = (dist * inv_k) as f32;
            ((dd - (inset_f - blur2)).min(outset_f - dd) / blur2).clamp(0.0, 1.0)
        };
        let unit_color = self.c.iter().all(|v| (0.0..=1.0).contains(v));
        let up_scale = inv_k / self.outset;
        for y in y0..=y1 {
            let cy = y as f64 + 0.5;
            let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
            for &(ylo, yhi, x0, slope) in &edges {
                if ylo <= cy && cy < yhi {
                    let x = x0 + cy * slope;
                    lo = lo.min(x);
                    hi = hi.max(x);
                }
            }
            // Pixel centres px in [lo, hi) satisfying every plane.
            for &(v, m, c) in planes {
                let base = m[1] * (cy - v[1]) - m[0] * v[0] - c;
                if m[0] > 0.0 {
                    lo = lo.max(-base / m[0]);
                } else if m[0] < 0.0 {
                    hi = hi.min(-base / m[0]);
                } else if base < 0.0 || (base == 0.0 && m[1] < 0.0) {
                    hi = lo;
                }
            }
            if lo >= hi {
                continue;
            }
            let x0 = ((lo - 0.5).ceil().max(cx0 as f64)) as i64;
            let x1 = ((hi - 0.5).ceil().min(cx1 as f64)) as i64;
            if x0 >= x1 {
                continue;
            }
            let yu = y as usize;
            let (x0, x1, exact) = match mask.clip_run(yu, x0 as usize, x1 as usize) {
                Some(run) => (run.start, run.end, true),
                None => (x0 as usize, x1 as usize, false),
            };
            let (rx, ry) = (x0 as f64 + 0.5 - a[0], cy - a[1]);
            let mut along = rx * u[0] + ry * u[1];
            let mut across = rx * n[0] + ry * n[1];
            let row = yu * t.w;
            // The run has already been clipped. Only distance across the line
            // varies here. Skip the per-pixel blend cache for the AA fringe.
            if plain && exact {
                #[cfg(any(
                    all(target_arch = "wasm32", target_feature = "simd128"),
                    target_arch = "x86_64",
                    all(target_endian = "little", target_arch = "aarch64", target_feature = "neon")
                ))]
                if unit_color {
                    let px = &mut t.px[row + x0..row + x1];
                    let band = [inset_f - blur2, outset_f, blur2];
                    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                        super::simd::thin_run(simd, px, [across, n[0], inv_k], band, self.c)
                    });
                    continue;
                }
                for px in &mut t.px[row + x0..row + x1] {
                    let alpha = coverage(across.abs());
                    across += n[0];
                    if alpha <= 0.0 {
                        continue;
                    }
                    if alpha == 1.0
                        && let Some(color) = solid
                    {
                        *px = color;
                    } else {
                        *px = raster::blend_pixel(*px, self.c.map(|v| v * alpha));
                    }
                }
                continue;
            }
            for x in x0..x1 {
                let (al, ac) = (along, across);
                along += u[0];
                across += n[0];
                if !exact && !mask.get(x, yu) {
                    continue;
                }
                let dist = if round0 && al < 0.0 {
                    (al * al + ac * ac).sqrt()
                } else if round1 && al > len {
                    ((al - len) * (al - len) + ac * ac).sqrt()
                } else {
                    ac.abs()
                };
                let mut alpha = coverage(dist);
                if alpha <= 0.0 {
                    continue;
                }
                let i = row + x;
                if !t.visible(i) {
                    continue;
                }
                if let Some((dash, lo, hi, scale_x, dl, rows)) = dash {
                    let ls = la + dl * al.clamp(0.0, len);
                    let up = (ac * up_scale).clamp(-1.0, 1.0) as f32;
                    alpha *= raster::smoothstep(lo, hi, dash.sample((ls * scale_x) as f32, rows * (1.0 - up)));
                    if alpha <= 0.0 {
                        continue;
                    }
                }
                t.blend(i, self.c.map(|v| v * alpha));
            }
        }
    }
}

/// The screen points of each path of `b` with the line distance arriving at and leaving each
/// point, and each path's range in them, written into reusable buffers. Returns `false` if a
/// point does not project.
fn thin_points_into(
    b: LineSlice<'_>,
    project: impl Fn(P) -> P,
    pts: &mut Vec<(P, f64, f64)>,
    paths: &mut Vec<(usize, usize)>,
) -> bool {
    paths.clear();
    pts.clear();
    pts.reserve(b.vertices.len() / 2);
    for path in b.paths() {
        let first = pts.len();
        let mut last: Option<P> = None;
        for v in path {
            if last == Some(v.pos) {
                // Long lines restart `linesofar` with another vertex pair at the same point:
                // the next segment starts from the last distance given there.
                if let Some(pt) = pts.last_mut() {
                    pt.2 = v.linesofar;
                }
                continue;
            }
            last = Some(v.pos);
            let p = project(v.pos);
            if !(p[0].is_finite() && p[1].is_finite()) {
                return false;
            }
            pts.push((p, v.linesofar, v.linesofar));
        }
        if pts.len() - first < 2 {
            pts.truncate(first);
            continue;
        }
        paths.push((first, pts.len()));
    }
    true
}

#[cfg(test)]
fn thin_points(b: LineSlice<'_>, project: impl Fn(P) -> P) -> Option<(Vec<(P, f64, f64)>, Vec<(usize, usize)>)> {
    let (mut pts, mut paths) = (Vec::new(), Vec::new());
    thin_points_into(b, project, &mut pts, &mut paths).then_some((pts, paths))
}

/// `addOffsetDistances`: per vertex, how much longer the `line-offset` line is than the line up to
/// it, per unit of offset (times the line's `linesofar` per distance if `scaled`), scaled by `k`
/// into `out`. Between two vertices of a segment, the offset line is longer by the change in how
/// far their offset vectors reach along it; the vertices of a join share a position and add nothing.
fn offset_distances_into(b: LineSlice<'_>, scaled: bool, k: f64, out: &mut Vec<f64>) {
    out.clear();
    out.reserve(b.vertices.len());
    for (idx, path) in b.paths().enumerate() {
        let scale = if scaled { b.line_scales[idx] } else { 1.0 };
        let mut d = 0.0;
        let mut prev: Option<(P, P)> = None;
        for v in path {
            let side = if v.up { -1.0 } else { 1.0 };
            let o = v.offset.map(|o| side * o as f64 / EXTRUDE_SCALE);
            if let Some((p, po)) = prev {
                let (dx, dy) = (v.pos[0] - p[0], v.pos[1] - p[1]);
                if dx != 0.0 || dy != 0.0 {
                    d += ((o[0] - po[0]) * dx + (o[1] - po[1]) * dy) / (dx * dx + dy * dy).sqrt();
                }
            }
            out.push(d * scale * k);
            prev = Some((v.pos, o));
        }
    }
}

#[cfg(test)]
fn offset_distances(b: LineSlice<'_>, scaled: bool) -> Vec<f64> {
    let mut out = Vec::new();
    offset_distances_into(b, scaled, 1.0, &mut out);
    out
}

/// Projected: the dash / pattern position (in repeats, `k` per device pixel) of each line point.
/// Tiles clip lines at their own buffer, so counting from the clipped start would break the pattern
/// at tile edges: instead it starts at each crossing of the tile edge, stretched to a whole number
/// of repeats between crossings. Lines without crossings count from their start as usual.
fn edge_anchored_into(points: &[(P, P, f64)], starts: &[usize], k: f64, out: &mut Vec<f64>, anchors: &mut Vec<f64>) {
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
fn edge_anchored(points: &[(P, P, f64)], starts: &[usize], k: f64) -> Vec<f64> {
    let (mut out, mut anchors) = (Vec::new(), Vec::new());
    edge_anchored_into(points, starts, k, &mut out, &mut anchors);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_dash_restarts_at_a_straight_vertex() {
        use crate::{Renderer, View};
        use serde_json::json;
        let mut points = Vec::new();
        for (x, y) in [(76, 64), (436, 64), (436, 128), (76, 128), (76, 192), (300, 192), (436, 192)] {
            points.push([x as f64 * 360.0 / 512.0 - 180.0, crate::tile::mercator_lat(y as f64 / 512.0)]);
        }
        let style = json!({"version":8,
            "sources":{"s":{"type":"geojson","tolerance":0,"data":{"type":"Feature","properties":{},
                "geometry":{"type":"LineString","coordinates":points}}}},
            "layers":[{"id":"line","type":"line","source":"s",
                "paint":{"line-width":2,"line-dasharray":[3,2]},
                "layout":{"line-join":"round","line-cap":"butt"}}]});
        let view = View { tiled: false, ..View::tile(0, 0, 0, 512) };
        let pixels = Renderer::new(&style.to_string(), view).unwrap().render().unwrap();
        for dx in 0..100 {
            let alpha = pixels[(192 * 512 + 300 + dx) * 4 + 3];
            assert_eq!(alpha > 127, dx % 10 < 6, "after restart at {dx}");
        }
    }

    #[test]
    fn translucent_thin_dash_round_joins_cover_the_corner_once() {
        use crate::{Renderer, View};
        use serde_json::json;

        for points in [json!([[-6, 0], [0, 0], [0, 6]]), json!([[0, 6], [0, 0], [-6, 0]])] {
            let style = json!({"version":8,
                "sources":{"s":{"type":"geojson","data":{"type":"Feature","properties":{},
                    "geometry":{"type":"LineString","coordinates":points}}}},
                "layers":[{"id":"line","type":"line","source":"s",
                    "paint":{"line-width":2,"line-opacity":0.5,"line-color":"#ff0000","line-dasharray":[48,4]},
                    "layout":{"line-join":"round","line-cap":"butt"}}]});
            let view = View { center: [0., 0.], zoom: 3., tiled: false, ..View::tile(0, 0, 0, 128) };
            let mut renderer = Renderer::new(&style.to_string(), view).unwrap();
            let pixels = renderer.render().unwrap();
            assert_eq!(pixels[(63 * 128 + 63) * 4 + 3], 128);
            assert!(pixels.as_chunks::<4>().0.iter().all(|p| p[3] <= 128));
        }
    }

    #[test]
    fn translucent_thin_round_joins_cover_the_corner_once() {
        use crate::{Renderer, View};
        use serde_json::json;

        for points in [json!([[-6, 0], [0, 0], [0, 6]]), json!([[0, 6], [0, 0], [-6, 0]])] {
            let style = json!({"version":8,
                "sources":{"s":{"type":"geojson","data":{"type":"Feature","properties":{},
                    "geometry":{"type":"LineString","coordinates":points}}}},
                "layers":[{"id":"line","type":"line","source":"s",
                    "paint":{"line-width":2,"line-opacity":0.5,"line-color":"#ff0000"},
                    "layout":{"line-join":"round","line-cap":"butt"}}]});
            let view = View { center: [0., 0.], zoom: 3., tiled: false, ..View::tile(0, 0, 0, 128) };
            let mut renderer = Renderer::new(&style.to_string(), view).unwrap();
            let pixels = renderer.render().unwrap();
            assert_eq!(pixels[(63 * 128 + 63) * 4 + 3], 128);
            assert!(pixels.as_chunks::<4>().0.iter().all(|p| p[3] <= 128));
        }
    }

    /// Alpha channel of a 128 px view around the origin with one thin line layer.
    fn thin_line_alpha(geometry: serde_json::Value, layout: serde_json::Value) -> Vec<u8> {
        use crate::{Renderer, View};
        let style = serde_json::json!({"version":8,
            "sources":{"s":{"type":"geojson","data":{"type":"Feature","properties":{},"geometry":geometry}}},
            "layers":[{"id":"line","type":"line","source":"s",
                "paint":{"line-width":2,"line-color":"#ff0000"},"layout":layout}]});
        let view = View { center: [0., 0.], zoom: 3., tiled: false, ..View::tile(0, 0, 0, 128) };
        let mut renderer = Renderer::new(&style.to_string(), view).unwrap();
        renderer.render().unwrap().as_chunks::<4>().0.iter().map(|p| p[3]).collect()
    }

    #[test]
    fn thin_points_keep_restarted_line_distances() {
        // Past half of `MAX_LINE_DISTANCE` the builder restarts `linesofar` at the next point
        // with another vertex pair there (here the extra point before the sharp corner); the
        // segment after it must start from zero.
        let mut b = Builder::default();
        b.add_line(&[[0.0, 0.0], [20000.0, 0.0], [20000.0, 100.0]], false, "miter", "butt", 2.0, 1.05, 1.0);
        let (pts, paths) = thin_points(b.as_slice(), |p| p).unwrap();
        assert_eq!(paths, [(0, pts.len())]);
        // The restart: the point is reached past half the limit and left from zero.
        assert!(pts.iter().any(|p| p.1 > 16000.0 && p.2 == 0.0), "{pts:?}");
        // Every segment runs forward from the distance it leaves its start with.
        assert!(pts.windows(2).all(|w| w[1].1 > w[0].2), "{pts:?}");
    }

    #[test]
    fn thin_solid_spans_match_per_pixel_depth_path() {
        let mask = raster::Mask::from_quad(64, 32, [[3., 2.], [58., 2.], [58., 30.], [3., 30.]]);
        let background = [22, 91, 45, 128];
        for c in [[0.25, 0.5, 0.75, 1.], [0.15, 0.24, 0.06, 0.35]] {
            for blur2 in [1., 1.3, 2.25] {
                let line = ThinLine {
                    outset: 2.,
                    inset: 0.,
                    blur2,
                    c,
                    cap_round: false,
                    polygon: false,
                    join: Join::Miter(5.),
                    dash: None,
                };
                let draw = |cull| {
                    let mut t = Target::cleared(64, 32, background);
                    // A depth test that always passes forces the general pixel loop.
                    t.cull = cull;
                    t.occ = vec![0; t.px.len()];
                    for (a, b) in [([-5., 8.5], [70., 8.5]), ([61., 11.5], [0., 24.25]), ([26.75, -3.], [28.5, 35.])] {
                        line.segment(&mut t, &mask, a, b, 0., 1., [End::Butt; 2], 1., 2., raster::opaque_pixel(c));
                    }
                    t.px
                };
                let pixels = draw(false);
                assert!(pixels.iter().any(|&px| px != background));
                assert_eq!(pixels, draw(true));
            }
        }
    }

    #[test]
    fn thin_segments_beside_a_tile_only_lose_pixels_outside_it() {
        let background = [22, 91, 45, 128];
        let quad = |x0: f64, y0: f64, x1: f64, y1: f64| [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
        let whole = raster::Mask::from_quad(48, 40, quad(0., 0., 48., 40.));
        let tile = raster::Mask::from_quad(48, 40, quad(13., 11., 34., 29.));
        assert_eq!(tile.outer_bounds(), [13, 11, 34, 29]);
        let line = ThinLine {
            outset: 2.,
            inset: 0.,
            blur2: 1.,
            c: [0.15, 0.24, 0.06, 0.35],
            cap_round: false,
            polygon: false,
            join: Join::Miter(5.),
            dash: None,
        };
        let draw = |mask, a, b, end| {
            let mut t = Target::cleared(48, 40, background);
            line.segment(&mut t, mask, a, b, 0., 1., [end; 2], 1., 2., None);
            t.px
        };
        let mut touched = 0;
        for end in [End::Butt, End::RoundCap] {
            for i in 0..240 {
                // Slide segments of several slopes across every edge in quarter pixels.
                let s = i as f64 * 0.25 - 6.;
                for d in [[0., 9.], [9., 0.], [7., 5.], [-6., 8.], [9., 0.01]] {
                    for a in [[s, 15.], [20., s]] {
                        let b = [a[0] + d[0], a[1] + d[1]];
                        let (full, clipped) = (draw(&whole, a, b, end), draw(&tile, a, b, end));
                        for (k, (&f, &c)) in full.iter().zip(&clipped).enumerate() {
                            let inside = tile.get(k % 48, k / 48);
                            assert_eq!(c, if inside { f } else { background }, "{a:?} {b:?} at {k}");
                            touched += usize::from(c != background);
                        }
                    }
                }
            }
        }
        assert!(touched > 0);
    }

    #[test]
    fn thin_miter_tips_reach_past_a_large_miter_limit() {
        use serde_json::json;
        // A hairpin opening to the left: its miter tip points right along y = 64, about ten
        // half widths past the join at (64, 64).
        let geometry = json!({"type":"LineString","coordinates":[[-20, 2], [0, 0], [-20, -2]]});
        let a = thin_line_alpha(geometry, json!({"line-join":"miter","line-miter-limit":20}));
        let reach = (64..128).take_while(|&x| a[63 * 128 + x] > 0 || a[64 * 128 + x] > 0).count();
        assert!(reach >= 8, "miter tip covers only {reach} px");
    }

    #[test]
    fn thin_closed_line_strings_keep_their_caps() {
        use serde_json::json;
        let ring = [[-3, -3], [3, -3], [3, 3], [-3, 3], [-3, -3]];
        let alpha = |ty: &str| {
            let coordinates = if ty == "Polygon" { json!([ring]) } else { json!(ring) };
            thin_line_alpha(
                json!({"type":ty,"coordinates":coordinates}),
                json!({"line-join":"miter","line-cap":"butt"}),
            )
        };
        // The outer corner pixels at the start and end point, just outside the bottom-left vertex.
        let corner = |a: &[u8]| {
            let col = (0..128).find(|&x| a[64 * 128 + x] > 0).unwrap();
            let row = (0..128).rev().find(|&y| a[y * 128 + 64] > 0).unwrap();
            [(row, col), (row + 1, col), (row, col.saturating_sub(1))]
                .iter()
                .map(|&(y, x)| a[y * 128 + x])
                .max()
                .unwrap()
        };
        let line = alpha("LineString");
        let polygon = alpha("Polygon");
        // A line string ends in two butt caps that leave the outer corner open, like the strip;
        // a polygon outline joins its last segment to its first.
        let top_right = |a: &[u8]| {
            let col = (0..128).rev().find(|&x| a[64 * 128 + x] > 0).unwrap();
            let row = (0..128).find(|&y| a[y * 128 + 64] > 0).unwrap();
            a[row * 128 + col]
        };
        assert!(top_right(&line) > 0 && top_right(&polygon) > 0);
        assert!(corner(&polygon) > corner(&line), "{} vs {}", corner(&polygon), corner(&line));
    }

    #[test]
    fn degenerate_paths_do_not_poison_line_distances() {
        let mut b = Builder { clip: Some((0.25, 0.25)), ..Default::default() };
        b.add_line(&[[1.0, 1.0]; 3], false, "miter", "round", 2.0, 1.0, 1.0);
        assert!(b.clips.is_empty() && b.line_scales.is_empty() && b.line_starts.is_empty());
        b.add_line(&[[1.0, 1.0], [8.0, 1.0]], false, "miter", "round", 2.0, 1.0, 1.0);
        assert_eq!(b.line_scales, [0.0]);
        assert_eq!(b.line_starts, [0]);
        assert!(!b.vertices.is_empty());
        assert!(b.vertices.iter().all(|v| v.uv_x == 0.0 && v.split == 1));
    }

    #[test]
    fn degenerate_gradient_coordinates_sample_the_clip_start() {
        for nearest in [false, true] {
            let gradient = Gradient { width: 2, rows: vec![vec![[255, 0, 0, 255], [0, 0, 255, 255]]], nearest };
            assert_eq!(gradient.sample(f32::NAN, 1), [1.0, 0.0, 0.0, 1.0]);
            assert_eq!(gradient.sample(f32::MAX, 1), [0.0, 0.0, 1.0, 1.0]);
            assert_eq!(gradient.sample(0.5, 1), if nearest { [0.0, 0.0, 1.0, 1.0] } else { [0.5, 0.0, 0.5, 1.0] });
        }
    }

    #[test]
    fn solid_line_mask_requires_full_rectangular_coverage() {
        let mut mask = raster::Mask::from_quad(8, 8, [[1., 1.], [7., 1.], [7., 7.], [1., 7.]]);
        assert!(solid_line_mask(&mask, [1, 1, 7, 7]).is_none());
        assert!(solid_line_mask(&mask, [2, 2, 6, 6]).is_none());
        for clip in [[0, 1, 7, 7], [1, 0, 7, 7], [1, 1, 8, 7], [1, 1, 7, 8]] {
            assert!(solid_line_mask(&mask, clip).is_some());
        }
        mask.subtract(&raster::Mask::from_quad(8, 8, [[3., 3.], [5., 3.], [5., 5.], [3., 5.]]));
        assert!(!mask.get(4, 4));
        assert!(solid_line_mask(&mask, [1, 1, 7, 7]).is_some());
    }

    #[test]
    fn triangle_fans_reset_between_paths() {
        let mut b = Builder::default();
        for path in [&[false, true, true, true, false][..], &[], &[true, false, false]] {
            b.line_starts.push(b.vertices.len() as u32);
            for &up in path {
                b.add_half_vertex([0.0; 2], 0.0, 0.0, 0.0, 0.0, true, up);
            }
        }
        assert_eq!(b.as_slice().triangles().collect::<Vec<_>>(), [[0, 2, 1], [0, 3, 2], [0, 4, 3], [6, 7, 5]]);
    }

    fn projected_line_fixture(
        paths: Vec<Vec<[i32; 2]>>,
    ) -> (crate::style::Style, crate::mvt::Layer, crate::tile::Transform, crate::tile::RenderTile) {
        use crate::projection::test_crs::{WGS84, projected};
        use crate::reproject::{ProjectedView, Warp};
        use crate::tile::{RenderTile, TileId, Transform};
        let style = crate::style::Style::parse(serde_json::json!({
            "version":8, "sources":{"s":{"type":"vector"}},
            "layers":[{"id":"l","type":"line","source":"s","source-layer":"roads",
                "paint":{"line-width":2,"line-opacity":0.5}}]
        }));
        let roads = crate::mvt::Layer {
            name: "roads".into(),
            extent: 8192,
            features: vec![crate::mvt::Feature {
                id: None,
                ty: GeomType::LineString,
                properties: crate::expression::Properties::Object(Default::default()),
                geometry: crate::mvt::Geometry::from_paths(paths),
            }],
        };
        let laea = projected(
            "Lambert Azimuthal Equal Area",
            WGS84,
            &[("Latitude of natural origin", 52.), ("Longitude of natural origin", 10.)],
        );
        let view = ProjectedView::fit(&laea, [-50_000., -50_000., 50_000., 50_000.], 512, 1., 0);
        let (warp, _) = Warp::new(&view).unwrap();
        let transform = Transform::new([10., 52.], 9., 0., 512., 512., 1.).reprojected(std::rc::Rc::new(warp));
        let tile = RenderTile { canonical: TileId { z: 9, x: 270, y: 169 }, overscaled_z: 9, wrap: 0 };
        (style, roads, transform, tile)
    }

    #[test]
    fn projected_raw_line_preserves_curvature() {
        let (style, roads, transform, tile) = projected_line_fixture(vec![vec![[0, 4096], [8192, 4096]]]);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        assert!(ctx.smooth_tile(&tile) && !ctx.flat_tile(&tile));
        let q = ctx.tile_screen_quad(&tile).expect("certified quadratic");
        let buckets = Default::default();
        let mask = raster::Mask::from_quad(512, 512, [[0., 0.], [512., 0.], [512., 512.], [0., 512.]]);
        let tf = TileFeatures { tile, layer: &roads, mask: &mask, buckets: Some(&buckets) };
        let mut target = Target::new(512, 512);
        draw_line(
            &mut target,
            &style.layers[0],
            &ctx,
            std::slice::from_ref(&tf),
            9,
            22.,
            false,
            false,
            None,
            None,
            #[cfg(feature = "scene-capture")]
            None,
        );
        let key = crate::render::BucketKey::geometry(&style.layers[0], &ctx);
        let bucket = tf.cached_bucket::<LineBucket>(key).unwrap();
        let geom = bucket.geom.borrow();
        let LineGeom::Raw(raw) = &*geom else { panic!("expected fast path") };
        let [a, m, b] = [0., 4096., 8192.].map(|x| q.eval([x, 4096.]));
        assert!(target.px[m[1] as usize * 512 + m[0] as usize][3] > 0);
        assert!(((a[1] + b[1]) * 0.5 - m[1]).abs() > super::super::BEND_PX);
        assert!(raw.paths(raw.lines[0], &mut Vec::new()).any(|path| path.contains(&[4096., 4096.])));
    }

    #[test]
    fn known_empty_lines_skip_setup_without_starting_a_filter_pass() {
        let (_, mut roads, transform, tile) = projected_line_fixture(vec![vec![[0, 4096], [8192, 4096]]]);
        let class = crate::expression::Value::from_json(&serde_json::json!({"class":"road"}));
        let crate::expression::Value::Object(class) = class else { unreachable!() };
        roads.features[0].properties = crate::expression::Properties::Object(class);
        let layer = |id: &str, class: &str, opacity: f64| {
            serde_json::json!({"id":id,"type":"line","source":"s","source-layer":"roads",
                "filter":["==",["get","class"],class],"paint":{"line-width":2,"line-opacity":opacity}})
        };
        let style = crate::style::Style::parse(serde_json::json!({
            "version":8, "sources":{"s":{"type":"vector"}},
            "layers":[layer("rail", "rail", 0.), layer("road", "road", 1.), layer("path", "path", 1.)]
        }));
        let [rail, road, path] = &style.layers[..] else { unreachable!() };
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let buckets = Default::default();
        let mask = raster::Mask::from_quad(512, 512, [[0., 0.], [512., 0.], [512., 512.], [0., 512.]]);
        let tf = TileFeatures { tile, layer: &roads, mask: &mask, buckets: Some(&buckets) };
        let mut target = Target::new(512, 512);
        let mut draw = |layer| {
            draw_line(
                &mut target,
                layer,
                &ctx,
                std::slice::from_ref(&tf),
                9,
                22.,
                false,
                false,
                None,
                None,
                #[cfg(feature = "scene-capture")]
                None,
            )
        };
        let cached = |layer| tf.cached_geometry::<LineBucket>(layer, &ctx, 0.0, false);

        // Nothing is known yet, and a transparent layer does not find out.
        draw(rail);
        assert!(ctx.filter_matches.borrow().is_empty());
        assert!(!ctx.known_empty(rail, tf.tile) && cached(rail).is_none());

        // One pass answers for the whole group.
        draw(road);
        assert_eq!(ctx.filter_matches.borrow().len(), 1);
        assert!(!ctx.known_empty(road, tf.tile) && !cached(road).unwrap().is_empty());
        assert!(ctx.known_empty(rail, tf.tile) && ctx.known_empty(path, tf.tile));

        // An empty bucket for the transparent layer shows that it returned before reading paint.
        draw(rail);
        draw(path);
        assert!(cached(rail).unwrap().is_empty() && cached(path).unwrap().is_empty());
        assert_eq!(ctx.filter_matches.borrow().len(), 1);
    }

    #[test]
    fn projected_dashes_restart_between_paths_and_features() {
        let a = vec![[0, 4096], [3200, 4096]];
        let b = vec![[3200, 4096], [8192, 4096]];
        let c = vec![[0, 5200], [4096, 5400], [8192, 5200]];
        let (_, roads, transform, tile) = projected_line_fixture(vec![a.clone(), b.clone()]);
        let style = crate::style::Style::parse(serde_json::json!({
            "version":8, "sources":{"s":{"type":"vector"}},
            "layers":[{"id":"l","type":"line","source":"s","source-layer":"roads",
                "paint":{"line-width":5,"line-dasharray":[2,1]}}]
        }));
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let mask = raster::Mask::from_quad(512, 512, [[0., 0.], [512., 0.], [512., 512.], [0., 512.]]);
        let draw = |target: &mut Target, roads: &crate::mvt::Layer| {
            let tiles = [TileFeatures { tile, layer: roads, mask: &mask, buckets: None }];
            draw_line(
                target,
                &style.layers[0],
                &ctx,
                &tiles,
                9,
                22.,
                false,
                false,
                None,
                None,
                #[cfg(feature = "scene-capture")]
                None,
            );
        };
        let mut combined = roads.clone();
        let mut single = roads;
        single.features[0].geometry = crate::mvt::Geometry::from_paths(vec![c.clone()]);
        combined.features.push(single.features[0].clone());
        let mut actual = Target::new(512, 512);
        draw(&mut actual, &combined);
        let mut expected = Target::new(512, 512);
        for path in [a, b, c] {
            single.features[0].geometry = crate::mvt::Geometry::from_paths(vec![path]);
            draw(&mut expected, &single);
        }
        assert!(expected.px.iter().any(|p| p[3] != 0));
        assert!(actual.px == expected.px);
    }

    #[test]
    fn projected_multipath_fallback_blends_only_once() {
        let (style, roads, transform, tile) =
            projected_line_fixture(vec![vec![[0, 4096], [8192, 4096]], vec![[0, 8192], [8192, 8192]]]);
        let images = crate::sprite::ImageMap::default();
        let mask = raster::Mask::from_quad(512, 512, [[0., 0.], [512., 0.], [512., 512.], [0., 512.]]);
        let draw = |quad: Option<super::super::TileScreenQuad>| {
            let ctx = Ctx::new(&transform, &images);
            ctx.smooth_tiles.borrow_mut().insert(tile, (super::super::TileSmooth::Smooth, quad));
            let buckets = Default::default();
            let tiles = [TileFeatures { tile, layer: &roads, mask: &mask, buckets: Some(&buckets) }];
            let mut target = Target::new(512, 512);
            draw_line(
                &mut target,
                &style.layers[0],
                &ctx,
                &tiles,
                9,
                22.,
                false,
                false,
                None,
                None,
                #[cfg(feature = "scene-capture")]
                None,
            );
            target.px
        };
        // A quadratic whose second path overflows inside the buffer.
        let overflowing = super::super::TileScreenQuad {
            c0: [16., 16.],
            cu: [18., 0.],
            cv: [0., f64::MAX],
            cvv: [0., f64::MAX],
            cuu: [0.; 2],
            cuv: [0.; 2],
        };
        let exact = draw(None);
        assert!(exact.iter().any(|p| (127..=128).contains(&p[3])));
        assert!(draw(Some(overflowing)) == exact);
    }

    /// An orthographic view of the whole earth from 0°, 0°, and the tile that covers it.
    fn world_fixture(
        paths: Vec<Vec<[i32; 2]>>,
        paint: serde_json::Value,
    ) -> (crate::style::Style, crate::mvt::Layer, crate::tile::Transform, crate::tile::RenderTile) {
        let (_, roads, ..) = projected_line_fixture(paths);
        let style = crate::style::Style::parse(serde_json::json!({
            "version": 8,
            "sources": {"s": {"type": "vector"}},
            "layers": [{"id": "l", "type": "line", "source": "s", "source-layer": roads.name,
                "layout": {"line-cap": "round", "line-join": "round"}, "paint": paint}]
        }));
        let crs = crate::projection::test_crs::projected("Orthographic", crate::projection::test_crs::WGS84, &[]);
        let r = 6_378_137.0 * 1.02;
        let view = crate::reproject::ProjectedView::fit(&crs, [-r, -r, r, r], 256, 1., 0);
        let (warp, _) = crate::reproject::Warp::new(&view).unwrap();
        let transform =
            crate::tile::Transform::new([0., 0.], 0., 0., 256., 256., 1.).reprojected(std::rc::Rc::new(warp));
        (
            style,
            roads,
            transform,
            crate::tile::RenderTile { canonical: crate::tile::TileId { z: 0, x: 0, y: 0 }, overscaled_z: 0, wrap: 0 },
        )
    }

    fn draw_world(paths: Vec<Vec<[i32; 2]>>, ty: GeomType, draws: usize) -> Vec<[u8; 4]> {
        let paint = serde_json::json!({"line-width": 3, "line-color": "#000", "line-opacity": 0.5});
        let (style, mut roads, transform, tile) = world_fixture(paths, paint);
        roads.features[0].ty = ty;
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let mask = raster::Mask::from_quad(256, 256, [[0., 0.], [256., 0.], [256., 256.], [0., 256.]]);
        let buckets = Default::default();
        let tiles = [TileFeatures { tile, layer: &roads, mask: &mask, buckets: Some(&buckets) }];
        let mut px = Vec::new();
        for _ in 0..draws {
            let mut target = Target::new(256, 256);
            draw_line(
                &mut target,
                &style.layers[0],
                &ctx,
                &tiles,
                0,
                22.,
                false,
                false,
                None,
                None,
                #[cfg(feature = "scene-capture")]
                None,
            );
            px = target.px;
        }
        px
    }

    #[test]
    fn projected_thin_lines_end_flat_at_the_horizon() {
        // The equator, all the way around: only its near half shows.
        let px = draw_world(vec![vec![[0, 4096], [8192, 4096]]], GeomType::LineString, 1);
        let alpha = |x: usize, y: usize| px[y * 256 + x][3];
        assert!((126..=129).contains(&alpha(128, 128)));
        // The earth's radius is 125.5 px. A round cap would reach past it.
        assert!(alpha(4, 128) > 0);
        assert_eq!([alpha(1, 128), alpha(254, 128)], [0, 0]);
        // Nothing is painted twice.
        assert!(px.iter().all(|p| p[3] <= 129));
    }

    #[test]
    fn projected_thin_rings_cut_by_the_horizon_join_at_their_first_point() {
        // From 0° east past the horizon and back, starting and ending in view.
        let ring = vec![[4096, 3500], [7500, 3500], [7500, 4700], [4096, 4700], [4096, 3500]];
        let mut turned = ring[1..].to_vec();
        turned.push(ring[1]);
        let a = draw_world(vec![ring], GeomType::Polygon, 1);
        let b = draw_world(vec![turned], GeomType::Polygon, 1);
        assert!(a.iter().any(|p| p[3] > 0));
        assert!(a.iter().all(|p| p[3] <= 129));
        assert!(a.iter().zip(&b).all(|(p, q)| p[3].abs_diff(q[3]) <= 1));
    }

    #[test]
    fn projected_thin_lines_draw_the_same_from_kept_coordinates() {
        let line = vec![vec![[3000, 2500], [5000, 3500], [4500, 5500], [8000, 5000]]];
        assert!(draw_world(line.clone(), GeomType::LineString, 1) == draw_world(line, GeomType::LineString, 3));
    }

    #[test]
    fn flat_line_bucket_keeps_per_feature_slices_and_skips_degenerate_lines() {
        let doc = crate::style::Style::parse(serde_json::json!({
            "version": 8,
            "sources": { "s": { "type": "vector" } },
            "layers": [{ "id": "l", "type": "line", "source": "s", "source-layer": "roads" }]
        }));
        let mvt_layer = crate::mvt::Layer {
            name: "roads".into(),
            extent: 4096,
            features: vec![
                crate::mvt::Feature {
                    id: None,
                    ty: GeomType::LineString,
                    properties: crate::expression::Properties::Object(Default::default()),
                    geometry: crate::mvt::Geometry::from_paths(vec![vec![[0, 0], [0, 0], [1000, 0], [1000, 0]]]),
                },
                crate::mvt::Feature {
                    id: None,
                    ty: GeomType::LineString,
                    properties: crate::expression::Properties::Object(Default::default()),
                    geometry: crate::mvt::Geometry::from_paths(vec![vec![[500, 500]]]),
                },
                crate::mvt::Feature {
                    id: None,
                    ty: GeomType::LineString,
                    properties: crate::expression::Properties::Object(Default::default()),
                    geometry: crate::mvt::Geometry::from_paths(vec![
                        vec![[0, 100], [1000, 100]],
                        vec![[0, 200], [1000, 200]],
                    ]),
                },
            ],
        };
        let tile =
            crate::tile::RenderTile { canonical: crate::tile::TileId { z: 0, x: 0, y: 0 }, overscaled_z: 0, wrap: 0 };
        let transform = crate::tile::Transform::new([0.0, 0.0], 0.0, 0.0, 512.0, 512.0, 1.0);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let tf = TileFeatures { tile, layer: &mvt_layer, mask: &raster::Mask::empty(), buckets: None };
        let bucket = LineBucket::new(&doc.layers[0], &ctx, &tf, false);
        let geom = bucket.geom.borrow();
        let LineGeom::Tessellated(tess) = &*geom else { panic!("expected tessellated bucket") };
        assert_eq!(tess.lines.len(), 2);
        assert_eq!(tess.lines[0].feature, 0);
        assert_eq!(tess.lines[1].feature, 2);
        let first = tess.slice(tess.lines[0]);
        let second = tess.slice(tess.lines[1]);
        assert_eq!(first.line_starts, &[0]);
        assert_eq!(second.line_starts.len(), 2);
        assert_eq!(second.line_starts[0], 0);
        assert!(second.line_starts[1] > 0 && (second.line_starts[1] as usize) < second.vertices.len());
        assert_eq!(first.vertices.len() + second.vertices.len(), tess.vertices.len());
        assert_eq!(offset_distances(second, true).len(), second.vertices.len());

        // Verify lazy promotion from `Raw` produces identical tessellated geometry.
        let raw_bucket = LineBucket::new(&doc.layers[0], &ctx, &tf, true);
        assert!(matches!(&*raw_bucket.geom.borrow(), LineGeom::Raw(_)));
        raw_bucket.ensure_tessellated(&doc.layers[0], &ctx, &tf.tile);
        let raw_geom = raw_bucket.geom.borrow();
        let LineGeom::Tessellated(promoted) = &*raw_geom else { panic!("expected promoted tessellated bucket") };
        assert_eq!(promoted.lines.len(), tess.lines.len());
        assert_eq!(promoted.line_starts, tess.line_starts);
        assert_eq!(promoted.line_scales, tess.line_scales);
        assert_eq!(promoted.vertices.len(), tess.vertices.len());
        for (a, b) in promoted.vertices.iter().zip(&tess.vertices) {
            assert_eq!(a.pos, b.pos);
            assert_eq!(a.extrude, b.extrude);
            assert_eq!(a.offset, b.offset);
            assert_eq!(a.round, b.round);
            assert_eq!(a.up, b.up);
            assert_eq!(a.linesofar, b.linesofar);
        }
    }

    #[test]
    fn dashes_restart_at_tile_edges() {
        // A straight line through the tile, starting in either buffer: the tile edges (x = 0 and
        // x = EXTENT) are at whole repeats, up to interpolating across the edge between points.
        for start in [-100.0, -37.0] {
            let points: Vec<(P, P, f64)> =
                (0..=100).map(|i| start + i as f64 * 100.0).map(|x| ([x, 10.0], [x, 0.0], x - start)).collect();
            let out = edge_anchored(&points, &[0], 0.03);
            let at = |x: f64| {
                let i = points.iter().position(|p| p.0[0] >= x).unwrap();
                let (a, b) = (points[i - 1].0[0], points[i].0[0]);
                out[i - 1] + (out[i] - out[i - 1]) * (x - a) / (b - a)
            };
            for edge in [0.0, EXTENT] {
                let x = at(edge);
                assert!((x - x.round()).abs() < 1e-3, "{start} {edge} {x}");
            }
        }
    }
    #[test]
    fn dash_neighbors_match_float_sampling_at_large_phases() {
        let mut dash = make_dash(&[2., 1.], false);
        // Compare with wrapping each texel separately after adding one in float space.
        dash.rows[0] = std::array::from_fn(|i| i as u8);
        let width = LINE_ATLAS_WIDTH as f32;
        let limit = (1 << f32::MANTISSA_DIGITS) as f32 / width;
        for u in [0.1, 1.25, limit.next_down(), limit, limit.next_up(), 2. * limit, 1e12, 1e24] {
            for phase in [u, -u] {
                let tx = phase * width - 0.5;
                let x = tx.floor();
                let f = tx - x;
                let texel = |x: f32| (x as i64).rem_euclid(LINE_ATLAS_WIDTH as i64) as f32;
                let expected = (texel(x) * (1. - f) + texel(x + 1.) * f) / 255.;
                assert_eq!(dash.sample(phase, 0.), expected);
            }
        }
    }

    #[test]
    fn dash_first_row_interpolates_across_the_repeat_boundary() {
        for round in [false, true] {
            let dash = make_dash(&[2., 1.], round);
            let width = LINE_ATLAS_WIDTH as f32;
            let row = &dash.rows[0];
            let seam = (row[LINE_ATLAS_WIDTH - 1] as f32 + row[0] as f32) * 0.5 / 255.;
            assert!(dash.sample(0., f32::NAN).is_nan());
            assert_eq!(dash.sample(0., -1.), seam);
            if round {
                let mid = (row[0] as f32 + dash.rows[1][0] as f32) * 0.5 / 255.;
                assert_eq!(dash.sample(0.5 / width, 0.5), mid);
            }
            for period in [-1., 0., 1.] {
                assert_eq!(dash.sample(period, -0.), seam);
                assert_eq!(dash.sample(period + 0.5 / width, 0.), row[0] as f32 / 255.);
                assert_eq!(dash.sample(period - 0.5 / width, 0.), row[LINE_ATLAS_WIDTH - 1] as f32 / 255.);
            }
        }
    }

    #[test]
    fn zero_length_gaps_and_dashes_coalesce_adjacent_runs() {
        let dash = make_dash(&[1., 0., 2., 1., 0., 2.], false);
        let merged = make_dash(&[3., 3.], false);
        assert_eq!(dash.length, merged.length);
        assert_eq!(dash.rows, merged.rows);
    }

    #[test]
    fn gapless_dash_requires_full_coverage() {
        let dash = make_dash(&[2.0, 0.0], false);
        let gamma = 1.0 / dash.length as f32;
        assert!(dash.is_solid(gamma, 1.0));
        assert!(!dash.is_solid(gamma, 0.5));
        assert!(!dash.is_solid(gamma, 0.0));
        assert!(raster::smoothstep(-0.5, 1.5, dash.sample(0.25, 0.0)) < 1.0);
        assert!(!make_dash(&[2.0, 1.0], false).is_solid(gamma, 4.0));
        assert!(!make_dash(&[2.0, 0.0], true).is_solid(gamma, 4.0));
        assert!(!make_dash(&[0.0, 0.0], false).is_solid(gamma, 4.0));
    }

    #[test]
    fn offscreen_endpoints_and_centerlines_can_still_cover_the_view() {
        use crate::{Renderer, View};
        use serde_json::json;

        // Keep both widths above the thin-line threshold to exercise the triangle path.
        let visible = |line: [[i32; 2]; 2], width: i32, shift: i32| {
            let style = json!({
                "version": 8,
                "sources": {"g": {"type": "geojson", "data": {
                    "type": "Feature", "properties": {},
                    "geometry": {"type": "LineString", "coordinates": line}
                }}},
                "layers": [{"id": "road", "source": "g", "type": "line", "paint": {
                    "line-width": width, "line-translate": [shift, 0]
                }}]
            });
            let view = View { width: 64, height: 64, tiled: false, ..View::tile(0, 0, 0, 512) };
            let mut renderer = Renderer::new(&style.to_string(), view).unwrap();
            renderer.render().unwrap().as_chunks::<4>().0.iter().any(|p| p[3] != 0)
        };
        assert!(visible([[-60, 0], [60, 0]], 10, 0));
        // 28 degrees east is about eight pixels beyond the right edge.
        let east = [[28, -10], [28, 10]];
        assert!(!visible(east, 10, 0));
        assert!(visible(east, 20, 0));
        assert!(visible(east, 10, -12));
    }

    #[test]
    fn line_plan_matches_scalar_paint_across_zooms_and_shared_layouts() {
        use crate::{Renderer, View};
        use serde_json::json;
        let features: Vec<_> = (0..16)
            .map(|i| {
                let y = 1.0 + f64::from(i);
                let w = if i == 3 { json!("bad") } else { json!(i % 3 + 1) };
                json!({"type":"Feature","properties":{"w":w,"kind":i%2},
                "geometry":{"type":"LineString","coordinates":[[1,y],[24,y]]}})
            })
            .collect();
        let style = json!({"version":8,
        "sources":{"g":{"type":"geojson","data":{"type":"FeatureCollection","features":features}}},
        "layers":[
            {"id":"casing","source":"g","type":"line","paint":{
                "line-width":["interpolate",["linear"],["zoom"],2,["number",["get","w"]],3,6],
                "line-color":["match",["get","kind"],1,"red","blue"]
            }},
            {"id":"stroke","source":"g","type":"line","paint":{
                "line-width":["number",["get","w"]],
                "line-opacity":["match",["get","kind"],1,0.009,0.01],
                "line-color":"white"
            }},
            {"id":"ramp","source":"g","type":"line","paint":{
                "line-offset":["number",["get","w"]],
                "line-color":["interpolate",["linear"],["zoom"],2,"orange",3,"purple"]
            }}
        ]})
        .to_string();
        let view = |zoom| View { center: [12., 8.], zoom, tiled: false, ..View::tile(0, 0, 0, 256) };
        let mut optimized = Renderer::new(&style, view(2.)).unwrap();
        let mut at_z2 = None;
        for z in [2., 2.75, 2.25, 2.] {
            optimized.set_view(view(z));
            let actual = optimized.render().unwrap();
            assert!(actual.iter().any(|&v| v != 0));
            if z == 2. {
                if let Some(prev) = &at_z2 {
                    assert_eq!(&actual, prev);
                } else {
                    at_z2 = Some(actual);
                }
            }
            assert!((0..3).all(|i| optimized.style.layers[i].line_plan.get().is_some()));
        }
    }

    #[test]
    fn shared_line_properties_match_per_feature_evaluation() {
        use crate::{Renderer, View};
        // Keep the same bucket across fractional zooms. The dash period uses the integer
        // zoom's width while the stroke itself uses the current camera zoom.
        let mut style = serde_json::json!({
            "version": 8,
            "sources": {"g": {"type": "geojson", "data": {"type": "FeatureCollection", "features": [
                {"type": "Feature", "properties": {"join": "round", "w": 3}, "geometry": {"type": "LineString", "coordinates": [[-9,1],[0,4],[9,1]]}},
                {"type": "Feature", "properties": {"join": "round", "w": 3}, "geometry": {"type": "LineString", "coordinates": [[-9,-4],[0,-1],[9,-4]]}}
            ]}}},
            "layers": [{"id": "l", "source": "g", "type": "line", "layout": {"line-join": "round"},
                "paint": {"line-color": "#0088ff", "line-dasharray": [3, 2],
                    "line-width": ["interpolate", ["linear"], ["zoom"], 2, 3, 3, 11]}}]
        });
        let view = |zoom| View { center: [0.0, 0.0], zoom, tiled: false, ..View::tile(0, 0, 0, 256) };
        let mut shared = Renderer::new(&style.to_string(), view(2.0)).unwrap();
        style["layers"][0]["layout"]["line-join"] = serde_json::json!(["get", "join"]);
        style["layers"][0]["paint"]["line-width"][4] = serde_json::json!(["number", ["get", "w"]]);
        style["layers"][0]["paint"]["line-dasharray"] =
            serde_json::json!(["case", ["has", "w"], ["literal", [3, 2]], ["literal", [2, 3]]]);
        let dynamic = style.to_string();
        let mut previous = None;
        for zoom in [2.0, 2.75, 2.25, 2.0] {
            let mut reference = Renderer::new(&dynamic, view(zoom)).unwrap();
            assert!(!reference.style.layers[0].paint(crate::expression::style::Paint::LineWidth).is_feature_constant());
            assert!(
                !reference.style.layers[0].paint(crate::expression::style::Paint::LineDasharray).is_feature_constant()
            );
            shared.set_view(view(zoom));
            let rgba = shared.render().unwrap();
            assert!(rgba.iter().any(|&v| v != 0));
            assert!(rgba == reference.render().unwrap(), "zoom {zoom}");
            assert!(previous.as_ref() != Some(&rgba));
            previous = Some(rgba);
        }
    }

    #[test]
    fn packed_path_preserves_exact_coordinates() {
        let mut points = vec![[0., 8192.]; 80];
        points.extend([[-0., 0.], [0., -0.], [-32768., 2.], [4.125, 5.], [1e5, -32768.], [f64::NAN, f64::INFINITY]]);
        let packed = PackedPath::encode(&points).unwrap();
        for (k, p) in points.iter().enumerate() {
            assert_eq!(packed.get(k).map(f64::to_bits), p.map(f64::to_bits));
        }
        assert!(PackedPath::encode(&[[0.125, 0.]; 64]).is_none());
    }

    #[test]
    fn plain_points_borrow_ranges_and_project_once() {
        let points: Vec<P> = (0..128).map(|x| [x as f64, 27.]).collect();
        let raw = RawPoints::new(points.clone(), None);
        let mut scratch = Vec::new();
        assert_eq!(raw.slice(40..45, &mut scratch), &points[40..45]);
        assert_eq!(scratch.capacity(), 0);
        let crs = raw.crs(|[x, y]| [2. * x, y + 3.]);
        assert_eq!(crs.get(43), [86., 30.]);
        assert!(std::ptr::eq(crs, raw.crs(|_| panic!("already projected"))));
    }

    #[test]
    fn screen_ranges_use_original_offsets_even_when_packing_falls_back() {
        let project = |[x, y]: P| [2. * x, y + 3.];
        for fraction in [0., 0.25] {
            let mut points: Vec<P> = (0..128).map(|x| [x as f64 + fraction, 27.]).collect();
            points[41][0] = -32768.;
            let offsets = points.iter().copied().map(project).collect();
            let raw = RawPoints::new(points.clone(), Some(offsets));
            assert_eq!(matches!(raw, RawPoints::Packed { .. }), fraction == 0.);
            let crs = raw.crs(|_| panic!("already projected"));
            let mut out = Vec::new();
            raw.extend_screen(&mut out, 40..45, |k, p| (p, crs.get(k)));
            assert_eq!(out, points[40..45].iter().map(|&p| (p, project(p))).collect::<Vec<_>>());
        }
    }

    #[test]
    fn packed_path_restores_nonzero_feature_ranges() {
        let mut points: Vec<P> = (0..128).map(|x| [x as f64, 27.]).collect();
        points[41][0] = -32768.;
        points[72][1] = 374.25;
        let raw = RawLines {
            points: RawPoints::new(points.clone(), Some(points.iter().copied().collect())),
            path_starts: vec![0, 0, 10, 41],
            ..Default::default()
        };
        assert!(matches!(raw.points, RawPoints::Packed { .. }));
        let mut scratch = vec![[98., 192.]];
        for fl in [
            FeatureLines::new(1, false, 40..128, 1..4, UNBOUNDED_I16),
            FeatureLines::new(0, false, 0..40, 0..1, UNBOUNDED_I16),
        ] {
            let paths = raw.paths(fl, &mut scratch);
            assert_eq!(paths.clone().count(), raw.ranges(fl).count());
            for (path, range) in paths.zip(raw.ranges(fl)) {
                assert_eq!(path, &points[range]);
            }
        }
    }

    #[test]
    fn packed_path_checks_exception_index_before_narrowing() {
        let mut points = vec![[0., 1.]; 4 * 65537];
        for (i, p) in points[..65536].iter_mut().enumerate() {
            p[1] = i as f64 + 0.5;
        }
        let packed = PackedPath::encode(&points).unwrap();
        for i in [32767, 32768, 65535] {
            assert_eq!(packed.get(i), points[i]);
        }
        points[65536][0] = 1.5;
        assert!(PackedPath::encode(&points).is_none());
    }
}
