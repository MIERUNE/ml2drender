//! Shaped roofs and walls for the WebGPU prototype. Clip before lifting a
//! footprint, so a roof crossing a tile boundary does not get cut in screen space.
mod lighting;
mod roof;
use super::*;
use crate::{Error, FeatureIndex, expression::style::Paint};
use ex::{analysis::Dependencies, style::Layout};
use lighting::Effects;
pub(crate) use lighting::ExtrusionLight;

use crate::gpu::{
    Surface, WALL_TAG,
    camera::{Camera, Tilt, tile_meter},
    extrusion_triangles,
};
use crate::query::BuildingTile;
use crate::render::changes::Revision;
use std::sync::Arc;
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

// Keep the evaluated rows for comparing meshes when the evaluation inputs change.
#[derive(PartialEq)]
struct Style {
    group: usize,
    height: f64,
    base: f64,
    opacity: f64,
    wall: [f32; 3],
    roof: [f32; 3],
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

#[derive(Clone, Copy, PartialEq)]
struct Settings {
    shadows: bool,
    contacts: bool,
}

#[derive(PartialEq)]
struct Inputs {
    settings: Settings,
    tile: TileInput,
}

pub(crate) struct ExtrusionMesh {
    inputs: Inputs,
    picks: Option<Arc<BuildingTile>>,
    pub(crate) rows: Surface,
    pub(crate) effects: Surface,
    pub(crate) contacts: usize,
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) fn gpu_extrusions<'p>(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    bounds: [usize; 4],
    camera: &Camera,
    light: &ExtrusionLight,
    reuse_styles: bool,
    previous: impl Fn(&RenderTile) -> Option<&'p Rc<ExtrusionMesh>>,
    mut index: Option<&mut FeatureIndex>,
) -> Result<(Vec<(RenderTile, Tilt, Rc<ExtrusionMesh>)>, [f64; 2], [f64; 3]), Error> {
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
    let has_rise = layer.paint_properties().is_set(Paint::FillExtrusionRoofHeight);
    let has_dir = layer.layout_properties().is_set(Layout::FillExtrusionRoofDirection);
    let rounding = layer
        .layout_properties()
        .is_set(Layout::FillExtrusionRoundedCornerDistance)
        .then(|| layer.layout(Layout::FillExtrusionRoundedCornerDistance));
    let shadows = light.shadow > 0.;
    let contacts = ground_ao > 0. && ground_radius > 0.;
    let settings = Settings { shadows, contacts };
    let wall_style = [wall_ao, wall_radius, f64::from(gradient)];
    // The frame tracks zoom, bearing and state. A bucket revision covers feature
    // inputs, and the tile key includes the overscaled zoom used for layout.
    let untracked = Dependencies::AVAILABLE_IMAGES
        | Dependencies::SUPPORTED_SCRIPT
        | Dependencies::DISTANCE_FROM_CAMERA
        | Dependencies::PITCH;
    let reuse_styles = reuse_styles
        && !layer
            .layout_properties()
            .values()
            .chain(layer.paint_properties().values())
            .any(|p| p.dependencies().intersects(untracked));
    let mut shaper = super::gpu::Shaper::default();
    let mut scenes = Vec::with_capacity(tiles.len());
    if let Some(idx) = &mut index {
        idx.begin_layer(layer, bounds);
    }
    let queries = index.is_some();
    for tf in tiles {
        // A layer can mix pitched and flat roofs. Both buckets have identical
        // feature ordering, but each has its own polygon and triangle ranges.
        let bucket = fill_bucket_for_tile(layer, ctx, tf, None);
        let translate = ctx.translate(layer, "fill-extrusion", &tf.tile);
        let mut draw = |mesh: Rc<ExtrusionMesh>| {
            let tilt = camera.tilt(&tf.tile, translate);
            if let (Some(idx), Some(picks)) = (&mut index, &mesh.picks) {
                idx.buildings(&mesh.rows, picks, (!camera.tiled).then_some(tilt));
            }
            scenes.push((tf.tile, tilt, mesh));
        };
        let previous = previous(&tf.tile).filter(|mesh| !camera.tiled && mesh.picks.is_some() == queries);
        let revision = bucket.edits.log.now();
        let mut rounded = None;
        if reuse_styles
            && let Some(old) = previous
            && old.inputs.settings == settings
            && old.inputs.tile.revision == revision
        {
            // Only flat roofs may have used a second bucket.
            if old.inputs.tile.rounded.is_some() {
                rounded = Some(fill_bucket_for_tile(layer, ctx, tf, rounding));
            }
            if old.inputs.tile.rounded == rounded.as_ref().map(|b| b.edits.log.now()) {
                draw(Rc::clone(old));
                continue;
            }
        }
        let mut styles = Vec::new();
        for (group, (f, _)) in bucket.groups.iter().enumerate() {
            let feature = &bucket.features[*f];
            if feature.ty != GeomType::Polygon {
                continue;
            }
            let paint = |key| ctx.paint(layer, key, Some(feature), &tf.tile);
            let layout = |key| ctx.layout(layer, key, Some(feature), &tf.tile);
            let height = num(&paint(Paint::FillExtrusionHeight)).max(0.);
            let base = num(&paint(Paint::FillExtrusionBase)).clamp(0., height);
            let opacity = num(&paint(Paint::FillExtrusionOpacity)).clamp(0., 1.);
            if !height.is_finite() || opacity == 0. {
                continue;
            }
            let shape = layout(Layout::FillExtrusionRoofShape);
            let shape = RoofShape::parse(shape.as_str());
            let direction = has_dir.then(|| layout(Layout::FillExtrusionRoofDirection).as_f64()).flatten();
            let rise = has_rise.then(|| paint(Paint::FillExtrusionRoofHeight).as_f64()).flatten().map(|v| v.max(0.));
            if shape == RoofShape::Flat && rounding.is_some() {
                rounded.get_or_insert_with(|| fill_bucket_for_tile(layer, ctx, tf, rounding));
            }
            let tint = |paint: &ex::Value| {
                let [r, g, b, a] = super::super::color(paint, 1.);
                [r, g, b].map(|c| if a > 0. { c / a } else { 0. })
            };
            let wall = tint(&paint(Paint::FillExtrusionColor));
            let roof = if roof_color { tint(&paint(Paint::FillExtrusionRoofColor)) } else { wall };
            styles.push(Style { group, height, base, opacity, wall, roof, shape, direction, rise });
        }
        if styles.is_empty() {
            continue;
        }
        let tile = TileInput { tile: tf.tile, revision, rounded: rounded.as_ref().map(|b| b.edits.log.now()), styles };
        let inputs = Inputs { settings, tile };
        let mesh = match previous {
            Some(old) if old.inputs == inputs => Rc::clone(old),
            _ => {
                let to_world = ctx.tile_to_world(&tf.tile);
                let world = |p| {
                    let [x, y] = to_world(p);
                    [x + translate[0], y + translate[1]]
                };
                let query = queries.then_some((tf, layer.source_layer().is_some()));
                Rc::new(build_mesh(inputs, light, (&bucket, rounded.as_ref()), camera, world, &mut shaper, query))
            }
        };
        draw(mesh);
    }
    Ok((scenes, [ground_ao, ground_radius], wall_style))
}

fn pack_rgba(rgb: [f32; 3], alpha: f32) -> u32 {
    let bytes = [rgb[0], rgb[1], rgb[2], alpha].map(|v| (v.clamp(0., 1.) * 255.).round() as u8);
    u32::from_le_bytes(bytes)
}

fn pack_s10(v: f64) -> u32 {
    (v.clamp(-1., 1.) * 511. + 511.).round() as u32
}

fn pack_planar_normal(n: Vertex) -> (u32, u32) {
    (pack_s10(n[0]) | (pack_s10(n[1]) << 10), 0)
}

fn pack_curved_normals([n0, n1, n2]: [Vertex; 3]) -> (u32, u32) {
    let (n0x, n0y) = (pack_s10(n0[0]), pack_s10(n0[1]));
    let (n1x, n1y) = (pack_s10(n1[0]), pack_s10(n1[1]));
    let (n2x, n2y) = (pack_s10(n2[0]), pack_s10(n2[1]));
    let lo = n0x | (n0y << 10) | (n1x << 20) | ((n1y & 3) << 30);
    let hi = (1u32 << 30) | (n1y >> 2) | (n2x << 8) | (n2y << 18);
    (lo, hi)
}

// Clip a vertical wall segment `c -> d` against the tile's `[0, EXTENT]` square.
// Because the walls are vertical, the clip parameter depends only on `(x, y)` and
// always yields at most one quad.
fn clip_wall(c: Vertex, d: Vertex, foot: f64) -> Option<[Vertex; 4]> {
    let (mut t0, mut t1) = (0_f64, 1_f64);
    for axis in 0..2 {
        let delta = d[axis] - c[axis];
        if delta == 0. {
            if c[axis] < 0. || c[axis] > EXTENT {
                return None;
            }
        } else {
            let (lo, hi) = if delta > 0. {
                ((0. - c[axis]) / delta, (EXTENT - c[axis]) / delta)
            } else {
                ((EXTENT - c[axis]) / delta, (0. - c[axis]) / delta)
            };
            t0 = t0.max(lo);
            t1 = t1.min(hi);
            if t0 >= t1 {
                return None;
            }
        }
    }
    let at = |t: f64| std::array::from_fn(|i| c[i] + (d[i] - c[i]) * t);
    let c = if t0 == 0. { c } else { at(t0) };
    let d = if t1 == 1. { d } else { at(t1) };
    Some([[c[0], c[1], foot], [d[0], d[1], foot], c, d])
}

fn build_mesh(
    inputs: Inputs,
    light: &ExtrusionLight,
    (bucket, rounded): (&Rc<FillBucket>, Option<&Rc<FillBucket>>),
    camera: &Camera,
    to_world: impl Fn([f64; 2]) -> [f64; 2],
    shaper: &mut super::gpu::Shaper,
    query: Option<(&TileFeatures, bool)>,
) -> ExtrusionMesh {
    let tile = &inputs.tile.tile;
    let meter = tile_meter(tile);
    let Settings { shadows, contacts } = inputs.settings;
    let mut effects = Effects::default();
    let mut rows = Vec::new();
    let mut picks = query.map(|(tf, wire_id)| (tf, wire_id, BuildingTile::new(inputs.tile.styles.len())));
    let features = &bucket.features;
    for &Style { group, height, base, opacity, wall, roof, shape, direction, rise } in &inputs.tile.styles {
        let bucket = if shape == RoofShape::Flat { rounded.unwrap_or(bucket) } else { bucket };
        let (f, polys) = &bucket.groups[group];
        let alpha = opacity as f32;
        let wall_rgba = pack_rgba(wall, alpha);
        let roof_rgba = pack_rgba(roof, alpha);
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
            let (low, anchor) = camera.foundation(points, tile);
            let foot = if base == 0. && height > 0. { low - anchor } else { base };
            let roof_face =
                |tri: [Vertex; 3], normal: Option<Vertex>, rows: &mut Vec<[u32; 4]>, effects: &mut Effects| {
                    let mut emit = |tri: [Vertex; 3]| {
                        if shadows && height > 0. {
                            effects.cast(tri, opacity);
                        }
                        let lifted = tri.map(|[x, y, h]| [x, y, anchor + h]);
                        if camera.tiled {
                            let mut write = |[x, y, z]: [f32; 3], [lr, lg, lb]: [f32; 3]| {
                                let rgba = [roof[0] * alpha * lr, roof[1] * alpha * lg, roof[2] * alpha * lb, alpha]
                                    .map(|v| (v.clamp(0., 1.) * 255.).round() as u8);
                                rows.push([x.to_bits(), y.to_bits(), z.to_bits(), u32::from_le_bytes(rgba)]);
                            };
                            let world = |v: Vertex| {
                                let [x, y] = to_world([v[0], v[1]]);
                                [x, y, v[2]]
                            };
                            match normal {
                                None => {
                                    let lit = std::array::from_fn(|i| {
                                        let [x, y, _] = tri[i];
                                        let n = profile.smooth_normal([x, y], meter);
                                        (world(lifted[i]), light.incidence(n))
                                    });
                                    camera.clip_triangle(lit, |p, cos| write(p, light.diffuse(cos, 0.)));
                                }
                                Some(n) => {
                                    let factor = light.factor(n, 0.);
                                    let verts = lifted.map(|p| (world(p), 0.));
                                    camera.clip_triangle(verts, |p, _| write(p, factor));
                                }
                            }
                            return;
                        }
                        let (n_lo, n_hi) = match normal {
                            None => {
                                let normals = std::array::from_fn(|i| {
                                    let [x, y, _] = tri[i];
                                    profile.smooth_normal([x, y], meter)
                                });
                                pack_curved_normals(normals)
                            }
                            Some(n) => pack_planar_normal(n),
                        };
                        let words = [roof_rgba, n_lo, n_hi];
                        for (p, w) in lifted.into_iter().zip(words) {
                            rows.push([(p[0] as f32).to_bits(), (p[1] as f32).to_bits(), (p[2] as f32).to_bits(), w]);
                        }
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
                profile.triangles([0, 1, 2].map(|i| points[tri[i] as usize]), |facet| {
                    let normal = (!profile.curved()).then(|| roof_normal(facet, meter));
                    roof_face(facet, normal, &mut rows, &mut effects);
                });
            }
            if foot == height {
                continue;
            }
            let wall_h = ((height - foot) as f32).to_bits();
            let mut offset = 0;
            for &len in lens {
                let ring = &points[offset..offset + len];
                offset += len;
                for (&p, &q) in ring.iter().zip(ring.iter().cycle().skip(1)) {
                    let [dx, dy] = [q[0] - p[0], q[1] - p[1]];
                    let len = dx.hypot(dy);
                    if len == 0. {
                        continue;
                    }
                    if base == 0. && contacts {
                        effects.contact(p, q, opacity);
                    }
                    if camera.tiled && !shadows {
                        continue;
                    }
                    profile.edge(p, q, |c, d| {
                        let Some([a, b, c, d]) = clip_wall(c, d, foot) else { return };
                        if shadows && height > 0. {
                            effects.cast([a, b, d], opacity);
                            effects.cast([a, d, c], opacity);
                        }
                        if camera.tiled {
                            return;
                        }
                        let ax = (a[0] as f32).to_bits();
                        let ay = (a[1] as f32).to_bits();
                        let az = ((anchor + a[2]) as f32).to_bits();
                        let dx = (d[0] as f32).to_bits();
                        let dy = (d[1] as f32).to_bits();
                        let dz = ((anchor + d[2]) as f32).to_bits();
                        let cz = ((anchor + c[2]) as f32).to_bits();
                        rows.push([ax, ay, az, wall_rgba]);
                        rows.push([dx, dy, dz, wall_h]);
                        rows.push([WALL_TAG, cz, wall_rgba, 0]);
                    });
                }
            }
        }
        if let Some((tf, wire_id, index)) = &mut picks
            && start != rows.len()
        {
            let mut lo = [f32::INFINITY; 3];
            let mut hi = [f32::NEG_INFINITY; 3];
            for v in extrusion_triangles(&rows[start..]).flatten() {
                for i in 0..3 {
                    let a = f32::from_bits(v[i]);
                    lo[i] = lo[i].min(a);
                    hi[i] = hi[i].max(a);
                }
            }
            index.push(tf, &features[*f], *wire_id, start..rows.len(), [lo, hi]);
        }
    }
    let picks = picks.map(|(_, _, index)| index.finish());
    let contacts = effects.contacts.len() / 2;
    let mut mask = effects.shadows;
    if mask.is_empty() {
        mask = effects.contacts;
    } else {
        mask.extend(effects.contacts);
    }
    // They stay for as long as the tile shows, so keep no room to grow.
    rows.shrink_to_fit();
    mask.shrink_to_fit();
    ExtrusionMesh { inputs, picks, rows: Surface::new(rows), effects: Surface::new(mask), contacts }
}
