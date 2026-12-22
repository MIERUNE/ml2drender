import assert from 'node:assert/strict';
import type { InitOptions, MapSession, MapSnapshot, SnapshotOptions, StyleSpecification } from '../src/index.ts';

const point = (label: string, lng = 0, rank = 0) => ({
  type: 'Feature' as const, properties: { label, rank }, geometry: { type: 'Point' as const, coordinates: [lng, 0] },
});
const view = { center: [0, 0] as [number, number], width: 128, height: 128, zoom: 2 };
const center = [64, 64] as const;
const dots = (label: string): StyleSpecification => ({
  version: 8,
  sources: { '@points': { type: 'geojson', data: { ...point(label), id: 7 } } },
  layers: [{
    id: '@dots', type: 'circle', source: '@points',
    paint: { 'circle-radius': ['case', ['boolean', ['feature-state', 'big'], false], 12, 4], 'circle-stroke-width': 2 },
  }],
});

async function render(session: MapSession, input: MapSnapshot) {
  const outcome = await session.submit(input);
  assert.equal(outcome.status, 'applied', JSON.stringify(outcome));
  const frame = await session.render();
  assert.ok(frame);
  return frame;
}

export async function checkQueries(create: (options?: InitOptions & SnapshotOptions) => MapSession) {
  const session = create({ queryable: true, cache: { ttlMs: 0 } });
  const first = await render(session, {
    view, style: dots('base'), overlays: [{
      scope: 'x/@', style: dots('overlay'),
      featureState: [{ source: '@points', id: 7, state: { big: true } }],
    }],
  });
  assert.equal(session.presented.getSnapshot(), undefined);
  const hover: string[] = [];
  session.presented.subscribe(map => {
    if (map) hover.push(String(map.queryRenderedFeatures(center).features[0]?.properties.label));
  });
  assert.ok(session.present(first, () => {}));
  const a = session.presented.getSnapshot()!;
  const { queryRenderedFeatures: query } = a;
  const result = query(center);
  assert.equal(result.revision, first.revision);
  assert.equal(result.sequence, first.sequence);
  assert.deepEqual(result.features.map(f => [f.scope, f.layer.id, f.source, f.id, f.properties.label]), [
    ['x/@', '@dots', '@points', 7, 'overlay'], [undefined, '@dots', '@points', 7, 'base'],
  ]);
  assert.notEqual(result.features[0].key, result.features[1].key);
  assert.deepEqual(result.features[0].geometry, { type: 'Point', coordinates: [0, 0] });
  result.features[0].properties.label = 'mutated';
  assert.deepEqual(query(undefined, { layers: ['@dots'] }).features, [result.features[1]]);
  assert.equal(query(center, { layers: [{ scope: 'x/@', id: '@dots' }] }).features[0].properties.label, 'overlay');
  assert.equal(query(center, { layers: [] }).features.length, 0);
  assert.equal(query(center, { filter: ['==', ['get', 'label'], 'base'] }).features.length, 1);
  assert.equal(query(center, { filter: ['==', ['id'], 0] }).features.length, 0);
  assert.equal(query([-1, 64]).features.length, 0);
  assert.equal(query(center, { filter: ['==', ['geometry-type'], 'Point'] }).features.length, 2);
  assert.throws(() => query([NaN, 2]), /finite/);
  assert.throws(() => query(center, { filter: ['invalid'] as never }), /filter|style error/);
  assert.equal(query([69, 64]).features.length, 2); // Stroke of the base.
  assert.equal(query([70, 64]).features.length, 1); // Tangent to the base.
  assert.equal(query([[81, 66], [75, 64]]).features.length, 1); // Only the larger overlay.
  assert.equal(query([[75, 75], [81, 81]]).features.length, 0); // Bounding square misses the disk.

  const stale = await session.render();
  const next = await render(session, { view, style: dots('replacement') });
  assert.deepEqual(hover, ['overlay']);
  assert.equal(session.present(stale!, () => assert.fail()), false);
  assert.throws(() => session.present(next, () => { throw new Error('draw'); }), /draw/);
  assert.equal(query(center).features[0].properties.label, 'overlay');
  assert.ok(session.present(next, () => assert.equal(query(center).sequence, a.sequence)));
  assert.deepEqual(hover, ['overlay', 'replacement']);
  assert.throws(() => query(center), /expired/);
  assert.deepEqual(a.project([0, 0]), center);
  const b = session.presented.getSnapshot()!;
  assert.equal(b.queryRenderedFeatures(undefined, { layers: [{ scope: 'x/@', id: '@dots' }] }).features.length, 0);
  assert.equal(b.queryRenderedFeatures().features[0].source, '@points');
  session.dispose();
  assert.throws(() => b.queryRenderedFeatures(center), /expired/);
  assert.deepEqual(b.project([0, 0]), center);

  const sorted = create({ queryable: true });
  const style: StyleSpecification = {
    version: 8,
    sources: { s: { type: 'geojson', data: { type: 'FeatureCollection', features: [
      point('left', -0.5, 3), point('right', 0.5, 1), point('middle', 0, 2), point('filtered', 0, -1),
    ] } } },
    layers: [
      { id: 'sorted', type: 'circle', source: 's', filter: ['>=', ['get', 'rank'], 0],
        layout: { 'circle-sort-key': ['get', 'rank'] },
        paint: { 'circle-translate': [16, 0], 'circle-radius': 6, 'circle-opacity': 0 } },
      { id: 'hidden', type: 'circle', source: 's', layout: { visibility: 'none' } },
      { id: 'zoom', type: 'circle', source: 's', minzoom: 4 },
    ],
  };
  const frame = await render(sorted, { style, view: { ...view, pixelRatio: 1.5, margin: 12 } });
  assert.ok(sorted.present(frame, () => {}));
  const map = sorted.presented.getSnapshot()!;
  assert.equal(map.queryRenderedFeatures(center).features.length, 0);
  const hits = map.queryRenderedFeatures([80, 64]).features;
  assert.deepEqual(hits.map(f => f.properties.label), ['left', 'middle', 'right']);
  assert.ok(hits.every(f => f.id === undefined));
  assert.equal(new Set(hits.map(f => f.key)).size, 3);
  // Repeated worlds and MultiPoint parts collapse, separate layers and anonymous siblings remain.
  const wrapped = await render(sorted, { view: { ...view, zoom: 0, width: 1200 }, style: {
    version: 8,
    sources: { s: { type: 'geojson', data: { type: 'FeatureCollection', features: [
      point('single'), { ...point('pair'), geometry: { type: 'MultiPoint', coordinates: [[0, 0], [1, 0]] } },
    ] } } },
    layers: [{ id: 'one', type: 'circle', source: 's' }, { id: 'two', type: 'circle', source: 's' }],
  } });
  assert.ok(sorted.present(wrapped, () => {}));
  const all = sorted.presented.getSnapshot()!.queryRenderedFeatures;
  assert.equal(all([88, 64]).features.length, 4);
  assert.equal(all([1112, 64]).features.length, 4);
  assert.equal(all().features.length, 4);
  assert.equal(new Set(all().features.map(f => f.key)).size, 4);
  assert.equal(all().features.filter(f => f.geometry?.type === 'MultiPoint').length, 2);

  // On the globe the map-aligned circle is squashed near the limb.
  const globe = await render(sorted, {
    view: { ...view, zoom: 0, width: 256, pixelRatio: 1.5, margin: 11 },
    style: {
      version: 8, projection: { type: 'globe' },
      sources: { s: { type: 'geojson', data: { type: 'FeatureCollection', features: [
        point('near', 45), point('far', 160),
      ] } } },
      layers: [{ id: 'surface', type: 'circle', source: 's',
        paint: { 'circle-radius': 16, 'circle-pitch-alignment': 'map' } }],
    },
  });
  assert.ok(sorted.present(globe, () => {}));
  const earth = sorted.presented.getSnapshot()!;
  const [x, y] = earth.project([45, 0])!;
  assert.deepEqual(earth.queryRenderedFeatures().features.map(f => f.properties.label), ['near']);
  assert.equal(earth.queryRenderedFeatures([x, y]).features.length, 1);
  assert.equal(earth.queryRenderedFeatures([[x - 2, y - 2], [x + 2, y + 2]]).features.length, 1);
  assert.equal(earth.queryRenderedFeatures([x + 15, y]).features.length, 0);
  const odd = await render(sorted, {
    style: dots('fractional'), view: { ...view, width: 81, height: 105, pixelRatio: 1.5, margin: 23, bearing: 73 },
  });
  assert.ok(sorted.present(odd, () => {}));
  const fraction = sorted.presented.getSnapshot()!;
  const [cx, cy] = fraction.project([0, 0])!;
  assert.equal(fraction.queryRenderedFeatures([cx + 5.95, cy]).features.length, 1);
  assert.equal(fraction.queryRenderedFeatures([cx + 6.05, cy]).features.length, 0);
  sorted.dispose();
  console.log('ok: displayed circle queries, scope, state, sorting, filters, wrap, failure and expiry');
}
