---
type: Measurement
title: Untiled fills and lines on WebGPU
status: stable
---

# Untiled fills and lines on WebGPU

A prototype drew polygons and lines in the coordinates of a projected CRS without cutting them into tiles. With 100,000 polygons in view, a pan prepared no new vertices and moving one polygon sent 740 bytes. The same view took 213–217 ms per pan through tiles. This answers the first check of [source abstraction](../issues/source-abstraction.md#prototypes). The code is local and was not merged, so the commands cannot be replayed from this repository.

## Method

The base was [`179252bf`](https://github.com/MIERUNE/ml2drender/commit/179252bf), measured on 2027-01-01 on an Apple silicon Mac. The native release build had LTO turned off and the `gpu-prototype` feature on.

The data is a grid of polygons with nine corners each, 12 m across and 15 m apart, in a Transverse Mercator CRS with the parameters of EPSG:6677. One fill layer with a data-driven color and one 1.5 px line layer draw it in a 1024 × 1024 view that shows everything. Queries are on. Times are medians of 15 runs and a range covers repeated runs.

The two tiled columns give the core the same polygons as inline GeoJSON in longitude and latitude. One draws them in the projected view and the other in Web Mercator. Their frames were byte-identical to those of the base revision.

Times cover the preparation of a frame on the CPU. They leave out the upload, drawing on the GPU and presentation, so they are not input latency.

## Results

| 100,000 polygons | Untiled | Tiles, projected view | Tiles, Web Mercator |
| --- | ---: | ---: | ---: |
| First frame | 77–79 ms | 397–411 ms | 161–169 ms |
| First frame, bytes | 74,450,288 | 88,662,660 | 69,619,172 |
| Pan | 0.01–0.02 ms | 213–217 ms | 43–46 ms |
| Pan, bytes | 0 | 88,562,196 | 0 |
| Frame after moving one polygon | 0.02 ms | 232–238 ms | 0.26 ms |
| The same, bytes | 740 | 88,096,692 | 680 |
| Query at a point | 0.39–0.56 ms | 0.06 ms | 0.15–0.17 ms |
| Memory held | 84.5 MiB | 425.6 MiB | 509.3 MiB |

| 10,000 polygons | Untiled | Tiles, projected view | Tiles, Web Mercator |
| --- | ---: | ---: | ---: |
| First frame | 10.8 ms, 7.4 MB | 48 ms, 13.1 MB | 28 ms, 15.7 MB |
| Pan | 0.01 ms, 0 B | 32 ms, 12.6 MB | 5.7 ms, 0 B |
| Frame after moving one polygon | 740 B | 35 ms, 11.4 MB | 740 B |
| Memory held | 8.8 MiB | 53.8 MiB | 72.2 MiB |

The edit sends the same number of bytes at both sizes. Point queries scan every feature and grow with the collection.

Edits through tiles in Web Mercator are already small. The gain is largest in a projected view, where tiles are placed in output pixels and rebuilt whenever the camera moves.

## What the renderer needed

- **Three separate parts.** The data holds features with their IDs and revisions. The mesh holds vertices relative to an origin in the CRS. The placement turns the mesh into the view. A camera move changes only the placement.
- **No change to the frame format or the TypeScript executor.** A batch fills the tile address of a mesh with a placeholder.
- **Rebuilds.** The mesh is built again after a change to the filter, to line joins, caps or their limits, to the origin, and to the integer zoom or global state if one of those reads it. Color, opacity, width, gap, blur, offset, feature state and the camera do not rebuild it. The first use of `fill-outline-color` does, because it adds a channel.
- **Nearly duplicated code.** Detecting changes and evaluating paint look almost the same for tiles and batches, and could be shared.

## Correctness

- After each of 60 random edits in six seeded runs, vertices were within 0.01 px of a fresh renderer and ordered hits were equal.
- In Chrome, 512 × 512 pictures were compared with the CPU renderer's tiled picture, drawing only polygons. Between 14 and 274 pixels differed by more than 32 levels, against 3 to 117 for the tiled WebGPU picture. In enlarged samples they were single pixels along edges. Why there are more of them was not investigated.
- A fill layer closes and fills a LineString, as in MapLibre. The first version left these out, and only the comparison with the CPU renderer showed it. Tiles cut an open line before closing it, which fills a different area at close zoom. The untiled picture is the right one there.

The CPU render tests were not run, since the drawing code of the CPU renderer did not change.

## Limits

| Distance from the origin | Largest error at 66 px per meter |
| ---: | ---: |
| 500 m | 0.004 px |
| 4 km | 0.03 px |
| 30 km | 0.125 px |

- **Wide data needs several origins.** GPU positions are `f32`, so the error grows with the distance from the origin.
- **Many moved features.** After 64 features have outgrown their place in the buffers, the whole mesh is sent again, about 74 MB at 100,000 polygons.
- **Refused with a reason.** These are a CRS other than that of the view, sort keys, patterns, dashes, gradients, translation, rounded corners, a view that is both turned and stretched, `line-offset` with queries on, and filters that read the geometry.
- **Not tried.** Points, labels, and drawing through `MapSession`.
