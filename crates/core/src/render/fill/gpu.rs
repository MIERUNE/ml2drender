//! Prototype: solid fills of one tile as triangles for a GPU, in tile units.
//!
//! Compares revisions instead of geometry: only features that changed since the last frame are
//! read from the CPU bucket and converted.
use super::changes::{GeometryChanges, GeometryRevision};
use super::*;
use crate::expression::{GlobalState, analysis::Dependencies, plan::PropertyPlan, style::Paint};
use crate::{Error, render::Rgba};

/// Tile units, and the slot that selects the color, so that a paint change keeps the vertices.
pub(crate) type Vertex = ([f32; 2], u32);

/// What the colors of a tile were evaluated from.
#[derive(Clone)]
pub(crate) enum PaintInputs {
    Shared(Rgba),
    /// A paint edit replaces the plan. The rest is `None` where the plan does not read it.
    Plan {
        plan: Rc<PropertyPlan>,
        zoom: Option<u64>,
        feature_state: Option<u32>,
        global_state: Option<Option<GlobalState>>,
    },
    /// Depends on something that is not tracked here.
    Unknown,
}

impl PaintInputs {
    fn new(plan: &Rc<PropertyPlan>, ctx: &Ctx, state_revision: u32) -> Self {
        type D = Dependencies;
        let reads = plan.dependencies();
        let host = D::PITCH | D::BEARING | D::DISTANCE_FROM_CAMERA | D::AVAILABLE_IMAGES | D::SUPPORTED_SCRIPT;
        if reads.intersects(host) {
            return Self::Unknown;
        }
        Self::Plan {
            plan: plan.clone(),
            zoom: reads.contains(D::ZOOM).then_some(ctx.transform.zoom.to_bits()),
            feature_state: reads.contains(D::FEATURE_STATE).then_some(state_revision),
            global_state: reads.contains(D::GLOBAL_STATE).then(|| ctx.global_state.cloned()),
        }
    }

    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Shared(a), Self::Shared(b)) => a == b,
            (
                Self::Plan { plan: p, zoom: z, feature_state: f, global_state: g },
                Self::Plan { plan, zoom, feature_state, global_state },
            ) => {
                Rc::ptr_eq(p, plan)
                    && z == zoom
                    && f == feature_state
                    && match (g, global_state) {
                        (Some(a), Some(b)) => GlobalState::changed_keys(a.as_ref(), b.as_ref()).next().is_none(),
                        (a, b) => a.is_none() && b.is_none(),
                    }
            }
            _ => false,
        }
    }
}

/// What the consumer holds of one tile. The geometry itself stays with the GPU.
#[derive(Clone)]
pub(crate) struct HeldTile {
    pub(crate) revision: GeometryRevision,
    pub(crate) paint: PaintInputs,
    /// Where each slot's vertices and indices start, and the end. Slots follow paint order, and
    /// can have room to spare.
    pub(crate) starts: Vec<[u32; 2]>,
    /// Of each slot's geometry, to recognize it in a bucket that was built again.
    pub(crate) hashes: Vec<u64>,
    /// Premultiplied, one for each slot.
    pub(crate) colors: Vec<Rgba>,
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
}

pub(crate) struct TileFill {
    pub(crate) tile: RenderTile,
    /// Output pixels: [left, top, right, bottom].
    pub(crate) clip: [usize; 4],
    /// Tile units to output pixels: `p * xy + zw`.
    pub(crate) to_screen: [f64; 4],
    pub(crate) revision: GeometryRevision,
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

/// The solid fills of `layer` and how they differ from what is `held`, or why the prototype cannot
/// reproduce them.
pub(crate) fn gpu_fills<'a>(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    state_revision: u32,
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
        let mut color = |slot: usize| {
            let feature = &bucket.features[bucket.groups[slot].0];
            match lp.feature(layer, ctx, tf, feature, &mut scan, Pass::All) {
                Some(FeatureFill { paint: FillPaint::Color(c), draws_interior: true, .. }) => c,
                // Keep the slot. An opacity change must not move the other features.
                _ => [0.; 4],
            }
        };
        let paint = match plan {
            Some(plan) => PaintInputs::new(plan, ctx, state_revision),
            None => PaintInputs::Shared(color(0)),
        };
        let held = held(tf.tile);
        let changed = match held.map(|h| bucket.edits.log.since(h.revision)) {
            Some(GeometryChanges::Unchanged) => Some(Vec::new()),
            Some(GeometryChanges::Updated(slots)) => Some(slots),
            Some(GeometryChanges::Rebuilt) | None => None,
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
        let colors = match known {
            Some((held, changed)) if held.paint.same(&paint) => {
                Colors::Slots(changed.iter().map(|&slot| (slot, color(slot))).collect())
            }
            _ => Colors::All((0..bucket.groups.len()).map(color).collect()),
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
