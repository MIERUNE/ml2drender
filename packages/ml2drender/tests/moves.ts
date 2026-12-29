import assert from 'node:assert/strict';
import type { InitOptions, MapSession, MapSnapshot, SnapshotOptions, StyleSpecification } from '../src/index.ts';
import { capture, planEdits, planMoves } from '../src/snapshot.ts';
import { serializeStylePatch, StyleSnapshot } from '../src/api.ts';

const view = { center: [0, 0] as [number, number], width: 32, height: 32, zoom: 2 };

function dots(color: string): StyleSpecification {
  return {
    version: 8,
    sources: { points: { type: 'geojson', data: {
      type: 'Feature', id: 42, properties: {}, geometry: { type: 'Point', coordinates: [0, 0] },
    } } },
    layers: [{ id: 'dot', type: 'circle', source: 'points', paint: { 'circle-radius': 6, 'circle-color': color } }],
  };
}

function* permutations(ids: string[]): Generator<string[]> {
  if (!ids.length) yield [];
  for (const id of ids) {
    for (const rest of permutations(ids.filter(i => i !== id))) yield [id, ...rest];
  }
}

function checkPlanner() {
  const ids = ['a', 'b', 'c', 'd', 'e'];
  const style: StyleSpecification = {
    version: 8, sources: {}, layers: ids.map(id => ({ id, type: 'background' })),
  };
  const log = new StyleSnapshot(style);
  let previous = ids;
  for (const next of permutations(ids)) {
    const moves = planMoves(previous, next)!;
    const order = [...previous];
    for (const { id, before } of moves) {
      order.splice(order.indexOf(id), 1);
      order.splice(before === null ? order.length : order.indexOf(before), 0, id);
    }
    assert.deepEqual(order, next);
    if (moves.length) {
      log.record(serializeStylePatch(moves, log.revision));
      const replay = JSON.parse(log.replay!);
      assert.equal(replay.baseRevision, 0);
      assert.equal(replay.revision, log.revision);
      assert.deepEqual(replay.edits, planMoves(ids, next));
    }
    previous = next;
  }
  assert.equal(planMoves(ids, ['b', 'c', 'd', 'e', 'a'])?.length, 1);
  assert.equal(planMoves(ids, ['a', 'b', 'a', 'd', 'e']), null);
  assert.equal(planMoves(ids, ['a', 'b', 'x', 'd', 'e']), null);
  const memo = new WeakMap();
  const before = capture(style, undefined, memo) as StyleSpecification;
  const after = capture({ ...style, layers: [...style.layers].reverse() }, before, memo) as StyleSpecification;
  after.layers.forEach((layer, i) => assert.equal(layer, before.layers[ids.length - i - 1]));
  assert.ok(planEdits(before, after));
  for (const field of ['filter', 'paint', 'layout', 'maxzoom', 'minzoom']) {
    const changed = structuredClone(after);
    Object.assign(changed.layers[0], { [field]: null });
    assert.equal(planEdits(before, changed), null);
  }
  const mutable = dots('red');
  mutable.layers.push({ id: 'other', type: 'background' });
  const initial = capture(mutable) as StyleSpecification;
  mutable.layers.reverse();
  mutable.layers[1].paint = { 'circle-color': 'blue' };
  const next = capture(mutable, initial) as StyleSpecification;
  assert.equal(next.layers[0], initial.layers[1]);
  assert.notEqual(next.layers[1], initial.layers[0]);
  const batch = planEdits(initial, next)!;
  assert.ok(batch.some(e => e.type === 'move-layer'));
  assert.ok(batch.some(e => e.type === 'paint' && e.id === 'dot' && e.value === 'blue'));
  assert.ok(batch.some(e => e.type === 'paint' && e.property === 'circle-radius' && e.value === null));
  Object.assign(mutable.layers[1].paint!, { 'circle-radius': null });
  assert.equal(planEdits(initial, capture(mutable, initial) as StyleSpecification), null);
}

export async function checkMoves(create: (options?: InitOptions & SnapshotOptions) => MapSession) {
  checkPlanner();
  for (const ttlMs of [0, Infinity]) {
    const session = create({ queryable: true, immutable: true, cache: { ttlMs } });
    const base = dots('red');
    const overlay = dots('green');
    const input = (front: boolean, style = overlay): MapSnapshot => ({
      view, style: base, overlays: [{ scope: 'tool', style, beforeId: front ? undefined : 'dot' }],
    });
    try {
      for (const [front, color] of [[true, 'green'], [false, 'green'], [true, 'blue'], [false, 'green']] as const) {
        const snapshot = input(front, color === 'green' ? overlay : dots(color));
        assert.equal((await session.submit(snapshot)).status, 'applied');
        const frame = await session.render();
        assert.ok(frame);
        const reference = create();
        try {
          await reference.submit(snapshot);
          const fresh = await reference.render();
          assert.ok(fresh);
          assert.deepEqual(frame.image.data, fresh.image.data);
        } finally {
          reference.dispose();
        }
        const old = session.presented.getSnapshot();
        if (old) assert.equal(old.queryRenderedFeatures([16, 16]).features[0].scope, front ? undefined : 'tool');
        assert.ok(session.present(frame, () => {}));
        const hits = session.presented.getSnapshot()!.queryRenderedFeatures([16, 16]).features;
        assert.deepEqual(hits.map(f => f.scope), front ? ['tool', undefined] : [undefined, 'tool']);
      }
      const rejected = input(true, dots('not-a-color'));
      assert.equal((await session.submit(rejected)).status, 'rejected');
      assert.equal((await session.submit(input(false))).status, 'unchanged');
    } finally {
      session.dispose();
    }
  }
}
