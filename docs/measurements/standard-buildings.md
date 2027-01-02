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
| Without buildings | 5,521,455 | 2,097,018 |
| Standard, with buildings | 5,931,326 | 2,261,332 (+7.8%) |

## Time and memory

The table gives the median thread CPU time of a first draw per 512 × 512 image in OpenFreeMap Liberty, the median change of seven pairs, and the largest Wasm memory. Each draw starts with a new renderer and downloaded resources and covers nine neighboring views. The machine was an Apple silicon Mac with Node 26.13.0 that was busy with other work, so read the changes and not the absolute times. The times come from a slightly older revision. A repeat with the modules above, on a much busier machine, gave changes of -1.4% and +2.4% without a building layer and of +20% to +52% with one.

| Case | Without buildings → with, ms | Change | Memory, MiB |
| --- | ---: | ---: | ---: |
| No building layer, Tokyo z14.3 @2x | 14.2 → 14.1 | -0.8% | 33.4 → 32.9 |
| No building layer, Berlin z15.6 @2x | 5.7 → 5.8 | +0.1% | 18.4 → 18.4 |
| Liberty, Tokyo z14.3 @2x | 14.0 → 20.4 | +46.0% | 33.6 → 58.8 |
| Liberty, Tokyo z14.3 @1x | 8.4 → 13.2 | +57.4% | 27.1 → 45.8 |
| Liberty, Tokyo z15.6 @2x | 9.1 → 11.6 | +27.3% | 21.3 → 33.6 |
| Liberty, Berlin z15.6 @2x | 5.4 → 7.6 | +41.0% | 18.4 → 28.2 |

Without the building layer the pixels are identical. In `pnpm bench`, 24 cases of real-world maps, fills, lines and labels were also identical, and none got conclusively slower. Two fill cases that first looked slower did not repeat with 41 pairs in both orders.

To leave buildings out of a picture, remove the layer from the style. To leave them out of a module, build it with `--no-default-features --features cpu,extra-encoders`.

## Large pictures

These are the largest Wasm memory and the median time of three runs of Liberty in Tokyo at zoom 14, written straight into the file in [bands of rows](picture-bands.md). With buildings, a picture of 2048 × 2048 CSS pixels at a pixel ratio of 2 still fits the 128 MiB of Cloudflare Workers, with about 6 MiB to spare as PNG.

| Picture | Without buildings | With buildings |
| --- | ---: | ---: |
| 512@1x PNG | 14.4 MiB, 7 ms | 21.2 MiB, 11 ms |
| 1024@2x PNG | 37.0 MiB, 51 ms | 55.3 MiB, 78 ms |
| 1024@2x WebP | 31.1 MiB, 90 ms | 51.2 MiB, 126 ms |
| 2048@2x PNG | 72.8 MiB, 178 ms | 121.8 MiB, 335 ms |
| 2048@2x WebP | 58.6 MiB, 327 ms | 109.6 MiB, 536 ms |

## Reproduction

Build both modules from one checkout, then compare them. The script downloads the style and its tiles from OpenFreeMap.

```sh
wasm=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
cargo rustc --locked -p ml2d-wasm --no-default-features --features cpu,extra-encoders --target wasm32-unknown-unknown --profile wasm -- -C link-arg=--compress-relocations
cp "$wasm" target/without-buildings.wasm
pnpm build:wasm
node docs/measurements/standard-buildings.mjs target/without-buildings.wasm "$wasm" 7
node docs/measurements/picture-bands.mjs target/without-buildings.wasm "$wasm" 3
pnpm bench base=.:target/without-buildings.wasm head=. --paired --thread-cpu --samples 9 --report-only --filter 'real-world|label|fill|line'
```
