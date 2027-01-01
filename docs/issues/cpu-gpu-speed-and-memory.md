---
type: Issue
title: CPU and GPU speed and memory optimization roadmap
status: draft
---

# CPU and GPU speed and memory optimization roadmap

Which optimization should come next, and what should it be checked against? The [zoom replay](../measurements/zoom-response.md) points to the drawing passes. The [memory replay](../measurements/tile-cache-budget.md) shows how one slow request can keep tiles from later draws alive. Both measure [main at `17cae3e7`](https://github.com/MIERUNE/ml2drender/commit/17cae3e7aa966c6157b215598f1191dba7765892).

The [full record at `45823e88`](https://github.com/MIERUNE/ml2drender/blob/45823e88/docs/issues/cpu-gpu-speed-and-memory.md) lists the optimization items A1–A7, B1–B8, G1–G8 and H1–H8, the costs that motivated them and the integration checks that passed. All of them have landed, except that translucent nearest-neighbor rasters stay on the general path after a benchmark. The ones it still calls planned arrived in [#848](https://github.com/MIERUNE/ml2drender/pull/848), [#851](https://github.com/MIERUNE/ml2drender/pull/851), [#853](https://github.com/MIERUNE/ml2drender/pull/853), [#858](https://github.com/MIERUNE/ml2drender/pull/858), [#860](https://github.com/MIERUNE/ml2drender/pull/860) and [#862](https://github.com/MIERUNE/ml2drender/pull/862). GPU execution time was not measured for the last four.

## Which optimization to try next

Apply the [renderer priorities](../vision.md#what-to-optimize) to the experiments below. For zoom and edit latency, investigate WebGPU and work shared with still-image rendering first. Keep existing interactive CPU behavior correct. Prioritize CPU changes that reduce time per image or peak memory for still images and tiles at the same quality.

For example, processing building shadows and ambient occlusion in strips reduces peak memory for a single image and also helps continuous CPU rendering. Defer CPU work specific to camera motion, such as tracking dirty rectangles for shadows or switching AO quality during a pan.

| Priority | Evidence | Next experiment |
| --- | --- | --- |
| 1. Zoom response | [Phone profile](../measurements/zoom-response.md) zoom-out p95 was 167.2 ms against 29.8 ms for GL JS in Tokyo and 105.5 against 33.1 ms in Berlin. The worker showed 24 and 27 positions out of 60. Drawing took about 90–92% of the measured Wasm time. | Separate bucket construction from drawing prepared fills, lines and symbols. Replay the same cameras on WebGPU and compare p95, positions shown, final pixels and ordered hits. Check the effect on still tiles before changing shared code. |
| 2. First visit | [#622](https://github.com/MIERUNE/ml2drender/pull/622) is merged. The default Wasm module at `17cae3e7` is 1,854,877 B gzipped. The [browser comparison](../measurements/zoom-response.md) starts after the code download. | Compare [optional modules](wasm-modules.md) against this smaller build. Include download, first paint, first projection and encoding, warm draws and peak memory. Verify pixels and encoded bytes. |
| 3. Cluster time and memory | [#807](https://github.com/MIERUNE/ml2drender/pull/807) and [#811](https://github.com/MIERUNE/ml2drender/pull/811) are merged. [Indexing 150,000 points](../measurements/tile-cache-budget.md#geojson-source-indexing) took 91.25 MiB at `17cae3e7` versus 155.94 MiB at `8cedbaa2`. Pixels and sampled queries matched in all seven cases. | Measure latency and memory through the first drawn frame on the same inputs under a host memory limit. Check reductions and queries at the cluster radius boundary. |
| 4. Interactive edits | [#721](https://github.com/MIERUNE/ml2drender/pull/721) incorporated the fill patch from [#674](https://github.com/MIERUNE/ml2drender/pull/674), including the [small-neighbor test](../../crates/core/src/edits/fill_patch_tests.rs). The draft is closed. | Drag a polygon through a tile boundary and behind an opaque cover, then undo. Measure [rebuild frequency and time to presentation](spatial-invalidation.md#edits-inside-a-large-collection) with queries on and off. |
| 5. GPU uploads | [#810](https://github.com/MIERUNE/ml2drender/pull/810) reports 20,400 to 14,288 bytes for a building edit but six to eight writes. Its separate CPU comparison also includes [#791](https://github.com/MIERUNE/ml2drender/pull/791). | Compare on one base after #791. Report CPU time, writes, peak Wasm, JS and GPU memory and p95 input response together. Compare ordered hits with a fresh frame after a boundary edit. |

## Checks to add

- **Projected sessions.** Keep two cases from the local replay in the [session suite](../../packages/ml2drender/tests/projected-session.ts). Both passed on Wasm, Node and the worker proxy at `17cae3e7`.
  - Use the same `360°` grid with [#813](https://github.com/MIERUNE/ml2drender/pull/813)'s EPSG:4326 and the explicit geographic PROJJSON. Center a 200 × 100 CSS px view at [10°, 60°] at zoom 3 and 1.5× density. Draw a four-pixel line with a 16 px offset from [5°, 60°] to [15°, 60°] with `minzoom: 3`. At x = 100 the line must be picked at y = 66 and missed at y = 56⅓. Match the independent renderer's pixels. Prepare zoom 2.99. The visible frame must keep its hit until presentation and lose it afterwards.
  - With `minzoom: 14`, compare the EPSG:3857 tiles `14/1331/6455` and `14/1332/6455` with sessions centered on the same 512 px squares. Repeat on a grid whose extent is larger by a factor of 1.00000001, which hides the layer. Comparing only neighboring tiles would miss a layer hidden on both sides.
- **The same cases on WebGPU.** The road in the [projected layer test](../../examples/webgpu-prototype/tests/harness.ts) has width but no offset. Require the expected hit and miss on the WebGPU frame and visible pixels on both sides of the tile boundary. Run again after switching back from an explicit CRS.
- **Terrain and roofs.** Check occlusion and hit order across a hill and a roof, including a camera change back to a flat view.
- **Heatmap reuse.** The `heatCache` test calls `present()`. Cover the `change()` path as well, with pixels, upload bytes and density passes after skipped frames and failed uploads.
- **Default build.** Keep the 2D core covered without `cpu-extrusion`, separately from the shared roof and lighting code.
- **Conformance figures.** Refresh the headline, table, build labels and skip counts in the [README](../../README.md#conformance) together from one revision.

The [`webgpu` job](../../.github/workflows/build.yml) runs the browser suite on a Mac for pull requests and on main since [#859](https://github.com/MIERUNE/ml2drender/pull/859).

See [2D and WebGPU sharing](webgpu-2d-sharing.md) for rules that exist in both renderers and [tile cache budget](tile-cache-budget.md) for the 48 MiB target.
