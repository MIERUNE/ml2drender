import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';
import type {View} from '@ml2drender/wasm';
import {trajectory} from '../replay/trajectory.ts';
import {scene} from '../replay/scene.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));
const path = [...trajectory(12, 384)];
function red(data: Uint8ClampedArray) {
  let count = 0;
  for (let i = 0; i < data.length; i += 4) if (data[i] === 255 && data[i+3] === 255) count++;
  return count;
}

test('moving icons stay visible and follow fresh placement across integer zooms', async t => {
  let now = 0;
  t.mock.method(performance, 'now', () => now);
  const init = await scene(wasm);
  const moving = await init({symbolFadeDuration: 180});
  for (const {phase, view, time} of path) {
    now = time;
    const frame = await moving.renderView(view);
    const expected = await (await init()).renderView(view);
    assert.ok(red(expected.data) >= 150, phase);
    assert.ok(Buffer.from(frame.data).equals(Buffer.from(expected.data)), `${phase} at ${time} ms`);
  }
});

test('sprite arriving during motion fades in and settles at the latest camera', {timeout: 5000}, async t => {
  let now = 0;
  t.mock.method(performance, 'now', () => now);
  const gate = Promise.withResolvers<void>();
  const init = await scene(wasm, {wait: gate.promise});
  let wake = Promise.withResolvers<void>();
  const moving = await init({symbolFadeDuration: 180, onInvalidate: () => wake.resolve()});
  for (const {view, time} of path.slice(0, 4)) {
    now = time;
    const partial = await moving.renderView(view);
    assert.equal(red(partial.data), 0);
    assert.ok(partial.data.includes(255));
    assert.ok(moving.isLoading);
  }
  gate.resolve();
  const {view} = path[4];
  while (moving.isLoading) {
    await wake.promise;
    wake = Promise.withResolvers<void>();
    await moving.renderView(view);
  }
  assert.ok(moving.isFading);
  now += 90;
  const half = await moving.renderView(path[5].view);
  assert.ok(half.data.some((v, i) => i % 4 === 0 && Math.abs(v - 128) <= 2));
  now += 100;
  const last = path[6].view;
  const frame = await moving.renderView(last);
  assert.equal(moving.isFading, false);
  assert.ok(red(frame.data) >= 150);
  assert.ok(Buffer.from(frame.data).equals(Buffer.from((await (await init()).renderView(last)).data)));
});

// Resampling a line across a tile zoom moves the anchors by part of an icon.
// Compare coverage at the destination camera, without pinning exact anchors.
for (const [pixelRatio, bearing] of [[1, 0], [2, 27]]) {
  test(`line icons retain coverage through zoom transitions at DPR ${pixelRatio}, bearing ${bearing}`, async t => {
    let now = 0;
    t.mock.method(performance, 'now', () => now);
    const init = await scene(wasm, {style: {
      version: 8,
      sources: {road: {type: 'geojson', data: {type: 'LineString', coordinates: [[5, 10], [17.5, 10]]}}},
      layers: [{id: 'shields', type: 'symbol', source: 'road', layout: {
        'icon-image': 'square', 'symbol-placement': 'line', 'symbol-spacing': 40,
        'icon-rotation-alignment': 'viewport',
      }}],
    }});
    const moving = await init({symbolFadeDuration: 200});
    const view = (zoom: number): View => ({
      center: [11.25, 10], width: 320, height: 128, zoom, pixelRatio, bearing,
    });
    const frame = async (zoom: number, elapsed: number) => {
      now += elapsed;
      return (await moving.renderView(view(zoom))).data;
    };
    const low = 3.9999;
    const high = 4;
    await frame(low, 0);
    for (const zoom of [high, low]) {
      const start = await frame(zoom, 0);
      const end = (await (await init()).renderView(view(zoom))).data;
      const shared: number[] = [];
      const entering: number[] = [], leaving: number[] = [];
      for (let i = 3; i < start.length; i += 4) {
        if (start[i] >= 240 && end[i] >= 240) shared.push(i);
        if (start[i] === 0 && end[i] >= 240) entering.push(i);
        if (start[i] >= 240 && end[i] === 0) leaving.push(i);
      }
      assert.ok(shared.length && entering.length && leaving.length, 'expected overlapping and moving icons');
      for (const elapsed of [50, 100, 150]) {
        const pixels = await frame(zoom, 50);
        const dips = shared.filter(i => pixels[i] < 210).length;
        assert.equal(dips, 0, `${dips} shared pixels dimmed at z${zoom} after ${elapsed} ms`);
        // Shared coverage alone would also pass if both icons stayed fully visible.
        const alpha = elapsed / 200 * 255;
        assert.ok(entering.every(i => Math.abs(pixels[i] - alpha) <= 16), 'incoming opacity');
        assert.ok(leaving.every(i => Math.abs(pixels[i] - (255 - alpha)) <= 16), 'outgoing opacity');
        assert.ok(moving.isFading);
      }
      assert.ok(Buffer.from(await frame(zoom, 50)).equals(Buffer.from(end)), `settled frame at z${zoom}`);
      assert.equal(moving.isFading, false);
    }

    // Interrupt both directions before any placement has time to settle.
    for (const zoom of [high, low, high, low]) await frame(zoom, 30);
    const expected = (await (await init()).renderView(view(low))).data;
    assert.ok(Buffer.from(await frame(low, 200)).equals(Buffer.from(expected)), 'stale pixels after reversal');
    assert.equal(moving.isFading, false);
  });
}
