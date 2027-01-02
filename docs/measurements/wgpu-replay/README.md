---
type: Measurement
title: Native Metal replay
status: stable
---

# Native Metal replay

A Rust host reads the private frame from `Renderer::gpu_frame` and runs the browser's [fill and line shaders](../../../packages/ml2drender/src/webgpu/map-shaders.ts) through wgpu. Node loads the WGSL strings directly from the TypeScript module. The host uses the vertex and index buffers, shade tables, transforms and draw ranges from the frame.

On 2027-01-02, the 512 × 512 fixture on Apple M4 Pro (Metal) ran six frames. The host applied the color update in frame 1 without drawing it, then changed the line width, changed opacity twice and drew the final frame again. Payload sizes were 812, 4, 16, 16, 4 and 0 bytes. Four of the five images matched a fresh CPU render after premultiplication in all 262,144 pixels. In the translucent frame 552 pixels differed by at most one level per channel. The test accepts one level of rounding per channel. A missing scale in word 26 of the view uniform initially changed 1,776 pixels. Even a full-resolution view needs a scale of one.

To reproduce the measurement, use [the measured revision](https://github.com/MIERUNE/ml2drender/commit/a16a47d5b) on a Mac with a Metal device and Node with TypeScript support. Run the command at the repository root. The standalone workspace locks `ml-style-vm` at 0.2.4. Later renderer sources that require 0.2.5 (including [#935](https://github.com/MIERUNE/ml2drender/pull/935)) also need a compatible replay lockfile.

```sh
CARGO_TARGET_DIR=target/replay cargo run --locked --manifest-path docs/measurements/wgpu-replay/Cargo.toml
```

This standalone workspace keeps native graphics dependencies out of the renderer. The fixture exercises a single unrotated tile, one paint class per channel and incremental paint writes. It does not cover changes to geometry, masks, symbols, terrain, presentation or timing. Keep the frame format private.
