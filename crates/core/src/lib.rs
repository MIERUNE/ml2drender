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
pub use compiled_style::CompiledStyle;
mod delivery;
#[cfg(test)]
use delivery::is_simple_lossless_webp;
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
use layer_draw::LayerPass;
pub(crate) mod geojson;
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
mod transition;
#[cfg(test)]
mod vector_tests;
mod view;
pub use projection::Projection;
pub use query::FeatureIndex;
pub use render::TextQuality;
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
#[cfg(test)]
use source::{MAX_CACHED_TILES, geojson_index};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;
use tile::{RenderTile, TileId, Transform};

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

/// The finest zoom of the tiles behind a projected view that shows nothing but a polar cap.
const POLAR_CAP_ZOOM: i32 = 4;
const ZOOM_LEVELS_TO_OVERSCALE: u8 = 4;

/// Lossless PNG of row-major RGBA8 pixels, e.g. the output of [`Renderer::render`].
pub fn encode_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    let mut encode = || -> Result<(), png::EncodingError> {
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        // Encoding is on the request's CPU budget; favor speed over minimum file size. `Fastest` is
        // `Fast`'s deflate with the Up filter instead of trying all five per row: about 3 times faster
        // in WASM, with files within ±10% (smaller for map tiles).
        encoder.set_compression(png::Compression::Fastest);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(rgba)?;
        writer.finish()
    };
    encode().map_err(|e| Error::ImageEncoding(e.to_string()))?;
    Ok(bytes)
}

/// Lossless WebP of row-major RGBA8 pixels, e.g. the output of [`Renderer::render`].
pub fn encode_webp(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, Error> {
    // The encoder panics (a WASM trap) on a size mismatch instead of returning an error.
    if rgba.len() as u64 != width as u64 * height as u64 * 4 {
        return Err(Error::ImageEncoding(format!("{} bytes is not {width}x{height} RGBA", rgba.len())));
    }
    let mut bytes = Vec::new();
    let mut encoder = image_webp::WebPEncoder::new(&mut bytes);
    // Without the predictor transform, vector map renders come out 10–30% smaller and encoding is
    // about 10% faster; hillshade and raster imagery grow by 10–30%, but the total over the render
    // tests' real-world maps plus raster, pattern and terrain shading is still 6% smaller.
    let mut params = image_webp::EncoderParams::default();
    params.use_predictor_transform = false;
    encoder.set_params(params);
    encoder
        .encode(rgba, width, height, image_webp::ColorType::Rgba8)
        .map_err(|e| Error::ImageEncoding(e.to_string()))?;
    Ok(bytes)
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
    ) -> Option<(reproject::ProjectedView, Rc<reproject::Warp>, View)> {
        let views = self.suspended.as_mut()?;
        let index = views.iter().position(|(v, _, _)| v == view)?;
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

    fn reserve(&self, len: usize) {
        const MAX_BYTES: usize = 16 * 1024 * 1024; // At most 16 MiB while waiting for resources.
        let Some(space) = &self.space else { return };
        space.get_or_init(|| {
            let mut buffers = FrameSpace::default();
            // Allocate largest first. A smaller depth allocation can split
            // the one free block large enough for the color buffer.
            let Some(reservation) = OutputReservation::acquire() else { return buffers };
            if len == 0 || len > MAX_BYTES / 4 || buffers.pixels.try_reserve_exact(len).is_err() {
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

pub struct Renderer {
    queries_enabled: bool,
    feature_index: Option<Box<FeatureIndex>>,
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
    style: Rc<style::Style>,
    transform: Transform,
    sources: HashMap<String, Source>,
    sprites: sprite::Sprites,
    image_revision: u32,

    glyphs: delivery::GlyphDelivery,
    /// Resources arriving through `provide_part`.
    parts: HashMap<String, Partial>,
    failures: failures::Failures,
    /// `render::bucket_inputs` of the style.
    bucket_inputs: HashMap<usize, render::BucketInputs>,
    /// The collision grid of the last placement, cleared and reused by the next.
    collision: std::cell::RefCell<Option<symbol::placement::CollisionIndex>>,
    /// Tile URLs returned by `needs()` and not yet provided, with their source, tile and density.
    /// `provide` matches against these, so a view change in between does not lose them.
    requested: std::cell::RefCell<HashMap<String, Vec<(String, TileId, bool)>>>,
    /// Advances with every view change, or set by `set_ticket`; orders tiles for eviction.
    clock: u64,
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

type TileLayers = (RenderTile, Option<VectorLayers>, Rc<render::TileBuckets>);

#[derive(Clone)]
pub(crate) enum VectorLayers {
    Ready(Arc<Vec<mvt::Layer>>),
    Overzoom(Rc<Overzoom>),
}

// Keep the parent's order, including duplicate names. Only slice a layer after
// the caller has applied its tile mask. Export iterates every retained layer.
pub(crate) struct Overzoom {
    parent: Arc<Vec<mvt::Layer>>,
    data: TileId,
    tile: TileId,
    points: bool,
    layers: Vec<(usize, std::cell::OnceCell<mvt::Layer>)>,
}

impl Overzoom {
    fn layer<'a>(&self, (index, cell): &'a (usize, std::cell::OnceCell<mvt::Layer>)) -> &'a mvt::Layer {
        cell.get_or_init(|| mvt::slice_layer(&self.parent[*index], self.data, self.tile, self.points))
    }
}

impl VectorLayers {
    fn named(&self, name: &str) -> Option<&mvt::Layer> {
        match self {
            Self::Ready(ls) => ls.iter().find(|l| l.name == name),
            Self::Overzoom(s) => s.layers.iter().find(|(i, _)| s.parent[*i].name == name).map(|entry| s.layer(entry)),
        }
    }

    fn iter(&self) -> impl Iterator<Item = &mvt::Layer> {
        let mut i = 0;
        std::iter::from_fn(move || {
            let layer = match self {
                Self::Ready(ls) => ls.get(i)?,
                Self::Overzoom(s) => s.layer(s.layers.get(i)?),
            };
            i += 1;
            Some(layer)
        })
    }
}

#[cfg(test)]
impl VectorLayers {
    fn shares_storage(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Ready(a), Self::Ready(b)) => Arc::ptr_eq(a, b),
            (Self::Overzoom(a), Self::Overzoom(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

// Source coverage and fallback parents stay fixed during one render or glyph query.
// Keep the bucket handles shared so layers still see insertions and evictions in draw order.
#[derive(Default)]
struct FrameTiles<'a>(HashMap<&'a str, ResolvedTiles>, #[cfg(test)] Option<ResolvedTiles>);

struct ResolvedTiles {
    layers: Vec<TileLayers>,
    tiles: Vec<RenderTile>,
}

impl<'a> FrameTiles<'a> {
    fn get(&mut self, renderer: &Renderer, name: &'a str, src: &Source) -> &ResolvedTiles {
        let resolve = || {
            let layers = renderer.tile_layers(src);
            let tiles = layers.iter().map(|r| r.0).collect();
            ResolvedTiles { layers, tiles }
        };
        #[cfg(test)]
        {
            if renderer.probe.count {
                renderer.probe.request(self.0.contains_key(name));
            }
            if renderer.probe.uncached {
                return self.1.insert(resolve());
            }
        }
        self.0.entry(name).or_insert_with(resolve)
    }
}

impl Renderer {
    /// The style's own `center`/`zoom`/`bearing` are ignored; `view` decides the camera.
    pub fn new(style_json: &str, view: View) -> Result<Self, Error> {
        let compiled = CompiledStyle::compile(style_json)?;
        Ok(Self::build(compiled.style, compiled.sources, view))
    }

    /// Validate and initialize a session base style from one JSON parse.
    /// Ordinary rendering via [`Renderer::new`] remains lenient.
    pub fn new_checked(style_json: &str, view: View) -> Result<Self, Error> {
        let compiled = CompiledStyle::compile_using(style_json, true, style::Style::parse_with_filters)?;
        Ok(Self::build(compiled.style, compiled.sources, view))
    }

    /// Start a fresh renderer from a compiled style. The renderer can outlive the style handle.
    pub fn from_style(compiled: &CompiledStyle, view: View) -> Self {
        Self::build(compiled.style.clone(), compiled.sources.clone(), view)
    }

    fn build(style: Rc<style::Style>, definitions: HashMap<String, CompiledSource>, view: View) -> Self {
        let sprites = sprite::Sprites::new(&style.sprites, view.pixel_ratio);
        let glyphs = delivery::GlyphDelivery::from_style(&style);
        let sources = definitions.into_iter().map(|(id, def)| (id, Source::from_compiled(def))).collect();
        let bucket_inputs = render::bucket_inputs(&style.layers);
        let mut r = Self {
            style,
            transform: Transform::new([0.0; 2], 0.0, 0.0, 1.0, 1.0, 1.0),
            sources,
            sprites,
            image_revision: 1,
            glyphs,
            parts: Default::default(),
            failures: Default::default(),
            bucket_inputs,
            queries_enabled: false,
            feature_index: None,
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
            #[cfg(test)]
            probe: Default::default(),
            requested: Default::default(),
            clock: 0,
            kept: KeptPixels::default(),
            retained_policy: frame_cache::RetainedPolicy::default(),
            pixel_pan: None,
            view,
            max_zoom: 22.0,
            cross_source_collisions: true,
            collision_debug: false,
            text_quality: render::TextQuality::GlJs,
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
        self.style = compiled.style.clone();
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
        if transition.touched_projection {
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

    fn apply_style_projection(&mut self, view: View) {
        let zoom = view.zoom.clamp(tile::MIN_ZOOM, self.max_zoom);
        let globeness = self.style.globeness_with_state(zoom, self.global_state.as_ref());
        if globeness > 0.0 && view.width > 0 && view.height > 0 {
            let clamped = View { zoom, ..view };
            let (warp, mercator) = reproject::Warp::new_globe(&clamped, globeness);
            self.view = mercator.unwrap_or(clamped);
            self.replace_projection(Some(ActiveProjection::Globe { view, warp: Rc::new(warp) }));
        } else {
            self.view = view;
            self.replace_projection(None);
        }
    }

    fn rebuild_transform(&mut self) {
        self.retained_policy.on_camera_rebuild();
        self.invalidate_frame();
        self.glyphs.invalidate_plan();
        let v = self.view;
        let zoom = v.zoom.clamp(tile::MIN_ZOOM, self.max_zoom);
        let (w, h) = (v.width as f64, v.height as f64);
        self.transform = match self.active_warp() {
            // The Mercator picture's resolution; vertices are drawn at the output's (`reprojected`).
            Some(warp) => Transform::unconstrained(v.center, zoom, v.bearing, w, h, warp.picture_ratio),
            None if self.style.is_identity_with_state(zoom, self.global_state.as_ref()) => {
                Transform::new_identity(v.center, zoom, v.bearing, w, h, v.pixel_ratio)
            }
            None => {
                let mut t = Transform::new(v.center, zoom, v.bearing, w, h, v.pixel_ratio);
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
        if let Some(pan) = pan {
            self.restore_pan(pan, view);
        }
    }

    fn sync_pixel_ratio(&mut self, pixel_ratio: f64) {
        if (pixel_ratio > 1.0) != (self.view.pixel_ratio > 1.0) {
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
        let changed: Vec<&str> =
            expression::GlobalState::changed_keys(self.global_state.as_ref(), state.as_ref()).collect();
        if changed.is_empty() {
            return;
        }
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
                && layer.paint_properties().is_set(crate::expression::style::Paint::FillRoundedCornerDistance)
                && intersects(
                    &layer.paint(crate::expression::style::Paint::FillRoundedCornerDistance).global_state_keys(),
                )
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
        self.global_state = state;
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
    /// A one-shot render also bypasses the compiled sky's ray cache. It does not
    /// evict cached rays belonging to other renderers that share the style.
    pub fn set_keep_buckets(&mut self, keep: bool) {
        self.invalidate_frame();
        self.keep_buckets = keep;
        if keep {
            self.output_space.disarm();
        } else if self.view.tiled && !self.projection.is_active() {
            self.output_space.arm();
        }
    }

    pub fn set_ticket(&mut self, ticket: u64) {
        self.clock = ticket;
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
        if matches!(self.projection.active(), Some(ActiveProjection::Projected(v, _)) if v == view) {
            return Ok(());
        }
        let tiled = self.tiled();
        let cached = self.projection.take_suspended(view);
        let (next, mercator) = if let Some((v, warp, camera)) = cached {
            (ActiveProjection::Projected(v, warp), Some(camera))
        } else {
            let previous = match self.projection.active() {
                Some(ActiveProjection::Projected(v, warp)) if v.projjson == view.projjson => Some(warp.as_ref()),
                _ => None,
            };
            let (warp, camera) = reproject::Warp::for_camera(view, previous)?;
            (ActiveProjection::Projected(view.clone(), Rc::new(warp)), camera)
        };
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
        self.raster_fades = None;
        self.requested.get_mut().clear();
        self.glyphs.clear_requests();
        self.sprites.trim();
        for src in self.sources.values_mut() {
            src.trim_for_memory(keep_parent, self.clock);
        }
    }

    /// Drops the least recently needed tiles of each source beyond `MAX_CACHED_TILES`, with
    /// everything built from them. Tiles needed by ticket `oldest` or later stay; 0 (no tickets)
    /// keeps only those of the current view.
    fn evict(&mut self, oldest: u64) {
        let keep_since = if oldest == 0 { self.clock } else { oldest.min(self.clock) };
        for src in self.sources.values_mut() {
            src.evict(keep_since);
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
            if matches!(
                layer.layer_type(),
                LayerType::Background | LayerType::FillExtrusion | LayerType::Unsupported(_)
            ) || seen.contains(id)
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

    /// Sources referenced by layers visible at the current zoom.
    fn used_sources(&self) -> BTreeSet<&str> {
        if let Some(id) = &self.export {
            return BTreeSet::from([id.as_str()]);
        }
        let eval_ctx = self.eval_context(self.transform.zoom);
        self.style.layers.iter().filter(|l| !l.is_hidden(&eval_ctx)).filter_map(|l| l.source()).collect()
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

    fn viewport_box(t: &Transform, z: i32) -> [f64; 4] {
        // The view of one tile is computed from the longitude and latitude of its center, and its
        // rounded edges often lie just inside a neighbor. Leave out what a millionth of a tile
        // (under 1/1000 pixel) reaches: it shows nothing, but costs a tile to load and lay out.
        let e = 1e-6 * t.world_size / (1u64 << z) as f64 * t.pixel_ratio;
        let (w, h) = (t.width * t.pixel_ratio, t.height * t.pixel_ratio);
        [e, e, w - e, h - e]
    }

    /// Ideal tiles of a tiled source for the current view (MapLibre `coveringTiles`).
    fn covering(&self, src: &Source) -> Vec<RenderTile> {
        #[cfg(feature = "render-tests")]
        if let Some(tiles) = &src.paused_cover {
            return tiles.clone();
        }
        let (tile_size, minzoom, maxzoom, bounds) = match &src.data {
            Data::Tiled(tj) => (tj.tile_size, tj.minzoom, tj.maxzoom, tj.bounds),
            Data::GeoJson { index: g, .. } => (512.0, 0, g.maxzoom(), None),
            _ => return vec![],
        };
        let raster = src.kind.is_raster();
        // Rasters and DEMs at the resolution of a projected view's Mercator picture, which may be
        // coarser than the output (`Warp::picture_ratio`).
        let tile_size = match self.active_warp() {
            Some(w) if raster && w.picture_ratio != w.pixel_ratio => tile_size * w.pixel_ratio / w.picture_ratio,
            _ => tile_size,
        };
        let z = self.transform.covering_zoom(tile_size, raster);
        if z < minzoom as i32 {
            return vec![];
        }
        // A view wholly within a polar cap touches every tile along Mercator's edge. They only tell
        // which fills reach the pole: read them from a coarse zoom, not 2^z tiles.
        let cover_z = match self.active_warp() {
            Some(w) if w.within_polar_cap() => z.min((minzoom as i32).max(POLAR_CAP_ZOOM)),
            _ => z,
        };
        // MapLibre's default `zoomLevelsToOverscale` (4) below the map maxZoom (22): vector
        // tiles up to that zoom are sliced out of the source's maxzoom tile.
        let maxzoom = if src.kind == SourceKind::Vector {
            maxzoom
                .max((self.max_zoom as i32 - ZOOM_LEVELS_TO_OVERSCALE as i32).clamp(0, tile::MAX_TILE_ZOOM as i32) as u8)
        } else {
            maxzoom
        };
        // A raster tile is drawn with its own texture (clamped at its edges) on the pixels whose center
        // its quad covers, moved by the rasters' pixel alignment (`aligned_offset`). The margin is
        // cropped, so a raster needs only the tiles under the centers of the pixels inside it. Not
        // DEMs: they read their neighbors' edges.
        let t = &self.transform;
        let margin = (self.view.margin as f64 * t.pixel_ratio).round();
        let mut tiles = if src.kind == SourceKind::Raster && !self.projection.is_active() && margin > 0.0 {
            // Within a millionth of a pixel of the centers, in case one is on a tile's edge.
            let e = margin + 0.5 - 1e-6;
            // The target's size (`render`), whole pixels.
            let [w, h] = t.pixel_size().map(|n| n as f64);
            let off = t.aligned_offset();
            t.covering_tiles_of(cover_z, [e, e, w - e, h - e], [-off[0], -off[1]])
        } else if src.kind == SourceKind::RasterDem {
            t.covering_tiles(cover_z)
        } else {
            t.covering_tiles_of(cover_z, Self::viewport_box(t, cover_z), [0.0; 2])
        };
        // A projected view's rasters are drawn in the Mercator picture, and `composite` reads it within
        // a pixel (bilinearly) of the Mercator position of each output pixel: the tiles there, for the
        // pixels inside the margin. The pad (CSS pixels) has room for the picture's turn by a bearing.
        if let Some(warp) = self.active_warp().filter(|w| src.kind == SourceKind::Raster && w.margin > 0) {
            let inner = warp.inner_world_box();
            let (ws, off, pad) = (t.world_size, t.aligned_offset(), 2.0 / t.pixel_ratio);
            let s = ws / (1u64 << cover_z) as f64;
            tiles.retain(|&(x, y, wrap)| {
                let (x0, y0) =
                    ((wrap as f64 * (1u64 << cover_z) as f64 + x as f64) * s + off[0], y as f64 * s + off[1]);
                inner.is_some_and(|b| {
                    x0 <= b[2] * ws + pad
                        && x0 + s >= b[0] * ws - pad
                        && y0 <= b[3] * ws + pad
                        && y0 + s >= b[1] * ws - pad
                })
            });
        }
        let mut out = BTreeSet::new();
        for (x, y, wrap) in tiles {
            let id = TileId { z: cover_z as u8, x: x as u32, y: y as u32 };
            let canonical = if cover_z > maxzoom as i32 { id.parent_at(maxzoom) } else { id };
            if let Some(b) = bounds {
                let n = (1u64 << canonical.z) as f64;
                let (x0, x1) = (canonical.x as f64 / n, (canonical.x + 1) as f64 / n);
                let (y0, y1) = (canonical.y as f64 / n, (canonical.y + 1) as f64 / n);
                let (bx0, bx1, by0, by1) = if self.transform.identity {
                    (tile::identity_x(b[0]), tile::identity_x(b[2]), tile::identity_y(b[3]), tile::identity_y(b[1]))
                } else {
                    (
                        tile::mercator_x(b[0]),
                        tile::mercator_x(b[2]),
                        tile::mercator_y(b[3].min(tile::MAX_LAT)),
                        tile::mercator_y(b[1].max(-tile::MAX_LAT)),
                    )
                };
                if x1 <= bx0 || x0 >= bx1 || y1 <= by0 || y0 >= by1 {
                    continue;
                }
            }
            let tile = RenderTile { overscaled_z: z as u8, wrap, canonical };
            // In a projected view, also the world copies that land on the map across the
            // projection's antimeridian (drawn geometry is unwrapped around its central meridian).
            // Not for rasters and DEMs, drawn in the Mercator picture.
            if let Some(warp) = self.active_warp().filter(|_| !raster) {
                let n = (1u64 << canonical.z) as f64;
                let x0 = (wrap as f64 * n + canonical.x as f64) / n;
                for k in warp.branch_shifts(x0, x0 + 1.0 / n) {
                    out.insert(RenderTile { wrap: wrap + k, ..tile });
                }
            }
            out.insert(tile);
        }
        out.into_iter().collect()
    }

    /// The tile actually fetched for `id`: its ancestor at the source maxzoom when sliced.
    fn data_tile(tj: &TileJson, id: TileId) -> TileId {
        if id.z > tj.maxzoom { id.parent_at(tj.maxzoom) } else { id }
    }

    /// Reuse resident data without requesting extra tiles. Children take
    /// precedence over a coarse ancestor. Slice vector parents to cover just
    /// the missing area: symbols and circles are not clipped by the tile mask.
    fn preview_tiles(&self, src: &Source, t: RenderTile, min_z: u8, draw: &mut BTreeSet<(RenderTile, TileId)>) {
        let Some(tiles) = src.tiles() else { return };
        let id = t.canonical;
        let cached = |id: &TileId| tiles.get(id).is_some_and(Option::is_some);
        let parent = (min_z..id.z).rev().map(|z| id.parent_at(z)).find(cached);
        let mut add = |tile: RenderTile, data| {
            if tile.canonical != data {
                src.stamp_slice_used(data, tile.canonical, self.clock);
            }
            draw.insert((tile, data));
        };
        // A fast zoom out can outrun multiple requests. With no parent to
        // fill gaps, use GL JS TileManager's best resident generation (up
        // to three levels). Never draw nested copies of unclipped features.
        if parent.is_none() && src.kind == SourceKind::Vector {
            let mut generations = [Vec::new(), Vec::new(), Vec::new()];
            for (&child, data) in tiles {
                let depth = child.z.saturating_sub(id.z);
                if (1..=3).contains(&depth) && data.is_some() && child.parent_at(id.z) == id {
                    generations[usize::from(depth - 1)].push(child);
                }
            }
            // Count coverage in units of 1/64 of the ideal tile. Prefer
            // the closest zoom on ties (max_by_key returns the last tie).
            let (_, best) = generations
                .into_iter()
                .zip([16, 4, 1])
                .rev()
                .map(|(tiles, weight)| (tiles.len() * weight, tiles))
                .max_by_key(|(coverage, _)| *coverage)
                .unwrap();
            for child in best {
                add(RenderTile { canonical: child, overscaled_z: child.z, wrap: t.wrap }, child);
            }
            return;
        }
        let children = [0, 1, 2, 3].map(|i| TileId { z: id.z + 1, x: id.x * 2 + i % 2, y: id.y * 2 + i / 2 });
        if children.iter().any(cached) {
            for child in children {
                let tile = RenderTile { canonical: child, overscaled_z: child.z, wrap: t.wrap };
                if cached(&child) {
                    add(tile, child);
                } else if let Some(p) = parent {
                    if src.kind == SourceKind::Vector {
                        add(tile, p);
                    } else {
                        add(RenderTile { canonical: p, overscaled_z: p.z, wrap: t.wrap }, p);
                    }
                }
            }
        } else if let Some(p) = parent {
            if src.kind == SourceKind::Vector {
                add(t, p);
            } else {
                add(RenderTile { canonical: p, overscaled_z: p.z, wrap: t.wrap }, p);
            }
        }
    }

    /// Tiles to draw: each ideal tile, or for one that failed to load, its nearest loaded
    /// ancestor (MapLibre retains parents for missing tiles). Also returns tiles still to fetch.
    fn resolve(&self, src: &Source) -> (Vec<(RenderTile, TileId)>, BTreeSet<TileId>) {
        let mut draw = BTreeSet::new();
        let mut fetch = BTreeSet::new();
        let Data::Tiled(tj) = &src.data else {
            let covering = self.covering(src);
            if matches!(src.data, Data::GeoJson { .. })
                && let Some(last_used) = src.last_used()
            {
                let mut last_used = last_used.borrow_mut();
                for t in &covering {
                    stamp(&mut last_used, t.canonical, self.clock);
                }
            }
            return (covering.into_iter().map(|t| (t, t.canonical)).collect(), fetch);
        };
        let Some(tiled) = src.tiled() else {
            return (Vec::new(), fetch);
        };
        let mut last_used = tiled.last_used.borrow_mut();
        let sparse = src.kind == SourceKind::Vector && tj.sparse;
        for t in self.covering(src) {
            let requested = Self::data_tile(tj, t.canonical);
            // TileManager.maxUnderzooming. Sparse vectors search from the
            // actual request, rasters from the ideal display tile.
            let start_z = if sparse { requested.z } else { t.overscaled_z };
            let min_z = start_z.saturating_sub(10).max(tj.minzoom);
            let mut id = requested;
            loop {
                match tiled.tiles.get(&id) {
                    None => {
                        fetch.insert(id);
                        if self.preview {
                            self.preview_tiles(src, t, min_z, &mut draw);
                        }
                        break;
                    }
                    Some(Some(_)) => {
                        stamp(&mut last_used, id, self.clock);
                        // Slice sparse ancestors to the requested child. Drawing the
                        // entire parent would duplicate features in loaded siblings.
                        let canonical = if sparse || id == requested { t.canonical } else { id };
                        if canonical != id {
                            src.stamp_slice_used(id, canonical, self.clock);
                        }
                        let overscaled_z = if canonical == t.canonical { t.overscaled_z } else { canonical.z };
                        draw.insert((RenderTile { overscaled_z, wrap: t.wrap, canonical }, id));
                        break;
                    }
                    Some(None) => {
                        stamp(&mut last_used, id, self.clock);
                        if id.z <= min_z {
                            break;
                        }
                        id = id.parent_at(id.z - 1);
                    }
                }
            }
        }
        if self.preview {
            for &(_, id) in &draw {
                stamp(&mut last_used, id, self.clock);
            }
        }
        (draw.into_iter().collect(), fetch)
    }

    /// Take glyphs from `cache` instead of listing them in [`needs`](Self::needs), and add those
    /// provided. Set it before the first `needs`. Fonts declared by the style do not use it.
    fn eval_context(&self, zoom: f64) -> expression::EvalContext<'_> {
        let globals = expression::Globals::at_zoom(zoom).with_bearing(self.transform.bearing_deg);
        let mut ctx = expression::EvalContext::with_globals(globals).with_supported_script(self.style.script_check());
        if let Some(state) = &self.global_state {
            ctx = ctx.with_global_state(state.clone());
        }
        ctx
    }

    fn ctx(&self) -> render::Ctx<'_> {
        self.ctx_for(&self.transform)
    }

    fn ctx_for<'a>(&'a self, transform: &'a Transform) -> render::Ctx<'a> {
        let mut ctx = render::Ctx::new(transform, self.sprites.images());
        #[cfg(feature = "label-reports")]
        {
            ctx.keep_label_text = self.label_reports;
        }
        ctx.text_quality = self.text_quality;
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

    fn symbol_key(&self, layer: &style::Layer, tile: RenderTile) -> render::BucketKey {
        render::BucketKey::Symbol {
            layout: layer.bucket_id,
            #[cfg(feature = "scene-capture")]
            cells: self.active_cells().is_some(),
            wrap: tile.wrap,
            // Symbols use the output DPR even when the intermediate Mercator
            // picture is downscaled to bound raster memory.
            pixel_ratio: self.view.pixel_ratio.to_bits(),
            tiled: self.tiled(),
        }
    }

    /// Resolved tiles of a vector/GeoJSON source with their decoded layers (sliced when
    /// overzoomed).
    /// Each also gets its bucket cache.
    /// Calls `f` with the source's resolved tiles: their clip masks and `layer`'s features, for a
    /// `w` x `h` target that keeps the pixels `inside` (its `Target::clip`: all of them, or those
    /// inside a margin). Fill and line layers are clipped to each tile's mask (MapLibre's stencil),
    /// so they get no tile whose mask has no pixel inside (e.g. a tile read only for the labels of
    /// a margin), and build no bucket for it.
    fn with_tiles<R>(
        &self,
        resolved: &ResolvedTiles,
        ctx: &render::Ctx,
        src: &Source,
        layer: &style::Layer,
        (w, h, inside): (usize, usize, [usize; 4]),
        f: impl FnOnce(&[render::TileFeatures]) -> R,
    ) -> R {
        let empty = mvt::Layer { name: String::new(), extent: 4096, features: vec![] };
        let ResolvedTiles { layers: layers_by_tile, tiles: render_tiles } = resolved;
        let masks = ctx.masks(render_tiles, w, h);
        // A compact target still resolves tiles in the source margin.
        let has_margin = self.active_warp().map_or(self.view.margin != 0, |w| w.margin != 0);
        let skip_outside =
            matches!(layer.layer_type(), LayerType::Fill | LayerType::Line) && (inside != [0, 0, w, h] || has_margin);
        let tiles_inside = skip_outside.then(|| ctx.tiles_inside(render_tiles, w, h, inside));
        let tiles: Vec<render::TileFeatures> = layers_by_tile
            .iter()
            .zip(masks.iter())
            .enumerate()
            .filter(|(i, _)| tiles_inside.as_ref().is_none_or(|t| t[*i]))
            .map(|(_, ((rt, tl, buckets), mask))| render::TileFeatures {
                tile: *rt,
                mask,
                layer: self.source_layer(src, layer, tl.as_ref()).unwrap_or(&empty),
                buckets: Some(buckets),
            })
            .collect();
        f(&tiles)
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

    fn tile_layers(&self, src: &Source) -> Vec<TileLayers> {
        // A tile view slices overzoomed tiles with a whole tile of buffer for points.
        let points = self.tiled();
        self.resolve(src)
            .0
            .into_iter()
            .map(|(rt, data_id)| {
                let layers = match &src.data {
                    Data::GeoJson { index: g, .. } => Some(src.cached_geojson_layers(g, rt.canonical)),
                    Data::Tiled(tj) => match src.tile(&data_id).cloned().flatten() {
                        Some(TileData::Vector(ls)) if data_id == rt.canonical => Some(VectorLayers::Ready(ls)),
                        Some(TileData::Vector(ls)) => {
                            let slice = || {
                                // Later views reuse this slice. Its canonical zoom is
                                // a lower bound on covering zoom, even when overscaling is clamped.
                                let offset = (512.0 / tj.tile_size).log2();
                                let all_layers = src.all_layers();
                                let requirements = src.requirements();
                                let keep = |l: &&mvt::Layer| {
                                    all_layers
                                        || !requirements
                                            .and_then(|req| req.get(&l.name))
                                            .is_some_and(|req| req.max_zoom + offset < f64::from(rt.canonical.z))
                                };
                                let layers = ls
                                    .iter()
                                    .enumerate()
                                    .filter(|(_, l)| keep(l))
                                    .map(|(i, _)| (i, Default::default()))
                                    .collect();
                                VectorLayers::Overzoom(Rc::new(Overzoom {
                                    parent: ls,
                                    data: data_id,
                                    tile: rt.canonical,
                                    points,
                                    layers,
                                }))
                            };
                            let key = (data_id, rt.canonical, points);
                            src.vector_layers().map(|vl| vl.borrow_mut().entry(key).or_insert_with(slice).clone())
                        }
                        _ => None,
                    },
                    _ => None,
                };
                let buckets = match src.buckets() {
                    Some(buckets) => {
                        Rc::clone(buckets.borrow_mut().entry((data_id, rt.canonical, rt.overscaled_z)).or_default())
                    }
                    None => Default::default(),
                };
                // Reuse finished buckets, but don't cache layouts built with
                // incomplete glyph ranges, sprites or fallback geometries.
                let buckets = if self.preview && !self.glyph_preview {
                    Rc::new(std::cell::RefCell::new(buckets.borrow().clone()))
                } else {
                    buckets
                };
                (rt, layers, buckets)
            })
            .collect()
    }

    /// The style layer's source layer within a tile.
    fn source_layer<'a>(
        &self,
        src: &Source,
        layer: &style::Layer,
        layers: Option<&'a VectorLayers>,
    ) -> Option<&'a mvt::Layer> {
        let ls = layers?;
        match &src.data {
            Data::GeoJson { .. } => ls.iter().next(),
            _ => ls.named(layer.source_layer()?),
        }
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
        let mut layers = self.style.layers.iter().filter(|l| !l.is_hidden(&eval));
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
                        render::draw_fill(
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
                        let maxzoom = match &src.data {
                            Data::Tiled(tj) => tj.maxzoom,
                            Data::GeoJson { index, .. } => index.maxzoom(),
                            _ => return Err(Error::Unsupported("overdraw line source".into())),
                        };
                        render::draw_line(
                            &mut target,
                            layer,
                            &ctx,
                            tiles,
                            maxzoom,
                            self.max_zoom,
                            false,
                            false,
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
        Ok(target.px.into_flattened())
    }

    /// `render`, keeping the cached tiles needed by tickets `oldest` and later (see `set_ticket`);
    /// 0 is `render`.
    pub fn render_retaining(&mut self, oldest: u64) -> Result<Vec<u8>, Error> {
        self.render_output(oldest).map(FrameOutput::into_bytes)
    }

    /// Like [Self::render_retaining], with shareable output for bindings.
    #[doc(hidden)]
    pub fn render_output(&mut self, oldest: u64) -> Result<FrameOutput, Error> {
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
        if self.tiled() {
            return self.render_output(oldest).map(|rgba| Some((rgba, false)));
        }
        if interrupt.is_some_and(|stop| stop()) {
            return Ok(None);
        }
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
        let history = interrupt.map(|_| (self.fades.clone(), self.raster_fades.clone()));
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
            self.evict(oldest.min(self.clock));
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
        let mut index = self.queries_enabled.then(|| Box::new(FeatureIndex::new(self.screen_camera())));
        #[cfg(feature = "scene-capture")]
        let mut scene: Option<Scene> = None;
        if let Some(w) = self.active_warp().filter(|w| w.is_empty()) {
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
            return Some(FrameOutput::Owned(vec![0; len]));
        }
        if let Some(oldest) = evict_before {
            self.evict(oldest);
        }
        let visible_ctx = self.eval_context(self.transform.zoom);
        let mut visible: Vec<bool> = self.style.layers.iter().map(|l| !l.is_hidden(&visible_ctx)).collect();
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
            Start::Pan(_) => frame_bench::FramePath::Pan,
            Start::Fade(..) => frame_bench::FramePath::Fade,
        });
        let mut prepare = None;
        let mut prefix = None;
        let mut background = None;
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
            Start::Pan(mut base) => {
                debug_assert_eq!(base.pixels.len(), w * h);
                if let Some(scroll) = base.pending.take() {
                    let dirty = scroll.apply(&mut base.pixels, w, h);
                    let mut surface = render::raster::Target::from_pixels(w, h, std::mem::take(&mut base.pixels));
                    self.paint_regions(
                        &mut surface,
                        &ctx,
                        &mut frame,
                        &symbol::fade::Placed::default(),
                        &[],
                        &dirty,
                        &visible[..base.stop],
                        clear,
                        None,
                    );
                    base.pixels = surface.px;
                }
                // The overlap contains pixels, not hits. Index the whole viewport
                // in style order before the symbol pass appends its own records.
                if let Some(index) = index.as_deref_mut() {
                    for (layer, &show) in self.style.layers.iter().zip(&visible[..base.stop]) {
                        if show
                            && query::supports_layer(layer.layer_type())
                            && let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s))
                        {
                            self.index_vector_layer(index, layer, &ctx, src, frame.get(self, name, src), (w, h));
                        }
                    }
                }
                let stop = base.stop;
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
        let mut placed = if prepare.is_some() {
            symbol::fade::Placed::default()
        } else {
            animation.as_ref().and_then(|(f, _)| f.placed.clone()).unwrap_or_else(|| {
                let placement = view.placement.as_deref().map(|t| self.ctx_for(t));
                self.place_symbols(placement.as_ref().unwrap_or(out_ctx), &mut frame)
            })
        };
        if interrupt.is_some_and(|stop| stop()) {
            return None;
        }
        let mut fade_background = None;
        let mut save = None;
        if let Some((fades, time)) = &mut animation {
            // Keep the unfaded placement until a resource or the camera
            // changes. Fades::update still runs every frame.
            if (fades.stationary || (self.glyph_preview && fades.waiting_for_glyphs)) && fades.placed.is_none() {
                fades.placed = Some(placed.clone());
            }
            fades.update(*time, out_ctx.transform, &self.style, &mut placed, self.preview);
            if self.can_save_fade_pixels(
                fades,
                start,
                draw_warp.is_none_or(|w| w.is_globe() && !mercator_drawn),
                out.as_ref().unwrap_or(&target).px.len(),
            ) {
                save = Some(&mut fade_background);
            }
            for &(index, group) in &self.style.symbols {
                visible[index] |= placed.leaders[group].is_some();
            }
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
            last_bucket_use: self.last_bucket_use(&visible),
            index: index.as_deref_mut(),
            padding: &mut layer_max_pad,
            #[cfg(feature = "scene-capture")]
            scene: scene.as_mut(),
        };
        // Anti-alias non-globe projection domain boundaries once immediately after the last visible
        // surface layer (non-`Circle` / non-`Symbol`), so interleaved surface layers above earlier
        // markers are still covered while top markers/labels stay crisp and unclipped.
        let boundary_aa_before = draw_warp.filter(|w| !w.is_globe() && !w.all_valid && !w.is_empty()).and_then(|_| {
            self.style.layers.iter().enumerate().skip(start).rev().find_map(|(idx, l)| {
                (visible[idx] && !matches!(l.layer_type(), LayerType::Circle | LayerType::Symbol)).then_some(idx + 1)
            })
        });
        let mut boundary_aa_done = false;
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
                    && let Some(tiles) = layer.source().and_then(|name| frame.0.get(name))
                    && tiles.tiles.iter().all(|tile| ctx.known_empty(layer, *tile))
                {
                    continue;
                }
                if let Some((_, reservation)) = prepare {
                    self.kept.prepare(PreparedBase {
                        ticket: self.clock,
                        next_layer: i,
                        pixels: target.px,
                        _reservation: reservation,
                    });
                    return Some(FrameOutput::Owned(Vec::new()));
                }
            }
            opaque_above -= usize::from(opaque_drawn[i]);
            // Once past the highest opaque layer (including its own translucent outline pass),
            // nothing can read `target.occ` again; release it before later layers allocate.
            if i > top_opaque && !target.occ.is_empty() {
                target.occ = Vec::new();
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
            if let Some(base) = &mut pan
                && i == base.stop
                && base.pixels.is_empty()
            {
                base.pixels.clone_from(&target.px);
            }
            // Preserve layer order, including any overlays above symbols.
            // A later opaque pass would require restoring the depth buffer too.
            if layer.layer_type() == &LayerType::Symbol
                && let Some(slot) = save.take()
                && i > top_opaque
            {
                *slot = Some(frame_cache::FadeBackground {
                    stop: i,
                    pixels: out.as_ref().unwrap_or(&target).px.clone(),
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
            if let (Some(wp), Some(o), Some((src, params, blend))) = (draw_warp, &mut out, &raster) {
                let ra = raster_animation.as_mut().map(|(rf, ms)| (&mut **rf, *ms));
                if self.draw_projected_raster(o, wp, src, i, params, *blend, ra) {
                    continue;
                }
            }
            if let (Some(wp), Some(o), Some((src, params, blend))) = (draw_warp, &mut out, &raster)
                && blended_raster
            {
                // Draw alone into the Mercator picture, warp, then blend into the map.
                let ra = raster_animation.as_mut().map(|(rf, ms)| (&mut **rf, *ms));
                if self.draw_raster(&mut target, params, &ctx, src, i, ra) {
                    let mut off = o.offscreen();
                    wp.composite(&mut target, t, &mut off);
                    o.composite(&off, 1.0, *blend);
                }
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
        target.occ = Vec::new();
        target.cull = false;
        match (draw_warp, &mut out) {
            (Some(wp), Some(o)) => {
                if full.warped_pending {
                    wp.composite(&mut target, t, o);
                }
                render::heatmap::reapply(o, &full.heatmaps);
                if boundary_aa_before.is_some() && !boundary_aa_done {
                    wp.apply_boundary_aa(o);
                }
                self.draw_atmosphere(o, wp, t.zoom);
            }
            _ => render::heatmap::reapply(&mut target, &full.heatmaps),
        }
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
        let mut output = out.unwrap_or(target);
        let margin = view.margin;
        output.finish_clip(clear.is_some());
        let w = output.w;
        let rgba = if retain_after {
            debug_assert_eq!(margin, 0);
            let pixels = Rc::new(output.px);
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
            FrameOutput::Owned(crop(output.px.into_flattened(), w, margin))
        };
        self.kept.save_backgrounds(pan, fade_background);
        self.output_space.record_depth(used_depth);
        self.store_feature_index(index);
        #[cfg(feature = "scene-capture")]
        {
            self.captured_scene = scene;
        }
        Some(rgba)
    }

    pub(crate) fn store_feature_index(&mut self, index: Option<Box<FeatureIndex>>) {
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
