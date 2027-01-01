// Bundled and served by run.ts. Shows one map with either library over a simulated network.
import { createBrowserMap } from '@src/browser-entry.ts';
import type { StyleSpecification } from '@src/index.ts';
import type * as GlJs from 'maplibre-gl';

const query = new URLSearchParams(location.search);
const number = (name: string) => Number(query.get(name));
const width = number('width'), height = number('height'), rtt = number('rtt'), mbps = number('mbps'), lng = number('lng'), lat = number('lat');
const engineName = query.get('engine')!, labels = query.has('labels');
const ZOOM = 14, FRAME = 1000 / 60, QUIET_MS = 500;
const STYLE = 'https://tiles.openfreemap.org/styles/liberty';

// Every recorded response, so that only the simulated network delays them.
type File = { bytes: Uint8Array<ArrayBuffer> | null; wire: number };
const bundle = await (await fetch('/bundle')).arrayBuffer();
const headerLength = new DataView(bundle).getUint32(0, true);
const header: [url: string, offset: number, length: number, wire: number][] =
  JSON.parse(new TextDecoder().decode(new Uint8Array(bundle, 4, headerLength)));
const files = new Map<string, File>(header.map(([url, offset, length, wire]) =>
  [url, { bytes: offset < 0 ? null : new Uint8Array(bundle, 4 + headerLength + offset, length), wire }]));
const unrecorded: string[] = [];
async function file(url: string): Promise<File> {
  const found = files.get(url);
  if (found) return found;
  unrecorded.push(url);
  const response = await fetch('/record?' + new URLSearchParams({ url }));
  if (!response.ok) throw new Error(`Could not record ${url}`);
  const wire = Number(response.headers.get('x-wire'));
  const recorded = { bytes: response.status === 204 ? null : new Uint8Array(await response.arrayBuffer()), wire };
  files.set(url, recorded);
  return recorded;
}

/** One warm connection: each response waits a round trip, then for its turn on the shared bandwidth. */
const network = { requests: 0, bytes: 0, active: 0, free: 0 };
async function load(url: string, signal?: AbortSignal) {
  network.active++;
  try {
    const { bytes, wire } = await file(url);
    network.requests++;
    network.bytes += wire;
    network.free = Math.max(performance.now() + rtt, network.free) + wire * 8 / (mbps * 1000);
    await new Promise(resolve => setTimeout(resolve, Math.max(0, network.free - performance.now())));
    signal?.throwIfAborted();
    return bytes && bytes.slice();
  } finally {
    network.active--;
  }
}

const style: StyleSpecification = JSON.parse(new TextDecoder().decode((await file(STYLE)).bytes!));
// ml2drender skips 3D buildings, so neither library draws them.
style.layers = style.layers.filter(layer => layer.type !== 'fill-extrusion');
const symbolLayers = style.layers.filter(layer => layer.type === 'symbol').map(layer => layer.id);
const container = document.querySelector<HTMLElement>('#map')!;

type Seen = { lng: number; zoom: number };
interface Engine {
  canvas: HTMLCanvasElement;
  /** Whether everything for the current view has been drawn. */
  loaded(): boolean;
  zoomTo(zoom: number): void;
  labels(): Promise<readonly { layer: { id: string }; id?: unknown; properties: unknown }[]>;
  /** Resolves when the GPU has finished the last frame. */
  drawn(): Promise<void>;
}
type Start = (frame: (seen: Seen) => void) => Engine;

async function prepare(): Promise<{ start: Start; renderer?: string }> {
  if (engineName !== 'maplibre') return { start(frame) {
    const canvas = container.appendChild(document.createElement('canvas'));
    canvas.style.cssText = 'display:block;width:100%;height:100%';
    const map = createBrowserMap({
      canvas, style, center: [lng, lat], zoom: ZOOM, inertia: false, queryable: labels, loadResource: load,
      execution: engineName === 'ml2drender-main' ? 'main' : 'worker', onError: fail,
    });
    const { presented } = map.session;
    presented.subscribe(shown => { if (shown) frame({ lng: shown.view.center[0], zoom: shown.view.zoom }); });
    return {
      canvas,
      loaded: () => presented.getSnapshot()?.isLoading === false,
      zoomTo(zoom) { map.update({ zoom }); },
      labels: async () => (await presented.getSnapshot()!.queryRenderedFeatures(undefined, { layers: symbolLayers })).features,
      drawn: () => Promise.resolve(),
    };
  } };
  const url = '/gl/maplibre-gl.mjs';
  const gl: typeof GlJs = await import(/* @vite-ignore */ url);
  gl.addProtocol('sim', async ({ url, type }, { signal }) => {
    const bytes = await load(url.slice('sim://'.length), signal);
    if (type === 'json') return { data: JSON.parse(new TextDecoder().decode(bytes!)) };
    // GL JS takes a missing tile or glyph range as an empty one when it gets no bytes.
    return { data: bytes?.buffer ?? new ArrayBuffer(0) };
  });
  const probe = document.createElement('canvas').getContext('webgl2');
  const info = probe?.getExtension('WEBGL_debug_renderer_info');
  const renderer = info ? String(probe!.getParameter(info.UNMASKED_RENDERER_WEBGL)) : undefined;
  probe?.getExtension('WEBGL_lose_context')?.loseContext();
  return { renderer, start(frame) {
    const map = new gl.Map({
      container, style: structuredClone(style) as GlJs.StyleSpecification, center: [lng, lat], zoom: ZOOM, attributionControl: false,
      transformRequest: url => ({ url: /^https?:/.test(url) ? 'sim://' + url : url }),
    });
    map.on('error', ({ error }) => { fail(error); });
    map.on('render', () => { frame({ lng: map.getCenter().lng, zoom: map.getZoom() }); });
    const context = map.getCanvas().getContext('webgl2')!;
    return {
      canvas: map.getCanvas(),
      loaded: () => map.loaded() && !map.isMoving(),
      zoomTo(zoom) { map.jumpTo({ zoom }); },
      labels: async () => map.queryRenderedFeatures({ layers: symbolLayers }),
      async drawn() {
        const fence = context.fenceSync(context.SYNC_GPU_COMMANDS_COMPLETE, 0)!;
        context.flush();
        while (context.clientWaitSync(fence, 0, 0) === context.TIMEOUT_EXPIRED) await new Promise(resolve => setTimeout(resolve));
        context.deleteSync(fence);
      },
    };
  } };
}
let failure: unknown;
function fail(error: unknown) { failure ??= error; }
const { start, renderer } = await prepare();

/** Every fourth pixel in both directions, taken before the browser clears the canvas. */
const snapshot = (canvas: HTMLCanvasElement) => createImageBitmap(canvas, {
  resizeWidth: Math.round(canvas.width / 4), resizeHeight: Math.round(canvas.height / 4), resizeQuality: 'pixelated',
});
const reader = new OffscreenCanvas(1, 1).getContext('2d', { willReadFrequently: true })!;
/** Anything transparent shows the background of the map. A size different from the final one is stretched to it. */
function pixels(image: ImageBitmap | null, width: number, height: number) {
  reader.canvas.width = width;
  reader.canvas.height = height;
  reader.imageSmoothingEnabled = false;
  const background = style.layers[0];
  reader.fillStyle = String(background.type === 'background' && background.paint?.['background-color']);
  reader.fillRect(0, 0, width, height);
  if (image) reader.drawImage(image, 0, 0, width, height);
  return reader.getImageData(0, 0, width, height).data;
}
function difference(a: Uint8ClampedArray, b: Uint8ClampedArray) {
  let sum = 0, largest = 0;
  for (let i = 0; i < a.length; i++) {
    const d = Math.abs(a[i] - b[i]);
    sum += d;
    if (d > largest) largest = d;
  }
  return { sum, largest };
}

let last: Seen = { lng, zoom: ZOOM };
let engine: Engine, lastFrame = 0, capture = false;
/** `script` is when the library was done, `ready` when the GPU was too. */
type Frame = { script: number; ready: Promise<number>; seen: Seen; image?: Promise<ImageBitmap> };
let frames: Frame[] = [];
const labelFrames: Set<string>[] = [];
let querying = Promise.resolve();
function onFrame(seen: Seen) {
  const script = performance.now();
  lastFrame = script;
  last = seen;
  const image = capture ? snapshot(engine.canvas) : undefined;
  frames.push({ script, seen, image, ready: engine.drawn().then(() => performance.now()) });
  if (labels) querying = engine.labels().then(found => {
    labelFrames.push(new Set(found.map(({ layer, id, properties }) => JSON.stringify([layer.id, id, properties]))));
  }, () => { /* A newer frame replaced this one. */ });
}
/** Wait until the map is loaded and has not drawn for a while. */
async function quiet() {
  for (const limit = performance.now() + 30_000; ;) {
    await new Promise(resolve => setTimeout(resolve, 50));
    if (failure) throw failure;
    if (performance.now() > limit) throw new Error(`The map did not settle: ${network.active} downloads, loaded ${engine.loaded()}, last frame ${Math.round(performance.now() - lastFrame)} ms ago`);
    if (!network.active && engine.loaded() && performance.now() - lastFrame > QUIET_MS) return;
  }
}

// Refreshes that the main thread missed.
let blocked = 0, previous = performance.now();
requestAnimationFrame(function tick() {
  const now = performance.now();
  // A gap within half a frame of the interval is jitter.
  if (now - previous > FRAME * 1.5) blocked += now - previous - FRAME;
  previous = now;
  requestAnimationFrame(tick);
});

/** When the picture first equals the final one and stays so, and what was missing before. */
async function judge(from: number) {
  const images = await Promise.all(frames.filter(({ image }) => image).map(async ({ ready, image }) => ({ at: await ready - from, image: await image! })));
  const last = images.at(-1)!.image, read = (image: ImageBitmap | null) => pixels(image, last.width, last.height);
  const empty = read(null), final = read(last), range = difference(empty, final).sum;
  let speedIndex = 0, shown = 0, missing = 1, complete: number | undefined, firstMapPaint: number | undefined;
  for (const { at, image } of images) {
    const now = read(image), left = difference(now, final);
    speedIndex += (at - shown) * missing;
    if (left.sum) complete = undefined;
    else complete ??= at;
    if (firstMapPaint === undefined && difference(now, empty).largest > 8) firstMapPaint = at;
    missing = Math.min(1, left.sum / range);
    shown = at;
    image.close();
  }
  return { firstMapPaint: firstMapPaint!, speedIndex, complete: complete! };
}

type Input = { at: number; x: number };
let inputs: Input[] = [], inputStart = 0, released = 0, mode: 'drag' | 'zoom' | undefined, zoomFrom = 0, zoomBy = 0, before: Seen;
addEventListener('pointermove', event => {
  if (!mode || released) return;
  for (const { timeStamp, clientX } of event.getCoalescedEvents()) inputs.push({ at: timeStamp, x: inputStart - clientX });
  if (mode === 'zoom') engine.zoomTo(zoomFrom + zoomBy * inputs.at(-1)!.x / 600);
}, true);
addEventListener('pointerup', event => {
  if (!mode) return;
  released = event.timeStamp;
  capture = true;
}, true);

const percentile = (values: number[], p: number) => values.toSorted((a, b) => a - b)[Math.ceil(values.length * p) - 1];
const api = {
  renderer,
  busy() {
    const start = performance.now();
    for (let i = 0, x = 1; i < 1e7; i++) x = x * 16807 % 2147483647;
    return performance.now() - start;
  },
  async load() {
    capture = !labels;
    blocked = 0;
    const origin = performance.now();
    engine = start(onFrame);
    await quiet();
    capture = false;
    if (labels) {
      await querying;
      const all = new Set<string>(), withdrawn = new Set<string>();
      let visible = new Set<string>();
      for (const now of labelFrames) {
        for (const key of visible) if (!now.has(key)) withdrawn.add(key);
        for (const key of now) all.add(key);
        visible = now;
      }
      return { shown: all.size, withdrawn: withdrawn.size, final: visible.size, unrecorded: unrecorded.length };
    }
    const count = frames.length;
    return { ...await judge(origin), blocked, frames: count, requests: network.requests, megabytes: network.bytes / 1e6 };
  },
  /** The runner moves the mouse 600 px to the left. In a zoom it only sets the pace. */
  begin(next: 'drag' | 'zoom', x: number, by = 0) {
    frames = []; inputs = [];
    mode = next; inputStart = x; released = 0; blocked = 0;
    before = last;
    zoomFrom = before.zoom; zoomBy = by;
  },
  async finish() {
    const pace = blocked, moving = frames.length;
    await quiet();
    capture = false;
    const travel = ({ seen }: { seen: Seen }) => mode === 'drag'
      ? (seen.lng - before.lng) * 512 * 2 ** seen.zoom / 360 : (seen.zoom - before.zoom) / zoomBy * 600;
    const target = inputs.at(-1)!.x, end = travel(frames.at(-1)!);
    if (Math.abs(end - target) > 1.5) throw new Error(`The map moved ${end} px instead of ${target}`);
    // The rest is rounding to whole pixels.
    const offset = target - end, response: number[] = [], gpu: number[] = [], positions = new Set<number>();
    for (const frame of frames) {
      const ready = await frame.ready;
      gpu.push(ready - frame.script);
      if (ready <= released) positions.add(Math.round(travel(frame)));
      while (response.length < inputs.length && travel(frame) + offset >= inputs[response.length].x - 0.6) {
        response.push(ready - inputs[response.length].at);
      }
    }
    if (response.length !== inputs.length) throw new Error(`${inputs.length - response.length} inputs were never shown`);
    // Without another frame, the picture was already complete.
    const complete = frames.some(({ image }) => image) ? (await judge(released)).complete : 0;
    mode = undefined;
    return {
      p50: percentile(response, 0.5), p95: percentile(response, 0.95), inputs: inputs.length, positions: positions.size, frames: moving,
      blocked: pace, gpu: percentile(gpu, 0.95), settled: Math.max(0, complete),
    };
  },
  unrecorded: () => unrecorded,
};
declare global { interface Window { api: typeof api } }
window.api = api;
