---
type: Measurement
title: "Live layer, source and image render tests"
status: stable
---

# Live layer, source and image render tests

The runner draws an initial view before replaying edits. It applies each layer or source change with `Renderer::set_style` and each image change with `Renderer::add_image` or `Renderer::remove_image`. An intermediate wait loads the required resources and draws on the same renderer.

Structural replay accepts layer appends and removals, source additions and removals, and local PNG additions and removals. It checks for unsupported layers and sources at every step, even when a later operation removes them. Tests with named insertion points, live image options, timed waits, fades or mixed structural and property/state changes remain excluded.

## Coverage

Measured on macOS arm64 with GL JS fixtures `e99b5baab` and demotiles `601ae60`. The current baseline is `d137b3d` after #225, #235 and #236.

| Native release | GL JS passes | Known failures | Skips | Projected passes |
| --- | ---: | ---: | ---: | ---: |
| Baseline `a2ed69a` | 1,274 | 14 | 578 | 11 |
| [Inline style replacement](set-style.md), verified at `5b59216` | 1,348 | 14 | 504 | 11 |
| Initial source setup, idle waits and identity projection at `d137b3d` | 1,360 | 14 | 492 | 11 |
| Live layer, source and image edits | 1,382 | 14 | 470 | 11 |
| With `font-faces` | 1,386 | 14 | 466 | 11 |

Six of the original 28 cases now run in the empty-map setup path from [#225](https://github.com/MIERUNE/ml2drender/pull/225). The 22 further comparisons are required by the [coverage manifest](https://github.com/MIERUNE/ml2drender/blob/b8b9f02dd619a5f69e3ce8ae1738e495489f1db0/crates/cli/tests/render-coverage.txt).

| Group | Additional cases |
| --- | ---: |
| Layer changes | 16 |
| Source changes | 2 |
| Runtime images | 4 |

All 22 cases match at least one reference with zero pixelmatch differences. Of these, 21 meet the default quality check. The reference PNG and rendered output for `runtime-styling/layer-add-fill` are identical to those for `runtime-styling/set-style-layer-add-fill` and `fill-opacity/default` on both targets. The three cases share reference hash `95f1211afc802fa6`, output hash `3256701de152b434` and HyAB RMSE 0.02317434. The new case uses the existing 0.023175 bound. No test-specific exclusion is needed.

Native and WASI SIMD each preserved the status and hash of all 1,385 baseline renders on the same target. All 1,407 repeat renders matched on each target. The 22 additional cases also had identical hashes across targets. The native `font-faces` build preserved all 1,407 default hashes and all 1,411 repeat renders matched.

## Reproduction

Use the same fixtures in each checkout. Save the default native report before running the optional font build.

```sh
ML2D_VERIFY_REUSE=1 cargo run --release --locked -p ml2drender-cli -- render-tests
cargo build --locked -p ml2drender-cli --profile wasm --target wasm32-wasip1
node scripts/render-wasm.ts
ML2D_VERIFY_REUSE=1 cargo run --release --locked -p ml2drender-cli --features font-faces -- render-tests
```

Use `target/test-report/render` for native results and `target/test-report/wasm/render` for WASI. Compare status and hash by fixture ID in `results.json` on the same target. Check `reuse.json` for errors. In `hyab.json`, use the same reference for the mismatched pixel count (`round(diff * width * height)`) and RMSE (`sqrt(squares / (width * height))`).
