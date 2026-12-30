---
type: Issue
title: Adoption questions for ADR 0004
status: draft
---

# Adoption questions for ADR 0004

The [workflow roadmap](interactive-map-roadmap.md) owns implementation status for both bindings. This issue asks what must be settled before accepting [ADR 0004](../decisions/0004-reactivity.md). The [draft contract](interactive-map-api.md) describes observable behavior.

## Proposed acceptance criteria

Resolve each question by checking the promised behavior or narrowing the ADR explicitly. Acceptance does not require every roadmap item to ship.

1. **API boundary.** Preserve independent rendering and interactive continuity. For each proposed breaking change, map existing callers to the replacement and run the [migration scenarios](interactive-map-api.md#migration-scenarios). The exact set of methods to move remains open.
2. **Atomic updates.** Replay initial load, incremental edits and replacement with the same invalid declarations. Agree on the scope of strict validation. A rejected candidate must preserve both the last applied state and any valid fallback.
3. **Visual continuity and identity.** Define which layers and sources survive replacement. Demonstrate compatible symbol fades or document the reset boundary. Compare settled pixels and picking against a fresh session. During a failed presentation, clicks must still target the previous frame.
4. **Resource lifecycle.** Specify which URLs are immutable, what may be refreshed in place and how a stale response is discarded. Confirm the [host-owned retry and cancellation boundary](#retry-after-a-failed-download) so a stationary map can recover from transient failure without a fixed library schedule or unrelated state changes. A superseded request must never wake a disposed session.

## Open decisions

- **`MapRenderer` slimming scope and migration**: `MapRenderer` deprecates its imperative edits (`setStyle`, `editLayers`, `setPaintProperty`, `setLayoutProperty`, `setFilter`, `setLayerZoomRange`) and continuous-frame hooks (`onInvalidate`, `onError`, `symbolFadeDuration`, `isLoading`, `isFading`), to be removed in 2.0. `globalState` covers variants of paint, layout and filters. The Python and Swift renderers have neither the edits nor the hooks. Before removal, move the browser demo to an internal API, because it draws projected views as they load and [sessions do not support them](interactive-map-roadmap.md), then migrate the tests and benchmarks that use these members.
- **Source replacement and `feature-state` identity**: when a source is replaced with unchanged ID, type, and options, `MapSession` currently reapplies declared `featureState` by feature ID, matching a fresh session ([session-reconciliation.md](session-reconciliation.md)). With `generateId: true` or a URL-backed GeoJSON whose records reorder, the same textual ID can refer to a different feature. Alternatives: keep fresh-session equivalence and recommend stable IDs / `promoteId`, or introduce explicit source generations / reset semantics. Next check: test ID-reassignment cases against [complete replacement](../measurements/structural-edits/geojson-submit.md) and scoped queries.
- **Sprite and glyph freshness (`#348` remainder)**: stale-while-revalidate refreshes expired tiles, images, TileJSON, and GeoJSON in place, but sprites and glyphs never expire and do not reflect updated contents served at an unchanged URL. Alternatives: extend stale-while-revalidate to sprites and glyphs (invalidating dependent symbol/pattern buckets on byte change) or document sprites and glyphs as immutable per URL. Next check: measure the memory and redraw cost of revalidating sprite JSON/PNG and glyph ranges vs. URL versioning.
- **Explicit cross-scope source references and named layer slots**: `#479` added opt-in named overlay `slots` (coexisting with `beforeId`) and explicit read-only `baseSources` bindings while preserving default scope isolation. The [application trial](#trial-in-an-application) covered highlights and slots across basemap switches with delayed tiles.
- **Fault isolation for an invalid overlay fragment**: whole-snapshot atomic rejection remains the default so the displayed map stays consistent, and `#490` added opt-in `overlayErrorPolicy: 'retain-last-valid'` to keep valid sibling overlays and camera updates moving while quarantining an invalid scope with diagnostics. The [application trial](#trial-in-an-application) favors `retain-last-valid` as the default of the framework packages, where separate components own the overlays. Decide this, and whether valid `featureState` should still apply while the layers of its scope are invalid.

## Trial in an application

[`examples/places`](../../examples/places/README.md) is one application written with both framework packages: a list, filters and a clustered map that share selection and hover, three basemaps, a highlighted basemap building, an editable expression and a retry. Its browser tests run the same checks on both. The basemap server is replaced by one that can delay or fail tiles.

**What held.** Both versions behave the same.

- A building highlighted through `baseSources` returned after a switch to a basemap without buildings and back, also with tiles 300 ms late. Meanwhile the submission carried a `missing-source` diagnostic. The slot, given as a list of candidate layers, needed no change for the basemap that lacked them all.
- A selected place stayed selected while a filter removed it and brought it back, with `promoteId`.
- `retryFailed()` recovered the failed tiles without moving the map.
- With `retain-last-valid`, a broken expression left basemap switches and the camera working, and its diagnostic stayed on later camera updates.

**What `<Map>` lacks.** Each version needs the same 94 lines of `src/host.ts` around the component.

- Moving the camera with an animation. The controller inside `<Map>` owns a motion helper, but the application cannot reach it. It has to run a second one and stop it on every gesture.
- Clicks and hover. The application has to find the canvas, tell a click from a drag, drop outdated hover results and ask again when the map moves under a resting pointer.
- The session, for `retryFailed()` and queries from outside `<Map>`. The only way is to keep it from `createSession`, which is also the only way to set `queryable` and `overlayErrorPolicy`.

**Limits to decide on.**

- An invalid layer holds back its whole scope. While the expression was broken, a new selection in the same overlay did not appear either. With the default `reject`, the basemap did not switch either.
- With `generateId`, removing the first point moved the selection to the next one. The state follows the ID, as declared.

## Implemented in #474

- Both JavaScript bindings accept `sourceVersions` on the base snapshot and each overlay. A matching token for the same source and scope reuses the previous capture. When a submission is pending, it alone supplies the tokens. Removing a source or omitting the token breaks reuse. Other sources keep their normal capture behavior. With `immutable: true`, callers must still replace each changed ancestor.
- The session reports `unsupported` for ignored 2D declarations, including nonzero runtime `view.pitch`, terrain, fill extrusions and unsupported source types that pass validation. An applied or unchanged declaration can carry diagnostics. Missing overlay sources produce `missing-source`. Invalid declarations still reject with `invalid`. The [shared tests](../../packages/ml2drender/tests/versions-diagnostics.ts) exercise both bindings.

## Checks before acceptance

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

1. **While loading**, let a custom loader keep its promise pending across attempts. Keep sharing the request while consumers still need it. Success invalidates the current view if the result is relevant.
2. **After rejection**, report the failure and keep it distinct from a missing resource (`null`). Preserve usable stale data. A pan, fade or unrelated redraw must not retry a continuously needed failed resource on its own.
3. **On host request**, allow immediate recovery without a camera or style change. One option is `session.retryFailed()`, which would request a redraw. At draw time, retry only failures still needed by the current source generation. Coalesce repeated triggers and skip pending requests. Decide whether leaving and re-entering the viewport resets a failure.
4. **When demand ends**, detach each obsolete consumer. Cancel the underlying operation and any loader retry delay only when the last consumer leaves. Ignore late success and failure even if the same URL is requested again. Cancellation must not report a download failure.

The current `WasmBackend.follow` calls `fetch` without a consumer signal. The loader receives the shared request’s `AbortSignal`, but panning away does not detach that progressive consumer. Resolve this before moving automatic retries into a replaceable default loader.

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

## Follow-up experiments after adoption

These experiments can proceed independently of the ADR. Measure memory and frame time before adding cache controls or changing backend concurrency.

- **Memory budget granularity**: `TileRetention` (`'lru' | 'parent' | 'none'`) expresses coarse policies, whereas dense urban tiles vary widely in decoded memory. Alternatives: keep `TileRetention` plus `MAX_CACHED_TILES` as-is, or pass an explicit byte-budget LRU limit into the Rust core for memory-rich static servers and constrained Edge Workers. Next check: measure peak Wasm and native memory across dense z14 tiles under `lru`, `parent`, and a byte-capped LRU.
- **Native backend concurrency during I/O**: Wasm shares one backend across overlapping view/state draws, whereas the Node native backend draws one frame at a time and stages a replacement handle when an update arrives during slow I/O ([map-session/README.md](../measurements/map-session/README.md#camera-updates-during-a-draw)). Next check: evaluate whether the native backend should share downloads across view changes like Wasm or keep single-draw simplicity.
- **[Background reuse during hover](hover-background-reuse.md)**. Measure queryable frames before considering a new cache.
