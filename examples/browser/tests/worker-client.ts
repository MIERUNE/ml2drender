import assert from 'node:assert/strict';
import test from 'node:test';
import { assetMatcher, assetPool, requestAsset } from '../src/shared-assets.ts';
import type { WorkerRequest, WorkerResponse } from '../src/render-worker.ts';

const posted: WorkerRequest[] = [];
let reply: (response: WorkerResponse) => void;
class MockWorker {
  onmessage!: (event: { data: WorkerResponse }) => void;
  constructor() {
    reply = data => this.onmessage({ data });
  }
  postMessage(message: WorkerRequest) {
    posted.push(message);
  }
}

Object.assign(globalThis, { Worker: MockWorker, matchMedia: () => ({ matches: true }) });
const { TileWorker } = await import('../src/worker-client.ts');

test('abort drops queued tiles and closes late images without releasing a busy slot early', async () => {
  const pool = new TileWorker();
  const init = pool.init({ version: 8, sources: {}, layers: [] });
  reply({ kind: 'ready', generation: 1 });
  await init;
  const request = posted[0];
  assert.ok(request.kind === 'init');
  assert.deepEqual(request.cache, { ttlMs: 0, reuseStyle: true });
  const obsolete = new AbortController();
  const live = new AbortController();
  const tile = { z: 2, x: 0, y: 0 };
  const cancelled = [0, 1, 2].map(x =>
    assert.rejects(pool.render({ ...tile, x }, undefined, obsolete.signal), { name: 'AbortError' }));
  obsolete.abort();
  await Promise.all(cancelled);
  const result = pool.getTile({ ...tile, source: 'roads' }, { projjson: {} }, live.signal);
  assert.deepEqual(posted.map(m => m.kind), ['init', 'render', 'render']);
  let closed = 0;
  const bitmap = { close: () => closed++ } as ImageBitmap;
  for (const id of [1, 2]) reply({ kind: 'image', generation: 1, id, bitmap, renderMs: 0 });
  assert.equal(closed, 2);
  assert.deepEqual(posted.map(m => m.kind), ['init', 'render', 'render', 'source']);
  const data = new ArrayBuffer(1);
  reply({ kind: 'source', generation: 1, id: 4, data, renderMs: 0 });
  assert.equal((await result).data, data);
});

test('style replacement rejects both posted and waiting tiles', async () => {
  const pool = new TileWorker();
  const style = { version: 8 as const, sources: {}, layers: [] };
  const init = pool.init(style);
  reply({ kind: 'ready', generation: 1 });
  await init;
  const signal = new AbortController().signal;
  const requests = [0, 1, 2].map(x =>
    assert.rejects(pool.render({ z: 2, x, y: 0 }, undefined, signal), /Style changed/));
  const next = pool.init(style);
  reply({ kind: 'ready', generation: 2 });
  await Promise.all([...requests, next]);
});

test('touch workers drain both Mercator requests before starting another pair', async () => {
  posted.length = 0;
  const pool = new TileWorker();
  const signal = new AbortController().signal;
  const jobs = [0, 1, 2, 3].map(x => pool.render({ z: 2, x, y: 0 }, undefined, signal));
  const finish = (id: number) => reply({ kind: 'image', generation: 0, id, bitmap: {} as ImageBitmap, renderMs: id });
  assert.equal(posted.length, 2);
  finish(2);
  assert.equal(posted.length, 2);
  finish(1);
  assert.equal(posted.length, 4);
  finish(4);
  finish(3);
  assert.deepEqual((await Promise.all(jobs)).map(r => r.renderMs), [1, 2, 3, 4]);
});

test('projected renders and exports run alone, including across failures', async () => {
  posted.length = 0;
  const pool = new TileWorker();
  const signal = new AbortController().signal;
  const tile = { z: 2, x: 0, y: 0 };
  const crs = { projjson: {} };
  const first = pool.render(tile, undefined, signal);
  const failed = assert.rejects(pool.render(tile, crs, signal), /projection error/);
  const source = pool.getTile({ ...tile, source: 'roads' }, crs, signal);
  const last = pool.render(tile, undefined, signal);
  const finish = (id: number) => reply({ kind: 'image', generation: 0, id, bitmap: {} as ImageBitmap, renderMs: 0 });
  assert.equal(posted.length, 1);
  finish(1);
  assert.equal(posted.length, 2);
  reply({ kind: 'error', generation: 0, id: 2, message: 'projection error' });
  assert.equal(posted.length, 3);
  reply({ kind: 'source', generation: 0, id: 3, data: new ArrayBuffer(0), renderMs: 0 });
  assert.equal(posted.length, 4);
  finish(4);
  await Promise.all([first, failed, source, last]);
});

test('only style assets use the shared path, including sprite variants and glyph ranges', () => {
  const shared = assetMatcher({
    version: 8, layers: [],
    sources: { roads: { type: 'vector', url: 'roads.json' } },
    sprite: [{ id: 'a', url: 'icons?v=1' }, { id: 'b', url: 'https://example.org' }],
    glyphs: 'font/{fontstack}/{range}.pbf?v=1',
  });
  for (const url of ['roads.json', 'icons@2x.png?v=1', 'icons.json?v=1', 'https://example.org/.json', 'font/A B/0-255.pbf?v=1']) {
    assert.ok(shared(url), url);
  }
  for (const url of ['tiles/0/0/0.pbf', 'font/2/3.pbf?v=1', 'icons.png?v=2', 'tile.png', 'data.geojson']) {
    assert.ok(!shared(url), url);
  }
});

test('simultaneous requests share a fetch, with independent bytes and no completed cache', async t => {
  const pool = assetPool();
  const load = () => requestAsset(port => void pool('sprite.png', port));
  const fetch = t.mock.method(globalThis, 'fetch', async () => new Response(new Uint8Array([7])));
  const [a, b] = await Promise.all([load(), load()]);
  assert.equal(fetch.mock.callCount(), 1);
  a![0] = 42;
  assert.equal(b![0], 7);
  await load();
  assert.equal(fetch.mock.callCount(), 2);
});

test('workers share HTTP failures and retry, with 404 treated as missing', async t => {
  const pool = assetPool();
  const load = () => requestAsset(port => void pool('source.json', port));
  let status = 503;
  const fetch = t.mock.method(globalThis, 'fetch', async () => new Response(null, { status }));
  await Promise.all([assert.rejects(load(), /HTTP 503/), assert.rejects(load(), /HTTP 503/)]);
  assert.equal(fetch.mock.callCount(), 1);
  status = 404;
  assert.equal(await load(), null);
  assert.equal(fetch.mock.callCount(), 2);
});

test('style replacement isolates pending assets and answers stale worker requests', async t => {
  const pool = new TileWorker();
  const style = { version: 8 as const, sources: {}, layers: [] };
  const load = (generation: number) => requestAsset(port => reply({ kind: 'asset', generation, url: 'sprite.png', reply: port }));
  const first = Promise.withResolvers<Response>();
  let calls = 0;
  t.mock.method(globalThis, 'fetch', () => ++calls === 1 ? first.promise : Promise.resolve(new Response(null, { status: 404 })));
  const init = pool.init(style);
  reply({ kind: 'ready', generation: 1 });
  await init;
  const old = load(1);
  const next = pool.init(style);
  reply({ kind: 'ready', generation: 2 });
  await next;
  await assert.rejects(load(1), /Style changed/);
  const current = load(2);
  first.resolve(new Response(new Uint8Array([7])));
  assert.equal(await current, null);
  assert.equal((await old)![0], 7);
  assert.equal(calls, 2);
});
