---
type: Measurement
title: Zoom response in Tokyo and Berlin after the projection and cache fixes
status: stable
---

# Zoom response in Tokyo and Berlin after the projection and cache fixes

On [main at `17cae3e7`](https://github.com/MIERUNE/ml2drender/commit/17cae3e7aa966c6157b215598f1191dba7765892), the Wasm worker showed the first tiles earlier than MapLibre GL JS 6.22.0 in all four cases. Following a zoom out was the weakest part. On the phone profile, Tokyo showed 24 distinct positions for 60 inputs and took 167 ms to respond at p95. GL JS showed 59 and took 30 ms. Most of the measured Wasm time went into the drawing passes in both cities.

## Loading and moving

These are medians of five runs per engine, alternating which engine went first. Times are in milliseconds. For each movement, response is the p95 from each input to the first finished frame at that position or farther along. Parentheses give the minimum and maximum across runs. Positions count distinct positions shown by release during the zoom out.

| Profile and city | Engine | First paint | Complete | Drag p95 | Zoom in p95 | Zoom out p95 | Positions |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Desktop Tokyo | Wasm | 250.9 | 495.3 | 22.0 | 28.0 | 53.7 (44.6–56.3) | 55 (54–57) |
| | GL JS | 501.0 | 575.6 | 21.0 | 22.1 | 22.3 (21.7–24.6) | 60 (56–60) |
| Desktop Berlin | Wasm | 116.5 | 287.3 | 16.7 | 24.2 | 20.2 (16.8–27.5) | 60 (60–60) |
| | GL JS | 337.1 | 359.0 | 19.5 | 13.2 | 15.1 (11.2–24.0) | 60 (54–60) |
| Phone Tokyo | Wasm | 942.8 | 1,710.7 | 71.1 | 100.6 | 167.2 (158.8–251.3) | 24 (19–25) |
| | GL JS | 1,805.5 | 1,940.1 | 36.4 | 32.4 | 29.8 (27.0–33.4) | 59 (56–60) |
| Phone Berlin | Wasm | 543.7 | 1,069.7 | 86.3 | 82.9 | 105.5 (89.7–123.0) | 27 (26–29) |
| | GL JS | 1,101.4 | 1,145.8 | 30.4 | 33.5 | 33.1 (30.1–33.5) | 55 (51–60) |

The first frame can show shapes before labels. GL JS waits for labels and has a default fade. After zoom out, the phone profile reached its final picture in 132 ms versus 518 ms in Tokyo and 109 ms versus 526 ms in Berlin, measured from release. This is a different question from how closely the camera follows input.

The clock starts at map creation, after library download. The default Wasm file alone went from 5,635,862 B at [`8cedbaa2`](https://github.com/MIERUNE/ml2drender/commit/8cedbaa215aaa1ed9a5d7622f0628a7b5f2900e5) to 4,864,364 B at `17cae3e7`, which includes [#622](https://github.com/MIERUNE/ml2drender/pull/622). With Node's gzip level 9 the two sizes are 2,063,750 and 1,854,877 B. With Brotli defaults they are 1,486,514 and 1,366,453 B. The gzip difference would save about 84 ms at 20 Mbps on a cache miss, assuming uninterrupted transfer. A first-visit comparison still needs the JavaScript, download, compilation and any deferred modules.

## Where zoom out spent time

A separate [instrumented replay](zoom-stages.patch) on the phone profile measured three runs per city with ml2drender only. These are cumulative elapsed milliseconds in the worker from the previous presented frame through the last settled frame. They include CPU pauses and work on skipped frames. Each column is a median. The figures describe a whole movement and cannot be added to obtain p95 response.

| City | Other render work | Symbol layout | Placement | Drawing | Resource planning | Delivery | Presented frames |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Tokyo | 21.3 | 45.7 | 17.9 | 1,002.6 | 21.6 | 0.8 | 26 |
| Berlin | 24.3 | 37.5 | 13.2 | 1,003.7 | 9.2 | 0.7 | 37 |

Drawing covered about 90% of the timed Wasm calls in Tokyo and 92% in Berlin. The interval between two presentations with the most measured Wasm work took 87.6 ms in Tokyo, with 74.9 ms in drawing. In Berlin those values were 43.2 and 42.7 ms. The p95 from packaging the frame in the worker to committing it on the page was 0.3 and 7.7 ms respectively. The instrumented input p95 was 158.4 and 80.3 ms. Use the uninstrumented table for comparisons with GL JS.

The markers separate symbol preparation and placement from the subsequent passes through `finish_frame_surfaces`. Drawing includes building layer buckets, rasterization, drawing symbols and compositing. Other render work includes setup, retained frame handling and output. Resource planning times the `*_needs` exports. Delivery times `renderer_provide*`, including synchronous decode. Other exports, resource waits and most JavaScript work are outside the counters. The Wasm memory at the last presentation was 881 pages (55.1 MiB) in Tokyo and 539 (33.7 MiB) in Berlin. See the [separate tile replay](tile-cache-budget.md) for what this measures.

The [next experiment](../issues/cpu-gpu-speed-and-memory.md#which-optimization-to-try-next) should distinguish bucket construction from drawing already prepared layers, and compare the same cameras with WebGPU. These timings alone cannot identify a particular layer, shader or SIMD routine.

## Conditions and limits

- The [comparison in #794](https://github.com/MIERUNE/ml2drender/blob/17cae3e7aa966c6157b215598f1191dba7765892/docs/measurements/gl-js-experience.md) supplies the [runner](https://github.com/MIERUNE/ml2drender/blob/17cae3e7aa966c6157b215598f1191dba7765892/docs/measurements/gl-js-experience/run.ts) and definitions. The replay used OpenFreeMap Liberty without extrusions, recorded responses from `20261220_080001_pt`, Chrome 159.0.8154.113 with Metal on an Apple M4 Pro and Node 26.13.0. The host served all resources locally. Process RSS was omitted.
- Start at zoom 14 in Tokyo (139.7671°, 35.6812°) or Berlin (13.3888°, 52.517°). Drag 600 CSS px, zoom in by 1.5, then out by 2.5. Each movement sends 60 inputs over one second and settles before the next. Zoom sets the camera directly. The test ends at a ready frame, before page composition. The GL JS check includes polling a WebGL fence.
- Desktop uses 1,024 × 768 CSS px at 1×, 20 ms RTT and 100 Mbps. Phone uses 390 × 844 at 2×, 80 ms RTT and 20 Mbps. It pauses Chrome renderer processes including the worker for 6 ms after each 2 ms of execution. The GPU and fonts remain those of the Mac. Measured median slowdowns ranged from 2.7× to 3.7×. Real phones need a separate check.
- Host load varied. At `8cedbaa2` the load averages were 40.3–55.1, compared with 21.3–33.5 at `17cae3e7` and 12.9–18.0 for the diagnostic runs. The earlier phone zoom-out p95 was 235.0 ms against 31.0 ms in Tokyo and 112.2 ms against 32.4 ms in Berlin. The gap persisted, but changes between runs cannot be attributed to a particular merge.

## Reproduce

Use a clean disposable copy of `17cae3e7`, an installed Chrome and an absolute path to the recorded resources used by the comparison above. The first part of the patch adds offline replay and omits the RSS sample. The remaining files instrument the Wasm worker. Keep the instrumented binary separate from builds used for timing or size comparisons.

```sh
patch_file="$PWD/docs/measurements/zoom-stages.patch"
recorded="$PWD/target/map-experience"
snapshot=$(mktemp -d)
git archive 17cae3e7 | tar -x -C "$snapshot"
cd "$snapshot"
pnpm install --frozen-lockfile
pnpm build:wasm
runner=docs/measurements/gl-js-experience/run.ts
git apply --include="$runner" "$patch_file"
node "$runner" "$recorded" --offline --runs 5 --json zoom.json
git apply --exclude="$runner" "$patch_file"
pnpm build:wasm
node "$runner" "$recorded" --offline --engines ml2drender --filter phone --runs 3 --json stages.json
```

For a new data set, the first pass without `--offline` records missing public map responses. Use the same recording for both engines and all revisions. A newer tile set can change the work per frame.
