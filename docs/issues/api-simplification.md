---
type: Issue
title: Simplifying the public API across bindings
status: draft
---

# Simplifying the public API across bindings

As ml2drender gained static caching, declarative sessions, browser helpers, and native bindings, several options and entry points accumulated host-specific exceptions. Before the `@ml2d/*` package scope transition and the addition of shared compiled styles to the native bindings, this issue sets one cohesive simplification plan so new capabilities reduce surface area instead of adding parallel mechanisms.

## Where complexity accumulated

- **Cache options in JS/TS:** `InitOptions.cache` combines six interacting settings (`ttlMs`, `tiles`, `reuseStyle`, `shared`, `reuseSprites`, `clock`) with Wasm-only rules: `reuseStyle` enables a hidden four-entry / 32 MiB Wasm cache that `shared` overrides; `shared` requires passing `ttlMs: 0` explicitly or throws; `tiles` is ignored when `ttlMs` is `0`; and `@ml2d/render-node` exposes none of `createCache`, `cache.shared`, or `cache.reuseStyle`.
- **Flat root exports in JS/TS:** `@ml2d/render` exports roughly 55 symbols from `"."`, mixing static rendering, core sessions, camera math, and browser DOM helpers (`attachMapCanvas`, `attachMapPicking`, `createWorkerSession`, motion helpers) even though `"./browser"` already exists.
- **Native FFI boundary drift:** `crates/napi` and `crates/python` wrap `IsolatedRenderer` (enforcing exclusive `Send` ownership), while `crates/apple` still wraps raw `Renderer` directly.

## Target design

### 1. First-class `CompiledStyle` across all bindings

Expose an immutable, thread-safe `CompiledStyle` handle in Wasm, Node, Python, and Swift, and accept it directly in the existing renderer constructor instead of adding parallel `fromStyle` / `initFromCompiled` methods:

| Binding | Compile once | Create renderer |
| --- | --- | --- |
| JS/TS (`wasm` & `node`) | `await compileStyle(style, options?)` | `await MapRenderer.init(style \| compiled, options?)` |
| Python | `CompiledStyle(style, ...)` | `MapRenderer(style \| compiled, ...)` |
| Swift | `try CompiledStyle(style: ...)` | `try MapRenderer(style: style \| compiled, ...)` |

Host code manages lifetime with normal variables, `dispose()` / `using` / `with`, or its own LRU rather than a hidden four-entry limit. Native hosts share one `Arc<CompiledStyle>` across worker threads as measured in [shared compiled styles](shared-compiled-styles.md).

### 2. Streamlined JS/TS `InitOptions.cache`

Apply alongside the `@ml2d/*` scope transition ([#954](https://github.com/MIERUNE/ml2drender/pull/954)):

- **Remove `cache.reuseStyle`.** Explicit `CompiledStyle` values and `createCache()` cover style reuse without an implicit Wasm-only cache.
- **Default `cache.ttlMs` to `0` when `cache.shared` is passed.** Callers no longer have to pass `{ ttlMs: 0, shared }` to avoid a `RangeError`; explicitly passing both `cache.shared` and a positive `ttlMs` still throws.
- **Keep `createCache()` (`SharedCache`) focused on request-scoped resource reuse** (decoded glyphs and sprite sheets in Wasm), rather than acting as a parallel style-handle manager across native bindings.

### 3. Split `"."` and `"./browser"` exports in JS/TS

Apply after the `@ml2d/*` scope transition lands:

- Keep `"."` focused on static rendering (`MapRenderer`, `compileStyle`, `createCache`, `warmUp`, view/tile/box/CRS/image types) and core declarative sessions (`createMapSession`, `FeatureSet`, `createOverlayCollector`, session and query types).
- Move browser DOM, canvas, picking, worker-proxy, and interactive camera/motion helpers (`attachMapCanvas`, `createCanvasPresenter`, `attachMapPicking`, `createWorkerSession`, `serveWorkerSession`, `createMercatorMotion`, `createGlobeMotion`, `fitMercatorBounds`, `transformMercatorView`, `transformGlobeView`) exclusively to `"./browser"`.

### 4. Uniform Rust core and native FFI boundary

- Route `crates/apple` through `IsolatedRenderer` so Node, Python, and Swift all share the same `Send` core boundary.
- Keep read-only `&self` queries (`attributions`, `attributions_json`, `screen_camera`) as `&self` on `IsolatedRenderer` while keeping `needs(&mut self)` exclusive for interior mutability.
- Keep `CompiledStyle` constructors lean in `crates/core`; if a fourth compilation axis appears beyond `fixed` / `checked` / `local_glyphs`, fold them into one options struct rather than multiplying `compile_*` variants.

## Next checks

1. Unify `crates/apple` onto `IsolatedRenderer` and add read-only `&self` forwarding on `IsolatedRenderer` (conflict-free with `#954`).
2. Expose `CompiledStyle` in `crates/napi`, `crates/python`, and `crates/apple`, accepting `style | compiled` in each host's `MapRenderer` constructor.
3. After `#954` merges, remove `cache.reuseStyle`, default `ttlMs` to `0` when `cache.shared` is set, add `CompiledStyle.compile()` to `@ml2d/render` and `@ml2d/render-node`, and move browser-only helpers out of `"."` into `"./browser"`.
