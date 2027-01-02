---
type: Measurement
title: Editing parcels in a projected CRS and printing them on the CPU
status: stable
---

# Editing parcels in a projected CRS and printing them on the CPU

[examples/parcels](../../examples/parcels/README.md) edits parcels in Japanese Plane Rectangular CS IX (`EPSG:6677`) through the public entry points of `@ml2d/render` and prints them on the CPU. The numbers are from [`173a644bc`](https://github.com/MIERUNE/ml2drender/tree/173a644bc), where the example still converted its parcels to longitude and latitude and passed them as GeoJSON. Since then it passes them in the units of the CRS as [projected batches](untiled-batches.md), so a run on a later revision measures another path.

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

Other `rustc` builds ran on the same machine, so the timings are rough. All tested parcels have **4 vertices**; features with many vertices (such as long coastlines or detailed boundaries) remain untested.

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
