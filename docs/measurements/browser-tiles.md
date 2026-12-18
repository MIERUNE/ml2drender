# Browser demo tile size and margin

Measured on macOS arm64 with Node 26.13.0 and the WASM build of 8cf10a5.
The scene in `examples/browser/tests/tile-options.ts` has 400 GeoJSON circles,
including points on tile boundaries. It covers the world at zoom 1 in
1024 × 1024 CSS pixels at pixel ratio 1.

| Tile size | Margin | Pixels with different alpha from renderView | Median ms per grid |
| ---: | ---: | ---: | ---: |
| 256 | 64 | 0 | 4.73 |
| 256 | 8 | 0 | 4.31 |
| 256 | 0 | 1,546 | 2.52 |
| 512 | 8 | 0 | 2.51 |
| 512 | 0 | 1,546 | 1.20 |

To reproduce the pixel comparison, run `pnpm build:wasm` and
`node --test examples/browser/tests/tile-options.ts`. The test checks
every RGBA byte at the selected margin. For the sweep, use the same style
and reference view and repeat the nested tile loop for each row. Create a
fresh renderer per row with `cache: { ttlMs: Infinity }`. Set `margin` to
the table value and count unequal alpha bytes on the first pass. Then
time nine more sequential passes with `performance.now()`, omitting the
pixel checks, and take the median. The times exclude worker messaging,
network activity, GL JS drawing and startup.

The demo keeps an 8px margin for circles and the previous 64px for
heatmaps. Other styles use tiled placement without extra coverage.
The desktop grid uses 512px tiles. Coarse pointers keep 256px tiles
to limit per-tile allocations. Test dense symbol styles, projected
views and memory use on mobile hardware separately.
