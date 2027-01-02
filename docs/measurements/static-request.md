---
type: Measurement
title: Static map CPU time through PNG encoding
status: stable
---

# Static map CPU time through PNG encoding

On a 512 × 512 Bright view covering parts of four Berlin tiles, sharing compiled styles, decoded sprites and glyphs reduced CPU time through PNG encoding by 20.3% over 30 paired rounds. On a single aligned XYZ tile the reduction was 26.4%. Every request created a new renderer.

## Request timings

Measured on macOS arm64 with Node 26.13.0 and Rust 1.100.1 at `6fa20529`. All modes use `cache.ttlMs: 0`, a warm Wasm instance and local input bytes. Each request creates a fresh Rust renderer. The three modes use no compiled asset reuse, `reuseStyle: true`, or a single `createCache()` shared by requests within a scene. The shared cache retains compiled styles, glyphs and sprites. Vector tiles still go through the decoder on every request.

| Scene | Fresh (ms) | Style (ms) | Shared (ms) | Shared paired reduction | Shared faster |
| --- | ---: | ---: | ---: | ---: | ---: |
| 512 × 512, z14 | 18.035 | 15.201 | 13.812 | 20.3% | 28/30 |
| 1024 × 1024, z15 | 17.987 | 16.405 | 15.070 | 17.1% | 26/30 |
| 512 × 512, XYZ 14/8802/5374 | 8.385 | 7.094 | 6.331 | 26.4% | 28/30 |
| 512 × 512, building layer only | 4.706 | 4.673 | 4.104 | 16.2% | 23/30 |

The two full map views have the same geographic extent. The aligned XYZ tile covers a different area and uses tiled label placement. Its timing cannot isolate the cost of extra source tiles. The building scene keeps the original style's sprite reference. Missing Open Sans Regular and Italic ranges use the fixture's Open Sans Semibold face.

Each timing column reports the median calling-thread CPU time from just before `MapRenderer.init` through `await image.toPng()`. The reduction is the median of the percentage changes within each round. We rotated and reversed the order after warming up all modes for 12 rounds. The script verifies RGBA and PNG bytes against the first result per scene outside the timer. The timings exclude Wasm compilation, network, disk reads, output verification and JS disposal. This measures warmed server requests with a fixed style. A first request cannot assume any cache hits.

For the fresh four-tile map, the separate medians were 0.164 ms for JS initialization, 16.501 ms for `renderView` and 1.038 ms for `toPng`. Rust renderer creation and style compilation happen inside the first draw. Medians need not sum to the median total. Compare modes within a scene because host load and the work triggered by zoom-dependent styles vary.

## Where the time goes

Each column shows the percentage of V8 samples in a separate run of 100 requests. Each sample belongs to one row. The profile includes the driver and renderer disposal. It excludes output comparisons after warmup. Sampling can perturb execution, so use the unprofiled runs for CPU times.

| Stage | Four tiles, fresh | Four tiles, shared | XYZ, fresh |
| --- | ---: | ---: | ---: |
| Renderer creation and style | 8.92 | 0.50 | 14.69 |
| Resource discovery, including glyph planning | 3.98 | 4.06 | 3.59 |
| Resource delivery and decode | 14.76 | 12.67 | 10.39 |
| Fill bucket | 5.07 | 5.96 | 1.84 |
| Fill boundaries and triangulation | 3.51 | 4.05 | 2.51 |
| Fill outlines | 4.07 | 4.79 | 3.69 |
| Remaining fill draw | 9.85 | 11.65 | 9.06 |
| Line bucket and tessellation | 5.99 | 6.28 | 4.35 |
| Remaining line draw | 9.84 | 11.72 | 13.87 |
| Symbol layout | 7.95 | 9.52 | 4.73 |
| Symbol placement | 1.29 | 1.93 | 0.95 |
| Symbol draw | 4.73 | 5.62 | 5.26 |
| Other rendering | 2.29 | 3.04 | 2.13 |
| Renderer teardown | 3.72 | 2.53 | 3.22 |
| PNG encoding inside Wasm | 6.06 | 7.41 | 8.90 |
| Host and other calls | 7.95 | 8.27 | 10.81 |

On the four-tile map, renderer creation and style work fell from 8.92% of samples to 0.50% with sharing. The four fill rows together accounted for 26.45% of the shared profile. On the fresh XYZ tile, line work (18.22%) and fill work (17.10%) had similar shares.

The optional detail report counts overlapping call paths. On the fresh four-tile map, segment rasterization appeared in 7.25% of samples, path loading in 3.68% and line tessellation in 1.12%. Inlining hides some work. These percentages overlap with the stage totals and cannot be added to them.

## Reproduce

Use a checkout with the scripts, JS dependencies and upstream render fixtures installed. Run at the repository root. Choose new output filenames for each run. The named build keeps the Wasm name section for profiling.

```sh
pnpm build:wasm
node scripts/bench-static.ts --samples 30 --json times.json

CARGO_PROFILE_WASM_STRIP=none cargo rustc --locked -p ml2drender-wasm \
  --target wasm32-unknown-unknown --profile wasm -- \
  -C link-arg=--strip-debug -C link-arg=--compress-relocations
wasm=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
node scripts/bench-static.ts --wasm "$wasm" --scene map --mode fresh --samples 100 --profile map.cpuprofile
node scripts/bench-static.ts --wasm "$wasm" --scene xyz --mode fresh --samples 100 --profile xyz.cpuprofile
node scripts/bench-static.ts --wasm "$wasm" --scene map --mode shared --samples 100 --profile shared.cpuprofile
node scripts/bench-static-profile.ts map.cpuprofile
node scripts/bench-static-profile.ts map.cpuprofile --detail
```

For ordinary timings the default Wasm file is the output of `pnpm build:wasm`. The profiler uses a 150 µs requested sampling interval. The grouping script recognizes Rust v0 names from this build. Inspect unmatched frames and adjust the rules if names or inlining change.
