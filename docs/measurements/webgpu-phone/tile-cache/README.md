---
type: Measurement
title: Tile reuse and WebGPU uploads during a Tokyo zoom
status: stable
---

# Tile reuse and WebGPU uploads during a Tokyo zoom

The eight-tile limit explains why the [Wave 26 replay](../README.md) still needed resources on the second zoom-out in Tokyo. Raising the limit to 16 in the benchmark eliminated the repeat requests in all three runs. Median input p95 on the second zoom-out fell from 173.2 to 48.4 ms. Peak estimated tile storage rose from 22.52 to 36.47 MiB across the sequence. This study leaves the renderer defaults unchanged.

## What was evicted

The drag and initial view used nine z14 tiles. Zooming out to z13 added four tiles. With an eight-tile limit, one z14 tile left during the drag and four more left during the first zoom-out. Each run then followed the same sequence.

1. Returning to z15.5 fetched and decoded `14/14553/6450` and `14/14553/6451` again. The source evicted `13/7276/3226` and `13/7277/3225`.
2. The second zoom-out fetched and decoded exactly those two z13 tiles again. It displaced the same two z14 tiles.

With room for 16 tiles, all 13 stayed available. The experiment varied only the per-source data tile limit in `TileCache::evict`. Both variants kept the eight-entry overzoom slice limit and the 48 MiB global cache budget.

## Input and frame timing

Each row gives medians across three runs. The range spans the minimum and maximum per-run input p95. Positions count distinct camera positions ready by release for 60 inputs. Build and queue completion p95s use the [Wave 26 timing boundaries](../README.md#where-the-time-went).

| Movement | Limit | Requests | Input p95 ms (range) | Positions | Build p95 ms | Queue completion p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| First zoom out | 8 | 4 | 301.0 (288.2–313.7) | 42 | 71.0 | 116.2 |
| First zoom out | 16 | 4 | 256.7 (254.9–307.5) | 41 | 69.1 | 94.3 |
| Return to z15.5 | 8 | 2 | 98.4 (83.6–122.7) | 52 | 20.9 | 35.4 |
| Return to z15.5 | 16 | 0 | 42.6 (40.3–44.0) | 59 | 10.8 | 12.3 |
| Second zoom out | 8 | 2 | 173.2 (135.1–224.7) | 45 | 44.8 | 70.1 |
| Second zoom out | 16 | 0 | 48.4 (42.2–51.8) | 59 | 11.8 | 17.0 |

## Work through settlement

These medians cover each entire movement through settlement, including the last redraws. Times are sums of wall-clock intervals in ms per run. The [per-run CSV](summary.csv) also includes the return to z15.5, tile IDs, bitmap counts, mesh rebuild counts, queue writes and memory peaks.

| Zoom out | Limit | MVT decode ms | Bucket stores | Shapes ms | Mesh ms | Symbols ms | Frame ms | Payload MiB | Buffer writes MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| First | 8 | 1.4 | 609 | 113.2 | 208.2 | 30.6 | 492.2 | 40.17 | 43.67 |
| First | 16 | 8.5 | 537 | 119.8 | 208.2 | 45.2 | 497.0 | 40.63 | 44.33 |
| Second | 8 | 0.5 | 536 | 84.2 | 124.8 | 58.6 | 428.0 | 31.37 | 35.26 |
| Second | 16 | 0.0 | 0 | 20.7 | 17.3 | 34.7 | 196.5 | 14.08 | 18.69 |

**First visit.** Both limits needed the same four new tiles. Between the first request bitmap and the first bitmap reporting a decode (exclusive), the executor reported 12.43–24.94 MiB of payload across two to four bitmaps. The p95 ranges overlap and the median mesh time was identical. A larger cache offers little evidence of a first-visit fix. Next, trace mesh reuse by layer and tile during these loading frames to find which uploads repeat while z13 data is pending.

**Revisit.** MVT decoding itself took 0.5–8.5 ms in the eight-tile runs. Much more time went into looking up and building shapes and rebuilding meshes. Keeping the tiles eliminated bucket stores on the return and second zoom-out. The latter still had 664 mesh rebuilds per run. The measurements cannot assign the latency improvement to any one stage.

**Memory.** Median peak Wasm linear memory capacity was 62.38 MiB with eight tiles and 65.81 MiB with 16. The tile storage estimate sums `Source::cached_bytes` after eviction. It overlaps Wasm capacity and excludes GPU memory. Both peaks use bitmap samples and can miss transient allocations. Before changing the default, test intermediate limits and longer routes on a physical phone under memory pressure.

## Method and checks

Wave 27 used the [Wave 26 setup](../README.md#conditions-and-limitations) at `45823e88`, the Tokyo recording and the page scheduler for both variants. Each had one warmup. The starting variant alternated between rounds. Chrome 159.0.8154.113 ran on a desktop with a simulated phone connection and CPU pauses. Median CPU slowdown was 3.3× for both variants and the recorded host load average was 24.6. Compare the instrumented runs within this series. Extra Wasm calls, clock resolution and pauses affect the timings.

- The worker groups events since the previous bitmap. The CSV lists data tile evictions at the count limit. Reloads match tile IDs evicted in earlier movements. The single vector source makes XYZ sufficient here.
- Decode covers `mvt::decode_selected` and can occur between frames. Shapes covers `bucket(tf)` in `tile_shapes`, including lookups. Stores count all `store_bucket` calls, including other bucket types. Mesh covers full `rebuilt` calls. Symbols covers `place_symbols`. Frame covers `gpu_frame_with_clocks` and includes nested work. These columns overlap.
- Payload sums `Executor.uploaded`. Buffer bytes count the requested ranges of `GPUQueue.writeBuffer`. No texture writes occurred in the reported movements. Queue completion includes callback delay. Device execution time remains unmeasured.
- A separate run compared each settled redraw with a fresh renderer and executor at the same camera. All ten 780 × 1,688 images matched byte for byte. Ordered feature IDs matched at all 2,100 probes, including 1,564 nonempty lists. This check covers five settled views per limit and excludes transitional frames.

## Reproduction

Start with the [Wave 26 reproduction steps](../README.md#reproduction) through the Wasm builds, including the replay patch and worker copy. Keep the same disposable checkout and shell variables. The [trace patch](trace.patch) and [worker hooks](profile.ts) require each other. The local recording and Wasm binaries are excluded from the report.

```sh
study="$dir/tile-cache"
git apply --unidiff-zero "$study/trace.patch"
cp "$study/profile.ts" "$runner/profile.ts"
cargo rustc --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm --features gpu-prototype -- -C link-arg=--compress-relocations
cp target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm "$runner/instrumented.wasm"
node "$runner/run.ts" "$recorded" --engines gpu,gpu16 --filter 'phone tokyo' --runs 3 --repeat --json tokyo.json
python3 "$study/summarize.py" tokyo.json > tokyo.csv
node "$runner/run.ts" "$recorded" --engines gpu,gpu16 --filter 'phone tokyo' --repeat --check
```

The [summarizer](summarize.py) reads the six per-run traces beside `tokyo.json`. The final command prints pixel and ordered hit differences for each settled view.
