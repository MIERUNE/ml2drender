import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import { createMapSession, MapRenderer } from '../src/index.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
const style = {
  version: 8 as const,
  sources: { a: { type: 'geojson' as const, data: '/points.json' } },
  layers: [{ id: 'c', type: 'circle' as const, source: 'a', paint: { 'circle-radius': 20, 'circle-color': '#f00' } }],
};
const points = JSON.stringify({ type: 'Feature', properties: {}, geometry: { type: 'Point', coordinates: [10, 20] } });
// JSON whitespace makes the same document larger than one copy part.
const padded = (size: number) => new TextEncoder().encode(points + ' '.repeat(size - points.length));

async function draw(bytes: Uint8Array<ArrayBuffer>, t: test.TestContext) {
  let parts = 0;
  let whole = 0;
  const original = WebAssembly.instantiate;
  // Count part deliveries through a copy of the frozen exports object.
  const instantiate = t.mock.method(WebAssembly, 'instantiate', async (...args: Parameters<typeof original>) => {
    const instance = (await original(...args)) as unknown as WebAssembly.Instance;
    const exports = { ...instance.exports } as Record<string, unknown>;
    const part = exports.renderer_provide_part as (...a: number[]) => void;
    const provide = exports.renderer_provide as (...a: number[]) => void;
    exports.renderer_provide = (...a: number[]) => {
      whole++;
      provide(...a);
    };
    exports.renderer_provide_part = (...a: number[]) => {
      parts++;
      part(...a);
    };
    return { exports };
  });
  const renderer = await MapRenderer.init(style, { wasm, loadResource: async () => bytes })
    .finally(() => instantiate.mock.restore());
  const image = await renderer.renderTile({ z: 0, x: 0, y: 0 });
  renderer.dispose();
  return { image: image.data, parts, whole };
}

test('large GeoJSON reaches the parser in one copy', async t => {
  const small = await draw(padded(1000), t);
  // The signature check must respect a subarray's byteOffset.
  const storage = new Uint8Array(4 + 2.5 * 1024 * 1024);
  storage.set(new TextEncoder().encode('wOF2'));
  storage.set(padded(storage.length - 4), 4);
  const large = await draw(storage.subarray(4), t);
  assert.ok(small.image.some(Boolean));
  assert.equal(small.parts, 0);
  assert.equal(large.parts, 0);
  assert.equal(large.whole, 1);
  assert.deepEqual(large.image, small.image);
});

test('a trailing null geometry keeps a large inline collection within the session budget', async () => {
  // A full JSON tree of these features exceeds the budget even before indexing.
  const features = Array.from({ length: 20_000 }, (_, id) => ({
    type: 'Feature' as const, id, properties: {},
    geometry: id === 19_999 ? null : { type: 'Point' as const, coordinates: [id === 0 ? 0 : 90, 0] },
  }));
  const data = { type: 'FeatureCollection' as const, features };
  const session = createMapSession({ wasm, immutable: true, progressive: false, memoryLimit: 16 << 20 });
  try {
    const result = await session.submit({
      style: { ...style, sources: { a: { type: 'geojson', data } } },
      view: { center: [0, 0], zoom: 10, width: 32, height: 32 },
    });
    assert.notEqual(result.status, 'rejected');
    const frame = await session.render(0);
    assert.ok(frame);
    const center = (16 * 32 + 16) * 4;
    assert.deepEqual(Array.from(frame.image.data.subarray(center, center + 4)), [255, 0, 0, 255]);
  } finally {
    session.dispose();
  }
});
