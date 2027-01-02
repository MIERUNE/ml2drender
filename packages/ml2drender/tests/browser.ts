// Framework-neutral browser host controller and 2D canvas presenter tests.
// Run: node tests/browser.ts
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { mock } from 'node:test';
import { setImmediate as nextTurn } from 'node:timers/promises';
import {
  createMapSession,
  type DisplayFrame, type DisplaySession, type MapFrame, type MapSession, type PresentedMap,
  type RenderedImage, type View,
} from '../src/index.ts';
import {
  attachMapCanvas, createBrowserMap, createCanvasPresenter,
  type DisplayPresenter, type MapCanvasOptions, type WorkerMapSession, type WorkerPresentedMap,
} from '../src/browser-entry.ts';
import { recordUpdate } from '../src/frame-update.ts';

type Listener = (event: any) => void;

function mockCanvas(width = 200, height = 100) {
  const listeners = new Map<string, Set<Listener>>();
  const puts: { dx: number; dy: number; dirty?: [number, number, number, number] }[] = [];
  const images: ImageData[] = [];
  let rect = { left: 10, top: 20, width, height };
  const ctx = {
    putImageData(img: ImageData, dx: number, dy: number, sx?: number, sy?: number, sw?: number, sh?: number) {
      images.push(img);
      puts.push(sx !== undefined ? { dx, dy, dirty: [sx, sy!, sw!, sh!] } : { dx, dy });
    },
  };
  const canvas = {
    width: 0,
    height: 0,
    style: { touchAction: '' },
    tabIndex: -1,
    hasAttribute(name: string) { return name === 'tabindex' && canvas.tabIndex !== -1; },
    removeAttribute(name: string) { if (name === 'tabindex') canvas.tabIndex = -1; },
    getContext(kind: string) { return kind === '2d' ? ctx : null; },
    getBoundingClientRect() { return rect; },
    setRect(w: number, h: number) { rect = { left: 10, top: 20, width: w, height: h }; },
    addEventListener(type: string, fn: Listener) {
      let set = listeners.get(type);
      if (!set) listeners.set(type, set = new Set());
      set.add(fn);
    },
    removeEventListener(type: string, fn: Listener) {
      listeners.get(type)?.delete(fn);
    },
    dispatch(type: string, event: Record<string, unknown> = {}) {
      let prevented = false;
      const full = { type, preventDefault() { prevented = true; }, ...event };
      for (const fn of [...(listeners.get(type) ?? [])]) fn(full);
      return prevented;
    },
    listenerCount(type?: string) {
      if (type) return listeners.get(type)?.size ?? 0;
      let total = 0;
      for (const set of listeners.values()) total += set.size;
      return total;
    },
    puts,
    images,
  };
  return canvas;
}

function makeImage(w: number, h: number, data = new Uint8ClampedArray(w * h * 4)): RenderedImage {
  return {
    width: w,
    height: h,
    data,
    attributions: [],
    isLoading: false,
    isFading: false,
    async toPng() { return new Uint8Array(); },
    async toWebp() { return new Uint8Array(); },
    async toJpeg() { return new Uint8Array(); },
  };
}

const defaultView: Required<View> = {
  center: [0, 0], zoom: 4, bearing: 0, width: 64, height: 64, pixelRatio: 1, margin: 0,
};

function makeDisplayFrame(sequence: number, image: RenderedImage, needsRedraw = false): DisplayFrame {
  return {
    revision: 1,
    sequence,
    view: defaultView,
    width: image.width,
    height: image.height,
    attributions: [],
    isLoading: false,
    needsRedraw,
    readImage: async () => image,
  };
}

function makeMapFrame(sequence: number, image: RenderedImage, needsRedraw = false): MapFrame {
  return { ...makeDisplayFrame(sequence, image, needsRedraw), image };
}

function attachUpdate(img: RenderedImage, rects: number[], previous?: symbol, dx = 0, dy = 0): symbol {
  return recordUpdate(img.data.buffer, { dx, dy, count: rects.length / 4, rects: new Uint32Array(rects) }, previous);
}

// 1. CanvasPresenter patches dirty rects on stationary updates and resets on contextrestored or throw.
{
  const canvas = mockCanvas();
  const presenter = createCanvasPresenter(canvas as unknown as HTMLCanvasElement);
  const img1 = makeImage(64, 64);
  const t1 = attachUpdate(img1, [0, 0, 64, 64]);
  presenter.draw(img1);
  assert.equal(canvas.width, 64);
  assert.equal(canvas.height, 64);
  assert.deepEqual(canvas.puts, [{ dx: 0, dy: 0 }]);

  // Stationary dirty-rect patch uses putImageData with dirty rect arguments.
  const img2 = makeImage(64, 64);
  const t2 = attachUpdate(img2, [4, 8, 20, 24], t1);
  presenter.draw(img2);
  assert.deepEqual(canvas.puts[1], { dx: 0, dy: 0, dirty: [4, 8, 16, 16] });

  // contextrestored forces a full upload even when tokens match.
  canvas.dispatch('contextrestored');
  const img3 = makeImage(64, 64);
  attachUpdate(img3, [0, 0, 8, 8], t2);
  presenter.draw(img3);
  assert.deepEqual(canvas.puts[2], { dx: 0, dy: 0 });
  assert.notEqual(canvas.images[0], canvas.images[1]);

  // Reusing the same backing ArrayBuffer (as with SessionOptions.reusePixelBuffer) reuses ImageData.
  const sharedBuf = new ArrayBuffer(64 * 32 * 4);
  const reused1 = makeImage(64, 32, new Uint8ClampedArray(sharedBuf));
  const reused2 = makeImage(64, 32, new Uint8ClampedArray(sharedBuf));
  const tr1 = attachUpdate(reused1, [0, 0, 64, 32]);
  presenter.draw(reused1);
  attachUpdate(reused2, [2, 4, 12, 16], tr1);
  presenter.draw(reused2);
  assert.equal(canvas.images[3], canvas.images[4]);
  assert.deepEqual(canvas.puts[4], { dx: 0, dy: 0, dirty: [2, 4, 10, 12] });

  // Swapping dimensions with the same byte length allocates a fresh ImageData wrapper.
  const swapped = makeImage(32, 64, new Uint8ClampedArray(sharedBuf));
  presenter.draw(swapped);
  assert.notEqual(canvas.images[4], canvas.images[5]);

  presenter.dispose();
  assert.equal(canvas.listenerCount(), 0);
}

// 2. Session updates work with a paused frame clock. Only animations and explicit draws need it.
{
  const canvas = mockCanvas();
  let clock = 1000;
  const scheduled = new Map<number, FrameRequestCallback>();
  let nextId = 1;
  const runFrame = () => {
    const entries = [...scheduled.entries()];
    scheduled.clear();
    for (const [, cb] of entries) cb(clock);
  };

  const subs = new Set<(revision?: number) => void>();
  let renderCalls = 0;
  let presentedCount = 0;
  let nextResolve: ((frame: MapFrame | undefined) => void) | undefined;
  let failNext = false;
  let nextFading = false;
  let seq = 0;

  const session: MapSession = {
    presented: { getSnapshot: () => undefined, subscribe: () => () => {} },
    async submit() { return { status: 'unchanged', revision: 1, diagnostics: [] }; },
    subscribe(fn) { subs.add(fn); return () => { subs.delete(fn); }; },
    render() {
      renderCalls++;
      if (failNext) {
        failNext = false;
        return Promise.reject(new Error('render-boom'));
      }
      return new Promise(resolve => { nextResolve = resolve; });
    },
    presentFrame(_frame, commit) {
      presentedCount++;
      commit();
      return true;
    },
    present(frame, draw) {
      presentedCount++;
      draw(frame.image);
      return true;
    },
    dispose() {},
  };

  const errors: unknown[] = [];
  const controller = attachMapCanvas(session, canvas as unknown as HTMLCanvasElement, {
    now: () => clock,
    scheduleFrame: cb => { const id = nextId++; scheduled.set(id, cb); return id; },
    cancelFrame: id => { scheduled.delete(id); },
    onError: err => errors.push(err),
  });

  // Mount and synchronous notifications coalesce before the first display refresh.
  for (const fn of subs) fn();
  for (const fn of subs) fn();
  assert.equal(scheduled.size, 0);
  await Promise.resolve();
  assert.equal(renderCalls, 1);

  // An invalidation arriving mid-render must schedule a follow-up draw after completion.
  for (const fn of subs) fn();
  for (const fn of subs) fn();
  await Promise.resolve();
  assert.equal(renderCalls, 1);
  nextResolve!(makeMapFrame(++seq, makeImage(32, 32), false));
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(presentedCount, 1);
  assert.equal(scheduled.size, 0);

  // Follow-up frame with needsRedraw: true schedules one more animation frame; then stops when false.
  await Promise.resolve();
  assert.equal(renderCalls, 2);
  nextFading = true;
  nextResolve!(makeMapFrame(++seq, makeImage(32, 32), nextFading));
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(scheduled.size, 1);

  runFrame();
  assert.equal(renderCalls, 3);
  nextResolve!(makeMapFrame(++seq, makeImage(32, 32), false));
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(scheduled.size, 0, 'idle session must not keep polling rAF');

  // Render errors report to onError and do not trigger an infinite retry loop.
  failNext = true;
  controller.scheduleDraw();
  runFrame();
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(errors.length, 1);
  assert.equal(scheduled.size, 0);

  // The same failure is reported again only for another revision.
  for (const [revision, reports] of [[undefined, 1], [2, 2], [undefined, 2]] as const) {
    failNext = true;
    for (const fn of subs) fn(revision);
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(failNext, false);
    assert.equal(errors.length, reports);
  }

  // A restored canvas is blank, so an idle map draws again and uploads every pixel.
  const shown = makeImage(32, 32);
  const token = attachUpdate(shown, [0, 0, 32, 32]);
  controller.scheduleDraw();
  runFrame();
  nextResolve!({ revision: 1, sequence: ++seq, image: shown, needsRedraw: false });
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(scheduled.size, 0);
  canvas.dispatch('contextrestored');
  assert.equal(scheduled.size, 0);
  await Promise.resolve();
  const restored = makeImage(32, 32);
  attachUpdate(restored, [0, 0, 0, 0], token);
  nextResolve!({ revision: 1, sequence: ++seq, image: restored, needsRedraw: false });
  await Promise.resolve();
  await Promise.resolve();
  assert.deepEqual(canvas.puts.at(-1), { dx: 0, dy: 0 });
  assert.equal(scheduled.size, 0);

  controller.dispose();
  assert.equal(subs.size, 0);
  assert.equal(canvas.listenerCount(), 0);
}

// A burst during a loading fade gets one draw, even if the animation clock is paused.
{
  mock.timers.enable({ apis: ['setTimeout'] });
  let time = 100, calls = 0;
  let invalidate!: (revision?: number) => void;
  let tick!: FrameRequestCallback;
  const session = {
    presented: { getSnapshot: () => undefined },
    subscribe(fn: (revision?: number) => void) { invalidate = fn; return () => {}; },
    async render() {
      calls++;
      return { ...makeMapFrame(calls, makeImage(32, 32), true), isLoading: true };
    },
    presentFrame(_: DisplayFrame, draw: () => void) { draw(); return true; },
  };
  const host = attachMapCanvas(session, mockCanvas() as unknown as HTMLCanvasElement, {
    now: () => time,
    scheduleFrame(cb) { tick = cb; return 1; },
    cancelFrame() {},
  });
  const advance = async (ms: number) => {
    time += ms;
    mock.timers.tick(ms);
    await Promise.resolve();
    await Promise.resolve();
  };
  try {
    await advance(0);
    await advance(3);
    invalidate();
    await advance(4);
    invalidate();
    assert.equal(calls, 1);
    await advance(1);
    assert.equal(calls, 2, 'later arrivals must not extend the deadline');
    invalidate();
    tick(time);
    await advance(10);
    assert.equal(calls, 3, 'a real animation tick cancels the pending timer');
    invalidate(4);
    await advance(0);
    assert.equal(calls, 4);
    invalidate();
    await advance(2);
    assert.equal(calls, 4, 'resource arrivals still batch');
    invalidate(5);
    await advance(0);
    assert.equal(calls, 5, 'a new camera takes priority over the resource timer');
    await advance(10);
    assert.equal(calls, 5, 'the old resource timer must not draw again');
    invalidate();
    host.dispose();
    await advance(10);
    assert.equal(calls, 5);
  } finally {
    host.dispose();
    mock.timers.reset();
  }
}

// An input can paint just before an already scheduled fade tick. The next
// camera, a resource notification or an explicit request still draws promptly.
{
  let time = 100, calls = 0;
  let invalidate!: (revision?: number) => void;
  let tick: FrameRequestCallback | undefined;
  const host = attachMapCanvas({
    presented: { getSnapshot: () => undefined },
    subscribe(fn) { invalidate = fn; return () => {}; },
    async render() { return makeMapFrame(++calls, makeImage(32, 32), true); },
    presentFrame(_, draw) { draw(); return true; },
  }, mockCanvas() as unknown as HTMLCanvasElement, {
    now: () => time,
    scheduleFrame(cb) { tick = cb; return 1; },
    cancelFrame() {},
  });
  async function advance(ms: number, runTick = false) {
    time += ms;
    if (runTick) {
      const cb = tick!;
      tick = undefined;
      cb(time);
    }
    await nextTurn();
  }
  try {
    await advance(0);
    invalidate(2);
    await advance(1);
    assert.equal(calls, 2);
    await advance(2, true);
    assert.equal(calls, 2, 'the camera draw already advanced the fade');
    invalidate(3);
    await advance(1);
    assert.equal(calls, 3, 'no animation tick needed for input');
    await advance(2, true);
    await advance(16, true);
    assert.equal(calls, 4, 'the fade resumes when the camera stops');
    invalidate(4);
    await advance(1);
    host.scheduleDraw();
    await advance(1, true);
    assert.equal(calls, 6, 'explicit draw takes priority');
    invalidate(5);
    await advance(1);
    invalidate();
    await advance(1);
    assert.equal(calls, 8, 'resources do not wait for the fade');
  } finally {
    host.dispose();
  }
}

// Projected gestures must keep their screen anchor even at a fractional pixel ratio
// and with a grid whose zoom zero is smaller than the world.
{
  const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
  const canvas = mockCanvas(253, 181);
  let rejected = 0;
  const datum = { ellipsoid: { semi_major_axis: 6378137, inverse_flattening: 298.257223563 } };
  const map = createBrowserMap({
    canvas: canvas as unknown as HTMLCanvasElement, wasm, execution: 'main',
    onSubmit(result) { if (result.status === 'rejected') rejected++; },
    style: { version: 8, sources: {}, layers: [] },
    crs: { projjson: { type: 'GeographicCRS', datum }, tileMatrixSet: { origin: [-90, 90], extentAtZoom0: 180 } },
    center: [10, 50], zoom: 4, bearing: 37, pixelRatio: () => 1.25,
    reducedMotion: () => true, scheduleFrame: () => 1, cancelFrame() {},
  });
  const shown = () => map.session.presented.getSnapshot()!;
  function display(action?: () => void) {
    return new Promise<void>((resolve, reject) => {
      const previous = shown();
      const done = map.session.presented.subscribe(frame => {
        if (!frame || frame === previous) return;
        done();
        clearTimeout(timer);
        resolve();
      });
      const timer = setTimeout(() => { done(); reject(new Error('No projected frame')); }, 3000);
      action?.();
    });
  }
  const pointer = (x: number, y: number, pointerId = 1) => ({ clientX: x + 10, clientY: y + 20, pointerId, button: 0 });
  function close(actual: number[] | null, expected: number[]) {
    assert.ok(actual && actual.every((x, i) => Math.abs(x - expected[i]) < 1e-7), JSON.stringify({ actual, expected }));
  }
  try {
    await display();
    const anchor = shown().unproject([90, 60])!;
    canvas.dispatch('pointerdown', pointer(90, 60));
    await display(() => canvas.dispatch('pointermove', pointer(111.25, 80.5)));
    canvas.dispatch('pointerup', pointer(111.25, 80.5));
    close(shown().project(anchor), [111.25, 80.5]);
    await display(() => canvas.dispatch('wheel', { ...pointer(111.25, 80.5), deltaY: -150 }));
    close(shown().project(anchor), [111.25, 80.5]);
    assert.equal(shown().view.zoom, 4.5);

    canvas.dispatch('pointerdown', pointer(81.25, 80.5));
    canvas.dispatch('pointerdown', pointer(141.25, 80.5, 2));
    await display(() => canvas.dispatch('pointermove', pointer(161.25, 140.5, 2)));
    canvas.dispatch('pointerup', pointer(161.25, 140.5, 2));
    canvas.dispatch('pointerup', pointer(81.25, 80.5));
    close(shown().project(anchor), [121.25, 110.5]);

    await display(() => canvas.dispatch('keydown', { key: 'ArrowRight' }));
    close(shown().project(anchor), [21.25, 110.5]);
    const start = shown().view;
    // A zoom of one level around the marker moves the center halfway to it.
    const target = shown().unproject([(126.5 + 21.25) / 2, (90.5 + 110.5) / 2])!;
    const ease = map.controller.motion.easeTo(start, { center: target, zoom: start.zoom + 1, durationMs: 250 }, 0);
    const mid = ease.sample(125)!.view;
    const k = 1 - 2 ** (start.zoom - mid.zoom);
    close(shown().project(mid.center), [126.5 + (21.25 - 126.5) * k, 90.5 + (110.5 - 90.5) * k]);
    const inertia = map.controller.motion.panInertia(start, [500, 0], 0);
    const end = inertia.sample(inertia.durationMs)!;
    close(shown().project(end.view.center), [126.5 - 15, 90.5]);
    const flight = map.controller.motion.flyTo(start, { center: [12, 52], zoom: 6, durationMs: 300 }, 0);
    assert.ok(flight.sample(150)!.view.zoom < 6);
    close(flight.sample(300)!.view.center, [12, 52]);

    // Dragging past the orthographic horizon cannot replace the valid view.
    await display(() => map.update({
      center: [0, 0], zoom: 0, bearing: 0,
      crs: {
        projjson: { type: 'ProjectedCRS', base_crs: { datum }, conversion: { method: { name: 'Orthographic' },
          parameters: [{ name: 'Latitude of natural origin', value: 0 }, { name: 'Longitude of natural origin', value: 0 }] } },
        tileMatrixSet: { origin: [-2e7, 2e7], extentAtZoom0: 4e7 },
      },
    }));
    const before = shown();
    map.update({ center: [180, 0] });
    await nextTurn();
    assert.equal(shown(), before);
    canvas.dispatch('pointerdown', pointer(90, 80));
    canvas.dispatch('pointermove', pointer(240, 80));
    await nextTurn();
    assert.equal(shown(), before);
    assert.equal(rejected, 1);
    await display(() => canvas.dispatch('pointermove', pointer(100, 80)));
    canvas.dispatch('pointerup', pointer(100, 80));
    close(shown().project([0, 0]), [136.5, 90.5]);

    await display(() => map.update({ crs: undefined, center: [0, 0], zoom: 4 }));
    const origin = shown().project([0, 0])!;
    await display(() => canvas.dispatch('keydown', { key: 'ArrowRight' }));
    close(shown().project([0, 0]), [origin[0] - 100, origin[1]]);
  } finally {
    map.dispose();
  }
}

// Run the actual progressive loader with no animation ticks, including a second camera.
{
  const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
  const calls: string[] = [];
  const style = {
    version: 8 as const,
    sources: { v: { type: 'vector' as const, url: 'meta' } },
    layers: [{ id: 'dots', type: 'circle' as const, source: 'v', 'source-layer': 'points' }],
  };
  const session = createMapSession({ wasm, loadResource: async url => {
    calls.push(url);
    return url === 'meta' ? new TextEncoder().encode(JSON.stringify({ tiles: ['tile/{z}/{x}/{y}'] })) : null;
  } });
  const canvas = mockCanvas();
  const controller = attachMapCanvas(session, canvas as unknown as HTMLCanvasElement, {
    scheduleFrame: () => 1, cancelFrame() {},
  });
  try {
    for (const lng of [22.5, 67.5]) {
      const ready = Promise.withResolvers<void>();
      const stop = session.presented.subscribe(map => {
        if (map?.view.center[0] === lng && !map.isLoading) ready.resolve();
      });
      const timeout = setTimeout(() => ready.reject(Error('waiting for a display refresh')), 3000);
      try {
        const result = await session.submit({ style, view: { ...defaultView, zoom: 3, center: [lng, -20] } });
        assert.notEqual(result.status, 'rejected');
        await ready.promise;
      } finally {
        clearTimeout(timeout);
        stop();
      }
    }
    assert.deepEqual(calls, ['meta', 'tile/3/4/4', 'tile/3/5/4']);
    assert.ok(canvas.puts.length >= 2);
  } finally {
    controller.dispose();
    session.dispose();
  }
}

// A complete-frame draw waiting on a stale tile must not block the next camera.
{
  const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
  const stalled = Promise.withResolvers<null>();
  const calls: string[] = [];
  let first: AbortSignal | undefined;
  const session = createMapSession({ wasm, progressive: false, loadResource: async (url, signal) => {
    calls.push(url);
    if (calls.length !== 1) return null;
    first = signal;
    return stalled.promise;
  } });
  const style = {
    version: 8 as const,
    sources: { v: { type: 'vector' as const, tiles: ['tile/{z}/{x}/{y}'] } },
    layers: [{ id: 'dots', type: 'circle' as const, source: 'v', 'source-layer': 'points' }],
  };
  const canvas = mockCanvas();
  const controller = attachMapCanvas(session, canvas as unknown as HTMLCanvasElement, {
    scheduleFrame: () => 1, cancelFrame() {},
  });
  const submit = (lng: number) => session.submit({ style, view: { ...defaultView, zoom: 3, center: [lng, -20] } });
  try {
    await submit(22.5);
    await nextTurn();
    assert.deepEqual(calls, ['tile/3/4/4']);
    await submit(67.5);
    await nextTurn();
    assert.deepEqual(calls, ['tile/3/4/4', 'tile/3/5/4']);
    assert.ok(first?.aborted);
    assert.equal(canvas.puts.length, 1);
    assert.equal(session.presented.getSnapshot()?.view.center[0], 67.5);
  } finally {
    stalled.resolve(null);
    controller.dispose();
    session.dispose();
  }
}

// 3. ResizeObserver, pointer drag + inertia, pinch, wheel, double-click, keyboard, and reduced motion.
{
  const canvas = mockCanvas(400, 300);
  let clock = 0;
  let reduced = false;
  let dpr = 2;
  const scheduled = new Map<number, FrameRequestCallback>();
  let nextId = 1;
  const step = (dt: number) => {
    clock += dt;
    const entries = [...scheduled.entries()];
    scheduled.clear();
    for (const [, cb] of entries) cb(clock);
  };

  let currentView: View = { center: [0, 0], zoom: 4, bearing: 0, width: 400, height: 300, pixelRatio: 2 };
  const proposals: View[] = [];
  const resizes: { width: number; height: number; pixelRatio: number }[] = [];
  let roCallback: ((entries: any[]) => void) | undefined;
  let roDisconnected = false;
  class MockRO {
    constructor(cb: (entries: any[]) => void) { roCallback = cb; }
    observe() {}
    unobserve() {}
    disconnect() { roDisconnected = true; }
  }

  const fakeSession: MapSession = {
    presented: { getSnapshot: () => ({ view: currentView } as unknown as PresentedMap), subscribe: () => () => {} },
    async submit() { return { status: 'unchanged', revision: 1, diagnostics: [] }; },
    subscribe: () => () => {},
    async render() { return undefined; },
    presentFrame: () => false,
    present: () => false,
    dispose() {},
  };

  const controller = attachMapCanvas(fakeSession, canvas as unknown as HTMLCanvasElement, {
    getView: () => currentView,
    onViewChange: v => { currentView = v; proposals.push(v); },
    onResize: size => { resizes.push(size); currentView = { ...currentView, ...size }; },
    now: () => clock,
    reducedMotion: () => reduced,
    pixelRatio: () => dpr,
    scheduleFrame: cb => { const id = nextId++; scheduled.set(id, cb); return id; },
    cancelFrame: id => { scheduled.delete(id); },
    ResizeObserver: MockRO as unknown as typeof ResizeObserver,
  });

  // Initial resize reported once.
  assert.deepEqual(resizes, [{ width: 400, height: 300, pixelRatio: 2 }]);
  roCallback!([{ contentRect: { width: 400, height: 300 } }]);
  assert.equal(resizes.length, 1, 'duplicate size is ignored');
  dpr = 1;
  roCallback!([{ contentRect: { width: 500, height: 300 } }]);
  assert.deepEqual(resizes[1], { width: 500, height: 300, pixelRatio: 1 });

  // Pointer drag pans east when dragging left, and releases with inertia animation.
  const startLng = currentView.center[0];
  canvas.dispatch('pointerdown', { pointerId: 1, pointerType: 'mouse', button: 0, clientX: 210, clientY: 170 });
  clock += 16;
  canvas.dispatch('pointermove', { pointerId: 1, pointerType: 'mouse', button: 0, clientX: 160, clientY: 170 });
  assert.ok(currentView.center[0] > startLng, 'dragging left pans east');
  const lngAtRelease = currentView.center[0];
  clock += 16;
  canvas.dispatch('pointerup', { pointerId: 1, pointerType: 'mouse', button: 0, clientX: 160, clientY: 170 });
  step(50);
  assert.ok(currentView.center[0] > lngAtRelease, 'inertia continues panning after release');

  // Holding still before the release leaves the map where it is.
  canvas.dispatch('pointerdown', { pointerId: 1, pointerType: 'mouse', button: 0, clientX: 210, clientY: 170 });
  for (const clientX of [185, 160]) {
    clock += 16;
    canvas.dispatch('pointermove', { pointerId: 1, pointerType: 'mouse', button: 0, clientX, clientY: 170 });
  }
  clock += 1000;
  const held = currentView.center[0];
  canvas.dispatch('pointerup', { pointerId: 1, pointerType: 'mouse', button: 0, clientX: 160, clientY: 170 });
  step(50);
  step(500);
  assert.equal(currentView.center[0], held, 'no inertia after a pause');

  // Wheel zooms in around cursor and prevents default scrolling.
  const zoomBeforeWheel = currentView.zoom;
  const wheelPrevented = canvas.dispatch('wheel', { deltaMode: 0, deltaY: -150, clientX: 260, clientY: 170 });
  assert.equal(wheelPrevented, true);
  assert.ok(currentView.zoom > zoomBeforeWheel);

  // Two-finger pinch doubles zoom when distance doubles.
  const zoomBeforePinch = currentView.zoom;
  canvas.dispatch('pointerdown', { pointerId: 10, pointerType: 'touch', button: 0, clientX: 210, clientY: 170 });
  canvas.dispatch('pointerdown', { pointerId: 11, pointerType: 'touch', button: 0, clientX: 310, clientY: 170 });
  canvas.dispatch('pointermove', { pointerId: 11, pointerType: 'touch', button: 0, clientX: 410, clientY: 170 });
  assert.ok(Math.abs(currentView.zoom - (zoomBeforePinch + 1)) < 1e-6);
  canvas.dispatch('pointerup', { pointerId: 10, pointerType: 'touch', button: 0, clientX: 210, clientY: 170 });
  canvas.dispatch('pointerup', { pointerId: 11, pointerType: 'touch', button: 0, clientX: 410, clientY: 170 });

  // Commands start from the current view, and the next gesture takes over.
  const from = currentView;
  controller.flyTo({ center: [from.center[0] + 40, 0], zoom: 6 });
  step(100);
  assert.ok(currentView.center[0] > from.center[0] && currentView.center[0] < from.center[0] + 40);
  canvas.dispatch('wheel', { deltaMode: 0, deltaY: 10, clientX: 260, clientY: 170 });
  const interrupted = currentView;
  step(5000);
  assert.equal(currentView, interrupted);
  controller.easeTo({ bearing: 20 });
  step(500);
  assert.equal(currentView.bearing, 20);
  assert.equal(currentView.zoom, interrupted.zoom);

  // Reduced motion: double-click and keyboard jump immediately without animation frames.
  reduced = true;
  controller.flyTo({ center: [10, 10], zoom: 5, bearing: 0 });
  step(1);
  assert.deepEqual([currentView.center, currentView.zoom], [[10, 10], 5]);
  scheduled.clear();
  const zoomBeforeDbl = currentView.zoom;
  canvas.dispatch('dblclick', { clientX: 260, clientY: 170, shiftKey: false });
  assert.ok(Math.abs(currentView.zoom - (zoomBeforeDbl + 1)) < 1e-6);
  assert.equal(scheduled.size, 0);

  const keyPrevented = canvas.dispatch('keydown', { key: '-', shiftKey: false });
  assert.equal(keyPrevented, true);
  assert.ok(Math.abs(currentView.zoom - zoomBeforeDbl) < 1e-6);

  // Teardown removes every listener and disconnects ResizeObserver.
  controller.dispose();
  controller.dispose();
  controller.flyTo({ zoom: 1 });
  assert.equal(scheduled.size, 0);
  assert.equal(roDisconnected, true);
  assert.equal(canvas.listenerCount(), 0);
}

// A paused or cancelled drag needs an exact final render even without a new submission.
for (const end of ['pointerup', 'pointercancel', 'lostpointercapture', 'inertia', 'pinch']) {
  const canvas = mockCanvas();
  const start: View = { center: [5, 10], zoom: 5, width: 200, height: 100 };
  let view = start;
  let proposals = 0;
  let projection: 'mercator' | 'globe' | 'vertical-perspective' = 'mercator';
  let tick: FrameRequestCallback | undefined;
  let clock = 0;
  const hints: unknown[] = [];
  const session = {
    subscribe() { return () => {}; },
    async render(_time, hint) { hints.push(hint?.panOrigin); return undefined; },
  } as MapSession;
  const host = attachMapCanvas(session, canvas as unknown as HTMLCanvasElement, {
    getView: () => view,
    onViewChange(v) { proposals++; view = v; host.scheduleDraw(); },
    projection: () => projection, inertia: end === 'inertia', reducedMotion: () => false,
    now: () => clock,
    scheduleFrame(cb) { tick = cb; return 1; },
    cancelFrame() { tick = undefined; },
  });
  async function run() {
    const cb = tick;
    tick = undefined;
    assert.ok(cb);
    cb(clock);
    await Promise.resolve();
  }
  try {
    await Promise.resolve();
    await Promise.resolve();
    assert.deepEqual(hints, [undefined]);
    const pointer = { pointerId: 1, button: 0, clientX: 55, clientY: 55 };
    canvas.dispatch('pointerdown', pointer);
    clock = 20;
    canvas.dispatch('pointermove', { ...pointer, clientX: 60.4 });
    await run();
    assert.deepEqual(hints.at(-1), start);
    // The 5.4 px gesture must reach the application without rounding.
    assert.ok(Math.abs((start.center[0] - view.center[0]) * (512 * 2 ** start.zoom) / 360 - 5.4) < 1e-9);
    if (end === 'pointerup') {
      // A controlled host can change the viewport without an onResize callback.
      let x = 60.4;
      for (const change of [{ width: 240 }, { height: 120 }, { pixelRatio: 1.5 }]) {
        view = { ...view, ...change };
        const origin = view;
        for (const dx of [2.1, 3.3]) {
          x += dx;
          canvas.dispatch('pointermove', { ...pointer, clientX: x });
          await run();
          assert.deepEqual(hints.at(-1), origin, 'keep the new grid for subsequent moves');
        }
      }
    }
    if (end === 'pointercancel') {
      // A host can switch projections before the next draw of an active gesture.
      for (const mode of ['globe', 'vertical-perspective'] as const) {
        projection = mode;
        host.scheduleDraw();
        await run();
        assert.equal(hints.at(-1), undefined, mode);
      }
    }
    const beforeRelease = proposals;
    if (end === 'pinch') canvas.dispatch('pointerdown', { ...pointer, pointerId: 2 });
    else canvas.dispatch(end === 'inertia' ? 'pointerup' : end, pointer);
    if (end === 'inertia') {
      clock = 36;
      await run();
      assert.deepEqual(hints.at(-1), start);
      clock = 2500;
    }
    if (end === 'inertia') await run();
    else await Promise.resolve();
    assert.equal(hints.at(-1), undefined, end);
    if (end !== 'inertia') assert.equal(proposals, beforeRelease, 'settlement only needs a draw');
  } finally { host.dispose(); }
}

// The next drag counts its pixels from the same origin, unless the pixel grid changed in between.
{
  const canvas = mockCanvas();
  const start: View = { center: [5, 10], zoom: 5, width: 200, height: 100 };
  let view = start;
  let tick: FrameRequestCallback | undefined;
  const hints: unknown[] = [];
  const session = {
    subscribe() { return () => {}; },
    async render(_time, hint) { hints.push(hint?.panOrigin); return undefined; },
  } as MapSession;
  const host = attachMapCanvas(session, canvas as unknown as HTMLCanvasElement, {
    getView: () => view, onViewChange(v) { view = v; host.scheduleDraw(); }, inertia: false,
    scheduleFrame(cb) { tick = cb; return 1; }, cancelFrame() { tick = undefined; },
  });
  async function drag() {
    const pointer = { pointerId: 1, button: 0, clientX: 55, clientY: 55 };
    const from = view;
    canvas.dispatch('pointerdown', pointer);
    canvas.dispatch('pointermove', { ...pointer, clientX: 60.4 });
    await Promise.resolve();
    const cb = tick;
    tick = undefined;
    cb!(0);
    const origin = hints.at(-1);
    await Promise.resolve();
    canvas.dispatch('pointerup', pointer);
    await new Promise(done => setTimeout(done));
    assert.equal(hints.at(-1), undefined, 'rest at the exact view');
    return { from, origin };
  }
  try {
    assert.deepEqual((await drag()).origin, start);
    assert.deepEqual((await drag()).origin, start);
    for (const change of [{ zoom: 6 }, { width: 240 }, { height: 120 }, { pixelRatio: 1.5 }, { zoom: 20 }]) {
      view = { ...view, ...change };
      const { from, origin } = await drag();
      assert.deepEqual(origin, from);
      assert.deepEqual((await drag()).origin, from);
    }
    view = { ...view, center: [100, 10] };
    const { from, origin } = await drag();
    assert.deepEqual(origin, from, 'too far to count pixels');
  } finally { host.dispose(); }
}

// pixelPan: false draws the exact view throughout a drag.
{
  const canvas = mockCanvas();
  let view: View = { center: [0, 0], zoom: 5, width: 200, height: 100 };
  let tick: FrameRequestCallback | undefined;
  const hints: unknown[] = [];
  const session = {
    subscribe() { return () => {}; },
    async render(_time, hint) { hints.push(hint); return undefined; },
  } as MapSession;
  const host = attachMapCanvas(session, canvas as unknown as HTMLCanvasElement, {
    getView: () => view,
    onViewChange(v) { view = v; host.scheduleDraw(); },
    pixelPan: false,
    scheduleFrame(cb) { tick = cb; return 1; },
    cancelFrame() { tick = undefined; },
  });
  try {
    // The initial draw runs in a microtask. Only the requested drag draw needs a frame.
    await Promise.resolve();
    await Promise.resolve();
    assert.deepEqual(hints, [undefined]);
    canvas.dispatch('pointerdown', { pointerId: 1, button: 0, clientX: 55, clientY: 55 });
    canvas.dispatch('pointermove', { pointerId: 1, button: 0, clientX: 65, clientY: 55 });
    assert.ok(tick);
    tick(16);
    await Promise.resolve();
    assert.ok(view.center[0] < 0);
    assert.deepEqual(hints, [undefined, undefined]);
  } finally { host.dispose(); }
}

// 4. Pixel ratio changes without a resize, border and padding, and touch-action.
{
  const globals = globalThis as any;
  const saved = { matchMedia: globals.matchMedia, getComputedStyle: globals.getComputedStyle, devicePixelRatio: globals.devicePixelRatio };
  const queries: { media: string; listeners: Set<() => void> }[] = [];
  globals.matchMedia = (media: string) => {
    const query = { media, listeners: new Set<() => void>() };
    queries.push(query);
    return {
      matches: false,
      addEventListener: (_: string, fn: () => void) => query.listeners.add(fn),
      removeEventListener: (_: string, fn: () => void) => query.listeners.delete(fn),
    };
  };
  globals.getComputedStyle = () => ({
    borderLeftWidth: '10px', borderTopWidth: '20px', borderRightWidth: '10px', borderBottomWidth: '20px',
    paddingLeft: '5px', paddingTop: '6px', paddingRight: '5px', paddingBottom: '4px',
  });
  globals.devicePixelRatio = 1;
  try {
    const session: MapSession = {
      presented: { getSnapshot: () => undefined, subscribe: () => () => {} },
      async submit() { return { status: 'unchanged', revision: 1, diagnostics: [] }; },
      subscribe: () => () => {},
      async render() { return undefined; },
      presentFrame: () => false,
      present: () => false,
      dispose() {},
    };
    const start: View = { center: [0, 0], zoom: 4, bearing: 0, width: 400, height: 300, pixelRatio: 1 };
    let view = start;
    const resizes: unknown[] = [];
    const canvas = mockCanvas(430, 350);
    const attach = () => attachMapCanvas(session, canvas as unknown as HTMLCanvasElement, {
      getView: () => view,
      onViewChange: v => { view = v; },
      onResize: size => resizes.push(size),
      scheduleFrame: () => 1,
      cancelFrame: () => {},
    });
    const controller = attach();
    assert.deepEqual(resizes, [{ width: 400, height: 300, pixelRatio: 1 }], 'border and padding are not part of the map');
    for (const ratio of [2, 1.5]) {
      globals.devicePixelRatio = ratio;
      for (const fn of [...queries.at(-1)!.listeners]) fn();
      assert.deepEqual(resizes.at(-1), { width: 400, height: 300, pixelRatio: ratio });
      assert.equal(queries.at(-1)!.media, `(resolution: ${ratio}dppx)`);
    }
    assert.equal(resizes.length, 3);

    // The canvas starts at (10, 20), so its content center is (225, 196). Zooming there keeps the center.
    canvas.dispatch('wheel', { deltaMode: 0, deltaY: -150, clientX: 225, clientY: 196 });
    assert.ok(view.zoom > start.zoom);
    assert.ok(Math.abs(view.center[0]) < 1e-9 && Math.abs(view.center[1]) < 1e-9);

    assert.equal(canvas.style.touchAction, 'none');
    controller.dispose();
    assert.equal(canvas.style.touchAction, '');
    assert.equal(queries.reduce((n, q) => n + q.listeners.size, 0), 0);

    canvas.style.touchAction = 'pan-y';
    attach().dispose();
    assert.equal(canvas.style.touchAction, 'pan-y', 'an application value is kept');

    // A click focuses the canvas for the keyboard only if it has a tabindex.
    canvas.tabIndex = 3;
    attach().dispose();
    assert.equal(canvas.tabIndex, 3, 'an application tabindex is kept');
    canvas.tabIndex = -1;
    const focusable = attach();
    assert.equal(canvas.tabIndex, 0);

    // A resize during a drag keeps the new size and goes on from the current view.
    // Dragging reuses cached border/padding insets instead of calling getComputedStyle per move.
    const at = (id: number, x: number, y: number) => ({ pointerId: id, pointerType: 'touch', button: 0, clientX: x, clientY: y });
    let styleReads = 0;
    const prevGetComputedStyle = globals.getComputedStyle;
    globals.getComputedStyle = (...args: unknown[]) => {
      styleReads++;
      return (prevGetComputedStyle as (...a: unknown[]) => unknown)(...args);
    };
    view = start;
    canvas.dispatch('pointerdown', at(1, 200, 150));
    assert.equal(styleReads, 1, 'pointerdown refreshes canvas insets once');
    canvas.dispatch('pointermove', at(1, 210, 150));
    const dragged = view.center[0];
    view = { ...view, width: 600 };
    canvas.dispatch('pointermove', at(1, 220, 150));
    assert.equal(styleReads, 1, 'pointermove reuses cached canvas insets');
    assert.equal(view.width, 600);
    assert.ok(Math.abs(view.center[0] - 2 * dragged) < 1e-9);
    canvas.dispatch('pointerup', at(1, 220, 150));
    globals.getComputedStyle = prevGetComputedStyle;

    // Lifting one of three fingers does not turn or zoom the map.
    view = start;
    canvas.dispatch('pointerdown', at(1, 100, 150));
    canvas.dispatch('pointerdown', at(2, 300, 150));
    canvas.dispatch('pointerdown', at(3, 300, 250));
    canvas.dispatch('pointerup', at(1, 100, 150));
    canvas.dispatch('pointermove', at(2, 300, 150));
    assert.ok(Math.abs(view.zoom - start.zoom) < 1e-9 && Math.abs(view.bearing!) < 1e-9);
    // The two that are left still pinch.
    canvas.dispatch('pointermove', at(2, 300, 50));
    assert.ok(Math.abs(view.zoom - (start.zoom + 1)) < 1e-9);
    focusable.dispose();
    assert.equal(canvas.tabIndex, -1);
  } finally {
    Object.assign(globals, saved);
  }
}

// 5. Pure DisplaySession (async readImage + presentFrame) and custom presenters.
{
  // 5a. Pure DisplaySession (no .present() and no frame.image) works with the default 2D CanvasPresenter.
  {
    const canvas = mockCanvas();
    const scheduled = new Map<number, FrameRequestCallback>();
    let nextId = 1;
    const runFrame = () => {
      const entries = [...scheduled.entries()];
      scheduled.clear();
      for (const [, cb] of entries) cb(0);
    };
    let readCalls = 0;
    let presentFrameCalls = 0;
    const img = makeImage(32, 32);
    const displaySession: DisplaySession = {
      presented: { getSnapshot: () => undefined, subscribe: () => () => {} },
      async submit() { return { status: 'unchanged', revision: 1, diagnostics: [] }; },
      subscribe: () => () => {},
      async render() {
        return {
          ...makeDisplayFrame(1, img),
          async readImage() { readCalls++; return img; },
        };
      },
      presentFrame(_frame, commit) {
        presentFrameCalls++;
        commit();
        return true;
      },
      retryFailed: () => false,
      dispose() {},
    };
    const controller = attachMapCanvas(displaySession, canvas as unknown as HTMLCanvasElement, {
      scheduleFrame: cb => { const id = nextId++; scheduled.set(id, cb); return id; },
      cancelFrame: id => { scheduled.delete(id); },
    });
    runFrame();
    for (let i = 0; i < 6; i++) await Promise.resolve();
    assert.equal(readCalls, 1);
    assert.equal(presentFrameCalls, 1);
    assert.equal(canvas.puts.length, 1);
    assert.equal(canvas.width, 32);
    controller.dispose();
    assert.equal(canvas.listenerCount(), 0);
  }

  // 5b. A custom presenter: accepted, stale and skipped frames, errors, disposal and ownership.
  {
    const canvas = mockCanvas();
    const scheduled = new Map<number, FrameRequestCallback>();
    let nextId = 1;
    const runFrame = async () => {
      const entries = [...scheduled.values()];
      scheduled.clear();
      for (const cb of entries) cb(0);
      for (let i = 0; i < 8; i++) await Promise.resolve();
    };
    let seq = 0;
    let fading = false;
    let accept = true;
    let commits = 0;
    let drawn = 0;
    let disposals = 0;
    const errors: unknown[] = [];
    const session: DisplaySession = {
      presented: { getSnapshot: () => undefined, subscribe: () => () => {} },
      async submit() { return { status: 'unchanged', revision: 1, diagnostics: [] }; },
      subscribe: () => () => {},
      async render() { return makeDisplayFrame(++seq, makeImage(48, 24), fading); },
      presentFrame(_frame, commit) {
        commits++;
        if (accept) commit();
        return accept;
      },
      retryFailed: () => false,
      dispose() {},
    };
    let present: DisplayPresenter['present'] = (_frame, commit) => commit(() => { drawn++; });
    const presenter: DisplayPresenter = {
      present: (frame, commit) => present(frame, commit),
      reset() {},
      dispose() { disposals++; },
    };
    const options: MapCanvasOptions = {
      presenter,
      onError: error => errors.push(error),
      scheduleFrame: cb => { const id = nextId++; scheduled.set(id, cb); return id; },
      cancelFrame: id => { scheduled.delete(id); },
    };
    const controller = attachMapCanvas(session, canvas as unknown as HTMLCanvasElement, options);
    assert.equal(controller.presenter, presenter);
    await runFrame();
    assert.deepEqual([commits, drawn, scheduled.size], [1, 1, 0]);

    // A frame of a fade that was not shown, stale or skipped by the presenter, still asks for the next one.
    fading = true;
    accept = false;
    controller.scheduleDraw();
    await runFrame();
    assert.deepEqual([commits, drawn, scheduled.size], [2, 1, 1]);
    accept = true;
    const commitNow = present;
    present = () => false;
    await runFrame();
    assert.deepEqual([commits, drawn, scheduled.size], [2, 1, 1]);
    present = commitNow;
    fading = false;
    await runFrame();
    assert.deepEqual([commits, drawn, scheduled.size], [3, 2, 0]);

    // A failure is reported once, without retrying on every animation frame.
    fading = true;
    present = async () => { throw new Error('present-boom'); };
    controller.scheduleDraw();
    await runFrame();
    assert.deepEqual([errors.length, scheduled.size], [1, 0]);

    // A commit after disposal does not reach the session.
    let prepared: (() => void) | undefined;
    let committed: boolean | undefined;
    present = async (_frame, commit) => {
      await new Promise<void>(resolve => { prepared = resolve; });
      return committed = commit(() => { drawn++; });
    };
    controller.scheduleDraw();
    await runFrame();
    controller.dispose();
    prepared!();
    for (let i = 0; i < 4; i++) await Promise.resolve();
    assert.deepEqual([committed, commits, drawn, scheduled.size], [false, 3, 2, 0]);
    assert.equal(disposals, 0, 'controller must not dispose a caller-supplied presenter');
  }
}

// 6. WorkerMapSession attaches directly to attachMapCanvas without adapters.
{
  const canvas = mockCanvas(320, 240);
  const scheduled = new Map<number, FrameRequestCallback>();
  let nextId = 1;
  const runFrame = async () => {
    const entries = [...scheduled.entries()];
    scheduled.clear();
    for (const [, cb] of entries) cb(0);
    for (let i = 0; i < 6; i++) await Promise.resolve();
  };
  let view: Required<View> = {
    center: [10, 20], zoom: 2, bearing: 0, width: 320, height: 240, pixelRatio: 1, margin: 0,
  };
  let displayed: WorkerPresentedMap | undefined;
  let seq = 0;
  const workerSession: WorkerMapSession = {
    presented: { getSnapshot: () => displayed, subscribe: () => () => {} },
    async submit() { return { status: 'unchanged', revision: 1, diagnostics: [] }; },
    subscribe: () => () => {},
    async render() { return makeMapFrame(++seq, makeImage(320, 240)); },
    presentFrame(frame, commit) {
      commit();
      displayed = {
        revision: frame.revision,
        sequence: frame.sequence,
        view,
        async project() { return null; },
        async unproject() { return null; },
        async queryRenderedFeatures() { return { features: [], truncated: false }; },
      };
      return true;
    },
    present(frame, draw) { return this.presentFrame(frame, () => draw(frame.image)); },
    dispose() {},
  };

  let proposed: View | undefined;
  const controller = attachMapCanvas(workerSession, canvas as unknown as HTMLCanvasElement, {
    projection: 'globe',
    onViewChange: v => { proposed = v; view = { ...view, ...v }; },
    scheduleFrame: cb => { const id = nextId++; scheduled.set(id, cb); return id; },
    cancelFrame: id => { scheduled.delete(id); },
  });
  await runFrame();
  assert.equal(canvas.puts.length, 1);
  assert.equal(displayed?.sequence, 1);
  canvas.dispatch('wheel', { deltaMode: 0, deltaY: -150, clientX: 200, clientY: 100 });
  assert.ok(proposed && proposed.zoom > 2, 'gestures read view from WorkerMapSession.presented');
  controller.dispose();
  assert.equal(canvas.listenerCount(), 0);
}

// Slow draws during a zoom or rotation lower the pixel ratio until the motion ends or pauses.
{
  const canvas = mockCanvas();
  let view: View = { center: [5, 10], zoom: 5, bearing: 0, width: 200, height: 100, pixelRatio: 2 };
  let clock = 0, cost = 60;
  const drawn: (number | undefined)[] = [];
  const invalidations: (() => void)[] = [];
  const session = {
    subscribe(f: () => void) { invalidations.push(f); return () => {}; },
    async render(_time, hint) {
      drawn.push(hint?.maxPixelRatio);
      clock += cost;
      return { ...makeMapFrame(drawn.length, makeImage(1, 1)), view };
    },
    presentFrame() { return true; },
  } as unknown as MapSession;
  const attach = (adaptivePixelRatio?: boolean) => attachMapCanvas(session, canvas as unknown as HTMLCanvasElement, {
    getView: () => view, onViewChange: v => { view = v; }, now: () => clock, adaptivePixelRatio,
    scheduleFrame: () => 1, cancelFrame() {},
  });
  const settle = async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); };
  const step = async (change: Partial<View>) => {
    drawn.length = 0;
    view = { ...view, ...change };
    for (const f of invalidations) f();
    await settle();
    return drawn.at(-1);
  };
  let host = attach();
  await settle();
  // Panning never lowers it, and neither does one slow draw.
  for (const x of [1, 2, 3]) assert.equal(await step({ center: [x, 10] }), undefined);
  for (const bearing of [1, 2]) assert.equal(await step({ bearing }), undefined);
  assert.equal(await step({ bearing: 3 }), 1.5);
  // It stays low when draws get faster, and for tiles that arrive in between.
  cost = 5;
  assert.equal(await step({ zoom: 5.1 }), 1.5);
  assert.equal(await step({}), 1.5);
  clock += 200;
  assert.equal(await step({}), 1.5);
  await new Promise(resolve => setTimeout(resolve, 5));
  assert.equal(drawn.at(-1), undefined, 'a pause draws sharply without a new submission');

  // A little too slow takes a smaller step, and an exception among fast draws does nothing.
  cost = 34;
  for (const bearing of [4, 5]) assert.equal(await step({ bearing }), undefined);
  assert.equal(await step({ bearing: 6 }), 1.75);
  clock += 200;
  await step({});
  await new Promise(resolve => setTimeout(resolve, 5));
  for (const bearing of [7, 8, 9, 10, 11]) {
    cost = bearing % 2 ? 5 : 60;
    assert.equal(await step({ bearing }), undefined);
  }

  // 30 frames per second is enough to stay sharp.
  cost = 33;
  for (const bearing of [12, 13, 14, 15]) assert.equal(await step({ bearing }), undefined);

  // The end of a gesture does not wait for a pause.
  cost = 60;
  const pointer = { pointerId: 1, button: 2, clientX: 55, clientY: 55 };
  canvas.dispatch('pointerdown', pointer);
  for (const x of [60, 65, 70]) {
    canvas.dispatch('pointermove', { ...pointer, clientX: x });
    await step({});
  }
  assert.equal(drawn.at(-1), 1.5);
  drawn.length = 0;
  canvas.dispatch('pointerup', pointer);
  await settle();
  assert.deepEqual(drawn, [undefined]);
  host.dispose();
  invalidations.length = 0;

  // At least three quarters of the ratio of the view remain, and never less than 1.25.
  for (const [pixelRatio, lowest] of [[3, 2.25], [2, 1.5], [1.5, 1.25], [1.25, undefined]] as const) {
    cost = 1000;
    host = attach();
    for (const bearing of [16, 17, 18, 19, 20]) await step({ bearing, pixelRatio });
    assert.equal(drawn.at(-1), lowest);
    host.dispose();
    invalidations.length = 0;
  }
  view = { ...view, pixelRatio: 2 };

  // Off, or without room below the ratio of the view.
  host = attach(false);
  for (const bearing of [20, 21, 22, 23]) assert.equal(await step({ bearing }), undefined);
  host.dispose();
  invalidations.length = 0;
  host = attach();
  for (const bearing of [30, 31, 32, 33]) assert.equal(await step({ bearing, pixelRatio: 1 }), undefined);
  host.dispose();
}

console.log('ok: browser canvas presenter, rAF scheduling, resize, gestures, inertia and teardown');
