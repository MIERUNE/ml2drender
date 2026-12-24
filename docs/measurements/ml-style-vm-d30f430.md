---
type: Measurement
title: "Rendering after the ml-style-vm update"
status: stable
---

# Rendering after the ml-style-vm update

The baseline is ml2drender `a2ed69a` with ml-style-vm `51da3e4`. The candidate `21e123e` changes only the two references to ml-style-vm, pinning `d30f430`. The update includes filter batching ([#87](https://github.com/MIERUNE/ml-style-vm/pull/87)), iterative value comparison ([#90](https://github.com/MIERUNE/ml-style-vm/pull/90)) and splitting oversized zoom-specialized filter pairs ([#94](https://github.com/MIERUNE/ml-style-vm/pull/94)).

## Rendering

The native and WASM SIMD runs each kept all 1,299 image hashes and pixelmatch results unchanged against their own baseline. This includes 1,274 passing GL JS cases, the same 14 known failures within their limits, and 11 passing projected snapshots. The 1,288 GL JS HyAB records were identical before and after the update on each target. Every repeat render matched its first frame.

The two targets differ in 167 image hashes on both revisions. They agree on pixelmatch outcomes for every rendered case.

## Cache replay

Measured on an Apple M4 Pro with Rust 1.100.1 and Node 26.13.0. The table shows the median change in total frame time and the middle half of the 20 paired changes. Negative values mean less time. The control compares two runs of the candidate binary.

| Target | Baseline to candidate | Control | Candidate slower |
| --- | ---: | ---: | ---: |
| Native | −3.78% [−26.64%, +35.31%] | −2.21% [−17.77%, +11.19%] | 10 of 20 |
| WASM SIMD | +5.37% [−9.30%, +58.57%] | −8.52% [−35.51%, +88.48%] | 12 of 20 |

Other builds ran concurrently. The controls varied enough to obscure both median shifts, so this run cannot establish a speedup or slowdown. All 47 frames agreed on pending fades in every pair. Both WASM builds peaked at 32 linear memory pages. The gzip size of the WASM replay example fell from 1,388,339 to 1,386,339 bytes.

## Reproduction

Check out the two revisions separately and use the same GL JS fixtures (`e99b5baab`) and demotiles (`601ae60`). In each checkout run

```sh
ML2D_VERIFY_REUSE=1 cargo run --locked --release -p ml2drender-cli -- render-tests
cargo build --locked -p ml2drender-cli --profile wasm --target wasm32-wasip1
node scripts/render-wasm.ts
```

For each target compare the two checkouts using `target/test-report/render` or `target/test-report/wasm/render`. In `results.json` compare entries with a hash by case ID. Compare the `cases` objects in `hyab.json` and check that `reuse.json` covers the same rendered IDs and reports no errors. Ignore elapsed times in that file.

In the candidate checkout, set `BASE` to the baseline checkout and run

```sh
node --no-liftoff --no-wasm-lazy-compilation scripts/bench-cache.ts "$BASE" cache.json
```

The [cache replay](cache-replay.md) records 20 alternating baseline and candidate pairs per target plus 20 pairs using the candidate twice. Each pair compares total time across 47 frames. The scene uses small synthetic GeoJSON features and simple geometry filters. It does not isolate the oversized filter case or measure production tile throughput.
