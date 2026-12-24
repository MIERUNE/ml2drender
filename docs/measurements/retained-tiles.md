---
type: Measurement
title: "Keeping tiles across zoom changes"
status: stable
---

# Keeping tiles across zoom changes

## Paused GeoJSON tiles

GL JS regression `mapbox-gl-js#8817` pauses a GeoJSON tile manager before zooming from 0 to 2. The CLI first loads and draws the original view. It then keeps that source's tile IDs, including world copies and bucket zoom, while the camera moves. The same buckets are available to the zoomed view. Paint expressions still see the current camera zoom.

The CLI enables the core's `render-tests` feature for this operation. It adds no fields or methods to a default library build. The supported sequence starts with `pauseTiles` on a loaded GeoJSON source followed by untimed camera operations and waits. Edits and other source types remain excluded.

The reference is a solid green square. Rebuilding the tiles can also produce that image. The CLI test `paused_geojson_keeps_the_filter_zoom_but_paint_uses_the_camera` therefore applies a filter that passes only at the original tile zoom and an opacity expression that becomes opaque at the final camera zoom. The paused draw yields 4,096 green pixels. Without the pause all pixels are transparent.

On macOS arm64, Native, Native with `font-faces` and WASI SIMD all matched the reference hash `9758ed6904b12d96` with zero HyAB error. The other 1,876 rows, including 11 projected snapshots, kept their status and output hash.

## Raster zoom-out

In `mapbox-gl-js#2467` the camera zoom changes from 1 to 0. With a 256 px tile size the displayed tile zoom changes from 2 to 1. The four red child tiles fade into four white parents over 1,000 ms.

`render_frame_ms` keeps the previously visible raster IDs per layer and world copy. When a parent arrives, the renderer can keep children from one or two levels above the new tile zoom. It draws those finer quads with decreasing child weight and clips the parents underneath. The same tile selection feeds Mercator and direct projected drawing. Eviction waits for the draw to identify the tiles still in use. The fade can reverse without a jump. The static renderer and zero-duration draws skip the animation.

The official comparison is at 500 ms. Additional WASI runs used copies of the fixture and changed only the last wait. The last row sets the fade duration to zero while keeping the 500 ms wait. Each frame was a uniform, opaque 64 × 64 image.

| Wait | RGB | Pixels different from the 500 ms reference |
| --- | --- | ---: |
| 0 ms | 227, 36, 0 | 4,096 |
| 250 ms | 234, 91, 64 | 4,096 |
| 500 ms | 241, 146, 128 | 0 |
| 750 ms | 248, 200, 191 | 4,096 |
| 1,000 ms | 255, 255, 255 | 4,096 |
| Zero duration | 255, 255, 255 | 4,096 |

The reference green channel is 145. The difference of one level gives HyAB RMSE 0.003658, within the default limit of 0.005. Both new tests use the existing thresholds.

## Reproduction

Use the GL JS fixtures at `e99b5baab` with demotiles `601ae60`. Save each native run's `target/test-report/render` before the next run. The WASI report is in `target/test-report/wasm/render`.

```sh
cargo test --release --locked -p ml2drender-cli
cargo test --release --locked -p ml2drender --lib raster_zoom_out
ML2D_VERIFY_REUSE=1 cargo run --release --locked -p ml2drender-cli -- render-tests
ML2D_VERIFY_REUSE=1 cargo run --release --locked -p ml2drender-cli --features font-faces -- render-tests
cargo build --profile wasm --target wasm32-wasip1 --locked -p ml2drender-cli
node scripts/render-wasm.ts
```

Compare `results.json` by ID against `348c815` and check all earlier `hyab.json` records for equality. In `reuse.json` every entry must have a null `error`.

| Build | GL JS passes | Failures | Skipped | Identical repeat draws including 11 projected views |
| --- | ---: | ---: | ---: | ---: |
| Native | 1,456 → 1,458 | 15 | 395 → 393 | 1,484 |
| WASI SIMD | 1,456 → 1,458 | 15 | 395 → 393 | 1,484 |
| Native with `font-faces` | 1,462 → 1,464 | 13 | 391 → 389 | 1,488 |
