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
