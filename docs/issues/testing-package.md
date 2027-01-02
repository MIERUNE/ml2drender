---
type: Issue
title: Browser testing without WebGL (@ml2d/testing)
status: draft
---

# Browser testing without WebGL (@ml2d/testing)

What remains before `@ml2d/testing` can leave `private: true` and cover the full set of MapLibre GL JS browser tests that the standard `ml2d-render` Wasm module already supports?

`@ml2d/testing` (`packages/testing/`) lets existing MapLibre GL JS applications run Playwright and Vitest browser tests without WebGL—either skipping canvas drawing (`none`) or painting settled frames with `ml2d-render` (`settled`). On GPU-less CI runners this already runs 2–3× faster than software WebGL in `settled` mode and 3–6× faster in `none` mode, with deterministic screenshots and zero application code changes. It is one of the most direct adoption paths for a GPU-free renderer, yet several capabilities already present in the standard Wasm build are still blocked in `install.ts`, and a few host-integration gaps remain before publishing.

## Where the code stands

Checked at `6ccf335b8` in [`packages/testing/src/install.ts`](../../packages/testing/src/install.ts) and [`packages/testing/README.md`](../../packages/testing/README.md).

### Gaps already closed in `ml2d-render`, still blocked in `install.ts`

| Feature | State in standard Wasm (`ml2d-wasm`) | State in `@ml2d/testing` | Next step |
| --- | --- | --- | --- |
| **Runtime sprite mutations (`updateImage` / `removeImage`)** | Supported via `renderer_sync_images` | Rejected in `unsupported()` when `'spriteData' in image && image.version` | Sync updated/removed sprite images through `renderer_sync_images` in `synchronize()` |
| **Rolled maps (`map.getRoll()`)** | Supported in Rust core (`Renderer::set_roll`), not yet exported in `ml2d-wasm` | Rejected in `unsupported()` | Decide whether to export `roll` in `ml2d-wasm` alongside `pitch`, then forward it |
| **Pitched maps with asymmetric padding or custom FOV** | Standard Wasm supports `0..=85°` pitch with default padding and FOV (`renderer_set_pitch` + `renderer_set_gl_js_compat`) | `0..=85°` pitch and `sky` / fog work; pitched asymmetric padding and pitched custom FOV stay rejected in `unsupported()` | Add padding / FOV support in core + Wasm if tests need them |

### Remaining integration gaps

1. **Duplicate network requests in `settled` mode.** Today `settled` fetches tiles, sprites, and remote GeoJSON a second time inside `ml2d-render` (only glyphs are bridged from GL JS). This breaks application tests that assert exact request counts or install one-shot route mocks in Playwright. Because GL JS fetches vector tiles in its own worker rather than on the page thread, wrapping `fetch` on the page alone is not enough; prototype how to share fetched responses or decoded tile payloads from GL JS without duplicating requests.
2. **MLT vector tiles.** `install.ts` currently rejects vector sources with `encoding === 'mlt'`. Check whether MLT decoding is in the standard Wasm build and whether GL JS passes enough metadata to forward MLT tiles directly; keep failing explicitly if not.
3. **Explicitly unsupported GL JS features stay hard failures.** `terrain`, `fill-extrusion` (until enabled in standard Wasm), `custom` layers (deck.gl / three.js), `canvas` / `video` sources, `font-faces`, `addProjection`, WebGL-drawn images, and non-default `crossSourceCollisions` / `zoomLevelsToOverscale` must continue failing tests by name rather than painting a silently wrong screenshot.
4. **GL JS version tracking and diagnostic clarity.** Because `install.ts` hooks GL JS 6.22+ internals (`Object.prototype.painter`, `imageManager`, `_crossSourceCollisions`, `_zoomLevelsToOverscale`), upstream refactors can break the shim. Weekly `testing.yml` runs against the latest GL JS release (aged 7 days) already catch breakage; document the supported GL JS range, failure modes, and version-pin guidance before publishing.

## Order of work

1. ~~**Enable pitched maps (`0..=85°`) and `sky` / fog in `settled` mode.**~~ Done (`renderer_set_pitch` and `renderer_set_gl_js_compat`, with SwiftShader comparison tests covering both moderate and steep `sky` / fog views).
2. **Sync runtime image updates.** Wire `updateImage` / `removeImage` to `renderer_sync_images` so apps that dynamically mutate icons or sprites do not fail `settled` mode.
3. **Eliminate duplicate fetches in `settled` mode.** Prototype how to reuse resources fetched by GL JS (including tiles fetched in GL JS's worker) in `install.ts`, and add Playwright tests that count requests and use one-shot `page.route` handlers.
4. **Real-app trial and publish readiness check.** Exercise `@ml2d/testing` on a real MapLibre GL JS application, and audit package exports (`@ml2d/testing`, `./playwright`, `./vitest`), TypeScript declarations, tarball install test (matching `packages/ml2drender/tests/installed.ts`), CSP/route-mock ergonomics, and GL JS compatibility error messages before removing `private: true`.

## Alternative not taken

A layer that reimplements the `maplibre-gl` API on `@ml2d/render`, swapped in through a module alias, would avoid GL JS internals and fetch each resource once. It is not planned for testing: the tests would then check the replacement's camera, events and feature queries, not those of the GL JS that the app ships. If a specific app needs such a layer as a fallback or a migration path, consider it in a separate issue, starting from the API that the app uses.

## Acceptance criteria

- Pitched map tests (including `sky` / fog and pitched labels) pass in `packages/testing/tests/` within the existing SwiftShader comparison tolerances.
- A Playwright test with a request counter or one-shot route handler sees each tile and sprite URL fetched once in `settled` mode.
- Any unsupported GL JS feature still fails the test immediately with a message naming the feature, never producing a silent mismatch.
- `settled` and `none` keep their measured wall-clock advantage over software WebGL on headless CI runners.
