//! Prototype: solid fills of one tile as triangles for a GPU, in tile units.
//!
//! Compares revisions instead of geometry: only features that changed since the last frame are
//! read from the CPU bucket and converted.
use super::changes::{ChangeLog, Changes, Revision};
use super::*;
use crate::expression::{
    Environment, Feature, GlobalState, Object,
    analysis::{ColorClassification, Dependencies},
    plan::{self, PaintColumn, PropertyPlan},
    style::Paint,
};
use crate::feature_state::FeatureStateKey;
use crate::{
    Error,
    render::{Rgba, rgba_from_color},
};

/// Tile units, and the slot that selects the color, so that a paint change keeps the vertices.
pub(crate) type Vertex = ([f32; 2], u32);

/// What the colors of a tile were evaluated from.
#[derive(Clone)]
pub(crate) enum PaintInputs {
    /// A paint edit replaces the plan. The rest is `None` where the plan does not read it.
    Plan {
        plan: Rc<PropertyPlan>,
        zoom: Option<u64>,
        feature_state: Option<Revision>,
        global_state: Option<Option<GlobalState>>,
    },
    /// Depends on something that is not tracked here.
    Unknown,
}

impl PaintInputs {
    fn new(plan: &Rc<PropertyPlan>, ctx: &Ctx, states: &ChangeLog<FeatureStateKey>) -> Self {
        type D = Dependencies;
        let reads = plan.dependencies();
        let host = D::PITCH | D::BEARING | D::DISTANCE_FROM_CAMERA | D::AVAILABLE_IMAGES | D::SUPPORTED_SCRIPT;
        if reads.intersects(host) {
            return Self::Unknown;
        }
        Self::Plan {
            plan: plan.clone(),
            zoom: reads.contains(D::ZOOM).then_some(ctx.transform.zoom.to_bits()),
            feature_state: reads.contains(D::FEATURE_STATE).then(|| states.now()),
            global_state: reads.contains(D::GLOBAL_STATE).then(|| ctx.global_state.cloned()),
        }
    }

    /// Whether nothing else than the feature states differs.
    fn same_but_states(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Plan { plan: p, zoom: z, global_state: g, .. }, Self::Plan { plan, zoom, global_state, .. }) => {
                Rc::ptr_eq(p, plan)
                    && z == zoom
                    && match (g, global_state) {
                        (Some(a), Some(b)) => GlobalState::changed_keys(a.as_ref(), b.as_ref()).next().is_none(),
                        (a, b) => a.is_none() && b.is_none(),
                    }
            }
            _ => false,
        }
    }
}

/// How a slot gets its color from a palette.
#[derive(Clone)]
pub(crate) enum Rule {
    /// All slots have the same one.
    Shared,
    Classes(Rc<ColorClassification>),
}

impl Rule {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Shared, Self::Shared) => true,
            (Self::Classes(a), Self::Classes(b)) => a.same_classes(b),
            _ => false,
        }
    }

    fn class(&self, feature: &BucketFeature) -> u32 {
        match self {
            Self::Shared => 0,
            Self::Classes(rule) => rule.classify(&feature.feature) as u32,
        }
    }
}

/// The slots of the features with the given `feature-state` keys.
fn slots_of(bucket: &FillBucket, keys: &[&str]) -> Vec<usize> {
    if keys.is_empty() {
        return Vec::new();
    }
    // Most IDs are small integers, which need no string to compare.
    const EXACT: u64 = 1 << 53;
    let numbers: Vec<u64> =
        keys.iter().filter_map(|key| key.parse().ok().filter(|n: &u64| *n < EXACT && n.to_string() == **key)).collect();
    let named = |slot: &usize| {
        let Some(id) = &bucket.features[bucket.groups[*slot].0].id else { return false };
        match id.wire_id().filter(|n| *n < EXACT) {
            Some(n) => numbers.contains(&n),
            None => keys.contains(&&*id.state_key()),
        }
    };
    (0..bucket.groups.len()).filter(named).collect()
}

/// What the consumer holds of one tile. The geometry itself stays with the GPU.
#[derive(Clone)]
pub(crate) struct HeldTile {
    pub(crate) revision: Revision,
    pub(crate) paint: PaintInputs,
    /// Where each slot's vertices and indices start, and the end. Slots follow paint order, and
    /// can have room to spare.
    pub(crate) starts: Vec<[u32; 2]>,
    /// Of each slot's geometry, to recognize it in a bucket that was built again.
    pub(crate) hashes: Vec<u64>,
    /// Premultiplied, one for each slot, or for each class if there are any.
    pub(crate) colors: Vec<Rgba>,
    /// The rule that chose a color for each slot.
    pub(crate) classes: Option<(Rule, Vec<u32>)>,
}

impl HeldTile {
    fn room(&self, slot: usize) -> [u32; 2] {
        [0, 1].map(|k| self.starts[slot + 1][k] - self.starts[slot][k])
    }
}

/// One feature's triangles, or a whole tile's.
#[derive(Default)]
pub(crate) struct Mesh {
    pub(crate) vertices: Vec<Vertex>,
    pub(crate) indices: Vec<u32>,
}

impl Mesh {
    /// Hash the part from `start`, whose first vertex has the index `base`.
    fn hash(&self, start: [usize; 2], base: u32) -> u64 {
        let mix = |h: u64, v: u64| {
            let wide = u128::from(h ^ v) * 0x9e37_79b9_7f4a_7c15;
            (wide as u64) ^ (wide >> 64) as u64
        };
        let (vertices, indices) = (&self.vertices[start[0]..], &self.indices[start[1]..]);
        let h = mix(0x243f_6a88_85a3_08d3, (vertices.len() as u64) << 32 | indices.len() as u64);
        let h =
            vertices.iter().fold(h, |h, (p, _)| mix(h, u64::from(p[0].to_bits()) << 32 | u64::from(p[1].to_bits())));
        indices.iter().fold(h, |h, i| mix(h, u64::from(i - base)))
    }
}

pub(crate) enum Geometry {
    /// Replace these slots where they are, with their hashes.
    Slots(Vec<(usize, Mesh, u64)>),
    /// Replace everything: `starts`, the mesh and the hashes.
    All(Vec<[u32; 2]>, Mesh, Vec<u64>),
}

pub(crate) enum Colors {
    Slots(Vec<(usize, Rgba)>),
    All(Vec<Rgba>),
    /// One color for each class.
    Palette(Rule, Vec<Rgba>, Classes),
}

pub(crate) enum Classes {
    /// The others keep the class that they have.
    Slots(Vec<(usize, u32)>),
    All(Vec<u32>),
}

pub(crate) struct TileFill {
    pub(crate) tile: RenderTile,
    /// Output pixels: [left, top, right, bottom].
    pub(crate) clip: [usize; 4],
    /// Tile units to output pixels: `p * xy + zw`.
    pub(crate) to_screen: [f64; 4],
    pub(crate) revision: Revision,
    pub(crate) geometry: Geometry,
    pub(crate) paint: PaintInputs,
    pub(crate) colors: Colors,
    /// The changed features of the source layer. `None` if any may have changed.
    pub(crate) features: Option<Vec<usize>>,
}

/// Buffers for triangulation.
#[derive(Default)]
struct Shaper {
    earcut: Option<earcut::Earcut<f64>>,
    holes: Vec<usize>,
    scratch: Vec<usize>,
}

impl Shaper {
    /// Append the triangles of `slot`.
    fn add(&mut self, bucket: &FillBucket, slot: usize, base: u32, mesh: &mut Mesh) {
        let first = mesh.vertices.len();
        for polygon in &bucket.polygons[bucket.groups[slot].1.clone()] {
            let base = base + (mesh.vertices.len() - first) as u32;
            let points = &bucket.points[polygon.points.clone()];
            mesh.vertices.extend(points.iter().map(|p| (p.map(|v| v as f32), slot as u32)));
            let rings = &bucket.ring_lens[polygon.ring_lens.clone()];
            let mut storage = bucket.triangles.borrow_mut();
            let Self { earcut, holes, scratch } = self;
            let triangles = polygon.ensure_triangles(points, rings, &mut storage, earcut, holes, scratch);
            mesh.indices.extend(triangles.iter().map(|&i| base + i as u32));
        }
    }

    /// Those of `slots` that differ, in their old places. `None` if one has outgrown its place.
    fn slots(
        &mut self,
        bucket: &FillBucket,
        held: &HeldTile,
        slots: impl Iterator<Item = usize>,
    ) -> Option<Vec<(usize, Mesh, u64)>> {
        let (mut out, mut mesh) = (Vec::new(), Mesh::default());
        for slot in slots {
            let ([vertices, indices], base) = (held.room(slot), held.starts[slot][0]);
            mesh.vertices.clear();
            mesh.indices.clear();
            self.add(bucket, slot, base, &mut mesh);
            let hash = mesh.hash([0, 0], base);
            if hash == held.hashes[slot] {
                continue;
            }
            if mesh.vertices.len() > vertices as usize || mesh.indices.len() > indices as usize {
                return None;
            }
            // Triangles without an area hide what is left of a larger feature.
            mesh.indices.resize(indices as usize, base);
            out.push((slot, std::mem::take(&mut mesh), hash));
        }
        Some(out)
    }

    /// Every slot. One that outgrew its old place gets twice the room, as an edit that added a
    /// vertex is often followed by another.
    fn all(&mut self, bucket: &FillBucket, held: Option<&HeldTile>) -> Geometry {
        let (mut mesh, mut starts) = (Mesh::default(), Vec::with_capacity(bucket.groups.len() + 1));
        let mut hashes = Vec::with_capacity(bucket.groups.len());
        for slot in 0..bucket.groups.len() {
            let start = [mesh.vertices.len(), mesh.indices.len()];
            starts.push(start.map(|v| v as u32));
            self.add(bucket, slot, start[0] as u32, &mut mesh);
            hashes.push(mesh.hash(start, start[0] as u32));
            let Some(room) = held.map(|h| h.room(slot).map(|v| v as usize)) else { continue };
            let used = [mesh.vertices.len() - start[0], mesh.indices.len() - start[1]];
            let room = if used[0] > room[0] || used[1] > room[1] { used.map(|v| v * 2) } else { room };
            mesh.vertices.resize(start[0] + room[0], ([0.; 2], slot as u32));
            mesh.indices.resize(start[1] + room[1], start[0] as u32);
        }
        starts.push([mesh.vertices.len() as u32, mesh.indices.len() as u32]);
        Geometry::All(starts, mesh, hashes)
    }
}

/// Evaluates whole tiles by a plan of the opacity and the color.
#[derive(Default)]
struct Columns<'a> {
    scan: Option<plan::PaintScan<'a, 1>>,
    opacity: Vec<[f64; 1]>,
    color: Vec<[[f64; 4]; 1]>,
}

impl<'a> Columns<'a> {
    fn evaluate<'f>(
        &mut self,
        plan: &'a PropertyPlan,
        env: &'a Environment<'a>,
        rows: impl ExactSizeIterator<Item = (&'f Feature, Option<&'f Object>)>,
    ) -> Result<Vec<Rgba>, Error> {
        let failed = |e| Error::Unsupported(format!("GPU prototype: {e}"));
        let Self { scan, opacity, color } = self;
        let scan = match scan {
            Some(scan) => scan,
            None => scan.insert(plan::PaintScan::new(plan, env).map_err(failed)?),
        };
        opacity.resize(rows.len(), [0.]);
        color.resize(rows.len(), [[0.; 4]]);
        scan.write(rows, &mut [PaintColumn::Number(opacity), PaintColumn::Color(color)]).map_err(failed)?;
        // The opacity applies before rounding, like on the CPU.
        let shade = |(&[o], &[c]): (&[f64; 1], &[[f64; 4]; 1])| {
            if o < 0.01 { [0.; 4] } else { c.map(|v| (v * o) as f32) }
        };
        Ok(opacity.iter().zip(&*color).map(shade).collect())
    }
}

/// The solid fills of `layer` and how they differ from what is `held`, or why the prototype cannot
/// reproduce them.
pub(crate) fn gpu_fills<'a>(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    states: &ChangeLog<FeatureStateKey>,
    held: impl Fn(RenderTile) -> Option<&'a HeldTile>,
) -> Result<Vec<TileFill>, Error> {
    let unsupported = |what: &str| Err(Error::Unsupported(format!("GPU prototype: {what} in {}", layer.id())));
    let Some(lp) = FillLayerPaint::new(layer, ctx, tiles, Pass::All) else { return Ok(Vec::new()) };
    if lp.has_pattern {
        return unsupported("fill-pattern");
    }
    if lp.antialias {
        return unsupported("fill-antialias");
    }
    if lp.rounding.is_some() {
        return unsupported("rounded corners");
    }
    if lp.transitioning {
        return unsupported("a paint transition");
    }
    let names = ctx.images.names();
    let lookup = |name: &str| names.contains(name);
    let env = ctx.eval_environment(ctx.transform.zoom).with_image_lookup(&lookup);
    let plan = (!lp.shared_paint)
        .then(|| layer.fill_plan.get_or_init(|| Rc::new(layer.property_plan([Paint::FillOpacity, Paint::FillColor]))));
    // With one opacity for all features, their colors are those of their classes.
    let palette = layer.paint(Paint::FillOpacity).is_feature_constant().then(|| {
        let opacity = num(&ctx.paint(layer, Paint::FillOpacity, None, &dummy_tile()));
        let shade = |c: &_| if opacity < 0.01 { [0.; 4] } else { rgba_from_color(c, opacity) };
        if plan.is_none() {
            let color = ctx.paint(layer, Paint::FillColor, None, &dummy_tile());
            return Some((Rule::Shared, vec![color.as_color().map_or([0.; 4], shade)]));
        }
        let color = layer.paint(Paint::FillColor);
        let rule = match ctx.global_state {
            Some(state) => color.color_classification_with_state(state)?,
            None => color.color_classification()?,
        };
        let colors = rule.palette().iter().map(shade).collect();
        Some((Rule::Classes(Rc::new(rule)), colors))
    });
    let palette = palette.flatten();
    let mut columns = Columns::default();
    let mut scan = plan.map(|plan| PaintScan::new(ctx, layer, plan, &env));
    let mut shaper = Shaper::default();
    let mut out = Vec::new();
    for tf in tiles {
        let Some(clip) = tf.mask.rectangle_clip(clip) else { return unsupported("a rotated tile") };
        if clip[0] >= clip[2] || clip[1] >= clip[3] {
            continue;
        }
        let bucket = fill_bucket_for_tile(layer, ctx, tf, None);
        if bucket.groups.is_empty() {
            continue;
        }
        let feature = |slot: usize| &bucket.features[bucket.groups[slot].0];
        let mut color = |slot: usize| {
            let feature = &bucket.features[bucket.groups[slot].0];
            match lp.feature(layer, ctx, tf, feature, &mut scan, Pass::All) {
                Some(FeatureFill { paint: FillPaint::Color(c), draws_interior: true, .. }) => c,
                // Keep the slot. An opacity change must not move the other features.
                _ => [0.; 4],
            }
        };
        let paint = plan.map_or(PaintInputs::Unknown, |plan| PaintInputs::new(plan, ctx, states));
        let held = held(tf.tile);
        let changed = match held.map(|h| bucket.edits.log.since(h.revision)) {
            Some(Changes::Unchanged) => Some(Vec::new()),
            Some(Changes::Updated(slots)) => Some(slots),
            Some(Changes::Rebuilt) | None => None,
        };
        let known = held.zip(changed.as_deref());
        // Slots mean the same place in the paint order as long as there are as many of them.
        let count = bucket.groups.len();
        let comparable = held.filter(|h| h.hashes.len() == count);
        let slots = comparable.and_then(|held| match changed.as_deref() {
            Some(changed) => shaper.slots(&bucket, held, changed.iter().copied()),
            // Many small writes cost more than one large one.
            None => shaper.slots(&bucket, held, 0..count).filter(|slots| slots.len() <= count / 4),
        });
        let geometry = slots.map_or_else(|| shaper.all(&bucket, comparable), Geometry::Slots);
        let colors = if let Some((rule, colors)) = &palette {
            let class = |slot: usize| rule.class(feature(slot));
            let classes = match known {
                Some((HeldTile { classes: Some((old, _)), .. }, changed)) if old.same(rule) => {
                    Classes::Slots(changed.iter().map(|&slot| (slot, class(slot))).collect())
                }
                _ => Classes::All((0..count).map(class).collect()),
            };
            Colors::Palette(rule.clone(), colors.clone(), classes)
        } else {
            // The slots whose geometry or state changed, if nothing else did.
            let few = known.filter(|(held, _)| held.paint.same_but_states(&paint)).and_then(|(held, changed)| {
                let PaintInputs::Plan { feature_state: Some(seen), .. } = held.paint else {
                    return Some(changed.to_vec());
                };
                let keys = match states.since(seen) {
                    Changes::Unchanged => Vec::new(),
                    Changes::Updated(keys) => keys,
                    Changes::Rebuilt => return None,
                };
                let here = |(source, source_layer, _): &&FeatureStateKey| {
                    layer.source() == Some(source) && layer.source_layer() == source_layer.as_deref()
                };
                let keys: Vec<&str> = keys.iter().filter(here).map(|k| k.2.as_str()).collect();
                let mut slots = slots_of(&bucket, &keys);
                slots.extend(changed);
                slots.sort_unstable();
                slots.dedup();
                Some(slots)
            });
            match (few, plan) {
                (Some(few), _) => Colors::Slots(few.into_iter().map(|slot| (slot, color(slot))).collect()),
                (_, Some(plan)) if !plan.dependencies().contains(Dependencies::GEOMETRY) => {
                    let states = scan.as_ref().and_then(|s| s.states);
                    let row = |slot: usize| {
                        let f = feature(slot);
                        (&f.feature, states.and_then(|s| s.get(f.id.as_ref()?.state_key().as_ref())).map(|s| &**s))
                    };
                    Colors::All(columns.evaluate(plan, &env, (0..count).map(row))?)
                }
                _ => Colors::All((0..count).map(color).collect()),
            }
        };
        let tr = ctx.translate(layer, "fill", &tf.tile);
        let world = ctx.tile_to_world(&tf.tile);
        let screen = |p: [f64; 2]| {
            let w = world(p);
            ctx.transform.world_to_screen([w[0] + tr[0], w[1] + tr[1]])
        };
        // North-up Mercator scales and shifts each axis on its own.
        let (a, b) = (screen([0., 0.]), screen([EXTENT, EXTENT]));
        let to_screen = [(b[0] - a[0]) / EXTENT, (b[1] - a[1]) / EXTENT, a[0], a[1]];
        let features = changed.map(|c| c.iter().map(|&slot| bucket.features[bucket.groups[slot].0].index).collect());
        let revision = bucket.edits.log.now();
        out.push(TileFill { tile: tf.tile, clip, to_screen, revision, geometry, paint, colors, features });
    }
    Ok(out)
}
