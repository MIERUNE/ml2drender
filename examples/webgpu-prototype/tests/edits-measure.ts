// Page of measure-edits.mjs.
import { createBrowserMap } from '../../../packages/ml2drender/src/browser-entry.ts';
import { features, style as parcels, toLngLat, view, type Parcel } from '../src/scene.ts';

const wait = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));
const at = (times: number[], q: number) => +times.sort((a, b) => a - b)[Math.min(times.length - 1, Math.floor(times.length * q))]!.toFixed(1);
/** Degrees in a CSS pixel. */
const PX = toLngLat(1, 0)[0] - toLngLat(0, 0)[0];

const shift = (f: Parcel, dx: number): Parcel =>
  ({ ...f, geometry: { ...f.geometry, coordinates: f.geometry.coordinates.map(ring => ring.map(([x, y]) => [x + dx * PX, y])) } });
const square = (i: number): Parcel => {
  const [x, y] = [200 + i * 7 % 100, 200 + i * 3 % 90];
  const ring = [[x, y], [x + 30, y], [x + 30, y + 30], [x, y + 30], [x, y]].map(([x, y]) => toLngLat(x!, y!));
  return { type: 'Feature', id: 1e6 + i, properties: { key: 0 }, geometry: { type: 'Polygon', coordinates: [ring] } };
};

/** Milliseconds from `map.update()` until the page has issued the drawing of the frame, for each kind of edit. */
async function measure(count: number, labels: boolean, repeats: number) {
  const canvas = document.createElement('canvas');
  canvas.style.cssText = 'position:fixed;inset:0;width:100vw;height:100vh';
  document.body.replaceChildren(canvas);
  const all = features(count);
  const base = parcels(all, false, 'both');
  const highlight = {
    id: 'highlight', type: 'fill', source: 'parcels',
    paint: { 'fill-color': '#f0f', 'fill-opacity': ['case', ['boolean', ['feature-state', 'on'], false], 0.8, 0] },
  };
  // The browser draws these glyphs itself, so that nothing is downloaded.
  const names = {
    id: 'names', type: 'symbol', source: 'parcels',
    layout: { 'text-field': ['concat', '地', ['to-string', ['id']]], 'text-size': 12, 'text-font': ['none'] },
  };
  const styled = (now: Parcel[]) => ({
    ...base, transition: { duration: 0 }, glyphs: 'https://example.test/{fontstack}/{range}',
    sources: { parcels: { type: 'geojson', data: { type: 'FeatureCollection', features: now } } },
    layers: [...base.layers, highlight, ...(labels ? [names] : [])],
  }) as never;
  const errors: string[] = [];
  const map = createBrowserMap({
    canvas, renderer: 'webgpu', style: styled(all), center: view().center, zoom: 12,
    immutable: true, queryable: true, loadResource: async () => null, onError: e => errors.push(String(e)),
  });
  const { presented } = map.session;
  while (!presented.getSnapshot() || presented.getSnapshot()!.isLoading) await wait(10);
  await wait(800);

  const [west, north] = toLngLat(-300, -100), [east, south] = toLngLat(800, 600);
  const visible = all.flatMap((f, i) => {
    const [x, y] = f.geometry.coordinates[0]![0]!;
    return x > west && x < east && y < north && y > south ? [i] : [];
  });
  let now = all;
  const show = (next: Parcel[]) => { now = next; map.update({ style: styled(next) }); };
  const move = (n: number) => {
    const moved = new Set(visible.slice(0, n));
    return (i: number) => show(all.map((f, j) => moved.has(j) ? shift(f, i % 20 + 1) : f));
  };
  const on = (rows: number[]) => map.update({ featureState: rows.map(j => ({ source: 'parcels', id: all[j]!.id, state: { on: true } })) });
  const edits: Record<string, (i: number) => void> = {
    'Move 1': move(1), 'Move 10': move(10), 'Move 100': move(100), 'Move 1,000': move(1000),
    'Add 1': i => show([...now, square(i)]),
    'Remove 1': i => { const row = all[visible[50 + i]!]; show(now.filter(f => f !== row)); },
    'Change a property of 1': i => { const row = visible[3]; show(all.map((f, j) => j === row ? { ...f, properties: { key: i + 1 } } : f)); },
    'Highlight 1': i => on([visible[i]!]),
    'Highlight 100': i => on(visible.slice(i, i + 100)),
  };
  const result: Record<string, [median: number, p95: number]> = {};
  for (const [name, edit] of Object.entries(edits)) {
    const times: number[] = [];
    for (let i = 0; i < repeats; i++) {
      const before = presented.getSnapshot()!.sequence;
      const start = performance.now();
      edit(i);
      await new Promise<void>((resolve, reject) => {
        setTimeout(reject, 5000, new Error(`No frame after ${name} ${errors}`));
        const stop = presented.subscribe(shown => { if (shown && shown.sequence > before) queueMicrotask(() => { stop(); resolve(); }); });
      });
      times.push(performance.now() - start);
      await wait(15);
    }
    result[name] = [at(times, 0.5), at(times, 0.95)];
    now = all;
    map.update({ style: styled(all), featureState: [] });
    await wait(500);
  }
  const { renderer, fallback } = presented.getSnapshot()!;
  map.dispose();
  return { renderer, fallback, visible: visible.length, errors, result };
}
export type Measure = typeof measure;
Object.assign(window, { measure });
