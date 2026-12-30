// Compare two WASM builds on upstream render-test styles, including wasm32 SIMD paths
// not exercised by native render-tests. Every style is also drawn turned, on a globe and in
// projected views, styles with labels also as map tiles, and generated styles are redrawn while the state of their features changes.
// Usage: node scripts/compare-wasm.ts before.wasm after.wasm [--allow-diff] [--filter <regex>] [--fixtures <dir>] [--jobs <n>]
import {readFileSync, readdirSync, realpathSync} from 'node:fs';
import {availableParallelism} from 'node:os';
import {join, relative, resolve, sep} from 'node:path';
import {Worker, isMainThread, parentPort, workerData} from 'node:worker_threads';
import {MapRenderer} from '../packages/ml2drender/src/index.ts';
import type {RenderOptions, View} from '../packages/ml2drender/src/index.ts';
import {redrawCases, redrawStates, redrawViews} from './redraw-cases.ts';
import {renderFixture, worldTile} from './render-fixtures.ts';
import {rgbaDiff} from './rgba-diff.ts';

const kinds = ['standard', 'hillshade', 'raster', 'rotated', 'globe', 'projected', 'tiles', 'redraw'] as const;
type Kind = typeof kinds[number];
type Counts = Record<Kind, number>;
type Setup = {modules: WebAssembly.Module[]; fixtures: string; allowDiff: boolean};
type Camera = {renderView(view: View, options?: RenderOptions): Promise<{data: Uint8Array | Uint8ClampedArray}>};
type Layer = {type?: string; paint?: Record<string, unknown>};
type Changes = Partial<{bearing: number; zoom: number; pixelRatio: number}>;
type Frame = {view: View; options?: RenderOptions};

const noCounts = () => Object.fromEntries(kinds.map((k) => [k, 0])) as Counts;
const noResult = () => ({
  identical: noCounts(), differences: noCounts(), unsupported: {} as Record<string, number>,
  failures: 0, changedPixels: 0, worst: 0, worstRgba: 0, log: [] as string[],
});
type Result = ReturnType<typeof noResult>;

if (isMainThread) await main();
else await work(workerData);

async function main() {
  const usage = 'Usage: node scripts/compare-wasm.ts before.wasm after.wasm [--allow-diff] [--filter <regex>] [--fixtures <dir>] [--jobs <n>]';
  const args = process.argv.slice(2);
  let allowDiff = false;
  let filter: RegExp | undefined;
  let fixtures = resolve(import.meta.dirname, '../fixtures/render');
  // Each job keeps two renderers and their tiles.
  let jobs = Math.max(1, Math.min(6, availableParallelism() >> 1));
  const files: string[] = [];
  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    if (arg === '--allow-diff' || arg === '--measure-relaxed') {
      allowDiff = true;
    } else if (arg === '--filter' || arg === '--fixtures' || arg === '--jobs') {
      const value = args[++i];
      if (!value) throw new Error(`${arg} requires a value`);
      if (arg === '--filter') filter = new RegExp(value);
      else if (arg === '--fixtures') fixtures = resolve(value);
      else jobs = Number(value);
    } else {
      files.push(arg);
    }
  }
  if (files.length !== 2 || !Number.isSafeInteger(jobs) || jobs < 1) throw new Error(usage);
  const [before, after] = files.map((f) => readFileSync(f));
  if (before.equals(after)) console.warn('Both files are the same build.');
  const modules = await Promise.all([before, after].map((bytes) => WebAssembly.compile(bytes)));
  const tests = join(fixtures, 'tests');
  const ids = readdirSync(tests, {recursive: true, withFileTypes: true})
    .filter((e) => e.name === 'style.json')
    .map((e) => relative(tests, e.parentPath).replaceAll(sep, '/'))
    .concat(redrawCases.map((c) => c.id))
    .filter((id) => !filter || filter.test(id));

  const total = noResult();
  let next = 0;
  await Promise.all(Array.from({length: Math.min(jobs, ids.length)}, () => new Promise<void>((done, fail) => {
    const worker = new Worker(new URL(import.meta.url), {workerData: {modules, fixtures, allowDiff} satisfies Setup});
    const send = () => {
      if (next < ids.length) worker.postMessage(ids[next++]);
      else void worker.terminate().then(() => done());
    };
    worker.on('error', fail);
    worker.on('message', (result: Result | null) => {
      if (result) add(total, result);
      send();
    });
  })));
  const {identical, differences, unsupported, failures, changedPixels, worst, worstRgba} = total;
  console.log({identical, failures});
  if (Object.keys(unsupported).length) console.log({unsupported});
  if (changedPixels) console.log({differences, changedPixels, worstPremultiplied: worst, worstRgba});
  if (failures || !kinds.some((k) => identical[k] + differences[k])) process.exitCode = 1;
}

function add(total: Result, result: Result) {
  for (const line of result.log) console.log(line);
  for (const kind of kinds) {
    total.identical[kind] += result.identical[kind];
    total.differences[kind] += result.differences[kind];
  }
  for (const [message, n] of Object.entries(result.unsupported)) {
    total.unsupported[message] = (total.unsupported[message] ?? 0) + n;
  }
  total.failures += result.failures;
  total.changedPixels += result.changedPixels;
  total.worst = Math.max(total.worst, result.worst);
  total.worstRgba = Math.max(total.worstRgba, result.worstRgba);
}

async function work(setup: Setup) {
  serveFixtures(setup.fixtures);
  parentPort!.on('message', async (id: string) => parentPort!.postMessage(await compare(setup, id)));
  parentPort!.postMessage(null);
}

// Both renderers receive the same local resources. Missing fixture assets are 404s.
// Views added to a real-world fixture can need tiles that it does not have. They draw without them.
let allowMissingTiles = false;
function serveFixtures(fixtures: string) {
  const assets = realpathSync(join(fixtures, 'assets'));
  const remote = realpathSync(join(fixtures, 'remote'));
  globalThis.fetch = async (input: RequestInfo | URL) => {
    const url = input instanceof Request ? input.url : String(input);
    try {
      const tile = worldTile(fixtures, url);
      if (tile) return tile;
    } catch (e) {
      if (!allowMissingTiles || (e as NodeJS.ErrnoException).code !== 'ENOENT') throw e;
      return new Response(null, {status: 404});
    }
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
}

// Whole-world, regional and globe-like views, whose polygons and lines are cut and divided differently.
const presets: {label: string; projjson: object}[] =
  JSON.parse(readFileSync(new URL('../examples/browser/src/projjson-presets.json', import.meta.url), 'utf8'));
const projections: [label: string, Changes][] = [
  ['Equal Earth Greenwich (EPSG:8857)', {}],
  ['LAEA Europe (EPSG:3035)', {bearing: 25, pixelRatio: 2}],
  ['ETRS89 LCC Europe (EPSG:3034)', {bearing: -40}],
  ['Orthographic, Europe and Africa', {}],
];
const tileMatrixSet = {origin: [-2e7, 2e7] as [number, number], extentAtZoom0: 2 * Math.PI * 6378137};
function projected(renderers: MapRenderer[], label: string): Camera[] {
  const {projjson} = presets.find((p) => p.label === label)!;
  return renderers.map((r) => r.projected({projjson, tileMatrixSet}));
}

// This compares output, not memory use. Some of the added views need more than the default limit
// after others. Builds from before `memoryLimit` own their memory and reject the option.
const memoryLimit = (wasm: WebAssembly.Module) =>
  WebAssembly.Module.imports(wasm).some((i) => i.kind === 'memory') ? 512 << 20 : undefined;

// A trap is a bug even when both builds have it. The renderer then rejects later frames with the trap as the cause.
const trapped = (r: PromiseSettledResult<unknown>) =>
  r.status === 'rejected' && [r.reason, r.reason?.cause].some((e) => e instanceof WebAssembly.RuntimeError);

async function compare({modules, fixtures, allowDiff}: Setup, id: string): Promise<Result> {
  const result = noResult();
  const withRenderers = async (style: object, use: (renderers: MapRenderer[]) => Promise<void>) => {
    const renderers = await Promise.all(modules.map((wasm) => MapRenderer.init(structuredClone(style) as never, {wasm, memoryLimit: memoryLimit(wasm)})));
    try {
      await use(renderers);
    } finally {
      for (const r of renderers) r.dispose();
    }
  };
  // Compare frames drawn one after another. Only views added to a fixture may be unsupported, and
  // then by both builds.
  const run = async (kind: Kind, name: string, cameras: Camera[], frames: Frame[], optional = false) => {
    allowMissingTiles = optional;
    for (const [step, {view, options}] of frames.entries()) {
      const [a, b] = await Promise.allSettled(cameras.map((c) => c.renderView(view, options)));
      if (a.status === 'rejected' || b.status === 'rejected') {
        const [x, y] = [a, b].map((r) => r.status === 'rejected' ? String(r.reason?.message ?? r.reason) : 'drawn');
        if (optional && x === y && !trapped(a) && !trapped(b)) {
          result.unsupported[x] = (result.unsupported[x] ?? 0) + 1;
        } else {
          result.failures++;
          result.log.push(`${id} (${name}, frame ${step + 1}): before: ${x}, after: ${y}`);
        }
        return;
      }
      const {changed, maxRgba, maxPremul} = rgbaDiff(a.value.data, b.value.data);
      if (!changed) {
        result.identical[kind]++;
        continue;
      }
      result.differences[kind]++;
      result.changedPixels += changed;
      result.worstRgba = Math.max(result.worstRgba, maxRgba);
      result.worst = Math.max(result.worst, maxPremul);
      result.log.push(`diff ${id} (${name}, frame ${step + 1}): ${changed} px, maxPremul=${maxPremul}, maxRgba=${maxRgba}`);
      if (!allowDiff || maxPremul > 2) {
        result.failures++;
        return;
      }
    }
  };
  try {
    const redraw = redrawCases.find((c) => c.id === id);
    if (redraw) await compareRedraws(redraw.style, withRenderers, run);
    else await compareFixture(renderFixture(fixtures, join(fixtures, 'tests', id, 'style.json')), withRenderers, run);
  } catch (e) {
    result.failures++;
    result.log.push(`${id}: ${(e as Error).message}`);
  }
  return result;
}

type WithRenderers = (style: object, use: (renderers: MapRenderer[]) => Promise<void>) => Promise<void>;
// The four tiles around a view's center. Labels are placed differently in a tile than in a view.
type Tile = Parameters<MapRenderer['renderTile']>[0];
const tileSizes: Partial<Tile>[] = [{tileSize: 256}, {tileSize: 512, pixelRatio: 2, margin: 30}];
function tilesAround([lng, lat]: [number, number], zoom: number, options: Partial<Tile>): Tile[] {
  const z = Math.max(1, Math.round(zoom + Math.log2(512 / options.tileSize!)));
  const n = 2 ** z;
  const phi = lat * Math.PI / 180;
  const corner = (v: number) => Math.min(n - 1, Math.max(1, Math.round(v * n)));
  const x = corner(lng / 360 + 0.5);
  const y = corner(0.5 - Math.asinh(Math.tan(phi)) / (2 * Math.PI));
  return [[0, 0], [1, 0], [0, 1], [1, 1]].map(([dx, dy]) => ({z, x: x - dx, y: y - dy, ...options}));
}

type Run = (kind: Kind, name: string, cameras: Camera[], frames: Frame[], optional?: boolean) => Promise<void>;

async function compareFixture(fixture: ReturnType<typeof renderFixture>, withRenderers: WithRenderers, run: Run) {
  if (!fixture) return;
  const {style, frames} = fixture;
  const {view, options} = frames.at(-1)!;
  const last = (changes: Changes): Frame[] => [{view: {...view, ...changes} as View, options}];
  await withRenderers(style, async (renderers) => {
    await run('standard', 'original', renderers, frames);
    await run('rotated', 'rotated', renderers, last({bearing: 33, zoom: view.zoom! + 0.37}), true);
    const {center, zoom, width, height} = view as {center: [number, number]; zoom: number; width: number; height: number};
    for (const [label, changes] of projections) {
      const flat = {center, zoom, width, height, ...changes} as View;
      await run('projected', label, projected(renderers, label), [{view: flat, options}], true);
    }
    if (!style.layers.some((l: Layer) => l.type === 'symbol')) return;
    const tiles = renderers.map((r): Camera => ({renderView: (tile, o) => r.renderTile(tile as unknown as Tile, o)}));
    for (const size of tileSizes) {
      const around = tilesAround(center, zoom, size).map((tile) => ({view: tile as unknown as View, options}));
      await run('tiles', `tiles of ${size.tileSize} px`, tiles, around, true);
    }
  });
  await withRenderers({...style, projection: {type: 'globe'}}, async (renderers) => {
    await run('globe', 'globe', renderers, last({zoom: view.zoom! + 0.37}), true);
    await run('globe', 'globe, rotated', renderers, last({bearing: -71, zoom: Math.max(0, view.zoom! - 0.45), pixelRatio: 2}), true);
  });
  for (const kind of ['hillshade', 'raster'] as const) {
    if (!style.layers.some((l: Layer) => l.type === kind)) continue;
    const change = (name: string, changes: Changes, paint?: Record<string, unknown>) => {
      const candidate = structuredClone(style);
      for (const layer of candidate.layers as Layer[]) {
        if (paint && layer.type === kind) layer.paint = {...layer.paint, ...paint};
      }
      const changed = frames.map((f) => ({view: {...f.view, ...changes} as View, options: f.options}));
      return withRenderers(candidate, (renderers) => run(kind, name, renderers, changed));
    };
    await change('rotated', {bearing: 17, pixelRatio: 2});
    if (kind === 'hillshade') {
      await change('nearest', {}, {resampling: 'nearest'});
      for (const e of [0, 0.25, 0.8, 1]) await change(`exaggeration ${e}`, {}, {'hillshade-exaggeration': e});
      await change('zoom', {zoom: view.zoom! + 2.3});
      await change('accent', {bearing: 200}, {'hillshade-accent-color': 'rgba(200,30,30,0.7)', 'hillshade-illumination-anchor': 'map'});
    } else {
      await change('minify', {zoom: view.zoom! - 0.7});
      await change('magnify', {zoom: view.zoom! + 1.3});
      await change('nearest', {}, {'raster-resampling': 'nearest'});
      await change('hue', {}, {'raster-opacity': 0.6, 'raster-hue-rotate': 40, 'raster-saturation': 0.5, 'raster-contrast': -0.4});
      await change('brightness', {}, {'raster-saturation': -0.5, 'raster-contrast': 0.4, 'raster-brightness-min': 0.2, 'raster-brightness-max': 0.8});
    }
  }
}

async function compareRedraws(style: object, withRenderers: WithRenderers, run: Run) {
  const drawAll = async (name: string, cameras: Camera[], optional = false) => {
    for (const view of redrawViews) {
      const frames = redrawStates.map((featureState) => ({view: view as unknown as View, options: {featureState}}));
      await run('redraw', `${name}, zoom ${view.zoom}`, cameras, frames, optional);
    }
  };
  await withRenderers(style, async (renderers) => {
    await drawAll('flat', renderers);
    for (const [label] of projections) await drawAll(label, projected(renderers, label), true);
  });
  await withRenderers({...style, projection: {type: 'globe'}}, (renderers) => drawAll('globe', renderers));
}
