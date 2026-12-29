---
type: Issue
title: Source abstraction beyond quadtree tiles
status: draft
---

# Source abstraction beyond quadtree tiles

Can the core accept untiled vector sources, other tile grids and raster windows without slowing the existing MVT and Web Mercator paths? [ADR 0008](../decisions/0008-source-access.md) proposes the boundary. This issue tracks the batch contract, the traps to test and the prototypes needed before adopting it.

## Where the code stands

Retrieval is already separate from drawing. The host fetches and the core decodes. MVT and GeoJSON share the same drawing code, but only because GeoJSON is cut into internal tiles first. `TileFeatures` in `crates/core/src/render/mod.rs` requires a `RenderTile`, a `Mask` and an `mvt::Layer`. There is no direct input for untiled batches, other tile grids or raster windows.

The drawing code itself depends less on the quadtree than its input type suggests. Triangulation, line tessellation, symbol layout and rasterization work on local coordinates and screen triangles. A tile from another grid needs the same local transform and clip mask. The quadtree assumption lives mostly in coverage planning (`TileId { z, x, y }`) and in the way `TileFeatures` ties its parts together.

[Spatial invalidation](spatial-invalidation.md#replacing-a-small-geojson-source) already separates the unit of data replacement from the region repainted. A host can replace a marker source in full while the renderer redraws only the old and new footprints. A future batch interface should preserve that option without requiring stable IDs for every input.

## Constraints on a batch

1. **Dispatch once per batch.** A frame visits few batches per layer. Choose the format and coordinate space outside the feature loop, with no dynamic call per feature.
2. **Leave `mvt::Layer` alone.** Do not copy decoded tiles into a general feature type. Keep compact integer geometry and shared attribute tables for MVT, and give external sources their own contiguous layout. Both can expose the same light row accessor to [style evaluation](../decisions/0003-style-evaluation-boundary.md).
3. **Make masks and buckets optional.** Tiled sources need clip masks so that translucent fills and strokes do not blend twice at borders, and they cache buckets by tile. An untiled chunk has no mask and caches by revision.
4. **Keep quadtree planning in the XYZ source.** Other sources map bounds and resolution to retrieval keys the core does not interpret.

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
