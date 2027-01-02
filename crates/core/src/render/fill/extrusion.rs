//! Shaped roofs and walls for the WebGPU prototype. Clip before lifting a
//! footprint, so a roof crossing a tile boundary does not get cut in screen space.
mod lighting;
mod on_globe;
mod roof;
use super::*;
use crate::{Error, FeatureIndex, expression::style::Paint};
use ex::{analysis::Dependencies, style::Layout};
use lighting::Effects;
pub(crate) use lighting::ExtrusionLight;
#[cfg(feature = "gpu-prototype")]
pub(crate) use on_globe::GlobeBuildings;
pub(crate) use on_globe::globe_extrusions;

use crate::gpu::{
    Surface, SurfacePatch, WALL_TAG,
    camera::{Camera, GroundChange, TileCamera, tile_meter},
    extrusion_triangles,
};
use crate::query::BuildingTile;
use crate::render::changes::{Changes, Revision};
use crate::render::light::Occlusion;
use crate::sprite::StyleImage;
use std::{ops::Range, sync::Arc};
type Vertex = [f64; 3];

use super::building_paint::BuildingPaint;
use super::buildings::{clip_roof, clip_wall, on_boundary};
#[cfg(feature = "gpu-prototype")]
use crate::render::gpu::Shared;

#[cfg(not(feature = "gpu-prototype"))]
pub(crate) struct Shared<'a>(std::marker::PhantomData<&'a ()>);

#[cfg(not(feature = "gpu-prototype"))]
impl PatternImages for Shared<'_> {
    fn image(&self, _image: &Rc<StyleImage>) -> Image {
        [0; 3]
    }

    fn places(&self, _ctx: &Ctx) -> [u64; 2] {
        [0; 2]
    }

    fn is_full(&self) -> bool {
        false
    }
}

/// Buffers for polygon triangulation.
#[derive(Default)]
pub(super) struct Shaper {
    pub(super) earcut: Option<earcut::Earcut<f64>>,
    pub(super) holes: Vec<u32>,
    pub(super) scratch: Vec<u32>,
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
// The caller compares the images.
fn reusable_styles(old: &ex::style::Layer, layer: &Layer, flat: bool) -> bool {
    use ex::analysis::Dependencies as D;
    let fixed = D::FEATURE_PROPERTIES | D::FEATURE_ID | D::GEOMETRY_TYPE | D::GEOMETRY | D::ZOOM;
    let same = |a: &ex::PropertyValue, b: &ex::PropertyValue, fixed: D| {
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
        Paint::FillExtrusionPattern,
    ]
    .into_iter()
    .all(|k| {
        let fixed = if k == Paint::FillExtrusionPattern { fixed | D::AVAILABLE_IMAGES } else { fixed };
        (flat && k == Paint::FillExtrusionRoofHeight)
            || (old.paint_properties().is_set(k) == layer.paint_properties().is_set(k)
                && same(old.paint(k), layer.paint(k), fixed))
    }) && {
        // A direction edit can recompile an unchanged shape expression.
        // All other layout edits invalidate the bucket (sync_affected_layers).
        // Rounding is evaluated separately and has its own bucket revision.
        let shape = Layout::FillExtrusionRoofShape;
        let direction = Layout::FillExtrusionRoofDirection;
        fixed.contains(layer.layout(shape).dependencies())
            && (flat
                || (old.layout_properties().is_set(direction) == layer.layout_properties().is_set(direction)
                    && same(old.layout(direction), layer.layout(direction), fixed)))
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
    image: Option<Image>,
}

/// The pattern of a building: its place in the sheet, its width + 4096 * its height, and the bits of its pixel ratio.
pub(crate) type Image = [u32; 3];

/// How a tile places its patterns, for the shader.
pub(crate) struct PatternView {
    /// `TilePattern::corner`.
    pub(crate) corner: [f32; 4],
    /// Pattern pixels for each unit of the tile.
    pub(crate) along: f64,
    /// Units of the tile for each meter up a wall, as in `extrusion::Pattern`.
    pub(crate) rise: f64,
}

/// How far around a ring its walls are, as the tile counts it, and those to the left, above, and both.
#[derive(Default)]
struct Around([f64; 4]);

/// The place of a wall in the pattern.
struct Reach {
    ends: [[f64; 2]; 2],
    distances: [f64; 2],
    /// Bits that tell that the pattern goes on from the tile to the left or above.
    first: u32,
}

impl Around {
    /// Like on the CPU and in GL JS, a pattern goes around the ring in whole units, from the second end of each wall
    /// to the first, and a tile leaves out walls along a cut. To have no seam, all tiles with a part of a wall place
    /// its pattern as the first of them does.
    fn wall(&mut self, p: [f64; 2], q: [f64; 2], len: f64) -> Reach {
        let first = usize::from(p[0].min(q[0]) < 0.) | usize::from(p[1].min(q[1]) < 0.) << 1;
        let mut reach = Reach { ends: [p, q], distances: [0.; 2], first: first as u32 };
        for (k, distance) in self.0.iter_mut().enumerate() {
            let there = |p: [f64; 2]| [p[0] + (k & 1) as f64 * EXTENT, p[1] + (k >> 1) as f64 * EXTENT];
            if on_boundary([there(p), there(q)]) {
                continue;
            }
            if *distance + len > 32768. {
                *distance = 0.;
            }
            if k == first {
                reach.distances = [(*distance + len).round(), distance.round()];
            }
            *distance += len;
        }
        reach
    }
}

impl Reach {
    /// How far around the ring a point of the wall is, in halves of a unit.
    fn at(&self, v: [f64; 2]) -> u16 {
        let [p, q] = self.ends;
        let axis = usize::from((q[1] - p[1]).abs() > (q[0] - p[0]).abs());
        let t = ((v[axis] - p[axis]) / (q[axis] - p[axis])).clamp(0., 1.);
        let [from, to] = self.distances;
        (2. * (from + t * (to - from))).round() as u16
    }
}

impl PatternView {
    fn new(ctx: &Ctx, tile: &RenderTile) -> Self {
        let grid = pattern::TilePattern::new(ctx, tile);
        let rise = -((1u64 << tile.canonical.z) as f64) / (512. * 8.);
        Self { corner: grid.corner(), along: grid.tile_ratio, rise }
    }

    /// The same numbers in front of the records of a tile on a globe, which has no room in its uniforms.
    fn records(&self) -> [[u32; 4]; 2] {
        [self.corner.map(f32::to_bits), [(self.along as f32).to_bits(), (self.rise as f32).to_bits(), 0, 0]]
    }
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
    shadows: bool,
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
    /// `Shared::places`, if the layer has a pattern.
    places: std::cell::Cell<Option<[u64; 2]>>,
    picks: Vec<Pick>,
    query: Option<Arc<BuildingTile>>,
    pub(crate) rows: Surface,
    pub(crate) effects: Surface,
    /// One record for each three rows of a layer with a pattern: its `Image`, and how far along the ring the two
    /// ends of a wall are, in halves of a unit. Bits 24 and 25 of the size tell that the pattern of a wall goes
    /// on from the tile to the left or above.
    pub(crate) patterns: Surface,
    pub(crate) contacts: usize,
}

#[cfg(all(test, feature = "gpu-prototype"))]
impl ExtrusionMesh {
    pub(crate) fn metadata_buffers(&self) -> [*const (); 2] {
        [self.picks.as_ptr().cast(), self.inputs.tile.styles.rows.as_ptr().cast()]
    }
}

#[cfg_attr(not(feature = "gpu-prototype"), allow(dead_code))]
pub(crate) struct TileMesh {
    pub(crate) tile: RenderTile,
    pub(crate) tilt: TileCamera,
    /// Whether the vertices are output pixels, which last for one frame, and not units of the tile.
    pub(crate) pixels: bool,
    pub(crate) mesh: Rc<ExtrusionMesh>,
    /// What changed in the rows, the effects and the patterns.
    pub(crate) patches: [Option<SurfacePatch>; 3],
    pub(crate) pattern: Option<PatternView>,
}

/// The image of a building in a layer with a pattern.
fn image_of<'a>(
    layer: &Layer,
    ctx: &Ctx<'a>,
    tf: &TileFeatures,
    feature: &BucketFeature,
) -> Option<&'a Rc<StyleImage>> {
    let pattern = layer.paint(Paint::FillExtrusionPattern);
    let name = ctx.eval_paint(layer, pattern, Some(feature), &tf.tile, ctx.transform.zoom.floor());
    let image = ctx.images.get(pattern::image_name(&name)?)?;
    (image.w > 0 && image.h > 0).then_some(image)
}

/// Takes the images of a layer with a pattern.
pub(crate) trait PatternImages {
    fn image(&self, image: &Rc<StyleImage>) -> Image;
    /// Differs if an image from before may have another place.
    fn places(&self, ctx: &Ctx) -> [u64; 2];
    fn is_full(&self) -> bool;
}

#[cfg(feature = "gpu-prototype")]
impl PatternImages for Shared<'_> {
    fn image(&self, image: &Rc<StyleImage>) -> Image {
        let [at, size, ratio, _] = self.sprite(image, 1.);
        [at as u32, size as u32, ratio.abs().to_bits()]
    }

    fn places(&self, ctx: &Ctx) -> [u64; 2] {
        Shared::places(self, ctx)
    }

    fn is_full(&self) -> bool {
        Shared::is_full(self)
    }
}

/// The software renderer reads the images themselves. The place of one is its position here.
#[derive(Default)]
pub(crate) struct ImageList(pub(crate) std::cell::RefCell<Vec<Rc<StyleImage>>>);

impl PatternImages for ImageList {
    fn image(&self, image: &Rc<StyleImage>) -> Image {
        let mut list = self.0.borrow_mut();
        let at = list.iter().position(|other| Rc::ptr_eq(other, image)).unwrap_or_else(|| {
            list.push(image.clone());
            list.len() - 1
        });
        [at as u32, 0, 0]
    }

    /// The software renderer keeps no meshes.
    fn places(&self, _: &Ctx) -> [u64; 2] {
        [0; 2]
    }

    fn is_full(&self) -> bool {
        false
    }
}

/// `None` if the building does not show.
/// `images` takes the images of a layer with a pattern.
fn style_of(
    buildings: &BuildingPaint<[f32; 3]>,
    layer: &Layer,
    ctx: &Ctx,
    tf: &TileFeatures,
    bucket: &FillBucket,
    group: usize,
    images: Option<&dyn PatternImages>,
) -> Option<Style> {
    let has_rise = layer.paint_properties().is_set(Paint::FillExtrusionRoofHeight);
    let has_dir = layer.layout_properties().is_set(Layout::FillExtrusionRoofDirection);
    let (f, _) = &bucket.groups[group];
    let feature = &bucket.features[*f];
    if feature.ty != GeomType::Polygon {
        return None;
    }
    let paint = |key| ctx.paint(layer, key, Some(feature), &tf.tile);
    let layout = |key| ctx.layout(layer, key, Some(feature), &tf.tile);
    let opacity = buildings.opacity.unwrap_or_else(|| building_paint::opacity(&paint(Paint::FillExtrusionOpacity)));
    if opacity == 0. {
        return None;
    }
    let height = buildings.height(paint)?;
    let image = match images {
        // Like on the CPU, a building without its image is not there.
        Some(images) => Some(images.image(image_of(layer, ctx, tf, feature)?)),
        None => None,
    };
    let shape = layout(Layout::FillExtrusionRoofShape);
    let shape = RoofShape::parse(shape.as_str());
    let direction =
        (shape != RoofShape::Flat && has_dir).then(|| layout(Layout::FillExtrusionRoofDirection).as_f64()).flatten();
    let rise = (shape != RoofShape::Flat && has_rise)
        .then(|| paint(Paint::FillExtrusionRoofHeight).as_f64())
        .flatten()
        .map(|v| v.max(0.));
    let (base, wall, roof) = buildings.surfaces(height, paint);
    Some(Style { group, height, base, opacity, wall, roof, shape, direction, rise, image })
}

#[expect(clippy::too_many_arguments)]
pub(crate) fn gpu_extrusions(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    bounds: [usize; 4],
    camera: &Camera,
    previous_ground: Option<&GroundChange>,
    light: &ExtrusionLight,
    reuse_styles: bool,
    images: &dyn PatternImages,
    mut previous: impl FnMut(&RenderTile) -> Option<Rc<ExtrusionMesh>>,
    mut index: Option<&mut FeatureIndex>,
) -> Result<(Vec<TileMesh>, [f64; 2], [f64; 3]), Error> {
    let t = ctx.transform;
    let unsupported = |what: &str| Error::Unsupported(format!("GPU prototype: {what} in {}", layer.id()));
    if t.identity {
        return Err(unsupported("extrusions outside Mercator"));
    }
    let patterned = layer.paint_properties().is_set(Paint::FillExtrusionPattern);
    if patterned && camera.screen_space() {
        return Err(unsupported("extrusion pattern"));
    }
    let images = patterned.then_some(images);
    let places = images.map(|images| images.places(ctx));

    let gradient = ctx.paint(layer, Paint::FillExtrusionVerticalGradient, None, &dummy_tile()).is_truthy();
    let walls = Occlusion::walls(layer, ctx);
    let ground = Occlusion::ground(layer, ctx);
    let rounding = layer
        .layout_properties()
        .is_set(Layout::FillExtrusionRoundedCornerDistance)
        .then(|| layer.layout(Layout::FillExtrusionRoundedCornerDistance));
    let shadows = light.shadow > 0.;
    let wall_style = [walls.intensity, walls.radius, f64::from(gradient)];
    let contacts = ground.intensity > 0. && ground.radius > 0.;
    if t.is_projected() && (shadows || contacts) {
        return Err(unsupported("projected extrusion shadows or ground occlusion"));
    }
    // The frame tracks zoom, bearing and state. A bucket revision covers feature
    // inputs, and the tile key includes the overscaled zoom used for layout.
    let untracked = Dependencies::SUPPORTED_SCRIPT | Dependencies::DISTANCE_FROM_CAMERA | Dependencies::PITCH;
    // `places` tracks the images of a pattern.
    let pattern = layer.paint(Paint::FillExtrusionPattern);
    let untracked_by =
        |p| if std::ptr::eq(p, pattern) { untracked } else { untracked | Dependencies::AVAILABLE_IMAGES };
    let reuse_styles = reuse_styles
        && !layer
            .layout_properties()
            .values()
            .chain(layer.paint_properties().values())
            .any(|p| p.dependencies().intersects(untracked_by(p)));
    let mut shaper = Shaper::default();
    let mut scenes = Vec::with_capacity(tiles.len());
    if let Some(idx) = &mut index {
        idx.begin_layer(layer, bounds);
    }
    let queries = index.is_some();
    let settled = !ctx.has_paint_transition(layer.index);
    let bends = !camera.tiled && t.warp().is_some_and(|warp| warp.shows_plain_tiles());
    // A pan can reuse every tile's styles without evaluating any paint.
    let buildings = std::cell::LazyCell::new(|| BuildingPaint::new(layer, ctx));
    for tf in tiles {
        let bucket = fill_bucket_for_tile(layer, ctx, tf, None);
        let translate = ctx.translate(layer, "fill-extrusion", &tf.tile);
        let bend = (bends && translate == [0.; 2]).then(|| ctx.bend(&tf.tile, false)).flatten();
        let pixels = camera.screen_space() && bend.is_none();
        let mut old = previous(&tf.tile).filter(|mesh| !pixels && mesh.query.is_some() == queries);
        let dirty = old.as_ref().filter(|mesh| mesh.places.get() == places).and_then(|mesh| {
            // State-dependent expressions can be reused across a pan, but
            // a new bucket revision requires checking their dependencies.
            if reuse_styles && mesh.inputs.tile.revision == bucket.edits.log.now() {
                return Some(Vec::new());
            }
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
            style_of(buildings.as_ref()?, layer, ctx, tf, &bucket, group, images)
        });
        if images.is_some_and(|images| images.is_full()) {
            return Err(unsupported("too many patterns"));
        }
        let rounded =
            rounding.filter(|_| styles.flat > 0).map(|radius| fill_bucket_for_tile(layer, ctx, tf, Some(radius)));
        let tile = TileInput {
            tile: tf.tile,
            revision: bucket.edits.log.now(),
            rounded: rounded.as_ref().map(|b| b.edits.log.now()),
            styles,
        };
        let inputs = Inputs { shadows, contacts, tile };
        let tilt = bend.map_or_else(|| camera.tilt(&tf.tile, translate), |quad| camera.bent(&tf.tile, &quad));
        let mut patches = [None, None, None];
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
                build_mesh(
                    inputs,
                    (light, wall_style),
                    (&bucket, rounded.as_ref()),
                    (camera, pixels),
                    world,
                    &mut shaper,
                )
            };
            let wire_id = layer.source_layer().is_some();
            let record =
                |p: &Pick| (!p.range.is_empty()).then(|| (&bucket.features[p.feature], p.range.clone(), p.extent));
            let mut mesh = if let Some(old) = &mut old
                && let Some(groups) = dirty
                && let Some((mesh, updates, slots)) = patch_mesh(old, &inputs, rounded.as_deref(), groups, &mut build)
            {
                let mut mesh = mesh;
                if let Some(query) = &old.query {
                    let edits = slots.into_iter().filter_map(|slot| record(&mesh.picks[slot]));
                    mesh.query = query.patched(tf, wire_id, edits).map(Arc::new);
                }
                patches = updates.map(Some);
                mesh
            } else {
                build(inputs)
            };
            if queries && mesh.query.is_none() {
                mesh.query = Some(Arc::new(BuildingTile::new(tf, wire_id, mesh.picks.iter().filter_map(record))));
            }
            mesh.evaluated = settled.then(|| (layer.spec.clone(), t.zoom));
            Rc::new(mesh)
        };
        mesh.places.set(places);
        if let (Some(idx), Some(query)) = (&mut index, &mesh.query) {
            idx.buildings(&mesh.rows, query, (!pixels).then_some(tilt));
        }
        let pattern = patterned.then(|| PatternView::new(ctx, &tf.tile));
        scenes.push(TileMesh { tile: tf.tile, tilt, pixels, mesh, patches, pattern });
    }
    Ok((scenes, [ground.intensity, ground.radius], wall_style))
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
    before: &GroundChange,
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
            if before.moved(&tile.tile, polygon.bounds, points, after) {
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
) -> Option<(ExtrusionMesh, [SurfacePatch; 3], Vec<usize>)> {
    let prior = &old.inputs;
    if prior.shadows != inputs.shadows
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
    let mut patterns = old.patterns.as_ref().clone();
    let mut textures = SurfacePatch::new(&old.patterns);
    for (&slot, p) in slots.iter().zip(part.picks) {
        let dest = &mut picks[slot];
        dest.extent = p.extent;
        rows.replace(&dest.range, part.rows.section(&p.range));
        faces.ranges.push(dest.range.clone());
        if !patterns.is_empty() {
            let [to, from] = [&dest.range, &p.range].map(|r| r.start / 3..r.end / 3);
            patterns.replace(&to, part.patterns.section(&from));
            textures.ranges.push(to);
        }
        for (to, from) in [(&dest.shadows, p.shadows), (&dest.contacts, p.contacts)] {
            effects.replace(to, part.effects.section(&from));
            mask.ranges.push(to.clone());
        }
    }
    part.inputs = inputs.clone();
    part.picks = picks;
    part.rows = rows.finish();
    part.effects = effects.finish();
    part.patterns = patterns.finish();
    part.contacts = old.contacts;
    Some((part, [faces, mask, textures], slots))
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

fn build_mesh(
    inputs: Inputs,
    (light, wall_style): (&ExtrusionLight, [f64; 3]),
    (bucket, rounded): (&Rc<FillBucket>, Option<&Rc<FillBucket>>),
    (camera, pixels): (&Camera, bool),
    to_world: impl Fn([f64; 2]) -> [f64; 2],
    shaper: &mut Shaper,
) -> ExtrusionMesh {
    let screen_vertex = |[x, y, z]: [f32; 3], rgb: [f32; 3], alpha: f32| {
        [x.to_bits(), y.to_bits(), z.to_bits(), pack_rgba(rgb.map(|v| v * alpha), alpha)]
    };
    let tile = &inputs.tile.tile;
    let meter = tile_meter(tile);
    let Inputs { shadows, contacts, .. } = inputs;
    let mut effects = Effects::default();
    let mut rows = Vec::new();
    let mut patterns = Vec::new();
    let mut picks = Vec::new();
    for &Style { group, height, base, opacity, wall, roof, shape, direction, rise, image } in
        inputs.tile.styles.rows.iter()
    {
        let bucket = if shape == RoofShape::Flat { rounded.unwrap_or(bucket) } else { bucket };
        let (f, polys) = &bucket.groups[group];
        let alpha = opacity as f32;
        let wall_rgba = pack_rgba(wall, alpha);
        let roof_rgba = pack_rgba(roof, alpha);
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
            let roof_face =
                |tri: [Vertex; 3], normal: Option<Vertex>, rows: &mut Vec<[u32; 4]>, effects: &mut Effects| {
                    let mut emit = |tri: [Vertex; 3]| {
                        if shadows && height > 0. {
                            effects.cast(tri, opacity);
                        }
                        let lifted = tri.map(|[x, y, h]| [x, y, anchor + h]);
                        if pixels {
                            let mut write = |pos, cos| rows.push(screen_vertex(pos, light.roof(roof, cos), alpha));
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
                                    camera.clip_triangle(lit, &mut write);
                                }
                                Some(n) => {
                                    let cos = light.incidence(n);
                                    let verts = lifted.map(|p| (world(p), 0.));
                                    camera.clip_triangle(verts, |p, _| write(p, cos));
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
                        clip_roof(&tri, [true; 4], emit);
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
            if shape == RoofShape::Flat && !pixels && points.as_flattened().iter().all(|v| (0.0..=EXTENT).contains(v)) {
                let (lo, hi) = pack_planar_normal([0., 0., 1.]);
                let z = ((anchor + height) as f32).to_bits();
                let shadow = shadows && height > 0.;
                rows.reserve(tris.len());
                if shadow {
                    effects.shadows.reserve(tris.len());
                }
                for &[a, b, c] in tris.as_chunks::<3>().0 {
                    // Turned like the walls, so that the outside of a building tells its far side.
                    let [p, q, r] = [a, b, c].map(|i| points[i as usize]);
                    let up = (q[0] - p[0]) * (r[1] - p[1]) >= (q[1] - p[1]) * (r[0] - p[0]);
                    let tri = if up { [a, b, c] } else { [a, c, b] };
                    for (&i, word) in tri.iter().zip([roof_rgba, lo, hi]) {
                        let [x, y] = points[i as usize].map(|v| (v as f32).to_bits());
                        rows.push([x, y, z, word]);
                        if shadow {
                            effects.shadows.push([x, y, (height as f32).to_bits(), alpha.to_bits()]);
                        }
                    }
                }
            } else {
                for tri in tris.as_chunks::<3>().0 {
                    profile.triangles([0, 1, 2].map(|i| points[tri[i] as usize]), |[a, b, c]| {
                        // Turned like the walls, so that the outside of a building tells its far side.
                        let up = (b[0] - a[0]) * (c[1] - a[1]) >= (b[1] - a[1]) * (c[0] - a[0]);
                        let facet = if up { [a, b, c] } else { [a, c, b] };
                        let normal = (!profile.curved()).then(|| roof_normal(facet, meter));
                        roof_face(facet, normal, &mut rows, &mut effects);
                    });
                }
            }
            if let Some([at, size, ratio]) = image {
                patterns.resize(rows.len() / 3, [at, size, ratio, 0]);
            }
            if foot == height {
                continue;
            }
            let wall_h = ((height - foot) as f32).to_bits();
            let mut offset = 0;
            for &len in lens {
                let ring = &points[offset..offset + len];
                offset += len;
                let mut around = Around::default();
                for (&p, &q) in ring.iter().zip(ring.iter().cycle().skip(1)) {
                    let [dx, dy] = [q[0] - p[0], q[1] - p[1]];
                    let len = dx.hypot(dy);
                    if len == 0. {
                        continue;
                    }
                    let reach = image.map(|_| around.wall(p, q, len));
                    if base == 0. && contacts {
                        effects.contact(p, q, len, opacity);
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
                        if pixels {
                            let [ao, radius, gradient] = wall_style;
                            let normal = [dy / len, -dx / len, 0.];
                            let vertex = |[x, y, h]: Vertex| {
                                let [u, v] = to_world([x, y]);
                                ([u, v, anchor + h], h - foot)
                            };
                            for tri in [[a, b, d], [a, d, c]] {
                                camera.clip_triangle(tri.map(vertex), |pos, above| {
                                    let shade = if radius > 0. { ao * (1. - above / radius).max(0.) } else { 0. };
                                    let grad = if gradient > 0. && height > foot {
                                        0.72 + 0.28 * (above / (height - foot)).clamp(0., 1.)
                                    } else {
                                        1.
                                    };
                                    rows.push(screen_vertex(pos, light.surface(wall, normal, shade, grad), alpha));
                                });
                            }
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
                        let (Some([at, size, ratio]), Some(reach)) = (image, &reach) else {
                            rows.push([WALL_TAG, cz, wall_rgba, 0]);
                            return;
                        };
                        rows.push([WALL_TAG, cz, wall_rgba, (foot as f32).to_bits()]);
                        let [from, to] = [a, d].map(|v| u32::from(reach.at([v[0], v[1]])));
                        patterns.push([at, size | reach.first << 24, ratio, from | to << 16]);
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
    patterns.shrink_to_fit();
    ExtrusionMesh {
        inputs,
        evaluated: None,
        places: Default::default(),
        query: None,
        picks,
        rows: Surface::new(rows.into()),
        effects: Surface::new(mask.into()),
        patterns: Surface::new(patterns.into()),
        contacts,
    }
}
