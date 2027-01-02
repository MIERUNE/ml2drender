# `@ml2d/edit` (private)

Projected-CRS interactive editing helpers built strictly on the public `@ml2d/render` API (`CrsScreenTransform` / `PresentedMap`), following [ADR 0010](../../docs/decisions/0010-interactive-editing.md).

- **Zero renderer internals or Wasm code**: stays completely out of the `@ml2d/render` Wasm module and default bundle, and can be loaded on demand (`import('@ml2d/edit')`) when an application enters edit mode.
- **Application keeps source of truth**: original `f64` CRS coordinates, feature IDs, optimistic revision checks, and undo/redo history remain owned by the application.

## Exports

- `ChunkedSpatialIndex`: 32-edge contiguous chunk spatial index (`Float64Array` bboxes + hash grid with long-segment overflow + incremental O(chunk) vertex updates) for fast vertex/edge candidate search and shared-corner lookup on both dense single features (e.g. 50,000-vertex coastlines) and large parcel collections.
- `resolveSnap`: configurable editor snapping rules (vertex priority, edge projection, midpoint snap, optional orthogonal constraint) preserving bit-exact target coordinates.
- `VertexDragController`: single-drag / single-undo-step state machine supporting shared-vertex drags, panning mid-drag, cancellation, and atomic commit payloads (`{ baseRevision, moves }`).
- `insertVertexOnEdge` & `removeVertex`: topology-aware vertex insertion (splitting shared edges across adjacent features) and removal with atomic minimum-vertex guards.
- `GeometryDrawController`, `computeDrawGuides` & `renderDrawGuidesToCanvas2d`: polyline and polygon drawing tool with snapping, orthogonal constraints, start-vertex closing, backspace undo, and presented-frame-aligned preview guides.
- `computeDragGuides` & `renderGuidesToCanvas2d`: transient handle, rubber-band, and snap-ring geometry computed directly from the presented frame's `crsToScreen` so overlays stay aligned during pans without waiting for a map redraw.

## Test

```sh
pnpm --filter @ml2d/edit typecheck
pnpm --filter @ml2d/edit test
```
