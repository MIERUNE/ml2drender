---
type: Issue
title: Source abstraction beyond quadtree tiles
status: draft
---

# Source abstraction beyond quadtree tiles

Can the core accept untiled vector sources, other tile grids and raster windows without slowing the existing MVT and Web Mercator paths? [ADR 0008](../decisions/0008-source-access.md) proposes the boundary. This issue tracks the batch contract, the traps to test and the prototypes needed before adopting it.

## Where the code stands

Retrieval is already separate from drawing. The host fetches and the core decodes. MVT and GeoJSON share the same drawing code, but only because GeoJSON is cut into internal tiles first. `TileFeatures` in `crates/core/src/render/bucket.rs` requires a `RenderTile`, a `Mask` and an `mvt::Layer`. There is no direct input for untiled batches, other tile grids or raster windows.

The drawing code itself depends less on the quadtree than its input type suggests. Triangulation, line tessellation, symbol layout and rasterization work on local coordinates and screen triangles. A tile from another grid needs the same local transform and clip mask. The quadtree assumption lives mostly in coverage planning (`TileId { z, x, y }`) and in the way `TileFeatures` ties its parts together.

[Spatial invalidation](spatial-invalidation.md#replacing-a-small-geojson-source) already separates the unit of data replacement from the region repainted. A host can replace a marker source in full while the renderer redraws only the old and new footprints. A future batch interface should preserve that option without requiring stable IDs for every input.

Two parts of the current code matter for hierarchical sources. A [`Resource`](../../crates/core/src/lib.rs) is identified only by its URL, and `provide` matches responses by URL, so two byte ranges of one file cannot be told apart. `Renderer::resolve` already draws the nearest loaded ancestor when a raster or sparse vector tile is confirmed missing, and previews can use resident ancestors while tiles load.

## Constraints on a batch

1. **Dispatch once per batch.** A frame visits few batches per layer. Choose the format and coordinate space outside the feature loop, with no dynamic call per feature.
2. **Leave `mvt::Layer` alone.** Do not copy decoded tiles into a general feature type. Keep compact integer geometry and shared attribute tables for MVT, and give external sources their own contiguous layout. Both can expose the same light row accessor to [style evaluation](../decisions/0003-style-evaluation-boundary.md).
3. **Make masks and buckets optional.** Tiled sources need clip masks so that translucent fills and strokes do not blend twice at borders, and they cache buckets by tile. An untiled chunk has no mask and caches by revision.
4. **Keep XYZ addressing in the XYZ source.** Each source can select data at the detail needed for a view. Its retrieval keys remain opaque to the drawing code.

## Hierarchical sources

Use these cases to test the proposed boundary before fixing a batch API. A hierarchy node, a fetch and a drawable batch can have different identities and lifetimes. Keep the source's addressing rules separate from any Morton or Hilbert ordering used to speed up local searches. A source with an existing index should be usable without building a second tree. For byte-range reads, key cached data by resource identity, revision and byte interval so that a file update cannot mix old hierarchy pages with new payloads.

| Source | Test case | Failure to catch |
| --- | --- | --- |
| [3D Tiles 1.1](https://docs.ogc.org/cs/22-025r4/22-025r4.pdf#page=37) | Refine a parent with two visible children. Delay one child, fail one, and leave one without content. Test inherited `REPLACE` and `ADD`, a child that overrides its parent's mode, and a tile with multiple contents. | Replacement opens a hole, draws overlapping copies or waits forever for an empty or failed child. Additive refinement drops the parent. The first response marks the entire tile ready. |
| [COPC](https://copc.io/) | Follow an octree entry with `pointCount = -1` to another hierarchy page. Visit a node with zero points and a populated child. Fetch two different byte ranges from one file. | The reader decodes a page as points, skips descendants or caches different chunks under one URL. |
| [Entwine Point Tile](https://entwine.io/en/latest/entwine-point-tile.html) | Deliver an additive point hierarchy as separate resources. Use its own fixture. EPT omits nodes with zero points and treats a missing child key as the end of a branch, so it cannot express the empty COPC node above. | Traversal assumes one file or loses points from coarser levels. |

First check whether the boundary can express the existing ancestor fallback without changing its output. Then replay small synthetic hierarchies without a 3D renderer. Track three sets separately. The view requests detail, the cache holds available data, and the last successfully presented frame identifies the batches and revisions used for picking. Test a parent P with two visible children A and B. In this example replacement switches the whole parent at once.

| Event | Replacement shown and pickable | Addition shown and pickable |
| --- | --- | --- |
| Only P is ready and its frame is presented. | P | P |
| A is ready and the next frame is presented. | P | P and A |
| B arrives but presentation fails. | P | P and A |
| Presentation succeeds on retry. | A and B | P, A and B |

Probe a feature unique to each batch after every step. Repeat with reversed arrival order and a late response after a camera change.

- **Replacement.** Keep the parent until every visible child is resolved. An empty leaf is resolved and leaves nothing to draw. An empty child with children of its own depends on them. Decide what a failed child does, since waiting for it would keep the parent forever. Pan a child into view after its siblings have replaced the parent.
- **Addition.** Retain ancestor contributions as children arrive.
- **Determinism.** Given the same view, available data and budget, choose the same batches for the next frame regardless of arrival order or earlier cameras. A point budget needs a fixed order for the nodes it drops. Otherwise an incremental frame cannot match a fresh renderer given the same data.
- **Single image.** Nothing intermediate is shown, so a replaced parent's content need not be fetched. Its hierarchy entry may still be needed to find the children. Additive ancestors are part of the final image and must be fetched.

Let the source interpret its detail metric. For example, a 3D Tiles source can project geometric error into pixels, while a COPC source can estimate projected point spacing and apply a point budget. The host schedules I/O and can merge adjacent ranges independently of the selected nodes.

Drawing can use the same hierarchy for a different question. The source decides what to fetch and at what detail. Drawing decides which of the resident data to visit and in what order. Pass conservative bounds, their coordinate space and any existing parent links. Distinguish the bounds of a single payload from bounds that cover a whole subtree. Only the latter can exclude all descendants. Drawing may subdivide a coarse batch further but should not have to. [Rendering backends](rendering-backends.md#spatial-indexes-for-drawing) covers that side.

See [Spatial indexes for 2D and 3D](spatial-indexes.md) for when to reuse a source hierarchy, scan a batch or build a local index.

These experiments leave [3D rendering](rendering-backends.md) and the existing 2D fast path unchanged.

## Traps to test

- **Precision.** Tile coordinates stay exact in `f32` at high zoom. Longitude, latitude and projected meters do not. Subtract a batch or view origin in `f64` before producing `f32` values.
- **Order and duplicates.** Chunks of an untiled source can overlap without clipping. Each feature must belong to one chunk, and batches must paint in a fixed order that does not depend on arrival.
- **GeoJSON compatibility.** Styles that rely on `geojson-vt` simplification, buffers and clustering keep the internal tiles. Even with `tolerance: 0` that path rounds coordinates to an extent of 8192, so a precise editing path must be a separate, explicit choice.
- **Queries after an update.** The frame on screen keeps the shapes and features it needs. Releasing or replacing the source must not change its answers.

## Prototypes

Each candidate should fail in a way that tells us something.

| Source | How to exercise the boundary | Failure to catch |
| --- | --- | --- |
| MVT over HTTP or in an archive | Deliver identical tiles in different orders and keep the native batches. | Arrival order changes blending or label priority. |
| Indexed file or paginated service | Return the same rows in different batches and compare with an unfiltered scan. Include missing attributes and geometry outside the view that paints into it. | A page limit is mistaken for complete coverage, or a filter drops a contributor. |
| Editable features in memory | Move a feature between batches. Delay a response for its old position until after the edit. | A stale result restores the old position or hides the new hit. |
| Tile grid that is not a quadtree | Use scales that are not powers of two or a projected CRS. | Tile borders show seams, or buckets are not reused. |
| Windowed raster | Split a reference image into windows with the neighboring samples the filter needs. | Resampling shows the storage boundaries. |

Start with an untiled vector layer drawn between MVT layers in one renderer. Its purpose is to test coordinate precision, columnar input and draw order. Do not assume that it will speed up edits, which [spatial invalidation](spatial-invalidation.md) tracks for the existing path. Compare it with a full scan at the same precision, and compare the GeoJSON path separately with its own tiled reference.

Then feed the same ordered batch to Wasm and to a native host. Try contiguous coordinates with offsets for parts and features, stable IDs, and attribute columns that distinguish missing values from nulls. Validate lengths and offsets once per batch. Compare an edit of one feature, keyed by ID and base revision, with replacing the whole batch. A patch against the wrong revision should trigger resynchronization. Connections, byte ranges, cancellation and scheduling stay in the host.

## Acceptance criteria

Check every prototype against the three kinds of use in ADR 0008.

- **Correctness.** Incremental results match a fresh renderer in RGBA and in ordered query results after every step, including randomized edits, delayed responses and failed presentations. Existing MVT pixels do not change.
- **Single image.** First draw, peak Wasm memory and startup do not regress. No index or retained frame is allocated.
- **Long-lived worker.** Overlapping draws of many tiles stay within a fixed memory limit without evicting data another draw still needs. Throughput does not regress.
- **Interactive map.** Growing a collection tenfold while the visible and changed features stay the same leaves the edit time nearly flat. Memory stays level over a long session.
- **Binary size.** Report the raw and compressed growth of the Wasm module for each change and weigh it against the measured gain. At `7167192` the module is 5,240,194 bytes, or 1,839,834 after `gzip -9`.
- **Existing paths.** MVT and continuous pan benchmarks show no repeatable regression beyond the noise of a same-build control.

Report bytes copied into Wasm, conversion time and bytes retained after eviction. Record differences between hosts under [ADR 0007](../decisions/0007-host-bindings.md).
