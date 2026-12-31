---
type: Issue
title: Spatial indexes for 2D and 3D
status: draft
---

# Spatial indexes for 2D and 3D

When does an extra spatial index save enough work before the data changes or leaves the cache? Start with the query and the lifetime of its inputs. A server can select a tile, a renderer can reject most of its features, and a click can still need an exact test against the displayed geometry. Each step can use a different index.

[Draft ADR 0008](../decisions/0008-source-access.md) separates retrieval, drawing and frame lifetime. This issue compares implementation choices within that boundary. The 3D cases are design tests for a possible backend.

## What already exists

| Query | Current implementation | When it can be reused |
| --- | --- | --- |
| Which unclustered GeoJSON features might enter a tile? | [GeoJsonIndex](../../crates/core/src/geojson.rs) tests conservative bounds over runs of 64 features, then individual bounds before clipping. | Unchanged runs can serve many tiles and views. Source order affects how much a run can exclude. |
| Which points form a cluster? | [Supercluster](../../crates/core/src/supercluster.rs) uses a KDBush KD-tree. Traversal affects feature order and property reduction. | Zoom levels can share a tree when clustering leaves it unchanged. |
| Does a label collide? | [GridIndex](../../crates/core/src/symbol/placement.rs) tests boxes and circles in screen space. | A new placement can reuse storage while rebuilding occupancy. |
| What did the user click? | [Deferred picking](../../crates/core/src/query/deferred.rs) can build vector hits on demand and reuse a padded index across nearby pixel pans. | A compatible shift can reuse vector geometry. Symbols follow the placement of the displayed frame. |
| Which WebGPU building is visible at a point? | A [tile-space hierarchy](../measurements/building-styles.md#reusing-the-building-index-across-frames) narrows the search before clipping triangles and comparing depth. | Each frame keeps its camera and shares the immutable index with other frames using the same mesh. |

The [point experiments](../measurements/spatial-candidates.md) found that a coordinate scan captured most of the saving on a narrow strip. A retained grid helped more before GeoJSON tiling. Those synthetic tests used an earlier baseline and excluded index maintenance after edits. Compare against the current chunk checks and deferred picking before drawing conclusions about a new index.

## Candidates to compare

| Workload | First comparison | What could erase the gain? |
| --- | --- | --- |
| Static points, repeated small rectangles | Current scan versus a compressed sparse row (CSR) grid. Try a KD-tree for uneven density or repeated radius searches. | A wide view, crowded cells or restoring source order can cost as much as scanning. |
| Lines and polygons with widely varying extents | Compare runs of bounding boxes with a packed R-tree over feature bounds. | Overlapping bounds can return most of the layer. A long line may need finer bounds only after profiling. |
| Frequent point moves, additions and removals | Use IDs to find edits. Compare updating grid cells with keeping a static index plus a small set of changes. | A growing set of changes can make each query expensive. Count merges, compaction and rebuilds. |
| Terrain patches with elevation ranges | Try the source quadtree with conservative minimum and maximum heights for each subtree. | Loose height bounds may prune too little. Missing ranges require a conservative fallback. |
| Volumetric point clouds | Traverse the source octree for level of detail and visibility. Test a finer local index only for expensive searches inside resident nodes. | Decoding or drawing the selected points may dominate traversal. |
| Mesh picking and occlusion rays | Compare direct triangle tests with a bounding volume hierarchy (BVH) over batches, then triangles if needed. | Deforming geometry may require frequent refits or rebuilds. Measure exact intersection work as well as traversal. |

Morton and Hilbert order are ways to group nearby items. Compare both with the original order on the same quantized coordinates and batch sizes. For a regular quadtree or octree, test Morton prefixes for locating subtrees. For packed batches, compare the number of bounds visited, candidate rows, bytes read and sorting time. Keep the source's addressing rules intact. A rectangle can require several key ranges. Test the original bounds after key lookup. For extended shapes, indexing a centroid alone can miss a line or polygon that crosses the query region.

## Safe reuse

- **Sources and drawing.** Reuse [source hierarchy bounds](source-abstraction.md#hierarchical-sources) where possible. Only bounds covering a whole subtree can exclude descendants. Preserve the coordinate space and revision. Include tile buffers, world copies and paint reach such as miters and halos. If a projection or expression prevents a conservative bound, keep the candidate.
- **Drawing and picking.** Deduplicate repeated references to the same draw item and restore style and feature order before 2D compositing. Preserve tile fragments and distinct visible world copies. Run exact hit tests against the frame that was successfully presented, even after an edit, eviction or failed presentation. For [partial redraws](spatial-invalidation.md#rules-that-must-hold), invalidate both footprints of a moved point. Its old cell must stop returning it in the new revision while older snapshots still find it there.
- **CPU and WebGPU.** Test sharing stable batch identifiers, bounds and revisions. Let each [backend](rendering-backends.md#spatial-indexes-for-drawing) choose its storage and traversal. Compare CPU selection plus uploading ranges with keeping geometry and bounds on the GPU. Count upload bytes, draw calls and synchronization. Check that picking sees the same parent and child batches without requiring a GPU readback on every frame.

## Next experiment

1. **Measure selection separately.** Replay the [GeoJSON tile experiment](../measurements/spatial-candidates.md#selecting-points-before-geojson-tiling) with the current renderer and a lazy CSR grid. Test random, spatially ordered and clustered points. Include the first tile, repeated new tiles, a wide view and edits in the same large source. Compare a one-shot render with a retained session.
2. **Test drawing independently.** Keep decoded tiles fixed. Replay a narrow pan, a small edit and a full redraw on real MVT layers and a dense synthetic control. Record features per layer per tile, candidate fraction, index reuse count and time spent selecting, painting and building hits. Run with picking disabled, occasional and continuous. Compare with the existing scan and pan reuse.
3. **Test hierarchy semantics before adding a 3D index.** Replay the [3D Tiles, COPC and EPT cases](source-abstraction.md#hierarchical-sources) with synthetic bounds. Compare selected batch IDs with exhaustive traversal at the same detail budget. Include empty parents, delayed children, mixed refinement and failed presentation.

Require identical RGBA and ordered query results for paired 2D runs, including translucent overlaps, edge strokes, edits across cells and saved snapshots. Record median and p95 frame time, cold build and edit costs, retained bytes, peak Wasm memory and compressed binary size. Keep the revision, replay inputs and commands with the [measurements](../measurements/README.md).

For a stable workload, divide the extra build and maintenance time over one index lifetime by the mean saving per query, including candidate sorting and exact tests. If the saving is zero or negative, keep the scan. Otherwise compare that break-even count with actual uses before eviction or rebuild. Keep the simpler path when the index rarely pays for itself or makes first draws, memory or long frames unacceptably worse.
