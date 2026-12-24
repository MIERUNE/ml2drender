---
type: Measurement
title: "Layer edit render coverage"
status: stable
---

# Layer edit render coverage

Compared with `main` at `28c8c53` using GL JS fixtures `e99b5ba` and demotiles `601ae60`. The batch editor uses ml-style-vm `51da3e4`.

| Revision | GL JS passes | Known failures | Skips | Projected passes |
| --- | ---: | ---: | ---: | ---: |
| Base | 1,218 | 14 | 634 | 11 |
| Layer edits | 1,274 | 14 | 578 | 11 |

All 1,243 previously rendered cases kept the same results and image hashes. The 56 newly enabled cases met the default quality limits. Each had a reference with zero pixelmatch differences and HyAB RMSE at most 0.001085. All 1,299 second renders matched the first render.

## Initial sources and hillshade

Compared with `7774d8d`, the native and WASM SIMD runners each went from 1,274 to 1,281 GL JS passes. Known failures stayed at 14 and skips fell from 578 to 571. The 11 projected snapshots passed. On each target all 1,299 existing image hashes were unchanged and all 1,306 second renders matched the first. Each new case had a reference with zero pixelmatch differences and HyAB RMSE below 0.003645.

Six `runtime-styling/source-add-*` cases start with an empty map. The runner applies the source and its layer before the first draw. Removing the operations from copies of these fixtures made all six fail. These cases cover initial resource loading and drawing. Live source replacement remains untested.

`hillshade-reload/adjacent-tiles` updates the zoom range on the same renderer and waits for idle. The image checks the seam between DEM tiles. At zoom 14 the layer stays visible with either range, so the reference alone cannot detect a missing update.

## Reproduction

Use separate checkouts with the same fixtures. In each, run

```sh
ML2D_VERIFY_REUSE=1 cargo run --locked --release -p ml2drender-cli -- render-tests
cargo build --locked -p ml2drender-cli --profile wasm --target wasm32-wasip1
node scripts/render-wasm.ts
```

Use `target/test-report/render` for native and `target/test-report/wasm/render` for WASM SIMD. Within each target, compare `results.json` by ID, including the hash, and check the reuse summary. For IDs that changed from skip to pass, look up each case in `hyab.json`. Among references with `diff == 0`, take the smallest square root of `squares / (width * height)` using the case's reported size. Take the maximum across the new cases.

## Global state after a batch

Run the focused test in this checkout.

```sh
cargo test --locked --release -p ml2drender --lib edits::tests::edited_filters_follow_global_state_changes -- --exact
```

The test compares a reused renderer with freshly compiled styles when a filter changes which global state key it reads. It then removes the border's state-dependent filter and adds one to the fill in a single batch. Only the fill should remain in the reader list. With the default state the image stays unchanged. Setting `show` to false must change the next frame without recompiling the entire style.

## Live paint updates

The paint replay uses [ml-style-vm #100](https://github.com/MIERUNE/ml-style-vm/pull/100) at `7f79e42`. The runner renders the initial style, applies the operations to the same renderer, then settles any new requests. The coverage list adds 39 cases relative to `d137b3d`. Thirty-one set a property then wait, six also wait before changing it, and one hillshade test changes three properties with a wait between edits. The last case, `satellite-v9/z0`, replaces the inline style before changing the satellite layer's raster fade duration.

With `ML2D_VERIFY_REUSE=1` the runner builds a second, independent style for sequences containing paint updates and waits, optionally following an inline `setStyle`. It applies the writes directly to a copy of the initial or replacement JSON, removes properties on null, and preserves the view options while stripping operations. Both the cold draw and the second draw on the live renderer must match the first live draw byte for byte before cropping. A stale bucket could give two identical live draws.

To reproduce the comparison, run the native and WASM commands above. In each `reuse.json` the 39 cases with `fresh_paint` set to true must have a null `error`. Image tolerances only apply to the comparison with GL JS. The later [timed paint replay](timed-paint.md) adds five more cases to this check.

Run `cargo test --locked -p ml2drender --lib paint_edits` to check mesh reuse, changes to per-feature evaluation, global state, atomic rollback and re-requesting discarded MVT attributes.

### Results on the pinned GL JS suite at `795a154`

These counts predate the 22 additional [live layer, source and image comparisons](live-layer-edits.md). The two groups of new tests have distinct IDs.

Native and WASM SIMD each passed 1,399 of the 1,413 in-scope GL JS cases and all 11 projection snapshots. The 14 known failures stayed within their bounds. There were 453 skips. All 1,424 second draws matched the first. On each target the 1,385 pre-existing hashes and all their GL JS quality measurements stayed unchanged relative to `d137b3d`.

All 39 added images matched a fresh render of the final style on each target. Thirty-five met the default limits. The other four had the same errors against GL JS on both targets. Only those new cases use the limits below. RMSE limits are rounded up to six decimal places.

| Fixture | Pixelmatch differences | HyAB RMSE limit |
| --- | ---: | ---: |
| `fill-rounded-corner-distance/set-at-runtime` | 8 | default |
| `regressions/mapbox-gl-js#2534` | 17 | 0.009356 |
| `regressions/mapbox-gl-js#5953` | 0 | 0.023175 |
| `runtime-styling/hillshade-array-property-mismatch` | 0 | 0.013455 |

Of the 39 paint cases, only the text color change in `runtime-styling/paint-property-overriden-default-to-literal` has a different output hash across targets. Both images have zero pixelmatch differences against the same reference. HyAB RMSE is 0.00052063 on native and 0.00051827 on WASM.

### Shared geometry for spatial paint

A constant fill can populate a shared bucket before a peer needs the coordinates for a `distance` expression. The regression test first renders two fills and then changes the second fill to select lime for features within 1,000 meters of the origin. At `a28f320` the center pixel was black because the first fill omitted the coordinates from the VM feature. With group-wide input tracking, the center is lime, the whole frame matches a fresh render and restoring the original color restores the first frame.

```sh
cargo test --locked -p ml2drender --lib edits::tests::a_peer_populating_the_bucket_first_keeps_geometry_for_spatial_paint -- --exact
```

With VM `7f79e42`, a paint-only edit can omit untouched peers from `LayerChanges::affected`. At `98f83b8` with only the VM pin updated, changing the first fill from red to yellow turned the second fill's center pixel from lime to black. Counting feature and geometry readers per layout group keeps the unedited layer's coordinates. The test compares the full frame with a fresh render, then splits the group, merges two readers and removes one reader.

```sh
cargo test --locked -p ml2drender --lib edits::tests::paint_edits_keep_geometry_for_an_unedited_peer -- --exact
```

## Borrowed VM inputs and batched edits

Compared renderer `60833b1` with the integration of #241 (`969450f`) and [ml-style-vm #114](https://github.com/MIERUNE/ml-style-vm/pull/114). Cargo fetched the pinned VM commit `13ff0a9` for the integration build. Both checkouts used GL JS fixtures `e99b5ba`, demotiles `601ae60` and the same real-world fixtures. The [reproduction commands](#reproduction) enable renderer reuse on both targets.

| Target | GL JS passes | Known failures | Skips | Projected passes | Unchanged hashes | Fresh paint matches |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Native | 1,450 | 15 | 401 | 11 | 1,476 | 39 |
| WASM SIMD | 1,450 | 15 | 401 | 11 | 1,476 | 39 |

Within each target, `results.json` and `hyab.json` were byte-identical between revisions. In each `reuse.json`, all 1,476 second renders matched and the 39 cases with `fresh_paint` also matched a fresh renderer. The same 15 GL JS comparisons exceeded the pixel difference threshold on both revisions. The table counts those images among the unchanged hashes.

The earlier comparison at `12c4507` with VM `90e7a58` had 1,465 unchanged images per target. #238 added 11 atmosphere cases. The renderer records whether the input declares `sky.atmosphere-blend` before passing ownership of the style to the VM. It then reuses the compiled sky and light sections.

Run the focused tests to check filter invalidation in mixed batches, constant meshes in unrelated groups, adding or removing fill rounding and atmosphere opt-in.

```sh
cargo test --locked -p ml2drender --lib edits::tests
cargo test --locked -p ml2drender --lib render::atmosphere::tests
```
