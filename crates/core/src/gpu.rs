//! Prototype: prepare a frame of fills, extrusions, lines, circles and labels for a WebGPU executor in the host.
//!
//! The format is private and may change without notice. A frame is a little-endian `u32` with the
//! length of a JSON header (padded to four bytes), the header, and the bytes its writes refer to.
//! The executor must apply every frame's creates, writes and drops in order, even if it never
//! presents that frame: later frames contain only what changed since.
#[cfg(feature = "custom-layers")]
use crate::custom_layer::QuadRow;
use crate::{
    ActiveProjection, Error, FeatureIndex, HashMap, Renderer, View,
    expression::style::LayerType,
    gpu::relief::Relief,
    image::Texture,
    layer_draw::LayerInput,
    query::{LayerIndex, deferred},
    render::{
        self,
        circle::gpu::CircleRow,
        gpu::picture::{Picture, Pixels, Upload},
        gpu::{
            Classes, Geometry, HeldShades, HeldTile, Outline, PaintInputs, Repeat, Replaced, Rule, Shade, Shades,
            Shared, TileShapes,
        },
        heatmap::gpu::{Heat, SpanCache, gpu_heatmap},
        raster::LayerBlend,
    },
    reproject::Warp,
    retained::MAX_QUERY_DELTA,
    source::Data,
    style::Layer,
    symbol::draw::gpu::{Ground as LabelGround, HeldLabels, Sheet, TileLabels, gpu_labels, has_symbol_pass},
    tile::{RenderTile, Transform},
    tile_resolution::FrameTiles,
};
use serde_json::{Value as J, json};
use std::ops::Range;
use std::rc::Rc;
use std::sync::{Arc, Weak};

pub(crate) mod batch;
pub(crate) mod bent;
pub(crate) mod camera;
mod header;
use header::{Cover, Create, Draw, Numbers, Resize};
pub(crate) mod relief;
pub(crate) mod terrain;

type Key = (usize, RenderTile);

/// What tells a layer of buildings from others in the stencil. Bit 0 is that of terrain.
fn building_mark(layer: usize) -> u32 {
    (layer % 127 + 1) as u32 * 2
}

/// What changes with time alone, and the time.
struct Clocks<'a> {
    /// In durations of a fade.
    labels: Option<(&'a mut crate::symbol::fade::Fades, f64)>,
    /// In milliseconds.
    rasters: Option<(&'a mut crate::raster_fades::RasterFades, f64)>,
}

const TERRAIN: usize = usize::MAX;
const GROUND_EFFECTS: usize = usize::MAX - 1;
const FOG: usize = usize::MAX - 2;

// Each building layer can also have a separate ground-mask draw.
struct Ground {
    layer: usize,
    contacts: usize,
    ao: [f64; 2],
}

// The same vertices back both the GPU upload and a frame's surface hits.
mod elevated;
mod output;
mod parts;
#[cfg(feature = "cpu")]
mod software;
#[cfg(feature = "cpu")]
pub(crate) use software::GlobeRaster;
#[cfg(not(feature = "cpu"))]
pub(crate) enum GlobeRaster {}
mod surface;
pub(crate) use surface::{Surface, SurfaceRows};

/// Ranges are valid only against the exact surface used to prepare the patch.
pub(crate) struct SurfacePatch {
    base: Weak<SurfaceRows>,
    pub(crate) ranges: Vec<std::ops::Range<usize>>,
}

impl SurfacePatch {
    pub(crate) fn new(base: &Surface) -> Self {
        Self { base: Arc::downgrade(base), ranges: Vec::new() }
    }
}

// An extrusion instance occupies three rows. A triangle holds its three
// vertices. A wall holds opposite corners A and D, then the height and
// color of C. B is directly below D and shares A's height and color.
// In a viewport D carries the wall height in its last word.
// The tag occupies a coordinate slot (0xffffffff is not a finite f32).
// Keep instances in paint order, including ties in the depth prepass.
pub(crate) const WALL_TAG: u32 = u32::MAX;

pub(crate) fn extrusion_triangles(rows: &[[u32; 4]]) -> impl Iterator<Item = [[u32; 4]; 3]> {
    rows.as_chunks::<3>().0.iter().flat_map(|&[a, d, c]| {
        let wall = c[0] == WALL_TAG;
        let first = if wall { [a, [d[0], d[1], a[2], a[3]], d] } else { [a, d, c] };
        let second = wall.then_some([a, d, [a[0], a[1], c[1], c[2]]]);
        std::iter::once(first).chain(second)
    })
}

// Shared by all retained building tiles. Style edits and global state changes
// invalidate this separately, including edits without a session revision.
#[derive(PartialEq)]
struct ExtrusionFrame {
    zoom: u64,
    bearing: u64,
    states: render::changes::Revision,
}

/// What the executor holds, so that a frame can send the difference.
#[derive(Default)]
pub(crate) struct Meshes {
    pub(crate) ground_pitch: Option<f64>,
    ground_lighting: f64,
    /// The ground of the last frame.
    grid: Option<Arc<camera::HeightField>>,
    // The ground behind the last frame and its building foundations. Several
    // set_gpu_terrain calls can precede the next successful frame.
    scene_ground: (Option<Arc<camera::HeightField>>, Option<FarGrid>),
    far: Option<FarGrid>,
    /// A ground that the host has set, which comes before that of the style.
    host_grid: Option<Arc<camera::HeightField>>,
    surface: Option<terrain::Surface>,
    /// The ground of a globe.
    bent: Option<Arc<bent::Bent>>,
    /// And its picture.
    picture: Option<(Arc<bent::Bent>, Rc<Warp>)>,
    /// Whether the CPU drapes a picture of a flat map or a globe that is already tilted.
    pub(crate) drapes: bool,
    /// That picture, if the view has one.
    pub(crate) draped: Option<terrain::Draped>,
    /// By how many output pixels that of a globe or of an explicit CRS is larger than the view on the left, at the top,
    /// on the right and at the bottom.
    pub(crate) larger: [f64; 4],
    /// How far the ground that a camera shows goes beyond the view.
    extent: std::cell::RefCell<Option<terrain::Extent>>,
    /// The view itself, if that is smaller than the picture of an explicit CRS.
    pub(crate) projected_view: Option<Rc<Warp>>,
    /// Where labels and circles stand on the ground that the CPU draws, as long as it does.
    pub(crate) software_lift: Option<Rc<Warp>>,
    /// And where the labels are then.
    pub(crate) placed: std::cell::RefCell<Option<crate::symbol::fade::Placed>>,
    /// `Renderer::globe_relief` of the view whose tiles are there.
    pub(crate) globe_relief: [f64; 2],
    /// Whether buildings hide the circles and labels behind them.
    pub(crate) hides_marks: bool,
    /// The camera of what stands on the ground. The labels of the last frame can only be used again with the same one.
    lifted: Option<Rc<Warp>>,
    /// Of the near ground and of the far one.
    grid_mesh: [Option<(u32, GridShape)>; 2],
    /// Those whose vertices the executor has.
    sent_grid: [Option<Arc<camera::HeightField>>; 2],
    next: u32,
    live: HashMap<Key, (u32, HeldTile)>,
    /// Cached meshes of layers drawn without tiles.
    batches: batch::BatchMeshes,
    sheet: Sheet,
    /// The executor's name of the sheet, and the words that its quads and texels have room for.
    sheet_room: Option<(u32, [usize; 2])>,
    /// By layer and tile, and whether they are text.
    /// Those of a tile that fade out are apart from the others, so a key also counts.
    labels: HashMap<(Key, bool, usize), (u32, HeldLabels)>,
    /// By layer, circles sorted across tiles: `(mesh_id, capacity_rows, rows)`.
    circles: HashMap<usize, (u32, usize, Vec<CircleRow>)>,
    /// The same for the shapes of custom layers.
    #[cfg(feature = "custom-layers")]
    quads: HashMap<usize, (u32, usize, Vec<QuadRow>)>,
    /// The faces, the shadows and contacts on the ground, and the patterns of each tile.
    buildings: HashMap<(Key, Rows), HeldRows>,
    /// Those on a globe.
    globe_buildings: HashMap<Key, (u32, usize, Vec<[u32; 6]>)>,
    extrusions: HashMap<Key, Rc<render::ExtrusionMesh>>,
    extrusion_frame: Option<ExtrusionFrame>,
    /// By layer, the triangles of rasters, and the numbers of their paint.
    pictures: HashMap<usize, (u32, usize, Vec<[u32; 5]>)>,
    numbers: HashMap<usize, (u32, usize, Vec<[u32; 1]>)>,
    heatmaps: HashMap<usize, SpanCache>,
    images: Vec<Image>,
    /// The hits of the last frame, by `Layer::index`.
    hits: HashMap<usize, LayerHits>,
}

/// What the rows of a tile of buildings are for.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Rows {
    Faces,
    Effects,
    Patterns,
}

/// The executor's name for them, its room, and the rows.
type HeldRows = (u32, usize, Surface);

/// The pattern of a tile of buildings.
struct Patterned {
    rows: Surface,
    patch: Option<SurfacePatch>,
    view: render::PatternView,
}

/// The ground of the distance, and the cells that it leaves to the near one.
type FarGrid = (Arc<camera::HeightField>, [usize; 4]);
/// `HeightField::shape`.
type GridShape = ([usize; 2], [bool; 2]);

/// What the host has set, without anything that the executor holds.
fn gpu_settings(old: Meshes) -> Meshes {
    let Meshes { ground_pitch, ground_lighting, host_grid, globe_relief, hides_marks, batches, .. } = old;
    Meshes { ground_pitch, ground_lighting, host_grid, globe_relief, hides_marks, batches, ..Default::default() }
}

impl Meshes {
    /// The camera for what stands on the ground that the CPU draws. `t` has the tiles.
    pub(crate) fn lifted_camera(&self, t: &Transform) -> Option<Transform> {
        self.software_lift.as_ref().map(|warp| t.reprojected(Rc::clone(warp)))
    }

    /// The grid of the host or the style, and that of the distance.
    pub(crate) fn ground(&self) -> (Option<&Arc<camera::HeightField>>, Option<&FarGrid>) {
        match (&self.host_grid, &self.surface) {
            (Some(grid), Some(s)) if s.host.as_ref().is_some_and(|h| Arc::ptr_eq(h, grid)) => {
                (Some(&s.grid), s.far.as_ref())
            }
            (Some(grid), _) => (Some(grid), None),
            (_, Some(surface)) => (Some(&surface.grid), surface.far.as_ref()),
            _ => (None, None),
        }
    }
}

enum Part {
    /// Zero for the near ground, or one. That of a globe has no such view.
    Grid(usize, Option<camera::GridView>),
    /// Whether they face the camera of a map with terrain.
    Circles(Vec<CircleRow>, bool),
    #[cfg(feature = "custom-layers")]
    Quads(Vec<QuadRow>),
    Buildings(Buildings),
    GlobeBuildings(Box<render::GlobeBuildings>),
    Background([f32; 4]),
    /// The color of a globe that does not fill the view.
    Globe([f32; 4]),
    /// A background with a pattern, or one that ends with the world.
    Sheets(Vec<render::background::gpu::Sheeted>),
    /// The tile's cover and its number there, if it does not own a rectangle of pixels.
    Shapes(Option<[usize; 2]>, Box<TileShapes>),
    /// Circles that face the camera of a map with terrain, and whether they shrink with the distance.
    Lifted(Box<TileShapes>, bool),
    Labels(Box<TileLabels>),
    /// The pipeline, and the cover and the number of the tiles that do not own all of their pixels.
    Pictures(&'static str, Vec<(Option<[usize; 2]>, Picture)>, Vec<f32>),
    /// Follows the kernels of its tiles.
    Heatmap(Heat),
}

/// The rows of a tile of buildings, or of something else that is drawn like them.
struct Buildings {
    rows: Surface,
    /// How the view shows them, unless they are already in pixels.
    view: Option<camera::TileCamera>,
    ground: Option<Ground>,
    /// `[wall_ao, wall_radius, gradient]`
    wall: [f64; 3],
    patch: Option<SurfacePatch>,
    pattern: Option<Box<Patterned>>,
}

impl Buildings {
    /// Rows in pixels.
    fn flat(rows: Surface) -> Self {
        Self { rows, view: None, ground: None, wall: [0.; 3], patch: None, pattern: None }
    }
}

/// A texture that the executor holds.
struct Image {
    id: u32,
    pixels: Pixels,
    used: bool,
}

/// Where the shapes of a tile are, and on a globe also how circles lie there.
type HitPlace = (RenderTile, [usize; 4], [f64; 4], [f64; 2], Option<[f32; render::globe::NUMBERS]>, Option<[bool; 2]>);

/// A layer's hits in output pixels, and where they are valid.
struct LayerHits {
    layer: String,
    tiles: Vec<HitPlace>,
    /// All tiles of the source, if some of the layer's do not own a rectangle of pixels.
    cover: Vec<RenderTile>,
    /// The camera, if they face that of a map with terrain.
    lifted: Option<Rc<Warp>>,
    index: Indexed,
}

enum Indexed {
    Now(Arc<LayerIndex>),
    /// Left out until someone asks. If the index of that frame is freed first, never built.
    Later(Weak<deferred::Deferred>),
}

impl Meshes {
    pub(crate) fn invalidate_extrusion_styles(&mut self) {
        self.extrusion_frame = None;
    }

    pub(crate) fn holds_any(&self) -> bool {
        !self.live.is_empty()
    }

    /// Keep hits that were built after their frame, so that the next edit replaces only its own.
    pub(crate) fn settle(&mut self, of: &Arc<deferred::Deferred>, layer: usize, built: &Arc<LayerIndex>) {
        if let Some(LayerHits { index, .. }) = self.hits.get_mut(&layer)
            && matches!(index, Indexed::Later(d) if std::ptr::eq(d.as_ptr(), Arc::as_ptr(of)))
        {
            *index = Indexed::Now(Arc::clone(built));
        }
    }
}

enum Run {
    Surface(Arc<Vec<[u32; 4]>>, Range<usize>),
    Words(Vec<u32>),
    Pixels(Upload),
}

impl Run {
    fn part(&self) -> GpuFramePart<'_> {
        match self {
            Self::Surface(rows, run) => GpuFramePart::Words(rows[run.clone()].as_flattened()),
            Self::Words(words) => GpuFramePart::Words(words),
            Self::Pixels(upload) => GpuFramePart::Bytes(upload.read().2.as_flattened()),
        }
    }
}

/// A frame for the executor: the length of the header, the header, and its payload. The payload stays in
/// the vectors that it was made in, as a second copy could take as much memory as all tiles.
pub struct GpuFrame {
    head: Vec<u8>,
    payload_len: usize,
    payload: Vec<u8>,
    /// What to insert at which places of `payload`.
    runs: Vec<(usize, Run)>,
}

/// A piece of a [`GpuFrame`]. Words are little-endian in the frame.
pub enum GpuFramePart<'a> {
    Bytes(&'a [u8]),
    Words(&'a [u32]),
}

impl GpuFrame {
    /// The pieces that make up the frame, one after the other.
    pub fn parts(&self) -> impl Iterator<Item = GpuFramePart<'_>> {
        let mut cursor = 0;
        let runs = self.runs.iter().flat_map(move |(at, run)| {
            let before = &self.payload[std::mem::replace(&mut cursor, *at)..*at];
            [GpuFramePart::Bytes(before), run.part()]
        });
        let rest = self.runs.last().map_or(0, |(at, _)| *at);
        std::iter::once(GpuFramePart::Bytes(&self.head)).chain(runs).chain([GpuFramePart::Bytes(&self.payload[rest..])])
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        // The writer already counted the detached runs. Allocate once so a
        // contiguous export never needs two large buffers during growth.
        let mut out = Vec::with_capacity(self.head.len() + self.payload_len);
        for part in self.parts() {
            match part {
                GpuFramePart::Bytes(bytes) => out.extend_from_slice(bytes),
                GpuFramePart::Words(words) => out.extend(words.iter().flat_map(|w| w.to_le_bytes())),
            }
        }
        out
    }
}

#[derive(Default)]
struct Writer {
    // Only copy small writes. Meshes, surfaces and images stay in their original allocations.
    payload: Vec<u8>,
    runs: Vec<(usize, Run)>,
    run_bytes: usize,
    writes: Vec<header::Write>,
}

impl Writer {
    fn len(&self) -> usize {
        self.payload.len() + self.run_bytes
    }

    fn surface(&mut self, mesh: u32, rows: &Arc<Vec<[u32; 4]>>, run: Range<usize>) {
        let start = self.len();
        let offset = run.start * size_of::<[u32; 4]>();
        self.run(Run::Surface(Arc::clone(rows), run));
        self.record(mesh, "vertex", offset, start);
    }

    /// Keep the original allocation, including for partial terrain updates.
    fn owned_words(&mut self, mesh: u32, buffer: &'static str, at: usize, words: Vec<u32>) {
        let start = self.len();
        self.run(Run::Words(words));
        self.record(mesh, buffer, at * 4, start);
    }

    fn run(&mut self, run: Run) {
        self.run_bytes += match run.part() {
            GpuFramePart::Words(words) => size_of_val(words),
            GpuFramePart::Bytes(bytes) => bytes.len(),
        };
        self.runs.push((self.payload.len(), run));
    }

    fn finish(self, header: &impl serde::Serialize) -> GpuFrame {
        let mut head = vec![0; 4];
        serde_json::to_writer(&mut head, header).expect("serializable GPU header");
        head.resize(head.len().next_multiple_of(4), b' ');
        let size = (head.len() - 4) as u32;
        head[..4].copy_from_slice(&size.to_le_bytes());
        GpuFrame { head, payload_len: self.len(), payload: self.payload, runs: self.runs }
    }

    /// Write to `offset` of a buffer. `offset` and the length are multiples of four.
    fn write(&mut self, mesh: u32, buffer: &'static str, offset: usize, bytes: impl Iterator<Item = [u8; 4]>) {
        let start = self.len();
        self.payload.extend(bytes.flatten());
        self.record(mesh, buffer, offset, start);
    }

    fn record(&mut self, mesh: u32, buffer: &'static str, offset: usize, start: usize) {
        let length = self.len() - start;
        if length == 0 {
            return;
        }
        self.writes.push(header::Write { mesh, buffer, offset, start, length, scatter_end: None });
    }

    fn words(&mut self, mesh: u32, buffer: &'static str, at: usize, v: &[u32]) {
        self.write(mesh, buffer, at * 4, v.iter().map(|w| w.to_le_bytes()));
    }

    fn words_u16(&mut self, mesh: u32, buffer: &'static str, at: usize, v: &[u32]) {
        let pairs = v.chunks(2).map(|pair| {
            let a = (pair[0] as u16).to_le_bytes();
            let b = pair.get(1).map_or(0u16, |&w| w as u16).to_le_bytes();
            [a[0], a[1], b[0], b[1]]
        });
        self.write(mesh, buffer, at * 2, pairs);
    }

    fn shades(&mut self, mesh: u32, channel: usize, at: usize, v: &[Shade], packed: bool) {
        if packed {
            self.write(mesh, SHADE[channel], at * 4, v.iter().map(|&c| pack_rgba8(c)));
        } else {
            self.write(mesh, SHADE[channel], at * 16, v.iter().flatten().map(|c| c.to_le_bytes()));
        }
    }
}

#[inline]
fn pack_rgba8(c: Shade) -> [u8; 4] {
    c.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)
}

#[inline]
fn shade_eq(a: Shade, b: Shade, packed: bool) -> bool {
    if packed { pack_rgba8(a) == pack_rgba8(b) } else { a == b }
}

const CLASS_INDEXED: u32 = 0;
const CLASS_SHARED: u32 = 1;
const CLASS_DIRECT: u32 = 2;

fn class_mode(classes: &Option<(Rule, Vec<u32>)>) -> u32 {
    match classes {
        None => CLASS_DIRECT,
        Some((Rule::Shared, _)) => CLASS_SHARED,
        Some((Rule::Classes(_), _)) => CLASS_INDEXED,
    }
}

fn unsupported<T>(what: &str) -> Result<T, Error> {
    Err(Error::Unsupported(format!("GPU prototype: {what}")))
}

/// The buffers of each channel.
const CLASS: [&str; 3] = ["class0", "class1", "class2"];
const SHADE: [&str; 3] = ["shade0", "shade1", "shade2"];

/// Runs of fewer equal values than this are sent again, as a write has a cost of its own.
const GAP: usize = 4;

/// A stencil value that no interior leaves.
const NO_MARK: u32 = 255;

fn translucent(shade: &Shade) -> bool {
    shade[3] > 0. && shade[3] < 1.
}

/// Write how a channel changed.
fn update(
    out: &mut Writer,
    resizes: &mut Vec<Resize>,
    (id, k): (u32, usize),
    held: &mut HeldShades,
    new: Shades,
    slots: usize,
) {
    // Keep the compact format for opaque palettes. A translucent color must
    // reach the shader unrounded until after it is multiplied by coverage.
    let count = if held.color {
        match &new {
            Shades::Slots(changes) => changes.iter().fold(held.translucent, |count, &(slot, shade)| {
                let before = held.shades.get(slot).is_some_and(translucent);
                count + usize::from(translucent(&shade)) - usize::from(before)
            }),
            Shades::All(values) | Shades::Palette(_, values, _) => values.iter().filter(|v| translucent(v)).count(),
        }
    } else {
        0
    };
    let packed = held.color && count == 0;
    let same_format = packed == held.packed;
    let stride = if packed { 4 } else { 16 };
    held.translucent = count;
    // Slots that were added need larger buffers.
    let fits = match &held.classes {
        None => held.shades.len() >= slots,
        Some((Rule::Shared, _)) => true,
        Some((Rule::Classes(_), of)) => of.len() >= slots,
    };
    match new {
        Shades::Slots(mut changed) if same_format && fits => {
            changed.sort_unstable_by_key(|&(slot, _)| slot);
            let mut dirty = Vec::new();
            for (slot, shade) in changed {
                let old = std::mem::replace(&mut held.shades[slot], shade);
                if !shade_eq(old, shade, packed) {
                    dirty.push(slot);
                }
            }
            let mut i = 0;
            while i < dirty.len() {
                let start = dirty[i];
                let mut end = start + 1;
                i += 1;
                while i < dirty.len() && dirty[i] <= end + GAP {
                    end = dirty[i] + 1;
                    i += 1;
                }
                out.shades(id, k, start, &held.shades[start..end], packed);
            }
        }
        Shades::Palette(rule, shades, Classes::Slots(mut changed)) if same_format && fits => {
            if !matches!(rule, Rule::Shared) {
                let (old, of) = held.classes.as_mut().expect("some classes are held");
                changed.sort_unstable_by_key(|&(slot, _)| slot);
                let mut dirty = Vec::new();
                for (slot, class) in changed {
                    if std::mem::replace(&mut of[slot], class) != class {
                        dirty.push(slot);
                    }
                }
                let mut i = 0;
                while i < dirty.len() {
                    let start = dirty[i];
                    let mut end = start + 1;
                    i += 1;
                    while i < dirty.len() && dirty[i] <= end + GAP {
                        end = dirty[i] + 1;
                        i += 1;
                    }
                    out.words(id, CLASS[k], start, &of[start..end]);
                }
                *old = rule;
            }
            for run in runs(shades.len(), |i| !shade_eq(shades[i], held.shades[i], packed)) {
                out.shades(id, k, run.start, &shades[run], packed);
            }
            held.shades = shades;
        }
        all => {
            let new = complete(PaintInputs::Unknown, all, held.color, Some(held));
            let old_mode = class_mode(&held.classes);
            let new_mode = class_mode(&new.classes);
            if new_mode != old_mode || new_mode == CLASS_INDEXED && !fits {
                resizes.push(Resize::Classes {
                    mesh: id,
                    channel: k,
                    class_mode: new_mode,
                    class_size: if new_mode == CLASS_INDEXED { slots * 4 } else { 0 },
                });
                if new_mode == CLASS_INDEXED {
                    let classes = &new.classes.as_ref().expect("indexed classes").1;
                    out.words(id, CLASS[k], 0, classes);
                }
            } else if new_mode == CLASS_INDEXED {
                for run in runs(slots, |i| class_of(&new.classes, i) != class_of(&held.classes, i)) {
                    let classes: Vec<u32> = run.clone().map(|i| class_of(&new.classes, i)).collect();
                    out.words(id, CLASS[k], run.start, &classes);
                }
            }
            if same_format && new.shades.len() == held.shades.len() {
                for run in runs(new.shades.len(), |i| !shade_eq(new.shades[i], held.shades[i], packed)) {
                    out.shades(id, k, run.start, &new.shades[run], packed);
                }
            } else {
                resizes.push(Resize::Shades { mesh: id, channel: k, size: new.shades.len() * stride, packed });
                out.shades(id, k, 0, &new.shades, packed);
            }
            *held = new;
        }
    }
}

/// Screen-space primitives share a single non-indexed vertex buffer per layer.
/// Reuses existing capacity across small count fluctuations to avoid buffer churn.
fn vertex_buffer<const N: usize>(
    out: &mut Writer,
    next: &mut u32,
    creates: &mut Vec<Create>,
    drops: &mut Vec<u32>,
    old: Option<(u32, usize, impl AsRef<[[u32; N]]>)>,
    rows: &[[u32; N]],
) -> (u32, usize) {
    write_vertices(next, creates, drops, old, rows, |id, _, previous| {
        for run in changed_records(previous, rows) {
            out.words(id, "vertex", run.start * N, rows[run].as_flattened());
        }
    })
}

fn write_vertices<const N: usize>(
    next: &mut u32,
    creates: &mut Vec<Create>,
    drops: &mut Vec<u32>,
    old: Option<(u32, usize, impl AsRef<[[u32; N]]>)>,
    rows: &[[u32; N]],
    write: impl FnOnce(u32, usize, &[[u32; N]]),
) -> (u32, usize) {
    let mut prev_cap = 0;
    if let Some((id, cap, previous)) = old {
        let previous = previous.as_ref();
        if rows.len() <= cap && rows.len() * 4 >= cap {
            write(id, cap, previous);
            return (id, cap);
        }
        prev_cap = cap;
        drops.push(id);
    }
    let cap = if prev_cap > 0 && rows.len() > prev_cap { rows.len().max(prev_cap + prev_cap / 2) } else { rows.len() };
    *next += 1;
    creates.push(Create::Vertices { mesh: *next, vertices: cap * size_of::<[u32; N]>() });
    write(*next, cap, &[]);
    (*next, cap)
}

/// Write what differs in the rows of a tile of buildings, and only look at the ranges of a patch if there is one.
fn write_rows(
    out: &mut Writer,
    next: &mut u32,
    creates: &mut Vec<Create>,
    drops: &mut Vec<u32>,
    old: Option<HeldRows>,
    rows: Surface,
    patch: Option<SurfacePatch>,
) -> HeldRows {
    let (id, cap) = match (&old, patch) {
        (Some((id, cap, prev)), _) if Arc::ptr_eq(prev, &rows) => (*id, *cap),
        (Some((id, cap, prev)), Some(patch)) if patch.base.as_ptr() == Arc::as_ptr(prev) => {
            for range in patch.ranges {
                let new = rows.section(&range);
                for run in changed_records(prev.section(&range), new) {
                    out.words(*id, "vertex", (range.start + run.start) * 4, new[run].as_flattened());
                }
            }
            (*id, *cap)
        }
        _ => {
            let vertices = rows.packed();
            let old = old.as_ref().map(|(id, cap, v)| (*id, *cap, v.packed()));
            let write = |id, cap, prev: &[_]| out.update_surface(id, cap, prev, &vertices, &rows.base);
            write_vertices(next, creates, drops, old, &vertices, write)
        }
    };
    (id, cap, rows)
}

/// Write the records of a buffer that differ. Those beyond the end of `old` are new.
fn update_records<const N: usize>(out: &mut Writer, id: u32, buffer: &'static str, old: &[[u32; N]], new: &[[u32; N]]) {
    for run in changed_records(old, new) {
        out.words(id, buffer, run.start * N, new[run].as_flattened());
    }
}

fn changed_records<const N: usize>(old: &[[u32; N]], new: &[[u32; N]]) -> Vec<Range<usize>> {
    if old.is_empty() {
        return (!new.is_empty()).then_some(0..new.len()).into_iter().collect();
    }
    let mut runs = runs(new.len(), |i| old.get(i) != Some(&new[i]));
    runs.dedup_by(|b, a| {
        let near = b.start - a.end < GAP;
        if near {
            a.end = b.end;
        }
        near
    });
    runs
}

/// All values of a channel, those that did not change from `held`.
fn complete(inputs: PaintInputs, new: Shades, color: bool, held: Option<&HeldShades>) -> HeldShades {
    let (shades, classes) = match new {
        Shades::All(shades) => (shades, None),
        Shades::Palette(rule, shades, Classes::All(of)) => (shades, Some((rule, of))),
        Shades::Palette(rule, shades, Classes::Slots(changed)) => {
            let mut of = held.and_then(|held| held.classes.as_ref()).expect("some classes are held").1.clone();
            changed.into_iter().for_each(|(slot, class)| set(&mut of, slot, class));
            (shades, Some((rule, of)))
        }
        Shades::Slots(changed) => {
            let mut shades = held.expect("some values are held").shades.clone();
            changed.into_iter().for_each(|(slot, shade)| set(&mut shades, slot, shade));
            (shades, None)
        }
    };
    let translucent = if color { shades.iter().filter(|v| translucent(v)).count() } else { 0 };
    HeldShades { inputs, shades, classes, color, translucent, packed: color && translucent == 0 }
}

/// Set the value of a slot, which can be one that was added.
fn set<T: Copy + Default>(all: &mut Vec<T>, slot: usize, value: T) {
    if slot >= all.len() {
        all.resize(slot + 1, T::default());
    }
    all[slot] = value;
}

/// Which value each slot has: that of its class, or its own.
fn class_of(classes: &Option<(Rule, Vec<u32>)>, slot: usize) -> u32 {
    match classes {
        None => slot as u32,
        Some((Rule::Shared, _)) => 0,
        Some((Rule::Classes(_), of)) => of[slot],
    }
}

/// Runs of slots for which `changed` holds.
fn runs(n: usize, changed: impl Fn(usize) -> bool) -> Vec<std::ops::Range<usize>> {
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    for i in (0..n).filter(|&i| changed(i)) {
        match out.last_mut() {
            Some(last) if last.end == i => last.end += 1,
            _ => out.push(i..i + 1),
        }
    }
    out
}

impl Renderer {
    fn has_terrain_marks(&self, ctx: &render::Ctx) -> bool {
        let eval = self.eval_context(self.transform.zoom);
        self.style.layers.iter().any(|layer| {
            !layer.is_hidden(&eval)
                && match layer.layer_type() {
                    LayerType::Circle => !render::circle::gpu::on_ground(layer, ctx)[0],
                    LayerType::Symbol => has_symbol_pass(layer, ctx, false),
                    _ => false,
                }
        })
    }

    /// Prepare the current view for a GPU without painting pixels, and publish its hits like a
    /// render. A layer that it cannot draw is left out of both, and listed with the reason in the
    /// header's `skipped`.
    pub fn gpu_frame(&mut self) -> Result<GpuFrame, Error> {
        self.gpu_frame_at_pitch(0.)
    }

    /// Install a regular Mercator grid of elevations in meters for WebGPU.
    /// Bounds are [west,south,east,north] in degrees at the outer sample centers.
    /// Rows run from north to south. Pass [0,0] and no samples to remove it.
    pub fn set_gpu_terrain(&mut self, bounds: [f64; 4], size: [usize; 2], samples: Vec<f32>) -> Result<(), Error> {
        self.gpu.host_grid = if size == [0, 0] && samples.is_empty() {
            None
        } else {
            Some(Arc::new(camera::HeightField::new(bounds, size, samples)?))
        };
        self.gpu.surface = None;
        // Only without terrain does a tilted map show all that is in view.
        self.refresh_style_projection();
        Ok(())
    }

    /// Forget what the executor holds, so that the next frame is complete. Call it when the device is lost, when a
    /// frame could not be uploaded, or before another executor takes over. Tiles, labels and fades stay.
    pub fn reset_gpu(&mut self) {
        self.settle_hits();
        self.gpu = gpu_settings(std::mem::take(&mut self.gpu));
    }

    /// Whether buildings hide the circles and labels that stand behind them in layers above. In GL JS, and by default,
    /// they do not. One that stands in a building is only hidden by others.
    pub fn hide_marks_behind_buildings(&mut self, hide: bool) {
        if hide != self.gpu.hides_marks {
            // The hits of frames in use, and those to come, have different numbers.
            self.settle_hits();
            self.gpu.hits.clear();
            self.gpu.hides_marks = hide;
        }
    }

    /// Tilt the view by 0 to 85 degrees, or up to 60 with terrain or a projected view, before asking for its needs, since it then shows more.
    /// False means the CPU needs the separate software perspective pass, or that the pitch is out of range.
    pub fn set_gpu_pitch(&mut self, pitch: f64) -> bool {
        self.gpu.drapes = false;
        self.tilt(pitch)
    }

    fn tilt(&mut self, pitch: f64) -> bool {
        self.gpu_view = true;
        let previous = self.pitch;
        if !self.set_pitch(pitch) {
            return false;
        }
        if let Some(ActiveProjection::Projected(view, warp)) = self.projection.active() {
            let supported = !view.tiled && view.margin == 0;
            let larger = self.has_old_picture();
            if supported && (larger || !warp.has_crs_pitch(pitch)) {
                self.set_projected_view(&view.clone()).expect("previously validated projected view");
            }
            return (pitch == 0. || supported)
                && !self.lifts_ground()
                && (!supported || !self.needs_software_surface(pitch != 0.));
        }
        if pitch == previous {
            // An edit can also add terrain to a tilted map or remove it.
            let (view, tilted) = match self.projection.active() {
                Some(ActiveProjection::Globe { view, warp }) => (*view, warp.globeness() == 0.),
                _ => (self.view, false),
            };
            let larger = self.has_old_picture();
            if self.tilts_flat_map(&view) != tilted || larger {
                self.refresh_style_projection();
            }
        }
        let tilted = matches!(self.projection.active(), Some(ActiveProjection::Globe { .. }));
        let globe = self.active_warp().is_some_and(|w| w.globeness() > 0.);
        !self.lifts_ground()
            && (tilted || (pitch == 0. && self.transform.reach.is_none()))
            && (self.tiled() || self.transform.identity || !self.needs_software_surface(globe))
    }

    // The ordinary CPU renderer tilts buildings in Mercator only when `cpu-extrusion` is enabled.
    // Height-mode lines need the mesh pass even when there is no elevation grid.
    fn needs_software_surface(&self, project_buildings: bool) -> bool {
        let project_buildings = project_buildings || !cfg!(feature = "cpu-extrusion");
        let eval = self.eval_context(self.transform.zoom);
        self.style.layers.iter().any(|layer| {
            ((project_buildings && *layer.layer_type() == LayerType::FillExtrusion)
                || self.line_height(layer).is_some())
                && !layer.is_hidden(&eval)
        })
    }

    /// Tilt the view by 0 to 85 degrees towards what is at its top, or to 60 with terrain or in a projected CRS.
    pub fn gpu_frame_at_pitch(&mut self, pitch: f64) -> Result<GpuFrame, Error> {
        self.set_gpu_pitch(pitch);
        self.settle_gpu_ground();
        if !self.frame_needs().is_empty() {
            return Err(Error::NotReady);
        }
        self.fades = None;
        self.raster_fades = None;
        let result = self.gpu_frame_with_clocks(pitch, None, None);
        if result.is_ok() {
            self.evict(0);
        }
        result
    }

    /// Prepare successive frames of an animated view, like [`Self::render_frame_ms`]: labels and raster tiles fade,
    /// and paint follows its transitions. It shows what is there while [`Self::needs`] is nonempty, and keeps the
    /// cached tiles needed by tickets `oldest` and later. The header's `pending` asks for another frame.
    pub fn gpu_frame_ms(
        &mut self,
        pitch: f64,
        oldest: u64,
        now_ms: Option<f64>,
        symbol_fade_duration: f64,
    ) -> Result<GpuFrame, Error> {
        self.set_gpu_pitch(pitch);
        self.settle_gpu_ground();
        let now_ms = now_ms.filter(|t| t.is_finite());
        let symbol_time =
            now_ms.map(|t| t / symbol_fade_duration).filter(|t| t.is_finite() && symbol_fade_duration > 0.);
        let needs = self.frame_needs();
        self.preview = !needs.is_empty();
        self.glyph_preview = needs.glyph_only;
        // The fades of the CPU's frames go on here, but its pixels do not.
        self.invalidate_frame();
        let result = self.gpu_frame_with_clocks(pitch, now_ms, symbol_time);
        self.preview = false;
        self.glyph_preview = false;
        if result.is_ok() {
            self.evict(oldest.min(self.clock));
        }
        result
    }

    fn gpu_frame_with_clocks(
        &mut self,
        pitch: f64,
        now_ms: Option<f64>,
        symbol_time: Option<f64>,
    ) -> Result<GpuFrame, Error> {
        let flat_camera =
            self.lifts_ground() || matches!(self.projection.active(), Some(ActiveProjection::Projected(..)));
        let most = if flat_camera { 60. } else { crate::MAX_PITCH };
        if !(0.0..=most).contains(&pitch) {
            return Err(Error::Unsupported(format!("GPU pitch must be in 0..={most} degrees for this view")));
        }
        if self.turns_screen() && self.lifts_ground() {
            return unsupported("a roll with terrain");
        }
        let margin = self.active_warp().map_or(self.view.margin != 0, |warp| warp.margin != 0);
        if margin {
            return unsupported("a margin");
        }
        if let Some(ActiveProjection::Projected(view, _)) = self.projection.active() {
            if view.tiled && self.lifts_ground() {
                return unsupported("a projected tile with terrain");
            }
            if view.tiled && pitch != 0. {
                return unsupported("a projected tile with pitch");
            }
        }
        // Without a time, show the values that paint transitions lead to.
        self.step_paint_transitions(now_ms);
        self.glyphs.store.settle();
        let mut meshes = std::mem::take(&mut self.gpu);
        // A failed frame leaves what the executor holds as it was.
        let kept = meshes.sheet.wasteful().then(|| {
            let next = meshes.sheet.successor();
            (std::mem::replace(&mut meshes.sheet, next), meshes.sheet_room.take())
        });
        meshes.surface = self.terrain_surface(meshes.surface.take(), meshes.host_grid.as_ref());
        let (near, far) = meshes.ground();
        (meshes.grid, meshes.far) = (near.cloned(), far.cloned());
        let old = meshes.bent.take();
        if let Some(ActiveProjection::Globe { view, warp }) = self.projection.active()
            && warp.globeness() > 0.
            && (meshes.host_grid.is_none() || meshes.surface.is_some())
            && let Some(near) = meshes.grid.take()
        {
            let zoom = view.zoom.clamp(crate::tile::MIN_ZOOM, self.max_zoom);
            let (eye, far) = (bent::Eye::new(&View { zoom, ..*view }, warp), meshes.far.take());
            let old = old.filter(|old| old.is_of(&eye, &near, far.as_ref()));
            meshes.bent = old.or_else(|| Some(Arc::new(bent::Bent::new(eye, &near, far.as_ref())?)));
            if meshes.bent.is_some() {
                (meshes.grid, meshes.far) = (Some(near), far);
            }
        }
        meshes.sheet.begin();
        let old_sheet = kept.as_ref().and_then(|(_, room)| *room).map(|(id, _)| id);
        let mut fades = self.fades.take().filter(|_| symbol_time.is_some());
        let mut raster_fades = self.raster_fades.take().filter(|_| now_ms.is_some());
        let clocks = Clocks {
            labels: symbol_time.map(|t| (&mut **fades.get_or_insert_with(Default::default), t)),
            rasters: now_ms.map(|t| (&mut **raster_fades.get_or_insert_with(Default::default), t)),
        };
        let result = self.build_gpu_frame(&mut meshes, old_sheet, pitch, clocks);
        if let (Some(fades), Some(now)) = (&mut raster_fades, now_ms) {
            fades.prune(now, &self.style, &self.sources);
        }
        (self.fades, self.raster_fades) = (fades, raster_fades);
        if result.is_err() {
            meshes.sheet.roll_back();
            if let Some((sheet, room)) = kept {
                (meshes.sheet, meshes.sheet_room) = (sheet, room);
            }
        }
        self.gpu = meshes;
        let (bytes, index, inputs) = result?;
        self.add_hit_inputs(inputs);
        self.feature_index = index;
        Ok(bytes)
    }

    #[expect(clippy::type_complexity)]
    fn build_gpu_frame(
        &self,
        meshes: &mut Meshes,
        old_sheet: Option<u32>,
        pitch: f64,
        mut clocks: Clocks,
    ) -> Result<(GpuFrame, Option<Box<FeatureIndex>>, Option<deferred::Inputs>), Error> {
        let globe = match self.projection.active() {
            Some(ActiveProjection::Globe { view, warp }) => {
                if meshes.host_grid.is_some() && (meshes.bent.is_none() || meshes.surface.is_none()) {
                    return unsupported("a globe elevation grid outside the supported terrain coverage");
                }
                let zoom = view.zoom.clamp(crate::tile::MIN_ZOOM, self.max_zoom);
                Some((View { zoom, ..*view }, warp))
            }
            _ => None,
        };
        let bent = meshes.bent.clone();
        let held = meshes.picture.take();
        let seen = globe.as_ref().map(|(view, warp)| {
            let mut seen = render::globe::GlobeCamera::new(view, warp);
            if let Some(bent) = &bent {
                seen.aim(bent.focus());
            }
            seen
        });
        // The ground of a globe with terrain is painted as it is from above, and only then has heights.
        let picture = bent.as_ref().zip(globe.as_ref()).map(|(bent, (view, warp))| {
            let above = render::globe::GlobeCamera::from_above(view, warp, &bent.reach);
            let size = above.flat.pixel_size();
            let held = held.filter(|(of, _)| Arc::ptr_eq(of, bent)).map(|(_, picture)| picture);
            let picture = held.unwrap_or_else(|| Rc::new(Warp::from_above(view, warp.globeness(), size)));
            meshes.picture = Some((Arc::clone(bent), Rc::clone(&picture)));
            (above, picture)
        });
        let globe = globe.as_ref().map(|(_, warp)| match &picture {
            Some((above, warp)) => (above, warp),
            None => (seen.as_ref().expect("a globe"), *warp),
        });
        // Shapes are those of a flat map, which the shader puts on the globe. Hits are on the globe already.
        let projected =
            self.active_warp().filter(|_| globe.is_none()).map(|w| self.transform.reprojected(Rc::clone(w)));
        let transform =
            projected.as_ref().unwrap_or_else(|| globe.as_ref().map_or(&self.transform, |(globe, _)| &globe.flat));
        let on_globe = globe.as_ref().map(|(_, warp)| self.transform.reprojected(Rc::clone(warp)));
        let hit_ctx = on_globe.as_ref().map(|t| self.ctx_for(t));
        let air = self.active_warp().filter(|_| globe.is_some()).and_then(|warp| self.air(warp, transform.zoom));
        let globe = globe.map(|(globe, _)| globe);
        let [w, h] = transform.pixel_size();
        let clip = [0, 0, w, h];
        let mut ctx = self.ctx_for(transform);
        ctx.globe = globe;
        // Where buildings on uneven ground of a globe are.
        let seen = seen.as_ref().filter(|_| bent.is_some());
        let seen_ctx = seen.map(|seen| {
            let mut ctx = self.ctx_for(&seen.flat);
            ctx.globe = Some(seen);
            ctx
        });
        // Heatmaps of lines and areas on a tilted flat map lie on the ground, which the shader tilts.
        let above = globe.filter(|globe| globe.globeness == 0.).map(|globe| terrain::from_above(&globe.flat, pitch));
        let above_ctx = above.as_ref().zip(globe).map(|(above, globe)| {
            let mut ctx = self.ctx_for(above);
            ctx.globe = Some(globe);
            ctx
        });
        // And the circles there, whose shader has the globe.
        let flat_ctx = seen.map(|_| self.ctx_for(transform));
        let eval = self.eval_context(self.transform.zoom);
        let mut index = self.new_feature_index();
        if let Some(index) = &mut index {
            index.ground_margin = transform.ground_margin();
            // Only a layer that would be indexed whole is left out, so unlike on the CPU an edit
            // at rest still patches the last hits.
            index.defer = self.defer_hits && self.keep_buckets && self.paint_transitions.is_empty();
        }
        // Something has to stand there.
        let hides_marks = meshes.hides_marks
            && (self.style.layers.iter())
                .any(|layer| *layer.layer_type() == LayerType::FillExtrusion && !layer.is_hidden(&eval));
        if let Some(index) = &mut index {
            index.hides_marks = meshes.hides_marks;
        }
        let mut frame = FrameTiles::default();
        let mut clear = [0u8; 4];
        let mut tiles = Vec::new();
        let mut hits = HashMap::default();
        let (scene_grid, scene_far) = &meshes.scene_ground;
        let far_of = |far: &Option<FarGrid>| far.as_ref().map(|(grid, _)| Arc::as_ptr(grid));
        let same_far = far_of(scene_far) == far_of(&meshes.far);
        let (grid_patch, same_layout) = match (scene_grid, &meshes.grid) {
            (Some(old), Some(new)) if Arc::ptr_eq(old, new) => (None, same_far),
            (Some(old), Some(new)) if same_far && new.same_layout(old) => (new.changes(old), true),
            (None, None) => (None, true),
            _ => (None, false),
        };
        let previous_ground = (!same_layout || grid_patch.is_some()).then(|| camera::GroundChange {
            before: camera::Camera::new(transform, pitch, scene_grid.as_deref(), self.tiled())
                .with_far(scene_far.as_ref().map(|(grid, skip)| (&**grid, *skip))),
            patch: grid_patch,
        });
        let camera = camera::Camera::new(transform, pitch, meshes.grid.as_deref(), self.tiled())
            .with_far(meshes.far.as_ref().map(|(grid, skip)| (&**grid, *skip)));
        // The camera of labels and circles that stand on terrain. Those that lie on it are in the picture of the ground.
        let held = meshes.lifted.take();
        let mut projected_ground = None;
        let relief = if let (Some(bent), Some(ActiveProjection::Globe { view, .. })) = (&bent, self.projection.active())
        {
            let fits = |warp: &Rc<Warp>| matches!(warp.relief(), Some(Relief::Globe(old)) if Arc::ptr_eq(old, bent));
            let zoom = view.zoom.clamp(crate::tile::MIN_ZOOM, self.max_zoom);
            let new = || Warp::lifted(&View { zoom, ..*view }, pitch, Relief::Globe(Arc::clone(bent)));
            Some(held.filter(fits).unwrap_or_else(|| Rc::new(new())))
        } else if let (Some(t), Some(grid)) = (&projected, &meshes.grid)
            && !self.tiled()
            && self.has_terrain_marks(&ctx)
        {
            let same = |r: &Relief| matches!(r, Relief::Flat(flat) if flat.is_of(t, pitch, grid, None));
            held.filter(|warp| warp.relief().is_some_and(same)).or_else(|| {
                // Share the projected triangles with the terrain upload and hit index.
                let rows = projected_ground.insert(camera.ground_mesh(false));
                let flat = relief::Flat::projected(t, pitch, grid, Some(rows))?;
                Some(Rc::new(t.warp()?.with_relief(Relief::Flat(Box::new(flat)))))
            })
        } else {
            let flat = globe.is_none() && projected.is_none() && !self.tiled() && !self.transform.identity;
            meshes.grid.as_ref().filter(|_| flat).and_then(|near| {
                let far = meshes.far.as_ref();
                let same = |r: &Relief| matches!(r, Relief::Flat(flat) if flat.is_of(transform, pitch, near, far));
                held.filter(|warp| warp.relief().is_some_and(same)).or_else(|| {
                    let zoom = self.view.zoom.clamp(crate::tile::MIN_ZOOM, self.max_zoom);
                    let relief = Relief::Flat(relief::Flat::new(transform, pitch, near, far)?.into());
                    Some(Rc::new(Warp::lifted(&View { zoom, ..self.view }, pitch, relief)))
                })
            })
        };
        meshes.lifted.clone_from(&relief);
        let lifted = relief.as_ref().map(|warp| self.transform.reprojected(Rc::clone(warp)));
        let lift_ctx = lifted.as_ref().map(|t| self.ctx_for(t));
        let [view_w, view_h] = lifted.as_ref().map_or([w, h], Transform::pixel_size);
        let view_clip = [0, 0, view_w, view_h];
        // The positions of the layers whose hits are in the pixels of that camera.
        let mut lifted_hits = Vec::new();
        let mut drape = None;
        let mut line_rows = elevated::GLOBE_ROWS;
        // The layers that this frame leaves out, by their position, and why.
        let mut refused: HashMap<usize, &str> = HashMap::default();
        let mut effects = Vec::new();
        let mut extrusions = HashMap::default();
        // A transition also rules out the first stationary frame after it ends.
        let extrusion_frame = self.paint_transitions.is_empty().then(|| ExtrusionFrame {
            zoom: self.transform.zoom.to_bits(),
            bearing: self.transform.bearing_deg.to_bits(),
            states: self.feature_state.log.now(),
        });
        let reuse_styles = extrusion_frame.is_some() && extrusion_frame == meshes.extrusion_frame;
        let light = std::cell::OnceCell::new();
        let scene_light = || light.get_or_init(|| render::ExtrusionLight::new(self.style.light.as_deref(), &ctx));
        if (globe.is_none() && projected.is_none() && pitch != 0.) || meshes.grid.is_some() {
            if self.tiled() || self.transform.identity {
                return unsupported("pitch and terrain require a map viewport");
            }
            if projected.is_some() && camera.meter() == 0. {
                return unsupported("terrain without a valid projected center");
            }
            let mut buildings = false;
            for (i, layer) in self.style.layers.iter().enumerate() {
                if layer.is_hidden(&eval) {
                    continue;
                }
                let ty = layer.layer_type();
                let layer_traits = crate::layer_traits::traits(ty);
                match ty {
                    // Without ground layers, one color needs no picture of the ground.
                    LayerType::Background if i == 0 && render::background::clear(layer, &ctx, w, h).is_some() => {}
                    LayerType::Background if !buildings => drape = Some(camera.drape()),
                    LayerType::Background => _ = refused.insert(i, "ground layers above extrusions"),
                    LayerType::Line if self.line_height(layer).is_some() => {}
                    LayerType::FillExtrusion => {
                        buildings = true;
                        if scene_light().shadow > 0.
                            || layer.paint_properties().is_set("fill-extrusion-ambient-occlusion-ground-intensity")
                        {
                            drape = Some(camera.drape());
                        }
                    }
                    // Surface marks (`circle`, `symbol`) use the same depth-tested ground and
                    // inverse projection as roads, even when listed after a building.
                    LayerType::Circle if relief.is_some() && !render::circle::gpu::on_ground(layer, &ctx)[0] => {}
                    LayerType::Symbol if relief.is_some() && !has_symbol_pass(layer, &ctx, true) => {}
                    _ if layer_traits.drawn && !layer_traits.surface => drape = Some(camera.drape()),
                    _ if layer_traits.clipped_to_tiles && !buildings => drape = Some(camera.drape()),
                    _ if layer_traits.clipped_to_tiles => _ = refused.insert(i, "ground layers above extrusions"),
                    _ if layer_traits.projects && !layer_traits.queryable && !buildings => {
                        drape = Some(camera.drape());
                    }
                    _ => _ = refused.insert(i, "this layer type with pitch or terrain"),
                }
            }
            if let Some(bent) = &bent {
                drape = Some(camera.drape());
                let levels = 1 + usize::from(meshes.far.is_some());
                tiles.extend((0..levels).map(|level| ((TERRAIN, render::dummy_tile()), Part::Grid(level, None))));
                if let Some(idx) = &mut index {
                    idx.bent_terrain(Arc::clone(bent), camera.drape());
                }
            } else if let Some(view) = camera.grid_view() {
                let far = meshes.far.as_ref().and_then(|(grid, _)| Some((Arc::clone(grid), camera.far_view()?)));
                let near = (Arc::clone(meshes.grid.as_ref().expect("a grid")), view);
                let grids: Vec<_> = std::iter::once(near).chain(far).collect();
                let part = |(level, (_, view)): (usize, &(_, camera::GridView))| {
                    ((TERRAIN, render::dummy_tile()), Part::Grid(level, Some(*view)))
                };
                tiles.extend(grids.iter().enumerate().map(part));
                if let Some(idx) = &mut index {
                    idx.grid_terrain(grids, drape);
                }
            } else {
                let ground = projected_ground.unwrap_or_else(|| camera.ground_mesh(drape.is_some()));
                if let Some(idx) = &mut index {
                    idx.terrain(&ground, drape);
                }
                if !ground.is_empty() {
                    tiles.push((
                        (TERRAIN, render::dummy_tile()),
                        Part::Buildings(Buildings::flat(Surface::new(ground.into()))),
                    ));
                }
            }
        }
        if globe.is_some() {
            for (i, layer) in self.style.layers.iter().enumerate() {
                if !render::globe::GlobeCamera::draws(layer.layer_type()) {
                    refused.insert(i, "this layer type on a globe");
                }
            }
        }
        // All labels compete for room, so they are placed before any layer is prepared.
        let symbols = |(i, l): (usize, &Layer)| {
            *l.layer_type() == LayerType::Symbol && !l.is_hidden(&eval) && !refused.contains_key(&i)
        };
        if let Some((fades, _)) = &mut clocks.rasters {
            fades.pending = false;
        }
        let mut skipped = Vec::new();
        if globe.is_some_and(|globe| globe.globeness > 0.)
            && bent.is_none()
            && !self.preview
            && self.terrain_source().is_some()
        {
            skipped.push(
                json!({"layer":"terrain","reason":"terrain on a globe seen from so far away or so close to a pole"}),
            );
        }
        let sky = self.active_warp().and_then(|warp| {
            let (sky, view) = self.sky(transform.zoom)?;
            sky.gpu_sky(warp.size, &view, warp)
        });
        let visible: Vec<_> = self.style.layers.iter().map(|layer| !layer.is_hidden(&eval)).collect();
        let mut fog = self.active_warp().zip(globe).and_then(|(warp, globe)| {
            let (before, sky, view, opacity) = self.fog(&visible, transform.zoom)?;
            static BLANK: std::sync::OnceLock<Arc<Texture>> = std::sync::OnceLock::new();
            let blank = BLANK.get_or_init(|| Arc::new(Texture::from_premultiplied(1, 1, vec![[0; 4]], false)));
            let pictures = globe.ground().into_iter().map(|tile| {
                let picture = Picture {
                    pixels: Pixels::Image(Arc::clone(blank), 0),
                    nearest: true,
                    vertices: Vec::new(),
                    place: [0.; 2],
                    under: None,
                    owner: None,
                    globe: Some(globe.numbers(&tile, [0.; 2])),
                    flat: Some(render::gpu::placement(&ctx, &tile, [0.; 2])),
                };
                (None, picture)
            });
            let numbers = sky.gpu_fog(warp.size, &view, warp, opacity);
            Some((before, ((FOG, render::dummy_tile()), Part::Pictures("fog", pictures.collect(), numbers))))
        });
        // The layers that are drawn apart and then put on the others.
        let mut composites = HashMap::default();
        let shared = Shared::new(&self.feature_state.log, &mut meshes.sheet);
        let mut covers: Vec<Vec<RenderTile>> = Vec::new();
        let mut out = Writer::default();
        let mut samples = Vec::new();
        let world_owner = projected.as_ref().and_then(|t| t.warp()).filter(|w| !w.all_valid).map(|_| {
            covers.push(Vec::new());
            [0, 1]
        });
        // Labels are on the globe or the terrain already. A globe with terrain has both cameras, and the other one is that
        // of the picture of the ground.
        let label_ctx = lift_ctx.as_ref().or(hit_ctx.as_ref()).unwrap_or(&ctx);
        let mut placed = (self.style.layers.iter().enumerate().any(symbols)
            || clocks.labels.as_ref().is_some_and(|(fades, _)| fades.has_history()))
        .then(|| self.place_symbols(label_ctx, &mut frame, true));
        if let (Some(placed), Some((fades, time))) = (&mut placed, &mut clocks.labels) {
            fades.update(*time, &self.transform, &self.style, placed, self.preview);
        }
        let labels_fade = clocks.labels.as_ref().is_some_and(|(fades, _)| fades.pending);
        for (i, layer) in self.style.layers.iter().enumerate() {
            tiles.extend(fog.take_if(|(before, _)| *before == i).map(|(_, part)| part));
            // Labels of a hidden layer can still fade out.
            let leaving = *layer.layer_type() == LayerType::Symbol
                && labels_fade
                && placed.as_ref().is_some_and(|p| p.leaders[layer.layout_zoom_group_index()].is_some());
            if layer.is_hidden(&eval) && !leaving {
                continue;
            }
            let (opacity, blend) = (self.layer_opacity(layer).unwrap_or(1.), self.layer_blend(layer));
            if opacity == 0. {
                continue;
            }
            let before = tiles.len();
            let mut prepare = || {
                if let Some(what) = refused.get(&i) {
                    return unsupported(what);
                }
                if *layer.layer_type() == LayerType::Symbol
                    && let Some(batch) = layer.source().and_then(|s| self.sources.get(s)).and_then(|s| s.batch())
                {
                    batch.label_placement(&self.projection, layer, &ctx, index.is_some())?;
                }
                let Some(input) = self.layer_input(layer, placed.as_ref()) else { return Ok(()) };
                match input {
                    LayerInput::Background => {
                        if globe.is_some_and(|globe| !globe.covers_view)
                            && let Some(color) = render::background::paint(layer, &ctx)
                        {
                            tiles.push(((layer.index, render::dummy_tile()), Part::Globe(color)));
                            return Ok(());
                        }
                        if i == 0
                            && let Some(color) = render::background::clear(layer, &ctx, w, h)
                        {
                            clear = color;
                            return Ok(());
                        }
                        let part = match render::background::solid_color(layer, &ctx, w, h) {
                            Some(color) => Part::Background(color),
                            None => {
                                Part::Sheets(render::background::gpu::prepare(layer, &ctx, &self.transform, &shared))
                            }
                        };
                        tiles.push(((layer.index, render::dummy_tile()), part));
                    }
                    LayerInput::Batch(batch) if *layer.layer_type() == LayerType::Circle => {
                        let warp = batch.warp(&self.projection)?;
                        crate::batch::style::validate_layer(layer, &ctx, index.is_some())?;
                        let place = crate::batch::Placement::new(warp, warp.middle())?;
                        let (rows, hits) = render::circle::gpu::batch(batch, layer, &ctx, place, clip, index.is_some());
                        if let (Some(index), Some(hits)) = (&mut index, hits) {
                            index.batch_layer(layer, clip, hits);
                        }
                        if !rows.is_empty() {
                            tiles.push(((layer.index, render::dummy_tile()), Part::Circles(rows, false)));
                        }
                    }
                    LayerInput::Batch(batch) => {
                        let held = |chunk| meshes.live.get(&(layer.index, chunk)).map(|(_, held)| held);
                        let (view, query) = (&self.projection, index.is_some());
                        let (shapes, hits) =
                            meshes.batches.prepare(batch, layer, &ctx, view, clip, &shared, held, query)?;
                        if let (Some(index), Some(hits)) = (&mut index, hits) {
                            index.batch_layer(layer, clip, hits);
                        }
                        tiles.extend(shapes.into_iter().map(|s| ((layer.index, s.tile), Part::Shapes(None, s.into()))));
                    }
                    LayerInput::Features { name, src } => {
                        let resolved = frame.get(self, name, src);
                        if projected.is_some()
                            && (self.line_height(layer).is_some() || *layer.layer_type() == LayerType::FillExtrusion)
                        {
                            if camera.tiled {
                                return unsupported("3D geometry in a projected tile");
                            }
                            if camera.meter() == 0. {
                                return unsupported("3D geometry without a valid projected center");
                            }
                        }
                        if let Some(mode) = self.line_height(layer) {
                            if camera.tiled || transform.identity {
                                return unsupported("elevated lines require a map viewport");
                            }
                            let ctx = seen_ctx.as_ref().unwrap_or(&ctx);
                            let [width, height] = ctx.transform.pixel_size();
                            let bounds = (width, height, [0, 0, width, height]);
                            let rows = self.with_tiles(resolved, ctx, src, layer, bounds, |tiles| {
                                let once = ctx
                                    .globe
                                    .filter(|g| g.globeness > 0.)
                                    .map(|g| g.shown_once(&resolved.tiles, tiles));
                                elevated::lines(
                                    layer,
                                    mode,
                                    ctx,
                                    once.as_deref().unwrap_or(tiles),
                                    &camera,
                                    index.as_deref_mut(),
                                    &mut line_rows,
                                )
                            })?;
                            if !rows.is_empty() {
                                tiles.push((
                                    (layer.index, render::dummy_tile()),
                                    Part::Buildings(Buildings::flat(rows)),
                                ));
                            }
                            return Ok(());
                        }
                        if *layer.layer_type() == LayerType::FillExtrusion {
                            // A tilted flat map has the same camera as one with terrain, and can keep the same meshes.
                            if let Some(globe) = globe.filter(|globe| globe.globeness > 0.) {
                                let ctx = seen_ctx.as_ref().unwrap_or(&ctx);
                                let found = self.with_tiles(resolved, ctx, src, layer, (w, h, clip), |tiles| {
                                    let tiles = globe.shown_once(&resolved.tiles, tiles);
                                    render::globe_extrusions(
                                        layer,
                                        ctx,
                                        &tiles,
                                        clip,
                                        &camera,
                                        scene_light(),
                                        Some(&shared),
                                        index.as_deref_mut(),
                                        None,
                                    )
                                })?;
                                let part =
                                    |b: render::GlobeBuildings| ((layer.index, b.tile), Part::GlobeBuildings(b.into()));
                                tiles.extend(found.into_iter().map(part));
                                return Ok(());
                            }
                            let (scenes, ao, wall) =
                                self.with_tiles(resolved, &ctx, src, layer, (w, h, clip), |tiles| {
                                    render::gpu_extrusions(
                                        layer,
                                        &ctx,
                                        tiles,
                                        clip,
                                        &camera,
                                        previous_ground.as_ref(),
                                        scene_light(),
                                        reuse_styles,
                                        &shared,
                                        |tile| {
                                            let key = (layer.index, *tile);
                                            // Keep the last successful frame intact while later layers can fail.
                                            // gpu_extrusions validates before calling us, so the final layer
                                            // can still reuse exclusive style and picking buffers in place.
                                            if i + 1 == self.style.layers.len() {
                                                meshes.extrusions.remove(&key)
                                            } else {
                                                meshes.extrusions.get(&key).cloned()
                                            }
                                        },
                                        index.as_deref_mut(),
                                    )
                                })?;
                            for render::TileMesh { tile, tilt, pixels, mesh: scene, patches, pattern } in scenes {
                                let [faces, mask, patch] = patches;
                                if !scene.rows.is_empty() {
                                    let view = (!pixels).then_some(tilt);
                                    let rows = scene.patterns.clone();
                                    let pattern = pattern.map(|view| Patterned { rows, patch, view }.into());
                                    let rows = scene.rows.clone();
                                    let part = Part::Buildings(Buildings {
                                        rows,
                                        view,
                                        ground: None,
                                        wall,
                                        patch: faces,
                                        pattern,
                                    });
                                    tiles.push(((layer.index, tile), part));
                                }
                                if !scene.effects.is_empty() {
                                    let ground = Ground { layer: layer.index, contacts: scene.contacts, ao };
                                    let part = Part::Buildings(Buildings {
                                        rows: scene.effects.clone(),
                                        view: Some(tilt),
                                        ground: Some(ground),
                                        wall: [0.; 3],
                                        patch: mask,
                                        pattern: None,
                                    });
                                    effects.push(((GROUND_EFFECTS, tile), part));
                                }
                                if !pixels {
                                    extrusions.insert((layer.index, tile), scene);
                                }
                            }
                            return Ok(());
                        }
                        let held = |tile| meshes.live.get(&(layer.index, tile)).map(|(_, held)| held);
                        shared.editable.set(matches!(src.data, Data::GeoJson { .. }));
                        if *layer.layer_type() == LayerType::Heatmap {
                            let heat = self.with_tiles(resolved, &ctx, src, layer, (w, h, clip), |tiles| {
                                // Of a tile behind the globe, each copy has the lines and areas of its own side.
                                let in_view = above_ctx.as_ref().or(hit_ctx.as_ref()).map(|ctx| (ctx, tiles));
                                let once = globe.map(|globe| {
                                    let mut left = resolved.tiles.clone();
                                    globe.once(&mut left);
                                    tiles.iter().filter(|tf| left.contains(&tf.tile)).copied().collect::<Vec<_>>()
                                });
                                let tiles = once.as_deref().unwrap_or(tiles);
                                let previous = meshes
                                    .heatmaps
                                    .get(&layer.index)
                                    .zip(meshes.numbers.get(&layer.index).map(|(_, _, words)| words.as_slice()));
                                gpu_heatmap(layer, (&ctx, tiles), in_view, clip, &shared, held, previous)
                            })?;
                            let Some((mut shapes, heat)) = heat else { return Ok(()) };
                            shapes.iter_mut().for_each(|s| s.intensity = Some(heat.intensity));
                            tiles.extend(
                                shapes.into_iter().map(|s| ((layer.index, s.tile), Part::Shapes(None, s.into()))),
                            );
                            tiles.push(((layer.index, render::dummy_tile()), Part::Heatmap(heat)));
                            return Ok(());
                        }
                        let mut in_pixels = Vec::new();
                        let shrinks = lift_ctx.as_ref().filter(|_| *layer.layer_type() == LayerType::Circle);
                        let shrinks = shrinks.and_then(|_| match render::circle::gpu::on_ground(layer, &ctx) {
                            [true, _] => None,
                            [false, shrinks] => Some(shrinks),
                        });
                        // Where the hits are, if not on the flat map.
                        let hit_ctx = lift_ctx.as_ref().filter(|_| shrinks.is_some()).or(hit_ctx.as_ref());
                        let (clip_of_hits, camera) = match shrinks {
                            Some(_) => (view_clip, relief.as_ref()),
                            None => (clip, None),
                        };
                        let shapes = self.with_tiles(resolved, &ctx, src, layer, (w, h, clip), |tiles| {
                            let once = globe.map(|globe| globe.shown_once(&resolved.tiles, tiles));
                            let all = tiles;
                            let tiles = once.as_deref().unwrap_or(tiles);
                            let shapes = match layer.layer_type() {
                                LayerType::Fill => render::fill::gpu::prepare(layer, &ctx, tiles, clip, &shared, held)?,
                                LayerType::Circle => {
                                    use render::circle::gpu::{Prepared, on_ground, prepare};
                                    let flat = flat_ctx.as_ref().filter(|_| shrinks.is_some());
                                    let flat = flat.unwrap_or(&ctx);
                                    // What is on the ground of the picture has the size that it has from above.
                                    let on_ground = globe.map(|_| on_ground(layer, flat));
                                    // Of a tile behind the globe, each copy has the points of its own side.
                                    let in_view = (hit_ctx.unwrap_or(&ctx), all, clip_of_hits);
                                    let hits = index.as_deref_mut();
                                    match prepare(layer, (flat, tiles, clip), in_view, &shared, held, hits)? {
                                        Prepared::Tiles(mut shapes) => {
                                            let on_ground = on_ground.map(|on| on.map(|on| on || bent.is_some()));
                                            shapes.iter_mut().for_each(|s| s.on_ground = on_ground);
                                            shapes
                                        }
                                        Prepared::Pixels(_) if on_ground.is_some_and(|[flat, _]| flat) => {
                                            return unsupported(
                                                "circles on the ground of a globe, sorted across tiles",
                                            );
                                        }
                                        Prepared::Pixels(rows) => {
                                            in_pixels = rows;
                                            if let Some(index) = index.as_mut().filter(|_| shrinks.is_some()) {
                                                index.set_upright();
                                            }
                                            return Ok(Vec::new());
                                        }
                                    }
                                }
                                LayerType::Line => {
                                    let max_zooms = (src.line_maxzoom().unwrap_or(22), self.max_zoom);
                                    render::line::gpu::prepare(layer, &ctx, tiles, clip, &shared, held, max_zooms)?
                                }
                                _ => return unsupported("this feature layer type"),
                            };
                            if let Some(index) = &mut index {
                                let old = meshes.hits.get(&layer.index);
                                let cover = &resolved.tiles;
                                let (ctx, clip) = (hit_ctx.unwrap_or(&ctx), clip_of_hits);
                                // Which pixels each tile has takes time, so it waits until something needs them.
                                let of_tiles = |f: &mut dyn FnMut(&[render::TileFeatures])| match hit_ctx {
                                    Some(ctx) => {
                                        self.with_tiles(resolved, ctx, src, layer, (clip[2], clip[3], clip), f)
                                    }
                                    None => f(all),
                                };
                                let hit = layer_hits(
                                    index,
                                    (i, layer),
                                    ctx,
                                    &of_tiles,
                                    (clip, camera),
                                    (&shapes, cover),
                                    old,
                                );
                                if shrinks.is_some() {
                                    lifted_hits.push(i);
                                }
                                hits.insert(layer.index, hit);
                            }
                            Ok::<_, Error>(shapes)
                        })?;
                        if !in_pixels.is_empty() {
                            tiles.push((
                                (layer.index, render::dummy_tile()),
                                Part::Circles(in_pixels, shrinks.is_some()),
                            ));
                        }
                        if let Some(shrinks) = shrinks {
                            let part = |s: TileShapes| ((layer.index, s.tile), Part::Lifted(s.into(), shrinks));
                            tiles.extend(shapes.into_iter().map(part));
                            return Ok(());
                        }
                        if shapes.iter().any(|shapes| shapes.owned) && !covers.contains(&resolved.tiles) {
                            covers.push(resolved.tiles.clone());
                        }
                        let cover = covers.iter().position(|cover| *cover == resolved.tiles);
                        let owner = |shapes: &TileShapes| {
                            let tile = resolved.tiles.iter().position(|t| *t == shapes.tile)?;
                            shapes.owned.then_some([cover?, tile + 1])
                        };
                        tiles.extend(
                            shapes.into_iter().map(|s| ((layer.index, s.tile), Part::Shapes(owner(&s), s.into()))),
                        );
                    }
                    LayerInput::Symbols { placed, group } => {
                        let buckets = &placed.layers[group].1;
                        // Those that fade out are not among the shown ones.
                        let shown = if labels_fade { None } else { placed.shown.get(group) };
                        let places = (&placed.placements[group][..], shown);
                        let labels = gpu_labels(
                            layer,
                            label_ctx,
                            match globe {
                                Some(globe) => LabelGround::Globe(globe, &ctx, bent.is_some()),
                                None if lift_ctx.is_some() => LabelGround::Picture(&ctx, (w, h)),
                                None => LabelGround::None,
                            },
                            ((view_w, view_h), hides_marks),
                            buckets,
                            places,
                            &mut shared.sheet.borrow_mut(),
                        )?;
                        tiles.extend(labels.into_iter().map(|l| ((layer.index, l.tile), Part::Labels(l.into()))));
                        if let Some(debug) = placed.debug.get(group)
                            && let Some(picture) = crate::symbol::draw::gpu::collision_debug(label_ctx, debug, (w, h))
                        {
                            // Opaque, with the colors as they are.
                            let numbers = vec![1., 0., 1., 0., 1., 1., 0., 0.];
                            let part = Part::Pictures("raster", vec![(None, picture)], numbers);
                            tiles.push(((layer.index, render::dummy_tile()), part));
                        }
                        if let Some(index) = &mut index {
                            let size = ((view_w, view_h), view_clip);
                            self.index_symbols(index, layer, label_ctx, &mut frame, (placed, group), size);
                            if lift_ctx.is_some() {
                                index.set_upright();
                            }
                        }
                    }
                    LayerInput::Raster | LayerInput::Dem => {
                        let Some(src) = layer.source().and_then(|s| self.sources.get(s)) else { return Ok(()) };
                        let animation = clocks.rasters.as_mut().map(|(fades, now)| (&mut **fades, *now));
                        if let Some(warp) = projected.as_ref().and_then(|t| t.warp()) {
                            let start = out.len();
                            let (pictures, numbers, bounds, cover) = if *layer.layer_type() == LayerType::Raster {
                                let Some(params) = render::raster_layer::RasterParams::new(layer, &ctx) else {
                                    return Ok(());
                                };
                                let (pictures, bounds) = match &src.data {
                                    Data::Image { coordinates, texture: Some(Some(tex)), .. } => {
                                        params.projected_image(warp, coordinates, tex, &mut out.payload)
                                    }
                                    Data::Tiled(_) => {
                                        let input = self.resolve_raster(src, i, params.fade_duration, animation);
                                        let tiles: Vec<_> = input.textures().collect();
                                        if tiles.is_empty() {
                                            return Ok(());
                                        }
                                        params.projected_tiles(warp, &tiles, &input.fades, &mut out.payload)
                                    }
                                    _ => return Ok(()),
                                };
                                (pictures, params.numbers(), bounds, Vec::new())
                            } else {
                                let Some((pictures, numbers, cover)) =
                                    self.gpu_pictures(layer, &ctx, src, (w, h), i, animation)
                                else {
                                    return Ok(());
                                };
                                if pictures.is_empty() {
                                    return Ok(());
                                }
                                let bounds = render::gpu_samples(warp, &cover, &mut out.payload);
                                (pictures, numbers, bounds, cover)
                            };
                            let kind = match layer.layer_type() {
                                LayerType::Raster => "raster",
                                LayerType::Hillshade => "hillshade",
                                _ => "relief",
                            };
                            let pictures: Vec<_> = pictures
                                .into_iter()
                                .enumerate()
                                .filter_map(|(i, mut p)| {
                                    let tile = if let Some(owner) = p.owner {
                                        cover.iter().position(|t| *t == owner)?
                                    } else {
                                        i
                                    };
                                    let [l, t, r, b] = *bounds.get(tile)?;
                                    if r <= l || b <= t {
                                        return None;
                                    }
                                    p.vertices = [[l, t], [r, t], [l, b], [l, b], [r, t], [r, b]]
                                        .map(|[x, y]| [x as f32, y as f32, 0., 0., 1.])
                                        .into();
                                    p.flat = None;
                                    Some((Some([samples.len(), tile + 1]), p))
                                })
                                .collect();
                            if pictures.is_empty() {
                                out.payload.truncate(start);
                            } else {
                                samples.push(Cover::Samples { pixels: start, uv: true });
                                tiles.push((
                                    (layer.index, render::dummy_tile()),
                                    Part::Pictures(kind, pictures, numbers),
                                ));
                            }
                            return Ok(());
                        }
                        let Some((pictures, numbers, cover)) =
                            self.gpu_pictures(layer, &ctx, src, (w, h), i, animation)
                        else {
                            return Ok(());
                        };
                        if pictures.is_empty() {
                            return Ok(());
                        }
                        let kind = match layer.layer_type() {
                            LayerType::Raster => "raster",
                            LayerType::Hillshade => "hillshade",
                            _ => "relief",
                        };
                        if pictures.iter().any(|p| p.owner.is_some()) && !covers.contains(&cover) {
                            covers.push(cover.clone());
                        }
                        let set = covers.iter().position(|c| *c == cover);
                        let owner = |p: &Picture| Some([set?, cover.iter().position(|t| Some(*t) == p.owner)? + 1]);
                        let pictures = pictures.into_iter().map(|p| (owner(&p), p)).collect();
                        tiles.push(((layer.index, render::dummy_tile()), Part::Pictures(kind, pictures, numbers)));
                    }
                    #[cfg(feature = "custom-layers")]
                    LayerInput::Custom(custom, name, src) => {
                        if self.has_painter(custom) {
                            return unsupported("a custom layer that only draws on the CPU");
                        }
                        if lift_ctx.is_some() || bent.is_some() {
                            return unsupported("custom layers on terrain");
                        }
                        let ctx = hit_ctx.as_ref().unwrap_or(&ctx);
                        let resolved = frame.get(self, name, src);
                        let rows = self.with_tiles(resolved, ctx, src, layer, (w, h, clip), |tiles| {
                            self.custom_layer_quads(custom, layer, ctx, tiles, clip)
                        });
                        if !rows.is_empty() {
                            tiles.push(((layer.index, render::dummy_tile()), Part::Quads(rows)));
                        }
                    }
                    LayerInput::Unsupported => return unsupported("this layer type"),
                }
                Ok(())
            };
            match prepare() {
                Err(Error::Unsupported(reason)) => {
                    tiles.truncate(before);
                    hits.remove(&layer.index);
                    skipped.push(json!({"layer":layer.id(),"reason":reason}));
                }
                result => result?,
            }
            if opacity < 1. || blend != LayerBlend::Normal {
                composites.insert(layer.index, (opacity, blend));
            }
        }
        tiles.extend(fog.map(|(_, part)| part));
        // A single max mask for all casters, including layers above the first.
        if !effects.is_empty() {
            let first = tiles
                .iter()
                .position(|((id, _), p)| *id != TERRAIN && matches!(p, Part::Buildings(..) | Part::GlobeBuildings(_)))
                .unwrap_or(tiles.len());
            tiles.splice(first..first, effects);
        }
        meshes.scene_ground = (meshes.grid.clone(), meshes.far.clone());
        meshes.extrusions = extrusions;
        meshes.extrusion_frame = extrusion_frame;
        let mut inputs = index.as_mut().and_then(|index| {
            index.finish();
            index.set_clip(clip);
            let transform = on_globe.as_ref().or(projected.as_ref()).unwrap_or(&self.transform);
            self.defer_hits(index, (transform, (w, h), false), frame, false)
        });
        if let (Some(inputs), Some(camera)) = (&mut inputs, &lifted) {
            inputs.lift(lifted_hits, camera.clone(), (view_w, view_h));
        }
        if let Some(inputs) = &inputs {
            for LayerHits { index, .. } in hits.values_mut() {
                if let Indexed::Later(id) = index {
                    *id = inputs.id();
                }
            }
        }

        // The rest cannot fail. Only now change what the executor is told to hold.
        meshes.hits = hits;
        let scene = parts::Scene {
            ctx: &ctx,
            tilt: camera.drape().parameters,
            light: &scene_light,
            relief: relief.as_deref(),
            bent: bent.as_deref(),
            span_tilt: above.as_ref().map(|above| {
                let [w, h] = above.pixel_size().map(|size| size as f64 / 2.);
                let [sin, cos, focal, _] = camera::Camera::new(transform, pitch, None, false).drape().parameters;
                let roll = (self.transform.roll_deg - (self.transform.roll_deg / 360.).round() * 360.).to_radians();
                [sin, cos, focal, w, h, (roll / 4.).tan()]
            }),
            projected: projected.is_some(),
            world_owner,
            covers: covers.len(),
            clip,
            view_clip,
            clear,
        };
        let mut changes = parts::Changes::new(meshes, out, old_sheet);
        let mut last = None;
        for (key, part) in tiles {
            if last.replace(key.0) != Some(key.0) {
                let outside = matches!(&part, Part::Shapes(_, s) if s.outline == Outline::Outside);
                changes.begin_layer(key.0, outside || matches!(part, Part::Globe(_)));
            }
            changes.add(&scene, key, part);
        }
        let groups = changes.finish_layers(globe, &composites);
        let unused_images = changes.drop_unused();
        let parts::Changes { mut out, creates, grows, resizes, mut draws, drops, images, .. } = changes;
        if let Some(sky) = sky {
            draws.push(Draw::Other(json!({"kind":"sky","mesh":0,"clip":view_clip,"upright":true,"toScreen":[1,1,0,0],"mark":0,"pieces":[],"sky":sky})));
        }
        if let Some(air) = air {
            let [x, y, z] = air.sun;
            let tilt = [air.tilt.unwrap_or([0., 1.]), air.roll].concat();
            draws.push(Draw::Other(json!({"kind":"air","mesh":0,"clip":view_clip,"upright":true,"toScreen":[x,y,z,air.blend],"mark":0,"pieces":[],"air":[air.camera[2],air.focal],"tilt":tilt})));
        }
        let mut covers: Vec<_> = covers
            .iter()
            .map(|tiles| match projected {
                Some(_) => output::outlines(&ctx, tiles).unwrap_or_else(|| output::owners(&mut out, &ctx, tiles, w, h)),
                None => output::quads(&ctx, tiles),
            })
            .collect();
        covers.extend(samples);
        let boundary = projected.as_ref().and_then(|t| t.warp()).filter(|w| !w.all_valid).and_then(|warp| {
            let pixels = warp.gpu_boundary();
            let location = [out.len(), pixels.len()];
            out.payload.extend(pixels.flatten().flat_map(u32::to_le_bytes));
            (location[1] != 0).then_some(location)
        });
        let pending = clocks.labels.is_some_and(|(fades, _)| fades.pending)
            || clocks.rasters.is_some_and(|(fades, _)| fades.pending)
            || !self.paint_transitions.is_empty();
        // The picture of the ground, if it is larger than the view: its size, and the part that shows.
        let margin = transform.ground_margin().map(|m| m as usize);
        let map = transform.reach.as_ref().map(|reach| {
            let far = |i: usize, sign: f64| reach.corners.iter().map(|p| p[i] * sign).fold(f64::NEG_INFINITY, f64::max);
            let shown = [-far(0, -1.), -far(1, -1.), far(0, 1.), far(1, 1.)];
            header::Map { size: [w, h], margin, shown }
        });
        // The terrain covers the globe, and nothing is beside it.
        let clear = if seen.is_some_and(|seen| !seen.covers_view) { [0; 4] } else { clear };
        let header = header::Header {
            width: w - 2 * margin[0],
            height: h - 2 * margin[1],
            map,
            drape: drape.map(|d| d.parameters),
            projected_drape: drape.is_some_and(|d| d.projected),
            pixel_ratio: transform.pixel_ratio,
            clear,
            creates,
            grows,
            resizes,
            writes: std::mem::take(&mut out.writes),
            draws,
            drops,
            covers,
            boundary,
            bent: bent.map(|b| Numbers(b.numbers())),
            hides_marks,
            groups,
            pending,
            skipped,
            images,
            unused_images,
        };
        Ok((out.finish(&header), index, inputs))
    }
}

/// Index the hits of a layer, or leave them for later if all are needed. The changes that updated its
/// triangles also say which hits to replace.
fn layer_hits(
    index: &mut FeatureIndex,
    (position, layer): (usize, &Layer),
    ctx: &render::Ctx,
    of_tiles: &dyn Fn(&mut dyn FnMut(&[render::TileFeatures])),
    (clip, lifted): ([usize; 4], Option<&Rc<Warp>>),
    (shapes, cover): (&[TileShapes], &[RenderTile]),
    old: Option<&LayerHits>,
) -> LayerHits {
    index.set_clip(clip);
    let place: Vec<_> = shapes.iter().map(|f| (f.tile, f.clip, f.to_screen, f.turn, f.globe, f.on_ground)).collect();
    let cover = if shapes.iter().any(|f| f.owned) { cover } else { &[] };
    let changed: Option<Vec<(RenderTile, usize)>> = shapes
        .iter()
        .map(|f| Some(f.features.as_ref()?.iter().map(|&i| (f.tile, i))))
        .collect::<Option<Vec<_>>>()
        .map(|c| c.into_iter().flatten().collect());
    let finish = |index| LayerHits {
        layer: layer.id().to_owned(),
        tiles: place.clone(),
        cover: cover.to_vec(),
        lifted: lifted.cloned(),
        index,
    };
    let same_camera = |o: &LayerHits| o.lifted.as_ref().map(Rc::as_ptr) == lifted.map(Rc::as_ptr);
    let old =
        old.filter(|o| o.layer == layer.id() && o.tiles == place && o.cover == cover && same_camera(o)).and_then(|o| {
            match &o.index {
                Indexed::Now(index) => Some(index),
                _ => None,
            }
        });
    let upright = |index: &mut FeatureIndex| {
        if lifted.is_some() {
            index.set_upright();
        }
    };
    if let (Some(old), Some(changed)) = (old, changed) {
        if changed.is_empty() {
            index.push_layer(old.clone());
            return finish(Indexed::Now(old.clone()));
        }
        let mut found = None;
        of_tiles(&mut |tiles| {
            let order: Vec<RenderTile> = tiles.iter().map(|tf| tf.tile).collect();
            if let Some((base, replaced)) = old.delta_base(&order)
                && ctx.transform.warp().is_none_or(|warp| warp.is_globe())
            {
                let mut replaced = replaced.cloned().unwrap_or_default();
                replaced.extend(changed.iter().copied());
                // Features that move together are replaced together each time, but should not slow down
                // edits of others later.
                if replaced.len() <= MAX_QUERY_DELTA.max(changed.len() * 2) {
                    let mut subset: Vec<_> = replaced.iter().copied().collect();
                    subset.sort_unstable_by_key(|(tile, i)| (order.iter().position(|t| t == tile), *i));
                    index.begin_delta_layer(layer, clip, base, order, replaced);
                    upright(index);
                    render::query_vector_layer(layer, ctx, tiles, clip, Some(&subset), index);
                    found = index.finish_layer();
                }
            }
        });
        if let Some(found) = found {
            return finish(Indexed::Now(found));
        }
    }
    if index.skip(position) {
        return finish(Indexed::Later(Weak::new()));
    }
    index.begin_layer(layer, clip);
    upright(index);
    of_tiles(&mut |tiles| render::query_vector_layer(layer, ctx, tiles, clip, None, index));
    finish(Indexed::Now(index.finish_layer().expect("a layer was begun")))
}

#[cfg(test)]
mod tests;
