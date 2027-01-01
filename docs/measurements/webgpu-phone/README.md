---
type: Measurement
title: WebGPU and GL JS zoom response with a simulated phone
status: stable
---

# WebGPU and GL JS zoom response with a simulated phone

Keep the demo's current camera scheduling for now. In the Tokyo replay, moving camera coalescing into the worker cut the first median zoom-out p95 from 386.4 to 326.6 ms. A second series reversed that ordering. Both schedules were much slower at p95 than MapLibre GL JS. Revisiting the same zoom range had a larger effect in Tokyo.

This Wave 26 experiment uses [the renderer at `45823e88`](https://github.com/MIERUNE/ml2drender/tree/45823e8809c491695b73e3731690ba5bb189d6a3). It exercises the progressive WebGPU frame path from the [browser demo](https://github.com/MIERUNE/ml2drender/blob/45823e8809c491695b73e3731690ba5bb189d6a3/examples/browser/src/gpu.ts) in the [GL JS replay](../gl-js-experience.md). The experiment changes only the benchmark.

## Input response

Three runs per city and engine followed an untimed warmup. The starting engine rotated each round. Times in ms are medians of the per-run statistics. The range gives the minimum and maximum p95. Positions count distinct camera positions ready by release for 60 inputs.

| City | Schedule | Drag p95 | Zoom in p95 | Zoom out p50 | Zoom out p95 (range) | Positions |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Tokyo | Page | 142.6 | 76.6 | 38.1 | 386.4 (356.7–451.8) | 39 |
| Tokyo | Worker | 118.0 | 50.1 | 39.7 | 326.6 (305.1–367.6) | 41 |
| Tokyo | GL JS | 37.2 | 35.5 | 23.5 | 32.7 (29.4–34.0) | 57 |
| Berlin | Page | 103.4 | 35.7 | 32.0 | 142.4 (139.2–162.9) | 50 |
| Berlin | Worker | 86.8 | 33.4 | 31.3 | 137.1 (117.8–146.7) | 49 |
| Berlin | GL JS | 25.1 | 30.4 | 23.4 | 28.9 (24.6–31.7) | 58 |

Both WebGPU schedules draw on a dedicated worker. **Page** (`gpu`) follows the [demo's scheduling policy](https://github.com/MIERUNE/ml2drender/blob/45823e8809c491695b73e3731690ba5bb189d6a3/examples/browser/src/continuous.ts). While a frame is in flight, the page remembers the latest camera and sends it after receiving the bitmap. **Worker** (`gpu-latest`) forwards every camera and keeps only the newest pending view when a queued worker task starts. Both allow only one frame build at a time.

The clock starts at the pointer timestamp and ends at the first ready frame reaching or passing that position. For WebGPU, the page must have both the transferred bitmap and the worker's queue completion message. GL JS uses a polled WebGL fence. Neither includes browser composition. The two readiness signals have different scheduling costs. This is an input replay, so the timings also include frames delayed by earlier inputs and by resource delivery.

## Where the time went

The following stage p95s cover WebGPU frames received during zoom-out before the runner starts waiting for quiet. Each stage has its own distribution. Payload sums the executor's reported upload bytes over those frames.

| City | Schedule | Dispatch ms | Build ms | Submit ms | Bitmap delivery ms | Queue completion ms | Payload MiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Tokyo | Page | 1.2 | 74.5 | 19.0 | 0.3 | 161.4 | 33.01 |
| Tokyo | Worker | 12.0 | 83.1 | 11.9 | 0.3 | 110.3 | 39.95 |
| Berlin | Page | 8.3 | 41.1 | 9.7 | 0.2 | 77.4 | 23.19 |
| Berlin | Worker | 13.3 | 40.0 | 9.5 | 0.4 | 68.2 | 23.13 |

Dispatch starts when the page posts a camera. It excludes time a pending camera spends on the page. Build covers the progressive `renderGpuFrame` call. Submit covers `prepare` and `present`. Bitmap delivery and queue completion both start just after submit and overlap. Completion ends when the worker runs the `idle()` continuation. CPU throttling, worker tasks and bitmap transfer can all delay it. Adding these columns would double count time. GPU timestamp queries would help isolate device execution.

## Revisiting the same tiles

A second series ran only the two WebGPU schedules. Each run performed the same three movements, returned from z13 to 15.5, then zoomed out to 13 again on the same renderer. Request counts include resource loads through settlement. They are not counts of distinct tiles.

| City | Schedule | First p95 ms | Repeat p95 ms | Positions, first → repeat | Requests, first → repeat | Build p95 ms, first → repeat |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Tokyo | Page | 302.7 | 178.5 | 41 → 44 | 4 → 2 | 75.8 → 36.9 |
| Tokyo | Worker | 379.4 | 174.9 | 40 → 45 | 4 → 2 | 77.4 → 39.0 |
| Berlin | Page | 105.8 | 31.0 | 53 → 60 | 6 → 1 | 28.4 → 9.0 |
| Berlin | Worker | 126.9 | 39.2 | 52 → 56 | 6 → 1 | 33.1 → 9.9 |

The repeat still needed resources in every run. On the page schedule, the median zoom-out payload fell from 40.57 to 28.07 MiB in Tokyo and from 31.31 to 8.56 MiB in Berlin. Frame construction, resource availability and GPU work changed together. The measurements do not isolate the contribution of the tile cache. Compare the two legs within each series because load and effective slowdown varied between series.

**Next experiment.** In Tokyo, trace requests by tile and distinguish decoding, bucket construction and payload generation when z13 first appears. Check which resources are requested again and why. Log Wasm capacity, retained tile bytes and ordered hits alongside p95 before changing eviction limits. Separate GPU execution from delays in running the completion callback.

The [Tokyo tile cache follow-up](tile-cache/README.md) traces both zoom-outs. Keeping more source tiles removed the repeat requests, while the first zoom-out still produced several large uploads before the first z13 decode.

## Visual and query checks

In a separate replay with queries enabled, each WebGPU schedule redrew the settled view after the drag, zoom in and zoom out. The check compared it with an independent renderer and executor at that exact camera. All 12 readbacks at 780 × 1,688 matched byte for byte. Ordered feature IDs agreed at all 2,520 probes (10 × 21 CSS points per image), including 1,642 nonempty lists. Neither schedule reported skipped layers. These checks cover settled WebGPU output. They do not compare transitional frames or GL JS rendering.

## Conditions and limitations

- The [phone profile](../zoom-response.md) uses 390 × 844 CSS px at 2×, 80 ms RTT and a shared 20 Mbps connection. Chrome 159.0.8154.113 reported ANGLE Metal on Apple M4 Pro. Renderer processes including the worker ran for 2 ms and paused for 6 ms. The GPU ran at desktop speed.
- The main comparison used GL JS 6.22.0. Median CPU slowdowns were 3.4–3.6×. Host load averages were high at 77.0 and 116.7. In the repeat series the respective loads were 112.4 and 53.2, with median slowdowns of 2.5–3.7×. The small sample and overlapping ranges make the ordering of the two WebGPU schedules uncertain. Repeat on a physical device before changing the demo.
- Each run started at z14 in Tokyo (139.7671°, 35.6812°) or Berlin (13.3888°, 52.517°). After a 10 px lead-in, the timed drag moved 600 CSS px left. The camera then zoomed to 15.5 and out to 13. Each movement lasted one second and settled before the next. The WebGPU adapter maps horizontal pointer travel directly to longitude. GL JS handles its own drag.
- Both engines used OpenFreeMap Liberty without extrusions. The local recording combined existing responses with two high-resolution sprite files and ten z13 tiles from the same `20261220_080001_pt` snapshot. It differs from the recording in the earlier phone study. The worker used local sans-serif ideographs, a 180 ms symbol fade, and the demo's progressive loading options. Only the map resources have simulated transfer delays.

## Reproduction

Use a disposable checkout of `45823e88` with the locked dependencies for `demo-browser`, `demo-webgpu-prototype`, `@ml2drender/testing` and `@ml2drender/wasm`. Copy this directory into `docs/measurements/webgpu-phone`. Supply a local [recording](../gl-js-experience.md) covering both routes in `recorded` and run from the checkout root. The [patch](replay.patch) refuses missing responses and serves the module locally. The [worker](worker.ts) uses the prototype's private frame format. Chrome must support WebGPU and the runner must be able to pause its own renderer processes.

```sh
dir=docs/measurements/webgpu-phone
runner=docs/measurements/gl-js-experience
git apply --unidiff-zero "$dir/replay.patch"
cp "$dir/worker.ts" "$runner/worker.ts"
cargo rustc --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm -- -C link-arg=--compress-relocations
mkdir -p packages/ml2drender/wasm
cp target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm packages/ml2drender/wasm/
cargo rustc --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm --features gpu-prototype -- -C link-arg=--compress-relocations
mkdir -p examples/webgpu-prototype/public
cp target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm examples/webgpu-prototype/public/
node "$runner/run.ts" "$recorded" --engines gpu,gpu-latest,maplibre --filter phone --runs 3 --json full.json
node "$runner/run.ts" "$recorded" --engines gpu,gpu-latest --filter phone --runs 3 --repeat --json repeat.json
node "$runner/run.ts" "$recorded" --engines gpu,gpu-latest --filter phone --check
```

Use Rust 1.100.1, Node 26.13.0 and pnpm 12.15.0. The runner writes each metric as median, minimum and maximum. [Zoom results](zoom.csv) retain these statistics for both series. Empty cells indicate metrics that were unavailable, including request counts added for the repeat series.
