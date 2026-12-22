// Compare full projected source tiles, including the order of features and dictionaries.
import { readFileSync } from 'node:fs';
import { MapRenderer } from '../../packages/ml2drender/src/index.ts';
import { median } from '../../scripts/bench-report.ts';

const paths = process.argv.slice(2);
if (paths.length !== 2) throw new Error('Expected baseline.wasm candidate.wasm');
const modules = paths.map(path => new WebAssembly.Module(readFileSync(path)));
const radius = 6378137;
const projjson = {
  type: 'ProjectedCRS',
  base_crs: { datum: { ellipsoid: { semi_major_axis: radius, inverse_flattening: 298.257223563 } } },
  conversion: { method: { name: 'Popular Visualisation Pseudo Mercator' }, parameters: [] },
};
const tiles = new Map();
for (const x of [8802, 8803]) for (const y of [5374, 5375]) {
  const file = `14-${x}-${y}.mvt`;
  tiles.set('local://' + file, readFileSync(new URL('../../fixtures/render/assets/tiles/' + file, import.meta.url)));
}
const geojson = (count, geometry) => ({
  type: 'geojson', data: { type: 'FeatureCollection', features: Array.from({ length: count }, (_, id) => ({
    type: 'Feature', id, properties: { kind: 'road', rank: id % 10, open: id % 2 === 0 },
    geometry: geometry((id % 100 - 50) * 1.5, (Math.floor(id / 100) - 50) * 1.2),
  })) },
});
const points = geojson(10000, (x, y) => ({ type: 'Point', coordinates: [x, y] }));
const lines = geojson(1500, (x, y) => ({
  type: 'LineString', coordinates: Array.from({ length: 24 }, (_, j) => [x + j / 8, y + j / 16]),
}));
const berlin = { type: 'vector', tiles: ['local://{z}-{x}-{y}.mvt'], maxzoom: 14 };

for (const [name, source] of Object.entries({ points, lines, berlin })) {
  const style = { version: 8, sources: { data: source }, layers: [] };
  // Shift the Berlin output by half a tile to include pieces of all four source tiles.
  const half = Math.PI * radius;
  const edge = source === berlin ? half + half / 2 ** 14 : half;
  const tileMatrixSet = { origin: [-edge, edge], extentAtZoom0: 2 * half };
  const tile = source === berlin ? { z: 14, x: 8803, y: 5375 } : { z: 0, x: 0, y: 0 };
  const seen = modules.map(() => new Set());
  const renderers = await Promise.all(modules.map((wasm, index) => {
    const loadResource = async url => {
      if (tiles.has(url)) seen[index].add(url);
      return tiles.get(url) ?? null;
    };
    return MapRenderer.init(style, { wasm, loadResource, cache: { ttlMs: Infinity } });
  }));
  const grids = renderers.map(renderer => renderer.projected({ projjson, tileMatrixSet }));
  const times = [];
  let bytes;
  for (let round = 0; round < 36; round++) {
    const outputs = [], ms = [];
    for (const index of (round % 2 ? [1, 0] : [0, 1])) {
      const start = process.threadCpuUsage();
      const output = await grids[index].getTile({ source: 'data', ...tile });
      const { user, system } = process.threadCpuUsage(start);
      ms[index] = (user + system) / 1000;
      outputs[index] = Buffer.from(output);
    }
    bytes = outputs[0].length;
    if (!bytes || !outputs[0].equals(outputs[1])) throw new Error('Empty or different MVT for ' + name);
    if (round >= 5) times.push(ms);
  }
  for (const renderer of renderers) renderer.dispose();
  if (source === berlin && seen.some(files => files.size !== tiles.size)) throw new Error('Missing Berlin inputs');
  console.log(name, {
    bytes, medianMs: [0, 1].map(index => median(times.map(pair => pair[index]))),
    pairedChangePercent: median(times.map(([a, b]) => 100 * (b / a - 1))),
    faster: times.filter(([a, b]) => b < a).length,
  });
}
