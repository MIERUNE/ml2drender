// Node 26. Peak Wasm memory and time of `renderEncoded` with two Wasm builds.
// node picture-bands.mjs <before.wasm> <after.wasm> [rounds]. Needs a network for OpenFreeMap the first time and keeps
// what it loads in target/picture-bands.
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { MapRenderer } from '../../packages/ml2drender/src/index.ts';

const [before, after, rounds = '7'] = process.argv.slice(2);
if (!after) throw new Error('Usage: node picture-bands.mjs <before.wasm> <after.wasm> [rounds]');
const cache = new URL('../../target/picture-bands/', import.meta.url);
mkdirSync(cache, { recursive: true });
const loaded = new Map();
function loadResource(url) {
  if (!loaded.has(url)) loaded.set(url, fetchOnce(url));
  return loaded.get(url);
}
async function fetchOnce(url) {
  const file = new URL(createHash('sha1').update(url).digest('hex'), cache);
  if (existsSync(file)) return readFileSync(file);
  const response = await fetch(url);
  if (response.status === 404) return null;
  if (!response.ok) throw new Error(`${response.status} ${url}`);
  const bytes = Buffer.from(await response.arrayBuffer());
  writeFileSync(file, bytes);
  return bytes;
}
const style = JSON.parse(await loadResource('https://tiles.openfreemap.org/styles/liberty'));
const modules = await Promise.all([before, after].map(path => WebAssembly.compile(readFileSync(path))));
const median = values => values.toSorted((a, b) => a - b)[values.length >> 1];
const mib = renderer => (renderer.backend.wasm.memory.buffer.byteLength / 2 ** 20).toFixed(1);

for (const [size, pixelRatio] of [[512, 1], [1024, 2], [2048, 2]]) {
  for (const format of ['png', { webp: 80 }]) {
    const view = { center: [139.767, 35.681], zoom: 14, width: size, height: size, pixelRatio };
    const renderers = await Promise.all(modules.map(wasm => MapRenderer.init(style, { wasm, loadResource })));
    const times = [[], []], failed = [undefined, undefined];
    for (let i = -1; i < Number(rounds); i++) {
      for (const k of i % 2 ? [0, 1] : [1, 0]) {
        if (failed[k]) continue;
        const start = process.threadCpuUsage();
        try {
          await renderers[k].renderEncoded(view, format);
        } catch (error) {
          failed[k] = error.message;
          continue;
        }
        const { user, system } = process.threadCpuUsage(start);
        if (i >= 0) times[k].push((user + system) / 1000);
      }
    }
    const report = k => failed[k] ? `failed (${failed[k]})` : `${mib(renderers[k])} MiB, ${median(times[k]).toFixed(0)} ms`;
    console.log(`${size}@${pixelRatio}x ${format === 'png' ? 'PNG' : 'WebP'}: ${report(0)} -> ${report(1)}`);
  }
}
