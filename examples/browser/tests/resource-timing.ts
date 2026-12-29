import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import type { WorkerModule, WorkerRequest, WorkerResponse } from '../src/render-worker.ts';
import { resourceTiming, traceResources, type Timing } from '../src/resource-timing.ts';

test('loader timing preserves responses and signals without exporting URLs or font details', async () => {
  const events: Timing[] = [];
  const trace = resourceTiming(e => events.push(e));
  const bytes = new Uint8Array(6).subarray(2, 5);
  const { signal } = new AbortController();
  const resource = trace.resource(async (url, input) => {
    assert.equal(input, signal);
    return url === 'missing' ? null : bytes;
  }, () => 'mvt');
  const glyphs = trace.glyphs(async (requests, input) => {
    assert.equal(input, signal);
    return requests.map(({ codepoints }) => codepoints.length ? bytes : null);
  });
  assert.equal(await resource('local://example', signal), bytes);
  assert.equal(await resource('missing', signal), null);
  const data = await glyphs([{ font: 'Test', codepoints: [65] }, { font: 'Other', codepoints: [] }], signal);
  assert.equal(data[0], bytes);
  assert.equal(data[1], null);
  assert.deepEqual(events.map(e => [e.kind, e.bytes, e.status]), [
    ['mvt', 3, 'ok'], ['mvt', 0, 'ok'], ['glyph', 3, 'ok'],
  ]);
  for (const event of events) {
    assert.deepEqual(Object.keys(event).sort(), ['bytes', 'end', 'kind', 'start', 'status']);
    assert(event.end >= event.start);
  }
});

test('cancellation and failures survive a broken recorder', async () => {
  const statuses: string[] = [];
  const trace = resourceTiming(event => { statuses.push(event.status); throw new Error('sink'); });
  const error = new Error('loader');
  const load = trace.resource(async (_, signal) => {
    signal?.throwIfAborted();
    throw error;
  }, () => 'resource');
  await assert.rejects(load('a'), e => e === error);
  await assert.rejects(load('a', AbortSignal.abort(error)), e => e === error);
  assert.deepEqual(statuses, ['error', 'aborted']);
});

test('demo timings distinguish DEM, glyphs and vector tiles without retaining entries', async t => {
  const measure = t.mock.method(performance, 'measure');
  const load = traceResources({
    glyphs: 'local://fonts/{fontstack}/{range}.pbf',
    sources: { dem: { type: 'raster-dem', tiles: ['local://terrain/{z}/{x}/{y}.png'] } },
  }, async () => new Uint8Array(4));
  for (const url of ['local://terrain/0/0/0.png', 'local://fonts/Test/0-255.pbf', 'local://0.mvt', 'local://sprite.png']) {
    await load(url);
  }
  const names = measure.mock.calls.map(call => call.arguments[0]);
  assert.deepEqual(names, ['ml2drender.dem', 'ml2drender.glyph', 'ml2drender.mvt', 'ml2drender.resource']);
  for (const name of names) assert.equal(performance.getEntriesByName(name).length, 0);
});

test('the opt-in glyph cache reuses a decoded range only within a worker generation', { timeout: 5000 }, async t => {
  const wasm = await WebAssembly.compile(readFileSync(new URL('../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));
  let reply: (m: WorkerResponse) => void;
  const worker = {
    onmessage: undefined as unknown as (event: { data: WorkerRequest | WorkerModule }) => void,
    postMessage(message: WorkerResponse) { reply(message); },
  };
  Object.assign(globalThis, { self: worker, ImageData: class {}, createImageBitmap: async () => ({ close() {} }) });
  await import('../src/render-worker.ts');
  const send = (data: WorkerRequest) => new Promise<WorkerResponse>(resolve => {
    reply = resolve;
    worker.onmessage({ data });
  });
  const range = new Uint8Array([10, 116, 26, 114, 8, 65, 18, 100, ...Array(100).fill(255),
    24, 4, 32, 4, 40, 6, 48, 20, 56, 10]);
  const fetch = t.mock.method(globalThis, 'fetch', async () => new Response(range));
  for (const generation of [1, 2, 3]) {
    worker.onmessage({ data: { kind: 'module', wasm, trace: true, sharedGlyphs: generation !== 1 } });
    const ready = await send({ kind: 'init', generation, cache: { ttlMs: 0, reuseStyle: true }, style: {
      version: 8, glyphs: 'local://font/{fontstack}/{range}.pbf',
      sources: { places: { type: 'geojson', data: { type: 'Point', coordinates: [0, 0] } } },
      layers: [{ id: 'labels', type: 'symbol', source: 'places', layout: { 'text-field': 'A', 'text-font': ['Test'] } }],
    } });
    assert.equal(ready.kind, 'ready');
    const before = fetch.mock.callCount();
    for (const id of [1, 2]) {
      const response = await send({ kind: 'render', generation, id, tile: { z: 0, x: 0, y: 0 } });
      assert.equal(response.kind, 'image');
    }
    assert.equal(fetch.mock.callCount() - before, generation === 1 ? 2 : 1);
  }
  worker.onmessage({ data: {kind: 'clear', generation: 4} });
});
