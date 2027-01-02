import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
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

const epsg = (code: number) =>
  JSON.parse(readFileSync(new URL(`../../../crates/epsg/data/${code}.json`, import.meta.url), 'utf8'));
type Init = (style: StyleSpecification) => Promise<BaseMapRenderer>;

/** A line beside its geometry is picked where it is drawn, until a frame below its `minzoom` is displayed. */
async function checkOffsetLine(session: MapSession | WorkerMapSession, init: Init) {
  const style: StyleSpecification = {
    version: 8,
    sources: { l: { type: 'geojson', data: {
      type: 'Feature', id: 5, properties: {}, geometry: { type: 'LineString', coordinates: [[5, 60], [15, 60]] },
    } } },
    layers: [{ id: 'l', type: 'line', source: 'l', minzoom: 3, paint: { 'line-width': 4, 'line-offset': 16 } }],
  };
  const view: View = { center: [10, 60], zoom: 3, width: 200, height: 100, pixelRatio: 1.5 };
  const renderer = await init(style);
  try {
    for (const projjson of [epsg(4326), crs.projjson]) {
      const grid = { ...crs, projjson };
      assert.equal((await session.submit({ style, crs: grid, view })).status, 'applied');
      const frame = (await session.render())!;
      assert.deepEqual(frame.image.data, (await renderer.projected(grid).renderView(view)).data);
      assert.ok(session.presentFrame(frame, () => {}));
      const ids = async (y: number) =>
        (await session.presented.getSnapshot()!.queryRenderedFeatures([100, y])).features.map(f => f.id);
      const alpha = (y: number) => frame.image.data[4 * (Math.floor(y * 1.5) * frame.width + 150) + 3];
      assert.deepEqual([await ids(66), await ids(169 / 3)], [[5], []]);
      assert.deepEqual([alpha(66), alpha(169 / 3)], [255, 0]);

      assert.equal((await session.submitView({ ...view, zoom: 2.99 })).status, 'applied');
      const hidden = (await session.render())!;
      assert.ok(hidden.image.data.every(v => v === 0));
      assert.deepEqual(await ids(66), [5]);
      assert.ok(session.presentFrame(hidden, () => {}));
      assert.deepEqual(await ids(66), []);
    }
  } finally {
    renderer.dispose();
  }
}

/** Neighboring tiles and sessions over the same squares agree on a layer that starts at their zoom. */
async function checkMinzoom(session: MapSession | WorkerMapSession, init: Init) {
  const style: StyleSpecification = {
    version: 8, sources: {},
    layers: [{ id: 'bg', type: 'background', minzoom: 14, paint: { 'background-color': '#ff0000' } }],
  };
  const renderer = await init(style);
  const half = 6378137 * Math.PI;
  const degrees = 180 / Math.PI;
  try {
    // The second grid is slightly coarser, so its z14 is below the layer's. Two hidden neighbors also agree
    // with each other, so check the expected color too.
    for (const [scale, alpha] of [[1, 255], [1.00000001, 0]]) {
      const extent = 2 * half * scale;
      const grid = {
        projjson: epsg(3857),
        tileMatrixSet: { origin: [-half * scale, half * scale] as [number, number], extentAtZoom0: extent },
      };
      for (const x of [1331, 1332]) {
        const tile = await renderer.projected(grid).renderTile({ z: 14, x, y: 6455, tileSize: 512 });
        const east = (x + 0.5) / 2 ** 14 * extent - half * scale;
        const north = half * scale - 6455.5 / 2 ** 14 * extent;
        const center: [number, number] = [
          east / 6378137 * degrees, Math.atan(Math.sinh(north / 6378137)) * degrees,
        ];
        const view: View = { center, zoom: 14, width: 512, height: 512 };
        assert.equal((await session.submit({ style, crs: grid, view })).status, 'applied');
        const frame = (await session.render())!;
        assert.equal(tile.data[3], alpha, `tile ${x} at ${scale}`);
        assert.deepEqual(frame.image.data, tile.data, `session over tile ${x} at ${scale}`);
      }
    }
  } finally {
    renderer.dispose();
  }
}

/** Plane coordinates in meters survive a way to the screen and back. */
async function checkPlane(session: MapSession | WorkerMapSession, renderer: BaseMapRenderer) {
  const plane = {
    projjson: epsg(6677), // Japan Plane Rectangular CS IX
    tileMatrixSet: { origin: [-2_000_000, 2_000_000] as [number, number], extentAtZoom0: 4_000_000 },
  };
  const { project } = renderer.projected(plane);
  for (const [zoom, bearing] of [[16, 0], [19.3, -52]]) {
    const camera: View = { center: [139.767, 35.681], zoom, width: 301, height: 200, pixelRatio: 1.5, bearing, margin: 4 };
    assert.equal((await session.submit({ style, crs: plane, view: camera })).status, 'applied');
    assert.ok(session.presentFrame((await session.render())!, () => {}));
    const map = session.presented.getSnapshot()!;
    const unit = plane.tileMatrixSet.extentAtZoom0 / 512 / 2 ** zoom;
    for (const point of [[150.5, 100], [0, 0], [300.25, 17], [-900, 4000]] as const) {
      const xy = map.toCrs(point)!;
      close(map.fromCrs(xy), [...point]);
      const expected = project(map.unproject(point)!)!;
      assert.ok(Math.hypot(xy[0] - expected[0], xy[1] - expected[1]) < 1e-6, JSON.stringify({ xy, expected }));
    }
    // Easting before northing, unlike the axes of this CRS.
    const corner: [number, number] = [-5992.873, -35361.604];
    const at = renderer.projected(plane).unproject(corner)!;
    assert.ok(at[0] < 139.8333 && at[1] > 35.6 && at[1] < 36, `${at}`);
    close(map.fromCrs(corner), map.project(at)!);
    const back = map.toCrs(map.fromCrs(corner)!)!;
    assert.ok(Math.hypot(back[0] - corner[0], back[1] - corner[1]) < 1e-8);
    // A pixel to the right is one unit along the turned axis.
    const [a, b] = [map.toCrs([150, 100])!, map.toCrs([151, 100])!];
    const turned = Math.atan2(b[1] - a[1], b[0] - a[0]) * 180 / Math.PI;
    // A frame has whole output pixels, here 452 for 301 * 1.5, so its pixels are not exactly square.
    assert.ok(Math.abs(Math.hypot(b[0] - a[0], b[1] - a[1]) / unit - 1) < 0.01);
    assert.ok(Math.abs(turned + bearing) < 0.2, `${turned} ${bearing}`);
    assert.equal(map.toCrs([NaN, 0]), null);
    assert.equal(map.fromCrs([0, Infinity]), null);
  }
}

/** Compare each session to the independent image API and check picking on the displayed frame. */
export async function checkProjectedSession(
  session: MapSession | WorkerMapSession, init: Init,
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
    // This CRS is in degrees.
    close(first.toCrs(point), marker);
    close(first.fromCrs(marker), point);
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
    assert.ok(globe.toCrs([1e9, 1e9]), 'the plane goes on where the Earth does not');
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
    assert.equal(session.presented.getSnapshot()!.toCrs(point), null);
    assert.equal(session.presented.getSnapshot()!.fromCrs(marker), null);
    close(first.toCrs(point), marker);
    close(first.project(marker), point);

    await checkPlane(session, renderer);
    await checkOffsetLine(session, init);
    await checkMinzoom(session, init);
  } finally {
    renderer.dispose();
    session.dispose();
  }
}
