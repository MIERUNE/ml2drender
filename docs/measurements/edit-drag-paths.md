---
type: Measurement
title: Dragging a vertex with the editing core in TypeScript or Rust
status: stable
---

# Dragging a vertex with the editing core in TypeScript or Rust

Does a drag get faster or smaller when the editing core is written in Rust, or when it sends only the moved vertices? [ADR 0010](../decisions/0010-interactive-editing.md) asks for a measurement of the whole drag before any part moves to Rust.

## Result

Sending the moved vertices removes almost all of the avoidable time on a large feature. The language of the editing core makes no difference that matters. Searching in the renderer saves the second copy of the coordinates.

Each value is the median time of one pointer move in milliseconds, from the pointer position to the prepared GPU frame. It comes from the fastest of three runs, with the slowest in parentheses.

| Path | 10,000 parcels | Coastline, line | Coastline, filled |
| --- | ---: | ---: | ---: |
| TypeScript, whole features | 0.07 (0.08) | 18 (40) | 29 (48) |
| TypeScript, moved vertices | 0.05 (0.06) | 6.7 (8.4) | 15 (48) |
| Rust, moved vertices | 0.05 (0.05) | 6.4 (6.5) | 26 (63) |

The machine was busy, and the filled coastline varied most. Every path does the same work to prepare its frame, so the differences between the last two rows there are noise: with other run orders both took about 15 ms.

The steps of one move on the coastline drawn as a line, from the same runs:

| Step | TypeScript, whole features | TypeScript, moved vertices | Rust |
| --- | ---: | ---: | ---: |
| Snap | 0.05 | 0.05 | included below |
| Submit the edit | 11–22 | 0.2 | 0.2 |
| Prepare the frame | 6.5–9.2 | 6.4–8.2 | 6.2–6.3 |

Whole features cost a 2.0 MB JSON text for each move. A map in a Worker would also have to copy the feature, which took 13 ms with `structuredClone`. That is not in the tables.

| Memory | 10,000 parcels | Coastline, line | Coastline, filled |
| --- | ---: | ---: | ---: |
| Index of the TypeScript paths, MiB | 11.5 | 6.2 | 6.2 |
| Wasm after the drag, whole features, MiB | 21.4 | 28.8 | 35.6 |
| Wasm after the drag, moved vertices, MiB | 21.4 | 23.1 | 23.8 |

The Rust path kept nothing in the JavaScript heap. It used the grid of the batch, which the renderer has in every path. The TypeScript index stores `[x, y]` arrays, and typed arrays would make it smaller.

**What remains is the frame.** A move of one vertex prepares the whole feature again and uploads 3.5 MB for the line and 4.7 MB with the fill. The next gain for long features is there, not in the editing code.

## Through a session in a worker

`MapSession` now sends only the moved vertices when an edit of a `FeatureSet` changes nothing else. The worker and the renderer both receive them. This is the whole path of one move, in milliseconds: the edit of the `FeatureSet`, `submit`, and a frame of 64 × 64 pixels drawn on the CPU and sent back. Each value is the median of 30 moves from the fastest of three runs, with the slowest in parentheses.

| Path | 10,000 parcels | Coastline, line | Coastline, filled |
| --- | ---: | ---: | ---: |
| Whole features (`551e2735d`) | 1.4 (1.9) | 44 (51) | 50 (61) |
| Moved vertices | 1.7 (2.1) | 9.5 (17) | 18 (24) |

The steps on the coastline drawn as a line, each from its own fastest run:

| Step | Whole features | Moved vertices |
| --- | ---: | ---: |
| Edit the `FeatureSet` | 3.2 | 3.2 |
| `submit` until the worker applied it | 18 | 1.7 |
| Apply to the renderer, draw and return the frame | 20 | 4.2 |

Small features gain nothing: the difference for the parcels is within the noise. Every frame had the same pixels on both paths. Both used the same Wasm module, with a real `worker_threads` worker in Node.js, at a load average of 73 to 82. Snapping, WebGPU and a display are not included.

## Method

One shared corner of four parcels, or one vertex of the coastline, follows a spiral of pointer positions within 105 CSS pixels at 0.2 m per pixel in EPSG:6677. Each move snaps to a vertex within 10 pixels or else to an edge within 8, edits the features and prepares a frame. The first 50 moves of each run are left out. Parcels used 2,000 moves and the coastline 110. The run order changed between the three rounds.

- **Parcels:** 10,000 polygons of 8 vertices on a shared, uneven grid, with a fill and a line layer.
- **Coastline:** one feature of 50,000 vertices, as a line, and as a polygon with a fill and a line layer.

The paths:

1. **TypeScript, whole features.** `VertexDragController` of `packages/edit`, then the changed features as GeoJSON through `renderer_gpu_batch`.
2. **TypeScript, moved vertices.** The same controller, then `set_gpu_batch_vertices` of pull request #976.
3. **Rust, moved vertices.** One call for each move. It snaps with a scan of the candidates from the grid of the batch and previews with `ml2d_edit::Drag` of #976.

On the coastline all three paths wrote the same bytes for the GPU. On the parcels the two TypeScript paths did, and 7 of 150 positions of the Rust path differed by less than 1e-11 m, because it measures distances in CRS units instead of pixels.

## Limits

- Node.js on an Apple M4 Pro with a load average of about 90 to 110. Compare the large differences only.
- No GPU and no display, and a worker only in the section on sessions. The upload to the GPU and the delay of an asynchronous query are not included.
- The Rust snap handles views without a tilt, and has no index within a feature.

## Reproduction

Measured at `4fd940f9b` with #996 and #976 (`291056bc8`) merged. Paths 2 and 3 need temporary Wasm exports and a snap function that are not in the repository, so the script cannot run on `main`. To repeat the comparison, export the vertex move, and time the steps above around the frame preparation of [untiled-memory.mjs](untiled-memory.mjs).
