---
type: Guide
title: Open design issues
---

# Open design issues

| Topic | Open question | Next check |
| --- | --- | --- |
| [Rendering backends](rendering-backends.md) | Which drawing operations can the CPU, terminal and WebGPU renderers share? | Run the [WebGPU prototype](../../examples/webgpu-prototype/README.md)'s commands in a native host before opening the interface. |
| [Software perspective](software-perspective.md) | Which CPU views need the terrain and elevated-line meshes? | Compare distant coverage and picking with the shared camera. |
| [Interactive map roadmap](interactive-map-roadmap.md) | Which workflows can each binding support today? | Check implementation limits and evidence for the target workflow. |
| [MapRenderer slimming](map-renderer-slimming.md) | What has to move before edits and continuous frames leave `MapRenderer` in 2.0? | List the remaining users in the demo, tests and benchmarks. |
| [Optional Wasm modules](wasm-modules.md) | Which features should load on demand, and which should stay linked into the renderer? | Compare a projected render through a Wasm function table with the same Rust build linked statically. Measure encoder size separately. |
| [Draft session contract](interactive-map-api.md) | Which guarantees can framework adapters rely on? | Compare submission, presentation and query behavior with [MapSession results](../measurements/map-session/README.md). |
| [Map experience metrics](map-experience-metrics.md) | How should we measure what a person sees while a map loads and moves? | Check the [GL JS comparison](../measurements/zoom-response.md) on a real phone and include library downloads on first visits. |
| [Background reuse during hover](hover-background-reuse.md) | Can a stationary map reuse pixels and preserve picking? | Compare upper and lower highlights with picking enabled and disabled. |
| [Spatial invalidation](spatial-invalidation.md) | How can an edit or pan cost only what it changes? | Move one point of a [large collection](../measurements/edit-in-place.md) without revisiting the rest. |
| [Spatial indexes for 2D and 3D](spatial-indexes.md) | When does an index repay its build and update costs? | Compare a lazy point grid with current GeoJSON chunk checks, then measure drawing separately. |
| [Frame reuse](frame-reuse.md) | Which checks can the shared frame plan and layer drawing now simplify? | Test combinations of camera moves, edits and resource arrivals before removing redundant checks. |
| [Session reconciliation](session-reconciliation.md) | Which edits can skip a full replacement and still match one? | Check source generations, scoped queries and state against [complete replacement](../measurements/structural-edits/geojson-submit.md). |
| [Renderer integration](renderer-cooperation-and-roadmap.md) | Which validation and paint work can the renderer reuse? | [Check session validation](renderer-cooperation-and-roadmap.md#session-validation) and extend the [frame replay](../measurements/integration/typed-paint-frames/README.md) to include copies and worker transfer. |
| [Source abstraction](source-abstraction.md) | How can the core accept untiled sources, other tile grids and raster windows without slowing MVT? | Draw one untiled batch between MVT layers with WebGPU before connecting it to `MapSession`, and rerun the MVT benchmarks. |
| [Core cleanup and hotspots](core-cleanup-and-hotspots.md) | Which structural risks remain after the first cleanup? | Compare packed and plain line coordinates in drawing and picking after edits. |
| [Line breaks without spaces](word-breaks.md) | How should Thai, Lao, Khmer and Burmese labels wrap without a large dictionary in the Wasm module? | `@ml2drender/wasm` asks `Intl.Segmenter`. Try a system word segmenter for the Swift package. |
| [2D and WebGPU sharing](webgpu-2d-sharing.md) | Which rendering rules are duplicated between the 2D CPU renderer and the WebGPU prototype, and what should stay separate? | Unify `fill-extrusion` building/roof/light parsing and extract shared paint, dash, and circle parameter helpers. |
| [CPU and GPU speed and memory](cpu-gpu-speed-and-memory.md) | Which changes need integration or measurements? | [Sync the WebGPU series](cpu-gpu-speed-and-memory.md#checks-for-the-open-pull-requests), test projected picking and separate bucket construction from [drawing during zoom](../measurements/zoom-response.md#where-zoom-out-spent-time). |
| [Tile cache budget](tile-cache-budget.md) | How long does a slow request keep newer tiles live? | [Measure ticket age](tile-cache-budget.md#next-checks), snapshot lifetime and refetch costs before changing the 48 MiB budget. |

## Closed

| Topic | Outcome |
| --- | --- |
| [ADR 0004 adoption](reactivity.md) | [ADR 0004](../decisions/0004-reactivity.md), accepted 2026-12-30. |

See the [record conventions](../README.md#maintaining-the-records) and [architecture decisions](../decisions/README.md) for how issues are resolved.
