# WebGPU fill prototype

A bounded experiment that draws solid fills with WebGPU and carries an edit through upload, presentation and picking. Its purpose is to find where the renderer's data does not suit a second consumer. The code may be discarded. The frame format is private and the CPU renderer is unchanged.

```sh
pnpm install
pnpm --filter demo-webgpu-prototype build:wasm
pnpm --filter demo-webgpu-prototype dev    # drag a corner of the blue parcel
pnpm --filter demo-webgpu-prototype test   # needs Chrome with WebGPU
```

`loadCore(url, memoryLimit)` lets Wasm memory grow up to 512 MiB by default. Pass a limit in bytes to override it. GPU buffers and JavaScript allocations have separate budgets.

## How it works

`Renderer::gpu_frame` (Cargo feature `gpu-prototype`) prepares tiles, evaluates paint, triangulates and compares the result with the meshes it sent before. It returns draws, the changed bytes and a hit index. [The executor](src/executor.ts) queues prepared frames. Presenting applies their writes in order, draws the newest one and switches the hits in the same synchronous step.

It accepts an opaque background and solid fills with `fill-antialias: false` in a north-up Mercator view. Anything else returns the reason, and the host renders on the CPU.

## Result

[The test](tests/drag.test.ts) drags the middle of three overlapping translucent parcels where four tiles meet. Each presented state was compared with a fresh CPU render. On an Apple M4 Pro no channel differed by more than one step of 255, and ordered hits matched at ten points. A comparison with the previous scene found 1,055 to 32,015 different pixels, so the check can fail. Moving a corner uploaded 240 bytes, five vertices in each of four tiles, out of 129,984. A pan across the same tiles uploaded no geometry. Cancelling, a rejected batch and a frame that was prepared but never shown also matched.

Medians of 21 edits in milliseconds, with hits:

| Features | Apply edit | Prepare | Upload and submit | Until the GPU is idle |
| ---: | ---: | ---: | ---: | ---: |
| 1,000 | 0.1 | 0.3 | 0.1 | 0.4 |
| 10,000 | 0.1 | 1.7 | 0.1 | 0.6 |
| 100,000 | 0.8 | 16.6 | 0.4 | 1.0 |

The features spread over sixteen times the area of the view. The browser clock is coarse, so treat values near 0.1 as an upper bound. Without hits, 100,000 features took 14.8 ms to prepare. This is one run on one machine and measures neither input latency nor presentation.

## Mismatches

| Core today | What the prototype did | Suggested next step |
| --- | --- | --- |
| **An edit discards the tile's bucket.** Nothing says which features changed. | Rebuilds the tile, then compares every feature with a copy of the last upload. The upload is small but preparation grows with the tile, and the copy doubles mesh memory. | [Replace geometry by feature](../../docs/issues/spatial-invalidation.md) and report the changed ranges. The CPU renderer benefits too. |
| **Hits are patched only through the retained CPU frame.** | Rebuilds the hit index of the view for every frame. | Separate the hit index and its patches from retained pixels. |
| **A frame assumes that its predecessor was consumed.** Skipping one is harmless when pixels are complete, but not when a frame is a difference. | The executor keeps every prepared frame and applies skipped ones before the next. | Put a revision on uploads and let the consumer acknowledge it, so that a lost device or a long queue leads to a full upload. |
| **Retained buffers and prepared frames conflict.** Uploading early would redraw the old frame with new geometry while its hits stayed old. | Uploads wait until presentation. | Keep this rule in the session contract. Measure the cost of a large first upload. |
| **Triangles are built on demand behind `RefCell`, with `usize` indices and `f64` points relative to each polygon.** | Copies to `f32` positions and `u32` indices for each mesh. | Leave the CPU format alone. Convert only changed features once ranges are known. |
| **Paint is evaluated while drawing,** and constant paint merges features into one group. | Evaluates every feature again for each frame. A color per feature keeps vertices untouched when paint changes. | Reuse evaluated paint while its inputs are unchanged. |
| **Tile clipping is a pixel mask.** | Uses scissor rectangles, so a rotated view is unsupported. | Add a stencil or clip in the shader. |
| **Fill antialiasing is a one-pixel outline drawn after the interior,** on by default. | Unsupported. | Draw outlines as lines, or accept a tolerance with multisampling. Needed before most real styles work. |
| **Old tiles are evicted while rendering.** | Never evicts them, so a long session keeps growing. | Move eviction to frame preparation. |

The retained CPU frame also collects dirty rectangles that this path never reads. Rendering on the CPU after GPU frames still matched a fresh render.
