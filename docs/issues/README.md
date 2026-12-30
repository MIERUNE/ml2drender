---
type: Guide
title: Open design issues
---

# Open design issues

| Topic | Open question | Next check |
| --- | --- | --- |
| [Rendering backends](rendering-backends.md) | Which drawing operations can the CPU, terminal and a possible WebGPU renderer share? | Try solid fills without a framebuffer, then draw the same geometry with WebGPU. |
| [Interactive map roadmap](interactive-map-roadmap.md) | Which workflows can each binding support today? | Check implementation limits and evidence for the target workflow. |
| [ADR 0004 adoption](reactivity.md) | Which guarantees need agreement before adoption? | Resolve the API boundary, validation, continuity and freshness questions. |
| [Draft session contract](interactive-map-api.md) | Which guarantees can framework adapters rely on? | Compare submission, presentation and query behavior with [MapSession results](../measurements/map-session/README.md). |
| [Map experience metrics](map-experience-metrics.md) | How should we measure what a person sees while a map loads and moves? | Measure MapLibre GL JS under the [baseline conditions](../measurements/map-experience.md) before setting thresholds. |
| [Background reuse during hover](hover-background-reuse.md) | Can a stationary map reuse pixels and preserve picking? | Compare upper and lower highlights with picking enabled and disabled. |
| [Spatial invalidation](spatial-invalidation.md) | How can an edit or pan cost only what it changes? | Move one point of a [large collection](../measurements/edit-in-place.md) without revisiting the rest. |
| [Spatial indexes for 2D and 3D](spatial-indexes.md) | When does an index repay its build and update costs? | Compare a lazy point grid with current GeoJSON chunk checks, then measure drawing separately. |
| [Frame reuse](frame-reuse.md) | Which checks can the shared frame plan and layer drawing now simplify? | Test combinations of camera moves, edits and resource arrivals before removing redundant checks. |
| [Session reconciliation](session-reconciliation.md) | When do feature IDs retain their meaning across source replacement? | Check source generations, scoped queries and state against [complete replacement](../measurements/structural-edits/geojson-submit.md). |
| [Renderer integration](renderer-cooperation-and-roadmap.md) | Which validation and paint work can the renderer reuse? | [Check session validation](renderer-cooperation-and-roadmap.md#session-validation) and extend the [frame replay](../measurements/integration/typed-paint-frames/README.md) to include copies and worker transfer. |
| [Source abstraction](source-abstraction.md) | How can the core accept untiled sources, other tile grids and raster windows without slowing MVT? | Draw an untiled editable layer between MVT layers in one renderer and rerun the MVT benchmarks. |
| [Core cleanup and hotspots](core-cleanup-and-hotspots.md) | Which structural risks remain after the first cleanup? | Compare packed and plain line coordinates in drawing and picking after edits. |

See the [record conventions](../README.md#maintaining-the-records) and [architecture decisions](../decisions/README.md) for how issues are resolved.
