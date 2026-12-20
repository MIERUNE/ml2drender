# Projected fill pruning and edge reuse

Base `2e2efb4`, MapLibre GL JS fixtures `e99b5ba`. Native release builds.
Use independent checkouts and build each with
`cargo build --release --locked --bin ml2drender`. Run
`ML2D_VERIFY_REUSE=1 target/release/ml2drender render-tests` and save
`target/test-report/render/results.json` before running the filtered cases.

The reports matched byte for byte across 1,877 records, including 1,181
framebuffer hashes. The upstream suite had 1,140 passes, 30 known failures
and 696 skips. All 11 local projection snapshots passed. All second renders
matched the first render in each build.

For each filter below, append it to the render-tests command. Alternate
the two builds, reversing order each pair. Sum `first_us` in
`target/test-report/render/reuse.json` per run. Changes are the median of
paired ratios. The harness runs multiple cases in parallel, so these sums
measure aggregate first-render time. They do not predict frame rate.

| Filter | Pairs | Base median (ms) | Trial median (ms) | Paired change |
| --- | ---: | ---: | ---: | ---: |
| `projected/` (11) | 6 | 843.40 | 752.00 | −10.6% |
| `globe` (46) | 6 | 460.83 | 339.24 | −26.7% |
| `fill-seams/checkerboard` (1) | 18 | 8.57 | 8.79 | +0.5% |

The Globe set includes several line tests with a planet-sized fill.
Skipping unused triangle meshes for this common background accounts for
large savings in those cases. The checkerboard measurement isolates many
small polygons. The small change there is inconclusive. No WASM timing
was collected.
