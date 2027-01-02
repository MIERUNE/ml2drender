---
type: Measurement
title: Thin dashed strokes on static tiles
status: stable
---

# Thin dashed strokes on static tiles

Baseline `22769346`. A profile of eight Tokyo tiles attributed about 13% of
DPR 1 and 16% of DPR 2 CPU samples to the thin-line segment rasterizer
without occlusion culling. Those shares include the solid strokes.

## Endpoint tests

The rasterizer already has a short loop for solid strokes between flat
cuts. For round and bevel ends it tests whether each row reaches beyond
either end before choosing that loop. An experiment also bypassed both
half-plane tests in a conservative band between the two ends. On the Tokyo
line layers, time through rasterization rose by 2.59% in a 36-pair run.
The extra per-segment setup and row branches apply even to very short
segments. The band test was dropped.

On a dashed stroke between flat cuts, distance along the line determines
the dash phase. Distance to the far end has no further effect on coverage
once the two cuts have clipped the row. Advance only the perpendicular
and along-line coordinates. For flat dash textures, sample the one atlas
row directly. Keep the original arithmetic for phase, interpolation,
smoothstep and blending. Pans retain their per-pixel distance calculation
so moving the clip does not change coverage.

## Static tiles

Use the [OpenFreeMap Bright snapshot and Tokyo tile list](fill-multipolygons.md#reproduction)
with an in-memory loader. Render z14 at 512 CSS pixels, creating a new
Wasm renderer per image with `ttlMs: 0`. Use a precompiled module for each
version. Measure Node thread CPU time from initialization through RGBA,
excluding encoding. Check every image byte for byte outside the timer.

The dash case keeps background layers and lines whose paint specifies
`line-dasharray`. The line case keeps background and all lines. Both omit
sprites and glyphs. The full map uses all layers. After two warm-up batches,
rotate the first tile in each batch. Alternate ABBA and BAAB within each
batch and swap the first version at the next batch. Average the two samples
per version across the eight tiles. Changes are medians of paired batch
time ratios. Negative values indicate faster rendering.

macOS arm64, Node 26.13.0, Rust 1.100.1. Both modules use the Wasm
profile with SIMD, compressed relocations and function names retained.
Reverse module load order, DPR order and starting version for run 2.
Each column reports the change and count of faster batches out of 11.
Some batches overlapped local tests.

| Layers | DPR | Run 1 | Run 2 |
| --- | ---: | ---: | ---: |
| Dashed lines | 1 | -1.70% (7/11) | -3.88% (8/11) |
| Dashed lines | 2 | -5.42% (8/11) | -1.84% (6/11) |
| All lines | 1 | +1.05% (5/11) | -0.21% (6/11) |
| All lines | 2 | -0.41% (6/11) | -1.68% (7/11) |
| Full map | 1 | -0.36% (8/11) | -0.84% (7/11) |
| Full map | 2 | +1.21% (5/11) | -1.79% (7/11) |

All four dashed-line medians improved. The small full-map changes are
inconclusive. Full-map peak Wasm memory stayed at 16.5 MiB for DPR 1
and 21.75 MiB for DPR 2.

## Controls

A separate 36-batch run called the Wasm ABI directly with 510-pixel
views centered inside each tile at DPR 1. In the dashed-line case,
drawing time changed by -1.81% against the first baseline, but a second
copy of the baseline differed by -3.27%. The timing spread was too wide
to attribute that difference to the code.

For a focused control, repeat the 512-pixel dashed-layer test with
two copies of the baseline and one candidate in the same process. Use
all six permutations in rotation and repeat each immediately in reverse
order. After four warm-ups, compare each of 31 candidate batches with
the mean of its two baseline batches. Also compare the two baseline
copies with each other.

| DPR | Candidate | Faster batches | Second baseline vs first | Faster batches |
| --- | ---: | ---: | ---: | ---: |
| 1 | -2.97% | 22/31 | +2.45% | 14/31 |
| 2 | -5.36% | 26/31 | +1.14% | 14/31 |

The clearest improvement was on the DPR 2 dashed layers. The DPR 1
result is closer to the difference between the two baseline modules.
These are measurements of one city and one style.

## Output

The targeted Wasm comparison matched all 3,730 rendered images, including
rotated, globe, projected and redraw cases. Both builds rejected 27 views
outside the CRS. All 428 static grid tiles matched byte for byte and the
largest Wasm linear memory buffer across grids remained 13.56 MiB.
