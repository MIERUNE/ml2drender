//! Fill layer buckets, polygon triangulation, screen-space projection, drawing, and feature queries.

use super::densify::{CheckedEdges, OrthoBend, subdivide};
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use super::x4;
use super::{
    BEND_PX, BENT_MIN, BucketFeature, BucketKey, BucketPaths, CrsOffsets, Ctx, EXTENT, GeomType, GeometryBucket,
    Granularity, HashMap, Layer, Mask, PROJECTED_SEGMENT, PaintScan, Pass, Rc, RefCell, RenderTile, Rgba, Rounding,
    SMOOTH_BUFFER, Split, Subset, Target, TileClipInv, TileFeatures, TileScreenQuad, TileSmooth, Transform,
    UNPROJECTED, Value, bent, bounds_overlap, classify_paths, classify_ring_indices, color, dummy_tile, ex,
    line_segment, mvt, num, outside_clip, outside_clip_padded, pattern, point_bounds, raster, rounded, signed_area,
    subset_in_tile,
};

/// Cap cached `edge_triangles` vertices + indices per fill bucket (~0.5 MiB worst case).
const EDGE_CACHE_MAX_ELEMENTS: usize = 65_536;

type EdgeCacheKey = (usize, i32, [u64; 2]);
type EdgeMesh = (Vec<[f64; 2]>, Vec<usize>);

/// Single-camera cache of `edge_triangles` meshes on a `FillBucket`.
/// Shifted when the camera only moves (`Warp::moved_from`), and cleared on any other change of
/// `Warp::screen_key`, so that pan/zoom never grows memory.
#[derive(Default)]
struct EdgeCache {
    screen_key: u64,
    elements: usize,
    entries: HashMap<EdgeCacheKey, EdgeMesh>,
    /// Of the camera of `screen_key`.
    frame: Option<crate::reproject::ScreenFrame>,
}

impl EdgeCache {
    /// Follow a camera that moved by `d` pixels. `fill-translate` can change in tile units meanwhile.
    fn shift(&mut self, d: [f64; 2], tr_key: [u64; 2]) {
        self.entries.retain(|k, _| k.2 == tr_key);
        self.elements = 0;
        for (points, triangles) in self.entries.values_mut() {
            self.elements += points.len() + triangles.len();
            for p in points {
                *p = [p[0] + d[0], p[1] + d[1]];
            }
        }
    }

    fn sync_camera(&mut self, warp: &crate::reproject::Warp, tr_key: [u64; 2]) {
        let sk = warp.screen_key();
        if self.screen_key == sk {
            return;
        }
        self.frame = match self.frame.as_ref().and_then(|f| warp.moved_from(f)) {
            Some((d, frame)) => {
                self.shift(d, tr_key);
                Some(frame)
            }
            None => {
                self.entries.clear();
                self.elements = 0;
                warp.screen_frame()
            }
        };
        self.screen_key = sk;
    }
}

/// A fill layer's polygons in one tile, triangulated (lazily on Mercator).
pub(super) struct FillBucket {
    bounds: [f64; 4],
    features: Vec<BucketFeature>,
    groups: Vec<(usize, std::ops::Range<usize>)>,
    pub(super) polygons: Vec<FillPolygon>,
    pub(super) points: Vec<[f64; 2]>,
    /// The points in the CRS of the bucket's key, from `FillPolygon::crs` for each polygon that is
    /// not drawn from `edge_cache`. Empty for a tile that has a cheaper stand-in for the projection.
    pub(super) crs: CrsOffsets,
    ring_lens: Vec<usize>,
    /// Indices are relative to each polygon's slice of points.
    triangles: RefCell<Vec<usize>>,
    /// Directed outline of each polygon's triangles (see `triangle_outline`).
    outline: RefCell<Vec<[u32; 2]>>,
    /// Screen-space `edge_triangles` meshes for the current camera.
    edge_cache: RefCell<EdgeCache>,
}

/// Fast path for a simple strictly convex single ring with at least 4 distinct vertices and small
/// integer coordinates: emits its oriented boundary directly, matching `triangle_outline` of
/// `earcut` without running `earcut` or sorting edges. Triangles (`m == 3`) skip scanning so
/// `Setup::runs` draws them directly.
pub(super) fn convex_ring_outline(points: &[[f64; 2]], out: &mut Vec<[u32; 2]>) -> bool {
    const LIMIT: f64 = (1 << 24) as f64;
    let m = if points.len() >= 2 && points[0] == points[points.len() - 1] { points.len() - 1 } else { points.len() };
    if !(4..=(1 << 31)).contains(&m) || !points[..m].iter().flatten().all(|v| v.fract() == 0.0 && v.abs() < LIMIT) {
        return false;
    }
    let mut sign = 0.0f64;
    let mut first_dx = 0i8;
    let mut prev_dx = 0i8;
    let mut dx_flips = 0u32;
    for i in 0..m {
        let a = points[i];
        let b = points[(i + 1) % m];
        let c = points[(i + 2) % m];
        let cross = (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0]);
        if cross == 0.0 {
            return false;
        }
        if sign == 0.0 {
            sign = cross;
        } else if (cross > 0.0) != (sign > 0.0) {
            return false;
        }
        let dx = if b[0] > a[0] {
            1
        } else if b[0] < a[0] {
            -1
        } else {
            0
        };
        if dx != 0 {
            if first_dx == 0 {
                first_dx = dx;
            } else if dx != prev_dx {
                dx_flips += 1;
                if dx_flips > 2 {
                    return false;
                }
            }
            prev_dx = dx;
        }
    }
    if first_dx != 0 && prev_dx != first_dx {
        dx_flips += 1;
    }
    if dx_flips > 2 {
        return false;
    }
    if sign > 0.0 {
        for i in 0..m {
            out.push([i as u32, ((i + 1) % m) as u32]);
        }
    } else {
        for i in 0..m {
            out.push([((i + 1) % m) as u32, i as u32]);
        }
    }
    true
}

/// The edges left when a polygon's triangles, all turned the same way, cancel the edges they
/// share: the triangles cover what these edges wind around. Pushes nothing if a triangle has no
/// area or the coordinates are not small integers (the signs here must be exact).
pub(super) fn triangle_outline(
    points: &[[f64; 2]],
    triangles: &[usize],
    out: &mut Vec<[u32; 2]>,
    edges: &mut Vec<u64>,
) {
    const LIMIT: f64 = (1 << 24) as f64;
    if points.len() > (1 << 31) || !points.iter().flatten().all(|v| v.fract() == 0.0 && v.abs() < LIMIT) {
        return;
    }
    edges.clear();
    for t in triangles.as_chunks::<3>().0 {
        let [a, b, c] = t.map(|i| points[i]);
        let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if area == 0.0 {
            return;
        }
        let t = if area < 0.0 { [t[0], t[2], t[1]] } else { *t };
        for k in 0..3 {
            let (i, j) = (t[k], t[(k + 1) % 3]);
            // Sort by the unordered pair of vertex indices, keeping direction in the low bit.
            // Coincident edges with distinct indices cancel later at the same scanline cut.
            edges.push(((i.min(j) as u64) << 32) | ((i.max(j) as u64) << 1) | u64::from(i > j));
        }
    }
    edges.sort_unstable();
    for group in edges.chunk_by(|a, b| a >> 1 == b >> 1) {
        let net: i32 = group.iter().map(|e| if e & 1 == 0 { 1 } else { -1 }).sum();
        let (i, j) = ((group[0] >> 32) as u32, (group[0] as u32) >> 1);
        for _ in 0..net.abs() {
            out.push(if net > 0 { [i, j] } else { [j, i] });
        }
    }
}

pub(super) struct FillPolygon {
    pub(super) points: std::ops::Range<usize>,
    /// Where `points` start in `FillBucket::crs`.
    pub(super) crs: u32,
    pub(super) ring_lens: std::ops::Range<usize>,
    pub(super) triangles: std::cell::OnceCell<std::ops::Range<usize>>,
    pub(super) outline: std::cell::OnceCell<std::ops::Range<usize>>,
    /// Around the points, in tile units: [left, top, right, bottom].
    pub(super) bounds: [f32; 4],
    /// Whether a ring leaves the projected output's map (e.g. through an azimuthal projection's
    /// antipode, which spreads over its outline): triangles cannot follow the edge there, so the
    /// polygon is triangulated on screen instead, along the edge (`Warp::project_screen`).
    pub(super) edge: bool,
    /// Only an outline certified intact during subdivision can use just the ring vertices.
    /// A later `boundary_lazy` scan can cache edges that reference new midpoints.
    pub(super) ring_outline: bool,
    /// The projected rings bound the projected polygon: `outline` is their edges, and `triangles`
    /// come from the rings in the CRS, only when something needs them.
    pub(super) rings: bool,
}

/// The edges of `rings` as a boundary for `raster::Scan`, if the area between them projects to the
/// area between their projections (`crs`). The projections are one-to-one, so a ring that stays on
/// the map without a jump keeps its inside there as long as it keeps its direction: around a
/// singularity (e.g. the antipode of an azimuthal projection) it turns over.
pub(super) fn projected_ring_outline(
    points: &[[f64; 2]],
    crs: &[[f64; 2]],
    ring_lens: &[usize],
    straight: impl Fn(usize, usize) -> bool,
    out: &mut Vec<[u32; 2]>,
) -> bool {
    let base = out.len();
    let mut start = 0;
    for (k, &len) in ring_lens.iter().enumerate() {
        let (ring, end) = (start..start + len, start + len);
        let area = signed_area(&points[ring.clone()]);
        // The CRS's y axis points up.
        let ok = area * signed_area(&crs[ring.clone()]) < 0.0
            && ring.clone().all(|i| {
                let j = if i + 1 == end { start } else { i + 1 };
                if points[i] == points[j] {
                    return true;
                }
                out.push(if (area > 0.0) == (k == 0) { [i as u32, j as u32] } else { [j as u32, i as u32] });
                straight(i, j)
            });
        if !ok {
            out.truncate(base);
            return false;
        }
        start = end;
    }
    true
}

impl FillPolygon {
    pub(super) fn bounds_of(points: &[[f64; 2]]) -> [f32; 4] {
        let mut bounds = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        for &[x, y] in points {
            bounds[0] = bounds[0].min(x);
            bounds[1] = bounds[1].min(y);
            bounds[2] = bounds[2].max(x);
            bounds[3] = bounds[3].max(y);
        }
        // Round outwards even when a tile coordinate is beyond exact f32 integers.
        let [l, t, r, b] = bounds.map(|v| v as f32);
        [l.next_down(), t.next_down(), r.next_up(), b.next_up()]
    }

    /// Whether an affine `to_screen` puts every point off one side of `clip` (`outside_clip`).
    fn off_screen(&self, to_screen: &impl Fn([f64; 2]) -> [f64; 2], clip: [usize; 4], north_up: bool) -> bool {
        let [l, t, r, b] = self.bounds.map(f64::from);
        // North-up Mercator keeps both axes independent, including translation.
        // Opposite corners give the same four extrema with the same rounding.
        if north_up {
            return outside_clip(&[[l, t], [r, b]].map(to_screen), clip);
        }
        outside_clip(&[[l, t], [r, t], [r, b], [l, b]].map(to_screen), clip)
    }

    fn off_screen_padded(&self, to_screen: &impl Fn([f64; 2]) -> [f64; 2], clip: [usize; 4], pad: f64) -> bool {
        let [l, t, r, b] = self.bounds.map(f64::from);
        outside_clip_padded(&[[l, t], [r, t], [r, b], [l, b]].map(to_screen), clip, pad)
    }

    fn triangulate<'a>(
        points: &[[f64; 2]],
        ring_lens: &[usize],
        earcut: &mut Option<earcut::Earcut<f64>>,
        holes: &mut Vec<usize>,
        indices: &'a mut Vec<usize>,
    ) -> &'a [usize] {
        if ring_lens.len() == 1 {
            let m = points.len() - usize::from(points.len() >= 2 && points.first() == points.last());
            if m < 3 {
                return &[];
            }
            if m == 3 {
                return &[0, 1, 2];
            }
        }
        holes.clear();
        let mut offset = 0;
        for (k, &len) in ring_lens.iter().enumerate() {
            if k != 0 {
                holes.push(offset);
            }
            offset += len;
        }
        indices.clear();
        earcut.get_or_insert_with(earcut::Earcut::new).earcut_slice(points, holes, indices);
        indices
    }

    /// Ensure this polygon's triangulation is populated in `storage`.
    pub(super) fn ensure_triangles<'a>(
        &self,
        points: &[[f64; 2]],
        ring_lens: &[usize],
        storage: &'a mut Vec<usize>,
        earcut: &mut Option<earcut::Earcut<f64>>,
        holes: &mut Vec<usize>,
        indices: &mut Vec<usize>,
    ) -> &'a [usize] {
        let range = self.triangles.get_or_init(|| {
            let start = storage.len();
            storage.extend_from_slice(Self::triangulate(points, ring_lens, earcut, holes, indices));
            start..storage.len()
        });
        &storage[range.clone()]
    }

    // Build only on the first visible, solid draw. Un-triangulated single strictly convex
    // Mercator rings emit their oriented boundary directly without calling `earcut` or sorting edges.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn boundary_lazy<'a>(
        &self,
        points: &[[f64; 2]],
        ring_lens: &[usize],
        storage: &'a mut Vec<[u32; 2]>,
        triangles_storage: &mut Vec<usize>,
        earcut: &mut Option<earcut::Earcut<f64>>,
        holes: &mut Vec<usize>,
        indices: &mut Vec<usize>,
        edges: &mut Vec<u64>,
    ) -> Option<&'a [[u32; 2]]> {
        let range = self.outline.get_or_init(|| {
            let start = storage.len();
            if self.triangles.get().is_none() && ring_lens.len() == 1 {
                let m = if points.len() >= 2 && points[0] == points[points.len() - 1] {
                    points.len() - 1
                } else {
                    points.len()
                };
                if m <= 3 {
                    return start..start;
                }
                if convex_ring_outline(points, storage) {
                    return start..storage.len();
                }
            }
            // A solid scan reuses the outline. Keep Mercator indices in scratch
            // until a pattern or triangle fallback actually needs them.
            if let Some(range) = self.triangles.get() {
                let tris = &triangles_storage[range.clone()];
                if tris.len() > 3 {
                    triangle_outline(points, tris, storage, edges);
                }
            } else {
                let tris = Self::triangulate(points, ring_lens, earcut, holes, indices);
                if tris.len() > 3 {
                    triangle_outline(points, tris, storage, edges);
                }
                if start == storage.len() {
                    let base = triangles_storage.len();
                    triangles_storage.extend_from_slice(tris);
                    let _ = self.triangles.set(base..triangles_storage.len());
                }
            }
            start..storage.len()
        });
        (!range.is_empty()).then(|| &storage[range.clone()])
    }

    // Build only on the first visible, solid, non-projected draw. A lone
    // triangle already draws one run per row and needs no outline.
    #[cfg(test)]
    pub(super) fn boundary<'a>(
        &self,
        points: &[[f64; 2]],
        triangles: &[usize],
        storage: &'a mut Vec<[u32; 2]>,
        edges: &mut Vec<u64>,
    ) -> Option<&'a [[u32; 2]]> {
        if triangles.len() <= 3 {
            return None;
        }
        let range = self.outline.get_or_init(|| {
            let start = storage.len();
            triangle_outline(points, triangles, storage, edges);
            start..storage.len()
        });
        (!range.is_empty()).then(|| &storage[range.clone()])
    }
}

impl GeometryBucket for FillBucket {
    fn bounds(&self) -> [f64; 4] {
        self.bounds
    }
}

impl FillBucket {
    #[cfg(test)]
    pub(super) fn cache_bytes(&self) -> usize {
        use crate::cache_profile::bytes;
        bytes(&self.features)
            + bytes(&self.groups)
            + bytes(&self.polygons)
            + bytes(&self.points)
            + self.crs.cache_bytes()
            + bytes(&self.ring_lens)
            + bytes(&self.triangles.borrow())
            + bytes(&self.outline.borrow())
            + self.edge_cache.borrow().entries.values().map(|(p, i)| bytes(p) + bytes(i)).sum::<usize>()
    }

    /// The first `n` points of a polygon in the CRS.
    pub(super) fn polygon_crs(&self, polygon: &FillPolygon, n: usize) -> impl Iterator<Item = [f64; 2]> + '_ {
        let start = polygon.crs as usize;
        self.crs.iter(start..start + n)
    }

    /// The camera that can draw from `crs`: the points are of the tile's copy on the map.
    fn crs_warp<'a>(&self, ctx: &Ctx<'a>, tile: &RenderTile, tr: [f64; 2]) -> Option<&'a crate::reproject::Warp> {
        let on_map = |w: &&crate::reproject::Warp| w.tile_wrap(tile) == tile.wrap as f64;
        ctx.transform.warp().filter(|_| self.crs.len() > 0 && tr == [0.0; 2]).filter(on_map)
    }

    pub(super) fn new(layer: &Layer, ctx: &Ctx, tf: &TileFeatures, meters: f64) -> Self {
        let mut rounding = (meters > 0.)
            .then(|| Rounding { distance: rounded::tile_units(meters, tf.tile.canonical), ..Default::default() });
        let features = ctx.bucket_features(layer, tf, Some("fill-sort-key"));
        let mut rings = BucketPaths::default();
        let mut earcut: Option<earcut::Earcut<f64>> = None;
        let mut holes = Vec::new();
        let mut groups = Vec::new();
        let mut polygons = Vec::new();
        let mut points = Vec::new();
        let mut ring_lens = Vec::new();
        let mut crs = Vec::new();
        let mut bucket_crs = CrsOffsets::default();
        let mut checked = CheckedEdges::default();
        let mut triangles = Vec::new();
        let mut indices = Vec::new();
        let mut outline_storage = Vec::new();
        let mut outline_edges = Vec::new();
        let projection = ctx.tile_to_crs(&tf.tile, Granularity::Fill);
        // A fitted cubic has different curvature. Keep its ordinary midpoint test.
        let ortho = ctx.transform.warp().and_then(|warp| {
            let (radius, _) = warp.orthographic_sphere()?;
            ctx.tile_cubic(warp, &tf.tile).is_none().then(|| OrthoBend::new(tf.tile.canonical.z, radius))
        });
        // Every polygon in the bucket shares the same buffered tile.
        let smooth = projection.is_some() && !features.is_empty() && ctx.smooth_tile(&tf.tile);
        let flat = smooth && ctx.flat_tile(&tf.tile);
        let globe = ctx.transform.warp().filter(|w| w.is_globe());
        let keep_crs = projection.is_some() && globe.is_none() && !smooth;
        let one_to_one = keep_crs && ctx.transform.warp().is_some_and(|w| w.one_to_one());
        let pure_globe = globe.is_some_and(|w| w.globeness() >= 0.9999);
        let tile = tf.tile.canonical;
        let north = tile.y == 0 && globe.and_then(|w| w.north_pole()).is_some();
        let south = tile.y == (1u32 << tile.z) - 1 && globe.and_then(|w| w.south_pole()).is_some();
        // The other projections' polar caps, for tiles that touch Mercator's edge.
        let capped = ctx
            .transform
            .warp()
            .filter(|w| !w.is_globe() && (tile.y == 0 || tile.y == (1u32 << tile.z) - 1))
            .map(|w| (w, ctx.tile_to_world(&tf.tile), ctx.transform.world_size));
        for (i, f) in features.iter().enumerate() {
            if f.ty == GeomType::Point {
                continue;
            }
            rings.load_with_rounding(ctx, tf, f, rounding.as_mut(), Granularity::Fill);
            let first = polygons.len();
            // Fast path: most features (e.g. buildings) are a single ring and need no hole classification.
            let single = [0usize];
            let classified = if rings.iter().len() == 1 { Vec::new() } else { classify_paths(rings.iter(), 500) };
            let poly_count = if rings.iter().len() == 1 { 1 } else { classified.len() };
            for pi in 0..poly_count {
                let polygon: &[usize] = if rings.iter().len() == 1 { &single } else { &classified[pi] };
                let start = points.len();
                let ring_start = ring_lens.len();
                holes.clear();
                // Rings bring the points projected to test their bends.
                crs.clear();
                for (k, &j) in polygon.iter().enumerate() {
                    if k != 0 {
                        holes.push(points.len() - start);
                    }
                    let ring = rings.path(j);
                    ring_lens.push(ring.len());
                    points.extend_from_slice(ring);
                    crs.extend_from_slice(rings.path_crs(j));
                }
                if projection.is_none() {
                    // Defer Mercator triangulation until a polygon is actually drawn on screen.
                    polygons.push(FillPolygon {
                        crs: 0,
                        bounds: FillPolygon::bounds_of(&points[start..]),
                        outline: Default::default(),
                        points: start..points.len(),
                        ring_lens: ring_start..ring_lens.len(),
                        triangles: Default::default(),
                        edge: false,
                        ring_outline: false,
                        rings: false,
                    });
                    continue;
                }
                // An off-map ring vertex already forces the slow tile check below to
                // select edge_triangles. That path retriangulates the clipped rings in
                // screen space. Keep tile triangles where they can supply a polar cap.
                if projection.is_some() && !smooth {
                    crs.resize(points.len() - start, UNPROJECTED);
                }
                let off_map = projection.as_ref().is_some_and(|(project, _, _)| {
                    !smooth
                        && crs.iter_mut().zip(&points[start..]).any(|(q, &p)| {
                            if *q == UNPROJECTED {
                                *q = project(p);
                            }
                            !q[0].is_finite()
                        })
                });
                // One mesh with the cap, so that no seam shows between them.
                let has_cap = capped.as_ref().is_some_and(|(warp, to_world, ws)| {
                    let mut at = start;
                    let rings: Vec<Vec<[f64; 2]>> = ring_lens[ring_start..]
                        .iter()
                        .map(|&len| {
                            at += len;
                            points[at - len..at].iter().map(|&p| to_world(p).map(|v| v / ws)).collect()
                        })
                        .collect();
                    !warp.polar_caps(&rings).is_empty()
                });
                if has_cap
                    || off_map
                        && !(north
                            && (points[start..].iter().filter(|p| p[1] <= 0.0).count() >= 2
                                || points[start..].iter().any(|p| p[1] < 0.0)))
                        && !(south
                            && (points[start..].iter().filter(|p| p[1] >= EXTENT).count() >= 2
                                || points[start..].iter().any(|p| p[1] > EXTENT)))
                {
                    let tri_cell = std::cell::OnceCell::new();
                    let _ = tri_cell.set(triangles.len()..triangles.len());
                    polygons.push(FillPolygon {
                        crs: 0,
                        bounds: FillPolygon::bounds_of(&points[start..]),
                        outline: Default::default(),
                        points: start..points.len(),
                        ring_lens: ring_start..ring_lens.len(),
                        triangles: tri_cell,
                        edge: true,
                        ring_outline: false,
                        rings: false,
                    });
                    continue;
                }
                if one_to_one
                    && !off_map
                    && let Some((project, ..)) = &projection
                {
                    let (local, ol_start) = (&points[start..], outline_storage.len());
                    let straight = |i: usize, j: usize| {
                        let (a, b) = (local[i], local[j]);
                        ortho.as_ref().is_some_and(|o| o.straight(a, b, crs[i], crs[j]))
                            || !bent(project, a, b, crs[i], crs[j], 0.0)
                    };
                    if projected_ring_outline(local, &crs, &ring_lens[ring_start..], straight, &mut outline_storage) {
                        let crs_start = bucket_crs.len() as u32;
                        crs.iter().for_each(|&q| bucket_crs.push(q));
                        polygons.push(FillPolygon {
                            crs: crs_start,
                            bounds: FillPolygon::bounds_of(local),
                            outline: std::cell::OnceCell::from(ol_start..outline_storage.len()),
                            points: start..points.len(),
                            ring_lens: ring_start..ring_lens.len(),
                            triangles: Default::default(),
                            edge: false,
                            ring_outline: false,
                            rings: true,
                        });
                        continue;
                    }
                }
                indices.clear();
                earcut.get_or_insert_with(earcut::Earcut::new).earcut_slice(&points[start..], &holes, &mut indices);
                let mut edge = false;
                let pre_outline = std::cell::OnceCell::new();
                if let Some((project, tol, split)) = &projection {
                    let ring_end = points.len();
                    let clip_z0 = pure_globe
                        && tile.z == 0
                        && points[start..ring_end].iter().any(|q| q[0] < 0.0 || q[0] > EXTENT);
                    let ol_start = outline_storage.len();
                    if pure_globe && !off_map && !clip_z0 && indices.len() > 3 {
                        triangle_outline(&points[start..ring_end], &indices, &mut outline_storage, &mut outline_edges);
                    }
                    // Subdivision appends vertices after the rings. Keep indices local.
                    // On a globe's grid a ring's segments stay whole (none is over a cell's
                    // diagonal), and the triangles inside need be no finer than elsewhere.
                    let step = match *split {
                        Split::Even(step) => step,
                        Split::Grid { .. } => ctx.globe_fill_step(&tf.tile),
                    };
                    let near = |p: &[f64; 2]| p.iter().all(|v| (-SMOOTH_BUFFER..=EXTENT + SMOOTH_BUFFER).contains(v));
                    let step2 = step * step;
                    let local_pre = &points[start..];
                    let flat_polygon = flat
                        && !off_map
                        && tol.is_finite()
                        && local_pre.iter().all(near)
                        && indices.as_chunks::<3>().0.iter().all(|&[a, b, c]| {
                            let short = |i: usize, j: usize| {
                                let (p, q) = (local_pre[i], local_pre[j]);
                                (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) <= step2
                            };
                            short(a, b) && short(b, c) && short(c, a)
                        });
                    let mut boundary_intact = !outline_storage[ol_start..].is_empty();
                    if !flat_polygon {
                        let step_world = step / (EXTENT * (1u64 << tile.z) as f64);
                        let safe_r2 = if tol.is_infinite() {
                            globe.map_or(0.0, |w| w.globe_safe_radius_sq(step_world))
                        } else {
                            0.0
                        };
                        let (sub_indices, intact) = subdivide(
                            &mut points,
                            start,
                            &indices,
                            step,
                            *tol,
                            safe_r2,
                            project,
                            off_map.then_some((north, south)),
                            &mut crs,
                            &outline_storage[ol_start..],
                        );
                        indices = sub_indices;
                        boundary_intact = intact;
                        let local = &points[start..];
                        // Only skip checks inside the area sampled by `Ctx::smooth_tile`.
                        if off_map {
                            edge = true;
                        } else if smooth && local.iter().all(near) {
                            edge = bent_short_edge(local, &indices, project);
                        } else {
                            // Fill any vertices that `subdivide` did not need to project.
                            crs.resize(local.len(), [f64::INFINITY; 2]);
                            for (c, &p) in crs.iter_mut().zip(local) {
                                if c[0] == f64::INFINITY {
                                    *c = project(p);
                                }
                            }
                            // On a pure globe, any subdivided edge (`<= step_world <= 45°`) with both
                            // endpoints inside `safe_r2` cannot cross the horizon or bend by > 25%.
                            let skip_interior_bend = safe_r2 > 0.0 && step_world <= 0.125;
                            let ortho = ortho.as_ref().filter(|_| local.iter().all(near));
                            checked.reset(indices.len());
                            edge = crs.iter().any(|p| !p[0].is_finite())
                                || indices.as_chunks::<3>().0.iter().any(|t| {
                                    (0..3).any(|i| {
                                        let (a, b) = (t[i], t[(i + 1) % 3]);
                                        if skip_interior_bend
                                            && crs[a][0] * crs[a][0] + crs[a][1] * crs[a][1] < safe_r2
                                            && crs[b][0] * crs[b][0] + crs[b][1] * crs[b][1] < safe_r2
                                        {
                                            return false;
                                        }
                                        // Both endpoints are finite. A hidden midpoint also
                                        // yields false in bent. The fold check below still runs.
                                        if ortho.is_some_and(|o| o.straight(local[a], local[b], crs[a], crs[b])) {
                                            return false;
                                        }
                                        checked.test(a, b, || bent(project, local[a], local[b], crs[a], crs[b], 0.0))
                                    })
                                })
                                || globe.is_none() && folded(&crs, &indices);
                        }
                    }
                    if !edge && boundary_intact {
                        let _ = pre_outline.set(ol_start..outline_storage.len());
                    } else {
                        outline_storage.truncate(ol_start);
                    }
                }
                let crs_start = bucket_crs.len() as u32;
                if let Some((project, ..)) = projection.as_ref().filter(|_| keep_crs && !edge) {
                    crs.resize(points.len() - start, UNPROJECTED);
                    for (&q, &p) in crs.iter().zip(&points[start..]) {
                        bucket_crs.push(if q == UNPROJECTED { project(p) } else { q });
                    }
                }
                let tri_start = triangles.len();
                triangles.extend_from_slice(&indices);
                let tri_cell = std::cell::OnceCell::new();
                let _ = tri_cell.set(tri_start..triangles.len());
                polygons.push(FillPolygon {
                    crs: crs_start,
                    bounds: FillPolygon::bounds_of(&points[start..]),
                    ring_outline: pre_outline.get().is_some(),
                    rings: false,
                    outline: pre_outline,
                    points: start..points.len(),
                    ring_lens: ring_start..ring_lens.len(),
                    triangles: tri_cell,
                    edge,
                });
            }
            groups.push((i, first..polygons.len()));
        }
        // Buckets outlive the build, often for many renders. Drop the growth slack, and the
        // features themselves when drawing reads only constants from the first one.
        let (mut features, mut groups, mut polygons) = (features, groups, polygons);
        if !ctx.keeps_bucket_features(layer)
            && let Some(&(first, _)) = groups.first()
        {
            features.swap(0, first);
            features.truncate(1);
            groups = vec![(0, 0..polygons.len())];
        }
        features.shrink_to_fit();
        groups.shrink_to_fit();
        polygons.shrink_to_fit();
        points.shrink_to_fit();
        bucket_crs.shrink_to_fit();
        ring_lens.shrink_to_fit();
        triangles.shrink_to_fit();
        outline_storage.shrink_to_fit();
        Self {
            features,
            groups,
            polygons,
            bounds: point_bounds(points.iter()),
            points,
            crs: bucket_crs,
            ring_lens,
            triangles: RefCell::new(triangles),
            outline: RefCell::new(outline_storage),
            edge_cache: Default::default(),
        }
    }
}

/// How a fill feature is painted: plain color, or an image pattern (optionally SDF, tinted
/// with the fill color).
#[derive(Clone, Copy)]
enum FillPaint<'a> {
    Color(Rgba),
    Pattern { img: &'a crate::sprite::StyleImage, tint: Rgba, opacity: f32 },
}

impl FillPaint<'_> {
    /// Fragment color for pattern position `v` with screen gradients `g` (for `fwidth`).
    fn shade(&self, v: [f32; 2], g: &[[f32; 2]; 2]) -> Rgba {
        match self {
            FillPaint::Color(c) => *c,
            FillPaint::Pattern { img, tint, opacity } => {
                let c = pattern::sample_fill(img, v);
                if img.sdf {
                    let a = |d: [f32; 2]| pattern::sample_fill(img, [v[0] + d[0], v[1] + d[1]])[3];
                    let fwidth = (a(g[0]) - c[3]).abs() + (a(g[1]) - c[3]).abs();
                    let edge = (256.0 - 64.0) / 256.0;
                    let gamma = (fwidth * 0.5).max(1.0 / 255.0 / 16.0);
                    let alpha = raster::smoothstep(edge - gamma, edge + gamma, c[3]);
                    tint.map(|k| k * alpha * opacity)
                } else {
                    c.map(|k| k * opacity)
                }
            }
        }
    }
}

/// Appends the screen positions of `points`. Warped views project them together
/// (see `Transform::world_to_screen_batch`); Mercator maps each point directly.
fn extend_screen(
    screen: &mut Vec<[f64; 2]>,
    transform: &Transform,
    points: &[[f64; 2]],
    to_world: impl Fn([f64; 2]) -> [f64; 2],
    to_screen: impl Fn([f64; 2]) -> [f64; 2],
) {
    if transform.warp().is_some() {
        let start = screen.len();
        screen.extend(points.iter().map(|&p| to_world(p)));
        transform.world_to_screen_batch(&mut screen[start..]);
    } else {
        screen.extend(points.iter().map(|&p| to_screen(p)));
    }
}

/// `extend_screen` for points already in the CRS. Kept out of `draw_fill`, whose other paths slow
/// down when this is inlined.
#[inline(never)]
fn extend_from_crs(screen: &mut Vec<[f64; 2]>, warp: &crate::reproject::Warp, crs: impl Iterator<Item = [f64; 2]>) {
    screen.extend(crs.map(|p| warp.crs_to_screen(p)));
}

/// The interior and outline must cull the same polygons in the same order when
/// the outline borrows projected ring vertices from the interior pass.
struct FillProjection<'a> {
    transform: &'a Transform,
    smoothness: TileSmooth,
    quad: Option<TileScreenQuad>,
    flat_pad: f64,
    /// `Warp::world_range`.
    clip_z0: Option<[f64; 2]>,
    /// `padded_world_range`.
    clip_tris: Option<[f64; 2]>,
    pure_globe_untranslated: bool,
    /// `fill-translate` in tile units.
    shift: [f64; 2],
}

impl<'a> FillProjection<'a> {
    fn new(ctx: &Ctx<'a>, tile: &RenderTile, tr: [f64; 2]) -> Self {
        let transform = ctx.transform;
        let warp = transform.warp();
        let untranslated = tr == [0.0, 0.0];
        let globe = warp.filter(|w| w.is_globe());
        let clip_z0 = warp.and_then(|w| w.world_range(tile));
        let shift = tr.map(|v| v * EXTENT / ctx.tile_px(tile));
        let (smoothness, quad) =
            if (untranslated || globe.is_none()) && clip_z0.is_none() && warp.is_some_and(|w| w.bounded_aspect()) {
                let (smoothness, quad) = ctx.tile_smooth_entry(tile);
                (smoothness, if untranslated { quad } else { quad.map(|q| q.shifted(shift)) })
            } else {
                (TileSmooth::Rough, None)
            };
        let flat_pad = if smoothness == TileSmooth::Flat {
            let overzoom = 2f64.powf((transform.zoom - tile.overscaled_z as f64).max(0.0));
            1.0 + overzoom * transform.pixel_ratio * BEND_PX
        } else {
            1.0
        };
        Self {
            transform,
            smoothness,
            quad,
            flat_pad,
            clip_z0,
            clip_tris: padded_world_range(ctx, tile),
            shift,
            pure_globe_untranslated: untranslated && globe.is_some_and(|w| w.globeness() >= 0.9999),
        }
    }

    /// The tile's approximation is valid only within its sampled buffer.
    fn is_smooth(&self, polygon: &FillPolygon) -> bool {
        let near = |k: usize| {
            f64::from(polygon.bounds[k]) + self.shift[k] >= -SMOOTH_BUFFER
                && f64::from(polygon.bounds[k + 2]) + self.shift[k] <= EXTENT + SMOOTH_BUFFER
        };
        self.smoothness != TileSmooth::Rough && !polygon.edge && near(0) && near(1)
    }

    /// Whether the polygon is cut and triangulated on screen. Its bucket checked `rings` without
    /// `fill-translate`, and they can hold what the tile's buffer repeats of the world.
    fn on_edge(&self, polygon: &FillPolygon) -> bool {
        let repeats = |[lo, hi]: [f64; 2]| f64::from(polygon.bounds[0]) < lo || f64::from(polygon.bounds[2]) > hi;
        polygon.edge || polygon.rings && (self.shift != [0.0; 2] || self.clip_tris.is_some_and(repeats))
    }

    fn off_screen(
        &self,
        polygon: &FillPolygon,
        smooth: bool,
        to_screen: &impl Fn([f64; 2]) -> [f64; 2],
        clip: [usize; 4],
    ) -> bool {
        if !self.transform.is_projected() {
            return polygon.off_screen(to_screen, clip, self.transform.bearing_rad == 0.);
        }
        if !smooth || self.smoothness != TileSmooth::Flat {
            return false;
        }
        match &self.quad {
            Some(q) => polygon.off_screen_padded(&|p| q.eval(p), clip, self.flat_pad),
            None => polygon.off_screen_padded(to_screen, clip, self.flat_pad),
        }
    }
}

/// Per-tile inputs retained until every interior has been drawn.
struct PreparedOutlines<'a, F> {
    mask: &'a Mask,
    bucket: Rc<FillBucket>,
    outlines: Vec<(std::ops::Range<usize>, FillPaint<'a>, Option<[f32; 2]>)>,
    projected: Vec<[f64; 2]>,
    projection: FillProjection<'a>,
    tile_clip: Option<[f32; 4]>,
    to_world: F,
    crs_warp: Option<&'a crate::reproject::Warp>,
    pattern: Option<pattern::TilePattern>,
}

/// Reusable per-draw scratch buffers for `draw_fill`.
#[derive(Default)]
struct FillScratch {
    scan: raster::Scan,
    outline_edges: Vec<u64>,
    earcut: Option<earcut::Earcut<f64>>,
    earcut_holes: Vec<usize>,
    earcut_indices: Vec<usize>,
    checked: CheckedEdges,
    pole_screen: Vec<Option<[f64; 2]>>,
    pole_edges: Vec<(usize, usize, bool)>,
    vary: Vec<[f32; 2]>,
}

#[inline]
fn update_vary(
    vary: &mut Vec<[f32; 2]>,
    tp: Option<&pattern::TilePattern>,
    size: Option<[f32; 2]>,
    points: &[[f64; 2]],
    screen: &[[f64; 2]],
) {
    if let Some((tp, size)) = tp.zip(size) {
        vary.clear();
        vary.extend(points.iter().zip(screen).map(|(p, s)| tp.pos(size, *p, *s)));
    }
}

/// Layer-wide paint state shared across all tiles in a `draw_fill` call.
struct FillLayerPaint<'a> {
    transitioning: bool,
    has_outline_color: bool,
    has_pattern: bool,
    constant_opaque: bool,
    antialias: bool,
    outline_hidden: bool,
    pattern_prop: &'a crate::expression::PropertyValue,
    const_pattern: Option<&'a crate::sprite::StyleImage>,
    shared_paint: bool,
    shared_values: Option<(f64, Rgba, Option<Rgba>, Option<Rgba>)>,
    rounding: Option<&'a crate::expression::PropertyValue>,
}

impl<'a> FillLayerPaint<'a> {
    fn new(layer: &'a Layer, ctx: &'a Ctx, tiles: &[TileFeatures], pass: Pass) -> Option<Self> {
        use crate::expression::style::Paint;
        let transitioning = ctx.has_paint_transition(layer.index);
        let has_outline_color = !ctx.is_paint_transition_unset(layer.index, Paint::FillOutlineColor)
            && (layer.paint_properties().is_set(Paint::FillOutlineColor)
                || ctx.has_paint_transition_key(layer.index, Paint::FillOutlineColor));
        let has_pattern = layer.paint_properties().is_set(Paint::FillPattern);
        let constant_opaque = !has_pattern
            && layer.paint(Paint::FillColor).is_constant()
            && layer.paint(Paint::FillOpacity).is_constant()
            && matches!(
                ctx.paint(layer, Paint::FillColor, None, &tiles.first().map_or(dummy_tile(), |t| t.tile)),
                Value::Color(c) if c.premultiplied_rgba()[3] == 1.0
            )
            && tiles.first().is_some_and(|t| num(&ctx.paint(layer, Paint::FillOpacity, None, &t.tile)) == 1.0);
        if pass == Pass::Opaque && !constant_opaque {
            return None;
        }
        let antialias = pass != Pass::Opaque
            && tiles.first().is_some_and(|t| ctx.paint(layer, Paint::FillAntialias, None, &t.tile).is_truthy());
        let outline_hidden = constant_opaque && antialias && !has_outline_color;
        let pattern_prop = layer.paint(Paint::FillPattern);
        let const_pattern = if has_pattern && pattern_prop.is_feature_constant() {
            let dummy = dummy_tile();
            let v = ctx.eval(pattern_prop, None, &dummy, ctx.transform.zoom.floor());
            Some(pattern::image_name(&v).and_then(|n| ctx.images.get(n)).map(|img| &**img)?)
        } else {
            None
        };
        // Shared layouts can have different paint, so combine groups only at draw time.
        let shared_paint = !transitioning
            && !has_pattern
            && layer.paint(Paint::FillColor).is_feature_constant()
            && layer.paint(Paint::FillOpacity).is_feature_constant()
            && (!has_outline_color || layer.paint(Paint::FillOutlineColor).is_feature_constant());
        let shared_values = shared_paint.then(|| {
            let dummy = dummy_tile();
            let opacity = num(&ctx.paint(layer, Paint::FillOpacity, None, &dummy));
            let color_value = ctx.paint(layer, Paint::FillColor, None, &dummy);
            let fill_color = color(&color_value, opacity);
            let outline_color =
                has_outline_color.then(|| color(&ctx.paint(layer, Paint::FillOutlineColor, None, &dummy), opacity));
            (opacity, fill_color, None, outline_color)
        });
        let rounding = layer
            .paint_properties()
            .is_set(Paint::FillRoundedCornerDistance)
            .then(|| layer.paint(Paint::FillRoundedCornerDistance));
        Some(Self {
            transitioning,
            has_outline_color,
            has_pattern,
            constant_opaque,
            antialias,
            outline_hidden,
            pattern_prop,
            const_pattern,
            shared_paint,
            shared_values,
            rounding,
        })
    }

    fn eval_feature_paint(
        &self,
        layer: &Layer,
        ctx: &'a Ctx,
        tf: &TileFeatures,
        f: &BucketFeature,
        fill_scan: &mut Option<PaintScan<'_>>,
    ) -> Option<(f64, FillPaint<'a>, Option<Rgba>)> {
        use crate::expression::style::Paint;
        let (opacity, fill_color, tint_color, outline_color) = if let Some(values) = self.shared_values {
            values
        } else if let Some(scan) = fill_scan.as_mut() {
            let row = scan.evaluate(f);
            let opacity = num(&row[0]);
            let fill_color = color(&row[1], opacity);
            let tint_color = self.has_pattern.then(|| color(&row[1], 1.0));
            let outline_color = self.has_outline_color.then(|| color(&row[2], opacity));
            #[cfg(test)]
            {
                let expected_opacity = num(&ctx.paint(layer, Paint::FillOpacity, Some(f), &tf.tile));
                assert_eq!(opacity, expected_opacity, "{}", layer.id());
                assert_eq!(fill_color, color(&ctx.paint(layer, Paint::FillColor, Some(f), &tf.tile), expected_opacity));
                if self.has_outline_color {
                    assert_eq!(
                        outline_color,
                        Some(color(&ctx.paint(layer, Paint::FillOutlineColor, Some(f), &tf.tile), expected_opacity))
                    );
                }
            }
            (opacity, fill_color, tint_color, outline_color)
        } else {
            let opacity = num(&ctx.paint(layer, Paint::FillOpacity, Some(f), &tf.tile));
            let color_value = ctx.paint(layer, Paint::FillColor, Some(f), &tf.tile);
            let fill_color = color(&color_value, opacity);
            let tint_color = self.has_pattern.then(|| color(&color_value, 1.0));
            let outline_color = self
                .has_outline_color
                .then(|| color(&ctx.paint(layer, Paint::FillOutlineColor, Some(f), &tf.tile), opacity));
            (opacity, fill_color, tint_color, outline_color)
        };
        let paint = if self.has_pattern {
            let img = match self.const_pattern {
                Some(img) => Some(img),
                None => {
                    let v = ctx.eval_paint(layer, self.pattern_prop, Some(f), &tf.tile, tf.tile.overscaled_z as f64);
                    pattern::image_name(&v).and_then(|n| ctx.images.get(n)).map(|img| &**img)
                }
            }?;
            FillPaint::Pattern { img, tint: tint_color.unwrap(), opacity: opacity as f32 }
        } else {
            FillPaint::Color(fill_color)
        };
        Some((opacity, paint, outline_color))
    }
}

fn fill_bucket_for_tile(
    layer: &Layer,
    ctx: &Ctx,
    tf: &TileFeatures,
    rounding: Option<&crate::expression::PropertyValue>,
) -> Rc<FillBucket> {
    // Unlike other fill paint, rounding changes the shared mesh.
    let meters = rounding.map_or(0., |p| num(&ctx.eval(p, None, &tf.tile, tf.tile.overscaled_z as f64)));
    if meters > 0. {
        let crs = ctx.transform.crs_key();
        let key = BucketKey::RoundedFill { layout: layer.bucket_id, crs, meters: meters.to_bits() };
        tf.bucket_keyed(key, || FillBucket::new(layer, ctx, tf, meters))
    } else {
        let (step, smooth) = if ctx.shares_globe_buckets(&tf.tile) {
            (ctx.globe_fill_step(&tf.tile), ctx.smooth_tile(&tf.tile))
        } else {
            (0.0, false)
        };
        tf.cached_geometry(layer, ctx, step, smooth)
            .unwrap_or_else(|| tf.store_geometry(layer, ctx, step, smooth, FillBucket::new(layer, ctx, tf, 0.0)))
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn project_polygon_points(
    screen: &mut Vec<[f64; 2]>,
    ctx: &Ctx,
    projection: &FillProjection,
    is_smooth_poly: bool,
    crs_warp: Option<&crate::reproject::Warp>,
    bucket: &FillBucket,
    polygon: &FillPolygon,
    pts: &[[f64; 2]],
    to_world: &impl Fn([f64; 2]) -> [f64; 2],
    to_screen: &impl Fn([f64; 2]) -> [f64; 2],
) {
    screen.clear();
    if let Some(q) = &projection.quad
        && is_smooth_poly
    {
        screen.extend(pts.iter().map(|&p| q.eval(p)));
    } else if let Some(warp) = crs_warp {
        extend_from_crs(screen, warp, bucket.polygon_crs(polygon, pts.len()));
    } else {
        extend_screen(screen, ctx.transform, pts, to_world, to_screen);
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn fill_opaque_run(
    target: &mut Target,
    covered: &mut raster::BitSet,
    rect: Option<[usize; 4]>,
    mask: &Mask,
    constant_opaque: bool,
    px: [u8; 4],
    y: usize,
    x0: usize,
    x1: usize,
) {
    let w = target.w;
    let run = if rect.is_some() { Some(x0..x1) } else { mask.clip_run(y, x0, x1) };
    if let Some(run) = run {
        let range = y * w + run.start..y * w + run.end;
        if constant_opaque {
            if !covered.is_empty() {
                covered.set_range(range.clone());
            }
            target.cover_run(range, px);
        } else {
            target.replace_run(range, px);
        }
        return;
    }
    for x in x0..x1 {
        if !mask.get(x, y) {
            continue;
        }
        let i = y * w + x;
        if constant_opaque {
            if !covered.is_empty() {
                covered.set(i);
            }
            target.cover_pixel(i, px);
        } else if target.visible(i) {
            target.px[i] = px;
        }
    }
}

struct FillTriDraw<'a> {
    target: &'a mut Target,
    covered: &'a mut raster::BitSet,
    mask: &'a Mask,
    rect: Option<[usize; 4]>,
    paint: FillPaint<'a>,
    opaque: Option<[u8; 4]>,
    constant_opaque: bool,
    is_projected: bool,
    skip_interior: bool,
    index: Option<&'a mut crate::FeatureIndex>,
    #[cfg(feature = "scene-capture")]
    scene: Option<&'a mut crate::Scene>,
}

impl FillTriDraw<'_> {
    #[inline]
    fn draw(&mut self, p: [[f64; 2]; 3], v: [[f32; 2]; 3]) {
        #[cfg(feature = "scene-capture")]
        if let Some(scene) = self.scene.as_deref_mut()
            && self.is_projected
            && let FillPaint::Color(c) = self.paint
        {
            scene.push_fill_triangle(crate::scene::rgba8(c), p, self.rect.unwrap_or(self.target.clip));
        }
        if let Some(index) = self.index.as_deref_mut()
            && self.is_projected
        {
            index.fill_triangle(p);
        }
        if self.skip_interior {
            return;
        }
        #[cfg(feature = "render-tests")]
        if self.target.counting_fragments() {
            self.target.count_triangle(self.mask, p);
            return;
        }
        if let Some(px) = self.opaque {
            let Some(setup) = raster::Setup::new(self.rect.unwrap_or(self.target.clip), p) else { return };
            setup.runs(|y, x0, x1| {
                fill_opaque_run(self.target, self.covered, self.rect, self.mask, self.constant_opaque, px, y, x0, x1);
            });
            return;
        }
        if let FillPaint::Color(c) = self.paint {
            let mut solid = |_: &[f32; 0]| Some(c);
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            {
                let c4 = x4::Constant::new(c);
                x4::triangle(self.target, Some(self.mask), p, [[]; 3], &mut solid, &mut |_, _| c4.shade());
            }
            #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
            raster::triangle(self.target, Some(self.mask), p, [[]; 3], &mut solid);
            return;
        }
        let g = raster::varying_gradients(p, v);
        let paint = self.paint;
        raster::triangle(self.target, Some(self.mask), p, v, &mut |v: &[f32; 2]| Some(paint.shade(*v, &g)));
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_fill_triangles(
    tri_draw: &mut FillTriDraw<'_>,
    ctx: &Ctx,
    projection: &FillProjection,
    bucket: &FillBucket,
    polygon: &FillPolygon,
    points: &[[f64; 2]],
    ring_lens: &[usize],
    active_screen: &[[f64; 2]],
    edge: bool,
    rings: bool,
    is_smooth_poly: bool,
    edge_tris: Option<&[usize]>,
    pattern_size: Option<[f32; 2]>,
    triangles_buf: &mut Vec<usize>,
    scratch: &mut FillScratch,
    to_screen: &impl Fn([f64; 2]) -> [f64; 2],
) {
    // The rings' own triangles serve every camera of the CRS.
    let ring_crs: Vec<[f64; 2]> = if rings && polygon.triangles.get().is_none() {
        bucket.polygon_crs(polygon, points.len()).collect()
    } else {
        Vec::new()
    };
    let triangles: &[usize] = match edge_tris {
        Some(t) => t,
        None => polygon.ensure_triangles(
            if rings { &ring_crs } else { points },
            ring_lens,
            triangles_buf,
            &mut scratch.earcut,
            &mut scratch.earcut_holes,
            &mut scratch.earcut_indices,
        ),
    };
    let clip_z0 = projection.clip_tris.filter(|_| !edge && !rings);
    let check_bent = ctx.transform.is_projected()
        && !edge
        && !rings
        && !is_smooth_poly
        && (!projection.pure_globe_untranslated || clip_z0.is_some());
    if check_bent {
        scratch.checked.reset(triangles.len());
    }
    for t in triangles.as_chunks::<3>().0 {
        let p = [active_screen[t[0]], active_screen[t[1]], active_screen[t[2]]];
        let v = if pattern_size.is_some() {
            [scratch.vary[t[0]], scratch.vary[t[1]], scratch.vary[t[2]]]
        } else {
            [[0.; 2]; 3]
        };
        // Projections keep orientation and bend edges gently, except across a
        // singularity (e.g. near the antipode of an azimuthal projection, which spreads
        // a triangle's corners around the rim): its chord triangle would cover the map.
        if check_bent {
            let tri = [points[t[0]], points[t[1]], points[t[2]]];
            if let Some([lo, hi]) = clip_z0
                && tri.iter().any(|q| q[0] < lo || q[0] > hi)
            {
                let (clipped_buf, clipped_len) = clip_tri_x(tri, v, lo, hi);
                let clipped = &clipped_buf[..clipped_len];
                if clipped.len() >= 3 {
                    let mut sc = [[0.0; 2]; 5];
                    for (slot, (q, _)) in sc.iter_mut().zip(clipped) {
                        *slot = to_screen(*q);
                    }
                    for k in 1..clipped.len() - 1 {
                        let cp = [sc[0], sc[k], sc[k + 1]];
                        let ct = [clipped[0].0, clipped[k].0, clipped[k + 1].0];
                        if (0..3).any(|i| bent(to_screen, ct[i], ct[(i + 1) % 3], cp[i], cp[(i + 1) % 3], BENT_MIN)) {
                            continue;
                        }
                        tri_draw.draw(cp, [clipped[0].1, clipped[k].1, clipped[k + 1].1]);
                    }
                }
                continue;
            }
            if (0..3).any(|i| {
                scratch.checked.test(t[i], t[(i + 1) % 3], || {
                    bent(to_screen, tri[i], tri[(i + 1) % 3], p[i], p[(i + 1) % 3], BENT_MIN)
                })
            }) {
                continue;
            }
        }
        tri_draw.draw(p, v);
    }
}

/// On a globe, extend fill polygons bordering Mercator's north/south edge to the pole
/// (mirroring MapLibre GL JS's `Subdivider::_fillPoles`).
#[allow(clippy::too_many_arguments)]
fn draw_globe_poles(
    tri_draw: &mut FillTriDraw<'_>,
    warp: &crate::reproject::Warp,
    tile: &RenderTile,
    polygon: &FillPolygon,
    points: &[[f64; 2]],
    triangles_buf: &[usize],
    tp: Option<&pattern::TilePattern>,
    pattern_size: Option<[f32; 2]>,
    scratch: &mut FillScratch,
    to_screen: &impl Fn([f64; 2]) -> [f64; 2],
) {
    let north = (tile.canonical.y == 0).then(|| warp.north_pole()).flatten();
    let south = (tile.canonical.y == (1u32 << tile.canonical.z) - 1).then(|| warp.south_pole()).flatten();
    if north.is_none() && south.is_none() {
        return;
    }
    let tile_tris = &triangles_buf[polygon.triangles.get().cloned().unwrap_or(0..0)];
    // Triangles around a vertex share it, so project each vertex once.
    scratch.pole_screen.clear();
    scratch.pole_screen.resize(points.len(), None);
    // Only edges on the outline of the part beyond the tile edge: an inner edge is shared
    // by two triangles, and the triangles to the pole from both cover the same pixels
    // that the outline's cover (GL JS clips to the tile and extends only its edge).
    scratch.pole_edges.clear();
    for t in tile_tris.as_chunks::<3>().0 {
        for i in 0..3 {
            let (ia, ib) = (t[i], t[(i + 1) % 3]);
            let (a, b) = (points[ia], points[ib]);
            if north.is_some() && a[1] <= 0.0 && b[1] <= 0.0 {
                scratch.pole_edges.push((ia, ib, true));
            }
            if south.is_some() && a[1] >= EXTENT && b[1] >= EXTENT {
                scratch.pole_edges.push((ia, ib, false));
            }
        }
    }
    let key = |&(a, b, n): &(usize, usize, bool)| (a.min(b), a.max(b), n);
    crate::sort_cold_by(&mut scratch.pole_edges, |a, b| key(a).cmp(&key(b)));
    let mut i = 0;
    while i < scratch.pole_edges.len() {
        let k = key(&scratch.pole_edges[i]);
        let mut j = i + 1;
        while j < scratch.pole_edges.len() && key(&scratch.pole_edges[j]) == k {
            j += 1;
        }
        if j - i == 1 {
            let (ia, ib, is_north) = scratch.pole_edges[i];
            if let Some(pole) = if is_north { north } else { south } {
                let (a, b) = (points[ia], points[ib]);
                let sa = *scratch.pole_screen[ia].get_or_insert_with(|| to_screen(a));
                let sb = *scratch.pole_screen[ib].get_or_insert_with(|| to_screen(b));
                if sa[0].is_finite() && sb[0].is_finite() {
                    let p = [sa, sb, pole];
                    let v = match tp.zip(pattern_size) {
                        Some((tp, sz)) => [tp.pos(sz, a, sa), tp.pos(sz, b, sb), tp.pos(sz, a, pole)],
                        None => [[0.0; 2]; 3],
                    };
                    tri_draw.draw(p, v);
                }
            }
        }
        i = j;
    }
}

/// Half-open antimeridian clip for a single outline edge (matching GL JS `clipAntimeridian()`).
fn clip_outline_edge_z0(
    [lo, hi]: [f64; 2],
    [pa, pb]: [[f64; 2]; 2],
    [sa, sb]: [[f64; 2]; 2],
    [va, vb]: [[f32; 2]; 2],
    to_screen: &impl Fn([f64; 2]) -> [f64; 2],
) -> Option<([[f64; 2]; 2], [[f64; 2]; 2], [[f32; 2]; 2])> {
    if (pa[0] < lo && pb[0] < lo) || (pa[0] >= hi && pb[0] >= hi) {
        return None;
    }
    if !(pa[0] < lo || pa[0] >= hi || pb[0] < lo || pb[0] >= hi) {
        return Some(([pa, pb], [sa, sb], [va, vb]));
    }
    let dx = pb[0] - pa[0];
    if dx == 0.0 {
        return None;
    }
    let (t0, t1) = if dx > 0.0 {
        (((lo - pa[0]) / dx).max(0.0), ((hi - pa[0]) / dx).min(1.0))
    } else {
        (((hi - pa[0]) / dx).max(0.0), ((lo - pa[0]) / dx).min(1.0))
    };
    if t0 >= t1 {
        return None;
    }
    let lerp_p = |t: f64| [pa[0] + (pb[0] - pa[0]) * t, pa[1] + (pb[1] - pa[1]) * t];
    let lerp_v = |t: f32| [va[0] + (vb[0] - va[0]) * t, va[1] + (vb[1] - va[1]) * t];
    let (pa, pb) = (lerp_p(t0), lerp_p(t1));
    let (sa, sb) = (to_screen(pa), to_screen(pb));
    let (va, vb) = (lerp_v(t0 as f32), lerp_v(t1 as f32));
    Some(([pa, pb], [sa, sb], [va, vb]))
}

/// Outlines are drawn after all fills (MapLibre's separate outline pass).
#[allow(clippy::too_many_arguments)]
fn draw_fill_outlines<F: Fn([f64; 2]) -> [f64; 2]>(
    target: &mut Target,
    ctx: &Ctx,
    pass: Pass,
    outline_hidden: bool,
    #[cfg(feature = "scene-capture")] has_outline_color: bool,
    covered: &raster::BitSet,
    prepared: Vec<PreparedOutlines<'_, F>>,
    screen_buf: &mut Vec<[f64; 2]>,
    scratch: &mut FillScratch,
    #[cfg(feature = "scene-capture")] mut scene: Option<&mut crate::Scene>,
) {
    // Reading `occ` while drawing needs it out of the target, so its culling is applied here instead.
    let (w, layer_index) = (target.w, target.layer);
    let occ = if outline_hidden && pass == Pass::Translucent { std::mem::take(&mut target.occ) } else { Vec::new() };
    let cull = target.cull;
    target.cull = cull && occ.is_empty();
    let visible = |i: usize| match (outline_hidden, pass) {
        (true, Pass::All) => !covered.get(i),
        (true, _) => occ[i] < layer_index || !cull && occ[i] != layer_index,
        _ => true,
    };
    let scroll = ctx.transform.pan.map_or([0; 2], |pan| pan.offset);
    for PreparedOutlines { mask, bucket, outlines, projected, projection, tile_clip, to_world, crs_warp, pattern } in
        prepared
    {
        let rect = mask.rectangle_clip(target.clip);
        let clip_rect = rect.unwrap_or(target.clip);
        let outline_mask = rect.is_none().then_some(mask);
        let mut cache = projected.as_slice();
        let to_screen = |p: [f64; 2]| ctx.transform.world_to_screen(to_world(p));
        let clip_z0 = projection.clip_z0;
        for (range, paint, pattern_size) in outlines {
            // Capture explicit projected outlines from actual ring edges, never
            // from the interior triangles (which would expose diagonals).
            #[cfg(feature = "scene-capture")]
            let stroke = match paint {
                FillPaint::Color(c)
                    if scene.is_some() && has_outline_color && ctx.transform.is_projected() && c[3] > 0.0 =>
                {
                    Some(crate::scene::rgba8(c))
                }
                _ => None,
            };
            let solid_blender = match paint {
                FillPaint::Color(color) => Some(line_segment::Blender::new(color)),
                FillPaint::Pattern { .. } => None,
            };
            for polygon in &bucket.polygons[range] {
                let is_smooth_poly = projection.is_smooth(polygon);
                if let Some(tc) = tile_clip {
                    if !bounds_overlap(polygon.bounds, tc) {
                        continue;
                    }
                } else if projection.off_screen(polygon, is_smooth_poly, &to_screen, target.clip) {
                    continue;
                }
                let points = &bucket.points[polygon.points.clone()];
                let rings = &bucket.ring_lens[polygon.ring_lens.clone()];
                let edge = projection.on_edge(polygon);
                let certified = polygon.rings && crs_warp.is_some();
                // Subdivision appends vertices used only by interior triangles.
                let points = &points[..rings.iter().sum()];
                let screen = if !edge && !cache.is_empty() {
                    let (ring, rest) = cache.split_at(points.len());
                    cache = rest;
                    ring
                } else {
                    project_polygon_points(
                        screen_buf,
                        ctx,
                        &projection,
                        is_smooth_poly,
                        crs_warp.filter(|_| !edge),
                        &bucket,
                        polygon,
                        points,
                        &to_world,
                        &to_screen,
                    );
                    screen_buf.as_slice()
                };
                if (!ctx.transform.is_projected() || is_smooth_poly || certified) && outside_clip(screen, target.clip) {
                    continue;
                }
                update_vary(&mut scratch.vary, pattern.as_ref(), pattern_size, points, screen);
                let pure_globe_outline = !edge && clip_z0.is_none() && projection.pure_globe_untranslated;
                let mut start = 0;
                for &len in rings {
                    // An open ring (a line) is closed back to its start (`_ringPathIndices`).
                    let open = len >= 2 && points[start] != points[start + len - 1];
                    // Solid Mercator, smooth projected, and on-map pure-globe outlines have no varyings, seams or bent edges.
                    if let Some(blender) = &solid_blender
                        && (!ctx.transform.is_projected() || is_smooth_poly || certified || pure_globe_outline)
                    {
                        let ring = &screen[start..start + len];
                        #[cfg(feature = "scene-capture")]
                        if let (Some(scene), Some(color)) = (scene.as_deref_mut(), stroke) {
                            scene.push_fill([0; 4], Some(color), ring, &[len], clip_rect);
                        }
                        for &[a, b] in ring.array_windows::<2>() {
                            raster::line_solid(target, clip_rect, outline_mask, &visible, a, b, scroll, blender);
                        }
                        if open {
                            raster::line_solid(
                                target,
                                clip_rect,
                                outline_mask,
                                &visible,
                                ring[len - 1],
                                ring[0],
                                scroll,
                                blender,
                            );
                        }
                        start += len;
                        continue;
                    }
                    #[cfg(feature = "scene-capture")]
                    let mut segments = Vec::new();
                    for i in 1..len + open as usize {
                        let (a, b) = (start + i - 1, start + i % len);
                        let (mut pa, mut pb) = (points[a], points[b]);
                        let (mut sa, mut sb) = (screen[a], screen[b]);
                        let (mut va, mut vb) = if pattern_size.is_some() {
                            (scratch.vary[a], scratch.vary[b])
                        } else {
                            ([0.; 2], [0.; 2])
                        };
                        if let Some(range_z0) = clip_z0 {
                            let Some(([cpa, cpb], [csa, csb], [cva, cvb])) =
                                clip_outline_edge_z0(range_z0, [pa, pb], [sa, sb], [va, vb], &to_screen)
                            else {
                                continue;
                            };
                            (pa, pb, sa, sb, va, vb) = (cpa, cpb, csa, csb, cva, cvb);
                        }
                        // Where the tile cuts a polygon that goes on to the pole.
                        if edge
                            && pa[1] == pb[1]
                            && !(0.0 < pa[1] && pa[1] < EXTENT)
                            && ctx.transform.warp().is_some_and(|w| !w.is_globe())
                        {
                            continue;
                        }
                        if ctx.transform.is_projected() && bent(to_screen, pa, pb, sa, sb, BENT_MIN) {
                            continue;
                        }
                        #[cfg(feature = "scene-capture")]
                        if stroke.is_some() && sa.into_iter().chain(sb).all(f64::is_finite) {
                            segments.extend([sa, sb]);
                        }
                        let none = [[0.0; 2]; 2];
                        raster::line(
                            target,
                            &|x, y| mask.get(x, y) && visible(y * w + x),
                            sa,
                            sb,
                            scroll,
                            &mut |dist, t| {
                                let alpha = 1.0 - raster::smoothstep(0.0, 1.0, dist as f32);
                                let t = t as f32;
                                let v = [va[0] + (vb[0] - va[0]) * t, va[1] + (vb[1] - va[1]) * t];
                                Some(paint.shade(v, &none).map(|c| c * alpha))
                            },
                        );
                    }
                    #[cfg(feature = "scene-capture")]
                    if let (Some(scene), Some(color)) = (scene.as_deref_mut(), stroke)
                        && !segments.is_empty()
                    {
                        // Two-point rings keep disjoint clipped segments separate.
                        scene.items.push(crate::SceneItem::Fill {
                            color: [0; 4],
                            outline: Some(color),
                            ring_lens: vec![2; segments.len() / 2],
                            points: segments,
                            clip: clip_rect,
                        });
                    }
                    start += len;
                }
            }
        }
    }
    if !occ.is_empty() {
        target.occ = occ;
    }
    target.cull = cull;
}

/// Returns whether anything was drawn in `Pass::Opaque`.
#[allow(clippy::too_many_arguments)]
pub fn draw_fill(
    target: &mut Target,
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    pass: Pass,
    mut index: Option<&mut crate::FeatureIndex>,
    #[cfg(feature = "scene-capture")] mut scene: Option<&mut crate::Scene>,
) -> bool {
    // Capture in style order, including the outline pass of an opaque fill.
    if let Some(index) = &mut index {
        index.begin_layer(layer, target.clip);
    }
    let Some(lp) = FillLayerPaint::new(layer, ctx, tiles, pass) else {
        return false;
    };
    // The layer's opaque interior hides its own outline (the depth test). In `Pass::All`,
    // `covered` records the interior (tile masks are disjoint, so one buffer serves all tiles);
    // in `Pass::Translucent`, the opaque pass recorded it in `Target::occ` as this layer.
    let mut covered =
        raster::BitSet::zeroed(if lp.outline_hidden && pass == Pass::All { target.w * target.h } else { 0 });
    // Holding all edges until the outline pass took more memory than the buckets.
    let mut prepared = Vec::new();
    let names = ctx.images.names();
    let lookup = |name: &str| names.contains(name);
    let env = ctx.eval_environment(ctx.transform.zoom).with_image_lookup(&lookup);
    let mut fill_scan = None;
    let mut screen = Vec::new();
    let mut scratch = FillScratch::default();
    for tf in tiles {
        let rect = tf.mask.rectangle_clip(target.clip);
        let bucket = fill_bucket_for_tile(layer, ctx, tf, lp.rounding);
        let Some((first, _)) = bucket.groups.first() else { continue };
        if let Some(index) = &mut index {
            index.begin_tile(tf.mask);
        }
        let mut outline = bucket.outline.borrow_mut();
        let mut triangles_buf = bucket.triangles.borrow_mut();
        let mut edge_cache = ctx.transform.is_projected().then(|| bucket.edge_cache.borrow_mut());
        let tr = ctx.translate(layer, "fill", &tf.tile);
        let projection = FillProjection::new(ctx, &tf.tile, tr);
        let world = ctx.tile_to_world(&tf.tile);
        let to_world = move |p| {
            let w = world(p);
            [w[0] + tr[0], w[1] + tr[1]]
        };
        let to_screen = |p: [f64; 2]| ctx.transform.world_to_screen(to_world(p));
        let crs_warp = bucket.crs_warp(ctx, &tf.tile, tr);
        let tr_key = if let Some(warp) = ctx.transform.warp() {
            let tr_key = tr.map(|v| (v / ctx.transform.world_size).to_bits());
            if let Some(cache) = edge_cache.as_mut() {
                cache.sync_camera(warp, tr_key);
            }
            tr_key
        } else {
            [0; 2]
        };
        let tp = lp.has_pattern.then(|| pattern::TilePattern::new(ctx, &tf.tile));
        let mut outlines = Vec::new();
        // In the combined pass the outline visits the same rings in fill order.
        // Edge polygons are retriangulated on screen and cannot share those vertices.
        let mut projected = Vec::new();
        let reuse = ctx.transform.is_projected() && lp.antialias && pass == Pass::All;
        let shared = [(*first, 0..bucket.polygons.len())];
        #[cfg(feature = "scene-capture")]
        let capturing = index.is_some() || scene.is_some();
        #[cfg(not(feature = "scene-capture"))]
        let capturing = index.is_some();
        let clip_rect = if capturing { target.clip } else { rect.unwrap_or(target.clip) };
        let tile_clip = (!ctx.transform.is_projected())
            .then(|| TileClipInv::new(&to_screen, clip_rect).and_then(|inv| inv.padded(2.0)))
            .flatten();
        let groups = if lp.shared_paint && !capturing { &shared[..] } else { &bucket.groups };
        if !lp.shared_paint && !lp.transitioning && fill_scan.is_none() {
            use ex::style::Paint;
            let keys: &[Paint] = if lp.has_outline_color {
                &[Paint::FillOpacity, Paint::FillColor, Paint::FillOutlineColor]
            } else {
                &[Paint::FillOpacity, Paint::FillColor]
            };
            let plan = layer.fill_plan.get_or_init(|| Rc::new(layer.property_plan(keys.iter().copied())));
            fill_scan = Some(PaintScan::new(ctx, layer, plan, &env));
        }
        for (i, polygons) in groups {
            if let Some(tc) = tile_clip
                && (!lp.shared_paint || capturing)
                && !polygons.clone().any(|pi| bounds_overlap(bucket.polygons[pi].bounds, tc))
            {
                continue;
            }
            let f = &bucket.features[*i];
            let Some((opacity, paint, outline_color)) = lp.eval_feature_paint(layer, ctx, tf, f, &mut fill_scan) else {
                continue;
            };
            // A zoom- or feature-dependent color can also be opaque. It
            // replaces visible pixels but must not write the opaque pass's depth.
            let opaque = match paint {
                FillPaint::Color(c) => raster::opaque_pixel(c),
                FillPaint::Pattern { .. } => None,
            };
            // Only patterns read the varying (outlines too: theirs is a color or this pattern).
            let pattern_size = match paint {
                FillPaint::Pattern { img, .. } => Some(pattern::display_size(img)),
                FillPaint::Color(_) => None,
            };
            if lp.antialias && opacity >= 0.01 {
                let (outline_paint, outline_size) = match outline_color {
                    Some(c) => (FillPaint::Color(c), None),
                    None => (paint, pattern_size),
                };
                outlines.push((polygons.clone(), outline_paint, outline_size));
            }
            let skip_interior = opacity < 0.01 || pass == Pass::Translucent;
            if skip_interior && !capturing {
                continue;
            }
            for poly_idx in polygons.clone() {
                let polygon = &bucket.polygons[poly_idx];
                let is_smooth_poly = projection.is_smooth(polygon);
                if let Some(tc) = tile_clip {
                    if !bounds_overlap(polygon.bounds, tc) {
                        continue;
                    }
                } else if projection.off_screen(polygon, is_smooth_poly, &to_screen, target.clip) {
                    continue;
                }
                let edge = projection.on_edge(polygon);
                let rings = polygon.rings && !edge;
                let points = &bucket.points[polygon.points.clone()];
                let ring_lens = &bucket.ring_lens[polygon.ring_lens.clone()];
                let globe_outline = if projection.pure_globe_untranslated
                    && polygon.ring_outline
                    && matches!(paint, FillPaint::Color(_))
                {
                    polygon.outline.get().cloned()
                } else {
                    None
                };
                let mut ring_only = 0usize;
                let mut owned_edge: Option<EdgeMesh> = None;
                let (active_screen, edge_tris): (&[[f64; 2]], Option<&[usize]>) =
                    match ctx.transform.warp().filter(|_| edge) {
                        Some(warp) => {
                            let edge_key = (poly_idx, tf.tile.wrap, tr_key);
                            let cache = edge_cache.as_mut().unwrap();
                            if !cache.entries.contains_key(&edge_key) {
                                let mesh = edge_triangles(
                                    ctx,
                                    &to_world,
                                    tf,
                                    warp,
                                    points,
                                    ring_lens,
                                    scratch.earcut.get_or_insert_with(earcut::Earcut::new),
                                    &mut scratch.earcut_holes,
                                    &mut scratch.earcut_indices,
                                );
                                let cost = mesh.0.len() + mesh.1.len();
                                if cache.elements + cost <= EDGE_CACHE_MAX_ELEMENTS {
                                    cache.elements += cost;
                                    cache.entries.insert(edge_key, mesh);
                                } else {
                                    owned_edge = Some(mesh);
                                }
                            }
                            if let Some((v, t)) = owned_edge.as_ref() {
                                (v.as_slice(), Some(t.as_slice()))
                            } else {
                                let (v, t) = &cache.entries[&edge_key];
                                (v.as_slice(), Some(t.as_slice()))
                            }
                        }
                        None => {
                            let pts = if globe_outline.is_some() {
                                // Only ring vertices are needed for boundary scanning and antialias outlines.
                                let ring_count: usize = ring_lens.iter().sum();
                                ring_only = ring_count;
                                &points[..ring_count]
                            } else {
                                points
                            };
                            project_polygon_points(
                                &mut screen,
                                ctx,
                                &projection,
                                is_smooth_poly,
                                crs_warp,
                                &bucket,
                                polygon,
                                pts,
                                &to_world,
                                &to_screen,
                            );
                            if reuse && opacity >= 0.01 {
                                // Subdivision appends interior vertices after the original rings.
                                let n = if ring_only > 0 { ring_only } else { ring_lens.iter().sum() };
                                projected.extend_from_slice(&screen[..n]);
                            }
                            (screen.as_slice(), None)
                        }
                    };
                if (!ctx.transform.is_projected() || is_smooth_poly || rings)
                    && outside_clip(active_screen, target.clip)
                {
                    continue;
                }
                #[cfg(feature = "scene-capture")]
                if let Some(scene) = scene.as_deref_mut()
                    && matches!(paint, FillPaint::Pattern { .. })
                    && opacity >= 0.01
                {
                    scene.require_raster(layer.index);
                }
                #[cfg(feature = "scene-capture")]
                if let Some(scene) = scene.as_deref_mut()
                    && !ctx.transform.is_projected()
                    && let FillPaint::Color(c) = paint
                {
                    let outline_rgba = outline_color.map(crate::scene::rgba8);
                    scene.push_fill(
                        crate::scene::rgba8(c),
                        outline_rgba,
                        active_screen,
                        ring_lens,
                        rect.unwrap_or(target.clip),
                    );
                }
                if let Some(index) = &mut index
                    && !ctx.transform.is_projected()
                {
                    index.fill_rings(active_screen, ring_lens);
                    if skip_interior {
                        continue;
                    }
                }
                #[cfg(feature = "scene-capture")]
                if skip_interior && !ctx.transform.is_projected() {
                    continue;
                }
                // Row by row over the whole polygon instead of triangle by triangle.
                let scanned = if !skip_interior
                    && !target.counting_fragments()
                    && let FillPaint::Color(c) = paint
                {
                    let boundary = if let Some(range) = globe_outline {
                        Some(&outline[range])
                    } else if rings {
                        polygon.outline.get().map(|range| &outline[range.clone()])
                    } else if !ctx.transform.is_projected() || is_smooth_poly {
                        polygon.boundary_lazy(
                            points,
                            ring_lens,
                            &mut outline,
                            &mut triangles_buf,
                            &mut scratch.earcut,
                            &mut scratch.earcut_holes,
                            &mut scratch.earcut_indices,
                            &mut scratch.outline_edges,
                        )
                    } else {
                        None
                    };
                    boundary.is_some_and(|boundary| {
                        let scanned = scratch.scan.runs(
                            rect.unwrap_or(target.clip),
                            active_screen,
                            boundary,
                            |y, x0, x1, count| {
                                if let Some(px) = opaque {
                                    fill_opaque_run(
                                        target,
                                        &mut covered,
                                        rect,
                                        tf.mask,
                                        lp.constant_opaque,
                                        px,
                                        y,
                                        x0,
                                        x1,
                                    );
                                } else {
                                    target.blend_run(rect.is_none().then_some(tf.mask), y, x0..x1, c, count);
                                }
                            },
                        );
                        if let Some(index) = &mut index
                            && scanned
                            && ctx.transform.is_projected()
                        {
                            index.fill_boundary(active_screen, boundary);
                        }
                        scanned
                    })
                } else {
                    false
                };
                if scanned {
                    // A successful boundary scan skips draw_tri, where projected
                    // fills are normally captured. Only the ring vertices are needed.
                    #[cfg(feature = "scene-capture")]
                    if let Some(scene) = scene.as_deref_mut()
                        && ctx.transform.is_projected()
                        && let FillPaint::Color(c) = paint
                    {
                        scene.push_fill(
                            crate::scene::rgba8(c),
                            None,
                            &active_screen[..ring_lens.iter().sum()],
                            ring_lens,
                            rect.unwrap_or(target.clip),
                        );
                    }
                    if !ctx.transform.is_projected() {
                        continue;
                    }
                }
                let active_screen = if !scanned && ring_only > 0 {
                    extend_screen(&mut screen, ctx.transform, &points[ring_only..], &to_world, to_screen);
                    screen.as_slice()
                } else {
                    active_screen
                };
                // Patterns of a projected output take the screen position only.
                if !scanned {
                    update_vary(
                        &mut scratch.vary,
                        tp.as_ref(),
                        pattern_size,
                        if edge { active_screen } else { points },
                        active_screen,
                    );
                }
                let mut tri_draw = FillTriDraw {
                    target,
                    covered: &mut covered,
                    mask: tf.mask,
                    rect,
                    paint,
                    opaque,
                    constant_opaque: lp.constant_opaque,
                    is_projected: ctx.transform.is_projected(),
                    skip_interior,
                    index: index.as_deref_mut(),
                    #[cfg(feature = "scene-capture")]
                    scene: scene.as_deref_mut(),
                };
                if !scanned {
                    draw_fill_triangles(
                        &mut tri_draw,
                        ctx,
                        &projection,
                        &bucket,
                        polygon,
                        points,
                        ring_lens,
                        active_screen,
                        edge,
                        rings,
                        is_smooth_poly,
                        edge_tris,
                        pattern_size,
                        &mut triangles_buf,
                        &mut scratch,
                        &to_screen,
                    );
                }
                if let Some(warp) = ctx.transform.warp().filter(|w| w.is_globe()) {
                    draw_globe_poles(
                        &mut tri_draw,
                        warp,
                        &tf.tile,
                        polygon,
                        points,
                        &triangles_buf,
                        tp.as_ref(),
                        pattern_size,
                        &mut scratch,
                        &to_screen,
                    );
                }
            }
            if let Some(index) = &mut index {
                index.finish_feature(tf, f);
            }
        }
        drop(triangles_buf);
        drop(edge_cache);
        drop(outline);
        if !outlines.is_empty() {
            prepared.push(PreparedOutlines {
                mask: tf.mask,
                bucket,
                outlines,
                projected,
                projection,
                tile_clip,
                to_world,
                crs_warp,
                pattern: tp,
            });
        }
    }
    draw_fill_outlines(
        target,
        ctx,
        pass,
        lp.outline_hidden,
        #[cfg(feature = "scene-capture")]
        lp.has_outline_color,
        &covered,
        prepared,
        &mut screen,
        &mut scratch,
        #[cfg(feature = "scene-capture")]
        scene,
    );
    pass == Pass::Opaque
}

pub(super) fn query_fill(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    subset: Subset,
    index: &mut crate::FeatureIndex,
) {
    let has_pattern = layer.paint_properties().is_set(crate::expression::style::Paint::FillPattern);
    let pattern_prop = layer.paint(crate::expression::style::Paint::FillPattern);
    let const_pattern_ok = (has_pattern && pattern_prop.is_feature_constant()).then(|| {
        let dummy = dummy_tile();
        let v = ctx.eval(pattern_prop, None, &dummy, ctx.transform.zoom.floor());
        pattern::image_name(&v).and_then(|n| ctx.images.get(n)).is_some()
    });
    if const_pattern_ok == Some(false) {
        return;
    }
    let mut screen = Vec::new();
    for tf in tiles {
        let subset = subset_in_tile(subset, tf.tile);
        if subset.is_some_and(<[_]>::is_empty) {
            continue;
        }
        let bucket = tf
            .cached_geometry(layer, ctx, 0.0, false)
            .unwrap_or_else(|| tf.store_geometry(layer, ctx, 0.0, false, FillBucket::new(layer, ctx, tf, 0.0)));
        if bucket.groups.is_empty() {
            continue;
        }
        index.begin_tile(tf.mask);
        let tr = ctx.translate(layer, "fill", &tf.tile);
        let world = ctx.tile_to_world(&tf.tile);
        let to_world = move |p| {
            let w = world(p);
            [w[0] + tr[0], w[1] + tr[1]]
        };
        let to_screen = |p: [f64; 2]| ctx.transform.world_to_screen(to_world(p));
        let tile_clip = TileClipInv::new(&to_screen, clip).and_then(|inv| inv.padded(2.0));
        let mut add_feature = |(i, polygons): &(usize, std::ops::Range<usize>)| {
            if let Some(tc) = tile_clip
                && !polygons.clone().any(|pi| bounds_overlap(bucket.polygons[pi].bounds, tc))
            {
                return;
            }
            let f = &bucket.features[*i];
            if has_pattern && const_pattern_ok.is_none() {
                let v = ctx.eval_paint(layer, pattern_prop, Some(f), &tf.tile, tf.tile.overscaled_z as f64);
                if pattern::image_name(&v).and_then(|n| ctx.images.get(n)).is_none() {
                    return;
                }
            }
            for poly_idx in polygons.clone() {
                let polygon = &bucket.polygons[poly_idx];
                let points = &bucket.points[polygon.points.clone()];
                let ring_lens = &bucket.ring_lens[polygon.ring_lens.clone()];
                screen.clear();
                extend_screen(&mut screen, ctx.transform, points, &to_world, to_screen);
                if outside_clip(&screen, clip) {
                    continue;
                }
                index.fill_rings(&screen, ring_lens);
            }
            index.finish_feature(tf, f);
        };
        let Some(subset) = subset else {
            bucket.groups.iter().for_each(add_feature);
            continue;
        };
        for (_, source_index) in subset {
            if let Ok(feature) = bucket.features.binary_search_by_key(source_index, |f| f.index)
                && let Ok(i) = bucket.groups.binary_search_by_key(&feature, |(i, _)| *i)
            {
                add_feature(&bucket.groups[i]);
            }
        }
    }
}

/// Clip a tile-space triangle (carrying its varying) to `x ∈ [lo, hi]` for zoom-0 globe antimeridian clipping.
fn clip_tri_x(tri: [[f64; 2]; 3], vary: [[f32; 2]; 3], lo: f64, hi: f64) -> ([([f64; 2], [f32; 2]); 5], usize) {
    let mut poly = [([0.0; 2], [0.0; 2]); 5];
    for i in 0..3 {
        poly[i] = (tri[i], vary[i]);
    }
    let mut len = 3usize;
    let mut out = [([0.0; 2], [0.0; 2]); 5];
    for &(bound, keep_ge) in &[(lo, true), (hi, false)] {
        let mut out_len = 0usize;
        for i in 0..len {
            let (pa, va) = poly[i];
            let (pb, vb) = poly[(i + 1) % len];
            let ia = if keep_ge { pa[0] >= bound } else { pa[0] <= bound };
            let ib = if keep_ge { pb[0] >= bound } else { pb[0] <= bound };
            if ia {
                out[out_len] = (pa, va);
                out_len += 1;
            }
            if ia != ib {
                let t = (bound - pa[0]) / (pb[0] - pa[0]);
                let p = [bound, pa[1] + (pb[1] - pa[1]) * t];
                let tf = t as f32;
                let v = [va[0] + (vb[0] - va[0]) * tf, va[1] + (vb[1] - va[1]) * tf];
                out[out_len] = (p, v);
                out_len += 1;
            }
        }
        poly = out;
        len = out_len;
        if len < 3 {
            break;
        }
    }
    (poly, len)
}

/// `Warp::world_range` for fills, whose two ends overlap by half a pixel in a projected view: their
/// curved edges are divided at different points, which would leave gaps between them.
fn padded_world_range(ctx: &Ctx, tile: &RenderTile) -> Option<[f64; 2]> {
    let warp = ctx.transform.warp()?;
    let pad = if warp.is_globe() { 0.0 } else { 0.5 * EXTENT / ctx.tile_px(tile) };
    warp.world_range(tile).map(|[lo, hi]| [lo - pad, hi + pad])
}

/// A concave ring can double back along the world cut. Remove paired
/// edges before clipping against the horizon: a tiny rounding difference
/// between opposite crossings can otherwise trace the entire limb.
pub(super) fn clip_globe_rings(rings: &[Vec<[f64; 2]>], lo: f64, hi: f64) -> Vec<Vec<[f64; 2]>> {
    let clipped = mvt::clip_axis(rings, GeomType::Polygon, lo, hi, 0);
    // Preserve the original vertices unless a cut has edges in both directions.
    let mut directions = [0u8; 2];
    for edge in clipped.iter().flat_map(|ring| ring.windows(2)) {
        let ([x, y], [xx, yy]) = (edge[0], edge[1]);
        if x == xx && (x == lo || x == hi) && y != yy {
            let seen = &mut directions[usize::from(x == hi)];
            *seen |= if y < yy { 1 } else { 2 };
            if *seen == 3 {
                // Only the outer ring and holes touching a cut can share cut edges.
                // project_screen assigns untouched holes to their projected outer rings.
                let mut rings = clipped.into_iter();
                let mut boundary = vec![rings.next().unwrap()];
                let mut holes = Vec::new();
                for ring in rings {
                    if ring.iter().any(|p| p[0] == lo || p[0] == hi) {
                        boundary.push(ring);
                    } else {
                        holes.push(ring);
                    }
                }
                return crate::union(boundary).into_iter().flatten().chain(holes).collect();
            }
        }
    }
    clipped
}

/// An `edge` polygon's rings projected along the edge of the map, in output device pixels, and their
/// triangles.
#[allow(clippy::too_many_arguments)]
fn edge_triangles(
    ctx: &Ctx,
    to_world: impl Fn([f64; 2]) -> [f64; 2],
    tf: &TileFeatures,
    warp: &crate::reproject::Warp,
    points: &[[f64; 2]],
    ring_lens: &[usize],
    earcut: &mut earcut::Earcut<f64>,
    holes: &mut Vec<usize>,
    indices: &mut Vec<usize>,
) -> (Vec<[f64; 2]>, Vec<usize>) {
    let ws = ctx.transform.world_size;
    let mut start = 0;
    let mut rings: Vec<Vec<[f64; 2]>> = ring_lens
        .iter()
        .map(|&len| {
            let ring = &points[start..start + len];
            start += len;
            ring.iter().map(|&p| to_world(p).map(|v| v / ws)).collect()
        })
        .collect();
    if let Some([lo, hi]) = padded_world_range(ctx, &tf.tile).map(|r| r.map(|x| x / EXTENT + tf.tile.wrap as f64))
        && rings.iter().flatten().any(|p| p[0] < lo || p[0] > hi)
    {
        rings = if warp.is_globe() {
            clip_globe_rings(&rings, lo, hi)
        } else {
            mvt::clip_axis(&rings, GeomType::Polygon, lo, hi, 0)
        };
    }
    // As densified in the bucket: the union in `project_screen` merges collinear points again,
    // and an edge with both ends off the map would lose what is on it in between.
    let tile = EXTENT * (1u64 << tf.tile.canonical.z) as f64;
    let split = if warp.is_globe() {
        Split::Grid { cell: Granularity::Fill.cell(tf.tile.canonical.z) / tile, unit: 1.0 / tile }
    } else {
        Split::Even(PROJECTED_SEGMENT / tile)
    };
    let rings = warp.project_screen(GeomType::Polygon, rings, split);
    let (mut points, mut triangles) = (Vec::new(), Vec::new());
    for polygon in classify_ring_indices(&rings, usize::MAX) {
        let base = points.len();
        holes.clear();
        for (i, j) in polygon.into_iter().enumerate() {
            if i > 0 {
                holes.push(points.len() - base);
            }
            points.extend_from_slice(&rings[j]);
        }
        indices.clear();
        earcut.earcut_slice(&points[base..], holes, indices);
        triangles.extend(indices.iter().map(|&i| base + i));
    }
    (points, triangles)
}

/// Whether triangles turn over when projected, covering area outside their polygon by over 1% of its own:
/// each edge can be nearly straight while a polygon curves around a singularity.
fn folded(projected: &[[f64; 2]], indices: &[usize]) -> bool {
    let (mut covered, mut area) = (0.0, 0.0);
    for &[a, b, c] in indices.as_chunks::<3>().0 {
        let [a, b, c] = [projected[a], projected[b], projected[c]];
        let v = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        covered += v.abs();
        area += v;
    }
    covered > 1.01 * area.abs()
}

/// Subdivision can place distinct vertices a few ulps apart. At that scale projection
/// roundoff can dominate the relative midpoint test, even on a smooth tile. Keep the
/// original check when an edge is shorter than sqrt(epsilon) times the tile extent.
pub(super) fn bent_short_edge(points: &[[f64; 2]], indices: &[usize], project: impl Fn([f64; 2]) -> [f64; 2]) -> bool {
    indices.as_chunks::<3>().0.iter().any(|&[a, b, c]| {
        let check = |i: usize, j: usize| {
            let (p, q) = (points[i], points[j]);
            (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) < f64::EPSILON * EXTENT * EXTENT
                && p != q
                && bent(&project, p, q, project(p), project(q), 0.)
        };
        check(a, b) || check(b, c) || check(c, a)
    })
}
