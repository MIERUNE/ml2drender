---
type: ADR
title: "ADR 0010. Support editing without owning it"
status: draft
---

# ADR 0010. Support editing without owning it

## Context

A user drags a corner shared by two parcels, snaps it to a third and undoes the move while a frame is still being prepared. The click must select what the user saw. The saved coordinates must keep the precision of the source, and a clipped or rounded path from a tile cannot restore it.

The renderer already applies feature edits by ID, redraws what changed and answers queries for the frame on screen. An editor also needs handles, a way to find nearby vertices and edges, snapping rules, topology checks and undo. Without a stated boundary, each of these could drift into the core, where every server and static map would pay for it.

## Proposed decision

**The renderer reports facts, the editing library decides what an action does, and the application owns the data.**

| Layer | Owns | Does not own |
| --- | --- | --- |
| Renderer and map session | Style evaluation, projection, drawing, applying batch updates, hits and coordinate conversions for the presented frame | Edit modes, snap search and rules, history |
| Editing library | Vertex and edge candidates, shared corners, snap selection, gestures, handles, guides and the edit in progress | Authoritative source data, storage, renderer caches |
| Application | Original coordinates and CRS, stable IDs, source revisions, topology and validation rules, undo and redo, storage, access control, datum conversion, print layout | Renderer caches |

**Search the original geometry in the editing layer.** When the application owns the exact coordinates, the editor can index them and decide whether hidden or filtered features are eligible for snapping. A rendered hit identifies what the user picked. A clipped or rounded tile fragment cannot identify every original vertex. Revisit a renderer query if the renderer holds the only exact copy of the geometry.

### What crosses the boundary

1. **Coordinates.** Longitude and latitude in the datum of the map remain the common form. For a projected view, use the presented frame's `crsToScreen` and `screenToCrs` to convert between CRS units and CSS pixels.
2. **Edits.** The application checks its source revision before committing. `MapSession` accepts [projected batches](0008-source-access.md#coordinate-spaces) and the renderer applies all changes in a batch update atomically. If the base revision is stale, the host reconciles the edit or sends a fresh snapshot.
3. **Hits.** `queryRenderedFeatures` describes the presented frame. Look up each feature by source and stable ID. Use `presented.revision` to identify the session submission that produced the frame. A camera change can advance that revision without changing the source data.

### One drag, one undo step

1. Pick against the presented frame. If the source has a newer revision, check that the feature is still the intended target.
2. Redraw transient handles and snap guides with the frame's transform in the same step that presents the frame, including during a pan. Use map session overlays for content that needs layer ordering or label collision detection.
3. Submit candidate geometry together with any change of style or selection that depends on it. Intermediate positions may be skipped. Combine skipped edits to other features or send a full snapshot, so that none of them is lost.
4. On commit, the application records one history entry for all changed features. On cancellation it restores their original values and leaves unrelated changes alone.
5. Undo and redo submit new revisions. Rebuilding the renderer never destroys the history.

Keep the original coordinates of vertices the user did not touch. Converting them to the screen or to longitude and latitude and back can change them slightly, so never write converted values back to the source.

### The editing library lives in this repository

Start the web editor in JavaScript or TypeScript under `examples/`. Move reusable operations into a private editing package. Measure the full drag, including candidate search, data transfer and redraw. Move an operation to Rust if measurements show that its JavaScript implementation is a bottleneck. The editing layer keeps the same responsibilities in either language.

- The editing package depends on the renderer. The renderer does not know about the editing package.
- It imports only public entry points. A missing function is a gap in the public API, to be fixed there. Check this in CI.
- Its code stays out of the renderer's Wasm module and JavaScript bundle.
- It gets no special access. Another editor can be built on the same API.

Consider a separate repository when release schedules or maintainers diverge, or when the library supports another renderer.

## Alternatives and consequences

- **Editing in the core.** A renderer-owned undo stack would duplicate the application's history and could not cover a transaction that also changes external records. Editing tiled copies would lose precision and split one feature across tiles.
- **Drawing alone.** Without presented-frame hits and coordinate conversion, editors would duplicate projection math and could disagree with the picture about what is under the pointer.
- **An editing library in its own repository from the start.** Every change to the unsettled API would need two releases.

Measure any changes to the standard build under [the size rule](0009-pitched-views.md#alternatives-and-consequences). Fast paths for edits must match a fresh renderer in pixels and in ordered hits.

## Before adoption

Build the example with parcels in a Japanese plane rectangular CRS. Drag a vertex shared by two parcels, snap it, cancel, drag again, commit, undo and redo. Include a pan during the drag, a rejected edit and an edit based on a stale revision.

- Settled pixels and ordered hits match a fresh session after every step.
- Coordinates of untouched vertices are bit-identical to the source after commit, cancellation and undo.
- The example uses only public entry points.
- An independent image allocates no edit index. Report the change in the size of the Wasm module.

[Editing candidates](../issues/editing-candidates.md) tracks the missing functions and the order of work.
