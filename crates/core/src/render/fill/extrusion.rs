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
    Surface, SurfacePatch, WALL_TAG,
    camera::{Camera, Tilt, tile_meter},
    extrusion_triangles,
};
use crate::query::LayerIndex;
use crate::render::changes::{Changes, Revision};
use std::{ops::Range, sync::Arc};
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

// A tile revision fixes the feature inputs. Host state and paint transitions
// can change on every frame, including frames on an unchanged camera.
fn reusable_styles(old: &ex::style::Layer, layer: &Layer, flat: bool) -> bool {
    use ex::analysis::Dependencies as D;
    let fixed = D::FEATURE_PROPERTIES | D::FEATURE_ID | D::GEOMETRY_TYPE | D::GEOMETRY | D::ZOOM;
    let same = |a: &ex::PropertyValue, b: &ex::PropertyValue| {
        fixed.contains(a.dependencies())
            && (std::ptr::eq(a, b)
                || a.as_literal().zip(b.as_literal()).is_some_and(|(x, y)| x.cache_eq(y))
                || a.as_expression().zip(b.as_expression()).is_some_and(|(x, y)| std::ptr::eq(x, y)))
    };
    [
        Paint::FillExtrusionOpacity,
        Paint::FillExtrusionHeight,
        Paint::FillExtrusionBase,
        Paint::FillExtrusionColor,
        Paint::FillExtrusionRoofColor,
        Paint::FillExtrusionRoofHeight,
    ]
    .into_iter()
    .all(|k| {
        (flat && k == Paint::FillExtrusionRoofHeight)
            || (old.paint_properties().is_set(k) == layer.paint_properties().is_set(k)
                && same(old.paint(k), layer.paint(k)))
    }) && {
        // A direction edit can recompile an unchanged shape expression.
        // All other layout edits invalidate the bucket (sync_affected_layers).
        // Rounding is evaluated separately and has its own bucket revision.
        let shape = Layout::FillExtrusionRoofShape;
        let direction = Layout::FillExtrusionRoofDirection;
        fixed.contains(layer.layout(shape).dependencies())
            && (flat
                || (old.layout_properties().is_set(direction) == layer.layout_properties().is_set(direction)
                    && same(old.layout(direction), layer.layout(direction))))
    }
}

#[derive(Clone, Default)]
struct Styles {
    rows: Rc<Vec<Style>>,
    flat: usize,
}

impl Styles {
    fn new(rows: Vec<Style>) -> Self {
        Self { flat: rows.iter().filter(|s| s.shape == RoofShape::Flat).count(), rows: Rc::new(rows) }
    }

    fn evaluate(count: usize, changed: Option<(Self, &[usize])>, evaluate: impl Fn(usize) -> Option<Style>) -> Self {
        let Some((mut old, groups)) = changed else {
            return Self::new((0..count).filter_map(evaluate).collect());
        };
        if groups.is_empty() {
            return old;
        }
        // Keep the flat count so we needn't scan for the last rounded roof.
        // Groups are sorted. If some become hidden or visible, merge once
        // instead of shifting all later rows for each insertion or removal.
        let rows = Rc::make_mut(&mut old.rows);
        let mut merged = None;
        let mut start = 0;
        for &group in groups {
            let slot = rows.partition_point(|s| s.group < group);
            let visible = rows.get(slot).is_some_and(|s| s.group == group);
            let next = evaluate(group);
            old.flat -= usize::from(visible && rows[slot].shape == RoofShape::Flat);
            old.flat += usize::from(next.as_ref().is_some_and(|s| s.shape == RoofShape::Flat));
            if visible != next.is_some() {
                let dst = merged.get_or_insert_with(|| Vec::with_capacity(count));
                dst.extend_from_slice(&rows[start..slot]);
                dst.extend(next);
                start = slot + usize::from(visible);
            } else if let Some(style) = next {
                rows[slot] = style;
            }
        }
        if let Some(mut merged) = merged {
            merged.extend_from_slice(&rows[start..]);
            *rows = merged;
        }
        old
    }
}

impl PartialEq for Styles {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.rows, &other.rows) || self.rows == other.rows
    }
}

#[derive(Clone, Copy, PartialEq)]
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

#[derive(Clone, PartialEq)]
struct TileInput {
    tile: RenderTile,
    revision: Revision,
    rounded: Option<Revision>,
    styles: Styles,
}

#[derive(Clone, PartialEq)]
struct Inputs {
    light: ExtrusionLight,
    gradient: bool,
    wall_ao: f64,
    wall_radius: f64,
    contacts: bool,
    tile: TileInput,
}

#[derive(Clone)]
struct Pick {
    feature: usize,
    range: Range<usize>,
    shadows: Range<usize>,
    contacts: Range<usize>,
    extent: [[f32; 3]; 2],
}

pub(crate) struct ExtrusionMesh {
    inputs: Inputs,
    evaluated: Option<(ex::style::Layer, f64)>,
    picks: Vec<Pick>,
    pub(crate) rows: Surface,
    pub(crate) effects: Surface,
    pub(crate) contacts: usize,
}

#[cfg(test)]
impl ExtrusionMesh {
    pub(crate) fn metadata_buffers(&self) -> [*const (); 2] {
        [self.picks.as_ptr().cast(), self.inputs.tile.styles.rows.as_ptr().cast()]
    }
}

type TileMesh = (RenderTile, Tilt, Rc<ExtrusionMesh>, [Option<SurfacePatch>; 2]);

// A mesh belongs to a tile. Depth ties and the order of returned features
// span tiles, so the projected index still belongs to the whole layer.
pub(crate) struct BuildingHits {
    views: Vec<(RenderTile, Tilt)>,
    bounds: [usize; 4],
    layer: Arc<LayerIndex>,
    changed: Vec<(usize, usize)>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn gpu_extrusions(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    bounds: [usize; 4],
    camera: &Camera,
    previous_ground: Option<&Camera>,
    light: &ExtrusionLight,
    mut previous: impl FnMut(&RenderTile) -> Option<Rc<ExtrusionMesh>>,
    saved: Option<BuildingHits>,
    index: Option<&mut FeatureIndex>,
) -> Result<(Vec<TileMesh>, [f64; 2], Option<BuildingHits>), Error> {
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
    let contacts = ground_ao > 0. && ground_radius > 0.;
    let mut shaper = super::gpu::Shaper::default();
    let mut scenes = Vec::with_capacity(tiles.len());
    let mut buckets = Vec::with_capacity(tiles.len());
    let mut changed = Vec::new();
    let mut stable = !camera.tiled;
    let settled = !ctx.has_paint_transition(layer.index);
    for (i, tf) in tiles.iter().enumerate() {
        let bucket = fill_bucket_for_tile(layer, ctx, tf, None);
        let mut old = previous(&tf.tile).filter(|_| !camera.tiled);
        let dirty = old.as_ref().and_then(|mesh| {
            let (spec, zoom) = mesh.evaluated.as_ref()?;
            let styles = &mesh.inputs.tile.styles;
            if !settled || *zoom != t.zoom || !reusable_styles(spec, layer, styles.flat == styles.rows.len()) {
                return None;
            }
            changes(&bucket, mesh.inputs.tile.revision)
        });
        let prior = old.as_mut().zip(dirty.as_ref()).map(|(old, groups)| {
            // A changed revision precludes whole-mesh reuse. Only take the
            // exclusive tables: presented frames keep their surfaces intact.
            let styles = if !groups.is_empty()
                && let Some(mesh) = Rc::get_mut(old)
            {
                std::mem::take(&mut mesh.inputs.tile.styles)
            } else {
                old.inputs.tile.styles.clone()
            };
            (styles, groups.as_slice())
        });
        let styles = Styles::evaluate(bucket.groups.len(), prior, |group| {
            let (f, _) = &bucket.groups[group];
            let feature = &bucket.features[*f];
            if feature.ty != GeomType::Polygon {
                return None;
            }
            let paint = |key| ctx.paint(layer, key, Some(feature), &tf.tile);
            let layout = |key| ctx.layout(layer, key, Some(feature), &tf.tile);
            let height = num(&paint(Paint::FillExtrusionHeight)).max(0.);
            let base = num(&paint(Paint::FillExtrusionBase)).clamp(0., height);
            let opacity = num(&paint(Paint::FillExtrusionOpacity)).clamp(0., 1.);
            if !height.is_finite() || opacity == 0. {
                return None;
            }
            let shape = layout(Layout::FillExtrusionRoofShape);
            let shape = RoofShape::parse(shape.as_str());
            let direction =
                (shape != RoofShape::Flat && has_dir).then(|| num(&layout(Layout::FillExtrusionRoofDirection)));
            let rise =
                (shape != RoofShape::Flat && has_rise).then(|| num(&paint(Paint::FillExtrusionRoofHeight)).max(0.));
            let alpha = opacity as f32;
            let tint = |paint: &ex::Value| {
                let [r, g, b, a] = super::super::color(paint, 1.);
                [r, g, b].map(|c| if a > 0. { c * alpha / a } else { 0. })
            };
            let wall = tint(&paint(Paint::FillExtrusionColor));
            let roof = if roof_color { tint(&paint(Paint::FillExtrusionRoofColor)) } else { wall };
            Some(Style { group, height, base, opacity, wall, roof, shape, direction, rise })
        });
        let rounded =
            rounding.filter(|_| styles.flat > 0).map(|radius| fill_bucket_for_tile(layer, ctx, tf, Some(radius)));
        let tile = TileInput {
            tile: tf.tile,
            revision: bucket.edits.log.now(),
            rounded: rounded.as_ref().map(|b| b.edits.log.now()),
            styles,
        };
        let inputs = Inputs { light, gradient, wall_ao, wall_radius, contacts, tile };
        let translate = ctx.translate(layer, "fill-extrusion", &tf.tile);
        let tilt = camera.tilt(&tf.tile, translate);
        let mut patches = [None, None];
        let same_inputs = old.as_ref().is_some_and(|m| m.inputs == inputs);
        let dirty = match (same_inputs, previous_ground) {
            (true, None) => Some(Vec::new()),
            (true, Some(before)) => changed_foundations(&inputs.tile, &bucket, rounded.as_deref(), before, camera),
            // A simultaneous footprint or paint edit can move the foundation.
            (false, Some(_)) => None,
            (false, None) => dirty,
        };
        let mesh = if let Some(old) = old.as_ref().filter(|_| same_inputs && dirty.as_ref().is_some_and(Vec::is_empty))
        {
            Rc::clone(old)
        } else {
            let to_world = ctx.tile_to_world(&tf.tile);
            let mut build = |inputs| {
                let world = |p| {
                    let [x, y] = to_world(p);
                    [x + translate[0], y + translate[1]]
                };
                build_mesh(inputs, (&bucket, rounded.as_ref()), camera, world, &mut shaper)
            };
            let mut mesh = if let Some(old) = &mut old
                && let Some(groups) = dirty
                && let Some((mesh, updates, slots)) = patch_mesh(old, &inputs, rounded.as_deref(), groups, &mut build)
            {
                changed.extend(slots.into_iter().map(|slot| (i, slot)));
                patches = updates.map(Some);
                mesh
            } else {
                stable = false;
                build(inputs)
            };
            mesh.evaluated = settled.then(|| (layer.spec.clone(), t.zoom));
            Rc::new(mesh)
        };
        scenes.push((tf.tile, tilt, mesh, patches));
        buckets.push(bucket);
    }

    let hits = index.map(|idx| {
        let views: Vec<_> = scenes.iter().map(|(tile, tilt, ..)| (*tile, *tilt)).collect();
        let mut saved =
            saved.filter(|s| stable && s.bounds == bounds && s.views == views && s.layer.matches_layer(layer));
        if changed.is_empty()
            && let Some(saved) = saved.take()
        {
            idx.set_clip(bounds);
            idx.push_layer(Arc::clone(&saved.layer));
            return saved;
        }
        let base = saved.and_then(|saved| {
            changed.extend(saved.changed);
            changed.sort_unstable();
            changed.dedup();
            if changed.len() > crate::retained::MAX_QUERY_DELTA {
                return None;
            }
            let order = tiles.iter().map(|tf| tf.tile).collect::<Vec<_>>();
            let (base, _) = saved.layer.delta_base(&order)?;
            Some((base, order))
        });
        let add = |idx: &mut FeatureIndex, i: usize, pick: &Pick| {
            if pick.range.is_empty() {
                return;
            }
            let (_, tilt, mesh, _) = &scenes[i];
            idx.extrusion(&mesh.rows, pick.range.clone(), pick.extent, (!camera.tiled).then_some(*tilt));
            idx.finish_feature(&tiles[i], &buckets[i].features[pick.feature]);
        };
        if let Some((base, order)) = base {
            let replaced = changed
                .iter()
                .map(|&(i, slot)| {
                    let p = &scenes[i].2.picks[slot];
                    (tiles[i].tile, buckets[i].features[p.feature].index)
                })
                .collect();
            idx.begin_delta_layer(layer, bounds, base, order, replaced);
            for &(i, slot) in &changed {
                add(idx, i, &scenes[i].2.picks[slot]);
            }
        } else {
            changed.clear();
            idx.begin_layer(layer, bounds);
            for (i, (_, _, mesh, _)) in scenes.iter().enumerate() {
                for p in &mesh.picks {
                    add(idx, i, p);
                }
            }
        }
        BuildingHits { views, bounds, layer: idx.finish_layer().unwrap(), changed }
    });
    Ok((scenes, [ground_ao, ground_radius], hits))
}

fn outside_tile(polygon: &FillPolygon) -> bool {
    let [x0, y0, x1, y1] = polygon.bounds.map(f64::from);
    x1 < 0. || y1 < 0. || x0 > EXTENT || y0 > EXTENT
}

// The surface depends on the sampled extrema, not on the rest of the
// elevation grid. Stop comparing early when many buildings move together.
fn changed_foundations(
    tile: &TileInput,
    plain: &FillBucket,
    rounded: Option<&FillBucket>,
    before: &Camera,
    after: &Camera,
) -> Option<Vec<usize>> {
    let mut changed = Vec::new();
    let mut visible = 0;
    for style in tile.styles.rows.iter() {
        let bucket = if style.shape == RoofShape::Flat { rounded.unwrap_or(plain) } else { plain };
        let polygons = &bucket.polygons[bucket.groups[style.group].1.clone()];
        let mut polygons = polygons.iter().filter(|p| !outside_tile(p)).peekable();
        visible += usize::from(polygons.peek().is_some());
        for polygon in polygons {
            let points = &bucket.points[polygon.points.clone()];
            if before.foundation(points, &tile.tile) != after.foundation(points, &tile.tile) {
                changed.push(style.group);
                if changed.len() > 32 {
                    return None;
                }
                break;
            }
        }
    }
    // Many per-building ranges defeat the tile's batched uploads.
    (changed.len() * 2 <= visible).then_some(changed)
}

fn changes(bucket: &FillBucket, revision: Revision) -> Option<Vec<usize>> {
    match bucket.edits.log.since(revision) {
        Changes::Rebuilt => None,
        Changes::Updated(groups) => Some(groups),
        Changes::Unchanged => Some(Vec::new()),
    }
}

// Each visible style owns one slot, including buffered copies clipped to
// zero rows. Check every stream before modifying any old table.
fn patch_mesh(
    old: &mut Rc<ExtrusionMesh>,
    inputs: &Inputs,
    rounded: Option<&FillBucket>,
    mut dirty: Vec<usize>,
    build: &mut impl FnMut(Inputs) -> ExtrusionMesh,
) -> Option<(ExtrusionMesh, [SurfacePatch; 2], Vec<usize>)> {
    let prior = &old.inputs;
    if prior.light != inputs.light
        || prior.gradient != inputs.gradient
        || prior.wall_ao != inputs.wall_ao
        || prior.wall_radius != inputs.wall_radius
        || prior.contacts != inputs.contacts
        || old.picks.len() != inputs.tile.styles.rows.len()
    {
        return None;
    }
    match (prior.tile.rounded, rounded) {
        (None, None) => {}
        (Some(revision), Some(b)) => {
            dirty.extend(changes(b, revision)?);
            dirty.sort_unstable();
            dirty.dedup();
        }
        _ => return None,
    }
    if dirty.is_empty() || dirty.len() > old.picks.len() {
        return None;
    }
    let styles = &inputs.tile.styles.rows;
    let slots = dirty
        .into_iter()
        .map(|group| styles.binary_search_by_key(&group, |s| s.group).ok())
        .collect::<Option<Vec<_>>>()?;
    let mut subset = inputs.clone();
    subset.tile.styles = Styles::new(slots.iter().map(|&slot| styles[slot]).collect());
    let mut part = build(subset);
    for (&slot, p) in slots.iter().zip(&part.picks) {
        let prev = &old.picks[slot];
        if prev.feature != p.feature
            || prev.range.len() != p.range.len()
            || prev.shadows.len() != p.shadows.len()
            || prev.contacts.len() != p.contacts.len()
        {
            return None;
        }
    }
    let mut picks = match Rc::get_mut(old) {
        Some(mesh) => std::mem::take(&mut mesh.picks),
        None => old.picks.clone(),
    };
    let mut rows = old.rows.as_ref().clone();
    let mut effects = old.effects.as_ref().clone();
    let mut faces = SurfacePatch::new(&old.rows);
    let mut mask = SurfacePatch::new(&old.effects);
    for (&slot, p) in slots.iter().zip(part.picks) {
        let dest = &mut picks[slot];
        dest.extent = p.extent;
        rows.replace(&dest.range, part.rows.section(&p.range));
        faces.ranges.push(dest.range.clone());
        for (to, from) in [(&dest.shadows, p.shadows), (&dest.contacts, p.contacts)] {
            effects.replace(to, part.effects.section(&from));
            mask.ranges.push(to.clone());
        }
    }
    part.inputs = inputs.clone();
    part.picks = picks;
    part.rows = rows.finish();
    part.effects = effects.finish();
    part.contacts = old.contacts;
    Some((part, [faces, mask], slots))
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

fn rgba(rgb: [f32; 3], [lr, lg, lb]: [f32; 3], alpha: f32) -> u32 {
    let rgba = [rgb[0] * lr, rgb[1] * lg, rgb[2] * lb, alpha].map(|v| (v.clamp(0., 1.) * 255.).round() as u8);
    u32::from_le_bytes(rgba)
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
    for &Style { group, height, base, opacity, wall, roof, shape, direction, rise } in inputs.tile.styles.rows.iter() {
        let bucket = if shape == RoofShape::Flat { rounded.unwrap_or(bucket) } else { bucket };
        let (f, polys) = &bucket.groups[group];
        let alpha = opacity as f32;
        let start = rows.len();
        let shadow_start = effects.shadows.len();
        let contact_start = effects.contacts.len();
        for polygon in &bucket.polygons[polys.clone()] {
            // Buffered copies in adjacent tiles have no surface here. In
            // particular, do not upload their contact bands a second time.
            if outside_tile(polygon) {
                continue;
            }
            let points = &bucket.points[polygon.points.clone()];
            let lens = &bucket.ring_lens[polygon.ring_lens.clone()];
            let Some(&outer) = lens.first() else { continue };
            let profile = roof::Roof::new(shape, &points[..outer], direction, rise, height, base, 1. / meter);
            let (low, anchor) = camera.foundation(points, tile);
            let foot = if base == 0. && height > 0. { low - anchor } else { base };
            let wall_shade = |normal, elevation: f64| {
                let above = (elevation - anchor - foot).max(0.);
                let grad = if gradient && height > foot { 0.72 + 0.28 * above / (height - foot) } else { 1. };
                let ao = if wall_radius > 0. { wall_ao * (1. - above / wall_radius).max(0.) } else { 0. };
                light.factor(normal, ao).map(|c| c * grad as f32)
            };
            let face = |tri: [Vertex; 3],
                        rgb: [f32; 3],
                        normal: Option<Vertex>,
                        wall_side: bool,
                        rows: &mut Vec<[u32; 4]>,
                        effects: &mut Effects| {
                let mut emit = |tri: [Vertex; 3]| {
                    if light.shadow > 0. && height > 0. {
                        effects.cast(tri, opacity);
                    }
                    if wall_side && camera.tiled {
                        return;
                    }
                    let lifted = tri.map(|[x, y, h]| [x, y, anchor + h]);
                    let mut write = |[x, y, z]: [f32; 3], shade| {
                        rows.push([x.to_bits(), y.to_bits(), z.to_bits(), rgba(rgb, shade, alpha)]);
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
                    let Some(normal) = normal else {
                        // Shared roof vertices must get the same lighting regardless
                        // of which footprint triangle or tile emitted them.
                        let lit = std::array::from_fn(|i| {
                            let [x, y, _] = tri[i];
                            let n = profile.smooth_normal([x, y], meter);
                            (lifted[i], light.incidence(n))
                        });
                        surface(lit, &|cos| light.diffuse(cos, 0.));
                        return;
                    };
                    surface(lifted.map(|p| (p, p[2])), &|elevation| {
                        if wall_side { wall_shade(normal, elevation) } else { light.factor(normal, 0.) }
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
            // A flat, uncut roof shares one color and height across the
            // entire triangulation, including the rounded corners.
            if shape == RoofShape::Flat
                && !camera.tiled
                && points.as_flattened().iter().all(|v| (0.0..=EXTENT).contains(v))
            {
                let color = rgba(roof, light.factor([0., 0., 1.], 0.), alpha);
                let z = ((anchor + height) as f32).to_bits();
                let shadow = light.shadow > 0. && height > 0.;
                rows.reserve(tris.len());
                if shadow {
                    effects.shadows.reserve(tris.len());
                }
                for &i in tris {
                    let [x, y] = points[i as usize].map(|v| (v as f32).to_bits());
                    rows.push([x, y, z, color]);
                    if shadow {
                        effects.shadows.push([x, y, (height as f32).to_bits(), alpha.to_bits()]);
                    }
                }
            } else {
                for tri in tris.as_chunks::<3>().0 {
                    profile.triangles([0, 1, 2].map(|i| points[tri[i] as usize]), |facet| {
                        let normal = (!profile.curved()).then(|| roof_normal(facet, meter));
                        face(facet, roof, normal, false, &mut rows, &mut effects);
                    });
                }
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
                    if base == 0. && inputs.contacts {
                        effects.contact(p, q, len, opacity);
                    }
                    if camera.tiled && light.shadow == 0. {
                        continue;
                    }
                    let normal = [dy / len, -dx / len, 0.];
                    profile.edge(p, q, |c, d| {
                        let a = [c[0], c[1], foot];
                        let b = [d[0], d[1], foot];
                        let inside =
                            !camera.tiled && [c[0], c[1], d[0], d[1]].iter().all(|v| (0.0..=EXTENT).contains(v));
                        let mut quad = |a: Vertex, b: Vertex, c: Vertex, d: Vertex| {
                            // An uncut strip with a level bottom always packs. Shade
                            // each distinct elevation once and write the instance
                            // directly, preserving the two shadow triangles in order.
                            if inside && a[2] == b[2] {
                                if light.shadow > 0. && height > 0. {
                                    effects.cast([a, b, d], opacity);
                                    effects.cast([a, d, c], opacity);
                                }
                                let bits = |v: f64| (v as f32).to_bits();
                                let corner = |h| (bits(anchor + h), rgba(wall, wall_shade(normal, anchor + h), alpha));
                                let bottom = corner(a[2]);
                                let right = corner(d[2]);
                                let left = if c[2] == d[2] { right } else { corner(c[2]) };
                                rows.extend([
                                    [bits(a[0]), bits(a[1]), bottom.0, bottom.1],
                                    [bits(d[0]), bits(d[1]), right.0, right.1],
                                    [WALL_TAG, left.0, left.1, 0],
                                ]);
                                return;
                            }
                            let start = rows.len();
                            face([a, b, d], wall, Some(normal), true, &mut rows, &mut effects);
                            face([a, d, c], wall, Some(normal), true, &mut rows, &mut effects);
                            pack_wall(&mut rows, start);
                        };
                        // Add a horizontal break so AO fades over meters, not the entire facade.
                        if wall_ao > 0. && wall_radius > 0. && foot + wall_radius < c[2].max(d[2]) {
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
        // Even a clipped group has a slot, so the next edit can check its ranges.
        let mut lo = [f32::INFINITY; 3];
        let mut hi = [f32::NEG_INFINITY; 3];
        for v in extrusion_triangles(&rows[start..]).flatten() {
            for i in 0..3 {
                let a = f32::from_bits(v[i]);
                lo[i] = lo[i].min(a);
                hi[i] = hi[i].max(a);
            }
        }
        picks.push(Pick {
            feature: *f,
            range: start..rows.len(),
            extent: [lo, hi],
            shadows: shadow_start..effects.shadows.len(),
            contacts: contact_start..effects.contacts.len(),
        });
    }
    for pick in &mut picks {
        pick.contacts.start += effects.shadows.len();
        pick.contacts.end += effects.shadows.len();
    }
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
    ExtrusionMesh {
        inputs,
        evaluated: None,
        picks,
        rows: Surface::new(rows.into()),
        effects: Surface::new(mask.into()),
        contacts,
    }
}
