import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import { MapRenderer, projectedStyle } from '../src/index.ts';

const bytes = readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url));
const style = { version: 8 as const, sources: {}, layers: [] };
test('retry failed downloads, stream wasm and share compilation', async t => {
  const stream = t.mock.method(WebAssembly, 'compileStreaming');
  const fetch = t.mock.method(globalThis, 'fetch', async () => new Response(bytes, { headers: { 'Content-Type': 'application/wasm' } }));
  fetch.mock.mockImplementationOnce(async () => new Response(null, { status: 404 }));
  await assert.rejects(MapRenderer.init(style), /WASM not found/);
  const [a] = await Promise.all([MapRenderer.init(style), MapRenderer.init(style)]);
  assert.equal(fetch.mock.callCount(), 2);
  assert.equal(stream.mock.callCount(), 1);
  assert.equal((await a.renderTile({ z: 0, x: 0, y: 0 })).width, 256);
});

test('compile buffered bytes for non-wasm MIME types', async t => {
  const stream = t.mock.method(WebAssembly, 'compileStreaming');
  t.mock.method(globalThis, 'fetch', async () => new Response(bytes));
  const isolated = await import('../src/index.ts?buffered');
  await isolated.MapRenderer.init(style);
  assert.equal(stream.mock.callCount(), 0);
});

test('building a GL style does not require wasm or mutate the input', () => {
  const input = { version: 8 as const, sources: { roads: { type: 'vector' as const, tiles: ['original'] } }, layers: [] };
  const result = projectedStyle(input, 'mercator', id => 'local/' + id);
  assert.deepEqual(result.sources.roads, { type: 'vector', tiles: ['local/roads'] });
  assert.deepEqual(input.sources.roads.tiles, ['original']);
});
