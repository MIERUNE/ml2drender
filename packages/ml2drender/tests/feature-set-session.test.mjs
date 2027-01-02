import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { createMapSession as createWasm, FeatureSet, isIndexedCollection } from '../src/index.ts';
import { createWorkerSession, serveWorkerSession } from '../src/browser-entry.ts';
import { createMapSession as createNative, FeatureSet as NativeFeatureSet } from '../../ml2drender-node/src/index.ts';
import { serializeStylePatch, StyleSnapshot } from '../src/api.ts';

assert.equal(NativeFeatureSet, FeatureSet);
const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
const view = { center: [12, -10], zoom: 4, width: 256, height: 128, margin: 0 };
const point = (id, lng) => ({
  type: 'Feature', id, properties: { label: 'point ' + id, key: String(id), lng },
  geometry: { type: 'Point', coordinates: [lng, -10] },
});
const start = () => FeatureSet.from([point(7, 9), point('b', 11), point(8, 14)]);
const plain = set => ({ type: 'FeatureCollection', features: Array.from(set.features()) });
const selected = ['case', ['boolean', ['feature-state', 'selected'], false], 'red', 'blue'];
function snapshot(data, { scoped, id = '7', source, color = selected } = {}) {
  const style = {
    sources: { points: { type: 'geojson', data, ...source } },
    layers: [{ id: 'dots', source: 'points', type: 'circle', paint: { 'circle-radius': 6, 'circle-color': color } }],
  };
  const featureState = [{ source: 'points', id, state: { selected: true } }];
  return scoped
    ? { view, style: { version: 8, sources: {}, layers: [] }, overlays: [{ scope: 'a/@', style, featureState }] }
    : { view, style: { version: 8, ...style }, featureState };
}

async function submit(session, input, expected = 'applied') {
  const result = await session.submit(input);
  assert.equal(result.status, expected, JSON.stringify(result));
  return result;
}

async function draw(session, scoped) {
  const frame = await session.render();
  assert(frame && !frame.image.isLoading);
  assert(session.present(frame, () => {}));
  const shown = session.presented.getSnapshot();
  assert.equal(shown.revision, frame.revision);
  const rendered = (await shown.queryRenderedFeatures()).features;
  const source = (await shown.querySourceFeatures(scoped ? { scope: 'a/@', id: 'points' } : 'points')).features;
  const hits = await Promise.all([9, 10, 11, 12, 13, 14, 15].map(async lng =>
    (await shown.queryRenderedFeatures(shown.project([lng, -10]))).features));
  return { pixels: Buffer.from(frame.image.data), rendered, source, hits };
}

async function compare(open, session, set, options) {
  const fresh = open();
  try {
    await submit(fresh, snapshot(plain(set), options));
    const a = await draw(session, options?.scoped);
    const b = await draw(fresh, options?.scoped);
    assert(a.pixels.equals(b.pixels), 'RGBA differs from a fresh ordinary GeoJSON session');
    assert.deepEqual(a.rendered, b.rendered);
    assert.deepEqual(a.source, b.source);
    assert.deepEqual(a.hits, b.hits);
    return a;
  } finally {
    fresh.dispose();
  }
}

// Instrument only the prototype and the existing internal replay boundary.
function observe(t) {
  const full = t.mock.method(FeatureSet.prototype, 'features');
  const writes = t.mock.method(StyleSnapshot.prototype, 'record');
  return {
    reset() { full.mock.resetCalls(); writes.mock.resetCalls(); },
    reads() { return full.mock.callCount(); },
    writes() { return writes.mock.callCount(); },
    patch() {
      assert.equal(full.mock.callCount(), 0, 'materialized a complete FeatureCollection');
      assert.equal(writes.mock.callCount(), 1);
      const { edits } = JSON.parse(serializeStylePatch(writes.mock.calls[0].arguments[0], 0));
      assert.equal(edits.length, 1);
      assert.equal(edits[0].type, 'update-geojson');
      return edits[0];
    },
  };
}

for (const [name, create] of [['Wasm', options => createWasm({ wasm, ...options })], ['Node', createNative]]) {
  const open = options => create({ cache: { ttlMs: Infinity }, queryable: true, ...options });

  for (const scoped of [false, true]) for (const immutable of [false, true]) {
    test(name + ' skipped submissions and undo, scoped=' + scoped + ', immutable=' + immutable, async t => {
      const trace = observe(t);
      const a = start(), b = a.update(point(7, 12)), c = b.update(point('b', 13));
      const session = open({ immutable });
      t.after(() => session.dispose());
      const input = set => snapshot(set.data, { scoped });
      await submit(session, input(a));
      const initial = await compare(open, session, a, { scoped });
      assert.equal(initial.hits[0][0].id, 7);
      trace.reset();
      const skipped = session.submit(input(b));
      const latest = session.submit(input(c));
      assert.equal((await skipped).status, 'superseded');
      assert.equal((await latest).status, 'applied');
      assert.deepEqual(trace.patch().upsert, [point(7, 12), point('b', 13)]);
      assert.equal(session.presented.getSnapshot().queryRenderedFeatures().features.some(f => f.properties.lng === 9), true);
      const next = await compare(open, session, c, { scoped });
      assert.equal(next.hits[0].length, 0);
      assert.equal(next.hits[3][0].id, 7);
      const pixel = (128 * 256 / 2 + 128) * 4;
      assert.deepEqual([...next.pixels.subarray(pixel, pixel + 4)], [255, 0, 0, 255]);
      trace.reset();
      await submit(session, input(a));
      assert.equal(trace.patch().upsert.length, 2);
      await compare(open, session, a, { scoped });
      trace.reset();
      const temporary = session.submit(input(b));
      await submit(session, input(a), 'unchanged');
      assert.equal((await temporary).status, 'superseded');
      assert.equal(trace.reads(), 0);
    });
  }

  test(name + ' multi-chunk edits survive coalescing, version tokens and submitView', async t => {
    const session = open();
    t.after(() => session.dispose());
    const rows = Array.from({ length: 800 }, (_, id) => point(id, 60));
    rows[7] = point(7, 9);
    rows[790] = point(790, 14);
    const a = FeatureSet.from(rows), b = a.update(point(7, 10)), c = b.update(point(790, 13));
    const input = (set, version) => ({ ...snapshot(set.data), sourceVersions: { points: version } });
    await submit(session, input(a, 1));
    await compare(open, session, a);
    const trace = observe(t);
    await submit(session, input(b, 1), 'unchanged');
    const first = session.submit(input(b, 2));
    const second = session.submit(input(c, 3));
    const same = session.submit(input(c, 3));
    assert.equal(same, second);
    const latest = session.submitView({ ...view, width: 260 });
    assert.equal((await first).status, 'superseded');
    assert.equal((await second).status, 'superseded');
    assert.equal((await latest).status, 'applied');
    assert.deepEqual(trace.patch().upsert, [point(7, 10), point(790, 13)]);
    assert.equal((await session.submitView(view)).status, 'applied');
    await compare(open, session, c);
  });

  test(name + ' independent sessions, rejection and fallback to the last pending valid edit', async t => {
    const a = start(), b = a.update(point(7, 12)), c = b.update(point('b', 13));
    const first = open(), second = open();
    t.after(() => { first.dispose(); second.dispose(); });
    await submit(first, snapshot(a.data));
    await submit(second, snapshot(a.data));
    const pending = first.submit(snapshot(b.data));
    await submit(first, snapshot(c.data, { color: 'invalid-color' }), 'rejected');
    assert.equal((await pending).status, 'applied');
    await compare(open, first, b);
    const trace = observe(t);
    await submit(first, snapshot(c.data));
    assert.deepEqual(trace.patch().upsert, [point('b', 13)]);
    trace.reset();
    await submit(second, snapshot(c.data));
    assert.deepEqual(trace.patch().upsert, [point(7, 12), point('b', 13)]);
    await compare(open, first, c);
    await compare(open, second, c);
  });

  test(name + ' deletion and append, middle insertion, reordering and ordinary GeoJSON transitions', async t => {
    const session = open();
    t.after(() => session.dispose());
    const a = start(), b = a.remove(7).insert(point(undefined, 10));
    const c = b.insert(point(10, 12), 8), d = c.remove('b').insert(point('b', 15));
    await submit(session, snapshot(a.data));
    const trace = observe(t);
    await submit(session, snapshot(b.data, { id: 9 }));
    assert.deepEqual(trace.patch().remove, ['7']);
    assert.deepEqual(trace.patch().upsert, [{ ...point(undefined, 10), id: 9 }]);
    await compare(open, session, b, { id: 9 });
    for (const set of [c, d]) {
      trace.reset();
      await submit(session, snapshot(set.data));
      assert.equal(trace.reads(), 1);
      await compare(open, session, set);
    }
    const regular = plain(a);
    trace.reset();
    await submit(session, snapshot(regular));
    assert.equal(trace.reads(), 0);
    regular.features[0] = point(7, 10);
    await submit(session, snapshot(regular));
    await compare(open, session, a.update(point(7, 10)));
    await submit(session, snapshot(d.data));
    await compare(open, session, d);
  });

  test(name + ' alternate ID policies, clusters and filters use full data', async t => {
    const trace = observe(t);
    for (const source of [
      { generateId: true }, { promoteId: 'key' }, { cluster: true }, { filter: ['>=', ['get', 'lng'], 11] },
    ]) {
      const session = open();
      try {
        const a = start(), b = a.update(point(7, 12));
        await submit(session, snapshot(a.data, { source }));
        trace.reset();
        await submit(session, snapshot(b.data, { source }));
        assert.equal(trace.reads(), 1);
        await compare(open, session, b, { source });
      } finally {
        session.dispose();
      }
    }
  });

  test(name + ' retained overlay validates changed rows, then recovers from the applied value', async t => {
    const session = open({ overlayErrorPolicy: 'retain-last-valid' });
    t.after(() => session.dispose());
    const a = start(), b = a.update(point(7, 12));
    const broken = b.update({ ...point(8, 10), geometry: { type: 'Point', coordinates: [] } });
    const c = broken.update(point(8, 15)).update(point('b', 10));
    const scoped = { scoped: true };
    await submit(session, snapshot(a.data, scoped));
    const trace = observe(t);
    await submit(session, snapshot(b.data, scoped));
    assert.deepEqual(trace.patch().upsert, [point(7, 12)]);
    trace.reset();
    const result = await submit(session, snapshot(broken.data, scoped), 'unchanged');
    assert.equal(result.diagnostics[0].recovery, 'retained');
    assert.equal(trace.reads(), 0);
    await compare(open, session, b, scoped);
    trace.reset();
    await submit(session, snapshot(c.data, scoped));
    assert.deepEqual(trace.patch().upsert, [point('b', 10), point(8, 15)]);
    await compare(open, session, c, scoped);
  });

  for (const scoped of [false, true]) test(name + ' renderer replay, scoped=' + scoped, async t => {
    const session = open({ cache: { ttlMs: 0 } });
    t.after(() => session.dispose());
    const a = start(), b = a.update(point(7, 10)), c = b.remove('b').insert(point(9, 15));
    const empty = { view, style: { version: 8, sources: {}, layers: [] } };
    if (scoped) await submit(session, empty);
    for (const set of [a, b, c]) {
      await submit(session, snapshot(set.data, { scoped }));
      await compare(open, session, set, { scoped });
    }
    if (scoped) {
      await submit(session, empty);
      await submit(session, snapshot(a.data, { scoped }));
      await compare(open, session, a, { scoped });
    }
  });
}

const openWasm = () => createWasm({ wasm, immutable: true, queryable: true, cache: { ttlMs: Infinity } });

function openWorker(t, session = openWasm(), immutable = true) {
  const { port1, port2 } = new MessageChannel();
  const messages = [];
  port2.on('message', message => {
    const payload = message.payload;
    if (payload?.sources) messages.push(payload.sources[0]);
  });
  const stop = serveWorkerSession(port2, session);
  const worker = createWorkerSession(port1, { immutable });
  t.after(() => { worker.dispose(); stop(); port1.close(); port2.close(); });
  return { worker, messages };
}

for (const scoped of [false, true]) for (const immutable of [false, true])
test('Worker sparse edits and undo, scoped=' + scoped + ', immutable=' + immutable, async t => {
  const { worker, messages } = openWorker(t, openWasm(), immutable);
  const a = start(), b = a.update(point(7, 12)), c = b.remove('b').insert(point('new', 13));
  const options = { scoped };
  const show = set => submit(worker, snapshot(set.data, options));
  const trace = observe(t);
  await show(a);
  assert.equal(trace.reads(), 0, 'initial transfer materialized all rows');
  assert.equal(messages[0].indexed.kind, 'replace');
  await compare(openWasm, worker, a, options);
  trace.reset();
  await show(b);
  assert.equal(Object.hasOwn(messages[1].source, 'data'), false);
  assert.equal(messages[1].indexed.kind, 'patch');
  assert.deepEqual(messages[1].indexed.edits, [{ at: 0, rows: { runs: [-1, 1, 1, 2], added: [point(7, 12)] } }]);
  assert.deepEqual(trace.patch().upsert, [point(7, 12)]);
  await compare(openWasm, worker, b, options);
  trace.reset();
  await show(c);
  assert.deepEqual(trace.patch().remove, ['b']);
  assert.deepEqual(messages[2].indexed.edits[0].rows.added, [point('new', 13)]);
  await compare(openWasm, worker, c, options);
  // The wire can restore 'b' by position even though Rust needs a replacement.
  await show(a);
  assert.equal(messages[3].indexed.kind, 'patch');
  assert.deepEqual(messages[3].indexed.edits[0].rows.added, [point(7, 9), point('b', 11)]);
  await compare(openWasm, worker, a, options);
  // Without `immutable`, the worker receives ordinary GeoJSON inside the style again.
  await submit(worker, snapshot(plain(b), options));
  await compare(openWasm, worker, b, options);
  await show(a);
  assert.equal(messages.at(-1).indexed.kind, 'replace');
  await compare(openWasm, worker, a, options);
});

test('Worker takes a FeatureSet from a style that is edited in place', async t => {
  const { worker, messages } = openWorker(t, createWasm({ wasm, queryable: true, cache: { ttlMs: Infinity } }), false);
  const a = start(), b = a.update(point(7, 12)), c = b.update(point(7, 14));
  const next = snapshot(plain(a));
  // Proxies as in Svelte's $state, which structured clone refuses. Like it, leave the data itself alone.
  const reactive = value => !value || typeof value !== 'object' || isIndexedCollection(value) ? value
    : new Proxy(value, { get: (target, name) => reactive(Reflect.get(target, name)) });
  const live = reactive(next), source = next.style.sources.points;
  const trace = observe(t);
  for (const set of [a, b, c, a]) {
    source.data = set.data;
    trace.reset();
    await submit(worker, live);
    assert.equal(trace.reads(), 0);
    await compare(openWasm, worker, set);
  }
  assert.deepEqual(messages.map(m => m.indexed.kind), ['replace', 'patch', 'patch', 'patch']);
  // Edits after submit() returns belong to the next declaration, even while a draw holds this one back.
  source.data = b.data;
  const drawing = worker.render();
  const first = worker.submit(live);
  source.data = c.data;
  source.type = 'broken';
  await Promise.all([drawing, first]);
  await compare(openWasm, worker, b);
});

test('Worker advances the wire base after rejection and patches Rust from the applied value', async t => {
  const { worker, messages } = openWorker(t);
  const a = start(), b = a.update(point(7, 12)), c = b.update(point('b', 13));
  await submit(worker, snapshot(a.data));
  await compare(openWasm, worker, a);
  await submit(worker, snapshot(b.data, { color: 'invalid-color' }), 'rejected');
  const trace = observe(t);
  await submit(worker, snapshot(c.data));
  assert.deepEqual(messages.at(-1).indexed.edits[0].rows.added, [point('b', 13)]);
  assert.deepEqual(trace.patch().upsert, [point(7, 12), point('b', 13)]);
  await compare(openWasm, worker, c);
});

test('Worker resumes sparse transfer after a bulk edit and a source version override', async t => {
  const { worker, messages } = openWorker(t);
  let set = FeatureSet.from(Array.from({ length: 400 }, (_, id) => point(id, 60)));
  const input = version => ({ ...snapshot(set.data), sourceVersions: { points: version } });
  await submit(worker, input(1));
  for (let id = 0; id < 65; id++) set = set.update(point(id, 61));
  await submit(worker, input(2));
  assert.equal(messages.at(-1).indexed.kind, 'patch');
  assert.equal(messages.at(-1).indexed.edits[0].rows.added.length, 65);
  const trace = observe(t);
  set = set.update(point(7, 12));
  await submit(worker, input(2), 'unchanged');
  await submit(worker, input(3));
  assert.deepEqual(messages.at(-1).indexed.edits[0].rows.added, [point(7, 12)]);
  assert.deepEqual(trace.patch().upsert, [point(7, 12)]);
  await compare(openWasm, worker, set);
});

for (const [name, create] of [['Wasm', options => createWasm({ wasm, ...options })], ['Node', createNative]]) {
  test(name + ' large inline points match the general geometry path across edits', async t => {
    const open = () => create({ queryable: true, immutable: true, cache: { ttlMs: Infinity } });
    const indexed = open(), reference = open();
    t.after(() => { indexed.dispose(); reference.dispose(); });
    const a = FeatureSet.from(Array.from({ length: 1200 }, (_, i) => point(i, i === 7 ? 9 : 55 + (i % 90))));
    const b = a.update(point(7, 12)).remove(45).insert(point('new', 14));
    for (const value of [a, b, a]) {
      const data = plain(value);
      // A third ordinate forces the general parser and is ignored in 2D.
      data.features = data.features.map(f => ({ ...f, geometry: {
        type: 'Point', coordinates: [...f.geometry.coordinates, 5],
      } }));
      await submit(indexed, snapshot(value.data));
      await submit(reference, snapshot(data));
      const actual = await draw(indexed);
      const expected = await draw(reference);
      assert.deepEqual(actual, expected);
    }
  });

  test(name + ' composite keys keep a selection across edits and refetched data', async t => {
    const row = (line, code, lng) => {
      const { id, ...rest } = point('', lng);
      return { ...rest, properties: { line, code, lng } };
    };
    const key = ['line', 'code'];
    const open = options => create({ cache: { ttlMs: Infinity }, queryable: true, ...options });
    const session = open();
    t.after(() => session.dispose());
    const a = FeatureSet.from([row('1', '23', 9), row('12', '3', 14)], { key });
    const id = a.idOf({ line: 1, code: 23 });
    await submit(session, snapshot(a.data, { id }));
    const first = await compare(open, session, a, { id });
    // The ID of a hit selects the same feature.
    assert.equal(first.hits[0][0].id, id);
    const red = ({ pixels }) => {
      const pixel = (128 * 256 / 2 + 128) * 4;
      return pixels[pixel] === 255 && pixels[pixel + 2] === 0;
    };
    assert(!red(first));
    const b = a.update(row('1', '23', 12));
    const trace = observe(t);
    await submit(session, snapshot(b.data, { id }));
    assert.deepEqual(trace.patch().upsert.map(f => f.id), [id]);
    assert(red(await compare(open, session, b, { id })));
    // Refetched in another order, with other top-level IDs.
    const c = FeatureSet.from([{ ...row('12', '3', 14), id: 0 }, { ...row('1', '23', 12), id: 1 }], { key });
    await submit(session, snapshot(c.data, { id }));
    assert(red(await compare(open, session, c, { id })));
  });
}

test('Worker preserves composite selections when moving a separate pin and editing the large source', async t => {
  const { worker } = openWorker(t);
  const row = (code, lng) => ({ ...point(code, lng), properties: { line: '山手線', code } });
  const a = FeatureSet.from(Array.from({ length: 1200 }, (_, i) => row(i, i === 7 ? 9 : 55 + i % 90)),
    { key: ['line', 'code'] });
  const id = a.idOf({ line: '山手線', code: '7' });
  const b = a.update(id, row(7, 12));
  const input = (data, lng) => {
    const state = snapshot(data, { id });
    state.style.sources.edit = { type: 'geojson', data: point('pin', lng) };
    state.style.layers.push({ id: 'pin', source: 'edit', type: 'circle' });
    return state;
  };
  const trace = observe(t);
  for (const [set, lng] of [[a, 14], [a, 15], [b, 15], [a, 14]]) {
    trace.reset();
    await submit(worker, input(set.data, lng));
    const actual = await draw(worker);
    assert.equal(trace.reads(), 0);
    assert.equal(actual.hits[lng - 9][0].id, 'pin');
    assert.equal(actual.hits[set === a ? 0 : 3][0].id, id);
    const fresh = openWasm();
    try {
      await submit(fresh, input(plain(set), lng));
      assert.deepEqual(actual, await draw(fresh));
    } finally {
      fresh.dispose();
    }
  }
});

// The model owns ordinary GeoJSON, including its IDs. Never read a FeatureSet
// back to construct the expected style or reuse a previous reference renderer.
const firstSeed = Number(process.env.FUZZ_SEED ?? 1);
const steps = Number(process.env.FUZZ_STEPS ?? 16);
assert(Number.isSafeInteger(firstSeed) && Number.isSafeInteger(steps) && steps > 0);
for (let seed = firstSeed; seed < firstSeed + 8; ++seed) {
  test('Worker edits match fresh GeoJSON, seed ' + seed, async t => {
    const { worker } = openWorker(t);
    let state = seed >>> 0;
    const int = n => {
      state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
      return Math.floor(state / 2 ** 32 * n);
    };
    const scoped = !!(seed & 1);
    const composite = !!(seed & 2);
    const options = { key: composite ? ['line', 'code'] : 'code' };
    const lines = ['a","b', '山手線', '__proto__', '', 7, '07'];
    let serial = 0;
    function add() {
      const n = serial++;
      const code = [n, String(n), '0' + n, '駅"' + n][n % 4];
      const line = lines[int(lines.length)];
      const id = composite ? JSON.stringify([String(line), String(code)]) : code;
      return { ...point(id, n < 7 ? 9 + n : 60), properties: { line, code } };
    }
    let rows = Array.from({ length: [8, 192, 256, 390][(seed >>> 1) % 4] }, add);
    let set = FeatureSet.from(rows, options);
    const history = [];
    for (let step = 0; step < steps; ++step) {
      try {
        history.push({ rows, set });
        if (history.length > 5) history.shift();
        // Most intermediate values are never submitted. Occasionally start
        // again from a different branch or re-fetch in another order.
        if (int(5) === 0) ({ rows, set } = history[int(history.length)]);
        if (int(6) === 0) {
          rows = rows.toReversed();
          set = FeatureSet.from(rows.map((f, id) => ({ ...f, id })), options);
        }
        for (let i = 1 + int(6); i > 0; --i) {
          const at = int(rows.length);
          const op = rows.length ? int(6) : 0;
          if (op < 2) {
            const row = add();
            const pos = op ? at : rows.length;
            set = set.insert(row, rows[pos]?.id);
            rows = rows.toSpliced(pos, 0, row);
          } else if (op === 2) {
            set = set.remove(rows[at].id);
            rows = rows.toSpliced(at, 1);
          } else {
            const id = rows[at].id;
            const row = { ...rows[at], geometry: point(id, 9 + int(7)).geometry };
            set = op === 3 ? set.update(row) : set.update(id, { ...row, id: -1 });
            rows = rows.with(at, row);
          }
        }
        const id = rows[int(rows.length)]?.id ?? 'missing';
        const reject = step > 0 && step + 1 < steps && int(5) === 0;
        const input = snapshot(set.data, { scoped, id, color: reject ? 'invalid-color' : selected });
        const outcome = await worker.submit(input);
        if (reject) {
          assert.equal(outcome.status, 'rejected');
          continue;
        }
        assert(['applied', 'unchanged'].includes(outcome.status), JSON.stringify(outcome));
        const fresh = openWasm();
        try {
          await submit(fresh, snapshot({ type: 'FeatureCollection', features: rows }, { scoped, id }));
          const actual = await draw(worker, scoped);
          const expected = await draw(fresh, scoped);
          assert(actual.pixels.equals(expected.pixels), 'pixels differ');
          assert.deepEqual(actual.rendered, expected.rendered);
          assert.deepEqual(actual.hits, expected.hits);
          assert.deepEqual(actual.source, expected.source);
        } finally {
          fresh.dispose();
        }
      } catch (error) {
        throw new Error(`FUZZ_SEED=${seed} FUZZ_STEPS=${steps}, step ${step}`, { cause: error });
      }
    }
  });
}

test('large reordered overlays replace the style and resume sparse updates', async t => {
  const session = createWasm({ wasm, queryable: true, immutable: true, overlayErrorPolicy: 'retain-last-valid' });
  t.after(() => session.dispose());
  const rows = Array.from({ length: 1200 }, (_, i) => point(i, i === 7 ? 9 : 55 + (i % 90)));
  const a = FeatureSet.from(rows), b = FeatureSet.from(rows.toReversed());
  const trace = observe(t);
  for (const set of [a, b]) {
    trace.reset();
    await submit(session, snapshot(set.data, { scoped: true }));
    assert.equal(trace.writes(), 0, 'the edit parser materialized the whole source');
    await compare(openWasm, session, set, { scoped: true });
  }
  trace.reset();
  const c = b.update(point(7, 12));
  await submit(session, snapshot(c.data, { scoped: true }));
  assert.deepEqual(trace.patch().upsert, [point(7, 12)]);
  await compare(openWasm, session, c, { scoped: true });
});

// Set FEATURE_SET_ROWS=50000 to exercise full replacement near the Wasm memory limit.
test('Worker reloads an edited overlay with new upstream IDs in reverse order', async t => {
  const { worker, messages } = openWorker(t, createWasm({
    wasm, immutable: true, queryable: true, overlayErrorPolicy: 'retain-last-valid',
  }));
  const count = Number(process.env.FEATURE_SET_ROWS ?? 1200);
  const categories = ['cafe', 'library', 'park'];
  const center = [139.715, 35.661];
  function* rows(reverse) {
    for (let id = 0; id < count; ++id) {
      const i = reverse ? count - 1 - id : id;
      const category = categories[i % 3];
      const coordinates = i ? [139.45 + (i % 250) * 0.0024, 35.44 + Math.floor(i / 250) * 0.0024] : center;
      yield { type: 'Feature', id, properties: { category, code: Math.floor(i / 3), name: category + ' ' + i },
        geometry: { type: 'Point', coordinates } };
    }
  }
  const options = { key: ['category', 'code'] };
  const a = FeatureSet.from(rows(false), options);
  const id = a.idOf({ category: 'cafe', code: 0 });
  const b = a.update(id, { ...a.get(id), geometry: { type: 'Point', coordinates: [14, -10] } });
  for (const set of [a, b, a, b, FeatureSet.from(rows(true), options)]) {
    const input = snapshot(set.data, { scoped: true, id });
    input.view = { ...view, center, width: 800, height: 600, zoom: 15 };
    await submit(worker, input);
    const frame = await worker.render();
    assert(worker.present(frame, () => {}));
    const pixel = (300 * 800 + 400) * 4;
    assert.equal(frame.image.data[pixel], set === b ? 0 : 255);
  }
  assert.deepEqual(messages.map(({ indexed }) => indexed.kind === 'replace' ? 'all'
    : indexed.edits.flatMap(edit => edit.rows.added).length), ['all', 1, 1, 1, 'all']);
});
