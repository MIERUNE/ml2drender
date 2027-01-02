//! Prototype: the features of one tile as triangles for a GPU, in tile units.
//!
//! Compares revisions instead of geometry: only features that changed since the last frame are
//! read from the CPU bucket and converted. A layer's paint is split into channels, so that an edit
//! of one neither evaluates nor sends the others, and none of them moves a vertex.
pub(crate) mod picture;

use super::changes::{ChangeLog, Changes, Revision};
use super::globe::{Grid, NUMBERS};
use super::*;
use crate::Error;
use crate::expression::{
    Environment, Feature, GlobalState, Object,
    analysis::{ColorClassification, Dependencies},
    plan::{self, PaintColumn, PropertyPlan},
    style::{Key, LayerType, Paint},
};
use crate::feature_state::FeatureStateKey;
use crate::sprite::StyleImage;
use crate::symbol::draw::gpu::Sheet;
use std::sync::{Arc, OnceLock};

/// What a shader reads for each slot or class from one channel.
pub(crate) type Shade = [f32; 4];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Channel {
    /// Premultiplied, with the opacity.
    Color,
    /// Like `Color`, but no opacity is too low to show. That of a circle.
    Faint,
    /// How far a line reaches from its center, how far its gap does, its soft edge, and its offset.
    Stroke,
    /// The opacity alone, for lines whose color comes from a pattern or a gradient.
    Opacity,
    /// Where the pixels of a pattern are, `width + 4096 * height`, the pixel ratio (negative for an SDF)
    /// and the opacity. All zero if nothing shows.
    Image,
    /// The width of a dashed line at the integer zoom, which scales its dashes.
    DashWidth,
    /// Like `DashWidth`, with the dashes of the feature: where their rows are, how many (negative if they
    /// have no gap) and their length.
    Dash,
    /// How far a circle reaches, its soft edge, and where its stroke starts.
    Disk,
    /// The weight and the radius of a point of a heatmap.
    Kernel,
}

impl Channel {
    fn zoom(self, ctx: &Ctx) -> f64 {
        let zoom = ctx.transform.zoom;
        if matches!(self, Self::DashWidth | Self::Dash) { zoom.floor() } else { zoom }
    }

    /// The lowest opacity that shows, if this is a color.
    fn min_opacity(self) -> Option<f64> {
        match self {
            Self::Color => Some(MIN_OPACITY),
            Self::Faint => Some(f64::NEG_INFINITY),
            _ => None,
        }
    }

    /// The components that move hits. A soft edge does not reach further.
    fn reach(self) -> &'static [usize] {
        match self {
            Self::Stroke => &[0, 1, 3],
            Self::Disk => &[0],
            // A feature without its image cannot be hit.
            Self::Image => &[1],
            _ => &[],
        }
    }

    /// Whether values are places in the sheet.
    fn uses_sheet(self) -> bool {
        matches!(self, Self::Image | Self::Dash)
    }

    /// Only line and fill palettes without translucent colors can use RGBA8.
    /// Circle fill and stroke retain float precision through blur and AA.
    pub(crate) fn is_color(self) -> bool {
        matches!(self, Self::Color)
    }
}

pub(super) type Keys = (Channel, &'static [Paint]);

/// Plan invalidation and tile preparation use the same channel order.
fn channels(layer: &Layer, ctx: Option<&Ctx>) -> &'static [Keys] {
    match layer.layer_type() {
        LayerType::Heatmap => heatmap::gpu::CHANNELS,
        LayerType::Circle => circle::gpu::channels(layer, ctx),
        LayerType::Fill => fill::gpu::channels(layer),
        LayerType::Line => line::gpu::channels(layer),
        _ => &[],
    }
}

/// The slot after those of the channels has a plan that only tells whether a gradient was edited.
pub(crate) const GRADIENT_PLAN: usize = 3;

/// Take the plans that an edit of the paint properties `changed` leaves as they are.
pub(crate) fn unedited_plans<'a>(
    layer: &mut Layer,
    changed: impl Iterator<Item = &'a str>,
) -> [OnceLock<Arc<PropertyPlan>>; 4] {
    let mut plans = std::mem::take(&mut layer.gpu_plans);
    // An unused channel would not notice the edits that concern it.
    let channels = channels(layer, None);
    plans[channels.len()..GRADIENT_PLAN].iter_mut().for_each(|plan| drop(plan.take()));
    for name in changed {
        if name == Paint::LineGradient.name() {
            plans[GRADIENT_PLAN].take();
        }
        for (plan, (_, keys)) in plans.iter_mut().zip(channels) {
            if keys.iter().any(|key| key.name() == name) {
                plan.take();
            }
        }
    }
    plans
}

/// What the values of a channel were evaluated from.
#[derive(Clone)]
pub(crate) enum PaintInputs {
    /// A paint edit replaces the plan. The rest is `None` where the plan does not read it.
    Plan {
        plan: Arc<PropertyPlan>,
        zoom: Option<u64>,
        feature_state: Option<Revision>,
        global_state: Option<Option<GlobalState>>,
        /// Strokes are in device pixels in part.
        pixel_ratio: u64,
        /// The sheet and the images, for values that depend on them.
        images: Option<[u64; 2]>,
    },
    /// Depends on something that is not tracked here.
    Unknown,
}

impl PaintInputs {
    fn new(plan: &Arc<PropertyPlan>, ctx: &Ctx, channel: Channel, shared: &Shared) -> Self {
        type D = Dependencies;
        let reads = plan.dependencies();
        let host = D::PITCH | D::BEARING | D::DISTANCE_FROM_CAMERA | D::SUPPORTED_SCRIPT;
        if reads.intersects(host) || reads.contains(D::AVAILABLE_IMAGES) && channel != Channel::Image {
            return Self::Unknown;
        }
        Self::Plan {
            plan: plan.clone(),
            zoom: reads.contains(D::ZOOM).then_some(channel.zoom(ctx).to_bits()),
            feature_state: reads.contains(D::FEATURE_STATE).then(|| shared.states.now()),
            global_state: reads.contains(D::GLOBAL_STATE).then(|| ctx.global_state.cloned()),
            pixel_ratio: ctx.transform.pixel_ratio.to_bits(),
            images: channel.uses_sheet().then(|| {
                let images = if channel == Channel::Image { shared.images(ctx) } else { 0 };
                [shared.sheet.borrow().generation, images]
            }),
        }
    }

    /// Whether nothing else than the feature states differs.
    fn same_but_states(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Plan { plan: p, zoom: z, global_state: g, pixel_ratio: r, images: i, .. },
                Self::Plan { plan, zoom, global_state, pixel_ratio, images, .. },
            ) => {
                Arc::ptr_eq(p, plan)
                    && z == zoom
                    && r == pixel_ratio
                    && i == images
                    && match (g, global_state) {
                        (Some(a), Some(b)) => GlobalState::changed_keys(a.as_ref(), b.as_ref()).next().is_none(),
                        (a, b) => a.is_none() && b.is_none(),
                    }
            }
            _ => false,
        }
    }
}

/// What the rows of a gradient are made from. The plan is replaced when the gradient is edited.
#[derive(Clone)]
pub(crate) struct RampKey {
    pub(crate) plan: Arc<PropertyPlan>,
    pub(crate) state: Option<GlobalState>,
    pub(crate) width: usize,
    pub(crate) clips: Vec<(f64, f64)>,
}

impl RampKey {
    pub(crate) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.plan, &other.plan)
            && self.width == other.width
            && self.clips == other.clips
            && GlobalState::changed_keys(self.state.as_ref(), other.state.as_ref()).next().is_none()
    }
}

/// What all layers of a frame share.
pub(crate) struct Shared<'a> {
    pub(crate) states: &'a ChangeLog<FeatureStateKey>,
    pub(crate) sheet: std::cell::RefCell<&'a mut Sheet>,
    images: std::cell::OnceCell<u64>,
    /// Whether a place in the sheet does not fit in a channel.
    full: std::cell::Cell<bool>,
    /// Whether the current source supports live feature edits (e.g. GeoJSON), and should reserve
    /// spare vertex/index capacity for in-place slot relocations.
    pub(crate) editable: std::cell::Cell<bool>,
}

impl<'a> Shared<'a> {
    pub(crate) fn new(states: &'a ChangeLog<FeatureStateKey>, sheet: &'a mut Sheet) -> Self {
        Self {
            states,
            sheet: sheet.into(),
            images: Default::default(),
            full: Default::default(),
            editable: Default::default(),
        }
    }

    /// Differs if a name got another image. The sheet keeps those that a channel uses, so none of
    /// them has the address of an old one.
    fn images(&self, ctx: &Ctx) -> u64 {
        use std::hash::{BuildHasher, BuildHasherDefault};
        let hasher = BuildHasherDefault::<crate::hash::FxHasher>::default();
        let hash = |(name, image): (&String, &Rc<_>)| hasher.hash_one((name, Rc::as_ptr(image) as usize));
        *self.images.get_or_init(|| ctx.images.iter().map(hash).fold(0, u64::wrapping_add))
    }

    /// Numbers up to 2^24 are exact in a channel.
    fn place(&self, at: u32) -> f32 {
        self.full.set(self.full.get() || at > 1 << 24);
        at as f32
    }

    /// Whether the frame needs more room in the sheet than a channel can tell.
    pub(crate) fn is_full(&self) -> bool {
        self.full.get()
    }

    /// Differs if the sheet or a name got another image, so that places from before may be wrong.
    pub(crate) fn places(&self, ctx: &Ctx) -> [u64; 2] {
        [self.sheet.borrow().generation, self.images(ctx)]
    }

    /// `Channel::Image`, if the opacity is not below `least`.
    pub(crate) fn image(&self, ctx: &Ctx, name: &Value, opacity: f64, least: f64) -> Shade {
        let image = pattern::image_name(name).and_then(|name| ctx.images.get(name));
        let Some(image) = image.filter(|i| opacity >= least && i.w > 0 && i.h > 0) else { return [0.; 4] };
        self.sprite(image, opacity)
    }

    /// The same for an image that shows.
    pub(crate) fn sprite(&self, image: &Rc<StyleImage>, opacity: f64) -> Shade {
        self.full.set(self.full.get() || image.w.max(image.h) >= 4096);
        let ratio = image.pixel_ratio as f32;
        [
            self.place(self.sheet.borrow_mut().pattern(image)),
            (image.w + 4096 * image.h) as f32,
            if image.sdf { -ratio } else { ratio },
            opacity as f32,
        ]
    }

    /// Where the rows of a pattern of dashes are, how many (negative if they have no gap) and its length.
    pub(crate) fn dash(&self, lengths: &Value, round: bool) -> [f32; 3] {
        let Value::Array(lengths) = lengths else { return [0.; 3] };
        let lengths: Vec<f64> = lengths.iter().map(num).collect();
        let length: f64 = lengths.iter().sum();
        if lengths.is_empty() {
            return [0.; 3];
        }
        let (at, rows) = self.sheet.borrow_mut().dash(lengths, round);
        [self.place(at), rows as f32, length as f32]
    }

    /// The place of a gradient's first row.
    pub(crate) fn ramp(&self, key: RampKey, rows: impl FnOnce() -> Vec<[u8; 4]>) -> Result<f32, Error> {
        let at = self.place(self.sheet.borrow_mut().ramp(key, rows));
        if self.full.get() { Err(Error::Unsupported("GPU prototype: too many gradients".into())) } else { Ok(at) }
    }
}

/// How a slot gets its value from a palette.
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

/// A bucket whose features become triangles or circles. A slot is the position of a feature in the drawing order.
pub(crate) trait Shapes {
    /// The name of the pipeline that draws them.
    const KIND: &'static str;
    /// The start of the names of the layer's properties.
    const LAYER: &'static str = Self::KIND;
    /// Words in a vertex. The last one starts with the slot, so that paint needs no vertex.
    const STRIDE: usize;
    /// Whether vertices that no triangle uses must be cleared, because they could start an edge or be
    /// a circle.
    const CLEARS: bool = false;
    /// Without indices, each vertex is an instance.
    const INDEXED: bool = true;
    /// Whether nothing shows outside the tile.
    const CLIPPED: bool = true;
    type Scratch: Default;
    /// A projected camera changes the geometry itself, including clipping at the horizon.
    fn project(self: &Rc<Self>, _layer: &Layer, ctx: &Ctx, tf: &TileFeatures, _clip: [usize; 4], out: &mut Projected) {
        // Point instances (heatmap kernels). Circles use the sorted screen-space path.
        debug_assert!(!Self::INDEXED && Self::STRIDE == 3);
        let mut scratch = Self::Scratch::default();
        let world = ctx.tile_to_world(&tf.tile);
        for slot in 0..self.slots() {
            let (base, mesh) = out.start();
            let at = mesh.vertices.len();
            self.add(slot, base, mesh, &mut scratch);
            for row in mesh.vertices[at..].as_chunks_mut::<3>().0 {
                let p = world([row[0], row[1]].map(|v| f32::from_bits(v) as f64));
                if let Some(screen) = ctx.transform.on_map(p) {
                    row[..2].copy_from_slice(&screen.map(|v| (v as f32).to_bits()));
                } else {
                    row[2] = 0;
                }
            }
        }
    }
    /// Whether the shader can put vertices in tile units where a projected camera has them.
    fn bends(_layer: &Layer) -> bool {
        false
    }
    /// Whether vertices for a projected camera come from `measured`.
    const MEASURES: bool = false;
    /// Vertices that depend on the scale of a projected camera, and a number that differs if they do. `known` is that
    /// of the vertices that the consumer holds, which need not be made again.
    fn measured(&self, _: &Layer, _: &Ctx, _: &TileFeatures, _known: Option<u64>) -> (u64, Option<Mesh>) {
        unreachable!("only with MEASURES")
    }
    fn slots(&self) -> usize;
    /// Estimated vertex and index counts before clipping or subdivision.
    fn mesh_size(&self) -> [usize; 2];
    fn feature(&self, slot: usize) -> &BucketFeature;
    fn log(&self) -> &ChangeLog<usize>;
    /// How to cut the triangles that follow, for shapes that are not cut before.
    fn set_grid(_: &mut Self::Scratch, _: Grid) {}
    /// Append the triangles of `slot`, whose first vertex gets the index `base`.
    fn add(&self, slot: usize, base: u32, mesh: &mut Mesh, scratch: &mut Self::Scratch);
}

/// A complete tile in device pixels. Slot ordering and paint channels stay the same.
pub(crate) struct Projected {
    mesh: Mesh,
    stride: usize,
}

impl Projected {
    pub(crate) fn mesh(stride: usize, project: impl FnOnce(&mut Self)) -> Mesh {
        let mut out = Self { mesh: Mesh::default(), stride };
        project(&mut out);
        out.mesh
    }

    pub(crate) fn start(&mut self) -> (u32, &mut Mesh) {
        let base = (self.mesh.vertices.len() / self.stride) as u32;
        (base, &mut self.mesh)
    }
}

/// The slots of the features with the given `feature-state` keys.
fn slots_of(shapes: &impl Shapes, keys: &[&str]) -> Vec<usize> {
    if keys.is_empty() {
        return Vec::new();
    }
    // Most IDs are small integers, which need no string to compare.
    const EXACT: u64 = 1 << 53;
    let numbers: Vec<u64> =
        keys.iter().filter_map(|key| key.parse().ok().filter(|n: &u64| *n < EXACT && n.to_string() == **key)).collect();
    let named = |slot: &usize| {
        let Some(id) = &shapes.feature(*slot).id else { return false };
        match id.wire_id().filter(|n| *n < EXACT) {
            Some(n) => numbers.contains(&n),
            None => keys.contains(&&*id.state_key()),
        }
    };
    (0..shapes.slots()).filter(named).collect()
}

/// Where a slot's vertices and indices are, and how many fit.
#[derive(Clone, Copy)]
pub(crate) struct Place {
    pub(crate) at: [u32; 2],
    room: [u32; 2],
}

/// Drawing a tile in more pieces than this costs more than sending it again.
const MAX_PIECES: usize = 129;

/// Where a tile's slots are in its buffers.
#[derive(Clone)]
pub(crate) struct Layout {
    /// Paint can address every slot even when the geometry is one contiguous draw.
    pub(crate) slots: usize,
    /// The size of the buffers in vertices and indices.
    pub(crate) capacity: [u32; 2],
    edits: Option<SlotLayout>,
}

#[derive(Clone)]
struct SlotLayout {
    /// Where each slot starts, and the end of the last one. Slots can have room to spare.
    starts: Rc<[[u32; 2]]>,
    /// Slots that outgrew their place or were added later, and were appended to the buffers.
    moved: std::collections::BTreeMap<usize, Place>,
    used: [u32; 2],
}

impl SlotLayout {
    fn place(&self, slot: usize) -> Place {
        if let Some(place) = self.moved.get(&slot) {
            return *place;
        }
        // One that was just added has no room yet.
        let Some(&end) = self.starts.get(slot + 1) else { return Place { at: self.used, room: [0; 2] } };
        let at = self.starts[slot];
        Place { at, room: [end[0] - at[0], end[1] - at[1]] }
    }

    /// Move a slot to the end, with `room`. `None` if the tile needs new buffers.
    fn relocate(&mut self, slot: usize, room: [u32; 2], capacity: [u32; 2]) -> Option<Place> {
        let end = [0, 1].map(|k| self.used[k] + room[k]);
        if end[0] > capacity[0] || end[1] > capacity[1] {
            return None;
        }
        let place = Place { at: std::mem::replace(&mut self.used, end), room };
        self.moved.insert(slot, place);
        Some(place)
    }
}

impl Layout {
    pub(crate) fn editable(&self) -> bool {
        self.edits.is_some()
    }

    /// The start and the length of each piece to draw, in the order of the slots: of vertices if `k`
    /// is 0, or of indices if it is 1.
    pub(crate) fn pieces(&self, k: usize) -> Vec<[u32; 2]> {
        let Some(edits) = &self.edits else {
            let len = self.capacity[k];
            return if len == 0 { Vec::new() } else { vec![[0, len]] };
        };
        let mut out = Vec::with_capacity(edits.moved.len() * 2 + 1);
        let mut next = 0;
        let first = edits.starts.len() - 1;
        for (&slot, place) in edits.moved.range(..first) {
            out.push([next, edits.starts[slot][k] - next]);
            out.push([place.at[k], place.room[k]]);
            next = edits.starts[slot + 1][k];
        }
        out.push([next, edits.starts[first][k] - next]);
        out.extend(edits.moved.range(first..).map(|(_, place)| [place.at[k], place.room[k]]));
        out.retain(|piece| piece[1] > 0);
        out.dedup_by(|piece, last| {
            let follows = last[0] + last[1] == piece[0];
            last[1] += if follows { piece[1] } else { 0 };
            follows
        });
        out
    }
}

/// What the consumer holds of one tile. The geometry itself stays with the GPU.
#[derive(Clone)]
pub(crate) struct HeldTile {
    pub(crate) projected: bool,
    pub(crate) kind: &'static str,
    pub(crate) grid: Grid,
    pub(crate) revision: Revision,
    pub(crate) layout: Layout,
    /// Only editable tiles compare individual slots after a bucket rebuild.
    pub(crate) hashes: Vec<u64>,
    pub(crate) channels: Vec<HeldShades>,
}

/// What the consumer holds of a channel.
#[derive(Clone)]
pub(crate) struct HeldShades {
    pub(crate) inputs: PaintInputs,
    /// One for each slot, or for each class if there are any.
    pub(crate) shades: Vec<Shade>,
    /// The rule that chose a shade for each slot.
    pub(crate) classes: Option<(Rule, Vec<u32>)>,
    pub(crate) color: bool,
    /// Number of semi-transparent colors, updated only for changed slots.
    pub(crate) translucent: usize,
    /// Whether this channel is uploaded as 4-byte RGBA8 (`unpack4x8unorm`) instead of `vec4f`.
    pub(crate) packed: bool,
}

/// One feature's triangles, or a whole tile's.
#[derive(Default)]
pub(crate) struct Mesh {
    /// `Shapes::STRIDE` words for each.
    pub(crate) vertices: Vec<u32>,
    pub(crate) indices: Vec<u32>,
}

impl Mesh {
    fn with_capacity([vertices, indices]: [usize; 2], stride: usize) -> Self {
        Self { vertices: Vec::with_capacity(vertices * stride), indices: Vec::with_capacity(indices) }
    }

    /// Immutable and projected tiles never receive individual geometry writes.
    fn contiguous(self, slots: usize, stride: usize) -> Geometry {
        let capacity =
            [self.vertices.len() / stride, self.indices.len()].map(|n| u32::try_from(n).expect("tile too large"));
        Geometry::All(self, Vec::new(), Layout { slots, capacity, edits: None })
    }

    /// Hash the part from `start`, whose first vertex has the index `base`.
    fn hash(&self, start: [usize; 2], base: u32) -> u64 {
        let mix = |h: u64, v: u64| {
            let wide = u128::from(h ^ v) * 0x9e37_79b9_7f4a_7c15;
            (wide as u64) ^ (wide >> 64) as u64
        };
        let (vertices, indices) = (&self.vertices[start[0]..], &self.indices[start[1]..]);
        let h = mix(0x243f_6a88_85a3_08d3, (vertices.len() as u64) << 32 | indices.len() as u64);
        let (pairs, last) = vertices.as_chunks::<2>();
        let h = pairs.iter().fold(h, |h, v| mix(h, u64::from(v[0]) << 32 | u64::from(v[1])));
        let h = last.iter().fold(h, |h, v| mix(h, u64::from(*v)));
        indices.iter().fold(h, |h, i| mix(h, u64::from(i - base)))
    }
}

/// New triangles of a slot, their place and their hash.
pub(crate) struct Replaced {
    pub(crate) slot: usize,
    pub(crate) at: [u32; 2],
    pub(crate) mesh: Mesh,
    pub(crate) hash: u64,
}

pub(crate) enum Geometry {
    Slots(Vec<Replaced>, Layout),
    /// Replace everything: the mesh, the hashes and the places.
    All(Mesh, Vec<u64>, Layout),
}

pub(crate) enum Shades {
    Slots(Vec<(usize, Shade)>),
    All(Vec<Shade>),
    /// One for each class.
    Palette(Rule, Vec<Shade>, Classes),
}

pub(crate) enum Classes {
    /// The others keep the class that they have.
    Slots(Vec<(usize, u32)>),
    All(Vec<u32>),
}

/// The one-pixel outline of a fill, drawn after the interiors of the whole layer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outline {
    None,
    /// Only where the layer has no interior.
    Outside,
    Everywhere,
}

/// What repeats in a tile. Its pixels are in the sheet.
pub(crate) enum Repeat {
    /// For the kinds `fillPattern` and `outlinePattern`: what `pattern_pos` needs, and whether outlines
    /// have a color of their own.
    Fill { offset: [f32; 4], along: f64, outlined: bool },
    Line {
        /// Whether it is an image, for the kind `linePattern`.
        pattern: bool,
        /// CSS pixels at the integer zoom for each tile unit.
        along: f64,
        /// Tile units for each unit of a line's offset.
        offset: f64,
        /// How soft the ends of dashes are.
        soft: f64,
        /// The dashes of all features, unless they have their own.
        dash: Option<[f32; 3]>,
        /// Where the first row of a gradient is, its width, and whether it has steps.
        gradient: Option<[f32; 3]>,
    },
}

pub(crate) struct TileShapes {
    pub(crate) kind: &'static str,
    /// How the tile is cut for a globe, and what the shader needs to put it there.
    pub(crate) grid: Grid,
    pub(crate) globe: Option<[f32; NUMBERS]>,
    pub(crate) stride: usize,
    pub(crate) indexed: bool,
    pub(crate) tile: RenderTile,
    /// Output pixels: [left, top, right, bottom].
    pub(crate) clip: [usize; 4],
    /// Whether it does not own all pixels of `clip`, as in a rotated view or below tiles of a higher zoom.
    pub(crate) owned: bool,
    /// Tile units to output pixels: turn `p` by the angle with this cosine and sine, then `p * xy + zw`.
    pub(crate) turn: [f64; 2],
    pub(crate) to_screen: [f64; 4],
    pub(crate) anchor: Option<[i32; 2]>,
    /// Whether the vertices are output pixels of a projected camera.
    pub(crate) projected: bool,
    pub(crate) revision: Revision,
    pub(crate) geometry: Geometry,
    pub(crate) channels: Vec<(PaintInputs, Shades, bool)>,
    pub(crate) outline: Outline,
    pub(crate) repeat: Option<Repeat>,
    /// For the kind `kernel`.
    pub(crate) intensity: Option<f32>,
    /// On a globe, whether circles lie on the ground, and whether they shrink with the distance.
    pub(crate) on_ground: Option<[bool; 2]>,
    /// The features of the source layer whose hits changed. `None` if any may have.
    pub(crate) features: Option<Vec<usize>>,
}

/// The slots that differ. One that outgrew its place moves to one with twice the room, as an edit
/// that added a vertex is often followed by another. `None` if the tile needs new buffers.
fn replaced<S: Shapes>(
    shapes: &S,
    scratch: &mut S::Scratch,
    held: &HeldTile,
    slots: impl Iterator<Item = usize>,
) -> Option<Geometry> {
    let mut layout = held.layout.clone();
    let edits = layout.edits.as_mut()?;
    let mut out = Vec::new();
    for slot in slots {
        let mut place = edits.place(slot);
        let mut mesh = Mesh::default();
        shapes.add(slot, place.at[0], &mut mesh, scratch);
        let hash = mesh.hash([0, 0], place.at[0]);
        if held.hashes.get(slot) == Some(&hash) {
            continue;
        }
        let used = [mesh.vertices.len() / S::STRIDE, mesh.indices.len()].map(|n| n as u32);
        if used[0] > place.room[0] || used[1] > place.room[1] {
            let old = std::mem::replace(&mut place, edits.relocate(slot, used.map(|n| n * 2), layout.capacity)?).at[0];
            mesh.indices.iter_mut().for_each(|i| *i = *i - old + place.at[0]);
        }
        // Triangles without an area hide what is left of a larger feature.
        mesh.indices.resize(place.room[1] as usize, place.at[0]);
        if S::CLEARS {
            mesh.vertices.resize(place.room[0] as usize * S::STRIDE, 0);
        }
        out.push(Replaced { slot, at: place.at, mesh, hash });
    }
    layout.slots = shapes.slots();
    let fits = layout.pieces(usize::from(S::INDEXED)).len() <= MAX_PIECES;
    fits.then_some(Geometry::Slots(out, layout))
}

/// Every slot. Those that had room to spare, or outgrew it, get some again.
fn rebuilt<S: Shapes>(shapes: &S, scratch: &mut S::Scratch, held: Option<&HeldTile>, editable: bool) -> Geometry {
    let count = shapes.slots();
    let mut mesh = Mesh::with_capacity(shapes.mesh_size(), S::STRIDE);
    if !editable {
        for slot in 0..count {
            let base = (mesh.vertices.len() / S::STRIDE) as u32;
            shapes.add(slot, base, &mut mesh, scratch);
        }
        return mesh.contiguous(count, S::STRIDE);
    }
    let previous = held.and_then(|h| h.layout.edits.as_ref());
    let mut starts = Vec::with_capacity(count + 1);
    let mut hashes = Vec::with_capacity(count);
    for slot in 0..count {
        let start = [mesh.vertices.len() / S::STRIDE, mesh.indices.len()];
        starts.push(start.map(|v| u32::try_from(v).expect("too many vertices in a tile")));
        shapes.add(slot, start[0] as u32, &mut mesh, scratch);
        hashes.push(mesh.hash([start[0] * S::STRIDE, start[1]], start[0] as u32));
        let Some(room) = previous.map(|edits| edits.place(slot).room.map(|v| v as usize)) else { continue };
        let used = [mesh.vertices.len() / S::STRIDE - start[0], mesh.indices.len() - start[1]];
        let room = if used[0] > room[0] || used[1] > room[1] { used.map(|v| v * 2) } else { room };
        mesh.vertices.resize((start[0] + room[0]) * S::STRIDE, 0);
        mesh.indices.resize(start[1] + room[1], start[0] as u32);
    }
    let used = [(mesh.vertices.len() / S::STRIDE) as u32, mesh.indices.len() as u32];
    starts.push(used);
    let grow = |n: u32| n + n / 8 + 1024;
    let capacity = [grow(used[0]), if S::INDEXED { grow(used[1]) } else { 0 }];
    let edits = SlotLayout { starts: starts.into(), moved: Default::default(), used };
    Geometry::All(mesh, hashes, Layout { slots: count, capacity, edits: Some(edits) })
}

/// How one channel of a layer is evaluated in this frame.
struct Painter<'a, 's> {
    layer: &'a Layer,
    ctx: &'a Ctx<'a>,
    shared: &'a Shared<'s>,
    keys: &'static [Paint],
    channel: Channel,
    pixel_ratio: f64,
    /// Whether a value is on its way to another, which every frame evaluates again.
    moving: bool,
    /// `None` if all features share the values.
    plan: Option<&'a Arc<PropertyPlan>>,
    palette: Option<(Rule, Vec<Shade>)>,
    /// For single features.
    scan: Option<PaintScan<'a>>,
    /// For whole tiles, with buffers to reuse.
    columns: Option<plan::PaintScan<'a, 1>>,
    numbers: [Vec<[f64; 1]>; 4],
    colors: Vec<[[f64; 4]; 1]>,
}

use super::MIN_OPACITY;

impl<'a, 's> Painter<'a, 's> {
    fn new(
        layer: &'a Layer,
        ctx: &'a Ctx<'a>,
        env: &Environment<'a>,
        slot: &'a OnceLock<Arc<PropertyPlan>>,
        shared: &'a Shared<'s>,
        (channel, keys): Keys,
    ) -> Self {
        let pixel_ratio = ctx.transform.pixel_ratio;
        // Until its own color has come, an outline has that of its fill.
        let unset = keys.contains(&Paint::FillOutlineColor)
            && ctx.is_paint_transition_unset(layer.index, Paint::FillOutlineColor);
        let keys = if unset { &[Paint::FillOpacity, Paint::FillColor] } else { keys };
        // The width that scales dashes does not take part, like on the CPU.
        let moving = unset
            || !matches!(channel, Channel::DashWidth | Channel::Dash)
                && keys.iter().any(|&key| ctx.has_paint_transition_key(layer.index, key));
        let same = keys.iter().all(|&key| {
            layer.paint(key).is_feature_constant() && !(moving && ctx.transitions_from_features(layer.index, key))
        });
        let plan = (!same && !moving).then(|| slot.get_or_init(|| Arc::new(layer.property_plan(keys.iter().copied()))));
        let constant = |key| {
            if moving {
                return ctx.paint(layer, key, None, &dummy_tile());
            }
            ctx.eval_paint(layer, layer.paint(key), None, &dummy_tile(), channel.zoom(ctx))
        };
        let palette = if same && channel == Channel::Image {
            // The name is that of the integer zoom, but not the opacity.
            let name = ctx.eval_paint(layer, layer.paint(keys[1]), None, &dummy_tile(), ctx.transform.zoom.floor());
            Some((Rule::Shared, vec![shared.image(ctx, &name, num(&constant(keys[0])), MIN_OPACITY)]))
        } else if same {
            let row: Vec<Value> = keys.iter().map(|&key| constant(key)).collect();
            Some((Rule::Shared, vec![channel.shade(&row, pixel_ratio)]))
        } else if moving {
            None
        } else if let Some(least) = channel.min_opacity()
            && layer.paint(keys[0]).is_feature_constant()
        {
            // With one opacity for all features, their colors are those of their classes.
            let color = layer.paint(keys[1]);
            let rule = match ctx.global_state {
                Some(state) => color.color_classification_with_state(state),
                None => color.color_classification(),
            };
            rule.map(|rule| {
                let opacity = num(&constant(keys[0]));
                let shade = |c: &_| if opacity < least { [0.; 4] } else { rgba_from_color(c, opacity) };
                let shades = rule.palette().iter().map(shade).collect();
                (Rule::Classes(Rc::new(rule)), shades)
            })
        } else {
            None
        };
        Self {
            layer,
            ctx,
            shared,
            keys,
            channel,
            pixel_ratio,
            moving,
            plan,
            palette,
            scan: plan.filter(|_| !channel.uses_sheet()).map(|plan| PaintScan::new(ctx, layer, plan, env)),
            columns: None,
            numbers: Default::default(),
            colors: Vec::new(),
        }
    }

    fn one(&mut self, feature: &BucketFeature, tile: &RenderTile) -> Shade {
        let Self { layer, ctx, shared, keys, .. } = *self;
        let paint = |key, zoom| {
            if self.moving && ctx.has_paint_transition_key(layer.index, key) {
                return ctx.paint(layer, key, Some(feature), tile);
            }
            ctx.eval_paint(layer, layer.paint(key), Some(feature), tile, zoom)
        };
        let zoom = self.channel.zoom(ctx);
        match self.channel {
            Channel::Image => {
                let constant = layer.paint(keys[1]).is_feature_constant();
                let whole = if constant { ctx.transform.zoom.floor() } else { tile.overscaled_z as f64 };
                return shared.image(ctx, &paint(keys[1], whole), num(&paint(keys[0], zoom)), MIN_OPACITY);
            }
            Channel::Dash => {
                let round = line::dash_is_round(layer, ctx, Some(feature), tile);
                let [at, rows, length] = shared.dash(&paint(keys[1], zoom), round);
                return [num(&paint(keys[0], zoom)) as f32, at, rows, length];
            }
            _ => {}
        }
        if self.moving {
            let row: Vec<Value> = keys.iter().map(|&key| paint(key, zoom)).collect();
            return self.channel.shade(&row, self.pixel_ratio);
        }
        let scan = self.scan.as_mut().expect("shared paint has a palette");
        self.channel.shade(scan.evaluate(feature), self.pixel_ratio)
    }

    fn all(&mut self, shapes: &impl Shapes, tile: &RenderTile, env: &'a Environment<'a>) -> Result<Vec<Shade>, Error> {
        let count = shapes.slots();
        let plan = self.plan.expect("shared paint has a palette");
        if plan.dependencies().contains(Dependencies::GEOMETRY) || self.channel.uses_sheet() {
            return Ok((0..count).map(|slot| self.one(shapes.feature(slot), tile)).collect());
        }
        let failed = |e| Error::Unsupported(format!("GPU prototype: {e}"));
        let states = self.scan.as_ref().and_then(|s| s.states);
        let rows = (0..count).map(|slot| {
            let f = shapes.feature(slot);
            let state = states.and_then(|s| s.get(f.id.as_ref()?.state_key().as_ref())).map(|s| &**s);
            (&f.feature, state)
        });
        let scan = match &mut self.columns {
            Some(scan) => scan,
            None => self.columns.insert(plan::PaintScan::new(plan, env).map_err(failed)?),
        };
        let used = plan.output_count() - usize::from(self.channel.min_opacity().is_some());
        self.numbers[..used].iter_mut().for_each(|column| column.resize(count, [0.]));
        match self.channel {
            Channel::Color | Channel::Faint => {
                let least = self.channel.min_opacity().expect("a color");
                self.colors.resize(count, [[0.; 4]]);
                let [opacity, ..] = &mut self.numbers;
                write(scan, rows, &mut [PaintColumn::Number(opacity), PaintColumn::Color(&mut self.colors)])
                    .map_err(failed)?;
                // The opacity applies before rounding, like on the CPU.
                let shade = |(&[o], &[c]): (&[f64; 1], &[[f64; 4]; 1])| {
                    if o < least { [0.; 4] } else { c.map(|v| (v * o) as f32) }
                };
                Ok(opacity.iter().zip(&self.colors).map(shade).collect())
            }
            Channel::Image | Channel::Dash => unreachable!("evaluated one by one"),
            Channel::Opacity => {
                let [opacity, ..] = &mut self.numbers;
                write(scan, rows, &mut [PaintColumn::Number(opacity)]).map_err(failed)?;
                Ok(opacity.iter().map(|&[o]| if o < MIN_OPACITY { [0.; 4] } else { [o as f32, 0., 0., 0.] }).collect())
            }
            Channel::DashWidth => {
                let [width, ..] = &mut self.numbers;
                write(scan, rows, &mut [PaintColumn::Number(width)]).map_err(failed)?;
                Ok(width.iter().map(|&[width]| [width as f32, 0., 0., 0.]).collect())
            }
            Channel::Kernel => {
                let [weight, radius, ..] = &mut self.numbers;
                write(scan, rows, &mut [PaintColumn::Number(weight), PaintColumn::Number(radius)]).map_err(failed)?;
                Ok(weight.iter().zip(&*radius).map(|(&[w], &[r])| [w as f32, r as f32, 0., 0.]).collect())
            }
            Channel::Disk => {
                let [radius, stroke, blur, _] = &mut self.numbers;
                write(scan, rows, &mut [radius, stroke, blur].map(|column| PaintColumn::Number(column)))
                    .map_err(failed)?;
                let [radius, stroke, blur, _] = &self.numbers;
                let shade = |i: usize| circle::gpu::disk([radius[i][0], stroke[i][0], blur[i][0]], self.pixel_ratio);
                Ok((0..count).map(shade).collect())
            }
            Channel::Stroke => {
                write(scan, rows, &mut self.numbers.each_mut().map(|column| PaintColumn::Number(column)))
                    .map_err(failed)?;
                let [width, gap, offset, blur] = &self.numbers;
                let shade =
                    |i: usize| line::gpu::stroke([width[i][0], gap[i][0], offset[i][0], blur[i][0]], self.pixel_ratio);
                Ok((0..count).map(shade).collect())
            }
        }
    }

    /// The values of a tile. `known` is what the consumer holds, and the slots whose features changed since.
    fn paint(
        &mut self,
        shapes: &impl Shapes,
        tile: &RenderTile,
        inputs: &PaintInputs,
        env: &'a Environment<'a>,
        known: Option<(&HeldShades, &[usize])>,
    ) -> Result<Shades, Error> {
        let (layer, states) = (self.layer, self.shared.states);
        if let Some((rule, shades)) = &self.palette {
            let classes = if matches!(rule, Rule::Shared) {
                match known {
                    Some((HeldShades { classes: Some((old, _)), .. }, _)) if old.same(rule) => {
                        Classes::Slots(Vec::new())
                    }
                    _ => Classes::All(Vec::new()),
                }
            } else {
                let class = |slot: usize| rule.class(shapes.feature(slot));
                match known {
                    Some((HeldShades { classes: Some((old, _)), .. }, changed)) if old.same(rule) => {
                        Classes::Slots(changed.iter().map(|&slot| (slot, class(slot))).collect())
                    }
                    _ => Classes::All((0..shapes.slots()).map(class).collect()),
                }
            };
            return Ok(Shades::Palette(rule.clone(), shades.clone(), classes));
        }
        if self.moving {
            return Ok(Shades::All((0..shapes.slots()).map(|slot| self.one(shapes.feature(slot), tile)).collect()));
        }
        // The slots whose geometry or state changed, if nothing else did.
        let few = known.filter(|(held, _)| held.inputs.same_but_states(inputs)).and_then(|(held, changed)| {
            let PaintInputs::Plan { feature_state: Some(seen), .. } = held.inputs else {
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
            let mut slots = slots_of(shapes, &keys);
            slots.extend(changed);
            slots.sort_unstable();
            slots.dedup();
            Some(slots)
        });
        match few {
            Some(few) => {
                Ok(Shades::Slots(few.into_iter().map(|slot| (slot, self.one(shapes.feature(slot), tile))).collect()))
            }
            None => Ok(Shades::All(self.all(shapes, tile, env)?)),
        }
    }
}

fn write<'f>(
    scan: &mut plan::PaintScan<'_, 1>,
    rows: impl ExactSizeIterator<Item = (&'f Feature, Option<&'f Object>)>,
    columns: &mut [PaintColumn<'_, 1, f64>],
) -> Result<(), plan::PaintError> {
    scan.write(rows, columns)
}

impl Channel {
    /// `row` follows `channels`.
    fn shade(self, row: &[Value], pixel_ratio: f64) -> Shade {
        match self {
            Self::Color | Self::Faint => {
                let opacity = num(&row[0]);
                if self.min_opacity().is_some_and(|least| opacity < least) { [0.; 4] } else { color(&row[1], opacity) }
            }
            Self::Stroke => line::gpu::stroke([0, 1, 2, 3].map(|i| num(&row[i])), pixel_ratio),
            Self::Disk => circle::gpu::disk([0, 1, 2].map(|i| num(&row[i])), pixel_ratio),
            Self::Opacity => [Some(num(&row[0])).filter(|o| *o >= MIN_OPACITY).unwrap_or(0.) as f32, 0., 0., 0.],
            Self::Image | Self::Dash => unreachable!("needs the sheet"),
            Self::DashWidth => [num(&row[0]) as f32, 0., 0., 0.],
            Self::Kernel => [num(&row[0]) as f32, num(&row[1]) as f32, 0., 0.],
        }
    }
}

/// The slots whose hits a new stroke or size changes, or `None` if any may have. `reach` are the
/// components that matter.
fn moved_hits(held: &HeldShades, new: &Shades, reach: &[usize]) -> Option<Vec<usize>> {
    let differ = |a: &Shade, b: &Shade| reach.iter().any(|&k| a[k] != b[k]);
    match new {
        Shades::Slots(slots) => {
            let moved = |(slot, new): &&(usize, Shade)| held.shades.get(*slot).is_none_or(|old| differ(old, new));
            Some(slots.iter().filter(moved).map(|(slot, _)| *slot).collect())
        }
        Shades::All(new) if held.classes.is_none() && held.shades.len() == new.len() => {
            Some((0..new.len()).filter(|&slot| differ(&held.shades[slot], &new[slot])).collect())
        }
        // Features that changed class changed anyway.
        Shades::Palette(_, new, Classes::Slots(_)) if !held.shades.iter().zip(new).any(|(a, b)| differ(a, b)) => {
            Some(Vec::new())
        }
        _ => None,
    }
}

/// What expressions read, for the channels that follow the zoom and for those that stay at the integer zoom.
struct Environments<'a> {
    exact: Environment<'a>,
    floor: Environment<'a>,
}

impl<'a> Environments<'a> {
    fn new(ctx: &Ctx<'a>, lookup: &'a (dyn Fn(&str) -> bool + Sync)) -> Self {
        let at = |zoom| ctx.eval_environment(zoom).with_image_lookup(lookup);
        Self { exact: at(ctx.transform.zoom), floor: at(ctx.transform.zoom.floor()) }
    }

    fn of(&self, channel: Channel) -> &Environment<'a> {
        if matches!(channel, Channel::DashWidth | Channel::Dash) { &self.floor } else { &self.exact }
    }
}

fn painters<'a, 's>(
    layer: &'a Layer,
    ctx: &'a Ctx<'a>,
    envs: &Environments<'a>,
    shared: &'a Shared<'s>,
) -> Vec<Painter<'a, 's>> {
    (channels(layer, Some(ctx)).iter().zip(&layer.gpu_plans))
        .map(|(&keys, slot)| Painter::new(layer, ctx, envs.of(keys.0), slot, shared, keys))
        .collect()
}

/// What the consumer holds of some shapes, and what happened to them since.
struct Known<'h> {
    /// `None` if it cannot be compared with the shapes.
    held: Option<&'h HeldTile>,
    /// The slots whose features changed. `None` if any may have.
    changed: Option<Vec<usize>>,
}

impl<'h> Known<'h> {
    fn new<S: Shapes>(shapes: &S, held: Option<&'h HeldTile>, grid: Grid, painters: &[Painter]) -> Self {
        let changed = match held.map(|h| shapes.log().since(h.revision)) {
            Some(Changes::Unchanged) => Some(Vec::new()),
            Some(Changes::Updated(slots)) => Some(slots),
            Some(Changes::Rebuilt) | None => None,
        };
        // Slots mean the same place in the drawing order as long as there are as many of them, or if the
        // changed ones include all that were added behind the others.
        let added = |from: usize| {
            let changed = changed.as_deref().unwrap_or_default();
            changed.len() - changed.partition_point(|&slot| slot < from) == shapes.slots() - from
        };
        let held = held.filter(|h| {
            h.kind == S::KIND
                && h.grid == grid
                && (h.layout.slots == shapes.slots() || h.layout.slots < shapes.slots() && added(h.layout.slots))
                && h.channels.len() == painters.len()
                && h.channels.iter().zip(painters).all(|(held, new)| held.color == new.channel.is_color())
        });
        Self { held, changed }
    }

    fn geometry<S: Shapes>(&self, shapes: &S, scratch: &mut S::Scratch, editable: bool) -> Geometry {
        let count = shapes.slots();
        let slots = self.held.and_then(|held| match self.changed.as_deref() {
            // A new generation can have different geometry even with the same slot count.
            Some([]) => Some(Geometry::Slots(Vec::new(), held.layout.clone())),
            _ if !editable => None,
            Some(changed) => replaced(shapes, scratch, held, changed.iter().copied()),
            // Many small writes cost more than one large one.
            None => replaced(shapes, scratch, held, 0..count)
                .filter(|new| matches!(new, Geometry::Slots(slots, _) if slots.len() <= count / 4)),
        });
        slots.unwrap_or_else(|| rebuilt(shapes, scratch, self.held, editable))
    }

    /// The values of all channels, and the slots whose hits changed. `None` if any may have.
    #[allow(clippy::type_complexity)]
    fn paint<'a>(
        &self,
        painters: &mut [Painter<'a, '_>],
        shapes: &impl Shapes,
        tile: &RenderTile,
        envs: &'a Environments<'a>,
    ) -> Result<(Vec<(PaintInputs, Shades, bool)>, Option<Vec<usize>>), Error> {
        let known = self.held.zip(self.changed.as_deref());
        let mut shades = Vec::with_capacity(painters.len());
        let mut hits = self.changed.clone();
        for (i, painter) in painters.iter_mut().enumerate() {
            let channel = painter.channel;
            let inputs = (painter.plan)
                .map_or(PaintInputs::Unknown, |plan| PaintInputs::new(plan, painter.ctx, channel, painter.shared));
            let known = known.map(|(held, changed)| (&held.channels[i], changed));
            let new = painter.paint(shapes, tile, &inputs, envs.of(channel), known)?;
            let reach = channel.reach();
            if !reach.is_empty() {
                let moved = known.and_then(|(held, _)| moved_hits(held, &new, reach));
                hits = hits.zip(moved).map(|(a, b)| [a, b].concat());
            }
            shades.push((inputs, new, channel.is_color()));
        }
        Ok((shades, hits))
    }
}

/// The features of `layer` and how they differ from what is `held`. `bucket` returns `None` for a
/// tile without any.
pub(crate) fn tile_shapes<'h, S: Shapes>(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    shared: &Shared,
    held: impl Fn(RenderTile) -> Option<&'h HeldTile>,
    mut bucket: impl FnMut(&TileFeatures) -> Option<Rc<S>>,
) -> Result<Vec<TileShapes>, Error> {
    let unsupported = |what: &str| Err(Error::Unsupported(format!("GPU prototype: {what} in {}", layer.id())));
    let names = ctx.images.names();
    let lookup = |name: &str| names.contains(name);
    let envs = Environments::new(ctx, &lookup);
    let mut painters = painters(layer, ctx, &envs, shared);
    let mut scratch = S::Scratch::default();
    let mut out = Vec::new();
    let bends = S::bends(layer) && ctx.transform.warp().is_some_and(|warp| warp.shows_plain_tiles());
    for tf in tiles {
        let grid = ctx.globe.map_or(Grid { cells: 1, ..Grid::default() }, |globe| globe.grid(&tf.tile));
        S::set_grid(&mut scratch, grid);
        // Tile masks describe the flat map. Globe draws use the whole clip and test ownership.
        let (clip, owned) = if S::CLIPPED && ctx.globe.is_none() {
            let Some((clip, mask)) = tf.mask.draw_clip(clip) else { continue };
            if mask.is_some_and(|m| !m.has_pixel_inside(clip)) {
                continue;
            }
            (clip, mask.is_some())
        } else {
            if clip[0] >= clip[2] || clip[1] >= clip[3] {
                continue;
            }
            (clip, ctx.globe.is_some())
        };
        let Some(shapes) = bucket(tf) else { continue };
        let shift = ctx.translate(layer, S::LAYER, &tf.tile);
        let bend = (bends && shift == [0.; 2]).then(|| ctx.bend(&tf.tile, S::LAYER == "line")).flatten();
        let projected = ctx.transform.is_projected() && bend.is_none();
        let measures = bend.is_some() && S::MEASURES;
        let editable = !projected && !measures && shared.editable.get();
        let held = held(tf.tile).filter(|h| !projected && !h.projected && h.layout.editable() == editable);
        let source = shapes;
        let shapes = &*source;
        let known = Known::new(shapes, held, grid, &painters);
        let stride = if projected && S::KIND == "fill" && layer.paint_properties().is_set(Paint::FillPattern) {
            5
        } else {
            S::STRIDE
        };
        let geometry = if projected {
            let mesh = Projected::mesh(stride, |out| source.project(layer, ctx, tf, clip, out));
            if mesh.vertices.is_empty() {
                continue;
            }
            mesh.contiguous(shapes.slots(), stride)
        } else if measures {
            let same = known.held.filter(|_| known.changed.as_ref().is_some_and(Vec::is_empty));
            let key = same.and_then(|held| held.hashes.first().copied());
            let (key, mesh) = shapes.measured(layer, ctx, tf, key);
            match (mesh, same) {
                (Some(mesh), _) => match mesh.contiguous(shapes.slots(), stride) {
                    Geometry::All(mesh, _, layout) => Geometry::All(mesh, vec![key], layout),
                    slots => slots,
                },
                (None, held) => Geometry::Slots(Vec::new(), held.expect("the key of a held tile").layout.clone()),
            }
        } else {
            known.geometry(shapes, &mut scratch, editable)
        };
        let (shades, hits) = known.paint(&mut painters, shapes, &tf.tile, &envs)?;
        let (turn, to_screen) =
            if projected || bend.is_some() { ([1., 0.], [1., 1., 0., 0.]) } else { placement(ctx, &tf.tile, shift) };
        out.push(TileShapes {
            kind: S::KIND,
            grid,
            globe: match &bend {
                Some(bend) => Some(bend.numbers()),
                None => ctx.globe.map(|globe| globe.numbers(&tf.tile, shift)),
            },
            stride,
            indexed: S::INDEXED,
            tile: tf.tile,
            clip,
            owned,
            turn,
            to_screen,
            anchor: None,
            projected,
            revision: shapes.log().now(),
            geometry,
            channels: shades,
            outline: Outline::None,
            repeat: None,
            intensity: None,
            on_ground: None,
            features: hits.map(|slots| slots.iter().map(|&slot| shapes.feature(slot).index).collect()),
        });
    }
    if shared.full.get() {
        return unsupported("too many patterns");
    }
    Ok(out)
}

/// Like `tile_shapes`, for chunks of features that no tile cuts. A camera that moves changes only `place`, also in
/// a projected CRS.
pub(crate) fn batch_shapes<'h, S: Shapes>(
    layer: &Layer,
    ctx: &Ctx,
    chunks: impl Iterator<Item = S>,
    (gpu_place, clip): (&crate::gpu::batch::GpuPlacement, [usize; 4]),
    shared: &Shared,
    held: impl Fn(RenderTile) -> Option<&'h HeldTile>,
) -> Result<Vec<TileShapes>, Error> {
    let names = ctx.images.names();
    let lookup = |name: &str| names.contains(name);
    let envs = Environments::new(ctx, &lookup);
    let mut painters = painters(layer, ctx, &envs, shared);
    let grid = Grid { cells: 1, ..Grid::default() };
    let mut scratch = S::Scratch::default();
    let [sx, sy, x, y] = gpu_place.place.to_screen;
    let prepare = |(i, shapes): (usize, S)| {
        let tile = crate::gpu::batch::chunk_tile(i);
        let known = Known::new(&shapes, held(tile).filter(|h| h.layout.editable()), grid, &painters);
        let geometry = known.geometry(&shapes, &mut scratch, true);
        let (channels, _) = known.paint(&mut painters, &shapes, &dummy_tile(), &envs)?;
        Ok(TileShapes {
            kind: S::KIND,
            grid,
            globe: None,
            stride: S::STRIDE,
            indexed: S::INDEXED,
            tile,
            clip,
            owned: false,
            turn: gpu_place.place.turn,
            to_screen: [sx * gpu_place.unit, sy * gpu_place.unit, x, y],
            anchor: Some(gpu_place.anchor),
            projected: false,
            revision: shapes.log().now(),
            geometry,
            channels,
            outline: Outline::None,
            repeat: None,
            intensity: None,
            on_ground: None,
            features: None,
        })
    };
    chunks.enumerate().map(prepare).collect()
}

/// How a tile that is moved by `tr` maps to the output: `TileShapes::turn` and `TileShapes::to_screen`.
pub(crate) fn placement(ctx: &Ctx, tile: &RenderTile, tr: [f64; 2]) -> ([f64; 2], [f64; 4]) {
    let world = ctx.tile_to_world(tile);
    let screen = |p: [f64; 2]| {
        let w = world(p);
        ctx.transform.world_to_screen([w[0] + tr[0], w[1] + tr[1]])
    };
    let (a, b, right) = (screen([0., 0.]), screen([EXTENT, EXTENT]), screen([EXTENT, 0.]));
    let side = [right[0] - a[0], right[1] - a[1]];
    let length = side[0].hypot(side[1]);
    // A north-up view scales and shifts each axis on its own.
    let (turn, scale) = if side[1] == 0. && side[0] > 0. {
        ([1., 0.], [b[0] - a[0], b[1] - a[1]])
    } else {
        (side.map(|v| v / length), [length; 2])
    };
    (turn, [scale[0] / EXTENT, scale[1] / EXTENT, a[0], a[1]])
}
