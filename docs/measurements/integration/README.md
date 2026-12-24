---
type: Guide
title: Renderer integration
---

# Renderer integration

The [renderer roadmap](../../issues/renderer-cooperation-and-roadmap.md) tracks open questions. [ADR 0001](../../decisions/0001-gl-js-compatible-defaults-and-quality-options.md) records the rendering defaults.

## Frame measurements

| Question | Evidence |
| --- | --- |
| Do typed paint columns save time across a frame? | [Chicago frame replays](typed-paint-frames/README.md) |
| Do scan changes preserve rendered output? | Check [filter zoom migration](filter-zoom-migration.md) and [symbol order and property scans](symbol-order-and-scans.md). |
| What changes when the renderer supplies geometry on demand? | Compare [spatial evaluation, preparation and frame time](spatial-host.md). |
| How do I reproduce renderer checks for a VM change? | See [VM replays](vm-replays/README.md) for first views, regression tests, filter binding, road rendering and heap measurements. |
| How does optimizing for size affect rendering speed? | See [linked Wasm size and CPU time](renderer-wasm-size.md). |

See [ml-style-vm measurements](https://github.com/MIERUNE/ml-style-vm/blob/main/docs/measurements/README.md) for evaluator benchmarks and GL JS worker comparisons.
