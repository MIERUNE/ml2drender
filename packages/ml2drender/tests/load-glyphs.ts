// Custom glyph loading by font stack and code points, including @1x/@2x tiles and overlapping renders.
// Run: node tests/load-glyphs.ts (after pnpm build:wasm)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  createCache, createMapSession, type GlyphLoader, type GlyphRequest, type InitOptions, MapRenderer, type StyleSpecification,
} from '../src/index.ts';
import { ContinuousRenderer } from '../internal/continuous.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));

// Build a MapLibre glyph PBF containing the requested code points from a synthetic font.
// Each glyph has a deterministic width/bitmap keyed by `salt` and its code point.
function glyphPbf(codepoints: readonly number[], salt = 0): Uint8Array<ArrayBuffer> {
  const varint = (n: number): number[] => (n < 128 ? [n] : [(n & 127) | 128, ...varint(n >> 7)]);
  const field = (tag: number, bytes: number[]) => [tag, ...varint(bytes.length), ...bytes];
  const glyphs = codepoints.flatMap(cp => {
    const w = 6 + ((cp + salt) % 10);
    const fill = Math.max(180, 255 - salt * 15);
    return field(26, [
      8, ...varint(cp),
      ...field(18, Array((w + 6) * 22).fill(fill)),
      24, w, 32, 16, 40, 0, 48, 0, 56, w + 2,
    ]);
  });
  return new Uint8Array(field(10, glyphs));
}

function cpsOf(text: string): number[] {
  return [...new Set([...text].map(c => c.codePointAt(0)!))].sort((a, b) => a - b);
}

const FONT_A_CHARS = new Set(cpsOf('ABCDEFあいう漢字'));
const FONT_B_CHARS = new Set(cpsOf('XYZえお'));

// Reference range PBFs for comparing loadGlyphs pixel-for-pixel against loadResource.
function rangeFiles(font: string, available: Set<number>, salt = 0): Map<string, Uint8Array<ArrayBuffer>> {
  const byRange = new Map<number, number[]>();
  for (const cp of available) {
    const r = Math.floor(cp / 256);
    const list = byRange.get(r) ?? [];
    list.push(cp);
    byRange.set(r, list);
  }
  const map = new Map<string, Uint8Array<ArrayBuffer>>();
  for (const [r, cps] of byRange) {
    cps.sort((a, b) => a - b);
    map.set(`${font}/${r * 256}-${r * 256 + 255}.pbf`, glyphPbf(cps, salt));
  }
  return map;
}

const allRangeFiles = new Map([
  ...rangeFiles('sans', FONT_A_CHARS, 0),
  ...rangeFiles('bold', FONT_B_CHARS, 3),
]);

function serveGlyphs(available: Record<string, { chars: Set<number>; salt: number }>): GlyphLoader {
  return async (requests) => requests.map(({ font, codepoints }) => {
    const spec = available[font];
    if (!spec) return null;
    const found = codepoints.filter(cp => spec.chars.has(cp));
    return glyphPbf(found, spec.salt);
  });
}

const defaultGlyphServer = serveGlyphs({
  sans: { chars: FONT_A_CHARS, salt: 0 },
  bold: { chars: FONT_B_CHARS, salt: 3 },
});

const styleWithText = (
  text: string,
  { glyphs = '{fontstack}/{range}.pbf' as string | undefined, secondText }: { glyphs?: string; secondText?: string } = {},
): StyleSpecification => ({
  version: 8,
  ...(glyphs !== undefined ? { glyphs } : {}),
  sources: {
    p: {
      type: 'geojson',
      data: {
        type: 'FeatureCollection',
        features: [
          { type: 'Feature', properties: { label: text, second: secondText ?? '' }, geometry: { type: 'Point', coordinates: [0, 0] } },
        ],
      },
    },
  },
  layers: [
    {
      id: 't1',
      type: 'symbol',
      source: 'p',
      layout: { 'text-field': ['get', 'label'], 'text-font': ['sans'], 'text-allow-overlap': true },
    },
    ...(secondText ? [{
      id: 't2',
      type: 'symbol' as const,
      source: 'p',
      layout: { 'text-field': ['get', 'second'], 'text-font': ['bold'], 'text-offset': [0, 2], 'text-allow-overlap': true },
    }] : []),
  ],
});

// 1. Multi-range & multi-font batching matches loadResource pixel-for-pixel,
//    and loadResource is never called for glyph range URLs.
{
  const ref = await MapRenderer.init(styleWithText('ABあ漢', { secondText: 'Xえ' }), {
    wasm,
    loadResource: async (url) => allRangeFiles.get(url) ?? null,
    cache: { ttlMs: 0 },
  });
  const refImg = await ref.renderView({ center: [0, 0], zoom: 0, width: 160, height: 96 });
  ref.dispose();

  const resourceUrls: string[] = [];
  const batches: GlyphRequest[][] = [];
  const ext = await MapRenderer.init(styleWithText('ABあ漢', { secondText: 'Xえ' }), {
    wasm,
    loadResource: async (url) => { resourceUrls.push(url); return null; },
    loadGlyphs: async (requests, signal) => {
      batches.push(requests.map(r => ({ font: r.font, codepoints: [...r.codepoints] })));
      return defaultGlyphServer(requests, signal);
    },
    cache: { ttlMs: 0 },
  });
  const extImg = await ext.renderView({ center: [0, 0], zoom: 0, width: 160, height: 96 });
  ext.dispose();

  assert.deepEqual(resourceUrls, [], 'glyph URLs must not be passed to loadResource');
  assert.equal(batches.length, 1, 'all missing fonts and ranges fetched in a single batch');
  assert.deepEqual(batches[0], [
    { font: 'bold', codepoints: cpsOf('Xえ') },
    { font: 'sans', codepoints: cpsOf('ABあ漢') },
  ]);
  assert.deepEqual(extImg.data, refImg.data, 'RGBA must match range-based loading');
  assert(extImg.data.some(v => v), 'text must be drawn');
}

// 2. Works even when the style omits the `glyphs` URL template.
{
  const noUrl = await MapRenderer.init(styleWithText('Aあ', { glyphs: undefined }), {
    wasm,
    loadGlyphs: defaultGlyphServer,
    cache: { ttlMs: 0 },
  });
  const withUrl = await MapRenderer.init(styleWithText('Aあ'), {
    wasm,
    loadGlyphs: defaultGlyphServer,
    cache: { ttlMs: 0 },
  });
  const a = await noUrl.renderView({ center: [0, 0], zoom: 0, width: 128, height: 64 });
  const b = await withUrl.renderView({ center: [0, 0], zoom: 0, width: 128, height: 64 });
  noUrl.dispose();
  withUrl.dispose();
  assert.deepEqual(a.data, b.data);
}

// 3. SharedCache integration: only missing code points are requested; known-missing are cached;
//    custom loadGlyphs shares nothing by default and keeps separate SharedCaches isolated.
{
  let calls = 0;
  const unshared = async () => {
    const r = await MapRenderer.init(styleWithText('ABあ'), {
      wasm,
      loadGlyphs: async (reqs, sig) => { calls++; return defaultGlyphServer(reqs, sig); },
      cache: { ttlMs: 0 },
    });
    await r.renderView({ center: [0, 0], zoom: 0, width: 128, height: 64 });
    r.dispose();
  };
  await unshared();
  await unshared();
  assert.equal(calls, 2, 'custom loadGlyphs must not share by default');

  const shared = createCache();
  const seen: GlyphRequest[][] = [];
  const drawShared = async (text: string, cache = shared, loader = defaultGlyphServer) => {
    seen.length = 0;
    const r = await MapRenderer.init(styleWithText(text), {
      wasm,
      loadGlyphs: async (reqs, sig) => {
        seen.push(reqs.map(x => ({ font: x.font, codepoints: [...x.codepoints] })));
        return loader(reqs, sig);
      },
      cache: { ttlMs: 0, shared: cache },
    });
    const img = await r.renderView({ center: [0, 0], zoom: 0, width: 128, height: 64 });
    r.dispose();
    return img.data;
  };

  const first = await drawShared('AB?あ'); // '?' is not in FONT_A_CHARS -> cached as missing
  assert.deepEqual(seen, [[{ font: 'sans', codepoints: cpsOf('AB?あ') }]]);

  // Same text: 100% cache hit, loadGlyphs is not called at all.
  assert.deepEqual(await drawShared('AB?あ'), first);
  assert.deepEqual(seen, []);

  // Superset text: only the genuinely new code points 'C' and 'い' are requested.
  await drawShared('ABC?あい');
  assert.deepEqual(seen, [[{ font: 'sans', codepoints: cpsOf('Cい') }]]);

  // Tenant isolation: another SharedCache with a different glyph server does not collide.
  const otherCache = createCache();
  const otherServer = serveGlyphs({ sans: { chars: FONT_A_CHARS, salt: 5 } });
  const tenantImg = await drawShared('AB?あ', otherCache, otherServer);
  assert.notDeepEqual(tenantImg, first);
  assert.deepEqual(await drawShared('AB?あ', shared), first);
  assert.deepEqual(seen, []);
}

// 4. @1x, @2x, and mixed @1x/@2x tiles share glyphs cleanly and match unshared loadResource byte-for-byte.
{
  const tileStyle: StyleSpecification = {
    version: 8,
    glyphs: '{fontstack}/{range}.pbf',
    sources: {
      p: {
        type: 'geojson',
        data: {
          type: 'FeatureCollection',
          features: [
            { type: 'Feature', properties: { name: 'ABあ漢' }, geometry: { type: 'Point', coordinates: [10, 10] } },
            { type: 'Feature', properties: { name: 'CDい字' }, geometry: { type: 'Point', coordinates: [-10, -10] } },
          ],
        },
      },
    },
    layers: [
      { id: 'bg', type: 'background', paint: { 'background-color': '#102030' } },
      {
        id: 'lbl',
        type: 'symbol',
        source: 'p',
        layout: { 'text-field': ['get', 'name'], 'text-font': ['sans'], 'text-allow-overlap': true },
      },
    ],
  };

  const refTile = async (pixelRatio: number) => {
    const r = await MapRenderer.init(tileStyle, {
      wasm,
      loadResource: async (url) => allRangeFiles.get(url) ?? null,
      cache: { ttlMs: 0 },
    });
    const img = await r.renderTile({ z: 0, x: 0, y: 0, tileSize: 256, pixelRatio });
    r.dispose();
    return img;
  };
  const ref1x = await refTile(1);
  const ref2x = await refTile(2);
  assert.equal(ref1x.width, 256);
  assert.equal(ref2x.width, 512);

  const shared = createCache();
  let glyphCalls = 0;
  const drawTile = async (pixelRatio: number) => {
    const r = await MapRenderer.init(tileStyle, {
      wasm,
      loadGlyphs: async (reqs, sig) => { glyphCalls++; return defaultGlyphServer(reqs, sig); },
      cache: { ttlMs: 0, shared },
    });
    const img = await r.renderTile({ z: 0, x: 0, y: 0, tileSize: 256, pixelRatio });
    r.dispose();
    return img;
  };

  // Warm cache on @1x, then render @2x and interleaved @1x/@2x: only 1 glyph call total!
  const t1x = await drawTile(1);
  assert.equal(glyphCalls, 1);
  assert.deepEqual(t1x.data, ref1x.data, '@1x tile must match reference');

  const t2x = await drawTile(2);
  assert.equal(glyphCalls, 1, '@2x tile must reuse glyphs cached by @1x');
  assert.deepEqual(t2x.data, ref2x.data, '@2x tile must match reference');

  const [mix1, mix2] = await Promise.all([drawTile(1), drawTile(2)]);
  assert.equal(glyphCalls, 1, 'mixed @1x/@2x tiles must hit shared cache');
  assert.deepEqual(mix1.data, ref1x.data);
  assert.deepEqual(mix2.data, ref2x.data);

  // Also test cold start on @2x followed by @1x on a fresh cache.
  const shared2 = createCache();
  let calls2 = 0;
  const drawTile2 = async (pixelRatio: number) => {
    const r = await MapRenderer.init(tileStyle, {
      wasm,
      loadGlyphs: async (reqs, sig) => { calls2++; return defaultGlyphServer(reqs, sig); },
      cache: { ttlMs: 0, shared: shared2 },
    });
    const img = await r.renderTile({ z: 0, x: 0, y: 0, tileSize: 256, pixelRatio });
    r.dispose();
    return img;
  };
  assert.deepEqual((await drawTile2(2)).data, ref2x.data);
  assert.equal(calls2, 1);
  assert.deepEqual((await drawTile2(1)).data, ref1x.data);
  assert.equal(calls2, 1, '@1x tile must reuse glyphs cached by @2x');
}

// 5. Overlapping / concurrent renders on the same renderer deduplicate in-flight code points
//    and record exact requested code points per batch (even when batches finish out of order).
for (const ttlMs of [0, 300_000]) {
  const twoPointsStyle: StyleSpecification = {
    version: 8,
    glyphs: '{fontstack}/{range}.pbf',
    sources: {
      p: {
        type: 'geojson',
        data: {
          type: 'FeatureCollection',
          features: [
            { type: 'Feature', properties: { name: 'ABあ' }, geometry: { type: 'Point', coordinates: [-40, 0] } },
            { type: 'Feature', properties: { name: 'BCい' }, geometry: { type: 'Point', coordinates: [40, 0] } },
          ],
        },
      },
    },
    layers: [
      { id: 'lbl', type: 'symbol', source: 'p', layout: { 'text-field': ['get', 'name'], 'text-font': ['sans'], 'text-allow-overlap': true } },
    ],
  };

  const viewLeft = { center: [-40, 0] as [number, number], zoom: 4, width: 128, height: 64 };
  const viewRight = { center: [40, 0] as [number, number], zoom: 4, width: 128, height: 64 };

  // Reference sequential renders.
  const ref = await MapRenderer.init(twoPointsStyle, {
    wasm,
    loadResource: async (url) => allRangeFiles.get(url) ?? null,
    cache: { ttlMs: 0 },
  });
  const refLeft = (await ref.renderView(viewLeft)).data;
  const refRight = (await ref.renderView(viewRight)).data;
  ref.dispose();

  const gates: Array<PromiseWithResolvers<void>> = [];
  const requestedBatches: GlyphRequest[][] = [];
  const renderer = await MapRenderer.init(twoPointsStyle, {
    wasm,
    cache: { ttlMs },
    loadGlyphs: async (requests, signal) => {
      requestedBatches.push(requests.map(r => ({ font: r.font, codepoints: [...r.codepoints] })));
      const gate = Promise.withResolvers<void>();
      gates.push(gate);
      await gate.promise;
      return defaultGlyphServer(requests, signal);
    },
  });

  // Start render A (needs 'ABあ'), wait for its loadGlyphs call to enter.
  const renderA = renderer.renderView(viewLeft);
  while (gates.length < 1) await new Promise(r => setTimeout(r, 1));
  assert.deepEqual(requestedBatches[0], [{ font: 'sans', codepoints: cpsOf('ABあ') }]);

  // Start render C with identical glyphs while A is in flight: must NOT trigger a second loadGlyphs call.
  const renderC = renderer.renderView(viewLeft);
  await new Promise(r => setTimeout(r, 5));
  assert.equal(requestedBatches.length, 1, 'identical in-flight glyphs must be deduplicated');

  // Start render B (needs 'BCい') while A is in flight: must ONLY request ['C', 'い'] (not 'B'!).
  const renderB = renderer.renderView(viewRight);
  while (gates.length < 2) await new Promise(r => setTimeout(r, 1));
  assert.deepEqual(requestedBatches[1], [{ font: 'sans', codepoints: cpsOf('Cい') }]);

  // Resolve B's batch BEFORE A's batch to verify out-of-order settlement.
  gates[1]!.resolve();
  await new Promise(r => setTimeout(r, 5));
  gates[0]!.resolve();

  const [imgA, imgB, imgC] = await Promise.all([renderA, renderB, renderC]);
  renderer.dispose();

  assert.deepEqual(imgA.data, refLeft, `ttlMs=${ttlMs}: render A must match reference`);
  assert.deepEqual(imgC.data, refLeft, `ttlMs=${ttlMs}: render C must match reference`);
  assert.deepEqual(imgB.data, refRight, `ttlMs=${ttlMs}: render B must match reference`);
}

// 6. AbortSignal cancellation: aborting one waiter keeps shared batch alive; aborting last waiter aborts loader.
{
  const signals: AbortSignal[] = [];
  const gates: Array<PromiseWithResolvers<void>> = [];
  const r = await MapRenderer.init(styleWithText('AB'), {
    wasm,
    cache: { ttlMs: 300_000 },
    loadGlyphs: async (requests, signal) => {
      signals.push(signal);
      const gate = Promise.withResolvers<void>();
      gates.push(gate);
      await gate.promise;
      return defaultGlyphServer(requests, signal);
    },
  });

  // Two overlapping waiters: aborting the first leaves the loader running for the second.
  const ac1 = new AbortController();
  const p1 = r.renderView({ center: [0, 0], zoom: 0, width: 128, height: 64 }, { signal: ac1.signal });
  while (gates.length < 1) await new Promise(res => setTimeout(res, 1));
  const p2 = r.renderView({ center: [0, 0], zoom: 0, width: 128, height: 64 });
  await new Promise(res => setTimeout(res, 5));
  assert.equal(signals.length, 1);

  ac1.abort(new Error('cancel-1'));
  await assert.rejects(p1, /cancel-1/);
  assert.equal(signals[0]!.aborted, false, 'shared batch must stay alive while another waiter remains');
  gates[0]!.resolve();
  const img2 = await p2;
  assert(img2.data.some(v => v));
  r.dispose();

  // Sole waiter aborts: loader signal aborts, and a later render triggers a fresh call.
  const soleSignals: AbortSignal[] = [];
  const soleGates: Array<PromiseWithResolvers<void>> = [];
  const r2 = await MapRenderer.init(styleWithText('CD'), {
    wasm,
    cache: { ttlMs: 300_000 },
    loadGlyphs: async (requests, signal) => {
      soleSignals.push(signal);
      const gate = Promise.withResolvers<void>();
      soleGates.push(gate);
      if (soleSignals.length === 1) {
        await new Promise<void>((_, reject) => signal.addEventListener('abort', () => reject(signal.reason), { once: true }));
      }
      await gate.promise;
      return defaultGlyphServer(requests, signal);
    },
  });
  const acSole = new AbortController();
  const cancelled = r2.renderView({ center: [0, 0], zoom: 0, width: 128, height: 64 }, { signal: acSole.signal });
  while (soleSignals.length < 1) await new Promise(res => setTimeout(res, 1));
  acSole.abort(new Error('cancel-sole'));
  await assert.rejects(cancelled, /cancel-sole/);
  assert.equal(soleSignals[0]!.aborted, true, 'aborting the last waiter must abort the loader signal');

  const retry = r2.renderView({ center: [0, 0], zoom: 0, width: 128, height: 64 });
  while (soleGates.length < 2) await new Promise(res => setTimeout(res, 1));
  soleGates[1]!.resolve();
  assert((await retry).data.some(v => v));
  r2.dispose();
}

// 7. Failures (null, rejected promise, bad return shape) are handled cleanly without poisoning SharedCache.
{
  const shared = createCache();
  // Returning null does not infinite-loop and does not poison SharedCache.
  const r1 = await MapRenderer.init(styleWithText('AB'), {
    wasm,
    cache: { ttlMs: 0, shared },
    loadGlyphs: async (reqs) => reqs.map(() => null),
  });
  const empty = await r1.renderView({ center: [0, 0], zoom: 0, width: 128, height: 64 });
  r1.dispose();
  assert(!empty.data.some(v => v), 'null glyphs render blank');

  // Next renderer retries 'AB' and succeeds.
  const r2 = await MapRenderer.init(styleWithText('AB'), {
    wasm,
    cache: { ttlMs: 0, shared },
    loadGlyphs: defaultGlyphServer,
  });
  const recovered = await r2.renderView({ center: [0, 0], zoom: 0, width: 128, height: 64 });
  r2.dispose();
  assert(recovered.data.some(v => v), 'glyphs must be retried after null failure');

  // Bad return value rejects with TypeError.
  const rBad = await MapRenderer.init(styleWithText('A'), {
    wasm,
    cache: { ttlMs: 0 },
    loadGlyphs: (async () => []) as unknown as GlyphLoader,
  });
  await assert.rejects(rBad.renderView({ center: [0, 0], zoom: 0, width: 128, height: 64 }), TypeError);
  rBad.dispose();

  await assert.rejects(
    MapRenderer.init(styleWithText('A'), { wasm, loadGlyphs: 'nope' as unknown as InitOptions['loadGlyphs'] }),
    TypeError,
  );
}

// Progressive sessions share one redraw among glyphs that arrive close together.
// Tiles and the last download redraw at once.
for (const byCodePoint of [false, true]) {
  const pending = new Map<string, () => void>();
  const wait = (key: string) => new Promise<void>(resolve => { pending.set(key, resolve); });
  const session = createMapSession({
    wasm,
    loadResource: async url => {
      await wait(url);
      return url.startsWith('data') ? new TextEncoder().encode('{"type":"FeatureCollection","features":[]}') : allRangeFiles.get(url) ?? null;
    },
    ...(byCodePoint && {
      loadGlyphs: async (requests: readonly GlyphRequest[]) => {
        await wait(requests[0].font);
        return requests.map(({ codepoints }) => glyphPbf(codepoints));
      },
    }),
  });
  let notices = 0;
  const settled = (ms = 0) => new Promise(resolve => setTimeout(resolve, ms));
  const finish = async (key: string) => {
    pending.get(key)!();
    await settled();
  };
  const label = (id: string, font: string) => ({
    id, type: 'symbol' as const, source: 'point', layout: { 'text-field': 'A', 'text-font': [font], 'text-allow-overlap': true },
  });
  const fonts = byCodePoint ? ['one'] : ['one', 'two', 'three'];
  assert.equal((await session.submit({
    view: { center: [0, 0], zoom: 0, width: 64, height: 64 },
    style: {
      version: 8, glyphs: '{fontstack}/{range}.pbf',
      sources: {
        point: { type: 'geojson', data: { type: 'Point', coordinates: [0, 0] } },
        first: { type: 'geojson', data: 'data-first' }, last: { type: 'geojson', data: 'data-last' },
      },
      layers: [
        ...fonts.map(font => label(font, font)),
        { id: 'first', type: 'circle', source: 'first' }, { id: 'last', type: 'circle', source: 'last' },
      ],
    },
  })).status, 'applied');
  assert.ok((await session.render())?.isLoading);
  await settled();
  session.subscribe(() => { notices++; });
  const key = (font: string) => byCodePoint ? font : `${font}/0-255.pbf`;
  // Restart the interval, as the first draw may have been slow.
  await session.render();
  for (const font of fonts.slice(0, 2)) await finish(key(font));
  assert.equal(notices, 0, 'glyphs wait for others');
  await settled(150);
  assert.equal(notices, 1, 'waiting glyphs share a redraw');

  if (!byCodePoint) {
    await session.render();
    await finish(key('three'));
    assert.equal(notices, 1);
    await session.render();
    await settled(150);
    assert.equal(notices, 1, 'a draw for another reason already shows them');
  }
  await session.render();
  await finish('data-first');
  assert.equal(notices, 2, 'other resources redraw at once');
  await session.render();
  await finish('data-last');
  assert.equal(notices, 3, 'the last download redraws at once');
  assert.equal((await session.render())!.isLoading, false);
  await settled(150);
  assert.equal(notices, 3);
  session.dispose();
}

// 8. Progressive mode (onInvalidate) works with loadGlyphs.
{
  const gate = Promise.withResolvers<void>();
  let invalidated = 0;
  const r = await ContinuousRenderer.init(styleWithText('ABあ'), {
    wasm,
    cache: { ttlMs: 300_000 },
    onInvalidate: () => { invalidated++; },
    loadGlyphs: async (reqs, sig) => {
      await gate.promise;
      return defaultGlyphServer(reqs, sig);
    },
  });
  const preview = await r.renderView({ center: [0, 0], zoom: 0, width: 128, height: 64 });
  assert.equal(r.isLoading, true);
  assert(!preview.data.some(v => v));

  gate.resolve();
  while (invalidated === 0) await new Promise(res => setTimeout(res, 1));
  const finalImg = await r.renderView({ center: [0, 0], zoom: 0, width: 128, height: 64 });
  assert.equal(r.isLoading, false);
  assert(finalImg.data.some(v => v));
  r.dispose();
}

console.log('ok: loadGlyphs batching, @1x/@2x tiles, SharedCache, overlapping renders, abort, retry, progressive');
