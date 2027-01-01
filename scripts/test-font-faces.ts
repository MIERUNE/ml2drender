// Exercise the public host loop and the optional SIMD build on the same GL JS
// styles as the native runner. Use its pixelmatch implementation and limits.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {mkdtempSync, readFileSync, realpathSync, writeFileSync} from 'node:fs';
import {join, sep} from 'node:path';
import {mock} from 'node:test';
import {ContinuousRenderer} from '../packages/ml2drender/internal/continuous.ts';
import {MapRenderer, type StyleSpecification} from '../packages/ml2drender/src/index.ts';
import {setStyle} from '../packages/ml2drender/tests/edits.ts';

const root = join(import.meta.dirname, '..');
const fixtures = join(root, 'fixtures/render');
const assets = realpathSync(join(fixtures, 'assets'));
const cases = JSON.parse(readFileSync(join(root, 'crates/cli/tests/font-faces.json'), 'utf8'));
const cli = join(root, 'target/release/ml2drender');
const wasm = await WebAssembly.compile(readFileSync(join(root, 'target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm')));
const out = mkdtempSync(join(root, 'target/font-faces-'));
assert.ok(Object.keys(cases).length);
for (const id of Object.keys(cases)) {
  const dir = join(fixtures, 'tests', id);
  const style = JSON.parse(readFileSync(join(dir, 'style.json'), 'utf8'));
  const {width, height} = style.metadata.test;
  const view = {center: style.center, zoom: style.zoom, width, height};
  const urls = new Set<string>();
  // The PNG comparison alone would also pass if the CJK file were copied whole.
  let parts = 0, expectedParts = 0;
  const instantiate = WebAssembly.instantiate;
  const spy = mock.method(WebAssembly, 'instantiate', async (module: WebAssembly.Module, imports?: WebAssembly.Imports) => {
    const {exports} = await instantiate(module, imports);
    const providePart = exports.renderer_provide_part as (...args: number[]) => void;
    return {exports: {...exports, renderer_provide_part(...args: number[]) {
      parts++;
      providePart(...args);
    }}};
  });
  const renderer = await MapRenderer.init(style, {
    wasm,
    cache: {ttlMs: Infinity},
    async loadResource(url) {
      assert.ok(url.startsWith('local://') && !urls.has(url), url);
      urls.add(url);
      const path = realpathSync(join(assets, decodeURIComponent(url.slice('local://'.length))));
      assert.ok(path.startsWith(assets + sep));
      const data = new Uint8Array(readFileSync(path));
      if (url.endsWith('.woff2') && data.length > 2 ** 20) expectedParts += Math.ceil(data.length / 2 ** 20);
      return data;
    },
  }).finally(() => spy.mock.restore());
  const start = performance.now();
  const first = await renderer.renderView(view);
  const elapsed = performance.now() - start;
  // As in bench.ts, sample the linear memory before encoding any PNG.
  type Instance = {backend?: {wasm?: {memory: WebAssembly.Memory}}};
  const bytes = (renderer as unknown as Instance).backend?.wasm?.memory.buffer.byteLength;
  const peak = bytes ? (bytes / 2 ** 20).toFixed(2) + ' MiB' : 'unknown';
  assert.ok([...urls].some(url => url.endsWith('.woff2')), `${id} did not request a font`);
  assert.equal(parts, expectedParts, `${id} WOFF2 part count`);
  const png = join(out, id.replaceAll('/', '-') + '.png');
  writeFileSync(png, await first.toPng());
  const snapshot = Buffer.from(first.data);
  const second = await renderer.renderView(view);
  assert.ok(snapshot.equals(Buffer.from(second.data)), `${id} changed on redraw`);
  const diff = Number(execFileSync(cli, ['compare', png, join(dir, 'expected-ubuntu.png')], {encoding: 'utf8'}).trim());
  assert.ok(diff <= cases[id].max_diff_pixels, `${id} differs by ${diff} pixels`);
  console.log(`${id} differs by ${diff} pixels, redraw matches, first view ${elapsed.toFixed(1)} ms, Wasm ${peak}`);
}

// One synthetic cluster, no system fonts. Two renderers reuse styles on the
// same instance, but must never use each other's glyphs for identical JSON.
{
  const style: StyleSpecification = {
    version: 8,
    sources: {p: {type: 'geojson', data: {type: 'Point', coordinates: [0, 0]}}},
    layers: [{id: 'label', source: 'p', type: 'symbol',
      layout: {'text-field': 'दे', 'text-font': ['Test'], 'text-size': 24}}],
  };
  const view = {center: [0, 0] as [number, number], zoom: 0, width: 128, height: 128};
  const options = {wasm, cache: {ttlMs: 0, reuseStyle: true}};
  const data = new Uint8Array(28 * 28).fill(255);
  const glyph = {stack: 'Test', text: 'दे', metrics: {width: 8, height: 8, left: 0, top: -14, advance: 10}, data};
  const a = await MapRenderer.init(style, {...options, localGlyphs: [glyph]});
  data.fill(0);
  const b = await MapRenderer.init(style, {...options, localGlyphs: [glyph]});
  const first = Buffer.from((await a.renderView(view)).data);
  assert.ok(first.some(v => v > 0));
  assert.ok((await b.renderView(view)).data.every(v => v === 0));
  assert.deepEqual(Buffer.from((await a.renderView(view)).data), first);
  // Exercise both the validation-only path (no retained core) and replacing
  // a live style. In both paths the original host snapshot must survive.
  for (const r of [a, await MapRenderer.init(style, {
    wasm, localGlyphs: [{...glyph, data: new Uint8Array(28 * 28).fill(255)}], cache: {ttlMs: Infinity},
  })]) {
    assert.deepEqual(Buffer.from((await r.renderView(view)).data), first);
    await setStyle(r, {...style, layers: []});
    assert.ok((await r.renderView(view)).data.every(v => v === 0));
    await setStyle(r, style);
    await assert.rejects(setStyle(r, {version: 8, sources: {}} as unknown as StyleSpecification));
    assert.deepEqual(Buffer.from((await r.renderView(view)).data), first);
    r.dispose();
  }
  b.dispose();
  const invalid = await MapRenderer.init(style, {wasm, localGlyphs: [{...glyph, data: data.subarray(1)}]});
  await assert.rejects(invalid.renderView(view), /Invalid local glyphs/);
  invalid.dispose();

  // A declared face can fail first, then request the PBF range. The host
  // letter must stay hidden throughout both previews. An empty range is a
  // successful response, so it must keep the letter hidden after settling.
  const face = 'local://declared.ttf';
  const pbf = 'local://Test/0-255.pbf';
  for (const {urls, empty} of [
    {urls: [], empty: false},
    {urls: [pbf], empty: true},
    {urls: [pbf], empty: false},
    {urls: [face], empty: false},
    {urls: [face, pbf], empty: false},
  ]) {
    const requests: string[] = [];
    let response = Promise.withResolvers<Uint8Array<ArrayBuffer> | null>();
    let ready = Promise.withResolvers<void>();
    const r = await ContinuousRenderer.init({
      ...style,
      ...(urls.includes(face) && {'font-faces': {Test: face}}),
      ...(urls.includes(pbf) && {glyphs: 'local://{fontstack}/{range}.pbf'}),
      layers: [{id: 'label', source: 'p', type: 'symbol',
        layout: {'text-field': 'A', 'text-font': ['Test'], 'text-size': 24}}],
    }, {
      wasm, localGlyphs: [{...glyph, text: 'A', data: data.slice().fill(255)}],
      loadResource(url) { requests.push(url); return response.promise; },
      onInvalidate: () => ready.resolve(),
    });
    for (const [i, url] of urls.entries()) {
      const preview = await r.renderView(view);
      assert.equal(preview.isLoading, true);
      assert.equal(requests[i], url);
      assert.ok(preview.data.every(v => v === 0), url);
      response.resolve(empty ? new Uint8Array() : null);
      await ready.promise;
      response = Promise.withResolvers<Uint8Array<ArrayBuffer> | null>();
      ready = Promise.withResolvers<void>();
    }
    const settled = await r.renderView(view);
    assert.equal(settled.isLoading, false);
    assert.deepEqual(requests, urls);
    assert.equal(settled.data.some(v => v !== 0), !empty);
    r.dispose();
  }
}

// A Latin-only font can draw the base but lacks a Devanagari combining mark.
// If shaping the entire cluster fails we should still see the same letter.
const latin = readFileSync(join(assets, 'fonts/noto-sans-hebrew/files/noto-sans-hebrew-latin-400-normal.woff2'));
async function letter(text: string) {
  const renderer = await MapRenderer.init({
    version: 8,
    'font-faces': {Latin: 'local://latin.woff2'},
    sources: {p: {type: 'geojson', data: {type: 'Point', coordinates: [0, 0]}}},
    layers: [{
      id: 'text', type: 'symbol', source: 'p',
      layout: {'text-font': ['Latin'], 'text-field': text, 'text-size': 40},
    }],
  }, {wasm, loadResource: async () => new Uint8Array(latin)});
  const image = await renderer.renderView({center: [0, 0], zoom: 0, width: 128, height: 128});
  return Buffer.from(image.data);
}
const base = await letter('A');
assert.ok(base.some(value => value !== 0));
assert.ok(base.equals(await letter('A\u093c')), 'a missing mark hid its base');

// Optional local check with an Arabic font that has equivalent Unicode
// presentation forms and contextual GSUB glyphs. Keep the subset in memory.
if (process.argv[2]) {
  const path = realpathSync(process.argv[2]);
  const full = readFileSync(path);
  const subset = execFileSync('hb-subset', [path, '--unicodes=0600-06FF', '--output-file=-']);
  async function arabic(text: string, bytes: Uint8Array, restricted: boolean) {
    const url = 'local://arabic.ttf';
    let requests = 0;
    const renderer = await MapRenderer.init({
      version: 8,
      'font-faces': {Arabic: restricted ? [{url, 'unicode-range': ['U+0600-06FF']}] : url},
      sources: {p: {type: 'geojson', data: {type: 'Point', coordinates: [0, 0]}}},
      layers: [{
        id: 'text', type: 'symbol', source: 'p',
        layout: {'text-font': ['Arabic'], 'text-field': text, 'text-size': 48},
      }],
    }, {wasm, cache: {ttlMs: Infinity}, loadResource: async key => {
      assert.equal(key, url);
      requests++;
      return new Uint8Array(bytes);
    }});
    const view = {center: [0, 0] as [number, number], zoom: 0, width: 256, height: 128};
    const image = Buffer.from((await renderer.renderView(view)).data);
    assert.ok(image.some(value => value !== 0), text);
    assert.ok(image.equals(Buffer.from((await renderer.renderView(view)).data)), text);
    assert.equal(requests, 1);
    return image;
  }
  for (const text of ['بب', 'بيت', 'بلا', 'لا', 'سلام']) {
    const reference = await arabic(text, full, false);
    assert.ok(reference.equals(await arabic(text, full, true)), text);
    assert.ok(reference.equals(await arabic(text, subset, true)), text);
    console.log(`${text} matches with base-range selection and with the GSUB subset`);
  }
}
