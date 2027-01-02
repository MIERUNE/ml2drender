//! Line layers: port of MapLibre's `LineBucket.addLine` geometry and the `line` shader.

mod atlas;
mod batch;
pub(crate) use batch::draw_batch;
mod cpu;
#[cfg(feature = "gpu-prototype")]
pub(crate) mod gpu;
mod patch;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod proptests;
mod query;
mod solid;
mod strip;
mod style;
mod tessellate;
#[cfg(test)]
mod tests;
mod tile;
mod warped;

pub(super) use atlas::Dash;
use atlas::{DashEntry, Gradient};
#[cfg(test)]
use atlas::{LINE_ATLAS_WIDTH, make_dash};
pub(crate) use cpu::draw;
pub(crate) use query::intersects;
pub(super) use query::query;
use strip::StripPainter;
pub(crate) use style::can_scroll;
#[cfg(feature = "gpu-prototype")]
pub(super) use style::dash_is_round;
use style::{LinePaint, LineStyle, PAINT_KEYS, shared_line_dims};
pub(super) use style::{PAINT_SPEC, evaluate_pad_px};
#[cfg(test)]
use tessellate::offset_distances;
use tessellate::{Builder, LineSlice, P, Vertex, add, mag, mult, overscaling, path_ranges, perp, sub, trim_path, unit};
pub(super) use tessellate::{
    COS_HALF_SHARP_CORNER, EXTRUDE_SCALE, MAX_OFFSET_MITER_LENGTH, offset_fallback, offset_near_join,
};
use tile::{FeaturePaints, LineScratch, LineTile, StrokeClip};
#[cfg(test)]
use warped::edge_anchored;

use super::coordinates::TilePoints;
use super::raster::Target;
use super::{BucketFeature, BucketKey, Ctx, EXTENT, Subset, TileFeatures, num, subset_in_tile, tilted};
use crate::expression::{
    Value,
    style::{Layout, Paint},
};
use crate::mvt::GeomType;
use crate::style::Layer;
use std::ops::Range;
use std::rc::Rc;

const POLYGON_FLAG: u32 = 1 << 31;
const UNBOUNDED_I16: [i16; 4] = [i16::MIN, i16::MIN, i16::MAX, i16::MAX];

fn pack_tile_bounds(points: impl Iterator<Item = P>) -> [i16; 4] {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for [x, y] in points {
        if !(x.is_finite() && y.is_finite()) {
            return UNBOUNDED_I16;
        }
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    if min_x > max_x {
        return UNBOUNDED_I16;
    }
    let lo = f64::from(i16::MIN);
    let hi = f64::from(i16::MAX);
    let (l, t, r, b) = (min_x.floor(), min_y.floor(), max_x.ceil(), max_y.ceil());
    if l < lo || t < lo || r > hi || b > hi {
        return UNBOUNDED_I16;
    }
    [l as i16, t as i16, r as i16, b as i16]
}

#[inline]
fn bounds_i16_overlap(a: [i16; 4], b: [f32; 4]) -> bool {
    a == UNBOUNDED_I16
        || (f32::from(a[0]) <= b[2] && b[0] <= f32::from(a[2]) && f32::from(a[1]) <= b[3] && b[1] <= f32::from(a[3]))
}

/// Ranges within a bucket, in raw points or tessellated vertices and their path starts.
#[derive(Clone, Copy)]
struct FeatureLines {
    feature: u32,
    vertices_start: u32,
    vertices_end: u32,
    lines_start: u32,
    lines_end: u32,
    /// Outward-rounded tile-coordinate AABB `[left, top, right, bottom]` (`UNBOUNDED_I16` if out of range).
    bounds: [i16; 4],
}

impl FeatureLines {
    fn new(index: usize, polygon: bool, vertices: Range<usize>, lines: Range<usize>, bounds: [i16; 4]) -> Self {
        let index = u32::try_from(index).expect("too many line features");
        assert!(index & POLYGON_FLAG == 0, "too many line features");
        Self {
            feature: index | if polygon { POLYGON_FLAG } else { 0 },
            vertices_start: u32::try_from(vertices.start).expect("too many line vertices"),
            vertices_end: u32::try_from(vertices.end).expect("too many line vertices"),
            lines_start: u32::try_from(lines.start).expect("too many line paths"),
            lines_end: u32::try_from(lines.end).expect("too many line paths"),
            bounds,
        }
    }

    #[inline]
    fn feature_index(self) -> usize {
        (self.feature & !POLYGON_FLAG) as usize
    }

    #[inline]
    fn is_polygon(self) -> bool {
        (self.feature & POLYGON_FLAG) != 0
    }
}

#[derive(Default)]
struct RawLines {
    points: TilePoints,
    /// Start index of each path relative to its feature's first point.
    path_starts: Vec<u32>,
    lines: Vec<FeatureLines>,
}

impl RawLines {
    fn paths<'a>(&'a self, fl: FeatureLines, scratch: &'a mut Vec<P>) -> impl Iterator<Item = &'a [P]> + Clone {
        let range = fl.vertices_start as usize..fl.vertices_end as usize;
        let points = self.points.slice(range, scratch);
        let starts = &self.path_starts[fl.lines_start as usize..fl.lines_end as usize];
        path_ranges(starts, points.len()).map(move |range| &points[range])
    }

    /// The paths' ranges in `points`.
    fn ranges(&self, fl: FeatureLines) -> impl Iterator<Item = Range<usize>> + Clone + '_ {
        let base = fl.vertices_start as usize;
        let starts = &self.path_starts[fl.lines_start as usize..fl.lines_end as usize];
        path_ranges(starts, fl.vertices_end as usize - base).map(move |r| base + r.start..base + r.end)
    }
}

struct TessellatedLines {
    /// Flattened vertices and per-line metadata for all features in this bucket.
    vertices: Vec<Vertex>,
    /// Parallel `(uv_x, split)` gradient coordinates (empty unless any feature has `lineMetrics`).
    gradients: Vec<(f32, u32)>,
    /// Parallel exact `linesofar` values (empty unless any vertex exceeds the 29-bit inline range).
    linesofar_f64: Vec<f64>,
    /// First vertex index of each line, relative to its feature's vertex slice.
    line_starts: Vec<u32>,
    line_scales: Vec<f64>,
    /// Built line ranges, by index into `features`.
    lines: Vec<FeatureLines>,
    /// `lineMetrics` clips of all lines; the gradient texture covers the whole tile bucket.
    clips: Vec<(f64, f64)>,
    max_line_length: f64,
    /// The vertices in the CRS of the bucket's key, from the first projected draw.
    crs: std::cell::OnceCell<CrsPoints>,
}

/// One point for each run of vertices at the same place, and where each of `lines` starts in them.
struct CrsPoints {
    points: super::CrsOffsets,
    starts: Box<[u32]>,
}

impl TessellatedLines {
    fn crs_points(&self, to_crs: impl Fn(P) -> P) -> &CrsPoints {
        self.crs.get_or_init(|| {
            let mut points = super::CrsOffsets::default();
            let starts = self.lines.iter().map(|&fl| {
                let start = points.len() as u32;
                let mut last = None;
                for v in self.slice(fl).vertices {
                    if last.replace(v.pos) != Some(v.pos) {
                        points.push(to_crs(v.pos));
                    }
                }
                start
            });
            let starts = starts.collect();
            points.shrink_to_fit();
            CrsPoints { points, starts }
        })
    }

    fn from_builder(mut b: Builder, mut lines: Vec<FeatureLines>) -> Self {
        // The bucket outlives this render. Drop the growth slack once for the whole tile.
        b.vertices.shrink_to_fit();
        b.gradients.shrink_to_fit();
        b.linesofar_f64.shrink_to_fit();
        b.line_starts.shrink_to_fit();
        b.line_scales.shrink_to_fit();
        b.clips.shrink_to_fit();
        lines.shrink_to_fit();
        Self {
            vertices: b.vertices,
            gradients: b.gradients,
            linesofar_f64: b.linesofar_f64,
            line_starts: b.line_starts,
            line_scales: b.line_scales,
            lines,
            clips: b.clips,
            max_line_length: b.max_line_length,
            crs: Default::default(),
        }
    }

    fn slice(&self, fl: FeatureLines) -> LineSlice<'_> {
        let range = fl.vertices_start as usize..fl.vertices_end as usize;
        LineSlice {
            vertices: &self.vertices[range.clone()],
            gradients: if self.gradients.is_empty() { &[] } else { &self.gradients[range.clone()] },
            linesofar_f64: if self.linesofar_f64.is_empty() { &[] } else { &self.linesofar_f64[range] },
            line_starts: &self.line_starts[fl.lines_start as usize..fl.lines_end as usize],
            line_scales: &self.line_scales[fl.lines_start as usize..fl.lines_end as usize],
            bounds: fl.bounds,
        }
    }
}

enum LineGeom {
    /// Compact raw polylines for thin-line segment rasterization; promoted in-place
    /// to `Tessellated` only if a draw needs triangles (thick, dashed, pattern, gradient,
    /// offset, or warped projection).
    Raw(RawLines),
    Tessellated(TessellatedLines),
}

/// A line layer's features in one tile (`LineBucket`).
pub(super) struct LineBucket {
    features: Vec<BucketFeature>,
    geom: std::cell::RefCell<LineGeom>,
    overscaling: f64,
    bounds: [f64; 4],
    pub(super) edits: super::patch::Edits,
}

impl super::GeometryBucket for LineBucket {
    fn bounds(&self) -> [f64; 4] {
        self.bounds
    }
}

pub(super) fn cache_bytes(bucket: &dyn std::any::Any) -> usize {
    use crate::vec_bytes as bytes;
    let b = bucket.downcast_ref::<LineBucket>().expect("unsupported replay bucket");
    bytes(&b.features)
        + match &*b.geom.borrow() {
            LineGeom::Raw(g) => g.points.cache_bytes() + bytes(&g.path_starts) + bytes(&g.lines),
            LineGeom::Tessellated(g) => {
                bytes(&g.vertices)
                    + bytes(&g.gradients)
                    + bytes(&g.linesofar_f64)
                    + bytes(&g.line_starts)
                    + bytes(&g.line_scales)
                    + bytes(&g.lines)
                    + bytes(&g.clips)
                    + g.crs.get().map_or(0, |c| c.points.cache_bytes() + std::mem::size_of_val(&*c.starts))
            }
        }
}

/// `line-join`, `line-cap`, `line-miter-limit` and `line-round-limit`.
struct Joints(Value, Value, f64, f64);

impl Joints {
    const KEYS: [Layout; 4] = [Layout::LineJoin, Layout::LineCap, Layout::LineMiterLimit, Layout::LineRoundLimit];

    fn is_shared(layer: &Layer) -> bool {
        Self::KEYS.iter().all(|&k| layer.layout(k).is_feature_constant())
    }

    /// The joints of all features, if they have the same.
    fn shared(layer: &Layer, ctx: &Ctx, tile: &crate::tile::RenderTile) -> Option<Self> {
        Self::is_shared(layer).then(|| Self::new(layer, ctx, None, tile))
    }

    fn new(layer: &Layer, ctx: &Ctx, f: Option<&BucketFeature>, tile: &crate::tile::RenderTile) -> Self {
        let [join, cap, miter, round] = Self::KEYS.map(|k| ctx.layout(layer, k, f, tile));
        Self(join, cap, num(&miter), num(&round))
    }

    fn add_line(&self, b: &mut Builder, path: &[P], is_polygon: bool, overscaling: f64) {
        let Self(join, cap, miter, round) = self;
        let (join, cap) = (join.as_str().unwrap_or("miter"), cap.as_str().unwrap_or("butt"));
        b.add_line(path, is_polygon, join, cap, *miter, *round, overscaling);
    }
}

/// The cached bucket of a tile, with the edits since it was last used.
fn cached_lines(layer: &Layer, ctx: &Ctx, tf: &TileFeatures) -> Option<Rc<LineBucket>> {
    let bucket = tf.cached_geometry::<LineBucket>(layer, ctx, 0.0, false)?;
    if !bucket.edits.is_stale() {
        return Some(bucket);
    }
    drop(bucket);
    // Only buckets under this key are kept for edits.
    let key = BucketKey::in_tile(layer, ctx, &tf.tile);
    let bucket = tf.take_bucket::<LineBucket>(key)?.patched(layer, ctx, tf)?;
    Some(tf.return_bucket(key, bucket))
}

/// Check for empty tiles before paint and dash setup. On a miss the CPU can still
/// skip a transparent layer or choose raw lines before starting a filter pass.
struct LineLookup<'a> {
    layer: &'a Layer,
    ctx: &'a Ctx<'a>,
    tf: &'a TileFeatures<'a>,
    cached: Option<Rc<LineBucket>>,
}

impl<'a> LineLookup<'a> {
    fn new(layer: &'a Layer, ctx: &'a Ctx<'a>, tf: &'a TileFeatures<'a>) -> Option<Self> {
        let cached = cached_lines(layer, ctx, tf);
        if cached.as_deref().is_some_and(LineBucket::is_empty) {
            return None;
        }
        if cached.is_none() && ctx.known_empty(layer, tf.tile) {
            tf.store_geometry(layer, ctx, 0.0, false, LineBucket::empty(&tf.tile));
            return None;
        }
        Some(Self { layer, ctx, tf, cached })
    }

    fn bucket(self, prefer_raw: impl FnOnce() -> bool) -> Option<Rc<LineBucket>> {
        let Self { layer, ctx, tf, cached } = self;
        if cached.is_some() {
            return cached;
        }
        let bucket = tf.store_geometry(layer, ctx, 0.0, false, LineBucket::new(layer, ctx, tf, prefer_raw()));
        (!bucket.is_empty()).then_some(bucket)
    }
}

impl LineBucket {
    /// Whether every line is outside an area in tile units.
    fn outside(&self, area: [f32; 4]) -> bool {
        let [x0, y0, x1, y1] = self.bounds;
        let bounds = [(x0 as f32).next_down(), (y0 as f32).next_down(), (x1 as f32).next_up(), (y1 as f32).next_up()];
        x0 <= x1 && !super::bounds_overlap(bounds, area)
    }

    fn is_empty(&self) -> bool {
        match &*self.geom.borrow() {
            LineGeom::Raw(raw) => raw.lines.is_empty(),
            LineGeom::Tessellated(tess) => tess.lines.is_empty(),
        }
    }

    fn ensure_tessellated(&self, layer: &Layer, ctx: &Ctx, tile: &crate::tile::RenderTile) {
        let mut geom = self.geom.borrow_mut();
        if matches!(&*geom, LineGeom::Tessellated(_)) {
            return;
        }
        let LineGeom::Raw(raw) = std::mem::replace(&mut *geom, LineGeom::Raw(RawLines::default())) else {
            unreachable!();
        };
        let joints = Joints::new(layer, ctx, None, tile);
        let mut b = Builder::default();
        let mut lines = Vec::with_capacity(raw.lines.len());
        let mut unpacked = Vec::new();
        for fl in &raw.lines {
            let vertices_start = b.vertices.len();
            let lines_start = b.line_starts.len();
            b.vertex_base = vertices_start;
            for path in raw.paths(*fl, &mut unpacked) {
                joints.add_line(&mut b, path, fl.is_polygon(), self.overscaling);
            }
            if b.vertices.len() > vertices_start {
                lines.push(FeatureLines::new(
                    fl.feature_index(),
                    fl.is_polygon(),
                    vertices_start..b.vertices.len(),
                    lines_start..b.line_starts.len(),
                    fl.bounds,
                ));
            }
        }
        drop(raw);
        *geom = LineGeom::Tessellated(TessellatedLines::from_builder(b, lines));
    }

    fn empty(tile: &crate::tile::RenderTile) -> Self {
        Self {
            features: Vec::new(),
            geom: std::cell::RefCell::new(LineGeom::Raw(RawLines::default())),
            overscaling: overscaling(tile),
            edits: super::patch::Edits::new(false),
            bounds: super::point_bounds(std::iter::empty()),
        }
    }

    fn new(layer: &Layer, ctx: &Ctx, tf: &TileFeatures, prefer_raw: bool) -> Self {
        Self::of(ctx.geometry_selection(layer, tf, "line-sort-key"), layer, ctx, tf, prefer_raw)
    }

    fn of(
        selection: super::bucket::GeometrySelection,
        layer: &Layer,
        ctx: &Ctx,
        tf: &TileFeatures,
        prefer_raw: bool,
    ) -> Self {
        if selection.len() == 0 {
            return Self::empty(&tf.tile);
        }
        let per_feature = selection.per_feature();
        let selected_lines = || {
            (0..selection.len()).filter_map(|i| {
                let index = selection.index(i);
                let f = &tf.layer.features[index];
                matches!(f.ty, GeomType::LineString | GeomType::Polygon).then_some((i, index, f))
            })
        };
        let mut first = None;
        let mut paths = super::BucketPaths::default();
        let loader = super::BucketPaths::loader(ctx, tf, super::Granularity::Line);
        let overscaling = overscaling(&tf.tile);
        let shared = Joints::shared(layer, ctx, &tf.tile);
        let edits = super::patch::Edits::new(
            per_feature && ctx.transform.warp().is_none() && layer.layout(Layout::LineSortKey).is_constant(),
        );

        // Raw polylines avoid `Builder::add_line` and store ~10× less memory when no feature
        // carries `lineMetrics` clips (which `line-gradient` needs during tessellation).
        let raw_count = if prefer_raw && shared.is_some() {
            selected_lines().try_fold(0, |count, (_, _, f)| {
                (!f.properties.contains_key(crate::geojson::CLIP_START)).then_some(count + 1)
            })
        } else {
            None
        };

        if let Some(count) = raw_count {
            let mut points = Vec::new();
            let mut path_starts = Vec::with_capacity(count);
            let mut lines = Vec::with_capacity(count);
            // Densifying has projected most points. Keep them for the first draw, unless a cubic
            // stood in for the projection.
            let warp = ctx.transform.warp().filter(|w| !w.is_globe() && ctx.tile_cubic(w, &tf.tile).is_none());
            let project = warp.map(|w| Ctx::tile_projector(w, &tf.tile));
            let mut crs = super::CrsOffsets::default();
            for (i, index, f) in selected_lines() {
                let is_polygon = f.ty == GeomType::Polygon;
                let points_start = points.len();
                let paths_start = path_starts.len();
                paths.load_with_loader(tf, index, None, &loader);
                for (k, line) in paths.iter().enumerate() {
                    if let Some(range) = trim_path(line, is_polygon) {
                        if let Some(project) = &project {
                            for (&q, &p) in paths.path_crs(k)[range.clone()].iter().zip(&line[range.clone()]) {
                                crs.push(if q == super::UNPROJECTED { project(p) } else { q });
                            }
                        }
                        path_starts
                            .push(u32::try_from(points.len() - points_start).expect("too many line points in feature"));
                        points.extend_from_slice(&line[range]);
                    }
                }
                if points.len() > points_start {
                    let bounds = pack_tile_bounds(points[points_start..].iter().copied());
                    first.get_or_insert(i);
                    lines.push(FeatureLines::new(
                        if per_feature { i } else { 0 },
                        is_polygon,
                        points_start..points.len(),
                        paths_start..path_starts.len(),
                        bounds,
                    ));
                }
            }
            let features = selection.finish(ctx, layer, tf, first);
            let bounds = super::point_bounds(points.iter());
            path_starts.shrink_to_fit();
            lines.shrink_to_fit();
            let raw = RawLines { points: TilePoints::new(points, warp.map(|_| crs)), path_starts, lines };
            return Self { features, geom: std::cell::RefCell::new(LineGeom::Raw(raw)), overscaling, bounds, edits };
        }

        let mut b = Builder::default();
        let mut lines = Vec::new();
        for (i, index, f) in selected_lines() {
            let props = &f.properties;
            b.clip = match (props.get(crate::geojson::CLIP_START), props.get(crate::geojson::CLIP_END)) {
                (Some(s), Some(e)) => Some((num(&s.to_value()), num(&e.to_value()))),
                _ => None,
            };
            b.line_length = f.geometry.line_length();
            let local;
            let joints = match &shared {
                Some(joints) => joints,
                None => {
                    let super::bucket::GeometrySelection::Prepared { features, .. } = &selection else {
                        unreachable!("feature-dependent line layout requires prepared features");
                    };
                    local = Joints::new(layer, ctx, Some(&features[i]), &tf.tile);
                    &local
                }
            };
            let vertices_start = b.vertices.len();
            let lines_start = b.line_starts.len();
            b.vertex_base = vertices_start;
            paths.load_with_loader(tf, index, None, &loader);
            #[cfg_attr(not(feature = "gpu-prototype"), allow(clippy::unused_enumerate_index))]
            for (_k, line) in paths.iter().enumerate() {
                #[cfg(feature = "gpu-prototype")]
                (b.lead = paths.leads.get(_k).copied());
                joints.add_line(&mut b, line, f.ty == GeomType::Polygon, overscaling);
            }
            if b.vertices.len() > vertices_start {
                let bounds = pack_tile_bounds(b.vertices[vertices_start..].iter().map(|v| v.pos));
                first.get_or_insert(i);
                lines.push(FeatureLines::new(
                    if per_feature { i } else { 0 },
                    f.ty == GeomType::Polygon,
                    vertices_start..b.vertices.len(),
                    lines_start..b.line_starts.len(),
                    bounds,
                ));
            }
        }
        let features = selection.finish(ctx, layer, tf, first);
        Self {
            features,
            bounds: super::point_bounds(b.vertices.iter().map(|v| &v.pos)),
            geom: std::cell::RefCell::new(LineGeom::Tessellated(TessellatedLines::from_builder(b, lines))),
            overscaling,
            edits,
        }
    }
}

// Apply the GL JS query offset at the intersection of neighboring offset
// segments. Keep endpoints on their own normal and ignore repeated vertices.
fn offset_path(points: impl Iterator<Item = P>, offset: f64) -> impl Iterator<Item = (P, P)> {
    let mut last = None;
    let mut points = points.filter(move |&p| last.replace(p) != Some(p)).peekable();
    let mut incoming = [0., 0.];
    std::iter::from_fn(move || {
        let point = points.next()?;
        if offset == 0. {
            return Some((point, [0., 0.]));
        }
        let outgoing = points.peek().map_or([0., 0.], |&p| perp(unit(sub(p, point))));
        let sum = add(incoming, outgoing);
        incoming = outgoing;
        let len = mag(sum);
        let normal = if len == 0. { [0., 0.] } else { mult(sum, 1. / len) };
        let dot = normal[0] * outgoing[0] + normal[1] * outgoing[1];
        Some((point, mult(normal, if dot == 0. { offset } else { offset / dot })))
    })
}

enum LineCapture<'a> {
    Query(&'a mut crate::FeatureIndex, f64),
    #[cfg(feature = "scene-capture")]
    Scene(&'a mut crate::Scene, [u8; 4], f64, [usize; 4]),
}

impl LineCapture<'_> {
    fn push(&mut self, path: impl Iterator<Item = Option<P>>) {
        match self {
            Self::Query(index, radius) => index.line_path(path, *radius),
            #[cfg(feature = "scene-capture")]
            Self::Scene(scene, color, width, clip) => scene.push_line(*color, *width, path, *clip),
        }
    }
}

/// Project the source paths for picking and scene capture. Reuse scratch across a tile.
struct CapturePaths<'a> {
    ctx: &'a Ctx<'a>,
    tile: &'a crate::tile::RenderTile,
    tr: P,
    // The z0 cut is in tile units, including on wrapped copies of the world.
    range: Option<([f64; 2], f64)>,
    rotations: Option<Rc<super::RotationGrid>>,
    // Tile position, screen position and offset in CSS pixels.
    points: Vec<(P, P, P)>,
    turns: Vec<(f64, f64)>,
}

impl<'a> CapturePaths<'a> {
    fn new(ctx: &'a Ctx<'a>, tile: &'a crate::tile::RenderTile, tr: P) -> Self {
        let range = ctx.transform.warp().and_then(|w| w.world_range(tile)).map(|r| (r, EXTENT / ctx.tile_px(tile)));
        Self { ctx, tile, tr, range, rotations: None, points: Vec::new(), turns: Vec::new() }
    }

    fn path(&mut self, path: impl Iterator<Item = P>, offset: f64, out: &mut LineCapture) {
        let Self { ctx, tile, tr, range, rotations, points, turns } = self;
        let transform = ctx.transform;
        let to_world = ctx.tile_to_world(tile);
        let globe = transform.warp().filter(|w| w.is_globe());
        // A globe's tile masks keep hits on the two sides of the antimeridian apart.
        let range = range.filter(|_| globe.is_none() || !matches!(out, LineCapture::Query(..)));
        let inside = |p: P, dx: f64| range.is_none_or(|([lo, hi], k)| (lo..=hi).contains(&(p[0] + dx * k)));
        let tr = *tr;
        let path = offset_path(path, offset);
        if transform.is_projected() && globe.is_none() && (offset != 0. || tr != [0., 0.]) {
            // Like StripPainter::project_warped, turn the offset with the line and the
            // translation with the map. Both lengths are measured on the output.
            let grid = rotations.get_or_insert_with(|| ctx.rotations(tile));
            let translate = |p| strip::screen_translation(tr, grid, p);
            let dpr = transform.pixel_ratio;
            if offset == 0. {
                out.push(path.map(|(p, _)| {
                    let screen = transform.on_map(to_world(p))?;
                    inside(p, tr[0]).then(|| add(screen, mult(translate(p), dpr)))
                }));
                return;
            }
            points.clear();
            points.extend(path.map(|(p, delta)| (p, transform.on_map(to_world(p)).unwrap_or([f64::NAN; 2]), delta)));
            strip::line_rotations(points, grid, turns);
            out.push(points.iter().zip(turns.iter()).map(|(&(p, screen, delta), &turn)| {
                inside(p, tr[0] + delta[0]).then(|| strip::shifted_point(screen, delta, turn, translate(p), dpr))
            }));
            return;
        }
        let place = |(p, delta): (P, P)| {
            let w = to_world(p);
            let shift = if let Some(warp) = globe
                && delta != [0., 0.]
            {
                let correction = warp.globe_pitched_correction(mult(w, 1. / transform.world_size));
                add(tr, mult(delta, correction))
            } else {
                add(tr, delta)
            };
            inside(p, shift[0]).then(|| add(w, shift))
        };
        let Some(warp) = globe.filter(|warp| warp.tilt().is_some()) else {
            out.push(path.map(|p| transform.on_map(place(p)?)));
            return;
        };
        // A segment that goes on behind a tilted camera or the horizon shows up to there.
        let mut last: Option<tilted::Corner<0>> = None;
        out.push(path.flat_map(|p| {
            let world = place(p);
            let corner = world.and_then(|w| {
                let (clip, inside) = warp.globe_clip_at(mult(w, 1. / transform.world_size))?;
                Some(tilted::Corner { clip, inside, vary: [] })
            });
            let end = last.zip(corner).and_then(|(a, b)| match (a.shows(), b.shows()) {
                (true, false) => a.last_shown(&b),
                (false, true) => b.last_shown(&a),
                _ => None,
            });
            last = corner;
            let end = end.map(|c| Some(warp.globe_clip_to_screen(c.clip)));
            end.into_iter().chain([world.and_then(|w| transform.on_map(w))])
        }));
    }

    fn feature(&mut self, geom: &LineGeom, fl: FeatureLines, offset: f64, unpacked: &mut Vec<P>, mut out: LineCapture) {
        match geom {
            LineGeom::Raw(raw) => {
                for path in raw.paths(fl, unpacked) {
                    self.path(path.iter().copied(), offset, &mut out);
                }
            }
            LineGeom::Tessellated(tess) => {
                for path in tess.slice(fl).source_paths() {
                    self.path(path, offset, &mut out);
                }
            }
        }
    }
}

impl LineGeom {
    fn lines(&self) -> &[FeatureLines] {
        match self {
            Self::Raw(raw) => &raw.lines,
            Self::Tessellated(tess) => &tess.lines,
        }
    }
}

/// How many colors a row of a gradient has. `max_zooms` are those of the source and of the map.
fn gradient_width(
    layer: &Layer,
    tile: &crate::tile::RenderTile,
    tess: &TessellatedLines,
    (source, map): (u8, f64),
) -> usize {
    if !layer.paint(Paint::LineGradient).is_step() {
        return 256;
    }
    let z = tile.canonical.z;
    let overzoom = if z == source { 2f64.powf(map - z as f64).ceil() } else { 1.0 };
    let coverage = tess.max_line_length / EXTENT * 1024.0 * overzoom;
    (coverage.max(1.0) as u64).next_power_of_two().clamp(256, MAX_TEXTURE_SIZE) as usize
}

const MAX_TEXTURE_SIZE: u64 = 16384;
