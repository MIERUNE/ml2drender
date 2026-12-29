import assert from 'node:assert/strict';
import type { InitOptions, MapSession, MapSnapshot, SnapshotOptions, StyleSpecification } from '../src/index.ts';
import { serializeStylePatch, StyleSnapshot } from '../src/api.ts';
import { capture, planEdits } from '../src/snapshot.ts';

const view = { center: [0, 0] as [number, number], width: 128, height: 64, zoom: 0 };
const empty: StyleSpecification = { version: 8, sources: {}, layers: [] };

function checkDefaultReplay() {
  const snapshot = new StyleSnapshot(empty);
  let base = empty;
  function apply(next: StyleSpecification) {
    const style = capture(next, base) as StyleSpecification;
    const edits = planEdits(base, style);
    assert.ok(edits);
    snapshot.record(serializeStylePatch(edits, snapshot.revision), edits);
    base = style;
    return edits;
  }
  const nullDefault = { ...empty, state: { ink: { default: null } } };
  assert.deepEqual(apply(nullDefault), [{ type: 'set-state-default', key: 'ink', value: null }]);
  assert.deepEqual(apply(empty), [{ type: 'remove-state-declaration', key: 'ink' }]);
  for (let i = 0; i < 50; i++) {
    apply({ ...empty, state: { ['temp' + i]: { default: i } } });
  }
  assert.equal(JSON.parse(snapshot.replay!).edits.length, 1);
  apply(empty);
  assert.deepEqual(JSON.parse(snapshot.replay!).edits, []);
  const original = { ...empty, state: { ink: { default: 'red' } } };
  const changed = new StyleSnapshot(original);
  changed.record(serializeStylePatch(planEdits(original, empty)!, 0));
  assert.deepEqual(JSON.parse(changed.replay!).edits, [{ type: 'remove-state-declaration', key: 'ink' }]);
  const richer = { ...empty, state: { ink: { default: 'red', metadata: false } } };
  assert.equal(planEdits(empty, richer), null);
  assert.equal(planEdits(richer, empty), null);
}

function circle(x: number, ink?: string | null): StyleSpecification {
  return {
    version: 8,
    sources: { s: { type: 'geojson', data: { type: 'Point', coordinates: [x, 0] } } },
    state: ink === undefined ? undefined : { ink: { default: ink } },
    layers: [{ id: 'dot', type: 'circle', source: 's', paint: {
      'circle-radius': 7, 'circle-color': ['coalesce', ['global-state', 'ink'], '#ff00ff'],
    } }],
  };
}

export async function checkDefaults(create: (options?: InitOptions & SnapshotOptions) => MapSession) {
  checkDefaultReplay();
  for (const ttlMs of [Infinity, 0]) {
    const session = create({ cache: { ttlMs } });
    const base = circle(-22.5, 'red');
    const overlay = circle(0, 'blue');
    const input = (style: StyleSpecification, ink?: string | null, beforeId?: string): MapSnapshot => ({
      view, style: base, overlays: [{ scope: 'tool', style, beforeId,
        globalState: ink === undefined ? undefined : { ink } }],
    });
    const check = async (snapshot: MapSnapshot, color: number[], x = 64) => {
      const result = await session.submit(snapshot);
      assert.equal(result.status, 'applied', JSON.stringify(result));
      const frame = await session.render();
      assert.ok(frame);
      const fresh = create();
      try {
        assert.equal((await fresh.submit(snapshot)).status, 'applied');
        assert.deepEqual(frame.image.data, (await fresh.render())!.image.data);
      } finally {
        fresh.dispose();
      }
      const pixel = (px: number) => [...frame.image.data.subarray((32 * 128 + px) * 4, (32 * 128 + px + 1) * 4)];
      assert.deepEqual(pixel(32), [255, 0, 0, 255]);
      assert.deepEqual(pixel(x), color);
    };
    try {
      const white = [255, 255, 255, 255], green = [0, 255, 0, 255], missing = [255, 0, 255, 255];
      await check(input(overlay, 'white'), white);
      overlay.state = { ink: { default: '#00ff00' } };
      await check(input(overlay, 'white'), white);
      await check(input(overlay, null), green);
      await check(input(circle(0, null)), missing);
      await check(input(circle(0)), missing);
      await check(input(circle(0, 'red')), [255, 0, 0, 255]);
      const bad = circle(22.5, 'blue');
      bad.layers[0].paint = { 'circle-color': 'not-a-color' };
      assert.equal((await session.submit(input(bad, undefined, 'dot'))).status, 'rejected');
      assert.equal((await session.submit(input(circle(0, 'red')))).status, 'unchanged');
      await check(input(circle(22.5, '#00ff00'), undefined, 'dot'), green, 96);

      // A root-only reader changes both the pixels and the presented camera.
      const projection = (p: string): StyleSpecification => ({
        ...empty, state: { p: { default: p } }, projection: { type: ['global-state', 'p'] },
        layers: [{ id: 'bg', type: 'background', paint: { 'background-color': 'red' } }],
      });
      const flat = projection('mercator');
      const globe = projection('globe');
      const camera = { ...view, width: 128, height: 128, bearing: 90 };
      for (const style of [flat, globe, flat]) {
        assert.equal((await session.submit({ style, view: camera })).status, 'applied');
        const frame = await session.render();
        assert.ok(frame && session.present(frame, () => {}));
        const pos = session.presented.getSnapshot()!.project([22.5, 0]);
        assert.ok(pos);
        if (style === globe) assert.ok(pos[1] > 33 && pos[1] < 34);
        else assert.deepEqual(pos, [64, 32]);
      }
    } finally {
      session.dispose();
    }
  }
  console.log('ok: scoped defaults, null and removal, runtime overrides, bounded replay and mixed edits');
}
