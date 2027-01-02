// Shows the same map twice with createBrowserMap, drawn by the CPU and with WebGPU.
import { type BrowserMap, type BrowserMapState, createBrowserMap } from '../../../packages/ml2drender/src/browser-entry.ts';
import type { StyleSpecification, SubmitOutcome } from '../../../packages/ml2drender/src/index.ts';
import { Executor } from '../../../packages/ml2drender/src/webgpu/executor.ts';
import { features, middle, MIDDLE, style as parcels, view } from '../src/scene.ts';

export type Execution = 'worker' | 'main';
const { center, zoom } = view();
/** JGD2011 / Japan Plane Rectangular CS IX, with a center inside Tokyo. */
const PLANE = {
  projjson: {
    type: 'ProjectedCRS', name: 'JGD2011 / Japan Plane Rectangular CS IX',
    base_crs: { name: 'JGD2011', datum: { type: 'GeodeticReferenceFrame', name: 'JGD2011', ellipsoid: { name: 'GRS 1980', semi_major_axis: 6378137, inverse_flattening: 298.257222101 } },
      coordinate_system: { subtype: 'ellipsoidal', axis: [{ name: 'Latitude', abbreviation: 'lat', direction: 'north', unit: 'degree' }, { name: 'Longitude', abbreviation: 'lon', direction: 'east', unit: 'degree' }] } },
    conversion: { name: 'IX', method: { name: 'Transverse Mercator' }, parameters: [
      { name: 'Latitude of natural origin', value: 36, unit: 'degree' }, { name: 'Longitude of natural origin', value: 139.833333333333, unit: 'degree' },
      { name: 'Scale factor at natural origin', value: 0.9999, unit: 'unity' }, { name: 'False easting', value: 0, unit: 'metre' }, { name: 'False northing', value: 0, unit: 'metre' }] },
    coordinate_system: { subtype: 'Cartesian', axis: [{ name: 'Northing', abbreviation: 'X', direction: 'north', unit: 'metre' }, { name: 'Easting', abbreviation: 'Y', direction: 'east', unit: 'metre' }] },
  },
  tileMatrixSet: { origin: [-20_000_000, 20_000_000], extentAtZoom0: 40_000_000 },
} as unknown as NonNullable<BrowserMapState['crs']>;

function style(x = 330, y = 300, more: object[] = [], extra: object = {}) {
  const base = parcels(features(2000).map(f => f.id === MIDDLE ? middle(x, y) : f), false, 'both');
  const middleOf = { type: 'geojson', data: { type: 'Point', coordinates: center } };
  return {
    ...base, transition: { duration: 0 }, glyphs: 'https://example.test/{fontstack}/{range}', ...extra,
    sources: { ...base.sources, middle: middleOf },
    layers: [...base.layers,
      { id: 'dot', type: 'circle', source: 'middle', paint: { 'circle-radius': 20, 'circle-color': '#ff8800', 'circle-opacity': 0.7 } },
      { id: 'name', type: 'symbol', source: 'middle', layout: { 'text-field': '地図', 'text-size': 32, 'text-font': ['x'] }, paint: { 'text-halo-color': '#fff', 'text-halo-width': 2 } },
      ...more],
  } as unknown as StyleSpecification;
}

interface Shown { map: BrowserMap; canvas: HTMLCanvasElement; outcome?: SubmitOutcome; errors: string[] }
function show(renderer: 'cpu' | 'webgpu', execution: Execution): Shown {
  const old = document.getElementById(renderer) as HTMLCanvasElement;
  const canvas = old.cloneNode() as HTMLCanvasElement;
  old.replaceWith(canvas);
  const errors: string[] = [];
  const shown: Shown = {
    canvas, errors,
    map: createBrowserMap({
      canvas, renderer, execution, style: style(), center, zoom, queryable: true, pixelRatio: () => 1, reducedMotion: () => true,
      loadResource: async () => null,
      onSubmit(outcome) { if (outcome.status !== 'superseded') shown.outcome = outcome; }, onError(error) { errors.push(String(error)); },
    }),
  };
  return shown;
}

const wait = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));
async function settled(shown: Shown, accept: (renderer: string) => boolean = () => true) {
  for (const end = performance.now() + 15_000; performance.now() < end; await wait(10)) {
    const { map, outcome } = shown;
    if (outcome?.status === 'rejected') throw new Error(JSON.stringify(outcome));
    const at = map.session.presented.getSnapshot();
    if (at && outcome && 'revision' in outcome && at.revision === outcome.revision && !at.isLoading && accept(at.renderer)) return at;
  }
  throw new Error('The map did not settle: ' + shown.errors.join());
}
const pixels = (canvas: HTMLCanvasElement) => canvas.getContext('2d')!.getImageData(0, 0, canvas.width, canvas.height).data;
/** Whether `b` has the color of pixel `i` of `a` there or next to it. */
function beside(a: Uint8ClampedArray, b: Uint8ClampedArray, i: number, width: number) {
  for (const y of [-1, 0, 1]) for (const x of [-1, 0, 1]) {
    const j = i + (y * width + x) * 4;
    if ([0, 1, 2, 3].every(c => Math.abs(a[i + c]! - (b[j + c] ?? 0)) <= 24)) return true;
  }
  return false;
}
const PROBES = [[256, 256], [230, 230], [320, 290], [350, 300], [180, 170], [420, 120], [60, 400], [500, 20]] as const;

/** A small dot on each, to find where the picture shows a place. */
const MARKS = [[10, 20], [-30, 40], [55, -25], [100, 10], [175, 5], [-175, -10], [0, 75], [-120, 35], [-170, -60]] as const;
function world(projection: unknown, moved = 0, extra: object = {}) {
  const cells = [];
  for (let x = -180; x < 180; x += 20) for (let y = -60; y < 60; y += 20) {
    const dx = x === 0 && y === 20 ? moved : 0;
    cells.push({ type: 'Feature', id: cells.length + 1, properties: { c: `hsl(${(cells.length * 47) % 360},60%,60%)` },
      geometry: { type: 'Polygon', coordinates: [[[x + 2 + dx, y + 2], [x + 17 + dx, y + 2], [x + 17 + dx, y + 16], [x + 2 + dx, y + 16], [x + 2 + dx, y + 2]]] } });
  }
  return {
    version: 8, transition: { duration: 0 }, projection: { type: projection }, glyphs: 'https://example.test/{fontstack}/{range}', ...extra,
    sources: {
      cells: { type: 'geojson', data: { type: 'FeatureCollection', features: cells } },
      marks: { type: 'geojson', data: { type: 'FeatureCollection', features: MARKS.map((coordinates, i) => ({ type: 'Feature', id: 1000 + i, properties: {}, geometry: { type: 'Point', coordinates } })) } },
      names: { type: 'geojson', data: { type: 'FeatureCollection', features: [[25, 5], [-45, 15], [140, 35]].map((coordinates, i) => ({ type: 'Feature', id: 2000 + i, properties: {}, geometry: { type: 'Point', coordinates } })) } },
      dem: { type: 'raster-dem', tiles: ['https://example.test/{z}/{x}/{y}.png'], tileSize: 256 },
    },
    layers: [
      { id: 'background', type: 'background', paint: { 'background-color': '#dfeaf2' } },
      { id: 'cells', type: 'fill', source: 'cells', paint: { 'fill-color': ['to-color', ['get', 'c']], 'fill-opacity': 0.8 } },
      { id: 'edges', type: 'line', source: 'cells', paint: { 'line-color': '#333', 'line-width': 2 } },
      { id: 'names', type: 'symbol', source: 'names', layout: { 'text-field': '地図', 'text-size': 24, 'text-font': ['x'] } },
      { id: 'marks', type: 'circle', source: 'marks', paint: { 'circle-radius': 5, 'circle-color': '#ff00ff' } },
    ],
  } as unknown as StyleSpecification;
}

/** How far each visible mark is in the picture by WebGPU from where `project` puts it, and back with `unproject`. */
function marks() {
  const { map, canvas } = maps[1];
  const at = map.session.presented.getSnapshot()!, p = pixels(canvas), W = canvas.width;
  let off = 0, back = 0, seen = 0, astray = 0;
  for (const place of MARKS) {
    const xy = at.project(place);
    if (!xy || xy[0] < 12 || xy[1] < 12 || xy[0] > W - 12 || xy[1] > canvas.height - 12) continue;
    let n = 0, sx = 0, sy = 0;
    for (let y = Math.round(xy[1]) - 10; y < xy[1] + 10; y++) for (let x = Math.round(xy[0]) - 10; x < xy[0] + 10; x++) {
      const i = (y * W + x) * 4;
      if (p[i]! > 240 && p[i + 1]! < 20 && p[i + 2]! > 240) { n++; sx += x + 0.5; sy += y + 0.5; }
    }
    if (!n) { astray++; continue; }
    seen++;
    off = Math.max(off, Math.hypot(sx / n - xy[0], sy / n - xy[1]));
    const again = at.unproject(xy), xy2 = again && at.project(again);
    back = Math.max(back, xy2 ? Math.hypot(xy2[0] - xy[0], xy2[1] - xy[1]) : Infinity);
  }
  return { seen, astray, off, back };
}

let maps: [Shown, Shown];
async function update(next: Partial<BrowserMapState>) {
  for (const shown of maps) {
    shown.outcome = undefined;
    shown.map.update(next);
  }
  while (maps.some(m => !m.outcome)) await wait(5);
  return compare();
}
async function compare(accept?: (renderer: string) => boolean): Promise<Awaited<ReturnType<typeof compareShown>>> {
  for (let tries = 0; ; tries++) {
    try {
      return await compareShown(accept);
    } catch (error) {
      // Another frame of the same map can show between the questions.
      if (tries === 5 || !String(error).includes('no longer active')) throw error;
    }
  }
}
async function compareShown(accept?: (renderer: string) => boolean) {
  const [cpu, gpu] = maps;
  const a = await settled(cpu), b = await settled(gpu, accept);
  const [p, q] = [pixels(cpu.canvas), pixels(gpu.canvas)];
  let different = 0, far = 0, max = 0, elsewhere = 0;
  for (let i = 0; i < p.length; i += 4) {
    const d = Math.max(...[0, 1, 2, 3].map(c => Math.abs(p[i + c]! - q[i + c]!)));
    max = Math.max(max, d);
    if (d > 2) different++;
    if (d > 24) far++;
    if (d > 24 && !(beside(p, q, i, cpu.canvas.width) && beside(q, p, i, cpu.canvas.width))) elsewhere++;
  }
  const hits = async (at: typeof a) => JSON.stringify(await Promise.all(PROBES.map(async ([x, y]) =>
    (await at.queryRenderedFeatures([x, y])).features.map(f => `${f.layer.id} ${f.id}`))));
  const [h, k] = [await hits(a), await hits(b)];
  return {
    renderer: b.renderer, fallback: b.fallback, different, far, max, elsewhere, size: p.length === q.length, hits: h === k, hitCount: h.length,
    colors: new Set(new Uint32Array(q.buffer)).size, where: JSON.stringify([a.project(center as [number, number]), b.project(center as [number, number])]),
    errors: maps.flatMap(m => m.errors),
  };
}

let devices: GPUDevice[] = [];
const request = globalThis.GPUAdapter?.prototype.requestDevice;
if (request) GPUAdapter.prototype.requestDevice = async function (...args) {
  const device = await request.apply(this, args);
  devices.push(device);
  return device;
};

const skipped = Object.getOwnPropertyDescriptor(Executor.prototype, 'skipped')!;
const tests = {
  async open(execution: Execution) {
    maps?.forEach(m => m.map.dispose());
    devices = [];
    maps = [show('cpu', execution), show('webgpu', execution)];
    while (maps.some(m => !m.outcome)) await wait(5);
    return compare();
  },
  async openWebGpuOnly(execution: Execution) {
    maps?.forEach(m => m.map.dispose());
    devices = [];
    const gpu = show('webgpu', execution);
    maps = [gpu, gpu];
    while (!gpu.outcome) await wait(5);
    const at = await settled(gpu);
    return { renderer: at.renderer, fallback: at.fallback };
  },
  async switchToTerrain() {
    const gpu = maps[1];
    gpu.outcome = undefined;
    gpu.map.update({ style: { ...world('mercator'), terrain: { source: 'dem' } } as never, center: [10, 20], zoom: 2, bearing: 0 });
    while (!gpu.outcome) await wait(5);
    const at = await settled(gpu, r => r === 'cpu');
    return { renderer: at.renderer, fallback: at.fallback };
  },
  move: (x: number, y: number) => update({ style: style(x, y) }),
  camera: (dx: number, zoom: number, bearing = 0) => update({ center: view(dx).center, zoom, bearing }),
  state: () => update({ featureState: [{ source: 'parcels', id: 1, state: { hover: true } }] }),
  hoverStyle: () => update({ style: style(330, 300, [{ id: 'hover', type: 'fill', source: 'parcels', paint: { 'fill-color': '#f0f', 'fill-opacity': ['case', ['boolean', ['feature-state', 'hover'], false], 0.8, 0] } }]) }),
  /** The parcels are at the equator. Shown from Tokyo, a plane CRS needs data there. */
  plane: () => update({ style: {
    version: 8, transition: { duration: 0 },
    sources: { parcels: { type: 'geojson', data: { type: 'FeatureCollection', features: Array.from({ length: 64 }, (_, i) => {
      const [x, y] = [139.7 + (i % 8) * 0.012, 35.63 + (i >> 3) * 0.01];
      return { type: 'Feature', id: i, properties: {}, geometry: { type: 'Polygon', coordinates: [[[x, y], [x + 0.01, y + 0.001], [x + 0.008, y + 0.008], [x, y]]] } };
    }) } } },
    layers: [{ id: 'background', type: 'background', paint: { 'background-color': '#eef' } },
      { id: 'parcels', type: 'fill', source: 'parcels', paint: { 'fill-color': '#377eb8', 'fill-opacity': 0.5 } },
      { id: 'edges', type: 'line', source: 'parcels', paint: { 'line-width': 3, 'line-color': '#a00' } }],
  } as unknown as StyleSpecification, crs: PLANE, center: [139.75, 35.67], zoom: 12 }),
  back: () => update({ crs: undefined, style: style(), center, zoom, bearing: 0 }),
  /** The parcels where the `globe` projection is round (up to zoom 11), flat (from 12) or in between. */
  globe: (zoom: number, x = 330) => update({ style: style(x, 300, [], { projection: { type: 'globe' } }), center, zoom, bearing: 0 }),
  /** The whole world. */
  async world(projection: unknown, camera: { center: [number, number]; zoom: number; bearing?: number }, moved = 0, extra?: object) {
    const state = await update({ style: world(projection, moved, extra), bearing: 0, ...camera });
    return { ...state, ...marks() };
  },
  terrain: () => update({ style: { ...world('mercator'), terrain: { source: 'dem' } } as never, center: [10, 20], zoom: 2, bearing: 0 }),
  flat: () => update({ style: style(), zoom }),
  /** Let WebGPU report a layer that it cannot draw. Only for maps on the main thread. */
  refuse(on: boolean) {
    Object.defineProperty(Executor.prototype, 'skipped', on ? { configurable: true, get: () => [{ layer: 'dot', reason: 'a test' }] } : skipped);
    return tests.move(on ? 340 : 350, 300);
  },
  /** Several edits at once. Only the last one has to show. */
  async burst() {
    for (let i = 0; i < 12; i++) for (const { map } of maps) map.update({ style: style(300 + i * 4, 300), center: view(i).center });
    return tests.move(360, 320);
  },
  async image() {
    const frame = (await maps[1].map.session.render())!;
    const image = await frame.readImage();
    return { renderer: frame.renderer, bytes: image.data.length, opaque: image.data[3] };
  },
  /** With `execution: 'main'`. */
  async lose() {
    devices.at(-1)!.destroy();
    const during = await compare(renderer => renderer === 'cpu');
    const after = await compare(renderer => renderer === 'webgpu');
    return { during, after, devices: devices.length };
  },
  /** Report an error of the current device, as WebGPU does after a call has returned. With `execution: 'main'`. */
  async fail(kind: 'memory' | 'validation') {
    const error = kind === 'memory' ? new GPUOutOfMemoryError('a test') : new GPUValidationError('a test');
    devices.at(-1)!.dispatchEvent(new GPUUncapturedErrorEvent('uncapturederror', { error }));
    return { ...await compare(renderer => renderer === 'cpu'), devices: devices.length };
  },
  /** Wait for a frame by WebGPU. */
  async recover() {
    return { ...await compare(renderer => renderer === 'webgpu'), devices: devices.length };
  },
  /** Lose the device, and wait until there is another, which can come before the CPU has drawn. */
  async replace() {
    const before = devices.length;
    devices.at(-1)!.destroy();
    for (const end = Date.now() + 3000; devices.length === before && Date.now() < end;) await wait(5);
    return devices.length - before;
  },
  /** Let the clock of the page jump ahead. */
  later(ms: number) {
    const now = performance.now.bind(performance);
    performance.now = () => now() + ms;
  },
  async lag(count: number) {
    const result: Record<string, number[]> = {};
    for (const { map, canvas } of maps) {
      const times: number[] = [];
      for (let i = 0; i < count; i++) {
        const before = map.session.presented.getSnapshot()!.sequence;
        const start = performance.now();
        map.update({ style: style(300 + i % 50, 300) });
        await new Promise<void>(resolve => {
          const stop = map.session.presented.subscribe(at => { if (at && at.sequence > before) queueMicrotask(() => { stop(); resolve(); }); });
        });
        times.push(performance.now() - start);
      }
      times.sort((a, b) => a - b);
      result[canvas.id] = [times[count >> 1]!, times[Math.floor(count * 0.95)]!];
    }
    return result;
  },
};
export type Tests = typeof tests;
declare global { interface Window { maps: Tests } }
window.maps = tests;
