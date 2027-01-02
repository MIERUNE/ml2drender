//! Integrate the Gaussian along a segment or over horizontal strips of a polygon.
//! The integral of a normalized Gaussian across a long line or inside a large
//! polygon is one, independent of the radius, vertex count and tile splits.
use super::{Ctx, EXTENT, Layer, TileFeatures, f16, raster};
use crate::expression::style::Layout;
use crate::mvt::GeomType;
use crate::render::{Granularity, PROJECTED_SEGMENT, Split, bucket::scale_point, dummy_tile};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Mode {
    Point,
    Line,
    Polygon,
}

impl Mode {
    pub(super) fn of(layer: &Layer, ctx: &Ctx) -> Self {
        match ctx.layout(layer, Layout::HeatmapGeometryMode, None, &dummy_tile()).as_str() {
            Some("line") => Self::Line,
            Some("polygon") => Self::Polygon,
            _ => Self::Point,
        }
    }

    pub(super) fn extended(self, ty: GeomType) -> bool {
        self != Self::Point && matches!(ty, GeomType::LineString | GeomType::Polygon)
    }
}

type Point = [f64; 2];

/// A segment (zero half-height) or an axis-aligned rectangle in device pixels.
/// The two half lengths specify the extent *before* blurring.
pub(super) struct Kernel {
    pub center: [f32; 2],
    pub axis: [f32; 2],
    pub half: [f32; 2],
    pub sigma: f32,
    pub weight: f32,
}

/// Integrate the standard normal over [-half, half] relative to x. Use the
/// same approximation to the normal CDF (A&S 26.2.17) in pictures.ts.
fn integral(x: f32, half: f32) -> f32 {
    fn cdf(x: f32) -> f32 {
        let t = 1. / (1. + 0.2316419 * x.abs());
        let p = ((((1.3302745 * t - 1.821256) * t + 1.7814779) * t - 0.35656378) * t + 0.31938154) * t;
        let tail = super::GAUSS_COEF * (-0.5 * x * x).exp() * p;
        if x < 0. { tail } else { 1. - tail }
    }
    let x = x.abs();
    if x < half - 5. {
        return 1.;
    }
    (cdf(half - x) - cdf(-half - x)).max(0.)
}

#[cfg(simd)]
mod wide {
    use crate::render::{v128::*, x4::lanes};

    #[inline]
    fn vector([a, b, c, d]: [f32; 4]) -> v128 {
        f32x4(a, b, c, d)
    }

    // The same two half-float roundings as the scalar path. Densities and
    // contributions are nonnegative, so the unsigned bit order is numeric.
    #[inline]
    fn half(x: v128) -> v128 {
        let low = v128_and(u32x4_shr(x, 13), u32x4_splat(1));
        let rounded = i32x4_add(i32x4_add(x, u32x4_splat(0xfff)), low);
        let normal = v128_andnot(rounded, u32x4_splat(0x1fff));
        let bias = f32x4_splat(0.5);
        let sub = f32x4_sub(f32x4_add(x, bias), bias);
        let result = v128_bitselect(sub, normal, u32x4_lt(x, u32x4_splat(0x3880_0000)));
        let overflow = u32x4_ge(x, u32x4_splat(0x477f_f000));
        let inf = f32x4_splat(f32::INFINITY);
        v128_bitselect(v128_bitselect(x, inf, u32x4_gt(x, inf)), result, overflow)
    }

    #[inline]
    fn add(dst: &mut [f32; 4], value: v128) {
        *dst = lanes(half(f32x4_add(vector(*dst), half(value))));
    }

    #[inline]
    pub(super) fn area(dst: &mut [f32; 4], x: [f32; 4], y: f32) {
        add(dst, f32x4_mul(vector(x), f32x4_splat(y)));
    }

    #[inline]
    fn exp_neg(x: v128) -> v128 {
        // Cody-Waite range reduction for x <= 0: x = k * ln(2) + r, |r| <= ln(2)/2.
        const INV_LN2: f32 = std::f32::consts::LOG2_E;
        const LN2_HI: f32 = 0.693_145_75;
        const LN2_LO: f32 = 1.428_606_8e-6;
        let underflow = f32x4_lt(x, f32x4_splat(-87.));
        let xc = f32x4_pmax(x, f32x4_splat(-87.));
        let kf = f32x4_floor(f32x4_add(f32x4_mul(xc, f32x4_splat(INV_LN2)), f32x4_splat(0.5)));
        let r = f32x4_sub(f32x4_sub(xc, f32x4_mul(kf, f32x4_splat(LN2_HI))), f32x4_mul(kf, f32x4_splat(LN2_LO)));
        // Degree-6 Taylor polynomial: |err| < 2e-8 on |r| <= 0.35.
        let p = f32x4_add(f32x4_mul(f32x4_splat(1. / 720.), r), f32x4_splat(1. / 120.));
        let p = f32x4_add(f32x4_mul(p, r), f32x4_splat(1. / 24.));
        let p = f32x4_add(f32x4_mul(p, r), f32x4_splat(1. / 6.));
        let p = f32x4_add(f32x4_mul(p, r), f32x4_splat(0.5));
        let p = f32x4_add(f32x4_mul(p, r), f32x4_splat(1.));
        let p = f32x4_add(f32x4_mul(p, r), f32x4_splat(1.));
        let ki = i32x4_trunc_sat_f32x4(kf);
        let pow2k = u32x4_shl(i32x4_add(ki, i32x4_splat(127)), 23);
        v128_bitselect(f32x4_splat(0.), f32x4_mul(p, pow2k), underflow)
    }

    #[inline]
    fn cdf(x: v128) -> v128 {
        let ax = f32x4_abs(x);
        let one = f32x4_splat(1.);
        let t = f32x4_div(one, f32x4_add(one, f32x4_mul(f32x4_splat(0.2316419), ax)));
        let p = f32x4_sub(f32x4_mul(f32x4_splat(1.3302745), t), f32x4_splat(1.821256));
        let p = f32x4_add(f32x4_mul(p, t), f32x4_splat(1.7814779));
        let p = f32x4_sub(f32x4_mul(p, t), f32x4_splat(0.35656378));
        let p = f32x4_mul(f32x4_add(f32x4_mul(p, t), f32x4_splat(0.31938154)), t);
        let e = exp_neg(f32x4_mul(f32x4_mul(f32x4_splat(-0.5), ax), ax));
        let tail = f32x4_mul(f32x4_mul(f32x4_splat(super::super::GAUSS_COEF), e), p);
        v128_bitselect(tail, f32x4_sub(one, tail), f32x4_lt(x, f32x4_splat(0.)))
    }

    #[inline]
    fn integral(x: v128, half: f32) -> v128 {
        let ax = f32x4_abs(x);
        let inside = f32x4_lt(ax, f32x4_splat(half - 5.));
        if u32x4_all_true(inside) {
            return f32x4_splat(1.);
        }
        let hv = f32x4_splat(half);
        let neg_hv = f32x4_splat(-half);
        let diff = f32x4_pmax(f32x4_sub(cdf(f32x4_sub(hv, ax)), cdf(f32x4_sub(neg_hv, ax))), f32x4_splat(0.));
        v128_bitselect(f32x4_splat(1.), diff, inside)
    }

    #[inline]
    pub(super) fn line(dst: &mut [f32; 4], k: &super::Kernel, dx: [f32; 4], dy: f32, a: f32) {
        let (c, s) = (f32x4_splat(k.axis[0]), f32x4_splat(k.axis[1]));
        let (x, y, sigma) = (vector(dx), f32x4_splat(dy), f32x4_splat(k.sigma));
        let along = f32x4_div(f32x4_add(f32x4_mul(x, c), f32x4_mul(y, s)), sigma);
        let across = f32x4_div(f32x4_sub(f32x4_mul(y, c), f32x4_mul(x, s)), sigma);
        let integ = integral(along, a);
        let exponent = f32x4_mul(f32x4_mul(f32x4_splat(-0.5), across), across);
        let row = exp_neg(exponent);
        add(dst, f32x4_mul(f32x4_mul(f32x4_splat(k.weight), integ), row));
    }

    #[cfg(test)]
    pub(super) fn test_kernels(xs: [f32; 4], half: f32) -> ([f32; 4], [f32; 4]) {
        let v = vector(xs);
        (lanes(exp_neg(f32x4_mul(f32x4_mul(f32x4_splat(-0.5), v), v))), lanes(integral(v, half)))
    }
}

impl Kernel {
    pub(super) fn add(&self, density: &mut [f32], [w, h]: [usize; 2], scale: Point, scratch: &mut Vec<f32>) {
        let [c, s] = self.axis;
        let [u, v] = self.half.map(|h| h + 4. * self.sigma);
        let [a, b] = self.half.map(|h| h / self.sigma);
        if b > 0. {
            // The strips are axis-aligned. Match the point path's inclusive
            // left and bottom edges, then sample each axis just once.
            let x = |d: f32| (((self.center[0] as f64 + d as f64) * scale[0] - 0.5).ceil() as usize).min(w);
            let y = |d: f32| ((((self.center[1] as f64 + d as f64) * scale[1] - 0.5).floor() + 1.) as usize).min(h);
            let (start, end, top, bottom) = (x(-u), x(u), y(-v), y(v));
            if start >= end || top >= bottom {
                return;
            }
            scratch.clear();
            scratch.extend((start..end).map(|x| {
                let dx = ((x as f64 + 0.5) / scale[0]) as f32 - self.center[0];
                self.weight * integral(dx / self.sigma, a)
            }));
            for y in top..bottom {
                let dy = ((y as f64 + 0.5) / scale[1]) as f32 - self.center[1];
                let row = integral(dy / self.sigma, b);
                let (pixels, xs) = (&mut density[y * w + start..y * w + end], scratch.as_slice());
                #[cfg(simd)]
                let (pixels, xs) = {
                    let (blocks, tail) = pixels.as_chunks_mut::<4>();
                    let (values, rest) = xs.as_chunks::<4>();
                    for (block, &values) in blocks.iter_mut().zip(values) {
                        wide::area(block, values, row);
                    }
                    (tail, rest)
                };
                for (pixel, x) in pixels.iter_mut().zip(xs) {
                    *pixel = f16(*pixel + f16(x * row));
                }
            }
            return;
        }
        let corners = [[-u, -v], [u, -v], [u, v], [-u, v]].map(|[x, y]| {
            [
                (self.center[0] as f64 + (x * c - y * s) as f64) * scale[0],
                (self.center[1] as f64 + (x * s + y * c) as f64) * scale[1],
            ]
        });
        let Some(quad) = raster::Setup::quad([0, 0, w, h], corners) else { return };
        quad.runs(|y, start, end| {
            let dy = ((y as f64 + 0.5) / scale[1]) as f32 - self.center[1];
            let dx = |x: usize| ((x as f64 + 0.5) / scale[0]) as f32 - self.center[0];
            let pixels = &mut density[y * w + start..y * w + end];
            #[cfg(simd)]
            let pixels = {
                let (blocks, tail) = pixels.as_chunks_mut::<4>();
                for (i, block) in blocks.iter_mut().enumerate() {
                    wide::line(block, self, std::array::from_fn(|j| dx(start + i * 4 + j)), dy, a);
                }
                tail
            };
            let offset = end - pixels.len();
            for (i, pixel) in pixels.iter_mut().enumerate() {
                let dx = dx(offset + i);
                let along = (dx * c + dy * s) / self.sigma;
                let across = (dy * c - dx * s) / self.sigma;
                let v = self.weight * integral(along, a) * (-0.5 * across * across).exp();
                *pixel = f16(*pixel + f16(v));
            }
        });
    }
}

/// Clip before projection so buffered geometry contributes only in the owning
/// tile. In line mode split polygon outlines as lines, without adding a closing
/// edge across each cut. A segment on a shared edge belongs to the next tile.
fn paths(ctx: &Ctx, tf: &TileFeatures, index: usize, area: bool) -> Vec<Vec<Point>> {
    let feature = &tf.layer.features[index];
    let ty = if area { GeomType::Polygon } else { GeomType::LineString };
    let scale = EXTENT / tf.layer.extent as f64;
    let mut paths: Vec<Vec<_>> = feature
        .geometry
        .iter()
        .map(|line| {
            let mut path: Vec<_> = line.iter().map(|p| scale_point(p, scale)).collect();
            if feature.ty == GeomType::Polygon && path.first() != path.last() {
                path.push(path[0]);
            }
            path
        })
        .collect();
    for axis in 0..2 {
        let end = if area { EXTENT } else { EXTENT.next_down() };
        crate::reproject::clip_if_needed(&mut paths, ty, 0., end, axis);
    }
    let to_world = ctx.tile_to_world(&tf.tile);
    let t = ctx.transform;
    if let Some(warp) = t.warp() {
        for p in paths.iter_mut().flatten() {
            *p = to_world(*p).map(|x| x / t.world_size);
        }
        let z = tf.tile.canonical.z;
        let tile = EXTENT * (1u64 << z) as f64;
        let split = if warp.is_globe() {
            let granularity = if area { Granularity::Fill } else { Granularity::Line };
            Split::Grid { cell: ctx.globe_cell(granularity, z) / tile, unit: 1. / tile }
        } else {
            Split::Even(PROJECTED_SEGMENT / tile)
        };
        return warp.project_screen(ty, paths, split);
    }
    for p in paths.iter_mut().flatten() {
        *p = t.world_to_screen(to_world(*p));
    }
    paths
}

/// Maximum translation of retained GPU instances from their original view.
pub(super) const PAN: f64 = 32.;

/// When building the fixed part of the GPU buffer, defer features whose
/// clipping could change during a pan. Return true only for those features.
pub(super) fn visit<const DEFER_EDGES: bool>(
    ctx: &Ctx,
    tf: &TileFeatures,
    index: usize,
    mode: Mode,
    radius: f32,
    weight: f32,
    mut emit: impl FnMut(Kernel),
) -> bool {
    let sigma = radius * ctx.transform.pixel_ratio as f32 / 3.;
    if !(sigma > 0. && sigma.is_finite() && weight > 0. && weight.is_finite()) {
        return false;
    }
    let area = mode == Mode::Polygon && tf.layer.features[index].ty == GeomType::Polygon;
    let mut paths = paths(ctx, tf, index, area);
    let pad = 4. * sigma as f64;
    let size = ctx.transform.pixel_size();
    if DEFER_EDGES {
        let mut edge = false;
        for (axis, dim) in size.into_iter().enumerate() {
            let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
            for p in paths.iter().flatten() {
                low = low.min(p[axis]);
                high = high.max(p[axis]);
            }
            if high < -pad - PAN || low > dim as f64 + pad + PAN {
                return false;
            }
            edge |= low <= -pad + PAN || high >= dim as f64 + pad - PAN;
        }
        if edge {
            return true;
        }
    }
    for (axis, dim) in size.into_iter().enumerate() {
        let ty = if area { GeomType::Polygon } else { GeomType::LineString };
        crate::reproject::clip_if_needed(&mut paths, ty, -pad, dim as f64 + pad, axis);
    }
    if area {
        strips(&paths, sigma, weight, emit);
    } else {
        for &[[x, y], to] in paths.iter().flat_map(|p| p.array_windows()) {
            let [dx, dy] = [to[0] - x, to[1] - y];
            let length = dx.hypot(dy);
            if length > 0. {
                emit(Kernel {
                    center: [(x + 0.5 * dx) as f32, (y + 0.5 * dy) as f32],
                    axis: [(dx / length) as f32, (dy / length) as f32],
                    half: [(0.5 * length) as f32, 0.],
                    sigma,
                    weight,
                });
            }
        }
    }
    false
}

/// Sweep all rings together. Each pair of intersections encloses a span,
/// including where holes or disjoint parts touch the tile boundary. Split at
/// vertices so even a polygon thinner than a scan step has its own strip.
fn strips(paths: &[Vec<Point>], sigma: f32, weight: f32, mut emit: impl FnMut(Kernel)) {
    let mut edges: Vec<_> = paths
        .iter()
        .flat_map(|ring| ring.array_windows())
        .filter_map(|&[a, b]| {
            if a[1] == b[1] || !a.into_iter().chain(b).all(f64::is_finite) {
                None
            } else if a[1] < b[1] {
                Some((a, b))
            } else {
                Some((b, a))
            }
        })
        .collect();
    edges.sort_unstable_by(|(a, _), (b, _)| a[1].total_cmp(&b[1]));
    let mut pending = edges.into_iter().peekable();
    let mut active = Vec::new();
    let mut xs = Vec::new();
    let step = (0.5 * sigma as f64).max(1.);
    let Some(&([_, mut top], _)) = pending.peek() else { return };
    loop {
        while pending.peek().is_some_and(|(a, _)| a[1] <= top) {
            active.push(pending.next().unwrap());
        }
        active.retain(|(_, b)| b[1] > top);
        if active.is_empty() {
            let Some((a, _)) = pending.peek() else { break };
            top = a[1];
            continue;
        }
        let end = pending.peek().map_or(f64::INFINITY, |(a, _)| a[1]);
        let end = active.iter().fold(end, |y, (_, b)| y.min(b[1]));
        // Vertical edges are exact for the entire height of the span.
        let bottom = if active.iter().all(|(a, b)| a[0] == b[0]) { end } else { end.min(top + step) };
        let y = (top + bottom) * 0.5;
        xs.clear();
        xs.extend(active.iter().map(|(a, b)| a[0] + (b[0] - a[0]) * ((y - a[1]) / (b[1] - a[1]))));
        xs.sort_unstable_by(f64::total_cmp);
        for &[left, right] in xs.as_chunks::<2>().0 {
            if right > left {
                emit(Kernel {
                    center: [((left + right) * 0.5) as f32, y as f32],
                    axis: [1., 0.],
                    half: [((right - left) * 0.5) as f32, ((bottom - top) * 0.5) as f32],
                    sigma,
                    weight,
                });
            }
        }
        top = bottom;
    }
}

#[cfg(test)]
mod tests {
    use super::{Kernel, f16, integral, raster};
    use crate::{Renderer, View};
    use serde_json::{Value, json};

    #[test]
    fn heatmap_runs_match_scalar_triangles_at_edges_and_ties() {
        let (w, h) = (39, 31);
        let mut scratch = Vec::new();
        for scale in [[0.25, 0.25], [39. / 157., 31. / 127.]] {
            for (axis, half) in [
                ([1., 0.], [40., 2.]),
                ([1., 0.], [9., 0.125]),
                ([1., 0.], [54., 0.]),
                ([0., -1.], [21., 0.]),
                ([-0.8, 0.6], [48., 0.]),
            ] {
                for center in [[2., 2.], [78., 60.], [150., 110.], [65.75, 31.125]] {
                    let mut actual = vec![0.; w * h];
                    let mut expected = actual.clone();
                    for weight in [0.00003, 0.25, 1., 75000.] {
                        let k = Kernel { center, axis, half, sigma: 4., weight };
                        k.add(&mut actual, [w, h], scale, &mut scratch);
                        let [c, s] = axis;
                        let [u, v] = half.map(|h| h + 4. * k.sigma);
                        let corners = [[-u, -v], [u, -v], [-u, v], [u, v]].map(|[x, y]| {
                            [
                                (center[0] as f64 + (x * c - y * s) as f64) * scale[0],
                                (center[1] as f64 + (x * s + y * c) as f64) * scale[1],
                            ]
                        });
                        let [a, b] = half.map(|h| h / k.sigma);
                        for tri in [[0, 3, 1], [0, 2, 3]] {
                            raster::for_each_pixel(w, h, tri.map(|i| corners[i]), |x, y, _| {
                                let dx = ((x as f64 + 0.5) / scale[0]) as f32 - center[0];
                                let dy = ((y as f64 + 0.5) / scale[1]) as f32 - center[1];
                                let along = (dx * c + dy * s) / k.sigma;
                                let across = (dy * c - dx * s) / k.sigma;
                                let row = if b == 0. { (-0.5 * across * across).exp() } else { integral(across, b) };
                                let pixel = &mut expected[y * w + x];
                                *pixel = f16(*pixel + f16(weight * integral(along, a) * row));
                            });
                        }
                        assert!(actual == expected, "{axis:?} {half:?} {center:?} {weight} {scale:?}");
                    }
                }
            }
        }
    }

    fn renderer(geometry: Value) -> Renderer {
        let style = json!({"version":8,"sources":{"s":{"type":"geojson","tolerance":0,"data":{
            "type":"Feature","properties":{"weight":0.5,"radius":24},"geometry":geometry
        }}},"layers":[{"id":"h","type":"heatmap","source":"s","paint":{
            "heatmap-radius":["get","radius"],"heatmap-weight":["get","weight"],
            "heatmap-color":["interpolate",["linear"],["heatmap-density"],0,"black",1,"white"]
        }}]});
        let view =
            View { zoom: 2., center: [0., 0.], width: 256, height: 256, tiled: false, ..View::tile(0, 0, 0, 512) };
        Renderer::new(&style.to_string(), view).unwrap()
    }

    fn draw(r: &mut Renderer, mode: &str) -> Vec<u8> {
        r.set_layout_property("h", "heatmap-geometry-mode", mode).unwrap();
        r.render().unwrap()
    }

    fn red(img: &[u8], x: usize, y: usize) -> u8 {
        img[4 * (y * 256 + x)]
    }

    #[test]
    fn heatmap_line_crosses_tiles_once_and_is_independent_of_vertex_count() {
        // y=0 lies on a shared tile edge. The vertical tile boundary bisects the line.
        let line = |coords: Value| renderer(json!({"type":"LineString","coordinates":coords}));
        let mut r = line(json!([[-15, 0], [15, 0]]));
        let points = r.render().unwrap();
        assert_eq!(red(&points, 128, 128), 0);
        let img = draw(&mut r, "line");
        for x in [80, 126, 128, 130, 176] {
            assert!((120..=129).contains(&red(&img, x, 128)), "at {x}: {}", red(&img, x, 128));
        }
        assert_eq!(red(&img, 128, 168), 0);
        let mut segmented = line(json!([[-15, 0], [-8, 0], [0, 0], [3, 0], [15, 0]]));
        let split = draw(&mut segmented, "polygon");
        assert!(split.iter().zip(&img).all(|(a, b)| a.abs_diff(*b) <= 1));
        assert!(draw(&mut r, "point") == points);
    }

    #[test]
    fn heatmap_polygon_preserves_holes_and_does_not_add_tile_edges() {
        let mut r = renderer(json!({"type":"Polygon","coordinates":[
            [[-18,-18],[18,-18],[18,18],[-18,18],[-18,-18]],
            [[-6,-6],[-6,6],[6,6],[6,-6],[-6,-6]]
        ]}));
        let outline = draw(&mut r, "line");
        assert!(red(&outline, 128, 24) > 100);
        assert!(red(&outline, 128, 94) > 100);
        assert_eq!(red(&outline, 128, 60), 0);
        let area = draw(&mut r, "polygon");
        assert_eq!(red(&area, 128, 128), 0);
        for (x, y) in [(128, 60), (60, 128), (60, 60), (196, 128)] {
            assert!((126..=129).contains(&red(&area, x, y)), "at {x},{y}: {}", red(&area, x, y));
        }
        r.set_paint_property("h", "heatmap-intensity", 0.).unwrap();
        assert_eq!(red(&r.render().unwrap(), 128, 60), 0);
    }

    #[test]
    fn heatmap_projected_line_keeps_its_radius_after_rotation() {
        let mut r = renderer(json!({"type":"LineString","coordinates":[[-15,0],[15,0]]}));
        r.set_projected_view(&crate::reproject::ProjectedView {
            projjson: crate::projection::test_crs::geographic(),
            bbox: [-20., -20., 20., 20.],
            bearing: 90.,
            width: 256,
            height: 256,
            pixel_ratio: 1.,
            margin: 0,
            tiled: false,
        })
        .unwrap();
        let line = draw(&mut r, "line");
        assert!((120..=129).contains(&red(&line, 128, 80)));
        assert!((65..=85).contains(&red(&line, 136, 80)));
        assert_eq!(red(&line, 168, 80), 0);
    }

    #[test]
    fn heatmap_paths_cover_the_globe_at_any_center() {
        let line = json!({"type":"LineString","coordinates":[[-179.9,20],[-90,20],[0,20],[90,20],[179.9,20]]});
        let area = json!({"type":"Polygon","coordinates":[
            [[-179.9,-30],[179.9,-30],[179.9,30],[-179.9,30],[-179.9,-30]]
        ]});
        for (mode, geometry) in [("line", line), ("polygon", area)] {
            let style = json!({"version":8,"projection":{"type":"globe"},
            "sources":{"s":{"type":"geojson","tolerance":0,"data":{
                "type":"Feature","properties":{},"geometry":geometry
            }}},
            "layers":[{"id":"h","type":"heatmap","source":"s","layout":{"heatmap-geometry-mode":mode},"paint":{
                "heatmap-radius":20,"heatmap-weight":0.5,
                "heatmap-color":["interpolate",["linear"],["heatmap-density"],0,"black",1,"white"]
            }}]});
            for lon in [-170., -120., -10., 0., 10., 60., 170.] {
                let view = View {
                    zoom: 1.,
                    center: [lon, 0.],
                    width: 256,
                    height: 256,
                    tiled: false,
                    ..View::tile(0, 0, 0, 512)
                };
                let img = Renderer::new(&style.to_string(), view).unwrap().render().unwrap();
                for x in (32..=224).step_by(16) {
                    let peak = (0..256).map(|y| red(&img, x, y)).max().unwrap();
                    // Overlapping copies would add up to twice the density.
                    assert!((90..=140).contains(&peak), "{mode} at {lon}, column {x}: {peak}");
                }
            }
        }
    }

    #[test]
    fn heatmap_points_keep_their_kernel_in_all_modes() {
        let mut r = renderer(json!({"type":"Point","coordinates":[0,0]}));
        let original = r.render().unwrap();
        assert!((45..=52).contains(&red(&original, 128, 128)));
        assert!(draw(&mut r, "line") == original);
        assert!(draw(&mut r, "polygon") == original);
    }

    #[cfg(feature = "gpu-prototype")]
    #[test]
    fn heatmap_gpu_switches_between_points_and_spans_without_double_counting() {
        let mut r = renderer(json!({"type":"Polygon","coordinates":[
            [[-18,-18],[18,-18],[18,18],[-18,18],[-18,-18]]
        ]}));
        for (mode, spans) in [("line", 8), ("polygon", 4), ("point", 0), ("line", 8)] {
            r.set_layout_property("h", "heatmap-geometry-mode", mode).unwrap();
            let frame = r.gpu_frame().unwrap().to_bytes();
            let n = u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize;
            let header: Value = serde_json::from_slice(&frame[4..4 + n]).unwrap();
            assert_eq!(header["skipped"], json!([]));
            let draws = header["draws"].as_array().unwrap();
            assert_eq!(draws.iter().any(|d| d["kind"] == "kernel"), mode == "point");
            assert_eq!(draws.last().unwrap()["spans"], spans);
        }
    }

    #[cfg(simd)]
    #[test]
    fn wide_line_exp_and_integral_match_scalar() {
        for half in [0.25f32, 1.5, 4.0, 12.0] {
            for xs in [[-15.0, -3.2, -0.7, 0.0], [0.1, 1.3, 4.8, 13.5], [half - 5.1, half - 4.9, half, half + 2.5]] {
                let (exp4, int4) = super::wide::test_kernels(xs, half);
                for i in 0..4 {
                    let expected_exp = (-0.5 * xs[i] * xs[i]).exp();
                    let expected_int = super::integral(xs[i], half);
                    assert!(
                        (exp4[i] - expected_exp).abs() <= 1e-6,
                        "exp mismatch at x={}: {} vs {}",
                        xs[i],
                        exp4[i],
                        expected_exp
                    );
                    assert!(
                        (int4[i] - expected_int).abs() <= 1e-6,
                        "integral mismatch at x={}, half={}: {} vs {}",
                        xs[i],
                        half,
                        int4[i],
                        expected_int
                    );
                }
            }
        }
    }
}
