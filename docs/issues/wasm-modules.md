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

The [2027-01-02 feature comparison](../measurements/standard-build.md) measured the complete builds with and without optional encoders, and with the WebGPU command producer.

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

## Can every server-side feature run on Cloudflare Workers?

Treat Workers support as a requirement for each non-GPU server feature. Keep a Wasm path for static maps, tiles, reprojection, image encoding and source export. Apply the same test to future server-side extensions such as SVG and GLB writers. A deployment can select the modules it needs. Each feature must work with a statically linked build or [precompiled Wasm modules](https://developers.cloudflare.com/workers/runtime-apis/webassembly/) supplied at deployment, without runtime compilation, native libraries or browser APIs such as the DOM.

Extend the [offline Worker tests](../../examples/cloudflare-workers/README.md) to compare outputs from static and modular builds for each split. Exercise overlapping requests that use different extensions. On a deployed Worker, measure CPU time, startup and peak memory across the JS heap, caches, buffers and all Wasm instances. The [128 MB limit](https://developers.cloudflare.com/workers/platform/limits/#memory) applies to the entire isolate, including concurrent requests. Keep a static option if splitting a feature pushes it over budget.

## What belongs in core?

Keep core useful on its own. Leave small, common features linked in, especially when other code already pays for their dependencies. Start with PNG, Mercator, geographic coordinates and globe in core. Measure transverse Mercator as a built-in candidate for UTM and local grids as well as a benchmark for the optional path. Removing an export only estimates the savings. Count the loader, adapters and duplicated code before deciding to split.

Keep a static build of each first-party extension from the same Rust sources. A native build with dynamic loading disabled should compile out the external dispatch path. Keep direct calls and SIMD for built-in methods in modular builds too. Reject a split that materially slows common workloads, even if it reduces download size. Measure the unused path separately, then compare median and p95 frame times with the extension active against the same feature linked statically.

If point calls are expensive, try these boundaries before giving up on a split.

- Move setup alone into the extension when it can produce coefficients for an existing core kernel.
- Move the entire loop into the extension when it needs a new kernel. Preserve the [batched projection and latitude cache](../measurements/wasm-projection-rows.md). Measure short batches and scalar calls during adaptive subdivision too.
- Compare independent memories with a coordinated layout for a single imported linear memory. The latter could pass slices in place, but requires compatible stack, data and allocator placement. Investigate splitting a single optimized Wasm binary after LTO for modules shipped together. Check which hot calls still cross the split and which inlined code stays in core.

## Could an application supply a custom layer?

Try a 2D wind barbs layer between a fill and its labels. This exercises a reason to load code even when the base download stays the same. An application can add its own drawing logic without maintaining a renderer fork.

1. The application registers an implementation by name before use. The layer refers to that name, a source and options. A style cannot select an executable URL or library path. Resolve the registration in the host before synchronous drawing. Test a missing registration with a clear error and keep unrelated maps usable.
2. Start with point features carrying wind speed and direction. Core supplies a batch of tile coordinates and the requested attribute columns from an existing source. The extension returns packed line segments as anchor points and offsets in CSS pixels. Define orientation relative to the screen for the first test. Geographic north under rotation and reprojection needs a separate test.
3. Core projects the anchors, applies the offsets and draws the segments at the layer's position in style order. Reuse existing clipping and compositing. Compare with a statically linked implementation using the same commands. Avoid callbacks per point or pixel and a full-frame RGBA transfer. This experiment needs no WebGL context.
4. Cache tile-local output while source data and layer options are unchanged. Verify reuse on pan, invalidation on edits, ordering under translucent layers, seams at tile boundaries and disposal during overlapping renders. Count calls, copied bytes and frame times. Keep picking and label collisions out of the first trial and document that limitation.

Compare the command format with the [rendering backend experiments](rendering-backends.md). Keep Rust bucket layouts private. A layer that needs arbitrary pixel shading may need a different interface. Decide whether to expose a public plugin API after testing a second use case.

### Two ways to write one

1. **One implementation for both backends.** The layer returns shapes and the renderer paints them on the CPU and on WebGPU. This suits marks such as wind barbs.
2. **An implementation per backend.** The CPU one writes pixels itself and the WebGPU one brings WGSL. This suits effects that depend on the color below or on each pixel's place, and code tuned by hand. Writing only one of the two is fine. The other backend then leaves the layer out and reports it by name, or uses shapes if the author supplies them too.

The style looks the same either way: a type name and its properties. The renderer does not run WGSL on the CPU.

### First trial

The `custom-layers` Cargo feature, which no published build enables, draws [wind barbs](../../examples/custom-layer) from one geometry format. The layer exists in Rust and in TypeScript. The Rust file is linked into the core tests and also compiles to a Wasm module of its own. Both draw the same picture ([checks and cost](../measurements/custom-layer.md)).

- **Extending the style.** A host declares a namespaced type such as `com.example:wind-barbs` with typed paint properties in the style's root. Layers of that type take `source`, `filter`, zoom range and visibility like any layer. Core evaluates the properties, so the code of a layer receives plain numbers and colors and never an expression.
- **No callback while drawing.** Geometry is one more resource. `needs()` returns a URL with a digest of the input, the host builds the shapes and hands them to `provide()`. This suits asynchronous code, Node worker threads and Python, and keeps the core Sans-IO. An edit changes the digest, so old geometry cannot be reused.
- **One shape.** A convex polygon of up to four corners, given as offsets in CSS pixels from a point in tile units. It covers strokes, triangles and boxes. Its offsets can turn with the local north of a rotated or projected map. Edge softness comes from four distances that are linear on the screen. The CPU computes them per pixel and WebGPU interpolates them, with [the same picture](../measurements/custom-layer.md#webgpu) on flat, rotated and tilted maps and on a globe.

The trial leaves these open:

- On terrain, WebGPU lists the layer as skipped. It also sends the corners of every shape again when the camera moves. Sending them once per tile, as circles do, would make pans free.
- Input is limited to points. Hatching, the likely second use, needs polygons and shapes whose corners each have a place on the map.
- Hits, layer edits and layer opacity do not know custom layers yet. An edit to one, or a pan that shows one, redraws the whole picture, because nothing is known about how far a layer paints.
- Built geometry is kept until the renderer goes. It needs the limits that tiles have.
- Every `needs()` and every draw evaluates the properties again to find the digest. A revision of the tile and the state would be cheaper.
- Expressions cannot gain functions. Start with macros that expand into existing expressions when a style compiles: they need no calls while drawing and give every backend the same values.

### Writing pixels on the CPU

In the second trial, an application that links the renderer registers a painter for a type. The [example](../../examples/custom-layer/glow.rs) draws lights that add up where they overlap, which shapes cannot express. It has a plain version that visits every pixel and a tuned one with the same output. The tuned one took less time than a `circle` layer at the same points ([timings](../measurements/custom-layer.md#painters)).

- **What a painter gets.** The premultiplied pixels of each row, the rectangle to stay within, the screen positions of the visible points, and their evaluated properties in one array per property. It can ask where the pixels of a row are on the map, in flat, rotated and projected views.
- **Hidden pixels.** The renderer draws opaque fills before the layers below them, so a pixel can already show a layer from above. A painter can skip such pixels and say that it does. For any other painter the renderer saves and restores them.
- **Any part of the picture.** Redraws after an edit ask for a part, and [large pictures](../measurements/picture-bands.md) are drawn in bands of rows. A painter must produce the same pixel whichever part is asked for.

Open points:

- Wasm and JavaScript cannot share the pixel buffer cheaply. Try letting them return an RGBA image through `needs()` and `provide()`, drawn without reading the color below.
- Input is limited to points, and work done per tile cannot be kept between draws yet.
- Tilted views and globes go through the same code but have no tests.
- The WebGPU half: WGSL that can call the renderer's own functions for projection, fog and terrain.

Authors can generate WGSL from [Slang](https://shader-slang.org/slang/user-guide/targets.html) if they like. The renderer only needs to accept WGSL.

## Could SVG and glTF be optional output backends?

Try loading each exporter on its first request. Share registration and lifetime management with custom layers. A layer contributes drawing commands, while an exporter consumes batches at the [stage that fits its output](rendering-backends.md#where-to-separate-drawing-from-preparation).

| Backend | Input from core | First check |
| --- | --- | --- |
| [SVG](rendering-backends.md#candidate-svg-export) | Projected paths, placed symbols, images and clips in style order for one settled view | Export a dashed road across two tiles. Check that the dash phase continues across the seam and that the road stays editable as a path. |
| [glTF / GLB](rendering-backends.md#candidate-gltf-export) | Styled geometry in local meters for an area and reference zoom, before camera projection | Export a polygon spanning two tiles. Check its dimensions and ensure the mesh has no internal seam. Report screen-only layers such as the wind barbs as unsupported. |

Run [tile joining](rendering-backends.md#join-tile-pieces-for-export) only for exports that need whole features. Keep the format writers in the optional modules. Compare output and peak memory with static builds. Verify that ordinary raster draws allocate no export buffers and record no extra commands.

## Native packaging options

Keep static linking available for Rust, CLI, Node, Python and Apple. Evaluate optional packages for Node and Python against a full static install. A Rust dynamic library per platform could expose a versioned C function table to both bindings. Compare loading that library directly with registering it through a Node addon or Python extension. Use the same operations and tests as Wasm, with a host-specific ABI.

Resolve modules in the binding. Keep JS and Python callbacks out of the drawing loop, including work on Node worker threads and calls with the Python GIL released. Specify ownership of borrowed slices and opaque handles, destruction in the allocating module, panic handling and thread access. Keep the library loaded until all outstanding calls, cached handles and renderers release it. Include the extra platform packages and version compatibility tests in the cost of this option.

## Could ml2drender itself be a plugin?

Consider a document layout engine that places a map alongside charts and text. It could load ml2drender for the map, answer resource requests through the existing Sans-IO interface and composite the returned pixels. The same renderer could still use a custom layer or an optional exporter.

Let the embedding application supply selected services, such as a projection implementation or image codec, when it already provides them to other components. Scope registrations to a host or renderer so two documents can use different providers in the same process. The host controls loading, initialization and disposal. Each renderer retains access to its providers until outstanding work finishes. Keep built-in defaults for standalone use.

Try two maps sharing one codec. Dispose of one map while the other is encoding, then compare the surviving map's output with the same codec linked statically. Check that the host can release the provider after its last user finishes. For Wasm, evaluate whether a Component Model interface described in WIT fits this boundary. Measure transfers of image buffers before choosing a runtime.
