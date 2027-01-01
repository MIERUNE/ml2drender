---
type: Issue
title: Load optional Wasm modules on demand
status: draft
---

# Load optional Wasm modules on demand

Can a browser draw its first Mercator map without downloading code for other coordinate systems or output formats? Can the same renderer then use those features without routing each coordinate through JavaScript?

Start with two independent experiments. **Projection** tests whether a function table works inside a render. **JPEG and WebP encoding** tests whether a smaller initial download justifies moving a whole image between modules. Keep the current all-in-one build as the baseline and as an option for applications that know their workload at build time.

## Where to split

| Candidate | What crosses the boundary | First comparison |
| --- | --- | --- |
| [PROJJSON projections](../../crates/core/src/projection.rs) | A definition and metadata at setup, then coordinates and a projection handle | Keep Mercator, globe and cheap geographic conversions local. Try one optional module for other methods, starting with Equal Earth and transverse Mercator. |
| [JPEG and WebP encoders](../../crates/wasm/Cargo.toml) | One RGBA image in, encoded bytes out | Compare the existing `extra-encoders` feature with a separately loaded encoder. Keep PNG and input decoding available. |
| [Projected tile export](../../crates/core/src/export.rs) | Source features, attributes, rings and projected geometry | Measure a build without export first. Try moving just polygon union if copying whole features would duplicate tile state. Check raster and DEM export separately. |
| Font shaping, optional backends and CRS definitions | Glyph runs, retained draw state or static data | Compare existing build features for fonts and GPU support. Load data-only definitions as assets. A new Wasm module needs a benefit beyond what these options provide. |

Keep style evaluation, tile decoding and rasterization together for the first trial. They share feature data and caches throughout a frame. A scalar projection call says little about the cost of moving that state.

## Projection experiment

Use the same [Rust projection implementation](../../crates/projection/src/lib.rs) for native bindings, the statically linked Wasm build and the optional module. Preserve [ADR 0005](../decisions/0005-projection-independent-rendering.md) and [host behavior](../decisions/0007-host-bindings.md). Start with modules built and versioned together. A public third-party plugin contract can wait.

1. The [host loader](../../packages/ml2drender/src/wasm-bridge.ts) resolves the module before entering synchronous Rust code. In a browser, fetch and compile it on first use. On [Cloudflare Workers](https://developers.cloudflare.com/workers/runtime-apis/webassembly/), import precompiled modules with the deployment and defer instantiation. This can defer memory use on Workers. It does not shrink the deployed bundle.
2. Check the ABI version and available operations before populating a `WebAssembly.Table` with Wasm exports. Copy PROJJSON once per projection into the module that owns its memory. Return an opaque handle and cache the metadata needed by the renderer. A pointer in one memory has no meaning in another.
3. Call the registered function with `call_indirect`. The trial used `(handle: i32, x: f64, y: f64, inverse: i32) -> (f64, f64)`. The Wasm adapter loads both results from a guest-local slot. No JS callback or cross-memory copy is needed per point. Compare direct imports when the module is known at instantiation.
4. Keep the guest and its handles alive for all in-flight draws. Bind slots to a renderer instance, particularly when `ttlMs: 0` shares one. Do not replace a slot under a live handle. On disposal or a trap, invalidate dependent handles and cached projections. Report missing modules, incompatible versions and invalid CRS definitions distinctly. A failed load must leave ordinary Mercator rendering usable.

The trial signature alone cannot replace the current projection interface. Exercise continuous longitude across the antimeridian, domain checks, approximate inverses, clipping and grid metadata. For [reprojection](../../crates/core/src/reproject.rs), compare scalar calls with pairs of `f64x2` lanes while preserving the latitude cache and `project_world_rows`. Count scalar calls and batch lengths by frame. Check whether the Rust build can produce the adapter reliably without exposing the compiler's tuple layout.

## Evidence so far

At `3654a1e9`, a small host loop and the actual projection crate ran on macOS arm64. Medians below are ns per forward point over 17 interleaved rounds of 8,192 points near Japan. The JS column calls back into Wasm once per point. The batch column copies 1,024 points at a time between independent memories using reusable buffers.

| Runtime and projection | Rust loop | Wasm import | Table | JS per point | JS batch |
| --- | ---: | ---: | ---: | ---: | ---: |
| Chrome 159, geographic | 3.41 | 6.84 | 6.91 | 78.05 | 3.80 |
| Chrome 159, Equal Earth | 43.62 | 46.43 | 45.46 | 141.25 | 42.90 |
| Chrome 159, transverse Mercator | 113.15 | 114.09 | 114.44 | 241.09 | 112.79 |
| WKWebView, geographic | 5.25 | 7.63 | 7.63 | 95.91 | 5.71 |
| WKWebView, Equal Earth | 45.78 | 45.52 | 45.52 | 150.24 | 46.61 |
| WKWebView, transverse Mercator | 111.90 | 111.90 | 112.68 | 244.14 | 112.68 |

Forward and inverse results matched the Rust baseline byte for byte within each runtime. The table and direct import were close, but the table roughly doubled the cost of the cheapest Chrome case. This includes loop and adapter differences. It does not predict whole-frame time. WKWebView ran the single-memory prelinked variant and rejected a merged binary with two memories. Separate instances with one memory each worked in both engines.

Local `workerd` 2026-12-10 passed all 24 comparisons across four configurations, three projections and two directions. The guest's linear memory reached 1.125 MiB. A separate addition/subtraction test passed two `v128` inputs and outputs through both import and table calls. SIMD projection performance, Safari itself and a deployed Worker remain unmeasured.

### Which bytes could move?

As a screening test, remove each export group independently from the same default Wasm build at `3654a1e9`. Run Binaryen 132's `remove-unused-module-elements` on each variant and the unchanged control. The control measured 5,752,175 bytes raw and 2,113,335 bytes with Node 26.13 `gzipSync` at level 9.

| Exports removed | Fewer raw bytes | Fewer gzip bytes |
| --- | ---: | ---: |
| `encode_webp`, `encode_webp_lossy`, `encode_jpeg` | 172,847 | 54,373 |
| `projection_*`, `renderer_set_projected_view`, `renderer_reuse_projected_views`, `tile_matrix` | 56,841 | 21,771 |
| `renderer_set_export_source`, `renderer_export_tile` | 40,163 | 12,945 |
| `encode_png` | 1,306 | 23 |

These are changes in reachability. Internal references can keep code live. Real splits add adapters, duplicated dependencies and sometimes a second allocator. Measure each complete bundle independently, including its loader. See the [earlier build comparisons](../measurements/integration/renderer-wasm-size.md).

## Next checks and decision

- [ ] Build three variants from one revision. Compare the full renderer, a minimal build without the optional feature, and that build with the feature loaded separately. Report raw and compressed initial bytes, total bytes after first use, cold time to first map and time to first projected map or encoded image.
- [ ] Replay identical inputs for Mercator, globe, projected vector and raster tiles, antimeridian crossings and domain edges. Compare requests, RGBA, hit tests and errors. Measure warm frame time, peak memory and repeated CRS changes with retained and disposable renderers.
- [ ] Check both [encoding paths](../../packages/ml2drender/src/wasm-backend.ts). Encoding JS-owned RGBA already involves a transfer. Direct encoding from the renderer's output buffer could acquire a new 4 MiB copy at 1024 × 1024. Compare peak memory, output bytes and latency for both paths.
- [ ] Exercise overlapping requests, missing modules, failed initialization, retry and disposal. Account for all memories under the host's memory limit. On Workers measure isolate memory and CPU time under concurrency with a real map.

Decide per feature. Prefer a separate module when common workloads measurably improve at startup, output remains equivalent and first-use latency, warm frame cost and peak memory fit the target host. If the benefit only appears when a feature is never used, compare a build flag before adding a runtime loader.
