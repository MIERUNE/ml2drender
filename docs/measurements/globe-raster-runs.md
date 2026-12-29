---
type: Measurement
title: "Sampling tiled rasters on the Globe"
status: stable
---

# Sampling tiled rasters on the Globe

The mesh renderer now tracks the first and last written column of each row in a 32-row band, including its derivative neighbors. It clears the previous spans before reusing the buffer. Gaps retain NaN coordinates so the sampler can skip them. This saves work on both native and Wasm when the globe covers only part of the view.

On Wasm SIMD, four adjacent pixels can reuse the last square tile at a single source zoom. Both horizontal pairs and all four pixels' neighbors below must bound the squared footprint to at most 2 for linear filtering or 1 for nearest filtering. Those bounds guarantee the same level-zero filter as the full calculation, which takes the smaller derivative on each axis. If any test fails the renderer resolves each pixel as usual.

## Wasm replay

Compared to `6c6f655` on macOS arm64, Rust 1.100.1 and Node 26.13.0. These results are for the GL JS `projection/globe/raster-planet` fixture. They depend on the visible area, tile coverage and selected mip levels.

| Center zoom | CSS pixels | Before (ms) | After (ms) | Paired saving | Faster frames | Saving on repeat |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 1062 × 420 | 4.846 | 4.119 | 14.71% | 80/90 | 14.69% |
| 1 | 512 × 384 | 4.372 | 3.795 | 11.72% | 79/90 | 10.87% |
| 2.87 | 1062 × 420 | 8.945 | 5.955 | 33.56% | 87/90 | 34.14% |
| 2.87 | 512 × 384 | 4.632 | 2.637 | 42.67% | 81/90 | 43.71% |

With just the four-pixel shortcut the wide view at zoom 1 took 6.18% longer in an initial run. Restricting the work to written spans improved that case in both runs. The two modules produced identical RGBA bytes on all 400 frames in each run. The browser module grew by 1,455 bytes, or 734 bytes compressed with `gzip -n -9`.

The browser SIMD comparison also matched all 1,303 standard, 800 hillshade and 876 raster images byte for byte. The full native results and HyAB reports matched, with all 1,476 repeat renders identical.

Each size uses one renderer per module at DPR 1 and bearing zero, with the fixture's center. Zoom varies by `0.105 * Math.sin(0.27 * frame)` over 100 frames. Renderer order alternates each frame. The script measures user plus system time on the rendering thread during `renderView`, excluding the byte comparison. Timings omit the first ten frames. Before and after are separate medians. Paired savings are the median of `1 - after / before` over the same 90 frame pairs.

## Reproduction

Run the build in each checkout with the same toolchain. Set `BASE` to the baseline checkout's absolute path. Run the remaining commands in the candidate checkout with the GL JS fixtures installed.

```sh
cargo build --locked --profile wasm --target wasm32-unknown-unknown -p ml2drender-wasm --no-default-features
module=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
for zoom in 1 2.87; do
  node --no-liftoff --no-wasm-lazy-compilation docs/measurements/globe-raster-runs.mjs "$BASE/$module" "$module" "$zoom"
done
node scripts/compare-wasm.ts "$BASE/$module" "$module"
cargo test --locked -p ml2drender --lib globe_
```
