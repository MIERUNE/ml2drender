import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { FeatureSet } from '../src/feature-set.ts';
import type { BaseMapRenderer } from '../src/api.ts';
import type { MapSession, StyleSpecification, View } from '../src/index.ts';
import type { WorkerMapSession } from '../src/browser-entry.ts';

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
        assert.ok(session.presentFrame(frame, () => {}));
        const map = session.presented.getSnapshot()!;
        const unit = extent / (512 * 2 ** 14);
        close(map.screenToCrs([257, 254]), [east + unit, north + 2 * unit]);
        close(map.crsToScreen([east + unit, north + 2 * unit]), [257, 254]);
        const corner = [east + 0.001, north - 0.002] as const;
        close(map.screenToCrs(map.crsToScreen(corner)!), [...corner]);
      }
    }
  } finally {
    renderer.dispose();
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
    // The geographic grid makes CRS units degrees. Check bearing, margin and fractional density.
    close(first.crsToScreen(marker), point);
    close(first.screenToCrs(point), marker);
    assert.equal(first.crsToScreen([NaN, 0]), null);
    assert.equal(first.screenToCrs([0, Infinity]), null);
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
    close(session.presented.getSnapshot()!.screenToCrs(point), marker);
    assert.ok(session.presentFrame(second, () => {}));
    const map = session.presented.getSnapshot()!;
    close(map.project(marker), [126.5, 90.5]);
    close(map.screenToCrs([126.5, 90.5]), marker);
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
    const xy = renderer.projected(ortho).project(marker)!;
    close(globe.screenToCrs(projected), xy);
    close(globe.crsToScreen(xy), projected);
    // The output plane continues beyond the orthographic disk, where no inverse exists.
    const outside = globe.crsToScreen([8_000_000, 0])!;
    assert.equal(globe.unproject(outside), null);
    close(globe.screenToCrs(outside), [8_000_000, 0]);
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
    assert.equal(session.presented.getSnapshot()!.crsToScreen(marker), null);
    assert.equal(session.presented.getSnapshot()!.screenToCrs(point), null);
    close(first.project(marker), point);
    close(first.crsToScreen(marker), point);
    close(first.screenToCrs(point), marker);

    await checkOffsetLine(session, init);
    await checkMinzoom(session, init);
    await checkProjectedBatches(session, init);
  } finally {
    renderer.dispose();
    session.dispose();
  }
}

export async function checkProjectedBatches(session: MapSession | WorkerMapSession, init: Init, expectFallback = false) {
  const style: StyleSpecification = {
    version: 8,
    sources: { land: { type: 'geojson', data: { type: 'FeatureCollection', features: [] } } },
    layers: [{ id: 'fill', source: 'land', type: 'fill', paint: { 'fill-color': '#f00' } }],
  };
  const grid = {
    projjson: epsg(6677),
    tileMatrixSet: { origin: [-262144, 262144] as [number, number], extentAtZoom0: 524288 },
  };
  const view: View = { center: [139.75, 35.68], zoom: 20, width: 128, height: 128, bearing: 17 };
  const renderer = await init(style);
  try {
    const print = renderer.projected(grid);
    const [x, y] = print.project(view.center)!;
    const parcel = (dx: number) => ({
      type: 'Feature' as const, id: 7, properties: {},
      geometry: { type: 'Polygon' as const, coordinates: [[
        [x + dx - .01, y - .01], [x + dx + .01, y - .01], [x + dx + .01, y + .01],
        [x + dx - .01, y + .01], [x + dx - .01, y - .01],
      ]] },
    });
    const before = FeatureSet.from([parcel(0)]);
    const after = before.update(parcel(.04));
    const options = (set: FeatureSet) => ({ projectedBatches: { land: { projjson: grid.projjson, data: set.data } } });
    const submit = (set: FeatureSet) => session.submit({ style, crs: grid, view, ...options(set) });
    const center = async () => (await session.presented.getSnapshot()!.queryRenderedFeatures([64, 64])).features.map(f => f.id);
    const paint = async (set: FeatureSet, ids: number[]) => {
      assert.equal((await submit(set)).status, 'applied');
      const frame = (await session.render())!;
      if (expectFallback) {
        assert.equal(frame.renderer, 'cpu');
        assert.ok(frame.fallback, 'Expected a reason for CPU fallback');
      }
      assert.deepEqual(frame.image.data, (await print.renderView(view, options(set))).data);
      assert.ok(session.presentFrame(frame, () => {}));
      assert.deepEqual(await center(), ids);
      return frame.image.data;
    };
    const initial = await paint(before, [7]);
    const paper = await print.renderView({ ...view, pixelRatio: 600 / 96 }, options(before));
    assert.equal(paper.width, 800);
    assert.equal(paper.data[4 * (400 * paper.width + 400) + 3], 255);
    const [plain, full, encoded] = await Promise.all([
      print.renderView(view), print.renderView(view, options(before)), print.renderEncoded(view, 'png', options(before)),
    ]);
    assert.deepEqual(full.data, initial);
    assert.deepEqual(encoded, await full.toPng());
    assert.ok(plain.data.every(v => !v));
    assert.equal((await session.submit({ style, view, ...options(before) })).status, 'rejected');
    await assert.rejects(renderer.projected(crs).renderView(view, options(before)), /CRS/);
    assert.deepEqual(await center(), [7]);
    assert.equal((await submit(after)).status, 'applied');
    const moved = (await session.render())!;
    assert.deepEqual(await center(), [7]);
    assert.deepEqual(moved.image.data, (await print.renderView(view, options(after))).data);
    assert.ok(session.presentFrame(moved, () => {}));
    assert.deepEqual(await center(), []);
    assert.deepEqual(await paint(before, [7]), initial);
    // One corner past the center, so that the edge uncovers it. The renderer receives this vertex only.
    const corner = parcel(0);
    corner.geometry.coordinates[0][2] = [x - .009, y - .009];
    assert.notDeepEqual(await paint(before.update(corner), []), initial);
    assert.deepEqual(await paint(before, [7]), initial);
    assert.equal((await session.submitView({ ...view, bearing: 0 })).status, 'applied');
    assert.deepEqual((await session.render())!.image.data, (await print.renderView({ ...view, bearing: 0 }, options(before))).data);
    assert.equal((await session.submit({ style, view, crs: grid })).status, 'applied');
    assert.deepEqual((await session.render())!.image.data, plain.data);
  } finally {
    renderer.dispose();
  }
}
