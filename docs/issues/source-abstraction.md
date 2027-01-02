---
type: Issue
title: Source abstraction beyond quadtree tiles
status: draft
---

# Source abstraction beyond quadtree tiles

Can the core accept untiled vector sources, other tile grids and raster windows without slowing the existing MVT and Web Mercator paths? [ADR 0008](../decisions/0008-source-access.md) proposes the boundary. This issue tracks the batch contract, the traps to test and the prototypes needed before adopting it.

## Where the code stands

Retrieval is already separate from drawing. The host fetches and the core decodes. MVT and GeoJSON share the same drawing code, but only because GeoJSON is cut into internal tiles first. `TileFeatures` in `crates/core/src/render/bucket.rs` requires a `RenderTile`, a `Mask` and an `mvt::Layer`. There is no direct input for untiled batches, other tile grids or raster windows.

The drawing code itself depends less on the quadtree than its input type suggests. Triangulation, line tessellation, symbol layout and rasterization work on local coordinates and screen triangles. A tile from another grid needs the same local transform and clip mask. The quadtree assumption lives mostly in coverage planning (`TileId { z, x, y }`) and in the way `TileFeatures` ties its parts together.

[Spatial invalidation](spatial-invalidation.md#replacing-a-small-geojson-source) already separates the unit of data replacement from the region repainted. A host can replace a marker source in full while the renderer redraws only the old and new footprints. A future batch interface should preserve that option without requiring stable IDs for every input.

Two parts of the current code matter for hierarchical sources. A [`Resource`](../../crates/core/src/lib.rs) is identified only by its URL, and `provide` matches responses by URL, so two byte ranges of one file cannot be told apart. `Renderer::resolve` already draws the nearest loaded ancestor when a raster or sparse vector tile is confirmed missing, and previews can use resident ancestors while tiles load.

### What makes the tile assumption harder to remove

Checked at `d1d65741`. None of this blocks untiled input today, but each further optimization on top of it adds code to change later. The [first prototype](../measurements/untiled-batches.md) drew fills and lines next to this code without changing the frame format.

| Area | Current unit | Direction that keeps the option open |
| --- | --- | --- |
| [WebGPU meshes](../../crates/core/src/gpu.rs) | The key is `(layer index, RenderTile)`. Retained meshes, patches and hits follow it. | Key new code by batch. A tile is one kind of batch. |
| [Drawing input](../../crates/core/src/render/bucket.rs) | `TileFeatures` always carries a tile, a mask and an `mvt::Layer`. The extent of 8192 also appears in fill, line, symbol and projection code. | Pass the local transform and an optional mask separately from the tile address. |
| [GeoJSON edits](../../crates/core/src/geojson.rs) | Large edited tiles keep row ordinals and are patched in place. | Describe the change by feature ID and revision, and let each consumer map it to its own storage. `FeatureSet` in the JavaScript package already edits by ID. |
| Public results | The GPU frame format is private. Source queries return geometry cut and rounded by tiles. | Keep the frame format private until an untiled batch has passed through it. Document that applications look up the original geometry by ID. |

The Sans-IO boundary, style evaluation and projection formulas do not depend on tiles. GPU positions are `f32` values relative to the tile, so an untiled batch with its own origin can use the same vertex format.

## Constraints on a batch

1. **Dispatch once per batch.** A frame visits few batches per layer. Choose the format and coordinate space outside the feature loop, with no dynamic call per feature.
2. **Leave `mvt::Layer` alone.** Do not copy decoded tiles into a general feature type. Keep compact integer geometry and shared attribute tables for MVT, and give external sources their own contiguous layout. Both can expose the same light row accessor to [style evaluation](../decisions/0003-style-evaluation-boundary.md).
3. **Make masks and buckets optional.** Tiled sources need clip masks so that translucent fills and strokes do not blend twice at borders, and they cache buckets by tile. An untiled chunk has no mask and caches by revision.
4. **Keep XYZ addressing in the XYZ source.** Each source can select data at the detail needed for a view. Its retrieval keys remain opaque to the drawing code.
5. **Identify a batch without a tile.** A batch has an ID, a revision, an origin with a transform to its coordinate space, and an optional mask.
6. **State the coordinate space.** Data in the CRS of the output should reach the screen without a round trip through longitude and latitude or Web Mercator. Datum transformation stays in the host. Input in another datum is converted before it reaches the renderer.

## Hierarchical sources

Use these cases to test the proposed boundary before fixing a batch API. A hierarchy node, a fetch and a drawable batch can have different identities and lifetimes. Keep the source's addressing rules separate from any Morton or Hilbert ordering used to speed up local searches. A source with an existing index should be usable without building a second tree. For byte-range reads, key cached data by resource identity, revision and byte interval so that a file update cannot mix old hierarchy pages with new payloads.

| Source | Test case | Failure to catch |
| --- | --- | --- |
| [3D Tiles 1.1](https://docs.ogc.org/cs/22-025r4/22-025r4.pdf#page=37) | Refine a parent with two visible children. Delay one child, fail one, and leave one without content. Test inherited `REPLACE` and `ADD`, a child that overrides its parent's mode, and a tile with multiple contents. | Replacement opens a hole, draws overlapping copies or waits forever for an empty or failed child. Additive refinement drops the parent. The first response marks the entire tile ready. |
| [COPC](https://copc.io/) | Follow an octree entry with `pointCount = -1` to another hierarchy page. Visit a node with zero points and a populated child. Fetch two different byte ranges from one file. | The reader decodes a page as points, skips descendants or caches different chunks under one URL. |
| [Entwine Point Tile](https://entwine.io/en/latest/entwine-point-tile.html) | Deliver an additive point hierarchy as separate resources. Use its own fixture. EPT omits nodes with zero points and treats a missing child key as the end of a branch, so it cannot express the empty COPC node above. | Traversal assumes one file or loses points from coarser levels. |

First check whether the boundary can express the existing ancestor fallback without changing its output. Then replay small synthetic hierarchies without a 3D renderer. Track three sets separately. The view requests detail, the cache holds available data, and the last successfully presented frame identifies the batches and revisions used for picking. Test a parent P with two visible children A and B. In this example replacement switches the whole parent at once.

| Event | Replacement shown and pickable | Addition shown and pickable |
| --- | --- | --- |
| Only P is ready and its frame is presented. | P | P |
| A is ready and the next frame is presented. | P | P and A |
| B arrives but presentation fails. | P | P and A |
| Presentation succeeds on retry. | A and B | P, A and B |

Probe a feature unique to each batch after every step. Repeat with reversed arrival order and a late response after a camera change.

- **Replacement.** Keep the parent until every visible child is resolved. An empty leaf is resolved and leaves nothing to draw. An empty child with children of its own depends on them. Decide what a failed child does, since waiting for it would keep the parent forever. Pan a child into view after its siblings have replaced the parent.
- **Addition.** Retain ancestor contributions as children arrive.
- **Determinism.** Given the same view, available data and budget, choose the same batches for the next frame regardless of arrival order or earlier cameras. A point budget needs a fixed order for the nodes it drops. Otherwise an incremental frame cannot match a fresh renderer given the same data.
- **Single image.** Nothing intermediate is shown, so a replaced parent's content need not be fetched. Its hierarchy entry may still be needed to find the children. Additive ancestors are part of the final image and must be fetched.

Let the source interpret its detail metric. For example, a 3D Tiles source can project geometric error into pixels, while a COPC source can estimate projected point spacing and apply a point budget. The host schedules I/O and can merge adjacent ranges independently of the selected nodes.

Drawing can use the same hierarchy for a different question. The source decides what to fetch and at what detail. Drawing decides which of the resident data to visit and in what order. Pass conservative bounds, their coordinate space and any existing parent links. Distinguish the bounds of a single payload from bounds that cover a whole subtree. Only the latter can exclude all descendants. Drawing may subdivide a coarse batch further but should not have to. [Rendering backends](rendering-backends.md#spatial-indexes-for-drawing) covers that side.

See [Spatial indexes for 2D and 3D](spatial-indexes.md) for when to reuse a source hierarchy, scan a batch or build a local index.

These experiments leave [3D rendering](rendering-backends.md) and the existing 2D fast path unchanged.

## Traps to test

- **Precision of a batch.** Tile coordinates stay exact in `f32` at high zoom. Longitude, latitude and projected meters do not. Subtract a batch or view origin in `f64` before producing `f32` values.
- **Order and duplicates.** Chunks of an untiled source can overlap without clipping. Each feature must belong to one chunk, and batches must paint in a fixed order that does not depend on arrival.
- **GeoJSON compatibility.** Styles that rely on `geojson-vt` simplification, buffers and clustering keep the internal tiles. Even with `tolerance: 0` that path rounds coordinates to an extent of 8192, so an exact path must be a separate, explicit choice. [A higher `maxzoom`](#precision-of-tiled-geojson) makes the rounding smaller.
- **Queries after an update.** The frame on screen keeps the shapes and features it needs. Releasing or replacing the source must not change its answers.

## Precision of tiled GeoJSON

Display precision alone may not need an untiled path. `GeoJsonIndex` keeps the source coordinates as `f64` and rounds them when it cuts a tile. Above the source's `maxzoom` the renderer enlarges the rounded tile instead of cutting a finer one. The spacing of the grid is the width of a tile divided by 8192.

| Source `maxzoom` | Grid spacing at the equator | At 35.7° north | CSS pixels at map zoom 22 |
| ---: | ---: | ---: | ---: |
| 18 (default) | 18.7 mm | 15.2 mm | 1 |
| 22 | 1.2 mm | 0.9 mm | 1/16 |

The values follow from the circumference of Web Mercator, 40,075,017 m. They are calculated, not measured. Two options need no new input type.

- **Raise `maxzoom` on sources that are edited.** This works today. Do it only on those sources. Tiles are simplified below `maxzoom`, so with 22 a map at zoom 18 can move a line by up to 0.375 px, about 9 cm in Tokyo, where the default of 18 keeps every vertex. Setting `tolerance: 0` avoids this. Measure tile cutting, edit time and memory on a large collection before changing a default, because more zoom levels then have their own tiles.
- **Cut from the source coordinates at the zoom of the view.** This removes the limit for every GeoJSON source, but it departs from the zoom at which GL JS stops cutting tiles. Check styles that read `line-gradient`, dashes and labels across the change.

Vector tiles cannot gain precision this way. Their coordinates were rounded when the tiles were made.

## Prototypes

Each candidate should fail in a way that tells us something.

| Source | How to exercise the boundary | Failure to catch |
| --- | --- | --- |
| MVT over HTTP or in an archive | Deliver identical tiles in different orders and keep the native batches. | Arrival order changes blending or label priority. |
| Indexed file or paginated service | Return the same rows in different batches and compare with an unfiltered scan. Include missing attributes and geometry outside the view that paints into it. | A page limit is mistaken for complete coverage, or a filter drops a contributor. |
| Editable features in memory | Move a feature between batches. Delay a response for its old position until after the edit. | A stale result restores the old position or hides the new hit. |
| Tile grid that is not a quadtree | Use scales that are not powers of two or a projected CRS. | Tile borders show seams, or buckets are not reused. |
| Windowed raster | Split a reference image into windows with the neighboring samples the filter needs. | Resampling shows the storage boundaries. |

### What the first prototype showed

One batch of fills and lines drew on the WebGPU path in a projected CRS, with edits and picking. The [results](../measurements/untiled-batches.md) answer some of the questions above.

- **A batch needs no tile.** The frame format and the executor did not change. Connecting WebGPU to `MapSession` does not have to wait, as long as the tile key stays out of the public API.
- **Keep data, mesh and placement apart.** A camera move then changes only the placement, and a pan uploads no vertices.
- **Edits are cheap, and already were in Web Mercator.** Moving one of 100,000 polygons sent 740 bytes against 680 through tiles. In a projected view the tiled path sent 88 MB.

The [second prototype](../measurements/untiled-batches.md#replay-the-projected-batch-experiment) shares the fill and line preparation code and splits meshes into ordered chunks. It extends the private frame with a camera-relative anchor. A hit grid follows edits and the renderer rejects a stale base revision. The browser test compares edits against a fresh snapshot with tiled layers above and below.

### CPU drawing from the same rows

The Rust renderer and standard Wasm accept projected batches of solid fills and lines. On Wasm and Node, `MapSession.submit` and projected `MapRenderer` draws accept the same `projectedBatches` declaration. The [parcel example](../../examples/parcels) uses it for parcel rings and keeps labels and handles in geographic point sources. The CPU subtracts the view center in double precision and draws directly in the output target, interleaved with tiled layers. Both backends keep the rows shown by each frame for picking when requested. The first query builds the grid. An edit invalidates the CPU frame, so a sparse change can still cost a full redraw.

The batch and projected view must have the same PROJJSON definition after parsing and sorting object keys. A host that needs another CRS must choose an explicit conversion. See [the replay and limits](../measurements/untiled-batches.md#cpu-replay).

Open questions for wider use follow.

1. Measure the remaining cost of visiting every chunk for sparse edits.
2. Measure precision for wide collections with camera-relative integer coordinates.
3. Measure scattered edits that force many chunks to grow or move the origin.
4. Measure a drag in a browser from input to presentation. The results so far cover only the preparation of a frame.
5. Draw points, then labels, whose layout and placement depend most on tiles.

### What a raster window needs

A [CPU prototype](../measurements/raster-windows.md) drew windows of a raster straight into a projected view whose CRS they share. They matched the same raster in one piece. An `image` source cannot stand in for them over wide areas, since it knows only four corners in longitude and latitude. Inside a raster 40 km wide that leaves it up to 45 m off by calculation. The contract for a window follows from the results.

- **Bounds in the CRS of the output.** The renderer then needs no projection per pixel.
- **The same number for a shared border.** Derive both sides from one grid origin and index. Each pixel then belongs to exactly one window, also when the layer is translucent.
- **Padding from the neighbors, stated separately from the bounds.** One texel is enough up to 1:1. A view that shrinks the window by up to half needs two, and by up to a quarter needs four. A host that picks the nearest overview of a GeoTIFF rarely needs more than two.
- **Transparent texels for missing data.** Filtering then leaves no dark edge.

Before proposing an API, draw windows on WebGPU and in tilted views, pass elevation through the same contract, and mix overview levels while a view loads.

### Columnar projected batch input

A [columnar prototype](../measurements/columnar-batches.md) feeds contiguous `[x, y]` `f64` coordinates, monotonic `u32` part/feature offsets, safe integer or UTF-8 string IDs, and typed attribute columns (`Bool`, `Int64`, `Float64`, `String` with separate `present` and `nulls` bitmaps distinguishing missing keys from explicit `null`s) into `ml2d-render` via Rust slices (`Renderer::{set_batch_columnar, edit_batch_columnar}`) and the binary `MLCB` v1 bridge (`renderer_batch_columnar` on standard Wasm, `apply_batch_columnar` on Node-API). Attributes share one `TagTable` per batch or streamed page.

Across 100,000 EPSG:6677 polygons interleaved between tiled layers, columnar input cut bytes copied into Wasm by 48.4% (`18.70 MB` → `9.64 MB`), sped up import by ~10× (`346 ms` → `32 ms` Wasm, `33 ms` native), and lowered streamed peak Wasm linear memory by 34.5% (`59.94 MiB` → `39.25 MiB`) while matching JSON and fresh renders byte-for-byte across Wasm and Native (`+9.4 KB` gzip / `+0.44%` in standard Wasm). Single-feature revisioned patches copied `179 B` (`0.15 ms` Wasm, `0.03 ms` native) and rejected stale base revisions atomically before resynchronization.

Remaining work on this path: zero-copy `&[u8]` decoding without temporary `Vec` copies, point/label geometry kinds once #1030 lands, and optional JS/GeoArrow adapter bindings in `@ml2d/data`.

## Acceptance criteria

Check every prototype against the three kinds of use in ADR 0008.

- **Correctness.** Incremental results match a fresh renderer in RGBA and in ordered query results after every step, including randomized edits, delayed responses and failed presentations. Existing MVT pixels do not change.
- **Single image.** First draw, peak Wasm memory and startup do not regress. No index or retained frame is allocated.
- **Long-lived worker.** Overlapping draws of many tiles stay within a fixed memory limit without evicting data another draw still needs. Throughput does not regress.
- **Interactive map.** Growing a collection tenfold while the visible and changed features stay the same leaves the edit time nearly flat. Memory stays level over a long session.
- **Binary size.** Report the raw and compressed growth of the Wasm module for each change and weigh it against the measured gain. At `7167192` the module is 5,240,194 bytes, or 1,839,834 after `gzip -9`.
- **Existing paths.** MVT and continuous pan benchmarks show no repeatable regression beyond the noise of a same-build control.

Report bytes copied into Wasm, conversion time and bytes retained after eviction. Record differences between hosts under [ADR 0007](../decisions/0007-host-bindings.md).
