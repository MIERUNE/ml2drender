---
type: Measurement
title: Preparing a style for a single static image
status: stable
---

# Preparing a style for a single static image

Both JavaScript backends serialize the style for the renderer. They also keep
a snapshot for edits and projected style export. A static image usually needs
only the glyph URL and layer count from that snapshot. Keeping the serialized
style until the first read saves a deep copy of every layer.

The snapshot uses the original JSON, before adding API source filters. This
means that edits and exports see JSON values, including the usual omission
of object properties with an undefined value. For inline GeoJSON, the
snapshot still clones a style with empty feature collections so that it
does not retain another copy of the geometry.

## Tokyo at zoom 14

| Backend | DPR | Median paired change | Time saved per image | Faster batches |
| --- | ---: | ---: | ---: | ---: |
| Wasm | 1 | −1.83% | 0.438 ms | 17/21 |
| Wasm | 2 | −1.17% | 0.334 ms | 20/21 |
| Node-API | 1 | −2.22% | 0.504 ms | 16/21 |
| Node-API | 2 | −0.73% | 0.243 ms | 13/21 |

Each sample starts at `MapRenderer.init` with `cache.ttlMs` set to zero and
ends when `renderTile` returns RGBA. Use a fresh renderer for each image.
Resources are in memory, the Wasm module is compiled once and encoding is
excluded. This measures the cost of starting from a style. Reusing an
initialized renderer already amortizes that cost. The Node-API results at
DPR 2 varied enough that the size of that improvement is uncertain.

- macOS arm64, Node 26.13.0. Compare JavaScript against `dbbde814`. Keep the
  same binary on both sides of each comparison. Wasm uses `34dd0bc8` from
  [#639](https://github.com/MIERUNE/ml2drender/pull/639), Node-API uses
  `dbbde814`. Use thread CPU time for Wasm and elapsed time for Node-API,
  which draws on the libuv thread pool.
- OpenFreeMap Bright, OpenStreetMap data, snapshot `20261227_080001_pt`.
  Each batch covers eight 512 CSS pixel tiles at x/y 14552/6451, 14553/6450,
  14549/6451, 14549/6452, 14553/6454, 14554/6449, 14552/6450 and 14553/6451.
  All 16 tile and DPR combinations matched byte for byte for each backend.
- Alternate ABBA and BAAB across tiles and rotate tile order each batch.
  Run 11 batches then 10 with the starting version and DPR order reversed.
  Exclude two warmup batches per run and DPR. Average the two times per
  version over the tiles, then take the median of the 21 paired differences
  and percentages separately. [Paired measurements](static-style-snapshot.csv)
  give the four sample means in milliseconds per image.
