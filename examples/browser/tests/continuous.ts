import assert from 'node:assert/strict';
import test from 'node:test';
import type { View } from '@ml2d/render';
import type { ContinuousView } from '../src/render-worker.ts';
import { continuousView } from '../src/continuous.ts';

test('continuous views stay at full scale and skip intermediate cameras while busy', async () => {
  let zoom = 4;
  let shown = 0;
  let closed = 0;
  const canvas = {
    style: {} as CSSStyleDeclaration,
    getContext: () => ({ transferFromImageBitmap: () => shown++ }),
    remove() {},
  };
  let next: (() => void) | undefined;
  function runFrame() { assert.ok(next); next(); }
  Object.assign(globalThis, {
    document: { createElement: () => canvas },
    requestAnimationFrame(fn: () => void) { next = fn; return 1; },
    cancelAnimationFrame() { next = undefined; },
  });
  const events = new Map<string, () => void>();
  const map = {
    on: (name: string, fn: () => void) => events.set(name, fn),
    off: (name: string) => events.delete(name),
    getCanvas: () => ({ clientWidth: 501, clientHeight: 300, before() {} }),
    getZoom: () => zoom, getBearing: () => 0, getPitch: () => 0, getRoll: () => 0, getCenter: () => ({ toArray: () => [0, 0] }),
    isMoving: () => false, isStyleLoaded: () => true,
  };
  const views: View[] = [];
  let finish: (fading?: boolean) => void;
  const worker = {
    onInvalidate: undefined as (() => void) | undefined,
    renderView(view: View) {
      views.push(view);
      return new Promise(resolve => {
        finish = (fading = false) => resolve({ fading, bitmap: { width: 1002, height: 600, close: () => closed++ }, renderMs: 1 });
      });
    },
  };
  const stop = continuousView(map as never, worker as never, () => ({}), 2, () => {}, () => {}, assert.fail);
  await Promise.resolve();
  finish!();
  await Promise.resolve();
  assert.equal(shown, 1);
  for (zoom of [4.1, 4.2, 4.3, 4.4]) {
    events.get('move')!();
    await Promise.resolve();
  }
  assert.equal(canvas.style.transform, undefined);
  assert.equal(canvas.style.width, '501px');
  assert.deepEqual(views.map(v => v.zoom), [4, 4.1]);
  finish!();
  await Promise.resolve();
  assert.deepEqual(views.map(v => v.zoom), [4, 4.1, 4.4]);
  assert.ok(views.every(v => v.pixelRatio === 2 && v.width === 501 && v.height === 300));
  finish!(true);
  await Promise.resolve();
  runFrame();
  await Promise.resolve();
  assert.deepEqual(views.map(v => v.zoom), [4, 4.1, 4.4, 4.4]);
  finish!();
  await Promise.resolve();
  assert.equal(next, undefined);
  worker.onInvalidate!();
  worker.onInvalidate!();
  assert.equal(next, undefined, 'resource arrivals do not depend on the animation clock');
  await Promise.resolve();
  assert.deepEqual(views.map(v => v.zoom), [4, 4.1, 4.4, 4.4, 4.4]);
  finish!();
  await Promise.resolve();
  zoom = 5;
  events.get('move')!();
  await Promise.resolve();
  stop();
  finish!();
  await Promise.resolve();
  assert.equal(events.size, 0);
  assert.equal(worker.onInvalidate, undefined);
  assert.equal(shown, 5);
  assert.equal(closed, 6);
});

test('pan uses the cumulative output-pixel grid and settles on the exact camera', async () => {
  const events = new Map<string, () => void>();
  let peerEnd: (() => void) | undefined;
  let moving = false, following = false, projection = 'mercator', zoom = 15.25, bearing = 0, pitch = 0, roll = 0;
  const origin: View['center'] = [13.405, 52.52];
  const world = 512 * 2 ** zoom;
  const latY = (lat: number) => Math.asinh(Math.tan(lat * Math.PI / 180));
  const offset = (x: number, y: number): View['center'] => [
    origin[0] + 360 * x / world,
    Math.atan(Math.sinh(latY(origin[1]) - 2 * Math.PI * y / world)) * 180 / Math.PI,
  ];
  let center = origin;
  const canvas = { style: {}, getContext: () => ({ transferFromImageBitmap() {} }), remove() {} };
  Object.assign(globalThis, { document: { createElement: () => canvas } });
  const map = {
    on: (name: string, fn: () => void) => events.set(name, fn),
    off: (name: string) => events.delete(name),
    getCanvas: () => ({ clientWidth: 501, clientHeight: 300, before() {} }),
    getZoom: () => zoom, getBearing: () => bearing, getPitch: () => pitch, getRoll: () => roll, getCenter: () => ({ toArray: () => center }),
    getProjection: () => ({ type: projection }), isMoving: () => moving, isStyleLoaded: () => true,
  };
  const peer = {
    on(name: string, fn: () => void) { assert.equal(name, 'moveend'); peerEnd = fn; },
    off(name: string, fn: () => void) { assert.equal(peerEnd, fn); peerEnd = undefined; },
    isMoving: () => following,
  };
  const views: ContinuousView[] = [];
  let hold: Promise<void> | undefined;
  const worker = {
    async renderView(view: ContinuousView) {
      views.push(view);
      if (hold) await hold;
      return { bitmap: { width: 1002, height: 600, close() {} }, renderMs: 1 };
    },
  };
  const flush = () => new Promise<void>(resolve => setImmediate(resolve));
  async function move(x: number, y: number) {
    center = offset(x, y);
    events.get('move')!();
    await flush();
  }
  const stop = continuousView(map as never, worker as never, () => ({}), 2, () => {}, () => {}, assert.fail, peer as never);
  await flush();
  moving = true;
  await move(0.15, -0.15);
  assert.equal(views.length, 1);
  await move(0.3, -0.3);
  await move(0.45, -0.45);
  await move(0.6, -0.6);
  assert.equal(views.length, 2);
  assert.deepEqual(views[1].pan, { origin, dx: 1, dy: -1 });
  assert.deepEqual(views[1].center, offset(0.3, -0.3));

  // Reversing to the first cell must use the original center, with no round-trip drift.
  await move(0.1, 0.1);
  assert.deepEqual(views.at(-1)!.pan, { origin, dx: 0, dy: 0 });
  moving = false;
  events.get('moveend')!();
  await flush();
  assert.deepEqual(views.at(-1)!.center, center);
  assert.equal(views.at(-1)!.pan, undefined);

  // Each jumpTo on the following pane finishes immediately. Its driver is still moving.
  following = true;
  const count = views.length;
  await move(0.3, 0.3);
  events.get('moveend')!();
  await flush();
  assert.equal(views.length, count);
  const pending = Promise.withResolvers<void>();
  hold = pending.promise;
  await move(0.9, 0.7);
  assert.deepEqual(views.at(-1)!.pan, { origin: offset(0.1, 0.1), dx: 2, dy: 1 });
  following = false;
  peerEnd!();
  await flush();
  assert.equal(views.length, count + 1);
  hold = undefined;
  pending.resolve();
  await flush();
  assert.deepEqual(views.at(-1)!.center, center);
  assert.equal(views.at(-1)!.pan, undefined);

  moving = true;
  projection = 'globe';
  await move(1.1, 0.7);
  assert.deepEqual(views.at(-1)!.center, center);
  assert.equal(views.at(-1)!.pan, undefined);
  projection = 'mercator';
  zoom += 0.1;
  await move(1.2, 0.7);
  assert.deepEqual(views.at(-1)!.center, center);
  assert.equal(views.at(-1)!.pan, undefined);
  for (const turn of [() => { bearing = 30; }, () => { bearing = 0; pitch = 40; }, () => { pitch = 0; roll = 10; }]) {
    turn();
    await move(1.3, 0.7);
    await move(1.4, 0.7);
    assert.deepEqual(views.at(-1)!.center, center);
    assert.equal(views.at(-1)!.pan, undefined);
  }
  // A turn in place is drawn too.
  const turned = views.length;
  pitch = 20;
  await move(1.4, 0.7);
  assert.equal(views.length, turned + 1);
  assert.deepEqual([views.at(-1)!.pitch, views.at(-1)!.roll], [20, 10]);
  stop();
  assert.equal(peerEnd, undefined);
});
