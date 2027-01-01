---
type: Measurement
title: "Flat GL JS render tests"
status: stable
---

# Flat GL JS render tests

GL JS `e99b5baab`, compared with ml2drender `0c435cd` on 2026-12-23. All 16 new comparisons pass the original pixelmatch thresholds and allowed fractions. The fixture styles, references and limits on earlier comparisons are unchanged. The CLI checks these IDs in [render-coverage.txt](https://github.com/MIERUNE/ml2drender/blob/b8b9f02dd619a5f69e3ce8ae1738e495489f1db0/crates/cli/tests/render-coverage.txt).

| Build | Pass | Known failure | Skip | Repeat draws including 11 projected snapshots |
| --- | ---: | ---: | ---: | ---: |
| Native and WASI SIMD | 1,458 → 1,474 | 15 | 393 → 377 | 1,500 |
| Native with `font-faces` | 1,464 → 1,480 | 13 | 389 → 373 | 1,504 |

The 11 projected snapshots passed separately. For each build, all earlier comparisons retained their status, RGBA hash and per-reference HyAB measurements. The second draw on the same renderer matched the first for every case.

## What each comparison exercises

| Fixture or group | Cases | Pixelmatch differences per case | Highest HyAB RMSE, rounded up |
| --- | ---: | ---: | ---: |
| `custom-layer-js/{depth,null-island}` and `regressions/mapbox-gl-js#7708` | 3 | 0 | 0 |
| `fill-layer-blend/under-opaque-fill-antialiased` | 1 | 0 | 0 |
| `raster-layer-blend/under-opaque-fill-antialiased` | 1 | 0 | 0.000541 |
| `debug/overdraw` and `fill-layer-blend/overdraw-inspector` | 2 | 0 | 0 |
| `circle-sort-key/data-driven` | 1 | 0 | 0.000213 |
| MLT house numbers, labels and roads | 3 | 0 | 0.003869 |
| MLT buildings | 1 | 1 | 0.005049 |
| MLT land cover with and without tessellation | 2 | 8 | 0.011120 |
| MLT water | 1 | 1 | 0.004428 |
| `video/default` | 1 | 5 | 0.003660 |

The last four rows have individual [regression limits](https://github.com/MIERUNE/ml2drender/blob/b8b9f02dd619a5f69e3ce8ae1738e495489f1db0/crates/cli/tests/known-failures.json). Each caps the pixel count at the measured value and the RMSE at the upper six-decimal bound. A single additional differing pixel fails the check.

### Test host

* The [GL JS test shader](https://github.com/maplibre/maplibre-gl-js/blob/e99b5baab06c25354812490f9565ebd97b0dd8cf/test/integration/render/render.test.ts) places a red 20-device-pixel point at Null Island. A hard-edged GeoJSON polygon reproduces this draw in a flat, centered view. The host inserts it before the specified layer or at the top of the stack. This tests stacking and coverage. The renderer has no general WebGL custom layer interface.
* For static hard-edged GeoJSON fills over an opaque background the host applies four absolute translations in eighths of a physical pixel. The offsets are (1, 3), (−3, 1), (3, −1) and (−1, −3). Raster texture samples stay at pixel centers. Each channel is averaged after compositing.
* [prepare-mlt.mjs](https://github.com/MIERUNE/ml2drender/blob/b8b9f02dd619a5f69e3ce8ae1738e495489f1db0/scripts/prepare-mlt.mjs) decodes the six original MLT files with `@maplibre/mlt` and writes MVT under `fixtures/render/assets/tiles/converted/`. A missing conversion for an existing input is a test error. A round trip through `@mapbox/vector-tile` preserved layer names, extents, feature order, numeric IDs, properties and coordinates for 26,461 features in 58 layers. This tests drawing after host decoding. The core still reads MVT.
* The [tile overlay](https://github.com/maplibre/maplibre-gl-js/blob/e99b5baab06c25354812490f9565ebd97b0dd8cf/src/webgl/draw/draw_debug.ts) is limited to a single row of tiles with all label ink outside the viewport. The host projects the vertical edges of the available tiles. In the roads and water fixtures the red line matches all 256 pixels at x = 375 and x = 9 respectively. Cases requiring visible text remain excluded.
* For an untimed local video with raster fading disabled the CLI reads the VP8 keyframe at timestamp zero from the WebM file. It wraps the compressed bytes in a WebP container for the existing image decoder. This exercises the image quad and raster sampling for one frame. Playback is outside scope.

### Overdraw inspector

Only the CLI enables the core's `render-tests` support in these runs. The inspector counts fragments from tessellated solid lines and hard fill triangles above a background. Each adds 32 intensity levels with saturation, even at transparent line edges. It bypasses offscreen blending, the thin-line path and polygon scan conversion. The ordinary renderer keeps its existing paths.

On the road scene, counting at full precision left 539 differing pixels. Snapping vertices to 1/16 px reduced that to 22, all near viewport edges. Clipping against the viewport **before** snapping preserved the slopes of edges that cross it and brought the difference to zero. This experiment does not establish that snapping would improve ordinary rendering.

## Host behavior outside the comparison

At the time of this measurement, 363 of the 373 skips with `font-faces` had a 3D-related first exclusion reason. These ten accounted for the rest. Native CI now runs the five local font cases with [pinned fallback fonts](render-quality.md#local-ideographs). Browser-specific font selection remains outside the comparison.

| Required host behavior | Cases | Fixture group |
| --- | ---: | --- |
| Indexed WebGL uniform buffer state across a custom draw | 1 | `custom-layer-js/uniform-buffer-bindings` |
| Canvas text, stroke and shadow for tile IDs and byte counts | 4 | `debug/{raster,tile,tile-raster}`, `raster-masking/overlapping-zoom` |
| Browser font selection and rasterization through `localIdeographFontFamily` | 5 | `text-local-glyphs/{cjk,missing,no-glyphs}`, `text-local-ideographs/{cjk-symbols,font-fallback}` |

The boundary applies to the specific expectation. Font fallback, glyph placement and raster coverage across zoom changes remain in scope with controlled inputs. Existing comparisons for visible tile edges, host-supplied glyphs and the NullIsland draw remain mandatory. A pixel mismatch on a supported scene stays a failure even when WebGL backends disagree.

## Reproduce

Use the pinned Node and Rust versions. With dependencies and GL JS fixtures installed, run the following from the repository root. The CLI rewrites its report on each invocation, so save each report separately.

```sh
node scripts/prepare-mlt.mjs
out=$(mktemp -d)
export ML2D_VERIFY_REUSE=1
cargo run --release --locked -p ml2drender-cli -- render-tests
cp -R target/test-report/render "$out/native"
cargo run --release --locked -p ml2drender-cli --features font-faces -- render-tests
cp -R target/test-report/render "$out/fonts"
pnpm test:render:wasm
cp -R target/test-report/wasm/render "$out/wasi"
```

Compare `results.json`, `hyab.json` and `reuse.json` against the same build of the base revision. The base uses the original fixtures directly and does not require the conversion script.

## Recheck after rebasing onto 65b6e20

The original table predates the local font improvements in #304. To repeat the focused check after rebasing, prepare the fixtures as above and run each new ID on the native build with declared fonts enabled.

```sh
git diff 65b6e20 HEAD -- crates/cli/tests/render-coverage.txt |
    sed -n 's/^+\([^+].*\)$/\1/p' |
    while IFS= read -r id; do
        ML2D_VERIFY_REUSE=1 cargo run --locked -p ml2drender-cli --features font-faces -- render-tests "$id" || exit 1
    done
```

All 16 flat cases and both [retained tile cases](retained-tiles.md) passed their reference comparisons and repeat draws. The earlier full comparison used the local retained-tile commit `0c435cd`. Its rebased equivalent in this series is `d37db6f`.
