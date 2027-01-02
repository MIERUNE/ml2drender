// Run from the renderer checkout under test. Only reads local files.
import { createWasmMemory } from '../../../packages/ml2drender/src/wasm-memory.ts';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

const root = resolve('packages/ml2drender');
const local = createRequire(resolve(root, 'package.json'));
const {validateStyleMin} = local('@maplibre/maplibre-gl-style-spec');
const {createMapSession} = await import(pathToFileURL(resolve(root, 'src/index.ts')).href);
const {planEdits} = await import(pathToFileURL(resolve(root, 'src/snapshot.ts')).href);
const wasm = await WebAssembly.compile(readFileSync(resolve(root, 'wasm/ml2drender_wasm.wasm')));
const view = {center: [0, 0], width: 16, height: 16, zoom: 2};
const base = {version: 8, sources: {}, layers: []};
const tiles = ['https://example.org/{z}/{x}/{y}'];
const vector = {type: 'vector', tiles};
const geo = {type: 'geojson', data: {type: 'FeatureCollection', features: []}};
const coordinates = [[0, 1], [1, 1], [1, 0], [0, 0]];
const source = (s: object) => ({sources: {s}});
const cases = {
  root: {extra: true}, id: {id: 'test'}, transition: {transition: {extra: 1}},
  geojson: source({...geo, extra: true}),
  image: source({type: 'image', url: 'image.png', coordinates, extra: true}),
  video: source({type: 'video', urls: ['movie.mp4'], coordinates, extra: true}),
  vector: source({...vector, extra: true}),
  raster: source({type: 'raster', tiles, extra: true}),
  dem: source({type: 'raster-dem', tiles, extra: true}),
  promote: source({...vector, promoteId: 1}),
  map: source({...vector, promoteId: {a: 42}}),
  range: source({...vector, minzoom: 10, maxzoom: 2}),
  unknown: source({type: 'wat'}), state: {state: {foo: 2}},
  empty: source({type: 'vector', tiles: []}), missing: source({type: 'vector'}),
};
for (const [name, fragment] of Object.entries(cases)) {
  const style = {...base, ...fragment};
  const statuses = [];
  for (const previous of [null, base, {...base, name: 'other'}]) {
    const session = createMapSession({wasm, loadResource: async () => assert.fail('unexpected resource')});
    try {
      if (previous) assert.equal((await session.submit({style: previous, view})).status, 'applied');
      statuses.push((await session.submit({style, view})).status);
    } finally {
      session.dispose();
    }
  }
  console.log(name, validateStyleMin(style).length, planEdits(base, style)?.[0]?.type ?? 'full', ...statuses);
  assert.equal(new Set(statuses).size, 1, name);
}

// Time only the two synchronous exports. The preloaded input and each style handle
// stay live through their call. Free the handle before starting another sample.
const w = (await WebAssembly.instantiate(wasm, {
  env: { memory: createWasmMemory(wasm) },
  ml2drender: { word_starts: () => 0, interrupted: () => 0 },
})).exports as unknown as {
  memory: WebAssembly.Memory;
  alloc(n: number): number;
  dealloc(p: number, n: number): void;
  validate_style(p: number, n: number): number;
  style_compile(p: number, n: number): number;
  style_free(handle: number): void;
};
function measure(name: string, style: object) {
  const bytes = new TextEncoder().encode(JSON.stringify(style));
  const p = w.alloc(bytes.length);
  if (!p) throw new RangeError('Cannot allocate Wasm input');
  new Uint8Array(w.memory.buffer, p, bytes.length).set(bytes);
  const samples: number[][] = [[], []];
  for (let i = 0; i < 240; i++) {
    for (const k of [i % 2, 1 - i % 2]) {
      const call = k ? w.style_compile : w.validate_style;
      const start = performance.now();
      const result = call(p, bytes.length);
      const elapsed = performance.now() - start;
      assert.ok(result, name);
      if (k) w.style_free(result);
      if (i >= 40) samples[k].push(elapsed);
    }
  }
  w.dealloc(p, bytes.length);
  console.log(name, bytes.length, ...samples.map(a => {
    a.sort((x, y) => x - y);
    return (a[99] + a[100]) / 2;
  }));
}
if (process.argv[2]) {
  const style = JSON.parse(readFileSync(process.argv[2], 'utf8'));
  measure('full', style);
  measure('without layers', {...style, layers: []});
}
measure('GeoJSON', {...base, sources: {p: {...geo, filter: ['==', ['get', 'visible'], true],
  cluster: true, clusterProperties: {total: ['+', ['get', 'value']]}}}});
