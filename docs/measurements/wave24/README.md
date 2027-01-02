---
type: Measurement
title: CPU and WebGPU after Wave 2
status: stable
---

# CPU and WebGPU after Wave 2

The Wasm worker painted the first map earlier than GL JS in both cities. Zooming out still took **5.5× as long at p95 in Tokyo and 3.2× in Berlin**. The WebGPU prototype finished individual frames quickly in a separate test with local resources. Measuring it under the same input, CPU and network constraints is the next step.

This Wave 24 replay compares [#800 at `8cb7d698`](https://github.com/MIERUNE/ml2drender/commit/8cb7d698df713ffc5376412afd887c04ee1109e0) with [#869 at `45823e88`](https://github.com/MIERUNE/ml2drender/commit/45823e8809c491695b73e3731690ba5bb189d6a3). The 63 first-parent commits include the [Wave 2 work](#wave-2-implementation-status), [Wasm inlining changes](https://github.com/MIERUNE/ml2drender/pull/622), [rendering fixes](https://github.com/MIERUNE/ml2drender/pull/802) and other changes. These comparisons describe the whole interval. They cannot isolate any one PR.

## Wave 2 implementation status

These changes landed before the later build. See the [roadmap](../../issues/cpu-gpu-speed-and-memory.md) for open checks. The replays below cover selected workloads.

| Items | Merge | Scope |
| --- | --- | --- |
| B1 | [#828](https://github.com/MIERUNE/ml2drender/pull/828) | Thin lines and pan reuse |
| B2, B3, B8 | [#803](https://github.com/MIERUNE/ml2drender/pull/803) | PNG and WebP paths |
| B4 | [#851](https://github.com/MIERUNE/ml2drender/pull/851) | Pattern, gradient and round dash strips |
| B5, B6 | [#823](https://github.com/MIERUNE/ml2drender/pull/823) | Direct DEM and warp compositing |
| B7 | [#848](https://github.com/MIERUNE/ml2drender/pull/848) | Raster sampling. Translucent nearest-neighbor draws still use the general path. |
| H1 | [#853](https://github.com/MIERUNE/ml2drender/pull/853) | Typed frame headers and shared texture uploads. Specialized pass descriptors still use JSON values. |
| H2–H5 | [#858](https://github.com/MIERUNE/ml2drender/pull/858) | Tile masks, depth, labels and submission. Globe passes retain horizon clipping. |
| H6 | [#860](https://github.com/MIERUNE/ml2drender/pull/860) | Static tile meshes and textured lines |
| H7 | [#806](https://github.com/MIERUNE/ml2drender/pull/806) | Repeating patterns and strip culling |
| H8 | [#862](https://github.com/MIERUNE/ml2drender/pull/862) | Ground effects, single-resolve transient MSAA and 16-bit indices for up to 65,536 terrain vertices |

## Phone zoom response

Times are in ms. Each entry is the median of three runs, rotating the starting engine after each round. Ranges show the minimum and maximum of the three zoom-out p95 values. Response ends at the first ready frame reaching or passing each input, before page composition. Positions count distinct camera positions shown by release.

| City | Engine | First paint | Complete | Drag p95 | Zoom in p95 | Zoom out p95 (range) | Positions |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Tokyo | Before | 968.6 | 1,769.3 | 68.3 | 99.3 | 181.4 (174.4–193.9) | 22 |
| Tokyo | After | 969.5 | 1,759.4 | 62.7 | 97.7 | 163.1 (162.8–164.6) | 24 |
| Tokyo | GL JS | 1,762.2 | 1,848.8 | 29.7 | 30.1 | 29.4 (28.6–30.4) | 59 |
| Berlin | Before | 504.2 | 1,019.2 | 56.2 | 71.7 | 92.2 (91.6–95.3) | 31 |
| Berlin | After | 494.5 | 1,038.7 | 52.7 | 75.3 | 85.3 (72.9–93.4) | 31 |
| Berlin | GL JS | 1,080.7 | 1,131.4 | 22.9 | 28.0 | 26.6 (20.2–30.8) | 60 |

The Tokyo worker's zoom-out p95 fell 10.1%. Berlin's median fell 7.5%, with overlapping ranges and the same number of positions. A separate label check found 88 final labels in Tokyo and 33 in Berlin for all three engines. Counts alone cannot establish visual equivalence.

The [phone profile](../zoom-response.md) uses a 390 × 844 CSS px viewport at 2×, 80 ms RTT and 20 Mbps. Chrome 159.0.8154.113 reported Apple M4 Pro via ANGLE Metal. The runner paused Chrome renderers for 6 ms per 2 ms of execution. Median slowdowns varied from 2.7× to 3.8×, with host load averages of 21.0 and 34.4. The GPU remained at desktop speed. This simulation excludes code downloads and needs confirmation on a real phone.

Both workers and MapLibre GL JS 6.22.0 used the same 240 recorded OpenFreeMap Liberty responses (`20261220_080001_pt`) with extrusions removed. All phone requests were covered. After warmup each run starts at z14 in Tokyo (139.7671°, 35.6812°) or Berlin (13.3888°, 52.517°), drags 600 CSS px left and zooms to 15.5 then 13. Each movement sends 60 inputs in one second and settles before the next. GL JS readiness includes a WebGL fence.

## WebGPU frame costs

The prototype starts at the center after the drag, with queries enabled. It renders z15.5 once, then completes 60 successive steps down to z13 in a detached canvas at the phone resolution. Each step waits for the queue to finish. This measures serial frame cost with local responses, no CPU throttling, no network delay and no input queue. It cannot predict phone input latency.

Times in ms show the median of three runs of each frame percentile. The order alternates. Supply includes camera setup and delivery, build covers `gpuFrame()`, submit includes `prepare()` and `present()`, and wait lasts until `idle()` resolves. Queue wait includes browser scheduling. The individual p95s can occur on different frames.

| City | Build | Supply p95 | Build frame p95 | Submit p95 | Wait p95 | Total p50 | Total p95 (range) | Wasm MiB | Payload bytes |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Tokyo | Before | 2.2 | 4.2 | 1.0 | 3.9 | 4.9 | 10.5 (10.0–12.0) | 61.19 | 14,475,268 |
| Tokyo | After | 2.1 | 3.2 | 0.9 | 3.8 | 4.1 | 8.7 (8.6–9.2) | 58.13 | 14,476,804 |
| Berlin | Before | 0.5 | 4.0 | 0.8 | 3.1 | 2.7 | 8.5 (7.9–8.6) | 29.44 | 8,885,992 |
| Berlin | After | 0.5 | 2.8 | 0.8 | 3.0 | 2.4 | 6.7 (6.6–6.8) | 28.81 | 8,887,420 |

Frame construction p95 fell by 1.0–1.2 ms. Queue wait was the largest remaining p95 stage. Wasm is the final linear memory capacity of a fresh instance per run. Payload sums `Executor.uploaded` over the 60 steps. It rose slightly in both cities. Neither measure covers GPU allocations or process RSS.

The warmup read back 780 × 1,688 pixels at three zooms and compared ordered feature IDs at a 10 × 21 grid of CSS points on each frame. All 1,260 lists matched, including 788 nonempty lists. The executor reported zero skipped layers. The Tokyo prototype additionally requested Noto Sans Regular 32256–32511, absent from the recording. Both versions received the same missing response. The comparison therefore covers partial glyph availability in Tokyo.

| City | Zoom | Pixels changed | Pixels with a channel difference above 1 | Max channel difference |
| --- | ---: | ---: | ---: | ---: |
| Tokyo | 15.5 | 0 | 0 | 0 |
| Tokyo | 14.25 | 0 | 0 | 0 |
| Tokyo | 13 | 97,583 | 3,067 | 3 |
| Berlin | 15.5 | 0 | 0 | 0 |
| Berlin | 14.25 | 1,874 | 0 | 1 |
| Berlin | 13 | 107,137 | 1,239 | 3 |

## CPU rendering and memory

The [complete timing table](cpu.csv) covers 49 default-module cases (nine pairs), three tile grids (five pairs), 14 selected timing rechecks (15 pairs) and two memory rechecks (nine pairs). The [benchmark](../../../scripts/bench.ts) alternates variants and measures Node main-thread CPU time. Times are medians in ms. Changes are medians of paired ratios computed before rounding. Spread is the larger interquartile range divided by its variant's median. The rechecks use separate samples.

| Selected recheck | Before | After | Paired change | After faster |
| --- | ---: | ---: | ---: | ---: |
| Globe world pole | 7.3 | 6.6 | −9.7% | 15/15 |
| Globe world pole, reuse | 2.4 | 2.0 | −15.7% | 15/15 |
| Globe translucent fills | 2.1 | 2.4 | +13.7% | 0/15 |
| Hillshade and color relief | 9.0 | 9.4 | +5.8% | 1/15 |
| Hillshade and color relief, margin 64 | 8.9 | 9.3 | +5.9% | 2/15 |
| GeoJSON 10k labels | 5.3 | 4.9 | −8.9% | 15/15 |
| GeoJSON 10k unique labels | 4.8 | 5.0 | +5.2% | 0/15 |

Full Bright and Basic z14 and z15 view times changed by −2.4% to +1.7% in the nine-pair sweep, with mixed directions across pairs. The peak Wasm capacity across these 49 cases stayed at 14.3 MiB. First-run RGBA hashes matched for 47 cases. In separate PNG redraws of the two hillshade cases, each 1,024 × 1,024 image differed at five pixels by one RGB level at most, with identical alpha.

| Tile grid | Before ms/tile | After ms/tile | Paired change | Before MiB | After MiB | Changed pixels |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Basic z14, 4 tiles at 1,024 px | 4.7 | 4.9 | −0.6% | 10.875 | 13.750 | 0 |
| Bright z14–16, 84 tiles at 512 px, 2×, margin 64 | 3.1 | 3.2 | +3.6% | 15.125 | 15.125 | 0 |
| Bright z14, 4 tiles at 512 px, 4× | 14.2 | 14.2 | −1.1% | 39.125 | 39.125 | 0 |

Each grid run includes initialization once and checks memory after each tile. All 92 first-run tiles matched byte for byte. The Basic case exceeded the benchmark's per-case memory threshold of 10% and 1 MiB. The nine-pair recheck reproduced the **2.875 MiB increase (+26.4%)** at tile three, `14/8802/5375`. Both versions reached their peak there. The unchanged suite maximum hides this increase. Linear memory capacity alone cannot distinguish live allocations from allocator growth.

| Module | Before bytes | After bytes | Before gzip | After gzip |
| --- | ---: | ---: | ---: | ---: |
| Default | 5,819,431 | 4,952,025 | 2,142,674 | 1,890,625 |
| GPU prototype | 6,698,312 | 6,419,650 | 2,383,636 | 2,407,857 |

Node `gzipSync` at level 9 reduced the default download estimate by 252,049 bytes across the interval. The compressed GPU module grew by 24,221 bytes.

## Wave 25 follow-up on tile memory

On Basic z14 the live allocations got smaller while the Wasm heap grew. A diagnostic build wrapped Rust's system allocator and tracked successful allocations, reallocations and frees by address and requested size. The peak requested bytes over four tiles fell from 9.00 MiB at `8cb7d698` to 8.80 MiB at `45823e88`. Both instrumented builds reproduced the stock page counts and RGBA hashes. With `cache.tiles` set to `none`, capacity peaked at 8.625 and 8.5625 MiB respectively.

On the third tile at `45823e88`, the host put the 317,361-byte input for `14/8802/5375` in the previous 4 MiB image's space. By the time `renderer_needs` requested the next image, 925 allocations from `renderer_provide` totaling 301,141 bytes still occupied parts of that space. The allocator grew linear memory by 4.0625 MiB to fit one contiguous image. Traversal order matters. Visiting the four tiles column first also moved the third image in the earlier version.

The [cached grid reservation](../tile-output.md) now starts before the renderer requests source data. A repeated tile size can reuse the color buffer even when the next tile needs a new download. This holds the reservation through the wait for source data. The existing 16 MiB cap, single-renderer check and cancellation rules still apply.

| Grid | Peak MiB at `45823e88` | Peak MiB with earlier reservation |
| --- | ---: | ---: |
| Basic z14, 4 tiles at 1,024 px | 13.7500 | 11.0000 |
| Bright z14–16, 84 tiles at 512 px, 2×, margin 64 | 15.1250 | 14.2500 |
| Basic z17–14 in reverse, 340 tiles at 512 px, 2×, margin 64 | 10.6875 | 10.5625 |
| Bright z14, 4 tiles at 512 px, 4× | 39.1250 | 27.1250 |

The five-pair replay compared every pixel on the first pass. All 432 tiles matched. Both four-tile peaks repeated over 15 fresh pairs. Timing was inconclusive. The new build was faster in 9 of 15 Basic pairs and 10 of 15 Bright pairs. For the original row order, Basic capacity after each tile was 8.625, 9.500, 10.5625 and 11.000 MiB. All four images used the same address.

To reproduce these grid results, use the default Wasm build below with `BASE` pointing to `45823e88` and the candidate checkout containing the reservation change. Run the following commands after defining `bench_wave24`.

```sh
bench_wave24 --samples 5 --tile-grids --pixels
bench_wave24 --samples 15 --tile-grids --pixels --filter '^basic z14, 4|^bright z14, 4'
cargo test --release --locked -p ml2drender cached_tiles_reserve_one_output_across_requests
```

## Next priorities

1. **Wave 26 — measure WebGPU under phone input.** Replay the worker's network delays and camera changes with the missing glyph range supplied in both builds. Track input p95, positions, frame construction, queue completion and payload separately. Compare pixels and ordered hits against a fresh render at each checkpoint. Focus on Tokyo zoom-out first.
2. **Wave 27 — isolate slower CPU cases.** Done. See [the causes below](#wave-27-causes-of-the-slower-cpu-cases).

## Wave 27 causes of the slower CPU cases

Measured on 2027-01-02 at `bc3e5670`. The three cases are still slower than at `8cb7d698`. Two runs of 15 pairs gave +11% and +15% for globe translucent fills, +4% and +7% for unique labels, and +6% in the quieter run for hillshade and color relief. Other builds ran on the machine, so the table counts retired instructions instead. Each value is the difference between a long and a short series of first draws on one renderer, which cancels start-up and compilation.

| Case | `8cb7d698` | `bc3e5670` | `bc3e5670` with LLVM's default inline limit |
| --- | ---: | ---: | ---: |
| Globe translucent fills | 57.1 M | 61.4 M (+7.5%) | 58.1 M (+1.7%) |
| Hillshade and color relief | 167.1 M | 185.4 M (+10.9%) | 188.1 M (+12.6%) |
| GeoJSON 10k unique labels | 119.7 M | 125.5 M (+4.8%) | 124.7 M (+4.2%) |

- **Globe translucent fills:** mostly the [inline limit](../integration/renderer-wasm-size.md#inlining-limit) of 100. The default limit makes the whole module 13% larger (5.14 to 5.81 MB) and removes 3.3 M of the 4.3 M added instructions.
- **Hillshade and color relief:** most likely the color ramp. In a CPU profile its rows went from 3.5 to 4.7 ms per draw, and those of the hillshade got no slower. [#802](https://github.com/MIERUNE/ml2drender/pull/802) made four pixels at a time give the same rounding as one pixel at a time, with another order of operations. No build without that change was measured.
- **Unique labels:** no single change. The count rose in small steps over the changes in between: 122.0 M at `05de1ce7`, 123.6 M at `17cae3e7`. Labels with repeated names became 3–8% faster over the same interval.

All three stay as they are. They add 0.2–0.5 ms to cases made to stress one layer.

## Wave 24 reproduction

Use two disposable checkouts at the commits above. Copy this directory into `docs/measurements/` in the later one. Set `BASE` to the absolute path of the earlier checkout and `recorded` to the directory containing the original Liberty recording. Start in the later checkout. The recordings are local inputs and are excluded from this report. Another snapshot may change both resource coverage and timings.

Use Node 26.13.0, pnpm 12.15.0 and Rust 1.100.1 with the `wasm32-unknown-unknown` target. Install the [fixture set](../../../scripts/fetch-fixtures.sh) in the later checkout (GL JS `99db4c8b`, style spec `979879f1`, demotiles `601ae607`). Build both modules separately because the GPU build replaces the Cargo output.

```sh
export BASE
for checkout in "$BASE" "$PWD"; do
  (
    set -e
    cd "$checkout"
    pnpm --filter demo-browser --filter demo-webgpu-prototype --filter @ml2drender/testing --filter @ml2drender/wasm install --offline --frozen-lockfile --ignore-scripts
    output=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
    mkdir -p packages/ml2drender/wasm examples/webgpu-prototype/public
    cargo rustc --offline --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm -- -C link-arg=--compress-relocations
    cp "$output" packages/ml2drender/wasm/
    cargo rustc --offline --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm --features gpu-prototype -- -C link-arg=--compress-relocations
    cp "$output" examples/webgpu-prototype/public/
  ) || exit 1
done
```

Run each test separately. The [phone patch](phone.patch) builds both source trees in the same runner, refuses missing responses and omits the RSS probe. The phone simulation needs permission to pause and resume its Chrome renderer processes. The [WebGPU replay](webgpu.mjs) needs Chrome with hardware WebGPU support.

```sh
dir=docs/measurements/wave24
git apply --unidiff-zero "$dir/phone.patch"
node docs/measurements/gl-js-experience/run.ts "$recorded" --engines before,after,maplibre --filter phone --runs 3 --json phone.json
node "$dir/webgpu.mjs" "$BASE" "$recorded"

module=packages/ml2drender/wasm/ml2drender_wasm.wasm
bench_wave24() {
  node scripts/bench.ts before="$BASE:$BASE/$module" after="$PWD:$PWD/$module" \
    --paired --thread-cpu --report-only --retry-samples 0 "$@"
}
bench_wave24 --samples 9 --filter '^(?!.*(XYZ|buildings))'
bench_wave24 --samples 5 --tile-grids --pixels --filter '4 XYZ'
bench_wave24 --samples 15 --filter 'hillshade|globe|bright line only|MVT road|bright z15, 4|GeoJSON 10k|GeoJSON lines, 32'
bench_wave24 --samples 1 --png dem-images --filter 'hillshade'
bench_wave24 --samples 9 --tile-grids --pixels --filter '^basic z14, 4|^bright z14, 4'
```
