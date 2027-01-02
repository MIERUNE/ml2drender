---
type: Issue
title: Tile cache memory during pans and edits
status: draft
---

# Tile cache memory during pans and edits

Keep the 48 MiB tile budget for now. One slow request no longer keeps the tiles of every later draw. Each draw in progress still protects its own tiles, so the host limits how many run at once. [Dense Tokyo tiles](../measurements/concurrent-draws.md) needed up to about 1 MiB each, and a limit of 32 kept Wasm memory below 40 MiB.

## What the accounting fix covers

At [`676894f3`](https://github.com/MIERUNE/ml2drender/commit/676894f3cfa18db3def376bbd3e8323a4c2ade31), [`Renderer::evict_over_budget`](../../crates/core/src/lib.rs) could see zero bytes for two cached GeoJSON tiles. CPU circles read the points directly, so no render bucket exposed their cost. Reading a clipped MVT layer above the source's maximum zoom also left the total unchanged.

[#802](https://github.com/MIERUNE/ml2drender/pull/802) includes derived layers and the row positions used for GeoJSON edits in both [`cached_bytes` and `evict_entry`](../../crates/core/src/source.rs). It counts [overzoom layers](../../crates/core/src/tile_resolution.rs) as they are read, without charging each child for its parent. All four [native probes](../measurements/tile-cache-budget.md#active-views-edits-and-shared-layers) passed at `17cae3e7`, including edits with an older query index alive, two point buffers, siblings, an unread layer and exact eviction credits.

## Cache generations

The Wasm host tracks outstanding tickets on each Rust renderer. A slow request on a retired renderer no longer pins tiles on its replacement. The [overlap test](../../packages/ml2drender/tests/shared-instance.ts) delays ticket 1, completes ticket 2 on the same renderer and then expires the TTL. Tickets 3 and 4 on the replacement allow eviction up to their own ticket, while the original draw still finishes with ticket 1. This also isolates overlapping batches with zero TTL.

## Draws that ended

The core used to know only the oldest ticket in progress, so it kept every tile used since. Hosts now also report each draw that finished, failed or was cancelled ([`Renderer::end_ticket`](../../crates/core/src/lib.rs)). A tile stays protected while any draw that needs it is in progress, including a draw that waits for another tile or shares the request. With one request open over 160 later draws, [Wasm memory](../measurements/tile-cache-budget.md#one-stalled-request) stayed at 12.5 MiB instead of reaching 108.7 MiB. A binding that does not report the end of a draw behaves as before.

## What drove the peak before

These results predate `end_ticket`. With the oldest ticket held open, even a zero-byte test budget kept all 12 GeoJSON tiles. Advancing the oldest ticket let the per-source limit reduce the count to eight. The same test budget then kept just the current tile.

In the [Tokyo pan](../measurements/tile-cache-budget.md#peak-wasm-memory-on-a-tokyo-pan), one source peaked at 9.25 MiB in serial execution and 10.50 MiB when the first response waited for eleven later draws. Repeating the geometry across 15 source caches raised those peaks to 69.88 and 97.13 MiB. Resolving the first response after three later draws kept the peak at 70.38 MiB with the same five reloads. This artificial workload shows the effect of ticket lifetime. It gives no general limit on the number of requests a host should start.

## Next checks

1. **Measure the draws in progress.** Replay a real mix of slow, failed and cancelled requests. Log the [tickets in progress](../../packages/ml2drender/src/wasm-backend.ts), bytes they protect and bytes eligible for eviction. Explain any excess over budget by the protected entries. Count tile and bucket rebuilds separately.
2. **Compare host scheduling policies.** In an interactive session, cancel a superseded view only when its result is no longer wanted. Keep shared loads alive for other consumers. For independent tile jobs, compare queuing new work with the current behavior. Measure total time, p95 including the delayed draw, refetches and peak memory together. Match pixels and ordered hits with a fresh renderer and retain queries on the displayed frame until presentation.
3. **Locate live memory.** Repeat with old query results retained and then released. Separate live Wasm allocations, JS buffers, GPU buffers and [source indexing](../measurements/tile-cache-budget.md#geojson-source-indexing) from cache estimates. Linear memory can stay at its peak after the allocations have been freed.

Compare lower tile budgets only if idle, evictable entries account for enough of the peak to justify the extra reloads.
