---
type: Issue
title: Sharing compiled styles across worker threads
status: draft
---

# Sharing compiled styles across worker threads

A static map server that accepts many styles should be able to keep one read-only copy of each compiled style per process and let any idle worker draw with it. This issue asked whether native hosts should share compiled styles across threads, and at what cost to the single-threaded Wasm build. They should: [a pool of 8 workers](../measurements/shared-compiled-styles.md) needed about half the heap and answered its slowest requests 2.4 times faster than with a copy per worker, and Wasm grew by 463 bytes after gzip.

Rust, JavaScript, Node.js and Python have a shareable `CompiledStyle`. Swift is the last one ([#970](https://github.com/MIERUNE/ml2drender/pull/970)). Close this issue once it has landed.

## Why it matters

CPU rendering needs no graphics device, driver or shader pipelines, so a worker's warm state consists mainly of compiled styles and decoded resources. If workers can share that state, a scheduler can send a request to any idle worker. If each worker keeps its own copy, the host must either route each style to particular workers, which leaves others idle when popularity is skewed, or pay for compilation and memory in every worker.

A pool of GPU renderers has a different setup cost, especially where servers have no GPU and need a software implementation such as lavapipe. We have not measured that difference. Treat it as motivation, not as a result.

## What is shared

- [`CompiledStyle`](../../crates/core/src/compiled_style.rs) is `Send + Sync`, which a compile-time assertion checks. Each renderer still owns its resource requests, tiles, buckets, sprites and glyphs.
- [`IsolatedRenderer::from_style`](../../crates/core/src/isolated.rs) builds a renderer that can move between threads from a shared style.
- Sharing a style does not make a render parallel. Each render runs on one thread and the host schedules the work, as [ADR 0001](../decisions/0001-pure-rust-sans-io-core.md) requires.
- Sharing works within a process. Separate processes, Workers isolates and Wasm instances each need their own copy.

## Existing evidence

These measurements use one Wasm instance on one thread. They show what reusing a style saves, not how a native pool scales.

| Workload | Without style reuse | With style reuse |
| --- | ---: | ---: |
| [Americana, one Tokyo tile](../measurements/style-cache.md#tokyo-tile-replay), median | 44.27 ms | 21.28 ms |
| [Liberty, the same tile](../measurements/style-cache.md#tokyo-tile-replay), median | 13.22 ms | 11.47 ms |
| [Random city tiles](../measurements/short-lived-caches.md#time-by-age-of-the-instance), mean of 200 draws, glyphs shared in both | 23.3 ms | 21.3 ms |

Four Americana variants kept 12.98 MiB of live Rust allocations. Copies in every worker would multiply that cost.

## Left alone

Decoded [sprites](../../crates/core/src/sprite.rs) and glyphs stay per renderer. They grow while drawing and would need synchronization. Decoding them again takes 0.35 and 0.03 ms, or 11.6% of a cold render, on Bright tiles of Berlin. Revisit this for Japanese, Chinese or Korean labels, or for styles with large sprites, if it becomes the next bottleneck.

The [record at `28125bad6`](https://github.com/MIERUNE/ml2drender/blob/28125bad6/docs/issues/shared-compiled-styles.md) lists the alternatives and the types that had to change.
