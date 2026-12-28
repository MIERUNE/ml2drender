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
mod sprite;
mod sprite_cache;
#[cfg(test)]
mod state_replay;
mod style;
mod supercluster;
mod symbol;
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

/// A resource the host must fetch and hand back via [`Renderer::provide`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Resource {
    /// URL as written in the style (or derived from it, e.g. a tile URL from a template).
    pub url: String,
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
    fn resolve(source: &TiledSource, doc: Option<&J>) -> Self {
        let meta = source.tile_json(doc);
        Self {
            encoding: meta.dem_encoding(),
            uses_ratio: meta.tiles.iter().any(|url| url.contains("{ratio}")),
            tiles: meta.tiles,
            minzoom: meta.min_zoom as u8,
            maxzoom: meta.max_zoom.clamp(0.0, tile::MAX_TILE_ZOOM as f64) as u8,
            tile_size: if meta.tile_size >= 1.0 { meta.tile_size } else { 512.0 },
            tms: meta.tms,
            sparse: meta.sparse,
            bounds: meta.bounds,
        }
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
        match (old.data, def.data) {
            (Data::Tiled(old_tj), Data::Tiled(new_tj)) if old.origin.is_none() && old_tj == new_tj => Self {
                #[cfg(feature = "render-tests")]
                paused_cover: None,
                ty: def.ty,
                dem_factors: def.dem_factors,
                data: Data::Tiled(new_tj),
                origin: None,
                stale: false,
                stale_tiles: old.stale_tiles,
                tiles: if can_reuse_tiles { old.tiles } else { HashMap::default() },
                other_density: if can_reuse_tiles { old.other_density } else { HashMap::default() },
                vector_layers: Default::default(),
                geojson_tile_rows: Default::default(),
                buckets: Default::default(),
                last_used: if can_reuse_tiles { old.last_used } else { Default::default() },
                slice_last_used: Default::default(),
                all_layers: can_reuse_tiles && old.all_layers,
                requirements: def.requirements,
            },
            (old_data @ Data::Tiled(_), Data::Pending(new_url, PendingConfig::TileJson(new_ov)))
                if old.origin.as_ref().is_some_and(|(u, config)| {
                    *u == new_url && matches!(config, PendingConfig::TileJson(ov) if *ov == new_ov)
                }) =>
            {
                Self {
                    #[cfg(feature = "render-tests")]
                    paused_cover: None,
                    ty: def.ty,
                    dem_factors: def.dem_factors,
                    data: old_data,
                    origin: old.origin,
                    stale: old.stale,
                    stale_tiles: old.stale_tiles,
                    tiles: if can_reuse_tiles { old.tiles } else { HashMap::default() },
                    other_density: if can_reuse_tiles { old.other_density } else { HashMap::default() },
                    vector_layers: Default::default(),
                    geojson_tile_rows: Default::default(),
                    buckets: Default::default(),
                    last_used: if can_reuse_tiles { old.last_used } else { Default::default() },
                    slice_last_used: Default::default(),
                    all_layers: can_reuse_tiles && old.all_layers,
                    requirements: def.requirements,
                }
            }
            (Data::Image { url: old_url, texture: Some(tex), .. }, Data::Image { url: new_url, coordinates, .. })
                if old_url == new_url =>
            {
                Self {
                    ty: def.ty,
                    dem_factors: def.dem_factors,
                    data: Data::Image { url: new_url, coordinates, texture: Some(tex) },
                    origin: None,
                    stale: old.stale,
                    stale_tiles: Default::default(),
                    tiles: HashMap::default(),
                    other_density: HashMap::default(),
                    vector_layers: Default::default(),
                    geojson_tile_rows: Default::default(),
                    buckets: Default::default(),
                    last_used: Default::default(),
                    #[cfg(feature = "render-tests")]
                    paused_cover: None,
                    slice_last_used: Default::default(),
                    all_layers: false,
                    requirements: def.requirements,
                }
            }
            (_, new_data) => Self::from_compiled(CompiledSource { data: new_data, ..def }),
        }
    }
}

impl PendingConfig {
    /// The source data in a downloaded document. `None` means it is missing.
    fn load(&self, bytes: Option<&[u8]>, check: &(dyn Fn(&str) -> bool + Sync)) -> Data {
        let Some(doc) = bytes.and_then(|b| serde_json::from_slice::<J>(b).ok()) else { return Data::Failed };
        match self {
            Self::GeoJson(config) => Data::GeoJson { index: Rc::new(config.build(doc, check, false)), inline: None },
            Self::TileJson(overrides) => Data::Tiled(TileJson::resolve(overrides, Some(&doc))),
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
        self.tiles.clear();
        self.other_density.clear();
        self.stale_tiles.clear();
        self.vector_layers.get_mut().clear();
        self.geojson_tile_rows.get_mut().clear();
        self.buckets.get_mut().clear();
        self.last_used.get_mut().clear();
        self.slice_last_used.get_mut().clear();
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

// Premultiplied settled frame retained across fixed-camera interactive edits.
// Never allocated on renderers that do not perform interactive edits or do not retain buckets.
struct RetainedFrame {
    pixels: Vec<[u8; 4]>,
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

fn diff_feature_states(
    a: &render::FeatureStates,
    b: &render::FeatureStates,
    limit: usize,
) -> Option<Vec<(String, Option<String>, String)>> {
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
        let data = match source.url.take() {
            // Even with inline templates, the TileJSON can supply other fields.
            Some(url) if !url.is_empty() => Data::Pending(url, PendingConfig::TileJson(Rc::new(source))),
            _ => Data::Tiled(TileJson::resolve(&source, None)),
        };
        (Self { ty: ty.into(), dem_factors, data, requirements: Default::default() }, promote)
    }

    fn from_source(
        source: VmSource,
        identity_proj: bool,
        script_check: &(dyn Fn(&str) -> bool + Sync),
    ) -> (Self, Option<PromoteId>) {
        let (ty, data) = match source {
            VmSource::Vector(src) => return Self::tiled("vector", src),
            VmSource::Raster(src) => return Self::tiled("raster", src),
            VmSource::RasterDem(src) => return Self::tiled("raster-dem", src),
            VmSource::GeoJson(src) => {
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
        (Self { ty, dem_factors: [1., 1., 1., 0.], data, requirements: Default::default() }, None)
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
                    src.tiles.clear();
                    src.other_density.clear();
                    src.vector_layers.get_mut().clear();
                    src.geojson_tile_rows.get_mut().clear();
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
        coalesce_dirty_rects(&mut rects);
        let area: usize = rects.iter().map(|r| (r[2] - r[0]) * (r[3] - r[1])).sum();
        if rects.len() > 8 || area > rf.w * rf.h / 2 {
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
                    if let Some(patched) = patched_features.as_deref() {
                        for &(tid, feat_idx) in patched {
                            for (tile, layers, _) in &resolved.layers {
                                if tile.canonical != tid {
                                    continue;
                                }
                                let Some(mvt_layer) = self.source_layer(src, layer, layers.as_ref()) else {
                                    continue;
                                };
                                let Some(f) = mvt_layer.features.get(feat_idx) else { continue };
                                match render::feature_layer_paint_pad_px(
                                    layer,
                                    &ctx,
                                    tile,
                                    mvt_layer.extent,
                                    feat_idx,
                                    f,
                                    transitioning,
                                ) {
                                    Ok(Some(p)) => max_pad = max_pad.max(p),
                                    Ok(None) => {}
                                    Err(()) => return false,
                                }
                            }
                        }
                    } else {
                        let total_features: usize = resolved
                            .layers
                            .iter()
                            .filter_map(|(_, layers, _)| self.source_layer(src, layer, layers.as_ref()))
                            .map(|l| l.features.len())
                            .sum();
                        if total_features > 256 {
                            return false;
                        }
                        for (tile, layers, _) in &resolved.layers {
                            let Some(mvt_layer) = self.source_layer(src, layer, layers.as_ref()) else {
                                continue;
                            };
                            for (feat_idx, f) in mvt_layer.features.iter().enumerate() {
                                match render::feature_layer_paint_pad_px(
                                    layer,
                                    &ctx,
                                    tile,
                                    mvt_layer.extent,
                                    feat_idx,
                                    f,
                                    transitioning,
                                ) {
                                    Ok(Some(p)) => max_pad = max_pad.max(p),
                                    Ok(None) => {}
                                    Err(()) => return false,
                                }
                            }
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
    fn has_feature_state_size_layer(&self, changed: &[(String, Option<String>, String)]) -> bool {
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
    fn record_feature_state_dirty(&mut self, changed: &[(String, Option<String>, String)]) -> bool {
        if changed.is_empty() {
            return true;
        }
        if changed.len() > 8 {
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
            let mut push_feature = |tile: &RenderTile,
                                    extent: u32,
                                    feat_idx: usize,
                                    f: &mvt::Feature,
                                    rects: &mut Vec<[usize; 4]>|
             -> bool {
                if extent == 0 {
                    return true;
                }
                let pad_px = match const_pad {
                    Some(pad) => pad,
                    None => {
                        match render::feature_layer_paint_pad_px(layer, &ctx, tile, extent, feat_idx, f, transitioning)
                        {
                            Ok(Some(pad)) => {
                                observed_pad = observed_pad.max(pad);
                                pad
                            }
                            Ok(None) => return true,
                            Err(()) => return false,
                        }
                    }
                };
                let Some((min, max)) = f.geometry.bounds() else {
                    return true;
                };
                if track_query {
                    let pair = (tile.canonical, feat_idx);
                    if !query_patched.contains(&pair) {
                        query_patched.push(pair);
                    }
                }
                let scale = render::EXTENT / extent as f64;
                let to_world = ctx.tile_to_world(tile);
                let corners = [
                    [min[0] as f64 * scale, min[1] as f64 * scale],
                    [max[0] as f64 * scale, min[1] as f64 * scale],
                    [max[0] as f64 * scale, max[1] as f64 * scale],
                    [min[0] as f64 * scale, max[1] as f64 * scale],
                ]
                .map(|p| {
                    let wp = to_world(p);
                    [wp[0] + tr[0], wp[1] + tr[1]]
                });
                Self::push_world_dirty_rect(t, corners, pad_px, w, h, rects)
            };

            let total_features: usize = resolved
                .layers
                .iter()
                .filter_map(|(_, layers, _)| self.source_layer(src, layer, layers.as_ref()))
                .map(|l| l.features.len())
                .sum();
            if total_features <= 256 || resolved.layers.len() > u16::MAX as usize {
                let target_mvt_ids: Vec<u64> = if layer.promote_id.is_none() {
                    target_ids.iter().filter_map(|id| id.parse::<u64>().ok()).collect()
                } else {
                    Vec::new()
                };
                for (tile, layers, _) in &resolved.layers {
                    let Some(mvt_layer) = self.source_layer(src, layer, layers.as_ref()) else { continue };
                    for (feat_idx, f) in mvt_layer.features.iter().enumerate() {
                        let matched = match (&layer.promote_id, &f.id) {
                            (None, Some(mvt::FeatureId::Mvt(n))) => target_mvt_ids.contains(n),
                            _ => mvt_feature_state_key(layer, f).is_some_and(|key| target_ids.contains(&key.as_ref())),
                        };
                        if matched && !push_feature(tile, mvt_layer.extent, feat_idx, f, &mut rects) {
                            return false;
                        }
                    }
                }
            } else {
                let index_key: TileIdIndexKey =
                    (src_id.to_owned(), src_layer.map(str::to_owned), layer.promote_id.clone());
                let id_index = rf.tile_id_indexes.entry(index_key).or_insert_with(|| {
                    let mut mvt = HashMap::default();
                    let mut strings = HashMap::default();
                    for (tile_idx, (_, layers, _)) in resolved.layers.iter().enumerate() {
                        let Some(mvt_layer) = self.source_layer(src, layer, layers.as_ref()) else { continue };
                        let Ok(t_idx) = u16::try_from(tile_idx) else { continue };
                        for (feat_idx, f) in mvt_layer.features.iter().enumerate() {
                            let Ok(f_idx) = u32::try_from(feat_idx) else { continue };
                            match (&layer.promote_id, &f.id) {
                                (None, Some(mvt::FeatureId::Mvt(n))) => {
                                    mvt.entry(*n).or_insert_with(Vec::new).push((t_idx, f_idx));
                                }
                                _ => {
                                    if let Some(key) = mvt_feature_state_key(layer, f) {
                                        strings.entry(key.into_owned()).or_insert_with(Vec::new).push((t_idx, f_idx));
                                    }
                                }
                            }
                        }
                    }
                    TileFeatureIdIndex { mvt, strings }
                });
                for &feat_id in &target_ids {
                    if let Some(entries) = id_index.strings.get(feat_id) {
                        for &(t_idx, f_idx) in entries {
                            if let Some((tile, layers, _)) = resolved.layers.get(t_idx as usize)
                                && let Some(mvt_layer) = self.source_layer(src, layer, layers.as_ref())
                                && let Some(f) = mvt_layer.features.get(f_idx as usize)
                                && !push_feature(tile, mvt_layer.extent, f_idx as usize, f, &mut rects)
                            {
                                return false;
                            }
                        }
                    }
                    if layer.promote_id.is_none()
                        && let Ok(n) = feat_id.parse::<u64>()
                        && let Some(entries) = id_index.mvt.get(&n)
                    {
                        for &(t_idx, f_idx) in entries {
                            if let Some((tile, layers, _)) = resolved.layers.get(t_idx as usize)
                                && let Some(mvt_layer) = self.source_layer(src, layer, layers.as_ref())
                                && let Some(f) = mvt_layer.features.get(f_idx as usize)
                                && !push_feature(tile, mvt_layer.extent, f_idx as usize, f, &mut rects)
                            {
                                return false;
                            }
                        }
                    }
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
                |_, _| true,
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
                    |_, _| true,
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
            let mut groups: Vec<&str> = Vec::new();
            let placement_input: Vec<symbol::placement::LayerBuckets> = rf
                .placed
                .layers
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
                    symbol::placement::LayerBuckets { layer, buckets, group, debug: false }
                })
                .collect();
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
                    |_, _| true,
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
                if !symbol::draw::collect_dirty_rects(
                    layer,
                    &ctx,
                    buckets,
                    old_l,
                    (w, h),
                    |bi, ii| old_l.get(bi).and_then(|v| v.get(ii)) != new_l.get(bi).and_then(|v| v.get(ii)),
                    rects,
                ) {
                    return false;
                }
                if !symbol::draw::collect_dirty_rects(
                    layer,
                    &ctx,
                    buckets,
                    new_l,
                    (w, h),
                    |bi, ii| old_l.get(bi).and_then(|v| v.get(ii)) != new_l.get(bi).and_then(|v| v.get(ii)),
                    rects,
                ) {
                    return false;
                }
                mark_group_query_dirty(rf, li);
            }
            rf.placed.placements = new_placements;
            rf.placed.queries = (!new_queries.is_empty()).then(|| Rc::new(new_queries));
        }
        coalesce_dirty_rects(rects);
        let area: usize = rects.iter().map(|r| (r[2] - r[0]) * (r[3] - r[1])).sum();
        rects.len() <= 8 && area <= w * h / 2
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
            || self.fades.is_some()
            || self.raster_fades.is_some()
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
        if sy > 0 {
            for dst_y in (ay..h).rev() {
                shift_row(&mut rf.pixels, dst_y - ay, dst_y);
            }
        } else {
            for dst_y in 0..(h - ay) {
                shift_row(&mut rf.pixels, dst_y + ay, dst_y);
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
        rf.tile_id_indexes.clear();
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
    ) -> Vec<u8> {
        let (w, h) = (rf.w, rf.h);
        let ctx = self.ctx_for(&self.transform);
        let mut target = render::raster::Target::from_pixels(w, h, std::mem::take(&mut rf.pixels));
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
        for rect in rects {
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
                        self.with_tiles(resolved, &ctx, src, layer, (w, h, rect), |tiles| match layer.layer_type() {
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
                                let source_maxzoom = match &src.data {
                                    Data::Tiled(tj) => tj.maxzoom,
                                    Data::GeoJson { index: g, .. } => g.maxzoom(),
                                    _ => 22,
                                };
                                let has_gradient =
                                    layer.paint_properties().is_set(crate::expression::style::Paint::LineGradient);
                                let has_pattern =
                                    layer.paint_properties().is_set(crate::expression::style::Paint::LinePattern);
                                render::draw_line(
                                    &mut target,
                                    layer,
                                    &ctx,
                                    tiles,
                                    source_maxzoom,
                                    self.max_zoom,
                                    has_gradient,
                                    has_pattern,
                                    None,
                                    rf.layer_max_pad.get(i).copied().map(render::PaintPadHint::Clip),
                                    #[cfg(feature = "scene-capture")]
                                    None,
                                );
                            }
                            LayerType::Circle => render::draw_circle(
                                &mut target,
                                layer,
                                &ctx,
                                tiles,
                                None,
                                rf.layer_max_pad.get(i).copied().map(render::PaintPadHint::Clip),
                                #[cfg(feature = "scene-capture")]
                                None,
                            ),
                            _ => {}
                        });
                    }
                    _ => {}
                }
            }
        }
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
                                subset.sort_unstable_by_key(|&(t, idx)| (rank(t), idx));
                                next_index.begin_delta_layer(layer, viewport_clip, base, tile_order, tombstones);
                                match layer.layer_type() {
                                    LayerType::Fill => render::query_fill_subset(
                                        layer,
                                        &ctx,
                                        tiles,
                                        viewport_clip,
                                        &subset,
                                        &mut next_index,
                                    ),
                                    LayerType::Line => render::query_line_subset(
                                        layer,
                                        &ctx,
                                        tiles,
                                        viewport_clip,
                                        &subset,
                                        &mut next_index,
                                    ),
                                    LayerType::Circle => {
                                        render::query_circle_subset(layer, &ctx, tiles, &subset, &mut next_index)
                                    }
                                    _ => {}
                                }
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
                            next_index.symbols(&ctx, (w, h), buckets, boxes, |bi| {
                                let (tile, layers, _) = resolved.layers.get(bi)?;
                                debug_assert_eq!(*tile, buckets[bi].tile);
                                self.source_layer(src, layer, layers.as_ref())
                            });
                        }
                    } else {
                        self.with_tiles(resolved, &ctx, src, layer, (w, h, viewport_clip), |tiles| {
                            match layer.layer_type() {
                                LayerType::Fill => {
                                    render::query_fill(layer, &ctx, tiles, viewport_clip, &mut next_index)
                                }
                                LayerType::Line => {
                                    render::query_line(layer, &ctx, tiles, viewport_clip, &mut next_index)
                                }
                                LayerType::Circle => {
                                    render::query_circle(layer, &ctx, tiles, viewport_clip, &mut next_index)
                                }
                                _ => {}
                            }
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
        let rgba = if clear.is_some() {
            debug_assert!(target.px.iter().all(|p| p[3] == 255));
            target.px.as_flattened().to_vec()
        } else {
            render::raster::Target::from_pixels(w, h, target.px.clone()).into_unpremultiplied()
        };
        rf.pixels = target.px;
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
                    src.vector_layers.get_mut().clear();
                    src.geojson_tile_rows.get_mut().clear();
                    src.buckets.get_mut().clear();
                    src.slice_last_used.get_mut().clear();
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
        let changed_key = [(source.to_owned(), source_layer.map(str::to_owned), id.to_owned())];
        if self.has_feature_state_size_layer(&changed_key) {
            let _ = self.record_feature_state_dirty(&changed_key);
        }
        let entry = self
            .feature_states
            .entry(source.to_owned())
            .or_default()
            .map_for_mut(source_layer)
            .entry(id.to_owned())
            .or_insert_with(|| std::sync::Arc::new(expression::Object::new()));
        let obj = std::sync::Arc::make_mut(entry);
        for (k, v) in state.iter() {
            obj.insert(k.to_owned(), v.clone());
        }
        self.seen_interactive_edit = true;
        if self.retained_frame.is_none() || !self.record_feature_state_dirty(&changed_key) {
            self.invalidate_frame();
        }
    }

    fn remove_feature_state_entry(&mut self, source: &str, source_layer: Option<&str>, id: &str) -> bool {
        let Some(src) = self.feature_states.get_mut(source) else {
            return false;
        };
        let removed = match source_layer {
            None => src.geojson.remove(id).is_some(),
            Some(l) => src.layers.get_mut(l).is_some_and(|m| m.remove(id).is_some()),
        };
        if removed {
            src.layers.retain(|_, m| !m.is_empty());
            if src.is_empty() {
                self.feature_states.remove(source);
            }
        }
        removed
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
        let single_changed = id.and_then(|fid| {
            let obj = self.feature_states.get(source)?.map_for(source_layer)?.get(fid)?;
            let will_remove = match key {
                None => true,
                Some(k) => obj.contains_key(k),
            };
            will_remove.then(|| [(source.to_owned(), source_layer.map(str::to_owned), fid.to_owned())])
        });
        if let Some(changed_key) = &single_changed
            && self.has_feature_state_size_layer(changed_key)
        {
            let _ = self.record_feature_state_dirty(changed_key);
        }
        let Some(src) = self.feature_states.get_mut(source) else {
            return;
        };
        let mut removed = false;
        let mut single_id = false;
        match (source_layer, id, key) {
            (None, None, _) => {
                self.feature_states.remove(source);
                self.seen_interactive_edit = true;
                self.invalidate_frame();
                return;
            }
            (Some(layer), None, _) => {
                removed = src.layers.remove(layer).is_some();
            }
            (layer, Some(id), None) => {
                if let Some(map) = match layer {
                    None => Some(&mut src.geojson),
                    Some(l) => src.layers.get_mut(l),
                } {
                    removed = map.remove(id).is_some();
                    single_id = removed;
                }
            }
            (layer, Some(id), Some(key)) => {
                if let Some(map) = match layer {
                    None => Some(&mut src.geojson),
                    Some(l) => src.layers.get_mut(l),
                } && let Some(obj) = map.get_mut(id)
                    && obj.contains_key(key)
                {
                    let o = std::sync::Arc::make_mut(obj);
                    o.remove(key);
                    removed = true;
                    single_id = true;
                    if o.is_empty() {
                        map.remove(id);
                    }
                }
            }
        }
        src.layers.retain(|_, m| !m.is_empty());
        if src.is_empty() {
            self.feature_states.remove(source);
        }
        if removed {
            self.seen_interactive_edit = true;
            if !(single_id
                && self.retained_frame.is_some()
                && single_changed.as_ref().is_some_and(|k| self.record_feature_state_dirty(k)))
            {
                self.invalidate_frame();
            }
        }
    }

    /// Clear all `feature-state` overrides.
    pub fn clear_feature_states(&mut self) {
        self.advance_feature_state();
        if !self.feature_states.is_empty() {
            let empty = HashMap::default();
            let diff =
                self.retained_frame.is_some().then(|| diff_feature_states(&self.feature_states, &empty, 8)).flatten();
            if let Some(changed) = diff.as_deref()
                && self.has_feature_state_size_layer(changed)
            {
                let _ = self.record_feature_state_dirty(changed);
            }
            self.feature_states.clear();
            self.seen_interactive_edit = true;
            if !diff.as_deref().is_some_and(|changed| self.record_feature_state_dirty(changed)) {
                self.invalidate_frame();
            }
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
            match diff_feature_states(&self.feature_states, &next, 8) {
                Some(changed) if changed.is_empty() => {}
                Some(changed) => {
                    if self.has_feature_state_size_layer(&changed) {
                        let _ = self.record_feature_state_dirty(&changed);
                    }
                    self.feature_states = next;
                    self.seen_interactive_edit = true;
                    if !self.record_feature_state_dirty(&changed) {
                        self.invalidate_frame();
                    }
                }
                None => {
                    self.feature_states = next;
                    self.seen_interactive_edit = true;
                    self.invalidate_frame();
                }
            }
        } else if !feature_states_eq(&self.feature_states, &next) {
            self.feature_states = next;
            self.seen_interactive_edit = true;
            self.invalidate_frame();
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
            let track = self.retained_frame.is_some() && changes.len() <= 8;
            if track {
                let mut preview_keys: Vec<(String, Option<String>, String)> = Vec::new();
                for FeatureStateEntry { source, layer, id, state } in &changes {
                    let prev = self.feature_states.get(*source).and_then(|s| s.map_for(*layer)).and_then(|m| m.get(id));
                    let will_change = match (prev, state) {
                        (Some(p), Some(s)) => !p.cache_eq(s),
                        (None, Some(_)) | (Some(_), None) => true,
                        (None, None) => false,
                    };
                    if will_change {
                        preview_keys.push(((*source).to_owned(), layer.map(str::to_owned), id.clone()));
                    }
                }
                if self.has_feature_state_size_layer(&preview_keys) {
                    let _ = self.record_feature_state_dirty(&preview_keys);
                }
            }
            let mut dirty_keys: Vec<(String, Option<String>, String)> = Vec::new();
            let mut any_changed = false;
            for FeatureStateEntry { source, layer, id, state } in changes {
                let changed = if let Some(state) = state {
                    let map = self.feature_states.entry(source.to_owned()).or_default().map_for_mut(layer);
                    let same = map.get(&id).is_some_and(|prev| prev.cache_eq(&state));
                    if !same {
                        map.insert(id.clone(), state);
                    }
                    !same
                } else {
                    self.remove_feature_state_entry(source, layer, &id)
                };
                if changed {
                    any_changed = true;
                    if track && dirty_keys.len() <= 8 {
                        dirty_keys.push((source.to_owned(), layer.map(str::to_owned), id));
                    }
                }
            }
            if !entries.is_empty() {
                self.advance_feature_state();
                if any_changed {
                    self.seen_interactive_edit = true;
                    if !(track && dirty_keys.len() <= 8 && self.record_feature_state_dirty(&dirty_keys)) {
                        self.invalidate_frame();
                    }
                }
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
                src.tiles.clear();
                src.other_density.clear();
                src.vector_layers.get_mut().clear();
                src.geojson_tile_rows.get_mut().clear();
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
        order.sort_by_key(|&i| std::cmp::Reverse(resolved[i].0.canonical.z));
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
            src.last_used.get_mut().retain(|id, _| Some(*id) == parent);
            slices.clear();
            src.vector_layers.get_mut().clear();
            src.geojson_tile_rows.get_mut().clear();
            src.buckets.get_mut().clear();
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
                let next = config.load(bytes, self.style.script_check());
                src.refresh(next);
                changed = true;
                continue;
            }
            match &mut src.data {
                Data::Pending(u, config) if u == url => {
                    changed = true;
                    src.data = config.load(bytes, self.style.script_check());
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
    ) -> Result<(Vec<u8>, bool), Error> {
        if self.tiled() {
            return self.render_retaining(oldest).map(|rgba| (rgba, false));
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
    ) -> Result<Vec<u8>, Error> {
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
            return Ok(vec![0; len]);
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
                    return Ok(Vec::new());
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
                        index.symbols(lctx, (lw, lh), &placed.layers[i].1, boxes, |bi| {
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
                LayerType::Fill => {
                    render::draw_fill(
                        dest,
                        layer,
                        lctx,
                        tiles,
                        if opaque_drawn[i] { render::Pass::Translucent } else { render::Pass::All },
                        index.as_deref_mut(),
                        #[cfg(feature = "scene-capture")]
                        vector_scene,
                    );
                }
                LayerType::Line => {
                    let source_maxzoom = match &src.data {
                        Data::Tiled(tj) => tj.maxzoom,
                        Data::GeoJson { index: g, .. } => g.maxzoom(),
                        _ => 22,
                    };
                    let has_gradient = layer.paint_properties().is_set(crate::expression::style::Paint::LineGradient);
                    let has_pattern = layer.paint_properties().is_set(crate::expression::style::Paint::LinePattern);
                    render::draw_line(
                        dest,
                        layer,
                        lctx,
                        tiles,
                        source_maxzoom,
                        self.max_zoom,
                        has_gradient,
                        has_pattern,
                        index.as_deref_mut(),
                        layer_max_pad.get_mut(i).map(render::PaintPadHint::Observe),
                        #[cfg(feature = "scene-capture")]
                        vector_scene,
                    )
                }
                LayerType::Circle => render::draw_circle(
                    dest,
                    layer,
                    lctx,
                    tiles,
                    index.as_deref_mut(),
                    layer_max_pad.get_mut(i).map(render::PaintPadHint::Observe),
                    #[cfg(feature = "scene-capture")]
                    vector_scene,
                ),
                LayerType::Heatmap => {
                    let colors = render::heatmap::draw_heatmap(dest, layer, lctx, tiles);
                    render::heatmap::blend(dest, &colors, None);
                    #[cfg(feature = "scene-capture")]
                    if let Some(scene) = vector_scene
                        && colors.iter().any(|c| c[3] > 0.0)
                    {
                        scene.require_raster(i);
                    }
                    heatmaps.push(colors);
                }
                _ => {}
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
        let query_layers =
            retain_after.then(|| index.as_deref().map(|idx| idx.snapshot_layers(self.style.layers.len()))).flatten();
        let (rgba, w, margin) = match (draw_warp, out) {
            (Some(warp), Some(out)) if clear.is_some() => {
                debug_assert!(out.px.iter().all(|p| p[3] == 255));
                (out.px.into_flattened(), warp.size[0], warp.margin)
            }
            (Some(warp), Some(out)) => (out.into_unpremultiplied(), warp.size[0], warp.margin),
            // Source-over and the supported layer blends preserve an opaque
            // backdrop. Straight and premultiplied RGBA are then identical.
            _ if clear.is_some() => {
                debug_assert!(target.px.iter().all(|p| p[3] == 255));
                let rgba = if retain_after {
                    let bytes = target.px.as_flattened().to_vec();
                    self.retained_frame = Some(Box::new(RetainedFrame {
                        pixels: target.px,
                        w,
                        h,
                        placed,
                        query_layers,
                        tile_id_indexes: HashMap::default(),
                        dirty: None,
                        dirty_sources: HashMap::default(),
                        dirty_query_layers: HashMap::default(),
                        layer_max_pad,
                        dirty_symbol_layers: Vec::new(),
                    }));
                    bytes
                } else {
                    target.px.into_flattened()
                };
                (rgba, w, margin)
            }
            _ => {
                let rgba = if retain_after {
                    let bytes = render::raster::Target::from_pixels(w, h, target.px.clone()).into_unpremultiplied();
                    self.retained_frame = Some(Box::new(RetainedFrame {
                        pixels: target.px,
                        w,
                        h,
                        placed,
                        query_layers,
                        tile_id_indexes: HashMap::default(),
                        dirty: None,
                        dirty_sources: HashMap::default(),
                        dirty_query_layers: HashMap::default(),
                        layer_max_pad,
                        dirty_symbol_layers: Vec::new(),
                    }));
                    bytes
                } else {
                    target.into_unpremultiplied()
                };
                (rgba, w, margin)
            }
        };
        self.last_frame_used_depth = used_depth;
        self.feature_index = index;
        #[cfg(feature = "scene-capture")]
        {
            self.captured_scene = scene;
        }
        Ok(crop(rgba, w, margin))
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
        let mut groups: Vec<&str> = Vec::new();
        let placement_input: Vec<symbol::placement::LayerBuckets> = symbol_layers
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
            .collect();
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::test_crs;

    #[test]
    fn is_supported_script_applies_to_filters_paint_and_symbol_layout() {
        let view = View {
            center: [0.0, 0.0],
            zoom: 0.0,
            bearing: 0.0,
            width: 64,
            height: 64,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        // Filter + PropertyPlan paint: Devanagari is unsupported (filtered out / painted blue),
        // Arabic is supported (kept / painted red).
        let filter_style = serde_json::json!({
            "version": 8,
            "sources": {"g": {"type": "geojson", "data": {"type": "FeatureCollection", "features": [
                {"type": "Feature", "properties": {"name": "देवनागरी"}, "geometry": {"type": "Point", "coordinates": [-10, 0]}},
                {"type": "Feature", "properties": {"name": "سلام۳۹"}, "geometry": {"type": "Point", "coordinates": [10, 0]}}
            ]}}},
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#000000"}},
                {"id": "c", "type": "circle", "source": "g",
                    "filter": ["is-supported-script", ["get", "name"]],
                    "paint": {"circle-radius": 8, "circle-color": "#ff0000"}}
            ]
        });
        let mut r = Renderer::new(&filter_style.to_string(), view).unwrap();
        let rgba = r.render().unwrap();
        fn px(buf: &[u8], x: usize, y: usize) -> &[u8] {
            &buf[(y * 64 + x) * 4..][..4]
        }
        // Left point (-10, 0) was filtered out; right point (10, 0) was kept.
        assert_eq!(px(&rgba, 18, 32)[0], 0);
        assert_eq!(px(&rgba, 46, 32)[0], 255);

        // Line paint via PropertyPlan: supported -> red, unsupported -> blue.
        let line_style = serde_json::json!({
            "version": 8,
            "sources": {"g": {"type": "geojson", "data": {"type": "FeatureCollection", "features": [
                {"type": "Feature", "properties": {"name": "देवनागरी"}, "geometry": {"type": "LineString", "coordinates": [[-15, 10], [15, 10]]}},
                {"type": "Feature", "properties": {"name": "سلام۳۹"}, "geometry": {"type": "LineString", "coordinates": [[-15, -10], [15, -10]]}}
            ]}}},
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#000000"}},
                {"id": "l", "type": "line", "source": "g",
                    "paint": {
                        "line-width": 6,
                        "line-color": ["case", ["is-supported-script", ["get", "name"]], "#ff0000", "#0000ff"]
                    }}
            ]
        });
        let mut r = Renderer::new(&line_style.to_string(), view).unwrap();
        let rgba = r.render().unwrap();
        let has_red = rgba.as_chunks::<4>().0.iter().any(|p| p[0] > 200 && p[2] < 20);
        let has_blue = rgba.as_chunks::<4>().0.iter().any(|p| p[2] > 200 && p[0] < 20);
        assert!(has_red && has_blue, "line paint should distinguish supported and unsupported scripts");

        // Symbol text-field: unsupported Devanagari falls back to ASCII, so glyph discovery asks
        // for 0-255.pbf instead of 2304-2559.pbf.
        let symbol_style = serde_json::json!({
            "version": 8,
            "glyphs": "local://glyphs/{fontstack}/{range}.pbf",
            "sources": {"g": {"type": "geojson", "data": {"type": "FeatureCollection", "features": [
                {"type": "Feature", "properties": {"name": "देवनागरी"}, "geometry": {"type": "Point", "coordinates": [0, 0]}}
            ]}}},
            "layers": [{
                "id": "s", "type": "symbol", "source": "g",
                "layout": {
                    "text-field": ["case", ["is-supported-script", ["get", "name"]], ["get", "name"], "Fallback"],
                    "text-font": ["Noto Sans Regular"]
                }
            }]
        });
        let r = Renderer::new(&symbol_style.to_string(), view).unwrap();
        let urls: Vec<_> = r.needs().into_iter().map(|n| n.url).collect();
        assert_eq!(urls, vec!["local://glyphs/Noto Sans Regular/0-255.pbf"]);
    }

    #[test]
    fn promoted_geojson_ids_reach_filters_even_on_cluster_leaves() {
        use serde_json::json;
        for (value, expected) in [(json!(true), json!(1)), (json!(false), json!(0)), (json!("007"), json!("007"))] {
            for promote in [json!("fid"), json!({"_geojsonTileLayer":"fid"})] {
                for cluster in [true, false] {
                    let style = json!({"version":8,"sources":{"s":{"type":"geojson",
                        "promoteId":promote,"cluster":cluster,"generateId":cluster,
                        "data":{"type":"Feature","id":77,"properties":{"fid":value},
                        "geometry":{"type":"Point","coordinates":[0,0]}}}},
                        "layers":[{"id":"p","type":"circle","source":"s","filter":["==",["id"],expected]}]});
                    let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 128)).unwrap();
                    assert!(r.render().unwrap().iter().any(|&v| v != 0), "{style}");
                }
            }
        }
    }

    // GL JS evaluates GeoJSON source filters and cluster expressions without global state
    // (`geojson_worker_source.ts`), so `global-state` reads null even with a declared default.
    #[test]
    fn geojson_filter_reads_global_state_as_null_for_inline_and_provided_data() {
        use serde_json::json;
        let points = json!({"type":"FeatureCollection","features":[
            {"type":"Feature","geometry":{"type":"Point","coordinates":[0,0]},"properties":{}}
        ]});
        let render = |remote: bool, filter: J| {
            let data = if remote { json!("points.geojson") } else { points.clone() };
            let style = json!({"version":8,"state":{"scale":{"default":3}},
                "sources":{"g":{"type":"geojson","data":data,"filter":filter}},
                "layers":[{"id":"pt","type":"circle","source":"g",
                    "paint":{"circle-radius":10,"circle-color":"red"}}]});
            let mut renderer = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 128)).unwrap();
            if remote {
                renderer.provide("points.geojson", Some(points.to_string().as_bytes()));
            }
            renderer.render().unwrap()
        };
        let present = render(false, json!(true));
        let absent = render(false, json!(false));
        assert_ne!(present, absent);
        for remote in [false, true] {
            assert!(render(remote, json!(["==", ["global-state", "scale"], 3])) == absent);
            assert!(render(remote, json!(["==", ["coalesce", ["global-state", "scale"], -1], -1])) == present);
        }
    }

    #[test]
    fn geojson_cluster_map_and_reduce_read_global_state_as_null() {
        let style = serde_json::json!({"version":8,"layers":[],
        "state":{"factor":{"default":3},"offset":{"default":7}},
        "sources":{"g":{"type":"geojson","cluster":true,
            "clusterProperties":{"total":[
                ["+",["accumulated"],["get","total"],["coalesce",["global-state","offset"],100]],
                ["coalesce",["global-state","factor"],-1]
            ]},
            "data":{"type":"FeatureCollection","features":[
                {"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[0,0]}},
                {"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[0.1,0]}}
            ]}
        }}});
        let compiled = CompiledStyle::compile(&style.to_string()).unwrap();
        let Data::GeoJson { index, .. } = &compiled.sources["g"].data else { panic!() };
        let tile = index.tile(0, 0, 0);
        assert_eq!(tile.features.len(), 1);
        // Both points map to -1 and the reducer adds the 100 fallback: -1 + -1 + 100.
        assert_eq!(tile.features[0].properties.get("total").and_then(|v| v.as_f64()), Some(98.));
    }

    #[test]
    fn geojson_id_fallbacks_preserve_unmapped_ids_and_cluster_ids() {
        use serde_json::json;
        let point = json!({"type":"Feature","id":77,"properties":{},"geometry":{"type":"Point","coordinates":[0,0]}});
        for promote in [json!({"roads":"fid"}), json!({"_geojsonTileLayer":"fid"})] {
            let tile = geojson_index(&point, &json!({"promoteId":promote})).tile(0, 0, 0);
            assert_eq!(tile.features[0].id.as_ref().unwrap().wire_id(), Some(77));
        }
        let data = json!({"type":"FeatureCollection","features":[point,point]});
        let tile = geojson_index(&data, &json!({"cluster":true,"promoteId":"fid","generateId":true})).tile(0, 0, 0);
        assert_eq!(tile.features.len(), 1);
        let cluster = &tile.features[0];
        assert!(
            cluster
                .properties
                .get("cluster_id")
                .unwrap()
                .to_value()
                .strict_eq(&cluster.id.as_ref().unwrap().to_value())
        );
    }

    #[test]
    fn tilejson_supplies_metadata_even_with_inline_templates() {
        let style = r#"{"version":8,"sources":{"s":{"type":"vector","url":"/meta","tiles":["/inline/{z}/{x}/{y}"]}},"layers":[{"id":"a","type":"line","source":"s","source-layer":"a"}]}"#;
        let mut r = Renderer::new(style, View::tile(2, 1, 1, 512)).unwrap();
        assert_eq!(r.needs(), [Resource { url: "/meta".into() }]);
        r.provide("/meta", Some(br#"{"scheme":"tms","tiles":["/remote"]}"#));
        assert_eq!(r.needs(), [Resource { url: "/inline/2/1/2".into() }]);
        let empty = style.replace("/meta", "");
        let r = Renderer::new(&empty, View::tile(2, 1, 1, 512)).unwrap();
        assert_eq!(r.needs(), [Resource { url: "/inline/2/1/1".into() }]);
    }

    #[test]
    fn empty_resources_and_degenerate_images_are_transparent() {
        let style = r#"{"version":8,"sprite":"","sources":{"s":{"type":"image","coordinates":[[0,0],[0,0],[0,0],[0,0]]}},"layers":[{"id":"r","type":"raster","source":"s"}]}"#;
        let view = View::tile(0, 0, 0, 128);
        let mut r = Renderer::new(style, view).unwrap();
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap().iter().all(|b| *b == 0));
        let mut r = Renderer::new(&style.replace("\"coordinates\"", "\"url\":\"/img\",\"coordinates\""), view).unwrap();
        r.provide("/img", Some(&encode_png(&[255; 16], 2, 2).unwrap()));
        assert!(r.render().unwrap().iter().all(|b| *b == 0));
    }

    #[test]
    fn sprite_requests_follow_density_not_exact_pixel_ratio() {
        let style = r#"{"version":8,"sprite":"/sheet","sources":{},"layers":[{"id":"b","type":"background","paint":{"background-pattern":"red"}}]}"#;
        let view = View::tile(0, 0, 0, 128);
        let mut r = Renderer::new(style, View { pixel_ratio: 2., ..view }).unwrap();
        assert_eq!(r.needs().len(), 2);
        r.provide("/sheet@2x.json", Some(br#"{"red":{"x":0,"y":0,"width":4,"height":4,"pixelRatio":2}}"#));
        r.set_view(View { pixel_ratio: 1.25, ..view });
        assert_eq!(r.needs(), [Resource { url: "/sheet@2x.png".into() }]);
        r.provide("/sheet@2x.png", Some(&encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap()));
        for pixel_ratio in [1.5, 2.] {
            r.set_view(View { pixel_ratio, ..view });
            assert!(r.needs().is_empty());
            assert!(r.render().unwrap().as_chunks::<4>().0.contains(&[255, 0, 0, 255]));
        }
        r.set_view(view);
        let mut urls: Vec<_> = r.needs().into_iter().map(|resource| resource.url).collect();
        urls.sort();
        assert_eq!(urls, ["/sheet.json", "/sheet.png"]);
    }

    #[test]
    fn background_pattern_resolves_the_first_available_sprite() {
        let style = r#"{"version":8,"sprite":"/sheet","sources":{},"layers":[{"type":"background","id":"b","paint":{"background-pattern":["coalesce",["image","absent"],["image","red"],["image","missing"]]}}]}"#;
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 128)).unwrap();
        r.provide("/sheet.json", Some(br#"{"red":{"x":0,"y":0,"width":4.0,"height":4.0,"pixelRatio":1}}"#));
        r.provide("/sheet.png", Some(&encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap()));
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap().as_chunks::<4>().0.contains(&[255, 0, 0, 255]));
    }

    #[test]
    fn null_patterns_leave_solid_paint_intact() {
        let mut style = serde_json::json!({"version":8,"sources":{"s":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[-40,-40],[40,-40],[40,40],[-40,40],[-40,-40]]]}}},"layers":[
          {"id":"b","type":"background","paint":{"background-color":"red"}},
          {"id":"f","type":"fill","source":"s","paint":{"fill-color":"blue"}},
          {"id":"l","type":"line","source":"s","paint":{"line-color":"green","line-width":4}}
        ]});
        let draw =
            |s: &serde_json::Value| Renderer::new(&s.to_string(), View::tile(0, 0, 0, 512)).unwrap().render().unwrap();
        let pixels = draw(&style);
        for (i, key) in [
            (0, "background-pattern"),
            (1, "fill-pattern"),
            (1, "fill-outline-color"),
            (2, "line-gradient"),
            (2, "line-pattern"),
        ] {
            style["layers"][i]["paint"][key] = serde_json::Value::Null;
            assert!(draw(&style) == pixels, "{key}");
        }
        style["layers"][2]["paint"] = serde_json::json!({"line-width":0,"line-gap-width":4});
        let zero = draw(&style);
        style["layers"].as_array_mut().unwrap().pop();
        assert!(draw(&style) == zero);
    }

    #[test]
    fn glyph_requests_follow_staged_sources_and_failed_ranges() {
        let style = r#"{"version":8,"glyphs":"/glyphs/{fontstack}/{range}","sources":{"a":{"type":"geojson","data":"/a"},"b":{"type":"geojson","data":"/b"}},"layers":[{"id":"a","type":"symbol","source":"a","layout":{"text-field":["get","name"],"text-font":["Test Font"]}},{"id":"b","type":"symbol","source":"b","layout":{"text-field":["get","name"],"text-font":["Test Font"]}}]}"#;
        let mut renderer = Renderer::new(style, View::tile(0, 0, 0, 128)).unwrap();
        let urls = |r: &Renderer| r.needs().into_iter().map(|n| n.url).collect::<Vec<_>>();
        assert_eq!(urls(&renderer), ["/a", "/b"]);
        renderer.provide(
            "/a",
            Some(br#"{"type":"Feature","properties":{"name":"A"},"geometry":{"type":"Point","coordinates":[0,0]}}"#),
        );
        let expected = ["/b", "/glyphs/Test Font/0-255"];
        assert_eq!(urls(&renderer), expected);
        assert_eq!(urls(&renderer), expected);
        renderer.provide("/glyphs/Test Font/0-255", None);
        assert_eq!(urls(&renderer), ["/b"]);
        // Later source data can introduce a range after earlier glyphs have settled.
        renderer.provide(
            "/b",
            Some(
                r#"{"type":"Feature","properties":{"name":"あ"},"geometry":{"type":"Point","coordinates":[0,0]}}"#
                    .as_bytes(),
            ),
        );
        assert_eq!(urls(&renderer), ["/glyphs/Test Font/12288-12543"]);
        renderer.provide("/glyphs/Test Font/12288-12543", None);
        assert!(renderer.needs().is_empty());
        assert!(renderer.render().is_ok());
    }

    #[test]
    fn glyph_preview_reuses_geometry_but_does_not_cache_partial_labels() {
        let style = serde_json::json!({
            "version":8, "sprite":"/sheet", "glyphs":"/{fontstack}/{range}",
            "sources":{"g":{"type":"geojson","data":{"type":"FeatureCollection","features":[
                {"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[45,40]}},
                {"type":"Feature","properties":{},"geometry":{"type":"Polygon","coordinates":[[[44,39],[46,39],[46,41],[44,41],[44,39]]]}}
            ]}}},
            "layers":[
                {"id":"area","source":"g","type":"fill"},
                {"id":"labels","source":"g","type":"symbol","layout":{"text-field":"A","text-font":["Test Font"]}}
            ]
        });
        let view = View { center: [45., 40.], width: 128, height: 128, tiled: false, ..View::tile(2, 2, 1, 512) };
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        // While a sprite is missing, even non-symbol layers may depend on
        // incomplete image lookups. Keep their preview buckets temporary.
        r.render_frame(0, None).unwrap();
        assert!(r.sources["g"].buckets.borrow().values().all(|b| b.borrow().is_empty()));
        r.provide("/sheet.json", Some(b"{}"));
        r.provide("/sheet.png", Some(&encode_png(&[255; 4], 1, 1).unwrap()));
        let geometry = |r: &Renderer| {
            let cache = r.sources["g"].buckets.borrow();
            let buckets = cache.values().next().unwrap().borrow();
            assert_eq!(buckets.len(), 1);
            let (key, bucket) = buckets.iter().next().unwrap();
            assert!(matches!(key, render::BucketKey::Geometry { .. }));
            Rc::clone(bucket)
        };
        let (first, _) = r.render_frame(0, None).unwrap();
        assert!(first.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
        let before = geometry(&r);
        r.set_view(View { center: [45.1, 40.], ..view });
        r.render_frame(0, None).unwrap();
        assert!(Rc::ptr_eq(&before, &geometry(&r)));
        assert_eq!(r.needs(), [Resource { url: "/Test Font/0-255".into() }]);
        r.provide("/Test Font/0-255", None);
        assert!(r.needs().is_empty());
        r.render_frame(0, None).unwrap();
        let cache = r.sources["g"].buckets.borrow();
        let buckets = cache.values().next().unwrap().borrow();
        assert!(buckets.values().any(|b| Rc::ptr_eq(&before, b)));
        assert!(buckets.keys().any(|k| matches!(k, render::BucketKey::Symbol { .. })));
    }

    #[test]
    fn glyph_previews_reuse_labels_but_reposition_on_delivery() {
        for projection in ["mercator", "globe"] {
            check_glyph_previews(projection);
        }
    }

    fn check_glyph_previews(projection: &str) {
        let style = serde_json::json!({
            "version":8, "state":{"bg":{"default":"red"}}, "glyphs":"/{fontstack}/{range}",
            "projection":{"type":projection},
            "sources":{"g":{"type":"geojson","data":{"type":"Point","coordinates":[45,40]}}},
            "layers":[
                {"id":"bg","type":"background","paint":{"background-color":["global-state","bg"]}},
                {"id":"label","type":"symbol","source":"g",
                 "layout":{"text-field":"AĀȀ","text-font":["Test Font"],"text-allow-overlap":true}}
            ]
        });
        let view = View { center: [45., 40.], width: 128, height: 128, tiled: false, ..View::tile(2, 2, 1, 512) };
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        assert_eq!(r.needs().len(), 3);
        let snapshot = |r: &Renderer| r.fades.as_ref().unwrap().background.as_ref().map(|(_, px)| px.as_ptr());
        let draw = |r: &mut Renderer, t| r.render_frame(0, Some(t)).unwrap().0;
        let empty = draw(&mut r, 0.);
        assert!(snapshot(&r).is_none());
        assert!(r.glyph_plan.borrow().as_ref().unwrap().labels.is_empty());
        r.provide("/Test Font/256-511", None);
        assert!(draw(&mut r, 0.1) == empty);
        let saved = snapshot(&r).unwrap();
        assert!(r.fades.as_ref().unwrap().placed.is_some());
        let label_ptr = |r: &Renderer| {
            r.glyph_plan.borrow().as_ref().unwrap().labels.values().find(|v| !v.is_empty()).unwrap().as_ptr()
        };
        let labels = label_ptr(&r);

        // The new letter must appear even though the background stays unchanged.
        let url = "/Test Font/0-255";
        // A single opaque 1x1 glyph with a 3 px border.
        let field = |n: u8, bytes: &[u8]| [&[n << 3 | 2, bytes.len() as u8][..], bytes].concat();
        let glyph =
            field(3, &[&[1 << 3, b'A'][..], &field(2, &[255; 49]), &[3 << 3, 1, 4 << 3, 1, 7 << 3, 2]].concat());
        r.provide(url, Some(&field(1, &glyph)));
        assert!(r.fades.as_ref().unwrap().placed.is_none());
        assert_eq!(snapshot(&r).unwrap(), saved);
        assert_eq!(r.needs().len(), 1);
        draw(&mut r, 0.2);
        let placement = |r: &Renderer| Rc::clone(&r.fades.as_ref().unwrap().placed.as_ref().unwrap().layers[0].1[0]);
        assert_eq!(label_ptr(&r), labels);
        let placed = placement(&r);
        assert!(draw(&mut r, 1.3) != empty);
        assert!(Rc::ptr_eq(&placement(&r), &placed));
        assert_eq!(snapshot(&r).unwrap(), saved);

        r.set_global_state_json(Some(r#"{"bg":"blue"}"#)).unwrap();
        assert!(snapshot(&r).is_none());
        assert_eq!(&draw(&mut r, 1.4)[..4], &[0, 0, 255, 255]);
        draw(&mut r, 1.5);
        assert!(snapshot(&r).is_some());
        r.set_view(View { center: [46., 40.], ..view });
        assert!(snapshot(&r).is_none());
        draw(&mut r, 1.6);
        draw(&mut r, 1.7);
        assert!(snapshot(&r).is_some());
        r.provide("/Test Font/512-767", None);
        assert!(r.needs().is_empty());
        draw(&mut r, 3.);
        draw(&mut r, 5.);
        assert!(snapshot(&r).is_none());
        assert!(r.glyph_plan.borrow().as_ref().unwrap().labels.is_empty());
    }

    #[test]
    fn live_edits_invalidate_glyph_previews() {
        let style = serde_json::json!({
            "version":8, "glyphs":"/{fontstack}/{range}", "transition":{"duration":0},
            "sources":{"g":{"type":"geojson","data":{"type":"Point","coordinates":[45,40]}}},
            "layers":[
                {"id":"bg","type":"background","paint":{"background-color":"red"}},
                {"id":"label","type":"symbol","source":"g",
                 "layout":{"text-field":"A","text-font":["Test Font"]}}
            ]
        });
        let view = View { center: [45., 40.], width: 128, height: 128, tiled: false, ..View::tile(2, 2, 1, 512) };
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        let draw = |r: &mut Renderer, ms| r.render_frame_ms(0, Some(ms), 180.).unwrap().0;
        let cached = |r: &Renderer| r.fades.as_ref().is_some_and(|f| f.background.is_some() && f.placed.is_some());
        assert_eq!(r.needs(), [Resource { url: "/Test Font/0-255".into() }]);
        draw(&mut r, 0.);
        assert_eq!(&draw(&mut r, 16.)[..4], &[255, 0, 0, 255]);
        assert!(cached(&r));

        // A live paint edit must be visible even before any glyphs arrive.
        r.set_paint_property("bg", "background-color", serde_json::json!("blue")).unwrap();
        assert!(!cached(&r));
        assert_eq!(&draw(&mut r, 32.)[..4], &[0, 0, 255, 255]);
        draw(&mut r, 48.);
        assert!(cached(&r));

        // Changing the text replaces the pending ranges and the prepared labels.
        r.set_layout_property("label", "text-field", serde_json::json!("Ȁ")).unwrap();
        assert!(!cached(&r));
        assert_eq!(r.needs(), [Resource { url: "/Test Font/512-767".into() }]);
        draw(&mut r, 64.);
        r.provide("/Test Font/512-767", None);
        assert!(r.needs().is_empty());
        assert_eq!(&draw(&mut r, 80.)[..4], &[0, 0, 255, 255]);
        assert!(!cached(&r));
    }

    #[test]
    fn glyph_previews_follow_raster_crossfades() {
        let (style, red, blue, view) = raster_fade_fixture(Some(300.));
        let mut style: serde_json::Value = serde_json::from_str(&style).unwrap();
        style["glyphs"] = serde_json::json!("/{fontstack}/{range}");
        style["sources"]["g"] = serde_json::json!({"type":"geojson","data":{"type":"Point","coordinates":view.center}});
        style["layers"].as_array_mut().unwrap().push(serde_json::json!({
            "id":"label","type":"symbol","source":"g","layout":{"text-field":"A","text-font":["Test Font"]}
        }));
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        let draw = |r: &mut Renderer, ms| {
            let (rgba, _) = r.render_frame_ms(0, Some(ms), 180.).unwrap();
            rgba.as_chunks::<4>().0[64 * 128 + 64]
        };
        r.needs();
        r.provide("/tile/0/0/0", Some(&red));
        assert_eq!(draw(&mut r, 0.), [255, 0, 0, 255]);
        r.set_view(View { zoom: 1., ..view });
        assert_eq!(draw(&mut r, 500.), [255, 0, 0, 255]);
        r.provide("/tile/1/0/0", Some(&blue));
        assert_eq!(r.needs(), [Resource { url: "/Test Font/0-255".into() }]);

        // The camera stays still and the only outstanding resource is a PBF.
        // The tiles below the label nevertheless keep blending over time.
        assert_eq!(draw(&mut r, 500.), [255, 0, 0, 255]);
        let mid = draw(&mut r, 650.);
        assert!(mid[0].abs_diff(128) <= 1 && mid[2].abs_diff(128) <= 1);
        assert_eq!(draw(&mut r, 801.), [0, 0, 255, 255]);
        assert_eq!(draw(&mut r, 817.), [0, 0, 255, 255]);
        assert!(r.fades.as_ref().unwrap().background.is_none());
    }

    #[test]
    fn glyph_preview_does_not_force_label_discovery_on_subsequent_pans() {
        let style = serde_json::json!({
            "version":8, "glyphs":"/{fontstack}/{range}",
            "sources":{"g":{"type":"geojson","data":{"type":"Point","coordinates":[45,40]}}},
            "layers":[{"id":"label","type":"symbol","source":"g",
                "layout":{"text-field":"A","text-font":["Test Font"],"text-allow-overlap":true}}]
        });
        let view = View { center: [45., 40.], width: 128, height: 128, tiled: false, ..View::tile(2, 2, 1, 512) };
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        let url = "/Test Font/0-255";
        let pending = [Resource { url: url.into() }];
        assert_eq!(r.needs(), pending);
        let (preview, _) = r.render_frame(0, None).unwrap();
        assert!(preview.iter().all(|&x| x == 0));
        assert_eq!(r.needs(), pending);
        // A single opaque 1x1 glyph with a 3 px border.
        let field = |n: u8, bytes: &[u8]| [&[n << 3 | 2, bytes.len() as u8][..], bytes].concat();
        let glyph =
            field(3, &[&[1 << 3, b'A'][..], &field(2, &[255; 49]), &[3 << 3, 1, 4 << 3, 1, 7 << 3, 2]].concat());
        r.provide(url, Some(&field(1, &glyph)));
        let (complete, _) = r.render_frame(0, None).unwrap();
        assert!(complete.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
        for lon in [46., 45.] {
            r.set_view(View { center: [lon, 40.], ..view });
            assert!(r.needs().is_empty());
            assert!(r.glyph_plan.borrow().as_ref().unwrap().labels.is_empty());
            let (pixels, _) = r.render_frame(0, None).unwrap();
            assert_eq!(pixels == complete, lon == 45.);
        }
        r.trim_tiles(false);
        assert!(r.needs().is_empty());
        assert_eq!(r.glyph_plan.borrow().as_ref().unwrap().labels.len(), 1);
    }

    #[test]
    fn labels_follow_the_view_until_their_bucket_is_built() {
        let layer = serde_json::json!({
            "id":"base", "source":"g", "type":"symbol", "filter":["==",["get","kind"],1],
            "layout":{"text-field":["get","name"],"text-font":["Test Font"],"text-transform":"uppercase"}
        });
        let style = serde_json::json!({
            "version":8, "glyphs":"/{fontstack}/{range}",
            "sources":{"g":{"type":"geojson","data":{"type":"FeatureCollection","features":[
                {"type":"Feature","properties":{"kind":0,"name":"あ"},"geometry":{"type":"Point","coordinates":[45,40]}},
                {"type":"Feature","properties":{"kind":1,"name":"a"},"geometry":{"type":"Point","coordinates":[45,40]}}
            ]}}},
            "layers":[layer]
        });
        let view = View { center: [45., 40.], width: 128, height: 128, tiled: false, ..View::tile(2, 2, 1, 512) };
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        let requests = r.needs();
        assert_eq!(requests, r.needs());
        assert_eq!(requests, [Resource { url: "/Test Font/0-255".into() }]);
        {
            let plan = r.glyph_plan.borrow();
            let plan = plan.as_ref().unwrap();
            assert_eq!(plan.labels.len(), 1);
            let labels = plan.labels.values().next().unwrap();
            assert_eq!(labels.len(), 1);
            assert_eq!(labels[0].text.as_ref().unwrap().formatted.sections[0].text, "A");
            assert!(labels[0].geometry.is_empty());
        }
        // The response belongs to the old view. Only the glyphs can survive the switch.
        r.set_view(View { center: [-45., 40.], ..view });
        r.provide(&requests[0].url, None);
        assert!(r.needs().is_empty());
        assert!(r.glyph_plan.borrow().as_ref().unwrap().labels.is_empty());
        r.set_view(view);
        assert!(r.needs().is_empty());
        assert_eq!(r.glyph_plan.borrow().as_ref().unwrap().labels.len(), 1);
        let pixels = r.render().unwrap();
        assert!(r.glyph_plan.borrow().as_ref().unwrap().labels.is_empty());
        r.set_view(View { center: [-45., 40.], ..view });
        r.set_view(view);
        assert!(r.needs().is_empty());
        assert!(r.glyph_plan.borrow().as_ref().unwrap().labels.is_empty());
        assert_eq!(r.render().unwrap(), pixels);
        r.trim_tiles(false);
        assert!(r.needs().is_empty());
        assert_eq!(r.glyph_plan.borrow().as_ref().unwrap().labels.len(), 1);
    }

    #[test]
    fn export_bucket_does_not_suppress_first_glyph_request() {
        let style = r#"{"version":8,"glyphs":"/glyphs/{fontstack}/{range}","sources":{"a":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},"layers":[{"id":"a","type":"symbol","source":"a","layout":{"text-field":"A","text-font":["Test Font"]}}]}"#;
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_export_source(Some("a")).unwrap();
        assert!(r.needs().is_empty());
        r.render().unwrap();
        r.set_export_source(None).unwrap();
        assert_eq!(r.needs(), [Resource { url: "/glyphs/Test Font/0-255".into() }]);
    }

    #[test]
    fn editing_a_label_discovers_new_glyphs_and_reuses_previous_ranges() {
        use serde_json::json;
        let style = json!({"version":8,"glyphs":"/glyphs/{fontstack}/{range}",
            "sources":{"s":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
            "layers":[{"id":"label","type":"symbol","source":"s","layout":{"text-field":"A","text-font":["Test Font"]}}]
        });
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 256)).unwrap();
        let draw = |r: &mut Renderer, c, size, range| {
            let needs = r.needs();
            assert_eq!(needs.len(), 1);
            assert_eq!(needs[0].url, format!("/glyphs/Test Font/{range}"));
            r.provide(&needs[0].url, Some(&synthetic_glyph_range(&[c], size, size, 16, 18)));
            r.render().unwrap()
        };
        let latin = draw(&mut r, 'A', 16, "0-255");
        assert!(latin.iter().any(|&c| c != 0));
        r.set_layout_property("label", "text-field", json!("あ")).unwrap();
        let kana = draw(&mut r, 'あ', 12, "12288-12543");
        assert!(kana.iter().any(|&c| c != 0) && kana != latin);
        r.set_layout_property("label", "text-field", json!("A")).unwrap();
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap() == latin);
    }

    #[test]
    fn glyph_ranges_are_requested_again_for_code_points_not_kept() {
        // A range file with glyphs "A" and "B" (1x1 px).
        let field = |n: u8, bytes: &[u8]| [&[n << 3 | 2, bytes.len() as u8][..], bytes].concat();
        let glyph =
            |c: u8| field(3, &[&[1 << 3, c][..], &field(2, &[0; 49]), &[3 << 3, 1, 4 << 3, 1, 7 << 3, 2]].concat());
        let range = field(1, &[glyph(b'A'), glyph(b'B')].concat());
        let style = r#"{"version":8,"glyphs":"/glyphs/{fontstack}/{range}","sources":{"a":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},"layers":[{"id":"a","type":"symbol","source":"a","layout":{"text-field":["step",["zoom"],"A",1,"B"],"text-font":["Test Font"]}}]}"#;
        let mut renderer = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        let urls = |r: &Renderer| r.needs().into_iter().map(|n| n.url).collect::<Vec<_>>();
        assert_eq!(urls(&renderer), ["/glyphs/Test Font/0-255"]);
        renderer.provide("/glyphs/Test Font/0-255", Some(&range));
        assert!(renderer.needs().is_empty());
        assert!(renderer.glyphs.get("Test Font", 'A').is_some());
        assert!(renderer.glyphs.get("Test Font", 'B').is_none());
        renderer.render().unwrap();
        renderer.set_view(View::tile(2, 1, 1, 512));
        assert_eq!(urls(&renderer), ["/glyphs/Test Font/0-255"]);
        renderer.provide("/glyphs/Test Font/0-255", Some(&range));
        assert!(renderer.needs().is_empty());
        assert!(renderer.glyphs.get("Test Font", 'B').is_some());
    }

    #[test]
    fn glyph_requests_follow_camera_clamping_after_discovery() {
        let style = r#"{"version":8,"glyphs":"/glyphs/{fontstack}/{range}","sources":{"a":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},"layers":[{"id":"a","type":"symbol","source":"a","layout":{"text-field":["step",["zoom"],"A",1,"あ"],"text-font":["Test Font"]}}]}"#;
        let view = View { center: [0.0, 0.0], zoom: 2.0, width: 128, height: 128, ..View::tile(0, 0, 0, 128) };
        let mut renderer = Renderer::new(style, view).unwrap();
        assert_eq!(renderer.needs()[0].url, "/glyphs/Test Font/12288-12543");
        renderer.provide("/glyphs/Test Font/12288-12543", None);
        assert!(renderer.needs().is_empty());
        renderer.set_max_zoom(0.0);
        assert_eq!(renderer.needs()[0].url, "/glyphs/Test Font/0-255");
    }

    #[test]
    fn vector_keys_cover_all_consumers_and_dynamic_lookups() {
        let style = serde_json::json!({
            "version":8, "sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"]}},
            "layers":[
                {"id":"low","type":"line","source":"s","source-layer":"roads","maxzoom":10,
                 "filter":["==","class","main"],"paint":{"line-width":["get","width"]}},
                {"id":"high","type":"symbol","source":"s","source-layer":"roads","minzoom":10,
                 "layout":{"text-field":"{name}"}},
                {"id":"dynamic","type":"circle","source":"s","source-layer":"places",
                 "paint":{"circle-radius":["get",["string",["get","key"]]]}}
            ]
        });
        let compiled = CompiledStyle::compile(&style.to_string()).unwrap();
        let layers = &compiled.sources["s"].requirements;
        assert_eq!(layers["roads"].keys, PropertyKeys::Known(["class", "width", "name"].map(String::from).into()));
        assert_eq!(layers["places"].keys, PropertyKeys::All);
    }

    #[test]
    fn overzoom_keeps_shared_layers_and_exports() {
        let layers = |tile_size: u32, export: bool| {
            let style = serde_json::json!({
                "version":8, "sources":{"s":{"type":"vector","tiles":["/{z}/{x}/{y}"],"maxzoom":1,"tileSize":tile_size}},
                "layers":[
                    {"id":"low","type":"fill","source":"s","source-layer":"land","maxzoom":1.5},
                    {"id":"3d","type":"fill-extrusion","source":"s","source-layer":"land"},
                    {"id":"road","type":"line","source":"s","source-layer":"roads","maxzoom":1.5},
                    {"id":"labels","type":"symbol","source":"s","source-layer":"roads","minzoom":1.5}
                ]
            });
            let mut r = Renderer::new(&style.to_string(), View::tile(2, 1, 1, tile_size)).unwrap();
            let src = r.sources.get_mut("s").unwrap();
            src.all_layers = export;
            let data = ["land", "roads"].map(|name| mvt::Layer { name: name.into(), extent: 4096, features: vec![] });
            src.tiles.insert(TileId { z: 1, x: 0, y: 0 }, Some(TileData::Vector(Rc::new(data.into()))));
            let slice = r
                .tile_layers(&r.sources["s"])
                .into_iter()
                .find(|(rt, _, _)| rt.canonical == TileId { z: 2, x: 1, y: 1 })
                .unwrap()
                .1
                .unwrap();
            let VectorLayers::Overzoom(cache) = &slice else { panic!() };
            let initialized = || cache.layers.iter().filter(|(_, cell)| cell.get().is_some()).count();
            assert_eq!(initialized(), 0);
            assert!(slice.named("missing").is_none());
            assert_eq!(initialized(), 0);
            let roads = slice.named("roads").unwrap();
            assert!(std::ptr::eq(roads, slice.named("roads").unwrap()));
            assert_eq!(initialized(), 1);
            let names = slice.iter().map(|l| l.name.clone()).collect::<Vec<_>>();
            assert_eq!(initialized(), names.len());
            names
        };
        assert_eq!(layers(512, false), ["roads"]);
        assert_eq!(layers(256, false), ["land", "roads"]);
        assert_eq!(layers(512, true), ["land", "roads"]);
    }

    #[test]
    fn overzoom_slices_are_shared_but_sources_and_children_are_distinct() {
        let style = r#"{"version":8,"sources":{"a":{"type":"vector","tiles":["/a/{z}/{x}/{y}"],"maxzoom":1},"b":{"type":"vector","tiles":["/b/{z}/{x}/{y}"],"maxzoom":1}},"layers":[]}"#;
        let view = View { width: 1024, tiled: false, ..View::tile(2, 1, 1, 512) };
        let mut renderer = Renderer::new(style, view).unwrap();
        let parent = TileId { z: 1, x: 0, y: 0 };
        let child = TileId { z: 2, x: 1, y: 1 };
        for (id, x) in [("a", 3072), ("b", 2560)] {
            let layer = mvt::Layer {
                name: "points".into(),
                extent: 4096,
                features: vec![mvt::Feature {
                    id: None,
                    ty: mvt::GeomType::Point,
                    properties: Default::default(),
                    geometry: mvt::Geometry::from_paths(vec![vec![[x, 3072]]]),
                }],
            };
            renderer.sources.get_mut(id).unwrap().tiles.insert(parent, Some(TileData::Vector(Rc::new(vec![layer]))));
        }
        let layers = |id: &str, tile: TileId| {
            renderer
                .tile_layers(&renderer.sources[id])
                .into_iter()
                .find(|(t, _, _)| t.canonical == tile)
                .unwrap()
                .1
                .unwrap()
        };
        let a = layers("a", child);
        assert!(a.shares_storage(&layers("a", child)));
        assert_eq!(a.iter().next().unwrap().features[0].geometry.to_vec(), vec![vec![[4096, 4096]]]);
        let b = layers("b", child);
        assert!(!a.shares_storage(&b));
        assert_eq!(b.iter().next().unwrap().features[0].geometry.to_vec(), vec![vec![[2048, 4096]]]);

        // A sibling uses the same parent but needs its own clipping and coordinates.
        let sibling = layers("a", TileId { z: 2, x: 0, y: 1 });
        assert!(!a.shares_storage(&sibling));
        assert!(sibling.iter().next().unwrap().features.is_empty());

        // Once zoom is clamped to the source zoom, use the original decoded tile.
        renderer.set_max_zoom(1.0);
        let unsliced = renderer
            .tile_layers(&renderer.sources["a"])
            .into_iter()
            .find(|(t, _, _)| t.canonical == parent)
            .unwrap()
            .1
            .unwrap();
        assert_eq!(unsliced.iter().next().unwrap().features[0].geometry.to_vec(), vec![vec![[3072, 3072]]]);
    }

    #[test]
    fn cached_tiles_reserve_one_output_across_requests() {
        let style = r#"{"version":8,"sources":{"s":{"type":"vector","tiles":["/s/{z}/{x}/{y}"],"maxzoom":2}},"layers":[
            {"type":"background","id":"base","paint":{"background-color":"red"}},
            {"type":"background","id":"top","minzoom":1,"paint":{"background-color":"blue"}},
            {"type":"line","id":"l","source":"s","source-layer":"lines"}
        ]}"#;
        let tile = |x| View { pixel_ratio: 2.0, ..View::tile(4, x, 5, 128) };
        let mut r = Renderer::new(style, tile(0)).unwrap();
        let supply = |r: &mut Renderer| {
            let needs = r.needs();
            assert!(!needs.is_empty());
            for need in needs {
                r.provide(&need.url, Some(&[]));
            }
            assert!(r.needs().is_empty());
        };
        supply(&mut r);
        assert!(r.output_space.is_none());
        drop(r.render().unwrap());
        assert!(r.output_space.is_none());

        r.set_view(tile(1));
        assert!(r.output_space.as_ref().unwrap().get().is_none());
        assert!(r.needs().is_empty());
        let space = r.output_space.as_ref().unwrap().get().unwrap();
        assert_eq!(space.pixels.capacity(), 256 * 256);
        assert_eq!(space.depth.capacity(), 256 * 256);
        let ptr = space.pixels.as_ptr().cast::<u8>();
        // Another request moves the camera before the first tile draws.
        r.set_view(tile(2));
        assert!(r.needs().is_empty());
        let pixels = r.render().unwrap();
        assert_eq!(pixels.as_ptr(), ptr);
        assert_eq!(pixels.len(), 256 * 256 * 4);
        assert!(pixels.as_chunks::<4>().0.iter().all(|p| *p == [0, 0, 255, 255]));
        assert!(r.output_space.is_none());

        r.set_view(tile(3));
        assert!(r.needs().is_empty());
        r.set_view(View { tiled: false, ..tile(3) });
        assert!(r.output_space.is_none());
        r.set_view(tile(4));
        assert!(r.output_space.is_none());
        r.set_view(tile(5));
        let needs = r.needs();
        assert!(!needs.is_empty());
        assert!(r.output_space.as_ref().unwrap().get().is_none());
        supply(&mut r);
        r.set_view(View { pixel_ratio: 1.0, ..tile(5) });
        assert!(r.output_space.is_none());
        assert_eq!(r.render().unwrap().len(), 128 * 128 * 4);
    }

    #[test]
    fn trimmed_frames_use_the_space_reserved_before_tile_decode() {
        let style = r##"{"version":8,"sources":{"s":{"type":"vector","tiles":["/s/{z}/{x}/{y}"],"maxzoom":0}},
            "layers":[{"type":"background","id":"b","paint":{"background-color":"#395cab"}},
            {"type":"line","id":"l","source":"s","source-layer":"lines"}]}"##;
        let view = View { pixel_ratio: 1.5, margin: 8, ..View::tile(0, 0, 0, 128) };
        let mut r = Renderer::new(style, view).unwrap();
        let supply = |r: &mut Renderer| {
            let needs = r.needs();
            assert!(!needs.is_empty());
            for need in needs {
                r.provide(&need.url, Some(&[]));
            }
        };
        supply(&mut r);
        assert!(r.output_space.is_none());
        let reference = r.render().unwrap();
        assert_eq!(&reference[..4], &[57, 92, 171, 255]);

        r.set_keep_buckets(false);
        for _ in 0..8 {
            r.trim_tiles(false);
            assert!(r.output_space.as_ref().unwrap().get().is_none());
            supply(&mut r);
            let space = &r.output_space.as_ref().unwrap().get().unwrap().pixels;
            assert!(space.is_empty());
            assert_eq!(space.capacity(), reference.len() / 4);
            let ptr = space.as_ptr().cast::<u8>();
            let pixels = r.render().unwrap();
            assert_eq!(pixels.as_ptr(), ptr);
            assert!(pixels == reference);
            assert!(r.output_space.is_none());
        }

        // The view can change after a response and before drawing.
        r.trim_tiles(false);
        supply(&mut r);
        r.set_view(View { pixel_ratio: 1.0, ..view });
        assert!(r.output_space.is_none());
        let resized = r.render().unwrap();
        assert_eq!(resized.len(), 128 * 128 * 4);
        assert!(resized.as_chunks::<4>().0.iter().all(|p| p == &reference[..4]));
        assert!(r.output_space.is_none());

        r.trim_tiles(false);
        r.set_export_source(Some("s")).unwrap();
        assert!(!r.needs().is_empty());
        assert!(r.output_space.is_none());
    }

    #[test]
    fn only_a_lone_renderer_reserves_its_output() {
        let tile = || {
            let mut r = Renderer::new(r#"{"version":8,"sources":{},"layers":[]}"#, View::tile(0, 0, 0, 64)).unwrap();
            r.set_keep_buckets(false);
            r
        };
        let reserved = |r: &Renderer| r.output_space.as_ref().is_some_and(|v| v.get().is_some());
        let mut first = tile();
        assert!(first.needs().is_empty());
        assert!(reserved(&first));
        // A renderer that starts later neither reserves nor takes the first one's.
        let mut second = tile();
        let third = tile();
        assert!(second.needs().is_empty());
        assert!(reserved(&first) && !reserved(&second));
        let ptr = first.output_space.as_ref().unwrap().get().unwrap().pixels.as_ptr();
        let reference = first.render().unwrap();
        assert_eq!(reference.as_ptr(), ptr.cast::<u8>());
        drop(first);
        // Two are still loading, so the finished one hands nothing over.
        assert!(second.needs().is_empty());
        assert!(!reserved(&second));
        drop(third);
        assert!(second.needs().is_empty());
        assert!(reserved(&second));
        assert_eq!(second.render().unwrap(), reference);
    }

    #[test]
    fn trimmed_projected_view_reserves_the_output_without_its_margin() {
        let mut r = Renderer::new(r#"{"version":8,"sources":{},"layers":[]}"#, View::tile(0, 0, 0, 64)).unwrap();
        r.set_keep_buckets(false);
        r.set_projected_view(&reproject::ProjectedView {
            projjson: test_crs::projected("Popular Visualisation Pseudo Mercator", test_crs::WGS84, &[]),
            bbox: [-1e7, -1e7, 1e7, 1e7],
            bearing: 0.0,
            width: 96,
            height: 64,
            pixel_ratio: 2.0,
            margin: 16,
            tiled: false,
        })
        .unwrap();
        let reference = r.render().unwrap();
        r.trim_tiles(false);
        assert!(r.needs().is_empty());
        let pixels = &r.output_space.as_ref().unwrap().get().unwrap().pixels;
        assert_eq!(pixels.capacity(), 192 * 128);
        let ptr = pixels.as_ptr();
        let result = r.render().unwrap();
        assert_eq!(result.as_ptr(), ptr.cast::<u8>());
        assert_eq!(result, reference);
    }

    #[test]
    fn reserved_depth_is_only_used_when_the_current_frame_needs_it() {
        let style = r#"{"version":8,"sources":{},"layers":[
            {"type":"background","id":"b","paint":{"background-color":"red"}},
            {"type":"background","id":"top","minzoom":1,"paint":{"background-color":"blue"}}
        ]}"#;
        let view = View { zoom: 1.0, ..View::tile(0, 0, 0, 64) };
        let mut r = Renderer::new(style, view).unwrap();
        r.set_keep_buckets(false);
        let blue = r.render().unwrap();
        assert_eq!(&blue[..4], &[0, 0, 255, 255]);
        for zoom in [1.0, 0.0] {
            r.trim_tiles(false);
            r.set_view(View { zoom, ..view });
            assert!(r.needs().is_empty());
            let buffers = r.output_space.as_ref().unwrap().get().unwrap();
            assert!(buffers.depth.is_empty());
            assert_eq!(buffers.depth.capacity(), 64 * 64);
            let pixels = r.render().unwrap();
            if zoom == 1.0 {
                assert!(pixels == blue);
            } else {
                assert!(pixels.as_chunks::<4>().0.iter().all(|p| *p == [255, 0, 0, 255]));
            }
        }
        assert!(!r.last_frame_used_depth);
    }

    #[test]
    fn output_reservation_is_bounded_and_released_on_cancellation() {
        let view = View::tile(0, 0, 0, 256);
        let mut r = Renderer::new(r#"{"version":8,"sources":{},"layers":[]}"#, view).unwrap();
        r.trim_tiles(false);
        assert!(r.needs().is_empty());
        assert!(r.output_space.is_none());
        r.set_keep_buckets(false);
        r.trim_tiles(true);
        assert!(r.needs().is_empty());
        let reserved = r.output_space.as_ref().unwrap().get().unwrap();
        assert_eq!(reserved.pixels.capacity(), 256 * 256);
        assert_eq!(reserved.depth.capacity(), 0);
        let ptr = reserved.pixels.as_ptr();
        assert!(r.needs().is_empty());
        let pixels = r.render().unwrap();
        assert_eq!(pixels.as_ptr(), ptr.cast::<u8>());
        r.trim_tiles(true);
        assert!(r.needs().is_empty());
        r.trim_tiles(false);
        assert!(r.output_space.as_ref().unwrap().get().is_none());
        r.set_view(View { width: 2049, height: 2048, ..view });
        assert!(r.output_space.is_none());
        r.trim_tiles(false);
        assert!(r.needs().is_empty());
        assert_eq!(r.output_space.as_ref().unwrap().get().unwrap().pixels.capacity(), 0);
        r.set_keep_buckets(true);
        assert!(r.output_space.is_none());
    }

    #[test]
    fn overzoom_evicts_children_without_refetching_their_parent() {
        let style = r#"{"version":8,"sources":{"s":{"type":"vector","tiles":["/s/{z}/{x}/{y}"],"maxzoom":0}},"layers":[{"type":"line","id":"l","source":"s","source-layer":"lines","paint":{"line-width":32}}]}"#;
        let bytes = mvt::encode(&[mvt::Layer {
            name: "lines".into(),
            extent: 4096,
            features: vec![mvt::Feature {
                id: None,
                ty: mvt::GeomType::LineString,
                properties: Default::default(),
                geometry: mvt::Geometry::from_paths(vec![vec![[128, 512], [896, 512]]]),
            }],
        }]);
        let view = |i: u32| View { pixel_ratio: 0.125, ..View::tile(2, i % 4, i / 4, 512) };
        let mut renderer = Renderer::new(style, view(0)).unwrap();
        for need in renderer.needs() {
            renderer.provide(&need.url, Some(&bytes));
        }
        renderer.set_ticket(1);
        let first = renderer.render().unwrap();
        assert!(first.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
        for i in 1..16 {
            renderer.set_view(view(i));
            renderer.set_ticket(u64::from(i) + 1);
            renderer.render_retaining(1).unwrap();
        }
        // Keep slices needed by overlapping renders until the oldest ticket advances.
        let src = &renderer.sources["s"];
        assert!(src.slice_last_used.borrow().len() > MAX_CACHED_TILES);
        renderer.render().unwrap();
        let src = &renderer.sources["s"];
        assert_eq!(src.tiles.len(), 1);
        assert!(src.vector_layers.borrow().len() <= MAX_CACHED_TILES);
        assert!(src.buckets.borrow().len() <= MAX_CACHED_TILES);
        assert!(!src.slice_last_used.borrow().keys().any(|(_, tile)| *tile == TileId { z: 2, x: 0, y: 0 }));
        renderer.set_view(view(0));
        assert!(renderer.needs().is_empty());
        assert_eq!(renderer.render().unwrap(), first);

        // A single new slice must also evict the oldest unpinned child.
        let src = &renderer.sources["s"];
        assert_eq!(src.slice_last_used.borrow().len(), MAX_CACHED_TILES);
        assert!(src.vector_layers.borrow().len() <= MAX_CACHED_TILES);
        assert!(src.buckets.borrow().len() <= MAX_CACHED_TILES);

        renderer.trim_tiles(true);
        let src = &renderer.sources["s"];
        assert_eq!(src.tiles.len(), 1);
        assert!(src.vector_layers.borrow().is_empty());
        assert!(src.buckets.borrow().is_empty());
        assert!(src.slice_last_used.borrow().is_empty());
        assert_eq!(renderer.render().unwrap(), first);
        renderer.trim_tiles(false);
        assert!(renderer.sources["s"].tiles.is_empty());
        assert!(!renderer.needs().is_empty());
    }

    #[test]
    fn tile_view() {
        let v = View::tile(0, 0, 0, 512);
        assert_eq!((v.center, v.zoom), ([0.0, 0.0], 0.0));
        // 256px tiles sit one zoom level below 512px ones.
        let v = View::tile(1, 1, 0, 256);
        assert_eq!(v.zoom, 0.0);
        assert_eq!(v.center[0], 90.0);
        assert!((v.center[1] - 66.51326).abs() < 1e-5);
    }

    #[test]
    fn png_roundtrip_preserves_rgba_dimensions_and_margin_crop() {
        let style = r##"{"version":8,"sources":{"p":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},"layers":[{"id":"bg","type":"background","paint":{"background-color":"rgba(32,64,128,0.5)"}},{"id":"point","type":"circle","source":"p","paint":{"circle-radius":10,"circle-color":"rgba(255,0,0,0.5)"}}]}"##;
        for pixel_ratio in [1.0, 1.5, 2.0] {
            for margin in [0, 8] {
                let view = View {
                    center: [0.0, 0.0],
                    zoom: 1.0,
                    bearing: 0.0,
                    width: 63,
                    height: 47,
                    pixel_ratio,
                    margin,
                    tiled: false,
                };
                let mut renderer = Renderer::new(style, view).unwrap();
                let rgba = renderer.render().unwrap();
                let (width, height) = (
                    (view.width as f64 * pixel_ratio).round() as u32,
                    (view.height as f64 * pixel_ratio).round() as u32,
                );
                let png = encode_png(&rgba, width, height).unwrap();
                let mut reader = png::Decoder::new(std::io::Cursor::new(png)).read_info().unwrap();
                let mut decoded = vec![0; reader.output_buffer_size().unwrap()];
                let info = reader.next_frame(&mut decoded).unwrap();
                assert_eq!((info.width, info.height), (width, height));
                assert_eq!(info.color_type, png::ColorType::Rgba);
                assert_eq!(&decoded[..info.buffer_size()], &rgba);
            }
        }
    }

    #[test]
    fn png_rejects_mismatched_dimensions() {
        assert!(matches!(encode_png(&[0; 16], 3, 1), Err(Error::ImageEncoding(_))));
    }

    #[test]
    fn webp_roundtrip_is_lossless() {
        let rgba: Vec<u8> = (0..5 * 3 * 4).map(|i| (i * 37 % 256) as u8).collect();
        let webp = encode_webp(&rgba, 5, 3).unwrap();
        let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(webp)).unwrap();
        assert_eq!(decoder.dimensions(), (5, 3));
        let mut decoded = vec![0; decoder.output_buffer_size().unwrap()];
        decoder.read_image(&mut decoded).unwrap();
        assert_eq!(decoded, rgba);
        assert!(matches!(encode_webp(&rgba, 4, 3), Err(Error::ImageEncoding(_))));
    }

    #[test]
    fn jpeg_flattens_over_black() {
        // Opaque white beside transparent white: the second decodes as black.
        let rgba = [[255u8, 255, 255, 255]; 8].into_iter().chain([[255, 255, 255, 0]; 8]).flatten().collect::<Vec<_>>();
        let jpeg = encode_jpeg(&rgba, 16, 1, 100).unwrap();
        let mut decoder = zune_jpeg::JpegDecoder::new(&jpeg);
        let rgb = decoder.decode().unwrap();
        assert_eq!(decoder.dimensions(), Some((16, 1)));
        assert!(rgb[..3].iter().all(|&v| v > 240) && rgb[rgb.len() - 3..].iter().all(|&v| v < 15));
        assert!(matches!(encode_jpeg(&rgba, 4, 3, 90), Err(Error::ImageEncoding(_))));
    }

    #[test]
    fn opaque_jpeg_matches_encoding_from_rgb() {
        for (w, h) in [(1, 1), (17, 5), (33, 18), (64, 48)] {
            let rgb: Vec<u8> = (0..w as u32 * h as u32 * 3).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
            let rgba: Vec<u8> = rgb.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect();
            let mut expected = Vec::new();
            let mut encoder = jpeg_encoder::Encoder::new(&mut expected, 85);
            encoder.set_sampling_factor(jpeg_encoder::SamplingFactor::F_2_2);
            encoder.encode(&rgb, w, h, jpeg_encoder::ColorType::Rgb).unwrap();
            assert_eq!(encode_jpeg(&rgba, w.into(), h.into(), 85).unwrap(), expected, "{w}x{h}");
        }
    }

    #[test]
    fn geojson_source_filter_keeps_order_and_assigns_ids_after_filtering() {
        use serde_json::json;
        let point = |id| {
            json!({"type":"Feature", "id":id, "properties":{"original":id},
            "geometry":{"type":"Point","coordinates":[id,0]}})
        };
        let data = json!({"type":"FeatureCollection","features":[point(1),point(7),point(2),point(4)]});
        let url = "local.geojson";
        for remote in [false, true] {
            let source_data = if remote { json!(url) } else { data.clone() };
            let style = json!({"version":8,"sources":{"g":{"type":"geojson","data":source_data,
                "filter":[">",["id"],2],"generateId":true}},
                "layers":[{"id":"points","type":"circle","source":"g"}]});
            let mut renderer = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 128)).unwrap();
            if remote {
                renderer.provide(url, Some(data.to_string().as_bytes()));
            }
            let Data::GeoJson { index, .. } = &renderer.sources["g"].data else { panic!() };
            let tile = index.tile(0, 0, 0);
            assert_eq!(tile.features.len(), 2);
            for (i, original) in [7., 4.].into_iter().enumerate() {
                let feature = &tile.features[i];
                assert_eq!(feature.id.as_ref().unwrap().wire_id(), Some(i as u64));
                assert_eq!(feature.properties.get("original").unwrap().as_f64(), Some(original));
            }
        }
    }

    #[test]
    fn source_filter_precedes_clustering_and_property_reduction() {
        let data = serde_json::json!({
            "type": "FeatureCollection",
            "features": [
                {"type":"Feature","properties":{"keep":true,"amount":3},"geometry":{"type":"Point","coordinates":[0,0]}},
                {"type":"Feature","properties":{"keep":true,"amount":5},"geometry":{"type":"Point","coordinates":[0.1,0]}},
                {"type":"Feature","properties":{"keep":false,"amount":100},"geometry":{"type":"Point","coordinates":[0.2,0]}}
            ]
        });
        let mut source = serde_json::json!({
            "type": "geojson", "filter": ["==", ["get", "keep"], true],
            "cluster": true, "clusterProperties": {
                "total": ["+", ["get", "amount"]],
                "peak": ["max", ["get", "amount"]]
            }
        });
        let clustered = geojson_index(&data, &source).tile(0, 0, 0);
        assert_eq!(clustered.features.len(), 1);
        let props = &clustered.features[0].properties;
        assert_eq!(props.get("point_count").and_then(|v| v.as_f64()), Some(2.0));
        assert_eq!(props.get("total").and_then(|v| v.as_f64()), Some(8.0));
        assert_eq!(props.get("peak").and_then(|v| v.as_f64()), Some(5.0));
        // Source filtering also applies when clustering is disabled.
        source["cluster"] = J::Bool(false);
        let unclustered = geojson_index(&data, &source).tile(0, 0, 0);
        assert_eq!(unclustered.features.len(), 2);
    }

    #[test]
    fn interleaved_projected_cameras_reuse_only_matching_meshes() {
        let style = r#"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[1.01,1.01],[1.025,1.01],[1.025,1.025],[1.01,1.025],[1.01,1.01]]]}}},"layers":[{"id":"a","type":"fill","source":"g"}]}"#;
        let a = reproject::ProjectedView {
            projjson: test_crs::geographic(),
            bbox: [1., 1., 1.04, 1.04],
            bearing: 0.,
            width: 96,
            height: 96,
            pixel_ratio: 1.,
            margin: 0,
            tiled: false,
        };
        let b = reproject::ProjectedView { bearing: 23., margin: 3, pixel_ratio: 2., ..a.clone() };
        let make = || Renderer::new(style, View::tile(0, 0, 0, 128)).unwrap();
        let mut r = make();
        r.set_projected_view(&a).unwrap();
        let camera = r.view;
        let first = Rc::clone(r.active_warp().unwrap());
        let expected = r.render().unwrap();
        assert!(expected.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
        r.reuse_projected_views(true);
        r.set_projected_view(&b).unwrap();
        assert!(Rc::ptr_eq(&first.grids, &r.active_warp().unwrap().grids));
        let mut fresh = make();
        fresh.set_projected_view(&b).unwrap();
        assert!(r.render().unwrap() == fresh.render().unwrap());
        let bad = reproject::ProjectedView { projjson: "{}".into(), ..a.clone() };
        assert!(r.set_projected_view(&bad).is_err());
        r.set_projected_view(&a).unwrap();
        assert_eq!(r.view, camera);
        assert!(Rc::ptr_eq(&first, r.active_warp().unwrap()));
        assert!(r.render().unwrap() == expected);
        for n in 1..=5 {
            r.set_projected_view(&reproject::ProjectedView { bearing: n as f64, ..a.clone() }).unwrap();
        }
        assert_eq!(r.suspended.as_ref().unwrap().len(), 3);
        r.set_projected_view(&a).unwrap();
        assert!(!Rc::ptr_eq(&first, r.active_warp().unwrap()));
        let other = reproject::ProjectedView { projjson: format!("{} ", a.projjson), ..a };
        r.set_projected_view(&other).unwrap();
        assert!(!Rc::ptr_eq(&first.grids, &r.active_warp().unwrap().grids));
        assert!(r.suspended.as_ref().unwrap().is_empty());
        r.reuse_projected_views(false);
        assert!(r.suspended.is_none());
    }

    #[test]
    fn projected_symbol_cache_tracks_output_density_when_the_picture_is_downscaled() {
        let style = r#"{"version":8,"sprite":"/sheet","sources":{"g":{"type":"geojson","data":{"type":"Point","coordinates":[0,84]}}},"layers":[{"id":"marker","source":"g","type":"symbol","layout":{"icon-image":"red"}}]}"#;
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 64)).unwrap();
        let view = reproject::ProjectedView {
            projjson: test_crs::projected("Orthographic", test_crs::WGS84, &[("Latitude of natural origin", 90.)]),
            bbox: [-900000., -900000., 900000., 900000.],
            bearing: 0.,
            width: 96,
            height: 96,
            pixel_ratio: 1.,
            margin: 0,
            tiled: false,
        };
        r.set_projected_view(&view).unwrap();
        assert!(r.transform.pixel_ratio < view.pixel_ratio);
        r.provide("/sheet.json", Some(br#"{"red":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
        r.provide("/sheet.png", Some(&encode_png(&[255, 0, 0, 255].repeat(64), 8, 8).unwrap()));
        let img = r.render_frame(0, None).unwrap().0;
        assert!(img.as_chunks::<4>().0.contains(&[255, 0, 0, 255]));
        let mut found = false;
        for buckets in r.sources["g"].buckets.borrow().values() {
            for key in buckets.borrow().keys() {
                if let render::BucketKey::Symbol { pixel_ratio, .. } = key {
                    found = true;
                    assert_eq!(f64::from_bits(*pixel_ratio), view.pixel_ratio);
                }
            }
        }
        assert!(found);
    }

    #[test]
    fn empty_projected_view_preserves_the_active_sprite_density() {
        let style = r#"{"version":8,"sprite":"/sheet","sources":{},"layers":[{"id":"b","type":"background","paint":{"background-pattern":"red"}}]}"#;
        let crs = test_crs::projected("Orthographic", test_crs::WGS84, &[]);
        let png = encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap();
        for (ratio, suffix, other) in [(1., "", 2.), (2., "@2x", 1.)] {
            let view = View { pixel_ratio: ratio, tiled: false, ..View::tile(0, 0, 0, 64) };
            let mut r = Renderer::new(style, view).unwrap();
            r.provide(
                &format!("/sheet{suffix}.json"),
                Some(br#"{"red":{"x":0,"y":0,"width":4,"height":4,"pixelRatio":1}}"#),
            );
            r.provide(&format!("/sheet{suffix}.png"), Some(&png));
            let first = r.render().unwrap();
            assert!(first.as_chunks::<4>().0.contains(&[255, 0, 0, 255]));
            let empty = reproject::ProjectedView {
                projjson: crs.clone(),
                bbox: [9e6, 9e6, 10e6, 10e6],
                bearing: 0.,
                width: 64,
                height: 64,
                pixel_ratio: other,
                margin: 0,
                tiled: false,
            };
            r.set_projected_view(&empty).unwrap();
            assert!(r.needs().is_empty());
            let blank = r.render().unwrap();
            assert_eq!(blank.len(), (64 * other as usize).pow(2) * 4);
            assert!(blank.iter().all(|&byte| byte == 0));
            r.set_view(view);
            assert!(r.needs().is_empty());
            assert_eq!(r.render().unwrap(), first);

            // Even a style change while the view is empty must leave the
            // new sprite sources aligned with the last usable camera.
            r.set_projected_view(&empty).unwrap();
            r.set_style(&style.replace("/sheet", "/new")).unwrap();
            r.set_view(view);
            let urls: Vec<_> = r.needs().into_iter().map(|need| need.url).collect();
            assert_eq!(urls, [format!("/new{suffix}.json"), format!("/new{suffix}.png")]);
        }
    }

    #[test]
    fn host_pixels_replace_only_color_decoding() {
        let rgba = [200, 30, 40, 128, 0, 40, 110, 255].repeat(8);
        let png = encode_png(&rgba, 4, 4).unwrap();
        let render = |style: &str, deliver: &dyn Fn(&mut Renderer, &str)| {
            let mut r = Renderer::new(style, View::tile(0, 0, 0, 64)).unwrap();
            for url in r.needs() {
                deliver(&mut r, &url.url);
            }
            assert!(r.needs().is_empty());
            r.render().unwrap()
        };
        let raster = r#"{"version":8,"sources":{"s":{"type":"raster","tiles":["/t"],"tileSize":512}},"layers":[{"id":"r","type":"raster","source":"s"}]}"#;
        let image = r#"{"version":8,"sources":{"s":{"type":"image","url":"/t","coordinates":[[-90,60],[90,60],[90,-60],[-90,-60]]}},"layers":[{"id":"r","type":"raster","source":"s"}]}"#;
        for style in [raster, image] {
            let expected = render(style, &|r, url| r.provide(url, Some(&png)));
            assert!(expected.iter().any(|&x| x != 0));
            // The bytes are not an image, so a match proves that the pixels were used.
            let pixels = render(style, &|r, url| {
                assert!(r.wants_pixels(url));
                assert!(!r.wants_pixels("/other"));
                r.provide_decoded(url, b"?", 4, 4, &rgba);
                assert!(!r.wants_pixels(url));
            });
            assert_eq!(pixels, expected);
            for (w, h) in [(0, 4), (4, 5), (usize::MAX, 4)] {
                assert_eq!(render(style, &|r, url| r.provide_decoded(url, &png, w, h, &rgba)), expected);
            }
        }
        let dem = r#"{"version":8,"sources":{"s":{"type":"raster-dem","tiles":["/t"]}},"layers":[{"id":"h","type":"hillshade","source":"s"}]}"#;
        let height_rgba: Vec<u8> = (0..64u8).flat_map(|i| [1, i * 3, i, 255]).collect();
        let heights_png = encode_png(&height_rgba, 8, 8).unwrap();
        let heights_webp = encode_webp(&height_rgba, 8, 8).unwrap();
        assert!(is_simple_lossless_webp(&heights_webp));
        let expected = render(dem, &|r, url| r.provide(url, Some(&heights_png)));
        // PNG DEM ignores host pixels and decodes from bytes.
        let from_png = render(dem, &|r, url| {
            assert!(!r.wants_pixels(url));
            assert!(r.wants_dem_pixels(url));
            r.provide_decoded(url, &heights_png, 4, 4, &rgba);
            assert!(!r.wants_dem_pixels(url));
        });
        assert_eq!(from_png, expected);
        // Simple lossless WebP (VP8L) DEM uses host-decoded RGBA pixels directly.
        let fake_vp8l_header = b"RIFF\x10\x00\x00\x00WEBPVP8L\x00\x00\x00\x00";
        let from_vp8l_pixels = render(dem, &|r, url| {
            assert!(r.wants_dem_pixels(url));
            r.provide_decoded(url, fake_vp8l_header, 8, 8, &height_rgba);
        });
        assert_eq!(from_vp8l_pixels, expected);
        // Wrong dimensions (non-square) on VP8L DEM fall back to decoding the WebP bytes.
        let from_vp8l_fallback = render(dem, &|r, url| {
            r.provide_decoded(url, &heights_webp, 4, 8, &[0u8; 4 * 8 * 4]);
        });
        assert_eq!(from_vp8l_fallback, expected);
    }

    #[test]
    fn tile_ratio_routes_late_responses_to_the_requested_density() {
        let style = r#"{"version":8,"sources":{"s":{"type":"raster","tiles":["/t{ratio}"],"tileSize":512}},"layers":[{"id":"r","type":"raster","source":"s"}]}"#;
        let view = View::tile(0, 0, 0, 512);
        let mut r = Renderer::new(style, view).unwrap();
        assert_eq!(r.needs(), [Resource { url: "/t".into() }]);
        r.set_view(View { pixel_ratio: 1.5, ..view });
        assert_eq!(r.needs(), [Resource { url: "/t@2x".into() }]);
        let red = encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap();
        r.provide("/t", Some(&red));
        assert_eq!(r.needs(), [Resource { url: "/t@2x".into() }]);
        r.provide("/t@2x", Some(&[]));
        r.set_view(View { pixel_ratio: 2., ..view });
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap().iter().all(|&v| v == 0));
        r.set_view(view);
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap().as_chunks::<4>().0.contains(&[255, 0, 0, 255]));
        r.trim_tiles(false);
        assert_eq!(r.needs(), [Resource { url: "/t".into() }]);
        let mut fixed = Renderer::new(&style.replace("{ratio}", ""), view).unwrap();
        fixed.needs();
        fixed.provide("/t", Some(&[]));
        fixed.set_view(View { pixel_ratio: 2., ..view });
        assert!(fixed.needs().is_empty());
    }

    #[test]
    fn a_tilejson_url_is_fetched_beside_inline_tiles() {
        let style = r#"{"version":8,"sources":{"a":{"type":"raster","url":"tj.json","tiles":["inline/{z}/{x}/{y}"]}},"layers":[{"id":"a","type":"raster","source":"a"}]}"#;
        let mut r = Renderer::new(style, View::tile(2, 1, 1, 512)).unwrap();
        let urls = |r: &Renderer| r.needs().into_iter().map(|n| n.url).collect::<Vec<_>>();
        assert_eq!(urls(&r), ["tj.json"]);
        // The document supplies `maxzoom`; the style's `tiles` win over the document's.
        r.provide("tj.json", Some(br#"{"tiles":["doc/{z}/{x}/{y}"],"maxzoom":0}"#));
        assert_eq!(urls(&r), ["inline/0/0/0"]);
        // An empty `url` is no document to fetch.
        let style = style.replace("tj.json", "");
        assert_eq!(urls(&Renderer::new(&style, View::tile(2, 1, 1, 512)).unwrap()), ["inline/2/1/1"]);
    }

    #[test]
    fn an_image_source_without_a_url_requests_nothing() {
        let style = r#"{"version":8,"sources":{"a":{"type":"image","coordinates":[[-10,10],[10,10],[10,-10],[-10,-10]]}},"layers":[{"id":"a","type":"raster","source":"a"}]}"#;
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 64)).unwrap();
        assert!(r.needs().is_empty());
        r.render().unwrap();
    }

    #[test]
    fn tilejson_tile_size_and_encoding() {
        // The TileJSON may carry `tileSize`/`encoding` (e.g. terrarium DEMs); the style wins.
        let tj = serde_json::json!({"tiles": ["t/{z}/{x}/{y}.webp"], "tileSize": 512, "encoding": "terrarium"});
        let resolve = |src| TileJson::resolve(VmSource::from_json(src).tiled().unwrap(), Some(&tj));
        let from_tilejson = resolve(serde_json::json!({"type": "raster-dem", "url": "x"}));
        assert_eq!((from_tilejson.tile_size, from_tilejson.encoding), (512.0, DemEncoding::Terrarium));
        let overridden = resolve(serde_json::json!({"type":"raster-dem", "tileSize": 256, "encoding": "mapbox"}));
        assert_eq!((overridden.tile_size, overridden.encoding), (256.0, DemEncoding::Mapbox));
    }

    #[test]
    fn zero_exaggeration_leaves_the_background_untouched() {
        let png = encode_png(&[1, 2, 3, 255].repeat(64 * 64), 64, 64).unwrap();
        for method in ["basic", "multidirectional", "standard", "combined", "igor"] {
            let style = serde_json::json!({"version":8,"sources":{"d":{"type":"raster-dem","tileSize":64,"tiles":["/d"]}},
                "layers":[{"id":"h","type":"hillshade","source":"d","paint":{"hillshade-method":method,"hillshade-exaggeration":0}}]});
            let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 64)).unwrap();
            for req in r.needs() {
                r.provide(&req.url, Some(&png));
            }
            assert!(r.render().unwrap().iter().all(|&b| b == 0), "{method}");
        }
    }

    #[test]
    fn hillshade_requests_dem_and_renders_with_margin() {
        let style = r##"{"version":8,"sources":{"dem":{"type":"raster-dem","tiles":["/dem/{z}/{x}/{y}.png"],"tileSize":64,"maxzoom":10}},"layers":[{"id":"bg","type":"background","paint":{"background-color":"white"}},{"id":"shade","type":"hillshade","source":"dem"}]}"##;
        // A curved elevation surface must produce visible, varying shading. This exercises
        // the entire source/provide/draw path, rather than only the DEM slope calculation.
        let data: Vec<u8> = (0..64)
            .flat_map(|_| {
                (0..64).flat_map(|x| {
                    let elevation = (x as f64 / 63.0 * std::f64::consts::PI).sin() * 4000.0;
                    let packed = ((elevation + 10000.0) * 10.0).round() as u32;
                    [(packed >> 16) as u8, (packed >> 8) as u8, packed as u8, 255]
                })
            })
            .collect();
        let png = encode_png(&data, 64, 64).unwrap();
        for margin in [0, 8] {
            let view = View { margin, ..View::tile(10, 512, 512, 64) };
            let mut renderer = Renderer::new(style, view).unwrap();
            assert!(!renderer.needs().is_empty(), "DEM tiles must be requested");
            for resource in renderer.needs() {
                renderer.provide(&resource.url, Some(&png));
            }
            assert!(renderer.needs().is_empty());
            let rgba = renderer.render().unwrap();
            assert_eq!(rgba.len(), 64 * 64 * 4);
            let center_row = &rgba[32 * 64 * 4..33 * 64 * 4];
            assert!(
                center_row.as_chunks::<4>().0.iter().any(|p| *p != [255; 4]),
                "Hillshade must change the white background"
            );
            assert!(
                center_row.as_chunks::<4>().0.iter().any(|p| p != &center_row[..4]),
                "A curved DEM must have varying shading"
            );
        }
    }

    #[test]
    fn background_only() {
        let style = r##"{"version":8,"sources":{},"layers":[{"id":"bg","type":"background","paint":{"background-color":"#ff0000"}}]}"##;
        let mut r = Renderer::new(
            style,
            View {
                center: [0.0, 0.0],
                zoom: 0.0,
                bearing: 0.0,
                width: 4,
                height: 4,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            },
        )
        .unwrap();
        assert!(r.needs().is_empty());
        let px = r.render().unwrap();
        assert_eq!(&px[..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn solid_background_matches_normal_pass_under_translucent_layers() {
        let mut style = serde_json::json!({
            "version": 8,
            "sources": {"g":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
            "layers": [
                {"id":"base","type":"background","paint":{"background-color":"#123456"}},
                {"id":"wash","type":"background","paint":{"background-opacity":0.4}},
                {"id":"dot","type":"circle","source":"g","paint":{"circle-radius":12,"circle-opacity":0.6,"circle-color":"red"}}
            ]
        });
        let render = |style: &serde_json::Value| {
            let view = View {
                center: [0.0, 0.0],
                width: 64,
                height: 64,
                zoom: 2.0,
                bearing: 23.0,
                ..View::tile(0, 0, 0, 512)
            };
            Renderer::new(&style.to_string(), view).unwrap().render().unwrap()
        };
        let solid = render(&style);
        let pixels = solid.as_chunks::<4>().0;
        assert!(pixels.iter().all(|p| p[3] == 255));
        assert_ne!(pixels[0], pixels[32 * 64 + 32]);
        // A hidden first layer forces the ordinary background draw.
        style["layers"].as_array_mut().unwrap().insert(
            0,
            serde_json::json!({
                "id":"hidden","type":"background","layout":{"visibility":"none"}
            }),
        );
        assert_eq!(solid, render(&style));
    }

    #[test]
    fn overlapping_renders_keep_each_others_tiles() {
        // Render 1 is given its tiles, then renders 2.. draw many other tiles meanwhile: with
        // ticket 1 still in progress, its tiles stay; without (oldest = the current ticket, or 0 for
        // none), they are evicted.
        let style = r#"{"version":8,"sources":{"v":{"type":"vector","tiles":["t/{z}/{x}/{y}"]}},"layers":[{"id":"f","type":"fill","source":"v","source-layer":"l"}]}"#;
        let provide_all = |r: &mut Renderer| {
            for need in r.needs() {
                r.provide(&need.url, None);
            }
        };
        for (retain, zero) in [(true, false), (false, false), (false, true)] {
            let mut r = Renderer::new(style, View::tile(3, 0, 0, 512)).unwrap();
            r.set_ticket(1);
            provide_all(&mut r);
            for ticket in 2..20 {
                r.set_view(View::tile(3, ticket as u32 % 8, ticket as u32 / 8 + 2, 512));
                r.set_ticket(ticket);
                provide_all(&mut r);
                let oldest = if retain {
                    1
                } else if zero {
                    0
                } else {
                    ticket
                };
                r.render_retaining(oldest).unwrap();
            }
            r.set_view(View::tile(3, 0, 0, 512));
            r.set_ticket(1);
            assert_eq!(r.needs().is_empty(), retain, "retain {retain}, zero {zero}");
        }
    }

    #[test]
    fn compiled_style_keeps_requests_and_export_selection_independent() {
        let json = r#"{"version":8,"sources":{"v":{"type":"vector","url":"/v"}},
            "layers":[{"id":"a","type":"line","source":"v","source-layer":"roads"}]}"#;
        let style = CompiledStyle::compile(json).unwrap();
        let view = View::tile(0, 0, 0, 128);
        let mut a = Renderer::from_style(&style, view);
        let mut b = Renderer::from_style(&style, view);
        drop(style);
        assert!(Rc::ptr_eq(&a.style, &b.style));
        assert_eq!(a.needs()[0].url, "/v");
        a.provide("/v", None);
        a.set_export_source(Some("v")).unwrap();
        assert!(a.sources["v"].all_layers);
        assert!(!b.sources["v"].all_layers);
        assert_eq!(b.needs()[0].url, "/v");
        b.provide("/v", Some(br#"{"tiles":["/tiles/{z}/{x}/{y}"]}"#));
        assert_eq!(b.needs()[0].url, "/tiles/0/0/0");
    }

    #[test]
    fn line_cache_matches_fresh_after_dpr_round_trip() {
        // At DPR 2 the 5 px line needs triangles. At DPR 1 it uses the segment painter.
        // Cover both the shared painter and per-feature paint, and both bucket creation orders.
        for width in [serde_json::json!(5), serde_json::json!(["get", "w"])] {
            let style = serde_json::json!({
                "version": 8,
                "sources": {"g": {"type": "geojson", "tolerance": 0, "data": {
                    "type": "Feature", "properties": {"w":5},
                    "geometry": {"type": "LineString", "coordinates": [[-53,-24],[4,32],[-31,7],[47,-28]]}
                }}},
                "layers": [{"id":"l","source":"g","type":"line",
                    "layout":{"line-join":"round","line-cap":"round"}, "paint":{"line-width":width}}]
            })
            .to_string();
            let thin = View::tile(0, 0, 0, 512);
            let thick = View { pixel_ratio: 2., ..thin };
            let fresh = Renderer::new(&style, thin).unwrap().render().unwrap();
            assert!(fresh.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
            for first in [thin, thick] {
                let mut renderer = Renderer::new(&style, first).unwrap();
                renderer.render().unwrap();
                renderer.set_view(thick);
                renderer.render().unwrap();
                renderer.set_view(thin);
                let again = renderer.render().unwrap();
                let changed =
                    again.as_chunks::<4>().0.iter().zip(fresh.as_chunks::<4>().0).filter(|(a, b)| a != b).count();
                assert_eq!(changed, 0, "width={width}, initial DPR={}", first.pixel_ratio);
            }
        }
    }

    #[test]
    fn reused_renderer_matches_fresh_renders() {
        // Polygons and round-joined lines over the whole world, so that every tile has buckets.
        let mut features = Vec::new();
        for i in 0..64 {
            let (x, y) = (-178.0 + (i % 8) as f64 * 45.0, -82.0 + (i / 8) as f64 * 21.0);
            features.push(serde_json::json!({"type": "Feature", "properties": {"k": i % 3}, "geometry": {"type": "Polygon", "coordinates": [[[x, y], [x + 40.0, y + 3.0], [x + 15.0, y + 19.0], [x, y]]]}}));
            features.push(serde_json::json!({"type": "Feature", "properties": {"k": i % 3}, "geometry": {"type": "LineString", "coordinates": [[x, y], [x + 50.0, y + 15.0], [x + 10.0, y + 25.0]]}}));
        }
        let style = serde_json::json!({"version": 8, "sprite": "/sprite", "sources": {"g": {"type": "geojson", "maxzoom": 3, "data": {"type": "FeatureCollection", "features": features}}}, "layers": [
            {"id": "f", "type": "fill", "source": "g", "paint": {"fill-color": ["match", ["get", "k"], 0, "#c33", 1, "#3c3", "#33c"], "fill-opacity": 0.7}},
            {"id": "l", "type": "line", "source": "g", "layout": {"line-join": "round", "line-cap": "round"}, "paint": {"line-width": 3}},
            // Shares the fill buckets of "f" (same layout), drawn after another layer.
            {"id": "f2", "type": "fill", "source": "g", "paint": {"fill-color": "#000", "fill-opacity": 0.2}},
            // Line labels depend on the world copy; icon sizes on the sprite's pixel ratio.
            {"id": "s", "type": "symbol", "source": "g", "layout": {"icon-image": "marker", "symbol-placement": "line", "symbol-spacing": 40}},
        ]})
        .to_string();
        let png = encode_png(&[0, 0, 0, 255].repeat(64), 8, 8).unwrap();
        let render = |r: &mut Renderer| {
            for need in r.needs() {
                let ratio = if need.url.contains("@2x") { 2 } else { 1 };
                let json = format!(r#"{{"marker":{{"x":0,"y":0,"width":8,"height":8,"pixelRatio":{ratio}}}}}"#);
                r.provide(&need.url, Some(if need.url.ends_with(".json") { json.as_bytes() } else { &png }));
            }
            assert!(r.needs().is_empty());
            r.render().unwrap()
        };
        // The 64 z3 tiles exceed MAX_CACHED_TILES and are revisited after eviction. z4 views
        // overzoom the same z3 tiles, whose buckets differ by zoom.
        let tile = |z: u8, x: u32, y: u32| View { margin: 16, pixel_ratio: 0.25, ..View::tile(z, x, y, 512) };
        let mut views: Vec<View> = (0..64).map(|i| tile(3, i % 8, i / 8)).collect();
        views.extend((0..16).map(|i| tile(4, 4 + i % 4, 4 + i / 4)));
        views.extend((0..64).map(|i| tile(3, i % 8, i / 8)));
        views.push(View { pixel_ratio: 0.5, ..views[9] });
        views.push(View { pixel_ratio: 2.0, ..views[9] });
        // Another world copy of a cached tile.
        views.push(View { center: [views[9].center[0] + 360.0, views[9].center[1]], ..views[9] });
        let compiled = CompiledStyle::compile(&style).unwrap();
        let mut shared = Renderer::from_style(&compiled, views[0]);
        let mut drawn = 0;
        for (i, &view) in views.iter().enumerate() {
            shared.set_view(view);
            let rgba = render(&mut shared);
            assert_eq!(rgba, render(&mut Renderer::new(&style, view).unwrap()), "view {i}");
            let mut once = Renderer::from_style(&compiled, view);
            once.set_keep_buckets(false);
            assert_eq!(rgba, render(&mut once), "view {i} without keeping buckets");
            drawn += rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0) as usize;
        }
        assert!(drawn > views.len() / 2);
        let src = &shared.sources["g"];
        assert!(src.last_used.borrow().len() <= MAX_CACHED_TILES + 16);
        assert!(src.buckets.borrow().len() <= MAX_CACHED_TILES + 16);
    }

    #[test]
    fn tile_view_labels_match_across_tile_borders() {
        // Overlapping icons around the border of the z2 tiles 1/1 and 2/1 (and lines with
        // icons along them across it); the GeoJSON tiles' buffer holds them all.
        let mut features = Vec::new();
        for i in 0..120 {
            let (lng, lat) = (((i * 37) % 41) as f64 / 41.0 * 16.0 - 8.0, ((i * 53) % 97) as f64 / 97.0 * 60.0 + 5.0);
            features.push(serde_json::json!({"type": "Feature", "properties": {}, "geometry": {"type": "Point", "coordinates": [lng, lat]}}));
        }
        for i in 0..6 {
            let lat = 10.0 + i as f64 * 10.0;
            features.push(serde_json::json!({"type": "Feature", "properties": {}, "geometry": {"type": "LineString", "coordinates": [[-40.0, lat], [40.0, lat + 3.0]]}}));
        }
        let style = serde_json::json!({"version": 8, "sprite": "/sprite", "sources": {"g": {"type": "geojson", "buffer": 512, "data": {"type": "FeatureCollection", "features": features}}}, "layers": [
            {"id": "lines", "type": "symbol", "source": "g", "filter": ["==", ["geometry-type"], "LineString"], "layout": {"icon-image": "marker", "icon-size": 2, "symbol-placement": "line", "symbol-spacing": 60}},
            {"id": "points", "type": "symbol", "source": "g", "filter": ["==", ["geometry-type"], "Point"], "layout": {"icon-image": "marker", "icon-size": 3}},
        ]})
        .to_string();
        let png = encode_png(&[0, 0, 0, 255].repeat(64), 8, 8).unwrap();
        let render = |tiled: bool, x: u32| {
            let mut r = Renderer::new(&style, View { tiled, ..View::tile(2, x, 1, 512) }).unwrap();
            for need in r.needs() {
                let json = r#"{"marker":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
                r.provide(&need.url, Some(if need.url.ends_with(".json") { json.as_bytes() } else { &png }));
            }
            assert!(r.needs().is_empty());
            r.render().unwrap()
        };
        // Rows where the left tile's last column and the right tile's first column disagree,
        // and rows where a label crosses the border.
        let seam = |tiled: bool| {
            let (left, right) = (render(tiled, 1), render(tiled, 2));
            let row = |rgba: &[u8], y: usize, x: usize| rgba[(y * 512 + x) * 4 + 3] > 0;
            let broken = (0..512).filter(|&y| row(&left, y, 511) != row(&right, y, 0)).count();
            let crossing = (0..512).filter(|&y| row(&left, y, 511) && row(&right, y, 0)).count();
            (broken, crossing)
        };
        let (broken, crossing) = seam(true);
        assert_eq!(broken, 0);
        assert!(crossing > 0);
        // Placed for the view alone (a camera, not a tile), labels are cut at its border.
        assert!(seam(false).0 > 0);
    }

    #[test]
    fn tile_view_margin_changes_nothing() {
        // Overlapping icons of two layers (one with sort keys) around a block of z12 tiles. A tile
        // drawn with its neighbors (a margin) places its labels from them; alone, from its buffer.
        let mut seed = 11u64;
        let mut rand = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let at = |x: f64, y: f64| {
            let n = 4096.0;
            [x / n * 360.0 - 180.0, (std::f64::consts::PI * (1.0 - 2.0 * y / n)).sinh().atan().to_degrees()]
        };
        let features: Vec<_> = (0..900)
            .map(|i| {
                let p = at(2199.0 + rand() * 5.0, 1342.0 + rand() * 5.0);
                let (size, dx, dy) = (1.5 + rand() * 4.5, (rand() - 0.5) * 16.0, (rand() - 0.5) * 6.0);
                serde_json::json!({"type": "Feature", "properties": {"rank": i % 5, "big": i % 7 == 0, "size": size, "offset": [dx, dy]}, "geometry": {"type": "Point", "coordinates": p}})
            })
            .collect();
        let style = serde_json::json!({"version": 8, "sprite": "/sprite", "sources": {"g": {"type": "geojson", "buffer": 512, "data": {"type": "FeatureCollection", "features": features}}}, "layers": [
            {"id": "big", "type": "symbol", "source": "g", "filter": ["get", "big"], "layout": {"icon-image": "marker", "icon-size": ["get", "size"], "icon-offset": ["get", "offset"]}},
            {"id": "small", "type": "symbol", "source": "g", "filter": ["!", ["get", "big"]], "layout": {"icon-image": "marker", "icon-size": ["get", "size"], "icon-offset": ["get", "offset"], "symbol-sort-key": ["get", "rank"]}},
        ]})
        .to_string();
        let png = encode_png(&[0, 0, 0, 255].repeat(64), 8, 8).unwrap();
        let render = |view: View| {
            let mut r = Renderer::new(&style, view).unwrap();
            for need in r.needs() {
                let json = r#"{"marker":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
                r.provide(&need.url, Some(if need.url.ends_with(".json") { json.as_bytes() } else { &png }));
            }
            assert!(r.needs().is_empty());
            r.render().unwrap()
        };
        for (x, y) in (0..16).map(|i| (2200 + i % 4, 1343 + i / 4)) {
            let alone = render(View::tile(12, x, y, 512));
            assert!(alone.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
            for margin in [64, 256] {
                assert!(alone == render(View { margin, ..View::tile(12, x, y, 512) }), "12/{x}/{y} margin {margin}");
            }
        }
    }

    #[test]
    fn projected_tile_views_join_and_margin_changes_nothing() {
        // Overlapping icons around the border of the tiles 2/1/1 and 2/2/1 of a longlat grid. A
        // projected view's size includes its margin: the tile's border is inside it.
        let features: Vec<_> = (0..120)
            .map(|i| {
                let (lng, lat) = (((i * 37) % 41) as f64 / 41.0 * 16.0 - 8.0, ((i * 53) % 97) as f64 / 97.0 * 60.0 + 5.0);
                serde_json::json!({"type": "Feature", "properties": {}, "geometry": {"type": "Point", "coordinates": [lng, lat]}})
            })
            .collect();
        let style = serde_json::json!({"version": 8, "sprite": "/sprite", "sources": {"g": {"type": "geojson", "buffer": 512, "data": {"type": "FeatureCollection", "features": features}}}, "layers": [
            {"id": "points", "type": "symbol", "source": "g", "layout": {"icon-image": "marker", "icon-size": 3}},
        ]})
        .to_string();
        let png = encode_png(&[0, 0, 0, 255].repeat(64), 8, 8).unwrap();
        let grid = reproject::TileMatrixSet::Quad { origin: [-180.0, 180.0], extent_at_zoom0: 360.0 };
        let render = |x: u32, margin: u32| {
            let view = reproject::ProjectedView::tile(&test_crs::geographic(), &grid, 2, x, 1, 512).unwrap();
            let mut r = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
            r.set_projected_view(&reproject::ProjectedView { margin, ..view }).unwrap();
            for need in r.needs() {
                let json = r#"{"marker":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
                r.provide(&need.url, Some(if need.url.ends_with(".json") { json.as_bytes() } else { &png }));
            }
            assert!(r.needs().is_empty());
            r.render().unwrap()
        };
        let (left, right) = (render(1, 0), render(2, 0));
        let row = |rgba: &[u8], y: usize, x: usize| rgba[(y * 512 + x) * 4 + 3] > 0;
        assert!((0..512).all(|y| row(&left, y, 511) == row(&right, y, 0)));
        assert!((0..512).any(|y| row(&left, y, 511)));
        assert!(left == render(1, 64), "tile 2/1/1");
        assert!(right == render(2, 64), "tile 2/2/1");
    }

    #[test]
    fn projected_compact_margin_matches_zero_margin_with_bearing_and_data_driven_paint() {
        let style = serde_json::json!({
            "version": 8,
            "sources": {
                "g": {
                    "type": "geojson",
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            {
                                "type": "Feature",
                                "properties": {"c": "#cc4422", "o": 0.75},
                                "geometry": {"type": "Polygon", "coordinates": [[[8.0, 48.0], [16.0, 48.0], [16.0, 54.0], [8.0, 54.0], [8.0, 48.0]]]}
                            },
                            {
                                "type": "Feature",
                                "properties": {"c": "#2266cc", "r": 6.0},
                                "geometry": {"type": "Point", "coordinates": [12.0, 51.0]}
                            }
                        ]
                    }
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#eef4f8"}},
                {"id": "poly", "type": "fill", "source": "g", "filter": ["==", ["geometry-type"], "Polygon"],
                    "paint": {"fill-color": ["get", "c"], "fill-opacity": ["get", "o"], "fill-outline-color": "#112233"}},
                {"id": "pt", "type": "circle", "source": "g", "filter": ["==", ["geometry-type"], "Point"],
                    "paint": {"circle-color": ["get", "c"], "circle-radius": ["get", "r"], "circle-stroke-width": 1.5}}
            ]
        })
        .to_string();
        let crs = test_crs::projected(
            "Lambert Azimuthal Equal Area",
            test_crs::WGS84,
            &[
                ("Latitude of natural origin", 52.0),
                ("Longitude of natural origin", 10.0),
                ("False easting", 4321000.0),
                ("False northing", 3210000.0),
            ],
        );
        let render = |margin| {
            let mut r = Renderer::new(&style, View::tile(0, 0, 0, 64)).unwrap();
            r.set_projected_view(&reproject::ProjectedView {
                projjson: crs.clone(),
                bbox: [4_100_000.0, 2_800_000.0, 4_800_000.0, 3_500_000.0],
                bearing: 17.0,
                width: 63,
                height: 63,
                pixel_ratio: 1.5,
                margin,
                tiled: false,
            })
            .unwrap();
            r.render().unwrap()
        };
        let zero = render(0);
        let padded = render(13);
        assert!(zero.iter().any(|&b| b != 0));
        assert!(zero == padded);
    }

    #[test]
    fn tile_view_line_center_labels_may_cross_the_border() {
        // An icon at the center of a line across the border of the z2 tiles 1/1 and 2/1 (0°).
        // Native keeps `line` labels inside the tile, not `line-center` ones: the icon is drawn,
        // cut at the border, in both tiles.
        let line = serde_json::json!({"type": "LineString", "coordinates": [[-6.0, 40.0], [6.0, 40.0]]});
        let style = serde_json::json!({"version": 8, "sprite": "/sprite", "sources": {"g": {"type": "geojson", "data": line}}, "layers": [
            {"id": "s", "type": "symbol", "source": "g", "layout": {"icon-image": "marker", "icon-size": 3, "symbol-placement": "line-center"}},
        ]})
        .to_string();
        let png = encode_png(&[0, 0, 0, 255].repeat(64), 8, 8).unwrap();
        for x in [1, 2] {
            let mut r = Renderer::new(&style, View::tile(2, x, 1, 512)).unwrap();
            for need in r.needs() {
                let json = r#"{"marker":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
                r.provide(&need.url, Some(if need.url.ends_with(".json") { json.as_bytes() } else { &png }));
            }
            let rgba = r.render().unwrap();
            let edge = if x == 1 { 511 } else { 0 };
            assert!((0..512).any(|y| rgba[(y * 512 + edge) * 4 + 3] > 0), "tile 2/{x}/1");
        }
    }

    #[test]
    fn reused_renderer_matches_fresh_renders_of_tiles_and_cameras() {
        // Overlapping icons over z1 vector tiles drawn at z3, as tiles and as the same cameras:
        // overzoom slices keep more points for tiles, and their symbol buckets keep the anchors
        // in the buffer.
        let style = r#"{"version":8,"sprite":"/sprite","sources":{"v":{"type":"vector","tiles":["/{z}/{x}/{y}"],"maxzoom":1}},"layers":[{"id":"s","type":"symbol","source":"v","source-layer":"pts","layout":{"icon-image":"marker","icon-size":8}}]}"#;
        let png = encode_png(&[0, 0, 0, 255].repeat(64), 8, 8).unwrap();
        let points: Vec<Vec<[i32; 2]>> = (0..160).map(|i| vec![[(i * 37) % 4096, (i * 53 * 7) % 4096]]).collect();
        let feature = |geometry| mvt::Feature {
            id: None,
            ty: mvt::GeomType::Point,
            properties: Default::default(),
            geometry: mvt::Geometry::from_paths(geometry),
        };
        let tile = mvt::encode(&[mvt::Layer {
            name: "pts".into(),
            extent: 4096,
            features: points.into_iter().map(|p| feature(vec![p])).collect(),
        }]);
        let render = |r: &mut Renderer| {
            for need in r.needs() {
                let json = r#"{"marker":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
                let data = match need.url.as_str() {
                    u if u.ends_with(".json") => json.as_bytes(),
                    u if u.ends_with(".png") => &png,
                    _ => &tile,
                };
                r.provide(&need.url, Some(data));
            }
            assert!(r.needs().is_empty());
            r.render().unwrap()
        };
        let fresh = |view: View| render(&mut Renderer::new(style, view).unwrap());
        let camera = |view: View| View { tiled: false, ..view };
        let (a, b) = (View::tile(3, 1, 1, 512), View::tile(3, 2, 1, 512));
        let mut shared = Renderer::new(style, camera(a)).unwrap();
        let camera_a = render(&mut shared);
        assert_eq!(camera_a, fresh(camera(a)));
        for view in [a, b] {
            shared.set_view(view);
            assert_eq!(render(&mut shared), fresh(view), "{view:?}");
        }
        shared.set_view(a);
        assert_ne!(render(&mut shared), camera_a, "tiles and cameras place the labels differently");
        shared.set_view(camera(a));
        assert_eq!(render(&mut shared), camera_a);
    }

    #[test]
    fn providing_a_complete_response_ends_the_previous_partial_transfer() {
        let style = r#"{"version":8,"sources":{"g":{"type":"geojson","data":"/points"}},"layers":[{"id":"p","source":"g","type":"circle"}]}"#;
        let bytes = br#"{"type":"Point","coordinates":[0,0]}"#;
        let view = View::tile(0, 0, 0, 128);
        let mut fresh = Renderer::new(style, view).unwrap();
        assert_eq!(fresh.needs()[0].url, "/points");
        fresh.provide("/points", Some(bytes));
        let expected = fresh.render().unwrap();
        assert!(expected.iter().any(|&b| b != 0));
        for replacement in [None, Some(bytes.as_slice())] {
            let mut r = Renderer::new(style, view).unwrap();
            assert_eq!(r.needs()[0].url, "/points");
            r.provide_part("/points", &bytes[..4], bytes.len());
            assert_eq!(r.needs()[0].url, "/points");
            r.provide("/points", replacement);
            assert!(r.needs().is_empty());
            assert!(!r.parts.contains_key("/points"));
            // A refreshed GeoJSON source requests the same URL again.
            r.set_style(style).unwrap();
            assert_eq!(r.needs()[0].url, "/points");
            for chunk in bytes.chunks(12) {
                r.provide_part("/points", chunk, bytes.len());
            }
            assert!(r.needs().is_empty());
            assert!(r.render().unwrap() == expected, "restart failed, replacement = {}", replacement.is_some());
        }
    }

    #[test]
    fn provide_accepts_tiles_requested_before_a_view_change() {
        let style = r#"{"version":8,"sources":{"v":{"type":"vector","tiles":["/{z}/{x}/{y}"],"maxzoom":2}},"layers":[{"id":"l","type":"line","source":"v","source-layer":"lines"}]}"#;
        let (a, b) = (View::tile(2, 0, 0, 512), View::tile(2, 3, 3, 512));
        let mut renderer = Renderer::new(style, a).unwrap();
        let requested = renderer.needs();
        assert!(!requested.is_empty());
        renderer.set_view(b);
        for r in &requested {
            renderer.provide(&r.url, None);
        }
        renderer.set_view(a);
        assert!(renderer.needs().is_empty());
    }

    #[test]
    fn tile_view_needs_only_its_own_tile() {
        // The edges of about two in five of these views round to just inside a neighboring row.
        let style = r#"{"version":8,"sources":{"v":{"type":"vector","tiles":["/{z}/{x}/{y}"],"maxzoom":14}},
            "layers":[{"id":"l","type":"line","source":"v","source-layer":"l"}]}"#;
        for z in [5u8, 14, 16, 18] {
            let n = 1u32 << z;
            for i in 0..40 {
                let (x, y) = (n / 3 + i % 4, n / 3 + i);
                if y >= n {
                    break;
                }
                for size in [256, 512] {
                    let r = Renderer::new(style, View::tile(z, x, y, size)).unwrap();
                    // A 256 px tile is a quarter of the 512 px tile one zoom level lower.
                    let d = z - (z - u8::from(size == 256)).min(14);
                    let own = format!("/{}/{}/{}", z - d, x >> d, y >> d);
                    let needs: Vec<_> = r.needs().into_iter().map(|n| n.url).collect();
                    assert_eq!(needs, [own], "{z}/{x}/{y} at {size}");
                }
            }
        }
    }

    #[test]
    fn margin_fetches_neighbor_tiles_without_moving_camera() {
        let style = r#"{"version":8,"sources":{"v":{"type":"vector","tiles":["/{z}/{x}/{y}"],"maxzoom":2}},"layers":[{"id":"s","type":"symbol","source":"v","source-layer":"points","layout":{"text-field":"label"}}]}"#;
        let view = View::tile(2, 1, 0, 512);
        let plain = Renderer::new(style, view).unwrap();
        let mut padded = Renderer::new(style, View { margin: 32, ..view }).unwrap();
        assert_eq!(plain.transform.center, padded.transform.center);
        assert!(!plain.needs().iter().any(|r| r.url == "/2/2/0"));
        assert!(padded.needs().iter().any(|r| r.url == "/2/2/0"));
        padded.set_max_zoom(20.0);
        assert_eq!(plain.transform.center, padded.transform.center);
    }

    #[test]
    fn opaque_depth_budget_preserves_painter_order() {
        use serde_json::json;
        // A clear at layer zero takes no depth. The hidden second layer can
        // disable the entire opaque pass for the reference renderer.
        for count in [1, 254, 255, 256, 300] {
            let mut layers = vec![
                json!({"id":"base","type":"background","paint":{"background-color":"white"}}),
                json!({"id":"stop","type":"fill","source":"g","layout":{"visibility":"none"}}),
            ];
            for i in 0..count {
                // Lower layers still show on the left when the depth budget runs out.
                let x = if i == 0 {
                    -14
                } else if i == 1 {
                    -7
                } else {
                    6
                };
                let color = if i == 0 {
                    "red"
                } else if i == 1 {
                    "blue"
                } else {
                    "green"
                };
                layers.push(json!({
                    "id":format!("solid{i}"),"type":"fill","source":"g",
                    "paint":{"fill-color":color,"fill-translate":[x,0]}
                }));
                if i % 3 == 0 {
                    layers.push(json!({
                        "id":format!("wash{i}"),"type":"fill","source":"g",
                        "paint":{"fill-color":"purple","fill-opacity":0.1}
                    }));
                }
            }
            let mut style = json!({
                "version":8, "layers":layers,
                "sources":{"g":{"type":"geojson","data":{"type":"Polygon",
                    "coordinates":[[[-60,-55],[65,-35],[60,55],[-60,55],[-60,-55]]]}}}
            });
            let mut render = |blend| {
                style["layers"][1]["paint"] = json!({"fill-layer-blend":blend});
                let mut renderer = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 64)).unwrap();
                assert_eq!(renderer.layer_blend(&renderer.style.layers[1]).in_shader(), blend == "multiply");
                renderer.render().unwrap()
            };
            let pixels = render("normal");
            assert!(pixels.as_chunks::<4>().0.contains(&[255, 0, 0, 255]));
            let reference = render("multiply");
            assert!(pixels == reference, "opaque layers: {count}");
        }
    }

    #[test]
    fn overlapping_fills_match_with_and_without_opaque_pass() {
        use serde_json::json;

        // A hidden shader-blended layer cuts off the opaque pass without
        // drawing any pixels. Compare every opacity combination in style order.
        for flags in 0..16 {
            let mut layers = vec![json!({
                "id": "cutoff", "type": "fill", "source": "g", "layout": {"visibility": "none"}
            })];
            for (i, c) in ["red", "green", "blue", "yellow"].iter().enumerate() {
                let opacity = if flags & (1 << i) == 0 { 1.0 } else { 0.5 };
                let mut paint = json!({
                    "fill-color": c, "fill-opacity": opacity, "fill-translate": [8 * i, 6 * i]
                });
                if i == 1 {
                    paint["fill-outline-color"] = json!("black");
                }
                layers.push(json!({"id":i.to_string(),"type":"fill","source":"g","paint":paint}));
            }
            let mut style = json!({
                "version": 8,
                "sources": {"g": {"type": "geojson", "data": {
                    "type": "Polygon",
                    "coordinates": [[[-85,-50],[70,-40],[65,65],[-85,50],[-85,-50]]]
                }}},
                "layers": layers
            });
            for bearing in [0., 17.] {
                let mut render = |blend| {
                    style["layers"][0]["paint"] = json!({"fill-layer-blend":blend});
                    let mut r =
                        Renderer::new(&style.to_string(), View { bearing, ..View::tile(0, 0, 0, 128) }).unwrap();
                    assert_eq!(r.layer_blend(&r.style.layers[0]).in_shader(), blend == "multiply");
                    r.render().unwrap()
                };
                let a = render("normal");
                let b = render("multiply");
                assert!(a.iter().any(|&v| v != 0));
                assert!(a == b, "flags {flags} bearing {bearing}");
            }
        }
    }

    #[test]
    fn margin_builds_no_fill_or_line_buckets_for_tiles_with_no_pixel_inside() {
        // A polygon over the whole world, drawn as fill and line (and circles, which are not clipped
        // to tiles): the tiles read only for the margin get no fill or line buckets, and the
        // image is the same as without a margin.
        let style = r##"{"version":8,"sources":{"g":{"type":"geojson","maxzoom":2,"data":{"type":"Feature","properties":{},"geometry":{"type":"Polygon","coordinates":[[[-179,-80],[179,-80],[179,80],[-179,80],[-179,-80]]]}}}},"layers":[{"id":"f","type":"fill","source":"g","paint":{"fill-color":"rgba(200,0,0,0.5)","fill-outline-color":"#000"}},{"id":"l","type":"line","source":"g","paint":{"line-width":4}},{"id":"c","type":"circle","source":"g"}]}"##;
        let view = View::tile(2, 1, 1, 512);
        let render = |margin| {
            let mut r = Renderer::new(style, View { margin, ..view }).unwrap();
            assert!(r.needs().is_empty());
            let rgba = r.render().unwrap();
            let draw_keys = [0, 1]
                .map(|i| render::BucketKey::Geometry { layout: r.style.layers[i].layout_group_index(), crs: None });
            let buckets: Vec<_> = r.sources["g"]
                .buckets
                .borrow()
                .iter()
                .map(|((_, canonical, _), b)| {
                    let cache = b.borrow();
                    (*canonical, draw_keys.map(|key| cache.contains_key(&key)))
                })
                .collect();
            (rgba, buckets)
        };
        let (plain, _) = render(0);
        let (padded, buckets) = render(32);
        assert_eq!(plain, padded);
        // The view's own tile; the others have pixels only in the margin.
        let inside = TileId { z: 2, x: 1, y: 1 };
        assert!(buckets.len() > 1, "the margin reads the neighboring tiles");
        for (tile, present) in buckets {
            assert_eq!(present, [tile == inside; 2], "{tile:?}");
        }
    }

    #[test]
    fn rounded_fills_share_layout_but_keep_distinct_geometry() {
        let style = r#"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Polygon",
            "coordinates":[[[-90,60],[90,60],[90,-60],[-90,-60],[-90,60]]]}}},
            "layers":[
                {"id":"base","source":"g","type":"fill","paint":{"fill-color":"red"}},
                {"id":"rounded","source":"g","type":"fill","paint":{"fill-color":"blue",
                    "fill-rounded-corner-distance":["step",["zoom"],5000000,0.5,0]}}
            ]}"#;
        let view = View { zoom: 0.75, tiled: false, ..View::tile(0, 0, 0, 512) };
        let mut r = Renderer::new(style, view).unwrap();
        assert_eq!(r.style.layers[0].layout_group_index(), r.style.layers[1].layout_group_index());
        let pixels = r.render().unwrap();
        let pixel = |x: usize, y: usize| &pixels[(512 * y + x) * 4..][..4];
        // The tile is still at z0. The blue layer cuts away its corner, revealing red.
        assert_eq!(pixel(48, 82), &[255, 0, 0, 255]);
        assert_eq!(pixel(256, 256), &[0, 0, 255, 255]);
        r.set_keep_buckets(false);
        assert!(r.render().unwrap() == pixels);
        assert!(r.sources["g"].buckets.borrow().values().all(|b| b.borrow().is_empty()));
    }

    #[test]
    fn projected_fill_rounds_outer_and_hole_before_subdivision() {
        let style = r#"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Polygon",
            "coordinates":[[[-90,60],[90,60],[90,-60],[-90,-60],[-90,60]],
                           [[-45,30],[-45,-30],[45,-30],[45,30],[-45,30]]]}}},
            "layers":[{"id":"a","type":"fill","source":"g","paint":{
                "fill-antialias":false,"fill-rounded-corner-distance":5000000}}]}"#;
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&reproject::ProjectedView {
            projjson: test_crs::geographic(),
            bbox: [-180., -90., 180., 90.],
            bearing: 0.,
            width: 720,
            height: 360,
            pixel_ratio: 1.,
            margin: 0,
            tiled: false,
        })
        .unwrap();
        let pixels = r.render().unwrap();
        let alpha = |x: usize, y: usize| pixels[(720 * y + x) * 4 + 3];
        assert_eq!(alpha(185, 65), 0); // Inside the original outer corner.
        assert_eq!(alpha(272, 122), 255); // Inside the original hole corner.
        assert_eq!(alpha(360, 180), 0);
    }

    #[test]
    fn projected_geometry_is_released_after_the_last_shared_layer() {
        let style = r#"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[-70,0],[60,15],[40,60],[-70,0]]]}}},"layers":[
            {"id":"a","type":"fill","source":"g"},
            {"id":"b","type":"fill","source":"g","paint":{"fill-opacity":0.5}},
            {"id":"c","type":"line","source":"g"}
        ]}"#;
        let view = reproject::ProjectedView {
            projjson: test_crs::geographic(),
            bbox: [-180., -90., 180., 90.],
            bearing: 0.,
            width: 512,
            height: 256,
            pixel_ratio: 1.,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        assert!(r.needs().is_empty());
        let count = |r: &Renderer| r.sources["g"].buckets.borrow().values().map(|b| b.borrow().len()).sum::<usize>();
        let expected = r.render().unwrap();
        assert!(count(&r) >= 2);
        r.set_keep_buckets(false);
        assert!(r.render().unwrap() == expected);
        assert_eq!(count(&r), 0);
    }

    fn point_symbol_renderer(layout: serde_json::Value, paint: serde_json::Value) -> Renderer {
        let style = serde_json::json!({"version":8,"sprite":"/sheet","glyphs":"/glyphs/{fontstack}/{range}",
            "sources":{"s":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
            "layers":[{"id":"i","type":"symbol","source":"s","layout":layout,"paint":paint}]});
        let view = View { zoom: 0.75, bearing: 90., width: 128, height: 128, tiled: false, ..View::tile(0, 0, 0, 512) };
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        r.provide("/sheet.json", Some(br#"{"bar":{"x":0,"y":0,"width":16,"height":8,"pixelRatio":1}}"#));
        r.provide("/sheet.png", Some(&encode_png(&[255; 512], 16, 8).unwrap()));
        // A blank 4x4 glyph with a 24-unit advance. Only the fitted icon contributes pixels.
        if r.needs().iter().any(|n| n.url == "/glyphs/Test/0-255") {
            let mut glyph = vec![10, 116, 26, 114, 8, 65, 18, 100];
            glyph.extend([0; 100]);
            glyph.extend([24, 4, 32, 4, 40, 0, 48, 8, 56, 24]);
            r.provide("/glyphs/Test/0-255", Some(&glyph));
        }
        r
    }

    fn point_symbol_pixels(layout: serde_json::Value, paint: serde_json::Value) -> Vec<u8> {
        let mut r = point_symbol_renderer(layout, paint);
        let pixels = r.render().unwrap();
        assert!(pixels.iter().any(|&v| v != 0));
        pixels
    }

    #[test]
    fn collision_grid_follows_bucket_retention() {
        let mut r = point_symbol_renderer(serde_json::json!({"icon-image":"bar"}), serde_json::json!({}));
        let reference = r.render().unwrap();
        assert!(reference.as_chunks::<4>().0.iter().any(|px| px[3] != 0));
        assert!(r.collision.borrow().is_some());

        r.set_keep_buckets(false);
        for _ in 0..3 {
            assert!(r.render().unwrap() == reference);
            assert!(r.collision.borrow().is_none());
            r.trim_tiles(false);
        }
        r.set_keep_buckets(true);
        assert!(r.render().unwrap() == reference);
        assert!(r.collision.borrow().is_some());
    }

    #[test]
    fn fitted_icon_follows_variable_text_anchor() {
        use serde_json::json;
        let render = |rotation, translation, icon_translation| {
            point_symbol_pixels(
                json!({"icon-image":"bar","icon-text-fit":"both","icon-rotation-alignment":"viewport",
                "text-field":"A","text-font":["Test"],"text-variable-anchor":["left"],"text-rotation-alignment":rotation}),
                json!({"text-translate":[translation,0],"text-translate-anchor":"viewport","icon-translate":[icon_translation,0]}),
            )
        };
        let reference = render("map", 12, 0);
        assert!(reference != render("viewport", 12, 0));
        let untranslated = render("map", 0, 0);
        for (before, after) in untranslated.as_chunks::<512>().0.iter().zip(reference.as_chunks::<512>().0) {
            assert_eq!(&before[..116 * 4], &after[12 * 4..]);
        }
        assert!(reference == render("map", 12, 24));
    }

    #[test]
    fn shared_icons_follow_sprite_updates_and_preserve_feature_templates() {
        use serde_json::json;
        let style = |icon: J| {
            json!({
                "version": 8,
                "sources": {"s": {"type":"geojson", "data":{"type":"FeatureCollection", "features":[
                    {"type":"Feature","properties":{"kind":"a"},"geometry":{"type":"Point","coordinates":[-45,0]}},
                    {"type":"Feature","properties":{"kind":"b"},"geometry":{"type":"Point","coordinates":[45,0]}}
                ]}}},
                "layers":[{"id":"pins","source":"s","type":"symbol","layout":{"icon-image":icon}}]
            })
            .to_string()
        };
        let render = |icon| {
            let mut r = Renderer::new(&style(icon), View::tile(0, 0, 0, 512)).unwrap();
            let png = |color: [u8; 4]| encode_png(&color.repeat(64), 8, 8).unwrap();
            r.add_image("pin-a", &png([255, 0, 0, 255]), 1., false).unwrap();
            r.add_image("pin-b", &png([0, 0, 255, 255]), 1., false).unwrap();
            r
        };
        let mut mixed = render(json!("pin-{kind}"));
        let pixels = mixed.render().unwrap();
        for (x, color) in [(192, [255, 0, 0, 255]), (320, [0, 0, 255, 255])] {
            let offset = (256 * 512 + x) * 4;
            assert_eq!(&pixels[offset..offset + 4], &color);
        }
        assert!(pixels == render(json!(["image", ["concat", "pin-", ["get", "kind"]]])).render().unwrap());
        let mut fallback = render(json!(["coalesce", ["image", "pin-b"], ["image", "pin-a"]]));
        let blue = fallback.render().unwrap();
        assert!(blue == render(json!("pin-b")).render().unwrap());
        fallback.remove_image("pin-b").unwrap();
        let red = fallback.render().unwrap();
        assert!(red != blue);
        assert!(red == render(json!("pin-a")).render().unwrap());
    }

    #[test]
    fn shared_symbol_paint_tracks_sdf_size_changes() {
        use serde_json::json;
        let render = |opacity: J| {
            let style = json!({
                "version": 8,
                "sources": {"s": {"type":"geojson", "data":{"type":"FeatureCollection", "features":[
                    {"type":"Feature","properties":{"size":1},"geometry":{"type":"Point","coordinates":[-45,0]}},
                    {"type":"Feature","properties":{"size":2},"geometry":{"type":"Point","coordinates":[45,0]}}
                ]}}},
                "layers":[{"id":"pins","source":"s","type":"symbol",
                    "layout":{"icon-image":"pin","icon-size":["get","size"]},
                    "paint":{"icon-opacity":opacity,"icon-color":"red"}}]
            });
            let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
            // A distance close to the SDF edge gives different coverage at each size.
            let png = encode_png(&[180; 8 * 8 * 4], 8, 8).unwrap();
            r.add_image("pin", &png, 1., true).unwrap();
            r.render().unwrap()
        };
        let pixels = render(json!(0.75));
        let alpha = |x: usize| pixels[(256 * 512 + x) * 4 + 3];
        assert_ne!(alpha(192), alpha(320));
        assert!(pixels == render(json!(["case", ["has", "size"], 0.75, 0.5])));
    }

    #[test]
    fn icon_rotation_uses_fractional_display_zoom() {
        use serde_json::json;
        let render =
            |alignment| point_symbol_pixels(json!({"icon-image":"bar","icon-rotation-alignment":alignment}), json!({}));
        let expected = render(json!("map"));
        assert!(expected != render(json!("viewport")));
        // Only a fractional camera zoom can select the map-aligned interval.
        assert!(expected == render(json!(["step", ["zoom"], "viewport", 0.5, "map", 1, "viewport"])));
    }

    #[test]
    fn stationary_fades_track_state_changes() {
        for projection in ["mercator", "globe"] {
            check_fade_state_changes(projection);
        }
    }

    fn check_fade_state_changes(projection: &str) {
        let style = serde_json::json!({
            "version":8,"state":{"bg":{"default":"red"}},"sprite":"/sheet",
            "projection":{"type":projection},
            "sources":{"s":{"type":"geojson","data":{"type":"Feature","id":1,"properties":{},"geometry":{"type":"Point","coordinates":[0,0]}}}},
            "layers":[
                {"id":"bg","type":"background","paint":{"background-color":["global-state","bg"]}},
                {"id":"dot","type":"circle","source":"s","paint":{"circle-radius":24,"circle-color":["coalesce",["feature-state","color"],"red"]}},
                {"id":"i","type":"symbol","source":"s","minzoom":4,"layout":{"icon-image":"dot"}},
                {"id":"overlay","type":"circle","source":"s","paint":{"circle-color":"green","circle-opacity":0.3}}
            ]
        }).to_string();
        let view = View { width: 128, height: 128, tiled: false, ..View::tile(0, 0, 0, 512) };
        let make = || {
            let mut r = Renderer::new(&style, view).unwrap();
            r.provide("/sheet.json", Some(br#"{"dot":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
            r.provide("/sheet.png", Some(&encode_png(&[255; 256], 8, 8).unwrap()));
            r
        };
        let prime_fade = |r: &mut Renderer| {
            for (step, zoom) in [3., 4., 4.].into_iter().enumerate() {
                r.set_view(View { zoom, ..view });
                r.render_frame(0, Some(step as f64 / 5.)).unwrap();
            }
            assert!(r.fades.as_ref().unwrap().background.is_some());
            assert!(r.fades.as_ref().unwrap().placed.is_some());
        };
        // Updating global-state or feature-state during a stationary fade redraws immediately while
        // preserving fade animation history.
        for global in [false, true] {
            let mut r = make();
            prime_fade(&mut r);
            // Repeating empty state setters (as JS/WASM/Node/Python wrappers do on every draw)
            // must not drop the cached background or placements.
            r.set_global_state_json(None).unwrap();
            r.set_feature_states_json(None).unwrap();
            r.remove_feature_state("s", None, Some("1"), Some("color"));
            assert!(r.fades.as_ref().unwrap().background.is_some());
            assert!(r.fades.as_ref().unwrap().placed.is_some());

            let x = if global {
                r.set_global_state_json(Some(r#"{"bg":"blue"}"#)).unwrap();
                10
            } else {
                r.set_feature_states_json(Some(r#"[{"source":"s","id":"1","state":{"color":"blue"}}]"#)).unwrap();
                80
            };
            let (pixels, pending) = r.render_frame(0, Some(0.6)).unwrap();
            assert!(pending);
            let offset = (64 * 128 + x) * 4;
            assert_eq!(&pixels[offset..offset + 4], &[0, 0, 255, 255], "global={global}");

            // A subsequent stationary frame repopulates the snapshot, and repeating the same
            // non-empty state keeps the refreshed stationary fade cache intact.
            let (pixels, pending) = r.render_frame(0, Some(0.65)).unwrap();
            assert!(pending);
            assert_eq!(&pixels[offset..offset + 4], &[0, 0, 255, 255], "global={global}");
            assert!(r.fades.as_ref().unwrap().background.is_some(), "global={global}");
            assert!(r.fades.as_ref().unwrap().placed.is_some(), "global={global}");
            if global {
                r.set_global_state_json(Some(r#"{"bg":"blue"}"#)).unwrap();
            } else {
                r.set_feature_states_json(Some(r#"[{"source":"s","id":"1","state":{"color":"blue"}}]"#)).unwrap();
            }
            assert!(r.fades.as_ref().unwrap().background.is_some(), "global={global}");
            assert!(r.fades.as_ref().unwrap().placed.is_some(), "global={global}");
        }

        // A JSON object and the typed color it serializes from have different paint semantics.
        {
            let mut r = make();
            let mut state = expression::Object::new();
            let blue = expression::Value::from(expression::color::Color::new(0., 0., 1., 1.));
            state.insert("color".into(), expression::Value::from_json(&blue.to_json()));
            r.set_feature_state("s", None, "1", &state);
            prime_fade(&mut r);
            state.insert("color".into(), blue);
            r.set_feature_state("s", None, "1", &state);
            let (pixels, _) = r.render_frame(0, Some(0.6)).unwrap();
            let offset = (64 * 128 + 80) * 4;
            assert_eq!(&pixels[offset..offset + 4], &[0, 0, 255, 255]);
            r.render_frame(0, Some(0.65)).unwrap();
            r.set_feature_state("s", None, "1", &state);
            assert!(r.fades.as_ref().unwrap().background.is_some());
        }

        // Direct set/remove/clear feature-state APIs also invalidate on real changes and stay warm on no-ops.
        let mut r = make();
        prime_fade(&mut r);
        let mut obj = expression::Object::new();
        obj.insert("color".into(), expression::Value::String("blue".into()));
        r.set_feature_state("s", None, "1", &obj);
        let (pixels, pending) = r.render_frame(0, Some(0.6)).unwrap();
        assert!(pending);
        let offset = (64 * 128 + 80) * 4;
        assert_eq!(&pixels[offset..offset + 4], &[0, 0, 255, 255]);
        let (_, pending) = r.render_frame(0, Some(0.65)).unwrap();
        assert!(pending);
        assert!(r.fades.as_ref().unwrap().background.is_some());
        r.set_feature_state("s", None, "1", &obj);
        assert!(r.fades.as_ref().unwrap().background.is_some());

        r.remove_feature_state("s", None, Some("1"), Some("color"));
        let (pixels, pending) = r.render_frame(0, Some(0.8)).unwrap();
        assert!(pending);
        assert_eq!(&pixels[offset..offset + 4], &[255, 0, 0, 255]);

        r.set_feature_state("s", None, "1", &obj);
        r.render_frame(0, Some(0.9)).unwrap();
        r.clear_feature_states();
        let (pixels, _) = r.render_frame(0, Some(1.0)).unwrap();
        assert_eq!(&pixels[offset..offset + 4], &[255, 0, 0, 255]);
    }

    #[test]
    fn changing_icons_interpolate_over_the_current_background() {
        let style = r#"{"version":8,"sprite":"/sheet",
            "sources":{"s":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
            "layers":[{"id":"i","type":"symbol","source":"s","layout":{
                "icon-image":["step",["zoom"],"red",4,"blue"]}}]}"#;
        let view = View { width: 128, height: 128, tiled: false, zoom: 3., ..View::tile(0, 0, 0, 512) };
        let mut r = Renderer::new(style, view).unwrap();
        r.provide("/sheet.json", Some(br#"{"red":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1},"blue":{"x":0,"y":8,"width":8,"height":8,"pixelRatio":1}}"#));
        let mut rgba = [255, 0, 0, 255].repeat(64);
        rgba.extend([0, 0, 255, 255].repeat(64));
        r.provide("/sheet.png", Some(&encode_png(&rgba, 8, 16).unwrap()));
        let mut draw = |zoom, time| {
            r.set_view(View { zoom, ..view });
            let (frame, _) = r.render_frame(0, Some(time)).unwrap();
            frame.as_chunks::<4>().0[64 * 128 + 64]
        };
        assert_eq!(draw(3., 0.), [255, 0, 0, 255]);
        assert_eq!(draw(4., 1.), [255, 0, 0, 255]);
        let mid = draw(4., 1.5);
        assert_eq!(mid[3], 255);
        assert!(mid[0].abs_diff(128) <= 1 && mid[2].abs_diff(128) <= 1, "{mid:?}");
        assert_eq!(draw(3., 1.5), mid);
        assert_eq!(draw(3., 2.), [255, 0, 0, 255]);
        draw(4., 3.);
        assert_eq!(draw(4., 4.), [0, 0, 255, 255]);
    }

    #[test]
    fn stationary_fades_match_full_redraw_with_overlays_and_reversal() {
        check_stationary_fades(false);
    }

    #[test]
    fn globe_stationary_fades_match_full_redraw_with_overlays_and_reversal() {
        check_stationary_fades(true);
    }

    fn check_stationary_fades(globe: bool) {
        let mut style = serde_json::json!({
            "version":8,"sprite":"/sheet",
            "sources":{"s":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
            "layers":[
                {"id":"bg","type":"background","paint":{"background-color":["step",["zoom"],"blue",4,"red"]}},
                {"id":"i","type":"symbol","source":"s","minzoom":4,"layout":{"icon-image":"dot"}},
                {"id":"overlay","type":"circle","source":"s","paint":{"circle-color":"green","circle-opacity":0.3}}
            ]
        });
        let mut view = View { width: 128, height: 128, tiled: false, ..View::tile(0, 0, 0, 512) };
        if globe {
            style["projection"] = serde_json::json!({"type":"globe"});
            view = View { bearing: 37., pixel_ratio: 2., margin: 9, ..view };
        }
        let style = style.to_string();
        let make = || {
            let mut r = Renderer::new(&style, view).unwrap();
            let sheet = if globe { "/sheet@2x" } else { "/sheet" };
            r.provide(&format!("{sheet}.json"), Some(br#"{"dot":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
            r.provide(&format!("{sheet}.png"), Some(&encode_png(&[255; 256], 8, 8).unwrap()));
            r
        };
        let (mut cached, mut reference) = (make(), make());
        for (step, zoom) in [3., 4., 4., 4., 3., 3., 3., 4., 4., 4., 4., 4., 4., 4.].into_iter().enumerate() {
            let camera = View { zoom, ..view };
            cached.set_view(camera);
            reference.set_view(camera);
            assert_eq!(cached.active_warp().is_some_and(|w| w.is_globe()), globe);
            reference.invalidate_frame();
            let time = Some(step as f64 / 5.);
            let (pixels, pending) = cached.render_frame(0, time).unwrap();
            let (expected, more) = reference.render_frame(0, time).unwrap();
            assert_eq!(pending, more);
            assert!(pixels == expected, "frame {step}");
            let fades = cached.fades.as_ref().unwrap();
            if step == 2 || step == 5 {
                let (_, background) = fades.background.as_ref().unwrap();
                assert_eq!(background.len() * 4, pixels.len());
                assert!(fades.placed.is_some());
            }
            if step == 5 {
                // A late resource delivery invalidates both caches, even at
                // the same camera, without resetting the current animation.
                cached.provide("/late", None);
                let fades = cached.fades.as_ref().unwrap();
                assert!(fades.placed.is_none() && fades.background.is_none());
            }
            let fades = cached.fades.as_ref().unwrap();
            if step == 4 || !pending {
                assert!(fades.background.is_none());
                assert!(fades.placed.is_none());
            }
        }

        // At the physical pixel limit and one CSS column beyond it, only
        // the background copy is conditional on the memory budget.
        let limit = if globe { 1024 } else { 2048 };
        for width in [limit, limit + 1] {
            let mut r = make();
            for (step, zoom) in [3., 4., 4.].into_iter().enumerate() {
                r.set_view(View { width, height: limit, zoom, ..view });
                r.render_frame(0, Some(step as f64 / 5.)).unwrap();
            }
            let fades = r.fades.as_ref().unwrap();
            assert!(fades.pending && fades.placed.is_some());
            assert_eq!(fades.background.is_some(), width == limit);
        }
    }

    #[test]
    fn bearing_filter_tracks_rotation_on_reused_tiles() {
        let style = r#"{"version":8,"sprite":"/sheet","sources":{"s":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
            "layers":[{"id":"i","type":"symbol","source":"s","filter":[">",["bearing"],45],"layout":{"icon-image":"dot"}}]}"#;
        let view = View { width: 128, height: 128, tiled: false, ..View::tile(0, 0, 0, 512) };
        let mut r = Renderer::new(style, view).unwrap();
        r.provide("/sheet.json", Some(br#"{"dot":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
        r.provide("/sheet.png", Some(&encode_png(&[255; 256], 8, 8).unwrap()));
        for (bearing, visible) in [(0., false), (90., true), (-90., false)] {
            r.set_view(View { bearing, ..view });
            assert_eq!(r.render().unwrap().iter().any(|&b| b != 0), visible);
        }
    }

    #[test]
    fn upright_line_icons_remain_visible_on_steep_lines() {
        for coords in [[[0, -60], [1, 60]], [[1, 60], [0, -60]]] {
            let style = serde_json::json!({"version":8,"sprite":"/sheet","sources":{"s":{"type":"geojson","data":{"type":"LineString","coordinates":coords}}},
                "layers":[{"id":"i","type":"symbol","source":"s","layout":{"symbol-placement":"line-center","icon-image":"dot","icon-rotation-alignment":"map","icon-keep-upright":true,"icon-allow-overlap":true}}]});
            let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
            r.provide("/sheet.json", Some(br#"{"dot":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#));
            r.provide("/sheet.png", Some(&encode_png(&[255; 256], 8, 8).unwrap()));
            assert!(r.render().unwrap().iter().any(|&b| b != 0), "{coords:?}");
        }
    }

    #[test]
    fn margin_renders_icon_anchored_in_neighbor_tile_and_crops_output() {
        // The anchor is just east of this view's right edge (longitude 0). With no
        // GeoJSON tile buffer, only loading the neighboring tile can recover the icon.
        let style = r#"{"version":8,"sprite":"/sprite","sources":{"p":{"type":"geojson","buffer":0,"maxzoom":2,"data":{"type":"Point","coordinates":[1,40]}}},"layers":[{"id":"s","type":"symbol","source":"p","layout":{"icon-image":"marker","icon-allow-overlap":true}}]}"#;
        let png = encode_png(&[255, 0, 0, 255].repeat(32 * 32), 32, 32).unwrap();
        for ratio in [1.0, 1.25, 1.5, 2.0] {
            for margin in [0, 31] {
                let view = View { margin, pixel_ratio: ratio, ..View::tile(2, 1, 1, 512) };
                let mut renderer = Renderer::new(style, view).unwrap();
                let suffix = if ratio > 1.0 { "@2x" } else { "" };
                renderer.provide(
                    &format!("/sprite{suffix}.json"),
                    Some(br#"{"marker":{"x":0,"y":0,"width":32,"height":32,"pixelRatio":1}}"#),
                );
                renderer.provide(&format!("/sprite{suffix}.png"), Some(&png));
                assert!(renderer.needs().is_empty());
                let rgba = renderer.render().unwrap();
                let size = (512.0 * ratio).round() as usize;
                assert_eq!(rgba.len(), size * size * 4);
                // Cropping a padded Vec would leave the larger allocation attached.
                assert_eq!(rgba.capacity(), rgba.len());
                let visible = rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0);
                assert_eq!(visible, margin > 0, "ratio={ratio}, margin={margin}");
                if margin > 0 {
                    assert!(rgba.chunks_exact(size * 4).any(|row| row[(size - 1) * 4 + 3] > 0));
                }
            }
        }
    }

    #[test]
    fn vector_selection_spans_zooms_and_export_reloads_omitted_attributes() {
        use expression::{Properties, Value};
        let style = r#"{"version":8,"sources":{"s":{"type":"vector","tiles":["/s/{z}/{x}/{y}"],
            "promoteId":{"p":"fid"}}},"layers":[
            {"id":"low","source":"s","source-layer":"p","type":"circle","filter":["has","low"]},
            {"id":"high","source":"s","source-layer":"p","type":"symbol","minzoom":12,"layout":{"icon-image":"{high}"}},
            {"id":"dynamic","source":"s","source-layer":"d","type":"circle","filter":["has",["to-string",["get","low"]]]}
        ]}"#;
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        let layer = |name: &str| mvt::Layer {
            name: name.into(),
            extent: 4096,
            features: vec![mvt::Feature {
                ty: mvt::GeomType::Point,
                id: None,
                geometry: mvt::Geometry::Point([100, 200]),
                properties: Properties::Object(std::sync::Arc::new(
                    ["unused", "low", "high", "fid", geojson::CLIP_START, geojson::CLIP_END]
                        .into_iter()
                        .map(|k| (k.into(), Value::from(k)))
                        .collect(),
                )),
            }],
        };
        let bytes = mvt::encode(&[layer("p"), layer("d"), layer("other")]);
        for export in [false, true] {
            if export {
                r.set_export_source(Some("s")).unwrap();
            }
            let needs = r.needs();
            assert!(!needs.is_empty());
            for need in needs {
                r.provide(&need.url, Some(&bytes));
            }
            let tiles = r.tile_layers(&r.sources["s"]);
            let (_, Some(layers), _) = &tiles[0] else { panic!() };
            assert_eq!(layers.iter().count(), if export { 3 } else { 2 });
            for layer in layers.iter() {
                let props = &layer.features[0].properties;
                assert_eq!(props.get("unused").is_some(), export || layer.name != "p");
                for k in ["low", "high", "fid", geojson::CLIP_START, geojson::CLIP_END] {
                    assert!(matches!(props.get(k), Some(expression::PropertyRef::String(s)) if s.as_str() == k));
                }
            }
        }
    }

    #[test]
    fn exports_sources_as_projected_vector_tiles() {
        // Longlat 0°–10° on 4096 units: (x°, y°) is at (409.6 x, 409.6 (10 - y)).
        let view = reproject::ProjectedView {
            projjson: test_crs::geographic(),
            bbox: [0.0, 0.0, 10.0, 10.0],
            bearing: 0.0,
            width: 512,
            height: 512,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let near = |p: [i32; 2], lng: f64, lat: f64| {
            (p[0] as f64 - 409.6 * lng).abs() < 2.0 && (p[1] as f64 - 409.6 * (10.0 - lat)).abs() < 2.0
        };
        let style = r#"{"version":8,"sources":{
            "g":{"type":"geojson","data":{"type":"FeatureCollection","features":[
                {"type":"Feature","properties":{"k":"square"},"geometry":{"type":"Polygon","coordinates":[[[2,2],[8,2],[8,8],[2,8],[2,2]]]}}]}},
            "v":{"type":"vector","tiles":["t/{z}/{x}/{y}"]}},
            "layers":[{"id":"l","type":"line","source":"v","source-layer":"used"}]}"#;
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        assert!(r.set_export_source(Some("nope")).is_err());

        r.set_export_source(Some("g")).unwrap();
        assert!(r.needs().is_empty());
        let layers = mvt::decode(&r.export_tile(0).unwrap(), |_| true).unwrap();
        assert_eq!(layers.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["g"]);
        let f = &layers[0].features[0];
        assert!(matches!(f.properties.get("k").and_then(|v| v.as_str()), Some("square")));
        let ring = f.geometry.iter().next().unwrap();
        for (lng, lat) in [(2.0, 2.0), (8.0, 2.0), (8.0, 8.0), (2.0, 8.0)] {
            assert!(ring.iter().any(|&p| near(p, lng, lat)), "corner ({lng}, {lat}) in {ring:?}");
        }
        assert!(ring.iter().all(|&p| (800..=3280).contains(&p[0]) && (800..=3280).contains(&p[1])));

        // A vector source keeps the layers no style layer uses, and only its own tiles are needed.
        r.set_export_source(Some("v")).unwrap();
        let needs = r.needs();
        assert!(!needs.is_empty() && needs.iter().all(|n| n.url.starts_with("t/")));
        for n in needs {
            let zxy: Vec<u32> = n.url[2..].split('/').map(|v| v.parse().unwrap()).collect();
            let (z, x, y) = (2f64.powi(zxy[0] as i32), zxy[1] as f64, zxy[2] as f64);
            let at = |lng: f64, lat: f64| {
                [
                    ((tile::mercator_x(lng) * z - x) * 4096.0).round() as i32,
                    ((tile::mercator_y(lat) * z - y) * 4096.0).round() as i32,
                ]
            };
            let feature = |ty, geometry| mvt::Feature {
                id: None,
                ty,
                properties: Default::default(),
                geometry: mvt::Geometry::from_paths(geometry),
            };
            let layer = |name: &str, f| mvt::Layer { name: name.into(), extent: 4096, features: vec![f] };
            // A square across 0°, a tile boundary at every zoom: each tile has its part, with a buffer,
            // and an id of its own (like OpenMapTiles' oceans).
            let square = [vec![at(-3.0, 2.0), at(-3.0, 8.0), at(3.0, 8.0), at(3.0, 2.0), at(-3.0, 2.0)]];
            let square: Vec<Vec<[f64; 2]>> =
                square.iter().map(|r| r.iter().map(|p| [p[0] as f64, p[1] as f64]).collect()).collect();
            let clip = |axis| mvt::clip_axis(&square, mvt::GeomType::Polygon, -128.0, 4224.0, axis);
            let square: Vec<Vec<[i32; 2]>> = mvt::clip_axis(&clip(0), mvt::GeomType::Polygon, -128.0, 4224.0, 1)
                .iter()
                .map(|r| r.iter().map(|p| [p[0].round() as i32, p[1].round() as i32]).collect())
                .collect();
            let tile = mvt::encode(&[
                layer("used", feature(mvt::GeomType::LineString, vec![vec![at(1.0, 5.0), at(9.0, 5.0)]])),
                layer("other", feature(mvt::GeomType::Point, vec![vec![at(5.0, 5.0)]])),
                layer(
                    "polygon",
                    mvt::Feature {
                        id: Some(mvt::FeatureId::Number(zxy[1] as f64)),
                        ..feature(mvt::GeomType::Polygon, square)
                    },
                ),
            ]);
            r.provide(&n.url, Some(&tile));
        }
        assert!(r.needs().is_empty());
        let layers = mvt::decode(&r.export_tile(0).unwrap(), |_| true).unwrap();
        let get = |name: &str| layers.iter().find(|l| l.name == name).unwrap();
        assert!(get("other").features.iter().flat_map(|f| f.geometry.iter().flatten()).all(|&p| near(p, 5.0, 5.0)));
        // Cut at the source's tile seams; together the line still runs from 1° to 9°.
        let line: Vec<[i32; 2]> =
            get("used").features.iter().flat_map(|f| f.geometry.iter().flatten().copied()).collect();
        assert!(line.iter().all(|&p| (p[1] as f64 - 409.6 * 5.0).abs() < 3.0));
        let xs = line.iter().map(|p| p[0]);
        assert!(near([xs.clone().min().unwrap(), 2048], 1.0, 5.0) && near([xs.max().unwrap(), 2048], 9.0, 5.0));
        // The square's parts are merged back: one ring, no edge along the tile boundary, and the
        // orientation of an MVT outer ring (positive area in y-down coordinates).
        let polygon = &get("polygon").features;
        assert_eq!((polygon.len(), polygon[0].geometry.iter().len()), (1, 1), "{polygon:?}");
        assert!(polygon[0].id.is_none(), "the pieces' ids differ");
        let ring = polygon[0].geometry.iter().next().unwrap();
        assert!(!ring.windows(2).any(|w| w[0][0] == 0 && w[1][0] == 0), "{ring:?}");
        assert!(ring.iter().any(|&p| near(p, 3.0, 8.0)) && ring.iter().any(|&p| near(p, 3.0, 2.0)));
        let area: i64 =
            ring.windows(2).map(|w| w[0][0] as i64 * w[1][1] as i64 - w[1][0] as i64 * w[0][1] as i64).sum();
        assert!(area > 0, "{ring:?}");

        // Rendering again needs the style's resources, not the export's.
        r.set_export_source(None).unwrap();
        r.render().unwrap();
    }

    #[test]
    fn dem_export_writes_nan_elevations_as_zero() {
        let view = reproject::ProjectedView {
            projjson: test_crs::geographic(),
            bbox: [0.0, 0.0, 10.0, 10.0],
            bearing: 0.0,
            width: 16,
            height: 16,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        // The red factor overflows f32, and infinity times a zero channel is NaN.
        let style = r#"{"version":8,"sources":{"d":{"type":"raster-dem","tiles":["d/{z}/{x}/{y}"],
            "tileSize":256,"encoding":"custom","redFactor":1e39}},"layers":[]}"#;
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        r.set_export_source(Some("d")).unwrap();
        let tile = encode_png(&[0, 0, 0, 255].repeat(256 * 256), 256, 256).unwrap();
        for n in r.needs() {
            r.provide(&n.url, Some(&tile));
        }
        let img = image::Image::decode(&r.export_tile(0).unwrap()).unwrap();
        assert!(img.data.chunks(4).all(|p| p == [128, 0, 0, 255]));
    }

    #[test]
    fn exports_rasters_images_and_dems_on_the_output_grid() {
        // Longlat 0°–10° on 100 px: pixel x is at longitude (x + 0.5) / 10.
        let view = reproject::ProjectedView {
            projjson: test_crs::geographic(),
            bbox: [0.0, 0.0, 10.0, 10.0],
            bearing: 0.0,
            width: 100,
            height: 100,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let style = r#"{"version":8,"sources":{
            "r":{"type":"raster","tiles":["r/{z}/{x}/{y}"],"tileSize":256},
            "i":{"type":"image","url":"image.png","coordinates":[[2,8],[8,8],[8,2],[2,2]]},
            "d":{"type":"raster-dem","tiles":["d/{z}/{x}/{y}"],"tileSize":256}},"layers":[]}"#;
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        let red = encode_png(&[255, 0, 0, 255].repeat(256 * 256), 256, 256).unwrap();
        let mut export = |source: &str| {
            r.set_export_source(Some(source)).unwrap();
            for n in r.needs() {
                let tile = if n.url.starts_with("d/") {
                    // Mapbox-encoded DEM, 100 m per degree of longitude (≥ 0 here).
                    let zxy: Vec<f64> = n.url[2..].split('/').map(|v| v.parse().unwrap()).collect();
                    let mut px = Vec::with_capacity(256 * 256 * 4);
                    for _ in 0..256 {
                        for x in 0..256 {
                            let lng = (zxy[1] + (x as f64 + 0.5) / 256.0) / 2f64.powf(zxy[0]) * 360.0 - 180.0;
                            let v = ((lng * 100.0 + 10000.0) * 10.0).round() as u32;
                            px.extend_from_slice(&[(v >> 16) as u8, (v >> 8) as u8, v as u8, 255]);
                        }
                    }
                    encode_png(&px, 256, 256).unwrap()
                } else {
                    red.clone()
                };
                r.provide(&n.url, Some(&tile));
            }
            assert!(r.needs().is_empty());
            let img = image::Image::decode(&r.export_tile(0).unwrap()).unwrap();
            assert_eq!((img.w, img.h), (100, 100));
            img.data
        };
        let at = |data: &[u8], x: usize, y: usize| -> [u8; 4] { data[(y * 100 + x) * 4..][..4].try_into().unwrap() };
        let raster = export("r");
        assert!(raster.chunks(4).all(|p| p == [255, 0, 0, 255]));
        // The image covers 2°–8°.
        let image = export("i");
        assert_eq!(at(&image, 50, 50), [255, 0, 0, 255]);
        assert_eq!(at(&image, 15, 50)[3], 0);
        assert_eq!(at(&image, 25, 50), [255, 0, 0, 255]);
        assert_eq!(at(&image, 50, 90)[3], 0);
        // Terrarium elevations of each pixel's longitude.
        let dem = export("d");
        for (x, y) in [(5, 5), (37, 60), (94, 98)] {
            let p = at(&dem, x, y);
            let elevation = p[0] as f64 * 256.0 + p[1] as f64 + p[2] as f64 / 256.0 - 32768.0;
            let lng = (x as f64 + 0.5) / 10.0;
            assert!((elevation - lng * 100.0).abs() < 1.0, "({x}, {y}): {elevation} vs {}", lng * 100.0);
        }
    }

    #[test]
    fn exports_follow_the_edge_of_a_geostationary_view() {
        let polygon = |w: f64, s: f64, e: f64, n: f64| {
            format!(
                r#"{{"type":"geojson","data":{{"type":"Polygon","coordinates":[[[{w},{s}],[{e},{s}],[{e},{n}],[{w},{n}],[{w},{s}]]]}}}}"#
            )
        };
        let style = format!(
            r#"{{"version":8,"sources":{{"band":{},"world":{},"line":{{"type":"geojson","data":{{"type":"LineString","coordinates":[[30,0],[100,0]]}}}}}},"layers":[]}}"#,
            polygon(30.0, -10.0, 100.0, 10.0),
            r#"{"type":"geojson","data":{"type":"Polygon","coordinates":[[[-180,-85],[180,-85],[180,85],[-180,85],[-180,-85]],[[130,-10],[130,10],[150,10],[150,-10],[130,-10]]]}}"#,
        );
        let r = 5_500_000.0;
        let view = reproject::ProjectedView {
            projjson: test_crs::himawari(),
            bbox: [-r, -r, r, r],
            bearing: 0.0,
            width: 512,
            height: 512,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut renderer = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
        renderer.set_projected_view(&view).unwrap();
        let mut export = |source: &str| {
            renderer.set_export_source(Some(source)).unwrap();
            assert!(renderer.needs().is_empty());
            let layers = mvt::decode(&renderer.export_tile(0).unwrap(), |_| true).unwrap();
            layers.into_iter().flat_map(|l| l.features).flat_map(|f| f.geometry.to_vec()).collect::<Vec<_>>()
        };
        let dist = |p: [i32; 2]| ((p[0] as f64 - 2048.0).powi(2) + (p[1] as f64 - 2048.0).powi(2)).sqrt();
        let area = |ring: &[[i32; 2]]| {
            ring.windows(2).map(|w| w[0][0] as f64 * w[1][1] as f64 - w[1][0] as f64 * w[0][1] as f64).sum::<f64>()
                / 2.0
        };
        // The world, all of it off the map but around it, is the disk the satellite sees, with its
        // hole after it (readers take the first ring's orientation for outer rings).
        let world = export("world");
        assert_eq!(world.len(), 2);
        assert!(area(&world[0]) > 0.0 && area(&world[1]) < 0.0, "{world:?}");
        let limb = world[0].iter().map(|&p| dist(p)).fold(0.0, f64::max);
        assert!((1900.0..2048.0).contains(&limb), "{limb}");
        assert!(world[0].iter().all(|&p| dist(p) > 0.99 * limb), "{:?}", world[0]);
        let disk = std::f64::consts::PI * limb * limb;
        assert!((area(&world[0]) / disk - 1.0).abs() < 0.01, "{} vs {disk}", area(&world[0]));
        // A band across the west limb follows it between its edges, inside the disk.
        let band = export("band");
        assert_eq!(band.len(), 1, "{band:?}");
        assert!(band[0].iter().all(|&p| dist(p) <= limb + 2.0));
        assert!(band[0].iter().filter(|&&p| dist(p) > limb - 2.0).count() >= 3, "{:?}", band[0]);
        // Around the equator on the west limb (vertices half a pixel off the edge apart).
        assert!(
            band[0].iter().any(|&p| dist(p) > limb - 5.0 && p[0] < 2048 && (p[1] - 2048).abs() < 150),
            "{:?}",
            band[0]
        );
        assert!(area(&band[0]) > 0.0);
        // A line ends at the limb (its parts in each source tile).
        let line = export("line");
        let west = line.iter().flatten().map(|p| p[0]).min().unwrap() as f64;
        assert!((west - (2048.0 - limb)).abs() < 3.0, "{west} vs {limb}");
    }

    #[test]
    fn exports_follow_the_limb_of_a_polar_orthographic_view() {
        // The north pole seen from above: the world up to Mercator's 85° is the disk of the
        // northern hemisphere less the cap around the pole, one ring that walks around the limb and
        // the cap, joined along the antimeridian (a slit in the map, straight up from the pole).
        let style = r#"{"version":8,"sources":{"world":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[-180,-85],[180,-85],[180,85],[-180,85],[-180,-85]]]}}},"layers":[]}"#;
        let r = 6_500_000.0;
        let view = reproject::ProjectedView {
            projjson: test_crs::projected("Orthographic", test_crs::WGS84, &[("Latitude of natural origin", 90.0)]),
            bbox: [-r, -r, r, r],
            bearing: 0.0,
            width: 512,
            height: 512,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut renderer = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        renderer.set_projected_view(&view).unwrap();
        renderer.set_export_source(Some("world")).unwrap();
        assert!(renderer.needs().is_empty());
        let layers = mvt::decode(&renderer.export_tile(0).unwrap(), |_| true).unwrap();
        let rings: Vec<_> = layers.into_iter().flat_map(|l| l.features).flat_map(|f| f.geometry.to_vec()).collect();
        let dist = |p: &[i32; 2]| ((p[0] as f64 - 2048.0).powi(2) + (p[1] as f64 - 2048.0).powi(2)).sqrt();
        let area = |ring: &[[i32; 2]]| {
            ring.windows(2).map(|w| w[0][0] as f64 * w[1][1] as f64 - w[1][0] as f64 * w[0][1] as f64).sum::<f64>()
                / 2.0
        };
        assert_eq!(rings.len(), 1, "{rings:?}");
        // The equator on the limb (the semi-major axis), 85°N, and the slit between them.
        let limb = 6_378_137.0 / r * 2048.0;
        let cap = 6_378_137.0 * 85f64.to_radians().cos() / r * 2048.0;
        let on =
            |p: &[i32; 2]| (dist(p) - limb).abs() < 3.0 || (dist(p) - cap).abs() < 3.0 || p[0] == 2048 && p[1] < 2048;
        assert!(rings[0].iter().all(on), "{:?}", rings[0]);
        let disk = std::f64::consts::PI * (limb * limb - cap * cap);
        assert!((area(&rings[0]) / disk - 1.0).abs() < 0.01, "{} vs {disk}", area(&rings[0]));
    }

    #[test]
    fn projected_bearing_matches_the_mercator_camera() {
        // EPSG:3857 as a projected view draws what the Mercator camera of the same bearing does:
        // fills, their patterns, lines, circles and icons that rotate with the map.
        let style = r##"{"version":8,"sprite":"/sprite","sources":{"g":{"type":"geojson","data":{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{},"geometry":{"type":"Polygon","coordinates":[[[-40,-10],[30,-25],[45,30],[-10,45],[-40,-10]]]}},
            {"type":"Feature","properties":{},"geometry":{"type":"LineString","coordinates":[[-60,40],[0,10],[60,-45]]}},
            {"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[-30,-20]}}]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"f","type":"fill","source":"g","filter":["==","$type","Polygon"],"paint":{"fill-pattern":"marker"}},
            {"id":"l","type":"line","source":"g","filter":["==","$type","LineString"],"paint":{"line-width":6,"line-color":"#080"}},
            {"id":"c","type":"circle","source":"g","filter":["==","$type","Point"],"paint":{"circle-radius":20,"circle-color":"#00f"}},
            {"id":"s","type":"symbol","source":"g","filter":["==","$type","Point"],"layout":{"icon-image":"marker","icon-size":3,"icon-rotation-alignment":"map"}}]}"##;
        // An 8 px image without symmetry: black, with a red and a (smaller) yellow corner.
        let mut image = Vec::new();
        for i in 0..64 {
            image.extend(match (i % 8, i / 8) {
                (x, y) if x < 4 && y < 4 => [255, 0, 0, 255],
                (x, y) if x >= 6 && y < 2 => [255, 255, 0, 255],
                _ => [0, 0, 0, 255],
            });
        }
        let png = encode_png(&image, 8, 8).unwrap();
        let render = |r: &mut Renderer| {
            for need in r.needs() {
                let json = br#"{"marker":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
                r.provide(&need.url, Some(if need.url.ends_with(".json") { json } else { &png }));
            }
            r.render().unwrap()
        };
        // Zoom 1 on 256 px: 128 px of 2πR / 1024 m around the origin.
        let h = 128.0 * 2.0 * std::f64::consts::PI * 6378137.0 / 1024.0;
        let different = |bearing: f64, projected_bearing: f64| {
            let camera = View {
                center: [0.0, 0.0],
                zoom: 1.0,
                bearing,
                width: 256,
                height: 256,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            };
            let expected = render(&mut Renderer::new(style, camera).unwrap());
            let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
            let view = reproject::ProjectedView {
                projjson: test_crs::projected("Popular Visualisation Pseudo Mercator", test_crs::WGS84, &[]),
                bbox: [-h, -h, h, h],
                bearing: projected_bearing,
                width: 256,
                height: 256,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            };
            r.set_projected_view(&view).unwrap();
            let actual = render(&mut r);
            let far = |(a, b): (&[u8], &[u8])| a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > 64);
            expected.chunks(4).zip(actual.chunks(4)).filter(|&p| far(p)).count() as f64 / (256.0 * 256.0)
        };
        for bearing in [0.0, 30.0, -135.0] {
            let d = different(bearing, bearing);
            assert!(d < 0.001, "bearing {bearing}: {:.2}% of the pixels differ", d * 100.0);
        }
        // Not by accident: another bearing is another picture.
        assert!(different(30.0, 0.0) > 0.1);
    }

    #[test]
    fn changing_projections_keep_only_geometry_drawn_again() {
        let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Polygon",
            "coordinates":[[[2,2],[8,2],[8,8],[2,8],[2,2]]]}}},"layers":[
            {"id":"f","type":"fill","source":"g","paint":{"fill-color":"#f00"}},
            {"id":"l","type":"line","source":"g","paint":{"line-color":"#00f"}}]}"##;
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_keep_buckets(true);
        r.reuse_projected_views(true);
        let mut draw = |lng: f64| {
            let e = 1e6;
            let projjson = test_crs::projected(
                "Azimuthal Equidistant",
                test_crs::WGS84,
                &[("Latitude of natural origin", 5.), ("Longitude of natural origin", lng)],
            );
            let view = reproject::ProjectedView::fit(&projjson, [-e, -e, e, e], 64, 1., 0);
            r.set_projected_view(&view).unwrap();
            r.render().unwrap();
            // Another camera in the same CRS is no return to it.
            r.set_projected_view(&reproject::ProjectedView { bearing: 10.0, ..view }).unwrap();
            r.render().unwrap();
            let kept: std::collections::HashSet<_> = r
                .sources
                .values()
                .flat_map(|s| {
                    s.buckets
                        .borrow()
                        .values()
                        .flat_map(|b| b.borrow().keys().copied().collect::<Vec<_>>())
                        .collect::<Vec<_>>()
                })
                .filter_map(|k| match k {
                    render::BucketKey::Geometry { crs, .. } => crs,
                    _ => None,
                })
                .collect();
            (kept.len(), kept.contains(&r.active_warp().unwrap().crs_key))
        };
        assert_eq!(draw(5.0), (1, true));
        // The steps of a drag are dropped.
        for i in 0..10 {
            assert_eq!(draw(6.0 + i as f64 / 10.0), (1, true));
        }
        // Taking turns keeps both once each has come back.
        assert_eq!([draw(5.0), draw(7.0), draw(5.0), draw(7.0)], [(1, true), (1, true), (1, true), (2, true)]);
        assert_eq!([draw(5.0), draw(5.0), draw(7.0)], [(2, true); 3]);
        // Up to a limit.
        for i in 0..20 {
            let (kept, current) = draw(10.0 + (i % 6) as f64);
            assert!(kept <= MAX_RECENT_CRS && current);
        }
        for i in 0..12 {
            draw(20.0 + (i % 4) as f64);
        }
        assert_eq!(draw(20.0), (4, true));
    }

    #[test]
    fn projected_view_projects_fills_and_symbols() {
        // A 2°–8° square and an icon at (5°, 5°), both projected.
        let style = r##"{"version":8,"sprite":"/sprite","sources":{"g":{"type":"geojson","data":{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{},"geometry":{"type":"Polygon","coordinates":[[[2,2],[8,2],[8,8],[2,8],[2,2]]]}},
            {"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[5,5]}}]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"f","type":"fill","source":"g","filter":["==","$type","Polygon"],"paint":{"fill-color":"#f00"}},
            {"id":"s","type":"symbol","source":"g","filter":["==","$type","Point"],"layout":{"icon-image":"marker"}}]}"##;
        let png = encode_png(&[0, 0, 255, 255].repeat(64), 8, 8).unwrap();
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        let render = |r: &mut Renderer, view: Option<&reproject::ProjectedView>| {
            if let Some(view) = view {
                r.set_projected_view(view).unwrap();
            }
            for need in r.needs() {
                let json = br#"{"marker":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
                r.provide(&need.url, Some(if need.url.ends_with(".json") { json } else { &png }));
            }
            r.render().unwrap()
        };
        let at = |rgba: &[u8], w: usize, x: f64, y: f64| -> [u8; 4] {
            let i = (y as usize * w + x as usize) * 4;
            rgba[i..i + 4].try_into().unwrap()
        };
        let (red, white, blue) = ([255, 0, 0, 255], [255, 255, 255, 255], [0, 0, 255, 255]);
        // Longlat 0°–10°, 10 px per degree: the square spans pixels 20–80 on both axes.
        // A margin renders more around the box and is cropped.
        for margin in [0, 16] {
            let ll = reproject::ProjectedView {
                projjson: test_crs::geographic(),
                bbox: [0.0, 0.0, 10.0, 10.0],
                bearing: 0.0,
                width: 100,
                height: 100,
                pixel_ratio: 1.0,
                margin,
                tiled: false,
            };
            let rgba = render(&mut r, Some(&ll));
            assert_eq!(rgba.len(), 100 * 100 * 4);
            for (x, y, c) in [
                (18.5, 30.5, white),
                (21.5, 30.5, red),
                (78.5, 70.5, red),
                (81.5, 70.5, white),
                (30.5, 18.5, white),
                (30.5, 21.5, red),
                (70.5, 81.5, white),
            ] {
                assert_eq!(at(&rgba, 100, x, y), c, "margin {margin} ({x}, {y})");
            }
            // The 8 px icon is centered on (5°, 5°), axis-aligned and unscaled.
            for (x, y, c) in [
                (46.5, 46.5, blue),
                (53.5, 53.5, blue),
                (45.5, 50.5, red),
                (54.5, 50.5, red),
                (50.5, 45.5, red),
                (50.5, 54.5, red),
            ] {
                assert_eq!(at(&rgba, 100, x, y), c, "margin {margin} icon ({x}, {y})");
            }
        }
        // Wholly past the pole: transparent, without fetching. Straddling the Mercator limit:
        // drawn up to the pole.
        let pole = reproject::ProjectedView {
            projjson: test_crs::geographic(),
            bbox: [0.0, 95.0, 10.0, 105.0],
            bearing: 0.0,
            width: 10,
            height: 10,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        assert_eq!(render(&mut r, Some(&pole)), vec![0; 10 * 10 * 4]);
        let edge = reproject::ProjectedView {
            projjson: test_crs::geographic(),
            bbox: [0.0, 80.0, 10.0, 90.0],
            bearing: 0.0,
            width: 10,
            height: 10,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let rgba = render(&mut r, Some(&edge));
        assert_eq!((at(&rgba, 10, 5.5, 1.5), at(&rgba, 10, 5.5, 8.5)), (white, white));
        // UTM 31N (central meridian 3°), 2 km per CSS px at pixel ratio 2: the icon stays a
        // 16-device-pixel square at the projected point.
        let utm = test_crs::projected(
            "Transverse Mercator",
            test_crs::WGS84,
            &[
                ("Longitude of natural origin", 3.0),
                ("Scale factor at natural origin", 0.9996),
                ("False easting", 500_000.0),
            ],
        );
        let p = reproject::ProjectedView {
            projjson: utm.clone(),
            bbox: [300_000.0, 0.0, 1_100_000.0, 1_000_000.0],
            bearing: 0.0,
            width: 400,
            height: 500,
            pixel_ratio: 2.0,
            margin: 0,
            tiled: false,
        };
        let rgba = render(&mut r, Some(&p));
        let (w, h) = (800, 1000);
        assert_eq!(rgba.len(), w * h * 4);
        let warp = r.active_warp().unwrap();
        let lat = 5f64;
        let [cx, cy] = warp.world_to_screen([tile::mercator_x(5.0), tile::mercator_y(lat)]);
        for (dx, dy, c) in [
            (-6.0, -6.0, blue),
            (6.0, 6.0, blue),
            (-6.0, 6.0, blue),
            (-10.0, 0.0, red),
            (10.0, 0.0, red),
            (0.0, -10.0, red),
            (0.0, 10.0, red),
        ] {
            assert_eq!(at(&rgba, w, cx + dx, cy + dy), c, "UTM icon ({dx}, {dy}) around ({cx}, {cy})");
        }
        // Back to a Mercator camera.
        r.set_view(View::tile(0, 0, 0, 64));
        assert!(r.projected.is_none());
        assert_eq!(render(&mut r, None).len(), 64 * 64 * 4);
    }

    #[test]
    fn geostationary_full_disk_hides_the_far_side() {
        // Icons that always show, one under the satellite (140.7°E) and one on the far side.
        let style = r##"{"version":8,"sprite":"/sprite","sources":{"p":{"type":"geojson","data":{"type":"MultiPoint","coordinates":[[140.7,0],[-40,0]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"s","type":"symbol","source":"p","layout":{"icon-image":"marker","icon-allow-overlap":true,"icon-ignore-placement":true}}]}"##;
        let png = encode_png(&[0, 0, 255, 255].repeat(64), 8, 8).unwrap();
        let r = 5_500_000.0;
        let view = reproject::ProjectedView {
            projjson: test_crs::himawari(),
            bbox: [-r, -r, r, r],
            bearing: 0.0,
            width: 128,
            height: 128,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut renderer = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        renderer.set_projected_view(&view).unwrap();
        for need in renderer.needs() {
            let json = br#"{"marker":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
            renderer.provide(&need.url, Some(if need.url.ends_with(".json") { json } else { &png }));
        }
        let rgba = renderer.render().unwrap();
        let at = |x: usize, y: usize| -> [u8; 4] { rgba[(y * 128 + x) * 4..][..4].try_into().unwrap() };
        // The disk (about 0.8 of the box wide) is drawn, space around it is empty, the icon under
        // the satellite is at the center and the one on the far side nowhere.
        assert_eq!((at(64, 64), at(64, 20), at(2, 2)), ([0, 0, 255, 255], [255, 255, 255, 255], [0, 0, 0, 0]));
        assert_eq!(rgba.as_chunks::<4>().0.iter().filter(|p| **p == [0, 0, 255, 255]).count(), 64);
    }

    #[test]
    fn geometry_around_the_antipode_stays_off_the_map() {
        // LAEA Europe's antipode (52°S, 170°W) maps to the rim of its disk, far outside Europe:
        // a polygon around it and lines through it must not be drawn across the view as chords.
        let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{},"geometry":{"type":"Polygon","coordinates":[[[-176,-58],[-164,-58],[-164,-46],[-176,-46],[-176,-58]]]}},
            {"type":"Feature","properties":{},"geometry":{"type":"MultiLineString","coordinates":[[[-170,-80],[-170,-20]],[[-180,-52],[180,-52]]]}}]}}},
            "layers":[{"id":"f","type":"fill","source":"g","paint":{"fill-color":"#f00"}},
            {"id":"l","type":"line","source":"g","paint":{"line-color":"#00f","line-width":3}}]}"##;
        let view = reproject::ProjectedView {
            projjson: test_crs::projected(
                "Lambert Azimuthal Equal Area",
                test_crs::GRS80,
                &[
                    ("Latitude of natural origin", 52.0),
                    ("Longitude of natural origin", 10.0),
                    ("False easting", 4_321_000.0),
                    ("False northing", 3_210_000.0),
                ],
            ),
            bbox: [1_000_000.0, 0.0, 8_000_000.0, 7_000_000.0],
            bearing: 0.0,
            width: 64,
            height: 64,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut renderer = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        renderer.set_projected_view(&view).unwrap();
        assert!(renderer.needs().is_empty());
        assert!(renderer.render().unwrap().iter().all(|&v| v == 0));
    }

    #[test]
    fn projected_vectors_keep_screen_pixel_sizes_and_tile_seams() {
        let render = |style: &str, view: &reproject::ProjectedView| -> (Vec<u8>, Renderer) {
            let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
            r.set_projected_view(view).unwrap();
            assert!(r.needs().is_empty());
            (r.render().unwrap(), r)
        };
        // 50–60° from Himawari's nadir the disk is compressed about 2× radially; a 6 px meridian line
        // and a 6 px circle there keep their screen sizes.
        let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{},"geometry":{"type":"LineString","coordinates":[[200.7,-30],[200.7,30]]}},
            {"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[190,25]}}]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"l","type":"line","source":"g","filter":["==","$type","LineString"],"paint":{"line-color":"#00f","line-width":6}},
            {"id":"c","type":"circle","source":"g","filter":["==","$type","Point"],"paint":{"circle-color":"#f00","circle-radius":6}}]}"##;
        let r = 5_500_000.0;
        let geos = reproject::ProjectedView {
            projjson: test_crs::himawari(),
            bbox: [-r, -r, r, r],
            bearing: 0.0,
            width: 256,
            height: 256,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let (rgba, renderer) = render(style, &geos);
        // Buckets split for projected views are cached apart from Mercator ones.
        let mut shared = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        for mercator in [false, true, false] {
            let rgba_shared = if mercator {
                shared.set_view(View::tile(1, 1, 0, 256));
                let fresh = Renderer::new(style, View::tile(1, 1, 0, 256)).unwrap().render().unwrap();
                assert_eq!(shared.render().unwrap(), fresh);
                continue;
            } else {
                shared.set_projected_view(&geos).unwrap();
                shared.render().unwrap()
            };
            assert!(rgba_shared == rgba);
        }
        let warp = renderer.active_warp().unwrap();
        let at = |x: usize, y: usize| -> [u8; 4] { rgba[(y * 256 + x) * 4..][..4].try_into().unwrap() };
        let run = |x0: usize, y0: usize, dx: usize, dy: usize, hit: &dyn Fn([u8; 4]) -> bool| {
            (0..256)
                .filter(|&k| {
                    let (x, y) = (x0 + dx * k, y0 + dy * k);
                    x < 256 && y < 256 && hit(at(x, y))
                })
                .count()
        };
        let blue = |p: [u8; 4]| p[2] > 200 && p[0] < 128;
        let red = |p: [u8; 4]| p[0] > 200 && p[2] < 128;
        let [lx, ly] = warp.world_to_screen([tile::mercator_x(200.7 - 360.0), tile::mercator_y(0.0)]);
        assert!(lx > 200.0 && lx < 250.0, "line toward the eastern limb: {lx}");
        let line = run(0, ly as usize, 1, 0, &blue);
        assert!((5..=7).contains(&line), "line {line} px wide at ({lx}, {ly})");
        let [cx, cy] = warp.world_to_screen([tile::mercator_x(190.0 - 360.0), tile::mercator_y(25.0)]);
        let (across, down) = (run(0, cy as usize, 1, 0, &red), run(cx as usize, 0, 0, 1, &red));
        assert!((11..=13).contains(&across) && (11..=13).contains(&down), "circle {across}×{down} px at ({cx}, {cy})");
        // A polygon over many tiles of a Japan Plane Rectangular view: no seams between tiles.
        let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[130,30],[150,30],[150,42],[130,42],[130,30]]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},{"id":"f","type":"fill","source":"g","paint":{"fill-color":"#f00"}}]}"##;
        let jgd = reproject::ProjectedView {
            projjson: test_crs::projected(
                "Transverse Mercator",
                test_crs::GRS80,
                &[
                    ("Latitude of natural origin", 36.0),
                    ("Longitude of natural origin", 139.833333333333),
                    ("Scale factor at natural origin", 0.9999),
                ],
            ),
            bbox: [41_000.0, -30_000.0, 101_000.0, 30_000.0],
            bearing: 0.0,
            width: 256,
            height: 256,
            pixel_ratio: 2.0,
            margin: 0,
            tiled: false,
        };
        let (rgba, renderer) = render(style, &jgd);
        let tiles = renderer.resolve(&renderer.sources["g"]).0.len();
        assert!(tiles > 1, "{tiles} tiles");
        assert!(rgba.as_chunks::<4>().0.iter().all(|p| *p == [255, 0, 0, 255]));
    }

    #[test]
    fn dashed_line_ramping_from_zero_preserves_opaque_background() {
        let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"LineString","coordinates":[[-45,0],[45,0]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"line","source":"g","type":"line","paint":{"line-color":"#000","line-dasharray":[0.2,8],
            "line-width":["interpolate",["exponential",1.4],["zoom"],0.5,0,1,3]}}]}"##;
        let mut view = View::tile(0, 0, 0, 512);
        view.tiled = false;
        view.zoom = 0.99;
        let mut r = Renderer::new(style, view).unwrap();
        let image = r.render().unwrap();
        let pixels = image.as_chunks::<4>().0;
        assert!(pixels.iter().all(|p| p[3] == 255));
        assert!(pixels.iter().any(|p| p[0] < 240));
    }

    #[test]
    fn projected_dashes_restart_at_each_line_of_a_feature() {
        // Two lines meeting end to start: dashed as one MultiLineString or as two features, each
        // line's dashes count from its own start.
        let render = |data: &str| {
            let style = format!(
                r##"{{"version":8,"sources":{{"g":{{"type":"geojson","data":{data}}}}},
                "layers":[{{"id":"l","type":"line","source":"g","paint":{{"line-color":"#00f","line-width":2,"line-dasharray":[3,2]}}}}]}}"##
            );
            let view = reproject::ProjectedView {
                projjson: test_crs::geographic(),
                bbox: [-1.0, -1.0, 11.0, 11.0],
                bearing: 0.0,
                width: 120,
                height: 120,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            };
            let mut r = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
            r.set_projected_view(&view).unwrap();
            assert!(r.needs().is_empty());
            r.render().unwrap()
        };
        let (a, b) = ([[0.0, 0.0], [10.0, 0.0]], [[10.0, 0.0], [10.0, 10.0]]);
        let multi = render(&format!(r#"{{"type":"MultiLineString","coordinates":[{a:?},{b:?}]}}"#));
        let separate = render(&format!(
            r#"{{"type":"FeatureCollection","features":[{{"type":"Feature","properties":{{}},"geometry":{{"type":"LineString","coordinates":{a:?}}}}},{{"type":"Feature","properties":{{}},"geometry":{{"type":"LineString","coordinates":{b:?}}}}}]}}"#
        ));
        assert!(multi.iter().any(|&v| v != 0));
        assert!(multi == separate);
    }

    #[test]
    fn small_projected_world_views_warp_the_whole_raster() {
        // A world image in a 64×32 Equal Earth world: its Mercator zoom is below the minimum
        // (-2), and the picture must still cover the whole view.
        let style = r##"{"version":8,"sources":{"i":{"type":"image","url":"/i.png","coordinates":[[-180,85],[180,85],[180,-85],[-180,-85]]}},
            "layers":[{"id":"r","type":"raster","source":"i","paint":{"raster-fade-duration":0}}]}"##;
        let png = encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap();
        let e = 17_243_959.06;
        let view = reproject::ProjectedView {
            projjson: test_crs::projected("Equal Earth", test_crs::WGS84, &[]),
            bbox: [-e, -e / 2.0, e, e / 2.0],
            bearing: 0.0,
            width: 64,
            height: 32,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        for need in r.needs() {
            r.provide(&need.url, Some(&png));
        }
        let rgba = r.render().unwrap();
        // Along the equator, from 150°W to 150°E.
        for x in 6..58 {
            assert_eq!(rgba[(16 * 64 + x) * 4 + 3], 255, "x {x}");
        }
    }

    #[test]
    fn zero_length_geojson_line_has_finite_clip_metrics() {
        let style = r#"{"version":8,"sources":{"g":{"type":"geojson","lineMetrics":true,
            "tolerance":0,"data":{"type":"LineString","coordinates":[[0,0],[0,0]]}}},
            "layers":[{"id":"l","type":"line","source":"g"}]}"#;
        let r = Renderer::new(style, View::tile(0, 0, 0, 64)).unwrap();
        let Data::GeoJson { index: g, .. } = &r.sources["g"].data else { unreachable!() };
        let tile = g.tile(0, 0, 0);
        for key in [geojson::CLIP_START, geojson::CLIP_END] {
            assert_eq!(tile.features[0].properties.get(key).unwrap().to_value().as_f64(), Some(0.0));
        }
    }

    #[test]
    fn skipped_rasters_preserve_pending_pixels() {
        use serde_json::json;
        let png = encode_png(&[60, 80, 120, 255].repeat(16), 4, 4).unwrap();
        let render = |projected: bool, extra: Option<J>| {
            let mut style = json!({"version":8,"sources":{
                "i":{"type":"image","url":"/i.png","coordinates":[[-90,60],[90,60],[90,-60],[-90,-60]]}},
                "layers":[{"id":"image","type":"raster","source":"i"}]});
            if let Some(extra) = extra {
                style["layers"].as_array_mut().unwrap().push(extra);
            }
            let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 64)).unwrap();
            if projected {
                r.set_projected_view(&reproject::ProjectedView {
                    projjson: test_crs::projected("Popular Visualisation Pseudo Mercator", test_crs::WGS84, &[]),
                    bbox: [-1e7, -1e7, 1e7, 1e7],
                    bearing: 0.0,
                    width: 64,
                    height: 64,
                    pixel_ratio: 1.0,
                    margin: 0,
                    tiled: false,
                })
                .unwrap();
            }
            for need in r.needs() {
                r.provide(&need.url, Some(&png));
            }
            r.render().unwrap()
        };
        for projected in [false, true] {
            let expected = render(projected, None);
            assert!(expected.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0));
            for blend in ["normal", "multiply"] {
                for (source, opacity) in [("i", 0.0), ("i", 1e-50), ("missing", 1.0)] {
                    let layer = json!({"id":"skip","type":"raster","source":source,
                        "paint":{"raster-opacity":opacity,"raster-layer-blend":blend}});
                    assert!(render(projected, Some(layer)) == expected, "{projected} {blend} {source} {opacity}");
                }
            }
        }
    }

    #[test]
    fn fill_opacity_underflow_preserves_every_background_pixel() {
        let render = |opacity: f64| {
            let style = serde_json::json!({"version":8,"sources":{
                "g":{"type":"geojson","data":{"type":"Polygon",
                    "coordinates":[[[-60,-60],[60,-60],[60,60],[-60,60],[-60,-60]]]}}
            },"layers":[
                {"id":"bg","type":"background","paint":{"background-color":"#4781ab"}},
                {"id":"f","type":"fill","source":"g","paint":{
                    "fill-color":"white","fill-layer-blend":"soft-light","fill-layer-opacity":opacity}}
            ]});
            Renderer::new(&style.to_string(), View::tile(0, 0, 0, 64)).unwrap().render().unwrap()
        };
        let background = render(0.0);
        assert!(render(1.0) != background);
        assert!(render(1e-50) == background);
    }

    #[test]
    fn projected_rasters_blend_with_the_layers_drawn_directly() {
        // A gray image multiplied over a fill: the fill is drawn into the output, the image is
        // warped from the Mercator picture, and the blend needs both.
        let style = r##"{"version":8,"sources":{
            "g":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[-60,-60],[0,-60],[0,60],[-60,60],[-60,-60]]]}},
            "i":{"type":"image","url":"/i.png","coordinates":[[-90,60],[90,60],[90,-60],[-90,-60]]}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"f","type":"fill","source":"g","paint":{"fill-color":"#00f"}},
            {"id":"r","type":"raster","source":"i","paint":{"raster-fade-duration":0,"raster-layer-blend":"multiply"}}]}"##;
        let png = encode_png(&[128, 128, 128, 255].repeat(16), 4, 4).unwrap();
        let render = |r: &mut Renderer| {
            for need in r.needs() {
                r.provide(&need.url, Some(&png));
            }
            r.render().unwrap()
        };
        let camera = View {
            center: [0.0, 0.0],
            zoom: 0.0,
            bearing: 0.0,
            width: 64,
            height: 64,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let expected = render(&mut Renderer::new(style, camera).unwrap());
        let h = 32.0 * 2.0 * std::f64::consts::PI * 6378137.0 / 512.0;
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&reproject::ProjectedView {
            projjson: test_crs::projected("Popular Visualisation Pseudo Mercator", test_crs::WGS84, &[]),
            bbox: [-h, -h, h, h],
            bearing: 0.0,
            width: 64,
            height: 64,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        })
        .unwrap();
        let actual = render(&mut r);
        // Inside the fill and the image: blue times gray.
        let p = (32 * 64 + 20) * 4;
        assert_eq!(&expected[p..p + 4], &[0, 0, 128, 255]);
        let far = expected
            .chunks(4)
            .zip(actual.chunks(4))
            .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 16));
        assert!(far.count() < 64);
    }

    #[test]
    fn projected_dashes_follow_the_offset_line() {
        // Dashes along a zigzag offset by 20 px: measured along the offset line (longer or shorter
        // than the line at each turn), as in the Mercator camera. Without it, ~350 px differ.
        let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"LineString","coordinates":[[-60,-30],[-20,30],[20,-30],[60,30]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"l","type":"line","source":"g","paint":{"line-width":3,"line-color":"#000","line-dasharray":[2,2],"line-offset":20}}]}"##;
        let render = |r: &mut Renderer| {
            for need in r.needs() {
                r.provide(&need.url, None);
            }
            r.render().unwrap()
        };
        let camera = View {
            center: [0.0, 0.0],
            zoom: 0.0,
            bearing: 0.0,
            width: 512,
            height: 512,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let expected = render(&mut Renderer::new(style, camera).unwrap());
        let h = std::f64::consts::PI * 6378137.0;
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&reproject::ProjectedView {
            projjson: test_crs::projected("Popular Visualisation Pseudo Mercator", test_crs::WGS84, &[]),
            bbox: [-h, -h, h, h],
            bearing: 0.0,
            width: 512,
            height: 512,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        })
        .unwrap();
        let actual = render(&mut r);
        let far = expected
            .chunks(4)
            .zip(actual.chunks(4))
            .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 64));
        assert!(far.count() < 200);
    }

    #[test]
    fn coarse_projected_pictures_still_cover_the_view() {
        // Near the pole the Mercator picture would be far larger than the output: it is drawn at a
        // lower pixel ratio, still covering the view up to 85°N.
        let style = r##"{"version":8,"sources":{"i":{"type":"image","url":"/i.png","coordinates":[[-180,85],[180,85],[180,60],[-180,60]]}},
            "layers":[{"id":"r","type":"raster","source":"i","paint":{"raster-fade-duration":0}}]}"##;
        let png = encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap();
        let view = reproject::ProjectedView {
            projjson: test_crs::projected(
                "Polar Stereographic (variant B)",
                test_crs::WGS84,
                &[("Latitude of standard parallel", 70.0), ("Longitude of origin", -45.0)],
            ),
            bbox: [0.0, -500e3, 500e3, 0.0],
            bearing: 0.0,
            width: 256,
            height: 256,
            pixel_ratio: 2.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        assert!(r.transform.pixel_ratio < 2.0);
        for need in r.needs() {
            r.provide(&need.url, Some(&png));
        }
        let rgba = r.render().unwrap();
        // The pole (top-left corner) is off the image, about 700 km from it (83.6°N) is not.
        assert_eq!(rgba[3], 0);
        assert_eq!(rgba[(510 * 512 + 510) * 4..][..4], [255, 0, 0, 255]);
    }

    #[test]
    fn projected_lines_across_the_antimeridian_stay_at_the_edges() {
        // Equal Earth's antimeridian is at 180°: a line from 170°E to 170°W shows at both edges of
        // the world, never across it.
        let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"LineString","coordinates":[[170,10],[190,10]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"l","type":"line","source":"g","paint":{"line-color":"#00f","line-width":4}}]}"##;
        let (w, h) = (512usize, 256usize);
        let e = 17_243_959.06;
        let view = reproject::ProjectedView {
            projjson: test_crs::projected("Equal Earth", test_crs::WGS84, &[]),
            bbox: [-e, -e / 2.0, e, e / 2.0],
            bearing: 0.0,
            width: w as u32,
            height: h as u32,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        assert!(r.needs().is_empty());
        let rgba = r.render().unwrap();
        let [_, y] = r.active_warp().unwrap().world_to_screen([tile::mercator_x(175.0), tile::mercator_y(10.0)]);
        let blue: Vec<usize> = (0..w)
            .filter(|&x| {
                let p = &rgba[(y as usize * w + x) * 4..][..4];
                p[2] > 200 && p[0] < 128
            })
            .collect();
        assert!(blue.iter().any(|&x| x < w / 10) && blue.iter().any(|&x| x > w * 9 / 10), "{blue:?}");
        assert!(blue.iter().all(|&x| x < w / 10 || x > w * 9 / 10), "line across the map: {blue:?}");
    }

    #[test]
    fn projected_lines_curve_near_the_antipode() {
        // In ESRI:54032 the 15th parallel east of 120°E bends around the rim: a segment straight in
        // Mercator (as tiles simplify it) follows its projected curve, not chords across the rim.
        let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"LineString","coordinates":[[120,15],[179,15]]}}},
            "layers":[{"id":"l","type":"line","source":"g","paint":{"line-color":"#00f","line-width":2}}]}"##;
        let crs = test_crs::projected("Azimuthal Equidistant", test_crs::WGS84, &[]);
        let (n, e) = (512usize, 20_020_000.0);
        let view = reproject::ProjectedView {
            projjson: crs.clone(),
            bbox: [-e, -e, e, e],
            bearing: 0.0,
            width: n as u32,
            height: n as u32,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        assert!(r.needs().is_empty());
        let rgba = r.render().unwrap();
        let p = projection::Projection::parse(&crs).unwrap();
        let curve: Vec<[f64; 2]> = (0..=5900)
            .map(|i| p.forward(120.0 + i as f64 / 100.0, 15.0))
            .map(|[x, y]| [(x + e) / (2.0 * e) * n as f64, (e - y) / (2.0 * e) * n as f64])
            .collect();
        let blue: Vec<(usize, usize)> =
            (0..n * n).map(|i| (i % n, i / n)).filter(|&(x, y)| rgba[(y * n + x) * 4 + 3] > 128).collect();
        assert!(blue.len() > 100, "{blue:?}");
        let off = |(x, y): (usize, usize)| {
            curve.iter().map(|c| (c[0] - x as f64 - 0.5).hypot(c[1] - y as f64 - 0.5)).fold(f64::MAX, f64::min)
        };
        assert!(
            blue.iter().all(|&q| off(q) < 2.5),
            "{:?}",
            blue.iter().map(|&q| (q, off(q))).filter(|v| v.1 >= 2.5).collect::<Vec<_>>()
        );
    }

    #[test]
    fn projected_world_fill_covers_the_disk() {
        // A polygon over the whole world (an ocean), whose tile reaches into the buffer past the
        // antimeridian, fills a disk-shaped map to its edge: in ESRI:54032 that edge is around the
        // antipode, where tile triangles spread around the rim; in geos part of the tile's buffer
        // edge is on the map between ends off it.
        let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[-180,-89.9],[180,-89.9],[180,89.9],[-180,89.9],[-180,-89.9]]]}}},
            "layers":[{"id":"f","type":"fill","source":"g","paint":{"fill-color":"#00f","fill-antialias":false}}]}"##;
        let geos = test_crs::projected(
            "Geostationary Satellite (Sweep Y)",
            test_crs::WGS84,
            &[("Longitude of natural origin", 140.7), ("Satellite Height", 35785863.0)],
        );
        let aeqd = test_crs::projected("Azimuthal Equidistant", test_crs::WGS84, &[]);
        for (crs, e) in [(aeqd, 20_020_000.0), (geos, 5_600_000.0)] {
            let n = 256usize;
            let view = reproject::ProjectedView {
                projjson: crs.clone(),
                bbox: [-e, -e, e, e],
                bearing: 0.0,
                width: n as u32,
                height: n as u32,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            };
            let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
            r.set_projected_view(&view).unwrap();
            assert!(r.needs().is_empty());
            let rgba = r.render().unwrap();
            let p = projection::Projection::parse(&crs).unwrap();
            let radius = (-180..180)
                .flat_map(|lon| (-90..=90).map(move |lat| (lon, lat)))
                .map(|(lon, lat)| p.forward(lon as f64, lat as f64))
                .filter(|q| q[0].is_finite())
                .map(|q| q[0].hypot(q[1]))
                .fold(0.0, f64::max);
            let r = radius / (2.0 * e) * n as f64;
            // Points on the map.
            let missing: Vec<(usize, usize)> = (-360..360)
                .flat_map(|lon| (-179..=179).map(move |lat| (lon as f64 / 2.0, lat as f64 / 2.0)))
                .map(|(lon, lat)| p.forward(lon, lat))
                .filter(|q| q[0].is_finite() && q[0].hypot(q[1]) / (2.0 * e) * (n as f64) < r - 2.0)
                .map(|q| (((q[0] + e) / (2.0 * e) * n as f64) as usize, ((e - q[1]) / (2.0 * e) * n as f64) as usize))
                .filter(|&(x, y)| rgba[(y * n + x) * 4 + 3] < 255)
                .collect();
            assert!(missing.is_empty(), "{e}: {} missing, e.g. {:?}", missing.len(), &missing[..missing.len().min(8)]);
        }
    }

    #[test]
    fn projected_worlds_blend_what_the_buffer_repeats_once() {
        // The zoom 0 tile's buffer repeats what is within 90° of its edges.
        let layers = [
            r##"{"id":"l","type":"line","source":"g","paint":{"line-color":"#000","line-width":2,"line-opacity":0.5}}"##,
            r##"{"id":"l","type":"line","source":"g","paint":{"line-color":"#000","line-width":5,"line-opacity":0.5}}"##,
            r##"{"id":"l","type":"fill","source":"g","paint":{"fill-color":"#000","fill-antialias":false,"fill-opacity":0.5}}"##,
        ];
        let (n, e) = (256usize, 12_000_000.0);
        for (layer, longitude) in layers.iter().flat_map(|l| [0.0, -61.0, 135.0].map(|lon| (l, lon))) {
            let squares: Vec<String> = (0..12)
                .map(|i| -175 + 30 * i)
                .map(|x| format!("[[[{x},45],[{0},45],[{0},60],[{x},60],[{x},45]]]", x + 15))
                .collect();
            let style = format!(
                r##"{{"version":8,"sources":{{"g":{{"type":"geojson","data":{{"type":"MultiPolygon","coordinates":[{}]}}}}}},"layers":[{layer}]}}"##,
                squares.join(",")
            );
            let view = reproject::ProjectedView {
                projjson: test_crs::projected(
                    "Azimuthal Equidistant",
                    test_crs::WGS84,
                    &[("Latitude of natural origin", 90.0), ("Longitude of natural origin", longitude)],
                ),
                bbox: [-e, -e, e, e],
                bearing: 0.0,
                width: n as u32,
                height: n as u32,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            };
            let mut r = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
            r.set_projected_view(&view).unwrap();
            let rgba = r.render().unwrap();
            let alphas = || rgba.iter().skip(3).step_by(4);
            assert!(alphas().filter(|&&a| (126..=129).contains(&a)).count() > 300, "{layer} {longitude}");
            let twice = alphas().filter(|&&a| a > 140).count();
            // Only where the two ends meet.
            assert!(twice <= 24, "{layer} {longitude}: {twice}");
        }
    }

    #[test]
    fn projected_fills_stay_inside_their_outline_near_the_antipode() {
        // Long curved shapes there, whose triangles turn over.
        let mut sq = Vec::new();
        for l in (-172..180).step_by(15) {
            for a in (-50..=50).step_by(25) {
                sq.push(format!("[[[{l},{a}],[{0},{a}],[{0},{1}],[{l},{1}],[{l},{a}]]]", l + 6, a + 8));
            }
        }
        let style = format!(
            r##"{{"version":8,"sources":{{"g":{{"type":"geojson","data":{{"type":"MultiPolygon","coordinates":[{}]}}}}}},"layers":[{{"id":"l","type":"fill","source":"g","paint":{{"fill-color":"#000","fill-antialias":false,"fill-opacity":0.5}}}}]}}"##,
            sq.join(",")
        );
        let e = 20_020_000.0;
        let view = reproject::ProjectedView {
            projjson: test_crs::projected(
                "Azimuthal Equidistant",
                test_crs::WGS84,
                &[("Latitude of natural origin", 44.0)],
            ),
            bbox: [-e, -e, e, e],
            bearing: 0.0,
            width: 500,
            height: 500,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        let rgba = r.render().unwrap();
        let twice = rgba.iter().skip(3).step_by(4).filter(|&&a| a > 140).count();
        assert!(twice <= 24, "{twice}");
    }

    #[test]
    fn projected_patterns_cover_what_solid_fills_cover() {
        // A solid fill follows its projected rings, and a pattern needs their triangles.
        let mut red = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut red, 1, 1);
            enc.set_color(png::ColorType::Rgba);
            enc.write_header().unwrap().write_image_data(&[255, 0, 0, 255]).unwrap();
        }
        let e = 9_000_000.0;
        for (method, translate) in [("Orthographic", 0), ("Robinson", 0), ("Azimuthal Equidistant", 9)] {
            let drawn = ["\"fill-color\":\"#f00\"", "\"fill-pattern\":\"red\""].map(|paint| {
                let style = format!(
                    r##"{{"version":8,"sources":{{"g":{{"type":"geojson","data":{{"type":"MultiPolygon","coordinates":[
                        [[[-40,-30],[40,-30],[60,50],[-40,50],[-40,-30]],[[-20,-10],[0,30],[20,-10],[-20,-10]]],
                        [[[150,-20],[210,-20],[210,20],[150,20],[150,-20]]]
                    ]}}}}}},"layers":[{{"id":"l","type":"fill","source":"g","paint":{{{paint},"fill-antialias":false,"fill-translate":[{translate},0]}}}}]}}"##
                );
                let mut r = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
                r.add_image("red", &red, 1.0, false).unwrap();
                // The second view reuses the buckets of the first.
                [0.0, 3_000_000.0].map(|x| {
                    let view = reproject::ProjectedView {
                        projjson: test_crs::projected(method, test_crs::WGS84, &[]),
                        bbox: [x - e, -e, x + e, e],
                        bearing: 20.0,
                        width: 300,
                        height: 300,
                        pixel_ratio: 1.0,
                        margin: 0,
                        tiled: false,
                    };
                    r.set_projected_view(&view).unwrap();
                    r.render().unwrap()
                })
            });
            for (solid, pattern) in drawn[0].iter().zip(&drawn[1]) {
                // The pattern's own colors are not compared.
                let [solid, pattern] = [solid, pattern].map(|px| px.iter().skip(3).step_by(4).map(|&a| a > 0));
                assert!(solid.clone().filter(|&c| c).count() > 10_000, "{method}");
                assert_eq!(solid.zip(pattern).filter(|(a, b)| a != b).count(), 0, "{method}");
            }
        }
    }

    #[test]
    fn projected_strips_keep_their_width_where_the_map_is_stretched() {
        // Toward the antipode an azimuthal equidistant map stretches parallels far more than
        // meridians, and turns directions between them. A solid line, painted from its center line,
        // and one with hardly any gaps, painted as a strip, are as wide.
        let area = |paint: &str| {
            let line: Vec<String> = (0..=60).map(|i| format!("[{},{}]", 100 + i, -60.0 + 0.5 * i as f64)).collect();
            let style = format!(
                r##"{{"version":8,"sources":{{"g":{{"type":"geojson","data":{{"type":"LineString","coordinates":[{}]}}}}}},"layers":[{{"id":"l","type":"line","source":"g","paint":{{"line-color":"#000",{paint}}}}}]}}"##,
                line.join(",")
            );
            let e = 20_020_000.0;
            let view = reproject::ProjectedView {
                projjson: test_crs::projected(
                    "Azimuthal Equidistant",
                    test_crs::WGS84,
                    &[("Latitude of natural origin", 44.0)],
                ),
                bbox: [-e, -e, e, e],
                bearing: 0.0,
                width: 500,
                height: 500,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            };
            let mut r = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
            r.set_projected_view(&view).unwrap();
            r.render().unwrap().iter().skip(3).step_by(4).map(|&a| a as f64 / 255.0).sum::<f64>()
        };
        let (center, strip) = (area(r#""line-width":4"#), area(r#""line-width":4,"line-dasharray":[1000,0.01]"#));
        assert!(center > 100.0, "{center}");
        assert!((strip / center - 1.0).abs() < 0.03, "{center} {strip}");
    }

    #[test]
    fn projected_lines_to_the_antipode_stop_at_the_edge() {
        // An ellipsoidal azimuthal equidistant (ESRI:54032) maps the last 0.6° of the equator before
        // the antipode onto a quarter of its outline: the equator (vertices every degree, like
        // demotiles') stops at the left and right edges instead of cutting across to the top, and
        // its dashes, measured along the projected line, are unaffected by its ends off the map.
        let style = r##"{"version":8,"sources":{"g":{"type":"geojson","tolerance":0,"data":{"type":"LineString","coordinates":[[-180,0],[-179,0],[179,0],[180,0]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"l","type":"line","source":"g","paint":{"line-color":"#00f","line-width":4,"line-dasharray":[4,2]}}]}"##;
        let n = 256usize;
        let e = 20_020_000.0;
        let view = reproject::ProjectedView {
            projjson: test_crs::projected("Azimuthal Equidistant", test_crs::WGS84, &[]),
            bbox: [-e, -e, e, e],
            bearing: 0.0,
            width: n as u32,
            height: n as u32,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        assert!(r.needs().is_empty());
        let rgba = r.render().unwrap();
        let blue: Vec<(usize, usize)> = (0..n * n)
            .map(|i| (i % n, i / n))
            .filter(|&(x, y)| rgba[(y * n + x) * 4 + 2] > 200 && rgba[(y * n + x) * 4] < 128)
            .collect();
        assert!(blue.iter().any(|&(x, _)| x < n / 10) && blue.iter().any(|&(x, _)| x > n * 9 / 10), "{blue:?}");
        assert!(blue.iter().all(|&(_, y)| y.abs_diff(n / 2) < 8), "line off the equator: {blue:?}");
    }

    #[test]
    fn projected_lines_reach_the_edge_of_the_map() {
        // An orthographic globe at zoom 0: the meridian 150°W leaves it at 20.3°S, past the edge of
        // its z5 Mercator row (11.2°S) where its segment at that zoom (1/32 of the tile) ends. The
        // segment across the edge is drawn up to the edge, not left out.
        let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"LineString","coordinates":[[-150,85],[-150,-85]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},
            {"id":"l","type":"line","source":"g","paint":{"line-color":"#000","line-width":2}}]}"##;
        let crs = test_crs::projected(
            "Orthographic",
            test_crs::WGS84,
            &[("Latitude of natural origin", 35.0), ("Longitude of natural origin", 135.0)],
        );
        let p = projection::Projection::parse(&crs).unwrap();
        let (n, e) = (256usize, 12_900_000.0);
        let [cx, cy] = p.forward(135.0, 35.0);
        let view = reproject::ProjectedView {
            projjson: crs.clone(),
            bbox: [cx - e / 2.0, cy - e / 2.0, cx + e / 2.0, cy + e / 2.0],
            bearing: 0.0,
            width: n as u32,
            height: n as u32,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        assert!(r.needs().is_empty());
        let rgba = r.render().unwrap();
        for lat in [-5.0, -12.0, -15.0, -18.0, -20.0] {
            let [x, y] = p.forward(-150.0, lat);
            let (px, py) = (
                ((x - cx) / e * n as f64 + n as f64 / 2.0) as usize,
                ((cy - y) / e * n as f64 + n as f64 / 2.0) as usize,
            );
            // Black on the map within a pixel (off the map is transparent).
            let dark = (py - 1..=py + 1).any(|y| {
                (px - 1..=px + 1).any(|x| {
                    let c = &rgba[(y * n + x) * 4..][..4];
                    c[3] == 255 && c[0] < 128
                })
            });
            assert!(dark, "150°W at {lat}° ({px}, {py}) not drawn");
        }
    }

    #[test]
    fn projected_rasters_cover_views_near_a_pole() {
        // A polar view whose Mercator picture is taller than the world near it: MapLibre's camera
        // would move it back to the middle, off the output's Mercator positions.
        let style = r##"{"version":8,"sources":{"r":{"type":"raster","tiles":["/{z}/{x}/{y}"],"tileSize":256,"maxzoom":0}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#f00"}},
            {"id":"r","type":"raster","source":"r","paint":{"raster-fade-duration":0}}]}"##;
        let crs = test_crs::projected(
            "Polar Stereographic (variant B)",
            test_crs::WGS84,
            &[("Latitude of standard parallel", 70.0), ("Longitude of origin", -45.0)],
        );
        let (n, e) = (128usize, 9_000_000.0);
        let view = reproject::ProjectedView {
            projjson: crs,
            bbox: [-e / 2.0, -e / 2.0, e / 2.0, e / 2.0],
            bearing: 30.0,
            width: n as u32,
            height: n as u32,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        let png = encode_png(&[0, 0, 0, 255].repeat(64), 8, 8).unwrap();
        for need in r.needs() {
            r.provide(&need.url, Some(&png));
        }
        assert!(r.needs().is_empty());
        let rgba = r.render().unwrap();
        // The raster everywhere, its last row stretched to the pole, never the bare background.
        let red = rgba.chunks(4).filter(|c| c == &[255, 0, 0, 255]).count();
        assert_eq!(red, 0, "{red} of {} pixels without the raster", n * n);
    }

    #[test]
    fn fills_of_a_polar_view_do_not_depend_on_its_meridian() {
        // The corners of a tile as wide as half the world can project to any order around the pole.
        let stars: Vec<f64> = (0..12).map(|i| i as f64 * 30.0 - 165.0).collect();
        let polygons: Vec<String> = stars
            .iter()
            .map(|c| {
                // Small enough not to be subdivided: those are filled row by row.
                let ring = (0..=16).map(|i| {
                    let (sin, cos) = (i as f64 / 8.0 * std::f64::consts::PI).sin_cos();
                    let r = if i % 2 == 0 { 1.2 } else { 1.0 };
                    format!("[{},{}]", c + r * cos, 50.0 + r * sin)
                });
                format!("[[{}]]", ring.collect::<Vec<_>>().join(","))
            })
            .collect();
        let style = format!(
            r##"{{"version":8,"sources":{{"g":{{"type":"geojson","data":{{"type":"MultiPolygon","coordinates":[{}]}}}}}},
            "layers":[{{"id":"f","type":"fill","source":"g","paint":{{"fill-color":"#00f"}}}}]}}"##,
            polygons.join(",")
        );
        for lng in (0..180).step_by(20) {
            let crs = test_crs::projected(
                "Azimuthal Equidistant",
                test_crs::WGS84,
                &[("Latitude of natural origin", 90.0), ("Longitude of natural origin", lng as f64 + 1.0)],
            );
            let half = 6.5e6;
            let view = reproject::ProjectedView {
                projjson: crs.clone(),
                bbox: [-half, -half, half, half],
                bearing: 0.0,
                width: 500,
                height: 500,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            };
            let mut r = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
            r.set_projected_view(&view).unwrap();
            assert!(r.needs().is_empty());
            let rgba = r.render().unwrap();
            let proj = projection::Projection::parse(&crs).unwrap();
            for &star in &stars {
                let [x, y] = proj.forward(star, 50.0);
                let pixel = |v: f64| ((v + half) / (2.0 * half) * 500.0) as usize;
                let i = pixel(-y) * 500 + pixel(x);
                assert_eq!(rgba[i * 4..][..4], [0, 0, 255, 255], "{star} around {lng}");
            }
        }
    }

    #[test]
    fn projected_fills_reach_the_pole() {
        // Half-transparent fills over the whole world but a sector (0..90°E), on a red background: past
        // Mercator's edge they go on to the pole, blended once, with no line where the tiles end.
        let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"MultiPolygon","coordinates":[
            [[[-180,-90],[0,-90],[0,90],[-180,90],[-180,-90]]],[[[90,-90],[180,-90],[180,90],[90,90],[90,-90]]]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#f00"}},
            {"id":"f","type":"fill","source":"g","paint":{"fill-color":"#00f","fill-opacity":0.5}}]}"##;
        let stere = |lat: f64, lon: f64| {
            test_crs::projected(
                "Polar Stereographic (variant B)",
                test_crs::WGS84,
                &[("Latitude of standard parallel", lat), ("Longitude of origin", lon)],
            )
        };
        let laea = |lat: f64| {
            test_crs::projected(
                "Lambert Azimuthal Equal Area",
                test_crs::WGS84,
                &[("Latitude of natural origin", lat), ("Longitude of natural origin", 20.0)],
            )
        };
        let equal_earth = test_crs::projected("Equal Earth", test_crs::WGS84, &[]);
        let n = 200usize;
        for (crs, side) in [
            (stere(70.0, -45.0), 1.0),
            (stere(-71.0, 0.0), -1.0),
            (laea(90.0), 1.0),
            (laea(60.0), 1.0),
            (equal_earth.clone(), 1.0),
            (equal_earth, -1.0),
        ] {
            let p = projection::Projection::parse(&crs).unwrap();
            let c = p.forward(-60.0, side * 88.0);
            for (e, bearing) in [(1_500e3, 0.0), (1_500e3, 40.0), (100e3, 0.0)] {
                let view = reproject::ProjectedView {
                    projjson: crs.clone(),
                    bbox: [c[0] - e, c[1] - e, c[0] + e, c[1] + e],
                    bearing,
                    width: n as u32,
                    height: n as u32,
                    pixel_ratio: 1.0,
                    margin: 0,
                    tiled: false,
                };
                let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
                r.set_projected_view(&view).unwrap();
                assert!(r.needs().is_empty());
                let rgba = r.render().unwrap();
                let (sin, cos) = f64::to_radians(-bearing).sin_cos();
                let mut seen = 0;
                for (i, px) in rgba.chunks(4).enumerate() {
                    let (dx, dy) = ((i % n) as f64 + 0.5 - 100.0, (i / n) as f64 + 0.5 - 100.0);
                    let (x, y) = (dx * cos + dy * sin, dy * cos - dx * sin);
                    let u = 2.0 * e / n as f64;
                    // Leave out the sector's sides, where the outline is.
                    let near = |d: f64| p.inverse([c[0] + (x + d) * u, c[1] - (y + d) * u]);
                    let Some([lng, lat]) = near(0.0) else { continue };
                    let lng = (lng + 180.0).rem_euclid(360.0) - 180.0;
                    let side_px = [-180.0, 0.0, 90.0, 180.0]
                        .iter()
                        .map(|m| {
                            let q = p.forward_continuous(*m, lat);
                            (q[0] - c[0] - x * u).hypot(q[1] - c[1] + y * u) / u
                        })
                        .fold(f64::MAX, f64::min);
                    if side_px < 4.0 || near(3.0).is_none() || near(-3.0).is_none() {
                        continue;
                    }
                    seen += usize::from(lat.abs() > 85.1);
                    let expected: [u8; 2] = if (0.0..90.0).contains(&lng) { [255, 0] } else { [128, 128] };
                    assert!(
                        px[0].abs_diff(expected[0]) <= 1 && px[2].abs_diff(expected[1]) <= 1 && px[3] == 255,
                        "{px:?} at {lng:.2}, {lat:.2} (pixel {}, {}), {e} m, bearing {bearing}, {crs}",
                        i % n,
                        i / n
                    );
                }
                assert!(seen > 0);
            }
        }
    }

    #[test]
    fn views_of_a_pole_ask_for_few_tiles() {
        // Every tile along Mercator's edge meets at the pole: 2^z of them.
        let style = r##"{"version":8,"sources":{"v":{"type":"vector","tiles":["/{z}/{x}/{y}"],"maxzoom":14}},
            "layers":[{"id":"f","type":"fill","source":"v","source-layer":"a"}]}"##;
        let crs = test_crs::projected(
            "Polar Stereographic (variant B)",
            test_crs::WGS84,
            &[("Latitude of standard parallel", 70.0), ("Longitude of origin", -45.0)],
        );
        for e in [100e3, 1e3, 10.0] {
            let view = reproject::ProjectedView {
                projjson: crs.clone(),
                bbox: [-e, -e, e, e],
                bearing: 0.0,
                width: 512,
                height: 512,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            };
            let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
            r.set_projected_view(&view).unwrap();
            let needs = r.needs();
            assert!((1..=16).contains(&needs.len()), "{} tiles", needs.len());
        }
    }

    #[test]
    fn projected_dem_hillshade_and_color_relief_render_directly() {
        let crs = test_crs::projected(
            "Polar Stereographic (variant B)",
            test_crs::WGS84,
            &[("Latitude of standard parallel", 70.0), ("Longitude of origin", -45.0)],
        );
        // High-frequency terrain so z1 slopes stay well above 8-bit quantization across the polar disk.
        let data: Vec<u8> = (0..64)
            .flat_map(|y| {
                (0..64).flat_map(move |x| {
                    let elevation = ((x as f64 / 4.0 * std::f64::consts::PI).sin()
                        + (y as f64 / 4.0 * std::f64::consts::PI).cos())
                        * 40_000.0
                        + 50_000.0;
                    let packed = ((elevation + 10000.0) * 10.0).round() as u32;
                    [(packed >> 16) as u8, (packed >> 8) as u8, packed as u8, 255]
                })
            })
            .collect();
        let png = encode_png(&data, 64, 64).unwrap();
        let render = |anchor: &str, margin: u32, exaggeration: f64| {
            let style = format!(
                r##"{{"version":8,"sources":{{"dem":{{"type":"raster-dem","tiles":["/dem/{{z}}/{{x}}/{{y}}.png"],"tileSize":64,"maxzoom":1}}}},
                "layers":[
                    {{"id":"bg","type":"background","paint":{{"background-color":"#ffffff"}}}},
                    {{"id":"relief","type":"color-relief","source":"dem","paint":{{
                        "color-relief-color":["interpolate",["linear"],["elevation"],0,"#225522",50000,"#ccaa66",100000,"#ffffff"]
                    }}}},
                    {{"id":"shade","type":"hillshade","source":"dem","paint":{{
                        "hillshade-exaggeration":{exaggeration},
                        "hillshade-illumination-anchor":"{anchor}"
                    }}}}
                ]}}"##
            );
            let e = 9_000_000.0;
            let view = reproject::ProjectedView {
                projjson: crs.clone(),
                bbox: [-e / 2.0, -e / 2.0, e / 2.0, e / 2.0],
                bearing: 30.0,
                width: 96,
                height: 96,
                pixel_ratio: 1.0,
                margin,
                tiled: false,
            };
            let mut r = Renderer::new(&style, View::tile(0, 0, 0, 512)).unwrap();
            r.set_projected_view(&view).unwrap();
            for need in r.needs() {
                r.provide(&need.url, Some(&png));
            }
            assert!(r.needs().is_empty());
            r.render().unwrap()
        };
        let relief_only = render("viewport", 0, 0.0);
        let vp0 = render("viewport", 0, 0.8);
        let vp16 = render("viewport", 16, 0.8);
        let map0 = render("map", 0, 0.8);
        assert_ne!(vp0, relief_only, "direct hillshade must shade over direct color-relief");
        assert_eq!(vp0, vp16, "direct DEM margin must not alter the cropped projected output");
        assert_ne!(vp0, map0, "viewport anchor must track local meridian convergence on polar views");
    }

    #[test]
    fn projected_boundary_aa_smooths_horizon_and_preserves_margin_parity() {
        let ortho = test_crs::projected(
            "Orthographic",
            test_crs::WGS84,
            &[("Latitude of natural origin", 35.0), ("Longitude of natural origin", 135.0)],
        );
        let style = r##"{"version":8,"sources":{},"layers":[{"id":"bg","type":"background","paint":{"background-color":"#ffffff"}}]}"##;
        let render = |margin: u32| {
            let e = 7_000_000.0;
            let view = reproject::ProjectedView {
                projjson: ortho.clone(),
                bbox: [-e, -e, e, e],
                bearing: 0.0,
                width: 128,
                height: 128,
                pixel_ratio: 1.0,
                margin,
                tiled: false,
            };
            let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
            r.set_projected_view(&view).unwrap();
            r.render().unwrap()
        };
        let img0 = render(0);
        let img16 = render(16);
        assert_eq!(img0, img16, "boundary AA must match identically with and without margin");
        let alphas: std::collections::HashSet<u8> = img0.chunks(4).map(|p| p[3]).collect();
        let intermediate = alphas.iter().filter(|&&a| a > 0 && a < 255).count();
        assert!(alphas.contains(&0), "exterior pixels must remain transparent");
        assert!(alphas.contains(&255), "interior pixels must remain opaque");
        assert!(intermediate >= 4, "orthographic horizon must have multi-level subpixel AA, got {alphas:?}");

        // An empty visible marker layer before a surface layer must not run boundary AA early
        // or change the final silhouette.
        let interleaved = r##"{"version":8,"sources":{"e":{"type":"geojson","data":{"type":"FeatureCollection","features":[]}}},"layers":[{"id":"c","type":"circle","source":"e","paint":{"circle-color":"#ff0000","circle-radius":3}},{"id":"bg","type":"background","paint":{"background-color":"#ffffff"}}]}"##;
        let e = 7_000_000.0;
        let view = reproject::ProjectedView {
            projjson: ortho,
            bbox: [-e, -e, e, e],
            bearing: 0.0,
            width: 128,
            height: 128,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(interleaved, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        assert_eq!(r.render().unwrap(), img0, "empty circle before background must not alter boundary AA");
    }

    #[test]
    fn projected_views_west_of_an_eastern_central_meridian_draw() {
        // Equal Earth Asia-Pacific (central meridian 150°E): a view of the Americas (west of 0°,
        // more than 180° from 150°E in raw longitude) still draws.
        let style = r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[-120,0],[-80,0],[-80,40],[-120,40],[-120,0]]]}}},
            "layers":[{"id":"f","type":"fill","source":"g","paint":{"fill-color":"#f00"}},
            {"id":"c","type":"circle","source":"g","paint":{"circle-color":"#00f","circle-radius":3}}]}"##;
        let crs = test_crs::projected("Equal Earth", test_crs::WGS84, &[("Longitude of natural origin", 150.0)]);
        let [x, y] = projection::Projection::parse(&crs).unwrap().forward(-100.0, 20.0);
        let d = 300_000.0;
        let view = reproject::ProjectedView {
            projjson: crs.clone(),
            bbox: [x - d, y - d, x + d, y + d],
            bearing: 0.0,
            width: 64,
            height: 64,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
        r.set_projected_view(&view).unwrap();
        assert!(r.needs().is_empty());
        let rgba = r.render().unwrap();
        assert!(rgba.as_chunks::<4>().0.iter().all(|p| *p == [255, 0, 0, 255]));
    }

    #[test]
    fn projected_patterns_and_dashes_repeat_evenly_on_the_output() {
        // An 8 px pattern (red | blue halves) and 8 px dashes, across Himawari's disk: the period
        // on the output is the same near the limb (where the disk is compressed) as at the center.
        let row: Vec<u8> = (0..8).flat_map(|x| if x < 4 { [255, 0, 0, 255] } else { [0, 0, 255, 255] }).collect();
        let png = encode_png(&row.repeat(8), 8, 8).unwrap();
        let r = 5_500_000.0;
        let view = reproject::ProjectedView {
            projjson: test_crs::himawari(),
            bbox: [-r, -r, r, r],
            bearing: 0.0,
            width: 256,
            height: 256,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let render_view = |style: &str, view: &reproject::ProjectedView| -> Vec<u8> {
            let mut renderer = Renderer::new(style, View::tile(0, 0, 0, 512)).unwrap();
            renderer.set_projected_view(view).unwrap();
            for need in renderer.needs() {
                let json = br#"{"stripe":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":1}}"#;
                renderer.provide(&need.url, Some(if need.url.ends_with(".json") { json } else { &png }));
            }
            renderer.render().unwrap()
        };
        let render = |style: &str| render_view(style, &view);
        // Color changes along the equator's row in a span of 48 px. Like on a Mercator map, the
        // pattern and the dashes are 8 px at the integer zoom, so larger at this one.
        let changes = |rgba: &[u8], x0: usize, is_a: &dyn Fn(&[u8]) -> bool| {
            let row = |x: usize| is_a(&rgba[(128 * 256 + x) * 4..][..4]);
            (x0..x0 + 48).filter(|&x| row(x) != row(x + 1)).count()
        };
        let red = |p: &[u8]| p[0] > p[2];
        let fill = render(
            r##"{"version":8,"sprite":"/sprite","sources":{"g":{"type":"geojson","data":{"type":"Polygon","coordinates":[[[60,-60],[220,-60],[220,60],[60,60],[60,-60]]]}}},
            "layers":[{"id":"f","type":"fill","source":"g","paint":{"fill-pattern":"stripe"}},{"id":"b","type":"background","paint":{"background-pattern":"stripe"}}]}"##,
        );
        let (limb, center) = (changes(&fill, 12, &red), changes(&fill, 104, &red));
        assert!(center >= 4 && limb.abs_diff(center) <= 1, "fill-pattern changes: limb {limb}, center {center}");
        // Split into two tiles (each with its own Mercator zoom), the pattern runs on across the seam.
        let half = |x0: f64, x1: f64| reproject::ProjectedView {
            bbox: [x0, -r, x1, r],
            bearing: 0.0,
            width: 128,
            ..view.clone()
        };
        let style = r##"{"version":8,"sprite":"/sprite","sources":{},"layers":[{"id":"b","type":"background","paint":{"background-pattern":"stripe"}}]}"##;
        let (whole, left, right) =
            (render(style), render_view(style, &half(-r, 0.0)), render_view(style, &half(0.0, r)));
        let tiled = |x: usize| {
            if x < 128 { &left[(128 * 128 + x) * 4..][..4] } else { &right[(128 * 128 + x - 128) * 4..][..4] }
        };
        let differ = (0..256).filter(|&x| red(&whole[(128 * 256 + x) * 4..][..4]) != red(tiled(x))).count();
        assert!(differ <= 2, "{differ} pixels of the equator differ between tiled and whole renders");
        let dashes = render(
            r##"{"version":8,"sources":{"g":{"type":"geojson","data":{"type":"LineString","coordinates":[[60,0],[220,0]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}},{"id":"l","type":"line","source":"g","paint":{"line-color":"#f00","line-width":2,"line-dasharray":[2,2]}}]}"##,
        );
        let dash = |p: &[u8]| p[1] < 128;
        let (limb, center) = (changes(&dashes, 12, &dash), changes(&dashes, 104, &dash));
        assert!(center >= 4 && limb.abs_diff(center) <= 1, "dash changes: limb {limb}, center {center}");
    }

    #[test]
    fn global_state_overrides_and_restores_defaults_on_reused_renderer() {
        let style = serde_json::json!({
            "version": 8,
            "state": {
                "color": { "default": "#ff0000" },
                "show": { "default": true }
            },
            "sources": {
                "g": {
                    "type": "geojson",
                    "data": {
                        "type": "Feature",
                        "geometry": { "type": "Point", "coordinates": [0, 0] },
                        "properties": {}
                    }
                }
            },
            "layers": [
                { "id": "bg", "type": "background", "paint": { "background-color": "#000000" } },
                {
                    "id": "pt",
                    "type": "circle",
                    "source": "g",
                    "filter": ["global-state", "show"],
                    "paint": {
                        "circle-radius": 8,
                        "circle-color": ["global-state", "color"]
                    }
                }
            ]
        })
        .to_string();
        let view = View {
            center: [0.0, 0.0],
            zoom: 0.0,
            bearing: 0.0,
            width: 32,
            height: 32,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let center_px = |rgba: &[u8]| -> [u8; 4] { rgba[(16 * 32 + 16) * 4..][..4].try_into().unwrap() };

        let mut r = Renderer::new(&style, view).unwrap();
        let default_img = r.render().unwrap();
        assert_eq!(center_px(&default_img), [255, 0, 0, 255]);

        // Override paint color via global-state on the same renderer.
        r.set_global_state_json(Some(r##"{"color":"#00ff00"}"##)).unwrap();
        let green_img = r.render().unwrap();
        assert_eq!(center_px(&green_img), [0, 255, 0, 255]);

        // Override filter expression via global-state; must invalidate cached bucket.
        r.set_global_state_json(Some(r##"{"show":false}"##)).unwrap();
        let hidden_img = r.render().unwrap();
        assert_eq!(center_px(&hidden_img), [0, 0, 0, 255]);

        // Clearing global-state restores style defaults identically to a fresh renderer.
        r.set_global_state_json(None).unwrap();
        let restored_img = r.render().unwrap();
        assert_eq!(restored_img, default_img);
    }

    #[test]
    fn global_state_paint_only_keeps_buckets_and_glyph_plan() {
        let style = serde_json::json!({
            "version": 8,
            "glyphs": "/glyphs/{fontstack}/{range}",
            "state": {
                "fill": { "default": "#ff0000" },
                "line": { "default": "#00ff00" },
                "text": { "default": "#0000ff" }
            },
            "sources": {
                "g": {
                    "type": "geojson",
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            {
                                "type": "Feature",
                                "geometry": {
                                    "type": "Polygon",
                                    "coordinates": [[[-20, -20], [20, -20], [20, 20], [-20, 20], [-20, -20]]]
                                },
                                "properties": {}
                            },
                            {
                                "type": "Feature",
                                "geometry": {
                                    "type": "LineString",
                                    "coordinates": [[-20, 0], [20, 0]]
                                },
                                "properties": {}
                            },
                            {
                                "type": "Feature",
                                "geometry": { "type": "Point", "coordinates": [0, 0] },
                                "properties": { "label": "A" }
                            }
                        ]
                    }
                }
            },
            "layers": [
                {
                    "id": "poly",
                    "type": "fill",
                    "source": "g",
                    "paint": { "fill-color": ["global-state", "fill"] }
                },
                {
                    "id": "road",
                    "type": "line",
                    "source": "g",
                    "paint": { "line-color": ["global-state", "line"], "line-width": 8 }
                },
                {
                    "id": "lbl",
                    "type": "symbol",
                    "source": "g",
                    "layout": {
                        "text-field": ["get", "label"],
                        "text-font": ["Test Font"],
                        "text-allow-overlap": true
                    },
                    "paint": { "text-color": ["global-state", "text"] }
                }
            ]
        })
        .to_string();
        let view = View {
            center: [0.0, 0.0],
            zoom: 1.0,
            bearing: 0.0,
            width: 64,
            height: 64,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let glyph_a = synthetic_glyph_range(&['A'], 16, 16, 16, 18);
        let provide_glyphs = |r: &mut Renderer| {
            for res in r.needs() {
                assert_eq!(res.url, "/glyphs/Test Font/0-255");
                r.provide(&res.url, Some(&glyph_a));
            }
            assert!(r.needs().is_empty());
        };
        let bucket_for = |r: &Renderer, layer_idx: usize| -> Rc<dyn std::any::Any> {
            let layout = r.style.layers[layer_idx].layout_group_index();
            let cache = r.sources["g"].buckets.borrow();
            let tile = cache.values().next().unwrap().borrow();
            tile.iter()
                .find_map(|(k, v)| (k.layout_group() == layout).then(|| Rc::clone(v)))
                .expect("bucket should exist")
        };

        let mut r = Renderer::new(&style, view).unwrap();
        provide_glyphs(&mut r);
        let default_img = r.render().unwrap();
        assert!(r.glyph_plan.borrow().is_some());
        let fill_b = bucket_for(&r, 0);
        let line_b = bucket_for(&r, 1);
        let sym_b = bucket_for(&r, 2);

        // Paint-only global-state change updates pixels while retaining every bucket and glyph_plan.
        let override_json = r##"{"fill":"#112233","line":"#445566","text":"#ffffff"}"##;
        r.set_global_state_json(Some(override_json)).unwrap();
        assert!(r.glyph_plan.borrow().is_some());
        assert!(r.needs().is_empty());
        let updated_img = r.render().unwrap();
        assert_ne!(updated_img, default_img);
        assert!(Rc::ptr_eq(&fill_b, &bucket_for(&r, 0)));
        assert!(Rc::ptr_eq(&line_b, &bucket_for(&r, 1)));
        assert!(Rc::ptr_eq(&sym_b, &bucket_for(&r, 2)));

        let mut fresh = Renderer::new(&style, view).unwrap();
        fresh.set_global_state_json(Some(override_json)).unwrap();
        provide_glyphs(&mut fresh);
        assert_eq!(updated_img, fresh.render().unwrap());

        // Reverting paint-only overrides restores default pixels and still retains every bucket.
        r.set_global_state(None);
        assert!(r.glyph_plan.borrow().is_some());
        assert_eq!(r.render().unwrap(), default_img);
        assert!(Rc::ptr_eq(&fill_b, &bucket_for(&r, 0)));
        assert!(Rc::ptr_eq(&line_b, &bucket_for(&r, 1)));
        assert!(Rc::ptr_eq(&sym_b, &bucket_for(&r, 2)));
    }

    #[test]
    fn global_state_layout_and_filter_invalidate_only_affected_buckets() {
        let style = serde_json::json!({
            "version": 8,
            "glyphs": "/glyphs/{fontstack}/{range}",
            "state": {
                "tag": { "default": "keep" },
                "cap": { "default": "butt" },
                "lang": { "default": "en" }
            },
            "sources": {
                "a": {
                    "type": "geojson",
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            {
                                "type": "Feature",
                                "geometry": {
                                    "type": "Polygon",
                                    "coordinates": [[[-25, -25], [-5, -25], [-5, -5], [-25, -5], [-25, -25]]]
                                },
                                "properties": { "tag": "keep" }
                            },
                            {
                                "type": "Feature",
                                "geometry": {
                                    "type": "LineString",
                                    "coordinates": [[-10, 10], [10, 10]]
                                },
                                "properties": {}
                            },
                            {
                                "type": "Feature",
                                "geometry": { "type": "Point", "coordinates": [0, 0] },
                                "properties": { "name_en": "A", "name_ja": "あ" }
                            }
                        ]
                    }
                },
                "b": {
                    "type": "geojson",
                    "data": {
                        "type": "Feature",
                        "geometry": {
                            "type": "Polygon",
                            "coordinates": [[[5, -25], [25, -25], [25, -5], [5, -5], [5, -25]]]
                        },
                        "properties": {}
                    }
                }
            },
            "layers": [
                {
                    "id": "a-fill",
                    "type": "fill",
                    "source": "a",
                    "filter": ["==", ["get", "tag"], ["global-state", "tag"]],
                    "paint": { "fill-color": "#ff0000" }
                },
                {
                    "id": "a-line",
                    "type": "line",
                    "source": "a",
                    "layout": { "line-cap": ["global-state", "cap"] },
                    "paint": { "line-color": "#00ff00", "line-width": 12 }
                },
                {
                    "id": "a-sym",
                    "type": "symbol",
                    "source": "a",
                    "layout": {
                        "text-field": ["case", ["==", ["global-state", "lang"], "ja"], ["get", "name_ja"], ["get", "name_en"]],
                        "text-font": ["Test Font"],
                        "text-allow-overlap": true
                    },
                    "paint": { "text-color": "#0000ff" }
                },
                {
                    "id": "b-fill",
                    "type": "fill",
                    "source": "b",
                    "paint": { "fill-color": "#ffff00" }
                }
            ]
        })
        .to_string();
        let view = View {
            center: [0.0, 0.0],
            zoom: 1.0,
            bearing: 0.0,
            width: 64,
            height: 64,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let glyph_en = synthetic_glyph_range(&['A'], 16, 16, 16, 18);
        let glyph_ja = synthetic_glyph_range(&['あ'], 12, 12, 14, 16);
        let provide = |r: &mut Renderer| -> Vec<String> {
            let needs = r.needs();
            let urls: Vec<String> = needs.iter().map(|n| n.url.clone()).collect();
            for url in &urls {
                let data = match url.as_str() {
                    "/glyphs/Test Font/0-255" => &glyph_en,
                    "/glyphs/Test Font/12288-12543" => &glyph_ja,
                    other => panic!("unexpected resource {other}"),
                };
                r.provide(url, Some(data));
            }
            assert!(r.needs().is_empty());
            urls
        };
        let bucket_for = |r: &Renderer, src: &str, layer_idx: usize| -> Rc<dyn std::any::Any> {
            let layout = r.style.layers[layer_idx].layout_group_index();
            let cache = r.sources[src].buckets.borrow();
            let tile = cache.values().next().unwrap().borrow();
            tile.iter()
                .find_map(|(k, v)| (k.layout_group() == layout).then(|| Rc::clone(v)))
                .expect("bucket should exist")
        };
        let fresh_render = |state: Option<&str>| {
            let mut f = Renderer::new(&style, view).unwrap();
            f.set_global_state_json(state).unwrap();
            provide(&mut f);
            f.render().unwrap()
        };

        let mut r = Renderer::new(&style, view).unwrap();
        assert_eq!(provide(&mut r), ["/glyphs/Test Font/0-255"]);
        let default_img = r.render().unwrap();
        assert!(r.style.layers[2].text_field_plan.get().is_some());
        let a_fill_0 = bucket_for(&r, "a", 0);
        let a_line_0 = bucket_for(&r, "a", 1);
        let a_sym_0 = bucket_for(&r, "a", 2);
        let b_fill_0 = bucket_for(&r, "b", 3);

        // Changing `cap` (a-line layout) invalidates only a-line, preserving a-fill, a-sym, and b-fill.
        let s1 = r#"{"cap":"round"}"#;
        r.set_global_state_json(Some(s1)).unwrap();
        assert!(r.glyph_plan.borrow().is_some());
        assert!(r.needs().is_empty());
        let img1 = r.render().unwrap();
        assert_ne!(img1, default_img);
        assert_eq!(img1, fresh_render(Some(s1)));
        assert!(Rc::ptr_eq(&a_fill_0, &bucket_for(&r, "a", 0)));
        let a_line_1 = bucket_for(&r, "a", 1);
        assert!(!Rc::ptr_eq(&a_line_0, &a_line_1));
        assert!(Rc::ptr_eq(&a_sym_0, &bucket_for(&r, "a", 2)));
        assert!(Rc::ptr_eq(&b_fill_0, &bucket_for(&r, "b", 3)));

        // Changing `tag` (a-fill filter) invalidates only a-fill, preserving a-line, a-sym, and b-fill.
        let s2 = r#"{"cap":"round","tag":"other"}"#;
        r.set_global_state_json(Some(s2)).unwrap();
        assert!(r.glyph_plan.borrow().is_some());
        let img2 = r.render().unwrap();
        assert_ne!(img2, img1);
        assert_eq!(img2, fresh_render(Some(s2)));
        let a_fill_1 = bucket_for(&r, "a", 0);
        assert!(!Rc::ptr_eq(&a_fill_0, &a_fill_1));
        assert!(Rc::ptr_eq(&a_line_1, &bucket_for(&r, "a", 1)));
        assert!(Rc::ptr_eq(&a_sym_0, &bucket_for(&r, "a", 2)));
        assert!(Rc::ptr_eq(&b_fill_0, &bucket_for(&r, "b", 3)));

        // Changing `lang` (a-sym text-field layout) invalidates a-sym and glyph_plan, keeping all other buckets.
        let s3 = r#"{"cap":"round","tag":"other","lang":"ja"}"#;
        r.set_global_state_json(Some(s3)).unwrap();
        assert!(r.glyph_plan.borrow().is_none());
        assert_eq!(provide(&mut r), ["/glyphs/Test Font/12288-12543"]);
        let img3 = r.render().unwrap();
        assert_ne!(img3, img2);
        assert_eq!(img3, fresh_render(Some(s3)));
        assert!(Rc::ptr_eq(&a_fill_1, &bucket_for(&r, "a", 0)));
        assert!(Rc::ptr_eq(&a_line_1, &bucket_for(&r, "a", 1)));
        let a_sym_1 = bucket_for(&r, "a", 2);
        assert!(!Rc::ptr_eq(&a_sym_0, &a_sym_1));
        assert!(Rc::ptr_eq(&b_fill_0, &bucket_for(&r, "b", 3)));

        // Reverting to defaults invalidates the three affected buckets on `a`, leaves `b` intact,
        // and matches the initial default render byte-for-byte.
        r.set_global_state(None);
        assert!(r.glyph_plan.borrow().is_none());
        assert!(r.needs().is_empty()); // 0-255 glyphs remain cached.
        assert_eq!(r.render().unwrap(), default_img);
        assert!(!Rc::ptr_eq(&a_fill_1, &bucket_for(&r, "a", 0)));
        assert!(!Rc::ptr_eq(&a_line_1, &bucket_for(&r, "a", 1)));
        assert!(!Rc::ptr_eq(&a_sym_1, &bucket_for(&r, "a", 2)));
        assert!(Rc::ptr_eq(&b_fill_0, &bucket_for(&r, "b", 3)));
    }

    #[test]
    fn global_state_visibility_updates_layers_and_symbol_glyph_plan() {
        let style = serde_json::json!({
            "version": 8,
            "glyphs": "/glyphs/{fontstack}/{range}",
            "state": {
                "fill_vis": { "default": "visible" },
                "sym_vis": { "default": "none" }
            },
            "sources": {
                "a": {
                    "type": "geojson",
                    "data": {
                        "type": "Feature",
                        "geometry": {
                            "type": "Polygon",
                            "coordinates": [[[-20, -20], [20, -20], [20, 20], [-20, 20], [-20, -20]]]
                        },
                        "properties": {}
                    }
                },
                "b": {
                    "type": "geojson",
                    "data": {
                        "type": "Feature",
                        "geometry": { "type": "Point", "coordinates": [0, 0] },
                        "properties": {}
                    }
                }
            },
            "layers": [
                {
                    "id": "poly",
                    "type": "fill",
                    "source": "a",
                    "layout": { "visibility": ["global-state", "fill_vis"] },
                    "paint": { "fill-color": "#ff0000" }
                },
                {
                    "id": "lbl",
                    "type": "symbol",
                    "source": "b",
                    "layout": {
                        "visibility": ["global-state", "sym_vis"],
                        "text-field": "A",
                        "text-font": ["Test Font"],
                        "text-allow-overlap": true
                    },
                    "paint": { "text-color": "#0000ff" }
                }
            ]
        })
        .to_string();
        let view = View {
            center: [0.0, 0.0],
            zoom: 1.0,
            bearing: 0.0,
            width: 64,
            height: 64,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let glyph_a = synthetic_glyph_range(&['A'], 16, 16, 16, 18);
        let provide = |r: &mut Renderer| -> Vec<String> {
            let needs = r.needs();
            let urls: Vec<String> = needs.iter().map(|n| n.url.clone()).collect();
            for url in &urls {
                assert_eq!(url, "/glyphs/Test Font/0-255");
                r.provide(url, Some(&glyph_a));
            }
            assert!(r.needs().is_empty());
            urls
        };
        let fresh_render = |state: Option<&str>| {
            let mut f = Renderer::new(&style, view).unwrap();
            f.set_global_state_json(state).unwrap();
            provide(&mut f);
            f.render().unwrap()
        };
        let bucket_for = |r: &Renderer, src: &str, layer_idx: usize| -> Rc<dyn std::any::Any> {
            let layout = r.style.layers[layer_idx].layout_group_index();
            let cache = r.sources[src].buckets.borrow();
            let tile = cache.values().next().unwrap().borrow();
            tile.iter()
                .find_map(|(k, v)| (k.layout_group() == layout).then(|| Rc::clone(v)))
                .expect("bucket should exist")
        };

        let mut r = Renderer::new(&style, view).unwrap();
        assert!(r.needs().is_empty());
        let default_img = r.render().unwrap();
        let fill_b = bucket_for(&r, "a", 0);

        // Showing the hidden symbol layer clears glyph_plan so needs() discovers its glyphs,
        // without invalidating the unrelated fill bucket.
        let s1 = r#"{"sym_vis":"visible"}"#;
        r.set_global_state_json(Some(s1)).unwrap();
        assert!(r.glyph_plan.borrow().is_none());
        assert_eq!(provide(&mut r), ["/glyphs/Test Font/0-255"]);
        let both_img = r.render().unwrap();
        assert_ne!(both_img, default_img);
        assert_eq!(both_img, fresh_render(Some(s1)));
        assert!(Rc::ptr_eq(&fill_b, &bucket_for(&r, "a", 0)));
        let sym_b = bucket_for(&r, "b", 1);

        // Hiding the fill layer updates visibility cleanly while keeping both cached buckets.
        let s2 = r#"{"fill_vis":"none","sym_vis":"visible"}"#;
        r.set_global_state_json(Some(s2)).unwrap();
        let sym_only_img = r.render().unwrap();
        assert_ne!(sym_only_img, both_img);
        assert_eq!(sym_only_img, fresh_render(Some(s2)));
        assert!(Rc::ptr_eq(&fill_b, &bucket_for(&r, "a", 0)));
        assert!(Rc::ptr_eq(&sym_b, &bucket_for(&r, "b", 1)));

        // Restoring defaults hides the symbol layer and shows the fill layer again.
        r.set_global_state(None);
        assert_eq!(r.render().unwrap(), default_img);
        assert!(Rc::ptr_eq(&fill_b, &bucket_for(&r, "a", 0)));
        assert!(Rc::ptr_eq(&sym_b, &bucket_for(&r, "b", 1)));
    }

    #[test]
    fn sparse_feature_state_is_atomic_and_bound_to_the_applied_selection() {
        let style = r#"{"version":8,"sources":{},"layers":[]}"#;
        let make = || Renderer::new(style, View::tile(0, 0, 0, 64)).unwrap();
        let mut r = make();
        let initial = r#"[
            {"source":"s","id":1,"state":{"a":true}},
            {"source":"s","id":"1","state":{"b":false}},
            {"source":"s","sourceLayer":"","id":1,"state":{"c":true}},
            {"source":"s","sourceLayer":"land","id":1,"state":{"d":true}}
        ]"#;
        let first = r.sync_feature_states_json(0, initial).unwrap();
        assert_ne!(first, 0);
        assert_eq!(r.feature_states["s"].geojson["1"].len(), 2);
        let before = r.feature_states.clone();
        for bad in [
            r#"[{"source":"s","id":"1","state":null},{"source":"s","id":1}]"#,
            r#"[{"source":"s","id":1,"state":{}},{"source":"","id":1,"state":null}]"#,
            r#"[{"source":"s","id":1,"state":false}]"#,
        ] {
            assert!(r.sync_feature_states_json(first, bad).is_err());
            assert!(feature_states_eq(&r.feature_states, &before));
            assert_eq!(r.feature_state_revision, first);
        }
        assert!(r.sync_feature_states_json(0, r#"[{"source":"s","id":1,"state":null}]"#).is_err());
        let patch = r#"[
            {"source":"s","id":"1","state":{"b":true}},
            {"source":"s","sourceLayer":"","id":1,"state":null},
            {"source":"t","id":1,"state":{}}
        ]"#;
        let second = r.sync_feature_states_json(first, patch).unwrap();
        assert_ne!(second, first);
        assert_eq!(r.sync_feature_states_json(first, initial).unwrap(), 0);
        let mut fresh = make();
        fresh
            .set_feature_states_json(Some(
                r#"[
            {"source":"s","id":1,"state":{"b":true}},
            {"source":"s","sourceLayer":"land","id":1,"state":{"d":true}},
            {"source":"t","id":"1","state":{}}
        ]"#,
            ))
            .unwrap();
        assert!(feature_states_eq(&r.feature_states, &fresh.feature_states));
        let third = r.sync_feature_states_json(0, initial).unwrap();
        assert!(feature_states_eq(&r.feature_states, &before));
        r.remove_feature_state("s", None, Some("1"), None);
        assert_eq!(r.sync_feature_states_json(third, patch).unwrap(), 0);
        let fourth = r.sync_feature_states_json(0, initial).unwrap();
        r.set_style(style).unwrap();
        assert_eq!(r.sync_feature_states_json(fourth, patch).unwrap(), 0);
        assert!(r.feature_states.is_empty());
    }

    #[test]
    fn feature_state_overrides_and_removal_on_reused_renderer() {
        let style = serde_json::json!({
            "version": 8,
            "sources": {
                "g": {
                    "type": "geojson",
                    "promoteId": "key",
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            {
                                "type": "Feature",
                                "geometry": { "type": "Point", "coordinates": [-10, 0] },
                                "properties": { "key": "9007199254740992" }
                            },
                            {
                                "type": "Feature",
                                "geometry": { "type": "Point", "coordinates": [10, 0] },
                                "properties": { "key": "9007199254740993" }
                            }
                        ]
                    }
                }
            },
            "layers": [
                { "id": "bg", "type": "background", "paint": { "background-color": "#000000" } },
                {
                    "id": "pt",
                    "type": "circle",
                    "source": "g",
                    "paint": {
                        "circle-radius": 6,
                        "circle-color": ["coalesce", ["feature-state", "color"], "#ffffff"]
                    }
                }
            ]
        })
        .to_string();
        let view = View {
            center: [0.0, 0.0],
            zoom: 0.0,
            bearing: 0.0,
            width: 64,
            height: 64,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let px = |rgba: &[u8], x: usize, y: usize| -> [u8; 4] { rgba[(y * 64 + x) * 4..][..4].try_into().unwrap() };
        // At zoom 0 (world = 512px), 10 deg = 512 * 10 / 360 ~= 14.22px from center (32, 32).
        let (lx, rx) = (18usize, 46usize);

        let mut r = Renderer::new(&style, view).unwrap();
        let base = r.render().unwrap();
        assert_eq!(px(&base, lx, 32), [255, 255, 255, 255]);
        assert_eq!(px(&base, rx, 32), [255, 255, 255, 255]);

        // Set state for promoted string IDs that would collide as f64.
        let colors = r##"[{"source":"g","id":"9007199254740992","state":{"color":"#ff0000"}},{"source":"g","id":"9007199254740993","state":{"color":"#0000ff"}}]"##;
        r.set_feature_states_json(Some(colors)).unwrap();
        let colored = r.render().unwrap();
        assert_eq!(px(&colored, lx, 32), [255, 0, 0, 255]);
        assert_eq!(px(&colored, rx, 32), [0, 0, 255, 255]);

        // Remove only one feature's key; the other retains its state.
        r.remove_feature_state("g", None, Some("9007199254740992"), Some("color"));
        let partial = r.render().unwrap();
        assert_eq!(px(&partial, lx, 32), [255, 255, 255, 255]);
        assert_eq!(px(&partial, rx, 32), [0, 0, 255, 255]);

        // The JSON applied before a direct edit is applied again, not skipped as unchanged.
        r.set_feature_states_json(Some(colors)).unwrap();
        assert_eq!(r.render().unwrap(), colored);
        let expression::Value::Object(green) = expression::Value::from_json(&serde_json::json!({ "color": "#00ff00" }))
        else {
            unreachable!()
        };
        r.set_feature_state("g", None, "9007199254740993", &green);
        assert_eq!(px(&r.render().unwrap(), rx, 32), [0, 255, 0, 255]);
        r.set_feature_states_json(Some(colors)).unwrap();
        assert_eq!(r.render().unwrap(), colored);
        r.remove_feature_state("g", None, Some("9007199254740992"), Some("color"));

        // Clearing feature states matches the original render bit for bit.
        r.set_feature_states_json(Some(colors)).unwrap();
        r.set_feature_states_json(None).unwrap();
        assert_eq!(r.render().unwrap(), base);
        r.set_feature_states_json(Some(colors)).unwrap();
        assert_eq!(r.render().unwrap(), colored);

        // A style without the source drops its states; the same JSON then applies them again.
        r.set_style(r#"{"version":8,"sources":{},"layers":[]}"#).unwrap();
        r.set_style(&style).unwrap();
        assert_eq!(r.render().unwrap(), base);
        r.set_feature_states_json(Some(colors)).unwrap();
        assert_eq!(r.render().unwrap(), colored);
    }

    #[test]
    fn property_plan_dependencies_gate_feature_state_lookups() {
        use expression::analysis::Dependencies;
        let style = serde_json::json!({
            "version": 8,
            "sources": {
                "g": {
                    "type": "geojson",
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            {
                                "type": "Feature",
                                "id": 1,
                                "properties": {"c": "red", "w": 6, "r": 12},
                                "geometry": {"type": "Polygon", "coordinates": [[[-10, -10], [10, -10], [10, 10], [-10, 10], [-10, -10]]]}
                            },
                            {
                                "type": "Feature",
                                "id": 2,
                                "properties": {"c": "green", "w": 4, "r": 8},
                                "geometry": {"type": "LineString", "coordinates": [[-10, 0], [10, 0]]}
                            },
                            {
                                "type": "Feature",
                                "id": 3,
                                "properties": {"c": "blue", "w": 4, "r": 10},
                                "geometry": {"type": "Point", "coordinates": [0, 0]}
                            }
                        ]
                    }
                }
            },
            "layers": [
                {"id": "fill-plain", "type": "fill", "source": "g", "paint": {"fill-color": ["get", "c"]}},
                {"id": "fill-state", "type": "fill", "source": "g", "paint": {"fill-color": ["coalesce", ["feature-state", "color"], ["get", "c"]]}},
                {"id": "line-plain", "type": "line", "source": "g", "paint": {"line-color": ["get", "c"], "line-width": ["get", "w"]}},
                {"id": "line-state", "type": "line", "source": "g", "paint": {"line-color": ["coalesce", ["feature-state", "color"], ["get", "c"]], "line-width": ["get", "w"]}},
                {"id": "circle-plain", "type": "circle", "source": "g", "paint": {"circle-color": ["get", "c"], "circle-radius": ["get", "r"]}},
                {"id": "circle-state", "type": "circle", "source": "g", "paint": {"circle-color": ["coalesce", ["feature-state", "color"], ["get", "c"]], "circle-radius": ["get", "r"]}}
            ]
        })
        .to_string();
        let view = View { center: [0.0, 0.0], zoom: 2.0, tiled: false, ..View::tile(0, 0, 0, 128) };
        let mut r = Renderer::new(&style, view).unwrap();
        let base = r.render().unwrap();
        assert!(!r.style.layers[0].fill_plan.get().unwrap().dependencies().contains(Dependencies::FEATURE_STATE));
        assert!(r.style.layers[1].fill_plan.get().unwrap().dependencies().contains(Dependencies::FEATURE_STATE));
        assert!(!r.style.layers[2].line_plan.get().unwrap().dependencies().contains(Dependencies::FEATURE_STATE));
        assert!(r.style.layers[3].line_plan.get().unwrap().dependencies().contains(Dependencies::FEATURE_STATE));
        assert!(!r.style.layers[4].circle_plan.get().unwrap().dependencies().contains(Dependencies::FEATURE_STATE));
        assert!(r.style.layers[5].circle_plan.get().unwrap().dependencies().contains(Dependencies::FEATURE_STATE));

        r.set_feature_states_json(Some(
            r#"[{"source":"g","id":1,"state":{"color":"yellow"}},{"source":"g","id":2,"state":{"color":"cyan"}},{"source":"g","id":3,"state":{"color":"magenta"}}]"#,
        ))
        .unwrap();
        let hovered = r.render().unwrap();
        assert_ne!(hovered, base);
        let center = (64 * 128 + 64) * 4;
        assert_eq!(&hovered[center..center + 4], &[255, 0, 255, 255]);
    }

    #[test]
    fn state_updates_preserve_reference_identity_key_order_and_projection() {
        use expression::{GlobalState, Object, Value};
        use serde_json::json;
        use std::sync::Arc;

        let view = View {
            center: [0., 0.],
            zoom: 0.,
            bearing: 0.,
            width: 128,
            height: 128,
            pixel_ratio: 1.,
            margin: 0,
            tiled: false,
        };
        let states = |shared: bool| -> Object {
            let x = Value::from_json(&json!([1]));
            let y = if shared { x.clone() } else { Value::from_json(&json!([1])) };
            [("x".into(), x), ("y".into(), y)].into_iter().collect()
        };
        let snapshot = |shared: bool| GlobalState::from(Arc::new(states(shared)));

        // 1. global-state array reference identity observed by `==`
        {
            let doc = json!({"version":8,"sources":{},"state":{"x":{"default":0},"y":{"default":0}},"layers":[
                {"id":"bg","type":"background","paint":{"background-color":
                    ["case",["==",["global-state","x"],["global-state","y"]],"red","blue"]}}]});
            let make = || Renderer::new(&doc.to_string(), view).unwrap();
            let mut reused = make();
            assert_eq!(reused.style.state_readers.len(), 1);
            reused.set_global_state(Some(snapshot(true)));
            let initial = reused.render().unwrap();
            let mut fresh = make();
            fresh.set_global_state(Some(snapshot(false)));
            let reference = fresh.render().unwrap();
            assert_eq!(&initial[..4], &[255, 0, 0, 255]);
            assert_eq!(&reference[..4], &[0, 0, 255, 255]);
            reused.set_global_state(Some(snapshot(false)));
            assert_eq!(reused.render().unwrap(), reference);
        }

        // 2. feature-state array reference identity observed by `==`
        {
            let doc = json!({"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Feature","id":1,
                "geometry":{"type":"Point","coordinates":[0,0]},"properties":{}}}},"layers":[
                {"id":"pt","type":"circle","source":"g","paint":{"circle-radius":10,"circle-color":
                    ["case",["==",["feature-state","x"],["feature-state","y"]],"red","blue"]}}]});
            let make = || Renderer::new(&doc.to_string(), view).unwrap();
            let mut reused = make();
            assert!(reused.style.state_readers.is_empty());
            reused.set_feature_state("g", None, "1", &states(true));
            let initial = reused.render().unwrap();
            let mut fresh = make();
            fresh.set_feature_state("g", None, "1", &states(false));
            let reference = fresh.render().unwrap();
            let center = (64 * 128 + 64) * 4;
            assert_eq!(&initial[center..center + 4], &[255, 0, 0, 255]);
            assert_eq!(&reference[center..center + 4], &[0, 0, 255, 255]);
            reused.set_feature_state("g", None, "1", &states(false));
            assert_eq!(reused.render().unwrap(), reference);
        }

        // 3. JSON object key order change observed by `to-string`
        {
            let doc = json!({"version":8,"sources":{},"state":{"v":{"default":""}},"layers":[
                {"id":"bg","type":"background","paint":{"background-color":
                    ["case",["==",["to-string",["global-state","v"]],r#"{"a":1,"b":2}"#],"red","blue"]}}]});
            let make = || Renderer::new(&doc.to_string(), view).unwrap();
            let next = r#"{"v":{"b":2,"a":1}}"#;
            let mut reused = make();
            reused.set_global_state_json(Some(r#"{"v":{"a":1,"b":2}}"#)).unwrap();
            let initial = reused.render().unwrap();
            let mut fresh = make();
            fresh.set_global_state_json(Some(next)).unwrap();
            let reference = fresh.render().unwrap();
            assert_eq!(&initial[..4], &[255, 0, 0, 255]);
            assert_eq!(&reference[..4], &[0, 0, 255, 255]);
            reused.set_global_state_json(Some(next)).unwrap();
            assert_eq!(reused.render().unwrap(), reference);
        }

        // 4. `projection.type` reading `global-state`
        {
            let make = |name: &str| {
                Renderer::new(
                    &json!({"version":8,"sources":{},"state":{"p":{"default":name}},
                        "projection":{"type":["global-state","p"]},
                        "layers":[{"id":"bg","type":"background","paint":{"background-color":"green"}}]
                    })
                    .to_string(),
                    view,
                )
                .unwrap()
            };
            let mut reused = make("mercator");
            assert!(reused.style.projection_state_keys.contains("p"));
            let initial = reused.render().unwrap();
            let globe = make("globe").render().unwrap();
            assert_ne!(initial[..4], globe[..4]);
            reused.set_global_state_json(Some(r#"{"p":"globe"}"#)).unwrap();
            assert_eq!(reused.render().unwrap(), globe);
            reused.set_global_state(None);
            assert_eq!(reused.render().unwrap(), initial);
        }
    }

    #[test]
    fn camera_round_trip_matches_fresh_renders() {
        use crate::projection::test_crs;
        use serde_json::json;

        // Keep the same source and layout across the antimeridian. The two sides
        // of the seam have different shapes so stale geometry is visible.
        let mut style = json!({
            "version": 8,
            "sources": {"s": {"type":"geojson", "data": {
                "type":"MultiPolygon", "coordinates":[
                    [[[160,62],[180,62],[180,83],[160,62]]],
                    [[[-180,65],[-154,72],[-174,82],[-180,65]]]
                ]
            }}},
            "layers": [
                {"id":"land","type":"fill","source":"s","paint":{"fill-color":"red"}},
                {"id":"border","type":"line","source":"s","paint":{"line-color":"blue","line-width":2}}
            ]
        });
        let a = View {
            center: [176., 72.],
            zoom: 1.,
            bearing: 0.,
            width: 192,
            height: 144,
            pixel_ratio: 2.,
            margin: 17,
            tiled: false,
        };
        let b = View { center: [-173., 78.], bearing: 37., ..a };
        let check = |name: &str, style: &str, set: &dyn Fn(&mut Renderer, bool)| {
            let fresh = |at_b| {
                let mut r = Renderer::new(style, if at_b { b } else { a }).unwrap();
                set(&mut r, at_b);
                let image = r.render().unwrap();
                assert!(image.as_chunks::<4>().0.iter().any(|px| px[0] > 0), "{name}: missing fill");
                assert!(image.as_chunks::<4>().0.iter().any(|px| px[2] > 0), "{name}: missing line");
                image
            };
            let (first, second) = (fresh(false), fresh(true));
            assert!(first != second, "{name}: the camera change must affect visible pixels");
            let mut reused = Renderer::new(style, a).unwrap();
            for (step, at_b, expected) in [("A", false, &first), ("B", true, &second), ("back to A", false, &first)] {
                set(&mut reused, at_b);
                let actual = reused.render().unwrap();
                assert_eq!(actual.len(), expected.len(), "{name} at {step}");
                if let Some(i) = actual.iter().zip(expected).position(|(x, y)| x != y) {
                    panic!("{name} at {step}: byte {i} was {}, expected {}", actual[i], expected[i]);
                }
            }
        };
        let move_camera = |r: &mut Renderer, at_b| r.set_view(if at_b { b } else { a });
        check("Mercator", &style.to_string(), &move_camera);
        let mut ortho = reproject::ProjectedView::fit(
            &test_crs::projected("Orthographic", test_crs::WGS84, &[("Latitude of natural origin", 90.)]),
            [-4e6, -4e6, 4e6, 4e6],
            192,
            2.,
            17,
        );
        let north = ortho.clone();
        ortho.bearing = b.bearing;
        // Move the triangles from the polar disk to the horizon. Reusing
        // geometry from the first projection changes coverage at the limb.
        ortho.projjson = test_crs::projected("Orthographic", test_crs::WGS84, &[("Latitude of natural origin", 15.)]);
        ortho.bbox = [-4e6, 0., 4e6, 8e6];
        check("Orthographic", &style.to_string(), &|r, at_b| {
            r.set_projected_view(if at_b { &ortho } else { &north }).unwrap();
        });
        style["projection"] = json!({"type":"globe"});
        check("Globe", &style.to_string(), &move_camera);
    }

    #[test]
    fn zoom_round_trip_matches_fresh_renders_across_globe_transition() {
        // The same z10 GeoJSON tile supplies multiple overscaled zooms. The
        // filtered fill must enter at z12 and disappear again on the way back.
        let mut style = serde_json::json!({
            "version": 8,
            "sources": {"s": {"type": "geojson", "maxzoom": 10, "data": {
                "type": "Polygon", "coordinates": [[
                    [139.744,35.676], [139.756,35.676], [139.756,35.684],
                    [139.744,35.684], [139.744,35.676]
                ]]
            }}},
            "layers": [
                {"id":"land", "type":"fill", "source":"s", "paint":{"fill-color":"red"}},
                {"id":"detail", "type":"fill", "source":"s", "filter":[">=",["zoom"],12],
                 "paint":{"fill-color":"blue"}}
            ]
        });
        let view = |zoom| View {
            center: [139.75, 35.68],
            zoom,
            bearing: 23.,
            width: 160,
            height: 128,
            pixel_ratio: 1.,
            margin: 8,
            tiled: false,
        };
        for globe in [false, true] {
            if globe {
                style["projection"] = serde_json::json!({"type":"globe"});
            }
            let json = style.to_string();
            let mut reused = Renderer::new(&json, view(11.)).unwrap();
            for zoom in [11., 11.5, 12., 11.5, 11.] {
                let camera = view(zoom);
                reused.set_view(camera);
                let expected_warp = (globe && zoom < 12.).then_some(12. - zoom);
                assert_eq!(reused.active_warp().map(|w| w.globeness()), expected_warp, "globe={globe}, zoom={zoom}");
                let fresh = Renderer::new(&json, camera).unwrap().render().unwrap();
                let center = ((camera.height / 2 * camera.width + camera.width / 2) * 4) as usize;
                let color = if zoom >= 12. { [0, 0, 255, 255] } else { [255, 0, 0, 255] };
                assert_eq!(&fresh[center..center + 4], &color, "globe={globe}, zoom={zoom}");
                let actual = reused.render().unwrap();
                assert!(actual == fresh, "globe={globe}, zoom={zoom}");
            }
        }
    }

    #[test]
    fn patterned_globe_covers_the_disk_once() {
        let style = r##"{"version":8,"sprite":"/sheet","projection":{"type":"globe"},"sources":{},"layers":[{"id":"bg","type":"background","paint":{"background-pattern":"white","background-opacity":0.5}}]}"##;
        let solid = style.replace("background-pattern", "background-color").replace(r#""sprite":"/sheet","#, "");
        for (center, bearing, zoom) in
            [([0., 0.], 0., 2.), ([177., 3.], 23., 1.5), ([50., 65.], 0., 2.), ([0., 0.], 0., 3.)]
        {
            let view =
                View { center, zoom, bearing, width: 512, height: 512, pixel_ratio: 1., margin: 8, tiled: false };
            let mut r = Renderer::new(style, view).unwrap();
            r.provide("/sheet.json", Some(br#"{"white":{"x":0,"y":0,"width":4,"height":4,"pixelRatio":1}}"#));
            r.provide("/sheet.png", Some(&encode_png(&[255; 64], 4, 4).unwrap()));
            let expected = Renderer::new(&solid, view).unwrap().render().unwrap();
            let actual = r.render().unwrap();
            // The four transparent padding corners can reduce alpha by up to
            // one quarter under bilinear sampling. Two draws would exceed 128.
            let errors = actual
                .as_chunks::<4>()
                .0
                .iter()
                .zip(expected.as_chunks::<4>().0)
                .filter(|(a, b)| if b[3] == 0 { a[3] != 0 } else { !(96..=128).contains(&a[3]) })
                .count();
            assert_eq!(errors, 0, "{view:?}");
        }
    }

    #[test]
    fn globe_background_ends_at_the_outline_of_the_tile_mesh() {
        // MapLibre GL JS draws the globe as flat triangles between points on the sphere, cut at
        // the horizon plane: their outline is a polygon just inside the horizon's circle. Its
        // `projection/globe/text-variable-anchor/base` (this view) covers 180,444 pixels; the
        // circle has 100 more pixel centers.
        let style = r##"{"version":8,"projection":{"type":"globe"},"sources":{},"layers":[{"id":"bg","type":"background","paint":{"background-color":"#fff"}}]}"##;
        let view = View {
            center: [0.0, 0.0],
            zoom: 2.0,
            bearing: 0.0,
            width: 512,
            height: 512,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let covered = |view: View| {
            let rgba = Renderer::new(style, view).unwrap().render().unwrap();
            rgba.as_chunks::<4>().0.iter().map(|p| p[3] == 255).collect::<Vec<_>>()
        };
        let disk = covered(view);
        // Translucent backgrounds must blend exactly once, including where runs meet.
        let translucent = style.replace("#fff", "rgba(255,255,255,0.5)");
        let mut renderer = Renderer::new(&translucent, View { margin: 16, ..view }).unwrap();
        for _ in 0..2 {
            let rgba = renderer.render().unwrap();
            for (pixel, &inside) in rgba.as_chunks::<4>().0.iter().zip(&disk) {
                assert_eq!(pixel[3], if inside { 128 } else { 0 });
            }
        }
        assert_eq!(disk.iter().filter(|&&v| v).count(), 180_444);
        let radius = 2048.0 / std::f64::consts::TAU;
        let limb = radius * (768.0 / (768.0 + 2.0 * radius)).sqrt();
        let circle = (0..512 * 512).filter(|i| ((i % 512) as f64 - 255.5).hypot((i / 512) as f64 - 255.5) <= limb);
        assert_eq!(circle.count(), 180_544);
        assert!(
            (0..512 * 512)
                .filter(|&i| disk[i])
                .all(|i| ((i % 512) as f64 - 255.5).hypot((i / 512) as f64 - 255.5) <= limb)
        );
        // The outline turns with the bearing: a quarter turn of this view maps it onto itself.
        let turned = covered(View { bearing: 90.0, ..view });
        assert!((0..512 * 512).all(|i| disk[i] == turned[(511 - i % 512) * 512 + i / 512]));
        // Away from the horizon nothing changes.
        assert!(covered(View { zoom: 6.0, ..view }).iter().all(|&v| v));
        // A margin is drawn and cropped away: the outline stays where it is.
        for zoom in [1.0, 2.0, 2.9] {
            let plain = covered(View { zoom, ..view });
            let padded = covered(View { zoom, margin: 40, ..view });
            assert_eq!(plain.len(), padded.len());
            assert_eq!(plain.iter().zip(&padded).filter(|(a, b)| a != b).count(), 0, "zoom {zoom}");
        }
        let rotated = View { zoom: 2.0, bearing: 37.0, width: 256, height: 256, pixel_ratio: 2.0, ..view };
        assert_eq!(covered(rotated), covered(View { margin: 32, ..rotated }));
    }

    #[test]
    fn globe_zoom_releases_previous_camera_geometry() {
        use render::BucketKey;
        let style = r#"{"version":8,"projection":{"type":"globe"},
            "sources":{"g":{"type":"geojson","data":{"type":"Polygon",
                "coordinates":[[[139,33],[142,33],[142,36],[139,36],[139,33]]]}}},
            "layers":[
                {"id":"fill","type":"fill","source":"g"},
                {"id":"round","type":"fill","source":"g","paint":{"fill-rounded-corner-distance":10000}},
                {"id":"line","type":"line","source":"g"},
                {"id":"label","type":"symbol","source":"g","layout":{"icon-image":"missing"}}
            ]}"#;
        let view = View {
            center: [140.57, 34.32],
            zoom: 2.87,
            width: 128,
            height: 96,
            tiled: false,
            ..View::tile(2, 3, 1, 128)
        };
        let mut r = Renderer::new(style, view).unwrap();
        let mut symbol = None;
        for delta in [0., 0.04, 0.08, 0.03, -0.03, -0.07, 0.] {
            let camera = View { zoom: view.zoom + delta, ..view };
            r.set_view(camera);
            assert!(r.needs().is_empty());
            let pixels = r.render().unwrap();
            assert!(pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
            let mut fresh = Renderer::new(style, camera).unwrap();
            assert!(fresh.needs().is_empty());
            assert!(pixels == fresh.render().unwrap());
            let mut count = [0; 3];
            for buckets in r.sources["g"].buckets.borrow().values() {
                for (key, bucket) in buckets.borrow().iter() {
                    count[match key {
                        BucketKey::Geometry { .. } | BucketKey::Globe { .. } => 0,
                        BucketKey::RoundedFill { .. } => 1,
                        BucketKey::Symbol { .. } => {
                            let first = symbol.get_or_insert_with(|| Rc::clone(bucket));
                            assert!(Rc::ptr_eq(first, bucket));
                            2
                        }
                    }] += 1;
                }
            }
            assert_eq!(count, [2, 1, 1], "zoom {}", camera.zoom);
        }
    }

    #[test]
    fn globe_cameras_share_buckets_inside_the_horizon() {
        use render::BucketKey;
        // Large and small shapes in every part of the world, some with holes.
        let mut features = Vec::new();
        for (i, lng) in (-180..180).step_by(30).enumerate() {
            for (j, lat) in (-80..80).step_by(20).enumerate() {
                let ring = |inset: f64| {
                    let (w, s) = (lng as f64 + inset, lat as f64 + inset);
                    let (e, n) = (lng as f64 + 27. - inset, lat as f64 + 17. - inset);
                    serde_json::json!([[w, s], [e, s + 1.], [e - 2., n], [w + 3., n - 1.], [w, s]])
                };
                let rings = if (i + j) % 2 == 0 { vec![ring(0.), ring(5.)] } else { vec![ring(1.)] };
                features.push(serde_json::json!({"type": "Feature", "properties": {},
                    "geometry": {"type": "Polygon", "coordinates": rings}}));
            }
        }
        let style = serde_json::json!({
            "version": 8, "projection": {"type": "globe"},
            "sources": {"g": {"type": "geojson", "data": {"type": "FeatureCollection", "features": features}}},
            "layers": [
                {"id": "fill", "type": "fill", "source": "g",
                 "paint": {"fill-color": "#36a", "fill-opacity": 0.6, "fill-outline-color": "#123"}},
                {"id": "line", "type": "line", "source": "g", "paint": {"line-color": "#c42", "line-width": 3}}
            ]
        })
        .to_string();
        let view = |zoom, lng, lat, bearing| View {
            zoom,
            center: [lng, lat],
            bearing,
            width: 240,
            height: 240,
            tiled: false,
            ..View::tile(0, 0, 0, 512)
        };
        let shared = |r: &Renderer| {
            let cache = r.sources["g"].buckets.borrow();
            cache.values().any(|b| b.borrow().keys().any(|k| matches!(k, BucketKey::Globe { .. })))
        };
        let mut r = Renderer::new(&style, view(4., 10., 20., 0.)).unwrap();
        let mut reused = 0;
        // Pan and zoom so that tiles move toward, across and away from the horizon.
        for i in 0..60 {
            let t = i as f64;
            let camera = match i % 3 {
                0 => view(5. + (t * 0.1).sin(), 10. + t * 0.1, 20. + t * 0.1, 0.),
                1 => view(2.2 + (t * 0.3).sin(), 10. + t * 3., 60. - t * 2., t * 7.),
                _ => view(3.1, 170. + t * 0.5, -50. + t, 0.),
            };
            r.set_view(camera);
            cache_profile::record(|c| c.hits = 0);
            assert!(r.needs().is_empty());
            let pixels = r.render().unwrap();
            // Every camera here differs, so any cached bucket was shared.
            cache_profile::record(|c| reused += c.hits);
            let mut fresh = Renderer::new(&style, camera).unwrap();
            assert!(fresh.needs().is_empty());
            assert!(pixels == fresh.render().unwrap(), "camera {i}");
        }
        assert!(reused > 0 && shared(&r));
        // Mercator cannot use them, so they are released with the globe.
        r.set_view(view(13., 10., 20., 0.));
        assert!(!shared(&r));
    }

    #[test]
    fn globe_fill_redraw_keeps_subdivided_outline_vertices() {
        // A hole can make the triangulator skip collinear grid points. Subdivision
        // then adds vertices on the boundary, beyond the original ring vertices.
        let bytes = mvt::encode(&[mvt::Layer {
            name: "land".into(),
            extent: 8192,
            features: vec![mvt::Feature {
                id: None,
                ty: mvt::GeomType::Polygon,
                properties: Default::default(),
                geometry: mvt::Geometry::from_paths(vec![
                    vec![[0, 0], [8192, 0], [8192, 8192], [0, 8192], [0, 0]],
                    vec![[256, 256], [256, 768], [768, 768], [768, 256], [256, 256]],
                ]),
            }],
        }]);
        let style = r#"{"version":8,"projection":{"type":"globe"},
            "sources":{"v":{"type":"vector","tiles":["/{z}/{x}/{y}"]}},
            "layers":[{"id":"f","type":"fill","source":"v","source-layer":"land","paint":{"fill-antialias":false}}]}"#;
        let view = View { center: [0., 0.], tiled: false, ..View::tile(4, 8, 8, 512) };
        let mut renderer = Renderer::new(style, view).unwrap();
        for need in renderer.needs() {
            renderer.provide(&need.url, (need.url == "/4/8/8").then_some(&bytes[..]));
        }
        let first = renderer.render().unwrap();
        assert!(first.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
        assert!(first == renderer.render().unwrap());
    }

    #[test]
    fn globe_fill_redraw_and_edge_cache_match_fresh_renders() {
        // Exercises both on-map translucent globe fills (ring-outline scan) and horizon-crossing
        // fills (`edge_cache` keyed by screen mapping, tile wrap, and fill-translate).
        let style = r##"{
            "version": 8,
            "projection": {"type": "globe"},
            "sources": {
                "g": {
                    "type": "geojson",
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            {"type": "Feature", "properties": {"kind": "world"}, "geometry": {"type": "Polygon", "coordinates": [[[-180, -85], [180, -85], [180, 85], [-180, 85], [-180, -85]]]}},
                            {"type": "Feature", "properties": {"kind": "box"}, "geometry": {"type": "Polygon", "coordinates": [[[-30, -20], [30, -20], [30, 30], [-30, 30], [-30, -20]]]}}
                        ]
                    }
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#fff"}},
                {"id": "world", "type": "fill", "source": "g", "filter": ["==", ["get", "kind"], "world"], "paint": {"fill-color": "#2266cc", "fill-opacity": 0.6}},
                {"id": "world-shifted", "type": "fill", "source": "g", "filter": ["==", ["get", "kind"], "world"], "paint": {"fill-color": "#cc6622", "fill-opacity": 0.3, "fill-translate": [12, -8]}},
                {"id": "box", "type": "fill", "source": "g", "filter": ["==", ["get", "kind"], "box"], "paint": {"fill-color": "#0000ff", "fill-layer-opacity": 0.5}}
            ]
        }"##;
        let views = [
            View {
                center: [0.0, 0.0],
                zoom: 1.0,
                bearing: 0.0,
                width: 256,
                height: 256,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            },
            // Same camera redraw (hits both ring-outline scan and edge_cache).
            View {
                center: [0.0, 0.0],
                zoom: 1.0,
                bearing: 0.0,
                width: 256,
                height: 256,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            },
            // Bearing, margin, DPR, and polar camera shifts must invalidate edge_cache cleanly.
            View {
                center: [0.0, 0.0],
                zoom: 1.0,
                bearing: 35.0,
                width: 256,
                height: 256,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            },
            View {
                center: [0.0, 0.0],
                zoom: 1.0,
                bearing: 35.0,
                width: 256,
                height: 256,
                pixel_ratio: 1.0,
                margin: 24,
                tiled: false,
            },
            View {
                center: [0.0, 0.0],
                zoom: 1.0,
                bearing: 35.0,
                width: 128,
                height: 128,
                pixel_ratio: 2.0,
                margin: 0,
                tiled: false,
            },
            View {
                center: [0.0, 85.0],
                zoom: 0.5,
                bearing: 0.0,
                width: 256,
                height: 256,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            },
        ];
        let mut reused = Renderer::new(style, views[0]).unwrap();
        for (i, &v) in views.iter().enumerate() {
            reused.set_view(v);
            let got = reused.render().unwrap();
            let expected = Renderer::new(style, v).unwrap().render().unwrap();
            assert_eq!(got, expected, "view {i} diverged from fresh render");
        }
    }

    #[test]
    fn moved_edge_triangles_match_fresh_renders() {
        use projection::test_crs::{WGS84, projected};
        // Land across the edge of the map, and the antimeridian.
        let style = r##"{"version": 8, "sources": {"g": {"type": "geojson", "data": {"type": "FeatureCollection", "features": [
            {"type": "Feature", "properties": {}, "geometry": {"type": "Polygon", "coordinates": [[[-178, -80], [178, -80], [178, 80], [60, 30], [-178, 80], [-178, -80]]]}},
            {"type": "Feature", "properties": {}, "geometry": {"type": "Polygon", "coordinates": [[[150, -20], [210, -20], [210, 30], [150, 30], [150, -20]]]}}
        ]}}}, "layers": [
            {"id": "a", "type": "fill", "source": "g", "paint": {"fill-color": "#2266cc", "fill-opacity": 0.6}},
            {"id": "b", "type": "fill", "source": "g", "paint": {"fill-color": "#cc6622", "fill-opacity": 0.3, "fill-translate": [12, -8]}}
        ]}"##;
        for (method, lat) in [
            ("Orthographic", Some(35.0)),
            ("Azimuthal Equidistant", Some(30.0)),
            ("Lambert Azimuthal Equal Area", Some(-20.0)),
            ("Gnomonic", Some(40.0)),
            ("Robinson", None),
        ] {
            let mut params = vec![("Longitude of natural origin", 40.0)];
            params.extend(lat.map(|v| ("Latitude of natural origin", v)));
            let projjson = projected(method, WGS84, &params);
            // Pans, then a zoom, a bearing and pans with it, ending at a zoom too slow to notice in one step.
            let view = |[x, y]: [f64; 2], half: f64, bearing: f64| reproject::ProjectedView {
                projjson: projjson.clone(),
                bbox: [x - half, y - half, x + half, y + half],
                bearing,
                width: 96,
                height: 96,
                pixel_ratio: 1.0,
                margin: 4,
                tiled: false,
            };
            let mut views = vec![
                view([0.0, 0.0], 9e6, 0.0),
                view([1.2345e6, -7.7e5], 9e6, 0.0),
                view([3.1e6, 2.3e6], 9e6, 0.0),
                view([3.1e6, 2.3e6], 7e6, 0.0),
                view([3.1e6, 2.3e6], 7e6, 25.0),
                view([-2.0e6, 1.1e6], 7e6, 25.0),
            ];
            if method == "Orthographic" {
                views.extend((1..=20).map(|i| view([-2.0e6, 1.1e6], 7e6 * (1.0 + 2e-5 * i as f64), 25.0)));
            }
            let start = View::tile(0, 0, 0, 96);
            let mut reused = Renderer::new(style, start).unwrap();
            let last = views.len() - 1;
            for (i, v) in views.iter().enumerate() {
                reused.set_projected_view(v).unwrap();
                let got = reused.render().unwrap();
                if i > 5 && i != last {
                    continue;
                }
                let mut fresh = Renderer::new(style, start).unwrap();
                fresh.set_projected_view(v).unwrap();
                let expected = fresh.render().unwrap();
                let off = got.iter().zip(&expected).map(|(a, b)| a.abs_diff(*b)).max();
                assert!(off <= Some(1), "{method} view {i}: {off:?}");
            }
        }
    }

    #[test]
    fn style_globe_projection_renders_disk_and_transitions_to_mercator() {
        let globe_style = r##"{
            "version": 8,
            "projection": { "type": "globe" },
            "sources": {},
            "layers": [{ "id": "bg", "type": "background", "paint": { "background-color": "#00ff00" } }]
        }"##;
        let view = |zoom: f64| View {
            center: [0.0, 0.0],
            zoom,
            bearing: 0.0,
            width: 128,
            height: 128,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(globe_style, view(0.0)).unwrap();
        assert_eq!(r.style.globeness(0.0), 1.0);
        assert!((r.style.globeness(11.5) - 0.5).abs() < 1e-9);
        assert_eq!(r.style.globeness(12.0), 0.0);

        // At zoom 0, globe renders a circular disk inside 128x128: center is green, corner is transparent.
        let img = r.render().unwrap();
        fn px(buf: &[u8], x: usize, y: usize) -> &[u8] {
            &buf[(y * 128 + x) * 4..][..4]
        }
        assert_eq!(px(&img, 64, 64), [0, 255, 0, 255]);
        assert_eq!(px(&img, 0, 0), [0, 0, 0, 0]);

        // At zoom 13, `"globe"` transitions to flat Web Mercator: corners are green too.
        r.set_view(view(13.0));
        let merc = r.render().unwrap();
        assert_eq!(px(&merc, 64, 64), [0, 255, 0, 255]);
        assert_eq!(px(&merc, 0, 0), [0, 255, 0, 255]);

        // Explicit `set_projected_view` overrides style globe, and `set_view` restores it.
        let crs = projection::test_crs::projected("Mercator (variant A)", projection::test_crs::WGS84, &[]);
        let pv = reproject::ProjectedView::fit(&crs, [-1e6, -1e6, 1e6, 1e6], 128, 1.0, 0);
        r.set_projected_view(&pv).unwrap();
        let proj = r.render().unwrap();
        assert_eq!(px(&proj, 0, 0), [0, 255, 0, 255]);

        r.set_view(view(0.0));
        let back = r.render().unwrap();
        assert_eq!(px(&back, 64, 64), [0, 255, 0, 255]);
        assert_eq!(px(&back, 0, 0), [0, 0, 0, 0]);

        // `"vertical-perspective"` stays spherical at every zoom.
        let vp_style = globe_style.replace("\"globe\"", "\"vertical-perspective\"");
        let vp = Renderer::new(&vp_style, view(13.0)).unwrap();
        assert_eq!(vp.style.globeness(13.0), 1.0);
    }

    /// Encode a synthetic solid SDF glyph PBF range containing `chars`, without external font fixtures.
    use crate::camera::synthetic_glyph_range;

    #[test]
    fn coverage_limits_geojson_maxzoom_and_tile_size() {
        // GeoJSON maxzoom >= 64 must not overflow shift arithmetic during index construction or rendering.
        let geo_style = r#"{
            "version": 8,
            "sources": {
                "g": {
                    "type": "geojson",
                    "maxzoom": 64,
                    "data": {"type": "Point", "coordinates": [0, 0]}
                }
            },
            "layers": [{"id": "c", "type": "circle", "source": "g"}]
        }"#;
        let mut r = Renderer::new(geo_style, View::tile(0, 0, 0, 64)).unwrap();
        assert_eq!(r.render().unwrap().len(), 64 * 64 * 4);

        // Sub-pixel tileSize falls back to 512 px; z=30 with 256 px tiles on the antimeridian stays
        // clamped to MAX_TILE_ZOOM (30) and covers 4 tiles across both sides of the antimeridian.
        for size in [0.0, 0.5] {
            let src =
                VmSource::from_json(serde_json::json!({"type":"vector","tiles":["/{z}/{x}/{y}"], "tileSize":size}));
            assert_eq!(TileJson::resolve(src.tiled().unwrap(), None).tile_size, 512.0);
        }

        let tiled_style = r#"{
            "version": 8,
            "sources": {"v": {"type": "vector", "tiles": ["/{z}/{x}/{y}"], "tileSize": 256, "maxzoom": 64}},
            "layers": [{"id": "f", "type": "fill", "source": "v", "source-layer": "l"}]
        }"#;
        let view = View {
            center: [180.0, 0.0],
            zoom: 30.0,
            bearing: 0.0,
            width: 256,
            height: 256,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut tr = Renderer::new(tiled_style, view).unwrap();
        tr.set_max_zoom(30.0);
        tr.set_view(view);
        let tiles = tr.covering(&tr.sources["v"]);
        assert_eq!(tiles.len(), 4);
        assert!(tiles.iter().all(|t| t.canonical.z == tile::MAX_TILE_ZOOM));
        assert_eq!(tiles.iter().filter(|t| t.wrap == 0).count(), 2);
        assert_eq!(tiles.iter().filter(|t| t.wrap == 1).count(), 2);
    }

    #[test]
    fn line_labels_ignore_variable_point_anchors() {
        let range = synthetic_glyph_range(&['A'], 12, 12, -10, 14);
        let render = |placement: &str, extra_layout: serde_json::Value| -> Vec<u8> {
            let mut layout = serde_json::json!({
                "symbol-placement": placement,
                "text-field": "AAA",
                "text-font": ["Test Font"],
                "text-size": 24,
                "text-allow-overlap": true
            });
            if let Some(obj) = extra_layout.as_object() {
                for (k, v) in obj {
                    layout[k] = v.clone();
                }
            }
            let style = serde_json::json!({
                "version": 8,
                "glyphs": "/glyphs/{fontstack}/{range}",
                "sources": {
                    "line": {
                        "type": "geojson",
                        "data": {
                            "type": "Feature",
                            "properties": {},
                            "geometry": {"type": "LineString", "coordinates": [[-90.0, 0.0], [90.0, 0.0]]}
                        }
                    }
                },
                "layers": [{
                    "id": "labels",
                    "type": "symbol",
                    "source": "line",
                    "layout": layout,
                    "paint": {"text-color": "#ff0000"}
                }]
            });
            let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 256)).unwrap();
            assert_eq!(r.needs().into_iter().map(|n| n.url).collect::<Vec<_>>(), ["/glyphs/Test Font/0-255"]);
            r.provide("/glyphs/Test Font/0-255", Some(&range));
            assert!(r.needs().is_empty());
            r.render().unwrap()
        };

        for placement in ["line", "line-center"] {
            let baseline = render(placement, serde_json::json!({}));
            let lit = baseline.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
            assert!(lit > 0, "{placement}: baseline line label drew no pixels");

            let with_var_anchor =
                render(placement, serde_json::json!({"text-variable-anchor": ["top", "bottom", "left", "right"]}));
            assert_eq!(with_var_anchor, baseline, "{placement}: text-variable-anchor hid or altered line label");

            let with_var_offset = render(
                placement,
                serde_json::json!({"text-variable-anchor-offset": ["top", [0, 1], "bottom", [0, -1]]}),
            );
            assert_eq!(with_var_offset, baseline, "{placement}: text-variable-anchor-offset hid or altered line label");
        }
    }

    #[test]
    fn forced_edge_label_picks_writing_mode_in_order() {
        let range = synthetic_glyph_range(&['中'], 10, 10, -10, 12);
        let render = |modes: &[&str]| -> Vec<u8> {
            let style = serde_json::json!({
                "version": 8,
                "glyphs": "/glyphs/{fontstack}/{range}",
                "sources": {
                    "pt": {
                        "type": "geojson",
                        "data": {"type": "Point", "coordinates": [-150.0, 0.0]}
                    }
                },
                "layers": [{
                    "id": "labels",
                    "type": "symbol",
                    "source": "pt",
                    "layout": {
                        "text-field": "中中",
                        "text-font": ["Test Font"],
                        "text-size": 24,
                        "text-padding": 64,
                        "text-allow-overlap": true,
                        "symbol-avoid-edges": true,
                        "text-writing-mode": modes
                    },
                    "paint": {"text-color": "#000000"}
                }]
            });
            let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 512)).unwrap();
            let urls: Vec<String> = r.needs().into_iter().map(|n| n.url).collect();
            assert_eq!(urls.len(), 1);
            r.provide(&urls[0], Some(&range));
            assert!(r.needs().is_empty());
            r.render().unwrap()
        };

        let horiz_only = render(&["horizontal"]);
        let vert_only = render(&["vertical"]);
        let horiz_lit = horiz_only.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
        let vert_lit = vert_only.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
        assert!(horiz_lit > 0 && vert_lit > 0);
        assert_ne!(horiz_only, vert_only);

        // When neither orientation fits inside the tile edges under text-allow-overlap + symbol-avoid-edges,
        // pick the first writing mode in text-writing-mode order rather than drawing both simultaneously.
        assert_eq!(render(&["horizontal", "vertical"]), horiz_only);
        assert_eq!(render(&["vertical", "horizontal"]), vert_only);
    }

    fn raster_fade_fixture(duration: Option<f64>) -> (String, Vec<u8>, Vec<u8>, View) {
        let mut paint = serde_json::Map::new();
        if let Some(d) = duration {
            paint.insert("raster-fade-duration".into(), serde_json::json!(d));
        }
        let style = serde_json::json!({
            "version": 8,
            "sources": {
                "r": { "type": "raster", "tiles": ["/tile/{z}/{x}/{y}"], "tileSize": 512, "maxzoom": 1 }
            },
            "layers": [{ "id": "r", "type": "raster", "source": "r", "paint": paint }]
        })
        .to_string();
        let red = encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap();
        let blue = encode_png(&[0, 0, 255, 255].repeat(16), 4, 4).unwrap();
        let view = View {
            center: [-90.0, 60.0],
            zoom: 0.0,
            bearing: 0.0,
            width: 128,
            height: 128,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        (style, red, blue, view)
    }

    #[test]
    fn raster_crossfade_survives_retained_frames_and_offscreen_edits() {
        let (style, red, blue, view) = raster_fade_fixture(Some(300.0));
        let mut style: serde_json::Value = serde_json::from_str(&style).unwrap();
        let point = |lon: f64| {
            serde_json::json!({
                "type": "Feature", "id": 1, "properties": {},
                "geometry": {"type": "Point", "coordinates": [lon, 60.0]}
            })
        };
        style["sources"]["s"] = serde_json::json!({
            "type": "geojson", "data": {"type": "FeatureCollection", "features": [point(50.0)]}
        });
        style["layers"].as_array_mut().unwrap().push(serde_json::json!({
            "type": "circle", "source": "s", "id": "dot", "paint": {"circle-radius": 3}
        }));

        // Enable retention, then either zoom immediately or first redraw zero or two rectangles.
        let style = style.to_string();
        for (start, next) in [(60.0, None), (60.0, Some((70.0, 0))), (-115.0, Some((-65.0, 2)))] {
            let mut r = Renderer::new(&style, view).unwrap();
            assert_eq!(r.needs().len(), 1);
            r.provide("/tile/0/0/0", Some(&red));
            r.render_frame_ms(0, Some(0.0), 0.0).unwrap();
            r.update_geojson("s", &[point(start)], &[]).unwrap();
            r.render_frame_ms(0, Some(100.0), 0.0).unwrap();
            assert!(r.retained_frame.is_some());
            if let Some((lon, count)) = next {
                r.update_geojson("s", &[point(lon)], &[]).unwrap();
                assert_eq!(r.retained_frame.as_ref().unwrap().dirty.as_ref().unwrap().len(), count);
                r.render_frame_ms(0, Some(200.0), 0.0).unwrap();
            }
            r.set_view(View { zoom: 1.0, ..view });
            assert_eq!(r.needs().len(), 1);
            r.provide("/tile/1/0/0", Some(&blue));
            for (ms, expected, pending) in
                [(500.0, [255, 0, 0, 255], true), (650.0, [128, 0, 128, 255], true), (801.0, [0, 0, 255, 255], false)]
            {
                let (pixels, animate) = r.render_frame_ms(0, Some(ms), 0.0).unwrap();
                assert_eq!(pixels.as_chunks::<4>().0[64 * 128 + 64], expected, "next={next:?} ms={ms}");
                assert_eq!(animate, pending, "next={next:?} ms={ms}");
                assert_eq!(r.retained_frame.is_some(), !pending, "next={next:?} ms={ms}");
            }
        }
    }

    #[test]
    fn raster_crossfade_matches_gl_js_curve_and_cleans_up() {
        for (duration, symbol_fade_duration) in [(Some(300.0), 180.0), (None, 180.0), (Some(300.0), 0.0)] {
            let (style, red, blue, view) = raster_fade_fixture(duration);
            let mut r = Renderer::new(&style, view).unwrap();
            let center = |rgba: &[u8]| rgba.as_chunks::<4>().0[64 * 128 + 64];

            // Load and display parent tile (0/0/0) at zoom 0.
            assert_eq!(r.needs(), [Resource { url: "/tile/0/0/0".into() }]);
            r.provide("/tile/0/0/0", Some(&red));
            let (parent, animated) = r.render_frame_ms(0, Some(0.0), symbol_fade_duration).unwrap();
            assert_eq!(center(&parent), [255, 0, 0, 255]);
            assert!(!animated);

            // Zoom to 1 while child tile (1/0/0) is still pending: parent red shows as fallback.
            r.set_view(View { zoom: 1.0, ..view });
            assert_eq!(r.needs(), [Resource { url: "/tile/1/0/0".into() }]);
            let (pending, animated) = r.render_frame_ms(0, Some(500.0), symbol_fade_duration).unwrap();
            assert_eq!(center(&pending), [255, 0, 0, 255]);
            assert!(!animated);

            // Child arrives at t = 500 ms: crossfade over 300 ms independently of symbolFadeDuration.
            r.provide("/tile/1/0/0", Some(&blue));
            assert!(r.needs().is_empty());

            let expected = [
                (0.0, [255u8, 0, 0, 255], true),
                (75.0, [191, 0, 64, 255], true),
                (150.0, [128, 0, 128, 255], true),
                (225.0, [64, 0, 191, 255], true),
                (301.0, [0, 0, 255, 255], false),
            ];
            for (dt, want, want_animated) in expected {
                let (frame, animated) = r.render_frame_ms(0, Some(500.0 + dt), symbol_fade_duration).unwrap();
                let got = center(&frame);
                assert_eq!(animated, want_animated, "duration={duration:?} symbol_fade={symbol_fade_duration} dt={dt}");
                for ch in 0..4 {
                    assert!(
                        got[ch].abs_diff(want[ch]) <= 1,
                        "duration={duration:?} symbol_fade={symbol_fade_duration} dt={dt}: got={got:?} want={want:?}"
                    );
                }
            }
            // Completed fade entries are cleaned up; symbol fades remain unallocated when duration == 0.
            assert!(r.raster_fades.as_ref().unwrap().active.is_empty());
            if symbol_fade_duration == 0.0 {
                assert!(r.fades.is_none());
            }
        }
    }

    #[test]
    fn raster_zoom_out_reverses_smoothly_and_settles() {
        let (style, red, blue, view) = raster_fade_fixture(Some(400.));
        let mut r = Renderer::new(&style, View { zoom: 1., ..view }).unwrap();
        let sample = |r: &mut Renderer, ms| {
            let (pixels, pending) = r.render_frame_ms(0, Some(ms), 0.).unwrap();
            (pixels.as_chunks::<4>().0[64 * 128 + 64], pending)
        };
        r.needs();
        r.provide("/tile/1/0/0", Some(&blue));
        assert_eq!(sample(&mut r, 0.), ([0, 0, 255, 255], false));
        r.set_view(view);
        assert_eq!(sample(&mut r, 100.), ([0, 0, 255, 255], false));
        r.provide("/tile/0/0/0", Some(&red));
        assert_eq!(sample(&mut r, 200.), ([0, 0, 255, 255], true));
        r.set_view(View { zoom: 1., ..view });
        assert_eq!(sample(&mut r, 200.), ([0, 0, 255, 255], false));
        r.set_view(view);
        assert_eq!(sample(&mut r, 200.), ([0, 0, 255, 255], true));
        assert_eq!(sample(&mut r, 300.), ([64, 0, 191, 255], true));
        r.set_view(View { zoom: 1., ..view });
        assert_eq!(sample(&mut r, 300.), ([64, 0, 191, 255], true));
        assert_eq!(sample(&mut r, 400.), ([0, 0, 255, 255], false));
        r.set_view(view);
        assert_eq!(sample(&mut r, 500.), ([0, 0, 255, 255], true));
        let mid = sample(&mut r, 700.);
        assert_eq!(mid, ([128, 0, 128, 255], true));
        assert_eq!(sample(&mut r, 700.), mid);
        assert_eq!(sample(&mut r, 900.), ([255, 0, 0, 255], false));
        assert_eq!(sample(&mut r, 901.), ([255, 0, 0, 255], false));
        assert!(r.raster_fades.as_ref().unwrap().rendered[&0].departing.is_empty());
        r.set_view(View { zoom: 1., ..view });
        assert_eq!(sample(&mut r, 1000.), ([255, 0, 0, 255], true));
        assert_eq!(sample(&mut r, 1100.), ([191, 0, 64, 255], true));
        r.set_view(view);
        assert_eq!(sample(&mut r, 1100.), ([191, 0, 64, 255], true));
        assert_eq!(sample(&mut r, 1200.), ([255, 0, 0, 255], false));
    }

    #[test]
    fn raster_zoom_out_does_not_fade_a_child_from_an_old_pan() {
        let (style, red, blue, view) = raster_fade_fixture(Some(400.));
        let mut r = Renderer::new(&style, View { zoom: 1., ..view }).unwrap();
        r.needs();
        r.provide("/tile/1/0/0", Some(&blue));
        r.render_frame_ms(0, Some(0.), 0.).unwrap();
        r.set_view(View { center: [90., 60.], zoom: 1., ..view });
        r.needs();
        r.provide("/tile/1/1/0", Some(&blue));
        r.render_frame_ms(0, Some(10.), 0.).unwrap();
        r.set_view(View { center: [0., 60.], ..view });
        r.needs();
        r.provide("/tile/0/0/0", Some(&red));
        let (pixels, pending) = r.render_frame_ms(0, Some(20.), 0.).unwrap();
        assert!(pending);
        let row = &pixels.as_chunks::<4>().0[64 * 128..65 * 128];
        assert!(row[..64].iter().all(|p| *p == [255, 0, 0, 255]));
        assert!(row[64..].iter().all(|p| *p == [0, 0, 255, 255]));
    }

    #[test]
    fn raster_zoom_out_does_not_evict_children_before_the_fade() {
        let (style, red, blue, view) = raster_fade_fixture(Some(400.));
        let mut style: serde_json::Value = serde_json::from_str(&style).unwrap();
        style["sources"]["r"]["maxzoom"] = serde_json::json!(4);
        let view = View { width: 1280, height: 1280, center: [0., 0.], pixel_ratio: 0.25, ..view };
        for depth in [1., 2.] {
            let mut r = Renderer::new(&style.to_string(), View { zoom: 2. + depth, ..view }).unwrap();
            let children = r.needs();
            assert!(children.len() > MAX_CACHED_TILES);
            for resource in children {
                r.provide(&resource.url, Some(&blue));
            }
            let (start, _) = r.render_frame_ms(0, Some(0.), 0.).unwrap();
            r.set_view(View { zoom: 2., ..view });
            for resource in r.needs() {
                r.provide(&resource.url, Some(&red));
            }
            let (first, pending) = r.render_frame_ms(0, Some(100.), 0.).unwrap();
            assert!(pending);
            let center = |pixels: &[u8]| pixels.as_chunks::<4>().0[160 * 320 + 160];
            assert_eq!(center(&start), [0, 0, 255, 255]);
            assert_eq!(center(&first), center(&start));
            // All 16 previously visible tiles cover the middle of the new
            // view, including corners that would be evicted first.
            for y in [128, 191] {
                for x in [128, 191] {
                    assert_eq!(first.as_chunks::<4>().0[y * 320 + x], [0, 0, 255, 255]);
                }
            }
            let (end, pending) = r.render_frame_ms(0, Some(500.), 0.).unwrap();
            assert!(!pending);
            assert_eq!(center(&end), [255, 0, 0, 255]);
        }
    }

    #[test]
    fn raster_crossfade_zero_duration_switches_immediately() {
        let (style, red, blue, view) = raster_fade_fixture(Some(0.0));
        let mut r = Renderer::new(&style, view).unwrap();
        let center = |rgba: &[u8]| rgba.as_chunks::<4>().0[64 * 128 + 64];

        r.needs();
        r.provide("/tile/0/0/0", Some(&red));
        let (parent, animated) = r.render_frame_ms(0, Some(0.0), 180.0).unwrap();
        assert_eq!(center(&parent), [255, 0, 0, 255]);
        assert!(!animated);

        r.set_view(View { zoom: 1.0, ..view });
        r.needs();
        let (pending, animated) = r.render_frame_ms(0, Some(500.0), 180.0).unwrap();
        assert_eq!(center(&pending), [255, 0, 0, 255]);
        assert!(!animated);

        r.provide("/tile/1/0/0", Some(&blue));
        let (arrived, animated) = r.render_frame_ms(0, Some(500.0), 180.0).unwrap();
        assert_eq!(center(&arrived), [0, 0, 255, 255]);
        assert!(!animated);
        assert!(r.raster_fades.as_ref().unwrap().active.is_empty());
    }

    fn active_raster_fade() -> (Renderer, String) {
        let (style, red, blue, view) = raster_fade_fixture(Some(300.0));
        let mut r = Renderer::new(&style, view).unwrap();
        r.needs();
        r.provide("/tile/0/0/0", Some(&red));
        r.render_frame_ms(0, Some(0.0), 0.0).unwrap();
        r.set_view(View { zoom: 1.0, ..view });
        r.needs();
        r.render_frame_ms(0, Some(500.0), 0.0).unwrap();
        r.provide("/tile/1/0/0", Some(&blue));
        assert!(r.render_frame_ms(0, Some(500.0), 0.0).unwrap().1);

        (r, style)
    }

    #[test]
    fn moving_raster_preserves_its_crossfade() {
        let (style, red, blue, view) = raster_fade_fixture(Some(300.0));
        let mut doc: J = serde_json::from_str(&style).unwrap();
        doc["layers"].as_array_mut().unwrap().push(serde_json::json!({
            "id":"hidden", "type":"background", "layout":{"visibility":"none"}
        }));
        let mut r = Renderer::new(&doc.to_string(), view).unwrap();
        r.needs();
        r.provide("/tile/0/0/0", Some(&red));
        r.render_frame_ms(0, Some(0.0), 0.0).unwrap();
        r.set_view(View { zoom: 1.0, ..view });
        r.needs();
        r.render_frame_ms(0, Some(500.0), 0.0).unwrap();
        r.provide("/tile/1/0/0", Some(&blue));
        assert!(r.render_frame_ms(0, Some(500.0), 0.0).unwrap().1);
        let before = r.render_frame_ms(0, Some(600.0), 0.0).unwrap();
        r.apply_layer_edits([LayerEdit::move_layer("r", None)]).unwrap();
        assert!(r.raster_fades.as_ref().unwrap().active.keys().any(|(i, _)| *i == 1));
        assert!(before == r.render_frame_ms(0, Some(600.0), 0.0).unwrap());
    }

    #[test]
    fn strict_validation_covers_what_compilation_tolerates() {
        let style = |source: J, color: &str| {
            serde_json::json!({
                "version": 8, "sources": {"s": source},
                "layers": [{"id": "dot", "type": "circle", "source": "s", "paint": {"circle-color": color}}],
            })
            .to_string()
        };
        let data = |coordinates: J| serde_json::json!({"type": "geojson", "data": {"type": "Point", "coordinates": coordinates}});
        let point = data(serde_json::json!([0, 0]));
        CompiledStyle::validate(&style(point.clone(), "red")).unwrap();
        let bad = [
            style(point.clone(), "nope"),
            style(data(serde_json::json!([0])), "red"),
            style(serde_json::json!({"type": "geojson"}), "red"),
            style(point, "red").replace(r#""source":"s""#, r#""source":"missing""#),
        ];
        for json in bad {
            assert!(CompiledStyle::validate(&json).is_err(), "{json}");
            CompiledStyle::compile(&json).unwrap();
        }
    }

    #[test]
    fn set_style_keeps_a_raster_fade_while_its_layer_and_tiles_remain() {
        let (mut r, style) = active_raster_fade();
        let halfway = r.render_frame_ms(0, Some(650.0), 0.0).unwrap();
        assert!(halfway.1);
        let edit = |change: &dyn Fn(&mut J)| {
            let mut doc: J = serde_json::from_str(&style).unwrap();
            change(&mut doc);
            doc.to_string()
        };
        let draw = |next: &str| {
            let (mut r, _) = active_raster_fade();
            r.set_style(next).unwrap();
            r.needs();
            r.render_frame_ms(0, Some(650.0), 0.0).unwrap()
        };
        let kept = [
            style.clone(),
            edit(&|doc| doc["name"] = "renamed".into()),
            // The layer moves to another index.
            edit(&|doc| {
                let hidden = serde_json::json!({"id":"hidden", "type":"background", "layout":{"visibility":"none"}});
                doc["layers"].as_array_mut().unwrap().insert(0, hidden);
            }),
        ];
        for next in kept {
            assert!(draw(&next) == halfway, "{next}");
        }

        // A new layer identity or new tiles must not blend with the old picture.
        let renamed = edit(&|doc| {
            for layer in doc["layers"].as_array_mut().unwrap() {
                layer["id"] = format!("{}-next", layer["id"].as_str().unwrap()).into();
            }
        });
        let (settled, pending) = draw(&renamed);
        assert!(!pending);
        assert_eq!(settled.as_chunks::<4>().0[64 * 128 + 64], [0, 0, 255, 255]);
        let moved = edit(&|doc| {
            for source in doc["sources"].as_object_mut().unwrap().values_mut() {
                source["tiles"] = serde_json::json!(["/other/{z}/{x}/{y}"]);
            }
        });
        let (mut r, _) = active_raster_fade();
        r.set_style(&moved).unwrap();
        assert!(!r.needs().is_empty());
        let fades = r.raster_fades.as_ref().unwrap();
        assert!(fades.active.is_empty() && fades.rendered.values().all(|h| h.visible.is_empty()));
    }

    #[test]
    fn legacy_frame_clock_clears_an_active_raster_fade() {
        let (mut r, _) = active_raster_fade();
        let (settled, pending) = r.render_frame(0, Some(1.0)).unwrap();
        assert!(!pending);
        assert_eq!(settled.as_chunks::<4>().0[64 * 128 + 64], [0, 0, 255, 255]);
        assert!(r.raster_fades.is_none());
    }

    #[test]
    fn static_and_tiled_renders_never_fade_rasters() {
        let (style, red, blue, view) = raster_fade_fixture(Some(300.0));
        let center = |rgba: &[u8]| rgba.as_chunks::<4>().0[64 * 128 + 64];

        // Static render() never fades even after rendering the parent tile.
        let mut r = Renderer::new(&style, view).unwrap();
        r.needs();
        r.provide("/tile/0/0/0", Some(&red));
        assert_eq!(center(&r.render().unwrap()), [255, 0, 0, 255]);
        r.set_view(View { zoom: 1.0, ..view });
        r.needs();
        r.provide("/tile/1/0/0", Some(&blue));
        assert_eq!(center(&r.render().unwrap()), [0, 0, 255, 255]);
        assert!(r.raster_fades.is_none());

        // Static render() also resets an active render_frame fade sequence.
        let mut r = Renderer::new(&style, view).unwrap();
        r.needs();
        r.provide("/tile/0/0/0", Some(&red));
        r.render_frame_ms(0, Some(0.0), 0.0).unwrap();
        r.set_view(View { zoom: 1.0, ..view });
        r.needs();
        r.render_frame_ms(0, Some(500.0), 0.0).unwrap();
        r.provide("/tile/1/0/0", Some(&blue));
        assert_eq!(center(&r.render().unwrap()), [0, 0, 255, 255]);
        assert!(r.raster_fades.is_none());

        // Tiled views never fade even when drawn through render_frame().
        let tiled = View { tiled: true, ..view };
        let mut r = Renderer::new(&style, tiled).unwrap();
        r.needs();
        r.provide("/tile/0/0/0", Some(&red));
        let (parent, animated) = r.render_frame_ms(0, Some(0.0), 0.0).unwrap();
        assert_eq!(center(&parent), [255, 0, 0, 255]);
        assert!(!animated);
        r.set_view(View { zoom: 1.0, ..tiled });
        r.needs();
        r.provide("/tile/1/0/0", Some(&blue));
        let (child, animated) = r.render_frame_ms(0, Some(500.0), 0.0).unwrap();
        assert_eq!(center(&child), [0, 0, 255, 255]);
        assert!(!animated);
        assert!(r.raster_fades.is_none());
    }

    #[test]
    fn raster_crossfade_works_in_globe_direct_path_and_alongside_symbol_fade() {
        let style = serde_json::json!({
            "version": 8,
            "projection": { "type": "globe" },
            "sources": {
                "r": { "type": "raster", "tiles": ["/tile/{z}/{x}/{y}"], "tileSize": 512, "maxzoom": 1 }
            },
            "layers": [{ "id": "r", "type": "raster", "source": "r", "paint": { "raster-fade-duration": 300 } }]
        })
        .to_string();
        let red = encode_png(&[255, 0, 0, 255].repeat(16), 4, 4).unwrap();
        let blue = encode_png(&[0, 0, 255, 255].repeat(16), 4, 4).unwrap();
        let view = View {
            center: [-90.0, 45.0],
            zoom: 0.0,
            bearing: 0.0,
            width: 128,
            height: 128,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(&style, view).unwrap();
        let center = |rgba: &[u8]| rgba.as_chunks::<4>().0[64 * 128 + 64];

        r.needs();
        r.provide("/tile/0/0/0", Some(&red));
        let (parent, animated) = r.render_frame_ms(0, Some(0.0), 0.0).unwrap();
        assert_eq!(center(&parent), [255, 0, 0, 255]);
        assert!(!animated);

        r.set_view(View { zoom: 1.0, ..view });
        for res in r.needs() {
            if res.url == "/tile/1/0/0" {
                continue;
            }
            r.provide(&res.url, Some(&red));
        }
        let (pending, animated) = r.render_frame_ms(0, Some(500.0), 0.0).unwrap();
        assert_eq!(center(&pending), [255, 0, 0, 255]);
        assert!(!animated);

        r.provide("/tile/1/0/0", Some(&blue));
        for (dt, want, want_animated) in
            [(0.0, [255u8, 0, 0, 255], true), (150.0, [128, 0, 128, 255], true), (301.0, [0, 0, 255, 255], false)]
        {
            let (frame, animated) = r.render_frame_ms(0, Some(500.0 + dt), 0.0).unwrap();
            let got = center(&frame);
            assert_eq!(animated, want_animated, "globe dt={dt}");
            for ch in 0..4 {
                assert!(got[ch].abs_diff(want[ch]) <= 1, "globe dt={dt}: got={got:?} want={want:?}");
            }
        }
        assert!(r.raster_fades.as_ref().unwrap().active.is_empty());

        // A stationary symbol fade must not freeze an animating raster layer beneath it.
        for projection in ["mercator", "globe"] {
            check_raster_under_fading_symbol(projection, view, &red, &blue);
        }
    }

    fn check_raster_under_fading_symbol(projection: &str, view: View, red: &[u8], blue: &[u8]) {
        let mixed_style = serde_json::json!({
            "version": 8,
            "projection": { "type": projection },
            "sprite": "/sheet",
            "sources": {
                "r": { "type": "raster", "tiles": ["/tile/{z}/{x}/{y}"], "tileSize": 512, "maxzoom": 1 },
                "s": { "type": "geojson", "data": { "type": "Point", "coordinates": [-90.0, 60.0] } }
            },
            "layers": [
                { "id": "r", "type": "raster", "source": "r", "paint": { "raster-fade-duration": 300 } },
                { "id": "i", "type": "symbol", "source": "s", "minzoom": 1, "layout": { "icon-image": "dot" } }
            ]
        })
        .to_string();
        let view = View { center: [-90.0, 60.0], zoom: 0.0, ..view };
        let mut r = Renderer::new(&mixed_style, view).unwrap();
        r.needs();
        r.provide("/sheet.json", Some(br#"{"dot":{"x":0,"y":0,"width":4,"height":4,"pixelRatio":1}}"#));
        r.provide("/sheet.png", Some(&encode_png(&[255; 64], 4, 4).unwrap()));
        r.provide("/tile/0/0/0", Some(red));
        r.render_frame_ms(0, Some(0.0), 200.0).unwrap();
        r.set_view(View { zoom: 1.0, ..view });
        for res in r.needs() {
            if res.url != "/tile/1/0/0" {
                r.provide(&res.url, Some(red));
            }
        }
        r.render_frame_ms(0, Some(500.0), 200.0).unwrap();
        r.provide("/tile/1/0/0", Some(blue));
        let corner = |rgba: &[u8]| rgba.as_chunks::<4>().0[4 * 128 + 4];
        let (f0, a0) = r.render_frame_ms(0, Some(500.0), 200.0).unwrap();
        assert!(a0);
        assert_eq!(corner(&f0), [255, 0, 0, 255]);
        let (f1, a1) = r.render_frame_ms(0, Some(650.0), 200.0).unwrap();
        assert!(a1);
        assert!(r.fades.as_ref().unwrap().background.is_none());
        let got = corner(&f1);
        assert!(got[0].abs_diff(128) <= 1 && got[2].abs_diff(128) <= 1, "{got:?}");
        let (f2, a2) = r.render_frame_ms(0, Some(801.0), 200.0).unwrap();
        assert!(!a2);
        assert_eq!(corner(&f2), [0, 0, 255, 255]);
    }

    #[test]
    fn output_reservation_follows_the_static_base_until_resume_or_cancellation() {
        let view = View::tile(0, 0, 0, 128);
        let style = serde_json::json!({
            "version":8, "glyphs":"/{fontstack}/{range}",
            "sources":{"g":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
            "layers":[
                {"id":"bg","type":"background","paint":{"background-color":"red"}},
                {"id":"label","type":"symbol","source":"g",
                 "layout":{"text-field":"A","text-font":["Test Font"]}}
            ]
        })
        .to_string();
        let make = || {
            let mut r = Renderer::new(&style, view).unwrap();
            r.set_keep_buckets(false);
            r.set_external_glyphs(true);
            r
        };
        let mut first = make();
        assert!(first.needs().is_empty());
        let ptr = first.output_space.as_ref().unwrap().get().unwrap().pixels.as_ptr();
        let mut second = make();
        assert!(!second.prepare_base(), "the first renderer has already reserved output");
        assert!(first.prepare_base());
        assert_eq!(first.prepared_base.as_ref().unwrap().pixels.as_ptr(), ptr);
        assert!(!second.prepare_base(), "the same reservation now belongs to the pixels");
        first.provide_glyphs("Test Font", &[65], None);
        assert!(!second.prepare_base(), "delivery alone does not release the pixels");
        let reference = first.render().unwrap();
        assert!(second.prepare_base(), "resuming the first draw releases its reservation");
        assert!(!make().prepare_base());
        second.set_view(View { center: [20., 0.], ..view });
        let mut third = make();
        assert!(third.prepare_base(), "changing the view releases the old base");
        drop(third);
        let mut last = make();
        assert!(last.prepare_base(), "dropping a pending draw releases the reservation");
        last.provide_glyphs("Test Font", &[65], None);
        assert!(last.render().unwrap() == reference);
    }

    #[cfg(feature = "scene-capture")]
    #[test]
    fn cell_capture_skips_external_glyphs_and_pixel_only_prefixes() {
        let style = serde_json::json!({
            "version": 8, "glyphs": "/{fontstack}/{range}",
            "sources": {"g":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
            "layers": [
                {"id":"bg","type":"background"},
                {"id":"label","type":"symbol","source":"g","layout":{"text-field":"A"}}
            ]
        });
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 128)).unwrap();
        r.set_external_glyphs(true);
        assert!(r.prepare_base());
        r.enable_scene_capture();
        assert!(r.prepared_base.is_none());
        assert!(!r.prepare_base());
        assert_eq!(r.glyph_needs().len(), 1);
        r.set_text_cells(Some(TextCells {
            size: [4., 8.],
            measure: Box::new(|s| s.chars().map(|c| (c.len_utf8(), 1)).collect()),
        }));
        assert!(r.glyph_needs().is_empty());
        assert!(r.frame_needs().glyphs.is_empty());
        r.render().unwrap();
        let scene = r.take_scene().unwrap();
        assert!(scene.items.iter().any(|item| matches!(item, SceneItem::Background { .. })));
        assert!(scene.items.iter().any(|item| matches!(item, SceneItem::CellLabel { .. })));
        r.set_scene_capture(false);
        assert_eq!(r.glyph_needs().len(), 1);
    }

    #[test]
    fn static_base_survives_glyphs_but_not_a_new_view() {
        let mut style = serde_json::json!({
            "version":8, "glyphs":"/{fontstack}/{range}",
            "sources":{"g":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
            "layers":[
                {"id":"bg","type":"background","paint":{"background-color":"rgba(50,70,30,0.6)"}},
                {"id":"dot","type":"circle","source":"g","paint":{"circle-radius":20}},
                {"id":"label","type":"symbol","source":"g",
                 "layout":{"text-field":"A","text-font":["Test Font"],"text-allow-overlap":true}}
            ]
        });
        let make = |view: View, style: &serde_json::Value| {
            let mut r = Renderer::new(&style.to_string(), view).unwrap();
            r.set_external_glyphs(true);
            assert_eq!(r.glyph_needs().len(), 1);
            r
        };
        let font = synthetic_glyph_range(&['A'], 16, 16, 16, 18);
        let supply = |r: &mut Renderer| r.provide_glyphs("Test Font", &[65], Some(&font));
        for pixel_ratio in [1., 2.] {
            let view = View { pixel_ratio, margin: 8, ..View::tile(0, 0, 0, 128) };
            let mut r = make(view, &style);
            assert!(r.prepare_base());
            assert!(!r.prepare_base());
            supply(&mut r);
            assert!(r.prepared_base.is_some());
            let mut reference = make(view, &style);
            supply(&mut reference);
            assert!(r.render().unwrap() == reference.render().unwrap());
            assert!(r.prepared_base.is_none());

            let mut r = make(view, &style);
            assert!(r.prepare_base());
            let next = View { center: [20., 0.], ..view };
            r.set_view(next);
            assert!(r.prepared_base.is_none());
            supply(&mut r);
            let mut reference = make(next, &style);
            supply(&mut reference);
            assert!(r.render().unwrap() == reference.render().unwrap());
        }
        style["layers"].as_array_mut().unwrap().swap(1, 2);
        // The dot above the label must still be painted after placement.
        let view = View::tile(0, 0, 0, 128);
        let mut r = make(view, &style);
        assert!(r.prepare_base());
        assert_eq!(r.prepared_base.as_ref().unwrap().next_layer, 1);
        supply(&mut r);
        let mut reference = make(view, &style);
        supply(&mut reference);
        assert!(r.render().unwrap() == reference.render().unwrap());
    }

    #[test]
    fn static_base_survives_multiple_range_responses() {
        let style = serde_json::json!({
            "version":8, "glyphs":"/{fontstack}/{range}",
            "sources":{"g":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
            "layers":[
                {"id":"bg","type":"background","paint":{"background-color":"#234567"}},
                {"id":"label","type":"symbol","source":"g",
                 "layout":{"text-field":"A字","text-font":["Test"],"text-allow-overlap":true}}
            ]
        });
        let make = || Renderer::new(&style.to_string(), View::tile(0, 0, 0, 128)).unwrap();
        let font = synthetic_glyph_range(&['A'], 16, 16, 16, 18);
        let mut r = make();
        let mut reference = make();
        let ranges = r.needs();
        assert_eq!(ranges.len(), 2);
        assert_eq!(reference.needs().len(), 2);
        assert!(r.prepare_base());
        for range in ranges {
            let data = range.url.ends_with("/0-255").then_some(font.as_slice());
            reference.provide(&range.url, data);
            r.provide(&range.url, data);
            assert!(r.prepared_base.is_some());
        }
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap() == reference.render().unwrap());
        assert!(r.prepared_base.is_none());
    }

    #[test]
    fn static_base_only_crosses_proven_empty_icons() {
        let view = View::tile(0, 0, 0, 128);
        let font = synthetic_glyph_range(&['A'], 16, 16, 16, 18);
        for (filtered, matches, stop) in [(true, false, 4), (true, true, 2), (false, false, 2)] {
            let mut style = serde_json::json!({
                "version":8, "glyphs":"/{fontstack}/{range}",
                "sources":{"g":{"type":"geojson","data":{
                    "type":"Feature","properties":{"arrow":matches},
                    "geometry":{"type":"Point","coordinates":[0,0]}
                }}},
                "layers":[
                    {"id":"bg","type":"background","paint":{"background-color":"red"}},
                    {"id":"dot","type":"circle","source":"g","filter":["has","arrow"]},
                    {"id":"arrow","type":"symbol","source":"g","filter":["==",["get","arrow"],true],
                     "layout":{"icon-image":"arrow"}},
                    {"id":"overlay","type":"background","paint":{"background-color":"blue"}},
                    {"id":"label","type":"symbol","source":"g",
                     "layout":{"text-field":"A","text-font":["Test Font"],"text-allow-overlap":true}},
                    {"id":"top","type":"background","paint":{"background-color":"green"}}
                ]
            });
            if !filtered {
                style["layers"][1].as_object_mut().unwrap().remove("filter");
            }
            let make = || {
                let mut r = Renderer::new(&style.to_string(), view).unwrap();
                r.set_keep_buckets(false);
                r.set_external_glyphs(true);
                assert_eq!(r.glyph_needs().len(), 1);
                r
            };
            let finish = |mut r: Renderer| {
                r.provide_glyphs("Test Font", &[65], Some(&font));
                r.render().unwrap()
            };
            let mut r = make();
            assert!(r.prepare_base());
            let base = r.prepared_base.as_ref().unwrap();
            assert_eq!(base.next_layer, stop);
            assert_eq!(base.pixels[0], if stop == 4 { [0, 0, 255, 255] } else { [255, 0, 0, 255] });
            assert!(finish(r) == finish(make()));
        }
    }

    #[test]
    fn static_base_stops_for_an_icon_on_either_tile() {
        let view = View { center: [0., 40.], height: 256, ..View::tile(2, 1, 1, 512) };
        let font = synthetic_glyph_range(&['A'], 16, 16, 16, 18);
        let icon = encode_png(&[255, 0, 0, 255].repeat(16 * 16), 16, 16).unwrap();
        for arrow_lon in [Some(-20), Some(20), None] {
            // The dot warms the shared filter on both sides of longitude zero.
            let point = |lon: i32| {
                serde_json::json!({
                    "type":"Feature","properties":{"arrow":Some(lon) == arrow_lon},
                    "geometry":{"type":"Point","coordinates":[lon,40]}
                })
            };
            let style = serde_json::json!({
                "version":8, "glyphs":"/{fontstack}/{range}",
                "sources":{"g":{"type":"geojson","buffer":0,"data":{
                    "type":"FeatureCollection","features":[point(-20),point(20)]
                }}},
                "layers":[
                    {"id":"dot","type":"circle","source":"g","filter":["has","arrow"]},
                    {"id":"arrow","type":"symbol","source":"g","filter":["==",["get","arrow"],true],
                     "layout":{"icon-image":"arrow","icon-allow-overlap":true}},
                    {"id":"label","type":"symbol","source":"g",
                     "layout":{"text-field":"A","text-font":["Test Font"]}}
                ]
            })
            .to_string();
            let make = || {
                let mut r = Renderer::new(&style, view).unwrap();
                r.set_keep_buckets(false);
                r.add_image("arrow", &icon, 1., false).unwrap();
                r.set_external_glyphs(true);
                assert_eq!(r.glyph_needs().len(), 1);
                assert_eq!(r.tile_layers(&r.sources["g"]).len(), 2);
                r
            };
            let finish = |mut r: Renderer| {
                r.provide_glyphs("Test Font", &[65], Some(&font));
                r.render().unwrap()
            };
            let mut r = make();
            assert!(r.prepare_base());
            assert_eq!(r.prepared_base.as_ref().unwrap().next_layer, if arrow_lon.is_some() { 1 } else { 2 });
            let pixels = finish(r);
            assert!(pixels == finish(make()));
            let red = pixels.as_chunks::<4>().0.iter().position(|px| *px == [255, 0, 0, 255]);
            assert_eq!(red.map(|i| i % 512 >= 256), arrow_lon.map(|lon| lon > 0));
        }
    }

    #[test]
    fn external_glyphs_match_range_rendering_at_1x_and_2x() {
        let style = serde_json::json!({
            "version": 8,
            "glyphs": "{fontstack}/{range}.pbf",
            "sources": {
                "p": {
                    "type": "geojson",
                    "data": { "type": "Point", "coordinates": [0.0, 0.0] }
                }
            },
            "layers": [{
                "id": "lbl",
                "type": "symbol",
                "source": "p",
                "layout": {
                    "text-field": "Aあ",
                    "text-font": ["font"],
                    "text-allow-overlap": true
                }
            }]
        })
        .to_string();

        let make_pbf = |cps: &[u32]| -> Vec<u8> {
            let varint = |mut n: u32| {
                let mut v = Vec::new();
                loop {
                    let b = (n & 0x7f) as u8;
                    n >>= 7;
                    if n == 0 {
                        v.push(b);
                        break;
                    }
                    v.push(b | 0x80);
                }
                v
            };
            let field = |tag: u8, payload: &[u8]| {
                let mut out = vec![tag];
                out.extend(varint(payload.len() as u32));
                out.extend_from_slice(payload);
                out
            };
            let mut stack_body = Vec::new();
            for &cp in cps {
                let w = 8u8;
                let bmp = vec![255u8; (w as usize + 6) * 22];
                let mut g = vec![8];
                g.extend(varint(cp));
                g.extend(field(18, &bmp));
                g.extend([24, w, 32, 16, 40, 0, 48, 0, 56, w + 2]);
                stack_body.extend(field(26, &g));
            }
            field(10, &stack_body)
        };
        let combined = make_pbf(&['A' as u32, 'あ' as u32]);
        let range_ascii = make_pbf(&['A' as u32]);
        let range_kana = make_pbf(&['あ' as u32]);

        let cache = symbol::glyph_cache::GlyphCache::new(1 << 20);
        for (i, pixel_ratio) in [1.0, 2.0].into_iter().enumerate() {
            let mut view = View::tile(0, 0, 0, 128);
            view.pixel_ratio = pixel_ratio;

            // Range-based reference.
            let mut ref_r = Renderer::new(&style, view).unwrap();
            for res in ref_r.needs() {
                let data = if res.url.contains("0-255") { &range_ascii[..] } else { &range_kana[..] };
                ref_r.provide(&res.url, Some(data));
            }
            let expected = ref_r.render().unwrap();

            // External codepoint-based loading with shared GlyphCache.
            let mut ext_r = Renderer::new(&style, view).unwrap();
            ext_r.set_external_glyphs(true);
            ext_r.set_glyph_cache(&cache);
            assert!(ext_r.needs().is_empty(), "range URLs must be omitted in external mode");
            let glyph_needs = ext_r.glyph_needs();
            if i == 0 {
                assert_eq!(glyph_needs, vec![("font".to_string(), vec!['A' as u32, 'あ' as u32])]);
                assert!(matches!(ext_r.render(), Err(Error::NotReady)));
                ext_r.provide_glyphs("font", &['A' as u32, 'あ' as u32], Some(&combined));
                assert!(ext_r.glyph_needs().is_empty());
            } else {
                // @2x hits the shared cache populated by @1x with zero glyph requests.
                assert!(glyph_needs.is_empty());
            }
            let actual = ext_r.render().unwrap();
            assert_eq!(actual, expected, "pixel_ratio={pixel_ratio}");
            assert!(actual.iter().any(|&v| v != 0));
        }
    }

    #[test]
    fn host_draws_ideographs_and_other_text_is_downloaded() {
        let style = serde_json::json!({
            "version": 8, "glyphs": "{fontstack}/{range}.pbf",
            "sources": {"p": {"type": "geojson", "data": {"type": "Point", "coordinates": [0.0, 0.0]}}},
            "layers": [{"id": "l", "type": "symbol", "source": "p", "layout": {"text-field": "A\u{3042}\u{6f22}", "text-font": ["font"]}}]
        })
        .to_string();
        let sdf = vec![255; 44 * 44];
        let glyph = |cp: char, sdf| LocalGlyph {
            codepoint: cp as u32,
            width: 16.0,
            height: 16.0,
            left: 0.0,
            top: -8.0,
            advance: 24.0,
            sdf,
        };
        for external in [false, true] {
            let mut r = Renderer::new(&style, View::tile(0, 0, 0, 128)).unwrap();
            r.set_external_glyphs(external);
            r.set_local_ideographs(true);
            let urls: Vec<_> = r.needs().into_iter().map(|n| n.url).collect();
            if external {
                assert!(urls.is_empty());
                assert_eq!(r.glyph_needs(), [("font".to_string(), vec!['A' as u32])]);
                r.provide_glyphs("font", &['A' as u32], None);
            } else {
                assert_eq!(urls, ["font/0-255.pbf"]);
                r.provide("font/0-255.pbf", None);
            }
            assert_eq!(r.local_glyph_needs(), [("font".to_string(), vec!['\u{3042}' as u32, '\u{6f22}' as u32])]);
            assert!(matches!(r.render(), Err(Error::NotReady)));
            // A bitmap of the wrong size leaves the character out, without asking again.
            r.provide_local_glyphs("font", &[glyph('\u{3042}', &sdf), glyph('\u{6f22}', &sdf[1..])]);
            assert!(r.local_glyph_needs().is_empty() && r.needs().is_empty() && r.glyph_needs().is_empty());
            let one = r.render().unwrap();
            assert!(one.iter().any(|&v| v != 0));
            let mut both = Renderer::new(&style, View::tile(0, 0, 0, 128)).unwrap();
            both.set_local_ideographs(true);
            both.provide("font/0-255.pbf", None);
            for n in both.needs() {
                both.provide(&n.url, None);
            }
            both.provide_local_glyphs("font", &[glyph('\u{3042}', &sdf), glyph('\u{6f22}', &sdf)]);
            assert_ne!(both.render().unwrap(), one);
        }
    }

    #[test]
    fn dirty_region_wrapped_geojson_matches_fresh_render() {
        for queries in [false, true] {
            for sign in [1.0, -1.0] {
                let view = View {
                    center: [170.0 * sign, 0.0],
                    zoom: 0.0,
                    bearing: 0.0,
                    width: 512,
                    height: 256,
                    pixel_ratio: 1.0,
                    margin: 0,
                    tiled: false,
                };
                let point = |lon: f64| {
                    serde_json::json!({
                        "type": "Feature", "id": 7, "properties": {},
                        "geometry": {"type": "Point", "coordinates": [lon * sign, 0.0]}
                    })
                };
                let open = |lon| {
                    let style = serde_json::json!({
                        "version": 8,
                        "sources": {"s": {"type": "geojson", "data": {
                            "type": "FeatureCollection", "features": [point(lon)]
                        }}},
                        "layers": [{"type": "circle", "source": "s", "id": "dots", "paint": {"circle-radius": 5}}]
                    });
                    let mut renderer = Renderer::new(&style.to_string(), view).unwrap();
                    if queries {
                        renderer.enable_feature_queries();
                    }
                    renderer
                };
                let mut r = open(-50.0);
                r.render().unwrap();
                for lon in [-40.0, -30.0] {
                    r.update_geojson("s", &[point(lon)], &[]).unwrap();
                    let mut fresh = open(lon);
                    assert!(r.render().unwrap() == fresh.render().unwrap(), "sign={sign} queries={queries} lon={lon}");
                    if queries {
                        let query = r#"{"bounds":[0,0,512,256]}"#;
                        assert_eq!(
                            r.take_feature_index().unwrap().query_json(query).unwrap(),
                            fresh.take_feature_index().unwrap().query_json(query).unwrap()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn dirty_region_geojson_updates_match_fresh_renders_and_skip_cold_retention() {
        let mut static_pts = Vec::new();
        for i in 0..400 {
            let lng = -0.015 + (i % 20) as f64 * 0.0015;
            let lat = 51.485 + (i / 20) as f64 * 0.0015;
            static_pts.push(serde_json::json!({
                "type": "Feature",
                "id": i + 1,
                "properties": {"c": if i % 2 == 0 { "#3a86ff" } else { "#8338ec" }},
                "geometry": {"type": "Point", "coordinates": [lng, lat]}
            }));
        }
        let bg_polys = serde_json::json!({
            "type": "FeatureCollection",
            "features": [
                {"type": "Feature", "id": 1, "properties": {}, "geometry": {"type": "Polygon", "coordinates": [[[-0.02, 51.48], [0.02, 51.48], [0.02, 51.52], [-0.02, 51.52], [-0.02, 51.48]]]}},
                {"type": "Feature", "id": 2, "properties": {}, "geometry": {"type": "Polygon", "coordinates": [[[-0.006, 51.494], [0.006, 51.494], [0.006, 51.506], [-0.006, 51.506], [-0.006, 51.494]]]}}
            ]
        });
        let bg_pts = serde_json::json!({"type": "FeatureCollection", "features": static_pts});
        let make_marker = |lng: f64, lat: f64| {
            serde_json::json!({
                "type": "Feature",
                "id": "m1",
                "properties": {},
                "geometry": {"type": "Point", "coordinates": [lng, lat]}
            })
        };
        let make_style = |opaque_bg: bool, marker: serde_json::Value| {
            let mut layers = Vec::new();
            if opaque_bg {
                layers.push(
                    serde_json::json!({"id": "bg", "type": "background", "paint": {"background-color": "#f1faee"}}),
                );
            }
            layers.extend([
                    serde_json::json!({"id": "land", "type": "fill", "source": "polys", "paint": {"fill-color": "#e9edc9", "fill-outline-color": "#606c38"}}),
                    serde_json::json!({"id": "park", "type": "fill", "source": "polys", "paint": {"fill-color": "#ccd5ae", "fill-opacity": 0.6}}),
                    serde_json::json!({"id": "pts", "type": "circle", "source": "pts", "paint": {"circle-radius": 3.0, "circle-opacity": 0.65, "circle-color": ["get", "c"]}}),
                    serde_json::json!({"id": "marker", "type": "circle", "source": "marker", "paint": {"circle-radius": 8.0, "circle-color": "#e63946", "circle-opacity": 0.75, "circle-stroke-width": 2.0, "circle-stroke-color": "#1d3557"}}),
                    serde_json::json!({"id": "road", "type": "line", "source": "edit_line", "paint": {"line-color": "#fb8500", "line-width": 3.0, "line-opacity": 0.8}}),
                ]);
            serde_json::json!({
                    "version": 8,
                    "sources": {
                        "polys": {"type": "geojson", "data": bg_polys},
                        "pts": {"type": "geojson", "data": bg_pts},
                        "marker": {"type": "geojson", "data": {"type": "FeatureCollection", "features": [marker]}},
                        "edit_line": {"type": "geojson", "data": {"type": "FeatureCollection", "features": [
                            {"type": "Feature", "id": "l1", "properties": {}, "geometry": {"type": "LineString", "coordinates": [[-0.0012, 51.5008], [0.0012, 51.5012]]}}
                        ]}}
                    },
                    "layers": layers
                })
                .to_string()
        };

        let views = [
            (
                true,
                View {
                    center: [0.0, 51.5],
                    zoom: 14.95,
                    bearing: 0.0,
                    width: 128,
                    height: 128,
                    pixel_ratio: 1.0,
                    margin: 0,
                    tiled: false,
                },
            ),
            (
                false,
                View {
                    center: [0.0, 51.5],
                    zoom: 14.95,
                    bearing: 31.0,
                    width: 96,
                    height: 96,
                    pixel_ratio: 2.0,
                    margin: 0,
                    tiled: false,
                },
            ),
        ];
        let stops = [
            [0.0, 51.5],
            [0.0005, 51.5003], // small overlapping move
            [-0.004, 51.497],  // far jump (2 disjoint dirty rects)
            [0.003, 51.502],   // another far jump
            [0.0, 51.5],       // return to start
        ];
        for (opaque_bg, view) in views {
            let mut r = Renderer::new(&make_style(opaque_bg, make_marker(stops[0][0], stops[0][1])), view).unwrap();
            // Cold render before any edit retains nothing (zero overhead).
            let first = r.render().unwrap();
            assert!(r.retained_frame.is_none());
            assert_eq!(
                first,
                Renderer::new(&make_style(opaque_bg, make_marker(stops[0][0], stops[0][1])), view)
                    .unwrap()
                    .render()
                    .unwrap()
            );

            for (step, &[lng, lat]) in stops.iter().enumerate().skip(1) {
                r.update_geojson("marker", &[make_marker(lng, lat)], &[]).unwrap();
                if step >= 2 {
                    assert!(
                        r.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some(),
                        "step {step} should use dirty region"
                    );
                }
                let got = r.render().unwrap();
                assert!(r.retained_frame.is_some());
                let expected =
                    Renderer::new(&make_style(opaque_bg, make_marker(lng, lat)), view).unwrap().render().unwrap();
                assert_eq!(got, expected, "opaque_bg={opaque_bg} step={step}");
            }

            // Multiple updates before a single render + editing a short line layer.
            let moved_line = serde_json::json!({
                "type": "Feature", "id": "l1", "properties": {},
                "geometry": {"type": "LineString", "coordinates": [[-0.0010, 51.5014], [0.0010, 51.5006]]}
            });
            r.update_geojson("marker", &[make_marker(0.002, 51.499)], &[]).unwrap();
            r.update_geojson("marker", &[make_marker(-0.002, 51.501)], &[]).unwrap();
            r.update_geojson("edit_line", std::slice::from_ref(&moved_line), &[]).unwrap();
            assert!(r.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some());
            let got = r.render().unwrap();
            let mut expected_r = Renderer::new(&make_style(opaque_bg, make_marker(-0.002, 51.501)), view).unwrap();
            expected_r.update_geojson("edit_line", &[moved_line], &[]).unwrap();
            assert_eq!(got, expected_r.render().unwrap(), "multi-edit opaque_bg={opaque_bg}");

            // View change and keep_buckets(false) drop retained frame immediately.
            r.set_view(View { zoom: view.zoom + 0.1, ..view });
            assert!(r.retained_frame.is_none());
            r.set_keep_buckets(false);
            r.update_geojson("marker", &[make_marker(0.0, 51.5)], &[]).unwrap();
            let _ = r.render().unwrap();
            assert!(r.retained_frame.is_none());
        }
    }

    #[test]
    fn dirty_region_queries_reuse_untouched_layers_and_match_fresh_renders() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<FeatureIndex>();

        let mut bg_features = Vec::new();
        for i in 0..80 {
            let lng = -0.008 + (i % 10) as f64 * 0.0018;
            let lat = 51.495 + (i / 10) as f64 * 0.0012;
            bg_features.push(serde_json::json!({
                "type": "Feature",
                "id": i + 1,
                "properties": { "kind": if i % 2 == 0 { "even" } else { "odd" } },
                "geometry": { "type": "Point", "coordinates": [lng, lat] }
            }));
        }
        let make_marker = |id: &str, lng: f64, lat: f64, tag: &str| {
            serde_json::json!({
                "type": "Feature",
                "id": id,
                "properties": { "tag": tag },
                "geometry": { "type": "Point", "coordinates": [lng, lat] }
            })
        };
        let make_poly = |dx: f64, dy: f64| {
            serde_json::json!({
                "type": "Feature",
                "id": "p1",
                "properties": { "tag": "poly" },
                "geometry": {
                    "type": "Polygon",
                    "coordinates": [[
                        [0.0002 + dx, 51.4996 + dy],
                        [0.0005 + dx, 51.4996 + dy],
                        [0.0005 + dx, 51.4999 + dy],
                        [0.0002 + dx, 51.4999 + dy],
                        [0.0002 + dx, 51.4996 + dy]
                    ]]
                }
            })
        };
        let make_line = |dy: f64| {
            serde_json::json!({
                "type": "Feature",
                "id": "l1",
                "properties": { "tag": "line" },
                "geometry": {
                    "type": "LineString",
                    "coordinates": [[-0.0006, 51.5004 + dy], [-0.0002, 51.5005 + dy]]
                }
            })
        };
        let make_style = |markers: Vec<J>, poly: J, line: J| {
            serde_json::json!({
                "version": 8,
                "sources": {
                    "bg": { "type": "geojson", "data": { "type": "FeatureCollection", "features": bg_features } },
                    "edit_poly": { "type": "geojson", "data": { "type": "FeatureCollection", "features": [poly] } },
                    "edit_line": { "type": "geojson", "data": { "type": "FeatureCollection", "features": [line] } },
                    "marker": { "type": "geojson", "data": { "type": "FeatureCollection", "features": markers } }
                },
                "layers": [
                    { "id": "bg-fill", "type": "background", "paint": { "background-color": "#eef2f5" } },
                    { "id": "bg-pts", "type": "circle", "source": "bg", "paint": { "circle-radius": 4, "circle-color": "#2b6cb0" } },
                    { "id": "poly", "type": "fill", "source": "edit_poly", "paint": { "fill-color": "#38a169", "fill-opacity": 0.6 } },
                    { "id": "line", "type": "line", "source": "edit_line", "paint": { "line-color": "#d69e2e", "line-width": 3 } },
                    { "id": "marker", "type": "circle", "source": "marker", "paint": { "circle-radius": 6, "circle-color": "#e53e3e", "circle-stroke-width": 1.5, "circle-stroke-color": "#ffffff" } }
                ]
            })
            .to_string()
        };

        let views = [
            View {
                center: [0.0, 51.5],
                zoom: 14.95,
                bearing: 0.0,
                width: 128,
                height: 128,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            },
            View {
                center: [0.0, 51.5],
                zoom: 14.95,
                bearing: 27.0,
                width: 96,
                height: 96,
                pixel_ratio: 2.0,
                margin: 0,
                tiled: false,
            },
        ];

        for view in views {
            let full_bounds = serde_json::json!({ "bounds": [0, 0, view.width, view.height] }).to_string();
            let marker_only = serde_json::json!({
                "bounds": [0, 0, view.width, view.height],
                "layers": ["marker"]
            })
            .to_string();
            let filtered = serde_json::json!({
                "bounds": [0, 0, view.width, view.height],
                "filter": ["==", ["get", "kind"], "even"]
            })
            .to_string();
            let center_pt = serde_json::json!({
                "bounds": [view.width as f64 / 2.0, view.height as f64 / 2.0, view.width as f64 / 2.0, view.height as f64 / 2.0]
            })
            .to_string();

            let init_markers = vec![make_marker("m1", 0.0, 51.5, "a")];
            let init_poly = make_poly(0.0, 0.0);
            let init_line = make_line(0.0);
            let mut r =
                Renderer::new(&make_style(init_markers.clone(), init_poly.clone(), init_line.clone()), view).unwrap();
            r.enable_feature_queries();

            // Cold render retains nothing before the first edit.
            let _ = r.render().unwrap();
            assert!(r.retained_frame.is_none());
            let detached_initial = r.take_feature_index().unwrap();
            let detached_initial_hits = detached_initial.query_json(&full_bounds).unwrap();

            // First edit engages retention on full render.
            let m1_step1 = make_marker("m1", 0.0006, 51.5002, "b");
            r.update_geojson("marker", std::slice::from_ref(&m1_step1), &[]).unwrap();
            let px1 = r.render().unwrap();
            let idx1 = r.take_feature_index().unwrap();
            let idx1_hits = idx1.query_json(&full_bounds).unwrap();
            let bg_arc_1 = std::sync::Arc::clone(
                r.retained_frame.as_ref().unwrap().query_layers.as_ref().unwrap()[1].as_ref().unwrap(),
            );
            let poly_arc_1 = std::sync::Arc::clone(
                r.retained_frame.as_ref().unwrap().query_layers.as_ref().unwrap()[2].as_ref().unwrap(),
            );
            let line_arc_1 = std::sync::Arc::clone(
                r.retained_frame.as_ref().unwrap().query_layers.as_ref().unwrap()[3].as_ref().unwrap(),
            );

            // Second edit uses dirty region and reuses untouched background/poly/line LayerIndex Arcs in O(1).
            let m1_step2 = make_marker("m1", -0.003, 51.498, "c");
            let m2_step2 = make_marker("m2", 0.002, 51.501, "d");
            r.update_geojson("marker", &[m1_step2.clone(), m2_step2.clone()], &[]).unwrap();
            assert!(r.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some());
            let px2 = r.render().unwrap();
            let idx2 = r.take_feature_index().unwrap();
            let retained_layers_2 = r.retained_frame.as_ref().unwrap().query_layers.as_ref().unwrap();
            assert!(std::sync::Arc::ptr_eq(&bg_arc_1, retained_layers_2[1].as_ref().unwrap()));
            assert!(std::sync::Arc::ptr_eq(&poly_arc_1, retained_layers_2[2].as_ref().unwrap()));
            assert!(std::sync::Arc::ptr_eq(&line_arc_1, retained_layers_2[3].as_ref().unwrap()));

            let mut fresh2 = Renderer::new(
                &make_style(vec![m1_step2.clone(), m2_step2.clone()], init_poly.clone(), init_line.clone()),
                view,
            )
            .unwrap();
            fresh2.enable_feature_queries();
            assert_eq!(px2, fresh2.render().unwrap());
            let fresh_idx2 = fresh2.take_feature_index().unwrap();
            for req in [&full_bounds, &marker_only, &filtered, &center_pt] {
                assert_eq!(idx2.query_json(req).unwrap(), fresh_idx2.query_json(req).unwrap(), "req={req}");
            }

            // Edit fill + line + remove marker in one frame; bg-pts Arc is still reused in O(1).
            let poly3 = make_poly(0.0001, -0.0001);
            let line3 = make_line(-0.0001);
            r.update_geojson("edit_poly", std::slice::from_ref(&poly3), &[]).unwrap();
            r.update_geojson("edit_line", std::slice::from_ref(&line3), &[]).unwrap();
            r.update_geojson("marker", &[], &[serde_json::json!("m1")]).unwrap();
            assert!(r.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some());
            let px3 = r.render().unwrap();
            let idx3 = r.take_feature_index().unwrap();
            let retained_layers_3 = r.retained_frame.as_ref().unwrap().query_layers.as_ref().unwrap();
            assert!(std::sync::Arc::ptr_eq(&bg_arc_1, retained_layers_3[1].as_ref().unwrap()));

            let mut fresh3 = Renderer::new(&make_style(vec![m2_step2], poly3, line3), view).unwrap();
            fresh3.enable_feature_queries();
            assert_eq!(px3, fresh3.render().unwrap());
            let fresh_idx3 = fresh3.take_feature_index().unwrap();
            for req in [&full_bounds, &marker_only, &filtered, &center_pt] {
                assert_eq!(idx3.query_json(req).unwrap(), fresh_idx3.query_json(req).unwrap(), "step3 req={req}");
            }

            // Earlier detached FeatureIndexes remain completely unaffected by later edits.
            assert_eq!(detached_initial.query_json(&full_bounds).unwrap(), detached_initial_hits);
            assert_eq!(idx1.query_json(&full_bounds).unwrap(), idx1_hits);
            let mut fresh1 = Renderer::new(&make_style(vec![m1_step1], init_poly, init_line), view).unwrap();
            fresh1.enable_feature_queries();
            assert_eq!(px1, fresh1.render().unwrap());
            assert_eq!(idx1_hits, fresh1.take_feature_index().unwrap().query_json(&full_bounds).unwrap());
        }
    }

    #[test]
    fn dirty_region_feature_state_hover_reuses_all_query_layers_and_matches_fresh_renders() {
        let mut pts = Vec::new();
        for i in 0..64 {
            let lng = -0.006 + (i % 8) as f64 * 0.0017;
            let lat = 51.496 + (i / 8) as f64 * 0.0011;
            pts.push(serde_json::json!({
                "type": "Feature",
                "id": i + 1,
                "properties": { "idx": i + 1 },
                "geometry": { "type": "Point", "coordinates": [lng, lat] }
            }));
        }
        let polys = serde_json::json!([
            {
                "type": "Feature", "id": "p1", "properties": {},
                "geometry": { "type": "Polygon", "coordinates": [[
                    [-0.0008, 51.4995], [-0.0003, 51.4995], [-0.0003, 51.4999], [-0.0008, 51.4999], [-0.0008, 51.4995]
                ]] }
            },
            {
                "type": "Feature", "id": "p2", "properties": {},
                "geometry": { "type": "Polygon", "coordinates": [[
                    [0.0003, 51.5002], [0.0008, 51.5002], [0.0008, 51.5006], [0.0003, 51.5006], [0.0003, 51.5002]
                ]] }
            }
        ]);
        let lines = serde_json::json!([
            {
                "type": "Feature", "id": "l1", "properties": {},
                "geometry": { "type": "LineString", "coordinates": [[-0.0006, 51.5006], [-0.0001, 51.5008]] }
            }
        ]);
        let style = serde_json::json!({
            "version": 8,
            "sources": {
                "pts": { "type": "geojson", "data": { "type": "FeatureCollection", "features": pts } },
                "polys": { "type": "geojson", "data": { "type": "FeatureCollection", "features": polys } },
                "lines": { "type": "geojson", "data": { "type": "FeatureCollection", "features": lines } }
            },
            "layers": [
                { "id": "bg", "type": "background", "paint": { "background-color": "#f7fafc" } },
                {
                    "id": "poly-hover", "type": "fill", "source": "polys",
                    "paint": {
                        "fill-color": "#38a169",
                        "fill-opacity": ["case", ["boolean", ["feature-state", "hover"], false], 0.7, 0.0]
                    }
                },
                {
                    "id": "line-hover", "type": "line", "source": "lines",
                    "paint": {
                        "line-width": 3,
                        "line-color": ["case", ["boolean", ["feature-state", "hover"], false], "#dd6b20", "#718096"]
                    }
                },
                {
                    "id": "pt-hover", "type": "circle", "source": "pts",
                    "paint": {
                        "circle-radius": 5,
                        "circle-stroke-width": 1.5,
                        "circle-color": ["case", ["boolean", ["feature-state", "hover"], false], "#e53e3e", "#2b6cb0"],
                        "circle-stroke-color": "#ffffff"
                    }
                }
            ]
        })
        .to_string();

        let views = [
            View {
                center: [0.0, 51.5],
                zoom: 14.95,
                bearing: 0.0,
                width: 128,
                height: 128,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            },
            View {
                center: [0.0, 51.5],
                zoom: 14.95,
                bearing: 29.0,
                width: 96,
                height: 96,
                pixel_ratio: 2.0,
                margin: 0,
                tiled: false,
            },
        ];

        for queryable in [true, false] {
            for view in views {
                let mut r = Renderer::new(&style, view).unwrap();
                if queryable {
                    r.enable_feature_queries();
                }
                // Cold render retains nothing before any feature-state mutation.
                let _ = r.render().unwrap();
                assert!(r.retained_frame.is_none());

                let full_req = serde_json::json!({ "bounds": [0, 0, view.width, view.height] }).to_string();
                let mut rev =
                    r.sync_feature_states_json(0, r#"[{"source":"pts","id":35,"state":{"hover":true}}]"#).unwrap();
                let _ = r.render().unwrap();
                let idx1 = r.take_feature_index();
                assert!(r.retained_frame.is_some());
                let saved_arcs: Option<Vec<_>> = r
                    .retained_frame
                    .as_ref()
                    .unwrap()
                    .query_layers
                    .as_ref()
                    .map(|qls| qls.iter().map(|opt| opt.as_ref().map(std::sync::Arc::clone)).collect());

                // Move hover from pt 35 -> pt 36 + hover-reveal hidden polygon p1 + line l1.
                rev = r
                    .sync_feature_states_json(
                        rev,
                        r#"[
                            {"source":"pts","id":35,"state":null},
                            {"source":"pts","id":36,"state":{"hover":true}},
                            {"source":"polys","id":"p1","state":{"hover":true}},
                            {"source":"lines","id":"l1","state":{"hover":true}}
                        ]"#,
                    )
                    .unwrap();
                assert!(rev > 0);
                assert!(
                    r.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some(),
                    "queryable={queryable} bearing={} should use dirty region",
                    view.bearing
                );
                let px2 = r.render().unwrap();
                let idx2 = r.take_feature_index();
                if let Some(before_arcs) = &saved_arcs {
                    let after_arcs = r.retained_frame.as_ref().unwrap().query_layers.as_ref().unwrap();
                    for (a, b) in before_arcs.iter().zip(after_arcs.iter()) {
                        match (a, b) {
                            (Some(a), Some(b)) => assert!(std::sync::Arc::ptr_eq(a, b)),
                            (None, None) => {}
                            _ => panic!("layer index presence changed"),
                        }
                    }
                }
                let mut fresh2 = Renderer::new(&style, view).unwrap();
                if queryable {
                    fresh2.enable_feature_queries();
                }
                fresh2
                    .set_feature_states_json(Some(
                        r#"[
                            {"source":"pts","id":36,"state":{"hover":true}},
                            {"source":"polys","id":"p1","state":{"hover":true}},
                            {"source":"lines","id":"l1","state":{"hover":true}}
                        ]"#,
                    ))
                    .unwrap();
                assert_eq!(px2, fresh2.render().unwrap(), "px2 mismatch queryable={queryable}");
                if let (Some(i2), Some(fi2)) = (idx2, fresh2.take_feature_index()) {
                    assert_eq!(i2.query_json(&full_req).unwrap(), fi2.query_json(&full_req).unwrap());
                }

                // Clear all feature states (mouseleave) also uses dirty region.
                r.clear_feature_states();
                assert!(r.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some());
                let px3 = r.render().unwrap();
                let fresh3 = Renderer::new(&style, view).unwrap().render().unwrap();
                assert_eq!(px3, fresh3, "px3 mismatch queryable={queryable}");
                assert_ne!(px2, px3);
                drop(idx1);
            }
        }

        // Geometry-changing feature-state (`circle-radius` depends on feature-state) uses dirty
        // regions covering both pre- and post-mutation radii, and refreshes only that layer's index.
        let growing_style = serde_json::json!({
            "version": 8,
            "sources": {
                "polys": { "type": "geojson", "data": polys },
                "pts": { "type": "geojson", "data": { "type": "FeatureCollection", "features": pts } }
            },
            "layers": [
                { "id": "bg", "type": "background", "paint": { "background-color": "#ffffff" } },
                { "id": "bg-poly", "type": "fill", "source": "polys", "paint": { "fill-color": "#e2e8f0" } },
                {
                    "id": "pt-grow", "type": "circle", "source": "pts",
                    "paint": {
                        "circle-radius": ["case", ["boolean", ["feature-state", "hover"], false], 12, 4],
                        "circle-color": ["case", ["boolean", ["feature-state", "hover"], false], "#e53e3e", "#2b6cb0"]
                    }
                }
            ]
        })
        .to_string();
        let view = views[0];
        let full_req = serde_json::json!({ "bounds": [0, 0, view.width, view.height] }).to_string();
        let mut r = Renderer::new(&growing_style, view).unwrap();
        r.enable_feature_queries();
        r.set_feature_states_json(Some(r#"[{"source":"pts","id":28,"state":{"hover":true}}]"#)).unwrap();
        let _ = r.render().unwrap();
        let _ = r.take_feature_index();
        let saved_poly = std::sync::Arc::clone(
            r.retained_frame.as_ref().unwrap().query_layers.as_ref().unwrap()[1].as_ref().unwrap(),
        );
        r.set_feature_states_json(Some(r#"[{"source":"pts","id":36,"state":{"hover":true}}]"#)).unwrap();
        assert!(r.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some());
        let got = r.render().unwrap();
        let idx = r.take_feature_index().unwrap();
        let after_poly = r.retained_frame.as_ref().unwrap().query_layers.as_ref().unwrap()[1].as_ref().unwrap();
        assert!(std::sync::Arc::ptr_eq(&saved_poly, after_poly), "untouched fill layer index should be reused");
        let mut fresh = Renderer::new(&growing_style, view).unwrap();
        fresh.enable_feature_queries();
        fresh.set_feature_states_json(Some(r#"[{"source":"pts","id":36,"state":{"hover":true}}]"#)).unwrap();
        assert_eq!(got, fresh.render().unwrap());
        let fresh_idx = fresh.take_feature_index().unwrap();
        assert_eq!(idx.query_json(&full_req).unwrap(), fresh_idx.query_json(&full_req).unwrap());
    }

    #[test]
    fn dirty_region_data_driven_and_feature_state_sizes_match_fresh_renders() {
        let view = View {
            center: [0.0, 51.5],
            zoom: 14.5,
            bearing: 17.0,
            width: 256,
            height: 256,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let style = serde_json::json!({
            "version": 8,
            "sources": {
                "roads": {
                    "type": "geojson",
                    "tolerance": 0,
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            {
                                "type": "Feature",
                                "id": 1,
                                "properties": {"class": "primary"},
                                "geometry": {"type": "LineString", "coordinates": [[-0.001, 51.499], [0.0, 51.500], [0.001, 51.499]]}
                            },
                            {
                                "type": "Feature",
                                "id": 2,
                                "properties": {"class": "minor"},
                                "geometry": {"type": "LineString", "coordinates": [[-0.001, 51.5015], [0.001, 51.5015]]}
                            }
                        ]
                    }
                },
                "pts": {
                    "type": "geojson",
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            {"type": "Feature", "id": 10, "properties": {"sz": 4}, "geometry": {"type": "Point", "coordinates": [-0.001, 51.5]}},
                            {"type": "Feature", "id": 11, "properties": {"sz": 7}, "geometry": {"type": "Point", "coordinates": [0.001, 51.5]}}
                        ]
                    }
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#f8fafc"}},
                {
                    "id": "dd-roads",
                    "type": "line",
                    "source": "roads",
                    "layout": {"line-join": "round", "line-cap": "round"},
                    "paint": {
                        "line-width": ["match", ["get", "class"], "primary", 8, "minor", 3, 2],
                        "line-color": ["case", ["boolean", ["feature-state", "hover"], false], "#dd6b20", "#4a5568"]
                    }
                },
                {
                    "id": "grow-roads",
                    "type": "line",
                    "source": "roads",
                    "layout": {"line-join": "miter", "line-miter-limit": 2},
                    "paint": {
                        "line-width": ["case", ["boolean", ["feature-state", "wide"], false], 10, 0],
                        "line-color": "#e53e3e"
                    }
                },
                {
                    "id": "grow-pts",
                    "type": "circle",
                    "source": "pts",
                    "paint": {
                        "circle-radius": ["case", ["boolean", ["feature-state", "active"], false], 11, ["get", "sz"]],
                        "circle-color": ["case", ["boolean", ["feature-state", "active"], false], "#38a169", "#3182ce"]
                    }
                }
            ]
        })
        .to_string();

        let full_req = serde_json::json!({ "bounds": [0, 0, view.width, view.height] }).to_string();
        for queryable in [true, false] {
            let mut r = Renderer::new(&style, view).unwrap();
            if queryable {
                r.enable_feature_queries();
            }
            let _ = r.render().unwrap();
            // Step 1: initial feature-state (enables frame retention).
            let mut rev =
                r.sync_feature_states_json(0, r#"[{"source":"roads","id":1,"state":{"hover":true}}]"#).unwrap();
            let _ = r.render().unwrap();
            let _ = r.take_feature_index();
            let saved_dd_road = r
                .retained_frame
                .as_ref()
                .unwrap()
                .query_layers
                .as_ref()
                .map(|qls| std::sync::Arc::clone(qls[1].as_ref().unwrap()));

            // Step 2: hover data-driven road 2 (no feature-state size change -> ALL LayerIndex reused!).
            rev = r
                .sync_feature_states_json(
                    rev,
                    r#"[{"source":"roads","id":1,"state":null},{"source":"roads","id":2,"state":{"hover":true}}]"#,
                )
                .unwrap();
            assert!(r.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some());
            let px2 = r.render().unwrap();
            let idx2 = r.take_feature_index();
            if let Some(saved) = &saved_dd_road {
                let after = r.retained_frame.as_ref().unwrap().query_layers.as_ref().unwrap()[1].as_ref().unwrap();
                assert!(
                    std::sync::Arc::ptr_eq(saved, after),
                    "data-driven line-width color hover must reuse LayerIndex"
                );
            }
            let mut fresh2 = Renderer::new(&style, view).unwrap();
            if queryable {
                fresh2.enable_feature_queries();
            }
            fresh2.set_feature_states_json(Some(r#"[{"source":"roads","id":2,"state":{"hover":true}}]"#)).unwrap();
            assert_eq!(px2, fresh2.render().unwrap(), "step 2 queryable={queryable}");
            if let (Some(i2), Some(fi2)) = (idx2, fresh2.take_feature_index()) {
                assert_eq!(i2.query_json(&full_req).unwrap(), fi2.query_json(&full_req).unwrap());
            }

            // Step 3: widen road 1 from 0 -> 10 AND grow pt 10 from 4 -> 11 via set_feature_state.
            let mut wide = expression::Object::new();
            wide.insert("wide".into(), expression::Value::Bool(true));
            r.set_feature_state("roads", None, "1", &wide);
            let mut active = expression::Object::new();
            active.insert("active".into(), expression::Value::Bool(true));
            r.set_feature_state("pts", None, "10", &active);
            assert!(r.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some());
            let px3 = r.render().unwrap();
            let idx3 = r.take_feature_index();
            if let Some(saved) = &saved_dd_road {
                let after = r.retained_frame.as_ref().unwrap().query_layers.as_ref().unwrap()[1].as_ref().unwrap();
                assert!(std::sync::Arc::ptr_eq(saved, after), "untouched dd-roads LayerIndex must stay reused");
            }
            let mut fresh3 = Renderer::new(&style, view).unwrap();
            if queryable {
                fresh3.enable_feature_queries();
            }
            fresh3
                .set_feature_states_json(Some(
                    r#"[{"source":"roads","id":2,"state":{"hover":true}},{"source":"roads","id":1,"state":{"wide":true}},{"source":"pts","id":10,"state":{"active":true}}]"#,
                ))
                .unwrap();
            assert_eq!(px3, fresh3.render().unwrap(), "step 3 queryable={queryable}");
            if let (Some(i3), Some(fi3)) = (idx3, fresh3.take_feature_index()) {
                assert_eq!(i3.query_json(&full_req).unwrap(), fi3.query_json(&full_req).unwrap());
            }

            // Step 4: shrink road 1 back 10 -> 0 via remove_feature_state AND clear all via clear_feature_states.
            r.remove_feature_state("roads", None, Some("1"), Some("wide"));
            assert!(r.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some());
            let px4 = r.render().unwrap();
            let mut fresh4 = Renderer::new(&style, view).unwrap();
            if queryable {
                fresh4.enable_feature_queries();
            }
            fresh4
                .set_feature_states_json(Some(
                    r#"[{"source":"roads","id":2,"state":{"hover":true}},{"source":"pts","id":10,"state":{"active":true}}]"#,
                ))
                .unwrap();
            assert_eq!(px4, fresh4.render().unwrap(), "step 4 queryable={queryable}");

            r.clear_feature_states();
            assert!(r.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some());
            let px5 = r.render().unwrap();
            let idx5 = r.take_feature_index();
            let mut fresh5 = Renderer::new(&style, view).unwrap();
            if queryable {
                fresh5.enable_feature_queries();
            }
            assert_eq!(px5, fresh5.render().unwrap(), "step 5 queryable={queryable}");
            if let (Some(i5), Some(fi5)) = (idx5, fresh5.take_feature_index()) {
                assert_eq!(i5.query_json(&full_req).unwrap(), fi5.query_json(&full_req).unwrap());
            }
            let _ = rev;
        }
    }

    #[test]
    fn dirty_region_offscreen_miter_tip_matches_fresh_render() {
        // Reproduces the picking-vs-paint bounds mismatch: a width-12 miter corner at x = -7
        // lies outside the picking radius (6px), so `query::LayerIndex` drops the line even
        // though its miter spike paints 18 pixels inside x >= 0.
        let view = View {
            center: [20.0, 20.0],
            zoom: 3.0,
            bearing: 0.0,
            width: 256,
            height: 256,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let point = |x: f64, y: f64| -> [f64; 2] {
            let lat = ((std::f64::consts::PI / 9.0).tan().asinh() - (y - 128.0) * std::f64::consts::PI / 2048.0)
                .sinh()
                .atan();
            [20.0 + (x - 128.0) * 360.0 / 4096.0, lat.to_degrees()]
        };
        for tip in [-7.0, 10.0] {
            let style = serde_json::json!({
                "version": 8,
                "sources": {
                    "g": {
                        "type": "geojson",
                        "tolerance": 0,
                        "data": {
                            "type": "Feature",
                            "id": 1,
                            "properties": {},
                            "geometry": {
                                "type": "LineString",
                                "coordinates": [point(tip - 50.0, 98.0), point(tip, 128.0), point(tip - 50.0, 158.0)]
                            }
                        }
                    }
                },
                "layers": [{
                    "id": "l",
                    "type": "line",
                    "source": "g",
                    "layout": {"line-join": "miter", "line-miter-limit": 2},
                    "paint": {
                        "line-width": 12,
                        "line-color": ["case", ["boolean", ["feature-state", "hover"], false], "#ff0000", "#0000ff"]
                    }
                }]
            })
            .to_string();
            for queryable in [true, false] {
                let mut r = Renderer::new(&style, view).unwrap();
                if queryable {
                    r.enable_feature_queries();
                }
                for (step, hover) in [false, true, false, true].into_iter().enumerate() {
                    let states = serde_json::json!([{"source": "g", "id": 1, "state": {"hover": hover}}]).to_string();
                    r.set_feature_states_json(Some(&states)).unwrap();
                    if step >= 2 {
                        assert!(
                            r.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some(),
                            "tip={tip} queryable={queryable} step={step} should use dirty region"
                        );
                    }
                    let got = r.render().unwrap();
                    let mut fresh = Renderer::new(&style, view).unwrap();
                    if queryable {
                        fresh.enable_feature_queries();
                    }
                    fresh.set_feature_states_json(Some(&states)).unwrap();
                    let expected = fresh.render().unwrap();
                    assert!(expected.iter().any(|&v| v != 0), "tip={tip} should paint visible pixels");
                    assert_eq!(got, expected, "tip={tip} queryable={queryable} hover={hover}");
                }
            }
        }
    }

    #[test]
    fn dirty_region_offscreen_fill_outline_and_missing_pattern_hover_match_fresh_render() {
        let mut pat = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut pat, 4, 4);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[40, 140, 220, 255].repeat(16)).unwrap();
        }
        let view = View {
            center: [0.0, 51.5],
            zoom: 14.0,
            bearing: 0.0,
            width: 128,
            height: 128,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let t = Transform::new(view.center, view.zoom, view.bearing, 128.0, 128.0, 1.0);
        let to_lnglat = |sx: f64, sy: f64| -> [f64; 2] {
            let w = t.screen_to_world([sx, sy]);
            let lng = w[0] / t.world_size * 360.0 - 180.0;
            let lat = (std::f64::consts::PI * (1.0 - 2.0 * w[1] / t.world_size)).sinh().atan().to_degrees();
            [lng, lat]
        };
        // Polygon 1 sits at x in [-20, -0.25]: outside strict picking clip [0, 128],
        // yet its 1px AA outline paints into pixel column x = 0.
        // Polygon 2 sits in the center and switches fill-pattern from "" (skipped by picking)
        // to "checker" on hover.
        let style = serde_json::json!({
            "version": 8,
            "sources": {
                "polys": {
                    "type": "geojson",
                    "tolerance": 0,
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            {
                                "type": "Feature",
                                "id": 1,
                                "properties": {},
                                "geometry": {
                                    "type": "Polygon",
                                    "coordinates": [[
                                        to_lnglat(-20.0, 20.0),
                                        to_lnglat(-0.25, 20.0),
                                        to_lnglat(-0.25, 100.0),
                                        to_lnglat(-20.0, 100.0),
                                        to_lnglat(-20.0, 20.0)
                                    ]]
                                }
                            },
                            {
                                "type": "Feature",
                                "id": 2,
                                "properties": {},
                                "geometry": {
                                    "type": "Polygon",
                                    "coordinates": [[
                                        to_lnglat(40.0, 40.0),
                                        to_lnglat(72.0, 40.0),
                                        to_lnglat(72.0, 72.0),
                                        to_lnglat(40.0, 72.0),
                                        to_lnglat(40.0, 40.0)
                                    ]]
                                }
                            }
                        ]
                    }
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#ffffff"}},
                {
                    "id": "edge-fill",
                    "type": "fill",
                    "source": "polys",
                    "filter": ["==", ["id"], 1],
                    "paint": {
                        "fill-color": ["case", ["boolean", ["feature-state", "hover"], false], "#e53e3e", "#3182ce"]
                    }
                },
                {
                    "id": "pat-fill",
                    "type": "fill",
                    "source": "polys",
                    "filter": ["==", ["id"], 2],
                    "paint": {
                        "fill-pattern": ["case", ["boolean", ["feature-state", "hover"], false], "checker", ""]
                    }
                }
            ]
        })
        .to_string();

        for queryable in [true, false] {
            let mut r = Renderer::new(&style, view).unwrap();
            r.add_image("checker", &pat, 1.0, false).unwrap();
            if queryable {
                r.enable_feature_queries();
            }
            let seq = [
                serde_json::json!([]),
                serde_json::json!([{"source": "polys", "id": 1, "state": {"hover": true}}]),
                serde_json::json!([{"source": "polys", "id": 2, "state": {"hover": true}}]),
                serde_json::json!([{"source": "polys", "id": 1, "state": {"hover": true}}]),
                serde_json::json!([]),
            ];
            for (step, state_val) in seq.iter().enumerate() {
                let states = state_val.to_string();
                r.set_feature_states_json(Some(&states)).unwrap();
                if step >= 2 {
                    assert!(
                        r.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some(),
                        "queryable={queryable} step={step} should use dirty region"
                    );
                }
                let got = r.render().unwrap();
                let mut fresh = Renderer::new(&style, view).unwrap();
                fresh.add_image("checker", &pat, 1.0, false).unwrap();
                if queryable {
                    fresh.enable_feature_queries();
                }
                fresh.set_feature_states_json(Some(&states)).unwrap();
                assert_eq!(got, fresh.render().unwrap(), "queryable={queryable} step={step}");
                // The pattern also decides whether queries find polygon 2.
                let everything = r#"{"bounds":[0,0,128,128]}"#;
                let query = |r: &mut Renderer| r.take_feature_index().map(|i| i.query_json(everything).unwrap());
                let hits = query(&mut r);
                assert_eq!(hits, query(&mut fresh), "queryable={queryable} step={step}");
                assert_eq!(hits.is_some_and(|h| h.contains("pat-fill")), queryable && step == 2);
            }
        }
    }

    #[test]
    fn dirty_region_fill_pattern_outline_does_not_bleed_outside_clip() {
        let mut pat = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut pat, 4, 4);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            let mut rgba = Vec::with_capacity(4 * 4 * 4);
            for y in 0..4u8 {
                for x in 0..4u8 {
                    let c = if (x + y) % 2 == 0 { [80, 120, 200, 180] } else { [200, 160, 80, 220] };
                    rgba.extend_from_slice(&c);
                }
            }
            w.write_image_data(&rgba).unwrap();
        }
        let make_marker = |lng: f64, lat: f64| {
            serde_json::json!({
                "type": "Feature",
                "id": "m1",
                "properties": {},
                "geometry": {"type": "Point", "coordinates": [lng, lat]}
            })
        };
        let make_style = |marker: serde_json::Value| {
            serde_json::json!({
                "version": 8,
                "sources": {
                    "polys": {
                        "type": "geojson",
                        "data": {
                            "type": "FeatureCollection",
                            "features": [{
                                "type": "Feature",
                                "id": 1,
                                "properties": {},
                                "geometry": {
                                    "type": "Polygon",
                                    "coordinates": [[
                                        [-0.004, 51.496],
                                        [0.004, 51.497],
                                        [0.003, 51.504],
                                        [-0.003, 51.503],
                                        [-0.004, 51.496]
                                    ]]
                                }
                            }]
                        }
                    },
                    "marker": {
                        "type": "geojson",
                        "data": {"type": "FeatureCollection", "features": [marker]}
                    }
                },
                "layers": [
                    {"id": "bg", "type": "background", "paint": {"background-color": "#f4f4f4"}},
                    {"id": "pat", "type": "fill", "source": "polys", "paint": {"fill-pattern": "checker"}},
                    {"id": "marker", "type": "circle", "source": "marker", "paint": {"circle-radius": 6.0, "circle-color": "#e63946"}}
                ]
            })
            .to_string()
        };
        let view = View {
            center: [0.0, 51.5],
            zoom: 14.5,
            bearing: 0.0,
            width: 128,
            height: 128,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let stops = [[0.0, 51.5], [0.001, 51.5005], [-0.001, 51.499], [0.002, 51.501]];
        let mut r = Renderer::new(&make_style(make_marker(stops[0][0], stops[0][1])), view).unwrap();
        r.add_image("checker", &pat, 1.0, false).unwrap();
        let _ = r.render().unwrap();
        for (step, &[lng, lat]) in stops.iter().enumerate().skip(1) {
            r.update_geojson("marker", &[make_marker(lng, lat)], &[]).unwrap();
            if step >= 2 {
                assert!(
                    r.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some(),
                    "step {step} should use dirty region"
                );
            }
            let got = r.render().unwrap();
            let mut fresh = Renderer::new(&make_style(make_marker(lng, lat)), view).unwrap();
            fresh.add_image("checker", &pat, 1.0, false).unwrap();
            assert_eq!(got, fresh.render().unwrap(), "step {step} fill-pattern outline bled outside dirty rect");
        }
    }

    #[test]
    fn dirty_region_geojson_in_place_tile_and_query_delta_match_fresh_renders() {
        let mut pts = Vec::with_capacity(320);
        let mut polys = Vec::with_capacity(320);
        let mut lines = Vec::with_capacity(320);
        for i in 0..320usize {
            let lng = 0.002 + (i % 20) as f64 * 0.00035;
            let lat = 51.501 + (i / 20) as f64 * 0.00025;
            let show = i % 3 != 0;
            pts.push(serde_json::json!({
                "type": "Feature",
                "id": i + 1,
                "properties": {"show": show, "tag": i},
                "geometry": {"type": "Point", "coordinates": [lng, lat]}
            }));
            let d = 0.00012;
            polys.push(serde_json::json!({
                "type": "Feature",
                "id": i + 1,
                "properties": {"show": show},
                "geometry": {"type": "Polygon", "coordinates": [[[lng, lat], [lng + d, lat], [lng + d, lat + d], [lng, lat + d], [lng, lat]]]}
            }));
            lines.push(serde_json::json!({
                "type": "Feature",
                "id": i + 1,
                "properties": {"show": show},
                "geometry": {"type": "LineString", "coordinates": [[lng, lat], [lng + d, lat + d]]}
            }));
        }
        let make_style = |pts: &[serde_json::Value], polys: &[serde_json::Value], lines: &[serde_json::Value]| {
            serde_json::json!({
                "version": 8,
                "sources": {
                    "pts": {"type": "geojson", "data": {"type": "FeatureCollection", "features": pts}},
                    "polys": {"type": "geojson", "data": {"type": "FeatureCollection", "features": polys}},
                    "lines": {"type": "geojson", "data": {"type": "FeatureCollection", "features": lines}}
                },
                "layers": [
                    {"id": "bg", "type": "background", "paint": {"background-color": "#ffffff"}},
                    {"id": "poly-l", "type": "fill", "source": "polys", "filter": ["==", ["get", "show"], true], "paint": {"fill-color": "#68d391", "fill-opacity": 0.7}},
                    {"id": "line-l", "type": "line", "source": "lines", "filter": ["==", ["get", "show"], true], "paint": {"line-color": "#ed8936", "line-width": 2.5}},
                    {"id": "pt-l", "type": "circle", "source": "pts", "filter": ["==", ["get", "show"], true], "paint": {"circle-radius": 4.0, "circle-color": "#3182ce"}}
                ]
            })
            .to_string()
        };
        let view = View {
            center: [0.0055, 51.503],
            zoom: 14.0,
            bearing: 23.0,
            width: 192,
            height: 192,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let full_req = serde_json::json!({"bounds": [0, 0, view.width, view.height]}).to_string();

        for queryable in [true, false] {
            let mut cur_pts = pts.clone();
            let mut cur_polys = polys.clone();
            let mut cur_lines = lines.clone();
            let mut r = Renderer::new(&make_style(&cur_pts, &cur_polys, &cur_lines), view).unwrap();
            if queryable {
                r.enable_feature_queries();
            }
            // Cold render allocates no geojson_tile_rows ordinal tables.
            let _ = r.render().unwrap();
            assert!(r.sources["pts"].geojson_tile_rows.borrow().is_empty());

            // Step 1: initial edit triggers tile build with row ordinals + frame retention.
            let p1 = serde_json::json!({"type":"Feature","id":100,"properties":{"show":true,"tag":999},"geometry":{"type":"Point","coordinates":[0.0052,51.5028]}});
            cur_pts[99] = p1.clone();
            r.update_geojson("pts", &[p1], &[]).unwrap();
            let _ = r.render().unwrap();
            let held_idx = r.take_feature_index();
            assert!(!r.sources["pts"].geojson_tile_rows.borrow().is_empty());

            // Step 2: first edit on polys/lines builds their row ordinals; second edit hits the delta path.
            let poly1 = serde_json::json!({"type":"Feature","id":101,"properties":{"show":true},"geometry":{"type":"Polygon","coordinates":[[[0.0050,51.5025],[0.0052,51.5025],[0.0052,51.5027],[0.0050,51.5027],[0.0050,51.5025]]]}});
            let line1 = serde_json::json!({"type":"Feature","id":102,"properties":{"show":true},"geometry":{"type":"LineString","coordinates":[[0.0048,51.5024],[0.0051,51.5027]]}});
            cur_polys[100] = poly1.clone();
            cur_lines[101] = line1.clone();
            r.update_geojson("polys", &[poly1], &[]).unwrap();
            r.update_geojson("lines", &[line1], &[]).unwrap();
            let _ = r.render().unwrap();
            let held_idx2 = r.take_feature_index();
            let base_ptrs: Option<Vec<*const query::LayerIndex>> =
                r.retained_frame.as_ref().and_then(|rf| rf.query_layers.as_ref()).map(|qls| {
                    [1, 2, 3].into_iter().map(|i| std::sync::Arc::as_ptr(qls[i].as_ref().unwrap())).collect()
                });

            // Step 3: in-place edits on all 3 sources (including filter match -> no-match on id=100,
            // and filter no-match -> match on id=103 which had 102 % 3 == 0 -> show=false).
            let p2a = serde_json::json!({"type":"Feature","id":100,"properties":{"show":false,"tag":1000},"geometry":{"type":"Point","coordinates":[0.0054,51.5030]}});
            let p2b = serde_json::json!({"type":"Feature","id":103,"properties":{"show":true,"tag":1001},"geometry":{"type":"Point","coordinates":[0.0056,51.5031]}});
            let poly2 = serde_json::json!({"type":"Feature","id":101,"properties":{"show":true},"geometry":{"type":"Polygon","coordinates":[[[0.0051,51.5026],[0.0053,51.5026],[0.0053,51.5028],[0.0051,51.5028],[0.0051,51.5026]]]}});
            let line2 = serde_json::json!({"type":"Feature","id":102,"properties":{"show":true},"geometry":{"type":"LineString","coordinates":[[0.0049,51.5025],[0.0053,51.5028]]}});
            cur_pts[99] = p2a.clone();
            cur_pts[102] = p2b.clone();
            cur_polys[100] = poly2.clone();
            cur_lines[101] = line2.clone();
            r.update_geojson("pts", &[p2a, p2b], &[]).unwrap();
            r.update_geojson("polys", &[poly2], &[]).unwrap();
            r.update_geojson("lines", &[line2], &[]).unwrap();
            assert!(r.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some());
            let px3 = r.render().unwrap();
            let idx3 = r.take_feature_index();
            if let Some(expected_bases) = &base_ptrs {
                let qls = r.retained_frame.as_ref().unwrap().query_layers.as_ref().unwrap();
                for (slot, &layer_idx) in [1, 2, 3].iter().enumerate() {
                    assert_eq!(
                        qls[layer_idx].as_ref().unwrap().delta_base_ptr(),
                        Some(expected_bases[slot]),
                        "layer {layer_idx} should share base LayerIndex via delta overlay"
                    );
                }
            }
            let mut fresh3 = Renderer::new(&make_style(&cur_pts, &cur_polys, &cur_lines), view).unwrap();
            if queryable {
                fresh3.enable_feature_queries();
            }
            assert_eq!(px3, fresh3.render().unwrap(), "step 3 rgba queryable={queryable}");
            if let (Some(i3), Some(fi3)) = (idx3, fresh3.take_feature_index()) {
                assert_eq!(i3.query_json(&full_req).unwrap(), fi3.query_json(&full_req).unwrap());
            }

            // Step 4: repeated drag on the same feature reuses the EXACT same delta base (no chaining).
            let p3 = serde_json::json!({"type":"Feature","id":103,"properties":{"show":true,"tag":1002},"geometry":{"type":"Point","coordinates":[0.0058,51.5032]}});
            cur_pts[102] = p3.clone();
            r.update_geojson("pts", &[p3], &[]).unwrap();
            let px4 = r.render().unwrap();
            let idx4 = r.take_feature_index();
            if let Some(expected_bases) = &base_ptrs {
                let qls = r.retained_frame.as_ref().unwrap().query_layers.as_ref().unwrap();
                assert_eq!(qls[3].as_ref().unwrap().delta_base_ptr(), Some(expected_bases[2]));
            }
            let mut fresh4 = Renderer::new(&make_style(&cur_pts, &cur_polys, &cur_lines), view).unwrap();
            if queryable {
                fresh4.enable_feature_queries();
            }
            assert_eq!(px4, fresh4.render().unwrap(), "step 4 rgba queryable={queryable}");
            if let (Some(i4), Some(fi4)) = (idx4, fresh4.take_feature_index()) {
                assert_eq!(i4.query_json(&full_req).unwrap(), fi4.query_json(&full_req).unwrap());
            }

            // Step 5: removal falls back cleanly and matches fresh render + query.
            cur_pts.remove(102);
            r.update_geojson("pts", &[], &[serde_json::json!(103)]).unwrap();
            let px5 = r.render().unwrap();
            let idx5 = r.take_feature_index();
            let mut fresh5 = Renderer::new(&make_style(&cur_pts, &cur_polys, &cur_lines), view).unwrap();
            if queryable {
                fresh5.enable_feature_queries();
            }
            assert_eq!(px5, fresh5.render().unwrap(), "step 5 rgba queryable={queryable}");
            if let (Some(i5), Some(fi5)) = (idx5, fresh5.take_feature_index()) {
                assert_eq!(i5.query_json(&full_req).unwrap(), fi5.query_json(&full_req).unwrap());
            }
            drop((held_idx, held_idx2));
        }
    }

    #[test]
    fn dirty_region_feature_state_size_and_pattern_use_delta_layer_index() {
        let pts: Vec<serde_json::Value> = (0..320)
            .map(|i| {
                let lng = 0.002 + (i % 20) as f64 * 0.00035;
                let lat = 51.501 + (i / 20) as f64 * 0.00025;
                serde_json::json!({"type":"Feature","id":i + 1,"properties":{},"geometry":{"type":"Point","coordinates":[lng,lat]}})
            })
            .collect();
        let lines: Vec<serde_json::Value> = (0..320)
            .map(|i| {
                let lng = 0.002 + (i % 20) as f64 * 0.00035;
                let lat = 51.501 + (i / 20) as f64 * 0.00025;
                serde_json::json!({"type":"Feature","id":i + 1,"properties":{},"geometry":{"type":"LineString","coordinates":[[lng,lat],[lng + 0.00018,lat + 0.0001]]}})
            })
            .collect();
        let polys: Vec<serde_json::Value> = (0..320)
            .map(|i| {
                let lng = 0.002 + (i % 20) as f64 * 0.00035;
                let lat = 51.501 + (i / 20) as f64 * 0.00025;
                let d = 0.00012;
                serde_json::json!({"type":"Feature","id":i + 1,"properties":{"pat":i != 10},"geometry":{"type":"Polygon","coordinates":[[[lng,lat],[lng+d,lat],[lng+d,lat+d],[lng,lat+d],[lng,lat]]]}})
            })
            .collect();
        let make_style = |polys: &[serde_json::Value]| {
            serde_json::json!({
                "version": 8,
                "sprite": "https://example.test/sprite",
                "sources": {
                    "pts": {"type": "geojson", "data": {"type": "FeatureCollection", "features": pts}},
                    "lines": {"type": "geojson", "data": {"type": "FeatureCollection", "features": lines}},
                    "polys": {"type": "geojson", "data": {"type": "FeatureCollection", "features": polys}}
                },
                "layers": [
                    {"id": "bg", "type": "background", "paint": {"background-color": "#ffffff"}},
                    {"id": "poly-l", "type": "fill", "source": "polys", "paint": {
                        "fill-pattern": ["case", ["any", ["get", "pat"], ["boolean", ["feature-state", "lit"], false]], "checker", ""]
                    }},
                    {"id": "line-l", "type": "line", "source": "lines", "paint": {
                        "line-color": "#008800",
                        "line-width": ["case", ["boolean", ["feature-state", "wide"], false], 10, 0]
                    }},
                    {"id": "pt-l", "type": "circle", "source": "pts", "paint": {
                        "circle-color": "#0000cc",
                        "circle-radius": ["case",
                            ["boolean", ["feature-state", "hide"], false], 0,
                            ["boolean", ["feature-state", "big"], false], 12,
                            4
                        ]
                    }}
                ]
            })
            .to_string()
        };
        let sprite_json = br#"{"checker":{"width":2,"height":2,"x":0,"y":0,"pixelRatio":1}}"#;
        let sprite_png = encode_png(&[255, 0, 0, 255, 0, 0, 255, 255, 0, 0, 255, 255, 255, 0, 0, 255], 2, 2).unwrap();
        let provide_sprite = |r: &mut Renderer| {
            for res in r.needs() {
                if res.url.ends_with(".json") {
                    r.provide(&res.url, Some(sprite_json));
                } else if res.url.ends_with(".png") {
                    r.provide(&res.url, Some(&sprite_png));
                }
            }
        };

        let view = View {
            center: [0.0055, 51.503],
            zoom: 14.0,
            bearing: 17.0,
            width: 256,
            height: 256,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let full_req = r#"{"bounds":[0,0,256,256]}"#;
        let mut cur_polys = polys.clone();
        let mut r = Renderer::new(&make_style(&cur_polys), view).unwrap();
        r.enable_feature_queries();
        provide_sprite(&mut r);

        // Seed initial state so line-l has a non-empty base LayerIndex too.
        r.set_feature_states_json(Some(r#"[{"source":"lines","id":2,"state":{"wide":true}}]"#)).unwrap();
        let px0 = r.render().unwrap();
        let held_idx0 = r.take_feature_index().unwrap();
        let held_q0 = held_idx0.query_json(full_req).unwrap();
        let base_ptrs: Vec<*const query::LayerIndex> = {
            let rf = r.retained_frame.as_ref().unwrap();
            assert!(
                rf.layer_max_pad[2].is_finite() && rf.layer_max_pad[2] > 10.0,
                "line-l observed max pad should be finite and reflect initial wide line: {:?}",
                rf.layer_max_pad[2]
            );
            assert!(
                rf.layer_max_pad[3].is_finite() && rf.layer_max_pad[3] >= 5.5 && rf.layer_max_pad[3] < 8.0,
                "pt-l observed initial max pad should reflect r=4: {:?}",
                rf.layer_max_pad[3]
            );
            let qls = rf.query_layers.as_ref().unwrap();
            (1..=3).map(|i| std::sync::Arc::as_ptr(qls[i].as_ref().unwrap())).collect()
        };

        // Trigger first edit to retain frame & exercise feature-state size/pattern delta updates.
        let mut states = vec![
            serde_json::json!({"source":"lines","id":2,"state":{"wide":true}}),
            serde_json::json!({"source":"pts","id":105,"state":{"big":true}}),
            serde_json::json!({"source":"lines","id":105,"state":{"wide":true}}),
            serde_json::json!({"source":"polys","id":11,"state":{"lit":true}}),
        ];
        let mut s_big = expression::Object::new();
        s_big.insert("big".into(), expression::Value::Bool(true));
        r.set_feature_state("pts", None, "105", &s_big);
        let mut s_wide = expression::Object::new();
        s_wide.insert("wide".into(), expression::Value::Bool(true));
        r.set_feature_state("lines", None, "105", &s_wide);
        let mut s_lit = expression::Object::new();
        s_lit.insert("lit".into(), expression::Value::Bool(true));
        r.set_feature_state("polys", None, "11", &s_lit);
        assert!(r.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some());
        let px1 = r.render().unwrap();
        assert_ne!(px1, px0);
        let idx1 = r.take_feature_index().unwrap();
        {
            let rf = r.retained_frame.as_ref().unwrap();
            assert!(
                rf.layer_max_pad[3].is_finite() && rf.layer_max_pad[3] >= 13.5,
                "pt-l max pad must grow after feature-state circle-radius hover (4->12): {:?}",
                rf.layer_max_pad[3]
            );
            let qls = rf.query_layers.as_ref().unwrap();
            for (k, layer_idx) in (1..=3).enumerate() {
                assert_eq!(
                    qls[layer_idx].as_ref().unwrap().delta_base_ptr(),
                    Some(base_ptrs[k]),
                    "layer {layer_idx} should delta-update over its immutable base"
                );
            }
        }
        assert_eq!(held_idx0.query_json(full_req).unwrap(), held_q0, "previous FeatureIndex must stay immutable");
        let check = |label: &str,
                     got_px: &[u8],
                     got_idx: &FeatureIndex,
                     polys_now: &[serde_json::Value],
                     st: &[serde_json::Value]| {
            let mut fresh = Renderer::new(&make_style(polys_now), view).unwrap();
            fresh.enable_feature_queries();
            provide_sprite(&mut fresh);
            fresh.set_feature_states_json(Some(&serde_json::to_string(st).unwrap())).unwrap();
            assert_eq!(got_px, fresh.render().unwrap().as_slice(), "{label}: RGBA mismatch");
            assert_eq!(
                got_idx.query_json(full_req).unwrap(),
                fresh.take_feature_index().unwrap().query_json(full_req).unwrap(),
                "{label}: queryRenderedFeatures mismatch"
            );
        };
        check("step 1 (grow circle, widen line 0->10, light fill-pattern)", &px1, &idx1, &cur_polys, &states);

        // Step 2: hide circle (12 -> 0), shrink line (10 -> 0), turn off fill-pattern ("checker" -> "").
        let mut s_hide = expression::Object::new();
        s_hide.insert("hide".into(), expression::Value::Bool(true));
        r.set_feature_state("pts", None, "105", &s_hide);
        r.remove_feature_state("lines", None, Some("105"), Some("wide"));
        r.remove_feature_state("polys", None, Some("11"), Some("lit"));
        states = vec![
            serde_json::json!({"source":"lines","id":2,"state":{"wide":true}}),
            serde_json::json!({"source":"pts","id":105,"state":{"big":true,"hide":true}}),
        ];
        assert!(r.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some());
        let px2 = r.render().unwrap();
        let idx2 = r.take_feature_index().unwrap();
        {
            let qls = r.retained_frame.as_ref().unwrap().query_layers.as_ref().unwrap();
            for (k, layer_idx) in (1..=3).enumerate() {
                assert_eq!(qls[layer_idx].as_ref().unwrap().delta_base_ptr(), Some(base_ptrs[k]));
            }
        }
        check("step 2 (hide circle, shrink line 10->0, hide fill-pattern)", &px2, &idx2, &cur_polys, &states);

        // Step 3: combine update_geojson AND feature-state fill-pattern change on the same fill layer.
        // First edit enables geojson_tile_rows; second edit patches in place alongside feature-state.
        let poly_at = |id: usize, lng: f64, lat: f64| {
            let d = 0.00012;
            serde_json::json!({"type":"Feature","id":id,"properties":{"pat":true},"geometry":{"type":"Polygon","coordinates":[[[lng,lat],[lng+d,lat],[lng+d,lat+d],[lng,lat+d],[lng,lat]]]}})
        };
        let moved_a = poly_at(106, 0.0056, 51.5031);
        cur_polys[105] = moved_a.clone();
        r.update_geojson("polys", &[moved_a], &[]).unwrap();
        let _ = r.render().unwrap();
        let poly_base_after_ordinals = std::sync::Arc::as_ptr(
            r.retained_frame.as_ref().unwrap().query_layers.as_ref().unwrap()[1].as_ref().unwrap(),
        );
        let moved_b = poly_at(106, 0.0058, 51.5032);
        cur_polys[105] = moved_b.clone();
        r.update_geojson("polys", &[moved_b], &[]).unwrap();
        r.set_feature_state("polys", None, "11", &s_lit);
        states.push(serde_json::json!({"source":"polys","id":11,"state":{"lit":true}}));
        assert!(r.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some());
        let px3 = r.render().unwrap();
        let idx3 = r.take_feature_index().unwrap();
        {
            let qls = r.retained_frame.as_ref().unwrap().query_layers.as_ref().unwrap();
            assert_eq!(qls[1].as_ref().unwrap().delta_base_ptr(), Some(poly_base_after_ordinals));
        }
        check("step 3 (combined update_geojson + feature-state fill-pattern)", &px3, &idx3, &cur_polys, &states);

        // Step 4: data-driven circle-radius and line-width GeoJSON edits stay on dirty regions +
        // DeltaBase + PaintPadHint even when a feature grows its size via update_geojson.
        let mut dd_pts: Vec<serde_json::Value> = (0..320)
            .map(|i| {
                let lng = 0.002 + (i % 20) as f64 * 0.00035;
                let lat = 51.501 + (i / 20) as f64 * 0.00025;
                serde_json::json!({"type":"Feature","id":i + 1,"properties":{"sz": 2.0 + (i % 4) as f64},"geometry":{"type":"Point","coordinates":[lng,lat]}})
            })
            .collect();
        let mut dd_lines: Vec<serde_json::Value> = (0..320)
            .map(|i| {
                let lng = 0.002 + (i % 20) as f64 * 0.00035;
                let lat = 51.501 + (i / 20) as f64 * 0.00025;
                serde_json::json!({"type":"Feature","id":i + 1,"properties":{"w": 1.5 + (i % 3) as f64},"geometry":{"type":"LineString","coordinates":[[lng,lat],[lng + 0.00018,lat + 0.0001]]}})
            })
            .collect();
        let mut marker = vec![
            serde_json::json!({"type":"Feature","id":1,"properties":{"sz":5.0},"geometry":{"type":"Point","coordinates":[0.0055,51.503]}}),
        ];
        let make_dd_style = |p: &[serde_json::Value], l: &[serde_json::Value], m: &[serde_json::Value]| {
            serde_json::json!({
                "version": 8,
                "sources": {
                    "pts": {"type": "geojson", "data": {"type": "FeatureCollection", "features": p}},
                    "lines": {"type": "geojson", "data": {"type": "FeatureCollection", "features": l}},
                    "marker": {"type": "geojson", "data": {"type": "FeatureCollection", "features": m}}
                },
                "layers": [
                    {"id": "bg", "type": "background", "paint": {"background-color": "#ffffff"}},
                    {"id": "line-l", "type": "line", "source": "lines", "paint": {
                        "line-color": "#008800",
                        "line-width": ["get", "w"]
                    }},
                    {"id": "pt-l", "type": "circle", "source": "pts", "paint": {
                        "circle-color": "#0000cc",
                        "circle-radius": ["get", "sz"]
                    }},
                    {"id": "mk-l", "type": "circle", "source": "marker", "paint": {
                        "circle-color": "#cc0000",
                        "circle-radius": ["get", "sz"]
                    }}
                ]
            })
            .to_string()
        };
        let mut rd = Renderer::new(&make_dd_style(&dd_pts, &dd_lines, &marker), view).unwrap();
        rd.enable_feature_queries();
        let _ = rd.render().unwrap();
        // Warmup edit to enable retention & geojson_tile_rows.
        let p_warm = serde_json::json!({"type":"Feature","id":105,"properties":{"sz":4.0},"geometry":{"type":"Point","coordinates":[0.0055,51.503]}});
        dd_pts[104] = p_warm.clone();
        rd.update_geojson("pts", &[p_warm], &[]).unwrap();
        let l_warm = serde_json::json!({"type":"Feature","id":105,"properties":{"w":3.0},"geometry":{"type":"LineString","coordinates":[[0.0055,51.503],[0.0057,51.5031]]}});
        dd_lines[104] = l_warm.clone();
        rd.update_geojson("lines", &[l_warm], &[]).unwrap();
        let _ = rd.render().unwrap();
        let dd_bases: Vec<*const query::LayerIndex> = {
            let qls = rd.retained_frame.as_ref().unwrap().query_layers.as_ref().unwrap();
            [1, 2].into_iter().map(|i| std::sync::Arc::as_ptr(qls[i].as_ref().unwrap())).collect()
        };
        // Move AND grow data-driven point (sz 4 -> 18), line (w 3 -> 12), and small 1-feature marker (sz 5 -> 14).
        let p_big = serde_json::json!({"type":"Feature","id":105,"properties":{"sz":18.0},"geometry":{"type":"Point","coordinates":[0.0058,51.5032]}});
        dd_pts[104] = p_big.clone();
        rd.update_geojson("pts", &[p_big], &[]).unwrap();
        let l_big = serde_json::json!({"type":"Feature","id":105,"properties":{"w":12.0},"geometry":{"type":"LineString","coordinates":[[0.0056,51.5031],[0.0058,51.5032]]}});
        dd_lines[104] = l_big.clone();
        rd.update_geojson("lines", &[l_big], &[]).unwrap();
        let m_big = serde_json::json!({"type":"Feature","id":1,"properties":{"sz":14.0},"geometry":{"type":"Point","coordinates":[0.0053,51.5029]}});
        marker[0] = m_big.clone();
        rd.update_geojson("marker", &[m_big], &[]).unwrap();
        assert!(rd.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some());
        let dd_px = rd.render().unwrap();
        let dd_idx = rd.take_feature_index().unwrap();
        {
            let rf = rd.retained_frame.as_ref().unwrap();
            assert!(rf.layer_max_pad[1] >= 15.5, "line-l max_pad must grow for w=12: {}", rf.layer_max_pad[1]);
            assert!(rf.layer_max_pad[2] >= 19.5, "pt-l max_pad must grow for sz=18: {}", rf.layer_max_pad[2]);
            assert!(rf.layer_max_pad[3] >= 15.5, "mk-l max_pad must grow for sz=14: {}", rf.layer_max_pad[3]);
            let qls = rf.query_layers.as_ref().unwrap();
            assert_eq!(qls[1].as_ref().unwrap().delta_base_ptr(), Some(dd_bases[0]));
            assert_eq!(qls[2].as_ref().unwrap().delta_base_ptr(), Some(dd_bases[1]));
        }
        let mut fresh_dd = Renderer::new(&make_dd_style(&dd_pts, &dd_lines, &marker), view).unwrap();
        fresh_dd.enable_feature_queries();
        assert_eq!(dd_px, fresh_dd.render().unwrap(), "step 4 dd GeoJSON RGBA mismatch");
        assert_eq!(
            dd_idx.query_json(full_req).unwrap(),
            fresh_dd.take_feature_index().unwrap().query_json(full_req).unwrap(),
            "step 4 dd GeoJSON query mismatch"
        );
    }

    #[test]
    fn dirty_region_symbol_pin_updates_independent_and_colliding_labels() {
        let base_pins = vec![
            serde_json::json!({"type":"Feature","id":1,"properties":{},"geometry":{"type":"Point","coordinates":[0.0055,51.5030]}}),
            serde_json::json!({"type":"Feature","id":2,"properties":{},"geometry":{"type":"Point","coordinates":[0.0068,51.5036]}}),
        ];
        let sprite_json = br#"{"pin-a":{"width":12,"height":12,"x":0,"y":0,"pixelRatio":1},"pin-b":{"width":12,"height":12,"x":12,"y":0,"pixelRatio":1}}"#;
        let mut rgba = vec![0u8; 24 * 12 * 4];
        for y in 0..12 {
            for x in 0..24 {
                let off = (y * 24 + x) * 4;
                rgba[off..off + 4].copy_from_slice(if x < 12 { &[220, 40, 40, 255] } else { &[40, 80, 220, 255] });
            }
        }
        let sprite_png = encode_png(&rgba, 24, 12).unwrap();
        let provide = |r: &mut Renderer| {
            for res in r.needs() {
                if res.url.ends_with(".json") {
                    r.provide(&res.url, Some(sprite_json));
                } else if res.url.ends_with(".png") {
                    r.provide(&res.url, Some(&sprite_png));
                }
            }
        };
        let view = View {
            center: [0.0055, 51.503],
            zoom: 14.0,
            bearing: 0.0,
            width: 256,
            height: 256,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let full_req = r#"{"bounds":[0,0,256,256]}"#;

        for independent in [true, false] {
            let make_style = |lng: f64, lat: f64| {
                serde_json::json!({
                    "version": 8,
                    "sprite": "https://example.test/sprite",
                    "sources": {
                        "base": {"type": "geojson", "data": {"type": "FeatureCollection", "features": base_pins}},
                        "pin": {"type": "geojson", "data": {"type": "FeatureCollection", "features": [
                            {"type":"Feature","id":10,"properties":{},"geometry":{"type":"Point","coordinates":[lng,lat]}}
                        ]}}
                    },
                    "layers": [
                        {"id": "bg", "type": "background", "paint": {"background-color": "#ffffff"}},
                        {"id": "base-sym", "type": "symbol", "source": "base", "layout": {"icon-image": "pin-b"}},
                        {"id": "pin-dot", "type": "circle", "source": "pin", "paint": {"circle-radius": 5, "circle-color": "#22aa44"}},
                        {"id": "pin-sym", "type": "symbol", "source": "pin", "layout": {
                            "icon-image": "pin-a",
                            "icon-allow-overlap": independent,
                            "icon-ignore-placement": independent
                        }}
                    ]
                })
                .to_string()
            };
            let mut r = Renderer::new(&make_style(0.0040, 51.5025), view).unwrap();
            r.enable_feature_queries();
            provide(&mut r);
            let _ = r.render().unwrap();
            // Warmup edit to enter retained-frame mode.
            let warm = serde_json::json!({"type":"Feature","id":10,"properties":{},"geometry":{"type":"Point","coordinates":[0.0042,51.5026]}});
            r.update_geojson("pin", &[warm], &[]).unwrap();
            let _ = r.render().unwrap();

            // Move pin directly onto base pin 1 (causing collision hide when !independent),
            // then move it away again (revealing base pin 1 again!).
            for (step, (lng, lat)) in [(0.0055, 51.5030), (0.0068, 51.5036), (0.0044, 51.5027)].into_iter().enumerate()
            {
                let next = serde_json::json!({"type":"Feature","id":10,"properties":{},"geometry":{"type":"Point","coordinates":[lng,lat]}});
                r.update_geojson("pin", &[next], &[]).unwrap();
                assert!(
                    r.retained_frame.as_ref().is_some_and(|rf| !rf.dirty_symbol_layers.is_empty()),
                    "independent={independent} step={step} should track dirty symbol layer"
                );
                let px = r.render().unwrap();
                let idx = r.take_feature_index().unwrap();
                let mut fresh = Renderer::new(&make_style(lng, lat), view).unwrap();
                fresh.enable_feature_queries();
                provide(&mut fresh);
                assert_eq!(px, fresh.render().unwrap(), "independent={independent} step={step} RGBA mismatch");
                assert_eq!(
                    idx.query_json(full_req).unwrap(),
                    fresh.take_feature_index().unwrap().query_json(full_req).unwrap(),
                    "independent={independent} step={step} query mismatch"
                );
            }
        }
    }

    #[test]
    fn scroll_blit_integer_pans_match_fresh_renders() {
        let mut pts = Vec::new();
        let mut polys = Vec::new();
        let mut lines = Vec::new();
        for i in 0..400 {
            let lng = 0.001 + (i % 20) as f64 * 0.00045;
            let lat = 51.499 + (i / 20) as f64 * 0.00035;
            pts.push(serde_json::json!({"type":"Feature","id":i+1,"properties":{},"geometry":{"type":"Point","coordinates":[lng,lat]}}));
            let d = 0.00018;
            polys.push(serde_json::json!({"type":"Feature","id":i+1,"properties":{},"geometry":{"type":"Polygon","coordinates":[[[lng,lat],[lng+d,lat],[lng+d,lat+d],[lng,lat+d],[lng,lat]]]}}));
            lines.push(serde_json::json!({"type":"Feature","id":i+1,"properties":{},"geometry":{"type":"LineString","coordinates":[[lng,lat],[lng+d,lat+d]]}}));
        }
        let style = serde_json::json!({
            "version": 8,
            "sources": {
                "pts": {"type": "geojson", "data": {"type": "FeatureCollection", "features": pts}},
                "polys": {"type": "geojson", "data": {"type": "FeatureCollection", "features": polys}},
                "lines": {"type": "geojson", "data": {"type": "FeatureCollection", "features": lines}}
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#ffffff"}},
                {"id": "poly-l", "type": "fill", "source": "polys", "paint": {"fill-color": "#68d391", "fill-opacity": 0.6}},
                {"id": "line-l", "type": "line", "source": "lines", "paint": {"line-color": "#ed8936", "line-width": 2.0}},
                {"id": "pt-l", "type": "circle", "source": "pts", "paint": {"circle-radius": 3.5, "circle-color": "#3182ce", "circle-opacity": 0.65}}
            ]
        })
        .to_string();

        let pan_by = |base: View, dx_px: f64, dy_px: f64| -> View {
            let t = Transform::new(
                base.center,
                base.zoom,
                base.bearing,
                base.width as f64,
                base.height as f64,
                base.pixel_ratio,
            );
            let (sin, cos) = (-t.bearing_rad).sin_cos();
            let dcx = (-dx_px / base.pixel_ratio) * cos - (-dy_px / base.pixel_ratio) * sin;
            let dcy = (-dx_px / base.pixel_ratio) * sin + (-dy_px / base.pixel_ratio) * cos;
            let cx = (t.center[0] + dcx) / t.world_size;
            let cy = (t.center[1] + dcy) / t.world_size;
            let lng = cx * 360.0 - 180.0;
            let lat = tile::mercator_lat(cy);
            View { center: [lng, lat], ..base }
        };

        let full_req = r#"{"bounds":[0,0,256,256]}"#;
        for (bearing, queryable) in [(0.0, false), (0.0, true), (20.0, false)] {
            let v0 = View {
                center: [0.0055, 51.503],
                zoom: 14.0,
                bearing,
                width: 256,
                height: 256,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            };
            let mut r = Renderer::new(&style, v0).unwrap();
            if queryable {
                r.enable_feature_queries();
            }
            // Frame 0: cold render does NOT retain RetainedFrame.
            let _ = r.render().unwrap();
            assert!(r.retained_frame.is_none());
            // A pan with no reusable pixels must not enable retention.
            r.set_view(pan_by(v0, -256.0, 0.0));
            r.render().unwrap();
            assert!(r.retained_frame.is_none());
            r.set_view(v0);
            r.render().unwrap();
            assert!(r.retained_frame.is_none());
            // First small pan enables retention.
            let mut cur = pan_by(v0, -8.0, 0.0);
            r.set_view(cur);
            let _ = r.render().unwrap();
            assert!(r.retained_frame.is_some());

            // Subsequent integer pans (east, west, south, north, diagonal) must hit scroll blitting
            // and match a fresh render within at most 1/255 ULP rounding (0 diff on circles).
            for (dx, dy) in [(-8.0, 0.0), (12.0, 0.0), (0.0, -6.0), (0.0, 10.0), (-8.0, 6.0)] {
                cur = pan_by(cur, dx, dy);
                r.set_view(cur);
                assert!(
                    r.retained_frame.as_ref().and_then(|rf| rf.dirty.as_ref()).is_some(),
                    "bearing={bearing} q={queryable} pan ({dx},{dy}) should use scroll blit"
                );
                let px = r.render().unwrap();
                let idx = r.take_feature_index();
                let mut fresh = Renderer::new(&style, cur).unwrap();
                if queryable {
                    fresh.enable_feature_queries();
                }
                let fpx = fresh.render().unwrap();
                let max_ch_diff = px.iter().zip(&fpx).map(|(&a, &b)| a.abs_diff(b)).max().unwrap_or(0);
                let diff_px =
                    px.as_chunks::<4>().0.iter().zip(fpx.as_chunks::<4>().0.iter()).filter(|(a, b)| a != b).count();
                assert!(
                    max_ch_diff <= 1 && diff_px <= 2,
                    "bearing={bearing} q={queryable} pan ({dx},{dy}) mismatch: max_ch_diff={max_ch_diff}, diff_px={diff_px}"
                );
                if queryable {
                    let got = idx.unwrap();
                    let exp = fresh.take_feature_index().unwrap();
                    assert_eq!(got.query_json(full_req).unwrap(), exp.query_json(full_req).unwrap());
                }
            }
            // Fractional pan (+8.5px) must NOT scroll blit (no blur) and matches fresh byte-for-byte.
            cur = pan_by(cur, -8.5, 0.0);
            r.set_view(cur);
            assert!(r.retained_frame.is_none(), "fractional pan must drop retained frame");
            let px = r.render().unwrap();
            assert_eq!(px, Renderer::new(&style, cur).unwrap().render().unwrap());
            assert!(r.retained_frame.is_none(), "fractional pan must not re-arm retention");

            // At half overlap we still retain. One more pixel on either axis disqualifies the next pan.
            for (dx, dy, retain) in [(128.0, 0.0, true), (128.0, 1.0, false), (0.0, 1.0, true), (0.0, 256.0, false)] {
                cur = pan_by(cur, dx, dy);
                r.set_view(cur);
                r.render().unwrap();
                assert_eq!(r.retained_frame.is_some(), retain, "pan ({dx},{dy})");
            }
        }
    }
}
