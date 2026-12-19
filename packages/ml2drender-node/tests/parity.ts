// @ml2drender/node and @ml2drender/wasm are one API on two backends: the same calls give the same pixels, bytes
// and errors.
// Run: node tests/parity.ts (after pnpm build:native and pnpm build:wasm)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import type { StyleSpecification } from '@maplibre/maplibre-gl-style-spec';
import { MapRenderer as WasmRenderer } from '../../ml2drender/src/index.ts';
import { MapRenderer as NodeRenderer } from '../src/index.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../../ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));
const sprite = await (await (await NodeRenderer.init({ version: 8, sources: {}, layers: [{ id: 'b', type: 'background', paint: { 'background-color': '#36c' } }] }))
  .renderView({ center: [0, 0], zoom: 0, width: 16, height: 16 })).toPng();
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
const loadResource = async (url: string) => url.endsWith('.json')
  ? new TextEncoder().encode(JSON.stringify({ dot: { x: 0, y: 0, width: 16, height: 16, pixelRatio: 1 } }))
  : url.endsWith('.png') ? sprite : null;
const renderers = [await WasmRenderer.init(style, { wasm, loadResource }), await NodeRenderer.init(style, { loadResource })];

const longlat = { type: 'GeographicCRS', datum: { ellipsoid: { semi_major_axis: 6378137, inverse_flattening: 298.257223563 } } };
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
  ['renderView', (r) => r.renderView({ center: [0, 40], zoom: 2.5, bearing: 30, width: 300, height: 200, pixelRatio: 1.5, margin: 8 })],
  ['renderView with globalState and featureState', (r) => r.renderView({ center: [0, 40], zoom: 2.5, width: 128, height: 128 }, { globalState: { bg: '#224466' }, featureState: [{ source: 'g', id: 2, state: { color: '#00ff00' } }] })],
  ['renderView back to default state', (r) => r.renderView({ center: [0, 40], zoom: 2.5, width: 128, height: 128 })],
  ['renderTile', (r) => r.renderTile({ z: 2, x: 1, y: 1 })],
  ['renderTile 512 @2x', (r) => r.renderTile({ z: 3, x: 3, y: 2, tileSize: 512, pixelRatio: 2, margin: 16 })],
  ['render', (r) => r.render({ bbox: [-40, 10, 40, 65], size: 256 })],
  ['render across the antimeridian', (r) => r.render({ bbox: [170, -10, -170, 10], size: 128 })],
  ['projected render', (r) => r.projected({ projjson: lcc }).render({ bbox: [-3e6, -1e6, 3e6, 4e6], size: 256 })],
  ['projected renderTile', (r) => r.projected({ projjson: lcc, tileMatrixSet: grid }).renderTile({ z: 1, x: 1, y: 0 })],
  ['projected renderView', (r) => r.projected({ projjson: lcc, tileMatrixSet: grid }).renderView({ center: [0, 40], zoom: 1, bearing: -20, width: 200, height: 150 })],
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
];

/** What a call gives, comparable across the packages: an image with its encodings, bytes, a value or an error. */
async function outcome(call: () => Promise<unknown>) {
  try {
    const value = await call();
    if (value && typeof value === 'object' && 'toPng' in value) {
      const image = value as Awaited<ReturnType<R['renderView']>>;
      const [png, webp, jpeg] = await Promise.all([image.toPng(), image.toWebp(), image.toJpeg(80)]);
      return { width: image.width, height: image.height, data: [...image.data], png: [...png], webp: [...webp], jpeg: [...jpeg] };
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
console.log(`ok: @ml2drender/node and @ml2drender/wasm agree on ${cases.length} calls`);
