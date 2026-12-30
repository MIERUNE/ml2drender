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

`Renderer::gpu_frame` (Cargo feature `gpu-prototype`) returns draws, the bytes that changed and a hit index. [The executor](src/executor.ts) queues prepared frames. Presenting applies their writes in order, draws the newest one and switches the hits in the same synchronous step.

Each fill bucket has a revision and logs which features changed. The frame asks for the changes since the revision it last used, and reads only those features to update triangles, colors and hits. Asking does not clear the log, so a frame that fails loses nothing and several consumers can follow one bucket. A bucket that was built again has a new generation. The frame then compares a 64-bit hash for each feature and uploads those that differ.

Each feature has a class, and each class a color. With one opacity for the layer, a `match` or `step` on a property or the ID gives the classes, and a single color is one class. A new palette or opacity then uploads a few colors. Otherwise every feature is its own class. Feature states log which features changed too, so a hover evaluates only those.

The core keeps no copy of the geometry it sent, only each feature's place, hash, class and color. A feature that outgrows its place moves the tile to a new mesh, with twice the room for that feature.

It accepts an opaque background and solid fills with `fill-antialias: false` in a north-up Mercator view. Anything else returns the reason, and the host renders on the CPU.

## Result

[The test](tests/drag.test.ts) drags the middle of three overlapping translucent parcels where four tiles meet. Each presented state was compared with a fresh CPU render. On an Apple M4 Pro no channel differed by more than one step of 255, and ordered hits matched at ten points. A comparison with the previous scene found 1,055 to 32,015 different pixels, so the check can fail. Moving a corner among 8,000 parcels uploaded 336 bytes, one parcel in each of four tiles, out of 478,932. Sorted parcels, whose buckets are always built again, uploaded as little. A pan across the same tiles uploaded no geometry. Cancelling, a rejected batch and a frame that was prepared but never shown also matched. [Core tests](../../crates/core/src/gpu/tests.rs) compare triangles, colors and hits with a new renderer after 150 random steps of edits, insertions, removals, paint changes, pans and failed frames.

Milliseconds to apply a change and prepare its frame in Chrome, with hits. Each cell is the mean of 101 changes, in two alternating runs of each version. Before is commit `8eb13e43`, which built the edited tiles again and compared every feature.

| Change | Features | Before | After |
| --- | ---: | ---: | ---: |
| Move a corner | 10,000 | 1.46–1.48 | 0.05 |
| | 100,000 | 14.1–14.5 | 0.03 |
| Add or remove a corner | 10,000 | 1.47–1.49 | 0.04–0.05 |
| | 100,000 | 15.3 | 0.03–0.04 |
| Pan by a pixel | 10,000 | 0.84–0.85 | 0.19–0.20 |
| | 100,000 | 7.8–8.1 | 1.5–1.7 |

A paint edit is compared with commit `9ff92db0`, which discarded the geometry when colors vary by feature. The edit changes a constant opacity. Each cell is the mean of 21 changes, in two alternating runs.

| Change | Features | Before | After |
| --- | ---: | ---: | ---: |
| Paint edit | 10,000 | 1.85–1.92 | 0.55–0.56 |
| | 100,000 | 16.3–18.0 | 4.6–4.8 |

The next table starts from commit `7e0af8ca`, which kept the geometry but evaluated all colors, with ml-style-vm 0.2.2. The rows marked * start from a version that already had classes for `match` and `step`. After uses the classes and the log of feature states, with ml-style-vm 0.2.3.

| Change among 100,000 features | Before | After | Uploaded after |
| --- | ---: | ---: | ---: |
| Opacity of a `match` | 4.8–4.9 | 0.03–0.07 | 256 bytes |
| A color of a `match` | 4.7–4.9 | 0.03–0.07 | 64 bytes |
| Opacity of a single color * | 0.52–0.55 | 0.03–0.06 | 64 bytes |
| Hover by `feature-state` * | 5.2–5.3 | 0.11–0.16 | 128 bytes |
| A color of an `interpolate` | 5.2–5.4 | 3.1–3.5 | 921,792 bytes |

The features spread over sixteen times the area of the view. After such an edit, upload and submission took less than the 0.1 ms steps of the browser clock, and the GPU was idle within about 0.6 ms. Adding a corner uploaded 5.8 MB before and 576 bytes after. The rest of a pan is the hit index: without hits it took 0.03 ms or less.

With 1,000 features a tile has too few to be patched, and moving a corner still takes 0.3 ms. An `interpolate` still evaluates every color, even when only the opacity changes.

This is one machine. The numbers include neither the session, which looks for the change in the whole collection when it is not told, nor input latency and presentation. To repeat them, run the test. For the old version, check out that commit elsewhere, copy its Wasm into `public` and leave out `recolor`, which it rejects during a paint transition.

## Mismatches

| Core today | What the prototype did | Suggested next step |
| --- | --- | --- |
| **An edit discarded the tile's bucket.** Nothing said which features changed. | Solved for fills in source order: buckets are patched and report changes by revision. | Do the same for lines, and for sorted fills. |
| **A paint edit discarded geometry** when colors vary by feature. | Solved for fills and lines: the bucket stays unless the edit needs other data or changes its shape. Classes avoid evaluating discrete colors again. | Keep the opacity apart from the colors, so that it does not evaluate an `interpolate`. |
| **Hits belong to a camera.** They are stored in output pixels. | An edit replaces only its own hits. A pan indexes the view again. | Index hits when they are first asked for, as the CPU path does, or store them by tile. |
| **A frame assumes that its predecessor was consumed.** Skipping one is harmless when pixels are complete, but not when a frame is a difference. | The executor keeps every prepared frame and applies skipped ones before the next. | Put a revision on uploads and let the consumer acknowledge it, so that a lost device or a long queue leads to a full upload. |
| **Retained buffers and prepared frames conflict.** Uploading early would redraw the old frame with new geometry while its hits stayed old. | Uploads wait until presentation. | Keep this rule in the session contract. Measure the cost of a large first upload. |
| **Triangles are built on demand behind `RefCell`, with `usize` indices and `f64` points relative to each polygon.** | Converts the changed features to `f32` positions and `u32` indices. | Leave the CPU format alone. |
| **Paint is evaluated while drawing.** | Keeps evaluated colors until the paint plan, or a zoom or state that it reads, changes. | Share this rule with the other layer types. |
| **Tile clipping is a pixel mask.** | Uses scissor rectangles, so a rotated view is unsupported. | Add a stencil or clip in the shader. |
| **Fill antialiasing is a one-pixel outline drawn after the interior,** on by default. | Unsupported. | Draw outlines as lines, or accept a tolerance with multisampling. Needed before most real styles work. |
| **Old tiles are evicted while rendering.** | Never evicts them, so a long session keeps growing. | Move eviction to frame preparation. |

The retained CPU frame also collects dirty rectangles that this path never reads. Rendering on the CPU after GPU frames still matched a fresh render.
