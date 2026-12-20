// Compare two WASM builds on upstream render-test styles, including wasm32 SIMD paths
// not exercised by native render-tests.
// Usage: node scripts/compare-wasm.ts before.wasm after.wasm [--allow-diff] [--filter <regex>] [--fixtures <dir>]
import {readFileSync, readdirSync, realpathSync} from 'node:fs';
import {join, relative, resolve, sep} from 'node:path';
import {MapRenderer} from '../packages/ml2drender/src/index.ts';
import {rgbaDiff} from './rgba-diff.ts';

const args = process.argv.slice(2);
let allowDiff = false;
let filter: RegExp | undefined;
const root = resolve(import.meta.dirname, '..');
let fixtures = join(root, 'fixtures/render');
const files: string[] = [];
for (let i = 0; i < args.length; i++) {
  const arg = args[i];
  if (arg === '--allow-diff' || arg === '--measure-relaxed') {
    allowDiff = true;
  } else if (arg === '--filter' || arg === '--fixtures') {
    const value = args[++i];
    if (!value) throw new Error(`${arg} requires a value`);
    if (arg === '--filter') filter = new RegExp(value);
    else fixtures = resolve(value);
  } else {
    files.push(arg);
  }
}
if (files.length !== 2) {
  throw new Error('Usage: node scripts/compare-wasm.ts before.wasm after.wasm [--allow-diff] [--filter <regex>] [--fixtures <dir>]');
}
const tests = join(fixtures, 'tests');
const assets = realpathSync(join(fixtures, 'assets'));
const remote = realpathSync(join(fixtures, 'remote'));
const noopOperations = new Set(['wait', 'idle', 'sleep', 'redraw']);
const modules = await Promise.all(files.map((f) => WebAssembly.compile(readFileSync(f))));

// Both renderers receive the same local resources. Missing fixture assets are 404s.
globalThis.fetch = async (input: RequestInfo | URL) => {
  const url = input instanceof Request ? input.url : String(input);
  for (const [prefix, directory] of [['local://', assets], ['http://localhost:2900/', assets], ['https://', remote]]) {
    if (!url.startsWith(prefix)) continue;
    try {
      const path = realpathSync(resolve(directory, decodeURIComponent(url.slice(prefix.length).split(/[?#]/)[0])));
      if (path.startsWith(directory + sep)) return new Response(readFileSync(path));
    } catch (e) {
      if ((e as NodeJS.ErrnoException).code !== 'ENOENT') throw e;
    }
  }
  return new Response(null, {status: 404});
};

type Layer = {type?: string; paint?: Record<string, unknown>};
type Variant = [string, Partial<{bearing: number; zoom: number; pixelRatio: number}>, Record<string, unknown>?];
const counts = {standard: 0, hillshade: 0, raster: 0};
const differences = {standard: 0, hillshade: 0, raster: 0};
let changedPixels = 0, worst = 0, worstRgba = 0;
let failures = 0;
const styles = readdirSync(tests, {recursive: true, withFileTypes: true}).filter((e) => e.name === 'style.json');
for (const file of styles) {
  const path = join(file.parentPath, file.name);
  const id = relative(tests, file.parentPath).replaceAll(sep, '/');
  if (filter && !filter.test(id)) continue;
  const style = JSON.parse(readFileSync(path, 'utf8'));
  const options = style.metadata?.test ?? {};
  if (style.pitch || options.operations?.some(([op]: [string]) => !noopOperations.has(op))) continue;
  const view = {
    center: style.center ?? [0, 0], zoom: style.zoom ?? 0, bearing: style.bearing ?? 0,
    width: options.width ?? 512, height: options.height ?? 512, pixelRatio: options.pixelRatio ?? 1,
  };
  const run = async (kind: keyof typeof counts, [name, changes, paint]: Variant) => {
    const candidate = structuredClone(style);
    if (paint) {
      for (const layer of candidate.layers as Layer[]) {
        if (layer.type === kind) layer.paint = {...layer.paint, ...paint};
      }
    }
    const render = async (wasm: WebAssembly.Module) => {
      const renderer = await MapRenderer.init(structuredClone(candidate), {wasm});
      const image = await renderer.renderView({...view, ...changes});
      return Buffer.from(image.data);
    };
    try {
      const a = await render(modules[0]);
      const b = await render(modules[1]);
      const {changed, maxRgba, maxPremul} = rgbaDiff(a, b);
      if (!changed) {
        counts[kind]++;
        return;
      }
      differences[kind]++;
      changedPixels += changed;
      worstRgba = Math.max(worstRgba, maxRgba);
      worst = Math.max(worst, maxPremul);
      if (!allowDiff) {
        throw new Error(`RGBA mismatch (${changed} px, maxPremul=${maxPremul}, maxRgba=${maxRgba})`);
      }
      console.log(`diff ${id} (${name}): ${changed} px, maxPremul=${maxPremul}, maxRgba=${maxRgba}`);
      if (maxPremul > 2) throw new Error(`premultiplied channel difference ${maxPremul}`);
    } catch (e) {
      failures++;
      console.error(id, name, (e as Error).message);
    }
  };
  await run('standard', ['original', {}]);
  for (const kind of ['hillshade', 'raster'] as const) {
    if (!style.layers.some((l: Layer) => l.type === kind)) continue;
    await run(kind, ['rotated', {bearing: 17, pixelRatio: 2}]);
    if (kind === 'hillshade') {
      await run(kind, ['nearest', {}, {resampling: 'nearest'}]);
      for (const e of [0, 0.25, 0.8, 1]) await run(kind, [`exaggeration ${e}`, {}, {'hillshade-exaggeration': e}]);
      await run(kind, ['zoom', {zoom: view.zoom + 2.3}]);
      await run(kind, ['accent', {bearing: 200}, {'hillshade-accent-color': 'rgba(200,30,30,0.7)', 'hillshade-illumination-anchor': 'map'}]);
    } else {
      await run(kind, ['minify', {zoom: view.zoom - 0.7}]);
      await run(kind, ['magnify', {zoom: view.zoom + 1.3}]);
      await run(kind, ['nearest', {}, {'raster-resampling': 'nearest'}]);
      await run(kind, ['hue', {}, {'raster-opacity': 0.6, 'raster-hue-rotate': 40, 'raster-saturation': 0.5, 'raster-contrast': -0.4}]);
      await run(kind, ['brightness', {}, {'raster-saturation': -0.5, 'raster-contrast': 0.4, 'raster-brightness-min': 0.2, 'raster-brightness-max': 0.8}]);
    }
  }
}
console.log({identical: counts, failures});
if (changedPixels) console.log({differences, changedPixels, worstPremultiplied: worst, worstRgba});
if (failures || !(counts.standard + differences.standard)) process.exitCode = 1;
