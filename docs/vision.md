---
type: Guide
title: Why ml2drender
---

# Why ml2drender

Suppose you move a road on a map in a browser. You want its casing, name and selection area to follow the new line. Later, a server needs to produce a high-resolution image of that same road network in a local coordinate system. With ml2drender, the application can use the same MapLibre style and edited data for both jobs. The server needs no GPU.

The CPU renderer supports interactive maps and independent images in the same projected view, and aims not to give up on MapLibre Style Spec visual features without a GPU. The goal is to preserve that agreement when a GPU draws the interactive map.

## From an edit to an image

1. **Update the map.** The application keeps the original coordinates and the undo history. It sends a [map session](../README.md#declarative-map-sessions) the state it wants. The session decides which geometry, pixels and hit records it can reuse. A click targets the frame on screen, even when a newer update is loading.
2. **Choose the output grid.** The same Web Mercator source tiles can supply a map in a national grid or a regional projection. The renderer [projects vector geometry](decisions/0005-projection-independent-rendering.md) into the output view before applying pixel widths and placing labels. A road can curve in the new projection while its stroke keeps its width and its lettering stays legible.
3. **Render independently.** The application supplies the style, data and relevant state to `MapRenderer`. The [pure Rust core](decisions/0001-pure-rust-sans-io-core.md) requests resources from the host, so a browser can fetch them over HTTP and a server can read a local archive. For XYZ tiles, neighboring workers can make the same placement decision for point labels that cross a border when the source tiles have enough buffer.

The two [APIs](decisions/0004-reactivity.md) have different lifetimes. A session follows one viewport over time. Independent renders can overlap without sharing camera state. The application decides which edits to publish and which temporary effects, such as a hover highlight, belong in an export.

## What works today

[What to work on next](focus.md) lists what the renderer can already draw but the public API cannot reach yet.

| Output | Availability |
| --- | --- |
| CPU images and tiles, including [projected output](../README.md#projected-coordinate-reference-systems) | JavaScript, Python and Swift. Mercator images can be tilted up to 85 degrees. |
| Interactive CPU maps | JavaScript sessions support Web Mercator, zero-pitch globe views and explicit CRSs. The Rust CPU core also tilts flat maps and globes through `Renderer::set_pitch`. See [workflow support](issues/interactive-map-roadmap.md#workflow-support). |
| Buildings on the CPU | Opt-in `cpu-extrusion` experiment on flat and tilted maps and tiles; globe buildings, terrain and elevated lines run on the CPU through the [software perspective](issues/software-perspective.md) pass. |
| Terminal map | [Experimental example](../examples/terminal/README.md) |
| Interactive WebGPU maps | [Experimental option](../README.md#draw-with-webgpu) of `createBrowserMap` for globes and flat maps in Web Mercator and explicit CRSs. Tilt and terrain are in the [prototype](../examples/webgpu-prototype/README.md) only. |
| Interactive editing in a projected CRS | [JavaScript sessions](../README.md#use-a-projected-crs-in-a-session) support camera updates, feature queries and [data in the units of the CRS](measurements/untiled-batches.md). Browser controls follow the projected grid. [MapLibre GL JS can also display reprojected sources](../README.md#maplibre-gl-js-in-any-crs). |
| Browser tests without WebGL | Private [`@ml2d/testing`](../packages/testing/README.md) package for Playwright and Vitest browser mode. See [open gaps](issues/testing-package.md). |
| SVG export | [Design proposal](issues/svg-export.md) |

## What should agree across outputs

The [MapLibre GL JS render tests](../README.md#conformance) provide a reference for supported styles. We document [intentional differences](decisions/0002-gl-js-compatible-rendering.md). For outputs without a reference image, the goal is to share the rules that determine the result and let each backend choose how to execute them.

In principle, the CPU renderer does not give up on MapLibre Style Spec visual features. Tilted cameras, buildings, terrain, sky and lighting should remain renderable without a GPU so that headless servers, tests and projected exports can render the same styles as interactive GPU maps. Whether a feature ships in the standard Wasm build is decided by binary size and its cost on flat 2D maps, not by drawing a permanent boundary between 2D and 3D (see [ADR 0009](decisions/0009-pitched-views.md#alternatives-and-consequences)).

What limits the scope is what sets ml2drender apart: a pure Rust core that leaves I/O to the host, drawing without a GPU, a Wasm module small enough for serverless workers, and drawing vectors directly in a projected CRS. A feature that keeps these intact is welcome even when MapLibre GL JS or a native GPU renderer already has it.

For example, a GPU can keep a road mesh between frames and evaluate a color expression in a shader. It should compute the same color, widen the road in the same direction and draw it above the same features as the CPU. Both backends should use the same label placement and agree on which feature a click selects. Small differences at antialiased edges are acceptable. The backends share the rules and [not a common drawing format](decisions/0008-source-access.md#proposed-decision).

For a fixed extent and CSS viewport, increasing pixel density should sharpen the map without moving labels. Changing the page shape or map extent can change which labels fit.

## What to optimize

- **One image.** Minimize startup time and peak memory. Keep GPU dependencies out of CPU deployments.
- **A long-lived worker.** Reuse resources across compatible requests while bounding the memory held by overlapping draws. Measure [waiting for resources](measurements/glyph-waterfall.md) as well as CPU time.
- **An interactive map.** Keep [edits](issues/spatial-invalidation.md) proportional to the affected features and screen area. Measure input latency and check that [picking stays in sync](measurements/map-session/README.md).

The [draft on source access](decisions/0008-source-access.md) examines how to keep these costs independent. Buildings, terrain and tilted views should help users read the map without adding noticeable work to ordinary 2D rendering. [AGENTS.md](../AGENTS.md) sets the limits and says when a small slowdown is worth a simpler design.

## Where the application takes over

A query can identify a road, but its returned geometry can be clipped or rounded during tiling. Use a stable source and feature ID to look up the original record for editing. The renderer owns the shared map truth—style evaluation, projection, rasterization, label placement, presented-frame hit testing, and screen-to-CRS coordinate conversion—so that browsers, workers and native servers agree on the map.

An editing layer or host application owns everything that does not need the renderer's internal tiles or caches: snapping rules and spatial candidate indexes over source coordinates, topology checks, undo history, access control, storage, and page layout including legends and PDF pages. On the web, keeping high-frequency transient overlays (rubber bands, drag handles, snap guides) in JS/TS 2D Canvas or SVG—computing their screen positions from the presented frame's coordinate conversion so they stay aligned with the map during pans—avoids waiting for a full map redraw and avoids Wasm round-trips, while keeping pointer/keyboard gestures, browser storage and UI layout native to the host. [Draft ADR 0010](decisions/0010-interactive-editing.md) defines this boundary.

The host supplies I/O, byte caching and scheduling. The renderer supports [specific projection methods](../README.md#projected-coordinate-reference-systems) and performs no datum transformation. The application must arrange any required datum conversion before rendering.
