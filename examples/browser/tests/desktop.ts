import assert from 'node:assert/strict';
import test from 'node:test';
import type { WorkerModule, WorkerRequest, WorkerResponse } from '../src/render-worker.ts';

const workers: MockWorker[] = [];
class MockWorker {
  onmessage!: (event: { data: WorkerResponse }) => void;
  posted: (WorkerRequest | WorkerModule)[] = [];
  constructor() { workers.push(this); }
  postMessage(message: WorkerRequest | WorkerModule) { this.posted.push(message); }
  finish(id: number) {
    const request = this.posted.find(m => 'id' in m && m.id === id);
    this.onmessage({ data: request?.kind === 'render' || request?.kind === 'view'
      ? { kind: 'image', generation: 0, id, bitmap: { close() {} } as ImageBitmap, renderMs: id }
      : { kind: 'source', generation: 0, id, data: new ArrayBuffer(0), renderMs: id } });
  }
}

Object.assign(globalThis, { Worker: MockWorker, matchMedia: () => ({ matches: false }) });
Object.defineProperty(navigator, 'hardwareConcurrency', { value: 3 });
const { TileWorker } = await import('../src/worker-client.ts');

test('desktop workers prefer siblings on ties and overlap at most two projected tiles', async () => {
  const pool = new TileWorker();
  pool.prepare(false);
  const [a, b] = workers;
  const signal = new AbortController().signal;
  const get = (x: number) => pool.getTile({ source: 'v', z: 4, x, y: 0 }, { projjson: {} }, signal);
  const first = get(2);
  assert.equal(b.posted[0].id, 1);
  b.finish(1);
  await first;
  const rest = [3, 2, 3, 2, 3].map(get);
  assert.deepEqual(a.posted.map(m => m.id), [3, 5]);
  assert.deepEqual(b.posted.map(m => m.id), [1, 2, 4]);
  b.finish(4);
  assert.equal(b.posted.at(-1)!.id, 6);
  b.finish(2);
  b.finish(6);
  a.finish(5);
  a.finish(3);
  assert.deepEqual((await Promise.all(rest)).map(r => r.renderMs), [2, 3, 4, 5, 6]);
});

test('a GL pane needs no worker and a continuous pane starts one before Wasm is ready', async () => {
  workers.length = 0;
  const pool = new TileWorker(2);
  assert.equal(workers.length, 0);
  pool.prepare(true);
  assert.equal(workers.length, 1);
  const wasm = new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]));
  pool.setModule(wasm);
  const style = { version: 8 as const, sources: {}, layers: [] };
  const first = pool.init(style, true);
  const [a] = workers;
  assert.deepEqual(a.posted.map(m => m.kind), ['module', 'init']);
  a.onmessage({ data: { kind: 'ready', generation: 1 } });
  await first;
  assert.equal(workers.length, 1);

  const tiles = pool.init(style);
  const b = workers[1];
  assert.equal(workers.length, 2);
  assert.deepEqual(b.posted.map(m => m.kind), ['module', 'init']);
  assert.equal(b.posted[0], a.posted[0]);
  for (const worker of workers) worker.onmessage({ data: { kind: 'ready', generation: 2 } });
  await tiles;
});

test('continuous mode initializes only worker zero and clears idle workers until tiled mode resumes', async () => {
  workers.length = 0;
  const pool = new TileWorker();
  pool.prepare(false);
  const [a, b] = workers;
  const style = { version: 8 as const, sources: {}, layers: [] };

  const continuousInit = pool.init(style, true);
  assert.equal(a.posted.length, 1);
  assert.equal(a.posted[0].kind, 'init');
  assert.equal(a.posted[0].continuous, true);
  assert.deepEqual(b.posted, [{ kind: 'clear', generation: 1 }]);
  a.onmessage({ data: { kind: 'ready', generation: 1 } });
  await continuousInit;

  const tiledInit = pool.init(style, false);
  assert.equal(a.posted[1].kind, 'init');
  assert.equal(b.posted[1].kind, 'init');
  a.onmessage({ data: { kind: 'ready', generation: 2 } });
  b.onmessage({ data: { kind: 'ready', generation: 2 } });
  await tiledInit;
});

test('Mercator tiles start in pairs and refill up to four on the same desktop worker', async () => {
  workers.length = 0;
  const pool = new TileWorker();
  pool.prepare(false);
  const signal = new AbortController().signal;
  const tiles = Array.from({ length: 12 }, (_, x) => pool.render({ z: 4, x, y: 0 }, undefined, signal));
  assert.deepEqual(workers.map(w => w.posted.length), [2, 2]);
  const [first, second] = workers;
  first.finish(first.posted[0].id);
  assert.deepEqual(workers.map(w => w.posted.length), [5, 2]);
  first.finish(first.posted[1].id);
  assert.equal(first.posted.length, 6);
  for (const request of first.posted.slice(2)) first.finish(request.id);
  for (const request of second.posted) second.finish(request.id);
  await Promise.all(tiles);
});

test('a projected tile in flight keeps the worker at two jobs', async () => {
  workers.length = 0;
  const pool = new TileWorker(1);
  pool.prepare(false);
  const [worker] = workers;
  const signal = new AbortController().signal;
  const projected = pool.render({ z: 4, x: 0, y: 0 }, { projjson: {} }, signal);
  const tiles = [1, 2, 3, 4].map(x => pool.render({ z: 4, x, y: 0 }, undefined, signal));
  worker.finish(2);
  assert.equal(worker.posted.length, 3);
  worker.finish(1);
  assert.equal(worker.posted.length, 4);
  for (const id of [3, 4, 5]) worker.finish(id);
  await Promise.all([projected, ...tiles]);
});

test('cancelled images do not increase desktop concurrency', async () => {
  workers.length = 0;
  const pool = new TileWorker(1);
  pool.prepare(false);
  const [worker] = workers;
  const controller = new AbortController();
  const first = pool.render({ z: 4, x: 0, y: 0 }, undefined, controller.signal);
  const signal = new AbortController().signal;
  const tiles = [1, 2, 3, 4].map(x => pool.render({ z: 4, x, y: 0 }, undefined, signal));
  controller.abort();
  await assert.rejects(first, { name: 'AbortError' });
  worker.finish(1);
  assert.equal(worker.posted.filter(m => m.kind === 'render').length, 3);
  for (const id of [2, 3, 4, 5]) worker.finish(id);
  await Promise.all(tiles);
});
