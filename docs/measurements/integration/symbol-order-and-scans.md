---
type: Measurement
title: Symbol order, feature state and layout scans in ml2drender
status: stable
---

# Symbol order, feature state and layout scans in ml2drender

On 2026-12-23, compare local ml2drender revisions `72adb21` and `2aacd1c` on macOS arm64 with Rust 1.100.1. Both pin ml-style-vm `92af9b2`. The intermediate renderer revision `0a14182` shares one viewport order per bucket and bearing, streams symbol indices and binds the feature-state map once per paint scan. The final revision also groups dynamic label properties and pairs dynamic icon images with active sort keys.

## Results

Each entry is the median of the paired changes in elapsed time, computed as 100 × (candidate / baseline − 1). Negative values indicate faster rendering. We alternated execution order for eight pairs with the native profile and six with release. These builds run on the same CPU. The native profile uses LTO. The results cover synthetic inputs and exclude browser and Wasm runtime costs.

| Workload | Native | Release |
| --- | ---: | ---: |
| Fixed icons, cached | −8.27% | −14.58% |
| Template icons, cached | −8.83% | −14.75% |
| Expression icons, cached | −9.26% | −14.45% |
| Sort key, cached | −0.41% | −7.08% |
| Fixed icons, rebuild | +0.65% | −4.22% |
| Template icons, rebuild | 0.00% | −3.10% |
| Expression icons, rebuild | +0.46% | −3.52% |
| Sort key, rebuild | −3.25% | −5.32% |
| POI rebuild | −0.74% | −2.29% |
| Road labels, cached | −3.45% | 0.00% |
| Rotate between 0 and 37 degrees | −1.77% | −5.55% |
| Toggle hover on one point | −0.76% | −4.64% |
| Ranked POI rebuild | −1.23% | −1.29% |
| Dynamic text, font and transform | −4.84% | −6.86% |

The three cached icon cases without a sort key improved in all eight native pairs. Treat the small changes cautiously. The road label median moved from 29 to 28 microseconds, a single reporting increment. Retaining the latest order costs one usize per sorted instance plus container overhead. Peak memory was not measured.

## Reproduction

Use the local ml2drender branch `perf/symbol-order-and-scans`. In a separate checkout of `72adb21`, copy `crates/core/examples/symbol_updates.rs` from `2aacd1c` before building. The other example already exists in both revisions. Run these commands in each checkout.

```sh
cargo build --locked --profile native -p ml2drender --example symbol_icons --example symbol_updates
cargo build --locked --release -p ml2drender --example symbol_icons --example symbol_updates
target/native/examples/symbol_icons
target/native/examples/symbol_updates
target/release/examples/symbol_icons
target/release/examples/symbol_updates
```

Pair runs by profile, example and case. Check the printed RGBA hashes before comparing the reported microseconds. All corresponding hashes matched. Each binary also checks each rendered frame against its own reference pixels. The icon example renders 4,096 points 31 times per case and clears tiles outside the timed section for rebuilds. The update example uses 1,024 POIs or 128 road features and times 32 frames including updates and any tile clearing. The hover and rotation cases alternate between two distinct reference frames. The synthetic glyphs have identical shapes, so a separate unit test checks the selected font, text, icon hash and rank against expected values.

## Wasm benchmark variability

The first Wasm benchmark on [ml2drender PR 326](https://github.com/MIERUNE/ml2drender/pull/326) reported a 15.4% increase for `Tokyo 512 Japanese labels (reuse)` against the PR base `cdb97b0`. Three local comparisons of 60 pairs each on macOS arm64 with Node 24.22.1 gave median paired changes of −1.6%, −3.6% and −0.8%. First-render RGBA matched and peak Wasm memory for the filtered cases was 5.7 MiB for both revisions. These runs did not reproduce the slowdown. They do not establish a speedup on the CI runner.

Build `cdb97b0` in `../base` and `2aacd1c` in the current checkout with `cargo build --locked --profile wasm --target wasm32-unknown-unknown -p ml2drender-wasm` in each. With the Tokyo fixtures, all 58 requested NotoCJK ranges and JavaScript dependencies available, repeat this command in the PR checkout. Both variants use the same JavaScript bindings.

```sh
node scripts/bench.ts base=.:../base/target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm pr=. --filter 'Tokyo 512 Japanese labels' --paired --thread-cpu --samples 60
```

On the [second CI run](https://github.com/MIERUNE/ml2drender/actions/runs/51269552144/job/158373848995), the Japanese label reuse case measured 0.0% change. The `bright tile 15/17605/10749, margin 64` case went from 0.0% in the [first run](https://github.com/MIERUNE/ml2drender/actions/runs/51269552144/job/158370805908) to +11.0% in the second. Both threshold crossings had fewer than 80% of pairs agreeing on a slowdown of at least 1%.

Revision `d8e33dd` changes only the workflow. For inconclusive single-view regressions over 10%, CI now adds 45 pairs to the first 15 and applies the same threshold to all 60. To reproduce the full local comparison, replace the filter and `--samples 60` above with `--retry-samples 45`. All 46 first-render RGBA comparisons matched, and both peak Wasm memory readings were 18.4 MiB.

The [CI run on d8e33dd](https://github.com/MIERUNE/ml2drender/actions/runs/51271478507/job/158377077078) passed. The two previously failing cases each measured 0.0% over 15 pairs. The cold Japanese label case triggered the extra 45 pairs and finished at 0.0% over 60 pairs. Percentages refer to median paired changes, which can differ from the ratio of the two separate time medians.
