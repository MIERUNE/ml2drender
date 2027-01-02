// The addon renders views of a style, loading what they need, and encodes the result, with the API of
// @ml2d/render (tests/parity.ts compares the two).
// Run: node tests/render.ts (after pnpm build:native)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import type { StyleSpecification } from '@maplibre/maplibre-gl-style-spec';
import { CompiledStyle, createMapSession, createMercatorMotion, fitMercatorBounds, type InitOptions, MapRenderer, transformMercatorView } from '../src/index.ts';
import { checkCamera } from '../../ml2drender/tests/camera.ts';
import { checkDownloads } from '../../ml2drender/tests/download-fuzz.ts';
import { checkResourceErrors } from '../../ml2drender/tests/resource-errors.ts';
import { checkProjectedSession } from '../../ml2drender/tests/projected-session.ts';
import { checkSession } from '../../ml2drender/tests/session.ts';
import { checkSourceFilters } from '../../ml2drender/tests/source-filters.ts';

await checkCamera(createMapSession(), transformMercatorView, fitMercatorBounds, createMercatorMotion);
await checkSession(createMapSession);
await checkProjectedSession(createMapSession({ queryable: true }), MapRenderer.init);
await checkDownloads(MapRenderer.init);
await checkResourceErrors(MapRenderer.init, createMapSession);
await checkSourceFilters({ init: MapRenderer.init, createMapSession });

const style: StyleSpecification = {
  version: 8,
  sources: { points: { type: 'geojson', data: 'test://points.geojson' } },
  layers: [
    { id: 'bg', type: 'background', paint: { 'background-color': '#ffffff' } },
    { id: 'points', type: 'circle', source: 'points', paint: { 'circle-color': '#ff0000' } },
  ],
};
const points = new TextEncoder().encode(JSON.stringify({
  type: 'FeatureCollection',
  features: [{ type: 'Feature', properties: {}, geometry: { type: 'Point', coordinates: [140, 37] } }],
}));

const view = { center: [140, 37] as [number, number], zoom: 4, width: 64, height: 32 };
const loaded: string[] = [];
const renderer = await MapRenderer.init(style, { loadResource: async (url) => {
  loaded.push(url);
  return points;
} });
const image = await renderer.renderView(view);
const rgba = image.data;
assert.deepEqual(loaded, ['test://points.geojson']);
assert.deepEqual([image.width, image.height, rgba.length], [64, 32, 64 * 32 * 4]);
const pixel = (x: number, y: number) => [...rgba.subarray((y * 64 + x) * 4, (y * 64 + x) * 4 + 4)];
assert.deepEqual(pixel(0, 0), [255, 255, 255, 255]);
assert.deepEqual(pixel(32, 16), [255, 0, 0, 255]);

assert.deepEqual([...(await image.toPng()).subarray(1, 4)], [0x50, 0x4e, 0x47]);
assert.equal(new TextDecoder().decode((await image.toWebp()).subarray(12, 16)), 'VP8L');
assert.equal(new TextDecoder().decode((await image.toWebp(0)).subarray(12, 16)), 'VP8 ');
await assert.rejects(image.toWebp(Infinity), RangeError);
assert.deepEqual([...(await image.toJpeg(80)).subarray(0, 2)], [0xff, 0xd8]);
// A JSON string is not a style.
await assert.rejects(MapRenderer.init(JSON.stringify(style) as any), /layers array/);
await assert.rejects(MapRenderer.init(style, { cache: { ttlMs: -1 } }), RangeError);

// A renderer keeps what it loaded, and overlapping renders of other views take turns.
const west = { ...view, center: [120, 37] as [number, number] };
const [moved, again] = await Promise.all([renderer.renderView(west), renderer.renderView(view)]);
assert.deepEqual(again.data, rgba);
assert.deepEqual([...moved.data.subarray((16 * 64 + 32) * 4, (16 * 64 + 32) * 4 + 4)], [255, 255, 255, 255]);
assert.deepEqual(loaded, ['test://points.geojson']);
// Cancel after the queued render starts, while the worker is checking a warm core.
{
  const controller = new AbortController();
  const pending = renderer.renderView(view, { signal: controller.signal });
  queueMicrotask(() => controller.abort());
  await assert.rejects(pending, { name: 'AbortError' });
  assert.deepEqual((await renderer.renderView(view)).data, rgba);
  assert.deepEqual(loaded, ['test://points.geojson']);
}

// With a TTL of 0, nothing is kept.
const fresh = await MapRenderer.init(style, { cache: { ttlMs: 0 }, loadResource: async (url) => (loaded.push(url), points) });
assert.deepEqual((await fresh.renderView(view)).data, rgba);
assert.deepEqual((await fresh.renderView(view)).data, rgba);
assert.equal(loaded.length, 3);

// A tile of the Web Mercator grid, and a longitude/latitude box: the point is at 140°E 37°N.
const tile = await renderer.renderTile({ z: 5, x: 28, y: 12 });
assert.deepEqual([tile.width, tile.height], [256, 256]);
assert.ok(tile.data.some((v, i) => i % 4 === 1 && v === 0), 'the circle is in tile 5/28/12');
assert.deepEqual((await renderer.renderTile({ z: 5, x: 28, y: 12, tileSize: 512, pixelRatio: 2 })).width, 1024);
await assert.rejects(renderer.renderTile({ z: 2, x: 4, y: 0 }), RangeError);
const box = await renderer.render({ bbox: [130, 32, 150, 42], size: 64 });
assert.equal(box.width, 64);
assert.deepEqual([...box.data.subarray((Math.floor(box.height / 2) * 64 + 32) * 4).subarray(0, 4)], [255, 0, 0, 255]);

// Tiles place labels so that they join: an icon crossing the right border of tile 2/1/1 (at 0°E) is placed
// before one 12 px inside the tile, which it hides, while a view of the same area places the inner one.
const sprite = await (await (await MapRenderer.init({ version: 8, sources: {}, layers: [{ id: 'b', type: 'background', paint: { 'background-color': '#f00' } }] }))
  .renderView({ center: [0, 0], zoom: 0, width: 16, height: 16 })).toPng();
const icon = (lng: number) => ({ type: 'Feature' as const, properties: {}, geometry: { type: 'Point' as const, coordinates: [lng, 40] } });
const icons = await MapRenderer.init({
  version: 8,
  sprite: 'test://sprite',
  sources: { g: { type: 'geojson', data: { type: 'FeatureCollection', features: [icon(-12 * 90 / 256), icon(0)] } } },
  layers: [{ id: 'bg', type: 'background', paint: { 'background-color': '#fff' } }, { id: 's', type: 'symbol', source: 'g', layout: { 'icon-image': 'dot' } }],
}, { loadResource: async (url) => url.endsWith('.json')
  ? new TextEncoder().encode(JSON.stringify({ dot: { x: 0, y: 0, width: 16, height: 16, pixelRatio: 1 } }))
  : url.endsWith('.png') ? sprite : null });
const red = ({ data }: { data: Uint8ClampedArray }) => data.filter((v, i) => i % 4 === 1 && v < 128).length;
const tileLat = Math.atan(Math.sinh(Math.PI * (1 - 2 * 1.5 / 4))) * 180 / Math.PI;
assert.equal(red(await icons.renderTile({ z: 2, x: 1, y: 1 })), 8 * 16, 'half of the border icon');
assert.equal(red(await icons.renderView({ center: [-45, tileLat], zoom: 1, width: 256, height: 256 })), 16 * 16, 'the inner icon');

// A box of a CRS (PROJJSON), here longitude/latitude: the point is in the middle of 130..150°E, 32..42°N.
const longlat = { type: 'GeographicCRS', datum: { ellipsoid: { semi_major_axis: 6378137, inverse_flattening: 298.257223563 } } };
// Sides of exactly n.5 px, which the platform's math library must not decide.
{
  const boxSizes = JSON.parse(readFileSync(new URL('../../../crates/core/tests/box-sizes.json', import.meta.url), 'utf8'));
  for (const { bbox, size, projected, width, height } of boxSizes) {
    const image = await (projected ? renderer.projected({ projjson: longlat }) : renderer).render({ bbox, size });
    assert.deepEqual([image.width, image.height], [width, height], `${bbox} at ${size}`);
  }
}
const lonLatBox = { bbox: [130, 32, 150, 42] as [number, number, number, number], size: 64, pixelRatio: 2 };
const crs = renderer.projected({ projjson: longlat });
const projected = (await crs.render(lonLatBox)).data;
assert.equal(projected.length, 128 * 64 * 4);
assert.deepEqual([...projected.subarray(0, 4)], [255, 255, 255, 255]);
assert.deepEqual([...projected.subarray((32 * 128 + 64) * 4, (32 * 128 + 64) * 4 + 4)], [255, 0, 0, 255]);
// With the box 3.125° further east, the circle (10 device px in radius) is 20 device px left of the middle.
const offCenter = { ...lonLatBox, bbox: [133.125, 32, 153.125, 42] as [number, number, number, number] };
const at = (rgba: Uint8ClampedArray, x: number, y: number) => [...rgba.subarray((y * 128 + x) * 4, (y * 128 + x) * 4 + 4)];
const moved20 = (await crs.render(offCenter)).data;
assert.deepEqual([at(moved20, 44, 32), at(moved20, 64, 32)], [[255, 0, 0, 255], [255, 255, 255, 255]]);
// An image of another aspect ratio stretches the box, not the circle (10 px in radius).
{
  const { size: _, pixelRatio: __, ...box } = lonLatBox;
  const tall = await crs.render({ ...box, width: 64, height: 128 });
  assert.deepEqual([tall.width, tall.height], [64, 128]);
  const at = (x: number, y: number) => [...tall.data.subarray((y * 64 + x) * 4, (y * 64 + x) * 4 + 4)];
  assert.deepEqual([at(32, 64), at(32, 76), at(44, 64)], [[255, 0, 0, 255], [255, 255, 255, 255], [255, 255, 255, 255]]);
  assert.deepEqual((await crs.render({ ...box, width: 64, height: 32, pixelRatio: 2 })).data, projected);
  await assert.rejects(crs.render(box as any), TypeError);
  await assert.rejects(crs.render({ ...lonLatBox, width: 64, height: 32 } as any), TypeError);
  await assert.rejects(crs.render({ ...box, width: 64 } as any), RangeError);
}
// An unsupported CRS rejects, a first render in a CRS works, and Mercator views still draw afterwards.
await assert.rejects(renderer.projected({ projjson: { type: 'ProjectedCRS', conversion: { method: { name: 'Bonne' } } } }).render(lonLatBox), /unsupported/);
assert.throws(() => renderer.projected({ projjson: '+proj=longlat' as any }), TypeError);
await assert.rejects(crs.render({ ...lonLatBox, bbox: [130, 32, Infinity, 42] }), RangeError);
assert.deepEqual((await (await MapRenderer.init(style, { loadResource: async () => points })).projected({ projjson: longlat }).render(lonLatBox)).data, projected);
// On a grid whose tile 0/0/0 is 80° wide from 90°E 62°N, a tile and GL JS's camera are boxes: tile 2/2/1 is
// 130..150°E, 22..42°N, and at zoom -1 (80° in 256 CSS pixels) 64 x 32 CSS pixels are the box above.
const grid = renderer.projected({ projjson: longlat, tileMatrixSet: { origin: [90, 62], extentAtZoom0: 80 } });
const gridTile = (await grid.renderTile({ z: 2, x: 2, y: 1, tileSize: 64 })).data;
assert.deepEqual(gridTile, (await crs.render({ ...lonLatBox, bbox: [130, 22, 150, 42], pixelRatio: 1 })).data);
assert.deepEqual((await grid.renderView({ ...view, zoom: -1, pixelRatio: 2 })).data, projected);
// The same tiles as an OGC TileMatrixSet's level (latitude first), and tiles half as high as wide.
const level = { cellSize: 20 / 64, pointOfOrigin: [62, 90] as [number, number], tileWidth: 64, tileHeight: 64, matrixWidth: 4, matrixHeight: 4 };
const ogc = (m: object) => renderer.projected({ projjson: longlat, tileMatrixSet: { orderedAxes: ['Lat', 'Lon'], tileMatrices: [{ ...level, ...m }] } });
assert.deepEqual((await ogc({}).renderTile({ z: 0, x: 2, y: 1, tileSize: 64 })).data, gridTile);
assert.deepEqual((await ogc({ tileHeight: 32 }).renderTile({ z: 0, x: 2, y: 1, tileSize: 64 })).data, (await crs.render({ ...lonLatBox, bbox: [130, 42, 150, 52], pixelRatio: 1 })).data);
await assert.rejects(ogc({}).renderTile({ z: 1, x: 0, y: 0, tileSize: 64 }), RangeError);
assert.deepEqual((await grid.renderView({ ...view, center: [143.125, 37], zoom: -1, pixelRatio: 2 })).data, moved20);
// Turned 90° around the center of that box, east is up, so the circle is below the middle.
const turned = (await grid.renderView({ ...view, center: [143.125, 37], zoom: -1, bearing: 90, pixelRatio: 2 })).data;
assert.deepEqual([at(turned, 64, 52), at(turned, 64, 32), at(turned, 44, 32)], [[255, 0, 0, 255], [255, 255, 255, 255], [255, 255, 255, 255]]);
await assert.rejects(grid.renderTile({ z: 2, x: 4, y: 1, tileSize: 64 }), RangeError);
await assert.rejects(crs.renderTile({ z: 0, x: 0, y: 0, tileSize: 64 }), TypeError);
await assert.rejects(crs.renderView(view), TypeError);
// A source's data in a tile of the grid, for GL JS: the GeoJSON source as a vector tile.
const mvt = await grid.getTile({ source: 'points', z: 2, x: 2, y: 1 });
assert.ok(mvt.length > 0 && new TextDecoder().decode(mvt).includes('points'));
await assert.rejects(grid.getTile({ source: '', z: 2, x: 2, y: 1 }), TypeError);
assert.deepEqual((await renderer.renderView(view)).data, rgba);
assert.deepEqual(loaded.slice(0, 1), ['test://points.geojson']);

const render = async (style: StyleSpecification, options?: InitOptions) => (await (await MapRenderer.init(style, options)).renderView(view)).data;
const missing = await render(style, { loadResource: async () => null });
assert.deepEqual(missing, new Uint8ClampedArray(64 * 32 * 4).fill(255));
// A failed render rejects and leaves the renderer usable.
let offline: Error | undefined = new Error('offline');
const flaky = await MapRenderer.init(style, { loadResource: async () => {
  if (offline) throw offline;
  return points;
} });
await assert.rejects(flaky.renderView(view), (error) => error === offline);
offline = undefined;
assert.deepEqual((await flaky.renderView(view)).data, rgba);

// An unsupported layer is left out, and the building below it still shows.
const extruded: StyleSpecification = {
  version: 8,
  sources: { box: { type: 'geojson', data: { type: 'Feature', properties: {}, geometry: { type: 'Polygon', coordinates: [[[130, 30], [150, 30], [150, 45], [130, 45], [130, 30]]] } } } },
  layers: [
    { id: 'bg', type: 'background', paint: { 'background-color': '#ffffff' } },
    { id: 'box', type: 'fill-extrusion', source: 'box', paint: { 'fill-extrusion-color': '#0000ff', 'fill-extrusion-height': 10 } },
    { id: 'future', type: 'unknown' } as any,
  ],
};
assert.deepEqual([...(await render(extruded)).subarray((16 * 64 + 32) * 4, (16 * 64 + 32) * 4 + 4)], [11, 11, 255, 255]);

// Exercise real HTTP without depending on a public service, including staged TileJSON → tile loads.
const requests: string[] = [];
const server = createServer((req, res) => {
  requests.push(req.url!);
  if (req.url === '/points.geojson') {
    res.end(points);
  } else if (req.url === '/redirect') {
    res.writeHead(302, { location: '/points.geojson' }).end();
  } else if (req.url === '/source.json') {
    res.end(JSON.stringify({ tiles: [`${base}/tiles/{z}/{x}/{y}.pbf`], minzoom: 0, maxzoom: 0 }));
  } else if (req.url === '/tiles/0/0/0.pbf') {
    res.end(); // An empty MVT is a valid empty tile.
  } else if (req.url === '/offline') {
    req.socket.destroy();
  } else {
    res.writeHead(req.url === '/forbidden' ? 403 : req.url === '/error' ? 500 : 404).end();
  }
});
await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
const address = server.address();
assert.ok(address && typeof address !== 'string');
const base = `http://127.0.0.1:${address.port}`;
const httpStyle = (path: string): StyleSpecification => ({ ...style, sources: { points: { type: 'geojson', data: `${base}${path}` } } });
try {
  assert.deepEqual(await render(httpStyle('/points.geojson')), rgba);
  assert.deepEqual(await render(httpStyle('/redirect')), rgba);
  assert.deepEqual(await render(httpStyle('/missing')), missing);
  for (const [path, status] of [['/forbidden', 403], ['/error', 500]] as const) {
    await assert.rejects(render(httpStyle(path)), new RegExp(`HTTP ${status} ${base}${path}`));
  }
  await assert.rejects(render(httpStyle('/offline')), TypeError);
  const vectorStyle = structuredClone(style) as any;
  vectorStyle.sources.points = { type: 'vector', url: `${base}/source.json` };
  vectorStyle.layers[1]['source-layer'] = 'points';
  assert.deepEqual(await render(vectorStyle), missing);
  assert.ok(requests.includes('/source.json'));
  assert.ok(requests.includes('/tiles/0/0/0.pbf'));
  vectorStyle.sources.points = { type: 'vector', tiles: [`${base}/missing/{z}/{x}/{y}.pbf`], maxzoom: 0 };
  assert.deepEqual(await render(vectorStyle), missing);
} finally {
  await new Promise<void>((resolve, reject) => server.close((error) => error ? reject(error) : resolve()));
}

// Cores are freed once no render needs them. V8 does not see their memory, so garbage collection comes late.
{
  const addon = createRequire(import.meta.url)(`../native/ml2drender.${process.platform}-${process.arch}.node`);
  // JS can reuse a buffer once the addon has queued the worker. Include an offset view.
  const native = new addon.Renderer(JSON.stringify(style));
  try {
    native.setView({ lng: 140, lat: 37, zoom: 4, width: 64, height: 32, pixelRatio: 1, bearing: 0, margin: 0, tiled: false });
    const [url] = await native.needs();
    const input = new Uint8Array(points.length + 8).subarray(4, -4);
    input.set(points);
    const loading = native.provide(url, input);
    input.fill(0);
    await loading;
    assert.deepEqual(new Uint8ClampedArray(await native.render(0)), rgba);
    const pixels = new Uint8Array(rgba);
    const encoding = addon.encodePng(pixels, 64, 32);
    pixels.fill(0);
    assert.deepEqual(await encoding, await image.toPng());
  } finally {
    native.dispose();
  }

  const live = new Set<object>();
  const count = () => live.size;
  const { setView, setStyle, applyLayerEdits, dispose } = addon.Renderer.prototype;
  const track = (method: (...args: unknown[]) => unknown) => function (this: object, ...args: unknown[]) {
    live.add(this);
    return method.apply(this, args);
  };
  Object.assign(addon.Renderer.prototype, {
    setView: track(setView), setStyle: track(setStyle), applyLayerEdits: track(applyLayerEdits),
    dispose(this: object) { live.delete(this); dispose.call(this); },
  });
  const loadResource = async () => points;

  const once = await MapRenderer.init(style, { cache: { ttlMs: 0 }, loadResource });
  await Promise.all([once.renderView(view), once.renderView(view)]);
  assert.equal(count(), 0, 'a TTL of 0 keeps no core');

  // Nor does a session, whether it replaces the style or edits it.
  const edited = createMapSession({ cache: { ttlMs: 0 }, loadResource });
  for (const radius of [5, 6]) {
    const layers = style.layers.map(l => l.id === 'points' ? { ...l, paint: { ...l.paint, 'circle-radius': radius } } as typeof l : l);
    assert.equal((await edited.submit({ style: { ...style, layers }, view })).status, 'applied');
    assert.ok(await edited.render());
  }
  assert.equal(count(), 0, 'a session with a TTL of 0 keeps no core');
  edited.dispose();

  const kept = await MapRenderer.init(style, { cache: { ttlMs: 20 }, loadResource });
  await kept.renderView(view);
  const [first] = live;
  await new Promise(resolve => setTimeout(resolve, 30));
  await kept.renderView(view);
  assert.ok(count() === 1 && !live.has(first), 'an expired core is freed when replaced');
  kept.dispose();
  kept.dispose();
  assert.equal(count(), 0, 'dispose frees an idle core');

  // The render in progress keeps its core until it ends.
  let respond!: (bytes: Uint8Array<ArrayBuffer>) => void;
  let requested!: () => void;
  const waiting = new Promise<void>(resolve => { requested = resolve; });
  const busy = await MapRenderer.init(style, { loadResource: () => new Promise(resolve => { respond = resolve; requested(); }) });
  const interrupted = assert.rejects(busy.renderView(view), /disposed/);
  await waiting;
  busy.dispose();
  assert.equal(count(), 1);
  respond(points);
  await interrupted;
  assert.equal(count(), 0, 'the core is freed when that render ends');

  const failing = await MapRenderer.init(style, { cache: { ttlMs: 0 }, loadResource: async () => { throw new Error('offline'); } });
  await assert.rejects(failing.renderView(view), /offline/);
  assert.equal(count(), 0, 'a failed render frees its core');
  Object.assign(addon.Renderer.prototype, { setView, setStyle, applyLayerEdits, dispose });
}

// A draw waiting for one tile keeps the tiles it has, including one shared with a draw that
// finished since, but not those of every later draw.
{
  let resume!: (bytes: null) => void;
  const stalled = new Promise<null>(resolve => { resume = resolve; });
  const loads = new Map<string, number>();
  const map = await MapRenderer.init({
    version: 8, sources: { v: { type: 'vector', tiles: ['{z}/{x}/{y}'] } },
    layers: [{ id: 'f', type: 'fill', source: 'v', 'source-layer': 'a' }],
  }, {
    cache: { ttlMs: Infinity },
    loadResource: async url => {
      loads.set(url, (loads.get(url) ?? 0) + 1);
      return url === '3/1/3' ? stalled : null;
    },
  });
  const tile = (x: number, y: number) => map.renderTile({ z: 3, x, y, tileSize: 512 });
  const slow = map.renderView({ center: [-135, 21.9], zoom: 3, width: 500, height: 300 });
  await tile(0, 3);
  for (let i = 0; i < 24; i++) await tile(2 + i % 6, Math.floor(i / 6));
  await tile(2, 0);
  assert.equal(loads.get('3/2/0'), 2, 'the tiles of finished draws are evicted while one waits');
  resume(null);
  await slow;
  assert.equal(loads.get('3/0/3'), 1, 'the waiting draw kept its own tile');
  map.dispose();
}

// A Mercator tile without a margin requests glyphs while another source is still loading. Other draws wait for both.
{
  const deferred = <T>() => {
    let resolve!: (value: T) => void;
    const promise = new Promise<T>(r => { resolve = r; });
    return { promise, resolve };
  };
  const field = (tag: number, values: number[]): number[] =>
    [tag * 8 + 2, ...(values.length < 128 ? [values.length] : [128 + values.length % 128, values.length >> 7]), ...values];
  // A and B in one range: the core keeps only the letters it asked for.
  const font = new Uint8Array(field(1, [65, 66].flatMap(cp => field(3, [
    8, cp, ...field(2, Array(100).fill(255)), 24, 4, 32, 4, 40, 6, 48, 20, 56, 10,
  ]))));
  const point = (x: number) => new TextEncoder().encode(JSON.stringify({ type: 'Point', coordinates: [x, 0] }));
  const glyphs = 'test://Test/0-255', size = 2 * Math.PI * 6378137;
  const labels: StyleSpecification = {
    version: 8, glyphs: 'test://{fontstack}/{range}',
    sources: { a: { type: 'geojson', data: 'a' }, b: { type: 'geojson', data: 'b' } },
    layers: ['a', 'b'].map(source => ({
      id: source, type: 'symbol', source,
      layout: { 'text-field': source.toUpperCase(), 'text-font': ['Test'], 'text-allow-overlap': true },
    })),
  };
  const grid = {
    projjson: {
      type: 'ProjectedCRS', name: 'WGS 84 / Pseudo-Mercator',
      base_crs: { name: 'WGS 84', datum: { ellipsoid: { semi_major_axis: 6378137, inverse_flattening: 298.257223563 } } },
      conversion: { method: { name: 'Popular Visualisation Pseudo Mercator' }, parameters: [] },
      coordinate_system: { axis: [{ name: 'X', direction: 'east', unit: 'metre' }, { name: 'Y', direction: 'north', unit: 'metre' }] },
    },
    tileMatrixSet: { origin: [-size / 2, size / 2] as [number, number], extentAtZoom0: size },
  };
  const tile = { z: 0, x: 0, y: 0, tileSize: 128 };
  const draws: [name: string, early: boolean, draw: (r: MapRenderer, signal?: AbortSignal) => Promise<{ data: Uint8ClampedArray }>][] = [
    ['tile', true, (r, signal) => r.renderTile(tile, { signal })],
    ['margin', false, r => r.renderTile({ ...tile, margin: 16 })],
    ['view', false, r => r.renderView({ center: [0, 0], zoom: 0, width: 128, height: 64 })],
    ['projected', false, r => r.projected(grid).renderTile(tile)],
  ];
  const turn = () => new Promise(resolve => setTimeout(resolve, 100));
  for (const ttlMs of [0, Infinity]) for (const [name, early, draw] of draws) {
    const label = `${name} ${ttlMs}`, calls: string[] = [];
    const late = deferred<Uint8Array<ArrayBuffer>>(), started = deferred<void>();
    const r = await MapRenderer.init(labels, { cache: { ttlMs }, loadResource: async url => {
      calls.push(url);
      if (url === glyphs) started.resolve();
      return url === 'a' ? point(-20) : url === 'b' ? late.promise : font;
    } });
    const drawing = draw(r);
    if (early) await started.promise; // Would hang if the glyphs waited for `b`.
    else {
      await turn();
      assert.ok(!calls.includes(glyphs), label);
    }
    await turn();
    late.resolve(point(20));
    const image = await drawing;
    // The late source needs another letter of the range, which the draw still has.
    assert.deepEqual(calls.sort(), ['a', 'b', glyphs].sort(), label);
    const plain = await MapRenderer.init(labels, { loadResource: async url =>
      url === 'a' ? point(-20) : url === 'b' ? point(20) : font });
    await plain.renderTile(tile);
    const expected = await draw(plain);
    assert.ok(expected.data.some(x => x), label);
    assert.deepEqual(image.data, expected.data, label);
    plain.dispose();
    r.dispose();
  }

  // A glyph failure rejects at once and cancels the source of the earlier round. So does the caller's signal.
  for (const abort of [false, true]) {
    let broken = true, source: AbortSignal | undefined;
    const started = deferred<void>(), controller = new AbortController();
    const r = await MapRenderer.init(labels, { loadResource: async (url, signal) => {
      if (url === 'a') return point(-20);
      if (broken && url === 'b') {
        source = signal;
        return new Promise<never>((_, reject) => signal!.addEventListener('abort', () => reject(signal!.reason)));
      }
      if (broken && !abort) throw new Error('font unavailable');
      started.resolve();
      if (broken) return new Promise<never>((_, reject) => signal!.addEventListener('abort', () => reject(signal!.reason)));
      return url === 'b' ? point(20) : font;
    } });
    const drawing = r.renderTile(tile, { signal: controller.signal });
    if (abort) void started.promise.then(() => controller.abort());
    await assert.rejects(drawing, abort ? { name: 'AbortError' } : /font unavailable/);
    assert.ok(source?.aborted);
    broken = false;
    assert.ok((await r.renderTile(tile)).data.some(x => x));
    r.dispose();
  }
}

// Overlapping renders on one renderer fetch concurrently, deduplicate shared URLs, isolate aborts,
// and keep per-render state independent.
{
  const vectorStyle: StyleSpecification = {
    version: 8,
    sources: { v: { type: 'vector', tiles: ['test://par/{z}/{x}/{y}.pbf'], maxzoom: 4 } },
    layers: [
      { id: 'bg', type: 'background', paint: { 'background-color': '#ffffff' } },
      { id: 'r', type: 'line', source: 'v', 'source-layer': 'roads', paint: { 'line-color': '#000000' } },
    ],
  };

  // 1. Distinct tiles fetch concurrently and shared tiles deduplicate (single-flight).
  let active = 0;
  let maxActive = 0;
  const counts = new Map<string, number>();
  const resolvers: (() => void)[] = [];
  const allStarted = new Promise<void>(resolve => {
    const check = () => { if (active === 4) resolve(); };
    resolvers.push(check);
  });
  const pendingLoads: (() => void)[] = [];
  const concurrent = await MapRenderer.init(vectorStyle, {
    loadResource: async (url) => {
      counts.set(url, (counts.get(url) ?? 0) + 1);
      active++;
      if (active > maxActive) maxActive = active;
      resolvers[0]();
      await new Promise<void>(resolve => { pendingLoads.push(resolve); });
      active--;
      return new Uint8Array();
    },
  });
  const tiles = Array.from({ length: 8 }, (_, i) => ({ z: 4, x: i, y: 5, tileSize: 256 }));
  const batch = Promise.all(tiles.map(t => concurrent.renderTile(t)));
  await allStarted;
  assert.equal(maxActive, 4, 'all 4 unique tiles must load concurrently');
  for (const resume of pendingLoads) resume();
  const images = await batch;
  assert.equal(images.length, 8);
  assert.equal(counts.size, 4);
  for (const [url, n] of counts) assert.equal(n, 1, `${url} must be fetched once across overlapping renders`);
  concurrent.dispose();

  // 2. Aborting one waiter keeps a shared fetch alive for its sibling; aborting all waiters aborts the fetch.
  const signals = new Map<string, AbortSignal>();
  const gates = new Map<string, () => void>();
  const arrived = new Map<string, () => void>();
  const waitForUrl = (url: string) => new Promise<void>(resolve => { arrived.set(url, resolve); });
  const abortable = await MapRenderer.init(vectorStyle, {
    loadResource: (url, signal) => new Promise<Uint8Array<ArrayBuffer>>((resolve, reject) => {
      assert.ok(signal);
      signals.set(url, signal);
      arrived.get(url)?.();
      if (signal.aborted) { reject(signal.reason); return; }
      const onAbort = () => reject(signal.reason);
      signal.addEventListener('abort', onAbort, { once: true });
      gates.set(url, () => {
        signal.removeEventListener('abort', onAbort);
        resolve(new Uint8Array());
      });
    }),
  });
  // p2 spans both tile (4,0,7) and (4,1,7); once (4,1,7) starts, p2 is guaranteed to have joined (4,0,7).
  const urlShared1 = 'test://par/4/0/7.pbf';
  const urlGuard1 = 'test://par/4/1/7.pbf';
  const ready1 = Promise.all([waitForUrl(urlShared1), waitForUrl(urlGuard1)]);
  const c1 = new AbortController();
  const c2 = new AbortController();
  const p1 = abortable.renderTile({ z: 4, x: 0, y: 7, tileSize: 512 }, { signal: c1.signal });
  const p2 = abortable.renderView({ center: [-157.5, 10], zoom: 4, width: 64, height: 64 }, { signal: c2.signal });
  await ready1;
  c1.abort();
  await assert.rejects(p1, { name: 'AbortError' });
  assert.equal(signals.get(urlShared1)?.aborted, false, 'sibling render keeps shared fetch alive');
  gates.get(urlShared1)!();
  gates.get(urlGuard1)!();
  assert.equal((await p2).width, 64);

  const urlShared2 = 'test://par/4/2/7.pbf';
  const urlGuard2 = 'test://par/4/3/7.pbf';
  const ready2 = Promise.all([waitForUrl(urlShared2), waitForUrl(urlGuard2)]);
  const c3 = new AbortController();
  const c4 = new AbortController();
  const p3 = abortable.renderTile({ z: 4, x: 2, y: 7, tileSize: 512 }, { signal: c3.signal });
  const p4 = abortable.renderView({ center: [-112.5, 10], zoom: 4, width: 64, height: 64 }, { signal: c4.signal });
  await ready2;
  c3.abort();
  await assert.rejects(p3, { name: 'AbortError' });
  assert.equal(signals.get(urlShared2)?.aborted, false);
  c4.abort();
  await assert.rejects(p4, { name: 'AbortError' });
  assert.equal(signals.get(urlShared2)?.aborted, true, 'aborting the last waiter aborts the shared download');
  abortable.dispose();

  // 3. Concurrent renders with distinct globalState do not leak state across each other.
  const stateStyle: StyleSpecification = {
    version: 8,
    state: { bg: { default: '#ffffff' } },
    sources: { points: { type: 'geojson', data: 'test://state-points.geojson' } },
    layers: [
      { id: 'bg', type: 'background', paint: { 'background-color': ['global-state', 'bg'] } },
      { id: 'p', type: 'circle', source: 'points', paint: { 'circle-color': '#000000' } },
    ],
  };
  let releaseStateFetch!: () => void;
  let stateFetchStarted!: () => void;
  const startedStateFetch = new Promise<void>(resolve => { stateFetchStarted = resolve; });
  const stateRenderer = await MapRenderer.init(stateStyle, {
    loadResource: async () => {
      stateFetchStarted();
      await new Promise<void>(resolve => { releaseStateFetch = resolve; });
      return points;
    },
  });
  const redRender = stateRenderer.renderView(view, { globalState: { bg: '#ff0000' } });
  const blueRender = stateRenderer.renderView(view, { globalState: { bg: '#0000ff' } });
  await startedStateFetch;
  const whiteRender = stateRenderer.renderView(view);
  releaseStateFetch();
  const [redImg, blueImg, whiteImg] = await Promise.all([redRender, blueRender, whiteRender]);
  assert.deepEqual([...redImg.data.subarray(0, 4)], [255, 0, 0, 255]);
  assert.deepEqual([...blueImg.data.subarray(0, 4)], [0, 0, 255, 255]);
  assert.deepEqual([...whiteImg.data.subarray(0, 4)], [255, 255, 255, 255]);
  stateRenderer.dispose();

  // 4. Native MapSession enables concurrentDraws: submitting a camera pan while a render is
  //    waiting on I/O reuses the existing native renderer and shares the in-flight download.
  let sessionFetches = 0;
  let releaseSessionFetch!: () => void;
  let sessionFetchStarted!: () => void;
  const startedSessionFetch = new Promise<void>(resolve => { sessionFetchStarted = resolve; });
  const session = createMapSession({
    loadResource: async () => {
      sessionFetches++;
      sessionFetchStarted();
      await new Promise<void>(resolve => { releaseSessionFetch = resolve; });
      return points;
    },
  });
  try {
    assert.equal((await session.submit({ style, view })).status, 'applied');
    const r1 = session.render();
    await startedSessionFetch;
    // Pan while r1 is waiting on I/O: must reuse the native backend without recreating it or refetching.
    assert.equal((await session.submit({ style, view: { ...view, center: [141, 37] } })).status, 'applied');
    const r2 = session.render();
    releaseSessionFetch();
    const [, f2] = await Promise.all([r1, r2]);
    assert.ok(f2);
    assert.equal(sessionFetches, 1, 'pan during in-flight native render must share the backend and download');
  } finally {
    session.dispose();
  }
}

// 5. CompiledStyle compiles once on libuv's thread pool and shares across renderers and cache expirations.
{
  const compiled = await CompiledStyle.compile(style);
  try {
    const [r1, r2, r3] = await Promise.all([
      MapRenderer.init(compiled, { loadResource: async () => points }),
      MapRenderer.init(compiled, { cache: { ttlMs: 0 }, loadResource: async () => points }),
      MapRenderer.init(compiled, { cache: { ttlMs: 0 }, loadResource: async () => points }),
    ]);
    const [img1, img2, img3] = await Promise.all([r1.renderView(view), r2.renderView(view), r3.renderView(view)]);
    assert.deepEqual(img1.data, rgba);
    assert.deepEqual(img2.data, rgba);
    assert.deepEqual(img3.data, rgba);
    // toStyle() uses the snapshot captured at compile time.
    const proj = r1.projected({ name: 'test-crs', projjson: { $schema: 'https://proj.org/schemas/v0.7/projjson.schema.json', type: 'GeographicCRS', name: 'WGS 84', datum: { type: 'GeodeticReferenceFrame', name: 'WGS 84', ellipsoid: { name: 'WGS 84', semi_major_axis: 6378137, inverse_flattening: 298.257223563 } }, coordinate_system: { subtype: 'ellipsoidal', axis: [{ name: 'Lon', abbreviation: 'lon', direction: 'east', unit: 'degree' }, { name: 'Lat', abbreviation: 'lat', direction: 'north', unit: 'degree' }] } } });
    assert.equal((proj.toStyle({ tiles: id => `https://example.test/${id}/{z}/{x}/{y}` }).projection as { type: string }).type, 'test-crs');

    // Source filters baked into CompiledStyle apply to every renderer created from it.
    const filtered = await CompiledStyle.compile(style, { sourceFilters: { points: false } });
    const fr = await MapRenderer.init(filtered, { loadResource: async () => points });
    const blank = await fr.renderView(view);
    assert.deepEqual([...blank.data.subarray((16 * 64 + 32) * 4, (16 * 64 + 32) * 4 + 4)], [255, 255, 255, 255]);
    await assert.rejects(MapRenderer.init(filtered, { sourceFilters: { points: true } }), TypeError);
    fr.dispose();
    filtered.dispose();

    // Disposing CompiledStyle rejects new renderers/cores, while an already-warm positive-TTL renderer keeps working.
    compiled.dispose();
    compiled[Symbol.dispose]();
    await assert.rejects(MapRenderer.init(compiled), /disposed/);
    await assert.rejects(r2.renderView(view), /disposed/);
    assert.deepEqual((await r1.renderView(view)).data, rgba);
    r1.dispose();
    r2.dispose();
    r3.dispose();
  } finally {
    compiled.dispose();
  }
  await assert.rejects(CompiledStyle.compile(JSON.stringify(style) as unknown as StyleSpecification), /layers array/);
}
console.log('ok: native addon renders');
