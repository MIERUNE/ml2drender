---
type: Measurement
title: "Continuous symbol fades"
status: stable
---

# Continuous symbol fades

Compared 0f4826e with a fast path for unchanged ordered groups on macOS arm64, Node 26.13.0. This measures WASM renderView with a warm renderer, excluding worker messaging and browser presentation. The fast path avoids rebuilding the anchor map. It still advances opacity and updates placement.

Build each checkout using cargo build --locked -p ml2drender-wasm --profile wasm --target wasm32-unknown-unknown. Load both modules in one Node process with separate MapRenderer instances and symbolFadeDuration 200. Use a deterministic performance.now for animation and process.threadCpuUsage for timing. Alternate the first module each pair, discard three warm-up pairs and take the median of paired relative changes.

## GeoJSON icon workload

Use a 512 px square view at z5.1, DPR 1. Place an N by N grid of points centered near [1, 1] with each axis given by 1 + (index - N/2) * 9/N degrees. Use a solid red 4 px icon with overlap enabled. Pan east from [1, 1] by the indicated longitude step for 12 frames at 30 ms intervals, repeating four times per sample.

| Icons | Degrees per frame | CPU time change | Faster pairs |
| --- | --- | --- | --- |
| 64 | 0.003 | +0.06% | 10/21 |
| 64 | 0.55 | −0.81% | 11/21 |
| 1024 | 0.003 | −11.33% | 21/21 |
| 1024 | 0.55 | −8.46% | 21/21 |
| 4096 | 0.003 | −16.79% | 21/21 |
| 4096 | 0.55 | −10.80% | 21/21 |

## Bright

Use the Bright Berlin fixture from scripts/bench.ts in a 768 px square view. For frames k = 0..7, add k * 0.00004 degrees longitude to the Berlin center, use zoom 15 + k * 0.02 and bearing k * 0.2 degrees. Advance time by 35 ms. The median change across 21 pairs was −0.004% (11 faster). No consistent improvement on this map.

Compared RGBA bytes and fade status for six frames each at zooms 14.9, 15, 15.1, 15.6, 16, 15.5 and 15. All 42 matched. gzip -nc increased the WASM from 1,285,380 to 1,285,980 bytes.
