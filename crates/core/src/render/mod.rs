//! Layer drawing: background, fill, line, circle, emulating MapLibre's buckets and shaders.

pub(crate) mod atmosphere;
mod background;
mod bucket;
#[cfg(feature = "gpu-prototype")]
pub(crate) mod changes;
mod circle;
mod coordinates;
pub mod dem;
mod densify;
mod direct;
pub mod extrusion;
mod fill;
#[cfg(feature = "gpu-prototype")]
pub(crate) use fill::{ExtrusionLight, ExtrusionMesh, gpu_extrusions, gpu_fills};
#[cfg(feature = "gpu-prototype")]
pub(crate) mod gpu;
pub mod heatmap;
#[cfg(all(simd, not(target_arch = "wasm32")))]
mod kernel;
#[cfg(simd)]
mod libm4;
mod light;
mod line;
#[cfg(feature = "gpu-prototype")]
pub(crate) use line::{dash_rows, gpu_lines};
mod line_segment;
mod paint_extent;
mod patch;
mod pattern;
pub mod raster;
pub mod raster_layer;
mod rounded;
#[cfg(simd)]
mod simd;
mod tile_warp;
#[cfg(simd)]
pub(crate) mod v128;
#[cfg(simd)]
pub(crate) mod x4;

use crate::expression::{self as ex, CanonicalTileId, Value};
use crate::hash::HashMap;
use crate::mvt::{self, GeomType};
use crate::style::{Layer, PropertyValue};
use crate::tile::{RenderTile, Transform};
pub use background::{Pass, background_clear, draw_background};
pub(crate) use bucket::cache_bytes;
pub use bucket::{BucketFeature, TileBuckets, TileFeatures, classify_ring_indices, classify_rings};
pub(crate) use bucket::{BucketInputs, BucketKey, GeometryBucket, HostShape, StoredShape, bucket_inputs, keep_edited};
use bucket::{BucketPaths, Rounding, classify_paths, geometry_type, point_bounds, signed_area};
pub use circle::draw_circle;
use circle::query_circle;
pub(crate) use circle::{CircleGrid, circle_triangles};
use coordinates::CrsOffsets;
pub(crate) use densify::SMOOTH_BUFFER;
#[cfg(test)]
pub use densify::densify_grid;
pub(crate) use densify::{BEND_PX, Cubic, EDGE_STEPS, SmoothGrids, densify_grid_bounded, grid_crossings};
#[cfg(test)]
use densify::{CUBIC_HALF, CUBIC_PX, CheckedEdges, OrthoBend, OrthoChords, SMOOTH_GRID, densify_into, mid, subdivide};
pub use densify::{Granularity, Split, densify};
use densify::{PROJECTED_SEGMENT, UNPROJECTED};
pub use extrusion::draw_fill_extrusion;
pub use fill::draw_fill;
use fill::query_fill;
#[cfg(test)]
use fill::{
    FillBucket, FillPolygon, RingCheck, bent_short_edge, clip_globe_rings, convex_ring_outline, projected_ring_outline,
    triangle_outline,
};
pub use line::draw_line;
pub(crate) use paint_extent::{
    LayerPaintSpec, PaintPadHint, circle_paint_pad_px, constant_layer_paint_extent, feature_layer_paint_pad_px,
    layer_paint_translate, layer_queries_depend_on_feature_state, layer_size_depends_on_feature_state,
    line_paint_pad_px,
};
pub(crate) use patch::Edits;
use raster::{Mask, Rgba, Target};
use std::cell::RefCell;
use std::rc::Rc;
pub(crate) use tile_warp::TileScreenQuad;
pub use tile_warp::{BENT_MIN, RotationGrid};
use tile_warp::{TileClipInv, TileSmooth, bent, bounds_overlap, outside_clip, outside_clip_padded};
#[cfg(feature = "gpu-prototype")]
pub(crate) use {
    background::{Sheeted, background_color, gpu_background},
    circle::gpu::{gpu_points, needs_pixels},
    circle::gpu_circles,
};

pub const EXTENT: f64 = 8192.0;

/// Opacities below this cutoff render nothing in fill, line, and GPU paint channels.
pub(crate) const MIN_OPACITY: f64 = 0.01;

/// Per-source `feature-state` overrides, indexed by optional source layer and stringified feature ID.
#[derive(Default, Clone)]
pub(crate) struct SourceFeatureStates {
    pub(crate) geojson: HashMap<String, std::sync::Arc<ex::Object>>,
    pub(crate) layers: HashMap<String, HashMap<String, std::sync::Arc<ex::Object>>>,
}

impl SourceFeatureStates {
    pub(crate) fn is_empty(&self) -> bool {
        self.geojson.is_empty() && self.layers.is_empty()
    }

    pub(crate) fn map_for(&self, source_layer: Option<&str>) -> Option<&HashMap<String, std::sync::Arc<ex::Object>>> {
        match source_layer {
            None => (!self.geojson.is_empty()).then_some(&self.geojson),
            Some(layer) => self.layers.get(layer).filter(|m| !m.is_empty()),
        }
    }

    pub(crate) fn map_for_mut(
        &mut self,
        source_layer: Option<&str>,
    ) -> &mut HashMap<String, std::sync::Arc<ex::Object>> {
        match source_layer {
            None => &mut self.geojson,
            Some(layer) => self.layers.entry(layer.to_owned()).or_default(),
        }
    }
}

/// Backfilled DEM tiles by source ID, aligned with the source's resolved tiles.
pub(crate) type DemTiles = HashMap<String, Rc<Vec<Option<Rc<dem::DemTile>>>>>;

pub(crate) type FeatureStates = HashMap<String, SourceFeatureStates>;

/// Bind a paint plan to one layer and frame. State changes between frames,
/// but the source and source-layer lookup is identical for every row.
pub(crate) struct PaintScan<'a> {
    scan: ex::plan::PropertyScan<'a>,
    states: Option<&'a HashMap<String, std::sync::Arc<ex::Object>>>,
}

impl<'a> PaintScan<'a> {
    pub(crate) fn new(
        ctx: &Ctx<'a>,
        layer: &Layer,
        plan: &'a ex::plan::PropertyPlan,
        env: &ex::Environment<'a>,
    ) -> Self {
        let states = if plan.dependencies().contains(ex::analysis::Dependencies::FEATURE_STATE) {
            ctx.layer_feature_states(layer)
        } else {
            None
        };
        Self { scan: plan.scan(env), states }
    }

    pub(crate) fn evaluate(&mut self, f: &BucketFeature) -> &[Value] {
        let state =
            self.states.and_then(|map| map.get(f.id.as_ref()?.state_key().as_ref())).map(std::sync::Arc::as_ref);
        f.properties(&mut self.scan, state)
    }
}

/// How SDF text edges are antialiased.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextQuality {
    /// GL JS's edge width, for matching its render tests.
    #[default]
    GlJs,
    /// A narrower edge closer to exact glyph coverage. Glyphs drawn from
    /// declared fonts also keep their coverage linear instead of thickening
    /// it like TinySDF.
    Sharp,
}

impl TextQuality {
    /// Half-width of the edge ramp in SDF units at 24 px and a pixel ratio of 1.
    pub(crate) fn edge_gamma(self) -> f32 {
        match self {
            Self::GlJs => 0.105,
            Self::Sharp => 0.08,
        }
    }

    pub(crate) fn linear_sdf(self) -> bool {
        self == Self::Sharp
    }
}

/// Where labels may break into lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LineBreaking {
    /// The Unicode line breaking algorithm (UAX #14). Numbers also stay with the ideographs
    /// that count them.
    #[default]
    Unicode,
    /// GL JS's rules, for matching its pictures. A line can start with a small kana or a
    /// closing bracket.
    GlJs,
}

/// Returns the byte offsets in a label, in ascending order, where a word starts. It is asked only
/// about labels too long for one line with text in Thai, Lao, Burmese or Khmer, which put no
/// spaces between words, and must always answer the same for the same text.
pub type WordBreaker = fn(&str) -> Vec<usize>;

// Group by target dimensions (and clip) so cache hits can borrow the ordered tile slice.
type TileCache<K, T> = RefCell<HashMap<K, HashMap<Vec<RenderTile>, Rc<Vec<T>>>>>;

pub struct Ctx<'a> {
    pub transform: &'a Transform,
    pub text_quality: TextQuality,
    pub line_breaking: LineBreaking,
    /// Built symbol buckets keep the text of their labels.
    #[cfg(feature = "label-reports")]
    pub keep_label_text: bool,
    #[cfg(feature = "font-faces")]
    pub script_check: &'a (dyn Fn(&str) -> bool + Sync),
    pub images: &'a crate::sprite::ImageMap,
    pub(crate) light: Option<&'a ex::style::RootProperties<ex::style::Light>>,
    global_state: Option<&'a ex::GlobalState>,
    pub(crate) source_state: Option<ex::GlobalState>,
    feature_states: Option<&'a FeatureStates>,
    // A context borrows one immutable transform and lives for one render. Keeping the
    // cache here avoids stale masks after a camera clamp or a change in resolved tiles.
    masks: TileCache<(usize, usize), Mask>,
    /// `tiles_inside` by masks and area.
    tiles_inside: TileCache<(usize, usize, [usize; 4]), bool>,
    /// Backfilled DEM tiles by source id, aligned with the source's resolved tiles.
    dems: RefCell<DemTiles>,
    /// `rotations` by tile.
    rotations: RefCell<HashMap<RenderTile, Rc<RotationGrid>>>,
    // One slot per wire feature, shared by layers reading the same source and MVT layer.
    // A bounded scan or a layer batch can leave rows unevaluated for a later layer.
    source_matches: RefCell<SourceMatches>,
    /// One result per source layer and tile. RenderTile includes the filter zoom.
    filter_matches: RefCell<HashMap<(usize, RenderTile), ex::plan::Matches>>,
    /// `(tile_smoothness, tile_screen_quad)` by tile.
    smooth_tiles: RefCell<HashMap<RenderTile, (TileSmooth, Option<TileScreenQuad>)>>,
    /// `tile_cubic` of each tile (it does not depend on the overscaled zoom).
    cubics: RefCell<HashMap<crate::tile::TileId, Option<Rc<Cubic>>>>,
    /// Partial Mercator meshes reused by the opaque and outline passes of one frame.
    clipped_fills: RefCell<HashMap<usize, HashMap<RenderTile, ([f32; 4], Rc<fill::FillBucket>)>>>,
    /// Inputs required by all layers sharing each layout group's buckets.
    bucket_inputs: Option<&'a HashMap<usize, BucketInputs>>,
    queryable: bool,
    pub(crate) keep_buckets: bool,
    /// Shadows of extrusions from earlier frames.
    pub(crate) shadow_strips: Option<&'a RefCell<extrusion::Kept>>,
    /// Lay text out in the output's character cells instead of glyphs.
    #[cfg(feature = "scene-capture")]
    pub cells: Option<&'a crate::scene::TextCells>,
    /// Active paint transitions at the current animation timestamp, if any.
    paint_transitions: Option<&'a crate::transition::PaintTransitions>,
}

type SourceMatches = HashMap<(usize, RenderTile, String), Vec<Option<bool>>>;

impl<'a> Ctx<'a> {
    pub fn new(transform: &'a Transform, images: &'a crate::sprite::ImageMap) -> Self {
        Self {
            transform,
            text_quality: TextQuality::GlJs,
            line_breaking: LineBreaking::default(),
            #[cfg(feature = "label-reports")]
            keep_label_text: false,
            images,
            light: None,
            #[cfg(feature = "font-faces")]
            script_check: &crate::symbol::is_supported_script,
            global_state: None,
            source_state: None,
            feature_states: None,
            masks: RefCell::new(HashMap::default()),
            tiles_inside: RefCell::new(HashMap::default()),
            dems: RefCell::new(HashMap::default()),
            rotations: RefCell::default(),
            source_matches: RefCell::default(),
            filter_matches: RefCell::default(),
            smooth_tiles: RefCell::default(),
            cubics: RefCell::default(),
            clipped_fills: RefCell::default(),
            bucket_inputs: None,
            queryable: false,
            keep_buckets: true,
            shadow_strips: None,
            #[cfg(feature = "scene-capture")]
            cells: None,
            paint_transitions: None,
        }
    }

    pub(crate) fn with_bucket_inputs(mut self, groups: &'a HashMap<usize, BucketInputs>, queryable: bool) -> Self {
        self.bucket_inputs = Some(groups);
        self.queryable = queryable;
        self
    }

    pub(crate) fn with_paint_transitions(
        mut self,
        paint_transitions: Option<&'a crate::transition::PaintTransitions>,
    ) -> Self {
        self.paint_transitions = paint_transitions;
        self
    }

    pub(crate) fn has_paint_transition(&self, layer_index: usize) -> bool {
        self.paint_transitions.is_some_and(|pt| pt.has_layer(layer_index))
    }

    pub(crate) fn has_paint_transition_key(&self, layer_index: usize, key: ex::style::Paint) -> bool {
        self.paint_transitions.is_some_and(|pt| pt.get(layer_index, key).is_some())
    }

    /// Whether a transition of `key` comes from a value that depends on the feature.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn transitions_from_features(&self, layer_index: usize, key: ex::style::Paint) -> bool {
        self.paint_transitions
            .and_then(|pt| pt.get(layer_index, key))
            .is_some_and(|active| active.starts_from_features())
    }

    pub(crate) fn is_paint_transition_unset(&self, layer_index: usize, key: ex::style::Paint) -> bool {
        self.paint_transitions.is_some_and(|pt| pt.is_unset(layer_index, key))
    }

    /// Whether buckets of the layer's layout group need every feature at draw time.
    /// Without the table (tests and one-off contexts), keep them all.
    pub(crate) fn keeps_bucket_features(&self, layer: &Layer) -> bool {
        self.queryable || self.bucket_inputs.and_then(|b| b.get(&layer.bucket_id)).is_none_or(BucketInputs::per_feature)
    }

    pub(crate) fn with_state(
        mut self,
        global_state: Option<&'a ex::GlobalState>,
        feature_states: Option<&'a FeatureStates>,
    ) -> Self {
        self.global_state = global_state;
        self.feature_states = feature_states.filter(|s| !s.is_empty());
        self
    }

    pub(crate) fn eval_environment(&self, zoom: f64) -> ex::Environment<'a> {
        #[cfg(feature = "font-faces")]
        let check = self.script_check;
        #[cfg(not(feature = "font-faces"))]
        let check = &crate::symbol::is_supported_script;
        let env = ex::Environment::at_zoom(zoom).with_bearing(self.transform.bearing_deg).with_supported_script(check);
        match self.global_state {
            Some(state) => env.with_global_state(state.clone()),
            None => env,
        }
    }

    pub(crate) fn eval_context(&self, zoom: f64) -> ex::EvalContext<'a> {
        self.eval_environment(zoom).context()
    }

    pub(crate) fn layer_feature_states(
        &self,
        layer: &Layer,
    ) -> Option<&'a HashMap<String, std::sync::Arc<ex::Object>>> {
        let source = layer.source()?;
        self.feature_states?.get(source)?.map_for(layer.source_layer())
    }

    pub(crate) fn feature_state(&self, layer: &Layer, f: &BucketFeature) -> Option<&'a ex::Object> {
        let states = self.layer_feature_states(layer)?;
        let id = f.id.as_ref()?.state_key();
        states.get(id.as_ref()).map(std::sync::Arc::as_ref)
    }

    /// Start with DEM tiles built for the same view and resources by an earlier render.
    pub(crate) fn reuse_dem_tiles(&self, tiles: DemTiles) {
        *self.dems.borrow_mut() = tiles;
    }

    /// Take the DEM tiles built so far, for `reuse_dem_tiles`.
    pub(crate) fn take_dem_tiles(&self) -> DemTiles {
        self.dems.take()
    }

    /// The DEM tiles of `source`, built once per render and shared by its hillshade and
    /// color-relief layers.
    pub fn dem_tiles(
        &self,
        source: &str,
        build: impl FnOnce() -> Vec<Option<Rc<dem::DemTile>>>,
    ) -> Rc<Vec<Option<Rc<dem::DemTile>>>> {
        if let Some(cached) = self.dems.borrow().get(source) {
            return Rc::clone(cached);
        }
        let tiles = Rc::new(build());
        self.dems.borrow_mut().insert(source.to_string(), Rc::clone(&tiles));
        tiles
    }

    pub fn canonical(tile: &RenderTile) -> CanonicalTileId {
        CanonicalTileId { z: tile.canonical.z, x: tile.canonical.x, y: tile.canonical.y }
    }

    /// Whether a filter pass already run for the layer's group selected no feature of the tile.
    /// Never runs the pass itself.
    pub(crate) fn known_empty(&self, layer: &Layer, tile: RenderTile) -> bool {
        layer.filter_batch.as_ref().is_some_and(|batch| {
            self.filter_matches.borrow().get(&(layer.filter_id, tile)).is_some_and(|m| m.features_for(batch).is_empty())
        })
    }

    // Edits can inspect both the old and new value at the same index. Only bucket scans
    // of immutable tiles can share results by row.
    fn passes_filters(&self, layer: &Layer, zoom: f64, feature: &ex::Feature, row: &ex::spatial::SpatialRow) -> bool {
        layer.source_filter.as_ref().is_none_or(|source| {
            source
                .expression
                .evaluate_spatial(&self.source_environment(zoom).context().with_feature(feature), row)
                .is_truthy()
        }) && layer.filter().is_none_or(|filter| {
            filter.evaluate_spatial(&self.eval_context(zoom).with_feature(feature), row).is_truthy()
        })
    }

    fn source_environment(&self, zoom: f64) -> ex::Environment<'a> {
        let env = self.eval_environment(zoom);
        match &self.source_state {
            Some(state) => env.with_global_state(state.clone()),
            None => env,
        }
    }

    /// Prepare one source feature `index` in `tf` as a `BucketFeature`, returning `None` if
    /// excluded by either filter.
    pub(crate) fn prepare_bucket_feature(
        &self,
        layer: &Layer,
        tf: &TileFeatures,
        index: usize,
    ) -> Option<BucketFeature> {
        self.prepare_feature(layer, tf, index, true)
    }

    /// `prepare_bucket_feature`, applying the layer's and the source's filters only if `filtered`.
    #[inline]
    pub(crate) fn prepare_feature(
        &self,
        layer: &Layer,
        tf: &TileFeatures,
        index: usize,
        filtered: bool,
    ) -> Option<BucketFeature> {
        let f = tf.layer.features.get(index)?;
        let zoom = tf.tile.overscaled_z as f64;
        let canonical = Self::canonical(&tf.tile);
        let scale = EXTENT / tf.layer.extent as f64;
        let mut id = f.id.clone();
        let mut feature = ex::Feature::new(f.properties.clone());
        feature.id = id.as_ref().map(mvt::FeatureId::to_value);
        feature.geometry_type = Some(geometry_type(f.ty));
        let input = HostShape { geometry: &f.geometry, ty: f.ty, scale, tile: canonical };
        let row = ex::spatial::SpatialRow::new(index, &input);
        if filtered && !self.passes_filters(layer, zoom, &feature, &row) {
            return None;
        }
        let needs_geometry = self
            .bucket_inputs
            .and_then(|b| b.get(&layer.bucket_id))
            .map_or_else(|| BucketInputs::retains_geometry(layer), |g| g.geometry_readers != 0);
        let spatial = needs_geometry.then(|| Box::new(input.store()));
        if layer.layer_type() != &ex::style::LayerType::Symbol {
            layer.promote_bucket_id(&mut feature);
            if layer.promote_id.is_some() {
                id = feature.id.clone().map(mvt::FeatureId::from);
            }
        }
        Some(BucketFeature { feature, id, ty: f.ty, sort_key: 0.0, index, spatial })
    }

    /// Borrow the tile-order row numbers selected by a shared filter pass.
    fn filter_indices(&self, layer: &Layer, tf: &TileFeatures) -> Option<std::cell::Ref<'_, [usize]>> {
        let batch = layer.filter_batch.as_ref()?;
        let key = (layer.filter_id, tf.tile);
        self.filter_matches.borrow_mut().entry(key).or_insert_with(|| {
            let env = self.eval_environment(self.transform.zoom).with_filter_zoom(tf.tile.overscaled_z as f64);
            batch.evaluate_many(&env, &tf.layer.features, |f| (&f.properties, geometry_type(f.ty)))
        });
        Some(std::cell::Ref::map(self.filter_matches.borrow(), |cache| cache[&key].features_for(batch)))
    }

    /// Filter at the tile's zoom and sort by `sort_key_prop` if set.
    /// Each bucket reads the selected geometry in the form it needs.
    pub fn bucket_features(&self, layer: &Layer, tf: &TileFeatures, sort_key_prop: Option<&str>) -> Vec<BucketFeature> {
        self.bucket_features_in_bounds(layer, tf, sort_key_prop, None)
    }

    /// Like [`Self::bucket_features`], skipping features with no raw vertex inside `raw_bounds`
    /// (`[min_x, min_y, max_x, max_y]` in MVT tile units) before cloning properties or evaluating
    /// filters and sort keys. When `raw_bounds` is `None`, the loop performs no bounds checks.
    fn bucket_features_in_bounds(
        &self,
        layer: &Layer,
        tf: &TileFeatures,
        sort_key_prop: Option<&str>,
        raw_bounds: Option<[i32; 4]>,
    ) -> Vec<BucketFeature> {
        if tf.layer.features.is_empty() {
            return Vec::new();
        }
        let zoom = tf.tile.overscaled_z as f64;
        let canonical = Self::canonical(&tf.tile);
        let mut out = Vec::new();
        let filter = layer.filter().map(AsRef::as_ref);
        let sort_prop = sort_key_prop.map(|p| layer.layout(p)).filter(|p| !p.is_constant());
        let scale = EXTENT / tf.layer.extent as f64;
        let needs_geometry = self
            .bucket_inputs
            .and_then(|b| b.get(&layer.bucket_id))
            .map_or_else(|| BucketInputs::retains_geometry(layer), |g| g.geometry_readers != 0);
        let env = self.eval_environment(zoom);
        let mut cache;
        let mut source_cache = if let Some(source) = &layer.source_filter {
            cache = self.source_matches.borrow_mut();
            let rows = cache
                .entry((source.index, tf.tile, tf.layer.name.clone()))
                .or_insert_with(|| vec![None; tf.layer.features.len()]);
            Some((&source.expression, self.source_environment(zoom), rows))
        } else {
            None
        };
        let mut prepare = |index: usize, accepted: bool| {
            let pending = match &mut source_cache {
                Some((filter, source_env, rows)) => match rows[index] {
                    Some(false) => return,
                    Some(true) => None,
                    None => Some((*filter, source_env, &mut rows[index])),
                },
                None => None,
            };
            let f = &tf.layer.features[index];
            let mut id = f.id.clone();
            let mut feature = ex::Feature::new(f.properties.clone());
            feature.id = id.as_ref().map(mvt::FeatureId::to_value);
            feature.geometry_type = Some(geometry_type(f.ty));
            let input = HostShape { geometry: &f.geometry, ty: f.ty, scale, tile: canonical };
            let row = ex::spatial::SpatialRow::new(index, &input);
            if let Some((source, source_env, slot)) = pending {
                let ctx = source_env.context().with_feature(&feature);
                let pass = source.evaluate_spatial(&ctx, &row).is_truthy();
                *slot = Some(pass);
                if !pass {
                    return;
                }
            }
            if !accepted && let Some(filter) = filter {
                let ctx = env.context().with_feature(&feature);
                if !filter.evaluate_spatial(&ctx, &row).is_truthy() {
                    return;
                }
            }
            let spatial = needs_geometry.then(|| Box::new(input.store()));
            let sort_key = match sort_prop {
                Some(p) => num(&p.evaluate_spatial(&env.context().with_feature(&feature), &row)),
                None => 0.,
            };
            // Symbols also resolve text, icons and their sort key with the wire ID.
            if layer.layer_type() != &ex::style::LayerType::Symbol {
                layer.promote_bucket_id(&mut feature);
                if layer.promote_id.is_some() {
                    id = feature.id.clone().map(mvt::FeatureId::from);
                }
            }
            out.push(BucketFeature { feature, id, ty: f.ty, sort_key, index, spatial });
        };
        if let Some(indices) = self.filter_indices(layer, tf) {
            for &index in indices.iter() {
                if raw_bounds.is_none_or(|b| tf.layer.features[index].geometry.any_point_in(b)) {
                    prepare(index, true);
                }
            }
        } else {
            for index in 0..tf.layer.features.len() {
                if raw_bounds.is_none_or(|b| tf.layer.features[index].geometry.any_point_in(b)) {
                    prepare(index, false);
                }
            }
        }
        if sort_prop.is_some() {
            out.sort_by(|a, b| a.sort_key.partial_cmp(&b.sort_key).unwrap_or(std::cmp::Ordering::Equal));
        }
        out
    }

    /// Evaluate a paint property for a feature at the current zoom.
    pub fn paint<'n>(
        &self,
        layer: &Layer,
        name: impl ex::style::PropertyName<'n, ex::style::Paint>,
        f: Option<&BucketFeature>,
        tile: &RenderTile,
    ) -> Value {
        let resolved = name.resolve();
        let (prop, key) = match resolved {
            Ok(key) => (layer.paint(key), Some(key)),
            Err(raw) => (layer.paint(raw), <ex::style::Paint as ex::style::Key>::from_name(raw)),
        };
        if let Some(transitions) = self.paint_transitions
            && let Some(key) = key
            && let Some(active) = transitions.get(layer.index, key)
        {
            return active.evaluate(transitions.now_ms(), prop, &|p, state| {
                self.eval_paint_with(layer, p, f, tile, self.transform.zoom, state)
            });
        }
        self.eval_paint(layer, prop, f, tile, self.transform.zoom)
    }

    pub(crate) fn eval_paint(
        &self,
        layer: &Layer,
        p: &PropertyValue,
        f: Option<&BucketFeature>,
        tile: &RenderTile,
        zoom: f64,
    ) -> Value {
        self.eval_paint_with(layer, p, f, tile, zoom, None)
    }

    /// `state` replaces the current `global-state` overrides, for a value being transitioned from.
    fn eval_paint_with(
        &self,
        layer: &Layer,
        p: &PropertyValue,
        f: Option<&BucketFeature>,
        _tile: &RenderTile,
        zoom: f64,
        state: Option<&ex::GlobalState>,
    ) -> Value {
        let names = self.images.names();
        let lookup = |name: &str| names.contains(name);
        let mut input = self.eval_context(zoom).with_image_lookup(&lookup);
        if let Some(state) = state {
            input.set_global_state(state.clone());
        }
        if let Some(f) = f {
            input.set_feature(Some(&f.feature));
            if p.dependencies().contains(ex::analysis::Dependencies::FEATURE_STATE)
                && let Some(state) = self.feature_state(layer, f)
            {
                input.set_feature_state(state);
            }
        }
        if let Some(f) = f { f.property(p, input) } else { p.evaluate(&input) }
    }

    pub fn layout<'n>(
        &self,
        layer: &Layer,
        name: impl ex::style::PropertyName<'n, ex::style::Layout>,
        f: Option<&BucketFeature>,
        tile: &RenderTile,
    ) -> Value {
        self.eval(layer.layout(name), f, tile, tile.overscaled_z as f64)
    }

    pub(crate) fn eval(&self, p: &PropertyValue, f: Option<&BucketFeature>, _tile: &RenderTile, zoom: f64) -> Value {
        let names = self.images.names();
        let lookup = |name: &str| names.contains(name);
        let mut input = self.eval_context(zoom).with_image_lookup(&lookup);
        input.set_feature(f.map(|f| &f.feature));
        if let Some(f) = f { f.property(p, input) } else { p.evaluate(&input) }
    }

    /// `translatePosition` as a world-space (CSS px) offset.
    pub fn translate(&self, layer: &Layer, prefix: &str, tile: &RenderTile) -> [f64; 2] {
        use ex::style::Paint as K;
        let (translate, anchor) = match prefix {
            "fill" => (K::FillTranslate, K::FillTranslateAnchor),
            "line" => (K::LineTranslate, K::LineTranslateAnchor),
            "circle" => (K::CircleTranslate, K::CircleTranslateAnchor),
            "icon" => (K::IconTranslate, K::IconTranslateAnchor),
            "text" => (K::TextTranslate, K::TextTranslateAnchor),
            "fill-extrusion" => (K::FillExtrusionTranslate, K::FillExtrusionTranslateAnchor),
            _ => return [0.0, 0.0],
        };
        let zoom = self.transform.zoom;
        let t = num2(&self.paint(layer, translate, None, tile));
        let anchor = self.eval_paint(layer, layer.paint(anchor), None, tile, zoom);
        if anchor.as_str() == Some("viewport") {
            // Screen-aligned: undo the map rotation.
            let a = -self.transform.bearing_rad;
            let (s, c) = a.sin_cos();
            [t[0] * c - t[1] * s, t[0] * s + t[1] * c]
        } else {
            t
        }
    }
}

pub fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

pub fn num2(v: &Value) -> [f64; 2] {
    match v {
        Value::Array(a) if a.len() >= 2 => [num(&a[0]), num(&a[1])],
        _ => [0.0, 0.0],
    }
}

/// Premultiplied color times opacity.
pub fn rgba_from_color(c: &crate::expression::color::Color, opacity: f64) -> Rgba {
    c.premultiplied_rgba().map(|v| (v * opacity) as f32)
}

/// Premultiplied color times opacity.
pub fn color(v: &Value, opacity: f64) -> Rgba {
    v.as_color().map_or([0.0; 4], |c| rgba_from_color(c, opacity))
}

/// Straight RGB for light and extrusion colors, whose alpha is ignored.
fn opaque_rgb(v: &Value) -> Option<[f32; 3]> {
    v.as_color()?;
    let [r, g, b, a] = color(v, 1.);
    let a = if a > 0. { a } else { 1. };
    Some([r, g, b].map(|c| (c / a).clamp(0., 1.)))
}

pub(crate) fn dummy_tile() -> RenderTile {
    RenderTile { overscaled_z: 0, wrap: 0, canonical: crate::tile::TileId { z: 0, x: 0, y: 0 } }
}

/// `(tile, source feature index)` pairs to index again, sorted by drawing order of the tile and
/// then by feature. `None` indexes every feature.
pub type Subset<'a> = Option<&'a [(RenderTile, usize)]>;

fn subset_in_tile(subset: Subset, tile: RenderTile) -> Subset {
    subset.map(|pairs| pairs.chunk_by(|a, b| a.0 == b.0).find(|run| run[0].0 == tile).unwrap_or_default())
}

/// Index the features of a fill, line or circle layer without drawing them, into the layer that
/// `index` has already begun.
pub fn query_vector_layer(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    subset: Subset,
    index: &mut crate::FeatureIndex,
) {
    match layer.layer_type() {
        ex::style::LayerType::Fill => query_fill(layer, ctx, tiles, clip, subset, index),
        ex::style::LayerType::Line => line::query_line(layer, ctx, tiles, clip, subset, index),
        ex::style::LayerType::Circle => query_circle(layer, ctx, tiles, clip, subset, index),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tile::TileId;

    #[test]
    fn simple_world_cut_preserves_densified_vertices() {
        let ring = vec![[0.5, 0.], [0.75, 0.], [1.5, 0.], [1.5, 0.5], [0.5, 0.5], [0.5, 0.]];
        let rings = [ring];
        assert_eq!(clip_globe_rings(&rings, 0., 1.), mvt::clip_axis(&rings, GeomType::Polygon, 0., 1., 0));
    }

    #[test]
    fn world_cut_keeps_interior_holes_in_their_original_coordinates() {
        let outer = vec![[0., 0.], [1.1, 0.], [1.1, 1.], [0., 1.], [0., 0.]];
        let cut = vec![[0.9, 0.5], [0.9, 0.75], [1.1, 0.75], [1.1, 0.5], [0.9, 0.5]];
        let inner = vec![[0.1, 0.1], [0.1, 0.2], [0.2, 0.2], [0.2, 0.1], [0.1, 0.1]];
        let parts = clip_globe_rings(&[outer, cut, inner.clone()], 0., 1.);
        assert_eq!(parts.len(), 2);
        assert!(parts.contains(&inner));
    }

    #[test]
    fn globe_world_cut_separates_disconnected_parts_before_horizon_clipping() {
        // Two arms connected only in the tile buffer. Connecting them across
        // the gap on the antimeridian would introduce a zero-width spike.
        let ring = [
            [0.75, 0.125],
            [1.125, 0.125],
            [1.125, 0.875],
            [0.75, 0.875],
            [0.75, 0.75],
            [1.0625, 0.75],
            [1.0625, 0.25],
            [0.75, 0.25],
            [0.75, 0.125],
        ];
        for wrap in [-1., 0., 1.] {
            let shifted = ring.iter().map(|&[x, y]| [x + wrap, y]).collect();
            let parts = clip_globe_rings(&[shifted], wrap, wrap + 1.);
            assert_eq!(parts.len(), 2);
            assert!(
                parts.iter().all(|part| part.first() == part.last()
                    && part.windows(2).all(|edge| (edge[0][1] - edge[1][1]).abs() < 0.2))
            );
            assert!(parts.iter().any(|part| part[0][1] < 0.5));
            assert!(parts.iter().any(|part| part[0][1] > 0.5));
        }
    }

    #[test]
    fn polygon_scan_cancels_a_diagonal_with_duplicated_vertices() {
        let points = [[0., 0.], [4., 0.], [4., 4.], [0., 4.], [0., 0.], [4., 4.]];
        // The second triangle uses copies of the diagonal's endpoints and opposite winding.
        let mut outline = Vec::new();
        triangle_outline(&points, &[0, 1, 2, 4, 3, 5], &mut outline, &mut Vec::new());
        let mut rows = Vec::new();
        assert!(raster::Scan::default().runs([0, 0, 4, 4], &points, &outline, |y, x0, x1, _| {
            rows.push((y, x0, x1));
        }));
        assert_eq!(rows, [(0, 0, 4), (1, 0, 4), (2, 0, 4), (3, 0, 4)]);
    }

    #[test]
    fn tile_grid_scaling_matches_rounding_including_buffer_and_half_units() {
        for extent in [1, 256, 4096, 8192, 10000, 16384, 65535] {
            let scale = EXTENT / f64::from(extent);
            for p in [[-4097, 8193], [-1, 1], [0, 0], [i32::MIN, i32::MAX]] {
                let expected = p.map(|v| (f64::from(v) * scale).round().to_bits());
                assert_eq!(bucket::scale_point(&p, scale).map(f64::to_bits), expected);
            }
        }
    }

    #[test]
    fn point_bounds_ignore_nan_one_axis_at_a_time() {
        let points = [[f64::NAN, 3.0], [-1.0, 2.0], [5.0, f64::NAN]];
        assert_eq!(point_bounds(points.iter()), [-1.0, 2.0, 5.0, 3.0]);
        let empty = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        assert_eq!(point_bounds([].iter()), empty);
        assert_eq!(point_bounds([[f64::NAN; 2]].iter()), empty);
    }

    #[test]
    fn fill_bounds_enclose_fractional_and_large_coordinates() {
        for x in [0.1, 8192.0001, 33554433.5] {
            let [l, t, r, b] = FillPolygon::bounds_of(&[[-x, -x], [x, x]]).map(f64::from);
            assert!(l <= -x && t <= -x && r >= x && b >= x);
        }
    }

    #[test]
    fn fill_outline_defers_persistent_triangles_until_a_pattern_needs_them() {
        let points = [[0., 0.], [8., 0.], [8., 4.], [4., 4.], [4., 8.], [0., 8.]];
        let rings = [points.len()];
        let polygon = FillPolygon {
            crs: 0,
            points: 0..points.len(),
            ring_lens: 0..1,
            triangles: Default::default(),
            outline: Default::default(),
            bounds: FillPolygon::bounds_of(&points),
            edge: false,
            ring_outline: false,
            rings: false,
        };
        let mut outline = Vec::new();
        let mut triangles = vec![9, 10, 11];
        let (mut earcut, mut holes, mut indices, mut edges) = (None, vec![], vec![], vec![]);
        for _ in 0..2 {
            let boundary = polygon.boundary_lazy(
                &points,
                &rings,
                &mut outline,
                &mut triangles,
                &mut earcut,
                &mut holes,
                &mut indices,
                &mut edges,
                &mut RingCheck::default(),
            );
            assert_eq!(boundary.unwrap().len(), 6);
            assert!(polygon.triangles.get().is_none());
            assert_eq!(triangles, [9, 10, 11]);
        }
        // A solid L needs no triangulation, even in scratch. A later pattern
        // still gets the same indices as a fresh earcut of the ring.
        assert!(earcut.is_none() && indices.is_empty() && edges.is_empty());
        let mut expected: Vec<u32> = Vec::new();
        earcut::Earcut::new().earcut_slice(&points, &[], &mut expected);
        assert_eq!(expected.len(), 12);
        for _ in 0..2 {
            let actual =
                polygon.ensure_triangles(&points, &rings, &mut triangles, &mut earcut, &mut holes, &mut indices);
            assert_eq!(actual, expected);
            assert_eq!(triangles.len(), 15);
        }
        assert_eq!(outline.len(), 6);
    }

    #[test]
    fn fill_boundaries_share_storage_and_cache_failed_attempts() {
        let polygon = || FillPolygon {
            crs: 0,
            points: 0..4,
            ring_lens: 0..1,
            triangles: std::cell::OnceCell::from(0..6),
            outline: Default::default(),
            bounds: [0.0, 0.0, 4096.0, 4096.0],
            edge: false,
            ring_outline: false,
            rings: false,
        };
        let points = [[0., 0.], [8., 0.], [8., 8.], [0., 8.]];
        let mut storage = Vec::new();
        let mut scratch = Vec::new();
        let (first, second, invalid) = (polygon(), polygon(), polygon());
        let triangles = [0, 1, 2, 2, 3, 0];
        let expected = first.boundary(&points, &triangles, &mut storage, &mut scratch).unwrap().to_vec();
        assert_eq!(expected.len(), 4);
        assert!(invalid.boundary(&points, &[0, 1, 2, 2, 3, 3], &mut storage, &mut scratch).is_none());
        assert!(invalid.outline.get().unwrap().is_empty());
        second.boundary(&points, &triangles, &mut storage, &mut scratch).unwrap();
        assert_eq!(first.boundary(&points, &triangles, &mut storage, &mut scratch).unwrap(), expected);
        assert_eq!(storage.len(), 8);
    }

    #[test]
    fn ring_outlines_match_earcut_and_reject_ambiguous_cases() {
        let ring_outline = |pts: &[[f64; 2]], out: &mut Vec<[u32; 2]>| {
            pts.len() > 3 && convex_ring_outline(pts, out) || RingCheck::default().outline(pts, &[pts.len()], out)
        };
        let mut earcut = earcut::Earcut::new();
        let mut tris = Vec::new();
        let mut scratch = Vec::new();
        let mut check_matches = |pts: &[[f64; 2]]| {
            let mut fast = Vec::new();
            assert!(ring_outline(pts, &mut fast), "expected the rings of {pts:?}");
            tris.clear();
            earcut.earcut_slice(pts, &[], &mut tris);
            let mut ref_out = Vec::new();
            triangle_outline(pts, &tris, &mut ref_out, &mut scratch);
            let coords = |edges: &[[u32; 2]]| {
                let mut v: Vec<([u64; 2], [u64; 2])> = edges
                    .iter()
                    .map(|&[i, j]| (pts[i as usize].map(f64::to_bits), pts[j as usize].map(f64::to_bits)))
                    .collect();
                v.sort_unstable();
                v
            };
            assert_eq!(coords(&fast), coords(&ref_out), "mismatch for {pts:?}");
        };
        // CW and CCW quads, closed and open, and convex octagons.
        check_matches(&[[0., 0.], [10., 0.], [10., 10.], [0., 10.], [0., 0.]]);
        check_matches(&[[0., 0.], [0., 10.], [10., 10.], [10., 0.], [0., 0.]]);
        let mut concave_quad = [[0., 0.], [10., 0.], [2., 2.], [0., 10.]];
        check_matches(&concave_quad);
        concave_quad.reverse();
        check_matches(&concave_quad);
        check_matches(&[[2., 0.], [6., 0.], [8., 2.], [8., 6.], [6., 8.], [2., 8.], [0., 6.], [0., 2.]]);

        let mut building = [[0., 0.], [10., 0.], [10., 4.], [4., 4.], [4., 10.], [0., 10.]];
        check_matches(&building);
        building.reverse();
        check_matches(&building);
        let far = building.map(|[x, y]| [x + 8_388_608., y]);
        assert!(!ring_outline(&far, &mut Vec::new()));
        // Include both the closing vertex and a concave corner across the wrap.
        check_matches(&[[4., 4.], [4., 10.], [0., 10.], [0., 0.], [10., 0.], [10., 4.], [4., 4.]]);
        // Alternate long and short radii.
        let mut notches = [
            [10., 0.],
            [5., 2.],
            [7., 7.],
            [2., 5.],
            [0., 10.],
            [-2., 5.],
            [-7., 7.],
            [-5., 2.],
            [-10., 0.],
            [-5., -2.],
            [-7., -7.],
            [-2., -5.],
            [0., -10.],
            [2., -5.],
            [7., -7.],
            [5., -2.],
        ]
        .to_vec();
        check_matches(&notches);
        notches.push([8., -1.]);
        check_matches(&notches);
        // Reject 5-point self-intersecting stars, non-integer coordinates, and large coordinates.
        let mut out = Vec::new();
        let rejected: &[&[[f64; 2]]] = &[
            // Crossings (including the closing edge), a non-adjacent touch and a reversal.
            &[[0., 0.], [10., 0.], [0., 10.], [10., 10.]],
            &[[0., 0.], [10., 10.], [0., 10.], [10., 0.]],
            &[[0., 0.], [10., 0.], [10., 10.], [4., 0.], [0., 10.]],
            &[[0., 0.], [10., 0.], [6., 0.], [6., 10.], [0., 10.]],
            // Pentagram: all turns same sign, winds twice (dx_flips == 4).
            &[[0., -100.], [59., 81.], [-95., -31.], [95., -31.], [-59., 81.]],
            &[[0.5, 0.], [10., 0.], [10., 10.], [0., 10.]],
            &[[0., 0.], [20_000_000., 0.], [20_000_000., 10.], [0., 10.]],
        ];
        for &pts in rejected {
            out.clear();
            assert!(!ring_outline(pts, &mut out), "expected rejection for {pts:?}");
            assert!(out.is_empty());
        }
    }

    #[test]
    fn translucent_scan_matches_overlapping_triangles_with_mask_and_depth() {
        let points = [[0., 0.], [6., 0.], [6., 4.], [0., 4.], [2., 0.], [8., 0.], [8., 4.], [2., 4.]];
        // Two overlapping rectangles with opposite orientations and a repeated triangle.
        let indices = [0, 1, 2, 2, 3, 0, 4, 6, 5, 4, 7, 6, 0, 1, 2];
        let mut outline = Vec::new();
        triangle_outline(&points, &indices, &mut outline, &mut Vec::new());
        let c = [0.23, 0.07, 0.17, 0.37];
        let mask = raster::Mask::from_owners(8, 4, 1, (0..32).map(|i| if i % 8 == 3 { u32::MAX } else { 0 }));
        for mask in [None, Some(&mask[0])] {
            let mut expected = raster::Target::cleared(8, 4, [27, 18, 9, 124]);
            let mut actual = raster::Target::cleared(8, 4, [27, 18, 9, 124]);
            for t in [&mut expected, &mut actual] {
                t.cull = true;
                t.occ = vec![0; 32];
                t.occ[4] = 1;
            }
            for t in indices.as_chunks::<3>().0 {
                raster::triangle(&mut expected, mask, t.map(|i| points[i as usize]), [[]; 3], &mut |_| Some(c));
            }
            let mut max_count = 0;
            assert!(raster::Scan::default().runs(actual.clip, &points, &outline, |y, x0, x1, count| {
                max_count = max_count.max(count);
                actual.blend_run(mask, y, x0..x1, c, count);
            }));
            assert_eq!(max_count, 3);
            assert_eq!(actual.px, expected.px);
            assert_eq!(actual.occ, expected.occ);
        }
    }

    #[test]
    fn polygon_scan_matches_its_triangles() {
        // xorshift: reproducible without a dependency.
        let mut state = 0x9e3779b97f4a7c15u64;
        let mut next = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let (w, h) = (48usize, 40usize);
        let mut earcut = earcut::Earcut::new();
        let (mut scan, mut edges) = (raster::Scan::default(), Vec::new());
        let (mut rings, mut certified) = (RingCheck::default(), [0; 2]);
        let (mut scanned, mut outlined, mut refused, mut overlapped, mut single) = (0, 0, 0, 0, 0);
        for case in 0..6000 {
            // Rings of a few points on a coarse or fine grid: coarse grids give collinear,
            // repeated and crossing edges; some rings are holes, some lie outside the first.
            let grid = [4, 16, 256][case % 3] as u64;
            let mut points: Vec<[f64; 2]> = Vec::new();
            let mut holes: Vec<u32> = Vec::new();
            for ring in 0..1 + next(3) {
                if ring != 0 {
                    holes.push(points.len() as u32);
                }
                // Some are stars, which do not cross themselves: a large one around small holes.
                if case % 6 == 5 {
                    let (x, r) = [(128.0, 100), (90.0, 10), (166.0, 10)][ring as usize];
                    let n = 5 + next(20);
                    points.extend((0..n).map(|i| {
                        let (sin, cos) = (i as f64 / n as f64 * std::f64::consts::TAU).sin_cos();
                        let r = (r + next(28)) as f64;
                        [(x + r * cos).round(), (128.0 + r * sin).round()]
                    }));
                    continue;
                }
                for _ in 0..3 + next(6) {
                    points.push([next(grid) as f64 * (256 / grid) as f64, next(grid) as f64 * (256 / grid) as f64]);
                }
            }
            let mut indices: Vec<u32> = Vec::new();
            earcut.earcut_slice(&points, &holes, &mut indices);
            let mut outline = Vec::new();
            let mut starts = vec![0];
            starts.extend(holes.iter().map(|&h| h as usize));
            starts.push(points.len());
            let lens: Vec<usize> = starts.windows(2).map(|w| w[1] - w[0]).collect();
            if holes.is_empty() && convex_ring_outline(&points, &mut outline) {
            } else if rings.outline(&points, &lens, &mut outline) {
                // `earcut` gives something else for a hole outside the outer ring.
                let area = |i: &[u32]| signed_area(&[0, 1, 2].map(|k| points[i[k] as usize])).abs();
                let areas = starts.windows(2).map(|w| signed_area(&points[w[0]..w[1]]).abs());
                let net: f64 = areas.enumerate().map(|(k, a)| if k == 0 { a } else { -a }).sum();
                if indices.chunks(3).map(area).sum::<f64>() != net {
                    continue;
                }
                certified[usize::from(!holes.is_empty())] += 1;
            } else {
                triangle_outline(&points, &indices, &mut outline, &mut edges);
            }
            // Screen transforms that put corners on pixel centers and rows, and rotated ones.
            let (scale, angle, shift) = match next(4) {
                0 => (0.125, 0.0, 0.5),
                1 => (0.25, std::f64::consts::FRAC_PI_2, 0.0),
                2 => (0.03 + next(1000) as f64 / 2000.0, next(628) as f64 / 100.0, next(100) as f64 / 7.0),
                _ => (1.0 + next(100) as f64, next(628) as f64 / 100.0, -(next(3000) as f64)),
            };
            let (sin, cos) = f64::sin_cos(angle);
            let screen: Vec<[f64; 2]> = points
                .iter()
                .map(|p| {
                    let x = scale * (cos * p[0] - sin * p[1]) + shift + 4.0;
                    [x, scale * (sin * p[0] + cos * p[1]) + shift + 2.0]
                })
                .collect();
            let clip = [next(6) as usize, next(6) as usize, w - next(6) as usize, h - next(6) as usize];
            let mut expected = vec![0usize; w * h];
            for t in indices.as_chunks::<3>().0 {
                if let Some(setup) = raster::Setup::new(clip, t.map(|i| screen[i as usize])) {
                    setup.runs(|y, x0, x1| expected[y * w + x0..y * w + x1].iter_mut().for_each(|n| *n += 1));
                }
            }
            if outline.is_empty() {
                continue;
            }
            outlined += 1;
            let mut actual = vec![0usize; w * h];
            let mut rows = Vec::new();
            let drawn = scan.runs(clip, &screen, &outline, |y, x0, x1, count| {
                assert!(x0 < x1 && clip[0] <= x0 && x1 <= clip[2] && clip[1] <= y && y < clip[3]);
                // Runs of a row are disjoint and ascending.
                assert!(rows.last().is_none_or(|&(py, px)| py < y || (py == y && px <= x0)), "case {case}");
                rows.push((y, x1));
                actual[y * w + x0..y * w + x1].fill(count);
            });
            if !drawn {
                assert!(rows.is_empty());
                refused += 1;
                continue;
            }
            scanned += expected.iter().filter(|c| **c > 0).count();
            if expected.iter().any(|&count| count > 1) {
                overlapped += 1;
            } else {
                single += 1;
            }
            assert!(actual == expected, "case {case}: {points:?} {holes:?} scale {scale} angle {angle} shift {shift}");
        }
        assert!(outlined > 3000 && scanned > 100_000 && refused < outlined / 15, "{outlined} {scanned} {refused}");
        assert!(certified.iter().all(|&n| n > 50), "{certified:?}");
        assert!(overlapped > 100 && single > 1000, "{overlapped} {single}");
        // Too large for the row arithmetic: the caller draws triangles instead.
        assert!(!scan.runs(
            [0, 0, 8, 8],
            &[[0.0, 0.0], [1e300, 0.0], [0.0, f64::NAN]],
            &[[0, 1], [1, 2], [2, 0]],
            |_, _, _, _| panic!()
        ));
    }

    #[test]
    fn fill_clip_requires_a_common_outside_edge() {
        let clip = [10, 20, 80, 90];
        for ring in [
            [[8., 25.], [6., 40.], [7., 95.]],
            [[82., 25.], [86., 40.], [87., 95.]],
            [[20., 18.], [45., 16.], [85., 17.]],
            [[20., 92.], [45., 96.], [85., 97.]],
        ] {
            assert!(outside_clip(&ring, clip));
        }
        // No vertex inside, but the polygon surrounds the entire visible area.
        assert!(!outside_clip(&[[0., 0.], [100., 0.], [100., 100.], [0., 100.]], clip));
        // The first point is off both edges. Later points cross different edges.
        assert!(!outside_clip(&[[0., 0.], [50., 0.], [0., 80.]], clip));
        assert!(!outside_clip(&[[0., 30.], [9.5, 40.], [0., 50.]], clip));
        assert!(!outside_clip(&[[30., 30.], [35., 40.], [30., 50.]], clip));
    }

    #[test]
    fn point_layers_round_before_clipping_and_keep_source_order() {
        let layer = mvt::Layer {
            name: "dots".into(),
            extent: 32768,
            features: vec![mvt::Feature {
                id: None,
                ty: GeomType::Point,
                properties: Default::default(),
                geometry: mvt::Geometry::from_paths(vec![
                    vec![[-1, 4], [-2, 4], [32766, 0]],
                    vec![],
                    vec![[32765, 5], [0, 32768], [4, 8]],
                ]),
            }],
        };
        let tf = TileFeatures { tile: dummy_tile(), mask: &Mask::empty(), layer: &layer, buckets: None };
        assert!(tf.points_in_tile(0).eq([[0., 1.], [8191., 1.], [1., 2.]]));
        // A query still returns the original feature, including its buffered points.
        assert_eq!(tf.scaled_geometry(0).iter().flatten().count(), 6);
    }

    #[test]
    fn borrowed_spatial_paths_match_owned_lines_and_polygon_holes() {
        use serde_json::json;
        let tile = CanonicalTileId { z: 0, x: 0, y: 0 };
        let within = ex::compile_expression(
            &json!(["within",{"type":"Polygon","coordinates":[[[-5,-5],[5,-5],[5,5],[-5,5],[-5,-5]]]}]),
            &json!({"type":"boolean"}),
            None,
        )
        .unwrap();
        let distance = ex::compile_expression(
            &json!(["distance",{"type":"Point","coordinates":[0,0]}]),
            &json!({"type":"number"}),
            None,
        )
        .unwrap();
        for (kind, paths, inside) in [
            (
                ex::GeometryType::LineString,
                vec![vec![[1497, 1501], [1504, 1502]], vec![[1491, 1492], [1495, 1498]]],
                true,
            ),
            (ex::GeometryType::LineString, vec![vec![[-1, 1500], [1502, 1500]]], false),
            (
                ex::GeometryType::Polygon,
                vec![
                    vec![[1470, 1470], [1530, 1470], [1530, 1530], [1470, 1530], [1470, 1470]],
                    vec![[1490, 1490], [1490, 1510], [1510, 1510], [1510, 1490], [1490, 1490]],
                ],
                false,
            ),
        ] {
            let scale = EXTENT / 3000.;
            let mut bare = ex::Feature::default();
            bare.geometry_type = Some(kind);
            let geometry = mvt::Geometry::from_paths(paths);
            let ty = if kind == ex::GeometryType::Polygon { GeomType::Polygon } else { GeomType::LineString };
            let host = HostShape { geometry: &geometry, ty, scale, tile };
            let stored = host.store();
            let stored = stored.input();
            for h in [&host, &stored] {
                let row = ex::spatial::SpatialRow::new(0, h);
                let ctx = ex::EvalContext::new(&bare);
                assert_eq!(within.try_evaluate_spatial(&ctx, &row).unwrap().is_truthy(), inside);
                assert!(distance.try_evaluate_spatial(&ctx, &row).unwrap().as_f64().unwrap() > 0.);
            }
        }
    }

    #[test]
    fn spatial_filters_borrow_paths_only_when_reached_and_retain_them_for_paint() {
        use crate::mvt::Geometry;
        use serde_json::json;
        let inside = json!(["within",{"type":"Polygon","coordinates":[[[-5,-5],[5,-5],[5,5],[-5,5],[-5,-5]]]}]);
        let distance = json!(["distance",{"type":"Point","coordinates":[0,0]}]);
        let style = crate::style::Style::parse(json!({"layers":[
            {"id":"a","source":"s","type":"circle","filter":["all",["has","keep"],inside]},
            {"id":"b","source":"s","type":"circle","filter":["<",distance,10]},
            {"id":"c","source":"s","type":"circle","filter":["all",["has","keep"],inside],
             "paint":{"circle-radius":["case",inside,["number",["feature-state","radius"],4],2]}}
        ]}));
        let transform = Transform::new([0., 0.], 0., 0., 32., 32., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let features = [json!({"keep":true}), json!({})]
            .into_iter()
            .enumerate()
            .map(|(i, props)| {
                let Value::Object(obj) = Value::from_json(&props) else { unreachable!() };
                let x = if i == 0 { 2048 } else { 1024 };
                mvt::Feature {
                    id: None,
                    ty: GeomType::Point,
                    properties: ex::Properties::Object(obj),
                    geometry: Geometry::from_paths(vec![vec![[x, 2048]], vec![[x + 1, 2048]]]),
                }
            })
            .collect();
        let bytes = mvt::encode(&[mvt::Layer { name: "p".into(), extent: 4096, features }]);
        let layers = mvt::decode(&bytes, |_| true).unwrap();
        let tf = TileFeatures { tile: dummy_tile(), mask: &Mask::empty(), layer: &layers[0], buckets: None };
        let Geometry::Packed(skipped) = &tf.layer.features[1].geometry else { unreachable!() };
        let selected = ctx.bucket_features(&style.layers[0], &tf, None);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].index, 0);
        assert!(selected[0].spatial.is_none());
        assert!(skipped.cached().is_none());
        let selected = ctx.bucket_features(&style.layers[1], &tf, None);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].index, 0);
        assert!(selected[0].spatial.is_none());
        let groups = bucket_inputs(&style.layers);
        assert_eq!(style.layers[0].bucket_id, style.layers[2].bucket_id);
        let ctx = ctx.with_bucket_inputs(&groups, false);
        let selected = ctx.bucket_features(&style.layers[0], &tf, None);
        assert_eq!(
            selected[0].spatial.as_ref().unwrap().input().paths().map(|p| p.collect::<Vec<_>>()).collect::<Vec<_>>(),
            tf.scaled_geometry(0)
        );
        let plan = style.layers[2].property_plan([ex::style::Paint::CircleRadius]);
        let mut scan = plan.scan(&ex::Environment::at_zoom(0.));
        let state = ex::Object::from_iter([("radius".into(), Value::Number(9.))]);
        for (input, radius) in [(None, 4.), (Some(&state), 9.), (None, 4.)] {
            assert_eq!(selected[0].properties(&mut scan, input)[0].as_f64(), Some(radius));
        }
    }

    #[test]
    fn projected_rings_bound_a_polygon_unless_they_turn_over() {
        // Tile units have y down, and the CRS has y up.
        let flip = |p: &[[f64; 2]]| p.iter().map(|&[x, y]| [x, -y]).collect::<Vec<_>>();
        let square = |[l, t, r, b]: [f64; 4]| vec![[l, t], [r, t], [r, b], [l, b], [l, t]];
        let outer = square([0., 0., 8., 8.]);
        let hole = square([2., 2., 4., 4.]);
        let reversed = |p: &[[f64; 2]]| p.iter().rev().copied().collect::<Vec<_>>();
        // Whatever the direction of either ring, the outline winds around the area between them once.
        for outer in [outer.clone(), reversed(&outer)] {
            for hole in [hole.clone(), reversed(&hole)] {
                let points = [outer.clone(), hole].concat();
                let mut outline = vec![[7, 7]];
                assert!(projected_ring_outline(&points, &flip(&points), &[5, 5], |_, _| true, &mut outline));
                let area: f64 = outline[1..]
                    .iter()
                    .map(|&[i, j]| {
                        let (a, b) = (points[i as usize], points[j as usize]);
                        a[0] * b[1] - a[1] * b[0]
                    })
                    .sum();
                assert_eq!(area / 2., 64. - 4.);
                assert_eq!(outline.len(), 1 + 8);
            }
        }
        // A ring around a singularity turns over, and an edge can jump. Neither leaves edges behind.
        let mut outline = vec![[7, 7]];
        assert!(!projected_ring_outline(&outer, &outer, &[5], |_, _| true, &mut outline));
        assert!(!projected_ring_outline(&outer, &flip(&outer), &[5], |i, _| i != 2, &mut outline));
        assert_eq!(outline, [[7, 7]]);
    }

    #[test]
    fn buckets_keep_crs_points() {
        use crate::projection::test_crs::{WGS84, projected};
        use serde_json::json;
        let style = crate::style::Style::parse(json!({"layers":[{"id":"f","source":"s","type":"fill"}]}));
        let ring = |[l, t, r, b]: [i32; 4]| vec![[l, t], [r, t], [r, b], [l, b], [l, t]];
        // Small and tile-sized rings, a hole, and one that an orthographic horizon cuts.
        let features = [
            vec![ring([1900, 1500, 2300, 1900]), ring([2000, 1700, 2010, 1600])],
            vec![ring([2000, 1800, 2020, 1810])],
            vec![ring([-128, -128, 4224, 4224])],
            vec![ring([100, 1000, 2300, 3000])],
        ]
        .map(|rings| mvt::Feature {
            id: None,
            ty: GeomType::Polygon,
            properties: ex::Properties::Object(ex::Object::default().into()),
            geometry: mvt::Geometry::from_paths(rings),
        });
        let layer = mvt::Layer { name: "p".into(), extent: 4096, features: features.into() };
        let images = crate::sprite::ImageMap::default();
        for name in ["Robinson", "Orthographic", "Azimuthal Equidistant", "Transverse Mercator"] {
            let crs = projected(name, WGS84, &[]);
            let view = crate::reproject::ProjectedView::fit(&crs, [-6e6, -6e6, 6e6, 6e6], 512, 1., 0);
            let (mut tests, mut rings) = (0, 0);
            for (z, x, y) in [(0, 0, 0), (1, 1, 0), (9, 256, 200)] {
                let base = Transform::new([0., 0.], 0., 0., 512., 512., 1.);
                let warp = Rc::new(crate::reproject::Warp::new(&view).unwrap().0);
                let transform = base.reprojected(Rc::clone(&warp));
                let ctx = Ctx::new(&transform, &images);
                let tile = RenderTile { canonical: crate::tile::TileId { z, x, y }, overscaled_z: z, wrap: 0 };
                let tf = TileFeatures { tile, mask: &Mask::empty(), layer: &layer, buckets: None };
                let same = |crs: &[[f64; 2]], points: &[[f64; 2]]| {
                    assert_eq!(crs.len(), points.len());
                    let project = Ctx::tile_projector(&warp, &tile);
                    crs.iter().zip(points).filter(|(q, _)| **q != UNPROJECTED).for_each(|(q, &p)| {
                        assert_eq!(q.map(f64::to_bits), project(p).map(f64::to_bits), "{name} {tile:?} {p:?}");
                    });
                    crs.iter().filter(|q| q[0].is_finite()).count()
                };
                let mut paths = BucketPaths::default();
                for f in ctx.bucket_features(&style.layers[0], &tf, None) {
                    paths.load(&ctx, &tf, f.index);
                    if !paths.crs.is_empty() {
                        tests += same(&paths.crs, &paths.points);
                    }
                }
                let bucket = FillBucket::new(&style.layers[0], &ctx, &tf, 0.0);
                rings += bucket.polygons.iter().filter(|p| p.rings).count();
                assert!(bucket.polygons.iter().all(|p| !p.rings || !p.edge && p.triangles.get().is_none()));
                let project = Ctx::tile_projector(&warp, &tile);
                for p in bucket.polygons.iter().filter(|p| bucket.crs.len() > 0 && !p.edge) {
                    let points = &bucket.points[p.points.clone()];
                    for (q, &p) in bucket.polygon_crs(p, points.len()).zip(points) {
                        let [q, exact] = [q, project(p)].map(|p| warp.crs_to_screen(p));
                        assert!((q[0] - exact[0]).hypot(q[1] - exact[1]) < 1e-3, "{name} {tile:?} {p:?}");
                        tests += 1;
                    }
                }
                let stored: usize = bucket.polygons.iter().filter(|p| !p.edge).map(|p| p.points.len()).sum();
                assert!([0, stored].contains(&bucket.crs.len()));
            }
            assert!(tests > 100, "{name}: {tests}");
            // The Transverse Mercator series folds over itself far from its center.
            assert_eq!(rings > 0, name != "Transverse Mercator", "{name}: {rings}");
        }
    }

    #[test]
    fn packed_paths_are_shared_only_after_filtering() {
        use crate::mvt::Geometry;
        use serde_json::json;
        let style = crate::style::Style::parse(json!({"layers":[
            {"id":"first","source":"s","type":"circle","filter":["==","class","road"]},
            {"id":"second","source":"s","type":"circle","filter":["has","class"]}
        ]}));
        let transform = Transform::new([0., 0.], 0., 0., 32., 32., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let features = ["road", "park"]
            .into_iter()
            .map(|class| {
                let Value::Object(obj) = Value::from_json(&json!({"class":class})) else { unreachable!() };
                mvt::Feature {
                    id: None,
                    ty: GeomType::Point,
                    properties: ex::Properties::Object(obj),
                    // Multipoints stay packed until a filter selects them.
                    geometry: Geometry::from_paths(vec![vec![[2, 3]], vec![[4, 5]]]),
                }
            })
            .collect();
        let bytes = mvt::encode(&[mvt::Layer { name: "p".into(), extent: 4096, features }]);
        let layers = mvt::decode(&bytes, |_| true).unwrap();
        drop(bytes);
        let layer = &layers[0];
        let cached = |i: usize| {
            let Geometry::Packed(packed) = &layer.features[i].geometry else { unreachable!() };
            packed.cached().map(std::ptr::from_ref)
        };
        let tf = TileFeatures { tile: dummy_tile(), mask: &Mask::empty(), layer, buckets: None };
        assert_eq!((cached(0), cached(1)), (None, None));
        let selected = ctx.bucket_features(&style.layers[0], &tf, None);
        assert_eq!(selected.len(), 1);
        let mut paths = BucketPaths::default();
        paths.load(&ctx, &tf, selected[0].index);
        assert_eq!(paths.points, [[4., 6.], [8., 10.]]);
        assert_eq!(paths.offsets, [0, 1, 2]);
        assert_eq!((cached(0), cached(1)), (None, None));
        assert!(tf.points_in_tile(selected[0].index).eq([[4., 6.], [8., 10.]]));
        let original = cached(0).unwrap();
        paths.load(&ctx, &tf, selected[0].index);
        assert!(paths.iter().eq(tf.scaled_geometry(selected[0].index).iter().map(Vec::as_slice)));
        assert!(cached(1).is_none());
        let second = ctx.bucket_features(&style.layers[1], &tf, None);
        assert_eq!(second.len(), 2);
        assert!(cached(1).is_none());
        assert_eq!(second.iter().flat_map(|f| tf.points_in_tile(f.index)).count(), 4);
        assert_eq!(cached(0), Some(original));
        assert!(cached(1).is_some());
    }

    #[test]
    fn projected_fill_grid_checks_boundaries_between_samples() {
        use crate::projection::test_crs::{WGS84, projected};
        use crate::reproject::{ProjectedView, Warp};

        let tile = |z, x, y| RenderTile { canonical: TileId { z, x, y }, overscaled_z: z, wrap: 0 };
        // The antipode (51 E, 34 N) falls between grid lines and midpoint samples in 5/20/12.
        let aeqd = projected(
            "Azimuthal Equidistant",
            WGS84,
            &[("Longitude of natural origin", -129.), ("Latitude of natural origin", -34.)],
        );
        // The eastern horizon crosses the interior of 5/23/16 near 81 E.
        let geos = projected("Geostationary Satellite (Sweep Y)", WGS84, &[("Satellite Height", 35785863.)]);
        let robin = projected("Robinson", WGS84, &[]);
        for (crs, extent, boundary, interior) in [
            (aeqd, 20_020_000., tile(5, 20, 12), tile(5, 4, 19)),
            (geos, 5_600_000., tile(5, 23, 16), tile(5, 16, 16)),
            // Robinson's 45° joins lie at y=5893.735 and its southern reflection.
            (robin.clone(), 17_100_000., tile(14, 14552, 5893), tile(14, 14552, 5892)),
            // The tile just north of the southern join includes it only in its buffer.
            (robin, 17_100_000., tile(13, 7276, 5244), tile(13, 7276, 5243)),
        ] {
            let view = ProjectedView::fit(&crs, [-extent, -extent, extent, extent], 256, 1., 0);
            let (warp, _) = Warp::new(&view).unwrap();
            assert!(Ctx::grid_is_smooth(&warp, &interior), "{interior:?}");
            assert!(!Ctx::grid_is_smooth(&warp, &boundary), "{boundary:?}");
        }
    }

    #[test]
    fn smooth_grids_keep_a_four_by_four_view_and_evict_the_least_recent_tile() {
        let grids = SmoothGrids::default();
        let id = |i: u32| TileId { z: 15, x: i % 4, y: i / 4 };
        let nodes = vec![[0.0; 2]; (SMOOTH_GRID + 1).pow(2)];
        let build = || Some(Rc::new((nodes.clone().into(), Rc::new(Cubic::fit(&nodes)))));
        for i in 0..16 {
            grids.get(id(i), build).unwrap();
        }
        for i in 0..16 {
            grids.get(id(i), || panic!("rebuilding visible tile {i}")).unwrap();
        }
        grids.get(id(0), || unreachable!()).unwrap();
        grids.get(id(16), build).unwrap();
        grids.get(id(0), || panic!("most recent tile evicted")).unwrap();
        assert!(grids.get(id(1), || None).is_none());
    }

    #[test]
    fn tile_screen_quad_matches_exact_projection() {
        use crate::projection::test_crs::{WGS84, projected};
        use crate::reproject::{ProjectedView, Warp};

        let laea = projected(
            "Lambert Azimuthal Equal Area",
            WGS84,
            &[("Latitude of natural origin", 52.0), ("Longitude of natural origin", 10.0)],
        );
        let view = ProjectedView {
            projjson: laea,
            bbox: [220_000.0, 50_000.0, 224_000.0, 54_000.0],
            bearing: 17.0,
            width: 512,
            height: 512,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let (warp, _) = Warp::new(&view).unwrap();
        let tile = RenderTile { canonical: TileId { z: 14, x: 8803, y: 5375 }, overscaled_z: 14, wrap: 0 };
        let (smooth, quad) = Ctx::grid_smoothness(&warp, &tile);
        assert!(smooth != TileSmooth::Rough);
        let quad = quad.expect("high-zoom LAEA tile should certify a screen quadratic");
        let shifted = quad.shifted([30.0, -70.0]);
        let (a, b) = (quad.eval([1030.0, 7930.0]), shifted.eval([1000.0, 8000.0]));
        assert!((a[0] - b[0]).abs() + (a[1] - b[1]).abs() < 1e-9);
        let project = Ctx::tile_projector(&warp, &tile);
        for iy in 0..=16 {
            for ix in 0..=16 {
                let p = [
                    -SMOOTH_BUFFER + (EXTENT + 2.0 * SMOOTH_BUFFER) * ix as f64 / 16.0,
                    -SMOOTH_BUFFER + (EXTENT + 2.0 * SMOOTH_BUFFER) * iy as f64 / 16.0,
                ];
                let exact = warp.crs_to_screen(project(p));
                let approx = quad.eval(p);
                let err = (exact[0] - approx[0]).hypot(exact[1] - approx[1]);
                assert!(err <= 0.005, "point {p:?} err={err}");
            }
        }
    }

    #[test]
    fn a_tile_cubic_matches_the_projection() {
        use crate::projection::test_crs::{WGS84, projected};
        use crate::reproject::{ProjectedView, Warp};

        let origin = [("Latitude of natural origin", 52.0), ("Longitude of natural origin", 10.0)];
        for (method, params) in [
            ("Lambert Azimuthal Equal Area", &origin[..]),
            ("Azimuthal Equidistant", &origin[..]),
            ("Gnomonic", &origin[..]),
            ("Transverse Mercator", &origin[1..]),
            ("Mollweide", &origin[1..]),
        ] {
            let projjson = projected(method, WGS84, params);
            let p = crate::Projection::parse(&projjson).unwrap();
            let [x, y] = p.forward(13.43, 52.5);
            let view = ProjectedView {
                projjson,
                bbox: [x - 1000.0, y - 1000.0, x + 1000.0, y + 1000.0],
                bearing: 0.0,
                width: 512,
                height: 512,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            };
            let (warp, _) = Warp::new(&view).unwrap();
            let tile = RenderTile { canonical: TileId { z: 14, x: 8803, y: 5375 }, overscaled_z: 14, wrap: 0 };
            let cubic = Rc::clone(&Ctx::smooth_grid(&warp, &tile).unwrap().1);
            let tol = warp.css_pixel(14.0) * CUBIC_PX;
            assert!(cubic.error < tol, "{method}: {}", cubic.error);
            let project = Ctx::tile_projector(&warp, &tile);
            // Between the nodes of the grid as well.
            for k in 0..=50 * 50 {
                let uv = [(k % 50) as f64 / 25.0 - 1.0, (k / 50) as f64 / 25.0 - 1.0];
                let a = cubic.at(uv);
                let b = project(uv.map(|v| v * CUBIC_HALF + EXTENT / 2.0));
                assert!((a[0] - b[0]).hypot(a[1] - b[1]) < tol, "{method} at {uv:?}: {a:?} {b:?}");
            }
        }
    }

    #[test]
    fn projected_fill_checks_nearly_coincident_subdivision_vertices() {
        let points = [[1., 2.], [4., 8.], [1., 2.0_f64.next_up()], [4., 2.]];
        let project = |p: [f64; 2]| [p[0], p[1] - 2.];
        assert!(!bent_short_edge(&points, &[0, 1, 3], |_| panic!("unexpected projection")));
        assert!(!bent_short_edge(&points, &[0, 3, 0], project));
        // Only the closing edge of the second triangle is nearly collapsed.
        assert!(bent_short_edge(&points, &[0, 1, 3, 0, 3, 2], project));
    }

    #[test]
    fn smooth_globe_tile_relaxes_the_step_but_the_limb_keeps_dense_samples() {
        let view = crate::View { zoom: 5., ..crate::View::tile(0, 0, 0, 512) };
        let (warp, _) = crate::reproject::Warp::new_globe(&view, 1.);
        let transform = Transform::new([0., 0.], 5., 0., 512., 512., 1.).reprojected(Rc::new(warp));
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let tile = |x| RenderTile { canonical: TileId { z: 5, x, y: 16 }, overscaled_z: 5, wrap: 0 };
        let warp = transform.warp().unwrap();
        let (project, tol, step) =
            (Ctx::tile_projector(warp, &tile(16)), warp.css_pixel(5.) * BEND_PX, ctx.adaptive_step(&tile(16)));
        assert_eq!(step, EXTENT);
        let line = [[0., 0.], [EXTENT, 0.]];
        let dense = densify(&line, PROJECTED_SEGMENT, tol, &project);
        let adaptive = densify(&line, step, tol, &project);
        println!("z5 globe segments: {} dense, {} adaptive", dense.len() - 1, adaptive.len() - 1);
        assert!(adaptive.len() > 2 && adaptive.len() < dense.len());
        assert_eq!(ctx.adaptive_step(&tile(19)), PROJECTED_SEGMENT);
        // The globe itself is split on MapLibre GL JS's grid, whatever the bend.
        let split = |granularity| ctx.tile_to_crs(&tile(16), granularity).unwrap();
        assert_eq!(split(Granularity::Fill).2, Split::Grid { cell: 2048., unit: 1. });
        assert_eq!(split(Granularity::Line).2, Split::Grid { cell: 512., unit: 1. });
        assert_eq!(split(Granularity::Line).1, f64::INFINITY);
    }

    #[test]
    fn globe_granularity_follows_gl_js() {
        // `granularitySettingsGlobe`: fill (128, 2) and line (512, 0), halved each zoom.
        let cells = |g: Granularity| [0, 2, 5, 6, 9, 22].map(|z| g.cell(z));
        assert_eq!(cells(Granularity::Fill), [64., 256., 2048., 4096., 4096., 4096.]);
        assert_eq!(cells(Granularity::Line), [16., 64., 512., 1024., f64::INFINITY, f64::INFINITY]);
    }

    #[test]
    fn ortho_chords_keep_limb_crossings_and_skip_short_interiors() {
        use crate::projection::{Projection, test_crs::projected};
        use std::cell::Cell;

        let tile = RenderTile { canonical: TileId { z: 0, x: 0, y: 0 }, overscaled_z: 0, wrap: 0 };
        let crs = |ellipsoid| Projection::parse(&projected("Orthographic", ellipsoid, &[])).unwrap();
        let sphere = crs(r#""radius":6378137"#);
        assert!(crs(crate::projection::test_crs::WGS84).orthographic_sphere_radius().is_none());
        let radius = sphere.orthographic_sphere_radius().unwrap();
        let tol = sphere.units_per_turn() * BEND_PX / 512.0;
        let bound = OrthoChords::new(&tile, radius, sphere.center(), tol).unwrap();
        let calls = Cell::new(0);
        let project = |[x, y]: [f64; 2]| {
            calls.set(calls.get() + 1);
            sphere.forward_continuous(x / EXTENT * 360.0 - 180.0, crate::tile::mercator_lat(y / EXTENT))
        };
        let mut path = Vec::new();
        for x in [128.0, 4096.0, 8000.0] {
            let input = [[x, 4096.0], [x + 1.0, 4095.0], [x + 2.0, 4097.0]];
            path.clear();
            densify_into(
                &mut path,
                input.into_iter(),
                Split::Even(PROJECTED_SEGMENT),
                tol,
                densify::DensifyBounds { ortho: Some(&bound), ..Default::default() },
                project,
            );
            assert_eq!(path, input);
            assert_eq!(calls.get(), 0);
        }
        for x in [EXTENT * 0.25, EXTENT * 0.75] {
            let input = [[x - 1.0, 4096.0], [x + 1.0, 4096.0]];
            let expected = densify(&input, PROJECTED_SEGMENT, tol, project);
            assert!(expected.len() > input.len());
            path.clear();
            densify_into(
                &mut path,
                input.into_iter(),
                Split::Even(PROJECTED_SEGMENT),
                tol,
                densify::DensifyBounds { ortho: Some(&bound), ..Default::default() },
                project,
            );
            assert_eq!(path, expected);
        }
    }

    #[test]
    fn ortho_chords_detect_an_interior_crossing_with_matching_endpoints() {
        use crate::projection::{Projection, test_crs::projected};

        let tile = RenderTile { canonical: TileId { z: 0, x: 0, y: 0 }, overscaled_z: 0, wrap: 0 };
        for sign in [-1., 1.] {
            let proj = Projection::parse(&projected(
                "Orthographic",
                r#""radius":6378137"#,
                &[("Latitude of natural origin", 45. * sign)],
            ))
            .unwrap();
            let project = |[x, y]: [f64; 2]| {
                proj.forward_continuous(x / EXTENT * 360. - 180., crate::tile::mercator_lat(y / EXTENT))
            };
            // The latitude grazes the limb at the far meridian for +45°, and
            // at the central meridian for -45°. Both crossings lie inside one short edge.
            let x = if sign > 0. { EXTENT } else { EXTENT / 2. };
            let y = crate::tile::mercator_y(44.9995) * EXTENT;
            let input = [[x - 12., y], [x + 12., y]];
            assert_eq!(project(input[0])[0].is_finite(), project(input[1])[0].is_finite());
            assert_ne!(project(input[0])[0].is_finite(), project([x, y])[0].is_finite());
            let tol = proj.units_per_turn() * BEND_PX / 512.;
            let bound =
                OrthoChords::new(&tile, proj.orthographic_sphere_radius().unwrap(), proj.center(), tol).unwrap();
            assert!(24. * 24. < bound.max_d2);
            let expected = densify(&input, PROJECTED_SEGMENT, tol, project);
            assert!(expected.len() > input.len());
            let mut path = Vec::new();
            densify_into(
                &mut path,
                input.into_iter(),
                Split::Even(PROJECTED_SEGMENT),
                tol,
                densify::DensifyBounds { ortho: Some(&bound), ..Default::default() },
                project,
            );
            assert_eq!(path, expected);
        }
    }

    #[test]
    fn orthographic_fill_bound_preserves_midpoint_decisions() {
        use crate::projection::{Projection, test_crs::projected};

        let mut skipped = 0;
        let mut bent_edges = 0;
        for (lon, lat) in [(0., 0.), (179.99, 25.), (-90., -80.), (45., 90.)] {
            let proj = Projection::parse(&projected(
                "Orthographic",
                r#""radius":6378137"#,
                &[
                    ("Latitude of natural origin", lat),
                    ("Longitude of natural origin", lon),
                    ("False easting", 500_000.0),
                    ("False northing", -350_000.0),
                ],
            ))
            .unwrap();
            for z in [0, 2, 12, 22] {
                let n = (1_u32 << z) as f64;
                let bound = OrthoBend::new(z, proj.orthographic_sphere_radius().unwrap());
                let project = |[x, y]: [f64; 2]| {
                    let wx = ((n / 2.).floor() + x / EXTENT) / n;
                    let wy = ((n / 2.).floor() + y / EXTENT) / n;
                    proj.forward_continuous(wx * 360. - 180., crate::tile::mercator_lat(wy))
                };
                for j in -4..=20 {
                    for i in -16..=80 {
                        let a = [i as f64 * 128., j as f64 * 512.];
                        let sa = project(a);
                        if !sa[0].is_finite() {
                            continue;
                        }
                        assert!(!bound.straight(a, a, sa, sa));
                        for (dx, dy) in [(1e-5, 0.), (1., -2.), (64., 32.), (-128., 0.), (1024., 1024.)] {
                            let b = [a[0] + dx, a[1] + dy];
                            let sb = project(b);
                            if !sb[0].is_finite() {
                                continue;
                            }
                            let actual = bent(project, a, b, sa, sb, 0.0);
                            bent_edges += usize::from(actual);
                            if bound.straight(a, b, sa, sb) {
                                skipped += 1;
                                assert!(!actual, "origin {lon},{lat} z{z} {a:?} → {b:?}");
                            }
                        }
                    }
                }
            }
        }
        assert!(skipped > 0 && bent_edges > 0);
    }

    #[test]
    fn ortho_chords_match_adaptive_subdivision() {
        use crate::projection::{Projection, test_crs::projected};
        let mut path = Vec::new();
        for (lon, lat) in [(0., 0.), (179.95, 25.), (-170., -75.), (35., 90.)] {
            let proj = Projection::parse(&projected(
                "Orthographic",
                r#""radius":6378137"#,
                &[("Latitude of natural origin", lat), ("Longitude of natural origin", lon)],
            ))
            .unwrap();
            for z in [0, 2, 10] {
                let n = 1u32 << z;
                let tile = RenderTile { canonical: TileId { z, x: n / 2, y: n / 2 }, overscaled_z: z, wrap: 0 };
                let tol = proj.units_per_turn() * BEND_PX / (512. * n as f64);
                let bound =
                    OrthoChords::new(&tile, proj.orthographic_sphere_radius().unwrap(), proj.center(), tol).unwrap();
                let project = |[x, y]: [f64; 2]| {
                    let wx = (tile.canonical.x as f64 + x / EXTENT) / n as f64;
                    let wy = (tile.canonical.y as f64 + y / EXTENT) / n as f64;
                    proj.forward_continuous(wx * 360. - 180., crate::tile::mercator_lat(wy))
                };
                for j in -2..=18 {
                    let input: Vec<_> = (-128..=1152)
                        .map(|i| [i as f64 * 8., j as f64 * 512. + (i as f64 * 0.09).sin() * 100.])
                        .collect();
                    let expected = densify(&input, PROJECTED_SEGMENT, tol, project);
                    path.clear();
                    densify_into(
                        &mut path,
                        input.into_iter(),
                        Split::Even(PROJECTED_SEGMENT),
                        tol,
                        densify::DensifyBounds { ortho: Some(&bound), ..Default::default() },
                        project,
                    );
                    assert_eq!(path, expected, "{lon} {lat} z{z} row {j}");
                }
            }
        }
    }

    #[test]
    fn grid_split_leaves_broken_segments_whole() {
        let crossings = |a: [f64; 2], b: [f64; 2], cell: f64| {
            let mut out = Vec::new();
            grid_crossings(a, b, cell, 1.0, |p| out.push(p));
            out
        };
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(crossings([0.0, 0.0], [bad, 5.0], 16.0).is_empty());
            assert!(crossings([bad, 0.0], [5.0, 5.0], 16.0).is_empty());
            assert!(crossings([0.0, bad], [5.0, bad], 16.0).is_empty());
        }
        // An `i32` coordinate of a tile with a small extent, scaled to 8192.
        assert!(crossings([0.0, 0.0], [i32::MAX as f64 * 8192.0, 7.0], 16.0).is_empty());
        assert!(crossings([-1e300, 3.0], [1e300, 4.0], 16.0).is_empty());
        // Huge coordinates where `last / cell + 1.0` loses precision must terminate cleanly.
        assert!(crossings([1e18, 0.0], [1e18 + 1024.0, 0.0], 16.0).is_empty());
        // Too far out to tell one grid line from the next.
        assert!(crossings([1e20, 0.0], [1e20 + 65536.0, 0.0], 16.0).is_empty());
        // Stop before emitting a rounded point on a stationary grid line.
        assert!(crossings([0.25, -1e20], [1., -1e20 - 65536.], 16.).is_empty());
        // Non-positive or non-finite rounding units are rejected.
        for bad_unit in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let mut out = Vec::new();
            grid_crossings([0.0, 0.0], [12.0, 5.0], 4.0, bad_unit, |p| out.push(p));
            assert!(out.is_empty());
        }
        // The longest segment of GL JS's coordinates is still split.
        assert_eq!(crossings([-32768.0, 0.0], [32767.0, 0.0], 16.0).len(), 4095);
    }

    #[test]
    fn grid_split_matches_gl_js_subdivide_vertex_line() {
        // MapLibre GL JS `subdivision.test.ts`, "Line crosses several cells" (a grid of 4) and the
        // same line in negative coordinates.
        let flat = |p: [f64; 2]| p;
        assert_eq!(
            densify_grid(&[[0., 0.], [12., 5.]], 4., 1., flat),
            [[0., 0.], [4., 2.], [8., 3.], [10., 4.], [12., 5.]]
        );
        assert_eq!(
            densify_grid(&[[-1000., -1000.], [-1012., -1005.]], 4., 1., flat),
            [[-1000., -1000.], [-1004., -1002.], [-1008., -1003.], [-1010., -1004.], [-1012., -1005.]]
        );
        // Along a grid line, and inside one cell.
        assert_eq!(densify_grid(&[[0., 4.], [9., 4.]], 4., 1., flat), [[0., 4.], [4., 4.], [8., 4.], [9., 4.]]);
        assert_eq!(densify_grid(&[[1., 1.], [3., 2.]], 4., 1., flat), [[1., 1.], [3., 2.]]);
        // No grid (a line at high zoom) leaves the line as it is; the map's edge is still found.
        let line = [[0., 0.], [100., 0.]];
        assert_eq!(densify_grid(&line, f64::INFINITY, 1., flat), line);
        let edge = densify_grid(&line, f64::INFINITY, 1., |p| if p[0] > 30. { [f64::NAN; 2] } else { p });
        assert_eq!(edge.len(), 3);
        assert!((edge[1][0] - 30.).abs() < 1e-6);
    }

    #[test]
    fn mesh_refines_shared_curved_edges_but_leaves_straight_edges_alone() {
        let side = EXTENT / 2.;
        let square = [[0., 0.], [side, 0.], [side, side], [0., side]];
        let triangles = [0, 1, 2, 0, 2, 3];
        let mut flat = square.to_vec();
        let straight = subdivide(&mut flat, 0, &triangles, EXTENT, BEND_PX, 0.0, |p| p, None, &mut Vec::new(), &[]).0;
        assert_eq!(flat.len(), 4);
        assert_eq!(straight.len(), 6);
        let mut bent = square.to_vec();
        let curved = subdivide(
            &mut bent,
            0,
            &triangles,
            EXTENT,
            BEND_PX,
            0.0,
            |[x, y]| [x, y + 4. * (x / side).powi(2)],
            None,
            &mut Vec::new(),
            &[],
        )
        .0;
        assert!(curved.len() > straight.len());
        let center = [side / 2.; 2];
        assert_eq!(bent.iter().filter(|p| **p == center).count(), 1);
        assert!(curved.as_chunks::<3>().0.iter().all(|t| !t.contains(&0) || !t.contains(&2)));
    }

    #[test]
    fn fixed_step_splits_a_shared_diagonal_once_and_preserves_the_boundary() {
        let side = PROJECTED_SEGMENT;
        let mut points = vec![[0., 0.], [side, 0.], [side, side], [0., side]];
        let (triangles, intact) = subdivide(
            &mut points,
            0,
            &[0, 1, 2, 0, 2, 3],
            side,
            f64::INFINITY,
            0.,
            |_| panic!("length alone determines every split"),
            None,
            &mut Vec::new(),
            &[[0, 1], [1, 2], [2, 3], [3, 0]],
        );
        assert!(intact);
        assert_eq!(&points[4..], &[[side / 2.; 2]]);
        assert_eq!(triangles.len(), 12);
        assert!(triangles.as_chunks::<3>().0.iter().all(|t| t.contains(&4) && !(t.contains(&0) && t.contains(&2))));
    }

    #[test]
    fn bend_cache_is_local_and_only_reuses_passed_edges() {
        let mut edges = CheckedEdges::default();
        edges.reset(96);
        assert!(!edges.test(1, 2, || false));
        assert!(!edges.test(2, 1, || panic!("shared edge was retested")));
        assert!(edges.test(1, 2 + CheckedEdges::SLOTS, || true));
        assert!(edges.test(3, 4, || true));
        assert!(edges.test(4, 3, || true));
        edges.reset(96);
        assert!(edges.test(2, 1, || true));
        edges.reset(6);
        assert!(edges.0.is_empty());
    }

    #[test]
    fn cap_pruning_skips_single_boundary_contacts() {
        for (y, north) in [(0., true), (EXTENT, false)] {
            let mut points = vec![[0., y], [EXTENT, EXTENT / 2.], [0., EXTENT / 2.]];
            let tris = subdivide(
                &mut points,
                0,
                &[0, 1, 2],
                PROJECTED_SEGMENT,
                BEND_PX,
                0.0,
                |p| p,
                Some((north, !north)),
                &mut Vec::new(),
                &[],
            )
            .0;
            assert!(tris.is_empty());
            assert_eq!(points.len(), 3);
        }
    }

    #[test]
    fn pruning_preserves_polar_edges_in_draw_order() {
        let boundary = [[0., -32.], [EXTENT, -32.], [EXTENT, EXTENT + 32.], [0., EXTENT + 32.]];
        let run = |north: bool, south: bool, prune: bool| {
            let mut points = boundary.to_vec();
            let indices = subdivide(
                &mut points,
                0,
                &[0, 1, 2, 0, 2, 3],
                PROJECTED_SEGMENT,
                BEND_PX,
                0.0,
                |p| p,
                prune.then_some((north, south)),
                &mut Vec::new(),
                &[],
            )
            .0;
            let mut edges = Vec::new();
            for t in indices.as_chunks::<3>().0 {
                for i in 0..3 {
                    let (a, b) = (points[t[i] as usize], points[t[(i + 1) % 3] as usize]);
                    if (north && a[1] <= 0. && b[1] <= 0.) || (south && a[1] >= EXTENT && b[1] >= EXTENT) {
                        edges.push((a, b));
                    }
                }
            }
            (edges, points.len())
        };
        for (n, s) in [(true, false), (false, true), (true, true)] {
            let (expected, full) = run(n, s, false);
            let (actual, pruned) = run(n, s, true);
            assert!(!expected.is_empty());
            assert_eq!(actual, expected);
            assert!(pruned < full);
        }
        // A triangle touching the polar boundary at only one vertex (with none past it) is pruned.
        let mut one_touch = vec![[0., 0.], [EXTENT, EXTENT / 2.], [0., EXTENT / 2.]];
        assert!(
            subdivide(
                &mut one_touch,
                0,
                &[0, 1, 2],
                PROJECTED_SEGMENT,
                BEND_PX,
                0.0,
                |p| p,
                Some((true, false)),
                &mut Vec::new(),
                &[],
            )
            .0
            .is_empty()
        );
        // A triangle with one vertex strictly past the polar boundary can still produce a polar edge.
        let mut past = vec![[0., -64.], [EXTENT, 32.], [0., 32.]];
        assert!(
            !subdivide(
                &mut past,
                0,
                &[0, 1, 2],
                PROJECTED_SEGMENT,
                BEND_PX,
                0.0,
                |p| p,
                Some((true, false)),
                &mut Vec::new(),
                &[],
            )
            .0
            .is_empty()
        );
    }

    #[test]
    fn subdivision_keeps_indices_relative_to_each_polygon() {
        let polygon = [[0., 0.], [4., 0.], [0., 4.]];
        let mut single = polygon.to_vec();
        let expected = subdivide(&mut single, 0, &[0, 1, 2], 2., BEND_PX, 0.0, |p| p, None, &mut Vec::new(), &[]).0;
        assert!(single.len() > polygon.len());
        // The outline pass projects only this prefix, even after triangulation is refined.
        assert_eq!(&single[..polygon.len()], &polygon);

        let prefix = [[11., 10.], [10., 10.], [11., 11.]];
        let mut shared = prefix.to_vec();
        shared.extend_from_slice(&polygon);
        let actual =
            subdivide(&mut shared, prefix.len(), &[0, 1, 2], 2., BEND_PX, 0.0, |p| p, None, &mut Vec::new(), &[]).0;
        assert_eq!(actual, expected);
        assert_eq!(&shared[..prefix.len()], &prefix);
        assert_eq!(&shared[prefix.len()..], &single);
    }

    #[test]
    fn projected_s_curve_refines_even_when_the_midpoint_is_exact() {
        let line = [[-1., 0.], [1., 0.]];
        let curve = |[x, _]: [f64; 2]| [16. * x, 8. * x * (1. - x * x)];
        let points = densify(&line, 2., BEND_PX, curve);
        assert!(points.len() > 2);
        for pair in points.windows(2) {
            let [a, b] = [pair[0], pair[1]];
            for i in 1..64 {
                let t = i as f64 / 64.;
                let y = curve([a[0] + t * (b[0] - a[0]), 0.])[1];
                assert!((y - ((1. - t) * curve(a)[1] + t * curve(b)[1])).abs() <= BEND_PX);
            }
        }
        let reverse = densify(&[line[1], line[0]], 2., BEND_PX, curve);
        assert!(points.iter().eq(reverse.iter().rev()));
        assert_eq!(densify(&line, 2., BEND_PX, |[x, y]| [16. * x, y]), line);
    }

    #[test]
    fn projected_quarter_sample_finds_both_edges_of_a_visible_sliver() {
        let line = [[0., 0.], [1., 0.]];
        let visible = |p: [f64; 2]| if (0.2..=0.3).contains(&p[0]) { p } else { [f64::NAN; 2] };
        let points = densify(&line, 1., BEND_PX, visible);
        let on: Vec<_> = points.into_iter().filter(|&p| visible(p)[0].is_finite()).collect();
        assert!(on.len() >= 3);
        assert!((on.first().unwrap()[0] - 0.2).abs() < 1e-9);
        assert!((on.last().unwrap()[0] - 0.3).abs() < 1e-9);
    }

    #[test]
    fn globe_keeps_a_parallel_grazing_the_horizon() {
        let view = crate::View { zoom: 1., ..crate::View::tile(0, 0, 0, 512) };
        let (warp, _) = crate::reproject::Warp::new_globe(&view, 1.);
        // Choose a parallel visible only between longitudes -0.5 and +0.5 degrees.
        let r = warp.globe_radius_px();
        let lat = (r / (r + 768.) / 0.5_f64.to_radians().cos()).acos().to_degrees();
        let xy = |lon: f64| [0.5 + lon / 360., crate::tile::mercator_y(lat)];
        let line = [xy(-1.), xy(3.)];
        let project = |p| warp.world_to_crs(p);
        for p in [line[0], mid(line[0], line[1]), line[1]] {
            assert!(!project(p)[0].is_finite());
        }
        let points = densify(&line, 1. / 64., BEND_PX, project);
        let xs: Vec<_> = points.into_iter().map(project).map(|p| p[0]).filter(|x| x.is_finite()).collect();
        assert!(xs.first().is_some_and(|x| *x < -0.2));
        assert!(xs.last().is_some_and(|x| *x > 0.2));
    }

    #[test]
    fn projected_paths_append_without_joining_at_the_map_edge() {
        let project = |p: [f64; 2]| if p[0] > 1.0 { [f64::NAN; 2] } else { p };
        let mut out = vec![[-5.0, 0.0]];
        densify_into(&mut out, std::iter::empty(), Split::Even(2.0), 0.1, Default::default(), project);
        densify_into(
            &mut out,
            [[0.0, 0.0], [2.0, 0.0]].into_iter(),
            Split::Even(2.0),
            0.1,
            Default::default(),
            project,
        );
        assert_eq!(out, [[-5.0, 0.0], [0.0, 0.0], [1.0, 0.0], [2.0, 0.0]]);
    }

    #[test]
    fn densify_grid_bounded_visible_y_skips_hidden_hemisphere_work() {
        let calls = std::cell::Cell::new(0usize);
        let project = |p: [f64; 2]| {
            calls.set(calls.get() + 1);
            if p[1] > 400.0 { [f64::NAN; 2] } else { p }
        };
        let hidden = [[0.0, 500.0], [1000.0, 800.0], [2000.0, 600.0]];
        let out = densify_grid_bounded(&hidden, 64.0, 1.0, (0.0, 0.0), Some([f64::NEG_INFINITY, 400.0]), project);
        assert_eq!(out, hidden);
        assert_eq!(calls.get(), 0);

        let crossing = [[0.0, 100.0], [256.0, 600.0], [512.0, 700.0], [768.0, 200.0]];
        let reference = densify_grid_bounded(&crossing, 64.0, 1.0, (0.0, 0.0), None, project);
        let fast = densify_grid_bounded(&crossing, 64.0, 1.0, (0.0, 0.0), Some([f64::NEG_INFINITY, 400.0]), project);
        let visible_pts = |pts: &[[f64; 2]]| pts.iter().copied().filter(|p| p[1] <= 400.0).collect::<Vec<_>>();
        assert_eq!(visible_pts(&fast), visible_pts(&reference));
    }

    #[test]
    fn batch_matches_keep_fallbacks_in_source_order_across_words() {
        use serde_json::json;
        use std::sync::Arc;
        let style = crate::style::Style::parse(json!({"layers":[
            {"id":"wide","source":"s","type":"circle","filter":[">",["number",["get","lanes"]],1]},
            {"id":"any","source":"s","type":"circle","filter":["has","lanes"]}
        ]}));
        let selection = style.layers[0].filter_batch.as_ref().unwrap();
        let inputs = (0..67)
            .map(|i| {
                // A resolved image cannot be encoded in the batch input frame.
                let lanes = match i {
                    0 | 32 | 63 => Value::ResolvedImage(Arc::new(ex::value::ResolvedImage::new("x", true))),
                    31 | 33 | 64 | 66 => Value::Number(2.),
                    _ => Value::Number(1.),
                };
                let o = Arc::new([("lanes".into(), lanes)].into_iter().collect());
                ex::Properties::Object(o)
            })
            .collect::<Vec<_>>();
        for len in [0, 1, 31, 32, 33, 64, 67] {
            let matches = selection
                .evaluate_many(&ex::Environment::at_zoom(0.), &inputs[..len], |p| (p, ex::GeometryType::Point));
            assert_eq!(
                matches.features_for(selection),
                [31, 33, 64, 66].into_iter().filter(|&i| i < len).collect::<Vec<_>>()
            );
            assert_eq!(
                matches.features_for(style.layers[1].filter_batch.as_ref().unwrap()),
                (0..len).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn filtered_fills_borrow_rows_only_when_paint_and_order_allow_it() {
        use bucket::GeometrySelection;
        use serde_json::json;
        let style = crate::style::Style::parse(json!({"layers":[
            {"id":"plain","source":"s","type":"fill","filter":["has","order"]},
            {"id":"sorted","source":"s","type":"fill","filter":["has","order"],
             "layout":{"fill-sort-key":["get","order"]}}
        ]}));
        let groups = bucket_inputs(&style.layers);
        let images = crate::sprite::ImageMap::default();
        let transform = Transform::new([0., 0.], 0., 0., 32., 32., 1.);
        let features = [json!({}), json!({"order":2}), json!({"order":1})].map(|props| {
            let Value::Object(o) = Value::from_json(&props) else { unreachable!() };
            mvt::Feature {
                id: None,
                ty: GeomType::Polygon,
                properties: ex::Properties::Object(o),
                geometry: mvt::Geometry::from_paths(vec![vec![[0, 0], [1, 0], [1, 1], [0, 0]]]),
            }
        });
        let layer = mvt::Layer { name: "land".into(), extent: 4096, features: features.into_iter().collect() };
        let tf = TileFeatures { tile: dummy_tile(), mask: &Mask::empty(), layer: &layer, buckets: None };
        for query in [false, true] {
            let ctx = Ctx::new(&transform, &images).with_bucket_inputs(&groups, query);
            for (i, layer) in style.layers.iter().enumerate() {
                let rows = ctx.geometry_selection(layer, &tf, "fill-sort-key");
                assert_eq!(matches!(rows, GeometrySelection::Matched(_)), !query && i == 0);
                let order = if i == 0 { [1, 2] } else { [2, 1] };
                assert_eq!([rows.index(0), rows.index(1)], order);
                let kept = rows.finish(&ctx, layer, &tf, Some(0));
                assert_eq!(kept.len(), if query { 2 } else { 1 });
                assert_eq!(kept[0].index, order[0]);
            }
        }
    }

    #[test]
    fn shared_classes_keep_each_features_sort_key_geometry_and_id() {
        use serde_json::json;
        let style = crate::style::Style::parse(json!({"layers":[
            {"id":"roads","source":"s","type":"circle","layout":{"circle-sort-key":["get","order"]},
             "filter":["all",["==",["get","class"],"road"],[">",["number",["get","lanes"]],1]]},
            {"id":"selected","source":"s","type":"circle","filter":["has","class"]},
            {"id":"one","source":"s","type":"circle","filter":["==",["id"],1]}
        ]}));
        let transform = Transform::new([0., 0.], 0., 0., 32., 32., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let layer = mvt::Layer {
            name: "points".into(),
            extent: 4096,
            features: [json!(2), json!(2), json!(1), json!("bad"), json!("bad")]
                .into_iter()
                .enumerate()
                .map(|(i, lanes)| {
                    let Value::Object(o) = Value::from_json(&json!({"class":"road", "lanes":lanes,"order":10-i}))
                    else {
                        unreachable!()
                    };
                    mvt::Feature {
                        id: Some(mvt::FeatureId::Number(i as f64)),
                        ty: GeomType::Point,
                        properties: ex::Properties::Object(o),
                        geometry: crate::mvt::Geometry::from_paths(vec![vec![[i as i32, 0]]]),
                    }
                })
                .collect(),
        };
        let tf = TileFeatures { tile: dummy_tile(), mask: &Mask::empty(), layer: &layer, buckets: None };
        let first = ctx.bucket_features(&style.layers[0], &tf, Some("circle-sort-key"));
        assert_eq!(first.iter().map(|f| f.index).collect::<Vec<_>>(), [1, 0]);
        assert!(tf.points_in_tile(first[0].index).eq([[2., 0.]]));
        // A failed number guard in the first filter must not suppress the second filter.
        assert_eq!(ctx.bucket_features(&style.layers[1], &tf, None).len(), 5);
        let by_id = ctx.bucket_features(&style.layers[2], &tf, None);
        assert_eq!(by_id.len(), 1);
        assert_eq!(by_id[0].index, 1);
        assert_eq!(ctx.filter_matches.borrow().len(), 1);
    }

    #[test]
    fn source_matches_are_lazy_and_scoped_to_one_tile_layer() {
        use serde_json::json;
        let doc = json!({
            "version":8, "ml2drender:source-filters":{"s":["==",["id"],1],"other":false},
            "sources":{"s":{"type":"vector","tiles":["t"]},"other":{"type":"vector","tiles":["u"]}},
            "layers":[
                {"id":"a","source":"s","source-layer":"a","type":"circle"},
                {"id":"again","source":"s","source-layer":"a","type":"circle","filter":["has","x"]},
                {"id":"b","source":"s","source-layer":"b","type":"circle"},
                {"id":"other","source":"other","source-layer":"a","type":"circle"}
            ]
        });
        let compiled = crate::CompiledStyle::compile(&doc.to_string()).unwrap();
        let layers = &compiled.style.layers;
        let transform = Transform::new([0., 0.], 0., 0., 32., 32., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let points = |name: &str, ids: [i32; 2]| mvt::Layer {
            name: name.into(),
            extent: 4096,
            features: ids
                .into_iter()
                .enumerate()
                .map(|(i, id)| {
                    let Value::Object(o) = Value::from_json(&json!({"x": i})) else { unreachable!() };
                    mvt::Feature {
                        id: Some(mvt::FeatureId::Number(id as f64)),
                        ty: GeomType::Point,
                        properties: ex::Properties::Object(o),
                        geometry: mvt::Geometry::from_paths(vec![vec![[10 * i as i32, 0]]]),
                    }
                })
                .collect(),
        };
        let a = points("a", [2, 1]);
        let b = points("b", [1, 2]);
        let tf = TileFeatures { tile: dummy_tile(), mask: &Mask::empty(), layer: &a, buckets: None };
        assert!(ctx.bucket_features_in_bounds(&layers[0], &tf, None, Some([0, 0, 2, 2])).is_empty());
        assert_eq!(ctx.source_matches.borrow().values().next().unwrap(), &[Some(false), None]);
        let indices = |i: usize, tile: &TileFeatures| {
            ctx.bucket_features(&layers[i], tile, None).iter().map(|f| f.index).collect::<Vec<_>>()
        };
        assert_eq!(indices(1, &tf), [1]);
        assert_eq!(ctx.source_matches.borrow().len(), 1);
        assert!(indices(3, &tf).is_empty());
        assert_eq!(indices(2, &TileFeatures { layer: &b, ..tf }), [0]);
        assert_eq!(ctx.source_matches.borrow().len(), 3);
    }

    #[test]
    fn shared_filters_match_individual_evaluation() {
        use ex::{Properties, TagTable};
        use serde_json::json;

        let filters = json!([
            ["==", ["get", "kind"], 0],
            ["==", "kind", "0"],
            ["==", true, ["get", "kind"]],
            ["==", "kind", null],
            ["all", ["==", ["get", "kind"], 0], ["has", "rank"]],
            ["any", ["==", "kind", "0"], ["has", "rank"]],
            ["==", ["get", "kind"], "A", ["collator", {"case-sensitive": false}]],
            ["==", ["get", "kind", ["get", "nested"]], 0]
        ]);
        let layers: Vec<_> = filters
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .map(|(i, f)| {
                json!({
                    "id": i.to_string(), "type": "circle", "source": "points", "filter": f,
                    "layout": {"circle-sort-key": ["get", "rank"]}
                })
            })
            .collect();
        let mut style = crate::style::Style::parse(json!({"version": 8, "layers": layers}));
        let transform = Transform::new([0.0, 0.0], 0.0, 0.0, 32.0, 32.0, 1.0);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let mut properties: Vec<_> = [
            json!({"kind": -0.0, "rank": 2}),
            json!({"kind": 0, "rank": 1}),
            json!({"kind": "0"}),
            json!({"kind": true}),
            json!({"kind": null}),
            json!({"nested": {"kind": 0}}),
            json!({"kind": "a"}),
        ]
        .iter()
        .map(|j| {
            let Value::Object(o) = Value::from_json(j) else { unreachable!() };
            Properties::Object(o)
        })
        .collect();
        // Duplicate MVT keys use the last valid tag, even if followed by a bad value index.
        properties.push(Properties::tags(
            std::sync::Arc::new(TagTable::new(
                vec!["kind".into()],
                vec![Value::Bool(true), Value::Number(0.)],
                vec![0, 0, 0, 1, 0, 2],
            )),
            0..6,
        ));
        properties.push(Properties::Object(std::sync::Arc::new(
            [("kind".into(), Value::Number(f64::NAN))].into_iter().collect(),
        )));
        let points = mvt::Layer {
            name: "p".into(),
            extent: 4096,
            features: properties
                .into_iter()
                .map(|properties| mvt::Feature {
                    id: None,
                    properties,
                    ty: GeomType::Point,
                    geometry: crate::mvt::Geometry::from_paths(vec![vec![[1, 2]]]),
                })
                .collect(),
        };
        let tf = TileFeatures { tile: dummy_tile(), mask: &Mask::empty(), layer: &points, buckets: None };
        for (i, layer) in style.layers.iter_mut().enumerate() {
            assert!(layer.filter().is_some(), "filter {i}");
            let indices = |layer: &Layer| {
                ctx.bucket_features(layer, &tf, Some("circle-sort-key")).iter().map(|f| f.index).collect::<Vec<_>>()
            };
            let matched = indices(layer);
            layer.filter_batch = None;
            assert_eq!(matched, indices(layer), "filter {i}");
            if i == 4 {
                assert_eq!(matched, [1, 0]);
            }
        }
        assert_eq!(ctx.filter_matches.borrow().len(), 1);
    }

    #[test]
    fn masks_share_coverage_without_reusing_parent_only_or_wrapped_masks() {
        let transform = Transform::new([0.0, 0.0], 0.0, 0.0, 32.0, 32.0, 1.0);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let parent = RenderTile { overscaled_z: 0, wrap: 0, canonical: TileId { z: 0, x: 0, y: 0 } };
        let child = RenderTile { overscaled_z: 1, wrap: 0, canonical: TileId { z: 1, x: 1, y: 1 } };
        let parent_only = ctx.masks(&[parent], 32, 32);
        let family = ctx.masks(&[parent, child], 32, 32);
        assert!(Rc::ptr_eq(&family, &ctx.masks(&[parent, child], 32, 32)));
        assert!(parent_only[0].get(24, 24));
        assert!(!family[0].get(24, 24));
        assert!(family[1].get(24, 24));
        assert!(family[0].get(8, 8));
        assert!(!family[1].get(8, 8));

        let reversed = ctx.masks(&[child, parent], 32, 32);
        for y in 0..32 {
            for x in 0..32 {
                assert_eq!(reversed[0].get(x, y), family[1].get(x, y));
                assert_eq!(reversed[1].get(x, y), family[0].get(x, y));
            }
        }
        let wrapped = ctx.masks(&[parent, RenderTile { wrap: 1, ..child }], 32, 32);
        assert!(wrapped[0].get(24, 24));
        assert!(!wrapped[1].get(24, 24));
        let larger = ctx.masks(&[parent, child], 64, 32);
        assert!(!larger[0].get(63, 24));
        assert!(larger[1].get(63, 24));
        assert!(!Rc::ptr_eq(&family, &larger));
    }

    #[test]
    fn mask_cache_distinguishes_tile_order_and_clip() {
        let transform = Transform::new([0., 0.], 1., 0., 32., 32., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let left = RenderTile { overscaled_z: 1, wrap: 0, canonical: TileId { z: 1, x: 0, y: 0 } };
        let right = RenderTile { overscaled_z: 2, canonical: TileId { x: 1, ..left.canonical }, ..left };
        let tiles = [left, right];
        let clip = [0, 0, 16, 16];
        let visible = ctx.tiles_inside(&tiles, 32, 32, clip);
        assert_eq!(*visible, [true, false]);
        assert!(Rc::ptr_eq(&visible, &ctx.tiles_inside(&tiles, 32, 32, clip)));
        assert_eq!(*ctx.tiles_inside(&tiles, 32, 32, [16, 0, 32, 16]), [false, true]);
        assert_eq!(*ctx.tiles_inside(&[right, left], 32, 32, clip), [false, true]);
        assert!(ctx.masks(&[], 32, 32).is_empty());
        assert!(ctx.raster_masks(&tiles.map(|t| (t, t.canonical)), 32, 32).is_none());
    }

    #[test]
    fn new_render_context_reprojects_the_same_tile_set() {
        let images = crate::sprite::ImageMap::default();
        let tile = RenderTile { overscaled_z: 1, wrap: 0, canonical: TileId { z: 1, x: 1, y: 1 } };
        let first = Transform::new([0.0, 0.0], 0.0, 0.0, 32.0, 32.0, 1.0);
        let second = Transform::new([30.0, 0.0], 0.0, 0.0, 32.0, 32.0, 1.0);
        let a = Ctx::new(&first, &images).masks(&[tile], 32, 32);
        let b = Ctx::new(&second, &images).masks(&[tile], 32, 32);
        assert!(!a[0].get(8, 24));
        assert!(b[0].get(8, 24));
    }

    #[test]
    fn circle_sort_key_orders_overlapping_points_across_tiles() {
        use crate::{Renderer, View};
        use serde_json::json;

        // Longitude zero is a tile boundary. Both rows use the same two tiles but need opposite draw orders.
        let point = |lng: f64, lat: f64, color: &str, rank: i32| {
            json!({
                "type":"Feature", "properties":{"color":color,"rank":rank},
                "geometry":{"type":"Point","coordinates":[lng,lat]}
            })
        };
        let mut style = json!({
            "version":8,
            "sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":[
                point(-0.5, 14., "red", 3), point(0.5, 14., "blue", 2),
                point(-0.5, 6., "red", 0), point(0.5, 6., "blue", 1)
            ]}}},
            "layers":[{"id":"points","source":"s","type":"circle",
                "layout":{"circle-sort-key":["get","rank"]},
                "paint":{"circle-radius":12,"circle-color":["get","color"]}}]
        });
        let view = View { center: [0., 10.], zoom: 2., tiled: false, ..View::tile(0, 0, 0, 128) };
        let render = |style: &serde_json::Value| Renderer::new(&style.to_string(), view).unwrap().render().unwrap();
        let pixels = render(&style);
        let center = |y: usize| &pixels[(128 * y + 64) * 4..][..4];
        assert_eq!(center(41), [255, 0, 0, 255]);
        assert_eq!(center(87), [0, 0, 255, 255]);

        // Equal keys preserve the original tile and feature order.
        for feature in style["sources"]["s"]["data"]["features"].as_array_mut().unwrap() {
            feature["properties"]["rank"] = json!(1);
        }
        let tied = render(&style);
        style["layers"][0]["layout"] = json!({});
        assert!(tied == render(&style));
    }

    #[test]
    fn shared_circle_paint_tracks_zoom_and_per_feature_opacity() {
        use crate::{Renderer, View};
        let mut style = serde_json::json!({
            "version":8,
            "sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":[
                {"type":"Feature","properties":{"r":4,"a":0.25},"geometry":{"type":"Point","coordinates":[-8,0]}},
                {"type":"Feature","properties":{"r":7,"a":0.75},"geometry":{"type":"Point","coordinates":[8,0]}}
            ]}}},
            "layers":[{"id":"c","source":"s","type":"circle","paint":{
                "circle-radius":["get","r"], "circle-opacity":["get","a"], "circle-color":"#0088ff",
                "circle-stroke-width":["interpolate",["linear"],["zoom"],2,1,3,5],
                "circle-stroke-color":"#ee8800", "circle-stroke-opacity":0.6
            }}]
        });
        let view = |zoom| View { center: [0., 0.], zoom, tiled: false, ..View::tile(0, 0, 0, 256) };
        let mut shared = Renderer::new(&style.to_string(), view(2.)).unwrap();
        let paint = &mut style["layers"][0]["paint"];
        paint["circle-stroke-opacity"] = serde_json::json!(["case", ["has", "r"], 0.6, 0.]);
        paint["circle-stroke-width"][4] = serde_json::json!(["case", ["has", "r"], 1, 0]);
        for z in [2., 2.75, 2.25, 2.] {
            let mut reference = Renderer::new(&style.to_string(), view(z)).unwrap();
            assert!(
                !reference.style.layers[0]
                    .paint(crate::expression::style::Paint::CircleStrokeWidth)
                    .is_feature_constant()
            );
            shared.set_view(view(z));
            let actual = shared.render().unwrap();
            assert!(actual.iter().any(|&v| v != 0));
            assert!(actual == reference.render().unwrap(), "zoom {z}");
        }
    }

    #[test]
    fn shared_fill_paint_tracks_zoom_and_matches_per_feature_evaluation() {
        use crate::{Renderer, View};
        // The polygon crosses tile boundaries. Its hole and the second polygon both
        // exercise the separate outline pass after reusing the vertex scratch space.
        let mut style = serde_json::json!({
            "version": 8,
            "sources": {"g": {"type": "geojson", "data": {"type": "Feature", "properties": {"alpha": 0.3},
                "geometry": {"type": "MultiPolygon", "coordinates": [
                    [[[-10,-8],[4,-8],[4,8],[-10,8],[-10,-8]], [[-6,-3],[-6,3],[-2,3],[-2,-3],[-6,-3]]],
                    [[[6,-5],[10,1],[6,5],[6,-5]]]
                ]}}}},
            "layers": [{"id": "f", "source": "g", "type": "fill",
                "paint": {"fill-color": "#0088ff", "fill-outline-color": "#f36307",
                    "fill-opacity": ["interpolate", ["linear"], ["zoom"], 2, 0.3, 3, 0.8]}}]
        });
        let view = |zoom| View { center: [0.0, 0.0], zoom, bearing: 17.0, tiled: false, ..View::tile(0, 0, 0, 256) };
        let mut shared = Renderer::new(&style.to_string(), view(2.0)).unwrap();
        assert!(shared.style.layers[0].paint(crate::expression::style::Paint::FillOpacity).is_feature_constant());
        style["layers"][0]["paint"]["fill-opacity"][4] = serde_json::json!(["number", ["get", "alpha"]]);
        let dynamic = style.to_string();
        let mut previous = None;
        for zoom in [2.0, 2.75, 2.25, 2.0] {
            let mut reference = Renderer::new(&dynamic, view(zoom)).unwrap();
            assert!(
                !reference.style.layers[0].paint(crate::expression::style::Paint::FillOpacity).is_feature_constant()
            );
            shared.set_view(view(zoom));
            let rgba = shared.render().unwrap();
            assert!(rgba.iter().any(|&v| v != 0));
            assert!(rgba == reference.render().unwrap(), "zoom {zoom}");
            assert!(previous.as_ref() != Some(&rgba));
            previous = Some(rgba);
        }
    }

    #[test]
    fn shared_mercator_outlines_match_individually_projected_rings() {
        use crate::{Renderer, View};
        // Shared paint can retain the visible ring positions. A feature query
        // keeps the per-feature draw order and projects the outlines separately.
        let features: Vec<_> = (0..300)
            .map(|i| {
                let x = (i % 20) * 16 - 156;
                let y = (i / 20) * 8 - 60;
                serde_json::json!({"type": "Feature", "properties": {}, "geometry": {
                    "type": "Polygon", "coordinates": [
                        [[x,y],[x+9,y],[x+9,y+6],[x,y+6],[x,y]],
                        [[x+2,y+2],[x+2,y+4],[x+6,y+4],[x+6,y+2],[x+2,y+2]]
                    ]
                }})
            })
            .collect();
        let style = serde_json::json!({
            "version": 8,
            "sources": {"g": {"type": "geojson", "data": {"type": "FeatureCollection", "features": features}}},
            "layers": [{"id": "f", "source": "g", "type": "fill", "paint": {
                "fill-color": "#3476af", "fill-opacity": 0.6, "fill-outline-color": "#261713", "fill-translate": [3, -2]
            }}]
        })
        .to_string();
        for bearing in [0., 27.] {
            let view = View { bearing, tiled: false, ..View::tile(0, 0, 0, 512) };
            let mut shared = Renderer::new(&style, view).unwrap();
            let mut reference = Renderer::new(&style, view).unwrap();
            reference.enable_feature_queries();
            let pixels = shared.render().unwrap();
            assert!(pixels.iter().any(|&v| v != 0));
            assert!(pixels == reference.render().unwrap(), "bearing {bearing}");
        }
    }

    #[test]
    fn circle_early_cull_matches_full_scan_and_queries() {
        use crate::{Renderer, View};
        let mut features = Vec::new();
        for i in 0..400 {
            let lng = -0.02 + (i % 20) as f64 * 0.002;
            let lat = 51.48 + (i / 20) as f64 * 0.002;
            features.push(serde_json::json!({
                "type": "Feature",
                "id": i + 1,
                "properties": {"c": if i % 2 == 0 { "#e63946" } else { "#1d3557" }, "k": (i * 7) % 13, "z": 0.0},
                "geometry": {"type": "Point", "coordinates": [lng, lat]}
            }));
        }
        features.push(serde_json::json!({
            "type": "Feature",
            "id": 901,
            "properties": {"c": "#2a9d8f", "k": 1, "z": 0.0},
            "geometry": {"type": "MultiPoint", "coordinates": [[-0.015, 51.49], [0.0, 51.5], [0.015, 51.51]]}
        }));
        features.push(serde_json::json!({
            "type": "Feature",
            "id": 902,
            "properties": {"c": "#f4a261", "k": 2, "z": 0.0},
            "geometry": {"type": "LineString", "coordinates": [[-0.01, 51.495], [0.0, 51.5], [0.01, 51.505]]}
        }));
        let fc = serde_json::json!({"type": "FeatureCollection", "features": features});
        let make_style = |radius: serde_json::Value, translate: [f64; 2], anchor: &str| {
            serde_json::json!({
                "version": 8,
                "sources": {"g": {"type": "geojson", "data": fc}},
                "layers": [{
                    "id": "pts",
                    "type": "circle",
                    "source": "g",
                    "layout": {"circle-sort-key": ["get", "k"]},
                    "paint": {
                        "circle-radius": radius,
                        "circle-stroke-width": 1.5,
                        "circle-color": ["get", "c"],
                        "circle-opacity": 0.7,
                        "circle-stroke-color": "#111111",
                        "circle-translate": translate,
                        "circle-translate-anchor": anchor
                    }
                }]
            })
            .to_string()
        };
        let cases = [
            (
                View {
                    center: [0.0, 51.5],
                    zoom: 14.95,
                    bearing: 0.0,
                    width: 16,
                    height: 128,
                    pixel_ratio: 1.0,
                    margin: 0,
                    tiled: false,
                },
                [0.0, 0.0],
                "map",
            ),
            (
                View {
                    center: [0.0, 51.5],
                    zoom: 14.95,
                    bearing: 37.0,
                    width: 48,
                    height: 96,
                    pixel_ratio: 2.0,
                    margin: 0,
                    tiled: false,
                },
                [18.0, -14.0],
                "map",
            ),
            (
                View {
                    center: [0.0, 51.5],
                    zoom: 14.95,
                    bearing: -52.0,
                    width: 48,
                    height: 96,
                    pixel_ratio: 2.0,
                    margin: 0,
                    tiled: false,
                },
                [-15.0, 12.0],
                "viewport",
            ),
            (
                View {
                    center: [0.0, 51.5],
                    zoom: 12.0,
                    bearing: 0.0,
                    width: 256,
                    height: 256,
                    pixel_ratio: 1.0,
                    margin: 0,
                    tiled: false,
                },
                [0.0, 0.0],
                "map",
            ),
        ];
        for (i, (view, tr, anchor)) in cases.into_iter().enumerate() {
            let culled_style = make_style(serde_json::json!(4.0), tr, anchor);
            let full_style = make_style(serde_json::json!(["+", 4.0, ["get", "z"]]), tr, anchor);
            let mut culled = Renderer::new(&culled_style, view).unwrap();
            let mut full = Renderer::new(&full_style, view).unwrap();
            culled.enable_feature_queries();
            full.enable_feature_queries();
            let rgba_c = culled.render().unwrap();
            let rgba_f = full.render().unwrap();
            assert!(rgba_c.iter().any(|&b| b != 0), "case {i} should draw visible circles");
            assert_eq!(rgba_c, rgba_f, "case {i} RGBA mismatch");
            let req = serde_json::json!({"bounds": [0.0, 0.0, view.width as f64, view.height as f64]}).to_string();
            let hits_c = culled.take_feature_index().unwrap().query_json(&req).unwrap();
            let hits_f = full.take_feature_index().unwrap().query_json(&req).unwrap();
            assert_eq!(hits_c, hits_f, "case {i} query mismatch");
        }
    }

    #[test]
    fn fill_and_line_early_cull_match_unclipped_draws_and_queries() {
        use crate::{Renderer, View};
        let mut features = Vec::new();
        for i in 0..48 {
            let lng = -0.012 + (i % 8) as f64 * 0.0035;
            let lat = 51.492 + (i / 8) as f64 * 0.0025;
            features.push(serde_json::json!({
                "type": "Feature",
                "id": i + 1,
                "properties": { "cat": i % 3, "w": 1.5 + (i % 4) as f64 * 1.5 },
                "geometry": {
                    "type": "Polygon",
                    "coordinates": [[
                        [lng, lat],
                        [lng + 0.0018, lat],
                        [lng + 0.0018, lat + 0.0012],
                        [lng, lat + 0.0012],
                        [lng, lat]
                    ]]
                }
            }));
            features.push(serde_json::json!({
                "type": "Feature",
                "id": 100 + i,
                "properties": { "cat": i % 3, "w": 1.5 + (i % 4) as f64 * 1.5 },
                "geometry": {
                    "type": "LineString",
                    "coordinates": [
                        [lng - 0.0005, lat + 0.0003],
                        [lng + 0.0010, lat + 0.0016],
                        [lng + 0.0022, lat + 0.0002]
                    ]
                }
            }));
        }
        let style = serde_json::json!({
            "version": 8,
            "sources": { "s": { "type": "geojson", "data": { "type": "FeatureCollection", "features": features } } },
            "layers": [
                { "id": "bg", "type": "background", "paint": { "background-color": "#f8fafc" } },
                {
                    "id": "fills", "type": "fill", "source": "s",
                    "filter": ["==", ["geometry-type"], "Polygon"],
                    "paint": {
                        "fill-color": ["match", ["get", "cat"], 0, "#3182ce", 1, "#38a169", "#d69e2e"],
                        "fill-opacity": 0.75,
                        "fill-outline-color": "#1a202c",
                        "fill-translate": [3, -2]
                    }
                },
                {
                    "id": "thin-lines", "type": "line", "source": "s",
                    "filter": ["==", ["geometry-type"], "LineString"],
                    "paint": { "line-color": "#4a5568", "line-width": 1.2, "line-translate": [-2, 2] }
                },
                {
                    "id": "wide-lines", "type": "line", "source": "s",
                    "filter": ["==", ["geometry-type"], "LineString"],
                    "layout": { "line-join": "miter", "line-cap": "square" },
                    "paint": {
                        "line-color": ["match", ["get", "cat"], 0, "#e53e3e", 1, "#805ad5", "#dd6b20"],
                        "line-width": ["get", "w"],
                        "line-offset": 2.0,
                        "line-blur": 0.8,
                        "line-dasharray": [2, 1]
                    }
                }
            ]
        })
        .to_string();

        for (bearing, dpr) in [(0.0, 1.0), (33.0, 2.0)] {
            let view = View {
                center: [0.0, 51.5],
                zoom: 15.2,
                bearing,
                width: 96,
                height: 96,
                pixel_ratio: dpr,
                margin: 0,
                tiled: false,
            };
            let mut r = Renderer::new(&style, view).unwrap();
            r.enable_feature_queries();
            let px_cull = r.render().unwrap();
            let idx_cull = r.take_feature_index().unwrap();

            let wide_view = View { width: 288, height: 288, ..view };
            let mut rw = Renderer::new(&style, wide_view).unwrap();
            let px_wide = rw.render().unwrap();
            let w_px = (view.width as f64 * dpr) as usize;
            let h_px = (view.height as f64 * dpr) as usize;
            let ww_px = (wide_view.width as f64 * dpr) as usize;
            let ox = (ww_px - w_px) / 2;
            let oy = (ww_px - h_px) / 2;
            let mut cropped = Vec::with_capacity(w_px * h_px * 4);
            for y in 0..h_px {
                let start = ((oy + y) * ww_px + ox) * 4;
                cropped.extend_from_slice(&px_wide[start..start + w_px * 4]);
            }
            assert_eq!(px_cull, cropped, "fill/line cull mismatch bearing={bearing} dpr={dpr}");
            let hits = idx_cull
                .query_json(&serde_json::json!({"bounds": [0, 0, view.width, view.height]}).to_string())
                .unwrap();
            assert!(!hits.is_empty());
        }
    }
}
