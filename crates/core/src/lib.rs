//! Sans-IO MapLibre style renderer (2D, tile-based). See CLAUDE.md for scope and constraints.
//!
//! Host loop: `new` → while `needs()` is non-empty { fetch each; `provide` } → `render`.
//! Minimal use: `Renderer::new(style, View::tile(z, x, y, 512))` → one XYZ tile image.

use expression::analysis::PropertyKeys;
#[cfg(test)]
use expression::source::DemEncoding;
use expression::source::{PromoteId, Source as VmSource};
use expression::style::LayerType;
pub use expression::style::{Diagnostic, LayerEdit, Layout, Paint, PropertyName};
/// MapLibre style expressions, compilation and evaluation.
pub use ml2drender_style as expression;
#[cfg(test)]
mod cache_profile;
#[cfg(test)]
#[path = "../examples/support/camera.rs"]
mod camera;
mod compiled_style;
// Examples in the tests use the names that applications see.
#[cfg(all(test, feature = "custom-layers"))]
extern crate self as ml2d_render;
#[cfg(feature = "custom-layers")]
mod custom_layer;
pub use compiled_style::CompiledStyle;
#[cfg(feature = "custom-layers")]
#[doc(hidden)]
pub use custom_layer::{Canvas, CustomPainter, CustomPoints, CustomValues};
mod delivery;
#[cfg(test)]
use delivery::is_simple_lossless_webp;
#[cfg(feature = "cpu")]
mod bands;
#[doc(hidden)]
#[cfg(feature = "cpu")]
pub use bands::{RowFormat, Still};
mod draw_view;
mod edits;
mod export;
mod failures;
mod feature_state;
use export::union;
pub use failures::ResourceFailure;
#[cfg(test)]
use feature_state::feature_states_eq;
use feature_state::{FeatureStateKey, MAX_DIRTY_CHANGES};
#[cfg(test)]
mod frame_bench;
mod frame_cache;
mod layer_draw;
mod layer_traits;
use layer_draw::LayerPass;
mod batch;
pub(crate) mod geojson;
#[cfg(feature = "gpu-prototype")]
mod gpu;
#[cfg(feature = "gpu-prototype")]
pub use gpu::{GpuFrame, GpuFramePart};
mod hash;
mod image;
#[cfg(not(target_arch = "wasm32"))]
mod isolated;
#[cfg(feature = "label-reports")]
mod label_reports;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub use isolated::IsolatedRenderer;
#[cfg(feature = "label-reports")]
pub use label_reports::{Blocker, LabelOutcome, LabelReport};
mod mvt;
mod pbf;
mod png_encode;
pub use png_encode::encode_png;
mod projection;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod proptests;
mod query;
mod raster_fades;
mod render;
mod render_passes;
use raster_fades::RasterFades;
mod retained;
#[cfg(feature = "scene-capture")]
mod scene;
mod screen;
mod source;
mod source_filters;
mod sprite;
mod sprite_cache;
#[cfg(test)]
mod state_replay;
mod style;
mod supercluster;
mod symbol;
#[cfg(test)]
mod tests;
mod tile;
mod tile_resolution;
mod transition;
#[cfg(test)]
mod vector_tests;
mod view;
pub use projection::Projection;
pub use query::FeatureIndex;
pub use render::{LineBreaking, TextQuality, WordBreaker};
#[cfg(feature = "scene-capture")]
pub use scene::{CellText, Scene, SceneItem, TextCells};
pub use screen::{ScreenCamera, ScreenProjection};
pub use sprite_cache::SpriteCache;
pub use symbol::glyph_cache::GlyphCache;
pub use symbol::glyphs::LocalGlyph;
#[cfg(feature = "font-faces")]
pub use symbol::{
    glyphs::Metrics as LocalGlyphMetrics,
    opentype::{LocalFont, LocalGlyphs},
};
pub use view::MercatorCamera;
pub mod reproject;

use frame_cache::{Change, KeptPixels};
use hash::HashMap;
use retained::RetainedFrame;
use serde_json::Value as J;
use source::{
    CompiledSource, Data, LayerRequirements, Source, SourceKind, TileData, TileJson, promoted_key, property_keys_cover,
    stamp,
};
/// Heap bytes owned by `v`, counting capacity so growth slack is included once per buffer.
#[inline]
pub(crate) fn vec_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity() * size_of::<T>()
}

#[cfg(test)]
use source::{MAX_CACHED_TILES, geojson_index};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;
use tile::{RenderTile, TileId, Transform};
pub(crate) use tile_resolution::{FrameTiles, PointBuffer, ResolvedTiles, VectorLayers};

#[derive(Debug)]
pub enum Error {
    Style(String),
    /// Structured validation or compilation diagnostics from `ml-style-vm`.
    StyleDiagnostics(expression::Errors<Diagnostic>),
    ImageEncoding(String),
    /// `render` called while `needs()` is non-empty.
    NotReady,
    Unsupported(String),
}

impl Error {
    /// Structured style diagnostics when this error came from `ml-style-vm` validation or layer edits.
    pub fn diagnostics(&self) -> Option<&[Diagnostic]> {
        match self {
            Error::StyleDiagnostics(errors) => Some(errors),
            _ => None,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Style(m) => write!(f, "style error: {m}"),
            Error::StyleDiagnostics(d) => write!(f, "style error: {d}"),
            Error::ImageEncoding(m) => write!(f, "image encoding error: {m}"),
            Error::NotReady => write!(f, "render called with outstanding needs()"),
            Error::Unsupported(m) => write!(f, "unsupported: {m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<ml2d_projection::Error> for Error {
    fn from(e: ml2d_projection::Error) -> Self {
        Error::Unsupported(e.to_string())
    }
}

/// A resource the host must fetch and hand back via [`Renderer::provide`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Resource {
    /// URL as written in the style (or derived from it, e.g. a tile URL from a template).
    pub url: String,
}

/// One source's attribution for the current view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attribution<'a> {
    /// ID in the style.
    pub source: &'a str,
    /// Original, unsanitized HTML from the style or TileJSON.
    pub html: &'a str,
}

impl serde_core::Serialize for Attribution<'_> {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map([("source", self.source), ("html", self.html)])
    }
}

/// What to render: a Web Mercator camera plus output size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    /// `[lng, lat]` in degrees.
    pub center: [f64; 2],
    /// MapLibre zoom (world is `512 * 2^zoom` CSS pixels wide).
    pub zoom: f64,
    /// Degrees, clockwise.
    pub bearing: f64,
    /// CSS pixels; the output is `round(width*pixel_ratio)` × `round(height*pixel_ratio)`.
    pub width: u32,
    pub height: u32,
    pub pixel_ratio: f64,
    /// Extra coverage in CSS pixels for sources and label placement around the output.
    pub margin: u32,
    /// The view is one tile of a grid of equal, unrotated views rendered independently (set by
    /// [`View::tile`]): labels are placed so that the tiles join, like MapLibre Native's
    /// `MapMode::Tile`. Point labels crossing a tile border are placed first, from the source
    /// tiles' buffers, the same way in both tiles; `symbol-placement: line` labels and
    /// `symbol-avoid-edges` labels stay inside the tile, and `line-center` labels may be cut, as in
    /// Native. Needs no `margin`, so a tile needs only the source tiles under it, as long as their
    /// buffers hold the point labels reaching into it; with a margin, those labels come from the
    /// neighbor tiles instead, and the tile is the same as without when the buffers hold them.
    /// Otherwise labels are placed for the view alone, as GL JS does.
    pub tiled: bool,
}

/// Lossless WebP of row-major RGBA8 pixels, e.g. the output of [`Renderer::render`].
pub fn encode_webp(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, Error> {
    ml2d_webp::encode_rgba8(rgba, width, height).map_err(|err| {
        Error::ImageEncoding(match err {
            ml2d_webp::Error::Dimensions if rgba.len() as u128 != width as u128 * height as u128 * 4 => {
                format!("{} bytes is not {width}x{height} RGBA", rgba.len())
            }
            ml2d_webp::Error::Dimensions => format!("{width}x{height} is outside WebP's 1 to 16384 px range"),
            err => err.to_string(),
        })
    })
}

/// Lossy WebP at quality 0–100 with lossless alpha. Even quality 100 uses
/// 4:2:0 color subsampling. Use [`encode_webp`] for elevation data.
pub fn encode_webp_lossy(rgba: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>, Error> {
    ml2d_webp::encode_lossy_rgba8(rgba, width, height, quality).map_err(|e| Error::ImageEncoding(e.to_string()))
}

/// Baseline JPEG of row-major RGBA8 pixels at `quality` (1–100), flattened over black, with 4:2:0
/// chroma subsampling at every quality (libjpeg's and sharp's default; the encoder's own keeps full
/// chroma from quality 90, at about twice the encoding time and 1.5 times the size).
pub fn encode_jpeg(rgba: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>, Error> {
    let (Ok(w), Ok(h)) = (u16::try_from(width), u16::try_from(height)) else {
        return Err(Error::ImageEncoding(format!("{width}x{height} exceeds JPEG's 65535 px limit")));
    };
    if rgba.len() as u64 != width as u64 * height as u64 * 4 {
        return Err(Error::ImageEncoding(format!("{} bytes is not {width}x{height} RGBA", rgba.len())));
    }
    let mut bytes = Vec::new();
    let mut encoder = jpeg_encoder::Encoder::new(&mut bytes, quality.clamp(1, 100));
    encoder.set_sampling_factor(jpeg_encoder::SamplingFactor::F_2_2);
    let pixels = rgba.as_chunks::<4>().0;
    let result = if pixels.iter().fold(255, |alpha, p| alpha & p[3]) == 255 {
        // The encoder skips alpha, so opaque images need no flattened copy.
        encoder.encode(rgba, w, h, jpeg_encoder::ColorType::Rgba)
    } else {
        let rgb: Vec<u8> = pixels
            .iter()
            .flat_map(|p| {
                let a = p[3] as u32;
                [0, 1, 2].map(|i| ((p[i] as u32 * a + 127) / 255) as u8)
            })
            .collect();
        encoder.encode(&rgb, w, h, jpeg_encoder::ColorType::Rgb)
    };
    result.map_err(|e| Error::ImageEncoding(e.to_string()))?;
    Ok(bytes)
}

/// How many PROJJSON CRSs can keep their geometry on the tiles.
const MAX_RECENT_CRS: usize = 4;

/// Non-Mercator projection active on a `Renderer`: either an explicit PROJJSON CRS from
/// `set_projected_view`, or the style's own `"projection": { "type": "globe" | ... }`.
enum ActiveProjection {
    Projected(reproject::ProjectedView, Rc<reproject::Warp>),
    Globe { view: View, warp: Rc<reproject::Warp> },
}

impl ActiveProjection {
    fn warp(&self) -> &Rc<reproject::Warp> {
        match self {
            ActiveProjection::Projected(_, w) | ActiveProjection::Globe { warp: w, .. } => w,
        }
    }

    fn tiled(&self) -> bool {
        match self {
            ActiveProjection::Projected(v, _) => v.tiled,
            ActiveProjection::Globe { view, .. } => view.tiled,
        }
    }
}

/// Geometry evictions triggered when switching active projections.
struct ProjectionTransition {
    touched_projection: bool,
    drop_globe: Option<(u64, bool)>,
    drop_crs: [Option<u64>; 2],
}

/// Active non-Mercator projection together with the recent CRS history (for bounded tile geometry
/// retention) and optional sibling camera cache (for interleaved projected renders).
#[derive(Default)]
struct ProjectionState {
    batch_crs: std::cell::OnceCell<Option<String>>,
    active: Option<ActiveProjection>,
    /// The PROJJSON CRSs drawn last, the newest at the end, and whether each was returned to after
    /// another. Only those and the current one keep their geometry on the tiles.
    recent_crs: Vec<(u64, bool)>,
    suspended: Option<Vec<(reproject::ProjectedView, Rc<reproject::Warp>, View)>>,
}

impl ProjectionState {
    fn active(&self) -> Option<&ActiveProjection> {
        self.active.as_ref()
    }

    fn warp(&self) -> Option<&Rc<reproject::Warp>> {
        self.active.as_ref().map(ActiveProjection::warp)
    }

    fn is_active(&self) -> bool {
        self.active.is_some()
    }

    fn tiled(&self, default: bool) -> bool {
        self.active.as_ref().map_or(default, ActiveProjection::tiled)
    }

    fn set_reuse_views(&mut self, enabled: bool) {
        if enabled {
            self.suspended.get_or_insert_with(Vec::new);
        } else {
            self.suspended = None;
        }
    }

    fn take_suspended(
        &mut self,
        view: &reproject::ProjectedView,
        pitch: f64,
    ) -> Option<(reproject::ProjectedView, Rc<reproject::Warp>, View)> {
        let views = self.suspended.as_mut()?;
        let index = views.iter().position(|(v, warp, _)| v == view && warp.has_crs_pitch(pitch))?;
        Some(views.remove(index))
    }

    fn suspend_current(&mut self, next_view: &reproject::ProjectedView, current_view: View) {
        let Some(views) = &mut self.suspended else { return };
        let same_crs = match &self.active {
            Some(ActiveProjection::Projected(v, warp)) if v.projjson == next_view.projjson => Some((v, warp)),
            _ => None,
        };
        let Some((v, warp)) = same_crs else {
            views.clear();
            return;
        };
        // Only keep siblings of this CRS. Together the three inactive
        // cameras retain less than 1 MiB of nodes and PROJJSON.
        #[cfg(feature = "gpu-prototype")]
        if warp.is_larger() {
            return;
        }
        if next_view.projjson.len() <= 32 * 1024 && warp.can_suspend() {
            if views.len() == 3 {
                views.remove(0);
            }
            views.push((v.clone(), Rc::clone(warp), current_view));
        }
    }

    fn replace(&mut self, next: Option<ActiveProjection>) -> ProjectionTransition {
        let touched_projection = next.is_some() || self.active.is_some();
        let shares = matches!(&next, Some(ActiveProjection::Globe { warp, .. }) if warp.globeness() == 1.0);
        let next_crs = match &next {
            Some(ActiveProjection::Projected(_, warp)) => Some(warp.crs_key),
            _ => None,
        };
        if self.batch_crs.get().is_some()
            && !matches!(
                (&self.active, &next),
                (Some(ActiveProjection::Projected(a, _)), Some(ActiveProjection::Projected(b, _)))
                    if a.projjson == b.projjson
            )
        {
            self.batch_crs.take();
        }
        let previous = std::mem::replace(&mut self.active, next);
        let mut drop_globe = None;
        // A globe CRS includes the camera center and radius. During fractional
        // zooms the same tiles can stay visible indefinitely, so tile eviction
        // alone cannot bound the number of projected meshes on each tile.
        if let Some(ActiveProjection::Globe { warp, .. }) = &previous
            && self.warp().is_none_or(|w| w.crs_key != warp.crs_key)
        {
            drop_globe = Some((warp.crs_key, shares));
        }
        // Nor while the parameters of a PROJJSON CRS change. Keep only what a host taking turns
        // between a few comes back to: the steps of a drag are not drawn again.
        let previous_crs = match &previous {
            Some(ActiveProjection::Projected(_, warp)) => Some(warp.crs_key),
            _ => None,
        };
        let mut drop_crs = [None, None];
        if previous_crs != next_crs {
            if let Some(crs) = previous_crs
                && self.recent_crs.contains(&(crs, false))
            {
                drop_crs[0] = Some(crs);
            }
            if let Some(crs) = next_crs {
                let count = self.recent_crs.len();
                self.recent_crs.retain(|&(k, _)| k != crs);
                self.recent_crs.push((crs, self.recent_crs.len() < count));
                if self.recent_crs.len() > MAX_RECENT_CRS {
                    let (oldest, _) = self.recent_crs.remove(0);
                    drop_crs[1] = Some(oldest);
                }
            }
        }
        ProjectionTransition { touched_projection, drop_globe, drop_crs }
    }

    #[cfg(test)]
    fn suspended(&self) -> Option<&[(reproject::ProjectedView, Rc<reproject::Warp>, View)]> {
        self.suspended.as_deref()
    }
}

/// Lazy single-frame output reservation paired with the depth-buffer hint from the last frame.
#[derive(Default)]
struct OutputSpace {
    // Armed by a low-memory trim or a move along a tile grid. Filled by
    // needs() and consumed by one draw.
    space: Option<std::cell::OnceCell<FrameSpace>>,
    last_frame_used_depth: bool,
    /// The pixels of the last picture, if it was handed over and its memory is free again.
    handed_over: usize,
}

/// The pixels of a picture `size` CSS pixels large.
fn output_len([width, height]: [u32; 2], pixel_ratio: f64) -> usize {
    let pixels = |css: u32| (css as f64 * pixel_ratio).round() as usize;
    pixels(width).saturating_mul(pixels(height))
}

impl OutputSpace {
    fn disarm(&mut self) {
        self.space = None;
    }

    fn arm(&mut self) {
        self.space.get_or_insert_default();
    }

    fn reset(&mut self, arm: bool) {
        self.space = arm.then(std::cell::OnceCell::new);
    }

    fn take(&mut self) -> Option<FrameSpace> {
        self.space.take().and_then(std::cell::OnceCell::into_inner)
    }

    fn take_reservation(&mut self) -> Option<OutputReservation> {
        self.space.as_mut().and_then(std::cell::OnceCell::get_mut).and_then(|space| space.reservation.take())
    }

    fn record_depth(&mut self, used: bool) {
        self.last_frame_used_depth = used;
    }

    fn claim(&mut self, len: usize) {
        if self.space.as_ref().and_then(std::cell::OnceCell::get).is_some_and(|v| v.pixels.capacity() != len) {
            self.disarm();
        }
        self.arm();
        self.reserve(len);
    }

    fn reserve(&self, len: usize) {
        const MAX_BYTES: usize = 16 * 1024 * 1024; // At most 16 MiB while waiting for resources.
        let Some(space) = &self.space else { return };
        space.get_or_init(|| {
            let mut buffers = FrameSpace::default();
            // Allocate largest first. A smaller depth allocation can split
            // the one free block large enough for the color buffer.
            let Some(reservation) = OutputReservation::acquire() else { return buffers };
            // The heap already has room for another picture like the last one.
            if len == 0
                || (len > MAX_BYTES / 4 && len != self.handed_over)
                || buffers.pixels.try_reserve_exact(len).is_err()
            {
                return buffers;
            }
            buffers.reservation = Some(reservation);
            // The previous frame is only a hint. The opaque pass decides
            // whether to use this capacity and initializes it then.
            if self.last_frame_used_depth && len <= MAX_BYTES / 5 {
                let _ = buffers.depth.try_reserve_exact(len);
            }
            buffers
        });
    }

    #[cfg(test)]
    fn cell(&self) -> Option<&std::cell::OnceCell<FrameSpace>> {
        self.space.as_ref()
    }

    #[cfg(test)]
    fn last_frame_used_depth(&self) -> bool {
        self.last_frame_used_depth
    }
}

// Counts the renderers that share a Wasm heap. An output reserved while others
// load or draw adds to their peak, so only a lone renderer reserves one.
// Native hosts can move a renderer between threads, which this cannot follow.
#[cfg(any(target_arch = "wasm32", test))]
thread_local! {
    static LIVE_RENDERERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static OUTPUT_RESERVED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(any(target_arch = "wasm32", test))]
struct LiveRenderer;

#[cfg(any(target_arch = "wasm32", test))]
impl LiveRenderer {
    fn new() -> Self {
        LIVE_RENDERERS.set(LIVE_RENDERERS.get() + 1);
        Self
    }
}

#[cfg(any(target_arch = "wasm32", test))]
impl Drop for LiveRenderer {
    fn drop(&mut self) {
        LIVE_RENDERERS.set(LIVE_RENDERERS.get() - 1);
    }
}

// At most one output may wait for I/O in a single-threaded Wasm instance.
// A lone renderer can reserve storage before decoding. If it later paints
// below the labels, the saved pixels inherit the same reservation.
struct OutputReservation;

impl OutputReservation {
    fn acquire() -> Option<Self> {
        #[cfg(any(target_arch = "wasm32", test))]
        if OUTPUT_RESERVED.replace(true) {
            return None;
        }
        Some(Self)
    }
}

#[cfg(any(target_arch = "wasm32", test))]
impl Drop for OutputReservation {
    fn drop(&mut self) {
        OUTPUT_RESERVED.set(false);
    }
}

#[derive(Default)]
struct FrameSpace {
    pixels: Vec<[u8; 4]>,
    depth: Vec<u8>,
    reservation: Option<OutputReservation>,
}

/// A resource delivered through `Renderer::provide_part`. Declared font
/// files decode in the glyph store and keep no bytes here.
struct Partial {
    received: usize,
    bytes: Option<Vec<u8>>,
}

#[derive(Default)]
struct FrameNeeds {
    resources: Vec<Resource>,
    glyphs: Vec<(String, Vec<u32>)>,
    glyph_only: bool,
}

impl FrameNeeds {
    fn is_empty(&self) -> bool {
        self.resources.is_empty() && self.glyphs.is_empty()
    }
}

// Premultiplied static output, owned by a single pending draw. Resuming moves the
// pixels back into the raster target, without keeping another frame alive.
struct PreparedBase {
    ticket: u64,
    next_layer: usize,
    pixels: Vec<[u8; 4]>,
    _reservation: OutputReservation,
}

/// Output for bindings that copy the image into host memory. A snapshot can
/// outlive its renderer. Holding it across a redraw triggers copy-on-write.
#[doc(hidden)]
pub enum FrameOutput {
    Owned(Vec<u8>),
    Retained(Rc<Vec<[u8; 4]>>, Option<FrameUpdate>),
}

/// Changes since the preceding output of this renderer, in physical pixels.
#[doc(hidden)]
pub struct FrameUpdate {
    pub shift: [isize; 2],
    pub rects: Vec<[usize; 4]>,
}

impl FrameOutput {
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Owned(bytes) => bytes,
            Self::Retained(pixels, _) => pixels.as_flattened(),
        }
    }

    fn into_bytes(self) -> Vec<u8> {
        match self {
            Self::Owned(bytes) => bytes,
            Self::Retained(pixels, _) => Rc::unwrap_or_clone(pixels).into_flattened(),
        }
    }
}

/// How far the camera of the CPU renderer tilts, in degrees. Closer to 90 the ground is too thin to show a map.
pub const MAX_PITCH: f64 = 85.;

pub struct Renderer {
    queries_enabled: bool,
    feature_index: Option<Box<FeatureIndex>>,
    defer_hits: bool,
    #[cfg(feature = "gpu-prototype")]
    gpu: gpu::Meshes,
    batch_state: batch::BatchState,
    /// How far the camera tilts, in degrees.
    pitch: f64,
    /// How far the screen turns after the camera is tilted, in degrees.
    roll: f64,
    /// Whether frames are for a GPU, which can show terrain.
    #[cfg(feature = "gpu-prototype")]
    gpu_view: bool,
    hit_inputs: Vec<query::deferred::Inputs>,
    /// Whether the camera changed since the last frame.
    camera_moved: bool,
    #[cfg(feature = "scene-capture")]
    scene_capture: bool,
    #[cfg(feature = "scene-capture")]
    captured_scene: Option<Scene>,
    #[cfg(feature = "scene-capture")]
    text_cells: Option<TextCells>,
    #[cfg(feature = "label-reports")]
    label_reports: bool,
    /// The label asked about while rendering for `explain_label`.
    #[cfg(feature = "label-reports")]
    label_query: std::cell::RefCell<Option<label_reports::LabelQuery>>,
    fades: Option<Box<symbol::fade::Fades>>,
    raster_fades: Option<Box<RasterFades>>,
    paint_transitions: transition::PaintTransitions,
    // A session patch names a style revision. View/state-only submissions do not advance it.
    style_revision: u64,
    // Only true inside render_inner while the current view is missing resources.
    preview: bool,
    glyph_preview: bool,
    #[cfg(test)]
    probe: frame_bench::Probe,
    style: Arc<style::Style>,
    atmosphere_rays: std::cell::RefCell<render::atmosphere::RayCache>,
    transform: Transform,
    sources: HashMap<String, Source>,
    sprites: sprite::Sprites,
    image_revision: u32,

    glyphs: delivery::GlyphDelivery,
    /// Resources arriving through `provide_part`.
    parts: HashMap<String, Partial>,
    failures: failures::Failures,
    #[cfg(feature = "custom-layers")]
    custom_geometry: custom_layer::CustomGeometry,
    /// `render::bucket_inputs` of the style.
    bucket_inputs: HashMap<usize, render::BucketInputs>,
    /// The collision grid of the last placement, cleared and reused by the next.
    collision: std::cell::RefCell<Option<symbol::placement::CollisionIndex>>,
    last_placement: std::cell::RefCell<Option<render_passes::LastPlacement>>,
    #[cfg(feature = "cpu-extrusion")]
    shadow_strips: std::cell::RefCell<render::extrusion::Kept>,
    /// Tile URLs returned by `needs()` and not yet provided, with their source, tile and density.
    /// `provide` matches against these, so a view change in between does not lose them.
    requested: std::cell::RefCell<HashMap<String, Vec<(String, TileId, bool)>>>,
    /// Advances with every view change, or set by `set_ticket`; orders tiles for eviction.
    clock: u64,
    /// Tickets given to `end_ticket`, until every older one is over as well.
    ended_tickets: hash::HashSet<u64>,
    kept: KeptPixels,
    retained_policy: frame_cache::RetainedPolicy,
    // Anchor and absolute offset for a demo pan.
    // Keep the logical camera for other projections and the end of a gesture.
    pixel_pan: Option<tile::PixelPan>,
    view: View,
    /// MapLibre map option `maxZoom` (default 22).
    max_zoom: f64,
    /// MapLibre map option `crossSourceCollisions` (default true).
    cross_source_collisions: bool,
    /// Draw collision boxes and circles over symbol layers (`showCollisionBoxes`).
    collision_debug: bool,
    text_quality: render::TextQuality,
    line_breaking: render::LineBreaking,
    /// Match MapLibre GL JS more closely where ml2d-render intentionally departs from it (see `set_gl_js_compat`).
    gl_js_compat: bool,
    /// Active non-Mercator projection, recent CRS history, and optional suspended sibling views.
    projection: ProjectionState,
    /// Whether fill and line buckets are kept for later renders (see `set_keep_buckets`).
    keep_buckets: bool,
    output_space: OutputSpace,
    #[cfg(any(target_arch = "wasm32", test))]
    _live: LiveRenderer,
    /// Set by `set_export_source`: the source `needs` and `export_tile` are about.
    export: Option<String>,
    /// Runtime overrides for `["global-state", ...]` expressions (`None` uses the style defaults).
    global_state: Option<expression::GlobalState>,
    /// Runtime `["feature-state", ...]` values, JSON deduplication cache, and local revision.
    feature_state: feature_state::FeatureStateStore,
}

/// `getCoordinatesCenterTileID`: the tile an image source is drawn in, and its corners in
/// that tile's units (rounded, like MapLibre).
fn image_tile(coordinates: &[[f64; 2]; 4], identity: bool) -> Option<(TileId, [[f64; 2]; 4])> {
    let m = coordinates.map(|c| {
        if identity {
            [tile::identity_x(c[0]), tile::identity_y(c[1])]
        } else {
            [tile::mercator_x(c[0]), tile::mercator_y(c[1])]
        }
    });
    let (min_x, max_x) = (
        m.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min),
        m.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max),
    );
    let (min_y, max_y) = (
        m.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min),
        m.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max),
    );
    let d = (max_x - min_x).max(max_y - min_y);
    if !d.is_finite() || d == 0.0 {
        return None;
    }
    // Keep the synthetic tile address representable even for subpixel images.
    let z = (-d.ln() / std::f64::consts::LN_2).floor().clamp(0.0, 30.0) as u8;
    let n = (1u64 << z) as f64;
    let id = TileId { z, x: ((min_x + max_x) / 2.0 * n).floor() as u32, y: ((min_y + max_y) / 2.0 * n).floor() as u32 };
    let round = expression::js::round;
    let corners =
        m.map(|p| [round((p[0] * n - id.x as f64) * render::EXTENT), round((p[1] * n - id.y as f64) * render::EXTENT)]);
    Some((id, corners))
}

/// The image warp for the corners (`calculateImageWarp` with warp 'auto').
fn image_warp(c: &[[f64; 2]; 4]) -> [f64; 3] {
    let [tl, tr, br, bl] = *c;
    if tl[0] + br[0] == tr[0] + bl[0] && tl[1] + br[1] == tr[1] + bl[1] {
        return [0.0, 0.0, 1.0];
    }
    let sum = [tl[0] - tr[0] + br[0] - bl[0], tl[1] - tr[1] + br[1] - bl[1]];
    let (rx, ry, dx, dy) = (tr[0] - br[0], tr[1] - br[1], bl[0] - br[0], bl[1] - br[1]);
    let det = rx * dy - dx * ry;
    let px = (sum[0] * dy - dx * sum[1]) / det;
    let py = (rx * sum[1] - sum[0] * ry) / det;
    let dens = [1.0, 1.0 + px, 1.0 + px + py, 1.0 + py];
    let fore =
        dens.iter().cloned().fold(f64::NEG_INFINITY, f64::max) / dens.iter().cloned().fold(f64::INFINITY, f64::min);
    let blend = ((1.0 - 4.0 / fore) / (1.0 - 4.0 / 512.0)).max(0.0);
    if !(1.0..=512.0).contains(&fore) || blend >= 1.0 {
        return [0.0, 0.0, 1.0];
    }
    [px, py, blend]
}

/// Stable sort for small index lists (tile orders, layer lists) without
/// monomorphizing `slice::sort_by` at every call site.
pub(crate) fn sort_usize_by(order: &mut [usize], mut cmp: impl FnMut(usize, usize) -> std::cmp::Ordering) {
    fn inner(order: &mut [usize], cmp: &mut dyn FnMut(usize, usize) -> std::cmp::Ordering) {
        order.sort_by(|&a, &b| cmp(a, b));
    }
    inner(order, &mut cmp);
}

/// Compact stable sort for cold or small slices, sharing the single `sort_usize_by`
/// instantiation instead of monomorphizing Rust's driftsort/ipnsort for each element type.
pub(crate) fn sort_cold_by<T>(slice: &mut [T], mut cmp: impl FnMut(&T, &T) -> std::cmp::Ordering) {
    let n = slice.len();
    if n <= 1 {
        return;
    }
    if n <= 32 {
        for i in 1..n {
            let mut j = i;
            while j > 0 && cmp(&slice[j - 1], &slice[j]) == std::cmp::Ordering::Greater {
                slice.swap(j - 1, j);
                j -= 1;
            }
        }
        return;
    }
    let mut order: Vec<usize> = (0..n).collect();
    sort_usize_by(&mut order, |a, b| cmp(&slice[a], &slice[b]));
    for start in 0..n {
        let mut cur = start;
        while order[cur] != start {
            let next = order[cur];
            slice.swap(cur, next);
            order[cur] = cur;
            cur = next;
        }
        order[cur] = cur;
    }
}

impl Renderer {
    /// The style's own `center`/`zoom`/`bearing` are ignored; `view` decides the camera.
    pub fn new(style_json: &str, view: View) -> Result<Self, Error> {
        let compiled = CompiledStyle::compile(style_json)?;
        Ok(Self::build(compiled.style, compiled.sources, view))
    }

    /// Like [`Renderer::new`] for a style whose layers are never edited. See [`CompiledStyle::compile_fixed`].
    pub fn new_fixed(style_json: &str, view: View) -> Result<Self, Error> {
        let compiled = CompiledStyle::compile_fixed(style_json)?;
        Ok(Self::build(compiled.style, compiled.sources, view))
    }

    /// Validate and initialize a session base style from one JSON parse.
    /// Ordinary rendering via [`Renderer::new`] remains lenient.
    pub fn new_checked(style_json: &str, view: View) -> Result<Self, Error> {
        let compiled =
            CompiledStyle::compile_using(style_json, true, style::Style::parse_with_filters as compiled_style::Parse)?;
        Ok(Self::build(compiled.style, compiled.sources, view))
    }

    /// Start a fresh renderer from a compiled style. The renderer can outlive the style handle.
    pub fn from_style(compiled: &CompiledStyle, view: View) -> Self {
        Self::build(compiled.style.clone(), compiled.sources.clone(), view)
    }

    fn build(style: Arc<style::Style>, definitions: HashMap<String, CompiledSource>, view: View) -> Self {
        let sprites = sprite::Sprites::new(&style.sprites, view.pixel_ratio);
        let glyphs = delivery::GlyphDelivery::from_style(&style);
        let sources = definitions.into_iter().map(|(id, def)| (id, Source::from_compiled(def))).collect();
        let bucket_inputs = render::bucket_inputs(&style.layers);
        let mut r = Self {
            style,
            atmosphere_rays: Default::default(),
            transform: Transform::new([0.0; 2], 0.0, 0.0, 1.0, 1.0, 1.0),
            sources,
            sprites,
            image_revision: 1,
            glyphs,
            parts: Default::default(),
            failures: Default::default(),
            #[cfg(feature = "custom-layers")]
            custom_geometry: Default::default(),
            bucket_inputs,
            queries_enabled: false,
            feature_index: None,
            #[cfg(feature = "gpu-prototype")]
            gpu: Default::default(),
            batch_state: Default::default(),
            pitch: 0.,
            roll: 0.,
            #[cfg(feature = "gpu-prototype")]
            gpu_view: false,
            defer_hits: false,
            hit_inputs: Vec::new(),
            camera_moved: false,
            #[cfg(feature = "scene-capture")]
            scene_capture: false,
            #[cfg(feature = "scene-capture")]
            captured_scene: None,
            #[cfg(feature = "scene-capture")]
            text_cells: None,
            #[cfg(feature = "label-reports")]
            label_reports: false,
            #[cfg(feature = "label-reports")]
            label_query: Default::default(),
            fades: None,
            raster_fades: None,
            paint_transitions: Default::default(),
            style_revision: 0,
            preview: false,
            glyph_preview: false,
            collision: Default::default(),
            last_placement: Default::default(),
            #[cfg(feature = "cpu-extrusion")]
            shadow_strips: Default::default(),
            #[cfg(test)]
            probe: Default::default(),
            requested: Default::default(),
            clock: 0,
            ended_tickets: Default::default(),
            kept: KeptPixels::default(),
            retained_policy: frame_cache::RetainedPolicy::default(),
            pixel_pan: None,
            view,
            max_zoom: 22.0,
            cross_source_collisions: true,
            collision_debug: false,
            text_quality: render::TextQuality::GlJs,
            line_breaking: render::LineBreaking::default(),
            gl_js_compat: false,
            projection: ProjectionState::default(),
            keep_buckets: true,
            output_space: OutputSpace::default(),
            #[cfg(any(target_arch = "wasm32", test))]
            _live: LiveRenderer::new(),
            export: None,
            global_state: None,
            feature_state: feature_state::FeatureStateStore::new(),
        };
        r.apply_style_projection(view);
        r
    }

    /// Replace the style while keeping the current view, map options, runtime `global-state`
    /// overrides, and compatible cached resources (unchanged sprites, glyphs, image textures,
    /// resolved TileJSON documents, and tiles whose decoded attributes cover the new style).
    /// Call [`Self::needs`] again afterwards to fetch any newly required resources.
    /// If parsing `style_json` fails, the renderer is left unchanged.
    pub fn set_style(&mut self, style_json: &str) -> Result<(), Error> {
        let compiled = CompiledStyle::compile(style_json)?;
        self.set_compiled_style(&compiled);
        Ok(())
    }

    /// Replace the style from a precompiled handle, reusing compatible cached resources.
    pub fn set_compiled_style(&mut self, compiled: &CompiledStyle) {
        self.forget_draw_zooms();
        self.settle_hits();
        let sprites_changed = self.style.sprites != compiled.style.sprites;
        let glyphs_changed = self.style.glyphs != compiled.style.glyphs;
        if sprites_changed {
            // Match sync_pixel_ratio. An empty projected view leaves the
            // previous resource density active until the next usable camera.
            let cache = self.sprites.cache();
            self.sprites = sprite::Sprites::new(&compiled.style.sprites, self.view.pixel_ratio);
            self.sprites.set_cache(cache);
            self.advance_image_revision();
        }
        self.glyphs.update_style(&compiled.style);
        let mut old_sources = std::mem::take(&mut self.sources);
        let mut retained_sources: hash::HashSet<&str> = hash::HashSet::default();
        self.sources = compiled
            .sources
            .iter()
            .map(|(id, def)| {
                let mut def = def.clone();
                if self.queries_enabled {
                    query::retain_properties(&mut def.requirements);
                }
                let source = match old_sources.remove(id) {
                    Some(old) => {
                        if old.kind == def.kind {
                            retained_sources.insert(id.as_str());
                        }
                        Source::reuse_from(old, def)
                    }
                    None => Source::from_compiled(def),
                };
                (id.clone(), source)
            })
            .collect();
        // Drop feature-state belonging to removed or type-changed sources.
        self.feature_state.retain_sources(|id| retained_sources.contains(id));
        self.retain_batch_resources(|id| retained_sources.contains(id));
        if let Some(id) = self.export.as_deref() {
            match self.sources.get_mut(id).filter(|s| s.kind.is_exportable()) {
                Some(src) => {
                    src.enable_all_layers();
                }
                None => self.export = None,
            }
        }
        self.requested.get_mut().clear();
        let mut symbol_fades = self.fades.take();
        let mut raster_fades = self.raster_fades.take();
        let mut transitions = std::mem::take(&mut self.paint_transitions);
        let zoom = self.view.zoom.clamp(tile::MIN_ZOOM, self.max_zoom);
        let same_projection = self.style.globeness_with_state(zoom, self.global_state.as_ref())
            == compiled.style.globeness_with_state(zoom, self.global_state.as_ref())
            && self.style.is_identity_with_state(zoom, self.global_state.as_ref())
                == compiled.style.is_identity_with_state(zoom, self.global_state.as_ref());
        if sprites_changed || glyphs_changed || !same_projection {
            symbol_fades = None;
        }
        let mut matched_layers: Option<HashMap<usize, usize>> = None;
        if transitions.clocked() {
            let ctx = self.eval_context(self.transform.zoom);
            let (layers, changes) = transition::style_changes(&self.style, &compiled.style, &ctx);
            transitions.remap(&layers);
            if let Some(fades) = &mut raster_fades {
                fades.remap(&layers, &compiled.style, &self.sources);
            }
            for change in changes {
                transitions.record_change(change);
            }
            let previous = self.style.atmosphere.as_ref();
            let next = compiled.style.atmosphere.as_ref();
            transitions.replace_atmosphere(previous, next, compiled.style.transition, None, |a, b| {
                a.evaluate(&ctx).structural_eq(&b.evaluate(&ctx))
            });
            matched_layers = Some(layers);
        } else {
            transitions.settle();
            raster_fades = None;
        }
        if let Some(fades) = &mut symbol_fades {
            let ctx = self.eval_context(self.transform.zoom);
            let layers = matched_layers.unwrap_or_else(|| {
                let mut prev: HashMap<&str, &style::Layer> = HashMap::default();
                for layer in &self.style.layers {
                    prev.insert(layer.id(), layer);
                }
                let mut map = HashMap::default();
                for layer in &compiled.style.layers {
                    let Some(&before) = prev.get(layer.id()) else { continue };
                    if before.layer_type() == layer.layer_type()
                        && before.source() == layer.source()
                        && before.source_layer() == layer.source_layer()
                    {
                        map.insert(before.index, layer.index);
                    }
                }
                map
            });
            fades.remap(&self.style, &compiled.style, &layers, &retained_sources, &ctx);
        }
        self.fades = symbol_fades;
        self.paint_transitions = transitions;
        self.raster_fades = raster_fades;
        #[cfg(feature = "cpu-extrusion")]
        self.shadow_strips.get_mut().retain_ids(|id| {
            compiled.style.layers.iter().any(|l| l.layer_type() == &LayerType::FillExtrusion && l.id() == id)
        });
        #[cfg(feature = "gpu-prototype")]
        self.gpu.invalidate_extrusion_styles();
        self.style = compiled.style.clone();
        *self.atmosphere_rays.get_mut() = Default::default();
        self.style_revision = 0;
        self.bucket_inputs = render::bucket_inputs(&self.style.layers);
        match self.projection.active() {
            Some(ActiveProjection::Projected(..)) => self.rebuild_transform(),
            Some(ActiveProjection::Globe { view, .. }) => self.apply_style_projection(*view),
            None => self.apply_style_projection(self.view),
        }
    }

    fn active_warp(&self) -> Option<&Rc<reproject::Warp>> {
        self.projection.warp()
    }

    /// Drop the fills and lines projected to a CRS, and those globes share unless `keep_shared`.
    fn drop_projected_geometry(&mut self, crs_key: u64, keep_shared: bool) {
        use render::BucketKey;
        for source in self.sources.values_mut() {
            let Some(buckets_map) = source.buckets_mut() else { continue };
            for buckets in buckets_map.values() {
                buckets.borrow_mut().retain(|key, _| match key {
                    BucketKey::Geometry { crs, .. } | BucketKey::RoundedFill { crs, .. } => *crs != Some(crs_key),
                    BucketKey::Globe { .. } => keep_shared,
                    BucketKey::Symbol { .. } => true,
                });
            }
        }
    }

    fn replace_projection(&mut self, next: Option<ActiveProjection>) {
        let transition = self.projection.replace(next);
        if transition.touched_projection && self.output_len() != self.output_space.handed_over {
            self.output_space.disarm();
        }
        if let Some((crs_key, keep_shared)) = transition.drop_globe {
            self.drop_projected_geometry(crs_key, keep_shared);
        }
        for crs_key in transition.drop_crs.into_iter().flatten() {
            self.drop_projected_geometry(crs_key, true);
        }
        self.rebuild_transform();
    }

    fn refresh_style_projection(&mut self) {
        match self.projection.active() {
            Some(ActiveProjection::Projected(..)) => {}
            Some(ActiveProjection::Globe { view, .. }) => self.apply_style_projection(*view),
            None => self.apply_style_projection(self.view),
        }
    }

    /// Tilt the camera by 0 to 85 degrees towards what is at the top of the view. Call this before `needs`, since a
    /// tilted view shows more. Map tiles and projected views do not tilt. Return whether `pitch` is in that range.
    pub fn set_pitch(&mut self, pitch: f64) -> bool {
        let valid = (0.0..=MAX_PITCH).contains(&pitch);
        if valid && pitch != self.pitch {
            self.pitch = pitch;
            self.refresh_style_projection();
            self.recheck_draw_zooms();
        }
        valid
    }

    /// Turn the screen clockwise on the map by an angle in degrees, after the bearing and the pitch (the `roll` of
    /// GL JS). Without a pitch this looks like more bearing, but what reads the bearing does not see it. Call this
    /// before `needs`. Map tiles and projected views do not turn. Return whether `roll` is finite.
    pub fn set_roll(&mut self, roll: f64) -> bool {
        if roll.is_finite() && roll != self.roll {
            self.roll = roll;
            self.refresh_style_projection();
            self.recheck_draw_zooms();
        }
        roll.is_finite()
    }

    /// Whether a roll applies to the view.
    #[cfg(feature = "gpu-prototype")]
    fn turns_screen(&self) -> bool {
        self.roll != 0. && !self.tiled() && !matches!(self.projection.active(), Some(ActiveProjection::Projected(..)))
    }

    /// Whether the view is that of a tilted flat map without terrain. That is a globe before it bends.
    fn tilts_flat_map(&self, view: &View) -> bool {
        let zoom = view.zoom.clamp(tile::MIN_ZOOM, self.max_zoom);
        let level = cfg_select! {
            feature = "gpu-prototype" => self.gpu.drapes || !self.lifts_ground(),
            _ => true,
        };
        self.pitch != 0.
            && level
            && self.style.globeness_with_state(zoom, self.global_state.as_ref()) == 0.
            && !view.tiled
            && !self.style.is_identity_with_state(zoom, self.global_state.as_ref())
    }

    fn apply_style_projection(&mut self, view: View) {
        let zoom = view.zoom.clamp(tile::MIN_ZOOM, self.max_zoom);
        let globeness = self.style.globeness_with_state(zoom, self.global_state.as_ref());
        if (globeness > 0.0 || self.tilts_flat_map(&view)) && view.width > 0 && view.height > 0 {
            let mut view = view;
            if globeness == 0. {
                // The center stays as far from the poles as without a pitch.
                let t = Transform::new(view.center, zoom, 0., view.width.into(), view.height.into(), 1.);
                if (tile::mercator_y(view.center[1]) * t.world_size - t.center[1]).abs() > 1e-6 {
                    view.center[1] = tile::mercator_lat(t.center[1] / t.world_size);
                }
            }
            let clamped = View { zoom, ..view };
            let more = cfg_select! {
                feature = "gpu-prototype" => self.drape_picture(&clamped, globeness),
                _ => [0.; 4],
            };
            let [pitch, roll] = if view.tiled { [0.; 2] } else { [self.pitch, self.roll] };
            let (warp, mercator) = reproject::Warp::new_rolled_globe(&clamped, globeness, pitch, roll, more);
            // What a globe shows on hills needs no other tiles for a larger picture.
            #[cfg(feature = "gpu-prototype")]
            let mercator = if globeness > 0. && more != [0.; 4] {
                reproject::Warp::new_rolled_globe(&clamped, globeness, pitch, roll, [0.; 4]).1
            } else {
                mercator
            };
            #[cfg(feature = "gpu-prototype")]
            let mercator = self.over_relief(&clamped, &warp, mercator);
            self.view = mercator.unwrap_or(clamped);
            self.replace_projection(Some(ActiveProjection::Globe { view, warp: Rc::new(warp) }));
        } else {
            #[cfg(feature = "gpu-prototype")]
            {
                (self.gpu.draped, self.gpu.larger, self.gpu.projected_view) = (None, [0.; 4], None);
            }
            self.view = view;
            self.replace_projection(None);
        }
    }

    fn rebuild_transform(&mut self) {
        self.camera_moved = true;
        self.retained_policy.on_camera_rebuild();
        self.invalidate_frame();
        self.glyphs.invalidate_plan();
        let v = self.view;
        let zoom = v.zoom.clamp(tile::MIN_ZOOM, self.max_zoom);
        let (w, h) = (v.width as f64, v.height as f64);
        // The view of a warp has its roll in the bearing.
        let roll = if v.tiled { 0. } else { self.active_warp().map_or(self.roll, |warp| warp.roll) };
        let turn = v.bearing + roll;
        self.transform = match self.active_warp() {
            // The Mercator picture's resolution; vertices are drawn at the output's (`reprojected`).
            Some(warp) => Transform::unconstrained(v.center, zoom, v.bearing, w, h, warp.picture_ratio).rolled(roll),
            None if self.style.is_identity_with_state(zoom, self.global_state.as_ref()) => {
                Transform::new_identity(v.center, zoom, turn, w, h, v.pixel_ratio).rolled(roll)
            }
            None => {
                let mut t = Transform::new(v.center, zoom, turn, w, h, v.pixel_ratio).rolled(roll);
                if let Some(pan) = self.pixel_pan
                    && zoom == v.zoom
                {
                    t.center = pan.center(t.pixel_ratio);
                    t.pan = Some(pan);
                }
                t
            }
        };
        self.transform.set_margin(v.margin);
        #[cfg(feature = "gpu-prototype")]
        if let Some(reach) = self.ground_reach() {
            self.transform.set_reach(Some(reach));
        }
    }

    #[cfg(feature = "scene-capture")]
    /// Enable pre-rasterization scene capture (paths and placed labels) for alternate backends.
    pub fn enable_scene_capture(&mut self) {
        self.set_scene_capture(true);
    }

    #[cfg(feature = "scene-capture")]
    /// Toggle pre-rasterization scene capture. Disabling drops the last scene without evicting buckets.
    /// While enabled, the frame omits symbol text (including images inside it), which the scene holds as labels.
    pub fn set_scene_capture(&mut self, enabled: bool) {
        if self.scene_capture == enabled {
            return;
        }
        self.scene_capture = enabled;
        self.captured_scene = None;
        self.invalidate_frame();
        if enabled {
            for src in self.sources.values_mut() {
                src.clear_buckets();
            }
        }
    }

    /// Lay out and place text in character cells while capturing a scene. Line breaking, anchors,
    /// collisions and feature queries then use the cells, and no glyphs are requested.
    /// Set this again when the cell size changes.
    #[cfg(feature = "scene-capture")]
    pub fn set_text_cells(&mut self, cells: Option<TextCells>) {
        self.text_cells = cells;
        self.captured_scene = None;
        self.invalidate_frame();
        self.glyphs.invalidate_plan();
        for src in self.sources.values_mut() {
            src.clear_symbol_buckets();
        }
    }

    #[cfg(feature = "scene-capture")]
    fn active_cells(&self) -> Option<&TextCells> {
        self.text_cells.as_ref().filter(|_| self.scene_capture)
    }

    /// Take the scene captured during the last render, if scene capture is enabled.
    #[cfg(feature = "scene-capture")]
    pub fn take_scene(&mut self) -> Option<Scene> {
        self.captured_scene.take()
    }

    /// MapLibre's `maxZoom` map option: clamps the camera zoom and bounds tile slicing.
    pub fn set_max_zoom(&mut self, max_zoom: f64) {
        self.max_zoom = max_zoom;
        if let Some(ActiveProjection::Globe { view, .. }) = self.projection.active() {
            self.apply_style_projection(*view);
            return;
        }
        self.rebuild_transform();
    }

    /// Moves the camera. Fetched resources and the layer buckets built from them are kept (up
    /// to `MAX_CACHED_TILES` per source), so one renderer can draw many views of its style.
    /// Call `needs()` again afterwards. Sprite sheets are cached separately for 1x and 2x.
    pub fn set_view(&mut self, view: View) {
        self.set_view_inner(view, None);
    }

    /// Experimental north-up pan. The displacement of the camera from the
    /// gesture origin is cumulative and in output pixels (east, south).
    /// Replaying a sample never depends on which frame was drawn last.
    #[doc(hidden)]
    pub fn set_pixel_pan(&mut self, view: View, origin: [f64; 2], offset: [i32; 2]) {
        let ratio = view.pixel_ratio;
        if view.tiled
            || view.margin != 0
            || view.bearing != 0.0
            || self.roll != 0.
            || !(ratio.is_finite() && ratio > 0.0)
            || !(tile::MIN_ZOOM..=self.max_zoom).contains(&view.zoom)
        {
            return self.set_view(view);
        }
        let (w, h) = (view.width as f64, view.height as f64);
        let start = Transform::new(origin, view.zoom, 0., w, h, ratio);
        let pan = tile::PixelPan { origin: start.center, offset };
        let center = pan.center(ratio);
        // Reject stale anchors, world wraps and displacements past the Mercator limit.
        let logical = Transform::new(view.center, view.zoom, 0., w, h, ratio);
        let valid = center[1] >= h / 2.
            && center[1] <= start.world_size - h / 2.
            && (0..2).all(|i| ((center[i] - logical.center[i]) * ratio).abs() <= 0.5001);
        // Snapped lines cost more to draw. Keep the exact view if no pixels could be reused.
        let fits = Self::fits_retained((w * ratio).round() as usize, (h * ratio).round() as usize);
        let reusable = valid && fits && self.scrollable_layers(view.zoom, true).is_some();
        self.set_view_inner(view, reusable.then_some(pan));
    }

    fn set_view_inner(&mut self, view: View, pixel_pan: Option<tile::PixelPan>) {
        let tiled = self.tiled();
        let prev_view = match self.projection.active() {
            Some(ActiveProjection::Globe { view: v, .. }) => Some(*v),
            None => Some(self.view),
            Some(ActiveProjection::Projected(..)) => None,
        };
        if prev_view == Some(view) && self.pixel_pan == pixel_pan {
            if view.tiled != tiled {
                // Tiles keep more points (see `tile_layers`), whose text may need more glyphs.
                self.glyphs.invalidate_plan();
            }
            return;
        }
        if view.width != self.view.width || view.height != self.view.height || view.pixel_ratio != self.view.pixel_ratio
        {
            self.output_space.disarm();
        } else if self.keep_buckets {
            // A tile grid repeats the output size. Arm a lazy reservation for
            // the next draw. Keep any capacity already reserved for another
            // request on this grid.
            if tiled && view.tiled && !self.projection.is_active() {
                self.output_space.arm();
            } else {
                self.output_space.disarm();
            }
        }
        // The lazy reservation is enough for a tile, which needs no warp.
        if !(tiled && view.tiled) || self.projection.is_active() {
            self.claim_output(view.width, view.height, view.pixel_ratio);
        }
        let same_pan_params = prev_view.is_some_and(|pv| {
            self.keep_buckets
                && !self.projection.is_active()
                && !tiled
                && !view.tiled
                && pv.zoom == view.zoom
                && pv.bearing == view.bearing
                && pv.width == view.width
                && pv.height == view.height
                && pv.pixel_ratio == view.pixel_ratio
                && pv.margin == 0
                && view.margin == 0
        });
        self.pixel_pan = pixel_pan;
        let pan = same_pan_params.then(|| self.take_pan_candidates());
        self.sync_pixel_ratio(view.pixel_ratio);
        self.clock += 1;
        self.apply_style_projection(view);
        self.recheck_draw_zooms();
        if let Some(pan) = pan {
            self.restore_pan(pan, view);
        }
    }

    fn sync_pixel_ratio(&mut self, pixel_ratio: f64) {
        if (pixel_ratio > 1.0) != (self.view.pixel_ratio > 1.0) {
            self.settle_hits();
            if !self.style.sprites.is_empty() {
                self.sprites.switch_density(&self.style.sprites, pixel_ratio);
            }
            let mut swapped_raster = false;
            for src in self.sources.values_mut() {
                swapped_raster |= src.swap_density();
            }
            if swapped_raster {
                self.raster_fades = None;
            }
        }
    }

    /// Override `["global-state", ...]` values for subsequent renders. Keys absent from `state`
    /// still fall back to the style's declared `state` defaults; `None` restores all defaults.
    /// Host source filters use the same overrides as layers. The GeoJSON source's own
    /// `filter` and cluster properties read `global-state` as null, as in GL JS.
    /// Clears cached layer buckets only for layout groups whose filter or layout reads a changed
    /// key (and label plans when a symbol layer's filter, layout, or visibility reads a changed
    /// key), keeping paint-only updates bucket-warm along with decoded tiles, sprites and glyphs.
    pub fn set_global_state(&mut self, state: Option<expression::GlobalState>) {
        let state = state.filter(|s| s.values().iter().any(|(_, v)| !v.is_null()));
        if expression::GlobalState::changed_keys(self.global_state.as_ref(), state.as_ref()).next().is_none() {
            return;
        }
        self.settle_hits();
        let changed: Vec<&str> =
            expression::GlobalState::changed_keys(self.global_state.as_ref(), state.as_ref()).collect();
        let intersects = |keys: &BTreeSet<String>| !keys.is_empty() && changed.iter().any(|&k| keys.contains(k));
        let update_projection = intersects(&self.style.projection_state_keys);
        let mut invalidated_layouts: HashMap<&str, hash::HashSet<usize>> = HashMap::default();
        let mut invalidated_rounded: HashMap<&str, hash::HashSet<usize>> = HashMap::default();
        let mut clear_glyph_plan = false;
        for (index, state_keys) in &self.style.state_readers {
            let layer = &self.style.layers[*index];
            let (bucket_dirty, visibility_dirty, paint_dirty) = match state_keys {
                Some(keys) => {
                    let filter_changed = intersects(&keys.filter);
                    // The first override can be a one-shot render. On a later filter
                    // change keep the new settled pixels for repeat draws of this view.
                    if filter_changed && self.global_state.is_some() {
                        self.retained_policy.opt_in_view();
                    }
                    (filter_changed || intersects(&keys.layout), intersects(&keys.visibility), intersects(&keys.paint))
                }
                None => (true, true, true),
            };
            let is_symbol = *layer.layer_type() == LayerType::Symbol;
            if bucket_dirty {
                if let Some(source) = layer.source() {
                    invalidated_layouts.entry(source).or_default().insert(layer.bucket_id);
                }
                if is_symbol {
                    clear_glyph_plan = true;
                }
            } else if paint_dirty
                && *layer.layer_type() == LayerType::Fill
                && let Some(rounding) = render::fill::rounding(layer)
                && intersects(&rounding.global_state_keys())
                && let Some(source) = layer.source()
            {
                invalidated_rounded.entry(source).or_default().insert(layer.bucket_id);
            }
            if visibility_dirty && is_symbol {
                clear_glyph_plan = true;
            }
        }
        let invalidated_layouts: Vec<(String, hash::HashSet<usize>)> =
            invalidated_layouts.into_iter().map(|(s, ls)| (s.to_owned(), ls)).collect();
        let invalidated_rounded: Vec<(String, hash::HashSet<usize>)> =
            invalidated_rounded.into_iter().map(|(s, ls)| (s.to_owned(), ls)).collect();
        let mut transitions = std::mem::take(&mut self.paint_transitions);
        if transitions.clocked() {
            let prior = self.global_state.clone().unwrap_or_default();
            let before = self.eval_context(self.transform.zoom);
            let after = before.clone().with_global_state(state.clone().unwrap_or_default());
            transitions.retain_state(&changed, &prior);
            for &(i, _) in &self.style.state_readers {
                let layer = &self.style.layers[i];
                for change in transition::state_changes(&self.style, layer, &changed, &prior, &before, &after) {
                    transitions.record_change(change);
                }
            }
            let sky = self.style.atmosphere.as_ref();
            transitions.replace_atmosphere(sky, sky, self.style.transition, Some(&prior), |prop, _| {
                !transition::reads_state(prop, &changed) || prop.evaluate(&before).structural_eq(&prop.evaluate(&after))
            });
        }
        self.paint_transitions = transitions;
        self.invalidate_frame();
        #[cfg(feature = "gpu-prototype")]
        self.gpu.invalidate_extrusion_styles();
        self.global_state = state;
        self.forget_draw_zooms();
        if update_projection {
            self.refresh_style_projection();
        }
        if clear_glyph_plan {
            self.glyphs.invalidate_plan();
        }
        for (source, layouts) in invalidated_layouts {
            if let Some(src) = self.sources.get_mut(&source) {
                src.retain_buckets(&mut |k| !layouts.contains(&k.layout_group()));
            }
        }
        for (source, layouts) in invalidated_rounded {
            if let Some(src) = self.sources.get_mut(&source) {
                src.retain_buckets(
                    &mut |k| !matches!(k, render::BucketKey::RoundedFill { layout, .. } if layouts.contains(layout)),
                );
            }
        }
    }

    /// Parse a JSON object of `global-state` overrides (`None` or empty string restores defaults).
    pub fn set_global_state_json(&mut self, json: Option<&str>) -> Result<(), Error> {
        let Some(json) = json.filter(|s| !s.is_empty()) else {
            self.set_global_state(None);
            return Ok(());
        };
        let value: J = serde_json::from_str(json).map_err(|e| Error::Style(format!("global state: {e}")))?;
        let state =
            expression::GlobalState::from_values(&value).map_err(|e| Error::Style(format!("global state: {e}")))?;
        self.set_global_state(Some(state));
        Ok(())
    }

    /// For hosts running overlapping renders on one renderer (each one's `set_view`, `needs`,
    /// `provide` rounds interleaved with the others'): tiles needed or provided from now on are
    /// kept for render `ticket`. Give each render an increasing ticket, set it before each of its
    /// calls (after `set_view`, which advances the clock itself), and draw with
    /// `render_retaining` the oldest ticket still in progress, so that no render drops tiles
    /// another one still has to draw (which it would fetch again).
    /// With `false`, a render drops each fill and line bucket once the last layer using it is
    /// drawn, instead of keeping it for later renders: a renderer that draws one view needs less
    /// memory (WASM memory never shrinks, so its peak is what a host must fit).
    /// Nor does it keep glyph files, so text that needs other letters of one asks for it again.
    /// A one-shot render also bypasses the compiled sky's ray cache. It does not
    /// evict cached rays belonging to other renderers that share the style.
    pub fn set_keep_buckets(&mut self, keep: bool) {
        self.invalidate_frame();
        self.keep_buckets = keep;
        if keep {
            self.forget_draw_zooms();
        }
        *self.last_placement.get_mut() = None;
        #[cfg(feature = "cpu-extrusion")]
        {
            *self.shadow_strips.get_mut() = Default::default();
        }
        self.glyphs.store.set_keep_files(keep);
        if keep {
            self.output_space.disarm();
        } else if self.view.tiled && !self.projection.is_active() {
            self.output_space.arm();
        }
    }

    pub fn set_ticket(&mut self, ticket: u64) {
        self.clock = ticket;
    }

    /// The render of `ticket` finished, failed or was cancelled: tiles only it needed may go, even
    /// while an older render is still in progress. Without this call they stay until the oldest
    /// ticket passed to `render_retaining` is a later one, so one slow render keeps the tiles of
    /// all that start after it.
    pub fn end_ticket(&mut self, ticket: u64) {
        self.ended_tickets.insert(ticket);
    }

    /// Temporarily reuse small meshes while multiple requests share this renderer.
    /// Disable when the last request finishes to release all inactive cameras.
    #[doc(hidden)]
    pub fn reuse_projected_views(&mut self, enabled: bool) {
        self.projection.set_reuse_views(enabled);
    }

    /// Renders `view`, a box in a projected CRS, instead of a Mercator camera. Layers drawn from
    /// vertices (background, fill, line, circle, heatmap, symbol) and tiled rasters / DEMs are
    /// rendered directly into the projected output; image sources are rendered in Mercator and
    /// warped. Call `needs()` again afterwards.
    pub fn set_projected_view(&mut self, view: &reproject::ProjectedView) -> Result<(), Error> {
        let pitch = self.projected_pitch(view);
        if matches!(self.projection.active(), Some(ActiveProjection::Projected(v, warp)) if v == view && warp.has_crs_pitch(pitch))
        {
            #[cfg(feature = "gpu-prototype")]
            if self.has_old_picture() {
                return self.show_projected(view, pitch);
            }
            return Ok(());
        }
        self.show_projected(view, pitch)
    }

    fn show_projected(&mut self, view: &reproject::ProjectedView, pitch: f64) -> Result<(), Error> {
        let tiled = self.tiled();
        self.claim_output(view.width, view.height, view.pixel_ratio);
        let cached = self.projection.take_suspended(view, pitch);
        let (next, mercator) = if let Some((v, warp, camera)) = cached {
            (ActiveProjection::Projected(v, warp), Some(camera))
        } else {
            let previous = match self.projection.active() {
                Some(ActiveProjection::Projected(v, warp)) if v.projjson == view.projjson => Some(warp.as_ref()),
                _ => None,
            };
            let (warp, camera) = reproject::Warp::for_camera(view, previous, pitch, [0.; 4])?;
            (ActiveProjection::Projected(view.clone(), Rc::new(warp)), camera)
        };
        #[cfg(feature = "gpu-prototype")]
        let (next, mercator) = self.drape_projected(next, mercator, pitch)?;
        self.projection.suspend_current(view, self.view);
        // An empty warp keeps the previous Mercator view. Its cached sprite
        // and {ratio} tiles must stay at that view's density as well.
        if let Some(mercator) = mercator {
            self.sync_pixel_ratio(mercator.pixel_ratio);
            self.view = mercator;
        }
        self.clock += 1;
        self.pixel_pan = None;
        self.replace_projection(Some(next));
        if view.tiled != tiled {
            self.glyphs.invalidate_plan();
        }
        self.recheck_draw_zooms();
        Ok(())
    }

    /// Whether the view is a tile of a grid (`View::tiled`, `ProjectedView::tiled`).
    fn tiled(&self) -> bool {
        self.projection.tiled(self.view.tiled)
    }

    /// Release tile data after the last outstanding render or export finishes.
    /// Keeps the style, source definitions, current sprite density and glyphs. With `keep_parent`,
    /// each source may also keep one vector tile sliced for the current view.
    /// This discards outstanding tile requests, so do not call it between fetch rounds.
    pub fn trim_tiles(&mut self, keep_parent: bool) {
        self.invalidate_frame();
        self.output_space.reset(!self.keep_buckets);
        *self.last_placement.get_mut() = None;
        #[cfg(feature = "cpu-extrusion")]
        {
            *self.shadow_strips.get_mut() = Default::default();
        }
        self.raster_fades = None;
        self.requested.get_mut().clear();
        self.glyphs.clear_requests();
        self.sprites.trim();
        for src in self.sources.values_mut() {
            src.trim_for_memory(keep_parent, self.clock);
        }
    }

    /// Drops the least recently needed tiles of each source beyond `MAX_CACHED_TILES`, and then
    /// evicts globally oldest tiles across all sources whenever retained tile + bucket memory
    /// exceeds `MAX_CACHED_BYTES`. Tiles needed by a ticket from `oldest` on that has not ended
    /// stay; 0 (no tickets) keeps only those of the current view.
    fn evict(&mut self, oldest: u64) {
        let keep_since = if oldest == 0 { self.clock } else { oldest.min(self.clock) };
        // Older tickets are over in any case.
        self.ended_tickets.retain(|&t| t >= keep_since);
        let live = source::LiveTickets { since: keep_since, ended: &self.ended_tickets };
        for src in self.sources.values_mut() {
            src.evict(live);
        }
        self.evict_over_budget(keep_since, source::MAX_CACHED_BYTES);
    }

    fn evict_over_budget(&mut self, keep_since: u64, budget: usize) {
        let mut total: usize = self.sources.values().map(source::Source::cached_bytes).sum();
        if total <= budget {
            return;
        }
        let mut names: Vec<String> = self.sources.keys().cloned().collect();
        names.sort_unstable();
        let mut candidates = Vec::new();
        let live = source::LiveTickets { since: keep_since, ended: &self.ended_tickets };
        for (src_idx, name) in names.iter().enumerate() {
            if let Some(src) = self.sources.get(name) {
                src.evictable_entries(live, src_idx, &mut candidates);
            }
        }
        crate::sort_cold_by(&mut candidates, |a, b| (a.clock, a.src_idx, a.entry).cmp(&(b.clock, b.src_idx, b.entry)));
        for candidate in candidates {
            if total <= budget {
                break;
            }
            if let Some(src) = self.sources.get_mut(&names[candidate.src_idx]) {
                let freed = src.evict_entry(candidate.entry);
                total = total.saturating_sub(freed);
            }
        }
    }

    /// MapLibre's `crossSourceCollisions` map option: when off, symbols only collide with
    /// symbols of the same source.
    pub fn set_cross_source_collisions(&mut self, enabled: bool) {
        self.invalidate_frame();
        self.cross_source_collisions = enabled;
    }

    /// MapLibre's `showCollisionBoxes`: draw the collision boxes and circles of symbol layers,
    /// blue for placed and red for hidden symbols.
    pub fn set_collision_debug(&mut self, enabled: bool) {
        self.invalidate_frame();
        self.collision_debug = enabled;
    }

    /// Edge antialiasing of SDF text. The default matches GL JS.
    pub fn set_text_quality(&mut self, quality: TextQuality) {
        if self.text_quality == quality {
            return;
        }
        self.invalidate_frame();
        self.text_quality = quality;
        // Glyphs drawn from declared fonts change, and symbol buckets hold them.
        if self.glyphs.set_linear_sdf(quality.linear_sdf()) {
            for source in self.sources.values_mut() {
                source.clear_symbol_buckets();
            }
        }
    }

    /// Where labels may break into lines. The default is UAX #14.
    pub fn set_line_breaking(&mut self, mode: LineBreaking) {
        if self.line_breaking == mode {
            return;
        }
        self.invalidate_frame();
        self.line_breaking = mode;
        for source in self.sources.values_mut() {
            source.clear_symbol_buckets();
        }
    }

    /// Match MapLibre GL JS rendering more closely where ml2d-render intentionally departs from it
    /// (GL JS line breaking and GL JS variable tile zooms past 60 degrees pitch). Turning it on
    /// also sets `LineBreaking::GlJs` and `TextQuality::GlJs`; turning it off restores
    /// `LineBreaking::Unicode`.
    pub fn set_gl_js_compat(&mut self, enabled: bool) {
        if self.gl_js_compat != enabled {
            self.invalidate_frame();
            self.gl_js_compat = enabled;
            self.recheck_draw_zooms();
        }
        self.set_line_breaking(if enabled { LineBreaking::GlJs } else { LineBreaking::Unicode });
        if enabled {
            self.set_text_quality(TextQuality::GlJs);
        }
    }

    /// Find the words of scripts without spaces, so that their labels can wrap. `None` (default) uses
    /// the dictionary of the `word-breaks` feature. Without it, they stay on one line.
    pub fn set_word_breaker(&mut self, breaker: Option<WordBreaker>) {
        self.invalidate_frame();
        self.glyphs.store.set_word_breaker(breaker);
        for source in self.sources.values_mut() {
            source.clear_symbol_buckets();
        }
    }

    /// Source IDs and raw attribution HTML in order of first visible layer.
    /// Visibility depends on zoom and layout, not pixel coverage or tile availability.
    /// Read this with the same view and state as the rendered image.
    pub fn attributions(&self) -> Vec<Attribution<'_>> {
        if self.export.is_some() || self.active_warp().is_some_and(|w| w.is_empty()) {
            return Vec::new();
        }
        let remaining = self
            .sources
            .values()
            .filter(|s| s.attribution.as_deref().is_some_and(|html| !html.trim().is_empty()))
            .count();
        if remaining == 0 {
            return Vec::new();
        }
        let ctx = self.eval_context(self.transform.zoom);
        let mut seen = hash::HashSet::default();
        let mut out = Vec::with_capacity(remaining);
        for layer in &self.style.layers {
            let Some(id) = layer.source() else { continue };
            let Some(html) = self.sources.get(id).and_then(|s| s.attribution.as_deref()) else { continue };
            if *layer.layer_type() == LayerType::Background
                || !self.loads_layer(layer)
                || seen.contains(id)
                || html.trim().is_empty()
                || layer.is_hidden(&ctx)
            {
                continue;
            }
            seen.insert(id);
            out.push(Attribution { source: id, html });
            if out.len() == remaining {
                break;
            }
        }
        out
    }

    /// The provided resources that could not be read since the last call. They draw as if they were
    /// empty or missing. A resource provided as `None` is not a failure.
    pub fn take_failures(&mut self) -> Vec<ResourceFailure> {
        self.failures.take()
    }

    /// [`Renderer::take_failures`] for hosts that exchange JSON. `None` if there are none.
    pub fn take_failures_json(&mut self) -> Option<String> {
        let failures: Vec<J> = self
            .take_failures()
            .into_iter()
            .map(|f| serde_json::json!({ "url": f.url, "kind": f.kind, "message": f.message }))
            .collect();
        (!failures.is_empty()).then(|| J::Array(failures).to_string())
    }

    /// Serialize individual attributions for hosts that exchange JSON.
    pub fn attributions_json(&self) -> String {
        let attrs = self.attributions();
        if attrs.is_empty() {
            "[]".to_owned()
        } else {
            serde_json::to_string(&attrs).expect("string fields are serializable")
        }
    }

    fn draws_layer(&self, layer: &style::Layer) -> bool {
        layer_traits::traits(layer.layer_type()).drawn
            && (*layer.layer_type() != LayerType::FillExtrusion
                || !self.active_warp().is_some_and(|w| w.is_globe() && w.globeness() > 0.))
    }

    /// Whether the source of a layer is needed. Perspective frames draw globe buildings separately from the base map.
    fn loads_layer(&self, layer: &style::Layer) -> bool {
        self.draws_layer(layer) || (cfg!(feature = "gpu-prototype") && layer_traits::traits(layer.layer_type()).drawn)
    }

    /// Sources referenced by layers visible at the current zoom.
    fn used_sources(&self) -> BTreeSet<&str> {
        if let Some(id) = &self.export {
            return BTreeSet::from([id.as_str()]);
        }
        let eval_ctx = self.eval_context(self.transform.zoom);
        let used = self
            .style
            .layers
            .iter()
            .filter(|l| self.loads_layer(l) && !l.is_hidden(&eval_ctx))
            .filter_map(|l| l.source());
        #[cfg(feature = "gpu-prototype")]
        let used = used.chain(self.terrain_source().map(|(id, _)| id));
        used.collect()
    }

    /// Freeze a loaded GeoJSON source's tile IDs for GL JS render tests.
    /// Preserve the original bucket zoom and world copies as the camera moves.
    #[cfg(feature = "render-tests")]
    pub fn pause_geojson_tiles(&mut self, id: &str) -> bool {
        let Some(src) = self.sources.get(id) else { return false };
        if !matches!(src.data, Data::GeoJson { .. }) || !self.used_sources().contains(id) {
            return false;
        }
        let tiles = self.covering(src);
        self.sources.get_mut(id).unwrap().paused_cover = Some(tiles);
        true
    }

    /// Take glyphs from `cache` instead of listing them in [`needs`](Self::needs), and add those
    /// provided. Set it before the first `needs`. Fonts declared by the style do not use it.
    fn eval_context(&self, zoom: f64) -> expression::EvalContext<'_> {
        let globals = expression::Globals::at_zoom(zoom).with_bearing(self.transform.heading_deg());
        let mut ctx = expression::EvalContext::with_globals(globals).with_supported_script(self.style.script_check());
        if let Some(state) = &self.global_state {
            ctx = ctx.with_global_state(state.clone());
        }
        ctx
    }

    // Only the experimental perspective API tilts explicit CRS viewports.
    fn projected_pitch(&self, view: &reproject::ProjectedView) -> f64 {
        #[cfg(feature = "gpu-prototype")]
        if self.gpu_view && !view.tiled && view.margin == 0 {
            return self.pitch;
        }
        let _ = view;
        0.
    }

    // The requested pitch survives a switch to tiles or a projected box, but
    // style expressions must see the camera actually drawing this frame.
    fn style_pitch(&self) -> f64 {
        if let Some(ActiveProjection::Projected(view, _)) = self.projection.active() {
            return self.projected_pitch(view);
        }
        if self.tiled() || self.transform.identity {
            return 0.;
        }
        #[cfg(feature = "gpu-prototype")]
        if let Some(pitch) = self.gpu.ground_pitch {
            return pitch;
        }
        self.pitch
    }

    fn ctx(&self) -> render::Ctx<'_> {
        self.ctx_for(&self.transform)
    }

    fn ctx_for<'a>(&'a self, transform: &'a Transform) -> render::Ctx<'a> {
        let mut ctx = render::Ctx::new(transform, self.sprites.images());
        ctx.pitch = self.style_pitch();
        #[cfg(feature = "gpu-prototype")]
        {
            ctx.stands =
                self.gpu.software_lift.as_ref().map(|_| transform.warp().is_some_and(|w| w.relief().is_some()));
        }
        #[cfg(feature = "label-reports")]
        {
            ctx.keep_label_text = self.label_reports;
        }
        ctx.text_quality = self.text_quality;
        ctx.line_breaking = self.line_breaking;
        ctx.keep_buckets = self.keep_buckets;
        #[cfg(feature = "cpu-extrusion")]
        {
            ctx.shadow_strips = Some(&self.shadow_strips);
            ctx.light = self.style.light.as_deref();
            ctx.tiled = self.tiled();
        }
        ctx.source_state = self.style.source_filters.state(self.global_state.as_ref());
        #[cfg(feature = "scene-capture")]
        {
            ctx.cells = self.active_cells();
        }
        #[cfg(feature = "font-faces")]
        let ctx = {
            let mut ctx = ctx;
            ctx.script_check = self.style.script_check();
            ctx
        };
        ctx.with_state(self.global_state.as_ref(), Some(self.feature_state.states()))
            .with_bucket_inputs(&self.bucket_inputs, self.queries_enabled)
            .with_paint_transitions((!self.paint_transitions.is_empty()).then_some(&self.paint_transitions))
    }

    fn symbol_key(&self, layer: &style::Layer, tile: RenderTile, layers: Option<&VectorLayers>) -> render::BucketKey {
        render::BucketKey::Symbol {
            layout: layer.bucket_id,
            #[cfg(feature = "scene-capture")]
            cells: self.active_cells().is_some(),
            wrap: tile.wrap,
            // Symbols use the output DPR even when the intermediate Mercator
            // picture is downscaled to bound raster memory.
            pixel_ratio: self.view.pixel_ratio.to_bits(),
            tiled: self.tiled(),
            half_buffer: layers.is_some_and(VectorLayers::has_half_buffer),
        }
    }

    /// `*-layer-opacity`, if the layer type has one.
    fn layer_opacity(&self, layer: &style::Layer) -> Option<f64> {
        let key = layer.layer_type().layer_opacity_key()?;
        let p = layer.paint(key);
        let eval_ctx = self.eval_context(self.transform.zoom);
        let value = match self.paint_transitions.get(layer.index, key) {
            Some(active) => active.evaluate(self.paint_transitions.now_ms(), p, &|prop, state| match state {
                Some(state) => prop.evaluate(&eval_ctx.clone().with_global_state(state.clone())),
                None => prop.evaluate(&eval_ctx),
            }),
            None => p.evaluate(&eval_ctx),
        };
        let opacity = render::num(&value);
        // Both bucket retention and drawing must skip layers that composite at zero alpha.
        // Keep the original precision for the opaque-pass threshold.
        Some(if opacity as f32 == 0.0 { 0.0 } else { opacity })
    }

    /// `*-layer-blend` (`normal` if the layer type has none).
    fn layer_blend(&self, layer: &style::Layer) -> render::raster::LayerBlend {
        layer.blend.unwrap_or_else(|| style::blend_at(layer, &self.eval_context(self.transform.zoom)))
    }

    /// Non-premultiplied RGBA8, row-major.
    pub fn render(&mut self) -> Result<Vec<u8>, Error> {
        self.render_retaining(self.clock)
    }

    /// Test-only overdraw inspector for static Mercator fills and lines above
    /// one opaque background. GL JS disables offscreen layer blending here.
    #[cfg(feature = "render-tests")]
    pub fn render_overdraw(&self) -> Result<Vec<u8>, Error> {
        if !self.frame_needs().is_empty() {
            return Err(Error::NotReady);
        }
        let t = &self.transform;
        let [w, h] = t.pixel_size();
        let ctx = self.ctx();
        let eval = self.eval_context(t.zoom);
        let mut layers = self.style.layers.iter().filter(|l| self.draws_layer(l) && !l.is_hidden(&eval));
        if self.active_warp().is_some()
            || self.view.margin != 0
            || !layers.next().is_some_and(|l| l.layer_type() == &LayerType::Background)
        {
            return Err(Error::Unsupported("overdraw view or background".into()));
        }
        let mut target = render::raster::Target::inspector(w, h);
        let mut frame = FrameTiles::default();
        for layer in layers {
            let source = layer.source().and_then(|name| Some((name, self.sources.get(name)?)));
            let Some((name, src)) = source else { return Err(Error::Unsupported("overdraw source".into())) };
            let resolved = frame.get(self, name, src);
            self.with_tiles(resolved, &ctx, src, layer, (w, h, target.clip), |tiles| {
                match layer.layer_type() {
                    LayerType::Fill => {
                        render::fill::draw(
                            &mut target,
                            layer,
                            &ctx,
                            tiles,
                            render::Pass::All,
                            None,
                            #[cfg(feature = "scene-capture")]
                            None,
                        );
                    }
                    LayerType::Line => {
                        let maxzoom =
                            src.line_maxzoom().ok_or_else(|| Error::Unsupported("overdraw line source".into()))?;
                        render::line::draw(
                            &mut target,
                            layer,
                            &ctx,
                            tiles,
                            (maxzoom, self.max_zoom),
                            None,
                            None,
                            #[cfg(feature = "scene-capture")]
                            None,
                        );
                    }
                    _ => return Err(Error::Unsupported("overdraw layer".into())),
                }
                Ok(())
            })?;
        }
        Ok(target.px.data.into_flattened())
    }

    /// `render`, keeping the cached tiles needed by tickets `oldest` and later (see `set_ticket`);
    /// 0 is `render`.
    pub fn render_retaining(&mut self, oldest: u64) -> Result<Vec<u8>, Error> {
        self.render_output(oldest).map(FrameOutput::into_bytes)
    }

    /// Like [Self::render_retaining], with shareable output for bindings.
    #[doc(hidden)]
    pub fn render_output(&mut self, oldest: u64) -> Result<FrameOutput, Error> {
        self.validate_batches()?;
        #[cfg(feature = "gpu-prototype")]
        self.forget_larger_picture();
        if !self.frame_needs().is_empty() {
            return Err(Error::NotReady);
        }
        self.change_pixels(Change::EndFade);
        self.fades = None;
        self.raster_fades = None;
        self.step_paint_transitions(None);
        Ok(self.render_inner(Some(oldest), None, None, None, None).expect("uninterruptible draw"))
    }

    /// Render successive camera views with symbol fades. Supply a monotonic timestamp
    /// in units of one symbol fade duration. Pass `None` to disable fades.
    /// For independent raster and symbol fades, use [Self::render_frame_ms].
    pub fn render_frame(&mut self, oldest: u64, time: Option<f64>) -> Result<(Vec<u8>, bool), Error> {
        self.render_frame_output(oldest, time).map(|(frame, pending)| (frame.into_bytes(), pending))
    }

    /// Like [Self::render_frame], with shareable output for bindings.
    #[doc(hidden)]
    pub fn render_frame_output(&mut self, oldest: u64, time: Option<f64>) -> Result<(FrameOutput, bool), Error> {
        Ok(self
            .render_frame_with_clocks(oldest, time.filter(|t| t.is_finite()), None, None)?
            .expect("uninterruptible draw"))
    }

    /// Render successive camera views with symbol and raster fades. Supply a monotonic
    /// timestamp `now_ms` in milliseconds (pass `None` to disable all fades) and
    /// `symbol_fade_duration` in milliseconds (`<= 0` disables symbol fades while raster
    /// layers still crossfade according to `raster-fade-duration`).
    /// Unlike render(), this draws available data while needs() is nonempty.
    /// Provide outstanding resources and draw again as they arrive. Tiles
    /// still require complete resources. The first frame is settled.
    /// The flag requests another frame even if the camera has stopped moving.
    /// A static render resets the sequence. Use one renderer per animated view.
    /// During a stationary fade the renderer can retain collision placements
    /// and up to 16 MiB of background pixels until the fade ends or inputs change.
    /// Repeated previews waiting only for glyphs can reuse the same background
    /// buffer while placing symbols again as new ranges arrive.
    pub fn render_frame_ms(
        &mut self,
        oldest: u64,
        now_ms: Option<f64>,
        symbol_fade_duration: f64,
    ) -> Result<(Vec<u8>, bool), Error> {
        self.render_frame_ms_output(oldest, now_ms, symbol_fade_duration)
            .map(|(frame, pending)| (frame.into_bytes(), pending))
    }

    /// Like [Self::render_frame_ms], with shareable output for bindings.
    #[doc(hidden)]
    pub fn render_frame_ms_output(
        &mut self,
        oldest: u64,
        now_ms: Option<f64>,
        symbol_fade_duration: f64,
    ) -> Result<(FrameOutput, bool), Error> {
        Ok(self.render_frame_ms_until(oldest, now_ms, symbol_fade_duration, None)?.expect("uninterruptible draw"))
    }

    /// A host may abandon a refresh when newer input is waiting. No partial
    /// image or query index is published. A cancelled draw returns Ok(None).
    #[doc(hidden)]
    pub fn render_frame_ms_until(
        &mut self,
        oldest: u64,
        now_ms: Option<f64>,
        symbol_fade_duration: f64,
        interrupt: Option<&dyn Fn() -> bool>,
    ) -> Result<Option<(FrameOutput, bool)>, Error> {
        let now_ms = now_ms.filter(|t| t.is_finite());
        let symbol_time = now_ms
            .filter(|_| symbol_fade_duration.is_finite() && symbol_fade_duration > 0.0)
            .map(|t| t / symbol_fade_duration)
            .filter(|t| t.is_finite());
        self.render_frame_with_clocks(oldest, symbol_time, now_ms, interrupt)
    }

    fn render_frame_with_clocks(
        &mut self,
        oldest: u64,
        symbol_time: Option<f64>,
        now_ms: Option<f64>,
        interrupt: Option<&dyn Fn() -> bool>,
    ) -> Result<Option<(FrameOutput, bool)>, Error> {
        // The CPU draws no terrain, and so no more than the view from above.
        #[cfg(feature = "gpu-prototype")]
        {
            self.forget_reach();
            self.forget_larger_picture();
        }
        if self.tiled() {
            return self.render_output(oldest).map(|rgba| Some((rgba, false)));
        }
        if interrupt.is_some_and(|stop| stop()) {
            return Ok(None);
        }
        self.validate_batches()?;
        let pending = self.frame_needs();
        let glyph_only = pending.glyph_only;
        self.preview = !pending.is_empty();
        self.glyph_preview = glyph_only;
        let glyph_wait =
            glyph_only
                && self.keep_buckets
                && !self.glyphs.store.has_faces()
                && !self.style.layers.iter().any(|l| {
                    l.layer_type() == &LayerType::Raster && !l.is_hidden(&self.eval_context(self.transform.zoom))
                });
        if self.preview {
            self.change_pixels(Change::Preview { glyph_wait });
        }
        self.step_paint_transitions(now_ms);
        let paint_pending = now_ms.is_some() && !self.paint_transitions.is_empty();
        // A retained draw can skip placement and raster tile selection entirely.
        // Run both on the first frame of a new clock to seed the next zoom's fade.
        if (symbol_time.is_some() && self.fades.is_none()) || (now_ms.is_some() && self.raster_fades.is_none()) {
            self.change_pixels(Change::FirstClock);
        }
        if symbol_time.is_none() {
            self.change_pixels(Change::EndFade);
        }
        // A partial layer pass must not become the previous frame for
        // cross-tile matching or raster fades. Only cancellable draws pay for
        // a snapshot. The buckets and textures themselves remain shared.
        let history =
            interrupt.map(|_| (self.fades.as_ref().map(|f| Box::new(f.history())), self.raster_fades.clone()));
        let mut fades = self.fades.take();
        let animation = symbol_time.map(|t| (fades.get_or_insert_with(Default::default).as_mut(), t));
        let mut raster_fades = self.raster_fades.take();
        // The new cover alone doesn't include departing rasters. As with
        // previews, let the draw stamp the tiles it still uses before eviction.
        let defer_eviction =
            self.preview || (now_ms.is_some() && raster_fades.as_ref().is_some_and(|rf| !rf.rendered.is_empty()));
        let raster_animation = now_ms.map(|t| (raster_fades.get_or_insert_with(Default::default).as_mut(), t));
        let reserve = self.preview && self.uses_glyphs() && !self.glyphs.store.has_faces();
        if reserve {
            self.ensure_glyph_plan();
            self.glyphs.reserve_planned();
        }
        let result =
            self.render_inner((!defer_eviction).then_some(oldest), animation, raster_animation, None, interrupt);
        if reserve {
            self.glyphs.store.release();
        }
        let raster_pending = now_ms.is_some() && raster_fades.as_ref().is_some_and(|rf| rf.pending);
        if let Some(f) = &mut fades {
            if glyph_wait && !raster_pending && !paint_pending && result.is_some() {
                // Wait for a second preview at this camera before copying pixels.
                f.waiting_for_glyphs = true;
            } else if f.pending && !self.preview && !raster_pending && !paint_pending && result.is_some() {
                f.waiting_for_glyphs = false;
                f.stationary = true;
            } else {
                f.invalidate_frame();
                self.change_pixels(Change::EndFade);
            }
        }
        if defer_eviction {
            self.preview = false;
            self.glyph_preview = false;
            if result.is_some() {
                self.evict(oldest.min(self.clock));
            }
        }
        if result.is_none() {
            (self.fades, self.raster_fades) = history.expect("only cancellable draws stop early");
            self.invalidate_frame();
            return Ok(None);
        }
        if let (Some(rf), Some(ms)) = (&mut raster_fades, now_ms) {
            rf.prune(ms, &self.style, &self.sources);
        }
        if symbol_time.is_some() {
            self.fades = fades;
        }
        if now_ms.is_some() {
            self.raster_fades = raster_fades;
        }
        Ok(result.map(|rgba| (rgba, self.fades.as_ref().is_some_and(|f| f.pending) || raster_pending || paint_pending)))
    }

    fn render_empty_projection(
        &mut self,
        w: &reproject::Warp,
        animation: Option<(&mut symbol::fade::Fades, f64)>,
        index: Option<Box<FeatureIndex>>,
    ) -> FrameOutput {
        if let Some((fades, _)) = animation {
            *fades = Default::default();
        }
        #[cfg(test)]
        self.probe.path.set(frame_bench::FramePath::Empty);
        let len = (w.size[0] - 2 * w.margin) * (w.size[1] - 2 * w.margin) * 4;
        self.change_pixels(Change::EmptyProjection);
        self.store_feature_index(index);
        #[cfg(feature = "scene-capture")]
        {
            self.captured_scene = None;
        }
        FrameOutput::Owned(vec![0; len])
    }

    #[expect(clippy::too_many_arguments)]
    fn apply_scroll_base<'a>(
        &'a self,
        base: &mut retained::PanBackground,
        scroll: retained::Scroll,
        arrived: Vec<[usize; 4]>,
        ctx: &render::Ctx,
        frame: &mut FrameTiles<'a>,
        visible: &[bool],
        clear: Option<[u8; 4]>,
    ) {
        let [w, h] = ctx.transform.pixel_size();
        debug_assert_eq!(base.pixels.len(), w * h);
        let mut dirty = scroll.apply(&mut base.pixels, w, h);
        if !arrived.is_empty() {
            dirty.extend(arrived);
            retained::coalesce_dirty_rects(&mut dirty);
        }
        let mut surface = render::raster::Target::from_pixels(w, h, std::mem::take(&mut base.pixels));
        self.paint_regions(
            &mut surface,
            ctx,
            frame,
            &symbol::fade::Placed::default(),
            &[],
            &dirty,
            visible,
            clear,
            None,
        );
        base.pixels = surface.px.data;
    }

    fn index_scroll_base<'a>(
        &'a self,
        index: &mut FeatureIndex,
        ctx: &render::Ctx,
        frame: &mut FrameTiles<'a>,
        visible: &[bool],
        size: (usize, usize),
    ) {
        // The overlap contains pixels, not hits. Index the whole viewport
        // in style order before the symbol pass appends its own records.
        for (i, (layer, &show)) in self.style.layers.iter().zip(visible).enumerate() {
            if show
                && query::supports_layer(layer.layer_type())
                && let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s))
            {
                let tiles = frame.get(self, name, src);
                if !index.skip(i) {
                    self.index_vector_layer(index, layer, ctx, src, tiles, size);
                }
            }
        }
    }

    fn prepare_frame_symbols<'a>(
        &'a self,
        view: &draw_view::DrawView<'_>,
        out_ctx: &render::Ctx,
        frame: &mut FrameTiles<'a>,
        skip_placement: bool,
        animation: Option<(&mut symbol::fade::Fades, f64)>,
        visible: &mut [bool],
    ) -> symbol::fade::Placed {
        let mut placed = if skip_placement {
            symbol::fade::Placed::default()
        } else {
            animation.as_ref().and_then(|(f, _)| f.placed.clone()).unwrap_or_else(|| {
                let placement = view.placement.as_deref().map(|t| self.ctx_for(t));
                // Fades change what they are given, so a second copy would cost more than it saves.
                self.place_symbols(placement.as_ref().unwrap_or(out_ctx), frame, animation.is_none())
            })
        };
        if let Some((fades, time)) = animation {
            // Keep the unfaded placement until a resource or the camera
            // changes. Fades::update still runs every frame.
            if (fades.stationary || (self.glyph_preview && fades.waiting_for_glyphs)) && fades.placed.is_none() {
                fades.placed = Some(placed.clone());
            }
            fades.update(time, out_ctx.transform, &self.style, &mut placed, self.preview);
            for &(index, group) in &self.style.symbols {
                visible[index] |= placed.leaders[group].is_some();
            }
        }
        placed
    }

    fn draw_warped_raster_layer(
        &self,
        (target, out): (&mut render::raster::Target, &mut render::raster::Target),
        wp: &reproject::Warp,
        ctx: &render::Ctx,
        i: usize,
        (src, params, blend): &(&Source, render::raster_layer::RasterParams, render::raster::LayerBlend),
        mut raster_animation: Option<(&mut RasterFades, f64)>,
    ) -> bool {
        let ra = raster_animation.as_mut().map(|(rf, ms)| (&mut **rf, *ms));
        if self.draw_projected_raster(out, wp, src, i, params, *blend, ra) {
            return true;
        }
        if *blend != render::raster::LayerBlend::Normal {
            // Draw alone into the Mercator picture, warp, then blend into the map.
            if self.draw_raster(target, params, ctx, src, i, raster_animation) {
                let mut off = out.offscreen();
                wp.composite(target, ctx.transform, &mut off);
                out.composite(&off, 1.0, *blend);
            }
            return true;
        }
        false
    }

    fn finish_frame_surfaces(
        &self,
        target: &mut render::raster::Target,
        out: &mut Option<render::raster::Target>,
        draw_warp: Option<&reproject::Warp>,
        t: &Transform,
        full: &layer_draw::FullDraw<'_>,
        apply_boundary_aa: bool,
    ) {
        match (draw_warp, out) {
            (Some(wp), Some(o)) => {
                if full.warped_pending {
                    wp.composite(target, t, o);
                }
                render::heatmap::reapply(o, &full.heatmaps);
                if apply_boundary_aa {
                    wp.apply_boundary_aa(o);
                }
                if let Some((sky, view)) = self.sky(t.zoom) {
                    sky.draw(o, &view, wp);
                }
                self.draw_atmosphere(o, wp, t.zoom);
            }
            _ => render::heatmap::reapply(target, &full.heatmaps),
        }
    }

    fn render_inner(
        &mut self,
        evict_before: Option<u64>,
        mut animation: Option<(&mut symbol::fade::Fades, f64)>,
        mut raster_animation: Option<(&mut RasterFades, f64)>,
        prepare: Option<(usize, OutputReservation)>,
        interrupt: Option<&dyn Fn() -> bool>,
    ) -> Option<FrameOutput> {
        use frame_cache::{FramePlan, Start};
        if prepare.is_none() {
            self.glyphs.store.settle();
        }
        if let Some((rf, _)) = &mut raster_animation {
            rf.pending = false;
        }
        if interrupt.is_some_and(|stop| stop()) {
            return None;
        }
        let space = self.output_space.take();
        let mut index = self.new_feature_index();
        #[cfg(feature = "scene-capture")]
        let mut scene: Option<Scene> = None;
        if let Some(w) = self.active_warp().filter(|w| w.is_empty()).cloned() {
            return Some(self.render_empty_projection(&w, animation, index));
        }
        if let Some(oldest) = evict_before {
            self.evict(oldest);
        }
        let visible_ctx = self.eval_context(self.transform.zoom);
        let mut visible: Vec<bool> =
            self.style.layers.iter().map(|l| self.draws_layer(l) && !l.is_hidden(&visible_ctx)).collect();
        #[cfg(all(feature = "gpu-prototype", feature = "cpu"))]
        if self.gpu.ground_pitch.is_some() {
            for (show, layer) in visible.iter_mut().zip(&self.style.layers) {
                *show &= *layer.layer_type() != LayerType::FillExtrusion
                    && self.line_height(layer).is_none()
                    && !self.stands_apart(layer);
            }
        }
        let candidates = self.take_frame_candidates();
        let view = draw_view::DrawView::new(self, &visible);
        let [w, h] = view.size;
        let (start, keep_frame, mut pan) = match candidates.plan(
            self,
            view.size,
            prepare,
            animation.as_ref().map(|(f, _)| &**f),
            raster_animation.is_some(),
        ) {
            FramePlan::Repaint(rf) => {
                #[cfg(test)]
                self.probe.path.set(frame_bench::FramePath::Repaint);
                if let Some((fades, time)) = animation {
                    fades.reuse_settled_placement(time, self.transform.zoom);
                }
                return Some(self.render_dirty_regions(rf, &visible, raster_animation, index));
            }
            FramePlan::Draw { start, keep_frame, seed_pan } => (start, keep_frame, seed_pan),
        };
        let t = view.camera.as_ref();
        let draw_warp = view.warp.as_deref();
        let mercator_drawn = draw_warp.is_none()
            || self.style.layers.iter().zip(&visible).any(|(layer, visible)| *visible && !self.draws_directly(layer));
        let ctx = self.ctx_for(t);
        let out_transform = view.warp.as_ref().map(|w| t.reprojected(Rc::clone(w)));
        let out_ctx = out_transform.as_ref().map(|ot| self.ctx_for(ot));
        let out_ctx = out_ctx.as_ref().unwrap_or(&ctx);
        let clear = self.frame_clear(&visible, out_ctx, view.output_size());
        let mut frame = FrameTiles::default();
        #[cfg(test)]
        self.probe.path.set(match start {
            Start::Clear => frame_bench::FramePath::Clear,
            Start::Prepare(..) => frame_bench::FramePath::Prepare,
            Start::Prepared(_) => frame_bench::FramePath::Prepared,
            Start::Scroll(..) => frame_bench::FramePath::Pan,
            Start::Fade(..) => frame_bench::FramePath::Fade,
        });
        let mut prepare = None;
        let mut prefix = None;
        let mut background = None;
        let scrolling = matches!(start, Start::Scroll(..));
        let start = match start {
            Start::Clear => 0,
            Start::Prepare(stop, reservation) => {
                prepare = Some((stop, reservation));
                0
            }
            Start::Prepared(base) => {
                let next = base.next_layer;
                prefix = Some(base);
                next
            }
            Start::Fade(base) => {
                if let Some(idx) = index.as_deref_mut() {
                    for layer in &base.queries {
                        idx.push_layer(layer.clone());
                    }
                }
                background = Some(base.pixels.as_slice());
                base.stop
            }
            Start::Scroll(mut base, scroll, arrived) => {
                if let Some(idx) = &mut index {
                    idx.defer = self.can_defer_hits();
                }
                let stop = base.stop;
                self.apply_scroll_base(&mut base, scroll, arrived, &ctx, &mut frame, &visible[..stop], clear);
                if let Some(idx) = index.as_deref_mut() {
                    self.index_scroll_base(idx, &ctx, &mut frame, &visible[..stop], (w, h));
                }
                background = Some(pan.insert(base).pixels.as_slice());
                stop
            }
        };
        if interrupt.is_some_and(|stop| stop()) {
            return None;
        }
        let (mut target, mut out) = view.targets(mercator_drawn, prefix, background, space, clear);
        #[cfg(feature = "scene-capture")]
        if self.scene_capture {
            let (sw, sh) = out.as_ref().map_or((target.w, target.h), |o| (o.w, o.h));
            scene = Some(Scene::new(sw, sh));
        }
        let full_target = keep_frame && target.px.len() == w * h;
        let mut layer_max_pad = if full_target {
            let mut v = vec![0.0; self.style.layers.len()];
            for slot in v.iter_mut().take(start) {
                *slot = f64::INFINITY;
            }
            v
        } else {
            Vec::new()
        };
        let placement_margin = view.placement.as_deref().map_or(0.0, Transform::margin);
        // Labels are placed where they are on uneven ground, also those that are part of its picture.
        #[cfg(feature = "gpu-prototype")]
        let lifted = self.gpu.lifted_camera(t);
        #[cfg(feature = "gpu-prototype")]
        let lift_ctx = lifted.as_ref().map(|t| self.ctx_for(t));
        let place_ctx = cfg_select! {
            feature = "gpu-prototype" => lift_ctx.as_ref().unwrap_or(out_ctx),
            _ => out_ctx,
        };
        let placed = self.prepare_frame_symbols(
            &view,
            place_ctx,
            &mut frame,
            prepare.is_some(),
            animation.as_mut().map(|(f, t)| (&mut **f, *t)),
            &mut visible,
        );
        #[cfg(feature = "gpu-prototype")]
        if lifted.is_some() {
            self.gpu.placed.replace(Some(placed.clone()));
        }
        if interrupt.is_some_and(|stop| stop()) {
            return None;
        }
        let mut fade_background = None;
        let mut save = animation
            .as_ref()
            .filter(|(fades, _)| {
                self.can_save_fade_pixels(
                    fades,
                    start,
                    draw_warp.is_none_or(|w| w.is_globe() && !mercator_drawn),
                    out.as_ref().unwrap_or(&target).px.len(),
                )
            })
            .map(|_| &mut fade_background);
        // A saved background keeps the hits below it for the next frames.
        if let Some(idx) = &mut index {
            idx.defer = save.is_none() && prepare.is_none() && self.can_defer_hits();
        }
        // Opaque pass, top-down (see `render::Pass`). Not for a projected view: the warp blends
        // neighboring pixels, and splitting fills into two passes would project outline rings twice.
        // Never bake later opaque layers into the snapshot. After resuming, draw
        // all remaining layers in style order without a depth buffer.
        let opaque_visible = prepare.as_ref().map_or(&visible[..], |(stop, _)| &visible[..*stop]);
        let opaque_drawn = match draw_warp {
            None if start != 0 => vec![false; self.style.layers.len()],
            None => self.opaque_pass(&mut target, &ctx, opaque_visible, &mut frame, clear.is_some()),
            Some(_) => {
                let mut drawn = vec![false; self.style.layers.len()];
                if clear.is_some() {
                    drawn[0] = true;
                }
                drawn
            }
        };
        let used_depth = !target.occ.is_empty();
        // Only layers strictly below the highest occluder can be hidden.
        let top_opaque = opaque_drawn.iter().rposition(|&drawn| drawn).unwrap_or(0);
        // Composite any intermediate Mercator pixels before the next direct layer
        // and once more at the end. Direct rasters and DEMs already draw into `out`.
        let mut full = layer_draw::FullDraw {
            opaque: &opaque_drawn,
            placement_margin,
            warp: draw_warp,
            warped_pending: false,
            // Heatmaps have no depth test. Reapply them over opaque-pass pixels.
            heatmaps: Vec::new(),
            #[cfg(feature = "cpu-extrusion")]
            held_buildings: None,
            held_heatmaps: None,
            last_bucket_use: self.last_bucket_use(&visible),
            index: index.as_deref_mut(),
            padding: &mut layer_max_pad,
            #[cfg(feature = "scene-capture")]
            scene: scene.as_mut(),
        };
        // Anti-alias non-globe projection domain boundaries once immediately after the last visible
        // surface layer (non-`Circle` / non-`Symbol`), so interleaved surface layers above earlier
        // markers are still covered while top markers/labels stay crisp and unclipped.
        let boundary_aa_before =
            draw_warp.filter(|w| !w.is_globe() && !w.all_valid && !w.is_empty()).and_then(|_| {
                self.style.layers.iter().enumerate().skip(start).rev().find_map(|(idx, l)| {
                    (visible[idx] && layer_traits::traits(l.layer_type()).surface).then_some(idx + 1)
                })
            });
        let mut boundary_aa_done = false;
        // Kept pixels of the layers before `start` already have the fog.
        let mut fog = draw_warp.and_then(|_| self.fog(&visible, t.zoom)).filter(|(before, ..)| *before > start);
        let mut draw_fog = |i: usize,
                            target: &mut render::raster::Target,
                            out: &mut Option<render::raster::Target>,
                            full: &mut layer_draw::FullDraw| {
            if let Some((_, sky, view, opacity)) = fog.take_if(|(before, ..)| *before == i)
                && let (Some(wp), Some(o)) = (draw_warp, out)
            {
                if full.warped_pending {
                    wp.composite(target, t, o);
                    full.warped_pending = false;
                }
                sky.draw_fog(o, &view, wp, opacity);
            }
        };
        // Only layers drawn in the opaque pass need distinct depths. A cleared
        // background, if present, is removed from this count at index zero.
        let mut opaque_above = opaque_drawn.iter().filter(|&&drawn| drawn).count();
        for (i, layer) in self.style.layers.iter().enumerate().skip(start) {
            if visible[i] && interrupt.is_some_and(|stop| stop()) {
                return None;
            }
            if visible[i] && layer.layer_type() == &LayerType::Symbol {
                // Earlier roads may already have evaluated the filters for arrows.
                // Only cross an icon layer if every tile is known empty. A missing
                // result leaves the layer for normal placement and drawing.
                if prepare.is_some()
                    && !layer.layout_properties().is_set(expression::style::Layout::TextField)
                    && let Some(tiles) = layer.source().and_then(|name| frame.get_cached(name))
                    && tiles.tiles.iter().all(|tile| ctx.known_empty(layer, *tile))
                {
                    continue;
                }
                if let Some((_, reservation)) = prepare {
                    self.kept.prepare(PreparedBase {
                        ticket: self.clock,
                        next_layer: i,
                        pixels: target.px.data,
                        _reservation: reservation,
                    });
                    return Some(FrameOutput::Owned(Vec::new()));
                }
            }
            opaque_above -= usize::from(opaque_drawn[i]);
            // Once past the highest opaque layer (including its own translucent outline pass),
            // nothing can read `target.occ` again; release it before later layers allocate.
            if i > top_opaque && !target.occ.is_empty() {
                target.occ = Default::default();
                target.cull = false;
            }
            if boundary_aa_before == Some(i)
                && !boundary_aa_done
                && let (Some(wp), Some(o)) = (draw_warp, &mut out)
            {
                if full.warped_pending {
                    wp.composite(&mut target, t, o);
                    full.warped_pending = false;
                }
                if !full.heatmaps.is_empty() {
                    render::heatmap::reapply(o, &full.heatmaps);
                }
                wp.apply_boundary_aa(o);
                boundary_aa_done = true;
            }
            draw_fog(i, &mut target, &mut out, &mut full);
            if let Some(base) = &mut pan
                && i == base.stop
                && base.pixels.is_empty()
            {
                base.pixels.clone_from(&target.px.data);
            }
            // Preserve layer order, including any overlays above symbols.
            // A later opaque pass would require restoring the depth buffer too.
            if layer.layer_type() == &LayerType::Symbol
                && let Some(slot) = save.take()
                && i > top_opaque
            {
                *slot = Some(frame_cache::FadeBackground {
                    stop: i,
                    pixels: out.as_ref().unwrap_or(&target).px.data.clone(),
                    queries: full.index.as_deref_mut().map(FeatureIndex::snapshot_prefix).unwrap_or_default(),
                });
            }
            if !visible[i] {
                continue;
            }
            let direct = draw_warp.is_some() && self.draws_directly(layer);
            // A skipped raster must not split a pending Mercator picture or allocate a blend target.
            let raster = if layer.layer_type() == &LayerType::Raster {
                let Some((src, params)) = self.raster_input(layer, &ctx) else { continue };
                Some((src, params, self.layer_blend(layer)))
            } else {
                None
            };
            #[cfg(feature = "scene-capture")]
            if let (Some(scene), Some((src, ..))) = (full.scene.as_deref_mut(), &raster)
                && self.has_raster(src)
            {
                scene.require_raster(i);
            }
            let blended_raster = draw_warp.is_some()
                && raster.as_ref().is_some_and(|(_, _, blend)| *blend != render::raster::LayerBlend::Normal);
            if let (Some(wp), Some(o), true) = (draw_warp, &mut out, (direct || blended_raster) && full.warped_pending)
            {
                wp.composite(&mut target, t, o);
                full.warped_pending = false;
            }
            if let (Some(wp), Some(o), Some(raster)) = (draw_warp, &mut out, &raster)
                && self.draw_warped_raster_layer(
                    (&mut target, o),
                    wp,
                    &ctx,
                    i,
                    raster,
                    raster_animation.as_mut().map(|(rf, ms)| (&mut **rf, *ms)),
                )
            {
                continue;
            }
            let (main, lctx) = match &mut out {
                Some(o) if direct => (o, out_ctx),
                _ => (&mut target, &ctx),
            };
            let (lw, lh) = (main.w, main.h);
            main.layer = u8::MAX - opaque_above as u8;
            main.cull = i < top_opaque && !main.occ.is_empty();
            if !full.heatmaps.is_empty() {
                render::heatmap::reapply(main, &full.heatmaps);
                main.opaque = render::raster::BitSet::zeroed(lw * lh);
            }
            self.draw_layer(
                main,
                lctx,
                &mut frame,
                &placed,
                i,
                layer,
                raster_animation.as_mut().map(|(rf, ms)| (&mut **rf, *ms)),
                LayerPass::Full { draw: &mut full, raster: raster.as_ref() },
            );
        }
        target.occ = Default::default();
        target.cull = false;
        draw_fog(self.style.layers.len(), &mut target, &mut out, &mut full);
        self.finish_frame_surfaces(
            &mut target,
            &mut out,
            draw_warp,
            t,
            &full,
            boundary_aa_before.is_some() && !boundary_aa_done,
        );
        if interrupt.is_some_and(|stop| stop()) {
            return None;
        }
        let retain_after = full_target
            && RetainedFrame::fades_settled(animation.map(|(f, _)| &*f), raster_animation.map(|(rf, _)| &*rf));
        if let Some(idx) = &mut index {
            idx.finish();
        }
        let dems = if retain_after { ctx.take_dem_tiles() } else { Default::default() };
        let query_layers =
            retain_after.then(|| index.as_deref().map(|idx| idx.snapshot_layers(&self.style.layers))).flatten();
        let hit_inputs = index
            .as_deref_mut()
            .and_then(|idx| self.defer_hits(idx, (ctx.transform, (w, h), retain_after), frame, scrolling));
        let mut output = out.unwrap_or(target);
        let margin = view.margin;
        output.finish_clip(clear.is_some());
        let w = output.w;
        let rgba = if retain_after {
            debug_assert_eq!(margin, 0);
            let pixels = Rc::new(output.px.data);
            self.kept.settle(RetainedFrame::settled(
                Rc::clone(&pixels),
                (w, h),
                placed,
                query_layers,
                layer_max_pad,
                dems,
            ));
            FrameOutput::Retained(pixels, None)
        } else {
            FrameOutput::Owned(crop(output.px.data.into_flattened(), w, margin))
        };
        self.keep_hit_inputs(hit_inputs);
        self.kept.save_backgrounds(pan, fade_background);
        self.output_space.record_depth(used_depth);
        self.output_space.handed_over = match &rgba {
            FrameOutput::Owned(bytes) => bytes.len() / 4,
            FrameOutput::Retained(..) => 0,
        };
        self.store_feature_index(index);
        #[cfg(feature = "scene-capture")]
        {
            self.captured_scene = scene;
        }
        Some(rgba)
    }

    pub(crate) fn store_feature_index(&mut self, index: Option<Box<FeatureIndex>>) {
        self.camera_moved = false;
        let Some(mut idx) = index else {
            self.feature_index = None;
            return;
        };
        let empty_warp = self.active_warp().is_some_and(|w| w.is_empty());
        let mut snapshots = HashMap::default();
        for (id, src) in &self.sources {
            if !matches!(src.kind, SourceKind::Vector | SourceKind::GeoJson) {
                continue;
            }
            let promote_id = self.style.promote_ids.get(id).cloned();
            let mut seen = hash::HashSet::default();
            let mut tiles = Vec::new();
            let mut cluster = None;
            match &src.data {
                Data::GeoJson { index: g, .. } => {
                    cluster = g.cluster();
                    if !empty_warp {
                        for (rt, _) in self.resolve(src).0 {
                            if !seen.insert(rt.canonical) {
                                continue;
                            }
                            if let VectorLayers::Ready(layers) = src.cached_geojson_layers(g, rt.canonical) {
                                tiles.push((rt.canonical, rt.overscaled_z, layers));
                            }
                        }
                    }
                }
                Data::Tiled(_) if src.kind == SourceKind::Vector => {
                    if !empty_warp && let Some(src_tiles) = src.tiles().filter(|t| !t.is_empty()) {
                        for (rt, data_id) in self.resolve(src).0 {
                            if !seen.insert(data_id) {
                                continue;
                            }
                            if let Some(Some(TileData::Vector(layers))) = src_tiles.get(&data_id) {
                                tiles.push((data_id, rt.overscaled_z, Arc::clone(layers)));
                            }
                        }
                    }
                }
                _ => continue,
            }
            snapshots.insert(id.clone(), query::SourceSnapshot { kind: src.kind, promote_id, tiles, cluster });
        }
        idx.attach_sources(snapshots);
        self.feature_index = Some(idx);
    }
}

/// `rgba` (`w` pixels wide) without `margin` pixels on each side.
fn crop(mut rgba: Vec<u8>, w: usize, margin: usize) -> Vec<u8> {
    if margin == 0 {
        return rgba;
    }
    let (width, height) = (w - 2 * margin, rgba.len() / 4 / w - 2 * margin);
    for (row, y) in (margin..margin + height).enumerate() {
        let start = (y * w + margin) * 4;
        rgba.copy_within(start..start + width * 4, row * width * 4);
    }
    rgba.truncate(width * height * 4);
    rgba
}

#[cfg(test)]
mod sort_tests {
    use super::sort_cold_by;

    #[test]
    fn sort_cold_by_matches_stable_slice_sort() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for n in [0, 1, 2, 3, 5, 16, 31, 32, 33, 48, 80] {
            let input: Vec<(u32, usize)> = (0..n).map(|i| ((next() % 7) as u32, i)).collect();
            let mut actual = input.clone();
            let mut expected = input;
            sort_cold_by(&mut actual, |a, b| a.0.cmp(&b.0));
            expected.sort_by_key(|a| a.0);
            assert_eq!(actual, expected, "mismatch at len={n}");
        }
    }
}
