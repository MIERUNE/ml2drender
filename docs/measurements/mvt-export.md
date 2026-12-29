---
type: Measurement
title: "Projected MVT export, 2026-12-23"
status: stable
---

# Projected MVT export, 2026-12-23

Measured `projected(crs).getTile()` on macOS arm64 with Rust 1.100.1 and Node 26.13.0. Both Wasm builds start at `348c815` with the same symbol, render and GeoJSON changes. The control retains the original MVT encoder and projected export code. The candidate reuses encoding buffers, keeps one copy of each dictionary entry and writes projected coordinates directly into flat paths.

Each run alternates the two builds for five warm-up pairs and 31 measured pairs per case. Times are median main-thread CPU milliseconds. Changes are medians of paired time ratios. Every exported tile matched byte for byte, including the warm-ups. These timings cover export on a warm renderer and exclude renderer initialization and the byte comparison.

| Input | Output bytes | Run 1, ms | Change | Run 2, ms | Change |
|---|---:|---:|---:|---:|---:|
| 10,000 points | 219,961 | 8.74 → 4.49 | −47.7% | 8.39 → 4.47 | −47.3% |
| 1,500 lines | 37,461 | 2.23 → 1.41 | −38.3% | 2.24 → 1.51 | −27.3% |
| Berlin, four vector tiles | 359,857 | 33.59 → 28.12 | −15.8% | 34.16 → 31.32 | −9.1% |

The synthetic GeoJSON inputs repeat three properties and export at zoom 0. The Berlin case shifts the Web Mercator output grid by half a tile at zoom 14 and reads all four local MVT fixtures. The candidate was faster in 30/31 and 22/31 Berlin pairs. The size of that gain varied between runs.

## Reproduction

Build each checkout with `cargo build --locked --profile wasm -p ml2drender-wasm --target wasm32-unknown-unknown`. With the control at `../previous` and the GL JS fixtures at `e99b5ba` in the candidate checkout, run the following command twice from the candidate.

```sh
wasm=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
node docs/measurements/mvt-export.mjs "../previous/$wasm" "$wasm"
```

The native render report also matched `348c815` byte for byte. To reproduce, run `ML2D_VERIFY_REUSE=1 cargo run --release --locked -p ml2drender-cli -- render-tests` in both checkouts and compare `target/test-report/render/results.json`.
