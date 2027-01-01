import assert from 'node:assert/strict';
import test from 'node:test';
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
  assert.deepEqual(posted.map(m => m.kind), ['init', 'render', 'render', 'cancel', 'cancel']);
  assert.deepEqual(posted.slice(3), [1, 2].map(id => ({ kind: 'cancel', generation: 1, id })));
  let closed = 0;
  const bitmap = { close: () => closed++ } as ImageBitmap;
  for (const id of [1, 2]) reply({ kind: 'image', generation: 1, id, bitmap, renderMs: 0 });
  assert.equal(closed, 2);
  assert.deepEqual(posted.map(m => m.kind), ['init', 'render', 'render', 'cancel', 'cancel', 'source']);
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
  pool.prepare(false);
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
  pool.prepare(false);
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
  reply({ kind: 'error', generation: 0, id: 2, message: 'projection error', gpu: false });
  assert.equal(posted.length, 3);
  reply({ kind: 'source', generation: 0, id: 3, data: new ArrayBuffer(0), renderMs: 0 });
  assert.equal(posted.length, 4);
  finish(4);
  await Promise.all([first, failed, source, last]);
});
