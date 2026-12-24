---
type: Measurement
title: "Browser demo tile size and margin"
status: stable
---

# Browser demo tile size and margin

Measured on macOS arm64 with Node 26.13.0 and the WASM build of 8cf10a5. The scene in `examples/browser/tests/tile-options.ts` has 400 GeoJSON circles, including points on tile boundaries. It covers the world at zoom 1 in 1024 × 1024 CSS pixels at pixel ratio 1.

| Tile size | Margin | Pixels with different alpha from renderView | Median ms per grid |
| ---: | ---: | ---: | ---: |
| 256 | 64 | 0 | 4.73 |
| 256 | 8 | 0 | 4.31 |
| 256 | 0 | 1,546 | 2.52 |
| 512 | 8 | 0 | 2.51 |
| 512 | 0 | 1,546 | 1.20 |

To reproduce the pixel comparison, run `pnpm build:wasm` and `node --test examples/browser/tests/tile-options.ts`. The test checks every RGBA byte at the selected margin. For the sweep, use the same style and reference view and repeat the nested tile loop for each row. Create a fresh renderer per row with `cache: { ttlMs: Infinity }`. Set `margin` to the table value and count unequal alpha bytes on the first pass. Then time nine more sequential passes with `performance.now()`, omitting the pixel checks, and take the median. The times exclude worker messaging, network activity, GL JS drawing and startup.

The demo keeps the original 64px margin for styles with symbols or heatmaps. Circles and hillshade otherwise get 8px. Other styles use no margin. The circle timings above do not predict the cost of rendering symbols.

## Point labels across tile boundaries

The same test command renders a point label anchored just east of the seam between tiles 5/15/15 and 5/16/15. The MVT fixture supplies the point only in the eastern source tile. The GeoJSON fixture sets the source buffer to zero. Both use a synthetic glyph and no network.

With zero margin the western tile was empty in all eight combinations of source type, grid size (256 and 512 CSS pixels) and pixel ratio (1 and 2). With 64px both sides contain label pixels and match the RGBA output with 96px of coverage. For the zero-margin comparison, set the symbol margin to zero and run the point label test for each combination.

Source buffers cannot be assumed to cover every label. The demo cannot inspect provider buffers, and even a buffered tile can omit a distant anchor. The 64px margin restores the earlier coverage at the cost of drawing more pixels. Wider symbols can still extend beyond it.

The desktop grid uses 512px tiles. Coarse pointers keep 256px tiles to limit per-tile allocations. Test dense symbol styles, projected views and memory use on mobile hardware separately.
