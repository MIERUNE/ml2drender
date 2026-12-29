// Run from a built checkout. Pass "pause", "select" or "query".
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const mode = process.argv[2];
assert.ok(['pause', 'select', 'query'].includes(mode));
const { createMapSession } = await import(pathToFileURL(resolve('packages/ml2drender/src/index.ts')));
const wasm = await WebAssembly.compile(readFileSync('packages/ml2drender/wasm/ml2drender_wasm.wasm'));
const session = createMapSession({ wasm, immutable: true, progressive: false, queryable: mode !== 'select' });
const style = { version: 8, sources: {}, layers: [] };
const center = [0, 0];

async function pause() {
  const view = { width: 64, height: 64, zoom: 6 };
  const submit = async i => {
    const result = await session.submit({ style, view: { ...view, center: [i % 200 / 100, 2] } });
    assert.equal(result.status, 'applied');
  };
  const draw = async () => assert.ok(session.present(await session.render(), () => {}));
  for (let i = 0; i < 1000; i++) {
    await submit(i);
    if (i % 100 === 99) await draw();
  }
  for (let i = 0; i < 10000; i++) await submit(i);
  global.gc?.();
  const start = performance.now();
  await draw();
  console.log(JSON.stringify({ mode, resume: performance.now() - start }));
}

async function select() {
  const view = { width: 512, height: 512, zoom: 1, center };
  const count = 100000;
  const target = 316 * 158 + 158;
  const data = { type: 'FeatureCollection', features: Array.from({ length: count }, (_, id) => ({
    type: 'Feature', id, properties: {},
    geometry: { type: 'Point', coordinates: [(id % 316 - 158) * 0.52, (Math.floor(id / 316) - 158) * 0.4] },
  })) };
  const pins = {
    sources: { s: { type: 'geojson', data } },
    layers: [{ id: 'dots', type: 'circle', source: 's', paint: {
      'circle-radius': 1, 'circle-color': ['case', ['boolean', ['feature-state', 'selected'], false], 'red', 'blue'],
    } }],
  };
  const rows = Array.from({ length: count }, (_, id) => ({ source: 's', id, state: { selected: false } }));
  const frames = [], times = [];
  for (let i = 0; i < 45; i++) {
    const featureState = rows.with(target, { source: 's', id: target, state: { selected: i % 2 === 1 } });
    const input = { style, view, overlays: [{ scope: 'pins', style: pins, featureState }] };
    const start = performance.now();
    const outcome = await session.submit(input);
    const middle = performance.now();
    const frame = await session.render(0);
    const rgba = frame.image.data;
    const end = performance.now();
    assert.equal(outcome.status, 'applied');
    assert.ok(session.present(frame, () => {}));
    frames[i % 2] ??= rgba.slice();
    assert.deepEqual(rgba, frames[i % 2]);
    if (mode === 'query') {
      const { features } = session.presented.getSnapshot().queryRenderedFeatures([256, 256]);
      assert.ok(features.some(hit => hit.id === target && hit.scope === 'pins'));
    }
    if (i >= 10) times.push([middle - start, end - start]);
  }
  assert.notDeepEqual(frames[0], frames[1]);
  const median = k => times.map(row => row[k]).sort((a, b) => a - b)[17];
  console.log(JSON.stringify({ mode, submit: median(0), total: median(1) }));
}

try {
  if (mode === 'pause') await pause();
  else await select();
} finally {
  session.dispose();
}
