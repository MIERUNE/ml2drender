# Polygon scans for opaque fills

Compared with ml2drender 6f4ea91 on macOS arm64 (Apple M4 Pro) under a load
average of about 5.

A solid opaque fill drew each earcut triangle on its own. On the Berlin
fixture corner at z14.5 (768 × 768, `bright-v9.json` reduced to its background
and `building` layers) a frame drew 7,955 triangles in 61,534 row runs for
200,792 pixels: 27 pixels per triangle. Per-triangle setup dominated.

The bucket now keeps the outline of each polygon's triangles: the directed
edges left once triangles turned the same way cancel the edges they share.
Drawing scans that outline row by row with the edge test the triangles use
(`edge_cut`, same base point and products) and fills where more left edges than
right ones lie to the left. A shared edge gives its two triangles exactly
negated values, so leaving it out changes nothing.

A triangle also tests the lines of its edges beyond their ends. Through
rounding this can matter for a pixel center next to a corner. A polygon with a
corner within 1e-6 px of a center, but not on it, is drawn as triangles, as are
polygons with a zero-area triangle, non-integer tile coordinates or screen
coordinates of 2^20 px or more. Translucent fills, patterns and projected views
keep the triangle path.

## Output

- `polygon_scan_matches_its_triangles` compares the scan with the union of the
  triangles' runs for 6,000 random polygons: self-intersecting rings, holes,
  collinear points, corners on pixel centers, rotated and mirrored transforms.
  A one-off run of 3,000,000 cases also matched (2.8 million scanned, 100,321
  drawn as triangles).
- `pnpm test:render`: `results.json`, which holds a hash of each compared
  image, is byte-identical for its 1,851 entries. 1,113 pass and 30 fail before
  and after.
- WASM: the render-test styles drawn by both builds match in all 2,970 images
  (1,294 standard, 800 hillshade and 876 raster variants).
- Every frame of the sequences below has the same RGBA in both builds.

## Time

Mean milliseconds per frame on one reused renderer. The camera moves between
the two zooms and back over 240 frames while panning 0.0008 degrees east, after
60 warm-up frames. Native columns list two runs of 360 frames (the first row:
480 frames after 240). WASM columns are
CPU time (`process.cpuUsage`) over 300 frames on Node 26.13.0, drawing each
frame with both builds in alternating order.

| Sequence | Native before | Native after | WASM before | WASM after |
| --- | ---: | ---: | ---: | ---: |
| Bright z14.5 ⇄ 16.5 | 4.78 / 5.00 | 4.16 / 4.36 | 5.02 | 4.37 |
| Bright z14.5 ⇄ 14.95 | 5.09 / 5.40 | 4.58 / 4.95 | 5.87 | 5.02 |
| Bright z16.05 ⇄ 16.5 | 3.33 / 3.59 | 2.78 / 2.76 | 3.89 | 3.28 |
| Bright, bearing 0 ⇄ 40° | 4.67 / 4.47 | 3.98 / 4.34 | 5.14 | 4.49 |
| Basic z14.5 ⇄ 16.5 | 1.50 / 1.50 | 1.08 / 1.06 | 2.19 | 1.54 |
| Bright `building` only, z14.5 ⇄ 14.95 | 2.19 / 2.19 | 1.71 / 1.62 | | |

## Cost

- WASM: 3,558,720 → 3,578,366 bytes (gzip -9: 1,286,402 → 1,293,928, +7,526).
- Each outline edge takes two `u32` in the fill bucket. The increase in peak
  memory has not been measured.

## Reproduction

Use `fixtures/render/assets` with `styles/bright-v9.json` or `basic-v9.json`,
replacing the `maplibre` source by
`{"type":"vector","tiles":["local://tiles/{z}-{x}-{y}.mvt"],"maxzoom":14}`.
Center the view on the north-west corner of tile 14/8803/5375 at 768 × 768,
pixel ratio 1, no margin. For frame `i`, let `t = 1 - |2 (i mod 240) / 240 - 1|`
and draw at zoom `z0 + (z1 - z0) t`, longitude plus `0.0008 t` and bearing
`40 t` where stated. Native runs call `set_view`, serve `needs` from disk and
call `render_frame` with a time advancing 16.67 ms per frame for a 180 ms fade.
WASM runs call `renderView` on a `MapRenderer` with `cache: {ttlMs: Infinity}`.
