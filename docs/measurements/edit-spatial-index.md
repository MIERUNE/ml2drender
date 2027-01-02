---
type: Measurement
title: Editor-side vertex and edge spatial indexing on dense geometries
status: stable
---

# Editor-side vertex and edge spatial indexing on dense geometries

Can a pure TypeScript editing layer outside the renderer handle **both vertex and edge snapping**—including a single 50,000-vertex coastline, 100,000-vertex dense polygons, and mixed-scale roads—using only `PresentedMap.crsToScreen` / `screenToCrs`?

## Method

[edit-spatial-index.ts](edit-spatial-index.ts) runs against a real `MapSession` in Japanese Plane Rectangular CS IX (`EPSG:6677`) using only the public entry point (`packages/ml2drender/src/index.ts`):

1. **Randomized parity check.** Across 4 rotated/fractional-density views (`bearing` 0°, 37°, 143°, 270°; `pixelRatio` 1, 1.25, 1.5, 2) and 80 random queries, plus incremental vertex edits on both a dense coastline and a shared parcel corner, `ChunkedSpatialIndex` must match `FullScan` identically in feature ID, vertex/edge index, order, coordinates, and segment parameter `t`.
2. **Hit-query benchmark across 4 workloads.** Every query point is sampled within ±3 CSS px of a real on-screen feature vertex so queries exercise genuine snapping hits rather than empty-space early exits (radius `12` CSS px, `bearing` 19°, `pixelRatio` 1.25). Three implementations are compared:
   - `FullScan`: linear scan of all vertices/edges via `crsToScreen` (9 runs).
   - `FeatureBboxGrid`: one bbox per feature in a 50 m hash grid with overflow (15 runs).
   - `ChunkedSpatialIndex`: splits each feature into contiguous 32-edge chunks stored in a flat `Float64Array` bbox array + 40 m hash grid with an overflow set for chunks spanning >16 cells + incremental O(chunk) `updateVertex` (31 runs).

> [!NOTE]
> Collected while other `rustc` builds were active on the host. Re-run `node docs/measurements/edit-spatial-index.ts` on an idle host to refresh absolute timings; the relative ratios (~1,000× on the 50,000-vertex coastline) are structural.

## Results

All randomized vertex/edge parity checks and incremental update checks passed.

| Workload | Index | Build (ms) | Vertex snap median (ms) | Edge snap median (ms) | `updateVertex` median (ms) | Avg hits (V / E) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `parcels-10k` (10,000 × 4v, 40k edges) | `FullScan` | 2.74 | 4.776 | 3.069 | 0.0004 | 4.0 / 8.0 |
| | `FeatureBboxGrid` | 5.14 | 0.008 | 0.011 | 0.0007 | 4.0 / 8.0 |
| | `ChunkedSpatialIndex` (10,000 chunks, 0 overflow) | 6.77 | **0.005** | **0.007** | **0.0005** | 4.0 / 8.0 |
| `coastline-50k` (1 × 50,000v, 49,999 edges) | `FullScan` | 0.01 | 1.941 | 3.660 | 0.0002 | 5.3 / 6.3 |
| | `FeatureBboxGrid` | 0.12 | 2.218 | 7.167 | 0.2103 | 5.2 / 6.2 |
| | `ChunkedSpatialIndex` (1,563 chunks, 0 overflow) | 3.11 | **0.002** | **0.005** | **0.0004** | 5.1 / 6.1 |
| `complex-200x500` (200 × 500v, 100k edges) | `FullScan` | 0.08 | 7.170 | 18.822 | 0.0001 | 5.3 / 6.3 |
| | `FeatureBboxGrid` | 4.02 | 0.037 | 0.074 | 0.0019 | 5.3 / 6.3 |
| | `ChunkedSpatialIndex` (3,200 chunks, 0 overflow) | 3.16 | **0.010** | **0.010** | **0.0011** | 5.5 / 6.5 |
| `mixed-scale-90k` (10k parcels + 50k coast + 100 × 500 m roads) | `FullScan` | 1.52 | 3.900 | 10.856 | 0.0001 | 4.0 / 8.0 |
| | `FeatureBboxGrid` | 2.24 | 0.038 | 0.054 | 0.2698 | 4.0 / 8.0 |
| | `ChunkedSpatialIndex` (11,663 chunks, 100 overflow) | 2.97 | **0.011** | **0.013** | **0.0003** | 4.0 / 8.0 |

## Conclusions

1. **Per-feature bbox grids break on dense single features.** On a 50,000-vertex coastline, `FeatureBboxGrid` degrades to full-feature scanning (`7.167 ms` edge snap; `0.210 ms` per vertex edit), whereas splitting into 32-edge chunks brings edge snapping down to **`0.005 ms`** (~1,430× faster) and incremental vertex updates to **`0.0004 ms`**.
2. **Mixed scales stay bounded.** Routing chunks whose bbox spans more than 16 cells into a small overflow set handles 500 m straight roads alongside 0.5 m coastline segments without cell explosion (`2.97 ms` build, `0.013 ms` edge snap across 90,300 vertices).
3. **A pure TypeScript editing package (`@ml2d/edit`) does not need Rust or renderer-side vertex/edge queries** when the application owns source coordinates: build stays at 3–7 ms, per-frame vertex + edge snapping stays at **0.005–0.013 ms** (under 0.2% of a 120 fps frame), and independent `MapRenderer` exports allocate zero editing memory.

## Reproduce

```sh
pnpm build:wasm
node docs/measurements/edit-spatial-index.ts
```
