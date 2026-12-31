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
    Surface, WALL_TAG, WallColors,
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

/// How much the foot of a wall darkens.
#[derive(Clone, Copy, PartialEq)]
enum WallAo {
    /// In the colors of the mesh.
    Baked(f64),
    /// The shader mixes the colors without occlusion and those at its full strength.
    Mixed,
}

#[derive(Clone, Copy, PartialEq)]
struct Settings {
    light: ExtrusionLight,
    gradient: bool,
    wall_ao: WallAo,
    wall_radius: f64,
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
    /// The color of each row at full occlusion, if the shader mixes them. Picking only needs `rows`.
    pub(crate) occluded: Option<WallColors>,
    pub(crate) effects: Surface,
    pub(crate) contacts: usize,
}

/// The meshes of the tiles, the intensity and radius of the ground's occlusion, and the intensity of the walls'.
type Extrusions = (Vec<(RenderTile, Tilt, Rc<ExtrusionMesh>)>, [f64; 2], f64);

#[allow(clippy::too_many_arguments)]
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
) -> Result<Extrusions, Error> {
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
    let light = light.geometry_light();
    // With no wall band, editing the other property leaves the mesh unchanged.
    let (baked_ao, wall_radius) = if wall_ao == 0. || wall_radius == 0. {
        (WallAo::Baked(0.), 0.)
    } else if !camera.tiled && light.mixes_wall_ao() {
        (WallAo::Mixed, wall_radius)
    } else {
        (WallAo::Baked(wall_ao), wall_radius)
    };
    let contacts = ground_ao > 0. && ground_radius > 0.;
    let settings = Settings { light, gradient, wall_ao: baked_ao, wall_radius, contacts };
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
            let direction = has_dir.then(|| num(&layout(Layout::FillExtrusionRoofDirection)));
            let rise = has_rise.then(|| num(&paint(Paint::FillExtrusionRoofHeight)).max(0.));
            if shape == RoofShape::Flat && rounding.is_some() {
                rounded.get_or_insert_with(|| fill_bucket_for_tile(layer, ctx, tf, rounding));
            }
            let alpha = opacity as f32;
            let tint = |paint: &ex::Value| {
                let [r, g, b, a] = super::super::color(paint, 1.);
                [r, g, b].map(|c| if a > 0. { c * alpha / a } else { 0. })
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
                Rc::new(build_mesh(inputs, (&bucket, rounded.as_ref()), camera, world, &mut shaper, query))
            }
        };
        draw(mesh);
    }
    Ok((scenes, [ground_ao, ground_radius], wall_ao))
}

/// The vertices of a mesh, and their colors at full occlusion if the shader mixes them.
struct Rows {
    vertices: Vec<[u32; 4]>,
    occluded: Option<Vec<[u32; 1]>>,
}

impl Rows {
    // Fold only losslessly representable quads. The tile clipper can turn a
    // band into an arbitrary fan, and a sloped AO break can have unequal feet.
    fn pack_wall(&mut self, start: usize) {
        let [a, b, d, left, right, c] = &self.vertices[start..] else { return };
        if a == left && d == right && a[..2] == c[..2] && b[..2] == d[..2] && b[2..] == a[2..] {
            if let Some(colors) = &mut self.occluded {
                // The shader takes both colors at the bottom from the first row.
                let [a, b, d, left, right, c] = colors[start..] else { return };
                if a != b || a != left || d != right {
                    return;
                }
                colors[start + 1] = d;
                colors[start + 2] = c;
                colors.truncate(start + 3);
            }
            let packed = [WALL_TAG, c[2], c[3], 0];
            self.vertices[start + 1] = *d;
            self.vertices[start + 2] = packed;
            self.vertices.truncate(start + 3);
        }
    }
}

fn build_mesh(
    inputs: Inputs,
    (bucket, rounded): (&Rc<FillBucket>, Option<&Rc<FillBucket>>),
    camera: &Camera,
    to_world: impl Fn([f64; 2]) -> [f64; 2],
    shaper: &mut super::gpu::Shaper,
    query: Option<(&TileFeatures, bool)>,
) -> ExtrusionMesh {
    let tile = &inputs.tile.tile;
    let meter = tile_meter(tile);
    let Settings { gradient, wall_ao, wall_radius, ref light, contacts } = inputs.settings;
    let mut effects = Effects::default();
    // At full strength where the shader mixes.
    let (strength, occluded) = match wall_ao {
        WallAo::Mixed => (1., Some(Vec::new())),
        WallAo::Baked(ao) => (ao, None),
    };
    let mut rows = Rows { vertices: Vec::new(), occluded };
    let mut picks = query.map(|(tf, wire_id)| (tf, wire_id, BuildingTile::new(inputs.tile.styles.len())));
    let features = &bucket.features;
    for &Style { group, height, base, opacity, wall, roof, shape, direction, rise } in &inputs.tile.styles {
        let bucket = if shape == RoofShape::Flat { rounded.unwrap_or(bucket) } else { bucket };
        let (f, polys) = &bucket.groups[group];
        let alpha = opacity as f32;
        let start = rows.vertices.len();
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
            let face = |tri: [Vertex; 3],
                        rgb: [f32; 3],
                        normal: Option<Vertex>,
                        wall_side: bool,
                        rows: &mut Rows,
                        effects: &mut Effects| {
                let mut emit = |tri: [Vertex; 3]| {
                    if light.shadow > 0. && height > 0. {
                        effects.cast(tri, opacity);
                    }
                    if wall_side && camera.tiled {
                        return;
                    }
                    let lifted = tri.map(|[x, y, h]| [x, y, anchor + h]);
                    let color = |[lr, lg, lb]: [f32; 3]| {
                        let rgba = [rgb[0] * lr, rgb[1] * lg, rgb[2] * lb, alpha]
                            .map(|v| (v.clamp(0., 1.) * 255.).round() as u8);
                        u32::from_le_bytes(rgba)
                    };
                    let mut write = |[x, y, z]: [f32; 3], [color, full]: [u32; 2]| {
                        rows.vertices.push([x.to_bits(), y.to_bits(), z.to_bits(), color]);
                        if let Some(occluded) = &mut rows.occluded {
                            occluded.push([full]);
                        }
                    };
                    let mut surface = |vertices: [(Vertex, f64); 3], shade: &dyn Fn(f64) -> [u32; 2]| {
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
                    let Some(normal) = normal else {
                        // Shared roof vertices must get the same lighting regardless
                        // of which footprint triangle or tile emitted them.
                        let lit = std::array::from_fn(|i| {
                            let [x, y, _] = tri[i];
                            let n = profile.smooth_normal([x, y], meter);
                            (lifted[i], light.incidence(n))
                        });
                        surface(lit, &|cos| [color(light.diffuse(cos, 0.)); 2]);
                        return;
                    };
                    surface(lifted.map(|p| (p, p[2])), &|elevation| {
                        let above = (elevation - anchor - foot).max(0.);
                        let grad = if wall_side && gradient && height > foot {
                            0.72 + 0.28 * above / (height - foot)
                        } else {
                            1.
                        };
                        let ao = if wall_side && wall_radius > 0. {
                            strength * (1. - above / wall_radius).max(0.)
                        } else {
                            0.
                        };
                        let shade = |ao| color(light.factor(normal, ao).map(|c| c * grad as f32));
                        let full = shade(ao);
                        [if ao > 0. && wall_ao == WallAo::Mixed { shade(0.) } else { full }, full]
                    });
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
                    face(facet, roof, normal, false, &mut rows, &mut effects);
                });
            }
            if foot == height {
                continue;
            }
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
                    if camera.tiled && light.shadow == 0. {
                        continue;
                    }
                    let normal = [dy / len, -dx / len, 0.];
                    profile.edge(p, q, |c, d| {
                        let a = [c[0], c[1], foot];
                        let b = [d[0], d[1], foot];
                        let mut quad = |a, b, c, d| {
                            let start = rows.vertices.len();
                            face([a, b, d], wall, Some(normal), true, &mut rows, &mut effects);
                            face([a, d, c], wall, Some(normal), true, &mut rows, &mut effects);
                            rows.pack_wall(start);
                        };
                        // Add a horizontal break so AO fades over meters, not the entire facade.
                        if strength > 0. && wall_radius > 0. && foot + wall_radius < c[2].max(d[2]) {
                            let at = |[x, y, h]: Vertex| [x, y, h.min(foot + wall_radius)];
                            quad(a, b, at(c), at(d));
                            quad(at(c), at(d), c, d);
                        } else {
                            quad(a, b, c, d);
                        }
                    });
                }
            }
        }
        if let Some((tf, wire_id, index)) = &mut picks
            && start != rows.vertices.len()
        {
            let mut lo = [f32::INFINITY; 3];
            let mut hi = [f32::NEG_INFINITY; 3];
            for v in extrusion_triangles(&rows.vertices[start..]).flatten() {
                for i in 0..3 {
                    let a = f32::from_bits(v[i]);
                    lo[i] = lo[i].min(a);
                    hi[i] = hi[i].max(a);
                }
            }
            index.push(tf, &features[*f], *wire_id, start..rows.vertices.len(), [lo, hi]);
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
    let Rows { mut vertices, mut occluded } = rows;
    vertices.shrink_to_fit();
    occluded.iter_mut().for_each(Vec::shrink_to_fit);
    mask.shrink_to_fit();
    ExtrusionMesh {
        inputs,
        picks,
        rows: Surface::new(vertices),
        occluded: occluded.map(Rc::new),
        effects: Surface::new(mask),
        contacts,
    }
}
