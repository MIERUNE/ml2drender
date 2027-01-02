---
type: Guide
title: Open design issues
---

# Open design issues

[What to work on next](../focus.md) explains the order of the groups below.

## Focus

| Topic | Open question | Next check |
| --- | --- | --- |
| [Source abstraction](source-abstraction.md) | How can the core accept untiled sources, other tile grids and raster windows without slowing MVT? | Share change detection between tiles and the [untiled prototype](../measurements/untiled-batches.md), then measure a drag in a browser. Try [raster windows](../measurements/raster-windows.md) on WebGPU and with elevation. |
| [Editing candidates](editing-candidates.md) | What must the public API add so that an editor outside the renderer can grab and snap vertices? | Add the vertex query to the presented frame, then edges. Sessions already accept batches. |
| [Interactive map roadmap](interactive-map-roadmap.md) | Which workflows can each binding support today? | Pass pitch, roll, buildings and terrain through `MapSession`. |
| [Optional Wasm modules](wasm-modules.md) | Which features should load on demand, and which should stay linked into the renderer? | Compare a projected render through a Wasm function table with the same Rust build linked statically. Measure encoder size separately. |
| [Tile cache budget](tile-cache-budget.md) | How much memory do the draws in progress protect? | [Measure them](tile-cache-budget.md#next-checks), snapshot lifetime and refetch costs before changing the 48 MiB budget. |
| [CPU and GPU speed and memory](cpu-gpu-speed-and-memory.md) | Which optimization should come next? | Separate bucket construction from [drawing during zoom](../measurements/zoom-response.md#where-zoom-out-spent-time). |
| [Shared compiled styles](shared-compiled-styles.md) | Should native hosts share one compiled style across worker threads? | Yes. Close this once Swift has a shareable `CompiledStyle`, as the other bindings do. |
| [Browser testing without WebGL](testing-package.md) | What remains before `@ml2d/testing` can leave `private: true`? | Fetch each resource once in `settled` mode, then try the package on a real application. |

## Next

| Topic | Open question | Next check |
| --- | --- | --- |
| [Resolution-independent SVG export](svg-export.md) | How can `MapRenderer` emit editable SVG maps with seamless tile joins and matching label placement without growing standard Wasm? | Prototype flat `background` / `fill` / `line` / `circle` SVG output in the CLI and compare rasterized output on `examples/parcels` (`EPSG:6677`). |
| [Rendering backends](rendering-backends.md) | Which drawing operations can the CPU, terminal and WebGPU renderers share? | Write the step that joins lines cut by tiles, which SVG and glTF export share. Keep the command format private until a native host can replay whole scenes. |
| [Renderer integration](renderer-cooperation-and-roadmap.md) | Which validation and paint work can the renderer reuse? | [Check session validation](renderer-cooperation-and-roadmap.md#session-validation) and extend the [frame replay](../measurements/integration/typed-paint-frames/README.md) to include copies and worker transfer. |
| [Experimental style extensions](experimental-style-extensions.md) | Which experimental style-spec and extension features remain unimplemented, and which belong in core vs optional modules? | Prototype a pure-Rust MLT v1 decoder on existing MLT fixtures and measure Wasm size and decode cost; draft a minimal polygon-clipping parity test. |

## Later

| Topic | Open question | Next check |
| --- | --- | --- |
| [Spatial invalidation](spatial-invalidation.md) | How can an edit or pan cost only what it changes? | Move one point of a [large collection](../measurements/edit-in-place.md) without revisiting the rest. |
| [Spatial indexes for 2D and 3D](spatial-indexes.md) | When does an index repay its build and update costs? | Compare a lazy point grid with current GeoJSON chunk checks, then measure drawing separately. |
| [Layer grouping](layer-grouping.md) | Can adjacent layers share one opacity and keep correct overlap, picking and editing? | Fade a road casing and its inner stroke together with full redraws, and compare with an independent reference image. |
| [Map experience metrics](map-experience-metrics.md) | How should we measure what a person sees while a map loads and moves? | Check the [GL JS comparison](../measurements/zoom-response.md) on a real phone and include library downloads on first visits. |

## Closed

| Topic | Outcome |
| --- | --- |
| [Parcel editing API gaps](parcel-editing-api-gaps.md) | Sessions and independent renders accept data in the units of the CRS (#1012, #1017, #1030). The rest moved to [editing candidates](editing-candidates.md) and [source abstraction](source-abstraction.md). |
| [ADR 0004 adoption](reactivity.md) | [ADR 0004](../decisions/0004-reactivity.md), accepted 2026-12-30. |
| [Draft session contract](interactive-map-api.md) | [What a map session guarantees](../map-sessions.md). |
| [MapRenderer slimming](map-renderer-slimming.md) | Edits and continuous frames left `MapRenderer` on 2027-01-01. |
| [Session reconciliation](session-reconciliation.md) | Adopted in [ADR 0004](../decisions/0004-reactivity.md) and [What a map session guarantees](../map-sessions.md). |
| [2D and WebGPU sharing](webgpu-2d-sharing.md) | Shared preparation and dispatch landed through #913–#915; WGSL parity is guarded by browser tests. |
| [Line breaks without spaces](word-breaks.md) | `set_word_breaker`, Wasm `Intl.Segmenter`, `word-breaks` feature and syllable filtering implemented. |
| [Frame reuse](frame-reuse.md) | Planning, `KeptPixels`, `RetainedPolicy` and shared layer dispatch consolidated in `frame_cache.rs` and `layer_draw.rs`. |
| [Background reuse during hover](hover-background-reuse.md) | Closed without a separate hover cache; fixed-camera feature-state edits use [partial redraws](spatial-invalidation.md). |
| [Software perspective](software-perspective.md) | Terrain, elevated lines, building patterns and depth handling landed through #896–#916; steep-terrain imagery margin moved to [ADR 0009](../decisions/0009-pitched-views.md#open-questions). |
| [Core cleanup and hotspots](core-cleanup-and-hotspots.md) | Audit fixes, Swift/Python bindings (#909), plain/packed line edit tests and Node RSS checks completed. |

See the [record conventions](../README.md#maintaining-the-records) and [architecture decisions](../decisions/README.md) for how issues are resolved.
