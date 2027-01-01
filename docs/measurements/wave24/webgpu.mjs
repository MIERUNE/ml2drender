// Run from the later checkout with the earlier checkout and an offline recording.
import { readFileSync, readdirSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const [base, recorded] = process.argv.slice(2);
if (!base || !recorded) throw new Error('Expected <base checkout> <recording>');
const demo = 'examples/webgpu-prototype';
const dependency = path => import(pathToFileURL(resolve(demo, 'node_modules', path)));
const { chromium } = await dependency('playwright-core/index.mjs');
const { createServer } = await dependency('vite/dist/node/index.js');

function bundle() {
  const header = [], bodies = [];
  let offset = 0;
  for (const file of readdirSync(recorded).filter(file => /^[a-f0-9]{24}\.json$/.test(file))) {
    const { url, status } = JSON.parse(readFileSync(join(recorded, file), 'utf8'));
    if (new URL(url).origin !== 'https://tiles.openfreemap.org') continue;
    const body = status === 200 ? readFileSync(join(recorded, file.slice(0, -5))) : null;
    header.push([url, body ? offset : -1, body?.length ?? 0]);
    if (body) bodies.push(body);
    offset += body?.length ?? 0;
  }
  const json = Buffer.from(JSON.stringify(header)), size = Buffer.alloc(4);
  size.writeUInt32LE(json.length);
  return Buffer.concat([size, json, ...bodies]);
}

async function setup() {
  const { Core, loadCore } = await import('/src/core.ts');
  const { Executor } = await import('/src/executor.ts');
  const data = await (await fetch('/bundle')).arrayBuffer();
  const size = new DataView(data).getUint32(0, true);
  const header = JSON.parse(new TextDecoder().decode(new Uint8Array(data, 4, size)));
  const files = new Map(header.map(([url, start, length]) =>
    [url, start < 0 ? null : { bytes: new Uint8Array(data, 4 + size + start, length) }]));
  const style = JSON.parse(new TextDecoder().decode(files.get('https://tiles.openfreemap.org/styles/liberty').bytes));
  style.layers = style.layers.filter(layer => layer.type !== 'fill-extrusion');
  const missing = new Set();
  function answer(url) {
    if (!files.has(url) && new URL(url).pathname.startsWith('/fonts/')) {
      missing.add(url);
      return null;
    }
    if (!files.has(url)) throw new Error('Missing recording for ' + url);
    return files.get(url);
  }
  window.run = async ([lng, lat, check]) => {
    missing.clear();
    const wasm = await loadCore('/ml2drender_wasm.wasm');
    const view = { center: [lng + 600 * 360 / (512 * 2 ** 14), lat], zoom: 15.5, width: 390, height: 844, pixelRatio: 2 };
    const core = new Core(wasm, style, view, true);
    const gpu = await Executor.create(document.createElement('canvas'));
    const rows = [], checks = [], skipped = new Set();
    try {
      for (let i = 0; i <= 60; i++) {
        view.zoom = 15.5 - i / 24;
        const start = performance.now();
        core.setView(view);
        core.provide(answer);
        const supplied = performance.now();
        const frame = core.gpuFrame();
        const built = performance.now();
        gpu.prepare(frame);
        gpu.present();
        const submitted = performance.now();
        if (check && i % 30 === 0) {
          const pixels = await gpu.pixels();
          const hits = [];
          for (let y = 22; y < 844; y += 40) {
            for (let x = 15; x < 390; x += 40) hits.push(gpu.hits(x, y));
          }
          checks.push({ zoom: view.zoom, pixels: pixels.toBase64(), hits });
        }
        await gpu.idle();
        const end = performance.now();
        for (const entry of gpu.skipped) skipped.add(entry.layer);
        if (i) rows.push({ supply: supplied - start, build: built - supplied, submit: submitted - built,
          wait: end - submitted, total: end - start, bytes: gpu.uploaded });
      }
      return { rows, checks, missing: [...missing], skipped: [...skipped], memory: wasm.memory.buffer.byteLength };
    } finally {
      gpu.destroy();
      core.free();
    }
  };
}

function compare(a, b) {
  const left = Buffer.from(a.pixels, 'base64'), right = Buffer.from(b.pixels, 'base64');
  if (left.length !== 780 * 1688 * 4 || right.length !== left.length) throw new Error('Unexpected canvas size');
  let changed = 0, overOne = 0, max = 0;
  for (let i = 0; i < left.length; i += 4) {
    let d = 0;
    for (let j = i; j < i + 4; j++) d = Math.max(d, Math.abs(left[j] - right[j]));
    if (d) changed++;
    if (d > 1) overOne++;
    max = Math.max(max, d);
  }
  return { zoom: a.zoom, changed, overOne, max, points: a.hits.length,
    nonempty: a.hits.filter(list => list.length).length,
    different: a.hits.filter((list, i) => JSON.stringify(list) !== JSON.stringify(b.hits[i])).length };
}

const body = bundle();
const browser = await chromium.launch({ channel: 'chrome', ignoreDefaultArgs: ['--disable-gpu', '--enable-unsafe-swiftshader'],
  args: ['--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1'] });
const servers = [], pages = [], errors = [];
try {
  for (const dir of [base, '.']) {
    const server = await createServer({ root: resolve(dir, demo), configFile: false, logLevel: 'error',
      server: { host: '127.0.0.1', port: 0, hmr: false, fs: { allow: [resolve(dir, demo), resolve(dir, 'packages/ml2drender/src')] } } });
    servers.push(server);
    await server.listen();
    const origin = new URL(server.resolvedUrls.local[0]).origin;
    const page = await browser.newPage();
    pages.push(page);
    page.on('pageerror', error => errors.push(error.message));
    page.on('console', msg => { if (msg.type() === 'error') errors.push(msg.text()); });
    await page.route('**/*', route => {
      const url = new URL(route.request().url());
      if (url.origin !== origin) return route.abort();
      if (url.pathname === '/wave24') return route.fulfill({ contentType: 'text/html', body: '<link rel="icon" href="data:,">' });
      if (url.pathname === '/bundle') return route.fulfill({ body });
      return route.continue();
    });
    await page.goto(origin + '/wave24');
    await page.evaluate(setup);
  }
  for (const [city, center] of Object.entries({ tokyo: [139.7671, 35.6812], berlin: [13.3888, 52.517] })) {
    const runs = [[], []], checks = [];
    for (let round = 0; round <= 3; round++) {
      for (const index of round % 2 ? [1, 0] : [0, 1]) {
        const page = pages[index];
        await page.bringToFront();
        const { rows, memory, missing, skipped, checks: samples } = await page.evaluate(args => window.run(args), [...center, round === 0]);
        if (errors.length) throw new Error(errors.join('\n'));
        if (round === 0) checks.push(samples);
        else {
          const quantile = (key, q) => rows.map(row => row[key]).sort((a, b) => a - b)[Math.ceil(rows.length * q) - 1];
          const result = { memory, missing, skipped, bytes: rows.reduce((sum, row) => sum + row.bytes, 0) };
          for (const key of ['supply', 'build', 'submit', 'wait', 'total']) {
            result[key] = [quantile(key, 0.5), quantile(key, 0.95)];
          }
          runs[index].push(result);
        }
      }
    }
    console.log(JSON.stringify({ city, before: runs[0], after: runs[1],
      checks: checks[0].map((a, i) => compare(a, checks[1][i])) }));
  }
} finally {
  await browser.close();
  await Promise.all(servers.map(server => server.close()));
}
