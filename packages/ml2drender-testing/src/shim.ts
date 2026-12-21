// Runs MapLibre GL JS without WebGL. The map gets a WebGL2 context that does nothing, and ml2drender
// can paint the same canvas once the map has settled. GL JS still does everything else: the camera,
// tiles, events and feature queries.
//
// Experiment for the CI measurement in bench/. It does not forward runtime images, feature state,
// global state, `transformRequest` or custom protocols, and does not detect layers it cannot draw.
import type {Map as GLMap} from 'maplibre-gl';

/** `none` draws nothing. `settled` draws with ml2drender when the map stops moving and has loaded. */
export type Mode = 'none' | 'settled';

export interface Stats {
  draws: number;
  drawMs: number;
  errors: string[];
}

/** The parts of the map this relies on that are not public API. */
interface Internals {
  painter: {render(...args: unknown[]): void};
}

interface Wasm {
  memory: WebAssembly.Memory;
  alloc(len: number): number;
  dealloc(ptr: number, len: number): void;
  out_ptr(): number;
  out_len(): number;
  renderer_new(ptr: number, len: number, ...view: number[]): number;
  renderer_set_style(handle: number, ptr: number, len: number): number;
  renderer_set_view(handle: number, ...view: number[]): void;
  renderer_needs(handle: number): number;
  renderer_provide(handle: number, url: number, urlLen: number, data: number, dataLen: number, found: number): void;
  renderer_render(handle: number, oldest: number): number;
  renderer_free(handle: number): void;
}

/** Call before the page creates a map. Every map created afterwards is taken over. */
export function install(mode: Mode, wasmUrl: string, stats: Stats): void {
  const contexts = new WeakSet<object>();
  const getContext = HTMLCanvasElement.prototype.getContext as (this: HTMLCanvasElement, type: string, attributes?: unknown) => unknown;
  HTMLCanvasElement.prototype.getContext = function (this: HTMLCanvasElement, type: string, attributes?: unknown) {
    if (type !== 'webgl2' || !this.classList.contains('maplibregl-canvas')) return getContext.call(this, type, attributes);
    const context = nullContext(this, attributes);
    contexts.add(context);
    return context;
  } as typeof HTMLCanvasElement.prototype.getContext;
  if (mode === 'none') return;

  // The Map constructor assigns `this.painter`. Nothing else leads from the page to a map
  // the app does not expose.
  Object.defineProperty(Object.prototype, 'painter', {
    configurable: true,
    get() { return undefined; },
    set(this: object, value: {context?: {gl?: object}} | undefined) {
      Object.defineProperty(this, 'painter', {value, writable: true, configurable: true, enumerable: true});
      const gl = value?.context?.gl;
      if (gl && contexts.has(gl) && 'getCanvas' in this) paintSettled(this as unknown as GLMap & Internals, wasmUrl, stats);
    },
  });
}

/** A WebGL2 context whose calls do nothing. It reports itself lost, so GL JS skips drawing and compiling shaders. */
function nullContext(canvas: HTMLCanvasElement, attributes: unknown): object {
  const constants = WebGL2RenderingContext as unknown as Record<string, unknown>;
  const members: Record<string, unknown> = {
    canvas,
    isContextLost: () => true,
    getExtension: () => null,
    getContextAttributes: () => attributes,
    getParameter: (name: number) => name === WebGL2RenderingContext.MAX_TEXTURE_SIZE ? 16384 : 0,
  };
  return new Proxy(members, {
    get(target, key) {
      if (key === 'drawingBufferWidth') return canvas.width;
      if (key === 'drawingBufferHeight') return canvas.height;
      if (typeof key !== 'string') return undefined;
      if (key in constants) return constants[key];
      return target[key] ??= key.startsWith('create') ? () => ({}) : () => undefined;
    },
  });
}

let compiled: Promise<WebAssembly.Module> | undefined;
const encoder = new TextEncoder();
const decoder = new TextDecoder();

function paintSettled(map: GLMap & Internals, wasmUrl: string, stats: Stats): void {
  let wasm: Wasm | undefined;
  let handle = 0;
  let style = '';
  let drawn = '';
  /** What the canvas shows is out of date. GL JS must not report `load` or `idle` yet. */
  let pending = true;
  let removed = false;
  const requested = new Set<string>();

  const fail = (error: unknown) => {
    stats.errors.push(String(error));
    console.error('ml2drender:', error);
  };
  const withBytes = <T>(w: Wasm, bytes: Uint8Array, call: (ptr: number, len: number) => T): T => {
    const ptr = w.alloc(bytes.length);
    new Uint8Array(w.memory.buffer, ptr, bytes.length).set(bytes);
    try { return call(ptr, bytes.length); } finally { w.dealloc(ptr, bytes.length); }
  };
  const output = (w: Wasm) => new Uint8Array(w.memory.buffer, w.out_ptr(), w.out_len()).slice();
  const request = async (w: Wasm, url: string) => {
    requested.add(url);
    try {
      const response = await fetch(url);
      if (!response.ok && response.status !== 404) throw new Error(`HTTP ${response.status} ${url}`);
      const data = response.ok ? new Uint8Array(await response.arrayBuffer()) : undefined;
      if (removed) return;
      withBytes(w, encoder.encode(url), (u, ul) =>
        withBytes(w, data ?? new Uint8Array(), (d, dl) => w.renderer_provide(handle, u, ul, d, dl, data ? 1 : 0)));
    } catch (error) {
      fail(error);
    } finally {
      requested.delete(url);
      if (!requested.size && !removed) map.triggerRepaint();
    }
  };

  const loaded = map.loaded;
  map.loaded = () => loaded.call(map) && !pending;

  map.painter.render = () => {
    if (!wasm || map.isMoving()) return;
    // Undefined until the style has loaded, which the types leave out.
    const current = map.getStyle() as ReturnType<typeof map.getStyle> | undefined;
    if (!current) return;
    const w = wasm;
    const canvas = map.getCanvas();
    const ratio = map.getPixelRatio();
    const [width, height] = [Math.round(canvas.width / ratio), Math.round(canvas.height / ratio)];
    // The middle of the canvas, which padding moves away from the map's center.
    const {lng, lat} = map.unproject([canvas.width / ratio / 2, canvas.height / ratio / 2]);
    const view = [lng, lat, map.getZoom(), map.getBearing(), width, height, ratio, 0, 0];

    const nextStyle = JSON.stringify(current);
    if (nextStyle !== style) {
      const ok = withBytes(w, encoder.encode(nextStyle), (ptr, len) =>
        handle ? w.renderer_set_style(handle, ptr, len) : (handle = w.renderer_new(ptr, len, ...view)));
      if (!ok) return fail(decoder.decode(output(w)));
      style = nextStyle;
      drawn = '';
    }
    const key = view.join();
    if (key === drawn) {
      pending = false;
      return;
    }
    pending = true;
    w.renderer_set_view(handle, ...view);
    if (w.renderer_needs(handle)) {
      for (const url of decoder.decode(output(w)).split('\n')) if (!requested.has(url)) void request(w, url);
      return;
    }
    // GL JS renders again when the tiles it is waiting for arrive.
    if (!loaded.call(map)) return;
    const start = performance.now();
    if (!w.renderer_render(handle, 0)) return fail(decoder.decode(output(w)));
    const pixels = new Uint8ClampedArray(output(w).buffer);
    canvas.getContext('2d')!.putImageData(new ImageData(pixels, canvas.width, canvas.height), 0, 0);
    stats.draws++;
    stats.drawMs += performance.now() - start;
    drawn = key;
    pending = false;
  };

  // The constructor is still running here. The 'remove' event needs it to have finished.
  queueMicrotask(() => map.once('remove', () => {
    removed = true;
    if (wasm && handle) wasm.renderer_free(handle);
  }));
  compiled ??= WebAssembly.compileStreaming(fetch(wasmUrl));
  void compiled.then((module) => WebAssembly.instantiate(module)).then((instance) => {
    if (removed) return;
    wasm = instance.exports as unknown as Wasm;
    map.triggerRepaint();
  }).catch(fail);
}
