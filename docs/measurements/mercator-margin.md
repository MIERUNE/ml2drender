# Output-sized Mercator framebuffers

The renderer keeps the source and label placement margin. For Mercator
views without visible heatmaps it draws directly at the output size.
At DPR 2 and a 64 px margin the RGBA allocation falls from 2.25 to 1 MiB
for a 256 px tile and from 6.25 to 4 MiB for a 512 px tile. This also
avoids moving rows during cropping and converting unused pixels.

Each row compares the padded and output-sized builds for a 16-tile grid.
All 90 measured pairs matched byte for byte.

| Style | CSS px | CPU ms before / after | Savings | Peak WASM MiB before / after |
| --- | ---: | ---: | ---: | ---: |
| Bright | 256 | 66.81 / 65.00 | 3.1% | 11.9375 / 8.3125 |
| Bright | 512 | 84.05 / 79.46 | 6.0% | 21.5625 / 15.9375 |
| Basic | 256 | 35.80 / 33.48 | 6.1% | 10.1875 / 6.50 |
| Basic | 512 | 47.87 / 44.25 | 8.8% | 20.3125 / 14.6875 |
| Liberty | 256 | 18.88 / 17.17 | 9.0% | 7.375 / 6.6875 |
| Liberty | 512 | 30.04 / 26.40 | 14.8% | 13.4375 / 14.125 |

The framebuffer savings do not guarantee a smaller WASM peak. For Liberty
at 512 px the median grid memory fell from 13.4375 to 10.0625 MiB, but one
of 15 grids reached 14.125 MiB.

Additional pixel checks matched at z17 with 256 px tiles for all three
styles, and with Bright at z18 tile centers using renderView at zoom 17.23,
bearing 17 degrees, 255 by 221 CSS px, margin 31 and DPR 1, 1.25, 1.5, 2 and 3.

## Reproduction

Compare d3ebe1e with this change using the wasm profile on macOS arm64,
Node 26.13.0 and one worker thread. The baseline binary came from
2e3bf42, which has the same renderer and differs only in browser demo
startup and its measurement notes.

- Load the Bright and Basic v9 render fixtures. For Liberty, substitute
  the 110 layers of the OpenMapTiles-only Liberty snapshot (SHA-256
  `a24d5d36fd793818110111817591a74b5d58af89ece62dde39b26fa3213d1579`)
  into Bright, mapping openmaptiles to maplibre. This uses the Bright
  sprite and glyph assets. Replace text fields with Map Label in Noto Sans
  Regular and serve 1x sprites in place of the unavailable 2x assets.
- Use Berlin MVT fixtures with maxzoom 14. Set the grid origin to
  (8803, 5375) multiplied by 2^(z−14), then subtract two on both axes.
  Render a 4 by 4 XYZ grid at z18, DPR 2, margin 64 CSS px. Sort row-major
  tiles by squared distance to the grid center, keeping ties stable.
- Start each grid with a cloned WebAssembly module, a fresh renderer
  with zero TTL and style reuse, and the demo resourceLoader backed by
  asynchronous fixture reads with 60 seconds of public caching. Send
  separate messages in pairs and drain both replies before each next pair.
  Both variants fetched four MVT bodies per grid.
- Sum worker thread CPU time from the start of each pair until its last
  render returns. Compare every RGBA byte in the parent. Alternate build
  order and discard two warmup pairs before measuring 15 pairs per row.
  Report median times, median paired percentage savings and maximum WASM
  linear memory across grids. Memory includes allocator growth and excludes
  JS allocations. These measurements exclude network and browser display.
