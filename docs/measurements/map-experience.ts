// Replay a map over a simulated network and report the metrics of ../issues/map-experience-metrics.md.
// Run at the repository root after `pnpm build:wasm`. The first run downloads the resources into <dir>.
// node docs/measurements/map-experience.ts <dir> [--runs 3] [--filter <regex>] [--json <file>]
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { get } from 'node:https';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { parseArgs } from 'node:util';
import { gunzipSync } from 'node:zlib';

const { values: opts, positionals: [dir] } = parseArgs({
  allowPositionals: true,
  options: {
    runs: { type: 'string', default: '3' }, filter: { type: 'string', default: '' }, json: { type: 'string' },
  },
});
if (!dir) throw new Error('Pass a directory for the recorded resources');
if (!(Number(opts.runs) >= 1)) throw new Error('Pass at least one run');
mkdirSync(dir, { recursive: true });
const FRAME = 1000 / 60;
const STYLE = 'https://tiles.openfreemap.org/styles/liberty';
// `cpu` stretches every Wasm call. JavaScript outside Wasm runs at full speed.
const DEVICES = {
  desktop: { width: 1024, height: 768, pixelRatio: 1, rtt: 20, mbps: 100, cpu: 1 },
  phone: { width: 390, height: 844, pixelRatio: 2, rtt: 80, mbps: 20, cpu: 4 },
};
type Device = (typeof DEVICES)[keyof typeof DEVICES];
const CITIES: Record<string, [number, number]> = { tokyo: [139.7671, 35.6812], berlin: [13.3888, 52.517] };
const ZOOM = 14, DRAG_MS = 1000, DRAG_SPEED = 600; // CSS px per second

// Recorded responses: decoded bytes and the size on the wire.
type Resource = { bytes: Uint8Array<ArrayBuffer> | null; wire: number };
const resources = new Map<string, Promise<Resource>>();
let downloads = Promise.resolve();
function resource(url: string): Promise<Resource> {
  let found = resources.get(url);
  if (!found) resources.set(url, found = read(url));
  return found;
}
async function read(url: string): Promise<Resource> {
  const file = join(dir, createHash('sha256').update(url).digest('hex').slice(0, 24));
  if (!existsSync(file + '.json')) await (downloads = downloads.then(() => download(url, file)));
  const { status, wire } = JSON.parse(readFileSync(file + '.json', 'utf8'));
  return { bytes: status === 200 ? new Uint8Array(readFileSync(file)) : null, wire };
}
const download = (url: string, file: string) => new Promise<void>((resolve, reject) => {
  get(new URL(url), { headers: { 'accept-encoding': 'gzip' } }, async response => {
    try {
      const body = Buffer.concat(await response.toArray());
      const status = response.statusCode;
      if (status !== 200 && status !== 404) throw new Error(`HTTP ${status} for ${url}`);
      if (status === 200) writeFileSync(file, response.headers['content-encoding'] === 'gzip' ? gunzipSync(body) : body);
      writeFileSync(file + '.json', JSON.stringify({ url, status, wire: body.length }));
      resolve();
    } catch (error) {
      reject(error);
    }
  }).on('error', reject);
});

// Time spent in Wasm, stretched by the CPU factor.
let cpuFactor = 1, wasmMs = 0, nested = false;
const instantiate = WebAssembly.instantiate.bind(WebAssembly) as (m: WebAssembly.Module, imports?: WebAssembly.Imports) => Promise<WebAssembly.Instance>;
(WebAssembly as { instantiate: unknown }).instantiate = async (module: WebAssembly.Module, imports?: WebAssembly.Imports) => {
  const { exports } = await instantiate(module, imports);
  return { exports: Object.fromEntries(Object.entries(exports).map(([name, value]) => [name, typeof value !== 'function' ? value : (...args: unknown[]) => {
    if (nested) return value(...args);
    nested = true;
    const start = performance.now();
    try {
      return value(...args);
    } finally {
      const end = start + (performance.now() - start) * cpuFactor;
      while (performance.now() < end);
      wasmMs += performance.now() - start;
      nested = false;
    }
  }])) };
};
const { createMapSession } = await import('../../packages/ml2drender/src/index.ts');
const wasm = await WebAssembly.compile(readFileSync(new URL('../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));
const style = JSON.parse(new TextDecoder().decode((await resource(STYLE)).bytes!));

/** One warm connection: each response waits a round trip, then for its turn on the shared bandwidth. */
function network({ rtt, mbps }: Pick<Device, 'rtt' | 'mbps'>) {
  const stats = { requests: 0, bytes: 0 };
  let free = 0;
  return { stats, load: async (url: string) => {
    const { bytes, wire } = await resource(url);
    stats.requests++;
    stats.bytes += wire;
    free = Math.max(performance.now() + rtt, free) + wire * 8 / (mbps * 1000);
    await delay(Math.max(0, free - performance.now()));
    return bytes && bytes.slice();
  } };
}

/** Every fourth pixel in both directions, enough to compare frames. */
function thumbnail({ data, width, height }: { data: Uint8ClampedArray; width: number; height: number }) {
  const out = new Uint8Array(Math.ceil(width / 4) * Math.ceil(height / 4) * 3);
  let n = 0;
  for (let y = 0; y < height; y += 4) for (let x = 0; x < width; x += 4) {
    const i = (y * width + x) * 4;
    out[n++] = data[i]; out[n++] = data[i + 1]; out[n++] = data[i + 2];
  }
  return out;
}
const difference = (a: Uint8Array, b: Uint8Array) => a.reduce((sum, v, i) => sum + Math.abs(v - b[i]), 0);
const nextFrame = (origin: number) => delay(FRAME - (performance.now() - origin) % FRAME);
const p95 = (values: number[]) => values.sort((a, b) => a - b)[Math.ceil(values.length * 0.95) - 1];

/** `labels` queries each frame for the stability metric. That costs time, so the other metrics come from another run. */
async function replay(center: [number, number], device: Device, labels: boolean) {
  const { width, height, pixelRatio } = device;
  cpuFactor = labels ? 1 : device.cpu;
  wasmMs = 0;
  const { stats, load } = network(device);
  const session = createMapSession({ wasm, loadResource: load, queryable: labels });
  let dirty = true, wake: (() => void) | undefined;
  session.subscribe(() => { dirty = true; wake?.(); });
  const origin = performance.now();
  let overrun = 0;
  const view = (x: number) => ({ center: [center[0] + x * 360 / (512 * 2 ** ZOOM), center[1]] as [number, number], zoom: ZOOM, width, height, pixelRatio });
  async function draw(hints?: { panOrigin: ReturnType<typeof view> }) {
    dirty = false;
    const start = performance.now();
    const frame = await session.render(undefined, hints);
    if (!frame || !session.present(frame, () => {})) return;
    const end = performance.now();
    overrun += Math.max(0, end - start - FRAME);
    return { frame, end };
  }
  /** Draw on each notification until nothing is missing. */
  async function settle(seen: (frame: NonNullable<Awaited<ReturnType<typeof draw>>>) => void) {
    for (;;) {
      if (!dirty) await new Promise<void>(resolve => { wake = resolve; });
      await nextFrame(origin);
      const drawn = await draw();
      if (!drawn) continue;
      seen(drawn);
      if (!drawn.frame.isLoading && !drawn.frame.needsRedraw && !dirty) return drawn.end;
    }
  }

  // Cold view.
  await session.submit({ style, view: view(0) });
  const frames: { at: number; pixels: Uint8Array }[] = [];
  const shown = new Set<string>(), withdrawn = new Set<string>();
  let previous = new Set<string>(), picture = '';
  const complete = await settle(({ frame, end }) => {
    if (!labels) {
      frames.push({ at: end - origin, pixels: thumbnail(frame.image) });
      if (!frame.isLoading) picture = createHash('sha256').update(frame.image.data).digest('hex');
      return;
    }
    const { features } = session.presented.getSnapshot()!.queryRenderedFeatures();
    const now = new Set(features.filter(f => f.layer.type === 'symbol').map(f => f.key));
    for (const key of now) shown.add(key);
    for (const key of previous) if (!now.has(key)) withdrawn.add(key);
    previous = now;
  }) - origin;
  if (labels) {
    session.dispose();
    return { shown: shown.size, withdrawn: withdrawn.size };
  }
  const empty = frames[0].pixels, final = frames.at(-1)!.pixels, range = difference(empty, final);
  const left = frames.map(({ pixels }) => Math.min(1, difference(pixels, final) / range));
  const cold = {
    firstMapPaint: frames.find(({ pixels }) => difference(pixels, empty) > 0)!.at,
    speedIndex: frames[0].at + frames.slice(1).reduce((sum, { at }, i) => sum + (at - frames[i].at) * left[i], 0),
    complete, overrun, frames: frames.length, wasmMs, requests: stats.requests, megabytes: stats.bytes / 1e6,
  };

  // Drag west to east at a constant speed, with one input per display frame.
  overrun = 0;
  const start = performance.now(), inputs = Math.round(DRAG_MS / FRAME), latency: number[] = [];
  for (let drawn = 0; drawn < inputs;) {
    await nextFrame(start);
    const input = Math.min(inputs, Math.floor((performance.now() - start) / FRAME));
    if (input <= drawn) continue;
    await session.submit({ style, view: view(input * FRAME / 1000 * DRAG_SPEED) });
    const result = await draw({ panOrigin: view(0) });
    if (!result) continue;
    while (drawn < input) latency.push(result.end - (start + ++drawn * FRAME));
  }
  const dragOverrun = overrun, released = performance.now();
  dirty = true;
  const settled = await settle(() => {}) - released;
  session.dispose();
  return { picture, cold, drag: { response: p95(latency), overrun: dragOverrun, settled } };
}

const median = (values: number[]) => values.sort((a, b) => a - b)[values.length >> 1];
const medians = <T extends Record<string, number>>(rows: T[]) =>
  Object.fromEntries(Object.keys(rows[0]).map(key => [key, median(rows.map(row => row[key]))])) as T;
const results = [];
for (const [device, settings] of Object.entries(DEVICES)) for (const [city, center] of Object.entries(CITIES)) {
  if (!new RegExp(opts.filter).test(`${device} ${city}`)) continue;
  await replay(center, { ...settings, rtt: 0, mbps: 1e6, cpu: 1 }, false); // Record resources and warm up.
  const runs = [];
  for (let i = 0; i < Number(opts.runs); i++) runs.push(await replay(center, settings, false) as { picture: string; cold: Record<string, number>; drag: Record<string, number> });
  if (new Set(runs.map(run => run.picture)).size > 1) throw new Error('The runs ended with different pictures');
  const labels = await replay(center, settings, true);
  results.push({ device, city, cold: medians(runs.map(r => r.cold)), drag: medians(runs.map(r => r.drag)), labels });
  const { cold, drag } = results.at(-1)!;
  console.log(device, city, JSON.stringify({ cold, drag, labels }, (_, v) => typeof v === 'number' ? Math.round(v * 10) / 10 : v));
}
if (opts.json) writeFileSync(opts.json, JSON.stringify(results, null, 2));
