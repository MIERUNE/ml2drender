// Camera updates every 16 ms while the host draws back to back.
// node camera.mjs <checkout> <style.json> <cache dir>
// LATENCY=<ms> delays the first load of each URL. PROGRESSIVE=1 enables progressive frames.
import { createHash } from 'node:crypto';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';

const [repo, stylePath, cacheDir] = process.argv.slice(2);
const { createMapSession } = await import(`${repo}/packages/ml2drender/src/index.ts`);
const wasm = await WebAssembly.compile(readFileSync(`${repo}/packages/ml2drender/wasm/ml2drender_wasm.wasm`));
const style = JSON.parse(readFileSync(stylePath, 'utf8'));
const latency = Number(process.env.LATENCY ?? 0);

let instances = 0;
const instantiate = WebAssembly.instantiate;
WebAssembly.instantiate = (...args) => { instances++; return instantiate(...args); };

const bodies = new Map();
const loads = new Map();
async function loadResource(url) {
  loads.set(url, (loads.get(url) ?? 0) + 1);
  if (!bodies.has(url)) {
    await new Promise(resolve => setTimeout(resolve, latency));
    const file = `${cacheDir}/${createHash('sha1').update(url).digest('hex')}`;
    let data;
    if (existsSync(file)) data = readFileSync(file);
    else {
      const response = await fetch(url).catch(() => undefined);
      if (response?.ok) writeFileSync(file, data = new Uint8Array(await response.arrayBuffer()));
    }
    bodies.set(url, data ? new Uint8Array(data) : null);
  }
  return bodies.get(url);
}

const session = createMapSession({
  wasm, loadResource, cache: { ttlMs: Infinity, tiles: 'lru' }, progressive: process.env.PROGRESSIVE === '1',
});
const view = zoom => ({ center: [139.7, 35.68], zoom, bearing: 0, width: 1024, height: 768 });
let zoom = 10;
await session.submit({ style, view: view(zoom) });
await session.render();
const before = instances;
const outcomes = {};
const gaps = [];
let last = performance.now();
let done = false;
const gesture = (async () => {
  for (let i = 0; i < 120; i++) {
    zoom += 0.02;
    session.submit({ style, view: view(zoom) }).then(({ status }) => { outcomes[status] = (outcomes[status] ?? 0) + 1; });
    await new Promise(resolve => setTimeout(resolve, 16));
  }
  done = true;
})();
while (!done) {
  const frame = await session.render();
  if (frame && session.present(frame, () => {})) {
    gaps.push(performance.now() - last);
    last = performance.now();
  }
  await new Promise(resolve => setTimeout(resolve, 1));
}
await gesture;
gaps.sort((a, b) => a - b);
console.log({
  latency, progressive: process.env.PROGRESSIVE === '1',
  newInstances: instances - before,
  repeatedLoads: [...loads.values()].reduce((sum, n) => sum + n - 1, 0),
  presented: gaps.length, p50GapMs: Math.round(gaps[gaps.length >> 1] ?? 0), maxGapMs: Math.round(gaps.at(-1) ?? 0),
  outcomes,
});
session.dispose();
