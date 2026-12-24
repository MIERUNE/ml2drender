---
type: Measurement
title: "Globe geometry during repeated zooms"
status: stable
---

# Globe geometry during repeated zooms

The Globe projection key includes the camera center and radius. A fractional zoom can leave a data tile visible while changing the key for its fill and line meshes. Evicting tiles alone cannot limit the number of these meshes. When leaving a Globe projection, discard its geometry and rounded fills if the next key differs. Keep the decoded features, symbol layouts and buckets for other projections.

## Regression check

Run `cargo test --locked -p ml2drender --lib globe_zoom_releases`. With just the test on `6c6f655`, the second camera left four ordinary geometry buckets and two rounded fills. With eviction, all seven views kept two ordinary buckets, one rounded fill and the same symbol bucket. Each image matched a new renderer at the same camera.

## Wasm replay

The [offline replay](globe-camera-cache.mjs) draws 108 GeoJSON polygons with fill, rounded fill and line layers. One renderer per build keeps tiles across 120 fractional zooms. The test compares every RGBA byte and checks that every frame is nonempty. It measures the high-water mark of Wasm linear memory, including the image buffers and allocator overhead.

Build the browser module separately in the baseline and candidate checkouts with Rust 1.100.1. Run the comparison in the candidate checkout with Node 26.13.0 and `BASE` set to the baseline checkout.

```sh
cargo build --locked --profile wasm --target wasm32-unknown-unknown -p ml2drender-wasm --no-default-features
module=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
node docs/measurements/globe-camera-cache.mjs "$BASE/$module" "$module"
```

| Frame | `6c6f655` (MiB) | Eviction (MiB) |
| ---: | ---: | ---: |
| 0 | 2.75 | 2.75 |
| 24 | 8.00 | 2.75 |
| 48 | 12.38 | 2.75 |
| 72 | 17.69 | 2.75 |
| 96 | 21.88 | 2.75 |
| 119 | 26.56 | 2.75 |

All 120 frames matched on macOS arm64. The absolute sizes depend on the input, compiler and allocator. The native and WASI SIMD render suites also preserved all 1,476 image hashes and HyAB results on each target.
