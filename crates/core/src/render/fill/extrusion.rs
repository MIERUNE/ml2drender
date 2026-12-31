//! Shaped roofs and walls for the WebGPU prototype. Clip before lifting a
//! footprint, so a roof crossing a tile boundary does not get cut in screen space.
mod lighting;
mod roof;
use super::*;
use crate::{Error, FeatureIndex, expression::style::Paint};
use ex::style::Layout;
use lighting::Effects;
pub(crate) use lighting::ExtrusionLight;

use crate::gpu::{
    Surface, WALL_TAG,
    camera::{Camera, Tilt},
    extrusion_triangles,
};
use crate::render::changes::Revision;
type Vertex = [f64; 3];

// Clip one triangle in tile x/y and metres above ground, before projection. Only the original ring edges become walls, never the cut edges.
fn clip(points: &[Vertex; 3], mut emit: impl FnMut([Vertex; 3])) {
    let mut a = [[0.; 3]; 8];
    let mut b = a;
    a[..3].copy_from_slice(points);
    let mut n = 3;
    for (axis, edge, sign) in [(0, 0., 1.), (0, EXTENT, -1.), (1, 0., 1.), (1, EXTENT, -1.)] {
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

fn roof_normal([a, b, c]: [Vertex; 3], meter: f64) -> Vertex {
    if a[2] == b[2] && a[2] == c[2] {
        return [0., 0., 1.];
    }
    let edge = |p: Vertex| [p[0] - a[0], p[1] - a[1], (p[2] - a[2]) * meter];
    let ([x, y, z], [u, v, w]) = (edge(b), edge(c));
    let n = [y * w - z * v, z * u - x * w, x * v - y * u];
    let len = n[0].hypot(n[1]).hypot(n[2]);
    if len == 0. {
        return [0., 0., 1.];
    }
    n.map(|k| k * n[2].signum() / len)
}

// Keep the last visible mesh per layer. Re-evaluating the small set of
// style values avoids guessing which expressions depend on state or zoom.
#[derive(PartialEq)]
struct Style {
    group: usize,
    height: f64,
    base: f64,
    opacity: f64,
    wall: [f32; 3],
    roof: [f32; 3],
    // The common flat roof needs no string allocation.
    shape: Option<String>,
    direction: Option<f64>,
    rise: Option<f64>,
}

#[derive(PartialEq)]
struct TileInput {
    tile: RenderTile,
    revision: Revision,
    rounded: Option<Revision>,
    translate: [f64; 2],
    styles: Vec<Style>,
}

#[derive(PartialEq)]
enum WallAo {
    Baked(f64),
    Uniform,
}

#[derive(PartialEq)]
struct Inputs {
    // World CSS pixels. North-up device offsets are relative to this point.
    origin: [f64; 2],
    meter_heights: bool,
    world_size: f64,
    pixel_ratio: f64,
    light: ExtrusionLight,
    gradient: bool,
    wall_ao: WallAo,
    wall_radius: f64,
    contacts: bool,
    tiles: Vec<TileInput>,
}

struct Pick {
    tile: usize,
    feature: usize,
    range: std::ops::Range<usize>,
    extent: [[f32; 3]; 2],
}

// A new foundation can add or remove a wall band. Keep offsets in
// polygon order so the next roof is still found after such a change.
struct PolygonRows {
    roof: std::ops::Range<usize>,
    shadows: std::ops::Range<usize>,
    clipped_wall: bool,
}

pub(crate) struct ExtrusionMesh {
    inputs: Inputs,
    picks: Vec<Pick>,
    polygons: Vec<PolygonRows>,
    pub(crate) rows: Surface,
    pub(crate) effects: Surface,
    // Full occlusion endpoint for each vertex. The hit index only needs rows.
    pub(crate) occluded: Option<Rc<Vec<[u32; 1]>>>,
    pub(crate) contacts: usize,
}

impl ExtrusionMesh {
    pub(crate) fn tilt(&self, camera: &Camera) -> Tilt {
        camera.tilt(self.inputs.origin, self.inputs.meter_heights)
    }
}

// Use the middle of the contributing tiles, independent of pan history.
// Fall back to a camera-relative mesh for oversized or distant tiles so
// subtracting two large f32 offsets cannot lose subpixel precision.
fn tile_anchor(ctx: &Ctx, tiles: &[TileInput]) -> Option<[f64; 2]> {
    let mut lo = [f64::INFINITY; 2];
    let mut hi = [f64::NEG_INFINITY; 2];
    for input in tiles {
        let start = ctx.tile_origin(&input.tile);
        let size = ctx.tile_px(&input.tile);
        for i in 0..2 {
            lo[i] = lo[i].min(start[i]);
            hi[i] = hi[i].max(start[i] + size);
        }
    }
    let t = ctx.transform;
    let origin = [0, 1].map(|i| (lo[i] + hi[i]) * 0.5);
    (0..2).all(|i| (hi[i] - lo[i]).max((origin[i] - t.center[i]).abs()) * t.pixel_ratio <= 16384.).then_some(origin)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn gpu_extrusions(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    bounds: [usize; 4],
    camera: &Camera,
    light: &ExtrusionLight,
    previous: Option<&Rc<ExtrusionMesh>>,
    terrain_changed: bool,
    index: Option<&mut FeatureIndex>,
) -> Result<(Rc<ExtrusionMesh>, [f64; 2], f64), Error> {
    let t = ctx.transform;
    let unsupported = |what: &str| Error::Unsupported(format!("GPU prototype: {what} in {}", layer.id()));
    if t.identity {
        return Err(unsupported("extrusions outside Mercator"));
    }
    if layer.paint_properties().is_set(Paint::FillExtrusionPattern) {
        return Err(unsupported("extrusion pattern"));
    }

    let fixed = |k| ctx.paint(layer, k, None, &dummy_tile());
    let gradient = fixed(Paint::FillExtrusionVerticalGradient).is_truthy();
    let wall_ao = num(&fixed(Paint::FillExtrusionAmbientOcclusionWallIntensity)).clamp(0., 1.);
    let wall_radius = num(&fixed(Paint::FillExtrusionAmbientOcclusionWallRadius)).max(0.);
    let ground_ao = num(&fixed(Paint::FillExtrusionAmbientOcclusionGroundIntensity)).clamp(0., 1.);
    let ground_radius = num(&fixed(Paint::FillExtrusionAmbientOcclusionGroundRadius)).max(0.) * camera.meter();
    let roof_color = layer.paint_properties().is_set(Paint::FillExtrusionRoofColor);
    let has_rise = layer.paint_properties().is_set(Paint::FillExtrusionRoofHeight);
    let has_dir = layer.layout_properties().is_set(Layout::FillExtrusionRoofDirection);
    let rounding = layer
        .layout_properties()
        .is_set(Layout::FillExtrusionRoundedCornerDistance)
        .then(|| layer.layout(Layout::FillExtrusionRoundedCornerDistance));
    // Camera paint is common to this frame. A transition can still start
    // from a data-driven value even if its destination is constant.
    let shared = |key| {
        (layer.paint(key).is_feature_constant() && !ctx.transitions_from_features(layer.index, key)).then(|| fixed(key))
    };
    let number = |key| {
        let value = shared(key).map(|v| num(&v));
        move |feature: &BucketFeature, tile: &RenderTile| {
            value.unwrap_or_else(|| num(&ctx.paint(layer, key, Some(feature), tile)))
        }
    };
    let color = |key| {
        let value = shared(key).map(|v| super::super::color(&v, 1.));
        move |feature: &BucketFeature, tile: &RenderTile| {
            value.unwrap_or_else(|| super::super::color(&ctx.paint(layer, key, Some(feature), tile), 1.))
        }
    };
    let height = number(Paint::FillExtrusionHeight);
    let base = number(Paint::FillExtrusionBase);
    let opacity = number(Paint::FillExtrusionOpacity);
    let rise = has_rise.then(|| number(Paint::FillExtrusionRoofHeight));
    let wall = color(Paint::FillExtrusionColor);
    let roof = roof_color.then(|| color(Paint::FillExtrusionRoofColor));
    let mut buckets = Vec::with_capacity(tiles.len());
    let mut inputs = Inputs {
        origin: t.center,
        meter_heights: false,
        world_size: t.world_size,
        pixel_ratio: t.pixel_ratio,
        light: light.geometry_light(),
        gradient,
        // Zero removes the horizontal wall split. Keep that topology change
        // and the clipped, tile-only output on the ordinary path.
        wall_ao: if wall_radius == 0. {
            WallAo::Baked(0.)
        } else if !camera.tiled && wall_ao > 0. && light.linear_wall_light() {
            WallAo::Uniform
        } else {
            WallAo::Baked(wall_ao)
        },
        wall_radius,
        contacts: ground_ao > 0. && ground_radius > 0.,
        tiles: Vec::with_capacity(tiles.len()),
    };
    // Sloped roofs, shadows, terrain and rounding can bake the camera's
    // meters-to-pixels scale into geometry or lighting. Keep their old path.
    let mut anchored = camera.flat_view() && light.shadow == 0. && !inputs.contacts && rounding.is_none();
    for (i, tf) in tiles.iter().enumerate() {
        // A layer can mix pitched and flat roofs. Both buckets have identical
        // feature ordering, but each has its own polygon and triangle ranges.
        let bucket = fill_bucket_for_tile(layer, ctx, tf, None);
        // Layout uses the tile's overscaled zoom.
        let layout_value =
            |key| layer.layout(key).is_feature_constant().then(|| ctx.layout(layer, key, None, &tf.tile));
        let shape = layout_value(Layout::FillExtrusionRoofShape);
        let direction = has_dir.then(|| layout_value(Layout::FillExtrusionRoofDirection).map(|v| num(&v)));
        let mut styles = Vec::with_capacity(bucket.groups.len());
        let mut rounded = None;
        let translate = ctx.translate(layer, "fill-extrusion", &tf.tile);
        for (group, (f, _)) in bucket.groups.iter().enumerate() {
            let feature = &bucket.features[*f];
            if feature.ty != GeomType::Polygon {
                continue;
            }
            let height = height(feature, &tf.tile).max(0.);
            let base = base(feature, &tf.tile).clamp(0., height);
            let opacity = opacity(feature, &tf.tile).clamp(0., 1.);
            if !height.is_finite() || opacity == 0. {
                continue;
            }
            let layout = |key| ctx.layout(layer, key, Some(feature), &tf.tile);
            let shape = shape.clone().unwrap_or_else(|| layout(Layout::FillExtrusionRoofShape));
            let shape = shape.as_str().unwrap_or("flat");
            anchored &= shape == "flat";
            let direction = direction.map(|v| v.unwrap_or_else(|| num(&layout(Layout::FillExtrusionRoofDirection))));
            let rise = rise.as_ref().map(|get| get(feature, &tf.tile).max(0.));
            if shape == "flat" && rounding.is_some() {
                rounded.get_or_insert_with(|| fill_bucket_for_tile(layer, ctx, tf, rounding));
            }
            let alpha = opacity as f32;
            let tint = |[r, g, b, a]: [f32; 4]| [r, g, b].map(|c| if a > 0. { c * alpha / a } else { 0. });
            let wall = tint(wall(feature, &tf.tile));
            let roof = roof.as_ref().map_or(wall, |get| tint(get(feature, &tf.tile)));
            styles.push(Style {
                group,
                height,
                base,
                opacity,
                wall,
                roof,
                shape: (shape != "flat").then(|| shape.to_owned()),
                direction,
                rise,
            });
        }
        // A turn can bring empty tiles into view. Keep the picks indexed
        // relative to contributing tiles, even when the cover changes.
        if styles.is_empty() {
            continue;
        }
        inputs.tiles.push(TileInput {
            tile: tf.tile,
            revision: bucket.edits.log.now(),
            rounded: rounded.as_ref().map(|b| b.edits.log.now()),
            translate,
            styles,
        });
        buckets.push((i, bucket, rounded));
    }
    if anchored
        && !inputs.tiles.is_empty()
        && let Some(origin) = tile_anchor(ctx, &inputs.tiles)
    {
        inputs.origin = origin;
        inputs.meter_heights = true;
    }
    let previous = previous.filter(|old| !camera.tiled && old.inputs == inputs);
    let mesh = match previous {
        Some(old) if !terrain_changed => Rc::clone(old),
        old => Rc::new(build_mesh(inputs, &buckets, ctx, camera, old.map(Rc::as_ref))),
    };
    if let Some(idx) = index {
        idx.begin_layer(layer, bounds);
        let tilt = (!camera.tiled).then(|| mesh.tilt(camera));
        for pick in &mesh.picks {
            idx.extrusion(&mesh.rows, pick.range.clone(), pick.extent, tilt);
            let (i, bucket, _) = &buckets[pick.tile];
            idx.finish_feature(&tiles[*i], &bucket.features[pick.feature]);
        }
    }
    Ok((mesh, [ground_ao, ground_radius], wall_ao))
}

type Buckets = (usize, Rc<FillBucket>, Option<Rc<FillBucket>>);

type Row = [u32; 4];

fn tint([r, g, b]: [f32; 3], alpha: f32, [lr, lg, lb]: [f32; 3]) -> u32 {
    u32::from_le_bytes([r * lr, g * lg, b * lb, alpha].map(|v| (v.clamp(0., 1.) * 255.).round() as u8))
}

// Keep the same diagonal, winding and vertex order for visible walls, shadows,
// and triangles that still need clipping. Reuse both vertices at the AO break.
fn wall_strip<T: Copy>(
    foot: f64,
    top: [f64; 2],
    split: Option<f64>,
    pair: impl Fn([f64; 2]) -> [T; 2],
    mut emit: impl FnMut([T; 6]),
) {
    let mut band = |[a, b]: [T; 2], [c, d]: [T; 2]| emit([a, b, d, a, d, c]);
    let mut bottom = pair([foot; 2]);
    if let Some(h) = split {
        let middle = pair(top.map(|v| v.min(h)));
        band(bottom, middle);
        bottom = middle;
    }
    band(bottom, pair(top));
}

// Fold only losslessly representable quads. The tile clipper can turn a
// band into an arbitrary fan, and a sloped AO break can have unequal feet.
fn pack_wall(rows: &mut Vec<Row>, occluded: &mut Option<Vec<[u32; 1]>>, start: usize) {
    let [a, b, d, left, right, c] = &rows[start..] else { return };
    if a == left && d == right && a[..2] == c[..2] && b[..2] == d[..2] && b[2..] == a[2..] {
        // The shader reconstructs both bottom colors from the first row.
        if let Some(colors) = occluded {
            let [a, b, d, left, right, c] = colors[start..] else { return };
            if a != b || a != left || d != right {
                return;
            }
            colors[start + 1] = d;
            colors[start + 2] = c;
            colors.truncate(start + 3);
        }
        let packed = [WALL_TAG, c[2], c[3], 0];
        rows[start + 1] = *d;
        rows[start + 2] = packed;
        rows.truncate(start + 3);
    }
}

fn build_mesh(
    inputs: Inputs,
    buckets: &[Buckets],
    ctx: &Ctx,
    camera: &Camera,
    previous: Option<&ExtrusionMesh>,
) -> ExtrusionMesh {
    let t = ctx.transform;
    let Inputs { gradient, ref wall_ao, wall_radius, ref light, .. } = inputs;
    let (intensity, mut occluded) = match wall_ao {
        WallAo::Uniform => (1., Some(Vec::new())),
        WallAo::Baked(value) => (*value, None),
    };
    let shared = previous.filter(|old| old.polygons.iter().all(|p| !p.clipped_wall));
    let mut polygons = Vec::new();
    let mut effects = Effects::default();
    let mut rows = Vec::new();
    let mut shaper = super::gpu::Shaper::default();
    let mut picks = Vec::new();
    for (tile, (input, (_, bucket, rounded))) in inputs.tiles.iter().zip(buckets).enumerate() {
        let translate = input.translate;
        let to_world = ctx.tile_to_world(&input.tile);
        let meter = camera.meter() * EXTENT / (ctx.tile_px(&input.tile) * t.pixel_ratio);
        let local = |p| {
            let [x, y] = to_world(p);
            camera.local([x + translate[0], y + translate[1]], inputs.origin)
        };
        for &Style { group, height, base, opacity, wall, roof, ref shape, direction, rise } in &input.styles {
            let shape = shape.as_deref().unwrap_or("flat");
            let bucket = if shape == "flat" { rounded.as_ref().unwrap_or(bucket) } else { bucket };
            let (f, polys) = &bucket.groups[group];
            let alpha = opacity as f32;
            let start = rows.len();
            for polygon in &bucket.polygons[polys.clone()] {
                // Buffered copies in adjacent tiles have no surface here. In
                // particular, do not upload their contact bands a second time.
                let [x0, y0, x1, y1] = polygon.bounds.map(f64::from);
                if x1 < 0. || y1 < 0. || x0 > EXTENT || y0 > EXTENT {
                    continue;
                }
                let points = &bucket.points[polygon.points.clone()];
                let lens = &bucket.ring_lens[polygon.ring_lens.clone()];
                let Some(&outer) = lens.first() else { continue };
                let profile = roof::Roof::new(shape, &points[..outer], direction, rise, height, base, 1. / meter);
                let (low, anchor) = camera.foundation(points, &to_world);
                let foot = if base == 0. && height > 0. { low - anchor } else { base };
                let cached = previous.and_then(|old| {
                    let part = &old.polygons[polygons.len()];
                    (!part.clipped_wall).then_some((old, part))
                });
                let mut clipped_wall = false;
                let shadow_start = effects.shadows.len();
                if shared.is_none()
                    && let Some((old, part)) = cached
                {
                    effects.shadows.extend_from_slice(&old.effects[part.shadows.clone()]);
                }
                let cast = cached.is_none() && light.shadow > 0. && height > 0.;
                let shade = |normal: Vertex, wall_side: bool, elevation: f64, rgb| {
                    let above = (elevation - anchor - foot).max(0.);
                    let grad =
                        if wall_side && gradient && height > foot { 0.72 + 0.28 * above / (height - foot) } else { 1. };
                    let ao =
                        if wall_side && wall_radius > 0. { intensity * (1. - above / wall_radius).max(0.) } else { 0. };
                    let color = |amount| tint(rgb, alpha, light.factor(normal, amount).map(|c| c * grad as f32));
                    let full = color(ao);
                    let base = if ao > 0. && matches!(wall_ao, WallAo::Uniform) { color(0.) } else { full };
                    (base, full)
                };
                let face = |tri: [Vertex; 3],
                            rgb: [f32; 3],
                            normal: Option<Vertex>,
                            wall_side: bool,
                            effects: &mut Effects,
                            rows: &mut Vec<Row>,
                            occluded: &mut Option<Vec<[u32; 1]>>| {
                    let mut emit = |tri: [Vertex; 3]| {
                        if cast {
                            effects.shadows.extend(
                                tri.map(|[x, y, h]| light.shadow_vertex(local([x, y]), h, camera.meter(), opacity)),
                            );
                        }
                        if wall_side && camera.tiled {
                            return;
                        }
                        let world = tri.map(|[x, y, h]| {
                            let [u, v] = to_world([x, y]);
                            [u + translate[0], v + translate[1], anchor + h]
                        });
                        let mut write = |[x, y, z]: [f32; 3], (color, full)| {
                            rows.push([x.to_bits(), y.to_bits(), z.to_bits(), color]);
                            if let Some(extra) = occluded {
                                extra.push([full]);
                            }
                        };
                        let mut surface = |vertices: [(Vertex, f64); 3], shade: &dyn Fn(f64) -> (u32, u32)| {
                            if camera.tiled {
                                camera.clip_triangle(vertices, |p, v| write(p, shade(v)));
                            } else {
                                for ([x, y, h], value) in vertices {
                                    let [u, v] = camera.local([x, y], inputs.origin);
                                    let z = if inputs.meter_heights { h } else { camera.elevation(h) };
                                    write([u as f32, v as f32, z as f32], shade(value));
                                }
                            }
                        };
                        let Some(normal) = normal else {
                            // Shared roof vertices must get the same lighting regardless
                            // of which footprint triangle or tile emitted them.
                            let lit = std::array::from_fn(|i| {
                                let [x, y, _] = tri[i];
                                let n = profile.smooth_normal([x, y], meter);
                                (world[i], light.incidence(n))
                            });
                            surface(lit, &|cos| {
                                let color = tint(rgb, alpha, light.diffuse(cos, 0.));
                                (color, color)
                            });
                            return;
                        };
                        surface(world.map(|p| (p, p[2])), &|elevation| shade(normal, wall_side, elevation, rgb));
                    };
                    if tri.iter().all(|&[x, y, _]| (0.0..=EXTENT).contains(&x) && (0.0..=EXTENT).contains(&y)) {
                        emit(tri);
                    } else {
                        clip(&tri, emit);
                    }
                };
                // The roof of a flat building moves rigidly with its highest
                // foundation sample. Its lighting and clipped XY stay fixed.
                // Wall rows can change count when the AO break crosses an eave.
                let roof_start = rows.len();
                if shape == "flat"
                    && let Some((old, part)) = cached
                {
                    let range = part.roof.clone();
                    let h = anchor + height;
                    let z = (if inputs.meter_heights { h } else { camera.elevation(h) } as f32).to_bits();
                    rows.extend(old.rows[range].iter().map(|&[x, y, _, color]| [x, y, z, color]));
                    if let Some(extra) = &mut occluded {
                        extra.extend(rows[roof_start..].iter().map(|row| [row[3]]));
                    }
                } else {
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
                        profile.triangles([0, 1, 2].map(|i| points[tri[i] as usize]), |facet| {
                            let normal = (!profile.curved()).then(|| roof_normal(facet, meter));
                            face(facet, roof, normal, false, &mut effects, &mut rows, &mut occluded);
                        });
                    }
                }
                let roof_end = rows.len();
                let mut offset = 0;
                for &len in if foot == height { &[] } else { lens } {
                    let ring = &points[offset..offset + len];
                    offset += len;
                    for (&p, &q) in ring.iter().zip(ring.iter().cycle().skip(1)) {
                        let [dx, dy] = [q[0] - p[0], q[1] - p[1]];
                        let len = dx.hypot(dy);
                        if len == 0. {
                            continue;
                        }
                        if previous.is_none() && base == 0. && inputs.contacts {
                            effects.contact(local(p), local(q), opacity);
                        }
                        if camera.tiled && light.shadow == 0. {
                            continue;
                        }
                        let normal = [dy / len, -dx / len, 0.];
                        profile.edge(p, q, |c, d| {
                            // Keep a horizontal break so AO fades over meters rather than the entire facade.
                            let split = (intensity > 0. && wall_radius > 0. && foot + wall_radius < c[2].max(d[2]))
                                .then_some(foot + wall_radius);
                            let top = [c[2], d[2]];
                            let ends = [[c[0], c[1]], [d[0], d[1]]];
                            if !camera.tiled && ends.iter().flatten().all(|v| (0.0..=EXTENT).contains(v)) {
                                // A wall has two map positions even when split into four triangles.
                                // Share the middle pair and expand only the packed rows, in draw order.
                                let xy = ends.map(local);
                                let pair = |heights: [f64; 2]| {
                                    let color = |i: usize| shade(normal, true, anchor + heights[i], wall);
                                    let left = color(0);
                                    let colors = [left, if heights[0] == heights[1] { left } else { color(1) }];
                                    std::array::from_fn(|i| {
                                        let [x, y] = xy[i];
                                        let h = anchor + heights[i];
                                        let z = if inputs.meter_heights { h } else { camera.elevation(h) };
                                        (
                                            [
                                                (x as f32).to_bits(),
                                                (y as f32).to_bits(),
                                                (z as f32).to_bits(),
                                                colors[i].0,
                                            ],
                                            colors[i].1,
                                        )
                                    })
                                };
                                wall_strip(foot, top, split, pair, |band| {
                                    let start = rows.len();
                                    rows.extend(band.map(|(row, _)| row));
                                    if let Some(extra) = &mut occluded {
                                        extra.extend(band.map(|(_, full)| [full]));
                                    }
                                    pack_wall(&mut rows, &mut occluded, start);
                                });
                                if cast {
                                    // The shadow has constant strength. The AO break lies
                                    // on the projected side edges and only shades the wall.
                                    wall_strip(
                                        foot,
                                        top,
                                        None,
                                        |h| {
                                            std::array::from_fn(|i| {
                                                light.shadow_vertex(xy[i], h[i], camera.meter(), opacity)
                                            })
                                        },
                                        |band| effects.shadows.extend(band),
                                    );
                                }
                            } else {
                                if cast && base == 0. {
                                    // Clipping can interpolate a negative wall foot with
                                    // the top before shadow_vertex clamps heights at zero.
                                    clipped_wall = true;
                                }
                                wall_strip(
                                    foot,
                                    top,
                                    split,
                                    |[left, right]| [[c[0], c[1], left], [d[0], d[1], right]],
                                    |band| {
                                        let start = rows.len();
                                        for tri in band.as_chunks::<3>().0 {
                                            face(
                                                *tri,
                                                wall,
                                                Some(normal),
                                                true,
                                                &mut effects,
                                                &mut rows,
                                                &mut occluded,
                                            );
                                        }
                                        pack_wall(&mut rows, &mut occluded, start);
                                    },
                                );
                            }
                        });
                    }
                }
                if !camera.tiled {
                    let shadows = shared.map_or(shadow_start..effects.shadows.len(), |old| {
                        old.polygons[polygons.len()].shadows.clone()
                    });
                    polygons.push(PolygonRows { roof: roof_start..roof_end, shadows, clipped_wall });
                }
            }
            if start != rows.len() {
                let mut lo = [f32::INFINITY; 3];
                let mut hi = [f32::NEG_INFINITY; 3];
                for v in extrusion_triangles(&rows[start..]).flatten() {
                    for i in 0..3 {
                        let a = f32::from_bits(v[i]);
                        lo[i] = lo[i].min(a);
                        hi[i] = hi[i].max(a);
                    }
                }
                picks.push(Pick { tile, feature: *f, range: start..rows.len(), extent: [lo, hi] });
            }
        }
    }
    let (effects, contacts) = if let Some(old) = shared {
        (old.effects.clone(), old.contacts)
    } else if let Some(old) = previous {
        // Ground AO stores two rows per footprint edge after all shadows.
        let contacts = &old.effects[old.effects.len() - 2 * old.contacts..];
        effects.shadows.extend_from_slice(contacts);
        (Surface::new(effects.shadows), old.contacts)
    } else {
        let contacts = effects.contacts.len() / 2;
        let mut mask = effects.shadows;
        if mask.is_empty() {
            mask = effects.contacts;
        } else {
            mask.extend(effects.contacts);
        }
        (Surface::new(mask), contacts)
    };
    debug_assert!(occluded.as_ref().is_none_or(|colors| colors.len() == rows.len()));
    ExtrusionMesh {
        inputs,
        picks,
        occluded: occluded.map(Rc::new),
        rows: Surface::new(rows),
        effects,
        polygons,
        contacts,
    }
}

#[cfg(test)]
mod tests {
    use super::wall_strip;

    #[test]
    fn sloping_wall_shares_the_ao_break_and_clamps_it_to_the_lower_eave() {
        // The left eave is below the break. Preserve the degenerate triangle
        // and its place in the pick range even on this short side.
        let pairs = std::cell::Cell::new(0);
        let mut rows = Vec::new();
        wall_strip(
            -1.,
            [2., 9.],
            Some(4.),
            |[l, r]| {
                pairs.set(pairs.get() + 1);
                [(0, l), (1, r)]
            },
            |band| rows.extend(band),
        );
        assert_eq!(pairs.get(), 3);
        let (a, b, c, d, e) = ((0, -1.), (1, -1.), (0, 2.), (1, 4.), (1, 9.));
        assert_eq!(rows, [a, b, d, a, d, c, c, d, e, c, e, c]);
    }
}
