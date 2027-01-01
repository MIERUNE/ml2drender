//! Fill layer buckets, polygon triangulation, screen-space projection, drawing, and feature queries.

use super::densify::CheckedEdges;
use super::{
    BENT_MIN, BucketFeature, BucketKey, CrsOffsets, Ctx, EXTENT, GeomType, GeometryBucket, Layer, PaintScan, Pass, Rc,
    RefCell, RenderTile, Subset, Target, TileClipInv, TileFeatures, Transform, bent, bounds_overlap, dummy_tile, ex,
    line_segment, mvt, num, outside_clip, outside_clip_padded, pattern, raster, signed_area, subset_in_tile,
};

mod build;
#[cfg(feature = "cpu-extrusion")]
mod buildings;
#[cfg(all(test, feature = "cpu-extrusion"))]
pub(super) use buildings::ROOF_HEIGHTS;
#[cfg(feature = "cpu-extrusion")]
pub(super) use buildings::{Building, Buildings, RoofShape, clip_wall};
#[cfg(feature = "gpu-prototype")]
mod extrusion;
#[cfg(feature = "gpu-prototype")]
pub(crate) use extrusion::{ExtrusionLight, ExtrusionMesh, GlobeBuildings, globe_extrusions, gpu_extrusions};
#[cfg(feature = "gpu-prototype")]
mod gpu;
#[cfg(feature = "gpu-prototype")]
pub(crate) use gpu::gpu_fills;
mod interior;
mod paint;
mod patch;
mod rings;
mod tile;

use interior::{BucketCaches, FillPainter, draw_polygon};
use paint::{FillLayerPaint, FillPaint};
pub(super) use rings::RingCheck;
use tile::{EdgeCache, FillTile, fill_tile};

type FillGroup = (usize, std::ops::Range<usize>);

/// A fill layer's polygons in one tile, triangulated (lazily on Mercator).
pub(super) struct FillBucket {
    // Only a bucket shared between globe views needs the bounds of all vertices.
    bounds: std::cell::OnceCell<[f64; 4]>,
    features: Vec<BucketFeature>,
    groups: Vec<FillGroup>,
    pub(super) polygons: Vec<FillPolygon>,
    pub(super) points: Vec<[f64; 2]>,
    /// The points in the CRS of the bucket's key, from `FillPolygon::crs` for each polygon that is
    /// not drawn from `edge_cache`. Empty for a tile that has a cheaper stand-in for the projection.
    pub(super) crs: CrsOffsets,
    ring_lens: Vec<usize>,
    /// Indices are relative to each polygon's slice of points.
    triangles: RefCell<Vec<u32>>,
    /// Directed outline of each polygon's triangles (see `triangle_outline`).
    outline: RefCell<Vec<[u32; 2]>>,
    /// Screen-space `edge_triangles` meshes for the current camera.
    edge_cache: RefCell<EdgeCache>,
    pub(super) edits: super::patch::Edits,
    /// Elements of the lazy meshes that no polygon refers to any more.
    unused_mesh: usize,
}

/// A single convex ring is already the boundary left by cancelling the interior
/// edges of its triangulation. Keep lone triangles on the direct draw path.
pub(super) fn convex_ring_outline(points: &[[f64; 2]], out: &mut Vec<[u32; 2]>) -> bool {
    const LIMIT: f64 = (1 << 24) as f64;
    let m = points.len() - usize::from(points.len() >= 2 && points.first() == points.last());
    let ring = &points[..m];
    if !(4..=(1 << 31)).contains(&m) || !ring.iter().flatten().all(|v| v.fract() == 0.0 && v.abs() < LIMIT) {
        return false;
    }
    if let &[a, b, c, d] = ring {
        // Four strict turns of one sign imply a simple convex quad. A
        // self-intersection would require two turns of each sign.
        let turns = [side(a, b, c), side(b, c, d), side(c, d, a), side(d, a, b)];
        let positive = if turns.iter().all(|&v| v > 0.) {
            true
        } else if turns.iter().all(|&v| v < 0.) {
            false
        } else {
            return false;
        };
        out.extend_from_slice(if positive {
            &[[0, 1], [1, 2], [2, 3], [3, 0]]
        } else {
            &[[1, 0], [2, 1], [3, 2], [0, 3]]
        });
        return true;
    }
    let Some(positive) = convex_winding(ring) else {
        return false;
    };
    for i in 0..m {
        let (a, b) = (i as u32, ((i + 1) % m) as u32);
        out.push(if positive { [a, b] } else { [b, a] });
    }
    true
}

#[inline]
fn side(a: [f64; 2], b: [f64; 2], p: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

/// Strict convexity plus one turn around the ring rules out stars that wind twice.
fn convex_winding(points: &[[f64; 2]]) -> Option<bool> {
    let m = points.len();
    let mut sign = 0.0f64;
    let mut first_dx = 0i8;
    let mut prev_dx = 0i8;
    let mut dx_flips = 0u32;
    for i in 0..m {
        let a = points[i];
        let b = points[(i + 1) % m];
        let c = points[(i + 2) % m];
        let cross = side(a, b, c);
        if cross == 0.0 {
            return None;
        }
        if sign == 0.0 {
            sign = cross;
        } else if (cross > 0.0) != (sign > 0.0) {
            return None;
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
                    return None;
                }
            }
            prev_dx = dx;
        }
    }
    if first_dx != 0 && prev_dx != first_dx {
        dx_flips += 1;
    }
    if dx_flips > 2 {
        return None;
    }
    Some(sign > 0.0)
}

/// The edges left when a polygon's triangles, all turned the same way, cancel the edges they
/// share: the triangles cover what these edges wind around. Pushes nothing if a triangle has no
/// area or the coordinates are not small integers (the signs here must be exact).
pub(super) fn triangle_outline(points: &[[f64; 2]], triangles: &[u32], out: &mut Vec<[u32; 2]>, edges: &mut Vec<u64>) {
    const LIMIT: f64 = (1 << 24) as f64;
    if points.len() > (1 << 31) || !points.iter().flatten().all(|v| v.fract() == 0.0 && v.abs() < LIMIT) {
        return;
    }
    edges.clear();
    for t in triangles.as_chunks::<3>().0 {
        let [a, b, c] = t.map(|i| points[i as usize]);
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
    /// Whether the projected rings bound the polygon on a pure globe. Without `triangles`, it was
    /// not divided, and what cannot draw from the rings uses `edge_triangles`.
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
    /// Without a mesh: drawing on Mercator triangulates what is on the screen.
    fn lazy(storage: &[[f64; 2]], points: std::ops::Range<usize>, ring_lens: std::ops::Range<usize>) -> Self {
        Self {
            crs: 0,
            bounds: Self::bounds_of(&storage[points.clone()]),
            outline: Default::default(),
            points,
            ring_lens,
            triangles: Default::default(),
            edge: false,
            ring_outline: false,
            rings: false,
        }
    }

    pub(super) fn bounds_of(points: &[[f64; 2]]) -> [f32; 4] {
        let bounds = super::point_bounds(points.iter());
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
        holes: &mut Vec<u32>,
        indices: &'a mut Vec<u32>,
    ) -> &'a [u32] {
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
                holes.push(offset as u32);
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
        storage: &'a mut Vec<u32>,
        earcut: &mut Option<earcut::Earcut<f64>>,
        holes: &mut Vec<u32>,
        indices: &mut Vec<u32>,
    ) -> &'a [u32] {
        let range = self.triangles.get_or_init(|| {
            let start = storage.len();
            storage.extend_from_slice(Self::triangulate(points, ring_lens, earcut, holes, indices));
            start..storage.len()
        });
        &storage[range.clone()]
    }

    // Build only on the first visible, solid draw. Un-triangulated polygons whose rings neither
    // touch nor cross emit their oriented boundary directly without calling `earcut` or sorting edges.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn boundary_lazy<'a>(
        &self,
        points: &[[f64; 2]],
        ring_lens: &[usize],
        storage: &'a mut Vec<[u32; 2]>,
        triangles_storage: &mut Vec<u32>,
        earcut: &mut Option<earcut::Earcut<f64>>,
        holes: &mut Vec<u32>,
        indices: &mut Vec<u32>,
        edges: &mut Vec<u64>,
        rings: &mut RingCheck,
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
            if self.triangles.get().is_none() && rings.outline(points, ring_lens, storage) {
                return start..storage.len();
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
        triangles: &[u32],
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
        *self.bounds.get_or_init(|| super::point_bounds(self.points.iter()))
    }
}

impl FillBucket {
    pub(super) fn cache_bytes(&self) -> usize {
        use crate::vec_bytes as bytes;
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

    /// What drawing in one frame completes and reuses.
    fn caches(&self, ctx: &Ctx, tr: [f64; 2]) -> BucketCaches<'_> {
        let mut caches = BucketCaches {
            outline: self.outline.borrow_mut(),
            triangles: self.triangles.borrow_mut(),
            edges: None,
            tr_key: [0; 2],
        };
        if let Some(warp) = ctx.transform.warp() {
            let mut edges = self.edge_cache.borrow_mut();
            caches.tr_key = tr.map(|v| (v / ctx.transform.world_size).to_bits());
            edges.sync_camera(warp, caches.tr_key);
            caches.edges = Some(edges);
        }
        caches
    }

    /// The camera that can draw from `crs`: the points are of the tile's copy on the map.
    fn crs_warp<'a>(&self, ctx: &Ctx<'a>, tile: &RenderTile, tr: [f64; 2]) -> Option<&'a crate::reproject::Warp> {
        let on_map = |w: &&crate::reproject::Warp| w.tile_wrap(tile) == tile.wrap as f64;
        ctx.transform.warp().filter(|_| self.crs.len() > 0 && tr == [0.0; 2]).filter(on_map)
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

/// A tile and its outlines, retained until every interior has been drawn.
struct PreparedOutlines<'a, F> {
    tile: FillTile<'a, F>,
    outlines: Vec<(std::ops::Range<usize>, FillPaint<'a>)>,
    /// The screen positions of the rings, if the interiors left them.
    projected: Vec<[f64; 2]>,
}

/// Reusable per-draw scratch buffers for `draw_fill`.
#[derive(Default)]
struct FillScratch {
    scan: raster::Scan,
    outline_edges: Vec<u64>,
    rings: RingCheck,
    earcut: Option<earcut::Earcut<f64>>,
    earcut_holes: Vec<u32>,
    earcut_indices: Vec<u32>,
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

impl Ctx<'_> {
    pub(crate) fn release_clipped_fills(&self, layout: usize) {
        self.clipped_fills.borrow_mut().remove(&layout);
    }

    fn clipped_fill(&self, layer: &Layer, tf: &TileFeatures, area: [f32; 4], shared: bool) -> Rc<FillBucket> {
        // A different wrap or translation can expose other polygons. Reuse
        // only a mesh built for the same tile and a containing rectangle.
        let mut cache = self.clipped_fills.borrow_mut();
        let tiles = cache.entry(layer.bucket_id).or_default();
        let [l, t, r, b] = area;
        if let Some(([x0, y0, x1, y1], bucket)) = tiles.get(&tf.tile)
            && *x0 <= l
            && *y0 <= t
            && r <= *x1
            && b <= *y1
        {
            return Rc::clone(bucket);
        }
        tiles.remove(&tf.tile);
        // Leave room for small translations between layers sharing the layout.
        let pad = if shared { EXTENT as f32 / 64.0 } else { 0.0 };
        let area = [l - pad, t - pad, r + pad, b + pad];
        let bucket = Rc::new(FillBucket::build(layer, self, tf, 0., Some(area)));
        tiles.insert(tf.tile, (area, Rc::clone(&bucket)));
        bucket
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
        tf.cached_bucket(key)
            .and_then(|bucket| updated_bucket(bucket, key, layer, ctx, tf, meters))
            .unwrap_or_else(|| tf.store_bucket(key, FillBucket::new(layer, ctx, tf, meters)))
    } else {
        let (step, smooth) = if ctx.shares_globe_buckets(&tf.tile) {
            (ctx.globe_fill_step(&tf.tile), ctx.smooth_tile(&tf.tile))
        } else {
            (0.0, false)
        };
        fill_geometry(layer, ctx, tf, step, smooth)
    }
}

/// The bucket without rounded corners, with the edits since it was last used.
fn fill_geometry(layer: &Layer, ctx: &Ctx, tf: &TileFeatures, step: f64, smooth: bool) -> Rc<FillBucket> {
    if let Some(bucket) = tf.cached_geometry(layer, ctx, step, smooth)
        && let Some(bucket) = updated_bucket(bucket, BucketKey::geometry(layer, ctx), layer, ctx, tf, 0.)
    {
        return bucket;
    }
    tf.store_geometry(layer, ctx, step, smooth, FillBucket::new(layer, ctx, tf, 0.0))
}

fn updated_bucket(
    bucket: Rc<FillBucket>,
    key: BucketKey,
    layer: &Layer,
    ctx: &Ctx,
    tf: &TileFeatures,
    meters: f64,
) -> Option<Rc<FillBucket>> {
    if !bucket.edits.is_stale() {
        return Some(bucket);
    }
    drop(bucket);
    let patched = tf.take_bucket::<FillBucket>(key)?.patched(layer, ctx, tf, meters)?;
    Some(tf.return_bucket(key, patched))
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
    let below = |i: usize| occ[i] < layer_index || !cull && occ[i] != layer_index;
    let visible = |i: usize| match (outline_hidden, pass) {
        (true, Pass::All) => !covered.get(i),
        (true, _) => below(i),
        _ => true,
    };
    let scroll = ctx.transform.pan.map_or([0; 2], |pan| pan.offset);
    for PreparedOutlines { tile, outlines, projected } in prepared {
        let (mask, projection) = (tile.tf.mask, &tile.projection);
        let clip_rect = tile.rect.unwrap_or(tile.clip);
        let outline_mask = tile.rect.is_none().then_some(mask);
        let outline_rows = outline_mask.and_then(raster::Mask::rows_slice);
        let outline_inner = outline_mask.and_then(raster::Mask::inner_rect);
        let simple_clip = outline_mask.is_none() && scroll == [0; 2];
        let mut cache = projected.as_slice();
        let to_screen = |p: [f64; 2]| tile.to_screen(p);
        let clip_z0 = projection.clip_z0;
        for (range, paint) in outlines {
            let pattern_size = paint.pattern_size();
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
            for i in range {
                let Some(shape) = tile.shape(i, clip_rect) else { continue };
                let (points, rings, edge) = (shape.ring_points(), shape.ring_lens, shape.edge);
                let is_smooth_poly = shape.smooth;
                let certified = shape.polygon.rings && tile.crs_warp.is_some();
                let screen = if !edge && !cache.is_empty() {
                    let (ring, rest) = cache.split_at(points.len());
                    cache = rest;
                    ring
                } else {
                    tile.project(&shape, points.len(), screen_buf);
                    screen_buf.as_slice()
                };
                if (!ctx.transform.is_projected() || is_smooth_poly || certified) && outside_clip(screen, clip_rect) {
                    continue;
                }
                update_vary(&mut scratch.vary, tile.pattern.as_ref(), pattern_size, points, screen);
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
                        // Rectangular tiles have no per-pixel mask. Pick the depth test
                        // outside the edge loop, keeping the general path for pans and masks.
                        if simple_clip && !outline_hidden && !target.cull {
                            raster::solid_ring(target, clip_rect, ring, open, [0; 2], blender, |_, _, _, _| true);
                        } else if simple_clip && !occ.is_empty() {
                            raster::solid_ring(target, clip_rect, ring, open, [0; 2], blender, |_, i, _, _| below(i));
                        } else if scroll == [0; 2]
                            && !target.cull
                            && let Some(rows) = outline_rows
                        {
                            let inside_inner = outline_inner.is_some_and(|[il, it, ir, ib]| {
                                let (l, t, r, b) = (il as f64 + 1.0, it as f64 + 1.0, ir as f64 - 1.0, ib as f64 - 1.0);
                                ring.iter().all(|p| p[0] >= l && p[0] <= r && p[1] >= t && p[1] <= b)
                            });
                            if !outline_hidden {
                                if inside_inner {
                                    raster::solid_ring(target, clip_rect, ring, open, [0; 2], blender, |_, _, _, _| {
                                        true
                                    });
                                } else {
                                    raster::solid_ring(target, clip_rect, ring, open, [0; 2], blender, |_, _, x, y| {
                                        let r = &rows[y];
                                        x >= r.start && x < r.end
                                    });
                                }
                            } else if pass == Pass::All {
                                if inside_inner {
                                    raster::solid_ring(target, clip_rect, ring, open, [0; 2], blender, |_, i, _, _| {
                                        !covered.get(i)
                                    });
                                } else {
                                    raster::solid_ring(target, clip_rect, ring, open, [0; 2], blender, |_, i, x, y| {
                                        !covered.get(i) && {
                                            let r = &rows[y];
                                            x >= r.start && x < r.end
                                        }
                                    });
                                }
                            } else {
                                raster::solid_ring(target, clip_rect, ring, open, [0; 2], blender, |t, i, x, y| {
                                    t.visible(i) && visible(i) && {
                                        let r = &rows[y];
                                        x >= r.start && x < r.end
                                    }
                                });
                            }
                        } else {
                            raster::solid_ring(target, clip_rect, ring, open, scroll, blender, |t, i, x, y| {
                                t.visible(i) && visible(i) && outline_mask.is_none_or(|m| m.get(x, y))
                            });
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
                        if !(sa[0].is_finite() && sa[1].is_finite() && sb[0].is_finite() && sb[1].is_finite()) {
                            continue;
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
    #[cfg(feature = "scene-capture")]
    let capturing = index.is_some() || scene.is_some();
    #[cfg(not(feature = "scene-capture"))]
    let capturing = index.is_some();
    // The opaque pass already drew the interiors. Only outlines and
    // feature/scene capture can still need a bucket in the second pass.
    if pass == Pass::Translucent && !lp.antialias && !capturing {
        return false;
    }
    let hide_self = pass == Pass::Translucent && lp.outline_hidden;
    let is_projected = ctx.transform.is_projected();
    // The layer's opaque interior hides its own outline (the depth test). In `Pass::All`,
    // `covered` records the interior (tile masks are disjoint, so one buffer serves all tiles);
    // in `Pass::Translucent`, the opaque pass recorded it in `Target::occ` as this layer.
    let mut covered =
        raster::BitSet::zeroed(if lp.outline_hidden && pass == Pass::All { target.w * target.h } else { 0 });
    // Holding all edges until the outline pass took more memory than the buckets.
    let mut prepared = Vec::new();
    // Keep at most 1 MiB of Mercator positions across all tiles of this layer.
    let mut remaining = 65_536;
    let names = ctx.images.names();
    let lookup = |name: &str| names.contains(name);
    let env = ctx.eval_environment(ctx.transform.zoom).with_image_lookup(&lookup);
    let mut fill_scan = None;
    let mut clipped = Vec::new();
    let mut screen = Vec::new();
    let mut scratch = FillScratch::default();
    let partial = if !ctx.keep_buckets
        && !capturing
        && !ctx.queryable
        && !is_projected
        && lp.rounding.is_none()
        && lp.shared_paint
    {
        ctx.bucket_inputs.and_then(|groups| groups.get(&layer.bucket_id)).filter(|g| !g.per_feature())
    } else {
        None
    };
    for tf in tiles {
        let rect = tf.mask.rectangle_clip(target.clip);
        let clip = if capturing { target.clip } else { rect.unwrap_or_else(|| tf.mask.bounding_clip(target.clip)) };
        if !capturing && (clip[0] >= clip[2] || clip[1] >= clip[3] || target.clip_hidden(clip, hide_self)) {
            continue;
        }
        let tr = ctx.translate(layer, "fill", &tf.tile);
        let pattern = lp.has_pattern.then(|| pattern::TilePattern::new(ctx, &tf.tile));
        let build = |area: Option<[f32; 4]>| {
            // Partial meshes never enter the persistent tile cache.
            if let (Some(group), Some(a)) = (partial, area)
                && (a[2] - a[0]) * (a[3] - a[1]) < (EXTENT as f32).powi(2) * 0.75
            {
                if pass != Pass::All || !group.single_layer() {
                    return ctx.clipped_fill(layer, tf, a, !group.single_layer());
                }
                return Rc::new(FillBucket::build(layer, ctx, tf, 0., Some(a)));
            }
            fill_bucket_for_tile(layer, ctx, tf, lp.rounding)
        };
        let tile = fill_tile(ctx, tf, build, tr, clip, rect, pattern);
        let Some(&(first, _)) = tile.bucket.groups.first() else { continue };
        if let Some(index) = &mut index {
            index.begin_tile(tf.mask);
        }
        let mut caches = tile.bucket.caches(ctx, tr);
        let mut outlines = Vec::new();
        let mut projected = Vec::new();
        let mut reuse_until =
            if is_projected && lp.antialias && pass == Pass::All { tile.bucket.polygons.len() } else { 0 };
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
        let shared = [(first, 0..tile.bucket.polygons.len())];
        let one_group = lp.shared_paint && !capturing;
        let groups = if !one_group {
            &tile.bucket.groups[..]
        } else if lp.antialias && pass == Pass::All {
            tile.clipped_groups(first, &mut clipped).unwrap_or(&shared)
        } else {
            &shared
        };
        for (i, polygons) in groups {
            if !one_group && tile.all_outside(polygons.clone()) {
                continue;
            }
            let f = &tile.bucket.features[*i];
            let Some(fill) = lp.feature(layer, ctx, tf, f, &mut fill_scan, pass) else { continue };
            if lp.antialias && fill.visible {
                if !is_projected && one_group && pass == Pass::All && groups.len() == 1 {
                    reuse_until = tile.reserve_outline(&mut projected, &mut remaining);
                }
                outlines.push((polygons.clone(), fill.outline_color.map_or(fill.paint, FillPaint::Color)));
            }
            if !fill.draws_interior && !capturing {
                continue;
            }
            let mut painter = FillPainter {
                target,
                covered: &mut covered,
                mask: tf.mask,
                clip: rect.unwrap_or(clip),
                rect,
                fill,
                opaque: match fill.paint {
                    FillPaint::Color(c) => raster::opaque_pixel(c),
                    FillPaint::Pattern { .. } => None,
                },
                constant_opaque: lp.constant_opaque,
                is_projected,
                index: index.as_deref_mut(),
                #[cfg(feature = "scene-capture")]
                scene: scene.as_deref_mut(),
                #[cfg(feature = "scene-capture")]
                layer_index: layer.index,
            };
            for i in polygons.clone() {
                let projected = (i < reuse_until).then_some(&mut projected);
                draw_polygon(&mut painter, ctx, &tile, &mut caches, i, projected, &mut screen, &mut scratch);
            }
            if let Some(index) = &mut index {
                index.finish_feature(tf, f);
            }
        }
        drop(caches);
        if !outlines.is_empty() {
            prepared.push(PreparedOutlines { tile, outlines, projected });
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
    let globe = ctx.transform.warp().filter(|warp| warp.is_globe());
    let mut earcut = earcut::Earcut::new();
    for tf in tiles {
        let subset = subset_in_tile(subset, tf.tile);
        if subset.is_some_and(<[_]>::is_empty) {
            continue;
        }
        let bucket = fill_geometry(layer, ctx, tf, 0.0, false);
        if bucket.groups.is_empty() {
            continue;
        }
        index.begin_tile(tf.mask);
        let (y, last) = (tf.tile.canonical.y, (1u32 << tf.tile.canonical.z) - 1);
        type Beyond = fn(f64) -> bool;
        let poles: [(Option<[f64; 2]>, Beyond); 2] = [
            (globe.filter(|_| y == 0).and_then(|warp| warp.north_pole()), |y| y <= 0.),
            (globe.filter(|_| y == last).and_then(|warp| warp.south_pole()), |y| y >= EXTENT),
        ];
        let tr = ctx.translate(layer, "fill", &tf.tile);
        let world = ctx.tile_to_world(&tf.tile);
        let to_world = move |p| {
            let w = world(p);
            [w[0] + tr[0], w[1] + tr[1]]
        };
        let to_screen = |p: [f64; 2]| ctx.transform.world_to_screen(to_world(p));
        // Only of a flat map is the view a parallelogram in the tile.
        let flat = TileClipInv::new(&to_screen, clip).filter(|_| globe.is_none());
        let tile_clip = flat.and_then(|inv| inv.padded(2.0));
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
                // A polygon at the end of the world goes on to the pole.
                for (pole, beyond) in poles.iter().filter_map(|(pole, beyond)| Some(((*pole)?, beyond))) {
                    let mut start = 0;
                    for &len in ring_lens {
                        for i in start..(start + len).saturating_sub(1) {
                            let corners = [screen[i], screen[i + 1], pole];
                            if beyond(points[i][1]) && beyond(points[i + 1][1]) {
                                // Without an end behind the horizon, which is not finite.
                                index.fill_triangle(corners);
                            }
                        }
                        start += len;
                    }
                }
                // In a transition, the outline of what shows is not a circle, around which `edge_triangles`
                // could close a ring.
                #[cfg(feature = "gpu-prototype")]
                if let Some(warp) = globe.filter(|warp| warp.globeness() < 0.9999)
                    && (warp.world_range(&tf.tile).is_some() || screen.iter().flatten().any(|v| !v.is_finite()))
                {
                    let mut ends = ring_lens.iter().scan(0, |end, len| {
                        *end += len;
                        Some(*end)
                    });
                    let holes: Vec<usize> = ends.by_ref().take(ring_lens.len().saturating_sub(1)).collect();
                    let rings = &points[..ends.next().unwrap_or(0)];
                    let mut triangles: Vec<usize> = Vec::new();
                    earcut.earcut(rings.iter().copied(), &holes, &mut triangles);
                    let grid = super::globe::Grid::at(&tf.tile, warp.globeness());
                    let mut buffers = Default::default();
                    for t in triangles.as_chunks::<3>().0 {
                        super::globe::show_triangle(
                            t.map(|i| rings[i]),
                            grid,
                            warp.world_range(&tf.tile),
                            (to_screen, ctx.transform.world_to_screen(ctx.transform.center)),
                            &mut buffers,
                            |corners| index.fill_triangle(corners),
                        );
                    }
                    continue;
                }
                // On a globe, only what is on this side of the horizon and on one side of the world.
                if let Some(warp) = globe
                    && (warp.world_range(&tf.tile).is_some() || screen.iter().flatten().any(|v| !v.is_finite()))
                {
                    let (corners, triangles) = tile::edge_triangles(
                        ctx,
                        &to_world,
                        tf,
                        warp,
                        points,
                        ring_lens,
                        &mut earcut,
                        &mut Vec::new(),
                        &mut Vec::new(),
                    );
                    for t in triangles.as_chunks::<3>().0 {
                        index.fill_triangle(t.map(|i| corners[i as usize]));
                    }
                    continue;
                }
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

/// Whether triangles turn over when projected, covering area outside their polygon by over 1% of its own:
/// each edge can be nearly straight while a polygon curves around a singularity.
fn folded(projected: &[[f64; 2]], indices: &[u32]) -> bool {
    let (mut covered, mut area) = (0.0, 0.0);
    for &[a, b, c] in indices.as_chunks::<3>().0 {
        let [a, b, c] = [projected[a as usize], projected[b as usize], projected[c as usize]];
        let v = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        covered += v.abs();
        area += v;
    }
    covered > 1.01 * area.abs()
}

/// Subdivision can place distinct vertices a few ulps apart. At that scale projection
/// roundoff can dominate the relative midpoint test, even on a smooth tile. Keep the
/// original check when an edge is shorter than sqrt(epsilon) times the tile extent.
pub(super) fn bent_short_edge(points: &[[f64; 2]], indices: &[u32], project: impl Fn([f64; 2]) -> [f64; 2]) -> bool {
    indices.as_chunks::<3>().0.iter().any(|&[a, b, c]| {
        let check = |i: u32, j: u32| {
            let (p, q) = (points[i as usize], points[j as usize]);
            (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) < f64::EPSILON * EXTENT * EXTENT
                && p != q
                && bent(&project, p, q, project(p), project(q), 0.)
        };
        check(a, b) || check(b, c) || check(c, a)
    })
}
