// project/unproject of a worker's host (TypeScript) against the core's ScreenCamera.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { projectPoint, unprojectPoint } from '../src/camera.ts';
import { createMapSession, type View } from '../src/index.ts';
import { frameCamera } from '../src/session.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
let seed = 7;
const random = (low: number, high: number) => {
  seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
  return low + (high - low) * seed / 2 ** 32;
};
const counts: Record<string, number> = {};
let hidden = 0;
for (const type of ['mercator', 'globe', 'vertical-perspective', 'identity'] as const) {
  const session = createMapSession({ wasm, progressive: false });
  const style = { version: 8, projection: { type }, sources: {}, layers: [] } as any;
  for (let i = 0; i < 60; i++) {
    // Every third globe is inside its transition to Mercator.
    const zoom = i % 3 ? random(-3, 20) : random(11, 12);
    const view: View = {
      center: [random(-200, 200), random(-89, 89)], zoom, bearing: random(-180, 180),
      width: Math.round(random(20, 90)), height: Math.round(random(20, 90)), pixelRatio: [1, 1.25, 1.5, 2][i % 4],
    };
    assert.equal((await session.submit({ style, view })).status, 'applied');
    const frame = (await session.render())!;
    assert.ok(session.presentFrame(frame, () => {}));
    const map = session.presented.getSnapshot()!, camera = frameCamera(frame)!;
    assert.ok(!('projjson' in camera));
    const at = JSON.stringify({ type, view });
    for (let n = 0; n < 12; n++) {
      const point = [random(-20, 110), random(-20, 110)] as const;
      const expected = map.unproject(point), actual = unprojectPoint(camera, point);
      assert.equal(actual === null, expected === null, `unproject ${point} ${at}`);
      const span = 360 / (512 * 2 ** camera.zoom); // Degrees per CSS pixel at the equator.
      if (expected && actual) {
        const turn = Math.abs(actual[0] - expected[0]) % 360;
        const lng = Math.min(turn, 360 - turn) * Math.cos(expected[1] * Math.PI / 180);
        assert.ok(Math.hypot(lng, actual[1] - expected[1]) < span * 1e-3 + 1e-9, `unproject ${point} ${expected} ${actual} ${at}`);
      }
      const places: (readonly [number, number])[] = [[random(-400, 400), random(-90, 90)]];
      if (expected) places.push(expected);
      for (const place of places) {
        const a = map.project(place), b = projectPoint(camera, place);
        assert.equal(b === null, a === null, `project ${place} ${at}`);
        if (a && b) {
          const size = Math.max(1, Math.abs(a[0]), Math.abs(a[1]));
          assert.ok(Math.hypot(a[0] - b[0], a[1] - b[1]) < 1e-3 + size * 1e-9, `project ${place} ${a} ${b} ${at}`);
          counts[type] = (counts[type] ?? 0) + 1;
        } else hidden++;
      }
    }
    for (const bad of [[NaN, 0], [0, 91], [Infinity, 0]] as const) assert.equal(projectPoint(camera, bad), null);
  }
  session.dispose();
}
assert.ok(hidden > 50);
console.log('ok: host coordinates match the core', counts, { hidden });
