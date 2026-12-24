---
type: Issue
title: "Renderer integration roadmap"
status: draft
---

# Renderer integration roadmap

This issue tracks the cost and correctness of using style evaluation in ml2drender. The [VM roadmap](https://github.com/MIERUNE/ml-style-vm/blob/833b0280710a728a5d7ed1e4e47be3052ca1dd3f/docs/render/integration/renderer-cooperation-and-roadmap.md) covers evaluator APIs, compiler optimizations and verification.

## Renderer API priorities

Measure total frame time and peak memory with identical inputs. Compare ordered feature indices, paint values and final pixels before timing. Include copies and worker transfers when the host uses them.

### Paint columns and paired endpoints

In the [Chicago replay](../measurements/integration/typed-paint-frames/README.md), direct f64 columns preserved every paint value and pixel. Across 21 frames the median paired time fell by 0.08–1.06%. The single road layer used one zoom per draw. Repeat with several data-driven layers before changing how buckets store paint. For composite values, check both zoom endpoints and keep the filter zoom fixed at the tile zoom.

### Feature-state changes

Compare sparse updates with a full redraw. Include feature ID lookup, buffer updates and delivery in the timing. Check that unrelated layers keep their cached results when one state key changes.

## Renderer inputs

Measure how often changes to global state invalidate layout and paint. Check script support with real labels and compare the resulting glyph requests. For projection transitions, verify bucket reuse at both ends of each zoom interval and through the transition.
