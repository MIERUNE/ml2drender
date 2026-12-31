---
type: Issue
title: Adoption questions for ADR 0004
status: deprecated
---

# Adoption questions for ADR 0004

This issue is closed. [ADR 0004](../decisions/0004-reactivity.md) was accepted on 2026-12-30. The text below keeps the evidence and the reasoning. Current status is in the [workflow roadmap](interactive-map-roadmap.md) and the [draft contract](interactive-map-api.md).

## Outcome

| Question | Decision |
| --- | --- |
| What leaves `MapRenderer`? | Its edits and continuous-frame hooks, in 2.0. See [the remaining work](map-renderer-slimming.md). |
| What keeps feature state after a source is replaced? | The feature ID, as in a fresh session. Use stable IDs or `promoteId` for selections. |
| Do sprites and glyphs refresh at an unchanged URL? | No. They are immutable per URL within a session. |
| How do overlays refer to the base style? | Through `slots` or `beforeId` for order and `baseSources` for data (#479). Scopes stay isolated otherwise. |
| What does one invalid overlay stop? | The whole submission by default. With `retain-last-valid` (#490), the default of the framework packages, only its own scope, including new selections in it. |
| Who retries a failed download? | Later draws after a growing delay by default, or only the host with `retryPolicy: 'manual'`. `retryFailed()` works in both. |

## Trial in an application

[`examples/places`](../../examples/places/README.md) is one application written with both framework packages: a list, filters and a clustered map that share selection and hover, three basemaps, a highlighted basemap building, an editable expression and a retry. Its browser tests run the same checks on both. The basemap server is replaced by one that can delay or fail tiles.

**What held.** Both versions behave the same.

- A building highlighted through `baseSources` returned after a switch to a basemap without buildings and back, also with tiles 300 ms late. Meanwhile the submission carried a `missing-source` diagnostic. The slot, given as a list of candidate layers, needed no change for the basemap that lacked them all.
- A selected place stayed selected while a filter removed it and brought it back, with `promoteId`.
- `retryFailed()` recovered the failed tiles without moving the map.
- With `retain-last-valid`, a broken expression left basemap switches and the camera working, and its diagnostic stayed on later camera updates.

**What `<Map>` lacked.** Each version first needed the same 94 lines around the component: a second motion helper for flights, clicks and hover with their timing, and a way to keep the session. `<Map>` now offers `flyTo` and `easeTo`, `onClick` and `onHover`, and `getSession()`, and the lines are gone. The shared parts are `attachMapPicking` and `flyTo`/`easeTo` of `attachMapCanvas` in `@ml2drender/wasm`. The framework packages also default to `retain-last-valid`. Sessions created directly still default to `reject`.

**Limits, now part of the decision.**

- An invalid layer holds back its whole scope. While the expression was broken, a new selection in the same overlay did not appear either. With the default `reject`, the basemap did not switch either.
- With `generateId`, removing the first point moved the selection to the next one. The state follows the ID, as declared.

## Implemented in #474

- Both JavaScript bindings accept `sourceVersions` on the base snapshot and each overlay. A matching token for the same source and scope reuses the previous capture. When a submission is pending, it alone supplies the tokens. Removing a source or omitting the token breaks reuse. Other sources keep their normal capture behavior. With `immutable: true`, callers must still replace each changed ancestor.
- The session reports `unsupported` for ignored 2D declarations, including nonzero runtime `view.pitch`, terrain, fill extrusions and unsupported source types that pass validation. An applied or unchanged declaration can carry diagnostics. Missing overlay sources produce `missing-source`. Invalid declarations still reject with `invalid`. The [shared tests](../../packages/ml2drender/tests/versions-diagnostics.ts) exercise both bindings.

## Checks from before acceptance

- **Symbol fade continuity across `setStyle` (`#345` remainder — implemented in `#547`)**: `set_compiled_style` now preserves compatible `symbol::fade::Fades` via `Fades::remap` when sprite, glyph, projection, source and symbol layout compatibility hold, retiring fades on incompatible changes and always calling `invalidate_frame()` so stale placement boxes never leak into `FeatureIndex` (`set_style_preserves_compatible_symbol_fades_without_stale_queries`).
- **Session validation (#347).** Keep root extensions such as `id` admissible. Check the [scope-specific policy](renderer-cooperation-and-roadmap.md#decide-which-findings-block-publication) for nested fields and unsupported source types in both bindings.

The session changes in #345, #347 and #348 addressed partial delivery, strict validation and in-place refresh. Test cache expiry with a controlled cache clock while holding animation time fixed. Advancing animation time alone must leave cache freshness schedules unchanged.

For the host boundary, see [controlled camera and time](interactive-map-api.md#controlled-camera-and-time). Compare React and Svelte behavior against the [session measurements](../measurements/map-session/README.md), including a rapid zoom while downloads are outstanding.

## When should the host draw again?

A slow tile and a fading label can coexist. Polling on every animation frame until the tile arrives wastes CPU. Waiting only for the tile freezes the fade. The [session contract](interactive-map-api.md#public-contract) separates resource notifications from animation ticks. A failed progressive download also needs a retry opportunity.

| Event | Host action | What a click uses |
| --- | --- | --- |
| A new declaration applies or a resource invalidates the view | Schedule one draw. Coalesce repeated notifications. | Last presented frame |
| A preview is presented with `isLoading` true and `needsRedraw` false | Wait for resource arrival, user input or a host-initiated retry. | Preview |
| Wasm reports a failed progressive download via `onError` | Keep the current image and apply the host’s retry policy (none, backoff, network online or auth refresh). See [retry handling](#retry-after-a-failed-download). | Last presented frame |
| A frame is presented with `needsRedraw` true | Schedule the next animation tick even if downloads are pending. | That frame |
| A draw throws or a late frame fails the presentation check | Keep the previous presentation. Preserve any outstanding redraw request. | Last presented frame |

### Retry after a failed download

The [Sans-IO principle](../decisions/0001-pure-rust-sans-io-core.md) leaves retry policy to the host. In progressive mode (`@ml2drender/wasm`), `createMapSession` accepts `retryPolicy: 'backoff' | 'manual'` (default `'backoff'`: 1s..60s exponential delay on later draws; `'manual'`: never retries automatically on pans, fades, or clock advances) and exposes `session.retryFailed()` on `DisplaySession` / `MapSession` to clear failure backoff and schedule a redraw immediately on host demand (coalescing repeated calls and skipping 404/`null` and pending downloads). Progressive subscriptions also pass per-subscription `AbortSignal`s so retiring a core or disposing detaches its consumers quietly without reporting cancellation as a download failure (while panning within one live core keeps departed tiles quieted rather than aborted so return trips and zoom previews can reuse them).

### Proposed recovery contract

The implementation differs in one point: by default, later draws retry after a delay. `retryPolicy: 'manual'` follows the proposal.

1. **While loading**, let a custom loader keep its promise pending across attempts. Keep sharing the request while consumers still need it. Success invalidates the current view if the result is relevant.
2. **After rejection**, report the failure and keep it distinct from a missing resource (`null`). Preserve usable stale data. A pan, fade or unrelated redraw must not retry a continuously needed failed resource on its own.
3. **On host request**, allow immediate recovery without a camera or style change. One option is `session.retryFailed()`, which would request a redraw. At draw time, retry only failures still needed by the current source generation. Coalesce repeated triggers and skip pending requests. Decide whether leaving and re-entering the viewport resets a failure.
4. **When demand ends**, detach each obsolete consumer. Cancel the underlying operation and any loader retry delay only when the last consumer leaves. Ignore late success and failure even if the same URL is requested again. Cancellation must not report a download failure.

Replacing or disposing a session detaches its consumers (#558). Panning away keeps the download, so that a return trip can use it.

**Migration.** A custom loader that relies on retries during later draws would need to retry within its promise or use the host recovery trigger after rejection. A loader may also choose to stop after the first failure. Decide separately whether the default loader retries, how it bounds attempts and when it reports errors. A complete render must still be able to fail promptly.

### Proposed host test

Fail the last tile after a fade settles. Advance the cache clock and draw repeatedly. With retries disabled, expect one loader call. In a separate run, trigger recovery twice immediately after failure and expect one new attempt, then a presentation without a gesture. Repeat with a loader that retries inside its original promise. Return `null` as a control and verify that retrying failures skips it.

Share a pending request between two consumers. Detach one and verify that the other still receives the result. In a second run, detach both during a retry delay and verify cancellation. Replace the source with the same URL, then resolve or reject the obsolete request. Neither result may affect the replacement or wake a disposed session.

Start with A visible. Apply B and hold a tile response. Present B’s preview, advance the fade clock until it settles, then hold the clock still. With no input or resource arrivals, the render count should stop increasing. Release the tile while another render is in flight. The follow-up frame must include the tile. In a host that allows concurrent draws, also let the older draw complete last and verify that it cannot replace the newer presentation. Repeat with several arrivals in one turn and check that the host schedules only one follow-up draw.

For a host that serializes draws, a single dirty flag is enough. Clear it **before** starting a draw. An invalidation during the await sets it again. Clearing it on completion can lose the only notification that a tile arrived. Keep this scheduling choice in the adapter so static requests need no event loop.

### What should a loading indicator promise?

A frame’s `image.isLoading` describes missing inputs at draw time. The Wasm backend can also refresh usable stale data in the background while that flag is false. An applied revision can still be waiting for its first presentation. Neither a false loading flag nor an empty download queue guarantees that the screen shows the latest declaration.

Start with the existing submission outcomes, frame flags and error callback. Test a spinner for missing data and an indicator for unapplied or unpresented edits separately in React and Svelte. Consider a separate status store if those adapters must reconstruct the same state independently. A refresh that returns identical bytes should never move a marker or replace its picking index solely to signal progress.

## Application integration risks

Before choosing an adapter, check the [workflow limits](interactive-map-roadmap.md#workflow-support) for browser controls, projection and concurrency. A working component probe still leaves canvas upload, resizing, focus, input, teardown, and collecting/ordering fragments contributed by scattered UI components to the application. Compare a main-thread session with a worker-owned session using the same Svelte map, base switch and Places overlay. Measure input latency, frame times and the cost of transferring data and pixels. Tie asynchronous queries to the displayed revision and sequence. Use those results to decide where to collect fragments and how to isolate failures before committing to a shared adapter API.

A camera-only submission can scan an entire mutable GeoJSON collection: a synthetic 50,000-point collection measures ~15.4 ms median in `capture()` under default mutable capture versus ~0.0013 ms with `immutable: true`. Test a mutable Svelte 5 camera alongside stable large GeoJSON using per-source `sourceVersions` (or global `immutable: true` only when callers replace every changed ancestor). The [equal submission measurements](../measurements/map-session/README.md#equal-submissions) cover smaller inputs.
