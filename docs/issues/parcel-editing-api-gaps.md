---
type: Issue
title: Measurements and remaining API gaps from projected parcel editing
status: deprecated
---

# Measurements and remaining API gaps from projected parcel editing

This issue is closed. [examples/parcels](../../examples/parcels/README.md) had to convert its parcels to longitude and latitude and back, which took most of the time to load 10,000 of them. Since [#1012](https://github.com/MIERUNE/ml2drender/pull/1012), [#1017](https://github.com/MIERUNE/ml2drender/pull/1017) and [#1030](https://github.com/MIERUNE/ml2drender/pull/1030), sessions and independent renders accept polygons, lines, points and labels in the units of the CRS, on the CPU and WebGPU. The numbers are in [Editing parcels in a projected CRS](../measurements/parcel-editing.md).

| What was left | Where it continues |
| --- | --- |
| Features with many vertices, edges and snapping | [Editing candidates](editing-candidates.md), with a [measurement of the editor's own index](../measurements/edit-spatial-index.md) |
| Orthophotos and other rasters on a projected grid | [What a raster window needs](source-abstraction.md#what-a-raster-window-needs) |
| Data in another datum | The application converts it. The renderer rejects a batch whose PROJJSON differs from that of the view. |
| Labels with leader lines | No issue yet. They take part in collision detection, so a [custom layer](wasm-modules.md#could-an-application-supply-a-custom-layer) alone cannot place them. |
