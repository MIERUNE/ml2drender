import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';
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
  const init = await scene(wasm, gate.promise);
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
