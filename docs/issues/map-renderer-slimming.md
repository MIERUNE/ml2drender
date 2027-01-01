---
type: Issue
title: Remove edits and continuous frames from MapRenderer
status: deprecated
---

# Remove edits and continuous frames from MapRenderer

This issue is closed. [ADR 0004](../decisions/0004-reactivity.md) keeps `MapRenderer` for independent outputs and leaves edits and continuous frames to `MapSession`. The members below were deprecated on main and removed on 2027-01-01. They did not wait for 2.0, because no stable npm release had included them.

| Removed from `MapRenderer` | Use instead |
| --- | --- |
| `editLayers`, `setPaintProperty`, `setLayoutProperty`, `setFilter`, `setLayerZoomRange` | [`globalState`](../../README.md#drawing-variants-of-a-style), another renderer, or a session |
| `setStyle` | Another renderer, or a session |
| `onInvalidate`, `onError`, `symbolFadeDuration`, `isLoading`, `isFading` | A session, including [projected views](../../README.md#use-a-projected-crs-in-a-session) |

The Python and Swift renderers never had either group.

## What the demo uses

A session rejects a whole style when one layer is invalid. The browser demo draws styles while someone edits them, so it has to keep drawing the valid layers. Its continuous and WebGPU panes use [`ContinuousRenderer`](../../packages/ml2drender/internal/continuous.ts), a class in the repository that is not published. The fade and pan benchmarks use it too.

Sessions still edit the renderer underneath them. The [shared tests](../../packages/ml2drender/tests/edits.ts) apply those edits directly to check batches, rollback and replay.
