---
type: Measurement
title: "Line drawing, 2026-12-23"
status: stable
---

# Line drawing, 2026-12-23

Compared the renderer before and after the changes in `render/line.rs`. Both builds include the earlier symbol, fill, GeoJSON and MVT changes on `348c815`. Raw and tessellated lines now share feature ranges and paint evaluation. Drawing reuses vertex buffers across a layer and builds a dash texture only when a feature needs it.

## Results

Wasm on macOS arm64 with Rust 1.100.1 and Node 26.13.0. Values are median paired changes in main-thread CPU time. Negative values mean faster draws. The first run overlapped the optional font tests. The other runs followed those tests. All RGBA checks matched.

| Case | 51 pairs | 101 pairs | 151 pairs |
|---|---:|---:|---:|
| Bright lines z14 | −1.1% | −5.0% | |
| Bright lines z15, reused buckets | −0.1% | −8.6% | |
| MVT road lengths, 12 layers | −1.7% | +7.2% | +3.7% |
| GeoJSON lines, 8 layers | +9.1% | +0.7% | +3.6% |
| Bright LAEA Europe z15 | +2.0% | +0.5% | |
| Globe world pole z−0.5 | −4.2% | −0.4% | |

No timing result met the benchmark's consistency threshold. In the focused repeat the candidate was faster in 69 of 151 pairs for each case, with an interquartile range of 35.6% and 39.6% of the median respectively. A small slowdown in these two cases remains possible. Peak Wasm memory stayed at 18.4 MiB. The module shrank from 4,497,429 to 4,494,224 bytes.

The native render reports matched byte for byte across 1,482 cases including 11 projected views. Each case was rendered twice. The 15 known failures were unchanged.

## Reproduction

Use the same source tree for both builds, with the previous version of `crates/core/src/render/line.rs` in `../previous`. Build both with `cargo build --locked --profile wasm -p ml2drender-wasm --target wasm32-unknown-unknown`. Use the GL JS fixtures at `e99b5ba` and run the benchmarks from the candidate.

```sh
cases='bright line only|MVT road lengths|GeoJSON lines, 8 layers$|bright LAEA Europe z15$|globe world pole z-0.5$'
for n in 51 101; do
  node scripts/bench.ts previous=../previous head=. --paired --thread-cpu --samples "$n" --filter "$cases"
done
node scripts/bench.ts previous=../previous head=. --paired --thread-cpu --samples 151 --filter 'MVT road lengths|GeoJSON lines, 8 layers$'
```

For the native comparison run `ML2D_VERIFY_REUSE=1 cargo run --release --locked -p ml2drender-cli -- render-tests` in each checkout and compare `target/test-report/render/results.json`.

For a historical breakdown of short spans, SIMD lane occupancy and the cost of reusing strip vertices, see the [Americana Wasm line profile](wasm-lines/README.md).
