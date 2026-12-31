// Count glyph requests while a map of Tokyo moves, and time each move over a simulated network. See ../glyph-loading.md.
// Run at the repository root after `pnpm build:wasm`. The first run downloads the resources into <dir>.
// node docs/measurements/glyph-loading/moves.ts <dir> [--runs 3] [--filter <regex>]
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { get } from 'node:https';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { parseArgs } from 'node:util';
import { gunzipSync } from 'node:zlib';
import { createMapSession } from '../../../packages/ml2drender/src/index.ts';
import { glyphServer } from './glyph-server.ts';

const { values: opts, positionals: [dir] } = parseArgs({
  allowPositionals: true, options: { runs: { type: 'string', default: '3' }, filter: { type: 'string', default: '' } },
});
if (!dir || !(Number(opts.runs) >= 1)) throw new Error('Usage: moves.ts <dir> [--runs 3] [--filter <regex>]');
mkdirSync(dir, { recursive: true });
const NETWORKS = { fast: { rtt: 20, mbps: 100 }, slow: { rtt: 80, mbps: 20 } };
// `cached` answers repeated URLs at once, like a perfect HTTP cache.
const MODES = ['ranges', 'cached', 'characters'] as const;

// The first view, eight pans, three zooms at the last position, one far out, and back to the start.
const VIEWS = [
  [0, 0, 14], ...Array.from({ length: 8 }, (_, i) => [600 * (i + 1), (i + 1) % 3 * 160, 14]),
  [4800, 320, 15], [4800, 320, 16], [4800, 320, 13], [4800, 320, 11], [0, 0, 14],
].map(([x, y, zoom]) => ({
  center: [139.7671 + x * 360 / (512 * 2 ** 14), 35.6812 - y * 360 / (512 * 2 ** 14)] as [number, number],
  zoom, width: 1024, height: 768,
}));

// Recorded responses, in the format of ../map-experience.ts.
const path = (url: string) => join(dir, createHash('sha256').update(url).digest('hex').slice(0, 24));
type Resource = { bytes: Buffer | null; wire: number };
const resources = new Map<string, Promise<Resource>>();
let downloads: Promise<void> = Promise.resolve();
function resource(url: string) {
  let found = resources.get(url);
  if (!found) resources.set(url, found = read(url));
  return found;
}
async function read(url: string): Promise<Resource> {
  const file = path(url);
  if (!existsSync(file + '.json')) await (downloads = downloads.then(() => download(url, file)));
  const { status, wire } = JSON.parse(readFileSync(file + '.json', 'utf8'));
  return { bytes: status === 200 ? readFileSync(file) : null, wire };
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
const glyphs = glyphServer(url => {
  const { status } = JSON.parse(readFileSync(path(url) + '.json', 'utf8'));
  return status === 200 ? readFileSync(path(url)) : null;
});

const wasm = await WebAssembly.compile(readFileSync(new URL('../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));
const style = JSON.parse(String((await resource('https://tiles.openfreemap.org/styles/liberty')).bytes));

async function replay(mode: typeof MODES[number], { rtt, mbps }: { rtt: number; mbps: number }) {
  let free = 0, requests = 0, bytes = 0;
  const cache = new Set<string>(), wanted = new Set<string>();
  /** One warm connection: each response waits a round trip, then for its turn on the shared bandwidth. */
  async function arrive(start: number, wire: number, glyph: boolean) {
    if (glyph) {
      requests++;
      bytes += wire;
    }
    free = Math.max(start + rtt, free) + wire * 8 / (mbps * 1000);
    await delay(Math.max(0, free - performance.now()));
  }
  const session = createMapSession({
    wasm,
    localIdeographFontFamily: false,
    async loadResource(url) {
      const start = performance.now();
      const { bytes, wire } = await resource(url);
      if (mode !== 'cached' || !cache.has(url)) await arrive(start, wire, url.includes('/fonts/'));
      cache.add(url);
      return bytes && new Uint8Array(bytes);
    },
    ...(mode === 'characters' && {
      async loadGlyphs(needed) {
        const start = performance.now();
        for (const { font, codepoints } of needed) for (const cp of codepoints) {
          assert(!wanted.has(`${font} ${cp}`), 'a character was requested twice');
          wanted.add(`${font} ${cp}`);
        }
        const { wire, pbfs } = glyphs(needed);
        await arrive(start, wire, true);
        return pbfs.map(pbf => new Uint8Array(pbf));
      },
    }),
  });
  let dirty = true, wake: (() => void) | undefined;
  session.subscribe(() => { dirty = true; wake?.(); });
  const steps: { ms: number; requests: number; megabytes: number }[] = [], pictures = createHash('sha256');
  for (const view of VIEWS) {
    requests = bytes = 0;
    dirty = true;
    const start = performance.now();
    await session.submit({ style, view });
    for (;;) {
      if (!dirty) await new Promise<void>(resolve => { wake = resolve; });
      dirty = false;
      const frame = await session.render();
      if (!frame || !session.present(frame, () => {})) continue;
      if (frame.needsRedraw) dirty = true;
      if (frame.isLoading || dirty) continue;
      pictures.update(frame.image.data);
      break;
    }
    steps.push({ ms: performance.now() - start, requests, megabytes: bytes / 1e6 });
  }
  session.dispose();
  const sum = (key: 'ms' | 'requests' | 'megabytes') => steps.slice(1).reduce((total, step) => total + step[key], 0);
  return { first: steps[0], moves: { ms: sum('ms'), requests: sum('requests'), megabytes: sum('megabytes') }, pictures: pictures.digest('hex') };
}

const { pictures } = await replay('ranges', { rtt: 0, mbps: 1e6 }); // Record resources and warm up.
await replay('characters', { rtt: 0, mbps: 1e6 }); // Read the characters of every range file.
const median = (values: number[]) => values.sort((a, b) => a - b)[values.length >> 1];
for (const [name, network] of Object.entries(NETWORKS)) {
  const modes = MODES.filter(mode => new RegExp(opts.filter).test(`${name} ${mode}`));
  const results = modes.map(() => [] as Awaited<ReturnType<typeof replay>>[]);
  for (let run = 0; run < Number(opts.runs); run++) for (const [i, mode] of modes.entries()) results[i].push(await replay(mode, network));
  for (const [i, mode] of modes.entries()) for (const part of ['first', 'moves'] as const) {
    for (const result of results[i]) assert.equal(result.pictures, pictures, 'the pictures differ');
    const times = results[i].map(result => result[part].ms), { requests, megabytes } = results[i][0][part];
    console.log(`${name} ${mode} ${part}: ${median(times).toFixed(0)} ms (${times[0].toFixed(0)}–${times.at(-1)!.toFixed(0)}), ${requests} glyph requests, ${megabytes.toFixed(2)} MB`);
  }
}
