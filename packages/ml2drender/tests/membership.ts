import assert from 'node:assert/strict';
import type { InitOptions, MapSession, MapSnapshot, SnapshotOptions, StyleSpecification } from '../src/index.ts';
import { serializeStylePatch, StyleSnapshot } from '../src/api.ts';
import { symbolResources } from './symbol-resources.ts';
import { capture, planEdits, planStructure } from '../src/snapshot.ts';

const view = { center: [0, 0] as [number, number], width: 64, height: 64, zoom: 1 };
const empty: StyleSpecification = { version: 8, sources: {}, layers: [] };

function dots(id: number, ink: string): StyleSpecification {
  return {
    version: 8, state: { ink: { default: ink } },
    sources: { points: { type: 'geojson', promoteId: 'id', data: {
      type: 'Feature', properties: { id }, geometry: { type: 'Point', coordinates: [0, 0] },
    } } },
    layers: [{ id: 'dot', type: 'circle', source: 'points', paint: {
      'circle-radius': 8,
      'circle-color': ['case', ['boolean', ['feature-state', 'selected'], false], 'blue', ['global-state', 'ink']],
    } }],
  };
}

function checkReplay() {
  const base = dots(1, 'red');
  const log = new StyleSnapshot(base);
  let current = base;
  const add = (style: StyleSpecification) => {
    const next = capture(style, current) as StyleSpecification;
    const edits = planEdits(current, next);
    assert.ok(edits);
    log.record(serializeStylePatch(edits, log.revision), edits);
    current = next;
    return JSON.parse(log.replay!).edits;
  };
  for (let i = 0; i < 40; ++i) {
    const edited = dots(i + 2, 'red');
    Object.assign(edited.layers[0].paint!, { 'circle-radius': 13 });
    add(edited);
    const removed = add(empty);
    assert.deepEqual(removed.map((e: {type: string}) => e.type).sort(),
      ['remove-layer', 'remove-source', 'remove-state-declaration']);
    assert.equal(log.toStyle('identity', id => id).layers.length, 0);
    add(dots(i + 3, 'lime'));
    const replay = add(dots(i + 4, 'green'));
    assert.deepEqual(replay.map((e: {type: string}) => e.type),
      ['remove-source', 'add-source', 'set-state-default', 'remove-layer', 'add-layer']);
    assert.equal(replay[1].source.data.properties.id, i + 4);
    assert.equal(replay[4].layer.paint['circle-radius'], 8);
    const projected = log.toStyle('identity', id => id);
    assert.equal(projected.sources.points.type, 'vector');
    assert.equal(projected.layers[0].id, 'dot');
  }

  const layer = (id: string) => ({ id, type: 'background' as const });
  const order = ['a', 'b', 'c', 'd'];
  const target = ['e', 'c', 'f', 'g', 'b', 'h'];
  const steps = planStructure(order, target.map(layer))!;
  for (const change of steps) {
    if (change.type !== 'add-layer') order.splice(order.indexOf(change.id), 1);
    if (change.type !== 'remove-layer') {
      const at = change.before === null ? order.length : order.indexOf(change.before);
      assert.ok(at >= 0);
      order.splice(at, 0, change.id);
    }
  }
  assert.deepEqual(order, target);
  assert.equal(planStructure(order, [layer('a'), layer('a')]), null);
}

type CreateSession = (options?: InitOptions & SnapshotOptions) => MapSession;

async function checkPathAndMarker(create: CreateSession) {
  const loadResource = await symbolResources(create());
  const session = create({ queryable: true, loadResource, cache: { ttlMs: Infinity } });
  const base = { ...empty, sprite: 'sheet' };
  const tool: StyleSpecification = {
    version: 8, sources: { data: { type: 'geojson', data: { type: 'FeatureCollection', features: [
      { type: 'Feature', id: 3, properties: { label: 'road' },
        geometry: { type: 'LineString', coordinates: [[-5, 0], [5, 0]] } },
      { type: 'Feature', id: 7, properties: { label: 'pin' }, geometry: { type: 'Point', coordinates: [0, 0] } },
    ] } } },
    layers: [
      { id: 'path', type: 'line', source: 'data', paint: { 'line-width': 6 } },
      { id: 'pin', type: 'symbol', source: 'data', filter: ['==', ['geometry-type'], 'Point'],
        layout: { 'icon-image': 'square' } },
    ],
  };
  try {
    for (const count of [0, 2, 1, 0, 2]) {
      const overlays = count ? [{ scope: 'tool', style: { ...tool, layers: tool.layers.slice(0, count) } }] : [];
      const input = { style: base, view, overlays };
      assert.equal((await session.submit(input)).status, 'applied');
      const frame = await session.render();
      assert.ok(frame && session.present(frame, () => {}));
      const hits = session.presented.getSnapshot()!.queryRenderedFeatures([32, 32]).features;
      const labels = hits.map(h => [h.scope, h.layer.type, h.properties.label]);
      assert.deepEqual(labels, [['tool', 'line', 'road'], ['tool', 'symbol', 'pin']].slice(0, count).reverse());
    }
  } finally {
    session.dispose();
  }
}

async function checkTileSources(create: CreateSession, ttlMs: number) {
  const loadResource = await symbolResources(create());
  const session = create({ cache: { ttlMs }, loadResource });
  const raster: StyleSpecification = {
    version: 8, sources: { photo: { type: 'raster', tiles: ['test://{z}/{x}/{y}.png'] } },
    layers: [{ id: 'photo', type: 'raster', source: 'photo', paint: { 'raster-fade-duration': 0 } }],
  };
  const mounted = capture(raster, empty) as StyleSpecification;
  assert.deepEqual(planEdits(empty, mounted)?.map(e => e.type), ['add-source', 'add-layer']);
  assert.deepEqual(planEdits(mounted, empty)?.map(e => e.type), ['remove-source', 'remove-layer']);
  try {
    for (const style of [empty, raster, empty, raster]) {
      const result = await session.submit({ style, view });
      assert.equal(result.status, 'applied', JSON.stringify(result));
      const frame = await session.render();
      assert.ok(frame);
      const i = (32 * 64 + 32) * 4;
      assert.deepEqual([...frame.image.data.slice(i, i + 4)], style === empty ? [0, 0, 0, 0] : [255, 0, 0, 255]);
    }
  } finally {
    session.dispose();
  }
}

export async function checkMembership(create: CreateSession) {
  checkReplay();
  await checkPathAndMarker(create);
  for (const source of [
    { type: 'geojson', data: 'test://url' },
    { ...dots(1, 'red').sources.points, cluster: true },
    { type: 'vector', url: 'test://metadata' },
    { type: 'raster-dem', tiles: ['test://tile'] },
    { type: 'image', url: 'test://photo', coordinates: [[0,1],[1,1],[1,0],[0,0]] },
  ]) {
    const full = { ...empty, sources: { added: source } } as StyleSpecification;
    assert.deepEqual(planEdits(empty, full), [{ type: 'add-source', id: 'added', source }]);
    assert.deepEqual(planEdits(full, empty), [{ type: 'remove-source', id: 'added' }]);
  }
  for (const ttlMs of [Infinity, 0]) {
    await checkTileSources(create, ttlMs);
    const session = create({ cache: { ttlMs }, immutable: true, queryable: true });
    const base = dots(1, 'red');
    const bare = { view, style: base };
    const overlay = (id: number, ink: string, beforeId?: string): MapSnapshot => ({
      ...bare, overlays: [{ scope: 'tool', style: dots(id, ink), beforeId,
        featureState: [{ source: 'points', id: 7, state: { selected: true } }] }],
    });
    const hits = () => session.presented.getSnapshot()?.queryRenderedFeatures([32, 32]).features.map(f => [f.scope, f.id]);
    const check = async (snapshot: MapSnapshot, expected: unknown[]) => {
      const previous = hits();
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
      assert.deepEqual(hits(), previous);
      assert.ok(session.present(frame, () => {}));
      assert.deepEqual(hits(), expected);
    };
    const baseHit = [undefined, 1];
    try {
      await check(bare, [baseHit]);
      // A failed mount must leave the current presentation and revision intact.
      const invalid = overlay(7, 'green');
      Object.assign(invalid.overlays![0].style.layers[0].paint!, { 'circle-radius': -5 });
      assert.equal((await session.submit(invalid)).status, 'rejected');
      assert.equal((await session.submit(bare)).status, 'unchanged');
      assert.deepEqual(hits(), [baseHit]);
      await check(overlay(7, 'green'), [['tool', 7], baseHit]);
      await check(overlay(8, 'lime', 'dot'), [baseHit, ['tool', 8]]);
      await check(bare, [baseHit]);
      await check(overlay(7, 'yellow'), [['tool', 7], baseHit]);
      // No intervening render. The old cached selection must be resent.
      await session.submit(bare);
      await check(overlay(7, 'lime'), [['tool', 7], baseHit]);
      await check({ view, style: empty }, []);
      await check(bare, [baseHit]);
    } finally {
      session.dispose();
    }
  }
  console.log('ok: overlay insertion, removal, same-name replacement, compact replay, queries and rollback');
}
