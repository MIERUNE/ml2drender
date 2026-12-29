---
type: Measurement
title: "Timed paint replay in the GL JS render tests"
status: stable
---

# Timed paint replay in the GL JS render tests

The CLI samples one batch of literal color or translation changes on the fixture clock. It draws the original map, applies each sample with `Renderer::apply_layer_edits` and draws on the same renderer at each wait. The public renderer API and the browser Wasm package are unchanged.

The batch may follow untimed waits. Its first numeric wait must be `wait 0`. Subsequent numeric waits advance the same clock. GL JS starts with a duration of 300 ms and no delay. The style's `transition` supplies global overrides. Each property's transition then overrides those defaults. A runtime setting replaces the property's declared transition. The CLI uses GL JS's cubic easing and reads unspecified paint values from the style VM.

Expressions, repeated edits to a property, mixed operations, raster layers and concurrent symbol fades stay outside this path. They keep their original operations for the usual exclusion checks. The CLI has no wall-clock dependency.

## Measurements

Compared with `69f9c5f` on macOS arm64, GL JS `e99b5baab`, demotiles `601ae60`. Every previously rendered case retained its image hash and HyAB measurements. All 11 projected snapshots passed separately in each build.

| Build | GL JS passes | Failures | Skipped | Repeat draws checked |
| --- | ---: | ---: | ---: | ---: |
| Native | 1,450 → 1,455 | 15 | 401 → 396 | 1,481 |
| WASI SIMD | 1,450 → 1,455 | 15 | 401 → 396 | 1,481 |
| Native with `font-faces` | 1,454 → 1,459 | 15 | 397 → 392 | 1,485 |

The last column below is a negative control on WASI. Copies of the five tests apply only the target paint values followed by an untimed wait. Counts use the best upstream reference and the fixture's original pixelmatch settings.

| Fixture | Sample | Different pixels | HyAB RMSE | Final value only, different pixels |
| --- | --- | ---: | ---: | ---: |
| `background-color/transition` | 500 of 1,000 ms | 0 | 0 | 4,096 |
| `regressions/mapbox-gl-js#2762` | 150 of 300 ms | 0 | 0.000211172 | 61 |
| `regressions/mapbox-gl-js#2769` | 150 of 300 ms | 0 | 0 | 52 |
| `regressions/mapbox-gl-js#6238` | 0 ms | 0 | 0.023174344 | 0 |
| `regressions/mapbox-gl-js#6706` | 250 of 500 ms | 0 | 0 | 4,096 |

In #6238 both colors are black. A separate test uses a red fill and a blue outline to check that the unset outline follows the fill through 300 ms and switches at 301 ms. The four corner alpha differences in #6238 also occur in #5953. Both have reference hash `95f1211afc802fa6`, output hash `3256701de152b434` and identical HyAB records. The new case uses the same RMSE limit of 0.023175 and the default limit of zero pixelmatch differences. Existing limits are unchanged.

## Reproduction

With the pinned fixtures installed, run each command from the workspace root. Save `target/test-report/render` after each native run. WASI writes to `target/test-report/wasm/render`.

```sh
cargo test --release --locked -p ml2drender-cli
ML2D_VERIFY_REUSE=1 cargo run --release --locked -p ml2drender-cli -- render-tests
ML2D_VERIFY_REUSE=1 cargo run --release --locked -p ml2drender-cli --features font-faces -- render-tests
cargo build --locked -p ml2drender-cli --profile wasm --target wasm32-wasip1
node scripts/render-wasm.ts
```

Compare `results.json` and `hyab.json` per ID against the baseline. In `reuse.json`, each of the 44 paint cases must have `fresh_paint` set to true and a null `error`. This checks both repeat draws and a separate renderer compiled from the sampled style, with byte-for-byte equality before cropping.
