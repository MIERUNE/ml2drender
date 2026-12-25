// Run in the candidate checkout with the local fixtures described in style-cache.md.
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {existsSync, readFileSync} from 'node:fs';
import {resolve} from 'node:path';

const compareShared = process.argv.includes('--shared');
const [, , baseline, snapshot, tileFile, binary] = process.argv.filter(arg => arg !== '--shared');
assert(baseline && snapshot && tileFile, 'expected baseline checkout, snapshot, tile file and optional Wasm path');
const [base, candidate] = await Promise.all([baseline, '.'].map(p => import(resolve(p, 'packages/ml2drender/src/index.ts'))));
const bytes = readFileSync(binary ?? 'packages/ml2drender/wasm/ml2drender_wasm.wasm');
const hash = (data: Uint8Array) => createHash('sha256').update(data).digest('hex');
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
const files = new Map<string, Uint8Array>();
let substitutes = 0;
async function loadResource(url: string) {
  if (/\/14\/14552\/6452\.(pbf|mvt)$/.test(url)) return tile;
  if (!files.has(url)) {
    let file = resolve(snapshot, 'cache', url.replaceAll('/', '%2F'));
    if (!existsSync(file) && /\d+-\d+\.pbf$/.test(url)) {
      file = resolve(snapshot, 'cache', 'https:%2F%2Ftiles.openfreemap.org%2Ffonts%2FNoto Sans Regular%2F0-255.pbf');
      substitutes++;
    }
    files.set(url, new Uint8Array(readFileSync(file)));
  }
  return files.get(url)!;
}

const hashes: string[] = [];
const runs = [];
for (const sequence of compareShared ? ['0', '1'] : ['0', '1', '12', '1234', '11223344', '5678']) {
  const cases = [];
  for (const variant of compareShared ? ['off', 'styles', 'both'] : ['off', 'four', 'budget']) {
    const wasm = await WebAssembly.compile(bytes);
    const engine = compareShared || variant === 'budget' ? candidate : base;
    const shared = compareShared && variant !== 'off'
      ? candidate.createCache(variant === 'styles' ? {glyphBytes: 0} : {}) : undefined;
    const options = {wasm, cache: {ttlMs: 0, reuseStyle: compareShared ? undefined : variant !== 'off', shared}, imageDecoder: 'wasm'};
    cases.push({variant, engine, options});
  }
  // Warm up a complete cycle, then rotate the first variant at every step.
  for (let step = compareShared ? -3 : -sequence.length; step < (compareShared ? 15 : 24); step++) {
    const id = Number(sequence.at(step % sequence.length));
    for (let i = 0; i < cases.length; i++) {
      const {variant, engine, options} = cases.at((step + i) % cases.length)!;
      const start = performance.now();
      let glyphLoads = 0;
      const r = await engine.MapRenderer.init(styles[id], {...options, loadResource(url: string) {
        if (/\d+-\d+\.pbf$/.test(url)) glyphLoads++;
        return loadResource(url);
      }});
      const image = await r.renderTile({z: 14, x: 14552, y: 6452, tileSize: 512, margin: 0});
      const ms = performance.now() - start;
      const w = r.backend.wasm;
      r.dispose();
      const live = w.live_bytes?.();
      const pages = w.memory.buffer.byteLength / 65536;
      const digest = hash(image.data);
      hashes[id] ??= digest;
      assert.equal(digest, hashes[id]);
      if (step >= 0) runs.push({sequence, step, variant, ms, live, pages, glyphLoads, size: options.cache.shared?.size});
    }
  }
  for (const {options} of cases) options.cache.shared?.dispose();
}
console.log(JSON.stringify({node: process.version, wasm: hash(bytes), substitutes, hashes, runs}));
