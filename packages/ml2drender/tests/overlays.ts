import assert from 'node:assert/strict';
import type { InitOptions, MapOverlay, MapSession, MapSnapshot, StyleSpecification, View } from '../src/index.ts';

const view: View = { center: [0, 0], zoom: 0, width: 128, height: 64 };
const red = [255, 0, 0, 255], green = [0, 255, 0, 255], blue = [0, 0, 255, 255], clear = [0, 0, 0, 0];

function points(lng: number, color: string, id = 'points'): StyleSpecification {
  return {
    version: 8,
    sources: { [id]: { type: 'geojson', data: {
      type: 'Feature', id: 42, properties: {}, geometry: { type: 'Point', coordinates: [lng, 0] },
    } } },
    state: { [id]: { default: color } },
    layers: [{
      id, source: id, type: 'circle',
      paint: { 'circle-color': ['case', ['boolean', ['feature-state', 'selected'], false], 'blue', ['global-state', id]] },
    }],
  };
}

function background(color: string, id = 'points'): StyleSpecification {
  return { version: 8, sources: {}, layers: [{ id, type: 'background', paint: { 'background-color': color } }] };
}

async function sample(session: MapSession, ...xs: number[]) {
  const frame = await session.render();
  assert.ok(frame);
  return xs.map(x => {
    const offset = (32 * 128 + x) * 4;
    return [...frame.image.data.subarray(offset, offset + 4)];
  });
}

export async function checkOverlays(create: (options?: InitOptions) => MapSession) {
  const session = create({ cache: { ttlMs: 0 } });
  const state = { selected: true };
  const overlay: MapOverlay = {
    scope: 'pins', style: points(0, '#00ff00'),
    featureState: [{ source: 'points', id: 42, state }],
  };
  const other: MapOverlay = { scope: 'pins:/1', style: points(22.5, '#00ff00') };
  const input: MapSnapshot = {
    view, style: points(-22.5, 'black'), globalState: { points: 'red' }, overlays: [overlay, other],
  };
  // Same local ID in three scopes. Change just one selection at a time on
  // the same renderer, including removing an entry and changing its type.
  const warm = create();
  try {
    const entry = (selected: boolean) => [{ source: 'points', id: 42, state: { selected } }];
    const scoped = {
      ...input, featureState: entry(true),
      overlays: [overlay, { ...other, featureState: entry(false) }],
    };
    await warm.submit(scoped);
    assert.deepEqual(await sample(warm, 32, 64, 96), [blue, blue, green]);
    state.selected = false;
    await warm.submit(scoped);
    assert.deepEqual(await sample(warm, 32, 64, 96), [blue, green, green]);
    scoped.overlays[1].featureState = [{ source: 'points', id: '42', state: { selected: true } }];
    await warm.submit(scoped);
    assert.deepEqual(await sample(warm, 32, 64, 96), [blue, green, blue]);
    await warm.submit({ ...scoped, featureState: [] });
    assert.deepEqual(await sample(warm, 32, 64, 96), [red, green, blue]);
    // Changing the anchor must keep both kinds of state in the same scope.
    const pin = { ...overlay, beforeId: 'points', globalState: { points: 'red' } };
    const moved = { ...scoped, featureState: [], overlays: [pin, scoped.overlays[1]] };
    assert.equal((await warm.submit(moved)).status, 'applied');
    assert.deepEqual(await sample(warm, 32, 64, 96), [red, red, blue]);
    state.selected = true;
    assert.equal((await warm.submit(moved)).status, 'applied');
    assert.deepEqual(await sample(warm, 32, 64, 96), [red, blue, blue]);
  } finally {
    warm.dispose();
  }
  const first = session.submit(input);
  state.selected = false;
  assert.equal((await first).status, 'applied');
  assert.deepEqual(await sample(session, 32, 64, 96), [red, blue, green]);
  await session.submit(input);
  assert.deepEqual(await sample(session, 32, 64, 96), [red, green, green]);
  overlay.globalState = { points: 'blue' };
  await session.submit(input);
  assert.deepEqual(await sample(session, 32, 64, 96), [red, blue, green]);
  delete overlay.globalState;
  const broken = points(0, '#00ff00');
  broken.layers[0].paint = { 'circle-opacity': -1 };
  const failedEdit = await session.submit({ ...input, overlays: [{ ...overlay, style: broken }, other] });
  assert.ok(failedEdit.status === 'rejected' && failedEdit.diagnostics[0].path === 'overlays[0].style');
  assert.deepEqual(await sample(session, 32, 64, 96), [red, blue, green]);
  // A base declaration can even use the internal spelling of a scoped ID.
  const collision = '@["pins","points"]';
  const hostile = points(-22.5, 'red', collision);
  await session.submit({ view, style: hostile, overlays: [overlay] });
  assert.deepEqual(await sample(session, 32, 64, 96), [red, green, clear]);

  // A direct ref inherits only from its local parent, including suspension.
  const ref = {
    ...points(0, 'red'), layers: [
      { id: 'points', type: 'circle', source: 'points', filter: ['==', ['at', 1, ['literal', ['global-state', 'key']]], 'key'] },
      { id: 'child', ref: 'points', paint: { 'circle-color': '#00ff00' } },
    ],
  } as unknown as StyleSpecification;
  const suspended = { ...input, overlays: [{ ...overlay, style: { ...ref, sources: {} } }] };
  const missing = await session.submit(suspended);
  assert.ok(missing.status === 'applied');
  assert.deepEqual(missing.diagnostics.map(d => d.path), ['overlays[0].style.layers[0].source', 'overlays[0].style.layers[1].ref']);
  assert.deepEqual(await session.submit(structuredClone(suspended)), { ...missing, status: 'unchanged' });
  assert.deepEqual(await sample(session, 32, 64), [red, clear]);
  const restored = await session.submit({ ...input, overlays: [{ ...overlay, style: ref }] });
  assert.ok(restored.status === 'applied' && restored.diagnostics.length === 0);
  assert.deepEqual(await sample(session, 32, 64), [red, green]);

  const invalid = points(0, 'red');
  invalid.layers[0].paint = { 'circle-opacity': -1 };
  for (const overlays of [
    [overlay, overlay], [{ ...overlay, scope: '' }],
    [{ ...overlay, style: { ...ref, layers: [ref.layers[0], ref.layers[0]] } }],
    [{ ...overlay, style: { ...ref, layers: [ref.layers[1]] } }],
    [{ ...overlay, style: invalid }], [{ ...overlay, style: { ...invalid, sources: {} } }],
    [{ ...overlay, featureState: [{ source: '', id: 42, state }] }],
  ]) {
    const failed = await session.submit({ view, style: background('blue'), overlays });
    assert.ok(failed.status === 'rejected' && failed.diagnostics[0].path.startsWith('overlays['), JSON.stringify(failed));
    assert.deepEqual(await sample(session, 32, 64), [red, green]);
  }

  // The missing anchor falls back to the end and returns with the base.
  const a = { scope: 'a', style: background('red'), beforeId: 'anchor' };
  const b = { scope: 'b', style: background('blue'), beforeId: 'anchor' };
  const anchored = { view, style: background('#00ff00', 'anchor'), overlays: [a, b] };
  const absent = { ...anchored, style: background('#00ff00', 'other') };
  for (const [next, expected] of [
    [anchored, green], [absent, blue], [{ ...absent, overlays: [b, a] }, red], [anchored, green],
  ] as const) {
    assert.equal((await session.submit(next)).status, 'applied');
    assert.deepEqual(await sample(session, 64), [expected]);
  }
  await session.submit({ view, style: input.style });
  assert.equal((await session.submit({ view, style: input.style, overlays: [] })).status, 'unchanged');
  assert.deepEqual(await sample(session, 64), [clear]);
  session.dispose();

  // Finish A's first request after a new A with the same URL has reached the screen.
  let start!: () => void;
  const started = new Promise<void>(resolve => { start = resolve; });
  let release!: (bytes: Uint8Array<ArrayBuffer>) => void;
  const delayed = new Promise<Uint8Array<ArrayBuffer>>(resolve => { release = resolve; });
  let loads = 0;
  const map = create({ loadResource: () => {
    if (++loads === 1) { start(); return delayed; }
    return Promise.resolve(null);
  } });
  const baseA = points(-22.5, 'red');
  baseA.sources.points = { type: 'geojson', data: 'test://base' };
  state.selected = true;
  const nextA = { view, style: baseA, overlays: [overlay] };
  await map.submit(nextA);
  const stale = map.render();
  await started;
  await map.submit({ view, style: points(-22.5, 'red'), overlays: [overlay] });
  assert.deepEqual(await sample(map, 32, 64), [red, blue]);
  await map.submit(nextA);
  assert.deepEqual(await sample(map, 32, 64), [clear, blue]);
  release(new TextEncoder().encode(JSON.stringify({ type: 'Point', coordinates: [-22.5, 0] })));
  assert.equal(await stale, undefined);
  assert.deepEqual(await sample(map, 32, 64), [clear, blue]);
  assert.equal(loads, 2);
  map.dispose();
  console.log('ok: isolated overlay IDs and state, refs, missing sources, atomic rejection, anchor order and late base A');
}
