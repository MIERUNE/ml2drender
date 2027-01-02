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
| Renderer and map session | Drawing, applying edits, hits of the presented frame, conversion between screen and CRS, nearby vertices and edges | Edit modes, snapping rules, history |
| Editing library | Handles, moving, adding and removing vertices, choosing among snap candidates, drawing tools, the edit in progress | Source data, storage |
| Application | Original coordinates and their CRS, feature IDs, undo history, validation rules, storage, access control, datum conversion | Renderer caches |

To place a feature, ask whether it can be correct and fast without knowledge of the renderer's tiles, caches or presented frame. If it can, it belongs outside the renderer. A list of vertices near the pointer passes this test for [batches](../issues/source-abstraction.md), because the renderer already holds their exact coordinates and a grid to search them. Whether a vertex wins over an edge is a rule of the editor.

### What crosses the boundary

1. **Coordinates.** Longitude and latitude in the datum of the map remain the common form. An editor in a projected CRS can also convert directly between the screen and CRS units.
2. **Edits.** An edit names the revision it was based on and can change several features at once. It applies completely or not at all. After a stale revision the host sends a new edit or a full snapshot.
3. **Hits and candidates.** Answers describe the presented frame and identify features by stable ID, never by row position. They carry the revision of their source so that an editor can notice newer data. They are read-only. The renderer gets no second set of editing methods.

### One drag, one undo step

1. Pick against the presented frame and look up the original feature by source and ID. If the source has a newer revision, check that the feature is still the intended target.
2. During the drag, submit the candidate geometry together with any change of style or selection that depends on it. Intermediate positions may be skipped. Combine skipped edits to other features or send a full snapshot, so that none of them is lost.
3. On commit, the application records one history entry for all changed features. On cancellation it restores their original values and leaves unrelated changes alone.
4. Undo and redo submit new revisions. Rebuilding the renderer never destroys the history.

Keep the original coordinates of vertices the user did not touch. Converting them to the screen or to longitude and latitude and back can change them slightly, so never write converted values back to the source.

### The editing library lives in this repository

Keep the editing operations in the private, Sans-IO Rust crate [ml2d-edit](../../crates/edit/src/lib.rs). The host supplies pointer input, chooses the linked vertices and snap target, and owns history. Both a native host and an editing build of Wasm can link the editor and renderer together. In a Worker, keep them in the same instance so a drag can send one position per preview. The standard renderer has no dependency on the editor.

The [shared corner test](../../crates/edit/tests/parcels.rs) exercises the first Rust adapter, behind `gpu-prototype`. The renderer already has the projected rows, feature IDs and spatial index. The editor reads the selected originals through public methods and keeps only their addresses, positions and source revision. Each preview replaces positions in one transaction. The renderer stages one row per changed feature, maintains ring closure and updates the same index and change logs used by feature patches. A presented frame retains its old rows until it retires.

- Keep the cost of an ordinary drag proportional to the features touched. Avoid a second index, a scan of the full snapshot and a GeoJSON round trip.
- Test the integration through public entry points in CI. A missing operation belongs in the public API.
- The direct adapter currently requires projected batches. CPU tile fallback and the JavaScript session do not yet use this Rust edit path.

Consider a separate repository when release schedules or maintainers diverge, or when the library supports another renderer.

## Alternatives and consequences

- **Editing in the core.** A renderer-owned undo stack would duplicate the application's history and could not cover a transaction that also changes external records. Editing tiled copies would lose precision and split one feature across tiles.
- **Nothing but drawing in the renderer.** Each editor would keep a second copy of the geometry and a second index, and could disagree with the picture about what is under the pointer.
- **An editing library in its own repository from the start.** Every change to the unsettled API would need two releases.

Support for editing still adds code to every build. Measure it under [the size rule](0009-pitched-views.md#alternatives-and-consequences). Fast paths for edits must match a fresh renderer in pixels and in ordered hits.

## Before adoption

Build the example with parcels in a Japanese plane rectangular CRS. Drag a vertex shared by two parcels, snap it, cancel, drag again, commit, undo and redo. Include a pan during the drag, a rejected edit and an edit based on a stale revision.

- Settled pixels and ordered hits match a fresh session after every step.
- Coordinates of untouched vertices are bit-identical to the source after commit, cancellation and undo.
- The example uses only public entry points.
- An independent image allocates no edit index. Report the change in the size of the Wasm module.

[Editing candidates](../issues/editing-candidates.md) tracks the missing functions and the order of work.
