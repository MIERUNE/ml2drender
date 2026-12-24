---
type: Issue
title: Interactive maps with React and Svelte
status: draft
---

# Interactive maps with React and Svelte

**Status** Proposed roadmap. Both bindings expose presented coordinates, controlled Mercator camera helpers, scoped overlays and queries for circles, fills, lines and placed symbols.

The goal is to support the workflows of [MapLibre GL JS](https://maplibre.org/maplibre-gl-js/docs/API/classes/Map/) through an API that a React or Svelte component can own. The baseline is [GL JS 6.23.0](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/ui/map.ts). Count a workflow as covered when the user can perform it and observe the result through the public API. A matching method name or a passing image fixture alone cannot establish interactive parity.

This document specifies the renderer's interactive TypeScript session contract and roadmap under [ADR 0002](https://github.com/MIERUNE/ml-style-vm/blob/833b0280710a728a5d7ed1e4e47be3052ca1dd3f/docs/adr/0002-reactive-state-and-control-api.md) (see also the [original cross-project proposal](https://github.com/MIERUNE/ml-style-vm/blob/89f818d388cba46aed3e89ed041b0593caec16f8/docs/adr/0002-reactive-state-and-control-api.md)), building on the VM's guarantee that incremental evaluation matches a fresh compile. It targets the Wasm and Node packages. UI controls and input devices belong to a browser adapter. The same state and coordinate queries should work on a server without a DOM, GPU, or live map widget.

## Public contract

| What the application does | Boundary | Owner |
| --- | --- | --- |
| Declare persistent state | Submit one complete `MapSnapshot` after a committed UI update. Omitting a previously supplied override clears it. | The app owns style, scoped overlays, view, runtime images, global and feature state. |
| Ask for a redraw | `session.subscribe(invalidate)` signals an applied change or resource arrival. The host schedules `render(nowMs)` and observes `needsRedraw`. | The host owns time and scheduling. The core reports needs and consumes responses. |
| Read what is visible | `session.presented` exposes the last successful synchronous presentation. Its revision identifies the declaration and its sequence identifies the frame within the session. | The session publishes immutable coordinates and an optional index of displayed circles, fills, lines and placed symbols. |
| Perform an action | `transformMercatorView` and `fitMercatorBounds` calculate proposed views. `createMercatorMotion` samples easing, flight and pan inertia on the host clock. | The app accepts, modifies or rejects each proposal. Interruptions cancel motion by identity. Replaying state never restarts a command. |
| Observe progress and errors | Submission outcomes, frame loading and fade flags exist. Per-resource progress, idle events and typed failures are planned. | A host loader handles I/O and cancellation. Report only results that still belong to the request. |

Keep framework dependencies in adapters. The shared TypeScript session captures inputs and reconciles edits. Rust resolves style expressions, projection, placement and caches. The style VM validates and compiles expressions. No UI adapter should need to order source and layer deletions, rewrite computed image references or wait for a style-load event.

The [Svelte integration](https://github.com/MIERUNE/svelte-maplibre-gl) illustrates three independent failure modes. [Overlapping mounts](https://github.com/MIERUNE/svelte-maplibre-gl/issues/213) can compete for one ID. A [base swap](https://github.com/MIERUNE/svelte-maplibre-gl/issues/144) can drop a drawing overlay. A [query result without a feature ID](https://github.com/MIERUNE/svelte-maplibre-gl/issues/140) still needs a key in a UI list.

Collect declarations from committed UI updates. Cleanup releases only the registration it created. Capture mutable values during submission, including before initialization. Compare values of fresh records, preserve array order, and include pixel contents in image equality. Any incremental patch sent over Wasm must identify its base revision and fall back to a full snapshot if the receiver has moved on. Reject invalid candidates atomically. In A → B → A, the first A's late success or failure cannot affect the final A. Resource identity includes a generation even if a URL repeats. A pan can still share a compatible download. Verify that changing a tile template and zoom together issues the first new request with both new values.

### Submission outcomes and disposal

`submit(next)` settles with `applied`, `unchanged`, `rejected`, `superseded`, or `disposed`. Equal pending values share validation; a different value supersedes the pending submission immediately, even if it matches the applied state. With A already on screen, submitting A has four distinct outcomes:

| Applied | Pending | Action |
| --- | --- | --- |
| A | None | Return `unchanged` without a backend update |
| A | B | Supersede B and return `unchanged` |
| B | None | Apply A again and reject late B frames once A is applied |
| B | A | Share the pending submission for A |

`dispose()` is idempotent. It detaches subscriptions, settles pending and future submissions as `disposed`, suppresses late draws, and releases owned resources as in-flight work finishes. A new session can reuse the same public IDs immediately.

### When a click happens during a pan

1. Display A. A marker and a click handler both use A's coordinate transform.
2. Submit B. B may already be applied, loading or rendered. The marker stays at A until the host actually displays B.
3. Call `present(b, draw)`. A rejected frame or a throwing draw leaves A available. After a successful synchronous draw, subscribers see B. A later preview of B has the same revision and a different sequence.
4. Dispose the session. Its store becomes empty. Reading an already captured camera requires no live renderer handle. A retained snapshot can still use the Wasm module instance.

This separates redraw requests from display notifications. A component can move a marker without scheduling another map render. The same boundary is needed for popups, measurements and picking. Coordinates alone cannot tell which feature was painted at a point.

## Delivery order

Rows within a priority are ordered. P0 covers a controlled, selectable map. P1 covers live editing and production integration. P2 needs a separate decision about the rendering model or host platform.

| Priority | GL JS workflow | Current capability | Next acceptance test |
| --- | --- | --- | --- |
| P0 · delivered | [Project](https://maplibre.org/maplibre-gl-js/docs/API/classes/Map/#project) a marker, [unproject](https://maplibre.org/maplibre-gl-js/docs/API/classes/Map/#unproject) a click | `presented.getSnapshot()` and `presented.subscribe` work with style-driven flat, identity and zero-pitch globe views. | Keep the [camera and component comparisons](../measurements/map-session/README.md) passing on both packages. |
| P0 | Add, remove, move and inspect layers and sources across `setStyle` | Complete styles, atomic layer edits, scoped overlays and state overrides work. Structural changes replace the document. | Preserve selection and declared order across base A → B → A, including delayed resources and missing anchors. |
| P0 · partial | [Query rendered features](https://maplibre.org/maplibre-gl-js/docs/API/classes/Map/#queryrenderedfeatures) for hover, selection and layer events | Circles, fills, lines and placed symbols support CSS points, boxes and viewport, scoped layers, feature filters and frame identity. Tests cover collisions, fades, line widths and offsets, holes, tile seams and mixed draw order. | Check ordering and tile fragments across layer types against full GL JS maps. |
| P0 · partial | Controlled pan, zoom, rotation, bounds and camera animation | Both packages support flat Mercator gestures, padded bounds, easing, flight and pan inertia. Tests interrupt a glide with a resize and fit, then reject late proposals and frames. | Extend controls to globe and identity projections. Check gestures and interrupted motion on real input devices. |
| P0 · delivered | Add, update and remove runtime images | Both sessions accept encoded or RGBA images with pixel ratio and SDF metadata. [Checks](../measurements/map-session/README.md#runtime-images) cover computed names, fallbacks and late sprite responses across style swaps. | Measure bucket reuse for repeated updates of large animated icons. Evaluate per-overlay image scopes. |
| P1 | [Query source features](https://maplibre.org/maplibre-gl-js/docs/API/classes/Map/#querysourcefeatures), update GeoJSON and inspect clusters | Sources render. Replacing inline data uses a style update. | Distinguish loaded tiles from visible features. Compare [ID-based edits](https://maplibre.org/maplibre-gl-js/docs/API/classes/GeoJSONSource/#updatedata) with full replacement. Check children, leaves, expansion zoom and unaffected tile reuse. |
| P1 | Style transitions, events, loading, custom resource protocols and export | Wasm has progressive frames, an explicit clock and symbol fades. Node renders static frames. Both allow custom loaders and image encoding. | Replay interrupted transitions at fixed times. Test retry, abort, idle, style replacement, and an export of a known revision while a newer one is loading. |
| P1 | Markers, popups, navigation, attribution, keyboard and touch controls | Hosts can position DOM content from CSS pixels. No bundled widget or control layer. | Drive equivalent React and Svelte examples with keyboard, pointer and touch input. Check focus, reduced motion, teardown and accessible names. |
| P2 | Custom projections, terrain, pitch, extrusions, fog and [custom GPU layers](https://maplibre.org/maplibre-gl-js/docs/API/interfaces/CustomLayerInterface/) | `ProjectedRenderer` supports explicit CRS outputs separately. The software renderer targets 2D layers and zero pitch. | Decide which features need new core geometry, an adapter or a GL JS host. Track these as gaps until demonstrated. A 2D footprint does not establish 3D parity. |

### Why scopes precede feature picking

An overlay and the base can both have source `points` and feature 42. A query must identify the scope, source, source layer and feature ID before the app can apply selection safely. [Scoped overlays](https://github.com/MIERUNE/ml2drender/pull/287) compose ordinary Style Spec fragments in the shared TypeScript session. Reserve the base scope, preserve overlay array order and reattach a missing `beforeId` when its anchor returns. Reject duplicate IDs within one scope atomically. Keep a layer whose source is temporarily absent inactive with a diagnostic. Translate internal names back to public IDs in queries and diagnostics. Test `ref`, state defaults and computed image names. Scoped overlays share the base sprite and the session's [runtime images](https://github.com/MIERUNE/ml2drender/blob/b8b9f02dd619a5f69e3ce8ae1738e495489f1db0/README.md#declare-runtime-images). The renderer resolves computed names in this shared namespace. Separate per-overlay image names would need scope-aware lookup after evaluating the name.

The host supplies resolved image bytes, keeping responsibility for cancellation of its own downloads. A session captures those bytes on submission and the renderer validates a complete batch before installing it. Image-only changes keep decoded source tiles and invalidate derived buckets, glyph planning and symbol fades. Simultaneous style and image changes use a separate renderer until both are valid. Each density retains the sprite entries hidden by overrides. Removing an override reveals the corresponding sheet entry.

| Final declaration | Result |
| --- | --- |
| A source and its last layer leave in either order | Remove both without a transient error |
| An overlay layer lacks its source | Keep it inactive with a diagnostic and retry when the source returns |
| A declared source lacks tiles | Apply the revision and report resource needs |
| An image is missing | Evaluate available fallbacks and reevaluate consumers on arrival |
| An overlay's `beforeId` is absent from the base | Append in overlay order and restore placement when the anchor returns |
| Duplicate scope, duplicate layer ID within a scope or invalid expression | Reject the entire submission |

[Mapbox imports and config](https://docs.mapbox.com/style-spec/reference/imports/) compose styles and expose configurable options. [Slots](https://docs.mapbox.com/style-spec/reference/slots/) give style authors stable named insertion points. Our `beforeId` depends on a specific base layer. Keep composition outside the [MapLibre style document](https://maplibre.org/maplibre-style-spec/root/). A future slot mapping could vary by base style without requiring an import loader or extending the VM expression language. Cross-scope source references also remain open. Test a highlight over base buildings when a replacement style drops the building source.

### Query the displayed frame

With [`queryable: true`](https://github.com/MIERUNE/ml2drender/blob/b8b9f02dd619a5f69e3ce8ae1738e495489f1db0/README.md#pick-displayed-features), Rust captures circles, fills, lines and placed symbols in draw order. Picking uses the evaluated radius, stroke and translation for circles and the projected mesh for map-aligned globe circles. Fills use translated rings on flat maps and projected edges or clipped triangles on a globe. A tile mask keeps buffered polygons in their own tile. An opaque fill enters the index once in style order, even when its interior was painted in an earlier pass.

Lines use the [GL JS centerline test](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/style/style_layer/line_style_layer.ts#L89-L123). The query radius is half the evaluated width, or the width plus half the gap for a double line. The index uses the original vertices of each drawn path, applies the evaluated offset and translation, and clips hits to the owning tile. The buffer has round ends and joins regardless of the paint and layout. This also makes spaces between dashes selectable. On the globe the buffer uses CSS pixels around the projected centerline, so it can extend beyond the foreshortened stroke near the horizon.

Symbol queries follow the [GL JS collision index](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/symbol/collision_index.ts#L376-L431). Placement records the accepted text and icon boxes, including padding, variable anchor shifts and entries with `*-ignore-placement`. For labels along a line, the [grid checks each circle](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/symbol/grid_index.ts#L258-L284) before testing its bounding box. The index groups hits by layer, tile and source feature. Layers sharing layout retain distinct identities. A new placement changes the hit regions on presentation, even at zero initial fade opacity. Old labels drawn only to complete a fade have no entries in that placement.

Visibility, style filters and zoom determine eligibility. A query tests geometry without reading back RGBA, so a fill with `fill-opacity: 0` remains selectable. Returned coordinates and spatial filters use the original tile geometry. The bindings detach each index before the renderer can draw again. The host receives only matching features. A session retires older indexes on presentation, discards pending indexes on revision changes and releases both on disposal. See the [comparison and component checks](../measurements/map-session/README.md).

For picking, keep the rendered index bounded to the displayed frame and outstanding work. Release replaced indexes. A query uses the placement, draw order and scoped IDs of the last successful presentation. Use both revision and sequence. A late result identifies its original frame. If the index has expired, report that explicitly. Never retry against a newer frame without the caller asking.

Test with A displayed and B already rendered. A click must still hit A after a failed draw of B. After presenting B, the same pointer must pick B even without another pointer event. Repeat with two frames of one revision as a tile arrives. A delayed result for A must never replace B's hover. Also discard stale hover results when the pointer moves within one frame.

Follow [GL JS query semantics](https://maplibre.org/maplibre-gl-js/docs/API/classes/Map/#queryrenderedfeatures). Preserve hits from distinct tile fragments and layers. Collapse repeated world copies of the same hit. The [reference tile query](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/source/query_features.ts#L238-L260) uses the wrapped tile, layer and feature index within a source. Give each occurrence a UI key even when a feature has no ID. Grouping hits by scoped feature ID is a separate opt-in operation. Source queries should identify the loaded tile set independently of placement and paint visibility.

### Controlled camera and time

The [Mercator helpers](https://github.com/MIERUNE/ml2drender/blob/b8b9f02dd619a5f69e3ce8ae1738e495489f1db0/README.md#control-a-web-mercator-camera) are pure TypeScript. They accept CSS points and account for independently rounded bitmap dimensions. The application can pass a frozen `presented.view` or its own accepted view. A transform preserves the chosen longitude wrap. The session compares explicit and omitted camera defaults equally, including while a submission is pending. A zero-distance drag on a displayed view therefore preserves the revision. See the [input and presentation measurements](../measurements/map-session/README.md#controlled-drag).

A gesture proposes a view. Render only an accepted view. The host may constrain or reject a proposal synchronously in a shared store before the next draw. React and Svelte can subscribe to that store. A delayed decision leaves the last accepted view in force. Accumulate motion from the drag baseline, rebase on external changes and ignore acknowledgements from an earlier command. Test delayed acceptance, clamping and rejection. Record input to acceptance and acceptance to presentation separately. Compare p50 and p95 against a direct controller under the same load. Include a React commit delayed by a frame and a nested Svelte update. No proposal may bypass host constraints or echo an accepted change.

Keep a [motion controller](https://github.com/MIERUNE/ml2drender/blob/b8b9f02dd619a5f69e3ce8ae1738e495489f1db0/README.md#animate-a-web-mercator-camera) per map. Start commands at an explicit time from the host's accepted view. Each sample uses elapsed time since the start, so skipping a frame leaves the path intact. The host schedules ticks independently of resource loading and paint fades. Starting a valid command replaces the previous one even when the targets are equal. An invalid command leaves the current one intact. Replaying a snapshot has no effect on motion.

An animation's `cancel()` only affects that command. Call the controller's `cancel()` before a resize, new drag or external view change. Call `sample.isCurrent()` after a delayed decision to guard against a later sample, cancellation or replacement. The final proposal remains valid for acceptance until cancellation or replacement. The session separately guards against presentation of superseded frames.

For paint transitions, use the first render that samples a changed target as the start time. Submissions superseded before sampling never start a transition. Sample the current value on interruption. Replaying animation requires the same initial state, applied changes, resource arrivals and render timestamps in order, including renders that never reach the screen. Only a successful presentation changes what a click can hit. Compare settled pixels with a fresh render. Compare intermediate frames with a replay that includes interruption, delay and repeated timestamps.

### Sparse selection updates

Keep full feature state as the replacement and recovery format. Measure a one-ID change in 1,000 and 10,000 entries across both submission and drawing. Compare bytes and calls on an unchanged redraw, a single change and a fresh handle. An unchanged redraw on a warm handle should send no feature state. A delta needs a known base on that handle, scoped source, source layer, feature ID and explicit removal semantics. An unknown base requires the complete selection. Compare pixels with a fresh render after each operation.

## Evidence required for each addition

- **React** — Use committed effects and `useSyncExternalStore`. Strict Mode remounts must release only the old registration. Equal inputs must avoid compilation, bucket eviction and unnecessary Wasm calls.
- **Svelte 5** — Read nested proxy values during the effect. A direct mutation must update the map without forcing callers to clone the style. Store subscription supplies the initial value synchronously and cleans up on unmount.
- **Lifecycle** — Recreate equal props 100 times, mutate a nested filter twice before initialization and unmount a source and its layer in both orders. Expect no extra backend updates, the final filter on first draw, and identical teardown. Restore missing assets without a remount.
- **Both** — Submit before initialization, invert completion order, reject a malformed edit, replay a saved interaction and dispose mid-flight. Compare visible output and observed identities with a fresh session. Check for unnecessary redraws and retained resources.
- **GL JS comparison** — Pin the reference revision and record inputs, tolerances, timing boundaries and known differences. Use the same scene in both bindings. Keep the stronger guarantees of atomic publication, explicit presentation identity and headless replay independently tested.
