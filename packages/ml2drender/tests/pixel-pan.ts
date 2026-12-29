import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createMapSession, getFrameUpdate, transformMercatorView, type StyleSpecification, type View } from '../src/index.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
const style: StyleSpecification = {
  version: 8,
  sources: { points: { type: 'geojson', data: { type: 'FeatureCollection',
    features: Array.from({ length: 81 }, (_, id) => ({
      type: 'Feature', id, properties: {},
      geometry: { type: 'Point', coordinates: [(id % 9 - 4) * 0.012, (Math.floor(id / 9) - 4) * 0.009] },
    })),
  } } },
  layers: [{ id: 'dots', source: 'points', type: 'circle', paint: { 'circle-radius': 3.5 } }],
};

for (const pixelRatio of [1, 1.25, 1.5, 2]) {
  const origin: View = { center: [0, 0], width: 161, height: 117, zoom: 10.25, pixelRatio };
  const options = { wasm, queryable: true, immutable: true };
  const session = createMapSession(options);
  const draw = async (view: View, moving: boolean, submit = true) => {
    const hint = moving ? { panOrigin: origin } : undefined;
    if (submit) await session.submit({ style, view });
    const frame = (await session.render(0, hint))!;
    assert.ok(session.present(frame, () => {}));
    const shown = session.presented.getSnapshot()!;
    const ref = createMapSession(options);
    try {
      await ref.submit({ style, view });
      const fresh = (await ref.render(0, hint))!;
      assert.ok(ref.present(fresh, () => {}));
      const target = ref.presented.getSnapshot()!;
      assert.deepEqual(frame.image.data, fresh.image.data);
      assert.deepEqual(shown.view.center, view.center);
      assert.deepEqual(shown.queryRenderedFeatures().features, target.queryRenderedFeatures().features);
      const pt = shown.project(origin.center)!;
      assert.ok(shown.queryRenderedFeatures(pt).features.some(f => f.id === 40));
      const [lng, lat] = shown.unproject(pt)!;
      assert.ok(Math.abs(lng) + Math.abs(lat) < 1e-10);
      assert.deepEqual(pt, target.project(origin.center));
      return { update: getFrameUpdate(frame.image), pt };
    } finally { ref.dispose(); }
  };
  try {
    const base = await draw(origin, false);
    let view = origin;
    let shifts = 0;
    for (const x of [0.22, 0.37, 1.84, 4.66, 9.02, -2.62, -7.21, 12.3]) {
      const y = x * 0.41;
      view = transformMercatorView(origin, { from: [0, 0], to: [x, y] });
      const { pt, update } = await draw(view, true);
      for (const [i, size, offset] of [[0, view.width, x], [1, view.height, y]]) {
        const scale = Math.round(size * pixelRatio) / size;
        assert.ok(Math.abs((pt[i] - base.pt[i]) * scale - Math.round(offset * scale)) < 1e-6);
      }
      if (update?.dx || update?.dy) shifts++;
    }
    assert.ok(shifts > 0);
    // No new submission is needed to settle at the precise logical camera.
    const settled = await draw(view, false, false);
    assert.ok(Math.abs(settled.pt[0] - base.pt[0] - 12.3) < 1e-6);
  } finally { session.dispose(); }
}
// A gesture hint from a previous camera must never move a changed viewport.
{
  const start: View = { center: [0, 0], zoom: 10, width: 160, height: 120 };
  const moved = transformMercatorView(start, { from: [0, 0], to: [2.35, -3.41] });
  const session = createMapSession({ wasm });
  try {
    for (const changed of [{ width: 162 }, { height: 122 }, { zoom: 11 }, { bearing: 20 }, { margin: 1 }, { pixelRatio: 1.5 }]) {
      const view = { ...moved, ...changed };
      await session.submit({ style, view });
      const exact = (await session.render(0))!;
      assert.ok(session.present(exact, () => {}));
      const point = session.presented.getSnapshot()!.project(start.center);
      const hinted = (await session.render(0, { panOrigin: start }))!;
      assert.ok(session.present(hinted, () => {}));
      assert.deepEqual(hinted.image.data, exact.image.data);
      assert.deepEqual(session.presented.getSnapshot()!.project(start.center), point);
    }
  } finally { session.dispose(); }
}
// A lower pixel ratio during motion changes the pixels but not the requested view.
{
  const view: View = { center: [0.01, 0], zoom: 10.25, bearing: 20, width: 161, height: 117, pixelRatio: 2 };
  const session = createMapSession({ wasm, queryable: true }), low = createMapSession({ wasm, queryable: true });
  try {
    await session.submit({ style, view });
    await low.submit({ style, view: { ...view, pixelRatio: 1.25 } });
    const target = (await low.render(0))!;
    assert.ok(low.present(target, () => {}));
    const sharp = (await session.render(0))!;
    const frame = (await session.render(0, { maxPixelRatio: 1.25 }))!;
    assert.ok(session.present(frame, () => {}));
    assert.deepEqual([frame.width, frame.height], [target.width, target.height]);
    assert.deepEqual([frame.image.width, frame.image.height], [target.width, target.height]);
    assert.deepEqual(frame.image.data, target.image.data);
    const shown = session.presented.getSnapshot()!, expected = low.presented.getSnapshot()!;
    assert.equal(shown.view.pixelRatio, 2);
    assert.deepEqual(shown.project([0, 0]), expected.project([0, 0]));
    assert.deepEqual(shown.queryRenderedFeatures().features, expected.queryRenderedFeatures().features);
    assert.deepEqual((await session.render(0, { maxPixelRatio: 3 }))!.image.data, sharp.image.data);
    await assert.rejects(session.render(0, { maxPixelRatio: 0 }), RangeError);
  } finally {
    session.dispose();
    low.dispose();
  }
}
console.log('ok: pixel-pan');
