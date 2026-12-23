import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { MapRenderer } from '@ml2drender/wasm';
import { workerStyleForMode } from '../src/mode.ts';

test('Globe mode draws scattering and fades it out before the Mercator transition', async t => {
  const url = new URL('../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url);
  const wasm = await WebAssembly.compile(readFileSync(url));
  // An empty style isolates atmospheric alpha. Keep the visible hemisphere sunlit.
  const style = workerStyleForMode({
    version: 8, sources: {}, layers: [], light: { position: [1.5, 210, 150] },
  }, 'globe');
  const renderer = await MapRenderer.init(style, { wasm });
  t.after(() => renderer.dispose());
  const visible = async (zoom: number) => {
    const image = await renderer.renderView({ width: 192, height: 192, center: [0, 0], zoom });
    return image.data.some((value, i) => i % 4 === 3 && value > 0);
  };
  assert.equal(await visible(1), true);
  assert.equal(await visible(8), false);
  assert.equal(await visible(1), true);
});
