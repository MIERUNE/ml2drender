---
type: Issue
title: Remove edits and continuous frames from MapRenderer
status: draft
---

# Remove edits and continuous frames from MapRenderer

[ADR 0004](../decisions/0004-reactivity.md) keeps `MapRenderer` for independent outputs and leaves edits and continuous frames to `MapSession`. What has to move before the deprecated members can go in 2.0?

- **Edits:** `setStyle`, `editLayers`, `setPaintProperty`, `setLayoutProperty`, `setFilter` and `setLayerZoomRange`. `globalState` covers variants of paint, layout and filters. Other changes need another renderer or a session.
- **Continuous frames:** `onInvalidate`, `onError`, `symbolFadeDuration`, `isLoading` and `isFading`. A session has all of them.

The [README](../../README.md) lists the replacements. The Python and Swift renderers have neither group.

## Order of work

1. Move the browser demo to an internal API. It draws projected views as they load, and [sessions do not support them](interactive-map-roadmap.md).
2. Migrate the tests and benchmarks that use these members.
3. Remove them in 2.0 and run the [migration scenarios](interactive-map-roadmap.md#migration-scenarios).

**Next check:** list the remaining users in the demo, tests and benchmarks, and decide whether the demo's internal API can become the projected session of the roadmap.
