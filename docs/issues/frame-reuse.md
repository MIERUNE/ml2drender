---
type: Issue
title: One decision for reusing pixels between frames
status: draft
---

# One decision for reusing pixels between frames

Can the renderer decide once per frame which earlier pixels it reuses, and let drawing only carry out that decision?

The renderer keeps pixels from earlier frames in four places. Each was added for one workload and measured on its own. Together they are hard to reason about, because the conditions for using, saving and dropping them are spread over `lib.rs`, `retained.rs`, `frame_cache.rs`, `edits.rs` and `symbol/fade.rs`. A missing condition shows up as stale pixels, often only after a particular sequence of edits and camera moves. This proposal changes where the decisions are made. It should not change any output.

This describes `3d24d1c9`. [Spatial invalidation](spatial-invalidation.md) covers which edits and pans qualify and why.

## What is kept today

| Kept pixels | Contents | Alpha | Purpose |
| --- | --- | --- | --- |
| `prepared_base` | Layers below the first symbol | Premultiplied | Draw a static tile while its glyphs download |
| `pan_background` | Layers below the trailing symbols | Premultiplied | Shift the map under labels during a pan |
| `fades.background` | Layers below the first symbol | Premultiplied | Repeat a stationary symbol fade or a preview that waits for glyphs |
| `retained_frame` | The whole settled frame, with placement, query layers and DEM inputs | Straight | Repaint only dirty rectangles after an edit or a pan |

`output_space` also holds a buffer, but only its capacity is reused. It never supplies earlier pixels and stays outside this proposal, apart from the reservation it hands to `prepared_base`.

### When each one is used

`render_inner` takes the kept pixels out of the renderer and checks them in this order.

| Order | Pixels | Conditions at draw time |
| --- | --- | --- |
| 1 | `retained_frame` | An interactive edit was seen or `retain_for_view` is set, `can_retain_pixels` holds, no symbol fade is pending, no prepared base applies, and the size, query layers and edited symbol layers are compatible (`prepare_redraw`) |
| 2 | `prepared_base` | The ticket matches, neither clock runs and queries are off |
| 3 | `pan_background` | A shift is pending, a clock runs, the frame is not a preview unless only glyphs are missing, and queries are off |
| 4 | `fades.background` | The symbol clock runs, and queries and scene capture are off |
| 5 | None | Clear and draw every layer |

`retained_frame` returns early. The other three set the first layer to draw and continue through the same loop.

### When each one is saved

| Pixels | Saved |
| --- | --- |
| `prepared_base` | `prepare_base` stops drawing at the first visible symbol layer. The output has at most 1,048,576 pixels |
| `pan_background` | `set_view_inner` creates an empty entry on the first eligible pan. The next draw fills it, and later pans add a shift |
| `fades.background` | A draw saves it from the second stationary frame, up to 4,194,304 pixels |
| `retained_frame` | The end of a draw that passed the retention checks and left no fade pending |

### When each one is dropped

| Event | `prepared_base` | `pan_background` | `fades.background` | `retained_frame` |
| --- | --- | --- | --- | --- |
| Scene or option change (`invalidate_frame`) | Drop | Drop | Drop | Drop |
| Eligible pan, no symbols | Drop | Drop | Drop | Shift |
| Eligible pan below symbols | Drop | Shift or create | Drop | Drop |
| Camera change, anything else | Drop | Drop | Drop | Drop |
| Glyph arrival during a glyph-only preview | Keep | Keep | Keep, place again | Drop |
| Other glyph arrival | Keep | Drop | Drop | Drop |
| Glyph provider change | Keep | Drop | Drop | Drop |
| Preview frame with resources outstanding | Drop | Drop, unless a direct pan only waits for glyphs | Drop, unless it repeats a wait for glyphs | Drop |
| GeoJSON or feature-state edit with known bounds | Drop | Not dropped here | Drop | Mark dirty |
| Recolored layer with known bounds | Drop | Drop | Drop | Mark dirty |
| Paint transition step, retained frame present | Drop | Drop | Drop | Mark dirty, or drop if unbounded |
| Paint transition step, no retained frame | Keep | **Keep (stale)** | Keep, but dropped at the end of the previous animated draw | None |
| First frame of a new clock | Keep | Keep | Keep | Drop |
| Static draw | Use or drop | Drop | Drop with the fade history | Use, replace or drop |

A glyph arrival that also supplies a tile, sprite or image counts as a scene change.

## Why this is fragile

**A missing rule already caused stale pixels.** #523 let color transitions keep a retained frame by relaxing `can_retain_pixels`. `set_view_inner` calls the same function before keeping a pan background. A color changed through global state or a whole new style therefore panned with its earlier color below the symbols until the transition ended or the background was replaced. The random sequences in #523 did not find it because they had no symbol layer. The table row marked stale shows this case. The fix drops the background on every step of a transition and adds a test with pans.

**Some safety is implicit.** A bounded GeoJSON edit does not drop `pan_background`. This is safe only because a retained frame and a pan background never exist together: a view qualifies for one or the other, and an edit without a retained frame drops everything. Nothing in the edit states that rule. Assertions before and after each draw and at each bounded edit held in all core tests, but that is evidence for today's conditions, not a guarantee.

**The same question is asked at several times.** Whether a frame can be retained is checked when an edit records its rectangles, when the camera moves, before drawing and after drawing. The checks share helpers but not a result. The state can change in between, so each later check has to repeat the earlier ones.

**Conditions are written in terms of other optimizations.** `pan_background` requires no prepared base. `fades.background` yields to `pan_background`. The first save of `fades.background` requires that no prefix was restored. Adding a fifth kind means reviewing every existing condition.

**Two loops draw layers.** `paint_regions` repeats the layer dispatch of `render_inner` for the cases that partial redraws allow. A layer type that draws differently in one of them produces a seam at the edge of a dirty rectangle.

## Proposal

### Decide first, then draw

Compute one value before allocating a target. The names are placeholders.

```rust
enum FramePlan {
    /// The projected view shows no map.
    Empty,
    /// Repaint the dirty rectangles of a settled frame.
    Repaint(Box<RetainedFrame>),
    /// Draw layers in order, optionally on top of earlier pixels.
    Draw { start: Start, keep: Keep },
    /// Draw up to the first symbol and wait for glyphs.
    Prepare { stop: usize, reservation: OutputReservation },
}

enum Start {
    Clear,
    Above { layer: usize, pixels: Below },
}

/// What this draw may save. The end of the draw can still decline.
struct Keep {
    frame: bool,
    below_symbols: Option<BelowUse>,
}
```

Planning owns the priority between the kinds. Drawing receives a plan and does not look at `prepared_base`, `pan_background`, `fades.background` or `retained_frame`.

Two parts cannot be decided up front, and the types should say so:

- **Falling back from a repaint.** After an edit to a symbol source, `prepare_redraw` has to place symbols before it knows whether the change stays within the budget. Run this step inside planning. If it fails, the plan becomes `Draw`.
- **Keeping the result.** Placement and drawing can start a fade, so `keep` is only permission. The end of the draw saves a frame only if both clocks are settled.

### Hold the pixels in one place

Move the four fields into one private struct, `KeptPixels`, in its own module. The other modules can report a change but cannot reach the fields.

```rust
enum Change<'a> {
    Scene,
    Camera { pan: Option<Pan> },
    Glyphs { preview: bool },
    GlyphSource,
    Repaint { rects: &'a [[usize; 4]] },
    TransitionStep { rects: Option<&'a [[usize; 4]]> },
}
```

The match over `Change` is then the table above, in code. Adding a kind of change or a kind of pixels forces a decision for every combination. The bounded edit rows become one rule for GeoJSON, feature state and recoloring, and a transition step has to answer for the pan background.

`prepared_base`, `pan_background` and `fades.background` all hold premultiplied pixels below a symbol layer. They have different lifetimes, but could share one type for the pixels and the first layer to draw. Try this after the fields have moved. Keep them separate if sharing the type hides the lifetime.

### What stays separate

- Fade history (`Fades::groups`, `RasterFades`) survives changes that drop pixels. It must not move into `KeptPixels`.
- `placed` in a stationary fade is a placement, not pixels. It drops on a glyph arrival that keeps the background.
- Tiles, buckets and glyph plans keep their own invalidation.
- Feature queries must describe the presented frame. Reusing pixels never implies that query records are current.

### Not proposed

A trait for backends. A GPU backend may prefer to redraw every frame from cached buffers and need none of this. Separating the plan from the drawing makes that choice easier to try, but [the backend questions](rendering-backends.md#open-questions-for-gpu--surface-sessions) should be answered by a second implementation.

## Steps

Each step is one pull request with identical output.

1. **Record the current behavior in tests.** Add a test that lists the reuse chosen for each row of the tables above, using a test-only probe. This also checks the tables.
2. **Extract planning.** Compute `FramePlan` at the top of `render_inner` from the existing fields. Keep the conditions as they are, including those that look redundant.
3. **Move the fields into `KeptPixels`** and replace direct writes with `Change`.
4. **Share the layer loop.** Let full draws and `paint_regions` call one function per layer. Projection, heatmaps, the opaque pass and offscreen blending stay in the full draw.
5. **Simplify.** Remove conditions that the types now guarantee, one at a time.

Splitting the remaining state of `Renderer` by lifetime can follow, once steps 2 and 3 show where the boundaries are.

### Order with open work

#535 and #539 landed after this revision, so recheck the tables against them. #540 still splits `render_inner` and should land first. #546 allows `pan_background` with queries, which changes the third row of the draw table. #547 keeps symbol fade history across styles and touches the same invalidation. Start step 2 after these are merged or closed, and update the tables first. Step 1 can start earlier, but its expectations will change with #546.

Avoid new reuse conditions until step 3 lands. Each one would have to be moved again.

## Checks before adoption

- RGBA, `FrameUpdate`, animation flags and query results are identical to the previous build. Use `scripts/compare-wasm.ts` and the replays that compare every frame with a fresh render.
- Random sequences mix edits, recolors, transitions, pans, glyph and tile arrivals, fades and size changes on one renderer, with and without symbol layers, and compare each frame with a full redraw. The existing tests in `crates/core/src/tests/redraw.rs` cover many of these separately. The combinations are what this proposal is about.
- Removing any one drop from the `Change` match makes at least one test fail. For a drop that no test can detect, explain why it is needed or remove it.
- The number of frames that reuse pixels does not fall in the replays. Correct output alone would not reveal a lost optimization.
- Frame times stay within the noise of paired runs, peak Wasm memory does not grow, and the size of the Wasm binary is reported.

## Open questions

- Can `retained_frame` and `pan_background` become alternatives of one enum? The assertions above suggest so. Check again with #546, which allows a pan background with queries enabled.
- Can `retain_for_view` and `seen_interactive_edit` become one policy that says how much memory a renderer may spend on reuse? They answer the same question for different callers, but only the first resets when the camera changes.
- Does a static draw between two animated frames need to discard the fade clocks, or only ignore them?
