---
type: Issue
title: Vertex and edge candidates for editing
status: draft
---

# Vertex and edge candidates for editing

What must the public API add so that an editor outside the renderer can grab and snap vertices in a projected CRS? [ADR 0010](../decisions/0010-interactive-editing.md) proposes who owns what. This issue tracks the functions it needs.

## Where the code stands

Checked at `28125bad6`, with `nearestVertices` added.

| Need | Today | Gap |
| --- | --- | --- |
| Screen to longitude and latitude | `unproject` of the presented frame | None |
| Screen to CRS units | `crsToScreen` and `screenToCrs` of the presented frame | None |
| CRS units to longitude and latitude | `project` and `unproject` of `ProjectedRenderer`, one point per call | Bulk import calls into Wasm for every point |
| Features under the pointer | `queryRenderedFeatures` | Returned geometry can be clipped and rounded by tiles, so look up the original by ID |
| Edits of several features | `projectedBatches` of a `MapSession` snapshot, on WebGPU and the CPU, for solid fills, lines, circles and point symbols | Labels along lines |
| Vertices near a point | `nearestVertices` of the presented frame, experimental | None for visible features. An editor searches the original coordinates itself for hidden ones |
| Edges near a point | None | The closest point on each nearby segment |

## The vertex query

```ts
presented.nearestVertices(point, { radius: 8, sources: ['parcels'], exclude: [draggedId] });
// [{ source, id, path, vertex, xy, distance }]
```

`point`, `radius` and `distance` are in CSS pixels and `xy` is in CRS units. `path` and `vertex` locate the vertex in the original geometry. Results are ordered by distance and then by source, ID, path and vertex, so that equal inputs give equal answers. The `revision` of the presented frame tells which submission they describe. Vertices of different features at the same coordinates all appear, which lets an editor find a shared corner. The editor decides whether to move them together.

The [thin editing libraries](../decisions/0010-interactive-editing.md#proposed-decision) of all platforms build on this query, so it lives in the renderer. Browsers need it first. Node.js and Python do not expose it as public API.

Edges would come next. Each needs the index of the segment and the closest point on it. An editor can derive intersections, extensions and right angles from these.

The query is limited to `projectedBatches`. Tiled sources hold clipped and rounded paths and cannot give the original vertex, so naming one is an error instead of an approximate answer.

The query is optional and covers the visible features of the presented frame. For hidden layers and for data that is not drawn, an editor searches the original coordinates with `crsToScreen` and `screenToCrs`, and adds an index when the scan becomes too slow. Both ways follow [ADR 0010](../decisions/0010-interactive-editing.md#proposed-decision).

## Open questions

- **Moving single vertices.** How much does a drag gain when it sends the moved vertices instead of whole features? Measure it from JavaScript to the presented frame.
- **The Worker.** A query to a map in a Worker is asynchronous. Does a snap that arrives one frame late disturb a drag?
- **Features not loaded.** How does an editor tell that there is no candidate from data that is missing?
- **Features with many vertices.** The query scans every vertex of each feature it hits. One ring of 50,000 vertices took about 50 ms per query in Node.js on a busy machine, against 0.1 ms or less for 100,000 parcels of four corners. A drag on such a feature needs an index, either here or in the editing library.
- **The dragged feature.** Replacing one feature in place keeps its position in the layer order. Compare this with hiding it and drawing a preview from a small source, including translucent fills that overlap.

## Order of work

1. Use the query in the [parcel example](../../examples/parcels/README.md) and complete the checks of [ADR 0010](../decisions/0010-interactive-editing.md#before-adoption) with it.
2. Add only what the example shows to be missing. Edge candidates and moving, adding and removing single vertices through `MapSession` are the likely next steps.

## Checks

- Compare the candidates with a scan of all vertices for random views, bearings and edits.
- Query an older frame after a newer edit was submitted. The answer describes the older frame and carries its revision, or the query is rejected once that frame is retired.
- Pan during a drag. Handles and guides stay on their vertices in every presented frame.
- Independent images allocate no edit index.
- Measure the search at 1,000, 10,000 and 100,000 parcels with a fixed number of them near the pointer.
