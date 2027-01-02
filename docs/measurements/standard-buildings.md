---
type: Measurement
title: Buildings in the standard build
status: stable
---

# Buildings in the standard build

The `cpu-extrusion` feature, which draws `fill-extrusion` layers on the CPU, is a default feature since this measurement. Maps without buildings keep their pixels, memory and speed. Existing styles with a building layer get a different picture and take longer.

## Size

Both modules come from the same sources, built with the options of `pnpm build:wasm` and compressed with `gzip -9`.

| Build | Raw bytes | Gzip bytes |
| --- | ---: | ---: |
| Without buildings | 5,126,006 | 1,949,280 |
| Standard, with buildings | 5,478,544 | 2,092,517 (+7.3%) |

## Time and memory

The table gives the median thread CPU time of a first draw per 512 × 512 image in OpenFreeMap Liberty, the median change of seven pairs, and the largest Wasm memory. Each draw starts with a new renderer and downloaded resources and covers nine neighboring views. The machine was an Apple silicon Mac with Node 26.13.0 that was busy with other work, so read the changes and not the absolute times.

| Case | Without buildings → with, ms | Change | Memory, MiB |
| --- | ---: | ---: | ---: |
| No building layer, Tokyo z14.3 @2x | 24.8 → 24.3 | +0.3% | 37.1 → 37.1 |
| No building layer, Berlin z15.6 @2x | 9.5 → 9.7 | +1.7% | 20.8 → 20.8 |
| Liberty, Tokyo z14.3 @2x | 25.2 → 34.7 | +34.9% | 37.1 → 59.4 |
| Liberty, Tokyo z14.3 @1x | 14.1 → 22.6 | +60.3% | 28.3 → 47.3 |
| Liberty, Tokyo z15.6 @2x | 17.8 → 20.8 | +24.1% | 26.0 → 34.3 |
| Liberty, Berlin z15.6 @2x | 9.6 → 13.8 | +46.1% | 20.8 → 32.5 |

Without the building layer the pixels are identical. In `pnpm bench`, 24 cases of real-world maps, fills, lines and labels were also identical, and none got conclusively slower. Two fill cases that first looked slower did not repeat with 41 pairs in both orders.

To leave buildings out of a picture, remove the layer from the style. To leave them out of a module, build it with `--no-default-features --features extra-encoders`.

## Reproduction

Build both modules from one checkout, then compare them. The script downloads the style and its tiles from OpenFreeMap.

```sh
wasm=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
cargo rustc --locked -p ml2drender-wasm --no-default-features --features extra-encoders --target wasm32-unknown-unknown --profile wasm -- -C link-arg=--compress-relocations
cp "$wasm" target/without-buildings.wasm
pnpm build:wasm
node docs/measurements/standard-buildings.mjs target/without-buildings.wasm "$wasm" 7
pnpm bench base=.:target/without-buildings.wasm head=. --paired --thread-cpu --samples 9 --report-only --filter 'real-world|label|fill|line'
```
