---
type: Measurement
title: Spatial candidates and moving a point
status: stable
---

# Spatial candidates and moving a point

The [pan controls](pan-regions.md) found that clipping to eight pixels still left a dense point layer expensive. These two experiments test [spatial invalidation](../issues/spatial-invalidation.md) on synthetic data. Early coordinate checks accounted for most of the time saved on a strip. A reusable grid helped more when generating a new GeoJSON tile or updating a small square over 100,000 points.

## Selecting points in a tile

Render the same seeded points from MVT and GeoJSON. Each feature is one circle with radius 3 px and opacity 0.65. Keep the decoded z14 tile and move between four views at z14.95, DPR 1, zero bearing. Compare the existing loop with two ways of selecting candidates before feature construction and paint evaluation. A linear scan checks the raw coordinates against the clip expanded by 4 px. A 32 × 32 grid first finds intersecting cells, marks their row IDs in a bitset, walks the bits in source order and applies the same bounds test. Both include the cost of producing the row list.

| Source, 100,000 points in random order | View | Full scan (ms) | Coordinate scan (ms) | Retained grid (ms) | Rebuild grid (ms) |
| --- | --- | ---: | ---: | ---: | ---: |
| MVT | 8 × 896 | 6.75 | 0.65 | 0.55 | 0.90 |
| GeoJSON | 8 × 896 | 6.69 | 0.64 | 0.55 | 0.92 |
| MVT | 896 × 896 | 36.73 | 36.78 | 37.18 | 37.49 |
| GeoJSON | 896 × 896 | 36.85 | 36.72 | 37.03 | 37.53 |

The narrow MVT view kept 1,696 points on average. The wide one kept 96,524. In a repeat the MVT strip took 6.67, 0.62, 0.54 and 0.90 ms respectively. Building a grid for one strip cost more than scanning coordinates. At these medians the grid would need roughly four similar queries to recover its construction cost. Keep the existing path for broad views.

The compressed sparse row (CSR) arrays use 1,025 offsets and one row ID per point, each four bytes. At 100,000 points this is 404,100 bytes per grid, plus object and allocator overhead. Construction uses 200,000 bytes of temporary cell IDs. Selection uses a 12,500 byte bitset plus four bytes per row in the selected cells before the exact test. The recorded Wasm pages cover multiple modes in one instance and cannot isolate the grid's cost.

## Selecting points before GeoJSON tiling

Use the same GeoJSON collection and disable tile retention. Generate four different internal tiles at z18 for 512 × 512 views at z18.95. Query the grid over normalized source coordinates with the tile buffer included. Pass candidate rows in source order through the original clipping and rounding code.

| Points | Order | Original scan (ms) | Retained grid (ms) | Rebuild grid (ms) |
| ---: | --- | ---: | ---: | ---: |
| 1,000 | Random | 0.105 | 0.095 | 0.101 |
| 10,000 | Random | 0.183 | 0.112 | 0.157 |
| 100,000 | Random | 1.033 | 0.284 | 0.726 |
| 100,000 | Sorted by x | 0.604 | 0.253 | 0.713 |

At 100,000 random points the grid returned about 1,685 rows before clipping. Sorting by x improved the original scan enough to change the result for a single use. The test excludes initial document parsing and index maintenance after edits.

Both tables show the first run's median wall time for a Wasm render through the TypeScript API, including RGBA output. Rotate the modes over four views, discard four warm-ups per mode and measure 24 draws per mode. Across two runs, all 7,448 comparisons including warm-ups matched the unmodified Wasm byte for byte. The 10,000-point controls alternate two translucent colors by feature ID to expose ordering errors. Compare each source with its own reference.

## Moving one marker at a fixed camera

Use an unmodified Wasm session for the 512 × 512 reference. Move an 8 px radius GeoJSON marker between eight integer screen positions over a separate static GeoJSON source. Include small overlapping moves and long jumps. Put a static circle at every stop. Enable queries and immutable input capture. Retain the static image and a mutable output copy (1 MiB each). Restore the old 32 × 32 square from the static image, then copy in the new square rendered with both layers in style order. The marker stays centered in the patch. Each small frame uses a separate camera aligned to the original pixel grid.

| Static points at z14.95 | Full frame (ms) | Patch (ms) | Patch with coordinate scan (ms) | Patch with retained grid (ms) |
| ---: | ---: | ---: | ---: | ---: |
| 1,000 | 0.560 | 0.116 | 0.065 | 0.059 |
| 10,000 | 4.605 | 0.789 | 0.161 | 0.171 |
| 100,000 | 44.829 | 7.435 | 0.990 | 0.502 |

Each patch variant ran against a fresh full-frame control. The full column shows the unmodified pair. Alternate the order every eight frames and take the median of 40 updates after eight warm-ups. Times include submit, render, presentation with an empty callback and both row copies for patches. Initial rendering, verification, query calls and browser presentation are excluded. The host uses separate sessions for the static frame and the patch, duplicating source data and query structures. The experiment measures warm updates only. It does not establish the memory cost of a shared implementation.

Across z14, 14.5 and 14.95, all 1,296 reconstructed frames matched full RGBA. Combine marker hits from the latest patch with static hits from the retained frame, in layer order. At the old and new positions, center and three boundary probes, all 7,776 point queries matched the full draw's ordered layer and feature IDs, including 3,024 with hits on both layers. In each of 27 runs a throwing presentation callback left the previous snapshot and its hits intact. The subsequent successful presentation removed the marker. This models layer selection at query time. It still builds a complete patch index.

Drawing the marker alone onto transparent RGBA8 and then compositing it over the opaque background in JavaScript failed exact comparison. At 100,000 points and z14.95, 1,794 pixel occurrences differed across 48 frames by up to two channel levels. Keep composition in the renderer when testing a retained surface. A separately rounded overlay cannot serve as the reference.

## Limits and reproduction

The renderer has since adopted early coordinate checks and fixed-camera partial redraws. [Spatial invalidation](../issues/spatial-invalidation.md) describes what it does now. The tables above predate that work.

These controls cover north-up Mercator, DPR 1, plain points and fixed radii. The patch assumes one point per feature, no translations or filters, and no wrap, clusters or edits in the indexed collection. Its 4 px padding applies only to the static circles. The larger marker is always inside the patch. Recheck query bounds, sort keys, camera precision, effect padding, label collisions and invalidation before generalizing. The measurements leave the source API open.

Use a disposable checkout of `128bfdb` with workspace dependencies installed. Copy [the benchmark patch](candidate-grid.patch), [the point generator](candidate-grid.ts) and [the marker replay](moving-point.ts) into `docs/measurements/`. The patch adds fixture-specific instrumentation to that checkout. The recorded runs used Rust 1.100.1 and Node 26.13.0 on macOS arm64.

```sh
cargo build --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm
cp target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm base.wasm
git apply docs/measurements/candidate-grid.patch
cargo build --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm
node docs/measurements/candidate-grid.ts mvt 100000 random tile
node docs/measurements/candidate-grid.ts geojson 100000 ordered source
node docs/measurements/candidate-grid.ts geojson 10000 random tile varied
TRIAL_MODE=0 node docs/measurements/moving-point.ts 100000 14.95
TRIAL_MODE=1 node docs/measurements/moving-point.ts 100000 14.95
TRIAL_MODE=2 node docs/measurements/moving-point.ts 100000 14.95
```

[Run summaries](spatial-results.jsonl) include medians and p95 in milliseconds. Grid modes 0–3 are the four columns in the first table. Modes 4 and 5 retain and rebuild the source grid respectively. Mode 0 has no row counter. For marker runs, omitted mode means 0. The two timing records are full and patch. `different` and `maxDelta` describe the transparent overlay control.
