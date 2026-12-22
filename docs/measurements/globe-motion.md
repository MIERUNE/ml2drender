# Globe memory and moving views

The baseline is `20c049c`, which already caches rays across identical views.
The candidate is `77c1618`. Both use the same scattering model, sample positions,
and interpolation tolerance. The benchmark runs at zero pitch.

## What stays resident

- Each compiled sky budgets 1 MiB for the span index and full-precision
  colors together. Each 16-pixel span has masks for visited positions, ground
  hits and stored colors. Missing colors beyond the budget are recomputed.
  Replaying a row can visit a different subset of rays when opacity changes.
- During motion, the camera or light changes too often to reuse entire rays.
  After two consecutive changes, if at least 10,000 cached rays hit the
  atmosphere on the previous frame, moving skies can share a 1 MiB table of
  Rayleigh and Mie densities. Adjacent f32 radii in the outer 65.536 km
  index the exact values of the original formula. Other radii still use
  the exponential functions. The first repeated view or disabling the
  effect releases that sky's reference. If drawing stops before another
  call the reference can remain live.
- With `Renderer::set_keep_buckets(false)` the renderer neither records
  rays nor clears another renderer's history on the shared sky.

These limits apply to the buffers. Allocation overhead, the framebuffer and
other renderer data also affect peak WebAssembly memory. A Wasm instance
can reuse freed memory but its page count cannot shrink.

| WASI SIMD run, fresh instance | Initial pages | Final pages, baseline | Final pages, candidate |
| --- | ---: | ---: | ---: |
| CLI, 11 atmosphere cases drawn twice | 24 | 137 | 123 |
| Example, original eight cases including pans | 21 | 104 | 122 |
| Example, eight motion cases | 21 | 124 | 129 |

One page is 64 KiB. The CLI saved 896 KiB. The two examples grew by 1,152 KiB
and 320 KiB respectively. These are different workloads in different binaries.
The CLI module grew by 1,176 bytes after gzip -6 -n. Browser and host memory
were not measured.

## Reproduction

Use the same GL JS fixture revision `e99b5baab` in two checkouts. Use
the candidate's `crates/core/examples/atmosphere_cpu.rs` in both for the
added `--motion` cases. On each checkout build the following targets.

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

Run `target/wasm32-wasip1/wasm/examples/atmosphere_cpu.wasm` with the
same arguments under Node WASI preview1. Read the instance's exported
`memory.buffer.byteLength` before and after `wasi.start` for page counts.
The CLI uses the preopened fixture and output directories described in
`scripts/render-wasm.ts`.

## Results

Apple Silicon, Rust 1.100.1, Node 26.13.0. For each of 64 alternating pairs,
sum the 11 fixture times in `reuse.json` separately for first and repeat
draws. The native runner can draw several fixtures concurrently. For the
synthetic example use 16 alternating pairs and take the median of frames
1–9 in each process. Measure render-only thread CPU time on macOS and
elapsed time on WASI.
The zoom cases advance 0.1 per frame. The large view is 1024 × 512, the
others 512 × 512. Table times are medians in milliseconds. Changes are
medians of paired ratios, which may differ from the ratio of the medians.

| Target | Draw | Baseline (ms) | Candidate (ms) | Change | Interval | Faster |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Native | First | 85.681 | 80.339 | -4.20% | -6.34% … -2.73% | 52/64 |
| Native | Repeat | 32.793 | 32.251 | -0.34% | -1.82% … +0.76% | 35/64 |
| WASI SIMD | First | 101.823 | 100.538 | -1.54% | -1.91% … -1.13% | 56/64 |
| WASI SIMD | Repeat | 32.048 | 31.986 | -0.36% | -1.17% … +0.25% | 37/64 |

The interval spans the 25th through 40th sorted paired percentage changes
(96.72% coverage for an independent sample from a continuous distribution).
System load can affect successive pairs. We ran the 64-pair fixture comparison
separately after 16 pairs had given +0.80% and +1.65% for repeat draws on
Native and WASI. Both longer-run repeat intervals include zero.

Individual cases vary. The largest repeat slowdown on Native was
`sky/atmosphere-blend/global-state` (+3.49%, 1.281 → 1.308 ms).
On WASI it was `projection/globe/atmosphere/atmosphere-blend/base`
(+1.77%, 4.558 → 4.624 ms). First draws of the `zoom` fixture on Native
took 1.97% longer and `interpolate-to-1` on WASI took 1.04% longer.
The counts below refer to the synthetic traces.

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

The largest gains are on zoom, map lighting and large targets. The two
fixed-view controls use the same camera in different processes. In the
original trace Native took about 4.5 microseconds longer on the fixed view.
Results for that case varied across runs. The solid background example
isolates the effect of the sky and should not be extrapolated to a full map.

For each target, all 160 trace frame hashes matched. Full render runs
matched on 1,877 results, 1,476 image hashes and repeat draws, and
1,465 HyAB records. The 11 independent projection snapshots account for
the difference between the image and HyAB counts. No reference images or
thresholds changed.
