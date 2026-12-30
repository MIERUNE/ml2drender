// Run after pnpm build:wasm with node --expose-gc. The optional argument is a pre-change Wasm build.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createMapSession, type MapSnapshot } from '../../../packages/ml2drender/src/index.ts';
import { makePlaces, parks } from './browser/scene.ts';

const current = await WebAssembly.compile(readFileSync('packages/ml2drender/wasm/ml2drender_wasm.wasm'));
const base = process.argv[2] ? await WebAssembly.compile(readFileSync(process.argv[2])) : current;
const parkBytes = new TextEncoder().encode(JSON.stringify({ type: 'FeatureCollection', features: parks }));
const instantiate = WebAssembly.instantiate;
async function measure(input: MapSnapshot, checked: boolean) {
  // Each session gets a fresh instance. Mask the optional export to exercise
  // the compatibility path even when comparing a build against itself.
  let memory: WebAssembly.Memory | undefined;
  let calls = 0;
  (WebAssembly as { instantiate: unknown }).instantiate = async (module: WebAssembly.Module, imports?: WebAssembly.Imports) => {
    const { exports } = await instantiate(module, imports);
    memory = exports.memory as WebAssembly.Memory;
    const create = exports.renderer_new_checked as CallableFunction;
    return { exports: { ...exports, renderer_new_checked: checked ? (...args: number[]) => {
      calls++;
      return create(...args);
    } : undefined } };
  };
  const session = createMapSession({
    wasm: checked ? current : base, immutable: true, progressive: false, queryable: true,
    loadResource: async url => {
      assert.equal(url, 'local://district/parks');
      return parkBytes;
    },
  });
  try {
    global.gc?.();
    const start = performance.now();
    const result = await session.submit(input);
    const submitted = performance.now();
    assert.equal(result.status, 'applied');
    const initBytes = memory!.buffer.byteLength;
    const frame = await session.render();
    const end = performance.now();
    assert.ok(frame);
    const frameBytes = memory!.buffer.byteLength;
    assert.equal(calls, Number(checked));
    assert.ok(session.present(frame, () => {}));
    const hits = session.presented.getSnapshot()!.queryRenderedFeatures([400, 240]);
    return { data: frame.image.data, hits, times: [submitted - start, end - start], initBytes, frameBytes };
  } finally {
    WebAssembly.instantiate = instantiate;
    session.dispose();
  }
}

for (const [count, named] of [[300, false], [50000, false], [50000, true]] as const) {
  const places = makePlaces(count);
  if (named) for (const point of places.data.features) point.properties = { name: 'Place ' + point.id, rank: point.id! % 10 };
  const input: MapSnapshot = {
    view: { center: [0, 0], zoom: 10, width: 800, height: 480 },
    style: {
      version: 8, sources: { parks: { type: 'geojson', data: 'local://district/parks' }, places },
      layers: [
        { id: 'land', type: 'background', paint: { 'background-color': '#ede8de' } },
        { id: 'parks', type: 'fill', source: 'parks', paint: { 'fill-color': '#bddbc1' } },
        { id: 'points', type: 'circle', source: 'places', paint: {
          'circle-radius': 3, 'circle-color': ['case', ['==', ['id'], count - 1], '#ff532b', '#086e68'],
        } },
      ],
    },
  };
  const rows: number[][][] = [[], []];
  const warmup = count === 300 ? 10 : 2;
  const pairs = count === 300 ? 50 : 12;
  for (let i = 0; i < pairs + warmup; i++) {
    const first = await measure(input, i % 2 === 1);
    const second = await measure(input, i % 2 === 0);
    assert.deepEqual(first.data, second.data);
    assert.deepEqual(first.hits, second.hits);
    if (i < warmup) continue;
    for (const [index, sample] of [first, second].entries()) {
      rows[(index + i) % 2].push([...sample.times, sample.initBytes / 2 ** 20, sample.frameBytes / 2 ** 20]);
    }
  }
  for (const [index, samples] of rows.entries()) {
    const summary = samples[0].map((_, column) => {
      const values = samples.map(row => row[column]).sort((a, b) => a - b);
      return (column < 2 ? (values[pairs / 2 - 1] + values[pairs / 2]) / 2 : Math.max(...values)).toFixed(2);
    });
    console.log(count, named, index ? 'combined' : 'separate', ...summary);
  }
}
