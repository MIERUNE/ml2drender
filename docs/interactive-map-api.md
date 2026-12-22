# Interactive maps with React and Svelte

**Status** Proposed roadmap. The first step, presented coordinates, is implemented.

The goal is to support the workflows of [MapLibre GL JS](https://maplibre.org/maplibre-gl-js/docs/API/classes/Map/)
through an API that a React or Svelte component can own. The baseline is
[GL JS 6.23.0](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/ui/map.ts).
Count a workflow as covered when the user can perform it and observe the
result through the public API. A matching method name or a passing image
fixture alone cannot establish interactive parity.

This is the renderer side of [ml-style-vm ADR 0002](https://github.com/MIERUNE/ml-style-vm/blob/89f818d388cba46aed3e89ed041b0593caec16f8/docs/adr/0002-reactive-state-and-control-api.md).
It targets the Wasm and Node packages. UI controls and input devices belong
to a browser adapter. The same state and coordinate queries should work on
a server without a DOM, GPU, or live map widget.

## Public contract

| What the application does | Boundary | Owner |
| --- | --- | --- |
| Declare persistent state | Submit one complete `MapSnapshot` after a committed UI update. Omitting a previously supplied override clears it. | The app owns style, view, global and feature state. Scoped overlays and images are planned. |
| Ask for a redraw | `session.subscribe(invalidate)` signals an applied change or resource arrival. The host schedules `render(nowMs)` and observes `needsRedraw`. | The host owns time and scheduling. The core reports needs and consumes responses. |
| Read what is visible | `session.presented` exposes the last successful synchronous presentation. Its revision identifies the declaration and its sequence identifies the frame within the session. | The session publishes immutable coordinates. Future rendered-feature queries must use the matching placement and draw order. |
| Perform an action | A controller should translate gestures and commands such as `fitBounds` and `flyTo` into proposed views. | The app accepts, modifies or rejects an intent. Interruptions cancel motion by identity. Replaying state must never restart a command. |
| Observe progress and errors | Submission outcomes, frame loading and fade flags exist. Per-resource progress, idle events and typed failures are planned. | A host loader handles I/O and cancellation. Report only results that still belong to the request. |

Keep framework dependencies in adapters. The shared TypeScript session captures
inputs and reconciles edits. Rust resolves style expressions, projection,
placement and caches. The style VM validates and compiles expressions. No UI
adapter should need to order source and layer deletions, rewrite computed
image references or wait for a style-load event.

### When a click happens during a pan

1. Display A. A marker and a click handler both use A's coordinate transform.
2. Submit B. B may already be applied, loading or rendered. The marker stays
   at A until the host actually displays B.
3. Call `present(b, draw)`. A rejected frame or a throwing draw leaves A
   available. After a successful synchronous draw, subscribers see B. A later
   preview of B has the same revision and a different sequence.
4. Dispose the session. Its store becomes empty. Reading an already captured
   camera requires no live renderer handle. A retained snapshot can still
   use the Wasm module instance.

This separates redraw requests from display notifications. A component can
move a marker without scheduling another map render. The same boundary is
needed for popups, measurements and picking. Coordinates alone cannot tell
which feature was painted at a point.

## Delivery order

Rows within a priority are ordered. P0 covers a controlled, selectable map.
P1 covers live editing and production integration. P2 needs a separate
decision about the rendering model or host platform.

| Priority | GL JS workflow | Current capability | Next acceptance test |
| --- | --- | --- | --- |
| P0 · delivered | [Project](https://maplibre.org/maplibre-gl-js/docs/API/classes/Map/#project) a marker, [unproject](https://maplibre.org/maplibre-gl-js/docs/API/classes/Map/#unproject) a click | `presented.getSnapshot()` and `presented.subscribe` work with style-driven flat, identity and zero-pitch globe views. | Keep the [camera and component comparisons](measurements/map-session/README.md) passing on both packages. |
| P0 | Add, remove, move and inspect layers and sources across `setStyle` | Complete styles, atomic layer edits and state overrides work. Structural changes replace the document. The app currently composes one ID space. | Base A → B → A with colliding IDs, a missing anchor, a delayed A response and overlays mounted in either order. Preserve selection and declared order. |
| P0 | [Query rendered features](https://maplibre.org/maplibre-gl-js/docs/API/classes/Map/#queryrenderedfeatures) for hover, selection and layer events | Coordinate conversion is available. The session lacks a hit index. | Match GL JS point and box queries, layer and expression filters, topmost order, hidden labels and edge duplicates. A late query must identify its frame. |
| P0 | Controlled pan, zoom, rotation, bounds and camera animation | `view` controls center, zoom, bearing, size and pixel ratio. The browser demo delegates input to GL JS. | Drag, interrupt inertia with an external view, resize, then fit bounds with padding. No feedback loop or stale motion. Compare input-to-display p50/p95 with direct camera control. |
| P0 | Add, update and remove runtime images | Rust accepts registered images. Session snapshots cannot yet declare them. | Replace a same-name icon during a style swap. Delayed bytes from the old request cannot replace the new image. Check pixel ratio, SDF, fallbacks and computed image names. |
| P1 | [Query source features](https://maplibre.org/maplibre-gl-js/docs/API/classes/Map/#querysourcefeatures), update GeoJSON and inspect clusters | Sources render. Replacing inline data uses a style update. | Distinguish loaded tiles from visible features. Compare [ID-based edits](https://maplibre.org/maplibre-gl-js/docs/API/classes/GeoJSONSource/#updatedata) with full replacement. Check children, leaves, expansion zoom and unaffected tile reuse. |
| P1 | Style transitions, events, loading, custom resource protocols and export | Wasm has progressive frames, an explicit clock and symbol fades. Node renders static frames. Both allow custom loaders and image encoding. | Replay interrupted transitions at fixed times. Test retry, abort, idle, style replacement, and an export of a known revision while a newer one is loading. |
| P1 | Markers, popups, navigation, attribution, keyboard and touch controls | Hosts can position DOM content from CSS pixels. No bundled widget or control layer. | Drive equivalent React and Svelte examples with keyboard, pointer and touch input. Check focus, reduced motion, teardown and accessible names. |
| P2 | Custom projections, terrain, pitch, extrusions, fog and [custom GPU layers](https://maplibre.org/maplibre-gl-js/docs/API/interfaces/CustomLayerInterface/) | `ProjectedRenderer` supports explicit CRS outputs separately. The software renderer targets 2D layers and zero pitch. | Decide which features need new core geometry, an adapter or a GL JS host. Track these as gaps until demonstrated. A 2D footprint does not establish 3D parity. |

### Why scopes precede feature picking

An overlay and the base can both have source `points` and feature 42.
A query must identify the scope, source, source layer and feature ID before
the app can apply selection safely. Prototype renderer-side scope resolution
with ordinary Style Spec fragments. Reserve the base scope, preserve overlay
array order and reattach a missing `beforeId` when its anchor returns.
Reject duplicate IDs within one scope atomically. Keep a layer whose source is
temporarily absent inactive with a diagnostic. Compare a TypeScript rewrite
against the same fixtures, including `ref` and computed image names.

For picking, keep the rendered index bounded to the displayed frame and
outstanding work. Release replaced indexes. Specify behavior for a query
whose frame has expired. Preserve GL JS tile fragments and repeated world
copies by default. Offer explicit grouping by scoped identity for applications
that need one result per feature. Source queries should identify the loaded
tile set they used, independently of label placement and paint visibility.

## Evidence required for each addition

- **React** — Use committed effects and `useSyncExternalStore`. Strict Mode
  remounts must release only the old registration. Equal inputs must avoid
  compilation, bucket eviction and unnecessary Wasm calls.
- **Svelte 5** — Read nested proxy values during the effect. A direct mutation
  must update the map without forcing callers to clone the style. Store
  subscription supplies the initial value synchronously and cleans up on unmount.
- **Both** — Submit before initialization, invert completion order, reject a
  malformed edit, replay a saved interaction and dispose mid-flight. Compare
  visible output and observed identities with a fresh session. Check for
  unnecessary redraws and retained resources.
- **GL JS comparison** — Pin the reference revision and record inputs,
  tolerances, timing boundaries and known differences. Use the same scene in
  both bindings. Keep the stronger guarantees of atomic publication,
  explicit presentation identity and headless replay independently tested.
