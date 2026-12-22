import assert from 'node:assert/strict';
import type { createMercatorMotion, fitMercatorBounds, transformMercatorView, MapSession, View } from '../src/index.ts';

const style = { version: 8 as const, sources: {}, layers: [] };

function close(point: [number, number] | null, expected: readonly [number, number]) {
  assert.ok(point);
  assert.ok(Math.hypot(point[0] - expected[0], point[1] - expected[1]) < 1e-6, `${point} vs ${expected}`);
}

export async function checkCamera(
  session: MapSession, move: typeof transformMercatorView, fit: typeof fitMercatorBounds, createMotion: typeof createMercatorMotion,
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
  const motion = createMotion();
  const glide = motion.panInertia(accepted, [1000, 0], 10);
  assert.equal(glide.durationMs, 400);
  const first = glide.sample(110)!;
  assert.ok(!first.done && first.isCurrent());
  const pending = session.submit({ style, view: { ...first.view, pixelRatio: undefined, margin: undefined } });
  assert.equal(session.submit({ style, view: { ...first.view, pixelRatio: 1, margin: 0 } }), pending);
  assert.equal((await pending).status, 'applied');
  const stale = await session.render();
  assert.ok(stale);
  // An external resize and fit invalidate both uncommitted input and an unpresented frame.
  const delayed = glide.sample(210)!;
  assert.ok(!first.isCurrent() && delayed.isCurrent());
  motion.cancel();
  const resized = fit([-1, -1, 1, 1], { width: 300, height: 160, padding: 16 });
  const latest = await display(resized);
  assert.equal(glide.sample(510), undefined);
  assert.ok(!delayed.isCurrent());
  assert.equal(session.present(stale, () => assert.fail('stale motion')), false);
  close(latest.project([0, 0]), [150, 80]);
  const polar = await display({ ...baseline, center: [0, 90], zoom: 2 });
  const actualCenter = polar.unproject([64.5, 50.5])!;
  const inPlace = move(polar.view, { zoom: 3 });
  for (const command of ['easeTo', 'flyTo'] as const) {
    const zoom = motion[command](polar.view, { zoom: 3, durationMs: 500 }, 0);
    const halfway = zoom.sample(250)!.view;
    close((await display(halfway)).project(actualCenter), [64.5, 50.5]);
    assert.deepEqual(zoom.sample(500)?.view, inPlace);
    close((await display(inPlace)).project(actualCenter), [64.5, 50.5]);
  }
  session.dispose();
  checkMotion(createMotion);
  console.log('ok: controlled Mercator gestures, delayed acceptance, padded bounds and camera constraints');
}

function checkMotion(createMotion: typeof createMercatorMotion) {
  const motion = createMotion();
  const view: View = { center: [179, 0], bearing: 170, width: 720, height: 480, zoom: 5 };
  const target = { center: [-175, 10] as [number, number], bearing: -170, zoom: 6 };
  const ease = motion.easeTo(view, target, 100);
  target.center[0] = 0;
  assert.equal(ease.durationMs, 500);
  const start = ease.sample(100)!;
  assert.deepEqual(start.view, view);
  start.view.center[0] = 0;
  const middle = ease.sample(350)!;
  assert.equal(ease.sample(349), undefined);
  assert.deepEqual(ease.sample(350)?.view, middle.view);
  assert.ok(middle.view.center[0] > 179 && middle.view.center[0] < 185);
  assert.ok(middle.view.bearing! > 170 && middle.view.bearing! < 190);
  const last = ease.sample(600)!;
  assert.deepEqual(last.view, { ...view, center: [185, 10], bearing: 190, zoom: 6 });
  assert.ok(last.done && last.isCurrent());
  assert.equal(ease.sample(700), undefined);

  const flight = motion.flyTo(view, { center: [35, 0], durationMs: 1000 }, 800);
  assert.ok(!last.isCurrent());
  const far = flight.sample(1100)!;
  assert.ok(far.view.zoom < view.zoom - 1);
  const restart = motion.flyTo(view, { center: [35, 0], durationMs: 1000 }, 5000);
  assert.equal(flight.sample(1800), undefined);
  assert.ok(!far.isCurrent());
  flight.cancel(); // Late cleanup must not cancel the new command.
  const replay = restart.sample(5300)!;
  assert.deepEqual(replay.view, far.view);
  assert.throws(() => motion.flyTo(view, { center: [Infinity, 0] }, 5300), RangeError);
  assert.throws(() => motion.easeTo(view, { durationMs: -1 }, 5300), RangeError);
  assert.throws(() => motion.panInertia(view, [0, NaN], 5300), RangeError);
  assert.throws(() => motion.easeTo(view, {}, Infinity), RangeError);
  assert.throws(() => restart.sample(NaN), RangeError);
  assert.ok(replay.isCurrent()); // An invalid replacement has no effect.
  restart.cancel();
  assert.ok(!replay.isCurrent());
  assert.equal(restart.sample(6000), undefined);

  const stop = motion.panInertia(view, [0, 0], 0);
  assert.equal(stop.durationMs, 0);
  assert.deepEqual(stop.sample(0)?.view, view);
  const frozen = Object.freeze({ ...view, center: Object.freeze([0, 0] as const), bearing: 0 });
  const glide = motion.panInertia(frozen, [1000, 0], 0);
  close(glide.sample(400)!.view.center, [-60 * 360 / (512 * 2 ** 5), 0]);
  const capped = motion.panInertia(frozen, [100_000, 0], 0);
  assert.ok(capped.durationMs < 1900);
  assert.deepEqual(capped.sample(2000)?.view, motion.panInertia(frozen, [5000, 0], 0).sample(2000)?.view);
  const jump = motion.flyTo(frozen, { zoom: 30, durationMs: 0 }, 100);
  const immediate = jump.sample(100)!;
  assert.ok(immediate.done);
  assert.equal(immediate.view.zoom, 22);
  const vertical = motion.flyTo(frozen, { zoom: 7 }, 0);
  const zoom = vertical.sample(vertical.durationMs / 2)!.view.zoom;
  assert.ok(zoom > 5 && zoom < 7);
  assert.equal(vertical.sample(vertical.durationMs)?.view.zoom, 7);
  // GL JS 6.23.0, halfway through a 1 s flight (coordinates.mjs).
  const reference = motion.flyTo({ ...view, center: [10, 20], bearing: 20 },
    { center: [139, 35], zoom: 9, bearing: -78, durationMs: 1000 }, 0).sample(500)!.view;
  close(reference.center, [138.95150451334848, 34.99476910589635]);
  assert.ok(Math.abs(reference.zoom - 6.607910077795319) < 1e-9);
  assert.ok(Math.abs(reference.bearing! + 58.63553199415042) < 1e-7);
  console.log('ok: Mercator animation timing, interruption, delayed proposals and replay');
}
