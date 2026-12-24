---
type: Measurement
title: "Inline style replacement"
status: stable
---

# Inline style replacement

Compared with `a2ed69a` using GL JS fixtures `e99b5baab` and demotiles `601ae60`. The runner draws the initial view on one renderer, replaces the style and draws the final view. It accepts inline `setStyle` without options in tests with untimed waits and zero fade duration.

| Native build | GL JS passes | Known failures | Skips | Projected passes |
| --- | ---: | ---: | ---: | ---: |
| Base | 1,274 | 14 | 578 | 11 |
| Inline style replacement | 1,348 | 14 | 504 | 11 |
| With `font-faces` | 1,352 | 14 | 500 | 11 |

All 1,299 previously rendered cases retained their status and image hash. Each of the 74 newly rendered cases passed with zero pixelmatch differences against at least one reference. All 1,373 repeat renders matched.

Of the new cases, 73 met the default quality limits. `runtime-styling/set-style-layer-add-fill` produced the same pixels as `fill-opacity/default` (image hash `3256701de152b434`, reference `95f1211afc802fa6`). It uses the same HyAB RMSE limit of 0.023175. Both measured 0.02317434.

The native `font-faces` run preserved all 1,373 default image hashes and passed four additional cases. All 1,377 repeat renders matched.

## Reproduction

Use separate checkouts and the same fixtures. Run the native suite in each.

```sh
ML2D_VERIFY_REUSE=1 cargo run --locked --release -p ml2drender-cli -- render-tests
```

Compare entries with a hash by ID in `target/test-report/render/results.json`. Check `reuse.json` for errors. For each new case, select the reference with the lowest `diff` in `hyab.json` and compute `sqrt(squares / (width * height))` from its reported size.

Run these additional checks in the candidate checkout. Save the native report first because the font build writes to the same directory.

```sh
cargo build --locked -p ml2drender-cli --profile wasm --target wasm32-wasip1
node scripts/render-wasm.ts
ML2D_VERIFY_REUSE=1 cargo run --locked --release -p ml2drender-cli --features font-faces -- render-tests
```
