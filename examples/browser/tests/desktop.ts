import assert from 'node:assert/strict';
import test from 'node:test';
import type { WorkerRequest, WorkerResponse } from '../src/render-worker.ts';

const workers: MockWorker[] = [];
class MockWorker {
  onmessage!: (event: { data: WorkerResponse }) => void;
  posted: WorkerRequest[] = [];
  constructor() { workers.push(this); }
  postMessage(message: WorkerRequest) { this.posted.push(message); }
  finish(id: number) {
    this.onmessage({ data: { kind: 'source', generation: 0, id, data: new ArrayBuffer(0), renderMs: id } });
  }
}

Object.assign(globalThis, { Worker: MockWorker, matchMedia: () => ({ matches: false }) });
Object.defineProperty(navigator, 'hardwareConcurrency', { value: 3 });
const { TileWorker } = await import('../src/worker-client.ts');

test('desktop workers prefer siblings on ties and overlap at most two projected tiles', async () => {
  const pool = new TileWorker();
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

test('continuous mode initializes only worker zero and clears idle workers until tiled mode resumes', async () => {
  workers.length = 0;
  const pool = new TileWorker();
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
