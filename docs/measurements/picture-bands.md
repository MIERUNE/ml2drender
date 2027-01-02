---
type: Measurement
title: Large pictures drawn in bands of rows
status: stable
---

# Large pictures drawn in bands of rows

`renderEncoded` draws a picture of more than 2 million pixels in bands of 1 million pixels and hands each to a PNG or lossy WebP encoder that takes rows. The whole picture is never in Wasm memory. A 2048 px map at a pixel ratio of 2, which did not fit in the default 128 MiB before, now does, also with buildings.

## Results

OpenFreeMap Liberty, Tokyo at zoom 14, Node 26 on arm64 macOS. Before is [`9b2b5643`](https://github.com/MIERUNE/ml2drender/commit/9b2b5643e). The memory is the size of the Wasm memory after all rounds. The time is the median CPU time of 7 draws that keep their tiles, on a busy machine, so differences of a few percent mean nothing.

| Picture | Format | Before | After |
| --- | --- | ---: | ---: |
| 512 px | PNG | 14.5 MiB, 8 ms | 14.4 MiB, 8 ms |
| 512 px | WebP | 14.2 MiB, 12 ms | 14.2 MiB, 12 ms |
| 1024 px @2x | PNG | 47.5 MiB, 72 ms | 36.9 MiB, 70 ms |
| 1024 px @2x | WebP | 51.3 MiB, 129 ms | 31.2 MiB, 135 ms |
| 2048 px @2x | PNG | failed | 72.9 MiB, 274 ms |
| 2048 px @2x | WebP | failed | 58.6 MiB, 504 ms |

With `cpu-extrusion`, which draws the buildings of the style:

| Picture | Format | Before | After |
| --- | --- | ---: | ---: |
| 512 px | PNG | 21.2 MiB, 16 ms | 21.2 MiB, 15 ms |
| 512 px | WebP | 21.2 MiB, 19 ms | 21.2 MiB, 21 ms |
| 1024 px @2x | PNG | 87.6 MiB, 114 ms | 55.8 MiB, 124 ms |
| 1024 px @2x | WebP | 87.6 MiB, 183 ms | 51.7 MiB, 181 ms |
| 2048 px @2x | PNG | failed | 121.8 MiB, 503 ms |
| 2048 px @2x | WebP | failed | 109.6 MiB, 744 ms |

Bands repeat a part of the work of each layer. In alternating draws of 1024 px @2x in Tokyo and Berlin, they took 2 to 11% longer. Smaller pictures are drawn at once as before.

A style without tiles shows the floor: 4096 × 4096 pixels, 64 MiB of RGBA, takes [31.3 MiB](../../packages/ml2drender/tests/large-picture.ts) as a PNG.

## Limits

- The style has no building shadows. Their shadow map still covers the whole picture at once and can exceed 128 MiB by itself.
- JPEG, lossless WebP, map tiles with buildings and the calls that return RGBA still hold the whole picture.
- Pixels have to be the same as when drawn at once. Render tests check this with `ML2D_BAND_ROWS=37`, and property tests with random heights of the bands.

## Reproduce

Build Wasm at both revisions with `pnpm build:wasm`, with and without `--features cpu-extrusion`, and run [the script](picture-bands.mjs):

```sh
node docs/measurements/picture-bands.mjs before.wasm after.wasm
```
