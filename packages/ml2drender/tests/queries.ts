import assert from 'node:assert/strict';
import type { InitOptions, MapSession, MapSnapshot, SnapshotOptions, StyleSpecification } from '../src/index.ts';
import { symbolResources } from './symbol-resources.ts';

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

type CreateSession = (options?: InitOptions & SnapshotOptions) => MapSession;

export async function checkQueries(create: CreateSession) {
  await checkSymbols(create);
  await checkLines(create);
  await checkFills(create);
  await checkSourceAndClusterQueries(create);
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
  assert.throws(() => session.presentFrame(next, () => { throw new Error('commit'); }), /commit/);
  assert.equal(query(center).features[0].properties.label, 'overlay');
  assert.ok(session.presentFrame(next, () => {
    assert.equal(query(center).sequence, a.sequence);
    assert.equal(session.present(next, () => assert.fail()), false);
  }));
  assert.equal(session.present(next, () => assert.fail()), false);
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

function pathFixture(create: CreateSession) {
  const picking = create({ queryable: true });
  const plain = create();
  const camera = { ...view, zoom: 0, margin: 11, pixelRatio: 1.5 };
  const ll = (x: number, y: number): [number, number] => [
    (x - 64) * 360 / 512, Math.atan(Math.sinh((64 - y) * 2 * Math.PI / 512)) * 180 / Math.PI,
  ];
  const rect = (l: number, t: number, r: number, b: number) => [ll(l, t), ll(l, b), ll(r, b), ll(r, t), ll(l, t)];
  // Query collection must preserve pixels, also on warm cached draws.
  async function present(input: MapSnapshot) {
    const frame = await render(picking, input);
    const reference = await render(plain, input);
    assert.deepEqual(frame.image.data, reference.image.data);
    assert.ok(picking.present(frame, () => {}));
    return { map: picking.presented.getSnapshot()!, pixels: frame.image.data };
  }
  return { camera, ll, rect, present, dispose() { picking.dispose(); plain.dispose(); } };
}

async function checkSymbols(create: CreateSession) {
  const loadResource = await symbolResources(create());
  const { camera, ll, present, dispose } = pathFixture(options => create({ ...options, loadResource }));
  type SymbolLayer = Extract<StyleSpecification['layers'][number], { type: 'symbol' }>;
  const icon = { 'icon-image': 'square', 'icon-padding': 2 };
  const text = { 'text-field': 'AAAA', 'text-font': ['Test'], 'text-size': 24, 'text-padding': 3 };
  const places = (layout: SymbolLayer['layout']): SymbolLayer => ({ id: 'places', type: 'symbol', source: 'g', layout });
  const style: StyleSpecification = {
    version: 8, sprite: 'sheet', glyphs: 'fonts/{fontstack}/{range}.pbf',
    sources: { g: { type: 'geojson', data: { type: 'FeatureCollection', features: [
      { ...point('first', 0, 1), id: 9 }, { ...point('second', 0, 2), id: 1 },
    ] } } },
    layers: [places(icon)],
  };
  const { map } = await present({ view: camera, style });
  const q = map.queryRenderedFeatures;
  // Only the first icon was placed. Its 8 px sprite has two extra CSS px of padding.
  assert.deepEqual(q().features.map(h => [h.layer.type, h.id, h.properties.label]), [['symbol', 9, 'first']]);
  assert.deepEqual(q([58, 58]).features, q(center).features);
  assert.equal(q([70, 64]).features.length, 0);
  assert.equal(q([[56, 70], [59, 72]]).features.length, 1); // Contains the lower left collision-box vertex.
  assert.equal(q([[58, 63], [40, 65]]).features.length, 1);
  assert.equal(q(center, { filter: ['==', ['get', 'label'], 'second'] }).features.length, 0);

  const ignored = places({ ...icon, 'icon-ignore-placement': true, 'symbol-sort-key': ['get', 'rank'] });
  const { map: stacked } = await present({ view: camera, style: { ...style, layers: [
    { id: 'dots', type: 'circle', source: 'g' }, ignored, { ...ignored, id: 'copy' },
  ] } });
  assert.deepEqual(stacked.queryRenderedFeatures(center).features.map(h => h.layer.id), [
    'copy', 'copy', 'places', 'places', 'dots', 'dots',
  ]);
  assert.deepEqual(stacked.queryRenderedFeatures(center, { layers: ['places'] }).features.map(h => h.id), [1, 9]);

  // One feature with separated text and icon has two hit regions and one occurrence.
  const both = places({ ...icon, ...text, 'text-offset': [1.5, 0] });
  const { map: labels } = await present({ view: camera, style: { ...style, layers: [both] } });
  const pick = labels.queryRenderedFeatures;
  assert.equal(pick().features.length, 1);
  assert.deepEqual(pick([100, 64]).features, pick(center).features);
  assert.equal(pick([74, 64]).features.length, 0);
  // A higher layer blocks just the optional icon. Its rejected box must
  // stay out of the index even though the same feature has visible text.
  const optional = places({ ...both.layout, 'icon-optional': true });
  const overlay = { scope: 'pin', style: {
    sources: style.sources, layers: [places({ ...icon, 'icon-padding': 1 })],
  } };
  const { map: partial } = await present({
    view: camera, style: { ...style, layers: [optional] }, overlays: [overlay],
  });
  assert.deepEqual(partial.queryRenderedFeatures(center).features.map(h => h.scope), ['pin']);
  assert.deepEqual(partial.queryRenderedFeatures([100, 64]).features.map(h => h.scope), [undefined]);
  assert.equal(partial.queryRenderedFeatures(center, { layers: ['places'] }).features.length, 0);

  const shifted = places({ ...text, 'text-variable-anchor': ['left', 'right'] });
  const { map: variable } = await present({
    view: camera, style: { ...style, sources: { g: { type: 'geojson', data: point('one') } }, layers: [shifted] },
  });
  assert.equal(variable.queryRenderedFeatures([54, 64]).features.length, 0);
  assert.equal(variable.queryRenderedFeatures([94, 64]).features.length, 1);

  const ordered = places({ ...icon, 'icon-allow-overlap': true, 'symbol-z-order': 'viewport-y' });
  const pair: StyleSpecification = {
    ...style, layers: [ordered], sources: { g: { type: 'geojson', data: {
      type: 'FeatureCollection', features: [1, 2].map(id => ({
        ...point('pair'), id, geometry: { type: 'Point' as const, coordinates: [0, id === 1 ? 2 : -2] },
      })),
    } } },
  };
  for (const bearing of [0, 180]) {
    const { map } = await present({ view: { ...camera, bearing }, style: pair });
    assert.deepEqual(map.queryRenderedFeatures(center).features.map(h => h.id), bearing ? [1, 2] : [2, 1]);
  }

  const road = { type: 'LineString' as const, coordinates: [ll(6, 64), ll(122, 64)] };
  const along = places({ ...text, 'symbol-placement': 'line-center', 'text-field': 'A', 'text-line-height': 1 });
  const { map: path } = await present({
    view: camera, style: { ...style, sources: { g: { type: 'geojson', data: road } }, layers: [along] },
  });
  assert.equal(path.queryRenderedFeatures(center).features[0].geometry?.type, 'LineString');
  assert.equal(path.queryRenderedFeatures([78, 64]).features.length, 1);
  assert.equal(path.queryRenderedFeatures([78, 78]).features.length, 0); // Outside the collision circle.

  for (const type of ['mercator', 'globe'] as const) {
    const translated: SymbolLayer = {
      ...places(icon), paint: { 'icon-translate': [18, 0], 'icon-translate-anchor': 'viewport' },
    };
    const { map } = await present({
      view: { ...camera, zoom: 2, bearing: 37 }, style: { ...style, projection: { type }, layers: [translated] },
    });
    assert.equal(map.queryRenderedFeatures(center).features.length, 0);
    const hit = map.queryRenderedFeatures([82, 64]).features[0];
    assert.deepEqual(hit.geometry, { type: 'Point', coordinates: [0, 0] });
  }
  dispose();
  console.log('ok: placed symbol queries, collision grids, shared layout, text, line labels and translation');
}

async function checkFills(create: CreateSession) {
  const { camera, ll, rect, present, dispose } = pathFixture(create);
  const source: StyleSpecification['sources'][string] = { type: 'geojson', data: { type: 'FeatureCollection', features: [
    { type: 'Feature', id: 1, properties: { rank: 2, label: 'park' }, geometry: {
      type: 'Polygon', coordinates: [rect(30, 30, 98, 98), rect(48, 48, 80, 80).reverse()],
    } },
    { type: 'Feature', id: 2, properties: { rank: 1 }, geometry: { type: 'Polygon', coordinates: [rect(36, 36, 46, 46)] } },
    { type: 'Feature', id: 3, properties: { rank: 0 }, geometry: {
      type: 'MultiPolygon', coordinates: [[rect(10, 54, 20, 74)], [rect(108, 54, 118, 74)]],
    } },
  ] } };
  const area = {
    id: 'land', source: 'g', type: 'fill' as const,
    layout: { 'fill-sort-key': ['get', 'rank'] as ['get', string] },
    paint: { 'fill-color': 'red', 'fill-antialias': false },
  };
  const style: StyleSpecification = { version: 8, sources: { g: source }, layers: [area] };

  const { map: flat } = await present({ style, view: camera });
  const q = flat.queryRenderedFeatures;
  assert.equal(q(center).features.length, 0);
  assert.equal(q([[50, 50], [78, 78]]).features.length, 0);
  assert.deepEqual(q([[24, 62], [104, 66]]).features.map(h => h.id), [1]); // Edges cross, every corner outside.
  assert.deepEqual(q([41, 41]).features.map(h => h.id), [1, 2]); // Constant paint still has two distinct features.
  const park = q([30, 30], { filter: ['==', ['get', 'label'], 'park'] }).features[0];
  assert.equal(park.layer.type, 'fill');
  assert.equal(park.geometry?.type, 'Polygon');
  assert.equal(park.geometry.coordinates.length, 2);
  assert.equal(q([98, 98]).features.length, 0);
  assert.equal(q([15, 64]).features[0].geometry?.type, 'MultiPolygon');
  assert.deepEqual(q().features.map(h => h.id), [1, 2, 3]);
  assert.deepEqual(q([[122, 80], [6, 52]]).features.map(h => h.id), [1, 3]);

  const globe: StyleSpecification = { ...style, projection: { type: 'globe' } };
  for (const rotatedStyle of [style, globe]) {
    const { map } = await present({ view: { ...camera, bearing: 32 }, style: rotatedStyle });
    assert.equal(map.queryRenderedFeatures(center).features.length, 0);
    assert.deepEqual(map.queryRenderedFeatures(map.project(ll(41, 41))!).features.map(h => h.id), [1, 2]);
    assert.equal(map.queryRenderedFeatures([[62, 62], [66, 66]]).features.length, 0);
    assert.equal(map.queryRenderedFeatures().features.length, 3);
  }
  assert.throws(() => q(center), /expired/);

  // Opaque fills have a separate pass. Keep style order relative to circles
  // and retain local IDs on a translated, transparent overlay.
  const overlay = { scope: 'selection', style: { sources: { g: source }, layers: [
    { ...area, paint: { 'fill-translate': [16, 0] as [number, number], 'fill-opacity': 0 } },
  ] } };
  const { map: mixed } = await present({ view: camera, overlays: [overlay], style: {
    ...style, sources: { g: source, point: { type: 'geojson', data: { type: 'Point', coordinates: ll(57, 41) } } },
    layers: [
      area, { id: 'dot', source: 'point', type: 'circle' },
      { ...area, id: 'hidden', layout: { visibility: 'none' } },
    ],
  } });
  const hits = mixed.queryRenderedFeatures([57, 41]).features;
  assert.deepEqual(hits.map(f => [f.scope, f.layer.type, f.id]), [
    ['selection', 'fill', 1], ['selection', 'fill', 2], [undefined, 'circle', undefined], [undefined, 'fill', 1],
  ]);
  assert.deepEqual(hits[0].geometry, park.geometry);
  assert.equal(mixed.queryRenderedFeatures([41, 41], { layers: [{ scope: 'selection', id: 'land' }] }).features.length, 0);
  assert.equal(mixed.queryRenderedFeatures([57, 41], { layers: ['land'] }).features.length, 1);

  // Opaque fills without antialiasing let us check pixel centers against the
  // rasterizer. Include clipped triangles near the horizon and rotated tiles.
  const views = [[0, 0, 0], [24, 0, 0], [0, 68, 0], [32, 72, 0], [60, 82, 0.5], [30, 0, 2.25], [37, -30, 2.5]];
  for (const mapStyle of [style, globe]) for (const [bearing, lon, zoom] of views) {
    const { map, pixels } = await present({
      style: mapStyle, view: { ...camera, center: [lon, 0], width: 192, height: 160, bearing, zoom, pixelRatio: 1 },
    });
    const hit = map.queryRenderedFeatures;
    for (let y = 0; y < 160; y += 2) for (let x = 0; x < 192; x += 2) {
      const visible = pixels[(y * 192 + x) * 4 + 3] !== 0;
      const picked = hit([x + 0.5, y + 0.5]).features.length > 0;
      if (picked !== visible) assert.fail(JSON.stringify({ projection: mapStyle.projection, bearing, lon, zoom, x, y, visible }));
    }
  }
  dispose();
  console.log('ok: fill queries, holes, multipolygons, mixed order, translation and unchanged pixels');
}

async function checkLines(create: CreateSession) {
  const { camera, ll, rect, present, dispose } = pathFixture(create);
  const source: StyleSpecification['sources'][string] = { type: 'geojson', data: { type: 'FeatureCollection', features: [
    { type: 'Feature', id: 1, properties: { rank: 2, name: 'street' }, geometry: {
      type: 'LineString', coordinates: [ll(24, 64), ll(96, 64), ll(96, 28)],
    } },
    { type: 'Feature', id: 2, properties: { rank: 1, name: 'trail' }, geometry: {
      type: 'MultiLineString', coordinates: [[ll(44, 36), ll(44, 76)], [ll(58, 92), ll(82, 92)]],
    } },
  ] } };
  type Line = Extract<StyleSpecification['layers'][number], { type: 'line' }>;
  const street: Line = {
    id: 'path', type: 'line', source: 'g',
    layout: { 'line-sort-key': ['get', 'rank'] },
    paint: { 'line-width': 6 },
  };
  const style: StyleSpecification = { version: 8, sources: { g: source }, layers: [street] };
  const { map } = await present({ view: camera, style });
  const q = map.queryRenderedFeatures;
  assert.deepEqual(q([44, 64]).features.map(h => h.id), [1, 2]);
  assert.equal(q([60, 66.99]).features.length, 1);
  assert.equal(q([60, 67]).features.length, 0); // Exact tangency.
  assert.equal(q([[70, 76], [60, 52]]).features.length, 1); // Crosses without containing vertices.
  assert.equal(q([[60, 67], [70, 76]]).features.length, 0);
  const first = q(center, { filter: ['==', ['get', 'name'], 'street'] }).features[0];
  assert.equal(first.layer.type, 'line');
  assert.equal(first.geometry?.type, 'LineString');
  assert.equal(q([70, 92]).features[0].geometry?.type, 'MultiLineString');
  assert.equal(q([51, 84]).features.length, 0); // No segment connecting separate paths.
  assert.deepEqual(q().features.map(h => h.id), [1, 2]);

  // As in GL JS, the query buffer stays round even on butt caps and miter joins.
  for (const [cap, join] of [['butt', 'miter'], ['round', 'round'], ['square', 'bevel']] as const) {
    const line: Line = { ...street, layout: { 'line-cap': cap, 'line-join': join } };
    const { map } = await present({ view: camera, style: { ...style, layers: [line] } });
    const hit = map.queryRenderedFeatures;
    assert.equal(hit([22, 64]).features.length, 1);
    assert.equal(hit([21, 64]).features.length, 0);
    assert.equal(hit([98, 66]).features.length, 1);
    assert.equal(hit([98.5, 66.5]).features.length, 0);
  }
  assert.throws(() => q(center), /expired/);

  // Change the same bucket from a thin stroke to a wide one and back.
  const stateful: StyleSpecification = { ...style, layers: [{
    ...street, paint: { 'line-width': ['case', ['boolean', ['feature-state', 'selected'], false], 24, 2] },
  }] };
  for (const selected of [false, true, false]) {
    const { map } = await present({
      view: camera, style: stateful, featureState: [{ source: 'g', id: 1, state: { selected } }],
    });
    assert.equal(map.queryRenderedFeatures([64, 73]).features.length, Number(selected));
    assert.deepEqual(map.queryRenderedFeatures([44, 64]).features.map(h => h.id), [1, 2]);
  }

  const shifted: Line = { ...street, paint: {
    'line-width': 3, 'line-gap-width': 4, 'line-offset': 8, 'line-translate': [0, 4], 'line-opacity': 0,
  } };
  const { map: overlay } = await present({
    view: camera, style, overlays: [{ scope: 'routes', style: { sources: { g: source }, layers: [shifted] } }],
  });
  const options = { layers: [{ scope: 'routes', id: 'path' }] };
  const shiftedHit = overlay.queryRenderedFeatures([64, 76], options).features[0];
  assert.equal(shiftedHit.scope, 'routes');
  assert.deepEqual(shiftedHit.geometry, first.geometry);
  assert.equal(overlay.queryRenderedFeatures([64, 80.99], options).features.length, 1);
  assert.equal(overlay.queryRenderedFeatures([64, 81], options).features.length, 0);
  assert.equal(overlay.queryRenderedFeatures(center, options).features.length, 0);

  // A viewport translation stays fixed as the line's offset rotates with the map.
  const anchored: StyleSpecification = {
    version: 8, sources: { g: { type: 'geojson', data: {
      type: 'Feature', properties: { stroke: 6 }, geometry: {
        type: 'LineString', coordinates: [[-21, 0], [0, 0], [0, 0], [21, 0]],
      },
    } } },
    layers: [{ id: 'path', source: 'g', type: 'line', paint: {
      'line-width': ['get', 'stroke'], 'line-translate-anchor': 'viewport', 'line-translate': [5, -9], 'line-offset': 4,
    } }],
  };
  for (const bearing of [-120, -85, -37, 0, 32, 90, 132]) for (const pixelRatio of [1, 1.5, 2]) {
    const { map } = await present({ style: anchored, view: { ...camera, margin: 13, bearing, pixelRatio } });
    const [x, y] = map.project([0, 0])!;
    const [x1, y1] = map.project([2, 0])!;
    const len = Math.hypot(x1 - x, y1 - y);
    for (const d of [-3.05, -2.95, 0, 2.95, 3.05]) {
      const px = x + 5 - (y1 - y) / len * (4 + d);
      const py = y - 9 + (x1 - x) / len * (4 + d);
      assert.equal(map.queryRenderedFeatures([px, py]).features.length, Number(Math.abs(d) < 3));
    }
  }

  const mixed: StyleSpecification = {
    ...style, sources: { ...style.sources,
      park: { type: 'geojson', data: { type: 'Polygon', coordinates: [rect(32, 32, 96, 96)] } },
      pin: { type: 'geojson', data: { type: 'Point', coordinates: [0, 0] } },
    },
    layers: [
      { id: 'land', source: 'park', type: 'fill' },
      { ...street, paint: { 'line-dasharray': [1, 8], 'line-width': 4 } },
      { id: 'pin', source: 'pin', type: 'circle' },
      { ...street, id: 'hidden', layout: { visibility: 'none' } },
      { ...street, id: 'border', source: 'park', layout: {} },
    ],
  };
  for (const type of ['mercator', 'globe'] as const) {
    const { map } = await present({ view: { ...camera, bearing: 32 }, style: { ...mixed, projection: { type } } });
    assert.deepEqual(map.queryRenderedFeatures(center).features.map(h => h.layer.type), ['circle', 'line', 'fill']);
    const border = map.queryRenderedFeatures(map.project(ll(32, 32))!, { layers: ['border'] }).features[0];
    assert.equal(border.geometry?.type, 'Polygon');
    assert.equal(border.layer.type, 'line');
  }
  dispose();
  console.log('ok: line queries, widths, offsets, endpoints, joins, cached state, scopes and mixed order');
}

// Source feature queries and cluster inspection (Wasm and Node).
async function checkSourceAndClusterQueries(create: CreateSession) {
  const unqueryable = create({ queryable: false });
  await unqueryable.submit({
    view,
    style: {
      version: 8,
      sources: { pts: { type: 'geojson', data: { type: 'Point', coordinates: [0, 0] } } },
      layers: [{ id: 'dots', type: 'circle', source: 'pts' }],
    },
  });
  const f = (await unqueryable.render())!;
  unqueryable.present(f, () => {});
  const mapOff = unqueryable.presented.getSnapshot()!;
  assert.throws(() => mapOff.querySourceFeatures('pts'), /queryable/);
  assert.throws(() => mapOff.getClusterExpansionZoom('pts', 1), /queryable/);
  assert.throws(() => mapOff.getClusterChildren('pts', 1), /queryable/);
  assert.throws(() => mapOff.getClusterLeaves('pts', 1), /queryable/);
  unqueryable.dispose();

  const session = create({ queryable: true, cache: { ttlMs: 0 } });
  const present = async (input: MapSnapshot) => {
    const frame = await render(session, input);
    assert.equal(session.present(frame, () => {}), true);
    return { frame, map: session.presented.getSnapshot()! };
  };
  const dispose = () => session.dispose();
  const baseClusters = {
    type: 'geojson' as const,
    cluster: true,
    clusterMaxZoom: 14,
    clusterRadius: 50,
    clusterProperties: { total: ['+', ['get', 'weight']] },
    data: {
      type: 'FeatureCollection' as const,
      features: [
        { type: 'Feature' as const, id: 1, properties: { weight: 2, tag: 'a' }, geometry: { type: 'Point' as const, coordinates: [0, 0] } },
        { type: 'Feature' as const, id: 2, properties: { weight: 3, tag: 'b' }, geometry: { type: 'Point' as const, coordinates: [0.01, 0] } },
        { type: 'Feature' as const, id: 3, properties: { weight: 5, tag: 'c' }, geometry: { type: 'Point' as const, coordinates: [1, 0] } },
      ],
    },
  };
  const overlayPts = {
    type: 'geojson' as const,
    data: {
      type: 'FeatureCollection' as const,
      features: [
        { type: 'Feature' as const, id: 10, properties: { visible: false }, geometry: { type: 'Point' as const, coordinates: [0, 0] } },
        { type: 'Feature' as const, id: 11, properties: { visible: true }, geometry: { type: 'Point' as const, coordinates: [5, 0] } },
      ],
    },
  };
  const { map: first } = await present({
    view: { center: [0, 0], zoom: 0, width: 128, height: 128 },
    style: {
      version: 8,
      sources: { clusters: baseClusters },
      layers: [{ id: 'c', type: 'circle', source: 'clusters', layout: { visibility: 'none' } }],
    },
    overlays: [{
      scope: 'search',
      style: {
        sources: {
          clusters: {
            type: 'geojson',
            cluster: true,
            clusterMaxZoom: 14,
            clusterRadius: 50,
            data: {
              type: 'FeatureCollection',
              features: [
                { type: 'Feature', id: 21, properties: { label: 'ov-1' }, geometry: { type: 'Point', coordinates: [10, 0] } },
                { type: 'Feature', id: 22, properties: { label: 'ov-2' }, geometry: { type: 'Point', coordinates: [10.01, 0] } },
              ],
            },
          },
          pts: overlayPts,
        },
        layers: [{ id: 'dots', type: 'circle', source: 'pts', filter: ['==', ['get', 'visible'], true] }],
      },
    }],
  });

  // Hidden base layer yields no rendered hits, yet querySourceFeatures returns the cluster.
  assert.equal(first.queryRenderedFeatures(undefined, { layers: ['c'] }).features.length, 0);
  const srcBase = first.querySourceFeatures('clusters');
  assert.equal(srcBase.revision, first.revision);
  assert.equal(srcBase.sequence, first.sequence);
  assert.equal(srcBase.features.length, 1);
  assert.equal(srcBase.features[0].scope, undefined);
  assert.equal(srcBase.features[0].source, 'clusters');
  assert.equal(srcBase.features[0].properties.point_count, 3);
  assert.equal(srcBase.features[0].properties.total, 10);
  assert.equal(typeof srcBase.features[0].key, 'string');

  const clusterId = Number(srcBase.features[0].properties.cluster_id);
  const expZoom = first.getClusterExpansionZoom('clusters', clusterId);
  assert.ok(Number.isInteger(expZoom) && expZoom > 0 && expZoom <= 15);
  const children = first.getClusterChildren('clusters', clusterId);
  assert.equal(children.length, 2);
  assert.ok(children.every(c => c.scope === undefined && c.source === 'clusters' && c.geometry.type === 'Point'));
  const allLeaves = first.getClusterLeaves('clusters', clusterId, { limit: Infinity });
  assert.equal(allLeaves.length, 3);
  const page = first.getClusterLeaves('clusters', clusterId, { limit: 2, offset: 1 });
  assert.deepEqual(page.map(f => f.id), allLeaves.slice(1, 3).map(f => f.id));

  // Overlay source queries and cluster inspection resolve scope and local source IDs.
  const srcOverlayPts = first.querySourceFeatures({ scope: 'search', id: 'pts' });
  assert.equal(srcOverlayPts.features.length, 2);
  assert.ok(srcOverlayPts.features.every(f => f.scope === 'search' && f.source === 'pts'));
  const filteredOverlay = first.querySourceFeatures({ scope: 'search', id: 'pts' }, { filter: ['==', ['get', 'visible'], false] });
  assert.deepEqual(filteredOverlay.features.map(f => f.id), [10]);

  const srcOverlayClusters = first.querySourceFeatures({ scope: 'search', id: 'clusters' });
  assert.equal(srcOverlayClusters.features.length, 1);
  assert.equal(srcOverlayClusters.features[0].scope, 'search');
  assert.equal(srcOverlayClusters.features[0].source, 'clusters');
  const ovClusterId = Number(srcOverlayClusters.features[0].properties.cluster_id);
  const ovLeaves = first.getClusterLeaves({ scope: 'search', id: 'clusters' }, ovClusterId);
  assert.equal(ovLeaves.length, 2);
  assert.ok(ovLeaves.every(f => f.scope === 'search' && f.source === 'clusters'));

  // Validation and error handling.
  assert.throws(() => first.getClusterExpansionZoom({ scope: 'search', id: 'pts' }, clusterId), /not a clustered/);
  assert.throws(() => first.getClusterChildren('clusters', 999999), /No cluster/);
  assert.throws(() => first.getClusterLeaves('clusters', clusterId, { limit: -1 }), RangeError);
  assert.throws(() => first.getClusterLeaves('clusters', clusterId, { offset: 1.5 }), RangeError);
  assert.throws(() => first.getClusterExpansionZoom('clusters', 1.5), TypeError);

  // Presenting a new frame retires the previous frame's source and cluster queries.
  await present({
    view: { center: [0, 0], zoom: 0, width: 128, height: 128 },
    style: { version: 8, sources: {}, layers: [] },
  });
  assert.throws(() => first.querySourceFeatures('clusters'), /expired/);
  assert.throws(() => first.getClusterExpansionZoom('clusters', clusterId), /expired/);
  assert.throws(() => first.getClusterChildren('clusters', clusterId), /expired/);
  assert.throws(() => first.getClusterLeaves('clusters', clusterId), /expired/);
  dispose();
  console.log('ok: source feature queries and cluster inspection');
}
