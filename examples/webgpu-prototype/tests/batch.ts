import { loadParcelGlyphs } from '../../parcels/src/glyphs.ts';
import { createBrowserSession } from '../../../packages/ml2drender/src/browser-entry.ts';
import { FeatureSet, MapRenderer, type StyleSpecification } from '../../../packages/ml2drender/src/index.ts';
import { withText } from '../../../packages/ml2drender/src/wasm-memory.ts';
import { Core, loadCore, type View } from '../src/core.ts';
import { Executor } from '../src/executor.ts';

const wasm = await loadCore('/ml2drender_wasm.wasm');
// JGD2011 / Japan Plane Rectangular CS IX.
const crs = { type: 'ProjectedCRS', base_crs: { datum: { ellipsoid: { semi_major_axis: 6378137, inverse_flattening: 298.257222101 } } },
  conversion: { method: { name: 'Transverse Mercator' }, parameters: [
    ['Latitude of natural origin', 36], ['Longitude of natural origin', 139 + 50 / 60], ['Scale factor at natural origin', 0.9999],
    ['False easting', 0], ['False northing', 0]].map(([name, value]) => ({ name, value })) } };
const projection = withText(wasm, JSON.stringify(crs), (ptr, len) => wasm.projection_new(ptr, len));
if (!projection) throw new Error('Invalid fixture projection');
const forward = ([lng, lat]: number[]): [number, number] => {
  if (!wasm.projection_forward(projection, lng!, lat!)) throw new Error('Projection failed');
  const xy = new Float64Array(wasm.memory.buffer, wasm.xy_ptr(), 2);
  return [xy[0]!, xy[1]!];
};

const HOME = [139.7525, 35.6812];
const COUNT = 300;
let seed = 7;
const random = () => (seed = seed * 48271 % 2147483647) / 2147483647;
type F = {
  type: 'Feature';
  id: number;
  properties: { kind: number };
  geometry: { type: 'Polygon'; coordinates: number[][][] } | { type: 'LineString'; coordinates: number[][] };
};
function shape(id: number): F {
  const [x, y] = [HOME[0]! + (random() - 0.5) * 0.005, HOME[1]! + (random() - 0.5) * 0.004];
  const r = 0.0001 + random() * 0.0002, n = 3 + Math.floor(random() * 6);
  const ring = (r: number) => Array.from({ length: n + 1 }, (_, i) => [x + r * Math.cos(i % n / n * 6.28318), y + r * Math.sin(i % n / n * 6.28318)]);
  return { type: 'Feature', id, properties: { kind: id % 3 }, geometry: id % 4 ? { type: 'Polygon', coordinates: [ring(r), ring(r / 3).reverse()] }
    : { type: 'LineString', coordinates: ring(r).slice(1) } };
}
// Both features own a copy of the top endpoint of the shared boundary.
function parcels(dx: number): F[] {
  const [x, y] = [HOME[0]!, HOME[1]!];
  const d = 0.0003;
  return [-1, 1].map((side, i) => {
    const a = [x, y - d];
    return { type: 'Feature', id: COUNT + 1 + i, properties: { kind: i }, geometry: {
      type: 'Polygon', coordinates: [[a, [x + side * d, y - d], [x + side * d, y + d], [x + dx, y + d], a]],
    } };
  });
}
const project = ({ geometry, ...f }: F): F => ({
  ...f,
  geometry: geometry.type === 'Polygon'
    ? { type: 'Polygon', coordinates: geometry.coordinates.map(ring => ring.map(forward)) }
    : { type: 'LineString', coordinates: geometry.coordinates.map(forward) },
});

const color = ['match', ['get', 'kind'], 0, '#d33', 1, '#3a3', '#33d'];
const style = (data: F[]) => ({ version: 8, sources: {
  b: { type: 'geojson', maxzoom: 22, tolerance: 0, data: { type: 'FeatureCollection', features: data } },
  t: { type: 'geojson', maxzoom: 22, tolerance: 0, data: { type: 'Polygon', coordinates: [[[-1, -1], [1, -1], [1, 1], [-1, 1], [-1, -1]].map(([x, y]) => [HOME[0]! + x! * 0.001, HOME[1]! + y! * 0.001])] } },
}, layers: [
  { id: 'paper', type: 'background', paint: { 'background-color': '#fff' } },
  { id: 'below', type: 'fill', source: 't', paint: { 'fill-color': '#ddd' } },
  { id: 'areas', type: 'fill', source: 'b', filter: ['==', ['geometry-type'], 'Polygon'], paint: { 'fill-color': color, 'fill-opacity': 0.6 } },
  { id: 'lines', type: 'line', source: 'b', layout: { 'line-join': 'round', 'line-cap': 'round' }, paint: { 'line-width': ['+', 2, ['get', 'kind']], 'line-color': color } },
  { id: 'above', type: 'line', source: 't', paint: { 'line-width': 5, 'line-color': '#222' } },
] });

// Exercise the public declaration as well as the renderer protocol below.
async function checkSession() {
  const module = await WebAssembly.compileStreaming(fetch('/ml2drender_wasm.wasm'));
  const map = createBrowserSession({ wasm: module, execution: 'main', renderer: 'webgpu', queryable: true, loadGlyphs: loadParcelGlyphs });
  const base = style([]) as StyleSpecification;
  base.glyphs = '{fontstack}/{range}.pbf';
  base.sources.marks = { type: 'geojson', data: { type: 'FeatureCollection', features: [] } };
  base.sources.tiledLabel = { type: 'geojson', data: {
    type: 'Feature', id: 9, properties: {}, geometry: { type: 'Point', coordinates: HOME },
  } };
  const layout = { 'text-field': '101', 'text-font': ['sans'], 'text-size': 14 };
  base.layers.push(
    { id: 'marks', type: 'circle', source: 'marks', paint: { 'circle-radius': 6 } },
    { id: 'lower', type: 'symbol', source: 'tiledLabel', layout },
    { id: 'upper', type: 'symbol', source: 'marks', layout },
  );
  const marks = FeatureSet.from([{ type: 'Feature', id: 3, properties: {},
    geometry: { type: 'MultiPoint', coordinates: [forward(HOME), forward([HOME[0]! + .0004, HOME[1]!])] },
  }]);
  const print = await MapRenderer.init(base, { wasm: module, loadGlyphs: loadParcelGlyphs });
  const grid = { projjson: crs, tileMatrixSet: { origin: [-262144, 262144] as [number, number], extentAtZoom0: 524288 } };
  const view = { center: [HOME[0]!, HOME[1]!] as [number, number], zoom: 12, width: 512, height: 512 };
  let now = 0;
  const initial = FeatureSet.from(parcels(0).map(project));
  const moved = parcels(.0002).map(project).reduce((set, f) => set.update(f), initial);
  try {
    for (const set of [initial, moved, initial]) {
      const projectedBatches = { b: { projjson: crs, data: set.data }, marks: { projjson: crs, data: marks.data } };
      const applied = await map.submit({ style: base, crs: grid, view, projectedBatches });
      if (applied.status !== 'applied') throw new Error(JSON.stringify(applied));
      let frame = await map.render(now += 500);
      for (let i = 1; frame && (frame.isLoading || frame.needsRedraw) && i <= 10; i++) {
        await new Promise(resolve => setTimeout(resolve, 10));
        frame = await map.render(now += 500);
      }
      if (frame?.renderer !== 'webgpu') throw new Error(frame?.fallback ?? 'Missing WebGPU frame');
      const cpu = await print.projected(grid).renderView(view, { projectedBatches });
      const pixels = await frame.readImage();
      const delta = differ(pixels.data, cpu.data);
      if (frame.isLoading || frame.needsRedraw) throw new Error('Labels did not settle');
      if (delta.far >= 64) throw new Error('Browser session differs from CPU print ' + JSON.stringify(delta));
      if (!map.presentFrame(frame, () => {})) throw new Error('Could not present batch');
      const hits = await map.presented.getSnapshot()!.queryRenderedFeatures([207, 256]);
      if (!hits.features.some(f => f.id === COUNT + 1)) throw new Error('Missing parcel hit');
      const center = await map.presented.getSnapshot()!.queryRenderedFeatures([256, 256]);
      const layers = center.features.filter(f => f.id === 3 || f.id === 9).map(f => f.layer.id);
      if (layers.join(',') !== 'upper,marks') throw new Error('Unexpected point hits ' + layers);
    }
  } finally {
    map.dispose();
    print.dispose();
  }
}

export async function compare() {
  await checkSession();
  let all = Array.from({ length: COUNT }, (_, i) => shape(i));
  const view: View = { center: [0, 0], zoom: 0, width: 512, height: 512 };
  const batch = new Core(wasm, style([]), view), tiled = new Core(wasm, style(all), view);
  const base = batch.batch({ source: 'b', crs: JSON.stringify(crs), features: all.map(project) });
  // Fail after a page has already crossed the Wasm boundary. A retry must
  // leave the visible batch and its revision usable for the edit below.
  const interrupted = new Error('input interrupted');
  function* projected() {
    for (const feature of all) yield project(feature);
  }
  function* incomplete() {
    yield* projected();
    throw interrupted;
  }
  try {
    batch.batch({ source: 'b', crs: JSON.stringify(crs), features: incomplete() });
    throw new Error('Incomplete batch was accepted');
  } catch (error) {
    if (error !== interrupted) throw error;
  }
  const [e, t] = await Promise.all([0, 1].map(() => Executor.create(document.querySelector('canvas')!.cloneNode() as HTMLCanvasElement)));
  let revision = base;
  let beforeDrag: Uint8Array | undefined;
  const out = [];
  for (const [name, dx, unit, bearing, ratio] of [['first', 0, 1, 0, 1], ['pan', 31.7, 1, 0, 1], ['zoom', 31.7, 0.23, 0, 1], ['turn', 0, 0.7, 37, 1],
    ['dense', 0, 0.7, 37, 2], ['edit', 0, 0.7, 37, 2], ['drag', 0, 0.7, 37, 2], ['undo', 0, 0.7, 37, 2]] as const) {
    let fresh = tiled;
    if (name === 'edit') {
      const now = [shape(5), shape(COUNT), ...parcels(0)];
      revision = batch.batch({ source: 'b', base, upsert: now.map(project), remove: [7] });
      let stale = false;
      try { batch.batch({ source: 'b', base, remove: [5] }); }
      catch (error) { stale = String(error).includes('stale batch revision'); }
      if (!stale) throw new Error('An out-of-date edit was accepted');
      all = all.map(f => f.id === 5 ? now[0]! : f).filter(f => f.id !== 7).concat(now.slice(1));
      fresh = new Core(wasm, style(all), view);
    } else if (name === 'drag' || name === 'undo') {
      const pair = parcels(name === 'drag' ? 0.0002 : 0);
      revision = batch.batch({ source: 'b', base: revision, upsert: pair.map(project) });
      all = all.slice(0, -2).concat(pair);
      fresh = new Core(wasm, style(all), view);
    }
    const [x, y] = forward(HOME), half = 256 * unit;
    for (const core of [batch, fresh]) core.setProjectedView(crs, [x + dx - half, y - half, x + dx + half, y + half], { ...view, bearing, pixelRatio: ratio });
    const cpu = fresh.render();
    const direct = batch.render();
    if (name === 'edit') beforeDrag = direct.bytes;
    if (name === 'drag' || name === 'undo') {
      const unchanged = beforeDrag!.every((v, i) => v === direct.bytes[i]);
      if (unchanged !== (name === 'undo')) throw new Error(`Unexpected parcel pixels after ${name}`);
    }
    // The first queued frame contains all geometry. The immediate frame
    // needs those uploads even though the queued frame is never presented.
    if (name === 'first') e!.prepare(batch.gpuFrame());
    e!.presentFrom(batch);
    const drawn = await e!.pixels();
    for (let y = 8; y < view.height; y += 24) {
      for (let x = 8; x < view.width; x += 24) {
        const a = direct.hits.at(x, y), b = e!.hits(x, y);
        if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(`Ordered hits differ at ${name} (${x}, ${y})`);
      }
    }
    if (fresh !== tiled) {
      const rebuilt = new Core(wasm, style([]), view);
      rebuilt.batch({ source: 'b', crs: JSON.stringify(crs), features: projected() });
      rebuilt.setProjectedView(crs, [x + dx - half, y - half, x + dx + half, y + half], { ...view, bearing, pixelRatio: ratio });
      const rebuiltCpu = rebuilt.render();
      if (rebuiltCpu.bytes.length !== direct.bytes.length || rebuiltCpu.bytes.some((v, i) => v !== direct.bytes[i])) {
        throw new Error('Sparse CPU edit differs from a rebuilt batch');
      }
      rebuiltCpu.hits.free();
      const check = await Executor.create(document.querySelector('canvas')!.cloneNode() as HTMLCanvasElement);
      check.prepare(rebuilt.gpuFrame());
      check.present();
      const expected = await check.pixels();
      if (expected.length !== drawn.length || expected.some((v, i) => v !== drawn[i])) {
        throw new Error('Sparse edit differs from a rebuilt batch ' + JSON.stringify(differ(drawn, expected)));
      }
      check.destroy();
      rebuilt.free();
    }
    let baseline = null;
    if (fresh === tiled) {
      t!.prepare(tiled.gpuFrame());
      t!.present();
      baseline = differ(await t!.pixels(), cpu.bytes);
    }
    if (e!.skipped.length) throw new Error(JSON.stringify(e!.skipped));
    out.push({ name, uploaded: e!.uploaded, batch: differ(drawn, cpu.bytes), direct: differ(drawn, direct.bytes), tiled: baseline, skipped: e!.skipped });
    cpu.hits.free();
    direct.hits.free();
    if (fresh !== tiled) fresh.free();
  }
  e!.destroy();
  t!.destroy();
  batch.free();
  tiled.free();
  wasm.projection_free(projection);
  return out;
}

function differ(a: ArrayLike<number>, b: ArrayLike<number>) {
  if (!a.length || a.length !== b.length) throw new Error('Unexpected image dimensions');
  let [some, far, max, ink] = [0, 0, 0, 0];
  for (let i = 0; i < a.length; i += 4) {
    const d = Math.max(...[0, 1, 2].map(k => Math.abs(a[i + k]! - b[i + k]!)));
    if (d > 2) some++;
    if (d > 32) far++;
    if (b[i]! < 250 || b[i + 1]! < 250) ink++;
    max = Math.max(max, d);
  }
  return { some, far, max, ink };
}
(window as unknown as { compare: typeof compare }).compare = compare;
