---
type: Report
title: Pitched CPU snapshots
---

# Pitched CPU snapshots

The [offline example](../../crates/core/examples/cpu_pitch.rs) draws 132 GeoJSON buildings at 640 × 420, zoom 16.7 and bearing 23°. Run it from the workspace root.

```sh
cargo run --release -p ml2drender --example cpu_pitch -- 0 --bench
cargo run --release -p ml2drender --example cpu_pitch -- 50 --bench
cargo run --release -p ml2drender --example cpu_pitch -- 60 --bench
```

## Render time

I compared the same benchmark on the Rust core at `4fc29214` and after sharing the roof profiles, sampling four ground pixels at a time and trimming the shadow field. Each measurement uses one warm-up and the median of 21 calls to `render()` on the same renderer. The table reports the median of four runs, alternating which build ran first. Times are thread CPU milliseconds on macOS arm64. They exclude renderer construction, resource delivery and PNG encoding. The example uses elapsed time on platforms other than macOS and Linux.

| Scene | 50° before | 50° after | 60° before | 60° after |
|---|---:|---:|---:|---:|
| Background and lot outlines | 2.93 | 1.66 | 3.31 | 2.03 |
| Add buildings | 5.07 | 3.63 | 5.35 | 4.28 |
| Add shadows and ground AO | 18.88 | 14.88 | 27.13 | 16.10 |
| Switch to gambrel, half-hipped and mansard roofs | 21.32 | 17.91 | 28.75 | 20.57 |

Each row includes all preceding layers. The first three scenes had identical RGBA checksums across builds at both angles. In the last scene, the earlier renderer approximated those roofs with simpler shapes, so the pictures differ. Every timed frame matched the warm-up byte for byte. To reproduce the baseline, use the current example and its `support/time.rs` with the core from the earlier revision.

## What changes with pitch

The ground compositor keeps the sample coordinates in double precision. With SIMD it interpolates and composites four pixels per group, skipping interpolation over opaque uniform samples. Scalar sampling handles the tail. The renderer releases the ground image before building the shadow field.

For each visible pixel, the ground position below a wall or roof lies between the camera's vertical projection and the viewing ray's ground intercept. These positions fit inside a polygon with at most five vertices. The shadow field uses that polygon to select receiving rows. Casters outside it still contribute. A single snapshot also skips rows beyond the reach of shadows and ground AO. These savings grow as the far edge moves away, though the ground image still covers a rectangle.

This measures the combined changes on one small street grid. Browser, WebGPU and Wasm timings are outside this comparison.

## Shared roof geometry

A second comparison uses `e41b054b` as the baseline and the same example with [shared roof geometry](../issues/webgpu-2d-sharing.md). The times below are medians of eight alternating runs per build after compilation, in thread CPU milliseconds on macOS arm64. Each run still takes the median of 21 frames.

| Scene | 50° before | 50° shared | 60° before | 60° shared |
|---|---:|---:|---:|---:|
| Background and lot outlines | 1.79 | 1.72 | 2.19 | 2.05 |
| Add buildings | 3.83 | 3.64 | 4.44 | 4.07 |
| Add shadows and ground AO | 14.52 | 14.37 | 17.56 | 16.88 |
| Switch to gambrel, half-hipped and mansard roofs | 17.53 | 17.06 | 19.92 | 19.47 |

The ground checksums match. The example leaves roof height unset, so the new default of 25% of the shorter span (previously 35% on CPU) changes all three scenes with buildings. Even the unchanged ground varied by 4–6% between builds. These results show no obvious slowdown on this grid. They do not isolate the cost of the geometry change or measure curved roofs.

## Per-feature opacity and flat roofs

At pitch zero the example also runs `tile-opacity` in orthographic tile mode. It uses flat roofs with shadows and ground AO. Buildings below 24 metres have opacity 0.2 and the others have opacity 0.8. With per-feature evaluation in both builds, extending the four-pixel blend to fully covered translucent roofs reduced median render time from 2.674 ms to 2.296 ms (14.1%) across 16 alternating runs per build. The RGBA checksum stayed `5b3d8d4903279896`. To reproduce the scalar comparison, restrict the four-pixel flat-roof branch in `composite_rows` to paints with opacity 1.

The existing opaque scenes at pitches 50 and 60 degrees use `cb4c3d66` as the baseline for the whole change. All eight RGBA checksums matched. With 12 runs per build and angle, the shadow scene went from 14.135 to 14.328 ms at 50 degrees and from 15.559 to 15.779 ms at 60 degrees. Results varied between batches. At 50 degrees the first four runs showed a 14.2% increase and the next eight a 5.5% decrease. These timings use the same 21-frame method on macOS arm64 and do not establish a speedup for pitched views.

## Translucent shadow casters

The `tile-opacity` scene also measures the cost of weighting shadows by caster opacity. At `df450726` both groups cast full-strength shadows. The new image has checksum `5446012d94fb0a3e` because the two groups block 20% and 80% of the light that an opaque building would block.

In an intermediate comparison, tracing the weighted height intervals individually took 12.650 ms per frame. Tracking two heights together with SIMD took 3.780 ms and produced the same checksum. The old full-strength shadows took 3.072 ms in that run. Each result is the median of six runs of 21 frames on macOS arm64, alternating the order of the three builds. The SIMD optimization applies to two distinct opacities on grounded buildings with a shared ray step. More opacity values or raised structures use the general interval calculation.

The final comparison against `df450726` used two batches with alternating build order. The table reports median thread CPU milliseconds across both batches. Each run takes the median of 21 frames after a warm-up.

| Scene | Runs per build | Before | With weighted shadows |
|---|---:|---:|---:|
| Orthographic tile with two opacities | 12 | 3.448 | 4.319 |
| Opaque buildings, shadows and ground AO at 0 degrees | 12 | 5.340 | 6.109 |
| Same at 50 degrees | 8 | 17.850 | 20.785 |
| Same at 60 degrees | 8 | 20.988 | 22.987 |

All twelve opaque scene checksums matched. Timings varied between batches, even for the unchanged ground. The opaque shadow scenes were slower in both batches. The two-height SIMD sweep reduces the cost of the new tile calculation, but these measurements show a remaining performance regression against the original renderer.

## Reducing the cost of opaque shadows

The CPU renderer reuses the sunlit and fully shaded colors of each planar roof facet. For grounded buildings of uniform opacity it compares the highest and lowest of four packed shadow samples with the receiver before computing interpolation weights. The ground pass checks 16 cells at a time for building edges and averages open neighbors only at those edges. With ground AO alone, it skips storing the two 16-bit height arrays used for roof and wall shadows.

This comparison uses the same 132 buildings and the release example above on macOS arm64. Each angle uses all six orders of three builds, with one warm-up and 21 timed frames per run. Times are medians of the six run medians in thread CPU milliseconds. Pitched snapshots still rebuild the shadow field on every frame.

| Scene | Pitch | Before weighting (`df450726`) | Weighted (`cf5e87ca`) | Optimized | Change from weighted |
|---|---:|---:|---:|---:|---:|
| `shadows` | 0° | 6.198 | 7.181 | 4.684 | -34.8% |
| `shadows` | 50° | 20.830 | 22.162 | 19.435 | -12.3% |
| `shadows` | 60° | 23.974 | 25.455 | 22.627 | -11.1% |
| `profiles` | 0° | 7.990 | 8.742 | 5.674 | -35.1% |
| `profiles` | 50° | 23.792 | 25.410 | 22.835 | -10.1% |
| `profiles` | 60° | 26.516 | 29.464 | 25.816 | -12.4% |
| `buildings` | 0° | 2.506 | 1.918 | 1.653 | -13.8% |
| `buildings` | 50° | 6.123 | 6.029 | 5.536 | -8.2% |
| `buildings` | 60° | 7.556 | 7.487 | 6.619 | -11.6% |
| `ground` | 0° | 0.560 | 0.339 | 0.333 | -1.8% |
| `ground` | 50° | 2.320 | 2.294 | 2.463 | +7.4% |
| `ground` | 60° | 2.893 | 2.977 | 2.875 | -3.4% |
| `tile-opacity` | 0° | 4.357 | 5.121 | 4.949 | -3.4% |

For both shadow scenes (`shadows` and `profiles`), the optimized renderer beat `cf5e87ca` in all six runs at every angle. The unchanged ground pass varied by up to 7.4% between those two builds. The orthographic `tile-opacity` scene uses a separate rendering path. It still took 13.6% longer than the version that gave translucent buildings full-strength shadows.

All 13 RGBA checksums matched `cf5e87ca`, including `5446012d94fb0a3e` for `tile-opacity`. The example's PNG output also matched byte for byte at 0°, 1°, 15°, 30°, 37.5°, 45°, 50°, 55° and 60°.

## Rasterizing flat roofs with two opacities

The orthographic `tile-opacity` scene now uses the four-pixel flat-roof pass to record both the visible roof and the highest caster in the more opaque group. A shorter building can cast a darker shadow even where a taller roof hides it. The SIMD maximum used for ground AO also updates the second height buffer. Partial groups and the padding outside the material window keep the per-pixel calculation.

I ran the zero-pitch example on macOS arm64 in all six orders of the three builds, twice per order. These are median thread CPU times over 12 runs per build, each with one warm-up and 21 timed frames.

| Build | Median (ms) | Range of run medians (ms) | RGBA checksum |
|---|---:|---:|---|
| Full-strength shadows (`df450726`) | 3.594 | 3.144–4.476 | `5b3d8d4903279896` |
| Weighted shadows, scalar roof centers (`d0da82dd`) | 4.756 | 3.750–5.200 | `5446012d94fb0a3e` |
| Weighted shadows, SIMD roof centers | 3.850 | 3.409–4.539 | `5446012d94fb0a3e` |

The SIMD version took 19.0% less time than `d0da82dd` and was faster in all 12 comparisons. It still took 7.1% longer than the version that gave all buildings full-strength shadows. The other four zero-pitch scenes kept their checksums. This optimization applies when grounded buildings have two opacities, flat roofs and a shared ray step.
