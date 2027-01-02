# @ml2d/render-node

[ml2drender](https://github.com/Kanahiro/ml2drender), a 2D map renderer for MapLibre styles written in pure Rust, as a native Node.js addon (Node-API). It needs no GPU.

```sh
npm install @ml2d/render-node
```

Prebuilt addons are published for Linux (x64, arm64; glibc 2.34+), macOS (x64, arm64) and Windows (x64). npm installs the one for your machine.

## Which package?

`@ml2d/render-node` and [`@ml2d/render`](https://github.com/Kanahiro/ml2drender#readme) have one API: the same TypeScript code runs on a native addon here and on WebAssembly there, and CI checks that the same calls give the same pixels, bytes and errors. Only where they run and how they use threads differ:

| | `@ml2d/render` (WebAssembly) | `@ml2d/render-node` (this package) |
|---|---|---|
| Runs in | browsers, Node.js, Deno, Cloudflare Workers | Node.js |
| Rendering and encoding | on the JS thread | on libuv's thread pool, off the JS thread: renderers draw in parallel |
| Overlapping renders of one renderer | share fetches and decoded tiles | take turns; use several renderers to draw in parallel |
| `MapRenderer.init` options | `loadResource`, `cache`, `wasm` | `loadResource`, `cache` |

Choose this package for throughput on a Node.js server; choose `@ml2d/render` for everything else.

## Usage

```ts
import { MapRenderer } from '@ml2d/render-node';

const style = await (await fetch('https://demotiles.maplibre.org/style.json')).json();
const renderer = await MapRenderer.init(style);

const tile = await renderer.renderTile({ z: 5, x: 28, y: 12 });                                // an XYZ tile
const view = await renderer.renderView({ center: [139.767, 35.681], zoom: 5, width: 512, height: 512 }); // a camera
const png = await tile.toPng(); // or toWebp() for lossless WebP, toWebp(80) for lossy WebP, toJpeg(80)
```

For a static file, `await renderer.renderEncoded({ z: 5, x: 28, y: 12 }, 'png')` returns the bytes. It also accepts a camera or box and works on `renderer.projected(crs)`. The formats are `'png'`, `'webp'`, `{ webp: 80 }` and `{ jpeg: 85 }`. Node runs the draw and encoder on the thread pool.

Everything else (`render`, `projected(crs)` with `render` / `renderTile` / `renderView` / `getTile` / `toStyle`, the options and the types) is the [JavaScript API](https://github.com/Kanahiro/ml2drender#javascript-api) of `@ml2d/render`.

A Web Mercator tile without `margin` requests its tiles and glyphs as soon as it knows their URLs, even while a slower resource such as a sprite or elevation tile is loading. Other draws wait for each stage to finish. [The measurements](https://github.com/MIERUNE/ml2drender/blob/main/docs/measurements/overlap-default.md) explain why.

## Migrating from 0.7

0.8 replaced this package's own API with that of `@ml2d/render`:

| 0.7 | 0.8 |
|---|---|
| `new Renderer(style, { loadResource })` | `await MapRenderer.init(style, { loadResource })` |
| `renderView({ lng, lat, zoom, bearing, width, height, pixelRatio, margin })` (all required) | `renderView({ center: [lng, lat], zoom, width, height })` (`bearing`, `pixelRatio` and `margin` optional) |
| (none) | `renderTile({ z, x, y })`, with labels placed so that tiles join, and `render({ bbox, size })` |
| RGBA `Uint8Array` | `RenderedImage`: `width`, `height`, `data` (`Uint8ClampedArray`) |
| `encodePng(rgba, width, height)` and the like | `image.toPng()`, `toWebp()`, `toWebp(quality)` (0–100, lossless alpha), `toJpeg(quality)` |
| `projected(crs).renderTile` / `renderView` with every field required | the same with the defaults of `@ml2d/render`, plus `getTile` and `toStyle` |

## License

BSD-3-Clause
