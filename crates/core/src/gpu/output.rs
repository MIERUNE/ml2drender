//! Exact output-pixel tile ownership in a projected view.
use super::{Cover, RenderTile, Writer};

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
