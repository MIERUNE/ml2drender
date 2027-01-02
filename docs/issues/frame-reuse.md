---
type: Issue
title: One decision for reusing pixels between frames
status: deprecated
---

# One decision for reusing pixels between frames

This issue is closed. Planning, pixel ownership, policy flags (`RetainedPolicy`) and shared layer dispatch are consolidated in [frame_cache.rs](../../crates/core/src/frame_cache.rs) and [layer_draw.rs](../../crates/core/src/layer_draw.rs). `kept.pan` (which can hold a resting drag background alongside a settled frame) and `kept.retained` remain separate slots intentionally.

The renderer chooses a source of pixels before allocating a frame. The same module, [frame_cache.rs](../../crates/core/src/frame_cache.rs), now owns the four kinds of reusable pixels and handles changes that invalidate them. Full draws and clipped repaints share the [layer dispatch](../../crates/core/src/layer_draw.rs).

[Spatial invalidation](spatial-invalidation.md) covers which edits and pans qualify and why. The rules below include the transition fix from #551.

## What is kept today

| Kept pixels | Contents | Alpha | Purpose |
| --- | --- | --- | --- |
| `kept.prepared` | Layers below the first symbol | Premultiplied | Draw a static tile while its glyphs download |
| `kept.pan` | Layers below the trailing symbols | Premultiplied | Shift the map under labels during a pan |
| `kept.fade` | Layers below the first symbol | Premultiplied | Repeat a stationary symbol fade or a preview that waits for glyphs |
| `kept.retained` | The whole settled frame, with placement, query layers and DEM inputs | Straight | Repaint only dirty rectangles after an edit or a pan |

`output_space` also holds a buffer, but only its capacity is reused. It never supplies earlier pixels and stays outside this proposal, apart from the reservation it hands to `kept.prepared`.

### When each one is used

An empty projection returns a transparent frame immediately. A static preparation draws up to the first visible symbol without restoring earlier pixels. For other draws, `Candidates::plan` in `frame_cache.rs` selects a starting point before target allocation.

| Order | Pixels | Conditions at draw time |
| --- | --- | --- |
| 1 | `kept.retained` | An interactive edit was seen or `retain_for_view` is set, `can_retain_pixels` holds, no symbol fade is pending, no prepared base applies, and the size, query layers and edited symbol layers are compatible (`prepare_redraw`) |
| 2 | `kept.prepared` | The ticket matches, neither clock runs and queries are off |
| 3 | `kept.pan` | A clock runs and a shift is pending, or a direct pixel pan has not moved. Previews must belong to a direct pixel pan or wait only for glyphs. Tiles delivered since the last draw are repainted in their own area. A direct pixel pan can create a background after an edit. Ordinary pans require disabled queries and no prior interactive edit. With queries, the renderer rebuilds hits across the entire viewport in layer order |
| 4 | `kept.fade` | The symbol clock runs, and queries and scene capture are off |
| 5 | None | Clear and draw every layer |

`kept.retained` returns early. The other three set the first layer to draw and continue through the same loop.

### When each one is saved

| Pixels | Saved |
| --- | --- |
| `kept.prepared` | `prepare_base` stops drawing at the first visible symbol layer. The output has at most 1,048,576 pixels |
| `kept.pan` | `restore_pan` creates an empty entry on the first eligible pan. The next draw fills it, and later pans add a shift |
| `kept.fade` | A stationary frame with a pending fade or a glyph-only preview still waiting for glyphs, up to 4,194,304 pixels. The draw starts at layer zero, has no heatmaps, queries or scene capture, and needs no intermediate projection buffer |
| `kept.retained` | The end of a draw that passed the retention checks, left no fade pending and neither seeded nor scrolled a pan background |

### When each one is dropped

| Event | `kept.prepared` | `kept.pan` | `kept.fade` | `kept.retained` |
| --- | --- | --- | --- | --- |
| Scene or option change (`invalidate_frame`) | Drop | Drop | Drop | Drop |
| Eligible pan, no symbols | Drop | Drop | Drop | Shift |
| Eligible pan below symbols | Drop | Shift or create | Drop | Drop |
| Camera change, anything else | Drop | Drop | Drop | Drop |
| Glyph arrival during a glyph-only preview | Keep | Keep | Keep, place again | Drop |
| Vector tile arrival | Drop | Keep during a direct pan and repaint the area of the tile, otherwise drop | Drop | Drop |
| Other glyph arrival | Keep | Keep during a direct pan, otherwise drop | Drop | Drop |
| Glyph provider change | Keep | Keep during a direct pan, otherwise drop | Drop | Drop |
| Preview frame with resources outstanding | Drop | Keep during a direct pan, otherwise drop | Drop, unless it repeats a wait for glyphs | Drop |
| GeoJSON or feature-state edit with known bounds | Drop | Drop | Drop | Mark dirty |
| Recolored layer with known bounds | Drop | Drop | Drop | Mark dirty |
| Paint transition step, retained frame present | Drop | Drop | Drop | Mark dirty, or drop if unbounded |
| Paint transition step, no retained frame | Keep | Drop | Keep, but dropped at the end of the previous animated draw | None |
| First frame of a new clock | Keep | Keep | Keep | Drop |
| End of symbol fade, including disabling the clock | Keep | Keep | Drop | Keep |
| Empty projected view | Drop | Drop | Drop | Unused |
| Static draw | Use or drop | Drop | Drop with the fade history | Use, replace or drop |

A glyph arrival that also supplies a tile, sprite or image counts as a scene change.

## What can go wrong

**A missing rule already caused stale pixels.** #523 let color transitions keep a retained frame by relaxing `can_retain_pixels`. The pan path uses the same eligibility check before keeping a background. A color changed through global state or a whole new style therefore panned with its earlier color below the symbols until the transition ended or the background was replaced. The random sequences in #523 did not find it because they had no symbol layer. The regression test in #551 covers this case. Each transition step drops the background before panning can reuse the previous color.

**A bounded edit used to rely on which caches could coexist.** GeoJSON edits assumed there could be no pan background when a settled frame was present. A repaint now replaces the whole set with the dirty frame. The test `pixel_lifetimes_do_not_depend_on_other_caches_being_empty` fills all four slots deliberately to check what survives each change.

**The same question is asked at several times.** Whether a frame can be retained is checked when an edit records its rectangles, when the camera moves, before drawing and after drawing. The checks share helpers but not a result. The state can change in between, so each later check has to repeat the earlier ones.

**Conditions are written in terms of other optimizations.** `kept.pan` requires no prepared base. `kept.fade` yields to `kept.pan`. The first save of `kept.fade` requires that no prefix was restored. Adding a fifth kind means reviewing every existing condition.

**Two loops draw layers.** `paint_regions` repeats the layer dispatch of `render_inner` for the cases that partial redraws allow. A layer type that draws differently in one of them produces a seam at the edge of a dirty rectangle.

## Design

### Decide first, then draw

`Renderer::take_frame_candidates` moves the three owned candidates out before the draw borrows the camera. The planner borrows the stationary background from `kept.fade` while the symbol clock runs. `FramePlan::Repaint` owns a compatible settled frame. `FramePlan::Draw` carries the starting point, permission to retain the result and an optional empty pan background to fill at the symbol boundary.

`Start` distinguishes clearing, preparing a static prefix, resuming a prefix, scrolling a background and restoring a fade background. Scrolling carries the physical shift together with the pixels. A first eligible pan still needs an ordinary draw or a fade background before it can save pixels for the next pan.

Two checks depend on work inside the frame.

- **Falling back from a repaint.** After an edit to a symbol source, `prepare_redraw` may need to place symbols before it knows whether the change fits the budget. Planning falls back to `Draw` if it fails.
- **Keeping the result.** Placement and drawing can start a fade. The renderer checks whether to save a stationary background after placement and saves the whole frame only if both clocks settle.

### Hold the pixels in one place

`Renderer::change_pixels` matches on `Change` for edits, glyph arrivals, previews, transitions and clock changes. A bounded repaint supplies a frame with its dirty rectangles already coalesced and checked. A glyph delivery during a glyph-only preview discards placement but keeps the background. A change of glyph provider keeps only the static prefix.

A camera change has two phases. `take_pan_candidates` saves the old transform, settled frame and background only for a potential translation. Rebuilding the camera invalidates the scene. `restore_pan` checks the new transform, layers and coverage before restoring a compatible candidate. A second camera change before a pending shift is drawn cannot reuse that shift.

The three premultiplied buffers have different lifetimes. A prepared prefix owns a reservation for one ticket. A pan background carries a pending shift. The stationary fade background can be borrowed across draws and is dropped when the symbol clock stops, including when a static draw interrupts a fade.

### Drawing one layer

Both loops pass the current target, clip, placement and draw position to `Renderer::draw_layer`. A full draw selects the target, flushes pending projected pixels and runs the opaque pass before ordinary layer drawing. Its `FullDraw` state tracks heatmaps, picking, scene capture and the last use of a bucket. A region paint clears each rectangle before blending and reuses placement. It uses the recorded paint padding to clip lines and circles. The eligibility checks exclude projection, heatmaps and group blending from this path.

Picking covers the displayed viewport even when only a strip of pixels changes. A full draw emits records in style order and skips layers without a query pass. The renderer aligns these records with the current layer order before retaining them. Stable layer slots survive moves and can exceed the new layer count after removals. Treating them as draw positions could drop or reorder hits on the next partial redraw.

### What stays separate

- Fade history (`Fades::groups`, `RasterFades`) survives changes that drop pixels. It must not move into `KeptPixels`.
- `placed` in a stationary fade is a placement, not pixels. It drops on a glyph arrival that keeps the background.
- Tiles, buckets and glyph plans keep their own invalidation.
- Feature queries must describe the presented frame. Reusing pixels never implies that query records are current.

### Not proposed

A trait for backends. A GPU backend may prefer to redraw every frame from cached buffers and need none of this. Separating the plan from the drawing makes that choice easier to try, but [the backend questions](rendering-backends.md#open-questions-for-gpu--surface-sessions) should be answered by a second implementation.

## Steps

1. **Record the current behavior in tests.** The test-only `FramePath` probe distinguishes all seven paths, including the transparent early return. The tests check the path alongside pixels, pending animation and feature queries where applicable.
2. **Extract planning.** Implemented in `frame_cache.rs`. [Replay results](../measurements/pan-regions.md#frame-reuse-and-invalidation) cover static draws and pans.
3. **Consolidate the pixels.** Implemented in `KeptPixels` with a shared invalidation policy and [paired measurements](../measurements/pan-regions.md#frame-reuse-and-invalidation).
4. **Share the layer loop.** Implemented in `layer_draw.rs`. Both loops dispatch visible layers through the same function. The outer loops still control projection, layer order and clipping.
5. **Simplify.** Remove conditions that the types now guarantee, one at a time.

Step 5 remains open.

### Integration constraints

Direct pixel pans with queries (#546) rebuild the index for the overlap even when its pixels survive. Compatible symbol fades can keep their matching history across style replacement (#547). Moving the pixel fields must preserve both behaviors. Keep changes to the size budget separate from the refactor so the replays compare the same set of eligible frames.

## Checks before adoption

- RGBA, `FrameUpdate`, animation flags and query results are identical to the previous build. Use `scripts/compare-wasm.ts` and the replays that compare every frame with a fresh render.
- Random sequences mix edits, recolors, transitions, pans, glyph and tile arrivals, fades and size changes on one renderer, with and without symbol layers, and compare each frame with a full redraw. The existing tests in `crates/core/src/tests/redraw.rs` cover many of these separately. The combinations are what this proposal is about.
- Removing any one drop from the `Change` match makes at least one test fail. For a drop that no test can detect, explain why it is needed or remove it.
- The number of frames that reuse pixels does not fall in the replays. Correct output alone would not reveal a lost optimization.
- Frame times stay within the noise of paired runs, peak Wasm memory does not grow, and the size of the Wasm binary is reported.

## Open questions

- Can `kept.retained` and `kept.pan` become alternatives of one enum? Prove the invariant for every draw mode before merging the two slots.
- Can `retain_for_view` and `seen_interactive_edit` become one policy that says how much memory a renderer may spend on reuse? They answer the same question for different callers, but only the first resets when the camera changes.
- Does a static draw between two animated frames need to discard the fade clocks, or only ignore them?
