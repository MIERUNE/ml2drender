---
type: Measurement
title: "Globe atmosphere at zero pitch"
status: stable
---

# Globe atmosphere at zero pitch

Styles with a globe or vertical-perspective camera can request a scattering pass with `"sky": {"atmosphere-blend": 0.8}`. The style VM evaluates the blend and light position in the current zoom and global state. After the layers are composited, the renderer applies a premultiplied screen blend. There is no scattering pass without an explicit blend, at zero blend, or inside the atmosphere. Terrain, pitched cameras, fog and other sky properties remain outside the fixture runner's scope.

In the [browser demo](https://github.com/MIERUNE/ml2drender/tree/b8b9f02dd619a5f69e3ce8ae1738e495489f1db0/examples/browser), Globe mode set `sky.atmosphere-blend` to 0.8 when the style omitted it. The demo now uses 1. Set it to 0 to disable scattering. Switching modes leaves the editor JSON intact. The [altitude fade](https://github.com/maplibre/maplibre-gl-js/blob/v6.15.0/src/geo/projection/globe_utils.ts#L530-L541) depends on the map height and center latitude. For a map centered on the equator and 512 CSS pixels tall, the blend starts to decrease near zoom 5.9 and reaches zero near zoom 9.2. The `globe` preset transitions to Web Mercator separately, between zooms 11 and 12.

The model follows the pinned GL JS [atmosphere shader](https://github.com/maplibre/maplibre-gl-js/blob/e99b5baab06c25354812490f9565ebd97b0dd8cf/src/shaders/glsl/atmosphere.fragment.glsl) and [camera and light transforms](https://github.com/maplibre/maplibre-gl-js/blob/e99b5baab06c25354812490f9565ebd97b0dd8cf/src/webgl/draw/draw_sky.ts). Each viewing ray samples five points and each point samples the path to the sun three times. On each side of the screen center the distance from the view axis is monotone along a row. A span whose endpoints both miss the atmosphere can be discarded. Interpolate over opaque ground only if the midpoint deviates from the chord by at most a quarter of an 8-bit step in every premultiplied channel. Otherwise bisect the span, down to single pixels. The initial span has at most 16 intervals. This test only measures the midpoint error. The transparent halo uses full sampling because unpremultiplication can magnify small errors there.

## GL JS fixtures

Compared with `d137b3d`, GL JS `e99b5baa`, demotiles `601ae60`. Native and SIMD WASI agree on the following counts. All 1,385 previously compared cases retained their status and hash on each target. All 1,396 repeat renders matched, including the 11 additional projected snapshots.

| GL JS suite | Pass | Known failure | Skip |
| --- | ---: | ---: | ---: |
| Base | 1,360 | 14 | 492 |
| With globe atmosphere | 1,371 | 14 | 481 |

Only three of the eleven new cases passed upstream with the scattering pass disabled. All eleven pass with it enabled on both targets. The upstream threshold is unchanged. Ten cases need individually recorded limits under the project's extra zero-pixel and 0.005 HyAB RMSE checks. The table uses the best reference for each case. The first eight rows are under `projection/globe/atmosphere/`.

| Fixture | Different pixels | HyAB RMSE |
| --- | ---: | ---: |
| atmosphere-blend/base | 18 | 0.004247 |
| atmosphere-blend/interpolate-to-0 | 0 | 0.022875 |
| atmosphere-blend/interpolate-to-0.5 | 0 | 0.015053 |
| atmosphere-blend/interpolate-to-1 | 0 | 0.001185 |
| base | 30 | 0.004812 |
| light-position-map | 9 | 0.003554 |
| ligth-position-viewport | 31 | 0.004658 |
| zoom | 0 | 0.020219 |
| sky/atmosphere-blend/default | 7 | 0.004019 |
| sky/atmosphere-blend/function | 9 | 0.005088 |
| sky/atmosphere-blend/global-state | 6 | 0.008467 |

The zoom-8 reference is closer to an unshaded image. HyAB RMSE rises from 0.000343 to 0.020219 even with dense sampling, while pixelmatch reports zero differences. At 512 CSS pixels high the camera is about 235 km above the surface. GL JS's altitude fade between 100 and 1,000 km still gives a small positive blend there. We retain that curve. For interpolate-to-0 the atmosphere is disabled and the underlying raster already has the reported color difference.

## Sampling cost

Measured on the original `5b59216` base. Apple Silicon, Rust 1.100.1, Node 26.13.0. Each value is the median of eight sums of per-case render times for the eleven cases. The order of the two implementations alternates each round. The native runner can work on four cases concurrently, so these sums do not measure wall time. Both versions draw the atmosphere. Rendering a style that previously omitted the effect has additional work.

| Target | Pass | All pixels | Adaptive spans |
| --- | --- | ---: | ---: |
| Native | First | 259.05 ms | 80.25 ms |
| Native | Reuse | 255.98 ms | 76.34 ms |
| Wasm SIMD | First | 329.10 ms | 104.97 ms |
| Wasm SIMD | Reuse | 316.09 ms | 94.74 ms |

The pixelmatch counts against the GL JS references were unchanged in all eleven cases. In the ten native diagnostic PNG pairs emitted during the experiment, the largest change from dense sampling was one step in RGB and zero in alpha.

## Reusing scattering between frames

The costliest part of a sample is integrating along the view and sun rays. Its inputs are the camera position, focal length, sun direction and pixel coordinates relative to the frame center. A pan in longitude with a viewport light can leave all of these unchanged. A map light usually rotates during the same pan.

The sparse cache stores the unscaled integral and ground intersection at sampled pixel locations. Always choose spans using the current blend and destination alpha, then composite over the current map. An opacity or blend change can request additional samples in any order. The initial implementation measured below retained up to 1 MiB of indices and 1.25 MiB of colors. The [current cache](globe-motion.md) caps their combined size at 1 MiB per sky and covers central rows on large targets. Large opaque ground views can use [RGB endpoints](globe-motion.md#reusing-opaque-ground-spans) under the same budget while the effective blend stays fixed. One-shot renderers skip both caches. Uncached rays use the same integration path. On the night side a light path can already have zero transmission in all three channels in f32. The remaining sun samples for that view point can then be skipped.

### GL JS fixtures with the cache

Measured against `6c6f655` on macOS arm64, Rust 1.100.1 and Node 26.13.0. This measurement predates the style VM update in #249. The cache now initializes in `Atmosphere::new` with the precompiled sky and light. Sum the eleven atmosphere cases per run and take the median over ten pairs, alternating execution order. Savings are the median of the within-pair percentage changes. The native runner can process four cases concurrently. These numbers include the map layers and can vary with other work on the machine.

| Target | Pass | Before (ms) | After (ms) | Saved | Faster pairs |
| --- | --- | ---: | ---: | ---: | ---: |
| Native | First | 118.85 | 114.81 | 4.1% | 6/10 |
| Native | Reuse | 112.81 | 44.43 | 59.3% | 10/10 |
| WASI SIMD | First | 400.89 | 331.42 | −5.7% | 5/10 |
| WASI SIMD | Reuse | 433.47 | 163.22 | 64.2% | 10/10 |

First draws populate the cache. WASI first draws were faster in only five pairs. The median paired change was 5.7% slower even though the two independent time medians decreased. Repeat draws were faster in every pair on both targets. With `gzip -6 -cn` the WASI CLI grew by 1,302 bytes (1,560,598 to 1,561,900).

Full runs on each target produced byte-identical `results.json` and `hyab.json` before and after the change. All 1,476 repeat renders matched, including 11 projected snapshots. The GL JS suite retained 1,450 passes, 15 known failures and 401 skips. No limits changed.

### Camera trace

Run the same [example](https://github.com/MIERUNE/ml2drender/blob/b8b9f02dd619a5f69e3ce8ae1738e495489f1db0/crates/core/examples/atmosphere_cpu.rs) in both checkouts, copying the file into the baseline first.

```sh
cargo run --locked --release -p ml2drender --example atmosphere_cpu > trace.csv
```

The trace uses a solid background at 512 × 512, zoom 1, with no network, tiles or symbols. The large case uses 1024 × 512 at zoom 4. Frame zero is the first draw. Subsequent frames move by two degrees per step in the pan cases, or alternate the global blend between 0.5 and 0.8 in the blend case. Compare the hash for every case and frame. Take the median of frames 1 through 9 in each process, then the median across processes. The clock measures thread CPU time on macOS and Linux and wall time elsewhere. View and state updates and hashing are outside `render_us`.

All 80 frame hashes matched across ten alternating pairs against `6c6f655`. The table shows milliseconds per draw on Apple Silicon. The first draw is frame zero of the fixed-view case. Savings are the median of the ten paired percentage changes. Pan times include drawing the globe at its new position.

| Native trace | Before (ms) | After (ms) | Saved |
| --- | ---: | ---: | ---: |
| No atmosphere | 0.025 | 0.026 | −4.0% |
| First draw | 7.025 | 6.017 | 15.0% |
| Fixed view | 5.975 | 0.344 | 94.3% |
| Longitude, viewport light | 6.479 | 0.897 | 86.3% |
| Longitude, map light | 6.460 | 5.904 | 9.3% |
| Latitude, viewport light | 6.774 | 6.024 | 11.7% |
| Alternating blend | 5.876 | 0.346 | 94.1% |
| Background opacity 0.75 | 13.380 | 0.683 | 94.9% |
| Large, fixed view | 19.142 | 3.253 | 82.8% |

## Browser module

On the original `5b59216` base the default `ml2drender-wasm` build grew from 4,078,171 to 4,094,124 bytes. With `gzip -6 -n` it grew from 1,467,716 to 1,473,105 bytes (+5,389, 0.37%).

```sh
cargo build --locked --profile wasm --target wasm32-unknown-unknown -p ml2drender-wasm
gzip -6 -cn target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm | wc -c
```

## Reproduction

Run each checkout with its own Cargo target directory. Save the reports after each run. Use the unfiltered commands for the full suite.

```sh
cargo build --locked --release -p ml2drender-cli
ML2D_VERIFY_REUSE=1 target/release/ml2drender render-tests
cargo build --locked --profile wasm --target wasm32-wasip1 -p ml2drender-cli
node scripts/render-wasm.ts
```

Compare `results.json` by ID and hash in `target/test-report/render` and `target/test-report/wasm/render`. For timing, add `atmosphere` after `render-tests` or `render-wasm.ts` and sum `first_us` and `reuse_us` separately in each run's `reuse.json`. For the dense control, replace the two half-row loops in `Atmosphere::draw` with the following per-pixel loop.

```rust
for (x, pixel) in row.iter_mut().enumerate().take(x1).skip(x0) {
    if let Some((rgba, _)) = sample(x) {
        screen(pixel, rgba);
    }
}
```
