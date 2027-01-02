//! Runtime source state, decoded tile storage, and centralized cache invalidation.

#[cfg(test)]
use crate::cache_profile;
use crate::expression;
use crate::expression::analysis::PropertyKeys;
use crate::expression::source::{DemEncoding, GeoJsonOptions, PromoteId, Source as VmSource, TiledSource};
use crate::geojson;
use crate::hash::{self, HashMap};
use crate::image;
use crate::mvt;
use crate::render;
use crate::supercluster;
use crate::tile::{self, TileId};
use crate::{J, PointBuffer, VectorLayers};
use std::rc::Rc;
use std::sync::Arc;

/// Typed source kind, replacing stringly-typed `ty: String` checks across the core renderer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceKind {
    Vector,
    Raster,
    RasterDem,
    GeoJson,
    Image,
    Unsupported,
}

impl SourceKind {
    /// Whether this source kind can be exported via `Renderer::export_tile`.
    #[inline]
    pub(crate) fn is_exportable(self) -> bool {
        !matches!(self, Self::Unsupported)
    }

    /// Whether this source kind stores raster or elevation tiles (as opposed to vector/GeoJSON).
    #[inline]
    pub(crate) fn is_raster(self) -> bool {
        matches!(self, Self::Raster | Self::RasterDem)
    }
}

#[derive(Clone, PartialEq)]
pub(crate) struct TileJson {
    pub(crate) tiles: Vec<String>,
    pub(crate) uses_ratio: bool,
    pub(crate) sparse: bool,
    pub(crate) minzoom: u8,
    pub(crate) maxzoom: u8,
    pub(crate) tms: bool,
    pub(crate) bounds: Option<[f64; 4]>,
    pub(crate) tile_size: f64,
    pub(crate) encoding: DemEncoding,
}

impl TileJson {
    // The VM resolves style overrides. Integer zoom bounds and density
    // variants belong to the renderer's tile grid.
    pub(crate) fn resolve(source: &TiledSource, doc: Option<&J>) -> (Self, Option<Arc<str>>) {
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
        (grid, meta.attribution.map(Arc::from))
    }
}

/// The source `filter`: features of a FeatureCollection are kept where it evaluates to true
/// (at zoom 0, against the GeoJSON properties and id). Without a filter all are.
fn geojson_filter<'a>(
    filter: Option<&'a expression::Expression>,
    check: &'a (dyn Fn(&str) -> bool + Sync),
) -> impl FnMut(&J, &J) -> bool + 'a {
    let mut scan = filter.map(|e| e.scan());
    move |id, props| {
        let Some(scan) = &mut scan else { return true };
        let properties = match expression::Value::from_json(props) {
            expression::Value::Object(o) => expression::Properties::Object(o),
            _ => Default::default(),
        };
        let mut feature = expression::Feature::new(properties);
        feature.id = (!id.is_null()).then(|| expression::Value::from_json(id));
        let ctx = expression::EvalContext::new(&feature).with_supported_script(check);
        matches!(scan.evaluate(&ctx), expression::Value::Bool(true))
    }
}

#[derive(Clone)]
pub(crate) struct GeoJsonConfig {
    filter: Option<std::sync::Arc<expression::Expression>>,
    options: geojson::Options,
}

impl GeoJsonConfig {
    pub(crate) fn builder(&self, count: usize) -> geojson::Builder {
        geojson::Builder::new(self.options.clone(), count, self.filter.is_none())
    }

    pub(crate) fn filter<'a>(&'a self, check: &'a (dyn Fn(&str) -> bool + Sync)) -> impl FnMut(&J, &J) -> bool + 'a {
        geojson_filter(self.filter.as_deref(), check)
    }

    pub(crate) fn from_options(o: GeoJsonOptions, identity: bool) -> Self {
        let scale = geojson::EXTENT / 512.0;
        let cluster = o.cluster.map(|c| supercluster::Options {
            max_zoom: c.max_zoom.min(tile::MAX_TILE_ZOOM),
            min_points: c.min_points,
            radius: c.radius * scale,
            extent: geojson::EXTENT,
            generate_id: o.generate_id,
            identity,
            promote_id: o.promote_id.clone().or_else(|| o.layer_promote_id.clone()),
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
                height_mode: Default::default(),
                identity,
            },
        }
    }

    /// Like `build` with a downloaded document. Also whether it has a GeoJSON type.
    pub(crate) fn read(
        &self,
        bytes: &[u8],
        check: &(dyn Fn(&str) -> bool + Sync),
    ) -> Option<(geojson::GeoJsonIndex, bool)> {
        let mut keep = self.filter(check);
        geojson::GeoJsonIndex::read(bytes, self.options.clone(), &mut |id, properties| {
            self.filter.is_none() || keep(id, properties)
        })
    }

    pub(crate) fn build(
        &self,
        mut data: J,
        check: &(dyn Fn(&str) -> bool + Sync),
        inline: bool,
    ) -> geojson::GeoJsonIndex {
        // Preserve source order. Indexing assigns generateId from the filtered positions.
        if self.filter.is_some()
            && data["type"] == "FeatureCollection"
            && let Some(features) = data.get_mut("features").and_then(J::as_array_mut)
        {
            let mut keep = self.filter(check);
            features.retain(|f| keep(&f["id"], &f["properties"]));
        }
        let mut index = geojson::GeoJsonIndex::new(&data, self.options.clone());
        if inline && self.filter.is_none() {
            index.enable_updates(&data);
        }
        index
    }
}

#[cfg(test)]
pub(crate) fn geojson_index(data: &J, src: &J) -> geojson::GeoJsonIndex {
    GeoJsonConfig::from_options(GeoJsonOptions::from_json(src), false).build(
        data.clone(),
        &crate::symbol::is_supported_script,
        true,
    )
}

#[derive(Clone)]
pub(crate) enum PendingConfig {
    TileJson(Arc<TiledSource>),
    GeoJson(Box<GeoJsonConfig>),
}

impl PendingConfig {
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::TileJson(_) => "tilejson",
            Self::GeoJson(_) => "geojson",
        }
    }

    /// The source data in a downloaded document, and why it is of no use. `None` means it is missing.
    pub(crate) fn load(
        &self,
        bytes: Option<&[u8]>,
        check: &(dyn Fn(&str) -> bool + Sync),
        attribution: &mut Option<Arc<str>>,
    ) -> (Data, Option<&'static str>) {
        let invalid = bytes.map(|_| "it is not valid JSON");
        match self {
            Self::GeoJson(config) => {
                let Some((index, known)) = bytes.and_then(|b| config.read(b, check)) else {
                    return (Data::Failed, invalid);
                };
                // An API can answer with a JSON error message. It has no features.
                (Data::GeoJson { index: Arc::new(index), inline: None }, (!known).then_some("it has no GeoJSON type"))
            }
            Self::TileJson(overrides) => {
                let Some(doc) = bytes.and_then(|b| serde_json::from_slice::<J>(b).ok()) else {
                    *attribution = overrides.tile_json(None).attribution.map(Arc::from);
                    return (Data::Failed, invalid);
                };
                let (tiles, resolved) = TileJson::resolve(overrides, Some(&doc));
                // Metadata may change without invalidating any decoded tiles.
                *attribution = resolved;
                let problem = tiles.tiles.is_empty().then_some("it lists no tile URLs");
                (Data::Tiled(tiles), problem)
            }
        }
    }
}

#[derive(Clone)]
pub(crate) enum Data {
    /// Waiting for a TileJSON / GeoJSON document at this URL.
    Pending(String, PendingConfig),
    Failed,
    Tiled(TileJson),
    GeoJson {
        index: Arc<geojson::GeoJsonIndex>,
        // Retain the compiled filter and cluster options for inline replacements.
        // URL-backed sources keep the existing request lifecycle.
        inline: Option<Arc<GeoJsonConfig>>,
    },
    /// Image source: URL, corner coordinates (tl, tr, br, bl) and the decoded image.
    Image {
        url: String,
        coordinates: [[f64; 2]; 4],
        texture: Option<Option<Arc<image::Texture>>>,
    },
}

#[derive(Clone)]
pub(crate) enum TileData {
    Vector(Arc<mvt::CachedLayers>),
    Raster(Arc<image::Texture>),
    Dem(Rc<render::dem::SharedDem>),
}

impl TileData {
    pub(crate) fn bytes(&self) -> usize {
        match self {
            Self::Vector(layers) => layers.bytes(),
            Self::Raster(tex) => tex.bytes(),
            Self::Dem(dem) => dem.bytes(),
        }
    }
}

/// All style layers that consume this source layer share the decoded tile,
/// including when the camera crosses a zoom boundary.
#[derive(Clone)]
pub(crate) struct LayerRequirements {
    pub(crate) max_zoom: f64,
    pub(crate) keys: PropertyKeys,
    pub(crate) queryable: bool,
}

#[derive(Clone)]
pub(crate) struct CompiledSource {
    pub(crate) attribution: Option<Arc<str>>,
    pub(crate) kind: SourceKind,
    pub(crate) dem_factors: [f64; 4],
    pub(crate) data: Data,
    pub(crate) requirements: Arc<HashMap<String, LayerRequirements>>,
}

// A missing entry in a layer map reads the property named "undefined".
pub(crate) fn promoted_key(promote: &PromoteId, name: &str) -> String {
    promote.property_for_layer(name).unwrap_or("undefined").to_owned()
}

impl CompiledSource {
    fn tiled(kind: SourceKind, mut source: TiledSource) -> (Self, Option<PromoteId>) {
        let promote = source.promote_id.take().filter(|p| !matches!(p, PromoteId::Property(key) if key.is_empty()));
        let dem_factors = source.dem_factors;
        let (data, attribution) = match source.url.take() {
            // Even with inline templates, the TileJSON can supply other fields.
            Some(url) if !url.is_empty() => {
                let attribution = source.tile_json(None).attribution.map(Arc::from);
                (Data::Pending(url, PendingConfig::TileJson(Arc::new(source))), attribution)
            }
            _ => {
                let (tiles, attribution) = TileJson::resolve(&source, None);
                (Data::Tiled(tiles), attribution)
            }
        };
        (Self { kind, dem_factors, data, attribution, requirements: Default::default() }, promote)
    }

    #[cfg(test)]
    pub(crate) fn from_source(
        source: VmSource,
        identity_proj: bool,
        script_check: &(dyn Fn(&str) -> bool + Sync),
    ) -> (Self, Option<PromoteId>) {
        Self::from_source_height(source, identity_proj, script_check, geojson::HeightMode::None)
    }

    pub(crate) fn from_source_height(
        source: VmSource,
        identity_proj: bool,
        script_check: &(dyn Fn(&str) -> bool + Sync),
        mode: geojson::HeightMode,
    ) -> (Self, Option<PromoteId>) {
        let mut attribution = None;
        let (kind, data) = match source {
            VmSource::Vector(src) => return Self::tiled(SourceKind::Vector, src),
            VmSource::Raster(src) => return Self::tiled(SourceKind::Raster, src),
            VmSource::RasterDem(src) => return Self::tiled(SourceKind::RasterDem, src),
            VmSource::GeoJson(mut src) => {
                attribution = src.options.attribution.take().map(Arc::from);
                let mut config = GeoJsonConfig::from_options(src.options, identity_proj);
                if cfg!(feature = "gpu-prototype") {
                    config.options.height_mode = mode;
                }
                let data = match src.data {
                    J::String(url) => Data::Pending(url, PendingConfig::GeoJson(Box::new(config))),
                    data => Data::GeoJson {
                        index: Arc::new(config.build(data, script_check, true)),
                        inline: Some(Arc::new(config)),
                    },
                };
                (SourceKind::GeoJson, data)
            }
            VmSource::Image(src) => {
                let url = src.url.unwrap_or_default();
                let texture = url.is_empty().then_some(None);
                (SourceKind::Image, Data::Image { url, coordinates: src.coordinates, texture })
            }
            _ => (SourceKind::Unsupported, Data::Failed),
        };
        (Self { kind, attribution, dem_factors: [1., 1., 1., 0.], data, requirements: Default::default() }, None)
    }
}

/// Exact inputs used to build a cached backfilled DEM tile:
/// `(data_id, neighbor_data_ids_in_8_directions, identity_projection, direct_warp)`.
/// A neighbor can be two tiles of the next zoom.
pub(crate) type DemTileKey = (TileId, [[Option<TileId>; 2]; 8], bool, bool);

/// What decides which layers draw a tile, and which features pass their filters.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct DrawZoom {
    pub(crate) view: f64,
    pub(crate) overscaled: u8,
}

/// Decoded tile cache shared by tiled sources (`Vector`, `Raster`, `RasterDem`).
#[derive(Default)]
pub(crate) struct TileCache {
    /// Decoded tiles; `None` when the host could not fetch (or decode) it.
    pub(crate) tiles: HashMap<TileId, Option<TileData>>,
    /// Other density of a `{ratio}` source. Both variants age with the same tile ID.
    pub(crate) other_density: HashMap<TileId, Option<TileData>>,
    /// Expired tiles, likewise used until replaced. May name tiles that are no longer kept.
    pub(crate) stale_tiles: hash::HashSet<TileId>,
    /// The draws that needed each data tile, including tiles still to arrive.
    pub(crate) last_used: std::cell::RefCell<HashMap<TileId, Uses>>,
    /// The zoom that all draws of a tile have in common, from the first request on. Once it arrives, only the
    /// features drawn at this zoom are kept (see `Renderer::drop_undrawn`). `None` keeps all of them.
    pub(crate) only_zoom: std::cell::RefCell<HashMap<TileId, Option<DrawZoom>>>,
}

impl TileCache {
    fn clear(&mut self) {
        self.only_zoom.get_mut().clear();
        self.tiles.clear();
        self.other_density.clear();
        self.stale_tiles.clear();
        self.last_used.get_mut().clear();
    }

    fn expire(&mut self) {
        self.stale_tiles = self.tiles.keys().chain(self.other_density.keys()).copied().collect();
    }

    fn evict(&mut self, live: LiveTickets) -> hash::HashSet<TileId> {
        let (tiles, other) = (&self.tiles, &self.other_density);
        let evicted = evict_old(self.last_used.get_mut(), live, |id| tiles.contains_key(id) || other.contains_key(id));
        if !evicted.is_empty() {
            self.tiles.retain(|id, _| !evicted.contains(id));
            self.other_density.retain(|id, _| !evicted.contains(id));
            self.stale_tiles.retain(|id| !evicted.contains(id));
            self.only_zoom.get_mut().retain(|id, _| !evicted.contains(id));
        }
        evicted
    }
}

/// Vector tile slices and layer buckets shared by `Vector` and `GeoJson` sources.
#[derive(Default)]
pub(crate) struct VectorCache {
    /// GeoJSON tiles and overzoom slices shared by glyph discovery and all style layers.
    /// Include the data tile so fallback parents cannot share the wrong slice, and the buffer
    /// of its points.
    pub(crate) vector_layers: std::cell::RefCell<HashMap<(TileId, TileId, PointBuffer), VectorLayers>>,
    /// Layer buckets by `(data tile, canonical tile, overscaled zoom)`, kept across views.
    pub(crate) buckets: std::cell::RefCell<HashMap<(TileId, TileId, u8), Rc<render::TileBuckets>>>,
}

impl VectorCache {
    fn clear(&mut self) {
        self.vector_layers.get_mut().clear();
        self.buckets.get_mut().clear();
    }

    fn retain_buckets(&mut self, keep: &mut dyn FnMut(&render::BucketKey) -> bool) {
        self.buckets.get_mut().retain(|_, buckets| {
            buckets.borrow_mut().retain(|k, _| keep(k));
            !buckets.borrow().is_empty()
        });
    }
}

/// Kind-specific caches owned by a [`Source`].
///
/// Separates tiled, vector, GeoJSON, and DEM caches by [`SourceKind`] so impossible kind/cache
/// combinations are unrepresentable and non-vector sources do not carry unused hash maps or DEM
/// parameters.
pub(crate) enum SourceStorage {
    #[cfg(feature = "gpu-prototype")]
    Batch(Box<crate::batch::Batch>),
    Vector {
        tiled: TileCache,
        vector: VectorCache,
        /// A hot parent can supply many distinct overzoom children. Age those slices separately.
        slice_last_used: std::cell::RefCell<HashMap<(TileId, TileId), Uses>>,
        /// Whether tiles keep every source layer, not only the style's (once exported).
        all_layers: bool,
        /// Zoom bounds and property reads by MVT layer.
        requirements: Arc<HashMap<String, LayerRequirements>>,
    },
    GeoJson {
        /// The draws that needed each canonical tile.
        last_used: std::cell::RefCell<HashMap<TileId, Uses>>,
        vector: VectorCache,
        /// Per-tile `(world, row)` ordinal tables for large edited GeoJSON tiles (enabling O(log N)
        /// in-place tile patching without adding any memory to static or cold renders).
        geojson_tile_rows: std::cell::RefCell<HashMap<TileId, Vec<(u8, usize)>>>,
    },
    Raster {
        tiled: TileCache,
    },
    RasterDem {
        tiled: TileCache,
        factors: [f64; 4],
        /// Backfilled DEM tiles (with lazily prepared hillshade slopes) by `(canonical_tile, wrap)`.
        dem_tiles: std::cell::RefCell<HashMap<(TileId, i32), (DemTileKey, Rc<render::dem::DemTile>)>>,
    },
    None,
}

pub(crate) struct Source {
    pub(crate) attribution: Option<Arc<str>>,
    #[cfg(feature = "render-tests")]
    pub(crate) paused_cover: Option<Vec<crate::tile::RenderTile>>,
    pub(crate) kind: SourceKind,
    pub(crate) data: Data,
    /// The remote TileJSON or GeoJSON document this source started as. `set_style` recognizes
    /// unchanged TileJSON sources by it, and `expire` requests it again.
    pub(crate) origin: Option<(String, PendingConfig)>,
    /// Whether the document at `origin`, or the image, has expired. It is used until replaced.
    pub(crate) stale: bool,
    pub(crate) storage: SourceStorage,
}

pub(crate) fn property_keys_cover(old: &PropertyKeys, new: &PropertyKeys) -> bool {
    match (old, new) {
        (PropertyKeys::All, _) => true,
        (PropertyKeys::Known(_), PropertyKeys::All) => false,
        (PropertyKeys::Known(a), PropertyKeys::Known(b)) => b.is_subset(a),
    }
}

pub(crate) fn requirements_cover(
    old: &HashMap<String, LayerRequirements>,
    new: &HashMap<String, LayerRequirements>,
) -> bool {
    new.iter().all(|(layer, req)| old.get(layer).is_some_and(|prev| property_keys_cover(&prev.keys, &req.keys)))
}

impl Source {
    /// Source zoom limit used to scale overzoomed lines.
    pub(crate) fn line_maxzoom(&self) -> Option<u8> {
        match &self.data {
            Data::Tiled(tiles) => Some(tiles.maxzoom),
            Data::GeoJson { index, .. } => Some(index.maxzoom()),
            _ => None,
        }
    }

    fn geojson_storage() -> SourceStorage {
        SourceStorage::GeoJson {
            last_used: Default::default(),
            vector: VectorCache::default(),
            geojson_tile_rows: Default::default(),
        }
    }

    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn batch(&self) -> Option<&crate::batch::Batch> {
        if let SourceStorage::Batch(batch) = &self.storage { Some(batch) } else { None }
    }

    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn remove_batch(&mut self) {
        if self.batch().is_some() {
            self.storage = Self::geojson_storage();
        }
    }

    pub(crate) fn from_compiled(def: CompiledSource) -> Self {
        let origin = match &def.data {
            Data::Pending(url, config) => Some((url.clone(), config.clone())),
            _ => None,
        };
        let storage = match def.kind {
            SourceKind::Vector => SourceStorage::Vector {
                tiled: TileCache::default(),
                vector: VectorCache::default(),
                slice_last_used: Default::default(),
                all_layers: false,
                requirements: def.requirements,
            },
            SourceKind::GeoJson => Self::geojson_storage(),
            SourceKind::Raster => SourceStorage::Raster { tiled: TileCache::default() },
            SourceKind::RasterDem => SourceStorage::RasterDem {
                tiled: TileCache::default(),
                factors: def.dem_factors,
                dem_tiles: Default::default(),
            },
            SourceKind::Image | SourceKind::Unsupported => SourceStorage::None,
        };
        Self {
            #[cfg(feature = "render-tests")]
            paused_cover: None,
            kind: def.kind,
            attribution: def.attribution,
            data: def.data,
            origin,
            stale: false,
            storage,
        }
    }

    #[inline]
    pub(crate) fn tiled(&self) -> Option<&TileCache> {
        match &self.storage {
            SourceStorage::Vector { tiled, .. }
            | SourceStorage::Raster { tiled }
            | SourceStorage::RasterDem { tiled, .. } => Some(tiled),
            SourceStorage::GeoJson { .. } | SourceStorage::None => None,
            #[cfg(feature = "gpu-prototype")]
            SourceStorage::Batch(_) => None,
        }
    }

    #[inline]
    pub(crate) fn tiled_mut(&mut self) -> Option<&mut TileCache> {
        match &mut self.storage {
            SourceStorage::Vector { tiled, .. }
            | SourceStorage::Raster { tiled }
            | SourceStorage::RasterDem { tiled, .. } => Some(tiled),
            SourceStorage::GeoJson { .. } | SourceStorage::None => None,
            #[cfg(feature = "gpu-prototype")]
            SourceStorage::Batch(_) => None,
        }
    }

    #[inline]
    pub(crate) fn tiles(&self) -> Option<&HashMap<TileId, Option<TileData>>> {
        self.tiled().map(|t| &t.tiles)
    }

    #[inline]
    pub(crate) fn tile(&self, id: &TileId) -> Option<&Option<TileData>> {
        self.tiles().and_then(|tiles| tiles.get(id))
    }

    /// Only a decoded raster can be drawn or participate in a crossfade.
    pub(crate) fn raster_texture(&self, id: &TileId) -> Option<&Arc<image::Texture>> {
        match self.tile(id)?.as_ref()? {
            TileData::Raster(tex) => Some(tex),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn vector_cache(&self) -> Option<&VectorCache> {
        match &self.storage {
            SourceStorage::Vector { vector, .. } | SourceStorage::GeoJson { vector, .. } => Some(vector),
            SourceStorage::Raster { .. } | SourceStorage::RasterDem { .. } | SourceStorage::None => None,
            #[cfg(feature = "gpu-prototype")]
            SourceStorage::Batch(_) => None,
        }
    }

    #[inline]
    pub(crate) fn vector_cache_mut(&mut self) -> Option<&mut VectorCache> {
        match &mut self.storage {
            SourceStorage::Vector { vector, .. } | SourceStorage::GeoJson { vector, .. } => Some(vector),
            SourceStorage::Raster { .. } | SourceStorage::RasterDem { .. } | SourceStorage::None => None,
            #[cfg(feature = "gpu-prototype")]
            SourceStorage::Batch(_) => None,
        }
    }

    #[inline]
    pub(crate) fn buckets(
        &self,
    ) -> Option<&std::cell::RefCell<HashMap<(TileId, TileId, u8), Rc<render::TileBuckets>>>> {
        self.vector_cache().map(|v| &v.buckets)
    }

    #[inline]
    pub(crate) fn buckets_mut(&mut self) -> Option<&mut HashMap<(TileId, TileId, u8), Rc<render::TileBuckets>>> {
        self.vector_cache_mut().map(|v| v.buckets.get_mut())
    }

    #[inline]
    pub(crate) fn vector_layers(
        &self,
    ) -> Option<&std::cell::RefCell<HashMap<(TileId, TileId, PointBuffer), VectorLayers>>> {
        self.vector_cache().map(|v| &v.vector_layers)
    }

    #[inline]
    pub(crate) fn dem_factors(&self) -> [f64; 4] {
        match &self.storage {
            SourceStorage::RasterDem { factors, .. } => *factors,
            _ => [1., 1., 1., 0.],
        }
    }

    #[inline]
    pub(crate) fn dem_tiles(
        &self,
    ) -> Option<&std::cell::RefCell<HashMap<(TileId, i32), (DemTileKey, Rc<render::dem::DemTile>)>>> {
        match &self.storage {
            SourceStorage::RasterDem { dem_tiles, .. } => Some(dem_tiles),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn all_layers(&self) -> bool {
        matches!(self.storage, SourceStorage::Vector { all_layers: true, .. })
    }

    #[inline]
    pub(crate) fn requirements(&self) -> Option<&Arc<HashMap<String, LayerRequirements>>> {
        match &self.storage {
            SourceStorage::Vector { requirements, .. } => Some(requirements),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn requirements_mut(&mut self) -> Option<&mut Arc<HashMap<String, LayerRequirements>>> {
        match &mut self.storage {
            SourceStorage::Vector { requirements, .. } => Some(requirements),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn last_used(&self) -> Option<&std::cell::RefCell<HashMap<TileId, Uses>>> {
        match &self.storage {
            SourceStorage::Vector { tiled, .. }
            | SourceStorage::Raster { tiled }
            | SourceStorage::RasterDem { tiled, .. } => Some(&tiled.last_used),
            SourceStorage::GeoJson { last_used, .. } => Some(last_used),
            SourceStorage::None => None,
            #[cfg(feature = "gpu-prototype")]
            SourceStorage::Batch(_) => None,
        }
    }

    #[inline]
    pub(crate) fn stamp_used(&self, id: TileId, clock: u64) {
        if let Some(last_used) = self.last_used() {
            stamp(&mut last_used.borrow_mut(), id, clock);
        }
    }

    #[inline]
    pub(crate) fn stamp_slice_used(&self, data: TileId, canonical: TileId, clock: u64) {
        if let SourceStorage::Vector { slice_last_used, .. } = &self.storage {
            stamp(&mut slice_last_used.borrow_mut(), (data, canonical), clock);
        }
    }

    /// Look up or slice a canonical GeoJSON tile, updating its row ordinal cache in lockstep.
    pub(crate) fn cached_geojson_layers(&self, index: &geojson::GeoJsonIndex, canonical: TileId) -> VectorLayers {
        let SourceStorage::GeoJson { vector, geojson_tile_rows, .. } = &self.storage else {
            unreachable!("GeoJson data requires GeoJson source storage");
        };
        vector
            .vector_layers
            .borrow_mut()
            .entry((canonical, canonical, PointBuffer::Geometry))
            .or_insert_with(|| {
                let (layer, rows) = index.tile_with_rows(canonical.z, canonical.x, canonical.y);
                if let Some(rows) = rows {
                    geojson_tile_rows.borrow_mut().insert(canonical, rows);
                } else {
                    geojson_tile_rows.borrow_mut().remove(&canonical);
                }
                VectorLayers::Ready(Arc::new(vec![layer].into()))
            })
            .clone()
    }

    /// Apply an incremental GeoJSON update to cached tiles and drop affected layer buckets.
    pub(crate) fn apply_geojson_update(
        &mut self,
        update: geojson::Update,
    ) -> (geojson::Dirty, Vec<(TileId, usize)>, bool) {
        let Data::GeoJson { index, .. } = &mut self.data else { unreachable!() };
        let index = Arc::make_mut(index);
        let dirty = index.commit_update(update);
        let mut patched: Vec<(TileId, usize)> = Vec::new();
        // The edited features of each patched tile, as a range of `patched`.
        let mut patched_tiles = HashMap::default();
        let patchable = (1..=geojson::MAX_PATCHED_ROWS).contains(&dirty.changed_rows().len());
        let mut all_dirty = !patchable;
        if let SourceStorage::GeoJson { vector, geojson_tile_rows, .. } = &mut self.storage {
            let vector_layers = vector.vector_layers.get_mut();
            let tile_rows = geojson_tile_rows.get_mut();
            vector_layers.retain(|&(_, t, _), layers| {
                if !dirty.touches(t) {
                    return true;
                }
                let start = patched.len();
                // A tile that is made again, such as one with few features, does not affect the others.
                if patchable
                    && let VectorLayers::Ready(arc) = layers
                    && arc.first().is_some_and(|layer| layer.features.len() > geojson::PATCHED_TILE)
                    // Tiles from before the first edit have no rows yet.
                    && let ordinals = tile_rows.entry(t).or_insert_with(|| index.original_rows(t))
                    && let Some(layer) = Arc::make_mut(arc).first_mut()
                    && index.try_patch_tile(t, layer, ordinals, dirty.changed_rows(), &mut patched)
                {
                    patched_tiles.insert(t, start..patched.len());
                    return true;
                }
                tile_rows.remove(&t);
                all_dirty = true;
                false
            });
            vector.buckets.get_mut().retain(|&(_, t, _), buckets| {
                if !dirty.touches(t) {
                    return true;
                }
                // Drawing completes the kept buckets: only it knows the layers and their filters.
                let (Some(range), Some(buckets)) = (patched_tiles.get(&t), Rc::get_mut(buckets)) else {
                    return false;
                };
                let features: Vec<usize> = patched[range.clone()].iter().map(|&(_, i)| i).collect();
                let buckets = buckets.get_mut();
                buckets.retain(|_, bucket| crate::render::keep_edited(bucket.as_ref(), &features));
                !buckets.is_empty()
            });
        }
        (dirty, patched, all_dirty)
    }

    #[cfg(test)]
    pub(crate) fn slice_last_used(&self) -> Option<&std::cell::RefCell<HashMap<(TileId, TileId), Uses>>> {
        match &self.storage {
            SourceStorage::Vector { slice_last_used, .. } => Some(slice_last_used),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn geojson_tile_rows(&self) -> Option<&std::cell::RefCell<HashMap<TileId, Vec<(u8, usize)>>>> {
        match &self.storage {
            SourceStorage::GeoJson { geojson_tile_rows, .. } => Some(geojson_tile_rows),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn set_all_layers(&mut self, all_layers: bool) {
        if let SourceStorage::Vector { all_layers: slot, .. } = &mut self.storage {
            *slot = all_layers;
        }
    }

    /// Build the new style's source, carrying over fetched TileJSON, decoded tiles, or image
    /// textures when the source definition is compatible and (for vector tiles) already decoded
    /// every property key required by the new style.
    pub(crate) fn reuse_from(old: Self, def: CompiledSource) -> Self {
        let same_kind =
            old.kind == def.kind && old.dem_factors().map(f64::to_bits) == def.dem_factors.map(f64::to_bits);
        if !same_kind {
            return Self::from_compiled(def);
        }
        // A compatible style keeps the committed rows and replaces the base
        // definition used when the host detaches the batch.
        #[cfg(feature = "gpu-prototype")]
        if matches!(old.storage, SourceStorage::Batch(_)) {
            return Self { storage: old.storage, ..Self::from_compiled(def) };
        }
        let can_reuse_tiles = def.kind != SourceKind::Vector
            || old.all_layers()
            || old.requirements().is_some_and(|req| requirements_cover(req, &def.requirements));
        // Slices, buckets and backfilled DEM tiles are always built again.
        let reuse_tiles = |old_storage: SourceStorage, def: CompiledSource| {
            let mut next = Self::from_compiled(def);
            if !can_reuse_tiles {
                return next;
            }
            match (old_storage, &mut next.storage) {
                (
                    SourceStorage::Vector { tiled, all_layers, .. },
                    SourceStorage::Vector { tiled: next_tiled, all_layers: next_all, .. },
                ) => {
                    *next_tiled = tiled;
                    *next_all = all_layers;
                }
                (SourceStorage::Raster { tiled }, SourceStorage::Raster { tiled: next_tiled })
                | (SourceStorage::RasterDem { tiled, .. }, SourceStorage::RasterDem { tiled: next_tiled, .. }) => {
                    *next_tiled = tiled;
                }
                _ => {}
            }
            next
        };
        match (old.data, &def.data) {
            (Data::Tiled(old_tj), Data::Tiled(new_tj)) if old.origin.is_none() && old_tj == *new_tj => {
                reuse_tiles(old.storage, def)
            }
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
                    ..reuse_tiles(old.storage, def)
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

    /// Replace the content of an expired document. Tiles stay in use if only their URLs changed.
    pub(crate) fn refresh(&mut self, next: Data) {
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
    pub(crate) fn clear_tiles(&mut self) {
        match &mut self.storage {
            SourceStorage::Vector { tiled, vector, slice_last_used, .. } => {
                tiled.clear();
                vector.clear();
                slice_last_used.get_mut().clear();
            }
            SourceStorage::GeoJson { last_used, vector, geojson_tile_rows } => {
                last_used.get_mut().clear();
                vector.clear();
                geojson_tile_rows.get_mut().clear();
            }
            SourceStorage::Raster { tiled } => tiled.clear(),
            SourceStorage::RasterDem { tiled, dem_tiles, .. } => {
                tiled.clear();
                dem_tiles.get_mut().clear();
            }
            SourceStorage::None => {}
            #[cfg(feature = "gpu-prototype")]
            SourceStorage::Batch(_) => {}
        }
    }

    /// Drop what is built from the tiles: slices, GeoJSON row indices, DEM tiles, and layer buckets.
    pub(crate) fn clear_derived(&mut self) {
        match &mut self.storage {
            SourceStorage::Vector { vector, slice_last_used, .. } => {
                vector.clear();
                slice_last_used.get_mut().clear();
            }
            SourceStorage::GeoJson { vector, geojson_tile_rows, .. } => {
                vector.clear();
                geojson_tile_rows.get_mut().clear();
            }
            SourceStorage::RasterDem { dem_tiles, .. } => dem_tiles.get_mut().clear(),
            SourceStorage::Raster { .. } | SourceStorage::None => {}
            #[cfg(feature = "gpu-prototype")]
            SourceStorage::Batch(_) => {}
        }
    }

    /// Drop cached layer buckets while keeping decoded tiles and slices.
    pub(crate) fn clear_buckets(&mut self) {
        if let Some(buckets) = self.buckets_mut() {
            buckets.clear();
        }
    }

    /// Retain only layer buckets matching `keep`, dropping tile entries that become empty.
    pub(crate) fn retain_buckets(&mut self, keep: &mut dyn FnMut(&render::BucketKey) -> bool) {
        if let Some(vector) = self.vector_cache_mut() {
            vector.retain_buckets(keep);
        }
    }

    /// Drop cached symbol buckets while keeping other layer buckets and decoded tiles.
    pub(crate) fn clear_symbol_buckets(&mut self) {
        self.retain_buckets(&mut |key| !matches!(key, render::BucketKey::Symbol { .. }));
    }

    /// Drop all derived caches (slices, GeoJSON row indices, DEM tiles, layer buckets) built from data tile `tile`.
    pub(crate) fn invalidate_tile_derived(&mut self, tile: TileId) {
        match &mut self.storage {
            SourceStorage::Vector { vector, slice_last_used, .. } => {
                slice_last_used.get_mut().retain(|&(data, _), _| data != tile);
                vector.vector_layers.get_mut().retain(|&(data, _, _), _| data != tile);
                vector.buckets.get_mut().retain(|&(data, _, _), _| data != tile);
            }
            SourceStorage::GeoJson { vector, geojson_tile_rows, .. } => {
                vector.vector_layers.get_mut().retain(|&(data, _, _), _| data != tile);
                geojson_tile_rows.get_mut().remove(&tile);
                vector.buckets.get_mut().retain(|&(data, _, _), _| data != tile);
            }
            SourceStorage::RasterDem { dem_tiles, .. } => {
                // A refreshed or newly provided DEM tile can supply the 2px border of any neighbor.
                dem_tiles.get_mut().clear();
            }
            SourceStorage::Raster { .. } | SourceStorage::None => {}
            #[cfg(feature = "gpu-prototype")]
            SourceStorage::Batch(_) => {}
        }
    }

    /// Mark every resident tile (across both densities) as expired so the next render refetches it.
    pub(crate) fn expire_tiles(&mut self) {
        if let Some(tiled) = self.tiled_mut() {
            tiled.expire();
        }
    }

    /// Ensure a vector source decodes all source layers (needed for tile export). Returns `true`
    /// when previously filtered tiles had to be dropped.
    pub(crate) fn enable_all_layers(&mut self) -> bool {
        if let SourceStorage::Vector { all_layers, .. } = &mut self.storage
            && !*all_layers
        {
            *all_layers = true;
            self.clear_tiles();
            true
        } else {
            false
        }
    }

    /// Swap primary and secondary density tile maps when pixel density crosses 1x/2x on a `{ratio}`
    /// source. Returns `true` when this source is a raster that swapped densities.
    pub(crate) fn swap_density(&mut self) -> bool {
        if matches!(&self.data, Data::Tiled(tj) if tj.uses_ratio) {
            if let Some(tiled) = self.tiled_mut() {
                std::mem::swap(&mut tiled.tiles, &mut tiled.other_density);
            }
            self.clear_derived();
            self.kind == SourceKind::Raster
        } else {
            false
        }
    }

    /// Drop cached tiles and derived data to free memory, optionally keeping one hot vector parent
    /// tile from the current frame (`clock`).
    pub(crate) fn trim_for_memory(&mut self, keep_parent: bool, clock: u64) {
        match &mut self.storage {
            SourceStorage::Vector { tiled, vector, slice_last_used, .. } => {
                // Break ties deterministically when a view spans several parents.
                let parent = if keep_parent {
                    slice_last_used
                        .get_mut()
                        .iter()
                        .filter(|&(&(id, _), uses)| {
                            uses.contains(clock) && matches!(tiled.tiles.get(&id), Some(Some(TileData::Vector(_))))
                        })
                        .map(|(&(id, _), _)| id)
                        .min()
                } else {
                    None
                };
                tiled.other_density.clear();
                tiled.only_zoom.get_mut().retain(|id, _| Some(*id) == parent);
                tiled.tiles.retain(|id, _| Some(*id) == parent);
                tiled.stale_tiles.retain(|id| Some(*id) == parent);
                tiled.last_used.get_mut().retain(|id, _| Some(*id) == parent);
                vector.clear();
                slice_last_used.get_mut().clear();
            }
            SourceStorage::GeoJson { last_used, vector, geojson_tile_rows } => {
                last_used.get_mut().clear();
                vector.clear();
                geojson_tile_rows.get_mut().clear();
            }
            SourceStorage::Raster { tiled } => tiled.clear(),
            SourceStorage::RasterDem { tiled, dem_tiles, .. } => {
                tiled.clear();
                dem_tiles.get_mut().clear();
            }
            SourceStorage::None => {}
            #[cfg(feature = "gpu-prototype")]
            SourceStorage::Batch(_) => {}
        }
    }

    /// Evict least recently used tiles and overzoom slices that no `live` draw needs beyond
    /// `MAX_CACHED_TILES`, together with all derived caches built from them.
    pub(crate) fn evict(&mut self, live: LiveTickets) {
        match &mut self.storage {
            SourceStorage::Vector { tiled, vector, slice_last_used, .. } => {
                let evicted = tiled.evict(live);
                let slices = slice_last_used.get_mut();
                if !evicted.is_empty() {
                    slices.retain(|(data, _), _| !evicted.contains(data));
                }
                // A child can own a full set of geometry buckets even when
                // every child uses the same cached parent tile.
                let expired = evict_old(slices, live, |_| true);
                #[cfg(test)]
                cache_profile::record(|c| c.tile_evictions += evicted.len());
                if evicted.is_empty() && expired.is_empty() {
                    return;
                }
                let keep = |data, tile| !evicted.contains(&data) && !expired.contains(&(data, tile));
                vector.vector_layers.get_mut().retain(|&(data, tile, _), _| keep(data, tile));
                vector.buckets.get_mut().retain(|&(data, tile, _), _buckets| {
                    let retain = keep(data, tile);
                    #[cfg(test)]
                    if !retain {
                        cache_profile::record(|c| c.bucket_evictions += _buckets.borrow().len());
                    }
                    retain
                });
            }
            SourceStorage::GeoJson { last_used, vector, geojson_tile_rows } => {
                let evicted = evict_old(last_used.get_mut(), live, |_| true);
                #[cfg(test)]
                cache_profile::record(|c| c.tile_evictions += evicted.len());
                if evicted.is_empty() {
                    return;
                }
                vector.vector_layers.get_mut().retain(|&(data, _, _), _| !evicted.contains(&data));
                geojson_tile_rows.get_mut().retain(|tile, _| !evicted.contains(tile));
                vector.buckets.get_mut().retain(|&(data, _, _), _buckets| {
                    let retain = !evicted.contains(&data);
                    #[cfg(test)]
                    if !retain {
                        cache_profile::record(|c| c.bucket_evictions += _buckets.borrow().len());
                    }
                    retain
                });
            }
            SourceStorage::Raster { tiled } => {
                let _evicted = tiled.evict(live);
                #[cfg(test)]
                cache_profile::record(|c| c.tile_evictions += _evicted.len());
            }
            SourceStorage::RasterDem { tiled, dem_tiles, .. } => {
                let evicted = tiled.evict(live);
                #[cfg(test)]
                cache_profile::record(|c| c.tile_evictions += evicted.len());
                if !evicted.is_empty() {
                    dem_tiles.get_mut().retain(|_, ((data, neighbors, _, _), _)| {
                        !evicted.contains(data) && !neighbors.iter().flatten().flatten().any(|n| evicted.contains(n))
                    });
                }
            }
            SourceStorage::None => {}
            #[cfg(feature = "gpu-prototype")]
            SourceStorage::Batch(_) => {}
        }
    }
}

/// The tickets (`Renderer::clock`) of the draws that needed a tile.
#[derive(Debug)]
pub(crate) struct Uses {
    /// The latest one orders tiles for eviction.
    last: u64,
    /// Earlier ones, which may outlive `last`. Eviction drops those that ended.
    earlier: Vec<u64>,
}

impl Uses {
    fn contains(&self, ticket: u64) -> bool {
        self.last == ticket || self.earlier.contains(&ticket)
    }

    fn live(&self, live: LiveTickets) -> bool {
        live.contains(self.last) || self.earlier.iter().any(|&t| live.contains(t))
    }
}

/// Draws that may still need their tiles: tickets from `since` on, except those that `ended`.
#[derive(Clone, Copy)]
pub(crate) struct LiveTickets<'a> {
    pub(crate) since: u64,
    pub(crate) ended: &'a hash::HashSet<u64>,
}

impl LiveTickets<'_> {
    fn contains(self, ticket: u64) -> bool {
        ticket >= self.since && !self.ended.contains(&ticket)
    }
}

/// Records that the draw at `clock` needs `id`, whatever the call order.
pub(crate) fn stamp<K: Eq + std::hash::Hash>(last_used: &mut HashMap<K, Uses>, id: K, clock: u64) {
    let uses = last_used.entry(id).or_insert(Uses { last: clock, earlier: Vec::new() });
    if !uses.contains(clock) {
        uses.earlier.push(clock.min(uses.last));
        uses.last = clock.max(uses.last);
    }
}

/// Global byte budget for retained decoded tiles and derived layer buckets across all sources.
/// Keeps peak memory comfortably under serverless Wasm limits while retaining active views.
pub(crate) const MAX_CACHED_BYTES: usize = 48 * 1024 * 1024;

/// One evictable tile or overzoom slice inside a [`Source`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum EvictEntry {
    Data(TileId),
    Slice(TileId, TileId),
    GeoJson(TileId),
}

/// An eviction candidate sorted globally across all sources by `(clock, src_idx, entry)`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct EvictCandidate {
    pub(crate) clock: u64,
    pub(crate) src_idx: usize,
    pub(crate) entry: EvictEntry,
}

fn buckets_bytes(buckets: &Rc<render::TileBuckets>) -> usize {
    buckets.borrow().values().map(|b| render::cache_bytes(b.as_ref())).sum()
}

fn tile_cache_entry_bytes(tiled: &TileCache, id: TileId) -> usize {
    let primary = tiled.tiles.get(&id).and_then(Option::as_ref).map_or(0, TileData::bytes);
    let other = tiled.other_density.get(&id).and_then(Option::as_ref).map_or(0, TileData::bytes);
    primary + other
}

impl Source {
    /// Approximate heap bytes currently retained by this source's tile and bucket caches.
    pub(crate) fn cached_bytes(&self) -> usize {
        match &self.storage {
            SourceStorage::Vector { tiled, vector, .. } => {
                let tiles: usize = tiled
                    .tiles
                    .values()
                    .chain(tiled.other_density.values())
                    .filter_map(Option::as_ref)
                    .map(TileData::bytes)
                    .sum();
                let buckets: usize = vector.buckets.borrow().values().map(buckets_bytes).sum();
                tiles + buckets + vector.vector_layers.borrow().values().map(VectorLayers::bytes).sum::<usize>()
            }
            SourceStorage::GeoJson { vector, geojson_tile_rows, .. } => {
                vector.buckets.borrow().values().map(buckets_bytes).sum::<usize>()
                    + vector.vector_layers.borrow().values().map(VectorLayers::bytes).sum::<usize>()
                    + geojson_tile_rows.borrow().values().map(crate::vec_bytes).sum::<usize>()
            }
            SourceStorage::Raster { tiled } => tiled
                .tiles
                .values()
                .chain(tiled.other_density.values())
                .filter_map(Option::as_ref)
                .map(TileData::bytes)
                .sum(),
            SourceStorage::RasterDem { tiled, dem_tiles, .. } => {
                let tiles: usize = tiled
                    .tiles
                    .values()
                    .chain(tiled.other_density.values())
                    .filter_map(Option::as_ref)
                    .map(TileData::bytes)
                    .sum();
                let slopes: usize = dem_tiles.borrow().values().map(|(_, dt)| dt.bytes()).sum();
                tiles + slopes
            }
            SourceStorage::None => 0,
            #[cfg(feature = "gpu-prototype")]
            SourceStorage::Batch(_) => 0,
        }
    }

    /// Append all entries that no `live` draw needs, which can be evicted to shed memory.
    pub(crate) fn evictable_entries(&self, live: LiveTickets, src_idx: usize, out: &mut Vec<EvictCandidate>) {
        match &self.storage {
            SourceStorage::Vector { tiled, slice_last_used, .. } => {
                for (&id, uses) in tiled.last_used.borrow().iter() {
                    if !uses.live(live) {
                        out.push(EvictCandidate { clock: uses.last, src_idx, entry: EvictEntry::Data(id) });
                    }
                }
                for (&(data, tile), uses) in slice_last_used.borrow().iter() {
                    if !uses.live(live) {
                        out.push(EvictCandidate { clock: uses.last, src_idx, entry: EvictEntry::Slice(data, tile) });
                    }
                }
            }
            SourceStorage::GeoJson { last_used, .. } => {
                for (&id, uses) in last_used.borrow().iter() {
                    if !uses.live(live) {
                        out.push(EvictCandidate { clock: uses.last, src_idx, entry: EvictEntry::GeoJson(id) });
                    }
                }
            }
            SourceStorage::Raster { tiled } | SourceStorage::RasterDem { tiled, .. } => {
                for (&id, uses) in tiled.last_used.borrow().iter() {
                    if !uses.live(live) {
                        out.push(EvictCandidate { clock: uses.last, src_idx, entry: EvictEntry::Data(id) });
                    }
                }
            }
            SourceStorage::None => {}
            #[cfg(feature = "gpu-prototype")]
            SourceStorage::Batch(_) => {}
        }
    }

    /// Evict a single entry chosen by global byte-budget LRU, returning approximate bytes freed.
    pub(crate) fn evict_entry(&mut self, entry: EvictEntry) -> usize {
        match (&mut self.storage, entry) {
            (SourceStorage::Vector { tiled, vector, slice_last_used, .. }, EvictEntry::Data(id)) => {
                if tiled.last_used.get_mut().remove(&id).is_none() {
                    return 0;
                }
                let mut freed = tile_cache_entry_bytes(tiled, id);
                tiled.tiles.remove(&id);
                tiled.other_density.remove(&id);
                tiled.stale_tiles.remove(&id);
                slice_last_used.get_mut().retain(|(data, _), _| *data != id);
                vector.vector_layers.get_mut().retain(|&(data, _, _), layers| {
                    if data == id {
                        freed += layers.bytes();
                    }
                    data != id
                });
                vector.buckets.get_mut().retain(|&(data, _, _), buckets| {
                    if data == id {
                        freed += buckets_bytes(buckets);
                        #[cfg(test)]
                        cache_profile::record(|c| c.bucket_evictions += buckets.borrow().len());
                        false
                    } else {
                        true
                    }
                });
                #[cfg(test)]
                cache_profile::record(|c| c.tile_evictions += 1);
                freed
            }
            (SourceStorage::Vector { vector, slice_last_used, .. }, EvictEntry::Slice(data, tile)) => {
                if slice_last_used.get_mut().remove(&(data, tile)).is_none() {
                    return 0;
                }
                let mut freed = 0;
                vector.vector_layers.get_mut().retain(|&(d, t, _), layers| {
                    if d == data && t == tile {
                        freed += layers.bytes();
                        return false;
                    }
                    true
                });
                vector.buckets.get_mut().retain(|&(d, t, _), buckets| {
                    if d == data && t == tile {
                        freed += buckets_bytes(buckets);
                        #[cfg(test)]
                        cache_profile::record(|c| c.bucket_evictions += buckets.borrow().len());
                        false
                    } else {
                        true
                    }
                });
                freed
            }
            (SourceStorage::GeoJson { last_used, vector, geojson_tile_rows }, EvictEntry::GeoJson(id)) => {
                if last_used.get_mut().remove(&id).is_none() {
                    return 0;
                }
                let mut freed = 0;
                vector.vector_layers.get_mut().retain(|&(data, _, _), layers| {
                    if data == id {
                        freed += layers.bytes();
                    }
                    data != id
                });
                if let Some(rows) = geojson_tile_rows.get_mut().remove(&id) {
                    freed += crate::vec_bytes(&rows);
                }
                vector.buckets.get_mut().retain(|&(data, _, _), buckets| {
                    if data == id {
                        freed += buckets_bytes(buckets);
                        #[cfg(test)]
                        cache_profile::record(|c| c.bucket_evictions += buckets.borrow().len());
                        false
                    } else {
                        true
                    }
                });
                #[cfg(test)]
                cache_profile::record(|c| c.tile_evictions += 1);
                freed
            }
            (SourceStorage::Raster { tiled }, EvictEntry::Data(id)) => {
                if tiled.last_used.get_mut().remove(&id).is_none() {
                    return 0;
                }
                let freed = tile_cache_entry_bytes(tiled, id);
                tiled.tiles.remove(&id);
                tiled.other_density.remove(&id);
                tiled.stale_tiles.remove(&id);
                #[cfg(test)]
                cache_profile::record(|c| c.tile_evictions += 1);
                freed
            }
            (SourceStorage::RasterDem { tiled, dem_tiles, .. }, EvictEntry::Data(id)) => {
                if tiled.last_used.get_mut().remove(&id).is_none() {
                    return 0;
                }
                let mut freed = tile_cache_entry_bytes(tiled, id);
                tiled.tiles.remove(&id);
                tiled.other_density.remove(&id);
                tiled.stale_tiles.remove(&id);
                dem_tiles.get_mut().retain(|_, ((data, neighbors, _, _), dt)| {
                    if *data == id || neighbors.iter().flatten().any(|&n| n == Some(id)) {
                        freed += dt.bytes();
                        false
                    } else {
                        true
                    }
                });
                #[cfg(test)]
                cache_profile::record(|c| c.tile_evictions += 1);
                freed
            }
            _ => 0,
        }
    }
}

pub(crate) const MAX_CACHED_TILES: usize = 8;

/// Forgets and returns the least recently used entries beyond `MAX_CACHED_TILES` that no `live`
/// draw needs. Entries not `loaded` only record who waits for a tile, and do not count.
pub(crate) fn evict_old<K: Copy + Ord + std::hash::Hash>(
    last_used: &mut HashMap<K, Uses>,
    live: LiveTickets,
    loaded: impl Fn(&K) -> bool,
) -> hash::HashSet<K> {
    let mut count = 0;
    last_used.retain(|id, uses| {
        uses.earlier.retain(|&t| live.contains(t));
        let loaded = loaded(id);
        count += usize::from(loaded);
        loaded || uses.live(live)
    });
    if count <= MAX_CACHED_TILES {
        return Default::default();
    }
    let mut old: Vec<_> =
        last_used.iter().filter(|(_, uses)| !uses.live(live)).map(|(&id, uses)| (uses.last, id)).collect();
    crate::sort_cold_by(&mut old, Ord::cmp);
    let evicted: hash::HashSet<_> = old.into_iter().take(count - MAX_CACHED_TILES).map(|(_, id)| id).collect();
    last_used.retain(|id, _| !evicted.contains(id));
    evicted
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn vector_source(tiles: &str) -> Source {
        let (def, _) = CompiledSource::from_source(
            VmSource::from_json(json!({"type": "vector", "tiles": [tiles]})),
            false,
            &crate::symbol::is_supported_script,
        );
        Source::from_compiled(def)
    }

    fn populate_tile(src: &mut Source, data: TileId, child: TileId, clock: u64) {
        let SourceStorage::Vector { tiled, vector, slice_last_used, .. } = &mut src.storage else {
            panic!("expected Vector storage");
        };
        tiled.tiles.insert(data, Some(TileData::Vector(Arc::default())));
        tiled.other_density.insert(data, Some(TileData::Vector(Arc::default())));
        tiled.stale_tiles.insert(data);
        vector
            .vector_layers
            .get_mut()
            .insert((data, child, PointBuffer::Geometry), VectorLayers::Ready(Arc::default()));
        vector.buckets.get_mut().insert((data, child, child.z), Rc::new(std::cell::RefCell::new(HashMap::default())));
        stamp(tiled.last_used.get_mut(), data, clock);
        stamp(slice_last_used.get_mut(), (data, child), clock);
    }

    #[test]
    fn clear_tiles_and_invalidate_tile_derived_keep_caches_consistent() {
        let mut src = vector_source("https://example.test/{z}/{x}/{y}.pbf");
        let a = TileId { z: 2, x: 0, y: 0 };
        let a_child = TileId { z: 3, x: 0, y: 0 };
        let b = TileId { z: 2, x: 1, y: 0 };
        let b_child = TileId { z: 3, x: 2, y: 0 };
        populate_tile(&mut src, a, a_child, 1);
        populate_tile(&mut src, b, b_child, 2);

        src.invalidate_tile_derived(a);
        assert!(src.tiles().unwrap().contains_key(&a) && src.tiles().unwrap().contains_key(&b));
        assert!(!src.vector_layers().unwrap().borrow().contains_key(&(a, a_child, PointBuffer::Geometry)));
        assert!(src.vector_layers().unwrap().borrow().contains_key(&(b, b_child, PointBuffer::Geometry)));
        assert!(!src.slice_last_used().unwrap().borrow().contains_key(&(a, a_child)));
        assert!(src.slice_last_used().unwrap().borrow().contains_key(&(b, b_child)));
        assert!(!src.buckets().unwrap().borrow().contains_key(&(a, a_child, a_child.z)));
        assert!(src.buckets().unwrap().borrow().contains_key(&(b, b_child, b_child.z)));

        assert!(src.enable_all_layers());
        assert!(!src.enable_all_layers());
        let tiled = src.tiled().unwrap();
        assert!(tiled.tiles.is_empty());
        assert!(tiled.other_density.is_empty());
        assert!(tiled.stale_tiles.is_empty());
        assert!(tiled.last_used.borrow().is_empty());
        assert!(src.slice_last_used().unwrap().borrow().is_empty());
        assert!(src.vector_layers().unwrap().borrow().is_empty());
        assert!(src.buckets().unwrap().borrow().is_empty());
    }

    #[test]
    fn source_kind_predicates_and_reuse_from_boundaries() {
        assert!(SourceKind::Vector.is_exportable() && !SourceKind::Vector.is_raster());
        assert!(SourceKind::Raster.is_exportable() && SourceKind::Raster.is_raster());
        assert!(SourceKind::RasterDem.is_exportable() && SourceKind::RasterDem.is_raster());
        assert!(SourceKind::GeoJson.is_exportable() && !SourceKind::GeoJson.is_raster());
        assert!(SourceKind::Image.is_exportable() && !SourceKind::Image.is_raster());
        assert!(!SourceKind::Unsupported.is_exportable() && !SourceKind::Unsupported.is_raster());

        let mut old = vector_source("https://example.test/{z}/{x}/{y}.pbf");
        let id = TileId { z: 1, x: 0, y: 0 };
        populate_tile(&mut old, id, id, 1);

        // Switching kind drops tiles and stale markers cleanly.
        let (raster_def, _) = CompiledSource::from_source(
            VmSource::from_json(json!({"type": "raster", "tiles": ["https://example.test/{z}/{x}/{y}.png"]})),
            false,
            &crate::symbol::is_supported_script,
        );
        let next = Source::reuse_from(old, raster_def);
        assert_eq!(next.kind, SourceKind::Raster);
        let tiled = next.tiled().unwrap();
        assert!(tiled.tiles.is_empty() && tiled.stale_tiles.is_empty() && tiled.last_used.borrow().is_empty());
        assert!(next.vector_cache().is_none() && next.dem_tiles().is_none() && next.requirements().is_none());
    }

    #[test]
    fn source_storage_matches_source_kind() {
        let make = |spec: J| {
            let (def, _) =
                CompiledSource::from_source(VmSource::from_json(spec), false, &crate::symbol::is_supported_script);
            Source::from_compiled(def)
        };
        let vector = make(json!({"type": "vector", "tiles": ["https://example.test/{z}/{x}/{y}.pbf"]}));
        assert!(vector.tiled().is_some() && vector.vector_cache().is_some() && vector.requirements().is_some());
        assert!(vector.dem_tiles().is_none() && vector.geojson_tile_rows().is_none());

        let geojson = make(json!({"type": "geojson", "data": {"type": "FeatureCollection", "features": []}}));
        assert!(geojson.tiled().is_none() && geojson.vector_cache().is_some() && geojson.geojson_tile_rows().is_some());
        assert!(geojson.last_used().is_some() && geojson.dem_tiles().is_none());

        let raster = make(json!({"type": "raster", "tiles": ["https://example.test/{z}/{x}/{y}.png"]}));
        assert!(raster.tiled().is_some() && raster.vector_cache().is_none() && raster.dem_tiles().is_none());

        let dem = make(json!({"type": "raster-dem", "tiles": ["https://example.test/{z}/{x}/{y}.png"]}));
        assert!(dem.tiled().is_some() && dem.dem_tiles().is_some() && dem.vector_cache().is_none());

        let image = make(json!({
            "type": "image",
            "url": "https://example.test/img.png",
            "coordinates": [[0, 1], [1, 1], [1, 0], [0, 0]]
        }));
        assert!(image.tiled().is_none() && image.vector_cache().is_none() && image.last_used().is_none());
    }

    #[test]
    fn byte_budget_evicts_oldest_tiles_across_sources_while_protecting_active_clock() {
        let style = json!({
            "version": 8,
            "sources": {
                "r1": {"type": "raster", "tiles": ["https://example.test/r1/{z}/{x}/{y}.png"]},
                "r2": {"type": "raster", "tiles": ["https://example.test/r2/{z}/{x}/{y}.png"]}
            },
            "layers": []
        })
        .to_string();
        let mut r = crate::Renderer::new(&style, crate::View::tile(0, 0, 0, 256)).unwrap();
        let big_tex =
            || Arc::new(crate::image::Texture::from_premultiplied(64, 64, vec![[255, 0, 0, 255]; 64 * 64], false));
        // Insert 4 tiles total (well under MAX_CACHED_TILES=8 per source), 16 KiB each = 64 KiB.
        let ids = [
            ("r1", TileId { z: 2, x: 0, y: 0 }, 1u64),
            ("r2", TileId { z: 2, x: 1, y: 0 }, 2u64),
            ("r1", TileId { z: 2, x: 2, y: 0 }, 3u64),
            ("r2", TileId { z: 2, x: 3, y: 0 }, 5u64), // active (>= keep_since = 5)
        ];
        for (name, id, clock) in ids {
            let tiled = r.sources.get_mut(name).unwrap().tiled_mut().unwrap();
            tiled.tiles.insert(id, Some(TileData::Raster(big_tex())));
            stamp(tiled.last_used.get_mut(), id, clock);
        }
        assert_eq!(r.sources.values().map(Source::cached_bytes).sum::<usize>(), 4 * 16 * 1024);

        // Budget of 32 KiB should evict clock 1 (r1) and clock 2 (r2), keeping clock 3 (r1) and 5 (r2).
        r.evict_over_budget(5, 32 * 1024);
        assert_eq!(r.sources.values().map(Source::cached_bytes).sum::<usize>(), 2 * 16 * 1024);
        assert!(!r.sources["r1"].tiled().unwrap().tiles.contains_key(&ids[0].1));
        assert!(!r.sources["r2"].tiled().unwrap().tiles.contains_key(&ids[1].1));
        assert!(r.sources["r1"].tiled().unwrap().tiles.contains_key(&ids[2].1));
        assert!(r.sources["r2"].tiled().unwrap().tiles.contains_key(&ids[3].1));

        // Even with a 0-byte budget, tiles at or newer than keep_since=5 are never evicted.
        r.evict_over_budget(5, 0);
        assert!(!r.sources["r1"].tiled().unwrap().tiles.contains_key(&ids[2].1));
        assert!(r.sources["r2"].tiled().unwrap().tiles.contains_key(&ids[3].1));
        assert_eq!(r.sources.values().map(Source::cached_bytes).sum::<usize>(), 16 * 1024);
    }
}
