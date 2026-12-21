// The scenario. It uses only GL JS's public API and does not know which renderer it runs on.
import type * as GL from 'maplibre-gl';

export interface Result {
  /** Milliseconds per step. */
  steps: Record<string, number>;
  /** What the test would assert on, equal in every mode. */
  features: number;
  hit: number;
  renderer: string;
}

const glUrl = '/gl/maplibre-gl.mjs';
const gl = await import(glUrl) as typeof GL;
const fadeDuration = Number(new URLSearchParams(location.search).get('fade'));

// The corner shared by the dense Berlin fixture tiles 14/8802..8803/5374..5375.
const n = 2 ** 14;
const center: [number, number] = [8803 / n * 360 - 180, Math.atan(Math.sinh(Math.PI * (1 - 2 * 5375 / n))) * 180 / Math.PI];

async function run(): Promise<Result> {
  const steps: Record<string, number> = {};
  const step = async (name: string, body: () => Promise<unknown>) => {
    const start = performance.now();
    await body();
    steps[name] = performance.now() - start;
  };
  let map!: GL.Map;
  const settle = async (change: () => unknown) => {
    const idle = map.once('idle');
    change();
    await idle;
  };
  await step('load', async () => {
    map = new gl.Map({container: 'map', style: fadeDuration ? '/style.json' : '/style-still.json', center, zoom: 14, fadeDuration, attributionControl: false});
    await map.once('idle');
  });
  await step('5 jumps', async () => {
    for (let i = 1; i <= 5; i++) {
      await settle(() => map.jumpTo({center: [center[0] + i * 0.001, center[1]], zoom: 14 + i * 0.2, bearing: i * 10}));
    }
  });
  await step('3 edits', async () => {
    await settle(() => map
      .addSource('pin', {type: 'geojson', data: {type: 'Feature', properties: {}, geometry: {type: 'Point', coordinates: center}}})
      .addLayer({id: 'pin', type: 'circle', source: 'pin', paint: {'circle-radius': 20, 'circle-color': 'red'}}));
    await settle(() => map.setPaintProperty('pin', 'circle-color', 'blue'));
    await settle(() => map.setLayoutProperty(map.getStyle().layers.find((l) => l.type === 'symbol')!.id, 'visibility', 'none'));
  });
  await step('1 s ease', () => settle(() => map.easeTo({center, zoom: 14, bearing: 0, duration: 1000, essential: true})));

  const context = map.getCanvas().getContext('webgl2');
  const info = context?.getExtension('WEBGL_debug_renderer_info');
  return {
    steps,
    features: map.queryRenderedFeatures().length,
    hit: map.queryRenderedFeatures(map.project(center), {layers: ['pin']}).length,
    renderer: info ? String(context!.getParameter(info.UNMASKED_RENDERER_WEBGL)) : 'none',
  };
}

/** Pixels where any channel differs by more than 32, between two PNG data URLs. */
async function differentPixels(a: string, b: string): Promise<number> {
  const [left, right] = await Promise.all([a, b].map(async (url) => {
    const bitmap = await createImageBitmap(await (await fetch(url)).blob());
    const context = new OffscreenCanvas(bitmap.width, bitmap.height).getContext('2d')!;
    context.drawImage(bitmap, 0, 0);
    return context.getImageData(0, 0, bitmap.width, bitmap.height).data;
  }));
  if (left.length !== right.length) throw new Error('screenshots differ in size');
  let count = 0;
  for (let i = 0; i < left.length; i += 4) {
    if ([0, 1, 2, 3].some((c) => Math.abs(left[i + c] - right[i + c]) > 32)) count++;
  }
  return count;
}

declare global {
  interface Window { bench: {run: typeof run; differentPixels: typeof differentPixels} }
}
window.bench = {run, differentPixels};
