---
type: Measurement
title: "Querying a displayed frame, 2026-12-23"
status: stable
---

# Querying a displayed frame, 2026-12-23

Compared with `dc2ac88` on macOS arm64 using Rust 1.100.1 and Node 26.13.0. The renderer serializes one hit at a time and scans the records directly for viewport queries. Previously it collected the candidate IDs and built a JSON tree for all hits before writing the response.

## Wasm results

The fixture draws a 64 × 64 grid of GeoJSON points on a 512 × 512 map. Each point has an ID, a label and a rank. Each build renders once and detaches the index. Timings cover the Wasm query through JSON output. They exclude drawing, JavaScript decoding, parsing and construction of the public feature objects. The separate change to decode text directly from Wasm memory is outside this measurement.

| Query | Hits | Base → candidate, ms | Paired change | Second run, ms | Paired change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Center point | 1 | 0.00384 → 0.00309 | −20.2% | 0.00381 → 0.00306 | −19.7% |
| 64 × 64 box | 253 | 0.379 → 0.122 | −67.9% | 0.376 → 0.122 | −67.3% |
| Viewport | 4,096 | 5.779 → 1.698 | −70.7% | 5.801 → 1.711 | −70.5% |

Each run alternates the two builds for five warm-up pairs and 31 measured pairs. Times are median main-thread CPU milliseconds per query. Changes are medians of paired time ratios. A sample batches 256 point queries, eight box queries or one viewport query. The last response of each batch matched byte for byte, including warm-ups.

In both runs Wasm linear memory stayed at 161 pages for both builds through the box queries. The viewport query grew the base to 178 pages and left the candidate at 161 pages. Each page is 64 KiB.

## Reproduction

Build both checkouts with `cargo build --locked --profile wasm -p ml2drender-wasm --target wasm32-unknown-unknown`. From the candidate with the base at `../base`, run the comparison twice.

```sh
wasm=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
node docs/measurements/feature-queries.mjs "../base/$wasm" "$wasm"
```

For drawing checks with GL JS fixtures at `e99b5ba`, run `node scripts/bench.ts base=../base head=. --paired --thread-cpu`. All 38 RGBA comparisons matched. The native reports from `ML2D_VERIFY_REUSE=1 cargo run --release --locked -p ml2drender-cli -- render-tests` also matched byte for byte across 1,482 cases, each drawn twice.

## Recheck against 65b6e20

Run the Wasm commands above using `65b6e20` as the baseline and the combined query and point-layer changes as the candidate. Across 31 pairs on the same platform, median paired query times fell 21.3% for a single hit, 67.1% for the box and 70.4% for the viewport. All 31 pairs improved in each case. Running `node scripts/compare-wasm.ts "../base/$wasm" "$wasm"` also produced identical output for 1,303 standard, 800 hillshade and 876 raster frames.
