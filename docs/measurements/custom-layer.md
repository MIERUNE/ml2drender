---
type: Measurement
title: A custom layer built outside the renderer
status: draft
---

# A custom layer built outside the renderer

The [custom layer trial](../issues/wasm-modules.md#first-trial) draws wind barbs whose geometry comes from TypeScript or from a separate Wasm module. Passing the data costs little. Drawing the shapes is the slow part and has not been optimized.

## Time

Medians of 15 new renderers, each drawing a 1024 × 1024 view of 9 tiles. The machine was busy with other builds (load average about 160), so read the columns against each other and repeat the run before comparing with other records.

| Points | Built in | Two-way data | `needs()` | Copying | Building | Rendering |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 900 | TypeScript | 200 KiB | 1.0 ms | 0.2 ms | 1.9 ms | 92 ms |
| 900 | Wasm | 200 KiB | 0.7 ms | 0.1 ms | 0.1 ms | 85 ms |
| 10,000 | TypeScript | 2,233 KiB | 32 ms | 0.6 ms | 18 ms | 271 ms |
| 10,000 | Wasm | 2,233 KiB | 30 ms | 0.5 ms | 1.1 ms | 278 ms |

The same view without the layer rendered in 57 to 60 ms. With a `circle` layer at the same points it took 65 ms for 900 points and 83 ms for 10,000. Each barb has several shapes, and the trial shades them one pixel at a time. It also evaluates the properties again in every `needs()` and draw.

## Painters

Milliseconds to draw lights of radius 20 px in a 1024 × 1024 view from a kept renderer, native release build on macOS arm64. Each cell is the range of the fastest draw over three runs, because other builds kept the machine busy (load average about 55).

| Lights | `circle` with blur | Tuned painter | Plain painter |
| ---: | ---: | ---: | ---: |
| 100 | 1.1 | 0.5 | 279–375 |
| 1,000 | 11–28 | 3.3–3.7 | not measured |

The plain painter visits every pixel for every light. The falloff of the lights differs from that of a blurred circle, so the comparison shows the order of the cost rather than equal work. Measured on 2027-01-03.

## WebGPU

Chrome drew 169 wind barbs, built in TypeScript, with WebGPU on macOS arm64. The CPU drew the same views: a pan, a turn, a zoom, a pixel ratio of 2 and a pitch of 50 degrees. In Web Mercator no channel of any pixel differed by more than 2 of 255. On a globe the same holds except for one or two pixels in three of the six views, most of them background on the edge of the globe. Repeat with `pnpm --filter demo-webgpu-prototype build:wasm` and `node --test examples/webgpu-prototype/tests/custom-layer.test.ts`.

## Size

| Module | Raw | `gzip -9` |
| --- | ---: | ---: |
| Renderer without the feature | 5,408,047 | 2,062,417 |
| Renderer with `custom-layers` | 5,490,238 | 2,092,942 (+1.5%) |
| Wind barbs in Rust | 29,503 | 11,984 |

## Checks

- TypeScript and Wasm produced identical pictures at both sizes.
- Core tests cover the turn with the map, local north in a sinusoidal view, edits, missing and malformed answers, and wrong declarations. Property tests compare polygon rows with single pixels and a reused renderer with a fresh one.
- Painters: property tests compare the tuned painter with the plain one, and edited maps with fresh ones. Other tests check the place of each pixel in rotated and sinusoidal views against formulas, and pans that bring in new tiles.

## Repeat

```sh
rustc --edition 2024 -O -C panic=abort -C strip=symbols --crate-type cdylib --target wasm32-unknown-unknown -o target/wind-barbs.wasm examples/custom-layer/wind-barbs.rs
cargo rustc --locked -p ml2d-wasm --features custom-layers --target wasm32-unknown-unknown --profile wasm -- -C link-arg=--compress-relocations
node examples/custom-layer/compare.ts target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm target/wind-barbs.wasm target/barbs.png
```

Measured on 2027-01-02 on macOS arm64 with Node.js 26.13.0, on top of `a71bbbc8e`.
