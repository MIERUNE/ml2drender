---
type: Measurement
title: Building style evaluation on WebGPU pans
status: stable
---

# Building style evaluation on WebGPU pans

At `b42f80a6`, the renderer already kept meshes per tile but evaluated every visible building again to compare its height, colors and roof parameters with the previous frame. Reusing that evaluation removes a feature scan and a temporary vector from a warm pan.

## Paired frame times

The table gives median thread CPU milliseconds for 80 calls to `Core.gpuFrameAt` per build and case on Apple silicon with Node 26.13.0. It includes the command packet copy and, when enabled, preparation of the feature index. It excludes view changes, input loading, actual queries, the JavaScript executor, GPU submission and display.

| Scene | Feature index | b42f80a6 | Reuse |
| --- | --- | ---: | ---: |
| Berlin buildings | on | 1.250 | 0.538 |
| Berlin buildings | off | 0.733 | 0.045 |
| 10,000 rectangles | on | 4.748 | 2.114 |
| 10,000 rectangles | off | 2.704 | 0.032 |

The remaining cost in the dense case comes mostly from preparing the feature index. The mesh stores ranges and extents in tile space. Each frame still projects the extents and records visible buildings with the current camera. Retaining an old frame's index would give stale hits.

## Reproduction

Build the baseline and the candidate in separate checkouts with the same options. Run this command in each checkout.

```sh
CARGO_PROFILE_WASM_LTO=off CARGO_PROFILE_WASM_CODEGEN_UNITS=16 cargo rustc --locked -p ml2drender-wasm --features gpu-prototype --target wasm32-unknown-unknown --profile wasm
```

With the Berlin tiles from `pnpm fixtures` available, run the [paired comparison](building-styles.mjs) from the candidate checkout. Its optional third argument is the path to another checkout's `fixtures/render/assets/tiles` directory.

```sh
wasm=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
node docs/measurements/building-styles.mjs "../base/$wasm" "$wasm"
```

The Berlin scene loads four z14 vector tiles and pans by two CSS pixels per step at z15 in a 1024 × 1024 view. The synthetic scene uses one z14 GeoJSON tile with per-feature heights and pans by 0.0004 degrees per step in a 1280 × 860 view. Each round trip takes ten steps east and ten west. The builds alternate order. Two warmup round trips precede four measured trips. The initial frame and first round trip must agree byte for byte, including the sampled feature IDs when queries are enabled.

## Reuse conditions and checks

The mesh key includes layer and tile, including overscaled zoom. The renderer checks bucket generations and edits, including a second bucket for rounded roofs, and compares lighting, gradient and ambient occlusion settings. A different zoom, bearing, feature state revision, global state or style forces reevaluation. Active paint transitions prevent reuse in either direction. Tiled output and expressions reading image availability, script support, pitch or camera distance also take the full evaluation path. When the new values match, the existing mesh can still be kept.

Run `cargo test --locked -p ml2drender --features gpu-prototype --lib gpu::tests` for edits, transitions, camera changes and comparisons against fresh renderers. The [browser pan test](../../examples/webgpu-prototype/tests/drag.test.ts) compares every pixel and 1,024 query points per frame with a fresh draw. All eight frames matched in Chrome 159 on Apple Metal with one and four samples. Only the initial frame uploaded a building mesh.
