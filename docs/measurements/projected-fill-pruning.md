---
type: Measurement
title: "Projected fill pruning and edge reuse"
status: stable
---

# Projected fill pruning and edge reuse

Base `2e2efb4`, MapLibre GL JS fixtures `e99b5ba`. Native release builds. Use independent checkouts and build each with `cargo build --release --locked --bin ml2drender`. Run `ML2D_VERIFY_REUSE=1 target/release/ml2drender render-tests` and save `target/test-report/render/results.json` before running the filtered cases.

The reports matched byte for byte across 1,877 records, including 1,181 framebuffer hashes. The upstream suite had 1,140 passes, 30 known failures and 696 skips. All 11 local projection snapshots passed. All second renders matched the first render in each build.

For each filter below, append it to the render-tests command. Alternate the two builds, reversing order each pair. Sum `first_us` in `target/test-report/render/reuse.json` per run. Changes are the median of paired ratios. The harness runs multiple cases in parallel, so these sums measure aggregate first-render time. They do not predict frame rate.

| Filter | Pairs | Base median (ms) | Trial median (ms) | Paired change |
| --- | ---: | ---: | ---: | ---: |
| `projected/` (11) | 6 | 843.40 | 752.00 | −10.6% |
| `globe` (46) | 6 | 460.83 | 339.24 | −26.7% |
| `fill-seams/checkerboard` (1) | 18 | 8.57 | 8.79 | +0.5% |

The Globe set includes several line tests with a planet-sized fill. Skipping unused triangle meshes for this common background accounts for large savings in those cases. The checkerboard measurement isolates many small polygons. The small change there is inconclusive. No WASM timing was collected.

## Fill projections and tile masks, 2026-12-23

Compared with `348c815` on macOS arm64 using Rust 1.100.1, Node 26.13.0 and GL JS fixtures `e99b5ba`. The candidate includes the [label preparation changes](symbol-layout-inputs.md) as well as the shared fill projection, borrowed ring coordinates and tile mask changes.

The native reports matched byte for byte, including all 1,482 image hashes. Rendering each case twice also matched. All 11 Wasm cases returned identical RGBA. Paired median CPU time changes ranged from −4.7% for repeated Bright fills to +4.4% for translucent globe fills. No case met the benchmark's 80% consistency threshold. Peak Wasm memory went from 13.0 to 12.9 MiB.

Build each checkout with `pnpm build:wasm` and run the native command below in each. Compare `target/test-report/render/results.json` between checkouts. Run the paired benchmark from the candidate with the baseline at `../base`.

```sh
ML2D_VERIFY_REUSE=1 cargo run --locked --release -p ml2drender-cli -- render-tests
node scripts/bench.ts base=../base head=. --paired --thread-cpu --samples 51 --filter 'bright z14$|bright fill only|LAEA Europe|globe translucent fills|hillshade \+ color-relief$|raster tile|bright tile 15'
```
