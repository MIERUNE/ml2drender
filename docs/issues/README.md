---
type: Guide
title: Open design issues
---

# Open design issues

| Topic | Open question | Next check |
| --- | --- | --- |
| [Shared caches](shared-caches.md) | Can short-lived renderers reuse compiled styles, glyphs and images? | Bound compiled styles by size, then replay distinct tiles and measure glyph requests, hit rate and peak memory. |
| [Rendering backends](rendering-backends.md) | Which drawing operations can the CPU and terminal renderers share? | Try a Braille street map with labels before defining a recording format. |
| [Interactive map roadmap](interactive-map-roadmap.md) | Which workflows can each binding support today? | Check implementation limits and evidence for the target workflow. |
| [ADR 0004 adoption](reactivity.md) | Which guarantees need agreement before adoption? | Resolve the API boundary, validation, continuity and freshness questions. |
| [Draft session contract](interactive-map-api.md) | Which guarantees can framework adapters rely on? | Compare submission, presentation and query behavior with [MapSession results](../measurements/map-session/README.md). |
| [Background reuse during hover](hover-background-reuse.md) | Can a stationary map reuse pixels and preserve picking? | Compare upper and lower highlights with picking enabled and disabled. |
| [Session reconciliation](session-reconciliation.md) | When do feature IDs retain their meaning across source replacement? | Check source generations, scoped queries and state against [complete replacement](../measurements/structural-edits/geojson-submit.md). |
| [Renderer integration](renderer-cooperation-and-roadmap.md) | Can several layers reuse typed paint values across a frame? | Extend the [frame replay](../measurements/integration/typed-paint-frames/README.md) to include copies and worker transfer. |

See the [record conventions](../README.md#maintaining-the-records) and [architecture decisions](../decisions/README.md) for how issues are resolved.
