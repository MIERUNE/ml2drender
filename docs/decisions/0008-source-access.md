---
type: ADR
title: "ADR 0008. Separate data access from rendering"
status: draft
---

# ADR 0008. Separate data access from rendering

## Context

A map can combine tiled streets, a raster read from an archive, a server query and a point being dragged in memory. Today the drawing code receives all vector data as `TileFeatures`, which bundles a render tile, a clip mask, an MVT layer and optional buckets. GeoJSON enters that path through internal tiling. Other sources may have no tiles or no spatial index.

The same core has to serve three kinds of use, and a design that suits only one of them is not acceptable.

| | Single image | Long-lived worker | Interactive map |
| --- | --- | --- | --- |
| Renderer lifetime | One request | Many requests, some overlapping | Hours |
| What matters | First draw and startup | Throughput | Response to input |
| Memory | Peak of one draw | Total across concurrent draws, under a fixed limit | Stable over a long session |
| Reuse | Almost none | Styles and shared resources | Features, indexes and drawn pixels |

## Proposed decision

Prefer removing an assumption that closes off options over adding an abstraction for a future need. Add a shared interface only when a second real input or backend requires it.

Keep these concerns independent of each other.

1. **Retrieval and drawing.** One file, tile, query or edited feature can feed the same drawing code. Retrieval units, cache entries, drawing batches and redraw regions are chosen separately.
2. **Data lifetime and frame lifetime.** Queries answer for the frame on screen even after its source has changed or evicted the data.
3. **Size of a change and amount of work.** Cost should follow what is visible and what changed, not the size of the collection. Describe a change independently of who uses it. Each consumer decides what to update or rebuild, and rebuilds everything when it has missed changes.
4. **Meaning and execution.** Style evaluation, geometry and draw order do not depend on how pixels are produced. Pixel output is still judged against [GL JS](0002-gl-js-compatible-rendering.md), and backends that cannot reproduce its rasterization need their own criteria. Share style evaluation, cameras and projections, feature selection, label placement and resource requests. Let each backend choose its buffers and how it rasterizes, and do not make one keep a format that only another needs. Leave a common drawing format open until a second backend needs one. [Rendering backends](../issues/rendering-backends.md) tracks that question.
5. **Dependencies and scheduling.** Under [Sans-IO](0001-pure-rust-sans-io-core.md), the core states what it needs and the host decides when and where to do the work.
6. **Features and their cost.** A use that does not need an index, a retained frame or a source type should not pay for it in time or memory. The size of the Wasm binary counts, since every use downloads and starts it.

For sources, let the renderer describe the coverage and detail it needs, including effects from outside the visible region. Let each source map that demand to its own retrieval units. A source can answer entirely from memory.

Pass vector geometry and attributes in batches, and raster samples in georeferenced windows. Preserve the coordinate space, coverage and source context needed for styling, clipping and feature identity. Keep format-specific dispatch outside the feature loop. Identify a batch by its own ID and revision, with a tile as one kind of batch, so that retained GPU meshes and hits do not require a tile address. Existing tile batches can keep their masks, zoom and borrowed arrays. A collection without an index can supply all rows in order.

Keep built-in decoders for formats such as MVT in the core. A host adapter can translate a database result or a file window into the same logical inputs without adding a storage driver to the core. [Bindings](0007-host-bindings.md) can choose different memory layouts and transfer strategies. Borrow immutable buffers only while their owner guarantees their lifetime.

A source may narrow a request using spatial bounds or [style dependencies](0003-style-evaluation-boundary.md) when it can preserve every contributor, and must widen it when uncertain. The renderer keeps projection, seam handling, clipping, final filtering, draw order, placement and [hit testing of the presented frame](0004-reactivity.md) uniform. Arrival order must never determine paint order. Associate responses with their request and source revision. Represent edits as immutable snapshots or revision-tagged patches with old and new bounds. [Spatial invalidation](../issues/spatial-invalidation.md) tracks how consumers use them. Distinguish incomplete coverage, confirmed absence and failure to acquire.

### Coordinate spaces

Draw vector data from two coordinate spaces.

| Input | Space while drawing |
| --- | --- |
| XYZ tiles and GeoJSON cut into tiles | Web Mercator |
| Batches | The CRS of the output |

Convert vector data in any other CRS to longitude and latitude on import and use the tiled path. Do the same with a batch when the output has another CRS or the backend cannot draw it. The fallback rounds coordinates as any tiled GeoJSON does. Subdivide long edges before converting them, because a straight line in one CRS can be a curve in another.

Batches state their CRS because a parcel edge is straight in the CRS it was surveyed in, and because a pan then moves the placement and no vertices. Do not add conversion between arbitrary CRSs to the drawing code. A third space, such as another tile grid, needs a real input first. Rasters in other grids remain an [open question](../issues/source-abstraction.md#prototypes).

Longitude and latitude here mean those of the datum of the map, whichever it is. The renderer does not turn them into WGS 84.

## Alternatives and consequences

- **XYZ tiles for everything.** An editing layer would have to invent tile identities, and rounding to tile coordinates could move its geometry.
- **A row iterator for everything.** Allocating each feature separately discards layout and clipping information and makes columnar formats and dense scenes expensive.
- **I/O inside a feature iterator.** This complicates cancellation, request sharing, progressive rendering and single-threaded Wasm hosts.
- **A mutable edit buffer shared with the renderer.** Hit tests could disagree with the screen, and an edit without bounds forces a full redraw.
- **Projection, clipping or simplification in each source.** Results would differ at the antimeridian, the poles and projection seams.
- **Storage drivers in the core.** They would enlarge every build, limit Wasm portability and hide memory from the host's limits.

Keep the existing GL JS-compatible GeoJSON path. A direct path that does not round coordinates would be an explicit choice. Where only display precision matters, first try [a higher `maxzoom`](../issues/source-abstraction.md#precision-of-tiled-geojson).

The renderer does not transform datums. The host converts coordinates to the datum of the map before passing them in.

An extra batch type adds code and a second path to test. It is justified by inputs the tiled path cannot serve well, such as columnar data, coordinates already in the CRS of the output, or grids that are not quadtrees. A [prototype on WebGPU](../measurements/untiled-batches.md) supports this for a projected CRS, where it removed the rebuild on each pan and edit. In Web Mercator, edits through tiles were already as small.

A [CPU prototype of raster windows](../measurements/raster-windows.md) supports passing raster samples with their bounds in the CRS of the output. It removed a position error that grows with the width of an `image` source and drew faster. Padding and shared borders have to be part of the contract.

Before adoption, work through the [source abstraction issue](../issues/source-abstraction.md) and meet its acceptance criteria. Leave the public API and batch representation open until those checks establish what must be shared.
