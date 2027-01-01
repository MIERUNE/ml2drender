//! Line layers: port of MapLibre's `LineBucket.addLine` geometry and the `line` shader.

mod atlas;
#[cfg(feature = "gpu-prototype")]
mod gpu;
#[cfg(feature = "gpu-prototype")]
pub(crate) use gpu::{dash_rows, gpu_lines, stroke};
mod patch;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod proptests;
mod solid;
mod strip;
mod style;
mod tessellate;
mod tile;
mod warped;

pub(super) use atlas::Dash;
use atlas::{DashEntry, Gradient};
#[cfg(test)]
use atlas::{LINE_ATLAS_WIDTH, make_dash};
use strip::StripPainter;
#[cfg(feature = "gpu-prototype")]
pub(super) use style::dash_is_round;
use style::{LinePaint, LineStyle, PAINT_KEYS};
#[cfg(test)]
use tessellate::offset_distances;
use tessellate::{Builder, LineSlice, P, Vertex, add, mag, mult, overscaling, path_ranges, perp, sub, trim_path, unit};
pub(super) use tessellate::{EXTRUDE_SCALE, MAX_OFFSET_MITER_LENGTH, offset_fallback, offset_near_join};
use tile::{FeaturePaints, LineScratch, LineTile, StrokeClip};
#[cfg(test)]
use warped::edge_anchored;

use super::coordinates::TilePoints;
use super::raster::Target;
use super::{BucketFeature, BucketKey, Ctx, EXTENT, Subset, TileFeatures, num, subset_in_tile};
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

    /// The joints of all features, if they have the same.
    fn shared(layer: &Layer, ctx: &Ctx, tile: &crate::tile::RenderTile) -> Option<Self> {
        Self::KEYS.iter().all(|&k| layer.layout(k).is_feature_constant()).then(|| Self::new(layer, ctx, None, tile))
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
        let selection = ctx.geometry_selection(layer, tf, "line-sort-key");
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
        out.push(path.map(|(p, delta)| {
            let w = to_world(p);
            let shift = if let Some(warp) = globe
                && delta != [0., 0.]
            {
                let correction = warp.globe_pitched_correction(mult(w, 1. / transform.world_size));
                add(tr, mult(delta, correction))
            } else {
                add(tr, delta)
            };
            if !inside(p, shift[0]) {
                return None;
            }
            transform.on_map(add(w, shift))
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

impl LineBucket {
    // Index each source path once before any thin-line drawing or fallback.
    // Tessellation can insert extra vertices at sharp corners and round joins.
    #[allow(clippy::too_many_arguments)]
    fn capture(
        &self,
        index: &mut crate::FeatureIndex,
        layer: &Layer,
        ctx: &Ctx,
        tf: &TileFeatures,
        tr: P,
        shared: Option<LinePaint>,
        subset: Subset,
    ) {
        index.begin_tile(tf.mask);
        let transform = ctx.transform;
        index.line_plane(transform.warp().and_then(|warp| warp.plane()));
        let mut paths = CapturePaths::new(ctx, &tf.tile, tr);
        let transitioning = ctx.has_paint_transition(layer.index);
        let const_dim = |key| {
            (!transitioning && layer.paint(key).is_feature_constant())
                .then(|| num(&ctx.paint(layer, key, None, &tf.tile)))
        };
        let const_width = shared.map(|p| p.width).or_else(|| const_dim(Paint::LineWidth));
        let const_gap = shared.map(|p| p.gap).or_else(|| const_dim(Paint::LineGapWidth));
        let const_offset = shared.map(|p| p.offset).or_else(|| const_dim(Paint::LineOffset));
        let dimensions = |f: &BucketFeature| {
            let width = const_width.unwrap_or_else(|| num(&ctx.paint(layer, Paint::LineWidth, Some(f), &tf.tile)));
            let gap = const_gap.unwrap_or_else(|| num(&ctx.paint(layer, Paint::LineGapWidth, Some(f), &tf.tile)));
            let offset = const_offset.unwrap_or_else(|| num(&ctx.paint(layer, Paint::LineOffset, Some(f), &tf.tile)));
            let half = if gap > 0. { gap / 2. + width } else { width / 2. };
            (if width > 0. { half * transform.pixel_ratio } else { 0. }, offset)
        };
        let geom = self.geom.borrow();
        let lines = geom.lines();
        let mut unpacked = Vec::new();
        let mut add_feature = |fl: FeatureLines| {
            let f = &self.features[fl.feature_index()];
            let (radius, offset) = dimensions(f);
            paths.feature(&geom, fl, offset, &mut unpacked, LineCapture::Query(index, radius));
            index.finish_feature(tf, f);
        };
        let Some(subset) = subset else {
            return lines.iter().copied().for_each(add_feature);
        };
        for (_, source_index) in subset {
            if let Ok(feature) = self.features.binary_search_by_key(source_index, |f| f.index)
                && let Ok(i) = lines.binary_search_by_key(&feature, |fl| fl.feature_index())
            {
                add_feature(lines[i]);
            }
        }
    }

    #[cfg(feature = "scene-capture")]
    #[allow(clippy::too_many_arguments)]
    fn capture_scene(
        &self,
        scene: &mut crate::Scene,
        layer: &Layer,
        ctx: &Ctx,
        tf: &TileFeatures,
        tr: P,
        shared: Option<LinePaint>,
        clip: [usize; 4],
    ) {
        let mut paths = CapturePaths::new(ctx, &tf.tile, tr);
        let mut unpacked = Vec::new();
        let geom = self.geom.borrow();
        for &fl in geom.lines() {
            let f = &self.features[fl.feature_index()];
            let Some(lp) = shared.or_else(|| LinePaint::new(layer, ctx, Some(f), &tf.tile)) else { continue };
            let width = lp.width * ctx.transform.pixel_ratio;
            let out = LineCapture::Scene(scene, crate::scene::rgba8(lp.c), width, clip);
            paths.feature(&geom, fl, lp.offset, &mut unpacked, out);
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

fn shared_line_dims(layer: &Layer, ctx: &Ctx) -> Option<LinePaint> {
    (!ctx.has_paint_transition(layer.index)
        && [Paint::LineWidth, Paint::LineGapWidth, Paint::LineOffset]
            .iter()
            .all(|&k| layer.paint(k).is_feature_constant()))
    .then(|| {
        let dummy = super::dummy_tile();
        LinePaint {
            opacity: 1.0,
            width: num(&ctx.paint(layer, Paint::LineWidth, None, &dummy)),
            gap: num(&ctx.paint(layer, Paint::LineGapWidth, None, &dummy)),
            offset: num(&ctx.paint(layer, Paint::LineOffset, None, &dummy)),
            blur: 0.0,
            c: [0.0; 4],
        }
    })
}

pub(super) fn query_line(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    subset: Subset,
    index: &mut crate::FeatureIndex,
) {
    let shared_dims = shared_line_dims(layer, ctx);
    for tf in tiles {
        let subset = subset_in_tile(subset, tf.tile);
        if subset.is_some_and(<[_]>::is_empty) {
            continue;
        }
        let tile_clip = tf.mask.rectangle_clip(clip).unwrap_or(clip);
        if tile_clip[0] >= tile_clip[2] || tile_clip[1] >= tile_clip[3] {
            continue;
        }
        let cached = cached_lines(layer, ctx, tf);
        if cached.as_deref().is_some_and(LineBucket::is_empty) {
            continue;
        }
        if cached.is_none() && ctx.known_empty(layer, tf.tile) {
            tf.store_geometry(layer, ctx, 0.0, false, LineBucket::empty(&tf.tile));
            continue;
        }
        let bucket = match cached {
            Some(bucket) => bucket,
            None => {
                let bucket = tf.store_geometry(layer, ctx, 0.0, false, LineBucket::new(layer, ctx, tf, true));
                if bucket.is_empty() {
                    continue;
                }
                bucket
            }
        };
        let tr = ctx.translate(layer, "line", &tf.tile);
        bucket.capture(index, layer, ctx, tf, tr, shared_dims, subset);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn draw_line(
    target: &mut Target,
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    source_maxzoom: u8,
    map_max_zoom: f64,
    has_gradient: bool,
    has_pattern: bool,
    mut queries: Option<&mut crate::FeatureIndex>,
    mut pad_hint: Option<super::PaintPadHint<'_>>,
    #[cfg(feature = "scene-capture")] mut scene: Option<&mut crate::Scene>,
) {
    if let Some(index) = &mut queries {
        index.begin_layer(layer, target.clip);
    }
    let style = LineStyle::new(layer, ctx, target, has_gradient, has_pattern);
    let env = ctx.eval_environment(ctx.transform.zoom);
    let mut scan = None;
    let mut dashes = Vec::new();
    let mut scratch = LineScratch::default();
    for tf in tiles {
        let (clip, mask) = match tf.mask.rectangle_clip(target.clip) {
            Some(clip) => (clip, None),
            None => (tf.mask.bounding_clip(target.clip), Some(tf.mask)),
        };
        if clip[0] >= clip[2] || clip[1] >= clip[3] {
            continue;
        }
        // An empty layout stays empty until its bucket is invalidated. Skip
        // translation, paint, dash textures and thin-line setup on that tile.
        let cached = cached_lines(layer, ctx, tf);
        if cached.as_deref().is_some_and(LineBucket::is_empty) {
            continue;
        }
        // The group's filter pass may already show that no feature matches. Do not start one here:
        // a transparent layer below never needs it.
        if cached.is_none() && ctx.known_empty(layer, tf.tile) {
            tf.store_geometry(layer, ctx, 0.0, false, LineBucket::empty(&tf.tile));
            continue;
        }
        let shared = if style.shared_paint { style.paint(None, &tf.tile) } else { None };
        let transparent = style.shared_paint && shared.is_none();
        if transparent && queries.is_none() {
            continue;
        }
        let tile = LineTile::new(&style, tf, (clip, mask), shared, &mut dashes);
        let bucket = match cached {
            Some(bucket) => bucket,
            None => {
                let bucket = LineBucket::new(layer, ctx, tf, tile.prefers_raw(&style));
                let bucket = tf.store_geometry(layer, ctx, 0.0, false, bucket);
                if bucket.is_empty() {
                    continue;
                }
                bucket
            }
        };
        if let Some(index) = &mut queries {
            bucket.capture(index, layer, ctx, tf, tile.tr, shared.or(style.shared_dims), None);
        }
        if matches!(style.const_pattern, Some(None)) {
            continue;
        }
        #[cfg(feature = "scene-capture")]
        if let Some(scene) = scene.as_deref_mut()
            && !transparent
        {
            // A data-driven dash is unresolved here and may differ by feature.
            if has_pattern || has_gradient || tile.dash != Some(None) {
                scene.require_raster(layer.index);
            } else {
                bucket.capture_scene(scene, layer, ctx, tf, tile.tr, shared, clip);
            }
        }
        if transparent {
            continue;
        }
        if let Some(painter) = &tile.painter {
            tile.draw_shared(painter, target, style.dpr, &bucket, &mut scratch);
            continue;
        }
        // Start on the first drawable tile and reuse the scan at this paint zoom.
        if !style.shared_paint && !style.transitioning && scan.is_none() {
            let plan = layer.line_plan.get_or_init(|| Rc::new(layer.property_plan(PAINT_KEYS)));
            scan = Some(super::PaintScan::new(ctx, layer, plan, &env));
        }
        let stroke_clip = StrokeClip::new(&style, &tile, pad_hint.as_ref());
        let mut paints = FeaturePaints::new(&style, &tile, &stroke_clip, scan.as_mut(), pad_hint.as_mut());
        if stroke_clip.skips_bucket(&bucket) {
            continue;
        }
        let Some(from) = tile.draw_raw(target, &bucket, &mut paints, &mut dashes, &mut scratch) else { continue };
        bucket.ensure_tessellated(layer, ctx, &tf.tile);
        let gradient_width =
            |tess: &TessellatedLines| gradient_width(layer, &tf.tile, tess, (source_maxzoom, map_max_zoom));
        draw_tessellated(target, &style, &tile, &bucket, from, &mut paints, gradient_width, &mut dashes, &mut scratch);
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

/// Draw the features of a tessellated bucket, starting with `from`.
#[allow(clippy::too_many_arguments)]
fn draw_tessellated(
    target: &mut Target,
    style: &LineStyle,
    tile: &LineTile,
    bucket: &LineBucket,
    from: usize,
    paints: &mut FeaturePaints,
    gradient_width: impl Fn(&TessellatedLines) -> usize,
    dashes: &mut Vec<DashEntry>,
    scratch: &mut LineScratch,
) {
    let LineStyle { layer, ctx, dpr, .. } = *style;
    let tf = tile.tf;
    let geom = &*bucket.geom.borrow();
    let LineGeom::Tessellated(tess) = geom else { unreachable!() };
    let gradient = style.has_gradient.then(|| Gradient::new(layer, ctx, &tess.clips, gradient_width(tess)));
    let strips = StripPainter::new(style, tile, target.clip, ctx.tile_to_world(&tf.tile), gradient);
    let mut cached_rotations: Option<Rc<super::RotationGrid>> = None;
    let mut get_rotations = || Rc::clone(cached_rotations.get_or_insert_with(|| ctx.rotations(&tf.tile)));
    let warped = tile.warped.as_ref();
    let crs = warped.filter(|w| tile.quad.is_none() && w.cacheable).map(|w| tess.crs_points(|p| w.to_crs(p)));
    for (i, &fl) in tess.lines.iter().enumerate().skip(from) {
        let f = &bucket.features[fl.feature_index()];
        let Some(values) = paints.visible(fl, f) else { continue };
        let dash = tile.dash.unwrap_or_else(|| style.dash(dashes, Some(f), &tf.tile)).map(|i| dashes[i].texture());
        match dash {
            None => {
                if let Some(layout) = tile.feature_layout(style, f)
                    && let Some(painter) = style.thin_painter(values, layout, true, &tf.tile, tile.clip)
                {
                    tile.draw_thin(&painter, target, geom, i, scratch);
                    continue;
                }
            }
            Some(texture) => {
                if let Some(affine) = tile.affine
                    && values.width * dpr <= 3.0
                    && let Some(layout) = tile.feature_layout(style, f)
                    && layout.cap != super::line_segment::Cap::Square
                    && let Some(painter) = style.thin_painter(values, layout, false, &tf.tile, tile.clip)
                {
                    // Keep the tessellated distances for the atlas, including tile-edge restarts.
                    let width = style.dash_width(f, &tf.tile, values.width);
                    let gamma = (1.0 / dpr / texture.length) as f32;
                    let dash = (!texture.is_solid(gamma, width as f32)).then_some(super::line_segment::DashPaint {
                        texture,
                        gamma: gamma / width as f32,
                        scale: strips.tileratio / texture.length / width,
                    });
                    tile.draw_thin_strip(&painter, target, affine, tess, fl, dash, &mut scratch.segments);
                    continue;
                } else if let Some(quad) = tile.quad
                    && tile.thin_warp
                    && texture.length > 0.0
                    && values.width * dpr <= 3.0
                    && let Some(layout) = tile.feature_layout(style, f)
                    && layout.cap != super::line_segment::Cap::Square
                    && let Some(painter) = style.thin_painter(values, layout, false, &tf.tile, tile.clip)
                {
                    let width = style.dash_width(f, &tf.tile, values.width);
                    let dash = style.projected_dash(texture, width);
                    if tile.draw_quad_paths(
                        &painter,
                        target,
                        quad,
                        tess.slice(fl).source_paths(),
                        fl.is_polygon(),
                        dash,
                        &mut scratch.segments,
                        &mut scratch.vertices,
                    ) {
                        continue;
                    }
                }
            }
        }
        let warped =
            warped.map(|_| (&mut get_rotations, crs.map(|c| c.points.iter(c.starts[i] as usize..c.points.len()))));
        strips.draw(target, &mut scratch.vertices, f, values, dash, tess.slice(fl), warped);
    }
}

const MAX_TEXTURE_SIZE: u64 = 16384;

#[cfg(test)]
mod tests {
    use super::super::raster;
    use super::*;

    #[test]
    fn strokes_too_large_to_shade_leave_the_background() {
        use crate::{Renderer, View};
        use serde_json::json;
        for paint in [
            json!({"line-width": 1e39}),
            json!({"line-width": 1e100}),
            json!({"line-width": 1e100, "line-dasharray": [2, 1]}),
            json!({"line-gap-width": 1e100}),
            json!({"line-blur": 1e100}),
        ] {
            let style = json!({"version":8,
                "sources":{"s":{"type":"geojson","data":{"type":"LineString","coordinates":[[-20,0],[20,0]]}}},
                "layers":[{"id":"bg","type":"background","paint":{"background-color":"white"}},
                    {"id":"line","type":"line","source":"s","layout":{"line-cap":"square"},"paint":paint}]});
            let pixels = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 32)).unwrap().render().unwrap();
            assert!(pixels.iter().all(|&channel| channel == 255), "{paint}");
        }
    }

    #[test]
    fn long_dash_restarts_at_a_straight_vertex() {
        use crate::{Renderer, View};
        use serde_json::json;
        let mut points = Vec::new();
        for (x, y) in [(76, 64), (436, 64), (436, 128), (76, 128), (76, 192), (300, 192), (436, 192)] {
            points.push([x as f64 * 360.0 / 512.0 - 180.0, crate::tile::mercator_lat(y as f64 / 512.0)]);
        }
        let style = json!({"version":8,
            "sources":{"s":{"type":"geojson","tolerance":0,"data":{"type":"Feature","properties":{},
                "geometry":{"type":"LineString","coordinates":points}}}},
            "layers":[{"id":"line","type":"line","source":"s",
                "paint":{"line-width":2,"line-dasharray":[3,2]},
                "layout":{"line-join":"round","line-cap":"butt"}}]});
        let view = View { tiled: false, ..View::tile(0, 0, 0, 512) };
        let pixels = Renderer::new(&style.to_string(), view).unwrap().render().unwrap();
        for dx in 0..100 {
            let alpha = pixels[(192 * 512 + 300 + dx) * 4 + 3];
            assert_eq!(alpha > 127, dx % 10 < 6, "after restart at {dx}");
        }
    }

    #[test]
    fn translucent_thin_dash_round_joins_cover_the_corner_once() {
        use crate::{Renderer, View};
        use serde_json::json;

        for points in [json!([[-6, 0], [0, 0], [0, 6]]), json!([[0, 6], [0, 0], [-6, 0]])] {
            let style = json!({"version":8,
                "sources":{"s":{"type":"geojson","data":{"type":"Feature","properties":{},
                    "geometry":{"type":"LineString","coordinates":points}}}},
                "layers":[{"id":"line","type":"line","source":"s",
                    "paint":{"line-width":2,"line-opacity":0.5,"line-color":"#ff0000","line-dasharray":[48,4]},
                    "layout":{"line-join":"round","line-cap":"butt"}}]});
            let view = View { center: [0., 0.], zoom: 3., tiled: false, ..View::tile(0, 0, 0, 128) };
            let mut renderer = Renderer::new(&style.to_string(), view).unwrap();
            let pixels = renderer.render().unwrap();
            assert_eq!(pixels[(63 * 128 + 63) * 4 + 3], 128);
            assert!(pixels.as_chunks::<4>().0.iter().all(|p| p[3] <= 128));
        }
    }

    #[test]
    fn translucent_thin_round_joins_cover_the_corner_once() {
        use crate::{Renderer, View};
        use serde_json::json;

        for points in [json!([[-6, 0], [0, 0], [0, 6]]), json!([[0, 6], [0, 0], [-6, 0]])] {
            let style = json!({"version":8,
                "sources":{"s":{"type":"geojson","data":{"type":"Feature","properties":{},
                    "geometry":{"type":"LineString","coordinates":points}}}},
                "layers":[{"id":"line","type":"line","source":"s",
                    "paint":{"line-width":2,"line-opacity":0.5,"line-color":"#ff0000"},
                    "layout":{"line-join":"round","line-cap":"butt"}}]});
            let view = View { center: [0., 0.], zoom: 3., tiled: false, ..View::tile(0, 0, 0, 128) };
            let mut renderer = Renderer::new(&style.to_string(), view).unwrap();
            let pixels = renderer.render().unwrap();
            assert_eq!(pixels[(63 * 128 + 63) * 4 + 3], 128);
            assert!(pixels.as_chunks::<4>().0.iter().all(|p| p[3] <= 128));
        }
    }

    /// Alpha channel of a 128 px view around the origin with one thin line layer.
    fn thin_line_alpha(geometry: serde_json::Value, layout: serde_json::Value) -> Vec<u8> {
        use crate::{Renderer, View};
        let style = serde_json::json!({"version":8,
            "sources":{"s":{"type":"geojson","data":{"type":"Feature","properties":{},"geometry":geometry}}},
            "layers":[{"id":"line","type":"line","source":"s",
                "paint":{"line-width":2,"line-color":"#ff0000"},"layout":layout}]});
        let view = View { center: [0., 0.], zoom: 3., tiled: false, ..View::tile(0, 0, 0, 128) };
        let mut renderer = Renderer::new(&style.to_string(), view).unwrap();
        renderer.render().unwrap().as_chunks::<4>().0.iter().map(|p| p[3]).collect()
    }

    #[test]
    fn thin_offset_lines_are_drawn_beside_their_source() {
        use crate::{Renderer, View};
        // One pixel at zoom 3, and right of an eastward line is south.
        let row = |offset: f64, y: f64| {
            let style = serde_json::json!({"version":8,
                "sources":{"s":{"type":"geojson","data":{"type":"Feature","properties":{},"geometry":
                    {"type":"LineString","coordinates":[[-20, 0], [20, 0]]}}}},
                "layers":[{"id":"line","type":"line","source":"s",
                    "paint":{"line-width":2,"line-offset":offset}}]});
            let view = View { center: [0., 0.], zoom: 3., tiled: false, ..View::tile(0, 0, 0, 128) };
            let pixels = Renderer::new(&style.to_string(), view).unwrap().render().unwrap();
            pixels[((64.0 + y) as usize * 128 + 64) * 4 + 3]
        };
        for offset in [-6.0, 0.0, 6.0] {
            for y in -9..9 {
                let covered = (f64::from(y) + 0.5 - offset).abs() < 1.0;
                assert_eq!(row(offset, y.into()), if covered { 255 } else { 0 }, "offset {offset}, row {y}");
            }
        }
    }

    #[test]
    fn joins_that_vary_by_feature_match_separate_layers() {
        use crate::{Renderer, View};
        use serde_json::json;
        // Each feature turns back sharply, so every join looks different. The first is the default join.
        let joins = ["miter", "round", "bevel"];
        let features: Vec<_> = (0..3usize)
            .map(|i| {
                let y = 3.5 - 3.0 * i as f64;
                json!({"type":"Feature","properties":{"i":i,"join":joins[i]},
                    "geometry":{"type":"LineString","coordinates":[[-4, y], [3, y], [-3, y - 1.5]]}})
            })
            .collect();
        let draw = |layers: serde_json::Value| {
            let style = json!({"version":8,"layers":layers,
                "sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":features}}}});
            let view = View { center: [0., 0.], zoom: 3., tiled: false, ..View::tile(0, 0, 0, 128) };
            Renderer::new(&style.to_string(), view).unwrap().render().unwrap()
        };
        for paint in [
            json!({"line-width":1}),
            json!({"line-width":3}),
            json!({"line-width":2,"line-dasharray":[4, 1]}),
            json!({"line-width":3,"line-opacity":["-", 1, ["*", 0.2, ["get", "i"]]]}),
        ] {
            let varying = draw(json!([{"id":"l","type":"line","source":"s","paint":paint,
                "layout":{"line-join":["get", "join"]}}]));
            let separate = draw(
                (0..3)
                    .map(|i| {
                        json!({"id":i.to_string(),"type":"line","source":"s","paint":paint,
                            "filter":["==", ["get", "i"], i],"layout":{"line-join":joins[i]}})
                    })
                    .collect(),
            );
            assert!(varying.iter().any(|&v| v != 0));
            assert!(varying == separate, "{paint}");
        }
    }

    #[test]
    fn thin_closed_line_strings_keep_their_caps() {
        use serde_json::json;
        let ring = [[-3, -3], [3, -3], [3, 3], [-3, 3], [-3, -3]];
        let alpha = |ty: &str| {
            let coordinates = if ty == "Polygon" { json!([ring]) } else { json!(ring) };
            thin_line_alpha(
                json!({"type":ty,"coordinates":coordinates}),
                json!({"line-join":"miter","line-cap":"butt"}),
            )
        };
        // The outer corner pixels at the start and end point, just outside the bottom-left vertex.
        let corner = |a: &[u8]| {
            let col = (0..128).find(|&x| a[64 * 128 + x] > 0).unwrap();
            let row = (0..128).rev().find(|&y| a[y * 128 + 64] > 0).unwrap();
            [(row, col), (row + 1, col), (row, col.saturating_sub(1))]
                .iter()
                .map(|&(y, x)| a[y * 128 + x])
                .max()
                .unwrap()
        };
        let line = alpha("LineString");
        let polygon = alpha("Polygon");
        // A line string ends in two butt caps that leave the outer corner open, like the strip;
        // a polygon outline joins its last segment to its first.
        let top_right = |a: &[u8]| {
            let col = (0..128).rev().find(|&x| a[64 * 128 + x] > 0).unwrap();
            let row = (0..128).find(|&y| a[y * 128 + 64] > 0).unwrap();
            a[row * 128 + col]
        };
        assert!(top_right(&line) > 0 && top_right(&polygon) > 0);
        assert!(corner(&polygon) > corner(&line), "{} vs {}", corner(&polygon), corner(&line));
    }

    #[test]
    fn degenerate_paths_do_not_poison_line_distances() {
        let mut b = Builder::default();
        b.clip = Some((0.25, 0.25));
        b.add_line(&[[1.0, 1.0]; 3], false, "miter", "round", 2.0, 1.0, 1.0);
        assert!(b.clips.is_empty() && b.line_scales.is_empty() && b.line_starts.is_empty());
        b.add_line(&[[1.0, 1.0], [8.0, 1.0]], false, "miter", "round", 2.0, 1.0, 1.0);
        assert_eq!(b.line_scales, [0.0]);
        assert_eq!(b.line_starts, [0]);
        assert!(!b.vertices.is_empty());
        assert_eq!(b.gradients.len(), b.vertices.len());
        assert!(b.gradients.iter().all(|&(uv_x, split)| uv_x == 0.0 && split == 1));
    }

    #[test]
    fn large_line_metrics_linesofar_spills_to_exact_f64_table() {
        let mut b = Builder::default();
        // First path has small inline distances; second spills past the 29-bit inline half-distance.
        b.add_line(&[[0.0, 0.0], [100.0, 0.0]], false, "miter", "butt", 2.0, 1.0, 1.0);
        let first_len = b.vertices.len();
        assert!(b.linesofar_f64.is_empty());
        assert!(b.gradients.is_empty());
        b.clip = Some((0.5, 0.500_001));
        b.line_length = 4.0e9; // scaled_distance * line_length ~= 2e9 > 2^30
        b.add_line(&[[0.0, 10.0], [100.0, 10.0]], false, "miter", "butt", 2.0, 1.0, 1.0);
        assert_eq!(b.linesofar_f64.len(), b.vertices.len());
        assert_eq!(b.gradients.len(), b.vertices.len());
        let slice = b.as_slice();
        assert_eq!(slice.linesofar(0), 0.0);
        assert_eq!(slice.linesofar(first_len - 1), 100.0);
        assert_eq!(slice.gradient(0), (0.0, 0));
        assert_eq!(slice.linesofar(first_len), 2.0e9);
        assert_eq!(slice.gradient(first_len).1, 1);
    }

    #[test]
    fn degenerate_gradient_coordinates_sample_the_clip_start() {
        for nearest in [false, true] {
            let gradient = Gradient { width: 2, rows: vec![vec![[255, 0, 0, 255], [0, 0, 255, 255]]], nearest };
            assert_eq!(gradient.sample(f32::NAN, 1), [1.0, 0.0, 0.0, 1.0]);
            assert_eq!(gradient.sample(f32::MAX, 1), [0.0, 0.0, 1.0, 1.0]);
            assert_eq!(gradient.sample(0.5, 1), if nearest { [0.0, 0.0, 1.0, 1.0] } else { [0.5, 0.0, 0.5, 1.0] });
        }
    }

    #[test]
    fn triangle_fans_reset_between_paths() {
        let mut b = Builder::default();
        for path in [&[false, true, true, true, false][..], &[], &[true, false, false]] {
            b.line_starts.push(b.vertices.len() as u32);
            for &up in path {
                b.add_half_vertex([0.0; 2], 0.0, 0.0, 0.0, 0.0, true, up);
            }
        }
        assert_eq!(b.as_slice().triangles().collect::<Vec<_>>(), [[0, 2, 1], [0, 3, 2], [0, 4, 3], [6, 7, 5]]);
    }

    fn projected_line_fixture(
        paths: Vec<Vec<[i32; 2]>>,
    ) -> (crate::style::Style, crate::mvt::Layer, crate::tile::Transform, crate::tile::RenderTile) {
        use crate::projection::test_crs::{WGS84, projected};
        use crate::reproject::{ProjectedView, Warp};
        use crate::tile::{RenderTile, TileId, Transform};
        let style = crate::style::Style::parse(serde_json::json!({
            "version":8, "sources":{"s":{"type":"vector"}},
            "layers":[{"id":"l","type":"line","source":"s","source-layer":"roads",
                "paint":{"line-width":2,"line-opacity":0.5}}]
        }));
        let roads = crate::mvt::Layer {
            name: "roads".into(),
            extent: 8192,
            features: vec![crate::mvt::Feature {
                id: None,
                ty: GeomType::LineString,
                properties: crate::expression::Properties::Object(Default::default()),
                geometry: crate::mvt::Geometry::from_paths(paths),
            }],
        };
        let laea = projected(
            "Lambert Azimuthal Equal Area",
            WGS84,
            &[("Latitude of natural origin", 52.), ("Longitude of natural origin", 10.)],
        );
        let view = ProjectedView::fit(&laea, [-50_000., -50_000., 50_000., 50_000.], 512, 1., 0);
        let (warp, _) = Warp::new(&view).unwrap();
        let transform = Transform::new([10., 52.], 9., 0., 512., 512., 1.).reprojected(std::rc::Rc::new(warp));
        let tile = RenderTile { canonical: TileId { z: 9, x: 270, y: 169 }, overscaled_z: 9, wrap: 0 };
        (style, roads, transform, tile)
    }

    #[test]
    fn projected_raw_line_preserves_curvature() {
        let (style, roads, transform, tile) = projected_line_fixture(vec![vec![[0, 4096], [8192, 4096]]]);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        assert!(ctx.smooth_tile(&tile) && !ctx.flat_tile(&tile));
        let q = ctx.tile_screen_quad(&tile).expect("certified quadratic");
        let buckets = Default::default();
        let mask = raster::Mask::from_quad(512, 512, [[0., 0.], [512., 0.], [512., 512.], [0., 512.]]);
        let tf = TileFeatures { tile, layer: &roads, mask: &mask, buckets: Some(&buckets) };
        let mut target = Target::new(512, 512);
        draw_line(
            &mut target,
            &style.layers[0],
            &ctx,
            std::slice::from_ref(&tf),
            9,
            22.,
            false,
            false,
            None,
            None,
            #[cfg(feature = "scene-capture")]
            None,
        );
        let key = crate::render::BucketKey::geometry(&style.layers[0], &ctx);
        let bucket = tf.cached_bucket::<LineBucket>(key).unwrap();
        let geom = bucket.geom.borrow();
        let LineGeom::Raw(raw) = &*geom else { panic!("expected fast path") };
        let [a, m, b] = [0., 4096., 8192.].map(|x| q.eval([x, 4096.]));
        assert!(target.px[m[1] as usize * 512 + m[0] as usize][3] > 0);
        assert!(((a[1] + b[1]) * 0.5 - m[1]).abs() > super::super::BEND_PX);
        assert!(raw.paths(raw.lines[0], &mut Vec::new()).any(|path| path.contains(&[4096., 4096.])));
    }

    #[test]
    fn known_empty_lines_skip_setup_without_starting_a_filter_pass() {
        let (_, mut roads, transform, tile) = projected_line_fixture(vec![vec![[0, 4096], [8192, 4096]]]);
        let class = crate::expression::Value::from_json(&serde_json::json!({"class":"road"}));
        let crate::expression::Value::Object(class) = class else { unreachable!() };
        roads.features[0].properties = crate::expression::Properties::Object(class);
        let layer = |id: &str, class: &str, opacity: f64| {
            serde_json::json!({"id":id,"type":"line","source":"s","source-layer":"roads",
                "filter":["==",["get","class"],class],"paint":{"line-width":2,"line-opacity":opacity}})
        };
        let style = crate::style::Style::parse(serde_json::json!({
            "version":8, "sources":{"s":{"type":"vector"}},
            "layers":[layer("rail", "rail", 0.), layer("road", "road", 1.), layer("path", "path", 1.)]
        }));
        let [rail, road, path] = &style.layers[..] else { unreachable!() };
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let buckets = Default::default();
        let mask = raster::Mask::from_quad(512, 512, [[0., 0.], [512., 0.], [512., 512.], [0., 512.]]);
        let tf = TileFeatures { tile, layer: &roads, mask: &mask, buckets: Some(&buckets) };
        let mut target = Target::new(512, 512);
        let mut draw = |layer| {
            draw_line(
                &mut target,
                layer,
                &ctx,
                std::slice::from_ref(&tf),
                9,
                22.,
                false,
                false,
                None,
                None,
                #[cfg(feature = "scene-capture")]
                None,
            )
        };
        let cached = |layer| tf.cached_geometry::<LineBucket>(layer, &ctx, 0.0, false);

        // Nothing is known yet, and a transparent layer does not find out.
        draw(rail);
        assert!(ctx.filter_matches.borrow().is_empty());
        assert!(!ctx.known_empty(rail, tf.tile) && cached(rail).is_none());

        // One pass answers for the whole group.
        draw(road);
        assert_eq!(ctx.filter_matches.borrow().len(), 1);
        assert!(!ctx.known_empty(road, tf.tile) && !cached(road).unwrap().is_empty());
        assert!(ctx.known_empty(rail, tf.tile) && ctx.known_empty(path, tf.tile));

        // An empty bucket for the transparent layer shows that it returned before reading paint.
        draw(rail);
        draw(path);
        assert!(cached(rail).unwrap().is_empty() && cached(path).unwrap().is_empty());
        assert_eq!(ctx.filter_matches.borrow().len(), 1);
    }

    #[test]
    fn projected_dashes_restart_between_paths_and_features() {
        let a = vec![[0, 4096], [3200, 4096]];
        let b = vec![[3200, 4096], [8192, 4096]];
        let c = vec![[0, 5200], [4096, 5400], [8192, 5200]];
        let (_, roads, transform, tile) = projected_line_fixture(vec![a.clone(), b.clone()]);
        let style = crate::style::Style::parse(serde_json::json!({
            "version":8, "sources":{"s":{"type":"vector"}},
            "layers":[{"id":"l","type":"line","source":"s","source-layer":"roads",
                "paint":{"line-width":5,"line-dasharray":[2,1]}}]
        }));
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let mask = raster::Mask::from_quad(512, 512, [[0., 0.], [512., 0.], [512., 512.], [0., 512.]]);
        let draw = |target: &mut Target, roads: &crate::mvt::Layer| {
            let tiles = [TileFeatures { tile, layer: roads, mask: &mask, buckets: None }];
            draw_line(
                target,
                &style.layers[0],
                &ctx,
                &tiles,
                9,
                22.,
                false,
                false,
                None,
                None,
                #[cfg(feature = "scene-capture")]
                None,
            );
        };
        let mut combined = roads.clone();
        let mut single = roads;
        single.features[0].geometry = crate::mvt::Geometry::from_paths(vec![c.clone()]);
        combined.features.push(single.features[0].clone());
        let mut actual = Target::new(512, 512);
        draw(&mut actual, &combined);
        let mut expected = Target::new(512, 512);
        for path in [a, b, c] {
            single.features[0].geometry = crate::mvt::Geometry::from_paths(vec![path]);
            draw(&mut expected, &single);
        }
        assert!(expected.px.iter().any(|p| p[3] != 0));
        assert!(actual.px == expected.px);
    }

    #[test]
    fn projected_thin_dashes_survive_bucket_tessellation() {
        let (_, roads, transform, tile) = projected_line_fixture(vec![
            vec![[-128, 4000], [3200, 4096], [3200, 4096], [8320, 4200]],
            vec![[1000, 4900], [4000, 4750], [6200, 4900]],
        ]);
        let images = crate::sprite::ImageMap::default();
        let mask = raster::Mask::from_quad(512, 512, [[0., 0.], [512., 0.], [512., 512.], [0., 512.]]);
        for dash in [[3, 2], [3, 0]] {
            let style = crate::style::Style::parse(serde_json::json!({
                "version":8, "sources":{"s":{"type":"vector"}},
                "layers":[{"id":"l","type":"line","source":"s","source-layer":"roads",
                    "paint":{"line-width":2,"line-opacity":0.5,"line-dasharray":dash}}]
            }));
            let layer = &style.layers[0];
            let ctx = Ctx::new(&transform, &images);
            let buckets = Default::default();
            let tf = TileFeatures { tile, layer: &roads, mask: &mask, buckets: Some(&buckets) };
            let draw = || {
                let mut target = Target::new(512, 512);
                draw_line(
                    &mut target,
                    layer,
                    &ctx,
                    std::slice::from_ref(&tf),
                    9,
                    22.,
                    false,
                    false,
                    None,
                    None,
                    #[cfg(feature = "scene-capture")]
                    None,
                );
                target.px
            };
            let raw = draw();
            assert!(raw.iter().any(|p| p[3] != 0));
            let bucket = cached_lines(layer, &ctx, &tf).unwrap();
            assert!(matches!(*bucket.geom.borrow(), LineGeom::Raw(_)));
            bucket.ensure_tessellated(layer, &ctx, &tile);
            assert!(draw() == raw, "dasharray {dash:?}");
        }
    }

    #[test]
    fn projected_thin_dashes_fall_back_before_blending_any_path() {
        let (style, roads, transform, tile) = projected_line_fixture(vec![vec![[0, 4096], [8192, 4096]]]);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let mut target = Target::new(512, 512);
        let style = LineStyle::new(&style.layers[0], &ctx, &target, false, false);
        let mask = raster::Mask::from_quad(512, 512, [[0., 0.], [512., 0.], [512., 512.], [0., 512.]]);
        let tf = TileFeatures { tile, layer: &roads, mask: &mask, buckets: None };
        let paint = style.paint(None, &tile).unwrap();
        let line = LineTile::new(&style, &tf, (target.clip, None), Some(paint), &mut vec![]);
        let painter = style.thin_painter(paint, line.thin_layout.unwrap(), false, &tile, target.clip).unwrap();
        let texture = make_dash(&[3., 2.], false);
        let dash = style.projected_dash(&texture, paint.width);
        assert!(dash.is_some());
        let mut scratch = LineScratch::default();
        let mut draw = |target: &mut Target, paths: &[[P; 2]]| {
            line.draw_quad_paths(
                &painter,
                target,
                line.quad.unwrap(),
                paths.iter().map(|p| p.iter().copied()),
                false,
                dash,
                &mut scratch.segments,
                &mut scratch.vertices,
            )
        };
        let valid = [[0., 4096.], [8192., 4096.]];
        let outside = [[4096., 5200.], [EXTENT * 2., 5200.]];
        assert!(!draw(&mut target, &[outside]));
        assert!(!draw(&mut target, &[valid, outside]));
        assert!(target.px.iter().all(|p| p[3] == 0));
        assert!(draw(&mut target, &[valid]));
        assert!(target.px.iter().any(|p| p[3] != 0));
    }

    #[test]
    fn projected_multipath_fallback_blends_only_once() {
        let (style, roads, transform, tile) =
            projected_line_fixture(vec![vec![[0, 4096], [8192, 4096]], vec![[0, 8192], [8192, 8192]]]);
        let images = crate::sprite::ImageMap::default();
        let mask = raster::Mask::from_quad(512, 512, [[0., 0.], [512., 0.], [512., 512.], [0., 512.]]);
        let draw = |quad: Option<super::super::TileScreenQuad>| {
            let ctx = Ctx::new(&transform, &images);
            ctx.smooth_tiles.borrow_mut().insert(tile, (super::super::TileSmooth::Smooth, quad));
            let buckets = Default::default();
            let tiles = [TileFeatures { tile, layer: &roads, mask: &mask, buckets: Some(&buckets) }];
            let mut target = Target::new(512, 512);
            draw_line(
                &mut target,
                &style.layers[0],
                &ctx,
                &tiles,
                9,
                22.,
                false,
                false,
                None,
                None,
                #[cfg(feature = "scene-capture")]
                None,
            );
            target.px
        };
        // A quadratic whose second path overflows inside the buffer.
        let overflowing = super::super::TileScreenQuad {
            c0: [16., 16.],
            cu: [18., 0.],
            cv: [0., f64::MAX],
            cvv: [0., f64::MAX],
            cuu: [0.; 2],
            cuv: [0.; 2],
            linear: None,
            conformal: None,
        };
        let exact = draw(None);
        assert!(exact.iter().any(|p| (127..=128).contains(&p[3])));
        assert!(draw(Some(overflowing)) == exact);
    }

    /// An orthographic view of the whole earth from 0°, 0°, and the tile that covers it.
    fn world_fixture(
        paths: Vec<Vec<[i32; 2]>>,
        paint: serde_json::Value,
    ) -> (crate::style::Style, crate::mvt::Layer, crate::tile::Transform, crate::tile::RenderTile) {
        let (_, roads, ..) = projected_line_fixture(paths);
        let style = crate::style::Style::parse(serde_json::json!({
            "version": 8,
            "sources": {"s": {"type": "vector"}},
            "layers": [{"id": "l", "type": "line", "source": "s", "source-layer": roads.name,
                "layout": {"line-cap": "round", "line-join": "round"}, "paint": paint}]
        }));
        let crs = crate::projection::test_crs::projected("Orthographic", crate::projection::test_crs::WGS84, &[]);
        let r = 6_378_137.0 * 1.02;
        let view = crate::reproject::ProjectedView::fit(&crs, [-r, -r, r, r], 256, 1., 0);
        let (warp, _) = crate::reproject::Warp::new(&view).unwrap();
        let transform =
            crate::tile::Transform::new([0., 0.], 0., 0., 256., 256., 1.).reprojected(std::rc::Rc::new(warp));
        (
            style,
            roads,
            transform,
            crate::tile::RenderTile { canonical: crate::tile::TileId { z: 0, x: 0, y: 0 }, overscaled_z: 0, wrap: 0 },
        )
    }

    fn draw_world(paths: Vec<Vec<[i32; 2]>>, ty: GeomType, draws: usize) -> Vec<[u8; 4]> {
        let paint = serde_json::json!({"line-width": 3, "line-color": "#000", "line-opacity": 0.5});
        let (style, mut roads, transform, tile) = world_fixture(paths, paint);
        roads.features[0].ty = ty;
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let mask = raster::Mask::from_quad(256, 256, [[0., 0.], [256., 0.], [256., 256.], [0., 256.]]);
        let buckets = Default::default();
        let tiles = [TileFeatures { tile, layer: &roads, mask: &mask, buckets: Some(&buckets) }];
        let mut px = Vec::new();
        for _ in 0..draws {
            let mut target = Target::new(256, 256);
            draw_line(
                &mut target,
                &style.layers[0],
                &ctx,
                &tiles,
                0,
                22.,
                false,
                false,
                None,
                None,
                #[cfg(feature = "scene-capture")]
                None,
            );
            px = target.px;
        }
        px
    }

    #[test]
    fn projected_thin_lines_end_flat_at_the_horizon() {
        // The equator, all the way around: only its near half shows.
        let px = draw_world(vec![vec![[0, 4096], [8192, 4096]]], GeomType::LineString, 1);
        let alpha = |x: usize, y: usize| px[y * 256 + x][3];
        assert!((126..=129).contains(&alpha(128, 128)));
        // The earth's radius is 125.5 px. A round cap would reach past it.
        assert!(alpha(4, 128) > 0);
        assert_eq!([alpha(1, 128), alpha(254, 128)], [0, 0]);
        // Nothing is painted twice.
        assert!(px.iter().all(|p| p[3] <= 129));
    }

    #[test]
    fn projected_thin_rings_cut_by_the_horizon_join_at_their_first_point() {
        // From 0° east past the horizon and back, starting and ending in view.
        let ring = vec![[4096, 3500], [7500, 3500], [7500, 4700], [4096, 4700], [4096, 3500]];
        let mut turned = ring[1..].to_vec();
        turned.push(ring[1]);
        let a = draw_world(vec![ring], GeomType::Polygon, 1);
        let b = draw_world(vec![turned], GeomType::Polygon, 1);
        assert!(a.iter().any(|p| p[3] > 0));
        assert!(a.iter().all(|p| p[3] <= 129));
        assert!(a.iter().zip(&b).all(|(p, q)| p[3].abs_diff(q[3]) <= 1));
    }

    #[test]
    fn projected_thin_lines_draw_the_same_from_kept_coordinates() {
        let line = vec![vec![[3000, 2500], [5000, 3500], [4500, 5500], [8000, 5000]]];
        assert!(draw_world(line.clone(), GeomType::LineString, 1) == draw_world(line, GeomType::LineString, 3));
    }

    #[test]
    fn filtered_lines_keep_the_first_drawable_row_and_each_paths_clip() {
        use crate::{expression as ex, mvt};
        use serde_json::json;
        let style = crate::style::Style::parse(json!({"layers":[
            {"id":"l","type":"line","source":"s","filter":["has","road"]}
        ]}));
        let layer = &style.layers[0];
        let groups = super::super::bucket_inputs(&style.layers);
        let images = crate::sprite::ImageMap::default();
        let transform = crate::tile::Transform::new([0., 0.], 0., 0., 512., 512., 1.);
        let ctx = Ctx::new(&transform, &images).with_bucket_inputs(&groups, false);
        for clipped in [false, true] {
            let features = (0..4)
                .map(|i| {
                    let mut props = if i == 0 { json!({}) } else { json!({"road":true}) };
                    // A rejected clip must not prevent raw storage. A later selected
                    // clip must survive even when the first drawn path has none.
                    if i == 0 || (clipped && i == 3) {
                        props[crate::geojson::CLIP_START] = json!(0.25);
                        props[crate::geojson::CLIP_END] = json!(0.75);
                    }
                    let ex::Value::Object(props) = ex::Value::from_json(&props) else { unreachable!() };
                    let path = if i == 1 { vec![[0, 0]] } else { vec![[0, i], [1000, i]] };
                    mvt::Feature {
                        id: None,
                        ty: GeomType::LineString,
                        properties: ex::Properties::Object(props),
                        geometry: mvt::Geometry::from_paths(vec![path]),
                    }
                })
                .collect();
            let roads = mvt::Layer { name: "roads".into(), extent: 4096, features };
            let mut tile = super::super::dummy_tile();
            tile.wrap = i32::from(clipped);
            let tf = TileFeatures { tile, layer: &roads, mask: &raster::Mask::empty(), buckets: None };
            for raw in [true, false] {
                let bucket = LineBucket::new(layer, &ctx, &tf, raw);
                assert_eq!(bucket.features.len(), 1);
                assert_eq!(bucket.features[0].index, 2);
                let geom = bucket.geom.borrow();
                assert_eq!(geom.lines().len(), 2);
                assert!(geom.lines().iter().all(|line| line.feature_index() == 0));
                assert_eq!(matches!(&*geom, LineGeom::Raw(_)), raw && !clipped);
                if clipped {
                    let LineGeom::Tessellated(tess) = &*geom else { unreachable!() };
                    assert_eq!(tess.clips, [(0.25, 0.75)]);
                }
            }
        }
    }

    #[test]
    fn flat_line_bucket_keeps_per_feature_slices_and_skips_degenerate_lines() {
        let doc = crate::style::Style::parse(serde_json::json!({
            "version": 8,
            "sources": { "s": { "type": "vector" } },
            "layers": [{ "id": "l", "type": "line", "source": "s", "source-layer": "roads" }]
        }));
        let mvt_layer = crate::mvt::Layer {
            name: "roads".into(),
            extent: 4096,
            features: vec![
                crate::mvt::Feature {
                    id: None,
                    ty: GeomType::LineString,
                    properties: crate::expression::Properties::Object(Default::default()),
                    geometry: crate::mvt::Geometry::from_paths(vec![vec![[0, 0], [0, 0], [1000, 0], [1000, 0]]]),
                },
                crate::mvt::Feature {
                    id: None,
                    ty: GeomType::LineString,
                    properties: crate::expression::Properties::Object(Default::default()),
                    geometry: crate::mvt::Geometry::from_paths(vec![vec![[500, 500]]]),
                },
                crate::mvt::Feature {
                    id: None,
                    ty: GeomType::LineString,
                    properties: crate::expression::Properties::Object(Default::default()),
                    geometry: crate::mvt::Geometry::from_paths(vec![
                        vec![[0, 100], [1000, 100]],
                        vec![[0, 200], [1000, 200]],
                    ]),
                },
            ],
        };
        let tile =
            crate::tile::RenderTile { canonical: crate::tile::TileId { z: 0, x: 0, y: 0 }, overscaled_z: 0, wrap: 0 };
        let transform = crate::tile::Transform::new([0.0, 0.0], 0.0, 0.0, 512.0, 512.0, 1.0);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let tf = TileFeatures { tile, layer: &mvt_layer, mask: &raster::Mask::empty(), buckets: None };
        let bucket = LineBucket::new(&doc.layers[0], &ctx, &tf, false);
        let geom = bucket.geom.borrow();
        let LineGeom::Tessellated(tess) = &*geom else { panic!("expected tessellated bucket") };
        assert_eq!(tess.lines.len(), 2);
        assert_eq!(tess.lines[0].feature, 0);
        assert_eq!(tess.lines[1].feature, 2);
        let first = tess.slice(tess.lines[0]);
        let second = tess.slice(tess.lines[1]);
        assert_eq!(first.line_starts, &[0]);
        assert_eq!(second.line_starts.len(), 2);
        assert_eq!(second.line_starts[0], 0);
        assert!(second.line_starts[1] > 0 && (second.line_starts[1] as usize) < second.vertices.len());
        assert_eq!(first.vertices.len() + second.vertices.len(), tess.vertices.len());
        assert_eq!(offset_distances(second, true).len(), second.vertices.len());

        // Verify lazy promotion from `Raw` produces identical tessellated geometry.
        let raw_bucket = LineBucket::new(&doc.layers[0], &ctx, &tf, true);
        assert!(matches!(&*raw_bucket.geom.borrow(), LineGeom::Raw(_)));
        raw_bucket.ensure_tessellated(&doc.layers[0], &ctx, &tf.tile);
        let raw_geom = raw_bucket.geom.borrow();
        let LineGeom::Tessellated(promoted) = &*raw_geom else { panic!("expected promoted tessellated bucket") };
        assert_eq!(promoted.lines.len(), tess.lines.len());
        assert_eq!(promoted.line_starts, tess.line_starts);
        assert_eq!(promoted.line_scales, tess.line_scales);
        assert_eq!(std::mem::size_of::<tessellate::Vertex>(), 24);
        assert!(tess.gradients.is_empty());
        assert!(tess.linesofar_f64.is_empty());
        assert_eq!(promoted.vertices.len(), tess.vertices.len());
        for (fl_p, fl_t) in promoted.lines.iter().zip(&tess.lines) {
            let sp = promoted.slice(*fl_p);
            let st = tess.slice(*fl_t);
            assert_eq!(sp.vertices.len(), st.vertices.len());
            for i in 0..sp.vertices.len() {
                let (a, b) = (sp.vertices[i], st.vertices[i]);
                assert_eq!(a.pos, b.pos);
                assert_eq!(a.extrude, b.extrude);
                assert_eq!(a.offset, b.offset);
                assert_eq!(a.round(), b.round());
                assert_eq!(a.up(), b.up());
                assert_eq!(sp.linesofar(i), st.linesofar(i));
            }
        }
    }

    #[test]
    fn dashes_restart_at_tile_edges() {
        // A straight line through the tile, starting in either buffer: the tile edges (x = 0 and
        // x = EXTENT) are at whole repeats, up to interpolating across the edge between points.
        for start in [-100.0, -37.0] {
            let points: Vec<(P, P, f64)> =
                (0..=100).map(|i| start + i as f64 * 100.0).map(|x| ([x, 10.0], [x, 0.0], x - start)).collect();
            let out = edge_anchored(&points, &[0], 0.03);
            let at = |x: f64| {
                let i = points.iter().position(|p| p.0[0] >= x).unwrap();
                let (a, b) = (points[i - 1].0[0], points[i].0[0]);
                out[i - 1] + (out[i] - out[i - 1]) * (x - a) / (b - a)
            };
            for edge in [0.0, EXTENT] {
                let x = at(edge);
                assert!((x - x.round()).abs() < 1e-3, "{start} {edge} {x}");
            }
        }
    }
    #[test]
    fn dash_neighbors_match_float_sampling_at_large_phases() {
        let mut dash = make_dash(&[2., 1.], false);
        // Compare with wrapping each texel separately after adding one in float space.
        dash.rows[0] = std::array::from_fn(|i| i as u8);
        let width = LINE_ATLAS_WIDTH as f32;
        let limit = (1 << f32::MANTISSA_DIGITS) as f32 / width;
        for u in [0.1, 1.25, limit.next_down(), limit, limit.next_up(), 2. * limit, 1e12, 1e24] {
            for phase in [u, -u] {
                let tx = phase * width - 0.5;
                let x = tx.floor();
                let f = tx - x;
                let texel = |x: f32| (x as i64).rem_euclid(LINE_ATLAS_WIDTH as i64) as f32;
                let expected = (texel(x) * (1. - f) + texel(x + 1.) * f) / 255.;
                assert_eq!(dash.sample(phase, 0.), expected);
            }
        }
    }

    #[test]
    fn flat_dash_spans_match_stable_sampling_at_joins_and_restarts() {
        use crate::render::line_segment::{Cap, DashPaint, Join, PathPainter, Scratch, Shift, ThinLayout};

        // Axis-aligned steps are exact in f32. The stable pan path computes
        // both endpoint distances at every pixel and serves as a reference.
        let layout = ThinLayout { cap: Cap::Butt, join: Join::Miter, miter_limit: 2., round_limit: 1.05 };
        for round in [false, true] {
            let texture = make_dash(&[2., 1.], round);
            let dash = DashPaint { texture: &texture, gamma: 0.15, scale: 1. / 6. };
            let draw = |stable| {
                let mut target = Target::new(64, 32);
                let color = [0.5, 0., 0., 0.5];
                let painter = PathPainter::new([5, 0, 60, 32], layout, color, 1.5, 1., Shift::default(), stable);
                let mut scratch = Scratch::default();
                scratch.push_dash([1.5, 4.5], 0.);
                scratch.push_dash([49.5, 4.5], 48.);
                scratch.push_dash([49.5, 24.5], 68.);
                scratch.push_dash([49.5, 24.5], 0.);
                scratch.push_dash([1.5, 24.5], 48.);
                painter.draw_path(&mut target, None, false, &mut scratch, Some(dash));
                target.px
            };
            let expected = draw(true);
            assert!(expected.iter().any(|p| p[3] != 0));
            assert_eq!(draw(false), expected);
        }
    }

    #[test]
    fn dash_first_row_interpolates_across_the_repeat_boundary() {
        for round in [false, true] {
            let dash = make_dash(&[2., 1.], round);
            let width = LINE_ATLAS_WIDTH as f32;
            let row = &dash.rows[0];
            let seam = (row[LINE_ATLAS_WIDTH - 1] as f32 + row[0] as f32) * 0.5 / 255.;
            assert!(dash.sample(0., f32::NAN).is_nan());
            assert_eq!(dash.sample(0., -1.), seam);
            if round {
                let mid = (row[0] as f32 + dash.rows[1][0] as f32) * 0.5 / 255.;
                assert_eq!(dash.sample(0.5 / width, 0.5), mid);
            }
            for period in [-1., 0., 1.] {
                assert_eq!(dash.sample(period, -0.), seam);
                assert_eq!(dash.sample(period + 0.5 / width, 0.), row[0] as f32 / 255.);
                assert_eq!(dash.sample(period - 0.5 / width, 0.), row[LINE_ATLAS_WIDTH - 1] as f32 / 255.);
            }
        }
    }

    #[test]
    fn zero_length_gaps_and_dashes_coalesce_adjacent_runs() {
        let dash = make_dash(&[1., 0., 2., 1., 0., 2.], false);
        let merged = make_dash(&[3., 3.], false);
        assert_eq!(dash.length, merged.length);
        assert_eq!(dash.rows, merged.rows);
    }

    #[test]
    fn gapless_dash_requires_full_coverage() {
        let dash = make_dash(&[2.0, 0.0], false);
        let gamma = 1.0 / dash.length as f32;
        assert!(dash.is_solid(gamma, 1.0));
        assert!(!dash.is_solid(gamma, 0.5));
        assert!(!dash.is_solid(gamma, 0.0));
        assert!(raster::smoothstep(-0.5, 1.5, dash.sample(0.25, 0.0)) < 1.0);
        assert!(!make_dash(&[2.0, 1.0], false).is_solid(gamma, 4.0));
        assert!(!make_dash(&[2.0, 0.0], true).is_solid(gamma, 4.0));
        assert!(!make_dash(&[0.0, 0.0], false).is_solid(gamma, 4.0));
    }

    #[test]
    fn offscreen_endpoints_and_centerlines_can_still_cover_the_view() {
        use crate::{Renderer, View};
        use serde_json::json;

        // Keep both widths above the thin-line threshold to exercise the triangle path.
        let visible = |line: [[i32; 2]; 2], width: i32, shift: i32| {
            let style = json!({
                "version": 8,
                "sources": {"g": {"type": "geojson", "data": {
                    "type": "Feature", "properties": {},
                    "geometry": {"type": "LineString", "coordinates": line}
                }}},
                "layers": [{"id": "road", "source": "g", "type": "line", "paint": {
                    "line-width": width, "line-translate": [shift, 0]
                }}]
            });
            let view = View { width: 64, height: 64, tiled: false, ..View::tile(0, 0, 0, 512) };
            let mut renderer = Renderer::new(&style.to_string(), view).unwrap();
            renderer.render().unwrap().as_chunks::<4>().0.iter().any(|p| p[3] != 0)
        };
        assert!(visible([[-60, 0], [60, 0]], 10, 0));
        // 28 degrees east is about eight pixels beyond the right edge.
        let east = [[28, -10], [28, 10]];
        assert!(!visible(east, 10, 0));
        assert!(visible(east, 20, 0));
        assert!(visible(east, 10, -12));
    }

    #[test]
    fn line_plan_matches_scalar_paint_across_zooms_and_shared_layouts() {
        use crate::{Renderer, View};
        use serde_json::json;
        let features: Vec<_> = (0..16)
            .map(|i| {
                let y = 1.0 + f64::from(i);
                let w = if i == 3 { json!("bad") } else { json!(i % 3 + 1) };
                json!({"type":"Feature","properties":{"w":w,"kind":i%2},
                "geometry":{"type":"LineString","coordinates":[[1,y],[24,y]]}})
            })
            .collect();
        let style = json!({"version":8,
        "sources":{"g":{"type":"geojson","data":{"type":"FeatureCollection","features":features}}},
        "layers":[
            {"id":"casing","source":"g","type":"line","paint":{
                "line-width":["interpolate",["linear"],["zoom"],2,["number",["get","w"]],3,6],
                "line-color":["match",["get","kind"],1,"red","blue"]
            }},
            {"id":"stroke","source":"g","type":"line","paint":{
                "line-width":["number",["get","w"]],
                "line-opacity":["match",["get","kind"],1,0.009,0.01],
                "line-color":"white"
            }},
            {"id":"ramp","source":"g","type":"line","paint":{
                "line-offset":["number",["get","w"]],
                "line-color":["interpolate",["linear"],["zoom"],2,"orange",3,"purple"]
            }}
        ]})
        .to_string();
        let view = |zoom| View { center: [12., 8.], zoom, tiled: false, ..View::tile(0, 0, 0, 256) };
        let mut optimized = Renderer::new(&style, view(2.)).unwrap();
        let mut at_z2 = None;
        for z in [2., 2.75, 2.25, 2.] {
            optimized.set_view(view(z));
            let actual = optimized.render().unwrap();
            assert!(actual.iter().any(|&v| v != 0));
            if z == 2. {
                if let Some(prev) = &at_z2 {
                    assert_eq!(&actual, prev);
                } else {
                    at_z2 = Some(actual);
                }
            }
            assert!((0..3).all(|i| optimized.style.layers[i].line_plan.get().is_some()));
        }
    }

    #[test]
    fn shared_line_properties_match_per_feature_evaluation() {
        use crate::{Renderer, View};
        // Keep the same bucket across fractional zooms. The dash period uses the integer
        // zoom's width while the stroke itself uses the current camera zoom.
        let mut style = serde_json::json!({
            "version": 8,
            "sources": {"g": {"type": "geojson", "data": {"type": "FeatureCollection", "features": [
                {"type": "Feature", "properties": {"join": "round", "w": 3}, "geometry": {"type": "LineString", "coordinates": [[-9,1],[0,4],[9,1]]}},
                {"type": "Feature", "properties": {"join": "round", "w": 3}, "geometry": {"type": "LineString", "coordinates": [[-9,-4],[0,-1],[9,-4]]}}
            ]}}},
            "layers": [{"id": "l", "source": "g", "type": "line", "layout": {"line-join": "round"},
                "paint": {"line-color": "#0088ff", "line-dasharray": [3, 2],
                    "line-width": ["interpolate", ["linear"], ["zoom"], 2, 3, 3, 11]}}]
        });
        let view = |zoom| View { center: [0.0, 0.0], zoom, tiled: false, ..View::tile(0, 0, 0, 256) };
        let mut shared = Renderer::new(&style.to_string(), view(2.0)).unwrap();
        style["layers"][0]["layout"]["line-join"] = serde_json::json!(["get", "join"]);
        style["layers"][0]["paint"]["line-width"][4] = serde_json::json!(["number", ["get", "w"]]);
        style["layers"][0]["paint"]["line-dasharray"] =
            serde_json::json!(["case", ["has", "w"], ["literal", [3, 2]], ["literal", [2, 3]]]);
        let dynamic = style.to_string();
        let mut previous = None;
        for zoom in [2.0, 2.75, 2.25, 2.0] {
            let mut reference = Renderer::new(&dynamic, view(zoom)).unwrap();
            assert!(!reference.style.layers[0].paint(crate::expression::style::Paint::LineWidth).is_feature_constant());
            assert!(
                !reference.style.layers[0].paint(crate::expression::style::Paint::LineDasharray).is_feature_constant()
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
    fn packed_path_restores_nonzero_feature_ranges() {
        let mut points: Vec<P> = (0..128).map(|x| [x as f64, 27.]).collect();
        points[41][0] = -32768.;
        points[72][1] = 374.25;
        let raw = RawLines {
            points: TilePoints::new(points.clone(), Some(points.iter().copied().collect())),
            path_starts: vec![0, 0, 10, 41],
            ..Default::default()
        };
        let mut scratch = vec![[98., 192.]];
        for fl in [
            FeatureLines::new(1, false, 40..128, 1..4, UNBOUNDED_I16),
            FeatureLines::new(0, false, 0..40, 0..1, UNBOUNDED_I16),
        ] {
            let paths = raw.paths(fl, &mut scratch);
            assert_eq!(paths.clone().count(), raw.ranges(fl).count());
            for (path, range) in paths.zip(raw.ranges(fl)) {
                assert_eq!(path, &points[range]);
            }
        }
    }
}
