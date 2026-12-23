import assert from 'node:assert/strict';
import type { InitOptions, MapSession, MapSnapshot, SnapshotOptions, StyleSpecification } from '../src/index.ts';
import { serializeStylePatch, StyleSnapshot } from '../src/api.ts';
import { capture, planEdits } from '../src/snapshot.ts';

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
  console.log('ok: inline GeoJSON updates, replay, promoted IDs, displayed queries and rollback');
}
