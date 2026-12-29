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
use crate::{J, VectorLayers};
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
    pub(crate) fn resolve(source: &TiledSource, doc: Option<&J>) -> (Self, Option<Rc<str>>) {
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

#[derive(Clone)]
pub(crate) struct GeoJsonConfig {
    filter: Option<std::sync::Arc<expression::Expression>>,
    options: geojson::Options,
}

impl GeoJsonConfig {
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
                identity,
            },
        }
    }

    pub(crate) fn build(
        &self,
        mut data: J,
        check: &(dyn Fn(&str) -> bool + Sync),
        inline: bool,
    ) -> geojson::GeoJsonIndex {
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
    TileJson(Rc<TiledSource>),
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
        attribution: &mut Option<Rc<str>>,
    ) -> (Data, Option<&'static str>) {
        let Some(doc) = bytes.and_then(|b| serde_json::from_slice::<J>(b).ok()) else {
            if let Self::TileJson(overrides) = self {
                *attribution = overrides.tile_json(None).attribution.map(Rc::from);
            }
            return (Data::Failed, bytes.map(|_| "it is not valid JSON"));
        };
        match self {
            Self::GeoJson(config) => {
                // An API can answer with a JSON error message. It has no features.
                let known = doc["type"].as_str().is_some_and(geojson::is_type);
                let index = Rc::new(config.build(doc, check, false));
                (Data::GeoJson { index, inline: None }, (!known).then_some("it has no GeoJSON type"))
            }
            Self::TileJson(overrides) => {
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
pub(crate) enum TileData {
    Vector(Arc<Vec<mvt::Layer>>),
    Raster(Rc<image::Texture>),
    Dem(Rc<render::dem::Dem>),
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
    pub(crate) attribution: Option<Rc<str>>,
    pub(crate) kind: SourceKind,
    pub(crate) dem_factors: [f64; 4],
    pub(crate) data: Data,
    pub(crate) requirements: Rc<HashMap<String, LayerRequirements>>,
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
                let attribution = source.tile_json(None).attribution.map(Rc::from);
                (Data::Pending(url, PendingConfig::TileJson(Rc::new(source))), attribution)
            }
            _ => {
                let (tiles, attribution) = TileJson::resolve(&source, None);
                (Data::Tiled(tiles), attribution)
            }
        };
        (Self { kind, dem_factors, data, attribution, requirements: Default::default() }, promote)
    }

    pub(crate) fn from_source(
        source: VmSource,
        identity_proj: bool,
        script_check: &(dyn Fn(&str) -> bool + Sync),
    ) -> (Self, Option<PromoteId>) {
        let mut attribution = None;
        let (kind, data) = match source {
            VmSource::Vector(src) => return Self::tiled(SourceKind::Vector, src),
            VmSource::Raster(src) => return Self::tiled(SourceKind::Raster, src),
            VmSource::RasterDem(src) => return Self::tiled(SourceKind::RasterDem, src),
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
pub(crate) type DemTileKey = (TileId, [Option<TileId>; 8], bool, bool);

pub(crate) struct Source {
    pub(crate) attribution: Option<Rc<str>>,
    #[cfg(feature = "render-tests")]
    pub(crate) paused_cover: Option<Vec<crate::tile::RenderTile>>,
    pub(crate) kind: SourceKind,
    pub(crate) dem_factors: [f64; 4],
    pub(crate) data: Data,
    /// The remote TileJSON or GeoJSON document this source started as. `set_style` recognizes
    /// unchanged TileJSON sources by it, and `expire` requests it again.
    pub(crate) origin: Option<(String, PendingConfig)>,
    /// Whether the document at `origin`, or the image, has expired. It is used until replaced.
    pub(crate) stale: bool,
    /// Expired tiles, likewise used until replaced. May name tiles that are no longer kept.
    pub(crate) stale_tiles: hash::HashSet<TileId>,
    /// Decoded tiles; `None` when the host could not fetch (or decode) it.
    pub(crate) tiles: HashMap<TileId, Option<TileData>>,
    /// Other density of a {ratio} source. Both variants age with the same tile ID.
    pub(crate) other_density: HashMap<TileId, Option<TileData>>,
    /// GeoJSON tiles and overzoom slices shared by glyph discovery and all style layers.
    /// Include the data tile so fallback parents cannot share the wrong slice, and whether the
    /// slice keeps a whole tile of buffer for points (a tile view, see `View::tiled`).
    pub(crate) vector_layers: std::cell::RefCell<HashMap<(TileId, TileId, bool), VectorLayers>>,
    /// Per-tile `(world, row)` ordinal tables for large edited GeoJSON tiles (enabling O(log N)
    /// in-place tile patching without adding any memory to static or cold renders).
    pub(crate) geojson_tile_rows: std::cell::RefCell<HashMap<TileId, Vec<(u8, usize)>>>,
    /// Layer buckets by (data tile, canonical tile, overscaled zoom), kept across views.
    pub(crate) buckets: std::cell::RefCell<HashMap<(TileId, TileId, u8), Rc<render::TileBuckets>>>,
    /// Backfilled DEM tiles (with lazily prepared hillshade slopes) by `(canonical_tile, wrap)`.
    pub(crate) dem_tiles: std::cell::RefCell<HashMap<(TileId, i32), (DemTileKey, Rc<render::dem::DemTile>)>>,
    /// The latest `Renderer::clock` each data tile (GeoJSON: canonical tile) was needed or
    /// provided at.
    pub(crate) last_used: std::cell::RefCell<HashMap<TileId, u64>>,
    /// A hot parent can supply many distinct overzoom children. Age those slices separately.
    pub(crate) slice_last_used: std::cell::RefCell<HashMap<(TileId, TileId), u64>>,
    /// Whether tiles keep every source layer, not only the style's (once exported).
    pub(crate) all_layers: bool,
    /// Zoom bounds and property reads by MVT layer.
    pub(crate) requirements: Rc<HashMap<String, LayerRequirements>>,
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
    pub(crate) fn from_compiled(def: CompiledSource) -> Self {
        let origin = match &def.data {
            Data::Pending(url, config) => Some((url.clone(), config.clone())),
            _ => None,
        };
        Self {
            #[cfg(feature = "render-tests")]
            paused_cover: None,
            kind: def.kind,
            dem_factors: def.dem_factors,
            attribution: def.attribution,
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
            dem_tiles: Default::default(),
            last_used: Default::default(),
            slice_last_used: Default::default(),
            all_layers: false,
        }
    }

    /// Build the new style's source, carrying over fetched TileJSON, decoded tiles, or image
    /// textures when the source definition is compatible and (for vector tiles) already decoded
    /// every property key required by the new style.
    pub(crate) fn reuse_from(old: Self, def: CompiledSource) -> Self {
        let same_kind = old.kind == def.kind && old.dem_factors.map(f64::to_bits) == def.dem_factors.map(f64::to_bits);
        if !same_kind {
            return Self::from_compiled(def);
        }
        let can_reuse_tiles = def.kind != SourceKind::Vector
            || old.all_layers
            || requirements_cover(&old.requirements, &def.requirements);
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
        self.tiles.clear();
        self.other_density.clear();
        self.stale_tiles.clear();
        self.last_used.get_mut().clear();
        self.clear_derived();
    }

    /// Drop what is built from the tiles: slices, GeoJSON row indices, DEM tiles, and layer buckets.
    pub(crate) fn clear_derived(&mut self) {
        self.vector_layers.get_mut().clear();
        self.geojson_tile_rows.get_mut().clear();
        self.slice_last_used.get_mut().clear();
        self.buckets.get_mut().clear();
        self.dem_tiles.get_mut().clear();
    }

    /// Drop cached layer buckets while keeping decoded tiles and slices.
    pub(crate) fn clear_buckets(&mut self) {
        self.buckets.get_mut().clear();
    }

    /// Retain only layer buckets matching `keep`, dropping tile entries that become empty.
    pub(crate) fn retain_buckets(&mut self, keep: &mut dyn FnMut(&render::BucketKey) -> bool) {
        self.buckets.get_mut().retain(|_, buckets| {
            buckets.borrow_mut().retain(|k, _| keep(k));
            !buckets.borrow().is_empty()
        });
    }

    /// Drop cached symbol buckets while keeping other layer buckets and decoded tiles.
    pub(crate) fn clear_symbol_buckets(&mut self) {
        self.retain_buckets(&mut |key| !matches!(key, render::BucketKey::Symbol { .. }));
    }

    /// Drop all derived caches (slices, GeoJSON row indices, DEM tiles, layer buckets) built from data tile `tile`.
    pub(crate) fn invalidate_tile_derived(&mut self, tile: TileId) {
        self.slice_last_used.get_mut().retain(|&(data, _), _| data != tile);
        self.vector_layers.get_mut().retain(|&(data, _, _), _| data != tile);
        self.geojson_tile_rows.get_mut().remove(&tile);
        self.buckets.get_mut().retain(|&(data, _, _), _| data != tile);
        // A refreshed or newly provided DEM tile can supply the 2px border of any neighbor.
        self.dem_tiles.get_mut().clear();
    }

    /// Mark every resident tile (across both densities) as expired so the next render refetches it.
    pub(crate) fn expire_tiles(&mut self) {
        self.stale_tiles = self.tiles.keys().chain(self.other_density.keys()).copied().collect();
    }

    /// Ensure a vector source decodes all source layers (needed for tile export). Returns `true`
    /// when previously filtered tiles had to be dropped.
    pub(crate) fn enable_all_layers(&mut self) -> bool {
        if self.kind == SourceKind::Vector && !self.all_layers {
            self.all_layers = true;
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
            std::mem::swap(&mut self.tiles, &mut self.other_density);
            self.clear_derived();
            self.kind == SourceKind::Raster
        } else {
            false
        }
    }

    /// Drop cached tiles and derived data to free memory, optionally keeping one hot vector parent
    /// tile from the current frame (`clock`).
    pub(crate) fn trim_for_memory(&mut self, keep_parent: bool, clock: u64) {
        let slices = self.slice_last_used.get_mut();
        // Break ties deterministically when a view spans several parents.
        let parent = if keep_parent {
            slices
                .iter()
                .filter(|&(&(id, _), &ticket)| {
                    ticket == clock && matches!(self.tiles.get(&id), Some(Some(TileData::Vector(_))))
                })
                .map(|(&(id, _), _)| id)
                .min()
        } else {
            None
        };
        self.other_density.clear();
        self.tiles.retain(|id, _| Some(*id) == parent);
        self.stale_tiles.retain(|id| Some(*id) == parent);
        self.last_used.get_mut().retain(|id, _| Some(*id) == parent);
        self.clear_derived();
    }

    /// Evict least recently used tiles and overzoom slices older than `keep_since` beyond
    /// `MAX_CACHED_TILES`, together with all derived caches built from them.
    pub(crate) fn evict(&mut self, keep_since: u64) {
        let evicted = evict_old(self.last_used.get_mut(), keep_since);
        let slices = self.slice_last_used.get_mut();
        if !evicted.is_empty() {
            self.tiles.retain(|id, _| !evicted.contains(id));
            self.other_density.retain(|id, _| !evicted.contains(id));
            self.stale_tiles.retain(|id| !evicted.contains(id));
            slices.retain(|(data, _), _| !evicted.contains(data));
            self.dem_tiles.get_mut().retain(|_, ((data, neighbors, _, _), _)| {
                !evicted.contains(data) && !neighbors.iter().flatten().any(|n| evicted.contains(n))
            });
        }
        // A child can own a full set of geometry buckets even when
        // every child uses the same cached parent tile.
        let expired = evict_old(slices, keep_since);
        #[cfg(test)]
        cache_profile::record(|c| c.tile_evictions += evicted.len());
        if evicted.is_empty() && expired.is_empty() {
            return;
        }
        let keep = |data, tile| !evicted.contains(&data) && !expired.contains(&(data, tile));
        self.vector_layers.get_mut().retain(|&(data, tile, _), _| keep(data, tile));
        self.geojson_tile_rows.get_mut().retain(|&tile, _| keep(tile, tile));
        self.buckets.get_mut().retain(|&(data, tile, _), _buckets| {
            let retain = keep(data, tile);
            #[cfg(test)]
            if !retain {
                cache_profile::record(|c| c.bucket_evictions += _buckets.borrow().len());
            }
            retain
        });
    }
}

/// Records that `id` is needed at `clock`: the latest clock wins, whatever the call order.
pub(crate) fn stamp<K: Eq + std::hash::Hash>(last_used: &mut HashMap<K, u64>, id: K, clock: u64) {
    let t = last_used.entry(id).or_insert(clock);
    *t = (*t).max(clock);
}

// ponytail: a tile count, not bytes. Dense low-zoom tiles cost far more; bound by size if
// memory becomes the constraint.
pub(crate) const MAX_CACHED_TILES: usize = 8;

pub(crate) fn evict_old<K: Copy + Ord + std::hash::Hash>(
    last_used: &mut HashMap<K, u64>,
    keep_since: u64,
) -> hash::HashSet<K> {
    if last_used.len() <= MAX_CACHED_TILES {
        return Default::default();
    }
    let excess = last_used.len() - MAX_CACHED_TILES;
    let mut old: Vec<_> = last_used.iter().filter(|&(_, &t)| t < keep_since).map(|(&id, &t)| (t, id)).collect();
    crate::sort_cold_by(&mut old, Ord::cmp);
    let evicted: hash::HashSet<_> = old.into_iter().take(excess).map(|(_, id)| id).collect();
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
        src.tiles.insert(data, Some(TileData::Vector(Arc::new(Vec::new()))));
        src.other_density.insert(data, Some(TileData::Vector(Arc::new(Vec::new()))));
        src.stale_tiles.insert(data);
        src.vector_layers.get_mut().insert((data, child, false), VectorLayers::Ready(Arc::new(Vec::new())));
        src.geojson_tile_rows.get_mut().insert(data, vec![(0, 1)]);
        src.buckets.get_mut().insert((data, child, child.z), Rc::new(std::cell::RefCell::new(HashMap::default())));
        stamp(src.last_used.get_mut(), data, clock);
        stamp(src.slice_last_used.get_mut(), (data, child), clock);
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
        assert!(src.tiles.contains_key(&a) && src.tiles.contains_key(&b));
        assert!(!src.vector_layers.get_mut().contains_key(&(a, a_child, false)));
        assert!(src.vector_layers.get_mut().contains_key(&(b, b_child, false)));
        assert!(!src.geojson_tile_rows.get_mut().contains_key(&a));
        assert!(src.geojson_tile_rows.get_mut().contains_key(&b));
        assert!(!src.slice_last_used.get_mut().contains_key(&(a, a_child)));
        assert!(src.slice_last_used.get_mut().contains_key(&(b, b_child)));
        assert!(!src.buckets.get_mut().contains_key(&(a, a_child, a_child.z)));
        assert!(src.buckets.get_mut().contains_key(&(b, b_child, b_child.z)));

        assert!(src.enable_all_layers());
        assert!(!src.enable_all_layers());
        assert!(src.tiles.is_empty());
        assert!(src.other_density.is_empty());
        assert!(src.stale_tiles.is_empty());
        assert!(src.last_used.get_mut().is_empty());
        assert!(src.slice_last_used.get_mut().is_empty());
        assert!(src.vector_layers.get_mut().is_empty());
        assert!(src.geojson_tile_rows.get_mut().is_empty());
        assert!(src.buckets.get_mut().is_empty());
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
        assert!(next.tiles.is_empty() && next.stale_tiles.is_empty() && next.last_used.borrow().is_empty());
    }
}
