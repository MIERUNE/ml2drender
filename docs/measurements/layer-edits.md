# Layer edit render coverage

Compared with `main` at `28c8c53` using GL JS fixtures `e99b5ba` and
demotiles `601ae60`. The batch editor uses ml-style-vm `51da3e4`.

| Revision | GL JS passes | Known failures | Skips | Projected passes |
| --- | ---: | ---: | ---: | ---: |
| Base | 1,218 | 14 | 634 | 11 |
| Layer edits | 1,274 | 14 | 578 | 11 |

All 1,243 previously rendered cases kept the same results and image hashes.
The 56 newly enabled cases met the default quality limits. Each had a
reference with zero pixelmatch differences and HyAB RMSE at most 0.001085.
All 1,299 second renders matched the first render.

## Initial sources and hillshade

Compared with `7774d8d`, the native and WASM SIMD runners each went from
1,274 to 1,281 GL JS passes. Known failures stayed at 14 and skips fell
from 578 to 571. The 11 projected snapshots passed. On each target all
1,299 existing image hashes were unchanged and all 1,306 second renders
matched the first. Each new case had a reference with zero pixelmatch
differences and HyAB RMSE below 0.003645.

Six `runtime-styling/source-add-*` cases start with an empty map. The runner
applies the source and its layer before the first draw. Removing the operations
from copies of these fixtures made all six fail. These cases cover initial
resource loading and drawing. Live source replacement remains untested.

`hillshade-reload/adjacent-tiles` updates the zoom range on the same renderer
and waits for idle. The image checks the seam between DEM tiles. At zoom 14
the layer stays visible with either range, so the reference alone cannot
detect a missing update.

## Reproduction

Use separate checkouts with the same fixtures. In each, run

```sh
ML2D_VERIFY_REUSE=1 cargo run --locked --release -p ml2drender-cli -- render-tests
cargo build --locked -p ml2drender-cli --profile wasm --target wasm32-wasip1
node scripts/render-wasm.ts
```

Use `target/test-report/render` for native and `target/test-report/wasm/render`
for WASM SIMD. Within each target, compare `results.json` by ID, including
the hash, and check the reuse summary. For IDs that changed from skip to
pass, look up each case in `hyab.json`. Among references
with `diff == 0`, take the smallest square root of `squares / (width * height)`
using the case's reported size. Take the maximum across the new cases.

## Global state after a batch

Run the focused test in this checkout.

```sh
cargo test --locked --release -p ml2drender --lib edits::tests::edited_filters_follow_global_state_changes -- --exact
```

The test compares a reused renderer with freshly compiled styles when a
filter changes which global state key it reads. It then removes the
border's state-dependent filter and adds one to the fill in a single
batch. Only the fill should remain in the reader list. With the default
state the image stays unchanged. Setting `show` to false must change the
next frame without recompiling the entire style.

## Live paint updates

The paint replay uses [ml-style-vm #98](https://github.com/MIERUNE/ml-style-vm/pull/98)
at `f204f6b`. The runner renders the initial style, applies the operations to
the same renderer, then settles any new requests. The coverage list adds
38 cases relative to `a1509f5`. Thirty-one set a property then wait, six also
wait before changing it, and one hillshade test changes three properties
with a wait between edits.

To compare against a fresh renderer, take the IDs added to
`crates/cli/tests/render-coverage.txt` and make a separate copy of their
fixtures. In each copy apply the `setPaintProperty` operations in order to
the layer with the matching ID. Delete the property for JSON null. Leave
the expected images intact, remove the operations array and rerun the same
target. Compare `results.json` hashes by ID within each target. The live run
also checks the second draw with `ML2D_VERIFY_REUSE=1`.

Run `cargo test --locked -p ml2drender --lib paint_edits` to check mesh
reuse, changes to per-feature evaluation, global state, atomic rollback
and re-requesting discarded MVT attributes.

### Results on the pinned GL JS suite

Native and WASM SIMD each passed 1,319 of the 1,333 in-scope GL JS cases
and all 11 projection snapshots. The 14 known failures stayed within their
bounds. There were 533 skips. All 1,344 second draws matched the first, and
the coverage list contains exactly those 1,344 IDs. On native the 1,306
pre-existing hashes were unchanged relative to `a1509f5`.

All 38 added images matched a fresh render of the final style on each
target. Thirty-four met the default limits. The other four had the same
errors against GL JS on both targets. Only those new cases use the limits
below. RMSE limits are rounded up to six decimal places.

| Fixture | Pixelmatch differences | HyAB RMSE limit |
| --- | ---: | ---: |
| `fill-rounded-corner-distance/set-at-runtime` | 8 | default |
| `regressions/mapbox-gl-js#2534` | 17 | 0.009356 |
| `regressions/mapbox-gl-js#5953` | 0 | 0.023175 |
| `runtime-styling/hillshade-array-property-mismatch` | 0 | 0.013455 |

For the fresh-style check, run the entire suite or pass each fixture ID
as the CLI filter when working with a subset. An empty substring matches
all quality rules, including those for fixtures absent from a subset.
