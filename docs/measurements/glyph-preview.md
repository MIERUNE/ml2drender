---
type: Measurement
title: "Glyph discovery after a preview"
status: stable
---

# Glyph discovery after a preview

A preview can use up the labels prepared by `needs()` while the glyph requests are still pending. The completed frame then builds its symbol bucket without those labels. Previously the bucket lacked a record of glyph discovery, so every pan evaluated the same labels again on a bucket hit. Record the layer when a complete frame builds the bucket with a glyph plan. Keep both previews and vector exports out of this path.

## Reproduction

Use OpenFreeMap Liberty with 25 symbol layers, centered on XYZ tile 14/14552/6451 in Tokyo at z14. Use a continuous 1024 × 768 view, DPR 1, zero margin and bearing. Supply the same cached MVTs, sprites and glyph PBFs to each renderer. For this replay, one of the 154 requested ranges (Noto Sans Regular 24832–25087) used the NotoCJK fixture from GL JS.

1. Supply tiles and sprites via `needs()` and `provide()`. Render one preview with `render_frame` while only glyphs are pending.
2. Supply the glyphs and render the complete frame. As a control, also run without the preview, supplying all glyphs before drawing.
3. Pan east to 96 CSS pixels and back, staying within the same source tiles. At each step call `set_view`, `needs` and `render_frame`. Check that no further resources are requested. Count the labels prepared by `glyph_dependencies` during those pans, before placement.

The native replay went from 2,845 label candidates to zero on every pan after the preview. Without a preview, both versions already prepared zero. The regression test exercises the same sequence on a small inline source and checks that trimming the tiles restores discovery.

## Measurements

macOS arm64, Rust 1.100.1, Node 26.13.0. Compared with d137b3d in alternating order. The two time columns are independent medians of mean thread CPU time per frame. The changes are medians of paired ratios. Timing excludes resource I/O, copying pixels to JS and browser compositing.

| Pan after a preview | Before (ms) | After (ms) | Change | Faster pairs |
| --- | ---: | ---: | ---: | ---: |
| Native, fades off | 24.75 | 22.27 | −10.5% | 12/12 |
| WASM SIMD, 300 ms symbol fade | 24.97 | 22.90 | −9.7% | 28/28 |
| WASM SIMD, time in `needs()` alone | 2.19 | 0.05 | −97.7% | 28/28 |

The native probe used ten frames from 32 px through 96 px and back to zero, in 16 px steps. The WASM replay used the Pages build settings (`--no-default-features --target wasm32-unknown-unknown --profile wasm`) and twelve 16 px steps starting at zero, with the clock advancing 16 ms per frame. Both used the initial version of the fix before moving the frame-wide condition out of the bucket builder.

The two WASM runs used 12 and 16 pairs. All 108 sampled framebuffers matched byte for byte, and request sequences and fade flags matched throughout. Wall time varied substantially (+18% and −12% respectively). The CPU reduction does not establish a browser frame rate improvement. No new source tiles entered the view during these pans.
