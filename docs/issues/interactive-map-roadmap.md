---
type: Issue
title: Interactive map roadmap
status: draft
---

# Interactive map roadmap

The goal is to support the workflows of [MapLibre GL JS](https://maplibre.org/maplibre-gl-js/docs/API/classes/Map/) through an API that a React or Svelte component can own. The baseline is [GL JS 6.23.0](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/ui/map.ts). Count a workflow as covered when the user can perform it and observe the result through the public API. A matching method name or a passing image fixture alone cannot establish interactive parity.

The [session contract](interactive-map-api.md) defines submission, presentation, queries and camera control. [Reactivity gaps](reactivity.md) tracks unfinished session behavior.

## Delivery order

Rows within a priority are ordered. P0 covers a controlled, selectable map. P1 covers live editing and production integration. P2 needs a separate decision about the rendering model or host platform.

| Priority | GL JS workflow | Current capability | Next acceptance test |
| --- | --- | --- | --- |
| P0 · delivered | [Project](https://maplibre.org/maplibre-gl-js/docs/API/classes/Map/#project) a marker, [unproject](https://maplibre.org/maplibre-gl-js/docs/API/classes/Map/#unproject) a click | `presented.getSnapshot()` and `presented.subscribe` work with style-driven flat, identity and zero-pitch globe views. | Keep the [camera and component comparisons](../measurements/map-session/README.md) passing on both packages. |
| P0 | Add, remove, move and inspect layers and sources across `setStyle` | Complete styles, atomic layer edits, scoped overlays, state overrides and incremental structural edits (layer add/remove/move and source add/remove, falling back to full replacement when unsupported) work. | Preserve selection and declared order across base A → B → A, including delayed resources and missing anchors. |
| P0 · partial | [Query rendered features](https://maplibre.org/maplibre-gl-js/docs/API/classes/Map/#queryrenderedfeatures) for hover, selection and layer events | Circles, fills, lines and placed symbols support CSS points, boxes and viewport, scoped layers, feature filters and frame identity. Tests cover collisions, fades, line widths and offsets, holes, tile seams and mixed draw order. | Check ordering and tile fragments across layer types against full GL JS maps. |
| P0 · partial | Controlled pan, zoom, rotation, bounds and camera animation | Both packages support flat Mercator gestures, padded bounds, easing, flight and pan inertia. Tests interrupt a glide with a resize and fit, then reject late proposals and frames. | Extend controls to globe and identity projections. Check gestures and interrupted motion on real input devices. |
| P0 · delivered | Add, update and remove runtime images | Both sessions accept encoded or RGBA images with pixel ratio and SDF metadata. [Checks](../measurements/map-session/README.md#runtime-images) cover computed names, fallbacks and late sprite responses across style swaps. | Measure bucket reuse for repeated updates of large animated icons. Evaluate per-overlay image scopes. |
| P1 | [Query source features](https://maplibre.org/maplibre-gl-js/docs/API/classes/Map/#querysourcefeatures), update GeoJSON and inspect clusters | Sources render. Inline GeoJSON changes use incremental feature patches for sparse stable-ID edits and full source replacement otherwise. | Distinguish loaded tiles from visible features. Check cluster children, leaves, expansion zoom and unaffected tile reuse. |
| P1 | Style transitions, events, loading, custom resource protocols and export | Wasm has progressive frames, an explicit clock and symbol fades. Node renders static frames. Both allow custom loaders and image encoding. | Replay interrupted transitions at fixed times. Test retry, abort, idle, style replacement, and an export of a known revision while a newer one is loading. |
| P1 | Markers, popups, navigation, attribution, keyboard and touch controls | Hosts can position DOM content from CSS pixels. No bundled widget or control layer. | Drive equivalent React and Svelte examples with keyboard, pointer and touch input. Check focus, reduced motion, teardown and accessible names. |
| P2 | Custom projections, terrain, pitch, extrusions, fog and [custom GPU layers](https://maplibre.org/maplibre-gl-js/docs/API/interfaces/CustomLayerInterface/) | `ProjectedRenderer` supports explicit CRS outputs separately. The software renderer targets 2D layers and zero pitch. | Decide which features need new core geometry, an adapter or a GL JS host. Track these as gaps until demonstrated. A 2D footprint does not establish 3D parity. |

## Evidence required for each addition

- **React** — Use committed effects and `useSyncExternalStore`. Strict Mode remounts must release only the old registration. Equal inputs must avoid compilation, bucket eviction and unnecessary Wasm calls.
- **Svelte 5** — Read nested proxy values during the effect. A direct mutation must update the map without forcing callers to clone the style. Store subscription supplies the initial value synchronously and cleans up on unmount.
- **Lifecycle** — Recreate equal props 100 times, mutate a nested filter twice before initialization and unmount a source and its layer in both orders. Expect no extra backend updates, the final filter on first draw, and identical teardown. Restore missing assets without a remount.
- **Both** — Submit before initialization, invert completion order, reject a malformed edit, replay a saved interaction and dispose mid-flight. Compare visible output and observed identities with a fresh session. Check for unnecessary redraws and retained resources.
- **GL JS comparison** — Pin the reference revision and record inputs, tolerances, timing boundaries and known differences. Use the same scene in both bindings. Keep the stronger guarantees of atomic publication, explicit presentation identity and headless replay independently tested.
