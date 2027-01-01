import { MapRenderer } from '@src/index.ts';
import { renderGpuFrame } from '@src/wasm-backend.ts';
import { Executor } from '@gpu/executor.ts';

const canvas = new OffscreenCanvas(1, 1);
const send = (data: object, transfer: Transferable[] = []) => self.postMessage(data, { transfer });
const fail = (error: unknown) => send({ error: String(error) });
let gpu: Executor, renderer: MapRenderer, latest = false;
let seq = 0, scheduled = false, busy = false, next: Camera | undefined;
type Camera = { lng: number; lat: number; zoom: number; width: number; height: number; pixelRatio: number; at: number; ticket: number };
const pending = new Map<number, (bytes: Uint8Array | null) => void>();
const signal = new AbortController().signal;
function loadResource(url: string) {
  return new Promise<Uint8Array | null>(resolve => {
    pending.set(++seq, resolve);
    send({ url, id: seq });
  });
}
async function init(style: Parameters<typeof MapRenderer.init>[0], verify: boolean) {
  gpu = await Executor.create(canvas);
  gpu.lost.then(fail);
  const wasm = await WebAssembly.compileStreaming(fetch('/prototype.wasm'));
  renderer = await MapRenderer.init(style, { wasm, loadResource, cache: { ttlMs: Infinity }, memoryLimit: 512 << 20,
    localIdeographFontFamily: 'sans-serif', symbolFadeDuration: 180, overlapGlyphs: true,
    onInvalidate: () => send({ invalidate: true }), onError: fail });
  if (verify) {
    initialStyle = style;
    module = wasm;
    (renderer as any).backend.settings.queryable = true;
  }
  send({ initialized: true });
}

const channel = new MessageChannel();
channel.port1.onmessage = () => { scheduled = false; void draw().catch(fail); };
function schedule() {
  if (!next || busy || scheduled) return;
  if (!latest) return void draw().catch(fail);
  scheduled = true;
  channel.port2.postMessage(null);
}

const clock = () => performance.timeOrigin + performance.now();
async function draw() {
  if (!next || busy) return;
  busy = true;
  const camera = next;
  next = undefined;
  const { lng, lat, zoom, width, height, pixelRatio } = camera;
  const start = clock();
  lastView = { center: [lng, lat], zoom, width, height, pixelRatio };
  const { bytes, loading } = await renderer[renderGpuFrame](lastView, signal);
  const built = clock();
  gpu.prepare({ bytes });
  gpu.present();
  if (gpu.skipped.length) throw new Error(JSON.stringify(gpu.skipped));
  const submitted = clock();
  const bitmap = canvas.transferToImageBitmap();
  const id = ++seq;
  const done = gpu.idle();
  send({ id, camera, loading, fading: gpu.pending, bitmap, start, built, submitted, sent: clock(), bytes: gpu.uploaded }, [bitmap]);
  done.then(() => send({ id, done: clock() }), fail);
  busy = false;
  schedule();
}

self.onmessage = ({ data }) => {
  if (data.check) { void check().catch(fail); return; }
  if (data.style) {
    latest = data.latest;
    void init(data.style, data.verify).catch(fail);
  } else if (data.camera) {
    next = data.camera;
    schedule();
  } else {
    pending.get(data.id)!(data.bytes);
    pending.delete(data.id);
  }
};

// Outside the timing runs, compare a settled redraw with a fresh renderer at the same camera.
import { Hits } from '@gpu/core.ts';

let lastView: Parameters<MapRenderer[typeof renderGpuFrame]>[0];
let initialStyle: Parameters<typeof MapRenderer.init>[0];
let module: WebAssembly.Module;
async function read(map: MapRenderer, executor: Executor) {
  const { bytes, loading } = await map[renderGpuFrame](lastView, signal);
  const { wasm, core } = (map as any).backend;
  const id = wasm.renderer_take_feature_index(core.handle);
  if (!id) throw Error('No feature index');
  executor.prepare({ bytes, hits: new Hits(wasm, id) });
  executor.present();
  if (loading || executor.pending || executor.skipped.length) throw Error('Incomplete checkpoint');
  const rgba = await executor.pixels();
  const hits = [];
  for (let y = 22; y < 844; y += 40) {
    for (let x = 15; x < 390; x += 40) hits.push(executor.hits(x, y));
  }
  return { rgba, hits };
}
async function check() {
  const fresh = await MapRenderer.init(initialStyle, { wasm: module, loadResource, memoryLimit: 512 << 20,
    localIdeographFontFamily: 'sans-serif', overlapGlyphs: true });
  const target = await Executor.create(new OffscreenCanvas(1, 1));
  try {
    (fresh as any).backend.settings.queryable = true;
    const a = await read(renderer, gpu), b = await read(fresh, target);
    if (a.rgba.length !== 780 * 1688 * 4 || b.rgba.length !== a.rgba.length) throw Error('Wrong image size');
    let pixels = 0, max = 0, overOne = 0;
    for (let i = 0; i < a.rgba.length; i += 4) {
      let d = 0;
      for (let j = i; j < i + 4; j++) d = Math.max(d, Math.abs(a.rgba[j] - b.rgba[j]));
      if (d) pixels++;
      if (d > 1) overOne++;
      max = Math.max(max, d);
    }
    const different = a.hits.filter((ids, i) => JSON.stringify(ids) !== JSON.stringify(b.hits[i])).length;
    const nonempty = a.hits.filter(ids => ids.length).length;
    send({ check: { zoom: lastView.zoom, pixels, max, overOne, different, nonempty } });
  } finally {
    target.destroy();
    fresh.dispose();
  }
}
