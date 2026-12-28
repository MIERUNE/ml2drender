---
type: Issue
title: Core cleanup, hotspots and binding drift
status: draft
---

# Core cleanup, hotspots and binding drift

Which renderer and binding changes still need a correctness check or a measurement before the next refactor?

## Current status

The [original audit](https://github.com/MIERUNE/ml2drender/blob/d5350b44/docs/issues/core-cleanup-and-hotspots.md) covered `1c1751f` and `671f41c`. The table tracks the changes merged through `180347df`. The historical findings below use the old line numbers and describe behavior at the time of the audit.

| Area | Landed | Remaining work |
| --- | --- | --- |
| Frame retention | #418 added integer pans, #423 preserved raster fades on empty redraws, #426 shared vector drawing and reused DEM inputs, #442 moved renderer tests out of `lib.rs`, and #464 shared retained output with the host. | Keep the full draw and partial redraw paths in agreement when extending a layer type. Check both picking modes. |
| Source lifetime | #424 kept downloads across inline edits. #438 fixed stale export geometry and #439 removed stale expiry and slice records. | Track the typed source and tile invalidation work in [#459](https://github.com/MIERUNE/ml2drender/pull/459) separately from frame reuse. Check tile retention across source replacement. |
| Drawing and picking | #429 fixed projected DEM occlusion and reduced scratch storage. #435 shared symbol ordering, #443 unified full and subset indexing, and #448 shared projected tile lookup and Jacobian helpers. | Verify packed and unpacked paths against the same edited-line query cases. Check scene capture at the antimeridian. |
| Bindings | #431 added Node disposal. #437 addressed Python and Apple cancellation and ref layers. #457 fixed Node worker lifetime and cancellation. #425 and #454 reused projection parsing. #453 added per-source attribution and shared Python renderers across threads. | Compare the camera helpers across bindings on the same extents, rounding boundaries and margins before moving them. |
| Runtime cost | #428 reduced allocations and constant evaluation. #430 kept unrelated glyph plans, #445 deferred heatmap buffers, #447 reduced boundary copies, and #452 reused scratch and streamed query JSON. Progressive pans now silence tile arrivals outside the current gaps. | Measure symbol layout scan creation across tiles before changing the lifetime of a scan. |
| Structure and size | #451 split reprojection code and moved `TileMatrixSet` into the projection crate. #434 and #446 reduced Wasm size. | Use the [Wasm measurements](../measurements/wasm-functions.md) and paired render times to evaluate further changes. |

### Color relief across views

Resolved after the audit. Mercator, globe and projected views now share a color ramp whose stops are packed once per layer using the source DEM encoding. Packing uses double precision and sampling uses single precision. This can change Mercator colors close to half steps as well as direct rendering with closely spaced stops. For example, a uniform 100 m Mapbox tile with a black-to-white ramp from 99.96 to 100.06 m should sample black in every view. The old globe path sampled gray.

Run `cargo test -p ml2drender --lib uniform_dem_uses_the_same_color_stops_in_every_view` for Mapbox and Terrarium, and `cargo test -p ml2drender --lib color_relief_handles_coincident_encoded_stops` for boundaries that collapse to a single value. With the GL JS fixtures installed, run `cargo run -p ml2drender-cli -- render-tests color-relief` to check the reference images.

## Frame invalidation

After #464 the settled frame shares straight RGBA pixels with the host. The next edit copies them only if another owner still holds a snapshot. The scroll shift and dirty rectangles describe changes since the previous output.

`crates/core/src/frame_cache.rs` handles static prefixes, glyph delivery and invalidation. `crates/core/src/retained.rs` owns the settled frame, bounded edit bookkeeping, integer scroll reuse and partial redraw. The caller still controls the camera, resource delivery and the full draw. [ADR 0004](../decisions/0004-reactivity.md) describes the host contract.

- A camera or scene change discards the prepared base, retained pixels and placement. An eligible integer pan can save the old frame and reuse the overlap after the camera change.
- Only the ticket that prepared a static base may cancel it. A late cancellation must leave the new base and its reservation in place (`tests/output.rs`).
- Switching glyph providers retires pending URLs and keeps the prefix below the first symbol (`tests/glyphs.rs`). A change to symbol layout or images also clears the matching history.
- A glyph delivery keeps an eligible base below the first symbol. A URL that also changes scene content requires full invalidation.
- GeoJSON and feature-state edits share the fallback to a full draw when any edit cannot be bounded. A state-dependent size requires both the old and the new painted extent.
- The full and partial draw paths share one eligibility check per frame. A partial draw also requires compatible dimensions, animation state and picking data. If symbol placement cannot be updated safely, the renderer discards the old frame and draws again.

The [paired Wasm replay](../measurements/vector-draw.md) covers full redraws, integer pans and geometry edits. The native tests also exercise the rectangle budget, the query index fallback and stale feature-state revisions.

## Next check

`RawLines` stores plain points and an optional packed path. A projected bucket with packed points leaves the plain vector empty. Keep unpacking behind a common path reader and verify that rendering and indexing see the same edited vertices, including exceptional coordinates. Compare ordinary Mercator timing as well as projected views before adopting a new representation.

## Historical audit

### Priority 0: correctness and cache-integrity hazards

The initial review flagged silent cache loss, wrong occlusion and stale entries.

- **Progressive inline GeoJSON edits reinstantiate the Wasm module.** In `packages/ml2drender/src/session.ts` (L317-326), `previous.loading && base?.sources !== style.sources` compares the whole `sources` map by reference. Editing an inline GeoJSON source while remote tiles or glyphs are still arriving triggers `initialize()`, throwing away the live Wasm instance and every cached tile, glyph range and sprite. Check only whether remote (URL-backed) sources were removed or had their fetch configuration changed.
- **Five missed cache clears across nine manual `Source` invalidation sites.** `Source` (`crates/core/src/lib.rs`, L273-308) exposes seven cache fields directly and dispatches on `ty: String` in 37 places. Call sites routinely omit subsets: `set_export_source` (L3558-3567) and `set_compiled_style` (L1732-1738) miss `buckets`, `last_used`, `slice_last_used` and `stale_tiles`; `Source::include_layer_inputs` (`crates/core/src/edits.rs`, L51-65) and `enable_feature_queries` (`crates/core/src/query.rs`, L48-56) miss `last_used` and `stale_tiles`; stale-tile refresh in `provide_resource` (`lib.rs`, L4797-4803) misses `slice_last_used`; and `Source::reuse_from` (`lib.rs`, L368-392) preserves `old.stale_tiles` even when `!can_reuse_tiles`. Replace `ty: String` with a typed enum and centralize invalidation into `clear_tiles()`, `clear_derived()` and `invalidate_tile(id)`.
- **Direct projected DEM scalar fallbacks bypass occlusion culling.** In `crates/core/src/render/dem.rs` (L1020, L1051, L1280, L1365), the SIMD path (`x4::blend_row4`) checks `dst.cull` occlusion, whereas the duplicated scalar seam-fallback and trailing-pixel loops call `dst.blend(...)` directly without checking `dst.visible(...)`. Extract one shared scalar helper and restore the occlusion check.
- **Python and Apple bindings drop the entire cached renderer on any fetch error or cancellation.** Unlike the Wasm and Node backends, `crates/python/python/ml2drender/__init__.py` (L604-608) and `crates/apple/Sources/Ml2drender/MapRenderer.swift` (L470-474) unconditionally reset `_current = None` / `current = nil` in their outer exception handlers. A single cancelled tile request during panning or a transient HTTP 500 evicts the compiled style and all cached tiles, glyphs and sprites. In the same two bindings, `toStyle()` also omits `ref` layer resolution (`api.ts`, L670-687), leaving child layers of replaced sources broken.
- **Resolved in `#423` (`671f41c`):** `render_dirty_regions` previously dropped `RasterFades` history on offscreen edits (`rects.is_empty()`) and could retain frames during active raster crossfades. `#423` fixed both; the remaining redundant per-rect `resolve_fades` call when `rects.len() >= 2` is tracked under the dispatch cleanup in Priority 2.

### Priority 1: clear CPU, allocation and memory hotspots

These are localized inefficiencies with straightforward fixes and no architectural ambiguity.

#### Rendering and geometry hot paths

- **`GridIndex` O(N^2) per-query allocations.** `GridIndex::hit_test` and `hit_test_circle` (`crates/core/src/symbol/placement.rs`, L115-116, L154-155) allocate and zero-fill `vec![false; self.boxes.len()]` and `vec![false; self.circles.len()]` on every single collision query. Measured in #430: removing the lists makes no measurable difference with 24 label layers. Testing an entry twice has no side effects, so #430 drops them without a replacement.
- **Feature-constant properties re-evaluated inside per-feature loops.**
  - In `draw_fill` (`crates/core/src/render/mod.rs`, L3365-3416), when `shared_paint` is true and feature queries are enabled (`capturing`), `fill_scan` is skipped and every feature falls back to calling `ctx.paint(...)` for constant fill colors and opacities.
  - In `draw_line` (`crates/core/src/render/line.rs`, L1791) calling `LineBucket::capture` (L1113-1180), any data-driven color forces per-feature VM evaluation of constant `line-width`, `line-gap-width` and `line-offset`, while the inner `project` closure recomputes `world_range(&tf.tile)` and `tile_px(&tf.tile)` per vertex.
  - Feature-constant `fill-pattern` and `line-pattern` (`render/mod.rs`, L3421-3427; `render/line.rs`, L2347-2358), thin-line layout properties (`render/line.rs`, L2408-2425) and fractional-zoom `dash_width` (`render/line.rs`, L2255-2267) are likewise evaluated per feature instead of hoisted once per tile or layer.
- **Unconditional basemap `glyph_plan` invalidation on GeoJSON edits.** `commit_geojson` (`crates/core/src/edits.rs`, L511-512) clears `glyph_urls` and `glyph_plan` even when no symbol layer consumes the edited source, causing every circle, line or fill drag frame to rescan all basemap symbol layers in `ensure_glyph_plan`. #430 guards it with the check that `publish_source_data` uses.
- **Avoidable clipping work, per-triangle allocations and unclipped compositing.**
  - `geojson.rs` (L348-354, L455-456) clips along X before checking Y bounds, and `clip_line` (L730) runs `sqrt()` on every segment even for polygon rings and when `line_metrics` is false.
  - `clip_tri_x` (`render/mod.rs`, L4947-4974) and `query::intersects_triangle` (`query.rs`, L212-239) allocate temporary `Vec`s per clipped triangle; fixed stack arrays of length 5 and 7 avoid every heap allocation (matching `#421`).
  - `ThinLine::draw`, `offset_distances`, `edge_anchored` and `WarpedTile::draw_path` (`render/line.rs`, L1463, L2519, L2530, L2843) allocate per-feature scratch `Vec`s that can reuse `VertexScratch`, and `edge_triangles` (`render/mod.rs`, L3511, L5054-5065) allocates a fresh `Earcut` instead of reusing `draw_fill`'s scratch buffers.
  - `collect_dirty_rects` (`symbol/draw.rs`, L101-172) runs full-bucket `collect_pass_items` (including `sort_key` sorting and full-bucket `owner` vectors) even when only a handful of pin instances are dirty.
  - `Target::composite` (`render/raster.rs`, L622-662) iterates all `w * h` pixels instead of respecting `self.clip` on margin-cropped or clipped layers using `*-layer-opacity` or `*-layer-blend`.
- **Redundant parsing and intermediate allocations in export, transitions and queries.**
  - `export_tile` (`crates/core/src/lib.rs`, L3611) calls `Style::parse(json!(...))` on every exported raster/image tile solely to construct default `RasterParams`, and `export_vector` (L3729-3730) serializes every edge-crossing polygon's properties to a JSON `String` purely as an `IndexMap` deduplication key.
  - `transition::state_changes` (`crates/core/src/transition.rs`, L477-493, L532-553) re-parses paint property names, deduplicates in O(K^2) and allocates a fresh `BTreeSet<String>` per property per layer instead of reusing `style.state_readers`.
  - `query.rs` (L95-99, L460-489) calls `Properties::to_object()` + `v.to_json()` and builds nested `Vec` geometries per hit solely to stream into `serde_json::Serializer`.

#### Wasm linear-memory and host-boundary overhead

Wasm linear memory never shrinks, so transient multi-megabyte peaks permanently raise isolate footprint under the 128 MB Cloudflare Workers limit.

- **Full-framebuffer clone on transparent dirty-region redraws.** When `clear.is_none()`, `render_dirty_regions` (`crates/core/src/lib.rs`, L2903-2909) and `render_inner` (L5846) clone all of `target.px` (up to 16 MiB) solely to call `into_unpremultiplied()`. Unpremultiplying directly from `&[[u8; 4]]` into the returned `Vec<u8>` removes the peak copy, and retaining straight output or updating only dirty rectangles avoids O(W * H) work on small edits.
- **Triple DEM buffer, eager heatmap allocation and deep `Mask::clone()`.**
  - `Dem::prepare` (`render/dem.rs`, L110-143) allocates `elevations`, `data` and `Texture.px` (~3.2 MiB per 512 px tile) and runs premultiplication on `alpha = 255` pixels; a three-row rolling elevation buffer writing directly into `Texture::from_level` cuts ~2.1 MiB per tile.
  - `draw_heatmap` (`render/heatmap.rs`, L41-52) allocates 16 B/px before checking `opacity == 0.0`, and `lib.rs` (L5756) retains it for end-of-frame reapply even when no opaque layer follows.
  - `FeatureIndex::begin_tile` (`query/tile.rs`, L11; `render/raster.rs`, L716-733) deep-clones `Coverage::Rows` (~16 KiB) and `Coverage::Pixels` (~128 KiB) on every queryable fill/line layer × tile in rotated or projected views; wrapping both in `Arc` eliminates the copies.
- **Wasm boundary copies, zero-byte allocations and redundant parsing.**
  - `withBytes` (`packages/ml2drender/src/index.ts`, L261-271) calls `alloc`/`dealloc` even for zero-length buffers (empty `exportSource` on every round, 404s, `null` state), and `fetch()` (L1106-1149) encodes the URL twice and copies both raw compressed bytes and decoded RGBA simultaneously into Wasm memory.
  - `render()` followed by `toPng()`/`toWebp()`/`toJpeg()` (`index.ts`, L615-623, L1028) copies the full RGBA image out of Wasm and immediately copies it back in for encoding.
  - `BaseMapRenderer.editLayers()` (`api.ts`, L747-752, L875-877) runs `JSON.stringify` and then `StyleSnapshot.record()` immediately `JSON.parse`s the string it just built; direct `featureState` (`api.ts`, L575-582) bypasses incremental `renderer_sync_feature_states` deltas.
  - `CompiledStyle::check` (`crates/core/src/lib.rs`, L1399-1415) re-parses every source via `VmSource::parse` immediately after `ml-style-vm`'s `validate()`, and `MapSession` init (`session.ts`, L325-363) runs both `validate_style` and `renderer_new` plus an unused `StyleSnapshot` `structuredClone` (`api.ts`, L741). `Layer::clone` (`style/mod.rs`, L32-41) resets `OnceLock<Box<PropertyPlan>>` even on untouched layers; sharing via `Rc<PropertyPlan>` keeps compiled plans intact when detaching a shared style.
- **`MapSession` images, queued submits and overlay composition.**
  - `images.ts` (L68) compares caller bytes against a private copy on every `submit()` when `immutable` is false, scanning every byte of every runtime image on every pan frame.
  - Queued `submit()` calls in `session.ts` (L227-235) run a second full-tree `capture()` without `immutable`.
  - In `overlays.ts`, `composeStyle()` (L166-169 → `snapshot.ts`, L340) rebuilds fresh `projection`/`sky`/`light`/`terrain` objects when `@`-prefixed keys appear, causing every overlay edit to fall back to a full `setStyle`; `baseLayers` only caches `!scope` (L69-81, L144-156), walking unchanged overlay layers twice; `validateOverlays` (L231-239) compares by array position rather than `overlay.scope`, re-validating every subsequent overlay when overlay 0 changes; and `composeState()` (`session.ts`, L126-129; `overlays.ts`, L192-214) couples `globalState` and `featureState` invalidation.
- **Cross-binding FFI copies and repeated projection/grid parsing.**
  - All four bindings call `TileMatrixSet::parse` from scratch on every `tileMatrix()` call (`crates/wasm/src/lib.rs`, L1029; `crates/napi/src/lib.rs`, L58; `crates/python/src/lib.rs`, L124; `crates/apple/src/lib.rs`, L274), and Python/Apple do not cache `unitAtZoomZero` or `Projection` handles.
  - Apple's `withUTF8` (`Core.swift`, L10-19) and Rust `text()` (`crates/apple/src/lib.rs`, L62-64) allocate two copies for every string argument, while `take()` copies full rendered/encoded buffers instead of using `Data(bytesNoCopy:deallocator:)`. Python (`__init__.py`, L570-571) re-sends and re-parses `set_global_state` and `set_feature_states` JSON on every fetch round.

#### Wasm binary size and monomorphization bloat

At revision `1c1751f`, the production `wasm32-unknown-unknown` binary (`cargo build --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm`, with `+simd128` from `.cargo/config.toml` and `strip = true`) is **5,460,189 B raw / 1,900,728 B `gzip -9`**: `Code` accounts for 5,123,937 B (93.84% raw, 1,738,502 B `gzip -9`) and `Data` for 328,316 B (6.01% raw, 157,752 B `gzip -9`). A matching unstripped SIMD build (`CARGO_PROFILE_WASM_STRIP=none`, `Code` 5,123,987 B across 3,471 functions) breaks down by owning crate as `ml2drender` 37.2% (1,903 KB), `ml_style_vm` 18.8% (960 KB), `core` 15.7% (803 KB, dominated by `core::slice::sort` at 475.8 KB raw / ~131 KB gz across 390 functions and `core::ptr::drop_glue` at 163.6 KB), `hashbrown` 5.3% (269 KB, 107 `reserve_rehash` copies), `alloc` 4.3% (220 KB), image codecs (`image_webp`, `zune_jpeg`, `jpeg_encoder`, `png`, `miniz_oxide`, `fdeflate`, ~409 KB raw; `extra-encoders` ~91 KB raw / ~28 KB gz is already feature-gated), `serde_json` (~220 KB raw including generics) and `i_overlay` (190.2 KB raw / ~62.4 KB gz including 87 dedicated sort functions, used only by `crate::union` at `crates/core/src/lib.rs`, L1302).

- **Closure-generic monomorphization duplicates in symbol drawing and feature queries.** `collect_dirty_rects` (`crates/core/src/symbol/draw.rs`, L101) and `collect_pass_items` (L273) take `include: impl Fn(usize, usize) -> bool`, emitting two copies of `collect_dirty_rects` (28.7 KB raw) and six monomorphizations of `collect_pass_items` plus `Vec<Item>::sort_by` (24.7 KB raw). Changing `include` to `Option<&dyn Fn(usize, usize) -> bool>` collapses all duplicates while keeping `draw_pass` free of indirect calls (`None`). Likewise, `FeatureIndex::symbols` (`crates/core/src/query/symbol.rs`, L54) takes `source: impl Fn(usize) -> Option<&'a mvt::Layer>`, duplicating the function and three `core::slice::sort` instantiations across `render_inner` and `render_dirty_regions` (36.7 KB raw / ~8.3 KB gz); `&dyn Fn` is called only once per tile bucket.
- **Cold and small-slice `core::slice::sort` instantiations (227.8 KB raw / ~57 KB gz in `ml2drender`).** Under `opt-level = 3`, each `(T, closure)` driftsort/ipnsort call site expands 6–13 KB, including six distinct `Vec<usize>` sorts (61 KB), three `(usize, Option<LayerGlobalStateKeys>)` sorts (15.3 KB), two 4-tuple `TileFeatures` sorts (12 KB), and `[(usize, usize, bool)]::sort_unstable_by_key` in `draw_fill` (7.2 KB, even though the tuple is already `Ord`). Keep `std::slice::sort` for genuinely hot large slices and consolidate cold or small-slice sorts via shared comparators, `Ord` keys or a small non-monomorphized sort helper.
- **Upstream `ml-style-vm` monomorphizations.** In [ml-style-vm](https://github.com/MIERUNE/ml-style-vm), `MatcherScan::evaluate_many` invokes `LayerScan::evaluate_batch` with two distinct closure pairs, emitting two ~29 KB copies of `LayerScan::batch_with_host` (67.9 KB raw / ~20 KB gz including closures), and `intl::nfd::decomposed` expands 5.4 KB of driftsort to sort combining marks (typically 2–4 elements, where a tiny insertion sort with `O(n)` counting-sort fallback is both smaller and faster). Tracked in `#434` (−154,488 B raw / −29,861 B `gzip -9` on `ml2drender_wasm.wasm`) and [ml-style-vm#220](https://github.com/MIERUNE/ml-style-vm/pull/220) (an additional −43,658 B raw / −12,126 B `gzip -9`; combined −198,146 B raw / −41,987 B `gzip -9`).
- **Measured non-targets to leave alone.** Keep hot SIMD rasterization kernels (`x4::triangle`/`quad` 59 KB, `draw_sdf_glyph_*` 29.5 KB, `line::draw_feature` 35 KB) monomorphized, and let `render_inner` (75 KB), `render_dirty_regions` (53 KB) and `with_tiles` (15.8 KB) shrink naturally through Batch 4 dispatch unification. Keep `serde_json`'s `float_roundtrip` feature (`serde_json::lexical`, 33.2 KB raw / ~6.8 KB gz): it is also required by `ml-style-vm`, and disabling it fails the upstream `to-number/2-ary` and `to-number/basic` expression tests (`6.02e-23` parses as `6.019999999999999e-23`). Two other suspected dependency issues measured benign: `unicode-normalization` contributes only 79 B (`is_combining_mark`, no large table), and `miniz_oxide` 0.8 and 0.9 split cleanly across inflate (0.8) and deflate (0.9) without duplicating functions.

### Priority 2: structural refactoring

These refactors reduce ongoing maintenance cost and prepare the core for [ADR 0008](../decisions/0008-source-access.md) and [ADR 0007](../decisions/0007-host-bindings.md) without introducing speculative public traits.

1. **Split `crates/core/src/lib.rs` (14,751 lines, 21% of the repository).** Inline tests account for 8,474 lines (57.4%, L6278-14751) and can move into `#[cfg(test)]` submodules first with zero runtime risk. Follow by extracting the retained-frame / dirty-region engine into `retained.rs` (~1,108 lines) and the source store / coverage / LRU logic into `source.rs` (~1,450 lines), splitting `Source` internals by kind (`VectorTileStore`, `GeoJsonStore`, `RasterTileStore`, `DemTileStore`, `ImageStore`) as a direct foundation for ADR 0008.
2. **Consolidate pixel-retention state machines and duplicated layer dispatch.** Four separate mechanisms hold premultiplied pixels or output reservations (`PreparedBase`, `Fades::background`, `RetainedFrame` and `FrameSpace`/`OutputReservation`) with inconsistent memory accounting. Likewise, `render_inner` (765 lines) and `render_dirty_regions` (278 lines) duplicate the `LayerType` draw switch and query/unpremultiply epilogues (including running `draw_raster` / `resolve_fades` per dirty rect), while `render/mod.rs` and `render/line.rs` duplicate `query_*` and `query_*_subset` loops and `render/dem.rs` duplicates scalar sampling loops.
3. **Move shared host geometry and `toStyle` into `crates/core` and close binding parity gaps.** `tileView`, `fitLngLat`, `fitSize` and `toStyle` are hand-ported across TypeScript (`api.ts`), Python (`__init__.py`) and Swift (`MapRenderer.swift`), already producing behavioral drift (`ref` layers, `unitAtZoomZero` caching, error-handling semantics). Moving the pure calculations into `crates/core` keeps all four bindings aligned by construction. On the Node side, decoupling network fetches from the single `#queue` in `packages/ml2drender-node/src/index.ts` (L249-284) will restore concurrent fetch overlap matching Wasm, Python and Apple. Remaining binding parity gaps to track: Apple lacks `globalState` and `featureState`; Python and Apple lack `project`/`unproject`, `setStyle`/`editLayers`, `dispose`/`close` and `reuse_projected_views`.

### Second audit

A separate audit of the same revision `1c1751f` confirmed several items above. Four pull requests address some of them:

| Pull request | Items | Result |
| --- | --- | --- |
| #424 | Progressive inline GeoJSON edits | Moving a point for 85 frames over loading tiles creates 1 Wasm instance instead of 85 and aborts no downloads instead of 336. Before the fix, loading never finished. |
| #425 | Projection parsing in Node | Converting consecutive points of one CRS takes 0.46 µs per point instead of 11.6 µs. `TileMatrixSet` parsing is unchanged. |
| #426 | Shared fill, line and circle dispatch, heatmaps with zero opacity, repeated DEM preparation | Redrawing one moved point over 512 px hillshade tiles takes 0.08 ms instead of 2.33 ms (native). Retained frames keep the prepared tiles. The buffers inside `Dem::prepare` are unchanged. |
| #430 | `glyph_plan` invalidation, `GridIndex` allocations | Moving one point under 24 label layers takes about 1.8 ms per frame instead of 2.4 ms (Wasm). All of the gain comes from `glyph_plan`. Panning is unchanged. |

A progressive pan across 64 adjacent tiles at z7 exposed another source of redundant work. With one tile per 64 px view and all responses delayed until the last view, redrawing on each notification produced 64 extra frames. Keeping notifications for current requests and overlapping preview tiles reduced this to one extra frame. All 64 downloads still completed.

The following items from the audit were based on code inspection alone.

- **Node frees renderers only on garbage collection.** `Renderer` in `crates/napi/src/lib.rs` has no `dispose`, and the package only drops its reference. Tiles and buckets stay allocated after `dispose()`, cache expiry and every `ttlMs: 0` render. Measure resident memory over a few hundred renders first.
- **Color-relief stops differ between views.** Flat Mercator rounds elevation stops through the DEM encoding. Direct drawing for globe and projected views (`render/dem.rs`) uses the raw values, so colors near a stop can differ. Check both against GL JS before changing either.
- **Scene capture handles the globe antimeridian differently.** `capture_scene` (`render/line.rs`) drops points outside the tile on a globe and ignores `world_range` elsewhere. `capture` does the opposite. This affects only the `scene-capture` feature.
- **`ThinLine` is almost unreachable.** `PathPainter` handles most thin lines first. Building a layout per feature for solid lines could remove about 400 lines, but it changes the edges of lines with data-driven joins or caps.
- **`Warp::owners` is used only by tests.** Production code uses `for_each_owner_run`.

One suspicion was wrong. Dirty rectangles evaluate `line-miter-limit` at the map zoom and buckets at the tile zoom, but this leaves no stale pixels: the 8-bit extrusion limits a join to about 2.03 times the half width, and the padding always allows 2.05.
