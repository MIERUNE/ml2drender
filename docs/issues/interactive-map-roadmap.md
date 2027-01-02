---
type: Issue
title: Interactive map roadmap
status: draft
---

# Interactive map roadmap

The goal is to support the workflows of [MapLibre GL JS](https://maplibre.org/maplibre-gl-js/docs/API/classes/Map/) through an API that a React or Svelte component can own. The baseline is [GL JS 6.23.0](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/ui/map.ts). Count a workflow as covered when the user can perform it and observe the result through the public API. A matching method name or a passing image fixture alone cannot establish interactive parity.

## Workflow support

This is the single workflow inventory for the TypeScript sessions. Update the affected row and its evidence when a binding changes. Priority describes delivery order. Implementation describes only the named operation. **Implemented** covers the stated scope, **Partial** requires a narrower workflow or a host workaround, and **Missing** means the session packages do not provide it. The last column records checks separately. See [ADR 0004](../decisions/0004-reactivity.md) for the settled principles and the [session guide](../map-sessions.md) for semantics.

| Priority | Workflow | Implementation | Availability and limits | Evidence or next check |
| --- | --- | --- | --- | --- |
| P0 | Submit a complete declaration atomically | Implemented | Both bindings keep the latest valid update. A rejected style cannot apply its camera separately. | [Pending submissions](../map-sessions.md#submission-outcomes-and-disposal) |
| P0 | Validate styles across update paths | Implemented | Both bindings check session declarations and report non-fatal diagnostics (`code: 'unsupported'`) for unsupported 2D features (`pitch`, `terrain`, `fill-extrusion`, unsupported source types) that otherwise pass validation. The [accepted range](renderer-cooperation-and-roadmap.md#decide-which-findings-block-publication) is the same for an initial style, an edit and a replacement. | Keep new fields and source types in the [shared tests](renderer-cooperation-and-roadmap.md#verify-each-path). |
| P0 | Project markers and unproject clicks | Implemented | Both use the presented frame for flat, identity, projected CRS and zero-pitch globe views. | [Camera comparisons](../measurements/map-session/README.md) |
| P0 | Edit and inspect layers and sources across style swaps | Partial | Both support scoped overlays, structural edits, named overlay `slots` and read-only `baseSources` (#479), and opt-in per-scope fault isolation via `overlayErrorPolicy: 'retain-last-valid'` (#490). Unsupported patches use full replacement. Applications retain the declaration for inspection. | Test selection, slots and base-source references across A → B → A with delayed resources and missing anchors. |
| P0 | [Pick rendered features](../map-sessions.md#queries-of-the-displayed-frame) | Partial | Both require `queryable: true`. CSS points, boxes and viewport queries cover circles, fills, lines and placed symbols. | Compare mixed draw order and tile fragments with GL JS. |
| P0 | Control camera gestures and motion | Partial | Both support flat Mercator (`transformMercatorView`, `fitMercatorBounds`, `createMercatorMotion`) and globe (`transformGlobeView`, `createGlobeMotion`, #533) pan, zoom, rotation, flight and inertia; `attachMapCanvas` (#482, #496, #533, #535) wires pointer, touch, wheel, keyboard navigation, dynamic `projection`, and opt-in `pixelPan` driving `renderer_set_pixel_pan` on north-up pans. Identity views lack equivalent camera helpers. | Test interruptions and `pixelPan` on real input devices. |
| P0 | Add, update and remove runtime images | Implemented | Both accept encoded or RGBA images with pixel ratio and SDF metadata. Overlays share a namespace. | [Runtime image checks](../measurements/map-session/README.md#runtime-images) |
| P1 | Change feature selection | Implemented | Both send sparse changes against a known handle revision and recover with full state. Mutable input comparison still costs a scan. | [Transfer measurements](../measurements/map-session/feature-state.md) |
| P1 | Replace inline GeoJSON data | Implemented | Both accept complete replacements. Only [eligible edits](#inline-geojson-patches) use a sparse patch. Default mutable capture (#488 shared object shapes) still scans large collections on camera-only updates unless opted out via `sourceVersions` (#474) or `immutable: true`. | [Submission through render](../measurements/structural-edits/geojson-submit.md) |
| P1 | Query source features and inspect clusters | Implemented | Both sessions (`PresentedMap`, #550) and `WorkerPresentedMap` expose `querySourceFeatures`, `getClusterExpansionZoom`, `getClusterChildren` and `getClusterLeaves` (requiring `queryable: true`) with overlay scope resolution and frame-aligned detached snapshots. | `crates/core/src/query/source.rs`, `packages/ml2drender/tests/queries.ts` and `packages/ml2drender/tests/worker-session.ts` cover loaded vs. displayed features, hidden layers, `promoteId`, world deduplication, cluster pagination and expiration. |
| P1 | Render while resources load | Partial | Wasm supports progressive draws with positive TTL and LRU retention. Node draws complete frames serially per handle and can stage another handle during I/O. | [Camera updates during a draw](../measurements/map-session/README.md#camera-updates-during-a-draw) |
| P1 | Observe loading and failures | Partial | Both bindings and `WorkerMapSession` return submission outcomes and expose `retryFailed()`. Wasm progressive sessions expose `isLoading` on frames and on `session.presented`, `onError`, `retryPolicy: 'backoff' | 'manual'`, immediate host recovery via `session.retryFailed()` (#558), and per-subscription `AbortSignal` detachment on core retirement/disposal. | [Test retries and redraw scheduling](reactivity.md#when-should-the-host-draw-again). |
| P1 | Refresh cached resources | Partial | Wasm refreshes expired tiles, images, TileJSON and GeoJSON. Sprites and glyphs are [immutable per URL](../decisions/0004-reactivity.md). | Change the sprite or glyph URL of a displayed style and compare with a fresh session. |
| P1 | Animate changes across style replacements | Partial | Wasm supports timed paint transitions, raster fades and compatible symbol fade continuity across `setStyle` (#547). Node draws static frames. | Rust tests cover paint interruption in `transition_delay_interruption_zero_duration_and_static_reset` and symbol fade continuity in `set_style_preserves_compatible_symbol_fades_without_stale_queries`. |
| P1 | Encode a displayed image | Implemented | Both bindings encode a frame without the renderer that drew it. | Add a test that encodes PNG, WebP and JPEG after a style replacement and after disposal. |
| P1 | Mount an interactive React or Svelte map with packaged controls | Partial | Framework-neutral building blocks ship in `@ml2d/render`: `DisplaySession`/`presentFrame` (#475), `OverlayCollector` (#480), `createCanvasPresenter`/`attachMapCanvas` supporting `DisplaySession`, `WorkerMapSession`, globe projection and `pixelPan` (#482, #496, #507, #533, #535, #538), and `createWorkerSession`/`serveWorkerSession` (#520, #541). The React and Svelte 5 adapters (#543) are the packages `@ml2d/react` and `@ml2d/svelte` in `packages/`, not published yet. | Validate focus, reduced motion and touch behavior across real devices before publishing the framework packages. |
| P1 | Tilt and roll the map, with buildings and terrain | Partial | Sessions draw with pitch 0 and report an `unsupported` diagnostic for `view.pitch`. There is no roll. WebGPU sessions draw buildings, but the standard CPU module skips them. Styles with terrain go to the CPU, which skips it too. Both backends already draw all of these in the core. | Compare clicks and `project` with the tilted frame on both backends, including a fallback from WebGPU to the CPU. |
| P2 | Use arbitrary projected views in a session | Implemented | [Projected sessions](../../README.md#use-a-projected-crs-in-a-session) support camera updates, screen coordinates and picking in Wasm, Node and workers. `projectedBatches` draws and picks [data in the units of the CRS](../measurements/untiled-batches.md). Browser gestures and animations use the displayed grid. | [Camera and picking tests](../../packages/ml2drender/tests/projected-session.ts) and [gesture tests](../../packages/ml2drender/tests/browser.ts) |

Both backends draw buildings, terrain, sky and steep views in the core. The [software perspective](software-perspective.md) record and the [WebGPU prototype](../../examples/webgpu-prototype/README.md#buildings-and-terrain) describe the limits of each. Sky and fog are not drawn together with terrain yet.

## Inline GeoJSON patches

The shared planner in `packages/ml2drender/src/snapshot.ts` considers two inline FeatureCollections with unchanged source options and collection fields outside `features`. Clustering, generated IDs and source filters exclude the fast path. IDs must be unique strings or safe integers from the feature ID or a string `promoteId` property. Numeric 7 and string "7" share a key.

Surviving rows keep their relative order. Rows may change in place or disappear, and new rows append at the end. Upserts plus removals must fit `max(8, new feature count / 4)`. The planner can fall back earlier. Ineligible data edits send the complete data, and a source option change can require full style replacement. These thresholds describe the current implementation and carry no API guarantee.

## Session checks

These remain from the [session contract](../map-sessions.md).

- **Delayed camera decisions.** Test delayed acceptance, clamping and rejection, with a React commit delayed by a frame and a nested Svelte update. Record input to acceptance and acceptance to presentation separately and compare p50 and p95 with a direct controller under the same load.
- **Hover.** Discard a stale hover result when the pointer moves within one frame, and when a delayed result for an older frame arrives.
- **Image names.** Overlays share one namespace. Separate names per overlay would need a lookup by scope after evaluating the name.
- **Borrowed sources.** Test a highlight over base buildings when a replacement style drops the building source.
- **Dense selections.** The [hover experiment](hover-background-reuse.md) asks how much drawing remains after a small transfer.

## Migration scenarios

A replacement API may change how callers construct a renderer, supply a loader or configure caches. Exercise these scenarios through both the old and proposed entry points. Record the call-site changes and any intentional behavior differences for each affected [binding](../decisions/0007-host-bindings.md).

1. **Independent output.** Render a tile and a camera view with separate request contexts. Give the same resource URL different bytes in each context. Compare each result with an isolated render, including when requests overlap or one is cancelled. Reuse of a Wasm instance must never expose another request’s resource bytes, camera or animation state.
2. **Resource exchange.** Let a host collect requests from one round into a batch and fulfill a later round of glyph requests. Exercise valid bytes, an empty response, an explicitly missing resource and a rejected load. A host that selects no retries must be able to fail a complete render promptly. A progressive host may keep displaying available data and [recover on its own schedule](reactivity.md#retry-after-a-failed-download).
3. **Memory and freshness.** Run successive independent draws without retaining decoded buckets between requests, then repeat with a warm renderer. Compare pixels, resource reads and peak Wasm pages. Today `cache.ttlMs: 0` couples several Wasm choices, including instance sharing and bucket retention. A new API may separate those controls. The host must still be able to reuse its byte cache independently.
4. **Interactive continuity.** Change the camera while a resource is in flight. Keep queries on the displayed frame until the next presentation succeeds. Ensure obsolete completions cannot overwrite a newer source or revive a disposed session.

## Evidence required for each addition

- **React** — Use committed effects and `useSyncExternalStore`. Strict Mode remounts must release only the old registration. Equal inputs must avoid compilation, bucket eviction and unnecessary Wasm calls.
- **Svelte 5** — Read nested proxy values during the effect. A direct mutation must update the map without forcing callers to clone the style. Store subscription supplies the initial value synchronously and cleans up on unmount.
- **Lifecycle** — Recreate equal props 100 times, mutate a nested filter twice before initialization and unmount a source and its layer in both orders. Expect no extra backend updates, the final filter on first draw, and identical teardown. Restore missing assets without a remount.
- **Both** — Submit before initialization, invert completion order, reject a malformed edit, replay a saved interaction and dispose mid-flight. Compare visible output and observed identities with a fresh session. Check for unnecessary redraws and retained resources.
- **GL JS comparison** — Pin the reference revision and record inputs, tolerances, timing boundaries and known differences. Use the same scene in both bindings. Keep the stronger guarantees of atomic publication, explicit presentation identity and headless replay independently tested.

## Follow-up experiments

Measure memory and frame time before adding cache controls or changing backend concurrency.

- **Memory budget granularity**: `TileRetention` (`'lru' | 'parent' | 'none'`) expresses coarse policies, whereas dense urban tiles vary widely in decoded memory. Alternatives: keep `TileRetention` plus `MAX_CACHED_TILES` as-is, or pass an explicit byte-budget LRU limit into the Rust core for memory-rich static servers and constrained Edge Workers. Next check: measure peak Wasm and native memory across dense z14 tiles under `lru`, `parent`, and a byte-capped LRU.
- **Native backend concurrency during I/O**: Wasm shares one backend across overlapping view/state draws, whereas the Node native backend draws one frame at a time and stages a replacement handle when an update arrives during slow I/O ([map-session/README.md](../measurements/map-session/README.md#camera-updates-during-a-draw)). Next check: evaluate whether the native backend should share downloads across view changes like Wasm or keep single-draw simplicity.
- **[Background reuse during hover](hover-background-reuse.md)**. Measure queryable frames before considering a new cache.
