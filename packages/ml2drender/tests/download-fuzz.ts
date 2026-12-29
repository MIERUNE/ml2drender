// Replay with FUZZ_SEED=1 FUZZ_STEPS=64 node tests/download-fuzz.ts after build:wasm.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { setImmediate as nextTurn } from 'node:timers/promises';
import type { InitOptions, MapRenderer, StyleSpecification, View } from '../src/index.ts';
import { randomInt } from './fuzz-random.ts';

type Init = (style: StyleSpecification, options: InitOptions) => Promise<Pick<MapRenderer, 'renderView' | 'dispose'>>;
const style: StyleSpecification = {
  version: 8,
  sources: { r: { type: 'raster', tiles: ['r/{z}/{x}/{y}'], tileSize: 512 } },
  layers: [{ id: 'r', type: 'raster', source: 'r' }],
};
const views: View[] = [[-90, 60], [0, 60], [-90, 0], [0, 0]].map(([x, y]) =>
  ({ center: [x, y], zoom: 1, width: 16, height: 16 }));
// Each draw shares earlier tiles and adds exactly one new URL. Its loader call
// is a barrier: even the async native backend has registered the other waiters.
const urls = ['r/1/0/0', 'r/1/1/0', 'r/1/0/1', 'r/1/1/1'];
const needs = [[0], [0, 1], [0, 2], [0, 1, 2, 3]];

// Shared with the Node test suite, which targets ES2022.
function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

function request() {
  return {
    started: deferred<AbortSignal>(),
    result: deferred<Uint8Array<ArrayBuffer> | null>(),
  };
}

async function schedule(init: Init, tiles: Uint8Array<ArrayBuffer>[], expected: Uint8ClampedArray[],
  int: (n: number) => number, trace: string[]) {
  const original = urls.map(request);
  const pending = [...original];
  const calls = urls.map(() => 0);
  const renderer = await init(style, { loadResource: async (url, signal) => {
    const i = urls.indexOf(url);
    assert.ok(i >= 0 && signal, url);
    calls[i]++;
    pending[i].started.resolve(signal);
    return pending[i].result.promise;
  } });
  const controllers = views.map(() => new AbortController());
  const draw = (i: number) => renderer.renderView(views[i], { signal: controllers[i].signal })
    .then(image => image.data, (error: unknown) => error);
  const draws: ReturnType<typeof draw>[] = [];
  const signals: AbortSignal[] = [];
  try {
    for (let i = 0; i < views.length; i++) {
      draws.push(draw(i));
      signals.push(await original[i].started.promise);
    }
    assert.deepEqual(calls, [1, 1, 1, 1]);
    const live = new Set(views.keys());
    const failed = new Set<number>();
    const wanted = (tile: number) => [...live].some(i => needs[i].includes(tile));
    const pick = (list: number[]) => list[int(list.length)];
    // The model only knows the tile cover and which draws have finished.
    // Let zero, one or two draws finish. Awaiting a draw acknowledges delivery
    // without guessing when the backend has finished decoding the tile.
    const delivered = new Set<number>();
    for (const t of [0, 1 + int(2)].slice(0, int(3))) {
      trace.push('finish draw ' + t);
      original[t].result.resolve(tiles[t]);
      assert.deepEqual(await draws[t], expected[t]);
      delivered.add(t);
      live.delete(t);
    }
    const count = 1 + int(4);
    for (let step = 0; live.size && step < count; step++) {
      const reason = new Error('stop ' + step);
      let stopped: number[];
      if (int(2)) {
        const i = pick([...live]);
        trace.push('cancel draw ' + i);
        controllers[i].abort(reason);
        stopped = [i];
      } else {
        const t = pick([...urls.keys()].filter(t => wanted(t) && !delivered.has(t)));
        trace.push('fail tile ' + t);
        failed.add(t);
        original[t].result.reject(reason);
        stopped = [...live].filter(i => needs[i].includes(t));
      }
      for (const i of stopped) {
        assert.equal(await draws[i], reason);
        live.delete(i);
      }
      for (const [t, signal] of signals.entries()) {
        assert.equal(signal.aborted, !wanted(t) && !failed.has(t) && !delivered.has(t), urls[t]);
      }
    }

    // Request the entire view again while siblings may still be waiting. A cancelled
    // loader can return a stale 404 even after its replacement has started.
    const retry = [...urls.keys()].filter(t => !wanted(t) && !delivered.has(t));
    for (const t of retry) pending[t] = request();
    const all = renderer.renderView(views[3]);
    await Promise.race([
      Promise.all(retry.map(t => pending[t].started.promise)),
      all.then(() => assert.fail('draw completed before its tiles arrived')),
    ]);
    const deliveries = [
      ...pending.filter((_, t) => !delivered.has(t)),
      ...original.filter((_, t) => signals[t].aborted),
    ];
    while (deliveries.length) {
      const [entry] = deliveries.splice(int(deliveries.length), 1);
      const t = pending.indexOf(entry);
      trace.push(t < 0 ? 'late ' + original.indexOf(entry) : 'deliver ' + t);
      entry.result.resolve(t < 0 ? null : tiles[t]);
      // Let stale responses run their cleanup while replacements may still be pending.
      if (t < 0) await nextTurn();
    }
    assert.deepEqual((await all).data, expected[3]);
    for (const i of live) assert.deepEqual(await draws[i], expected[i]);
    assert.deepEqual((await renderer.renderView(views[3])).data, expected[3], 'cached after late responses');
    assert.deepEqual(calls, urls.map((_, t) => retry.includes(t) ? 2 : 1));
  } finally {
    renderer.dispose();
  }
}

export async function checkDownloads(init: Init, steps = 16) {
  const seed = Number(process.env.FUZZ_SEED ?? 1);
  assert.ok(Number.isSafeInteger(seed) && Number.isSafeInteger(steps) && steps > 0);
  const int = randomInt(seed);
  const tiles: Uint8Array<ArrayBuffer>[] = [];
  for (const color of ['red', 'lime', 'blue', 'yellow']) {
    const solid = await init({
      version: 8, sources: {}, layers: [{ id: 'bg', type: 'background', paint: { 'background-color': color } }],
    }, {});
    tiles.push(await (await solid.renderView(views[0])).toPng());
    solid.dispose();
  }
  const fresh = await init(style, { loadResource: async url => tiles[urls.indexOf(url)] });
  const expected = [];
  for (const view of views) expected.push((await fresh.renderView(view)).data);
  fresh.dispose();
  for (let i = 0; i < steps; i++) {
    const trace: string[] = [];
    const timeout = deferred<never>();
    const timer = setTimeout(() => timeout.reject(new Error('download schedule stalled')), 5000);
    try {
      await Promise.race([schedule(init, tiles, expected, int, trace), timeout.promise]);
    } catch (error) {
      console.error(`FUZZ_SEED=${seed} schedule ${i}: ${trace.join(', ')}`);
      throw error;
    } finally {
      clearTimeout(timer);
    }
  }
  console.log(`ok: ${steps} download schedules, seed ${seed}`);
}

if (import.meta.main) {
  const { MapRenderer } = await import('../src/index.ts');
  const wasm = await WebAssembly.compile(await readFile(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
  await checkDownloads((style, options) => MapRenderer.init(style, { ...options, wasm }), Number(process.env.FUZZ_STEPS ?? 64));
}
