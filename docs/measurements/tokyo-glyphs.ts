// Run from the candidate checkout. All URLs are resolved from local snapshots.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { MapRenderer } from '../../packages/ml2drender/src/index.ts';

const [, , snapshot, tiles, output, previous] = process.argv;
assert(snapshot && tiles && output, 'node tokyo-glyphs.ts <OMT snapshot> <tile directory> <output.json> [previous checkout]');
// Optional comparison against a checkout with the earlier 4 MiB per-draw budget.
const old = previous && await import(resolve(previous, 'packages/ml2drender/src/index.ts'));
const bytes = readFileSync('packages/ml2drender/wasm/ml2drender_wasm.wasm');
const wasm = await WebAssembly.compile(bytes);
const hash = (data: Uint8Array) => createHash('sha256').update(data).digest('hex');
const view = {
  center: [14552.5 * 360 / 16384 - 180, Math.atan(Math.sinh(Math.PI * (1 - 2 * 6452.5 / 16384))) * 180 / Math.PI],
  zoom: 14, width: 1536, height: 1536, pixelRatio: 1,
};
const tile = /\/14\/(\d+)\/(\d+)\.(pbf|mvt)$/;
const glyph = /\d+-\d+\.pbf$/;
const files = new Map<string, Uint8Array>();
const substitutes = new Set<string>();
function fixture(url: string) {
  if (!files.has(url)) {
    const t = url.match(tile);
    let file = t ? resolve(tiles, `14-${t[1]}-${t[2]}.mvt`) : resolve(snapshot, 'cache', url.replaceAll('/', '%2F'));
    if (!existsSync(file) && glyph.test(url)) {
      // Match the exploratory replay's stand-in for absent glyph responses.
      substitutes.add(url);
      file = resolve(snapshot, 'cache', 'https:%2F%2Ftiles.openfreemap.org%2Ffonts%2FNoto Sans Regular%2F0-255.pbf');
    }
    files.set(url, new Uint8Array(readFileSync(file)));
  }
  return files.get(url)!;
}

// Reproduce the same lognormal timer delays for each URL and attempt in a pair.
function latency(seed: number, url: string, attempt: number) {
  const h = createHash('md5').update(`${seed}|${attempt}|${url}`).digest();
  const u = (h.readUInt32LE(0) + 1) / 4294967297, v = h.readUInt32LE(4) / 4294967296;
  return 50 * Math.exp(0.6 * Math.sqrt(-2 * Math.log(u)) * Math.cos(2 * Math.PI * v));
}

const rgba = new Map<string, string>();
const runs = [];
for (const name of ['liberty', 'americana']) {
  const style = JSON.parse(readFileSync(resolve(snapshot, 'styles', name + '.json'), 'utf8'));
  style.name = name;
  for (const ttlMs of [300_000, 0]) {
    const pairs = [];
    for (let seed = -2; seed < 14; seed++) {
      const times: number[] = [];
      const order = seed % 2 ? [1, 0] : [0, 1];
      if (old && ttlMs) order.splice((seed + 3) % 3, 0, 2);
      for (const variant of order) {
        const attempts = new Map<string, number>();
        let tileCount = 0, loads = 0, glyphBytes = 0, checks = 0, needsMs = 0;
        const Renderer = variant === 2 ? old.MapRenderer : MapRenderer;
        const r = await Renderer.init(style, {
          wasm, overlapGlyphs: variant !== 0, cache: {ttlMs}, imageDecoder: 'wasm',
          loadResource: async (url: string) => {
            const data = fixture(url);
            const n = (attempts.get(url) ?? 0) + 1;
            attempts.set(url, n);
            if (glyph.test(url)) { loads++; glyphBytes += data.length; }
            if (tile.test(url)) tileCount++;
            await delay(tile.test(url) || glyph.test(url) ? latency(seed, url, n) : 0);
            return data;
          },
        });
        const w = r.backend.wasm;
        r.backend.wasm = {...w, renderer_needs(h: number) {
          const start = performance.now();
          const count = w.renderer_needs(h);
          checks++;
          needsMs += performance.now() - start;
          return count;
        }};
        const start = performance.now();
        const image = await r.renderView(view);
        const wall = performance.now() - start;
        const pages = w.memory.buffer.byteLength / 65536;
        r.dispose();
        assert.equal(tileCount, 9);
        const digest = hash(image.data);
        if (!rgba.has(name)) rgba.set(name, digest);
        assert.equal(digest, rgba.get(name));
        times[variant] = wall;
        if (seed >= 0) runs.push({name, ttlMs, seed, variant, wall, loads, glyphBytes, checks, needsMs, pages});
      }
      if (seed >= 0) pairs.push(times[1] - times[0]);
    }
    pairs.sort((a,b) => a - b);
    console.log(name, ttlMs, 'paired median ms', (pairs[6] + pairs[7]) / 2, 'faster pairs', pairs.filter(t => t < 0).length);
  }
}
writeFileSync(output, JSON.stringify({node: process.version, wasm: hash(bytes), rgba: Object.fromEntries(rgba),
  substitutes: substitutes.size, runs}) + '\n', {flag: 'wx'});
