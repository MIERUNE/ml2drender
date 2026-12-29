---
type: ADR
title: "ADR 0001. Keep the rendering core portable with pure Rust and Sans-IO"
status: stable
---

# ADR 0001. Keep the rendering core portable with pure Rust and Sans-IO

Accepted on 2026-12-25

## Context

A tile server can supply bytes from a local archive. A browser can fetch the same tile over HTTP. Both should be able to draw it without a GPU, a system font installation or a native graphics library. Resource discovery depends on the data itself. A vector tile can reveal a label whose glyph range was unknown when the style was loaded.

## Decision

Keep the core in pure Rust, free of C and other native FFI dependencies, and build it for `wasm32-unknown-unknown`. Each render runs on a single thread. Hosts can schedule independent renders concurrently. The host owns file and network access, scheduling and clocks. The core identifies missing resources through `needs()` and accepts bytes or a missing response through `provide()`. Hosts repeat this exchange as dependencies become known. A response belongs to the request that produced it, even when the view has changed.

The host owns resource acquisition and retry policy. The renderer must allow recovery from transient failures without imposing a retry schedule or requiring an unrelated state change. The host decides how to fetch and reuse response bytes. The renderer can retain decoded tiles, glyphs and drawing buckets because it knows which changes invalidate them. [ADR 0004](0004-reactivity.md) discusses retention across session updates.

## Alternatives and consequences

Embedding an HTTP client or an async runtime would couple rendering to a particular host. Delegating the default path to a GPU would exclude headless environments. The current software rasterizer gives the core control over coverage, blending and quantization under [ADR 0002](0002-gl-js-compatible-rendering.md). An [additional output backend](../issues/rendering-backends.md) can coexist with this path.

For a new core dependency, check the Wasm build and its transitive native requirements. For a resource change, replay delayed and missing responses across a view change and compare the completed image with a fresh render. Use [cache replay](../measurements/cache-replay.md) to check the cost of keeping decoded data.
