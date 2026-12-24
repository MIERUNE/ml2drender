---
type: Measurement
title: "Tile edges in the browser demo"
status: stable
---

# Tile edges in the browser demo

Measured on 2026-12-19 with Node 26.13.0 and a local WASM build from ml2drender e8d935f (#84). Each number counts pixels where at least one RGBA byte differs between the tiled result and a single renderView. The tests use Web Mercator, center [0, 0], zoom 6, 1024 × 1024 CSS pixels, pixel ratio 1 and a fresh renderer per grid.

| Scene | Tile size | Margin 0 | Margin 8 | Margin 64 |
| --- | ---: | ---: | ---: | ---: |
| 40px line or round end | 256 and 512 | 0 | 0 | 0 |
| line-center, default GeoJSON buffer | 256 and 512 | 0 | 0 | 0 |
| line-center, GeoJSON buffer 0 | 256 and 512 | 581 | 0 | 0 |
| hillshade | 256 | 16,320 | 0 | 0 |
| hillshade | 512 | 8,176 | 0 | 0 |

The demo now uses the same 8px margin for hillshade and circles. A heatmap still takes priority with 64px. Run `pnpm build:wasm` followed by `node --test examples/browser/tests/hillshade.ts` to compare both grids with a padded view using the demo's selected margin. Each grid starts with a fresh renderer so cached tiles from the reference cannot hide missing neighbors.

## Reproduction

Build with `pnpm build:wasm`. Follow the RGBA comparison in `examples/browser/tests/tile-options.ts`. Set n = 1024 / tileSize, tile zoom = 5 + log2(n), and add 15.5 × n to both tile coordinates. Compare all n × n tiles in row order with the reference. Repeat with margin 0, 8 and 64. Use the following independent styles.

- GeoJSON LineString coordinates are in degrees. Divide each ordinate of the following pairs by 32. Test a 40px line with round caps from [-1, -40] to [-1, 40] and another from [-35, 1] to [-1, 1]. Test a line-center symbol on [-35, 0] to [31, 0] with text Boundary, size 20, text-allow-overlap true and Noto Sans Regular. Serve the 0-255.pbf glyph range from the local MapLibre GL JS integration assets. Repeat with source buffer 0. Use the same source buffer for the untiled reference and a reference margin of 0.
- For hillshade use default paint and a raster-dem source with tileSize 256 and Mapbox encoding. Generate a 256px RGB PNG per tile. For global raster coordinates X = 256 × tileX + column and Y = 256 × tileY + row, use h = 500 + Math.round(1200 × sin(X / 15) + 1800 × cos(Y / 13)). Encode (10000 + h) × 10 as an unsigned 24-bit RGB value, most significant byte first. Give the reference view 64px of margin so its own exterior also has neighboring elevations. Margin 1 also matched in this scene. With a zero-margin reference and zero-margin tiles, 12,252 and 4,092 pixels still differed on the 256 and 512 grids respectively.

These cases measure stitching only. A feature clipped in the source can also be missing from the reference. The hillshade minimum observed here does not establish a universal minimum across projections and scales.
