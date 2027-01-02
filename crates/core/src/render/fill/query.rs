//! Build deferred polygon hits and test coverage in output pixels.
use super::*;
use crate::query::{Bounds, Point, crosses};

type Edge = [Point; 2];

pub(in crate::render) fn query(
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
        let bucket = fill_geometry_of(subset, layer, ctx, tf, 0.0, false);
        if bucket.groups.is_empty() {
            continue;
        }
        index.begin_tile(tf.mask);
        let projected = ctx.transform.is_projected() && globe.is_none();
        #[cfg(feature = "gpu-prototype")]
        if projected
            && subset.is_none()
            && !(ctx.transform.warp().is_some_and(|w| w.shows_plain_tiles()) && ctx.bend(&tf.tile, false).is_some())
        {
            super::gpu::query_triangles(&bucket, layer, ctx, tf, clip, index);
            continue;
        }
        let (y, last) = (tf.tile.canonical.y, (1u32 << tf.tile.canonical.z) - 1);
        type Beyond = fn(f64) -> bool;
        let poles: [(bool, f64, Beyond); 2] = [(y == 0, 1.0, |y| y <= 0.), (y == last, -1.0, |y| y >= EXTENT)];
        let poles = poles.map(|(at_edge, side, beyond)| {
            let warp = globe.filter(|warp| at_edge && warp.has_pole(side))?;
            Some((warp, side, beyond))
        });
        let tr = ctx.translate(layer, "fill", &tf.tile);
        let world = ctx.tile_to_world(&tf.tile);
        let to_world = move |p| {
            let w = world(p);
            [w[0] + tr[0], w[1] + tr[1]]
        };
        let to_screen = |p: [f64; 2]| ctx.transform.world_to_screen(to_world(p));
        // Only of a flat map is the view a parallelogram in the tile.
        let flat = TileClipInv::new(&to_screen, clip).filter(|_| globe.is_none() && !projected);
        let tile_clip = flat.and_then(|inv| inv.padded(PAD_PX));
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
                for &(warp, side, beyond) in poles.iter().flatten() {
                    let mut start = 0;
                    for &len in ring_lens {
                        for i in start..(start + len).saturating_sub(1) {
                            let edge = [points[i], points[i + 1]];
                            if edge[0] != edge[1] && edge.iter().all(|p| beyond(p[1])) {
                                let world = edge.map(|p| to_world(p).map(|v| v / ctx.transform.world_size));
                                cap::triangles(warp, world, side, |corners| {
                                    index.fill_triangle(corners.map(|(p, _)| p));
                                });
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
                    let grid = crate::render::globe::Grid::at(&tf.tile, warp.globeness());
                    let mut buffers = Default::default();
                    for t in triangles.as_chunks::<3>().0 {
                        crate::render::globe::show_triangle(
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

// Crossings use a half-open ray so that a shared vertex is counted only once.
// Applying the same parity test to all rings subtracts holes.
fn contains(edges: &[Edge], [x, y]: Point) -> bool {
    let mut inside = false;
    for &[a, b] in edges {
        if (a[1] > y) == (b[1] > y) {
            continue;
        }
        // Start from the end nearer to the point, whichever way the edge goes. Two triangles that share an edge then
        // agree about the point, even if an end close to the horizon is so far off the screen that rounding shows.
        let distance = |p: Point| (p[1] - y).abs();
        let swap = distance(b) < distance(a) || distance(b) == distance(a) && b[1] < a[1];
        let ([ax, ay], [bx, by]) = if swap { (b, a) } else { (a, b) };
        if x < ax + (y - ay) * (bx - ax) / (by - ay) {
            inside = !inside;
        }
    }
    inside
}

pub(crate) fn intersects(edges: &[Edge], [l, t, r, b]: Bounds) -> bool {
    if l == r && t == b {
        return contains(edges, [l, t]);
    }
    let corners = [[l, t], [r, t], [r, b], [l, b]];
    // A box can enclose a polygon, lie inside it, or cross it with no
    // vertices of either shape in the other.
    edges.iter().any(|&[[x, y], _]| l <= x && x < r && t <= y && y < b)
        || corners.iter().any(|&p| contains(edges, p))
        || corners
            .iter()
            .zip(corners.iter().cycle().skip(1))
            .any(|(&p, &q)| edges.iter().any(|&[a, b]| crosses(p, q, a, b)))
}
