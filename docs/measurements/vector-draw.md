---
type: Measurement
title: Retained frames and partial redraws
status: stable
---

# Retained frames and partial redraws

The [frame invalidation refactor](../issues/core-cleanup-and-hotspots.md#frame-invalidation) moves partial redraws into `crates/core/src/retained.rs`. This replay compares the production Wasm build from `e574407` with the refactor using the same TypeScript session host.

## Results

All 3,168 pairs produced identical RGBA bytes. With picking enabled, all 1,584 pairs also returned the same ordered list of layer IDs and feature IDs in the query box. The Wasm module went from 5,158,634 to 5,156,986 bytes and from 1,873,736 to 1,873,552 bytes with `gzip -9n`.

| Camera or edit | Picking | Base ms | Refactor ms | Paired change |
| --- | --- | ---: | ---: | ---: |
| Fractional pan | Off | 4.6003 | 4.6063 | −0.03% |
| Fractional pan | On | 7.1220 | 7.1328 | −0.02% |
| Integer pan | Off | 1.5722 | 1.5839 | +0.16% |
| Integer pan | On | 4.6960 | 4.6258 | −0.02% |
| GeoJSON edit | Off | 0.3582 | 0.3573 | −0.04% |
| GeoJSON edit | On | 0.3709 | 0.3716 | +0.04% |

Times are medians of six process medians. The last column takes the percentage change within each pair first and then the median within and across processes. Ratios of the time columns can differ because they discard the pairing. Individual process medians ranged from −1.64% to +1.62% across the six cases. The small aggregate differences do not establish a speedup.

## Workload

[vector-draw.ts](vector-draw.ts) builds a synthetic 512 × 512 map at zoom 14 with 7,500 static features and three editable features. The pan cases move the camera horizontally in steps of 0.45 or 1 physical pixel and wrap every 13 views. The edit case moves a polygon, a line and a point at a fixed camera. Each case runs with and without picking. Each process alternates the draw order on consecutive frames and compares all 88 pairs, including eight warmup pairs excluded from timing.

The timer covers `session.render()` only. Submission, presentation, picking and assertions are outside it. This workload has no network, labels, raster tiles or projected views. Matching builds can share a bug, so the native redraw tests also compare reused frames against fresh renders.

## Presentation updates

After #464 the script also compares the pixel shift, dirty rectangles and presence of a predecessor for each image. It checks the predecessor against the previous output of the same renderer. The `incremental` counts include warmup frames. The timings above predate this extension.

## Reproduction

Use Rust 1.100.1 and Node 26.13.0 on macOS arm64 to match the original run. In each checkout run `pnpm build:wasm` and save `packages/ml2drender/wasm/ml2drender_wasm.wasm` as `base.wasm` or `head.wasm` in a scratch directory. Run the replay from the refactored checkout with `RESULTS` set to that directory.

```sh
for order in normal reverse reverse normal normal reverse; do
  node docs/measurements/vector-draw.ts "$RESULTS/base.wasm" "$RESULTS/head.wasm" "$order" || exit 1
done
for build in base head; do
  wc -c "$RESULTS/$build.wasm"
  gzip -9nc "$RESULTS/$build.wasm" | wc -c
done
```

Group the JSON lines by `mode` and `queryable` and take the median of each element of `ms` and of `pairedPercent`. The optional `reverse` argument changes the first build drawn without changing the output column order.
