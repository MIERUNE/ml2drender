---
type: Issue
title: Vertex and edge candidates for editing
status: draft
---

# Vertex and edge candidates for editing

What must the public API add so that an editor outside the renderer can grab and snap vertices in a projected CRS? [ADR 0010](../decisions/0010-interactive-editing.md) proposes who owns what. This issue tracks the functions it needs.

## Where the code stands

Checked at `69b6afe81`.

| Need | Today | Gap |
| --- | --- | --- |
| Screen to longitude and latitude | `unproject` of the presented frame | None |
| Screen to CRS units | `crsToScreen` and `screenToCrs` of the presented frame | None |
| CRS units to longitude and latitude | `project` and `unproject` of `ProjectedRenderer`, one point per call | Bulk import calls into Wasm for every point |
| Features under the pointer | `queryRenderedFeatures` | Returned geometry can be clipped and rounded by tiles, so look up the original by ID |
| Edits of several features with a base revision | [Batches](../measurements/untiled-batches.md) in `crates/core/src/gpu/batch.rs` | Behind `gpu-prototype` and not connected to `MapSession` |
| Vertices and edges near a point | None | Belongs to the editing library |

## Finding candidates outside the renderer

Under [ADR 0010](../decisions/0010-interactive-editing.md#proposed-decision), the editing library searches the original coordinates that the application owns. For vertices, convert the pointer to CRS units, keep those in a box around it, and measure the distance to the rest in CSS pixels. Add an index when the scan becomes too slow.

Order the results by distance and break ties by a fixed rule, so that equal inputs give equal answers. Return all vertices at the same coordinates, which lets the editor find a shared corner and decide whether to move them together. Add edges after vertices. Intersections, extensions and right angles can be derived from them.

A query in the renderer stays out unless a workflow appears in which only the renderer holds the exact coordinates.

## Open questions

- **Without a GPU.** Can the batch data leave `gpu-prototype` so that CPU sessions accept the same edits, even while they [draw the source through tiles](../decisions/0008-source-access.md#coordinate-spaces)?
- **Moving single vertices.** How much does a drag gain when it sends the moved vertices instead of whole features? Measure it from JavaScript to the presented frame.
- **Features not loaded.** How does an editor tell that there is no candidate from data that is missing?
- **Features with many vertices.** Measure a long coastline before choosing an index.
- **The dragged feature.** Replacing one feature in place keeps its position in the layer order. Compare this with hiding it and drawing a preview from a small source, including translucent fills that overlap.

## Order of work

1. Accept batches in `MapSession`, with the fallback for views and layers that cannot draw them.
2. Build the [shared vertex example](../decisions/0010-interactive-editing.md#before-adoption) under `examples/`, with the search for vertices on the editor's side.
3. Add only what the example shows to be missing. Edge candidates and moving single vertices are the likely next steps.

## Checks

- Compare the candidates with a scan of all vertices for random views, bearings and edits.
- Pan during a drag. Handles and guides stay on their vertices in every presented frame.
- Independent images allocate no edit index.
- Measure the search at 1,000, 10,000 and 100,000 parcels with a fixed number of them near the pointer.
