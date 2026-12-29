import assert from 'node:assert/strict';
import type { Backend, StyleValidator } from '../src/api.ts';
import type { InitOptions, MapOverlay, MapSession, MapSnapshot, SnapshotOptions, StyleSpecification, View } from '../src/index.ts';
import { composeStyle, recoverOverlays, validateOverlays } from '../src/overlays.ts';
import { createSession } from '../src/session.ts';
import { capture, planEdits, type StyleEdit } from '../src/snapshot.ts';
import { checkOverlayBindings } from './overlay-bindings.ts';

const view: View = { center: [0, 0], zoom: 0, width: 128, height: 64 };
const red = [255, 0, 0, 255], green = [0, 255, 0, 255], blue = [0, 0, 255, 255], clear = [0, 0, 0, 0];

function points(lng: number, color: string, id = 'points'): StyleSpecification {
  return {
    version: 8,
    sources: { [id]: { type: 'geojson', attribution: '© points', data: {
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

/** A change to one overlay leaves the others alone. */
function checkReuse() {
  const fields = JSON.parse('{"__proto__":{"x":1},"constructor":2,"toString":3}');
  const copy = capture(fields) as Record<string, unknown>;
  assert.equal(copy.x, undefined);
  assert.equal(JSON.stringify(copy), JSON.stringify(fields));
  assert.equal(capture(fields, copy), copy);
  delete fields.constructor;
  assert.equal(Object.hasOwn(capture(fields, copy) as object, 'constructor'), false);

  const overlay = (scope: string, radius: number): MapOverlay => ({ scope, style: {
    state: { on: { default: 1 } },
    sources: { p: { type: 'geojson', data: { type: 'Point', coordinates: [0, 0] } } },
    layers: [{ id: 'dot', type: 'circle', source: 'p', paint: { 'circle-radius': radius, 'circle-opacity': ['global-state', 'on'] } }],
  } });
  // A base key with the reserved prefix is escaped too.
  const style: StyleSpecification = { version: 8, sources: {}, layers: [], state: { '@sky': { default: 'red' } },
    sky: { 'sky-color': ['global-state', '@sky'] } };
  const snapshot = (overlays: MapOverlay[], previous?: MapSnapshot) =>
    capture({ view: { center: [0, 0], zoom: 0, width: 1, height: 1 }, style, overlays }, previous) as MapSnapshot;
  const first = snapshot([overlay('a', 1), overlay('b', 1)]);
  const before = composeStyle(first).style;
  const second = snapshot([overlay('a', 2), overlay('b', 1)], first);
  const after = composeStyle(second, before).style;
  assert.notEqual(after.layers[0], before.layers[0]);
  assert.equal(after.layers[1], before.layers[1]);
  assert.equal(after.sky, before.sky);
  assert.deepEqual(planEdits(before, after)!.map(edit => edit.type), ['paint']);

  const checked: string[] = [];
  const validator: StyleValidator = { validateOverlay: (json: string) => { checked.push(json); }, validateStyle: () => {} };
  validateOverlays(validator, snapshot([overlay('c', 3), overlay('a', 2), overlay('b', 1)], second), second);
  assert.equal(checked.length, 1, 'only the added overlay is checked');

  // Non-style backend failures (e.g. Wasm traps) must propagate instead of recovering the scope.
  const trapping: StyleValidator = { validateOverlay: () => { throw new Error('wasm trap'); }, validateStyle: () => {} };
  assert.throws(() => recoverOverlays(trapping, snapshot([overlay('a', 1)])), /wasm trap/);
}

type Create = (options?: InitOptions & SnapshotOptions) => MapSession;

async function checkRecovery(create: Create) {
  const session = create({ overlayErrorPolicy: 'retain-last-valid', queryable: true });
  const style: StyleSpecification = { version: 8, sources: {}, layers: [] };
  const pins: MapOverlay = {
    scope: 'pins', style: points(0, 'red'), sourceVersions: { points: 1 },
    featureState: [{ source: 'points', id: 42, state: { selected: true } }],
  };
  const invalid = points(-22.5, 'red');
  invalid.layers[0].paint = { 'circle-opacity': -1 };
  const broken: MapOverlay = { scope: 'pins', style: invalid, sourceVersions: { points: 2 } };
  const waiting = { scope: 'waiting', style: { ...points(0, 'red'), sources: {} } };
  const other = { scope: 'other', style: points(22.5, '#00ff00') };
  try {
    const first = await session.submit({ view, style, overlays: [broken, waiting, other] });
    assert.ok(first.status === 'applied', JSON.stringify(first));
    assert.ok(first.diagnostics.some(d => d.scope === 'pins' && d.recovery === 'omitted'));
    assert.ok(first.diagnostics.some(d => d.path === 'overlays[1].style.layers[0].source' && d.code === 'missing-source'));
    assert.deepEqual(await sample(session, 32, 64, 96), [clear, clear, green]);

    const valid = { view, style, overlays: [pins, other] };
    assert.equal((await session.submit(valid)).status, 'applied');
    const frame = (await session.render())!;
    assert.ok(session.present(frame, () => {}));
    const before = session.presented.getSnapshot()!;
    const moved = { ...view, center: [11.25, 0] as [number, number] };
    const otherRed = { ...other, style: points(22.5, 'red') };
    const next = { view: moved, style, overlays: [broken, otherRed] };
    const outcome = await session.submit(next);
    assert.ok(outcome.status === 'applied');
    assert.equal(outcome.revision, before.revision + 1);
    assert.deepEqual(outcome.diagnostics.map(d => [d.scope, d.code, d.recovery]), [['pins', 'invalid', 'retained']]);
    assert.equal(session.presented.getSnapshot(), before);
    assert.deepEqual(await sample(session, 16, 48, 80), [clear, blue, red]);
    assert.ok(session.present((await session.render())!, () => {}));
    assert.equal(session.presented.getSnapshot()!.queryRenderedFeatures([48, 32]).features[0].scope, 'pins');

    const repeated = await session.submit(next);
    assert.ok(repeated.status === 'unchanged' && repeated.revision === outcome.revision);
    assert.equal(repeated.diagnostics[0].recovery, 'retained');
    const badState = { ...pins, featureState: [{ source: '', id: 42, state: {} }] };
    const both = await session.submit({ ...next, overlays: [badState, { ...broken, scope: 'new' }, otherRed] });
    assert.ok(both.status === 'unchanged');
    assert.deepEqual(both.diagnostics.map(d => d.recovery), ['retained', 'omitted']);
    const restored = await session.submit({ ...next, overlays: [pins, otherRed] });
    assert.ok(restored.status === 'unchanged' && !restored.diagnostics.length);

    // The broken declaration's token must not vouch for the retained source.
    const repaired = { ...broken, style: points(-22.5, '#00ff00') };
    const fixed = await session.submit({ ...next, overlays: [repaired, otherRed] });
    assert.ok(fixed.status === 'applied' && !fixed.diagnostics.length);
    assert.deepEqual(await sample(session, 16, 48, 80), [green, clear, red]);
    assert.equal((await session.submit({ view, style: invalid, overlays: [broken] })).status, 'rejected');
    assert.equal((await session.submit({ view, style, overlays: [pins, broken] })).status, 'rejected');
    assert.deepEqual(await sample(session, 16, 48, 80), [green, clear, red]);

    const removed = session.submit({ view, style });
    const badBase = session.submit({ view, style: invalid, overlays: [broken] });
    assert.deepEqual((await Promise.all([removed, badBase])).map(o => o.status), ['applied', 'rejected']);
    const again = await session.submit({ view, style, overlays: [broken] });
    assert.ok(again.status === 'unchanged' && again.diagnostics[0].recovery === 'omitted');
    assert.deepEqual(await sample(session, 32, 64, 96), [clear, clear, clear]);
  } finally {
    session.dispose();
  }
}

// A previously valid circle cannot be retained when the new base supplies raster tiles.
async function checkBorrowedRecovery(create: Create) {
  const session = create({ overlayErrorPolicy: 'retain-last-valid' });
  const geo = { ...points(0, 'red'), layers: [] };
  const raster: StyleSpecification = {
    version: 8, sources: { points: { type: 'raster', tiles: ['test://r/{z}/{x}/{y}'] } }, layers: [],
  };
  const overlay = (color: string): MapOverlay => ({
    scope: 'pins', baseSources: ['points'], style: { sources: {}, layers: [
      { id: 'dot', type: 'circle', source: 'points', paint: { 'circle-color': color } },
    ] },
  });
  try {
    const initial = { view, style: geo, overlays: [overlay('red')] };
    assert.equal((await session.submit(initial)).status, 'applied');
    // A changed but compatible source still allows fallback.
    const compatible = { ...points(11.25, 'red'), layers: [] };
    const broken = { ...overlay('red'), featureState: [{ source: '', id: 1, state: {} }] };
    const retained = await session.submit({ view, style: compatible, overlays: [broken] });
    assert.ok(retained.status === 'applied' && retained.diagnostics[0]?.recovery === 'retained');
    assert.deepEqual(await sample(session, 80), [red]);
    for (const color of ['blue', 'red', 'red']) {
      const result = await session.submit({ view, style: raster, overlays: [overlay(color)] });
      assert.ok(result.status === 'applied' || result.status === 'unchanged');
      assert.deepEqual(result.diagnostics.map(d => [d.scope, d.code, d.recovery]), [['pins', 'invalid', 'omitted']]);
    }
    const restored = await session.submit(initial);
    assert.ok(restored.status === 'applied' && !restored.diagnostics.length);
    assert.deepEqual(await sample(session, 64), [red]);
  } finally {
    session.dispose();
  }
}

/** An overlay that stays invalid costs nothing while the rest of the map changes. */
async function checkFailureReuse() {
  let checks = 0, reads = 0, trap = false;
  const backend = {
    snapshot: { revision: 0 }, validateStyle() {}, editLayers() {}, setStyle() {}, dispose() {},
    validateOverlay(json: string) {
      checks++;
      if (trap) throw new WebAssembly.RuntimeError('unreachable');
      if (json.includes('"bad')) throw new Error('style error: bad');
    },
  };
  const style = background('red', 'bg');
  const { sources: { points: source }, layers: [layer] } = points(0, 'red');
  assert.ok(source.type === 'geojson');
  const { data } = source;
  const pins = (color: string, version?: number) => ({
    scope: 'pins', sourceVersions: version === undefined ? undefined : { points: version },
    style: { sources: { points: { type: 'geojson' as const, get data() {
      reads++;
      return data;
    } } }, layers: [{ ...layer, paint: { 'circle-color': color } }] },
  }) as MapOverlay;
  for (const version of [undefined, 1]) {
    for (const recovery of ['omitted', 'retained'] as const) {
      const session = createSession(async () => backend as unknown as Backend, { overlayErrorPolicy: 'retain-last-valid' });
      let x = 0;
      const submit = async (...overlays: MapOverlay[]) => {
        checks = reads = 0;
        const outcome = await session.submit({ view: { ...view, center: [++x, 0] }, style, overlays });
        assert.ok(outcome.status === 'applied', JSON.stringify(outcome));
        return outcome.diagnostics.map(d => [d.path, d.recovery]);
      };
      if (recovery === 'retained') assert.deepEqual(await submit(pins('red', version)), []);
      assert.deepEqual(await submit(pins('bad', version)), [['overlays[0].style', recovery]]);
      assert.equal(checks, 1);

      const other = { scope: 'other', style: points(0, 'red') };
      assert.deepEqual(await submit(pins('bad', version)), [['overlays[0].style', recovery]]);
      assert.equal(checks, 0, 'a camera move does not check the invalid overlay again');
      if (version) assert.equal(reads, 0, 'its unchanged source is not scanned either');
      assert.deepEqual(await submit(other, pins('bad', version)), [['overlays[1].style', recovery]]);
      assert.equal(checks, 1, 'only the new overlay is checked');

      assert.deepEqual(await submit(pins('bad2', version)), [['overlays[0].style', recovery]]);
      assert.equal(checks, 1, 'a changed overlay is checked');
      assert.deepEqual(await submit(pins('blue', version)), []);
      assert.equal(checks, 1, 'a repaired overlay is checked');
      if (version) assert.equal(reads, 0, 'the failed submission vouches for its own source');

      // The verdict also depends on the borrowed base source.
      const borrow = async (maxzoom: number) => {
        checks = 0;
        const outcome = await session.submit({
          view: { ...view, center: [++x, 0] }, style: { ...style, sources: { shared: { ...source, maxzoom } as typeof source } },
          overlays: [{ ...pins('bad', version), baseSources: ['shared'] }],
        });
        assert.ok(outcome.status === 'applied');
        return [checks, outcome.diagnostics.length];
      };
      assert.deepEqual([await borrow(5), await borrow(5), await borrow(6)], [[1, 1], [0, 1], [1, 1]]);

      // Only a declaration error belongs to the overlay.
      trap = true;
      const failed = await session.submit({ view, style, overlays: [pins('green', version)] });
      trap = false;
      assert.ok(failed.status === 'rejected' && failed.diagnostics[0].message === 'unreachable');
      session.dispose();
    }
  }
}

/** Reordering overlays keeps their captured branches, with or without version tokens. */
async function checkReorder() {
  const edits: StyleEdit[][] = [];
  const backend = {
    snapshot: { revision: 0 }, validateStyle() {}, validateOverlay() {}, dispose() {},
    editLayers(_: string, captured: StyleEdit[]) { edits.push(captured); },
    setStyle() { assert.fail('unexpected replacement'); },
  };
  for (const sourceVersions of [undefined, { points: 1 }]) {
    const session = createSession(async () => backend as unknown as Backend, {});
    const overlay = (scope: string) => ({ scope, style: points(0, 'red'), sourceVersions });
    const base = background('red', 'bg');
    await session.submit({ view, style: base, overlays: [overlay('a'), overlay('b')] });
    edits.length = 0;
    assert.equal((await session.submit({ view, style: base, overlays: [overlay('b'), overlay('a')] })).status, 'applied');
    assert.deepEqual(edits.flat().map(edit => edit.type), ['move-layer']);
    session.dispose();
  }
}

export async function checkOverlays(create: Create) {
  await checkReorder();
  await checkFailureReuse();
  await checkRecovery(create);
  await checkBorrowedRecovery(create);
  checkReuse();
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
    const credited = (await warm.render())!;
    assert.deepEqual(credited.attributions, [
      { source: 'points', html: '© points' },
      { scope: 'pins', source: 'points', html: '© points' },
      { scope: 'pins:/1', source: 'points', html: '© points' },
    ]);
    assert.equal((await credited.readImage()).attributions, credited.attributions);
    // The store lists the credits of the picture on screen, not of a frame still being prepared.
    assert.equal(warm.presented.getSnapshot(), undefined);
    assert.ok(warm.present(credited, () => {}));
    assert.equal(warm.presented.getSnapshot()?.attributions, credited.attributions);
    assert.equal(warm.presented.getSnapshot()?.isLoading, false);
    state.selected = false;
    await warm.submit(scoped);
    assert.deepEqual(await sample(warm, 32, 64, 96), [blue, green, green]);
    scoped.overlays[1].featureState = [{ source: 'points', id: '42', state: { selected: true } }];
    await warm.submit(scoped);
    assert.deepEqual(await sample(warm, 32, 64, 96), [blue, green, blue]);
    await warm.submit({ ...scoped, featureState: [] });
    assert.deepEqual(await sample(warm, 32, 64, 96), [red, green, blue]);
    // A longer first fragment must not shift the reused state of the second.
    // Duplicate IDs still merge in declaration order.
    const expanded = { ...overlay, featureState: [...entry(false), ...entry(true)] };
    await warm.submit({ ...scoped, overlays: [expanded, scoped.overlays[1]] });
    assert.deepEqual(await sample(warm, 32, 64, 96), [blue, blue, blue]);
    await warm.submit({ ...scoped, featureState: [], overlays: [scoped.overlays[1], overlay] });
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
  await checkOverlayBindings(create);
  console.log('ok: isolated overlay IDs and state, refs, missing sources, atomic rejection, anchor order and late base A');
}
