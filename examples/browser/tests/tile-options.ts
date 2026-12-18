import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import { MapRenderer, type StyleSpecification } from '@ml2drender/wasm';
import { tileMargin } from '../src/tile-options.ts';

test('circles at tile boundaries match a single view on both demo grids', async () => {
  const wasm = await WebAssembly.compile(readFileSync(new URL('../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));
  const style: StyleSpecification = {
    version: 8,
    sources: { p: { type: 'geojson', data: { type: 'FeatureCollection', features: Array.from({ length: 400 }, (_, i) => ({
      type: 'Feature', properties: {}, geometry: { type: 'Point', coordinates: [(i % 20 - 10) * 4, Math.floor(i / 20) * 4 - 40] },
    })) } } },
    layers: [{ id: 'points', source: 'p', type: 'circle', paint: { 'circle-radius': 5, 'circle-color': 'red' } }],
  };
  const renderer = await MapRenderer.init(style, { wasm });
  const reference = await renderer.renderView({ center: [0, 0], zoom: 1, width: 1024, height: 1024 });
  assert.ok(reference.data.some(v => v > 0));
  for (const tileSize of [256, 512]) {
    const n = 1024 / tileSize;
    for (let y = 0; y < n; y++) for (let x = 0; x < n; x++) {
      const tile = await renderer.renderTile({ z: Math.log2(n), x, y, tileSize, margin: tileMargin(style) });
      const stride = tileSize * 4;
      for (let row = 0; row < tileSize; row++) {
        const offset = (y * tileSize + row) * 1024 * 4 + x * stride;
        assert.deepEqual(tile.data.subarray(row * stride, (row + 1) * stride), reference.data.subarray(offset, offset + stride));
      }
    }
  }
});
