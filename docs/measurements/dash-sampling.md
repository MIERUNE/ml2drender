---
type: Measurement
title: Sampling repeated dashes on roads
status: stable
---

# Sampling repeated dashes on roads

A dash texture has one row for butt and square caps and 15 rows for round caps. The single-row case skips the second read and vertical interpolation. Branching on the texture shape keeps this decision constant along a stroke. An earlier version tested the vertical coordinate at each pixel, which slowed round caps on the flat view by 1.16% in an eight-process comparison.

The horizontal lookup wraps the first texel once and advances its integer index modulo the texture width. This also works for very large phases. If the next integer is no longer representable as an `f32`, the horizontal coordinate has no fractional part and the second texel has zero weight. The conversion of the first texel still uses the original signed 64-bit range.

## Berlin road replay

The [driver](dash-sampling.mjs) draws the road layer of the four Berlin z14 vector tiles from the GL JS fixtures at `e99b5ba`. Each 512 × 512 view uses zoom 16, bearing 15° and one of six nearby centers. The style uses a 3.75 px stroke and a `[2, 1]` dash array except for the thin 1.5 px stroke and the solid control. The projected view uses EPSG:3035. The flat view uses ordinary Web Mercator.

Both builds use the Wasm release command at `dd88d7c` with Rust 1.100.1 on macOS arm64. Node 26.13.0 measures main-thread CPU time around the entire `renderView` call. Each of eight processes alternates the draw order and checks the RGBA bytes of all 54 pairs per scene. The first six pairs warm the caches. The table reports medians of process medians. The change column uses the median of paired time ratios within each process, so it can differ from the ratio of the two timing columns.

| Scene | Before (ms) | After (ms) | Paired change | Faster processes |
| --- | ---: | ---: | ---: | ---: |
| Mercator, butt | 0.542 | 0.503 | -9.67% | 8/8 |
| Mercator, butt, thin | 0.274 | 0.258 | -6.12% | 8/8 |
| Mercator, round | 0.592 | 0.597 | +0.43% | 4/8 |
| Mercator, solid | 0.200 | 0.199 | +0.01% | 3/8 |
| LAEA, butt | 1.686 | 1.631 | -5.17% | 8/8 |
| LAEA, square | 1.674 | 1.587 | -5.49% | 8/8 |
| LAEA, round | 1.719 | 1.708 | -0.45% | 6/8 |

## OpenFreeMap cross-check

A separate offline replay uses the OpenFreeMap planet snapshot `20261220_080001_pt`. For the Berlin views, replace the driver's road source layer with `transportation` and use the same camera and four parent tiles. The offset case adds 2 px. For each style, keep all line and fill layers using `openmaptiles` except pattern layers. These comparisons exclude labels and icons.

| Scene | Before (ms) | After (ms) | Paired change | Faster processes |
| --- | ---: | ---: | ---: | ---: |
| Liberty, LAEA | 3.651 | 3.553 | -3.91% | 8/8 |
| Americana, LAEA | 2.874 | 2.895 | +1.94% | 2/8 |
| Roads, LAEA, butt | 4.421 | 3.985 | -8.33% | 8/8 |
| Roads, LAEA, butt with offset | 4.358 | 4.100 | -7.54% | 8/8 |
| Roads, Mercator, butt with offset | 1.738 | 1.557 | -10.02% | 8/8 |
| Roads, LAEA, solid | 1.601 | 1.656 | -0.54% | 6/8 |

For plain Mercator, draw each z14 tile at x 8802–8803 and y 5374–5376 in Berlin and x 14549–14550 and y 6451–6453 in Tokyo. Use 512 px tiles, margin 0, pixel ratio 1 and `cache: {ttlMs: 0, reuseStyle: true}`. Render ten passes per process and discard the first two passes for timing. Alternate order between tiles and reverse it between passes.

| Scene | Before (ms) | After (ms) | Paired change | Faster processes |
| --- | ---: | ---: | ---: | ---: |
| Liberty, Mercator tiles | 5.854 | 5.486 | -2.12% | 8/8 |
| Americana, Mercator tiles | 4.691 | 4.504 | -0.94% | 8/8 |

## Controls and limits

The first comparison included 7,536 matching RGBA pairs, including warmups. The largest apparent slowdown was 1.94% on Americana in LAEA. For that view and the Mercator round-cap case, repeat only the corresponding scene with 246 pairs per process, discarding six warmups. Alternate each process with a control using the baseline module twice. The eight-process medians were +0.38% for Americana and +0.10% for round caps, compared with -0.29% and +0.32% for their controls. All 3,936 additional baseline versus candidate pairs matched. These checks did not reproduce a median slowdown of 1% or more. Smaller effects remain uncertain.

The standard Bright benchmark with symbols gave -5.0% at z14, -2.0% at z15 and -1.0% in LAEA at z15. All three were inconclusive by the benchmark's consistency rule. The first frames matched and peak Wasm memory stayed at 12.9 MiB. The module grew from 5,087,019 to 5,087,392 bytes, or 1,851,888 to 1,852,003 bytes with `gzip -9nc`. The clearest gain is for roads drawn with butt and square dashes. The style mix determines how much of that gain reaches a complete map.

Earlier experiments on `d8512e7` deferred projected distance calculations and reused buffers for offset dashes and edge anchors. Adding a shortcut for solid triangle attributes still left all median improvements below 1% on the OpenFreeMap replays. Those changes are excluded here.

## Reproduction

Build each revision with `pnpm build:wasm` and save the two modules from `packages/ml2drender/wasm/ml2drender_wasm.wasm` as `base.wasm` and `head.wasm`. With the GL JS fixtures in `fixtures/render`, run the following from the candidate checkout. Set `ML2D_ASSETS` to reuse an existing `fixtures/render/assets` directory.

```sh
for order in normal reverse reverse normal reverse normal normal reverse; do
  node docs/measurements/dash-sampling.mjs base.wasm head.wasm "$order"
done
node scripts/bench.ts base=.:base.wasm head=.:head.wasm --paired --thread-cpu --samples 41 --filter '^bright (z14|z15|LAEA Europe z15)$' --report-only
```
