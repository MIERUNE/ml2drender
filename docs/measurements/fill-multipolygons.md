---
type: Measurement
title: Streaming polygon rings into the fill mesh
status: stable
---

# Streaming polygon rings into the fill mesh

Baseline `560e3962`. The old classifier built a list of every polygon in a
feature, then converted each list of area/index pairs to indices. The fill
builder only needs one polygon at a time. Emit each group in order and reuse
the buffer for the next outer ring. Keep the original winding test, stable
sorting of excess holes and the limit of 500 rings per polygon.

## Allocation counts

Replay the multi-ring features of the building layer from the
[eight Tokyo tiles](tokyo-quad-scan.md#end-to-end-static-rendering) and
the four Berlin fixtures at z14 (x 8802–8803, y 5374–5375). Compare the
emitted indices, including hole order, against the baseline for every
polygon. All matched. Count native allocations and reallocations only
inside classification, excluding the mesh and input. Bytes sum the size
requested on each call, including reallocations.

| Tiles | Polygons | Calls before | Calls after | Bytes before | Bytes after |
| --- | ---: | ---: | ---: | ---: | ---: |
| Tokyo | 70,913 | 72,367 | 518 | 5,483,568 | 33,728 |
| Berlin | 146 | 368 | 124 | 20,608 | 8,128 |

The Berlin tiles have 4,349 single-ring buildings out of 4,470. Those
already bypass classification. A separate prototype writing those vertices
straight into the mesh showed little benefit and added copies for holes.

## Static Wasm tiles

OpenFreeMap Bright with the same Tokyo snapshot and tile order as above,
512 CSS pixels, `renderTile` at z14. Use the entire style or only background
and fill layers. Time `MapRenderer.init` through RGBA with `ttlMs: 0`, a
precompiled module per version and resources in memory. Exclude encoding
and compare all output bytes outside the timer. Node 26.13.0 thread CPU
time on macOS arm64, Rust 1.100.1, Wasm profile with simd128.

In each of two runs, warm up for two batches, then rotate the tile order
for 15 batches of eight tiles. Alternate versions within a batch, switching
which goes first in the second run. Changes are medians of paired ratios
of batch times. Counts show faster batches. Negative changes are faster.

| Layers | DPR | First run | Reversed execution |
| --- | ---: | ---: | ---: |
| Full map | 1 | -0.86% (10/15) | -1.47% (13/15) |
| Full map | 2 | -0.24% (10/15) | -0.10% (8/15) |
| Background and fill | 1 | -3.44% (14/15) | -2.74% (13/15) |
| Background and fill | 2 | -2.24% (13/15) | -2.75% (12/15) |

The change consistently helped fill-heavy Tokyo tiles. The full-map effect
was small, especially at DPR 2. In a separate 36-pair Berlin check using
the Wasm ABI directly, full maps ranged from -0.97% to +0.59%. Buildings
alone at z14 took 1.14% longer (14/36 faster). Treat these small changes
as inconclusive. Other tests were running on the same machine during some
batches. These timings exclude network access and Wasm compilation.

## Wasm linear memory

Fewer allocation calls alone did not predict the peak. When streaming
without reserving capacity, the full map at DPR 2 grew from 23.94 to
26.44 MiB in the initial tile order. For Mercator multi-ring features,
reserve room for all incoming points and ring lengths before pushing
polygons. This avoids growing both arrays incrementally. Features with
many zero-area rings or more than 499 holes per polygon may reserve space
for discarded vertices. The builder shrinks the arrays before caching.

For each starting tile, create fresh modules and render all eight tiles
twice, advancing the starting tile by one on the second pass. The table
shows the largest linear memory buffer in MiB across all eight starts.
These are high-water marks of the Wasm instance, including unused space.

| Layers | DPR | Baseline | Stream only | Stream and reserve |
| --- | ---: | ---: | ---: | ---: |
| Full map | 1 | 21.25 | 21.00 | 17.69 |
| Full map | 2 | 25.56 | 26.44 | 22.75 |
| Background and fill | 1 | 15.81 | 15.25 | 13.44 |
| Background and fill | 2 | 19.56 | 20.56 | 17.38 |

Full-map memory decreased for all 16 combinations of starting tile and
DPR. Background and fill at DPR 1 increased for two starts, by up to
1.06 MiB. The three standard tile grids (428 images) retained their
previous peaks of 8.56, 13.56 and 13.56 MiB. All grid pixels matched.
The targeted Wasm comparison also matched 3,250 renders. Both builds
rejected 22 views whose centers were outside the CRS.

## Reproduction

The timing script reads a local snapshot, which is not bundled. Under
`$snapshot` it expects `bright.json`, `tiles/14-X-Y.mvt` and a `cache/`
directory with the sprite and glyph files. Use the decoded path relative
to `https://tiles.openfreemap.org/` and replace slashes with underscores
(e.g. `sprites_ofm_f384_ofm@2x.png`). No network access is used.

Build each revision with the same flags and save the linked Wasm modules
as `base.wasm` and `trial.wasm`.

```sh
cargo rustc --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm -- -C link-arg=--compress-relocations
node docs/measurements/fill-multipolygons.mjs "$snapshot" base.wasm trial.wasm 15 0
node docs/measurements/fill-multipolygons.mjs "$snapshot" base.wasm trial.wasm 15 1
node docs/measurements/fill-multipolygons.mjs "$snapshot" base.wasm trial.wasm memory
```
