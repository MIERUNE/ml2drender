// Replay a local snapshot of three styles on the same Tokyo tiles at both densities.
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {resolve} from 'node:path';
import {createCache, MapRenderer} from '../../packages/ml2drender/src/index.ts';

const [, , snapshot, binary] = process.argv.filter(a => !['--no-dem', '--overlap'].includes(a));
assert(snapshot, 'expected snapshot directory and optional Wasm path');
const dem = !process.argv.includes('--no-dem');
const batchSize = process.argv.includes('--overlap') ? 4 : 1;
const bytes = readFileSync(binary ?? 'packages/ml2drender/wasm/ml2drender_wasm.wasm');
const hash = (data: Uint8Array | Uint8ClampedArray) => createHash('sha256').update(data).digest('hex');
const styles = ['streets', 'gray', 'dark'].map(name => {
  const style = JSON.parse(readFileSync(resolve(snapshot, 'data', name + '.json'), 'utf8'));
  if (!dem) {
    delete style.sources.hillshadeSource;
    style.layers = style.layers.filter((l: {source?: string}) => l.source !== 'hillshadeSource');
  }
  return style;
});

// Shuffle the Cartesian product, preserving an identical geographic mix in each group.
type Job = {style: number; x: number; y: number; pixelRatio: number};
const jobs: Job[] = [];
for (let x = 14549; x < 14555; x++) {
  for (let y = 6449; y < 6455; y++) {
    for (const style of styles.keys()) {
      for (const pixelRatio of [1, 2]) jobs.push({style, x, y, pixelRatio});
    }
  }
}
let seed = 777;
for (let i = jobs.length - 1; i > 0; i--) {
  seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
  const j = Math.floor((seed / 2 ** 32) * (i + 1));
  [jobs[i], jobs[j]] = [jobs[j], jobs[i]];
}

const files = new Map<string, Uint8Array<ArrayBuffer> | null>();
async function load(url: string) {
  if (!files.has(url)) {
    const key = createHash('sha1').update(url).digest('hex');
    const file = readFileSync(resolve(snapshot, 'cache', key));
    files.set(url, file.length ? new Uint8Array(file) : null);
  }
  return files.get(url)!;
}

async function setup(variant: 'off' | 'styles' | 'glyphs' | 'both') {
  const wasm = await WebAssembly.compile(bytes);
  const shared = variant === 'off' ? undefined : createCache({
    styleBytes: variant === 'glyphs' ? 0 : undefined,
    glyphBytes: variant === 'styles' ? 0 : undefined,
  });
  return {variant, wasm, shared};
}
type Heap = {memory: WebAssembly.Memory; live_bytes?: () => number};
async function draw({wasm, shared}: Awaited<ReturnType<typeof setup>>, job: Job) {
  const {style, x, y, pixelRatio} = job;
  const sheet = styles[style].sprite + (pixelRatio === 2 ? '@2x' : '');
  let glyphs = 0, indices = 0, sprites = 0, elevation = 0;
  const renderer = await MapRenderer.init(styles[style], {
    wasm, cache: {ttlMs: 0, reuseSprites: false, shared}, imageDecoder: 'wasm',
    loadResource(url) {
      if (url === sheet + '.json') indices++;
      if (url === sheet + '.png') sprites++;
      if (/\d+-\d+\.pbf$/.test(url)) glyphs++;
      if (url.endsWith('.webp')) elevation++;
      return load(url);
    },
  });
  try {
    const image = await renderer.renderTile({z: 14, x, y, pixelRatio, tileSize: 512, margin: 0});
    const heap = (renderer as unknown as {backend: {wasm: Heap}}).backend.wasm;
    assert.equal(image.width, 512 * pixelRatio);
    assert.equal(image.height, 512 * pixelRatio);
    assert.equal(indices, 1);
    assert.equal(sprites, 1);
    assert.equal(elevation > 0, dem);
    return {heap, image, glyphs, elevation};
  } finally {
    renderer.dispose();
  }
}

// Preload files and establish an independent no-sharing reference before timing any variant.
const reference = await setup('off');
const hashes = [];
for (const job of jobs) hashes.push(hash((await draw(reference, job)).image.data));
const inputs = files.size;
const variants = await Promise.all((['off', 'styles', 'glyphs', 'both'] as const).map(setup));
const runs = [];
for (let first = 0; first < jobs.length; first += batchSize) {
  const batch = jobs.slice(first, first + batchSize);
  for (let i = 0; i < variants.length; i++) {
    const v = variants[(first / batchSize + i) % variants.length];
    const start = performance.now();
    const results = await Promise.all(batch.map(job => draw(v, job)));
    const ms = performance.now() - start;
    const {heap} = results[0];
    for (const [index, result] of results.entries()) {
      assert.equal(result.heap, heap);
      assert.equal(hash(result.image.data), hashes[first + index]);
    }
    runs.push({first, variant: v.variant, ms, pages: heap.memory.buffer.byteLength / 65536,
      live: heap.live_bytes?.(), size: v.shared?.size, glyphs: results.map(r => r.glyphs)});
  }
}
assert.equal(files.size, inputs);
for (const v of variants) v.shared?.dispose();
console.log(JSON.stringify({node: process.version, wasm: hash(bytes), dem, batchSize, inputs,
  missing: [...files.values()].filter(b => !b).length, jobs, hashes, runs}));
