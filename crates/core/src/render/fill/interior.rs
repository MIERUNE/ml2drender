//! Draws the interiors of fills.

use super::paint::{FeatureFill, FillPaint};
use super::tile::{EdgeCache, FillShape, FillTile, edge_triangles};
use super::{FillScratch, extend_screen, update_vary};
#[cfg(simd)]
use crate::render::x4;
use crate::render::{BENT_MIN, Ctx, EXTENT, Mask, Rgba, Target, bent, outside_clip, pattern, raster};
use crate::reproject::Warp;
use std::cell::RefMut;

/// The parts of a bucket that drawing completes.
pub(super) struct BucketCaches<'a> {
    pub(super) outline: RefMut<'a, Vec<[u32; 2]>>,
    pub(super) triangles: RefMut<'a, Vec<u32>>,
    /// Projected outputs only.
    pub(super) edges: Option<RefMut<'a, EdgeCache>>,
    /// `fill-translate` in the world (= 1), for `edges`.
    pub(super) tr_key: [u64; 2],
}

/// Draws one feature's interior in a tile.
pub(super) struct FillPainter<'p, 'a> {
    pub(super) target: &'p mut Target,
    /// The opaque interiors that hide their own outline.
    pub(super) covered: &'p mut raster::BitSet,
    pub(super) mask: &'p Mask,
    pub(super) clip: [usize; 4],
    pub(super) rect: Option<[usize; 4]>,
    pub(super) fill: FeatureFill<'a>,
    /// The pixel that replaces what is below. A zoom- or feature-dependent color can also be opaque,
    /// but must not write the opaque pass's depth.
    pub(super) opaque: Option<[u8; 4]>,
    pub(super) constant_opaque: bool,
    pub(super) is_projected: bool,
    /// The camera of a tilted flat map, for the perspective of patterns.
    pub(super) plane: Option<crate::query::Plane>,
    pub(super) index: Option<&'p mut crate::FeatureIndex>,
    #[cfg(feature = "scene-capture")]
    pub(super) scene: Option<&'p mut crate::Scene>,
    #[cfg(feature = "scene-capture")]
    pub(super) layer_index: usize,
}

/// The place in a pattern from what is interpolated with perspective: both multiplied by how near it is, and that.
#[inline]
fn divided([x, y, near]: &[f32; 3]) -> [f32; 2] {
    [x / near, y / near]
}

impl FillPainter<'_, '_> {
    #[inline]
    fn triangle(&mut self, p: [[f64; 2]; 3], v: [[f32; 2]; 3]) {
        #[cfg(feature = "scene-capture")]
        if let Some(scene) = self.scene.as_deref_mut()
            && self.is_projected
            && let FillPaint::Color(c) = self.fill.paint
        {
            scene.push_fill_triangle(crate::scene::rgba8(c), p, self.rect.unwrap_or(self.target.clip));
        }
        if let Some(index) = self.index.as_deref_mut()
            && self.is_projected
        {
            index.fill_triangle(p);
        }
        if !self.fill.draws_interior {
            return;
        }
        #[cfg(feature = "render-tests")]
        if self.target.counting_fragments() {
            self.target.count_triangle(self.mask, p);
            return;
        }
        if let Some(px) = self.opaque {
            let Some(setup) = raster::Setup::new(self.clip, p) else { return };
            setup.runs(|y, x0, x1| {
                fill_opaque_run(self.target, self.covered, self.rect, self.mask, self.constant_opaque, px, y, x0, x1);
            });
            return;
        }
        if let FillPaint::Color(c) = self.fill.paint {
            let mut solid = |_: &[f32; 0]| Some(c);
            cfg_select! {
                simd => {
                    let c4 = x4::Constant::new(c);
                    x4::triangle(self.target, Some(self.mask), p, [[]; 3], &mut solid, &mut |_, _| c4.shade());
                }
                _ => raster::triangle(self.target, Some(self.mask), p, [[]; 3], &mut solid),
            }
            return;
        }
        let perspective = self.plane.and_then(|plane| {
            let near = p.map(|p| plane.scale(p) as f32);
            // Past the horizon a corner has no place on the ground.
            near.iter()
                .all(|near| *near > 0.)
                .then(|| std::array::from_fn(|i| [v[i][0] * near[i], v[i][1] * near[i], near[i]]))
        });
        if let FillPaint::Pattern { img, opacity, .. } = self.fill.paint
            && !img.sdf
        {
            let sampler = pattern::FillSampler::new(img, opacity);
            if let Some(v) = perspective {
                let mut shade = |v: &[f32; 3]| Some(sampler.shade(divided(v)));
                cfg_select! {
                    simd => {
                        use crate::render::v128::f32x4_div;
                        let simd = pattern::SimdFillSampler::new(&sampler);
                        x4::triangle(self.target, Some(self.mask), p, v, &mut shade, &mut |[x, y, near], k| {
                            simd.shade4(&[f32x4_div(*x, *near), f32x4_div(*y, *near)], k)
                        });
                    }
                    _ => raster::triangle(self.target, Some(self.mask), p, v, &mut shade),
                }
                return;
            }
            let mut shade = |v: &[f32; 2]| Some(sampler.shade(*v));
            cfg_select! {
                simd => {
                    let simd = pattern::SimdFillSampler::new(&sampler);
                    x4::triangle(self.target, Some(self.mask), p, v, &mut shade, &mut |v, k| simd.shade4(v, k));
                }
                _ => raster::triangle(self.target, Some(self.mask), p, v, &mut shade),
            }
            return;
        }
        let g = raster::varying_gradients(p, v);
        let paint = self.fill.paint;
        if let Some(v) = perspective {
            raster::triangle(self.target, Some(self.mask), p, v, &mut |v| Some(paint.shade(divided(v), &g)));
            return;
        }
        raster::triangle(self.target, Some(self.mask), p, v, &mut |v: &[f32; 2]| Some(paint.shade(*v, &g)));
    }

    /// Record a polygon for queries and scene capture. Projected fills are recorded as they are drawn.
    fn capture(&mut self, screen: &[[f64; 2]], ring_lens: &[usize]) {
        #[cfg(feature = "scene-capture")]
        if let Some(scene) = self.scene.as_deref_mut() {
            match self.fill.paint {
                FillPaint::Pattern { .. } if self.fill.visible => scene.require_raster(self.layer_index),
                FillPaint::Color(c) if !self.is_projected => {
                    let outline = self.fill.outline_color.map(crate::scene::rgba8);
                    let clip = self.rect.unwrap_or(self.target.clip);
                    scene.push_fill(crate::scene::rgba8(c), outline, screen, ring_lens, clip);
                }
                _ => {}
            }
        }
        if let Some(index) = self.index.as_deref_mut()
            && !self.is_projected
        {
            index.fill_rings(screen, ring_lens);
        }
    }

    /// Fill a non-SDF pattern boundary row by row over the whole polygon using the tile's affine
    /// pattern plane, avoiding triangulation on convex polygons and using 4-wide SIMD on Wasm.
    fn scan_pattern<F: Fn([f64; 2]) -> [f64; 2]>(
        &mut self,
        scan: &mut raster::Scan,
        screen: &[[f64; 2]],
        boundary: &[[u32; 2]],
        tile: &FillTile<F>,
        img: &crate::sprite::StyleImage,
        opacity: f32,
    ) -> bool {
        let Some(tp) = tile.pattern.as_ref() else { return false };
        let size = pattern::display_size(img);
        let (p0, v0, gx, gy) = if let Some((v0, gx, gy)) = tp.screen_plane(size) {
            ([0.0, 0.0], v0, gx, gy)
        } else {
            let p0 = tile.to_screen([0.0, 0.0]);
            let p1 = tile.to_screen([EXTENT, 0.0]);
            let p2 = tile.to_screen([0.0, EXTENT]);
            let e1 = [p1[0] - p0[0], p1[1] - p0[1]];
            let e2 = [p2[0] - p0[0], p2[1] - p0[1]];
            let det = e1[0] * e2[1] - e1[1] * e2[0];
            if det == 0.0 || !det.is_finite() {
                return false;
            }
            let v0 = tp.pattern_pos(size, [0.0, 0.0]);
            let v1 = tp.pattern_pos(size, [EXTENT, 0.0]);
            let v2 = tp.pattern_pos(size, [0.0, EXTENT]);
            let gx: [f64; 2] =
                std::array::from_fn(|k| ((v1[k] - v0[k]) as f64 * e2[1] - (v2[k] - v0[k]) as f64 * e1[1]) / det);
            let gy: [f64; 2] =
                std::array::from_fn(|k| ((v2[k] - v0[k]) as f64 * e1[0] - (v1[k] - v0[k]) as f64 * e2[0]) / det);
            (p0, [v0[0] as f64, v0[1] as f64], gx, gy)
        };
        if !gx.into_iter().chain(gy).all(f64::is_finite) {
            return false;
        }
        let sampler = pattern::FillSampler::new(img, opacity);
        #[cfg(simd)]
        let (simd, k) = (pattern::SimdFillSampler::new(&sampler), x4::K::new());
        let mask = self.rect.is_none().then_some(self.mask);
        let scanned = scan.runs(self.clip, screen, boundary, |y, x0, x1, count| {
            let dy = y as f64 + 0.5 - p0[1];
            let row_v = [v0[0] + gy[0] * dy, v0[1] + gy[1] * dy];
            sampler.draw_run(
                self.target,
                mask,
                y,
                x0..x1,
                row_v,
                gx,
                p0[0],
                count,
                #[cfg(simd)]
                &simd,
                #[cfg(simd)]
                &k,
            );
        });
        if let Some(index) = self.index.as_deref_mut()
            && scanned
            && self.is_projected
        {
            index.fill_boundary(screen, boundary);
        }
        scanned
    }

    /// Fill a boundary row by row over the whole polygon instead of triangle by triangle. Returns
    /// whether it could.
    fn scan(&mut self, scan: &mut raster::Scan, screen: &[[f64; 2]], boundary: &[[u32; 2]], c: Rgba) -> bool {
        let scanned = if let Some(px) = self.opaque
            && self.rect.is_some()
            && !self.target.cull
            && self.covered.is_empty()
            && (!self.constant_opaque || (self.target.occ.is_empty() && self.target.opaque.is_empty()))
        {
            let w = self.target.w;
            let dst = &mut self.target.px;
            scan.runs(self.clip, screen, boundary, |y, x0, x1, _| {
                raster::fill_solid(&mut dst[y * w + x0..y * w + x1], px);
            })
        } else {
            scan.runs(self.clip, screen, boundary, |y, x0, x1, count| {
                if let Some(px) = self.opaque {
                    fill_opaque_run(
                        self.target,
                        self.covered,
                        self.rect,
                        self.mask,
                        self.constant_opaque,
                        px,
                        y,
                        x0,
                        x1,
                    );
                } else {
                    self.target.blend_run(self.rect.is_none().then_some(self.mask), y, x0..x1, c, count);
                }
            })
        };
        if let Some(index) = self.index.as_deref_mut()
            && scanned
            && self.is_projected
        {
            index.fill_boundary(screen, boundary);
        }
        scanned
    }
}

/// Draw the interior of polygon `i`. `projected` collects the screen positions of the rings for the
/// outline, which visits the same rings in fill order. Edge polygons are retriangulated on screen
/// and cannot share those vertices.
#[expect(clippy::too_many_arguments)]
pub(super) fn draw_polygon<F: Fn([f64; 2]) -> [f64; 2]>(
    painter: &mut FillPainter,
    ctx: &Ctx,
    tile: &FillTile<F>,
    caches: &mut BucketCaches,
    i: usize,
    projected: Option<&mut Vec<[f64; 2]>>,
    screen: &mut Vec<[f64; 2]>,
    scratch: &mut FillScratch,
) {
    let clip = tile.clip;
    let Some(shape) = tile.shape(i, clip) else { return };
    let FillShape { polygon, points, ring_lens, smooth, edge } = shape;
    let color = match painter.fill.paint {
        FillPaint::Color(c) => Some(c),
        FillPaint::Pattern { .. } => None,
    };
    let globe_outline = if tile.projection.pure_globe_untranslated && polygon.ring_outline && color.is_some() {
        polygon.outline.get()
    } else {
        None
    };
    // Boundary scanning and antialias outlines need only ring vertices.
    let ring_count = ring_lens.iter().sum::<usize>();
    let undivided = polygon.ring_outline && polygon.triangles.get().is_none();
    let mut spare = None;
    let (active_screen, edge_tris): (&[[f64; 2]], Option<&[u32]>) =
        match caches.edges.as_mut().zip(ctx.transform.warp()).filter(|_| edge) {
            Some((edges, warp)) => {
                let key = (i, tile.tf.tile.wrap, caches.tr_key);
                let (points, triangles) = edges.mesh(key, &mut spare, || {
                    edge_triangles(
                        ctx,
                        &tile.to_world,
                        tile.tf,
                        warp,
                        points,
                        ring_lens,
                        scratch.earcut.get_or_insert_with(earcut::Earcut::new),
                        &mut scratch.earcut_holes,
                        &mut scratch.earcut_indices,
                    )
                });
                (points, Some(triangles))
            }
            None => match projected.filter(|_| painter.fill.visible) {
                // When a polygon has no subdivision vertices (all Mercator fills and flat
                // projected fills), project directly into the outline cache with no copy.
                Some(positions) if !painter.is_projected || (globe_outline.is_none() && points.len() == ring_count) => {
                    let start = positions.len();
                    tile.project_append(&shape, points.len(), positions);
                    (&positions[start..], None)
                }
                cache => {
                    tile.project(&shape, if globe_outline.is_some() { ring_count } else { points.len() }, screen);
                    if let Some(positions) = cache {
                        positions.extend_from_slice(&screen[..ring_count]);
                    }
                    (screen, None)
                }
            },
        };
    if (!painter.is_projected || smooth || shape.rings()) && outside_clip(active_screen, clip) {
        return;
    }
    painter.capture(active_screen, ring_lens);
    if !painter.fill.draws_interior && !painter.is_projected {
        return;
    }
    let scanned = if painter.fill.draws_interior && !painter.target.counting_fragments() {
        match painter.fill.paint {
            FillPaint::Color(c) => {
                let boundary = if let Some(outline) = globe_outline {
                    Some(outline.edges(&caches.outline))
                } else if shape.rings() {
                    polygon.outline.get().map(|outline| outline.edges(&caches.outline))
                } else if !painter.is_projected || smooth {
                    polygon.boundary_lazy(
                        points,
                        ring_lens,
                        &mut caches.outline,
                        &mut caches.triangles,
                        &mut scratch.earcut,
                        &mut scratch.earcut_holes,
                        &mut scratch.earcut_indices,
                        &mut scratch.outline_edges,
                        &mut scratch.rings,
                    )
                } else {
                    None
                };
                boundary.is_some_and(|boundary| painter.scan(&mut scratch.scan, active_screen, boundary, c))
            }
            FillPaint::Pattern { img, opacity, .. }
                if !img.sdf
                    && (!painter.is_projected
                        || (smooth && tile.pattern.as_ref().is_some_and(pattern::TilePattern::is_screen_affine))) =>
            {
                let boundary = polygon.boundary_lazy(
                    points,
                    ring_lens,
                    &mut caches.outline,
                    &mut caches.triangles,
                    &mut scratch.earcut,
                    &mut scratch.earcut_holes,
                    &mut scratch.earcut_indices,
                    &mut scratch.outline_edges,
                    &mut scratch.rings,
                );
                boundary.is_some_and(|boundary| {
                    painter.scan_pattern(&mut scratch.scan, active_screen, boundary, tile, img, opacity)
                })
            }
            FillPaint::Pattern { .. } => false,
        }
    } else {
        false
    };
    if scanned {
        if !painter.is_projected {
            return;
        }
        // A successful boundary scan skips `triangle`, where projected
        // fills are normally captured. Only the ring vertices are needed.
        #[cfg(feature = "scene-capture")]
        if let Some(scene) = painter.scene.as_deref_mut()
            && let Some(c) = color
        {
            let clip = painter.rect.unwrap_or(clip);
            scene.push_fill(crate::scene::rgba8(c), None, &active_screen[..ring_count], ring_lens, clip);
        }
    } else if undivided {
        // Rare: another layer's pattern, or a corner next to a pixel center.
        let key = (i, tile.tf.tile.wrap, caches.tr_key);
        let (screen, triangles) = caches.edges.as_mut().unwrap().mesh(key, &mut spare, || {
            edge_triangles(
                ctx,
                &tile.to_world,
                tile.tf,
                ctx.transform.warp().unwrap(),
                points,
                ring_lens,
                scratch.earcut.get_or_insert_with(earcut::Earcut::new),
                &mut scratch.earcut_holes,
                &mut scratch.earcut_indices,
            )
        });
        let size = painter.fill.paint.pattern_size();
        update_vary(&mut scratch.vary, tile.pattern.as_ref(), size, screen, screen);
        let shape = FillShape { edge: true, ..shape };
        draw_triangles(
            painter.is_projected,
            size.is_some(),
            tile,
            &shape,
            screen,
            Some(triangles),
            &mut caches.triangles,
            scratch,
            |p, v| painter.triangle(p, v),
        );
    } else {
        let active_screen = if globe_outline.is_some() {
            extend_screen(screen, ctx.transform, &points[ring_count..], &tile.to_world, |p| tile.to_screen(p));
            screen
        } else {
            active_screen
        };
        // Patterns of a projected output take the screen position only.
        let varying = if edge { active_screen } else { points };
        let size = painter.fill.paint.pattern_size();
        update_vary(&mut scratch.vary, tile.pattern.as_ref(), size, varying, active_screen);
        draw_triangles(
            painter.is_projected,
            size.is_some(),
            tile,
            &shape,
            active_screen,
            edge_tris,
            &mut caches.triangles,
            scratch,
            |p, v| painter.triangle(p, v),
        );
    }
    if let Some(warp) = ctx.transform.warp().filter(|w| w.is_globe()) {
        draw_globe_poles(painter.fill.paint.pattern_size(), warp, tile, &shape, &caches.triangles, scratch, |p, v| {
            painter.triangle(p, v)
        });
    }
}

#[inline]
#[expect(clippy::too_many_arguments)]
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

/// Draw an interior triangle by triangle.
#[expect(clippy::too_many_arguments)]
pub(super) fn draw_triangles<F: Fn([f64; 2]) -> [f64; 2]>(
    is_projected: bool,
    patterned: bool,
    tile: &FillTile<F>,
    shape: &FillShape,
    active_screen: &[[f64; 2]],
    edge_tris: Option<&[u32]>,
    triangles_buf: &mut Vec<u32>,
    scratch: &mut FillScratch,
    mut triangle: impl FnMut([[f64; 2]; 3], [[f32; 2]; 3]),
) {
    let FillShape { polygon, points, ring_lens, smooth, edge } = *shape;
    let (rings, projection) = (shape.rings(), &tile.projection);
    let to_screen = |p| tile.to_screen(p);
    // The rings' own triangles serve every camera of the CRS.
    let ring_crs: Vec<[f64; 2]> = if rings && polygon.triangles.get().is_none() {
        tile.bucket.polygon_crs(polygon, points.len()).collect()
    } else {
        Vec::new()
    };
    let triangles: &[u32] = match edge_tris {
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
    let check_bent =
        is_projected && !edge && !rings && !smooth && (!projection.pure_globe_untranslated || clip_z0.is_some());
    if check_bent {
        scratch.checked.reset(triangles.len());
    }
    for t in triangles.as_chunks::<3>().0 {
        let [t0, t1, t2] = [t[0] as usize, t[1] as usize, t[2] as usize];
        let p = [active_screen[t0], active_screen[t1], active_screen[t2]];
        let v = if patterned { [scratch.vary[t0], scratch.vary[t1], scratch.vary[t2]] } else { [[0.; 2]; 3] };
        // Projections keep orientation and bend edges gently, except across a
        // singularity (e.g. near the antipode of an azimuthal projection, which spreads
        // a triangle's corners around the rim): its chord triangle would cover the map.
        if check_bent {
            let tri = [points[t0], points[t1], points[t2]];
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
                        triangle(cp, [clipped[0].1, clipped[k].1, clipped[k + 1].1]);
                    }
                }
                continue;
            }
            let idx = [t0, t1, t2];
            if (0..3).any(|i| {
                scratch.checked.test(idx[i], idx[(i + 1) % 3], || {
                    bent(to_screen, tri[i], tri[(i + 1) % 3], p[i], p[(i + 1) % 3], BENT_MIN)
                })
            }) {
                continue;
            }
        }
        triangle(p, v);
    }
}

/// On a globe, extend fill polygons bordering Mercator's north/south edge to the pole
/// (mirroring MapLibre GL JS's `Subdivider::_fillPoles`).
pub(super) fn draw_globe_poles<F: Fn([f64; 2]) -> [f64; 2]>(
    pattern_size: Option<[f32; 2]>,
    warp: &Warp,
    tile: &FillTile<F>,
    shape: &FillShape,
    triangles_buf: &[u32],
    scratch: &mut FillScratch,
    mut triangle: impl FnMut([[f64; 2]; 3], [[f32; 2]; 3]),
) {
    let (FillShape { polygon, points, .. }, canonical) = (*shape, tile.tf.tile.canonical);
    let north = canonical.y == 0 && f64::from(polygon.bounds[1]) <= 0.0 && warp.has_pole(1.0);
    let south =
        canonical.y == (1u32 << canonical.z) - 1 && f64::from(polygon.bounds[3]) >= EXTENT && warp.has_pole(-1.0);
    if !north && !south {
        return;
    }
    let pattern = tile.pattern.as_ref().zip(pattern_size);
    let tile_tris = &triangles_buf[polygon.triangles.get().cloned().unwrap_or(0..0)];
    // Only edges on the outline of the part beyond the tile edge: an inner edge is shared
    // by two triangles, and the triangles to the pole from both cover the same pixels
    // that the outline's cover (GL JS clips to the tile and extends only its edge).
    scratch.pole_edges.clear();
    for t in tile_tris.as_chunks::<3>().0 {
        for i in 0..3 {
            let (ia, ib) = (t[i] as usize, t[(i + 1) % 3] as usize);
            let (a, b) = (points[ia], points[ib]);
            if north && a[1] <= 0.0 && b[1] <= 0.0 {
                scratch.pole_edges.push((ia, ib, true));
            }
            if south && a[1] >= EXTENT && b[1] >= EXTENT {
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
            let (a, b) = (points[ia], points[ib]);
            super::cap::triangles(
                warp,
                [a, b].map(|p| tile.to_mercator(p)),
                if is_north { 1.0 } else { -1.0 },
                |corners| {
                    let v = match pattern {
                        Some((tp, size)) => corners.map(|(p, along)| {
                            let at = std::array::from_fn(|k| a[k] + (b[k] - a[k]) * along);
                            tp.pos(size, at, p)
                        }),
                        None => [[0.0; 2]; 3],
                    };
                    triangle(corners.map(|(p, _)| p), v);
                },
            );
        }
        i = j;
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
