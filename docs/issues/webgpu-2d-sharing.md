---
type: Issue
title: Sharing logic between the 2D CPU renderer and the WebGPU prototype
status: draft
---

# Sharing logic between the 2D CPU renderer and the WebGPU prototype

This issue tracks where the 2D CPU renderer on `main` (`5c359eaf`, including orthographic `fill-extrusion` from #709) and the integrated WebGPU prototype (`feat/webgpu-rendering-prototype`, `d11ad10d`, #721) duplicate rendering logic, and where staying separate is intentional. It complements the broader backend boundary discussion in [Rendering backends](rendering-backends.md).

Overall, the prototype already shares the heaviest geometry and layout work with the CPU renderer rather than forking the core pipeline. One major duplication emerged once both backends added `fill-extrusion` independently, alongside several medium-sized areas that will drift as more style properties land.

## What is already shared or intentionally separate

Keeping GPU buffer diffing and shaders out of the 2D hot paths is deliberate. The following pieces do not need unification:

- **Core geometry and label buckets.** `FillBucket`, `LineBucket` (tessellation, offset distances, dash atlas generation, `strip::Stroke`), and `SymbolBucket` (`place_symbols`, `collect_pass_items`, `PassPaint`, `PassStyle`, `paint_for`) are reused directly by both backends.
- **Raster, elevation, and heatmap parameter builders.** The WebGPU adapters (`render/raster_layer/gpu.rs`, `render/dem/gpu.rs`, `render/heatmap/gpu.rs`) build directly on the existing `RasterParams`, `HillshadeParams`, `ColorRamp`, and `color_ramp` types, and `heatmap/gpu.rs` shares `CircleBucket` with `circle/gpu.rs`.
- **GPU-specific incremental upload machinery.** `render/gpu.rs` (`trait Shapes`, revision diffing, columnar/palette `Painter`) exists to retain buffers across camera moves and avoid re-uploading unchanged vertices, which has no counterpart in the CPU rasterizer.

## Duplications to track

| Area | Severity | CPU path (`main`) | WebGPU path (#721 `d11ad10d`) | Risk |
| --- | --- | --- | --- | --- |
| `fill-extrusion` roofs, lighting, and properties | High | [`render/extrusion.rs`](../../crates/core/src/render/extrusion.rs) | `render/fill/extrusion.rs`, `lighting.rs`, `roof.rs` | Roof properties, geometry and surface lighting are shared. Shadow receivers, edge filtering and occlusion sampling still differ. |
| Frame layer dispatch and hit wiring | Medium | [`layer_draw.rs`](../../crates/core/src/layer_draw.rs) | `gpu.rs` (`build_gpu_frame`) | New layer types, compositing rules, or query hooks can be added to one loop and missed in the other. |
| Paint thresholds, dash keys, and circle disk params | Medium | [`render/fill/paint.rs`](../../crates/core/src/render/fill/paint.rs), [`render/line/style.rs`](../../crates/core/src/render/line/style.rs), [`render/circle.rs`](../../crates/core/src/render/circle.rs) | `render/gpu.rs`, `render/line/gpu.rs`, `render/circle/gpu.rs` | Subtle visual mismatches on opacity cutoffs, integer-zoom dash keys, dash scaling, or circle stroke edges. |
| Symbol pass iteration and quad walk | Low–Medium | [`symbol/draw.rs`](../../crates/core/src/symbol/draw.rs) | `symbol/draw/gpu.rs` | Drift in icon/text pass skipping, bucket chunking, `shader_size`, or SDF edge gamma. |
| Fragment/vertex shading math in WGSL | Structural | `render/line/`, `render/raster/`, `render/dem.rs`, `symbol/draw/sdf.rs` | `examples/webgpu-prototype/src/executor.ts`, `pictures.ts` | Unavoidable across Rust and WGSL; needs parity tests rather than shared source. |

### 1. `fill-extrusion` roofs, lighting, and property evaluation

Both renderers use [`BuildingProperties`](../../crates/core/src/render/fill/buildings.rs) to evaluate height, base, opacity, wall and roof colors, and roof geometry. Roof shape and direction use the overscaled tile zoom. Roof height is a paint property. [`render/roof.rs`](../../crates/core/src/render/roof.rs) defines the surface for all eleven roof shapes. By default the first longest wall sets the ridge, with a relative tolerance of 1e-6 on squared lengths. The downhill axis is the wall vector rotated clockwise by 90° in map coordinates with y down. The default rise is one quarter of the shorter span of the oriented footprint box, capped at the building height above its base. Explicit zero rise gives a flat roof.

Both paths use the same height, gradient and cuts for roof facets and wall tops. Rectangular and elliptical domes have smooth analytic profiles. On irregular footprints, pyramids and domes follow the outer edges from the area centroid when it can see every edge. Otherwise the oriented box provides the profile. Courtyard walls meet the same radial facets as the roof. The CPU also samples these heights in the shadow grid.

The [mesh comparison test](../../crates/core/src/render/fill/extrusion/roof.rs) compares heights and normals at corresponding points in tile coordinates and rotated screen pixels. It holds the metre scale constant across the two coordinate systems. Actual views can use different latitude references for that scale. Curved surfaces still get per-pixel lighting on the CPU and interpolated vertex lighting on WebGPU. The [CPU measurements](../measurements/cpu-pitch.md) cover ground sampling, shadow coverage and pitched roofs.

[Surface lighting](../../crates/core/src/render/lighting.rs) uses the same material offset, luminance-dependent peak, wall gradient and ambient occlusion weights for the CPU and WebGPU. The GPU keeps shadow and ambient occlusion in separate mask channels, then applies the same RGB shares as the CPU shadow field. GPU shadows only reach the ground. CPU shadows also reach other buildings. GPU contact bands measure distance from wall segments while CPU distances start at covered pixel centers. The [Chrome tests](../../examples/webgpu-prototype/tests/drag.test.ts) compare sampled colors for the same scene, including overlapping effects and colored ambient light.

Both renderers skip fully transparent features before building surfaces, depth or ground effects. The CPU uses the opacity of the visible surface and scales ground AO by the opacity of the emitter. For camera views with mixed opacities, the CPU stores opacity in the existing color buffer, rounded to 8 bits with zero reserved for uncovered pixels. Uniform layers retain full float precision. The Chrome tests compare roofs with different opacities in one layer and keep the feature ID expression active during lighting edits.

Both paths scale each shadow by the opacity of its caster. Within one extrusion layer overlapping shadows use the largest loss of direct light. The Chrome comparison samples a long, light shadow crossed by a shorter, darker shadow. It raises the second building to leave a gap, then hides it. The CPU also weights shadows reaching roofs and walls.

With uniform opacity the CPU scales the ordinary height sweep once. For two opacities on grounded buildings, SIMD tiles can track the highest caster and the highest caster with the stronger opacity in one sweep. They combine the two weights before interpolating adjacent rays. Other mixed tiles retain the height intervals and opacity of each caster. Camera views keep links to earlier casters along each light ray in the cached strips. Mixed views therefore use more memory where buildings overlap. The renderer does not allocate a full image for each distinct opacity.

A typical map runs one backend. Keep projected geometry, culling and invalidation local to that backend. For example, the CPU needs heights and normals for orthographic shading while WebGPU can retain wall instances across pans. Measure each path separately. The comparison demo is useful for checking style interpretation, but does not justify a second runtime cache.

### 2. Frame-level layer dispatch and feature-index wiring

Now that the WebGPU prototype covers `background`, `fill`, `line`, `circle`, `fill-extrusion`, `symbol`, `raster`, `hillshade`, `color-relief`, and `heatmap`, `gpu.rs::build_gpu_frame` mirrors much of [`layer_draw.rs`](../../crates/core/src/layer_draw.rs): visibility checks, `place_symbols`, `frame.get` plus `with_tiles`, and `FeatureIndex` registration (`index_symbols` / `defer_hits`). Static per-layer capabilities now come from one table, [`layer_traits.rs`](../../crates/core/src/layer_traits.rs), which both [`layer_draw.rs`](../../crates/core/src/layer_draw.rs) and `gpu.rs` now read for draping and capability checks.

### 3. Paint thresholds, dash scaling, circle disk parameters, and scene light

The previously duplicated style helpers are now unified in single definitions shared by both CPU and WebGPU paths:

- `MIN_OPACITY` (`0.01`) in [`render/mod.rs`](../../crates/core/src/render/mod.rs), shared by [`render/fill/paint.rs`](../../crates/core/src/render/fill/paint.rs), [`render/line/style.rs`](../../crates/core/src/render/line/style.rs), and `render/gpu.rs`.
- `dash_along_scale`, `eval_dasharray`, and `dash_is_round` in [`render/line/style.rs`](../../crates/core/src/render/line/style.rs), shared by [`render/line/strip.rs`](../../crates/core/src/render/line/strip.rs) and `render/line/gpu.rs`.
- `MIN_STROKE_WIDTH` and `CircleDisk` in [`render/circle.rs`](../../crates/core/src/render/circle.rs), shared by `draw_circle`, `gpu_circles`, and `render/circle/gpu.rs::disk`.
- `SceneLight` in [`render/fill/buildings.rs`](../../crates/core/src/render/fill/buildings.rs), shared by [`render/extrusion.rs`](../../crates/core/src/render/extrusion.rs) and `render/fill/extrusion/lighting.rs` (including anchor rotation parity tests).

### 4. Symbol pass traversal

`symbol/draw/gpu.rs` already reuses `collect_pass_items`, `PassPaint`, `PassStyle`, `paint_for`, and now also shares `ICON_EDGE_GAMMA`, `sdf_gamma_base`, and `symbol_font_scale` from [`symbol/draw.rs`](../../crates/core/src/symbol/draw.rs). It still keeps its own GPU-specific `[false, true]` pass grouping and `bucket.quads(sym)` instance emission loop so the CPU path retains its zero-allocation SIMD fast path.

### 5. WGSL shaders vs CPU rasterizers

`examples/webgpu-prototype/src/executor.ts` and `pictures.ts` re-implement CPU shading formulas in WGSL: 1 px outline pixel selection (`line_solid`), line gap/blur/dash coverage, circle smoothstep, SDF halo/gamma, all five hillshade methods, color-relief stop binary search, raster brightness/contrast/saturation/hue-rotate, and heatmap kernels. Because Rust and WGSL cannot share source directly, treat these as guarded by automated CPU-vs-GPU image and picking parity tests rather than attempting shader code generation.

## Next checks

1. Confirm CPU-vs-GPU parity tests cover the newly added WGSL paths in `pictures.ts` (all five hillshade methods, color-relief stops, raster color adjustments, and heatmap kernels) as well as rotated views and symbol gamma.
