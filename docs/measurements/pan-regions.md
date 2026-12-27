---
type: Measurement
title: Pixel reuse and feature counts during a pan
status: stable
---

# Pixel reuse and feature counts during a pan

Two controls for [spatial invalidation](../issues/spatial-invalidation.md) isolate different costs. The Berlin replay checks whether translated pixels match a fresh draw. The point replay measures how much work remains when drawing a narrow viewport still visits a dense tile. Neither implements incremental rendering.

## Can the background move intact?

Use the [continuous replay](continuous-replay.md) Berlin fixtures at z15.25, 1660 × 1440 physical pixels, DPR 1 and zero bearing. Draw Bright twice, once with all layers and once with the style truncated before its first symbol. After 15 warm-up frames and a 300 ms advance of the animation clock, measure three sequences of 12 eastward steps of eight pixels. Compare each frame in the first sequence with its predecessor shifted left, excluding the newly exposed strip.

| Style | Initial p50 / p95 (ms) | Repeat p50 / p95 (ms) | Nonidentical overlaps |
| --- | ---: | ---: | ---: |
| Bright | 14.11 / 15.32 | 12.75 / 15.95 | 6 of 12 |
| Below first symbol | 11.40 / 12.62 | 10.43 / 11.01 | 6 of 12 |

Each nonidentical overlap differed at one pixel by at most one unit per channel. The discrepancy survives removing all symbols. The cause is open. Reusing the overlapping pixels would fail a byte comparison even for these integer translations. For a separate 8.5 px move compared with an 8 px shift, 432,766 background pixels differed. Rounding the shift can change a large part of the frame.

The two timings come from separate styles. Removing layers can change rendering passes, so subtracting one time from the other cannot isolate label cost. The savings from [stationary fades](stationary-fades.md) also do not predict pan performance.

## How much work remains in an exposed strip?

Generate a deterministic MVT at 14/8802/5374 with separate point features. Render circles of radius 3 px and opacity 0.65 at z14.95 and DPR 1. Alternate the order of three views over 40 samples each after eight warm-ups. Horizontal offsets cycle through 8, 16, 24 and 32 px.

| Points in tile | View | Points supplied | Initial p50 / p95 (ms) | Repeat p50 / p95 (ms) |
| ---: | --- | ---: | ---: | ---: |
| 10,000 | 896 × 896 | 10,000 | 4.07 / 4.37 | 3.70 / 4.01 |
| 10,000 | 8 × 896 | 10,000 | 0.70 / 0.75 | 0.68 / 0.72 |
| 10,000 | 8 × 896 | 421 | 0.09 / 0.12 | 0.08 / 0.10 |
| 100,000 | 896 × 896 | 100,000 | 38.46 / 40.93 | 35.99 / 36.35 |
| 100,000 | 8 × 896 | 100,000 | 6.72 / 6.85 | 6.78 / 6.92 |
| 100,000 | 8 × 896 | 4,254 | 0.72 / 0.76 | 0.67 / 0.71 |

The narrow views render the rightmost eight columns as a separate output. For each offset and density both versions matched the full image crop byte for byte. The smallest input is a **different tile prepared before timing**. It contains the union of candidates for all four strips, padded by four pixels on either side and kept in source order.

The narrow view also returns fewer bytes. No measurement charges for a live index lookup, shifting retained pixels, rebuilding a query index or presenting a composed frame. The 0.67 ms result therefore cannot be used as a frame time. The next test needs the original tile and a full-size output.

## Reproduction

The [replay script](pan-regions.ts) produced the repeat column on macOS arm64, Node 26.13.0 and SIMD Wasm at `99088bb`. The initial column used exploratory scripts with the same camera and point generator. Use that revision with the replay file copied to `docs/measurements/`. From the repository root with dependencies installed and the render fixtures available, run

```sh
cargo build --locked -p ml2drender-wasm --profile wasm --target wasm32-unknown-unknown
node docs/measurements/pan-regions.ts
```

Both tests retain buckets and advance the renderer clock by 16.67 ms per draw. Nearest-rank times cover the awaited `renderView` call through RGBA delivery in Node. Worker messaging, live I/O and screen presentation are excluded. The Berlin loader uses the same Noto Sans Regular substitution as the continuous benchmark. These checks cover one zoom and density per scene and no concurrent edits.
