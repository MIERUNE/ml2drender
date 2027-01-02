// @ml2d/render-node and @ml2d/render are one API on two backends: the same calls give the same pixels, bytes
// and errors.
// Run: node tests/parity.ts (after pnpm build:native and pnpm build:wasm)
import assert from 'node:assert/strict';
import { readFileSync, writeFileSync } from 'node:fs';
import { deflateSync } from 'node:zlib';
import type { StyleSpecification } from '@maplibre/maplibre-gl-style-spec';
import { createMapSession as createWasmSession, MapRenderer as WasmRenderer, type ProjectedBatch } from '../../ml2drender/src/index.ts';
import { createMapSession as createNodeSession, MapRenderer as NodeRenderer } from '../src/index.ts';
import { rgbaDiff } from '../../../scripts/rgba-diff.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../../ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));

/** Minimal uncompressed RGBA PNG encoder so parity tests need no external fixtures. */
function encodeRgbaPng(width: number, height: number, pixels: (x: number, y: number) => [number, number, number, number]): Uint8Array<ArrayBuffer> {
  const crcTable = new Uint32Array(256);
  for (let i = 0; i < 256; i++) {
    let c = i;
    for (let k = 0; k < 8; k++) c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
    crcTable[i] = c >>> 0;
  }
  const crc32 = (buf: Uint8Array) => {
    let c = 0xffffffff;
    for (const b of buf) c = crcTable[(c ^ b) & 0xff] ^ (c >>> 8);
    return (c ^ 0xffffffff) >>> 0;
  };
  const chunk = (type: string, data: Uint8Array) => {
    const out = new Uint8Array(12 + data.length);
    const dv = new DataView(out.buffer);
    dv.setUint32(0, data.length);
    for (let i = 0; i < 4; i++) out[4 + i] = type.charCodeAt(i);
    out.set(data, 8);
    dv.setUint32(8 + data.length, crc32(out.subarray(4, 8 + data.length)));
    return out;
  };
  const ihdr = new Uint8Array(13);
  const idv = new DataView(ihdr.buffer);
  idv.setUint32(0, width);
  idv.setUint32(4, height);
  ihdr[8] = 8;
  ihdr[9] = 6; // RGBA
  const raw = new Uint8Array(height * (1 + width * 4));
  for (let y = 0; y < height; y++) {
    let o = y * (1 + width * 4);
    raw[o++] = 0;
    for (let x = 0; x < width; x++) {
      const [r, g, b, a] = pixels(x, y);
      raw[o++] = r; raw[o++] = g; raw[o++] = b; raw[o++] = a;
    }
  }
  const sig = new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10]);
  const parts = [sig, chunk('IHDR', ihdr), chunk('IDAT', deflateSync(raw)), chunk('IEND', new Uint8Array(0))];
  const total = parts.reduce((n, p) => n + p.length, 0);
  const out = new Uint8Array(total);
  let offset = 0;
  for (const p of parts) { out.set(p, offset); offset += p.length; }
  return out;
}

/** Minimal MapLibre SDF glyph PBF (fontstack -> glyphs) with smooth circular SDF glyphs for ASCII letters. */
function encodeGlyphPbf(codes: number[]): Uint8Array<ArrayBuffer> {
  const varint = (n: number): number[] => {
    const out: number[] = [];
    let v = n >>> 0;
    while (v >= 0x80) { out.push((v & 0x7f) | 0x80); v >>>= 7; }
    out.push(v);
    return out;
  };
  const fieldBytes = (field: number, data: Uint8Array | number[]) => [
    ...varint((field << 3) | 2), ...varint(data.length), ...data,
  ];
  const glyphMsgs: number[] = [];
  const w = 14, h = 16, bw = w + 6, bh = h + 6;
  for (const code of codes) {
    const bmp = new Uint8Array(bw * bh);
    const cx = (bw - 1) / 2, cy = (bh - 1) / 2;
    const rx = 5.5 + (code % 3) * 0.4, ry = 6.5;
    for (let y = 0; y < bh; y++) {
      for (let x = 0; x < bw; x++) {
        const d = Math.hypot((x - cx) / rx, (y - cy) / ry) * 6 - 6;
        bmp[y * bw + x] = Math.max(0, Math.min(255, Math.round(192 - d * 32)));
      }
    }
    const g = [
      8, ...varint(code),
      ...fieldBytes(2, bmp),
      24, w,
      32, h,
      40, 2, // zigzag(+1)
      48, 28, // zigzag(+14)
      56, 16, // advance
    ];
    glyphMsgs.push(...fieldBytes(3, g));
  }
  const stack = [...fieldBytes(1, new TextEncoder().encode('Test')), ...glyphMsgs];
  return new Uint8Array(fieldBytes(1, stack));
}

const sprite = encodeRgbaPng(32, 16, (x, y) => x < 16
  ? [((x * 15) & 255), ((y * 15) & 255), 200, 255]
  : [220, ((x + y) * 9) & 255, 60, 220]);
const rasterTile = encodeRgbaPng(32, 32, (x, y) => [
  Math.round((x / 31) * 230) + 20,
  Math.round((y / 31) * 210) + 30,
  Math.round(((x ^ y) / 31) * 180) + 40,
  255,
]);
// Synthetic Terrarium DEM tile: smooth hill peaking at tile center.
const demTile = encodeRgbaPng(32, 32, (x, y) => {
  const dx = (x - 15.5) / 10, dy = (y - 15.5) / 10;
  const elev = 400 + 2800 * Math.exp(-(dx * dx + dy * dy)) + 250 * Math.sin(x * 0.4) * Math.cos(y * 0.3);
  const v = elev + 32768;
  const r = Math.floor(v / 256);
  const g = Math.floor(v) & 255;
  const b = Math.floor((v - Math.floor(v)) * 256) & 255;
  return [r, g, b, 255];
});
const glyphsPbf = encodeGlyphPbf([...Array(95).keys()].map((i) => i + 32));

const point = (id: number, lng: number, lat: number) => ({ type: 'Feature' as const, id, properties: { k: lng }, geometry: { type: 'Point' as const, coordinates: [lng, lat] } });
const style: StyleSpecification = {
  version: 8,
  state: { bg: { default: '#fff' } },
  sprite: 'test://sprite',
  sources: {
    g: { type: 'geojson', data: { type: 'FeatureCollection', features: [point(1, -4.2, 40), point(2, 0, 40), point(3, 139.7, 35.7), point(4, 140, 37)] } },
    area: { type: 'geojson', data: { type: 'Feature', properties: {}, geometry: { type: 'Polygon', coordinates: [[[-30, 20], [30, 20], [10, 60], [-30, 20]]] } } },
  },
  layers: [
    { id: 'bg', type: 'background', paint: { 'background-color': ['global-state', 'bg'] } },
    { id: 'fill', type: 'fill', source: 'area', paint: { 'fill-color': '#9c6', 'fill-opacity': 0.7 } },
    { id: 'line', type: 'line', source: 'area', paint: { 'line-width': 3, 'line-color': '#333' } },
    { id: 'circle', type: 'circle', source: 'g', paint: { 'circle-radius': 6, 'circle-color': ['coalesce', ['feature-state', 'color'], '#c33'] } },
    { id: 'icon', type: 'symbol', source: 'g', layout: { 'icon-image': 'dot' } },
  ],
};
const loadResource = async (url: string) => {
  if (url.endsWith('.json')) {
    return new TextEncoder().encode(JSON.stringify({
      dot: { x: 0, y: 0, width: 16, height: 16, pixelRatio: 1 },
      pat: { x: 16, y: 0, width: 16, height: 16, pixelRatio: 1 },
    }));
  }
  if (url.endsWith('sprite.png')) return sprite;
  if (url.endsWith('.pbf')) return glyphsPbf;
  if (url.startsWith('test://raster/')) return rasterTile;
  if (url.startsWith('test://dem/')) return demTile;
  if (url === 'test://image.png') return rasterTile;
  return null;
};
const renderers = [await WasmRenderer.init(style, { wasm, loadResource }), await NodeRenderer.init(style, { loadResource })];

// Compare fitted images with explicit reference cameras shared with Rust, Python and Swift.
const cameras = JSON.parse(readFileSync(new URL('../../../crates/core/tests/camera-cases.json', import.meta.url), 'utf8'));
const longlat = { type: 'GeographicCRS', datum: { ellipsoid: { semi_major_axis: 6378137, inverse_flattening: 298.257223563 } } };

// File-only renders must follow the same camera, state and quality rules as editable images.
{
  const tile = { z: 0, x: 0, y: 0, tileSize: 32, pixelRatio: 2, margin: 1 };
  const view = { center: [0, 40] as [number, number], zoom: 1, width: 63, height: 37, bearing: 10 };
  const box = { bbox: [-40, 10, 40, 65] as [number, number, number, number], size: 48 };
  const options = { globalState: { bg: '#c0ffee' } };
  const crs = { projjson: longlat, tileMatrixSet: { origin: [-180, 90] as [number, number], extentAtZoom0: 360 } };
  for (const r of [...renderers, await WasmRenderer.init(style, { wasm, loadResource, cache: { ttlMs: 0 } })]) {
    for (const map of [r, r.projected(crs)]) {
      const [png, webp, lossy, jpg] = await Promise.all([
        map.renderEncoded(tile, 'png', options),
        map.renderEncoded(view, 'webp'),
        map.renderEncoded(view, { webp: 79.5 }),
        map.renderEncoded(box, { jpeg: 79.5 }),
      ]);
      assert.deepEqual(png, await (await map.renderTile(tile, options)).toPng());
      const image = await map.renderView(view);
      assert.deepEqual(webp, await image.toWebp());
      assert.deepEqual(lossy, await image.toWebp(80));
      await assert.rejects(map.renderEncoded(tile, { webp: NaN }), /quality must be finite/);
      assert.deepEqual(jpg, await (await map.render(box)).toJpeg(80));
      await assert.rejects(map.renderEncoded(tile, { jpeg: NaN }), /quality must be finite/);
      await assert.rejects(map.renderEncoded(view, 'png', { signal: AbortSignal.abort() }), { name: 'AbortError' });
    }
    const projected = r.projected(crs);
    const sized = { bbox: box.bbox, width: 23, height: 45 };
    assert.deepEqual(await projected.renderEncoded(sized, { jpeg: 120 }), await (await projected.render(sized)).toJpeg(100));
  }
}
const boxSizes = JSON.parse(readFileSync(new URL('../../../crates/core/tests/box-sizes.json', import.meta.url), 'utf8'));
for (const r of renderers) {
  for (const { bbox, size, projected, width, height } of boxSizes) {
    const image = await (projected ? r.projected({ projjson: longlat }) : r).render({ bbox, size });
    assert.deepEqual([image.width, image.height], [width, height], `${bbox} at ${size}`);
  }
  for (const { bbox, size, ...view } of cameras) {
    const options = { pixelRatio: 1.5, margin: 2 };
    const fitted = await r.render({ bbox, size, ...options });
    const explicit = await r.renderView({ ...view, ...options });
    assert.deepEqual([fitted.width, fitted.height], [explicit.width, explicit.height]);
    assert.deepEqual(fitted.data, explicit.data, JSON.stringify(bbox));
  }
  for (const tile of [{ x: 1 }, { x: 2 ** 32 }, { tileSize: 2 ** 32 }]) {
    await assert.rejects(r.renderTile({ z: 0, x: 0, y: 0, ...tile }), RangeError);
  }
}

// The same pictures in the Python and Swift tests. Their math library may round differently, so channels may
// differ by a few steps. UPDATE_SNAPSHOTS=1 rewrites them.
{
  const file = new URL('../../../crates/core/tests/binding-pixels.json', import.meta.url);
  const shared = JSON.parse(readFileSync(file, 'utf8'));
  const draw = async (r: WasmRenderer | NodeRenderer) => {
    const projected = r.projected({ projjson: shared.projjson, tileMatrixSet: shared.tileMatrixSet });
    return { mercator: await r.renderView(shared.view), projected: await projected.renderView(shared.view) };
  };
  const drawn = await draw(await WasmRenderer.init(shared.style, { wasm }));
  if (process.env.UPDATE_SNAPSHOTS === '1') {
    for (const key of ['mercator', 'projected'] as const) shared[key] = Buffer.from(drawn[key].data).toString('base64');
    writeFileSync(file, JSON.stringify(shared, null, 1) + '\n');
  }
  for (const images of [drawn, await draw(await NodeRenderer.init(shared.style))]) {
    for (const key of ['mercator', 'projected'] as const) {
      const expected = Buffer.from(shared[key], 'base64');
      assert.equal(images[key].data.length, expected.length, key);
      assert.ok(images[key].data.every((v, i) => Math.abs(v - expected[i]) <= 4), `${key} pixels`);
    }
  }
}

// Global and feature state for one draw. The Python and Swift tests draw the same picture.
{
  const { style, view, globalState, featureState, rgba } = JSON.parse(
    readFileSync(new URL('../../../crates/core/tests/binding-state.json', import.meta.url), 'utf8'));
  for (const renderer of [await WasmRenderer.init(style, { wasm }), await NodeRenderer.init(style)]) {
    const base = await renderer.renderView(view);
    const image = await renderer.renderView(view, { globalState, featureState });
    const expected = Buffer.from(rgba, 'base64');
    assert.equal(image.data.length, expected.length);
    assert.ok(image.data.every((v, i) => Math.abs(v - expected[i]) <= 4), 'state pixels');
    assert.notDeepEqual(image.data, base.data);
    assert.deepEqual((await renderer.renderView(view)).data, base.data);
    renderer.dispose();
  }
}

// In 14/8802/5375 this rectangle has edges at y=100 and 400. Moving the
// center by one ULP changes their antialiasing. Match the original JS view.
{
  const rect = JSON.parse(readFileSync(new URL('../../../crates/core/tests/tile-rounding.json', import.meta.url), 'utf8'));
  const lat = Math.atan(Math.sinh(Math.PI * (1 - 2 * 5375.5 / 16384))) * 180 / Math.PI;
  for (const r of [await WasmRenderer.init(rect, { wasm }), await NodeRenderer.init(rect)]) {
    const tile = await r.renderTile({ z: 14, x: 8802, y: 5375, tileSize: 512 });
    const view = await r.renderView({ center: [13.414306640625, lat], zoom: 14, width: 512, height: 512 });
    assert.equal(tile.data[(256 * 512 + 256) * 4 + 3], 255);
    assert.ok(tile.data.every((value, i) => value === view.data[i]), 'XYZ latitude rounding');
  }
}

// Capture metadata with the pixels even when a second draw changes the current view.
{
  const html = '<a href="https://example.org/">© 地図</a>';
  const attributed: StyleSpecification = {
    version: 8,
    sources: { tiles: { type: 'raster', url: 'test://meta' } },
    layers: [{ id: 'base', type: 'raster', source: 'tiles', minzoom: 2 }],
  };
  const loadResource = async (url: string) => url === 'test://meta'
    ? new TextEncoder().encode(JSON.stringify({ tiles: ['test://tile'], attribution: html }))
    : rasterTile;
  for (const renderer of [
    await WasmRenderer.init(attributed, { wasm, loadResource }),
    await NodeRenderer.init(attributed, { loadResource }),
  ]) {
    try {
      const [near, far] = await Promise.all([4, 1].map(zoom =>
        renderer.renderView({ center: [0, 0], zoom, width: 32, height: 32 })));
      assert.deepEqual(near.attributions, [{ source: 'tiles', html }]);
      assert.deepEqual(far.attributions, []);
      assert.equal(near.data.length, 32 * 32 * 4);
      assert.ok(near.data.some(x => x !== 0));
    } finally {
      renderer.dispose();
    }
  }
}


const lcc = {
  type: 'ProjectedCRS',
  base_crs: { datum: { ellipsoid: { semi_major_axis: 6378137, inverse_flattening: 298.257222101 } } },
  conversion: {
    method: { name: 'Lambert Conic Conformal (2SP)' },
    parameters: [
      { name: 'Latitude of false origin', value: 30 }, { name: 'Longitude of false origin', value: 0 },
      { name: 'Latitude of 1st standard parallel', value: 25 }, { name: 'Latitude of 2nd standard parallel', value: 55 },
      { name: 'Easting at false origin', value: 0 }, { name: 'Northing at false origin', value: 0 },
    ],
  },
};
const ortho = {
  type: 'ProjectedCRS',
  base_crs: { datum: { ellipsoid: { semi_major_axis: 6378137, inverse_flattening: 298.257223563 } } },
  conversion: { method: { name: 'Orthographic' }, parameters: [{ name: 'Latitude of natural origin', value: 0 }, { name: 'Longitude of natural origin', value: 0 }] },
};
const grid = { origin: [-5_000_000, 5_000_000] as [number, number], extentAtZoom0: 10_000_000 };
type R = WasmRenderer | NodeRenderer;
const cases: [string, (r: R) => Promise<unknown>][] = [
  ['steep renderView', (r) => r.renderView({ center: [0, 40], zoom: 2.5, pitch: 85, width: 300, height: 200 })],
  ['tilted renderView', (r) => r.renderView({ center: [0, 40], zoom: 2.5, pitch: 45, bearing: 30, width: 300, height: 200 })],
  ['renderView', (r) => r.renderView({ center: [0, 40], zoom: 2.5, bearing: 30, width: 300, height: 200, pixelRatio: 1.5, margin: 8 })],
  ['renderView with globalState and featureState', (r) => r.renderView({ center: [0, 40], zoom: 2.5, width: 128, height: 128 }, { globalState: { bg: '#224466' }, featureState: [{ source: 'g', id: 2, state: { color: '#00ff00' } }] })],
  ['renderView back to default state', (r) => r.renderView({ center: [0, 40], zoom: 2.5, width: 128, height: 128 })],
  ['renderTile', (r) => r.renderTile({ z: 2, x: 1, y: 1 })],
  ['renderTile 512 @2x', (r) => r.renderTile({ z: 3, x: 3, y: 2, tileSize: 512, pixelRatio: 2, margin: 16 })],
  ['render', (r) => r.render({ bbox: [-40, 10, 40, 65], size: 256 })],
  ['render across the antimeridian', (r) => r.render({ bbox: [170, -10, -170, 10], size: 128 })],
  ['projected render', (r) => r.projected({ projjson: lcc }).render({ bbox: [-3e6, -1e6, 3e6, 4e6], size: 256 })],
  ['projected render, stretched', (r) => r.projected({ projjson: lcc }).render({ bbox: [-3e6, -1e6, 3e6, 4e6], width: 150, height: 250 })],
  ['projected renderTile', (r) => r.projected({ projjson: lcc, tileMatrixSet: grid }).renderTile({ z: 1, x: 1, y: 0 })],
  ['projected renderView', (r) => r.projected({ projjson: lcc, tileMatrixSet: grid }).renderView({ center: [0, 40], zoom: 1, bearing: -20, width: 200, height: 150 })],
  ['projected project/unproject round-trip', async (r) => {
    const p = r.projected({ projjson: lcc });
    const xy = p.project([10, 40]);
    const ll = xy ? p.unproject(xy) : null;
    const far = r.projected({ projjson: ortho }).project([180, 0]);
    const out = r.projected({ projjson: ortho }).unproject([1e9, 1e9]);
    return { xy: xy?.map((v) => Math.round(v * 1e4) / 1e4), ll: ll?.map((v) => Math.round(v * 1e6) / 1e6), far, out };
  }],
  ['longlat render', (r) => r.projected({ projjson: longlat }).render({ bbox: [-40, 10, 40, 65], size: 200, pixelRatio: 2 })],
  ['getTile', (r) => r.projected({ projjson: lcc, tileMatrixSet: grid }).getTile({ source: 'g', z: 1, x: 1, y: 0 })],
  ['toStyle', async (r) => r.projected({ name: 'lcc', projjson: lcc, tileMatrixSet: grid }).toStyle({ tiles: (s) => `https://example.com/${s}/{z}/{x}/{y}` })],
  // Errors.
  ['zoom NaN', (r) => r.renderView({ center: [0, 0], zoom: NaN, width: 1, height: 1 })],
  ['width 0', (r) => r.renderView({ center: [0, 0], zoom: 0, width: 0, height: 1 })],
  ['margin -1', (r) => r.renderView({ center: [0, 0], zoom: 0, width: 1, height: 1, margin: -1 })],
  ['tile outside the grid', (r) => r.renderTile({ z: 1, x: 2, y: 0 })],
  ['tileSize 0', (r) => r.renderTile({ z: 0, x: 0, y: 0, tileSize: 0 })],
  ['empty bbox', (r) => r.render({ bbox: [10, 10, 10, 20], size: 64 })],
  ['unsupported CRS', (r) => r.projected({ projjson: { type: 'ProjectedCRS', conversion: { method: { name: 'Bonne' } } } }).render({ bbox: [0, 0, 1, 1], size: 8 })],
  ['no grid', (r) => r.projected({ projjson: lcc }).renderTile({ z: 0, x: 0, y: 0 })],
  ['projected tile outside the grid', (r) => r.projected({ projjson: lcc, tileMatrixSet: grid }).renderTile({ z: 1, x: 2, y: 0 })],
  ['center outside the CRS', (r) => r.projected({ projjson: ortho, tileMatrixSet: grid }).renderView({ center: [180, 0], zoom: 0, width: 8, height: 8 })],
  ['no source', (r) => r.projected({ projjson: lcc, tileMatrixSet: grid }).getTile({ source: '', z: 0, x: 0, y: 0 })],
  ['no name', async (r) => r.projected({ projjson: lcc }).toStyle({ tiles: () => '' })],
  ['quality NaN', async (r) => (await r.renderTile({ z: 0, x: 0, y: 0 })).toJpeg(NaN)],
  ['invalid globalState', (r) => r.renderView({ center: [0, 0], zoom: 0, width: 8, height: 8 }, { globalState: [] as unknown as Record<string, unknown> })],
  ['invalid featureState id', (r) => r.renderView({ center: [0, 0], zoom: 0, width: 8, height: 8 }, { featureState: [{ source: 'g', id: NaN, state: {} }] })],
  ['aborted signal', (r) => {
    const c = new AbortController();
    c.abort(new Error('cancelled'));
    return r.renderView({ center: [0, 0], zoom: 0, width: 8, height: 8 }, { signal: c.signal });
  }],
];

/** What a call gives, comparable across the packages: an image with its encodings, bytes, a value or an error. */
async function outcome(call: () => Promise<unknown>) {
  try {
    const value = await call();
    if (value && typeof value === 'object' && 'toPng' in value) {
      const image = value as Awaited<ReturnType<R['renderView']>>;
      const [png, webp, lossy, jpeg] = await Promise.all([image.toPng(), image.toWebp(), image.toWebp(80), image.toJpeg(80)]);
      return { width: image.width, height: image.height, data: [...image.data], png: [...png], webp: [...webp], lossy: [...lossy], jpeg: [...jpeg] };
    }
    return value instanceof Uint8Array ? [...value] : value;
  } catch (error) {
    return { error: (error as Error).constructor.name, message: (error as Error).message };
  }
}

for (const [name, call] of cases) {
  const [fromWasm, fromNode] = [await outcome(() => call(renderers[0])), await outcome(() => call(renderers[1]))];
  assert.deepEqual(fromNode, fromWasm, name);
}

// Parity of the style edits of a session and of `dispose()`.
{
  const editView = { center: [0, 40] as [number, number], zoom: 2.5, width: 128, height: 128 };
  const sessions = [createWasmSession({ wasm, loadResource, progressive: false }), createNodeSession({ loadResource })];
  const change = (changes: Record<string, object>) => ({
    ...style, layers: style.layers.map(layer => ({ ...layer, ...changes[layer.id] }) as typeof layer),
  });
  const edited = {
    fill: { paint: { 'fill-color': '#22aa44' } }, icon: { layout: { visibility: 'none' } }, line: { minzoom: 0, maxzoom: 10 },
  };
  const steps: [string, StyleSpecification, string][] = [
    ['first style', style, 'applied'],
    ['paint, layout and zoom range', change(edited), 'applied'],
    ['invalid paint', change({ ...edited, fill: { paint: { 'fill-opacity': -1 } } }), 'rejected'],
    ['filter', change({ ...edited, circle: { filter: ['==', ['id'], 2] } }), 'applied'],
    ['other layers', { ...style, layers: [{ id: 'bg', type: 'background', paint: { 'background-color': '#335577' } }] }, 'applied'],
  ];
  for (const [label, next, status] of steps) {
    const [fromWasm, fromNode] = await Promise.all(sessions.map(async session => {
      const result = await session.submit({ style: next, view: editView });
      assert.equal(result.status, status, `${label}: ${JSON.stringify(result)}`);
      return outcome(async () => (await session.render())!.image);
    }));
    assert.deepEqual(fromNode, fromWasm, label);
  }
  for (const session of sessions) session.dispose();

  const [fromWasm, fromNode] = await Promise.all([
    await WasmRenderer.init(style, { wasm, loadResource }), await NodeRenderer.init(style, { loadResource }),
  ].map(r => {
    r.dispose();
    return outcome(() => r.renderView(editView));
  }));
  assert.ok(fromWasm && typeof fromWasm === 'object' && 'error' in fromWasm);
  assert.deepEqual(fromNode, fromWasm, 'dispose rejects renderView');
}

// With no retained core, each update and draw restores the accepted edits from the base.
{
  const original = {
    version: 8, sources: { g: { type: 'geojson', data: {
      type: 'Feature', properties: { rank: 1 }, geometry: { type: 'Point', coordinates: [0, 0] },
    } } },
    layers: [
      { id: 'parent', type: 'circle', source: 'g', filter: false, paint: { 'circle-color': 'red' } },
      { id: 'child', type: 'circle', source: 'g', filter: false, paint: { 'circle-color': 'lime' } },
    ],
  } as unknown as StyleSpecification;
  for (const session of [
    createWasmSession({ wasm, cache: { ttlMs: 0, reuseStyle: true } }),
    createNodeSession({ cache: { ttlMs: 0 } }),
  ]) {
    const pixel = async (parent: unknown, child: unknown) => {
      const filters = [parent, child];
      const layers = original.layers.map((layer, i) => ({ ...layer, filter: filters[i] }) as typeof layer);
      const view = { center: [0, 0] as [number, number], zoom: 2, width: 32, height: 32 };
      assert.equal((await session.submit({ style: { ...original, layers }, view })).status, 'applied');
      const { data } = (await session.render())!.image;
      const i = (16 * 32 + 16) * 4;
      return [...data.subarray(i, i + 4)];
    };
    const filter = ['==', ['get', 'rank'], 1];
    assert.deepEqual(await pixel(false, false), [0, 0, 0, 0]);
    assert.deepEqual(await pixel(false, filter), [0, 255, 0, 255]);
    assert.deepEqual(await pixel(filter, false), [255, 0, 0, 255]);
    assert.deepEqual(await pixel(false, false), [0, 0, 0, 0]);
    session.dispose();
  }
}

// Exercise WASM SIMD-specialized rendering paths (Globe, SDF text + halo, raster tiles,
// projective image, DEM hillshade + color-relief, dashed/patterned lines, heatmap) against Native.
const richGeoJson = {
  type: 'FeatureCollection' as const,
  features: [
    { type: 'Feature' as const, id: 1, properties: { name: 'Alpha', weight: 1.0 }, geometry: { type: 'Point' as const, coordinates: [-15, 25] } },
    { type: 'Feature' as const, id: 2, properties: { name: 'Beta', weight: 0.7 }, geometry: { type: 'Point' as const, coordinates: [20, 42] } },
    { type: 'Feature' as const, id: 3, properties: { name: 'Gamma', weight: 0.9 }, geometry: { type: 'Point' as const, coordinates: [5, 58] } },
    { type: 'Feature' as const, id: 4, properties: { name: 'Route 1' }, geometry: { type: 'LineString' as const, coordinates: [[-40, 15], [-10, 35], [25, 45], [55, 20]] } },
    { type: 'Feature' as const, id: 5, properties: { name: 'Zone' }, geometry: { type: 'Polygon' as const, coordinates: [[[-35, 10], [15, 10], [20, 50], [-30, 48], [-35, 10]]] } },
  ],
};

const simdSuites: {
  name: string;
  style: StyleSpecification;
  maxPremul: number;
  run: (r: R) => Promise<Awaited<ReturnType<R['renderView']>>>;
}[] = [
  {
    name: 'mercator SDF text + halo + dashed/patterned lines + heatmap',
    maxPremul: 1,
    style: {
      version: 8,
      sprite: 'test://sprite',
      glyphs: 'test://glyphs/{fontstack}/{range}.pbf',
      sources: { v: { type: 'geojson', data: richGeoJson } },
      layers: [
        { id: 'bg', type: 'background', paint: { 'background-color': '#f4f6f8' } },
        { id: 'fill-pat', type: 'fill', source: 'v', paint: { 'fill-pattern': 'pat', 'fill-opacity': 0.85 } },
        { id: 'heat', type: 'heatmap', source: 'v', paint: { 'heatmap-radius': 18, 'heatmap-opacity': 0.65, 'heatmap-weight': ['coalesce', ['get', 'weight'], 0.5] } },
        { id: 'dash', type: 'line', source: 'v', paint: { 'line-color': '#1d4ed8', 'line-width': 3.5, 'line-dasharray': [4, 2] } },
        { id: 'thin', type: 'line', source: 'v', paint: { 'line-color': '#dc2626', 'line-width': 1.25 } },
        {
          id: 'txt-pt',
          type: 'symbol',
          source: 'v',
          layout: { 'text-field': ['get', 'name'], 'text-font': ['Test'], 'text-size': 15, 'text-rotate': 12 },
          paint: { 'text-color': '#111827', 'text-halo-color': '#ffffff', 'text-halo-width': 1.5, 'text-halo-blur': 0.5 },
        },
        {
          id: 'txt-line',
          type: 'symbol',
          source: 'v',
          layout: { 'symbol-placement': 'line-center', 'text-field': ['get', 'name'], 'text-font': ['Test'], 'text-size': 13 },
          paint: { 'text-color': '#0f172a', 'text-halo-color': '#fef08a', 'text-halo-width': 1.0 },
        },
      ],
    },
    run: (r) => r.renderView({ center: [5, 34], zoom: 2.2, bearing: 17, width: 160, height: 160, pixelRatio: 1.5 }),
  },
  {
    name: 'mercator raster tiles + DEM hillshade + color-relief',
    maxPremul: 1,
    style: {
      version: 8,
      sources: {
        sat: { type: 'raster', tiles: ['test://raster/{z}/{x}/{y}.png'], tileSize: 256, maxzoom: 4 },
        dem: { type: 'raster-dem', tiles: ['test://dem/{z}/{x}/{y}.png'], tileSize: 256, maxzoom: 4, encoding: 'terrarium' },
      },
      layers: [
        { id: 'bg', type: 'background', paint: { 'background-color': '#102030' } },
        {
          id: 'sat',
          type: 'raster',
          source: 'sat',
          paint: { 'raster-fade-duration': 0, 'raster-opacity': 0.85, 'raster-hue-rotate': 25, 'raster-saturation': 0.25, 'raster-contrast': 0.15 },
        },
        {
          id: 'relief',
          type: 'color-relief',
          source: 'dem',
          paint: {
            'color-relief-opacity': 0.5,
            'color-relief-color': ['interpolate', ['linear'], ['elevation'], 0, '#1e3a8a', 1500, '#22c55e', 3500, '#f8fafc'],
          },
        },
        {
          id: 'shade',
          type: 'hillshade',
          source: 'dem',
          paint: { 'hillshade-exaggeration': 0.65, 'hillshade-illumination-anchor': 'map' },
        },
      ],
    },
    run: (r) => r.renderView({ center: [10, 35], zoom: 2.3, bearing: 22, width: 160, height: 160 }),
  },
  {
    // The left edge at -180 degrees is exactly on the view's center meridian.
    // Even a tiny sin(-2π) residual can put its outline in the adjacent column.
    name: 'globe fill on the wrapped center meridian',
    maxPremul: 0,
    style: {
      version: 8,
      projection: { type: 'globe' },
      sources: {
        v: { type: 'geojson', data: {
          type: 'Polygon',
          coordinates: [[[-180, -10], [-150, -10], [-150, 10], [-180, 10], [-180, -10]]],
        } },
      },
      layers: [
        { id: 'bg', type: 'background', paint: { 'background-color': 'white' } },
        { id: 'polygon', type: 'fill', source: 'v', paint: { 'fill-color': 'black', 'fill-opacity': 0.5 } },
      ],
    },
    run: (r) => r.renderView({ center: [180, 18], zoom: 0.8, width: 256, height: 256 }),
  },
  {
    name: 'globe fills + lines + SDF point/line symbols + projective image',
    maxPremul: 2,
    style: {
      version: 8,
      projection: { type: 'globe' },
      sprite: 'test://sprite',
      glyphs: 'test://glyphs/{fontstack}/{range}.pbf',
      sources: {
        v: { type: 'geojson', data: richGeoJson },
        img: { type: 'image', url: 'test://image.png', coordinates: [[-60, 55], [40, 48], [50, -25], [-70, -15]] },
      },
      layers: [
        { id: 'bg', type: 'background', paint: { 'background-color': '#dbeafe' } },
        { id: 'img', type: 'raster', source: 'img', paint: { 'raster-fade-duration': 0, 'raster-opacity': 0.8 } },
        { id: 'fill', type: 'fill', source: 'v', paint: { 'fill-color': '#10b981', 'fill-opacity': 0.45 } },
        { id: 'line', type: 'line', source: 'v', paint: { 'line-color': '#1e293b', 'line-width': 2.5 } },
        {
          id: 'txt-pt',
          type: 'symbol',
          source: 'v',
          layout: {
            'text-field': ['get', 'name'],
            'text-font': ['Test'],
            'text-size': 15,
            'text-pitch-alignment': 'map',
            'text-rotation-alignment': 'map',
          },
          paint: { 'text-color': '#111827', 'text-halo-color': '#ffffff', 'text-halo-width': 1.2 },
        },
        {
          id: 'txt-line',
          type: 'symbol',
          source: 'v',
          layout: {
            'symbol-placement': 'line-center',
            'text-field': ['get', 'name'],
            'text-font': ['Test'],
            'text-size': 14,
            'text-pitch-alignment': 'map',
          },
          paint: { 'text-color': '#7f1d1d', 'text-halo-color': '#ffffff', 'text-halo-width': 1.0 },
        },
      ],
    },
    run: (r) => r.renderView({ center: [0, 35], zoom: 1.4, bearing: 25, width: 160, height: 160 }),
  },
  {
    name: 'globe direct raster tiles + direct DEM hillshade + color-relief',
    maxPremul: 2,
    style: {
      version: 8,
      projection: { type: 'globe' },
      sources: {
        sat: { type: 'raster', tiles: ['test://raster/{z}/{x}/{y}.png'], tileSize: 256, maxzoom: 4 },
        dem: { type: 'raster-dem', tiles: ['test://dem/{z}/{x}/{y}.png'], tileSize: 256, maxzoom: 4, encoding: 'terrarium' },
      },
      layers: [
        { id: 'bg', type: 'background', paint: { 'background-color': '#0b132b' } },
        { id: 'sat', type: 'raster', source: 'sat', paint: { 'raster-fade-duration': 0, 'raster-opacity': 0.9 } },
        {
          id: 'relief',
          type: 'color-relief',
          source: 'dem',
          paint: {
            'color-relief-opacity': 0.45,
            'color-relief-color': ['interpolate', ['linear'], ['elevation'], 0, '#0284c7', 1600, '#84cc16', 3500, '#ffffff'],
          },
        },
        { id: 'shade', type: 'hillshade', source: 'dem', paint: { 'hillshade-exaggeration': 0.6 } },
      ],
    },
    run: (r) => r.renderView({ center: [15, 25], zoom: 1.2, bearing: -15, width: 160, height: 160 }),
  },
  {
    name: 'projected LCC direct raster + DEM',
    maxPremul: 2,
    style: {
      version: 8,
      sources: {
        sat: { type: 'raster', tiles: ['test://raster/{z}/{x}/{y}.png'], tileSize: 256, maxzoom: 4 },
        dem: { type: 'raster-dem', tiles: ['test://dem/{z}/{x}/{y}.png'], tileSize: 256, maxzoom: 4, encoding: 'terrarium' },
      },
      layers: [
        { id: 'bg', type: 'background', paint: { 'background-color': '#e2e8f0' } },
        { id: 'sat', type: 'raster', source: 'sat', paint: { 'raster-fade-duration': 0, 'raster-opacity': 0.8 } },
        { id: 'shade', type: 'hillshade', source: 'dem', paint: { 'hillshade-exaggeration': 0.5 } },
      ],
    },
    run: (r) => r.projected({ projjson: lcc }).render({ bbox: [-3e6, -1e6, 3e6, 4e6], size: 160 }),
  },
  {
    name: 'mercator layer-blend (multiply + screen) + SDF symbols',
    maxPremul: 1,
    style: {
      version: 8,
      sprite: 'test://sprite',
      glyphs: 'test://glyphs/{fontstack}/{range}.pbf',
      sources: {
        v: { type: 'geojson', data: richGeoJson },
        sat: { type: 'raster', tiles: ['test://raster/{z}/{x}/{y}.png'], tileSize: 256, maxzoom: 4 },
      },
      layers: [
        { id: 'bg', type: 'background', paint: { 'background-color': '#cbd5e1' } },
        { id: 'sat', type: 'raster', source: 'sat', paint: { 'raster-fade-duration': 0, 'raster-opacity': 0.9 } },
        { id: 'fill-mul', type: 'fill', source: 'v', paint: { 'fill-color': '#f59e0b', 'fill-opacity': 0.75, 'fill-layer-blend': 'multiply' } as Record<string, unknown> },
        { id: 'line-scr', type: 'line', source: 'v', paint: { 'line-color': '#38bdf8', 'line-width': 4, 'line-layer-blend': 'screen' } as Record<string, unknown> },
      ],
    },
    run: (r) => r.renderView({ center: [5, 34], zoom: 2.2, bearing: 10, width: 160, height: 160 }),
  },
];

for (const suite of simdSuites) {
  const [wr, nr] = [
    await WasmRenderer.init(suite.style, { wasm, loadResource }),
    await NodeRenderer.init(suite.style, { loadResource }),
  ];
  const [wi, ni] = [await suite.run(wr), await suite.run(nr)];
  assert.equal(ni.width, wi.width, `${suite.name}: width`);
  assert.equal(ni.height, wi.height, `${suite.name}: height`);
  const diff = rgbaDiff(Buffer.from(ni.data), Buffer.from(wi.data));
  assert.ok(
    diff.maxPremul <= suite.maxPremul,
    `${suite.name}: WASM vs Node mismatch (changed=${diff.changed} px, maxPremul=${diff.maxPremul}, maxRgba=${diff.maxRgba})`,
  );
  // Also verify non-empty render so a broken fixture cannot pass trivially.
  assert.ok(wi.data.some((v, i) => i % 4 !== 3 && v !== wi.data[i % 4]), `${suite.name}: rendered flat image`);
  if (diff.changed > 0) {
    console.log(`  ${suite.name}: ${diff.changed} px within tolerance (maxPremul=${diff.maxPremul}, maxRgba=${diff.maxRgba})`);
  }
}

// Loaders in plain JavaScript can return anything. A tile must never turn blank without an error.
{
  const view = { center: [0, 0] as [number, number], zoom: 0, width: 32, height: 32 };
  const png = await (await (await WasmRenderer.init({
    version: 8, sources: {}, layers: [{ id: 'b', type: 'background', paint: { 'background-color': '#0a0' } }],
  }, { wasm })).renderView({ ...view, width: 256, height: 256 })).toPng();
  const buffer = png.slice().buffer;
  const style = {
    version: 8 as const, sources: { s: { type: 'raster' as const, tiles: ['t/{z}/{x}/{y}'], tileSize: 512 } },
    layers: [{ id: 'l', source: 's', type: 'raster' as const }],
  };
  for (const Renderer of [WasmRenderer, NodeRenderer]) {
    const draw = async (body: unknown) =>
      (await Renderer.init(style, { wasm, loadResource: async () => body as ArrayBuffer })).renderView(view);
    const expected = (await draw(png)).data;
    assert.deepEqual([...expected.slice(0, 4)], [0, 170, 0, 255]);
    assert.deepEqual((await draw(buffer)).data, expected, 'ArrayBuffer');
    assert.deepEqual((await draw(Buffer.from(png))).data, expected, 'Buffer');
    assert.equal((await draw(null)).data[3], 0, 'null is a missing tile');
    for (const [body, name] of [['abc', 'String'], [undefined, 'Undefined'], [new Blob([buffer]), 'Blob'], [new Response('x'), 'Response'], [new DataView(buffer), 'DataView']] as const) {
      await assert.rejects(draw(body), {
        name: 'TypeError', message: `loadResource must resolve to a Uint8Array, an ArrayBuffer or null, not ${name} (t/0/0/0)`,
      });
    }
  }
}

// Direct projected batches agree between Wasm and Node-API on both MapRenderer and MapSession.
{
  const proj6677 = JSON.parse(readFileSync(new URL('../../../crates/epsg/data/6677.json', import.meta.url), 'utf8'));
  const crs6677 = { projjson: proj6677, tileMatrixSet: { origin: [-2097152, 2097152] as [number, number], extentAtZoom0: 4194304 } };
  const batchStyle: StyleSpecification = {
    version: 8,
    sources: { lots: { type: 'geojson', data: { type: 'FeatureCollection', features: [] } } },
    layers: [
      { id: 'bg', type: 'background', paint: { 'background-color': '#f8fafc' } },
      { id: 'lots', type: 'fill', source: 'lots', paint: { 'fill-color': ['get', 'color'], 'fill-opacity': 0.9 } },
      { id: 'edge', type: 'line', source: 'lots', paint: { 'line-color': '#1e293b', 'line-width': 2 } },
    ],
  };
  const batchView = { center: [139.7667, 35.6824] as [number, number], zoom: 16, width: 160, height: 120, bearing: 17, pixelRatio: 1.5 };
  const batch: ProjectedBatch = {
    revision: 1,
    features: [
      {
        type: 'Feature', id: 'p1', properties: { color: '#94d5bd' },
        geometry: {
          type: 'Polygon',
          coordinates: [[[-6050, -35240], [-6030, -35240], [-6030, -35220], [-6050, -35220], [-6050, -35240]]],
        },
      },
      {
        type: 'Feature', id: 'p2', properties: { color: '#f3c38c' },
        geometry: {
          type: 'Polygon',
          coordinates: [[[-6030, -35240], [-6010, -35240], [-6010, -35220], [-6030, -35220], [-6030, -35240]]],
        },
      },
    ],
  };
  const [wr, nr] = [await WasmRenderer.init(batchStyle, { wasm }), await NodeRenderer.init(batchStyle)];
  const [ws, ns] = [createWasmSession({ wasm, queryable: true, progressive: false }), createNodeSession({ queryable: true })];
  try {
    const [wi, ni] = [
      await wr.projected(crs6677).renderView(batchView, { batches: { lots: batch } }),
      await nr.projected(crs6677).renderView(batchView, { batches: { lots: batch } }),
    ];
    assert.deepEqual(ni.data, wi.data, 'projected batch MapRenderer parity');
    assert.equal((await ws.submit({ style: batchStyle, crs: crs6677, view: batchView, batches: { lots: batch } })).status, 'applied');
    assert.equal((await ns.submit({ style: batchStyle, crs: crs6677, view: batchView, batches: { lots: batch } })).status, 'applied');
    const [wf, nf] = [(await ws.render())!, (await ns.render())!];
    assert.deepEqual(nf.image.data, wf.image.data, 'projected batch MapSession parity');
    assert.deepEqual(wf.image.data, wi.data, 'MapSession vs MapRenderer batch parity');
    assert.ok(ws.presentFrame(wf, () => {}));
    assert.ok(ns.presentFrame(nf, () => {}));
    const [wm, nm] = [ws.presented.getSnapshot()!, ns.presented.getSnapshot()!];
    assert.deepEqual(
      nm.nearestVertices(nm.crsToScreen([-6030, -35240])!),
      wm.nearestVertices(wm.crsToScreen([-6030, -35240])!),
      'nearestVertices parity',
    );
  } finally {
    wr.dispose(); nr.dispose(); ws.dispose(); ns.dispose();
  }
}

console.log(`ok: @ml2d/render-node and @ml2d/render agree on ${cases.length} exact calls and ${simdSuites.length} SIMD suites`);
