// Run with the browser Wasm module. Mock only browser APIs so CI exercises
// the actual resource loader, Wasm ABI, renderer and session lifecycle.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { MapRenderer, createMapSession, type StyleSpecification } from '../src/index.ts';
import { BrowserImages } from '../src/browser-images.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
const jpeg = Uint8Array.of(0, 255, 216, 255).subarray(1);
const webp = new TextEncoder().encode('xRIFF0000WEBP!').subarray(1);
const red = [255, 0, 0, 255];
const pixels = Uint8Array.from(Array(16).fill(red).flat());
const style: StyleSpecification = {
  version: 8, sources: { s: { type: 'raster', tiles: ['local://tile/{z}/{x}/{y}'], tileSize: 512 } },
  layers: [{ id: 'r', type: 'raster', source: 's' }],
};
const view = { center: [0, 0] as [number, number], zoom: 0, width: 32, height: 32 };

function stub(t: test.TestContext, name: string, value: unknown) {
  const old = Object.getOwnPropertyDescriptor(globalThis, name);
  Object.defineProperty(globalThis, name, { value, configurable: true });
  t.after(() => {
    if (old) Object.defineProperty(globalThis, name, old);
    else Reflect.deleteProperty(globalThis, name);
  });
}

class Decoder {
  async decode() {
    return { image: {
      visibleRect: { width: 4, height: 4 },
      async copyTo(dest: Uint8Array) { dest.set(pixels); return [{ offset: 0, stride: 16 }]; },
      close() {},
    } };
  }
  close() {}
}

test('the default module delegates JPEG and WebP to the host by header, including subarrays', async t => {
  const w = (await WebAssembly.instantiate(wasm)).exports;
  assert.equal((w.host_image_decoders as () => number)(), 3);
  assert.equal(typeof w.encode_webp, 'function');
  assert.equal(typeof w.encode_jpeg, 'function');
  const signal = new AbortController().signal;
  stub(t, 'ImageDecoder', Decoder);
  assert.equal(new BrowserImages(1).resource(webp, signal), undefined);
  assert.equal(new BrowserImages(2).resource(jpeg, signal), undefined);
  assert.equal(new BrowserImages(3).resource(Uint8Array.of(137, 80, 78, 71), signal), undefined);
  assert.deepEqual((await new BrowserImages(1).resource(jpeg, signal))?.data, pixels);
  assert.deepEqual((await new BrowserImages(2).resource(webp, signal))?.data, pixels);
});

test('a browser-decoded raster can be encoded as JPEG, WebP and PNG in Wasm', async t => {
  let calls = 0;
  stub(t, 'ImageDecoder', class extends Decoder {
    constructor({ type }: { type: string }) { super(); assert.equal(type, 'image/webp'); calls++; }
  });
  const map = await MapRenderer.init(style, { wasm, loadResource: async () => webp });
  const image = await map.renderView(view);
  assert.deepEqual([...image.data.slice(0, 4)], red);
  await map.renderView(view);
  assert.equal(calls, 1);
  assert.deepEqual([...(await image.toJpeg(90)).subarray(0, 2)], [0xff, 0xd8]);
  assert.deepEqual([...(await image.toWebp()).subarray(8, 12)], [...Buffer.from('WEBP')]);
  const png = await image.toPng();
  const next = await MapRenderer.init(style, { wasm, loadResource: async () => png });
  assert.deepEqual((await next.renderView(view)).data, image.data);
  assert.equal(calls, 1);
  next.dispose();
  map.dispose();
});

test('fallback closes the frame, decoder and bitmap when RGBA copy is unsupported', async t => {
  const closed: string[] = [];
  stub(t, 'ImageDecoder', class {
    async decode() { return { image: { visibleRect: { width: 4, height: 4 },
      copyTo() { throw new Error('unsupported'); }, close() { closed.push('frame'); } } }; }
    close() { closed.push('decoder'); }
  });
  stub(t, 'createImageBitmap', async () => ({ width: 4, height: 4, close() { closed.push('bitmap'); } }));
  stub(t, 'OffscreenCanvas', class {
    getContext() { return { drawImage() {}, getImageData() { return { data: new Uint8ClampedArray(pixels) }; } }; }
  });
  const map = await MapRenderer.init(style, { wasm, loadResource: async () => jpeg });
  assert.deepEqual([...(await map.renderView(view)).data.slice(0, 4)], red);
  assert.deepEqual(closed, ['frame', 'decoder', 'bitmap']);
  map.dispose();
});

test('four decoder slots, queued cancellation and reuse', async t => {
  const gate = Promise.withResolvers<void>();
  let calls = 0;
  stub(t, 'ImageDecoder', class extends Decoder {
    async decode() { calls++; await gate.promise; return super.decode(); }
  });
  const images = new BrowserImages(3);
  const first = new AbortController(), last = new AbortController();
  const jobs = Array.from({ length: 5 }, (_, i) => images.resource(jpeg, i === 4 ? last.signal : first.signal));
  assert.equal(calls, 4);
  last.abort();
  gate.resolve();
  assert.equal((await Promise.all(jobs))[4], null);
  assert.equal(calls, 4);
  assert.ok(await images.resource(webp, first.signal));
});

test('a superseded session decode cannot publish over a newer snapshot', async t => {
  const started = Promise.withResolvers<void>(), gate = Promise.withResolvers<void>();
  stub(t, 'ImageDecoder', class extends Decoder {
    async decode() { started.resolve(); await gate.promise; return super.decode(); }
  });
  const session = createMapSession({ wasm });
  const snapshot = { style: { version: 8 as const, sources: {}, layers: [] }, view };
  const first = session.submit({ ...snapshot, images: { a: { data: jpeg } } });
  await started.promise;
  const next = session.submit(snapshot);
  gate.resolve();
  assert.equal((await first).status, 'superseded');
  assert.equal((await next).status, 'applied');
  assert.equal((await session.submit({ ...snapshot, images: { a: { data: webp } } })).status, 'applied');
  session.dispose();
});

test('a host without browser APIs reports the required input codec', async t => {
  stub(t, 'ImageDecoder', undefined);
  stub(t, 'createImageBitmap', undefined);
  const map = await MapRenderer.init(style, { wasm, loadResource: async () => jpeg });
  await assert.rejects(map.renderView(view), /jpeg Wasm feature/);
  map.dispose();
});

test('cancelling one draw keeps its shared decode alive for the other draw', async t => {
  const started = Promise.withResolvers<void>(), gate = Promise.withResolvers<void>();
  let calls = 0;
  stub(t, 'ImageDecoder', class extends Decoder {
    async decode() { calls++; started.resolve(); await gate.promise; return super.decode(); }
  });
  const map = await MapRenderer.init(style, { wasm, loadResource: async () => jpeg });
  const controller = new AbortController();
  const first = map.renderView(view, { signal: controller.signal });
  const second = map.renderView(view);
  await started.promise;
  controller.abort();
  await assert.rejects(first, { name: 'AbortError' });
  gate.resolve();
  assert.deepEqual([...(await second).data.slice(0, 4)], red);
  assert.equal(calls, 1);
  map.dispose();
});
