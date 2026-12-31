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
| `fill-extrusion` roofs, lighting, and properties | High | [`render/extrusion.rs`](../../crates/core/src/render/extrusion.rs) | `render/fill/extrusion.rs`, `lighting.rs`, `roof.rs` | Roof shapes, light parsing, and paint defaults diverge between orthographic CPU and pitched GPU views. |
| Frame layer dispatch and hit wiring | Medium | [`layer_draw.rs`](../../crates/core/src/layer_draw.rs) | `gpu.rs` (`build_gpu_frame`) | New layer types, compositing rules, or query hooks can be added to one loop and missed in the other. |
| Paint thresholds, dash keys, and circle disk params | Medium | [`render/fill/paint.rs`](../../crates/core/src/render/fill/paint.rs), [`render/line/style.rs`](../../crates/core/src/render/line/style.rs), [`render/circle.rs`](../../crates/core/src/render/circle.rs) | `render/gpu.rs`, `render/line/gpu.rs`, `render/circle/gpu.rs` | Subtle visual mismatches on opacity cutoffs, integer-zoom dash keys, dash scaling, or circle stroke edges. |
| Symbol pass iteration and quad walk | Low–Medium | [`symbol/draw.rs`](../../crates/core/src/symbol/draw.rs) | `symbol/draw/gpu.rs` | Drift in icon/text pass skipping, bucket chunking, `shader_size`, or SDF edge gamma. |
| Fragment/vertex shading math in WGSL | Structural | `render/line/`, `render/raster/`, `render/dem.rs`, `symbol/draw/sdf.rs` | `examples/webgpu-prototype/src/executor.ts`, `pictures.ts` | Unavoidable across Rust and WGSL; needs parity tests rather than shared source. |

### 1. `fill-extrusion` roofs, lighting, and property evaluation

Both backends currently parse `fill-extrusion-*` properties, evaluate `light` (position, anchor, color, intensity, ambient, shadow intensity), and implement all eight roof shapes (`flat`, `skillion`, `gabled`, `saltbox`, `round`, `hipped`, `pyramidal`, `dome`) independently. The CPU path now collects footprints, heights, bases, colors, and roof metadata in the visitor of [`render/fill/buildings.rs`](../../crates/core/src/render/fill/buildings.rs) over cached `FillBucket`s, so it does not triangulate footprints on every draw. The WebGPU path still has its own loop.

Before adding further extrusion features (such as patterns, more roof styles, or light fixes like radius scaling), both backends should share:

- Building extraction from `FillBucket` (footprints, heights, bases, unlit wall/roof colors, and roof metadata).
- `RoofShape` parsing and oriented roof frame / height-profile rules, keeping only rasterization vs mesh triangulation backend-specific.
- `light` property parsing and direction/intensity normalization, so CPU orthographic shading and GPU 3D lighting interpret the style spec identically.

### 2. Frame-level layer dispatch and feature-index wiring

Now that the WebGPU prototype covers `background`, `fill`, `line`, `circle`, `fill-extrusion`, `symbol`, `raster`, `hillshade`, `color-relief`, and `heatmap`, `gpu.rs::build_gpu_frame` mirrors much of [`layer_draw.rs`](../../crates/core/src/layer_draw.rs): visibility checks, `place_symbols`, `frame.get` plus `with_tiles`, and `FeatureIndex` registration (`index_symbols` / `defer_hits`). Static per-layer capabilities now come from one table, [`layer_traits.rs`](../../crates/core/src/layer_traits.rs), which `gpu.rs` does not read yet. Extending its use and sharing source/visibility preparation reduces the chance of silent omissions when a layer type or compositing option changes.

### 3. Paint thresholds, dash scaling, and circle disk parameters

`render/gpu.rs` and `render/line/gpu.rs` repeat small but sensitive style rules from [`render/fill/paint.rs`](../../crates/core/src/render/fill/paint.rs) and [`render/line/style.rs`](../../crates/core/src/render/line/style.rs): the `MIN_OPACITY = 0.01` cutoff, `line-dasharray` evaluation at `zoom.floor()` with the `line-cap == "round"` key condition, and the dash scale formula (`512. * 2f64.powf(zoom - z) / EXTENT`). Similarly, `render/circle/gpu.rs::disk` duplicates the screen radius, blur, and inner stroke-edge formula already computed in [`render/circle.rs`](../../crates/core/src/render/circle.rs) (`draw_circle` and `gpu_circles`). Extracting these as small pure helper functions carries no runtime overhead and removes an easy source of pixel diffs.

### 4. Symbol pass traversal

`symbol/draw/gpu.rs` already reuses `collect_pass_items`, `PassPaint`, `PassStyle`, and `paint_for`, which avoids duplicating placement and text shaping. It still repeats the `[false, true]` icon/text pass loop, `pass_shows`, bucket-group chunking, `size_data.shader_size`, `gamma` (`edge_gamma` / `0.105`), and the `bucket.quads(sym)` walk from [`symbol/draw.rs`](../../crates/core/src/symbol/draw.rs). A small shared iterator or pass helper can keep those rules aligned without forcing the CPU path to allocate or give up its SIMD fast path.

### 5. WGSL shaders vs CPU rasterizers

`examples/webgpu-prototype/src/executor.ts` and `pictures.ts` re-implement CPU shading formulas in WGSL: 1 px outline pixel selection (`line_solid`), line gap/blur/dash coverage, circle smoothstep, SDF halo/gamma, all five hillshade methods, color-relief stop binary search, raster brightness/contrast/saturation/hue-rotate, and heatmap kernels. Because Rust and WGSL cannot share source directly, treat these as guarded by automated CPU-vs-GPU image and picking parity tests rather than attempting shader code generation.

## Next checks

1. After #721 lands (or on top of it), unify `fill-extrusion` building extraction, `RoofShape` definitions, and `light` parsing between [`render/extrusion.rs`](../../crates/core/src/render/extrusion.rs) and `render/fill/extrusion.rs`, starting from [`render/fill/buildings.rs`](../../crates/core/src/render/fill/buildings.rs), and verify both CPU render tests and WebGPU building/shadow tests match.
2. Extract shared pure helpers for `MIN_OPACITY`, dash key/scale evaluation, and circle disk parameters so [`render/fill/paint.rs`](../../crates/core/src/render/fill/paint.rs), [`render/line/style.rs`](../../crates/core/src/render/line/style.rs), [`render/circle.rs`](../../crates/core/src/render/circle.rs), and their `gpu` counterparts call one definition.
3. Read the layer-capability table in [`layer_traits.rs`](../../crates/core/src/layer_traits.rs) from [`layer_draw.rs`](../../crates/core/src/layer_draw.rs) and `gpu.rs` too.
4. Confirm CPU-vs-GPU parity tests cover the newly added WGSL paths in `pictures.ts` (all five hillshade methods, color-relief stops, raster color adjustments, and heatmap kernels) as well as rotated views and symbol gamma.
