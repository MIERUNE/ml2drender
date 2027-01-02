---
type: Issue
title: Vertex and edge candidates for editing
status: draft
---

# Vertex and edge candidates for editing

What must the public API add so that an editor outside the renderer can grab and snap vertices in a projected CRS? [ADR 0010](../decisions/0010-interactive-editing.md) proposes who owns what. This issue tracks the functions it needs.

## Where the code stands

Checked at `684be683`, and the conversion to CRS units when it was added.

| Need | Today | Gap |
| --- | --- | --- |
| Screen to longitude and latitude | `unproject` of the presented frame | None |
| CRS units to longitude and latitude | `project` and `unproject` of `ProjectedRenderer`, one point per call | Bulk import calls into Wasm for every point |
| Screen to CRS units | `toCrs` and `fromCrs` of the presented frame, also in a worker session | None |
| Features under the pointer | `queryRenderedFeatures` | Returned geometry can be clipped and rounded by tiles |
| Edits of several features with a base revision | [Batches](../measurements/untiled-batches.md) in `crates/core/src/gpu/batch.rs` | Behind `gpu-prototype` and not connected to `MapSession` |
| Vertices and edges near a point | None | The batch keeps `f64` coordinates in its CRS and a grid of feature bounds that could supply them |

## Proposed query

A sketch, not an existing API.

```ts
presented.nearestVertices(point, { radius: 8, sources: ['parcels'], exclude: [draggedId] });
// [{ source, id, path, vertex, xy, distance, revision }]
```

`point`, `radius` and `distance` are in CSS pixels and `xy` is in CRS units. `path` and `vertex` locate the vertex in the original geometry. Order the results by distance and break ties by a fixed rule, so that equal inputs give equal answers. Vertices of different features at the same coordinates all appear, which lets an editor find a shared corner. The editor decides whether to move them together.

Add edges after vertices. Each needs the index of the segment and the closest point on it. An editor can derive intersections, extensions and right angles from these.

Limit the query to batches. Tiled sources hold clipped and rounded paths and cannot give the original vertex, so report them as unsupported instead of returning an approximation.

## Open questions

- **Without a GPU.** Searching needs the rows, the grid and the camera, but no GPU. Can the batch data leave `gpu-prototype` so that CPU sessions answer too, even while they [draw the source through tiles](../decisions/0008-source-access.md#coordinate-spaces)?
- **Hidden features.** Should features removed by a layer filter be offered? An editor may want to snap to a layer that is turned off. Start with visible features and add an option when a workflow needs it.
- **Features not loaded.** The renderer knows only the features it was given. How does an editor tell that there is no candidate from data that is missing?
- **Features with many vertices.** The grid finds features, not vertices. Measure a long coastline before adding an index of vertices.
- **The dragged feature.** Replacing one feature in place keeps its position in the layer order. Compare this with hiding it and drawing a preview from a small source, including translucent fills that overlap.

## Order of work

1. Done: `toCrs` and `fromCrs` convert between the screen and CRS units on the presented frame. They return `null` if it has no explicit CRS.
2. Accept batches in `MapSession`, with the fallback for views and layers that cannot draw them.
3. Add the vertex query.
4. Build the [shared vertex example](../decisions/0010-interactive-editing.md#before-adoption) under `examples/`.
5. Add only what the example shows to be missing. Edge candidates are the likely next step.

## Checks

- Compare the candidates with a scan of all vertices for random views, bearings and edits.
- Query an older frame after a newer edit was submitted. The answer describes the older frame and carries its revision.
- Build any index on the first query. Independent images allocate none.
- Measure the query at 1,000, 10,000 and 100,000 parcels with a fixed number of them near the pointer.
