import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import { MapRenderer, type StyleSpecification } from '@ml2drender/wasm';
import { tileMargin } from '../src/tile-options.ts';

const style: StyleSpecification = {
  version: 8,
  sources: { dem: { type: 'raster-dem', tiles: ['dem/{z}/{x}/{y}'], tileSize: 256, encoding: 'mapbox' } },
  layers: [{ id: 'relief', type: 'hillshade', source: 'dem' }],
};

test('hillshade uses neighboring elevations without reducing heatmap coverage', () => {
  assert.equal(tileMargin(style), 8);
  assert.equal(tileMargin({
    ...style,
    sources: { ...style.sources, points: { type: 'geojson', data: { type: 'FeatureCollection', features: [] } } },
    layers: [...style.layers, { id: 'heat', type: 'heatmap', source: 'points' }],
  }), 64);
});

test('hillshade tiles match a padded view on both demo grids', async () => {
  const wasm = await WebAssembly.compile(readFileSync(new URL('../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));
  const encoder = await MapRenderer.init({ version: 8, sources: {}, layers: [] }, { wasm });
  // A continuous surface across source tiles, encoded as Mapbox Terrain RGB.
  const loadResource = async (url: string) => {
    const [, , x, y] = url.split('/').map(Number);
    const image = await encoder.renderTile({ z: 0, x: 0, y: 0, tileSize: 256 });
    const pixels = Buffer.from(image.data.buffer, image.data.byteOffset, image.data.byteLength);
    for (let row = 0; row < 256; row++) {
      const dy = 1800 * Math.cos((y * 256 + row) / 13);
      for (let col = 0; col < 256; col++) {
        const h = 500 + Math.round(1200 * Math.sin((x * 256 + col) / 15) + dy);
        const offset = (row * 256 + col) * 4;
        pixels.writeUIntBE((10000 + h) * 10, offset, 3);
        pixels[offset + 3] = 255;
      }
    }
    return image.toPng();
  };
  const make = () => MapRenderer.init(style, { wasm, loadResource });
  const reference = await (await make()).renderView({ center: [0, 0], zoom: 6, width: 1024, height: 1024, margin: 64 });
  assert.ok(reference.data.some(v => v > 0));
  const expected = new Uint32Array(reference.data.buffer, reference.data.byteOffset, 1024 * 1024);
  for (const tileSize of [256, 512]) {
    // Separate caches keep the reference's neighbors out of the tile render.
    const renderer = await make();
    const n = 1024 / tileSize;
    const z = 5 + Math.log2(n);
    const start = (2 ** z - n) / 2;
    let differences = 0;
    for (let y = 0; y < n; y++) for (let x = 0; x < n; x++) {
      const tile = await renderer.renderTile({ z, x: start + x, y: start + y, tileSize, margin: tileMargin(style) });
      const pixels = new Uint32Array(tile.data.buffer, tile.data.byteOffset, tileSize * tileSize);
      for (let row = 0; row < tileSize; row++) {
        const offset = (y * tileSize + row) * 1024 + x * tileSize;
        for (let col = 0; col < tileSize; col++) {
          if (pixels[row * tileSize + col] !== expected[offset + col]) differences++;
        }
      }
    }
    assert.equal(differences, 0, `${tileSize}px grid`);
  }
});
