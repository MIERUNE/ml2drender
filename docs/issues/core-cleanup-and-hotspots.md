---
type: Issue
title: Core cleanup, hotspots and binding drift
status: deprecated
---

# Core cleanup, hotspots and binding drift

This issue is closed. The Swift and Python binding gaps (`globalState`, `featureState`, `project`/`unproject` and explicit disposal) landed in [#909](https://github.com/MIERUNE/ml2drender/pull/909), plain and packed edited `RawLines` are now covered for drawing and picking in both Mercator and projected views (`edited_raw_lines_match_fresh_render_in_plain_and_packed_forms`), and Node RSS stayed flat across 300 renders with `ttlMs: 0` (132.70 MiB steady state) and 50 short-TTL cache expiries (132.92 MiB).

Which checks remain from the audits of the renderer core and its bindings?

The [full record at `45823e88`](https://github.com/MIERUNE/ml2drender/blob/45823e88/docs/issues/core-cleanup-and-hotspots.md) lists the findings at `1c1751f`, `671f41c` and `431dac81` with the pull requests that addressed them. The cache, occlusion and cancellation bugs it describes are fixed. `fill.rs`, `line.rs`, `source.rs` and the tests have moved out of the two largest modules. What the audits measured and rejected is in [First static render](../measurements/first-static-render.md#other-changes-to-leave-alone).

## Open checks

| Area | State at `45823e88` | Next check |
| --- | --- | --- |
| Edited lines | [`RawLines`](../../crates/core/src/render/line.rs) reads plain and packed points through one path reader. | Compare drawing and picking of edited lines in both forms, including exceptional coordinates, in Mercator and projected views. |
| Node memory | [`dispose`](../../crates/napi/src/lib.rs) frees a renderer without waiting for garbage collection. | Measure resident memory over a few hundred renders with `ttlMs: 0` and after cache expiry. |
| Swift and Python | Swift has no `globalState` or `featureState`. Neither has `project` and `unproject` for a view or an explicit way to release a renderer. | Decide which of these a server or an app needs under [ADR 0007](../decisions/0007-host-bindings.md) before adding them. |
| Full and partial redraws | Both use the same [layer dispatch](../../crates/core/src/layer_draw.rs). | When a layer type gains a feature, compare an edit with a fresh frame in pixels and ordered hits. |

Compiling a style once for validation and drawing is tracked in [renderer integration](renderer-cooperation-and-roadmap.md#prioritize-reuse-of-compiled-layers). Reuse of pixels between frames is tracked in [frame reuse](frame-reuse.md).
