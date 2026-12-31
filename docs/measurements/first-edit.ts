// Compare the first edit and repeated point moves in two builds of the same immutable map.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { createMapSession, type StyleSpecification } from '../../packages/ml2drender/src/index.ts';

const [beforeRoot, before, after, repetitions = '5', countArg = '100000'] = process.argv.slice(2);
const count = Number(countArg);
const control = pathToFileURL(resolve(beforeRoot, 'packages/ml2drender/src/index.ts'));
const { createMapSession: previous }: { createMapSession: typeof createMapSession } = await import(control.href);
const modules = await Promise.all([before, after].map(path => WebAssembly.compile(readFileSync(path))));
let memory: WebAssembly.Memory;
const instantiate = WebAssembly.instantiate;
WebAssembly.instantiate = (async (mod: WebAssembly.Module, imports?: WebAssembly.Imports) => {
  const instance = await instantiate(mod, imports);
  memory = instance.exports.memory as WebAssembly.Memory;
  return instance;
}) as typeof instantiate;
const mib = () => memory.buffer.byteLength / 1048576;

const center: [number, number] = [0, 51.5];
const view = { center, zoom: 14, width: 512, height: 512, margin: 0 };
const world = 512 * 2 ** 14;
function at(x: number, y: number): [number, number] {
  const a = Math.asinh(Math.tan(center[1] * Math.PI / 180)) - (y - 256) * 2 * Math.PI / world;
  return [(x - 256) * 360 / world, Math.atan(Math.sinh(a)) * 180 / Math.PI];
}
let seed = 3643;
function coordinate() {
  seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
  return 512 * seed / 2 ** 32;
}
const point = (id: number, x: number, y: number) => ({
  type: 'Feature' as const, id, properties: {}, geometry: { type: 'Point' as const, coordinates: at(x, y) },
});
const rest = Array.from({ length: count - 1 }, (_, i) => point(i + 2, coordinate(), coordinate()));
const pos = (step: number): [number, number] => [200 + step * 7 % 90, 240 + step * 11 % 50];
function style(step: number): StyleSpecification {
  // Draw the moving point last so a missing update is visible even at high density.
  return {version: 8, sources: { points: { type: 'geojson', data: {
    type: 'FeatureCollection', features: [...rest, point(1, ...pos(step))],
  }}}, layers: [{id: 'points', type: 'circle', source: 'points', paint: {
    'circle-color': ['case', ['==', ['id'], 1], '#f08020', '#1075ce'], 'circle-radius': 4,
  }}]};
}
const cases = ['before', 'after'];
const median = (values: number[]) => values.toSorted((a, b) => a - b)[Math.floor(values.length / 2)];
const expected = new Map<number, { pixels: Buffer; ids: unknown[]; old: unknown[] }>();
async function replay(mode: string, initial = 0) {
  globalThis.gc?.();
  const wasm = modules[mode === 'before' ? 0 : 1];
  const open = mode === 'before' ? previous : createMapSession;
  const session = open({ wasm, queryable: true, immutable: true, cache: { ttlMs: Infinity } });
  const times: number[] = [];
  for (let i = initial; i <= (initial || 12); i++) {
    const start = performance.now();
    const result = await session.submit({ style: style(i), view });
    const submitted = performance.now();
    assert.equal(result.status, 'applied');
    const frame = await session.render();
    assert(frame && !frame.image.isLoading && session.present(frame, () => {}));
    const end = performance.now();
    if (i < 2) times.push(submitted - start, end - submitted, end - start, mib());
    else times.push(end - start);
    const shown = session.presented.getSnapshot()!;
    const ids = shown.queryRenderedFeatures(pos(i)).features.map(f => f.id);
    assert(ids.includes(1));
    const old = i ? shown.queryRenderedFeatures(pos(i - 1)).features.map(f => f.id) : [];
    assert(!old.includes(1));
    const ref = expected.get(i);
    const pixels = Buffer.from(frame.image.data.buffer, frame.image.data.byteOffset, frame.image.data.byteLength);
    if (ref) {
      assert(pixels.equals(ref.pixels));
      assert.deepEqual(ids, ref.ids);
      assert.deepEqual(old, ref.old);
    } else expected.set(i, { pixels: Buffer.from(pixels), ids, old });
  }
  session.dispose();
  if (initial) return [];
  return [...times.slice(0, 8), median(times.slice(8))];
}
// Compare the first edit with a fresh session, then warm both modules.
await replay('before', 1);
for (const mode of cases) await replay(mode);
const runs = new Map(cases.map(c => [c, [] as number[][]]));
for (let r = 0; r < Number(repetitions); r++) {
  for (const mode of cases) runs.get(mode)!.push(await replay(mode));
  cases.push(cases.shift()!);
}
for (const [mode, samples] of runs) {
  const names = ['openSubmit', 'openRender', 'openTotal', 'openMiB', 'firstSubmit', 'firstRender', 'firstTotal', 'firstMiB', 'repeat'];
  console.log(JSON.stringify({mode, count, runs: samples.length,
    ...Object.fromEntries(names.map((name, i) => [name, +median(samples.map(s => s[i])).toFixed(3)]))}));
}
