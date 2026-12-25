---
type: Issue
title: Incremental preparation before rendering
status: draft
---

# Incremental preparation before rendering

Can a host shorten the longest uninterrupted call by doing a little preparation while it waits for resources? Try one private operation before adding a public scheduling API. **The host decides when to start and when to yield. The core decides what is ready and in which order it can run.**

## What the Berlin timings suggest

A local benchmark on a Mac using the first [Berlin view](../measurements/continuous-replay.md) reported these Wasm timings at `510948d` and DPR 1. Values are medians over 17 runs in milliseconds. The redraw moved the camera by about half a pixel. The raw samples were not retained, so treat these as preliminary observations.

| Style and size | `needs` | Total `provide` | Longest `provide` | First `render` | Redraw | Difference |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Bright 512² | 0.35 | 1.58 | 0.33 | 3.53 | 1.76 | 1.77 |
| Bright 1024² | 0.35 | 1.57 | 0.33 | 7.96 | 5.81 | 2.15 |
| Basic 512² | 0.19 | 1.47 | 0.31 | 1.51 | 0.54 | 0.97 |
| Basic 1024² | 0.22 | 1.53 | 0.33 | 3.52 | 1.92 | 1.60 |

The difference between medians ranges from 27% to 64% of the first render. It mixes bucket construction with other first-use costs and a change of view. Only a direct experiment can tell how much work can move earlier. Bright at 1024² still spent 5.81 ms redrawing with warm caches.

A follow-up in Berlin at 512² and DPR 1 isolated one layer type at a time. The reported estimates of first-use cost are medians over 40 runs. A second series gave similar results.

| Layer type | Bright (ms) | Basic (ms) |
| --- | ---: | ---: |
| Fill | 0.72 | 0.73 |
| Line | 0.38 | 0.20 |
| Symbol | 0.36 | 0.07 |

Fill and line together account for about 75% of the three isolated estimates for Bright (1.10 of 1.46 ms) and 93% for Basic (0.93 of 1.00 ms). These shares apply only to the sum of the separate runs. They do not predict savings for the full style. Fill and line geometry can be prepared while glyphs are in flight, making them the first candidates for Berlin.

At `510948d`, [`provide_resource`](../../crates/core/src/lib.rs) already calls `mvt::decode_selected` as each vector tile arrives. Leave decode there for the first experiment. Measure it again on dense tiles before deciding whether it needs a separate step.

## Proposed private experiment

```rust
/// Do one ready unit of preparation for the current view.
/// Return true if work was done, false if nothing is ready now.
fn prepare_next(&mut self) -> bool;
```

- Start with fill or line geometry for one visible tile and one group of layers sharing layout. Keep this granularity internal. Reuse the existing [bucket keys and geometry checks](../../crates/core/src/render/mod.rs), including projection and globe constraints. Preserve lazy triangulation where drawing can skip it.
- A host may call the operation zero or more times. It checks its own deadline between calls and can time each step without a phase callback. A step runs to completion and can exceed the remaining budget. Keep clocks, I/O and asynchronous control in the host as required by [ADR 0001](../decisions/0001-pure-rust-sans-io-core.md).
- Multiple renders can share a Wasm core. After every yield or resource wait, the [Wasm host](../../packages/ml2drender/src/index.ts) must restore the resuming render's context just as it does before `needs()`. Check for cancellation, restore the view, apply state if supplied, set the export source and reapply the original ticket. Call `prepare_next()` before yielding again.
- A `false` result ends the current preparation loop. Outstanding resources may still be needed. Continue to use `needs()` and `provide()` for discovery and delivery. Newly arrived data can make more work ready. Once resources are resolved, `render()` completes all remaining work even if the host skipped preparation.
- Return `false` without building anything under [`set_keep_buckets(false)`](../../crates/core/src/lib.rs). One-shot rendering releases fill and line buckets after the last layer that uses them. Preparing them all up front would extend their lifetimes and risk raising the [Wasm memory peak](../measurements/retained-buckets.md).
- Symbol buckets can become candidates once the required glyphs and sprites are available. Keep cross-tile placement, fade history and compositing in frame order. Recheck validity after camera moves, source replacement and eviction between calls. Follow the [session consistency proposal](../decisions/0004-reactivity.md) and count prepared work that goes unused.

## Why skip a general work queue?

With `next_work()` followed by `execute(work)`, the core still picks the order. Exposing bucket IDs would make cache internals part of the binding contract. Resource acquisition already has a separate host interface.

Steps borrowing `&mut Renderer` can yield between calls but cannot run simultaneously on that renderer. Hosts can run independent renderers in parallel today. Moving preparation for a single frame to another worker would require independent inputs and results, such as tile bytes and immutable style inputs in, prepared geometry out. The current `TileBuckets` uses `Rc` and `RefCell`. Evaluate transfer costs, duplicated memory and stale results separately if a worker experiment becomes worthwhile.

## First experiment and stopping conditions

1. Replay Bright and Basic in Berlin and a dense urban OpenMapTiles view at z14. Pin the commit, tile data, viewport, DPR, delivery schedule and frame times. Compare ordinary rendering while waiting for all resources with progressive rendering, where intermediate draws may already build the same buckets. Include pan and zoom while data arrives.
2. First measure fill, line and symbol costs separately for each view. Use the [host timeline and sampling profiles](render-tracing.md) to separate decode, bucket construction, placement and rasterization. If symbols dominate first-use work on dense tiles, reassess which symbol preparation can run before the final draw. A weak result for fill and line alone cannot settle that case.
3. Alternate baseline and preparation runs for each workload. Test no steps, partial preparation and preparation until nothing is ready. Interleave two renders on one Wasm core (A yields, B changes the view and state, A resumes). Verify that A prepares its own tiles under its original ticket. Check exact settled RGBA and picking against fresh renders and replay animations with identical timed inputs.
4. Report the maximum duration of each call type, including the final `render()`, and the longest interval without yielding to the host event loop. Several consecutive calls can still block an input event. Measure time to complete RGBA, p50 and p95 input-to-canvas latency, missed frame budgets, total CPU time and wasted builds. Compare `wasm32-unknown-unknown` binary size and uninstrumented speed with preparation unused.
5. Measure peak Wasm linear memory in fresh instances for each retention policy against its own baseline. With `set_keep_buckets(true)`, include preparations abandoned after a camera change. With `set_keep_buckets(false)`, verify that preparation does no work and one-shot rendering still releases buckets at last use.

Stop if output changes or peak memory increases under either retention policy. Once the experiment targets the dominant preparation cost on dense data, stop if the longest blocking interval does not shrink beyond run-to-run variation. If rasterization dominates the remaining interval, investigate splitting rasterization next. Require evidence of a benefit before proposing any binding or ADR change.
