---
type: Measurement
title: "GeoJSON tiling and clustering, 2026-12-23"
status: stable
---

# GeoJSON tiling and clustering, 2026-12-23

Measured Wasm main-thread CPU time on macOS arm64 with Rust 1.100.1 and Node 26.13.0. The base is `348c815`. The previous build includes the symbol and render changes and differs from the candidate only in `geojson.rs` and `supercluster.rs`. Use the previous build to isolate the GeoJSON changes.

## Initialization through first frame

The driver alternates the two builds with a fresh renderer per draw, discards five warm-up pairs and measures 21 pairs. All frames were nonempty and matched byte for byte. The times are medians from two separate runs.

| Scene | Base → candidate, ms | Previous → candidate, ms |
|---|---:|---:|
| One GeometryCollection of 512 points | 30.84 → 1.03 | 35.21 → 1.10 |
| 10,000 separate point features | 17.22 → 16.73 | 20.51 → 19.58 |
| Same 10,000 features clustered | 39.45 → 35.79 | 44.21 → 39.40 |

The large change in the first row comes from visiting each collection member by reference. Previously each member copied the entire parent collection. Separate point features do not incur this cost.

## Rebuilding tiles on a warm renderer

The renderer retains style and glyphs and drops tiles after each view. The changes below are medians of paired time ratios against the previous build. The first RGBA check matched for each case. Peak Wasm memory across these cases went from 19.3 to 18.9 MiB. The last two timing results were inconclusive.

| Scene | 51 pairs | 101 pairs | Faster in the longer run |
|---|---:|---:|---:|
| GeoJSON lines, 8 layers | −17.9% | −19.5% | 89/101 |
| GeoJSON 10k labels | −10.9% | −10.6% | 91/101 |
| Tokyo 512 Japanese labels | −4.9% | −2.9% | 66/101 |
| GeoJSON 1024 icons | −3.0% | −2.4% | 71/101 |

## Reproduction

Build each checkout with `cargo build --locked --profile wasm -p ml2drender-wasm --target wasm32-unknown-unknown`. Use the candidate checkout with GL JS fixtures at `e99b5ba`, TypeScript installed and the other builds in `../base` and `../previous`.

```sh
wasm=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
node docs/measurements/geojson-tiling.mjs "../base/$wasm" "$wasm"
node docs/measurements/geojson-tiling.mjs "../previous/$wasm" "$wasm"
cases='GeoJSON 10k labels$|GeoJSON 1024 icons$|GeoJSON lines, 8 layers$|Tokyo 512 Japanese labels$'
node scripts/bench.ts base=../base previous=../previous head=. --paired --thread-cpu --samples 51 --filter "$cases"
node scripts/bench.ts previous=../previous head=. --paired --thread-cpu --samples 101 --filter "$cases"
ML2D_VERIFY_REUSE=1 cargo run --release --locked -p ml2drender-cli -- render-tests
```

The native `target/test-report/render/results.json` matched the base byte for byte across 1,482 cases, each drawn twice, including 11 projected views.
