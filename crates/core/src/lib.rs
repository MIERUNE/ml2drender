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
mod draw_view;
mod edits;
mod failures;
pub use failures::ResourceFailure;
#[cfg(test)]
mod frame_bench;
mod frame_cache;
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
mod render;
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

use hash::HashMap;
use render::raster_layer::ParentFade;
use retained::{PanBackground, RetainedFrame, Scroll};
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

struct ActiveRasterFade {
    parent_id: TileId,
    parent_tex: Rc<image::Texture>,
    started_ms: f64,
    end_ms: f64,
}

struct DepartingRaster {
    tile: RenderTile,
    parent: TileId,
    started_ms: f64,
}

#[derive(Default)]
struct RasterHistory {
    /// Only the previous draw can supply outgoing tiles. A cached tile may
    /// belong to an unrelated view, or to a different copy of the world.
    visible: hash::HashSet<(TileId, i32)>,
    departing: Vec<DepartingRaster>,
    drawn: bool,
}

#[derive(Default)]
struct RasterFades {
    rendered: HashMap<usize, RasterHistory>,
    /// Active child-over-parent crossfades (`(layer_index, child_tile) -> fade`).
    active: HashMap<(usize, TileId), ActiveRasterFade>,
    /// Whether any raster tile drawn in the current frame is still fading (`t < 1.0`).
    pending: bool,
}

impl RasterFades {
    // Raster fades use draw indices to look up their source in prune().
    fn reorder(&mut self, destination: &[usize], len: usize) {
        self.rendered = std::mem::take(&mut self.rendered)
            .into_iter()
            .filter_map(|(layer, ids)| (destination[layer] < len).then_some((destination[layer], ids)))
            .collect();
        self.active = std::mem::take(&mut self.active)
            .into_iter()
            .filter_map(|((layer, tile), fade)| {
                (destination[layer] < len).then_some(((destination[layer], tile), fade))
            })
            .collect();
    }

    /// Follow layers kept by a replacement style. Drop history for tiles their sources no longer hold.
    fn remap(&mut self, layers: &HashMap<usize, usize>, style: &style::Style, sources: &HashMap<String, Source>) {
        let held = |layer: usize, id: &TileId| {
            let source = style.layers.get(layer).and_then(|l| sources.get(l.source()?));
            source.is_some_and(|s| matches!(s.tiles.get(id), Some(Some(TileData::Raster(_)))))
        };
        self.rendered = std::mem::take(&mut self.rendered)
            .into_iter()
            .filter_map(|(layer, mut history)| {
                let layer = *layers.get(&layer)?;
                history.visible.retain(|(id, _)| held(layer, id));
                history.departing.retain(|d| held(layer, &d.tile.canonical) && held(layer, &d.parent));
                Some((layer, history))
            })
            .collect();
        self.active = std::mem::take(&mut self.active)
            .into_iter()
            .filter_map(|((layer, id), fade)| {
                let layer = *layers.get(&layer)?;
                held(layer, &id).then_some(((layer, id), fade))
            })
            .collect();
    }

    fn resolve_fades(
        &mut self,
        layer: usize,
        resolved: &mut Vec<(RenderTile, TileId)>,
        src: &Source,
        duration_ms: f64,
        now_ms: f64,
        clock: u64,
    ) -> HashMap<TileId, ParentFade> {
        let min_z = match &src.data {
            Data::Tiled(tj) => tj.minzoom,
            _ => 0,
        };
        let duration_ok = duration_ms.is_finite() && duration_ms > 0.0;
        let mut out = HashMap::default();
        let history = self.rendered.entry(layer).or_default();
        history.drawn = true;
        let mut visible = hash::HashSet::default();
        visible.reserve(resolved.len());

        for &(tile, data_id) in resolved.iter() {
            if !matches!(src.tiles.get(&data_id), Some(Some(TileData::Raster(_)))) {
                continue;
            }
            visible.insert((data_id, tile.wrap));
            if out.contains_key(&data_id) {
                continue;
            }
            let key = (layer, data_id);
            if !duration_ok {
                self.active.remove(&key);
                continue;
            }
            if let Some(fade) = self.active.get_mut(&key) {
                let t = ((now_ms - fade.started_ms) / duration_ms).clamp(0.0, 1.0);
                if t < 1.0 {
                    fade.end_ms = fade.started_ms + duration_ms;
                    self.pending = true;
                    out.insert(
                        data_id,
                        ParentFade { parent_id: fade.parent_id, tex: Rc::clone(&fade.parent_tex), t: t as f32 },
                    );
                } else {
                    self.active.remove(&key);
                }
                continue;
            }
            if history.visible.contains(&(data_id, tile.wrap)) {
                continue;
            }
            if let Some((parent_id, parent_tex)) = (min_z..data_id.z).rev().find_map(|z| {
                let p = data_id.parent_at(z);
                if !history.visible.contains(&(p, tile.wrap)) {
                    return None;
                }
                match src.tiles.get(&p) {
                    Some(Some(TileData::Raster(tex))) => Some((p, Rc::clone(tex))),
                    _ => None,
                }
            }) {
                // A reversal starts at the current mixture, even if a child
                // comes back before it has finished fading out.
                let started_ms = history
                    .departing
                    .iter()
                    .find(|d| d.tile.canonical == data_id && d.tile.wrap == tile.wrap && d.parent == parent_id)
                    .map_or(now_ms, |d| reverse_fade(d.started_ms, now_ms, duration_ms));
                if now_ms >= started_ms + duration_ms {
                    continue;
                }
                self.active.insert(
                    key,
                    ActiveRasterFade {
                        parent_id,
                        parent_tex: Rc::clone(&parent_tex),
                        started_ms,
                        end_ms: started_ms + duration_ms,
                    },
                );
                self.pending = true;
                out.insert(
                    data_id,
                    ParentFade { parent_id, tex: parent_tex, t: ((now_ms - started_ms) / duration_ms) as f32 },
                );
            }
        }

        // Zooming out keeps the finer quad as the base of the blend. The
        // existing mixed-zoom masks let the parent fill uncovered regions.
        if duration_ok {
            for &(child, wrap) in history.visible.difference(&visible) {
                let parent = (child.z.saturating_sub(2)..child.z)
                    .rev()
                    .map(|z| child.parent_at(z))
                    .find(|&p| visible.contains(&(p, wrap)) && !out.contains_key(&p));
                let Some(parent) = parent else { continue };
                let started_ms = self
                    .active
                    .remove(&(layer, child))
                    .filter(|f| f.parent_id == parent)
                    .map_or(now_ms, |f| reverse_fade(f.started_ms, now_ms, duration_ms));
                let tile = RenderTile { canonical: child, overscaled_z: child.z, wrap };
                history.departing.push(DepartingRaster { tile, parent, started_ms });
            }
        }
        history.departing.retain(|d| {
            let child = d.tile.canonical;
            if !duration_ok
                || !visible.contains(&(d.parent, d.tile.wrap))
                || visible.contains(&(child, d.tile.wrap))
                || now_ms >= d.started_ms + duration_ms
                || !matches!(src.tiles.get(&child), Some(Some(TileData::Raster(_))))
            {
                return false;
            }
            let Some(Some(TileData::Raster(tex))) = src.tiles.get(&d.parent) else { return false };
            let weight = (1. - (now_ms - d.started_ms) / duration_ms).clamp(0., 1.);
            stamp(&mut src.last_used.borrow_mut(), child, clock);
            resolved.push((d.tile, child));
            out.insert(child, ParentFade { parent_id: d.parent, tex: Rc::clone(tex), t: weight as f32 });
            self.pending = true;
            true
        });
        history.visible = visible;
        out
    }

    fn prune(&mut self, now_ms: f64, style: &style::Style, sources: &HashMap<String, Source>) {
        self.active.retain(|&(layer, id), fade| {
            now_ms < fade.end_ms
                && self.rendered.get(&layer).is_some_and(|history| history.drawn)
                && style
                    .layers
                    .get(layer)
                    .and_then(|l| l.source())
                    .and_then(|s| sources.get(s))
                    .is_some_and(|src| src.tiles.contains_key(&id))
        });
        self.rendered.retain(|&layer, history| {
            let Some(src) = style.layers.get(layer).and_then(|l| l.source()).and_then(|s| sources.get(s)) else {
                return false;
            };
            history.visible.retain(|(id, _)| src.tiles.contains_key(id));
            std::mem::take(&mut history.drawn) && !history.visible.is_empty()
        });
    }
}

fn reverse_fade(started_ms: f64, now_ms: f64, duration_ms: f64) -> f64 {
    now_ms - (duration_ms - (now_ms - started_ms)).clamp(0., duration_ms)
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

    glyphs: symbol::glyphs::Glyphs,
    /// Glyph range URLs returned by `needs()`, with the code points to keep from each, so
    /// `provide()` need not re-evaluate text.
    glyph_urls: std::cell::RefCell<HashMap<String, symbol::glyphs::RangeNeed>>,
    /// Resources arriving through `provide_part`.
    parts: HashMap<String, Partial>,
    failures: failures::Failures,
    /// `render::bucket_inputs` of the style.
    bucket_inputs: HashMap<usize, render::BucketInputs>,
    /// Prepared labels and code points by font stack. They depend on source data and camera, not
    /// on downloaded glyphs.
    glyph_plan: std::cell::RefCell<Option<symbol::layout::GlyphPlan>>,
    /// The collision grid of the last placement, cleared and reused by the next.
    collision: std::cell::RefCell<Option<symbol::placement::CollisionIndex>>,
    /// Tile URLs returned by `needs()` and not yet provided, with their source, tile and density.
    /// `provide` matches against these, so a view change in between does not lose them.
    requested: std::cell::RefCell<HashMap<String, Vec<(String, TileId, bool)>>>,
    /// Advances with every view change, or set by `set_ticket`; orders tiles for eviction.
    clock: u64,
    prepared_base: Option<Box<PreparedBase>>,
    seen_interactive_edit: bool,
    // A small pan or a filter state change opts in only until the camera is rebuilt.
    retain_for_view: bool,
    /// The running transitions repaint too much of the frame to retain it between their steps.
    redraw_transitions: bool,
    retained_frame: Option<Box<RetainedFrame>>,
    pan_background: Option<Box<PanBackground>>,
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
    /// Set by `set_projected_view` or by a style declaring `projection: { type: "globe" | ... }`:
    /// `view` is then the Mercator render of its rasters and DEMs, warped into it.
    projected: Option<ActiveProjection>,
    /// The PROJJSON CRSs drawn last, the newest at the end, and whether each was returned to after
    /// another. Only those and the current one keep their geometry on the tiles.
    recent_crs: Vec<(u64, bool)>,
    suspended: Option<Vec<(reproject::ProjectedView, Rc<reproject::Warp>, View)>>,
    /// Whether fill and line buckets are kept for later renders (see `set_keep_buckets`).
    keep_buckets: bool,
    // Armed by a low-memory trim or a move along a tile grid. Filled by
    // needs() and consumed by one draw.
    output_space: Option<std::cell::OnceCell<FrameSpace>>,
    #[cfg(any(target_arch = "wasm32", test))]
    _live: LiveRenderer,
    last_frame_used_depth: bool,
    /// Set by `set_export_source`: the source `needs` and `export_tile` are about.
    export: Option<String>,
    /// Runtime overrides for `["global-state", ...]` expressions (`None` uses the style defaults).
    global_state: Option<expression::GlobalState>,
    /// Runtime `["feature-state", ...]` values, by source, optional source layer and stringified ID.
    feature_states: render::FeatureStates,
    /// The `set_feature_states_json` input that produced `feature_states`. Hosts resend the
    /// same selection on every render; equal input skips parsing it. Every other change to
    /// `feature_states` clears it.
    feature_states_json: Option<Box<str>>,
    // Local to this renderer. Zero requests a full replacement from the host.
    feature_state_revision: u32,
}

fn layer_feature_states_eq(
    a: &HashMap<String, std::sync::Arc<expression::Object>>,
    b: &HashMap<String, std::sync::Arc<expression::Object>>,
) -> bool {
    a.len() == b.len() && a.iter().all(|(id, obj)| b.get(id).is_some_and(|other| obj.cache_eq(other)))
}

fn feature_states_eq(a: &render::FeatureStates, b: &render::FeatureStates) -> bool {
    a.len() == b.len()
        && a.iter().all(|(src, sa)| {
            b.get(src).is_some_and(|sb| {
                layer_feature_states_eq(&sa.geojson, &sb.geojson)
                    && sa.layers.len() == sb.layers.len()
                    && sa
                        .layers
                        .iter()
                        .all(|(l, ma)| sb.layers.get(l).is_some_and(|mb| layer_feature_states_eq(ma, mb)))
            })
        })
}

/// Source, source layer and feature ID.
type FeatureStateKey = (String, Option<String>, String);

/// More changed features than this redraw the whole frame.
const MAX_DIRTY_STATES: usize = 8;

/// Remove one property of a feature's state, or all of them without `key`, and what is then empty.
fn remove_feature_state_entry(
    states: &mut render::FeatureStates,
    source: &str,
    source_layer: Option<&str>,
    id: &str,
    key: Option<&str>,
) {
    let Some(src) = states.get_mut(source) else { return };
    let map = match source_layer {
        None => Some(&mut src.geojson),
        Some(layer) => src.layers.get_mut(layer),
    };
    if let Some(map) = map
        && let Some(obj) = map.get_mut(id)
    {
        if let Some(key) = key.filter(|_| obj.len() > 1) {
            std::sync::Arc::make_mut(obj).remove(key);
        } else if key.is_none_or(|key| obj.contains_key(key)) {
            map.remove(id);
        }
    }
    src.layers.retain(|_, m| !m.is_empty());
    if src.is_empty() {
        states.remove(source);
    }
}

fn diff_feature_states(
    a: &render::FeatureStates,
    b: &render::FeatureStates,
    limit: usize,
) -> Option<Vec<FeatureStateKey>> {
    let mut out = Vec::new();
    let mut push_map_diff = |src: &str,
                             layer: Option<&str>,
                             ma: Option<&HashMap<String, std::sync::Arc<expression::Object>>>,
                             mb: Option<&HashMap<String, std::sync::Arc<expression::Object>>>|
     -> bool {
        if let Some(ma) = ma {
            for (id, obj) in ma {
                if !mb.and_then(|m| m.get(id)).is_some_and(|other| obj.cache_eq(other)) {
                    if out.len() >= limit {
                        return false;
                    }
                    out.push((src.to_owned(), layer.map(str::to_owned), id.clone()));
                }
            }
        }
        if let Some(mb) = mb {
            for id in mb.keys() {
                if ma.is_none_or(|m| !m.contains_key(id)) {
                    if out.len() >= limit {
                        return false;
                    }
                    out.push((src.to_owned(), layer.map(str::to_owned), id.clone()));
                }
            }
        }
        true
    };
    for (src, sa) in a {
        let sb = b.get(src);
        if !push_map_diff(src, None, Some(&sa.geojson), sb.map(|s| &s.geojson)) {
            return None;
        }
        for (layer, ma) in &sa.layers {
            if !push_map_diff(src, Some(layer), Some(ma), sb.and_then(|s| s.layers.get(layer))) {
                return None;
            }
        }
        if let Some(sb) = sb {
            for (layer, mb) in &sb.layers {
                if !sa.layers.contains_key(layer) && !push_map_diff(src, Some(layer), None, Some(mb)) {
                    return None;
                }
            }
        }
    }
    for (src, sb) in b {
        if a.contains_key(src) {
            continue;
        }
        if !push_map_diff(src, None, None, Some(&sb.geojson)) {
            return None;
        }
        for (layer, mb) in &sb.layers {
            if !push_map_diff(src, Some(layer), None, Some(mb)) {
                return None;
            }
        }
    }
    Some(out)
}

fn json_feature_id_key(id: Option<&J>) -> Option<String> {
    match id? {
        J::String(s) => Some(s.clone()),
        J::Number(n) => n
            .as_u64()
            .map(|u| u.to_string())
            .or_else(|| n.as_i64().map(|i| i.to_string()))
            .or_else(|| n.as_f64().filter(|x| x.is_finite()).map(expression::js::number_to_string)),
        _ => None,
    }
}

fn parse_feature_states(json: &str) -> Result<Vec<J>, Error> {
    match serde_json::from_str(json).map_err(|e| Error::Style(format!("feature state: {e}")))? {
        J::Array(entries) => Ok(entries),
        _ => Err(Error::Style("feature state must be a JSON array".into())),
    }
}

struct FeatureStateEntry<'a> {
    source: &'a str,
    layer: Option<&'a str>,
    id: String,
    state: Option<std::sync::Arc<expression::Object>>,
}

impl<'a> FeatureStateEntry<'a> {
    fn parse(entry: &'a J) -> Result<Self, Error> {
        let source = entry["source"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::Style("feature state entry requires a non-empty string source".into()))?;
        let layer = match entry.get("sourceLayer") {
            None | Some(J::Null) => None,
            Some(J::String(s)) => Some(s.as_str()),
            _ => return Err(Error::Style("feature state sourceLayer must be a string".into())),
        };
        let id = json_feature_id_key(entry.get("id"))
            .ok_or_else(|| Error::Style("feature state entry requires a string or finite number id".into()))?;
        let state = match entry.get("state") {
            Some(J::Null) => None,
            Some(value @ J::Object(_)) => {
                let expression::Value::Object(obj) = expression::Value::from_json(value) else { unreachable!() };
                Some(obj)
            }
            _ => return Err(Error::Style("feature state entry requires a state object".into())),
        };
        Ok(Self { source, layer, id, state })
    }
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

/// The union of polygon rings (MVT orientation: outer rings positive in y-down coordinates, holes
/// negative): its polygons, each an outer ring and its holes, closed, in the same orientation.
fn union(rings: Vec<Vec<[f64; 2]>>) -> Vec<Vec<Vec<[f64; 2]>>> {
    use i_overlay::core::fill_rule::FillRule;
    use i_overlay::float::simplify::SimplifyShape;
    let open: Vec<Vec<[f64; 2]>> = rings
        .into_iter()
        .map(|mut r| {
            if r.len() > 1 && r[0] == r[r.len() - 1] {
                r.pop();
            }
            r
        })
        .collect();
    let mut shapes = open.simplify_shape(FillRule::NonZero);
    for r in shapes.iter_mut().flatten() {
        r.push(r[0]);
    }
    shapes
}

/// A parsed style and its inline GeoJSON indexes, reusable by multiple renderers
/// on the same thread. Each renderer owns its resource requests, tiles and buckets.
pub struct CompiledStyle {
    style: Rc<style::Style>,
    sources: HashMap<String, CompiledSource>,
}

impl CompiledStyle {
    /// Check a session overlay in its own namespace before mixing it with the
    /// base. The session suspends layers waiting for a local source. All other
    /// errors, including invalid expressions on suspended layers, reject it.
    pub fn validate_overlay(style_json: &str) -> Result<(), Error> {
        Self::check(style_json, |code| code != expression::style::DiagnosticCode::UnknownSource)
    }

    /// Reject every declaration that [`compile`](Self::compile) would skip or replace with a default.
    /// Warnings do not reject the style.
    pub fn validate(style_json: &str) -> Result<(), Error> {
        Self::check(style_json, |_| true)
    }

    fn check(style_json: &str, rejects: impl Fn(expression::style::DiagnosticCode) -> bool) -> Result<(), Error> {
        let mut document: J = style_json.parse().map_err(|e: serde_json::Error| Error::Style(e.to_string()))?;
        Self::check_document(&document, rejects)?;
        // Hold sources to the rules for adding one by an edit.
        if let Some(J::Object(sources)) = document.get_mut("sources").map(J::take) {
            for (id, source) in sources {
                edits::check_source(&id, source)?;
            }
        }
        Ok(())
    }

    fn check_document(document: &J, rejects: impl Fn(expression::style::DiagnosticCode) -> bool) -> Result<(), Error> {
        use expression::style::{Severity, validate};
        let errors: Vec<_> =
            validate(document).into_iter().filter(|d| d.severity == Severity::Error && rejects(d.code)).collect();
        if !errors.is_empty() {
            return Err(Error::StyleDiagnostics(errors.into()));
        }
        Ok(())
    }

    /// Compile the style once without fetching any resources.
    ///
    /// Its root can have the host's filters of vector and GeoJSON sources, an object of filters by source ID, as
    /// `ml2drender:source-filters`. A layer then draws the features passing both its own filter and its source's, also
    /// after layer edits. Exported tiles are not filtered.
    pub fn compile(style_json: &str) -> Result<Self, Error> {
        Self::compile_using(style_json, false, style::Style::parse_with_filters)
    }

    /// Snapshot host glyphs before running inline source filters. A change of
    /// host or font set needs a new compiled style. No font data is global.
    #[cfg(feature = "font-faces")]
    pub fn compile_with_local_glyphs(style_json: &str, glyphs: &LocalGlyphs) -> Result<Self, Error> {
        Self::compile_using(style_json, false, |json, filters| {
            let mut style = style::Style::parse_with_filters(json, filters)?;
            symbol::opentype::FontFaces::attach(&mut style, glyphs);
            Ok(style)
        })
    }

    fn compile_using(
        style_json: &str,
        checked: bool,
        parse: impl FnOnce(J, serde_json::Map<String, J>) -> Result<style::Style, Error>,
    ) -> Result<Self, Error> {
        let mut json: J = style_json.parse().map_err(|e: serde_json::Error| Error::Style(e.to_string()))?;
        if checked {
            Self::check_document(&json, |_| true)?;
        }
        let source_filters = source_filters::SourceFilters::take(&mut json)?;
        let mut sources = HashMap::default();
        let mut promote_ids: HashMap<String, PromoteId> = HashMap::default();
        // Moved out of the style, which keeps only what layers need; raw source JSON and inline
        // GeoJSON `data` are dropped once extracted / indexed.
        let sources_json = match json.get_mut("sources").map(J::take) {
            Some(J::Object(o)) => o,
            _ => Default::default(),
        };
        let identity_proj = json.get("projection").and_then(|p| p.get("type")).and_then(J::as_str) == Some("identity");
        // The editor needs source types for future insertions, never the payloads.
        if !sources_json.is_empty() {
            json["sources"] = J::Object(
                sources_json
                    .iter()
                    .filter(|(_, s)| !s.is_null())
                    .map(|(id, s)| {
                        (
                            id.clone(),
                            serde_json::json!({"type":s["type"].as_str(),"lineMetrics":s["lineMetrics"]==true}),
                        )
                    })
                    .collect(),
            );
        }
        // Inline GeoJSON filters can consult the style's font declarations.
        // Otherwise release the source JSON before allocating the layer plans.
        #[cfg(feature = "font-faces")]
        let mut style = parse(json, source_filters)?;
        #[cfg(feature = "font-faces")]
        let script_check = style.script_check();
        #[cfg(not(feature = "font-faces"))]
        let script_check = &crate::symbol::is_supported_script;
        for (id, mut src) in sources_json {
            // Full styles are lenient. Keep valid entries of a mixed promoteId
            // map here, while standalone source edits reject invalid entries.
            if !checked
                && src["type"] == "vector"
                && let Some(J::Object(map)) = src.get_mut("promoteId")
            {
                map.retain(|_, v| v.is_string());
            }
            // A checked session can move the parsed source straight into its index.
            let parsed = if checked { edits::check_source(&id, src)? } else { VmSource::from_json(src) };
            let (source, promote) = CompiledSource::from_source(parsed, identity_proj, script_check);
            if let Some(promote) = promote {
                promote_ids.insert(id.clone(), promote);
            }
            sources.insert(id, source);
        }
        #[cfg(not(feature = "font-faces"))]
        let mut style = parse(json, source_filters)?;
        let mut consumers = HashMap::default();
        for layer in &mut style.layers {
            let spec = &layer.spec;
            if let (Some(id), Some(name)) = (spec.source(), spec.source_layer())
                && let Some(src) = sources.get(id)
                && src.kind == SourceKind::Vector
            {
                layer.promote_id = promote_ids.get(id).map(|p| promoted_key(p, name));
                consumers.entry((id, name)).or_insert_with(|| (layer.promote_id.as_deref(), Vec::new())).1.push(spec);
            }
        }
        for ((id, name), (promote, layers)) in consumers {
            if let Some(src) = sources.get_mut(id) {
                let max_zoom = layers
                    .iter()
                    .filter(|l| l.layer_type() != &LayerType::FillExtrusion)
                    .map(|l| l.max_zoom())
                    .fold(f64::NEG_INFINITY, f64::max);
                let queryable = layers.iter().any(|l| query::supports_layer(l.layer_type()));
                let mut keys = PropertyKeys::for_layers(layers);
                if let Some(filter) = style.source_filters.get(id) {
                    filter.include_properties(&mut keys);
                }
                // Promotion and the cluster fallback read keys outside expressions.
                if let (PropertyKeys::Known(keys), Some(id)) = (&mut keys, promote) {
                    keys.extend([id.to_owned(), "cluster".into(), "cluster_id".into()]);
                }
                Rc::make_mut(&mut src.requirements)
                    .insert(name.to_owned(), LayerRequirements { max_zoom, keys, queryable });
            }
        }
        style.promote_ids = Rc::new(promote_ids);
        style.identity_proj = identity_proj;
        Ok(Self { style: Rc::new(style), sources })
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

fn is_simple_lossless_webp(bytes: &[u8]) -> bool {
    bytes.len() >= 16 && &bytes[..4] == b"RIFF" && &bytes[8..16] == b"WEBPVP8L"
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
        let glyphs = symbol::glyphs::Glyphs::from_style(&style);
        let sources = definitions.into_iter().map(|(id, def)| (id, Source::from_compiled(def))).collect();
        let bucket_inputs = render::bucket_inputs(&style.layers);
        let mut r = Self {
            style,
            transform: Transform::new([0.0; 2], 0.0, 0.0, 1.0, 1.0, 1.0),
            sources,
            sprites,
            image_revision: 1,
            glyphs,
            glyph_urls: Default::default(),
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
            glyph_plan: Default::default(),
            collision: Default::default(),
            #[cfg(test)]
            probe: Default::default(),
            requested: Default::default(),
            clock: 0,
            prepared_base: None,
            seen_interactive_edit: false,
            retain_for_view: false,
            redraw_transitions: false,
            retained_frame: None,
            pan_background: None,
            pixel_pan: None,
            view,
            max_zoom: 22.0,
            cross_source_collisions: true,
            collision_debug: false,
            text_quality: render::TextQuality::GlJs,
            projected: None,
            recent_crs: Vec::new(),
            suspended: None,
            keep_buckets: true,
            output_space: None,
            #[cfg(any(target_arch = "wasm32", test))]
            _live: LiveRenderer::new(),
            last_frame_used_depth: false,
            export: None,
            global_state: None,
            feature_states: HashMap::default(),
            feature_states_json: None,
            feature_state_revision: 1,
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
        self.feature_states.retain(|id, _| retained_sources.contains(id.as_str()));
        self.advance_feature_state();
        if let Some(id) = self.export.as_deref() {
            match self.sources.get_mut(id).filter(|s| s.kind.is_exportable()) {
                Some(src) => {
                    src.enable_all_layers();
                }
                None => self.export = None,
            }
        }
        self.glyph_urls.get_mut().clear();
        *self.glyph_plan.get_mut() = None;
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
        match &self.projected {
            Some(ActiveProjection::Projected(..)) => self.rebuild_transform(),
            Some(ActiveProjection::Globe { view, .. }) => self.apply_style_projection(*view),
            None => self.apply_style_projection(self.view),
        }
    }

    fn active_warp(&self) -> Option<&Rc<reproject::Warp>> {
        self.projected.as_ref().map(ActiveProjection::warp)
    }

    /// Drop the fills and lines projected to a CRS, and those globes share unless `keep_shared`.
    fn drop_projected_geometry(&mut self, crs_key: u64, keep_shared: bool) {
        use render::BucketKey;
        for source in self.sources.values_mut() {
            for buckets in source.buckets.get_mut().values() {
                buckets.borrow_mut().retain(|key, _| match key {
                    BucketKey::Geometry { crs, .. } | BucketKey::RoundedFill { crs, .. } => *crs != Some(crs_key),
                    BucketKey::Globe { .. } => keep_shared,
                    BucketKey::Symbol { .. } => true,
                });
            }
        }
    }

    fn replace_projection(&mut self, next: Option<ActiveProjection>) {
        if next.is_some() || self.projected.is_some() {
            self.output_space = None;
        }
        let shares = matches!(&next, Some(ActiveProjection::Globe { warp, .. }) if warp.globeness() == 1.0);
        let next_crs = match &next {
            Some(ActiveProjection::Projected(_, warp)) => Some(warp.crs_key),
            _ => None,
        };
        let previous = std::mem::replace(&mut self.projected, next);
        // A globe CRS includes the camera center and radius. During fractional
        // zooms the same tiles can stay visible indefinitely, so tile eviction
        // alone cannot bound the number of projected meshes on each tile.
        if let Some(ActiveProjection::Globe { warp, .. }) = &previous
            && self.active_warp().is_none_or(|w| w.crs_key != warp.crs_key)
        {
            self.drop_projected_geometry(warp.crs_key, shares);
        }
        // Nor while the parameters of a PROJJSON CRS change. Keep only what a host taking turns
        // between a few comes back to: the steps of a drag are not drawn again.
        let previous_crs = match &previous {
            Some(ActiveProjection::Projected(_, warp)) => Some(warp.crs_key),
            _ => None,
        };
        if previous_crs != next_crs {
            if let Some(crs) = previous_crs
                && self.recent_crs.contains(&(crs, false))
            {
                self.drop_projected_geometry(crs, true);
            }
            if let Some(crs) = next_crs {
                let count = self.recent_crs.len();
                self.recent_crs.retain(|&(k, _)| k != crs);
                self.recent_crs.push((crs, self.recent_crs.len() < count));
                if self.recent_crs.len() > MAX_RECENT_CRS {
                    let (oldest, _) = self.recent_crs.remove(0);
                    self.drop_projected_geometry(oldest, true);
                }
            }
        }
        self.rebuild_transform();
    }

    fn refresh_style_projection(&mut self) {
        match &self.projected {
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
        self.retain_for_view = false;
        self.invalidate_frame();
        *self.glyph_plan.get_mut() = None;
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
        *self.glyph_plan.get_mut() = None;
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
        if let Some(ActiveProjection::Globe { view, .. }) = self.projected {
            self.apply_style_projection(view);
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
        let reusable = || {
            let stop = self.scrollable_layers(view.zoom, true)?;
            (stop == self.style.layers.len() || self.can_keep_background(true)).then_some(pan)
        };
        let fits = Self::fits_retained((w * ratio).round() as usize, (h * ratio).round() as usize);
        self.set_view_inner(view, if valid && fits { reusable() } else { None });
    }

    fn set_view_inner(&mut self, view: View, pixel_pan: Option<tile::PixelPan>) {
        let tiled = self.tiled();
        let prev_view = match &self.projected {
            Some(ActiveProjection::Globe { view: v, .. }) => Some(*v),
            None => Some(self.view),
            Some(ActiveProjection::Projected(..)) => None,
        };
        if prev_view == Some(view) && self.pixel_pan == pixel_pan {
            if view.tiled != tiled {
                // Tiles keep more points (see `tile_layers`), whose text may need more glyphs.
                *self.glyph_plan.get_mut() = None;
            }
            return;
        }
        if view.width != self.view.width || view.height != self.view.height || view.pixel_ratio != self.view.pixel_ratio
        {
            self.output_space = None;
        } else if self.keep_buckets {
            // A tile grid repeats the output size. Arm a lazy reservation for
            // the next draw. Keep any capacity already reserved for another
            // request on this grid.
            if tiled && view.tiled && self.projected.is_none() {
                self.output_space.get_or_insert_default();
            } else {
                self.output_space = None;
            }
        }
        let same_pan_params = prev_view.is_some_and(|pv| {
            self.keep_buckets
                && self.projected.is_none()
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
        let old_transform = same_pan_params.then(|| self.transform.clone());
        let background = self.pan_background.take();
        let saved_rf = if same_pan_params { self.retained_frame.take() } else { None };
        self.sync_pixel_ratio(view.pixel_ratio);
        self.clock += 1;
        self.apply_style_projection(view);
        if let Some(old_t) = old_transform
            && self.projected.is_none()
            && let Some(shift) = self.scroll_blit_shift(&old_t)
            && let Some(stop) = self.scrollable_layers(view.zoom, self.pixel_pan.is_some())
        {
            if stop == self.style.layers.len() {
                self.retain_for_view = true;
                if let Some(rf) = saved_rf
                    && let Some(scroll) = self.pan_scroll(&old_t, shift)
                {
                    let _ = self.try_scroll_blit(rf, scroll);
                }
            } else if self.can_keep_background(self.pixel_pan.is_some())
                && (self.fades.is_some() || self.raster_fades.is_some())
                && self.can_retain_pixels(
                    (view.width as f64 * view.pixel_ratio).round() as usize,
                    (view.height as f64 * view.pixel_ratio).round() as usize,
                )
            {
                let base = background
                    .filter(|b| b.stop == stop && b.pending.is_none())
                    .and_then(|mut b| {
                        b.pending = Some(self.pan_scroll(&old_t, shift)?);
                        Some(b)
                    })
                    .unwrap_or_else(|| {
                        Box::new(PanBackground { stop, pixels: Vec::new(), pending: Some(Scroll::new(shift)) })
                    });
                self.pan_background = Some(base);
            }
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
                        self.retain_for_view = true;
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
            *self.glyph_plan.get_mut() = None;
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

    /// Merge `state` properties into the `feature-state` of `(source, source_layer, id)`.
    /// Mirrors MapLibre GL JS's `setFeatureState`: existing keys not in `state` are preserved.
    pub fn set_feature_state(
        &mut self,
        source: &str,
        source_layer: Option<&str>,
        id: &str,
        state: &expression::Object,
    ) {
        if state.is_empty() {
            return;
        }
        let already_same = self
            .feature_states
            .get(source)
            .and_then(|s| s.map_for(source_layer))
            .and_then(|m| m.get(id))
            .is_some_and(|prev| !state.iter().any(|(k, v)| !prev.get(k).is_some_and(|pv| pv.cache_eq(v))));
        if already_same {
            return;
        }
        self.advance_feature_state();
        let changed = [(source.to_owned(), source_layer.map(str::to_owned), id.to_owned())];
        self.edit_feature_states(Some(&changed), |states| {
            let entry = states
                .entry(source.to_owned())
                .or_default()
                .map_for_mut(source_layer)
                .entry(id.to_owned())
                .or_insert_with(|| std::sync::Arc::new(expression::Object::new()));
            let obj = std::sync::Arc::make_mut(entry);
            for (k, v) in state.iter() {
                obj.insert(k.to_owned(), v.clone());
            }
        });
    }

    /// Remove `feature-state` entries matching `(source, source_layer, id, key)`, mirroring
    /// MapLibre GL JS's `removeFeatureState`.
    pub fn remove_feature_state(
        &mut self,
        source: &str,
        source_layer: Option<&str>,
        id: Option<&str>,
        key: Option<&str>,
    ) {
        self.advance_feature_state();
        let Some(src) = self.feature_states.get(source) else { return };
        match (source_layer, id) {
            (None, None) => self.edit_feature_states(None, |states| {
                states.remove(source);
            }),
            (Some(layer), None) => {
                if src.layers.contains_key(layer) {
                    self.edit_feature_states(None, |states| {
                        let src = states.get_mut(source).unwrap();
                        src.layers.remove(layer);
                        if src.is_empty() {
                            states.remove(source);
                        }
                    });
                }
            }
            (layer, Some(id)) => {
                let state = src.map_for(layer).and_then(|m| m.get(id));
                if state.is_some_and(|obj| key.is_none_or(|k| obj.contains_key(k))) {
                    let changed = [(source.to_owned(), layer.map(str::to_owned), id.to_owned())];
                    self.edit_feature_states(Some(&changed), |states| {
                        remove_feature_state_entry(states, source, layer, id, key);
                    });
                }
            }
        }
    }

    /// Clear all `feature-state` overrides.
    pub fn clear_feature_states(&mut self) {
        self.advance_feature_state();
        if !self.feature_states.is_empty() {
            let diff = self
                .retained_frame
                .is_some()
                .then(|| diff_feature_states(&self.feature_states, &HashMap::default(), MAX_DIRTY_STATES))
                .flatten();
            self.edit_feature_states(diff.as_deref(), |states| states.clear());
        }
    }

    /// Replace all `feature-state` overrides from a JSON array of
    /// `{ "source": string, "sourceLayer"?: string, "id": string | number, "state": object }`
    /// entries. `None` or empty string clears all feature states.
    pub fn set_feature_states_json(&mut self, json: Option<&str>) -> Result<(), Error> {
        let Some(json) = json.filter(|s| !s.is_empty()) else {
            self.clear_feature_states();
            return Ok(());
        };
        if self.feature_states_json.as_deref() == Some(json) {
            return Ok(());
        }
        let entries = parse_feature_states(json)?;
        let mut next: render::FeatureStates = HashMap::default();
        for entry in &entries {
            let FeatureStateEntry { source, layer, id, state } = FeatureStateEntry::parse(entry)?;
            let state = state.ok_or_else(|| Error::Style("feature state entry requires a state object".into()))?;
            next.entry(source.to_owned())
                .or_default()
                .map_for_mut(layer)
                .entry(id)
                .and_modify(|target| {
                    let obj = std::sync::Arc::make_mut(target);
                    for (k, v) in state.iter() {
                        obj.insert(k.clone(), v.clone());
                    }
                })
                .or_insert(state);
        }
        if self.retained_frame.is_some() {
            let diff = diff_feature_states(&self.feature_states, &next, MAX_DIRTY_STATES);
            if diff.as_ref().is_none_or(|changed| !changed.is_empty()) {
                self.edit_feature_states(diff.as_deref(), |states| *states = next);
            }
        } else if !feature_states_eq(&self.feature_states, &next) {
            self.edit_feature_states(None, |states| *states = next);
        }
        self.advance_feature_state();
        self.feature_states_json = Some(json.into());
        Ok(())
    }

    fn advance_feature_state(&mut self) {
        self.feature_states_json = None;
        // Keep the revision positive across the signed Wasm i32 boundary.
        self.feature_state_revision = self.feature_state_revision % i32::MAX as u32 + 1;
    }

    /// Synchronize feature state on one renderer. Base zero replaces the complete selection
    /// with the array accepted by [Self::set_feature_states_json]. Otherwise each entry replaces
    /// one feature's entire state, or removes it for an explicit `state: null`.
    /// Returns the next revision, or zero without making changes if the base is stale.
    pub fn sync_feature_states_json(&mut self, base: u32, json: &str) -> Result<u32, Error> {
        if base == 0 {
            self.set_feature_states_json(Some(json))?;
        } else if base != self.feature_state_revision {
            return Ok(0);
        } else {
            // Parse the whole patch before touching any live entries.
            let entries = parse_feature_states(json)?;
            let changes = entries.iter().map(FeatureStateEntry::parse).collect::<Result<Vec<_>, _>>()?;
            if entries.is_empty() {
                return Ok(self.feature_state_revision);
            }
            let changed: Vec<FeatureStateKey> = changes
                .iter()
                .filter(|FeatureStateEntry { source, layer, id, state }| {
                    let prev = self.feature_states.get(*source).and_then(|s| s.map_for(*layer)).and_then(|m| m.get(id));
                    match (prev, state) {
                        (Some(prev), Some(state)) => !prev.cache_eq(state),
                        (prev, state) => prev.is_some() != state.is_some(),
                    }
                })
                .map(|c| (c.source.to_owned(), c.layer.map(str::to_owned), c.id.clone()))
                .take(MAX_DIRTY_STATES + 1)
                .collect();
            self.advance_feature_state();
            if !changed.is_empty() {
                let few = (changed.len() <= MAX_DIRTY_STATES).then_some(&changed[..]);
                self.edit_feature_states(few, |states| {
                    for FeatureStateEntry { source, layer, id, state } in changes {
                        if let Some(state) = state {
                            states.entry(source.to_owned()).or_default().map_for_mut(layer).insert(id, state);
                        } else {
                            remove_feature_state_entry(states, source, layer, &id, None);
                        }
                    }
                });
            }
        }
        Ok(self.feature_state_revision)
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
            self.output_space = None;
        } else if self.view.tiled && self.projected.is_none() {
            self.output_space.get_or_insert_default();
        }
    }

    pub fn set_ticket(&mut self, ticket: u64) {
        self.clock = ticket;
    }

    /// Temporarily reuse small meshes while multiple requests share this renderer.
    /// Disable when the last request finishes to release all inactive cameras.
    #[doc(hidden)]
    pub fn reuse_projected_views(&mut self, enabled: bool) {
        if enabled {
            self.suspended.get_or_insert_with(Vec::new);
        } else {
            self.suspended = None;
        }
    }

    /// Renders `view`, a box in a projected CRS, instead of a Mercator camera. Layers drawn from
    /// vertices (background, fill, line, circle, heatmap, symbol) and tiled rasters / DEMs are
    /// rendered directly into the projected output; image sources are rendered in Mercator and
    /// warped. Call `needs()` again afterwards.
    pub fn set_projected_view(&mut self, view: &reproject::ProjectedView) -> Result<(), Error> {
        if matches!(&self.projected, Some(ActiveProjection::Projected(v, _)) if v == view) {
            return Ok(());
        }
        let tiled = self.tiled();
        let previous = match &self.projected {
            Some(ActiveProjection::Projected(v, warp)) if v.projjson == view.projjson => Some(warp.as_ref()),
            _ => None,
        };
        let cached = self.suspended.as_mut().and_then(|views| {
            let index = views.iter().position(|(v, _, _)| v == view)?;
            Some(views.remove(index))
        });
        let (next, mercator) = if let Some((v, warp, camera)) = cached {
            (ActiveProjection::Projected(v, warp), Some(camera))
        } else {
            let (warp, camera) = reproject::Warp::for_camera(view, previous)?;
            (ActiveProjection::Projected(view.clone(), Rc::new(warp)), camera)
        };
        // Only keep siblings of this CRS. Together the three inactive
        // cameras retain less than 1 MiB of nodes and PROJJSON.
        if let Some(views) = &mut self.suspended {
            if previous.is_none() {
                views.clear();
            } else if view.projjson.len() <= 32 * 1024
                && previous.is_some_and(|w| w.can_suspend())
                && let Some(ActiveProjection::Projected(v, warp)) = &self.projected
            {
                if views.len() == 3 {
                    views.remove(0);
                }
                views.push((v.clone(), Rc::clone(warp), self.view));
            }
        }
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
            *self.glyph_plan.get_mut() = None;
        }
        Ok(())
    }

    /// Whether the view is a tile of a grid (`View::tiled`, `ProjectedView::tiled`).
    fn tiled(&self) -> bool {
        self.projected.as_ref().map_or(self.view.tiled, ActiveProjection::tiled)
    }

    /// With a source, `needs()` asks for the data (only) that `export_tile` takes from it; with
    /// `None`, for what `render` draws. A vector source's tiles keep all their layers from then on.
    pub fn set_export_source(&mut self, source: Option<&str>) -> Result<(), Error> {
        if source.is_some() || self.export.is_some() {
            self.invalidate_frame();
        }
        if let Some(id) = source {
            let src = self.sources.get_mut(id).filter(|s| s.kind.is_exportable());
            let src = src.ok_or_else(|| Error::Unsupported(format!("no source {id:?} to export")))?;
            self.output_space = None;
            if src.enable_all_layers() {
                // Decoded with the style's layers only.
                *self.glyph_plan.get_mut() = None;
            }
        }
        self.export = source.map(String::from);
        Ok(())
    }

    /// The export source (`set_export_source`) in the projected view, as the source type of the same
    /// data on the output's grid takes it:
    /// - vector / GeoJSON: a vector tile (MVT, extent 4096) of its layers as they are (a GeoJSON
    ///   source's named after it), projected;
    /// - raster / image: a PNG of the output's size, the source drawn by a raster layer with default
    ///   paint;
    /// - raster-dem: a PNG of the output's size, its elevations (interpolated bilinearly) in the
    ///   `terrarium` encoding.
    ///
    /// Keeps the cached tiles of tickets `oldest` and later, like `render_retaining` (0: those of
    /// the current view).
    pub fn export_tile(&mut self, oldest: u64) -> Result<Vec<u8>, Error> {
        let Some(id) = self.export.clone() else { return Err(Error::Unsupported("no export source set".into())) };
        let Some(ActiveProjection::Projected(_, warp)) = &self.projected else {
            return Err(Error::Unsupported("export needs a projected view".into()));
        };
        let warp = Rc::clone(warp);
        if !self.needs().is_empty() {
            return Err(Error::NotReady);
        }
        self.evict(oldest);
        let src = &self.sources[&id];
        let (w, h) = (warp.size[0] - 2 * warp.margin, warp.size[1] - 2 * warp.margin);
        match src.kind {
            SourceKind::Vector | SourceKind::GeoJson if warp.is_empty() => Ok(vec![]),
            SourceKind::Vector | SourceKind::GeoJson => Ok(self.export_vector(&id, src, &warp)),
            _ if warp.is_empty() => encode_png(&vec![0; w * h * 4], w as u32, h as u32),
            SourceKind::RasterDem => {
                let rgba = crop(self.export_dem(src, &warp), warp.size[0], warp.margin);
                encode_png(&rgba, w as u32, h as u32)
            }
            _ => {
                // The Mercator picture of the source, warped.
                let t = &self.transform;
                let [mw, mh] = t.pixel_size();
                let mut picture = render::raster::Target::new(mw, mh);
                let ctx = self.ctx();
                let params = render::raster_layer::RasterParams::default_paint();
                self.draw_raster(&mut picture, &params, &ctx, src, 0, None);
                let mut out = render::raster::Target::new(warp.size[0], warp.size[1]);
                warp.composite(&mut picture, t, &mut out);
                encode_png(&crop(out.into_unpremultiplied(), warp.size[0], warp.margin), w as u32, h as u32)
            }
        }
    }

    /// Terrarium-encoded RGBA of the raster-dem source `src` at each pixel of `warp` (margins
    /// included); elevation 0 off the map.
    fn export_dem(&self, src: &Source, warp: &reproject::Warp) -> Vec<u8> {
        let resolved = self.resolve(src).0;
        let dems = self.backfilled_dems(src, &resolved);
        // Highest zoom first, for the fallback parents of missing tiles.
        let mut order: Vec<usize> = (0..resolved.len()).filter(|&i| dems[i].is_some()).collect();
        sort_usize_by(&mut order, |a, b| resolved[b].0.canonical.z.cmp(&resolved[a].0.canonical.z));
        let mut rgba = Vec::with_capacity(warp.size[0] * warp.size[1] * 4);
        let mut last = 0;
        for m in warp.pixel_world() {
            let mut elevation = 0.0;
            if m[0].is_finite() {
                // Usually the tile of the previous pixel.
                let found = std::iter::once(last).chain(0..order.len()).filter(|&k| k < order.len()).find_map(|k| {
                    let t = resolved[order[k]].0;
                    let n = (1u64 << t.canonical.z) as f64;
                    let (x, y) =
                        ((m[0] * n - t.wrap as f64 * n - t.canonical.x as f64), (m[1] * n - t.canonical.y as f64));
                    ((0.0..1.0).contains(&x) && (0.0..1.0).contains(&y)).then_some((k, x, y))
                });
                if let Some((k, x, y)) = found {
                    last = k;
                    let dem = dems[order[k]].as_ref().unwrap();
                    let d = dem.dim() as f64;
                    elevation = dem.elevation_at(x * d, y * d);
                }
            }
            // Terrarium: (r * 256 + g + b / 256) - 32768. `clamp` keeps NaN, which would
            // encode as -32768 m, so write it as 0 m like a pixel without data.
            let elevation = if elevation.is_nan() { 0.0 } else { elevation };
            let v = (elevation + 32768.0).clamp(0.0, 65535.0 + 255.0 / 256.0);
            rgba.extend_from_slice(&[
                (v / 256.0).floor() as u8,
                (v % 256.0).floor() as u8,
                ((v.fract()) * 256.0).floor() as u8,
                255,
            ]);
        }
        rgba
    }

    /// The vector tile of a vector or GeoJSON source `src` (see `export_tile`).
    fn export_vector(&self, id: &str, src: &Source, warp: &reproject::Warp) -> Vec<u8> {
        const EXTENT: f64 = 4096.0;
        const BUFFER: f64 = 128.0;
        // The pieces of polygons the source tiles cut, by layer and properties (ids need not be the
        // same in each tile), with the longest segment of their tiles and their id if they share it.
        struct CutPolygon {
            rings: Vec<Vec<[f64; 2]>>,
            segment: f64,
            id: Option<u64>,
        }
        struct CutKey(usize, std::sync::Arc<expression::Object>);
        fn is_json_value(value: &expression::Value) -> bool {
            matches!(
                value,
                expression::Value::Null
                    | expression::Value::Bool(_)
                    | expression::Value::Number(_)
                    | expression::Value::String(_)
                    | expression::Value::Array(_)
                    | expression::Value::Object(_)
            )
        }
        fn hash_object(obj: &expression::Object, state: &mut impl std::hash::Hasher) {
            use std::hash::{Hash, Hasher};
            let mut acc = 0u64;
            for (k, v) in obj.iter() {
                let mut entry = hash::FxHasher::default();
                k.hash(&mut entry);
                hash_value(v, &mut entry);
                acc = acc.wrapping_add(entry.finish());
            }
            obj.len().hash(state);
            acc.hash(state);
        }
        fn eq_object(a: &expression::Object, b: &expression::Object) -> bool {
            a.len() == b.len() && a.iter().all(|(k, va)| b.get(k.as_ref()).is_some_and(|vb| eq_value(va, vb)))
        }
        fn hash_value(value: &expression::Value, state: &mut impl std::hash::Hasher) {
            use std::hash::Hash;
            match value {
                expression::Value::Null => 0u8.hash(state),
                expression::Value::Bool(b) => {
                    1u8.hash(state);
                    b.hash(state);
                }
                expression::Value::Number(n) if n.is_finite() => {
                    2u8.hash(state);
                    (if *n == 0.0 { 0.0f64.to_bits() } else { n.to_bits() }).hash(state);
                }
                expression::Value::Number(_) => 0u8.hash(state),
                expression::Value::String(s) => {
                    3u8.hash(state);
                    s.hash(state);
                }
                expression::Value::Array(items) => {
                    4u8.hash(state);
                    items.len().hash(state);
                    for item in items.iter() {
                        hash_value(item, state);
                    }
                }
                expression::Value::Object(entries) => {
                    5u8.hash(state);
                    hash_object(entries, state);
                }
                other => {
                    6u8.hash(state);
                    other.to_json().to_string().hash(state);
                }
            }
        }
        fn eq_value(a: &expression::Value, b: &expression::Value) -> bool {
            match (a, b) {
                (expression::Value::Null, expression::Value::Null) => true,
                (expression::Value::Null, expression::Value::Number(n))
                | (expression::Value::Number(n), expression::Value::Null) => !n.is_finite(),
                (expression::Value::Bool(a), expression::Value::Bool(b)) => a == b,
                (expression::Value::Number(a), expression::Value::Number(b)) => {
                    if a.is_finite() && b.is_finite() {
                        a == b
                    } else {
                        !a.is_finite() && !b.is_finite()
                    }
                }
                (expression::Value::String(a), expression::Value::String(b)) => a == b,
                (expression::Value::Array(a), expression::Value::Array(b)) => {
                    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| eq_value(x, y))
                }
                (expression::Value::Object(a), expression::Value::Object(b)) => {
                    std::sync::Arc::ptr_eq(a, b) || eq_object(a, b)
                }
                (a, b) if !is_json_value(a) && !is_json_value(b) => a.to_json() == b.to_json(),
                _ => false,
            }
        }
        impl PartialEq for CutKey {
            fn eq(&self, other: &Self) -> bool {
                self.0 == other.0 && (std::sync::Arc::ptr_eq(&self.1, &other.1) || eq_object(&self.1, &other.1))
            }
        }
        impl Eq for CutKey {}
        impl std::hash::Hash for CutKey {
            fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
                self.0.hash(state);
                hash_object(&self.1, state);
            }
        }
        let mut layers: Vec<mvt::Layer> = Vec::new();
        let mut cut = hash::IndexMap::<CutKey, CutPolygon>::default();
        for (rt, tl, _) in self.tile_layers(src) {
            let n = (1u64 << rt.canonical.z) as f64;
            let segment = 1.0 / n / 32.0;
            let (ox, oy) = (rt.wrap as f64 * n + rt.canonical.x as f64, rt.canonical.y as f64);
            for l in tl.iter().flat_map(|ls| ls.iter()) {
                let name = if src.kind == SourceKind::GeoJson { id } else { &l.name };
                let e = l.extent as f64;
                let index = match layers.iter().position(|o| o.name == name) {
                    Some(i) => i,
                    None => {
                        layers.push(mvt::Layer { name: name.to_owned(), extent: EXTENT as u32, features: vec![] });
                        layers.len() - 1
                    }
                };
                for f in &l.features {
                    let mut geom: Vec<Vec<[f64; 2]>> =
                        f.geometry.iter().map(|r| r.iter().map(|p| [p[0] as f64, p[1] as f64]).collect()).collect();
                    let crosses_edge = if f.ty == mvt::GeomType::Polygon {
                        let (mut lo, mut hi) = ([f64::MAX; 2], [f64::MIN; 2]);
                        for p in geom.iter().flatten() {
                            (lo, hi) = ([lo[0].min(p[0]), lo[1].min(p[1])], [hi[0].max(p[0]), hi[1].max(p[1])]);
                        }
                        // In the buffer only: the neighbor the polygon is in draws it.
                        if hi[0] <= 0.0 || hi[1] <= 0.0 || lo[0] >= e || lo[1] >= e {
                            continue;
                        }
                        lo[0] < 0.0 || lo[1] < 0.0 || hi[0] > e || hi[1] > e
                    } else {
                        // Clip points and lines to the tile so that neighbors do not overlap.
                        for axis in 0..2 {
                            reproject::clip_if_needed(&mut geom, f.ty, 0.0, e, axis);
                        }
                        if geom.is_empty() {
                            continue;
                        }
                        false
                    };
                    for p in geom.iter_mut().flatten() {
                        *p = [(ox + p[0] / e) / n, (oy + p[1] / e) / n];
                    }
                    if crosses_edge {
                        // Merge cut pieces below so the tile boundaries add no edges.
                        let props = f.properties.to_object();
                        let id = f.id.as_ref().and_then(mvt::FeatureId::wire_id);
                        let entry = cut.entry(CutKey(index, props)).or_insert_with(|| CutPolygon {
                            rings: Vec::new(),
                            segment,
                            id,
                        });
                        entry.rings.extend(geom);
                        entry.segment = entry.segment.max(segment);
                        if entry.id != id {
                            entry.id = None;
                        }
                        continue;
                    }
                    let geometry = warp.project(f.ty, geom, segment, EXTENT, BUFFER);
                    if !geometry.is_empty() {
                        layers[index].features.push(mvt::Feature {
                            id: f.id.clone(),
                            ty: f.ty,
                            properties: f.properties.clone(),
                            geometry: mvt::Geometry::Ready(geometry),
                        });
                    }
                }
            }
        }
        for (CutKey(index, props), polygon) in cut {
            let properties = expression::Properties::Object(props);
            // A feature for each polygon of the union, so that separate features stay apart.
            for shape in union(polygon.rings) {
                let geometry = warp.project(mvt::GeomType::Polygon, shape, polygon.segment, EXTENT, BUFFER);
                if !geometry.is_empty() {
                    layers[index].features.push(mvt::Feature {
                        id: polygon.id.map(mvt::FeatureId::Mvt),
                        ty: mvt::GeomType::Polygon,
                        properties: properties.clone(),
                        geometry: mvt::Geometry::Ready(geometry),
                    });
                }
            }
        }
        mvt::encode(&layers)
    }

    /// Release tile data after the last outstanding render or export finishes.
    /// Keeps the style, source definitions, current sprite density and glyphs. With `keep_parent`,
    /// each source may also keep one vector tile sliced for the current view.
    /// This discards outstanding tile requests, so do not call it between fetch rounds.
    pub fn trim_tiles(&mut self, keep_parent: bool) {
        self.invalidate_frame();
        self.output_space = (!self.keep_buckets).then(std::cell::OnceCell::new);
        self.raster_fades = None;
        self.requested.get_mut().clear();
        self.glyph_urls.get_mut().clear();
        *self.glyph_plan.get_mut() = None;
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
            *self.glyph_plan.get_mut() = None;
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
        self.style
            .layers
            .iter()
            .filter(|l| !l.is_hidden(&self.eval_context(self.transform.zoom)))
            .filter_map(|l| l.source())
            .collect()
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
        let mut tiles = if src.kind == SourceKind::Raster && self.projected.is_none() && margin > 0.0 {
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
        let id = t.canonical;
        let cached = |id: &TileId| src.tiles.get(id).is_some_and(Option::is_some);
        let parent = (min_z..id.z).rev().map(|z| id.parent_at(z)).find(cached);
        let mut add = |tile: RenderTile, data| {
            if tile.canonical != data {
                stamp(&mut src.slice_last_used.borrow_mut(), (data, tile.canonical), self.clock);
            }
            draw.insert((tile, data));
        };
        // A fast zoom out can outrun multiple requests. With no parent to
        // fill gaps, use GL JS TileManager's best resident generation (up
        // to three levels). Never draw nested copies of unclipped features.
        if parent.is_none() && src.kind == SourceKind::Vector {
            let mut generations = [Vec::new(), Vec::new(), Vec::new()];
            for (&child, data) in &src.tiles {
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
        let mut last_used = src.last_used.borrow_mut();
        let Data::Tiled(tj) = &src.data else {
            let covering = self.covering(src);
            if matches!(src.data, Data::GeoJson { .. }) {
                for t in &covering {
                    stamp(&mut last_used, t.canonical, self.clock);
                }
            }
            return (covering.into_iter().map(|t| (t, t.canonical)).collect(), fetch);
        };
        let sparse = src.kind == SourceKind::Vector && tj.sparse;
        for t in self.covering(src) {
            let requested = Self::data_tile(tj, t.canonical);
            // TileManager.maxUnderzooming. Sparse vectors search from the
            // actual request, rasters from the ideal display tile.
            let start_z = if sparse { requested.z } else { t.overscaled_z };
            let min_z = start_z.saturating_sub(10).max(tj.minzoom);
            let mut id = requested;
            loop {
                match src.tiles.get(&id) {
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
                            stamp(&mut src.slice_last_used.borrow_mut(), (id, canonical), self.clock);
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
    pub fn set_glyph_cache(&mut self, cache: &GlyphCache) {
        self.glyphs.set_cache(cache.clone());
    }

    /// Take sprite sheets from `cache`, and add those decoded here to it. Call this before the first
    /// [`needs`](Self::needs).
    pub fn set_sprite_cache(&mut self, cache: &SpriteCache) {
        self.sprites.set_cache(Some(cache.clone()));
    }

    /// Supply glyph PBFs by font stack and code points (`glyph_needs` / `provide_glyphs`) instead
    /// of range URLs through `needs` / `provide`.
    pub fn set_external_glyphs(&mut self, enabled: bool) {
        if self.glyphs.external() != enabled {
            self.glyphs.set_external(enabled);
            self.glyph_source_changed();
        }
    }

    /// Let the host draw ideographs, kana and Hangul with the device's fonts, as GL JS does by default
    /// (`local_glyph_needs` / `provide_local_glyphs`), instead of listing them for download.
    pub fn set_local_ideographs(&mut self, enabled: bool) {
        if self.glyphs.local_ideographs() != enabled {
            self.glyphs.set_local_ideographs(enabled);
            self.glyph_source_changed();
        }
    }

    /// Missing ideographs by font stack that the host should draw. Empty unless
    /// `set_local_ideographs(true)`. May grow as tiles arrive, like `needs`.
    pub fn local_glyph_needs(&self) -> Vec<(String, Vec<u32>)> {
        if !self.glyphs.local_ideographs()
            || !self.glyphs.enabled()
            || self.export.is_some()
            || self.active_warp().is_some_and(|w| w.is_empty())
        {
            return vec![];
        }
        self.ensure_glyph_plan();
        self.glyphs.local_requests(&self.glyph_plan.borrow().as_ref().unwrap().dependencies)
    }

    /// Hand over ideographs of `font` drawn by the host.
    pub fn provide_local_glyphs(&mut self, font: &str, glyphs: &[LocalGlyph]) {
        self.glyphs_arrived();
        self.glyphs.provide_local(font, glyphs);
    }

    /// Resources still required before `render` can run. May grow after `provide`
    /// (tiles → glyph ranges → ...), so call it again after every round of `provide`.
    pub fn needs(&self) -> Vec<Resource> {
        self.frame_needs().resources
    }

    /// Like `needs`, plus outstanding URLs that may fill a gap at another zoom.
    /// The host keeps listening for these without requesting them again.
    #[doc(hidden)]
    pub fn progressive_needs(&self) -> (Vec<Resource>, Vec<String>) {
        let needs = self.needs();
        let requested = self.requested.borrow();
        // frame_needs emits sorted URLs. Direct requests already get a listener.
        let mut previous =
            requested.iter().filter(|(url, _)| needs.binary_search_by(|n| n.url.cmp(url)).is_err()).peekable();
        if needs.is_empty() || previous.peek().is_none() {
            return (needs, Vec::new());
        }

        // Resolve URLs through the same canonical targets as provide(). One URL
        // may serve several tiles, including tiles from different sources.
        let mut gaps = HashMap::<(&str, bool), Vec<TileId>>::default();
        for resource in &needs {
            if let Some(targets) = requested.get(&resource.url) {
                for (id, tile, dense) in targets {
                    gaps.entry((id.as_str(), *dense)).or_default().push(*tile);
                }
            }
        }
        let overlaps = |id: &str, tile: TileId, dense: bool| {
            gaps.get(&(id, dense)).is_some_and(|tiles| {
                tiles.iter().any(|gap| {
                    let z = gap.z.min(tile.z);
                    gap.parent_at(z) == tile.parent_at(z)
                })
            })
        };
        let mut previews = Vec::new();
        for (url, targets) in previous {
            if targets.iter().any(|(id, tile, dense)| overlaps(id, *tile, *dense)) {
                previews.push(url.clone());
            }
        }
        (needs, previews)
    }

    /// Missing glyph code points grouped by font stack when external glyph loading is enabled
    /// (`set_external_glyphs(true)`).
    pub fn glyph_needs(&self) -> Vec<(String, Vec<u32>)> {
        if !self.glyphs.external()
            || !self.uses_glyphs()
            || self.export.is_some()
            || self.active_warp().is_some_and(|w| w.is_empty())
        {
            return vec![];
        }
        self.ensure_glyph_plan();
        let mut ignored = BTreeSet::new();
        self.glyphs.requests_by_font(&self.glyph_plan.borrow().as_ref().unwrap().dependencies, &mut ignored)
    }

    /// Whether sources of visible symbol layers are still loading, so that more characters may follow.
    pub fn labels_pending(&self) -> bool {
        if self.active_warp().is_some_and(|w| w.is_empty()) {
            return false;
        }
        let ctx = self.eval_context(self.transform.zoom);
        self.style.symbols.iter().any(|&(index, _)| {
            let layer = &self.style.layers[index];
            !layer.is_hidden(&ctx)
                && layer.source().and_then(|id| self.sources.get(id)).is_some_and(|src| match &src.data {
                    Data::Pending(..) => true,
                    Data::Tiled(tj) => !tj.tiles.is_empty() && !self.resolve(src).1.is_empty(),
                    _ => false,
                })
        })
    }

    /// Hand over fetched glyph PBF bytes for `font` covering `codepoints` (which may span
    /// multiple 256-codepoint ranges). `None` means the fetch failed.
    pub fn provide_glyphs(&mut self, font: &str, codepoints: &[u32], bytes: Option<&[u8]>) {
        self.glyphs_arrived();
        self.glyphs.provide_codepoints(font, codepoints, bytes);
    }

    /// Mark every downloaded tile, image and source document as out of date. Renders keep using
    /// them, so nothing disappears. `stale()` lists those to download again, and `provide()`
    /// replaces them. Sprites and glyphs do not expire.
    pub fn expire(&mut self) {
        for src in self.sources.values_mut() {
            src.stale = match &src.data {
                Data::Pending(..) => false,
                Data::Image { url, texture, .. } => !url.is_empty() && texture.is_some(),
                _ => src.origin.is_some(),
            };
            src.expire_tiles();
        }
    }

    /// Expired resources the current view uses. Unlike those of `needs()`, a render does not wait
    /// for them. Tiles follow once their source document is up to date.
    pub fn stale(&self) -> Vec<Resource> {
        let mut out = BTreeSet::new();
        if self.export.is_some() || self.active_warp().is_some_and(|w| w.is_empty()) {
            return vec![];
        }
        for id in self.used_sources() {
            let Some(src) = self.sources.get(id) else { continue };
            if src.stale {
                match (&src.data, &src.origin) {
                    (Data::Image { url, .. }, _) | (_, Some((url, _))) => out.insert(url.clone()),
                    _ => false,
                };
                continue;
            }
            let Data::Tiled(tj) = &src.data else { continue };
            if src.stale_tiles.is_empty() || tj.tiles.is_empty() {
                continue;
            }
            // Also include tiles known to be missing, up to the ancestor drawn instead.
            let mut used: BTreeSet<_> = self.resolve(src).0.into_iter().map(|(_, id)| id).collect();
            for t in self.covering(src) {
                let mut id = Self::data_tile(tj, t.canonical);
                while let Some(None) = src.tiles.get(&id) {
                    used.insert(id);
                    if id.z <= tj.minzoom {
                        break;
                    }
                    id = id.parent_at(id.z - 1);
                }
            }
            for t in used {
                if src.stale_tiles.contains(&t) && src.tiles.contains_key(&t) {
                    out.insert(self.request_tile(id, tj, t));
                }
            }
        }
        out.into_iter().map(|url| Resource { url }).collect()
    }

    /// The URL of a tile, recorded for `provide()`.
    fn request_tile(&self, id: &str, tj: &TileJson, t: TileId) -> String {
        let hidpi = tj.uses_ratio && self.view.pixel_ratio > 1.0;
        let url = tile::tile_url(&tj.tiles, t, tj.tms, hidpi);
        let mut requested = self.requested.borrow_mut();
        let targets = requested.entry(url.clone()).or_default();
        if !targets.iter().any(|(s, u, dense)| s == id && *u == t && *dense == hidpi) {
            targets.push((id.to_string(), t, hidpi));
        }
        url
    }

    // Slicing a cached parent or decoding a fresh tile can fragment the
    // space released by the previous RGBA image. Claim it first, without
    // clearing it until we know the background.
    fn reserve_output(&self) {
        const MAX_BYTES: usize = 16 * 1024 * 1024; // At most 16 MiB while waiting for resources.
        let Some(space) = &self.output_space else { return };
        if self.export.is_some() {
            return;
        }
        #[cfg(any(target_arch = "wasm32", test))]
        if LIVE_RENDERERS.get() > 1 {
            return;
        }
        space.get_or_init(|| {
            let pixels = |css: u32| (css as f64 * self.view.pixel_ratio).round() as usize;
            let len = match self.active_warp() {
                Some(warp) => (warp.size[0] - 2 * warp.margin).saturating_mul(warp.size[1] - 2 * warp.margin),
                None => pixels(self.view.width).saturating_mul(pixels(self.view.height)),
            };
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

    // The flag means only glyph ranges are outstanding. Check before
    // merging URLs so a sprite/tile URL alias cannot hide a dependency.
    fn frame_needs(&self) -> FrameNeeds {
        if self.active_warp().is_some_and(|w| w.is_empty()) {
            return FrameNeeds::default();
        }
        if !self.keep_buckets {
            self.reserve_output();
        }
        let mut out: BTreeSet<String> = match self.export {
            Some(_) => BTreeSet::new(),
            None => self.sprites.needs().into_iter().collect(),
        };
        for id in self.used_sources() {
            let Some(src) = self.sources.get(id) else { continue };
            match &src.data {
                Data::Pending(url, _) => {
                    out.insert(url.clone());
                }
                Data::Tiled(tj) if !tj.tiles.is_empty() => {
                    for t in self.resolve(src).1 {
                        out.insert(self.request_tile(id, tj, t));
                    }
                }
                Data::Image { url, texture: None, .. } if !url.is_empty() => {
                    out.insert(url.clone());
                }
                _ => {}
            }
        }
        let only_fonts = out.is_empty();
        // Wait for source data on a cached grid, then claim the previous
        // image's space before glyph planning slices a parent and splits it.
        if self.keep_buckets && only_fonts {
            self.reserve_output();
        }
        if self.export.is_none() && self.glyphs.external() {
            let mut glyphs = self.collect_glyph_needs_by_font(&mut out);
            glyphs.extend(self.local_glyph_needs());
            let glyph_only = only_fonts && (!out.is_empty() || !glyphs.is_empty());
            return FrameNeeds { resources: out.into_iter().map(|url| Resource { url }).collect(), glyphs, glyph_only };
        }
        let glyphs = if self.export.is_some() { vec![] } else { self.collect_glyph_needs(&mut out) };
        let local = self.local_glyph_needs();
        let glyph_only = only_fonts && (!out.is_empty() || !glyphs.is_empty() || !local.is_empty());
        out.extend(glyphs.iter().map(|(url, _)| url.clone()));
        let mut glyph_urls = self.glyph_urls.borrow_mut();
        for (url, (key, cps)) in glyphs {
            glyph_urls.entry(url).or_insert_with(|| (key, BTreeSet::new())).1.extend(cps);
        }
        FrameNeeds { resources: out.into_iter().map(|url| Resource { url }).collect(), glyphs: local, glyph_only }
    }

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
        ctx.with_state(self.global_state.as_ref(), Some(&self.feature_states))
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

    fn uses_glyphs(&self) -> bool {
        #[cfg(feature = "scene-capture")]
        if self.active_cells().is_some() {
            return false;
        }
        self.glyphs.enabled()
    }

    /// Glyph ranges still to fetch for the text of the loaded tiles. Text is only known once
    /// its tiles are decoded, so this grows as tiles arrive.
    fn ensure_glyph_plan(&self) {
        if self.glyph_plan.borrow().is_some() {
            return;
        }
        let ctx = self.ctx();
        let mut plan = symbol::layout::GlyphPlan::default();
        let mut frame = FrameTiles::default();
        let no_mask = render::raster::Mask::empty();
        for &(index, _) in &self.style.symbols {
            let layer = &self.style.layers[index];
            if layer.is_hidden(&self.eval_context(self.transform.zoom)) {
                continue;
            }
            let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else { continue };
            for (rt, tl, buckets) in &frame.get(self, name, src).layers {
                let rt = *rt;
                let Some(l) = self.source_layer(src, layer, tl.as_ref()) else { continue };
                // Layout reads the tile zoom and immutable style/feature inputs. A complete
                // frame records which layer finished glyph lookup (including failed ranges).
                // Export can build a bucket without requesting glyphs, so a hit alone is insufficient.
                let key = self.symbol_key(layer, rt);
                // Vector export may reload tile data under the same tile ID.
                let reuse = !src.all_layers;
                #[cfg(test)]
                let reuse = reuse && !self.probe.recheck_labels;
                if reuse
                    && buckets
                        .borrow()
                        .get(&key)
                        .and_then(|b| b.downcast_ref::<symbol::layout::SymbolBucket>())
                        .is_some_and(|b| b.glyph_layer == Some(index))
                {
                    continue;
                }
                let tf = render::TileFeatures { tile: rt, mask: &no_mask, layer: l, buckets: None };
                if let Some(labels) = symbol::layout::glyph_dependencies(layer, &ctx, &tf, &mut plan.dependencies) {
                    #[cfg(test)]
                    self.probe.labels(self, layer, rt, buckets, labels.len());
                    plan.labels.insert((index, rt), labels);
                }
            }
        }
        *self.glyph_plan.borrow_mut() = Some(plan);
    }

    fn collect_glyph_needs(&self, urls: &mut BTreeSet<String>) -> Vec<(String, symbol::glyphs::RangeNeed)> {
        if !self.uses_glyphs() {
            return vec![];
        }
        self.ensure_glyph_plan();
        self.glyphs.requests(&self.glyph_plan.borrow().as_ref().unwrap().dependencies, urls)
    }

    fn collect_glyph_needs_by_font(&self, urls: &mut BTreeSet<String>) -> Vec<(String, Vec<u32>)> {
        if !self.uses_glyphs() {
            return vec![];
        }
        self.ensure_glyph_plan();
        self.glyphs.requests_by_font(&self.glyph_plan.borrow().as_ref().unwrap().dependencies, urls)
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
                    Data::GeoJson { index: g, .. } => Some(
                        src.vector_layers
                            .borrow_mut()
                            .entry((rt.canonical, rt.canonical, false))
                            .or_insert_with(|| {
                                let (layer, rows) = g.tile_with_rows(rt.canonical.z, rt.canonical.x, rt.canonical.y);
                                if let Some(rows) = rows {
                                    src.geojson_tile_rows.borrow_mut().insert(rt.canonical, rows);
                                } else {
                                    src.geojson_tile_rows.borrow_mut().remove(&rt.canonical);
                                }
                                VectorLayers::Ready(Arc::new(vec![layer]))
                            })
                            .clone(),
                    ),
                    Data::Tiled(tj) => match src.tiles.get(&data_id).cloned().flatten() {
                        Some(TileData::Vector(ls)) if data_id == rt.canonical => Some(VectorLayers::Ready(ls)),
                        Some(TileData::Vector(ls)) => {
                            let slice = || {
                                // Later views reuse this slice. Its canonical zoom is
                                // a lower bound on covering zoom, even when overscaling is clamped.
                                let offset = (512.0 / tj.tile_size).log2();
                                let keep = |l: &&mvt::Layer| {
                                    src.all_layers
                                        || !src
                                            .requirements
                                            .get(&l.name)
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
                            Some(src.vector_layers.borrow_mut().entry(key).or_insert_with(slice).clone())
                        }
                        _ => None,
                    },
                    _ => None,
                };
                let buckets =
                    Rc::clone(src.buckets.borrow_mut().entry((data_id, rt.canonical, rt.overscaled_z)).or_default());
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

    /// Hand over the fetched bytes of `url` in order, in parts that add up to
    /// `total` bytes. The call that completes them has the effect of
    /// [`provide`](Self::provide) with all bytes. A declared font file
    /// (`font-faces`) decodes as its parts arrive, so its whole file is never
    /// held when the WOFF2 tables are untransformed, as in CFF fonts. A URL that
    /// is a pending font is treated only as a font. Other resources are
    /// collected first. Parts beyond `total` fail the resource. Until the
    /// last part, `needs()` still lists the URL. End an interrupted transfer
    /// with `provide(url, None)` or replace it with the full response.
    pub fn provide_part(&mut self, url: &str, part: &[u8], total: usize) {
        let partial = self.parts.entry(url.to_owned()).or_insert_with(|| Partial {
            received: 0,
            #[cfg(feature = "font-faces")]
            bytes: (!self.glyphs.pending_font(url)).then(|| Vec::with_capacity(total.min(1 << 26))),
            #[cfg(not(feature = "font-faces"))]
            bytes: Some(Vec::with_capacity(total.min(1 << 26))),
        });
        partial.received = partial.received.saturating_add(part.len());
        if partial.received > total {
            self.parts.remove(url);
            self.provide(url, None);
            return;
        }
        let last = partial.received == total;
        match &mut partial.bytes {
            Some(bytes) => bytes.extend_from_slice(part),
            #[cfg(feature = "font-faces")]
            None => {
                self.glyphs.provide_font_part(url, part, last);
                if last {
                    self.parts.remove(url);
                    self.invalidate_frame();
                }
                return;
            }
            #[cfg(not(feature = "font-faces"))]
            None => {}
        }
        if last && let Some(Partial { bytes: Some(bytes), .. }) = self.parts.remove(url) {
            self.provide(url, Some(&bytes));
        }
    }

    /// Hand over fetched bytes for `url` (as returned by `needs()`). `None` means the host could
    /// not fetch it (e.g. 404). Raster and sparse vector sources try an ancestor.
    /// Other vector tiles are empty. Missing glyph ranges leave their glyphs unavailable.
    pub fn provide(&mut self, url: &str, bytes: Option<&[u8]>) {
        self.provide_resource(url, bytes, None);
    }

    /// Whether [`Renderer::provide_decoded`] would use pixels for `url`: a requested raster tile or
    /// image source. Sprites are always decoded from their bytes.
    pub fn wants_pixels(&self, url: &str) -> bool {
        self.requested.borrow().get(url).is_some_and(|targets| {
            targets.iter().any(|(id, _, _)| self.sources.get(id).is_some_and(|src| src.kind == SourceKind::Raster))
        }) || self.sources.values().any(|src| {
            matches!(&src.data, Data::Image { url: u, texture, .. } if u == url && (texture.is_none() || src.stale))
        })
    }

    /// Whether [`Renderer::provide_decoded`] would use host-decoded pixels for a requested
    /// elevation (`raster-dem`) tile at `url`. Only simple lossless WebP (`VP8L`) bytes accept
    /// host pixels, to preserve exact elevation channel bits.
    pub fn wants_dem_pixels(&self, url: &str) -> bool {
        self.requested.borrow().get(url).is_some_and(|targets| {
            targets.iter().any(|(id, _, _)| self.sources.get(id).is_some_and(|src| src.kind == SourceKind::RasterDem))
        })
    }

    /// Like [`Renderer::provide`], with `bytes` already decoded by the host to `w`×`h` straight RGBA8.
    /// Raster tiles, image sources, and simple lossless WebP (`VP8L`) elevation tiles take the
    /// pixels. Anything else the URL serves, and pixels of the wrong length, fall back to `bytes`.
    pub fn provide_decoded(&mut self, url: &str, bytes: &[u8], w: usize, h: usize, rgba: &[u8]) {
        self.provide_resource(url, Some(bytes), image::Decoded::new(w, h, rgba));
    }

    fn provide_resource(&mut self, url: &str, bytes: Option<&[u8]>, pixels: Option<image::Decoded<'_>>) {
        // A complete response (including a failed download) supersedes the
        // prefix. A later request for the same URL starts at byte zero.
        self.parts.remove(url);
        // A range can change metrics and collision outcomes. Drop the
        // placement before decoding, but keep an eligible preview background.
        let glyph_key = self.glyph_urls.get_mut().remove(url);
        if glyph_key.is_some() {
            self.glyphs_arrived();
        } else {
            self.invalidate_frame();
        }
        let mut changed = self.sprites.provide(url, bytes);
        // Why `bytes` cannot be used. A missing resource is not a failure.
        let failures = &mut self.failures;
        let mut fail = |kind, reason: &str| {
            if let Some(bytes) = bytes {
                failures.add(url, kind, reason, bytes);
            }
        };
        if self.sprites.take_unreadable() {
            fail("sprite", "it is not a valid index or image");
        }
        // Glyph ranges are recognized from the last `needs()` (evaluating text is costly).
        #[cfg(feature = "font-faces")]
        self.glyphs.provide_font(url, bytes);
        if let Some((key, wanted)) = glyph_key {
            self.glyphs.provide(key, &wanted, bytes);
            if bytes.is_some_and(|b| !symbol::glyphs::is_complete(b)) {
                fail("glyphs", "it is not a valid or complete glyph file");
            }
        }
        let requested = self.requested.get_mut().remove(url).unwrap_or_default();
        for (id, src) in self.sources.iter_mut() {
            if src.stale
                && let Some((_, config)) = src.origin.as_ref().filter(|(u, _)| u == url)
            {
                let (next, problem) = config.load(bytes, self.style.script_check(), &mut src.attribution);
                if let Some(problem) = problem {
                    fail(config.kind(), problem);
                }
                src.refresh(next);
                changed = true;
                continue;
            }
            match &mut src.data {
                Data::Pending(u, config) if u == url => {
                    changed = true;
                    let (data, problem) = config.load(bytes, self.style.script_check(), &mut src.attribution);
                    if let Some(problem) = problem {
                        fail(config.kind(), problem);
                    }
                    src.data = data;
                }
                Data::Tiled(tj) => {
                    let (uses_ratio, sparse, encoding) = (tj.uses_ratio, tj.sparse, tj.encoding);
                    for &(_, t, hidpi) in requested.iter().filter(|(s, _, _)| s == id) {
                        // Concurrent renders can switch density while the host fetches this URL.
                        let use_other = hidpi != (self.view.pixel_ratio > 1.0) && uses_ratio;
                        if src.stale_tiles.remove(&t) {
                            // Drop what was built from the expired tile, in either density.
                            if use_other { &mut src.tiles } else { &mut src.other_density }.remove(&t);
                            src.invalidate_tile_derived(t);
                        } else if (if use_other { &src.other_density } else { &src.tiles }).contains_key(&t) {
                            continue;
                        }
                        changed = true;
                        // A missing non-sparse vector tile is empty. A missing raster
                        // tile lets a parent show through, while an empty raster response
                        // (HTTP 204) is a transparent tile.
                        // A DEM tile that fails to decode also lets a parent show through.
                        let raster = src.kind.is_raster();
                        let decoded = match (src.kind, bytes) {
                            (_, Some([])) if raster => Some(TileData::Raster(Rc::new(image::Texture::new(
                                &image::Image { w: 1, h: 1, data: vec![0; 4] },
                                true,
                            )))),
                            (SourceKind::Raster, Some(b)) => pixels
                                .map(|p| image::Texture::from_decoded(p, true))
                                .or_else(|| image::Texture::decode_tile(b))
                                .map(|t| TileData::Raster(Rc::new(t))),
                            (SourceKind::RasterDem, Some(b)) => pixels
                                .filter(|_| is_simple_lossless_webp(b))
                                .and_then(|p| render::dem::Dem::from_decoded(p, encoding.as_str(), src.dem_factors))
                                .or_else(|| {
                                    image::Image::decode(b)
                                        .and_then(|i| render::dem::Dem::new(&i, encoding.as_str(), src.dem_factors))
                                })
                                .map(|d| TileData::Dem(Rc::new(d))),
                            (SourceKind::Vector, None) if sparse => None,
                            _ if raster => None,
                            _ => {
                                let used = |name: &str| {
                                    if src.all_layers {
                                        Some(&PropertyKeys::All)
                                    } else {
                                        src.requirements.get(name).map(|req| &req.keys)
                                    }
                                };
                                let layers = bytes.map(|b| mvt::decode_selected(b, used));
                                if let Some(None) = layers {
                                    fail("vector", "it is not a valid vector tile");
                                }
                                Some(TileData::Vector(Arc::new(layers.flatten().unwrap_or_default())))
                            }
                        };
                        if raster && decoded.is_none() {
                            let kind = if src.kind == SourceKind::RasterDem { "raster-dem" } else { "raster" };
                            fail(kind, "it is not a valid or supported image");
                        }
                        (if use_other { &mut src.other_density } else { &mut src.tiles }).insert(t, decoded);
                        stamp(src.last_used.get_mut(), t, self.clock);
                    }
                }
                Data::Image { url: u, texture, .. } if u == url && (texture.is_none() || src.stale) => {
                    changed = true;
                    src.stale = false;
                    // Image sources are uploaded without mipmaps.
                    let decode = |b| image::Image::decode(b).map(|i| image::Texture::new(&i, false));
                    let next = pixels.map(|p| image::Texture::from_decoded(p, false)).or_else(|| decode(bytes?));
                    if next.is_none() {
                        fail("image", "it is not a valid or supported image");
                    }
                    *texture = Some(next.map(Rc::new));
                }
                _ => {}
            }
        }
        // A URL can also satisfy a tile or sprite request. In that case
        // the background must be dropped even if it was a glyph URL.
        if changed {
            self.invalidate_frame();
            *self.glyph_plan.get_mut() = None;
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
        self.fades = None;
        self.raster_fades = None;
        self.step_paint_transitions(None);
        self.render_inner(Some(oldest), None, None, None)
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
        self.render_frame_with_clocks(oldest, time.filter(|t| t.is_finite()), None)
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
        let now_ms = now_ms.filter(|t| t.is_finite());
        let symbol_time = now_ms
            .filter(|_| symbol_fade_duration.is_finite() && symbol_fade_duration > 0.0)
            .map(|t| t / symbol_fade_duration)
            .filter(|t| t.is_finite());
        self.render_frame_with_clocks(oldest, symbol_time, now_ms)
    }

    fn render_frame_with_clocks(
        &mut self,
        oldest: u64,
        symbol_time: Option<f64>,
        now_ms: Option<f64>,
    ) -> Result<(FrameOutput, bool), Error> {
        if self.tiled() {
            return self.render_output(oldest).map(|rgba| (rgba, false));
        }
        let pending = self.frame_needs();
        let glyph_only = pending.glyph_only;
        self.preview = !pending.is_empty();
        self.glyph_preview = glyph_only;
        let glyph_wait =
            glyph_only
                && self.keep_buckets
                && !self.glyphs.has_faces()
                && !self.style.layers.iter().any(|l| {
                    l.layer_type() == &LayerType::Raster && !l.is_hidden(&self.eval_context(self.transform.zoom))
                });
        if self.preview && !(glyph_wait && self.fades.as_ref().is_some_and(|f| f.waiting_for_glyphs)) {
            // A new tile can introduce labels while all geometry is already
            // available. Only the pixels below those labels remain valid.
            let pan = self.pan_background.take();
            self.invalidate_frame();
            if glyph_wait && self.transform.pan.is_some() {
                self.pan_background = pan.filter(|base| !base.pixels.is_empty());
            }
        }
        self.step_paint_transitions(now_ms);
        let paint_pending = now_ms.is_some() && !self.paint_transitions.is_empty();
        // A retained draw can skip placement and raster tile selection entirely.
        // Run both on the first frame of a new clock to seed the next zoom's fade.
        if (symbol_time.is_some() && self.fades.is_none()) || (now_ms.is_some() && self.raster_fades.is_none()) {
            self.retained_frame = None;
        }
        let mut fades = self.fades.take();
        let animation = symbol_time.map(|t| (fades.get_or_insert_with(Default::default).as_mut(), t));
        let mut raster_fades = self.raster_fades.take();
        // The new cover alone doesn't include departing rasters. As with
        // previews, let the draw stamp the tiles it still uses before eviction.
        let defer_eviction =
            self.preview || (now_ms.is_some() && raster_fades.as_ref().is_some_and(|rf| !rf.rendered.is_empty()));
        let raster_animation = now_ms.map(|t| (raster_fades.get_or_insert_with(Default::default).as_mut(), t));
        let result = self.render_inner((!defer_eviction).then_some(oldest), animation, raster_animation, None);
        let raster_pending = now_ms.is_some() && raster_fades.as_ref().is_some_and(|rf| rf.pending);
        if let Some(f) = &mut fades {
            if glyph_wait && !raster_pending && !paint_pending && result.is_ok() {
                // Wait for a second preview at this camera before copying pixels.
                f.waiting_for_glyphs = true;
            } else if f.pending && !self.preview && !raster_pending && !paint_pending && result.is_ok() {
                f.waiting_for_glyphs = false;
                f.stationary = true;
            } else {
                f.invalidate_frame();
            }
        }
        if defer_eviction {
            self.preview = false;
            self.glyph_preview = false;
            self.evict(oldest.min(self.clock));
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
        result.map(|rgba| (rgba, self.fades.as_ref().is_some_and(|f| f.pending) || raster_pending || paint_pending))
    }

    fn render_inner(
        &mut self,
        evict_before: Option<u64>,
        mut animation: Option<(&mut symbol::fade::Fades, f64)>,
        mut raster_animation: Option<(&mut RasterFades, f64)>,
        prepare: Option<(usize, OutputReservation)>,
    ) -> Result<FrameOutput, Error> {
        let prefix = self.prepared_base.take().filter(|base| {
            base.ticket == self.clock
                && prepare.is_none()
                && animation.is_none()
                && raster_animation.is_none()
                && !self.queries_enabled
        });
        if prepare.is_none() {
            self.glyphs.settle();
        }
        if let Some((rf, _)) = &mut raster_animation {
            rf.pending = false;
        }
        let mut pan = self.pan_background.take().filter(|base| {
            base.pending.is_some()
                && (!self.preview || self.glyph_preview)
                && prepare.is_none()
                && prefix.is_none()
                && (animation.is_some() || raster_animation.is_some())
        });
        let space = self.output_space.take().and_then(std::cell::OnceCell::into_inner);
        let mut index = self.queries_enabled.then(|| Box::new(FeatureIndex::new(self.screen_camera())));
        #[cfg(feature = "scene-capture")]
        let mut scene: Option<Scene> = None;
        if let Some(w) = self.active_warp().filter(|w| w.is_empty()) {
            if let Some((fades, _)) = animation {
                *fades = Default::default();
            }
            let len = (w.size[0] - 2 * w.margin) * (w.size[1] - 2 * w.margin) * 4;
            self.store_feature_index(index);
            #[cfg(feature = "scene-capture")]
            {
                self.captured_scene = None;
            }
            return Ok(FrameOutput::Owned(vec![0; len]));
        }
        if let Some(oldest) = evict_before {
            self.evict(oldest);
        }
        let visible_ctx = self.eval_context(self.transform.zoom);
        let mut visible: Vec<bool> = self.style.layers.iter().map(|l| !l.is_hidden(&visible_ctx)).collect();
        let retained = self.retained_frame.take();
        let view = draw_view::DrawView::new(self, &visible);
        let [w, h] = view.size;
        let settled_animations = !animation.as_ref().is_some_and(|(f, _)| f.pending) && self.can_retain_transitions();
        // Check the view and visible layers once. Placement and drawing can still
        // start fades, so only a settled result may become the next retained frame.
        let can_retain = prepare.is_none() && settled_animations && self.dirty_region_eligible(w, h);
        if let Some(mut rf) = retained
            && can_retain
            && prefix.is_none()
            && self.prepare_redraw(&mut rf, w, h, index.is_some(), animation.is_some())
        {
            return Ok(self.render_dirty_regions(rf, &visible, raster_animation, index));
        }
        let t = view.camera.as_ref();
        let draw_warp = view.warp.as_deref();
        let mercator_drawn = draw_warp.is_none()
            || self.style.layers.iter().zip(&visible).any(|(layer, visible)| *visible && !self.draws_directly(layer));
        #[cfg(feature = "scene-capture")]
        let capturing_scene = self.scene_capture;
        #[cfg(not(feature = "scene-capture"))]
        let capturing_scene = false;
        let ctx = self.ctx_for(t);
        let out_transform = view.warp.as_ref().map(|w| t.reprojected(Rc::clone(w)));
        let out_ctx = out_transform.as_ref().map(|ot| self.ctx_for(ot));
        let out_ctx = out_ctx.as_ref().unwrap_or(&ctx);
        let clear = self.frame_clear(&visible, out_ctx, view.output_size());
        let mut frame = FrameTiles::default();
        if let Some(base) = &mut pan
            && let Some(scroll) = base.pending.take()
            && !base.pixels.is_empty()
        {
            debug_assert_eq!(base.pixels.len(), w * h);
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
        }
        // Both kinds of background contain premultiplied pixels just before
        // the first symbol. Placement and fades still run across the full view.
        let background = pan.as_ref().filter(|b| !b.pixels.is_empty()).map(|b| (b.stop, &b.pixels)).or_else(|| {
            animation
                .as_ref()
                .filter(|_| index.is_none() && !capturing_scene)
                .and_then(|(f, _)| f.background.as_ref())
                .map(|(i, px)| (*i, px))
        });
        let start = prefix.as_ref().map_or_else(|| background.map_or(0, |(i, _)| i), |base| base.next_layer);
        let (mut target, mut out) =
            view.targets(mercator_drawn, prefix, background.map(|(_, px)| px.as_slice()), space, clear);
        #[cfg(feature = "scene-capture")]
        if self.scene_capture {
            let (sw, sh) = out.as_ref().map_or((target.w, target.h), |o| (o.w, o.h));
            scene = Some(Scene::new(sw, sh));
        }
        let full_target = can_retain && target.px.len() == w * h;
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
        let mut save = None;
        if let Some((fades, time)) = &mut animation {
            // Keep the unfaded placement until a resource or the camera
            // changes. Fades::update still runs every frame.
            if (fades.stationary || (self.glyph_preview && fades.waiting_for_glyphs)) && fades.placed.is_none() {
                fades.placed = Some(placed.clone());
            }
            fades.update(*time, out_ctx.transform.zoom, &self.style, &mut placed);
            // A direct Globe has no intermediate picture to restore. Other
            // warps and heatmaps can require extra compositing state.
            // Limit the saved premultiplied output to 16 MiB.
            if ((fades.stationary && fades.pending) || (self.glyph_preview && fades.waiting_for_glyphs))
                && start == 0
                && index.is_none()
                && !capturing_scene
                && draw_warp.is_none_or(|w| w.is_globe() && !mercator_drawn)
                && out.as_ref().unwrap_or(&target).px.len() <= 4 * 1024 * 1024
                && !self.style.layers.iter().any(|l| l.layer_type() == &LayerType::Heatmap)
            {
                save = Some(&mut fades.background);
            }
            for &(index, group) in &self.style.symbols {
                visible[index] |= placed.leaders[group].is_some();
            }
        }
        // Heatmaps drawn so far: MapLibre draws them without depth test, so they stay on top of
        // the opaque-pass pixels (opaque backgrounds and fill interiors) of layers above them.
        let mut heatmaps: Vec<Vec<render::raster::Rgba>> = Vec::new();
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
        let mut warped_pending = false;
        let last_bucket_use = self.last_bucket_use(&visible);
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
                    self.prepared_base = Some(Box::new(PreparedBase {
                        ticket: self.clock,
                        next_layer: i,
                        pixels: target.px,
                        _reservation: reservation,
                    }));
                    return Ok(FrameOutput::Owned(Vec::new()));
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
                if warped_pending {
                    wp.composite(&mut target, t, o);
                    warped_pending = false;
                }
                if !heatmaps.is_empty() {
                    render::heatmap::reapply(o, &heatmaps);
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
                *slot = Some((i, out.as_ref().unwrap_or(&target).px.clone()));
            }
            if !visible[i] {
                continue;
            }
            let direct = draw_warp.is_some() && self.draws_directly(layer);
            // A skipped raster must not split a pending Mercator picture or allocate a blend target.
            let raster = if layer.layer_type() == &LayerType::Raster {
                let Some(src) = layer.source().and_then(|s| self.sources.get(s)) else { continue };
                let Some(params) = render::raster_layer::RasterParams::new(layer, &ctx) else { continue };
                Some((src, params, self.layer_blend(layer)))
            } else {
                None
            };
            #[cfg(feature = "scene-capture")]
            if let (Some(scene), Some((src, ..))) = (scene.as_mut(), &raster)
                && self.has_raster(src)
            {
                scene.require_raster(i);
            }
            let blended_raster = draw_warp.is_some()
                && raster.as_ref().is_some_and(|(_, _, blend)| *blend != render::raster::LayerBlend::Normal);
            if let (Some(wp), Some(o), true) = (draw_warp, &mut out, (direct || blended_raster) && warped_pending) {
                wp.composite(&mut target, t, o);
                warped_pending = false;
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
            if !heatmaps.is_empty() {
                render::heatmap::reapply(main, &heatmaps);
                main.opaque = render::raster::BitSet::zeroed(lw * lh);
            }
            if layer.layer_type() == &LayerType::Background {
                #[cfg(feature = "scene-capture")]
                if let Some(scene) = scene.as_mut() {
                    let tile = render::dummy_tile();
                    let opacity = render::num(&lctx.paint(
                        layer,
                        crate::expression::style::Paint::BackgroundOpacity,
                        None,
                        &tile,
                    ));
                    if opacity > 0.0
                        && !layer.paint_properties().is_set(crate::expression::style::Paint::BackgroundPattern)
                    {
                        let c = render::color(
                            &lctx.paint(layer, crate::expression::style::Paint::BackgroundColor, None, &tile),
                            opacity,
                        );
                        scene.push_background(scene::rgba8(c));
                    }
                }
                let _drawn = opaque_drawn[i] || render::draw_background(main, layer, lctx, render::Pass::All);
                #[cfg(feature = "scene-capture")]
                if _drawn
                    && layer.paint_properties().is_set(crate::expression::style::Paint::BackgroundPattern)
                    && let Some(scene) = scene.as_mut()
                {
                    scene.require_raster(i);
                }
                continue;
            }
            if layer.layer_type() == &LayerType::Symbol {
                if let Some(i) = placed.leaders[layer.layout_zoom_group_index()] {
                    symbol::draw::draw_symbol_layer(
                        main,
                        layer,
                        lctx,
                        placement_margin,
                        &placed.layers[i].1,
                        &placed.placements[i],
                        #[cfg(feature = "scene-capture")]
                        scene.as_mut(),
                    );
                    if let Some(debug) = placed.debug.get(i) {
                        symbol::draw::draw_collision_debug(main, lctx, debug);
                    }
                    if let Some(index) = index.as_deref_mut()
                        && let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s))
                    {
                        let resolved = frame.get(self, name, src);
                        self.index_symbols(index, layer, lctx, src, resolved, &placed, ((lw, lh), main.clip));
                    }
                }
                continue;
            }
            if layer.layer_type() == &LayerType::Hillshade || layer.layer_type() == &LayerType::ColorRelief {
                if let Some(src) = layer.source().and_then(|s| self.sources.get(s)) {
                    let drawn = if let Some(wp) = draw_warp {
                        self.draw_direct_dem_layer(main, wp, layer, lctx, src)
                    } else {
                        self.draw_dem_layer(main, layer, lctx, src, lw, lh)
                    };
                    #[cfg(not(feature = "scene-capture"))]
                    let _ = drawn;
                    #[cfg(feature = "scene-capture")]
                    if let Some(scene) = scene.as_mut() {
                        let hillshade = layer.layer_type() == &LayerType::Hillshade;
                        if hillshade
                            && (main.w, main.h) == (scene.width, scene.height)
                            && scene.items.iter().all(|item| {
                                matches!(
                                    item,
                                    SceneItem::Background { .. }
                                        | SceneItem::Fill { .. }
                                        | SceneItem::FillTriangles { .. }
                                )
                            })
                        {
                            // Keep a single shaded base below vector strokes and labels.
                            let pixels = main.px.iter().map(|&[r, g, b, _]| [r, g, b]).collect();
                            scene.items.push(SceneItem::Terrain { pixels });
                        } else if drawn
                            && (hillshade
                                || render::num(&lctx.paint(
                                    layer,
                                    crate::expression::style::Paint::ColorReliefOpacity,
                                    None,
                                    &render::dummy_tile(),
                                )) > 0.0)
                        {
                            scene.require_raster(i);
                        }
                    }
                }
                continue;
            }
            if let Some((src, params, blend)) = raster {
                let ra = raster_animation.as_mut().map(|(rf, ms)| (&mut **rf, *ms));
                let drawn = main.draw_blended(blend, |dst| self.draw_raster(dst, &params, lctx, src, i, ra));
                warped_pending |= draw_warp.is_some() && drawn;
                continue;
            }
            if !matches!(layer.layer_type(), LayerType::Fill | LayerType::Line | LayerType::Circle | LayerType::Heatmap)
            {
                continue;
            }
            let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else { continue };
            // `*-layer-opacity` and `*-layer-blend`: the layer is drawn offscreen, then composited.
            let layer_opacity = self.layer_opacity(layer).unwrap_or(1.0);
            let blend = self.layer_blend(layer);
            if layer_opacity == 0.0 {
                continue;
            }
            let clip = main.clip;
            let mut offscreen =
                (layer_opacity < 1.0 || blend != render::raster::LayerBlend::Normal).then(|| main.offscreen());
            // A per-feature alpha cannot represent group opacity on overlapping geometry.
            #[cfg(feature = "scene-capture")]
            let vector_scene = scene.as_mut().filter(|_| offscreen.is_none());
            let dest = offscreen.as_mut().unwrap_or(&mut *main);
            let resolved = frame.get(self, name, src);
            self.with_tiles(resolved, lctx, src, layer, (lw, lh, clip), |tiles| match layer.layer_type() {
                LayerType::Heatmap => {
                    let colors = render::heatmap::draw_heatmap(dest, layer, lctx, tiles);
                    render::heatmap::blend(dest, &colors, None);
                    #[cfg(feature = "scene-capture")]
                    if let Some(scene) = vector_scene
                        && colors.iter().any(|c| c[3] > 0.0)
                    {
                        scene.require_raster(i);
                    }
                    if !colors.is_empty() {
                        heatmaps.push(colors);
                    }
                }
                _ => self.draw_vector_layer(
                    dest,
                    layer,
                    lctx,
                    src,
                    tiles,
                    if opaque_drawn[i] { render::Pass::Translucent } else { render::Pass::All },
                    index.as_deref_mut(),
                    layer_max_pad.get_mut(i).map(render::PaintPadHint::Observe),
                    #[cfg(feature = "scene-capture")]
                    vector_scene,
                ),
            });
            if let Some(&(last, rounded)) = last_bucket_use.get(&(layer.source().unwrap_or(""), layer.bucket_id))
                && last == i
            {
                Self::release_buckets(src, layer, lctx, rounded);
            }
            if let Some(off) = &offscreen {
                #[cfg(feature = "scene-capture")]
                if let Some(scene) = scene.as_mut()
                    && off.px.iter().any(|p| p[3] > 0)
                {
                    scene.require_raster(i);
                }
                main.composite(off, layer_opacity as f32, blend);
            }
        }
        target.occ = Vec::new();
        target.cull = false;
        match (draw_warp, &mut out) {
            (Some(wp), Some(o)) => {
                if warped_pending {
                    wp.composite(&mut target, t, o);
                }
                render::heatmap::reapply(o, &heatmaps);
                if boundary_aa_before.is_some() && !boundary_aa_done {
                    wp.apply_boundary_aa(o);
                }
                self.draw_atmosphere(o, wp, t.zoom);
            }
            _ => render::heatmap::reapply(&mut target, &heatmaps),
        }
        let retain_after = full_target
            && RetainedFrame::fades_settled(animation.map(|(f, _)| &*f), raster_animation.map(|(rf, _)| &*rf));
        if let Some(idx) = &mut index {
            idx.finish();
        }
        let dems = if retain_after { ctx.take_dem_tiles() } else { Default::default() };
        let query_layers =
            retain_after.then(|| index.as_deref().map(|idx| idx.snapshot_layers(self.style.layers.len()))).flatten();
        let mut output = out.unwrap_or(target);
        let margin = view.margin;
        output.finish_clip(clear.is_some());
        let w = output.w;
        let rgba = if retain_after {
            debug_assert_eq!(margin, 0);
            let pixels = Rc::new(output.px);
            self.retained_frame =
                Some(RetainedFrame::settled(Rc::clone(&pixels), (w, h), placed, query_layers, layer_max_pad, dems));
            FrameOutput::Retained(pixels, None)
        } else {
            FrameOutput::Owned(crop(output.px.into_flattened(), w, margin))
        };
        self.pan_background = pan;
        self.last_frame_used_depth = used_depth;
        self.store_feature_index(index);
        #[cfg(feature = "scene-capture")]
        {
            self.captured_scene = scene;
        }
        Ok(rgba)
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
                            let layers = src
                                .vector_layers
                                .borrow_mut()
                                .entry((rt.canonical, rt.canonical, false))
                                .or_insert_with(|| {
                                    let (layer, rows) =
                                        g.tile_with_rows(rt.canonical.z, rt.canonical.x, rt.canonical.y);
                                    if let Some(rows) = rows {
                                        src.geojson_tile_rows.borrow_mut().insert(rt.canonical, rows);
                                    } else {
                                        src.geojson_tile_rows.borrow_mut().remove(&rt.canonical);
                                    }
                                    VectorLayers::Ready(Arc::new(vec![layer]))
                                })
                                .clone();
                            if let VectorLayers::Ready(layers) = layers {
                                tiles.push((rt.canonical, rt.overscaled_z, layers));
                            }
                        }
                    }
                }
                Data::Tiled(_) if src.kind == SourceKind::Vector => {
                    if !empty_warp && !src.tiles.is_empty() {
                        for (rt, data_id) in self.resolve(src).0 {
                            if !seen.insert(data_id) {
                                continue;
                            }
                            if let Some(Some(TileData::Vector(layers))) = src.tiles.get(&data_id) {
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

    /// Draws a tiled raster or an image straight into the projected picture. Returns whether the
    /// source is one of these, even if nothing was visible.
    #[allow(clippy::too_many_arguments)]
    fn draw_projected_raster(
        &self,
        target: &mut render::raster::Target,
        warp: &reproject::Warp,
        src: &Source,
        layer_index: usize,
        params: &render::raster_layer::RasterParams,
        blend: render::raster::LayerBlend,
        raster_animation: Option<(&mut RasterFades, f64)>,
    ) -> bool {
        use render::raster_layer::{draw_direct_image, draw_direct_tiled};
        match &src.data {
            Data::Tiled(_) => {
                let (resolved, fades) = self.resolve_raster(src, layer_index, params.fade_duration, raster_animation);
                let tiles: Vec<_> = resolved
                    .iter()
                    .filter_map(|(_, id)| match src.tiles.get(id) {
                        Some(Some(TileData::Raster(tex))) => Some((*id, tex.as_ref())),
                        _ => None,
                    })
                    .collect();
                target.draw_blended(blend, |dst| draw_direct_tiled(dst, warp, &tiles, params, &fades));
            }
            Data::Image { coordinates, texture: Some(Some(tex)), .. } => {
                let corners = coordinates.map(|c| [tile::mercator_x(c[0]), tile::mercator_y(c[1])]);
                let warp_params = image_warp(&corners);
                target.draw_blended(blend, |dst| draw_direct_image(dst, warp, corners, warp_params, tex, params));
            }
            _ => return false,
        }
        true
    }

    /// The sky and glow around a globe, including while a removed one fades out.
    fn draw_atmosphere(&self, target: &mut render::raster::Target, warp: &reproject::Warp, zoom: f64) {
        let Some(ActiveProjection::Globe { view, .. }) = &self.projected else { return };
        let current = self.style.atmosphere.as_ref();
        let Some(atmosphere) = current.or(self.paint_transitions.departing_atmosphere()) else { return };
        let mut env = expression::Environment::at_zoom(zoom);
        if let Some(state) = &self.global_state {
            env = env.with_global_state(state.clone());
        }
        atmosphere.draw(target, view, warp, &env, &self.paint_transitions, current.is_none(), self.keep_buckets);
    }

    /// Without `keep_buckets`: the last layer drawing each (source, layout group)'s buckets, and
    /// whether any of these layers rounds its corners.
    fn last_bucket_use(&self, visible: &[bool]) -> HashMap<(&str, usize), (usize, bool)> {
        let mut last: HashMap<(&str, usize), (usize, bool)> = HashMap::default();
        if self.keep_buckets {
            return last;
        }
        for (i, layer) in self.style.layers.iter().enumerate() {
            if visible[i]
                && matches!(layer.layer_type(), LayerType::Fill | LayerType::Line)
                && self.layer_opacity(layer) != Some(0.0)
                && let Some(src) = layer.source()
            {
                let entry = last.entry((src, layer.bucket_id)).or_default();
                entry.0 = i;
                entry.1 |= *layer.layer_type() == LayerType::Fill
                    && layer.paint_properties().is_set(expression::style::Paint::FillRoundedCornerDistance);
            }
        }
        last
    }

    /// Frees the buckets of a layout group once its last layer is drawn.
    fn release_buckets(src: &Source, layer: &style::Layer, ctx: &render::Ctx, rounded: bool) {
        use render::BucketKey;
        let key = BucketKey::geometry(layer, ctx);
        for buckets in src.buckets.borrow().values() {
            buckets.borrow_mut().retain(|k, _| match k {
                BucketKey::Globe { layout, .. } => *layout != layer.bucket_id,
                BucketKey::RoundedFill { layout, .. } if rounded => *layout != layer.bucket_id,
                _ => *k != key,
            });
        }
    }

    /// Adds the placed icons and labels of a layer to the query index.
    #[allow(clippy::too_many_arguments)]
    fn index_symbols(
        &self,
        index: &mut FeatureIndex,
        layer: &style::Layer,
        ctx: &render::Ctx,
        src: &Source,
        resolved: &ResolvedTiles,
        placed: &symbol::fade::Placed,
        (size, clip): ((usize, usize), [usize; 4]),
    ) {
        let Some(group) = placed.leaders[layer.layout_zoom_group_index()] else { return };
        let Some(boxes) = placed.queries.as_ref().and_then(|rows| rows.get(group)) else { return };
        let buckets = &placed.layers[group].1;
        index.begin_layer(layer, clip);
        index.symbols(ctx, size, buckets, boxes, &|bi| {
            let (tile, layers, _) = resolved.layers.get(bi)?;
            debug_assert_eq!(*tile, buckets[bi].tile);
            self.source_layer(src, layer, layers.as_ref())
        });
    }

    /// Draws a fill, line or circle layer. `pass` applies to fills, `pad` to lines and circles.
    #[allow(clippy::too_many_arguments)]
    fn draw_vector_layer(
        &self,
        target: &mut render::raster::Target,
        layer: &style::Layer,
        ctx: &render::Ctx,
        src: &Source,
        tiles: &[render::TileFeatures],
        pass: render::Pass,
        index: Option<&mut FeatureIndex>,
        pad: Option<render::PaintPadHint<'_>>,
        #[cfg(feature = "scene-capture")] scene: Option<&mut Scene>,
    ) {
        match layer.layer_type() {
            LayerType::Fill => {
                render::draw_fill(
                    target,
                    layer,
                    ctx,
                    tiles,
                    pass,
                    index,
                    #[cfg(feature = "scene-capture")]
                    scene,
                );
            }
            LayerType::Line => {
                let source_maxzoom = match &src.data {
                    Data::Tiled(tj) => tj.maxzoom,
                    Data::GeoJson { index, .. } => index.maxzoom(),
                    _ => 22,
                };
                let paint = layer.paint_properties();
                render::draw_line(
                    target,
                    layer,
                    ctx,
                    tiles,
                    source_maxzoom,
                    self.max_zoom,
                    paint.is_set(expression::style::Paint::LineGradient),
                    paint.is_set(expression::style::Paint::LinePattern),
                    index,
                    pad,
                    #[cfg(feature = "scene-capture")]
                    scene,
                );
            }
            LayerType::Circle => render::draw_circle(
                target,
                layer,
                ctx,
                tiles,
                index,
                pad,
                #[cfg(feature = "scene-capture")]
                scene,
            ),
            _ => {}
        }
    }

    /// Lays out (or reuses) the symbol buckets of all symbol layers and places them, from the top
    /// layer down. Layers with identical layout share their leader's buckets.
    fn place_symbols<'a>(&'a self, ctx: &render::Ctx, frame: &mut FrameTiles<'a>) -> symbol::fade::Placed {
        let t = ctx.transform;
        let empty = mvt::Layer { name: String::new(), extent: 4096, features: vec![] };
        // Symbols are laid out and placed for all layers before drawing (placement runs from
        // the top layer down).
        let no_mask = render::raster::Mask::empty();
        // Layers with identical layout share one bucket (`groupByLayout`): it is laid out and
        // placed once, for the first layer, and drawn by each with its own paint.
        let mut symbol_layers = Vec::new();
        // The VM indexes resolved layout groups in the full compiled layer list.
        let mut leaders = vec![None; self.style.layers.len()];
        // The first preview consumes the pending labels without copying. Only
        // a second preview at this camera justifies keeping them across PBF deliveries.
        let mut retain_labels = false;
        let mut labels = self.glyph_plan.borrow_mut().as_mut().map(|plan| {
            if self.glyph_preview && self.keep_buckets && self.export.is_none() && !self.glyphs.has_faces() {
                retain_labels = std::mem::replace(&mut plan.previewed, true);
            }
            std::mem::take(&mut plan.labels)
        });
        let glyphs_resolved = labels.is_some() && !self.preview && self.export.is_none();
        for &(index, group) in &self.style.symbols {
            let layer = &self.style.layers[index];
            if layer.is_hidden(&self.eval_context(t.zoom)) {
                continue;
            }
            let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else { continue };
            if leaders[group].is_some() {
                continue;
            }
            leaders[group] = Some(symbol_layers.len());
            let tiled = self.tiled();
            let builder = symbol::layout::Builder {
                layer,
                ctx,
                glyphs: &self.glyphs,
                tiled,
                reuse_shaping: glyphs_resolved && !self.glyphs.has_faces(),
                #[cfg(feature = "scene-capture")]
                retain_text: self.scene_capture,
            };
            let mut buckets = Vec::new();
            // A bearing filter changes bucket membership as the camera turns. Avoid
            // caching a stale selection or accumulating one bucket per angle.
            let dynamic =
                layer.filter().is_some_and(|f| f.dependencies().contains(expression::analysis::Dependencies::BEARING));
            for (rt, tl, tile_buckets) in &frame.get(self, name, src).layers {
                let rt = *rt;
                let l = self.source_layer(src, layer, tl.as_ref()).unwrap_or(&empty);
                let key = self.symbol_key(layer, rt);
                // Use completed symbols but never insert incomplete layouts
                // into the cache shared by glyph-only previews.
                let readable = !dynamic && (!self.glyph_preview || tile_buckets.borrow().contains_key(&key));
                let tf = render::TileFeatures {
                    tile: rt,
                    mask: &no_mask,
                    layer: l,
                    buckets: readable.then_some(tile_buckets),
                };
                // The layout is camera-independent except for the world copy (in its tile) and the
                // pixel ratio (icon scaling and the sprite); placement is redone each render.
                buckets.push(tf.bucket_keyed(key, || {
                    let prepared = labels.as_mut().and_then(|map| {
                        // Prepared features have no scaled geometry. Avoid cloning
                        // retained spatial inputs or mutable export data.
                        if retain_labels && !dynamic && !src.all_layers && !layer.needs_geometry() {
                            let cached = map.entry((index, rt)).or_insert_with(|| builder.prepare_labels(&tf));
                            Some(cached.clone())
                        } else {
                            map.remove(&(index, rt))
                        }
                    });
                    let mut bucket = builder.build(&tf, prepared);
                    bucket.glyph_layer = glyphs_resolved.then_some(index);
                    bucket
                }));
            }

            symbol_layers.push((index, buckets));
        }
        if retain_labels
            && let Some(labels) = labels
            && let Some(plan) = self.glyph_plan.borrow_mut().as_mut()
        {
            plan.labels = labels;
        }
        let placement_input = self.placement_input(&symbol_layers);
        let mut queries: Vec<_> = if self.queries_enabled {
            symbol_layers.iter().map(|(_, b)| vec![Vec::new(); b.len()]).collect()
        } else {
            Vec::new()
        };
        let (placements, debug) = symbol::placement::place(
            ctx,
            &placement_input,
            self.tiled(),
            &mut self.collision.borrow_mut(),
            &mut queries,
        );
        #[cfg(feature = "label-reports")]
        self.report_labels(ctx, frame, &symbol_layers, &leaders, &placements);
        // The draw pass only reads the placements. In low-memory mode let
        // it reuse the grid's allocations before building the other layers.
        if !self.keep_buckets {
            *self.collision.borrow_mut() = None;
        }
        let queries = (!queries.is_empty()).then(|| Rc::new(queries));
        symbol::fade::Placed { layers: symbol_layers, leaders, placements, debug, queries }
    }

    fn placement_input<'a>(
        &'a self,
        layers: &'a [(usize, Vec<Rc<symbol::layout::SymbolBucket>>)],
    ) -> Vec<symbol::placement::LayerBuckets<'a>> {
        let mut groups: Vec<&str> = Vec::new();
        layers
            .iter()
            .map(|(index, buckets)| {
                let layer = &self.style.layers[*index];
                let mut group = 0;
                if !self.cross_source_collisions {
                    let src = layer.source().unwrap_or("");
                    group = groups.iter().position(|g| *g == src).unwrap_or_else(|| {
                        groups.push(src);
                        groups.len() - 1
                    }) as u32
                        + 1;
                }
                symbol::placement::LayerBuckets { layer, buckets, group, debug: self.collision_debug }
            })
            .collect()
    }

    /// The opaque pass of a Mercator render, top-down (see `render::Pass`): records the pixels
    /// hidden under opaque backgrounds and fill interiors. Returns which layers drew in it.
    fn opaque_pass<'a>(
        &'a self,
        target: &mut render::raster::Target,
        ctx: &render::Ctx,
        visible: &[bool],
        frame: &mut FrameTiles<'a>,
        background_cleared: bool,
    ) -> Vec<bool> {
        let mut opaque_drawn = vec![false; self.style.layers.len()];
        // The bottom layer cannot occlude anything, so it needs no depth writes.
        if background_cleared {
            opaque_drawn[0] = true;
        }
        // Heatmaps stay on top of the opaque pixels of the layers above them, which the occlusion
        // buffer can't express, so they draw all layers in style order. Only a background or fill
        // above another visible layer can hide anything.
        let lowest = visible.iter().position(|v| *v);
        // The pass ends below the first layer that blends in the shader (hidden or not): its
        // backdrop must not hold the layers above it.
        let layers = &self.style.layers[..visible.len()];
        let cutoff = layers.iter().position(|l| self.layer_blend(l).in_shader()).unwrap_or(layers.len());
        // A terrain snapshot is another backdrop. Keep later fills out of it.
        #[cfg(feature = "scene-capture")]
        let cutoff = if self.scene_capture {
            self.style.layers[..cutoff]
                .iter()
                .zip(visible)
                .position(|(l, v)| *v && l.layer_type() == &LayerType::Hillshade)
                .unwrap_or(cutoff)
        } else {
            cutoff
        };
        let occlusion =
            !self.style.layers.iter().zip(visible).any(|(l, v)| *v && l.layer_type() == &LayerType::Heatmap)
                && self.style.layers[..cutoff].iter().zip(visible).enumerate().any(|(i, (l, v))| {
                    *v && Some(i) > lowest && matches!(l.layer_type(), LayerType::Background | LayerType::Fill)
                });
        if occlusion {
            target.occ.resize(target.w * target.h, 0);
            // The first opaque layer can overwrite whole runs, including
            // pixels previously covered at the same depth.
            target.cull = false;
            // Assign depths 255..1 from the top. Draw any lower layers in
            // painter's order at depth zero, still testing against the top 255.
            let mut depth = u8::MAX;
            for (i, layer) in self.style.layers[..cutoff].iter().enumerate().rev() {
                if depth == 0 {
                    break;
                }
                if !visible[i] || opaque_drawn[i] {
                    continue;
                }
                target.layer = depth;
                opaque_drawn[i] = match layer.layer_type() {
                    LayerType::Background => render::draw_background(target, layer, ctx, render::Pass::Opaque),
                    LayerType::Fill
                        if self.layer_opacity(layer).is_none_or(|o| o >= 1.0)
                            && self.layer_blend(layer) == render::raster::LayerBlend::Normal =>
                    {
                        let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else {
                            continue;
                        };
                        let resolved = frame.get(self, name, src);
                        self.with_tiles(resolved, ctx, src, layer, (target.w, target.h, target.clip), |tiles| {
                            render::draw_fill(
                                target,
                                layer,
                                ctx,
                                tiles,
                                render::Pass::Opaque,
                                None,
                                #[cfg(feature = "scene-capture")]
                                None,
                            )
                        })
                    }
                    _ => false,
                };
                target.cull |= opaque_drawn[i];
                depth -= u8::from(opaque_drawn[i]);
            }
            if !target.cull {
                target.occ = Vec::new();
            }
        }
        opaque_drawn
    }

    /// Whether the current view has decoded pixels for a raster or image source.
    #[cfg(feature = "scene-capture")]
    fn has_raster(&self, src: &Source) -> bool {
        match &src.data {
            Data::Image { texture, .. } => matches!(texture, Some(Some(_))),
            _ => self.resolve(src).0.iter().any(|(_, id)| matches!(src.tiles.get(id), Some(Some(TileData::Raster(_))))),
        }
    }

    /// Both raster paths need the same visible and departing tiles for the current frame.
    fn resolve_raster(
        &self,
        src: &Source,
        layer_index: usize,
        duration_ms: f64,
        raster_animation: Option<(&mut RasterFades, f64)>,
    ) -> (Vec<(RenderTile, TileId)>, HashMap<TileId, ParentFade>) {
        let mut resolved = self.resolve(src).0;
        let fades = match raster_animation {
            Some((rf, now_ms)) => rf.resolve_fades(layer_index, &mut resolved, src, duration_ms, now_ms, self.clock),
            None => HashMap::default(),
        };
        (resolved, fades)
    }

    /// Whether a quad was submitted, so an empty picture needs no warp.
    fn draw_raster(
        &self,
        target: &mut render::raster::Target,
        params: &render::raster_layer::RasterParams,
        ctx: &render::Ctx,
        src: &Source,
        layer_index: usize,
        raster_animation: Option<(&mut RasterFades, f64)>,
    ) -> bool {
        use render::raster_layer::{Quad, draw_quad};
        let (w, h) = (target.w, target.h);
        if let Data::Image { coordinates, texture: Some(Some(tex)), .. } = &src.data {
            let Some((id, corners)) = image_tile(coordinates, ctx.transform.identity) else { return false };
            let warp = image_warp(&corners);
            let parallelogram = warp == [0.0, 0.0, 1.0] && {
                let [tl, tr, br, bl] = corners;
                tl[0] + br[0] == tr[0] + bl[0] && tl[1] + br[1] == tr[1] + bl[1]
            };
            // World copies of the image tile that may be visible.
            let corners_world = [[0.0, 0.0], [w as f64, 0.0], [0.0, h as f64], [w as f64, h as f64]]
                .map(|p| ctx.transform.screen_to_world(p));
            let ws = ctx.transform.world_size;
            let (x0, x1) =
                corners_world.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), p| (a.min(p[0]), b.max(p[0])));
            for wrap in (x0 / ws).floor() as i32 - 1..=(x1 / ws).floor() as i32 + 1 {
                let tile = RenderTile { overscaled_z: id.z, wrap, canonical: id };
                let q = Quad { tile, corners, warp, subdivided: warp[2] > 0.0 && !parallelogram };
                draw_quad(target, ctx, &q, tex, params, None, None);
            }
            return true;
        }
        let (resolved, fades) = self.resolve_raster(src, layer_index, params.fade_duration, raster_animation);
        let masks = ctx.raster_masks(&resolved, w, h);
        let mut drawn = false;
        for (i, (rt, data_id)) in resolved.iter().enumerate() {
            if let Some(Some(TileData::Raster(tex))) = src.tiles.get(data_id) {
                drawn = true;
                let fade = fades.get(data_id);
                draw_quad(target, ctx, &Quad::tile(*rt), tex, params, masks.as_ref().map(|m| &m[i]), fade);
            }
        }
        drawn
    }

    /// Fill each resolved DEM tile's 2px border from its neighbors (MapLibre's `backfillDEM`).
    fn backfilled_dems(&self, src: &Source, resolved: &[(RenderTile, TileId)]) -> Vec<Option<render::dem::Dem>> {
        let raw: Vec<Option<&Rc<render::dem::Dem>>> = resolved
            .iter()
            .map(|(_, id)| match src.tiles.get(id) {
                Some(Some(TileData::Dem(d))) => Some(d),
                _ => None,
            })
            .collect();
        resolved
            .iter()
            .enumerate()
            .map(|(i, (t, _))| {
                let mut dem = (**raw[i]?).clone();
                let n = 1i64 << t.canonical.z;
                let world_x = |t: &RenderTile| t.wrap as i64 * n + t.canonical.x as i64;
                for (j, (u, _)) in resolved.iter().enumerate() {
                    let (dx, dy) = (world_x(u) - world_x(t), u.canonical.y as i64 - t.canonical.y as i64);
                    let neighbor = u.overscaled_z == t.overscaled_z
                        && u.canonical.z == t.canonical.z
                        && dx.abs() <= 1
                        && dy.abs() <= 1
                        && (dx, dy) != (0, 0);
                    if let (true, Some(b)) = (neighbor, raw[j]) {
                        dem.backfill(b, dx as isize, dy as isize);
                    }
                }
                Some(dem)
            })
            .collect()
    }

    fn draw_direct_dem_layer(
        &self,
        target: &mut render::raster::Target,
        warp: &reproject::Warp,
        layer: &style::Layer,
        ctx: &render::Ctx,
        src: &Source,
    ) -> bool {
        let hillshade = if layer.layer_type() == &LayerType::Hillshade {
            let Some(params) = render::dem::HillshadeParams::new_projected(layer, ctx, !warp.is_globe()) else {
                return false;
            };
            Some(params)
        } else {
            None
        };
        let resolved = self.resolve(src).0;
        let dems = ctx.dem_tiles(layer.source().unwrap_or_default(), || {
            self.backfilled_dems(src, &resolved).into_iter().map(|d| d.map(render::dem::DemTile::new)).collect()
        });
        let tiles: Vec<_> = resolved
            .iter()
            .zip(dems.iter())
            .filter_map(|((_, data_id), dem)| dem.as_ref().map(|d| (*data_id, d)))
            .collect();
        if tiles.is_empty() {
            return false;
        }
        if let Some(params) = &hillshade {
            render::dem::draw_direct_hillshade(target, warp, &tiles, params)
        } else if layer.layer_type() == &LayerType::ColorRelief {
            let ramp = render::dem::ColorRamp::new(layer, ctx, &tiles[0].1.dem);
            render::dem::draw_direct_color_relief(target, warp, &tiles, &ramp)
        } else {
            false
        }
    }

    fn draw_dem_layer(
        &self,
        target: &mut render::raster::Target,
        layer: &style::Layer,
        ctx: &render::Ctx,
        src: &Source,
        w: usize,
        h: usize,
    ) -> bool {
        let hillshade = if layer.layer_type() == &LayerType::Hillshade {
            let Some(params) = render::dem::HillshadeParams::new(layer, ctx) else { return false };
            Some(params)
        } else {
            None
        };
        let resolved = self.resolve(src).0;
        // The resolved tiles of a source are fixed for one render, so the source id keys them.
        let dems = ctx.dem_tiles(layer.source().unwrap_or_default(), || {
            self.backfilled_dems(src, &resolved).into_iter().map(|d| d.map(render::dem::DemTile::new)).collect()
        });
        // All tiles from a source share their DEM encoding.
        let mut ramp = None;
        let masks = ctx.raster_masks(&resolved, w, h);
        let mut drawn = false;
        for (i, (t, _)) in resolved.iter().enumerate() {
            let Some(dem) = &dems[i] else { continue };
            drawn = true;
            let mask = masks.as_ref().map(|m| &m[i]);
            if let Some(params) = &hillshade {
                render::dem::draw_hillshade_tile(target, ctx, t, dem, params, mask);
            } else if layer.layer_type() == &LayerType::ColorRelief {
                let ramp = ramp.get_or_insert_with(|| render::dem::ColorRamp::new(layer, ctx, &dem.dem));
                render::dem::draw_color_relief_tile(target, ctx, t, &dem.dem, ramp, mask);
            }
        }
        drawn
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
