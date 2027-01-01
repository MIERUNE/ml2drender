---
type: Measurement
title: Direct file output in Wasm and a local Worker
status: stable
---

# Direct file output in Wasm and a local Worker

The [example Worker](../../examples/cloudflare-workers/README.md) returns a PNG or WebP file. With `renderEncoded()`, Wasm can release a disposable renderer while keeping its output pixels, encode from those pixels and return the file. A 2048 × 2048 RGBA image would occupy 16 MiB in JavaScript. Skipping that intermediate image did not lower the measured Wasm memory peak. The JavaScript heap was not measured.

These measurements come from the prototype based on `e4fa3616`. The first experiment changes the output path. The second keeps direct output and varies which resources survive a request.

## One file

On macOS 26.3 arm64, Node 26.13.0 and Rust 1.100.1, both paths used the same optimized Wasm build from `e4fa3616`. Each path had its own instance. Every sample started a fresh renderer with zero TTL and ended with an owned file. [bench-encoded.ts](../../scripts/bench-encoded.ts) measured CPU time on the calling thread, excluding module compilation, disk I/O and disposal. Five warm-up pairs populated the in-memory loader. Each process then alternated the order for 40 pairs per case. All files matched byte for byte.

Bright v9 used the GL JS fixtures at `e99b5baab06c25354812490f9565ebd97b0dd8cf`. XYZ used 14/8803/5375 at 512 CSS px and pixel ratios 1, 2 and 4. The 1200 × 630 preview used a 600 × 315 CSS px camera at ratio 2 on the corner of four Berlin tiles. The loader used the available 1× sprites and the Semibold/Bold glyph stack for the missing Regular and Italic stacks.

Times are medians from run 1 in milliseconds. Changes are medians of paired time ratios from two independent processes. Negative values favor direct output. The last column shows the Wasm linear memory high-water mark, identical for both paths in both runs.

| File | RGBA then encode | Direct | Change 1 | Change 2 | MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| 512² PNG | 6.50 | 6.29 | −3.6% | −1.7% | 5.06 |
| 512² WebP | 6.70 | 6.70 | −0.4% | −1.4% | 5.06 |
| 512² JPEG 85 | 7.44 | 7.40 | −0.5% | −0.8% | 5.06 |
| 1024² PNG | 10.43 | 10.02 | −4.5% | −2.4% | 8.56 |
| 1024² WebP | 11.56 | 11.46 | −2.1% | −1.3% | 8.56 |
| 1024² JPEG 85 | 15.75 | 15.37 | −3.5% | −1.9% | 8.56 |
| 2048² PNG | 24.92 | 23.83 | −3.9% | −5.0% | 23.56 |
| 2048² WebP | 26.79 | 25.62 | −3.7% | −4.2% | 23.56 |
| 2048² JPEG 85 | 42.30 | 41.00 | −2.8% | −1.9% | 23.56 |
| Preview PNG | 10.36 | 10.20 | −1.4% | −0.5% | 8.94 |
| Preview WebP | 10.94 | 10.70 | −1.9% | −2.3% | 8.94 |
| Preview JPEG 85 | 13.23 | 13.13 | −0.6% | −1.8% | 8.94 |

## Local HTTP responses

[The client](static-worker.mjs) sent serial requests to two local workerd processes under Wrangler 4.174.0. The reference used the Worker at `e4fa3616`. The candidate used direct output. Each had a separate loopback upstream with the same synthetic point, glyphs, sprite and DEM. All artificial delays were zero. Each case alternated order for six warm-up and 40 timed pairs. The second run reversed the startup order of the two processes. All response bodies matched, including warm-ups.

The client clock includes the time to read the entire response. Times below are p50 / p95 in milliseconds for run 1. The memory column includes earlier requests in the same instance. It excludes the host. The 1024² WebP case was faster in 30 and 32 of 40 pairs. For the preview, even the direction of the change varied. The observed savings in CPU time on the Berlin fixture do not predict latency on a deployed Worker.

| Request | Reference | Direct | Change 1 | Change 2 | MiB, both |
| --- | ---: | ---: | ---: | ---: | ---: |
| 512² tile PNG | 9.66 / 10.75 | 9.65 / 10.57 | −1.0% | −1.0% | 3.13 |
| 1024² tile WebP | 18.47 / 19.22 | 18.15 / 18.92 | −1.9% | −2.0% | 7.19 |
| 1200 × 630 camera PNG | 16.12 / 17.14 | 15.98 / 16.90 | +0.3% | −1.8% | 7.19 |
| 2048² rotated box PNG | 64.98 / 67.43 | 65.31 / 66.89 | −0.4% | −0.5% | 28.63 |

## Sharing across 100 files

The series uses direct PNG output throughout. Each batch starts with a fresh Wasm instance and draws 50 different centers in a 10 × 5 grid over the same Berlin tiles, alternating Bright and Basic at each center. Each of the 100 images uses a new renderer. The comparison enables an existing `createCache()` with default budgets for one batch. An untimed batch populates the loader and supplies reference files. Both variants matched all 100 files in all 16 pairs across two processes.

The table reports medians over eight pairs per process. Each total sums the CPU time of the 100 requests. Each p95 is computed within a batch before taking the median across batches. The first file includes instance creation from a compiled module in a warmed Node process. It excludes process startup, module compilation and cache construction.

| Run | First file, ms | Total, ms | Per-file p95, ms | Paired total change | Wasm MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 8.00 → 8.32 | 680.3 → 584.5 | 9.79 → 8.42 | −13.7% | 8.94 → 11.13 |
| 2 | 7.95 → 8.03 | 679.1 → 566.4 | 9.84 → 8.21 | −16.1% | 8.94 → 11.13 |

Sharing reduced total CPU in all pairs and increased linear memory by 2.19 MiB. The first file had no prior assets to reuse. These nearby views and fixed styles favor sharing. The static route in this experiment disabled style and sprite reuse. The shared-cache batch models a fixed set of assets, including stable sprite bytes at each URL. See the [random city study](short-lived-caches.md) for a broader distribution of glyphs and the effects of overlapping requests.

## Reproduction

With workspace dependencies and render fixtures available, run each benchmark twice in a new Node process from the repository root.

```sh
pnpm build:wasm
node --no-liftoff scripts/bench-encoded.ts 40
node --no-liftoff scripts/bench-encoded.ts 8 --series
```

For the HTTP comparison use two checkouts with dependencies installed, the reference at `e4fa3616` and this revision. Use the same Wasm file in both. From each checkout's root start a local Worker in a different terminal, substituting port 8788 for the candidate. Run the client from this revision in a third terminal. The local harness uses generated fixtures and needs no external service.

```sh
PORT=8787 TILES_MS=0 DEM_MS=0 GLYPHS_MS=0 SPRITES_MS=0 pnpm --filter demo-workers dev
```

```sh
node docs/measurements/static-worker.mjs 8787 8788 40
```
