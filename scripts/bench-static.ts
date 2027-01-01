// Offline CPU time from MapRenderer.init through toPng. See docs/measurements/static-request.md.
import assert from 'node:assert/strict';
import {readFileSync, writeFileSync} from 'node:fs';
import {Session} from 'node:inspector/promises';
import {parseArgs} from 'node:util';
import {createCache, MapRenderer, type StyleSpecification, type Tile, type View} from '../packages/ml2drender/src/index.ts';
import {median, pairedChanges} from './bench-report.ts';

const {values} = parseArgs({options: {
  wasm: {type: 'string', default: 'packages/ml2drender/wasm/ml2drender_wasm.wasm'},
  samples: {type: 'string', default: '60'},
  scene: {type: 'string'}, mode: {type: 'string'},
  json: {type: 'string'}, profile: {type: 'string'},
}});
const count = Number(values.samples);
assert(Number.isSafeInteger(count) && count > 0, 'Expected a positive sample count');
const wasm = await WebAssembly.compile(readFileSync(values.wasm));
const assets = 'fixtures/render/assets/';
const bright: StyleSpecification = JSON.parse(readFileSync(assets + 'styles/bright-v9.json', 'utf8'));
bright.sources.maplibre = {type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.mvt'], maxzoom: 14};
const files = new Map<string, Uint8Array<ArrayBuffer>>();
let measuring = false;
async function loadResource(url: string) {
  assert(url.startsWith('local://'), url);
  if (!files.has(url)) {
    assert(!measuring, 'Unexpected read during timed run: ' + url);
    const file = decodeURIComponent(url.slice(8))
      .replace(/^glyphs\/Open Sans (Regular|Italic),Arial Unicode MS Regular\//, 'glyphs/Open Sans Semibold,Arial Unicode MS Bold/');
    files.set(url, readFileSync(assets + file));
  }
  return files.get(url)!;
}

// Center on the intersection of four z14 tiles. Double the resolution at a fixed extent.
const center: [number, number] = [8803 / 16384 * 360 - 180, Math.atan(Math.sinh(Math.PI * (1 - 2 * 5375 / 16384))) * 180 / Math.PI];
const view = {center, zoom: 14, width: 512, height: 512};
const buildings = bright.layers.filter(l => l.id === 'building');
assert(buildings.length, 'Expected a building layer in the Bright fixture');
const scenes: {name: string; camera: View | Tile; style: StyleSpecification}[] = [
  {name: 'map', camera: view, style: bright},
  {name: 'large', camera: {...view, zoom: 15, width: 1024, height: 1024}, style: bright},
  {name: 'xyz', camera: {z: 14, x: 8802, y: 5374, tileSize: 512}, style: bright},
  {name: 'buildings', camera: view, style: {...bright, layers: buildings}},
];
const modes = ['fresh', 'style', 'shared'].filter(m => !values.mode || m === values.mode);
const selected = scenes.filter(s => !values.scene || s.name === values.scene);
assert(modes.length && selected.length, 'Unknown mode or scene');
if (values.profile) {
  assert(!values.json, 'Run timings and sampling separately');
  assert(modes.length === 1 && selected.length === 1, 'Use --scene and --mode for a CPU profile');
  assert(WebAssembly.Module.customSections(wasm, 'name').length, 'Build with CARGO_PROFILE_WASM_STRIP=none');
}

function cpu() {
  const {user, system} = process.threadCpuUsage();
  return (user + system) / 1000;
}
const rows: {scene: string; mode: string; init: number; render: number; png: number; total: number; bytes: number}[] = [];
for (const {name, camera, style} of selected) {
  const shared = modes.includes('shared') ? createCache() : undefined;
  let reference: {rgba: Buffer; png: Buffer} | undefined;
  async function sample(mode: string) {
    const cache = {ttlMs: 0, reuseStyle: mode !== 'fresh', shared: mode === 'shared' ? shared : undefined};
    const start = cpu();
    const renderer = await MapRenderer.init(style, {
      wasm, cache, loadResource, imageDecoder: 'wasm', onResourceError: e => { throw Error(JSON.stringify(e)); },
    });
    try {
      const ready = cpu();
      const image = await ('z' in camera ? renderer.renderTile(camera) : renderer.renderView(camera));
      const drawn = cpu();
      const png = await image.toPng();
      const end = cpu();
      reference ??= {rgba: Buffer.from(image.data), png: Buffer.from(png)};
      if (!values.profile || !measuring) {
        const rgba = new Uint8Array(image.data.buffer, image.data.byteOffset, image.data.byteLength);
        assert(reference.rgba.equals(rgba) && reference.png.equals(png), name + ' ' + mode);
      }
      if (measuring && !values.profile) {
        rows.push({scene: name, mode, init: ready - start, render: drawn - ready, png: end - drawn, total: end - start, bytes: png.length});
      }
    } finally {
      renderer.dispose();
    }
  }
  const profiler = values.profile ? new Session() : undefined;
  const warmups = 12;
  for (let i = -warmups; i < count; i++) {
    if (i === 0) {
      if (profiler) {
        profiler.connect();
        await profiler.post('Profiler.enable');
        await profiler.post('Profiler.setSamplingInterval', {interval: 150});
        await profiler.post('Profiler.start');
      }
      measuring = true;
    }
    // Rotate the first mode and reverse direction every other round.
    for (let j = 0; j < modes.length; j++) {
      await sample(modes[(i + warmups + modes.length + (i % 2 ? -j : j)) % modes.length]);
    }
  }
  measuring = false;
  if (profiler) {
    const {profile} = await profiler.post('Profiler.stop');
    profiler.disconnect();
    writeFileSync(values.profile!, JSON.stringify(profile), {flag: 'wx'});
  }
  shared?.dispose();
}
if (values.json) writeFileSync(values.json, JSON.stringify(rows), {flag: 'wx'});
if (!values.profile) {
  console.log('scene,mode,init_ms,render_ms,png_ms,total_ms,paired_change_pct,bytes');
  for (const {name} of selected) {
    const group = (mode: string) => rows.filter(r => r.scene === name && r.mode === mode);
    const base = group('fresh').map(r => r.total);
    for (const mode of modes) {
      const samples = group(mode);
      const times = (['init', 'render', 'png', 'total'] as const).map(k => median(samples.map(r => r[k])).toFixed(3));
      const change = base.length && mode !== 'fresh' ? (100 * median(pairedChanges(base, samples.map(r => r.total)))).toFixed(2) : '';
      console.log([name, mode, ...times, change, samples[0].bytes].join(','));
    }
  }
}
