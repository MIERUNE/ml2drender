import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import { MapRenderer } from '../src/index.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
const style = {
  version: 8 as const,
  sources: { a: { type: 'geojson' as const, data: '/points.json' } },
  layers: [{ id: 'c', type: 'circle' as const, source: 'a', paint: { 'circle-radius': 20, 'circle-color': '#f00' } }],
};
const points = JSON.stringify({ type: 'Feature', properties: {}, geometry: { type: 'Point', coordinates: [10, 20] } });
// JSON whitespace makes the same document larger than one copy part.
const padded = (size: number) => new TextEncoder().encode(points + ' '.repeat(size - points.length));

async function draw(bytes: Uint8Array, t: test.TestContext) {
  let parts = 0;
  const original = WebAssembly.instantiate;
  // Count part deliveries through a copy of the frozen exports object.
  const instantiate = t.mock.method(WebAssembly, 'instantiate', async (...args: Parameters<typeof original>) => {
    const instance = (await original(...args)) as unknown as WebAssembly.Instance;
    const exports = { ...instance.exports } as Record<string, unknown>;
    const part = exports.renderer_provide_part as (...a: number[]) => void;
    exports.renderer_provide_part = (...a: number[]) => {
      parts++;
      part(...a);
    };
    return { exports };
  });
  const renderer = await MapRenderer.init(style, { wasm, loadResource: async () => bytes });
  const image = await renderer.renderTile({ z: 0, x: 0, y: 0 });
  instantiate.mock.restore();
  return { image: image.data, parts };
}

test('large resources are copied in parts and decode like whole files', async t => {
  const small = await draw(padded(1000), t);
  const large = await draw(padded(2.5 * 1024 * 1024), t);
  assert.ok(small.image.some(Boolean));
  assert.equal(small.parts, 0);
  assert.equal(large.parts, 3);
  assert.deepEqual(large.image, small.image);
});
