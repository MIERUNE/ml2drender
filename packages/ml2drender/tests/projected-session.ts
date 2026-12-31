import assert from 'node:assert/strict';
import type { BaseMapRenderer } from '../src/api.ts';
import type { MapSession, StyleSpecification, View, WorkerMapSession } from '../src/index.ts';

const marker: [number, number] = [11, 50.5];
const dots = (coordinates: [number, number]): StyleSpecification => ({
  version: 8,
  sources: { p: { type: 'geojson', data: {
    type: 'Feature', id: 17, properties: {}, geometry: { type: 'Point', coordinates },
  } } },
  layers: [{ id: 'c', type: 'circle', source: 'p', paint: { 'circle-radius': 5 } }],
});
const style = dots(marker);
const datum = { ellipsoid: { semi_major_axis: 6378137, inverse_flattening: 298.257223563 } };
const crs = {
  projjson: { type: 'GeographicCRS', datum },
  tileMatrixSet: { origin: [-180, 90] as [number, number], extentAtZoom0: 360 },
};
const view: View = { center: [10, 50], zoom: 5, width: 253, height: 181, pixelRatio: 1.25, bearing: 37, margin: 8 };

function close(actual: number[] | null, expected: number[]) {
  assert.ok(actual && expected.every((v, i) => Math.abs(actual[i] - v) < 1e-7), JSON.stringify({ actual, expected }));
}

/** Compare each session to the independent image API and check picking on the displayed frame. */
export async function checkProjectedSession(
  session: MapSession | WorkerMapSession, init: (style: StyleSpecification) => Promise<BaseMapRenderer>,
) {
  const renderer = await init(style);
  try {
    const mutable = structuredClone(crs);
    const submission = session.submit({ style, crs: mutable, view });
    mutable.tileMatrixSet.extentAtZoom0 = 180;
    assert.equal((await submission).status, 'applied');
    assert.equal((await session.submit({ style, crs, view })).status, 'unchanged');
    const frame = (await session.render())!;
    assert.deepEqual(frame.image.data, (await renderer.projected(crs).renderView(view)).data);
    assert.ok(session.presentFrame(frame, () => {}));
    const first = session.presented.getSnapshot()!;
    const point = first.project(marker)!;
    close(first.unproject(point), marker);
    close(first.project(view.center), [126.5, 90.5]);
    const x = Math.floor(point[0] * frame.width / view.width);
    const y = Math.floor(point[1] * frame.height / view.height);
    assert.equal(frame.image.data[4 * (y * frame.width + x) + 3], 255);
    assert.deepEqual((await first.queryRenderedFeatures(point)).features.map(f => f.id), [17]);
    assert.deepEqual((await first.queryRenderedFeatures([126.5, 90.5])).features, []);

    const moved = { ...view, center: marker, bearing: 0, zoom: 5.5 };
    assert.equal((await session.submitView(moved)).status, 'applied');
    const second = (await session.render(undefined, { maxPixelRatio: 1, panOrigin: view }))!;
    assert.deepEqual(second.image.data, (await renderer.projected(crs).renderView({ ...moved, pixelRatio: 1 })).data);
    close(first.project(marker), point);
    assert.ok(session.presentFrame(second, () => {}));
    const map = session.presented.getSnapshot()!;
    close(map.project(marker), [126.5, 90.5]);
    close(map.project([12, 50.5]), [126.5 + 512 * 2 ** moved.zoom / 360, 90.5]);
    assert.deepEqual((await map.queryRenderedFeatures([126.5, 90.5])).features.map(f => f.id), [17]);

    const ortho = {
      projjson: {
        type: 'ProjectedCRS', base_crs: { datum },
        conversion: { method: { name: 'Orthographic' }, parameters: [
          { name: 'Latitude of natural origin', value: 50 },
          { name: 'Longitude of natural origin', value: 10 },
        ] },
      },
      tileMatrixSet: { origin: [-2e7, 2e7] as [number, number], extentAtZoom0: 4e7 },
    };
    assert.equal((await session.submit({ style, crs: ortho, view })).status, 'applied');
    const back: [number, number] = [-170, -50];
    // While the worker is drawing, an invalid center must not replace the last good pan.
    const drawing = session.render();
    const valid = session.submitView({ ...view, zoom: 5.25 });
    const invalid = session.submitView({ ...view, center: back });
    await drawing;
    assert.equal((await valid).status, 'applied');
    assert.equal((await invalid).status, 'rejected');
    assert.equal((await session.submit({ style, crs: { projjson: crs.projjson }, view })).status, 'rejected');
    assert.equal((await session.submit({ style, crs: { ...crs, projjson: {} }, view })).status, 'rejected');
    const third = (await session.render())!;
    assert.deepEqual(third.image.data, (await renderer.projected(ortho).renderView({ ...view, zoom: 5.25 })).data);
    assert.ok(session.presentFrame(third, () => {}));
    const globe = session.presented.getSnapshot()!;
    assert.equal(globe.project(back), null);
    assert.equal(globe.unproject([1e9, 1e9]), null);
    const projected = globe.project(marker)!;
    close(globe.unproject(projected), marker);
    assert.deepEqual((await globe.queryRenderedFeatures(projected)).features.map(f => f.id), [17]);

    // Move the feature to the displayed center. Queries follow presentation, not submission.
    const edited = dots(view.center);
    assert.equal((await session.submit({ style: edited, view, crs: ortho })).status, 'applied');
    const updated = (await session.render())!;
    assert.deepEqual((await globe.queryRenderedFeatures(projected)).features.map(f => f.id), [17]);
    assert.ok(session.presentFrame(updated, () => {}));
    const after = session.presented.getSnapshot()!;
    assert.deepEqual((await after.queryRenderedFeatures(after.project(marker)!)).features, []);
    assert.deepEqual((await after.queryRenderedFeatures([126.5, 90.5])).features.map(f => f.id), [17]);

    assert.equal((await session.submit({ style, view, crs: ortho })).status, 'applied');
    assert.equal((await session.submit({ style, view })).status, 'applied');
    const flat = (await session.render())!;
    assert.deepEqual(flat.image.data, (await renderer.renderView(view)).data);
    assert.ok(session.presentFrame(flat, () => {}));
    assert.notDeepEqual(session.presented.getSnapshot()!.project(marker), point);
    close(first.project(marker), point);
  } finally {
    renderer.dispose();
    session.dispose();
  }
}
