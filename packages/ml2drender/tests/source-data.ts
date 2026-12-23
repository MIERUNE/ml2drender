import assert from 'node:assert/strict';
import type { InitOptions, MapSession, MapSnapshot, SnapshotOptions, StyleSpecification } from '../src/index.ts';
import { serializeStylePatch, StyleSnapshot } from '../src/api.ts';
import { capture, planEdits } from '../src/snapshot.ts';

const view = { center: [0, 0] as [number, number], width: 128, height: 128, zoom: 0 };
const point = (id: number, x: number) => ({
  type: 'Feature' as const, properties: { key: id }, geometry: { type: 'Point' as const, coordinates: [x, 0] },
});

function dots(data: ReturnType<typeof point>, color: string): StyleSpecification {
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

export async function checkSourceData(create: (options?: InitOptions & SnapshotOptions) => MapSession) {
  checkReplay();
  for (const ttlMs of [Infinity, 0]) {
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
