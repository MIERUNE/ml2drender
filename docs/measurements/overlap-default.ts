// Blocking draws with and without `overlapGlyphs` under simulated latency. See overlap-default.md.
//   node overlap-default.ts <directory> [pairs] [filter]
// Resources missing from the directory are downloaded into it by the untimed first run.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { deflateSync, crc32 } from 'node:zlib';
import { type GlyphRequest, MapRenderer } from '../../packages/ml2drender/src/index.ts';

const SCENES = ['tile', 'view', 'dem', 'margin', 'projected'] as const;
type Scene = typeof SCENES[number];
type Case = { scene: Scene; loader: 'ranges' | 'points'; cache: 'kept' | 'none'; draws: number; latency: number };
const [directory, pairs = '5', filter = '', child, mode] = process.argv.slice(2);
assert.ok(directory, 'usage: node overlap-default.ts <directory> [pairs] [filter]');
mkdirSync(directory, { recursive: true });
const sha = (data: string | Uint8Array | Uint8ClampedArray) => createHash('sha1').update(data).digest('hex');
const quantile = (v: number[], q: number) => v.toSorted((a, b) => a - b)[Math.min(v.length - 1, Math.floor(v.length * q))]!;

// ---- A virtual clock: this thread's CPU time plus simulated waits, so other load on the machine matters little.
type Timer = { at: number; order: number; run: () => void };
const timers = new Map<number, Timer>();
let skipped = 0, timerId = 0, running = false;
const cpuNow = () => { const t = process.threadCpuUsage(); return (t.user + t.system) / 1000; };
const now = () => skipped + cpuNow();
function startClock() {
  running = true;
  globalThis.setTimeout = ((fn: (...a: unknown[]) => void, ms = 0, ...args: unknown[]) => {
    timers.set(++timerId, { at: now() + Math.max(ms, 0), order: timerId, run: () => fn(...args) });
    return timerId;
  }) as unknown as typeof setTimeout;
  globalThis.clearTimeout = ((id: number) => { timers.delete(id); }) as typeof clearTimeout;
  const pump = () => {
    if (!running) return;
    const begin = cpuNow();
    let id = 0, first: Timer | undefined;
    for (const [key, t] of timers) if (!first || t.at < first.at || (t.at === first.at && t.order < first.order)) { id = key; first = t; }
    skipped -= cpuNow() - begin;
    if (first) {
      timers.delete(id);
      skipped += Math.max(0, first.at - now());
      first.run();
    }
    setImmediate(pump);
  };
  setImmediate(pump);
}

// ---- Resources
const files = new Map<string, Uint8Array>();
async function file(url: string): Promise<Uint8Array> {
  if (url.startsWith('dem:')) return dem;
  let bytes = files.get(url);
  if (!bytes) {
    const path = join(directory!, url.replace(/[^A-Za-z0-9]/g, '_'));
    if (!existsSync(path)) {
      assert(mode === 'fetch', 'missing ' + url);
      const response = await fetch(url);
      if (!response.ok) throw new Error(`${response.status} ${url}`);
      writeFileSync(path, new Uint8Array(await response.arrayBuffer()));
    }
    files.set(url, bytes = new Uint8Array(readFileSync(path)));
  }
  return bytes;
}
/** A 256 px terrarium tile with gentle waves, so that hillshade has something to draw. */
const dem = (() => {
  const raw = Buffer.alloc(256 * (256 * 3 + 1));
  for (let y = 0; y < 256; y++) for (let x = 0; x < 256; x++) {
    const h = 32768 + 100 + 60 * Math.sin(x * Math.PI / 32) * Math.sin(y * Math.PI / 32);
    raw.set([h >> 8, h & 255, (h % 1) * 256], y * 769 + 1 + x * 3);
  }
  const chunk = (type: string, data: Uint8Array) => {
    const body = Buffer.concat([Buffer.from(type), data]), out = Buffer.alloc(body.length + 8);
    out.writeUInt32BE(data.length); body.copy(out, 4); out.writeUInt32BE(crc32(body), body.length + 4);
    return out;
  };
  const head = Buffer.alloc(13);
  head.writeUInt32BE(256, 0); head.writeUInt32BE(256, 4); head.set([8, 2], 8);
  return new Uint8Array(Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    chunk('IHDR', head), chunk('IDAT', deflateSync(raw)), chunk('IEND', new Uint8Array())]));
})();

function* fields(b: Uint8Array): Generator<[number, number, Uint8Array]> {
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
const ranges = new Map<string, Map<number, Uint8Array>>();
async function glyphs(url: string) {
  let found = ranges.get(url);
  if (!found) {
    ranges.set(url, found = new Map());
    for (const [, , stack] of fields(await file(url))) for (const [field, , glyph] of fields(stack)) {
      if (field === 3) for (const [f, id] of fields(glyph)) if (f === 1) { found.set(id, glyph); break; }
    }
  }
  return found;
}
/** Only the characters asked for, as a service that cuts glyphs out would answer. */
async function subset(template: string, { font, codepoints }: GlyphRequest): Promise<Uint8Array> {
  const varint = (n: number): number[] => (n < 128 ? [n] : [(n & 127) | 128, ...varint(n >>> 7)]);
  const parts: Uint8Array[] = [];
  for (const c of codepoints) {
    const lo = c & ~255;
    const glyph = (await glyphs(template.replace('{fontstack}', font).replace('{range}', `${lo}-${lo + 255}`))).get(c);
    if (glyph) parts.push(Uint8Array.from([26, ...varint(glyph.length)]), glyph);
  }
  const body = Buffer.concat(parts);
  return new Uint8Array(Buffer.concat([Uint8Array.from([10, ...varint(body.length)]), body]));
}

// ---- One run in its own process, as Wasm memory never shrinks
const rows: Record<number, [number, number]> = { 14552: [6444, 6452], 14553: [6444, 6452], 14554: [6444, 6451], 14555: [6445, 6450], 14556: [6445, 6449], 14557: [6445, 6448], 14558: [6446, 6447] };
const order = (x: number, y: number) => (x * 7919 + y * 104729) % 1009;
const tiles = Object.entries(rows).flatMap(([x, [from, to]]) =>
  Array.from({ length: to - from + 1 }, (_, i) => [Number(x), from + i] as const)).sort((a, b) => order(...a) - order(...b));

// UTM zone 54N, on a grid whose z14 tiles cover about as much ground as the Mercator ones.
const SIZE = 32_500_000;
const parameter = (name: string, value: number, unit: string) => ({ name, value, unit });
const UTM54 = {
  type: 'ProjectedCRS', name: 'WGS 84 / UTM zone 54N',
  base_crs: {
    name: 'WGS 84', datum: { type: 'GeodeticReferenceFrame', name: 'World Geodetic System 1984', ellipsoid: { name: 'WGS 84', semi_major_axis: 6378137, inverse_flattening: 298.257223563 } },
    coordinate_system: { subtype: 'ellipsoidal', axis: [{ name: 'Latitude', abbreviation: 'lat', direction: 'north', unit: 'degree' }, { name: 'Longitude', abbreviation: 'lon', direction: 'east', unit: 'degree' }] },
  },
  conversion: { name: 'UTM zone 54N', method: { name: 'Transverse Mercator' }, parameters: [
    parameter('Latitude of natural origin', 0, 'degree'), parameter('Longitude of natural origin', 141, 'degree'),
    parameter('Scale factor at natural origin', 0.9996, 'unity'), parameter('False easting', 500000, 'metre'), parameter('False northing', 0, 'metre'),
  ] },
  coordinate_system: { subtype: 'Cartesian', axis: [{ name: 'Easting', abbreviation: 'E', direction: 'east', unit: 'metre' }, { name: 'Northing', abbreviation: 'N', direction: 'north', unit: 'metre' }] },
};
const GRID = { name: 'EPSG:32654', projjson: UTM54, tileMatrixSet: { origin: [-SIZE / 2, SIZE / 2] as [number, number], extentAtZoom0: SIZE } };

async function run({ scene, loader, cache, draws, latency }: Case, overlapGlyphs: boolean) {
  const style = JSON.parse(Buffer.from(await file('https://tiles.openfreemap.org/styles/liberty')).toString());
  if (scene === 'dem') {
    style.sources.dem = { type: 'raster-dem', encoding: 'terrarium', tileSize: 256, maxzoom: 12, tiles: ['dem:{z}/{x}/{y}'] };
    const first = style.layers.findIndex((l: { type: string }) => l.type === 'line');
    style.layers.splice(first, 0, { id: 'hills', type: 'hillshade', source: 'dem' });
  }
  const template: string = style.glyphs;
  let requests = 0, glyphRequests = 0, bytes = 0;
  // Lognormal with the given median. A URL always takes the same time, in both modes.
  const wait = (key: string) => {
    if (!latency) return;
    const h = createHash('sha1').update(key).digest();
    const u = (h.readUInt32BE(0) + 1) / 2 ** 32, v = h.readUInt32BE(4) / 2 ** 32;
    const ms = latency * Math.exp(0.6 * Math.sqrt(-2 * Math.log(u)) * Math.cos(2 * Math.PI * v));
    return new Promise(resolve => setTimeout(resolve, ms));
  };
  const settings = {
    wasm: new WebAssembly.Module(readFileSync(new URL('../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url))),
    cache: cache === 'kept' ? { ttlMs: Infinity } : { ttlMs: 0, reuseStyle: true }, overlapGlyphs, imageDecoder: 'wasm' as const,
    async loadResource(url: string) {
      requests++;
      if (url.includes('/fonts/')) glyphRequests++;
      const data = await file(url);
      bytes += data.length;
      await wait(url);
      return data;
    },
    ...loader === 'points' && { async loadGlyphs(wanted: readonly GlyphRequest[]) {
      requests++;
      glyphRequests++;
      const data = await Promise.all(wanted.map(r => subset(template, r)));
      for (const d of data) bytes += d.length;
      await wait('glyphs' + requests);
      return data;
    } },
  };
  const jobs = scene === 'view'
    ? tiles.slice(0, 24).map(([x, y]) => {
      const n = 2 ** 14, px = x + 0.3, py = y + 0.7;
      return { center: [px / n * 360 - 180, Math.atan(Math.sinh(Math.PI * (1 - 2 * py / n))) * 180 / Math.PI] as [number, number], zoom: 14, width: 1024, height: 768 };
    })
    : tiles.map(([x, y]) => ({ z: 14, x, y, tileSize: 512, pixelRatio: 2, ...scene === 'margin' && { margin: 64 } }));
  const map = await MapRenderer.init(style, settings);
  const grid = map.projected(GRID);
  const images: string[] = [], times: number[] = [];
  if (mode !== 'fetch') startClock(); // Real downloads need real timers.
  const cpu = cpuNow(), start = now();
  let next = 0;
  await Promise.all(Array.from({ length: draws }, async () => {
    while (next < jobs.length) {
      const i = next++, job = jobs[i]!, begin = now();
      const image = scene === 'projected' && 'z' in job ? await grid.renderTile({ ...job, x: 8387 + i % 6, y: 6194 + Math.floor(i / 6) })
        : 'z' in job ? await map.renderTile(job) : await map.renderView(job);
      times[i] = now() - begin;
      images[i] = sha(image.data);
    }
  }));
  const wall = now() - start, used = cpuNow() - cpu;
  running = false;
  return {
    p50: quantile(times, 0.5), p95: quantile(times, 0.95), wall, cpu: used,
    mib: (map as any).backend.wasm.memory.buffer.byteLength / 2 ** 20,
    requests, glyphRequests, mb: bytes / 1e6, hash: sha(images.join()),
  };
}
type Result = Awaited<ReturnType<typeof run>>;

if (child) {
  const c: Case = JSON.parse(child);
  // Fill the file and glyph caches first, so that no run times them.
  for (const name of existsSync(join(directory, 'urls.json')) ? JSON.parse(readFileSync(join(directory, 'urls.json'), 'utf8')) : []) {
    await file(name);
    if (c.loader === 'points' && name.includes('/fonts/')) await glyphs(name);
  }
  const result = await run(c, mode === 'on');
  console.log(JSON.stringify({ ...result, ...mode === 'fetch' && { urls: [...files.keys()] } }));
} else {
  const start = (c: Case, how: 'on' | 'off' | 'fetch'): Result & { urls?: string[] } => JSON.parse(execFileSync(process.execPath,
    ['--no-warnings', fileURLToPath(import.meta.url), directory, '1', '', JSON.stringify(c), how], { encoding: 'utf8', maxBuffer: 2 ** 26 }));
  const urls = new Set<string>();
  if (!existsSync(join(directory, 'urls.json'))) for (const scene of SCENES) for (const loader of ['ranges', 'points'] as const) {
    for (const url of start({ scene, loader, cache: 'kept', draws: 8, latency: 0 }, 'fetch').urls!) urls.add(url);
  }
  if (urls.size) writeFileSync(join(directory, 'urls.json'), JSON.stringify([...urls]));
  const cases: Case[] = [];
  for (const scene of SCENES) for (const loader of ['ranges', 'points'] as const)
    for (const cache of ['kept', 'none'] as const) for (const [draws, latency] of [[1, 50], [8, 50], [32, 50], [1, 0]] as const)
      cases.push({ scene, loader, cache, draws, latency });
  const fixed = (n: number) => n.toFixed(n < 100 ? 1 : 0);
  console.log('scene loader cache draws latency | p50 | p95 | wall | cpu | MiB | requests | glyph requests | MB   (off → on, medians)');
  for (const c of cases) {
    const name = `${c.scene} ${c.loader} ${c.cache} ${c.draws} ${c.latency}`;
    if (!new RegExp(filter).test(name)) continue;
    const off: Result[] = [], on: Result[] = [];
    for (let i = 0; i < Number(pairs); i++) {
      for (const how of i % 2 ? ['on', 'off'] as const : ['off', 'on'] as const) (how === 'on' ? on : off).push(start(c, how));
    }
    const same = new Set([...off, ...on].map(r => r.hash)).size === 1;
    appendFileSync(join(directory, 'results.jsonl'), JSON.stringify({ ...c, off, on }) + '\n');
    const keys = ['p50', 'p95', 'wall', 'cpu', 'mib', 'requests', 'glyphRequests', 'mb'] as const;
    console.log(name, '|', keys.map(k => `${fixed(quantile(off.map(r => r[k]), 0.5))} → ${fixed(quantile(on.map(r => r[k]), 0.5))}`).join(' | '), same ? '' : 'PIXELS DIFFER');
  }
}
