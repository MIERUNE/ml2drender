// `projected(crs).renderView` is GL JS's camera on the CRS's grid: `center` lands on the middle of the
// image, a CSS pixel is `extentAtZoom0 / (512 * 2^zoom)` CRS units, and `bearing` turns the map around `center`.
// Run: node tests/projected-view.ts (after pnpm build:wasm)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { MapRenderer, projectedStyle, type StyleSpecification } from '../src/index.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
// Web Mercator, whose formulas fit in a line each.
const R = 6378137;
const projjson = {
  type: 'ProjectedCRS',
  base_crs: { datum: { ellipsoid: { semi_major_axis: R, inverse_flattening: 298.257223563 } } },
  conversion: { method: { name: 'Popular Visualisation Pseudo Mercator' }, parameters: [] },
};
const forward = ([lng, lat]: number[]) => [R * lng * Math.PI / 180, R * Math.log(Math.tan(Math.PI / 4 + lat * Math.PI / 360))];
const inverse = ([x, y]: number[]) => [x / R * 180 / Math.PI, (2 * Math.atan(Math.exp(y / R)) - Math.PI / 2) * 180 / Math.PI];
const crs = { name: 'EPSG:3857', projjson, tileMatrixSet: { origin: [13000000, 6000000] as [number, number], extentAtZoom0: 4000000 } };

const center: [number, number] = [139.76, 35.68];
const zoom = 6.5;
const unit = crs.tileMatrixSet.extentAtZoom0 / (512 * 2 ** zoom);
const [x, y] = forward(center);
// A point 100 px east and 40 px north of the center.
const other = inverse([x + 100 * unit, y + 40 * unit]);
const point = (coordinates: number[]) => ({ type: 'Feature' as const, properties: {}, geometry: { type: 'Point' as const, coordinates } });
const style: StyleSpecification = {
  version: 8,
  sources: { g: { type: 'geojson', data: { type: 'FeatureCollection', features: [point(center), point(other)] } } },
  layers: [{ id: 'c', type: 'circle', source: 'g', paint: { 'circle-radius': 3, 'circle-color': '#f00' } }],
};

const renderer = await MapRenderer.init(style, { wasm });
await assert.rejects(renderer.projected(crs).renderView({ center, zoom, pitch: 30, width: 256, height: 128 }), /pitch/);
const image = await renderer.projected(crs).renderView({ center, zoom, width: 256, height: 128 });
const alpha = (px: number, py: number) => image.data[(py * image.width + px) * 4 + 3];
assert.deepEqual([image.width, image.height], [256, 128]);
assert.equal(alpha(128, 64), 255, 'the center is in the middle');
assert.equal(alpha(228, 24), 255, 'a pixel is extentAtZoom0 / (512 * 2^zoom) CRS units');
assert.equal(alpha(178, 44), 0);
// Bearing 90: east is up, north to the left.
const turned = await renderer.projected(crs).renderView({ center, zoom, bearing: 90, width: 256, height: 256 });
const turnedAlpha = (px: number, py: number) => turned.data[(py * turned.width + px) * 4 + 3];
assert.equal(turnedAlpha(128, 128), 255, 'the map turns around the center');
assert.equal(turnedAlpha(88, 28), 255, '100 px east is 100 px up, 40 px north is 40 px left');
assert.equal(turnedAlpha(228, 88), 0);
await assert.rejects(renderer.projected(crs).renderView({ center, zoom, bearing: NaN, width: 256, height: 128 }), RangeError);
// `render` draws the same from the box in CRS units (bearing 0).
const bbox: [number, number, number, number] = [x - 128 * unit, y - 64 * unit, x + 128 * unit, y + 64 * unit];
const box = await renderer.projected(crs).render({ bbox, size: 256 });
assert.deepEqual([box.width, box.height, box.data], [256, 128, image.data]);
for (const bbox of [[0, 0, NaN, 1], [0, 0, Infinity, 1], [-1e308, 0, 1e308, 1], [0, 0, 0, 0], [0, 0, 1, 0], [1, 0, 0, 1]] as const) {
  await assert.rejects(renderer.projected(crs).render({ bbox: [...bbox], size: 256 }), RangeError, String(bbox));
}
// A box needs only the PROJJSON; tiles and cameras need the grid, and `toStyle` the name.
const bare = renderer.projected({ projjson });
assert.deepEqual((await bare.render({ bbox, size: 256 })).data, box.data);
await assert.rejects(bare.renderTile({ z: 0, x: 0, y: 0 }), TypeError);
await assert.rejects(bare.renderView({ center, zoom, width: 256, height: 128 }), TypeError);
assert.throws(() => bare.toStyle({ tiles: () => '' }), TypeError);
// GL JS's grid as an OGC TileMatrixSet (256 px tiles): the same tiles and cameras.
const { origin, extentAtZoom0 } = crs.tileMatrixSet;
const tileMatrices = [0, 1, 2].map((z) => ({ cellSize: extentAtZoom0 / 256 / 2 ** z, pointOfOrigin: origin, tileWidth: 256, tileHeight: 256, matrixWidth: 2 ** z, matrixHeight: 2 ** z }));
const ogc = renderer.projected({ projjson, tileMatrixSet: { tileMatrices } });
const tile = { z: 2, x: 3, y: 1, tileSize: 64 };
assert.deepEqual((await ogc.renderTile(tile)).data, (await renderer.projected(crs).renderTile(tile)).data);
assert.deepEqual((await ogc.renderView({ center, zoom, width: 256, height: 128 })).data, image.data);
await assert.rejects(ogc.renderTile({ ...tile, z: 3 }), RangeError);
await assert.rejects(renderer.projected({ projjson, tileMatrixSet: { tileMatrices: [] } }).renderTile(tile), RangeError);
// `toStyle` matches `projectedStyle` and stays isolated from post-init mutations of inline GeoJSON styles.
const expectedProjected = projectedStyle(style, crs.name, (source) => `https://example.test/${source}/{z}/{x}/{y}.pbf`);
(style.sources.g as { attribution?: string }).attribution = 'mutated';
style.layers[0].id = 'mutated';
assert.deepEqual(
  renderer.projected(crs).toStyle({ tiles: (source) => `https://example.test/${source}/{z}/{x}/{y}.pbf` }),
  expectedProjected,
);

// Changing or disposing a CRS on one shared instance must never leave stale handles.
const shared = await MapRenderer.init({ version: 8, sources: {}, layers: [] }, { wasm, cache: { ttlMs: 0 } });
const peer = await MapRenderer.init({ version: 8, sources: {}, layers: [] }, { wasm, cache: { ttlMs: 0 } });
const mercator = shared.projected(crs);
const original = mercator.project(center);
assert.ok(original);
const rotated = peer.projected({ projjson: { ...projjson, conversion: { ...projjson.conversion,
  parameters: [{ name: 'Longitude of natural origin', value: 10 }] } } });
assert.notDeepEqual(rotated.project(center), original);
assert.deepEqual(mercator.project(center), original);
assert.throws(() => peer.projected({ projjson: {} }).project(center));
assert.deepEqual(mercator.project(center), original);
peer.dispose();
assert.deepEqual(mercator.project(center), original);
const roundTrip = mercator.unproject(original);
assert.ok(roundTrip && center.every((v, i) => Math.abs(roundTrip[i] - v) < 1e-9));
shared.dispose();
assert.throws(() => mercator.project(center), /disposed/);
renderer.dispose();

// Center each box on PROJ 9.9's independent result for 45°E, 50°N.
// The vertical perspective case deliberately uses EPSG IDs rather than names.
const sample = await MapRenderer.init({
  version: 8,
  sources: { g: { type: 'geojson', data: point([45, 50]) } },
  layers: [{ id: 'point', type: 'circle', source: 'g', paint: { 'circle-radius': 4 } }],
}, { wasm });
const meridian = { name: 'Longitude of natural origin', value: 10 };
const epsg = (code: number) => ({ authority: 'EPSG', code });
const satellite = [meridian, { name: 'Satellite Height', value: 35785831 }];
const projections = [
  ['Geostationary Satellite (Sweep X)', satellite, 2153716.91, 4461873.90],
  ['Geostationary Satellite (Sweep Y)', satellite, 2170525.50, 4453753.76],
  ['Transverse Mercator', [
    { ...meridian, value: 45 }, { name: 'Scale factor at natural origin', value: 0.9996 },
    { name: 'False easting', value: 500000 },
  ], 500000, 5538630.70],
  ['PROJ hammer', [{ name: 'lon_0', value: 10 }], 2745528.23, 5440522.17],
  ['Aitoff', [meridian], 2842795.64, 5633266.67],
  ['Eckert IV', [meridian], 2790836.66, 6071482.41],
  ['Eckert VI', [meridian], 2520504.08, 6104019.10],
  ['Gnomonic', [meridian, { name: 'Latitude of natural origin', value: 30 }], 2808713.64, 3037338.34],
  ['Vertical Perspective', [
    { id: epsg(8834), value: 30 }, { id: epsg(8835), value: 10 },
    { id: epsg(8836), value: 0 }, { id: epsg(8840), value: 35785831 },
  ], 2285953.78, 2480986.92],
] as const;
try {
  for (const [name, parameters, cx, cy] of projections) {
    const method = name === 'Vertical Perspective' ? { id: epsg(9838) } : { name };
    const crs = { projjson: { ...projjson, conversion: { method, parameters } } };
    const frame = await sample.projected(crs).render({
      bbox: [cx - 64000, cy - 64000, cx + 64000, cy + 64000], size: 128,
    });
    assert.equal(frame.data[(64 * frame.width + 64) * 4 + 3], 255, name);
    assert.equal(frame.data[3], 0, name);
  }
} finally {
  sample.dispose();
}
console.log('ok: projected renderView, render and PROJ reference points');
