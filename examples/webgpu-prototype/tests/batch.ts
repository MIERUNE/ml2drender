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

export async function compare() {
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
  const out = [];
  for (const [name, dx, unit, bearing, ratio] of [['first', 0, 1, 0, 1], ['pan', 31.7, 1, 0, 1], ['zoom', 31.7, 0.23, 0, 1], ['turn', 0, 0.7, 37, 1],
    ['dense', 0, 0.7, 37, 2], ['edit', 0, 0.7, 37, 2]] as const) {
    let fresh = tiled;
    if (name === 'edit') {
      const now = [shape(5), shape(COUNT)];
      batch.batch({ source: 'b', base, upsert: now.map(project), remove: [7] });
      let stale = false;
      try { batch.batch({ source: 'b', base, remove: [5] }); }
      catch (error) { stale = String(error).includes('stale batch revision'); }
      if (!stale) throw new Error('An out-of-date edit was accepted');
      all = all.map(f => f.id === 5 ? now[0]! : f).filter(f => f.id !== 7).concat(now[1]!);
      fresh = new Core(wasm, style(all), view);
    }
    const [x, y] = forward(HOME), half = 256 * unit;
    for (const core of [batch, fresh]) core.setProjectedView(crs, [x + dx - half, y - half, x + dx + half, y + half], { ...view, bearing, pixelRatio: ratio });
    const cpu = fresh.render();
    // The first queued frame contains all geometry. The immediate frame
    // needs those uploads even though the queued frame is never presented.
    if (name === 'first') e!.prepare(batch.gpuFrame());
    e!.presentFrom(batch);
    const drawn = await e!.pixels();
    if (name === 'edit') {
      const rebuilt = new Core(wasm, style([]), view);
      rebuilt.batch({ source: 'b', crs: JSON.stringify(crs), features: projected() });
      rebuilt.setProjectedView(crs, [x + dx - half, y - half, x + dx + half, y + half], { ...view, bearing, pixelRatio: ratio });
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
    out.push({ name, uploaded: e!.uploaded, batch: differ(drawn, cpu.bytes), tiled: baseline, skipped: e!.skipped });
    cpu.hits.free();
    if (fresh !== tiled) fresh.free();
  }
  e!.destroy();
  t!.destroy();
  batch.free();
  tiled.free();
  wasm.projection_free(projection);
  return out;
}

function differ(a: Uint8Array, b: Uint8Array) {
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
