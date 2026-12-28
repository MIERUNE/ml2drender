---
type: Issue
title: Core cleanup, hotspots and binding drift
status: draft
---

# Core cleanup, hotspots and binding drift

After a series of rapid interactive-rendering and optimization changes, where have correctness hazards, avoidable allocations, redundant evaluations and cross-binding drift accumulated across the codebase, and in what order should they be cleaned up without regressing cold rendering or Wasm size?

This issue records a codebase-wide audit at revision `1c1751f` across `crates/core`, `crates/wasm`, `packages/ml2drender`, `crates/napi`, `crates/python` and `crates/apple`. It complements [spatial invalidation](spatial-invalidation.md), [source abstraction](source-abstraction.md) and [ADR 0007](../decisions/0007-host-bindings.md) with concrete, locally verifiable cleanup batches.

## Priority 0: correctness and cache-integrity hazards

These items can silently discard caches, corrupt fade state or leave stale entries behind today and should be fixed before further feature work lands on top of them.

- **Progressive inline GeoJSON edits reinstantiate the Wasm module.** In `packages/ml2drender/src/session.ts` (L317-326), `previous.loading && base?.sources !== style.sources` compares the whole `sources` map by reference. Editing an inline GeoJSON source while remote tiles or glyphs are still arriving triggers `initialize()`, throwing away the live Wasm instance and every cached tile, glyph range and sprite. Check only whether remote (URL-backed) sources were removed or had their fetch configuration changed.
- **Dirty-region redraws corrupt `RasterFades` history.** In `crates/core/src/lib.rs` (L2656-2696), `render_dirty_regions` calls `draw_raster(..., raster_animation)` inside `for rect in rects`. When an edit is offscreen (`rects` is empty), `draw_raster` never runs and `RasterFades::prune` (L795-801) deletes fade history for every raster layer. When `rects.len() >= 2`, `resolve_fades` runs multiple times in one frame and mutates departing-tile state repeatedly. Resolve raster fades once per layer per frame outside the rectangle loop, and preserve history when `rects` is empty.
- **Five missed cache clears across nine manual `Source` invalidation sites.** `Source` (`crates/core/src/lib.rs`, L273-308) exposes seven cache fields directly and dispatches on `ty: String` in 37 places. Call sites routinely omit subsets: `set_export_source` (L3558-3567) and `set_compiled_style` (L1732-1738) miss `buckets`, `last_used`, `slice_last_used` and `stale_tiles`; `Source::include_layer_inputs` (`crates/core/src/edits.rs`, L51-65) and `enable_feature_queries` (`crates/core/src/query.rs`, L48-56) miss `last_used` and `stale_tiles`; stale-tile refresh in `provide_resource` (`lib.rs`, L4797-4803) misses `slice_last_used`; and `Source::reuse_from` (`lib.rs`, L368-392) preserves `old.stale_tiles` even when `!can_reuse_tiles`. Replace `ty: String` with a typed enum and centralize invalidation into `clear_tiles()`, `clear_derived()` and `invalidate_tile(id)`.
- **Python and Apple bindings drop the entire cached renderer on any fetch error or cancellation.** Unlike the Wasm and Node backends, `crates/python/python/ml2drender/__init__.py` (L604-608) and `crates/apple/Sources/Ml2drender/MapRenderer.swift` (L470-474) unconditionally reset `_current = None` / `current = nil` in their outer exception handlers. A single cancelled tile request during panning or a transient HTTP 500 evicts the compiled style and all cached tiles, glyphs and sprites. In the same two bindings, `toStyle()` also omits `ref` layer resolution (`api.ts`, L670-687), leaving child layers of replaced sources broken.

## Priority 1: clear CPU, allocation and memory hotspots

These are localized inefficiencies with straightforward fixes and no architectural ambiguity.

### Rendering and geometry hot paths

- **`GridIndex` O(N^2) per-query allocations.** `GridIndex::hit_test` and `hit_test_circle` (`crates/core/src/symbol/placement.rs`, L115-116, L154-155) allocate and zero-fill `vec![false; self.boxes.len()]` and `vec![false; self.circles.len()]` on every single collision query. Replace them with a `u32` generation counter and reusable `seen: Vec<u32>` buffers (skipping deduplication altogether when a query touches only one grid cell).
- **Feature-constant properties re-evaluated inside per-feature loops.**
  - In `draw_fill` (`crates/core/src/render/mod.rs`, L3365-3416), when `shared_paint` is true and feature queries are enabled (`capturing`), `fill_scan` is skipped and every feature falls back to calling `ctx.paint(...)` for constant fill colors and opacities.
  - In `draw_line` (`crates/core/src/render/line.rs`, L1791) calling `LineBucket::capture` (L1113-1180), any data-driven color forces per-feature VM evaluation of constant `line-width`, `line-gap-width` and `line-offset`, while the inner `project` closure recomputes `world_range(&tf.tile)` and `tile_px(&tf.tile)` per vertex.
  - Feature-constant `fill-pattern` and `line-pattern` (`render/mod.rs`, L3421-3427; `render/line.rs`, L2347-2358), thin-line layout properties (`render/line.rs`, L2408-2425) and fractional-zoom `dash_width` (`render/line.rs`, L2255-2267) are likewise evaluated per feature instead of hoisted once per tile or layer.
- **Unconditional basemap `glyph_plan` invalidation on GeoJSON edits.** `commit_geojson` (`crates/core/src/edits.rs`, L511-512) clears `glyph_urls` and `glyph_plan` even when no symbol layer consumes the edited source, causing every circle, line or fill drag frame to rescan all basemap symbol layers in `ensure_glyph_plan`. Guard it with `affects_symbols`, matching `publish_source_data` (L117-135).
- **Avoidable clipping work and per-triangle heap allocations.**
  - `geojson.rs` (L348-354, L455-456) clips along X before checking Y bounds, and `clip_line` (L730) runs `sqrt()` on every segment even for polygon rings and when `line_metrics` is false.
  - `clip_tri_x` (`render/mod.rs`, L4947-4974) and `query::intersects_triangle` (`query.rs`, L212-239) allocate temporary `Vec`s per clipped triangle; fixed stack arrays of length 5 and 7 avoid every heap allocation (matching the pattern in `#421`).
  - `ThinLine::draw`, `offset_distances`, `edge_anchored` and `WarpedTile::draw_path` (`render/line.rs`, L1463, L2519, L2530, L2843) allocate per-feature scratch `Vec`s that can reuse `VertexScratch`.
  - `collect_dirty_rects` (`symbol/draw.rs`, L101-172) runs full-bucket `collect_pass_items` (including `sort_key` sorting and full-bucket `owner` vectors) even when only a handful of pin instances are dirty.

### Wasm linear-memory and host-boundary overhead

Wasm linear memory never shrinks, so transient multi-megabyte peaks permanently raise isolate footprint under the 128 MB Cloudflare Workers limit.

- **Full-framebuffer clone on transparent dirty-region redraws.** When `clear.is_none()`, `render_dirty_regions` (`crates/core/src/lib.rs`, L2903-2909) and `render_inner` (L5846) clone all of `target.px` (up to 16 MiB) solely to call `into_unpremultiplied()`. Unpremultiplying directly from `&[[u8; 4]]` into the returned `Vec<u8>` removes the peak copy, and retaining straight output or updating only dirty rectangles avoids O(W * H) work on small edits.
- **Triple DEM buffer and eager heatmap allocation.** `Dem::prepare` (`render/dem.rs`, L110-143) allocates `elevations`, `data` and `Texture.px` (~3.2 MiB per 512 px tile) and runs premultiplication on `alpha = 255` pixels; a three-row rolling elevation buffer writing directly into `Texture::from_level` cuts ~2.1 MiB per tile. `draw_heatmap` (`render/heatmap.rs`, L41-52) allocates 16 B/px before checking `opacity == 0.0`, and `lib.rs` (L5756) retains it for end-of-frame reapply even when no opaque layer follows.
- **Wasm boundary copies, zero-byte allocations and redundant parsing.**
  - `withBytes` (`packages/ml2drender/src/index.ts`, L261-271) calls `alloc`/`dealloc` even for zero-length buffers (empty `exportSource` on every round, 404s, `null` state), and `fetch()` (L1106-1149) encodes the URL twice and copies both raw compressed bytes and decoded RGBA simultaneously into Wasm memory.
  - `render()` followed by `toPng()`/`toWebp()`/`toJpeg()` (`index.ts`, L615-623, L1028) copies the full RGBA image out of Wasm and immediately copies it back in for encoding.
  - `images.ts` (L68) compares caller bytes against a private copy on every `submit()` when `immutable` is false, scanning every byte of every runtime image on every pan frame. Queued `submit()` calls in `session.ts` (L227-235) run a second full-tree `capture()` without `immutable`.
  - `CompiledStyle::check` (`crates/core/src/lib.rs`, L1399-1415) re-parses every source via `VmSource::parse` immediately after `ml-style-vm`'s `validate()`, and `MapSession` init (`session.ts`, L325-363) runs both `validate_style` and `renderer_new` plus an unused `StyleSnapshot` `structuredClone` (`api.ts`, L741). `Layer::clone` (`style/mod.rs`, L32-41) resets `OnceLock<Box<PropertyPlan>>` even on untouched layers; sharing via `Rc<PropertyPlan>` keeps compiled plans intact when detaching a shared style.
  - All four bindings call `TileMatrixSet::parse` from scratch on every `tileMatrix()` call (`crates/wasm/src/lib.rs`, L1029; `crates/napi/src/lib.rs`, L58; `crates/python/src/lib.rs`, L124; `crates/apple/src/lib.rs`, L274), and Python/Apple do not cache `unitAtZoomZero` or `Projection` handles.

## Priority 2: structural refactoring

These refactors reduce ongoing maintenance cost and prepare the core for [ADR 0008](../decisions/0008-source-access.md) and [ADR 0007](../decisions/0007-host-bindings.md) without introducing speculative public traits.

1. **Split `crates/core/src/lib.rs` (14,751 lines, 21% of the repository).** Inline tests account for 8,474 lines (57.4%, L6278-14751) and can move into `#[cfg(test)]` submodules first with zero runtime risk. Follow by extracting the retained-frame / dirty-region engine into `retained.rs` (~1,108 lines) and the source store / coverage / LRU logic into `source.rs` (~1,450 lines), splitting `Source` internals by kind (`VectorTileStore`, `GeoJsonStore`, `RasterTileStore`, `DemTileStore`, `ImageStore`) as a direct foundation for ADR 0008.
2. **Consolidate pixel-retention state machines and duplicated layer dispatch.** Four separate mechanisms hold premultiplied pixels or output reservations (`PreparedBase`, `Fades::background`, `RetainedFrame` and `FrameSpace`/`OutputReservation`) with inconsistent memory accounting. Likewise, `render_inner` (765 lines) and `render_dirty_regions` (278 lines) duplicate the `LayerType` draw switch and query/unpremultiply epilogues, while `render/mod.rs` and `render/line.rs` duplicate `query_*` and `query_*_subset` loops.
3. **Move shared host geometry and `toStyle` into `crates/core`.** `tileView`, `fitLngLat`, `fitSize` and `toStyle` are hand-ported across TypeScript (`api.ts`), Python (`__init__.py`) and Swift (`MapRenderer.swift`), already producing behavioral drift (`ref` layers, `unitAtZoomZero` caching, error-handling semantics). Moving the pure calculations into `crates/core` keeps all four bindings aligned by construction. On the Node side, decoupling network fetches from the single `#queue` in `packages/ml2drender-node/src/index.ts` (L249-284) will also restore concurrent fetch overlap matching Wasm, Python and Apple.

## Proposed execution batches and verification

Execute the work in small, independently verifiable pull requests rather than one sweeping refactor:

| Batch | Scope | Verification |
| --- | --- | --- |
| 1. Correctness & cache hygiene | `session.ts` progressive-load check, `render_dirty_regions` × `RasterFades`, `SourceKind` + unified `Source` clear methods, Python/Apple cancellation & `toStyle` fixes | Regression unit tests for each bug, full `cargo test --locked`, JS/Python/Apple test suites |
| 2. Core hot-path & memory wins | `GridIndex` generation stamps, constant-paint hoisting (`draw_fill`, `LineBucket::capture`, patterns, thin lines), `commit_geojson` `affects_symbols`, stack triangle clipping, `geojson.rs` Y-cull/`sqrt`, zero-clone unpremultiply, `Dem`/`heatmap` memory cuts, `Rc<PropertyPlan>` | Zero pixel diff across render-tests and interactive replays, paired Wasm timing & peak linear-memory comparison, cold first-render non-regression |
| 3. Host boundary & session overhead | `withBytes` zero-len short-circuit, `provide_decoded` single-copy, `images.ts` dirty tracking, queued `submit()` capture fix, `CompiledStyle::check` single source parse, `TileMatrixSet`/`Projection` caching | Paired session/tile replays, Wasm binary size check (raw and `gzip -9`), `pnpm -r typecheck` |
| 4. Structural decomposition | Move `lib.rs` inline tests to submodules, extract `retained.rs` and `source.rs`, unify `render_inner`/`render_dirty_regions` dispatch, move shared binding geometry/`toStyle` into `crates/core` | Behavior-preserving diffs, full workspace + `wasm32-unknown-unknown` clippy `-D warnings`, cross-binding parity tests |

## Next check

Start with Batch 1 regression tests and fixes (especially progressive inline GeoJSON edits, `RasterFades` under dirty-region redraws, and `Source` cache clearing), then measure Batch 2's CPU and Wasm linear-memory savings on paired city-tile and 100k-feature replays before landing the structural splits in Batch 4.
