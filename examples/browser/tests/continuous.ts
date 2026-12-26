import assert from 'node:assert/strict';
import test from 'node:test';
import type { View } from '@ml2drender/wasm';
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
    getZoom: () => zoom, getBearing: () => 0, getCenter: () => ({ toArray: () => [0, 0] }),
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
  runFrame();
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
