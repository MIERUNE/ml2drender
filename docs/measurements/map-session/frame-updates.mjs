// Compare incremental presentation metadata across two Wasm builds. See pan-regions.md.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createMapSession, getFrameUpdate, transformMercatorView } from '../../../packages/ml2drender/src/index.ts';

const files = process.argv.slice(2);
assert.equal(files.length, 2, 'Pass baseline and candidate Wasm paths');
const builds = await Promise.all(files.map(path => WebAssembly.compile(readFileSync(path))));
const style = {
  version: 8,
  sources: { points: { type: 'geojson', data: {
    type: 'FeatureCollection',
    features: Array.from({ length: 81 }, (_, id) => ({
      type: 'Feature', id, properties: {},
      geometry: { type: 'Point', coordinates: [(id % 9 - 4) * 0.012, (Math.floor(id / 9) - 4) * 0.009] },
    })),
  } } },
  layers: [{ id: 'dots', source: 'points', type: 'circle', paint: {
    'circle-radius': 3.5,
    'circle-color': ['case', ['boolean', ['feature-state', 'hover'], false], 'lime', 'blue'],
  } }],
};

for (const pixelRatio of [1, 1.25, 1.5, 2]) {
  const origin = { center: [0, 0], width: 161, height: 117, zoom: 10.25, pixelRatio };
  const runs = builds.map(wasm => ({ session: createMapSession({ wasm, queryable: true, immutable: true }) }));
  let shifts = 0, repaints = 0;
  try {
    for (let step = 0; step < 64; step++) {
      // Alternate stationary hover edits and pans with reversals.
      const x = Math.round(16 * Math.sin(Math.floor(step / 4) / 2));
      const view = transformMercatorView(origin, { from: [0, 0], to: [x, x * 0.4] });
      const featureState = step < 8 || step % 7 === 0 ? [] : [{ source: 'points', id: 36 + step % 9, state: { hover: true } }];
      const frames = [];
      for (const run of runs) {
        const { session } = run;
        assert.notEqual((await session.submit({ style, view, featureState })).status, 'rejected');
        const frame = await session.render(16 * step, { panOrigin: origin });
        assert(session.present(frame, () => {}));
        const u = getFrameUpdate(frame.image);
        const update = u && {
          dx: u.dx, dy: u.dy, rects: [...u.rects],
          hasPrevious: u.previous !== undefined, followsPrevious: u.previous !== undefined && u.previous === run.token,
        };
        run.token = u?.token;
        frames.push({ update, pixels: frame.image.data, loading: frame.isLoading, pending: frame.needsRedraw,
          hits: session.presented.getSnapshot().queryRenderedFeatures().features });
      }
      assert.deepEqual(frames[0], frames[1], 'pixelRatio ' + pixelRatio + ', step ' + step);
      const { update } = frames[0];
      if (update?.dx || update?.dy) shifts++;
      else if (update?.rects.length) repaints++;
    }
    assert(shifts > 0 && repaints > 0, 'Expected both scrolls and partial repaints');
    console.log({ pixelRatio, pairs: 64, shifts, repaints });
  } finally {
    for (const { session } of runs) session.dispose();
  }
}
