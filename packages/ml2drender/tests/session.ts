import assert from 'node:assert/strict';
import { createSession } from '../src/session.ts';
import type { Backend } from '../src/api.ts';
import { checkOverlays } from './overlays.ts';
import { checkMembership } from './membership.ts';
import { checkLineBreaking } from './line-breaking.ts';
import { checkMoves } from './moves.ts';
import { checkSourceData } from './source-data.ts';
import { checkDefaults } from './state-defaults.ts';
import { checkQueries } from './queries.ts';
import { checkImages } from './images.ts';
import { checkSubmitView } from './submit-view.ts';
import { checkVersionsAndDiagnostics } from './versions-diagnostics.ts';
import type { InitOptions, MapSession, MapSnapshot, SnapshotOptions, StyleSpecification, View } from '../src/index.ts';

const view: View = { center: [0, 0], width: 16, height: 16, zoom: 2 };
const background = (color: string): MapSnapshot => ({
  view,
  style: { version: 8, sources: {}, layers: [{ id: 'bg', type: 'background', paint: { 'background-color': color } }] },
});
const red = background('#ff0000');
const blue = background('#0000ff');

async function pixel(session: MapSession) {
  const frame = await session.render();
  assert.ok(frame);
  const { data, width, height } = frame.image;
  const i = (width * (height / 2) + width / 2) * 4;
  return [...data.subarray(i, i + 4)];
}

/** Exercise the same state transitions and actual rendered pixels in both packages. */
export async function checkSession(create: (options?: InitOptions & SnapshotOptions) => MapSession) {
  await checkMoves(create);
  await checkLineBreaking(create);
  await checkMembership(create);
  await checkSourceData(create);
  await checkDefaults(create);
  await checkImages(create);
  await checkQueries(create);
  await checkSubmitView(create);
  await checkPresentation(create({ cache: { ttlMs: 0 } }));
  await checkRejections(create);
  await checkValidation(create);
  await checkSubscribers(create());
  await checkDisplay();
  await checkExport(create);
  const session = create();
  let notices = 0;
  const stop = session.subscribe(() => { notices++; });
  assert.equal(await session.render(), undefined);
  assert.equal((await session.submit({ ...red, view: { ...view, width: 0 } })).status, 'rejected');
  assert.equal(await session.render(), undefined);

  // The first renderer may still be initializing. Only the last submission owns publication.
  const first = session.submit(blue);
  await Promise.resolve();
  const pending = session.submit(red);
  assert.equal(session.submit(background('#ff0000')), pending);
  assert.equal((await first).status, 'superseded');
  assert.deepEqual(await pending, { status: 'applied', revision: 1, diagnostics: [] });
  assert.deepEqual(await pixel(session), [255, 0, 0, 255]);

  // Returning to A while B is pending differs from applying A after B committed.
  const results = await Promise.all([session.submit(blue), session.submit(red)]);
  assert.deepEqual(results.map(r => r.status), ['superseded', 'unchanged']);
  assert.equal(notices, 1);
  assert.deepEqual(await pixel(session), [255, 0, 0, 255]);
  const a = session.submit(blue);
  const b = session.submit(background('#00ff00'));
  const c = session.submit(blue);
  assert.deepEqual((await Promise.all([a, b, c])).map(r => r.status), ['superseded', 'superseded', 'applied']);
  assert.deepEqual(await pixel(session), [0, 0, 255, 255]);

  const frame = await session.render(12);
  const newer = await session.render(12);
  assert.ok(frame && newer);
  assert.equal(newer.revision, 2);
  assert.equal(newer.needsRedraw, false);
  await assert.rejects(session.render(11), /nowMs/);
  const other = create();
  await other.submit(red);
  await other.submit(blue);
  assert.equal(other.present(newer, () => assert.fail('unexpected draw')), false);
  assert.equal(other.presentFrame(newer, () => assert.fail('foreign frame')), false);
  assert.equal(other.presented.getSnapshot(), undefined);
  other.dispose();
  assert.equal(session.present(newer, image => assert.equal(image, newer.image)), true);
  assert.equal(session.present(newer, () => assert.fail('unexpected draw')), false);
  assert.equal(session.present(frame, () => assert.fail('unexpected draw')), false);
  assert.equal(session.presentFrame(frame, () => assert.fail('older frame')), false);
  const shown = session.presented.getSnapshot();
  assert.equal(shown?.sequence, newer.sequence);
  assert.throws(() => shown!.queryRenderedFeatures(), /queryable/);

  const stale = await session.render(13);
  assert.ok(stale);
  const invalid: StyleSpecification = {
    ...red.style,
    layers: [{ id: 'bg', type: 'background', paint: { 'background-color': '#ff0000', 'background-opacity': -1 } }],
  };
  const reject = await session.submit({ style: invalid, view: { ...view, width: 32 } });
  assert.ok(reject.status === 'rejected' && reject.diagnostics[0].message.includes('background-opacity'));
  assert.equal((await session.submit({ ...red, view: { ...view, width: 0 } })).status, 'rejected');
  assert.equal((await session.submit({ ...red, featureState: [{ source: 'x', id: NaN, state: {} }] })).status, 'rejected');
  assert.equal((await session.render(14))!.image.width, 16);
  assert.deepEqual(await pixel(session), [0, 0, 255, 255]);
  assert.equal(notices, 2);
  stop();
  assert.equal((await session.submit(red)).status, 'applied');
  assert.equal(session.present(stale, () => assert.fail('unexpected draw')), false);
  assert.equal(session.presentFrame(stale, () => assert.fail('old revision')), false);
  assert.equal(session.presented.getSnapshot(), shown);
  assert.equal(notices, 2);
  const abandoned = session.submit(blue);
  session.dispose();
  session.dispose();
  assert.equal((await abandoned).status, 'disposed');
  assert.equal((await session.submit(red)).status, 'disposed');
  assert.equal(await session.render(), undefined);

  // Capture nested data before the first await. A later submit reads in-place
  // mutations and dropping overrides restores the original state.
  const map = create();
  const state = { selected: true };
  const snapshot: MapSnapshot = {
    style: {
      version: 8,
      sources: { g: { type: 'geojson', data: {
        type: 'Feature', id: 1, properties: {}, geometry: { type: 'Point', coordinates: [0, 0] },
      } } },
      state: { color: { default: '#ff0000' } },
      layers: [{ id: 'point', source: 'g', type: 'circle', paint: {
        'circle-color': ['case', ['boolean', ['feature-state', 'selected'], false], '#0000ff', ['global-state', 'color']],
      } }],
    },
    view: { ...view, center: [0, 0] },
    featureState: [{ source: 'g', id: 1, state }],
    globalState: { color: '#00ff00' },
  };
  const captured = map.submit(snapshot);
  state.selected = false;
  snapshot.view.center[0] = 90;
  assert.equal((await captured).status, 'applied');
  assert.deepEqual(await pixel(map), [0, 0, 255, 255]);
  snapshot.view.center[0] = 0;
  await map.submit(snapshot);
  assert.deepEqual(await pixel(map), [0, 255, 0, 255]);
  await map.submit({ style: snapshot.style, view });
  assert.deepEqual(await pixel(map), [255, 0, 0, 255]);
  map.dispose();

  // Restore the whole selection on a new handle. A warm one must get
  // replacements, including removed keys, keyed by source/layer/string ID.
  for (const ttlMs of [0, 60_000]) {
    const selected = create({ cache: { ttlMs } });
    const other = [
      { source: 'g', sourceLayer: '', id: 1, state: { selected: true } },
      { source: 'g', sourceLayer: 'land', id: 1, state: { selected: true } },
      { source: 'elsewhere', id: 1, state: { selected: true } },
    ];
    const on = { source: 'g', id: 1, state: { selected: true } };
    const off = { source: 'g', id: '1', state: { other: true } };
    const check = async (featureState: MapSnapshot['featureState'], active: boolean) => {
      const input = { ...snapshot, featureState };
      const outcome = await selected.submit(input);
      assert.ok(outcome.status === 'applied' || outcome.status === 'unchanged');
      const frame = (await selected.render())!;
      const fresh = create();
      try {
        await fresh.submit(input);
        assert.deepEqual(frame.image.data, (await fresh.render())!.image.data);
        assert.deepEqual(await pixel(selected), active ? [0, 0, 255, 255] : [0, 255, 0, 255]);
      } finally {
        fresh.dispose();
      }
    };
    try {
      await check([on, ...other], true);
      await check([off, ...other], false);
      await check([...other, on], true);
      await check(other, false);
      await check([on, off, ...other], true); // duplicates merge in declaration order
      await check([on, { ...on, state: { selected: false } }, ...other], false);
      // Two submissions between draws. The first one never reached this handle.
      await selected.submit({ ...snapshot, featureState: [off, ...other] });
      await check([on, ...other], true);
      await selected.submit(red);
      await check([on, ...other], true);
      await check(undefined, false);
    } finally {
      selected.dispose();
    }
  }

  // Stable branches need no traversal in immutable mode. Fresh equal
  // records (including reordered keys) still skip publication.
  let reads = 0;
  const inputs = create({ immutable: true });
  const style = {
    ...red.style,
    get layers() { reads++; return red.style.layers; },
  };
  await inputs.submit({ view, style, globalState: { a: 1, b: 2 } });
  const initialReads = reads;
  assert.equal((await inputs.submit({ view, style, globalState: { b: 2, a: 1 } })).status, 'unchanged');
  assert.equal(reads, initialReads);
  await inputs.submit({ view, style: { ...style, layers: blue.style.layers } });
  assert.deepEqual(await pixel(inputs), [0, 0, 255, 255]);
  inputs.dispose();

  // Changing a parent in a declarative style must update its ref child too.
  const inherited = create();
  const withParent = (filter: boolean): StyleSpecification => ({
    ...snapshot.style,
    layers: [
      { id: 'parent', type: 'circle', source: 'g', filter, paint: { 'circle-color': '#ff0000' } },
      { id: 'child', ref: 'parent', paint: { 'circle-color': '#00ff00' } },
    ],
  } as unknown as StyleSpecification);
  await inherited.submit({ view, style: withParent(false) });
  assert.deepEqual(await pixel(inherited), [0, 0, 0, 0]);
  await inherited.submit({ view, style: withParent(true) });
  assert.deepEqual(await pixel(inherited), [0, 255, 0, 255]);
  inherited.dispose();

  // The old fetch ignores cancellation and fails late. Publishing B must not
  // depend on finishing A, and a rejected A frame must not escape the session.
  let began!: () => void;
  const started = new Promise<void>(resolve => { began = resolve; });
  let fail!: (reason: Error) => void;
  const late = new Promise<never>((_, reject) => { fail = reject; });
  let calls = 0;
  const blocked = create({ loadResource: () => { calls++; began(); return late; } });
  const remote = {
    ...snapshot.style, sources: { g: { type: 'geojson' as const, data: 'test://delayed' } },
  };
  assert.equal((await blocked.submit({ style: remote, view })).status, 'applied');
  assert.equal(calls, 0);
  const oldFrame = blocked.render();
  await started;
  assert.equal((await blocked.submit(blue)).status, 'applied');
  assert.deepEqual(await pixel(blocked), [0, 0, 255, 255]);
  fail(new Error('late'));
  assert.equal(await oldFrame, undefined);
  blocked.dispose();
  await checkOverlays(create);
  await checkVersionsAndDiagnostics(create);
  console.log('ok: map session submissions, rollback, captured state, frame ownership and late resources');
}

async function checkPresentation(session: MapSession) {
  const { subscribe, getSnapshot } = session.presented;
  const sequences: (number | undefined)[] = [];
  subscribe(map => sequences.push(map?.sequence));
  assert.deepEqual(sequences, [undefined]);
  let redraws = 0;
  session.subscribe(() => { redraws++; });
  const camera: View = { center: [0, 0], zoom: 0, bearing: 90, width: 128, height: 128, pixelRatio: 2, margin: 7 };
  const style: StyleSpecification = {
    version: 8,
    state: { p: { default: 'mercator' } },
    projection: { type: ['global-state', 'p'] },
    sources: { g: { type: 'geojson', data: {
      type: 'Feature', properties: {}, geometry: { type: 'Point', coordinates: [22.5, 0] },
    } } },
    layers: [{ id: 'marker', type: 'circle', source: 'g', paint: { 'circle-color': '#ff0000' } }],
  };
  const update = async (p: string) => {
    assert.equal((await session.submit({ view: camera, style, globalState: { p } })).status, 'applied');
    const frame = await session.render();
    assert.ok(frame);
    return frame;
  };
  const flat = await update('mercator');
  assert.equal(getSnapshot(), undefined);
  assert.ok(session.present(flat, () => assert.equal(getSnapshot(), undefined)));
  const first = getSnapshot();
  assert.ok(first && Object.isFrozen(first) && Object.isFrozen(first.view) && Object.isFrozen(first.view.center));
  assert.equal(first.revision, flat.revision);
  assert.deepEqual(first.project([22.5, 0]), [64, 32]);
  assert.deepEqual(first.unproject([64, 32]), [22.5, 0]);
  assert.equal(first.project([0, NaN]), null);
  assert.equal(first.unproject([Infinity, 0]), null);
  assert.equal(redraws, 1);
  const stop = subscribe(value => assert.equal(value, first));
  stop();

  const globe = await update('globe');
  assert.equal(getSnapshot(), first);
  assert.throws(() => session.present(globe, () => { throw new Error('draw failed'); }), /draw failed/);
  assert.equal(getSnapshot(), first);
  assert.deepEqual(sequences, [undefined, flat.sequence]);
  assert.ok(session.present(globe, () => {
    assert.equal(getSnapshot(), first);
    assert.equal(session.present(globe, () => assert.fail('recursive draw')), false);
  }));
  const second = getSnapshot();
  assert.ok(second && second !== first);
  assert.equal(second.project([180, 0]), null);
  assert.equal(second.unproject([0, 0]), null);
  const point = second.project([22.5, 0]);
  assert.ok(point && point[1] > 33 && point[1] < 34);
  const ll = second.unproject(point);
  assert.ok(ll && Math.abs(ll[0] - 22.5) < 1e-8 && Math.abs(ll[1]) < 1e-8);
  for (const [map, frame] of [[first, flat], [second, globe]] as const) {
    const [x, y] = map.project([22.5, 0])!;
    const { data, width } = frame.image;
    const offset = (Math.floor(y * 2) * width + Math.floor(x * 2)) * 4;
    assert.deepEqual([...data.subarray(offset, offset + 4)], [255, 0, 0, 255]);
  }
  const identity = await update('identity');
  camera.center[0] = 90;
  assert.ok(session.present(identity, () => {}));
  assert.deepEqual(getSnapshot()?.view.center, [0, 0]);
  assert.deepEqual(getSnapshot()?.project([11.25, 0]), [64, 32]);
  assert.deepEqual(getSnapshot()?.unproject([64, 32]), [11.25, 0]);
  const next = await session.render();
  assert.ok(next && session.present(next, () => {}));
  assert.equal(getSnapshot()?.revision, identity.revision);
  assert.equal(getSnapshot()?.sequence, next.sequence);
  assert.equal(redraws, 3);
  const final = await session.render();
  assert.ok(final);
  assert.equal(session.present(final, () => session.dispose()), false);
  assert.equal(getSnapshot(), undefined);
  assert.deepEqual(sequences, [undefined, flat.sequence, globe.sequence, identity.sequence, next.sequence, undefined]);
  // Neither a newer view nor expiration of the underlying render handle changes an old snapshot.
  assert.deepEqual(first.project([22.5, 0]), [64, 32]);
  assert.deepEqual(second.project([22.5, 0]), point);
  console.log('ok: presented coordinates, projection state, CSS pixels, failed and nested draws, disposal');
}

/** The last valid submission wins, however the invalid ones after it are timed. */
async function checkRejections(create: (options?: InitOptions & SnapshotOptions) => MapSession) {
  const green = background('#00ff00');
  const badStyle = (opacity: number): MapSnapshot => ({ view, style: { ...blue.style, layers: [
    { id: 'bg', type: 'background', paint: { 'background-color': '#0000ff', 'background-opacity': opacity } },
  ] } });
  const badView: MapSnapshot = { ...blue, view: { ...view, width: 0 } };
  const statuses = async (submitted: ReturnType<MapSession['submit']>[]) => (await Promise.all(submitted)).map(r => r.status);
  for (const bad of [badView, badStyle(-1)]) {
    const session = create();
    await session.submit(red);
    assert.deepEqual(await statuses([session.submit(green), session.submit(bad)]), ['applied', 'rejected']);
    assert.deepEqual(await pixel(session), [0, 255, 0, 255]);

    // Skip several rejected styles. An older valid one stays superseded.
    assert.deepEqual(await statuses([red, blue, bad, badStyle(-2)].map(session.submit)),
      ['superseded', 'applied', 'rejected', 'rejected']);
    assert.deepEqual(await pixel(session), [0, 0, 255, 255]);

    // A valid submission, or a return to the applied one, still discards the rest.
    assert.deepEqual(await statuses([green, badStyle(-1), red].map(session.submit)), ['superseded', 'superseded', 'applied']);
    assert.deepEqual(await statuses([green, badStyle(-1), red].map(session.submit)), ['superseded', 'superseded', 'unchanged']);
    assert.deepEqual(await pixel(session), [255, 0, 0, 255]);

    // A rejected style can come with a valid view. Neither part applies.
    const wide = { ...view, width: 32 };
    assert.deepEqual(await statuses([{ ...green, view: wide }, { ...badStyle(-1), view }].map(session.submit)), ['applied', 'rejected']);
    assert.equal((await session.render())!.image.width, 32);

    const left = [green, badStyle(-1), blue].map(session.submit);
    session.dispose();
    assert.deepEqual(await statuses(left), ['disposed', 'disposed', 'disposed']);
  }
  console.log('ok: a rejected submission leaves the last valid one in force');
}

/** Whether a declaration is valid never depends on what the session showed before. */
async function checkValidation(create: (options?: InitOptions & SnapshotOptions) => MapSession) {
  const good = () => ({
    version: 8,
    sources: { a: { type: 'geojson', data: { type: 'Feature', id: 1, properties: {}, geometry: { type: 'Point', coordinates: [0, 0] } } } },
    layers: [
      { id: 'bg', type: 'background', paint: { 'background-color': '#ff0000' } },
      { id: 'dot', type: 'circle', source: 'a', paint: { 'circle-color': '#0000ff' } },
    ],
  } as any);
  const breaks: Record<string, (style: any) => void> = {
    range: s => { s.layers[0].paint['background-opacity'] = -1; },
    color: s => { s.layers[0].paint['background-color'] = 'nope'; },
    operator: s => { s.layers[1].filter = ['nope']; },
    property: s => { s.layers[1].paint['x-y'] = 1; },
    source: s => { delete s.sources.a; },
    duplicate: s => { s.layers[1].id = 'bg'; },
    data: s => { delete s.sources.a.data; },
    geometry: s => { s.sources.a.data.geometry.coordinates = [0]; },
  };
  const before = [[], [good()], [{ ...good(), name: 'other' }], [{ version: 8, sources: {}, layers: [] }]];
  for (const [name, damage] of Object.entries(breaks)) {
    const style = good();
    damage(style);
    for (const previous of before) {
      const session = create();
      for (const style of previous) assert.equal((await session.submit({ style, view })).status, 'applied');
      assert.equal((await session.submit({ style, view })).status, 'rejected', name);
      // The session recovers with the next valid declaration.
      assert.match((await session.submit({ style: good(), view })).status, /applied|unchanged/);
      assert.deepEqual(await pixel(session), [0, 0, 255, 255]);
      session.dispose();
    }
  }
  await checkDeclarationScope(create);
  console.log('ok: validation does not depend on the session history');
}

/** Which fields and source types a session refuses, on the initial, edit, fallback and replacement paths. */
async function checkDeclarationScope(create: (options?: InitOptions & SnapshotOptions) => MapSession) {
  const coordinates = [[0, 1], [1, 1], [1, 0], [0, 0]];
  const tiles = ['test://tiles/{z}/{x}/{y}'];
  const geojson = { type: 'geojson', data: { type: 'FeatureCollection', features: [] } };
  const root = (fields: object) => (s: any) => { Object.assign(s, fields); };
  const source = (added: object) => (s: any) => { s.sources.added = added; };
  // The path that a rejection names, or null for a declaration that applies.
  const cases: Record<string, [(style: any) => void, string | null]> = {
    'root field': [root({ id: 'test', extra: true }), null],
    'dotted root field': [root({ 'transition.extra': 1 }), null],
    transition: [root({ transition: { duration: 0, extra: 1 } }), 'transition.extra'],
    geojson: [source({ ...geojson, extra: true }), 'sources["added"].extra'],
    image: [source({ type: 'image', url: 'test://image.png', coordinates, extra: true }), 'sources["added"].extra'],
    video: [source({ type: 'video', urls: ['test://movie.mp4'], coordinates, extra: true }), 'sources["added"].extra'],
    'known video': [source({ type: 'video', urls: ['test://movie.mp4'], coordinates }), null],
    'unknown type': [source({ type: 'wat' }), 'sources["added"].type'],
    vector: [source({ type: 'vector', tiles, extra: true }), null],
    raster: [source({ type: 'raster', tiles, extra: true }), null],
    'raster-dem': [source({ type: 'raster-dem', tiles, extra: true }), null],
    'numeric promoteId': [source({ type: 'vector', tiles, promoteId: 1 }), null],
    'promoteId map': [source({ type: 'vector', tiles, promoteId: { a: 42 } }), 'sources["added"].promoteId'],
    'reversed zooms': [source({ type: 'vector', tiles, minzoom: 10, maxzoom: 2 }), null],
    'state entry': [root({ state: { foo: 2 } }), null],
  };
  const base = (color = '#ff0000', fields = {}): any =>
    ({ version: 8, ...fields, sources: {}, layers: [{ id: 'bg', type: 'background', paint: { 'background-color': color } }] });
  const outcome = async (session: MapSession, snapshot: MapSnapshot) => {
    const result = await session.submit(snapshot);
    assert.ok(result.status === 'applied' || result.status === 'rejected');
    return { status: result.status, diagnostics: result.diagnostics };
  };
  for (const [name, [change, path]] of Object.entries(cases)) {
    const style = base('#0000ff');
    change(style);
    const fresh = create();
    const expected = await outcome(fresh, { style, view });
    assert.equal(expected.status, path === null ? 'applied' : 'rejected', name);
    if (path !== null) {
      assert.equal(expected.diagnostics[0]!.path, 'style', name);
      assert.ok(expected.diagnostics[0]!.message.includes(path), `${name}: ${expected.diagnostics[0]!.message}`);
    }
    // An edit from the same root, one from an empty style, and a replacement forced by another root field.
    for (const previous of [base(), { version: 8, sources: {}, layers: [] } as any, base('#ff0000', { name: 'other' })]) {
      const session = create();
      const applied = { style: previous, view };
      assert.equal((await session.submit(applied)).status, 'applied');
      await session.render();
      const before = session.presented.getSnapshot();
      assert.deepEqual(await outcome(session, { style, view: { ...view, width: 32 } }), expected, name);
      if (path === null) {
        assert.deepEqual(await pixel(session), [0, 0, 255, 255], name);
      } else {
        // Nothing of the rejected submission applies, its camera included.
        assert.equal(session.presented.getSnapshot(), before, name);
        assert.equal((await session.submit(applied)).status, 'unchanged', name);
        assert.equal((await session.render())?.image.width, 16, name);

        // A valid submission still waiting behind the rejected one takes effect.
        const waiting = session.submit({ style: base('#00ff00'), view });
        assert.equal((await session.submit({ style, view })).status, 'rejected', name);
        assert.equal((await waiting).status, 'applied', name);
        assert.deepEqual(await pixel(session), [0, 255, 0, 255], name);
      }
      session.dispose();
    }
    // An overlay's sources follow the same rules.
    if (style.sources.added) {
      const overlays = [{ scope: 'app', style: { sources: style.sources, layers: [] } }];
      const session = create();
      assert.equal((await session.submit({ style: base(), view, overlays })).status, path === null ? 'applied' : 'rejected', name);
      session.dispose();
    }
    fresh.dispose();
  }
}

/** Every subscriber hears about a presentation even if an earlier one throws. */
async function checkSubscribers(session: MapSession) {
  await session.submit(red);
  const seen: (number | undefined)[] = [];
  let fail = false;
  session.presented.subscribe(() => { if (fail) throw new Error('subscriber'); });
  session.presented.subscribe(map => seen.push(map?.sequence));
  const frame = (await session.render())!;
  fail = true;
  assert.throws(() => session.present(frame, () => {}), /subscriber/);
  assert.deepEqual(seen, [undefined, frame.sequence]);
  fail = false;
  session.dispose();
  console.log('ok: a throwing subscriber does not hide a presentation from the others');
}

/** A frame can be inspected and committed before the first request for pixels. */
async function checkDisplay() {
  let reads = 0;
  const backend: Partial<Backend> = {
    validateStyle() {}, editLayers() {}, dispose() {},
    async render() {
      return {
        camera: { state: { lng: 0, lat: 0, zoom: 0, bearing: 0, width: 1, height: 1, pixelRatio: 1, weight: 0 }, project: () => null, unproject: () => null },
        isLoading: true, isFading: true, attributions: [],
        get bytes() { reads++; return new Uint8Array(25 * 24 * 4); },
      };
    },
  };
  const session = createSession(async () => backend as Backend, {});
  await session.submit({ ...red, view: { ...view, width: 17, pixelRatio: 1.48 } });
  const frame = (await session.render())!;
  assert.deepEqual([frame.width, frame.height], [25, 24]);
  assert.ok(frame.isLoading && frame.needsRedraw);
  assert.ok(Object.isFrozen(frame.view) && Object.isFrozen(frame.view.center));
  assert.throws(() => session.presentFrame(frame, (async () => {}) as () => void), /synchronous/);
  assert.equal(session.presented.getSnapshot(), undefined);
  assert.ok(session.presentFrame(frame, () => {}));
  assert.equal(session.presented.getSnapshot()?.view, frame.view);
  assert.equal(session.presented.getSnapshot()?.isLoading, true);
  assert.equal(reads, 0);
  const image = await frame.readImage();
  assert.equal(image, frame.image);
  assert.equal(await frame.readImage(), image);
  assert.equal(reads, 1);
  session.dispose();
}

/** The displayed picture can be saved after its renderer has been replaced or released. */
async function checkExport(create: (options?: InitOptions & SnapshotOptions) => MapSession) {
  const session = create({ cache: { ttlMs: Infinity } });
  await session.submit(red);
  const frame = (await session.render())!;
  const retained = (await session.render())!;
  // Legacy present ignores even a Promise return and publishes in the same turn.
  let received: typeof frame.image | undefined;
  assert.equal(session.present(frame, async image => { received = image; }), true);
  assert.equal(received, frame.image);
  assert.equal(session.presented.getSnapshot()?.sequence, frame.sequence);
  const { image } = frame;
  const encode = () => Promise.all([image.toPng(), image.toWebp(), image.toJpeg(80)]);
  const expected = await encode();
  // Changing the style and images together needs another renderer.
  const icon = { width: 1, height: 1, data: new Uint8ClampedArray(4) };
  assert.equal((await session.submit({ ...blue, images: { icon } })).status, 'applied');
  assert.equal(session.presented.getSnapshot()?.revision, frame.revision);
  assert.deepEqual(await encode(), expected);
  session.dispose();
  assert.deepEqual(await encode(), expected);
  assert.deepEqual(await (await retained.readImage()).toPng(), expected[0]);
  console.log('ok: a displayed frame can be encoded after its renderer is gone');
}
