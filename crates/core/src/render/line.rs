//! Line layers: port of MapLibre's `LineBucket.addLine` geometry and the `line` shader.

mod atlas;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod proptests;
mod style;
mod tessellate;
mod tile;
mod warped;

pub(super) use atlas::Dash;
use atlas::{DashEntry, Gradient};
#[cfg(test)]
use atlas::{LINE_ATLAS_WIDTH, make_dash};
use style::{LinePaint, LineStyle, PAINT_KEYS};
#[cfg(test)]
use tessellate::offset_distances;
use tessellate::{
    Builder, LineSlice, P, Vertex, add, mag, mult, offset_distances_into, overscaling, path_ranges, perp, sub,
    trim_path, unit,
};
pub(super) use tessellate::{EXTRUDE_SCALE, MAX_OFFSET_MITER_LENGTH, offset_fallback, offset_near_join};
use tile::{FeaturePaints, LineScratch, LineTile, StrokeClip};
#[cfg(test)]
use warped::edge_anchored;
use warped::edge_anchored_into;

use super::coordinates::TilePoints;
use super::raster::{self, Target};
use super::{BucketFeature, Ctx, EXTENT, Subset, TileFeatures, num, subset_in_tile};
use crate::expression::style::Paint;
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
        b.line_starts.shrink_to_fit();
        b.line_scales.shrink_to_fit();
        b.clips.shrink_to_fit();
        lines.shrink_to_fit();
        Self {
            vertices: b.vertices,
            line_starts: b.line_starts,
            line_scales: b.line_scales,
            lines,
            clips: b.clips,
            max_line_length: b.max_line_length,
            crs: Default::default(),
        }
    }

    fn slice(&self, fl: FeatureLines) -> LineSlice<'_> {
        LineSlice {
            vertices: &self.vertices[fl.vertices_start as usize..fl.vertices_end as usize],
            line_starts: &self.line_starts[fl.lines_start as usize..fl.lines_end as usize],
            line_scales: &self.line_scales[fl.lines_start as usize..fl.lines_end as usize],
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
struct LineBucket {
    features: Vec<BucketFeature>,
    geom: std::cell::RefCell<LineGeom>,
    overscaling: f64,
    bounds: [f64; 4],
}

impl super::GeometryBucket for LineBucket {
    fn bounds(&self) -> [f64; 4] {
        self.bounds
    }
}

#[cfg(test)]
pub(super) fn cache_bytes(bucket: &dyn std::any::Any) -> usize {
    use crate::cache_profile::bytes;
    let b = bucket.downcast_ref::<LineBucket>().expect("unsupported replay bucket");
    bytes(&b.features)
        + match &*b.geom.borrow() {
            LineGeom::Raw(g) => g.points.cache_bytes() + bytes(&g.path_starts) + bytes(&g.lines),
            LineGeom::Tessellated(g) => {
                bytes(&g.vertices)
                    + bytes(&g.line_starts)
                    + bytes(&g.line_scales)
                    + bytes(&g.lines)
                    + bytes(&g.clips)
                    + g.crs.get().map_or(0, |c| c.points.cache_bytes() + std::mem::size_of_val(&*c.starts))
            }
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
        let l = |name| ctx.layout(layer, name, None, tile);
        let join = l(crate::expression::style::Layout::LineJoin);
        let cap = l(crate::expression::style::Layout::LineCap);
        let miter = num(&l(crate::expression::style::Layout::LineMiterLimit));
        let round = num(&l(crate::expression::style::Layout::LineRoundLimit));
        let join_str = join.as_str().unwrap_or("miter");
        let cap_str = cap.as_str().unwrap_or("butt");
        let mut b = Builder::default();
        let mut lines = Vec::with_capacity(raw.lines.len());
        let mut unpacked = Vec::new();
        for fl in &raw.lines {
            let vertices_start = b.vertices.len();
            let lines_start = b.line_starts.len();
            b.vertex_base = vertices_start;
            for path in raw.paths(*fl, &mut unpacked) {
                b.add_line(path, fl.is_polygon(), join_str, cap_str, miter, round, self.overscaling);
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

    fn new(layer: &Layer, ctx: &Ctx, tf: &TileFeatures, prefer_raw: bool) -> Self {
        let mut features = ctx.bucket_features(layer, tf, Some("line-sort-key"));
        let mut paths = super::BucketPaths::default();
        let overscaling = overscaling(&tf.tile);
        let shared_layout = ["line-join", "line-cap", "line-miter-limit", "line-round-limit"]
            .iter()
            .all(|&name| layer.layout(name).is_feature_constant());

        // Raw polylines avoid `Builder::add_line` and store ~10× less memory when no feature
        // carries `lineMetrics` clips (which `line-gradient` needs during tessellation).
        let can_raw = prefer_raw
            && shared_layout
            && !features
                .iter()
                .filter(|f| matches!(f.ty, GeomType::LineString | GeomType::Polygon))
                .any(|f| f.feature.properties.contains_key(crate::geojson::CLIP_START));

        if can_raw {
            let mut points = Vec::new();
            let mut path_starts = Vec::new();
            let mut lines = Vec::new();
            // Densifying has projected most points. Keep them for the first draw, unless a cubic
            // stood in for the projection.
            let warp = ctx.transform.warp().filter(|w| !w.is_globe() && ctx.tile_cubic(w, &tf.tile).is_none());
            let mut crs = super::CrsOffsets::default();
            for (i, f) in
                features.iter().enumerate().filter(|(_, f)| matches!(f.ty, GeomType::LineString | GeomType::Polygon))
            {
                let is_polygon = f.ty == GeomType::Polygon;
                let points_start = points.len();
                let paths_start = path_starts.len();
                paths.load(ctx, tf, f);
                for (k, line) in paths.iter().enumerate() {
                    if let Some(range) = trim_path(line, is_polygon) {
                        if let Some(warp) = warp {
                            let project = Ctx::tile_projector(warp, &tf.tile);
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
                    lines.push(FeatureLines::new(
                        i,
                        is_polygon,
                        points_start..points.len(),
                        paths_start..path_starts.len(),
                        bounds,
                    ));
                }
            }
            compact_features(&mut features, &mut lines, ctx.keeps_bucket_features(layer));
            let bounds = super::point_bounds(points.iter());
            path_starts.shrink_to_fit();
            lines.shrink_to_fit();
            let raw = RawLines { points: TilePoints::new(points, warp.map(|_| crs)), path_starts, lines };
            return Self { features, geom: std::cell::RefCell::new(LineGeom::Raw(raw)), overscaling, bounds };
        }

        let layout = |f| {
            let l = |name| ctx.layout(layer, name, f, &tf.tile);
            (
                l(crate::expression::style::Layout::LineJoin),
                l(crate::expression::style::Layout::LineCap),
                num(&l(crate::expression::style::Layout::LineMiterLimit)),
                num(&l(crate::expression::style::Layout::LineRoundLimit)),
            )
        };
        let shared = shared_layout.then(|| layout(None));
        let mut b = Builder::default();
        let mut lines = Vec::new();
        for (i, f) in
            features.iter().enumerate().filter(|(_, f)| matches!(f.ty, GeomType::LineString | GeomType::Polygon))
        {
            let props = &f.feature.properties;
            b.clip = match (props.get(crate::geojson::CLIP_START), props.get(crate::geojson::CLIP_END)) {
                (Some(s), Some(e)) => Some((num(&s.to_value()), num(&e.to_value()))),
                _ => None,
            };
            let local;
            let (join, cap, miter, round) = match &shared {
                Some(values) => values,
                None => {
                    local = layout(Some(f));
                    &local
                }
            };
            let vertices_start = b.vertices.len();
            let lines_start = b.line_starts.len();
            b.vertex_base = vertices_start;
            paths.load(ctx, tf, f);
            for line in paths.iter() {
                b.add_line(
                    line,
                    f.ty == GeomType::Polygon,
                    join.as_str().unwrap_or("miter"),
                    cap.as_str().unwrap_or("butt"),
                    *miter,
                    *round,
                    overscaling,
                );
            }
            if b.vertices.len() > vertices_start {
                let bounds = pack_tile_bounds(b.vertices[vertices_start..].iter().map(|v| v.pos));
                lines.push(FeatureLines::new(
                    i,
                    f.ty == GeomType::Polygon,
                    vertices_start..b.vertices.len(),
                    lines_start..b.line_starts.len(),
                    bounds,
                ));
            }
        }
        compact_features(&mut features, &mut lines, ctx.keeps_bucket_features(layer));
        Self {
            features,
            bounds: super::point_bounds(b.vertices.iter().map(|v| &v.pos)),
            geom: std::cell::RefCell::new(LineGeom::Tessellated(TessellatedLines::from_builder(b, lines))),
            overscaling,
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
        let to_world = ctx.tile_to_world(&tf.tile);
        let globe = transform.warp().filter(|w| w.is_globe());
        let world_range = if globe.is_none() { transform.warp().and_then(|w| w.world_range(&tf.tile)) } else { None };
        let px_scale = world_range.map(|_| EXTENT / ctx.tile_px(&tf.tile));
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
        let project = |(p, delta): (P, P)| {
            let w = to_world(p);
            let shift = if let Some(warp) = globe
                && delta != [0., 0.]
            {
                let correction = warp.globe_pitched_correction(mult(w, 1. / transform.world_size));
                add(tr, mult(delta, correction))
            } else {
                add(tr, delta)
            };
            // The z0 antimeridian clip is local to this tile. The camera can
            // display a wrapped copy whose world x lies outside [0, world_size].
            // A globe draws the buffer where a stroke crosses the antimeridian. The tile
            // masks keep the two sides apart.
            if let (Some([lo, hi]), Some(scale)) = (world_range, px_scale)
                && !(lo..=hi).contains(&(p[0] + shift[0] * scale))
            {
                return None;
            }
            transform.on_map(add(w, shift))
        };
        let geom = self.geom.borrow();
        let lines = match &*geom {
            LineGeom::Raw(raw) => &raw.lines,
            LineGeom::Tessellated(tess) => &tess.lines,
        };
        let mut unpacked = Vec::new();
        let mut add_feature = |fl: FeatureLines| {
            let f = &self.features[fl.feature_index()];
            let (radius, offset) = dimensions(f);
            match &*geom {
                LineGeom::Raw(raw) => {
                    for path in raw.paths(fl, &mut unpacked) {
                        index.line_path(offset_path(path.iter().copied(), offset).map(project), radius);
                    }
                }
                LineGeom::Tessellated(tess) => {
                    for vertices in tess.slice(fl).paths() {
                        let path = vertices.iter().filter(|v| v.source_point).map(|v| v.pos);
                        index.line_path(offset_path(path, offset).map(project), radius);
                    }
                }
            }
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
        let transform = ctx.transform;
        let to_world = ctx.tile_to_world(&tf.tile);
        let globe = transform.warp().filter(|w| w.is_globe());
        let project = |(p, delta): (P, P)| {
            let w = to_world(p);
            let shift = if let Some(warp) = globe
                && delta != [0., 0.]
            {
                let correction = warp.globe_pitched_correction(mult(w, 1. / transform.world_size));
                add(tr, mult(delta, correction))
            } else {
                add(tr, delta)
            };
            if globe.is_some()
                && tf.tile.canonical.z == 0
                && !(0.0..=EXTENT).contains(&(p[0] + shift[0] * EXTENT / ctx.tile_px(&tf.tile)))
            {
                return None;
            }
            transform.on_map(add(w, shift))
        };
        let paint_of = |f: &BucketFeature| shared.or_else(|| LinePaint::new(layer, ctx, Some(f), &tf.tile));
        match &*self.geom.borrow() {
            LineGeom::Raw(raw) => {
                let mut unpacked = Vec::new();
                for &fl in &raw.lines {
                    let f = &self.features[fl.feature_index()];
                    let Some(lp) = paint_of(f) else { continue };
                    let w = lp.width * transform.pixel_ratio;
                    let c = crate::scene::rgba8(lp.c);
                    for path in raw.paths(fl, &mut unpacked) {
                        scene.push_line(c, w, offset_path(path.iter().copied(), lp.offset).map(project), clip);
                    }
                }
            }
            LineGeom::Tessellated(tess) => {
                for &fl in &tess.lines {
                    let f = &self.features[fl.feature_index()];
                    let Some(lp) = paint_of(f) else { continue };
                    let w = lp.width * transform.pixel_ratio;
                    let c = crate::scene::rgba8(lp.c);
                    for vertices in tess.slice(fl).paths() {
                        let path = vertices.iter().filter(|v| v.source_point).map(|v| v.pos);
                        scene.push_line(c, w, offset_path(path, lp.offset).map(project), clip);
                    }
                }
            }
        }
    }
}

// Feature-independent paint reads only one feature for the whole layout group.
fn compact_features(features: &mut Vec<BucketFeature>, lines: &mut [FeatureLines], keep_all: bool) {
    if lines.is_empty() {
        features.clear();
    } else if !keep_all {
        let first = lines[0];
        features.swap(0, first.feature_index());
        features.truncate(1);
        for fl in lines {
            fl.feature &= POLYGON_FLAG;
        }
    }
    features.shrink_to_fit();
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
        let cached = tf.cached_geometry::<LineBucket>(layer, ctx, 0.0, false);
        if cached.as_deref().is_some_and(LineBucket::is_empty) {
            continue;
        }
        if cached.is_none() && ctx.known_empty(layer, tf.tile) {
            tf.store_geometry(layer, ctx, 0.0, false, LineBucket::new(layer, ctx, tf, true));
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
            None => (target.clip, Some(tf.mask)),
        };
        if clip[0] >= clip[2] || clip[1] >= clip[3] {
            continue;
        }
        // An empty layout stays empty until its bucket is invalidated. Skip
        // translation, paint, dash textures and thin-line setup on that tile.
        let cached = tf.cached_geometry::<LineBucket>(layer, ctx, 0.0, false);
        if cached.as_deref().is_some_and(LineBucket::is_empty) {
            continue;
        }
        // The group's filter pass may already show that no feature matches. Do not start one here:
        // a transparent layer below never needs it.
        if cached.is_none() && ctx.known_empty(layer, tf.tile) {
            tf.store_geometry(layer, ctx, 0.0, false, LineBucket::new(layer, ctx, tf, true));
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
                let bucket = LineBucket::new(layer, ctx, tf, tile.prefers_raw());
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
        let gradient_width = |tess: &TessellatedLines| {
            if !layer.paint(Paint::LineGradient).is_step() {
                return 256;
            }
            let z = tf.tile.canonical.z;
            let overzoom = if z == source_maxzoom { 2f64.powf(map_max_zoom - z as f64).ceil() } else { 1.0 };
            let coverage = tess.max_line_length / EXTENT * 1024.0 * overzoom;
            (coverage.max(1.0) as u64).next_power_of_two().clamp(256, MAX_TEXTURE_SIZE) as usize
        };
        draw_tessellated(target, &style, &tile, &bucket, from, &mut paints, gradient_width, &mut dashes, &mut scratch);
    }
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
    let strip = StripPaint {
        style,
        tile,
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        line_mask: solid_line_mask(tf.mask, target.clip),
        tileratio: 512.0 * 2f64.powf(style.floor_zoom.max(0.0) - tf.tile.canonical.z as f64) / EXTENT,
        gradient: style.has_gradient.then(|| Gradient::new(layer, ctx, &tess.clips, gradient_width(tess))),
    };
    let to_world = ctx.tile_to_world(&tf.tile);
    let rotations = std::cell::LazyCell::new(|| ctx.rotations(&tf.tile));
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
                        scale: strip.tileratio / texture.length / width,
                    });
                    tile.draw_thin_strip(&painter, target, affine, tess, fl, dash, &mut scratch.segments);
                    continue;
                }
            }
        }
        draw_feature(
            target,
            &mut scratch.vertices,
            &strip,
            f,
            values,
            dash,
            tess.slice(fl),
            &to_world,
            warped.map(|_| rotations.as_ref()),
            crs.map(|c| c.points.iter(c.starts[i] as usize..c.points.len())),
        );
    }
}

// Triangle setup already restricts every span to the target clip. Only a
// rectangle covering that whole clip can skip the per-row tile mask test.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
fn solid_line_mask(mask: &raster::Mask, clip: [usize; 4]) -> Option<&raster::Mask> {
    (mask.rectangle_clip(clip) != Some(clip)).then_some(mask)
}

const MAX_TEXTURE_SIZE: u64 = 16384;

/// Buffers reused across the tessellated features of one layer.
#[derive(Default)]
struct VertexScratch {
    screen: Vec<P>,
    extruded_x: Vec<f32>,
    // Tile position, projected position and distance along the projected line in device pixels.
    points: Vec<(P, P, f64)>,
    starts: Vec<usize>,
    point_of: Vec<u32>,
    broken: Vec<bool>,
    turns: Vec<(f64, f64)>,
    along: Vec<f64>,
    along_anchors: Vec<f64>,
    dash_shift: Vec<f64>,
}

/// The rotation (sin, cos) from tile to screen of a line at each of its `points` (tile and projected
/// position). It follows the line itself: a projection that is not conformal turns every direction
/// differently, and a line widened along the turned tile normal would be too thin.
fn line_rotations(points: &[(P, P, f64)], fallback: &super::RotationGrid, out: &mut Vec<(f64, f64)>) {
    // The directions of the segment from `a` to `b` in both spaces.
    let step = |a: &(P, P, f64), b: &(P, P, f64)| {
        let unit = |a: P, b: P| {
            let d = [b[0] - a[0], b[1] - a[1]];
            let l = (d[0] * d[0] + d[1] * d[1]).sqrt();
            (l > 0.0 && l.is_finite()).then(|| [d[0] / l, d[1] / l])
        };
        unit(a.0, b.0).zip(unit(a.1, b.1))
    };
    let segments = points.len().saturating_sub(1);
    let closed = segments > 1 && points[0].0 == points[segments].0;
    out.clear();
    let mut before = if closed { step(&points[segments - 1], &points[segments]) } else { None };
    for (i, p) in points.iter().enumerate() {
        let after = match points.get(i + 1) {
            Some(q) => step(p, q),
            None if closed => step(&points[0], &points[1]),
            None => None,
        };
        // Between both segments at a join, unless it turns back.
        let both = before
            .zip(after)
            .map(|((t0, s0), (t1, s1))| ([t0[0] + t1[0], t0[1] + t1[1]], [s0[0] + s1[0], s0[1] + s1[1]]));
        let long = |v: P| v[0] * v[0] + v[1] * v[1] > 0.01;
        out.push(match both.filter(|&(t, s)| long(t) && long(s)).or(after).or(before) {
            Some((t, s)) => {
                let (sin, cos) = (t[0] * s[1] - t[1] * s[0], t[0] * s[0] + t[1] * s[1]);
                let l = (sin * sin + cos * cos).sqrt();
                (sin / l, cos / l)
            }
            None => fallback.at(p.0),
        });
        before = after;
    }
}

/// What the triangle strips of a tile share.
struct StripPaint<'a> {
    style: &'a LineStyle<'a>,
    tile: &'a LineTile<'a>,
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    line_mask: Option<&'a raster::Mask>,
    /// Pixels at the integer zoom per tile unit.
    tileratio: f64,
    gradient: Option<Gradient>,
}

#[allow(clippy::too_many_arguments)]
fn draw_feature(
    target: &mut Target,
    scratch: &mut VertexScratch,
    strip: &StripPaint,
    f: &BucketFeature,
    paint: LinePaint,
    dash: Option<&Dash>,
    b: LineSlice<'_>,
    to_world: &impl Fn(P) -> P,
    rotations: Option<&super::RotationGrid>,
    crs: Option<impl Iterator<Item = P>>,
) {
    let StripPaint { style, tile, tileratio, .. } = *strip;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let line_mask = strip.line_mask;
    let gradient = strip.gradient.as_ref();
    let LineStyle { layer, ctx, dpr, floor_zoom, .. } = *style;
    let LineTile { tf, tr, .. } = *tile;
    let LinePaint { opacity, width, gap, offset, blur, c } = paint;
    let pattern = if style.has_pattern {
        let img = match style.const_pattern {
            Some(img) => img,
            None => {
                let prop = layer.paint(crate::expression::style::Paint::LinePattern);
                let v = ctx.eval_paint(layer, prop, Some(f), &tf.tile, tf.tile.overscaled_z as f64);
                super::pattern::image_name(&v).and_then(|n| ctx.images.get(n))
            }
        };
        match img {
            Some(img) => Some(img),
            None => return,
        }
    } else {
        None
    };
    // Vertex shader.
    let aa = 1.0 / dpr / 2.0;
    let gapwidth = gap / 2.0;
    let halfwidth = width / 2.0;
    let offset = -offset;
    let inset = gapwidth + if gapwidth > 0.0 { aa } else { 0.0 };
    let outset =
        gapwidth + halfwidth * if gapwidth > 0.0 { 2.0 } else { 1.0 } + if halfwidth == 0.0 { 0.0 } else { aa };
    let globe_warp = ctx.transform.warp().filter(|w| w.is_globe());
    let world_range = ctx.transform.warp().and_then(|w| w.world_range(&tf.tile));
    let clip_antimeridian = world_range.is_some();
    let [world_lo, world_hi] = world_range.unwrap_or_default().map(|x| x as f32);
    // Choose the vertex loop once per line so the Mercator path has no
    // projected-distance bookkeeping or per-vertex rotation lookup.
    let extrude = |v: &Vertex| {
        let normal_y = if v.up { 1.0 } else { -1.0 };
        let w = to_world(v.pos);
        let [ex, ey] = v.extrude.map(|e| e as f64 / EXTRUDE_SCALE);
        let [nx, ny] = v.offset.map(|o| o as f64 / EXTRUDE_SCALE);
        let ox = offset * nx * normal_y + outset * ex;
        let oy = offset * ny * normal_y + outset * ey;
        (w, ox, oy)
    };
    let blur2 = (blur + 1.0 / dpr) as f32;
    let (outset_f, inset_f) = (outset as f32, inset as f32);
    // Dash texture x per vertex: distance in pixels at the integer tile zoom, in dash periods.
    let floorwidth = if dash.is_none() && pattern.is_none() { width } else { style.dash_width(f, &tf.tile, width) };
    let (sdfgamma, scale_x) = match (&dash, pattern) {
        // The gradient variant of the shader omits the device pixel ratio.
        (Some(d), _) => {
            ((if gradient.is_some() { 1.0 } else { 1.0 / dpr } / d.length) as f32, tileratio / d.length / floorwidth)
        }
        // Pattern: x = linesofar / pattern_size.x * aspect (in pattern repeats).
        (None, Some(img)) => {
            let ds = super::pattern::display_size(img);
            let pattern_size_x = ds[0] as f64 / tileratio;
            let aspect = ds[1] as f64 / floorwidth;
            (0.0, aspect / pattern_size_x)
        }
        (None, None) => (0.0, 0.0),
    };
    let floorwidth_f = floorwidth as f32;
    let dash = dash.filter(|d| !d.is_solid(sdfgamma, floorwidth_f));
    let near_tile = |p: [f64; 2]| {
        (-super::SMOOTH_BUFFER..=EXTENT + super::SMOOTH_BUFFER).contains(&p[0])
            && (-super::SMOOTH_BUFFER..=EXTENT + super::SMOOTH_BUFFER).contains(&p[1])
    };
    let all_near = rotations.is_some() && tile.smooth && b.vertices.iter().all(|v| near_tile(v.pos));
    let needs_along = rotations.is_some() && scale_x != 0.0;
    let needs_broken = rotations.is_some() && !all_near;
    let VertexScratch {
        screen,
        extruded_x,
        points,
        starts,
        point_of,
        broken,
        turns,
        along,
        along_anchors,
        dash_shift,
        ..
    } = scratch;
    screen.clear();
    if clip_antimeridian && globe_warp.is_none() {
        let tile_px = ctx.tile_px(&tf.tile);
        extruded_x.clear();
        extruded_x.extend(b.vertices.iter().map(|v| (v.pos[0] + (extrude(v).1 + tr[0]) * EXTENT / tile_px) as f32));
    }
    if let Some(rotations) = rotations {
        let mut crs = crs.zip(ctx.transform.warp()).map(|(points, warp)| (points, warp, None));
        let mut project_pt = |pos: [f64; 2], w: [f64; 2]| {
            if let Some((points, warp, last)) = &mut crs {
                // Paths can meet at one point, which `CrsPoints` has once.
                return match last {
                    Some((p, s)) if *p == pos => *s,
                    _ => {
                        let s = warp.crs_to_screen(points.next().expect("a CRS point for each vertex"));
                        *last = Some((pos, s));
                        s
                    }
                };
            }
            match tile.quad {
                Some(q) if near_tile(pos) => q.eval(pos),
                _ => ctx.transform.world_to_screen(w),
            }
        };
        // Track projected distance for dashes and patterns. Adjacent paths can share an endpoint.
        points.clear();
        starts.clear();
        point_of.clear();
        screen.reserve(b.vertices.len());
        point_of.reserve(b.vertices.len());
        for path in b.paths() {
            let start = points.len();
            starts.push(start);
            for v in path {
                match points[start..].last() {
                    Some(&(p, ..)) if p == v.pos => {}
                    last => {
                        let c = project_pt(v.pos, extrude(v).0);
                        let d = last.map_or(0.0, |&(_, prev, d)| {
                            // Steps to or from a point off the map (not drawn) add nothing.
                            let step = ((c[0] - prev[0]).powi(2) + (c[1] - prev[1]).powi(2)).sqrt();
                            d + if step.is_finite() { step } else { 0.0 }
                        });
                        points.push((v.pos, c, d));
                    }
                }
                point_of.push(points.len() as u32 - 1);
            }
            line_rotations(&points[start..], rotations, turns);
            let mut shift = None;
            for (v, &i) in path.iter().zip(&point_of[screen.len()..]) {
                let (pos, c, _) = points[i as usize];
                let (sin, cos) = turns[i as usize - start];
                let (_, ox, oy) = extrude(v);
                let [tx, ty] = match shift {
                    Some((at, t)) if at == i => t,
                    _ => {
                        let t = if tr == [0.0, 0.0] {
                            tr
                        } else {
                            let (sin, cos) = rotations.at(pos);
                            [tr[0] * cos - tr[1] * sin, tr[0] * sin + tr[1] * cos]
                        };
                        shift = Some((i, t));
                        t
                    }
                };
                screen.push([c[0] + (ox * cos - oy * sin + tx) * dpr, c[1] + (ox * sin + oy * cos + ty) * dpr]);
            }
        }
    } else if let Some(warp) = globe_warp {
        // Globe: extrude in world space scaled by `projectLineThickness(tileY)` and project onto
        // the sphere, matching MapLibre GL JS `line.vertex.glsl`.
        let g = warp.globeness();
        let planet_scale = warp.planet_scale();
        let ws = ctx.transform.world_size;
        let tile_px = ctx.tile_px(&tf.tile);
        if clip_antimeridian {
            extruded_x.clear();
            extruded_x.reserve(b.vertices.len());
        }
        let cos_lut = super::dem::mercator_cos_lat_lut();
        screen.extend(b.vertices.iter().map(|v| {
            let (w, ox, oy) = extrude(v);
            let my = (w[1] / ws).clamp(0.0, 1.0);
            let cos_lat = super::dem::mercator_cos_lat_with(cos_lut, my) as f64;
            let adj = (1.0 - g) + g * (planet_scale / cos_lat.max(1e-6));
            let dx = ox * adj + tr[0];
            let dy = oy * adj + tr[1];
            if clip_antimeridian {
                extruded_x.push((v.pos[0] + dx * super::EXTENT / tile_px) as f32);
            }
            [w[0] + dx, w[1] + dy]
        }));
        ctx.transform.world_to_screen_batch(screen);
    } else {
        screen.extend(b.vertices.iter().map(|v| {
            let (w, ox, oy) = extrude(v);
            ctx.transform.world_to_screen([w[0] + ox + tr[0], w[1] + oy + tr[1]])
        }));
    }
    // In Mercator the extruded, translated vertices bound the whole strip.
    // Keep the existing smooth-tile restriction for projected views.
    if (!ctx.transform.is_projected() || all_near)
        && super::outside_clip_padded(screen, target.clip, 1.0 + blur2 as f64)
    {
        return;
    }
    // Projected: the distance on the output, in pixels of the integer zoom like `linesofar * tileratio`.
    let has_along = needs_along;
    if has_along {
        edge_anchored_into(
            points,
            starts,
            scale_x / tileratio / dpr / 2f64.powf(ctx.transform.zoom - floor_zoom.max(0.0)),
            along,
            along_anchors,
        );
    }
    // Dashes are measured along the offset line, longer or shorter than the line at its turns
    // (`a_offset_distance`): the dash texture x to subtract per vertex. `offset / u_ratio` is the
    // offset in tile units; projected, it is the offset in pixels of the integer zoom.
    let has_dash_shift = dash.is_some() && offset != 0.0;
    if has_dash_shift {
        let k = if has_along {
            offset / tileratio / 2f64.powf(ctx.transform.zoom - floor_zoom.max(0.0)) * scale_x
        } else {
            // GL JS scales tileSize by the overscale factor, so u_ratio
            // uses the canonical tile width in screen pixels.
            offset * EXTENT / ctx.tile_px(&tf.tile) * scale_x
        };
        offset_distances_into(b, !has_along, k, dash_shift);
    }
    let opacity_f = opacity as f32;
    // Projected: segments across a singularity of the projection are left out (see `bent`).
    broken.clear();
    if needs_broken {
        broken.extend(points.windows(2).map(|w| {
            super::bent(|q| ctx.transform.world_to_screen(to_world(q)), w[0].0, w[1].0, w[0].1, w[1].1, super::BENT_MIN)
        }));
    }
    let solid_opaque = raster::opaque_pixel(c);
    let straight_core = (dash.is_none()
        && pattern.is_none()
        && gradient.is_none()
        && inset_f == 0.0
        && blur2.is_normal()
        && blur2 > 0.0
        && outset_f > blur2)
        .then(|| ((outset_f - blur2) / outset_f) as f64 - 1e-5)
        .filter(|&lim| lim >= 0.25);
    // Solid lines use a SIMD kernel, for single triangles and for pairs making up a quad.
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let solid = (dash.is_none() && pattern.is_none() && gradient.is_none())
        .then(|| super::x4::Line::new(c, outset_f, inset_f, blur2));
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let scalar = |v: &[f32; 2]| super::x4::Line::shade_scalar(c, outset_f, inset_f, blur2, v);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let draw_tri = |target: &mut raster::Target, l4: &super::x4::Line, tri, vary| {
        super::x4::triangle(target, line_mask, tri, vary, &mut { scalar }, &mut |v, k| l4.shade(v, k));
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let draw_quad = |target: &mut raster::Target, l4: &super::x4::Line, q, a, b| {
        if let Some(core_limit) = straight_core
            && draw_straight_solid_quad(target, line_mask, q, a, b, c, solid_opaque, outset_f, blur2, core_limit)
        {
            return;
        }
        super::x4::quad(target, line_mask, q, a, b, &mut { scalar }, &mut |v, k| l4.shade(v, k));
    };
    #[cfg(any(
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    ))]
    let solid = if dash.is_none() && pattern.is_none() && gradient.is_none() {
        super::kernel::LineParams::new(c, outset_f, inset_f, blur2)
    } else {
        None
    };
    #[cfg(any(
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    ))]
    let draw_tri = |target: &mut raster::Target, lp: &super::kernel::LineParams, tri, vary| {
        super::kernel::triangle_line(target, Some(tf.mask), tri, vary, lp);
    };
    #[cfg(any(
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    ))]
    let draw_quad = |target: &mut raster::Target, lp: &super::kernel::LineParams, q, a, b| {
        if let Some(core_limit) = straight_core
            && draw_straight_solid_quad(target, Some(tf.mask), q, a, b, c, solid_opaque, outset_f, blur2, core_limit)
        {
            return;
        }
        super::kernel::quad_line(target, Some(tf.mask), q, a, b, lp);
    };
    // A solid triangle waiting for the next one, to be drawn together as a quad if they make one.
    #[cfg(any(
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64",
        all(target_arch = "wasm32", target_feature = "simd128")
    ))]
    let mut pending: Option<([usize; 3], [[f64; 2]; 3], [[f32; 2]; 3])> = None;
    #[cfg(any(
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64",
        all(target_arch = "wasm32", target_feature = "simd128")
    ))]
    let flush = |target: &mut raster::Target, pending: &mut Option<([usize; 3], [[f64; 2]; 3], [[f32; 2]; 3])>| {
        if let Some((_, tri, vary)) = pending.take()
            && let Some(s) = &solid
        {
            draw_tri(target, s, tri, vary);
        }
    };
    for t in b.triangles() {
        if !broken.is_empty() {
            let k = t.map(|i| point_of[i] as usize);
            let (lo, hi) = (k.iter().min().unwrap(), k.iter().max().unwrap());
            if hi > lo && broken[*lo] {
                continue;
            }
        }
        let tri = [screen[t[0]], screen[t[1]], screen[t[2]]];
        #[cfg(feature = "render-tests")]
        if target.counting_fragments() {
            target.count_triangle(tf.mask, tri);
            continue;
        }
        if globe_warp.is_some() && !tri.iter().all(|p| p[0].is_finite() && p[1].is_finite()) {
            continue;
        }
        let tx = if clip_antimeridian { t.map(|i| extruded_x[i]) } else { [0.0; 3] };
        let straddles_x = if clip_antimeridian {
            if tx.iter().all(|&x| x < world_lo) || tx.iter().all(|&x| x > world_hi) {
                continue;
            }
            tx.iter().any(|&x| !(world_lo..=world_hi).contains(&x))
        } else {
            false
        };
        // All three vertices of a triangle share the split row.
        let split = b.vertices[t[0]].split as usize;
        let mut shade = |v: &[f32; 5]| {
            if straddles_x && !(world_lo..=world_hi).contains(&v[4]) {
                return None;
            }
            let d = (v[0] * v[0] + v[1] * v[1]).sqrt() * outset_f;
            let mut alpha = ((d - (inset_f - blur2)).min(outset_f - d) / blur2).clamp(0.0, 1.0);
            if let Some(dash) = &dash {
                alpha *= dash.coverage(v[2], v[1], sdfgamma / floorwidth_f);
            }
            if let Some(img) = pattern {
                let x = v[2] - v[2].floor();
                let color = super::pattern::sample_line(img, x, 0.5 * v[1] + 0.5);
                return Some(color.map(|k| k * alpha * opacity_f));
            }
            match gradient {
                Some(g) => Some(g.sample(v[3], split).map(|k| k * alpha * opacity_f)),
                None => Some(c.map(|k| k * alpha)),
            }
        };
        let vary = [0, 1, 2].map(|k| {
            let i = t[k];
            let v = &b.vertices[i];
            let x = if has_along { along[point_of[i] as usize] } else { v.linesofar * scale_x }
                - if has_dash_shift { dash_shift[i] } else { 0.0 };
            [if v.round { 1.0 } else { 0.0 }, if v.up { 1.0 } else { -1.0 }, x as f32, v.uv_x, tx[k]]
        });
        #[cfg(any(
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64",
            all(target_arch = "wasm32", target_feature = "simd128")
        ))]
        if !straddles_x && let Some(s) = &solid {
            // Only (round, up) are read: the other varyings are left out.
            let vary = vary.map(|v| [v[0], v[1]]);
            if let Some((pt, ptri, pvary)) = pending
                && let Some(q) = raster::convex_quad(pt, t, screen)
            {
                pending = None;
                draw_quad(target, s, q, (ptri, pvary), (tri, vary));
                continue;
            }
            flush(target, &mut pending);
            pending = Some((t, tri, vary));
            continue;
        }
        #[cfg(any(
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64",
            all(target_arch = "wasm32", target_feature = "simd128")
        ))]
        flush(target, &mut pending);
        raster::triangle(target, Some(tf.mask), tri, vary, &mut shade);
    }
    #[cfg(any(
        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64",
        all(target_arch = "wasm32", target_feature = "simd128")
    ))]
    flush(target, &mut pending);
}

/// Fast path for straight solid-color line quads (`round == 0`, `inset == 0`): analytically splits
/// each scanline into narrow `sqrt`-free AA fringes and an `alpha == 1` interior core filled via
/// `replace_run` / `blend_run`.
#[cfg(any(
    all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
    target_arch = "x86_64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
#[allow(clippy::too_many_arguments)]
fn draw_straight_solid_quad(
    target: &mut raster::Target,
    mask: Option<&raster::Mask>,
    q: [[f64; 2]; 4],
    a: ([[f64; 2]; 3], [[f32; 2]; 3]),
    b: ([[f64; 2]; 3], [[f32; 2]; 3]),
    c: raster::Rgba,
    opaque_px: Option<[u8; 4]>,
    outset_f: f32,
    blur2: f32,
    core_limit: f64,
) -> bool {
    if !a.1.iter().all(|v| v[0] == 0.0) || !b.1.iter().all(|v| v[0] == 0.0) {
        return false;
    }
    let Some(quad) = raster::QuadSetup::new(target.clip, q, a, b) else {
        return true;
    };
    quad.setup.runs(|y, x0, x1| {
        let (cut, l, r) = quad.row(y, x0, x1);
        if x0 < cut {
            shade_straight_line_span(
                target,
                mask,
                y,
                x0..cut,
                l.row[1],
                l.gx[1],
                l.p0x,
                c,
                opaque_px,
                outset_f,
                blur2,
                core_limit,
            );
        }
        if cut < x1 {
            shade_straight_line_span(
                target,
                mask,
                y,
                cut..x1,
                r.row[1],
                r.gx[1],
                r.p0x,
                c,
                opaque_px,
                outset_f,
                blur2,
                core_limit,
            );
        }
    });
    true
}

#[cfg(any(
    all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
    target_arch = "x86_64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
#[allow(clippy::too_many_arguments)]
#[inline]
fn shade_straight_line_span(
    target: &mut raster::Target,
    mask: Option<&raster::Mask>,
    y: usize,
    xs: std::ops::Range<usize>,
    row_up: f64,
    gx_up: f64,
    p0x: f64,
    c: raster::Rgba,
    opaque_px: Option<[u8; 4]>,
    outset_f: f32,
    blur2: f32,
    core_limit: f64,
) {
    let (xs, mask) = match mask.and_then(|m| m.clip_run(y, xs.start, xs.end)) {
        Some(r) => (r, None),
        None => (xs, mask),
    };
    if xs.is_empty() {
        return;
    }
    let row_base = y * target.w;
    let inv_blur = 1.0 / blur2;
    let shade_fringe = |target: &mut raster::Target, range: std::ops::Range<usize>| {
        for x in range {
            let i = row_base + x;
            if !target.visible(i) || mask.is_some_and(|m| !m.get(x, y)) {
                continue;
            }
            let up = (row_up + gx_up * (x as f64 + 0.5 - p0x)) as f32;
            let d = up.abs() * outset_f;
            let alpha = ((outset_f - d) * inv_blur).clamp(0.0, 1.0);
            if alpha > 0.0 {
                target.blend(i, c.map(|k| k * alpha));
            }
        }
    };
    if mask.is_some() {
        shade_fringe(target, xs);
        return;
    }
    if gx_up.abs() <= 1e-12 {
        if row_up.abs() <= core_limit {
            if let Some(px) = opaque_px {
                target.replace_run(row_base + xs.start..row_base + xs.end, px);
            } else {
                target.blend_run(None, y, xs, c, 1);
            }
        } else {
            let d = (row_up as f32).abs() * outset_f;
            let alpha = ((outset_f - d) * inv_blur).clamp(0.0, 1.0);
            if alpha > 0.0 {
                target.blend_run(None, y, xs, c.map(|k| k * alpha), 1);
            }
        }
        return;
    }
    let t_a = (-core_limit - row_up) / gx_up + p0x - 0.5;
    let t_b = (core_limit - row_up) / gx_up + p0x - 0.5;
    let (lo_f, hi_f) = if t_a <= t_b { (t_a, t_b) } else { (t_b, t_a) };
    let core_x0 = (lo_f.ceil() as i64).clamp(xs.start as i64, xs.end as i64) as usize;
    let core_x1 = (hi_f.floor() as i64 + 1).clamp(core_x0 as i64, xs.end as i64) as usize;
    shade_fringe(target, xs.start..core_x0);
    if core_x0 < core_x1 {
        if let Some(px) = opaque_px {
            target.replace_run(row_base + core_x0..row_base + core_x1, px);
        } else {
            target.blend_run(None, y, core_x0..core_x1, c, 1);
        }
    }
    shade_fringe(target, core_x1..xs.end);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn straight_solid_quad_matches_triangle_rasterizer() {
        let outset = 12.5f32;
        let blur2 = 1.5f32;
        let core_limit = ((outset - blur2) / outset) as f64 - 1e-5;
        let quads: &[([[f64; 2]; 4], [[f32; 2]; 4])] = &[
            // Horizontal thick line
            ([[4.0, 8.0], [58.0, 8.0], [58.0, 33.0], [4.0, 33.0]], [[0.0, -1.0], [0.0, -1.0], [0.0, 1.0], [0.0, 1.0]]),
            // Diagonal thick line
            (
                [[10.0, 4.0], [52.0, 26.0], [40.0, 48.0], [-2.0, 26.0]],
                [[0.0, -1.0], [0.0, -1.0], [0.0, 1.0], [0.0, 1.0]],
            ),
        ];
        for c in [[0.8, 0.2, 0.1, 1.0], [0.4, 0.1, 0.3, 0.5]] {
            let opaque_px = raster::opaque_pixel(c);
            for &(q, v) in quads {
                let a = ([q[0], q[1], q[2]], [v[0], v[1], v[2]]);
                let b = ([q[0], q[2], q[3]], [v[0], v[2], v[3]]);
                let mut actual = raster::Target::cleared(64, 64, [20, 30, 40, 255]);
                let mut expected = raster::Target::cleared(64, 64, [20, 30, 40, 255]);
                assert!(draw_straight_solid_quad(&mut actual, None, q, a, b, c, opaque_px, outset, blur2, core_limit));
                let mut shade = |vv: &[f32; 2]| {
                    let d = (vv[0] * vv[0] + vv[1] * vv[1]).sqrt() * outset;
                    let alpha = ((d + blur2).min(outset - d) / blur2).clamp(0.0, 1.0);
                    Some(c.map(|k| k * alpha))
                };
                raster::triangle(&mut expected, None, a.0, a.1, &mut shade);
                raster::triangle(&mut expected, None, b.0, b.1, &mut shade);
                assert_eq!(actual.px, expected.px);
            }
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
        assert!(b.vertices.iter().all(|v| v.uv_x == 0.0 && v.split == 1));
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
    fn solid_line_mask_requires_full_rectangular_coverage() {
        let mut mask = raster::Mask::from_quad(8, 8, [[1., 1.], [7., 1.], [7., 7.], [1., 7.]]);
        assert!(solid_line_mask(&mask, [1, 1, 7, 7]).is_none());
        assert!(solid_line_mask(&mask, [2, 2, 6, 6]).is_none());
        for clip in [[0, 1, 7, 7], [1, 0, 7, 7], [1, 1, 8, 7], [1, 1, 7, 8]] {
            assert!(solid_line_mask(&mask, clip).is_some());
        }
        mask.subtract(&raster::Mask::from_quad(8, 8, [[3., 3.], [5., 3.], [5., 5.], [3., 5.]]));
        assert!(!mask.get(4, 4));
        assert!(solid_line_mask(&mask, [1, 1, 7, 7]).is_some());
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
        assert_eq!(promoted.vertices.len(), tess.vertices.len());
        for (a, b) in promoted.vertices.iter().zip(&tess.vertices) {
            assert_eq!(a.pos, b.pos);
            assert_eq!(a.extrude, b.extrude);
            assert_eq!(a.offset, b.offset);
            assert_eq!(a.round, b.round);
            assert_eq!(a.up, b.up);
            assert_eq!(a.linesofar, b.linesofar);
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
