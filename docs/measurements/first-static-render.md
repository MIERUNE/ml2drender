---
type: Measurement
title: First static render and optimizations that did not pay off
status: stable
---

# First static render and optimizations that did not pay off

Where does the first static render spend its time, and which small changes are not worth another attempt? No single function outside line drawing dominates across five real styles.

## Profile

These profiles use [`0e686809`](https://github.com/MIERUNE/ml2drender/commit/0e686809) in Wasm on Node, drawing 800×600 at z14 with a new renderer for each image and responses served from memory. Shares are inclusive, cover only the main stages and come from a sampling profiler on a loaded machine, so read them as approximate.

| Style | Total | Style setup | Resource delivery | Lines | Fills | Symbol preparation |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| OpenFreeMap Liberty | 27.5 ms | 5% | 19% | 32% | 6% | 10% |
| VersaTiles | 33.1 ms | 9% | 10% | 17% | 9% | 30% |
| Americana | 45.8 ms | 43% | 8% | 14% | 2% | 10% |
| swisstopo | 60.8 ms | 6% | 28% | 15% | 20% | 17% |
| GSI optimal | 24.9 ms | 14% | 10% | 42% | 4% | 6% |

## Dropped prototypes

Three prototypes were measured against an unchanged build and dropped.

- **Skip the end cuts on rows away from both ends of a thin segment** (`rasterize_segment`). Pixels matched in 198 views, but drawing only the line layers changed by −1.9% in Liberty and −0.5% in VersaTiles over 120 pairs, with the prototype faster in just 68 and 63 of them. Whole views showed no gain. Earlier attempts to shade these rows four pixels at a time (#332, #334, #705) were closed as well.
- **Read one- and two-byte tag indices directly in `tinymvt`'s selective decoder.** Scanning tags is the largest single part of delivery in Liberty. Decoding real tiles took 0.7–5.2% less time, which is under 0.3% of a Liberty render. It can go along with another `tinymvt` change.
- **Avoid the layer declarations that `LayerEditor` stores for later edits** (ml-style-vm 0.2.4). Reusing one buffer gave no consistent gain. Leaving them out entirely would save about 3.3 ms in Americana and 0.1–0.4 ms in the other four styles, and only when a style is compiled. Building them on the first edit instead means keeping the parsed style in memory or parsing it again. Reusing a `CompiledStyle` already avoids this cost for later images.

## Other changes to leave alone

These come from the [audit of `1c1751f` and `431dac81`](https://github.com/MIERUNE/ml2drender/blob/45823e88/docs/issues/core-cleanup-and-hotspots.md).

- **Shift the host's pixel buffer in place during a pan.** In Node at 2048×1024, copying the whole frame with `out.set(bytes)` took 0.13–0.18 ms. Shifting with `copyWithin` and patching the exposed strips took 0.19–0.26 ms.
- **Mark collision boxes as visited in `GridIndex`.** #430 removed the lists. With 24 label layers this made no measurable difference, and testing an entry twice has no side effects.
- **Turn off `float_roundtrip` in `serde_json`.** It costs 33.2 KB, or about 6.8 KB compressed. Without it, `6.02e-23` parses as `6.019999999999999e-23` and two upstream `to-number` expression tests fail.
- **Make the SIMD rasterization kernels share one body.** Keep the hot ones specialized. At `1c1751f` the triangle and quad kernels took 59 KB, SDF glyphs 29.5 KB and line features 35 KB.
- **Look for a duplicated `miniz_oxide` or large Unicode tables.** Versions 0.8 and 0.9 split into inflate and deflate without duplicating functions. `unicode-normalization` contributed 79 B.
- **Blame `line-miter-limit` for stale pixels.** Dirty rectangles read it at the map zoom and buckets at the tile zoom. The 8-bit extrusion limits a join to about 2.03 times the half width and the padding allows 2.05, so nothing is left behind.

See [Wasm function sizes](wasm-functions.md) for what was gained by sharing sort functions.
