---
type: Measurement
title: "Skipping offscreen Mercator lines"
status: stable
---

# Skipping offscreen Mercator lines

`draw_feature` already checks the screen vertices of some projected line strips against the padded clip rectangle. Mercator can use the same check after extrusion and translation. If all vertices lie beyond the same edge, every triangle lies beyond that edge too. This skips the remaining per-strip work and rasterization. The thin-line path is separate.

## Work skipped

On a 29-frame Americana replay, 299 of 405 calls reaching this check returned early. They contained 2,386 of 6,444 triangles (37.0%). These are counts for the tessellated line path only. The renderer still computes the screen vertices.

| Motion | Frames | Triangles reaching the check | Skipped |
| --- | ---: | ---: | ---: |
| Initial view and repeats | 5 | 10 | 10 |
| Subpixel pan | 8 | 86 | 86 |
| Pan | 8 | 1,228 | 228 |
| Zoom | 8 | 5,120 | 2,062 |

To repeat the count, sum `b.triangles().count()` immediately before the `outside_clip_padded` check in `draw_feature` and again inside its early return. Use the Americana style without DEM layers and OpenMapTiles at z14 (x 8801–8804, y 5374, max zoom 14). Start at `View::tile(14, 8801, 5374, 512)` with `tiled = false`, DPR 1. Render five times, then offset the center east of the original by 1 through 8 multiples of 0.375 pixels, then 1 through 8 multiples of 0.375 tiles. At the last center render z14.25 through z16 in steps of 0.25. The SHA-256 prefixes were `00d3c2602a5c` for the input style and `e61d4032885b`, `72dfc110999b`, `46bb33af4707`, `fcc4f25fcec2` for the tiles in order of increasing x.

Native and Wasm each matched their baseline RGBA bytes on all 29 frames and eight additional views at z14.4 (196 × 156 CSS pixels, bearings 0°, 12°, −65° and 180°, DPR 1 and 2). The DPR 2 check used the same 1× sprite sheet in both builds.

## Frame time and binary size

The production SIMD Wasm build grew by 13 bytes, from 4,557,310 to 4,557,323 bytes (1,685,545 to 1,685,558 bytes with `gzip -n -4`).

The table gives the median relative saving in main-thread CPU time for `renderView`. Positive values mean faster. Each column uses the median of per-frame paired savings in each process, then the median over three processes. A/A uses one process with the base module on both sides. At 120 frames each camera in a 60-frame trajectory runs in both orders.

| Scenario | 60 frames | A/A (60) | 120 frames | A/A (120) |
| --- | ---: | ---: | ---: | ---: |
| Bright still | 3.76% | −0.09% | 0.98% | −0.71% |
| Bright pan | 0.09% | 0.65% | 0.21% | 0.41% |
| Bright zoom | 0.77% | −1.40% | −0.09% | 1.03% |
| Bright rotate | 0.91% | −0.26% | −0.75% | −1.00% |
| Bright fresh | 0.22% | −1.39% | 0.37% | 0.47% |
| Bright switch | −0.22% | −0.03% | 0.20% | −0.56% |
| Bright revisit | 0.40% | −1.52% | −0.20% | −0.69% |
| Basic pan | 0.31% | 2.60% | 0.90% | 3.50% |

All 4,320 candidate frames matched the base byte for byte. At 120 frames, the paired savings ranged from −0.75% to 0.98%, within the range of the same-binary runs. We could not establish a consistent frame-time gain.

To reproduce, follow the [empty line buckets benchmark](empty-line-buckets.md#reproduce) with base `1387a0c` and this change. Pass `60` after `$scenarios` in each `frame-cost.mjs` invocation, including A/A. Repeat in a new directory with `120`. Both builds used the same TypeScript sources, Rust 1.100.1 and Node.js 26.13.0 on macOS arm64.
