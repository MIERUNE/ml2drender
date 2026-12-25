// Draw random city tiles with short-lived renderers and compare who keeps what between them.
//   node replay.ts <snapshot> <variant> <sequence> <overlap> [--fetch]
// Prints one JSON line. `--fetch` downloads what the snapshot lacks and measures nothing.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { createCache, type GlyphRequest, MapRenderer } from '../../../packages/ml2drender/src/index.ts';

const [, , snapshot, variant, sequence, overlapArg] = process.argv;
const overlap = Number(overlapArg);
const fetching = process.argv.includes('--fetch');
const DRAWS = 200;
const sha = (algorithm: string, data: string | Uint8Array | Uint8ClampedArray) => createHash(algorithm).update(data).digest('hex');
const styles = ['streets', 'gray', 'dark'].map(name => JSON.parse(readFileSync(resolve(snapshot, 'data', name + '.json'), 'utf8')));

let seed = 1000 + Number(sequence);
const random = () => (seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0) / 2 ** 32;
const pick = <T>(items: readonly T[]) => items[Math.floor(random() * items.length)]!;
const CITIES = [
  [139.767, 35.681], [135.5, 34.702], [136.882, 35.171], [141.351, 43.069],
  [130.42, 33.59], [140.882, 38.26], [132.475, 34.398], [127.681, 26.212],
] as const;
const jobs = Array.from({ length: DRAWS }, () => {
  const [lon, lat] = pick(CITIES);
  const z = pick([14, 15, 16]);
  const x = (lon + (random() - 0.5) * 0.6 + 180) / 360;
  const sin = Math.sin((lat + (random() - 0.5) * 0.6) * Math.PI / 180);
  const y = 0.5 - Math.log((1 + sin) / (1 - sin)) / (4 * Math.PI);
  return { style: pick([0, 1, 2]), z, x: Math.floor(x * 2 ** z), y: Math.floor(y * 2 ** z), pixelRatio: pick([1, 2]) };
});

// ---- The simulated network. Its own work is subtracted from the times.
const files = new Map<string, Promise<Uint8Array | null>>();
function file(url: string): Promise<Uint8Array | null> {
  let found = files.get(url);
  if (!found) files.set(url, found = (async () => {
    const path = resolve(snapshot, 'cache', sha('sha1', url));
    if (!existsSync(path)) {
      assert(fetching, 'not in the snapshot: ' + sha('sha1', url));
      const r = await fetch(url, { signal: AbortSignal.timeout(20_000) });
      if (!r.ok && r.status !== 404) throw new Error(String(r.status));
      writeFileSync(path, r.status === 200 ? new Uint8Array(await r.arrayBuffer()) : new Uint8Array());
    }
    const data = readFileSync(path);
    return data.length ? new Uint8Array(data) : null;
  })());
  return found;
}

/** Length-delimited and varint fields of a protobuf message. */
function* fields(b: Uint8Array): Generator<[tag: number, value: number, bytes: Uint8Array]> {
  let i = 0;
  const varint = () => {
    let n = 0, scale = 1, byte: number;
    do { byte = b[i++]!; n += (byte & 127) * scale; scale *= 128; } while (byte > 127);
    return n;
  };
  while (i < b.length) {
    const tag = varint(), value = varint();
    if ((tag & 7) === 2) { yield [tag >> 3, value, b.subarray(i, i + value)]; i += value; }
    else yield [tag >> 3, value, b.subarray(0, 0)];
  }
}
function readGlyphs(pbf: Uint8Array) {
  const glyphs = new Map<number, Uint8Array>();
  for (const [, , stack] of fields(pbf)) for (const [field, , glyph] of fields(stack)) {
    if (field === 3) for (const [f, id] of fields(glyph)) if (f === 1) { glyphs.set(id, glyph.slice()); break; }
  }
  return glyphs;
}
function writeGlyphs(glyphs: readonly Uint8Array[]): Uint8Array {
  const varint = (n: number): number[] => (n < 128 ? [n] : [(n & 127) | 128, ...varint(n >>> 7)]);
  const heads = glyphs.map(g => [26, ...varint(g.length)]);
  const size = glyphs.reduce((sum, g, i) => sum + heads[i]!.length + g.length, 0);
  const head = [10, ...varint(size)];
  const out = new Uint8Array(head.length + size);
  out.set(head);
  let at = head.length;
  glyphs.forEach((g, i) => { out.set(heads[i]!, at); out.set(g, at += heads[i]!.length); at += g.length; });
  return out;
}

const template: string = styles[0].glyphs;
assert(styles.every(s => s.glyphs === template));
const rangeUrl = (font: string, range: number) =>
  template.replace('{fontstack}', font).replace('{range}', `${range * 256}-${range * 256 + 255}`);
const parsed = new Map<string, Map<number, Uint8Array>>();
let server = 0;
const count = { glyphCalls: 0, characters: 0, glyphBytes: 0, spriteCalls: 0, spriteBytes: 0 };
let waits = new Set<number>();
let latency = () => 0;
const delay = async () => { const ms = latency(); if (ms) await new Promise(r => setTimeout(r, ms)); };

/** One answer with only the characters asked for, as a service that cuts glyphs out would give. */
async function subset(draw: number, requests: readonly GlyphRequest[]): Promise<Uint8Array[]> {
  count.glyphCalls++;
  waits.add(draw);
  await delay();
  const out: Uint8Array[] = [];
  for (const { font, codepoints } of requests) {
    for (const range of new Set(codepoints.map(c => c >> 8))) {
      const url = rangeUrl(font, range);
      if (!parsed.has(url)) parsed.set(url, readGlyphs(await file(url) ?? new Uint8Array()));
    }
    const start = performance.now();
    const answer = writeGlyphs(codepoints.flatMap(c => parsed.get(rangeUrl(font, c >> 8))!.get(c) ?? []));
    count.characters += codepoints.length;
    count.glyphBytes += answer.length;
    out.push(answer);
    server += performance.now() - start;
  }
  return out;
}

// ---- A host that keeps encoded glyphs itself: by character, evicting whole ranges, up to 8 MiB.
type Range = { glyphs: Map<number, Uint8Array | null>; bytes: number };
const kept = new Map<string, Range>();
let keptBytes = 0;
async function hostGlyphs(draw: number, requests: readonly GlyphRequest[]): Promise<Uint8Array[]> {
  const key = (font: string, c: number) => font + '/' + (c >> 8);
  const unknown = requests
    .map(({ font, codepoints }) => ({ font, codepoints: codepoints.filter(c => !kept.get(key(font, c))?.glyphs.has(c)) }))
    .filter(r => r.codepoints.length);
  const fresh = new Map<string, Map<number, Uint8Array>>();
  if (unknown.length) (await subset(draw, unknown)).forEach((pbf, i) => fresh.set(unknown[i]!.font, readGlyphs(pbf)));
  const answers = requests.map(({ font, codepoints }) => writeGlyphs(codepoints.flatMap(c => {
    const id = key(font, c);
    const range = kept.get(id) ?? { glyphs: new Map(), bytes: 0 };
    let glyph = range.glyphs.get(c);
    if (glyph === undefined) {
      glyph = fresh.get(font)?.get(c) ?? null;
      range.glyphs.set(c, glyph);
      range.bytes += glyph?.length ?? 0;
      keptBytes += glyph?.length ?? 0;
    }
    kept.delete(id);
    kept.set(id, range);
    return glyph ?? [];
  })));
  for (const [id, range] of kept) {
    if (keptBytes <= 8 << 20) break;
    kept.delete(id);
    keptBytes -= range.bytes;
  }
  return answers;
}

const VARIANTS: Record<string, { cache?: Parameters<typeof createCache>[0]; glyphs?: typeof subset }> = {
  none: {},
  host: { glyphs: hostGlyphs },
  glyphs: { cache: { styleBytes: 0, spriteBytes: 0 }, glyphs: subset },
  'glyphs+styles': { cache: { spriteBytes: 0 }, glyphs: subset },
  'glyphs+styles+sprites': { cache: {}, glyphs: subset },
};

let wasm = await WebAssembly.compile(readFileSync(new URL('../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));
const { cache, glyphs } = VARIANTS[variant!]!;
let shared: ReturnType<typeof createCache> | undefined;
let pages = 0;
async function draw(i: number, load = glyphs) {
  const { style, pixelRatio, ...tile } = jobs[i]!;
  const renderer = await MapRenderer.init(styles[style], {
    wasm, imageDecoder: 'wasm', cache: { ttlMs: 0, shared },
    loadGlyphs: load && (requests => load(i, requests)),
    async loadResource(url) {
      const bytes = await file(url);
      if (/\d+-\d+\.pbf$/.test(url)) { count.glyphCalls++; count.glyphBytes += bytes?.length ?? 0; waits.add(i); }
      if (url.startsWith(styles[style].sprite)) { count.spriteCalls++; count.spriteBytes += bytes?.length ?? 0; }
      await delay();
      return bytes;
    },
  });
  try {
    const image = await renderer.renderTile({ ...tile, tileSize: 512, pixelRatio });
    pages = (renderer as unknown as { backend: { wasm: { memory: WebAssembly.Memory } } }).backend.wasm.memory.buffer.byteLength / 65536;
    return image;
  } finally {
    renderer.dispose();
  }
}
async function pool(size: number, work: (i: number) => Promise<unknown>) {
  let next = 0;
  await Promise.all(Array.from({ length: size }, async () => { while (next < DRAWS) await work(next++); }));
}

if (fetching) {
  // Whole ranges, through the ordinary loader, so that every variant finds what it needs.
  await pool(8, i => draw(i, undefined));
  console.log(JSON.stringify({ sequence, files: files.size }));
} else {
  // Read all files first, in a different instance, without warming up the code more than one draw does.
  for (const url of JSON.parse(readFileSync(resolve(snapshot, `urls-${sequence}.json`), 'utf8'))) {
    const bytes = await file(url);
    if (/\d+-\d+\.pbf$/.test(url)) parsed.set(url, readGlyphs(bytes ?? new Uint8Array()));
  }
  shared = cache && createCache({ ...cache, maxAgeMs: Infinity });
  const ms: number[] = [], waited: number[] = [], hashes: string[] = [];
  if (overlap > 1) latency = () => 1 + Math.floor(random() * 10);
  const begin = performance.now();
  await pool(overlap, async i => {
    server = overlap > 1 ? server : 0;
    const start = performance.now();
    const image = await draw(i);
    ms[i] = performance.now() - start - (overlap > 1 ? 0 : server);
    waited[i] = +waits.has(i);
    hashes[i] = sha('sha256', image.data);
  });
  const total = performance.now() - begin;
  console.log(JSON.stringify({
    variant, sequence: Number(sequence), overlap, images: sha('sha256', hashes.join()), linearMiB: pages / 16,
    cacheMiB: (shared?.size ?? keptBytes) / 2 ** 20, total, ...count, ms, waited,
  }));
}
if (fetching) writeFileSync(resolve(snapshot, `urls-${sequence}.json`), JSON.stringify([...files.keys()]));
