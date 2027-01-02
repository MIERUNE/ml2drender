---
type: Issue
title: Session reconciliation and source identity
status: deprecated
---

# Session reconciliation and source identity

This issue is closed. Its incremental reconciliation design, source identity rules and sparse GeoJSON patch behavior were adopted in [ADR 0004](../decisions/0004-reactivity.md) and are documented in [What a map session guarantees](../map-sessions.md) and the [interactive map roadmap](interactive-map-roadmap.md). Unsupported edits fall back to complete replacement.

How can a session apply an edited declaration without a full replacement, and still match one? The December 2026 prototype below retains feature state by feature ID when the source options are unchanged. [ADR 0004](../decisions/0004-reactivity.md) adopted this and leaves stable IDs to the application.

The [VM control contract](https://github.com/MIERUNE/ml-style-vm/blob/23f7aa03acf6f1276b433987ba7e1b6476eb2f09/docs/adr/0002-reactive-state-and-control-api.md) and [structural edit proposal](https://github.com/MIERUNE/ml-style-vm/blob/23f7aa03acf6f1276b433987ba7e1b6476eb2f09/docs/adr/0004-structural-layer-edits.md) describe the evaluator side of this prototype.

Declarative bindings add and remove layers often. Svelte `{#if}` blocks, scoped overlays and drawing tools mount layers on top of a large base style. Sharing helps when array positions stay fixed. In the [session probe](../measurements/structural-edits/session.md), moving a single base layer left only 10 of 384 captured references intact. Changing just the overlay anchor or a declared default sent the entire style to the backend, including 1 MiB of unchanged inline GeoJSON.

## Session boundaries

- Composing base styles and scoped overlay fragments with bidirectional ID translation in the shared TypeScript session ([`ml2drender#287`](https://github.com/MIERUNE/ml2drender/pull/287)) keeps `ml-style-vm` single-document and within standard MapLibre Style Spec rather than adopting Mapbox Style Spec v3 `imports` / `slots` / `config` inside the VM.
- Gestures propose next views to the host store and the renderer draws only accepted views. Coordinate transforms and feature picking bind to the last synchronously presented frame (`revision` and `sequence`), so in-flight revisions never skew clicks or overlays.
- Paint transitions start on the first render that samples a changed target and settle immediately on static draws, making animated pixels a deterministic function of the ordered history of applied state changes, resource arrivals and render timestamps.

The [renderer interactive map specification](../map-sessions.md) specifies the TypeScript session lifecycle (`submit`, `dispose`, overlay edge cases), scheduling, camera approval, presentation, query identity, transition history and React and Svelte acceptance checks. See the merged [session](https://github.com/MIERUNE/ml2drender/pull/280), [scoped overlays](https://github.com/MIERUNE/ml2drender/pull/287), [sparse feature state](https://github.com/MIERUNE/ml2drender/pull/290) and [interactive contract](https://github.com/MIERUNE/ml2drender/pull/289) PRs. The [original proposal](https://github.com/MIERUNE/ml-style-vm/blob/89f818d388cba46aed3e89ed041b0593caec16f8/docs/adr/0002-reactive-state-and-control-api.md) retains the initial API sketch and Svelte case studies.

## Prototype scope

The prototype adds, removes and moves non-ref layers in the same transaction as property and state edits. The VM accepts source IDs, types and `lineMetrics`. The host owns payloads, URL resolution, tile requirements and promoted IDs. The session stages vector, raster, raster-dem, image and GeoJSON sources, including URL-backed data. It checks the new declaration in isolation and shares source construction with full style compilation. Changes to existing source options still use full compilation.

Each surviving layer has a predecessor in the editor. Insertions and same-name replacements start a new generation. The renderer allocates monotonic IDs for layers and layout groups within the handle. A surviving member with unchanged filter and layout can transfer a group's ID. The renderer compares required inputs and frees retired buckets, transitions and source state. Its ID maps contain only live groups. New vector consumers can widen the attributes required by the decoder and force a tile reload.

For existing inline GeoJSON sources with unchanged options, the session can send changed features and removed IDs. This requires unique stable IDs, the same order among survivors and append-only insertions. Filtering, clustering, generated IDs, ambiguous IDs, reordering and dense changes use whole-source replacement. The [GeoJSON submission probe](../measurements/structural-edits/geojson-submit.md) compares wire size and frame latency. The renderer stages both kinds of data changes before applying declaration edits. A data-only batch skips the layer editor. The session retains the latest complete capture per source for replay and keeps the previous frame's query results until presentation.

The [VM probe](https://github.com/MIERUNE/ml-style-vm/blob/23f7aa03acf6f1276b433987ba7e1b6476eb2f09/docs/measurements/structural-edits/README.md) checks both move directions against a fresh compile. The [session probe](../measurements/structural-edits/session.md) measures patch sizes. The prototype now accepts simple default declarations and their removal in the same batch. The session falls back when entering or leaving scoped mode changes the encoding of reserved base names.

## Snapshot comparison

Keep `MapSession`, `MapSnapshot` and scoped overlays declarative. The [session](../map-sessions.md) owns composition, anchor resolution, pending work and presentation. Compare the latest candidate with the last applied snapshot. Match unique layer IDs within each scope and overlay fragments by scope before comparing their fields. Preserve mutable input capture. A matching ID alone says nothing about the contents. Use the full path for ambiguous IDs or a change in escaping of base IDs that cannot be mapped safely.

### One renderer transaction

Both bindings send a renderer-owned `StyleEdit` batch with base and target style revisions. A view or runtime override can advance the session revision without changing the style revision on the handle. The renderer checks the base against the live handle, translates declarations into VM edits and stages validation, compilation, source indexes and cache changes. The session publishes the result together with the matching view and overrides. A data-only batch can skip layer compilation entirely. Keep the existing public `editLayers` calls working through an adapter.

On a stale base, expired handle without an equivalent base, or unsupported operation, rebuild from the latest complete captured snapshot. A rejected edit leaves the previous revision intact. Never retry invalid input through a more permissive parser. Recheck that the candidate is still current after asynchronous work. Preserve the previous frame and its query index until a new frame is presented. Recovery must include current source data and order. The projection snapshot omits inline data and a last-write map of property edits cannot reconstruct structural changes.

Use separate set and remove operations in the internal patch. A missing field removes its declaration. An explicit JSON null must pass through normal document validation. Keep the full path if the VM representation would turn it into a removal. Legacy public edits retain their null semantics.

## Cache identity

The renderer owns stable layer and layout group IDs for the lifetime of a handle. Transfer layer identity through the predecessor map. Give a new generation to a removed and re-added layer or source, even with the same public name. Use the layer ID for transitions and the group ID for cached buckets. Rebuild small position-based lookup tables in drawing order. An anchor move alone must not rekey every tile.

If a group's first layer changes, carry its cache identity through a surviving member only when source generation, exact layout and required bucket inputs are compatible. Retain the existing projection, zoom, wrap and pixel-ratio distinctions. A hash match alone is insufficient. On splits and merges, discard ambiguous entries. Recompute order-dependent symbol placement and picking even when geometry survives.

## Source data and queries

The session separately validates suspended declarations and preserves its missing-source diagnostics. A retained query index must remain usable after the renderer is dropped. See [spatial evaluation](../measurements/integration/spatial-host.md).

For a change confined to existing GeoJSON `data`, stage either a feature update or a complete replacement. A feature update preserves the order of surviving rows and invalidates tiles touching either the old or new bounds. The session keeps the latest complete capture for replay. A replacement reuses source configuration, filters and cluster expressions, rebuilds the index and invalidates that source's derived tiles, buckets and dependent placement. Accept late resource responses only for the current source and data generation, even when the URL repeats.

For the prototype an unchanged source ID, type and options preserve runtime state by feature ID, matching complete replacement. The new index derives promoted IDs again and assigns generated IDs after filtering. Reordering features with generated IDs can attach an override to a different feature. Prefer explicit stable IDs or `promoteId` for selections.

## State defaults

The renderer rebinds root projection, sky and light expressions with `RootProperties::rebind_state_defaults` before publishing the new style. An explicit projected view retains precedence. The renderer continues to evaluate runtime overrides separately. The session records the final operation per key for cache expiry and drops removals of keys absent from the original document. Changes to records with fields beyond `default` still use complete replacement.

## Acceptance checks

- The prototype covers moves, data replacement and a complete overlay mount and unmount with a source and scoped default. The session keeps the accepted order and live additions for expiry. Removing an added layer drops its accumulated writes. Replacing an original name replays a remove/add pair so no previous declaration leaks into the new generation.
- With a warm renderer, require zero full replacements for supported edits, zero unchanged GeoJSON bytes for a move, and zero unrelated bucket rebuilds on an independent overlay insertion. Measure bytes across the binding, source index builds, bucket reuse, submission and first-frame p50/p95. Compare outputs with the same accepted declaration, view and resources. For transitions, compare the same update history at fixed timestamps.
- Exercise A → B → A with delayed responses, rejected mixed batches, cache expiry, repeated IDs, a removed group leader and an override cleared after a default change. Check frame pixels and scoped query results, including the previous presentation during an outstanding update.

## Open questions

- Which further edits can skip the full replacement and still match a fresh session? Fall back for ambiguous changes.
