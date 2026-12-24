---
type: Measurement
title: "Flat camera roll and PNG-backed Canvas fixtures"
status: stable
---

# Flat camera roll and PNG-backed Canvas fixtures

The reference is ml2drender `d137b3d` with GL JS `e99b5baa` and demotiles `601ae60`. These are two reductions in the fixture runner. Production camera and source APIs are unchanged.

- The [Mercator view matrix](https://github.com/maplibre/maplibre-gl-js/blob/e99b5baab06c25354812490f9565ebd97b0dd8cf/src/camera/mercator_camera_math.ts) applies roll and bearing around the same axis at zero pitch. Use their sum only for static views whose layers do not read the original bearing.
- The [GL JS harness](https://github.com/maplibre/maplibre-gl-js/blob/e99b5baab06c25354812490f9565ebd97b0dd8cf/test/integration/render/render.test.ts) draws the fixture PNG into a canvas at its natural size. Use the existing image quad with the same coordinates and raster paint. Nonlocal URLs and mismatched IDs stay out of scope. A later change covers a single update as described below.

| GL JS suite | Pass | Known failure | Skip |
| --- | ---: | ---: | ---: |
| Base, native and Wasm SIMD | 1,360 | 14 | 492 |
| Static fixtures, native and Wasm SIMD | 1,373 | 14 | 479 |
| Static fixtures with `font-faces`, native | 1,377 | 14 | 475 |

All 11 additional projection snapshots passed. On each target all 1,385 previous comparisons kept their status and image hash. All 1,398 repeat renders matched. The native font build preserved those hashes and passed four further cases.

The ten roll cases and two Canvas cases produced zero pixelmatch differences. All thirteen meet the upstream thresholds.

`canvas/default` and `image/default` share the same expected PNG (`55e67b24db77e421`) and the same rendered image on each target (`71051fbcf805b09e` native, `b9ceee812d699d54` Wasm). Both differ from the reference by three pixels with HyAB RMSE 0.0313893. The new case uses the same three-pixel and 0.03139 limits. Existing limits are unchanged.

## Pausing a PNG-backed canvas

The CLI recognizes an untimed wait followed by one `updateFakeCanvas` on a matching local canvas with `animate: false` and raster fading disabled. The canvas must belong to a single source. GL JS draws a PNG while playing, pauses and draws another PNG while paused. [`CanvasSource.pause`](https://github.com/maplibre/maplibre-gl-js/blob/e99b5baab06c25354812490f9565ebd97b0dd8cf/src/source/canvas_source.ts) uploads the playing frame. The next draw updates that texture only if the second PNG resized the canvas. The CLI reads both PNG dimensions, draws the initial image and replaces the image URL via the existing inline style replay on the same renderer. This is a fixture adapter for local files.

For `canvas/update`, both PNGs are 960 × 540. The playing frame matches the GL JS reference exactly. Keeping the initial image or displaying the post-pause frame instead changes 2,312 of the 4,096 pixels on WASI. The fixture uses the default quality limits. The test `canvas_pause_keeps_the_playing_frame_unless_the_canvas_resizes` covers both size branches and invalid paths.

After the [five timed paint cases](timed-paint.md), this case brings native and WASI SIMD from 1,455 to 1,456 passes. Native with `font-faces` goes from 1,459 to 1,460. All retain the same 15 failures and 11 passing projection snapshots.

## Reproduction

Use the same fixtures in separate checkouts with independent target directories. Save the report for each run before reusing the directory.

```sh
ML2D_VERIFY_REUSE=1 cargo run --locked --release -p ml2drender-cli -- render-tests
cargo build --locked -p ml2drender-cli --profile wasm --target wasm32-wasip1
node scripts/render-wasm.ts
ML2D_VERIFY_REUSE=1 cargo run --locked --release -p ml2drender-cli --features font-faces -- render-tests
```

Compare `results.json` by ID in `target/test-report/render` and `target/test-report/wasm/render` with the base on each target. Check `reuse.json` for errors and `hyab.json` for per-reference pixelmatch fractions and the sum of squared HyAB distances.
