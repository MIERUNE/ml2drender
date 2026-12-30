---
type: Measurement
title: "Reading inline GeoJSON collections, 2026-12-30"
status: draft
---

# Reading inline GeoJSON collections, 2026-12-30

The prototype reads large styles twice. It counts features while reading the
declarations, then converts one feature at a time using the compiled source
options. This avoids holding the entire JSON tree alongside the index. The
second pass costs CPU time for some smaller collections.

## First frame

The baseline was `03d8e420`. The candidate used the same host and the two-pass
reader for styles of at least 64 KiB containing the literal `"FeatureCollection"`.
The cutoff is provisional. The 100-point style stayed on the original path.

| Points | Wasm high-water mark, MiB | Run 1, ms | Run 2, ms |
| ---: | ---: | ---: | ---: |
| 100 | 2.38 → 2.38 | 0.75 → 0.65 | 0.71 → 0.67 |
| 10,000 | 14.81 → 3.81 | 17.90 → 18.51 | 17.02 → 17.86 |
| 100,000 | 131.56 → 23.00 | 262.53 → 233.07 | 315.74 → 287.33 |

Each run alternated fresh sessions, discarded three warm-up pairs and measured
15 pairs. Times are medians of main-thread CPU time from `submit` through
`render`, including style serialization. Module compilation, input generation,
presentation and assertions are outside the timer. Every image matched byte
for byte and contained visible points. The 100,000-point candidate was faster
in 15 and 12 pairs respectively. At 10,000 points it was faster in only 4 and
5 pairs.

Both timed builds used a 256 MiB limit. In a separate check with the default
128 MiB limit the baseline rejected the 100,000-point submission and the
candidate rendered it. The memory metric is the largest Wasm linear memory
size observed after rendering. It excludes the JS heap and includes free
space inside the instance. More visible features can increase tile and query
memory even for the same input count.

## Reproduction

Use macOS arm64, Node 26.13.0 and rustc 1.100.1 for the recorded conditions.
Build in the baseline and candidate checkouts with separate target directories.

```sh
cargo rustc --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm -- -C link-arg=--compress-relocations
```

From the candidate checkout, with the baseline checkout in `../base`, run twice.

```sh
node --no-liftoff docs/measurements/inline-geojson.mjs \
  ../base/target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm \
  target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
```

The [driver](inline-geojson.mjs) generates stable IDs and seeded points across
a 10 × 10 tile area at z14. It draws one 384 × 384 view at DPR 1 with queries
enabled, immutable inputs and progressive rendering disabled. The experiment
covers initial inline style loading. Large source replacements via edit
commands use a separate JSON reader.
