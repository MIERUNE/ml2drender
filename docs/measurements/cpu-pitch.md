---
type: Report
title: Pitched CPU snapshots
---

# Pitched CPU snapshots

The [offline example](../../crates/core/examples/cpu_pitch.rs) draws 132 GeoJSON buildings at 640 × 420, zoom 16.7 and bearing 23°. Run it from the workspace root.

```sh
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
