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
