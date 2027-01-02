---
type: Guide
title: What to work on next
---

# What to work on next

The renderer can draw more than its public API can ask for. Both backends tilt maps and draw buildings and terrain, yet a map session cannot tilt, and shows buildings only on WebGPU and terrain not at all. A projected map can be edited from its original coordinates, but the last steps of that workflow are still missing. So for now, finish these paths before adding new kinds of data or output.

This guide sets the order across the [open issues](issues/README.md). Each issue keeps its own details and next check. [Why ml2drender](vision.md) explains the goals behind the order.

## Where the renderer is ahead of the API

Checked on 2027-01-03 at `28125bad6`.

| Capability | In the core | Through the public API |
| --- | --- | --- |
| Pitch | 0–85° on both backends | Still images in JavaScript, Python and Swift. Sessions draw with pitch 0 and report a diagnostic. |
| Roll | Both backends | None |
| Buildings | Both backends | WebGPU sessions. The standard CPU module skips them until [#934](https://github.com/MIERUNE/ml2drender/pull/934) lands. |
| Terrain | Both backends, up to 60° | Sessions hand styles with terrain to the CPU, whose standard build does not draw it |
| Data in the units of a projected CRS | Polygons, lines, points and labels on both backends | Sessions and independent images |
| Rasters on a projected grid | [CPU prototype](measurements/raster-windows.md) | None |

## Focus

### 1. Projected editing, from the source data to the printed map

This is the workflow that needs everything ml2drender has: the original coordinates of a national grid, drawing straight into that grid, clicks that match the picture, and a server image that matches the screen. [examples/parcels](../examples/parcels/README.md) covers it from a drag to a print.

- Answer [which vertices are near a point](issues/editing-candidates.md) from the presented frame, then edges.
- Move single vertices of a feature without sending the whole feature again.
- Complete the [columnar input](issues/source-abstraction.md) for large collections that [#1041](https://github.com/MIERUNE/ml2drender/pull/1041) starts behind a Cargo feature. Points, multipolygons and the bindings are still missing. Keep to this one format, since a second would double the work in every binding.
- Draw [orthophotos as raster windows](issues/source-abstraction.md#what-a-raster-window-needs), also on WebGPU.

It is done when the example passes the checks in [ADR 0010](decisions/0010-interactive-editing.md#before-adoption) and [ADR 0008](decisions/0008-source-access.md) can be accepted, with a drag measured in a browser from input to the presented frame.

### 2. Map sessions that reach what both backends draw

Pass [pitch, roll, buildings and terrain](issues/interactive-map-roadmap.md) through `MapSession` and `createBrowserMap`. Sessions have to keep their promises while tilted: clicks hit the frame on screen, `project` and `unproject` agree with it, and a fallback from WebGPU to the CPU shows the same map.

Keep the two backends in agreement as well. The GL JS render tests run on WebGPU only by hand, and the merge queue skips the macOS job that compares the backends, so a change can break one of them unnoticed.

It is done when one style with buildings and terrain can be tilted, clicked and edited in a session on either backend, and CI notices when they drift apart.

### 3. A smaller standard module

The standard Wasm module grows with the style specification, and that is accepted. It was 2.11 MB after gzip at `8ecdba2e6`. Buildings take it to about 2.26 MB, and a draft that also had terrain and roll measured 2.35 MB. Make up for it by removing bytes elsewhere, without slowing down flat maps or changing their pictures.

- Start from a fresh list of the [largest functions](measurements/wasm-functions.md). Look for code that the compiler repeats for each caller, and for cold code that is inlined into hot code.
- Compiling everything for size is not an option. It saved a fifth of the bytes and made [every benchmark about 22% slower](measurements/integration/renderer-wasm-size.md#rendering-cost-of-size-optimization).
- Start other data formats, outputs and extensions outside the standard module, behind a Cargo feature or in an [optional module](issues/wasm-modules.md). Move one in when its use justifies the bytes.

A large picture must still fit in the 128 MiB of a serverless worker. Measure that with buildings and shadows, since those pictures come closest to the limit.

### 4. Browser tests without WebGL

[`@ml2d/testing`](issues/testing-package.md) helps applications that will never switch their renderer, and each of them also checks ours against GL JS. What remains is to fetch each resource once in `settled` mode and to try the package on a real application.

## Next

These are worth doing, but each opens a new front. Start one when somebody needs its result, or when the focus above leaves room.

- **[SVG](issues/svg-export.md) and [glTF](issues/rendering-backends.md#candidate-gltf-export) export.** Both need whole shapes instead of tile pieces. Write [that step](issues/rendering-backends.md#join-tile-pieces-for-export) once, starting with lines.
- **[Custom layers](issues/wasm-modules.md#could-an-application-supply-a-custom-layer).** Try a second kind of layer and WebGPU before fixing the interface.
- **[MLT tiles and other gaps in the style specification](issues/experimental-style-extensions.md).**
- **[Zoom on phones](issues/cpu-gpu-speed-and-memory.md).** Measure a WebGPU session on a real phone before optimizing anything.

## Later

[Layer grouping](issues/layer-grouping.md), [hierarchical sources](issues/source-abstraction.md#hierarchical-sources) such as 3D Tiles, [spatial indexes](issues/spatial-indexes.md) and the [terminal map](issues/rendering-backends.md#first-experiment--a-terminal-map) wait for a use that the current design cannot serve. Steady frame rates on the CPU are not a goal. Speed there matters for still images and tiles.

## Keeping this guide useful

Change the order when a focus is done or a measurement contradicts it, and remove what has landed. Progress belongs in the issues. If this guide needs an edit for every merged pull request, it has become too detailed.
