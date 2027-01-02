//! One tile of a fill layer: where its polygons go on the screen, and which are off it.

use super::{FillBucket, FillGroup, FillPolygon, clip_globe_rings, extend_from_crs, extend_screen};
use crate::render::{
    BEND_PX, Ctx, EXTENT, GeomType, Granularity, HashMap, PROJECTED_SEGMENT, Rc, RenderTile, SMOOTH_BUFFER, Split,
    TileClipInv, TileFeatures, TileScreenQuad, TileSmooth, Transform, bounds_overlap, classify_ring_indices, mvt,
    pattern,
};
use crate::reproject::Warp;

/// Cap cached `edge_triangles` vertices + indices per fill bucket (~0.5 MiB worst case).
const EDGE_CACHE_MAX_ELEMENTS: usize = 65_536;

pub(super) type EdgeCacheKey = (usize, i32, [u64; 2]);
pub(super) type EdgeMesh = (Vec<[f64; 2]>, Vec<u32>);

/// Single-camera cache of `edge_triangles` meshes on a `FillBucket`.
/// Shifted when the camera only moves (`Warp::moved_from`), and cleared on any other change of
/// `Warp::screen_key`, so that pan/zoom never grows memory.
#[derive(Default)]
pub(super) struct EdgeCache {
    screen_key: u64,
    elements: usize,
    pub(super) entries: HashMap<EdgeCacheKey, EdgeMesh>,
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

    pub(super) fn sync_camera(&mut self, warp: &crate::reproject::Warp, tr_key: [u64; 2]) {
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

    /// The mesh of `key`, built if it is new. One that does not fit the cache is left in `spare`.
    pub(super) fn mesh<'b>(
        &'b mut self,
        key: EdgeCacheKey,
        spare: &'b mut Option<EdgeMesh>,
        build: impl FnOnce() -> EdgeMesh,
    ) -> &'b EdgeMesh {
        if !self.entries.contains_key(&key) {
            let mesh = build();
            let cost = mesh.0.len() + mesh.1.len();
            if self.elements + cost > EDGE_CACHE_MAX_ELEMENTS {
                return spare.insert(mesh);
            }
            self.elements += cost;
            self.entries.insert(key, mesh);
        }
        &self.entries[&key]
    }
}

/// The interior and outline must cull the same polygons in the same order when
/// the outline borrows projected ring vertices from the interior pass.
pub(super) struct FillProjection<'a> {
    transform: &'a Transform,
    smoothness: TileSmooth,
    quad: Option<TileScreenQuad>,
    flat_pad: f64,
    /// `Warp::world_range`.
    pub(super) clip_z0: Option<[f64; 2]>,
    /// `padded_world_range`.
    pub(super) clip_tris: Option<[f64; 2]>,
    pub(super) pure_globe_untranslated: bool,
    /// Tile-unit `y` range `[min_y, max_y]` outside which every vertex is behind a pure globe's
    /// horizon after `fill-translate`.
    globe_visible_y: Option<[f64; 2]>,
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
        let globe_visible_y = globe.and_then(Warp::globe_visible_y_range).map(|[min_y, max_y]| {
            let n = (1u64 << tile.canonical.z) as f64;
            let y0 = tile.canonical.y as f64;
            let dy = tr[1] / transform.world_size;
            let to_tile = |wy: f64| if wy.is_finite() { ((wy - dy) * n - y0) * EXTENT } else { wy };
            [to_tile(min_y), to_tile(max_y)]
        });
        Self {
            transform,
            smoothness,
            quad,
            flat_pad,
            clip_z0,
            clip_tris: padded_world_range(ctx, tile),
            shift,
            pure_globe_untranslated: untranslated && globe.is_some_and(|w| w.globeness() >= 0.9999),
            globe_visible_y,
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
        if let Some([min_y, max_y]) = self.globe_visible_y
            && (f64::from(polygon.bounds[1]) > max_y || f64::from(polygon.bounds[3]) < min_y)
        {
            return true;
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

/// What the interiors and the outlines of a tile share.
pub(super) struct FillTile<'a, F> {
    pub(super) tf: &'a TileFeatures<'a>,
    pub(super) bucket: Rc<FillBucket>,
    pub(super) projection: FillProjection<'a>,
    /// Including `fill-translate`.
    pub(super) to_world: F,
    /// `FillBucket::crs_warp`.
    pub(super) crs_warp: Option<&'a Warp>,
    /// The bounding clip of this tile (exact rectangle or conservative mask bounding box).
    pub(super) clip: [usize; 4],
    /// The clip, if it leaves out what other tiles cover.
    pub(super) rect: Option<[usize; 4]>,
    /// Polygons outside this area are off the screen, in tile units (`smooth_only` when derived
    /// from a projected `TileScreenQuad`, where only smooth-buffer polygons may be culled).
    area: Option<([f32; 4], bool)>,
    pub(super) pattern: Option<pattern::TilePattern>,
}

/// A polygon of a tile.
#[derive(Clone, Copy)]
pub(super) struct FillShape<'b> {
    pub(super) polygon: &'b FillPolygon,
    pub(super) points: &'b [[f64; 2]],
    pub(super) ring_lens: &'b [usize],
    /// `FillProjection::is_smooth` and `on_edge`.
    pub(super) smooth: bool,
    pub(super) edge: bool,
}

impl<'b> FillShape<'b> {
    /// The points of the rings. Subdivision appends those that only interior triangles use.
    pub(super) fn ring_points(&self) -> &'b [[f64; 2]] {
        &self.points[..self.ring_lens.iter().sum()]
    }

    /// Whether the projected rings bound the polygon.
    pub(super) fn rings(&self) -> bool {
        self.polygon.rings && !self.edge
    }
}

/// `clip` restricts the polygons, and `rect` the pixels.
pub(super) fn fill_tile<'a>(
    ctx: &'a Ctx<'a>,
    tf: &'a TileFeatures<'a>,
    build: impl FnOnce(Option<[f32; 4]>) -> Rc<FillBucket>,
    tr: [f64; 2],
    clip: [usize; 4],
    rect: Option<[usize; 4]>,
    pattern: Option<pattern::TilePattern>,
) -> FillTile<'a, impl Fn([f64; 2]) -> [f64; 2]> {
    let world = ctx.tile_to_world(&tf.tile);
    let to_world = move |p| {
        let w = world(p);
        [w[0] + tr[0], w[1] + tr[1]]
    };
    let mercator_area = if !ctx.transform.is_projected() {
        TileClipInv::new(&|p| ctx.transform.world_to_screen(to_world(p)), clip)
            .and_then(|inv| inv.padded(super::PAD_PX))
    } else {
        None
    };
    let bucket = build(mercator_area);
    let crs_warp = bucket.crs_warp(ctx, &tf.tile, tr);
    let projection = FillProjection::new(ctx, &tf.tile, tr);
    let area = if let Some(a) = mercator_area {
        Some((a, false))
    } else if projection.smoothness == TileSmooth::Flat
        && let Some(q) = projection.quad
    {
        TileClipInv::from_quad(q, clip, projection.flat_pad)
            .and_then(|inv| inv.padded(super::PAD_PX))
            .map(|a| (a, true))
    } else {
        None
    };
    FillTile { tf, bucket, projection, to_world, crs_warp, clip, rect, area, pattern }
}

impl<F: Fn([f64; 2]) -> [f64; 2]> FillTile<'_, F> {
    #[inline]
    pub(super) fn to_screen(&self, p: [f64; 2]) -> [f64; 2] {
        self.projection.transform.world_to_screen((self.to_world)(p))
    }

    /// The position in a world of size 1.
    pub(super) fn to_mercator(&self, p: [f64; 2]) -> [f64; 2] {
        (self.to_world)(p).map(|v| v / self.projection.transform.world_size)
    }

    /// Reserve whole polygons in bucket order. Both passes skip culled polygons,
    /// so the outline pass can consume this prefix until it runs out of vertices.
    /// Small clips rarely visit enough polygons to justify a tile-sized allocation.
    pub(super) fn reserve_outline(&self, positions: &mut Vec<[f64; 2]>, remaining: &mut usize) -> usize {
        let Some(([l, t, r, b], _)) = self.area else { return 0 };
        let polygons = &self.bucket.polygons;
        if *remaining == 0 || polygons.len() < 256 || (r - l) * (b - t) < (EXTENT as f32).powi(2) / 2. {
            return 0;
        }
        let count = polygons.partition_point(|p| p.points.end <= *remaining);
        if count > 0 {
            let n = polygons[count - 1].points.end;
            positions.reserve_exact(n);
            *remaining -= n;
        }
        count
    }

    /// For a small Mercator clip, scan a shared paint group once for both
    /// passes. Keep consecutive polygons together in the original draw order.
    /// Bound both the scratch list and the outline paints held until layer end.
    pub(super) fn clipped_groups<'a>(&self, first: usize, out: &'a mut Vec<FillGroup>) -> Option<&'a [FillGroup]> {
        const MAX_RUNS: usize = 64;
        let (area, smooth_only) = self.area?;
        let polygons = &self.bucket.polygons;
        let clip_area = (area[2] - area[0]) * (area[3] - area[1]);
        if polygons.len() < 256 || clip_area > (EXTENT as f32).powi(2) / 16. {
            return None;
        }
        out.clear();
        for (i, polygon) in polygons.iter().enumerate() {
            if !bounds_overlap(polygon.bounds, area) && (!smooth_only || self.projection.is_smooth(polygon)) {
                continue;
            }
            if let Some((_, range)) = out.last_mut()
                && range.end == i
            {
                range.end += 1;
            } else if out.len() + 1 == MAX_RUNS {
                // Scan the remaining suffix normally. Both passes still
                // test each polygon with `shape`, including gaps in this range.
                out.push((first, i..polygons.len()));
                break;
            } else {
                out.push((first, i..i + 1));
            }
        }
        Some(out)
    }

    /// Whether `area` rules out all of the polygons.
    pub(super) fn all_outside(&self, polygons: std::ops::Range<usize>) -> bool {
        self.area.is_some_and(|(area, smooth_only)| {
            !self.bucket.polygons[polygons]
                .iter()
                .any(|p| bounds_overlap(p.bounds, area) || (smooth_only && !self.projection.is_smooth(p)))
        })
    }

    /// A polygon of the bucket, unless its bounds are off the screen.
    #[inline]
    pub(super) fn shape(&self, i: usize, clip: [usize; 4]) -> Option<FillShape<'_>> {
        let bucket = &*self.bucket;
        let polygon = &bucket.polygons[i];
        // An edit took it away.
        if polygon.ring_lens.is_empty() {
            return None;
        }
        let smooth = self.projection.is_smooth(polygon);
        let off_screen = match self.area {
            Some((area, smooth_only)) if !smooth_only || smooth => !bounds_overlap(polygon.bounds, area),
            _ => self.projection.off_screen(polygon, smooth, &|p| self.to_screen(p), clip),
        };
        (!off_screen).then(|| FillShape {
            polygon,
            points: &bucket.points[polygon.points.clone()],
            ring_lens: &bucket.ring_lens[polygon.ring_lens.clone()],
            smooth,
            edge: self.projection.on_edge(polygon),
        })
    }

    /// The screen positions of the first `n` points of a polygon.
    #[inline]
    pub(super) fn project(&self, shape: &FillShape, n: usize, screen: &mut Vec<[f64; 2]>) {
        screen.clear();
        self.project_append(shape, n, screen);
    }

    /// Append the screen positions of the first `n` points of a polygon to `screen`.
    #[inline]
    pub(super) fn project_append(&self, shape: &FillShape, n: usize, screen: &mut Vec<[f64; 2]>) {
        let points = &shape.points[..n];
        if let Some(q) = &self.projection.quad
            && shape.smooth
        {
            screen.extend(points.iter().map(|&p| q.eval(p)));
        } else if let Some(warp) = self.crs_warp.filter(|_| !shape.edge) {
            extend_from_crs(screen, warp, self.bucket.polygon_crs(shape.polygon, n));
        } else {
            extend_screen(screen, self.projection.transform, points, &self.to_world, |p| self.to_screen(p));
        }
    }
}

/// `Warp::world_range` for fills, whose two ends overlap by half a pixel in a projected view: their
/// curved edges are divided at different points, which would leave gaps between them.
fn padded_world_range(ctx: &Ctx, tile: &RenderTile) -> Option<[f64; 2]> {
    let warp = ctx.transform.warp()?;
    let pad = if warp.is_globe() { 0.0 } else { 0.5 * EXTENT / ctx.tile_px(tile) };
    warp.world_range(tile).map(|[lo, hi]| [lo - pad, hi + pad])
}

/// An `edge` polygon's rings projected along the edge of the map, in output device pixels, and their
/// triangles.
#[expect(clippy::too_many_arguments)]
pub(super) fn edge_triangles(
    ctx: &Ctx,
    to_world: impl Fn([f64; 2]) -> [f64; 2],
    tf: &TileFeatures,
    warp: &crate::reproject::Warp,
    points: &[[f64; 2]],
    ring_lens: &[usize],
    earcut: &mut earcut::Earcut<f64>,
    holes: &mut Vec<u32>,
    indices: &mut Vec<u32>,
) -> (Vec<[f64; 2]>, Vec<u32>) {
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
        Split::Grid { cell: ctx.globe_cell(Granularity::Fill, tf.tile.canonical.z) / tile, unit: 1.0 / tile }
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
                holes.push((points.len() - base) as u32);
            }
            points.extend_from_slice(&rings[j]);
        }
        indices.clear();
        earcut.earcut_slice(&points[base..], holes, indices);
        let base = base as u32;
        triangles.extend(indices.iter().map(|&i| base + i));
    }
    (points, triangles)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{Mask, dummy_tile};

    #[test]
    fn partial_fill_keeps_enclosing_and_touching_rings_without_caching_the_clip() {
        use crate::render::{Pass, Target, TileBuckets, bucket_inputs, fill};
        let style = crate::style::Style::parse(serde_json::json!({
            "version": 8, "sources": {"s": {"type": "vector"}},
            "layers": [{"id": "f", "type": "fill", "source": "s", "source-layer": "p",
                        "paint": {"fill-opacity": 0.5, "fill-translate": [2, 0]}}]
        }));
        let transform = Transform::new([0., 0.], 0., 0., 512., 512., 1.);
        let images = crate::sprite::ImageMap::default();
        let inputs = bucket_inputs(&style.layers);
        let mut ctx = Ctx::new(&transform, &images).with_bucket_inputs(&inputs, false);
        ctx.keep_buckets = false;
        let square = |l, r| vec![[l, l], [r, l], [r, r], [l, r], [l, l]];
        let features = [
            // One feature with two disjoint polygons, only one in each clip.
            vec![square(512, 1024), square(4080, 4160)],
            vec![square(2000, 6000)],
            vec![square(4200, 4500)],
            vec![square(3000, 5000), square(4040, 4140).into_iter().rev().collect()],
        ]
        .into_iter()
        .map(|rings| mvt::Feature {
            id: None,
            ty: GeomType::Polygon,
            properties: crate::expression::Properties::Object(Default::default()),
            geometry: mvt::Geometry::from_paths(rings),
        })
        .collect();
        let data = mvt::encode(&[mvt::Layer { name: "p".into(), extent: 8192, features }]);
        let layers = mvt::decode(&data, |_| true).unwrap();
        let buckets = TileBuckets::default();
        let mask = Mask::from_quad(512, 512, [[0., 0.], [512., 0.], [512., 512.], [0., 512.]]);
        let tf = TileFeatures { tile: dummy_tile(), layer: &layers[0], mask: &mask, buckets: Some(&buckets) };
        let layer = &style.layers[0];
        let partial = FillBucket::build(layer, &ctx, &tf, 0., Some([4000., 4000., 4200., 4200.]));
        assert_eq!(partial.polygons.len(), 4);
        assert_eq!(partial.ring_lens.len(), 5);
        assert_eq!(partial.points[0], [4080., 4080.]);
        let draw = |ctx: &Ctx, clip| {
            let mut target = Target::new(512, 512);
            target.clip = clip;
            fill::draw(
                &mut target,
                layer,
                ctx,
                std::slice::from_ref(&tf),
                Pass::All,
                None,
                #[cfg(feature = "scene-capture")]
                None,
            );
            assert!(target.px.iter().any(|p| p[3] > 0));
            target.px
        };
        let clips = [[250, 250, 266, 266], [34, 34, 70, 70]];
        let cropped = clips.map(|clip| draw(&ctx, clip));
        assert!(buckets.borrow().is_empty());
        ctx.keep_buckets = true;
        for (clip, pixels) in clips.into_iter().zip(cropped) {
            assert_eq!(draw(&ctx, clip), pixels);
        }
        assert_eq!(buckets.borrow().len(), 1);
    }

    #[test]
    fn partial_mesh_reuse_requires_the_same_wrap_and_a_containing_clip() {
        use crate::render::{TileBuckets, bucket_inputs};
        let style = crate::style::Style::parse(serde_json::json!({
            "version": 8, "sources": {"s": {"type": "vector"}},
            "layers": [
                {"id": "f", "type": "fill", "source": "s", "source-layer": "p"},
                {"id": "g", "type": "fill", "source": "s", "source-layer": "p",
                 "paint": {"fill-translate": [1, 1]}}
            ]
        }));
        let inputs = bucket_inputs(&style.layers);
        let (f, g) = (&style.layers[0], &style.layers[1]);
        assert_eq!(f.bucket_id, g.bucket_id);
        let transform = Transform::new([0., 0.], 0., 0., 512., 512., 1.);
        let images = crate::sprite::ImageMap::default();
        let mut ctx = Ctx::new(&transform, &images).with_bucket_inputs(&inputs, false);
        ctx.keep_buckets = false;
        let feature = mvt::Feature {
            id: None,
            ty: GeomType::Polygon,
            properties: Default::default(),
            geometry: mvt::Geometry::from_paths(vec![
                vec![[100, 100], [200, 100], [200, 200], [100, 100]],
                vec![[7000, 7000], [7100, 7000], [7100, 7100], [7000, 7000]],
            ]),
        };
        let layer = mvt::Layer { name: "p".into(), extent: 8192, features: vec![feature] };
        let buckets = TileBuckets::default();
        let mut tf = TileFeatures { tile: dummy_tile(), layer: &layer, mask: &Mask::empty(), buckets: Some(&buckets) };
        let area = [0., 0., 500., 500.];
        let first = ctx.clipped_fill(f, &tf, area, true);
        assert_eq!(first.polygons.len(), 1);
        let shifted = ctx.clipped_fill(g, &tf, [-16., -16., 484., 484.], true);
        assert!(Rc::ptr_eq(&first, &shifted));
        let far = ctx.clipped_fill(g, &tf, [6900., 6900., 7200., 7200.], true);
        assert_eq!(far.points[0], [7000., 7000.]);
        tf.tile.wrap += 1;
        let wrapped = ctx.clipped_fill(f, &tf, [6900., 6900., 7200., 7200.], true);
        assert!(!Rc::ptr_eq(&far, &wrapped));
        assert!(buckets.borrow().is_empty());
        ctx.release_clipped_fills(f.bucket_id);
        assert_eq!(Rc::strong_count(&far), 1);
        assert_eq!(Rc::strong_count(&wrapped), 1);
    }

    #[test]
    fn shared_fill_clip_and_outline_storage_preserve_polygon_order() {
        let style = crate::style::Style::parse(serde_json::json!({
            "version": 8, "sources": {"s": {"type": "vector"}},
            "layers": [{"id": "f", "type": "fill", "source": "s", "source-layer": "buildings"}]
        }));
        let transform = Transform::new([0., 0.], 0., 0., 512., 512., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let features = (0..300)
            .map(|i| {
                // Three runs around x=256, then many isolated hits around x=128.
                let x = match i {
                    1 | 2 | 6 | 298 | 299 => 4096,
                    _ if i % 2 == 0 => 2048,
                    _ => 6144,
                };
                mvt::Feature {
                    id: None,
                    ty: GeomType::Polygon,
                    properties: crate::expression::Properties::Object(Default::default()),
                    geometry: mvt::Geometry::from_paths(vec![vec![
                        [x, 4096],
                        [x + 32, 4096],
                        [x + 32, 4128],
                        [x, 4128],
                        [x, 4096],
                    ]]),
                }
            })
            .collect();
        let layer = mvt::Layer { name: "buildings".into(), extent: 8192, features };
        let tf = TileFeatures { tile: dummy_tile(), layer: &layer, mask: &Mask::empty(), buckets: None };
        let bucket = Rc::new(FillBucket::new(&style.layers[0], &ctx, &tf, 0.));
        let mut out = Vec::new();
        let clipped = |x| fill_tile(&ctx, &tf, |_| bucket.clone(), [0.; 2], [x, 250, x + 16, 266], None, None);
        assert_eq!(clipped(250).clipped_groups(0, &mut out).unwrap(), &[(0, 1..3), (0, 6..7), (0, 298..300)]);
        let fragmented = clipped(120).clipped_groups(0, &mut out).unwrap();
        assert_eq!(fragmented.len(), 64);
        assert_eq!(fragmented[63], (0, 130..300));
        assert!(clipped(64).clipped_groups(0, &mut out).unwrap().is_empty());

        // A small clip spends no space. Even if only the last point is over
        // budget, the entire polygon must fall back to the scratch buffer.
        let full = fill_tile(&ctx, &tf, |_| bucket.clone(), [0.; 2], [0, 0, 512, 512], None, None);
        let mut positions = Vec::new();
        let budget = bucket.polygons[6].points.end - 1;
        let mut remaining = budget;
        assert_eq!(clipped(250).reserve_outline(&mut positions, &mut remaining), 0);
        assert_eq!(remaining, budget);
        assert_eq!(full.reserve_outline(&mut positions, &mut remaining), 6);
        assert_eq!(remaining, budget - bucket.polygons[5].points.end);
        assert_eq!(full.reserve_outline(&mut Vec::new(), &mut remaining), 0);
    }
}
