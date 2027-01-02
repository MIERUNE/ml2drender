import assert from 'node:assert/strict';
import type { BaseMapRenderer } from '../src/api.ts';
import type { MapSession, MapSnapshot, ProjectedBatch, ProjectedFeature, StyleSpecification, View } from '../src/index.ts';
import type { WorkerMapSession } from '../src/browser-entry.ts';

type Init = (style: StyleSpecification) => Promise<BaseMapRenderer>;

export async function checkBatches(session: MapSession | WorkerMapSession, projjson: object, init?: Init) {
  const crs = { projjson, tileMatrixSet: { origin: [-2097152, 2097152] as [number, number], extentAtZoom0: 4194304 } };
  const view: View = { center: [139.7667, 35.6824], zoom: 16, width: 512, height: 320, pixelRatio: 1.25, bearing: 23 };
  const style: StyleSpecification = {
    version: 8, sources: { lots: { type: 'geojson', tolerance: 0, data: { type: 'FeatureCollection', features: [] } } },
    layers: [
      { id: 'lots', source: 'lots', type: 'fill', paint: { 'fill-color': '#369' } },
      { id: 'edge', source: 'lots', type: 'line', paint: { 'line-width': 2 } },
    ],
  };
  const shared: [number, number] = [-6032.123456789, -35230.987654321];
  function parcelFeatures(xy: [number, number]): ProjectedFeature[] {
    return [2, 1].map(id => {
      const x = shared[0] + (id === 1 ? -15 : 15);
      return {
        type: 'Feature', id, properties: {}, geometry: {
          type: 'Polygon', coordinates: [
            [xy, [x, shared[1] + 10], [x, shared[1] - 10], [shared[0], shared[1] - 10], xy],
          ],
        },
      };
    });
  }
  function snapshot(revision: number, xy: [number, number], baseRevision?: number): MapSnapshot {
    return { style, crs, view, batches: { lots: { revision, baseRevision, features: parcelFeatures(xy) } } };
  }
  const show = async () => {
    const frame = (await session.render())!;
    assert.ok(session.presentFrame(frame, () => {}));
    return { frame, map: session.presented.getSnapshot()! };
  };

  // Batches require a snapshot CRS.
  assert.equal((await session.submit({
    style, view, batches: { lots: { revision: 1, features: parcelFeatures(shared) } },
  })).status, 'rejected');

  const mutable: [number, number] = [...shared];
  const first = session.submit(snapshot(1, mutable));
  mutable[0] += 1;
  assert.equal((await first).status, 'applied');
  const { frame: firstFrame, map: a } = await show();
  const pixel = a.crsToScreen(shared)!;
  const candidates = await a.nearestVertices(pixel);
  assert.deepEqual(candidates.map(c => [c.id, c.revision, c.path, c.vertex, c.xy, c.distance]), [
    [1, 1, 0, 0, shared, 0], [2, 1, 0, 0, shared, 0],
  ]);
  candidates[0].xy[0] = 0;
  assert.deepEqual((await a.nearestVertices(pixel, { sources: ['lots'], exclude: [2] }))[0].xy, shared);
  assert.deepEqual(await a.nearestVertices([pixel[0] + 4, pixel[1] + 4], { radius: 5 }), []);
  await assert.rejects(async () => a.nearestVertices(pixel, { sources: ['unknown'] }), /projected batches/);
  await assert.rejects(async () => a.nearestVertices(pixel, { radius: -1 }), /radius/);

  // MapRenderer.projected(crs) draws the exact same f64 batch directly (including at 600 dpi and detach).
  if (init) {
    const renderer = await init(style);
    try {
      const projected = renderer.projected(crs);
      const batch: ProjectedBatch = { revision: 1, features: parcelFeatures(shared) };
      const direct = await projected.renderView(view, { batches: { lots: batch } });
      if (firstFrame.renderer === 'cpu') {
        assert.deepEqual(direct.data, firstFrame.image.data, 'MapRenderer direct batch must match MapSession');
      }
      const png = await projected.renderEncoded(view, 'png', { batches: { lots: batch } });
      assert.deepEqual(png, await direct.toPng(), 'renderEncoded with batches must match renderView.toPng');
      // Reusing the same renderer without batches detaches the batch cleanly.
      const detached = await projected.renderView(view);
      assert.ok(detached.data.every(v => v === 0), 'omitting batches must detach prior batch on reused renderer');
      // Re-attaching with moved coordinates renders the moved geometry directly.
      const movedBatch: ProjectedBatch = { revision: 2, features: parcelFeatures([shared[0] + 3.125, shared[1] + 2.0625]) };
      const movedDirect = await projected.renderView(view, { batches: { lots: movedBatch } });
      assert.notDeepEqual(movedDirect.data, direct.data);
      // Unsupported paint on a batch source fails explicitly rather than silently dropping the layer.
      const dashed = await init({
        ...style,
        layers: [{ id: 'edge', source: 'lots', type: 'line', paint: { 'line-width': 2, 'line-dasharray': [2, 2] } }],
      });
      try {
        await assert.rejects(
          dashed.projected(crs).renderView(view, { batches: { lots: batch } }),
          /untiled features/,
        );
      } finally {
        dashed.dispose();
      }
    } finally {
      renderer.dispose();
    }
  }

  const moved: [number, number] = [shared[0] + 3.125, shared[1] + 2.0625];
  assert.equal((await session.submit(snapshot(2, moved, 1))).status, 'applied');
  const next = (await session.render())!;
  assert.equal((await a.nearestVertices(pixel))[0].revision, 1);
  assert.ok(session.presentFrame(next, () => {}));
  await assert.rejects(async () => a.nearestVertices(pixel), /expired|active/);
  const b = session.presented.getSnapshot()!;
  assert.deepEqual(await b.nearestVertices(pixel), []);
  assert.deepEqual((await b.nearestVertices(b.crsToScreen(moved)!)).map(c => c.revision), [2, 2]);
  assert.equal((await session.submit(snapshot(3, shared, 1))).status, 'rejected');
  assert.equal((await session.submit(snapshot(2, shared))).status, 'rejected');
  assert.equal((await session.submitView({ ...view, bearing: 0 })).status, 'applied');
  const { map: c } = await show();
  assert.deepEqual((await c.nearestVertices(c.crsToScreen(moved)!)).map(v => v.xy), [moved, moved]);
  const filtered = snapshot(2, moved, 1);
  filtered.style = {
    ...style, layers: [
      { id: 'lots', source: 'lots', type: 'fill', filter: ['==', ['id'], 1] },
    ],
  };
  assert.equal((await session.submit(filtered)).status, 'applied');
  const { map: visible } = await show();
  assert.deepEqual((await visible.nearestVertices(visible.crsToScreen(moved)!)).map(v => v.id), [1]);

  const line: ProjectedFeature = {
    type: 'Feature', id: 'road', properties: null,
    geometry: {
      type: 'MultiLineString', coordinates: [
        [[shared[0] + 7, shared[1]], [shared[0] + 8, shared[1]]],
        [shared, moved],
      ],
    },
  };
  const batch = { revision: 3, baseRevision: 2 };
  const submit = (features: ProjectedFeature[]) =>
    session.submit({ style, crs, view, batches: { lots: { ...batch, features } } });
  assert.equal((await submit([line, line])).status, 'rejected');
  assert.equal((await submit([line])).status, 'applied');
  const { map: road } = await show();
  assert.deepEqual((await road.nearestVertices(road.crsToScreen(moved)!))
    .map(v => [v.id, v.path, v.vertex]), [['road', 1, 1]]);

  // Cross a chunk boundary, then compare a sparse edit with a full scan
  // of the original vertices under different cameras.
  const lines: ProjectedFeature[] = Array.from({ length: 513 }, (_, id) => {
    const x = shared[0] + (id % 27 - 13) * 1.5;
    const y = shared[1] + (Math.floor(id / 27) - 9) * 1.5;
    return { ...line, id, geometry: { type: 'LineString', coordinates: [[x, y], [x + 1, y]] } };
  });
  for (const [step, bearing] of [17, -48, 91].entries()) {
    if (step) lines[256] = { ...line, id: 256, geometry: { type: 'LineString', coordinates: [moved, shared] } };
    const lots = { revision: 4 + step, baseRevision: 3 + step, features: lines };
    const camera = { ...view, bearing, zoom: view.zoom - step / 2 };
    assert.equal((await session.submit({ style, crs, view: camera, batches: { lots } })).status, 'applied');
    const { map } = await show();
    const [x, y] = map.crsToScreen(shared)!;
    for (const dx of [-3, 0, 5]) {
      const expected: string[] = [];
      for (const { id, geometry } of lines) {
        assert.ok(geometry.type === 'LineString');
        geometry.coordinates.forEach((p, vertex) => {
          const [a, b] = map.crsToScreen(p)!;
          if (Math.hypot(a - x - dx, b - y) <= 8) expected.push(id + '/' + vertex);
        });
      }
      const actual = await map.nearestVertices([x + dx, y]);
      assert.deepEqual(actual.map(v => v.id + '/' + v.vertex).sort(), expected.sort());
    }
  }

  // Omitting batches detaches them on the live core so no stale features render or hit.
  assert.equal((await session.submit({ style, crs, view })).status, 'applied');
  const { frame: emptyFrame, map: empty } = await show();
  if (emptyFrame.renderer === 'cpu') {
    assert.ok(emptyFrame.image.data.every(v => v === 0), 'omitting batches must clear rendered batch pixels');
  }
  assert.deepEqual((await empty.queryRenderedFeatures()).features, []);
  await assert.rejects(async () => empty.nearestVertices(pixel), /projected batches/);

  // Switching from a projected batch directly to a Mercator view detaches cleanly without CRS mismatch errors.
  assert.equal((await session.submit(snapshot(10, shared))).status, 'applied');
  await show();
  assert.equal((await session.submit({ style, view })).status, 'applied');
  const { frame: mercatorFrame } = await show();
  if (mercatorFrame.renderer === 'cpu') {
    assert.ok(mercatorFrame.image.data.every(v => v === 0), 'Mercator view after projected batch must detach cleanly');
  }
}
