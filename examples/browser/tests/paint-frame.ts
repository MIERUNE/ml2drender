import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { createMapSession, getFrameUpdate } from '@ml2drender/wasm';
import { ContinuousRenderer } from '../../../packages/ml2drender/internal/continuous.ts';
import { canvasPresenter } from '../src/paint-frame.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));

test('progressive vector pans expose the exact scroll, strip and predecessor', async () => {
  const map = await ContinuousRenderer.init({
    version: 8, sources: { p: {type: 'geojson', data: {type: 'Point', coordinates: [0, 0]}} },
    layers: [{id: 'dot', source: 'p', type: 'circle'}],
  }, {wasm, cache: {ttlMs: Infinity}, onInvalidate() {}, symbolFadeDuration: 180});
  const move = async (x: number) => getFrameUpdate(await map.renderView({
    center: [x * 360 / 8192, 0], zoom: 4, width: 64, height: 64,
  }));
  try {
    assert.equal(await move(0), undefined);
    const first = await move(1);
    assert.ok(first && first.previous === undefined);
    const second = await move(8);
    assert.equal(second?.previous, first.token);
    assert.equal(second.dx, -7);
    assert.equal(second.dy, 0);
    assert.deepEqual([...second.rects], [57, 0, 64, 64]);
    const third = await move(4);
    assert.equal(third?.previous, second.token);
    assert.deepEqual([...third.rects], [0, 0, 4, 64]);
    assert.deepEqual([...second.rects], [57, 0, 64, 64]);
    assert.equal(await move(4.5), undefined);
    const restart = await move(5.5);
    assert.ok(restart && restart.previous === undefined);
  } finally {
    map.dispose();
  }
});

test('the worker can skip HiDPI pan samples and settle at the same logical center', async () => {
  const origin: [number, number] = [13.405, 52.52];
  const zoom = 15.25, pixelRatio = 2, scale = 512 * 2 ** zoom * pixelRatio;
  const create = () => ContinuousRenderer.init({
    version: 8, sources: { p: {type: 'geojson', data: {type: 'Point', coordinates: origin}} },
    layers: [{id: 'dot', source: 'p', type: 'circle'}],
  }, {wasm, cache: {ttlMs: Infinity}, onInvalidate() {}, symbolFadeDuration: 180});
  const map = await create(), reference = await create();
  const view = (x: number) => ({
    center: [origin[0] + x * 360 / scale, origin[1]] as [number, number],
    zoom, width: 64, height: 64, pixelRatio,
  });
  try {
    await map.renderView(view(0));
    const first = getFrameUpdate(await map.renderPixelPan(view(1.2), {origin, dx: 1, dy: 0}));
    assert.ok(first);
    const last = view(8.4);
    const snapped = await map.renderPixelPan(last, {origin, dx: 8, dy: 0});
    const update = getFrameUpdate(snapped);
    assert.equal(update?.previous, first.token);
    assert.equal(update.dx, -7);
    const settled = await map.renderView(last);
    assert.equal(getFrameUpdate(settled), undefined);
    assert.notDeepEqual(settled.data, snapped.data);
    assert.deepEqual(settled.data, (await reference.renderView(last)).data);
  } finally {
    map.dispose();
    reference.dispose();
  }
});

test('the presenter only patches a matching frame on an intact canvas', async () => {
  const calls: number[][] = [];
  const canvas = Object.assign(new EventTarget(), { width: 0, height: 0 });
  const presenter = canvasPresenter({
    canvas, putImageData(_image: ImageData, ...args: number[]) { calls.push(args); },
  } as unknown as CanvasRenderingContext2D);
  Object.assign(globalThis, { ImageData: class {} });
  const session = createMapSession({ wasm, immutable: true });
  const view = {center: [0, 0] as [number, number], zoom: 4, width: 256, height: 256};
  async function move(x: number, drop = false) {
    await session.submit({view, style: {
      version: 8, sources: {p: {type: 'geojson', data: {type: 'Point', coordinates: [x * 360 / 8192, 0]}}},
      layers: [{id: 'dot', type: 'circle', source: 'p'}],
    }});
    const frame = await session.render();
    assert.ok(frame);
    calls.length = 0;
    if (!drop) assert.ok(session.present(frame, presenter.draw));
  }
  try {
    await move(0);
    await move(1);
    await move(2);
    assert.equal(calls.length, 1);
    assert.equal(calls[0].length, 6);
    assert.ok(calls[0][4] < view.width);
    await move(3, true);
    await move(4);
    assert.deepEqual(calls, [[0, 0]]);
    canvas.width = 1;
    await move(5);
    assert.equal(canvas.width, view.width);
    assert.deepEqual(calls, [[0, 0]]);
    canvas.dispatchEvent(new Event('contextrestored'));
    await move(6);
    assert.deepEqual(calls, [[0, 0]]);
    await move(7);
    assert.equal(calls[0].length, 6);
  } finally {
    presenter.dispose();
    session.dispose();
  }
});

test('the presenter reuses its ImageData wrapper when reusePixelBuffer is enabled', async () => {
  const images: ImageData[] = [];
  const calls: number[][] = [];
  const canvas = Object.assign(new EventTarget(), { width: 0, height: 0 });
  const presenter = canvasPresenter({
    canvas,
    putImageData(image: ImageData, ...args: number[]) {
      images.push(image);
      calls.push(args);
    },
  } as unknown as CanvasRenderingContext2D);
  Object.assign(globalThis, { ImageData: class {} });
  const session = createMapSession({ wasm, immutable: true, reusePixelBuffer: true });
  const view = {center: [0, 0] as [number, number], zoom: 4, width: 128, height: 128};
  async function move(x: number) {
    await session.submit({view, style: {
      version: 8, sources: {p: {type: 'geojson', data: {type: 'Point', coordinates: [x * 360 / 8192, 0]}}},
      layers: [{id: 'dot', type: 'circle', source: 'p'}],
    }});
    const frame = await session.render();
    assert.ok(frame);
    calls.length = 0;
    assert.ok(session.present(frame, presenter.draw));
  }
  try {
    await move(0);
    await move(1);
    await move(2);
    assert.equal(calls.length, 1);
    assert.equal(calls[0].length, 6);
    assert.equal(images[1], images[2]);
  } finally {
    presenter.dispose();
    session.dispose();
  }
});
