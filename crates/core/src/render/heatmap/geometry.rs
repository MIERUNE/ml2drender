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

impl Kernel {
    pub(super) fn add(&self, density: &mut [f32], [w, h]: [usize; 2], scale: Point) {
        let [c, s] = self.axis;
        let [u, v] = self.half.map(|h| h + 4. * self.sigma);
        let corners = [[-u, -v], [u, -v], [-u, v], [u, v]].map(|[x, y]| {
            [
                (self.center[0] as f64 + (x * c - y * s) as f64) * scale[0],
                (self.center[1] as f64 + (x * s + y * c) as f64) * scale[1],
            ]
        });
        let [a, b] = self.half.map(|h| h / self.sigma);
        for tri in [[0, 3, 1], [0, 2, 3]] {
            raster::for_each_pixel(w, h, tri.map(|i| corners[i]), |x, y, _| {
                let dx = ((x as f64 + 0.5) / scale[0]) as f32 - self.center[0];
                let dy = ((y as f64 + 0.5) / scale[1]) as f32 - self.center[1];
                let along = (dx * c + dy * s) / self.sigma;
                let across = (dy * c - dx * s) / self.sigma;
                let row = if b == 0. { (-0.5 * across * across).exp() } else { integral(across, b) };
                let value = self.weight * integral(along, a) * row;
                let pixel = &mut density[y * w + x];
                *pixel = f16(*pixel + f16(value));
            });
        }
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
            Split::Grid { cell: granularity.cell(z) / tile, unit: 1. / tile }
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

pub(super) fn visit(
    ctx: &Ctx,
    tf: &TileFeatures,
    index: usize,
    mode: Mode,
    radius: f32,
    weight: f32,
    mut emit: impl FnMut(Kernel),
) {
    let sigma = radius * ctx.transform.pixel_ratio as f32 / 3.;
    if !(sigma > 0. && sigma.is_finite() && weight > 0. && weight.is_finite()) {
        return;
    }
    let area = mode == Mode::Polygon && tf.layer.features[index].ty == GeomType::Polygon;
    let mut paths = paths(ctx, tf, index, area);
    let pad = 4. * sigma as f64;
    let size = ctx.transform.pixel_size();
    for (axis, dim) in size.into_iter().enumerate() {
        let ty = if area { GeomType::Polygon } else { GeomType::LineString };
        crate::reproject::clip_if_needed(&mut paths, ty, -pad, dim as f64 + pad, axis);
    }
    if area {
        strips(&paths, sigma, weight, emit);
    } else {
        for pair in paths.iter().flat_map(|p| p.windows(2)) {
            let [x, y] = pair[0];
            let [dx, dy] = [pair[1][0] - x, pair[1][1] - y];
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
}

/// Sweep all rings together. Each pair of intersections encloses a span,
/// including where holes or disjoint parts touch the tile boundary. Split at
/// vertices so even a polygon thinner than a scan step has its own strip.
fn strips(paths: &[Vec<Point>], sigma: f32, weight: f32, mut emit: impl FnMut(Kernel)) {
    let mut edges: Vec<_> = paths
        .iter()
        .flat_map(|ring| ring.windows(2))
        .filter_map(|pair| {
            let (a, b) = (pair[0], pair[1]);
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
    use crate::{Renderer, View};
    use serde_json::{Value, json};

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
            let frame = r.gpu_frame().unwrap();
            let n = u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize;
            let header: Value = serde_json::from_slice(&frame[4..4 + n]).unwrap();
            assert_eq!(header["skipped"], json!([]));
            let draws = header["draws"].as_array().unwrap();
            assert_eq!(draws.iter().any(|d| d["kind"] == "kernel"), mode == "point");
            assert_eq!(draws.last().unwrap()["spans"], spans);
        }
    }
}
