---
type: Measurement
title: "Thin lines with `line-offset`, 2026-12-28"
status: stable
---

# Thin lines with `line-offset`, 2026-12-28

Thin solid lines with a `line-offset` used to be tessellated and drawn triangle by triangle. In Mercator views they now use the segment painter of `render/line_segment.rs`, which moves the projected points sideways and keeps the direction of each segment. Dashed, wide and projected offset lines are drawn as before.

## Results

Median time of a repeated `renderView` in Node on an Apple silicon Mac, Wasm build, with tile caching off. The two builds alternated in one process, and the script ran twice. Other work was running on the machine.

| Map | Before | After |
| --- | ---: | ---: |
| Nepal | 9.64 / 9.60 ms | 5.07 / 4.92 ms |
| Norway | 2.75 / 2.14 ms | 2.39 / 2.00 ms |
| San Francisco | 6.70 / 5.71 ms | 6.32 / 5.35 ms |
| Bangkok | 8.23 / 7.48 ms | 8.28 / 7.47 ms |
| Uruguay | 3.05 / 2.11 ms | 3.06 / 2.11 ms |

The Wasm module grew by about 2 KB.

## Pixels

In Nepal 13.6% of the pixels change, nearly all by one or two levels of 256. At most 0.01% of the pixels of any of the five maps change by nine or more. In the enlarged samples these are spots where a translucent line overlaps itself in a sharp fold: GL JS blends it twice there and the segment painter once. In the `line-offset` render tests single pixels at line ends also change, because the shader rounds its normals to 1/63 and the segment painter does not.

Nine render tests needed higher limits in `known-failures.json`. Rounding the normals like the shader still left seven tests over their limits and made Nepal about 10% slower, so it was not kept.

## Reproduction

Build `ml2drender-wasm` with `--profile wasm` before and after the change, and render `tests/real-world/<map>/style.json` from the render fixtures with both modules. Use `cache: { tiles: 'none' }`, alternate the two builds for 40 frames, drop the first five and take the median. Compare the RGBA output of the first frame for the pixel counts.
