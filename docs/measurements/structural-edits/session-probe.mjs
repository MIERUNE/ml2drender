// Run with Node 26 and a local ml2drender checkout as described in session.md.
import assert from 'node:assert/strict';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const root = process.argv[2];
if (!root) throw new Error('Expected a path to an ml2drender checkout');
const moduleUrl = file => pathToFileURL(resolve(root, 'packages/ml2drender/src', file)).href;
const { createSession } = await import(moduleUrl('session.ts'));
const { capture, planEdits } = await import(moduleUrl('snapshot.ts'));

const base = {
  version: 8,
  sources: {},
  layers: Array.from({ length: 384 }, (_, i) => ({
    id: 'base' + i, type: 'background', paint: { 'background-color': '#fff' },
  })),
};
const view = { center: [0, 0], zoom: 1, width: 256, height: 256 };
const data = (x, label = 'a'.repeat(1024 * 1024)) => ({
  type: 'FeatureCollection',
  features: [{
    type: 'Feature', id: 1, geometry: { type: 'Point', coordinates: [x, 0] },
    properties: { label },
  }],
});
const style = {
  sources: { points: { type: 'geojson', data: data(0) } },
  layers: [{ id: 'markers', source: 'points', type: 'circle', paint: { 'circle-radius': 4 } }],
  state: { size: { default: 4 } },
};
const fragment = { scope: 'tool', beforeId: 'base8', style };
const snapshot = (overlay = fragment) => ({ view, style: base, overlays: [overlay] });
const withStyle = diff => snapshot({ ...fragment, style: { ...style, ...diff } });
const paint = fields => withStyle({ layers: [{ ...style.layers[0], paint: fields }] });
const largeBase = { ...base, sources: style.sources };
const smallUpdate = x => ({
  ...withStyle({ sources: { points: { type: 'geojson', data: data(x, '') } } }),
  style: largeBase,
});
const cases = [
  ['small mount', { view, style: largeBase }, smallUpdate(0)],
  ['small unmount', smallUpdate(0), { view, style: largeBase }],
  ['mount', { view, style: base }, snapshot()],
  ['unmount', snapshot(), { view, style: base }],
  ['move anchor', snapshot(), snapshot({ ...fragment, beforeId: 'base16' })],
  ['data only', snapshot(), withStyle({ sources: { points: { type: 'geojson', data: data(1) } } })],
  ['small data only', smallUpdate(0), smallUpdate(1)],
  ['default only', snapshot(), withStyle({ state: { size: { default: 7 } } })],
  ['default null', snapshot(), withStyle({ state: { size: { default: null } } })],
  ['remove declaration', snapshot(), withStyle({ state: {} })],
  ['add declaration', withStyle({ state: {} }), snapshot()],
  ['richer declaration', snapshot(), withStyle({ state: { size: { default: 7, description: 'radius' } } })],
  ['override only', snapshot(), snapshot({ ...fragment, globalState: { size: 7 } })],
  ['paint', snapshot(), paint({ 'circle-radius': 7 })],
  ['remove paint field', snapshot(), paint({})],
  ['explicit null', snapshot(), paint({ 'circle-radius': null })],
  ['unchanged', snapshot(), snapshot()],
];

for (const [label, first, second] of cases) {
  const calls = [];
  const record = name => json => calls.push([name, Buffer.byteLength(json)]);
  const backend = {
    snapshot: { revision: 0 },
    concurrentDraws: true,
    validateOverlay: record('validateOverlay'),
    editLayers: record('editLayers'),
    setStyle: record('setStyle'),
    dispose() {},
  };
  const session = createSession(async () => backend, { immutable: true });
  try {
    assert.equal((await session.submit(first)).status, 'applied');
    calls.length = 0;
    const result = await session.submit(second);
    assert.equal(result.status, label === 'unchanged' ? 'unchanged' : 'applied');
    console.log(label, JSON.stringify(calls));
  } finally {
    session.dispose();
  }
}

// Moving a layer in the base array differs from changing an overlay anchor.
const moved = base.layers.slice();
moved.splice(378, 0, moved.splice(5, 1)[0]);
const memo = new WeakMap();
const a = capture(base, undefined, memo);
const b = capture({ ...base, layers: moved }, a, memo);
const oldById = new Map(a.layers.map(layer => [layer.id, layer]));
const retained = b.layers.filter(layer => oldById.get(layer.id) === layer).length;
console.log('retained layer references after direct move', retained, 'of', moved.length);
console.log('direct move uses full replacement', planEdits(a, b) === null);
