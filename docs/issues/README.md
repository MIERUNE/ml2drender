---
type: Guide
title: Open design issues
---

# Open design issues

| Topic | Open question | Next check |
| --- | --- | --- |
| [Rendering backends](rendering-backends.md) | Which drawing operations can the CPU and terminal renderers share? | Try a Braille street map with labels before defining a recording format. |
| [Reactivity gaps](reactivity.md) | Which session gaps, freshness rules, and status APIs remain before stabilizing [ADR 0004](../decisions/0004-reactivity.md)? | Close symbol fade continuity and audit `MapRenderer` slimming and observable session status. |
| [Session contract](interactive-map-api.md) | Which session guarantees should React and Svelte bindings rely on? | Compare submission, presentation and query behavior with [MapSession results](../measurements/map-session/README.md). |
| [Interactive map roadmap](interactive-map-roadmap.md) | Which interactive workflows can both bindings support? | Check controlled camera changes against [MapSession results](../measurements/map-session/README.md). |
| [Session reconciliation](session-reconciliation.md) | When do feature IDs retain their meaning across source replacement? | Check source generations, scoped queries and state against [complete replacement](../measurements/structural-edits/geojson-submit.md). |
| [Renderer integration](renderer-cooperation-and-roadmap.md) | Can several layers reuse typed paint values across a frame? | Extend the [frame replay](../measurements/integration/typed-paint-frames/README.md) to include copies and worker transfer. |

See the [record conventions](../README.md#maintaining-the-records) and [architecture decisions](../decisions/README.md) for how issues are resolved.
