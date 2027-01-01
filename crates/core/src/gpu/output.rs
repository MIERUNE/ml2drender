//! Which tile owns each pixel of a projected view.
use super::{Cover, RenderTile, Writer};
use crate::render::EXTENT;

/// Curved tile boundaries use the exact output-pixel ownership of the software backend.
pub(super) fn owners(out: &mut Writer, ctx: &crate::render::Ctx, tiles: &[RenderTile], w: usize, h: usize) -> Cover {
    let start = out.len();
    let stride = w.next_multiple_of(2);
    let offset = out.payload.len();
    out.payload.resize(offset + 2 * stride * h, 0);
    let bytes = &mut out.payload[offset..];
    if tiles.is_empty() {
        let warp = ctx.transform.warp().unwrap();
        let draw = |range: std::ops::Range<usize>| {
            for i in range {
                bytes[2 * (i / w * stride + i % w)] = 1;
            }
        };
        if warp.globeness() == 1. {
            warp.globe_coverage().iter().cloned().for_each(draw);
        } else {
            warp.for_each_covered_run(draw);
        }
        return Cover::Pixels { pixels: start };
    }
    let masks = ctx.masks(tiles, w, h);
    if let Some(map) = masks.first().and_then(|m| m.owners()) {
        for (row, ids) in bytes.chunks_exact_mut(2 * stride).zip(map.chunks_exact(w)) {
            for (dst, id) in row.as_chunks_mut::<2>().0.iter_mut().zip(ids) {
                *dst = (id.wrapping_add(1) as u16).to_le_bytes();
            }
        }
        return Cover::Pixels { pixels: start };
    }
    for (i, mask) in masks.iter().enumerate() {
        let owner = ((i + 1) as u16).to_le_bytes();
        let [l, t, r, b] = mask.bounding_clip([0, 0, w, h]);
        for y in t..b {
            let mut mark = |x: usize| {
                let offset = 2 * (y * stride + x);
                bytes[offset..offset + 2].copy_from_slice(&owner);
            };
            if let Some(range) = mask.clip_run(y, l, r) {
                range.for_each(mark);
            } else {
                for x in l..r {
                    if mask.get(x, y) {
                        mark(x);
                    }
                }
            }
        }
    }
    Cover::Pixels { pixels: start }
}

/// How far in pixels the straight pieces of an outline may be from the edge of a tile.
const FLAT: f64 = 1. / 16.;
/// An edge in more pieces than this is not a smooth curve, for example where the projection is cut.
const MAX_PIECES: usize = 64;

/// The same ownership as `owners`, from the outlines of the tiles instead of a number for every pixel. `None` where
/// outlines do not tell it: outside the projection, past the latitudes of Mercator, and on a tilted plane or terrain.
///
/// Every edge has the same number of pieces, so that neighbors share the points of their common edge.
pub(super) fn outlines(ctx: &crate::render::Ctx, tiles: &[RenderTile]) -> Option<Cover> {
    if tiles.is_empty() || !ctx.transform.warp()?.shows_plain_tiles() {
        return None;
    }
    let mut pieces = 1;
    while !tiles.iter().all(|tile| {
        let points = edge_points(ctx, tile, 2 * pieces);
        (0..points.len()).step_by(2).all(|i| {
            let [a, mid, b] = [0, 1, 2].map(|k| points[(i + k) % points.len()]);
            // Also false for a point that has no place.
            (0..2).all(|k| ((a[k] + b[k]) / 2. - mid[k]).abs() <= FLAT)
        })
    }) {
        pieces *= 2;
        if pieces > MAX_PIECES {
            return None;
        }
    }
    let mut order: Vec<usize> = (0..tiles.len()).collect();
    // One of a higher zoom owns the pixels that it shares with its parents.
    order.sort_by_key(|&i| tiles[i].canonical.z);
    let fans = order.into_iter().flat_map(|i| {
        let points = edge_points(ctx, &tiles[i], pieces);
        let middle = place(ctx, &tiles[i], [EXTENT / 2.; 2]);
        let next = (points[1..].iter().chain(&points[..1])).copied().collect::<Vec<_>>();
        (0..points.len()).step_by(2).map(move |k| (i + 1, [middle, points[k], points[k + 1], next[k + 1]]))
    });
    Some(Cover::Quads(fans.collect()))
}

fn place(ctx: &crate::render::Ctx, tile: &RenderTile, p: [f64; 2]) -> [f64; 2] {
    ctx.transform.world_to_screen(ctx.tile_to_world(tile)(p))
}

/// Points around a tile, clockwise from its first corner, with `pieces` on each edge.
fn edge_points(ctx: &crate::render::Ctx, tile: &RenderTile, pieces: usize) -> Vec<[f64; 2]> {
    let corners = [[0., 0.], [EXTENT, 0.], [EXTENT, EXTENT], [0., EXTENT]];
    (0..4 * pieces)
        .map(|i| {
            let [a, b]: [[f64; 2]; 2] = [corners[i / pieces], corners[(i / pieces + 1) % 4]];
            let t = (i % pieces) as f64 / pieces as f64;
            place(ctx, tile, [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t])
        })
        .collect()
}
