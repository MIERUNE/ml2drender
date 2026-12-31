// Measure editing and frame preparation in Wasm, excluding GPU submission.
// Pass checkout directories to pair each Wasm with its own frame reader.
// Raw Wasm paths use this checkout's reader and must share its format.
import { readFile, stat } from 'node:fs/promises';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { toLngLat, view } from './src/scene.ts';

const frames = process.argv.includes('--frames');
const cpu = process.argv.includes('--cpu');
const paths = process.argv.slice(2).filter(arg => arg !== '--frames' && arg !== '--cpu');
if (cpu) console.log('Using CPU time on the Node main thread');
function now() {
  if (!cpu) return performance.now();
  const { user, system } = process.threadCpuUsage();
  return (user + system) / 1000;
}

function median(times) {
  times.sort((a, b) => a - b);
  const middle = Math.floor(times.length / 2);
  return times.length % 2 ? times[middle] : (times[middle - 1] + times[middle]) / 2;
}

if (!paths.length) paths.push(import.meta.dirname);
const builds = await Promise.all(paths.map(async path => {
  const directory = (await stat(path)).isDirectory();
  const root = directory ? path : import.meta.dirname;
  const { Core, loadCore } = await import(pathToFileURL(resolve(root, 'src/core.ts')).href);
  const wasm = directory ? resolve(root, 'public/ml2drender_wasm.wasm') : path;
  const url = URL.createObjectURL(new Blob([await readFile(wasm)], { type: 'application/wasm' }));
  return { Core, load: () => loadCore(url), dispose: () => URL.revokeObjectURL(url) };
}));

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

// Start from a fresh linear memory per run. Measure the first frame
// separately from style loading, and keep the frame alive across an edit.
async function firstFrames(style, camera, tower) {
  const results = builds.map(() => []);
  for (let round = 0; round < 8; round++) {
    let reference;
    const order = [...builds.keys()];
    if (round % 2) order.reverse();
    for (const i of order) {
      const { Core, load } = builds[i];
      const w = await load();
      const core = new Core(w, style, camera);
      const start = now();
      const frame = core.gpuFrame();
      const ms = now() - start;
      const memory = w.memory.buffer.byteLength;
      const edited = { ...tower, properties: { ...tower.properties, height: 90 } };
      core.edit([{ type: 'update-geojson', id: 'city', upsert: [edited], remove: [] }]);
      const next = core.gpuFrame();
      if (round === 0) {
        reference ??= [frame.bytes, next.bytes];
        if (Buffer.compare(reference[0], frame.bytes) || Buffer.compare(reference[1], next.bytes)) {
          throw new Error(`Build ${paths[i]} produced different first or edited frame bytes`);
        }
      }
      if (round >= 2) results[i].push({ ms, memory, bytes: frame.bytes.length, edit: next.bytes.length });
      next.hits.free();
      frame.hits.free();
      core.free();
    }
  }
  return results.map(rows => {
    if (rows.some(r => r.memory !== rows[0].memory || r.bytes !== rows[0].bytes || r.edit !== rows[0].edit)) {
      throw new Error('Frame or memory size changed across runs');
    }
    return { ...rows[0], ms: +median(rows.map(row => row.ms)).toFixed(2) };
  });
}

const modules = frames ? [] : await Promise.all(builds.map(build => build.load()));
for (const side of [32, 64, 100]) {
  const { style, tower } = district(side);
  const camera = { ...view(), zoom: 16.6, pitch: 42, pixelRatio: 2 };
  if (frames) {
    console.log(side * side, 'buildings, first frame in argument order', await firstFrames(style, camera, tower));
    continue;
  }
  const runs = builds.map(({ Core }, i) => ({ core: new Core(modules[i], style, camera), times: [] }));
  const batch = 50;
  for (let round = 0; round < 24; round++) {
    for (const { core, times } of round % 2 ? runs.toReversed() : runs) {
      const start = now();
      for (let i = 0; i < batch; i++) {
        tower.properties.height = 70 + (round * batch + i) % 31;
        core.edit([{ type: 'update-geojson', id: 'city', upsert: [tower], remove: [] }]);
        core.gpuFrame().hits.free();
      }
      if (round >= 4) times.push((now() - start) * 1000 / batch);
    }
  }
  const medians = runs.map(({ core, times }) => {
    core.free();
    return median(times).toFixed(1);
  });
  console.log(side * side, 'buildings, µs/edit in argument order', ...medians);
}
for (const build of builds) build.dispose();
