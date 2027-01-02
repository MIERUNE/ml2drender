---
type: ADR
title: "ADR 0009. Tilt views with one camera for every backend"
status: stable
---

# ADR 0009. Tilt views with one camera for every backend

Accepted on 2027-01-02

## Context

Camera pitch started out of scope, and the CPU renderer on main had none when this record was written. Views there already drew buildings in perspective with a depth buffer, and held their shadows on the map, so a tilted camera can read them. The [WebGPU prototype](../../examples/webgpu-prototype/README.md#buildings-and-terrain) accepts 0 to 60 degrees.

By 2027-01-01, three unmerged lines of work had each added more. None of them was pushed. This comparison comes from their code and notes, not from new measurements.

| Work | How the ground is drawn | What it adds | Distance from main |
| --- | --- | --- | --- |
| A. `feat/webgpu-globe`, `feat/webgpu-style-terrain`, `feat/webgpu-marks-in-3d`, each on top of the one before | Layers go through a tilted projection. Terrain on WebGPU reads pictures of the ground at several sizes. | Tilted globes and flat maps, coarser distant tiles, upright labels and circles, hits, terrain on WebGPU. With the `gpu-prototype` feature the CPU tilts its map too, without buildings. | Includes the perspective buildings of main |
| B. `feat/static-style-camera`, which extends uncommitted work in another checkout | A flat picture of the map, as large as the view, laid on the ground | CPU buildings, terrain and tilted globes, `roll`, `centerAltitude`, sky and fog, labels hidden by depth, up to 85 degrees | Predates the perspective buildings of main and shares 28 of its 52 changed core files with later changes there |
| C. `feat/cpu-pitch` | A larger flat picture that covers the far edge | CPU buildings with shadows and ground occlusion from the shadow field of main | Built on an earlier version of the perspective buildings |

The three have separate cameras and entry points. Merging them one by one would leave the core with several answers to where a point appears.

A flat picture also limits quality. To cover the far edge at 60 degrees, it needs 11.2 times the pixels of the output, or 47 MB for 1024 × 1024. At 45 degrees it needs 3.2 times. At the top edge the same factor gives the rows of the picture per row of the output, and bilinear sampling reads only two of them, so distant thin lines can break up. A picture as large as the view avoids the memory but leaves the far ground empty. These factors follow from the camera of GL JS, 1.5 view heights from the center, without margins for filtering.

The render tests skip 287 cases for their pitch. At least 189 of these use flat Web Mercator without terrain, and 159 of those stay within 60 degrees without roll or sky.

## Progress

[#841](https://github.com/MIERUNE/ml2drender/pull/841) put the shared camera on main. The standard CPU build tilts flat maps and globes through `Renderer::set_pitch`, which stands in for a `pitch` field on `View`. The render tests cover 165 more tilted views, and 42 of them are listed in `known-failures.json`. `Renderer::set_roll` turns the screen after the tilt, like the `roll` of GL JS, and six more render tests cover it. WebGPU frames and terrain report a roll as unsupported. [#927](https://github.com/MIERUNE/ml2drender/pull/927) extended CPU pitch to 85 degrees and added sky and fog.

## Decision

**Build on A.** It treats a tilted flat map as a globe that has not begun to bend, so flat maps, globes and the transition between them share one projection. [ADR 0005](0005-projection-independent-rendering.md) asks for the same: project geometry and never warp a finished map. Take features from B and C onto that camera, and leave their cameras and entry points behind.

**One camera.** Set pitch with `Renderer::set_pitch` before resource discovery. Drawing, tile selection, label placement, hits and markers share the same camera parameters on the CPU and on WebGPU. Match GL JS in field of view and in the meaning of `center` and `zoom`. At zero pitch, keep the existing code path and its exact output.

**CPU support.** The standard camera supports tilt without enabling `gpu-prototype`.

**One set of buildings on the CPU.** Keep the perspective buildings of main and their shadow field, and give them the tilted camera. C has done most of this. The painter of B, which draws the WebGPU meshes in software, can serve as a reference in tests.

**Scope.** Cameras support 0 through 85 degrees on flat maps and globes, on the CPU and on WebGPU. Terrain and elevated lines support up to 60 degrees. Tiles stay orthographic at zero pitch, because neighbors drawn in separate requests have to join. Views in other projections [come later](#terrain-beyond-the-first-version). Combinations that a backend cannot draw are reported by name, never drawn flat without notice.

**Every standard layer on the CPU.** Since 2027-01-01, no layer or camera property of the style specification is out of scope for the CPU renderer. What is missing is work not done yet, not a boundary, and it is skipped or reported by name until then. Experiments that draw correctly join the standard build, within the [size rule](#alternatives-and-consequences) below.

**What follows, one at a time.** After `roll`, angles up to 85 degrees, the sky and the fog: the render tests for buildings on a globe, and terrain on the CPU. Move `cpu-extrusion` into the standard build as a change of its own. B has earlier versions of several of these, and of `centerAltitude`.

**The map ends below the horizon.** With a roll, a wide view can reach the horizon within 60 degrees. The map then ends where that of GL JS does: at 85% of the height of the horizon or 89.25 degrees from straight down, and farther when the camera is less than 100 meters above the ground, so that tiles and the picture of rasters stay bounded.

### Terrain beyond the first version

Extend terrain in stages, on the same camera.

1. **Flat Web Mercator and globes**, as in [#820](https://github.com/MIERUNE/ml2drender/pull/820) and [#821](https://github.com/MIERUNE/ml2drender/pull/821). A globe seen from very far away or close to a pole stays level and lists `terrain` as skipped.
2. **Other planar projections, where the scale varies little across the view.** One factor from meters to pixels, taken at the center, then fits the whole view. Decide by that variation and not by the name of the projection, because the scale of Web Mercator varies with latitude too. Report wider views as unsupported. Choose elevation tiles by their resolution on the ground, so that high latitudes do not load needless detail.
3. **Ground past 85.0511 degrees.** Mercator elevation tiles end there. Extend the elevation at their edge instead of falling to 0 m, which would put a cliff around the high ice of Antarctica. This only avoids the cliff and does not show the real terrain.
4. **Real polar elevation** needs a source that is not in Mercator tiles. That belongs to [ADR 0008](0008-source-access.md).

## Steep views

Both renderers tilt up to 85 degrees. Terrain and elevated lines stop at 60 and report more as unsupported. WebGPU reports a roll with terrain as unsupported too.

Above 60 degrees, or less when a roll brings the horizon closer, vector tiles get coarser in the distance. The zoom that a distance calls for is that of GL JS, which applies it to all tiles at once. Even the middle of its view loses detail as soon as the pitch passes 60 degrees: about half a zoom level at 61 degrees and 1.7 at 85. We put quality first and follow mln-rs here. A tile keeps its zoom until the distance calls for one more than 2.5 levels away, and then changes only by the excess. Images and elevations already change their zoom at any tilt.

Central Tokyo in OpenFreeMap Liberty at zoom 15 and 1024 × 768 pixels, with buildings, on macOS arm64. Each time is a single first draw on a busy machine, so compare only the large differences.

| Pitch | GL JS rule | 2.5 levels of tolerance (used) | One zoom |
| ---: | ---: | ---: | ---: |
| 60 | 10 tiles, 162 ms | 10 tiles, 169 ms | 10 tiles, 180 ms |
| 61 | 9 tiles, 205 ms | 11 tiles, 208 ms | 11 tiles, 199 ms |
| 70 | 11 tiles, 207 ms | 25 tiles, 430 ms | 41 tiles, 626 ms |
| 85 | 11 tiles, 180 ms | 14 tiles, 215 ms | 40 tiles, 554 ms |

All three rules pass the same number of render tests, except that one zoom fails one more.

A building can show while the ground that it stands on is below the view. GL JS assumes that features are at most 500 meters high. We load the tiles of sources with buildings up to the place below the camera, which needs no assumption. Buildings taller than the camera are still cut off there.

GL JS accepts a pitch of up to 180 degrees. Beyond 85 degrees the camera looks along the ground or up, which needs a camera that is not defined by the place it looks at. This is left for later.

## Sky and fog

The sky is painted last, under what the map leaves empty, which gives the same colors as painting it first and costs nothing where the map is opaque. The fog is painted after the last layer that lies on the ground, as in GL JS, so that labels, circles and later buildings stay clear. Buildings of earlier layers hide the fog behind them. On a globe the sky follows the limb and fades out between 100 and 1,000 kilometers above the ground, where the atmosphere takes over.

In OpenFreeMap Liberty at 1024 × 768 pixels, they add about 4 to 6 ms to frames of 66 to 221 ms on macOS arm64.

WebGPU paints the sky and the fog in the same order, with the formulas of the CPU in its shaders. Views with terrain do not draw them yet.

## Alternatives and consequences

- **Build on B.** It draws the most on the CPU today. It would bring a second way to draw the ground, with the limits above, and it has to be moved past a large part of main first.
- **Build on C.** It has the best shadows on the CPU, but its separate `PitchedRenderer` would give every binding, session and test a second path.
- **Keep all three behind features.** Nobody has to change course now. Every later change to labels, tiles or hits would then have to be made and tested three times.
- **Tilt only on WebGPU.** Servers without a GPU could not draw what a browser shows, and tests without WebGL could not cover tilted maps.

Fast paths that assume an affine view, such as moving kept pixels when panning, must switch off when the view is tilted.

**Size of the standard build.** Users who never tilt a map download this code too. Since 2027-01-01 the standard build may take such features as long as their size is worth it and flat maps keep their output. [AGENTS.md](../../AGENTS.md) sets how much slower flat maps may become, and for what. Consider a Cargo feature, a separate module or a plugin when one feature adds more than 10% to the gzipped module. By that rule the tilted camera stays in the standard build.

The total had a limit of 2.5 MB gzipped until 2027-01-03. No host required it: [Cloudflare Workers](https://developers.cloudflare.com/workers/platform/limits/#worker-size) limits a Worker to 64 MiB uncompressed and has no limit for the compressed size. What a larger module costs is startup, which Workers limits to one second, memory, and the download in browsers. Judge the total by those. They have not been measured on a deployed Worker yet.

At `4ddb5c60`, built with the options of `pnpm build:wasm` and compressed with `gzip -9`:

| Build | Raw bytes | Gzip bytes | Gzip against standard |
| --- | ---: | ---: | ---: |
| Standard, with the tilted camera | 4,952,014 | 1,875,804 | |
| With `cpu-extrusion` | 5,282,079 | 2,008,333 | +7.1% |
| With `gpu-prototype`, which includes `cpu-extrusion` | 6,180,172 | 2,362,102 | +25.9% |

Buildings add less than 10%. They stay behind `cpu-extrusion` for now because they would change the picture and the drawing time of existing styles with a building layer. Measure that before moving them.

## Verification and limits

The [standard Wasm check](../../scripts/check-standard-wasm.mjs) inspects the binary copied by `pnpm build:wasm`. It rejects WebGPU frame exports. The [benchmark workflow](../../.github/workflows/bench.yml) also runs it against the base of a pull request and fails if the gzipped module grows by more than 10%. On 2027-01-02 the build at `684be683` measured 5,177,111 bytes raw and 1,985,948 bytes compressed at level 9.

The [camera tests](../../crates/core/src/screen.rs) check projection, the return to flat tiles and picking. The [WebGPU tests](../../crates/core/src/gpu/tests.rs) check that tilted buildings, terrain and circles keep the picking data of the frame that was drawn.

A 1024 × 1024 Berlin view at 60 degrees with shadows and four local vector tiles used 54.0 MiB of Wasm linear memory in a CPU building experiment. The flat control without buildings gave identical RGBA with the feature on and off. The result covers that fixture only. Dense styles, overlapping draws and host allocations still need separate checks against a 128 MiB limit.

The decision covers the shared camera and its size budget. Individual style changes still need render tests and timings at zero pitch and tilted views. Host API changes follow [ADR 0007](0007-host-bindings.md).

## Open questions

- The notes of A say that lines on the CPU keep their width in the distance, unlike on the GPU, and that the CPU picture has small faults in the transition of a globe. Which of these have to be fixed before pitch is public?
- Flat layers listed after buildings follow the order of the style in A, except on terrain. C paints them over the buildings. The render tests should decide.
- Labels show through buildings by default, as in GL JS, and A has an option to hide them. Should that option be public?
