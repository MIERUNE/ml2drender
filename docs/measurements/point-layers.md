---
type: Measurement
title: "Drawing circles and heatmaps, 2026-12-23"
status: stable
---

# Drawing circles and heatmaps, 2026-12-23

Circle and heatmap layers now read the tile's flat coordinates in source order and round each point before testing tile ownership. Only symbol layout keeps editable paths for merging lines. Spatial expressions and the displayed feature index still use the full original tile geometry.

Heatmaps reuse feature-independent weights and radii per tile. The final pass selects density rows once per output row and reuses the color at zero density, including custom ramps with an opaque first stop.

## Results

Wasm on macOS arm64 with Rust 1.100.1 and Node 26.13.0. Both builds start at `dc2ac88` and include the [query output changes](feature-queries.md). The table isolates the point drawing and index construction changes.

| Layer | Previous → candidate, ms | Paired change | Second run, ms | Paired change |
| --- | ---: | ---: | ---: | ---: |
| Circles | 2.211 → 1.881 | −13.5% | 2.308 → 2.007 | −13.4% |
| Circles with indexing | 2.534 → 2.277 | −10.5% | 2.621 → 2.366 | −9.5% |
| Two circle layers with indexing | 4.950 → 4.311 | −13.4% | 5.287 → 4.479 | −12.6% |
| Heatmap with uniform weights | 9.383 → 5.655 | −40.3% | 10.049 → 6.213 | −39.8% |
| Heatmap with feature weights | 10.033 → 6.394 | −32.9% | 10.132 → 6.813 | −32.6% |

Each session draws 4,096 GeoJSON points on a 512 × 512 map at zoom zero. The camera moves east by 0.1° per frame. Each run alternates both builds, discards five warm-up pairs and measures 31 pairs. Values are median main-thread CPU times for `session.render()`, including optional indexing. Submission, presentation and querying are outside the timer. Changes are medians of paired time ratios. The candidate was faster in 25–28 pairs for circles and all 31 pairs for both heatmaps in each run.

All frames matched byte for byte. Query results for the first and last frames matched for both indexed scenes. A separate comparison with `dc2ac88` also matched, with median paired time reductions of 12–19% for circles and 35–40% for heatmaps.

For a transition check, use two GeoJSON points at [−40, 0] and [40, 0] with radius properties 8 and 22. Render a 259 × 163 view at zoom zero, centered at [0, 0]. Change `heatmap-radius` from `["get", "radius"]` to 14 over 1,000 ms. The previous and candidate builds returned identical pixels and redraw flags before the change and at 0, 500 and 1,000 ms into the transition.

## Reproduction

Build the previous, candidate and base checkouts with `cargo build --locked --profile wasm -p ml2drender-wasm --target wasm32-unknown-unknown`. Use the candidate's JavaScript package for both modules. With the earlier query changes alone at `../previous` and `dc2ac88` at `../base`, run

```sh
wasm=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
for run in 1 2; do
  node docs/measurements/point-layers.mjs "../previous/$wasm" "$wasm"
done
node docs/measurements/point-layers.mjs "../base/$wasm" "$wasm"
```

With GL JS fixtures at `e99b5ba`, the native `ML2D_VERIFY_REUSE=1 cargo run --release --locked -p ml2drender-cli -- render-tests` reports in `target/test-report/render/results.json` matched `dc2ac88` across 1,482 cases, each drawn twice.

## Drawing benchmarks against `dc2ac88`

Both full runs with the default sample count exceeded the 10% time threshold for GeoJSON lines with eight layers (+12.1% and +20.1%). The second also exceeded it for Tokyo label reuse (+11.3%). The relative interquartile ranges were 38.5–50.6% in these cases. All 38 image hashes matched in both runs. Peak Wasm memory stayed at 18.4 MiB.

An initial 151-pair comparison of four line cases showed −0.4% for the eight-layer case and −1.7% to +2.1% for the other three. A separate 151-pair comparison of both flagged cases included a control using the same base build twice. The numbers in parentheses count faster pairs.

| Comparison | GeoJSON lines, 8 layers | Tokyo 512 Japanese labels (reuse) |
| --- | ---: | ---: |
| Base against itself | −1.5% (80/151) | +2.1% (71/151) |
| Candidate against previous | −5.6% (82/151) | +0.1% (75/151) |
| Candidate against base | +0.8% (75/151) | +1.4% (70/151) |

The longer comparisons did not reproduce the double-digit slowdowns. A full run with `--samples 45` passed the same time and memory thresholds. All 38 images matched. The 36 view cases used 45 pairs each and the two XYZ series used the standard cap of nine. The paired changes for the two flagged cases were −9.4% (27/45) and −0.7% (24/45), respectively.

```sh
node scripts/bench.ts base=../base head=. --paired --thread-cpu
node scripts/bench.ts base=../base head=. --paired --thread-cpu --samples 151 --filter 'GeoJSON lines, 8 layers$|MVT road lengths|bright line only'
filter='GeoJSON lines, 8 layers$|Tokyo 512 Japanese labels .*reuse'
node scripts/bench.ts base=../base control=../base --paired --thread-cpu --samples 151 --filter "$filter"
node scripts/bench.ts previous=../previous head=. --paired --thread-cpu --samples 151 --filter "$filter"
node scripts/bench.ts base=../base head=. --paired --thread-cpu --samples 151 --filter "$filter"
node scripts/bench.ts base=../base head=. --paired --thread-cpu --samples 45
```

## Recheck against 65b6e20

Run the point-layer probe above with `65b6e20` as the baseline and both the query and point-layer changes enabled in the candidate. Median paired times fell 14.0% for circles, 11.0% for indexed circles, 12.7% for two indexed layers, 39.9% for heatmaps and 31.8% for weighted heatmaps. All 31 pairs improved in each case. These figures include both changes.
