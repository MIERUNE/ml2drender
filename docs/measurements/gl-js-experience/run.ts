// Compare how a map loads and moves in ml2drender and MapLibre GL JS, in the same Chrome. See ../gl-js-experience.md.
// node docs/measurements/gl-js-experience/run.ts <recorded resources> [--runs 5] [--filter <regex>] [--engines a,b]
//   [--software] [--pictures <directory>] [--json <file>]
import { execFileSync, fork, type ChildProcess } from 'node:child_process';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { get } from 'node:https';
import { createRequire } from 'node:module';
import type { AddressInfo } from 'node:net';
import { loadavg } from 'node:os';
import { join, resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { parseArgs } from 'node:util';
import { gunzipSync } from 'node:zlib';
import type * as Playwright from 'playwright-core';
import type { InlineConfig } from 'vite';

const { values: opts, positionals: [recorded] } = parseArgs({ allowPositionals: true, options: {
  runs: { type: 'string', default: '5' }, filter: { type: 'string', default: '' }, engines: { type: 'string', default: 'ml2drender,maplibre' },
  software: { type: 'boolean', default: false }, pictures: { type: 'string' }, json: { type: 'string' },
} });
if (!recorded || !(Number(opts.runs) >= 1)) throw new Error('Usage: run.ts <recorded resources> [--runs 5] [--filter <regex>]');
mkdirSync(recorded, { recursive: true });
if (opts.pictures) mkdirSync(opts.pictures, { recursive: true });
// `slow` is the time a process runs and pauses in turn, in milliseconds. It makes the phone about four times slower.
const DEVICES: Record<string, { width: number; height: number; pixelRatio: number; rtt: number; mbps: number; slow?: [number, number] }> = {
  desktop: { width: 1024, height: 768, pixelRatio: 1, rtt: 20, mbps: 100 },
  phone: { width: 390, height: 844, pixelRatio: 2, rtt: 80, mbps: 20, slow: [2, 6] },
};
const CITIES = { tokyo: [139.7671, 35.6812], berlin: [13.3888, 52.517] };
const MARGIN = 300, TRAVEL = 600; // The mouse leaves the map on a phone, so the page is wider.
const ENGINES = opts.engines.split(',');

const root = resolve(import.meta.dirname, '../../..');
const demo = createRequire(join(root, 'examples/browser/package.json'));
const { chromium } = demo('playwright-core') as typeof Playwright;
const vite = await import(join(root, 'examples/browser/node_modules/vite/dist/node/index.js')) as { build(config: InlineConfig): Promise<unknown> };
const { output } = await vite.build({
  configFile: false, root: import.meta.dirname, logLevel: 'error', worker: { format: 'es' },
  resolve: { alias: { '@src': join(root, 'packages/ml2drender/src') } },
  build: { write: false, target: 'esnext', assetsInlineLimit: 0, rollupOptions: { input: join(import.meta.dirname, 'page.ts') } },
}) as { output: { fileName: string; isEntry?: boolean; code?: string; source?: string | Uint8Array }[] };
const entry = output.find(file => file.isEntry)!.fileName;
const glJs = join(root, 'packages/ml2drender-testing/node_modules/maplibre-gl/dist');

// The same files as ../map-experience.ts. What a map asks for beyond them is downloaded once.
const name = (url: string) => join(recorded, createHash('sha256').update(url).digest('hex').slice(0, 24));
const download = (url: string) => new Promise<void>((done, reject) => {
  get(new URL(url), { headers: { 'accept-encoding': 'gzip' } }, async response => {
    try {
      const body = Buffer.concat(await response.toArray()), status = response.statusCode;
      if (status !== 200 && status !== 404) throw new Error(`HTTP ${status} for ${url}`);
      if (status === 200) writeFileSync(name(url), response.headers['content-encoding'] === 'gzip' ? gunzipSync(body) : body);
      writeFileSync(name(url) + '.json', JSON.stringify({ url, status, wire: body.length }));
      done();
    } catch (error) {
      reject(error);
    }
  }).on('error', reject);
});
let bundle: Buffer | undefined;
/** One file for the page: header length, header and the response bodies. */
function bundled() {
  const header: [string, number, number, number][] = [], bodies: Buffer[] = [];
  let offset = 0;
  for (const file of readdirSync(recorded).filter(file => file.endsWith('.json'))) {
    const { url, status, wire } = JSON.parse(readFileSync(join(recorded, file), 'utf8'));
    const body = status === 200 ? readFileSync(join(recorded, file.slice(0, -5))) : null;
    header.push([url, body ? offset : -1, body?.length ?? 0, wire]);
    if (body) bodies.push(body);
    offset += body?.length ?? 0;
  }
  const json = Buffer.from(JSON.stringify(header)), length = Buffer.alloc(4);
  length.writeUInt32LE(json.length);
  return Buffer.concat([length, json, ...bodies]);
}
const TYPES: Record<string, string> = { js: 'text/javascript', mjs: 'text/javascript', wasm: 'application/wasm' };
const server = createServer(async (request, response) => {
  const { pathname, searchParams } = new URL(request.url!, 'http://localhost');
  response.setHeader('content-type', TYPES[pathname.split('.').at(-1)!] ?? 'application/octet-stream');
  if (pathname === '/') {
    const { width, height } = DEVICES[searchParams.get('device')!];
    response.setHeader('content-type', 'text/html');
    response.end(`<!doctype html><html lang="ja"><meta charset="utf-8"><link rel="icon" href="data:,"><body style="margin:0">
      <div id="map" style="position:absolute;left:${MARGIN}px;width:${width}px;height:${height}px"></div><script type="module" src="/${entry}"></script>`);
  } else if (pathname === '/bundle') response.end(bundle ??= bundled());
  else if (pathname === '/record') {
    const url = searchParams.get('url')!;
    try {
      await download(url);
      bundle = undefined;
      const { status, wire } = JSON.parse(readFileSync(name(url) + '.json', 'utf8'));
      response.writeHead(status === 200 ? 200 : 204, { 'x-wire': wire });
      response.end(status === 200 ? readFileSync(name(url)) : undefined);
    } catch (error) {
      console.error(error);
      response.writeHead(502).end();
    }
  } else if (/^\/gl\/[\w.-]+\.mjs$/.test(pathname)) response.end(readFileSync(join(glJs, pathname.slice(4))));
  else {
    const file = output.find(({ fileName }) => `/${fileName}` === pathname);
    if (!file) response.statusCode = 404;
    response.end(file && (file.code ?? file.source));
  }
});
await new Promise<void>(done => { server.listen(0, '127.0.0.1', done); });
const origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

const { CHROME_PATH } = process.env;
const browser = await chromium.launch({
  ...CHROME_PATH ? { executablePath: CHROME_PATH } : { channel: 'chrome' },
  args: ['--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1', ...opts.software ? ['--use-angle=swiftshader', '--enable-unsafe-swiftshader'] : []],
  // Playwright prefers software rendering in headless mode.
  ignoreDefaultArgs: opts.software ? [] : ['--enable-unsafe-swiftshader', '--disable-gpu'],
});
const devtools = await browser.newBrowserCDPSession();
const processes = async () => (await devtools.send('SystemInfo.getProcessInfo')).processInfo;
type Numbers = Record<string, number>;

async function replay(device: string, [lng, lat]: number[], engine: string, labels: boolean, picture?: string) {
  const { slow, pixelRatio, ...settings } = DEVICES[device], { width, height } = settings;
  const context = await browser.newContext({ viewport: { width: width + 2 * MARGIN, height }, deviceScaleFactor: pixelRatio });
  let slower: ChildProcess | undefined;
  try {
    const page = await context.newPage();
    page.on('pageerror', error => { console.error(engine, error); });
    const query = new URLSearchParams({ device, engine, lng: String(lng), lat: String(lat), ...labels && { labels: '1' } });
    for (const [key, value] of Object.entries(settings)) query.set(key, String(value));
    await page.goto(`${origin}/?${query}`);
    await page.waitForFunction(() => window.api);
    const renderer = await page.evaluate(() => window.api.renderer);
    if (renderer && /swiftshader/i.test(renderer) !== opts.software) throw new Error(`Unexpected WebGL renderer ${renderer}`);
    const cpu = async () => {
      const all = await processes();
      const seconds = (type: string) => all.filter(p => p.type === type).reduce((sum, p) => sum + p.cpuTime, 0) * 1000;
      return { renderer: seconds('renderer'), gpu: seconds('GPU') };
    };
    let slowdown = 1;
    if (slow && !labels) {
      const fast = await page.evaluate(() => window.api.busy());
      const pids = (await processes()).filter(p => p.type === 'renderer').map(p => String(p.id));
      slower = fork(join(import.meta.dirname, 'slow.ts'), [...slow.map(String), ...pids]);
      await once(slower, 'message');
      slowdown = await page.evaluate(() => window.api.busy()) / fast;
    }
    const start = await cpu();
    const cold = await page.evaluate(() => window.api.load()) as Numbers;
    if (labels) return { labels: cold, renderer };
    const loaded = await cpu();
    Object.assign(cold, { cpu: loaded.renderer - start.renderer, gpuProcess: loaded.gpu - start.gpu, slowdown });
    if (picture) await page.locator('#map').screenshot({ path: picture });

    const x = MARGIN + Math.min(width - 20, width / 2 + TRAVEL / 2), y = height / 2 + 40; // GL JS ignores a move that ends exactly at the center.
    const input = await context.newCDPSession(page);
    const mouse = (type: 'mousePressed' | 'mouseMoved' | 'mouseReleased', left: number, held: boolean) => input.send('Input.dispatchMouseEvent', {
      type, x: left, y, button: held || type === 'mouseReleased' ? 'left' : 'none', buttons: held ? 1 : 0, clickCount: type === 'mouseMoved' ? 0 : 1,
    });
    async function move(mode: 'drag' | 'zoom', by = 0) {
      const from = await cpu();
      // Both libraries ignore the first pixels of a drag. Get past them before the clock starts.
      if (mode === 'drag') {
        await mouse('mousePressed', x + 10, true);
        await mouse('mouseMoved', x, true);
        await delay(200);
      }
      await page.evaluate(([mode, x, by]) => { window.api.begin(mode, x, by); }, [mode, x, by] as const);
      const sent: Promise<unknown>[] = [], began = performance.now();
      for (let i = 1; i <= 60; i++) {
        while (performance.now() < began + i * 1000 / 60) await delay(1);
        sent.push(mouse('mouseMoved', x - i * TRAVEL / 60, mode === 'drag'));
      }
      await delay(200); // Release at rest, so that GL JS adds no inertia. It is off in ml2drender.
      sent.push(mouse('mouseReleased', x - TRAVEL, false));
      // GL JS only learns of a release outside the map from the next move.
      sent.push(mouse('mouseMoved', x - TRAVEL + 1, false));
      await Promise.all(sent);
      const result: Numbers = await page.evaluate(() => window.api.finish());
      const to = await cpu();
      return { ...result, cpu: to.renderer - from.renderer, gpuProcess: to.gpu - from.gpu };
    }
    const drag = await move('drag'), zoomIn = await move('zoom', 1.5), zoomOut = await move('zoom', -2.5);
    const rss = execFileSync('ps', ['-o', 'rss=', '-p', (await processes()).filter(p => p.type === 'renderer' || p.type === 'GPU').map(p => p.id).join(',')], { encoding: 'utf8' });
    const memory = rss.trim().split(/\s+/).reduce((sum, kb) => sum + Number(kb) / 1024, 0);
    return { cold, drag, zoomIn, zoomOut, memory: { mib: memory }, unrecorded: await page.evaluate(() => window.api.unrecorded()), renderer };
  } finally {
    if (slower) {
      const ended = once(slower, 'exit');
      slower.kill();
      await ended;
    }
    await context.close();
  }
}

const results = [];
try {
  for (const device of Object.keys(DEVICES)) for (const [city, center] of Object.entries(CITIES)) {
    if (!new RegExp(opts.filter).test(`${device} ${city}`)) continue;
    const runs = new Map(ENGINES.map(engine => [engine, [] as Record<string, Numbers>[]]));
    const labels = new Map<string, Numbers>();
    let renderer: string | undefined;
    // The first run records resources and fills the shader cache.
    for (const engine of ENGINES) {
      await replay(device, center, engine, false, opts.pictures && join(opts.pictures, `${device}-${city}-${engine}.png`));
      labels.set(engine, (await replay(device, center, engine, true)).labels!);
    }
    for (let run = 0; run < Number(opts.runs); run++) for (let i = 0; i < ENGINES.length; i++) {
      const engine = ENGINES[(run + i) % ENGINES.length];
      const { unrecorded, renderer: used, labels: _, ...measured } = await replay(device, center, engine, false);
      if (unrecorded?.length) throw new Error(`Not recorded: ${unrecorded}`);
      renderer ??= used;
      runs.get(engine)!.push(measured as Record<string, Numbers>);
    }
    const load = Math.round(loadavg()[0] * 10) / 10; // Other programs on the machine show up here.
    for (const [engine, all] of runs) {
      const summary: Record<string, unknown> = {};
      for (const part of Object.keys(all[0])) summary[part] = Object.fromEntries(Object.keys(all[0][part]).map(key => {
        const sorted = all.map(run => run[part][key]).sort((a, b) => a - b).map(v => Math.round(v * 10) / 10);
        return [key, [sorted[sorted.length >> 1], sorted[0], sorted.at(-1)!]];
      }));
      const result = { device, city, engine, webgl: renderer, chrome: browser.version(), load, ...summary, labels: labels.get(engine) };
      results.push(result);
      console.log(`\n${device} ${city} ${engine} (load average ${load})`);
      for (const [part, values] of Object.entries(summary)) console.log(' ', part.padEnd(8), Object.entries(values as Record<string, number[]>)
        .map(([key, [middle, low, high]]) => `${key} ${middle}${low === high ? '' : ` (${low}–${high})`}`).join(', '));
      console.log('  labels  ', JSON.stringify(labels.get(engine)));
    }
  }
} finally {
  if (opts.json) writeFileSync(opts.json, JSON.stringify(results, null, 2));
  await browser.close();
  server.close();
}
