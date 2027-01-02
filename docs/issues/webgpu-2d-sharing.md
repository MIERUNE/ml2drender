---
type: Issue
title: Sharing logic between the 2D CPU renderer and the WebGPU prototype
status: deprecated
---

# Sharing logic between the 2D CPU renderer and the WebGPU prototype

This issue is closed. Shared style evaluation, building roof/lighting helpers, line/raster/circle/symbol preparation and layer dispatch landed through [#913](https://github.com/MIERUNE/ml2drender/pull/913), [#914](https://github.com/MIERUNE/ml2drender/pull/914) and [#915](https://github.com/MIERUNE/ml2drender/pull/915). Remaining differences between Rust rasterizers and WGSL shaders are structural and guarded by CPU-vs-WebGPU parity tests; future backend boundaries are tracked in [Rendering backends](rendering-backends.md).

The CPU renderer and the WebGPU prototype share style evaluation, geometry buckets and label placement. This issue tracks the remaining differences and complements [Rendering backends](rendering-backends.md).

## What is already shared or intentionally separate

Keeping GPU buffer diffing and shaders out of the 2D hot paths is deliberate. The following pieces do not need unification:

- **Core geometry and label buckets.** `FillBucket`, `LineBucket` (tessellation, offset distances, dash atlas generation, `strip::Stroke`), and `SymbolBucket` (`place_symbols`, `collect_pass_items`, `PassPaint`, `PassStyle`, `paint_for`) are reused directly by both backends.
- **Raster and elevation.** The CPU and GPU paths share `RasterParams`, `HillshadeParams` and `ColorRamp`. The [hillshade](../../crates/core/src/render/dem/hillshade.rs) and [color relief](../../crates/core/src/render/dem/color_relief.rs) modules share [DEM tiles](../../crates/core/src/render/dem.rs) and their backfilled borders. Each layer builds its own shader inputs for the shared [textured triangles](../../crates/core/src/render/gpu/picture.rs).
- **Circles and heatmaps.** Both use [PointBucket](../../crates/core/src/render/point_bucket.rs) with their own shader and sort settings. Heatmaps also share `color_ramp` across backends.
- **GPU-specific incremental upload machinery.** `render/gpu.rs` (`trait Shapes`, revision diffing, columnar/palette `Painter`) exists to retain buffers across camera moves and avoid re-uploading unchanged vertices, which has no counterpart in the CPU rasterizer.

## Duplications to track

| Area | Severity | CPU path | WebGPU path | Risk |
| --- | --- | --- | --- | --- |
| `fill-extrusion` roofs, lighting, and properties | High | [`render/extrusion.rs`](../../crates/core/src/render/extrusion.rs) | `render/fill/extrusion.rs`, `lighting.rs`, `roof.rs` | Roof profiles and shading can differ between orthographic CPU and pitched GPU views. |
| Frame layer dispatch and hit wiring | Medium | [`layer_draw.rs`](../../crates/core/src/layer_draw.rs) | `gpu.rs` (`build_gpu_frame`) | New layer types, compositing rules, or query hooks can be added to one loop and missed in the other. |
| Fragment/vertex shading math in WGSL | Structural | `render/line/`, `render/raster_layer/`, `render/dem/`, `symbol/draw/sdf.rs` | `packages/ml2drender/src/webgpu/executor.ts`, `pictures.ts` | Unavoidable across Rust and WGSL; needs parity tests rather than shared source. |

### 1. `fill-extrusion` roofs, lighting, and property evaluation

Both renderers use cached `FillBucket` footprints and parse roof names with [`RoofShape`](../../crates/core/src/render/fill/buildings.rs). [Roof geometry](../../crates/core/src/render/roof.rs) splits footprint triangles at creases and finds the matching intersections along the walls. The CPU processes corners in screen order. WebGPU starts with the closing edge so that its triangle fans retain their diagonals.

Both renderers model the changes of pitch on gambrel, half-hipped and mansard roofs. They use `RoofShape::default_rise` when the style omits the roof height. Each renderer still computes the creases and heights in its own coordinate system.

Both renderers evaluate `fill-extrusion-opacity` per feature and use the strongest overlapping shadow within a layer. On the CPU, a zero-opacity building contributes no depth, hits, ground AO or shadow. A layer with uniform opacity scales the light once. For mixed opacities the CPU tracks how much light each caster blocks, so a short, dark building can cast a stronger shadow near its base while a taller, translucent one casts a lighter shadow farther away. For grounded flat roofs with two opacities, the SIMD tile path keeps a second height buffer for the more opaque group.

[Lighting](../../crates/core/src/render/light.rs) converts azimuth and polar angle to a light vector and evaluates the wall and ground occlusion settings in metres. CPU shadow sweeps limit the polar angle to 88 degrees. WebGPU uses the full angle and disables shadows at or below the horizon. Each backend retains its projection, shading and cache policy. A CPU frame needs projected heights and normals, while WebGPU can keep wall instances across pans. Sharing the geometry calculations requires no second runtime cache.

### 2. Frame-level layer dispatch and feature-index wiring

[LayerInput](../../crates/core/src/layer_draw.rs) selects the input for a visible layer in CPU drawing, WebGPU preparation and retained feature queries. Feature layers share source lookup, including heatmaps and extrusions. Both backends read the same maximum source zoom for lines. Symbol layers share a placement group but register their own hits through [index_symbols](../../crates/core/src/render_passes.rs). The static capabilities in [layer_traits.rs](../../crates/core/src/layer_traits.rs) guide scheduling and draping.

Visibility, compositing and the lifetime of deferred geometry queries still depend on the frame. The CPU can repaint a clipped region or release a bucket after its last use. WebGPU retains meshes across frames and reports unsupported layers to the host.

The `fill`, `line` and `circle` modules each expose `draw` for CPU rendering, `query` for deferred picking, and `gpu::prepare` for WebGPU. Each layer defines its GPU paint channels, paint bounds and hit tests. The frame passes order layers, select tiles and composite the results. The feature index stores polygon edges and line paths in shared buffers.

`RasterLayer` keeps the same cover indices for CPU masks and GPU pixel ownership. Both backends pair each drawable quad with the fade for its data tile. Direct projected rendering uses the same textures and looks up fades as pixels cross tile boundaries.

### 3. Paint thresholds, dash scaling, circle disk parameters, and scene light

- [`MIN_OPACITY`](../../crates/core/src/render/mod.rs) sets the same cutoff for fills and lines in both backends.
- `Mask::draw_clip` intersects the frame with each fill or line tile and reports whether coverage still needs a mask. Scene capture keeps the full clip for fills.
- [`LineLookup`](../../crates/core/src/render/line.rs) checks cached edits and known-empty tiles for CPU strokes, deferred queries and GPU meshes. The CPU can still skip transparent strokes before building a bucket. WebGPU tessellates cached raw lines on demand. `STROKE_KEYS` fixes the order of width, gap, offset and blur across the CPU paint scan, clip padding and GPU channels.
- [Line style](../../crates/core/src/render/line/style.rs) computes dash and pattern scale from the integer camera zoom and canonical tile zoom. For a shared dash array, only a feature-independent cap can make the dashes round. Both renderers use `dash_is_round` for shared and per-feature arrays.
- [`CircleDisk`](../../crates/core/src/render/circle/paint.rs) computes the screen radius, blur and optional stroke edge. The scalar and SIMD paths use that edge directly. Both WebGPU paths encode a missing edge as `-1` for the shader. [`render/circle.rs`](../../crates/core/src/render/circle.rs) keeps cross-tile ordering consistent between drawing and deferred picking.
- [`SceneLight`](../../crates/core/src/render/light.rs) evaluates building lighting and preserves the distinction between unset and zero ambient intensity. The [globe atmosphere](../../crates/core/src/render/atmosphere.rs) uses the same position parser and defaults while evaluating its own transitions. The CPU shades buildings in screen space and WebGPU shades them in north-up map space.

### 4. Symbol pass traversal

[`Item`](../../crates/core/src/symbol/draw.rs) groups adjacent labels by bucket and sort key for the halo and fill passes. CPU drawing, WebGPU instance generation and dirty rectangle collection use the same shader size, glyph positions and stretchable icon patches. The CPU uses the same projected corners for rasterization and dirty bounds on a flat map.

[WebGPU](../../crates/core/src/symbol/draw/gpu.rs) keeps tile-relative buffers when labels stay in tile order. When tiles interleave, it stores the pass flags on each instance. A separate fill pass duplicates only the instances of that group. The CPU still rasterizes each pass directly.

### 5. WGSL shaders vs CPU rasterizers

`packages/ml2drender/src/webgpu/executor.ts` and `pictures.ts` re-implement CPU shading formulas in WGSL: 1 px outline pixel selection (`line_solid`), line gap/blur/dash coverage, circle smoothstep, SDF halo/gamma, all five hillshade methods, color-relief stop binary search, raster brightness/contrast/saturation/hue-rotate, and heatmap kernels. Because Rust and WGSL cannot share source directly, treat these as guarded by automated CPU-vs-GPU image and picking parity tests rather than attempting shader code generation.

## Browser coverage

The [Chrome tests](../../examples/webgpu-prototype/tests/drag.test.ts) compare each WebGPU frame and its ordered hits with a fresh CPU render. For the following [paint edits](../../examples/webgpu-prototype/tests/harness.ts), they also compare consecutive WebGPU images at the same camera. This catches an edit that both renderers ignore.

- Hillshade switches among all five methods and changes the light anchor and altitudes on a rotated map.
- Color relief switches from four stops to two stops that coincide at DEM precision, then to five unevenly spaced stops with a translucent color.
- Raster edits cover hue, saturation, contrast, both brightness limits and resampling at fractional zoom.
- Heatmap edits vary intensity, feature weights, radii, opacity and the density ramp.
- Label edits change halo width and blur. The tests exercise SDF smoothing at different text sizes, bearings and pixel ratios.

The browser suite needs Chrome with WebGPU. From the repository root, `pnpm --filter demo-webgpu-prototype build:wasm` builds the module and `pnpm --filter demo-webgpu-prototype test` runs the suite.
