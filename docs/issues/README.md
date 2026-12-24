---
type: Guide
title: Open design issues
---

# Open design issues

| Topic | Open question | Next check |
| --- | --- | --- |
| [Rendering backends](rendering-backends.md) | Which drawing operations can the CPU and terminal renderers share? | Try a Braille street map with labels before defining a recording format. |
| [React and Svelte](interactive-map-api.md) | Which interactive workflows can both bindings support? | Check controlled camera changes against [MapSession results](../measurements/map-session/README.md). |
| [Session reconciliation](session-reconciliation.md) | When do feature IDs retain their meaning across source replacement? | Check source generations, scoped queries and state against [complete replacement](../measurements/structural-edits/geojson-submit.md). |
| [Renderer integration](renderer-cooperation-and-roadmap.md) | Can several layers reuse typed paint values across a frame? | Extend the [frame replay](../measurements/integration/typed-paint-frames/README.md) to include copies and worker transfer. |

See the [record conventions](../README.md#maintaining-the-records) and [architecture decisions](../decisions/README.md) for how issues are resolved.
