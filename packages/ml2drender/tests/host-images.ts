// WebP and JPEG through stubbed `createImageBitmap` and `VideoFrame`, with the real loader, WASM ABI and renderer.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { MapRenderer, type InitOptions, type StyleSpecification } from '../src/index.ts';
import { HostImages, isSimpleLosslessWebp } from '../src/host-images.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
const raster: StyleSpecification = {
  version: 8, sources: { s: { type: 'raster', tiles: ['local://tile/{z}/{x}/{y}'], tileSize: 512 } },
  layers: [{ id: 'r', type: 'raster', source: 's' }],
};
const view = { center: [0, 0] as [number, number], zoom: 0, width: 32, height: 32 };
const red = [255, 0, 0, 255], blue = [0, 0, 255, 255];

type Options = Omit<InitOptions, 'wasm' | 'loadResource'>;
async function draw(style: StyleSpecification, bytes: Uint8Array<ArrayBuffer>, options: Options = {}) {
  const map = await MapRenderer.init(style, { ...options, wasm, loadResource: async () => bytes });
  try {
    return await map.renderView(view);
  } finally {
    map.dispose();
  }
}

// A blue picture in both formats. The stub decodes everything as red, which shows who decoded it.
const blank = await MapRenderer.init({
  version: 8, sources: {}, layers: [{ id: 'b', type: 'background', paint: { 'background-color': '#00f' } }],
}, { wasm });
const picture = await blank.renderView(view);
const webp = await picture.toWebp(), jpeg = await picture.toJpeg(100), png = await picture.toPng();
const lossy = await picture.toWebp(90);
assert.equal(isSimpleLosslessWebp(webp), true);
assert.equal(new TextDecoder().decode(lossy.subarray(12, 16)), 'VP8 ');
assert.deepEqual(await picture.toWebp(-1), await picture.toWebp(0));
assert.deepEqual(await picture.toWebp(101), await picture.toWebp(100));
await assert.rejects(picture.toWebp(NaN), RangeError);
blank.dispose();

let decoded: string[] = [];
const works = async () => ({ width: 4, height: 4, close() { decoded.push('bitmap closed'); } });
const copies = async (dest: Uint8Array) => {
  for (let i = 0; i < dest.length; i += 4) dest.set(red, i);
  return [{ offset: 0, stride: 16 }];
};
let decode: () => Promise<unknown> = works, copy = copies;
let frameFormat: string | null = 'RGBA';
class Frame {
  get format() { return frameFormat; }
  copyTo(dest: Uint8Array) { return copy(dest); }
  close() { decoded.push('frame closed'); }
}
function host(t: test.TestContext) {
  decoded = [];
  decode = works;
  copy = copies;
  frameFormat = 'RGBA';
  const globals = { VideoFrame: Frame, createImageBitmap(blob: Blob) { decoded.push(blob.type); return decode(); } };
  for (const [name, value] of Object.entries(globals)) {
    const old = Object.getOwnPropertyDescriptor(globalThis, name);
    Object.defineProperty(globalThis, name, { value, configurable: true });
    t.after(() => old ? Object.defineProperty(globalThis, name, old) : Reflect.deleteProperty(globalThis, name));
  }
}
const color = (image: { data: Uint8ClampedArray }) => [...image.data.subarray(0, 4)];
const close = (a: number[], b: number[]) => a.every((x, i) => Math.abs(x - b[i]) <= 2);

test('without a host decoder, WASM decodes every format', async () => {
  for (const imageDecoder of ['auto', 'host', 'wasm'] as const) {
    assert.deepEqual(color(await draw(raster, webp, { imageDecoder })), blue);
    assert.ok(close(color(await draw(raster, lossy, { imageDecoder })), blue));
    assert.ok(close(color(await draw(raster, jpeg, { imageDecoder })), blue));
  }
});

test('auto sends only WebP to the host', async t => {
  host(t);
  assert.deepEqual(color(await draw(raster, webp)), red);
  assert.deepEqual(decoded, ['image/webp', 'frame closed', 'bitmap closed']);
  assert.ok(close(color(await draw(raster, jpeg)), blue));
  assert.deepEqual(color(await draw(raster, png)), blue);
  assert.equal(decoded.length, 3);
});

test('JPEG is opt-in and wasm turns the host decoder off', async t => {
  host(t);
  assert.deepEqual(color(await draw(raster, jpeg, { imageDecoder: 'host' })), red);
  assert.equal(decoded[0], 'image/jpeg');
  decoded = [];
  assert.deepEqual(color(await draw(raster, webp, { imageDecoder: 'wasm' })), blue);
  assert.deepEqual(decoded, []);
  await assert.rejects(draw(raster, webp, { imageDecoder: 'gpu' as 'host' }), /imageDecoder/);
});

test('a host that fails to decode or convert falls back to WASM and releases its objects', async t => {
  host(t);
  decode = async () => { throw new DOMException('no codec', 'InvalidStateError'); };
  assert.deepEqual(color(await draw(raster, webp)), blue);
  assert.deepEqual(decoded, ['image/webp']);
  decoded = [];
  decode = works;
  copy = async () => { throw new TypeError('no RGBA'); };
  assert.deepEqual(color(await draw(raster, webp)), blue);
  assert.deepEqual(decoded, ['image/webp', 'frame closed', 'bitmap closed']);
});

test('non-RGB VideoFrame formats fall back to WASM and close host objects', async t => {
  host(t);
  for (const fmt of ['I420', 'NV12', null] as const) {
    decoded = [];
    frameFormat = fmt;
    assert.deepEqual(color(await draw(raster, webp)), blue);
    assert.deepEqual(decoded, ['image/webp', 'frame closed', 'bitmap closed']);
  }
});

test('simple lossless VP8L elevation tiles use the host, while non-VP8L and JPEG stay in WASM', async t => {
  host(t);
  const dem: StyleSpecification = {
    version: 8, sources: { s: { type: 'raster-dem', tiles: ['local://dem/{z}/{x}/{y}'] } },
    layers: [{
      id: 'c', type: 'color-relief', source: 's',
      paint: { 'color-relief-color': ['interpolate', ['linear'], ['elevation'], -10000, '#0000ff', 100000, '#ff0000'] },
    }],
  };
  assert.equal(isSimpleLosslessWebp(webp), true);
  // WASM decodes blue (#00f, elevation -9974.5 m); the stubbed host returns red (#f00, >100000 m).
  assert.deepEqual(color(await draw(dem, webp, { imageDecoder: 'wasm' })), blue);
  decoded = [];
  assert.deepEqual(color(await draw(dem, webp)), red);
  assert.deepEqual(decoded, ['image/webp', 'frame closed', 'bitmap closed']);

  // Lossy VP8, extended VP8X WebP, and JPEG DEM tiles never reach the host decoder.
  decoded = [];
  const vp8 = new Uint8Array(webp);
  vp8.set([0x56, 0x50, 0x38, 0x20], 12); // "VP8 "
  const vp8x = new Uint8Array(webp);
  vp8x.set([0x56, 0x50, 0x38, 0x58], 12); // "VP8X"
  assert.equal(isSimpleLosslessWebp(vp8), false);
  assert.equal(isSimpleLosslessWebp(vp8x), false);
  await draw(dem, vp8, { imageDecoder: 'host' });
  await draw(dem, vp8x, { imageDecoder: 'host' });
  await draw(dem, jpeg, { imageDecoder: 'host' });
  assert.deepEqual(decoded, []);
});

test('image sources use the host', async t => {
  host(t);
  const image: StyleSpecification = {
    version: 8, sources: { s: { type: 'image', url: 'local://i', coordinates: [[-180, 85], [180, 85], [180, -85], [-180, -85]] } },
    layers: [{ id: 'r', type: 'raster', source: 's' }],
  };
  assert.deepEqual(color(await draw(image, webp)), red);
});

test('overlapping draws share one decode, and cancelling one keeps the other', async t => {
  host(t);
  const started = Promise.withResolvers<void>(), gate = Promise.withResolvers<void>();
  decode = async () => { started.resolve(); await gate.promise; return works(); };
  const map = await MapRenderer.init(raster, { wasm, loadResource: async () => webp });
  const controller = new AbortController();
  const first = map.renderView(view, { signal: controller.signal }), second = map.renderView(view);
  await started.promise;
  controller.abort();
  await assert.rejects(first, { name: 'AbortError' });
  gate.resolve();
  assert.deepEqual(color(await second), red);
  assert.equal(decoded.filter(x => x === 'image/webp').length, 1);
  map.dispose();
});

test('disposing during a decode does not touch the released renderer', async t => {
  host(t);
  const started = Promise.withResolvers<void>(), gate = Promise.withResolvers<void>();
  decode = async () => { started.resolve(); await gate.promise; return works(); };
  const map = await MapRenderer.init(raster, { wasm, loadResource: async () => webp });
  const drawing = map.renderView(view);
  await started.promise;
  map.dispose();
  gate.resolve();
  await assert.rejects(drawing);
});

test('at most four decodes run, and an aborted one gives up its turn', async t => {
  host(t);
  const gate = Promise.withResolvers<void>();
  decode = async () => { await gate.promise; return works(); };
  const images = new HostImages(false);
  const kept = new AbortController().signal, aborted = new AbortController();
  const jobs = Array.from({ length: 6 }, (_, i) => images.decode(webp, 'image/webp', i === 4 ? aborted.signal : kept));
  assert.equal(decoded.length, 4);
  aborted.abort();
  gate.resolve();
  assert.deepEqual((await Promise.all(jobs)).map(Boolean), [true, true, true, true, false, true]);
  assert.equal(decoded.filter(x => x === 'image/webp').length, 5);
});

test('formats are recognized by content inside a larger buffer', t => {
  host(t);
  const shifted = new Uint8Array(webp.length + 1);
  shifted.set(webp, 1);
  assert.equal(new HostImages(false).format(shifted.subarray(1)), 'image/webp');
  assert.equal(new HostImages(false).format(jpeg), undefined);
  assert.equal(new HostImages(true).format(jpeg), 'image/jpeg');
  assert.equal(new HostImages(true).format(webp.subarray(0, 8)), undefined);
});
