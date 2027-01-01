//! Elevated GeoJSON lines. Clip the centerline to its owner tile before
//! projecting. Interpolate altitude across tile edges and terrain samples.
use super::{FeatureIndex, Layer, Renderer, Surface, camera::Camera};
use crate::{
    Error,
    geojson::HeightMode,
    mvt::Geometry,
    render::globe::{GlobeCamera, Place},
    render::{self, Ctx, EXTENT, TileFeatures},
    source::Data,
};
use std::sync::Arc;

impl Renderer {
    pub(crate) fn line_height(&self, layer: &Layer) -> Option<HeightMode> {
        if layer.layer_type() != &crate::LayerType::Line {
            return None;
        }
        let Data::GeoJson { index, .. } = &self.sources.get(layer.source()?)?.data else { return None };
        let mode = index.height_mode();
        (mode != HeightMode::None).then_some(mode)
    }
}

type Vertex = [f64; 3];
fn interpolate(a: Vertex, b: Vertex, t: f64) -> Vertex {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

fn owned(a: Vertex, b: Vertex) -> Option<[Vertex; 2]> {
    let (mut lo, mut hi) = (0f64, 1f64);
    for k in 0..2 {
        let d = b[k] - a[k];
        if d == 0. {
            if !(0.0..EXTENT).contains(&a[k]) {
                return None;
            }
        } else {
            let (u, v) = (-a[k] / d, (EXTENT - a[k]) / d);
            lo = lo.max(u.min(v));
            hi = hi.min(u.max(v));
        }
    }
    (hi > lo).then(|| [interpolate(a, b, lo), interpolate(a, b, hi)])
}

/// Bound the geometry created by densifying globe lines across the frame.
pub(super) const GLOBE_ROWS: usize = (8 << 20) / size_of::<[u32; 4]>();

fn overflow() -> Error {
    Error::Unsupported("globe elevated lines exceed 8 MiB".into())
}

fn globe_segment(
    globe: &GlobeCamera,
    place: &Place,
    ends: [Vertex; 2],
    height: impl Fn(Vertex) -> f64,
) -> Option<[Vertex; 2]> {
    let project = |p: Vertex| {
        let (v, _) = globe.raise(place, [p[0], p[1]], height(p))?;
        let [x, y, z, w, ..] = v;
        place.shows(&v).then(|| [x / w, y / w, (z / w - 2e-7).max(0.)])
    };
    match ends.map(project) {
        [Some(a), Some(b)] => Some([a, b]),
        [None, None] => None,
        pair => {
            let i = usize::from(pair[0].is_none());
            let mut out = [pair[i]?; 2];
            out[1 - i] = super::camera::boundary(ends[i], ends[1 - i], out[i], |p, _| project(p));
            Some(out)
        }
    }
}

/// Extrude in device pixels after projection so a vertical segment has a
/// well-defined width. All triangles are also used for visibility queries.
struct Stroke<'a> {
    radius: f64,
    join: &'a str,
    cap: &'a str,
    miter: f64,
    color: u32,
}

impl Stroke<'_> {
    fn draw(&self, points: &[Vertex], rows: &mut Vec<[u32; 4]>, limit: usize) -> Result<(), Error> {
        if points.len() < 2 {
            return Ok(());
        }
        let mut exceeded = false;
        let r = self.radius;
        let mut triangle = |tri: [Vertex; 3]| {
            if rows.len() + 3 > limit {
                exceeded = true;
                return;
            }
            if limit != usize::MAX && rows.len() + 3 > rows.capacity() {
                let capacity = rows.capacity().max(6).saturating_mul(2).min(limit);
                rows.reserve_exact(capacity - rows.len());
            }
            rows.extend(
                tri.map(|[x, y, z]| [(x as f32).to_bits(), (y as f32).to_bits(), (z as f32).to_bits(), self.color]),
            )
        };
        let offset = |p: Vertex, [x, y]: [f64; 2]| [p[0] + r * x, p[1] + r * y, p[2]];
        let disk = |p, triangle: &mut dyn FnMut([Vertex; 3])| {
            let n = (std::f64::consts::PI * r.sqrt()).ceil().clamp(8., 48.) as usize;
            let mut last = offset(p, [1., 0.]);
            for i in 1..=n {
                let (s, c) = (std::f64::consts::TAU * i as f64 / n as f64).sin_cos();
                let next = offset(p, [c, s]);
                triangle([p, last, next]);
                last = next;
            }
        };
        let closed = points.first() == points.last();
        let normal = |a: Vertex, b: Vertex| {
            let (x, y) = (a[1] - b[1], b[0] - a[0]);
            let len = x.hypot(y);
            (len > 1e-8).then(|| [x / len, y / len])
        };
        let mut previous = if closed { normal(points[points.len() - 2], points[0]) } else { None };
        for (i, pair) in points.windows(2).enumerate() {
            let (mut a, mut b) = (pair[0], pair[1]);
            let Some(n) = normal(a, b) else { continue };
            if let Some(m) = previous {
                let cross = m[0] * n[1] - m[1] * n[0];
                let dot = m[0] * n[0] + m[1] * n[1];
                if self.join == "round" && dot < 0.99999 {
                    disk(a, &mut triangle);
                } else if cross.abs() > 1e-8 {
                    let sign = -cross.signum();
                    let left = offset(a, m.map(|v| sign * v));
                    let right = offset(a, n.map(|v| sign * v));
                    triangle([a, left, right]);
                    if self.join == "miter" && 2. <= self.miter * self.miter * (1. + dot) {
                        let corner = offset(a, std::array::from_fn(|k| sign * (m[k] + n[k]) / (1. + dot)));
                        triangle([left, corner, right]);
                    }
                }
            } else if self.cap == "round" {
                disk(a, &mut triangle);
            } else if self.cap == "square" {
                a = offset(a, [-n[1], n[0]]);
            }
            if !closed && i + 2 == points.len() {
                if self.cap == "round" {
                    disk(b, &mut triangle);
                } else if self.cap == "square" {
                    b = offset(b, [n[1], -n[0]]);
                }
            }
            let neg = n.map(|v| -v);
            let [l, r, u, v] = [offset(a, n), offset(a, neg), offset(b, n), offset(b, neg)];
            triangle([l, r, u]);
            triangle([u, r, v]);
            previous = Some(n);
        }
        if exceeded { Err(overflow()) } else { Ok(()) }
    }
}

pub(super) fn lines(
    layer: &Layer,
    mode: HeightMode,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    camera: &Camera,
    mut index: Option<&mut FeatureIndex>,
    remaining: &mut usize,
) -> Result<Surface, Error> {
    let globe = ctx.globe.filter(|g| g.globeness > 0.);
    let limit = if globe.is_some() { *remaining } else { usize::MAX };
    let [w, h] = ctx.transform.pixel_size();
    if let Some(idx) = &mut index {
        idx.begin_layer(layer, [0, 0, w, h]);
    }
    let mut rows = Vec::new();
    let mut picks = Vec::new();
    let mut points = Vec::new();
    for (tile_i, tf) in tiles.iter().enumerate() {
        let world = ctx.tile_to_world(&tf.tile);
        let tr = ctx.translate(layer, "line", &tf.tile);
        let to_world = |[x, y, z]: Vertex| {
            let [u, v] = world([x, y]);
            [u + tr[0], v + tr[1], z]
        };
        let (place, other) = globe.map(|g| g.places(ctx, &tf.tile, tr)).map(|(p, q)| (Some(p), q)).unwrap_or_default();
        let cell = globe.map(|g| g.grid(&tf.tile).cell());
        for f in ctx.bucket_features(layer, tf, Some("line-sort-key")) {
            let Geometry::Ready(g) = &tf.layer.features[f.index].geometry else { continue };
            let paint = |key: &str| ctx.paint(layer, key, Some(&f), &tf.tile);
            let width = render::num(&paint("line-width")) * ctx.transform.pixel_ratio;
            let color = render::color(&paint("line-color"), render::num(&paint("line-opacity")));
            if !width.is_finite() || width <= 0. || color[3] <= 0. {
                continue;
            }
            let rgba = u32::from_le_bytes(color.map(|c| (c * 255.).round() as u8));
            use crate::expression::style::Layout;
            let layout = |k| ctx.layout(layer, k, Some(&f), &tf.tile);
            let join = layout(Layout::LineJoin);
            let cap = layout(Layout::LineCap);
            let stroke = Stroke {
                radius: width * 0.5,
                join: join.as_str().unwrap_or("miter"),
                cap: cap.as_str().unwrap_or("butt"),
                miter: render::num(&layout(Layout::LineMiterLimit)),
                color: rgba,
            };
            let start = rows.len();
            for side in std::iter::once(place.as_ref()).chain(other.as_ref().map(Some)) {
                let mut heights = g.z.iter();
                for path in g.iter() {
                    let mut previous = None;
                    for &[x, y] in path {
                        let p = [x as f64, y as f64, heights.next().copied().unwrap_or(0.) as f64];
                        let Some(a) = previous.replace(p) else { continue };
                        let Some([a, b]) = owned(a, p) else { continue };
                        let relative = mode == HeightMode::Ground;
                        let [u, v] = [a, b].map(to_world);
                        let mut steps = if relative { camera.ground_steps(u, v) } else { 1 };
                        if let Some(cell) = cell {
                            let span = (b[0] - a[0]).abs().max((b[1] - a[1]).abs());
                            steps = steps.max((span / cell).ceil() as usize);
                        } else if ctx.transform.is_projected() {
                            let span = (v[0] - u[0]).abs().max((v[1] - u[1]).abs());
                            steps = steps.max((span * 360. / ctx.transform.world_size).ceil() as usize);
                        }
                        let mut last = a;
                        for j in 1..=steps {
                            let next = if j == steps { b } else { interpolate(a, b, j as f64 / steps as f64) };
                            let pair = [last, next];
                            let segment = if let (Some(globe), Some(side)) = (globe, side) {
                                globe_segment(globe, side, pair, |p| camera.altitude_at(to_world(p), relative))
                            } else {
                                camera.line_segment(pair.map(to_world), relative)
                            };
                            if let Some([a, b]) = segment {
                                if points.len() > limit / 6 {
                                    return Err(overflow());
                                }
                                if points.last() != Some(&a) {
                                    stroke.draw(&points, &mut rows, limit)?;
                                    points.clear();
                                    points.push(a);
                                }
                                if a != b {
                                    points.push(b);
                                }
                            }
                            last = next;
                        }
                    }
                    stroke.draw(&points, &mut rows, limit)?;
                    points.clear();
                }
            }
            if index.is_some() && start < rows.len() {
                picks.push((tile_i, f, start..rows.len()));
            }
        }
    }
    if globe.is_some() {
        // Charge the full allocation, including capacity retained for picking.
        *remaining -= rows.capacity();
    }
    let rows: Surface = Arc::new(rows.into());
    if let Some(idx) = index {
        for (i, f, range) in picks {
            let mut lo = [f32::INFINITY; 3];
            let mut hi = [f32::NEG_INFINITY; 3];
            for v in rows.section(&range) {
                for k in 0..3 {
                    let value = f32::from_bits(v[k]);
                    lo[k] = lo[k].min(value);
                    hi[k] = hi[k].max(value);
                }
            }
            let tile = crate::query::BuildingTile::new(&tiles[i], false, std::iter::once((&f, range, [lo, hi])));
            idx.buildings(&rows, &Arc::new(tile), None);
        }
    }
    Ok(rows)
}

#[test]
fn globe_segment_clips_at_the_horizon_in_either_direction() {
    let view = crate::View { center: [0., 0.], zoom: 0., tiled: false, ..crate::View::tile(0, 0, 0, 512) };
    let warp = crate::reproject::Warp::new_globe(&view, 1.).0;
    let globe = GlobeCamera::new(&view, &warp);
    let renderer = Renderer::new(r#"{"version":8,"sources":{},"layers":[]}"#, view).unwrap();
    let ctx = renderer.ctx_for(&globe.flat);
    let (place, _) = globe.places(&ctx, &render::dummy_tile(), [0.; 2]);
    let inside = [EXTENT / 2., EXTENT / 2., 0.];
    let outside = [EXTENT * 0.9, EXTENT / 2., 100.];
    let segment = |a, b| globe_segment(&globe, &place, [a, b], |p| p[2]);
    let [a, b] = segment(inside, outside).unwrap();
    assert!(b[0] > a[0] + 60. && b[0] < a[0] + 90.);
    assert_eq!(segment(outside, inside), Some([b, a]));
    assert!(segment(outside, outside).is_none());
}

#[test]
fn round_caps_cannot_overrun_the_remaining_globe_budget() {
    let stroke = Stroke { radius: 2., join: "round", cap: "round", miter: 2., color: 0 };
    let mut rows = Vec::new();
    assert!(stroke.draw(&[[0., 0., 0.], [10., 10., 0.]], &mut rows, 17).is_err());
    assert_eq!(rows.len(), 15);
    assert!(rows.capacity() <= 17);
}
