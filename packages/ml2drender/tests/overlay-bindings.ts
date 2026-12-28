import assert from 'node:assert/strict';
import type { InitOptions, MapOverlay, MapSession, MapSnapshot, SnapshotOptions, StyleSpecification, View } from '../src/index.ts';
import { composeStyle } from '../src/overlays.ts';
import { capture, planEdits } from '../src/snapshot.ts';

const view: View = { center: [0, 0], zoom: 2, width: 32, height: 32 };
const red = [255, 0, 0, 255];
const green = [0, 255, 0, 255];
const blue = [0, 0, 255, 255];
const black = [0, 0, 0, 255];
const clear = [0, 0, 0, 0];

async function centerPixel(session: MapSession) {
  const frame = await session.render();
  assert.ok(frame);
  const { data, width, height } = frame.image;
  const i = (width * (height / 2) + width / 2) * 4;
  return [...data.subarray(i, i + 4)];
}

function baseWithPoint(sourceId = 'places', attribution = '© base'): StyleSpecification {
  return {
    version: 8,
    sources: {
      [sourceId]: {
        type: 'geojson',
        attribution,
        data: {
          type: 'Feature',
          id: 7,
          properties: { kind: 'station' },
          geometry: { type: 'Point', coordinates: [0, 0] },
        },
      },
    },
    layers: [
      { id: 'land', type: 'background', paint: { 'background-color': '#000000' } },
      { id: 'base-dots', type: 'circle', source: sourceId, paint: { 'circle-color': '#ff0000', 'circle-radius': 8 } },
    ],
  };
}

function bgOnly(layers: [string, string][]): StyleSpecification {
  return {
    version: 8,
    sources: {},
    layers: layers.map(([id, color]) => ({ id, type: 'background', paint: { 'background-color': color } })),
  };
}

/** Verify named drawing slots and incremental layer-move planning across basemap swaps. */
async function checkSlots(create: (options?: InitOptions & SnapshotOptions) => MapSession) {
  // 1. Structural sharing & minimal move-layer edits when a slot target changes.
  const base = bgOnly([['bottom', '#000000'], ['mid', '#00ff00'], ['top', '#0000ff']]);
  const redOverlay: MapOverlay = { scope: 'fill', slot: 'below-labels', style: bgOnly([['tint', '#ff0000']]) };
  const s1 = capture({ view, style: base, slots: { 'below-labels': 'top' }, overlays: [redOverlay] }) as MapSnapshot;
  const c1 = composeStyle(s1).style;
  const s2 = capture({ view, style: base, slots: { 'below-labels': 'mid' }, overlays: [redOverlay] }, s1) as MapSnapshot;
  const c2 = composeStyle(s2, c1).style;
  assert.deepEqual(planEdits(c1, c2)!.map(e => e.type), ['move-layer']);

  // 2. End-to-end rendering across slot targets, candidate fallback arrays, basemap swaps, and missing slots.
  const session = create();
  try {
    const a: MapOverlay = { scope: 'a', slot: 'below-labels', style: bgOnly([['bg', '#ff0000']]) };
    const b: MapOverlay = { scope: 'b', slot: 'below-labels', style: bgOnly([['bg', '#00ff00']]) };
    const basemapA = bgOnly([['land', '#000000'], ['labels-a', '#0000ff']]);
    const basemapB = bgOnly([['land', '#000000'], ['labels-b', '#0000ff']]);

    // Slot places overlays before `labels-a`, so blue `labels-a` paints on top.
    assert.equal((await session.submit({
      view, style: basemapA, slots: { 'below-labels': 'labels-a' }, overlays: [a, b],
    })).status, 'applied');
    assert.deepEqual(await centerPixel(session), blue);

    // Candidate array picks the first existing base layer ID (`labels-b` on basemap B).
    assert.equal((await session.submit({
      view, style: basemapB, slots: { 'below-labels': ['labels-a', 'labels-b'] }, overlays: [a, b],
    })).status, 'applied');
    assert.deepEqual(await centerPixel(session), blue);

    // When the slot target is absent, overlays append in declaration order (`b` green on top of `a` red).
    assert.equal((await session.submit({
      view, style: basemapB, slots: { 'below-labels': 'labels-a' }, overlays: [a, b],
    })).status, 'applied');
    assert.deepEqual(await centerPixel(session), green);

    // Omitting `slots` also falls back to appending in declaration order (`a` on top when reordered).
    assert.equal((await session.submit({
      view, style: basemapB, overlays: [b, a],
    })).status, 'applied');
    assert.deepEqual(await centerPixel(session), red);

    // Restoring the slot returns overlays under `labels-b`.
    assert.equal((await session.submit({
      view, style: basemapB, slots: { 'below-labels': 'labels-b' }, overlays: [b, a],
    })).status, 'applied');
    assert.deepEqual(await centerPixel(session), blue);

    // Empty slots normalizes identically to omitted slots.
    assert.equal((await session.submit({ view, style: basemapA })).status, 'applied');
    assert.equal((await session.submit({ view, style: basemapA, slots: {} })).status, 'unchanged');

    // Validation rejects malformed slots and slot + beforeId conflicts atomically.
    for (const bad of [
      { view, style: basemapA, slots: [] as unknown as MapSnapshot['slots'] },
      { view, style: basemapA, slots: { '': 'land' } },
      { view, style: basemapA, slots: { x: '' } },
      { view, style: basemapA, slots: { x: [] } },
      { view, style: basemapA, slots: { x: ['land', ''] } },
      { view, style: basemapA, overlays: [{ ...a, slot: '' }] },
      { view, style: basemapA, overlays: [{ ...a, beforeId: 'land' }] },
    ]) {
      const outcome = await session.submit(bad);
      assert.equal(outcome.status, 'rejected', JSON.stringify(bad));
    }
    assert.deepEqual(await centerPixel(session), blue);
  } finally {
    session.dispose();
  }
}

/** Verify read-only explicit base-source references from overlays, suspension, queries, and validation. */
async function checkBaseSources(create: (options?: InitOptions & SnapshotOptions) => MapSession) {
  const session = create({ queryable: true });
  try {
    const highlightLayer: StyleSpecification['layers'][number] = {
      id: 'hl',
      type: 'circle',
      source: 'places',
      paint: {
        'circle-color': ['case', ['boolean', ['feature-state', 'selected'], false], '#0000ff', '#00ff00'],
        'circle-radius': 8,
      },
    };
    const highlight: MapOverlay = {
      scope: 'highlight',
      baseSources: ['places'],
      style: {
        sources: {},
        layers: [highlightLayer],
      },
    };

    // 1. Overlay reads base source geometry, properties, and base feature-state.
    const first = await session.submit({ view, style: baseWithPoint(), overlays: [highlight] });
    assert.equal(first.status, 'applied');
    assert.deepEqual(first.diagnostics, []);
    const f1 = (await session.render())!;
    assert.deepEqual(await centerPixel(session), green);
    assert.deepEqual(f1.image.attributions, [{ source: 'places', html: '© base' }]);
    assert.ok(session.present(f1, () => {}));
    const hits = session.presented.getSnapshot()!.queryRenderedFeatures([16, 16], {
      layers: [{ scope: 'highlight', id: 'hl' }],
    });
    assert.equal(hits.features.length, 1);
    assert.equal(hits.features[0].scope, 'highlight');
    assert.equal(hits.features[0].layer.id, 'hl');
    assert.equal(hits.features[0].source, 'places');
    assert.equal(hits.features[0].properties.kind, 'station');

    // Base feature-state propagates to overlay layers reading the base source;
    // overlay feature-state stays scoped and cannot mutate base source state.
    assert.equal((await session.submit({
      view,
      style: baseWithPoint(),
      featureState: [{ source: 'places', id: 7, state: { selected: true } }],
      overlays: [highlight],
    })).status, 'applied');
    assert.deepEqual(await centerPixel(session), blue);

    assert.equal((await session.submit({
      view,
      style: baseWithPoint(),
      overlays: [{ ...highlight, featureState: [{ source: 'places', id: 7, state: { selected: true } }] }],
    })).status, 'applied');
    assert.deepEqual(await centerPixel(session), green);

    // 2. Switching to a base style without `places` suspends both direct and ref layers cleanly,
    //    and restoring `places` brings them back.
    const withRef: MapOverlay = {
      scope: 'highlight',
      baseSources: ['places'],
      style: {
        sources: {},
        layers: [
          highlightLayer,
          { id: 'hl-ref', ref: 'hl', paint: { 'circle-color': '#0000ff', 'circle-radius': 8 } } as never,
        ],
      },
    };
    const missing = await session.submit({ view, style: bgOnly([['land', '#000000']]), overlays: [withRef] });
    assert.equal(missing.status, 'applied');
    assert.deepEqual(missing.diagnostics.map(d => d.path), [
      'overlays[0].style.layers[0].source',
      'overlays[0].style.layers[1].ref',
    ]);
    assert.deepEqual(await centerPixel(session), black);

    const restored = await session.submit({ view, style: baseWithPoint(), overlays: [withRef] });
    assert.equal(restored.status, 'applied');
    assert.deepEqual(restored.diagnostics, []);
    assert.deepEqual(await centerPixel(session), blue);

    // 3. Reusing the exact same layer object while toggling baseSources updates its binding cleanly.
    const noBinding = await session.submit({
      view,
      style: baseWithPoint(),
      overlays: [{ scope: 'highlight', style: { sources: {}, layers: [highlightLayer] } }],
    });
    assert.equal(noBinding.status, 'applied');
    assert.deepEqual(noBinding.diagnostics.map(d => d.path), ['overlays[0].style.layers[0].source']);
    assert.deepEqual(await centerPixel(session), red);

    const rebound = await session.submit({ view, style: baseWithPoint(), overlays: [highlight] });
    assert.equal(rebound.status, 'applied');
    assert.deepEqual(rebound.diagnostics, []);
    assert.deepEqual(await centerPixel(session), green);

    // 4. Escaped `@`-prefixed base source IDs resolve cleanly too.
    const escapedId = '@["highlight","places"]';
    const escapedOverlay: MapOverlay = {
      scope: 'highlight',
      baseSources: [escapedId],
      style: {
        sources: {},
        layers: [{ id: 'hl', type: 'circle', source: escapedId, paint: { 'circle-color': '#00ff00', 'circle-radius': 8 } }],
      },
    };
    assert.equal((await session.submit({ view, style: baseWithPoint(escapedId), overlays: [escapedOverlay] })).status, 'applied');
    assert.deepEqual(await centerPixel(session), green);

    // 5. Validation rejects malformed baseSources, local/base collisions, and incompatible base source types.
    const badOverlays: MapOverlay[] = [
      { ...highlight, baseSources: 'places' as unknown as readonly string[] },
      { ...highlight, baseSources: [''] },
      { ...highlight, baseSources: ['places', 'places'] },
      {
        scope: 'highlight',
        baseSources: ['places'],
        style: {
          sources: { places: { type: 'geojson', data: { type: 'FeatureCollection', features: [] } } },
          layers: [highlightLayer],
        },
      },
    ];
    for (const bad of badOverlays) {
      const outcome = await session.submit({ view, style: baseWithPoint(), overlays: [bad] });
      assert.equal(outcome.status, 'rejected');
      assert.equal(outcome.diagnostics[0].path, 'overlays[0].baseSources');
    }

    // Swapping the borrowed base source to an incompatible type (raster) rejects at overlays[0].style.
    const rasterBase: StyleSpecification = {
      version: 8,
      sources: { places: { type: 'raster', tiles: ['test://r/{z}/{x}/{y}'] } },
      layers: [{ id: 'land', type: 'background', paint: { 'background-color': '#000000' } }],
    };
    const incompatible = await session.submit({ view, style: rasterBase, overlays: [highlight] });
    assert.equal(incompatible.status, 'rejected');
    assert.equal(incompatible.diagnostics[0].path, 'overlays[0].style');
    assert.deepEqual(await centerPixel(session), green);

    // Adding an incompatible base source incrementally while the overlay was suspended also rejects cleanly.
    const suspended = await session.submit({ view, style: bgOnly([['land', '#000000']]), overlays: [highlight] });
    assert.equal(suspended.status, 'applied');
    assert.equal(suspended.diagnostics.length, 1);
    const badAdd = await session.submit({ view, style: rasterBase, overlays: [highlight] });
    assert.equal(badAdd.status, 'rejected');
    assert.equal(badAdd.diagnostics[0].path, 'overlays[0].style');
    assert.deepEqual(await centerPixel(session), black);
  } finally {
    session.dispose();
  }
}

export async function checkOverlayBindings(create: (options?: InitOptions & SnapshotOptions) => MapSession) {
  await checkSlots(create);
  await checkBaseSources(create);
  console.log('ok: named overlay slots and explicit read-only baseSources');
}
