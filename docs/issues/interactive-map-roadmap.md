---
type: Issue
title: Interactive map roadmap
status: draft
---

# Interactive map roadmap

The goal is to support the workflows of [MapLibre GL JS](https://maplibre.org/maplibre-gl-js/docs/API/classes/Map/) through an API that a React or Svelte component can own. The baseline is [GL JS 6.23.0](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/ui/map.ts). Count a workflow as covered when the user can perform it and observe the result through the public API. A matching method name or a passing image fixture alone cannot establish interactive parity.

## Workflow support

This is the single workflow inventory for the TypeScript sessions. Update the affected row and its evidence when a binding changes. Priority describes delivery order. Implementation describes only the named operation. **Implemented** covers the stated scope, **Partial** requires a narrower workflow or a host workaround, and **Missing** means the session packages do not provide it. The last column records checks separately. See [ADR 0004 adoption questions](reactivity.md) for open design decisions and the [draft session contract](interactive-map-api.md) for semantics.

| Priority | Workflow | Implementation | Availability and limits | Evidence or next check |
| --- | --- | --- | --- | --- |
| P0 | Submit a complete declaration atomically | Implemented | Both bindings keep the latest valid update. A rejected style cannot apply its camera separately. | [Pending submissions](interactive-map-api.md#submission-outcomes-and-disposal) |
| P0 | Validate styles across update paths | Partial | Both bindings check session declarations and report non-fatal diagnostics (`code: 'unsupported'`) for unsupported 2D features (`pitch`, `terrain`, `fill-extrusion`, unsupported source types) that otherwise pass validation. [Wasm submissions](../measurements/map-session/validation.md#declaration-checks) agree across histories, with gaps against the reference validator. | [Replay the same declarations through edits and replacement](renderer-cooperation-and-roadmap.md#verify-each-path). |
| P0 | Project markers and unproject clicks | Implemented | Both use the presented frame for flat, identity and zero-pitch globe views. | [Camera comparisons](../measurements/map-session/README.md) |
| P0 | Edit and inspect layers and sources across style swaps | Partial | Both support scoped overlays, structural edits, named overlay `slots` and read-only `baseSources` (#479), and opt-in per-scope fault isolation via `overlayErrorPolicy: 'retain-last-valid'` (#490). Unsupported patches use full replacement. Applications retain the declaration for inspection. | Test selection, slots and base-source references across A → B → A with delayed resources and missing anchors. |
| P0 | [Pick rendered features](interactive-map-api.md#query-the-displayed-frame) | Partial | Both require `queryable: true`. CSS points, boxes and viewport queries cover circles, fills, lines and placed symbols. | Compare mixed draw order and tile fragments with GL JS. |
| P0 | Control camera gestures and motion | Partial | Both support flat Mercator pan, zoom, rotation, bounds, flight and inertia; `attachMapCanvas` (#482, #496) wires pointer, touch, wheel and keyboard navigation. Globe and identity lack equivalent helpers, and `MapSession`/`attachMapCanvas` do not yet drive `renderer_set_pixel_pan` during active north-up pans. | Connect `renderer_set_pixel_pan` to `MapSession`/`attachMapCanvas` and test interruptions on real input devices. |
| P0 | Add, update and remove runtime images | Implemented | Both accept encoded or RGBA images with pixel ratio and SDF metadata. Overlays share a namespace. | [Runtime image checks](../measurements/map-session/README.md#runtime-images) |
| P1 | Change feature selection | Implemented | Both send sparse changes against a known handle revision and recover with full state. Mutable input comparison still costs a scan. | [Transfer measurements](../measurements/map-session/feature-state.md) |
| P1 | Replace inline GeoJSON data | Implemented | Both accept complete replacements. Only [eligible edits](#inline-geojson-patches) use a sparse patch. Default mutable capture (#488 shared object shapes) still scans large collections on camera-only updates unless opted out via `sourceVersions` (#474) or `immutable: true`. | [Submission through render](../measurements/structural-edits/geojson-submit.md) |
| P1 | Query source features and inspect clusters | Missing | Neither session exposes source queries, cluster children, leaves or expansion zoom. | Distinguish loaded features from displayed hits. |
| P1 | Render while resources load | Partial | Wasm supports progressive draws with positive TTL and LRU retention. Node draws complete frames serially per handle and can stage another handle during I/O. | [Camera updates during a draw](../measurements/map-session/README.md#camera-updates-during-a-draw) |
| P1 | Observe loading and failures | Partial | Both return submission outcomes and expose `retryFailed()`. Wasm progressive sessions expose `isLoading` on frames and on `session.presented`, `onError`, `retryPolicy: 'backoff' | 'manual'`, immediate host recovery via `session.retryFailed()`, and per-subscription `AbortSignal` detachment on core retirement/disposal. | [Test retries and redraw scheduling](reactivity.md#when-should-the-host-draw-again). |
| P1 | Refresh cached resources | Partial | Wasm refreshes expired tiles, images, TileJSON and GeoJSON. Sprite and glyph changes at unchanged URLs can stay invisible. | [Decide the URL freshness contract](reactivity.md#open-decisions). |
| P1 | Animate changes across style replacements | Partial | Wasm supports timed fades. Node draws static frames. | Rust tests cover paint interruption in `transition_delay_interruption_zero_duration_and_static_reset`. Replay interrupted symbol fades across a compatible style replacement. |
| P1 | Encode a displayed image | Partial | Both bindings expose image encoders. On main, Wasm can reject a retained image after renderer replacement or disposal. Node encoding is independent of renderer lifetime. | [6ab1436](https://github.com/MIERUNE/ml2drender/commit/6ab143690ae4528854595ba95980594b74a1d51f) tests PNG, WebP and JPEG across replacement and disposal on a separate branch. Verify on main after merge. |
| P1 | Mount an interactive React or Svelte map with packaged controls | Partial | Framework-neutral building blocks now exist: `DisplaySession`/`presentFrame` (#475), `OverlayCollector` (#480), and `createCanvasPresenter`/`attachMapCanvas` (#482, #496). However, `attachMapCanvas` currently targets `MapSession` + synchronous 2D `putImageData` rather than `DisplaySession` + `presentFrame` / `ImageBitmap`, the Worker session host protocol measured in [the browser thread comparison](../measurements/map-session/browser/README.md) (#492: 50,000-point UI task delay p95 55.6–57.3 ms on main vs 0.2 ms in a Worker) is still prototype-only, and no packaged React or Svelte adapters ship yet. | Extend `attachMapCanvas` to `DisplaySession`/`presentFrame` (and `renderer_set_pixel_pan`), package a reusable Worker `DisplaySession` proxy, and build thin React/Svelte adapters with focus, reduced motion and touch tests. |
| P2 | Use arbitrary projected views in a session | Missing | `ProjectedRenderer` provides separate CRS outputs. | Check camera and picking together before adding session support. |

Terrain, pitch, extrusions, fog and custom GPU layers require a separate scope decision. The current renderer targets 2D layers and zero pitch.

## Inline GeoJSON patches

The shared planner in `packages/ml2drender/src/snapshot.ts` considers two inline FeatureCollections with unchanged source options and collection fields outside `features`. Clustering, generated IDs and source filters exclude the fast path. IDs must be unique strings or safe integers from the feature ID or a string `promoteId` property. Numeric 7 and string "7" share a key.

Surviving rows keep their relative order. Rows may change in place or disappear, and new rows append at the end. Upserts plus removals must fit `max(8, new feature count / 4)`. The planner can fall back earlier. Ineligible data edits send the complete data, and a source option change can require full style replacement. These thresholds describe the current implementation and carry no API guarantee.

## Evidence required for each addition

- **React** — Use committed effects and `useSyncExternalStore`. Strict Mode remounts must release only the old registration. Equal inputs must avoid compilation, bucket eviction and unnecessary Wasm calls.
- **Svelte 5** — Read nested proxy values during the effect. A direct mutation must update the map without forcing callers to clone the style. Store subscription supplies the initial value synchronously and cleans up on unmount.
- **Lifecycle** — Recreate equal props 100 times, mutate a nested filter twice before initialization and unmount a source and its layer in both orders. Expect no extra backend updates, the final filter on first draw, and identical teardown. Restore missing assets without a remount.
- **Both** — Submit before initialization, invert completion order, reject a malformed edit, replay a saved interaction and dispose mid-flight. Compare visible output and observed identities with a fresh session. Check for unnecessary redraws and retained resources.
- **GL JS comparison** — Pin the reference revision and record inputs, tolerances, timing boundaries and known differences. Use the same scene in both bindings. Keep the stronger guarantees of atomic publication, explicit presentation identity and headless replay independently tested.
