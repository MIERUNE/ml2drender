// A worker must receive the declaration that was submitted, however its sources were sent. Random immutable
// edits go through bursts, rejections, draws in flight and submissions from a display commit. Without `immutable`,
// FeatureSets mix with ordinary sources, and each declaration changes in place right after it is submitted.
// Run: FUZZ_SEED=1 FUZZ_STEPS=400 node tests/source-transfer.ts
// Message timing also shapes a run, so the same seed can take a different path.
import assert from 'node:assert/strict';
import { FeatureSet, type MapSession } from '../src/index.ts';
import { createWorkerSession, serveWorkerSession } from '../src/browser-entry.ts';

type Json = any;
const firstSeed = Number(process.env.FUZZ_SEED ?? 1);
const steps = Number(process.env.FUZZ_STEPS ?? 400);
const plain = (value: Json) => JSON.parse(JSON.stringify(value));
const sleep = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));

/** Returns how many rows the worker received and how many of them it already had. */
async function check(seed: number, immutable = true): Promise<[rows: number, kept: number]> {
  let state = seed;
  const int = (n: number) => {
    state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
    return Math.floor(state / 2 ** 32 * n);
  };
  const pick = <T>(...values: T[]) => values[int(values.length)]!;

  let nextId = 0;
  // Some IDs repeat, and some rows are used more than once.
  const row = (): Json => ({
    type: 'Feature', id: int(5) ? nextId++ : int(4), properties: { v: int(100), list: [int(9)] },
    geometry: { type: 'Point', coordinates: [int(9), int(9)] },
  });
  const repeated = [row(), row()];
  const editRows = (rows: Json[]) => {
    const out = rows.slice();
    for (let n = 1 + int(4); n > 0; n--) {
      const at = int(out.length + 1);
      pick<() => void>(
        () => out.push(row()),
        () => out.splice(at, 1),
        () => out.splice(at, 0, row()),
        () => { if (at < out.length) out[at] = row(); },
        () => out.reverse(),
        () => out.splice(at, 0, out[int(out.length)] ?? row()),
        () => out.splice(at, int(12)),
        () => out.splice(at, 0, pick(...repeated)),
      )();
    }
    return out;
  };
  const collection = (features: Json[]) => ({ type: 'geojson', data: { type: 'FeatureCollection', features } });
  const sets = new WeakMap<object, FeatureSet>();
  const show = (set: FeatureSet): Json => {
    sets.set(set.data, set);
    return { type: 'geojson', data: set.data };
  };
  const editSet = (set: FeatureSet): FeatureSet => {
    for (let n = int(4); n > 0; n--) {
      const ids = Array.from(set.features(), feature => feature.id);
      const id = ids[int(ids.length)];
      if (ids.length > 1 && !int(4)) {
        const other = ids.find(k => k !== id)!;
        set = set.patch({ upsert: [{ ...row(), id }, { ...row(), id: nextId++ }], remove: [other] });
      } else if (id === undefined || !int(3)) set = set.insert({ ...row(), id: nextId++ }, int(2) ? id : undefined);
      else set = int(2) ? set.remove(id) : set.update(id, { ...row(), id });
    }
    return set;
  };
  const editSource = (old?: Json): Json => {
    const set = old?.data && typeof old.data === 'object' ? sets.get(old.data) : undefined;
    if (set && int(9)) return int(4) ? { ...old, data: show(editSet(set)).data } : { ...old, cluster: !!int(2) };
    if (!immutable && !int(2)) return show(FeatureSet.from(Array.from({ length: int(600) }, () => ({ ...row(), id: nextId++ }))));
    if (!old?.data?.features || !int(9)) {
      if (int(8)) return collection(Array.from({ length: int(40) }, row));
      return pick<Json>({ type: 'vector', tiles: [`t${int(3)}`] }, { type: 'geojson', data: `u${int(3)}` }, { type: 'geojson', data: row() });
    }
    switch (int(8)) {
      case 0: return { ...old, cluster: !!int(2) };
      case 1: return { ...old, data: { ...old.data, extra: int(5) } };
      case 2: return old;
      default: return { ...old, data: { ...old.data, features: editRows(old.data.features) } };
    }
  };
  const editSources = (old: Json = {}) => {
    const out: Json = {};
    for (const id of Object.keys(old)) if (int(12)) out[id] = int(2) ? old[id] : editSource(old[id]);
    if (!int(4) || !Object.keys(out).length) out[pick('a', 'b', 'c', '1')] = editSource();
    // The session rejects such a source. It must still arrive as it is.
    if (!int(15)) out.bad = pick<Json>(null, 3, [1]);
    return out;
  };
  const editStyle = (old?: Json): Json => old && !int(4) ? old : {
    version: 8, sources: old && !int(3) ? old.sources : editSources(old?.sources), layers: [{ id: `l${int(3)}` }],
  };

  const received: Json[] = [];
  const known = new Map<string, Set<Json>>();
  let rows = 0, kept = 0, revision = 0, sequence = 0;
  const session = {
    presented: { getSnapshot: () => undefined, subscribe: () => () => {} },
    subscribe: () => () => {},
    dispose() {},
    presentFrame: () => true,
    submitView: async () => ({ status: 'applied', revision: ++revision }),
    async submit(next: Json) {
      received.push(next);
      for (const [id, source] of Object.entries<Json>(next.style.sources)) {
        const features: Json[] | undefined = source?.data?.features;
        if (!features) continue;
        const before = known.get(id);
        if (before) {
          rows += features.length;
          kept += features.filter(feature => before.has(feature)).length;
        }
        known.set(id, new Set(features));
      }
      const delay = int(3);
      if (delay) await sleep(delay - 1);
      return int(5) ? { status: 'applied', revision: ++revision } : { status: 'rejected', diagnostics: [] };
    },
    async render() {
      await sleep(int(4));
      return {
        revision, sequence: ++sequence, view: {}, width: 1, height: 1, isLoading: false, needsRedraw: false, attributions: [],
        image: { data: new Uint8ClampedArray(4), width: 1, height: 1, isFading: false },
      };
    },
  };
  const { port1, port2 } = new MessageChannel();
  const stop = serveWorkerSession(port2, session as unknown as MapSession);
  const worker = createWorkerSession(port1, { immutable });

  const submitted: Json[] = [];
  let running: Promise<unknown>[] = [];
  let current: Json;
  const submit = () => {
    let overlays = (current?.overlays ?? []).filter(() => int(6))
      .map((overlay: Json) => int(2) ? overlay : { ...overlay, style: editStyle(overlay.style) });
    const scope = `s${int(3)}`;
    // Two overlays with the same scope are invalid, but must not mix up later sources.
    if (!int(3) && (!int(20) || !overlays.some((overlay: Json) => overlay.scope === scope))) {
      overlays.push({ scope, style: editStyle() });
    }
    if (!int(6)) overlays.reverse();
    if (!int(8)) overlays = undefined;
    else if (!int(3)) overlays = current?.overlays;
    const step = submitted.length;
    current = {
      style: editStyle(current?.style), overlays, globalState: { step },
      ...(!int(5) && { sourceVersions: { a: step } }),
      view: { center: [0, 0], zoom: step % 20, width: 9, height: 9 },
    };
    submitted.push(plain(current));
    running.push(worker.submit(current));
    if (immutable) return;
    // Not part of what was submitted. The next declaration starts from it.
    for (const source of Object.values<Json>(current.style.sources)) {
      if (!source || Array.isArray(source) || typeof source !== 'object' || int(3)) continue;
      const { data, ...rest } = editSource(source);
      for (const key of Object.keys(source)) delete source[key];
      Object.assign(source, rest, data !== undefined && { data });
    }
  };
  for (let i = 0; i < steps; i++) {
    const action = int(10);
    if (action < 6) submit();
    else if (action === 6) for (let n = int(4); n > 0; n--) submit();
    else if (action === 7) {
      const drawn = worker.render(i);
      submit();
      submit();
      running.push(drawn.then(frame => { if (frame) worker.presentFrame(frame, () => { if (!int(2)) submit(); }); }));
    } else if (action === 8) running.push(worker.submitView({ center: [1, 1], zoom: 1, width: 9, height: 9 }));
    else await Promise.all(running.splice(0));
    if (!int(3)) await sleep(0);
  }
  while (running.length) await Promise.all(running.splice(0));
  worker.dispose();
  stop();
  port1.close();
  port2.close();

  assert.equal(received.length, submitted.length, `seed ${seed}: a submission is missing`);
  for (const [i, snapshot] of received.entries()) {
    assert.deepEqual(plain(snapshot), submitted[i], `seed ${seed}: submission ${i} differs`);
  }
  return [rows, kept];
}

/** Submit declarations while a draw is in flight, after one that has settled. Returns what the worker received. */
async function duringDraw(first: Json, held: Json[]): Promise<Json[]> {
  const received: Json[] = [];
  const session = {
    presented: { getSnapshot: () => undefined, subscribe: () => () => {} },
    subscribe: () => () => {},
    dispose() {},
    submit: async (next: Json) => ({ status: 'applied', revision: received.push(next) }),
    render: async () => undefined,
  };
  const { port1, port2 } = new MessageChannel();
  const stop = serveWorkerSession(port2, session as unknown as MapSession);
  const worker = createWorkerSession(port1, { immutable: true });
  await worker.submit(first);
  const drawn = worker.render(0);
  const outcomes = held.map(next => worker.submit(next));
  await Promise.all([drawn, ...outcomes]);
  worker.dispose();
  stop();
  port1.close();
  port2.close();
  return received.slice(1);
}

{
  const point = (id: number) => ({ type: 'Feature', id, properties: {}, geometry: { type: 'Point', coordinates: [id, 0] } });
  const style = (...features: Json[]) => ({
    version: 8, layers: [], sources: { p: { type: 'geojson', data: { type: 'FeatureCollection', features } } },
  });
  const at = (x: number) => ({ center: [x, 0], zoom: 0, width: 9, height: 9 });
  const [a, b, c] = [point(1), point(2), point(3)];
  const one = style(a, b), two = style(a, c), three = style(a, b, c);
  // Held submissions that differ only in a source must all arrive. Those that differ only in the camera need one message.
  const held = [{ style: two, view: at(1) }, { style: two, view: at(2) }, { style: three, view: at(2) }];
  assert.deepEqual(plain(await duringDraw({ style: one, view: at(0) }, held)), plain(held.slice(1)));
  // Two overlays with one scope are invalid, but each keeps its own source.
  const twice = (...styles: Json[]) => ({ style: one, view: at(0), overlays: styles.map(s => ({ scope: 's', style: s })) });
  const repeats = [twice(two, three), twice(three, two), twice(two)];
  assert.deepEqual(plain(await duringDraw(twice(one), repeats)), plain(repeats));
}

// More than one chunk, including a partial last chunk. The host must keep the
// order of overlapping declarations, even when a clone fails halfway through.
{
  const { port1, port2 } = new MessageChannel();
  const received: Json[] = [];
  const calls: string[] = [];
  const session = {
    subscribe: () => () => {},
    dispose() {},
    async submit(next: Json) {
      calls.push('submit');
      return { status: 'applied', revision: received.push(next) };
    },
    async submitView(view: Json) {
      calls.push('view ' + view.zoom);
      return { status: 'applied', revision: received.length + 1 };
    },
    async render() { calls.push('render'); },
  };
  const stop = serveWorkerSession(port2, session as unknown as MapSession);
  const worker = createWorkerSession(port1, { immutable: true });
  const rows = Array.from({ length: 16385 }, (_, id) => ({ id }));
  let reachedEnd = false;
  rows[16384] = { get id() { reachedEnd = true; return 16384; } };
  const style = (features: Json[]) => ({
    version: 8, layers: [], sources: { p: { type: 'geojson', data: { type: 'FeatureCollection', features } } },
  });
  const snapshot = (features: Json[]): Json => ({
    style: style(features), view: { center: [0, 0], zoom: 1, width: 16, height: 16 },
  });
  const features = (i: number) => received[i].style.sources.p.data.features;
  try {
    const first: Json = snapshot(rows);
    first.overlays = [{ scope: 'other', style: style(rows.slice().reverse()) }];
    const a = worker.submit(first);
    assert.equal(reachedEnd, false, 'the first post must yield before cloning the last row');
    first.view.zoom = 99;
    const moved = rows.slice();
    moved[1] = { id: -1 };
    const b = worker.submit(snapshot(moved));
    const view = { center: [0, 0] as [number, number], zoom: 3, width: 16, height: 16 };
    const c = worker.submitView(view);
    view.zoom = 100;
    const d = worker.render(0);
    await Promise.all([a, b, c, d]);
    assert.ok(reachedEnd);
    assert.deepEqual(calls, ['submit', 'submit', 'view 3', 'render']);
    assert.equal(received[0].view.zoom, 1);
    assert.deepEqual(features(0), rows);
    assert.deepEqual(received[0].overlays[0].style.sources.p.data.features, first.overlays[0].style.sources.p.data.features);
    assert.deepEqual(features(1), moved);
    assert.equal(features(0).at(-1), features(1).at(-1));

    const replacement: Json[] = rows.map(({ id }) => ({ id: id + 10 }));
    const broken = replacement.slice();
    broken[15000] = { id: () => 0 };
    const failed = worker.submit(snapshot(broken));
    const recovery = worker.submit(snapshot(moved));
    await assert.rejects(failed, { name: 'DataCloneError' });
    await recovery;
    assert.equal(received.length, 3);
    assert.deepEqual(features(2), moved);
    assert.equal(features(2)[0], features(1)[0]);
    replacement[2000] = new Proxy(replacement[2000], {});
    await worker.submit(snapshot(replacement));
    assert.deepEqual(features(3), plain(replacement));

    const interrupted = worker.submit(snapshot(rows));
    worker.dispose();
    assert.equal((await interrupted).status, 'disposed');
    await new Promise<void>(resolve => {
      port2.addEventListener('message', event => { if (event.data === 'done') resolve(); });
      port1.postMessage('done');
    });
    assert.equal(received.length, 4);
  } finally {
    worker.dispose();
    stop();
    port1.close();
    port2.close();
  }
}

const seeds = Array.from({ length: 8 }, (_, i) => firstSeed + i);
const [totals] = await Promise.all([
  Promise.all(seeds.map(seed => check(seed))),
  Promise.all(seeds.map(seed => check(seed, false))),
]);
const [rows, kept] = totals.reduce(([a, b], [c, d]) => [a + c, b + d]);
// Unchanged rows stay the same objects, which spares the session a comparison of their values.
assert.ok(kept > rows * 0.8, `only ${kept} of ${rows} rows were reused`);
console.log(`ok: source-transfer (seeds ${seeds[0]}-${seeds.at(-1)}, ${kept} of ${rows} rows reused)`);
