// Renderers with ttlMs 0 can share decoded glyphs.
// Run: node tests/shared-cache.ts (after pnpm build:wasm)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createCache, createMapSession, type SharedCache, type InitOptions, MapRenderer, type StyleSpecification } from '../src/index.ts';
import { Styles } from '../src/shared-cache.ts';
import { cachedStyle, sharedWasm } from '../src/wasm-bridge.ts';
import { wasmLimit } from '../src/wasm-memory.ts';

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
async function draw(text: string, cache: InitOptions['cache'], load: InitOptions['loadResource'] = loadResource, memoryLimit?: number) {
  requests = [];
  const r = await MapRenderer.init(label(text), { wasm, memoryLimit, loadResource: load, cache: { ttlMs: 0, ...cache } });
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
assert.equal(shared.size, 0, 'old downloads cannot refill a cleared cache');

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
const none = createCache({ styleBytes: 0, glyphBytes: 0, spriteBytes: 0 });
await draw('A', { shared: none });
assert.equal(none.size, 0);

// Sharing is opt-in even with the built-in loader.
const { fetch } = globalThis;
try {
  globalThis.fetch = (async (url: string) => { requests.push(url); return new Response(files.get(url)); }) as typeof fetch;
  const explicit = createCache();
  for (const [cache, expected] of [[{}, 1], [{}, 1], [{shared: explicit}, 1], [{shared: explicit}, 0]] as const) {
    requests = [];
    const r = await MapRenderer.init(label('AB'), { wasm, cache: { ttlMs: 0, ...cache } });
    await r.renderView({ center: [0, 0], zoom: 0, width: 128, height: 64 });
    assert.equal(requests.length, expected);
  }
} finally {
  globalThis.fetch = fetch;
}

assert.throws(() => createCache({ glyphBytes: -1 }), RangeError);
assert.throws(() => createCache({ maxAgeMs: NaN }), RangeError);
// cache.shared defaults ttlMs to 0; only an explicit positive ttlMs is rejected.
{
  const r = await MapRenderer.init(label('A'), { wasm, loadResource, cache: { shared } });
  await r.renderView({ center: [0, 0], zoom: 0, width: 128, height: 64 });
  r.dispose();
  const s = createMapSession({ wasm, loadResource, cache: { shared } });
  await s.submit({ style: label('A'), view: { center: [0, 0], zoom: 0, width: 128, height: 64 } });
  assert.ok(await s.render());
  s.dispose();
}
await assert.rejects(MapRenderer.init(label('A'), { wasm, cache: { shared, ttlMs: 1000 } }), /requires cache.ttlMs: 0/);
console.log('ok: shared glyphs, separate loaders, expiry and eviction during a render');

assert.throws(() => createCache({ styleBytes: -1 }), RangeError);
const styleOnly = createCache({ glyphBytes: 0 });
for (let i = 0; i < 2; ++i) {
  assert.deepEqual(await draw('ABあ', {shared: styleOnly}), plain);
  assert.equal(requests.length, 2, 'zero glyph budget bypasses sharing');
}
assert.ok(styleOnly.size > 0);
const tooSmall = createCache({styleBytes: 1, glyphBytes: 0});
assert.deepEqual(await draw('ABあ', {shared: tooSmall}), plain);
assert.equal(tooSmall.size, 0);
const glyphOnly = createCache({styleBytes: 0});
await draw('ABあ', {shared: glyphOnly});
await draw('ABあ', {shared: glyphOnly});
assert.deepEqual(requests, []);
assert.ok(glyphOnly.size > 0 && glyphOnly.size < styleOnly.size);

// A pending renderer has its own references to the compiled style and glyphs.
const closing = createCache();
const ready = Promise.withResolvers<void>(), resume = Promise.withResolvers<void>();
const pending = draw('ABあ', {shared: closing}, async url => {
  ready.resolve();
  await resume.promise;
  return files.get(url) ?? null;
});
await ready.promise;
assert.ok(closing.size > 0);
closing[Symbol.dispose]();
closing.dispose();
closing.clear();
assert.equal(closing.size, 0);
resume.resolve();
assert.deepEqual(await pending, plain);
assert.equal(closing.size, 0);
await assert.rejects(draw('ABあ', {shared: closing}), /disposed/);

const view = {center: [0, 0] as [number, number], zoom: 0, width: 128, height: 64};
const base: StyleSpecification = {version: 8, sources: {}, layers: [
  {id: 'base', type: 'background', paint: {'background-color': '#112233'}},
]};
const resident = createCache({glyphBytes: 0});
const baseRenderer = await MapRenderer.init(base, {wasm, cache: {ttlMs: 0, shared: resident}});
const bare = (await baseRenderer.renderView(view)).data;
const baseBytes = resident.size;
assert.ok(baseBytes > 0);

async function marker(x: number, red: boolean, cache?: SharedCache) {
  const s = createMapSession({wasm, cache: {ttlMs: 0, shared: cache}});
  try {
    const data = new Uint8Array(8 * 8 * 4);
    for (let i = 0; i < data.length; i += 4) {
      data[i + (red ? 0 : 2)] = 255;
      data[i + 3] = 255;
    }
    const result = await s.submit({
      style: base, view, images: {pin: {width: 8, height: 8, data}},
      overlays: [{scope: 'pins', style: {
        sources: {points: {type: 'geojson', data: {type: 'Point', coordinates: [x, 0]}}},
        layers: [{id: 'marker', type: 'symbol', source: 'points', layout: {'icon-image': 'pin'}}],
      }}],
    });
    assert.equal(result.status, 'applied', JSON.stringify(result));
    return (await s.render())!.image.data;
  } finally {
    s.dispose();
  }
}
const expectedRed = await marker(-20, true);
const expectedBlue = await marker(20, false);
assert.notDeepEqual(expectedRed, bare);
assert.notDeepEqual(expectedBlue, bare);
assert.notDeepEqual(expectedRed, await marker(-20, false));
const [red, blue] = await Promise.all([marker(-20, true, resident), marker(20, false, resident)]);
assert.deepEqual(red, expectedRed);
assert.deepEqual(blue, expectedBlue);
assert.deepEqual(await marker(-20, false, resident), await marker(-20, false));
assert.equal(resident.size, baseBytes, 'only the base style is resident');
assert.deepEqual((await baseRenderer.renderView(view)).data, bare);
resident.clear();
assert.equal(resident.size, 0);
assert.deepEqual(await marker(20, false, resident), expectedBlue);
assert.equal(resident.size, baseBytes, 'an overlay can populate the base cache after a clear');
resident.dispose();
await assert.rejects(baseRenderer.renderView(view), /disposed/);
baseRenderer.dispose();
// Verify release of the Wasm handles themselves rather than just the JS size.
const instantiate = WebAssembly.instantiate;
const isolated = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
const frees: string[] = [];
try {
  WebAssembly.instantiate = (async (m: WebAssembly.Module, imports?: WebAssembly.Imports) => {
    const {exports} = await instantiate(m, imports);
    const api = exports as Record<string, (id: number) => void>;
    return {exports: {
      ...exports,
      style_free(id: number) { frees.push('style'); api.style_free(id); },
      glyph_cache_free(id: number) { frees.push('glyphs'); api.glyph_cache_free(id); },
    }};
  }) as unknown as typeof WebAssembly.instantiate;
  const owned = createCache();
  const r = await MapRenderer.init(label('A'), {wasm: isolated, cache: {ttlMs: 0, shared: owned}, loadResource});
  await r.renderView(view);
  owned.clear();
  assert.deepEqual(frees.sort(), ['glyphs', 'style']);
  await r.renderView(view);
  r.dispose();
  assert.equal(frees.length, 2, 'a renderer never disposes the host cache');
  owned.dispose();
  owned.dispose();
  assert.deepEqual(frees.sort(), ['glyphs', 'glyphs', 'style', 'style']);
} finally {
  WebAssembly.instantiate = instantiate;
}
console.log('ok: shared base, private overlay and image, independent budgets and disposal');

// Sprite sheets are shared per density. A renderer whose URLs mean something else stays out.
async function sheet(color: string) {
  const r = await MapRenderer.init(
    { version: 8, sources: {}, layers: [{ id: 'b', type: 'background', paint: { 'background-color': color } }] }, { wasm });
  const png = await (await r.renderView({ center: [0, 0], zoom: 0, width: 8, height: 8 })).toPng();
  r.dispose();
  return png;
}
const index = (ratio: number) => new TextEncoder().encode(`{"p":{"x":0,"y":0,"width":8,"height":8,"pixelRatio":${ratio}}}`);
const sheets = new Map([['s.png', await sheet('red')], ['s@2x.png', await sheet('blue')], ['mine', await sheet('lime')]]);
async function paint(pixelRatio: number, cache: InitOptions['cache'], own = false) {
  const asked: string[] = [];
  const r = await MapRenderer.init({
    version: 8, sprite: 's', sources: {}, layers: [{ id: 'b', type: 'background', paint: { 'background-pattern': 'p' } }],
  }, {
    wasm, cache: { ttlMs: 0, ...cache },
    loadResource: async url => { asked.push(url); return url.endsWith('.json') ? index(pixelRatio) : sheets.get(own ? 'mine' : url)!; },
  });
  const { data } = await r.renderView({ center: [0, 0], zoom: 0, width: 32, height: 32, pixelRatio });
  r.dispose();
  return { asked: asked.length, color: [...data.subarray(0, 4)].join() };
}
const sprites = createCache({ styleBytes: 0, glyphBytes: 0 });
assert.deepEqual(await paint(1, { shared: sprites }), { asked: 2, color: '255,0,0,255' });
assert.deepEqual(await paint(1, { shared: sprites }), { asked: 0, color: '255,0,0,255' });
assert.deepEqual(await paint(2, { shared: sprites }), { asked: 2, color: '0,0,255,255' });
assert.deepEqual(await paint(2, { shared: sprites }), { asked: 0, color: '0,0,255,255' });
assert.deepEqual(await paint(1, { shared: sprites, reuseSprites: false }, true), { asked: 2, color: '0,255,0,255' });
assert.deepEqual(await paint(1, { shared: sprites }), { asked: 0, color: '255,0,0,255' });
assert.ok(sprites.size > 0);
const noSprites = createCache({ spriteBytes: 0 });
for (let i = 0; i < 2; i++) assert.equal((await paint(1, { shared: noSprites })).asked, 2);
sprites.clear();
assert.equal(sprites.size, 0);
assert.equal((await paint(1, { shared: sprites })).asked, 2);
assert.throws(() => createCache({ spriteBytes: -1 }), RangeError);
console.log('ok: sprite sheets per density, budget and opt-out');

// Glyphs added ahead of time are not requested. Others still are.
const ahead = createCache();
const template = '{fontstack}/{range}.pbf', letters = files.get('font/0-255.pbf')!;
const latin = { font: 'font', codepoints: [65, 66] };
assert.equal(await ahead.preloadGlyphs(template, latin, letters, wasm, 32 << 20), true);
await draw('AB', { shared: ahead }, loadResource, 32 << 20);
assert.deepEqual(requests, [], 'preloaded glyphs use the specified memory limit');
await draw('AB', { shared: ahead }, loadResource, 48 << 20);
assert.deepEqual(requests, ['font/0-255.pbf'], 'handles never cross memory limits');
assert.equal(await ahead.preloadGlyphs(template, latin, letters, wasm), true);
assert.deepEqual(await draw('ABあ', { shared: ahead }), plain);
assert.deepEqual(requests, ['font/12288-12543.pbf']);
assert.equal(await ahead.preloadGlyphs('elsewhere/{fontstack}/{range}.pbf', latin, letters, wasm), true);
ahead.clear();
await draw('AB', { shared: ahead });
assert.deepEqual(requests, ['font/0-255.pbf'], 'clear drops them too');
const little = createCache({ styleBytes: 0, spriteBytes: 0, glyphBytes: 900 });
assert.equal(await little.preloadGlyphs(template, latin, letters, wasm), false);
assert.ok(little.size > 0 && little.size <= 900);
assert.deepEqual(await draw('ABあ', { shared: little }), plain);
const off = createCache({ glyphBytes: 0 });
assert.equal(await off.preloadGlyphs(template, latin, letters, wasm), false);
// The font has neither the presentation form of this letter nor the letter. Text asks for one, then
// the other, unless both are known to be missing.
const arabic = createCache({ styleBytes: 0, spriteBytes: 0 });
const missing = await draw('A\u0628', { shared: createCache({ styleBytes: 0, spriteBytes: 0 }) });
assert.equal(requests.length, 3, requests.join());
await arabic.preloadGlyphs(template, { font: 'font', codepoints: [65, 0x628] }, letters, wasm);
await draw('A\u0628', { shared: arabic });
assert.equal(requests.length, 1, 'the form is still unknown');
arabic.clear();
await arabic.preloadGlyphs(template, { font: 'font', codepoints: [65, 0x628, 0xfe8f] }, letters, wasm);
assert.deepEqual(await draw('A\u0628', { shared: arabic }), missing);
assert.deepEqual(requests, []);
ahead.dispose();
await assert.rejects(ahead.preloadGlyphs(template, latin, letters, wasm), /disposed/);
console.log('ok: preloaded glyphs, missing ones, their limit and clear');

// An independent image compiles its style without what edits need. A session sharing the cache
// needs an editable one, which images can then use too. Look at the handles: a session whose edit
// fails replaces the whole style, so its pixels would not show the mistake.
{
  const w = await sharedWasm(wasm, wasmLimit(wasm));
  const scope = new Styles();
  const json = JSON.stringify(base);
  const handle = (fixed: boolean) => cachedStyle(w, json, 1, scope, fixed)!;
  const image = handle(true);
  assert.equal(handle(true), image);
  const editable = handle(false);
  assert.notEqual(editable, image, 'a session does not take a style without edit support');
  assert.equal(handle(false), editable);
  assert.equal(handle(true), editable, 'an image takes the editable style');
  assert.equal(scope.entries.size, 1);
  w.style_free(editable);
}
console.log('ok: images and sessions share editable styles only');
