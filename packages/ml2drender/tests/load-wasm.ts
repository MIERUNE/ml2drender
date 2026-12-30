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
  const [a, b] = await Promise.all([
    MapRenderer.init(style),
    MapRenderer.init(style, { memoryLimit: 16 << 20, cache: { ttlMs: 0 } }),
  ]);
  assert.equal(fetch.mock.callCount(), 2);
  assert.equal(stream.mock.callCount(), 1);
  assert.equal((await a.renderTile({ z: 0, x: 0, y: 0 })).width, 256);
  await assert.rejects(b.renderView({ center: [0, 0], zoom: 0, width: 2048, height: 2048 }), /memory budget/);
  a.dispose();
  b.dispose();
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

test('edits to a returned image do not change retained pixels on the next pan', async () => {
  const map = await MapRenderer.init({
    version: 8, sources: {}, layers: [
      { id: 'bg', type: 'background', paint: { 'background-color': '#904030', 'background-opacity': 0.5 } },
    ],
  }, { wasm: await WebAssembly.compile(bytes) });
  const draw = (dx: number) => map.renderView({
    center: [dx * 360 / 8192, 0], zoom: 4, width: 64, height: 64, margin: 0,
  });
  const first = await draw(0);
  const retained = await draw(1);
  assert.deepEqual(retained.data, first.data);
  retained.data.fill(0);
  const moved = await draw(3);
  map.dispose();
  assert.deepEqual(moved.data, first.data);
  assert.ok(moved.data[3] > 0);
  assert.ok(retained.data.every(byte => byte === 0));
  assert.deepEqual(await moved.toPng(), await first.toPng());
});
