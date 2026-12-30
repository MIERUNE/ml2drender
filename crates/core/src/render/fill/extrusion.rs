//! Flat roofs and walls for the WebGPU prototype. Clip before lifting a
//! footprint, so a roof crossing a tile boundary does not get cut in screen space.
use super::*;
use crate::{Error, FeatureIndex, expression::style::Paint};

const CIRCUMFERENCE: f64 = 2. * std::f64::consts::PI * 6_371_008.8;
type Vertex = [f64; 3];

// Clip one triangle in tile x/y and metres above ground, including the near
// plane. Only the original ring edges become walls, never the cut edges.
fn clip(points: &[Vertex; 3], limit: f64, mut emit: impl FnMut([Vertex; 3])) {
    let mut a = [[0.; 3]; 8];
    let mut b = a;
    a[..3].copy_from_slice(points);
    let mut n = 3;
    for (axis, edge, sign) in [(0, 0., 1.), (0, EXTENT, -1.), (1, 0., 1.), (1, EXTENT, -1.), (2, limit, -1.)] {
        if n < 3 {
            return;
        }
        let mut prev = a[n - 1];
        let mut out = 0;
        for &p in &a[..n] {
            let inside = (p[axis] - edge) * sign >= 0.;
            if inside != ((prev[axis] - edge) * sign >= 0.) {
                let t = (edge - prev[axis]) / (p[axis] - prev[axis]);
                b[out] = std::array::from_fn(|i| prev[i] + (p[i] - prev[i]) * t);
                b[out][axis] = edge;
                out += 1;
            }
            if inside {
                b[out] = p;
                out += 1;
            }
            prev = p;
        }
        n = out;
        std::mem::swap(&mut a, &mut b);
    }
    for i in 2..n {
        emit([a[0], a[i - 1], a[i]]);
    }
}

pub(crate) fn gpu_extrusions(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    bounds: [usize; 4],
    tiled: bool,
    mut index: Option<&mut FeatureIndex>,
) -> Result<Vec<[u32; 4]>, Error> {
    let t = ctx.transform;
    let unsupported = |what: &str| Error::Unsupported(format!("GPU prototype: {what} in {}", layer.id()));
    if t.identity || t.bearing_deg != 0. {
        return Err(unsupported("extrusions outside north-up Mercator"));
    }
    if [
        Paint::FillExtrusionPattern,
        Paint::FillExtrusionRoofHeight,
        Paint::FillExtrusionAmbientOcclusionWallIntensity,
        Paint::FillExtrusionAmbientOcclusionGroundIntensity,
    ]
    .iter()
    .any(|&k| layer.paint_properties().is_set(k))
        || ["fill-extrusion-rounded-corner-distance", "fill-extrusion-roof-shape"]
            .iter()
            .any(|&k| layer.layout_properties().is_set(k))
    {
        return Err(unsupported("extrusion pattern, roof shape, rounding or ambient occlusion"));
    }
    let opacity = num(&ctx.paint(layer, Paint::FillExtrusionOpacity, None, &dummy_tile())).clamp(0., 1.);
    let mut rows = Vec::new();
    if opacity == 0. {
        return Ok(rows);
    }
    let gradient = ctx.paint(layer, Paint::FillExtrusionVerticalGradient, None, &dummy_tile()).is_truthy();
    let roof_color = layer.paint_properties().is_set(Paint::FillExtrusionRoofColor);
    let center = [bounds[2] as f64 * 0.5, bounds[3] as f64 * 0.5];
    // Fixed vertical field of view, camera looking straight down. Use a single
    // metre scale at the view center so neighboring tiles agree on the roof.
    let lat_scale = ((0.5 - t.center[1] / t.world_size) * std::f64::consts::TAU).cosh();
    let camera = 1.5 * t.height * CIRCUMFERENCE / (t.world_size * lat_scale);
    let limit = if tiled { f64::INFINITY } else { camera * 0.99 };
    let mut shaper = super::gpu::Shaper::default();
    if let Some(idx) = &mut index {
        idx.begin_layer(layer, bounds);
    }
    for tf in tiles {
        let bucket = fill_bucket_for_tile(layer, ctx, tf, None);
        let translate = ctx.translate(layer, "fill-extrusion", &tf.tile);
        let to_world = ctx.tile_to_world(&tf.tile);
        let project = |[x, y, z]: Vertex| {
            let w = to_world([x, y]);
            let p = t.world_to_screen([w[0] + translate[0], w[1] + translate[1]]);
            // Window depth is affine in reciprocal eye distance.
            let (scale, depth) = if tiled {
                (1., 1. - z / 100_000.)
            } else {
                let s = camera / (camera - z);
                (s, (100. - s) / 99.)
            };
            [
                ((p[0] - center[0]) * scale + center[0]) as f32,
                ((p[1] - center[1]) * scale + center[1]) as f32,
                depth.clamp(0., 1.) as f32,
            ]
        };
        for (f, polys) in &bucket.groups {
            let feature = &bucket.features[*f];
            if feature.ty != GeomType::Polygon {
                continue;
            }
            let paint = |key| ctx.paint(layer, key, Some(feature), &tf.tile);
            let height = num(&paint(Paint::FillExtrusionHeight)).max(0.);
            let base = num(&paint(Paint::FillExtrusionBase)).clamp(0., height);
            if !height.is_finite() || base > limit {
                continue;
            }
            let wall = paint(Paint::FillExtrusionColor);
            let roof = if roof_color { paint(Paint::FillExtrusionRoofColor) } else { wall.clone() };
            let start = rows.len();
            let mut face = |tri: [Vertex; 3], color: &ex::Value, light: f64, shade: bool| {
                let [r, g, b, a] = super::super::color(color, 1.);
                let alpha = opacity as f32;
                let factor = if a > 0. { alpha / a } else { 0. };
                let mut emit = |tri: [Vertex; 3]| {
                    let screen = tri.map(project);
                    if (0..2)
                        .any(|k| screen.iter().all(|v| v[k] < 0.) || screen.iter().all(|v| v[k] > bounds[k + 2] as f32))
                    {
                        return;
                    }
                    for (point, [x, y, z]) in tri.into_iter().zip(screen) {
                        let grad =
                            if shade && gradient { 0.72 + 0.28 * (point[2] - base) / (height - base) } else { 1. };
                        let s = (light * grad) as f32 * factor;
                        let rgba = [r * s, g * s, b * s, alpha].map(|v| (v.clamp(0., 1.) * 255.).round() as u8);
                        rows.push([x.to_bits(), y.to_bits(), z.to_bits(), u32::from_le_bytes(rgba)]);
                    }
                };
                if tri.iter().all(|&[x, y, z]| (0.0..=EXTENT).contains(&x) && (0.0..=EXTENT).contains(&y) && z <= limit)
                {
                    emit(tri);
                } else {
                    clip(&tri, limit, emit);
                }
            };
            for polygon in &bucket.polygons[polys.clone()] {
                let points = &bucket.points[polygon.points.clone()];
                let lens = &bucket.ring_lens[polygon.ring_lens.clone()];
                let mut storage = bucket.triangles.borrow_mut();
                let tris = polygon.ensure_triangles(
                    points,
                    lens,
                    &mut storage,
                    &mut shaper.earcut,
                    &mut shaper.holes,
                    &mut shaper.scratch,
                );
                for tri in tris.as_chunks::<3>().0 {
                    face(
                        [0, 1, 2].map(|i| {
                            let [x, y] = points[tri[i]];
                            [x, y, height]
                        }),
                        &roof,
                        1.,
                        false,
                    );
                }
                if tiled || base == height {
                    continue;
                }
                let mut offset = 0;
                for &len in lens {
                    let ring = &points[offset..offset + len];
                    offset += len;
                    for (&[x, y], &[u, v]) in ring.iter().zip(ring.iter().cycle().skip(1)) {
                        let dx = u - x;
                        let dy = v - y;
                        let len = dx.hypot(dy);
                        if len == 0. {
                            continue;
                        }
                        let light = 0.75 + 0.2 * (dx + dy * 0.5) / len;
                        let [a, b, c, d] = [[x, y, base], [u, v, base], [u, v, height], [x, y, height]];
                        face([a, b, c], &wall, light, true);
                        face([a, c, d], &wall, light, true);
                    }
                }
            }
            if let Some(idx) = &mut index {
                idx.extrusion(&rows[start..]);
                idx.finish_feature(tf, feature);
            }
        }
    }
    Ok(rows)
}
