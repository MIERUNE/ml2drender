// Compare three ways to get CJK glyphs in headless Chrome. See ../glyph-loading.md.
// node docs/measurements/glyph-loading/run.ts <recorded resources> <picture directory> [--runs 5] [--filter <regex>]
import { spawn } from 'node:child_process';
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type IncomingMessage } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { parseArgs } from 'node:util';
import { gzipSync } from 'node:zlib';

const { values: opts, positionals: [recorded, pictures] } = parseArgs({
  allowPositionals: true, options: { runs: { type: 'string', default: '5' }, filter: { type: 'string', default: '' } },
});
if (!pictures || !(Number(opts.runs) >= 1)) throw new Error('Usage: run.ts <recorded resources> <picture directory> [--runs 5] [--filter <regex>]');
mkdirSync(pictures, { recursive: true });
const DEVICES = {
  desktop: { width: 1024, height: 768, pixelRatio: 1, rtt: 20, mbps: 100, cpu: 1 },
  phone: { width: 390, height: 844, pixelRatio: 2, rtt: 80, mbps: 20, cpu: 4 },
};
const MODES = ['ranges', 'device', 'characters'];

const root = resolve(import.meta.dirname, '../../..');
const vite = await import(resolve(root, 'examples/browser/node_modules/vite/dist/node/index.js'));
const { output } = await vite.build({
  configFile: false, root: import.meta.dirname, logLevel: 'error',
  resolve: { alias: { '@src': resolve(root, 'packages/ml2drender/src') } },
  build: { write: false, target: 'esnext', assetsInlineLimit: 0, rollupOptions: { input: join(import.meta.dirname, 'page.ts') } },
});
const entry = output.find((file: { isEntry?: boolean }) => file.isEntry).fileName;

// One file for the page: header length, header and the response bodies.
const files = new Map<string, Buffer | null>();
const header: [string, number, number, number][] = [], bodies: Buffer[] = [];
let offset = 0;
for (const name of readdirSync(recorded).filter(name => name.endsWith('.json'))) {
  const { url, status, wire } = JSON.parse(readFileSync(join(recorded, name), 'utf8'));
  const body = status === 200 ? readFileSync(join(recorded, name.slice(0, -5))) : null;
  files.set(url, body);
  header.push([url, body ? offset : -1, body?.length ?? 0, wire]);
  if (body) {
    bodies.push(body);
    offset += body.length;
  }
}
const json = Buffer.from(JSON.stringify(header)), length = Buffer.alloc(4);
length.writeUInt32LE(json.length);
const bundle = Buffer.concat([length, json, ...bodies]);

// A glyph server that returns just the requested characters, cut from the recorded ranges.
type Field = { tag: number; value: Buffer | number; whole: Buffer };
function* fields(bytes: Buffer): Generator<Field> {
  let at = 0;
  const varint = () => {
    let value = 0, scale = 1, byte;
    do {
      byte = bytes[at++];
      value += (byte & 127) * scale;
      scale *= 128;
    } while (byte & 128);
    return value;
  };
  while (at < bytes.length) {
    const start = at, key = varint(), size = varint();
    if ((key & 7) === 2) at += size;
    yield { tag: key >> 3, value: (key & 7) === 2 ? bytes.subarray(at - size, at) : size, whole: bytes.subarray(start, at) };
  }
}
function message(tag: number, body: Buffer) {
  const head = [tag * 8 + 2];
  let size = body.length;
  for (; size > 127; size = Math.floor(size / 128)) head.push(size & 127 | 128);
  return Buffer.concat([Buffer.from([...head, size]), body]);
}
const ranges = new Map<string, Map<number, Buffer>>();
function glyphRange(font: string, range: number) {
  const url = `https://tiles.openfreemap.org/fonts/${font}/${range * 256}-${range * 256 + 255}.pbf`;
  let glyphs = ranges.get(url);
  if (glyphs) return glyphs;
  ranges.set(url, glyphs = new Map());
  const file = files.get(url);
  if (file === undefined) throw new Error(`Not recorded: ${url}`);
  for (const stack of file ? fields(file) : []) for (const glyph of fields(stack.value as Buffer)) {
    if (glyph.tag !== 3) continue;
    for (const { tag, value } of fields(glyph.value as Buffer)) if (tag === 1) glyphs.set(value as number, glyph.whole);
  }
  return glyphs;
}
function glyphs(requests: { font: string; codepoints: number[] }[]) {
  const pbfs = requests.map(({ font, codepoints }) => message(1, Buffer.concat([
    message(1, Buffer.from(font)), message(2, Buffer.from('subset')),
    ...codepoints.flatMap(cp => glyphRange(font, cp >> 8).get(cp) ?? []),
  ])));
  return JSON.stringify({ wire: gzipSync(Buffer.concat(pbfs)).length, pbfs: pbfs.map(pbf => pbf.toString('base64')) });
}

let cpu = 1, picture: Buffer, finish: (result: Record<string, number>) => void;
const body = async (request: IncomingMessage) => Buffer.concat(await request.toArray());
const server = createServer(async (request, response) => {
  const { pathname } = new URL(request.url!, 'http://localhost');
  const file = output.find((file: { fileName: string }) => `/${file.fileName}` === pathname);
  if (pathname === '/') {
    response.setHeader('content-type', 'text/html');
    response.end(`<!doctype html><html lang="ja"><meta charset="utf-8"><body style="margin:0"><canvas></canvas><script type="module" src="/${entry}"></script>`);
  } else if (file) {
    response.setHeader('content-type', 'text/javascript');
    response.end(file.code ?? file.source);
  } else if (pathname === '/bundle') response.end(bundle);
  else if (pathname === '/ml2drender.wasm') {
    response.setHeader('content-type', 'application/wasm');
    response.end(readFileSync(join(root, 'packages/ml2drender/wasm/ml2drender_wasm.wasm')));
  } else if (pathname === '/ready') {
    await devtools('Emulation.setCPUThrottlingRate', { rate: cpu });
    response.end();
  } else if (pathname === '/glyphs') response.end(glyphs(JSON.parse(String(await body(request)))));
  else if (pathname === '/picture') {
    picture = await body(request);
    response.end();
  } else if (pathname === '/done') {
    const result = JSON.parse(String(await body(request)));
    response.end();
    finish(result);
  } else {
    response.statusCode = 404;
    response.end();
  }
});
await new Promise<void>(done => { server.listen(0, '127.0.0.1', done); });
const origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

const profile = mkdtempSync(join(tmpdir(), 'glyph-loading-'));
const chrome = spawn(process.env.CHROME_PATH ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', [
  '--headless=new', `--user-data-dir=${profile}`, '--no-first-run', '--disable-background-networking', '--remote-debugging-port=0',
  '--window-size=1100,900', '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1', 'about:blank',
], { stdio: ['ignore', 'ignore', 'pipe'] });
process.on('exit', () => { chrome.kill(); });
const port = await new Promise<string>(done => {
  let log = '';
  chrome.stderr.on('data', data => {
    log += data;
    const match = log.match(/ws:\/\/127\.0\.0\.1:(\d+)/);
    if (match) done(match[1]);
  });
});
const targets = await (await fetch(`http://127.0.0.1:${port}/json`)).json() as { type: string; webSocketDebuggerUrl: string }[];
const socket = new WebSocket(targets.find(({ type }) => type === 'page')!.webSocketDebuggerUrl);
await new Promise(done => { socket.onopen = done; });
const replies = new Map<number, () => void>();
let calls = 0;
socket.onmessage = ({ data }) => {
  const { id, method, params } = JSON.parse(String(data));
  replies.get(id)?.();
  if (method === 'Runtime.exceptionThrown') throw new Error(params.exceptionDetails.exception?.description);
};
const devtools = (method: string, params = {}) => new Promise<void>(done => {
  replies.set(++calls, done);
  socket.send(JSON.stringify({ id: calls, method, params }));
});
await devtools('Runtime.enable');

for (const [device, settings] of Object.entries(DEVICES)) {
  if (!new RegExp(opts.filter).test(device)) continue;
  const results = new Map(MODES.map(mode => [mode, [] as Record<string, number>[]]));
  for (let run = 0; run < Number(opts.runs); run++) for (let i = 0; i < MODES.length; i++) {
    const mode = MODES[(run + i) % MODES.length];
    await devtools('Emulation.setCPUThrottlingRate', { rate: 1 });
    cpu = settings.cpu;
    const result = new Promise<Record<string, number>>(done => { finish = done; });
    const query = new URLSearchParams({ mode, ...Object.fromEntries(Object.entries(settings).map(([k, v]) => [k, String(v)])) });
    await devtools('Page.navigate', { url: `${origin}/?${query}` });
    results.get(mode)!.push(await result);
    writeFileSync(join(pictures, `${device}-${mode}.png`), picture!);
  }
  for (const [mode, runs] of results) {
    console.log(device, mode, JSON.stringify(Object.fromEntries(Object.keys(runs[0]).map(key => {
      const sorted = runs.map(run => run[key]).sort((a, b) => a - b).map(v => Math.round(v * 10) / 10);
      return [key, sorted[0] === sorted.at(-1) ? sorted[0] : [sorted[sorted.length >> 1], sorted[0], sorted.at(-1)]];
    }))));
  }
}
const closed = new Promise(done => { chrome.once('exit', done); });
chrome.kill();
await closed;
rmSync(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
process.exit();
