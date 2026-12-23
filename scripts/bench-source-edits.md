# Wasm source initialization and edits

This probe isolates the move from validating a temporary style and reparsing its source (6076609, VM 0a9f5ff) to using the compiled source directly (2d76b79, VM 1d14d89). Both revisions already support session source edits.

## Results

Times are in microseconds on macOS arm64 with Rust 1.100.1, Wasm SIMD and Node 26.13.0. The last column counts processes in which adding a source and layer was faster with the new parser.

| Synthetic case | Init before | Init after | Add before | Add after | Faster adds |
| --- | ---: | ---: | ---: | ---: | ---: |
| One inline point | 7.63 | 7.83 | 10.92 | 10.08 | 5/7 |
| GeoJSON URL with filter and two cluster reducers | 8.96 | 9.04 | 14.87 | 10.67 | 7/7 |
| Same expressions on 64 inline points | 119.33 | 117.62 | 131.17 | 126.21 | 6/7 |
| 1,000 inline points | 1,012.21 | 982.96 | 1,110.21 | 1,127.83 | 2/7 |
| Vector URL with overrides and promoted IDs | 6.46 | 6.46 | 9.08 | 8.04 | 7/7 |

The clearest saving was 4.20 µs (28%) when adding the URL-backed GeoJSON. Inline index construction reduced the relative benefit. The 1,000-point addition took 1.6% longer in this sample. These timings exclude network requests, rendering and TypeScript snapshot comparisons.

The raw module shrank from 4,918,954 to 4,912,879 bytes. Node gzip at level 9 shrank from 1,753,907 to 1,753,192 bytes.

| Case | Live bytes at init, before → after | Extra live bytes on add, before → after |
| --- | ---: | ---: |
| One point | 5,079 → 5,079 | 4,168 → 4,168 |
| GeoJSON URL | 6,710 → 6,710 | 5,799 → 5,799 |
| Clustered points | 29,181 → 29,181 | 28,270 → 28,270 |
| 1,000 points | 222,375 → 222,375 | 221,464 → 221,464 |
| Vector URL | 5,349 → 5,797 | 4,438 → 4,886 |

The renderer now retains VM TileJSON overrides as JSON for remote resolution. The extra 448 bytes apply once to this source and depend on the override fields. Comparing the raw overrides can also cause a refetch on a full style replacement when only metadata or the JSON representation of a number changes.

## Method

Inputs are preloaded UTF-8. Init calls `renderer_new` with a full style. Add calls `renderer_apply_layer_edits` with an atomic source and layer addition on a fresh empty renderer, excluding its construction. Both include JSON parsing. The script verifies equal RGBA bytes for inline data and equal pending URLs for remote sources across both paths and both builds.

Each process alternates build order each round, discards three warmup rounds and takes the median of nine round medians. Each round samples 300 operations per build for small sources, 100 for clustered points and 10 for 1,000 points. The table uses the median of seven process results per column, reversing argument order on even runs.

A separate instrumented build reports the change in outstanding Rust allocation sizes before rendering, after warmup. It excludes the preloaded inputs. This measures retained allocations only. Peak usage, allocator overhead, Wasm memory pages and host RSS are outside its scope.

## Reproduction

Run from the repository root with the two revisions available locally and the wasm32-unknown-unknown target installed. The instrumented build uses disposable source copies.

```sh
set -eu
out=$(mktemp -d)
for rev in 6076609 2d76b79; do
  mkdir "$out/$rev"
  git archive "$rev" | tar -x -C "$out/$rev"
  cp scripts/source-heap.rs "$out/$rev/crates/wasm/src/counter.rs"
  (
    cd "$out/$rev"
    for mode in release count; do
      if [ "$mode" = count ]; then
        printf '\nmod counter;\n' >> crates/wasm/src/lib.rs
      fi
      cargo build --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm --target-dir target
      cp target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm "$mode.wasm"
    done
  )
done
for i in 1 2 3 4 5 6 7; do
  if [ "$((i % 2))" = 1 ]; then a=6076609; b=2d76b79; else a=2d76b79; b=6076609; fi
  node scripts/bench-source-edits.mjs "$out/$a/release.wasm" "$out/$b/release.wasm"
done
node scripts/bench-source-edits.mjs "$out/6076609/count.wasm" "$out/2d76b79/count.wasm"
```
