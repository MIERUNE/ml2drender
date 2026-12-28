// Globe and vertical-perspective camera controls, motion, and attachMapCanvas integration tests.
// Verifies pixel-level anchor locking against real Wasm PresentedMap.project() / unproject().
// Run: node tests/globe-camera.ts
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  attachMapCanvas, createGlobeMotion, createMapSession, transformGlobeView, transformMercatorView,
  type GlobeProjection, type MapCanvasProjection, type MapSession, type PresentedMap, type StyleSpecification, type View,
} from '../src/index.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));

const styleFor = (projection: GlobeProjection): StyleSpecification => ({
  version: 8,
  projection: { type: projection },
  sources: {},
  layers: [{ id: 'bg', type: 'background', paint: { 'background-color': '#1b3b6f' } }],
});

async function presentView(session: MapSession, style: StyleSpecification, view: View): Promise<PresentedMap> {
  const out = await session.submit({ style, view });
  assert.ok(out.status === 'applied' || out.status === 'unchanged');
  const frame = await session.render();
  assert.ok(frame);
  assert.equal(session.present(frame, () => {}), true);
  return session.presented.getSnapshot()!;
}

// 1. Exact anchor locking against real Wasm project/unproject across zooms, bearings, DPRs,
//    antimeridian, transition zone (11..12), and vertical-perspective.
{
  const session = createMapSession({ wasm, cache: { ttlMs: Infinity } });
  const globeStyle = styleFor('globe');
  const vpStyle = styleFor('vertical-perspective');
  try {
    const cases: {
      name: string;
      projection: GlobeProjection;
      view: View;
      from: [number, number];
      to: [number, number];
      zoom?: number;
      bearing?: number;
    }[] = [
      {
        name: 'low-zoom globe drag near equator',
        projection: 'globe',
        view: { center: [10, 15], zoom: 1.5, bearing: 0, width: 400, height: 300, pixelRatio: 1 },
        from: [240, 130],
        to: [170, 180],
      },
      {
        name: 'mid-zoom globe drag with bearing and fractional DPR',
        projection: 'globe',
        view: { center: [139.7, 35.7], zoom: 4.5, bearing: 37, width: 320, height: 240, pixelRatio: 1.5 },
        from: [210, 90],
        to: [130, 150],
      },
      {
        name: 'globe pinch zoom + rotate around off-center anchor',
        projection: 'globe',
        view: { center: [-73.9, 40.7], zoom: 2.5, bearing: -25, width: 400, height: 300, pixelRatio: 2 },
        from: [250, 120],
        to: [190, 175],
        zoom: 4.0,
        bearing: 42,
      },
      {
        name: 'globe drag across antimeridian',
        projection: 'globe',
        view: { center: [175, 20], zoom: 3, bearing: 0, width: 400, height: 300, pixelRatio: 1 },
        from: [240, 140],
        to: [140, 155],
      },
      {
        name: 'globe high-latitude drag',
        projection: 'globe',
        view: { center: [15, 65], zoom: 3, bearing: -125, width: 360, height: 280, pixelRatio: 1 },
        from: [220, 120],
        to: [160, 165],
      },
      {
        name: 'globe zoom 11.25 transition drag + zoom',
        projection: 'globe',
        view: { center: [139.7, 35.7], zoom: 11.25, bearing: 20, width: 320, height: 240, pixelRatio: 1.5 },
        from: [200, 100],
        to: [150, 140],
        zoom: 11.75,
        bearing: -15,
      },
      {
        name: 'globe crossing out of transition (10.5 -> 12.5)',
        projection: 'globe',
        view: { center: [139.7, 35.7], zoom: 10.5, bearing: 10, width: 320, height: 240, pixelRatio: 1 },
        from: [210, 90],
        to: [140, 160],
        zoom: 12.5,
      },
      {
        name: 'globe crossing back into transition (12.5 -> 10.5)',
        projection: 'globe',
        view: { center: [139.7, 35.7], zoom: 12.5, bearing: -30, width: 320, height: 240, pixelRatio: 1 },
        from: [190, 110],
        to: [155, 135],
        zoom: 10.5,
      },
      {
        name: 'vertical-perspective remains spherical at zoom 14',
        projection: 'vertical-perspective',
        view: { center: [139.7, 35.7], zoom: 14, bearing: 15, width: 320, height: 240, pixelRatio: 1 },
        from: [210, 90],
        to: [145, 150],
        zoom: 14.5,
      },
    ];

    for (const c of cases) {
      const style = c.projection === 'globe' ? globeStyle : vpStyle;
      const before = await presentView(session, style, c.view);
      const anchor = before.unproject(c.from);
      assert.ok(anchor, `${c.name}: expected anchor on globe`);

      const proposed = transformGlobeView(c.view, {
        from: c.from,
        to: c.to,
        zoom: c.zoom,
        bearing: c.bearing,
        projection: c.projection,
      });
      const after = await presentView(session, style, proposed);
      const projected = after.project(anchor);
      assert.ok(projected, `${c.name}: anchor must remain visible`);
      const err = Math.hypot(projected[0] - c.to[0], projected[1] - c.to[1]);
      assert.ok(err < 1e-3, `${c.name}: expected < 1e-3 px error, got ${err} (projected=${projected}, to=${c.to})`);
    }
  } finally {
    session.dispose();
  }
}

// 2. Edge cases: no-op invariance, flat Mercator equivalence at z>=12, sky drag, limb drag, polar cap, validation.
{
  const base: View = { center: [10, 20], zoom: 1.5, width: 400, height: 300, pixelRatio: 1 };
  const noop = transformGlobeView(base, {});
  assert.deepEqual(noop, base);
  assert.equal('bearing' in noop, false, 'omitted bearing stays omitted on no-op');

  // High zoom (>= 12) for 'globe' matches transformMercatorView identically.
  const flat: View = { center: [139.7, 35.7], zoom: 13, bearing: 20, width: 400, height: 300, pixelRatio: 1.5 };
  assert.deepEqual(
    transformGlobeView(flat, { from: [250, 120], to: [180, 190], zoom: 14.2, bearing: 35 }),
    transformMercatorView(flat, { from: [250, 120], to: [180, 190], zoom: 14.2, bearing: 35 }),
  );

  // Dragging starting in outer space (sky outside zoom-0 disk) rotates smoothly without NaN or dead zone.
  const z0: View = { center: [0, 0], zoom: 0, width: 600, height: 400, pixelRatio: 1 };
  const skyPan = transformGlobeView(z0, { from: [10, 10], to: [110, 60] });
  assert.ok(skyPan.center[0] < 0 && skyPan.center[1] > 0, 'dragging sky right/down pans west/north');
  assert.ok(skyPan.center.every(Number.isFinite));

  // Dragging from center past the globe limb stays finite and moves in the right direction.
  const pastLimb = transformGlobeView(z0, { from: [300, 200], to: [580, 380] });
  assert.ok(pastLimb.center[0] < 0 && pastLimb.center[1] > 0);
  assert.ok(pastLimb.center.every(Number.isFinite));

  // Polar cap clamping keeps latitude within Web Mercator's polar bound and allows horizontal dragging.
  const polar: View = { center: [0, 84], zoom: 2, width: 400, height: 300, pixelRatio: 1 };
  const clamped = transformGlobeView(polar, { from: [200, 150], to: [250, 280] });
  assert.ok(clamped.center[1] <= 85.0511287798066 + 1e-9 && clamped.center[1] >= 84);
  assert.ok(clamped.center[0] < 0, 'horizontal drag remains responsive along polar cap');

  // Invalid projection throws TypeError.
  assert.throws(() => transformGlobeView(base, { projection: 'mercator' as unknown as GlobeProjection }), TypeError);
  assert.throws(() => createGlobeMotion('mercator' as unknown as GlobeProjection), TypeError);
}

// 3. createGlobeMotion preserves low-zoom latitude and glides inertia along the sphere.
{
  const motion = createGlobeMotion('globe');
  const start: View = { center: [0, 45], zoom: 0, width: 600, height: 600, pixelRatio: 1 };
  const ease = motion.easeTo(start, { center: [139.7, 35.7], zoom: 1, durationMs: 400 }, 1000);
  const mid = ease.sample(1200)!;
  assert.ok(mid && !mid.done);
  assert.ok(mid.view.center[1] > 35 && mid.view.center[1] < 45, 'globe easeTo does not squash zoom-0 latitude to 0');
  const end = ease.sample(1400)!;
  assert.ok(end && end.done);
  assert.deepEqual(end.view.center, [139.7, 35.7]);
  assert.equal(end.view.zoom, 1);

  const inertia = motion.panInertia(start, [-200, 100], 2000);
  const s1 = inertia.sample(2050)!;
  assert.ok(s1 && s1.view.center[0] > 0 && s1.view.center[1] > 45, 'inertia pans east and north from viewport center');
}

// 4. attachMapCanvas uses globe projection when configured statically or via dynamic getter.
{
  const listeners = new Map<string, Set<(e: any) => void>>();
  const canvas = {
    width: 400,
    height: 300,
    style: { touchAction: '' },
    tabIndex: -1,
    hasAttribute: () => false,
    removeAttribute() {},
    getContext: () => ({ putImageData() {} }),
    getBoundingClientRect: () => ({ left: 0, top: 0, width: 400, height: 300 }),
    addEventListener(type: string, fn: (e: any) => void) {
      let set = listeners.get(type);
      if (!set) listeners.set(type, set = new Set());
      set.add(fn);
    },
    removeEventListener(type: string, fn: (e: any) => void) { listeners.get(type)?.delete(fn); },
    dispatch(type: string, event: Record<string, unknown> = {}) {
      for (const fn of [...(listeners.get(type) ?? [])]) fn({ type, preventDefault() {}, ...event });
    },
  } as unknown as HTMLCanvasElement & { dispatch(type: string, event?: Record<string, unknown>): void };

  let mode: MapCanvasProjection = 'globe';
  let currentView: View = { center: [0, 30], zoom: 1, bearing: 0, width: 400, height: 300, pixelRatio: 1 };
  const fakeSession: MapSession = {
    presented: { getSnapshot: () => ({ view: currentView } as unknown as PresentedMap), subscribe: () => () => {} },
    async submit() { return { status: 'unchanged', revision: 1, diagnostics: [] }; },
    subscribe: () => () => {},
    async render() { return undefined; },
    presentFrame: () => false,
    present: () => false,
    dispose() {},
  };

  const controller = attachMapCanvas(fakeSession, canvas, {
    projection: () => mode,
    snapPanToPixels: true,
    getView: () => currentView,
    onViewChange: v => { currentView = v; },
    reducedMotion: () => true,
    scheduleFrame: () => 1,
    cancelFrame: () => {},
  });

  // Wheel zoom around off-center point matches transformGlobeView (and differs from Mercator at z=1).
  const beforeWheel = currentView;
  canvas.dispatch('wheel', { deltaMode: 0, deltaY: -150, clientX: 280, clientY: 110 });
  const expectedGlobe = transformGlobeView(beforeWheel, { from: [280, 110], zoom: beforeWheel.zoom + 0.5 });
  const mercatorCounterpart = transformMercatorView(beforeWheel, { from: [280, 110], zoom: beforeWheel.zoom + 0.5 });
  assert.deepEqual(currentView, expectedGlobe);
  assert.notDeepEqual(currentView.center, mercatorCounterpart.center);

  // Keyboard arrow uses center-anchored globe pan (does not fall in outer space at [0,0]).
  const beforeKey = currentView;
  canvas.dispatch('keydown', { key: 'ArrowUp', shiftKey: false });
  assert.deepEqual(
    currentView,
    transformGlobeView(beforeKey, { from: [200, 150], to: [200, 250] }),
  );

  // Switching mode dynamically to 'mercator' switches gesture math without detaching.
  mode = 'mercator';
  const beforeMercWheel = currentView;
  canvas.dispatch('wheel', { deltaMode: 0, deltaY: -150, clientX: 280, clientY: 110 });
  assert.deepEqual(
    currentView,
    transformMercatorView(beforeMercWheel, { from: [280, 110], zoom: beforeMercWheel.zoom + 0.5 }),
  );

  // Only Mercator gestures can reuse pixels on the flat output grid.
  for (const projection of ['mercator', 'globe', 'vertical-perspective'] as const) {
    mode = projection;
    const start: View = { center: [0, 30], zoom: 2, width: 400, height: 300, pixelRatio: 1.5 };
    currentView = start;
    const change = { from: [200, 150], to: [215.25, 143.75] } as const;
    const exact = projection === 'mercator'
      ? transformMercatorView(start, change)
      : transformGlobeView(start, { ...change, projection });
    canvas.dispatch('pointerdown', { pointerId: 1, button: 0, clientX: 200, clientY: 150 });
    canvas.dispatch('pointermove', { pointerId: 1, clientX: 215.25, clientY: 143.75 });
    assert.equal('pixelPanOrigin' in currentView, projection === 'mercator');
    if (projection !== 'mercator') assert.deepEqual(currentView, exact);
    canvas.dispatch('pointerup', { pointerId: 1 });
    assert.deepEqual(currentView, exact);
  }

  controller.dispose();
}

console.log('ok: globe-camera');
