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

test('symbol coverage takes priority over hillshade in either layer order', () => {
  const style: StyleSpecification = {
    version: 8,
    sources: {
      dem: { type: 'raster-dem', tiles: ['dem/{z}/{x}/{y}'] },
      points: { type: 'geojson', data: { type: 'FeatureCollection', features: [] } },
    },
    layers: [
      { id: 'relief', type: 'hillshade', source: 'dem' },
      { id: 'labels', type: 'symbol', source: 'points' },
    ],
  };
  assert.equal(tileMargin(style), 64);
  assert.equal(tileMargin({ ...style, layers: [...style.layers].reverse() }), 64);
});

test('point labels cross tile boundaries without a source buffer', async () => {
  const wasm = await WebAssembly.compile(readFileSync(new URL('../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));
  // Offline glyph PBF with just "A": a 4x4 square with a three-pixel SDF border.
  const bitmap = new Uint8Array(100);
  for (let y = 3; y < 7; y++) bitmap.fill(255, y * 10 + 3, y * 10 + 7);
  const glyph = [8, 65, 18, bitmap.length, ...bitmap, 24, 4, 32, 4, 48, 16, 56, 8];
  const range = new Uint8Array([10, glyph.length + 2, 26, glyph.length, ...glyph]);
  // Layer "p" with one point just east of the seam. Only the eastern tile has it.
  const feature = [24, 1, 34, 5, 9, 128, 1, 128, 48]; // MoveTo(64, 3072), extent 4096
  const layer = [120, 2, 10, 1, 112, 18, feature.length, ...feature];
  const mvt = new Uint8Array([26, layer.length, ...layer]);
  for (const vector of [true, false]) {
    const style: StyleSpecification = {
      version: 8,
      glyphs: 'local://glyphs/{fontstack}/{range}.pbf',
      sources: { p: vector
        ? { type: 'vector', tiles: ['local://tiles/{z}/{x}/{y}'] }
        : { type: 'geojson', buffer: 0, data: { type: 'Point', coordinates: [0.25, 5] } } },
      layers: [{ id: 'labels', type: 'symbol', source: 'p', ...(vector ? { 'source-layer': 'p' } : {}), layout: {
        'text-field': 'AAAAAAAA', 'text-font': ['Test'], 'text-size': 24, 'text-allow-overlap': true,
      } }],
    };
    const renderer = await MapRenderer.init(style, {
      wasm, cache: { ttlMs: 0 },
      loadResource: async url => {
        if (url.startsWith('local://glyphs/')) return range;
        return url === 'local://tiles/4/8/7' || url === 'local://tiles/5/16/15' ? mvt : null;
      },
    });
    for (const tileSize of [256, 512]) {
      for (const pixelRatio of [1, 2]) for (const x of [15, 16]) {
        const tile = { z: 5, x, y: 15, tileSize, pixelRatio };
        const actual = await renderer.renderTile({ ...tile, margin: tileMargin(style) });
        const label = `${vector ? 'MVT' : 'GeoJSON'} tile ${x} at ${tileSize}px @${pixelRatio}x`;
        assert.ok(actual.data.some(v => v > 0), `empty label on ${label}`);
        const reference = await renderer.renderTile({ ...tile, margin: 96 });
        assert.deepEqual(actual.data, reference.data, label);
      }
    }
  }
});
