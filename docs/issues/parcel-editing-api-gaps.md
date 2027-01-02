---
type: Issue
title: Measurements and remaining API gaps from projected parcel editing
status: draft
---

# Measurements and remaining API gaps from projected parcel editing

[examples/parcels](../../examples/parcels/README.md) verifies the [ADR 0010](../decisions/0010-interactive-editing.md) editing boundary and CPU print parity in Japanese Plane Rectangular CS IX (`EPSG:6677`) using only the public `@ml2d/render` entry point (`packages/ml2drender/src/index.ts`).

The responsibility split across the renderer, the editing layer and the application lives in [ADR 0010](../decisions/0010-interactive-editing.md#proposed-decision). This issue records the measurements and the remaining renderer API gaps exposed by the example.

## Functional verification and CPU print parity

Verified by `node examples/parcels/tests/parcels.test.ts` on top of `crsToScreen` / `screenToCrs`:

- **Editing invariants.** Shared-vertex drag across two parcels, pan during drag (`submitView`), snap to a third parcel corner, cancel, re-drag and commit (single undo step), rejected invalid style edit, rejected stale-revision edit, undo, and redo all pass.
- **Session equivalence.** After every step, settled RGBA pixels and ordered `queryRenderedFeatures` hits match a freshly initialized `MapSession` byte-for-byte.
- **Coordinate preservation.** Untouched vertices remain IEEE 754 `f64` bit-identical to the application-owned EPSG:6677 source coordinates across commits, cancellations, undo, and redo.
- **CPU print parity (1:500 scale, 320 × 240 CSS px logical viewport).**

| DPI | `pixelRatio` | Output size (px) | Area-averaged match vs 96 dpi | Mean RGB diff (0..255) |
| --- | ---: | --- | ---: | ---: |
| 96 | 1 | 320 × 240 | 100% (byte-identical to `MapSession`) | 0.000 |
| 300 | 3.125 | 1000 × 750 | 98.76% | 0.803 |
| 600 | 6.25 | 2000 × 1500 | 99.20% | 0.618 |

- At 300 dpi, a queryable `MapSession` produces identical pixels to independent `MapRenderer` and the exact same `queryRenderedFeatures` parcel and label set as 96 dpi.
- Lot-number label centroids converge within **0.049–0.213 CSS px** between 300 dpi and 600 dpi (the 0.31–0.92 CSS px shift against 96 dpi comes from whole-pixel snapping at `pixelRatio: 1`).

## Controlled measurements at 1,000 and 10,000 parcels

Measured by `node examples/parcels/tests/bench.ts` using identical steps on contiguous 4-vertex EPSG:6677 parcel grids (4 vertices + 1 label per parcel; 640 × 480 CSS px viewport at 1:500 scale), dragging an interior corner shared by 4 parcels.

> [!NOTE]
> **Measurement caveat.** These numbers were collected while other `rustc` builds were active on the same host (re-run `node examples/parcels/tests/bench.ts` on an idle host before treating timings as final). All tested parcels have **4 vertices**; features with many vertices (such as long coastlines or detailed boundaries) remain untested.

### 1,000 parcels (4,000 vertices + 1,000 labels)

| Operation | Cold (ms) | Warm median (ms) | Warm runs | Notes |
| --- | ---: | ---: | ---: | --- |
| Initial EPSG:6677 → GeoJSON conversion | 23.35 | 7.69 | 5 | One `ProjectedRenderer.unproject` Wasm call per point |
| First `submit` + CPU render | 85.54 | 18.98 | 5 | Fresh `MapSession`; re-projects GeoJSON back to EPSG:6677 |
| `beginDrag` (hit + editor `VertexGrid`) | 2.796 | 0.045 | 9 | Cold includes lazy grid build; warm reuses grid |
| `moveDrag` full vertex scan (`crsToScreen`) | 1.624 | 0.851 | 15 | Baseline linear scan over all 4,000 vertices |
| `moveDrag` editor `VertexGrid` (`crsToScreen` / `screenToCrs`) | 0.313 | 0.018 | 51 | Agrees with full scan on snap target |
| Drag `FeatureSet.update` + `submit` + CPU redraw | 34.42 | 3.41 | 9 | Incremental patch + software render |

### 10,000 parcels (40,000 vertices + 10,000 labels)

| Operation | Cold (ms) | Warm median (ms) | Warm runs | Notes |
| --- | ---: | ---: | ---: | --- |
| Initial EPSG:6677 → GeoJSON conversion | 122.95 | 124.92 | 5 | One `ProjectedRenderer.unproject` Wasm call per point |
| First `submit` + CPU render | 179.63 | 103.88 | 5 | Fresh `MapSession`; re-projects GeoJSON back to EPSG:6677 |
| `beginDrag` (hit + editor `VertexGrid`) | 7.644 | 0.040 | 9 | Cold includes lazy grid build; warm reuses grid |
| `moveDrag` full vertex scan (`crsToScreen`) | 13.127 | 8.889 | 15 | Linear scan exceeds warm CPU redraw (`4.11 ms`) |
| `moveDrag` editor `VertexGrid` (`crsToScreen` / `screenToCrs`) | 0.051 | 0.012 | 51 | ~740× faster than full scan; agrees on snap target |
| Drag `FeatureSet.update` + `submit` + CPU redraw | 12.78 | 4.11 | 9 | Incremental patch + software render |

## Remaining API gaps

1. **Largest remaining bottleneck in this example: projected-CRS untiled batch input in `MapSession` (including points and symbols).**
   - Even with `crsToScreen` / `screenToCrs` removing Wasm crossings during drags, loading 10,000 parcels still spends `124.92 ms` (warm median) converting EPSG:6677 coordinates into longitude/latitude GeoJSON via an auxiliary `MapRenderer`, followed by `103.88 ms` re-projecting and tiling them in the renderer.
   - Extending [untiled batches](source-abstraction.md) to points and symbol labels and exposing them to `MapSession` and CPU rendering removes the round-trip and the auxiliary `MapRenderer` without adding editor logic to the core.
2. **Untested geometry shape: features with many vertices.**
   - `VertexGrid` in `examples/parcels` only exercises 4-vertex rectangles. Edge-segment snapping and features with thousands of vertices need separate measurements in the editing layer before finalizing editor-side indexing.
3. **Additional open gaps outside the current example:**
   - **Non-Mercator raster grids** (e.g. plane-rectangular GeoTIFF orthophotos under cadastral vectors) remain unresolved in [source abstraction](source-abstraction.md).
   - **Datum mismatch checks** stay outside core, so hosts need a companion validation or conversion step to avoid silently overlaying mismatched datums.
   - **Callout / leader-line labels** interact with collision detection and cannot be solved purely by a collision-free custom layer.

## Next checks

1. Re-run `node examples/parcels/tests/bench.ts` on an idle host (no concurrent Rust builds) to lock in baseline timings.
2. Connect projected untiled batches—including points and symbol labels—to `MapSession` and CPU rendering, comparing pixels, ordered hits and load/redraw timings against the GeoJSON path in `examples/parcels`.
3. Add a many-vertex polyline/polygon benchmark to `examples/parcels` to test editor-side vertex and edge indexing before considering any renderer-side candidate query.
