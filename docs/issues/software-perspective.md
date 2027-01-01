---
type: Issue
title: Experimental software perspective
status: draft
---

# Experimental software perspective

For ordinary Mercator and globe views, call `Renderer::set_pitch(degrees)` before `needs()` and draw with `render()`. This path projects geometry directly. It accepts 0 through 60 degrees and keeps tiles level. Mercator buildings require the `cpu-extrusion` feature. CPU buildings on a globe remain open. See [camera measurements](../measurements/tilted-camera.md).

The core crate's `perspective` feature enables an experimental software pass for terrain and elevated lines in Mercator. It consumes the WebGPU prototype's meshes in Rust and needs no GPU device. When a view has neither terrain nor elevated line layers, `render_at_pitch` uses the ordinary renderer and restores the previous pitch after drawing. For external tile sources set the intended pitch before resource discovery so distant tiles are available.

## Terrain and elevated lines

1. Set a Web Mercator viewport without margins. Call `prepare_perspective()` before polling `needs()` to include a style's terrain source. A host can supply a regular elevation grid in meters with `set_terrain`.
2. Supply resources until `needs()` is empty. Use `render_at_pitch(degrees)` for a still or `render_at_pitch_ms` for a sequence. Both accept 0 through 60 degrees.
3. For picking, enable feature queries before rendering and use point queries on the resulting index. The nearest visible roof, wall or elevated line occludes the ground.

GeoJSON line sources can use `heightMode` of `absolute` (meters above sea level), `ground` (meters above the sampled ground), or `none` (ordinary lines). The elevated stroke uses the third coordinate, width, color, opacity, joins and caps. Dashes, patterns and gradients on raised lines remain open. Symbol filters using `pitch` or `distance-from-camera` are resolved at each candidate anchor.

The terrain and elevated-line pass drapes a finite flat image, including its labels and circles, over the ground. The far edge can run out of imagery. It currently draws the near DEM mesh and approximates lighting by interpolating vertex colors. It does not reproduce the GPU's upright marks, distant terrain mesh, or the sky. Tiled views, globe and explicit projected views are outside this entry point.
