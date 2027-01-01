// Compare rendering performance of checkouts on upstream fixtures (`pnpm fixtures`), offline.
// Each variant is a checkout driven through its own JS API (packages/ml2drender/src/index.ts), so API
// changes between them are fine. Checkouts from before the TypeScript port render with their WASM. Renders
// alternate between variants. The report compares the last variant with each earlier one, nearest first
// (CI uses base=… pr=.). Exits 1 if the last variant
// is slower than the one before it by > threshold.
//
// Usage: pnpm bench <name>=<checkout>[:<wasm>[:<extrusion wasm>]] ... [--samples 15] [--threshold 0.1] [--png <dir>]
//   TypeScript checkouts need `pnpm install`. For WASM checkouts, <wasm> (relative to the current directory)
//   defaults to <checkout>/target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm (`pnpm build:wasm` there).
//   That build draws no buildings. Their cases need a second module of every variant, built with
//   `--features cpu-extrusion`, and are skipped without it: base=../base::base-extrusion.wasm head=.::head-extrusion.wasm
// Example, working tree vs main: git worktree add ../main main && (cd ../main && pnpm install) && pnpm bench main=../main head=.
// Fresh resources per draw and a warm shared instance: --zero-ttl
// Long runs, including initialization once per series: pnpm bench main=../main head=. --tiles 1024 --samples 3
// Repeat selected cases and report paired differences: pnpm bench main=../main head=. --filter 'raster|hillshade' --paired
// Compare pixel values on every tile of the first series: --tiles 1024 --paired --pixels
// Exercise larger outputs, margins and reverse traversal: --tile-grids --paired --pixels --samples 1 --report-only
// Additional check on a busy machine: --thread-cpu measures CPU time on Node's main thread.
// --retry-samples N replaces an above-threshold result with N fresh rounds (up to 6 for XYZ).
// Offline OpenFreeMap snapshot (styles/*.json and cache/<URL with / replaced by %2F>): --omt <dir>
// Optional styles/americana.json (adapted to the snapshot): --omt <dir> --tiles 1 --filter americana --paired --pixels
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {existsSync, mkdirSync, mkdtempSync, readFileSync, statSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
import {change, legend, median, memoryChange, memoryRegressed, pairedChanges, repeatsFor, workload} from './bench-report.ts';
import {shift, tokyoNames, tokyoView} from './bench-labels.ts';
import {renderFixture, worldTile} from './render-fixtures.ts';
import {rgbaDiff} from './rgba-diff.ts';

const root = resolve(import.meta.dirname, '..');
const fixtures = join(root, 'fixtures/render');
const assets = join(fixtures, 'assets');
// Local comparisons can opt out of the regression gate.
const args = process.argv.slice(2);
const reportOnly = args.includes('--report-only');
if (reportOnly) args.splice(args.indexOf('--report-only'), 1);
const threadCpu = args.includes('--thread-cpu');
if (threadCpu) args.splice(args.indexOf('--thread-cpu'), 1);
const now = threadCpu ? () => {
  const {user, system} = process.threadCpuUsage();
  return (user + system) / 1000;
} : () => performance.now();
// Measure a warm isolate creating fresh renderers and fetching resources per request.
const zeroTtl = args.includes('--zero-ttl');
if (zeroTtl) args.splice(args.indexOf('--zero-ttl'), 1);
const paired = args.includes('--paired');
if (paired) args.splice(args.indexOf('--paired'), 1);
const pixels = args.includes('--pixels');
if (pixels) args.splice(args.indexOf('--pixels'), 1);
const option = (name: string, fallback: string) => {
  const i = args.indexOf(`--${name}`);
  if (i === args.length - 1 && i >= 0) throw new Error(`--${name} requires a value`);
  return i < 0 ? fallback : args.splice(i, 2)[1];
};
const filter = new RegExp(option('filter', ''));
const tileCount = Number(option('tiles', '0'));
if (!Number.isSafeInteger(tileCount) || tileCount < 0) throw new Error('--tiles must be a nonnegative integer');
const tileGrids = args.includes('--tile-grids');
if (tileGrids) args.splice(args.indexOf('--tile-grids'), 1);
const seriesOnly = tileCount > 0 || tileGrids;
if (pixels && !(paired && seriesOnly)) throw new Error('--pixels requires --paired and either --tiles N or --tile-grids');
const warmups = seriesOnly ? 0 : 2;
const samples = Number(option('samples', seriesOnly ? '3' : '15'));
if (!Number.isSafeInteger(samples) || samples <= 0) throw new Error('--samples must be a positive integer');
const retrySamples = Number(option('retry-samples', paired && !seriesOnly ? String(samples) : '0'));
if (!Number.isSafeInteger(retrySamples) || retrySamples < 0) throw new Error('--retry-samples must be a nonnegative integer');
// Repeat shorter samples up to about this time, also in a retry: CPU clocks can tick in whole milliseconds.
const SAMPLE_MS = 20;
const RETRY_SAMPLE_MS = 50;
const threshold = Number(option('threshold', '0.1'));
const memoryThreshold = Number(option('memory-threshold', '0.1'));
const pngDir = option('png', '');
const omt = option('omt', '');
const tokyoMvt = option('tokyo-mvt', '');
if (tileGrids && (tileCount || omt || tokyoMvt)) throw new Error('--tile-grids uses fixed fixture grids and cannot be combined with --tiles, --omt or --tokyo-mvt');
if (tokyoMvt && (omt || tileCount)) throw new Error('--tokyo-mvt requires view benchmarks without --omt');
const variants = args.map((arg) => {
  const [name, spec] = arg.split('=');
  const [dir, wasm, extrusion] = spec.split(':');
  const ts = existsSync(join(dir, 'packages/ml2drender/src/core/renderer.ts'));
  return {name, dir: resolve(dir), wasm: ts ? undefined : resolve(wasm || join(dir, 'target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm')),
    extrusion: !ts && extrusion ? resolve(extrusion) : undefined};
});
if (variants.length < 2) throw new Error('usage: node scripts/bench.ts base=<checkout>[:<wasm>[:<extrusion wasm>]] head=<checkout>[:<wasm>[:<extrusion wasm>]] [--samples N] [--retry-samples N] [--tiles N | --tile-grids] [--threshold R] [--memory-threshold R] [--png dir] [--filter regex] [--paired] [--pixels] [--thread-cpu] [--zero-ttl] [--omt dir | --tokyo-mvt file]');

interface View {center: [number, number]; zoom: number; bearing?: number; width: number; height: number; pixelRatio?: number; margin?: number}
interface Tile {z: number; x: number; y: number; tileSize: number; pixelRatio?: number; margin?: number}
// Base checkouts may predate RenderedImage.toPng() (synchronous before 0.8) and renderView().
interface Image {data: Uint8ClampedArray; toPng?(): Uint8Array | Promise<Uint8Array>}
interface Renderer {
  renderView?(view: View): Promise<Image>;
  renderTile?(tile: Tile): Promise<Image>;
  render?(view: View): Promise<Image>;
  renderPng?(view: View): Promise<Uint8Array>;
  projected?(crs: object): {renderView(view: View): Promise<Image>};
}
// With `crs`, a projected view (`MapRenderer.projected(crs).renderView`) of the same camera.
const draw = (r: Renderer, view: View, crs?: object) => crs ? r.projected!(crs).renderView(view) : r.renderView ? r.renderView(view) : r.render!(view);
interface Api {createCache?(): {dispose(): void}; MapRenderer: {init(style: object, options: object): Promise<Renderer>; prototype: Renderer}}

// Synthetic styles. Fixture resources are local://<path under assets>.
const tile = (z: number, x: number, y: number): [number, number] =>
  [x / 2 ** z * 360 - 180, Math.atan(Math.sinh(Math.PI * (1 - 2 * y / 2 ** z))) * 180 / Math.PI];
// The corner shared by the dense Berlin streets tiles 14/8802..8803/5374..5375.
const berlin = tile(14, 8803, 5375);
const streets = (file: string) => {
  const style = JSON.parse(readFileSync(join(assets, 'styles', file), 'utf8'));
  style.sources.maplibre = {type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.mvt'], maxzoom: 14};
  return style;
};
// Keep the paint-only variants too: ref layers inherit their type from the referenced layer.
const brightLayers = (type: 'fill' | 'line') => {
  const style = streets('bright-v9.json');
  const layers: {id: string; type?: string; ref?: string}[] = style.layers;
  const ids = new Set(layers.filter((l) => l.type === type).map((l) => l.id));
  style.layers = layers.filter((l) => ids.has(l.ref ?? l.id));
  return style;
};
const geojson = (features: object[]) => ({type: 'geojson', data: {type: 'FeatureCollection', features}});
// Hide the western two Berlin tiles under an opaque polygon. The eastern
// two still need the original fill buckets and their outlines.
const halfCovered = brightLayers('fill');
halfCovered.sources.cover = geojson([{type: 'Feature', properties: {}, geometry: {
  type: 'Polygon', coordinates: [[tile(14, 8801, 5373), tile(14, 8803, 5373), tile(14, 8803, 5377),
    tile(14, 8801, 5377), tile(14, 8801, 5373)]],
}}]);
halfCovered.layers.push({id: 'cover', type: 'fill', source: 'cover', paint: {'fill-color': '#557799'}});
const point = (i: number, columns: number, step: number): [number, number] =>
  [berlin[0] - 0.02 + (i % columns) * step, berlin[1] - 0.012 + Math.floor(i / columns) * step * 0.6];
// Vary how many filters read the same attribute. Each of the 1,500 lines still belongs to one layer.
const lines = (count: number) => ({
  version: 8,
  sources: {data: geojson(Array.from({length: 1500}, (_, i) => ({type: 'Feature', properties: {kind: i % count}, geometry: {type: 'LineString', coordinates: Array.from({length: 24}, (_, j) => {
    const [x, y] = point(i, 50, 0.0008);
    return [x + j * 0.00002, y + j * 0.00004];
  })}})))},
  layers: Array.from({length: count}, (_, i) => ({id: `line-${i}`, type: 'line', source: 'data', filter: ['==', ['get', 'kind'], i], paint: {'line-width': 1 + i % 3, 'line-color': '#557799'}})),
});
// The buildings of the streets tiles, which have no heights: derive them from the ids.
const buildings = (light: object, paint: object) => ({
  version: 8, light,
  sources: {maplibre: {type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.mvt'], maxzoom: 14}},
  layers: [
    {id: 'background', type: 'background', paint: {'background-color': '#f8f4f0'}},
    {id: 'buildings', type: 'fill-extrusion', source: 'maplibre', 'source-layer': 'building', paint: {
      'fill-extrusion-color': '#dcd9d5', 'fill-extrusion-height': ['+', 4, ['%', ['get', 'osm_id'], 30]], ...paint,
    }},
  ],
});
const pointLabels = (names: number) => ({
  version: 8, glyphs: 'local://glyphs/{fontstack}/{range}.pbf',
  sources: {data: geojson(Array.from({length: 10000}, (_, i) => ({
    type: 'Feature', properties: {name: `Label ${i % names}`},
    geometry: {type: 'Point', coordinates: point(i, 100, 0.0004)},
  })))},
  layers: [{id: 'labels', type: 'symbol', source: 'data', layout: {
    'text-field': ['get', 'name'], 'text-font': ['Noto Sans Regular'], 'text-size': 10,
  }}],
});
// One comb-shaped polygon in the NW tile. At z1 each pixel corresponds
// to a z10 tile. Most rows cross 244 edges, all in the same ring.
const comb = [tile(10, 4, 4), tile(10, 492, 4), tile(10, 492, 508)];
for (let x = 490; x >= 10; x -= 4) {
  comb.push(tile(10, x, 508), tile(10, x, 8), tile(10, x - 2, 8), tile(10, x - 2, 508));
}
comb.push(tile(10, 4, 508), tile(10, 4, 4));
const styles: Record<string, object> = {
  bright: streets('bright-v9.json'),
  fill: brightLayers('fill'),
  halfCovered,
  line: brightLayers('line'),
  basic: streets('basic-v9.json'),
  // Real road geometries, synthetic style. Shared short-circuit checks, then
  // disjoint length ranges and feature-dependent line paint. No equality index.
  lengths: {
    version: 8,
    sources: {roads: {type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.mvt'], maxzoom: 14}},
    layers: Array.from({length: 12}, (_, i) => {
      const length = ['number', ['get', 'len']];
      return {
        id: `length-${i}`, type: 'line', source: 'roads', 'source-layer': 'road_label',
        filter: ['all', ['has', 'len'], ['>=', length, 10], ['>=', length, 50 * i], ['<', length, i === 11 ? 1e9 : 50 * (i + 1)]],
        paint: {
          'line-opacity': ['step', length, 0.45, 150, 0.65, 500, 0.95],
          'line-width': ['interpolate', ['linear'], length, 0, 0.5, 500, 3.5],
          'line-color': i % 2 ? '#335577' : '#aa6622',
        },
      };
    }),
  },
  dem: {version: 8, sources: {dem: {type: 'raster-dem', tiles: ['local://tiles/{z}-{x}-{y}.terrain.png'], tileSize: 256, maxzoom: 12}}, layers: [
    {id: 'relief', type: 'color-relief', source: 'dem', paint: {'color-relief-color': ['interpolate', ['linear'], ['elevation'], 0, '#004400', 500, '#88aa44', 1500, '#ccaa66', 3000, '#ffffff']}},
    {id: 'shade', type: 'hillshade', source: 'dem'},
  ]},
  satellite: {version: 8, sources: {satellite: {type: 'raster', tiles: ['local://tiles/{z}-{x}-{y}.satellite.png'], tileSize: 256, maxzoom: 12}}, layers: [{id: 'satellite', type: 'raster', source: 'satellite'}]},
  comb: {
    version: 8,
    sources: {data: {...geojson([{type: 'Feature', properties: {}, geometry: {type: 'Polygon', coordinates: [comb]}}]), tolerance: 0}},
    layers: [{id: 'comb', type: 'fill', source: 'data', paint: {'fill-antialias': false, 'fill-color': '#557799'}}],
  },
  // Keep the turns and force tessellation even at DPR 1.
  wideLines: {
    version: 8,
    sources: {data: {...geojson(Array.from({length: 600}, (_, i) => {
      const [x, y] = point(i, 32, 0.0012);
      const coordinates = Array.from({length: 24}, (_, j) => [x + j * 0.00004, y + 0.00007 * Math.sin(1.7 * j)]);
      return {type: 'Feature', properties: {}, geometry: {type: 'LineString', coordinates}};
    })), tolerance: 0}},
    layers: [{id: 'wide', type: 'line', source: 'data', paint: {'line-width': 10, 'line-color': '#335577'}}],
  },
  // Concave hexagons exercise ring intersection checks instead of the convex shortcut.
  smallRings: {
    version: 8,
    sources: {data: {...geojson(Array.from({length: 3000}, (_, i) => {
      const [x, y] = point(i, 64, 0.00062);
      const ring = Array.from({length: 6}, (_, j) => {
        const a = j * Math.PI / 3, r = j % 2 ? 0.00009 : 0.00026;
        return [x + Math.cos(a) * r, y + Math.sin(a) * r * 0.6];
      });
      ring.push(ring[0]);
      return {type: 'Feature', properties: {}, geometry: {type: 'Polygon', coordinates: [ring]}};
    })), tolerance: 0}},
    layers: [{id: 'rings', type: 'fill', source: 'data', paint: {'fill-color': '#335577', 'fill-antialias': false}}],
  },
  lines: lines(8),
  lines32: lines(32),
  // Several anchors per path. Keep every vertex so the cost of retaining a road
  // per anchor is visible even when the label is short.
  lineLabels: {
    version: 8, glyphs: 'local://glyphs/{fontstack}/{range}.pbf',
    sources: {data: {...geojson(Array.from({length: 16}, (_, j) => ({
      type: 'Feature', properties: {name: `Road ${j}`},
      geometry: {type: 'LineString', coordinates: Array.from({length: 1024}, (_, i) =>
        [-172 + 344 * i / 1023, -67 + 9 * j + 0.3 * Math.sin(12 * i / 1023)])},
    }))), tolerance: 0}},
    layers: [{id: 'roads', type: 'symbol', source: 'data', layout: {
      'text-field': ['get', 'name'], 'text-font': ['Noto Sans Regular'], 'text-size': 10,
      'symbol-placement': 'line', 'symbol-spacing': 48,
    }}],
  },
  labels: pointLabels(97),
  uniqueLabels: pointLabels(10000),
  japanese: {
    version: 8, glyphs: 'local://glyphs/{fontstack}/{range}.pbf',
    sources: {data: geojson(Array.from({length: 512}, (_, i) => ({
      type: 'Feature', properties: {name: tokyoNames[i % tokyoNames.length]},
      geometry: {type: 'Point', coordinates: shift(tokyoView.center, tokyoView.zoom, (i % 16 - 7.5) * 64, (Math.floor(i / 16) - 15.5) * 24)},
    })))},
    layers: [{id: 'places', type: 'symbol', source: 'data', layout: {
      'text-field': ['get', 'name'], 'text-font': ['NotoCJK'], 'text-size': 12, 'text-allow-overlap': true,
    }}],
  },
  icons: {version: 8, sprite: 'local://sprites/bright-v9', sources: {data: geojson(Array.from({length: 1024}, (_, i) => ({type: 'Feature', properties: {}, geometry: {type: 'Point', coordinates: point(i, 32, 0.0012)}})))},
    layers: [{id: 'icons', type: 'symbol', source: 'data', layout: {'icon-image': 'cafe-15', 'icon-allow-overlap': true, 'icon-ignore-placement': true}}]},
  buildings: buildings({}, {'fill-extrusion-opacity': 0.8}),
  'buildings, shadows and ambient occlusion': buildings({'shadow-intensity': 0.5}, {
    'fill-extrusion-ambient-occlusion-ground-intensity': 0.5, 'fill-extrusion-ambient-occlusion-ground-radius': 5,
  }),
  globe: {
    version: 8,
    projection: {type: 'globe'},
    sources: {world: {type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.mvt'], maxzoom: 0}},
    layers: [
      {id: 'background', type: 'background', paint: {'background-color': '#ffffff'}},
      {id: 'water', type: 'fill', source: 'world', 'source-layer': 'water', paint: {'fill-color': '#2266cc'}},
      {id: 'admin', type: 'line', source: 'world', 'source-layer': 'admin', paint: {'line-color': '#cc2222', 'line-width': 2, 'line-dasharray': [2, 2]}},
    ],
  },
  'globe-fill': {
    version: 8,
    projection: {type: 'globe'},
    sources: {
      data: geojson([
        {type: 'Feature', properties: {}, geometry: {type: 'Polygon', coordinates: [[[-40, -30], [20, -30], [20, 30], [-40, 30], [-40, -30]]]}},
        {type: 'Feature', properties: {}, geometry: {type: 'Polygon', coordinates: [[[-20, -10], [40, -10], [40, 50], [-20, 50], [-20, -10]]]}},
      ]),
    },
    layers: [
      {id: 'background', type: 'background', paint: {'background-color': '#ffffff'}},
      {id: 'fill', type: 'fill', source: 'data', paint: {'fill-color': '#0000ff', 'fill-layer-opacity': 0.5}},
    ],
  },
};
const terrain = tile(12, 759, 1609);
// Preset CRSs on a GL JS grid whose zoom has Web Mercator's scale at the equator (so the style's zoom is the same).
const presets: {label: string; projjson: object}[] = JSON.parse(readFileSync(join(root, 'examples/browser/src/projjson-presets.json'), 'utf8'));
const crs = (code: string) => ({projjson: presets.find((p) => p.label.includes(code))!.projjson, tileMatrixSet: {origin: [-2e7, 2e7], extentAtZoom0: 2 * Math.PI * 6378137}});
const laea = crs('EPSG:3035');
// A z15 tile in the middle of the dense tiles: all its neighbors have data.
const middle = tile(15, 17605.5, 10749.5);
// The four quadrants of `view`, as views of half its size: neighboring output tiles of one renderer.
const quadrants = (view: View): View[] => [[-1, -1], [1, -1], [-1, 1], [1, 1]].map(([i, j]) =>
  ({...view, center: shift(view.center, view.zoom, i * view.width / 4, j * view.height / 4), width: view.width / 2, height: view.height / 2}));
// Keep the style and change source tiles, so the next draw still has to build buckets.
const neighbors = [[8802, 5374], [8803, 5374], [8803, 5375], [8802, 5375]].map(([x, y]) =>
  ({center: tile(14, x + 0.5, y + 0.5), zoom: 14, width: 512, height: 512}));
// The fixture covers two by two z14 data tiles. At z18 these cover 1,024 distinct XYZ tiles.
const grid = (z: number) => (i: number): Tile => {
  const scale = 2 ** (z - 14);
  const width = 2 * scale;
  return {z, x: 8802 * scale + i % width, y: 5374 * scale + Math.floor(i / width) % width, tileSize: 512};
};
// Every XYZ tile over the fixture from z14 to `maxZoom`, shallow zooms first: 4, 16, 64, ... tiles.
const pyramid = (maxZoom: number, options?: Partial<Pick<Tile, 'tileSize' | 'pixelRatio' | 'margin'>>, reverse = false) => {
  const tiles = Array.from({length: maxZoom - 13}, (_, i) => Array.from({length: 4 ** (i + 1)}, (_, j) => grid(14 + i)(j))).flat();
  if (reverse) tiles.reverse();
  if (options) for (const tile of tiles) Object.assign(tile, options);
  return {series: (i: number) => tiles[i % tiles.length], tiles: tiles.length};
};
// A single `view` is drawn by a renderer that already drew it once outside the samples and drops its
// tiles after every render (cache.tiles 'none'): each sample fetches and decodes the tiles and builds
// buckets and labels again, while the compiled style, sprites and glyphs stay, as in a long-lived
// renderer that moves to new tiles. `keepParent` also retains one decoded overzoom parent per
// source, so the next draw can slice a tile during needs(). `cold` times a new renderer's first render.
// With `then`, prime one renderer with `view` before timing. Short samples repeat (`SAMPLE_MS`): the same
// view on the same renderer, other `then` views and `cold` on a new renderer each time.
// With `series`, include setup once and render `tiles` XYZ tiles (--tiles N overrides it). `fresh` gives
// every tile a renderer of its own with a zero TTL and, where the checkout has one, a shared cache: a tile
// service that keeps nothing else.
type Case = {name: string; style: string; crs?: object; keepParent?: boolean} & (
  {view: View; then?: View[]; cold?: boolean; series?: never; tiles?: never; fresh?: never}
  | {series: (i: number) => Tile; tiles?: number; view?: never; then?: never; cold?: never; fresh?: boolean}
);
const countOf = (c: Case) => tileCount || c.tiles || 0;
const iconView: View = {center: berlin, zoom: 14, width: 1024, height: 1024};
const globePoleView: View = {center: [0, 90], zoom: -0.5, width: 512, height: 512};
const globeFillView: View = {center: [0, 0], zoom: 1, width: 256, height: 256};
// Cover large outputs, different source zooms and allocation orders
// without lengthening the regular CI benchmark.
const padded = {pixelRatio: 2, margin: 64};
const cases: Case[] = tileGrids ? [
  {name: 'basic z14, 4 XYZ, 1024 px', style: 'basic', ...pyramid(14, {tileSize: 1024})},
  {name: 'bright z14–16, 84 XYZ, 512 px @2x, margin 64', style: 'bright', ...pyramid(16, padded)},
  {name: 'basic z17–14, 340 XYZ in reverse, 512 px @2x, margin 64', style: 'basic', ...pyramid(17, padded, true)},
  {name: 'bright z14, 4 XYZ, 512 px @4x', style: 'bright', ...pyramid(14, {pixelRatio: 4})},
] : tileCount ? [
  {name: 'bright z18, 32×32 XYZ', style: 'bright', series: grid(18)},
  {name: 'GeoJSON lines, 8 layers, 2×2 XYZ (reuse)', style: 'lines', series: grid(14)},
] : [
  // One compiled style drawing many distinct XYZ tiles, as a tile server does.
  {name: 'bright z14–17, 340 XYZ', style: 'bright', ...pyramid(17)},
  {name: 'basic z14–17, 340 XYZ', style: 'basic', ...pyramid(17)},
  {name: 'bright z14–15, 20 XYZ, new renderer each', style: 'bright', fresh: true, ...pyramid(15)},
  // The fixture sprites are 1x only, so cases with icons use DPR 1. The dense tiles span 1024 px at z15.
  {name: 'bright z14', style: 'bright', view: {center: berlin, zoom: 14, width: 512, height: 512}},
  // Includes what a renderer prepares once: glyphs, sprites, filter and paint plans.
  {name: 'bright z14, cold start', style: 'bright', view: {center: berlin, zoom: 14, width: 512, height: 512}, cold: true},
  {name: 'bright z15', style: 'bright', view: {center: berlin, zoom: 15, width: 1024, height: 1024}},
  {name: 'bright z16.5 bearing 17°', style: 'bright', view: {center: berlin, zoom: 16.5, bearing: 17, width: 1024, height: 1024}},
  {name: 'basic z14', style: 'basic', view: {center: berlin, zoom: 14, width: 1024, height: 1024}},
  {name: 'basic z15', style: 'basic', view: {center: berlin, zoom: 15, width: 1024, height: 1024}},
  // A zero TTL drops the whole renderer, including any retained parent.
  ...(zeroTtl ? [] : [
    {name: 'bright z16.5 bearing 17°, parent', style: 'bright', keepParent: true, view: {center: berlin, zoom: 16.5, bearing: 17, width: 1280, height: 720}},
    {name: 'basic z15, parent', style: 'basic', keepParent: true, view: {center: berlin, zoom: 15, width: 1024, height: 1024}},
  ]),
  // With and without bucket construction, on the same dense geometry as the full style.
  ...['fill', 'line'].flatMap((style) => {
    const view = {center: berlin, zoom: 15, width: 1024, height: 1024};
    return [
      {name: `bright ${style} only z14`, style, view: {...view, zoom: 14}},
      {name: `bright ${style} only z15 (reuse)`, style, view, then: [view, view, view, view]},
    ];
  }),
  // Flat roofs as in most styles, then everything that a light adds.
  ...['buildings', 'buildings, shadows and ambient occlusion'].map((style) => {
    const view = {center: berlin, zoom: 15, width: 512, height: 512, pixelRatio: 2};
    return {name: `${style} z15 (reuse)`, style, view, then: Array<View>(4).fill(view)};
  }),
  {name: 'MVT road lengths, 12 layers', style: 'lengths', view: {center: berlin, zoom: 14, width: 512, height: 512}},
  {name: 'hillshade + color-relief', style: 'dem', view: {center: terrain, zoom: 13, width: 512, height: 512, pixelRatio: 2}},
  {name: 'hillshade + color-relief, margin 64', style: 'dem', view: {center: terrain, zoom: 13, width: 512, height: 512, pixelRatio: 2, margin: 64}},
  // Margins: one tile, whose margin reads its neighbors only for labels.
  {name: 'bright tile 15/17605/10749, margin 64', style: 'bright', view: {center: middle, zoom: 15, width: 512, height: 512, margin: 64}},
  {name: 'bright tile 15/17605/10749 bearing 17°, margin 64', style: 'bright', view: {center: middle, zoom: 15, bearing: 17, width: 512, height: 512, margin: 64}},
  {name: 'bright LAEA Europe z15', style: 'bright', crs: laea, view: {center: berlin, zoom: 15, width: 1024, height: 1024}},
  // Inside the middle tile (611 m of its 745 m) and reaching its neighbors with the margin.
  {name: 'bright LAEA Europe z15, margin 64', style: 'bright', crs: laea, view: {center: middle, zoom: 15, width: 256, height: 256, pixelRatio: 2, margin: 64}},
  // Globe projection: separate first render from same-view redraws.
  {name: 'globe world pole z-0.5', style: 'globe', view: globePoleView},
  {name: 'globe world pole z-0.5 (reuse)', style: 'globe', view: globePoleView, then: Array<View>(4).fill(globePoleView)},
  {name: 'globe translucent fills z1', style: 'globe-fill', view: globeFillView},
  {name: 'globe translucent fills z1 (reuse)', style: 'globe-fill', view: globeFillView, then: Array<View>(4).fill(globeFillView)},
  {name: 'raster 1:1', style: 'satellite', view: {center: tile(12, 758.5, 1608.5), zoom: 11, width: 256, height: 256}},
  {name: 'raster 1:1, four clipped tiles', style: 'satellite', view: {center: terrain, zoom: 11, width: 384, height: 384}},
  // One raster tile; its margin reaches the other three.
  {name: 'raster tile 12/758/1608, margin 64', style: 'satellite', view: {center: tile(12, 758.5, 1608.5), zoom: 11, width: 256, height: 256, pixelRatio: 2, margin: 64}},
  // The same in NAD83 Conus Albers: 128 px (3.7 km) inside the tile (7.9 km), and 3.7 km more each side.
  {name: 'raster Conus Albers, margin 128', style: 'satellite', crs: crs('EPSG:5070'), view: {center: tile(12, 758.5, 1608.5), zoom: 11.4, width: 128, height: 128, pixelRatio: 2, margin: 128}},
  {name: 'raster', style: 'satellite', view: {center: terrain, zoom: 13.5, bearing: 17, width: 512, height: 512, pixelRatio: 2}},
  {name: 'bright fills z14, half covered', style: 'halfCovered', view: {center: berlin, zoom: 14, width: 1024, height: 1024}},
  {name: 'GeoJSON wide lines', style: 'wideLines', view: {center: berlin, zoom: 14, width: 512, height: 512}},
  {name: 'GeoJSON small concave rings', style: 'smallRings', view: {center: berlin, zoom: 14, width: 512, height: 512}},
  {name: 'GeoJSON comb fill', style: 'comb', view: {center: [0, 0], zoom: 1, width: 1024, height: 1024}},
  {name: 'GeoJSON lines, 8 layers', style: 'lines', view: {center: berlin, zoom: 14, width: 512, height: 512, pixelRatio: 2}},
  {name: 'GeoJSON repeated line labels', style: 'lineLabels', view: {center: [0, 0], zoom: 0, width: 512, height: 512}},
  {name: 'GeoJSON 10k labels', style: 'labels', view: {center: berlin, zoom: 14, width: 512, height: 512}},
  {name: 'GeoJSON 10k unique labels', style: 'uniqueLabels', view: {center: berlin, zoom: 14, width: 512, height: 512}},
  {name: 'Tokyo 512 Japanese labels', style: 'japanese', view: tokyoView},
  {name: 'Tokyo 512 Japanese labels (reuse)', style: 'japanese', view: tokyoView, then: Array<View>(4).fill(tokyoView)},
  {name: 'GeoJSON 1024 icons', style: 'icons', view: iconView},
  // Measure redraws separately from the first render, which loads the sprite and source.
  {name: 'GeoJSON 1024 icons (reuse)', style: 'icons', view: iconView, then: Array<View>(8).fill(iconView)},
  {name: 'bright z14, neighboring data tiles', style: 'bright', view: neighbors[0], then: neighbors.slice(1)},
  {name: 'GeoJSON lines, 8 layers, neighboring data tiles', style: 'lines', view: neighbors[0], then: neighbors.slice(1)},
  {name: 'GeoJSON lines, 32 layers, neighboring data tiles', style: 'lines32', view: neighbors[0], then: neighbors.slice(1)},
  // One z14 data tile: the whole of it, then its four z15 quadrants.
  ...[{name: 'bright z15, 4 tiles of one data tile (reuse)', style: 'bright', view: {center: shift(berlin, 15, -512, -512), zoom: 15, width: 1024, height: 1024}},
    {name: 'GeoJSON 10k labels, 4 tiles (reuse)', style: 'labels', view: {center: shift(berlin, 14, -256, -256), zoom: 14, width: 512, height: 512}},
  ].map((c) => ({...c, then: quadrants(c.view)})),
];

// A local OpenMapTiles z14 tile around Akihabara. Keep normal collision handling
// here and time a redraw of the same view separately from initial placement.
if (tokyoMvt) {
  const view = {center: tile(14, 14553.5, 6450.5), zoom: 14, width: 510, height: 510, margin: 0};
  styles.akihabara = {
    version: 8, glyphs: 'local://glyphs/{fontstack}/{range}.pbf',
    sources: {data: {type: 'vector', tiles: ['local://tokyo/{z}/{x}/{y}.mvt'], maxzoom: 14}},
    layers: ['poi', 'place'].map(id => ({id, type: 'symbol', source: 'data', 'source-layer': id, layout: {
      'text-field': ['coalesce', ['get', 'name:ja'], ['get', 'name'], ''], 'text-font': ['NotoCJK'], 'text-size': 12,
    }})),
  };
  cases.length = 0;
  cases.push({name: 'Akihabara Japanese labels', style: 'akihabara', view},
    {name: 'Akihabara Japanese labels (reuse)', style: 'akihabara', view, then: Array<View>(4).fill(view)});
}

// The z16 grid starts one row inside the available latitude range. Rounding
// the inverse Mercator projection can otherwise request an unavailable neighbor.
if (omt) {
  cases.length = 0;
  // Single-tile cold starts across zooms, including dense transportation layers.
  // Existing snapshots without Americana keep the original case list.
  const americana = join(omt, 'styles', 'americana.json');
  if (tileCount === 1 && existsSync(americana)) {
    styles.americana = JSON.parse(readFileSync(americana, 'utf8'));
    for (const [place, tiles] of [
      ['tokyo', [[10, 909, 403], [12, 3638, 1612], [14, 14552, 6451], [16, 58209, 25806]]],
      ['berlin', [[10, 550, 335], [12, 2200, 1343], [14, 8801, 5372], [16, 35208, 21491]]],
    ] as const) {
      for (const [z, x, y] of tiles) {
        cases.push({name: `omt americana ${place} z${z}`, style: 'americana', series: () => ({z, x, y, tileSize: 512})});
      }
    }
  }
  for (const name of ['liberty', 'bright', 'positron']) {
    const style = 'omt-' + name;
    styles[style] = JSON.parse(readFileSync(join(omt, 'styles', name + '.json'), 'utf8'));
    for (const [place, x, y, lng, lat] of [['tokyo', 58204, 25801, 139.7671, 35.6812], ['berlin', 35200, 21483, 13.4033, 52.5235]] as const) {
      if (tileCount) {
        cases.push({name: `omt ${name} ${place} z16`, style, series: (i) => ({
          z: 16, x: x + i % 16, y: y + Math.floor(i / 16) % 16, tileSize: 512,
        })});
      } else {
        cases.push({name: `omt ${name} ${place} z14`, style, view: {center: [lng, lat], zoom: 14, width: 512, height: 512}});
      }
    }
  }
}
// Use the same local styles, cameras and vector tiles as the upstream GL JS maps.
// Keep tile-only suites limited to their selected grids.
if (!omt && !tokyoMvt && cases.some(c => c.view)) {
  for (const region of ['bangkok', 'chicago', 'nepal', 'norway', 'sanfrancisco', 'uruguay']) {
    const name = 'real-world/' + region;
    if (!filter.test(name)) continue;
    const fixture = renderFixture(fixtures, join(fixtures, 'tests', name, 'style.json'));
    if (!fixture || fixture.frames.length !== 1) throw new Error('Expected one view for ' + name);
    styles[name] = fixture.style;
    cases.push({name, style: name, view: fixture.frames[0].view});
  }
}

const selected = cases.filter((c) => filter.test(c.name));
if (!selected.length) throw new Error(`No benchmark cases match ${filter}`);

// The fixtures lack the regular and italic stacks that most road and water labels of the streets styles
// use. Serve a stack with the same coverage so those labels are shaped and drawn.
const glyphSubstitutes: Record<string, string> = {
  'Open Sans Regular,Arial Unicode MS Regular': 'Open Sans Semibold,Arial Unicode MS Bold',
  'Open Sans Italic,Arial Unicode MS Regular': 'Open Sans Semibold,Arial Unicode MS Bold',
};
const substituteGlyphs = (path: string) =>
  path.replace(/^glyphs\/([^/]+)\//, (whole, stack: string) => (glyphSubstitutes[stack] ? `glyphs/${glyphSubstitutes[stack]}/` : whole));

const snapshot = new Map<string, Buffer<ArrayBuffer> | null>();
const tokyoTile = tokyoMvt ? readFileSync(tokyoMvt) : undefined;
const japaneseGlyphs = new Map<string, Buffer<ArrayBuffer> | null>();
globalThis.fetch = async (input: RequestInfo | URL) => {
  const url = input instanceof Request ? input.url : String(input);
  const world = worldTile(fixtures, url);
  if (world) return world;
  if (tokyoTile && url.startsWith('local://tokyo/')) {
    if (url !== 'local://tokyo/14/14553/6450.mvt') throw new Error('Unexpected Tokyo tile ' + url);
    return new Response(tokyoTile);
  }
  if (omt) {
    if (!url.startsWith('https://tiles.openfreemap.org/') || url.includes('\\')) throw new Error('Unexpected snapshot URL');
    if (!snapshot.has(url)) {
      const file = join(omt, 'cache', url.replaceAll('/', '%2F'));
      snapshot.set(url, existsSync(file) ? readFileSync(file) : null);
    }
    const bytes = snapshot.get(url);
    return bytes ? new Response(bytes) : new Response(null, {status: 404});
  }
  // Warm up the filesystem cache outside measured samples. Each cold renderer
  // still gets fresh responses and decodes every requested range.
  if (/^local:\/\/glyphs\/NotoCJK\/\d+-\d+\.pbf$/.test(url)) {
    if (!japaneseGlyphs.has(url)) {
      const file = join(assets, url.slice('local://'.length));
      // Real tiles can contain other scripts outside the fixture's coverage.
      japaneseGlyphs.set(url, tokyoTile && !existsSync(file) ? null : readFileSync(file));
    }
    const bytes = japaneseGlyphs.get(url);
    return bytes ? new Response(bytes) : new Response(null, {status: 404});
  }
  try {
    const path = decodeURIComponent(url.replace(/^local:\/\//, ''));
    return new Response(readFileSync(join(assets, substituteGlyphs(path))));
  } catch {
    return new Response(null, {status: 404});
  }
};

// TypeScript checkouts run as is. WASM checkouts: transpile the API with this checkout's TypeScript (no
// type check: its node_modules may be absent).
const tsc = join(root, 'packages/ml2drender/node_modules/.bin/tsc');
const loaded = await Promise.all(variants.map(async (v) => {
  if (!v.wasm) return {...v, api: (await import(pathToFileURL(join(v.dir, 'packages/ml2drender/src/index.ts')).href)) as Api, module: undefined, extrusionModule: undefined};
  const out = mkdtempSync(join(tmpdir(), 'ml2drender-bench-'));
  execFileSync(tsc, ['--noCheck', '--skipLibCheck', '--rewriteRelativeImportExtensions', '--target', 'es2024', '--module', 'esnext', '--outDir', out, join(v.dir, 'packages/ml2drender/src/index.ts')]);
  const api: Api = await import(pathToFileURL(join(out, 'index.js')).href);
  return {...v, api, module: await WebAssembly.compile(readFileSync(v.wasm)),
    extrusionModule: v.extrusion ? await WebAssembly.compile(readFileSync(v.extrusion)) : undefined};
}));

// Interquartile range relative to the median: how noisy a measurement was.
const spread = (xs: number[]) => {
  const s = [...xs].sort((a, b) => a - b);
  return (s[Math.floor(s.length * 0.75)] - s[Math.floor(s.length * 0.25)]) / median(xs);
};
// A Wasm page is 0.0625 MiB. Keep single-page changes visible in the grid report.
const mib = (bytes: number) => `${(bytes / 2 ** 20).toFixed(tileGrids ? 4 : 1)} MiB`;
// The Wasm instance moved to the renderer's backend in 0.8.
function wasmBytes(renderer: Renderer): number {
  type Instance = {wasm?: {memory: WebAssembly.Memory}};
  const owner = renderer as unknown as Instance & {backend?: Instance};
  return (owner.backend?.wasm ?? owner.wasm)?.memory.buffer.byteLength ?? 0;
}

const base = loaded[0];
// Changes of the last variant against each earlier one, nearest first.
const last = loaded.length - 1;
const against = loaded.slice(0, last).map((_, i) => last - 1 - i);
const head = `| Case | ${loaded.map((v) => `${v.name} (ms)`).join(' | ')} | ${against.map((i) => `vs ${loaded[i].name}`).join(' | ')} | Spread | RGBA |`;
const separator = `|---|${loaded.map(() => '---:|').join('')}${against.map(() => '---:|').join('')}---:|---|`;
// Empty cells after the per-variant columns.
const tail = ' |'.repeat(against.length + 3);
const tables = {
  realistic: [head, separator],
  micro: [head, separator],
  overall: [
    `| | ${loaded.map((v) => v.name).join(' | ')} | ${against.map((i) => `vs ${loaded[i].name}`).join(' | ')} |`,
    `|---|${loaded.map(() => '---:|').join('')}${against.map(() => '---:|').join('')}`,
  ],
};
const memory = loaded.map(() => 0);
const caseMemoryRegressions: string[] = [];
let regressions = 0;
for (const c of selected) {
  const rows = tables[workload(c.style)];
  if (c.crs && loaded.some((v) => typeof v.api.MapRenderer.prototype.projected !== 'function')) {
    rows.push(`| ${c.name} | ${loaded.map(() => '-').join(' | ')} | Skipped (projected views unavailable)${' |'.repeat(against.length + 2)}`);
    continue;
  }
  // A default build skips buildings without an error, which would time an empty map.
  const extrusion = c.style.startsWith('buildings');
  if (extrusion && loaded.some((v) => v.module && !v.extrusionModule)) {
    rows.push(`| ${c.name} | ${loaded.map(() => '-').join(' | ')} | Skipped (needs modules with cpu-extrusion)${' |'.repeat(against.length + 2)}`);
    continue;
  }
  const runs = loaded.map((v) => ({v, module: extrusion ? v.extrusionModule : v.module, renderer: undefined as Renderer | undefined, times: [] as number[], elapsed: 0, first: [] as number[], peak: 0, peakTile: '-', hash: '',
    changed: 0, maxRgba: 0, maxPremul: 0}));
  // Series in the default run take longer per sample: fewer samples and one warmup.
  const caseSamples = c.series && !seriesOnly ? Math.min(samples, 9) : samples;
  const caseWarmups = c.series && !seriesOnly ? 1 : warmups;
  const caseRetry = c.series ? Math.min(retrySamples, 6) : retrySamples;
  const tiles = countOf(c);
  // See `Case`. With --zero-ttl every draw starts fresh anyway.
  const warm = !c.series && !c.then && !c.cold && !zeroTtl;
  const redraw = c.then?.every((view) => view === c.view);
  let repeats = 1;
  const runRound = async (i: number) => {
    // Alternate the order to spread warm-up, JIT and thermal effects.
    const order = i % 2 ? [...runs].reverse() : runs;
    // In a paired series, visit each XYZ in all variants before moving to the next tile.
    // By default a renderer retains resources throughout the sample. --zero-ttl starts each draw fresh.
    for (const batch of paired && c.series ? [order] : order.map((run) => [run])) {
      const trials = [];
      for (const run of batch) {
        const hash = i === 0 ? createHash('sha256') : undefined;
        if (warm && run.renderer) {
          trials.push({run, renderer: run.renderer, elapsed: 0, hash, cache: undefined});
          continue;
        }
        const init = now();
        const cache = warm ? {ttlMs: Infinity, tiles: c.keepParent ? 'parent' : 'none'}
          : c.fresh ? {ttlMs: 0, shared: run.v.api.createCache?.()} : {ttlMs: zeroTtl ? 0 : Infinity};
        const renderer = await run.v.api.MapRenderer.init(styles[c.style], {wasm: run.module, cache});
        const elapsed = now() - init;
        run.renderer = renderer;
        if (warm) await draw(renderer, c.view!, c.crs);
        trials.push({run, renderer, elapsed: c.fresh ? 0 : elapsed, hash, cache});
      }
      if (c.series) {
        // The first sample is in baseline order. Keep only the current tile,
        // and compare it after stopping every variant's timer.
        const buffers: Uint8ClampedArray[] | undefined = pixels && !i ? [] : undefined;
        for (let j = 0; j < tiles; j++) {
          const xyz = c.series(j);
          for (let k = 0; k < trials.length; k++) {
            const index = (k + j) % trials.length;
            const trial = trials[index];
            if (!trial.renderer.renderTile) throw new Error('--tiles requires renderTile');
            const start = now();
            if (c.fresh) {
              trial.renderer = trial.run.renderer = await trial.run.v.api.MapRenderer.init(styles[c.style], {wasm: trial.run.module, cache: trial.cache});
            }
            const image = await trial.renderer.renderTile!(xyz);
            trial.elapsed += now() - start;
            if (tileGrids) {
              const size = xyz.tileSize * (xyz.pixelRatio ?? 1);
              if (image.data.byteLength !== size * size * 4) throw new Error(`Unexpected RGBA size in ${c.name}`);
              const bytes = wasmBytes(trial.renderer);
              if (bytes > trial.run.peak) {
                trial.run.peak = bytes;
                trial.run.peakTile = `${j + 1} (${xyz.z}/${xyz.x}/${xyz.y})`;
              }
            }
            if (j === 0 && i >= caseWarmups) trial.run.first.push(trial.elapsed);
            trial.hash?.update(image.data);
            if (buffers) buffers[index] = image.data;
          }
          if (buffers) {
            for (let k = 1; k < trials.length; k++) {
              const run = trials[k].run;
              const diff = rgbaDiff(buffers[0], buffers[k]);
              run.changed += diff.changed;
              run.maxRgba = Math.max(run.maxRgba, diff.maxRgba);
              run.maxPremul = Math.max(run.maxPremul, diff.maxPremul);
            }
            buffers.length = 0;
          }
        }
        if (i >= caseWarmups) for (const trial of trials) trial.run.times.push(trial.elapsed / tiles);
      } else {
        const {run, renderer, hash, cache} = trials[0];
        const once = c.then ?? [c.view];
        const inPlace = warm || redraw;
        const views = inPlace ? Array<View[]>(repeats).fill(once).flat() : once;
        run.elapsed = 0;
        for (let pass = 0; pass < (inPlace ? 1 : repeats); pass++) {
          const target = pass ? await run.v.api.MapRenderer.init(styles[c.style], {wasm: run.module, cache}) : renderer;
          if (c.then) {
            const initial = await draw(target, c.view, c.crs);
            hash?.update(initial.data);
          }
          const start = now();
          for (const view of views) {
            const image = await draw(target, view, c.crs);
            if (hash && ['japanese', 'akihabara', 'lineLabels', 'labels', 'uniqueLabels'].includes(c.style) && !image.data.some(Boolean)) {
              throw new Error('Empty label image in ' + c.name);
            }
            if (hash && extrusion) {
              const colors = new Uint32Array(image.data.buffer, image.data.byteOffset, image.data.byteLength / 4);
              if (colors.every((color) => color === colors[0])) throw new Error('No buildings in ' + c.name);
            }
            hash?.update(image.data);
          }
          run.elapsed += now() - start;
        }
        if (i >= caseWarmups) run.times.push(run.elapsed / (once.length * repeats));
      }
      for (const {run, renderer, hash} of trials) {
        if (hash) run.hash = hash.digest('hex');
        if (!tileGrids) run.peak = Math.max(run.peak, wasmBytes(renderer));
      }
      for (const {cache} of trials) if (cache && 'shared' in cache) cache.shared?.dispose();
    }
  };
  for (let i = 0; i < caseSamples + caseWarmups; i++) {
    if (i && i === caseWarmups && !c.series) repeats = repeatsFor(SAMPLE_MS, Math.max(...runs.map((r) => r.elapsed)));
    await runRound(i);
  }
  const summarize = () => {
    const medians = runs.map((r) => median(r.times));
    const pairs = against.map((i) => pairedChanges(runs[i].times, runs[last].times));
    const ratios = paired ? pairs.map(median) : against.map((i) => medians[last] / medians[i] - 1);
    const spreadPercent = (Math.max(...runs.map((r) => spread(r.times))) * 100).toFixed(1);
    return {medians, pairs, ratios, spreadPercent};
  };
  let summary = summarize();
  const retry = caseRetry > 0 && summary.ratios[0] > threshold;
  if (retry) {
    if (!c.series) repeats = repeatsFor(RETRY_SAMPLE_MS, Math.max(...summary.medians) * (c.then?.length ?? 1));
    // Keep the initial RGBA hash and peak memory across both passes.
    for (const run of runs) {
      run.times.length = 0;
      run.first.length = 0;
    }
    const startRound = caseSamples + caseWarmups;
    for (let i = 0; i < caseRetry; i++) {
      await runRound(startRound + i);
    }
    summary = summarize();
  }
  const {medians, pairs, ratios, spreadPercent} = summary;
  runs.forEach((run, i) => {
    memory[i] = Math.max(memory[i], run.peak);
  });
  if (memoryRegressed(runs[last - 1].peak, runs[last].peak, memoryThreshold)) {
    caseMemoryRegressions.push(
      `${c.name}: ${mib(runs[last - 1].peak)} → ${mib(runs[last].peak)} (${memoryChange(runs[last - 1].peak, runs[last].peak)})`,
    );
  }
  if (pngDir) {
    mkdirSync(pngDir, {recursive: true});
    const view = (c.then ?? [c.view]).at(-1)!;
    for (const [i, run] of runs.entries()) {
      const r = run.renderer!;
      const png = c.series ? await (await r.renderTile!(c.series(tiles - 1))).toPng!()
        : r.renderPng && !c.crs ? await r.renderPng(view) : await (await draw(r, view, c.crs)).toPng!();
      writeFileSync(join(pngDir, `${c.name.replace(/[^\w.-]+/g, '_')}.${loaded[i].name}.png`), png);
    }
  }
  if (ratios[0] > threshold) regressions++;
  const same = runs.every((r) => r.hash === runs[0].hash);
  const changes = ratios.map((ratio, i) => {
    const label = change(ratio, pairs[i]);
    if (!paired) return label;
    const faster = pairs[i].filter((d) => d < 0).length;
    return `${label} (${faster}/${pairs[i].length})`;
  });
  const note = retry ? ` (retry ×${repeats})` : '';
  rows.push(`| ${c.name}${note} | ${medians.map((m) => m.toFixed(1)).join(' | ')} | ${changes.join(' | ')} | ${spreadPercent}% | ${same ? 'Identical' : '**Changed**'} |`);
  if (c.series) {
    if (pixels) {
      const diffs = runs.slice(1).map((r) => `${r.changed} / ${r.maxRgba} / ${r.maxPremul}`);
      rows.push(`| Changed pixels / max difference (RGBA / premultiplied) | Baseline | ${diffs.join(' | ')}${tail}`);
    }
    rows.push(`| Time to first tile including initialization | ${runs.map((r) => `${median(r.first).toFixed(1)} ms`).join(' | ')}${tail}`);
    rows.push(`| ${tiles} tiles total | ${medians.map((m) => `${(m * tiles).toFixed(1)} ms`).join(' | ')}${tail}`);
    rows.push(`| Peak WASM memory | ${runs.map((r) => r.peak ? mib(r.peak) : '-').join(' | ')}${tail}`);
    if (tileGrids) rows.push(`| First tile at peak (z/x/y) | ${runs.map((r) => r.peakTile).join(' | ')}${tail}`);
  }
}
if (omt) {
  const missing = [...snapshot.values()].filter((v) => !v).length;
  if (missing || !snapshot.size) throw new Error(`Incomplete local snapshot (${missing} missing of ${snapshot.size})`);
}
if (loaded.some((v) => v.wasm)) {
  const sizes = loaded.map((v) => (v.wasm ? statSync(v.wasm).size : 0));
  const row = (label: string, xs: number[], f: (x: number) => string) =>
    `| ${label} | ${xs.map((x) => (x ? f(x) : '-')).join(' | ')} | ${against.map((i) => memoryChange(xs[i], xs[last])).join(' | ')} |`;
  tables.overall.push(row('WASM size', sizes, (b) => `${(b / 1e6).toFixed(3)} MB`));
  tables.overall.push(row('Peak WASM memory', memory, mib));
  if (memoryRegressed(memory[last - 1], memory[last], memoryThreshold)) regressions++;
}

const sections: [string, string, string[]][] = [
  ['Real-world workloads', 'Full map styles, satellite imagery and terrain rendered from tile data.', tables.realistic],
  ['Microbenchmarks', 'Isolated layers and synthetic workloads for diagnosing individual rendering costs.', tables.micro],
  ['Overall', '', tables.overall],
];
const runtime = loaded.every((v) => v.wasm) ? ' (Wasm)' : '';
console.log(`## Benchmark${runtime}: ${loaded[last].name} vs ${against.map((i) => loaded[i].name).join(', ')}${threadCpu ? ' (main thread CPU time)' : ''}

${sections.filter(([, , rows]) => rows.length > 2)
  .map(([title, description, rows]) => [`### ${title}`, description, rows.join('\n')].filter(Boolean).join('\n\n')).join('\n\n')}

Median of ${samples} runs per case. ${zeroTtl ? "Each render discards resources and reuses the WASM instance (ttlMs = 0). " : ""}${tileGrids
  ? 'Each run visits one fixed grid with one renderer. Time per tile includes initialization and the first render.'
  : tileCount
  ? `Each run renders ${tileCount} tiles with one Renderer, repeating the grid as needed. Time per tile includes initialization and the first render.`
  : 'After two warmups, each run measures a render of new tiles on a renderer that has drawn the view once and drops its tiles after each render (compiled style, sprites and glyphs stay). Parent cases keep one overzoom parent per source. Cold start measures a new renderer\'s first render. For neighboring and reuse, it measures time per tile after the first render on the same Renderer. Cases with XYZ counts render every tile with one Renderer (median of up to 9 runs after one warmup); their time per tile includes initialization.'}

Times are per render in ms. ${paired ? 'Changes use the median of paired time ratios (faster runs / total). XYZ runs alternate per tile. ' : ''}${retrySamples ? `Above ${(threshold * 100).toFixed(0)}%, only the ${retrySamples} fresh rounds count (up to 6 for XYZ). Retry ×N means each timed sample repeats N times. ` : ''}${seriesOnly ? '' : `Samples repeat up to about ${SAMPLE_MS} ms${retrySamples ? `, ${RETRY_SAMPLE_MS} ms in a retry` : ''}. `}Peak WASM memory gate: ${(memoryThreshold * 100).toFixed(0)}% (>= 1 MiB). ${legend} RGBA compares the first run against ${base.name}. Node ${process.version}.`);
if (caseMemoryRegressions.length) {
  console.log(`\nPer-case peak WASM memory increases (> ${(memoryThreshold * 100).toFixed(0)}% and >= 1 MiB):\n${caseMemoryRegressions.map((s) => `- ${s}`).join('\n')}`);
}
if (japaneseGlyphs.size) {
  const missing = [...japaneseGlyphs].filter(([, bytes]) => !bytes).map(([url]) => url);
  console.log(`\nNotoCJK ranges requested: ${japaneseGlyphs.size}. Missing: ${missing.join(', ') || 'none'}.`);
}
process.exitCode = regressions && !reportOnly ? 1 : 0;
