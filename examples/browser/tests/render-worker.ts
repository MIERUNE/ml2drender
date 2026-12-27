// Exercise the actual worker message handler and Wasm loader without network or a canvas.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import type { WorkerRequest, WorkerModule, WorkerResponse } from '../src/render-worker.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));
let reply: (message: WorkerResponse) => void;
const worker = {
  onmessage: undefined as unknown as (event: { data: WorkerRequest | WorkerModule }) => Promise<void>,
  postMessage(message: WorkerResponse) { reply(message); },
};
Object.assign(globalThis, { self: worker });
await import('../src/render-worker.ts');
const send = (data: WorkerRequest | WorkerModule) => worker.onmessage({data});
await send({kind: 'module', wasm});

for (const ttlMs of [0, Infinity]) {
  test(`the last cancelled job aborts a shared download (TTL ${ttlMs})`, {timeout: 3000}, async t => {
    const generation = ttlMs ? 2 : 1;
    const ready = Promise.withResolvers<void>();
    const errors: number[] = [];
    reply = message => {
      if (message.kind === 'ready') ready.resolve();
      else if (message.kind === 'error') errors.push(message.id!);
      else assert.fail(message.kind);
    };
    const started = Promise.withResolvers<AbortSignal>();
    const fetch = t.mock.method(globalThis, 'fetch', (_: string, {signal}: {signal: AbortSignal}) => {
      started.resolve(signal);
      return new Promise<never>((_, reject) => signal.addEventListener('abort', () => reject(signal.reason)));
    });
    await send({kind: 'init', generation, cache: {ttlMs}, style: {
      version: 8, sources: { points: {type: 'geojson', data: 'local://points'} },
      layers: [{id: 'points', type: 'circle', source: 'points'}],
    }});
    await ready.promise;
    const render = (id: number) => send({kind: 'render', generation, id, tile: {x: 0, y: 0, z: 0}});
    const first = render(1), second = render(2);
    const signal = await started.promise;
    await send({kind: 'cancel', generation: generation - 1, id: 2});
    await send({kind: 'cancel', generation, id: 1});
    await first;
    assert.equal(signal.aborted, false);
    assert.deepEqual(errors, [1]);
    await send({kind: 'cancel', generation, id: 2});
    await second;
    assert.equal(signal.aborted, true);
    assert.equal(fetch.mock.callCount(), 1);
    assert.deepEqual(errors, [1, 2]);
    await send({kind: 'clear', generation});
  });
}
