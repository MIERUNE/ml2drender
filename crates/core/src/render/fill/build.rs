//! Builds a tile's `FillBucket`: joins rings to polygons, and shapes them for the projection.

use super::{FillBucket, FillPolygon, RingCheck, bent_short_edge, folded, projected_ring_outline, triangle_outline};
use crate::mvt;
use crate::render::densify::{CheckedEdges, OrthoBend, subdivide};
use crate::render::patch::Edits;
use crate::render::{
    BucketPaths, CrsOffsets, Ctx, EXTENT, GeomType, Granularity, Layer, RefCell, RenderTile, Rounding, SMOOTH_BUFFER,
    Split, TileFeatures, UNPROJECTED, append_packed_scaled, bent, bounds_overlap, classify_paths, rounded, scale_point,
    signed_area,
};
use crate::reproject::Warp;
use std::cell::OnceCell;
use std::ops::Range;

pub(super) fn rounding(tf: &TileFeatures, meters: f64) -> Option<Rounding> {
    (meters > 0.).then(|| Rounding { distance: rounded::tile_units(meters, tf.tile.canonical), ..Default::default() })
}

impl FillBucket {
    pub(in crate::render) fn new(layer: &Layer, ctx: &Ctx, tf: &TileFeatures, meters: f64) -> Self {
        Self::build(layer, ctx, tf, meters, None)
    }

    /// When building for one frame, reject disjoint polygons against the same
    /// padded Mercator bounds as FillTile::shape. Classify holes before culling.
    pub(super) fn build(layer: &Layer, ctx: &Ctx, tf: &TileFeatures, meters: f64, area: Option<[f32; 4]>) -> Self {
        let mut rounding = rounding(tf, meters);
        let unsorted = layer.layer_type() != &crate::LayerType::Fill || layer.layout("fill-sort-key").is_constant();
        let selection = ctx.geometry_selection(layer, tf, "fill-sort-key");
        let per_feature = selection.per_feature();
        let count = selection.len();
        let projection = if count == 0 { None } else { MeshProjection::new(layer, ctx, &tf.tile) };
        let loader = (count > 0 && (projection.is_some() || rounding.is_some()))
            .then(|| BucketPaths::loader(ctx, tf, Granularity::Fill));
        let scale = EXTENT / tf.layer.extent as f64;
        let int_scale = scale.trunc() == scale;
        let mut rings = BucketPaths::default();
        let mut mesh = MeshBuilder::default();
        let mut groups = Vec::new();
        let mut representative = None;
        for i in 0..count {
            let index = selection.index(i);
            if tf.layer.features[index].ty == GeomType::Point {
                continue;
            }
            representative.get_or_insert(i);
            let first = mesh.polygons.len();
            if loader.is_none()
                && mesh.try_add_single_mercator_ring(
                    &tf.layer.features[index].geometry,
                    scale,
                    int_scale,
                    area,
                    &mut rings,
                )
            {
                if per_feature {
                    groups.push((i, first..mesh.polygons.len()));
                }
                continue;
            }
            if let Some(loader) = loader.as_ref() {
                rings.load_with_loader(tf, index, rounding.as_mut(), loader);
            }
            // A single feature can hold thousands of disjoint buildings.
            // Reserve the full input only when keeping all its polygons.
            if projection.is_none() && area.is_none() && rings.iter().len() > 1 {
                mesh.points.reserve(rings.points.len());
                mesh.ring_lens.reserve(rings.iter().len());
            }
            classify_paths(rings.iter(), 500, |polygon| {
                if let [(_, i)] = polygon
                    && projection.is_none()
                {
                    mesh.add_ring(rings.path(*i), area);
                } else {
                    mesh.add(&rings, polygon.iter().map(|&(_, i)| i), projection.as_ref());
                }
            });
            if per_feature {
                groups.push((i, first..mesh.polygons.len()));
            }
        }
        // Buckets outlive the build, often for many renders. Drop the growth slack, and the
        // features themselves when drawing reads only constants from the first one.
        let MeshBuilder { mut polygons, mut points, mut ring_lens, mut crs, mut triangles, mut outline, .. } = mesh;
        let features = selection.finish(ctx, layer, tf, representative);
        if !per_feature && !features.is_empty() {
            groups = vec![(0, 0..polygons.len())];
        }
        groups.shrink_to_fit();
        polygons.shrink_to_fit();
        points.shrink_to_fit();
        crs.shrink_to_fit();
        ring_lens.shrink_to_fit();
        triangles.shrink_to_fit();
        outline.shrink_to_fit();
        Self {
            features,
            groups,
            polygons,
            bounds: Default::default(),
            points,
            crs,
            ring_lens,
            triangles: RefCell::new(triangles),
            outline: RefCell::new(outline),
            edge_cache: Default::default(),
            unused_mesh: 0,
            edits: Edits::new(per_feature && ctx.transform.warp().is_none() && unsorted),
        }
    }
}

/// The polygons that `rings` make up, each with its outer ring first.
pub(super) fn each_polygon(rings: &BucketPaths, mut f: impl FnMut(&[usize])) {
    // Fast path: most features (e.g. buildings) are a single ring and need no hole classification.
    if rings.iter().len() == 1 {
        return f(&[0]);
    }
    let mut indices = Vec::new();
    classify_paths(rings.iter(), 500, |polygon| {
        indices.clear();
        indices.extend(polygon.iter().map(|&(_, i)| i));
        f(&indices);
    });
}

/// How a projected output shapes the polygons of one tile.
struct MeshProjection<'a, P> {
    ctx: &'a Ctx<'a>,
    tile: &'a RenderTile,
    /// Tile units to the CRS, and how far a chord may be from its curve there.
    project: P,
    tol: f64,
    /// The longest edge of a triangle in tile units.
    step: f64,
    /// `Ctx::smooth_tile` and `Ctx::flat_tile`: every polygon in the bucket shares the same buffered tile.
    smooth: bool,
    flat: bool,
    ortho: Option<OrthoBend>,
    globe: Option<&'a Warp>,
    pure_globe: bool,
    /// Whether the rings of a pure globe's polygons are enough to draw them. Patterns, extrusions and
    /// the extension to a pole need triangles.
    solid_globe: bool,
    /// Whether drawing reads the points in the CRS.
    keep_crs: bool,
    one_to_one: bool,
    /// Whether the tile borders a pole of a globe.
    north: bool,
    south: bool,
    /// The other projections' polar caps, for tiles that touch Mercator's edge.
    capped: Option<&'a Warp>,
}

fn near_tile(p: &[f64; 2]) -> bool {
    p.iter().all(|v| (-SMOOTH_BUFFER..=EXTENT + SMOOTH_BUFFER).contains(v))
}

impl<'a> MeshProjection<'a, ()> {
    /// `None` for Mercator.
    fn new(
        layer: &Layer,
        ctx: &'a Ctx<'a>,
        tile: &'a RenderTile,
    ) -> Option<MeshProjection<'a, impl Fn([f64; 2]) -> [f64; 2]>> {
        let warp = ctx.transform.warp()?;
        let (project, tol, split) = ctx.tile_to_crs(tile, Granularity::Fill)?;
        let globe = Some(warp).filter(|w| w.is_globe());
        let smooth = ctx.smooth_tile(tile);
        let keep_crs = globe.is_none() && !smooth;
        // A fitted cubic has different curvature. Keep its ordinary midpoint test.
        let ortho = warp.orthographic_sphere().and_then(|(radius, _)| {
            ctx.tile_cubic(warp, tile).is_none().then(|| OrthoBend::new(tile.canonical.z, radius))
        });
        let (top, bottom) = (tile.canonical.y == 0, tile.canonical.y == (1u32 << tile.canonical.z) - 1);
        let pure_globe = globe.is_some_and(|w| w.globeness() >= 0.9999);
        let solid = layer.layer_type() == &crate::LayerType::Fill
            && !layer.paint_properties().is_set(crate::expression::style::Paint::FillPattern);
        Some(MeshProjection {
            ctx,
            tile,
            project,
            tol,
            // On a globe's grid a ring's segments stay whole (none is over a cell's
            // diagonal), and the triangles inside need be no finer than elsewhere.
            step: match split {
                Split::Even(step) => step,
                Split::Grid { .. } => ctx.globe_fill_step(tile),
            },
            smooth,
            flat: smooth && ctx.flat_tile(tile),
            ortho,
            globe,
            pure_globe,
            solid_globe: pure_globe && solid && !top && !bottom,
            keep_crs,
            one_to_one: keep_crs && warp.one_to_one(),
            north: top && globe.is_some_and(|w| w.has_pole(1.0)),
            south: bottom && globe.is_some_and(|w| w.has_pole(-1.0)),
            capped: (globe.is_none() && (top || bottom)).then_some(warp),
        })
    }
}

impl<P: Fn([f64; 2]) -> [f64; 2]> MeshProjection<'_, P> {
    /// Whether the polygon goes on beyond the world's copy that its tile draws.
    fn crosses_cut(&self, points: &[[f64; 2]]) -> bool {
        self.tile.canonical.z == 0 && points.iter().any(|q| q[0] < 0.0 || q[0] > EXTENT)
    }

    /// Whether a ring leaves the map. Completes `crs`, the projected `points`, up to the first that does.
    fn leaves_map(&self, points: &[[f64; 2]], crs: &mut Vec<[f64; 2]>) -> bool {
        if self.smooth {
            return false;
        }
        crs.resize(points.len(), UNPROJECTED);
        crs.iter_mut().zip(points).any(|(q, &p)| {
            if *q == UNPROJECTED {
                *q = (self.project)(p);
            }
            !q[0].is_finite()
        })
    }

    /// Whether the polygon goes on to a pole that Mercator leaves out.
    fn has_cap(&self, points: &[[f64; 2]], ring_lens: &[usize]) -> bool {
        self.capped.is_some_and(|warp| {
            let (to_world, ws) = (self.ctx.tile_to_world(self.tile), self.ctx.transform.world_size);
            let mut rest = points;
            let rings: Vec<Vec<[f64; 2]>> = ring_lens
                .iter()
                .map(|&len| {
                    let (ring, after) = rest.split_at(len);
                    rest = after;
                    ring.iter().map(|&p| to_world(p).map(|v| v / ws)).collect()
                })
                .collect();
            !warp.polar_caps(&rings).is_empty()
        })
    }

    /// Whether `draw_globe_poles` extends the polygon's triangles to a pole.
    fn borders_pole(&self, points: &[[f64; 2]]) -> bool {
        let borders = |out: &dyn Fn(f64) -> f64| {
            points.iter().filter(|p| out(p[1]) >= 0.0).count() >= 2 || points.iter().any(|p| out(p[1]) > 0.0)
        };
        self.north && borders(&|y| -y) || self.south && borders(&|y| y - EXTENT)
    }

    /// Whether the triangles are fine enough as they are.
    fn is_flat(&self, points: &[[f64; 2]], indices: &[u32]) -> bool {
        let step2 = self.step * self.step;
        let short = |i: u32, j: u32| {
            let (p, q) = (points[i as usize], points[j as usize]);
            (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) <= step2
        };
        self.flat
            && self.tol.is_finite()
            && points.iter().all(near_tile)
            && indices.as_chunks::<3>().0.iter().all(|&[a, b, c]| short(a, b) && short(b, c) && short(c, a))
    }

    /// The longest edge of a triangle in the world (= 1).
    fn step_world(&self) -> f64 {
        self.step / (EXTENT * (1u64 << self.tile.canonical.z) as f64)
    }

    /// Squared distance from the globe's center within which triangles need no further check.
    fn safe_radius_sq(&self) -> f64 {
        if !self.tol.is_infinite() {
            return 0.0;
        }
        self.globe.map_or(0.0, |w| w.globe_safe_radius_sq(self.step_world()))
    }

    /// Whether the rings, projected to `crs`, bound the projected polygon on a pure globe: they are in
    /// view, their edges are as fine as those of triangles, and they do not turn over.
    fn rings_hold(&self, points: &[[f64; 2]], ring_lens: &[usize], crs: &[[f64; 2]]) -> bool {
        let whole = self.smooth && points.iter().all(near_tile);
        if !whole && crs.len() < points.len() {
            return false;
        }
        let safe_r2 = if self.step_world() <= 0.125 { self.safe_radius_sq() } else { 0.0 };
        let inside = |q: [f64; 2]| q[0] * q[0] + q[1] * q[1] < safe_r2;
        let mut start = 0;
        ring_lens.iter().all(|&len| {
            let ring = start..start + len;
            start += len;
            (whole || signed_area(&points[ring.clone()]) * signed_area(&crs[ring.clone()]) < 0.0)
                && ring.clone().all(|i| {
                    let j = if i + 1 == ring.end { ring.start } else { i + 1 };
                    let (a, b) = (points[i], points[j]);
                    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) <= self.step * self.step
                        && (whole
                            || inside(crs[i]) && inside(crs[j])
                            || a == b
                            || !bent(&self.project, a, b, crs[i], crs[j], 0.0))
                })
        })
    }

    /// Whether subdivided triangles still do not follow the projection, or turn over.
    fn bends(
        &self,
        points: &[[f64; 2]],
        indices: &[u32],
        crs: &mut Vec<[f64; 2]>,
        safe_r2: f64,
        checked: &mut CheckedEdges,
    ) -> bool {
        let project = &self.project;
        let near = points.iter().all(near_tile);
        // Only skip checks inside the area sampled by `Ctx::smooth_tile`.
        if self.smooth && near {
            return bent_short_edge(points, indices, project);
        }
        // Fill any vertices that `subdivide` did not need to project.
        crs.resize(points.len(), [f64::INFINITY; 2]);
        for (c, &p) in crs.iter_mut().zip(points) {
            if c[0] == f64::INFINITY {
                *c = project(p);
            }
        }
        // On a pure globe, any subdivided edge (`<= step_world <= 45°`) with both
        // endpoints inside `safe_r2` cannot cross the horizon or bend by > 25%.
        let skip_interior_bend = safe_r2 > 0.0 && self.step_world() <= 0.125;
        let ortho = self.ortho.as_ref().filter(|_| near);
        let inside = |q: [f64; 2]| q[0] * q[0] + q[1] * q[1] < safe_r2;
        checked.reset(indices.len());
        crs.iter().any(|p| !p[0].is_finite())
            || indices.as_chunks::<3>().0.iter().any(|t| {
                (0..3).any(|i| {
                    let (a, b) = (t[i] as usize, t[(i + 1) % 3] as usize);
                    if skip_interior_bend && inside(crs[a]) && inside(crs[b]) {
                        return false;
                    }
                    // Both endpoints are finite. A hidden midpoint also
                    // yields false in bent. The fold check below still runs.
                    if ortho.is_some_and(|o| o.straight(points[a], points[b], crs[a], crs[b])) {
                        return false;
                    }
                    checked.test(a, b, || bent(project, points[a], points[b], crs[a], crs[b], 0.0))
                })
            })
            || self.globe.is_none() && folded(crs, indices)
    }
}

/// The parts of a `FillBucket` that grow with each polygon, and buffers for the current one.
#[derive(Default)]
struct MeshBuilder {
    polygons: Vec<FillPolygon>,
    points: Vec<[f64; 2]>,
    ring_lens: Vec<usize>,
    crs: CrsOffsets,
    triangles: Vec<u32>,
    outline: Vec<[u32; 2]>,

    /// The polygon's points in the CRS, as far as they are known.
    projected: Vec<[f64; 2]>,
    /// The polygon's triangles.
    indices: Vec<u32>,
    holes: Vec<u32>,
    earcut: Option<earcut::Earcut<f64>>,
    checked: CheckedEdges,
    outline_edges: Vec<u64>,
    rings: RingCheck,
}

impl MeshBuilder {
    /// Decode a Mercator polygon feature directly into `self.points`, handling single-ring
    /// features in place with O(1) bounds from raw coordinates. Multi-ring features are moved
    /// into `rings` and return `false` so the caller runs `classify_paths`.
    fn try_add_single_mercator_ring(
        &mut self,
        geometry: &mvt::Geometry,
        scale: f64,
        int_scale: bool,
        area: Option<[f32; 4]>,
        rings: &mut BucketPaths,
    ) -> bool {
        let start = self.points.len();
        rings.offsets.clear();
        rings.offsets.push(u32::try_from(start).expect("too many bucket vertices"));
        let (min_x, min_y, max_x, max_y) = if let mvt::Geometry::Packed(packed) = geometry
            && packed.cached().is_none()
        {
            let ([lx, ly], [hx, hy]) = append_packed_scaled(packed, &mut self.points, &mut rings.offsets, scale);
            (lx, ly, hx, hy)
        } else {
            let (mut min_x, mut min_y, mut max_x, mut max_y) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
            for line in geometry.iter() {
                self.points.reserve(line.len());
                for &p in line {
                    min_x = min_x.min(p[0]);
                    min_y = min_y.min(p[1]);
                    max_x = max_x.max(p[0]);
                    max_y = max_y.max(p[1]);
                    let q = [p[0] as f64 * scale, p[1] as f64 * scale];
                    self.points.push(if int_scale { q } else { q.map(f64::round) });
                }
                rings.offsets.push(u32::try_from(self.points.len()).expect("too many bucket vertices"));
            }
            (min_x, min_y, max_x, max_y)
        };
        match rings.offsets.len() {
            // Empty or malformed geometry: match `classify_paths`'s empty polygon entry.
            0 | 1 => {
                self.points.truncate(start);
                let ring_start = self.ring_lens.len();
                self.polygons.push(self.polygon_with_bounds(start, ring_start, FillPolygon::bounds_of(&[])));
                true
            }
            // Common single-ring feature: points are already in place and bounds are known.
            2 => {
                let bounds = if min_x <= max_x {
                    let [l, t] = scale_point(&[min_x, min_y], scale);
                    let [r, b] = scale_point(&[max_x, max_y], scale);
                    FillPolygon::bounds_from([l, t, r, b])
                } else {
                    FillPolygon::bounds_of(&[])
                };
                if area.is_some_and(|a| !bounds_overlap(bounds, a)) {
                    self.points.truncate(start);
                    return true;
                }
                let ring_start = self.ring_lens.len();
                self.ring_lens.push(self.points.len() - start);
                self.polygons.push(self.polygon_with_bounds(start, ring_start, bounds));
                true
            }
            // Multi-ring feature: hand decoded points back to `rings` for `classify_paths`.
            _ => {
                rings.points.clear();
                rings.crs.clear();
                rings.points.extend_from_slice(&self.points[start..]);
                self.points.truncate(start);
                let base = start as u32;
                for o in &mut rings.offsets {
                    *o -= base;
                }
                false
            }
        }
    }

    /// A Mercator polygon without holes. Check the source slice before copying it.
    fn add_ring(&mut self, ring: &[[f64; 2]], area: Option<[f32; 4]>) {
        let bounds = FillPolygon::bounds_of(ring);
        if area.is_some_and(|a| !bounds_overlap(bounds, a)) {
            return;
        }
        let start = self.points.len();
        let ring_start = self.ring_lens.len();
        self.ring_lens.push(ring.len());
        self.points.extend_from_slice(ring);
        self.polygons.push(self.polygon_with_bounds(start, ring_start, bounds));
    }

    /// Add the polygon made up of some of `rings`, the outer one first.
    fn add<P: Fn([f64; 2]) -> [f64; 2]>(
        &mut self,
        rings: &BucketPaths,
        polygon: impl Iterator<Item = usize>,
        projection: Option<&MeshProjection<P>>,
    ) {
        let (start, ring_start) = (self.points.len(), self.ring_lens.len());
        self.holes.clear();
        // Rings bring the points projected to test their bends.
        self.projected.clear();
        for (k, j) in polygon.enumerate() {
            if k != 0 {
                self.holes.push((self.points.len() - start) as u32);
            }
            let ring = rings.path(j);
            self.ring_lens.push(ring.len());
            self.points.extend_from_slice(ring);
            self.projected.extend_from_slice(rings.path_crs(j));
        }
        let polygon = match projection {
            Some(projection) => self.project(projection, start, ring_start),
            // Defer Mercator triangulation until a polygon is actually drawn on screen.
            None => self.polygon(start, ring_start),
        };
        self.polygons.push(polygon);
    }

    /// The polygon from the points and rings added last, without a mesh.
    fn polygon(&self, start: usize, ring_start: usize) -> FillPolygon {
        self.polygon_with_bounds(start, ring_start, FillPolygon::bounds_of(&self.points[start..]))
    }

    fn polygon_with_bounds(&self, start: usize, ring_start: usize, bounds: [f32; 4]) -> FillPolygon {
        FillPolygon {
            crs: 0,
            bounds,
            outline: Default::default(),
            points: start..self.points.len(),
            ring_lens: ring_start..self.ring_lens.len(),
            triangles: Default::default(),
            edge: false,
            ring_outline: false,
            rings: false,
        }
    }

    fn project<P: Fn([f64; 2]) -> [f64; 2]>(
        &mut self,
        projection: &MeshProjection<P>,
        start: usize,
        ring_start: usize,
    ) -> FillPolygon {
        // An off-map ring vertex already forces `bends` to select edge_triangles. That path
        // retriangulates the clipped rings in screen space. Keep tile triangles where they can
        // supply a polar cap.
        let points = &self.points[start..];
        let off_map = projection.leaves_map(points, &mut self.projected);
        // One mesh with the cap, so that no seam shows between them.
        if projection.has_cap(points, &self.ring_lens[ring_start..]) || off_map && !projection.borders_pole(points) {
            let none = self.triangles.len()..self.triangles.len();
            return FillPolygon { triangles: OnceCell::from(none), edge: true, ..self.polygon(start, ring_start) };
        }
        if projection.one_to_one
            && !off_map
            && let Some(outline) = self.ring_outline(projection, start, ring_start)
        {
            let crs = self.crs.len() as u32;
            self.projected.iter().for_each(|&q| self.crs.push(q));
            return FillPolygon {
                crs,
                outline: OnceCell::from(super::Outline::Stored(outline)),
                rings: true,
                ..self.polygon(start, ring_start)
            };
        }
        if projection.solid_globe && !off_map && self.points.len() - start > 4 {
            let (points, ring_lens) = (&self.points[start..], &self.ring_lens[ring_start..]);
            let first = self.outline.len();
            if !projection.crosses_cut(points)
                && projection.rings_hold(points, ring_lens, &self.projected)
                && self.rings.outline(points, ring_lens, &mut self.outline)
            {
                return FillPolygon {
                    outline: OnceCell::from(super::Outline::Stored(first..self.outline.len())),
                    ring_outline: true,
                    ..self.polygon(start, ring_start)
                };
            }
        }
        // On a flat projected tile, a polygon inside the smooth buffer whose bounding box
        // diagonal fits within `step` guarantees every earcut triangle edge <= `step`.
        // `is_flat` would always return true, so defer triangulation just like Mercator.
        if projection.flat && projection.tol.is_finite() && !off_map {
            let points = &self.points[start..];
            if !points.is_empty() {
                let bounds = FillPolygon::bounds_of(points);
                if f64::from(bounds[0]) >= -SMOOTH_BUFFER
                    && f64::from(bounds[2]) <= EXTENT + SMOOTH_BUFFER
                    && f64::from(bounds[1]) >= -SMOOTH_BUFFER
                    && f64::from(bounds[3]) <= EXTENT + SMOOTH_BUFFER
                {
                    let dx = f64::from(bounds[2]) - f64::from(bounds[0]);
                    let dy = f64::from(bounds[3]) - f64::from(bounds[1]);
                    if dx * dx + dy * dy <= projection.step * projection.step {
                        return FillPolygon {
                            crs: 0,
                            bounds,
                            outline: Default::default(),
                            points: start..self.points.len(),
                            ring_lens: ring_start..self.ring_lens.len(),
                            triangles: Default::default(),
                            edge: false,
                            ring_outline: false,
                            rings: false,
                        };
                    }
                }
            }
        }
        self.indices.clear();
        self.earcut.get_or_insert_with(earcut::Earcut::new).earcut_slice(
            &self.points[start..],
            &self.holes,
            &mut self.indices,
        );
        let (edge, outline) = self.refine(projection, start, off_map);
        let crs = self.crs.len() as u32;
        if projection.keep_crs && !edge {
            let points = &self.points[start..];
            self.projected.resize(points.len(), UNPROJECTED);
            for (&q, &p) in self.projected.iter().zip(points) {
                self.crs.push(if q == UNPROJECTED { (projection.project)(p) } else { q });
            }
        }
        let first = self.triangles.len();
        self.triangles.extend_from_slice(&self.indices);
        FillPolygon {
            crs,
            triangles: OnceCell::from(first..self.triangles.len()),
            edge,
            ring_outline: outline.is_some(),
            outline: outline.map(super::Outline::Stored).map(OnceCell::from).unwrap_or_default(),
            ..self.polygon(start, ring_start)
        }
    }

    /// The outline of a polygon that its projected rings bound (`FillPolygon::rings`).
    fn ring_outline<P: Fn([f64; 2]) -> [f64; 2]>(
        &mut self,
        projection: &MeshProjection<P>,
        start: usize,
        ring_start: usize,
    ) -> Option<Range<usize>> {
        let (points, crs, first) = (&self.points[start..], &self.projected, self.outline.len());
        let straight = |i: usize, j: usize| {
            let (a, b) = (points[i], points[j]);
            projection.ortho.as_ref().is_some_and(|o| o.straight(a, b, crs[i], crs[j]))
                || !bent(&projection.project, a, b, crs[i], crs[j], 0.0)
        };
        projected_ring_outline(points, crs, &self.ring_lens[ring_start..], straight, &mut self.outline)
            .then_some(first..self.outline.len())
    }

    /// Divide the polygon's triangles until they follow the projection. Returns `FillPolygon::edge`,
    /// and the outline if it is still intact.
    fn refine<P: Fn([f64; 2]) -> [f64; 2]>(
        &mut self,
        projection: &MeshProjection<P>,
        start: usize,
        off_map: bool,
    ) -> (bool, Option<Range<usize>>) {
        let points = &self.points[start..];
        let first = self.outline.len();
        if projection.pure_globe && !off_map && self.indices.len() > 3 && !projection.crosses_cut(points) {
            triangle_outline(points, &self.indices, &mut self.outline, &mut self.outline_edges);
        }
        let mut intact = self.outline.len() > first;
        let mut edge = false;
        if off_map || !projection.is_flat(points, &self.indices) {
            let safe_r2 = projection.safe_radius_sq();
            // Subdivision appends vertices after the rings. Keep indices local.
            (self.indices, intact) = subdivide(
                &mut self.points,
                start,
                &self.indices,
                projection.step,
                projection.tol,
                safe_r2,
                &projection.project,
                off_map.then_some((projection.north, projection.south)),
                &mut self.projected,
                &self.outline[first..],
            );
            edge = off_map
                || projection.bends(
                    &self.points[start..],
                    &self.indices,
                    &mut self.projected,
                    safe_r2,
                    &mut self.checked,
                );
        }
        if edge || !intact {
            self.outline.truncate(first);
            return (edge, None);
        }
        (false, Some(first..self.outline.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_mesh(geoms: &[mvt::Geometry], scale: f64, area: Option<[f32; 4]>) -> MeshBuilder {
        let mut mesh = MeshBuilder::default();
        let mut rings = BucketPaths::default();
        for geom in geoms {
            rings.points.clear();
            rings.crs.clear();
            rings.offsets.clear();
            rings.offsets.push(0);
            for line in geom.iter() {
                rings.points.extend(line.iter().map(|p| scale_point(p, scale)));
                rings.offsets.push(rings.points.len() as u32);
            }
            classify_paths(rings.iter(), 500, |polygon| {
                if let [(_, i)] = polygon {
                    mesh.add_ring(rings.path(*i), area);
                } else {
                    mesh.add(
                        &rings,
                        polygon.iter().map(|&(_, i)| i),
                        None::<&MeshProjection<fn([f64; 2]) -> [f64; 2]>>,
                    );
                }
            });
        }
        mesh
    }

    fn direct_mesh(geoms: &[mvt::Geometry], scale: f64, area: Option<[f32; 4]>) -> MeshBuilder {
        let mut mesh = MeshBuilder::default();
        let int_scale = scale.trunc() == scale;
        let mut rings = BucketPaths::default();
        for geom in geoms {
            if !mesh.try_add_single_mercator_ring(geom, scale, int_scale, area, &mut rings) {
                classify_paths(rings.iter(), 500, |polygon| {
                    if let [(_, i)] = polygon {
                        mesh.add_ring(rings.path(*i), area);
                    } else {
                        mesh.add(
                            &rings,
                            polygon.iter().map(|&(_, i)| i),
                            None::<&MeshProjection<fn([f64; 2]) -> [f64; 2]>>,
                        );
                    }
                });
            }
        }
        mesh
    }

    fn assert_meshes_identical(a: &MeshBuilder, b: &MeshBuilder) {
        assert_eq!(a.points, b.points);
        assert_eq!(a.ring_lens, b.ring_lens);
        assert_eq!(a.polygons.len(), b.polygons.len());
        for (pa, pb) in a.polygons.iter().zip(&b.polygons) {
            assert_eq!(pa.points, pb.points);
            assert_eq!(pa.ring_lens, pb.ring_lens);
            assert_eq!(pa.bounds, pb.bounds);
        }
    }

    #[test]
    fn mercator_direct_decode_matches_reference_across_ring_shapes_and_culling() {
        let sq = |x: i32, y: i32, s: i32| vec![[x, y], [x + s, y], [x + s, y + s], [x, y + s]];
        let hole = |x: i32, y: i32, s: i32| sq(x, y, s).into_iter().rev().collect::<Vec<_>>();
        let zero = vec![[0, 0], [10, 0], [0, 0]];
        let mut many_holes = vec![sq(0, 0, 2000)];
        for i in 0..505 {
            many_holes.push(hole(10 + (i % 40) * 40, 10 + (i / 40) * 40, 5 + (i % 7)));
        }
        let geoms = vec![
            mvt::Geometry::from_paths(vec![]),
            mvt::Geometry::from_paths(vec![sq(0, 0, 20)]),
            mvt::Geometry::from_paths(vec![sq(500, 500, 30)]),
            mvt::Geometry::from_paths(vec![sq(0, 0, 100), zero.clone(), hole(10, 10, 20), sq(200, 0, 40), zero]),
            mvt::Geometry::from_paths(many_holes),
        ];
        for scale in [2.0, 8192.0 / 3000.0] {
            for area in [None, Some([-10.0, -10.0, 300.0, 300.0])] {
                let expected = reference_mesh(&geoms, scale, area);
                let actual = direct_mesh(&geoms, scale, area);
                assert_meshes_identical(&expected, &actual);
            }
        }
    }
}
