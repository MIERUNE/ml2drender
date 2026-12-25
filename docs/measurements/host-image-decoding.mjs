// Compare imageDecoder 'host' and 'wasm' in headless Chrome. See host-image-decoding.md.
// Usage: node docs/measurements/host-image-decoding.mjs <directory of <kind>_<0-7> images> [chrome]
import { createServer } from 'node:http';
import { mkdtempSync, readFileSync } from 'node:fs';
import { spawn } from 'node:child_process';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const [images, chrome = '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'] = process.argv.slice(2);
const pkg = join(import.meta.dirname, '../../packages/ml2drender');
const page = `<script>new Worker('/worker.js', { type: 'module' }).onmessage = e =>
  fetch('/result', { method: 'POST', body: JSON.stringify(e.data) })</script>`;

async function worker() {
  const { MapRenderer } = await import('/dist/index.js');
  const wasm = await WebAssembly.compileStreaming(fetch('/renderer.wasm'));
  const median = a => a.sort((x, y) => x - y)[a.length >> 1];
  const rows = [];
  for (const [kind, size] of [['lossy256q75', 256], ['lossy512q75', 512], ['alpha512', 512], ['lossless512', 512], ['alphall512', 512], ['jpeg512', 512]]) {
    const files = await Promise.all(Array.from({ length: 8 }, async (_, i) =>
      new Uint8Array(await (await fetch(`/i/${kind}_${i}`)).arrayBuffer())));
    const style = {
      version: 8, sources: { s: { type: 'raster', tiles: ['l://{x}/{y}'], tileSize: size, minzoom: 1, maxzoom: 1 } },
      layers: [{ id: 'r', type: 'raster', source: 's', paint: { 'raster-fade-duration': 0 } }],
    };
    const view = { center: [0, 0], zoom: size / 256 - 1, width: size * 2, height: size * 2 };
    let set = 0;
    const loadResource = async url => {
      const [x, y] = url.slice(4).split('/').map(Number);
      return files[set * 4 + x + 2 * y];
    };
    const maps = await Promise.all(['wasm', 'host'].map(imageDecoder =>
      MapRenderer.init(style, { wasm, imageDecoder, loadResource, cache: { ttlMs: 0, reuseStyle: true } })));
    let differs = 0, max = 0, total = 0;
    for (set of [0, 1]) {
      const [a, b] = [(await maps[0].renderView(view)).data, (await maps[1].renderView(view)).data];
      if (!a.some(x => x)) throw new Error('blank frame');
      for (let i = 0; i < a.length; i += 4, total++) {
        const d = Math.max(...[0, 1, 2, 3].map(c => Math.abs(a[i + c] - b[i + c])));
        if (d) differs++;
        max = Math.max(max, d);
      }
    }
    const times = [[], []];
    for (let round = 0; round < 36; round++) {
      set = round % 2;
      for (const i of round % 4 < 2 ? [0, 1] : [1, 0]) {
        const start = performance.now();
        await maps[i].renderView(view);
        if (round >= 8) times[i].push(performance.now() - start);
      }
    }
    rows.push({ kind, wasm: +median(times[0]).toFixed(2), host: +median(times[1]).toFixed(2), 'differing %': +(100 * differs / total).toFixed(2), max });
    maps.forEach(map => map.dispose());
  }
  return rows;
}

const types = { js: 'text/javascript', wasm: 'application/wasm' };
let browser;
const server = createServer(async (req, res) => {
  if (req.method === 'POST') {
    const { rows, error } = JSON.parse(Buffer.concat(await Array.fromAsync(req)));
    if (error) console.error(error); else console.table(rows);
    process.exitCode = error ? 1 : 0;
    res.end();
    browser.kill();
    server.close();
    server.closeAllConnections();
    return;
  }
  const path = req.url;
  try {
    const body = path === '/' ? page
      : path === '/worker.js' ? `(${worker})().then(rows => postMessage({ rows }), e => postMessage({ error: String(e.stack) }))`
      : readFileSync(path === '/renderer.wasm' ? join(pkg, 'wasm/ml2drender_wasm.wasm')
        : path.startsWith('/i/') ? join(images, path.slice(3)) : join(pkg, path));
    res.writeHead(200, {
      'content-type': path === '/' ? 'text/html' : types[path.split('.').pop()] ?? 'application/octet-stream',
      'cross-origin-opener-policy': 'same-origin', 'cross-origin-embedder-policy': 'require-corp',
    }).end(body);
  } catch {
    res.writeHead(404).end();
  }
});
server.listen(0, '127.0.0.1', () => {
  browser = spawn(chrome, ['--headless=new', '--no-first-run', `--user-data-dir=${mkdtempSync(join(tmpdir(), 'chrome-'))}`,
    `http://127.0.0.1:${server.address().port}/`], { stdio: 'ignore' });
});
