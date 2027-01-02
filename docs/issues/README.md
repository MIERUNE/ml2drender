---
type: Guide
title: Open design issues
---

# Open design issues

## Priority tracks

These tracks directly extend what sets ml2drender apart: a pure-Rust Sans-IO core, GPU-free rendering, a small serverless Wasm binary, direct rendering in projected CRSs, and shared truth across interactive editing, testing, and print output.

1. **Projected-CRS direct inputs and editing.** Remove the CRS → GeoJSON round-trip and Mercator tile resampling for business GIS workflows: [Source abstraction](source-abstraction.md), [Editing candidates](editing-candidates.md), and [Parcel editing API gaps](parcel-editing-api-gaps.md).
2. **Resolution-independent vector output.** Emit editable SVG maps from the same style, projection, and label placement used for CPU raster output: [SVG export](svg-export.md).
3. **GPU-free browser testing.** Close the remaining gaps in `@ml2d/testing` (pitched views, runtime image sync, single-fetch bridging) ahead of publication: [Browser testing without WebGL](testing-package.md).
4. **Small serverless Wasm and multi-host efficiency.** Keep the standard Wasm binary within budget while loading optional capabilities on demand and sharing compiled styles across native workers: [Optional Wasm modules](wasm-modules.md), [Shared compiled styles](shared-compiled-styles.md), and [Tile cache budget](tile-cache-budget.md).

## All open issues

| Topic | Open question | Next check |
| --- | --- | --- |
| [Resolution-independent SVG export](svg-export.md) | How can `MapRenderer` emit editable SVG maps with seamless tile joins and matching label placement without growing standard Wasm? | Prototype flat `background` / `fill` / `line` / `circle` SVG output in the CLI and compare rasterized output on `examples/parcels` (`EPSG:6677`). |
| [Browser testing without WebGL](testing-package.md) | What remains before `@ml2d/testing` can cover pitched maps, runtime image updates, and single-fetch mocks and leave `private: true`? | Forward `pitch` (0–85°) in `install.ts` and add SwiftShader comparison tests. |
| [Rendering backends](rendering-backends.md) | Which drawing operations can the CPU, terminal and WebGPU renderers share? | Run the [WebGPU prototype](../../examples/webgpu-prototype/README.md)'s commands in a native host before opening the interface. |
| [Software perspective](software-perspective.md) | Which CPU views need the terrain and elevated-line meshes? | Compare distant coverage and picking with the shared camera. |
| [Interactive map roadmap](interactive-map-roadmap.md) | Which workflows can each binding support today? | Check implementation limits and evidence for the target workflow. |
| [Optional Wasm modules](wasm-modules.md) | Which features should load on demand, and which should stay linked into the renderer? | Compare a projected render through a Wasm function table with the same Rust build linked statically. Measure encoder size separately. |
| [Map experience metrics](map-experience-metrics.md) | How should we measure what a person sees while a map loads and moves? | Check the [GL JS comparison](../measurements/zoom-response.md) on a real phone and include library downloads on first visits. |
| [Background reuse during hover](hover-background-reuse.md) | Can a stationary map reuse pixels and preserve picking? | Compare upper and lower highlights with picking enabled and disabled. |
| [Spatial invalidation](spatial-invalidation.md) | How can an edit or pan cost only what it changes? | Move one point of a [large collection](../measurements/edit-in-place.md) without revisiting the rest. |
| [Spatial indexes for 2D and 3D](spatial-indexes.md) | When does an index repay its build and update costs? | Compare a lazy point grid with current GeoJSON chunk checks, then measure drawing separately. |
| [Frame reuse](frame-reuse.md) | Which checks can the shared frame plan and layer drawing now simplify? | Test combinations of camera moves, edits and resource arrivals before removing redundant checks. |
| [Session reconciliation](session-reconciliation.md) | Which edits can skip a full replacement and still match one? | Check source generations, scoped queries and state against [complete replacement](../measurements/structural-edits/geojson-submit.md). |
| [Renderer integration](renderer-cooperation-and-roadmap.md) | Which validation and paint work can the renderer reuse? | [Check session validation](renderer-cooperation-and-roadmap.md#session-validation) and extend the [frame replay](../measurements/integration/typed-paint-frames/README.md) to include copies and worker transfer. |
| [Source abstraction](source-abstraction.md) | How can the core accept untiled sources, other tile grids and raster windows without slowing MVT? | Share change detection between tiles and the [untiled prototype](../measurements/untiled-batches.md), then measure a drag in a browser. Try [raster windows](../measurements/raster-windows.md) on WebGPU and with elevation. |
| [Editing candidates](editing-candidates.md) | What must the public API add so that an editor outside the renderer can grab and snap vertices? | Accept batches in `MapSession`, then add the vertex query. |
| [Parcel editing API gaps](parcel-editing-api-gaps.md) | What bottlenecks remain for projected-CRS parcel editing and CPU print parity? | Replace the EPSG:6677 → GeoJSON round-trip in [examples/parcels](../../examples/parcels/README.md) with projected untiled batches and test features with many vertices. |
| [Core cleanup and hotspots](core-cleanup-and-hotspots.md) | Which checks remain from the audits of the core and its bindings? | Compare packed and plain line coordinates in drawing and picking after edits. |
| [Line breaks without spaces](word-breaks.md) | How should Thai, Lao, Khmer and Burmese labels wrap without a large dictionary in the Wasm module? | `@ml2d/render` asks `Intl.Segmenter`. Try a system word segmenter for the Swift package. |
| [2D and WebGPU sharing](webgpu-2d-sharing.md) | Which rendering rules are duplicated between the 2D CPU renderer and the WebGPU prototype, and what should stay separate? | Unify `fill-extrusion` building/roof/light parsing and extract shared paint, dash, and circle parameter helpers. |
| [CPU and GPU speed and memory](cpu-gpu-speed-and-memory.md) | Which optimization should come next? | Separate bucket construction from [drawing during zoom](../measurements/zoom-response.md#where-zoom-out-spent-time). |
| [Tile cache budget](tile-cache-budget.md) | How much memory do the draws in progress protect? | [Measure them](tile-cache-budget.md#next-checks), snapshot lifetime and refetch costs before changing the 48 MiB budget. |
| [Layer grouping](layer-grouping.md) | Can adjacent layers share one opacity and keep correct overlap, picking and editing? | Fade a road casing and its inner stroke together with full redraws, and compare with an independent reference image. |
| [Experimental style extensions](experimental-style-extensions.md) | Which experimental style-spec and extension features remain unimplemented, and which belong in core vs optional modules? | Prototype a pure-Rust MLT v1 decoder on existing MLT fixtures and measure Wasm size and decode cost; draft a minimal polygon-clipping parity test. |
| [Shared compiled styles](shared-compiled-styles.md) | Should native hosts share one compiled style across worker threads? | Expose shared `CompiledStyle` handles in the Node, Python and Swift bindings (core `Send + Sync` and [native pool benchmark](../measurements/shared-compiled-styles.md) complete). |
| [API simplification](api-simplification.md) | How should `CompiledStyle`, `InitOptions.cache`, JS root exports, and native FFI boundaries be simplified across bindings? | Unify `crates/apple` onto `IsolatedRenderer`, expose `CompiledStyle` across bindings, and streamline JS/TS `cache` and exports after `#954`. |

## Closed

| Topic | Outcome |
| --- | --- |
| [ADR 0004 adoption](reactivity.md) | [ADR 0004](../decisions/0004-reactivity.md), accepted 2026-12-30. |
| [Draft session contract](interactive-map-api.md) | [What a map session guarantees](../map-sessions.md). |
| [MapRenderer slimming](map-renderer-slimming.md) | Edits and continuous frames left `MapRenderer` on 2027-01-01. |

See the [record conventions](../README.md#maintaining-the-records) and [architecture decisions](../decisions/README.md) for how issues are resolved.
