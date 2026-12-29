// Run in the candidate checkout with the local fixtures described in style-cache.md.
import assert from 'node:assert/strict';
import type {InitOptions} from '../../packages/ml2drender/src/index.ts';
import {createHash} from 'node:crypto';
import {existsSync, readFileSync} from 'node:fs';
import {resolve} from 'node:path';

const compareShared = process.argv.includes('--shared');
const densities = compareShared && !process.argv.includes('--1x-only');
const [, , baseline, snapshot, tileFile, binary] = process.argv.filter(arg => !['--shared', '--1x-only'].includes(arg));
assert(baseline && snapshot && tileFile, 'expected baseline checkout, snapshot, tile file and optional Wasm path');
const [base, candidate] = await Promise.all([baseline, '.'].map(p => import(resolve(p, 'packages/ml2drender/src/index.ts'))));
const bytes = readFileSync(binary ?? 'packages/ml2drender/wasm/ml2drender_wasm.wasm');
const hash = (data: Uint8Array | Uint8ClampedArray) => createHash('sha256').update(data).digest('hex');
const styles = ['liberty', 'americana', 'americana', 'americana', 'americana'].map((name, i) => {
  const style = JSON.parse(readFileSync(resolve(snapshot, 'styles', name + '.json'), 'utf8'));
  if (i > 1) style.layers[0].paint['background-color'] = ['red', 'green', 'blue'][i - 2];
  return style;
});
// Four distinct inline point indexes, all outside the Tokyo view.
for (let k = 0; k < 4; k++) {
  const features = Array.from({length: 20_000}, (_, i) => ({
    type: 'Feature', properties: {i}, geometry: {type: 'Point', coordinates: [i / 1000, k]},
  }));
  styles.push({
    version: 8, sources: {g: {type: 'geojson', data: {type: 'FeatureCollection', features}}},
    layers: [{id: 'bg', type: 'background', paint: {'background-color': ['red', 'blue', 'green', 'black'][k]}},
      {id: 'p', type: 'circle', source: 'g'}],
  });
}
const tile = new Uint8Array(readFileSync(tileFile));
const files = new Map<string, Uint8Array<ArrayBuffer>>();
let substitutes = 0;
async function loadResource(url: string) {
  if (/\/14\/14552\/6452\.(pbf|mvt)$/.test(url)) return tile;
  if (!files.has(url)) {
    let file = resolve(snapshot, 'cache', url.replaceAll('/', '%2F'));
    if (!densities && !existsSync(file) && /\d+-\d+\.pbf$/.test(url)) {
      file = resolve(snapshot, 'cache', 'https:%2F%2Ftiles.openfreemap.org%2Ffonts%2FNoto Sans Regular%2F0-255.pbf');
      substitutes++;
    }
    files.set(url, new Uint8Array(readFileSync(file)));
  }
  return files.get(url)!;
}

const hashes: Record<string, string> = {};
async function replay(sequence: string, ratios: number[]) {
  const runs = [];
  type Engine = typeof import('../../packages/ml2drender/src/index.ts');
  const cases: {variant: string; engine: Engine; options: InitOptions}[] = [];
  for (const variant of compareShared ? ['off', 'styles', 'both'] : ['off', 'four', 'budget']) {
    const wasm = await WebAssembly.compile(bytes);
    const engine = compareShared || variant === 'budget' ? candidate : base;
    const shared = compareShared && variant !== 'off'
      ? candidate.createCache(variant === 'styles' ? {glyphBytes: 0} : {}) : undefined;
    const cache = {ttlMs: 0, reuseSprites: false, reuseStyle: compareShared ? undefined : variant !== 'off', shared};
    const options: InitOptions = {wasm, cache, imageDecoder: 'wasm'};
    cases.push({variant, engine, options});
  }
  // In the shared replay each density gets three warmups and 15 draws. Rotate the first variant.
  const warmup = compareShared ? 3 * ratios.length : sequence.length;
  for (let step = -warmup; step < (compareShared ? 15 * ratios.length : 24); step++) {
    const id = Number(sequence.at(step % sequence.length));
    const pixelRatio = ratios[(step + warmup) % ratios.length];
    const key = id + '@' + pixelRatio;
    const sprite = styles[id].sprite + (pixelRatio === 2 ? '@2x' : '');
    for (let i = 0; i < cases.length; i++) {
      const {variant, engine, options} = cases.at((step + i) % cases.length)!;
      let glyphLoads = 0, spriteIndex = 0, spritePng = 0, tileLoads = 0;
      const start = performance.now();
      const r = await engine.MapRenderer.init(styles[id], {...options, loadResource(url: string) {
        if (/\d+-\d+\.pbf$/.test(url)) glyphLoads++;
        if (url === sprite + '.json') spriteIndex++;
        if (url === sprite + '.png') spritePng++;
        if (/\/14\/14552\/6452\.(pbf|mvt)$/.test(url)) tileLoads++;
        return loadResource(url);
      }});
      const image = await r.renderTile({z: 14, x: 14552, y: 6452, tileSize: 512, pixelRatio, margin: 0});
      const ms = performance.now() - start;
      const w = (r as unknown as {backend: {wasm: {memory: WebAssembly.Memory; live_bytes?: () => number}}}).backend.wasm;
      r.dispose();
      const live = w.live_bytes?.();
      const pages = w.memory.buffer.byteLength / 65536;
      assert.equal(image.width, 512 * pixelRatio);
      assert.equal(image.height, 512 * pixelRatio);
      if (compareShared) {
        assert.equal(tileLoads, 1);
        assert.equal(spriteIndex, 1);
        assert.equal(spritePng, 1);
      }
      const digest = hash(image.data);
      hashes[key] ??= digest;
      assert.equal(digest, hashes[key], key + ' ' + variant);
      if (step >= 0) runs.push({sequence, schedule: ratios.join(''), pixelRatio, step, variant, ms, live, pages,
        glyphLoads, spriteIndex, spritePng, size: options.cache?.shared?.size});
    }
  }
  for (const {options} of cases) options.cache?.shared?.dispose();
  return runs;
}

const runs = [];
for (const sequence of compareShared ? ['0', '1'] : ['0', '1', '12', '1234', '11223344', '5678']) {
  for (const ratios of densities ? [[1], [2], [1, 2], [2, 1]] : [[1]]) runs.push(...await replay(sequence, ratios));
}
const sheets = densities ? Object.fromEntries(styles.slice(0, 2).map((style, id) => [id,
  ['.json', '.png', '@2x.json', '@2x.png'].map(ext => hash(files.get(style.sprite + ext)!))])) : undefined;
const outputs = densities ? hashes : Object.values(hashes);
console.log(JSON.stringify({node: process.version, wasm: hash(bytes), substitutes, sheets, hashes: outputs, runs}));
