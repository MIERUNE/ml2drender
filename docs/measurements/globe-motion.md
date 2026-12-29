---
type: Measurement
title: "Globe memory and moving views"
status: stable
---

# Globe memory and moving views

The baseline is `20c049c`, which already caches rays across identical views. The candidate is `77c1618`. Both use the same scattering model, sample positions, and interpolation tolerance. The benchmark runs at zero pitch.

## What stays resident

- Each compiled sky budgets 1 MiB for indices and full-precision colors together. The sparse cache uses masks per 16-pixel span for visited positions, ground hits and stored colors. Large opaque ground views can use [shared RGB endpoints](#reusing-opaque-ground-spans) instead. Only one representation is live. Rays outside the budget are recomputed.
- During motion, the camera or light changes too often to reuse entire rays. After two consecutive changes, if at least 10,000 cached rays hit the atmosphere on the previous frame or it used the opaque span cache, moving skies can share a 1 MiB table of Rayleigh and Mie densities. Adjacent f32 radii in the outer 65.536 km index the exact values of the original formula. Other radii still use the exponential functions. The first repeated view or disabling the effect releases that sky's reference. If drawing stops before another call the reference can remain live.
- With `Renderer::set_keep_buckets(false)` the renderer neither records rays nor clears another renderer's history on the shared sky.

These limits apply to the buffers. Allocation overhead, the framebuffer and other renderer data also affect peak WebAssembly memory. A Wasm instance can reuse freed memory but its page count cannot shrink.

| WASI SIMD run, fresh instance | Initial pages | Final pages, baseline | Final pages, candidate |
| --- | ---: | ---: | ---: |
| CLI, 11 atmosphere cases drawn twice | 24 | 137 | 123 |
| Example, original eight cases including pans | 21 | 104 | 122 |
| Example, eight motion cases | 21 | 124 | 129 |

One page is 64 KiB. The CLI saved 896 KiB. The two examples grew by 1,152 KiB and 320 KiB respectively. These are different workloads in different binaries. The CLI module grew by 1,176 bytes after gzip -6 -n. Browser and host memory were not measured.

## Reproduction

Use the same GL JS fixture revision `e99b5baab` in two checkouts. Use the candidate's `crates/core/examples/atmosphere_cpu.rs` in both for the added `--motion` cases. On each checkout build the following targets.

```sh
cargo build --locked --release -p ml2drender --example atmosphere_cpu
cargo build --locked --profile wasm --target wasm32-wasip1 -p ml2drender --example atmosphere_cpu
cargo build --locked --release -p ml2drender-cli
cargo build --locked --profile wasm --target wasm32-wasip1 -p ml2drender-cli
ML2D_VERIFY_REUSE=1 target/release/ml2drender render-tests atmosphere
node scripts/render-wasm.ts atmosphere
target/release/examples/atmosphere_cpu
target/release/examples/atmosphere_cpu --motion
```

Run `target/wasm32-wasip1/wasm/examples/atmosphere_cpu.wasm` with the same arguments under Node WASI preview1. Read the instance's exported `memory.buffer.byteLength` before and after `wasi.start` for page counts. The CLI uses the preopened fixture and output directories described in `scripts/render-wasm.ts`.

## Results

Apple Silicon, Rust 1.100.1, Node 26.13.0. For each of 64 alternating pairs, sum the 11 fixture times in `reuse.json` separately for first and repeat draws. The native runner can draw several fixtures concurrently. For the synthetic example use 16 alternating pairs and take the median of frames 1–9 in each process. Measure render-only thread CPU time on macOS and elapsed time on WASI. The zoom cases advance 0.1 per frame. The large view is 1024 × 512, the others 512 × 512. Table times are medians in milliseconds. Changes are medians of paired ratios, which may differ from the ratio of the medians.

| Target | Draw | Baseline (ms) | Candidate (ms) | Change | Interval | Faster |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Native | First | 85.681 | 80.339 | -4.20% | -6.34% … -2.73% | 52/64 |
| Native | Repeat | 32.793 | 32.251 | -0.34% | -1.82% … +0.76% | 35/64 |
| WASI SIMD | First | 101.823 | 100.538 | -1.54% | -1.91% … -1.13% | 56/64 |
| WASI SIMD | Repeat | 32.048 | 31.986 | -0.36% | -1.17% … +0.25% | 37/64 |

The interval spans the 25th through 40th sorted paired percentage changes (96.72% coverage for an independent sample from a continuous distribution). System load can affect successive pairs. We ran the 64-pair fixture comparison separately after 16 pairs had given +0.80% and +1.65% for repeat draws on Native and WASI. Both longer-run repeat intervals include zero.

Individual cases vary. The largest repeat slowdown on Native was `sky/atmosphere-blend/global-state` (+3.49%, 1.281 → 1.308 ms). On WASI it was `projection/globe/atmosphere/atmosphere-blend/base` (+1.77%, 4.558 → 4.624 ms). First draws of the `zoom` fixture on Native took 1.97% longer and `interpolate-to-1` on WASI took 1.04% longer. The counts below refer to the synthetic traces.

| Example | Native (ms) | Change | Faster | WASI (ms) | Change | Faster |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Zoom, side light | 8.006 → 6.564 | -17.66% | 16/16 | 11.719 → 9.132 | -22.38% | 16/16 |
| Zoom, default light | 3.522 → 2.552 | -28.30% | 16/16 | 5.282 → 3.300 | -37.69% | 16/16 |
| Zoom from z4 | 8.232 → 6.998 | -14.80% | 15/16 | 12.232 → 9.934 | -18.91% | 16/16 |
| Zoom, lit globe | 7.221 → 6.218 | -14.35% | 16/16 | 10.324 → 8.502 | -16.92% | 16/16 |
| Latitude | 5.459 → 4.527 | -16.75% | 16/16 | 7.812 → 6.210 | -20.63% | 15/16 |
| Longitude, map light | 5.391 → 4.553 | -15.67% | 16/16 | 7.710 → 6.184 | -19.84% | 15/16 |
| West, map light | 5.057 → 4.160 | -17.91% | 16/16 | 7.370 → 5.699 | -22.62% | 16/16 |
| Fixed view in motion trace | 0.318 → 0.320 | +0.31% | 4/16 | 0.625 → 0.558 | -10.59% | 16/16 |
| Fixed view in original trace | 0.322 → 0.326 | +1.41% | 5/16 | 0.692 → 0.661 | -3.53% | 15/16 |
| Background opacity 0.75 | 0.642 → 0.410 | -35.02% | 14/16 | 1.053 → 0.744 | -28.85% | 16/16 |
| 1024 × 512, fixed | 3.023 → 2.089 | -31.21% | 16/16 | 5.286 → 3.575 | -32.18% | 16/16 |
| Longitude, viewport light | 0.852 → 0.842 | +0.31% | 8/16 | 1.236 → 1.143 | -6.33% | 16/16 |
| Alternating blend | 0.322 → 0.325 | +0.94% | 6/16 | 0.597 → 0.544 | -10.47% | 16/16 |
| No atmosphere | 0.025 → 0.025 | 0.00% | 7/16 | 0.051 → 0.052 | 0.00% | 4/16 |

The largest gains are on zoom, map lighting and large targets. The two fixed-view controls use the same camera in different processes. In the original trace Native took about 4.5 microseconds longer on the fixed view. Results for that case varied across runs. The solid background example isolates the effect of the sky and should not be extrapolated to a full map.

For each target, all 160 trace frame hashes matched. Full render runs matched on 1,877 results, 1,476 image hashes and repeat draws, and 1,465 HyAB records. The 11 independent projection snapshots account for the difference between the image and HyAB counts. No reference images or thresholds changed.

## Skipping solar paths in shadow

With a unit light direction, let `d` be the distance from a sample `p` to the far side of the atmosphere along the solar ray. The second of three samples is halfway there. Its squared radius is `(|p|² + AIR²)/2 − d²/4`. For `|p| ≤ AIR` and `d ≥ 2,400 km` this puts the midpoint over 12 km below the surface. This one sample contributes at least `800,000 × exp(10)` to the Mie depth, far beyond the existing cutoff of 5,000,000 where transmission rounds to zero in f32.

The renderer first tests the lower bound `d ≥ −2 dot(p, sun)` at the five view samples. If all five qualify, it keeps the ground flag and returns transparent black. For a partly lit ray it uses the computed path length at each sample to skip individual solar integrations. The view depth still accumulates through the shadow. Omitting that depth changes the blue channel by one in the 45° limb test.

### Light direction trace

Compare with `bd5e4e1` using the builds above. Copy the revised `crates/core/examples/atmosphere_cpu.rs` to the baseline before building. Pass `--lights` to each example for eight light directions with the same 512 × 512 solid background. Each case starts at zoom 1 and advances by 0.1 per frame through zoom 1.9. Exclude frame zero and take the median render time of frames 1–9 in each process.

On Apple Silicon with Rust 1.100.1 and Node 26.13.0, alternate the order of the two processes over twelve pairs. This trace measures render thread CPU time on both targets. The Node WASI preview1 host supplies the monotonic clock from `process.threadCpuUsage()`. Times are medians in milliseconds. Percentages are medians of the within-pair changes. Negative values mean less CPU time.

| Light (azimuth, polar) | Native (ms) | Change | Faster | WASI SIMD (ms) | Change | Faster |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Default (210°, 30°) | 2.906 → 2.745 | -4.7% | 9/12 | 3.606 → 3.491 | -3.3% | 9/12 |
| Lit side (210°, 150°) | 6.859 → 6.643 | -1.6% | 9/12 | 8.216 → 8.429 | -0.8% | 8/12 |
| Night (0°, 0°) | 1.760 → 1.649 | -7.9% | 11/12 | 2.213 → 2.004 | -10.5% | 12/12 |
| Oblique (38°, 117°) | 7.033 → 6.862 | -3.9% | 7/12 | 8.800 → 8.721 | -1.8% | 8/12 |
| West (285°, 80°) | 8.067 → 7.422 | -9.2% | 9/12 | 8.662 → 8.578 | -0.2% | 7/12 |
| North (32°, 57°) | 5.426 → 5.135 | -6.3% | 7/12 | 5.973 → 5.684 | -4.5% | 10/12 |
| Near (155°, 71°) | 5.548 → 5.087 | -6.4% | 7/12 | 6.210 → 6.048 | -5.5% | 10/12 |
| Day (0°, 180°) | 7.297 → 6.902 | -0.7% | 8/12 | 7.995 → 7.986 | -0.7% | 7/12 |

The night case benefits most consistently. In the day control the new checks cannot skip any paths. Small differences there give an indication of timing noise. The lit-side WASI medians went up even though eight of twelve paired comparisons took less CPU time.

For the eleven GL JS atmosphere fixtures, use the same thread CPU clock with the WASI CLI and sum first and repeat render times separately in each process. In eight alternating pairs first renders took 93.913 → 90.749 ms (-2.1%, faster in six pairs). Repeat renders took 29.716 → 28.237 ms (-3.6%, faster in six pairs). Both builds can reuse rays on the second draw. The repeated views do little integration work, so the repeat timing variation should not be attributed to the shortcut.

All 240 frame hashes from the original, motion and light traces matched within each target. Comparing the integral on one million randomized rays per target preserved the ground flag and every RGBA bit with and without the density table. Both native and WASI full render runs kept byte-identical `results.json` and `hyab.json` and all 1,476 repeat draws matched on each target.

Cache limits are unchanged. The WASI example ended at 122 pages for the original trace and 129 for motion in both builds. With `gzip -6 -cn` the WASI CLI grew by 28 bytes and the browser module by 30 bytes.

## Compositing opaque spans four pixels at a time

Once the existing midpoint test accepts an opaque span on the globe, the renderer interpolates and screens four pixels per SIMD vector. Each lane uses the original pixel index within the span. Single pixels, transparent edges and short tails use scalar arithmetic with the same half-up rounding as the vector code. Sampling and cache limits are unchanged.

Compare with `12e1833` using the builds and thread CPU clocks above (Apple Silicon, Rust 1.100.1, Node 26.13.0). Run the original trace, `--motion` and `--lights` for eight alternating process pairs each. Take the median render time of frames 1–9 per case. The table gives medians in milliseconds, median paired changes and faster pair counts.

| Solid background | Native (ms) | Change | Faster | WASI SIMD (ms) | Change | Faster |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Motion, zoom 4 → 4.9 | 7.126 → 6.687 | -6.4% | 8/8 | 10.266 → 9.165 | -9.7% | 8/8 |
| Motion, zoom 1 → 1.9, default light | 2.445 → 2.412 | -0.8% | 5/8 | 3.232 → 3.198 | +0.3% | 4/8 |
| Motion, zoom 1 → 1.9, lit side | 6.399 → 6.149 | -2.9% | 5/8 | 8.348 → 7.939 | -3.9% | 6/8 |
| Original, fixed 512 × 512 | 0.328 → 0.283 | -10.7% | 8/8 | 0.682 → 0.576 | -12.9% | 6/8 |
| Original, fixed 1024 × 512 | 2.035 → 1.780 | -12.5% | 8/8 | 4.082 → 2.969 | -29.1% | 8/8 |

The largest gains came on repeated draws with many opaque pixels. Changing just the scalar rounding in the baseline to `(value + 0.5_f32.next_down()) as u8` isolates the SIMD contribution. Against this control, vectorization saved 5.9% on Native and 4.3% on WASI at zoom 4 → 4.9, faster in all five pairs on both targets. The low-zoom light sweep was mixed. Median paired changes ranged from -5.5% to +6.1% on Native and -7.3% to +7.7% on WASI.

For the eleven GL JS atmosphere fixtures, sum the WASI CLI render times per process as above. First draws took 101.826 → 97.367 ms (-5.7%, faster in 7/8 pairs) and repeat draws 32.303 → 27.184 ms (-15.4%, 8/8). These totals apply to the atmosphere scenes only.

All 240 trace hashes matched per target. The full Native and WASI suites kept identical `results.json` and `hyab.json` and all 1,476 repeat draws matched on each target. Running `node scripts/compare-wasm.ts` on the two browser modules matched RGBA for 2,979 views. Final WASI memory held at 122 pages for the original trace, 129 for motion and 123 for the CLI atmosphere scenes. With `gzip -6 -cn` the CLI shrank by 193 bytes and the browser module by 159 bytes.

## Reusing opaque ground spans

At zoom 4, panning east with a viewport light can leave the camera rays and sun direction unchanged while the satellite image underneath moves. On a 1024 × 1024 daylight frame, the sparse cache stored 49,176 colors and integrated 83,944 rays again on the next pan. All 65,536 intervals had already passed the existing midpoint test.

For large opaque views inside the globe, the renderer can store just the full-precision RGB at each shared endpoint and a bit for each accepted interval. The same frame uses 67,584 slots (800.25 KiB including the bitset) and needs zero integrations on the next pan. Completely dark views can use the bits alone. Failed intervals still use adaptive sampling. The renderer checks destination opacity on every draw and invalidates the decisions on a change to the ray key or effective blend.

The sparse index retains individual samples from subdivided intervals. When it can index every row, the renderer keeps it near the day/night boundary. On a 1024 × 512 evening pan, switching to endpoints there would have raised the number of repeated integrations from 8,424 to 25,496. Larger views that exceed the index capacity benefit from the extra rows of endpoints even in the evening.

### Satellite pan and zoom replay

Compare `7716de1` with this change using Apple Silicon, Rust 1.100.1 and Node 26.13.0. In each checkout build the browser module with `cargo build --locked --profile wasm --target wasm32-unknown-unknown -p ml2drender-wasm`. Run `node docs/measurements/globe-opaque-pans.mjs BASE.wasm HEAD.wasm` from the candidate checkout, passing both builds of `target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm`. The script uses the local GL JS `e99b5baab` atmosphere/base fixture, including its four zoom-1 satellite tiles enlarged at higher zooms.

For each case warm up a pair of renderers for ten frames, then run six pairs of ten frames, alternating draw order. Measure thread CPU time around `renderView`, including the JS interface. Compare RGBA outside the timer. Take medians over frames 1–9 and then over pairs. Percentages use the median of paired changes. Pan from longitude 0° to 18° at the equator at zoom 4. The default viewport is 512 × 512 CSS pixels.

| Output pixels and operation | Base → candidate (ms) | Change | Faster | Wasm pages |
| --- | ---: | ---: | ---: | ---: |
| 512 × 512, day (210°, 150°) | 3.96 → 3.96 | +0.5% | 3/6 | 90 → 90 |
| 768 × 768, day | 20.16 → 8.28 | −58.9% | 6/6 | 146 → 138 |
| 1024 × 1024, day | 56.99 → 15.36 | −73.2% | 6/6 | 207 → 202 |
| 1024 × 1024, oblique (38°, 117°) | 53.68 → 14.64 | −72.7% | 6/6 | 207 → 202 |
| 1024 × 1024, evening (90°, 90°) | 55.55 → 22.82 | −59.0% | 6/6 | 207 → 202 |
| 1024 × 1024, default light | 15.24 → 13.87 | −9.0% | 6/6 | 189 → 189 |
| 1024 × 512, evening | 11.93 → 11.95 | −0.3% | 4/6 | 146 → 146 |
| 2048 × 1024, evening | 102.16 → 68.39 | −33.0% | 6/6 | 333 → 335 |
| 1024 × 1024, map-anchored day | 55.51 → 55.97 | +0.7% | 0/6 | 272 → 267 |
| 1024 × 1024, default zoom 1 → 1.9 | 23.26 → 23.46 | +1.3% | 0/6 | 230 → 230 |

All 1,500 measured frames matched byte for byte. Zoom changes and map-anchored pans usually invalidate the rays and showed little benefit. Peak linear memory depends on allocation history. The wide evening case grew by two 64 KiB pages despite the unchanged 1 MiB per-sky budget. With `gzip -6 -cn` the browser module grew by 1,937 bytes and the WASI CLI by 2,831 bytes.

### Solid background controls

Run the original `atmosphere_cpu` and `--motion` traces above in 12 alternating pairs of fresh processes. Take median render CPU time over frames 1–9, then the median paired change. For this run the WASI host supplied Node's `process.threadCpuUsage()` as the monotonic clock.

Some smaller scenes slowed down. The native 512 × 512 still took 0.307 → 0.324 ms (+5.8%). The map-anchored pan took +0.1% in the original trace and +8.5% in the motion trace, so the size of that change depends on the run. WASI SIMD measured −0.3% for the original still and +4.7% for the westward map pan. The 1024 × 512 evening scene took +0.9% on native and +1.9% on WASI. The large wins above apply to repeated high-resolution pans with a fixed sun direction in camera space.

All 240 frame hashes across the original, `--lights` and `--motion` traces matched the respective baseline on native and WASI. Fixture results and HyAB reports were unchanged on both targets. The browser module also matched RGBA for 2,979 views with `scripts/compare-wasm.ts`.

### Recheck against `80b513c`

The previous two tables and controls describe the initial prototype (`2716d67`). The revision selects the endpoint path before entering the sparse span loop. Consecutive camera or sun changes skip the opacity scan and use the sparse cache until the key repeats. On replay, a half-row interval bounded by two misses can also skip the sparse lookup if its block recorded only the right-hand miss. Such a block owns no colors, so skipping it preserves the offset for later samples.

On the M4 Pro, build the browser module and run the satellite replay above twice with the same Node and Rust versions. The first run overlapped a native build and tests. A second run after they finished gave the numbers below. The 512 × 512 day pan measured +5.56% in the first run and +0.81% in the second. All 1,500 measured frames in each run were byte-identical to the baseline.

| Output pixels and operation | Base → candidate (ms) | Paired change | Faster |
| --- | ---: | ---: | ---: |
| 512 × 512, day | 3.838 → 3.891 | +0.81% | 0/6 |
| 768 × 768, day | 19.846 → 8.070 | −59.48% | 6/6 |
| 1024 × 1024, day | 55.172 → 14.320 | −74.05% | 6/6 |
| 1024 × 1024, oblique | 53.408 → 14.363 | −73.13% | 6/6 |
| 1024 × 1024, evening | 55.758 → 22.570 | −59.60% | 6/6 |
| 1024 × 1024, map-anchored day | 56.111 → 56.417 | +0.49% | 2/6 |
| 2048 × 1024, evening | 100.597 → 67.454 | −33.05% | 6/6 |
| 1024 × 1024, default zoom | 23.648 → 23.657 | +0.04% | 3/6 |

For the native `atmosphere_cpu` controls use the commands above and ten alternating process pairs per trace. Frames 1–9 of the original 512 × 512 still took 0.282 → 0.230 ms (median paired change −19.0%, 10/10 faster). The viewport pan took −6.6%, blend changes −19.2% and the halo −12.5%. Map-anchored pans took +1.93% in the original trace and +0.88% in the motion trace. The 1024 × 512 evening still took +1.32%. All 240 frame hashes across the three traces matched in each pair.

All 1,877 native results and HyAB records were identical, including 15 known failures. All 1,482 reuse checks passed with `ML2D_VERIFY_REUSE=1`. `node scripts/compare-wasm.ts BASE.wasm HEAD.wasm` matched 2,979 views. The browser module grew by 3,239 bytes with `gzip -6 -cn`.

## Low-zoom views on a wide screen

The outer atmosphere projects to a disk at zero pitch. On each row the sparse cache now skips spans outside a conservative bound on this disk. The bound allows for rounding in the f32 ray intersection test. Rounding out to the original 16-pixel grid on each half-row keeps the sampling positions and interpolation tests at the limb unchanged.

If full-width rows would exhaust the index and the disk leaves part of the screen uncovered, the renderer visits rows from the middle out. Only the spans it visits consume slots. When slots run out, it continues sampling without storing the results. The opaque ground cache still uses complete half-rows.

### Reproduction

Build the browser module in separate checkouts of `348c815` and the candidate. Set `A` and `B` to the respective paths to `target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm`. Run the Node commands in the candidate checkout with GL JS fixtures at `e99b5baab`.

```sh
cargo build --locked --profile wasm -p ml2drender-wasm --target wasm32-unknown-unknown
node docs/measurements/globe-air-bounds.mjs "$A" "$B" > satellite.csv
node scripts/compare-wasm.ts "$A" "$B"
```

The [satellite replay](globe-air-bounds.mjs) starts at 36.5°E, 19.3°N with a 1062 × 420 CSS pixel viewport at DPR 2, default viewport light and `atmosphere-blend` of 0.8. Pan east by 2° per frame or zoom in by 0.1 per frame. After a ten-frame warmup, run eight pairs of ten frames, alternating the render order. For each pair take the median thread CPU time of frames 1–9. Report the median of the eight times per build and the median of the eight paired percentage changes. Timing covers `MapRenderer.renderView` with local tiles and excludes RGBA comparison, worker messaging and display.

### Browser Wasm SIMD on Apple Silicon

Rust 1.100.1 and Node 26.13.0. The machine was busy during this run. The paired changes were consistent for low-zoom pans. Zooming changes the rays every frame, and at zoom 4 the disk covers the viewport.

| Satellite view | Base (ms) | Candidate (ms) | Paired change | Faster pairs |
| --- | ---: | ---: | ---: | ---: |
| Eastward pan, zoom 1.31 | 31.429 | 18.172 | −41.5% | 8/8 |
| Eastward pan, zoom 2 | 33.603 | 24.241 | −27.3% | 8/8 |
| Eastward pan, zoom 4 | 37.643 | 37.611 | +0.01% | 4/8 |
| Zoom 1.31 → 2.21 | 37.806 | 36.062 | −2.7% | 5/8 |

All 360 frame pairs including warmup matched byte for byte, as did the 2,979 views in `scripts/compare-wasm.ts`. Peak linear memory was unchanged in all four traces. The browser module grew by 376 bytes with `gzip -6 -cn` (1,611,327 → 1,611,703 bytes).

A second process measured −41.0% and −27.3% on the satellite pans at zooms 1.31 and 2. It also replayed a local OpenFreeMap Liberty snapshot (`20261220_080001_pt` tiles, center [0°, 0°], same viewport, no fades). Panning east by 0.2° per frame at zoom 1.31 took 46.315 → 34.830 ms (−27.2%, 8/8 faster). Zooming from 1 to 1.9 gave mixed results (−1.6%, 5/8 faster). Only the satellite replay uses pinned fixtures.

The per-sky limit stays at 1 MiB for the index and colors combined. Whole-module peak memory depends on the viewport and allocation history. Across eight Liberty zoom traces with local tile coverage, five peaks fell, two were unchanged and one rose. Repeating zoom 1 → 1.9 nine times at 1062 × 420 CSS pixels and DPR 2 took 1,096 → 1,069 pages. At 1024 × 512 and DPR 2, five repetitions took 1,141 → 1,158 pages (+1.06 MiB). Four other traces lacked local tiles and were excluded.

In a separate Liberty replay at 1062 × 420 and DPR 2, six round trips from zoom 1 to 4 and back in steps of 1/7 matched all 253 frames. The candidate reached 1,551 pages in the first round and stayed there. The baseline ended the first round at 1,465 pages and the second at 1,574, with no further growth.
