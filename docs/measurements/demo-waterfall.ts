// Local Wasm replay. No external data or network requests.
import assert from 'node:assert/strict';
import { readFileSync, writeFileSync } from 'node:fs';
import { setTimeout as delay } from 'node:timers/promises';
import { resourceTiming, type Timing } from '../../examples/browser/src/resource-timing.ts';
import { MapRenderer, createCache, type SharedCache, type StyleSpecification } from '../../packages/ml2drender/src/index.ts';

const output = process.argv[2];
assert(output, 'node docs/measurements/demo-waterfall.ts trace.json');
const wasm = await WebAssembly.compile(readFileSync('packages/ml2drender/wasm/ml2drender_wasm.wasm'));

// MVT layer p with a point in the middle. One glyph with a solid bitmap.
function field(n: number, data: number[]) {
  const len = data.length;
  return [n * 8 + 2, ...(len < 128 ? [len] : [128 | len % 128, len >> 7]), ...data];
}
const vector = new Uint8Array(field(3, [
  120, 2, ...field(1, [112]), ...field(2, [24, 1, ...field(4, [9, 128, 32, 128, 32])]),
]));
const font = new Uint8Array(field(1, field(3, [
  8, 65, ...field(2, Array(18 * 22).fill(255)), 24, 12, 32, 16, 40, 0, 48, 0, 56, 14,
])));
const tile = { z: 2, x: 1, y: 1, tileSize: 256 };
const encoder = await MapRenderer.init({ version: 8, sources: {}, layers: [
  { id: 'bg', type: 'background', paint: { 'background-color': '#019000' } },
]}, { wasm });
const dem = await (await encoder.renderTile(tile)).toPng();
encoder.dispose();

const traceEvents: object[] = [];
const classify = (url: string) => url.startsWith('font/') ? 'glyph' : url.startsWith('dem/') ? 'dem' : 'mvt';
const modes = ['batch', 'overlap', 'warm glyphs'] as const;
async function draw(hillshade: boolean, custom: boolean, mode: typeof modes[number], round: number, cache: SharedCache) {
  const shared = mode === 'warm glyphs' ? cache : undefined;
  const events: Timing[] = [];
  const timing = resourceTiming(event => events.push(event));
  const style: StyleSpecification = {
    version: 8, glyphs: 'font/{fontstack}/{range}.pbf',
    sources: {
      points: { type: 'vector', tiles: ['mvt/{z}/{x}/{y}.pbf'] },
      ...(hillshade ? { terrain: { type: 'raster-dem', tileSize: 256, tiles: ['dem/{z}/{x}/{y}.png'] } } : {}),
    },
    layers: [
      ...(hillshade ? [{ id: 'hill', type: 'hillshade' as const, source: 'terrain' }] : []),
      { id: 'label', type: 'symbol', source: 'points', 'source-layer': 'p',
        layout: { 'text-field': 'A', 'text-size': 32, 'text-font': ['Test'], 'text-allow-overlap': true },
        paint: { 'text-color': 'red' } },
    ],
  };
  const start = performance.now();
  const renderer = await MapRenderer.init(style, {
    wasm, overlapGlyphs: mode !== 'batch', cache: { ttlMs: 0, reuseStyle: true, shared },
    loadResource: timing.resource(async (url, signal) => {
      const kind = classify(url);
      await delay(kind === 'mvt' ? 10 : kind === 'dem' ? 65 : 35, undefined, { signal });
      return kind === 'mvt' ? vector : kind === 'dem' ? dem : font;
    }, classify),
    loadGlyphs: custom ? timing.glyphs(async (requests, signal) => {
      await delay(35, undefined, { signal });
      return requests.map(() => font);
    }) : undefined,
  });
  const { data } = await renderer.renderTile(tile).finally(() => renderer.dispose());
  const end = performance.now();
  const glyphs = events.filter(e => e.kind === 'glyph');
  assert.equal(glyphs.length, shared && round >= 0 ? 0 : 1);
  assert.equal(events.filter(e => e.kind === 'mvt').length, 1);
  assert.equal(events.some(e => e.kind === 'dem'), hillshade);
  assert(data.some((v: number, i: number) => i % 4 === 0 && v > 0 && !data[i + 1] && !data[i + 2]), 'no red glyph');
  const glyph = glyphs[0];
  const demEnd = Math.max(start, ...events.filter(e => e.kind === 'dem').map(e => e.end));
  if (round === 0) {
    const pid = 1 + Number(hillshade) * 6 + Number(custom) * 3 + modes.indexOf(mode);
    const name = [hillshade ? 'MVT + DEM' : 'MVT', custom ? 'codepoints' : 'range', mode].join(' / ');
    traceEvents.push({ ph: 'M', name: 'process_name', pid, tid: 0, args: { name } });
    events.push({ kind: 'tile', start, end, bytes: data.byteLength, status: 'ok' });
    events.forEach((e, tid) => traceEvents.push({ ph: 'X', name: e.kind, pid, tid,
      ts: Math.round(1000 * (e.start - start)), dur: Math.round(1000 * (e.end - e.start)),
      args: { bytes: e.bytes, status: e.status } }));
  }
  return { data, ms: end - start, glyph: glyph ? glyph.start - start : null,
    overlap: glyph ? Math.max(0, Math.min(glyph.end, demEnd) - glyph.start) : 0 };
}

const median = (a: number[]) => a.sort((x, y) => x - y)[a.length >> 1].toFixed(1);
for (const hill of [false, true]) {
  let expected: Uint8ClampedArray | undefined;
  for (const custom of [false, true]) {
    const samples = [[], [], []] as { ms: number; glyph: number | null; overlap: number }[][];
    const shared = createCache({ glyphBytes: 2 << 20, spriteBytes: 0 });
    for (let round = -1; round < 9; round++) {
      for (const index of modes.map((_, i) => (i + round + modes.length) % modes.length)) {
        const { data, ...stats } = await draw(hill, custom, modes[index], round, shared);
        expected ??= data;
        assert.deepEqual(data, expected);
        if (round >= 0) samples[index].push(stats);
      }
    }
    shared.dispose();
    if (hill && !samples[1].some(r => r.overlap > 0)) {
      throw new Error('No glyph overlap observed. Check that the Wasm binding supports overlapGlyphs.');
    }
    console.log(hill ? 'MVT+DEM' : 'MVT', custom ? 'codepoints' : 'range', samples.map((rows, i) => ({
      mode: modes[i],
      total: median(rows.map(r => r.ms)), glyphStart: rows[0].glyph == null ? null : median(rows.map(r => r.glyph!)), overlap: median(rows.map(r => r.overlap)),
    })));
  }
}
writeFileSync(output, JSON.stringify({ traceEvents }), { flag: 'wx' });
