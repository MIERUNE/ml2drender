// Renderers with ttlMs 0 can share decoded glyphs.
// Run: node tests/shared-cache.ts (after pnpm build:wasm)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createCache, type InitOptions, MapRenderer, type StyleSpecification } from '../src/index.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));

// A range file in which every character of `text` is a square of its own width.
function range(text: string): Uint8Array<ArrayBuffer> {
  const field = (tag: number, bytes: number[]) => [tag, ...varint(bytes.length), ...bytes];
  const varint = (n: number): number[] => (n < 128 ? [n] : [(n & 127) | 128, ...varint(n >> 7)]);
  const glyphs = [...text].flatMap(c => {
    const cp = c.codePointAt(0)!;
    const w = 6 + (cp % 10);
    return field(26, [8, ...varint(cp), ...field(18, Array(((w + 6) * 22)).fill(255)), 24, w, 32, 16, 40, 0, 48, 0, 56, w + 2]);
  });
  return new Uint8Array(field(10, glyphs));
}
const files = new Map([['font/0-255.pbf', range('ABCDEF')], ['font/12288-12543.pbf', range('あいう')]]);

const label = (text: string): StyleSpecification => ({
  version: 8, glyphs: '{fontstack}/{range}.pbf',
  sources: { p: { type: 'geojson', data: { type: 'Point', coordinates: [0, 0] } } },
  layers: [{ id: 't', type: 'symbol', source: 'p', layout: { 'text-field': text, 'text-font': ['font'] } }],
});
let requests: string[] = [];
const loadResource = async (url: string) => { requests.push(url); return files.get(url) ?? null; };
async function draw(text: string, cache: InitOptions['cache'], load: InitOptions['loadResource'] = loadResource) {
  requests = [];
  const r = await MapRenderer.init(label(text), { wasm, loadResource: load, cache: { ttlMs: 0, ...cache } });
  const { data } = await r.renderView({ center: [0, 0], zoom: 0, width: 128, height: 64 });
  r.dispose();
  return data;
}

const plain = await draw('ABあ', {});
assert(plain.some(v => v), 'the label is drawn');
await draw('ABあ', {});
assert.equal(requests.length, 2, 'a custom loader shares nothing by default');

const shared = createCache();
assert.deepEqual(await draw('ABあ', { shared }), plain);
assert.equal(requests.length, 2);
assert.deepEqual(await draw('ABあ', { shared }), plain);
assert.deepEqual(requests, []);
assert.ok(shared.size > 0);

// A character nobody asked for is not known to be missing. X is, after one request.
const more = await draw('ACXい', {});
assert.deepEqual(await draw('ACXい', { shared }), more);
assert.equal(requests.length, 2);
assert.deepEqual(await draw('ACXい', { shared }), more);
assert.deepEqual(requests, []);

// Loaders with different answers need different caches.
const other = async (url: string) => (requests.push(url), range('Aあ'));
const tenant = createCache();
const theirs = await draw('ABあ', { shared: tenant }, other);
assert.notDeepEqual(theirs, plain);
assert.deepEqual(await draw('ABあ', { shared }), plain);
assert.deepEqual(await draw('ABあ', { shared: tenant }, other), theirs);

// Clearing or evicting during a render does not affect it.
const tile = Promise.withResolvers<void>();
const slow = draw('ABえ', { shared }, async url => { requests.push(url); await tile.promise; return files.get(url) ?? null; });
await new Promise(resolve => setTimeout(resolve, 5));
assert.deepEqual(requests, ['font/12288-12543.pbf']);
shared.clear();
assert.equal(shared.size, 0);
tile.resolve();
assert.deepEqual(await slow, await draw('ABえ', {}));

// A failed file is asked for again.
const failing = createCache();
await draw('A', { shared: failing }, async url => (requests.push(url), null));
assert.deepEqual(await draw('A', { shared: failing }), await draw('A', {}));

// Contents expire, and a cache of nothing keeps nothing.
let now = 0;
const brief = { shared: createCache({ maxAgeMs: 100 }), clock: () => now };
await draw('A', brief);
now = 99;
await draw('A', brief);
assert.equal(requests.length, 0);
now = 100;
await draw('A', brief);
assert.equal(requests.length, 1);
const none = createCache({ maxBytes: 0 });
await draw('A', { shared: none });
assert.equal(none.size, 0);

// The default loader shares by default.
const { fetch } = globalThis;
try {
  globalThis.fetch = (async (url: string) => { requests.push(url); return new Response(files.get(url)); }) as typeof fetch;
  for (const [cache, expected] of [[{}, 1], [{}, 0], [{ shared: false as const }, 1]] as const) {
    requests = [];
    const r = await MapRenderer.init(label('AB'), { wasm, cache: { ttlMs: 0, ...cache } });
    await r.renderView({ center: [0, 0], zoom: 0, width: 128, height: 64 });
    assert.equal(requests.length, expected);
  }
} finally {
  globalThis.fetch = fetch;
}

assert.throws(() => createCache({ maxBytes: -1 }), RangeError);
assert.throws(() => createCache({ maxAgeMs: NaN }), RangeError);
await assert.rejects(MapRenderer.init(label('A'), { wasm, cache: { shared } }), /requires cache.ttlMs: 0/);
console.log('ok: shared glyphs, separate loaders, expiry and eviction during a render');
