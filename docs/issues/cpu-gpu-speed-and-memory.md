---
type: Issue
title: CPU and GPU speed and memory optimization roadmap
status: draft
---

# CPU and GPU speed and memory optimization roadmap

This issue records concrete speed and memory bottlenecks identified across the 2D CPU renderer and the integrated WebGPU prototype (`main` at `4c5530e2`, after #709, #719, #721, and #732), and tracks their resolution. It complements [Core cleanup and hotspots](core-cleanup-and-hotspots.md) and [2D and WebGPU sharing](webgpu-2d-sharing.md).

Both backends already optimize the inner rasterization loops (`raster.rs`, `x4.rs`, `fill/interior.rs`, `line/solid.rs`, `line/strip.rs`, `symbol/draw/sdf.rs`, and the retained tile `Shapes` path on WebGPU). The largest remaining costs are transient peak allocations (critical for 128 MB Wasm Workers), steady-state tile/bucket memory density, redundant CPU/GPU work on `fill-extrusion` and `heatmap`, and WebGPU render-pass/texture/buffer overhead.

## Tracked items

| ID | Backend | Focus | Location | Status |
| --- | --- | --- | --- | --- |
| A1 | CPU | Cut `fill-extrusion` transient peak memory (defer `shadow`, crop AO to `ao_pad` window, drop `height_buf` via `coverage & 0x10`) | [`crates/core/src/render/extrusion.rs`](../../crates/core/src/render/extrusion.rs) | Phase 1 done |
| A2 | CPU + GPU | Parse roof shapes once per feature with a common enum and keep backend-specific geometry | [`crates/core/src/render/extrusion.rs`](../../crates/core/src/render/extrusion.rs), [`crates/core/src/render/fill/extrusion.rs`](../../crates/core/src/render/fill/extrusion.rs) | Implemented |
| A3 | CPU | Remove full-res `16 B/px` `Vec<Rgba>` in `heatmap` and vectorize separable 1D Gaussian splat | [`crates/core/src/render/heatmap.rs`](../../crates/core/src/render/heatmap.rs), [`crates/core/src/layer_draw.rs`](../../crates/core/src/layer_draw.rs) | Planned |
| A4 | CPU | Compress `TessellatedLines::Vertex` (`40 B -> 16-20 B`), `FillBucket`, `CollisionBox` (`48 B -> 12 B`), `SymbolInstance`, `InstancePlacement`, and `GridIndex` | [`crates/core/src/render/line/tessellate.rs`](../../crates/core/src/render/line/tessellate.rs), [`crates/core/src/render/fill.rs`](../../crates/core/src/render/fill.rs), [`crates/core/src/symbol/layout/bucket.rs`](../../crates/core/src/symbol/layout/bucket.rs), [`crates/core/src/symbol/placement.rs`](../../crates/core/src/symbol/placement.rs) | Planned |
| A5 | CPU | Global byte-budget LRU eviction alongside `MAX_CACHED_TILES` | [`crates/core/src/source.rs`](../../crates/core/src/source.rs) | Planned |
| A6 | CPU | Add 4-wide SIMD paths for raster `ParentFade`, non-standard `hillshade` methods, and axis-aligned linear icons | [`crates/core/src/render/raster_layer.rs`](../../crates/core/src/render/raster_layer.rs), [`crates/core/src/render/dem.rs`](../../crates/core/src/render/dem.rs), [`crates/core/src/symbol/draw/icon.rs`](../../crates/core/src/symbol/draw/icon.rs) | Planned |
| A7 | CPU | Reuse `FrameSpace` buffers on `FadeBackground` and `PanBackground` frames | [`crates/core/src/draw_view.rs`](../../crates/core/src/draw_view.rs) | Done |
| G1 | GPU | Fix `POINT` shader rotation (`turned(p)`) to remove rotated circle fallback, and pool `vertex_buffer` capacity | [`examples/webgpu-prototype/src/executor.ts`](../../examples/webgpu-prototype/src/executor.ts), [`crates/core/src/render/circle/gpu.rs`](../../crates/core/src/render/circle/gpu.rs), [`crates/core/src/gpu.rs`](../../crates/core/src/gpu.rs) | Planned |
| G2 | GPU | Decouple `GroundEffects` (shadows and ground AO) from the cached `#ground` draped texture | [`examples/webgpu-prototype/src/executor.ts`](../../examples/webgpu-prototype/src/executor.ts), [`examples/webgpu-prototype/src/ground-effects.ts`](../../examples/webgpu-prototype/src/ground-effects.ts) | Planned |
| G3 | GPU | Merge consecutive `terrain` + `extrusion` 3D render passes, add opaque 1-pass fast path, backface culling, lazy `#stencil`, fix `#cover` buffer leak, and cache `Composites` bind groups | [`examples/webgpu-prototype/src/executor.ts`](../../examples/webgpu-prototype/src/executor.ts), [`examples/webgpu-prototype/src/composite.ts`](../../examples/webgpu-prototype/src/composite.ts) | Planned |
| G4 | GPU | Move GPU `fill-extrusion` to tile-retained indexed meshes with shader-side lighting, wall AO, and shadow projection | [`crates/core/src/render/fill/extrusion.rs`](../../crates/core/src/render/fill/extrusion.rs), [`crates/core/src/render/fill/extrusion/lighting.rs`](../../crates/core/src/render/fill/extrusion/lighting.rs) | Partial. [Tile meshes and style reuse](../measurements/building-styles.md) are in place. Shader lighting remains open. |
| G5 | GPU | Replace manual 4-tap `textureLoad` and 1D storage texel fetches with hardware 2D textures and samplers | [`examples/webgpu-prototype/src/pictures.ts`](../../examples/webgpu-prototype/src/pictures.ts), [`examples/webgpu-prototype/src/repeats.ts`](../../examples/webgpu-prototype/src/repeats.ts), [`crates/core/src/render/raster_layer/gpu.rs`](../../crates/core/src/render/raster_layer/gpu.rs) | Planned |
| G6 | GPU | Drop `+1024` padding on static vector tiles, omit zero `class{k}` buffers, pack `Color` shades as `u32` RGBA8, and use `u16` indices when `vertex_count <= 65535` | [`crates/core/src/render/gpu.rs`](../../crates/core/src/render/gpu.rs), [`crates/core/src/gpu.rs`](../../crates/core/src/gpu.rs) | Planned |
| G7 | GPU | Skip software 1px fill `OUTLINE` pass under 4x MSAA when `fill-outline-color` is unset and compact edge lists in 1x mode | [`examples/webgpu-prototype/src/executor.ts`](../../examples/webgpu-prototype/src/executor.ts), [`crates/core/src/render/fill/gpu.rs`](../../crates/core/src/render/fill/gpu.rs) | Planned |
| G8 | GPU | Avoid Wasm-to-JS frame payload copies, coalesce `Shades::Slots` writes, add VRAM-bounded GPU LRU cache, and invoke CPU `evict` in `gpu_frame_at_pitch` | [`crates/core/src/gpu.rs`](../../crates/core/src/gpu.rs), [`examples/webgpu-prototype/src/core.ts`](../../examples/webgpu-prototype/src/core.ts), [`examples/webgpu-prototype/src/executor.ts`](../../examples/webgpu-prototype/src/executor.ts) | Planned |

## Key measurements and memory math

- **CPU `fill-extrusion` transient peak (A1):** With `N = bw * bh` (shadow-padded up to 256 px on sunward sides) and `V = (cw + 2) * (ch + 2)`, Stage 3 on `across`-axis sun previously held `height_buf`, `ao_buf`, pre-allocated `shadow`, `transposed_h`, `transposed_sh`, and optional `columns` simultaneously (`20*N + 6*V` flat grounded, up to `24*N + 18*V` pitched elevated; 131–203 MB on a 2048x2048 padded viewport). Deferring `shadow` until `transposed_h` is dropped saves `4*N`, sizing AO to `ao_win` and cropping `ao_buf` to `window` shrinks AO memory and CPU time on shadow-heavy pads, and reading center coverage from `coverage & 0x10` allows dropping `height_buf` before Stage 4.
- **CPU `heatmap` retention (A3):** `draw_heatmap` allocates a full-res `Vec<[f32; 4]>` (`16 B/px`, 16 MB at 1024x1024, 64 MB at 2048x2048) even though `density` is quarter-res (`0.25 B/px`, 64x smaller) and `reapply` is only needed when an opaque layer sits above the heatmap.
- **CPU bucket and symbol layout (A4):** `TessellatedLines::Vertex` is 40 B (`[f64; 2]` + always-present gradient fields), `CollisionBox` is 48 B (`6 x f64` for `i16`-quantized values), `SymbolInstance` is 336–424 B, and tile-mode `GridIndex` allocates 42,436 `Vec<u32>` headers.
- **GPU `fill-extrusion` & 3D passes (G2, G3, G4):** Baking shadows and lighting on CPU produces 6.2 MB of unindexed data (3.85 MB shadows alone) per 1,024 buildings and 44–50 ms rebuilds on pan/zoom/sun/AO edits. Splitting 4x MSAA `terrain` and `extrusion` passes incurs 64 MiB/frame of tile-memory store/load traffic at 1024x1024 (512 MiB/frame at 4K). Including `effects` in `#ground` repaints all 2D ground layers on every shadow/AO/building edit.
- **GPU vector/paint buffers (G1, G6, G7):** Missing `turned(p)` in `POINT` triggers a 342 KB/frame CPU fallback on rotated maps; static MVT tiles reserve `+1024` empty vertices/indices per tile-layer (8–14 MiB wasted across full styles); constant/direct channels upload zero-filled `class{k}` buffers; fill `OUTLINE` expands `6 x total_vertices` and triples GPU fill time (0.75 ms to 2.4 ms on 100k polygons).

## Next checks

1. Land A1 (Phase 1) and A7 first as 100% bit-exact CPU memory reductions and verify with `cargo test --release --locked -p ml2drender` and Wasm diff checks.
2. Land G1, G2, and G3 on the WebGPU prototype and verify with `cargo test --features gpu-prototype` and WebGPU visual/benchmark tests.
3. Follow with A3 (`heatmap`), A4/A5 (bucket/symbol compaction and global byte-budget eviction), G6 (GPU buffer compaction), and the remaining work on G4 (shader lighting and shadows).
