---
type: Measurement
title: Native worker-pool scaling with shared compiled styles
status: stable
---

# Native worker-pool scaling with shared compiled styles

Sharing one `Arc<CompiledStyle>` per style across native worker threads (`IsolatedRenderer::from_style`) outperforms both per-worker compilation and style-pinned routing on a skewed multi-style workload. At eight workers across 32 Bright-v9 variants, sharing cut peak pool heap by 46.6% and retained style heap by 72.5% versus compiling per worker, while raising saturated throughput per core by 3.24× and cutting open-loop end-to-end p99 latency by 70.4× versus routing requests by style.

## Setup and method

Measured on Apple M4 Pro (8 performance cores, 4 efficiency cores, macOS arm64) using [shared_style_pool](../../crates/core/examples/shared_style_pool.rs) at revision `d4f2872dc` (PR #945, where `CompiledStyle` is `Send + Sync`). All 32 styles are distinct Bright-v9 variants (99 KiB JSON each, distinct background color) rendering 320 skewed 512 px Berlin z14/z15 XYZ tiles (40% style 0, 15% style 1, 10% style 2, 5% style 3, and 30% round-robin across the remaining 28 styles so every style is exercised). All tiles, sprites and glyph PBFs are preloaded from `fixtures/render/assets/` into an in-memory map to exclude network and disk I/O.

Each worker draws each request with a fresh `IsolatedRenderer::from_style` and `set_keep_buckets(false)`. Three pool strategies are compared across 1, 2, 4 and 8 workers:

- `shared`: one `OnceLock<Arc<CompiledStyle>>` slot per style shared across the process; any idle worker pulls from a single queue.
- `per-worker`: each worker compiles and caches its own `HashMap<usize, CompiledStyle>` while pulling from the single queue.
- `routed`: requests are pinned to `worker = style_id % workers`, so each style is compiled once on its owning worker.

Timing runs disable the counting allocator via a read-only `AtomicBool` fast path to avoid cross-core atomic contention, run one warmup batch, and take the median of five repeats with rotating strategy order. A separate memory pass enables the counting allocator to record peak pool heap above the preloaded fixture baseline and retained heap at a worker barrier before thread-local style caches are dropped. Every strategy, worker count and arrival test verified an identical FNV-1a RGBA checksum (`64b2631069a0d736`) across all 320 tiles.

## Saturated pool throughput and memory

All 320 requests start queued at `t = 0`. Times are medians across five repeats; peak and retained heap come from the dedicated counting pass.

| Mode | Workers | Tiles/s/core | Total (ms) | First img (ms) | Svc p50 (ms) | Svc p99 (ms) | Peak pool heap (MiB) | Retained heap (MiB) | Compiles |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| shared | 1 | 218.6 | 1464.1 | 8.17 | 4.44 | 8.57 | 13.70 | 11.05 | 32 |
| per-worker | 1 | 209.2 | 1529.3 | 5.63 | 4.48 | 8.74 | 13.70 | 11.05 | 32 |
| routed | 1 | 224.3 | 1426.6 | 7.02 | 4.28 | 7.51 | 13.71 | 11.04 | 32 |
| shared | 2 | 144.4 | 1107.8 | 7.00 | 4.87 | 29.04 | 16.13 | 11.05 | 32 |
| per-worker | 2 | 142.5 | 1122.9 | 7.54 | 4.63 | 30.61 | 24.57 | 19.63 | 57 |
| routed | 2 | 114.8 | 1393.3 | 6.97 | 4.68 | 26.36 | 16.10 | 11.04 | 32 |
| shared | 4 | 120.3 | 665.0 | 6.97 | 4.85 | 53.68 | 21.08 | 11.05 | 32 |
| per-worker | 4 | 98.2 | 815.0 | 6.47 | 5.02 | 54.58 | 38.56 | 29.62 | 86 |
| routed | 4 | 74.0 | 1081.3 | 6.34 | 4.60 | 28.10 | 19.74 | 11.04 | 32 |
| shared | 8 | 88.4 | 452.5 | 7.13 | 5.18 | 63.29 | 29.50 | 11.05 | 32 |
| per-worker | 8 | 83.1 | 481.1 | 5.94 | 5.19 | 78.28 | 55.23 | 40.24 | 117 |
| routed | 8 | 27.3 | 1465.7 | 7.05 | 4.74 | 47.71 | 27.16 | 11.04 | 32 |

In `shared` mode, retained style memory stays flat at 11.05 MiB (~353 KiB per Bright-v9 style once lazy property plans populate) regardless of worker count, and each style compiles exactly once. In `per-worker` mode, 320 requests already trigger 117 compiles and 40.24 MiB of retained heap at 8 workers (and grow toward 8×, ~88 MiB, as every worker encounters every style). In `routed` mode, worker 0 receives style 0 plus every `style_id % 8 == 0` style (>40% of total traffic), idling the other seven workers and collapsing 8-worker throughput from 88.4 to 27.3 tiles/s/core.

An isolated 8-worker check on a single precompiled, plan-warmed style (100% style 0, 7 paired repeats) showed no measurable `Arc` reference-count contention: median wall time was 444.1 ms for one shared `Arc<CompiledStyle>` versus 450.1 ms for eight private copies.

## Open-loop paced arrival

To measure client-observed queuing latency under skewed load, the same 320 requests arrive across 8 workers at a steady 424 req/s (~60% of 8-worker `shared` capacity). Latency is measured from enqueue to completion (`queue wait + compile + render`, median of 5 repeats).

| Mode | E2E p50 (ms) | E2E p99 (ms) | First img (ms) |
| --- | ---: | ---: | ---: |
| shared | 5.78 | 17.17 | 8.18 |
| per-worker | 5.94 | 41.33 | 7.88 |
| routed | 31.36 | 1209.04 | 7.08 |

Sharing keeps open-loop p99 latency at 17.17 ms. Per-worker compilation raises p99 to 41.33 ms (2.41×) due to cold-start recompilations on newly hit workers. Routing by style overloads worker 0 above single-core capacity and pushes p99 to 1209.04 ms (70.4×), growing with burst duration.

## Warm-up breakdown for sprites and glyphs

Single-thread breakdown on Bright-v9 and 512 px Berlin z14 tiles (median of 15 runs) checks whether decoded sprites and glyphs dominate remaining warm-up cost after compiled styles are shared.

| Phase | Time (ms) | Notes |
| --- | ---: | --- |
| `CompiledStyle::compile_fixed` | 0.62 | Retained heap: 282.3 KiB before first render |
| Fresh `IsolatedRenderer::from_style` total (tile A) | 3.28 | Includes sprite, glyph, tile and render |
| `provide` sprite (JSON + PNG) | 0.35 | Re-decoded per fresh renderer (10.7% of cold tile) |
| `provide` glyphs (SDF PBF) | 0.03 | Re-decoded per fresh renderer (0.9% of cold tile) |
| `provide` vector tile (MVT) | 0.43 | Per-tile MVT decode (13.1%) |
| `render_retaining(0)` | 2.34 | Bucket build, layout and rasterize (71.3%) |
| Warm `IsolatedRenderer` second distinct tile (tile B) | 3.24 | Extra retained heap (sprites, glyphs and 2 cached MVT tiles): 1785.1 KiB |
| `provide` extra glyphs | 0.02 | Only new glyph ranges |
| `provide` vector tile (MVT) | 0.44 | Per-tile MVT decode |
| `render_retaining(0)` | 2.67 | Bucket build, layout and rasterize |

On Bright-v9 Berlin tiles, re-decoding sprites (0.35 ms) and glyphs (0.03 ms) represents 11.6% of a cold render, so sharing decoded sprites and glyphs is not urgent for this workload. Workloads with CJK glyph sets (dozens of glyph ranges per tile) or larger 2× sprite sheets can still be evaluated separately; see [Memory budgets for compiled Wasm styles](style-cache.md) for single-thread Tokyo glyph reuse measurements.

## Reproduction and limits

Run from a checkout with `fixtures/render/assets/` populated (`pnpm fixtures`):

```sh
cargo run --release --locked -p ml2drender --example shared_style_pool -- 32 320 5
```

This benchmark uses Bright-v9 (99 KiB JSON, ~353 KiB compiled after first render) and local in-memory assets. Heavier styles such as Americana (~3.25 MiB live Rust allocations per compiled style in [style-cache.md](style-cache.md)) multiply per-worker compilation time and memory savings further. Results on Apple M4 Pro reflect mixed P-core/E-core scheduling under macOS and exclude host HTTP latency, tile caching across draws and PNG/WebP encoding.
