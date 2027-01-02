---
type: Measurement
title: "Reading inline GeoJSON collections, 2026-12-31"
status: stable
---

# Reading inline GeoJSON collections, 2026-12-31

The point-only reader was fastest for 100,000 points. Changing the last
geometry to `null` made it fall back to building the entire JSON tree.
Its Wasm memory grew from 22.94 to 131.56 MiB. The direct row reader
used 23 MiB in both cases.

## First frame

Each cell gives **median CPU milliseconds / maximum Wasm linear memory
in MiB**. The null, filtered and mixed inputs each start with 100,000
features. The filter keeps even IDs. The mixed input alternates points,
lines and polygons.

| Input | Baseline | Points only | Stream | Direct rows |
| --- | ---: | ---: | ---: | ---: |
| 100 points | 1.10 / 2.38 | 1.16 / 2.38 | 0.98 / 2.38 | 0.96 / 2.38 |
| 10,000 points | 18.43 / 14.81 | 11.44 / 3.81 | 19.98 / 3.81 | 14.60 / 3.81 |
| 100,000 points | 301.44 / 131.56 | 184.60 / 22.94 | 268.84 / 23.00 | 198.06 / 23.00 |
| Last geometry null | 312.12 / 131.56 | 343.29 / 131.56 | 265.35 / 23.00 | 206.99 / 23.00 |
| Even IDs only | 343.35 / 127.00 | 378.51 / 127.00 | 295.47 / 24.06 | 230.94 / 24.06 |
| Mixed geometries | 637.33 / 193.88 | 600.72 / 193.88 | 494.30 / 42.62 | 353.15 / 41.12 |
| 30,000 lines | 106.37 / 56.06 | 107.19 / 56.06 | 105.88 / 12.31 | 75.59 / 12.31 |
| 30,000 polygons | 230.78 / 80.69 | 237.33 / 80.69 | 207.35 / 20.50 | 188.93 / 19.81 |

The four builds share the same baseline and JS host.

- **Baseline** (`03d8e420`) parses the complete style into a JSON tree.
- **Points only** applies the Rust diff from [#688](https://github.com/MIERUNE/ml2drender/pull/688)
  at `e84c4e71`. Its fast path handles unfiltered two-coordinate points.
- **Stream** (`1e6d9a32`) counts rows while reading declarations and
  constructs a feature map per row on a second pass.
- **Direct rows** (`2cfd8e48`) keeps the two passes. It reads the ID,
  properties and geometry fields separately. A point goes straight into
  the index. Other shapes share the geometry converter with the tree reader.
  Coordinate arrays and properties still use JSON values.

For 100,000 points, Direct rows took less time than Stream in all eight
rounds. The median of the per-round time ratios was 0.77 against Stream
and 1.12 against Points only. The Wasm module grew by 4,247 bytes gzipped relative to Stream
and by 10,715 relative to the baseline (gzip level 9).

The provisional cutoff is 64 KiB with a literal `"FeatureCollection"` in
the style. The 100-point case stayed on the original path. Timings that
small are noisy. The optimization covers initial style loading. Source
replacement through edit commands uses a separate reader.

## Method

The [driver](inline-geojson.mjs) creates seeded data with stable IDs in a
10 × 10 tile area at z14. It draws a 384 × 384 view at DPR 1 with queries
enabled, immutable inputs and progressive rendering disabled. The clock
measures calling-thread CPU time from `submit` through the first `render`,
including serialization. Input generation, module compilation, presentation
and assertions are outside the timer.

Each round creates fresh sessions and rotates the order of the four builds.
After two warm-ups, each build ran twice in each position. All timed draws
used a 256 MiB limit. A separate draw with the default 128 MiB limit on
Direct rows supplied the reference for each input. Every image and ordered
feature query matched. The memory reading after each render includes free
space in the instance and excludes the JS heap. The number of visible
features can affect both tile and query memory.

## Reproduction

The reference machine ran macOS arm64, Node 26.13.0 and rustc 1.100.1.
From the checkout containing this report, with all four commits available,
create separate build trees and run the comparison.

```sh
out=$(mktemp -d)
git worktree add --detach "$out/base" 03d8e420
git worktree add --detach "$out/points" 03d8e420
git diff 03d8e420...e84c4e71 -- crates | git -C "$out/points" apply -
git worktree add --detach "$out/stream" 1e6d9a32
git worktree add --detach "$out/rows" 2cfd8e48
for build in base points stream rows; do
  (cd "$out/$build" && cargo rustc --locked -p ml2drender-wasm \
    --target wasm32-unknown-unknown --profile wasm -- -C link-arg=--compress-relocations)
  cp "$out/$build/target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm" "$out/$build.wasm"
done
node --expose-gc --no-liftoff docs/measurements/inline-geojson.mjs \
  "$out/base.wasm" "$out/points.wasm" "$out/stream.wasm" "$out/rows.wasm"
```
