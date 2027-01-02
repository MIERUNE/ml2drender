---
type: Issue
title: Sharing compiled styles across worker threads
status: draft
---

# Sharing compiled styles across worker threads

A static map server that accepts many styles should be able to keep one read-only copy of each compiled style per process and let any idle worker draw with it. Today a compiled style stays on the thread that created it, and the Node, Python and Swift bindings compile the style again for every renderer. This issue asks whether native hosts should share compiled styles across threads, and at what cost to the single-threaded Wasm build.

## Why it matters

CPU rendering needs no graphics device, driver or shader pipelines, so a worker's warm state consists mainly of compiled styles and decoded resources. If workers can share that state, a scheduler can send a request to any idle worker. If each worker keeps its own copy, the host must either route each style to particular workers, which leaves others idle when popularity is skewed, or pay for compilation and memory in every worker.

A pool of GPU renderers has a different setup cost, especially where servers have no GPU and need a software implementation such as lavapipe. We have not measured that difference. Treat it as motivation, not as a result.

## What happens today

Since making [`CompiledStyle`](../../crates/core/src/compiled_style.rs) `Send + Sync`:

- [`CompiledStyle`](../../crates/core/src/compiled_style.rs) is `Send + Sync` (verified by a compile-time assertion) and can be shared across renderers and threads. Each renderer still owns its resource requests, tiles, buckets and per-renderer atmosphere ray cache.
- [`IsolatedRenderer::from_style`](../../crates/core/src/isolated.rs) builds a standalone `Send` renderer from a shared `CompiledStyle` while keeping all renderer-private `Rc`/`RefCell` state isolated.
- The [Wasm binding](../../crates/wasm/src/lib.rs) keeps compiled styles behind handles. Exposing shared compiled style handles in the [Node](../../crates/napi/src/lib.rs), [Python](../../crates/python/src/lib.rs) and [Swift](../../crates/apple/src/lib.rs) bindings is the next implementation step now that the native pool benchmark below meets the adoption criteria.
- ml-style-vm [allows compiled expressions and filter plans to be shared across threads](https://github.com/MIERUNE/ml-style-vm/blob/main/docs/usage.md).

Sharing a style does not make a render parallel. Each render still runs on one thread and the host still schedules the work, as [ADR 0001](../decisions/0001-pure-rust-sans-io-core.md) requires.

## Existing evidence

These measurements use one Wasm instance on one thread. They show what reusing a style saves, not how a native pool scales.

| Workload | Without style reuse | With style reuse |
| --- | ---: | ---: |
| [Americana, one Tokyo tile](../measurements/style-cache.md#tokyo-tile-replay), median | 44.27 ms | 21.28 ms |
| [Liberty, the same tile](../measurements/style-cache.md#tokyo-tile-replay), median | 13.22 ms | 11.47 ms |
| [Random city tiles](../measurements/short-lived-caches.md#time-by-age-of-the-instance), mean of 200 draws, glyphs shared in both | 23.3 ms | 21.3 ms |

Four Americana variants kept 12.98 MiB of live Rust allocations. Copies in every worker would multiply that cost.

## Resolved and remaining obstacles

The compiler check on `CompiledStyle` (with `--all-features`) confirmed that the non-`Send`/`Sync` types were limited to `Rc`/`OnceCell` wrappers inside `Style`, `Layer`, `SourceFilters`, `CompiledSource`, `GeoJsonIndex`, `image::Texture::mips`, `LocalGlyphs`, and `Atmosphere::rays` (`RefCell<RayCache>`). Converting the shared style/source graph to `Arc`/`OnceLock` and moving `RayCache` onto `Renderer` resolved all style-sharing obstacles with `+1,751 B` raw (`+463 B` gzip) on the Wasm build and no measurable Wasm rendering regression across paired `bench.ts` runs.

- **Decoded resources:** [sprites](../../crates/core/src/sprite.rs) use `Rc`, `OnceCell` and `Cell`, and glyph caches remain per renderer. Sharing sprites and glyphs is a separate step because these caches grow while drawing and would need synchronization.

## Alternatives

| Approach | Benefit | Cost |
| --- | --- | --- |
| Make `CompiledStyle` `Send + Sync` | One copy per process and any idle worker can draw | `Arc` and `OnceLock` throughout, with a possible cost in speed and size for Wasm |
| Choose `Rc` or `Arc` per target through an alias | Leaves the Wasm build unchanged | Two configurations to test |
| Expose same-thread style handles in the native bindings | Smallest change to the core | Copies in every worker, routing by style, and an unsafe boundary that must be redesigned |
| Keep the current design and let hosts pool renderers by style | No change | Uneven load and more memory as the number of styles grows |

Start with the first approach. Use the alias only if the Wasm build measurably regresses.

Sharing works within a process. Separate processes, Workers isolates and Wasm instances each still need their own copy.

## Next check

1. ~~Add a compile-time assertion that `CompiledStyle` is `Send + Sync` on an experimental branch and record every type the compiler rejects.~~ Done.
2. ~~Convert only the compiled style, leaving glyph and sprite caches per worker. Confirm that images match and compare Wasm speed and size with the baseline.~~ Done: RGBA matched across all tested cases, Wasm size changed by `+1,751 B` raw (`+463 B` gzip), and paired Wasm benchmarks showed no regression.
3. ~~Benchmark a native pool with 1, 2, 4 and 8 workers, many styles and skewed popularity using `IsolatedRenderer::from_style`. Compare one shared copy drawn by any idle worker, one copy per worker, and requests routed by style. Report tiles per second per core, p50 and p99 latency, total memory and time to the first image after startup.~~ Done in [Native worker-pool scaling with shared compiled styles](../measurements/shared-compiled-styles.md): at 8 workers across 32 Bright-v9 styles (40% hot style), sharing cut peak pool heap by 46.6% (`55.23 → 29.50 MiB`), retained style heap by 72.5% (`40.24 → 11.05 MiB`), and open-loop E2E p99 latency by 2.41× (`41.33 → 17.17 ms`) versus per-worker copies, while delivering 3.24× higher saturated throughput/core and 70.4× lower open-loop p99 (`1209.04 → 17.17 ms`) versus style routing, with identical RGBA across every run.
4. Expose shared `CompiledStyle` handles in the [Node](../../crates/napi/src/lib.rs), [Python](../../crates/python/src/lib.rs) and [Swift](../../crates/apple/src/lib.rs) bindings so native hosts can compile a style once per process and draw from any worker thread.

Sharing compiled styles meets the adoption criteria without a measurable Wasm regression. On Bright-v9 Berlin tiles, re-decoding sprites (0.35 ms) and glyphs (0.03 ms) accounts for 11.6% of a cold render, so keep decoded glyphs and sprites per renderer for now and revisit them only for CJK or heavy-sprite workloads if they become the next bottleneck. A new glyph can still make a draw wait for the host even when every style is shared.
