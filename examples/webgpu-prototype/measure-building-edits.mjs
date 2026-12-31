// Measure editing and frame preparation in Wasm, excluding GPU submission.
// Pass the paths to two builds to alternate them on the same scene.
import { readFile } from 'node:fs/promises';
import { Core, loadCore } from './src/core.ts';
import { toLngLat, view } from './src/scene.ts';

const paths = process.argv.slice(2);
if (!paths.length) paths.push(new URL('public/ml2drender_wasm.wasm', import.meta.url));
const builds = await Promise.all(paths.map(async path =>
  loadCore('data:application/wasm;base64,' + await readFile(path, 'base64'))));

function district(side) {
  const step = 512 / side, width = step * 0.62;
  const features = Array.from({ length: side * side }, (_, id) => {
    const x = (id % side) * step, y = Math.floor(id / side) * step;
    const ring = [[0, 0], [width, 0], [width, width], [0, width], [0, 0]].map(([a, b]) =>
      toLngLat(256 + (x + a - 256) / 32, 256 + (y + b - 256) / 32));
    return { type: 'Feature', id, properties: { height: 15 + id % 35, profile: 'flat' },
      geometry: { type: 'Polygon', coordinates: [ring] } };
  });
  const style = {
    version: 8,
    light: { 'shadow-intensity': 0.6 },
    sources: { city: { type: 'geojson', data: { type: 'FeatureCollection', features } } },
    layers: [{
      id: 'blocks', source: 'city', type: 'fill-extrusion',
      layout: { 'fill-extrusion-roof-shape': ['get', 'profile'] },
      paint: {
        'fill-extrusion-height': ['get', 'height'],
        'fill-extrusion-ambient-occlusion-ground-intensity': 0.5,
        'fill-extrusion-ambient-occlusion-ground-radius': 10,
      },
    }],
  };
  return { style, tower: features[8] };
}

for (const side of [32, 64, 100]) {
  const { style, tower } = district(side);
  const camera = { ...view(), zoom: 16.6, pitch: 42, pixelRatio: 2 };
  const runs = builds.map(module => ({ core: new Core(module, style, camera), times: [] }));
  const batch = 50;
  for (let round = 0; round < 24; round++) {
    for (const { core, times } of round % 2 ? runs.toReversed() : runs) {
      const start = performance.now();
      for (let i = 0; i < batch; i++) {
        tower.properties.height = 70 + (round * batch + i) % 31;
        core.edit([{ type: 'update-geojson', id: 'city', upsert: [tower], remove: [] }]);
        core.gpuFrame().hits.free();
      }
      if (round >= 4) times.push((performance.now() - start) * 1000 / batch);
    }
  }
  const medians = runs.map(({ core, times }) => {
    core.free();
    times.sort((a, b) => a - b);
    const middle = times.length / 2;
    return ((times[middle - 1] + times[middle]) / 2).toFixed(1);
  });
  console.log(side * side, 'buildings, µs/edit in argument order', ...medians);
}
