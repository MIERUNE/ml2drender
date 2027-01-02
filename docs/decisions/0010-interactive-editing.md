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
| Renderer and map session | Drawing, accepting batches in the CRS of the view, applying edits of whole features or single vertices, hits of the presented frame, conversion between screen and CRS, optional queries for nearby vertices and edges | Edit modes, snapping rules, history |
| Editing library | Choosing among snap candidates, its own index where it needs one, handles and guides, deciding which vertices to move, add or remove, drawing tools, the edit in progress | Source data, storage |
| Application | Original coordinates and their CRS, feature IDs, undo history, validation rules, storage, access control, datum conversion | Renderer caches |

To place a feature, ask whether it can be correct and fast without knowledge of the renderer's tiles, caches or presented frame. If it can, it belongs outside the renderer. Drawing [batches](../issues/source-abstraction.md) in the CRS of the view needs the renderer, and so does moving a few of their vertices without sending whole features.

**People edit in browsers and in desktop and mobile applications.** Each of these platforms gets a thin editing library in its own language, written when its interactive editor is. TypeScript comes first. It serves browsers and desktop applications built on a web view. Node.js and Python render data that was edited elsewhere, so they get no editing library and no public functions for it.

**What platforms share belongs to the renderer, not to a common editing library.** The renderer is already there on each of them and holds the coordinates, the index and the presented frame. Finding vertices, moving them in one transaction and redrawing what changed need those. What remains is small: which candidate wins, whether features that share a corner move together, when a drag begins and ends. To tell the two apart, ask whether a function is of use without an editor. Nearby vertices also serve measuring and inspecting, while the priority of snap candidates serves editing only.

**The renderer may return nearby vertices and edges as a read-only query over the exact coordinates it holds.** Choosing among the candidates and all editing rules belong to the editing library, which may also keep its own index. The renderer has the coordinates and the camera of the presented frame, so its answers agree with the picture even when the application already holds newer data, and editors need not each write the same search. The query covers only what the frame draws. An editor that snaps to hidden layers, or to data the renderer was not given, searches the original coordinates itself.

### What crosses the boundary

1. **Coordinates.** Longitude and latitude in the datum of the map remain the common form. An editor in a projected CRS converts directly between the screen and CRS units with `crsToScreen` and `screenToCrs` of the presented frame.
2. **Edits.** An edit names the revision it was based on and can change several features at once. It applies completely or not at all. After a stale revision the host sends a new edit or a full snapshot.
3. **Hits and candidates.** Answers describe the presented frame and identify features by stable ID, never by row position. They carry the revision of their source so that an editor can notice newer data. They are read-only. The renderer gets no second set of editing methods.

### Handles and guides

The editing library draws handles, rubber bands and snap guides itself, for example on a canvas or in SVG above the map. Place them with the conversion of the presented frame, and redraw them in the same step that presents a new frame. Otherwise they drift from the map during a pan. Use the overlays of the map session for anything that needs layer order or must avoid labels.

### One drag, one undo step

1. Pick against the presented frame and look up the original feature by source and ID. If the source has a newer revision, check that the feature is still the intended target.
2. During the drag, submit the candidate geometry together with any change of style or selection that depends on it. Intermediate positions may be skipped. Combine skipped edits to other features or send a full snapshot, so that none of them is lost.
3. On commit, the application records one history entry for all changed features. On cancellation it restores their original values and leaves unrelated changes alone.
4. Undo and redo submit new revisions. Rebuilding the renderer never destroys the history.

Keep the original coordinates of vertices the user did not touch. Converting them to the screen or to longitude and latitude and back can change them slightly, so never write converted values back to the source.

### The editing library lives in this repository

Start with an application under `examples/`. Move what proves reusable into a private package such as `packages/edit`, and consider publishing it once its API settles. Developing it here lets one change cover both sides of the boundary.

- The editing package depends on the renderer. The renderer does not know about the editing package.
- It imports only public entry points. A missing function is a gap in the public API, to be fixed there. Check this in CI.
- Its code stays out of the renderer's Wasm module and JavaScript bundle.
- It gets no special access. Another editor can be built on the same API.
- It is written in TypeScript. When a measurement of the whole drag, including data transfer and redraw, shows that a part is too slow, look first for a missing operation in the renderer, such as sending the moved vertices instead of whole features.
- It asks the renderer about what is drawn and keeps no second copy of those coordinates. Where it needs its own index, for hidden layers or data that is not drawn, it stores the coordinates in typed arrays. A million vertices took 72 MB as `[x, y]` arrays in Node.js and 16 MB as a `Float64Array`.
- A second library, such as one in Swift, runs the same cases of inputs and expected choices, kept as JSON, so that the platforms do not drift apart.

Consider a separate repository when release schedules or maintainers diverge, or when the library supports another renderer.

## Alternatives and consequences

- **Editing in the core.** A renderer-owned undo stack would duplicate the application's history and could not cover a transaction that also changes external records. Editing tiled copies would lose precision and split one feature across tiles.
- **Nothing but drawing in the renderer.** Each editor would repeat the camera and projection math, and could disagree with the picture about what is under the pointer.
- **Finding vertices only in the editing library.** The renderer would be smaller, but each editor would write the same search and would have to keep the coordinates of the presented frame next to its newer ones.
- **Finding vertices only in the renderer.** An editor could not snap to hidden layers or to data that is not drawn.
- **An editing library in Rust from the start.** Swift and desktop hosts could share it, but the parts worth sharing are the ones that need the renderer's data, and those are in the renderer. Snapping and edit modes depend on pointer input and application data, so each change would cross the Wasm boundary before their shape is known. Reconsider it when a second platform has an interactive editor and the thin libraries repeat much of each other.
- **An editing library in its own repository from the start.** Every change to the unsettled API would need two releases.

Support for editing still adds code to every build. The CPU drawing of browser maps and serverless hosts use the same standard Wasm module, so put into it only what correct edits need, and build an index at the first query. Work on the speed of edits goes to the WebGPU module. Measure both under [the size rule](0009-pitched-views.md#alternatives-and-consequences). Fast paths for edits must match a fresh renderer in pixels and in ordered hits.

## Before adoption

Build the example with parcels in a Japanese plane rectangular CRS. Drag a vertex shared by two parcels, snap it, cancel, drag again, commit, undo and redo. Include a pan during the drag, a rejected edit and an edit based on a stale revision.

- Settled pixels and ordered hits match a fresh session after every step.
- Coordinates of untouched vertices are bit-identical to the source after commit, cancellation and undo.
- The example uses only public entry points.
- An independent image allocates no edit index. Report the change in the size of the Wasm module.

[Editing candidates](../issues/editing-candidates.md) tracks the missing functions and the order of work.
