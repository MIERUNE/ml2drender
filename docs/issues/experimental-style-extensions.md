---
type: Issue
title: Experimental style-spec and extension gaps
status: draft
---

# Experimental style-spec and extension gaps

## Open question

Which experimental and discussed MapLibre Style Spec capabilities remain unimplemented in ml2drender, and which ones should be prioritized in core versus deferred to optional modules?

This record tracks capability gaps outside the current baseline so future work can be sequenced against [ADR 0001](../decisions/0001-pure-rust-sans-io-core.md), [ADR 0002](../decisions/0002-gl-js-compatible-rendering.md), [ADR 0003](../decisions/0003-style-evaluation-boundary.md) and the standard Wasm size and 2D speed budgets.

## Already supported or tracked separately

Checked at `eb9a4f5a9`, several newer style-spec capabilities are already implemented in [`crates/core/src/style/mod.rs`](../../crates/core/src/style/mod.rs) and the rendering paths:

- Per-layer `*-layer-blend` and `*-layer-opacity`.
- `fill-rounded-corner-distance`, `fill-extrusion-rounded-corner-distance` and `fill-extrusion-roof-shape`.
- `light.shadow-intensity`, `sky` / `fog`, `roll` and `pitch` up to 85°.
- `font-faces` behind the optional `font-faces` Cargo feature.

Four adjacent topics already have dedicated design issues and are cross-linked rather than duplicated here:

- **Adjacent layer grouping and shared compositing** — [Layer grouping](layer-grouping.md) (Style Spec #1651).
- **Custom layer trial and optional Wasm module loading** — [Optional Wasm modules](wasm-modules.md).
- **Untiled vector sources, non-quadtree grids and raster windows** — [Source abstraction](source-abstraction.md).
- **Software perspective pass for terrain, globe buildings and prototype `heightMode` elevated lines** — [Software perspective](software-perspective.md).

## Unimplemented capabilities

| Area | Gap in ml2drender | Current baseline / evidence |
| --- | --- | --- |
| Native MLT decoding (v1 and experimental v2) | No pure-Rust MLT decoder in `crates/core`. Experimental v2 proposals (per-vertex Z/M values, nested properties, embedded 3D meshes) also lack source-layer representation. | [`scripts/prepare-mlt.mjs`](../../scripts/prepare-mlt.mjs) pre-converts MLT fixtures to MVT before CLI tests; [`exclusions.json`](../../crates/cli/tests/exclusions.json) skips `source_encodings.mlt` when no host conversion runs. |
| Geometry clipping and masking layers | No data-only clip geometry layer that masks target layers inside or outside arbitrary polygons (`clip-layers` / include-exclude masking). | Masking exists only for tile borders and viewports, not user-defined clip layers across arbitrary style layers. |
| Named shared offscreen targets and post-process layers | No named offscreen render targets that downstream layers can sample for spatial filters (blur, edge effects, color adjustments, procedural gradients/noise). | Explicitly deferred in [Layer grouping](layer-grouping.md#alternative-shared-render-targets) because general target DAGs require dependency tracking, cycle rejection and wider dirty-region bounds. |
| Extension hooks beyond custom layers | No public host hook for registering custom sources or custom expression functions alongside custom layers. | [`CompiledStyle::compile`](../../crates/core/src/compiled_style.rs) has a narrow namespaced extension precedent (`ml2drender:source-filters`); [Optional Wasm modules](wasm-modules.md#could-an-application-supply-a-custom-layer) scopes only a wind-barbs custom layer trial. |
| 3D elevation and Z-aware style expressions | `symbol-height-offset` is unimplemented. Discussed `["elevation"]` expressions (e.g. height-driven gradients on extrusions) and standardized elevated-line syntax are not wired. | `symbol-height-offset` is excluded in [`exclusions.json`](../../crates/cli/tests/exclusions.json); elevated lines currently exist only as a prototype GeoJSON `heightMode` in [Software perspective](software-perspective.md). |
| 3D model layers (`model` / glTF-GLB) | No layer type for placing and rendering 3D glTF/GLB models on the map. | [Optional Wasm modules](wasm-modules.md#could-svg-and-gltf-be-optional-output-backends) only considers optional glTF *export*, not model rendering. |
| Particle/weather overlays and remaining source gaps | No procedural particle/weather layers (rain, snow, flow fields). `video` supports only a static local VP8 keyframe in tests, `canvas` is browser-only, and `terrain` is not yet unified across standard CPU and session paths. | [`exclusions.json`](../../crates/cli/tests/exclusions.json) lists `video`, `canvas` and non-static `terrain` exclusions. |

## Prioritization against core constraints

Every candidate is evaluated against the same rules: pure Rust with no C dependencies, Sans-IO core, CPU/WebGPU output parity, default Wasm under 2.5 MB gzip (splitting to a Cargo feature or optional module if one feature adds more than 10% gzip), no regression on 2D render benchmarks, and staying within the Cloudflare Workers 128 MB isolate budget.

### Higher synergy for near-term exploration

1. **Native pure-Rust MLT v1 decoder.** MLT is the next-generation vector tile encoding for MapLibre ecosystems. Decoding directly in pure Rust removes host-side conversion overhead on serverless/Workers deployments and fits cleanly behind the Sans-IO `provide` boundary without altering MVT performance.
2. **Geometry clipping and masking layers.** Polygon include/exclude clipping is high-value for cartographic cutouts, regional masks and print framing. Unlike general post-process filter graphs, clipping maps directly to CPU coverage masks and WebGPU stencil/clip passes with predictable dirty bounds and minimal binary size.
3. **Composable extension hooks (custom layers and expression functions).** A minimal, host-registered extension boundary lets applications express domain-specific cartography (hatching, wind barbs, composite symbols, custom ramps) without bloating the core style dialect or waiting for upstream spec consensus. Keep [style evaluation](../decisions/0003-style-evaluation-boundary.md) deterministic and side-effect free.

### Defer or scope as optional modules

- **Named shared offscreen targets and image-processing layers.** Revisit only after [Layer grouping](layer-grouping.md) proves the cost of a single offscreen pass on CPU, WebGPU and partial redraws.
- **3D glTF/GLB model layers and procedural particle/weather overlays.** Both add significant decoding, shading and per-frame CPU cost with limited benefit to static 2D, tile and print workloads; keep out of the default Wasm binary and evaluate only as optional modules or GPU-first experiments.
- **Unstandardized MLT v2 and 3D elevation syntax (`["elevation"]`, elevated-line specs).** Wait for upstream style-spec convergence before committing public syntax, while keeping [Source abstraction](source-abstraction.md) and [ADR 0009](../decisions/0009-pitched-views.md) compatible with per-vertex Z attributes.

## Next checks

- [ ] Prototype a pure-Rust MLT v1 decoder behind a feature flag on existing `source_encodings.mlt` render-test fixtures, and measure raw/gzip Wasm size growth, decode time and peak memory against MVT.
- [ ] Draft a minimal polygon clipping experiment (one clip layer masking one or more fill/line layers) and verify pixel and hit-test parity between CPU and WebGPU before proposing any syntax.
- [ ] After [Layer grouping](layer-grouping.md) completes its first adjacent-layer measurement, decide whether any concrete use case requires named shared offscreen targets.
- [ ] Evaluate whether `symbol-height-offset` can reuse the shared tilted camera from [ADR 0009](../decisions/0009-pitched-views.md) without changing flat 2D symbol placement.
