# @ml2d/testing

Run browser tests of [MapLibre GL JS](https://maplibre.org/maplibre-gl-js/docs/) apps without WebGL. CI runners without a GPU draw WebGL in software, which is slow. This package takes WebGL away from the map, and can paint the map with ml2drender instead.

The app does not change. GL JS still runs the camera, tiles, events, markers and feature queries.

> [!NOTE]
> Not published to npm yet.

## Modes

| Mode | The map's canvas | Use it for |
|---|---|---|
| `settled` (default) | Painted with ml2drender once the map stops moving and has loaded. `load` and `idle` wait for the picture. | Screenshots |
| `none` | Blank | Tests of the DOM, events and feature queries |

On GitHub Actions, with label fades off, `none` was 3 to 6 times faster than software WebGL. `settled` was about 2 to 3 times faster for tests that move or edit the map, and 1.2 to 1.3 times faster for loading a map and taking one screenshot.

## Playwright

```ts
import { expect, test } from '@ml2d/testing/playwright';

test('shows the map', async ({ page }) => {
  await page.goto('/');
  await expect(page).toHaveScreenshot();
});

test.describe('3D', () => {
  test.use({ mapRenderer: 'webgl' }); // or 'none'
  // ...
});
```

Set `mapRenderer` for every test under `use` in the config. For a context you create yourself, call `installInContext(context, options)` before opening pages, and the function it returns at the end of the test.

## Vitest

In browser mode, add the setup file:

```ts
test: { setupFiles: ['@ml2d/testing/vitest'] }
```

For the `none` mode, write your own setup file:

```ts
import { install } from '@ml2d/testing';

install({ mode: 'none' });
```

`install` returns a function that goes back to what was installed before. For a test that needs WebGL:

```ts
const restore = install({ mode: 'webgl' });
// create the map and test it
restore();
```

## What fails a test

`settled` never paints a picture it knows to be wrong. It reports an uncaught error that names the cause for:

- a rolled map, a map pitched past 85°, a pitched map with asymmetric padding, terrain, and `fill-extrusion` and custom layers (deck.gl, three.js)
- canvas and video sources, MLT tiles, and sources added with `addSourceType`
- `font-faces`, `symbol-height-offset`, projections added with `addProjection`, and the map options `crossSourceCollisions: false` and `zoomLevelsToOverscale` other than 4 (its default)
- images drawn with WebGL, and sprite images that the app updates, replaces or removes
- a pitched map or globe with `setVerticalFieldOfView`
- labels whose characters combine into one shape, such as Hindi, Thai, and letters with a separate accent character
- MapLibre GL JS 5 and older

Use WebGL for those tests. Keep a few tests on WebGL in any case: with this package, nothing checks that your map draws in WebGL.

## Things to know

- **Screenshots** are close to WebGL but not identical. Create the baselines in the mode that you compare in.
- **Label fades** are off in both modes. Paint transitions are not: each `setPaintProperty` takes 300 ms unless the style has `"transition": { "duration": 0 }`.
- **Animations** are not painted. The canvas keeps the last settled picture while the map moves. If the map moves from the start, `load` fires with a blank canvas.
- **Requests**: `settled` reuses the responses that GL JS fetches for tiles, sprites, remote GeoJSON, custom protocols and fonts, so each resource is requested once (matching WebGL and working with request-counting and one-shot `page.route` mocks). If a page's Content Security Policy blocks `blob:` workers, worker-fetched tiles fall back to a second fetch. It follows sources that the app refreshes or replaces, but not tiles that expire.
- **Word wrapping** in Thai, Lao, Khmer and Burmese uses the browser's `Intl.Segmenter` when available. Labels that GL JS draws with multiple characters in a single glyph still require WebGL.
- **Characters drawn with local fonts**, such as Japanese by default, are slightly softer than in WebGL.
- **Debug overlays** (`showTileBoundaries`, `showCollisionBoxes`) are not painted.
- **Custom protocols** need their names, because the app's handlers are not visible from outside: `test.use({ mapProtocols: ['pmtiles'] })`, or `install({ protocols: ['pmtiles'] })` before the app calls `addProtocol`.
- **Content Security Policy**: the page must allow `'wasm-unsafe-eval'` and requests to its own origin.
- **Request mocks**: in Playwright, a `page.route` that blocks unknown requests must let `/__ml2drender__/renderer.wasm` through.
- **Supported versions**: MapLibre GL JS 6.22 and later 6.x. The package reads GL JS internals, so a new release can break it. It then fails tests instead of passing them.

## Development

```sh
pnpm fixtures && pnpm build:wasm
pnpm --filter @ml2d/testing exec playwright install chromium-headless-shell
pnpm test:testing   # CHROMIUM_PATH uses another Chromium
```
