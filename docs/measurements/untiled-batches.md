---
type: Measurement
title: Untiled fills and lines on WebGPU
status: stable
---

# Untiled fills and lines on WebGPU

A prototype drew polygons and lines in the coordinates of a projected CRS without cutting them into tiles. With 100,000 polygons in view, a pan prepared no new vertices and moving one polygon sent 740 bytes. The same view took 213–217 ms per pan through tiles. This answers the first check of [source abstraction](../issues/source-abstraction.md#prototypes). The original results below describe an earlier experiment. The current example and tests exercise the follow-up implementation.

## CPU replay

The Rust entry points are `Renderer::set_batch`, `edit_batch` and `remove_batch`. On standard Wasm, `renderer_batch` accepts the same JSON snapshots, streamed parts and revisioned edits as `renderer_gpu_batch`. It returns a four-byte little-endian revision in the output buffer on success. An attached batch replaces the visible geometry of a GeoJSON source until detached. An empty FeatureCollection avoids retaining an unused base dataset.

```sh
pnpm build:wasm
node scripts/bench-cpu-batch.mjs packages/ml2drender/wasm/ml2drender_wasm.wasm 100000
cargo test -p ml2d-render --lib batch::tests
```

The replay streams squares in EPSG:6677 in pages of 1,024, draws a 512 × 512 view, moves and recolors one square, then checks every output byte against a fresh renderer. The reported linear memory is the size reached by that Wasm instance. It excludes the JS heap and concurrent requests. The Rust tests also cover picking on the displayed frame, a rotated view and 600 dpi output at a fixed logical size.

Both paths support solid fills, lines, circles and point symbols. They reject patterns, dashes, gradients, translated layers, fill, line and circle sort keys, rounded fill corners and line offsets with picking.

Circles and point symbols use explicit `Point` or `MultiPoint` anchors. Layout runs on projected coordinates in CSS pixels. Batch and tiled labels share glyph requests and collision placement. A hit returns the original coordinates of the entire feature. Batch symbols move immediately on edits and camera changes. They skip tile label fades to keep old screen anchors out of the new view. Line placement and automatic polygon anchors are outside this path. Glyph collection scans the batch and placement runs at each view, so the polygon transfer figures below do not describe label costs.

The CPU reports unsupported visible layers as render errors. The GPU frame lists skipped layers. The browser comparison checks pixel differences and ordered hits across camera changes and edits.

## Replay the projected batch experiment

The WebGPU path is opt-in under `gpu-prototype`. It uses ordered chunks of 4,096 slots, a grid for picking and camera-relative integer coordinates in the shader. A snapshot returns a revision. A patch names that revision, replaces features in place, appends new IDs and removes old ones. A stale or malformed patch fails before any changes take effect. The host can resynchronize with a full snapshot. Frame preparation still visits chunks. Moving far enough to change the origin, growing a buffer or compacting deleted slots can require larger writes.

Run these commands from the repository root. The browser test uses Chrome with WebGPU.

```sh
cargo run --locked -p ml2d-render --profile native --features gpu-prototype --example measure_batch -- batch 40000
target/native/examples/measure_batch tiled 40000
cargo test -p ml2d-render --features gpu-prototype --lib gpu::tests::batches
pnpm --filter demo-webgpu-prototype build:wasm
node docs/measurements/untiled-memory.mjs 40000 128
pnpm --filter demo-webgpu-prototype test:batch
```

### Memory during import and the first frame

The [Node probe](untiled-memory.mjs) takes a feature count, a Wasm memory limit in MiB, an optional path to a WebGPU Wasm module and an optional number of additional edits (default 1,000). It uses the same JSON bridge as the browser prototype. The test prepares frames with queries enabled and checks the transfer sizes for a pan and repeated single-feature edits across chunks. It needs no GPU. CI exercises the 40,000 polygon case.

On 2027-01-02 with Node 26.13.0, the first version of the experimental batch bridge reached 205.19 MiB of Wasm memory importing 40,000 polygons. It trapped with a 128 MiB limit. Decoding one feature at a time reduced that to 47.94 MiB at import and 84.75 MiB through presentation preparation. That version still built the entire feature array, a JSON string and a contiguous copy of each GPU frame in JavaScript.

The current probe generates one parcel at a time. The bridge sends pages of 256 features. Only a successful commit replaces the active snapshot. The host reads each upload directly from Wasm before releasing the frame. For the 40,000 polygon case all 1,003 command frames matched the previous bridge byte for byte. Wasm memory stayed constant after the first frame in all three runs. Each edit changes one radius while preserving the number of vertices.

| Polygons | After import, MiB | Through 1,001 edits, MiB | Pan payload | Largest edit payload |
| ---: | ---: | ---: | ---: | ---: |
| 40,000 | 31.50 | 84.31 | 0 B | 740 B |
| 50,000 | 38.31 | 104.31 | 0 B | 740 B |
| 60,000 | 47.31 | 126.31 | 0 B | 740 B |

These are sizes of the imported WebAssembly memory with a maximum of 128 MiB. The 60,000 polygon run leaves little room even within Wasm. Changing polygon complexity, retaining an older selection index or replacing a live snapshot can raise the peak.

### Host memory and direct upload

Samples from `process.memoryUsage()` for 40,000 polygons are in MiB. The earlier run retained an array of all features during import and joined the frame in JS. The current probe uses an iterable and inspects borrowed byte ranges during the upload callback. Measurements vary with garbage collection. Each row is one observation, not a process peak.

| Phase | Earlier JS heap | Current JS heap | Earlier ArrayBuffers | Current ArrayBuffers |
| --- | ---: | ---: | ---: | ---: |
| Snapshot accepted | 66.16 | 11.36 | 16.45 | 0.79 |
| First frame available | 66.28 | 11.84 | 44.85 | 0.79 |

In a separate run with 20,000 additional edits, Wasm remained at 84.31 MiB. Node resident memory measured 191.86 MiB at the first frame, 257.11 MiB after 1,000 edits and 211.61 MiB after 20,000 edits. Resident memory includes Node and its runtime. The probe does not allocate a GPU device. These measurements cannot establish a safe feature count for a Cloudflare Worker.

### Native memory

The native example starts with parsed input. At 40,000 polygons, peak allocations reached 33.6 MiB through setup and 86.9 MiB through frame preparation. The native export now reserves the exact byte count before joining frame parts. This reduced its overall peak from 133.2 to 115.4 MiB for batches and from 446.0 to 399.6 MiB for projected tiles. The Wasm bridge already hands the parts to JavaScript separately.

### Native timings before the memory changes

Two runs on 2027-01-02 used the same 40,000 polygons with the changes through `125439c0` and the local prototype. Projected tiles used the main branch implementation. Timing ranges show the two medians over 15 samples. Other builds were running, so use the payloads for comparison.

| Path | Pan ms | Edit one ms | Next frame ms | Payload after one edit | Payload after 400 edits | Peak MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Untiled | 0.02–0.03 | 0.005–0.010 | 0.03–0.06 | 740 B | 1,339,980 B | 133.2 |
| Projected tiles | 257–358 | 0.410–0.413 | 195–415 | 40,720,296 B | 41,177,864 B | 446.0 |

The native peak measures additional allocations from renderer construction through serialization of the first frame. The caller already holds the input. Copying that array inside the measurement previously inflated the untiled peak to 181.6 MiB. At 30,000 polygons the same test measured 112.1 MiB and sent 740 bytes after one edit. These figures exclude host and GPU memory and cannot establish a safe feature count for a 128 MiB worker.

The browser fixture sandwiches the batch between two ordinary tiled layers. With a 300-feature batch the edited frame sent 2,106,668 bytes across all layers. The 1024 × 1024 image matched a fresh batch byte for byte. Against the tiled CPU image, 270 pixels differed by more than 32 levels in at least one RGB channel. All six frames drew every layer.

## Original method

The base was [`179252bf`](https://github.com/MIERUNE/ml2drender/commit/179252bf), measured on 2027-01-01 on an Apple silicon Mac. The native release build had LTO turned off and the `gpu-prototype` feature on.

The data is a grid of polygons with nine corners each, 12 m across and 15 m apart, in a Transverse Mercator CRS with the parameters of EPSG:6677. One fill layer with a data-driven color and one 1.5 px line layer draw it in a 1024 × 1024 view that shows everything. Queries are on. Times are medians of 15 runs and a range covers repeated runs.

The two tiled columns give the core the same polygons as inline GeoJSON in longitude and latitude. One draws them in the projected view and the other in Web Mercator. Their frames were byte-identical to those of the base revision.

Times cover the preparation of a frame on the CPU. They leave out the upload, drawing on the GPU and presentation, so they are not input latency.

## Original results

| 100,000 polygons | Untiled | Tiles, projected view | Tiles, Web Mercator |
| --- | ---: | ---: | ---: |
| First frame | 77–79 ms | 397–411 ms | 161–169 ms |
| First frame, bytes | 74,450,288 | 88,662,660 | 69,619,172 |
| Pan | 0.01–0.02 ms | 213–217 ms | 43–46 ms |
| Pan, bytes | 0 | 88,562,196 | 0 |
| Frame after moving one polygon | 0.02 ms | 232–238 ms | 0.26 ms |
| The same, bytes | 740 | 88,096,692 | 680 |
| Query at a point | 0.39–0.56 ms | 0.06 ms | 0.15–0.17 ms |
| Memory held | 84.5 MiB | 425.6 MiB | 509.3 MiB |

| 10,000 polygons | Untiled | Tiles, projected view | Tiles, Web Mercator |
| --- | ---: | ---: | ---: |
| First frame | 10.8 ms, 7.4 MB | 48 ms, 13.1 MB | 28 ms, 15.7 MB |
| Pan | 0.01 ms, 0 B | 32 ms, 12.6 MB | 5.7 ms, 0 B |
| Frame after moving one polygon | 740 B | 35 ms, 11.4 MB | 740 B |
| Memory held | 8.8 MiB | 53.8 MiB | 72.2 MiB |

The edit sends the same number of bytes at both sizes. Point queries scan every feature and grow with the collection.

Edits through tiles in Web Mercator are already small. The gain is largest in a projected view, where tiles are placed in output pixels and rebuilt whenever the camera moves.

## What the renderer needed

- **Three separate parts.** The data holds features with their IDs and revisions. The mesh holds vertices relative to an origin in the CRS. The placement turns the mesh into the view. A camera move changes only the placement.
- **No change to the frame format or the TypeScript executor.** A batch fills the tile address of a mesh with a placeholder.
- **Rebuilds.** The mesh is built again after a change to the filter, to line joins, caps or their limits, to the origin, and to the integer zoom or global state if one of those reads it. Color, opacity, width, gap, blur, offset, feature state and the camera do not rebuild it. The first use of `fill-outline-color` does, because it adds a channel.
- **Nearly duplicated code.** Detecting changes and evaluating paint look almost the same for tiles and batches, and could be shared.

## Correctness

- After each of 60 random edits in six seeded runs, vertices were within 0.01 px of a fresh renderer and ordered hits were equal.
- In Chrome, 512 × 512 pictures were compared with the CPU renderer's tiled picture, drawing only polygons. Between 14 and 274 pixels differed by more than 32 levels, against 3 to 117 for the tiled WebGPU picture. In enlarged samples they were single pixels along edges. Why there are more of them was not investigated.
- A fill layer closes and fills a LineString, as in MapLibre. The first version left these out, and only the comparison with the CPU renderer showed it. Tiles cut an open line before closing it, which fills a different area at close zoom. The untiled picture is the right one there.

The CPU render tests were not run, since the drawing code of the CPU renderer did not change.

## Limits of the original prototype

| Distance from the origin | Largest error at 66 px per meter |
| ---: | ---: |
| 500 m | 0.004 px |
| 4 km | 0.03 px |
| 30 km | 0.125 px |

- **Wide data needs several origins.** GPU positions are `f32`, so the error grows with the distance from the origin.
- **Many moved features.** After 64 features have outgrown their place in the buffers, the whole mesh is sent again, about 74 MB at 100,000 polygons.
- **Refused with a reason.** These are a CRS other than that of the view, sort keys, patterns, dashes, gradients, translation, rounded corners, a view that is both turned and stretched, `line-offset` with queries on, and filters that read the geometry.
- **Original experiment.** The [parcel example](../../examples/parcels) now exercises point labels through `MapSession`.
