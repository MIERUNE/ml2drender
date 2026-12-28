---
type: Issue
title: Core cleanup, hotspots and binding drift
status: draft
---

# Core cleanup, hotspots and binding drift

Which parts of the renderer can we simplify without changing pixels, picking, cache lifetimes or the cost of the first draw?

This review checks `main` at [`1aa5ec20`](https://github.com/MIERUNE/ml2drender/commit/1aa5ec20) against the [original audit in #422](https://github.com/MIERUNE/ml2drender/blob/d5350b44/docs/issues/core-cleanup-and-hotspots.md). The original records the line numbers, hypotheses and measurements at `1c1751f` and `671f41c`. Use its numbers only for those revisions. The table below counts changes on main. The work queue distinguishes proposals from merged code.

## What landed

| Area | Evidence on main |
| --- | --- |
| Loading during edits | `session.ts` checks `changesDownloads` before restarting a loading renderer. Moving an inline point can keep remote downloads in flight (#424). |
| Source cache correctness | `Source::clear_tiles` drops both densities, expiry records and derived data. `clear_derived` clears slices, row indexes and buckets. The export and eviction regressions have tests in `tests/exports.rs` and `vector_tests.rs` (#438, #439). |
| Partial redraw and picking | Full and partial draws share fill, line and circle dispatch. `query_vector_layer` accepts a subset. Offscreen edits preserve raster fade history, and retained frames reuse prepared DEM tiles (#423, #426, #443). |
| Geometry and paint | Constant paint and pattern evaluation, clipping scratch space, GeoJSON bounds checks and clipped compositing changed in #428. Query masks share row and pixel coverage through `Arc`. Query output and thin lines reuse more scratch space in #452. |
| Elevation and labels | Projected DEM scalar paths check occlusion and DEM preparation uses a rolling buffer (#429). Editing a source with no label layers keeps the glyph plan. Collision queries no longer allocate visited lists (#430). |
| Other allocation costs | Detached styles share unchanged property plans (#436). Heatmap buffers are allocated later and transition state tracking uses fewer temporary allocations (#445). |
| Projection and module boundaries | Shared projected tile lookup and Jacobian calculations landed in #448. #451 split reprojection and moved grid parsing into `ml2d-projection`. #442 moved inline renderer tests into `src/tests/`. |
| Wasm and web hosts | #434 and #435 reduced duplicate generated code. #446 compressed relocations in the release build. #440 and #447 reduced overlay recomposition, queued snapshot work and boundary copies. `withBytes` skips allocation for empty inputs. |
| Binding lifecycle | Node releases native handles explicitly (#431) and owns asynchronous worker inputs (#457). Python and Swift preserve cached tiles across loader failures and cancellation and resolve reference layers on export (#437). #432 reduced Apple FFI copies. |
| Binding reuse | #425 and #454 cache projection and grid parsing. #453 shares `IsolatedRenderer` between Node and Python, releases the GIL for native work and supports bounded Python workers. It also supersedes the plain attribution strings in #460 with per-source entries. |

## What still has more than one owner

Moving tests made the file easier to navigate. The implementation still combines several lifetimes.

| Count in `crates/core/src/lib.rs` | `1c1751f` | `1aa5ec20` |
| --- | ---: | ---: |
| File lines | 14,751 | 6,407 |
| Lines before the old inline test block, or the whole file after extraction | 6,277 | 6,407 |
| Field declarations in `Renderer`, including conditional fields | 45 | 46 |

These are source counts. Conditional fields do not all exist in one build. The more useful test for a change is how many places have to agree on which data survives it.

### 1. Source data and frame invalidation

[PR #459](https://github.com/MIERUNE/ml2drender/pull/459) covers typed source kinds, source data, derived tile caches and eviction. The fixes in #438 and #439 are already present. When reviewing the extraction, check that refreshing one tile preserves unrelated slices, and that a TileJSON attribution update keeps the right source identity after #453.

Frame reuse has separate rules. The accompanying extraction puts invalidation and static base management in [`frame_cache.rs`](../../crates/core/src/frame_cache.rs). The draw still owns the decision to reuse a frame or paint a new one.

| Event | What can survive | Regression checks under `crates/core/src/` |
| --- | --- | --- |
| Camera, resource or paint change requiring a full redraw | Fade history for matching labels across tiles. Cached placements and background pixels expire. | `tests/fades.rs`, `tests/redraw.rs` |
| Glyph delivery | A static prefix below the first label, or an eligible preview background. Placement must run again. A URL that also changes scene data still invalidates the frame. | `tests/glyphs.rs` |
| Replacement of symbol layout or runtime images | Decoded source tiles where applicable. Label history and plans that depend on the old layout must expire. | `tests/glyphs.rs`, `tests/fades.rs`, `edits/source_tests.rs` |
| Accepted dirty rectangles | The settled frame and unaffected query layers. Drop the static prefix and cached background. Keep raster crossfades moving even for an empty rectangle list. | `tests/redraw.rs`, `tests/fades.rs` |
| Cancellation while waiting for glyphs | Only the owning ticket may release the prepared base. Scratch space and its output reservation have a separate lifetime. | `tests/output.rs` |

[PR #464](https://github.com/MIERUNE/ml2drender/pull/464) changes ownership of the retained output and how it reaches the canvas. Coordinate changes to `RetainedFrame` and alpha conversion with that work. Keep invalidation decisions independent of pixel representation.

### 2. Geometry and partial redraw

- `render/line.rs` stores either a populated `RawLines.points` or a separate `packed` path. `paths` expands one feature into scratch space, while projected drawing reads points directly by index. Make the two representations mutually exclusive. Preserve exact exception values, nonzero feature offsets and the allocation-free plain slice path. Check `scene-capture` as well as normal draws.
- Once the frame and output changes settle, extract dirty bounds, scroll blits and partial replay together. Keep full and partial draws on the shared layer and query paths. Measure whether repeated `draw_raster` work across disjoint rectangles matters before changing fade resolution. See [spatial invalidation](spatial-invalidation.md).
- Recheck color-relief stop rounding and globe line capture at the antimeridian against reference images. The original audit did not establish a rendering bug in either case. Removing `ThinLine` also needs coverage for data-driven joins and caps.

### 3. Exports and host parity

- `export_tile` still builds a temporary raster style. `export_vector` serializes properties for its polygon grouping key. Measure these separately from drawing. Preserve all properties on export even when rendering uses source filters.
- `CompiledStyle::check` still validates the document and checks source declarations against the edit rules. Compare diagnostics for invalid styles and invalid edits before removing either pass.
- Compare `tileView`, `fitLngLat`, `fitSize` and projected style export in TypeScript, Python and Swift. Start with shared fixtures for dateline crossing, half-pixel rounding, margin, rectangular grids and reference layers. Move only calculations with matching semantics into Rust. See [ADR 0007](../decisions/0007-host-bindings.md) and [source abstraction](source-abstraction.md).
- The Node backend queues a whole draw, including its resource waits. Measure the effect of overlapping independent downloads. Preserve cancellation and the ordering of native operations. In Python, compare the memory cost of separate decoded caches with the benefit of additional workers.

## Verification

Compare the same release profile and SIMD target on the base and head commits. Alternate their order and repeat with the modules swapped. Report the spread alongside the median, especially for changes around 1%. A single run cannot establish a sub-percent improvement.

Check cold first draw, repeated fixed-camera edits, integer pans and changes to state separately. Compare RGBA bytes, query hits and pending animation flags against fresh draws where appropriate. Check the size of the release Wasm built with compressed relocations, both raw and with `gzip -9`, and measure peak linear memory for changes to buffer ownership.
