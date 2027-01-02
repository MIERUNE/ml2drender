// Run after pnpm build:wasm:interruptible. Inject input at a specific poll
// inside the real Wasm call so the test does not rely on wall clock timing.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createMapSession, type StyleSpecification } from '../src/index.ts';
import { createWorkerSession, serveWorkerSession } from '../src/browser-entry.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../../../target/ml2drender-interruptible.wasm', import.meta.url)));
const view = { center: [0, 0] as [number, number], zoom: 2, width: 128, height: 64 };
const style: StyleSpecification = {
  version: 8,
  sources: { point: { type: 'geojson', data: { type: 'Point', coordinates: [0, 0] } } },
  layers: Array.from({ length: 16 }, (_, i) => ({
    id: 'dot-' + i, type: 'circle' as const, source: 'point', paint: { 'circle-radius': 10 },
  })),
};
const { port1, port2 } = new MessageChannel();
const stop = serveWorkerSession(port2, createMapSession({ wasm, queryable: true }));
const worker = createWorkerSession(port1, { interruptible: true });
const wakes: (number | undefined)[] = [];
worker.subscribe(revision => wakes.push(revision));
let polls = 0, interrupt: (() => void) | undefined;
const instantiate = WebAssembly.instantiate;
WebAssembly.instantiate = (async (module: WebAssembly.Module, imports: WebAssembly.Imports) => {
  const read = imports.ml2drender.interrupted as () => number;
  imports.ml2drender.interrupted = () => {
    if (++polls === 8) interrupt?.();
    return read();
  };
  return instantiate(module, imports);
}) as typeof WebAssembly.instantiate;
try {
  const input = { style, view };
  await worker.submit(input);
  const first = (await worker.render(0))!;
  assert.ok(worker.present(first, () => {}));
  assert.equal(polls, 0, 'the first frame is protected');
  const shown = worker.presented.getSnapshot()!;
  const hit = [64, 32] as [number, number];
  const original = await shown.queryRenderedFeatures(hit);
  assert.equal(original.features.length, 16);
  let time = 0;
  for (const status of ['unchanged', 'rejected', 'applied']) {
    const next = status === 'unchanged' ? input : {
      style, view: { ...view, center: [8, 0] as [number, number], width: status === 'rejected' ? 0 : 128 },
    };
    const before = worker.presented.getSnapshot()!;
    let result: ReturnType<typeof worker.submit> | undefined;
    interrupt = () => { result = worker.submit(next); };
    polls = wakes.length = 0;
    assert.equal(await worker.render(++time), undefined);
    assert.equal(polls, 8);
    assert.equal((await result)?.status, status);
    assert.equal(worker.presented.getSnapshot(), before);
    assert.deepEqual(await before.queryRenderedFeatures(hit), { ...original, sequence: before.sequence });
    assert.deepEqual(wakes, [status === 'applied' ? before.revision + 1 : undefined]);
    interrupt = undefined;
    const retry = (await worker.render(++time))!;
    assert.ok(worker.present(retry, () => {}));
    assert.equal(polls, 8, 'the retry is protected');
    assert.deepEqual(retry.view.center, status === 'applied' ? [8, 0] : [0, 0]);
    if (status !== 'applied') assert.deepEqual(retry.image.data, first.image.data);
  }
  assert.equal((await worker.presented.getSnapshot()!.queryRenderedFeatures(hit)).features.length, 0);
  const complete = (await worker.render(++time))!;
  assert.ok(polls > 8, 'a subsequent refresh can finish all layers');
  assert.ok(worker.present(complete, () => {}));
  console.log('ok: interruptible worker refresh');
} finally {
  WebAssembly.instantiate = instantiate;
  worker.dispose();
  stop();
  port1.close();
  port2.close();
}
