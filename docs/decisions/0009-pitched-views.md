---
type: ADR
title: "ADR 0009. Tilt views with one camera for every backend"
status: draft
---

# ADR 0009. Tilt views with one camera for every backend

## Context

Camera pitch started out of scope. Since then both backends have grown most of what it needs. Views draw buildings in perspective with a depth buffer, and their shadows are held on the map, so a tilted camera can read the same strips. The [WebGPU prototype](../../examples/webgpu-prototype/README.md#buildings-and-terrain) already accepts 0 to 60 degrees through `gpu_frame_at_pitch`.

A CPU prototype on the unmerged branch `feat/cpu-pitch` draws static Web Mercator views at up to 60 degrees. It draws the flat layers into a larger image seen from straight above, resamples that image through the camera, and draws buildings directly into the output. On its street grid of 132 buildings, a 640 × 420 view with shadows takes about 14 ms at 50 degrees and 16 ms at 60 degrees on macOS arm64.

Two properties of the flat image limit that method.

| Pitch | Flat image / output, in pixels | For a 1024 × 1024 output | Ground rows per output row at the top edge |
| ---: | ---: | ---: | ---: |
| 30° | 1.8 | 7 MB | 1.8 |
| 45° | 3.2 | 13 MB | 3.2 |
| 60° | 11.2 | 47 MB | 11.2 |

These numbers follow from the camera of GL JS, whose distance is 1.5 times the height of the view. They leave out filter margins. Bilinear sampling reads two rows, so at 60 degrees most ground rows near the top are never read, and thin lines there can break up. Labels lie on the ground, where GL JS keeps them upright by default.

The render tests skip 287 cases for their pitch. Of these, at least 189 use flat Web Mercator without terrain, and 159 of those stay within 60 degrees without roll or sky.

## Proposed decision

**Scope.** Support `pitch` from 0 to 60 degrees in views on flat maps. Tiles stay orthographic at zero pitch, because neighbors drawn in separate requests have to join. Globes, roll, terrain on the CPU and angles above 60 degrees stay out of scope. Reject unsupported combinations with an error that names them. Never draw them flat without notice.

**One camera.** Make pitch a property of `View` and derive one camera from it. Drawing, tile selection, label placement, hit testing and marker positions all read that camera, on the CPU and on WebGPU. Match GL JS in field of view and in the meaning of `center` and `zoom`. At zero pitch, keep the existing code path and its exact output.

**Project geometry, not a finished map.** Send the vertices of fills and lines through the camera, as [ADR 0005](0005-projection-independent-rendering.md) does for map projections. Straight edges stay straight under perspective, so tilting needs no further subdivision. Clip at the near plane before dividing by depth. Rasters and elevation layers are sampled at the ground position of each output pixel, from a resolution that suits the distance.

**Labels and circles follow their alignment properties.** Honor `text-pitch-alignment`, `icon-pitch-alignment`, `circle-pitch-alignment` and `circle-pitch-scale`. Place labels and test their collisions in the tilted view.

**Coarser tiles in the distance.** Select tiles by their distance from the camera. Style zoom stays that of the view, so widths and filters do not change between tiles.

**Maps in other projections tilt too.** The camera acts on the output plane, after the CRS projection, so it needs nothing from Mercator. Deliver Web Mercator first and avoid assumptions that would block the rest.

## Order of work

1. Move the camera into one type shared by the CPU and WebGPU, with `pitch` in the Rust `View`. Settle this with the owner of `feat/cpu-pitch` first.
2. Bring in the CPU buildings of that branch, which already draw straight into the output.
3. Draw fills and lines through the camera and compare them with the flat image in quality, time and peak memory. Keep the flat image for a layer type only where it measures better.
4. Add labels and circles, then distant tiles.
5. Expose `pitch` in JavaScript, Node.js, Python and Swift together, once the matching render tests pass.

## Alternatives and consequences

- **Keep the flat image for everything.** It works today and reuses every layer unchanged. Its memory grows with the angle, distant lines alias, and labels cannot stand upright. A prefiltered image would reduce the aliasing at the cost of more memory and a softer foreground.
- **A separate renderer for tilted views.** The prototype's `PitchedRenderer` keeps the change contained, but every binding, session and test would need a second path.
- **Tilt only on WebGPU.** Servers without a GPU could not draw what a browser shows, and tests without WebGL could not cover tilted maps.

Every layer type gains a second transform to test. Fast paths that assume an affine view, such as moving kept pixels when panning, must switch off when the view is tilted. The size of the Wasm binary counts against this feature, since users who never tilt a map download it too.

## Before adoption

- Views at zero pitch are identical in RGBA, and the benchmark shows no slowdown.
- A 1024 × 1024 view at 60 degrees with shadows and dense tiles stays within 128 MiB of Wasm memory.
- Remove the skip rule for pitch within the scope above. List each case that still fails in `known-failures.json`.
- The same view agrees in position between the CPU and WebGPU.

## Open questions

- Should buildings hide labels behind them? GL JS and the style specification need checking first.
- What do flat layers listed after a building layer do where a building stands? The CPU prototype paints over it, and the WebGPU prototype rejects some of these orders.
- Is continuous tilting on the CPU worth optimizing, or only single pictures? Single pictures come first.
