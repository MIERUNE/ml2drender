---
type: Guide
title: ml2drender reports and tools
---

# ml2drender reports and tools

Start with [What a map session guarantees](../map-sessions.md) for the session API. These reports cover the [ml2drender source at b8b9f02](https://github.com/MIERUNE/ml2drender/tree/b8b9f02dd619a5f69e3ce8ae1738e495489f1db0) and the earlier revisions named in individual reports.

See [VM integration](integration/README.md) for the renderer roadmap and frame measurements.

For comparisons between VM revisions, see [renderer setup and replay scripts](integration/vm-replays/README.md).

## Reproduce a measurement

For reports that run tools inside a historical renderer checkout, copy `docs/measurements` into a worktree at the revision named in the report. For example, from the root of this repository, run

```sh
git worktree add --detach ../ml2drender-replay b8b9f02dd619a5f69e3ce8ae1738e495489f1db0
mkdir -p ../ml2drender-replay/docs
cp -Rn docs/measurements/. ../ml2drender-replay/docs/measurements/
cd ../ml2drender-replay
```

The crates were renamed on 2027-01-02. Reports measured before the rename use the names of their revision. To run such a command on a later one, replace `-p ml2drender` with `-p ml2d-render`, `-p ml2drender-wasm` with `-p ml2d-wasm` and so on, and the Rust path `ml2drender` with `ml2d_render`. The package directories and the file names of the builds stayed the same.

Use the revisions, build options and fixtures listed in the report. Some experiments also require a local tile snapshot.

The [integration studies](integration/README.md) use a separate ml-style-vm checkout for VM benchmarks. In those commands, `benches/`, `scripts/` and `docs/measurements/` refer to the VM repository unless the report specifies a renderer checkout. Commands that use `docs/render/integration/` run in the [historical VM checkout](https://github.com/MIERUNE/ml-style-vm/tree/833b0280710a728a5d7ed1e4e47be3052ca1dd3f/docs/render/integration).

## Map sessions and runtime changes

- [Map experience baseline](map-experience.md)
- [Loading and moving a map compared with MapLibre GL JS](gl-js-experience.md)
- [Wave 2 CPU and WebGPU results, phone zoom response and next priorities](wave24/README.md)
- [Zoom response in Tokyo and Berlin after the projection and cache fixes](zoom-response.md)
- [Retained frames and partial redraws](vector-draw.md)
- [WebGPU and GL JS zoom response with a simulated phone](webgpu-phone/README.md)
- [Reactive map updates and React and Svelte bindings](reactive-map/README.md)
- [Style updates at the TypeScript session boundary](structural-edits/session.md)
- [Inline GeoJSON submissions and frame timings](structural-edits/geojson-submit.md)
- [MapSession verification](map-session/README.md)
- [Session validation and compilation costs](map-session/validation.md)
- [Feature state transfers in MapSession](map-session/feature-state.md)
- [Unchanged feature state](feature-state-resend.md)
- [Native Metal replay of WebGPU fills and lines](wgpu-replay/README.md)
- [Browser maps on CPU and WebGPU](browser-map-webgpu.md)
- [Building style evaluation on WebGPU pans](building-styles.md)
- [Querying a displayed frame](feature-queries.md)
- [Layer edit render coverage](layer-edits.md)
- [Live layer, source and image render tests](live-layer-edits.md)
- [Inline style replacement](set-style.md)
- [Static map CPU time through PNG encoding](static-request.md)
- [Preparing a style for a single static image](static-style-snapshot.md)
- [First static render and optimizations that did not pay off](first-static-render.md)
- [Memory budgets for compiled Wasm styles](style-cache.md)
- [Native worker-pool scaling with shared compiled styles](shared-compiled-styles.md)
- [Overlapping glyph requests with slow tiles](glyph-waterfall.md)
- [Which draws should overlap glyph requests by default](overlap-default.md)
- [Caches for short-lived renderers on random city tiles](short-lived-caches.md)
- [Timed paint replay in the GL JS render tests](timed-paint.md)
- [Updating one point in an inline GeoJSON source](geojson-updates.md)
- [Rendering after the ml-style-vm update](ml-style-vm-d30f430.md)

## Browser rendering and camera motion

- [Sharing browser demo assets between workers](browser-assets.md)
- [Host image decoding](host-image-decoding.md)
- [Browser demo startup in Web Mercator](browser-startup.md)
- [Browser demo tile size and margin](browser-tiles.md)
- [Tile edges in the browser demo](browser-tile-edges.md)
- [Continuous camera replay](continuous-replay.md)
- [Pixel reuse and feature counts during a pan](pan-regions.md)
- [Spatial candidates and moving a point](spatial-candidates.md)
- [Editing one point of a large collection](edit-in-place.md)
- [Untiled fills and lines on WebGPU](untiled-batches.md)
- [Dragging a vertex with the editing core in TypeScript or Rust](edit-drag-paths.md)
- [Finding vertices and edges in dense geometries from an editor](edit-spatial-index.md)
- [Editing parcels in a projected CRS and printing them](parcel-editing.md)
- [Raster windows in a projected CRS](raster-windows.md)
- [Replacing one polygon in a fill bucket](fill-bucket-patches.md)
- [Continuous symbol fades](continuous-fades.md)
- [Stationary symbol fades](stationary-fades.md)
- [Coverage during symbol transitions](icon-crossfade.md)
- [Progressive glyph previews in a Chrome worker](progressive-glyph-previews.md)

## Globe and projections

- [Standard Wasm size, building layers and zoom costs](standard-build.md)
- [CPU Mercator and globe views with shared camera pitch](tilted-camera.md)
- [Projected views during pans and overlapping requests](projected-views.md)
- [World and perspective projections against PROJ 9.9](world-projections.md)
- [Globe atmosphere at zero pitch](globe-atmosphere.md)
- [Globe memory and moving views](globe-motion.md)
- [Globe geometry during repeated zooms](globe-camera-cache.md)
- [Globe horizon outline](globe-limb.md)
- [Globe raster sampling on a projected tile mesh](globe-raster-mesh/README.md)
- [Sampling tiled rasters on the Globe](globe-raster-runs.md)
- [Globe fill redraw optimization](globe-redraw.md)
- [Globe fill and line subdivision](globe-subdivision.md)
- [Globe tiles in view](globe-tiles-in-view.md)
- [Projected path refinement](adaptive-edges.md)
- [Empty cells in projected tile masks](empty-projection-cells.md)
- [Projected fill pruning and edge reuse](projected-fill-pruning.md)
- [Wasm projection batches](wasm-projection-rows.md)

## Tiles, sources and memory

- [Direct file output in Wasm and a local Worker](static-worker.md)
- [Wasm function sizes and symbol sorting](wasm-functions.md)
- [Cache replay](cache-replay.md)
- [Tile cache accounting and memory during overlapping renders](tile-cache-budget.md)
- [Memory with many tiles in progress](concurrent-draws.md)
- [Large pictures drawn in bands of rows](picture-bands.md)
- [Reading inline GeoJSON collections](inline-geojson.md)
- [GeoJSON tiling and clustering](geojson-tiling.md)
- [Output-sized Mercator framebuffers](mercator-margin.md)
- [Projected MVT export](mvt-export.md)
- [Overzoom geometry bounds](overzoom-bounds.md)
- [Memory retained by symbol and fill buckets](retained-buckets.md)
- [Keeping tiles across zoom changes](retained-tiles.md)
- [Reserving output for a grid of cached tiles](tile-output.md)
- [Drawing several XYZ tiles as one image](metatiles.md)

## Lines, fills, points and rasters

- [Line drawing](line-drawing.md)
- [Sampling repeated dashes on roads](dash-sampling.md)
- [Wasm SIMD line profile on Americana](wasm-lines/README.md)
- [Clipping thin line segments](thin-line-clipping.md)
- [Thin dashed strokes on static tiles](thin-dash-spans.md)
- [Thin lines with `line-offset`](thin-offset-lines.md)
- [Skipping offscreen Mercator lines](mercator-line-clipping.md)
- [Empty line buckets](empty-line-buckets.md)
- [Empty fill groups](fill-empty-groups.md)
- [Skipping redundant fill work](fill-occlusion.md)
- [Reusing Mercator ring vertices for fill outlines](tokyo-ring-projection.md)
- [Polygon scans for opaque fills](fill-polygon-scan.md)
- [Translucent fill scans and polygon bounds](translucent-fill-bounds.md)
- [Drawing circles and heatmaps](point-layers.md)
- [Translucent raster shading and RGBA output](translucent-raster.md)
- [Raster textures on CPU and WebGPU](raster-textures.md)

## Labels, fonts and glyphs

- [Style-declared OpenType fonts](font-faces.md)
- [Host-provided glyphs](host-glyphs.md)
- [Drawing ideographs with the device's fonts](local-ideographs.md)
- [Ways to load Japanese glyphs in Chrome](glyph-loading.md)
- [Tile latency with elevation and warm glyphs](demo-waterfall.md)
- [Decoding SDF glyph ranges](glyph-pbf.md)
- [Glyph discovery after a preview](glyph-preview.md)
- [Japanese label benchmarks](japanese-labels.md)
- [Short horizontal label shaping](single-line-shaping.md)
- [Sharing line vertices and label quads](shared-symbol-geometry.md)
- [Sharing layout inputs during symbol bucket construction](symbol-layout-inputs.md)
- [Skipping transparent SDF fragments](sdf-coverage.md)
- [Text edge quality](text-quality.md)

## Render tests and image quality

- [Render quality limits](render-quality.md)
- [Flat GL JS render tests](flat-render-tests.md)
- [Flat camera roll and PNG-backed Canvas fixtures](static-fixtures.md)
- [Parallel GL JS render tests](parallel-render-tests.md)
- [Comparing the renderer with MapLibre GL JS on Metal](gl-js-metal.md)
