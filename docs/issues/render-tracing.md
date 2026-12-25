---
type: Issue
title: Tracing a frame across the renderer and host
status: draft
---

# Tracing a frame across the renderer and host

Why can a late tile delay the final image even when it introduces no new glyph URL? Test whether a host timeline for I/O and frame delivery, optional core counters for work performed and sampling profiles for CPU cost can explain the delay.

## Requirements for every option

Preserve the [Sans-IO core](../decisions/0001-pure-rust-sans-io-core.md) with instrumentation both enabled and disabled. Rendering must work on a single thread in pure Rust. Tracing must also preserve the host's ability to overlap I/O with computation and run independent renders in parallel. The host owns clocks, I/O, scheduling, collection and export. Recording counters must never trigger additional resource queries or require a renderer to wait for a collector.

Both browser Wasm and Cloudflare Workers are required targets. Keep the `wasm32-unknown-unknown` binding usable through its existing C ABI without requiring a DOM, shared memory, extra threads or a high-resolution clock. Both hosts must be able to recover event order, request dependencies and counters. Report unavailable durations as unknown.

## A case the trace should explain

In the Berlin Bright view, suppose three tiles arrive together and a fourth arrives late. Starting glyph requests early can save a network round trip if the first three tiles reveal every required font range. If only the last tile uses a particular font, that request can still determine completion time. A CPU profile alone cannot distinguish these cases.

At `510948d`, [the core](../../crates/core/src/lib.rs) calls `glyph_needs` from `frame_needs` while tiles are outstanding. [The Wasm host](../../packages/ml2drender/src/index.ts) calls `provide` on arrival, then waits for the batch in `runOnce` before asking again in ordinary rendering. Progressive rendering can ask again after invalidation. [The Node native host](../../packages/ml2drender-node/src/index.ts) waits for the batch before providing its responses. These are different places to look for a delay.

The [glyph store](../../crates/core/src/symbol/glyphs.rs) retains the requested code points from each range. A later tile can require more characters from the same URL. Count loader calls, byte reuse and deliveries to the core separately. Suppressing the second delivery can lose glyphs.

In a local progressive replay at `510948d`, delaying tile `14/8803/5374` to 150 ms produced two extra glyph loader calls in each of five runs. Delaying `14/8803/5375` instead produced none in five runs. Neither tile introduced a new glyph URL. The trace showed the repeated calls, but the reason for them remains a hypothesis until the core reports which dependency changed. Use the replay below to test it.

## Host timeline

| Question | Record |
| --- | --- |
| What delayed the image? | Camera input, worker dispatch and receipt, each `needs` call, loader start and completion, `provide`, render, RGBA copy, bitmap creation and canvas submission |
| Which work was shared? | An ID per physical request, links to the frames waiting on it, and separate delivery events per renderer |
| What did the user receive? | Loading and fade flags, invalidation reason, superseded frames, cancellation, failure and completion |
| What did dependency discovery cost? | Time each `needs()` call separately, including any extra check that reevaluates labels after tile arrival. |

An asynchronous request can outlive its initiating frame. Link it to subsequent consumers rather than forcing the whole trace into a tree. A loader promise can include cache lookup, network wait and time waiting for JavaScript to resume. Label that interval accurately. Canvas submission is the last observable step in the demo unless a separate presentation signal is available.

Assign each URL an opaque ID stable within the capture. Give each loader invocation its own attempt ID. Keep URLs, request headers, text, code points and feature properties out of the trace. The [Wasm `renderer_needs` export](../../crates/wasm/src/lib.rs) returns URLs only. Even when the host recognizes a fixture URL, its trace cannot establish why the core requested it again.

## Core counters without a clock

Extract reusable counters and recording sites from the test-only [cache profiler](../../crates/core/src/cache_profile.rs). Compile them for tests and under a default-off Cargo feature. Keep fixture inspection and replay assertions under `cfg(test)`. Start with bucket hits and builds, placement attempts and decoded glyphs. Report deltas per renderer call so two renderers interleaved on one thread cannot mix their counts.

For each `needs()` result, report the resource kind and, for glyphs, the number of distinct code points newly required for that range. Link the result index to the host's opaque resource ID. Compute the delta while merging dependencies, excluding code points already looked up or pending. Repeating an unchanged query before delivery should add zero. Test both growth of an in-flight request and a new request after delivery. A frame total alone cannot explain which resource caused a second delivery.

Preserve the Wasm module's zero imports and `WebAssembly.instantiate(module)`. Let the host read bounded diagnostic data after a call. Report any truncation. Keep serialization outside the timed region.

## CPU profiles and platform limits

- **CPU profiles.** The [distribution profile](../../Cargo.toml) strips function names. Build a separate named module with `CARGO_PROFILE_WASM_STRIP=false cargo build --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm --target-dir target/profile-named`. Check the `name` section and imports, and verify the output against the shipped build. Use the shipped build for baseline timings.
- **Clocks.** Align browser worker time origins. On Cloudflare Workers, [`performance.timeOrigin` is zero](https://developers.cloudflare.com/workers/runtime-apis/web-standards/) and [deployed clocks advance only after I/O](https://developers.cloudflare.com/workers/runtime-apis/performance/). A request interval can include CPU work. Use local or platform CPU profiles for synchronous work. Compare [automatic tracing and custom spans](https://developers.cloudflare.com/workers/observability/traces/custom-spans/) before building an exporter. Check what metadata they capture before enabling them.

## Alternatives outside the initial experiment

**Rust [`tracing`](https://docs.rs/tracing/) is out of scope for this performance investigation.** Revisit its cross-crate context and subscriber ecosystem if Rust users request integration with [OpenTelemetry](https://docs.rs/tracing-opentelemetry/) or another collector. JS, Python and Swift callers would each need binding support to configure a subscriber and retrieve events.

**Timed core phases** would be worth testing only if counters and sampling leave a specific interval unexplained. A host could timestamp phase entry and exit, but synchronous Wasm would need callback imports or separate exports for each phase. Both change the binding contract and add crossing costs. Draining markers after the call recovers order alone.

## First experiment and review questions

Use the same timeline for [incremental preparation](incremental-preparation.md) to check whether work during I/O waits shortens the longest interval without a yield.

- Check that instrumentation preserves the host's scheduling choices. On a single thread, provide one tile while another request is pending and check whether its glyph requests become visible. On a host with parallel workers, render two independent views in separate instances and compare their overlap with instrumentation off and on. Use distinct renderer and frame IDs and check for serialization in the collector.
- Run the same fixture with instrumentation off and on in a browser Worker and Cloudflare Workers. Verify that both hosts can instantiate the module, complete the render and produce identical RGBA and resource requests for the same delivery schedule. Check that the trace remains useful when the clock stays fixed between I/O events. Record local `workerd` and deployed results separately.
- Replay the first 512 × 512 view from the [Berlin trajectory](../../examples/browser/replay/trajectory.ts) with Bright, DPR 1 and fades disabled. Use in-memory fixtures as in the [continuous replay](../measurements/continuous-replay.md). Delay each response by 50 ms. Test the uniform control and each of the four z14 tiles delayed to 100 ms and 150 ms separately. Repeat each condition at least five times. Record actual delivery order and redraw times because scheduling can change the number of repeated requests.
- Compare ordinary rendering, a single extra `needs()` call 4 ms after the first tile delivery if others are pending, and progressive redraws on invalidation at a nominal 60 Hz. Measure the extra call separately. In the early check variant, start glyph transfers immediately and retain their bytes for the ordinary delivery step. Track the first frame with map data and the first complete RGBA image separately.
- **Pass criterion.** Can a reviewer explain the difference between `5374` and `5375` using the timeline and per-request counts alone? Identify whether additional code points required another delivery, whether that delivery reused bytes and whether the next redraw waited on it.
- Compare the unmodified baseline, feature off and feature on. Alternate runs and measure p50/p95, Wasm size and peak memory. Feature off should leave the Wasm output unchanged. Compare final RGBA hashes and resource sequences for identical scheduling. Include both retained buckets and `set_keep_buckets(false)`. Keep timing runs separate from diagnostic captures.
- Before using counts in CI, replay fixed inputs, initial cache state, delivery order, frame times and call sequence. Check that repeated runs give identical counts. Use real-time replays to investigate scheduling separately.
- Should the first exporter remain a development tool, or does a binding need a public hook? What is the smallest correlation contract that survives shared requests, cancellation and worker boundaries? Resolve these questions before committing to an API or an ADR.
