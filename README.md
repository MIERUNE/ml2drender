# ml2drender

**ml2drender is a 2D map renderer for MapLibre styles.** It generates independent still images and supports [declarative interactive maps](#declarative-map-sessions) in JavaScript. The default renderer is pure Rust software that runs without a GPU. Interactive maps in browsers can [draw with WebGPU](#draw-with-webgpu) as an experimental option.

ml2drender compiles to WebAssembly and runs in browsers, Cloudflare Workers, Deno and Node.js. Node-API, Python and Swift (iOS, macOS) bindings are also included.

[Why ml2drender](https://github.com/MIERUNE/ml2drender/blob/main/docs/vision.md) · [Live demo](https://kanahiro.github.io/ml2drender/) · [API reference](https://kanahiro.github.io/ml2drender/api/) · [Quick start](#quick-start) · [Projected CRSs](#projected-coordinate-reference-systems) · [Node.js addon](https://github.com/MIERUNE/ml2drender/tree/main/packages/ml2drender-node#readme) · [Python](https://github.com/Kanahiro/ml2drender/tree/main/crates/python#readme) ([Colab notebook](https://colab.research.google.com/github/Kanahiro/ml2drender/blob/main/examples/python/quickstart.ipynb)) · [Swift](https://github.com/Kanahiro/ml2drender/tree/main/crates/apple#readme)

- **No GPU, no native dependencies.** It is a software rasterizer in pure Rust. It runs on `wasm32-unknown-unknown` and links no C libraries.
- **Faithful to MapLibre.** Bucket building, shader math and quantization are ported from MapLibre GL JS. It passes 99.0% of the applicable upstream render tests at GL JS's own tolerances ([conformance](#conformance)).
- **Any projected CRS.** It draws maps directly in a CRS given as PROJJSON: UTM, national grids (including US State Plane in feet), Albers, LAEA, polar and oblique stereographic, world maps (Equal Earth, Robinson, Mollweide, Winkel Tripel…), orthographic and geostationary views and more.
- **MapLibre GL JS in any CRS.** Every source of a style (vector tiles, GeoJSON, raster, DEM) can be reprojected and served on a CRS's tile grid. MapLibre GL JS can then draw the original style in that CRS, with interaction and feature queries.
- **Made for serverless.** The core does no network or file I/O; the host fetches everything.

> [!NOTE]
> For still images, pass `pitch` (0–85 degrees, default 0) to `MapRenderer.renderView` in JavaScript, Node.js or Swift, or `render_view` in Python. Tiles stay level and projected views require zero pitch. The Rust CPU renderer can tilt Mercator and globe views from 0 to 85 degrees. Call `Renderer::set_pitch` before `needs` so the renderer requests the visible tiles. `Renderer::set_roll` also turns the screen after the tilt. Where the horizon is in view, `sky` paints the sky above it and the fog over distant ground. Standard builds skip `fill-extrusion`. Enable the experimental Cargo feature `cpu-extrusion` for buildings in Mercator views and orthographic roofs on tiles. With this feature enabled, point queries pick the nearest building surface and box queries return intersecting features. On the CPU, `fill-extrusion-pattern` repeats a sprite across roofs and wraps it around walls. A missing sprite hides the building. Each building can set its own `fill-extrusion-opacity`. At zero opacity it leaves no shadow or query hit. CPU globes skip this layer. The experimental [software perspective pass](docs/issues/software-perspective.md) supports Mercator terrain and elevated lines. The [WebGPU prototype](examples/webgpu-prototype/README.md#buildings-and-terrain) adds terrain and buildings with eleven roof profiles, shadows and ambient occlusion. The Rust renderer supports [layer edits](#editing-layers-in-rust) and [style replacement](#replacing-a-style-in-rust).

## Quick start

```ts
import { MapRenderer } from '@ml2d/render';

const style = await (await fetch('https://demotiles.maplibre.org/style.json')).json();
const renderer = await MapRenderer.init(style);

const image = await renderer.renderView({ center: [139.767, 35.681], zoom: 5, width: 512, height: 512 });
const png = await image.toPng(); // or image.toWebp(), image.toWebp(80), image.toJpeg(80)
```

The renderer works out which tiles, TileJSON, sprites and glyphs it needs, and fetches them. In browsers (with Vite or similar), the bundled WASM loads automatically. Elsewhere, pass the compiled module as the `wasm` option: `await WebAssembly.compile(readFileSync(new URL(import.meta.resolve('@ml2d/render/renderer.wasm'))))` in Node.js and Deno, or `import wasm from '@ml2d/render/renderer.wasm'` in Cloudflare Workers (Wrangler). See the [Workers example](https://github.com/MIERUNE/ml2drender/tree/main/examples/cloudflare-workers) for an offline test and a deployment configuration.

JavaScript engines compile most of the WASM when it is first used, which takes about half of the first draw in Chromium and Node.js. To do that earlier, call `warmUp({ wasm })`. It draws a small built-in map with vector and raster tiles, icons and labels without making network requests. It disposes its own Wasm instance after drawing, so the engine can reclaim its memory. It does not reduce the total work, so call it while nothing waits for the CPU, such as when a server starts or a style is downloading. On Cloudflare Workers, `await warmUp({ wasm })` at the top level of the module runs before the first request.

### Installation

```sh
npm install @ml2d/render        # WebAssembly: browsers, Node.js, Deno, Workers
npm install @ml2d/render-node   # native Node.js addon
pip install ml2drender          # Python
```

The `@ml2d/*` packages are not on npm yet. Until their first release, [build them from source](#development). Packages in the `@ml2drender` scope on npm come from the [upstream repository](https://github.com/Kanahiro/ml2drender) and have an older API.

For Swift (iOS 15+, macOS 12+, arm64), add the package `https://github.com/Kanahiro/ml2drender` with Swift Package Manager (Xcode: File › Add Package Dependencies; it is in the releases from the one after 1.0.0) and depend on its `Ml2drender` library ([Swift package README](https://github.com/Kanahiro/ml2drender/tree/main/crates/apple#readme)). The Swift package is experimental: its API and distribution may change in any release, and it is tested only in CI (no app uses it yet).

| Package | Runs in | API |
|---|---|---|
| [`@ml2d/render`](#javascript-api) | browsers, Node.js, Deno, Cloudflare Workers | Everything below: fetching, Web Mercator and projected views, reprojected sources for GL JS. |
| [`@ml2d/render-node`](https://github.com/MIERUNE/ml2drender/tree/main/packages/ml2drender-node#readme) | Node.js (Linux, macOS, Windows) | The same [JavaScript API](#javascript-api) (without the `wasm` option), on a native addon: renders and encodes run in parallel on libuv's thread pool, off the JS thread. |
| [`ml2drender` on PyPI](https://github.com/Kanahiro/ml2drender/tree/main/crates/python#readme) | CPython 3.11+ (Linux, macOS, Windows) | The same API as the JavaScript packages, with Python names (`MapRenderer(style)`, `await renderer.render_tile(Tile(z, x, y))`…). Async HTTP fetching with HTTPX by default, with an optional async `load_resource(url)` callback. |
| [Swift package](https://github.com/Kanahiro/ml2drender/tree/main/crates/apple#readme) (experimental) | iOS 15+, macOS 12+ (arm64; iOS simulators on Apple silicon) | The same API as the JavaScript packages, with Swift names (`try MapRenderer(style: json)`, `try await renderer.renderTile(Tile(z: z, x: x, y: y))`, `image.pngData()`…). Fetching with `URLSession` by default. `StyleTileOverlay` draws a style in MapKit. |

All of them draw with the same Rust core. To build from source, see [Development](#development).

## Usage

### Web Mercator images

```ts
const renderer = await MapRenderer.init(style);

await renderer.renderView({ center: [lng, lat], zoom: 12, bearing: 30, width: 800, height: 600 }); // a camera
await renderer.renderTile({ z: 12, x: 3638, y: 1612 });                                            // an XYZ tile
await renderer.render({ bbox: [139.5, 35.5, 140, 36], size: 1024 });                               // a lng/lat box
```

In a browser, the pixels of a `RenderedImage` go straight onto a canvas:

```ts
canvas.getContext('2d')!.putImageData(new ImageData(image.data, image.width, image.height), 0, 0);
```

### Heatmaps of lines and polygons

Both the CPU renderer and the WebGPU prototype support `heatmap-geometry-mode` in a heatmap layer's `layout`. The default `point` places heat at every vertex. Use `line` for continuous lines and polygon outlines, or `polygon` to include polygon interiors. Points keep their usual heat in every mode.

```json
{
  "id": "coverage",
  "type": "heatmap",
  "source": "observations",
  "layout": { "heatmap-geometry-mode": "polygon" },
  "paint": { "heatmap-radius": 24, "heatmap-weight": 0.5 }
}
```

On a long straight line or well inside a large polygon, the density approaches `heatmap-weight` times `heatmap-intensity`. Overlapping features add their densities. Holes contribute no heat of their own, though heat from their edges can reach inside.

### Filtering a source

`sourceFilters` hides features of a vector or GeoJSON source in every layer, without changing the layers' own filters. The source and layer filters can each use either legacy syntax or expressions. A feature must pass both. For example, draw [OpenHistoricalMap](https://www.openhistoricalmap.org/) in a given year:

```ts
const renderer = await MapRenderer.init(style, {
  sourceFilters: {
    osm: ["all", // the ID of the source in the style
      ["any", ["!", ["has", "start_decdate"]], ["<=", ["get", "start_decdate"], ["global-state", "year"]]],
      ["any", ["!", ["has", "end_decdate"]], [">", ["get", "end_decdate"], ["global-state", "year"]]],
    ],
  },
});
await renderer.renderView(view, { globalState: { year: 1900 } });
await renderer.renderView(view, { globalState: { year: 1950 } }); // reuses the tiles
```

Without a value in `globalState` or in the style's `state`, the comparison fails and only undated features are drawn. The filter does not apply to `getTile` and `toStyle`.

### Images in a projected CRS

The private [`@ml2d/projection` workspace package](packages/projection/README.md) supplies offline PROJJSON definitions to both JS renderers. Use `epsgCodes.includes(code)` to check availability. The renderer uses the supplied ellipsoid without changing datums.

```ts
import { epsg, epsgCodes } from '@ml2d/projection/epsg';

const tokyo = renderer.projected(epsg(6677));
await tokyo.render({ bbox: [-10000, -40000, 0, -30000], size: 512 });
const utm54n = epsg('EPSG:32654').projjson;
```

The same catalog is available in [Python](crates/python/README.md) and [Swift](crates/apple/README.md) through `Crs.epsg(6677)`. Rust callers can add the [`ml2d-epsg` workspace crate](https://github.com/MIERUNE/ml2drender/tree/main/crates/epsg) and pass the PROJJSON string returned by `ml2d_epsg::epsg(6677)` to `Projection::parse`. The WASM binary has no catalog dependency.

You can also supply your own PROJJSON. For cameras or tiles, add the tile grid used by your map.

```ts
const utm = renderer.projected({
  name: 'EPSG:32654',
  projjson: utm54n, // PROJJSON of EPSG:32654
  tileMatrixSet: { origin: [-2_000_000, 6_000_000], extentAtZoom0: 4_000_000 },
});

await utm.renderView({ center: [139.767, 35.681], zoom: 6, bearing: 30, width: 800, height: 600 }); // a camera
await utm.render({ bbox: [300_000, 3_900_000, 500_000, 4_100_000], size: 512 });                     // a box in CRS units
await utm.render({ bbox: [300_000, 3_900_000, 500_000, 4_100_000], width: 800, height: 600 });      // stretched to an image size
await utm.renderTile({ z: 3, x: 4, y: 2 });                                                         // a tile of the CRS's grid
```

`renderView` takes `center` as lng/lat and a zoom of the `tileMatrixSet` grid. It draws the same area as MapLibre GL JS does with that `center`, `zoom` and `bearing` once the CRS is registered with `addProjection`.

`render` keeps the box's aspect ratio with `size`. With `width` and `height`, the image can have another one: shapes stretch, while line widths, circles, labels, icons and patterns do not.

### MapLibre GL JS in any CRS

ml2drender returns each source reprojected onto the CRS's tile grid, and MapLibre GL JS draws the original style from those tiles. The CRS is registered with GL JS 6.15's experimental `addProjection`. GL JS draws the map with WebGL, so it stays interactive and features can be queried.

```ts
// Server (e.g. Workers): serve reprojected tiles of each source
const crs = { name: 'EPSG:32654', projjson: utm54n, tileMatrixSet };
const tile = await renderer.projected(crs).getTile({ source, z, x, y }); // MVT, PNG or terrarium PNG

// Browser: register the CRS with GL JS and draw the rewritten style
import { addProjection, Map } from 'maplibre-gl';
import proj4 from 'proj4';

addProjection({ name: crs.name, projection: proj4(crs.projjson), tileMatrixSet: crs.tileMatrixSet });
const glStyle = renderer.projected(crs).toStyle({ tiles: (source) => `https://tiles.example.com/${source}/{z}/{x}/{y}` });
new Map({ container: 'map', style: glStyle });
```

`addProjection` takes any `forward` / `inverse` pair between lng/lat and CRS coordinates, such as a [proj4js](https://github.com/proj4js/proj4js) converter, which reads PROJJSON. ml2drender draws with its own formulas; for the CRSs of the demo the two agree within a few micrometres. Two things to know:

- proj4js does not read the Geostationary Satellite method from PROJJSON. Give it the PROJ string (`+proj=geos ...`) instead, as the [demo](https://github.com/Kanahiro/ml2drender/blob/main/examples/browser/src/proj.ts) does.
- If GL JS also draws GeoJSON sources itself, its workers need the same converter. Set it with `setProjectionHandler`, as the [demo](https://github.com/Kanahiro/ml2drender/blob/main/examples/browser/src/gl-projection-handler.ts) does.

## JavaScript API

`@ml2d/render` (WebAssembly) and `@ml2d/render-node` (Node-API) share this API: one TypeScript implementation on two backends, with parity tests for pixels, bytes and errors. For Thai, Lao, Khmer and Burmese, Node’s ICU4X dictionary and the host’s `Intl.Segmenter` may choose different word boundaries and label placements. This section is an overview. Every type and option is documented in the [API reference](https://kanahiro.github.io/ml2drender/api/).

### MapRenderer.init(style, options?)

Takes a style object (the official `StyleSpecification` type) and loads the WASM. The style is copied when `init` is called. Resource URLs reach `loadResource` exactly as the style writes them, so make `glyphs` and TileJSON `url`s absolute.

| Option | Default | Description |
|---|---|---|
| `loadResource` | HTTP `fetch` | `(url) => Promise<Uint8Array \| ArrayBuffer \| null>`. Fetches tiles, TileJSON, sprites and glyphs. Any other value rejects the render with a `TypeError`. Return `null` (HTTP 404) for a missing resource. Reject other failures. Concurrency limits, retries and caching belong here. |
| `onResourceError` | unset (sessions: `console.warn`) | `({ url, kind, message }) => void`. Receives each downloaded resource that could not be read, such as an HTML page served instead of a tile. The map is still drawn, as if the resource were empty or missing. Throw to fail the renders that wait for it. Not called for `null` or for downloads that failed. |
| `sourceFilters` | none | Filters of vector and GeoJSON sources by source ID, evaluated independently of each layer's filter. See [Filtering a source](#filtering-a-source). |
| `lineBreaking` | `'unicode'` | Where labels may break into lines. `'unicode'` follows the Unicode line breaking algorithm (UAX #14), so a line does not start with a small kana, a long vowel mark or a closing bracket. It also keeps a number with the ideograph after it, as in 3丁目. `'gl-js'` breaks labels where MapLibre GL JS does. Both also wrap Thai, Lao, Khmer and Burmese between words. `@ml2d/render` finds the words with the host's `Intl.Segmenter` and `@ml2d/render-node` with its own dictionary, so some long names break at different places. Labels can break, and collide, differently between the two. |
| `wasm` | bundled WASM | `@ml2d/render` only. A compiled `WebAssembly.Module`. Required in Node.js and Cloudflare Workers. |
| `memoryLimit` | 128 MiB (512 MiB for `createBrowserMap` and `createBrowserSession`) | Wasm only. Maximum linear memory per instance in bytes. Choose an integer from 8 MiB through 2 GiB. The limit rounds down to a multiple of 64 KiB. |
| `imageDecoder` | `'auto'` | `@ml2d/render` only. Who decodes WebP and JPEG raster tiles, image sources, and simple lossless WebP (`VP8L`) elevation tiles. `'auto'` lets browsers decode WebP off the calling thread, with [identical pixels in Chrome and about half the time](https://github.com/MIERUNE/ml2drender/blob/main/docs/measurements/host-image-decoding.md). `'host'` also uses the browser for JPEG raster tiles and image sources, whose pixels can differ slightly. `'wasm'` always decodes in WASM. Hosts without `createImageBitmap` and `VideoFrame`, such as Node.js, non-RGB `VideoFrame` formats, and images the browser rejects use WASM in every mode. Other elevation tiles (PNG, JPEG, lossy or extended WebP) and sprites always do. |
| `cache.ttlMs` | `300_000` | How long the renderer inside WASM (decoded tiles, geometry, glyphs) is reused across renders. With `0`, overlapping renders share resources in bounded batches (`@ml2d/render`; `@ml2d/render-node` renders one at a time). The last render in each batch releases them. `Infinity` never expires. A Wasm session keeps drawing expired tiles, images and source documents while it downloads them again. Its sprites and glyphs do not expire. |
| `cache.clock` | `performance.now` | Current time in milliseconds, for resource ages and retry delays. It is separate from the `nowMs` of a render. Inject one to test expiration. |
| `cache.reuseStyle` | `false` without an explicit cache | Wasm only. Reuse up to four compiled styles per instance within an estimated 32 MiB, including exact JSON keys and inline GeoJSON indexes. An explicit cache enables this within its own budget. Set `false` to opt out for a particular renderer. |
| `cache.shared` | none | Wasm only. Pass a cache from `createCache()` to share compiled base styles, decoded glyphs and sprite sheets across renderers. Defaults `cache.ttlMs` to `0`; a positive `ttlMs` is rejected. |
| `shared.preloadGlyphs(glyphs, { font, codepoints }, pbf, wasm?, memoryLimit?)` | | Add characters to a cache from `createCache()` before text needs them. Pass the same module and memory limit as the renderer. For a browser map on the main thread, that is `512 * 1024 * 1024` unless you set another. Characters absent from the PBF count as missing from the font. |
| `cache.reuseSprites` | `true` | Wasm only, with `cache.shared`. Set `false` when the loader serves request-specific images under a fixed sprite URL. |
| `overlapGlyphs` | Web Mercator `renderTile` without `margin` | Wasm only. In blocking draws, start glyph requests while slower sources are loading. `true` applies it to every blocking draw, `false` to none. Progressive `MapSession` views do this automatically. |
| `localIdeographFontFamily` | `false` (sessions: `'sans-serif'`) | Wasm only. A CSS font family to draw Chinese, Japanese and Korean characters with the device's fonts, as GL JS does by default. Sessions with `loadGlyphs` default to `false`. Pass `false` to always use the style's glyphs. It avoids most glyph requests on such maps, but the picture depends on the device. Hosts without `OffscreenCanvas` keep downloading. |
| `localIdeographLang` | page or browser language | Language tag for regional shapes of those characters, such as `'ja'`. |
| `loadGlyphs` | none | Wasm only. `(requests, signal)` receives the missing characters of a draw as `{ font, codepoints }[]` and returns one glyph PBF (or `null`) for each, in the same order. Without it, glyphs come from `loadResource` in ranges of 256 characters. |
| `cache.tiles` | `'lru'` | After overlapping draws finish, keep the tile cache (`'lru'`), retain at most one overzoom parent per vector source (`'parent'`), or release all tiles (`'none'`). The last two modes release buckets and keep TileJSON, sprites and glyphs until expiration. At zero TTL, only explicitly shared glyphs and sprite sheets can survive the last render among downloaded resources. |

The Rust decoders for [PNG](crates/png/docs/README.md#decoding-and-limits) and [WebP](crates/webp/README.md) accept still images up to 67,108,864 pixels each (for example, 8192 × 8192), as far as the memory limit allows. This limit also applies to sprite sheets. Browser decoding follows the `imageDecoder` option above.

Set the limit at initialization, for example `MapRenderer.init(style, { wasm, memoryLimit: 96 * 1024 * 1024 })`. `MapRenderer.init` and `createMapSession` default to 128 MiB. `createBrowserMap` and `createBrowserSession` default to 512 MiB, because a detailed map on a large HiDPI screen can need more than 128 MiB. Memory grows on demand, so a higher limit does not make a map use more. Live input buffers together can use up to half the limit. A single RGBA frame including margins must also fit in half the limit. Styles, caches and simultaneous renders share the instance's memory. Leave additional room for JavaScript, downloaded resources and other instances. See [Wasm memory limits](crates/wasm/README.md) for the host API and error handling.

To draw many images of one style, keep a renderer and call it again. It reuses the style, sprites, glyphs and tiles until `cache.ttlMs`. If each request needs its own renderer, pass a shared cache. Without one, every renderer compiles the style and decodes the sprites and glyphs again. Sharing them cut the time for a 512 px tile by [23 to 54%](https://github.com/MIERUNE/ml2drender/blob/main/docs/measurements/style-cache.md), depending on the style and not counting downloads. For 43 neighbouring tiles of Tokyo it also cut the downloads from [814 to 168 MB](https://github.com/MIERUNE/ml2drender/blob/main/docs/measurements/short-lived-caches.md#without-a-service-that-cuts-out-characters), most of it glyph ranges.

Create one cache per group of short-lived renderers that can safely reuse the same base styles and receive identical glyph and sprite bytes for a URL. Separate groups when credentials, data versions or virtual resources differ. The loader still owns I/O and response caching.

```ts
import { createCache, MapRenderer } from '@ml2d/render';

const shared = createCache({ styleBytes: 32 << 20, glyphBytes: 8 << 20, spriteBytes: 8 << 20, maxAgeMs: 300_000 });

async function render(tile: Parameters<MapRenderer['renderTile']>[0]) {
  const renderer = await MapRenderer.init(style, { wasm, cache: { shared } });
  try {
    return await renderer.renderTile(tile);
  } finally {
    renderer.dispose();
  }
}

// Call shared.clear() on a content change, or shared.dispose() at shutdown.
```

These are the default budgets per Wasm instance. Set any byte limit to zero to disable that part. Estimated cache size (`shared.size`) excludes temporary allocations and resources still in use. Wasm linear memory can grow beyond the budgets and does not shrink on disposal. The first use after `maxAgeMs` starts fresh. A clear also detaches pending downloads from the new cache. Disposing a cache closes it permanently and allows existing draws to finish. Use `using` in runtimes with `Symbol.dispose`.

To compile a style once and reuse it explicitly across renderers without a bounded cache, call `CompiledStyle.compile(style, options)` and pass the result to `MapRenderer.init(compiled, options)` (available in both `@ml2d/render-node` and `@ml2d/render`). In `@ml2d/render-node`, compilation runs on libuv's thread pool and the compiled style is shared across all renderers and TTL expirations; in `@ml2d/render`, zero-TTL renderers sharing the same Wasm instance reuse the compiled handle directly. Call `compiled.dispose()` (or use `using`) once no more renderers need to open new cores from it.

For a declarative session pass a stable base as `style` and request-specific content as `overlays` and `images`. The cache never stores composed overlay documents or runtime images. Anything embedded directly in the base JSON, including inline GeoJSON, is part of the cache key. Pass `reuseStyle: false` for one-off documents.

Overlapping views can use different pixel ratios. The renderer loads the regular sprite sheet for ratios up to 1 and the `@2x` sheet for higher ratios. With `'lru'` it can keep both sheets if both are used. With `'parent'` or `'none'` it keeps only the active density after the last draw finishes.

For vector sources with `sparse: true`, a missing tile triggers a search for the nearest available ancestor, up to 10 zoom levels above the requested tile and no lower than `minzoom`. The renderer clips the ancestor to the requested tile. A successful empty response ends the search.

For vector sources with `promoteId`, filters, sort keys and symbol text and icon selection use the original MVT ID. Paint expressions use the promoted ID.

Concurrent requests for the same URL on one renderer share a download. Pass the request's `AbortSignal` to `renderTile(tile, { signal })` or `renderView(view, { signal })`. Forward the signal that the renderer supplies to `loadResource` and `loadGlyphs` to your own I/O. Cancelling one draw leaves shared downloads running for other callers.

A Web Mercator tile without `margin` requests its glyphs as soon as its vector tile arrives, even while a slower source such as hillshade is loading. Other draws wait for all sources first. `overlapGlyphs: true` makes them overlap too, which [shortened single views by up to 24% but took about 40% more CPU time](https://github.com/MIERUNE/ml2drender/blob/main/docs/measurements/overlap-default.md). `overlapGlyphs: false` turns it off everywhere. A custom `loadGlyphs` runs once all tiles with labels have arrived. While that batch is in flight, a TileJSON response can [start dependent tile requests](https://github.com/MIERUNE/ml2drender/blob/main/docs/measurements/glyph-waterfall.md#tilejson-arriving-during-a-custom-glyph-batch). It has no effect when the host returns all tiles in one response. For range URLs, a draw temporarily retains up to 32 MiB of early glyph responses (1 MiB with zero TTL) for additional characters in the same ranges. It releases them before drawing. For reuse across draws rely on the browser's HTTP cache or cache inside `loadResource`.

Renderers with `cache.ttlMs: 0` share one WASM instance per module and effective memory limit. WASM memory never shrinks. Overlapping renders on the same renderer share in-flight downloads. Unless `overlapGlyphs` is `false`, a tile drawing alone on its renderer can paint layers below labels while it waits for glyph ranges or a custom glyph batch. This also works with a positive TTL. [One tile per instance](https://github.com/MIERUNE/ml2drender/blob/main/docs/measurements/glyph-waterfall.md#one-waiting-output-per-wasm-instance) can hold up to 4 MiB of painted pixels. `renderTile` still returns one complete image. Peak memory grows with the number of distinct tiles in flight, by up to [about 1 MiB for each dense 512 px tile](https://github.com/MIERUNE/ml2drender/blob/main/docs/measurements/concurrent-draws.md). If it reaches `memoryLimit`, the instance stops and every draw on it fails. A host that can receive bursts should limit that number itself. In that measurement, a limit of 32 kept Wasm memory below 40 MiB without slowing the whole set. Choose a lower one where memory is tight:

```ts
import pLimit from 'p-limit';

const limit = pLimit(32); // one limit for every renderer of the module
const image = await limit(() => renderer.renderTile({ z, x, y }));
```

### Declarative map sessions

Use `createMapSession()` from either JavaScript package when the application owns the map state.
Submit one complete snapshot per UI update. A session captures JSON values and image bytes immediately,
including nested changes on reactive proxies. The first submission starts initialization.

```ts
import { createMapSession, type MapSnapshot } from '@ml2d/render';

const session = createMapSession();
const context = canvas.getContext('2d')!;
let scheduled = false;
let dirty = false;

function invalidate() {
  dirty = true;
  if (scheduled) return;
  scheduled = true;
  requestAnimationFrame(async now => {
    dirty = false;
    try {
      const frame = await session.render(now);
      if (frame) session.present(frame, image => {
        context.putImageData(new ImageData(image.data, image.width, image.height), 0, 0);
        if (frame.needsRedraw) invalidate();
      });
    } catch (error) {
      console.error(error);
    } finally {
      scheduled = false;
      if (dirty) invalidate();
    }
  });
}

const unsubscribe = session.subscribe(invalidate);
async function update(next: MapSnapshot) {
  const result = await session.submit(next);
  if (result.status === 'rejected') console.error(result.diagnostics);
}

await update({ style, view, globalState: { selectedId } });
// In component cleanup, call unsubscribe() and session.dispose().
```

- `submit({ style, view, crs, globalState, featureState, images })` publishes one revision, independently of tile loading.
  Omitted state overrides are cleared. A rejected update leaves the previous revision available.
  Equal inputs return `unchanged`. A newer valid input supersedes a pending submission, even when returning
  to the currently applied value. If the newer input is rejected, the last valid submission still applies.
  Equal pending submissions share a promise.
- Keep passing the complete `featureState` array. On a warm renderer a session can send just
  the changed features. Omitting a property clears that override and omitting a feature clears
  its state.
  State follows the feature ID when the data changes. Give features stable IDs or use `promoteId`. With
  `generateId`, IDs follow the order of the features, so a selection can move to another feature.
- A session keeps sprites and glyphs for as long as their URL stays the same. To change them, publish them under
  a new URL and submit a style that names it. Expired tiles, images, TileJSON and GeoJSON are refreshed in place.
- The base style must be valid. A submission with an unknown property, a value out of range, a missing source,
  an unknown source type or malformed inline GeoJSON is `rejected`, whatever the session showed before.
  Unknown fields are allowed at the root of the style and in vector, raster and raster-dem sources, but not in
  `transition` or in GeoJSON, image and video sources. `MapRenderer` skips such declarations instead.
- Include [scoped overlays](#keep-an-overlay-across-base-style-changes) to keep application layers across base changes.
- The session batches layer edits, reordering and source additions or removals. Submit dependent layers and their sources together. Supported sources include vector, raster, raster-dem, image and GeoJSON. Changes to existing source options and structural changes involving legacy `ref` layers can require the full document. An update during an outstanding draw may start a new renderer so the old download cannot block publication.
- Keep submitting complete inline GeoJSON `FeatureCollection` objects. For sparse changes the session sends only removed IDs and changed or appended features. Give each feature a unique string or safe integer `id`, or use a string `promoteId` property. Numeric `7` and string `"7"` identify the same row. Keep surviving features in order and append new ones at the end. The session replaces the source data for ambiguous IDs, reordering, middle insertions, dense changes, filtering, clustering or generated IDs. Snapshot comparison still scans the array. A new renderer replays the latest complete data.
- `render(nowMs?)` returns a frame or `undefined` before publication, after disposal or when overtaken.
  `present` returns false for another session's frame, an old revision or an already presented sequence.
  Pass nondecreasing milliseconds to control Wasm fades and paint transitions. Native renders are static.
- Changed paint follows the style's `transition` settings, including changes from `globalState` and those
  submitted with other style changes. A layer whose ID, type or source changes starts with its new paint,
  as does an update that starts a new renderer.
  The properties of `sky` (`atmosphere-blend` is 0.8 if `sky` omits it) and the light position transition the same way.
  Feature state applies at once, as in MapLibre GL JS.
- `symbolFadeDuration` (Wasm only, default `0`) fades labels and icons between views, in milliseconds. It requires
  a positive cache TTL. The first view is settled. Render again while `frame.needsRedraw` is true.
- A Wasm session draws what has loaded and notifies subscribers as more arrives. `frame.isLoading` tells such
  a frame from a complete one. Only `needsRedraw` requests a follow-up animation frame. Omitting `nowMs` uses the current time.
  After the first draw of a revision, downloads can advance between frames. For example, the session can
  request tiles as soon as TileJSON arrives and glyphs as soon as tiles reveal text. Coalesce notifications
  into one draw per animation frame. The session shares in-flight requests for a URL within the same renderer.
  Later tiles can need more characters from a range that already finished downloading. For reuse after a
  download completes, use the browser's HTTP cache or cache responses in `loadResource`.
  Pass `progressive: false` for a single complete picture, such as an export. `render` then waits for every
  resource, so a view that keeps changing overtakes each frame before it is ready, and paint changes at once
  unless you pass `nowMs`. This is also the default with `cache.ttlMs: 0` or a `cache.tiles` other than `"lru"`. Native sessions always wait.
  A failed download goes to the session's `onError` option (`console.error` by default). The session
  keeps drawing what has loaded with `frame.isLoading` set. Later renders request the resource again,
  at first after a second and then after a delay that doubles up to a minute. Return `null` from `loadResource` for a tile that does not exist.
  A resource that arrives but cannot be read goes to `onResourceError` (`console.warn` by default) and is not requested again until it expires.
- If the renderer crashes in Wasm, for example because it reached `memoryLimit`, the session starts a new one and draws
  the same revision again. `onError` receives the crash. Tiles are loaded again and fades restart. Each revision gets
  one such attempt. If that crashes too, `render` rejects until you submit another view or style. A map canvas reports
  that once. The view may then need a larger `memoryLimit`.
  A `MapRenderer` does not restart. Create a new one.
- When resources reach `cache.ttlMs`, a Wasm session keeps drawing them, downloads those in view again and notifies
  subscribers as each one arrives. Transitions and fades continue. If a download fails, the old content stays.
  The session checks for expiration only when you draw. It never polls for new data.
- With immutable inputs, `immutable: true` skips shared branches. Replace every changed object
  and array when using this option. Leave it off for in-place changes.

#### Use a projected CRS in a session

Pass the same [CRS and tile grid](#rendererprojectedcrs) as for `renderer.projected(crs).renderView(view)`.
The grid sets the zoom scale. The center stays in longitude and latitude, and bearing rotates the map
around that center. The CRS overrides the style's projection.

```ts
const session = createMapSession({ queryable: true });
const crs = {
  projjson: utm54n, // PROJJSON for EPSG:32654
  tileMatrixSet: { origin: [-2_000_000, 6_000_000] as [number, number], extentAtZoom0: 4_000_000 },
};
const view = { center: [139.767, 35.681] as [number, number], zoom: 6, width: 800, height: 600 };
await session.submit({ style, view, crs });
await session.submitView({ ...view, bearing: 30 }); // Keeps the grid.
```

Use the drawing loop above. On the presented map, `project` and `unproject` convert between
longitude/latitude and CSS pixels, and `queryRenderedFeatures` takes those same pixels.
`screenToCrs` and `crsToScreen` convert between CSS pixels and the units of `crs` directly, such as
meters, so that coordinates edited in that CRS need no detour through degrees. GeoJSON sources
still take longitude and latitude.

```ts
const map = session.presented.getSnapshot();
const xy = map?.screenToCrs([event.offsetX, event.offsetY]); // [x, y] in EPSG:32654
```

Here x points to the right and y up on a map without bearing, whatever axis order the CRS
defines. In the Japanese plane rectangular CRS, x is thus the easting, which surveyors call Y.
Both functions return `null` for a frame without an explicit `crs`.

A center outside the CRS is rejected. To restore the style projection, submit a complete
snapshot without `crs`.

In a browser, pass `crs` to `createBrowserMap` to enable navigation on that grid.

```ts
import { createBrowserMap } from '@ml2d/render/browser';

const map = createBrowserMap({ canvas, style, crs, center: [139.767, 35.681], zoom: 6 });
map.update({ bearing: 30 }); // Keeps the grid.
// Later, map.update({ crs: undefined }) restores the style projection.
```

With `attachMapCanvas`, submit the CRS to the session and call `submitView` from
`onViewChange`. Both controllers use the displayed frame's grid for dragging, pinch and
wheel zoom, rotation, keyboard navigation, inertia and flights. It takes precedence over
the controller's `projection` option. A drag that would put the center outside the CRS
keeps the last valid view. Mercator pixel snapping is disabled on projected grids.

With `createBrowserSession`, the first projected frame also loads
Wasm on the host for synchronous coordinate conversion. With a custom `createWorkerSession`,
pass `{ wasm }` to the proxy when the host cannot fetch the bundled module.

#### Draw untiled points, lines and polygons in the view CRS

Pass `projectedBatches` by base GeoJSON source ID to `session.submit` or an independent
projected render. The style still declares a GeoJSON source. Use an empty FeatureCollection
if you have no geographic version to restore.

```ts
import { FeatureSet } from '@ml2d/render';

// Each parcel has a unique string or safe integer ID and coordinates
// in crs.projjson, ordered east, north.
const parcels = FeatureSet.from(projectedParcels);
const projectedBatches = { parcels: { projjson: crs.projjson, data: parcels.data } };
await session.submit({ style, crs, view, projectedBatches });
const paper = await renderer.projected(crs).renderView(
  { ...view, pixelRatio: 600 / 96 }, { projectedBatches },
);
```

The renderer subtracts a local origin in double precision before drawing. A plain
FeatureCollection also works. Use `FeatureSet.update` for sparse edits and submit
the new `data` or an earlier value for undo. `submitView` keeps the batch. Omitting it
from a full submission or the next independent render restores the source's style data.
The WebGPU and CPU paths use the same coordinates, including on CPU fallback.

To grab or snap to a vertex, ask the displayed frame of a session with `queryable`.
In a worker session the answer is a promise. This function is experimental.

```ts
const map = session.presented.getSnapshot();
const near = await map?.nearestVertices([x, y], { radius: 8, sources: ['parcels'] });
// [{ source, id, path, vertex, xy, distance }, …], nearest first
```

`xy` holds the coordinates you submitted, and every feature that shares a corner is listed.
Points count as vertices too.
Only features drawn near the point are found. Search your own coordinates to snap to
hidden ones. Your application decides which candidate wins.

Use solid fills and lines for paths. `Point` and `MultiPoint` support circles and
point-placed symbols. Labels compete for space with tiled labels. Supply explicit
point anchors for polygon labels. PROJJSON must match the view, including datum metadata. A mismatch is an
error. To use another CRS, convert coordinates in the host or explicitly supply the
geographic source alone. See [the parcel example](examples/parcels) and
[the rendering limits](docs/measurements/untiled-batches.md#cpu-replay).

#### Draw on a canvas in the browser

`attachMapCanvas` from `@ml2d/render/browser` replaces the drawing loop above. It also adds pan, zoom and rotation
by pointer, touch, wheel and keyboard. Your application still owns the view and submits every change.
The canvas batches nearby resource arrivals during loading. A new camera or style bypasses
that delay so the next draw can start its downloads promptly. If you implement your own
loop, `session.subscribe` passes the revision number on publication and `undefined`
for resource updates and retries.
Give the canvas a size in CSS.

```ts
import { createMapSession, type View } from '@ml2d/render';
import { attachMapCanvas } from '@ml2d/render/browser';

const session = createMapSession();
let view: View = { center: [139.7, 35.7], zoom: 9, width: 1, height: 1 };

async function setView(next: View) {
  view = next;
  const result = await session.submit({ style, view });
  if (result.status === 'rejected') console.error(result.diagnostics);
}

const map = attachMapCanvas(session, canvas, {
  getView: () => view,
  onViewChange: setView,
  onResize: size => setView({ ...view, ...size }), // Also called once at the start.
});
// In component cleanup, call map.dispose() and session.dispose().
```

Return the view you submitted last from `getView`. Without it, gestures start from the last displayed frame,
which can still have the size from before a resize. Leave out `onViewChange` for a map without navigation.

`attachMapCanvas` reuses pixels during north-up Mercator drags and inertia. Set `pixelPan: false` to turn this off.
The application still receives the exact requested view. While moving, the displayed center can differ
by up to half an output pixel per axis. Use the presented map for picking and projection. The controller
redraws at the exact center when motion ends. If every symbol layer shown at the zoom is above the vector layers,
the renderer can reuse one extra RGBA image (up to 64 MiB) and rebuild the picking index for
the displayed view. Styles with geometry above visible symbols keep the exact center throughout the drag.
So do images larger than 16,777,216 output pixels, such as 3840 × 2160 CSS pixels at a pixel ratio of 2.

On displays with a pixel ratio above 1.25, `attachMapCanvas` also lowers the pixel ratio while the zoom or bearing
changes and drawing takes longer than 33 ms (30 frames per second). It keeps at least three quarters of the ratio, such
as 1.5 instead of 2, and never goes below 1.25. Slower devices show fewer frames. The map is drawn sharply again as soon
as the motion ends or pauses. Set `adaptivePixelRatio: false` to turn this off. A custom presenter
gets smaller frames meanwhile, and the canvas needs a CSS size.
With your own draw loop, pass `maxPixelRatio` to `session.render()`.
See the [canvas replay](docs/measurements/pan-regions.md) for timings and the equivalent `render` calls for direct and worker sessions.

#### Draw in a worker

`createBrowserMap` puts an interactive map on a canvas and draws it in a worker, so that a slow frame does not block
the page. Import it from the separate browser entry. Vite, webpack and Rspack
bundle the worker and the WASM with no extra configuration.

```ts
import { createBrowserMap } from '@ml2d/render/browser';

const map = createBrowserMap({ canvas, style, center: [139.76, 35.68], zoom: 12 });
map.update({ zoom: 14, bearing: 20 });
// Later
map.dispose(); // also ends the worker
```

Gestures and updates of only `center`, `zoom` or `bearing` do not read the style or its sources again, however large
they are. After editing the style in place, pass it to `update` again.

It takes the options of `createMapSession`, except `reusePixelBuffer`, and those of `attachMapCanvas`. `loadResource` and `loadGlyphs` still run on
the page. Pass `execution: 'main'` to draw on the page's own thread, for example where a content security policy
forbids workers, or to use `cache.shared`. The library never switches by itself: if the worker cannot
start, `onError` receives the error.

If your framework owns the camera, use `createBrowserSession` with `attachMapCanvas` instead. In a worker,
`session.presented` gives coordinates at once and feature queries as promises, so `await` the queries in either case.
`createMapSession` always draws on the calling thread.

#### Draw with WebGPU

Pass `renderer: 'webgpu'` to draw a flat map or a globe with the GPU. The option is experimental, and `'cpu'` stays the default.

```ts
const map = createBrowserMap({ canvas, style, center: [139.76, 35.68], zoom: 12, renderer: 'webgpu' });
map.session.presented.subscribe(frame => console.log(frame?.renderer, frame?.fallback));
```

Edits, feature queries, `crs` and the other options work as on the CPU. The pictures agree except for small rounding differences at edges. Pans, zooms and edits of detailed maps on large screens [take less time](https://github.com/MIERUNE/ml2drender/blob/main/docs/measurements/browser-map-webgpu.md), while a map can use more memory and its first frame comes about 0.1 seconds later. The browser downloads `@ml2d/render/webgpu.wasm` (about 2.0 MB compressed), which omits the CPU rasterizer. Maps on the CPU do not load any of it.

When WebGPU cannot draw a frame — in a browser without WebGPU, while a lost GPU device is replaced, for some seconds after the GPU ran out of memory, for a style with `terrain`, or for an unsupported layer — the standard CPU module (`@ml2d/render/renderer.wasm`) is loaded on demand to draw it, and `fallback` of the presented map gives the reason. Buildings (`fill-extrusion`) appear only with WebGPU, as the standard CPU module skips them.

A frame has a `bitmap` instead of pixels in memory. `createCanvasPresenter` draws it. Reading `image` or calling `readImage()` copies the picture back from the GPU, which is slow, and works until a newer frame is presented. To supply the module yourself, pass `@ml2d/render/webgpu.wasm` as `wasm`.

#### Clicks, hover and camera moves

`attachMapPicking` reports clicks and what the pointer is over, next to `attachMapCanvas` or `createBrowserMap` on
the same canvas. The session needs `queryable: true` to find features.

```ts
import { attachMapPicking, createBrowserMap } from '@ml2d/render/browser';

const map = createBrowserMap({ canvas, style, center: [139.76, 35.68], zoom: 12, queryable: true });
const detach = attachMapPicking(map.session, canvas, {
  layers: ['shops'],
  onClick: ({ features: [shop], lngLat }) => {
    if (shop && lngLat) map.controller.flyTo({ center: lngLat, zoom: 16 });
  },
  onHover: event => { canvas.style.cursor = event?.features.length ? 'pointer' : ''; },
});
```

A drag or pinch is not a click. Hover ends while a button is pressed, and is checked again when the map comes to rest
under the pointer. `controller.flyTo` and `controller.easeTo` move the camera until a gesture takes over.

#### Move only the camera

When nothing but the camera changed, call `session.submitView(view)`. It keeps the rest of the latest valid
submission, so a pan never scans your sources, however large they are, and needs neither version tokens nor
immutable data. When a worker draws, only the view crosses the message port. The outcome matches submitting
the same declaration again with that view.

```ts
await session.submit({ style, overlays, view });
await session.submitView({ ...view, center: next }); // during a gesture
await session.submit({ style: edited, overlays, view }); // after any other change
```

Edits made in place to the style, sources or state stay unseen until the next `submit`. The
[Svelte package](https://github.com/MIERUNE/ml2drender/tree/main/packages/svelte) tracks the camera separately and picks the right call by itself.

#### Edit GeoJSON by ID

Use the experimental `FeatureSet` from `@ml2d/render` or `@ml2d/render-node` when
a few features change at a time. Pass `sites.data` directly to a GeoJSON source in
the base style or an overlay. Keep the previous set for undo.

```ts
import { FeatureSet } from '@ml2d/render';

const sites = FeatureSet.from([
  { type: 'Feature', properties: { line: 'A', code: 7 },
    geometry: { type: 'Point', coordinates: [139.7, 35.6] } },
], { key: ['line', 'code'] });

const id = sites.idOf({ line: 'A', code: 7 }); // Or use the ID from a map click.
const site = sites.get(id);
if (site) {
  const moved = sites.update(id, {
    ...site, geometry: { type: 'Point', coordinates: [139.8, 35.6] },
  });
  const source = { type: 'geojson', data: moved.data } as const;
  // Submit the new source. Submit sites.data again to undo.
}
```

`FeatureSet.from(features)` copies the rows and requires unique top-level IDs.
With `key`, a single property name or a list of names supplies the IDs, replacing
any input IDs. Choose stable fields to keep selection across reordered responses.
Each ID or key part must be a string or safe integer. `7` and `"7"` match each other,
while `"07"` is distinct. Use the resulting ID for feature state. Source options
such as `generateId` and `promoteId` can override it.

`get(id)` returns a frozen feature or `undefined`. Use `insert(feature, beforeId?)`,
`update(id, feature)` and `remove(id)` to produce new sets. Changing a key requires
removing the old row and inserting the new one. Read `size` or iterate over
`features()` to avoid building the full array that `data.features` returns.

For several edits at once, `sites.patch({ upsert: changedSites, remove: deletedIds })`
returns a single new set. Both inputs are optional iterables. Pass complete features
with IDs or key properties. When both are present they must agree. Existing IDs keep
their drawing order and new IDs append in input order. An ID may occur only once
across the batch. A duplicate or a missing removal target rejects the entire edit.
Submit the result's `.data` and keep `sites` for undo.

Sessions can send sparse changes to a worker and apply small edits by ID.
Reordering rows, changing many features or using clustering, filtering or an ID
override can require a full source replacement. Allow memory for both versions
during a reload. Omit `sourceVersions` for this source unless you also change its
token on every edit.

#### Skip unchanged sources

Pass `sourceVersions: { points: version }` on a snapshot or an individual overlay to skip
scanning a large source. The session compares each token with the previous submission for
the same scope and source ID, including a submission still waiting to apply. Removing the
source or omitting its token interrupts reuse. Other sources keep their usual capture rules.

A matching token reuses the entire captured source, even if you pass a new object. Change
the token whenever the data or source options change. If a component can remount between
submissions, a fresh `Symbol()` per data version avoids collisions with a restarted local
counter. Keep the same symbol while the source stays unchanged. Strings and finite numbers
also work. With `immutable: true`, changing the token alone cannot signal an in-place edit.
Replace changed objects and arrays all the way up to the snapshot.

When submitting from a reactive effect, read the token from reactive state and update
it together with the data. A skipped source may no longer register its nested properties
as dependencies of the effect.

With the `createWorkerSession` proxy, the first submission sends the source
to the worker. Once the worker confirms it, pans and other updates with the same token
skip copying that source across the message port. This also works during a burst of
updates if every intervening submission keeps the source and token in the same scope.

For immutable snapshots, pass `{ immutable: true }` to `createWorkerSession` to skip
transferring unchanged top-level branches and sources. For a changed GeoJSON source it
transfers only the features that are new objects. The proxy also matches each overlay's
`featureState` array by reference within its `scope`, even if components rebuild or
reorder the overlays. Keep the array when only the view changes. Replace it and any
changed entries when the selection changes. Set `immutable: true` on the worker's
`createMapSession` as well to skip scanning reused arrays. Leave both options off
if you edit data in place.

The proxy can hold submissions long enough to show the first frame of a new
revision. During a refresh of the displayed revision, it can send new input
immediately. By default a synchronous Wasm call already running in the worker
runs to completion. Consecutive camera updates held for the same declaration can share a single
worker request. Once the worker accepts the latest view, the earlier calls in that
group resolve as `superseded`. For an explicit CRS the worker checks each center in order.
An invalid view leaves the last valid view in effect.

While a submission sent to the worker is pending, `presentFrame` and `present` return `false` without
drawing. The previous display remains queryable. A new revision notifies `subscribe`
listeners to draw its first frame. If the proxy skipped a frame and no new revision
was published, it requests a retry when the submissions settle, even if the last
declaration was rejected or unchanged.

#### Interrupt a worker refresh (experimental)

For a progressive map on a cross-origin isolated page, a new submission can
stop a refresh of the displayed revision while Wasm is drawing. Build the
optional module with `pnpm build:wasm:interruptible` and serve
`target/ml2drender-interruptible.wasm` as `application/wasm`. The regular
package keeps its standalone Wasm module with no host imports.

```ts
// In the worker module
import { createMapSession } from '@ml2d/render';
import { serveWorkerSession } from '@ml2d/render/browser';

const wasm = await WebAssembly.compileStreaming(fetch('/ml2drender-interruptible.wasm'));
serveWorkerSession(self, host => createMapSession({ ...host, wasm, progressive: true }));
self.postMessage('ready');
```

```ts
// In the application
import { createWorkerSession } from '@ml2d/render/browser';

const worker = new Worker(new URL('./map.worker.ts', import.meta.url), { type: 'module' });
await new Promise<void>((resolve, reject) => {
  worker.addEventListener('message', () => resolve(), { once: true });
  worker.addEventListener('error', reject, { once: true });
});
const session = createWorkerSession(worker, { interruptible: true });
```

The proxy shares a four-byte flag for each eligible refresh. The renderer
checks it between phases and visible layers. An interrupted render resolves
to `undefined`. The displayed image and its feature queries stay in place.
The first frame of a revision and the retry after a skipped refresh run to
completion. A single expensive layer can still delay input. The extra checks
and fade history snapshots cost time and memory, so measure with your style.
Without `SharedArrayBuffer` or with the standard module the proxy keeps the
usual scheduling behavior.

#### Keep valid overlays while editing a style

By default, a bad overlay rejects the entire submission. For an editor where a broken
paint expression should still allow panning, use the following option.

```ts
const session = createMapSession({ overlayErrorPolicy: 'retain-last-valid' });
const result = await session.submit(snapshot);
if ('diagnostics' in result) {
  for (const issue of result.diagnostics) {
    console.warn(issue.scope, issue.recovery, issue.path, issue.message);
  }
}
```

The session validates changed overlays separately and applies the resulting map in one
revision. A scoped style or state validation error reports `code: 'invalid'` and either
`recovery: 'retained'` (reuse that scope's last applied style, anchor and state) or
`'omitted'` (no compatible applied version). When a borrowed base source changes, the
previous overlay must still be valid with the new source. For example, a circle layer
cannot survive a switch from GeoJSON to raster under the same source ID.
Overlay order follows the new declaration. An unchanged
effective map returns `unchanged` with the current diagnostics. A corrected scope takes
effect on the next valid submission. Removing a scope forgets its previous content.

Missing sources still suspend their layers. Invalid base styles, ambiguous scopes,
capture errors such as non-finite numbers, and failures of the combined map still reject
the whole submission. Separate validation can add work when changing large inline sources.
If style validation fails, the session reuses that result while the style and its borrowed base sources stay unchanged.
It still checks overlay placement and state on each retry.
Give its large sources version tokens to skip scanning them too.

#### Declare runtime images

Pass a complete `images` record to the session in either package. Keys are the
names used by icons, patterns and `image` expressions in the base and overlays.
A runtime image wins over the same name in a sprite sheet, even if the sheet
arrives later. Remove the key to reveal the sprite or a fallback expression.

```ts
import type { MapImage, MapSession, MapSnapshot } from '@ml2d/render';

async function updatePin(session: MapSession, map: MapSnapshot, png: Uint8Array) {
  const pin: MapImage = { data: png, pixelRatio: 2 };
  return session.submit({ ...map, images: { ...map.images, pin } });
}
```

Use PNG, JPEG or WebP bytes without dimensions, or supply `width`, `height`
and straight RGBA8 `data` together. Canvas `ImageData` with 8-bit channels
has this shape. `pixelRatio` defaults to 1. Set `sdf: true` for a signed
distance field icon. Invalid images reject the whole submission.

Keep passing the record when changing styles. A warm session transfers only
changed images and removals. Replacing the renderer restores the complete set.
`submit` captures bytes synchronously. With `immutable: true`, replace the
record and changed entries. In Svelte, replace a typed array when changing
its contents so the reactive effect observes the assignment. If the host
loads bytes asynchronously, discard obsolete responses before submitting.

#### Control a Web Mercator camera

`fitMercatorBounds` and `transformMercatorView` return new views in both packages.
They run synchronously, even before the first submission. Keep the accepted view in
your application state and submit it with the other map inputs.

```ts
import { fitMercatorBounds, transformMercatorView, type ReadonlyView } from '@ml2d/render';

const initial = fitMercatorBounds([139.68, 35.63, 139.82, 35.74], {
  width: 800, height: 480, padding: { left: 240, right: 20, top: 20, bottom: 20 }, maxZoom: 16,
});

// Capture the accepted view and pointer position once on pointer down.
function startDrag(view: ReadonlyView, from: readonly [number, number]) {
  return (to: readonly [number, number]) => transformMercatorView(view, { from, to });
}
const drag = startDrag(initial, [400, 240]);
const proposed = drag([436, 248]);

// Keep the location under the cursor fixed during zoom and rotation.
const zoomed = transformMercatorView(initial, {
  from: [520, 220], zoom: Math.min(initial.zoom + 1, 16), bearing: 30,
});
```

Use CSS pixels from the top left. For a pinch, pass the initial and current
midpoints as `from` and `to` together with the target zoom and bearing.
All samples in one drag use the same starting view, so a delayed React commit
can skip intermediate samples. Restart the drag from the current pointer and
accepted view after an external change. A rejected proposal has no side effects.

Bounds use `[west, south, east, north]`. A west value greater than east
crosses the antimeridian. Longitudes can stay outside ±180° to keep the
chosen world copy. Padding reserves space inside the viewport. The separate
`margin` option adds coverage outside it. The renderer limits zoom to −2
through 22 and constrains the center near the poles, which can shift the
anchor or limit the achievable fit. Both helpers assume flat Web Mercator.

#### Animate a Web Mercator camera

Keep one `createMercatorMotion()` per map. Start a command from the last
accepted view in an event handler. Each call to `sample` uses the caller's
clock and returns a proposed view. Commit it through the same store as a drag.

```ts
import { createMercatorMotion, type ReadonlyView, type View } from '@ml2d/render';

const motion = createMercatorMotion();

function visit(view: ReadonlyView, accept: (view: View) => void) {
  const flight = motion.flyTo(view, { center: [139.75, 35.68], zoom: 12 }, performance.now());
  function tick(now: number) {
    const next = flight.sample(now);
    if (!next) return;
    accept(next.view);
    if (!next.done && next.isCurrent()) requestAnimationFrame(tick);
  }
  requestAnimationFrame(tick);
  return flight.cancel;
}
```

- `easeTo` takes the same arguments and defaults to 500 ms. `flyTo` computes
  its duration from the path. Both take the shorter route across the
  antimeridian and around north, keeping longitude and bearing continuous.
  Set `durationMs: 0` and sample immediately for reduced motion.
- On drag release, `motion.panInertia(view, [vx, vy], now)` accepts the
  pointer velocity in CSS pixels per second, positive right and down.
  The host measures velocity and can skip inertia.
- A new command supersedes the previous one. Call `motion.cancel()` before
  an external camera change, resize or fresh drag. A late tick then returns
  `undefined`. Check `next.isCurrent()` before committing an asynchronous
  decision. The cleanup returned by `visit` cancels only that flight.

Both packages work with explicit timestamps, including offline rendering.
Camera commands stay outside `MapSnapshot` so resubmitting state never
restarts an animation.

#### Prepare a frame asynchronously

Use the experimental `DisplaySession` interface when presentation needs a preparation step. A `DisplayFrame`
exposes its requested `view`, physical `width` and `height`, `attributions`, `isLoading` and
`needsRedraw` without accessing pixels. Call `readImage()` when the consumer needs RGBA.
Both software bindings also expose the same image synchronously as `frame.image` on `MapFrame`.
They already produce RGBA during rendering. Reading the image again shares its pixel buffer.

For example, prepare an image bitmap before updating a browser canvas. Another frame may
overtake this one during either await. `presentFrame` checks freshness immediately before
calling the synchronous callback and skips it if the frame is stale.
Submitting a new view also makes it stale. If the view changes faster than frames can be drawn and prepared,
such as during a drag, this example shows nothing until the changes stop. Use `present` for interactive maps.

```ts
import type { DisplaySession } from '@ml2d/render';

async function drawBitmap(session: DisplaySession, context: ImageBitmapRenderingContext) {
  const frame = await session.render();
  if (!frame) return false;
  const { data, width, height } = await frame.readImage();
  const bitmap = await createImageBitmap(new ImageData(data, width, height));
  try {
    return session.presentFrame(frame, () => {
      context.transferFromImageBitmap(bitmap);
    });
  } finally {
    bitmap.close();
  }
}
```

Keep all asynchronous work outside the callback. `presentFrame` rejects a returned promise.
The original `present(frame, draw)` ignores the return value of `draw` and never waits for it.
A synchronous throw leaves the previous camera
and hit index available. The session cannot undo changes the callback already made to the canvas.

#### Read the displayed map

Use `session.presented` for clicks and markers. It changes after a successful synchronous
`present(frame, draw)` or `presentFrame(frame, commit)`. A new submission or a finished render can leave the old map on screen.
The store returns `undefined` before the first presentation and after disposal.

```ts
const { getSnapshot, subscribe } = session.presented;
const stop = subscribe(map => {
  // Called immediately and after each display change. Hide the marker if there is no point.
  const point = map?.project([139.767, 35.681]);
  marker.hidden = !point;
  if (point) marker.style.transform = `translate(${point[0]}px, ${point[1]}px)`;
});

function locationAt(x: number, y: number) {
  return getSnapshot()?.unproject([x, y]);
}
// Call stop() in component cleanup.
```

Coordinates are CSS pixels from the top left of the displayed image. Size the image's CSS box
to `view.width` × `view.height`. The camera accounts for pixel ratio, cropped margin, bearing,
zoom limits and the active projection. Mercator preserves explicit longitude wraps.
An offscreen position can have valid coordinates. Hidden globe points and pixels beyond the globe
return `null`. For a frame with an explicit CRS, `screenToCrs` and `crsToScreen` use CRS units
instead, like `project` and `unproject` of `ProjectedRenderer`.

The displayed map also has the `attributions` and `isLoading` of its frame. Use them for a credit line
that matches the picture and for a loading indicator. See [source attribution](#source-attribution) before
inserting the HTML. `isLoading` stays true after a failed download.

React can read `useSyncExternalStore(subscribe, getSnapshot)`. In Svelte, bind
`const presented = session.presented` and read `$presented` in markup.

#### Pick displayed features

Set `queryable: true` when creating the session to enable `queryRenderedFeatures`.
Wasm and Node support **circle, fill, line and symbol layers**. Pass a point or two opposite
corners in the same CSS pixels as `project` and `unproject`. Omit the geometry
to query the viewport.

```ts
const session = createMapSession({ queryable: true });
// Submit, render and present as above. Read the current snapshot for each click.
function pick(x: number, y: number) {
  const map = session.presented.getSnapshot();
  return map?.queryRenderedFeatures([x, y], {
    layers: ['districts', 'roads', 'places', { scope: 'search', id: 'dots' }],
  }).features[0];
}

const result = session.presented.getSnapshot()?.queryRenderedFeatures([[10, 20], [90, 80]], {
  filter: ['==', ['get', 'kind'], 'station'],
});
```

Results contain `revision`, `sequence` and `features` in topmost-first order. Each hit
has a `key` for its occurrence in the result. Repeated world copies collapse, while
different layers and tile fragments remain distinct. For selection use the optional
`scope`, local `source`, optional `sourceLayer` and `id` together. Anonymous hits have
no `id`. Query filters can use properties, IDs, geometry and tile zoom. MVT filters
use the wire ID and the result uses the promoted ID when configured.

Use `hit.layer.type` to distinguish circles, fills, lines and symbols. Picking accounts for circle
radius and stroke, fill holes and paint translation. A box crossing a polygon
edge can hit it even if all corners lie outside. A box inside a hole misses.
Setting `fill-opacity` or `line-opacity` to zero keeps the geometry selectable.

Lines use the GL JS query rule. The selectable area follows the offset and
translated centerline with round ends and joins for every cap and join style.
It includes the spaces between dashes and the gap in a double line. For example,
a 6 px line can be picked less than 3 px beyond a butt cap. Exact tangency misses.

Symbols use the padded collision boxes of placed icons and text, including
the circles along a line label. A label hidden by a collision misses. An
icon and its text return one feature per layer, even when a box covers both.
During a fade, picking follows the current placement immediately. A new
label can be picked as it fades in and a displaced label stops taking hits.

The returned `geometry` uses tile precision before paint translation, offset or
rounding. It can be a `Point`, `MultiPoint`, `LineString`, `MultiLineString`,
`Polygon` or `MultiPolygon`. A polygon drawn with a line layer keeps its polygon
geometry.

Subscribe to `session.presented` to recompute hover at a stationary pointer. After
replacement or disposal, a saved map can still project coordinates. Querying its
expired feature index throws. A throwing draw leaves the previous index active.
The default session skips indexing. Enabling it retains all attributes of vector
source layers used by circles, fills, lines or symbols and records geometry for each outstanding frame.

### Drawing variants of a style

A `MapRenderer` makes independent images of one style. To draw variants of it, read `global-state` in paint
properties, layout properties or filters, and pass `globalState` to each render. Tiles are reused.

```ts
const renderer = await MapRenderer.init({
  ...style,
  state: { building: { default: '#ddd' } },
  layers: style.layers.map((layer) => layer.id === 'building' && layer.type === 'fill'
    ? { ...layer, paint: { ...layer.paint, 'fill-color': ['global-state', 'building'] } }
    : layer),
});
await renderer.renderView(view, { globalState: { building: '#c96' } });
await renderer.renderView(view, { globalState: { building: '#69c' } });
```

For other changes, such as different layers or sources, create another renderer. For a map on screen, use
a [session](#declarative-map-sessions): it accepts a new style at any time, draws while resources load and
animates changes.

### Keep an overlay across base style changes

Give each fragment a stable, nonempty `scope`. The base and every overlay may reuse the
same source, layer and feature IDs, and the same global state keys.

```ts
import { createMapSession, type MapOverlay } from '@ml2d/render';

const session = createMapSession();
const pins: MapOverlay = {
  scope: 'search',
  beforeId: 'road-labels',
  style: {
    sources: { points: { type: 'geojson', data: {
      type: 'Feature', id: 42, properties: {},
      geometry: { type: 'Point', coordinates: [139.767, 35.681] },
    } } },
    state: { color: { default: '#0077bb' } },
    layers: [{
      id: 'dots', source: 'points', type: 'circle',
      paint: { 'circle-color': ['case', ['boolean', ['feature-state', 'selected'], false],
        '#ff5522', ['global-state', 'color']] },
    }],
  },
  featureState: [{ source: 'points', id: 42, state: { selected: true } }],
};

await session.submit({ style, view, overlays: [pins] });
await session.submit({ style: nightStyle, view, overlays: [pins] });
await session.submit({ style: nightStyle, view }); // Remove the overlay and its state.
```

- `beforeId` names a base layer, or `slot` names an anchor defined on `MapSnapshot.slots`
  (a base layer ID or a list of candidate IDs tried in order). Specify either `slot` or
  `beforeId`, not both. Fragments at the same resolved anchor follow array order. A missing
  slot or anchor moves the fragment to the end until it returns.
- By default a layer refers only to local sources and local `ref` parents. Pass
  `baseSources: ['openmaptiles']` to let overlay layers read declared base sources without
  copying them (names cannot collide with local sources, and `overlay.featureState` remains
  scoped). A missing local or declared base source suspends its layers with diagnostics until
  the source appears. Duplicate scopes always reject the update. Duplicate local layer IDs and
  invalid expressions reject it by default. Editors can
  [recover individual overlays](#keep-valid-overlays-while-editing-a-style).
- Top-level overrides affect the base. Each overlay has its own `globalState` and
  `featureState`. Omitting a global override restores the local default.
  All fragments share the base projection, glyphs, sprites and
  [runtime image names](#declare-runtime-images).

### Rendering methods

Each one fetches what it needs and resolves to a `RenderedImage` of all the style's layers. One renderer can mix views, methods and CRSs, even concurrently, and they share fetched resources.

| Method | Area drawn |
|---|---|
| `renderView({ center, zoom, bearing?, width, height })` | A Web Mercator camera. Zoom levels are GL JS's: at zoom 0 the world is 512 CSS px wide. |
| `renderTile({ z, x, y, tileSize? })` | An XYZ tile of the Web Mercator grid. `tileSize` defaults to 256. Labels are placed so that tiles join (see below). |
| `render({ bbox, size })` | A lng/lat box `[west, south, east, north]`, fitted so that its long side is `size` px. `west > east` crosses the antimeridian. |
| `projected(crs).renderView({ center, zoom, bearing?, width, height })` | A camera in the CRS, with the same arguments as the Mercator `renderView`. `center` is lng/lat. `bearing` is the angle clockwise from the CRS's y axis of the direction that is up, so at 0 the y axis is up. Zoom levels are those of GL JS with the CRS registered by `addProjection`: at zoom 0, tile 0/0/0 of the grid is 512 CSS px wide. A `center` outside the CRS's domain throws a `RangeError`. |
| `projected(crs).render({ bbox, size })` | A box `[minX, minY, maxX, maxY]` in CRS units (degrees for longlat), y axis up, fitted so that its long side is `size` px. For a rotated view, use `renderView`. |
| `projected(crs).renderTile({ z, x, y, tileSize? })` | A tile of the CRS's grid. Labels are placed so that tiles join (see below). |

All of them also accept two options:

- `pixelRatio` (default 1): the output has CSS px × `pixelRatio` pixels. `@ml2d/render` draws at most 2^29 − 1 pixels, about 23170 × 23170. Projected views are limited to 16384 pixels on each side, margin included.
- `margin` (default 0): extra CSS px drawn on every side and then cropped, so that labels near the edge are placed as in a larger map. `renderTile` does not need it.

The `renderTile` methods place labels so that tiles rendered separately join, like MapLibre Native's tile mode: a point label crossing a tile border is drawn whole in both tiles or in neither. Point labels crossing a border are placed first, from the vector tiles' buffers, the same way in both tiles; `symbol-placement: line` labels and `symbol-avoid-edges` labels stay inside the tile, and `line-center` labels may be cut at the border. Each tile then needs only the vector tiles under it, as long as their buffers hold the point labels reaching into it (Planetiler's OpenMapTiles profile keeps 64–256 px for POIs and places). The other methods place labels for the image alone, as MapLibre GL JS does, so labels near a tile's border may differ from `renderView` of the same area.

For a static file, `renderEncoded(target, format, options?)` accepts the same tile, camera or box and per-render options on both `renderer` and `renderer.projected(crs)`. It returns a `Promise<Uint8Array>` containing the file. In Wasm, only the encoded output crosses into JavaScript.

```ts
const png = await renderer.renderEncoded({ z: 5, x: 28, y: 12 }, 'png');
const webp = await renderer.renderEncoded({ z: 5, x: 28, y: 12 }, { webp: 80 });
const jpeg = await renderer.renderEncoded({ bbox: [139, 35, 140, 36], size: 1024 }, { jpeg: 85 });
```

The available formats are `'png'`, `'webp'`, `{ webp: 80 }` and `{ jpeg: quality }`. Use the image methods below when you need attribution entries, editable pixels or multiple formats from a single draw.

A `RenderedImage` has:

- `width` and `height`.
- `data`: row-major RGBA pixels in a `Uint8ClampedArray`.
- `attributions` holds individual `{ source, html }` entries for this image. A session overlay also supplies its `scope`.
- `toPng()` and `toWebp()` return a lossless PNG or WebP (VP8L). Both preserve RGB values even in fully transparent pixels. Opaque PNGs use RGB.
- `toWebp(quality)` returns a lossy WebP (VP8) with exact alpha. The encoder rounds and clamps finite quality values to 0–100. Quality follows libwebp's scale. Even `toWebp(100)` subsamples color, so use `toWebp()` or `toPng()` for elevation data.
- `toJpeg(quality)`: a promise of a JPEG. `quality` is 1–100, chroma is subsampled 4:2:0, and transparent pixels become black.

Encoding runs inside WASM or on the thread pool in `@ml2d/render-node`. Don't modify `data` until an encoder's promise resolves.

### Source attribution

```ts
for (const { source, html } of image.attributions) {
  console.log(source, html);
}
```

The renderer reads `attribution` from vector, raster, raster-dem and GeoJSON sources. A style value takes precedence over TileJSON, including an empty string. Blank credits are omitted. The list follows the first visible layer of each source. Two sources with identical text keep separate entries.

Visibility depends on zoom and layout visibility. A layer can contribute a credit even when all its features are filtered out or its tiles are still loading. Each image keeps its own list. The host decides how to display it. Treat the original HTML as untrusted and sanitize it before inserting it into a page.

### renderer.projected(crs)

Returns a `ProjectedRenderer` that draws in `crs`. The original renderer is unchanged. `crs` has the same shape as a CRS registered with MapLibre GL JS's `addProjection`:

- `projjson`: the CRS as PROJJSON. `render` of a box needs nothing else.
- `tileMatrixSet`: required by `renderTile`, `getTile` and `renderView`. A CRS has no tile grid of its own, so tiles and zoom levels mean nothing without one. Either form works:
  - `{ origin: [minX, maxY], extentAtZoom0 }`, MapLibre GL JS's grid (`addProjection`). Tile 0/0/0 is a square of side `extentAtZoom0` whose top-left corner is `origin`. Each zoom level splits every tile into four. x grows to the east and y to the south.
  - An [OGC 2D TileMatrixSet](https://docs.ogc.org/is/17-083r4/17-083r4.html) (2.0, JSON), such as `WorldCRS84Quad` or a national grid with its own scales. `z` is an index of its `tileMatrices`, and `x`/`y` range over each level's `matrixWidth`/`matrixHeight`. `pointOfOrigin` is in the CRS's axis order (from `orderedAxes` when it says Lat/Lon or N/E, else from the PROJJSON), and `cornerOfOrigin: "bottomLeft"` counts rows up. Tiles that are not square render `tileSize` wide. `variableMatrixWidths` are not supported. GL JS's `addProjection` takes only the first form, so tiles from `getTile` that GL JS reads with `toStyle`'s style must be cut on that grid (`getTile` itself works with either form).

  Which to use: the first when the tiles are shown by MapLibre GL JS (pass the `tileMatrixSet` given to `addProjection`), with no limit on zoom levels. An OGC set for a published grid (a TileMatrixSet registry, an OGC API - Tiles server, a national grid), or for one the first cannot describe: scales not halved at each level, tiles not square or not 2^z × 2^z, a fixed list of levels. A GL JS grid is also the OGC set whose level z has 512 × 512 px tiles, `cellSize` = `extentAtZoom0 / 512 / 2^z` and 2^z × 2^z tiles from `origin`.

- `name`: the CRS's name in GL JS, required by `toStyle` only.

Projected renders pick a zoom level from CRS units per CSS px, read on EPSG:3857's scale at the equator (the idea behind OGC scale denominators; for longlat, 360° is one trip around the world). That zoom drives style evaluation and source tile selection. It does not depend on position, so tiles of one grid zoom line up at their edges. At high latitudes the zoom is higher than a Mercator map of the same ground resolution would use. It is not the grid zoom given to `renderView`: the two agree only when `extentAtZoom0` (or the width of a tile of an OGC set's first level) is the width of EPSG:3857's world (about 40,075 km, or 360° for longlat).

Besides `renderView`, `render` and `renderTile`, it has two methods for MapLibre GL JS:

#### getTile({ source, z, x, y })

Returns the data of one style source, reprojected into a tile of the grid, as a `Promise<Uint8Array>` that GL JS reads directly. It is data, not a picture: style layers and filters are not applied. Source data is fetched at the zoom the tile would have if drawn at 512 CSS px.

| Source | Result |
|---|---|
| vector / geojson | An MVT tile with extent 4096 and a buffer of 128 units. All layers, features and properties are kept. A GeoJSON source's layer is named after the source. |
| raster / image | A 512 px PNG, drawn as a raster layer with default paint. Image sources become tiles too. |
| raster-dem | A 512 px PNG of each pixel's elevation, bilinearly interpolated from the source DEM and encoded as `terrarium`. |

How vector data is reprojected:

- Polygons cut at source tile edges are merged with their fragments that have the same properties, and only then projected. Source tile boundaries leave no seams. IDs are kept only when all fragments share one.
- Lines stay split at source tile boundaries.
- Anything outside the projection's domain is removed (for example the far side of the globe in a geostationary view). Lines stop at the edge of the domain, and polygons are closed along it.

#### toStyle({ tiles })

Returns the style given to `init`, rewritten so that GL JS can draw it in CRS `crs.name` from `getTile`'s tiles.

- `tiles(sourceId)` returns the URL template of each source's tiles (`{z}/{x}/{y}` of the CRS's grid).
- vector and geojson sources become vector sources. raster and image sources become raster sources. raster-dem sources become terrarium raster-dem sources. All use 512 px tiles.
- Layers of GeoJSON sources get a `source-layer`.
- Other layers, fill-extrusion included, are kept. Layers of video sources are removed.

GL JS evaluates the style at its own zoom on the projected grid, and hillshade slopes come from the tile's zoom. Zoom-dependent styling may therefore look slightly different from ml2drender's own renders.

## Projected coordinate reference systems

CRSs are given as PROJJSON (`GeographicCRS` or `ProjectedCRS`, or a `BoundCRS` or `CompoundCRS` of one, whose datum shift and vertical part are ignored). PROJ strings and WKT are not accepted. You can get PROJJSON from `projinfo -o PROJJSON -q EPSG:32654`, for example.

- **Supported methods:** longlat, Transverse Mercator (UTM, national grids), Mercator (variants A, B and C, plus Web Mercator), Lambert Conformal Conic (also the variants for Belgium and Michigan), Albers Equal Area, Equidistant Conic, Polar and Oblique Stereographic, Hotine Oblique Mercator (variants A and B), Krovak, Colombia Urban, Guam Projection (EPSG 9831), Lambert Azimuthal Equal Area, Azimuthal Equidistant, Lambert Cylindrical Equal Area, Equidistant Cylindrical, Cassini-Soldner, American Polyconic, Orthographic, Equal Earth, Mollweide, Robinson, Sinusoidal, Natural Earth, Winkel Tripel, Aitoff, Hammer, Eckert IV and VI, Miller Cylindrical, Gnomonic, Vertical Perspective and Geostationary Satellite (geos), including EPSG's spherical variants. Any ellipsoid, linear unit (e.g. US survey feet) and prime meridian works. A geographic CRS must use degrees from Greenwich. The reference tests use PROJ coordinates. Cassini-Soldner follows EPSG's series (within 0.2 mm of PROJ 1° from the central meridian).
- **Coordinates are always (east, north)**, whatever the axes of the CRS, so that north is up. For a CRS that counts to the south or west, such as South Africa's Lo zones (EPSG:2046–2055) and Krovak (EPSG:5513), negate its coordinates.
- Belgium's variant follows EPSG's definition, which PROJ simplifies (745 m apart).
- For a world map, generate the CRS with `projinfo -q -o PROJJSON '+proj=eck4 +lon_0=0 +datum=WGS84 +type=crs'`. Other options include `eck6`, `aitoff` and `hammer`. Hammer supports the standard parameters (`W=0.5`, `M=1`).
- Gnomonic (`gnom`) uses geodesic scale on ellipsoids and the central projection on spheres. Vertical Perspective (EPSG method 9838) follows PROJ's spherical `nsper` model with a positive viewpoint height in metres and zero height of the topocentric origin. For example, `projinfo -q -o PROJJSON '+proj=nsper +lat_0=35 +lon_0=140 +h=35785831 +datum=WGS84 +type=crs'` centers the view on Japan.
- **TODO, not supported yet:**
  - Modified Azimuthal Equidistant (EPSG 9832).
  - Other EPSG variants: Lambert Conic Near-Conformal (EPSG 9817), Krovak Modified (EPSG 1042, 1043), Hyperbolic Cassini-Soldner (EPSG 9833), Local Orthographic (EPSG 1130), Transverse Mercator Zoned Grid System (EPSG 9824).
  - National and local methods: New Zealand Map Grid (EPSG 9811), Laborde Oblique Mercator (EPSG 9813) and Tunisia Mining Grid (EPSG 9816).
  - Interrupted projections such as Interrupted Goode Homolosine.
  - Other PROJ methods not listed above, such as Bonne, Van der Grinten and Eckert I, II, III and V.
  - Geographic CRSs with a prime meridian other than Greenwich or angles in units other than degrees.
  - Exact Cassini-Soldner (as PROJ 9) in place of EPSG's series.
- **No datum transformations.** Style coordinates (WGS84) are projected as if they were lng/lat on the CRS's ellipsoid.
- **Axis order:** always easting first, then northing (longitude, latitude), whatever the CRS's declared axis order.
- **How layers are drawn:** background, fill, line, circle, heatmap and symbol layers are drawn from projected vertices directly into the output. Pixel lengths such as line widths, circle radii and text sizes stay constant on screen. raster, hillshade and color-relief layers read their Web Mercator tiles at the position of each output pixel. Areas outside the projection's domain are transparent.

## Other bindings

The core is a plain Rust crate with no I/O, so it can be wrapped for other hosts. Each host runs the same loop: ask the renderer what it `needs`, fetch it, `provide` the bytes, repeat until nothing is needed, then `render`.

- **Browser tests of MapLibre GL JS apps:** [`@ml2d/testing`](https://github.com/MIERUNE/ml2drender/tree/main/packages/testing#readme) runs Playwright and Vitest tests without WebGL, and paints the map with ml2drender. Not published yet.
- **Node.js (Node-API):** [`@ml2d/render-node`](https://github.com/MIERUNE/ml2drender/tree/main/packages/ml2drender-node#readme), from [`crates/napi`](https://github.com/Kanahiro/ml2drender/tree/main/crates/napi).
- **Python:** [`ml2drender` on PyPI](https://github.com/Kanahiro/ml2drender/tree/main/crates/python#readme), from [`crates/python`](https://github.com/Kanahiro/ml2drender/tree/main/crates/python) (PyO3, abi3).
- **Swift (iOS / macOS, experimental):** the [Swift package](#installation) (`Package.swift` at the root, with the XCFramework attached to the release), from [`crates/apple`](https://github.com/Kanahiro/ml2drender/tree/main/crates/apple) (a C ABI over the core).
- **Rust:** the `ml2d-render` crate in [`crates/core`](https://github.com/MIERUNE/ml2drender/tree/main/crates/core) (not on crates.io). `Renderer::new(style, View::tile(z, x, y, 256))`, then `needs()` / `provide()` / `render()`.

### Editing layers in Rust

Both `Renderer::new` and `Renderer::from_style` support layer edits. A batch affects only that
renderer, even when other renderers share the same `CompiledStyle`. The renderer keeps its
camera, feature state and unrelated buckets.

```rust
use ml2d_render::LayerEdit;
use serde_json::json;

renderer.apply_layer_edits([
    LayerEdit::Layout { id: "roads", property: "visibility", value: json!("visible") },
    LayerEdit::Paint { id: "roads", property: "line-color", value: json!("#3274ab") },
    LayerEdit::Filter { id: "roads", filter: json!(["==", ["get", "class"], "primary"]) },
    LayerEdit::ZoomRange { id: "labels", min: Some(6.0), max: None },
])?;
```

Operations run in order. The last assignment to a field wins. Each changed layer compiles
once from its final declaration. If the batch returns an error, no edits take effect.
For one change, use `set_layout_property`, `set_paint_property`, `set_filter` or `set_layer_zoom_range`.

Use JSON null to clear a filter or restore a layout or paint default. Zoom bounds are inclusive at the
lower end and exclusive at the upper end. Pass `None` to remove a bound (unlike MapLibre GL JS
`setLayerZoomRange`, where `null` leaves the bound unchanged). After editing,
check `needs()` and supply missing resources before rendering. Changing `text-field` can require
additional glyphs. Vector tiles initially keep only attributes the style uses. If an edit needs
a discarded attribute, the renderer requests that source's tiles again. The host can serve these
requests from a byte cache. Edits take effect immediately in `render()`. Frames from `render_frame_ms` with a
clock follow the style's paint transitions.

### Updating individual GeoJSON features in Rust

For an inline GeoJSON `FeatureCollection` with stable, unique IDs, pass
complete replacement features and the IDs to remove. For example, move
vehicle 7 and remove vehicle 8 in one update.

```rust
let vehicle = serde_json::json!({
    "type": "Feature", "id": 7, "properties": {"color": "blue"},
    "geometry": {"type": "Point", "coordinates": [139.76, 35.68]}
});
renderer.update_geojson("vehicles", &[vehicle], &[serde_json::json!(8)])?;
```

Removals run first. Replacements keep their original drawing order. New IDs
and IDs removed and reinserted in the same update go to the end. Feature
state remains associated with its ID until cleared. IDs may be strings or
safe integers. The string `"7"` and the number `7` name the same feature.
The source can use `promoteId`. Clustering, source filters, generated IDs
and URL data require rebuilding the source.

The Rust method `apply_layer_edits_json` also accepts one
`{"type":"update-geojson","id":"vehicles","remove":[8]}` entry per source
alongside layer edits. Both `remove` and `upsert` are optional arrays.
A rejected batch leaves the data and style unchanged. Check `needs()` again
before rendering if a new feature may require glyphs or other resources.

### Changing images in Rust

Use `renderer.add_image(name, bytes, pixel_ratio, sdf)?` to register a PNG, JPEG
or WebP for patterns, icons and image expressions. Supply a new name and a finite,
positive pixel ratio. To replace a registered image, call `renderer.remove_image(name)?`
and register the new image. Removal is limited to images added by the caller.

`renderer.sync_images_json(base, json, bytes)?` applies an atomic batch.
Use base zero for a full replacement or the last returned revision for a patch.
A zero result requests a fresh full replacement. The [method documentation](crates/core/src/sprite.rs)
describes the metadata and binary payload.

The renderer retains registered images when the pixel ratio changes or a replacement
style uses the same sprite sources. Changing those sources clears the registrations.
Check `needs()` again before drawing.

### Replacing a style in Rust

Use `renderer.set_style(json)?` for a JSON string or `renderer.set_compiled_style(&compiled)`
for a shared `CompiledStyle`. Both keep the camera, map options and runtime global state.
Feature state survives for sources with the same ID and type. A failed parse leaves the
renderer unchanged.

Call `needs()` again after replacement. The renderer can reuse tiles with enough decoded
attributes, resolved TileJSON, image textures, sprites and fonts. It rebuilds layer buckets
and clears fades so that the first frame uses the replacement style. If the last frame came from
`render_frame_ms` with a clock, layers that keep their ID, type and source transition to their new paint,
as with `set_global_state`.

## Style fonts

The optional Cargo feature `font-faces` renders TTF, OTF and WOFF2 files declared
in a style. Native and WebAssembly builds use the supplied files without requiring
installed fonts or a canvas. For example, a style can declare a Latin font and a Hebrew subset.

```json
{
  "font-faces": {
    "Labels": [
      {"url": "https://example.com/hebrew.woff2", "unicode-range": ["U+0590-05FF"]},
      {"url": "https://example.com/latin.ttf", "unicode-range": ["U+0000-024F"]}
    ]
  }
}
```

Use `"text-font": ["Labels"]` in the symbol layout. The usual `needs()` and
`provide()` loop loads files on demand. The renderer tries the next declared file
if a file fails or lacks a character, then the style's `glyphs` PBF endpoint if set.
The default build uses PBF glyphs only. To opt in, build from source.

```sh
cargo build --release --locked -p ml2d-cli --features font-faces
cargo build --locked -p ml2d-wasm --target wasm32-unknown-unknown --profile wasm --features font-faces
```

The `word-breaks` feature adds a dictionary that wraps long labels in Thai, Lao, Khmer and Burmese between words. The
Python package and `@ml2d/render-node` have it by default. In the Swift package and the CLI, `font-faces` turns it on
too. The Wasm module asks the host's `Intl.Segmenter` instead.

For the JS package pass the compiled module to `MapRenderer.init(style, {wasm})`.
Shaping runs per grapheme cluster. Full-run shaping, system font lookup and
`localIdeographFontFamily` are outside this feature.

Hosts that already rasterize text can also pass a snapshot of horizontal
glyphs in the same `font-faces` build. In JS use
`MapRenderer.init(style, {wasm, localGlyphs})` with an array of
`{stack, text, metrics, data}` records. In Rust populate `LocalGlyphs` with
`insert`, or draw entries from a font with `LocalFont` and `insert_from_font`,
and call `CompiledStyle::compile_with_local_glyphs`. Both interfaces
copy the input.

## Conformance

The render-test CLI enables `cpu-extrusion` on native and Wasm targets so that the same building fixtures stay covered. Standard library and binding builds skip that layer.

The [MapLibre GL JS render tests](https://github.com/maplibre/maplibre-gl-js/tree/main/test/integration/render) are run with GL JS's own comparison: pixelmatch, with each test's tolerances.

| Suite | Result |
|---|---|
| GL JS render tests, default build (1489 applicable) | 1474 pass / 15 fail (99.0%) |
| GL JS render tests with `font-faces` (1493 applicable) | 1484 pass / 9 fail (99.4%) |
| Projected view snapshots | 11 pass / 0 fail (100%) |

GL JS render tests use GL JS's text edge width and line breaks (Rust `LineBreaking::GlJs`), unlike the default line breaks. Projected view snapshots have no GL JS reference and use the sharper `TextQuality::Sharp` (Rust `Renderer::set_text_quality`).

[ml-style-vm](https://github.com/MIERUNE/ml-style-vm) runs the MapLibre Style Spec expression tests.

If you already have the GL JS fixtures, `python3 scripts/fetch-real-world.py` adds the six real-world tile sets and `python3 scripts/fetch-font-faces.py` installs the Noto and Arimo files used by the font tests.

The runner replays untimed camera, state, inline style, paint, layout, filter and
layer zoom range updates on one renderer. It can also replay changes to
layers, sources and local PNG images. The runner draws the initial view
before live edits. An idle wait settles pending resource loads. Before the
first frame, an empty map can load a local style or add a source and its
matching layer. A single PNG can also be supplied with density and SDF options.

The pnpm render commands prepare MLT tiles automatically. Before running the CLI
directly, run
`node scripts/prepare-mlt.mjs` after installing dependencies and fetching fixtures.

The CLI includes 12 static terrain fixtures where the surface stays level. Nine set
terrain exaggeration to zero and three use a zoom below the elevation source's
minimum. These cases cover circles, hillshading, image wrapping and tile clipping.

To reproduce the native CI run with the five extra local glyph comparisons, prepare
the pinned fonts once after fetching fixtures. The download uses `curl` and `ar`.

```sh
uv run scripts/prepare-ideograph-fonts.py --download
ML2D_IDEOGRAPHS=1 ML2D_VERIFY_REUSE=1 cargo run --release --locked -p ml2d-cli --features font-faces -- render-tests
```

Known gaps include the following.

- History-dependent placement (`prevAnchor`, CrossTileSymbolIndex). Single still images cannot reproduce it.
- Locale-sensitive collation, and `number-format` in locales other than en-US.
- Sub-pixel rounding of the GPU the reference images were drawn with (SwiftShader snaps vertices to 1/16 px). It moves a pixel row or texel in a few tests.

## Architecture

```text
 host (JS / Node-API / Python)              core::Renderer (sans-IO Rust)
 ─────────────────────────────              ─────────────────────────────
 style + view ─────────────────────────────▶ style · expressions
                ◀───────────── needs(): URLs   sources: MVT · GeoJSON · images · sprites
 fetch                                         symbols: shaping · placement
 provide(url, bytes) ──────────────────────▶   projection · reprojection
                ◀──────────── render(): RGBA   software GL rasterizer
                ◀─────── export_tile(): MVT/PNG
```

- [`crates/core`](https://github.com/Kanahiro/ml2drender/tree/main/crates/core) is a Rust library with no network, files, async, threads or clocks (sans-IO). It reports the URLs it needs through `needs()` and works on the bytes the host passes to `provide()`. What it needs becomes known step by step: tiles first, then the text they contain, then the glyph ranges for that text.
- [`crates/projection`](https://github.com/Kanahiro/ml2drender/tree/main/crates/projection) is the internal Rust crate `ml2d-projection`. It parses PROJJSON and projects coordinates without a renderer or style. The globe camera, tile selection, clipping and raster warping stay in `crates/core`.
- [`crates/wasm`](https://github.com/Kanahiro/ml2drender/tree/main/crates/wasm) exposes the core through a plain C ABI, without wasm-bindgen.
- [`packages/ml2drender`](https://github.com/Kanahiro/ml2drender/blob/main/packages/ml2drender/src/index.ts) hides WASM memory handling and the fetch loop behind the TypeScript API.

The renderer does not imitate the GPU pipeline. It ports MapLibre's bucket building, shader math and quantization, and rasterizes with the same rules as GL.

## Development

The [documentation index](docs/README.md) links to design proposals, rendering measurements, and scripts for reproducing map session and style integration experiments.

```sh
pnpm install
pnpm build:wasm        # WASM → packages/ml2drender/wasm/
pnpm demo              # starts the demo (examples/browser)
pnpm test              # Rust unit tests
pnpm typecheck         # TypeScript type checks, including the API type tests
pnpm lint              # rustfmt, clippy and Ruff
pnpm fixtures          # fetches the upstream test data (first time only, about 160 MB)
pnpm test:render       # render tests → target/test-report/render/
rustup target add wasm32-wasip1  # once, for the WASM render suite
pnpm test:render:wasm  # SIMD render tests → target/test-report/wasm/render/
pnpm build:native      # Node-API addon → packages/ml2drender-node/native/
pnpm test:node         # Node-API addon tests
pnpm test:testing      # @ml2d/testing against software WebGL (after pnpm build:wasm)
pnpm test:python       # Python binding tests (uses uv)
pnpm build:apple       # Swift package's XCFramework → crates/apple/ (then swift test --package-path crates/apple on macOS)
pnpm build:docs        # API reference (TypeDoc) → target/docs/
pnpm bench base=<dir> head=.   # compares WASM performance between two checkouts
```

The default WASM benchmark includes the six GL JS real-world maps. Run just
these cases with `pnpm bench base=../base head=. --filter real-world --paired --thread-cpu`.
The default view benchmark retains styles, sprites and glyphs and reloads tiles.
It uses the same glyph substitutions as the other street benchmarks.
The default build draws no buildings, so their cases are skipped unless every
variant also names a module built with `--features cpu-extrusion`:
`<name>=<dir>:<wasm>:<extrusion wasm>` (an empty `<wasm>` means the default path).

`node scripts/compare-wasm.ts before.wasm after.wasm` compares RGBA between
two builds. It replays untimed camera and state updates on one renderer per
build and compares each wait, including intermediate views. The last view of
each case is also drawn rotated, on a globe and in four map projections, and
generated styles are redrawn while the state of a few features changes.
Views that both builds reject with the same error are counted as `unsupported`.
Cases run in parallel, by default on half of the CPU cores and at most six.
Set `--jobs 2` to use less memory, and `--filter 'real-world/|redraw/'` to
narrow the run.
The GL JS reference images are checked separately by `pnpm test:render`.

CI sets `ML2D_VERIFY_REUSE=1` for both native runs. Each in-scope case draws
the same view twice on one renderer. A change in any RGBA byte fails the run,
including for cases with a known difference from GL JS. Add a case substring
to reproduce a failure, for example `ML2D_VERIFY_REUSE=1 pnpm test:render filter/bearing`.

The `wasm-render` job runs the same Rust CLI and quality checks with SIMD
under Node's WASI runtime. It always checks renderer reuse. Run
`pnpm test:render:wasm filter/bearing` for one case. The `wasm-render-report`
artifact contains the reports and diagnostic images. On main the job
repeats the suite with a build without SIMD. The separate
`pnpm test:parity` exercises the published JavaScript API.

The `test-summary` artifact includes the per-case verdicts and hashes in
`results.json` and the two render times in `reuse.json`. The times are wall
microseconds spent inside `render()`, excluding fixture loading and image
comparison. Use these single samples to find expensive cases and confirm
performance changes with repeated benchmarks.

All crates are named `ml2d-*`. The renderer is `ml2d-render`, in `crates/core`, and its Rust path is `ml2d_render`. The product keeps the name ml2drender, as do the CLI binary, the Python and Swift packages and the Wasm file `ml2drender_wasm.wasm`.

All npm packages use the `@ml2d` scope. The two renderer packages keep the directories `packages/ml2drender` and `packages/ml2drender-node`, because benchmarks compare checkouts by these paths and the upstream repository shares them.

```text
crates/core/               rendering engine (sans-IO)
crates/projection/         PROJJSON parsing and coordinate transforms (ml2d-projection)
crates/png/                PNG codec for RGBA8 maps (ml2d-png)
crates/webp/               lossy and lossless WebP codec for RGBA8 maps (ml2d-webp)
crates/wasm/               C ABI for WebAssembly
crates/napi/               Node-API addon
crates/python/             Python extension
crates/apple/              Swift package and its C ABI (iOS, macOS)
crates/cli/                test runner and native checks
packages/ml2drender/       JavaScript API (WebAssembly), @ml2d/render
packages/ml2drender-node/  Node-API addon package, @ml2d/render-node
packages/projection/       EPSG definitions, @ml2d/projection (not published yet)
packages/testing/          browser tests of MapLibre GL JS apps, @ml2d/testing (not published yet)
examples/browser/          demo (Vite + MapLibre GL JS)
packages/react/            React components for interactive maps (not published yet)
packages/svelte/           Svelte 5 components for interactive maps (not published yet)
examples/react/            page using the React components
examples/svelte/           page using the Svelte components
examples/places/           one application in both, with browser tests
```

You need Node.js (version in `.node-version`), pnpm (version in `packageManager`), Rust via rustup (version in `rust-toolchain.toml`), and uv for Python. CI (`.github/workflows/build.yml`) builds and tests every package on Linux, macOS and Windows. To release, bump the version, merge, and run the `Release` workflow (`release.yml`) on `main`: on Apple silicon macOS (the XCFramework is byte-identical to CI's only on the same host triple) it points `Package.swift` at the release's XCFramework and its checksum in a commit that only the tag `v<version>` holds, and makes a draft release. Publishing the draft runs `publish.yml`, which publishes to npm and PyPI and attaches CI's XCFramework to the release.

Design constraints and conventions are described in [AGENTS.md](https://github.com/Kanahiro/ml2drender/blob/main/AGENTS.md) (in Japanese). Issues and pull requests are welcome. A change to rendering should keep `pnpm test:render` results unchanged, or explain why they change.

ml2drender was written largely with AI coding agents, using the MapLibre GL JS implementation as the reference.

### Measuring frame tile reuse

Use a release build. The first command isolates tile lookups. The next three run the same test executable against an offline snapshot in the format used by `scripts/bench.ts --omt`. Set `ML2D_OMT` to the directory containing `styles/americana.json` and `cache/`. The final command compares two WASM builds and needs the full snapshot, including the Liberty, Bright and Positron styles and the Tokyo and Berlin resources.

```sh
cargo test --release -p ml2d-render frame_tile_lookup_cost -- --ignored --nocapture
export ML2D_OMT=/path/to/snapshot
ML2D_AA=1 cargo test --release -p ml2d-render frame_tile_pairs -- --ignored --nocapture
cargo test --release -p ml2d-render frame_tile_pairs -- --ignored --nocapture
ML2D_LABELS=1 cargo test --release -p ml2d-render frame_tile_pairs -- --ignored --nocapture
pnpm bench base=../base head=. --omt "$ML2D_OMT" --tiles 1 --filter americana --paired --thread-cpu --pixels
```

The native pairs use Tokyo z14 tiles x=14549–14556 and y=6449–6456. Each row is revisited before advancing. The two arms have independent renderers and alternate order per view and round. A/A enables sharing in both arms to estimate noise. A/B resolves tiles on every lookup in A and shares them by source in B. With `ML2D_LABELS=1`, both arms share tiles. A repeats glyph discovery and B skips it for symbol buckets built from previously prepared labels. Compare the median paired changes against A/A variation. The WASM command covers a different, cold-start workload.

The diagnostic round reports frame cache hits and how many labels were prepared while a matching symbol bucket existed. The latter counts opportunities only. Nine timed rounds check each sequence of resource requests and every RGBA buffer and report `needs()` and `render()` separately in milliseconds per 64 views, excluding file reads and `provide()`. The native clock measures thread CPU time on macOS and Linux and elapsed time elsewhere.

## License

[BSD-3-Clause](https://github.com/Kanahiro/ml2drender/blob/main/LICENSE). Much of the code is ported from MapLibre GL JS and the MapLibre Style Spec (BSD-3-Clause), and from @maplibre/geojson-vt, supercluster, kdbush, polylabel and vt-pbf (MIT / ISC). Their copyright notices and licenses are reproduced in [LICENSE](https://github.com/Kanahiro/ml2drender/blob/main/LICENSE). The test data fetched by `pnpm fixtures` is under its own licenses. The six real-world maps use [@mapbox/mvt-fixtures](https://github.com/mapbox/mvt-fixtures) with data from [OpenStreetMap contributors](https://www.openstreetmap.org/copyright). The CC0 and ODbL licenses are installed in `fixtures/render/real-world/`.
