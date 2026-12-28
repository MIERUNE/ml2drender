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

- **`MapRenderer` slimming scope and migration**: `MapRenderer` still exposes imperative mutation and continuous-frame hooks (`setStyle`, `editLayers`, `setPaintProperty`, `setLayoutProperty`, `setFilter`, `setLayerZoomRange`, `onInvalidate`, `symbolFadeDuration`) that overlap with `MapSession`. Alternatives: remove all overlapping hooks from the public `MapRenderer` API vs. retain a minimal subset for benchmarks and low-level tests. Next check: inventory every call site in tests, benchmarks, demos, and non-JS bindings (Node, Python, Swift) before removing methods.
- **Source replacement and `feature-state` identity**: when a source is replaced with unchanged ID, type, and options, `MapSession` currently reapplies declared `featureState` by feature ID, matching a fresh session ([session-reconciliation.md](session-reconciliation.md)). With `generateId: true` or a URL-backed GeoJSON whose records reorder, the same textual ID can refer to a different feature. Alternatives: keep fresh-session equivalence and recommend stable IDs / `promoteId`, or introduce explicit source generations / reset semantics. Next check: test ID-reassignment cases against [complete replacement](../measurements/structural-edits/geojson-submit.md) and scoped queries.
- **Sprite and glyph freshness (`#348` remainder)**: stale-while-revalidate refreshes expired tiles, images, TileJSON, and GeoJSON in place, but sprites and glyphs never expire and do not reflect updated contents served at an unchanged URL. Alternatives: extend stale-while-revalidate to sprites and glyphs (invalidating dependent symbol/pattern buckets on byte change) or document sprites and glyphs as immutable per URL. Next check: measure the memory and redraw cost of revalidating sprite JSON/PNG and glyph ranges vs. URL versioning.
- **Per-source change tokens for large inline GeoJSON (`sourceVersions`)**: with default mutable capture (`immutable: false`), a camera-only submission over 50,000 GeoJSON points spends ~15.4 ms in `capture()` alone (~0.0013 ms with `immutable: true`), exhausting a 60 fps budget before rendering starts. Alternatives: force callers into global `immutable: true` (losing in-place mutation detection everywhere) vs. allow optional per-source revision tokens (`sourceVersions` on `MapSnapshot` and `MapOverlay`, outside Style Spec JSON) that skip capturing unchanged sources while keeping deep comparison for unversioned sources. Next check: implement `sourceVersions` and measure 50,000-point camera-pan and layer-paint submissions against default and `immutable: true`.
- **Non-fatal diagnostics for unsupported 2D declarations**: `MapSession` currently applies `fill-extrusion`, `terrain`, unsupported source types and runtime `view.pitch` silently without a diagnostic, hiding why 3D features do not render. Alternatives: reject unsupported declarations (breaking unmodified styles like Liberty) vs. keep `status: 'applied'` and emit structured `SessionDiagnostic` entries (`code: 'unsupported'`, distinct from `'missing-source'` and `'invalid'`) consistently across initial submission, incremental edits and replacement. Next check: add `code` to `SessionDiagnostic` and verify identical diagnostics across all update paths.
- **Explicit cross-scope source references and named layer slots**: strict scope isolation prevents an overlay from referencing a base-map source (e.g. highlighting a basemap vector source), while `beforeId` falls back to the end when switching basemaps with different layer IDs. Alternatives: keep strict isolation and `beforeId` only vs. add explicit read-only base-source bindings and named drawing slots that coexist with `beforeId`. Next check: settle the P0 capture and diagnostic gaps before designing cross-scope bindings and slots.
- **Fault isolation for an invalid overlay fragment**: whole-snapshot atomic rejection is currently intentional—any invalid overlay rejects the entire submission so the displayed map stays consistent. In a multi-component app, however, one malformed overlay fragment blocks unrelated updates (camera movement, base-map switches, or sibling overlays) until removed. Alternatives: keep whole-snapshot atomic rejection and make the host/collector isolate faulty fragments before `submit()`, vs. per-scope quarantine that keeps only the invalid scope at its last valid state with diagnostics while applying the rest. Next check: evaluate both options in a multi-component app prototype before locking ADR 0004.

## Checks before acceptance

- **Symbol fade continuity across `setStyle` (`#345` remainder)**: `set_compiled_style` preserves paint transitions and raster fades when layer and source identity survive, but still drops active `symbol::fade::Fades`. Next check: preserve symbol fades across `setStyle` without leaking stale placement boxes into `FeatureIndex`, and replay interrupted symbol fades against a warm session.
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

The [Sans-IO principle](../decisions/0001-pure-rust-sans-io-core.md) leaves retry policy to the host. Today the Wasm session adapter records a deadline per failed URL. The delay starts at one second and doubles up to one minute. Expiry alone does not wake the session. A later draw can retry after the deadline, but a host requesting immediate recovery before it expires cannot bypass it.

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

Before choosing an adapter, check the [workflow limits](interactive-map-roadmap.md#workflow-support) for browser controls, projection and concurrency. A working component probe still leaves canvas upload, resizing, focus, input, teardown, and collecting/ordering fragments contributed by scattered UI components to the application. Building a framework-neutral browser host layer (including deterministic fragment collection and ordering) before packaging thin Svelte and React adapters keeps lifecycle logic consistent without duplicating it across frameworks.

A camera-only submission can scan an entire mutable GeoJSON collection: a synthetic 50,000-point collection measures ~15.4 ms median in `capture()` under default mutable capture versus ~0.0013 ms with `immutable: true`. Test a mutable Svelte 5 camera alongside stable large GeoJSON using per-source `sourceVersions` (or global `immutable: true` only when callers replace every changed ancestor). The [equal submission measurements](../measurements/map-session/README.md#equal-submissions) cover smaller inputs.

## Follow-up experiments after adoption

These experiments can proceed independently of the ADR. Measure memory and frame time before adding cache controls or changing backend concurrency.

- **Memory budget granularity**: `TileRetention` (`'lru' | 'parent' | 'none'`) expresses coarse policies, whereas dense urban tiles vary widely in decoded memory. Alternatives: keep `TileRetention` plus `MAX_CACHED_TILES` as-is, or pass an explicit byte-budget LRU limit into the Rust core for memory-rich static servers and constrained Edge Workers. Next check: measure peak Wasm and native memory across dense z14 tiles under `lru`, `parent`, and a byte-capped LRU.
- **Native backend concurrency during I/O**: Wasm shares one backend across overlapping view/state draws, whereas the Node native backend draws one frame at a time and stages a replacement handle when an update arrives during slow I/O ([map-session/README.md](../measurements/map-session/README.md#camera-updates-during-a-draw)). Next check: evaluate whether the native backend should share downloads across view changes like Wasm or keep single-draw simplicity.
- **[Background reuse during hover](hover-background-reuse.md)**. Measure queryable frames before considering a new cache.
