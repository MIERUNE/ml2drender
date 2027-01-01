//! Tile bucket storage, feature metadata, path loading and ring classification.

use std::cell::RefCell;
use std::rc::Rc;

use super::densify::{
    DensifyBounds, Granularity, OrthoChords, PathSink, SMOOTH_BUFFER, Split, UNPROJECTED, densify_into,
};
use super::fill::FillBucket;
use super::line::LineBucket;
#[cfg(feature = "gpu-prototype")]
use super::point_bucket::PointBucket;
use super::raster::Mask;
use super::rounded;
use super::{Ctx, EXTENT};
use crate::expression::{self as ex, CanonicalTileId, Value};
use crate::hash::HashMap;
use crate::mvt::{self, GeomType};
use crate::style::{Layer, PropertyValue};
use crate::tile::RenderTile;

/// Fill and line geometry needs only source indices when every peer paints
/// uniformly and the filter pass already selected the rows in drawing order.
pub(super) enum GeometrySelection<'a> {
    All(usize),
    Matched(std::cell::Ref<'a, [usize]>),
    Prepared { features: Vec<BucketFeature>, per_feature: bool },
}

impl Ctx<'_> {
    pub(super) fn geometry_selection(&self, layer: &Layer, tf: &TileFeatures, sort_key: &str) -> GeometrySelection<'_> {
        let per_feature = self.keeps_bucket_features(layer);
        let sort = (layer.layer_type() != &crate::LayerType::FillExtrusion).then_some(sort_key);
        if !per_feature && layer.source_filter.is_none() && sort.is_none_or(|key| layer.layout(key).is_constant()) {
            if layer.filter().is_none() || tf.layer.features.is_empty() {
                return GeometrySelection::All(tf.layer.features.len());
            }
            if let Some(indices) = self.filter_indices(layer, tf) {
                return GeometrySelection::Matched(indices);
            }
        }
        GeometrySelection::Prepared { features: self.bucket_features(layer, tf, sort), per_feature }
    }
}

impl GeometrySelection<'_> {
    pub(super) fn per_feature(&self) -> bool {
        matches!(self, Self::Prepared { per_feature: true, .. })
    }

    pub(super) fn len(&self) -> usize {
        match self {
            Self::All(n) => *n,
            Self::Matched(indices) => indices.len(),
            Self::Prepared { features, .. } => features.len(),
        }
    }

    pub(super) fn index(&self, i: usize) -> usize {
        match self {
            Self::All(_) => i,
            Self::Matched(indices) => indices[i],
            Self::Prepared { features, .. } => features[i].index,
        }
    }

    /// The first usable row may follow points or degenerate paths. Translate
    /// its selection position back to a source index before preparing paint.
    pub(super) fn finish(
        self,
        ctx: &Ctx,
        layer: &Layer,
        tf: &TileFeatures,
        first: Option<usize>,
    ) -> Vec<BucketFeature> {
        let Some(first) = first else { return Vec::new() };
        if let Self::Prepared { mut features, per_feature } = self {
            if !per_feature {
                features.swap(0, first);
                features.truncate(1);
            }
            features.shrink_to_fit();
            features
        } else {
            vec![ctx.prepare_feature(layer, tf, self.index(first), false).unwrap()]
        }
    }
}

/// Reused across the sorted features of one line or fill bucket.
#[derive(Default)]
pub(super) struct BucketPaths {
    pub(super) points: Vec<[f64; 2]>,
    /// `points` in the CRS or `UNPROJECTED`. Empty where nothing or a cheap cubic projects them.
    pub(super) crs: Vec<[f64; 2]>,
    pub(super) offsets: Vec<u32>,
    /// Of each line cut for a GPU's globe, how long the last piece of a CPU's globe is.
    #[cfg(feature = "gpu-prototype")]
    pub(super) leads: Vec<f64>,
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

#[inline]
pub(super) fn scale_point(p: &[i32; 2], scale: f64) -> [f64; 2] {
    // Common MVT extents divide 8192. Integer tile coordinates then land on
    // the grid exactly, including negative coordinates in the tile buffer.
    let q = [p[0] as f64 * scale, p[1] as f64 * scale];
    if scale.trunc() == scale { q } else { q.map(f64::round) }
}

/// Decode a packed MVT geometry into `points` and `offsets`, returning raw `[min, max]` bounds.
/// Shared by `BucketPaths::load_with_loader` and `FillBucket::build` so `tinymvt`'s path decoder
/// is only monomorphized once.
pub(super) fn append_packed_scaled(
    packed: &mvt::PackedGeometry,
    points: &mut Vec<[f64; 2]>,
    offsets: &mut Vec<u32>,
    scale: f64,
) -> ([i32; 2], [i32; 2]) {
    let int_scale = scale.trunc() == scale;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    let _ = packed.raw().append_paths_with_transform(points, offsets, |p| {
        min_x = min_x.min(p[0]);
        min_y = min_y.min(p[1]);
        max_x = max_x.max(p[0]);
        max_y = max_y.max(p[1]);
        let q = [p[0] as f64 * scale, p[1] as f64 * scale];
        if int_scale { q } else { q.map(f64::round) }
    });
    ([min_x, min_y], [max_x, max_y])
}

#[derive(Default)]
pub(super) struct Rounding {
    pub(super) distance: f64,
    pub(super) input: Vec<[f64; 2]>,
    pub(super) output: Vec<[f64; 2]>,
}

/// Per-tile projection state reused across every feature loaded into a line or fill bucket.
pub(super) struct TilePathLoader<P> {
    scale: f64,
    projection: Option<(P, f64, Split)>,
    keep_crs: bool,
    safe_disk: (f64, f64),
    visible_y: Option<[f64; 2]>,
    flat_max2: f64,
    flat_ok: bool,
    ortho: Option<OrthoChords>,
    /// The cells at which lines on a GPU's globe are cut.
    #[cfg(feature = "gpu-prototype")]
    cell: Option<f64>,
    /// The cells at which a CPU's globe cuts them.
    #[cfg(feature = "gpu-prototype")]
    piece: f64,
}

impl BucketPaths {
    pub(super) fn loader<'a>(
        ctx: &'a Ctx<'a>,
        tf: &TileFeatures,
        granularity: Granularity,
    ) -> TilePathLoader<impl Fn([f64; 2]) -> [f64; 2] + use<'a>> {
        let scale = EXTENT / tf.layer.extent as f64;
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
        let ortho = projection.as_ref().and_then(|(_, tol, _)| {
            let warp = ctx.transform.warp()?;
            let (radius, center) = warp.orthographic_sphere()?;
            // The bound applies to the exact projection, not a fitted polynomial.
            if ctx.tile_cubic(warp, &tf.tile).is_some() {
                return None;
            }
            OrthoChords::new(&tf.tile, radius, center, *tol)
        });
        let visible_y =
            ctx.transform.warp().and_then(crate::reproject::Warp::globe_visible_y_range).map(|[min_y, max_y]| {
                let n = (1u64 << tf.tile.canonical.z) as f64;
                let y0 = tf.tile.canonical.y as f64;
                let to_tile = |wy: f64| if wy.is_finite() { (wy * n - y0) * EXTENT } else { wy };
                [to_tile(min_y), to_tile(max_y)]
            });
        TilePathLoader {
            scale,
            projection,
            keep_crs,
            safe_disk,
            visible_y,
            flat_max2: flat_max * flat_max,
            flat_ok,
            ortho,
            #[cfg(feature = "gpu-prototype")]
            cell: ctx
                .globe
                .filter(|_| granularity == Granularity::Line)
                .map(|globe| globe.grid(&tf.tile))
                .filter(|grid| grid.cells > 1)
                .map(|grid| grid.cell()),
            #[cfg(feature = "gpu-prototype")]
            piece: granularity.cell(tf.tile.canonical.z),
        }
    }

    #[cfg(test)]
    pub(super) fn load(&mut self, ctx: &Ctx, tf: &TileFeatures, index: usize) {
        let loader = Self::loader(ctx, tf, Granularity::Line);
        self.load_with_loader(tf, index, None, &loader);
    }

    pub(super) fn load_with_loader<P: Fn([f64; 2]) -> [f64; 2]>(
        &mut self,
        tf: &TileFeatures,
        index: usize,
        mut rounding: Option<&mut Rounding>,
        loader: &TilePathLoader<P>,
    ) {
        self.points.clear();
        self.crs.clear();
        self.offsets.clear();
        self.offsets.push(0);
        #[cfg(feature = "gpu-prototype")]
        self.leads.clear();
        let scale = loader.scale;
        let geometry = &tf.layer.features[index].geometry;
        let near = |p: [f64; 2]| {
            (-SMOOTH_BUFFER..=EXTENT + SMOOTH_BUFFER).contains(&p[0])
                && (-SMOOTH_BUFFER..=EXTENT + SMOOTH_BUFFER).contains(&p[1])
        };
        #[cfg(feature = "gpu-prototype")]
        let cut = loader.cell.is_some();
        #[cfg(not(feature = "gpu-prototype"))]
        let cut = false;
        if rounding.is_none()
            && !cut
            && (loader.projection.is_none() || (loader.flat_ok && !loader.keep_crs))
            && let mvt::Geometry::Packed(packed) = geometry
            && packed.cached().is_none()
        {
            // The decoder rolls both buffers back on malformed geometry.
            append_packed_scaled(packed, &mut self.points, &mut self.offsets, scale);
            if loader.projection.is_none() {
                return;
            }
            let flat_max2 = loader.flat_max2;
            let all_flat = self.offsets.windows(2).all(|pair| {
                let path = &self.points[pair[0] as usize..pair[1] as usize];
                let mut prev: Option<[f64; 2]> = None;
                for &p in path {
                    if !near(p) || prev.is_some_and(|q| (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) > flat_max2) {
                        return false;
                    }
                    prev = Some(p);
                }
                true
            });
            if all_flat {
                return;
            }
            self.points.clear();
            self.offsets.clear();
            self.offsets.push(0);
        }
        let flat_max2 = loader.flat_max2;
        for line in geometry.iter() {
            let scaled = line.iter().map(|p| scale_point(p, scale));
            #[cfg(feature = "gpu-prototype")]
            if let Some(cell) = loader.cell {
                let mut last = None;
                let mut lead = 0.;
                for p in scaled {
                    if let Some(last) = last.replace(p).filter(|&last| last != p) {
                        let mut start = last;
                        super::densify::grid_crossings(last, p, loader.piece, 1., |q| start = q);
                        lead = (p[0] - start[0]).hypot(p[1] - start[1]);
                        super::globe::cut_segment(last, p, cell, &mut self.points);
                    }
                    self.points.push(p);
                }
                self.leads.push(lead);
                self.offsets.push(u32::try_from(self.points.len()).expect("too many bucket vertices"));
                continue;
            }
            // Round the original edges before projection adds subdivision vertices.
            if let Some(r) = rounding.as_mut() {
                r.input.clear();
                r.input.extend(scaled);
                rounded::ring(&r.input, r.distance, &mut r.output);
                self.append(
                    r.output.iter().copied(),
                    loader.projection.as_ref(),
                    loader.keep_crs,
                    DensifyBounds {
                        safe_disk: loader.safe_disk,
                        ortho: loader.ortho.as_ref(),
                        visible_y: loader.visible_y,
                        skip_hidden_split: false,
                    },
                );
            } else if loader.flat_ok {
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
                        loader.projection.as_ref(),
                        loader.keep_crs,
                        DensifyBounds {
                            safe_disk: loader.safe_disk,
                            ortho: loader.ortho.as_ref(),
                            visible_y: loader.visible_y,
                            skip_hidden_split: false,
                        },
                    );
                }
            } else {
                self.append(
                    scaled,
                    loader.projection.as_ref(),
                    loader.keep_crs,
                    DensifyBounds {
                        safe_disk: loader.safe_disk,
                        ortho: loader.ortho.as_ref(),
                        visible_y: loader.visible_y,
                        skip_hidden_split: false,
                    },
                );
            }
            if loader.keep_crs {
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
        bounds: DensifyBounds<'_>,
    ) {
        if let Some((project, tol, split)) = projection {
            if keep_crs {
                densify_into(&mut (&mut self.points, &mut self.crs), path, *split, *tol, bounds, project);
            } else {
                densify_into(&mut self.points, path, *split, *tol, bounds, project);
            }
        } else {
            self.points.extend(path);
        }
    }

    pub(super) fn iter(&self) -> impl ExactSizeIterator<Item = &[[f64; 2]]> {
        self.offsets.windows(2).map(|pair| &self.points[pair[0] as usize..pair[1] as usize])
    }

    pub(super) fn path(&self, i: usize) -> &[[f64; 2]] {
        &self.points[self.offsets[i] as usize..self.offsets[i + 1] as usize]
    }

    /// `path` in the CRS, with `UNPROJECTED` points, or nothing.
    pub(super) fn path_crs(&self, i: usize) -> &[[f64; 2]] {
        if self.crs.is_empty() {
            return &[];
        }
        &self.crs[self.offsets[i] as usize..self.offsets[i + 1] as usize]
    }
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
const LINE_DRAW_LAYOUT: [&str; 4] = ["line-join", "line-cap", "line-miter-limit", "line-round-limit"];

/// Any peer can populate a shared bucket first. A fill or line can discard
/// all but its first feature only if every peer draws them all the same.
/// Spatial paint and layout also need the bucket to retain coordinates.
/// Count readers so editing one layer need not visit its unchanged peers.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct BucketInputs {
    members: usize,
    feature_readers: usize,
    pub(super) geometry_readers: usize,
}

impl BucketInputs {
    // Spatial filters borrow the tile only during selection. Later property reads
    // still need owned geometry for every member of the shared bucket.
    pub(super) fn retains_geometry(layer: &ex::style::Layer) -> bool {
        use ex::analysis::Dependencies as D;
        if layer.needs_geometry()
            && layer.filter().is_some_and(|f| f.dependencies().intersects(D::PITCH | D::DISTANCE_FROM_CAMERA))
        {
            return true;
        }
        layer.needs_geometry()
            && layer
                .layout_properties()
                .values()
                .chain(layer.paint_properties().values())
                .any(ex::PropertyValue::needs_geometry)
    }

    fn reads_features(layer: &ex::style::Layer) -> bool {
        match layer.layer_type() {
            ex::style::LayerType::FillExtrusion => true,
            ex::style::LayerType::Fill => FILL_DRAW_PROPERTIES.iter().any(|&p| !layer.paint(p).is_feature_constant()),
            ex::style::LayerType::Line => {
                LINE_DRAW_PROPERTIES.iter().any(|&p| !layer.paint(p).is_feature_constant())
                    || LINE_DRAW_LAYOUT.iter().any(|&p| !layer.layout(p).is_feature_constant())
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

    pub(crate) fn single_layer(&self) -> bool {
        self.members == 1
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
        /// Built from points cut to half a tile around the tile (`PointBuffer::Half`).
        half_buffer: bool,
    },
}

/// A fill or line bucket with the bounds of its vertices, in tile units: [left, top, right, bottom].
pub(crate) trait GeometryBucket: 'static {
    fn bounds(&self) -> [f64; 4];
}

pub(super) fn point_bounds<'a>(points: impl Iterator<Item = &'a [f64; 2]>) -> [f64; 4] {
    points.fold([f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY], |[l, t, r, b], &[x, y]| {
        // The accumulators start at infinities and never become NaN. A NaN
        // input must leave its axis unchanged, as with f64::min and max.
        [if x < l { x } else { l }, if y < t { y } else { t }, if x > r { x } else { r }, if y > b { y } else { b }]
    })
}

impl BucketKey {
    /// The key of the layer's geometry in one tile.
    pub(crate) fn in_tile(layer: &Layer, ctx: &Ctx, _tile: &RenderTile) -> Self {
        // A GPU cuts lines for a globe before they get their width, at the same places for any camera.
        #[cfg(feature = "gpu-prototype")]
        if let Some(globe) = ctx.globe.filter(|globe| globe.globeness > 0.)
            && super::globe::cuts_paths(layer)
        {
            const CUT: u64 = 0x676c_6f62_6500_0000;
            let cells = globe.grid(_tile).cells;
            return Self::Geometry { layout: layer.bucket_id, crs: Some(CUT | u64::from(cells)) };
        }
        Self::geometry(layer, ctx)
    }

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

/// A tile's features for one style layer, with its clip mask.
#[cfg_attr(feature = "gpu-prototype", derive(Clone, Copy))]
pub struct TileFeatures<'a> {
    pub tile: RenderTile,
    pub mask: &'a Mask,
    pub layer: &'a mvt::Layer,
    /// Where `bucket_keyed` keeps its results; `None` builds them afresh.
    pub buckets: Option<&'a TileBuckets>,
}

pub(super) fn geometry_type(ty: mvt::GeomType) -> ex::GeometryType {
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
        HostShape { geometry: self.geometry.clone(), ty: self.ty, scale: self.scale, tile: self.tile }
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

    pub(super) fn property(&self, p: &PropertyValue, ctx: ex::EvalContext) -> Value {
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
    pub(super) fn points_in_tile(&self, index: usize) -> impl Iterator<Item = [f64; 2]> {
        let scale = EXTENT / self.layer.extent as f64;
        self.layer.features[index]
            .geometry
            .points()
            .iter()
            .map(move |p| scale_point(p, scale))
            .filter(|[x, y]| (0.0..EXTENT).contains(x) && (0.0..EXTENT).contains(y))
    }

    #[cfg(any(test, feature = "label-reports"))]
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
    pub(super) fn cached_geometry<T: GeometryBucket>(
        &self,
        layer: &Layer,
        ctx: &Ctx,
        step: f64,
        smooth: bool,
    ) -> Option<Rc<T>> {
        if ctx.shares_globe_buckets(&self.tile)
            && let Some(bucket) = self.cached_bucket::<T>(BucketKey::Globe { layout: layer.bucket_id, smooth })
            && ctx.globe_bucket_fits(&self.tile, bucket.bounds(), step)
        {
            return Some(bucket);
        }
        self.cached_bucket(BucketKey::in_tile(layer, ctx, &self.tile))
    }

    pub(super) fn store_geometry<T: GeometryBucket>(
        &self,
        layer: &Layer,
        ctx: &Ctx,
        step: f64,
        smooth: bool,
        bucket: T,
    ) -> Rc<T> {
        let shared = ctx.shares_globe_buckets(&self.tile) && ctx.globe_bucket_fits(&self.tile, bucket.bounds(), step);
        let key = if shared {
            BucketKey::Globe { layout: layer.bucket_id, smooth }
        } else {
            BucketKey::in_tile(layer, ctx, &self.tile)
        };
        self.store_bucket(key, bucket)
    }

    pub(super) fn cached_bucket<T: 'static>(&self, key: BucketKey) -> Option<Rc<T>> {
        let bucket = self.buckets?.borrow().get(&key)?.clone().downcast::<T>().ok()?;
        #[cfg(test)]
        crate::cache_profile::record(|c| c.hits += 1);
        Some(bucket)
    }

    /// Take a bucket out of the cache to change it. `None` if it is still used elsewhere.
    pub(crate) fn take_bucket<T: 'static>(&self, key: BucketKey) -> Option<T> {
        let bucket = self.buckets?.borrow_mut().remove(&key)?;
        Rc::try_unwrap(bucket.downcast::<T>().ok()?).ok()
    }

    /// Put back what `take_bucket` returned.
    pub(crate) fn return_bucket<T: 'static>(&self, key: BucketKey, value: T) -> Rc<T> {
        let b = Rc::new(value);
        if let Some(cache) = self.buckets {
            #[cfg(test)]
            crate::cache_profile::record(|c| c.patches += 1);
            cache.borrow_mut().insert(key, b.clone());
        }
        b
    }

    pub(super) fn store_bucket<T: 'static>(&self, key: BucketKey, value: T) -> Rc<T> {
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

/// Keep a bucket whose tile had only `features` replaced, if its next use can read them again.
pub(crate) fn keep_edited(bucket: &dyn std::any::Any, features: &[usize]) -> bool {
    #[cfg(feature = "gpu-prototype")]
    if let Some(bucket) = bucket.downcast_ref::<PointBucket>() {
        return bucket.edits.mark_stale(features);
    }
    if let Some(bucket) = bucket.downcast_ref::<FillBucket>() {
        bucket.edits.mark_stale(features)
    } else if let Some(bucket) = bucket.downcast_ref::<LineBucket>() {
        bucket.edits.mark_stale(features)
    } else {
        bucket.downcast_ref::<crate::symbol::layout::SymbolBucket>().is_some_and(|b| b.edits.mark_stale(features))
    }
}

pub(crate) fn cache_bytes(bucket: &dyn std::any::Any) -> usize {
    use crate::vec_bytes as bytes;
    #[cfg(feature = "gpu-prototype")]
    if let Some(b) = bucket.downcast_ref::<PointBucket>() {
        return b.cache_bytes();
    }
    if let Some(b) = bucket.downcast_ref::<FillBucket>() {
        b.cache_bytes()
    } else if let Some(b) = bucket.downcast_ref::<crate::symbol::layout::SymbolBucket>() {
        bytes(&b.features)
            + bytes(&b.instances)
            + bytes(&b.text)
            + bytes(&b.icon)
            + bytes(&b.line_vertices)
            + bytes(&b.demands)
            + b.spots.get().map_or(0, |s| s.cache_bytes())
            + b.quads.cache_bytes()
    } else {
        super::line::cache_bytes(bucket)
    }
}

pub(super) fn signed_area(ring: &[[f64; 2]]) -> f64 {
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
    let mut polygons = Vec::new();
    classify_paths(rings.iter().map(Vec::as_slice), max_rings, |polygon| {
        polygons.push(polygon.iter().map(|&(_, i)| i).collect());
    });
    polygons
}

/// Emit one outer ring and its holes at a time. Multipolygons in a single
/// feature can contain thousands of disjoint buildings. Reuse the same
/// (absolute area, ring index) buffer as each building goes into the mesh.
pub(super) fn classify_paths<'a>(
    rings: impl ExactSizeIterator<Item = &'a [[f64; 2]]>,
    max_rings: usize,
    mut emit: impl FnMut(&[(f64, usize)]),
) {
    if rings.len() <= 1 {
        emit(&[(0., 0)][..rings.len()]);
        return;
    }
    let mut polygon = Vec::new();
    let mut finish = |p: &mut Vec<(f64, usize)>| {
        if max_rings > 1 && p.len() > max_rings {
            crate::sort_cold_by(&mut p[1..], |a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
            p.truncate(max_rings);
        }
        emit(p);
        p.clear();
    };
    let mut ccw = None;
    for (i, ring) in rings.enumerate() {
        let area = signed_area(ring);
        if area == 0.0 {
            continue;
        }
        if *ccw.get_or_insert(area < 0.0) == (area < 0.0) && !polygon.is_empty() {
            finish(&mut polygon);
        }
        polygon.push((area.abs(), i));
    }
    if !polygon.is_empty() {
        finish(&mut polygon);
    }
}

#[test]
fn classified_polygons_keep_holes_and_apply_limits_independently() {
    let square = |x: f64, size: f64| vec![[x, x], [x + size, x], [x + size, x + size], [x, x + size]];
    let hole = |x, size| square(x, size).into_iter().rev().collect::<Vec<_>>();
    let mut rings = [
        square(0., 0.),
        square(0., 20.),
        hole(1., 2.),
        hole(4., 3.),
        hole(8., 2.),
        square(0., 0.),
        square(30., 20.),
        hole(31., 2.),
        hole(34., 3.),
        square(60., 20.),
    ];
    for _ in 0..2 {
        // The first polygon exceeds the cap. Keep the first of two equally
        // large holes. The second fits exactly and retains input order.
        assert_eq!(classify_ring_indices(&rings, 3), [vec![1, 3, 2], vec![6, 7, 8], vec![9]]);
        assert_eq!(classify_ring_indices(&rings, 0), [vec![1, 2, 3, 4], vec![6, 7, 8], vec![9]]);
        for ring in &mut rings {
            ring.reverse();
        }
    }
    // Empty input and one degenerate ring retain the single-path behavior.
    assert_eq!(classify_ring_indices(&[], 500), [Vec::<usize>::new()]);
    assert_eq!(classify_ring_indices(&rings[..1], 500), [vec![0]]);
    assert!(classify_ring_indices(&[vec![], vec![]], 500).is_empty());
}
