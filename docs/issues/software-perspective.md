---
type: Issue
title: Experimental software perspective
status: deprecated
---

# Experimental software perspective

This issue is closed. Software perspective support for terrain, elevated lines, building patterns, distant terrain coverage and depth handling landed through [#896](https://github.com/MIERUNE/ml2drender/pull/896), [#905](https://github.com/MIERUNE/ml2drender/pull/905), [#908](https://github.com/MIERUNE/ml2drender/pull/908), [#910](https://github.com/MIERUNE/ml2drender/pull/910), [#911](https://github.com/MIERUNE/ml2drender/pull/911) and [#916](https://github.com/MIERUNE/ml2drender/pull/916). The remaining question on extra ground imagery for steep terrain is carried in [ADR 0009](../decisions/0009-pitched-views.md#open-questions).

For ordinary Mercator and globe views, call `Renderer::set_pitch(degrees)` before `needs()` and draw with `render()`. This path projects geometry directly. It accepts 0 through 85 degrees and keeps tiles level. Mercator buildings require the `cpu-extrusion` feature. See [camera measurements](../measurements/tilted-camera.md).

The core crate's `gpu-prototype` feature enables an experimental software perspective pass for terrain, elevated lines and globe buildings. It consumes the WebGPU prototype's meshes in Rust and needs no GPU device, matching the goal that the CPU renderer does not give up on MapLibre Style Spec visual features without a GPU. When a view has neither terrain nor elevated geometry, `render_at_pitch` uses the ordinary renderer and restores the previous pitch after drawing. For external tile sources set the intended pitch before resource discovery so distant tiles are available.

`gpu-prototype` and `cpu-extrusion` can be built independently. With only `gpu-prototype`, visible Mercator buildings use the perspective mesh in `render_at_pitch`. Ordinary `render()` skips them. The browser WebGPU build enables both features so a CPU fallback can still draw buildings with patterns and shadows.

## Terrain and elevated lines

1. Set a Web Mercator, globe or projected viewport without margins. Call `prepare_perspective()` before polling `needs()` to include a style's terrain source. A host can supply a regular elevation grid in meters with `set_terrain`.
2. Supply resources until `needs()` is empty. Use `render_at_pitch(degrees)` for a still or `render_at_pitch_ms` for a sequence. Both accept 0 through 60 degrees.
3. For picking, enable feature queries before rendering and use point queries on the resulting index. The nearest visible roof, wall or elevated line occludes the ground.

GeoJSON line sources can use `heightMode` of `absolute` (meters above sea level), `ground` (meters above the sampled ground), or `none` (ordinary lines). The elevated stroke uses the third coordinate, width, color, opacity, joins and caps. Dashes, patterns and gradients on raised lines remain open. Symbol filters using `pitch` or `distance-from-camera` are resolved at each candidate anchor, and CPU labels can be placed on terrain surfaces.

The terrain pass drapes a finite flat image over the ground and streams terrain, globe buildings and elevated lines into its depth buffer, with projected surfaces clipped to the view. On tilted Mercator terrain it draws the near elevation grid and the coarser one of the distance, so the ground reaches the far edge of the view as on WebGPU. The image has as many more pixels on each side of the view as the relief brings into view, in Mercator, on globes and in projected views. An estimate from the lowest and highest ground gives that number. Only where the relief is more than a quarter of the camera's height, or the estimate asks for more than 16 MiB, does the pass measure what each ground triangle shows. It approximates terrain lighting by interpolating vertex colors. Tiled views remain outside this entry point.

## Where the ground extends beyond the picture

Extreme terrain can still bring points outside the source picture into view, since the extra pixels are limited to 16 MiB. On a globe the software pass finds the point of the sea-level picture from the depth of each pixel, and in the transition to Mercator it interpolates that point over each triangle. Then it samples the picture for ground color. If the sample falls outside the picture or behind the camera, the existing color and depth must both survive. Otherwise a later triangle can fail the depth test against a surface that never supplied a pixel.

At `2d7a2e36`, a 128 × 128 view at zoom 11 and pitch 45° over a 2 × 3 grid with a 1,500 m middle row wrote depth without a color sample at 1,706 pixels. The opaque input in `globe_terrain_leaves_depth_untouched_without_a_picture_sample` makes every sampled pixel observable. Run `cargo test --release --locked -p ml2drender --lib --features gpu-prototype globe_terrain_leaves_depth` to check that the two sets of pixels coincide.

The remaining question is how much extra ground imagery to prepare. Compare the drawn and picked roof edges on both sides of a steep hill as the camera moves. Record how many visible points lack a sample and the extra memory needed to cover them within the software pass's 32 MiB scratch budget.
