---
type: Issue
title: Reactivity gaps, unrealized items, and open questions
status: draft
---

# Reactivity gaps, unrealized items, and open questions

This issue tracks the current gaps, unimplemented pieces, and unresolved questions around reactive map rendering in `ml2drender`, separate from the architectural decisions proposed in [ADR 0004](../decisions/0004-reactivity.md). Related records: [Interactive maps with React and Svelte](interactive-map-api.md) and [Session reconciliation and source identity](session-reconciliation.md).

## Implementation and regression checks

The session changes in #345, #347 and #348 addressed partial delivery, strict validation and in-place refresh. The Wasm backend retries failed downloads on subsequent renders, starting at one second and doubling up to one minute. Test expiry with a controlled cache clock while holding animation time fixed. Advancing animation time alone must leave the retry schedule unchanged.

For the host boundary, see [controlled camera and time](interactive-map-api.md#controlled-camera-and-time). Compare React and Svelte behavior against the [session measurements](../measurements/map-session/README.md), including a rapid zoom while downloads are outstanding.

## When should the host draw again?

A slow tile and a fading label can coexist. Polling on every animation frame until the tile arrives wastes CPU. Waiting only for the tile freezes the fade. The host needs two independent signals under the [session contract](interactive-map-api.md#public-contract).

| Event | Host action | What a click uses |
| --- | --- | --- |
| A new declaration applies or a resource invalidates the view | Schedule one draw. Coalesce repeated notifications. | Last presented frame |
| A preview is presented with `isLoading` true and `needsRedraw` false | Wait for invalidation or user input. | Preview |
| A frame is presented with `needsRedraw` true | Schedule the next animation tick even if downloads are pending. | That frame |
| A draw throws or a late frame fails the presentation check | Keep the previous presentation. Preserve any outstanding redraw request. | Last presented frame |

### Proposed host test

Start with A visible. Apply B and hold a tile response. Present B’s preview, advance the fade clock until it settles, then hold the clock still. With no input or resource arrivals, the render count should stop increasing. Release the tile while another render is in flight. The follow-up frame must include the tile. In a host that allows concurrent draws, also let the older draw complete last and verify that it cannot replace the newer presentation. Repeat with several arrivals in one turn and check that the host schedules only one follow-up draw.

For a host that serializes draws, a single dirty flag is enough. Clear it **before** starting a draw. An invalidation during the await sets it again. Clearing it on completion can lose the only notification that a tile arrived. Keep this scheduling choice in the adapter so static requests need no event loop.

### What should a loading indicator promise?

A frame’s `image.isLoading` describes missing inputs at draw time. The Wasm backend can also refresh usable stale data in the background while that flag is false. An applied revision can still be waiting for its first presentation. Neither a false loading flag nor an empty download queue guarantees that the screen shows the latest declaration.

Start with the existing submission outcomes, frame flags and error callback. Test a spinner for missing data and an indicator for unapplied or unpresented edits separately in React and Svelte. Consider a separate status store if those adapters must reconstruct the same state independently. A refresh that returns identical bytes should never move a marker or replace its picking index solely to signal progress.

## Unfinished items from the adversarial review

- **Symbol fade continuity across `setStyle` (`#345` remainder)**: `set_compiled_style` preserves paint transitions and raster fades when layer and source identity survive, but still drops active `symbol::fade::Fades`. Next check: preserve symbol fades across `setStyle` without leaking stale placement boxes into `FeatureIndex`, and replay interrupted symbol fades against a warm session.
- **Sprite and glyph freshness (`#348` remainder)**: stale-while-revalidate refreshes expired tiles, images, TileJSON, and GeoJSON in place, but sprites and glyphs never expire and do not reflect updated contents served at an unchanged URL. Alternatives: extend stale-while-revalidate to sprites and glyphs (invalidating dependent symbol/pattern buckets on byte change) or document sprites and glyphs as immutable per URL. Next check: measure the memory and redraw cost of revalidating sprite JSON/PNG and glyph ranges vs. URL versioning.
- **Remaining strict validation (`#347` remainder)**: unknown source `type` (e.g. `"wat"`), invalid `promoteId`, and unknown root fields are not yet rejected even under strict validation. These belong in `ml-style-vm`; history consistency is already uniform across `MapSession` paths. Next check: add the corresponding checks in `ml-style-vm` and verify that initial load, incremental edits, and full replacements reject all three cases identically in `packages/ml2drender/tests/session.ts`.

## Open API and architecture questions

- **`MapRenderer` slimming scope and migration**: `MapRenderer` still exposes imperative mutation and continuous-frame hooks (`setStyle`, `editLayers`, `setPaintProperty`, `setLayoutProperty`, `setFilter`, `setLayerZoomRange`, `onInvalidate`, `symbolFadeDuration`) that overlap with `MapSession`. Alternatives: remove all overlapping hooks from the public `MapRenderer` API vs. retain a minimal subset for benchmarks and low-level tests. Next check: inventory every call site in tests, benchmarks, demos, and non-JS bindings (Node, Python, Swift) before removing methods.
- **Memory budget granularity**: `TileRetention` (`'lru' | 'parent' | 'none'`) expresses coarse policies, whereas dense urban tiles vary widely in decoded memory. Alternatives: keep `TileRetention` plus `MAX_CACHED_TILES` as-is, or pass an explicit byte-budget LRU limit into the Rust core for memory-rich static servers and constrained Edge Workers. Next check: measure peak Wasm and native memory across dense z14 tiles under `lru`, `parent`, and a byte-capped LRU.
- **Source replacement and `feature-state` identity**: when a source is replaced with unchanged ID, type, and options, `MapSession` currently reapplies declared `featureState` by feature ID, matching a fresh session ([session-reconciliation.md](session-reconciliation.md)). With `generateId: true` or a URL-backed GeoJSON whose records reorder, the same textual ID can refer to a different feature. Alternatives: keep fresh-session equivalence and recommend stable IDs / `promoteId`, or introduce explicit source generations / reset semantics. Next check: test ID-reassignment cases against [complete replacement](../measurements/structural-edits/geojson-submit.md) and scoped queries.

## Performance and capture gaps

- **Mutable large GeoJSON capture cost**: a camera-only `submit()` scans mutable inputs completely; on 50,000 GeoJSON features the synchronous part takes `21.40 ms` median without `immutable: true` vs. `< 0.01 ms` with `immutable: true`. Svelte 5 users commonly hold mutable proxy state for `view` or filters while keeping large GeoJSON payloads unchanged. Alternatives: document `immutable: true` as required for large datasets, or add per-branch / per-source immutability hints so `style` and source data can skip deep scans independently of mutable `view` / state. Next check: benchmark mixed mutable `view` + immutable source data in the Svelte 5 harness.
- **Native backend concurrency during I/O**: Wasm shares one backend across overlapping view/state draws, whereas the Node native backend draws one frame at a time and stages a replacement handle when an update arrives during slow I/O ([map-session/README.md](../measurements/map-session/README.md#camera-updates-during-a-draw)). Next check: evaluate whether the native backend should share downloads across view changes like Wasm or keep single-draw simplicity.

## Unrealized interactive workflows

- **React and Svelte adapter packages**: `docs/measurements/map-session/frameworks.mjs` verifies React 19 Strict Mode and Svelte 5 in jsdom, but no reusable browser adapter package (handling canvas upload, resize observer, pointer/wheel/touch controls, reduced motion, focus, and teardown) exists in the repository yet.
- **Source queries and cluster inspection**: `querySourceFeatures` and GeoJSON cluster inspection (`getClusterChildren`, `getClusterLeaves`, `getClusterExpansionZoom`) are not yet exposed on `MapSession`.
- **Non-Mercator camera controls and projected sessions**: controlled camera helpers (`transformMercatorView`, `fitMercatorBounds`, `createMercatorMotion`) cover flat Web Mercator only; globe and identity projections lack controlled gesture helpers, and `ProjectedRenderer` (arbitrary PROJJSON CRS) is not integrated into `MapSession`.
- **Deterministic transition and export coverage**: interrupted transition replay across fixed timestamps, retry/abort/idle observation, and exporting a known presented revision while a newer revision is still loading remain unverified end to end ([roadmap](interactive-map-roadmap.md)).
