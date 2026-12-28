//! Layer drawing: background, fill, line, circle, emulating MapLibre's buckets and shaders.

pub(crate) mod atmosphere;
mod background;
mod circle;
mod coordinates;
pub mod dem;
mod densify;
mod direct;
mod fill;
pub mod heatmap;
#[cfg(any(all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"), target_arch = "x86_64"))]
mod kernel;
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
mod libm4;
mod line;
mod line_segment;
mod pattern;
pub mod raster;
pub mod raster_layer;
mod rounded;
#[cfg(any(
    all(target_arch = "wasm32", target_feature = "simd128"),
    target_arch = "x86_64",
    all(target_endian = "little", target_arch = "aarch64", target_feature = "neon")
))]
mod simd;
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(crate) mod x4;

use crate::expression::{self as ex, CanonicalTileId, Value};
use crate::hash::HashMap;
use crate::mvt::{self, GeomType};
use crate::style::{Layer, PropertyValue};
use crate::tile::{RenderTile, Transform};
pub use background::{Pass, background_clear, draw_background};
pub use circle::draw_circle;
use circle::query_circle;
pub(crate) use circle::{CircleGrid, circle_triangles};
use coordinates::CrsOffsets;
#[cfg(test)]
pub use densify::densify_grid;
pub(crate) use densify::{BEND_PX, Cubic, EDGE_STEPS, SmoothGrids, densify_grid_bounded, grid_crossings};
use densify::{
    CUBIC_HALF, CUBIC_PX, OrthoChords, PROJECTED_SEGMENT, PathSink, SMOOTH_BUFFER, SMOOTH_GRID, SmoothGrid,
    UNPROJECTED, densify_into, projected_step,
};
#[cfg(test)]
use densify::{CheckedEdges, OrthoBend, mid, subdivide};
pub use densify::{Granularity, Split, densify};
pub use fill::draw_fill;
use fill::query_fill;
#[cfg(test)]
use fill::{
    FillBucket, FillPolygon, bent_short_edge, clip_globe_rings, convex_ring_outline, projected_ring_outline,
    triangle_outline,
};
use raster::{Mask, Rgba, Target};
use std::cell::RefCell;
use std::rc::Rc;

pub const EXTENT: f64 = 8192.0;

/// Reused across the sorted features of one line or fill bucket.
#[derive(Default)]
struct BucketPaths {
    points: Vec<[f64; 2]>,
    /// `points` in the CRS or `UNPROJECTED`. Empty where nothing or a cheap cubic projects them.
    crs: Vec<[f64; 2]>,
    offsets: Vec<u32>,
}

impl PathSink for (&mut Vec<[f64; 2]>, &mut Vec<[f64; 2]>) {
    fn add(&mut self, p: [f64; 2], crs: [f64; 2]) {
        self.0.push(p);
        self.1.push(crs);
    }
    fn project_last(&mut self, crs: [f64; 2]) {
        *self.1.last_mut().expect("a point was added") = crs;
    }
}

fn scale_point(p: &[i32; 2], scale: f64) -> [f64; 2] {
    [(p[0] as f64 * scale).round(), (p[1] as f64 * scale).round()]
}

impl BucketPaths {
    fn load(&mut self, ctx: &Ctx, tf: &TileFeatures, f: &BucketFeature) {
        self.load_with_rounding(ctx, tf, f, None, Granularity::Line);
    }

    fn load_with_rounding(
        &mut self,
        ctx: &Ctx,
        tf: &TileFeatures,
        f: &BucketFeature,
        mut rounding: Option<&mut Rounding>,
        granularity: Granularity,
    ) {
        self.points.clear();
        self.crs.clear();
        self.offsets.clear();
        self.offsets.push(0);
        let scale = EXTENT / tf.layer.extent as f64;
        let geometry = &tf.layer.features[f.index].geometry;
        let projection = ctx.tile_to_crs(&tf.tile, granularity);
        let keep_crs = ctx.transform.warp().is_some_and(|w| ctx.tile_cubic(w, &tf.tile).is_none());
        let safe_disk = projection.as_ref().map_or((0.0, 0.0), |(_, tol, split)| {
            if !tol.is_infinite() {
                return (0.0, 0.0);
            }
            let Some(warp) = ctx.transform.warp() else { return (0.0, 0.0) };
            let max_d = match *split {
                Split::Grid { cell, .. } if cell.is_finite() => cell * std::f64::consts::SQRT_2,
                _ => EXTENT * std::f64::consts::SQRT_2,
            };
            let world_d = max_d / (EXTENT * (1u64 << tf.tile.canonical.z) as f64);
            (warp.globe_safe_radius_sq(world_d), max_d * max_d)
        });
        let mut flat_max = 0.0;
        let flat_ok = projection.as_ref().is_some_and(|(_, tol, split)| {
            if let Split::Even(max) = *split
                && tol.is_finite()
                && ctx.flat_tile(&tf.tile)
            {
                flat_max = max;
                true
            } else {
                false
            }
        });
        if rounding.is_none()
            && projection.is_none()
            && let mvt::Geometry::Packed(packed) = geometry
            && packed.cached().is_none()
        {
            // The decoder rolls both buffers back on malformed geometry.
            let _ = packed
                .raw()
                .append_paths_with_transform(&mut self.points, &mut self.offsets, |p| scale_point(&p, scale));
            return;
        }
        let ortho = projection.as_ref().and_then(|(_, tol, _)| {
            let warp = ctx.transform.warp()?;
            let (radius, center) = warp.orthographic_sphere()?;
            // The bound applies to the exact projection, not a fitted polynomial.
            if ctx.tile_cubic(warp, &tf.tile).is_some() {
                return None;
            }
            OrthoChords::new(&tf.tile, radius, center, *tol)
        });
        let near = |p: [f64; 2]| {
            (-SMOOTH_BUFFER..=EXTENT + SMOOTH_BUFFER).contains(&p[0])
                && (-SMOOTH_BUFFER..=EXTENT + SMOOTH_BUFFER).contains(&p[1])
        };
        let flat_max2 = flat_max * flat_max;
        for line in geometry.iter() {
            let scaled = line.iter().map(|p| scale_point(p, scale));
            // Round the original edges before projection adds subdivision vertices.
            if let Some(r) = rounding.as_mut() {
                r.input.clear();
                r.input.extend(scaled);
                rounded::ring(&r.input, r.distance, &mut r.output);
                self.append(r.output.iter().copied(), projection.as_ref(), keep_crs, safe_disk, ortho.as_ref());
            } else if flat_ok {
                let start = self.points.len();
                let mut ok = true;
                let mut prev: Option<[f64; 2]> = None;
                for p in scaled {
                    if !near(p) || prev.is_some_and(|q| (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) > flat_max2) {
                        ok = false;
                        break;
                    }
                    prev = Some(p);
                    self.points.push(p);
                }
                if !ok {
                    self.points.truncate(start);
                    self.crs.truncate(start);
                    self.append(
                        line.iter().map(|p| scale_point(p, scale)),
                        projection.as_ref(),
                        keep_crs,
                        safe_disk,
                        ortho.as_ref(),
                    );
                }
            } else {
                self.append(scaled, projection.as_ref(), keep_crs, safe_disk, ortho.as_ref());
            }
            if keep_crs {
                self.crs.resize(self.points.len(), UNPROJECTED);
            }
            self.offsets.push(u32::try_from(self.points.len()).expect("too many bucket vertices"));
        }
    }

    fn append(
        &mut self,
        path: impl Iterator<Item = [f64; 2]>,
        projection: Option<&(impl Fn([f64; 2]) -> [f64; 2], f64, Split)>,
        keep_crs: bool,
        safe_disk: (f64, f64),
        ortho: Option<&OrthoChords>,
    ) {
        if let Some((project, tol, split)) = projection {
            if keep_crs {
                densify_into(&mut (&mut self.points, &mut self.crs), path, *split, *tol, safe_disk, ortho, project);
            } else {
                densify_into(&mut self.points, path, *split, *tol, safe_disk, ortho, project);
            }
        } else {
            self.points.extend(path);
        }
    }

    fn iter(&self) -> impl ExactSizeIterator<Item = &[[f64; 2]]> {
        self.offsets.windows(2).map(|pair| &self.points[pair[0] as usize..pair[1] as usize])
    }

    fn path(&self, i: usize) -> &[[f64; 2]] {
        &self.points[self.offsets[i] as usize..self.offsets[i + 1] as usize]
    }

    /// `path` in the CRS, with `UNPROJECTED` points, or nothing.
    fn path_crs(&self, i: usize) -> &[[f64; 2]] {
        if self.crs.is_empty() {
            return &[];
        }
        &self.crs[self.offsets[i] as usize..self.offsets[i + 1] as usize]
    }
}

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
pub(crate) type DemTiles = HashMap<String, Rc<Vec<Option<dem::DemTile>>>>;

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

// Group by target dimensions (and clip) so cache hits can borrow the ordered tile slice.
type TileCache<K, T> = RefCell<HashMap<K, HashMap<Vec<RenderTile>, Rc<Vec<T>>>>>;

pub struct Ctx<'a> {
    pub transform: &'a Transform,
    pub text_quality: TextQuality,
    /// Built symbol buckets keep the text of their labels.
    #[cfg(feature = "label-reports")]
    pub keep_label_text: bool,
    #[cfg(feature = "font-faces")]
    pub script_check: &'a (dyn Fn(&str) -> bool + Sync),
    pub images: &'a crate::sprite::ImageMap,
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
    /// Inputs required by all layers sharing each layout group's buckets.
    bucket_inputs: Option<&'a HashMap<usize, BucketInputs>>,
    queryable: bool,
    /// Lay text out in the output's character cells instead of glyphs.
    #[cfg(feature = "scene-capture")]
    pub cells: Option<&'a crate::scene::TextCells>,
    /// Active paint transitions at the current animation timestamp, if any.
    paint_transitions: Option<&'a crate::transition::PaintTransitions>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TileSmooth {
    Rough,
    Smooth,
    Flat,
}

/// Fill and line properties that drawing evaluates per feature, from the bucket's features.
const FILL_DRAW_PROPERTIES: [&str; 4] = ["fill-color", "fill-opacity", "fill-outline-color", "fill-pattern"];
const LINE_DRAW_PROPERTIES: [&str; 8] = [
    "line-opacity",
    "line-width",
    "line-gap-width",
    "line-offset",
    "line-blur",
    "line-color",
    "line-dasharray",
    "line-pattern",
];

/// Any peer can populate a shared bucket first. A fill or line can discard
/// all but its first feature only if every peer evaluates constant paint.
/// Spatial paint and layout also need the bucket to retain coordinates.
/// Count readers so editing one layer need not visit its unchanged peers.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct BucketInputs {
    members: usize,
    feature_readers: usize,
    geometry_readers: usize,
}

impl BucketInputs {
    // Spatial filters borrow the tile only during selection. Later property reads
    // still need owned geometry for every member of the shared bucket.
    fn retains_geometry(layer: &ex::style::Layer) -> bool {
        layer.needs_geometry()
            && layer
                .layout_properties()
                .values()
                .chain(layer.paint_properties().values())
                .any(ex::PropertyValue::needs_geometry)
    }

    fn reads_features(layer: &ex::style::Layer) -> bool {
        match layer.layer_type() {
            ex::style::LayerType::Fill => FILL_DRAW_PROPERTIES.iter().any(|&p| !layer.paint(p).is_feature_constant()),
            ex::style::LayerType::Line => {
                LINE_DRAW_PROPERTIES.iter().any(|&p| !layer.paint(p).is_feature_constant())
                    || !layer.layout(crate::expression::style::Layout::LineCap).is_feature_constant()
            }
            _ => false,
        }
    }

    pub(crate) fn add(&mut self, layer: &ex::style::Layer) {
        self.members += 1;
        self.feature_readers += usize::from(Self::reads_features(layer));
        self.geometry_readers += usize::from(Self::retains_geometry(layer));
    }

    pub(crate) fn remove(&mut self, layer: &ex::style::Layer) {
        self.members -= 1;
        self.feature_readers -= usize::from(Self::reads_features(layer));
        self.geometry_readers -= usize::from(Self::retains_geometry(layer));
    }

    pub(crate) fn empty(&self) -> bool {
        self.members == 0
    }

    pub(crate) fn compatible(&self, other: &Self) -> bool {
        self.per_feature() == other.per_feature() && (self.geometry_readers == 0) == (other.geometry_readers == 0)
    }

    pub(crate) fn per_feature(&self) -> bool {
        self.feature_readers != 0
    }
}

pub(crate) fn bucket_inputs(layers: &[Layer]) -> HashMap<usize, BucketInputs> {
    let mut groups: HashMap<usize, BucketInputs> = HashMap::default();
    for layer in layers {
        groups.entry(layer.bucket_id).or_default().add(layer);
    }
    groups
}

/// Certified 2D quadratic approximation of `to_screen` over `[-SMOOTH_BUFFER, EXTENT + SMOOTH_BUFFER]`,
/// verified across the 25×25 smoothness grid to within 0.005 device pixels.
#[derive(Clone, Copy)]
pub(crate) struct TileScreenQuad {
    c0: [f64; 2],
    cu: [f64; 2],
    cv: [f64; 2],
    cuu: [f64; 2],
    cvv: [f64; 2],
    cuv: [f64; 2],
}

impl TileScreenQuad {
    /// The one that gives at `p` what this gives at `p` + `d` (tile units).
    fn shifted(&self, d: [f64; 2]) -> Self {
        let [a, b] = d.map(|d| d / (EXTENT * 0.5 + SMOOTH_BUFFER));
        let each = |f: &dyn Fn(usize) -> f64| [f(0), f(1)];
        Self {
            c0: self.eval([EXTENT * 0.5 + d[0], EXTENT * 0.5 + d[1]]),
            cu: each(&|i| self.cu[i] + 2.0 * a * self.cuu[i] + b * self.cuv[i]),
            cv: each(&|i| self.cv[i] + 2.0 * b * self.cvv[i] + a * self.cuv[i]),
            ..*self
        }
    }

    #[inline(always)]
    pub(crate) fn eval(&self, p: [f64; 2]) -> [f64; 2] {
        const HALF: f64 = EXTENT * 0.5;
        const INV_SPAN: f64 = 1.0 / (EXTENT * 0.5 + SMOOTH_BUFFER);
        let u = (p[0] - HALF) * INV_SPAN;
        let v = (p[1] - HALF) * INV_SPAN;
        [
            self.c0[0] + u * (self.cu[0] + u * self.cuu[0] + v * self.cuv[0]) + v * (self.cv[0] + v * self.cvv[0]),
            self.c0[1] + u * (self.cu[1] + u * self.cuu[1] + v * self.cuv[1]) + v * (self.cv[1] + v * self.cvv[1]),
        ]
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum BucketKey {
    Geometry {
        layout: usize,
        crs: Option<u64>,
    },
    /// Geometry every pure globe camera builds alike while it is well inside the horizon
    /// (`Ctx::globe_bucket_fits`). Smooth tiles subdivide fills less.
    Globe {
        layout: usize,
        smooth: bool,
    },
    RoundedFill {
        layout: usize,
        crs: Option<u64>,
        meters: u64,
    },
    Symbol {
        layout: usize,
        #[cfg(feature = "scene-capture")]
        cells: bool,
        wrap: i32,
        pixel_ratio: u64,
        tiled: bool,
    },
}

/// A fill or line bucket with the bounds of its vertices, in tile units: [left, top, right, bottom].
pub(crate) trait GeometryBucket: 'static {
    fn bounds(&self) -> [f64; 4];
}

fn point_bounds<'a>(points: impl Iterator<Item = &'a [f64; 2]>) -> [f64; 4] {
    points.fold([f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY], |[l, t, r, b], &[x, y]| {
        [l.min(x), t.min(y), r.max(x), b.max(y)]
    })
}

impl BucketKey {
    pub(crate) fn geometry(layer: &Layer, ctx: &Ctx) -> Self {
        Self::Geometry { layout: layer.bucket_id, crs: ctx.transform.crs_key() }
    }

    pub(crate) fn layout_group(&self) -> usize {
        match *self {
            Self::Geometry { layout, .. }
            | Self::Globe { layout, .. }
            | Self::RoundedFill { layout, .. }
            | Self::Symbol { layout, .. } => layout,
        }
    }
}

/// Camera-independent bucket data of one tile, by layout group. It lives as long as the tile's
/// data stays cached, so later renders of other views reuse it.
pub type TileBuckets = RefCell<HashMap<BucketKey, Rc<dyn std::any::Any>>>;

type SourceMatches = HashMap<(usize, RenderTile, String), Vec<Option<bool>>>;

/// A tile's features for one style layer, with its clip mask.
pub struct TileFeatures<'a> {
    pub tile: RenderTile,
    pub mask: &'a Mask,
    pub layer: &'a mvt::Layer,
    /// Where `bucket_keyed` keeps its results; `None` builds them afresh.
    pub buckets: Option<&'a TileBuckets>,
}

fn geometry_type(ty: mvt::GeomType) -> ex::GeometryType {
    match ty {
        mvt::GeomType::Unknown => ex::GeometryType::Unknown,
        mvt::GeomType::Point => ex::GeometryType::Point,
        mvt::GeomType::LineString => ex::GeometryType::LineString,
        mvt::GeomType::Polygon => ex::GeometryType::Polygon,
    }
}

// A tile row is borrowed until a later paint or query needs it.
#[derive(Clone)]
pub(crate) struct HostShape<G> {
    pub(crate) geometry: G,
    pub(crate) ty: GeomType,
    pub(crate) scale: f64,
    pub(crate) tile: CanonicalTileId,
}
pub(crate) type StoredShape = HostShape<mvt::Geometry>;
impl StoredShape {
    pub(crate) fn input(&self) -> HostShape<&mvt::Geometry> {
        HostShape { geometry: &self.geometry, ty: self.ty, scale: self.scale, tile: self.tile }
    }
}
impl HostShape<&mvt::Geometry> {
    pub(crate) fn paths(
        &self,
    ) -> impl ExactSizeIterator<Item = impl ExactSizeIterator<Item = [f64; 2]> + Clone + DoubleEndedIterator> {
        let scale = self.scale;
        self.geometry.iter().map(move |line| line.iter().map(move |p| scale_point(p, scale)))
    }
    pub(crate) fn store(&self) -> StoredShape {
        let geometry = mvt::Geometry::Ready(self.geometry.iter().map(|l| l.iter().copied()).collect());
        HostShape { geometry, ty: self.ty, scale: self.scale, tile: self.tile }
    }
}
impl ex::spatial::SpatialEvaluator for HostShape<&mvt::Geometry> {
    fn within(&self, _: usize, target: &ex::spatial::WithinTarget) -> Result<bool, ex::spatial::SpatialError> {
        Ok(target.test(Some(geometry_type(self.ty)), self.tile, || self.paths()))
    }
    fn distance(&self, _: usize, target: &ex::spatial::DistanceTarget) -> Result<f64, ex::spatial::SpatialError> {
        target.measure(Some(geometry_type(self.ty)), self.tile, self.paths())
    }
}
impl BucketFeature {
    pub(crate) fn properties<'b>(
        &self,
        scan: &'b mut ex::plan::PropertyScan,
        state: Option<&ex::Object>,
    ) -> &'b [Value] {
        if let Some(g) = &self.spatial {
            // A feature without a state entry has an explicitly empty state.
            static EMPTY: std::sync::LazyLock<ex::Object> = std::sync::LazyLock::new(ex::Object::default);
            scan.evaluate_spatial(
                &self.feature,
                Some(state.unwrap_or_else(|| &EMPTY)),
                &ex::spatial::SpatialRow::new(self.index, &g.input()),
            )
            .expect("spatial row and feature state supplied")
        } else {
            scan.evaluate_with_state(&self.feature, state).expect("spatial paint retains bucket geometry")
        }
    }
    fn property(&self, p: &PropertyValue, ctx: ex::EvalContext) -> Value {
        if let Some(g) = &self.spatial {
            p.evaluate_spatial(&ctx, &ex::spatial::SpatialRow::new(self.index, &g.input()))
        } else {
            p.evaluate(&ctx)
        }
    }
}

impl TileFeatures<'_> {
    /// Circle and heatmap layers draw each vertex once in its owning tile.
    /// Round before testing ownership, just as for the full scaled geometry.
    fn points_in_tile(&self, index: usize) -> impl Iterator<Item = [f64; 2]> {
        let scale = EXTENT / self.layer.extent as f64;
        self.layer.features[index]
            .geometry
            .points()
            .iter()
            .map(move |p| scale_point(p, scale))
            .filter(|[x, y]| (0.0..EXTENT).contains(x) && (0.0..EXTENT).contains(y))
    }

    pub(crate) fn scaled_geometry(&self, index: usize) -> Vec<Vec<[f64; 2]>> {
        let scale = EXTENT / self.layer.extent as f64;
        self.layer.features[index]
            .geometry
            .iter()
            .map(|line| line.iter().map(|p| scale_point(p, scale)).collect())
            .collect()
    }

    /// Share the result across layers and renders. Only use inputs captured by
    /// the tile and key, including the layout group and any CRS dependency.
    pub fn bucket_keyed<T: 'static>(&self, key: BucketKey, build: impl FnOnce() -> T) -> Rc<T> {
        self.cached_bucket(key).unwrap_or_else(|| self.store_bucket(key, build()))
    }

    /// The layer's geometry for this camera, if cached. `step` is the longest edge whose bend the
    /// build checks, in tile units (see `Ctx::globe_bucket_fits`).
    fn cached_geometry<T: GeometryBucket>(&self, layer: &Layer, ctx: &Ctx, step: f64, smooth: bool) -> Option<Rc<T>> {
        if ctx.shares_globe_buckets(&self.tile)
            && let Some(bucket) = self.cached_bucket::<T>(BucketKey::Globe { layout: layer.bucket_id, smooth })
            && ctx.globe_bucket_fits(&self.tile, bucket.bounds(), step)
        {
            return Some(bucket);
        }
        self.cached_bucket(BucketKey::geometry(layer, ctx))
    }

    fn store_geometry<T: GeometryBucket>(&self, layer: &Layer, ctx: &Ctx, step: f64, smooth: bool, bucket: T) -> Rc<T> {
        let shared = ctx.shares_globe_buckets(&self.tile) && ctx.globe_bucket_fits(&self.tile, bucket.bounds(), step);
        let key =
            if shared { BucketKey::Globe { layout: layer.bucket_id, smooth } } else { BucketKey::geometry(layer, ctx) };
        self.store_bucket(key, bucket)
    }

    fn cached_bucket<T: 'static>(&self, key: BucketKey) -> Option<Rc<T>> {
        let bucket = self.buckets?.borrow().get(&key)?.clone().downcast::<T>().ok()?;
        #[cfg(test)]
        crate::cache_profile::record(|c| c.hits += 1);
        Some(bucket)
    }

    fn store_bucket<T: 'static>(&self, key: BucketKey, value: T) -> Rc<T> {
        let b = Rc::new(value);
        let Some(cache) = self.buckets else {
            #[cfg(test)]
            crate::cache_profile::record(|c| c.uncached += 1);
            return b;
        };
        #[cfg(test)]
        crate::cache_profile::record(|c| c.builds += 1);
        cache.borrow_mut().insert(key, b.clone());
        b
    }
}

/// The rotations (sin, cos) of `Transform::local_frame` on a grid over a tile, interpolated in
/// between: they vary slowly, and each costs two extra projections.
pub struct RotationGrid(Vec<(f64, f64)>);

impl RotationGrid {
    const N: usize = 8;

    /// At tile point `p` (tile units).
    pub fn at(&self, p: [f64; 2]) -> (f64, f64) {
        let n = Self::N;
        let g = |v: f64| (v / EXTENT * n as f64).clamp(0.0, n as f64 - 1e-9);
        let (gx, gy) = (g(p[0]), g(p[1]));
        let (i, j, fx, fy) = (gx as usize, gy as usize, gx.fract(), gy.fract());
        let at = |i: usize, j: usize| self.0[j * (n + 1) + i];
        let lerp = |k: fn((f64, f64)) -> f64| {
            (k(at(i, j)) * (1.0 - fx) + k(at(i + 1, j)) * fx) * (1.0 - fy)
                + (k(at(i, j + 1)) * (1.0 - fx) + k(at(i + 1, j + 1)) * fx) * fy
        };
        let (s, c) = (lerp(|r| r.0), lerp(|r| r.1));
        let len = (s * s + c * c).sqrt();
        if len > 0.0 { (s / len, c / len) } else { (0.0, 1.0) }
    }
}

#[derive(Default)]
struct Rounding {
    distance: f64,
    input: Vec<[f64; 2]>,
    output: Vec<[f64; 2]>,
}

#[cfg(test)]
pub(crate) fn cache_bytes(bucket: &dyn std::any::Any) -> usize {
    use crate::cache_profile::bytes;
    if let Some(b) = bucket.downcast_ref::<FillBucket>() {
        b.cache_bytes()
    } else if let Some(b) = bucket.downcast_ref::<crate::symbol::layout::SymbolBucket>() {
        bytes(&b.features)
            + bytes(&b.instances)
            + bytes(&b.text)
            + bytes(&b.icon)
            + bytes(&b.line_vertices)
            + b.quads.cache_bytes()
    } else {
        line::cache_bytes(bucket)
    }
}

/// Feature metadata for bucket building. Only spatial expressions need owned geometry here.
#[derive(Clone)]
pub struct BucketFeature {
    pub(crate) spatial: Option<Box<StoredShape>>,
    pub feature: ex::Feature,
    /// Original feature ID (preserving 64-bit MVT integers and exact promoted strings) for `feature-state`.
    pub id: Option<mvt::FeatureId>,
    pub ty: GeomType,
    pub sort_key: f64,
    /// Index of the feature in its source layer.
    pub index: usize,
}

impl<'a> Ctx<'a> {
    pub fn new(transform: &'a Transform, images: &'a crate::sprite::ImageMap) -> Self {
        Self {
            transform,
            text_quality: TextQuality::GlJs,
            #[cfg(feature = "label-reports")]
            keep_label_text: false,
            images,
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
            bucket_inputs: None,
            queryable: false,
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

    fn tile_smooth_entry(&self, tile: &RenderTile) -> (TileSmooth, Option<TileScreenQuad>) {
        *self.smooth_tiles.borrow_mut().entry(*tile).or_insert_with(|| {
            self.transform.warp().map_or((TileSmooth::Rough, None), |warp| Self::grid_smoothness(warp, tile))
        })
    }

    pub(crate) fn smooth_tile(&self, tile: &RenderTile) -> bool {
        self.tile_smooth_entry(tile).0 != TileSmooth::Rough
    }

    fn flat_tile(&self, tile: &RenderTile) -> bool {
        self.tile_smooth_entry(tile).0 == TileSmooth::Flat
    }

    pub(crate) fn tile_screen_quad(&self, tile: &RenderTile) -> Option<TileScreenQuad> {
        self.tile_smooth_entry(tile).1
    }

    /// Estimate smoothness across the buffered tile. Sample chords twice as long as
    /// PROJECTED_SEGMENT and allow 1/16 relative midpoint deviation (1/4 in bent).
    /// Known projection joins and failed samples keep the per-polygon checks.
    /// Additionally classify non-globe tiles as `Flat` when all coarse grid chords
    /// across the buffered tile stay within `tol / 8` of their midpoints, and fit a
    /// screen-space quadratic when certified to within 0.005 device pixels across the grid.
    #[cfg(test)]
    fn grid_is_smooth(warp: &'a crate::reproject::Warp, tile: &RenderTile) -> bool {
        Self::grid_smoothness(warp, tile).0 != TileSmooth::Rough
    }

    /// The projection at a grid over the tile and its buffer, if it is smooth there.
    fn smooth_grid(warp: &'a crate::reproject::Warp, tile: &RenderTile) -> Option<SmoothGrid> {
        let project = Self::tile_projector(warp, tile);
        // The grid can miss a jump at a latitude band boundary, even for very short edges.
        let id = tile.canonical;
        let ntiles = (1u64 << id.z) as f64;
        let pad = SMOOTH_BUFFER / EXTENT;
        let y = id.y as f64;
        if warp.crosses_latitude_join((y - pad) / ntiles, (y + 1.0 + pad) / ntiles) {
            return None;
        }
        let n = SMOOTH_GRID;
        let step = (EXTENT + 2.0 * SMOOTH_BUFFER) / n as f64;
        let at = |i: usize, j: usize| [i as f64 * step - SMOOTH_BUFFER, j as f64 * step - SMOOTH_BUFFER];
        let build = || {
            let grid: Vec<[f64; 2]> = (0..(n + 1) * (n + 1)).map(|k| project(at(k % (n + 1), k / (n + 1)))).collect();
            if grid.iter().any(|p| !(p[0].is_finite() && p[1].is_finite())) {
                return None;
            }
            let straight = |(i0, j0): (usize, usize), (i1, j1): (usize, usize)| {
                let (a, b) = (grid[j0 * (n + 1) + i0], grid[j1 * (n + 1) + i1]);
                let [x0, y0] = at(i0, j0);
                let [x1, y1] = at(i1, j1);
                let m = project([(x0 + x1) / 2.0, (y0 + y1) / 2.0]);
                let d = [(a[0] + b[0]) / 2.0 - m[0], (a[1] + b[1]) / 2.0 - m[1]];
                let len2 = (b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2);
                len2 > 0.0 && 256.0 * (d[0] * d[0] + d[1] * d[1]) <= len2
            };
            let is_smooth = (0..=n)
                .all(|j| (0..n).all(|i| straight((i, j), (i + 1, j)) && straight((j, i), (j, i + 1))))
                && (0..n).all(|j| (0..n).all(|i| straight((i, j), (i + 1, j + 1))));
            if !is_smooth {
                return None;
            }
            let cubic = Rc::new(Cubic::fit(&grid));
            Some(Rc::new((grid.into_boxed_slice(), cubic)))
        };
        if warp.is_globe() { build() } else { warp.grids.get(id, build) }
    }

    fn grid_smoothness(warp: &'a crate::reproject::Warp, tile: &RenderTile) -> (TileSmooth, Option<TileScreenQuad>) {
        let Some(entry) = Self::smooth_grid(warp, tile) else {
            return (TileSmooth::Rough, None);
        };
        let grid = &entry.0;
        let id = tile.canonical;
        let ntiles = (1u64 << id.z) as f64;
        let n = SMOOTH_GRID;
        if warp.is_globe() || id.z == 0 {
            return (TileSmooth::Smooth, None);
        }
        let tol = warp.css_pixel(tile.overscaled_z as f64) * BEND_PX;
        let flat_lim2 = (tol * 0.125).powi(2);
        let grid_mid_ok = |(i0, j0): (usize, usize), (i1, j1): (usize, usize)| {
            let a = grid[j0 * (n + 1) + i0];
            let b = grid[j1 * (n + 1) + i1];
            let m = grid[((j0 + j1) / 2) * (n + 1) + (i0 + i1) / 2];
            let dx = (a[0] + b[0]) * 0.5 - m[0];
            let dy = (a[1] + b[1]) * 0.5 - m[1];
            dx * dx + dy * dy <= flat_lim2
        };
        let mut is_flat = true;
        for span in [24usize, 12, 6, 2] {
            let mut j = 0;
            while j <= n && is_flat {
                let mut i = 0;
                while i <= n && is_flat {
                    if i + span <= n && !grid_mid_ok((i, j), (i + span, j)) {
                        is_flat = false;
                    }
                    if j + span <= n && !grid_mid_ok((i, j), (i, j + span)) {
                        is_flat = false;
                    }
                    if i + span <= n
                        && j + span <= n
                        && (!grid_mid_ok((i, j), (i + span, j + span)) || !grid_mid_ok((i + span, j), (i, j + span)))
                    {
                        is_flat = false;
                    }
                    i += span;
                }
                j += span;
            }
        }
        let shift = warp.central_x().map_or(0.0, |c| (c - (id.x as f64 + 0.5) / ntiles).round());
        let quad = if tile.wrap as f64 == shift {
            let half = n / 2;
            let s = |i: usize, j: usize| warp.crs_to_screen(grid[j * (n + 1) + i]);
            let (smm, s0m, spm) = (s(0, 0), s(half, 0), s(n, 0));
            let (sm0, s00, sp0) = (s(0, half), s(half, half), s(n, half));
            let (smp, s0p, spp) = (s(0, n), s(half, n), s(n, n));
            let q = TileScreenQuad {
                c0: s00,
                cu: [0.5 * (sp0[0] - sm0[0]), 0.5 * (sp0[1] - sm0[1])],
                cv: [0.5 * (s0p[0] - s0m[0]), 0.5 * (s0p[1] - s0m[1])],
                cuu: [0.5 * (sp0[0] + sm0[0]) - s00[0], 0.5 * (sp0[1] + sm0[1]) - s00[1]],
                cvv: [0.5 * (s0p[0] + s0m[0]) - s00[0], 0.5 * (s0p[1] + s0m[1]) - s00[1]],
                cuv: [0.25 * (spp[0] - smp[0] - spm[0] + smm[0]), 0.25 * (spp[1] - smp[1] - spm[1] + smm[1])],
            };
            const ERR2_MAX: f64 = 0.005 * 0.005;
            let ok = (0..=n).all(|j| {
                let v = j as f64 / half as f64 - 1.0;
                (0..=n).all(|i| {
                    let u = i as f64 / half as f64 - 1.0;
                    let approx = [
                        q.c0[0] + u * (q.cu[0] + u * q.cuu[0] + v * q.cuv[0]) + v * (q.cv[0] + v * q.cvv[0]),
                        q.c0[1] + u * (q.cu[1] + u * q.cuu[1] + v * q.cuv[1]) + v * (q.cv[1] + v * q.cvv[1]),
                    ];
                    let exact = warp.crs_to_screen(grid[j * (n + 1) + i]);
                    let dx = exact[0] - approx[0];
                    let dy = exact[1] - approx[1];
                    dx * dx + dy * dy <= ERR2_MAX
                })
            });
            ok.then_some(q)
        } else {
            None
        };
        (if is_flat { TileSmooth::Flat } else { TileSmooth::Smooth }, quad)
    }

    /// `Transform::local_frame`'s rotations over a tile (see `RotationGrid`), built once per render.
    pub fn rotations(&self, tile: &RenderTile) -> Rc<RotationGrid> {
        Rc::clone(self.rotations.borrow_mut().entry(*tile).or_insert_with(|| {
            let to_world = self.tile_to_world(tile);
            let step = EXTENT / RotationGrid::N as f64;
            let n = RotationGrid::N;
            Rc::new(RotationGrid(
                (0..=n)
                    .flat_map(|j| (0..=n).map(move |i| [i as f64 * step, j as f64 * step]))
                    .map(|q| self.transform.local_frame(to_world(q)).1)
                    .collect(),
            ))
        }))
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
        build: impl FnOnce() -> Vec<Option<dem::DemTile>>,
    ) -> Rc<Vec<Option<dem::DemTile>>> {
        if let Some(cached) = self.dems.borrow().get(source) {
            return Rc::clone(cached);
        }
        let tiles = Rc::new(build());
        self.dems.borrow_mut().insert(source.to_string(), Rc::clone(&tiles));
        tiles
    }

    pub fn tile_px(&self, tile: &RenderTile) -> f64 {
        self.transform.world_size / (1u64 << tile.canonical.z) as f64
    }

    /// World CSS-pixel origin of a tile.
    pub fn tile_origin(&self, tile: &RenderTile) -> [f64; 2] {
        let s = self.tile_px(tile);
        [tile.canonical.x as f64 * s + tile.wrap as f64 * self.transform.world_size, tile.canonical.y as f64 * s]
    }

    /// Tile units (EXTENT) → CRS coordinates of a projected output, `None` for Mercator, and `BEND_PX`
    /// in CRS units plus the initial step in tile units. Use the copy nearest the central
    /// meridian (on the map), whatever the camera (it is for buckets, which outlive it).
    pub fn tile_to_crs(
        &self,
        tile: &RenderTile,
        granularity: Granularity,
    ) -> Option<(impl Fn([f64; 2]) -> [f64; 2] + use<'a>, f64, Split)> {
        let warp = self.transform.warp()?;
        let exact = Self::tile_projector(warp, tile);
        let cubic = self.tile_cubic(warp, tile);
        let project = move |p: [f64; 2]| match &cubic {
            Some(c) if (p[0] - EXTENT / 2.0).abs().max((p[1] - EXTENT / 2.0).abs()) <= CUBIC_HALF => {
                c.at([(p[0] - EXTENT / 2.0) / CUBIC_HALF, (p[1] - EXTENT / 2.0) / CUBIC_HALF])
            }
            _ => exact(p),
        };
        // A globe is split as MapLibre GL JS splits it, to draw the same chords.
        if warp.is_globe() {
            let cell = granularity.cell(tile.canonical.z);
            return Some((project, f64::INFINITY, Split::Grid { cell, unit: 1.0 }));
        }
        let step = self.adaptive_step(tile);
        Some((project, warp.css_pixel(tile.overscaled_z as f64) * BEND_PX, Split::Even(step)))
    }

    /// The bicubic that stands in for the projection over a tile and its buffer, if one is close enough.
    /// Kept for the render: a view can have more tiles than `Warp::grids` holds.
    fn tile_cubic(&self, warp: &'a crate::reproject::Warp, tile: &RenderTile) -> Option<Rc<Cubic>> {
        if warp.is_globe() || tile.canonical.z == 0 {
            return None;
        }
        let px = warp.css_pixel(tile.overscaled_z as f64);
        let mut cubics = self.cubics.borrow_mut();
        let cubic =
            cubics.entry(tile.canonical).or_insert_with(|| Self::smooth_grid(warp, tile).map(|g| Rc::clone(&g.1)));
        cubic.as_ref().filter(|c| c.error < px * CUBIC_PX).cloned()
    }

    /// The first step (tile units) of a tile split by how its segments bend.
    fn adaptive_step(&self, tile: &RenderTile) -> f64 {
        if tile.canonical.z > 0 && self.smooth_tile(tile) {
            projected_step(tile.canonical.z)
        } else {
            PROJECTED_SEGMENT
        }
    }

    /// The longest triangle edge (tile units) `subdivide` leaves in a globe tile's fills.
    fn globe_fill_step(&self, tile: &RenderTile) -> f64 {
        (Granularity::Fill.cell(tile.canonical.z) * 1.5).max(self.adaptive_step(tile))
    }

    fn shares_globe_buckets(&self, tile: &RenderTile) -> bool {
        tile.canonical.z > 0 && self.transform.warp().is_some_and(|w| w.is_globe() && w.globeness() == 1.0)
    }

    /// Whether a globe bucket with these vertex bounds (tile units) is the same for every camera
    /// that passes this test. Projection affects a bucket only where geometry meets the horizon or
    /// an edge of up to `step` bends, and neither happens within `globe_safe_radius_sq`.
    ///
    /// The bounds are within that spherical cap if their corners are. Away from the camera's
    /// meridian the distance only grows, up to half a turn. Along a meridian its cosine is a
    /// sinusoid of latitude, which is concave between two latitudes where it is positive.
    fn globe_bucket_fits(&self, tile: &RenderTile, [left, top, right, bottom]: [f64; 4], step: f64) -> bool {
        if left > right {
            return true;
        }
        let Some((warp, center)) = self.transform.warp().and_then(|w| Some((w, w.central_x()?))) else { return false };
        let n = (1u64 << tile.canonical.z) as f64;
        let step = step / (EXTENT * n);
        let safe_r2 = warp.globe_safe_radius_sq(step);
        let (x, y) = (tile.canonical.x as f64, tile.canonical.y as f64);
        let shift = (center - (x + 0.5) / n).round();
        let xs = [left, right].map(|v| (x + v / EXTENT) / n + shift);
        let ys = [top, bottom].map(|v| (y + v / EXTENT) / n);
        step <= 0.125
            && xs.iter().all(|x| (x - center).abs() <= 0.5)
            && ys.iter().all(|y| (0.0..=1.0).contains(y))
            && xs.iter().all(|&x| {
                ys.iter().all(|&y| {
                    let p = warp.world_to_crs([x, y]);
                    p[0] * p[0] + p[1] * p[1] < safe_r2
                })
            })
    }

    fn tile_projector(warp: &'a crate::reproject::Warp, tile: &RenderTile) -> impl Fn([f64; 2]) -> [f64; 2] + use<'a> {
        let n = (1u64 << tile.canonical.z) as f64;
        let (x, y) = (tile.canonical.x as f64, tile.canonical.y as f64);
        let shift = warp.tile_wrap(tile);
        move |p: [f64; 2]| warp.world_to_crs([(x + p[0] / EXTENT) / n + shift, (y + p[1] / EXTENT) / n])
    }

    /// Tile units (EXTENT) → world CSS pixels.
    pub fn tile_to_world(&self, tile: &RenderTile) -> impl Fn([f64; 2]) -> [f64; 2] + use<> {
        let o = self.tile_origin(tile);
        let s = self.tile_px(tile) / EXTENT;
        move |p| [o[0] + p[0] * s, o[1] + p[1] * s]
    }

    pub fn tile_mask(&self, tile: &RenderTile, w: usize, h: usize) -> Mask {
        let f = self.tile_to_world(tile);
        let q =
            [[0.0, 0.0], [EXTENT, 0.0], [EXTENT, EXTENT], [0.0, EXTENT]].map(|p| self.transform.world_to_screen(f(p)));
        Mask::from_quad(w, h, q)
    }

    /// A tile owns its quad except where a higher-zoom child covers it. The whole
    /// ordered tile set matters: layers can share masks only for the same coverage.
    pub fn masks(&self, tiles: &[RenderTile], w: usize, h: usize) -> Rc<Vec<Mask>> {
        let mut cache = self.masks.borrow_mut();
        let by_tiles = cache.entry((w, h)).or_default();
        if let Some(cached) = by_tiles.get(tiles) {
            return Rc::clone(cached);
        }
        let masks = Rc::new(match self.transform.warp().filter(|p| p.size == [w, h]) {
            Some(world) => projected_masks(tiles, w, h, world, self.transform.central_x()),
            None => self.quad_masks(tiles, w, h),
        });
        by_tiles.insert(tiles.to_vec(), Rc::clone(&masks));
        masks
    }

    fn quad_masks(&self, tiles: &[RenderTile], w: usize, h: usize) -> Vec<Mask> {
        let quads: Vec<Mask> = tiles.iter().map(|t| self.tile_mask(t, w, h)).collect();
        if tiles.array_windows().all(|[a, b]| a.canonical.z == b.canonical.z) {
            return quads;
        }
        // Subtract the original child quads even when a child has children of its own.
        let mut masks = quads.clone();
        for (t, mask) in tiles.iter().zip(&mut masks) {
            for (u, child) in tiles.iter().zip(&quads) {
                if u.canonical.z > t.canonical.z
                    && u.wrap == t.wrap
                    && u.canonical.parent_at(t.canonical.z) == t.canonical
                {
                    mask.subtract(child);
                }
            }
        }
        masks
    }

    /// Raster and DEM tiles at one zoom abut. Only fallback parents need clipping.
    pub fn raster_masks(
        &self,
        resolved: &[(RenderTile, crate::tile::TileId)],
        w: usize,
        h: usize,
    ) -> Option<Rc<Vec<Mask>>> {
        let zoom = resolved.first()?.0.canonical.z;
        if resolved.iter().all(|(tile, _)| tile.canonical.z == zoom) {
            return None;
        }
        let tiles: Vec<_> = resolved.iter().map(|&(tile, _)| tile).collect();
        Some(self.masks(&tiles, w, h))
    }

    /// Whether each tile's mask (`masks`) has a pixel in the area `inside`. A tile with none cannot
    /// change a pixel there in the layers clipped to the masks (fill, line), e.g. a tile read only
    /// for the labels of a margin.
    pub fn tiles_inside(&self, tiles: &[RenderTile], w: usize, h: usize, inside: [usize; 4]) -> Rc<Vec<bool>> {
        let mut cache = self.tiles_inside.borrow_mut();
        let by_tiles = cache.entry((w, h, inside)).or_default();
        if let Some(cached) = by_tiles.get(tiles) {
            return Rc::clone(cached);
        }
        let found = Rc::new(self.masks(tiles, w, h).iter().map(|m| m.has_pixel_inside(inside)).collect::<Vec<_>>());
        by_tiles.insert(tiles.to_vec(), Rc::clone(&found));
        found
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
        let mut cache = self.filter_matches.borrow_mut();
        let matched = layer.filter_batch.as_ref().map(|batch| {
            let result = cache.entry((layer.filter_id, tf.tile)).or_insert_with(|| {
                let display = self.transform.zoom;
                let env = self.eval_environment(display).with_filter_zoom(zoom);
                batch.evaluate_many(&env, &tf.layer.features, |f| (&f.properties, geometry_type(f.ty)))
            });
            result.features_for(batch)
        });
        if let Some(indices) = matched {
            for &index in indices {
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

/// Reject a polygon only when every vertex lies past the same clip edge.
/// Start with the first vertex so an on-screen polygon needs no extra scan.
/// Leave a pixel for antialiasing and subpixel rounding.
fn outside_clip(screen: &[[f64; 2]], clip: [usize; 4]) -> bool {
    outside_clip_padded(screen, clip, 1.0)
}

/// Inverse of a flat-Mercator tile's affine `to_screen` map for fast tile-space clip culling.
pub(super) struct TileClipInv {
    base: [f64; 4],
    pad_scale: [f64; 2],
}

impl TileClipInv {
    pub(super) fn new(to_screen: &impl Fn([f64; 2]) -> [f64; 2], clip: [usize; 4]) -> Option<Self> {
        if clip[0] >= clip[2] || clip[1] >= clip[3] {
            return None;
        }
        let s0 = to_screen([0.0, 0.0]);
        let s1 = to_screen([EXTENT, 0.0]);
        let s2 = to_screen([0.0, EXTENT]);
        let ex = [s1[0] - s0[0], s1[1] - s0[1]];
        let ey = [s2[0] - s0[0], s2[1] - s0[1]];
        let det = ex[0] * ey[1] - ex[1] * ey[0];
        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }
        let inv_det = EXTENT / det;
        let [l, t, r, b] = clip.map(|v| v as f64);
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for [sx, sy] in [[l, t], [r, t], [r, b], [l, b]] {
            let dx = sx - s0[0];
            let dy = sy - s0[1];
            let tx = (dx * ey[1] - dy * ey[0]) * inv_det;
            let ty = (ex[0] * dy - ex[1] * dx) * inv_det;
            if !(tx.is_finite() && ty.is_finite()) {
                return None;
            }
            min_x = min_x.min(tx);
            min_y = min_y.min(ty);
            max_x = max_x.max(tx);
            max_y = max_y.max(ty);
        }
        let pad_x = (ey[1].abs() + ey[0].abs()) * inv_det.abs();
        let pad_y = (ex[0].abs() + ex[1].abs()) * inv_det.abs();
        if !(pad_x.is_finite() && pad_y.is_finite()) {
            return None;
        }
        Some(Self { base: [min_x, min_y, max_x, max_y], pad_scale: [pad_x, pad_y] })
    }

    #[inline]
    pub(super) fn padded(&self, pad_px: f64) -> Option<[f32; 4]> {
        if !pad_px.is_finite() || pad_px < 0.0 {
            return None;
        }
        let px = pad_px * self.pad_scale[0];
        let py = pad_px * self.pad_scale[1];
        Some([
            ((self.base[0] - px) as f32).next_down(),
            ((self.base[1] - py) as f32).next_down(),
            ((self.base[2] + px) as f32).next_up(),
            ((self.base[3] + py) as f32).next_up(),
        ])
    }
}

#[inline]
pub(super) fn bounds_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3]
}

fn outside_clip_padded(screen: &[[f64; 2]], [left, top, right, bottom]: [usize; 4], pad: f64) -> bool {
    let Some(&[x, y]) = screen.first() else { return true };
    let (l, t) = (left as f64 - pad, top as f64 - pad);
    let (r, b) = (right as f64 + pad, bottom as f64 + pad);
    (x < l && screen.iter().all(|p| p[0] < l))
        || (x > r && screen.iter().all(|p| p[0] > r))
        || (y < t && screen.iter().all(|p| p[1] < t))
        || (y > b && screen.iter().all(|p| p[1] > b))
}

/// Tile masks of a projected output: each pixel belongs to the highest-zoom tile containing its
/// Mercator position (tile boundaries curve there, so they are not drawn as quads), unwrapped
/// to within 0.5 of `central_x` like the drawn geometry.
fn projected_masks(
    tiles: &[RenderTile],
    w: usize,
    h: usize,
    world: &crate::reproject::Warp,
    central_x: Option<f64>,
) -> Vec<Mask> {
    let mut zooms: Vec<u8> = tiles.iter().map(|t| t.canonical.z).collect();
    crate::sort_cold_by(&mut zooms, |a, b| b.cmp(a));
    zooms.dedup();
    // (z, x across world copies, y) → tile index.
    let index: HashMap<(u8, i64, i64), usize> = tiles
        .iter()
        .enumerate()
        .map(|(i, t)| {
            ((t.canonical.z, t.wrap as i64 * (1i64 << t.canonical.z) + t.canonical.x as i64, t.canonical.y as i64), i)
        })
        .collect();
    // Neighboring pixels mostly fall in the same tiles: the last lookup per zoom.
    type Lookup = ((i64, i64), Option<usize>);
    let mut last: Vec<Option<Lookup>> = vec![None; zooms.len()];
    Mask::from_owner_runs(w, h, tiles.len(), |emit| {
        world.for_each_owner_run(
            zooms.first().copied().unwrap_or(0),
            |m| {
                if m[0].is_nan() {
                    return u32::MAX;
                }
                let x = central_x.map_or(m[0], |c| m[0] - (m[0] - c).round());
                let found = zooms.iter().zip(&mut last).find_map(|(&z, last)| {
                    let n = (1u64 << z) as f64;
                    let key = ((x * n).floor() as i64, (m[1] * n).floor() as i64);
                    match *last {
                        Some((k, i)) if k == key => i,
                        _ => {
                            let i = index.get(&(z, key.0, key.1)).copied();
                            *last = Some((key, i));
                            i
                        }
                    }
                });
                found.map_or(u32::MAX, |i| i as u32)
            },
            emit,
        );
    })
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

/// Conservative physical-pixel padding beyond raw feature geometry for a circle layer's
/// painted output (radius + stroke width + subpixel/AA margin).
pub(crate) fn circle_paint_pad_px(radius: f64, stroke_width: f64, dpr: f64) -> Option<f64> {
    if !(radius >= 0.0 && stroke_width >= 0.0 && (radius + stroke_width).is_finite() && dpr.is_finite() && dpr > 0.0) {
        return None;
    }
    Some((radius + stroke_width) * dpr + 2.0)
}

/// Conservative physical-pixel padding for a fill layer's painted output (interior + 1px AA outline).
pub(crate) const FILL_PAINT_PAD_PX: f64 = 2.0;

/// Conservative physical-pixel padding for a line layer's painted output.
///
/// Separate from picking (`query::LayerIndex`), which clips to the buffered centerline and omits
/// miter spikes, blur, and antialias outlines. Matches `line.rs` extrusion bounds:
/// - `outset = gap/2 + width * (if gap > 0 { 1 } else { 0.5 }) + 0.5 / dpr`
/// - join extrusion is bounded by `miter_limit.max(2.05)` (miter/bevel) or `round_limit.max(2.05)`
///   (round), which also covers `i8` extrusion quantization (`128 / 63 ≈ 2.032`) and square caps (`√2`)
/// - offset extrusion is bounded by `|offset| * 2.05` (`MAX_OFFSET_MITER_LENGTH = 2.0`)
#[allow(clippy::too_many_arguments)]
pub(crate) fn line_paint_pad_px(
    width: f64,
    gap: f64,
    offset: f64,
    blur: f64,
    join: Option<&str>,
    miter_limit: f64,
    round_limit: f64,
    dpr: f64,
) -> Option<f64> {
    if ![width, gap, offset, blur, miter_limit, round_limit, dpr].iter().all(|v| v.is_finite())
        || width < 0.0
        || gap < 0.0
        || blur < 0.0
        || !(dpr > 0.0)
    {
        return None;
    }
    let half_stroke = if gap > 0.0 { gap * 0.5 + width } else { width * 0.5 };
    let outset = half_stroke + 0.5 / dpr;
    let join_scale = match join {
        Some("miter") | Some("bevel") => miter_limit.max(2.05),
        Some("round") => round_limit.max(2.05),
        _ => miter_limit.max(round_limit).max(2.05),
    };
    let pad = (outset * join_scale + offset.abs() * 2.05 + blur) * dpr + 2.5;
    pad.is_finite().then_some(pad)
}

/// Conservative feature-constant paint padding `(pad_px, translate_world)` for a style layer.
/// Returns `None` when the layer's painted extent cannot be bounded conservatively without
/// per-feature evaluation (e.g. symbol/heatmap, transitioning size, rounded fill corners,
/// or data-driven circle/line dimensions).
pub(crate) fn constant_layer_paint_extent(
    layer: &Layer,
    ctx: &Ctx,
    tile: &RenderTile,
    transitioning: bool,
) -> Option<(f64, [f64; 2])> {
    use crate::LayerType;
    use crate::expression::style::{Layout, Paint};
    let dpr = ctx.transform.pixel_ratio;
    let zoom = ctx.transform.zoom;
    let (pad_px, tr) = match layer.layer_type() {
        LayerType::Circle => {
            if transitioning
                || !layer.paint(Paint::CircleRadius).is_feature_constant()
                || !layer.paint(Paint::CircleStrokeWidth).is_feature_constant()
            {
                return None;
            }
            let r = num(&ctx.eval(layer.paint(Paint::CircleRadius), None, tile, zoom));
            let sw = num(&ctx.eval(layer.paint(Paint::CircleStrokeWidth), None, tile, zoom));
            (circle_paint_pad_px(r, sw, dpr)?, ctx.translate(layer, "circle", tile))
        }
        LayerType::Fill => {
            if layer.paint_properties().is_set(Paint::FillRoundedCornerDistance) {
                return None;
            }
            (FILL_PAINT_PAD_PX, ctx.translate(layer, "fill", tile))
        }
        LayerType::Line => {
            if transitioning
                || !layer.paint(Paint::LineWidth).is_feature_constant()
                || !layer.paint(Paint::LineGapWidth).is_feature_constant()
                || !layer.paint(Paint::LineOffset).is_feature_constant()
                || !layer.paint(Paint::LineBlur).is_feature_constant()
                || !layer.layout(Layout::LineJoin).is_feature_constant()
                || !layer.layout(Layout::LineMiterLimit).is_feature_constant()
                || !layer.layout(Layout::LineRoundLimit).is_feature_constant()
            {
                return None;
            }
            let width = num(&ctx.eval(layer.paint(Paint::LineWidth), None, tile, zoom));
            let gap = num(&ctx.eval(layer.paint(Paint::LineGapWidth), None, tile, zoom));
            let offset = num(&ctx.eval(layer.paint(Paint::LineOffset), None, tile, zoom));
            let blur = num(&ctx.eval(layer.paint(Paint::LineBlur), None, tile, zoom));
            let join = ctx.eval(layer.layout(Layout::LineJoin), None, tile, zoom);
            let miter = num(&ctx.eval(layer.layout(Layout::LineMiterLimit), None, tile, zoom));
            let round = num(&ctx.eval(layer.layout(Layout::LineRoundLimit), None, tile, zoom));
            let pad = line_paint_pad_px(width, gap, offset, blur, join.as_str(), miter, round, dpr)?;
            (pad, ctx.translate(layer, "line", tile))
        }
        _ => return None,
    };
    (pad_px.is_finite() && tr[0].is_finite() && tr[1].is_finite()).then_some((pad_px, tr))
}

/// Whether any geometry-sizing paint property of `layer` depends on `feature-state`
/// (requiring both pre- and post-mutation dirty bounds and a per-layer `LayerIndex` refresh).
pub(crate) fn layer_size_depends_on_feature_state(layer: &Layer) -> bool {
    use crate::LayerType;
    use crate::expression::{analysis::Dependencies as D, style::Paint};
    match layer.layer_type() {
        LayerType::Circle => {
            layer.paint(Paint::CircleRadius).dependencies().contains(D::FEATURE_STATE)
                || layer.paint(Paint::CircleStrokeWidth).dependencies().contains(D::FEATURE_STATE)
        }
        LayerType::Line => {
            layer.paint(Paint::LineWidth).dependencies().contains(D::FEATURE_STATE)
                || layer.paint(Paint::LineGapWidth).dependencies().contains(D::FEATURE_STATE)
                || layer.paint(Paint::LineOffset).dependencies().contains(D::FEATURE_STATE)
                || layer.paint(Paint::LineBlur).dependencies().contains(D::FEATURE_STATE)
        }
        _ => false,
    }
}

/// Whether `feature-state` can change what queries find in `layer`: the size of its shapes, or
/// whether a fill's pattern resolves (`query_fill` leaves out polygons without their image).
pub(crate) fn layer_queries_depend_on_feature_state(layer: &Layer) -> bool {
    use crate::expression::{analysis::Dependencies as D, style::Paint};
    layer_size_depends_on_feature_state(layer)
        || (layer.layer_type() == &crate::LayerType::Fill
            && layer.paint(Paint::FillPattern).dependencies().contains(D::FEATURE_STATE))
}

/// World-space translation `[tx, ty]` for a dirty-region-eligible layer type (`Circle`, `Fill`, `Line`).
/// Returns `None` for unsupported layer types (e.g. `Symbol`, `Heatmap`) or non-finite values.
pub(crate) fn layer_paint_translate(layer: &Layer, ctx: &Ctx, tile: &RenderTile) -> Option<[f64; 2]> {
    use crate::LayerType;
    use crate::expression::style::Paint;
    let kind = match layer.layer_type() {
        LayerType::Circle => "circle",
        LayerType::Fill => {
            if layer.paint_properties().is_set(Paint::FillRoundedCornerDistance) {
                return None;
            }
            "fill"
        }
        LayerType::Line => "line",
        _ => return None,
    };
    let tr = ctx.translate(layer, kind, tile);
    (tr[0].is_finite() && tr[1].is_finite()).then_some(tr)
}

/// Evaluate conservative physical-pixel paint padding for one matched source feature `f` in `layer`.
///
/// Returns `Ok(None)` when `f` is excluded by either filter, `Ok(Some(pad_px))` with the
/// conservative paint padding under the current `ctx` state, or `Err(())` when the layer is
/// ineligible (transitioning, unsupported type, or non-finite size).
#[allow(clippy::too_many_arguments)]
pub(crate) fn feature_layer_paint_pad_px(
    layer: &Layer,
    ctx: &Ctx,
    tile: &RenderTile,
    extent: u32,
    feat_index: usize,
    f: &crate::mvt::Feature,
    transitioning: bool,
) -> Result<Option<f64>, ()> {
    use crate::LayerType;
    use crate::expression::style::{Layout, Paint};
    if transitioning || extent == 0 {
        return Err(());
    }
    let scale = EXTENT / extent as f64;
    let canonical = Ctx::canonical(tile);
    let mut id = f.id.clone();
    let mut feature = ex::Feature::new(f.properties.clone());
    feature.id = id.as_ref().map(crate::mvt::FeatureId::to_value);
    feature.geometry_type = Some(geometry_type(f.ty));
    let input = HostShape { geometry: &f.geometry, ty: f.ty, scale, tile: canonical };
    let row = ex::spatial::SpatialRow::new(feat_index, &input);
    if !ctx.passes_filters(layer, tile.overscaled_z as f64, &feature, &row) {
        return Ok(None);
    }
    let needs_geometry = ctx
        .bucket_inputs
        .and_then(|b| b.get(&layer.bucket_id))
        .map_or_else(|| BucketInputs::retains_geometry(layer), |g| g.geometry_readers != 0);
    let spatial = needs_geometry.then(|| Box::new(input.store()));
    layer.promote_bucket_id(&mut feature);
    if layer.promote_id.is_some() {
        id = feature.id.clone().map(crate::mvt::FeatureId::from);
    }
    let bf = BucketFeature { feature, id, ty: f.ty, sort_key: 0.0, index: feat_index, spatial };
    let dpr = ctx.transform.pixel_ratio;
    let pad = match layer.layer_type() {
        LayerType::Circle => {
            let r = num(&ctx.paint(layer, Paint::CircleRadius, Some(&bf), tile));
            let sw = num(&ctx.paint(layer, Paint::CircleStrokeWidth, Some(&bf), tile));
            circle_paint_pad_px(r, sw, dpr).ok_or(())?
        }
        LayerType::Fill => {
            if layer.paint_properties().is_set(Paint::FillRoundedCornerDistance) {
                return Err(());
            }
            FILL_PAINT_PAD_PX
        }
        LayerType::Line => {
            let width = num(&ctx.paint(layer, Paint::LineWidth, Some(&bf), tile));
            let gap = num(&ctx.paint(layer, Paint::LineGapWidth, Some(&bf), tile));
            let offset = num(&ctx.paint(layer, Paint::LineOffset, Some(&bf), tile));
            let blur = num(&ctx.paint(layer, Paint::LineBlur, Some(&bf), tile));
            let join = ctx.layout(layer, Layout::LineJoin, Some(&bf), tile);
            let miter = num(&ctx.layout(layer, Layout::LineMiterLimit, Some(&bf), tile));
            let round = num(&ctx.layout(layer, Layout::LineRoundLimit, Some(&bf), tile));
            line_paint_pad_px(width, gap, offset, blur, join.as_str(), miter, round, dpr).ok_or(())?
        }
        _ => return Err(()),
    };
    Ok(Some(pad))
}

/// Optional per-layer paint-padding bound for flat-Mercator early culling:
/// - `Observe(&mut f64)`: full-frame render that will be retained; records the maximum
///   conservative paint padding across every drawn feature in the layer (`f64::INFINITY` if
///   unbounded or non-finite).
/// - `Clip(f64)`: dirty-region redraw reusing that bound (updated with post-mutation
///   `feature-state` or edited GeoJSON pads) so data-driven and `feature-state`-sized layers can
///   cull off-clip features before building `BucketFeature`s or evaluating `PaintScan`.
pub(crate) enum PaintPadHint<'a> {
    Observe(&'a mut f64),
    Clip(f64),
}

pub use line::draw_line;

/// Device pixels under which `bent` chords are not checked when drawing: they are most edges.
pub const BENT_MIN: f64 = 32.0;

/// Whether the projected segment `a`–`b` (tile units, drawn from `sa` to `sb`) strays from its chord by
/// over a quarter of the chord's length at its midpoint: it passes a singularity of the projection,
/// and its chord cuts across the map. Chords under `min` projected units are not checked: they can
/// only misdraw that much.
fn bent(
    to_screen: impl Fn([f64; 2]) -> [f64; 2],
    a: [f64; 2],
    b: [f64; 2],
    sa: [f64; 2],
    sb: [f64; 2],
    min: f64,
) -> bool {
    let len2 = (sb[0] - sa[0]).powi(2) + (sb[1] - sa[1]).powi(2);
    if len2 < min * min {
        return false;
    }
    let m = to_screen([(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0]);
    let d = [(sa[0] + sb[0]) / 2.0 - m[0], (sa[1] + sb[1]) / 2.0 - m[1]];
    16.0 * (d[0] * d[0] + d[1] * d[1]) > len2
}

fn signed_area(ring: &[[f64; 2]]) -> f64 {
    let mut sum = 0.0;
    let len = ring.len();
    for i in 0..len {
        let j = if i == 0 { len - 1 } else { i - 1 };
        sum += (ring[j][0] - ring[i][0]) * (ring[i][1] + ring[j][1]);
    }
    sum
}

/// Group rings into polygons by winding (first ring's winding = outer), keeping at most
/// `max_rings` rings per polygon (largest holes first), like MapLibre's `classifyRings`.
pub fn classify_rings(rings: &[Vec<[f64; 2]>], max_rings: usize) -> Vec<Vec<Vec<[f64; 2]>>> {
    classify_ring_indices(rings, max_rings)
        .into_iter()
        .map(|p| p.into_iter().map(|i| rings[i].clone()).collect())
        .collect()
}

/// `classify_rings` as indices into `rings`.
pub fn classify_ring_indices(rings: &[Vec<[f64; 2]>], max_rings: usize) -> Vec<Vec<usize>> {
    classify_paths(rings.iter().map(Vec::as_slice), max_rings)
}

fn classify_paths<'a>(rings: impl ExactSizeIterator<Item = &'a [[f64; 2]]>, max_rings: usize) -> Vec<Vec<usize>> {
    if rings.len() <= 1 {
        return vec![(0..rings.len()).collect()];
    }
    let mut polygons: Vec<Vec<(f64, usize)>> = Vec::new();
    let mut ccw: Option<bool> = None;
    for (i, ring) in rings.enumerate() {
        let area = signed_area(ring);
        if area == 0.0 {
            continue;
        }
        let ccw = *ccw.get_or_insert(area < 0.0);
        if ccw == (area < 0.0) || polygons.is_empty() {
            polygons.push(vec![(area.abs(), i)]);
        } else {
            polygons.last_mut().unwrap().push((area.abs(), i));
        }
    }
    polygons
        .into_iter()
        .map(|mut p| {
            if max_rings > 1 && p.len() > max_rings {
                crate::sort_cold_by(&mut p[1..], |a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
                p.truncate(max_rings);
            }
            p.into_iter().map(|(_, r)| r).collect()
        })
        .collect()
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
            );
            assert_eq!(boundary.unwrap().len(), 6);
            assert!(polygon.triangles.get().is_none());
            assert_eq!(triangles, [9, 10, 11]);
        }
        let expected = indices.clone();
        assert_eq!(expected.len(), 12);
        indices.clear();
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
    fn convex_ring_outline_matches_earcut_and_rejects_nonconvex_cases() {
        let mut earcut = earcut::Earcut::new();
        let mut tris = Vec::new();
        let mut scratch = Vec::new();
        let mut check_matches = |pts: &[[f64; 2]]| {
            let mut fast = Vec::new();
            assert!(convex_ring_outline(pts, &mut fast), "expected convex fast path for {pts:?}");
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
        check_matches(&[[2., 0.], [6., 0.], [8., 2.], [8., 6.], [6., 8.], [2., 8.], [0., 6.], [0., 2.]]);

        // Reject lone triangles (drawn directly by `Setup::runs`), concave L-shapes, collinear
        // vertices, 5-point self-intersecting stars, non-integer coordinates, and large coordinates.
        let mut out = Vec::new();
        let rejected: &[&[[f64; 2]]] = &[
            &[[1., 2.], [9., 3.], [5., 11.]],
            &[[0., 0.], [10., 0.], [10., 4.], [4., 4.], [4., 10.], [0., 10.]],
            &[[0., 0.], [5., 0.], [10., 0.], [10., 10.], [0., 10.]],
            // Pentagram: all turns same sign, winds twice (dx_flips == 4).
            &[[0., -100.], [59., 81.], [-95., -31.], [95., -31.], [-59., 81.]],
            &[[0.5, 0.], [10., 0.], [10., 10.], [0., 10.]],
            &[[0., 0.], [20_000_000., 0.], [20_000_000., 10.], [0., 10.]],
        ];
        for &pts in rejected {
            out.clear();
            assert!(!convex_ring_outline(pts, &mut out), "expected rejection for {pts:?}");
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
                raster::triangle(&mut expected, mask, t.map(|i| points[i]), [[]; 3], &mut |_| Some(c));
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
        let (mut scanned, mut outlined, mut refused, mut overlapped, mut single) = (0, 0, 0, 0, 0);
        for case in 0..6000 {
            // Rings of a few points on a coarse or fine grid: coarse grids give collinear,
            // repeated and crossing edges; some rings are holes, some lie outside the first.
            let grid = [4, 16, 256][case % 3] as u64;
            let mut points: Vec<[f64; 2]> = Vec::new();
            let mut holes = Vec::new();
            for ring in 0..1 + next(3) {
                if ring != 0 {
                    holes.push(points.len());
                }
                for _ in 0..3 + next(6) {
                    points.push([next(grid) as f64 * (256 / grid) as f64, next(grid) as f64 * (256 / grid) as f64]);
                }
            }
            let mut indices: Vec<usize> = Vec::new();
            earcut.earcut_slice(&points, &holes, &mut indices);
            let mut outline = Vec::new();
            triangle_outline(&points, &indices, &mut outline, &mut edges);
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
                if let Some(setup) = raster::Setup::new(clip, t.map(|i| screen[i])) {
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
        assert!(outlined > 3000 && scanned > 100_000 && refused < outlined / 20, "{outlined} {scanned} {refused}");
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
                    paths.load(&ctx, &tf, &f);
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
        paths.load(&ctx, &tf, &selected[0]);
        assert_eq!(paths.points, [[4., 6.], [8., 10.]]);
        assert_eq!(paths.offsets, [0, 1, 2]);
        assert_eq!((cached(0), cached(1)), (None, None));
        assert!(tf.points_in_tile(selected[0].index).eq([[4., 6.], [8., 10.]]));
        let original = cached(0).unwrap();
        paths.load(&ctx, &tf, &selected[0]);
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
                (0., 0.),
                Some(&bound),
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
                (0., 0.),
                Some(&bound),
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
                (0., 0.),
                Some(&bound),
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
                        (0., 0.),
                        Some(&bound),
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
                    let (a, b) = (points[t[i]], points[t[(i + 1) % 3]]);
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
        densify_into(&mut out, std::iter::empty(), Split::Even(2.0), 0.1, (0.0, 0.0), None, project);
        densify_into(&mut out, [[0.0, 0.0], [2.0, 0.0]].into_iter(), Split::Even(2.0), 0.1, (0.0, 0.0), None, project);
        assert_eq!(out, [[-5.0, 0.0], [0.0, 0.0], [1.0, 0.0], [2.0, 0.0]]);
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
