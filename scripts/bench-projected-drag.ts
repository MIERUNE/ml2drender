// Local MapLibre demo tiles, see docs/measurements/projected-views.md.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { MapRenderer } from '../packages/ml2drender/src/index.ts';

const [, , baseline, candidate, tiles, mode = 'drag', projection = 'both'] = process.argv;
assert(baseline && candidate && tiles && ['pan', 'drag', 'limb', 'lines'].includes(mode));
const fixedCenter = mode === 'pan' || mode === 'lines';
assert(['both', '54032', 'Orthographic'].includes(projection) || (fixedCenter && projection === 'web'));
const limb: [number, number][] = [
  [0, 0], [180, 0], [-179.999, -20], [179.999, 20], [0, 84], [0, -84],
  [90, 45], [-90, -45], [135, 0], [0.0001, 0.0001], [-120, 33],
];
const wasm = [baseline, candidate].map(file => new WebAssembly.Module(readFileSync(file)));
const style = JSON.parse(readFileSync('examples/browser/src/style.json', 'utf8'));
style.layers = style.layers.filter((layer: { type: string; source?: string }) =>
  layer.source !== 'crimea' && (mode === 'lines' ? layer.type === 'line' : layer.type !== 'symbol'));
style.sources = { maplibre: { type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.pbf'], maxzoom: 6 } };
delete style.sprite;
delete style.glyphs;
const loadResource = async (url: string) => {
  const match = /^local:\/\/tiles\/(\d+-\d+-\d+\.pbf)$/.exec(url);
  assert(match);
  return new Uint8Array(readFileSync(resolve(tiles, match[1])));
};
type Crs = { conversion: { parameters: { name: string; value: number }[] } };
const presets: { label: string; projjson: Crs }[] = JSON.parse(readFileSync('examples/browser/src/projjson-presets.json', 'utf8'));
const orthographic = {
  type: 'ProjectedCRS',
  base_crs: { datum: { ellipsoid: { name: 'Sphere', radius: 6378137 } } },
  conversion: { method: { name: 'Orthographic' }, parameters: [
    { name: 'Latitude of natural origin', value: 25, unit: 'degree' },
    { name: 'Longitude of natural origin', value: 135, unit: 'degree' },
  ] },
};
const median = (xs: number[]) => xs.toSorted((a, b) => a - b)[xs.length >> 1];
const memory = (r: MapRenderer) => (r as unknown as { backend: { wasm: { memory: WebAssembly.Memory } } })
  .backend.wasm.memory.buffer.byteLength / 2 ** 20;

for (const which of projection === 'both' ? ['54032', 'Orthographic'] : [projection]) {
  const [lon, lat, zoom] = which === '54032' ? [135, 30, 0.67] : [135, 25, 2.29];
  const preset = which === '54032' ? presets.find(p => p.label.includes(which))!.projjson : orthographic;
  const hosts = await Promise.all(wasm.map(module =>
    MapRenderer.init(style, { wasm: module, loadResource, cache: { tiles: 'lru', ttlMs: Infinity } })));
  const times: number[][] = [[], []];
  try {
    const camera = (host: MapRenderer, lng: number, latitude: number) => {
      if (which === 'web') return host;
      const projjson = structuredClone(preset);
      for (const p of projjson.conversion.parameters) {
        if (p.name === 'Latitude of natural origin') p.value = latitude;
        if (p.name === 'Longitude of natural origin') p.value = lng;
      }
      return host.projected({ projjson, tileMatrixSet: { origin: [-2e7, 2e7], extentAtZoom0: 2 * Math.PI * 6378137 } });
    };
    const fixed = hosts.map(host => camera(host, lon, lat));
    let pixels = 0, max = 0, over16 = 0;
    const [warmups, pairs] = mode === 'lines' ? [6, 25] : [2, 9];
    for (let j = -warmups; j < pairs; j++) {
      const step = fixedCenter ? Math.max(0, j) % 2 : j + warmups;
      const center: [number, number] = mode === 'limb' ? limb[step] : [lon + step * 0.7, lat + step * 0.12];
      const draw = async (k: number) => {
        const start = performance.now();
        const cam = fixedCenter ? fixed[k] : camera(hosts[k], ...center);
        const bearing = mode === 'limb' ? step * 17 : 0;
        const result = await cam.renderView({ center, zoom, bearing, width: 1400, height: 800 });
        if (j >= 0) times[k].push(performance.now() - start);
        return result.data;
      };
      const a = await draw(j & 1), b = await draw(1 - (j & 1));
      assert.equal(a.length, 1400 * 800 * 4);
      assert.equal(a.length, b.length);
      for (let i = 0; i < a.length; i += 4) {
        const d = Math.max(Math.abs(a[i] - b[i]), Math.abs(a[i + 1] - b[i + 1]),
          Math.abs(a[i + 2] - b[i + 2]), Math.abs(a[i + 3] - b[i + 3]));
        if (d) pixels++;
        if (d > 16) over16++;
        max = Math.max(max, d);
      }
    }
    const changes = times[0].map((x, i) => (times[1][i] / x - 1) * 100);
    console.log(which, mode, ...times.map(t => median(t).toFixed(1)), median(changes).toFixed(2) + '%',
      { pixels, max, over16 }, ...hosts.map(memory));
  } finally {
    for (const host of hosts) host.dispose();
  }
}
