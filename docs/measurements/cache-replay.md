---
type: Measurement
title: "Cache replay"
status: stable
---

# Cache replay

The Cache replay workflow runs on pull requests, weekly and on manual dispatch. PRs use their base SHA. Scheduled and manual runs compare with the same main revision (`47d1f65`) to expose changes that accumulate over several PRs. Both builds use the head fixture with each revision's code and lockfile. When the API changes, measure an overlapping revision before moving the anchor.

The benchmark checks the head against its diagnostic fade state. When the base and head disagree about a pending fade, the summary gives the zero-based frame numbers and affected pair counts in place of the phase and overall deltas. The artifact retains both timings and lists the differences under `lanes[].fadeDifferences`. A mismatch within the same-binary control fails the run.

## Reproduce

Use Node 26 and Rust with the wasm32-unknown-unknown target. Set BASE to a separate checkout. The first two commands also work without a second checkout.

```sh
ML2D_CACHE_TRACE=1 cargo test --locked -p ml2drender --lib cache_replay_matches -- --nocapture
node --test scripts/bench-cache.test.ts
node --no-liftoff --no-wasm-lazy-compilation scripts/bench-cache.ts "$BASE" cache.json
```

The 47 frames use inline GeoJSON, generated glyph data and a 192 by 160 view. They cover a cold frame, repeat, unrelated state, paint change, reset, a pan across 13 tile centers and back, 13 timed frames with a zoom reversal, and five globe views. This small fixture exercises reuse and eviction without a tile server. It cannot predict the frame rate of a production map.

## Read the artifact

- The native test replays still frames from scratch and compares RGBA. For fades the reference also replays the preceding animation and clock. Settled frames must match fresh stills. Warm and state-only frames must reuse layout.
- `trace` records work for each frame of the reused renderer in the head test build. Returning buckets are previously seen identities present again after an absence in the previous snapshot. An immediate replacement under the same identity does not count as a return. The fixture has one source.
- Tracked bytes cover selected owned bucket vector capacities and glyph bitmaps. They exclude allocator overhead, other renderer data and temporary allocations. Wasm linear memory is recorded separately in 64 KiB pages.
- Timed builds exclude test instrumentation. One frame includes setting the view and state, providing local glyphs and drawing. Each replay starts with a fresh renderer. Each target (native release and Wasm SIMD128) uses 20 alternating pairs plus 20 control pairs on the same head binary. Eager Wasm optimization keeps tiering out of the comparison.
- The table gives frame p50, p95 and p99. For each phase, compare the total frame time in each pair and report the median percentage change and the 25th and 75th percentiles of those changes. These percentiles describe the spread of samples. They are not confidence bounds. Use frame indices to link raw timings with the separate work trace. Check the A/A control and sample order before interpreting small shifts. The workflow retains raw JSON for 90 days. Timing deltas are informational. Only test or measurement errors fail the run.
