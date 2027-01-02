---
type: Issue
title: Background reuse during hover
status: deprecated
---

# Background reuse during hover

This issue is closed without adding a separate hover background cache. Fixed-camera feature-state changes already use [partial redraws](spatial-invalidation.md) with picking enabled or disabled, so adding a dedicated background snapshot solely for hovers that restyle labels is not worth the extra cache complexity.

This experiment concerns [sparse selection updates](../map-sessions.md#selections). It can proceed independently of [ADR 0004](../decisions/0004-reactivity.md).

Since this proposal was written, the renderer has gained [partial redraws](spatial-invalidation.md) for feature-state changes at a fixed camera, with picking enabled or disabled. The question remains for hovers that still redraw the whole frame, such as those that restyle labels. Recheck the constraints below against the current code first.

Test whether a stationary map can keep the pixels below a frequently changing overlay. Start with the same selection highlight in two positions in the layer order. A highlight above the base map may leave most pixels reusable. A highlight below roads and labels may require nearly the whole map to be drawn again.

## What the measurements establish

| Existing measurement | Result | Scope |
| --- | --- | --- |
| [Feature queries](../measurements/feature-queries.md) | About 0.003 ms for a point and 0.122 ms for a 64 × 64 box | Queries against an existing index through Wasm JSON output. Building the index and decoding results in JS cost extra. |
| [Feature state](../measurements/map-session/feature-state.md) | One toggle sent 51 bytes. Wasm base p50 was 0.081 ms at 1,000 entries and 0.537 ms at 10,000. | Submission through RGBA with one visible point. Comparing a changed selection array still takes a linear scan. |
| [Inline GeoJSON](../measurements/structural-edits/geojson-submit.md) | Moving one of 10,000 points reduced submission through render from 15.38 to 3.03 ms and payload from 954,873 to 191 bytes. | A source edit changes geometry. A hover can leave geometry untouched. |
| [Chicago line paint](../measurements/integration/typed-paint-frames/README.md) | Direct columns saved at most 1.06% of median paired frame time. | This tested line paint delivery. It does not bound the cost of all expression evaluation. |
| [Continuous replay](../measurements/continuous-replay.md) | Bright pan p50 2.58 ms and p95 2.87 ms | Moving camera, 512 × 512 at DPR 1. Keep this as a control for added overhead. |

In the [stationary fade replay](../measurements/stationary-fades.md), saving the background reduced median CPU time per frame from 4.921 to 1.376 ms on Bright and from 2.572 to 0.589 ms on Basic. Adding placement reuse moved those figures to 1.357 and 0.602 ms respectively. The [direct Globe replay](../measurements/stationary-fades.md#direct-globe-output) measured **four draws together** at 1062 × 420 CSS pixels and DPR 2. Their total fell from 35.05 to 15.99 ms while Wasm memory rose from 20.31 to 27.13 MiB. These runs measured stationary fades. Savings during hover remain unknown.

## Can a queryable map reuse the background?

Today the renderer can save pixels before the first symbol during a stationary fade or a glyph-only wait. A feature-state change clears both the background and placement. The regression test `stationary_fades_track_state_changes` covers a circle below the symbols that must change color immediately. Keeping the old snapshot in that case would hide the edit.

The first constraint for hover is picking. In `crates/core/src/lib.rs`, both snapshot capture and restoration require `index.is_none()`. Skipping lower layers also skips their query records. Measure a queryable session first. Compare it with an otherwise identical session driven by a scripted selection without picking to isolate the potential gain. If the queryable case needs a second large cache or cannot preserve hit order, keep the full redraw.

For a prototype, keep at most one snapshot per renderer within the existing 64 MiB pixel budget. Choose a stable boundary before the earliest layer that can change, including animated layers. Use feature-state dependencies and scoped source and source-layer identity to rule out unrelated edits. A cached prefix must contain no pixels from a later opaque pass. Keep existing exclusions for heatmaps and unsupported warps. Redraw on uncertain dependencies, camera changes or changes to resources used below the boundary.

## Proposed replay and acceptance criteria

1. Keep the [47-frame cache replay](../measurements/cache-replay.md) as a correctness control. Add a separate hover sequence using the Bright and direct Globe sizes above. Test a settled map without a fade as well as a hover during a fade. Include the first copy, repeated toggles between two IDs, clearing selection, unrelated state, pan and zoom.
2. Compare an upper overlay with a lower base layer, with picking enabled and disabled. Count eligible frames, actual restores and reasons for misses before implementing a new cache. If ordinary hover never reaches the existing capture path, account for the cost of creating a snapshot after the camera stops.
3. Compare RGBA and fade flags on every frame against a full redraw with identical inputs and timestamps. Query overlapping features above and below the boundary. Change a circle radius under a stationary pointer and verify hit order and IDs after presentation. A failed presentation must preserve the previous hits.
4. Alternate baseline and candidate runs. Report p50 and p95 frame time, submission through presentation separately, peak Wasm pages (64 KiB each) and retained index bytes. Include a same-build control. Proceed only if queryable hover improves beyond noise without a repeatable pan regression or excessive memory growth.

Defer placement-only changes and per-feature paint caches until a profile identifies a larger cost. Compare any prototype with the partial redraw path where both apply.
