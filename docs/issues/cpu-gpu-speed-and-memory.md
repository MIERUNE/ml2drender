---
type: Issue
title: CPU and GPU speed and memory optimization roadmap
status: draft
---

# CPU and GPU speed and memory optimization roadmap

[Main at `17cae3e7`](https://github.com/MIERUNE/ml2drender/commit/17cae3e7aa966c6157b215598f1191dba7765892) includes the three priority fixes from the [review at `b74ec183`](https://github.com/MIERUNE/ml2drender/commit/b74ec183625f1e2e3f79a2a10c213678307cb772). The [zoom replay](../measurements/zoom-response.md) points to the drawing passes. The [memory replay](../measurements/tile-cache-budget.md) shows how one slow request can keep tiles from later draws alive. Both measurements use this revision.

The [Wave 24 replay](../measurements/wave24/README.md) compares builds before and after all 16 Wave 2 items landed, ending at `45823e88`. The integration notes below describe earlier revisions.

## Integration checks

### Projected maps

| Case | Reproduced at `b74ec183` | Verified at `17cae3e7` |
| --- | --- | --- |
| [#808](https://github.com/MIERUNE/ml2drender/pull/808) · offset lines | At 60° N, picking selected a transparent pixel at y = 56⅓ CSS px. The four-pixel line was centered at y = 66 after a 16 px offset. | The line is picked at 66 and missed at 56⅓. The [core regression test](https://github.com/MIERUNE/ml2drender/blob/17cae3e7aa966c6157b215598f1191dba7765892/crates/core/src/query/proptests.rs#L124-L171) also checks a translation and a rotated diagonal. |
| [#812](https://github.com/MIERUNE/ml2drender/pull/812) · adjacent tiles | With `minzoom: 14`, tile `14/1331/6455` evaluated to 13.99999999999949 and hid the layer. Tile `14/1332/6455` evaluated to 14.000000000000039 and showed it. | Both [tiles](https://github.com/MIERUNE/ml2drender/blob/17cae3e7aa966c6157b215598f1191dba7765892/crates/core/src/tests/cameras.rs#L113-L130) show the layer. Increasing the grid extent by a factor of 1.00000001 hides it. |

The [projected session test from #815](https://github.com/MIERUNE/ml2drender/blob/17cae3e7aa966c6157b215598f1191dba7765892/packages/ml2drender/tests/projected-session.ts) passed on Wasm, Node and the worker proxy over a MessageChannel. It checks panning, changing the CRS, rejecting an invalid center and preserving queries on the displayed frame.

Keep two additional checks from the local replay in the session suite. Both passed on all three paths.

- Use the same `360°` grid with [#813](https://github.com/MIERUNE/ml2drender/pull/813)'s EPSG:4326 and the explicit geographic PROJJSON. Center a 200 × 100 CSS px view at [10°, 60°] at zoom 3 and 1.5× density. Draw the offset line from [5°, 60°] to [15°, 60°] with `minzoom: 3`. Match the independent renderer's pixels and query both points above at x = 100. Prepare zoom 2.99. The visible frame must keep its hit until presentation and lose it afterwards.
- Compare both EPSG:3857 tiles above with sessions centered on the same 512 px squares. Repeat on the coarser grid. Comparing only neighboring tiles would miss a layer hidden on both sides.

### Build coverage and memory

- **Test the default and optional features separately.** [#809](https://github.com/MIERUNE/ml2drender/pull/809) landed through [#802](https://github.com/MIERUNE/ml2drender/pull/802). Its [initial CI run](https://github.com/MIERUNE/ml2drender/actions/runs/53003561833) had 24 new upstream failures in native and Wasm. [Enabling `cpu-extrusion` in the CLI](https://github.com/MIERUNE/ml2drender/actions/runs/53005965091) restored those jobs. Keep the default 2D core covered independently of the shared roof and lighting code from [#814](https://github.com/MIERUNE/ml2drender/pull/814).
- **Refresh the conformance figures.** The [earlier main CI run](https://github.com/MIERUNE/ml2drender/actions/runs/53004264028/job/164120836730) recorded 1,485/1,517 default (97.9%, 349 skipped), 1,495/1,521 with `font-faces` (98.3%, 345 skipped) and 11/11 projected snapshots. All 32 default failures were [known](../../crates/cli/tests/known-failures.json). The [README](../../README.md#conformance) quotes 99.0% and 99.4%. Refresh the headline, table, build labels and skip counts together from the same revision.
- **Keep the 48 MiB target for now.** In the [15-source stress test](../measurements/tile-cache-budget.md#peak-wasm-memory-on-a-tokyo-pan), resolving the oldest request after three subsequent draws instead of eleven reduced the Wasm peak from 97.1 to 70.4 MiB with five reloads in both cases. Test [host scheduling and snapshot lifetime](tile-cache-budget.md#next-checks) on real workloads.

### WebGPU integration

The merged code keeps density and ground invalidation together in [`Executor.#upload`](https://github.com/MIERUNE/ml2drender/blob/17cae3e7aa966c6157b215598f1191dba7765892/examples/webgpu-prototype/src/executor.ts). The circle transition test now checks four floats at byte 32 for the retained point's stroke. The screen-space circle row still uses RGBA8.

On `17cae3e7`, 1,056 core tests passed with GPU and scene capture enabled (two benchmark tests ignored), as did all 25 projection tests including the comparison with PROJ. The WebGPU prototype passed type checking, 3 terrain tests and all 86 Chrome tests. A separate local variant ran `heatCache` through both `prepare()` followed by `present()` and `change(core, () => {})`. Both matched fresh pixels exactly. A skipped span or point write triggered one density pass and a color-only edit triggered none.

Add the [browser suite](../../examples/webgpu-prototype/tests/drag.test.ts) to a WebGPU-capable Chrome job alongside the [existing Rust and terrain checks](../../.github/workflows/build.yml). Include the `change()` path in [`heatCache`](../../examples/webgpu-prototype/tests/harness.ts) as well as `present()`. Check pixels, hit order, upload bytes and density passes after skipped frames and failed uploads.

Run the following on a checkout with render fixtures, JavaScript dependencies and Chrome. The optional projection comparison uses PROJ 9.9 or newer.

```sh
cargo test --locked -p ml2d-projection --lib -- --include-ignored
cargo test --locked -p ml2drender --lib --features gpu-prototype,scene-capture
pnpm --filter demo-webgpu-prototype build:wasm
pnpm --filter demo-webgpu-prototype typecheck
pnpm --filter demo-webgpu-prototype test
```

### Checks for the open pull requests

The WebGPU globe from [#819](https://github.com/MIERUNE/ml2drender/pull/819) landed on [main at `6fa20529`](https://github.com/MIERUNE/ml2drender/commit/6fa2052928471777b850dd7f762626a93d6d7851). The reviewed follow-ups include [#820, terrain](https://github.com/MIERUNE/ml2drender/pull/820) and [#821, upright marks](https://github.com/MIERUNE/ml2drender/pull/821). The draft [#830, software perspective](https://github.com/MIERUNE/ml2drender/pull/830) at `f9c02d22` and #821 at `55dfd125` diverged at `e7c5c982`. The two tips have one and 17 commits respectively since that point. Both changed GPU inputs, picking and placement. The draft [#831, WebGPU projected views](https://github.com/MIERUNE/ml2drender/pull/831) at `e3e63153` descends from the reviewed #830.

1. Bring the series onto the same base in dependency order. The [base at `5b3c653b`](https://github.com/MIERUNE/ml2drender/commit/5b3c653b90f91d9f725f06075f9e0bce4ae6a4db) includes [#829](https://github.com/MIERUNE/ml2drender/pull/829), [#817](https://github.com/MIERUNE/ml2drender/pull/817) and [#818](https://github.com/MIERUNE/ml2drender/pull/818). Retest texture reuse, layer dispatch and picking after that reorganization. The test counts above cover the measured main revision only.
2. In #821 and #830, check occlusion and hit order across a hill and a roof, including a camera change back to a flat view. Keep the [software prototype's supported cases](https://github.com/MIERUNE/ml2drender/blob/f9c02d224f79bd612a6be203e59a75edfca546ef/docs/issues/software-perspective.md) explicit.
3. In #831, extend the [projected layer test](https://github.com/MIERUNE/ml2drender/blob/e3e631539a063408f3c7085351f8e97c1bbc3334/examples/webgpu-prototype/tests/harness.ts#L301-L352) with the [offset line and adjacent tiles](#projected-maps). The current road has width but no offset. Require the expected hit and miss on the WebGPU frame and visible pixels on both sides of the tile boundary. Run again after switching back from an explicit CRS.

### Which optimization to try next

Apply the [renderer priorities](../vision.md#what-to-optimize) to the experiments below. For zoom and edit latency, investigate WebGPU and work shared with still-image rendering first. Keep existing interactive CPU behavior correct. Prioritize CPU changes that reduce time per image or peak memory for still images and tiles at the same quality.

For example, processing building shadows and ambient occlusion in strips reduces peak memory for a single image and also helps continuous CPU rendering. Defer CPU work specific to camera motion, such as tracking dirty rectangles for shadows or switching AO quality during a pan.

| Priority | Evidence | Next experiment |
| --- | --- | --- |
| 1. Tile memory | [Basic z14](../measurements/wave24/README.md#cpu-rendering-and-memory) grew from 10.875 to 13.750 MiB at the third tile in two runs. The overall grid peak stayed at 39.125 MiB. | Trace page growth and live allocations at `14/8802/5375` with and without tile retention. Keep all 92 tile outputs identical. |
| 2. Zoom response | [Phone zoom-out p95](../measurements/wave24/README.md#phone-zoom-response) was 163.1 ms against 29.4 ms for GL JS in Tokyo and 85.3 against 26.6 ms in Berlin. The worker showed 24 and 31 positions for 60 inputs. | Run the [WebGPU prototype](../measurements/wave24/README.md#webgpu-frame-costs) with the same input and resource delays. Compare queue wait, frame construction, positions, pixels and ordered hits. |
| 3. CPU regressions | [Paired rechecks](../measurements/wave24/README.md#cpu-rendering-and-memory) showed +13.7% for globe translucent fills, +5.2% for unique labels and +5.8–5.9% for hillshade. | Split setup from redraw, vary label reuse and verify hillshade against scalar output. |
| 4. First visit | [#622](https://github.com/MIERUNE/ml2drender/pull/622) is merged. The default Wasm module at `45823e88` is [1,890,625 B gzipped](../measurements/wave24/README.md#cpu-rendering-and-memory). The [browser comparison](../measurements/zoom-response.md) starts after the code download. | Compare [optional modules](wasm-modules.md) against this smaller build. Include download, first paint, first projection and encoding, warm draws and peak memory. Verify pixels and encoded bytes. |
| 5. Cluster time and memory | [#807](https://github.com/MIERUNE/ml2drender/pull/807) and [#811](https://github.com/MIERUNE/ml2drender/pull/811) are merged. [Indexing 150,000 points](../measurements/tile-cache-budget.md#geojson-source-indexing) took 91.25 MiB at `17cae3e7` versus 155.94 MiB at `8cedbaa2`. Pixels and sampled queries matched in all seven cases. | Measure latency and memory through the first drawn frame on the same inputs under a host memory limit. Check reductions and queries at the cluster radius boundary. |
| 6. Interactive edits | [#721](https://github.com/MIERUNE/ml2drender/pull/721) incorporated the fill patch from [#674](https://github.com/MIERUNE/ml2drender/pull/674), including the [small-neighbor test](../../crates/core/src/edits/fill_patch_tests.rs). The draft is closed. | Drag a polygon through a tile boundary and behind an opaque cover, then undo. Measure [rebuild frequency and time to presentation](spatial-invalidation.md#edits-inside-a-large-collection) with queries on and off. |
| 7. GPU uploads | [#810](https://github.com/MIERUNE/ml2drender/pull/810) reports 20,400 to 14,288 bytes for a building edit but six to eight writes. Its separate CPU comparison also includes [#791](https://github.com/MIERUNE/ml2drender/pull/791). | Compare on one base after #791. Report CPU time, writes, peak Wasm, JS and GPU memory and p95 input response together. Compare ordered hits with a fresh frame after a boundary edit. |

[ADR 0009](https://github.com/MIERUNE/ml2drender/blob/17cae3e7aa966c6157b215598f1191dba7765892/docs/decisions/0009-pitched-views.md) is a draft. Keep flat views as the common baseline.

## Tracked items

The CPU and WebGPU now share circle handling, symbol placement and layer inputs (#782, #786, #793). See [2D and WebGPU sharing](webgpu-2d-sharing.md) and [core cleanup](core-cleanup-and-hotspots.md) for remaining differences. The [building replay](../measurements/building-styles.md) covers style and query reuse during pans. The codec changes in #803 and label changes in #804 are already on the reviewed base.

| ID | Backend | Focus | Location | Status |
| --- | --- | --- | --- | --- |
| A1 | CPU | Cut `fill-extrusion` transient peak memory (defer `shadow`, crop AO to `ao_pad` window, drop `height_buf` via `coverage & 0x10`) | [`crates/core/src/render/extrusion.rs`](../../crates/core/src/render/extrusion.rs) | Done (#727, #733, #734) |
| A2 | CPU + GPU | Parse roof shapes once per feature with a common enum and keep backend-specific geometry | [`crates/core/src/render/extrusion.rs`](../../crates/core/src/render/extrusion.rs), [`crates/core/src/render/fill/extrusion.rs`](../../crates/core/src/render/fill/extrusion.rs) | Done (#729) |
| A3 | CPU | Remove full-res `16 B/px` `Vec<Rgba>` in `heatmap` and vectorize separable 1D Gaussian splat | [`crates/core/src/render/heatmap.rs`](../../crates/core/src/render/heatmap.rs), [`crates/core/src/layer_draw.rs`](../../crates/core/src/layer_draw.rs) | Done (#739) |
| A4 | CPU | Compress `FillBucket` (`u32` triangles), `CollisionBox` (`48 B -> 12 B`), `SymbolInstance`, `InstancePlacement`, `GridIndex`, and `TessellatedLines::Vertex` (`40 B -> 24 B`) | [`crates/core/src/render/fill.rs`](../../crates/core/src/render/fill.rs), [`crates/core/src/symbol/layout/bucket.rs`](../../crates/core/src/symbol/layout/bucket.rs), [`crates/core/src/symbol/placement.rs`](../../crates/core/src/symbol/placement.rs), [`crates/core/src/render/line/tessellate.rs`](../../crates/core/src/render/line/tessellate.rs) | Done (#742, #765) |
| A5 | CPU | Global byte-budget LRU eviction alongside `MAX_CACHED_TILES` | [`crates/core/src/source.rs`](../../crates/core/src/source.rs) | Done (#746, #802). See [memory measurements](../measurements/tile-cache-budget.md) and [remaining checks](tile-cache-budget.md). |
| A6 | CPU | Add 4-wide SIMD paths for raster `ParentFade`, all 5 `hillshade` methods, axis-aligned linear icons, and 9 premultiplied `LayerBlend` modes | [`crates/core/src/render/raster_layer.rs`](../../crates/core/src/render/raster_layer.rs), [`crates/core/src/render/dem.rs`](../../crates/core/src/render/dem.rs), [`crates/core/src/symbol/draw/icon.rs`](../../crates/core/src/symbol/draw/icon.rs), [`crates/core/src/render/simd.rs`](../../crates/core/src/render/simd.rs) | Done (#745, #765, #772) |
| A7 | CPU | Reuse `FrameSpace` buffers on `FadeBackground` and `PanBackground` frames | [`crates/core/src/draw_view.rs`](../../crates/core/src/draw_view.rs) | Done (#734) |
| G1 | GPU | Fix `POINT` shader rotation (`turned(p)`) to remove rotated circle fallback, and pool `vertex_buffer` capacity | [`examples/webgpu-prototype/src/executor.ts`](../../examples/webgpu-prototype/src/executor.ts), [`crates/core/src/render/circle/gpu.rs`](../../crates/core/src/render/circle/gpu.rs), [`crates/core/src/gpu.rs`](../../crates/core/src/gpu.rs) | Done (#737) |
| G2 | GPU | Decouple `GroundEffects` (shadows and ground AO) from the cached `#ground` draped texture | [`examples/webgpu-prototype/src/executor.ts`](../../examples/webgpu-prototype/src/executor.ts), [`examples/webgpu-prototype/src/ground-effects.ts`](../../examples/webgpu-prototype/src/ground-effects.ts) | Done (#737) |
| G3 | GPU | Merge consecutive `terrain` + `extrusion` 3D render passes, fix `#cover` buffer leak, cache `Composites`/depth/stencil views, and allocate `stencil8` lazily | [`examples/webgpu-prototype/src/executor.ts`](../../examples/webgpu-prototype/src/executor.ts), [`examples/webgpu-prototype/src/composite.ts`](../../examples/webgpu-prototype/src/composite.ts) | Done (#737, #767) |
| G4 | GPU | Reuse building meshes across pans and zooms. Evaluate projection, lighting, vertical gradient and wall AO in shaders. | [`crates/core/src/render/fill/extrusion.rs`](../../crates/core/src/render/fill/extrusion.rs), [`crates/core/src/render/fill/extrusion/lighting.rs`](../../crates/core/src/render/fill/extrusion/lighting.rs), [`examples/webgpu-prototype/src/executor.ts`](../../examples/webgpu-prototype/src/executor.ts) | Done (#738, #752, #779, #783) |
| G5 | GPU | Replace manual 4-tap `textureLoad` in `pictures.ts` (`raster`, `hillshade`, `color-relief`, `heatmap`) with hardware `GPUSampler` (`textureSampleLevel`) | [`examples/webgpu-prototype/src/pictures.ts`](../../examples/webgpu-prototype/src/pictures.ts), [`examples/webgpu-prototype/src/executor.ts`](../../examples/webgpu-prototype/src/executor.ts) | Done (#767; 1D storage texel sheet in `repeats.ts` kept for exact wrap/SDF parity) |
| G6 | GPU | Drop `+1024` padding on static vector tiles, omit zero/identity `class{k}` buffers, use `u16` indices when `vertex_count <= 65535`, pack `Color`/`Faint` shades as `u32` RGBA8, and compact `LABEL` paints (`48 B -> 24 B`) and `CIRCLE` instances (`52 B -> 28 B`) | [`crates/core/src/render/gpu.rs`](../../crates/core/src/render/gpu.rs), [`crates/core/src/gpu.rs`](../../crates/core/src/gpu.rs), [`crates/core/src/symbol/draw/gpu.rs`](../../crates/core/src/symbol/draw/gpu.rs) | Implemented (#744, #767, #770). [#802 changes color precision](#webgpu-integration). |
| G7 | GPU | Viewport-cull and sub-pixel-cull fill outline edges in `EDGES`, tighten 1px strip width, and skip zero-alpha/zero-width vertices | [`examples/webgpu-prototype/src/executor.ts`](../../examples/webgpu-prototype/src/executor.ts), [`crates/core/src/render/fill/gpu.rs`](../../crates/core/src/render/fill/gpu.rs) | Done (#770, #777) |
| G8 | GPU | Coalesce `Shades::Slots` writes, invoke CPU eviction, join frame pieces once in JS (`gpuFrameOutput`), and reuse frame typed arrays | [`crates/core/src/gpu.rs`](../../crates/core/src/gpu.rs), [`packages/ml2drender/src/wasm-memory.ts`](../../packages/ml2drender/src/wasm-memory.ts), [`examples/webgpu-prototype/src/executor.ts`](../../examples/webgpu-prototype/src/executor.ts) | Done (#737, #757, #767, #770, #791) |

### Wave 2 implementation status

| ID | Backend | Focus | Location | Status |
| --- | --- | --- | --- | --- |
| B1 | CPU | Vectorize thin-line `shade_horizontal_span`/`shade_body_span` core splitting and preserve `body_only` fast path during panning (`paint.stable`) | [`crates/core/src/render/line_segment.rs`](../../crates/core/src/render/line_segment.rs) | Done ([#828](https://github.com/MIERUNE/ml2drender/pull/828)). Check scalar coverage at long shallow edges and fractional DPR, then time still tiles and clipped pans separately. |
| B2 | CPU | Enable `StageBuf`/`pixels_staged` and dual-accumulator `up()` in `ml2d-png` on `x86_64` and `wasm32`, and hoist `Level::new()` out of the scanline loop | [`crates/png/src/lib.rs`](../../crates/png/src/lib.rs), [`crates/png/src/simd.rs`](../../crates/png/src/simd.rs) | Done (#803) |
| B3 | CPU | Enable SIMD YUV-to-RGBA on `wasm32` in `ml2d-webp`, use `pairwise_dot_product` SSD in `Border::costs`, and hoist `dispatch!` out of VP8 macroblock/downsample loops | [`crates/webp/src/vp8/color.rs`](../../crates/webp/src/vp8/color.rs), [`crates/webp/src/vp8/predict.rs`](../../crates/webp/src/vp8/predict.rs), [`crates/webp/src/vp8/encode.rs`](../../crates/webp/src/vp8/encode.rs) | Done (#803) |
| B4 | CPU | Add 4-wide SIMD strips for `line-pattern`, `line-gradient`, and round-cap `DashStrip` triangles with hoisted pattern levels | [`crates/core/src/render/line/strip.rs`](../../crates/core/src/render/line/strip.rs), [`crates/core/src/render/pattern.rs`](../../crates/core/src/render/pattern.rs) | Done ([#851](https://github.com/MIERUNE/ml2drender/pull/851)) |
| B5 | CPU | Eliminate per-pixel `inv_stride` divide and enable opaque store / `skip_flat` / gray-unit blend in projected/globe direct DEM layers | [`crates/core/src/render/dem.rs`](../../crates/core/src/render/dem.rs) | Done (#823) |
| B6 | CPU | Vectorize `Warp::composite` interior linear cells in projected Mercator-picture warps | [`crates/core/src/reproject.rs`](../../crates/core/src/reproject.rs) | Done (#823) |
| B7 | CPU | Add inline north-up scanline fast paths for `Filter::Nearest` and translucent rasters, vectorize `rasterize_globe_band` and `draw_direct_image` | [`crates/core/src/render/raster_layer.rs`](../../crates/core/src/render/raster_layer.rs) | Done ([#848](https://github.com/MIERUNE/ml2drender/pull/848)) |
| B8 | CPU | Fuse VP8L Pass-1 histogram accumulation into `transform_row` (dropping 4 MiB read sweep) and vectorize 64-pixel change-mask bitmasks in `runs()`/`RunStream` | [`crates/webp/src/predict.rs`](../../crates/webp/src/predict.rs), [`crates/webp/src/lib.rs`](../../crates/webp/src/lib.rs) | Done (#803) |
| H1 | GPU | Serialize typed frame headers, share `Run::Pixels` backing storage and batch little-endian payload writes | [`crates/core/src/gpu.rs`](../../crates/core/src/gpu.rs), [`crates/core/src/gpu/camera.rs`](../../crates/core/src/gpu/camera.rs) | Done ([#853](https://github.com/MIERUNE/ml2drender/pull/853)). Specialized pass descriptors still use JSON values. |
| H2 | GPU | Eliminate per-frame `r16uint` texture/buffer thrashing and `JSON.stringify` in `#cover` and `#ground` | [`examples/webgpu-prototype/src/executor.ts`](../../examples/webgpu-prototype/src/executor.ts) | Done ([#858](https://github.com/MIERUNE/ml2drender/pull/858)) |
| H3 | GPU | Add dedicated position-only depth prepass entry points (`depthVs`/`depthFs`) for `BUILDING` and `PLANE` | [`examples/webgpu-prototype/src/executor.ts`](../../examples/webgpu-prototype/src/executor.ts) | Done ([#858](https://github.com/MIERUNE/ml2drender/pull/858)). Globe passes retain horizon clipping. |
| H4 | GPU | Hoist `quads`/`paints` storage reads out of `LABEL` fragment shader, cull invisible/pass-inactive quads, and pair adjacent glyph byte loads | [`examples/webgpu-prototype/src/executor.ts`](../../examples/webgpu-prototype/src/executor.ts) | Done ([#858](https://github.com/MIERUNE/ml2drender/pull/858)) |
| H5 | GPU | Reuse uniform packing buffers, pass-state deduplication, module-scoped `TextDecoder`, and raster fade bind-group caching | [`examples/webgpu-prototype/src/executor.ts`](../../examples/webgpu-prototype/src/executor.ts), [`examples/webgpu-prototype/src/composite.ts`](../../examples/webgpu-prototype/src/composite.ts) | Done ([#858](https://github.com/MIERUNE/ml2drender/pull/858)) |
| H6 | GPU | Skip 128-bit `Mesh::hash()` and `hashes`/`starts` retention for immutable MVT tiles, pre-size meshes, and make `Dashed`/`Graded` single-pass | [`crates/core/src/render/gpu.rs`](../../crates/core/src/render/gpu.rs), [`crates/core/src/render/line/gpu.rs`](../../crates/core/src/render/line/gpu.rs) | Done ([#860](https://github.com/MIERUNE/ml2drender/pull/860)) |
| H7 | GPU | Wrap repeat samples without division, read only alpha for SDF neighbors, share dash reads and cull hidden strip vertices | [`examples/webgpu-prototype/src/repeats.ts`](../../examples/webgpu-prototype/src/repeats.ts) | Done (#806) |
| H8 | GPU | Inline `GroundEffects` composite into active 2D pass, use `TRANSIENT_ATTACHMENT` + persistent pipeline for `SceneMSAA`, allow `uint16` for 256x256 terrain grids, and clean up `hillshade` fragment branches | [`examples/webgpu-prototype/src/executor.ts`](../../examples/webgpu-prototype/src/executor.ts), [`examples/webgpu-prototype/src/msaa.ts`](../../examples/webgpu-prototype/src/msaa.ts), [`examples/webgpu-prototype/src/pictures.ts`](../../examples/webgpu-prototype/src/pictures.ts), [`crates/core/src/gpu.rs`](../../crates/core/src/gpu.rs) | Done ([#862](https://github.com/MIERUNE/ml2drender/pull/862)). Transient storage applies to a single resolve. The 16-bit limit is 65,536 vertices. |

## Costs that motivated the original changes

The original review at `4c5530e2` found these costs. Use a current build as the baseline for new measurements.

- **CPU building buffers (A1).** Let `N = bw × bh` include shadow padding and `V = (cw + 2) × (ch + 2)` include the coverage border. The old peak ranged from `20N + 6V` to `24N + 18V` bytes. Delaying the shadow allocation saved `4N`. Cropping the AO buffer and storing height coverage in a flag saved further space.
- **CPU heatmap (A3).** Retaining full-resolution floats used 16 bytes per output pixel, or 64 MiB at 2048 × 2048. The quarter-resolution density texture used 0.25 bytes per output pixel.
- **CPU layout (A4).** A line vertex took 40 B, a collision box 48 B and a symbol instance 336–424 B. The tile grid alone allocated 42,436 vector headers.
- **GPU buildings (G2–G4).** Baking lighting and shadows for 1,024 buildings produced 6.2 MB of geometry and took 44–50 ms to rebuild. Separate 4× MSAA passes cost 64 MiB of load and store traffic at 1024 × 1024.
- **GPU geometry (G1, G6, G7).** Rotated circles fell back to 342 KB per frame. Static tile padding used 8–14 MiB across full styles. Outlines expanded to six vertices per input vertex and raised fill time from 0.75 to 2.4 ms for 100,000 polygons.
