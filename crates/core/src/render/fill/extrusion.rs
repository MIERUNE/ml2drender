//! Shaped roofs and walls for the WebGPU prototype. Clip before lifting a
//! footprint, so a roof crossing a tile boundary does not get cut in screen space.
mod lighting;
mod roof;
use super::*;
use crate::render::roof::Roof;
use crate::{Error, FeatureIndex, expression::style::Paint};
use ex::style::Layout;
use lighting::Effects;
pub(crate) use lighting::ExtrusionLight;

use crate::gpu::{
    Surface, WALL_TAG,
    camera::{Camera, Tilt, tile_meter},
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

struct WallPaint {
    from: [f32; 3],
    to: [f32; 3],
    shares: [[f32; 3]; 2],
}

// Keep the last visible mesh per layer and tile. Re-evaluating the small set of
// style values avoids guessing which expressions depend on state or zoom.
#[derive(PartialEq)]
struct Style {
    group: usize,
    height: f64,
    base: f64,
    opacity: f64,
    wall: [u8; 3],
    roof: [u8; 3],
    shape: RoofShape,
    direction: Option<f64>,
    rise: Option<f64>,
}

#[derive(PartialEq)]
struct TileInput {
    tile: RenderTile,
    revision: Revision,
    rounded: Option<Revision>,
    styles: Vec<Style>,
}

#[derive(PartialEq)]
struct Inputs {
    light: ExtrusionLight,
    gradient: bool,
    wall_ao: f64,
    wall_radius: f64,
    contacts: bool,
    tile: TileInput,
}

struct Pick {
    feature: usize,
    range: std::ops::Range<usize>,
    extent: [[f32; 3]; 2],
}

pub(crate) struct ExtrusionMesh {
    inputs: Inputs,
    picks: Vec<Pick>,
    pub(crate) rows: Surface,
    pub(crate) effects: Surface,
    pub(crate) contacts: usize,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn gpu_extrusions<'p>(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    bounds: [usize; 4],
    camera: &Camera,
    light: &ExtrusionLight,
    previous: impl Fn(&RenderTile) -> Option<&'p Rc<ExtrusionMesh>>,
    mut index: Option<&mut FeatureIndex>,
) -> Result<(Vec<(RenderTile, Tilt, Rc<ExtrusionMesh>)>, [f64; 2]), Error> {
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
    let ground_radius = num(&fixed(Paint::FillExtrusionAmbientOcclusionGroundRadius)).max(0.);
    let roof_color = layer.paint_properties().is_set(Paint::FillExtrusionRoofColor);
    let roofs = super::buildings::RoofProperties::new(layer);
    let rounding = layer
        .layout_properties()
        .is_set(Layout::FillExtrusionRoundedCornerDistance)
        .then(|| layer.layout(Layout::FillExtrusionRoundedCornerDistance));
    let light = light.geometry_light();
    let contacts = ground_ao > 0. && ground_radius > 0.;
    let mut shaper = super::gpu::Shaper::default();
    let mut scenes = Vec::with_capacity(tiles.len());
    if let Some(idx) = &mut index {
        idx.begin_layer(layer, bounds);
    }
    for tf in tiles {
        let mut styles = Vec::new();
        // A layer can mix pitched and flat roofs. Both buckets have identical
        // feature ordering, but each has its own polygon and triangle ranges.
        let bucket = fill_bucket_for_tile(layer, ctx, tf, None);
        let mut rounded = None;
        for (group, (f, _)) in bucket.groups.iter().enumerate() {
            let feature = &bucket.features[*f];
            if feature.ty != GeomType::Polygon {
                continue;
            }
            let paint = |key| ctx.paint(layer, key, Some(feature), &tf.tile);
            let height = num(&paint(Paint::FillExtrusionHeight)).max(0.);
            let base = num(&paint(Paint::FillExtrusionBase)).clamp(0., height);
            let opacity = num(&paint(Paint::FillExtrusionOpacity)).clamp(0., 1.);
            if !height.is_finite() || opacity == 0. {
                continue;
            }
            let (shape, direction, rise) = roofs.evaluate(layer, ctx, feature, &tf.tile);
            if shape == RoofShape::Flat && rounding.is_some() {
                rounded.get_or_insert_with(|| fill_bucket_for_tile(layer, ctx, tf, rounding));
            }
            let tint = |key| super::buildings::building_rgb(&paint(key));
            let wall = tint(Paint::FillExtrusionColor).unwrap_or_default();
            let roof = roof_color.then(|| tint(Paint::FillExtrusionRoofColor)).flatten().unwrap_or(wall);
            styles.push(Style { group, height, base, opacity, wall, roof, shape, direction, rise });
        }
        if styles.is_empty() {
            continue;
        }
        let tile = TileInput {
            tile: tf.tile,
            revision: bucket.edits.log.now(),
            rounded: rounded.as_ref().map(|b| b.edits.log.now()),
            styles,
        };
        let inputs = Inputs { light, gradient, wall_ao, wall_radius, contacts, tile };
        let translate = ctx.translate(layer, "fill-extrusion", &tf.tile);
        let mesh = match previous(&tf.tile) {
            Some(old) if !camera.tiled && old.inputs == inputs => Rc::clone(old),
            _ => {
                let to_world = ctx.tile_to_world(&tf.tile);
                let world = |p| {
                    let [x, y] = to_world(p);
                    [x + translate[0], y + translate[1]]
                };
                Rc::new(build_mesh(inputs, (&bucket, rounded.as_ref()), camera, world, &mut shaper))
            }
        };
        let tilt = camera.tilt(&tf.tile, translate);
        if let Some(idx) = &mut index {
            for pick in &mesh.picks {
                let tilt = (!camera.tiled).then_some(tilt);
                idx.extrusion(&mesh.rows, pick.range.clone(), pick.extent, tilt);
                idx.finish_feature(tf, &bucket.features[pick.feature]);
            }
        }
        scenes.push((tf.tile, tilt, mesh));
    }
    Ok((scenes, [ground_ao, ground_radius]))
}

// Fold only losslessly representable quads. The tile clipper can turn a
// band into an arbitrary fan, and a sloped AO break can have unequal feet.
fn pack_wall(rows: &mut Vec<[u32; 4]>, start: usize) {
    let [a, b, d, left, right, c] = &rows[start..] else { return };
    if a == left && d == right && a[..2] == c[..2] && b[..2] == d[..2] && b[2..] == a[2..] {
        let packed = [WALL_TAG, c[2], c[3], 0];
        rows[start + 1] = *d;
        rows[start + 2] = packed;
        rows.truncate(start + 3);
    }
}

fn build_mesh(
    inputs: Inputs,
    (bucket, rounded): (&Rc<FillBucket>, Option<&Rc<FillBucket>>),
    camera: &Camera,
    to_world: impl Fn([f64; 2]) -> [f64; 2],
    shaper: &mut super::gpu::Shaper,
) -> ExtrusionMesh {
    let tile = &inputs.tile.tile;
    let meter = tile_meter(tile);
    let Inputs { gradient, wall_ao, wall_radius, ref light, .. } = inputs;
    let mut effects = Effects::default();
    let mut rows = Vec::new();
    let mut picks = Vec::new();
    for &Style { group, height, base, opacity, wall, roof, shape, direction, rise } in &inputs.tile.styles {
        let bucket = if shape == RoofShape::Flat { rounded.unwrap_or(bucket) } else { bucket };
        let (f, polys) = &bucket.groups[group];
        let alpha = opacity as f32;
        let gradient_ends = light.wall_gradient(height, base);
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
            let profile = Roof::new(shape, &points[..outer], direction, rise, height, base, 1. / meter);
            let cuts = profile.creases();
            let (low, anchor) = camera.foundation(points, tile);
            let foot = if base == 0. && height > 0. { low - anchor } else { base };
            let face = |tri: [Vertex; 3],
                        normal: Option<Vertex>,
                        wall_paint: Option<&WallPaint>,
                        rows: &mut Vec<[u32; 4]>,
                        effects: &mut Effects| {
                let mut emit = |tri: [Vertex; 3]| {
                    if light.shadow_intensity > 0. && height > 0. {
                        effects.cast(tri, opacity);
                    }
                    if wall_paint.is_some() && camera.tiled {
                        return;
                    }
                    let lifted = tri.map(|[x, y, h]| [x, y, anchor + h]);
                    let mut write = |[x, y, z]: [f32; 3], [lr, lg, lb]: [f32; 3]| {
                        let rgba =
                            [lr * alpha, lg * alpha, lb * alpha, alpha].map(|v| (v.clamp(0., 1.) * 255.).round() as u8);
                        rows.push([x.to_bits(), y.to_bits(), z.to_bits(), u32::from_le_bytes(rgba)]);
                    };
                    let mut surface = |vertices: [(Vertex, f64); 3], shade: &dyn Fn(f64) -> [f32; 3]| {
                        if camera.tiled {
                            let world = vertices.map(|([x, y, h], value)| {
                                let [x, y] = to_world([x, y]);
                                ([x, y, h], value)
                            });
                            camera.clip_triangle(world, |p, v| write(p, shade(v)));
                        } else {
                            for (p, value) in vertices {
                                write(p.map(|v| v as f32), shade(value));
                            }
                        }
                    };
                    if let Some(paint) = wall_paint {
                        surface(lifted.map(|p| (p, p[2])), &|elevation| {
                            let z = elevation - anchor;
                            let t = ((z - foot) / (height - foot)).clamp(0., 1.) as f32;
                            let rgb = [0, 1, 2].map(|c| paint.from[c] + (paint.to[c] - paint.from[c]) * t);
                            let ao =
                                if wall_radius > 0. { wall_ao * (1. - z.max(0.) / wall_radius).max(0.) } else { 0. };
                            light.dim_wall(rgb, paint.shares, ao as f32, 0.)
                        });
                        return;
                    }
                    let Some(normal) = normal else {
                        // Shared roof vertices must get the same lighting regardless
                        // of which footprint triangle or tile emitted them.
                        let lit = std::array::from_fn(|i| {
                            let [x, y, _] = tri[i];
                            let n = profile.smooth_normal([x, y], meter);
                            (lifted[i], f64::from(light.facing(n.map(|v| v as f32))))
                        });
                        surface(lit, &|cos| light.surface(roof, cos as f32, 1., 0.));
                        return;
                    };
                    let facing = light.facing(normal.map(|v| v as f32));
                    let rgb = light.surface(roof, facing, 1., 0.);
                    surface(lifted.map(|p| (p, 0.)), &|_| rgb);
                };
                if tri.iter().all(|&[x, y, _]| (0.0..=EXTENT).contains(&x) && (0.0..=EXTENT).contains(&y)) {
                    emit(tri);
                } else {
                    clip(&tri, emit);
                }
            };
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
                profile.triangles([0, 1, 2].map(|i| points[tri[i] as usize]), &cuts, |facet| {
                    let normal = (!profile.curved()).then(|| roof_normal(facet, meter));
                    face(facet, normal, None, &mut rows, &mut effects);
                });
            }
            if foot == height {
                continue;
            }
            let mut offset = 0;
            for (k, &len) in lens.iter().enumerate() {
                let ring = &points[offset..offset + len];
                offset += len;
                for (&p, &q) in ring.iter().zip(ring.iter().cycle().skip(1)) {
                    let [dx, dy] = [q[0] - p[0], q[1] - p[1]];
                    let len = dx.hypot(dy);
                    if len == 0. {
                        continue;
                    }
                    if height > base && inputs.contacts {
                        effects.contact(p, q, base, height, opacity);
                    }
                    if camera.tiled && light.shadow_intensity == 0. {
                        continue;
                    }
                    let facing = light.facing([(dy / len) as f32, (-dx / len) as f32, 0.]);
                    let ends = if gradient && dx != 0. { gradient_ends } else { [1.; 2] };
                    let [from, to] = ends.map(|v| light.surface(wall, facing, v, 0.));
                    let paint = WallPaint { from, to, shares: light.shares(wall.map(|v| f32::from(v) / 255.), facing) };
                    profile.edge(p, q, &cuts, k == 0, |c, d| {
                        let a = [c[0], c[1], foot];
                        let b = [d[0], d[1], foot];
                        let mut quad = |a, b, c, d| {
                            let start = rows.len();
                            face([a, b, d], None, Some(&paint), &mut rows, &mut effects);
                            face([a, d, c], None, Some(&paint), &mut rows, &mut effects);
                            pack_wall(&mut rows, start);
                        };
                        // Add a horizontal break so AO fades over meters, not the entire facade.
                        if wall_ao > 0. && wall_radius > foot.max(0.) && wall_radius < c[2].max(d[2]) {
                            let at = |[x, y, h]: Vertex| [x, y, h.min(wall_radius)];
                            quad(a, b, at(c), at(d));
                            quad(at(c), at(d), c, d);
                        } else {
                            quad(a, b, c, d);
                        }
                    });
                }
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
            picks.push(Pick { feature: *f, range: start..rows.len(), extent: [lo, hi] });
        }
    }
    let contacts = effects.contacts.len() / 2;
    let mut mask = effects.shadows;
    if mask.is_empty() {
        mask = effects.contacts;
    } else {
        mask.extend(effects.contacts);
    }
    ExtrusionMesh { inputs, picks, rows: Surface::new(rows), effects: Surface::new(mask), contacts }
}
