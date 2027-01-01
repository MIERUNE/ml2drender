---
type: Measurement
title: Raster textures on CPU and WebGPU
status: stable
---

# Raster textures on CPU and WebGPU

Both paths use [the same texture](../../crates/core/src/image.rs) to turn straight RGBA into premultiplied pixels and to select a mip level. A 512 × 512 tile displayed at 256 × 256 needs just one reduction. Previously the first reduction also generated every smaller level through 1 × 1.

| Retained RGBA8 pixels per tile, in bytes | Before | On demand |
| --- | ---: | ---: |
| Original size | 1,048,576 | 1,048,576 |
| Down to 256 × 256 | 1,398,100 | 1,310,720 |
| Down to 128 × 128 | 1,398,100 | 1,376,256 |
| Down to 1 × 1 | 1,398,100 | 1,398,100 |

The renderer keeps intermediate levels. A later request for a smaller image continues from the last level, preserving rounding at every step. The table counts pixel data as reported to the tile cache. It excludes metadata, allocator overhead and GPU memory.

## Measurements

The comparison used `44d50fe7` and the same revision with only `image.rs` changed, on macOS arm64 with Rust 1.100.1 and Node 26.13.0. The largest improvement came from supplying pixels. The SIMD loop now copies blocks of 16 opaque pixels directly and processes four pixels at a time once it sees transparency.

| Backend and input | Supply tiles (µs) | First draw (µs) | Pan (µs) |
| --- | ---: | ---: | ---: |
| CPU, opaque | 20,082 → 1,667 | 1,443 → 1,360 | 316 → 308 |
| CPU, translucent | 20,263 → 2,926 | 10,934 → 10,794 | 9,888 → 9,666 |
| WebGPU, opaque | 20,389 → 1,589 | 1,248 → 971 | 111 → 106 |
| WebGPU, translucent | 20,304 → 2,920 | 1,397 → 949 | 108 → 100 |

Each cell shows the median of three runs. Each run alternated build order for 10 warmups and 41 timed samples, reporting median thread CPU time. The second run reversed the initial order. Tile supply includes resource discovery, copying decoded pixels into Wasm and texture preparation. Draws time only the renderer call. For WebGPU this covers command generation. Network, decoding, copying the result into JS and executing on a GPU are outside the timing. CPU draw and pan times moved in both directions across runs.

At the first frame, the CPU instance used 423 → 409 Wasm pages and the WebGPU instance used 432 → 421 pages. Each page is 64 KiB. Linear memory grows in pages and can reuse earlier allocations, so its size differs from the 1.33 MiB saving in retained pixel data across sixteen tiles.

## Replay

The [Node replay](raster-textures.mjs) uses a 960 × 960 view at zoom 2 with a pixel ratio of 1. It supplies sixteen 512 × 512 tiles with a logical tile size of 256, then pans one degree east within the same tile set. It compares the two CPU images and both WebGPU command streams byte for byte across builds. The first GPU frame uploads sixteen 256 × 256 images. The pan uploads none.

Build each revision with `cargo build --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm --features gpu-prototype` in a separate checkout. Pass both `target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm` paths to `node docs/measurements/raster-textures.mjs`, baseline first. The script uses the checkout's Wasm host, so both builds must use the same frame format as that host.
