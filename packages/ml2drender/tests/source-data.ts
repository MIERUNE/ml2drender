import assert from 'node:assert/strict';
import type { InitOptions, MapSession, MapSnapshot, SnapshotOptions, StyleSpecification } from '../src/index.ts';
import { serializeStylePatch, StyleSnapshot } from '../src/api.ts';
import { capture, planEdits } from '../src/snapshot.ts';
import { randomInt } from './fuzz-random.ts';

const view = { center: [0, 0] as [number, number], width: 128, height: 128, zoom: 0 };
const point = (id: number, x: number) => ({
  type: 'Feature' as const, properties: { key: id }, geometry: { type: 'Point' as const, coordinates: [x, 0] },
});

const collection = (...features: ReturnType<typeof point>[]) => ({ type: 'FeatureCollection' as const, features });

function dots(data: ReturnType<typeof point> | ReturnType<typeof collection>, color: string): StyleSpecification {
  return {
    version: 8, sources: { s: { type: 'geojson', data, promoteId: 'key' } },
    layers: [{ id: 'dots', type: 'circle', source: 's', paint: {
      'circle-radius': 6, 'circle-color': ['case', ['boolean', ['feature-state', 'selected'], false], 'blue', color],
    } }],
  };
}

// A diff must turn the old rows into the new ones the way the core applies it. Rows that reorder,
// repeat an ID or land among survivors need the complete collection instead.
function checkRowDiffs(immutable?: WeakMap<object, unknown>) {
  type Row = { type: 'Feature'; id: number; properties: { v: number }; geometry: { type: 'Point'; coordinates: number[] } };
  const row = (id: number, v = 0): Row => ({ type: 'Feature', id, properties: { v }, geometry: { type: 'Point', coordinates: [id, 0] } });
  const own = (features: Row[], base?: StyleSpecification) => capture({
    version: 8, sources: { s: { type: 'geojson', data: { type: 'FeatureCollection', features } } }, layers: [],
  }, base, immutable) as StyleSpecification;
  const random = randomInt(626);
  let rows = Array.from({ length: 90 }, (_, id) => row(id)), before = own(rows), fresh = 1000;
  let sent = 0, whole = 0;
  for (let step = 0; step < 600; step++) {
    const old = rows;
    rows = rows.slice();
    for (let n = random(4); n >= 0; n--) {
      const at = random(rows.length), kind = random(24);
      if (kind < 8) rows.push(row(fresh++));
      else if (kind < 15 && rows.length > 70) rows.splice(at, 1);
      else if (kind < 20) rows[at] = row(rows[at].id, random(9));
      else if (kind === 20) rows.splice(at, 0, row(fresh++));
      else if (kind === 21) rows.push(...rows.splice(at, 1));
      else if (kind === 22) rows[at] = structuredClone(rows[at]);
      else rows.splice(at, 0, row(rows[random(rows.length)].id));
    }
    const next = own(rows, before);
    assert.deepEqual(JSON.parse(JSON.stringify(next.sources.s)).data.features, rows);
    const edits = planEdits(before, next)!;
    const oldIds = new Map(old.map((r, i) => [r.id, i])), ids = new Set(rows.map(r => r.id));
    const order = rows.map(r => oldIds.get(r.id) ?? old.length);
    const patchable = ids.size === rows.length && oldIds.size === old.length && order.every((n, i) => !i || n >= order[i - 1]);
    if (edits.length) {
      const { diff } = edits[0] as { diff?: { upsert: Row[]; remove: string[] } };
      assert.equal(!!diff, patchable);
      if (diff) {
        const upsert = new Map(diff.upsert.map(r => [r.id, r]));
        const kept = old.filter(r => !diff.remove.includes(String(r.id)));
        const known = new Set(kept.map(r => r.id));
        const result = [...kept.map(r => upsert.get(r.id) ?? r), ...diff.upsert.filter(r => !known.has(r.id))];
        assert.deepEqual(JSON.parse(JSON.stringify(result)), rows);
        assert.equal(diff.remove.length, old.filter(r => !ids.has(r.id)).length);
        // Unchanged rows stay out of the patch.
        const values = new Map(old.map(r => [r.id, r.properties.v]));
        assert(diff.upsert.every(r => values.get(r.id) !== r.properties.v));
        sent++;
      } else whole++;
    } else assert.deepEqual(rows, old);
    before = next;
    if (ids.size !== rows.length) before = own(rows = rows.filter((r, i) => rows.findIndex(q => q.id === r.id) === i), before);
  }
  assert(sent > 100 && whole > 100, `${sent} patches, ${whole} complete collections`);
  const diffOf = (features: Row[]) => (planEdits(before, own(features, before))![0] as { diff?: unknown }).diff;
  assert(diffOf([...rows, row(fresh), row(fresh + 1)]));
  assert.equal(diffOf([...rows, row(fresh), row(fresh)]), undefined);
  // A row that moves while others are added keeps its captured object.
  const captured = (style: StyleSpecification) => (style.sources.s as unknown as { data: { features: Row[] } }).data.features;
  const moved = captured(own([...rows.slice(1), rows[0], row(fresh)], before));
  assert.equal(moved[rows.length - 1], captured(before)[0]);
  // Dense changes send everything.
  assert.equal(diffOf(rows.slice(-20)), undefined);
}

function checkReplay() {
  const style = dots(point(1, 0), 'red');
  const original = capture(style) as StyleSpecification;
  const snapshot = new StyleSnapshot(original);
  let before = original;
  for (let i = 2; i < 102; i++) {
    const next = capture(dots(point(i, 0), 'red'), before) as StyleSpecification;
    const edits = planEdits(before, next)!;
    const json = serializeStylePatch(edits, snapshot.revision);
    assert.deepEqual(JSON.parse(json).edits, [{ type: 'update-source-data', id: 's', data: point(i, 0) }]);
    snapshot.record(json, edits);
    before = next;
  }
  const replay = JSON.parse(snapshot.replay!);
  assert.equal(replay.revision, 100);
  assert.equal(replay.baseRevision, 0);
  assert.equal(replay.edits.length, 1);
  assert.deepEqual(replay.edits[0].data, point(101, 0));
  for (const diff of [{ promoteId: 'other' }, { lineMetrics: true }, { cluster: true },
    { filter: ['==', ['id'], 1] }, { data: 'test://remote' }]) {
    const changed = dots(point(2, 0), 'red');
    Object.assign(changed.sources.s, diff);
    assert.equal(planEdits(original, capture(changed, original) as StyleSpecification), null);
  }
}

function checkFeatureDiff() {
  const data = collection(...Array.from({ length: 10000 }, (_, i) => point(i, 0)));
  const style = dots(data, 'red');
  const before = capture(style) as StyleSpecification;
  data.features[7].geometry.coordinates[0] = 20;
  const next = capture(style, before) as StyleSpecification;
  const edits = planEdits(before, next)!;
  const patch = serializeStylePatch(edits, 0);
  assert.deepEqual(JSON.parse(patch).edits, [{ type: 'update-geojson', id: 's', upsert: [point(7, 20)], remove: [] }]);
  const log = new StyleSnapshot(before);
  log.record(patch, edits);
  data.features.shift();
  data.features.push(point(10000, 10));
  const more = planEdits(next, capture(style, next) as StyleSpecification)!;
  const json = serializeStylePatch(more, 1);
  assert.deepEqual(JSON.parse(json).edits, [{ type: 'update-geojson', id: 's', upsert: [point(10000, 10)], remove: ['0'] }]);
  log.record(json, more);
  assert.deepEqual(JSON.parse(log.replay!).edits, [{ type: 'update-source-data', id: 's', data }]);

  const wire = (a: unknown[], b: unknown[], options: object = {}) => {
    const doc = (features: unknown[]) => ({ version: 8, layers: [], sources: {
      s: { type: 'geojson', data: { type: 'FeatureCollection', features }, ...options },
    } });
    const prev = capture(doc(a)) as StyleSpecification;
    const curr = capture(doc(b), prev) as StyleSpecification;
    return JSON.parse(serializeStylePatch(planEdits(prev, curr)!, 0)).edits[0].type;
  };
  const feature = (id: string | number, x = 0) => ({ ...point(0, x), id });
  const old = [feature(1), feature('2')];
  const changed = [feature(1, 1), feature('2')];
  assert.equal(wire(old, changed), 'update-geojson');
  // The first same-slot edit must validate IDs on untouched rows too.
  for (const untouched of [[feature(7), feature('7')], [feature(2 ** 53)], [point(8, 0)]]) {
    assert.equal(wire([old[0], ...untouched], [changed[0], ...untouched]), 'update-source-data');
  }
  const distinct = [feature('07'), feature('+7'), feature(7), feature('-0'), feature(0)];
  assert.equal(wire([old[0], ...distinct], [changed[0], ...distinct]), 'update-geojson');
  const promoted = (id: number, key: number | string, x = 0) => ({ ...feature(id, x), properties: { key } });
  const duplicates = [promoted(2, '7'), promoted(3, 7)];
  assert.equal(wire([promoted(1, 1), ...duplicates], [promoted(1, 1, 1), ...duplicates],
    { promoteId: 'key' }), 'update-source-data');
  const dense = Array.from({ length: 100 }, (_, i) => feature(i));
  const bulk = (count: number) => dense.map((f, i) => i < count ? feature(i, 1) : f);
  assert.equal(wire(dense, bulk(25)), 'update-geojson');
  assert.equal(wire(dense, bulk(26)), 'update-source-data');
  assert.equal(wire(dense, bulk(100)), 'update-source-data');
  assert.equal(wire(dense, []), 'update-source-data');
  for (const options of [{ cluster: true }, { filter: ['has', 'key'] }, { generateId: true }]) {
    assert.equal(wire(old, changed, options), 'update-source-data');
  }
  for (const invalid of [[feature('1'), feature(1)], [feature(1.5)], [feature(2 ** 53)], [point(1, 0)]]) {
    assert.equal(wire(old, invalid), 'update-source-data');
    assert.equal(wire(invalid, old), 'update-source-data');
  }
  assert.equal(wire(old, [...old].reverse()), 'update-source-data');
  assert.equal(wire(old, [old[0], feature(3), old[1]]), 'update-source-data');
}

async function checkCollection(session: MapSession) {
  const data = collection(point(1, -22.5), point(2, 0));
  const input = { style: dots(data, 'red'), view };
  const check = async (ids: number[]) => {
    const result = await session.submit(input);
    assert.equal(result.status, 'applied', JSON.stringify(result));
    const frame = await session.render();
    assert.ok(frame && session.present(frame, () => {}));
    const hits = session.presented.getSnapshot()!.queryRenderedFeatures([64, 64]).features;
    assert.deepEqual(hits.map(hit => hit.id), ids);
  };
  try {
    // The replay log must merge subsequent deltas into the source addition.
    assert.equal((await session.submit({ style: { version: 8, sources: {}, layers: [] }, view })).status, 'applied');
    await check([2]);
    data.features[0].geometry.coordinates[0] = 0;
    await check([2, 1]);
    data.features.reverse();
    await check([1, 2]);
    data.features.splice(0, 1);
    data.features.push(point(3, 0));
    await check([3, 1]);
    data.features[1].geometry.coordinates = [0];
    assert.equal((await session.submit(input)).status, 'rejected');
    data.features[1].geometry.coordinates = [22.5, 0];
    await check([1]);
  } finally {
    session.dispose();
  }
}

export async function checkSourceData(create: (options?: InitOptions & SnapshotOptions) => MapSession) {
  checkReplay();
  checkRowDiffs();
  checkRowDiffs(new WeakMap());
  checkFeatureDiff();
  for (const ttlMs of [Infinity, 0]) {
    await checkCollection(create({ queryable: true, cache: { ttlMs } }));
    const session = create({ queryable: true, cache: { ttlMs } });
    const base = dots(point(19, 0), 'red');
    const data = point(7, -22.5);
    const style = dots(data, 'green');
    const input = (overlay = style, beforeId?: string): MapSnapshot => ({
      view, style: base, overlays: [{ scope: 'tool', style: overlay, beforeId,
        featureState: [{ source: 's', id: 7, state: { selected: true } }] }],
    });
    const ids = (x: number) => session.presented.getSnapshot()!.queryRenderedFeatures([x, 64])
      .features.map(f => [f.scope, f.id]);
    const draw = async (snapshot: MapSnapshot) => {
      const result = await session.submit(snapshot);
      assert.equal(result.status, 'applied', JSON.stringify(result));
      const frame = await session.render();
      assert.ok(frame);
      const fresh = create({ queryable: true });
      try {
        assert.equal((await fresh.submit(snapshot)).status, 'applied');
        assert.deepEqual(frame.image.data, (await fresh.render())!.image.data);
      } finally {
        fresh.dispose();
      }
      return frame;
    };
    const pixel = (bytes: Uint8ClampedArray, x: number) => [...bytes.subarray((64 * 128 + x) * 4, (64 * 128 + x + 1) * 4)];
    try {
      const a = await draw(input());
      assert.ok(session.present(a, () => {}));
      assert.deepEqual(ids(32), [['tool', 7]]);
      data.geometry.coordinates[0] = 22.5;
      const b = await draw(input());
      assert.deepEqual(pixel(b.image.data, 96), [0, 0, 255, 255]);
      assert.deepEqual(ids(32), [['tool', 7]]);
      assert.deepEqual(ids(96), []);
      assert.ok(session.present(b, () => {}));
      assert.deepEqual(ids(32), []);
      assert.deepEqual(ids(96), [['tool', 7]]);
      assert.deepEqual(ids(64), [[undefined, 19]]);

      // Neither bad geometry nor bad paint may commit the other operations.
      const broken = dots(point(8, 0), 'green');
      Object.assign(broken.sources.s, { data: { type: 'Point', coordinates: [12] } });
      for (const bad of [broken, dots(point(8, 0), 'not-a-color')]) {
        assert.equal((await session.submit(input(bad, 'dots'))).status, 'rejected');
        assert.equal((await session.submit(input())).status, 'unchanged');
        assert.deepEqual((await session.render())!.image.data, b.image.data);
      }
      const next = dots(point(8, 0), '#00ff00');
      const c = await draw(input(next, 'dots'));
      assert.ok(session.present(c, () => {}));
      assert.deepEqual(ids(64), [[undefined, 19], ['tool', 8]]);
      const d = await draw(input(next));
      assert.deepEqual(pixel(d.image.data, 64), [0, 255, 0, 255]);
      assert.ok(session.present(d, () => {}));
      assert.deepEqual(ids(64), [['tool', 8], [undefined, 19]]);
    } finally {
      session.dispose();
    }
  }
  // Verify in-place featureDiff fast path, fallback on reorder/ID-swap/duplicates,
  // and single-read lazy object capture (including undefined fields and dropped keys).
  {
    const wm = new WeakMap<object, unknown>();
    const f1 = { type: 'Feature' as const, id: 1, properties: { k: 'a' }, geometry: { type: 'Point' as const, coordinates: [0, 0] } };
    const f2 = { type: 'Feature' as const, id: 2, properties: { k: 'b' }, geometry: { type: 'Point' as const, coordinates: [1, 0] } };
    const f3 = { type: 'Feature' as const, id: 3, properties: { k: 'c' }, geometry: { type: 'Point' as const, coordinates: [2, 0] } };
    const mk = (features: unknown[], promoteId?: string) => ({
      version: 8 as const,
      sources: { s: { type: 'geojson' as const, data: { type: 'FeatureCollection' as const, features }, ...(promoteId ? { promoteId } : {}) } },
      layers: [{ id: 'd', type: 'circle' as const, source: 's' }],
    });
    const s0 = capture(mk([f1, f2, f3]), undefined, wm) as StyleSpecification;
    // Edit 1 validates IDs on s0 & s1; Edit 2 hits the fast path on s1 -> s2.
    const f2b = { type: 'Feature' as const, id: 2, properties: { k: 'b' }, geometry: { type: 'Point' as const, coordinates: [5, 0] } };
    const f2c = { type: 'Feature' as const, id: 2, properties: { k: 'b' }, geometry: { type: 'Point' as const, coordinates: [9, 0] } };
    const s1 = capture(mk([f1, f2b, f3]), s0, wm) as StyleSpecification;
    const e1 = planEdits(s0, s1)!;
    assert.equal(e1.length, 1);
    assert.equal((e1[0] as { diff?: { upsert: unknown[]; remove: string[] } }).diff?.upsert.length, 1);
    const s2 = capture(mk([f1, f2c, f3]), s1, wm) as StyleSpecification;
    const e2 = planEdits(s1, s2)!;
    assert.equal(e2.length, 1);
    assert.deepEqual((e2[0] as { diff?: { upsert: { id: number }[]; remove: string[] } }).diff?.remove, []);
    assert.equal((e2[0] as { diff?: { upsert: { id: number }[]; remove: string[] } }).diff?.upsert[0]?.id, 2);

    // Same-length ID swap / reorder must reject incremental diff (diff === undefined).
    const swapped = capture(mk([f3, f2c, f1]), s2, wm) as StyleSpecification;
    assert.equal((planEdits(s2, swapped)![0] as { diff?: unknown }).diff, undefined);
    // Same-length duplicate ID must also reject incremental diff.
    const dup = capture(mk([f1, { ...f2c, id: 1 }, f3]), s2, wm) as StyleSpecification;
    assert.equal((planEdits(s2, dup)![0] as { diff?: unknown }).diff, undefined);
    // Same-length missing ID must reject incremental diff.
    const missing = capture(mk([f1, { type: 'Feature', properties: {}, geometry: f2c.geometry }, f3]), s2, wm) as StyleSpecification;
    assert.equal((planEdits(s2, missing)![0] as { diff?: unknown }).diff, undefined);

    // Lazy object capture must read each property at most once, even when a later key differs
    // or an earlier key is undefined / dropped.
    const base = capture({ a: 1, b: 2, c: 3 }) as Record<string, unknown>;
    assert.equal(capture({ a: 1, b: 2, c: 3 }, base), base);
    const dropped = capture({ a: 1, c: 3 }, base) as Record<string, unknown>;
    assert.deepEqual({ ...dropped }, { a: 1, c: 3 });
    const withUndef = capture({ a: 1, b: undefined, c: 3 }, base) as Record<string, unknown>;
    assert.deepEqual({ ...withUndef }, { a: 1, c: 3 });
    const reads: Record<string, number> = {};
    const proxied = new Proxy({ a: 1, b: undefined as unknown, c: 99 }, {
      get(target, prop: string) {
        reads[prop] = (reads[prop] ?? 0) + 1;
        return (target as Record<string, unknown>)[prop];
      },
    });
    const capturedProxy = capture(proxied, base) as Record<string, unknown>;
    assert.deepEqual({ ...capturedProxy }, { a: 1, c: 99 });
    assert.deepEqual(reads, { a: 1, b: 1, c: 1 });

    // Large immutable array fast path (>= 64 elements): in-place replace, append/remove,
    // sparse/undefined normalization, and WeakMap isolation across sessions.
    const bigWm = new WeakMap<object, unknown>();
    const bigRaw = Array.from({ length: 80 }, (_, i) => ({
      type: 'Feature' as const,
      id: i + 1,
      properties: { n: i },
      geometry: { type: 'Point' as const, coordinates: [i * 0.01, 0] },
    }));
    const big0 = capture(mk(bigRaw), undefined, bigWm) as StyleSpecification;
    const bigFeats0 = (big0.sources.s as { data: { features: unknown[] } }).data.features;
    // The array tracks unchanged rows without retaining a mapping per point.
    assert.equal(bigWm.get(bigRaw), bigFeats0);
    assert.equal(bigWm.has(bigRaw[0]), false);
    assert.equal(bigWm.has(bigRaw[0].geometry), false);
    const bigReplaced = bigRaw.slice();
    bigReplaced[40] = {
      type: 'Feature' as const,
      id: 41,
      properties: { n: 999 },
      geometry: { type: 'Point' as const, coordinates: [1, 1] },
    };
    const big1 = capture(mk(bigReplaced), big0, bigWm) as StyleSpecification;
    const bigFeats1 = (big1.sources.s as { data: { features: { properties: { n: number } }[] } }).data.features;
    assert.equal(bigFeats1[0], bigFeats0[0]);
    assert.equal(bigFeats1[79], bigFeats0[79]);
    assert.equal(bigFeats1[40].properties.n, 999);
    // Append preserves prefix element identities.
    const bigAppended = [...bigReplaced, {
      type: 'Feature' as const,
      id: 81,
      properties: { n: 80 },
      geometry: { type: 'Point' as const, coordinates: [2, 2] },
    }];
    const big2 = capture(mk(bigAppended), big1, bigWm) as StyleSpecification;
    const bigFeats2 = (big2.sources.s as { data: { features: unknown[] } }).data.features;
    assert.equal(bigFeats2.length, 81);
    assert.equal(bigFeats2[0], bigFeats1[0]);
    assert.equal(bigFeats2[40], bigFeats1[40]);
    // A shallow edit should reuse an untouched row and the changed row's long line.
    let lineReads = 0;
    const line = {
      type: 'LineString',
      get coordinates() { lineReads++; return Array.from({ length: 128 }, (_, i) => [i, 0]); },
    };
    const rows = [{ ...bigRaw[0], geometry: line }, ...bigRaw.slice(1)];
    const first = capture({ features: rows }, undefined, bigWm) as { features: typeof rows };
    const edit = rows.slice();
    edit[0] = { ...rows[0], properties: { n: 42 } };
    edit[1] = { ...rows[1], properties: { n: 43 } };
    const second = capture({ features: edit }, first, bigWm) as typeof first;
    assert.equal(lineReads, 1);
    assert.equal(second.features[0].geometry, first.features[0].geometry);
    assert.equal(second.features[0].properties.n, 42);
    assert.equal(second.features[1].geometry, first.features[1].geometry);
    assert.equal(second.features[1].properties.n, 43);
    assert.equal(second.features[2], first.features[2]);
    const holes = new Array(80);
    holes[1] = { optional: undefined, values: [undefined, , 1] };
    assert.deepEqual(capture({ features: holes }, undefined, bigWm), capture({ features: holes }));
    assert.throws(() => capture({ features: [...rows, { n: NaN }] }, undefined, bigWm), /finite/);
    assert.throws(() => capture({ features: [...rows, { n: 1n }] }, undefined, bigWm), /JSON data/);

    // Sparse / undefined elements normalize to null consistently.
    const sparseA: unknown[] = new Array(70);
    sparseA[0] = { a: 1 };
    const sparseB: unknown[] = Array.from({ length: 70 }, (_, i) => (i === 0 ? sparseA[0] : null));
    const capSparseA = capture(sparseA, undefined, bigWm) as unknown[];
    const capSparseB = capture(sparseB, capSparseA, bigWm) as unknown[];
    assert.equal(capSparseB, capSparseA);
    // Mutable mode (no WeakMap) must still detect in-place mutation of an earlier raw element.
    const mutRaw = Array.from({ length: 70 }, (_, i) => ({ v: i }));
    const mutBase = capture(mutRaw, undefined, bigWm) as { v: number }[];
    mutRaw[10].v = 777;
    const mutNext = capture(mutRaw, mutBase) as { v: number }[];
    assert.equal(mutNext[10].v, 777);
  }
  console.log('ok: inline GeoJSON updates, replay, promoted IDs, displayed queries and rollback');
}
