// Compares first draws of OpenFreeMap Liberty between two Wasm modules, in CPU time per 512 × 512 image.
// node docs/measurements/standard-buildings.mjs <before.wasm> <after.wasm> [rounds]
import { readFileSync } from 'node:fs';
import { MapRenderer } from '../../packages/ml2drender/src/index.ts';

const [, , before, after, rounds = '9'] = process.argv;
const modules = await Promise.all([before, after].map(path => WebAssembly.compile(readFileSync(path))));

// Every resource is downloaded once, before the timed draws.
const resources = new Map();
const load = (url) => {
  if (!resources.has(url)) {
    resources.set(url, fetch(url).then(async (r) => {
      if (r.status === 404) return null;
      if (!r.ok) throw new Error(`${r.status} ${url}`);
      return new Uint8Array(await r.arrayBuffer());
    }));
  }
  return resources.get(url);
};

const memories = [];
const instantiate = WebAssembly.instantiate;
WebAssembly.instantiate = async (...args) => {
  const result = await instantiate(...args);
  const { memory } = (result.instance ?? result).exports;
  if (memory) memories.push(memory);
  return result;
};

const liberty = JSON.parse(new TextDecoder().decode(await load('https://tiles.openfreemap.org/styles/liberty')));
const withoutBuildings = { ...liberty, layers: liberty.layers.filter(layer => layer.type !== 'fill-extrusion') };
const cities = { Tokyo: [139.767, 35.681], Berlin: [13.4, 52.52] };
const median = values => values.toSorted((a, b) => a - b)[values.length >> 1];

for (const [name, style, city, zoom, pixelRatio] of [
  ['without the building layer', withoutBuildings, 'Tokyo', 14.3, 2],
  ['without the building layer', withoutBuildings, 'Berlin', 15.6, 2],
  ['Liberty', liberty, 'Tokyo', 14.3, 2],
  ['Liberty', liberty, 'Tokyo', 14.3, 1],
  ['Liberty', liberty, 'Tokyo', 15.6, 2],
  ['Liberty', liberty, 'Berlin', 15.6, 2],
]) {
  const [lng, lat] = cities[city];
  const step = 360 / 2 ** zoom;
  const views = [-1, 0, 1].flatMap(y => [-1, 0, 1].map(x => ({
    center: [lng + x * step, lat + y * step * Math.cos(lat * Math.PI / 180)],
    zoom, width: 512, height: 512, pixelRatio,
  })));
  const times = [[], []];
  const changes = [];
  const memory = [0, 0];
  const pictures = [];
  // The first two rounds download and warm up.
  for (let round = -2; round < Number(rounds); round++) {
    for (const i of round % 2 ? [1, 0] : [0, 1]) {
      memories.length = 0;
      const renderer = await MapRenderer.init(style, { wasm: modules[i], loadResource: load });
      const start = process.threadCpuUsage();
      const images = [];
      for (const view of views) images.push(Buffer.from((await renderer.renderView(view)).data));
      const { user, system } = process.threadCpuUsage(start);
      memory[i] = Math.max(memory[i], ...memories.map(m => m.buffer.byteLength / 2 ** 20));
      if (round === -1) pictures[i] = Buffer.concat(images);
      if (round >= 0) times[i].push((user + system) / 1000 / views.length);
    }
    if (round >= 0) changes.push(times[1].at(-1) / times[0].at(-1) - 1);
  }
  const ms = times.map(t => median(t).toFixed(1)).join(' → ');
  const mib = memory.map(m => m.toFixed(1)).join(' → ');
  const same = pictures[0].equals(pictures[1]) ? 'same pixels' : 'different pixels';
  console.log(`${name}, ${city} z${zoom} @${pixelRatio}x: ${ms} ms (${(100 * median(changes)).toFixed(1)}%), ${mib} MiB, ${same}`);
}
