// Page of measure-browser-map.mjs.
import { createBrowserMap } from '../../../packages/ml2drender/src/browser-entry.ts';
import { features, middle, MIDDLE, type Parcel, style as parcels, view } from '../src/scene.ts';

const wait = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));
const at = (times: number[], q: number) => +times.sort((a, b) => a - b)[Math.min(times.length - 1, Math.floor(times.length * q))]!.toFixed(1);

/** Parcels all over the world between 70 degrees south and north. */
function cell(i: number, count: number, wide = 1): Parcel {
  const columns = Math.ceil(Math.sqrt(count * 2.5)), rows = Math.ceil(count / columns);
  const [w, h] = [360 / columns, 140 / rows];
  const [x, y] = [(i % columns) * w - 180, Math.floor(i / columns) * h - 70];
  return { type: 'Feature', id: 100 + i, properties: { key: 0 }, geometry: { type: 'Polygon',
    coordinates: [[[x, y], [x + w * 0.8 * wide, y + h * 0.1], [x + w * 0.7, y + h * 0.8], [x, y + h * 0.6], [x, y]]] } };
}
const world = (count: number) => Array.from({ length: count }, (_, i) => cell(i, count));

/** Open a map that fills the window, then pan, zoom or edit it once per presented frame. */
async function measure(renderer: 'cpu' | 'webgpu', scene: string, count: number, repeats: number) {
  document.body.replaceChildren();
  const canvas = document.createElement('canvas');
  canvas.style.cssText = 'position:fixed;inset:0;width:100vw;height:100vh';
  document.body.append(canvas);
  const globe = scene === 'globe', own = globe || scene === 'parcels';
  const all = globe ? world(count) : features(count);
  const index = globe ? all.length >> 1 : all.findIndex(f => f.id === MIDDLE);
  const fixture = { ...parcels(all, false, 'both'), ...(globe && { projection: { type: 'globe' } }) };
  const edited = (x: number) => {
    const next = [...all];
    next[index] = globe ? cell(index, count, x / 400) : middle(x, 300);
    return { ...fixture, sources: { parcels: { type: 'geojson', data: { type: 'FeatureCollection', features: next } } } } as never;
  };
  const style = own ? fixture as never : await (await fetch(scene)).json();
  const camera = globe ? { center: [0, 0] as [number, number], zoom: 2.2 } : own ? { center: view().center, zoom: 12 } : { center: [139.7595, 35.6828] as [number, number], zoom: 14 };
  const errors: string[] = [];
  const started = performance.now();
  const map = createBrowserMap({ canvas, renderer, style, ...camera, immutable: true, queryable: true, onError: e => errors.push(String(e)) });
  const { presented } = map.session;
  const until = async (accept: () => unknown) => { while (!accept()) { if (performance.now() - started > 50_000) throw new Error('timeout ' + errors); await wait(4); } };
  await until(() => presented.getSnapshot());
  const first = performance.now() - started;
  await until(() => !presented.getSnapshot()!.isLoading);
  const loaded = performance.now() - started;
  await wait(500);
  let longest = 0;
  const observer = new PerformanceObserver(list => { for (const e of list.getEntries()) longest = Math.max(longest, e.duration); });
  observer.observe({ type: 'longtask' });
  const pixel = new OffscreenCanvas(1, 1).getContext('2d', { willReadFrequently: true })!;
  /** `complete` also waits until the GPU has drawn the frame, by reading a pixel of it. */
  const run = async (change: (i: number) => void, complete = false) => {
    const times: number[] = [];
    for (let i = 0; i < repeats; i++) {
      const before = presented.getSnapshot()!.sequence;
      const start = performance.now();
      change(i);
      await new Promise<void>((resolve, reject) => {
        setTimeout(reject, 5000, new Error(`No frame after change ${i} `+ errors));
        const stop = presented.subscribe(now => { if (now && now.sequence > before) queueMicrotask(() => { stop(); resolve(); }); });
      });
      if (complete) {
        pixel.drawImage(canvas, 0, 0, 1, 1, 0, 0, 1, 1);
        pixel.getImageData(0, 0, 1, 1);
      }
      times.push(performance.now() - start);
      await new Promise(requestAnimationFrame);
    }
    const first = +times[0]!.toFixed(1);
    return { first, median: at(times, 0.5), p95: at(times, 0.95) };
  };
  const [lng, lat] = camera.center;
  const panTo = (i: number) => map.update({ center: [lng + (i + 1) * (globe ? 0.05 : 2e-5), lat] });
  const pan = await run(panTo), panComplete = await run(panTo, true);
  const zoom = await run(i => map.update({ center: [lng, lat], zoom: camera.zoom + (i % 40 + 1) * 0.02 }));
  map.update({ zoom: camera.zoom });
  await wait(300);
  const editTo = (i: number) => map.update({ style: edited(300 + i % 50) });
  const edit = own ? await run(editTo) : undefined;
  const editComplete = own ? await run(editTo, true) : undefined;
  // One change for each display refresh, as during a drag.
  let frames = 0;
  const stop = presented.subscribe(() => { frames++; });
  const from = performance.now();
  for (let i = 0; performance.now() - from < 2000; i++) {
    if (own) editTo(i);
    else panTo(i % 200);
    await new Promise(requestAnimationFrame);
  }
  const perSecond = Math.round(frames / (performance.now() - from) * 1000);
  stop();
  const { renderer: drawn, fallback } = presented.getSnapshot()!;
  observer.disconnect();
  const result = { renderer: drawn, fallback, size: [canvas.width, canvas.height], first: Math.round(first), loaded: Math.round(loaded), pan, panComplete, zoom, edit, editComplete, perSecond, longest: Math.round(longest), errors };
  return { result, dispose: () => map.dispose() };
}
let last: { dispose(): void } | undefined;
const run = async (...args: Parameters<typeof measure>) => {
  last?.dispose();
  const { result, dispose } = await measure(...args);
  last = { dispose };
  return result;
};
export type Measure = typeof run;
Object.assign(window, { measure: run });
