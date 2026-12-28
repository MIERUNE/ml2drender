//! Sans-IO MapLibre style renderer (2D, tile-based). See CLAUDE.md for scope and constraints.
//!
//! Host loop: `new` → while `needs()` is non-empty { fetch each; `provide` } → `render`.
//! Minimal use: `Renderer::new(style, View::tile(z, x, y, 512))` → one XYZ tile image.

use expression::analysis::PropertyKeys;
use expression::source::{DemEncoding, GeoJsonOptions, PromoteId, Source as VmSource, TiledSource};
use expression::style::LayerType;
pub use expression::style::{Diagnostic, LayerEdit, Layout, Paint, PropertyName};
/// MapLibre style expressions, compilation and evaluation.
pub use ml2drender_style as expression;
#[cfg(test)]
mod cache_profile;
#[cfg(test)]
#[path = "../examples/support/camera.rs"]
mod camera;
mod edits;
#[cfg(test)]
mod frame_bench;
pub(crate) mod geojson;
mod hash;
mod image;
#[cfg(not(target_arch = "wasm32"))]
mod isolated;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub use isolated::IsolatedRenderer;
mod mvt;
mod pbf;
mod projection;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod proptests;
mod query;
mod render;
#[cfg(feature = "scene-capture")]
mod scene;
mod screen;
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
pub mod reproject;

use hash::HashMap;
use serde_json::Value as J;
use std::collections::BTreeSet;
use std::rc::Rc;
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

impl View {
    /// The XYZ tile `z/x/y` rendered as a `tile_size`-pixel square image (`tiled`).
    pub fn tile(z: u8, x: u32, y: u32, tile_size: u32) -> Self {
        let n = (1u64 << z) as f64;
        let lng = (x as f64 + 0.5) / n * 360.0 - 180.0;
        let lat = tile::mercator_lat((y as f64 + 0.5) / n);
        Self {
            center: [lng, lat],
            zoom: z as f64 + (tile_size as f64 / 512.0).log2(),
            bearing: 0.0,
            width: tile_size,
            height: tile_size,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: true,
        }
    }
}

#[derive(Clone, PartialEq)]
struct TileJson {
    tiles: Vec<String>,
    uses_ratio: bool,
    sparse: bool,
    minzoom: u8,
    maxzoom: u8,
    tms: bool,
    bounds: Option<[f64; 4]>,
    tile_size: f64,
    encoding: DemEncoding,
}

impl TileJson {
    // The VM resolves style overrides. Integer zoom bounds and density
    // variants belong to the renderer's tile grid.
    fn resolve(source: &TiledSource, doc: Option<&J>) -> (Self, Option<Rc<str>>) {
        let meta = source.tile_json(doc);
        let grid = Self {
            encoding: meta.dem_encoding(),
            uses_ratio: meta.tiles.iter().any(|url| url.contains("{ratio}")),
            tiles: meta.tiles,
            minzoom: meta.min_zoom as u8,
            maxzoom: meta.max_zoom.clamp(0.0, tile::MAX_TILE_ZOOM as f64) as u8,
            tile_size: if meta.tile_size >= 1.0 { meta.tile_size } else { 512.0 },
            tms: meta.tms,
            sparse: meta.sparse,
            bounds: meta.bounds,
        };
        (grid, meta.attribution.map(Rc::from))
    }
}

#[derive(Clone)]
struct GeoJsonConfig {
    filter: Option<std::sync::Arc<expression::Expression>>,
    options: geojson::Options,
}

impl GeoJsonConfig {
    fn from_options(o: GeoJsonOptions, identity: bool) -> Self {
        let scale = geojson::EXTENT / 512.0;
        let cluster = o.cluster.map(|c| supercluster::Options {
            max_zoom: c.max_zoom,
            min_points: c.min_points,
            radius: c.radius * scale,
            extent: geojson::EXTENT,
            generate_id: o.generate_id,
            properties: c.properties,
        });
        Self {
            filter: o.filter,
            options: geojson::Options {
                cluster,
                maxzoom: o.max_zoom.clamp(0.0, tile::MAX_TILE_ZOOM as f64) as u8,
                buffer: o.buffer * scale,
                tolerance: o.tolerance * scale,
                generate_id: o.generate_id,
                promote_id: o.promote_id,
                layer_promote_id: o.layer_promote_id,
                line_metrics: o.line_metrics,
                identity,
            },
        }
    }

    fn build(&self, mut data: J, check: &(dyn Fn(&str) -> bool + Sync), inline: bool) -> geojson::GeoJsonIndex {
        if let Some(filter) = self.filter.as_deref() {
            filter_geojson(&mut data, filter, check);
        }
        let mut index = geojson::GeoJsonIndex::new(&data, self.options.clone());
        if inline && self.filter.is_none() {
            index.enable_updates(&data);
        }
        index
    }
}

#[derive(Clone)]
enum PendingConfig {
    TileJson(Rc<TiledSource>),
    GeoJson(Box<GeoJsonConfig>),
}

#[derive(Clone)]
enum Data {
    /// Waiting for a TileJSON / GeoJSON document at this URL.
    Pending(String, PendingConfig),
    Failed,
    Tiled(TileJson),
    GeoJson {
        index: Rc<geojson::GeoJsonIndex>,
        // Retain the compiled filter and cluster options for inline replacements.
        // URL-backed sources keep the existing request lifecycle.
        inline: Option<Rc<GeoJsonConfig>>,
    },
    /// Image source: URL, corner coordinates (tl, tr, br, bl) and the decoded image.
    Image {
        url: String,
        coordinates: [[f64; 2]; 4],
        texture: Option<Option<Rc<image::Texture>>>,
    },
}

#[derive(Clone)]
enum TileData {
    Vector(Rc<Vec<mvt::Layer>>),
    Raster(Rc<image::Texture>),
    Dem(Rc<render::dem::Dem>),
}

/// All style layers that consume this source layer share the decoded tile,
/// including when the camera crosses a zoom boundary.
#[derive(Clone)]
struct LayerRequirements {
    max_zoom: f64,
    keys: PropertyKeys,
    queryable: bool,
}

struct Source {
    attribution: Option<Rc<str>>,
    #[cfg(feature = "render-tests")]
    paused_cover: Option<Vec<RenderTile>>,
    ty: String,
    dem_factors: [f64; 4],
    data: Data,
    /// The remote TileJSON or GeoJSON document this source started as. `set_style` recognizes
    /// unchanged TileJSON sources by it, and `expire` requests it again.
    origin: Option<(String, PendingConfig)>,
    /// Whether the document at `origin`, or the image, has expired. It is used until replaced.
    stale: bool,
    /// Expired tiles, likewise used until replaced. May name tiles that are no longer kept.
    stale_tiles: hash::HashSet<TileId>,
    /// Decoded tiles; `None` when the host could not fetch (or decode) it.
    tiles: HashMap<TileId, Option<TileData>>,
    /// Other density of a {ratio} source. Both variants age with the same tile ID.
    other_density: HashMap<TileId, Option<TileData>>,
    /// GeoJSON tiles and overzoom slices shared by glyph discovery and all style layers.
    /// Include the data tile so fallback parents cannot share the wrong slice, and whether the
    /// slice keeps a whole tile of buffer for points (a tile view, see `View::tiled`).
    vector_layers: std::cell::RefCell<HashMap<(TileId, TileId, bool), VectorLayers>>,
    /// Per-tile `(world, row)` ordinal tables for large edited GeoJSON tiles (enabling O(log N)
    /// in-place tile patching without adding any memory to static or cold renders).
    geojson_tile_rows: std::cell::RefCell<HashMap<TileId, Vec<(u8, usize)>>>,
    /// Layer buckets by (data tile, canonical tile, overscaled zoom), kept across views.
    buckets: std::cell::RefCell<HashMap<(TileId, TileId, u8), Rc<render::TileBuckets>>>,
    /// The latest `Renderer::clock` each data tile (GeoJSON: canonical tile) was needed or
    /// provided at.
    last_used: std::cell::RefCell<HashMap<TileId, u64>>,
    /// A hot parent can supply many distinct overzoom children. Age those slices separately.
    slice_last_used: std::cell::RefCell<HashMap<(TileId, TileId), u64>>,
    /// Whether tiles keep every source layer, not only the style's (once exported).
    all_layers: bool,
    /// Zoom bounds and property reads by MVT layer.
    requirements: Rc<HashMap<String, LayerRequirements>>,
}

fn property_keys_cover(old: &PropertyKeys, new: &PropertyKeys) -> bool {
    match (old, new) {
        (PropertyKeys::All, _) => true,
        (PropertyKeys::Known(_), PropertyKeys::All) => false,
        (PropertyKeys::Known(a), PropertyKeys::Known(b)) => b.is_subset(a),
    }
}

fn requirements_cover(old: &HashMap<String, LayerRequirements>, new: &HashMap<String, LayerRequirements>) -> bool {
    new.iter().all(|(layer, req)| old.get(layer).is_some_and(|prev| property_keys_cover(&prev.keys, &req.keys)))
}

impl Source {
    fn from_compiled(def: CompiledSource) -> Self {
        let origin = match &def.data {
            Data::Pending(url, config) => Some((url.clone(), config.clone())),
            _ => None,
        };
        Self {
            #[cfg(feature = "render-tests")]
            paused_cover: None,
            ty: def.ty,
            attribution: def.attribution,
            dem_factors: def.dem_factors,
            data: def.data,
            origin,
            stale: false,
            stale_tiles: Default::default(),
            requirements: def.requirements,
            tiles: HashMap::default(),
            other_density: HashMap::default(),
            vector_layers: Default::default(),
            geojson_tile_rows: Default::default(),
            buckets: Default::default(),
            last_used: Default::default(),
            slice_last_used: Default::default(),
            all_layers: false,
        }
    }

    /// Build the new style's source, carrying over fetched TileJSON, decoded tiles, or image
    /// textures when the source definition is compatible and (for vector tiles) already decoded
    /// every property key required by the new style.
    fn reuse_from(old: Self, def: CompiledSource) -> Self {
        let same_kind = old.ty == def.ty && old.dem_factors.map(f64::to_bits) == def.dem_factors.map(f64::to_bits);
        if !same_kind {
            return Self::from_compiled(def);
        }
        let can_reuse_tiles =
            def.ty != "vector" || old.all_layers || requirements_cover(&old.requirements, &def.requirements);
        // Slices and buckets are always built again.
        let reuse_tiles = |def: CompiledSource| {
            let next = Self::from_compiled(def);
            if !can_reuse_tiles {
                return next;
            }
            Self {
                stale_tiles: old.stale_tiles,
                tiles: old.tiles,
                other_density: old.other_density,
                last_used: old.last_used,
                all_layers: old.all_layers,
                ..next
            }
        };
        match (old.data, &def.data) {
            (Data::Tiled(old_tj), Data::Tiled(new_tj)) if old.origin.is_none() && old_tj == *new_tj => reuse_tiles(def),
            (old_data @ Data::Tiled(_), Data::Pending(new_url, PendingConfig::TileJson(new_ov)))
                if old.origin.as_ref().is_some_and(|(u, config)| {
                    u == new_url && matches!(config, PendingConfig::TileJson(ov) if ov == new_ov)
                }) =>
            {
                Self {
                    data: old_data,
                    attribution: old.attribution,
                    origin: old.origin,
                    stale: old.stale,
                    ..reuse_tiles(def)
                }
            }
            (Data::Image { url: old_url, texture: Some(tex), .. }, Data::Image { url: new_url, coordinates, .. })
                if old_url == *new_url =>
            {
                let data = Data::Image { url: old_url, coordinates: *coordinates, texture: Some(tex) };
                Self { data, stale: old.stale, ..Self::from_compiled(def) }
            }
            _ => Self::from_compiled(def),
        }
    }
}

impl PendingConfig {
    /// The source data in a downloaded document. `None` means it is missing.
    fn load(
        &self,
        bytes: Option<&[u8]>,
        check: &(dyn Fn(&str) -> bool + Sync),
        attribution: &mut Option<Rc<str>>,
    ) -> Data {
        let Some(doc) = bytes.and_then(|b| serde_json::from_slice::<J>(b).ok()) else {
            if let Self::TileJson(overrides) = self {
                *attribution = overrides.tile_json(None).attribution.map(Rc::from);
            }
            return Data::Failed;
        };
        match self {
            Self::GeoJson(config) => Data::GeoJson { index: Rc::new(config.build(doc, check, false)), inline: None },
            Self::TileJson(overrides) => {
                let (tiles, resolved) = TileJson::resolve(overrides, Some(&doc));
                // Metadata may change without invalidating any decoded tiles.
                *attribution = resolved;
                Data::Tiled(tiles)
            }
        }
    }
}

impl Source {
    /// Replace the content of an expired document. Tiles stay in use if only their URLs changed.
    fn refresh(&mut self, next: Data) {
        self.stale = false;
        if let (Data::Tiled(old), Data::Tiled(new)) = (&self.data, &next) {
            if old == new {
                return;
            }
            if *old == (TileJson { tiles: old.tiles.clone(), uses_ratio: old.uses_ratio, ..new.clone() }) {
                self.expire_tiles();
                self.data = next;
                return;
            }
        }
        self.data = next;
        self.clear_tiles();
    }

    /// Drop the tiles, in both densities, and everything built from them.
    fn clear_tiles(&mut self) {
        self.tiles.clear();
        self.other_density.clear();
        self.stale_tiles.clear();
        self.last_used.get_mut().clear();
        self.clear_derived();
    }

    /// Drop what is built from the tiles: slices and layer buckets.
    fn clear_derived(&mut self) {
        self.vector_layers.get_mut().clear();
        self.geojson_tile_rows.get_mut().clear();
        self.slice_last_used.get_mut().clear();
        self.buckets.get_mut().clear();
    }

    fn expire_tiles(&mut self) {
        self.stale_tiles = self.tiles.keys().chain(self.other_density.keys()).copied().collect();
    }
}

/// Records that `id` is needed at `clock`: the latest clock wins, whatever the call order.
fn stamp<K: Eq + std::hash::Hash>(last_used: &mut HashMap<K, u64>, id: K, clock: u64) {
    let t = last_used.entry(id).or_insert(clock);
    *t = (*t).max(clock);
}

/// The finest zoom of the tiles behind a projected view that shows nothing but a polar cap.
const POLAR_CAP_ZOOM: i32 = 4;
const ZOOM_LEVELS_TO_OVERSCALE: u8 = 4;
// ponytail: a tile count, not bytes. Dense low-zoom tiles cost far more; bound by size if
// memory becomes the constraint.
const MAX_CACHED_TILES: usize = 8;

fn evict_old<K: Copy + Ord + std::hash::Hash>(last_used: &mut HashMap<K, u64>, keep_since: u64) -> hash::HashSet<K> {
    if last_used.len() <= MAX_CACHED_TILES {
        return Default::default();
    }
    let excess = last_used.len() - MAX_CACHED_TILES;
    let mut old: Vec<_> = last_used.iter().filter(|&(_, &t)| t < keep_since).map(|(&id, &t)| (t, id)).collect();
    old.sort_unstable();
    let evicted: hash::HashSet<_> = old.into_iter().take(excess).map(|(_, id)| id).collect();
    last_used.retain(|id, _| !evicted.contains(id));
    evicted
}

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
    ) -> HashMap<TileId, (TileId, Rc<image::Texture>, f32)> {
        let min_z = match &src.data {
            Data::Tiled(tj) => tj.minzoom,
            _ => 0,
        };
        let duration_ok = duration_ms.is_finite() && duration_ms > 0.0;
        let mut out: HashMap<TileId, (TileId, Rc<image::Texture>, f32)> = HashMap::default();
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
                    out.insert(data_id, (fade.parent_id, Rc::clone(&fade.parent_tex), t as f32));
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
                out.insert(data_id, (parent_id, parent_tex, ((now_ms - started_ms) / duration_ms) as f32));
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
            out.insert(child, (d.parent, Rc::clone(tex), weight as f32));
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

/// Lazy feature-state ID → `(tile_index, feature_index)` lookup over raw resolved tiles for one
/// `(source, source_layer, promote_id)` on a settled fixed-camera frame.
///
/// Kept completely separate from `query::LayerIndex` (which clips to picking bounds and omits
/// offscreen miter spikes, fill AA outlines, and hidden features). Built only on the first
/// `feature-state` lookup when a source layer has > 256 features across the current viewport.
struct TileFeatureIdIndex {
    mvt: HashMap<u64, Vec<(u16, u32)>>,
    strings: HashMap<String, Vec<(u16, u32)>>,
}

type TileIdIndexKey = (String, Option<String>, Option<String>);

/// Scope of query-layer invalidation for one edited source on a retained fixed-camera frame.
enum DirtyFeatures {
    /// Full layer index rebuild required (insert/remove/cross-tile move or > 8 features).
    All,
    /// Exact `(canonical_tile, feat_idx)` slots patched in place without shifting other indexes.
    Patched(Vec<(TileId, usize)>),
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

// Settled straight RGBA, ready to copy or scroll without another alpha conversion.
// Never allocated on renderers that do not perform interactive edits or do not retain buckets.
struct RetainedFrame {
    pixels: Rc<Vec<[u8; 4]>>,
    w: usize,
    h: usize,
    placed: symbol::fade::Placed,
    /// Per-style-layer immutable query indexes from the previous frame (`queries_enabled` only).
    query_layers: Option<Vec<Option<std::sync::Arc<query::LayerIndex>>>>,
    /// Lazy per-source-layer ID lookup for O(1) `feature-state` dirty-rect bounds on large tiles.
    tile_id_indexes: HashMap<TileIdIndexKey, TileFeatureIdIndex>,
    /// Disjoint physical-pixel rectangles `[x0, y0, x1, y1]` waiting to be redrawn.
    /// `None` means the retained pixels already match the current state.
    dirty: Option<Vec<[usize; 4]>>,
    /// Shift already applied to the retained pixels since the last output.
    shift: [isize; 2],
    /// Edited sources and whether their tiles were patched in place (allowing O(1) delta query
    /// updates) or need a full per-layer query rebuild.
    dirty_sources: HashMap<String, DirtyFeatures>,
    /// Individual style layer indexes whose picking geometry changed (e.g. `feature-state`-driven
    /// `circle-radius`, `line-width` or `fill-pattern`), with matched `(tile, feat_idx)` pairs for
    /// O(1) delta query updates or `All` when exceeding the delta cap.
    dirty_query_layers: HashMap<usize, DirtyFeatures>,
    /// Conservative maximum physical-pixel paint padding observed per style layer across the
    /// retained full-frame render and any subsequent `feature-state` or GeoJSON edits
    /// (`f64::INFINITY` if unobserved or unbounded). Enables flat-Mercator dirty-region early
    /// culling for data-driven and `feature-state`-sized circle/line layers.
    layer_max_pad: Vec<f64>,
    /// Visible symbol style layers whose inline GeoJSON source was edited since the retained frame
    /// was drawn; rebuilt & re-placed selectively at render time with exact old/new screen dirty
    /// rectangles (and placement-diff rects for any colliding basemap symbol layers).
    dirty_symbol_layers: Vec<usize>,
    /// Hillshade and color-relief inputs. They depend only on the view and the DEM tiles. A pan
    /// clears them, and any other change to these drops this frame.
    dems: render::DemTiles,
}

impl RetainedFrame {
    /// A frame whose pixels match the current state.
    fn settled(
        pixels: Rc<Vec<[u8; 4]>>,
        (w, h): (usize, usize),
        placed: symbol::fade::Placed,
        query_layers: Option<Vec<Option<std::sync::Arc<query::LayerIndex>>>>,
        layer_max_pad: Vec<f64>,
        dems: render::DemTiles,
    ) -> Box<Self> {
        Box::new(Self {
            pixels,
            w,
            h,
            placed,
            query_layers,
            tile_id_indexes: HashMap::default(),
            dirty: None,
            shift: [0, 0],
            dirty_sources: HashMap::default(),
            dirty_query_layers: HashMap::default(),
            layer_max_pad,
            dirty_symbol_layers: Vec::new(),
            dems,
        })
    }
}

/// Merge strictly overlapping physical-pixel rectangles `[x0, y0, x1, y1]`, as well as
/// edge-adjacent rectangles that share an exact X or Y span (never merging disjoint L-shaped
/// strips into their full bounding box).
fn coalesce_dirty_rects(rects: &mut Vec<[usize; 4]>) {
    let mut changed = true;
    while changed {
        changed = false;
        let mut i = 0;
        while i < rects.len() {
            let mut j = i + 1;
            while j < rects.len() {
                let a = rects[i];
                let b = rects[j];
                let overlaps = a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3];
                let shares_edge = (a[0] == b[0] && a[2] == b[2] && (a[1] == b[3] || b[1] == a[3]))
                    || (a[1] == b[1] && a[3] == b[3] && (a[0] == b[2] || b[0] == a[2]));
                if overlaps || shares_edge {
                    rects[i] = [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])];
                    rects.swap_remove(j);
                    changed = true;
                } else {
                    j += 1;
                }
            }
            i += 1;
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
    // Unlike an edit, a pan only warrants retention while consecutive views overlap.
    retain_for_pan: bool,
    retained_frame: Option<Box<RetainedFrame>>,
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

fn layer_reads_feature_state(layer: &style::Layer) -> bool {
    layer
        .paint_properties()
        .values()
        .any(|p| p.dependencies().contains(expression::analysis::Dependencies::FEATURE_STATE))
}

fn mvt_feature_state_key<'a>(layer: &style::Layer, f: &'a mvt::Feature) -> Option<std::borrow::Cow<'a, str>> {
    if let Some(key) = &layer.promote_id {
        let props = &f.properties;
        let val = match props.get(key) {
            Some(value) => Some(geojson::promoted_id(value.to_value())),
            None if props.get("cluster").is_some_and(|v| v.to_value().is_truthy()) => {
                props.get("cluster_id").map(|v| expression::Value::Number(v.to_value().to_js_number()))
            }
            None => None,
        }?;
        return Some(mvt::FeatureId::from(val).state_key().into_owned().into());
    }
    f.id.as_ref().map(mvt::FeatureId::state_key)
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

/// The source `filter`: features of a FeatureCollection are kept where it evaluates to true
/// (at zoom 0, against the GeoJSON properties and id).
fn filter_geojson(data: &mut J, e: &expression::Expression, check: &(dyn Fn(&str) -> bool + Sync)) {
    if data["type"] != "FeatureCollection" {
        return;
    }
    let mut scan = e.scan();
    let keep = |f: &J| {
        let properties = match expression::Value::from_json(&f["properties"]) {
            expression::Value::Object(o) => expression::Properties::Object(o),
            _ => Default::default(),
        };
        let mut feature = expression::Feature::new(properties);
        feature.id = f.get("id").filter(|v| !v.is_null()).map(expression::Value::from_json);
        let ctx = expression::EvalContext::new(&feature).with_supported_script(check);
        matches!(scan.evaluate(&ctx), expression::Value::Bool(true))
    };
    // Preserve source order. Indexing assigns generateId from the filtered positions.
    if let Some(features) = data.get_mut("features").and_then(J::as_array_mut) {
        features.retain(keep);
    }
}

#[cfg(test)]
fn geojson_index(data: &J, src: &J) -> geojson::GeoJsonIndex {
    GeoJsonConfig::from_options(GeoJsonOptions::from_json(src), false).build(
        data.clone(),
        &crate::symbol::is_supported_script,
        true,
    )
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

#[derive(Clone)]
struct CompiledSource {
    attribution: Option<Rc<str>>,
    ty: String,
    dem_factors: [f64; 4],
    data: Data,
    requirements: Rc<HashMap<String, LayerRequirements>>,
}

// A missing entry in a layer map reads the property named "undefined".
fn promoted_key(promote: &PromoteId, name: &str) -> String {
    promote.property_for_layer(name).unwrap_or("undefined").to_owned()
}

impl CompiledSource {
    fn tiled(ty: &str, mut source: TiledSource) -> (Self, Option<PromoteId>) {
        let promote = source.promote_id.take().filter(|p| !matches!(p, PromoteId::Property(key) if key.is_empty()));
        let dem_factors = source.dem_factors;
        let (data, attribution) = match source.url.take() {
            // Even with inline templates, the TileJSON can supply other fields.
            Some(url) if !url.is_empty() => {
                let attribution = source.tile_json(None).attribution.map(Rc::from);
                (Data::Pending(url, PendingConfig::TileJson(Rc::new(source))), attribution)
            }
            _ => {
                let (tiles, attribution) = TileJson::resolve(&source, None);
                (Data::Tiled(tiles), attribution)
            }
        };
        (Self { ty: ty.into(), dem_factors, data, attribution, requirements: Default::default() }, promote)
    }

    fn from_source(
        source: VmSource,
        identity_proj: bool,
        script_check: &(dyn Fn(&str) -> bool + Sync),
    ) -> (Self, Option<PromoteId>) {
        let mut attribution = None;
        let (ty, data) = match source {
            VmSource::Vector(src) => return Self::tiled("vector", src),
            VmSource::Raster(src) => return Self::tiled("raster", src),
            VmSource::RasterDem(src) => return Self::tiled("raster-dem", src),
            VmSource::GeoJson(mut src) => {
                attribution = src.options.attribution.take().map(Rc::from);
                let config = GeoJsonConfig::from_options(src.options, identity_proj);
                let data = match src.data {
                    J::String(url) => Data::Pending(url, PendingConfig::GeoJson(Box::new(config))),
                    data => Data::GeoJson {
                        index: Rc::new(config.build(data, script_check, true)),
                        inline: Some(Rc::new(config)),
                    },
                };
                ("geojson".into(), data)
            }
            VmSource::Image(src) => {
                let url = src.url.unwrap_or_default();
                let texture = url.is_empty().then_some(None);
                ("image".into(), Data::Image { url, coordinates: src.coordinates, texture })
            }
            VmSource::Unsupported(kind) => (kind, Data::Failed),
            _ => (String::new(), Data::Failed),
        };
        (Self { ty, attribution, dem_factors: [1., 1., 1., 0.], data, requirements: Default::default() }, None)
    }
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
        use expression::style::{Severity, validate};
        let mut document: J = style_json.parse().map_err(|e: serde_json::Error| Error::Style(e.to_string()))?;
        let errors: Vec<_> =
            validate(&document).into_iter().filter(|d| d.severity == Severity::Error && rejects(d.code)).collect();
        if !errors.is_empty() {
            return Err(Error::StyleDiagnostics(errors.into()));
        }
        // Hold sources to the rules for adding one by an edit.
        if let Some(J::Object(sources)) = document.get_mut("sources").map(J::take) {
            for (id, source) in sources {
                edits::check_source(&id, source)?;
            }
        }
        Ok(())
    }

    /// Compile the style once without fetching any resources.
    ///
    /// Its root can have the host's filters of vector and GeoJSON sources, an object of filters by source ID, as
    /// `ml2drender:source-filters`. A layer then draws the features passing both its own filter and its source's, also
    /// after layer edits. Exported tiles are not filtered.
    pub fn compile(style_json: &str) -> Result<Self, Error> {
        Self::compile_using(style_json, style::Style::parse)
    }

    /// Snapshot host glyphs before running inline source filters. A change of
    /// host or font set needs a new compiled style. No font data is global.
    #[cfg(feature = "font-faces")]
    pub fn compile_with_local_glyphs(style_json: &str, glyphs: &LocalGlyphs) -> Result<Self, Error> {
        Self::compile_using(style_json, |json| {
            let mut style = style::Style::parse(json);
            symbol::opentype::FontFaces::attach(&mut style, glyphs);
            style
        })
    }

    fn compile_using(style_json: &str, parse: impl FnOnce(J) -> style::Style) -> Result<Self, Error> {
        let mut json: J = style_json.parse().map_err(|e: serde_json::Error| Error::Style(e.to_string()))?;
        let source_filters = source_filters::SourceFilters::apply(&mut json)?;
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
        let mut style = parse(json);
        #[cfg(feature = "font-faces")]
        let script_check = style.script_check();
        #[cfg(not(feature = "font-faces"))]
        let script_check = &crate::symbol::is_supported_script;
        for (id, mut src) in sources_json {
            // Full styles are lenient. Keep valid entries of a mixed promoteId
            // map here, while standalone source edits reject invalid entries.
            if src["type"] == "vector"
                && let Some(J::Object(map)) = src.get_mut("promoteId")
            {
                map.retain(|_, v| v.is_string());
            }
            let (source, promote) = CompiledSource::from_source(VmSource::from_json(src), identity_proj, script_check);
            if let Some(promote) = promote {
                promote_ids.insert(id.clone(), promote);
            }
            sources.insert(id, source);
        }
        #[cfg(not(feature = "font-faces"))]
        let mut style = parse(json);
        let mut consumers = HashMap::default();
        for layer in &mut style.layers {
            let spec = &layer.spec;
            if let (Some(id), Some(name)) = (spec.source(), spec.source_layer())
                && let Some(src) = sources.get(id)
                && src.ty == "vector"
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
        style.source_filters = source_filters.map(Rc::new);
        Ok(Self { style: Rc::new(style), sources })
    }
}

type TileLayers = (RenderTile, Option<VectorLayers>, Rc<render::TileBuckets>);

#[derive(Clone)]
enum VectorLayers {
    Ready(Rc<Vec<mvt::Layer>>),
    Overzoom(Rc<Overzoom>),
}

// Keep the parent's order, including duplicate names. Only slice a layer after
// the caller has applied its tile mask. Export iterates every retained layer.
struct Overzoom {
    parent: Rc<Vec<mvt::Layer>>,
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
            (Self::Ready(a), Self::Ready(b)) => Rc::ptr_eq(a, b),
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

/// Look for edited features by scanning tiles up to this many features. More use an ID index
/// for `feature-state`, and redraw the frame for GeoJSON.
const MAX_SCANNED_FEATURES: usize = 256;

/// Merge the rectangles. Whether few and small enough remain to redraw only them in a `w` x `h` frame.
fn coalesce_within_budget(rects: &mut Vec<[usize; 4]>, w: usize, h: usize) -> bool {
    coalesce_dirty_rects(rects);
    let area: usize = rects.iter().map(|r| (r[2] - r[0]) * (r[3] - r[1])).sum();
    rects.len() <= 8 && area <= w * h / 2
}

impl Renderer {
    /// The style's own `center`/`zoom`/`bearing` are ignored; `view` decides the camera.
    pub fn new(style_json: &str, view: View) -> Result<Self, Error> {
        let compiled = CompiledStyle::compile(style_json)?;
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
            bucket_inputs,
            queries_enabled: false,
            feature_index: None,
            #[cfg(feature = "scene-capture")]
            scene_capture: false,
            #[cfg(feature = "scene-capture")]
            captured_scene: None,
            #[cfg(feature = "scene-capture")]
            text_cells: None,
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
            retain_for_pan: false,
            retained_frame: None,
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
        if self.style.sprites != compiled.style.sprites {
            // Match sync_pixel_ratio. An empty projected view leaves the
            // previous resource density active until the next usable camera.
            let cache = self.sprites.cache();
            self.sprites = sprite::Sprites::new(&compiled.style.sprites, self.view.pixel_ratio);
            self.sprites.set_cache(cache);
            self.advance_image_revision();
        }
        self.glyphs.update_style(&compiled.style);
        let mut old_sources = std::mem::take(&mut self.sources);
        let mut retained_types: HashMap<String, String> = HashMap::default();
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
                        if old.ty == def.ty {
                            retained_types.insert(id.clone(), old.ty.clone());
                        }
                        Source::reuse_from(old, def)
                    }
                    None => Source::from_compiled(def),
                };
                (id.clone(), source)
            })
            .collect();
        // Drop feature-state belonging to removed or type-changed sources.
        self.feature_states.retain(|id, _| retained_types.contains_key(id));
        self.advance_feature_state();
        if let Some(id) = self.export.as_deref() {
            match self
                .sources
                .get_mut(id)
                .filter(|s| matches!(s.ty.as_str(), "vector" | "geojson" | "raster" | "raster-dem" | "image"))
            {
                Some(src) if src.ty == "vector" && !src.all_layers => {
                    src.all_layers = true;
                    src.clear_tiles();
                }
                Some(_) => {}
                None => self.export = None,
            }
        }
        self.glyph_urls.get_mut().clear();
        *self.glyph_plan.get_mut() = None;
        self.requested.get_mut().clear();
        self.fades = None;
        let mut raster_fades = self.raster_fades.take();
        let mut transitions = std::mem::take(&mut self.paint_transitions);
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
        } else {
            transitions.settle();
            raster_fades = None;
        }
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

    // Keep fade history for cross-tile matching, but never reuse pixels
    // across changes to the camera, resources or rendering options.
    // State setters must also invalidate placements and background pixels,
    // even when a paint-only update leaves all geometry buckets valid.
    fn invalidate_frame(&mut self) {
        self.prepared_base = None;
        self.invalidate_placement();
    }

    fn invalidate_placement(&mut self) {
        self.retained_frame = None;
        if let Some(fades) = &mut self.fades {
            fades.invalidate_frame();
        }
    }

    fn dirty_region_eligible(&self, w: usize, h: usize) -> bool {
        #[cfg(feature = "scene-capture")]
        if self.scene_capture {
            return false;
        }
        if !(self.seen_interactive_edit || self.retain_for_pan)
            || !self.keep_buckets
            || self.view.tiled
            || self.view.margin != 0
            || self.preview
            || self.collision_debug
            || self.active_warp().is_some()
            || w == 0
            || h == 0
            || w.saturating_mul(h) > 4 * 1024 * 1024
            || !self.paint_transitions.is_empty()
        {
            return false;
        }
        // Dirty bounds are in the canonical world. A wrapped tile can paint a second
        // copy outside those bounds, so keep the full redraw for such views.
        let t = &self.transform;
        if !t.identity {
            let (x, y) = (t.width * t.pixel_ratio, t.height * t.pixel_ratio);
            if [[0.0, 0.0], [x, 0.0], [x, y], [0.0, y]]
                .iter()
                .any(|&p| !(0.0..=t.world_size).contains(&t.screen_to_world(p)[0]))
            {
                return false;
            }
        }
        let ctx = self.eval_context(self.transform.zoom);
        for layer in &self.style.layers {
            if layer.is_hidden(&ctx) {
                continue;
            }
            if layer.layer_type() == &LayerType::Heatmap
                || self.layer_opacity(layer).is_some_and(|o| o < 1.0)
                || self.layer_blend(layer) != render::raster::LayerBlend::Normal
            {
                return false;
            }
        }
        true
    }

    /// Shared pre-check before recording dirty rectangles onto an existing retained frame.
    fn can_record_dirty_on(&self, rf: &RetainedFrame) -> bool {
        if !self.dirty_region_eligible(rf.w, rf.h)
            || self.fades.as_ref().is_some_and(|f| f.pending)
            || self.raster_fades.as_ref().is_some_and(|rf| rf.pending)
        {
            return false;
        }
        let (ew, eh) = (
            (self.transform.width * self.transform.pixel_ratio).round() as usize,
            (self.transform.height * self.transform.pixel_ratio).round() as usize,
        );
        (rf.w, rf.h) == (ew, eh) && (!self.queries_enabled || rf.query_layers.is_some())
    }

    /// Project four Mercator world-space AABB corners through `t`, pad by `pad_px` physical pixels,
    /// clamp to `[0, 0, w, h]`, and append to `rects` if non-empty. Returns `false` if any corner
    /// projects to a non-finite coordinate.
    fn push_world_dirty_rect(
        t: &Transform,
        corners: [[f64; 2]; 4],
        pad_px: f64,
        w: usize,
        h: usize,
        rects: &mut Vec<[usize; 4]>,
    ) -> bool {
        let (mut sx0, mut sy0, mut sx1, mut sy1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
        for wp in corners {
            let s = t.world_to_screen(wp);
            if !(s[0].is_finite() && s[1].is_finite()) {
                return false;
            }
            sx0 = sx0.min(s[0]);
            sy0 = sy0.min(s[1]);
            sx1 = sx1.max(s[0]);
            sy1 = sy1.max(s[1]);
        }
        let x0 = (sx0 - pad_px).floor().clamp(0.0, w as f64) as usize;
        let y0 = (sy0 - pad_px).floor().clamp(0.0, h as f64) as usize;
        let x1 = (sx1 + pad_px).ceil().clamp(0.0, w as f64) as usize;
        let y1 = (sy1 + pad_px).ceil().clamp(0.0, h as f64) as usize;
        if x0 < x1 && y0 < y1 {
            rects.push([x0, y0, x1, y1]);
        }
        true
    }

    /// Coalesce dirty rectangles, enforce the count/area budget, invalidate staged base caches,
    /// and re-install `rf` on `self`. Returning `false` drops `rf` so the next render draws fresh.
    fn finish_dirty_rects(&mut self, mut rf: Box<RetainedFrame>, mut rects: Vec<[usize; 4]>) -> bool {
        if !coalesce_within_budget(&mut rects, rf.w, rf.h) {
            return false;
        }
        self.prepared_base = None;
        if let Some(fades) = &mut self.fades {
            fades.background = None;
        }
        rf.dirty = Some(rects);
        self.retained_frame = Some(rf);
        true
    }

    /// Record conservative screen-space dirty rectangles for an inline GeoJSON edit on a
    /// retained fixed-camera frame. Returns `false` when the renderer must fall back to a
    /// full redraw.
    pub(crate) fn record_geojson_dirty(&mut self, source_id: &str, dirty_bounds: &[[f64; 4]]) -> bool {
        self.record_patched_geojson_dirty(source_id, dirty_bounds, None)
    }

    /// Like `record_geojson_dirty`. With `patched_features`, only those features of the source's
    /// tiles changed, and its query layers can be updated instead of rebuilt.
    pub(crate) fn record_patched_geojson_dirty(
        &mut self,
        source_id: &str,
        dirty_bounds: &[[f64; 4]],
        patched_features: Option<Vec<(TileId, usize)>>,
    ) -> bool {
        let Some(mut rf) = self.retained_frame.take() else {
            return false;
        };
        if !self.can_record_dirty_on(&rf) {
            return false;
        }
        let (w, h) = (rf.w, rf.h);
        let mut rects = rf.dirty.take().unwrap_or_default();
        let t = &self.transform;
        let ctx = self.ctx_for(t);
        let vis_ctx = self.eval_context(t.zoom);
        let dummy = render::dummy_tile();
        let ws = t.world_size;
        let mut frame = FrameTiles::default();
        for (i, layer) in self.style.layers.iter().enumerate() {
            if layer.is_hidden(&vis_ctx) || layer.source() != Some(source_id) {
                continue;
            }
            let transitioning = self.paint_transitions.has_layer(i);
            if layer.layer_type() == &LayerType::Symbol {
                if self.collision_debug || transitioning {
                    return false;
                }
                if !rf.dirty_symbol_layers.contains(&i) {
                    rf.dirty_symbol_layers.push(i);
                }
                continue;
            }
            let (pad_px, tr) = match render::constant_layer_paint_extent(layer, &ctx, &dummy, transitioning) {
                Some(v) => v,
                None => {
                    if transitioning {
                        return false;
                    }
                    let Some(tr) = render::layer_paint_translate(layer, &ctx, &dummy) else {
                        return false;
                    };
                    let Some(mut max_pad) = rf.layer_max_pad.get(i).copied().filter(|p| p.is_finite()) else {
                        return false;
                    };
                    let Some((name, src)) = self.sources.get_key_value(source_id) else {
                        continue;
                    };
                    let resolved = frame.get(self, name, src);
                    let rows: Vec<(usize, usize)> = match patched_features.as_deref() {
                        Some(patched) => {
                            let tiles = resolved.layers.iter().enumerate();
                            tiles
                                .flat_map(|(ti, (tile, ..))| {
                                    patched.iter().filter(|(id, _)| *id == tile.canonical).map(move |&(_, fi)| (ti, fi))
                                })
                                .collect()
                        }
                        None => {
                            if self.feature_count(src, layer, resolved) > MAX_SCANNED_FEATURES {
                                return false;
                            }
                            let tiles = resolved.layers.iter().enumerate();
                            tiles
                                .flat_map(|(ti, (_, layers, _))| {
                                    let n =
                                        self.source_layer(src, layer, layers.as_ref()).map_or(0, |l| l.features.len());
                                    (0..n).map(move |fi| (ti, fi))
                                })
                                .collect()
                        }
                    };
                    for (ti, fi) in rows {
                        let (tile, layers, _) = &resolved.layers[ti];
                        let Some(l) = self.source_layer(src, layer, layers.as_ref()) else { continue };
                        let Some(f) = l.features.get(fi) else { continue };
                        match render::feature_layer_paint_pad_px(layer, &ctx, tile, l.extent, fi, f, transitioning) {
                            Ok(Some(p)) => max_pad = max_pad.max(p),
                            Ok(None) => {}
                            Err(()) => return false,
                        }
                    }
                    rf.layer_max_pad[i] = max_pad;
                    (max_pad, tr)
                }
            };
            for &[mx0, my0, mx1, my1] in dirty_bounds {
                let corners = [
                    [mx0 * ws + tr[0], my0 * ws + tr[1]],
                    [mx1 * ws + tr[0], my0 * ws + tr[1]],
                    [mx1 * ws + tr[0], my1 * ws + tr[1]],
                    [mx0 * ws + tr[0], my1 * ws + tr[1]],
                ];
                if !Self::push_world_dirty_rect(t, corners, pad_px, w, h, &mut rects) {
                    return false;
                }
            }
        }
        rf.tile_id_indexes.retain(|(s, _, _), _| s != source_id);
        if self.queries_enabled {
            Self::record_dirty_features(&mut rf.dirty_sources, source_id.to_owned(), patched_features);
        }
        self.finish_dirty_rects(rf, rects)
    }

    fn record_dirty_features<K: Eq + std::hash::Hash>(
        map: &mut HashMap<K, DirtyFeatures>,
        key: K,
        patched: Option<Vec<(TileId, usize)>>,
    ) {
        match (map.get_mut(&key), patched) {
            (Some(DirtyFeatures::All), _) => {}
            (Some(DirtyFeatures::Patched(existing)), Some(new_patched)) => {
                for pair in new_patched {
                    if !existing.contains(&pair) {
                        existing.push(pair);
                    }
                }
                if existing.len() > 32 {
                    map.insert(key, DirtyFeatures::All);
                }
            }
            (Some(_), None) | (None, None) => {
                map.insert(key, DirtyFeatures::All);
            }
            (None, Some(new_patched)) => {
                if new_patched.len() > 32 {
                    map.insert(key, DirtyFeatures::All);
                } else {
                    map.insert(key, DirtyFeatures::Patched(new_patched));
                }
            }
        }
    }

    /// Whether any visible style layer affected by `changed` has a geometry-sizing property
    /// depending on `feature-state` (requiring a pre-mutation dirty-rect pass before applying the
    /// new state so both old and new painted extents are covered).
    fn has_feature_state_size_layer(&self, changed: &[FeatureStateKey]) -> bool {
        if changed.is_empty() || self.retained_frame.is_none() {
            return false;
        }
        let vis_ctx = self.eval_context(self.transform.zoom);
        self.style.layers.iter().any(|layer| {
            !layer.is_hidden(&vis_ctx)
                && layer.source().is_some_and(|src_id| {
                    let src_layer = layer.source_layer();
                    changed.iter().any(|(s, sl, _)| s == src_id && sl.as_deref() == src_layer)
                })
                && render::layer_size_depends_on_feature_state(layer)
        })
    }

    /// Record conservative screen-space dirty rectangles for changed `feature-state` entries on a
    /// retained fixed-camera frame. Always computes paint bounds from raw source tiles (separate
    /// from picking `query::LayerIndex`, which omits offscreen miter spikes, fill AA outlines, and
    /// hidden features). Supports feature-constant sizes, data-driven sizes (evaluated per matched
    /// feature), and `feature-state`-driven size changes (via pre- and post-mutation passes),
    /// reusing untouched `FeatureIndex` layers in O(1).
    fn record_feature_state_dirty(&mut self, changed: &[FeatureStateKey]) -> bool {
        if changed.is_empty() {
            return true;
        }
        if changed.len() > MAX_DIRTY_STATES {
            return false;
        }
        let Some(mut rf) = self.retained_frame.take() else {
            return false;
        };
        if !self.can_record_dirty_on(&rf) {
            return false;
        }
        let (w, h) = (rf.w, rf.h);
        let mut rects = rf.dirty.take().unwrap_or_default();
        let t = &self.transform;
        let ctx = self.ctx_for(t);
        let vis_ctx = self.eval_context(t.zoom);
        let dummy = render::dummy_tile();
        let mut frame = FrameTiles::default();
        for (i, layer) in self.style.layers.iter().enumerate() {
            if layer.is_hidden(&vis_ctx) {
                continue;
            }
            let Some(src_id) = layer.source() else { continue };
            let src_layer = layer.source_layer();
            if !changed.iter().any(|(s, sl, _)| s == src_id && sl.as_deref() == src_layer) {
                continue;
            }
            if !layer_reads_feature_state(layer) {
                continue;
            }
            let transitioning = self.paint_transitions.has_layer(i);
            let (const_pad, tr) = match render::constant_layer_paint_extent(layer, &ctx, &dummy, transitioning) {
                Some((pad, tr)) => (Some(pad), tr),
                None => {
                    if transitioning {
                        return false;
                    }
                    let Some(tr) = render::layer_paint_translate(layer, &ctx, &dummy) else {
                        return false;
                    };
                    (None, tr)
                }
            };
            let track_query = self.queries_enabled && render::layer_queries_depend_on_feature_state(layer);
            let mut query_patched: Vec<(TileId, usize)> = Vec::new();
            let mut observed_pad = 0.0f64;
            let Some((name, src)) = self.sources.get_key_value(src_id) else { continue };
            let resolved = frame.get(self, name, src);
            let target_ids: Vec<&str> = changed
                .iter()
                .filter(|(s, sl, _)| s == src_id && sl.as_deref() == src_layer)
                .map(|(_, _, id)| id.as_str())
                .collect();
            let mut matches: Vec<(usize, usize)> = Vec::new();
            if self.feature_count(src, layer, resolved) <= MAX_SCANNED_FEATURES
                || resolved.layers.len() > u16::MAX as usize
            {
                let target_mvt_ids: Vec<u64> = if layer.promote_id.is_none() {
                    target_ids.iter().filter_map(|id| id.parse::<u64>().ok()).collect()
                } else {
                    Vec::new()
                };
                for (ti, (_, layers, _)) in resolved.layers.iter().enumerate() {
                    let Some(l) = self.source_layer(src, layer, layers.as_ref()) else { continue };
                    let found = l.features.iter().enumerate().filter(|(_, f)| match (&layer.promote_id, &f.id) {
                        (None, Some(mvt::FeatureId::Mvt(n))) => target_mvt_ids.contains(n),
                        _ => mvt_feature_state_key(layer, f).is_some_and(|key| target_ids.contains(&key.as_ref())),
                    });
                    matches.extend(found.map(|(fi, _)| (ti, fi)));
                }
            } else {
                let key: TileIdIndexKey = (src_id.to_owned(), src_layer.map(str::to_owned), layer.promote_id.clone());
                let ids = rf.tile_id_indexes.entry(key).or_insert_with(|| self.index_tile_ids(src, layer, resolved));
                for &id in &target_ids {
                    let strings = ids.strings.get(id);
                    let mvt = id.parse().ok().filter(|_| layer.promote_id.is_none()).and_then(|n: u64| ids.mvt.get(&n));
                    let rows = strings.into_iter().chain(mvt).flatten();
                    matches.extend(rows.map(|&(ti, fi)| (ti as usize, fi as usize)));
                }
            }
            for (ti, fi) in matches {
                let (tile, layers, _) = &resolved.layers[ti];
                let Some(l) = self.source_layer(src, layer, layers.as_ref()) else { continue };
                let Some(f) = l.features.get(fi) else { continue };
                if l.extent == 0 {
                    continue;
                }
                let pad_px = match const_pad {
                    Some(pad) => pad,
                    None => {
                        match render::feature_layer_paint_pad_px(layer, &ctx, tile, l.extent, fi, f, transitioning) {
                            Ok(Some(pad)) => {
                                observed_pad = observed_pad.max(pad);
                                pad
                            }
                            Ok(None) => continue,
                            Err(()) => return false,
                        }
                    }
                };
                let Some((min, max)) = f.geometry.bounds() else { continue };
                if track_query {
                    let pair = (tile.canonical, fi);
                    if !query_patched.contains(&pair) {
                        query_patched.push(pair);
                    }
                }
                let scale = render::EXTENT / l.extent as f64;
                let to_world = ctx.tile_to_world(tile);
                let corners = [[min[0], min[1]], [max[0], min[1]], [max[0], max[1]], [min[0], max[1]]].map(|p| {
                    let wp = to_world(p.map(|v| v as f64 * scale));
                    [wp[0] + tr[0], wp[1] + tr[1]]
                });
                if !Self::push_world_dirty_rect(t, corners, pad_px, w, h, &mut rects) {
                    return false;
                }
            }
            if !query_patched.is_empty() {
                Self::record_dirty_features(&mut rf.dirty_query_layers, i, Some(query_patched));
            }
            if observed_pad > 0.0
                && let Some(slot) = rf.layer_max_pad.get_mut(i)
            {
                *slot = slot.max(observed_pad);
            }
        }
        self.finish_dirty_rects(rf, rects)
    }

    /// Features of `layer`'s source layer over the resolved tiles.
    fn feature_count(&self, src: &Source, layer: &style::Layer, resolved: &ResolvedTiles) -> usize {
        let layers = resolved.layers.iter().filter_map(|(_, layers, _)| self.source_layer(src, layer, layers.as_ref()));
        layers.map(|l| l.features.len()).sum()
    }

    fn index_tile_ids(&self, src: &Source, layer: &style::Layer, resolved: &ResolvedTiles) -> TileFeatureIdIndex {
        let mut index = TileFeatureIdIndex { mvt: HashMap::default(), strings: HashMap::default() };
        for (ti, (_, layers, _)) in resolved.layers.iter().enumerate() {
            let Some(l) = self.source_layer(src, layer, layers.as_ref()) else { continue };
            let Ok(ti) = u16::try_from(ti) else { continue };
            for (fi, f) in l.features.iter().enumerate() {
                let Ok(fi) = u32::try_from(fi) else { continue };
                match (&layer.promote_id, &f.id) {
                    (None, Some(mvt::FeatureId::Mvt(n))) => index.mvt.entry(*n).or_default().push((ti, fi)),
                    _ => {
                        if let Some(key) = mvt_feature_state_key(layer, f) {
                            index.strings.entry(key.into_owned()).or_default().push((ti, fi));
                        }
                    }
                }
            }
        }
        index
    }

    /// Whether a symbol layer neither collides with nor displaces any other symbol layer
    /// (point placement, no variable anchors, and every present text/icon uses `allow-overlap: always`
    /// plus `ignore-placement: true`).
    fn is_independent_symbol_layer(layer: &style::Layer, ctx: &render::Ctx) -> bool {
        use expression::style::Layout;
        let dummy = render::dummy_tile();
        let placement = ctx.layout(layer, Layout::SymbolPlacement, None, &dummy);
        if placement.as_str().is_some_and(|s| s != "point") {
            return false;
        }
        if ["text-variable-anchor", "text-variable-anchor-offset"].iter().any(|k| layer.layout_properties().is_set(*k))
        {
            return false;
        }
        if layer.layout_properties().is_set(Layout::TextField)
            && (symbol::layout::overlap_mode(layer, ctx, &dummy, "text") != "always"
                || !ctx.layout(layer, Layout::TextIgnorePlacement, None, &dummy).is_truthy())
        {
            return false;
        }
        if layer.layout_properties().is_set(Layout::IconImage)
            && (symbol::layout::overlap_mode(layer, ctx, &dummy, "icon") != "always"
                || !ctx.layout(layer, Layout::IconIgnorePlacement, None, &dummy).is_truthy())
        {
            return false;
        }
        true
    }

    /// Incrementally rebuild edited symbol layer buckets, re-place (in isolation when all edited
    /// symbol layers are collision-independent, or across cached basemap buckets with exact
    /// placement diffing otherwise), and append exact old/new screen-space dirty rectangles.
    /// Returns `false` when the renderer should fall back to a full redraw.
    fn update_dirty_symbols(
        &self,
        rf: &mut RetainedFrame,
        rects: &mut Vec<[usize; 4]>,
        dirty_symbol_layers: &[usize],
        w: usize,
        h: usize,
    ) -> bool {
        const MAX_DIRTY_SYMBOL_INSTANCES: usize = 64;
        if self.collision_debug || dirty_symbol_layers.is_empty() {
            return false;
        }
        let mut dirty_groups: Vec<usize> = Vec::new();
        for &layer_idx in dirty_symbol_layers {
            let Some(si) =
                rf.placed.leaders.get(self.style.layers[layer_idx].layout_zoom_group_index()).copied().flatten()
            else {
                return false;
            };
            if !dirty_groups.contains(&si) {
                dirty_groups.push(si);
            }
        }
        let old_total: usize =
            dirty_groups.iter().flat_map(|&si| rf.placed.layers[si].1.iter()).map(|b| b.instances.len()).sum();
        if old_total > MAX_DIRTY_SYMBOL_INSTANCES {
            return false;
        }
        let ctx = self.ctx_for(&self.transform);
        // 1. Collect old screen rectangles for every edited symbol group.
        for &si in &dirty_groups {
            let layer = &self.style.layers[rf.placed.layers[si].0];
            if !symbol::draw::collect_dirty_rects(
                layer,
                &ctx,
                &rf.placed.layers[si].1,
                &rf.placed.placements[si],
                (w, h),
                None,
                rects,
            ) {
                return false;
            }
        }
        // 2. Rebuild buckets ONLY for the edited symbol groups (basemap buckets stay cached).
        let empty = mvt::Layer { name: String::new(), extent: 4096, features: vec![] };
        let no_mask = render::raster::Mask::empty();
        let tiled = self.tiled();
        let mut frame = FrameTiles::default();
        let mut new_total = 0usize;
        for &si in &dirty_groups {
            let index = rf.placed.layers[si].0;
            let layer = &self.style.layers[index];
            let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else {
                return false;
            };
            let builder = symbol::layout::Builder {
                layer,
                ctx: &ctx,
                glyphs: &self.glyphs,
                tiled,
                reuse_shaping: false,
                #[cfg(feature = "scene-capture")]
                retain_text: false,
            };
            let dynamic =
                layer.filter().is_some_and(|f| f.dependencies().contains(expression::analysis::Dependencies::BEARING));
            let mut buckets = Vec::new();
            for (rt, tl, tile_buckets) in &frame.get(self, name, src).layers {
                let rt = *rt;
                let l = self.source_layer(src, layer, tl.as_ref()).unwrap_or(&empty);
                let key = self.symbol_key(layer, rt);
                let tf = render::TileFeatures {
                    tile: rt,
                    mask: &no_mask,
                    layer: l,
                    buckets: (!dynamic).then_some(tile_buckets),
                };
                buckets.push(tf.bucket_keyed(key, || builder.build(&tf, None)));
            }
            new_total += buckets.iter().map(|b| b.instances.len()).sum::<usize>();
            if new_total > MAX_DIRTY_SYMBOL_INSTANCES {
                return false;
            }
            rf.placed.layers[si].1 = buckets;
        }
        let mark_group_query_dirty = |rf: &mut RetainedFrame, group_si: usize| {
            if !self.queries_enabled {
                return;
            }
            let group_id = self.style.layers[rf.placed.layers[group_si].0].layout_zoom_group_index();
            for &(layer_idx, grp) in &self.style.symbols {
                if grp == group_id {
                    rf.dirty_query_layers.insert(layer_idx, DirtyFeatures::All);
                }
            }
        };
        let all_independent = dirty_groups
            .iter()
            .all(|&si| Self::is_independent_symbol_layer(&self.style.layers[rf.placed.layers[si].0], &ctx));
        if all_independent {
            // Fast path: edited symbol groups cannot collide with or displace any other layer.
            let placement_input: Vec<symbol::placement::LayerBuckets> = dirty_groups
                .iter()
                .map(|&si| symbol::placement::LayerBuckets {
                    layer: &self.style.layers[rf.placed.layers[si].0],
                    buckets: &rf.placed.layers[si].1,
                    group: 0,
                    debug: false,
                })
                .collect();
            let mut queries: Vec<_> = if self.queries_enabled {
                dirty_groups.iter().map(|&si| vec![Vec::new(); rf.placed.layers[si].1.len()]).collect()
            } else {
                Vec::new()
            };
            let (mut new_placements, _) =
                symbol::placement::place(&ctx, &placement_input, tiled, &mut self.collision.borrow_mut(), &mut queries);
            for (k, &si) in dirty_groups.iter().enumerate() {
                rf.placed.placements[si] = std::mem::take(&mut new_placements[k]);
                if self.queries_enabled
                    && let Some(all_q) = rf.placed.queries.as_mut()
                {
                    Rc::make_mut(all_q)[si] = std::mem::take(&mut queries[k]);
                }
                let layer = &self.style.layers[rf.placed.layers[si].0];
                if !symbol::draw::collect_dirty_rects(
                    layer,
                    &ctx,
                    &rf.placed.layers[si].1,
                    &rf.placed.placements[si],
                    (w, h),
                    None,
                    rects,
                ) {
                    return false;
                }
                mark_group_query_dirty(rf, si);
            }
        } else {
            // General path: re-place all layers using cached basemap buckets and diff placements
            // so any basemap label hidden/revealed by collision is also redrawn & re-indexed.
            let old_placements = std::mem::take(&mut rf.placed.placements);
            let placement_input = self.placement_input(&rf.placed.layers);
            let mut new_queries: Vec<_> = if self.queries_enabled {
                rf.placed.layers.iter().map(|(_, b)| vec![Vec::new(); b.len()]).collect()
            } else {
                Vec::new()
            };
            let (new_placements, _) = symbol::placement::place(
                &ctx,
                &placement_input,
                tiled,
                &mut self.collision.borrow_mut(),
                &mut new_queries,
            );
            for &si in &dirty_groups {
                let layer = &self.style.layers[rf.placed.layers[si].0];
                if !symbol::draw::collect_dirty_rects(
                    layer,
                    &ctx,
                    &rf.placed.layers[si].1,
                    &new_placements[si],
                    (w, h),
                    None,
                    rects,
                ) {
                    return false;
                }
                mark_group_query_dirty(rf, si);
            }
            for li in 0..rf.placed.layers.len() {
                if dirty_groups.contains(&li) {
                    continue;
                }
                let old_l = &old_placements[li];
                let new_l = &new_placements[li];
                let any_changed = old_l.len() != new_l.len() || old_l.iter().zip(new_l).any(|(a, b)| a != b);
                if !any_changed {
                    continue;
                }
                let layer = &self.style.layers[rf.placed.layers[li].0];
                let buckets = &rf.placed.layers[li].1;
                let changed = |bi: usize, ii: usize| {
                    old_l.get(bi).and_then(|v| v.get(ii)) != new_l.get(bi).and_then(|v| v.get(ii))
                };
                if !symbol::draw::collect_dirty_rects(layer, &ctx, buckets, old_l, (w, h), Some(&changed), rects) {
                    return false;
                }
                if !symbol::draw::collect_dirty_rects(layer, &ctx, buckets, new_l, (w, h), Some(&changed), rects) {
                    return false;
                }
                mark_group_query_dirty(rf, li);
            }
            rf.placed.placements = new_placements;
            rf.placed.queries = (!new_queries.is_empty()).then(|| Rc::new(new_queries));
        }
        coalesce_within_budget(rects, w, h)
    }

    /// Whether every visible style layer at the current zoom is eligible for exact integer-pixel
    /// scroll blitting (solid background, solid fill, solid line, or circle — no symbols, rasters,
    /// DEMs, heatmaps, patterns, gradients, or rounded fill corners).
    fn scroll_blit_layers_eligible(&self) -> bool {
        use expression::style::Paint;
        let vis_ctx = self.eval_context(self.transform.zoom);
        for layer in &self.style.layers {
            if layer.is_hidden(&vis_ctx) {
                continue;
            }
            let props = layer.paint_properties();
            match layer.layer_type() {
                LayerType::Background => {
                    if props.is_set(Paint::BackgroundPattern) {
                        return false;
                    }
                }
                LayerType::Circle => {}
                LayerType::Fill => {
                    if props.is_set(Paint::FillPattern) || props.is_set(Paint::FillRoundedCornerDistance) {
                        return false;
                    }
                }
                LayerType::Line => {
                    if props.is_set(Paint::LinePattern) || props.is_set(Paint::LineGradient) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        true
    }

    // Check overlap before paying to retain the first frame of a pan.
    fn scroll_blit_shift(&self, old_t: &Transform) -> Option<(isize, isize)> {
        let new_t = &self.transform;
        if old_t.zoom != new_t.zoom
            || old_t.bearing_deg != new_t.bearing_deg
            || old_t.pixel_ratio != new_t.pixel_ratio
            || old_t.width != new_t.width
            || old_t.height != new_t.height
            || old_t.identity != new_t.identity
        {
            return None;
        }
        let old_s = old_t.world_to_screen(old_t.center);
        let new_s = new_t.world_to_screen(old_t.center);
        let dx_f = new_s[0] - old_s[0];
        let dy_f = new_s[1] - old_s[1];
        if !(dx_f.is_finite() && dy_f.is_finite()) {
            return None;
        }
        let dx = dx_f.round();
        let dy = dy_f.round();
        if (dx_f - dx).abs() > 1e-4 || (dy_f - dy).abs() > 1e-4 {
            return None;
        }
        let (sx, sy) = (dx as isize, dy as isize);
        if sx == 0 && sy == 0 {
            return None;
        }
        let w = (new_t.width * new_t.pixel_ratio).round() as usize;
        let h = (new_t.height * new_t.pixel_ratio).round() as usize;
        let area = w.checked_mul(h)?;
        let (ax, ay) = (sx.unsigned_abs(), sy.unsigned_abs());
        if ax >= w || ay >= h {
            return None;
        }
        let overlap = (w - ax) * (h - ay);
        if area - overlap > area / 2 {
            return None;
        }
        Some((sx, sy))
    }

    /// Attempt to preserve a clean retained frame across a pure flat-Mercator integer-pixel pan
    /// by shifting `rf.pixels` in place and marking only the newly exposed 1–2 border strips as
    /// dirty rectangles. Returns `false` if any exactness precondition fails (dropping `rf` cleanly).
    fn try_scroll_blit(&mut self, mut rf: Box<RetainedFrame>, (sx, sy): (isize, isize)) -> bool {
        if rf.dirty.is_some()
            || !rf.dirty_sources.is_empty()
            || !rf.dirty_query_layers.is_empty()
            // A progressive host creates both clocks even for solid vector layers.
            // Only scroll when neither clock has any history to advance.
            || self.fades.as_ref().is_some_and(|f| f.has_history())
            || self.raster_fades.as_ref().is_some_and(|f| f.pending || !f.rendered.is_empty() || !f.active.is_empty())
            || !self.can_record_dirty_on(&rf)
        {
            return false;
        }
        let new_t = &self.transform;
        let (w, h) = (rf.w, rf.h);
        let (ax, ay) = (sx.unsigned_abs(), sy.unsigned_abs());
        let copy_w = w - ax;
        let src_x0 = if sx < 0 { ax } else { 0 };
        let dst_x0 = if sx > 0 { ax } else { 0 };
        let shift_row = |pixels: &mut [[u8; 4]], src_y: usize, dst_y: usize| {
            let src_start = src_y * w + src_x0;
            let dst_start = dst_y * w + dst_x0;
            pixels.copy_within(src_start..src_start + copy_w, dst_start);
        };
        let pixels = Rc::make_mut(&mut rf.pixels);
        if sy > 0 {
            for dst_y in (ay..h).rev() {
                shift_row(pixels, dst_y - ay, dst_y);
            }
        } else {
            for dst_y in 0..(h - ay) {
                shift_row(pixels, dst_y + ay, dst_y);
            }
        }
        let mut rects = Vec::with_capacity(2);
        let (y_lo, y_hi) = if sy > 0 {
            rects.push([0, 0, w, ay]);
            (ay, h)
        } else if sy < 0 {
            rects.push([0, h - ay, w, h]);
            (0, h - ay)
        } else {
            (0, h)
        };
        if sx > 0 {
            rects.push([0, y_lo, ax, y_hi]);
        } else if sx < 0 {
            rects.push([w - ax, y_lo, w, y_hi]);
        }
        rf.shift = [sx, sy];
        rf.tile_id_indexes.clear();
        // Another set of tiles is in view, with other borders.
        rf.dems.clear();
        // Newly exposed tiles may contain features larger than previously observed data-driven sizes.
        rf.layer_max_pad.fill(f64::INFINITY);
        if self.queries_enabled {
            let vis_ctx = self.eval_context(new_t.zoom);
            for (i, layer) in self.style.layers.iter().enumerate() {
                if !layer.is_hidden(&vis_ctx) && query::supports_layer(layer.layer_type()) {
                    rf.dirty_query_layers.insert(i, DirtyFeatures::All);
                }
            }
        }
        self.finish_dirty_rects(rf, rects)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_dirty_regions(
        &mut self,
        mut rf: Box<RetainedFrame>,
        rects: Vec<[usize; 4]>,
        dirty_sources: HashMap<String, DirtyFeatures>,
        dirty_query_layers: HashMap<usize, DirtyFeatures>,
        visible: &[bool],
        clear: Option<[u8; 4]>,
        mut raster_animation: Option<(&mut RasterFades, f64)>,
        index: Option<Box<FeatureIndex>>,
    ) -> FrameOutput {
        let (w, h) = (rf.w, rf.h);
        let ctx = self.ctx_for(&self.transform);
        ctx.reuse_dem_tiles(std::mem::take(&mut rf.dems));
        // The host normally releases its output before drawing again.
        let pixels = Rc::make_mut(&mut rf.pixels);
        let mut target = render::raster::Target::from_pixels(w, h, std::mem::take(pixels));
        let mut frame = FrameTiles::default();
        let clear_px = clear.unwrap_or_default();
        // With no dirty pixels, the previous raster cover is still visible but
        // no draw call will mark it for RasterFades::prune.
        if rects.is_empty()
            && let Some((fades, _)) = &mut raster_animation
        {
            for history in fades.rendered.values_mut() {
                history.drawn = true;
            }
        }
        let start_layer = usize::from(clear.is_some());
        // Clear before blending so no operation reads straight RGBA as premultiplied.
        for &rect in &rects {
            let [x0, y0, x1, y1] = rect;
            for y in y0..y1 {
                let row = y * w;
                target.px[row + x0..row + x1].fill(clear_px);
            }
            target.clip = rect;
            for (i, layer) in self.style.layers.iter().enumerate().skip(start_layer) {
                if !visible[i] {
                    continue;
                }
                match layer.layer_type() {
                    LayerType::Background => {
                        let _ = render::draw_background(&mut target, layer, &ctx, render::Pass::All);
                    }
                    LayerType::Symbol => {
                        if let Some(si) = rf.placed.leaders[layer.layout_zoom_group_index()] {
                            symbol::draw::draw_symbol_layer(
                                &mut target,
                                layer,
                                &ctx,
                                0.0,
                                &rf.placed.layers[si].1,
                                &rf.placed.placements[si],
                                #[cfg(feature = "scene-capture")]
                                None,
                            );
                        }
                    }
                    LayerType::Hillshade | LayerType::ColorRelief => {
                        if let Some(src) = layer.source().and_then(|s| self.sources.get(s)) {
                            let _ = self.draw_dem_layer(&mut target, layer, &ctx, src, w, h);
                        }
                    }
                    LayerType::Raster => {
                        if let Some(src) = layer.source().and_then(|s| self.sources.get(s))
                            && let Some(params) = render::raster_layer::RasterParams::new(layer, &ctx)
                        {
                            let ra = raster_animation.as_mut().map(|(rf, ms)| (&mut **rf, *ms));
                            let _ = self.draw_raster(&mut target, &params, &ctx, src, i, ra);
                        }
                    }
                    LayerType::Fill | LayerType::Line | LayerType::Circle => {
                        if self.layer_opacity(layer).unwrap_or(1.0) == 0.0 {
                            continue;
                        }
                        let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else {
                            continue;
                        };
                        let resolved = frame.get(self, name, src);
                        let pad = rf.layer_max_pad.get(i).copied().map(render::PaintPadHint::Clip);
                        self.with_tiles(resolved, &ctx, src, layer, (w, h, rect), |tiles| {
                            self.draw_vector_layer(
                                &mut target,
                                layer,
                                &ctx,
                                src,
                                tiles,
                                render::Pass::All,
                                None,
                                pad,
                                #[cfg(feature = "scene-capture")]
                                None,
                            );
                        });
                    }
                    _ => {}
                }
            }
            target.finish_clip(clear.is_some());
        }
        rf.dems = ctx.take_dem_tiles();
        if let Some(mut next_index) = index {
            let viewport_clip = [0, 0, w, h];
            next_index.set_clip(viewport_clip);
            let prev_layers = rf.query_layers.as_deref().unwrap_or(&[]);
            let mut next_query_layers = vec![None; self.style.layers.len()];
            for (i, layer) in self.style.layers.iter().enumerate() {
                if !visible[i] || !query::supports_layer(layer.layer_type()) {
                    continue;
                }
                let source_dirty = layer.source().and_then(|s| dirty_sources.get(s));
                let layer_dirty = dirty_query_layers.get(&i);
                let merged_patched: Vec<(TileId, usize)>;
                let patched_slice: Option<&[(TileId, usize)]> = match (source_dirty, layer_dirty) {
                    (None, None) => {
                        if let Some(prev) = prev_layers.get(i).and_then(|l| l.as_ref()) {
                            next_index.push_layer(std::sync::Arc::clone(prev));
                            next_query_layers[i] = Some(std::sync::Arc::clone(prev));
                        }
                        continue;
                    }
                    (Some(DirtyFeatures::All), _) | (_, Some(DirtyFeatures::All)) => None,
                    (Some(DirtyFeatures::Patched(a)), None) => Some(a.as_slice()),
                    (None, Some(DirtyFeatures::Patched(b))) => Some(b.as_slice()),
                    (Some(DirtyFeatures::Patched(a)), Some(DirtyFeatures::Patched(b))) => {
                        let mut combined = a.clone();
                        for &pair in b {
                            if !combined.contains(&pair) {
                                combined.push(pair);
                            }
                        }
                        if combined.len() > 32 {
                            None
                        } else {
                            merged_patched = combined;
                            Some(merged_patched.as_slice())
                        }
                    }
                };
                if self.layer_opacity(layer).unwrap_or(1.0) == 0.0 {
                    continue;
                }
                let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else {
                    continue;
                };
                let resolved = frame.get(self, name, src);
                let prev_layer = prev_layers.get(i).and_then(|l| l.as_ref());
                let const_sort_key = match layer.layer_type() {
                    LayerType::Circle => layer.layout(expression::style::Layout::CircleSortKey).is_feature_constant(),
                    LayerType::Fill => layer.layout(expression::style::Layout::FillSortKey).is_feature_constant(),
                    LayerType::Line => layer.layout(expression::style::Layout::LineSortKey).is_feature_constant(),
                    _ => false,
                };
                let mut used_delta = false;
                if let (Some(prev), Some(patched)) = (prev_layer, patched_slice)
                    && const_sort_key
                {
                    self.with_tiles(resolved, &ctx, src, layer, (w, h, viewport_clip), |tiles| {
                        let tile_order: Vec<RenderTile> = tiles.iter().map(|tf| tf.tile).collect();
                        if let Some((base, existing_tombstones)) = prev.delta_base(&tile_order) {
                            let mut tombstones: hash::HashSet<(RenderTile, usize)> =
                                existing_tombstones.cloned().unwrap_or_default();
                            for &(tid, feat_idx) in patched {
                                for &rt in &tile_order {
                                    if rt.canonical == tid {
                                        tombstones.insert((rt, feat_idx));
                                    }
                                }
                            }
                            if tombstones.len() <= 64 {
                                let mut subset: Vec<(RenderTile, usize)> = tombstones.iter().copied().collect();
                                let rank =
                                    |tile: RenderTile| tile_order.iter().position(|&t| t == tile).unwrap_or(usize::MAX);
                                // Bounded to <= 64 items; insertion sort avoids a dedicated ipnsort instantiation.
                                for i in 1..subset.len() {
                                    let item = subset[i];
                                    let key = (rank(item.0), item.1);
                                    let mut j = i;
                                    while j > 0 && (rank(subset[j - 1].0), subset[j - 1].1) > key {
                                        subset[j] = subset[j - 1];
                                        j -= 1;
                                    }
                                    subset[j] = item;
                                }
                                next_index.begin_delta_layer(layer, viewport_clip, base, tile_order, tombstones);
                                render::query_vector_layer(
                                    layer,
                                    &ctx,
                                    tiles,
                                    viewport_clip,
                                    Some(&subset),
                                    &mut next_index,
                                );
                                used_delta = true;
                            }
                        }
                    });
                }
                if !used_delta {
                    if layer.layer_type() == &LayerType::Symbol {
                        if let Some(si) = rf.placed.leaders[layer.layout_zoom_group_index()]
                            && let Some(boxes) = rf.placed.queries.as_ref().and_then(|rows| rows.get(si))
                        {
                            let buckets = &rf.placed.layers[si].1;
                            next_index.begin_layer(layer, viewport_clip);
                            next_index.symbols(&ctx, (w, h), buckets, boxes, &|bi| {
                                let (tile, layers, _) = resolved.layers.get(bi)?;
                                debug_assert_eq!(*tile, buckets[bi].tile);
                                self.source_layer(src, layer, layers.as_ref())
                            });
                        }
                    } else {
                        next_index.begin_layer(layer, viewport_clip);
                        self.with_tiles(resolved, &ctx, src, layer, (w, h, viewport_clip), |tiles| {
                            render::query_vector_layer(layer, &ctx, tiles, viewport_clip, None, &mut next_index);
                        });
                    }
                }
                if let Some(built) = next_index.finish_layer() {
                    next_query_layers[i] = Some(built);
                }
            }
            next_index.finish();
            rf.query_layers = Some(next_query_layers);
            self.feature_index = Some(next_index);
        } else {
            rf.query_layers = None;
            self.feature_index = None;
        }
        *pixels = target.px;
        let update = FrameUpdate { shift: std::mem::take(&mut rf.shift), rects };
        let rgba = FrameOutput::Retained(Rc::clone(&rf.pixels), Some(update));
        rf.dirty = None;
        rf.dirty_sources.clear();
        rf.dirty_query_layers.clear();
        self.retained_frame = Some(rf);
        self.last_frame_used_depth = false;
        rgba
    }

    fn rebuild_transform(&mut self) {
        self.retain_for_pan = false;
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
            None => Transform::new(v.center, zoom, v.bearing, w, h, v.pixel_ratio),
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
                src.buckets.get_mut().clear();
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
            for buckets in src.buckets.get_mut().values() {
                buckets.borrow_mut().retain(|key, _| !matches!(key, render::BucketKey::Symbol { .. }));
            }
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
        let tiled = self.tiled();
        let prev_view = match &self.projected {
            Some(ActiveProjection::Globe { view: v, .. }) => Some(*v),
            None => Some(self.view),
            Some(ActiveProjection::Projected(..)) => None,
        };
        if prev_view == Some(view) {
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
        let old_transform = same_pan_params.then(|| self.transform.clone());
        let saved_rf = if same_pan_params { self.retained_frame.take() } else { None };
        self.sync_pixel_ratio(view.pixel_ratio);
        self.clock += 1;
        self.apply_style_projection(view);
        if let Some(old_t) = old_transform
            && self.projected.is_none()
            && let Some(shift) = self.scroll_blit_shift(&old_t)
            && self.scroll_blit_layers_eligible()
        {
            self.retain_for_pan = true;
            if let Some(rf) = saved_rf {
                let _ = self.try_scroll_blit(rf, shift);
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
                if matches!(&src.data, Data::Tiled(tj) if tj.uses_ratio) {
                    if src.ty == "raster" {
                        swapped_raster = true;
                    }
                    std::mem::swap(&mut src.tiles, &mut src.other_density);
                    src.clear_derived();
                }
            }
            if swapped_raster {
                self.raster_fades = None;
            }
        }
    }

    /// Override `["global-state", ...]` values for subsequent renders. Keys absent from `state`
    /// still fall back to the style's declared `state` defaults; `None` restores all defaults.
    /// GeoJSON source filters and cluster properties read `global-state` as null, as in GL JS.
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
                Some(keys) => (
                    intersects(&keys.filter) || intersects(&keys.layout),
                    intersects(&keys.visibility),
                    intersects(&keys.paint),
                ),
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
                for tile_buckets in src.buckets.get_mut().values() {
                    tile_buckets.borrow_mut().retain(|k, _| !layouts.contains(&k.layout_group()));
                }
                src.buckets.get_mut().retain(|_, tile_buckets| !tile_buckets.borrow().is_empty());
            }
        }
        for (source, layouts) in invalidated_rounded {
            if let Some(src) = self.sources.get_mut(&source) {
                for tile_buckets in src.buckets.get_mut().values() {
                    tile_buckets.borrow_mut().retain(
                        |k, _| !matches!(k, render::BucketKey::RoundedFill { layout, .. } if layouts.contains(layout)),
                    );
                }
                src.buckets.get_mut().retain(|_, tile_buckets| !tile_buckets.borrow().is_empty());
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

    /// Apply an edit that changes something. `changed` lists the edited features if they are few
    /// enough to redraw on their own. A size that reads the state moves the painted extent, so
    /// both the old and the new one are recorded.
    fn edit_feature_states(
        &mut self,
        changed: Option<&[FeatureStateKey]>,
        edit: impl FnOnce(&mut render::FeatureStates),
    ) {
        if let Some(changed) = changed
            && self.has_feature_state_size_layer(changed)
        {
            // On failure this drops the retained frame, and the second pass falls back.
            let _ = self.record_feature_state_dirty(changed);
        }
        edit(&mut self.feature_states);
        self.seen_interactive_edit = true;
        if !changed.is_some_and(|changed| self.record_feature_state_dirty(changed)) {
            self.invalidate_frame();
        }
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
            let src = self
                .sources
                .get_mut(id)
                .filter(|s| matches!(s.ty.as_str(), "vector" | "geojson" | "raster" | "raster-dem" | "image"));
            let src = src.ok_or_else(|| Error::Unsupported(format!("no source {id:?} to export")))?;
            self.output_space = None;
            if src.ty == "vector" && !src.all_layers {
                // Decoded with the style's layers only.
                src.all_layers = true;
                src.clear_tiles();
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
        match src.ty.as_str() {
            "vector" | "geojson" if warp.is_empty() => Ok(vec![]),
            "vector" | "geojson" => Ok(self.export_vector(&id, src, &warp)),
            _ if warp.is_empty() => encode_png(&vec![0; w * h * 4], w as u32, h as u32),
            "raster-dem" => {
                let rgba = crop(self.export_dem(src, &warp), warp.size[0], warp.margin);
                encode_png(&rgba, w as u32, h as u32)
            }
            _ => {
                // The Mercator picture of the source, warped.
                let layer =
                    style::Style::parse(serde_json::json!({"layers": [{"id": id, "type": "raster", "source": id}]}))
                        .layers
                        .remove(0);
                let t = &self.transform;
                let (mw, mh) =
                    ((t.width * t.pixel_ratio).round() as usize, (t.height * t.pixel_ratio).round() as usize);
                let mut picture = render::raster::Target::new(mw, mh);
                let ctx = self.ctx();
                if let Some(params) = render::raster_layer::RasterParams::new(&layer, &ctx) {
                    self.draw_raster(&mut picture, &params, &ctx, src, 0, None);
                }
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
            properties: expression::Properties,
            rings: Vec<Vec<[f64; 2]>>,
            segment: f64,
            id: Option<u64>,
        }
        let mut layers: Vec<mvt::Layer> = Vec::new();
        let mut cut = hash::IndexMap::<(usize, String), CutPolygon>::default();
        for (rt, tl, _) in self.tile_layers(src) {
            let n = (1u64 << rt.canonical.z) as f64;
            let segment = 1.0 / n / 32.0;
            let (ox, oy) = (rt.wrap as f64 * n + rt.canonical.x as f64, rt.canonical.y as f64);
            for l in tl.iter().flat_map(|ls| ls.iter()) {
                let name = if src.ty == "geojson" { id } else { &l.name };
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
                        let key = expression::Value::Object(props.clone()).to_json().to_string();
                        let id = f.id.as_ref().and_then(mvt::FeatureId::wire_id);
                        let entry = cut.entry((index, key)).or_insert_with(|| CutPolygon {
                            properties: expression::Properties::Object(props),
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
        for ((index, _), polygon) in cut {
            // A feature for each polygon of the union, so that separate features stay apart.
            for shape in union(polygon.rings) {
                let geometry = warp.project(mvt::GeomType::Polygon, shape, polygon.segment, EXTENT, BUFFER);
                if !geometry.is_empty() {
                    layers[index].features.push(mvt::Feature {
                        id: polygon.id.map(mvt::FeatureId::Mvt),
                        ty: mvt::GeomType::Polygon,
                        properties: polygon.properties.clone(),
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
            let slices = src.slice_last_used.get_mut();
            // Break ties deterministically when a view spans several parents.
            let parent = if keep_parent {
                slices
                    .iter()
                    .filter(|&(&(id, _), &ticket)| {
                        ticket == self.clock && matches!(src.tiles.get(&id), Some(Some(TileData::Vector(_))))
                    })
                    .map(|(&(id, _), _)| id)
                    .min()
            } else {
                None
            };
            src.other_density.clear();
            src.tiles.retain(|id, _| Some(*id) == parent);
            src.stale_tiles.retain(|id| Some(*id) == parent);
            src.last_used.get_mut().retain(|id, _| Some(*id) == parent);
            src.clear_derived();
        }
    }

    /// Drops the least recently needed tiles of each source beyond `MAX_CACHED_TILES`, with
    /// everything built from them. Tiles needed by ticket `oldest` or later stay; 0 (no tickets)
    /// keeps only those of the current view.
    fn evict(&mut self, oldest: u64) {
        let keep_since = if oldest == 0 { self.clock } else { oldest.min(self.clock) };
        for src in self.sources.values_mut() {
            let evicted = evict_old(src.last_used.get_mut(), keep_since);
            let slices = src.slice_last_used.get_mut();
            if !evicted.is_empty() {
                src.tiles.retain(|id, _| !evicted.contains(id));
                src.other_density.retain(|id, _| !evicted.contains(id));
                src.stale_tiles.retain(|id| !evicted.contains(id));
                slices.retain(|(data, _), _| !evicted.contains(data));
            }
            // A child can own a full set of geometry buckets even when
            // every child uses the same cached parent tile.
            let expired = evict_old(slices, keep_since);
            #[cfg(test)]
            cache_profile::record(|c| c.tile_evictions += evicted.len());
            if evicted.is_empty() && expired.is_empty() {
                continue;
            }
            let keep = |data, tile| !evicted.contains(&data) && !expired.contains(&(data, tile));
            src.vector_layers.get_mut().retain(|&(data, tile, _), _| keep(data, tile));
            src.geojson_tile_rows.get_mut().retain(|&tile, _| keep(tile, tile));
            src.buckets.get_mut().retain(|&(data, tile, _), _buckets| {
                let retain = keep(data, tile);
                #[cfg(test)]
                if !retain {
                    cache_profile::record(|c| c.bucket_evictions += _buckets.borrow().len());
                }
                retain
            });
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
                for buckets in source.buckets.get_mut().values() {
                    buckets.borrow_mut().retain(|key, _| !matches!(key, render::BucketKey::Symbol { .. }));
                }
                source.buckets.get_mut().retain(|_, buckets| !buckets.borrow().is_empty());
            }
        }
    }

    /// Source IDs and raw attribution HTML in order of first visible layer.
    /// Visibility depends on zoom and layout, not pixel coverage or tile availability.
    /// Read this with the same view and state as the rendered image.
    pub fn attributions(&self) -> Vec<Attribution<'_>> {
        if self.export.is_some()
            || self.active_warp().is_some_and(|w| w.is_empty())
            || !self.sources.values().any(|s| s.attribution.is_some())
        {
            return Vec::new();
        }
        let ctx = self.eval_context(self.transform.zoom);
        let mut seen = hash::HashSet::default();
        self.style
            .layers
            .iter()
            .filter_map(|layer| {
                let id = layer.source()?;
                let html = self.sources.get(id)?.attribution.as_deref()?;
                if matches!(
                    layer.layer_type(),
                    LayerType::Background | LayerType::FillExtrusion | LayerType::Unsupported(_)
                ) || seen.contains(id)
                    || layer.is_hidden(&ctx)
                    || html.trim().is_empty()
                {
                    return None;
                }
                seen.insert(id);
                Some(Attribution { source: id, html })
            })
            .collect()
    }

    /// Serialize individual attributions for hosts that exchange JSON.
    pub fn attributions_json(&self) -> String {
        serde_json::to_string(&self.attributions()).expect("string fields are serializable")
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
        let raster = matches!(src.ty.as_str(), "raster" | "raster-dem");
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
        let maxzoom = if src.ty == "vector" {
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
        let mut tiles = if src.ty == "raster" && self.projected.is_none() && margin > 0.0 {
            // Within a millionth of a pixel of the centers, in case one is on a tile's edge.
            let e = margin + 0.5 - 1e-6;
            // The target's size (`render`), whole pixels.
            let (w, h) = ((t.width * t.pixel_ratio).round(), (t.height * t.pixel_ratio).round());
            let off = t.aligned_offset();
            t.covering_tiles_of(cover_z, [e, e, w - e, h - e], [-off[0], -off[1]])
        } else if src.ty == "raster-dem" {
            t.covering_tiles(cover_z)
        } else {
            // The view of one tile is computed from the longitude and latitude of its center, and its
            // rounded edges often lie just inside a neighbor. Leave out what a millionth of a tile
            // (under 1/1000 pixel) reaches: it shows nothing, but costs a tile to load and lay out.
            let e = 1e-6 * t.world_size / (1u64 << cover_z) as f64 * t.pixel_ratio;
            let (w, h) = (t.width * t.pixel_ratio, t.height * t.pixel_ratio);
            t.covering_tiles_of(cover_z, [e, e, w - e, h - e], [0.0; 2])
        };
        // A projected view's rasters are drawn in the Mercator picture, and `composite` reads it within
        // a pixel (bilinearly) of the Mercator position of each output pixel: the tiles there, for the
        // pixels inside the margin. The pad (CSS pixels) has room for the picture's turn by a bearing.
        if let Some(warp) = self.active_warp().filter(|w| src.ty == "raster" && w.margin > 0) {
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
        if parent.is_none() && src.ty == "vector" {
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
                    if src.ty == "vector" {
                        add(tile, p);
                    } else {
                        add(RenderTile { canonical: p, overscaled_z: p.z, wrap: t.wrap }, p);
                    }
                }
            }
        } else if let Some(p) = parent {
            if src.ty == "vector" {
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
        let sparse = src.ty == "vector" && tj.sparse;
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
            self.glyph_urls.get_mut().clear();
            *self.glyph_plan.get_mut() = None;
            self.invalidate_placement();
        }
    }

    /// Let the host draw ideographs, kana and Hangul with the device's fonts, as GL JS does by default
    /// (`local_glyph_needs` / `provide_local_glyphs`), instead of listing them for download.
    pub fn set_local_ideographs(&mut self, enabled: bool) {
        if self.glyphs.local_ideographs() != enabled {
            self.glyphs.set_local_ideographs(enabled);
            self.glyph_urls.get_mut().clear();
            *self.glyph_plan.get_mut() = None;
            self.invalidate_placement();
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

    fn glyphs_arrived(&mut self) {
        if let Some(fades) = &mut self.fades
            && fades.waiting_for_glyphs
        {
            self.retained_frame = None;
            fades.placed = None;
        } else {
            self.invalidate_placement();
        }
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
        ctx.text_quality = self.text_quality;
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
                                VectorLayers::Ready(Rc::new(vec![layer]))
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
            targets.iter().any(|(id, _, _)| self.sources.get(id).is_some_and(|src| src.ty == "raster"))
        }) || self.sources.values().any(|src| {
            matches!(&src.data, Data::Image { url: u, texture, .. } if u == url && (texture.is_none() || src.stale))
        })
    }

    /// Whether [`Renderer::provide_decoded`] would use host-decoded pixels for a requested
    /// elevation (`raster-dem`) tile at `url`. Only simple lossless WebP (`VP8L`) bytes accept
    /// host pixels, to preserve exact elevation channel bits.
    pub fn wants_dem_pixels(&self, url: &str) -> bool {
        self.requested.borrow().get(url).is_some_and(|targets| {
            targets.iter().any(|(id, _, _)| self.sources.get(id).is_some_and(|src| src.ty == "raster-dem"))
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
        if glyph_key.is_some()
            && let Some(fades) = &mut self.fades
            && fades.waiting_for_glyphs
        {
            self.retained_frame = None;
            fades.placed = None;
        } else if glyph_key.is_some() {
            // Registered PBF ranges cannot change pixels below the first symbol.
            // A shared URL that also supplies scene data invalidates those below.
            self.invalidate_placement();
        } else {
            self.invalidate_frame();
        }
        let mut changed = self.sprites.provide(url, bytes);
        // Glyph ranges are recognized from the last `needs()` (evaluating text is costly).
        #[cfg(feature = "font-faces")]
        self.glyphs.provide_font(url, bytes);
        if let Some((key, wanted)) = glyph_key {
            self.glyphs.provide(key, &wanted, bytes);
        }
        let requested = self.requested.get_mut().remove(url).unwrap_or_default();
        for (id, src) in self.sources.iter_mut() {
            if src.stale
                && let Some((_, config)) = src.origin.as_ref().filter(|(u, _)| u == url)
            {
                let next = config.load(bytes, self.style.script_check(), &mut src.attribution);
                src.refresh(next);
                changed = true;
                continue;
            }
            match &mut src.data {
                Data::Pending(u, config) if u == url => {
                    changed = true;
                    src.data = config.load(bytes, self.style.script_check(), &mut src.attribution);
                }
                Data::Tiled(tj) => {
                    for &(_, t, hidpi) in requested.iter().filter(|(s, _, _)| s == id) {
                        // Concurrent renders can switch density while the host fetches this URL.
                        let (tiles, other) = if hidpi != (self.view.pixel_ratio > 1.0) && tj.uses_ratio {
                            (&mut src.other_density, &mut src.tiles)
                        } else {
                            (&mut src.tiles, &mut src.other_density)
                        };
                        if src.stale_tiles.remove(&t) {
                            // Drop what was built from the expired tile, in either density.
                            other.remove(&t);
                            src.slice_last_used.get_mut().retain(|&(data, _), _| data != t);
                            src.vector_layers.get_mut().retain(|&(data, _, _), _| data != t);
                            src.geojson_tile_rows.get_mut().remove(&t);
                            src.buckets.get_mut().retain(|&(data, _, _), _| data != t);
                        } else if tiles.contains_key(&t) {
                            continue;
                        }
                        changed = true;
                        // A missing non-sparse vector tile is empty. A missing raster
                        // tile lets a parent show through, while an empty raster response
                        // (HTTP 204) is a transparent tile.
                        // A DEM tile that fails to decode also lets a parent show through.
                        let raster = src.ty == "raster" || src.ty == "raster-dem";
                        let decoded = match (src.ty.as_str(), bytes) {
                            (_, Some([])) if raster => Some(TileData::Raster(Rc::new(image::Texture::new(
                                &image::Image { w: 1, h: 1, data: vec![0; 4] },
                                true,
                            )))),
                            ("raster", Some(b)) => pixels
                                .map(|p| image::Texture::from_decoded(p, true))
                                .or_else(|| image::Texture::decode_tile(b))
                                .map(|t| TileData::Raster(Rc::new(t))),
                            ("raster-dem", Some(b)) => pixels
                                .filter(|_| is_simple_lossless_webp(b))
                                .and_then(|p| render::dem::Dem::from_decoded(p, tj.encoding.as_str(), src.dem_factors))
                                .or_else(|| {
                                    image::Image::decode(b)
                                        .and_then(|i| render::dem::Dem::new(&i, tj.encoding.as_str(), src.dem_factors))
                                })
                                .map(|d| TileData::Dem(Rc::new(d))),
                            ("vector", None) if tj.sparse => None,
                            _ if raster => None,
                            _ => {
                                let used = |name: &str| {
                                    if src.all_layers {
                                        Some(&PropertyKeys::All)
                                    } else {
                                        src.requirements.get(name).map(|req| &req.keys)
                                    }
                                };
                                Some(TileData::Vector(Rc::new(
                                    bytes.and_then(|b| mvt::decode_selected(b, used)).unwrap_or_default(),
                                )))
                            }
                        };
                        tiles.insert(t, decoded);
                        stamp(src.last_used.get_mut(), t, self.clock);
                    }
                }
                Data::Image { url: u, texture, .. } if u == url && (texture.is_none() || src.stale) => {
                    changed = true;
                    src.stale = false;
                    // Image sources are uploaded without mipmaps.
                    let decode = |b| image::Image::decode(b).map(|i| image::Texture::new(&i, false));
                    let next = pixels.map(|p| image::Texture::from_decoded(p, false)).or_else(|| decode(bytes?));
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
        let (w, h) = ((t.width * t.pixel_ratio).round() as usize, (t.height * t.pixel_ratio).round() as usize);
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
        self.paint_transitions.settle();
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
            self.invalidate_frame();
        }
        match now_ms {
            Some(ms) => self.paint_transitions.advance(ms),
            None => self.paint_transitions.settle(),
        }
        let paint_pending = now_ms.is_some() && !self.paint_transitions.is_empty();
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

    /// Release the waiting output of a cancelled draw on a retained renderer.
    #[doc(hidden)]
    pub fn discard_base(&mut self, ticket: u64) {
        if self.prepared_base.as_ref().is_some_and(|base| base.ticket == ticket) {
            self.prepared_base = None;
        }
    }

    /// Paint the portion below labels while a static tile waits for glyphs.
    #[doc(hidden)]
    pub fn prepare_base(&mut self) -> bool {
        // A pixel-only prefix cannot replay the geometry into a captured scene.
        #[cfg(feature = "scene-capture")]
        if self.scene_capture {
            return false;
        }
        if !self.tiled()
            || self.projected.is_some()
            || self.export.is_some()
            || self.queries_enabled
            || !self.paint_transitions.is_empty()
            || self.fades.is_some()
            || self.raster_fades.is_some()
            || self.prepared_base.is_some()
            || (self.view.width as f64 * self.view.pixel_ratio).round()
                * (self.view.height as f64 * self.view.pixel_ratio).round()
                > 1_048_576.
            || !self.frame_needs().glyph_only
        {
            return false;
        }
        let ctx = self.eval_context(self.transform.zoom);
        // Heatmaps carry state across layers that a pixel snapshot cannot restore.
        let mut stop = None;
        for (i, layer) in self.style.layers.iter().enumerate() {
            if layer.is_hidden(&ctx) {
                continue;
            }
            match layer.layer_type() {
                LayerType::Symbol => {
                    stop.get_or_insert(i);
                }
                LayerType::Heatmap => return false,
                _ => {}
            }
        }
        let Some(stop) = stop.filter(|i| *i > 0) else { return false };
        // Another renderer may have started since this draw reserved its frame.
        // Never allocate a second waiting output or queue behind the first one.
        let reservation = self
            .output_space
            .as_mut()
            .and_then(std::cell::OnceCell::get_mut)
            .and_then(|space| space.reservation.take())
            .or_else(OutputReservation::acquire);
        let Some(reservation) = reservation else { return false };
        self.render_inner(None, None, None, Some((stop, reservation))).is_ok() && self.prepared_base.is_some()
    }

    fn render_inner(
        &mut self,
        evict_before: Option<u64>,
        animation: Option<(&mut symbol::fade::Fades, f64)>,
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
        let space = self.output_space.take().and_then(std::cell::OnceCell::into_inner);
        let mut index = self.queries_enabled.then(|| Box::new(FeatureIndex::new(self.screen_camera())));
        #[cfg(feature = "scene-capture")]
        let mut scene: Option<Scene> = None;
        if let Some(w) = self.active_warp().filter(|w| w.is_empty()) {
            if let Some((fades, _)) = animation {
                *fades = Default::default();
            }
            let len = (w.size[0] - 2 * w.margin) * (w.size[1] - 2 * w.margin) * 4;
            self.feature_index = index;
            #[cfg(feature = "scene-capture")]
            {
                self.captured_scene = None;
            }
            return Ok(FrameOutput::Owned(vec![0; len]));
        }
        if let Some(oldest) = evict_before {
            self.evict(oldest);
        }
        let t = &self.transform;
        let visible_ctx = self.eval_context(t.zoom);
        let mut visible: Vec<bool> = self.style.layers.iter().map(|l| !l.is_hidden(&visible_ctx)).collect();
        // In a projected view the Mercator picture (rasters and DEMs) is warped into `out` before
        // each layer drawn directly (and at the end); those layers are drawn with `out_ctx`.
        let warp = self.active_warp().cloned();
        let has_heatmap =
            self.style.layers.iter().zip(&visible).any(|(l, v)| *v && l.layer_type() == &LayerType::Heatmap);
        // Resolve sources and place labels on the padded view. Only the drawing
        // camera loses the margin. Heatmaps still need their surrounding samples.
        let compact = warp.is_none() && self.view.margin != 0 && !has_heatmap;
        let compact_projected = warp.as_ref().is_some_and(|w| w.margin != 0) && !has_heatmap;
        let draw_warp = match &warp {
            Some(w) if compact_projected => Some(Rc::new(w.without_margin())),
            other => other.clone(),
        };
        let inner_view = compact.then(|| {
            let mut view = t.clone();
            view.set_margin(0);
            view
        });
        let t = inner_view.as_ref().unwrap_or(t);
        let (w, h) = ((t.width * t.pixel_ratio).round() as usize, (t.height * t.pixel_ratio).round() as usize);
        let margin = if compact { 0 } else { (self.view.margin as f64 * t.pixel_ratio).round() as usize };
        let direct_raster = |l: &style::Layer| {
            warp.is_some()
                && l.layer_type() == &LayerType::Raster
                && l.source()
                    .and_then(|s| self.sources.get(s))
                    .is_some_and(|src| matches!(src.data, Data::Tiled(_) | Data::Image { .. }))
        };
        let direct = |l: &style::Layer| {
            warp.is_some()
                && (matches!(
                    l.layer_type(),
                    LayerType::Symbol
                        | LayerType::Fill
                        | LayerType::Line
                        | LayerType::Circle
                        | LayerType::Background
                        | LayerType::Heatmap
                        | LayerType::Hillshade
                        | LayerType::ColorRelief
                ) || direct_raster(l))
        };
        // The Mercator picture, unless a projected view has no layer drawn in it.
        let mercator_drawn = warp.is_none() || self.style.layers.iter().zip(&visible).any(|(l, v)| *v && !direct(l));
        #[cfg(feature = "scene-capture")]
        let capturing_scene = self.scene_capture;
        #[cfg(not(feature = "scene-capture"))]
        let capturing_scene = false;
        let settled_animations =
            !animation.as_ref().is_some_and(|(f, _)| f.pending) && self.paint_transitions.is_empty();
        let clear = {
            let ctx = self.ctx_for(t);
            let out_transform = draw_warp.as_ref().map(|w| t.reprojected(Rc::clone(w)));
            let out_ctx = out_transform.as_ref().map(|ot| self.ctx_for(ot));
            let out_ctx = out_ctx.as_ref().unwrap_or(&ctx);
            self.style.layers.first().filter(|l| visible[0] && l.layer_type() == &LayerType::Background).and_then(|l| {
                match &draw_warp {
                    None => render::background_clear(l, &ctx, w, h),
                    Some(dw) => render::background_clear(l, out_ctx, dw.size[0], dw.size[1]),
                }
            })
        };
        if !settled_animations {
            self.retained_frame = None;
        }
        if prepare.is_none()
            && prefix.is_none()
            && draw_warp.is_none()
            && !capturing_scene
            && settled_animations
            && self.dirty_region_eligible(w, h)
            && self.retained_frame.as_ref().is_some_and(|rf| {
                rf.w == w
                    && rf.h == h
                    && (index.is_none() || rf.query_layers.is_some())
                    && (animation.is_none() || rf.dirty_symbol_layers.is_empty())
            })
        {
            let mut rf = self.retained_frame.take().unwrap();
            let mut rects = rf.dirty.take().unwrap_or_default();
            let dirty_symbol_layers = std::mem::take(&mut rf.dirty_symbol_layers);
            let symbols_ok = dirty_symbol_layers.is_empty()
                || self.update_dirty_symbols(&mut rf, &mut rects, &dirty_symbol_layers, w, h);
            if symbols_ok {
                let dirty_sources = std::mem::take(&mut rf.dirty_sources);
                let dirty_query_layers = std::mem::take(&mut rf.dirty_query_layers);
                return Ok(self.render_dirty_regions(
                    rf,
                    rects,
                    dirty_sources,
                    dirty_query_layers,
                    &visible,
                    clear,
                    raster_animation,
                    index,
                ));
            }
        }
        self.retained_frame = None;
        let t = inner_view.as_ref().unwrap_or(&self.transform);
        let ctx = self.ctx_for(t);
        let out_transform = draw_warp.as_ref().map(|w| t.reprojected(Rc::clone(w)));
        let out_ctx = out_transform.as_ref().map(|ot| self.ctx_for(ot));
        let out_ctx = out_ctx.as_ref().unwrap_or(&ctx);
        // A cached pixel prefix has no geometry for picking or scene capture.
        let background =
            animation.as_ref().filter(|_| index.is_none() && !capturing_scene).and_then(|(f, _)| f.background.as_ref());
        let start = prefix.as_ref().map_or_else(|| background.map_or(0, |(i, _)| *i), |base| base.next_layer);
        // A heatmap can still need its margin, or a fade can supply pixels.
        // Drop a mismatched reservation before allocating any other target.
        let [ow, oh] = draw_warp.as_ref().map_or([w, h], |dw| dw.size);
        let mut reserved = space.filter(|v| background.is_none() && v.pixels.capacity() == ow * oh);
        // Restore pixels only in the final drawing target. The intermediate
        // Mercator picture may have a different resolution and margin.
        let mut output = |w, h| match background {
            Some((_, pixels)) => render::raster::Target::from_pixels(w, h, pixels.clone()),
            None => match reserved.take() {
                Some(FrameSpace { mut pixels, depth, .. }) => {
                    pixels.resize(w * h, clear.unwrap_or_default());
                    let mut target = render::raster::Target::from_pixels(w, h, pixels);
                    target.occ = depth;
                    target
                }
                None => render::raster::Target::cleared(w, h, clear.unwrap_or_default()),
            },
        };
        let mut target = if let Some(base) = prefix {
            render::raster::Target::from_pixels(w, h, base.pixels)
        } else if warp.is_none() {
            output(w, h)
        } else if mercator_drawn {
            render::raster::Target::new(w, h)
        } else {
            render::raster::Target::new(0, 0)
        };
        // Triangles skip the margin, which is cropped. Not the Mercator picture of a projected
        // view: the warp reads it around each output pixel.
        let inner =
            |t: &mut render::raster::Target, m: usize| t.clip = [m, m, t.w.saturating_sub(m), t.h.saturating_sub(m)];
        if warp.is_none() {
            inner(&mut target, margin);
        }
        let mut out = draw_warp.as_ref().map(|dw| {
            let mut o = output(dw.size[0], dw.size[1]);
            inner(&mut o, dw.margin);
            o
        });
        #[cfg(feature = "scene-capture")]
        if self.scene_capture {
            let (sw, sh) = out.as_ref().map_or((target.w, target.h), |o| (o.w, o.h));
            scene = Some(Scene::new(sw, sh));
        }
        let retain_after = prepare.is_none()
            && draw_warp.is_none()
            && !capturing_scene
            && settled_animations
            && self.dirty_region_eligible(w, h)
            && target.px.len() == w * h;
        let mut layer_max_pad: Vec<f64> = if retain_after {
            let mut v = vec![0.0; self.style.layers.len()];
            for slot in v.iter_mut().take(start) {
                *slot = f64::INFINITY;
            }
            v
        } else {
            Vec::new()
        };
        let mut frame = FrameTiles::default();
        let placement_transform =
            compact_projected.then(|| self.transform.reprojected(Rc::clone(warp.as_ref().unwrap())));
        let placement_ctx =
            if compact { Some(self.ctx()) } else { placement_transform.as_ref().map(|pt| self.ctx_for(pt)) };
        let placement_margin = if compact {
            self.transform.margin()
        } else if compact_projected {
            let pw = warp.as_ref().unwrap();
            pw.margin as f64 / pw.pixel_ratio
        } else {
            0.0
        };
        let mut placed = if prepare.is_some() {
            symbol::fade::Placed::default()
        } else {
            animation
                .as_ref()
                .and_then(|(f, _)| f.placed.clone())
                .unwrap_or_else(|| self.place_symbols(placement_ctx.as_ref().unwrap_or(out_ctx), &mut frame))
        };
        let mut save = None;
        if let Some((fades, time)) = animation {
            // Keep the unfaded placement until a resource or the camera
            // changes. Fades::update still runs every frame.
            if (fades.stationary || (self.glyph_preview && fades.waiting_for_glyphs)) && fades.placed.is_none() {
                fades.placed = Some(placed.clone());
            }
            fades.update(time, out_ctx.transform.zoom, &self.style, &mut placed);
            // A direct Globe has no intermediate picture to restore. Other
            // warps and heatmaps can require extra compositing state.
            // Limit the saved premultiplied output to 16 MiB.
            if ((fades.stationary && fades.pending) || (self.glyph_preview && fades.waiting_for_glyphs))
                && start == 0
                && index.is_none()
                && !capturing_scene
                && draw_warp.as_ref().is_none_or(|w| w.is_globe() && !mercator_drawn)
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
        let opaque_drawn = match &draw_warp {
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
        // In a projected view, layers drawn from vertices go straight into `out` (through `out_ctx`).
        // Rasters and DEMs are drawn in Mercator into `target`, which is warped into
        // `out` before the next layer drawn directly, and at the end.
        let mut warped_pending = false;
        // Without `keep_buckets`: the last layer drawing each (source, layout group)'s buckets.
        let mut last_bucket_use: HashMap<(&str, usize), (usize, bool)> = HashMap::default();
        if !self.keep_buckets {
            for (i, layer) in self.style.layers.iter().enumerate() {
                if visible[i]
                    && matches!(layer.layer_type(), LayerType::Fill | LayerType::Line)
                    && self.layer_opacity(layer) != Some(0.0)
                    && let Some(src) = layer.source()
                {
                    let entry = last_bucket_use.entry((src, layer.bucket_id)).or_default();
                    entry.0 = i;
                    entry.1 |= *layer.layer_type() == LayerType::Fill
                        && layer.paint_properties().is_set(crate::expression::style::Paint::FillRoundedCornerDistance);
                }
            }
        }
        // Anti-alias non-globe projection domain boundaries once immediately after the last visible
        // surface layer (non-`Circle` / non-`Symbol`), so interleaved surface layers above earlier
        // markers are still covered while top markers/labels stay crisp and unclipped.
        let boundary_aa_before =
            draw_warp.as_ref().filter(|w| !w.is_globe() && !w.all_valid && !w.is_empty()).and_then(|_| {
                self.style.layers.iter().enumerate().skip(start).rev().find_map(|(idx, l)| {
                    (visible[idx] && !matches!(l.layer_type(), LayerType::Circle | LayerType::Symbol))
                        .then_some(idx + 1)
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
                && let (Some(wp), Some(o)) = (&draw_warp, &mut out)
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
            let direct = direct(layer);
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
            let blended_raster = warp.is_some()
                && raster.as_ref().is_some_and(|(_, _, blend)| *blend != render::raster::LayerBlend::Normal);
            if let (Some(wp), Some(o), true) = (&draw_warp, &mut out, (direct || blended_raster) && warped_pending) {
                wp.composite(&mut target, t, o);
                warped_pending = false;
            }
            if let (Some(wp), Some(o), Some((src, params, blend))) = (&draw_warp, &mut out, &raster)
                && matches!(src.data, Data::Tiled(_))
            {
                let mut resolved = self.resolve(src).0;
                let fades = match &mut raster_animation {
                    Some((rf, now_ms)) => {
                        rf.resolve_fades(i, &mut resolved, src, params.fade_duration, *now_ms, self.clock)
                    }
                    None => HashMap::default(),
                };
                let fade_refs: HashMap<TileId, render::raster_layer::ParentFade<'_>> = fades
                    .iter()
                    .map(|(&id, (parent_id, tex, t))| {
                        (id, render::raster_layer::ParentFade { tex: tex.as_ref(), parent_id: *parent_id, t: *t })
                    })
                    .collect();
                let tiles: Vec<_> = resolved
                    .iter()
                    .filter_map(|(_, id)| match src.tiles.get(id) {
                        Some(Some(TileData::Raster(tex))) => Some((*id, tex.as_ref())),
                        _ => None,
                    })
                    .collect();
                if *blend == render::raster::LayerBlend::Normal {
                    render::raster_layer::draw_direct_tiled(o, wp, &tiles, params, &fade_refs);
                } else {
                    let mut off = render::raster::Target { clip: o.clip, ..render::raster::Target::new(o.w, o.h) };
                    if render::raster_layer::draw_direct_tiled(&mut off, wp, &tiles, params, &fade_refs) {
                        o.composite(&off, 1.0, *blend);
                    }
                }
                continue;
            }
            if let (Some(wp), Some(o), Some((src, params, blend))) = (&draw_warp, &mut out, &raster)
                && let Data::Image { coordinates, texture: Some(Some(tex)), .. } = &src.data
            {
                let corners = coordinates.map(|c| [tile::mercator_x(c[0]), tile::mercator_y(c[1])]);
                let warp_params = image_warp(&corners);
                if *blend == render::raster::LayerBlend::Normal {
                    render::raster_layer::draw_direct_image(o, wp, corners, warp_params, tex, params);
                } else {
                    let mut off = render::raster::Target { clip: o.clip, ..render::raster::Target::new(o.w, o.h) };
                    if render::raster_layer::draw_direct_image(&mut off, wp, corners, warp_params, tex, params) {
                        o.composite(&off, 1.0, *blend);
                    }
                }
                continue;
            }
            if let (Some(wp), Some(o), Some((src, params, blend))) = (&draw_warp, &mut out, &raster)
                && blended_raster
            {
                // Draw alone into the Mercator picture, warp, then blend into the map.
                let ra = raster_animation.as_mut().map(|(rf, ms)| (&mut **rf, *ms));
                if self.draw_raster(&mut target, params, &ctx, src, i, ra) {
                    let mut off = render::raster::Target { clip: o.clip, ..render::raster::Target::new(o.w, o.h) };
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
                        && let Some(boxes) = placed.queries.as_ref().and_then(|rows| rows.get(i))
                        && let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s))
                    {
                        let resolved = frame.get(self, name, src);
                        index.begin_layer(layer, main.clip);
                        index.symbols(lctx, (lw, lh), &placed.layers[i].1, boxes, &|bi| {
                            let (tile, layers, _) = resolved.layers.get(bi)?;
                            debug_assert_eq!(*tile, placed.layers[i].1[bi].tile);
                            self.source_layer(src, layer, layers.as_ref())
                        });
                    }
                }
                continue;
            }
            if layer.layer_type() == &LayerType::Hillshade || layer.layer_type() == &LayerType::ColorRelief {
                if let Some(src) = layer.source().and_then(|s| self.sources.get(s)) {
                    let drawn = if let Some(wp) = &draw_warp {
                        self.draw_direct_dem_layer(main, wp, layer, lctx, src)
                    } else {
                        self.draw_dem_layer(main, layer, lctx, src, lw, lh)
                    };
                    warped_pending |= draw_warp.is_none() && warp.is_some() && drawn;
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
                if blend == render::raster::LayerBlend::Normal {
                    let drawn = self.draw_raster(main, &params, lctx, src, i, ra);
                    warped_pending |= warp.is_some() && drawn;
                } else {
                    let mut off = render::raster::Target { clip: main.clip, ..render::raster::Target::new(lw, lh) };
                    if self.draw_raster(&mut off, &params, lctx, src, i, ra) {
                        main.composite(&off, 1.0, blend);
                    }
                }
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
            let mut offscreen = (layer_opacity < 1.0 || blend != render::raster::LayerBlend::Normal)
                .then(|| render::raster::Target { clip, ..render::raster::Target::new(lw, lh) });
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
                let key = render::BucketKey::geometry(layer, lctx);
                for buckets in src.buckets.borrow().values() {
                    let mut cache = buckets.borrow_mut();
                    cache.remove(&key);
                    cache.retain(
                        |k, _| !matches!(k, render::BucketKey::Globe {layout,..} if *layout == layer.bucket_id),
                    );
                    if rounded {
                        cache.retain(|k, _| !matches!(k, render::BucketKey::RoundedFill {layout,..} if *layout == layer.bucket_id));
                    }
                }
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
        match (&draw_warp, &mut out) {
            (Some(wp), Some(o)) => {
                if warped_pending {
                    wp.composite(&mut target, t, o);
                }
                render::heatmap::reapply(o, &heatmaps);
                if boundary_aa_before.is_some() && !boundary_aa_done {
                    wp.apply_boundary_aa(o);
                }
                if let (Some(atmosphere), Some(ActiveProjection::Globe { view, .. })) =
                    (self.style.atmosphere.as_ref().or(self.paint_transitions.departing_atmosphere()), &self.projected)
                {
                    let mut env = expression::Environment::at_zoom(t.zoom);
                    if let Some(state) = &self.global_state {
                        env = env.with_global_state(state.clone());
                    }
                    let departing = self.style.atmosphere.is_none();
                    atmosphere.draw(o, view, wp, &env, &self.paint_transitions, departing, self.keep_buckets);
                }
            }
            _ => render::heatmap::reapply(&mut target, &heatmaps),
        }
        // Only drawing the raster layers tells us whether a crossfade started.
        // Reusing a snapshot of an active crossfade would freeze it.
        let retain_after = retain_after && !raster_animation.as_ref().is_some_and(|(rf, _)| rf.pending);
        if let Some(idx) = &mut index {
            idx.finish();
        }
        let dems = if retain_after { ctx.take_dem_tiles() } else { Default::default() };
        let query_layers =
            retain_after.then(|| index.as_deref().map(|idx| idx.snapshot_layers(self.style.layers.len()))).flatten();
        let (mut output, margin) = match (draw_warp, out) {
            (Some(warp), Some(out)) => (out, warp.margin),
            _ => (target, margin),
        };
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
        self.last_frame_used_depth = used_depth;
        self.feature_index = index;
        #[cfg(feature = "scene-capture")]
        {
            self.captured_scene = scene;
        }
        Ok(rgba)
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
        use render::raster_layer::{ParentFade, Quad, draw_quad};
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
        let mut resolved = self.resolve(src).0;
        let fades = match raster_animation {
            Some((rf, now_ms)) => {
                rf.resolve_fades(layer_index, &mut resolved, src, params.fade_duration, now_ms, self.clock)
            }
            None => HashMap::default(),
        };
        let masks = ctx.raster_masks(&resolved, w, h);
        let mut drawn = false;
        for (i, (rt, data_id)) in resolved.iter().enumerate() {
            if let Some(Some(TileData::Raster(tex))) = src.tiles.get(data_id) {
                drawn = true;
                let fade = fades.get(data_id).map(|(parent_id, parent_tex, t)| ParentFade {
                    tex: parent_tex,
                    parent_id: *parent_id,
                    t: *t,
                });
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
        let ramp = (layer.layer_type() == &LayerType::ColorRelief).then(|| render::dem::ColorRamp::new(layer, ctx));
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
        } else if let Some(ramp) = &ramp {
            render::dem::draw_direct_color_relief(target, warp, &tiles, ramp)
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
        let ramp = (layer.layer_type() == &LayerType::ColorRelief).then(|| render::dem::ColorRamp::new(layer, ctx));
        let resolved = self.resolve(src).0;
        // The resolved tiles of a source are fixed for one render, so the source id keys them.
        let dems = ctx.dem_tiles(layer.source().unwrap_or_default(), || {
            self.backfilled_dems(src, &resolved).into_iter().map(|d| d.map(render::dem::DemTile::new)).collect()
        });
        let masks = ctx.raster_masks(&resolved, w, h);
        let mut drawn = false;
        for (i, (t, _)) in resolved.iter().enumerate() {
            let Some(dem) = &dems[i] else { continue };
            drawn = true;
            let mask = masks.as_ref().map(|m| &m[i]);
            if let Some(params) = &hillshade {
                render::dem::draw_hillshade_tile(target, ctx, t, dem, params, mask);
            }
            if let Some(ramp) = &ramp {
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
