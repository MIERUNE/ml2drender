---
type: Issue
title: "Layer grouping and compositing"
status: draft
---

# Layer grouping and compositing

## Open question

Can adjacent layers share one opacity and retain correct overlap, picking and editing behavior at a reasonable cost? Use a road casing and its inner stroke to test whether adjacency is sufficient. Record a short decision only after the experiment establishes which restrictions work. Do not add public style syntax during the experiment. No decision covers visual extensions to the style yet. The namespaced `ml2drender:source-filters` member read by [`CompiledStyle::compile`](../../crates/core/src/compiled_style.rs) is a precedent for how a host could pass the declaration.

## Context

A road casing and its inner stroke usually occupy separate style layers. Fade each opaque stroke to 50% and their fully covered overlap contributes 75% of the result. The casing shows through the center. Draw the road at full opacity and fade the combined surface once to keep the contribution at 50% throughout. Correct overlaps are the reason to try this, even if drawing takes longer.

[Style Spec discussion #1651](https://github.com/maplibre/maplibre-style-spec/issues/1651#issuecomment-4493316483) asks how to declare a group and what happens when a member changes opacity. Preserve [single-layer opacity](https://maplibre.org/maplibre-style-spec/layers/#fill-layer-opacity) and the [default rendering path](../decisions/0002-gl-js-compatible-rendering.md) for styles without groups. This experiment belongs to the [renderer](rendering-backends.md). The [style evaluator](../decisions/0003-style-evaluation-boundary.md) continues to handle expressions.

## Scope of the experiment

**Require adjacent layers.** Start with an opt-in renderer experiment. A group contains an ordered list of two or more distinct fill or line IDs and a group opacity expression. Resolve the lists to sorted, disjoint half-open ranges of layer indices after assembling the base and overlays, before filtering by visibility. A hidden member keeps its position but draws nothing. Reject missing members, unsupported types, overlapping ranges, nesting and non-normal blends. No named surfaces or new public style syntax are needed for this test.

**Apply opacity at the group boundary.** Evaluate a constant or zoom expression and its transition once at the frame time. Use normal source-over. Preserve member paint, single-layer opacity and internal order. Changing a member's opacity only changes that member's contribution. An individual member may need its own temporary surface inside the group.

**Validate the final order atomically.** A move of the complete group is valid. If a requested insertion via `beforeId`, an overlay or a move puts an unrelated layer between members, reject the candidate with a diagnostic identifying the two surrounding member IDs and the intervening ID. Do not split the group or silently include the new layer. An explicit membership update in the same submission can make the final order valid. Check the effective declaration after [overlay resolution](../decisions/0004-reactivity.md) on both fresh and incremental paths. On rejection retain the last valid declaration, frame and hits.

**Track group edits in the renderer.** The [fields stored by the VM layer editor](https://github.com/MIERUNE/ml-style-vm/blob/ec161fc7c3a4fd9330516d9dca562eeeed86d547/src/style/edits.rs#L357-L376) omit arbitrary layer extensions. Keep membership and the group opacity declaration alongside the resolved style. Compare and validate them on every relevant submission, even when the VM reports no layer changes. Publish them atomically with the corresponding layer order and invalidate retained output when they change.

## First experiment using full redraws

1. Exclude grouped fills from the main [opaque pass](../../crates/core/src/render_passes.rs), including its occlusion writes. A translucent group must leave the backdrop visible. Keep unrelated occlusion optimizations only where they respect the group's position in paint order.
2. At exactly zero group opacity, skip the entire range before drawing or collecting rendered features. No member can contribute a rendered hit. Keep source queries independent of the fade. At positive opacity retain the original member IDs, hit rules and query order. Hits follow the presented frame, including through transitions.
3. At the first member with a nonzero group opacity, clear a transparent [offscreen target](../../crates/core/src/render/raster/blend.rs) with the current clip. Run the [member draws](../../crates/core/src/layer_draw.rs) in order. Composite the premultiplied group once into the parent at the range's position. [`draw_layer`](../../crates/core/src/layer_draw.rs) already does this for one layer with `*-layer-opacity`, so extend that path to a range. Advance past the range. Reuse scratch storage only after the composite finishes.
4. Invalidate retained output on changes to grouping. Initially disable [partial redraw](../../crates/core/src/retained/mod.rs) for grouped views. Use this full path as the reference for the next experiment.
5. Start with the CPU renderer, which supplies the reference image. The WebGPU frame already carries [composite groups](../../crates/core/src/gpu/header.rs), each a range of draws with one opacity and blend, but builds one per layer. Once the CPU result is settled, test whether one of these groups can span several layers.

## Restoring partial redraw during edits

Start with a stationary view and unchanged membership, order and group opacity, including a constant opacity strictly between zero and one. Allow a local edit to a member or the backdrop when all other [spatial invalidation checks](spatial-invalidation.md) pass. Keep existing restrictions on individual layer opacity and blending until clipped draws support those passes. Normal compositing is local to a pixel, but the geometry and hit records affected by an edit can extend beyond it.

- Cover the old and new painted extents, including stroke joins, caps, blur and antialiasing. Include indirect changes above and below the group. Fall back to a full redraw when a bound is unknown, placement can change outside it, or membership, order or group opacity changes. This includes a running group fade.
- For each dirty clip, reconstruct the backdrop, clear the scratch clip to transparent, redraw **all** contributing members there, composite once and replay later layers. Never blend onto the previous finished road. Preserve pixels outside the clips.
- Check group visibility before [reusing previous hit records](../../crates/core/src/retained/repaint.rs). Rebuild affected hits using their own query bounds. A transition to zero must drop prior group hits and a transition away from zero must rebuild them.

## Alternative: shared render targets

A more general design lets layers draw into a named offscreen target. A later layer can process the image and composite it onto the map. For adjacent layers with a single composite immediately after the last member, a contiguous range already captures the required order. Chaining targets or sharing an image across consumers would require tracking dependencies and rejecting cycles. Defer that complexity until a use case requires it.

When only group opacity changes, compare redrawing all members with reusing the group's image and applying the new opacity at composite time. Count member draws and composites separately and measure the extra memory needed to retain the image.

## Acceptance checks and consequences

- Use an independent reference image of the opaque casing and inner stroke drawn together on transparent black, then faded once over a patterned background. Compare premultiplied color, alpha and final CPU pixels at 0, 0.5 and 1. Include crossings, antialiased edges, an opaque fill inside the group, a later covering layer and a member with its own opacity.
- Test insertion between members by both routes, moving the whole range and including a new member explicitly. Compare accepted edits with a fresh session. Verify diagnostics and unchanged pixels and hits on rejection. Replay a fade through zero and back. Confirm hits on the exposed backdrop.
- Before enabling partial redraw, compare clipped and full CPU pixels and ordered rendered hits after dragging, widening, deleting and restoring a road, and after editing only the backdrop. Include edits across clip boundaries and verify that the test actually takes the partial path.
- Record CPU frame time, peak live bytes, scratch allocations, composite count and Wasm memory high-water mark at 1× and 2×. Compare direct drawing, per-layer fades and grouped fades. Record visual differences and include a no-group control. Compare full and clipped edits separately.

The prototype costs a scratch surface and initially redraws the whole view. Whether clipped edits recover enough of that cost is open. No speedup or compatibility with a future public grouping syntax is assumed.
