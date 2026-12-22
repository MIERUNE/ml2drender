# @ml2drender/testing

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
import { expect, test } from '@ml2drender/testing/playwright';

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
test: { setupFiles: ['@ml2drender/testing/vitest'] }
```

For the `none` mode, write your own setup file:

```ts
import { install } from '@ml2drender/testing';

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

- a pitched or rolled map, terrain, and `fill-extrusion` and custom layers (deck.gl, three.js)
- canvas and video sources, MLT tiles, and sources added with `addSourceType`
- `font-faces`, `symbol-height-offset`, projections added with `addProjection`, and `crossSourceCollisions: false`
- images drawn with WebGL, and sprite images that the app updates, replaces or removes
- a globe with `setVerticalFieldOfView`
- on GL JS 6, labels whose characters combine into one shape, such as Hindi, Thai, and letters with a separate accent character
- on GL JS 5, after `setGlyphs` changes the glyphs of a font the map already shows: labels that load before the next change to the style (GL JS 5 updates its other labels only then)

Use WebGL for those tests. Keep a few tests on WebGL in any case: with this package, nothing checks that your map draws in WebGL.

## Things to know

- **Screenshots** are close to WebGL but not identical. Create the baselines in the mode that you compare in.
- **Label fades** are off in both modes. Paint transitions are not: each `setPaintProperty` takes 300 ms unless the style has `"transition": { "duration": 0 }`.
- **Animations** are not painted. The canvas keeps the last settled picture while the map moves. If the map moves from the start, `load` fires with a blank canvas.
- **Requests**: `settled` fetches the style's tiles, sprites and other sources a second time, apart from fonts. This matters for tests that count requests or answer each one once. It follows sources that the app refreshes or replaces, but not tiles that expire.
- **Characters drawn with local fonts**, such as Japanese by default, are slightly softer than in WebGL.
- **Line breaks** written as `\r\n` add an empty line to labels on GL JS 5.
- **Debug overlays** (`showTileBoundaries`, `showCollisionBoxes`) are not painted.
- **Custom protocols** need their names, because the app's handlers are not visible from outside: `test.use({ mapProtocols: ['pmtiles'] })`, or `install({ protocols: ['pmtiles'] })` before the app calls `addProtocol`.
- **Content Security Policy**: the page must allow `'wasm-unsafe-eval'` and requests to its own origin.
- **Request mocks**: in Playwright, a `page.route` that blocks unknown requests must let `/__ml2drender__/renderer.wasm` through.
- **Supported versions**: MapLibre GL JS 5.24.2 and later 5.x, and 6.22 and later 6.x. The package reads GL JS internals, so a new release can break it. It then fails tests instead of passing them.

## Development

```sh
pnpm fixtures && pnpm build:wasm
pnpm --filter @ml2drender/testing exec playwright install chromium-headless-shell
pnpm test:testing   # CHROMIUM_PATH uses another Chromium
```
