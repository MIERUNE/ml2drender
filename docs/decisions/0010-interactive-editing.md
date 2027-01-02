---
type: ADR
title: "ADR 0010. Support editing without owning it"
status: draft
---

# ADR 0010. Support editing without owning it

## Context

A user drags a corner shared by two parcels, snaps it to a third and undoes the move while a frame is still being prepared. The click must select what the user saw. The saved coordinates must keep the precision of the source, and a clipped or rounded path from a tile cannot restore it.

The renderer already applies feature edits by ID, redraws what changed and answers queries for the frame on screen. An editor also needs handles, snapping rules, topology checks and undo. Without a stated boundary, each of these could drift into the core, where every server and static map would pay for it.

## Proposed decision

**The renderer reports facts, the editing library decides what an action does, and the application owns the data.**

| Layer | Owns | Does not own |
| --- | --- | --- |
| Renderer and map session | Drawing, accepting batches in the CRS of the view, applying edits, hits of the presented frame, conversion between screen and CRS | Edit modes, the search for vertices and edges, snapping rules, history |
| Editing library | Finding vertices and edges near the pointer, handles and guides, moving, adding and removing vertices, choosing among snap candidates, drawing tools, the edit in progress | Source data, storage |
| Application | Original coordinates and their CRS, feature IDs, undo history, validation rules, storage, access control, datum conversion | Renderer caches |

To place a feature, ask whether it can be correct and fast without knowledge of the renderer's tiles, caches or presented frame. If it can, it belongs outside the renderer. Drawing [batches](../issues/source-abstraction.md) in the CRS of the view needs the renderer, and so does moving a few of their vertices without sending whole features.

Finding vertices and edges near the pointer does not. The application already owns the original coordinates, and the presented frame converts between the screen and the CRS. An editor can search its own data, including layers that are hidden or filtered, and choose its own index. Reconsider a query in the renderer if a workflow appears in which only the renderer holds the exact coordinates.

### What crosses the boundary

1. **Coordinates.** Longitude and latitude in the datum of the map remain the common form. An editor in a projected CRS converts directly between the screen and CRS units with `crsToScreen` and `screenToCrs` of the presented frame.
2. **Edits.** An edit names the revision it was based on and can change several features at once. It applies completely or not at all. After a stale revision the host sends a new edit or a full snapshot.
3. **Hits.** Answers describe the presented frame and identify features by stable ID, never by row position. They carry the revision of their source so that an editor can notice newer data. They are read-only. The renderer gets no second set of editing methods.

### Handles and guides

The editing library draws handles, rubber bands and snap guides itself, for example on a canvas or in SVG above the map. Place them with the conversion of the presented frame, and redraw them in the same step that presents a new frame. Otherwise they drift from the map during a pan. Use the overlays of the map session for anything that needs layer order or must avoid labels.

### One drag, one undo step

1. Pick against the presented frame and look up the original feature by source and ID. If the source has a newer revision, check that the feature is still the intended target.
2. During the drag, submit the candidate geometry together with any change of style or selection that depends on it. Intermediate positions may be skipped. Combine skipped edits to other features or send a full snapshot, so that none of them is lost.
3. On commit, the application records one history entry for all changed features. On cancellation it restores their original values and leaves unrelated changes alone.
4. Undo and redo submit new revisions. Rebuilding the renderer never destroys the history.

Keep the original coordinates of vertices the user did not touch. Converting them to the screen or to longitude and latitude and back can change them slightly, so never write converted values back to the source.

### The editing library lives in this repository

Start with an application under `examples/`. Move what proves reusable into a private package such as `packages/ml2drender-edit`, and consider publishing it once its API settles. Developing it here lets one change cover both sides of the boundary.

- The editing package depends on the renderer. The renderer does not know about the editing package.
- It imports only public entry points. A missing function is a gap in the public API, to be fixed there. Check this in CI.
- Its code stays out of the renderer's Wasm module and JavaScript bundle.
- It gets no special access. Another editor can be built on the same API.
- It starts in TypeScript. Move a part to Rust when a measurement shows that JavaScript is too slow for it.

Consider a separate repository when release schedules or maintainers diverge, or when the library supports another renderer.

## Alternatives and consequences

- **Editing in the core.** A renderer-owned undo stack would duplicate the application's history and could not cover a transaction that also changes external records. Editing tiled copies would lose precision and split one feature across tiles.
- **Nothing but drawing in the renderer.** Each editor would repeat the camera and projection math, and could disagree with the picture about what is under the pointer.
- **Finding vertices in the renderer.** An editor would need no index of its own. But every binding would carry an editing query, and its answers would be limited to what the renderer draws.
- **An editing library in Rust from the start.** Hosts in other languages could share it. Snapping and edit modes depend on pointer input and application data, so each change would cross the Wasm boundary before their shape is known.
- **An editing library in its own repository from the start.** Every change to the unsettled API would need two releases.

Support for editing still adds code to every build. Measure it under [the size rule](0009-pitched-views.md#alternatives-and-consequences). Fast paths for edits must match a fresh renderer in pixels and in ordered hits.

## Before adoption

Build the example with parcels in a Japanese plane rectangular CRS. Drag a vertex shared by two parcels, snap it, cancel, drag again, commit, undo and redo. Include a pan during the drag, a rejected edit and an edit based on a stale revision.

- Settled pixels and ordered hits match a fresh session after every step.
- Coordinates of untouched vertices are bit-identical to the source after commit, cancellation and undo.
- The example uses only public entry points.
- An independent image allocates no edit index. Report the change in the size of the Wasm module.

[Editing candidates](../issues/editing-candidates.md) tracks the missing functions and the order of work.
