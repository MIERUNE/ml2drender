// `warmUp` draws a map that needs no request, and leaves renderers of the same module as they were.
// Run: node tests/warm-up.ts (after pnpm build:wasm)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { MapRenderer, type StyleSpecification, warmUp } from '../src/index.ts';

const bytes = readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url));
const style: StyleSpecification = {
  version: 8,
  sources: { g: { type: 'geojson', data: { type: 'LineString', coordinates: [[-90, -40], [90, 40]] } } },
  layers: [{ id: 'l', type: 'line', source: 'g', paint: { 'line-width': 5 } }],
};
const draw = async (wasm: WebAssembly.Module) => {
  const renderer = await MapRenderer.init(style, { wasm, cache: { ttlMs: 0 } });
  const { data } = await renderer.renderTile({ z: 0, x: 0, y: 0 });
  renderer.dispose();
  return data;
};

const expected = await draw(await WebAssembly.compile(bytes));

const request = globalThis.fetch;
globalThis.fetch = () => { throw new Error('warmUp made a request'); };
// The picture is dropped, so look at it on its way out.
const { renderTile } = MapRenderer.prototype;
let image: Awaited<ReturnType<typeof renderTile>> | undefined;
const memory = (r: MapRenderer) => (r as unknown as { backend: { wasm: { memory: WebAssembly.Memory } } }).backend.wasm.memory;
let temporary: WebAssembly.Memory | undefined;
MapRenderer.prototype.renderTile = async function (...args) {
  temporary = memory(this);
  return image = await renderTile.apply(this, args);
};
const wasm = await WebAssembly.compile(bytes);
try {
  await warmUp({ wasm });
} finally {
  globalThis.fetch = request;
  MapRenderer.prototype.renderTile = renderTile;
}
assert.ok(image);
assert.ok(temporary);
const shared = await MapRenderer.init(style, { wasm, cache: { ttlMs: 0 } });
assert.notEqual(temporary, memory(shared), 'warmUp leaves the shared instance untouched');
shared.dispose();
const pixels = new Uint32Array(image.data.buffer, image.data.byteOffset, image.width * image.height);
const at = (lng: number, lat: number) => {
  const y = 0.5 - Math.asinh(Math.tan(lat * Math.PI / 180)) / (2 * Math.PI);
  return pixels[Math.floor(y * image!.height) * image!.width + Math.floor((lng / 360 + 0.5) * image!.width)]!;
};
const white = 0xffffffff;
assert.equal(at(-170, 0), white);
assert.equal(pixels[32 * image.width + 34], 0xff000000, 'the vector tile circle');
assert.notEqual(at(-50, -45), white, 'the polygon');
assert.notEqual(at(-118, 0.8), white, 'the road');
// The label hangs below its anchor, over the polygon.
const area = at(-50, -45);
assert.ok(Array.from({ length: 80 }, (_, i) => at(-20 + i / 2, -46)).some((p) => p !== area), 'the label');

assert.deepEqual(await draw(wasm), expected);
await Promise.all([warmUp({ wasm }), warmUp({ wasm })]);
assert.deepEqual(await draw(wasm), expected);
console.log('ok: warm-up draws without requests');
