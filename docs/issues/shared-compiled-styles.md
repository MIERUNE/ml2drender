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

The following comes from reading `125439c0`.

- [`CompiledStyle`](../../crates/core/src/compiled_style.rs) is documented as reusable by multiple renderers on the same thread. It holds the style in an `Rc`.
- The [Wasm binding](../../crates/wasm/src/lib.rs) keeps compiled styles behind handles. The [Node](../../crates/napi/src/lib.rs), [Python](../../crates/python/src/lib.rs) and [Swift](../../crates/apple/src/lib.rs) bindings only build renderers from JSON.
- The Node and Python bindings move renderers between threads through [`IsolatedRenderer`](../../crates/core/src/isolated.rs). Its `unsafe impl Send` relies on each renderer owning a private graph of `Rc` and `RefCell` values. Passing it an `Rc`-based compiled style shared with another renderer would break that argument.
- ml-style-vm [allows compiled expressions and filter plans to be shared across threads](https://github.com/MIERUNE/ml-style-vm/blob/main/docs/usage.md). The known obstacles are in how the renderer wraps them.

Sharing a style does not make a render parallel. Each render still runs on one thread and the host still schedules the work, as [ADR 0001](../decisions/0001-pure-rust-sans-io-core.md) requires.

## Existing evidence

These measurements use one Wasm instance on one thread. They show what reusing a style saves, not how a native pool scales.

| Workload | Without style reuse | With style reuse |
| --- | ---: | ---: |
| [Americana, one Tokyo tile](../measurements/style-cache.md#tokyo-tile-replay), median | 44.27 ms | 21.28 ms |
| [Liberty, the same tile](../measurements/style-cache.md#tokyo-tile-replay), median | 13.22 ms | 11.47 ms |
| [Random city tiles](../measurements/short-lived-caches.md#time-by-age-of-the-instance), mean of 200 draws, glyphs shared in both | 23.3 ms | 21.3 ms |

Four Americana variants kept 12.98 MiB of live Rust allocations. Copies in every worker would multiply that cost.

## Known obstacles

This list comes from reading the types. A compiler check may find more.

- **Lazy plans:** each layer in [`style/mod.rs`](../../crates/core/src/style/mod.rs) has seven `OnceCell<Rc<PropertyPlan>>` slots filled during drawing, and four more in builds with WebGPU. They need `OnceLock` or eager compilation.
- **Shared style data:** filters, font faces, promoted IDs, projection, light, terrain and atmosphere use `Rc`, as do the maps in [`source_filters.rs`](../../crates/core/src/source_filters.rs).
- **Sources:** [`CompiledSource`](../../crates/core/src/source.rs) holds attribution, layer requirements, TileJSON settings and inline GeoJSON through `Rc`. The [GeoJSON index](../../crates/core/src/geojson.rs) shares its features and bounds the same way.
- **Edits:** a renderer that edits its style must copy what it changes and leave other renderers' snapshot intact.
- **Decoded resources:** [sprites](../../crates/core/src/sprite.rs) use `Rc`, `OnceCell` and `Cell`. Sharing sprites and glyphs is a separate step because these caches grow while drawing and would need synchronization.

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

1. Add a compile-time assertion that `CompiledStyle` is `Send + Sync` on an experimental branch and record every type the compiler rejects.
2. Convert only the compiled style, leaving glyph and sprite caches per worker. Confirm that images match and compare Wasm speed and size with the baseline.
3. Benchmark a native pool with 1, 2, 4 and 8 workers, many styles and skewed popularity. Compare one shared copy drawn by any idle worker, one copy per worker, and requests routed by style. Report tiles per second per core, p50 and p99 latency, total memory and time to the first image after startup.

Adopt sharing if it improves p99 latency or total memory in the mixed-style pool without a measurable Wasm regression. Consider decoded glyphs and sprites next only if the benchmark shows that they dominate the remaining warm-up cost or memory. A new glyph can still make a draw wait for the host even when every style is shared.
