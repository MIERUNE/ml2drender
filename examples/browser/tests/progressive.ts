import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import { MapRenderer, type StyleSpecification } from '@ml2drender/wasm';

const wasm = await WebAssembly.compile(readFileSync(new URL('../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));
const style: StyleSpecification = {
  version: 8, sources: { r: { type: 'raster', tileSize: 512, tiles: ['local://{z}/{x}/{y}'] } },
  layers: [{ id: 'r', type: 'raster', source: 'r', paint: { 'raster-fade-duration': 0 } }],
};
const view = { width: 128, height: 128, center: [-90, 60] as [number, number], zoom: 1 };

test('pending views reuse cached parents and children, then converge without extra requests', async () => {
  const solid = await MapRenderer.init({ version: 8, sources: {}, layers: [
    { id: 'bg', type: 'background', paint: { 'background-color': 'red' } },
  ] }, { wasm });
  const png = await (await solid.renderView(view)).toPng();
  for (const zoom of [0, 1]) {
    let requests = 0;
    let ready = Promise.withResolvers<void>();
    let resource = Promise.withResolvers<Uint8Array<ArrayBuffer> | null>();
    const r = await MapRenderer.init(style, {
      wasm, onInvalidate: () => ready.resolve(),
      loadResource: () => { requests++; return resource.promise; },
    });
    const frame = async (z: number) => (await r.renderView({ ...view, zoom: z })).data;
    assert.ok((await frame(zoom)).every(b => !b));
    assert.equal(r.isLoading, true);
    resource.resolve(png);
    await ready.promise;
    const red = await frame(zoom);
    assert.equal(red[0], 255);
    assert.equal(r.isLoading, false);
    ready = Promise.withResolvers<void>();
    resource = Promise.withResolvers<Uint8Array<ArrayBuffer> | null>();
    assert.deepEqual(await frame(1 - zoom), red);
    assert.deepEqual(await frame(1 - zoom), red);
    assert.equal(r.isLoading, true);
    assert.equal(requests, 2);
    resource.resolve(null);
    await ready.promise;
    const final = await frame(1 - zoom);
    assert.equal(r.isLoading, false);
    // A failed raster child keeps its ancestor. A missing root has no ancestor.
    assert.equal(final[0], zoom === 0 ? 255 : 0);
  }
});

test('failed background loads reject the next view and allow retry', async () => {
  const ready = Promise.withResolvers<void>();
  let attempts = 0;
  const r = await MapRenderer.init(style, {
    wasm, onInvalidate: ready.resolve,
    loadResource: async () => { if (!attempts++) throw new Error('offline'); return null; },
  });
  await r.renderView(view);
  await ready.promise;
  await assert.rejects(r.renderView(view), /offline/);
  await r.renderView(view);
  assert.equal(attempts, 2);
});
