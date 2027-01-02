import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { epsg, epsgCodes } from '@ml2d/projection/epsg';
import { MapRenderer as Wasm } from '../../ml2drender/src/index.ts';
import { MapRenderer as Native } from '../../ml2drender-node/src/index.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../../ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));
const style: Parameters<typeof Wasm.init>[0] = {
  version: 8,
  sources: { g: { type: 'geojson', data: { type: 'Point', coordinates: [141, 0] } } },
  layers: [{ id: 'point', type: 'circle', source: 'g', paint: { 'circle-radius': 4 } }],
};

for (const [backend, create] of [['WASM', () => Wasm.init(style, { wasm })], ['Node', () => Native.init(style)]] as const) {
  test(backend + ' loads every definition and inverts a point in its area of use', async t => {
    const renderer = await create();
    t.after(() => renderer.dispose());
    for (const code of epsgCodes) {
      const crs = epsg(code);
      const b = crs.projjson.bbox ?? crs.projjson.usages?.[0].bbox;
      assert.ok(b, crs.name);
      const east = b.east_longitude + (b.west_longitude > b.east_longitude ? 360 : 0);
      const lon = ((b.west_longitude + east) / 2 + 540) % 360 - 180;
      const lat = (b.south_latitude + b.north_latitude) / 2;
      const map = renderer.projected(crs);
      const xy = map.project([lon, lat]);
      assert.ok(xy, crs.name);
      const ll = map.unproject(xy);
      assert.ok(ll && Math.abs((ll[0] - lon + 540) % 360 - 180) < 1e-7 && Math.abs(ll[1] - lat) < 1e-7, crs.name);
    }
  });

  test(backend + ' draws a UTM box and its equivalent tile, and preserves the projection name', async t => {
    const renderer = await create();
    t.after(() => renderer.dispose());
    const map = renderer.projected(epsg('EPSG:32654'));
    const image = await map.render({ bbox: [468000, -32000, 532000, 32000], size: 64 });
    assert.equal(image.data[(32 * 64 + 32) * 4 + 3], 255);
    assert.equal(image.data[3], 0);
    const grid = { origin: [468000, 32000] as [number, number], extentAtZoom0: 64000 };
    const tiled = renderer.projected({ ...epsg(32654), tileMatrixSet: grid });
    const tile = await tiled.renderTile({ z: 0, x: 0, y: 0, tileSize: 64 });
    assert.deepEqual(tile.data, image.data);
    assert.equal(map.toStyle({ tiles: () => 'local://{z}/{x}/{y}' }).projection?.type, 'EPSG:32654');
  });
}
