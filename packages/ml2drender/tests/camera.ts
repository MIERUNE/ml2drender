import assert from 'node:assert/strict';
import type { fitMercatorBounds, transformMercatorView, MapSession, View } from '../src/index.ts';

const style = { version: 8 as const, sources: {}, layers: [] };

function close(point: [number, number] | null, expected: readonly [number, number]) {
  assert.ok(point);
  assert.ok(Math.hypot(point[0] - expected[0], point[1] - expected[1]) < 1e-6, `${point} vs ${expected}`);
}

export async function checkCamera(
  session: MapSession, move: typeof transformMercatorView, fit: typeof fitMercatorBounds,
) {
  const start = Object.freeze({
    center: Object.freeze([139.75, 35.68] as const), zoom: 5.25, width: 129, height: 101, margin: 11,
  });
  const from = [25.25, 78.5] as const, to = [95.75, 12.5] as const;
  assert.deepEqual(move(start, { from, to: from }), start);
  assert.equal(move(start, { zoom: 24 }).zoom, 22);
  assert.equal(move(start, { zoom: -3 }).zoom, -2);
  assert.deepEqual(move(start, { zoom: 6 }).center, start.center);
  assert.ok(move({ ...start, center: [179, 0], zoom: 0 }, { from: [80, 50], to: [70, 50] }).center[0] > 180);
  assert.equal(fit([10, 20, 10, 20], { width: 64, height: 64, maxZoom: 12 }).zoom, 12);
  const uniform = { ...start, padding: 10 };
  assert.deepEqual(fit([0, 0, 1, 1], uniform), fit([0, 0, 1, 1], {
    ...start, padding: { left: 10, right: 10, top: 10, bottom: 10 },
  }));
  assert.throws(() => move(start, { to: [0, NaN] }), RangeError);
  assert.throws(() => move(start, { bearing: Infinity }), RangeError);
  assert.throws(() => move(start, { zoom: NaN }), RangeError);
  assert.throws(() => fit([1, 2, 3, 4], { ...start, padding: 51 }), RangeError);
  assert.throws(() => fit([1, 2, 3, 4], { ...start, padding: { left: -1 } }), RangeError);
  assert.throws(() => fit([1, 4, 3, 2], start), RangeError);
  assert.throws(() => fit([0, 0, 380, 1], start), RangeError);
  assert.throws(() => fit([0, 0, 1, 1], { ...start, maxZoom: Infinity }), RangeError);
  assert.equal(session.presented.getSnapshot(), undefined);

  async function display(view: View) {
    const outcome = await session.submit({ style, view });
    assert.equal(outcome.status, 'applied');
    const frame = await session.render();
    assert.ok(frame && session.present(frame, () => {}));
    return session.presented.getSnapshot()!;
  }

  const baseline = move(start, {});
  let redraws = 0;
  const unsubscribe = session.subscribe(() => { redraws++; });
  const shown = await display(baseline);
  const noop = move(shown.view, { from, to: from });
  const ignored = await session.submit({ style, view: noop });
  assert.equal(ignored.status, 'unchanged');
  assert.equal(ignored.revision, shown.revision);
  assert.equal(redraws, 1);
  unsubscribe();
  // Two samples arrive before the host commits. Only the last is accepted.
  const anchor = shown.unproject(from)!;
  move(shown.view, { from, to: [65, 37] });
  const accepted = move(shown.view, { from, to });
  assert.equal(session.presented.getSnapshot(), shown);
  close((await display(accepted)).project(anchor), to);

  for (const pixelRatio of [1, 1.25, 1.5, 2]) {
    for (const bearing of [0, 37, -90]) {
      const view = { ...baseline, bearing, pixelRatio };
      const current = await display(view);
      const point = current.unproject(from)!;
      const zoomed = move(current.view, { from, zoom: 7 });
      close((await display(zoomed)).project(point), from);
      const moved = move(current.view, { from, to, zoom: 6.75, bearing: bearing - 68 });
      close((await display(moved)).project(point), to);
      assert.equal(moved.margin, start.margin);
      assert.equal(moved.pixelRatio, pixelRatio);

      // Each edge of the fitted rectangle is measured on the presented camera.
      const padding = { top: 9, right: 3, bottom: 22, left: 20 };
      const fitted = fit([170, -12, -175, 10], { ...view, padding });
      const map = await display(fitted);
      const corners = [[170, -12], [170, 10], [185, -12], [185, 10]] as const;
      const projected = corners.map(point => map.project(point)!);
      const xs = projected.map(p => p[0]), ys = projected.map(p => p[1]);
      const gaps = [Math.min(...xs) - padding.left, view.width - padding.right - Math.max(...xs),
        Math.min(...ys) - padding.top, view.height - padding.bottom - Math.max(...ys)];
      assert.ok(Math.abs(Math.min(...gaps)) < 1e-6, JSON.stringify(gaps));
      close([gaps[0], gaps[2]], [gaps[1], gaps[3]]);
    }
  }
  // An external resize and fit supersede a frame still waiting for presentation.
  const pending = session.submit({ style, view: { ...accepted, pixelRatio: undefined, margin: undefined } });
  assert.equal(session.submit({ style, view: { ...accepted, pixelRatio: 1, margin: 0 } }), pending);
  assert.equal((await pending).status, 'applied');
  const stale = await session.render();
  assert.ok(stale);
  const resized = fit([-1, -1, 1, 1], { width: 300, height: 160, padding: 16 });
  const latest = await display(resized);
  assert.equal(session.present(stale, () => assert.fail('stale motion')), false);
  close(latest.project([0, 0]), [150, 80]);
  const polar = await display({ ...baseline, center: [0, 90], zoom: 2 });
  const actualCenter = polar.unproject([64.5, 50.5])!;
  close((await display(move(polar.view, { zoom: 3 }))).project(actualCenter), [64.5, 50.5]);
  session.dispose();
  console.log('ok: controlled Mercator gestures, delayed acceptance, padded bounds and camera constraints');
}
