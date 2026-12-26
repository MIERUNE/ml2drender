// Run offline at the repository root after building Wasm and fetching the render fixtures.
// node scripts/bench-waterfall.ts [trace.json] [pairs]
import assert from 'node:assert/strict';
import { readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { trajectory } from '../examples/browser/replay/trajectory.ts';
import { MapRenderer, type GlyphLoader } from '../packages/ml2drender/src/index.ts';

// Supply a baseline checkout to compare two overlap-enabled custom loaders.
const [, , traceFile, count = '5', baseline] = process.argv;
const before = baseline ? (await import(resolve(baseline, 'packages/ml2drender/src/index.ts'))).MapRenderer : MapRenderer;
const pairs = Number(count);
assert(Number.isSafeInteger(pairs) && pairs > 0);
const wasm = await WebAssembly.compile(readFileSync('packages/ml2drender/wasm/ml2drender_wasm.wasm'));
const assets = 'fixtures/render/assets/';
const style = JSON.parse(readFileSync(assets + 'styles/bright-v9.json', 'utf8'));
style.sources.maplibre = {type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.mvt'], maxzoom: 14};
// A single independent DEM request in addition to the label-bearing vector tile.
// Reuse fixture elevations as a synthetic overlay, irrespective of their location.
const shaded = structuredClone(style);
shaded.sources.dem = {type: 'raster-dem', tiles: ['local://dem/{z}-{x}-{y}'], tileSize: 512, maxzoom: 14};
shaded.layers.splice(1, 0, {id: 'shade', type: 'hillshade', source: 'dem'});
const metadata = structuredClone(shaded);
metadata.sources.dem = {type: 'raster-dem', url: 'local://terrain.json', tileSize: 512};
const tileJson = new TextEncoder().encode(JSON.stringify({tiles: shaded.sources.dem.tiles, maxzoom: 14}));
const files = new Map<string, Uint8Array<ArrayBuffer>>();
function fixture(url: string) {
  assert(url.startsWith('local://'));
  if (url === 'local://terrain.json') return tileJson;
  if (url.startsWith('local://dem/')) url = 'local://tiles/12-759-1609.terrain.png';
  if (!files.has(url)) {
    // The upstream fixture has one sprite sheet. Hold it fixed at both pixel ratios.
    const file = decodeURIComponent(url.slice(8)).replace('sprites/bright-v9@2x.', 'sprites/bright-v9.')
      .replace(/^glyphs\/Open Sans (Regular|Italic),Arial Unicode MS Regular\//, 'glyphs/Noto Sans Regular/');
    files.set(url, new Uint8Array(readFileSync(assets + file)));
  }
  return files.get(url)!;
}

const events: object[] = [];
let pid = 0;
const tiles = ['8802-5374', '8802-5375', '8803-5374', '8803-5375'];
const view = trajectory().next().value!.view;
async function sample(batch: boolean, pixelRatio: number, late: string, overlapGlyphs: boolean, trace: boolean) {
  const clock = () => performance.now();
  const origin = clock();
  let requests = 0, glyphs = 0, checks = 0, needsMs = 0, glyphBytes = 0, characters = 0;
  const chained = late.startsWith('tilejson');
  function span(name: string, tid: number, start: number) {
    if (trace) events.push({ name, ph: 'X', pid, tid, ts: Math.round((start - origin) * 1000), dur: Math.round((clock() - start) * 1000) });
  }
  async function load(name: string, ms: number) {
    const start = clock(), tid = ++requests;
    if (ms) await delay(ms);
    span(name, tid, start);
  }
  const loadGlyphs: GlyphLoader = async requests => {
    glyphs++;
    await load('glyph batch', chained ? 80 : late ? 50 : 0);
    return requests.map(({font, codepoints}) => {
      const ranges = new Set(codepoints.map(cp => cp & ~255));
      characters += codepoints.length;
      const data = new Uint8Array(Buffer.concat([...ranges].map(n => fixture(`local://glyphs/${font}/${n}-${n + 255}.pbf`))));
      glyphBytes += data.length;
      return data;
    });
  };
  const tiled = chained || late === 'dem';
  const engine: typeof MapRenderer = overlapGlyphs ? MapRenderer : before;
  const r = await engine.init(chained ? metadata : tiled ? shaded : style, {
    wasm, overlapGlyphs: !!baseline || overlapGlyphs, imageDecoder: 'wasm', cache: {ttlMs: batch ? 0 : Infinity},
    loadGlyphs: batch ? loadGlyphs : undefined,
    loadResource: async url => {
      const tile = url.startsWith('local://dem/') ? 'dem' : /14-(\d+-\d+)\.mvt$/.exec(url)?.[1];
      const glyph = url.startsWith('local://glyphs/');
      if (glyph) glyphs++;
      const name = url.endsWith('terrain.json') ? 'TileJSON' : tile ?? (glyph ? 'glyph range' : 'sprite');
      const ms = name === 'TileJSON' ? Number(late.split('-')[1]) : !late ? 0 : tile === late ? 150 : 50;
      await load(name, ms);
      return fixture(url);
    },
  });
  // Observe synchronous calls at the host boundary without changing the Wasm imports.
  const backend = (r as any).backend;
  const w = backend.wasm;
  backend.wasm = {...w};
  for (const name of ['renderer_needs', 'renderer_provide', 'renderer_glyph_needs', 'renderer_provide_glyphs', 'renderer_render']) {
    backend.wasm[name] = (...args: number[]) => {
      const start = clock();
      const value = w[name](...args);
      if (name === 'renderer_needs') {
        checks++;
        needsMs += clock() - start;
      }
      span(name, 0, start);
      return value;
    };
  }
  const start = clock();
  const image = tiled
    ? await r.renderTile({z: 14, x: 8802, y: 5374, tileSize: 512, pixelRatio})
    : await r.renderView({...view, pixelRatio});
  const ms = clock() - start;
  span('draw', 0, start);
  if (trace) {
    events.push({ph: 'M', name: 'process_name', pid, tid: 0, args: {name:
      `${batch ? 'batch' : 'ranges'} @${pixelRatio}x ${late || 'local'} ${overlapGlyphs ? 'overlap' : 'baseline'}`}});
    pid++;
  }
  const pages = w.memory.buffer.byteLength / 65536;
  r.dispose();
  return {ms, data: image.data, requests, glyphs, glyphBytes, characters, checks, needsMs, pages};
}

function median(values: number[]) {
  values.sort((a, b) => a - b);
  return Number(((values[(values.length - 1) >> 1] + values[values.length >> 1]) / 2).toFixed(2));
}
for (const pixelRatio of [1, 2]) {
  const expected = (await sample(false, pixelRatio, '', false, false)).data;
  const tileExpected = (await sample(false, pixelRatio, 'dem', false, false)).data;
  for (const batch of baseline ? [true] : [false, true]) {
    for (const enabled of [false, true]) await sample(batch, pixelRatio, '', enabled, false);
    const scenarios = baseline ? ['tilejson-25', 'tilejson-75', 'tilejson-150', 'dem', '', 'even', tiles[0]] : ['dem', '', 'even', ...tiles];
    for (const late of scenarios) {
      const results = [[], []] as Omit<Awaited<ReturnType<typeof sample>>, 'data'>[][];
      for (let i = 0; i < pairs; i++) {
        for (const v of [i % 2, 1 - i % 2]) {
          const {data, ...stats} = await sample(batch, pixelRatio, late, !!v, !!traceFile && i === 0);
          assert.deepEqual(data, late === 'dem' || late.startsWith('tilejson') ? tileExpected : expected);
          results[v].push(stats);
        }
      }
      if (baseline) {
        for (const rows of results) for (const sample of rows) {
          assert.equal(sample.glyphs, 1);
          assert.equal(sample.requests, results[0][0].requests);
          assert.equal(sample.characters, results[0][0].characters);
          assert.equal(sample.glyphBytes, results[0][0].glyphBytes);
        }
      }
      const report = results.map(rows => ({
        ms: median(rows.map(r => r.ms)), glyphs: median(rows.map(r => r.glyphs)),
        checks: median(rows.map(r => r.checks)), needsMs: median(rows.map(r => r.needsMs)),
        ...(batch && {requests: median(rows.map(r => r.requests)), characters: median(rows.map(r => r.characters)), glyphBytes: median(rows.map(r => r.glyphBytes))}),
        pages: Math.max(...rows.map(r => r.pages)),
      }));
      console.log(JSON.stringify({pixelRatio, batch, late, before: report[0], after: report[1]}));
    }
  }
}
if (traceFile) writeFileSync(traceFile, JSON.stringify({traceEvents: events}));
