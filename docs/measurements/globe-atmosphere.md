# Globe atmosphere at zero pitch

Styles with a globe or vertical-perspective camera can request a scattering
pass with `"sky": {"atmosphere-blend": 0.8}`. The style VM evaluates the
blend and light position in the current zoom and global state. After the
layers are composited, the renderer applies a premultiplied screen blend.
There is no scattering pass without an explicit blend, at zero blend, or
inside the atmosphere. Terrain, pitched cameras, fog and other sky
properties remain outside the fixture runner's scope.

The model follows the pinned GL JS
[atmosphere shader](https://github.com/maplibre/maplibre-gl-js/blob/e99b5baab06c25354812490f9565ebd97b0dd8cf/src/shaders/glsl/atmosphere.fragment.glsl)
and [camera and light transforms](https://github.com/maplibre/maplibre-gl-js/blob/e99b5baab06c25354812490f9565ebd97b0dd8cf/src/webgl/draw/draw_sky.ts).
Each viewing ray samples five points and each point samples the path to the
sun three times. On each side of the screen center the distance from the
view axis is monotone along a row. A span whose endpoints both miss the
atmosphere can be discarded. Interpolate over opaque ground only if the
midpoint deviates from the chord by at most a quarter of an 8-bit step in
every premultiplied channel. Otherwise bisect the span, down to single
pixels. The initial span has at most 16 intervals. This test only measures the midpoint error.
The transparent halo uses full
sampling because unpremultiplication can magnify small errors there.

## GL JS fixtures

Compared with `d137b3d`, GL JS `e99b5baa`, demotiles `601ae60`. Native
and SIMD WASI agree on the following counts. All 1,385 previously compared
cases retained their status and hash on each target. All 1,396 repeat
renders matched, including the 11 additional projected snapshots.

| GL JS suite | Pass | Known failure | Skip |
| --- | ---: | ---: | ---: |
| Base | 1,360 | 14 | 492 |
| With globe atmosphere | 1,371 | 14 | 481 |

Only three of the eleven new cases passed upstream with the scattering
pass disabled. All eleven pass with it enabled on both targets. The
upstream threshold is unchanged. Ten cases need individually recorded
limits under the project's extra zero-pixel and 0.005 HyAB RMSE checks.
The table uses the best reference for each case. The first eight rows
are under `projection/globe/atmosphere/`.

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

The zoom-8 reference is closer to an unshaded image. HyAB RMSE rises from
0.000343 to 0.020219 even with dense sampling, while pixelmatch reports
zero differences. At 512 CSS pixels high the camera is about 235 km above
the surface. GL JS's altitude fade between 100 and 1,000 km still gives
a small positive blend there. We retain that curve. For interpolate-to-0
the atmosphere is disabled and the underlying raster already has the
reported color difference.

## Sampling cost

Measured on the original `5b59216` base. Apple Silicon, Rust 1.100.1, Node 26.13.0. Each value is the median of eight
sums of per-case render times for the eleven cases. The order of the two
implementations alternates each round. The native runner can work on four
cases concurrently, so these sums do not measure wall time. Both versions
draw the atmosphere. Rendering a style that previously omitted the effect
has additional work.

| Target | Pass | All pixels | Adaptive spans |
| --- | --- | ---: | ---: |
| Native | First | 259.05 ms | 80.25 ms |
| Native | Reuse | 255.98 ms | 76.34 ms |
| Wasm SIMD | First | 329.10 ms | 104.97 ms |
| Wasm SIMD | Reuse | 316.09 ms | 94.74 ms |

The pixelmatch counts against the GL JS references were unchanged in all
eleven cases. In the ten native diagnostic PNG pairs emitted during the
experiment, the largest change from dense sampling was one step in RGB
and zero in alpha.

## Browser module

On the original `5b59216` base the default `ml2drender-wasm` build grew from 4,078,171 to 4,094,124 bytes.
With `gzip -6 -n` it grew from 1,467,716 to 1,473,105 bytes (+5,389, 0.37%).

```sh
cargo build --locked --profile wasm --target wasm32-unknown-unknown -p ml2drender-wasm
gzip -6 -cn target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm | wc -c
```

## Reproduction

Run each checkout with its own Cargo target directory. Save the reports
after each run. Use the unfiltered commands for the full suite.

```sh
cargo build --locked --release -p ml2drender-cli
ML2D_VERIFY_REUSE=1 target/release/ml2drender render-tests
cargo build --locked --profile wasm --target wasm32-wasip1 -p ml2drender-cli
node scripts/render-wasm.ts
```

Compare `results.json` by ID and hash in `target/test-report/render` and
`target/test-report/wasm/render`. For timing, add `atmosphere` after
`render-tests` or `render-wasm.ts` and sum `first_us` and `reuse_us`
separately in each run's `reuse.json`. For the dense control, replace the
two half-row loops in `Atmosphere::draw` with the following per-pixel loop.

```rust
for (x, pixel) in row.iter_mut().enumerate().take(x1).skip(x0) {
    if let Some((rgba, _)) = sample(x) {
        screen(pixel, rgba);
    }
}
```
