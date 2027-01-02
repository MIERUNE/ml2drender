//! Fill layer buckets, polygon triangulation, screen-space projection, drawing, and feature queries.

use super::densify::CheckedEdges;
use super::{
    BENT_MIN, BucketFeature, BucketKey, CrsOffsets, Ctx, EXTENT, GeomType, GeometryBucket, Layer, PaintScan, Pass, Rc,
    RefCell, RenderTile, Subset, Target, TileClipInv, TileFeatures, Transform, bent, bounds_overlap, dummy_tile, ex,
    line_segment, mvt, num, outside_clip, outside_clip_padded, pattern, raster, signed_area, subset_in_tile,
};

mod batch;
mod build;
#[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
mod building_paint;
#[cfg(feature = "geometry-export")]
mod styled;
#[cfg(feature = "geometry-export")]
pub(crate) use styled::{StyledBuilding, styled_buildings};
#[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
mod buildings;
mod cap;
pub(crate) use batch::draw_batch;
mod cpu;
#[cfg(all(test, any(feature = "cpu-extrusion", feature = "gpu-prototype")))]
pub(super) use buildings::ROOF_HEIGHTS;
#[cfg(feature = "gpu-prototype")]
mod extrusion;
#[cfg(feature = "gpu-prototype")]
pub(crate) mod gpu;
mod interior;
mod paint;
mod patch;
mod query;
mod rings;
#[cfg(test)]
mod tests;
mod tile;

use crate::hash::HashMap;
#[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
pub(super) use buildings::RoofShape;
#[cfg(feature = "cpu-extrusion")]
pub(super) use buildings::{Building, Buildings, Footprint, clip_wall, on_boundary};
pub(crate) use cpu::draw;
#[cfg(all(feature = "gpu-prototype", feature = "cpu"))]
pub(crate) use extrusion::ImageList;
#[cfg(feature = "gpu-prototype")]
pub(crate) use extrusion::{
    ExtrusionLight, ExtrusionMesh, GlobeBuildings, PatternView, TileMesh, globe_extrusions, gpu_extrusions,
};
use interior::{BucketCaches, FillPainter, draw_polygon};
use paint::{FillLayerPaint, FillPaint};
pub(super) use paint::{PAD_PX, PAINT_SPEC};
pub(crate) use paint::{can_scroll, rounding};
pub(crate) use query::intersects;
pub(super) use query::query;
use rings::RingCheck;
use tile::{EdgeCache, FillTile, fill_tile};

type FillGroup = (usize, std::ops::Range<usize>);

/// A fill layer's polygons in one tile, triangulated (lazily on Mercator).
pub(super) struct FillBucket {
    // Only a bucket shared between globe views needs the bounds of all vertices.
    bounds: std::cell::OnceCell<[f64; 4]>,
    features: Vec<BucketFeature>,
    groups: Vec<FillGroup>,
    polygons: Vec<FillPolygon>,
    points: Vec<[f64; 2]>,
    /// The points in the CRS of the bucket's key, from `FillPolygon::crs` for each polygon that is
    /// not drawn from `edge_cache`. Empty for a tile that has a cheaper stand-in for the projection.
    crs: CrsOffsets,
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

/// Indices are local to a polygon. A closed ring with no skipped edges can
/// use a prefix of one chain, ending at the repeated first point.
enum Outline {
    Stored(std::ops::Range<usize>),
    Shared(&'static [[u32; 2]]),
}

impl Outline {
    // A 1 KiB table covers both directions for up to 64 edges.
    fn chain(n: usize, positive: bool) -> Option<&'static [[u32; 2]]> {
        const fn edges(positive: bool) -> [[u32; 2]; 64] {
            let mut result = [[0; 2]; 64];
            let mut i = 0;
            while i < result.len() {
                let a = i as u32;
                result[i] = if positive { [a, a + 1] } else { [a + 1, a] };
                i += 1;
            }
            result
        }
        static FORWARD: [[u32; 2]; 64] = edges(true);
        static BACKWARD: [[u32; 2]; 64] = edges(false);
        let path = if positive { &FORWARD } else { &BACKWARD };
        path.get(..n)
    }

    fn edges<'a>(&self, storage: &'a [[u32; 2]]) -> &'a [[u32; 2]] {
        match self {
            Self::Stored(range) => &storage[range.clone()],
            Self::Shared(edges) => edges,
        }
    }

    fn stored_len(&self) -> usize {
        match self {
            Self::Stored(range) => range.len(),
            Self::Shared(_) => 0,
        }
    }
}

#[cfg(test)]
fn convex_ring_outline(points: &[[f64; 2]], out: &mut Vec<[u32; 2]>) -> bool {
    let Some(outline) = convex_outline(points, out) else { return false };
    if let Outline::Shared(edges) = outline {
        out.extend_from_slice(edges);
    }
    true
}

/// A single convex ring is already the boundary left by cancelling the interior
/// edges of its triangulation. Keep lone triangles on the direct draw path.
fn convex_outline(points: &[[f64; 2]], out: &mut Vec<[u32; 2]>) -> Option<Outline> {
    const LIMIT: f64 = (1 << 24) as f64;
    let m = points.len() - usize::from(points.len() >= 2 && points.first() == points.last());
    let ring = &points[..m];
    if !(4..=(1 << 31)).contains(&m) || !ring.iter().flatten().all(|v| v.fract() == 0.0 && v.abs() < LIMIT) {
        return None;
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
            return None;
        };
        // Scan::quad recognizes the cycle through index 0, including on open rings.
        return Some(Outline::Shared(if positive {
            &[[0, 1], [1, 2], [2, 3], [3, 0]]
        } else {
            &[[1, 0], [2, 1], [3, 2], [0, 3]]
        }));
    }
    let positive = convex_winding(ring)?;
    if points.len() > m
        && let Some(edges) = Outline::chain(m, positive)
    {
        return Some(Outline::Shared(edges));
    }
    let start = out.len();
    for i in 0..m {
        let (a, b) = (i as u32, ((i + 1) % m) as u32);
        out.push(if positive { [a, b] } else { [b, a] });
    }
    Some(Outline::Stored(start..out.len()))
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
fn triangle_outline(points: &[[f64; 2]], triangles: &[u32], out: &mut Vec<[u32; 2]>, edges: &mut Vec<u64>) {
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

struct FillPolygon {
    points: std::ops::Range<usize>,
    /// Where `points` start in `FillBucket::crs`.
    crs: u32,
    ring_lens: std::ops::Range<usize>,
    triangles: std::cell::OnceCell<std::ops::Range<usize>>,
    outline: std::cell::OnceCell<Outline>,
    /// Around the points, in tile units: [left, top, right, bottom].
    bounds: [f32; 4],
    /// Whether a ring leaves the projected output's map (e.g. through an azimuthal projection's
    /// antipode, which spreads over its outline): triangles cannot follow the edge there, so the
    /// polygon is triangulated on screen instead, along the edge (`Warp::project_screen`).
    edge: bool,
    /// Whether the projected rings bound the polygon on a pure globe. Without `triangles`, it was
    /// not divided, and what cannot draw from the rings uses `edge_triangles`.
    /// Only an outline certified intact during subdivision can use just the ring vertices.
    /// A later `boundary_lazy` scan can cache edges that reference new midpoints.
    ring_outline: bool,
    /// The projected rings bound the projected polygon: `outline` is their edges, and `triangles`
    /// come from the rings in the CRS, only when something needs them.
    rings: bool,
}

/// The edges of `rings` as a boundary for `raster::Scan`, if the area between them projects to the
/// area between their projections (`crs`). The projections are one-to-one, so a ring that stays on
/// the map without a jump keeps its inside there as long as it keeps its direction: around a
/// singularity (e.g. the antipode of an azimuthal projection) it turns over.
fn projected_ring_outline(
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

    fn bounds_of(points: &[[f64; 2]]) -> [f32; 4] {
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
    fn ensure_triangles<'a>(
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

    // Build only on the first visible, solid draw. Rings that pass the intersection
    // check emit their oriented boundary directly without calling `earcut` or sorting edges.
    #[expect(clippy::too_many_arguments)]
    fn boundary_lazy<'a>(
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
        let outline = self.outline.get_or_init(|| {
            let start = storage.len();
            if self.triangles.get().is_none() && ring_lens.len() == 1 {
                let m = if points.len() >= 2 && points[0] == points[points.len() - 1] {
                    points.len() - 1
                } else {
                    points.len()
                };
                if m <= 3 {
                    return Outline::Stored(start..start);
                }
                if let Some(outline) = convex_outline(points, storage) {
                    return outline;
                }
            }
            if self.triangles.get().is_none() && rings.outline(points, ring_lens, storage) {
                // Match the actual indices. Holes and skipped zero-length edges can
                // break the chain even when the first and last points coincide.
                let added = &storage[start..];
                if let Some(first) = added.first()
                    && let Some(edges) = Outline::chain(added.len(), first[0] == 0)
                    && added == edges
                {
                    storage.truncate(start);
                    return Outline::Shared(edges);
                }
                return Outline::Stored(start..storage.len());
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
            Outline::Stored(start..storage.len())
        });
        let edges = outline.edges(storage);
        (!edges.is_empty()).then_some(edges)
    }

    // Build only on the first visible, solid, non-projected draw. A lone
    // triangle already draws one run per row and needs no outline.
    #[cfg(test)]
    fn boundary<'a>(
        &self,
        points: &[[f64; 2]],
        triangles: &[u32],
        storage: &'a mut Vec<[u32; 2]>,
        edges: &mut Vec<u64>,
    ) -> Option<&'a [[u32; 2]]> {
        if triangles.len() <= 3 {
            return None;
        }
        let outline = self.outline.get_or_init(|| {
            let start = storage.len();
            triangle_outline(points, triangles, storage, edges);
            Outline::Stored(start..storage.len())
        });
        let edges = outline.edges(storage);
        (!edges.is_empty()).then_some(edges)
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
    fn polygon_crs(&self, polygon: &FillPolygon, n: usize) -> impl Iterator<Item = [f64; 2]> + '_ {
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

/// `extend_screen` for points already in the CRS. Kept out of `cpu::draw`, whose other paths slow
/// down when this is inlined.
#[inline(never)]
fn extend_from_crs(screen: &mut Vec<[f64; 2]>, warp: &crate::reproject::Warp, crs: impl Iterator<Item = [f64; 2]>) {
    screen.extend(crs.map(|p| warp.crs_to_screen(p)));
}

/// Reusable per-draw scratch buffers for `cpu::draw`.
#[derive(Default)]
struct FillScratch {
    scan: raster::Scan,
    outline_edges: Vec<u64>,
    rings: RingCheck,
    earcut: Option<earcut::Earcut<f64>>,
    earcut_holes: Vec<u32>,
    earcut_indices: Vec<u32>,
    checked: CheckedEdges,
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

/// Per frame, by shared layout and tile, with the rectangle covered by each mesh.
pub(super) type ClippedFills = HashMap<usize, HashMap<RenderTile, ([f32; 4], Rc<FillBucket>)>>;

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
        let key = BucketKey::RoundedFill {
            layout: layer.bucket_id,
            crs,
            copy: ctx.transform.world_copy(&tf.tile),
            meters: meters.to_bits(),
        };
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
    fill_geometry_of(None, layer, ctx, tf, step, smooth)
}

/// That of the whole tile if it is cached, and otherwise of the features in `subset`. Edits drop what is bent for a
/// camera, and a few features need not bring back the others.
fn fill_geometry_of(
    subset: super::Subset,
    layer: &Layer,
    ctx: &Ctx,
    tf: &TileFeatures,
    step: f64,
    smooth: bool,
) -> Rc<FillBucket> {
    if let Some(bucket) = tf.cached_geometry(layer, ctx, step, smooth)
        && let Some(bucket) = updated_bucket(bucket, BucketKey::geometry(layer, ctx, &tf.tile), layer, ctx, tf, 0.)
    {
        return bucket;
    }
    if let Some(subset) = subset {
        return Rc::new(FillBucket::of(ctx.subset_selection(layer, tf, subset), layer, ctx, tf, 0., None));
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

/// A concave ring can double back along the world cut. Remove paired
/// edges before clipping against the horizon: a tiny rounding difference
/// between opposite crossings can otherwise trace the entire limb.
fn clip_globe_rings(rings: &[Vec<[f64; 2]>], lo: f64, hi: f64) -> Vec<Vec<[f64; 2]>> {
    let clipped = mvt::clip_axis(rings, GeomType::Polygon, lo, hi, 0);
    // Preserve the original vertices unless a cut has edges in both directions.
    let mut directions = [0u8; 2];
    for &[[x, y], [xx, yy]] in clipped.iter().flat_map(|ring| ring.array_windows()) {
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
fn bent_short_edge(points: &[[f64; 2]], indices: &[u32], project: impl Fn([f64; 2]) -> [f64; 2]) -> bool {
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
