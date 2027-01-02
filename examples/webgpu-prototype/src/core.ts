import { parseParts, type Header, type Payload } from '../../../packages/ml2drender/src/webgpu/frame.ts';
import { brokenInstances, createWasmMemory, piecesOutput, type MemoryExports, wasmLimit, withBytes, withOutput, withText } from '../../../packages/ml2drender/src/wasm-memory.ts';
import { markWordStarts } from '../../../packages/ml2drender/src/words.ts';

interface Exports extends MemoryExports {
  init_memory_limit(bytes: number): number;
  renderer_new(ptr: number, len: number, lng: number, lat: number, zoom: number, bearing: number,
    width: number, height: number, pixelRatio: number, margin: number, tiled: number): number;
  renderer_set_global_state(handle: number, ptr: number, len: number): number;
  renderer_set_feature_states(handle: number, ptr: number, len: number): number;
  renderer_set_projected_view(handle: number, ptr: number, len: number, left: number, bottom: number,
    right: number, top: number, bearing: number, width: number, height: number, ratio: number, margin: number, tiled: number): number;
  renderer_set_view(handle: number, lng: number, lat: number, zoom: number, bearing: number,
    width: number, height: number, pixelRatio: number, margin: number, tiled: number): void;
  projection_new(ptr: number, len: number): number;
  projection_forward(handle: number, lng: number, lat: number): number;
  projection_free(handle: number): void;
  xy_ptr(): number;
  renderer_gpu_batch(handle: number, ptr: number, len: number): number;
  renderer_enable_feature_queries(handle: number): void;
  renderer_apply_layer_edits(handle: number, ptr: number, len: number): number;
  renderer_glyph_needs(handle: number): number;
  renderer_set_external_glyphs(handle: number, enabled: number): void;
  renderer_provide_glyphs(handle: number, font: number, fontLength: number, codePoints: number, codePointsLength: number,
    data: number, length: number, found: number): void;
  renderer_add_image(handle: number, name: number, nameLength: number, rgba: number, length: number, width: number, height: number,
    options: number, optionsLength: number): number;
  renderer_gpu_pitch(handle: number, pitch: number): number;
  renderer_gpu_hide_marks(handle: number, hide: number): void;
  renderer_gpu_frame_pitched(handle: number, pitch: number): number;
  renderer_gpu_terrain(handle: number, west: number, south: number, east: number, north: number,
    columns: number, rows: number, ptr: number, len: number): number;
  renderer_needs(handle: number): number;
  renderer_custom_layer_input(handle: number, url: number, urlLength: number): number;
  renderer_provide(handle: number, url: number, urlLength: number, data: number, length: number, found: number): void;
  encode_png(ptr: number, len: number, width: number, height: number): number;
  renderer_gpu_frame(handle: number): number;
  renderer_gpu_frame_ms(handle: number, pitch: number, oldest: number, now: number, symbolFade: number): number;
  renderer_render_frame_ms(handle: number, oldest: number, now: number, symbolFade: number): number;
  renderer_render(handle: number, oldest: number): number;
  renderer_render_pitched(handle: number, pitch: number, now: number, fade: number, lighting: number): number;
  renderer_take_feature_index(handle: number): number;
  feature_index_query(index: number, ptr: number, len: number): number;
  feature_index_free(index: number): void;
  renderer_free(handle: number): void;
}

import { glyphs, images } from './labels.ts';

export interface View { center: [number, number]; zoom: number; bearing?: number; pitch?: number; width: number; height: number; pixelRatio?: number }
export interface Hit { id: number; layer: string }

/** A prepared frame. Its hits belong to it alone, whatever happens to the renderer next. */
export interface Frame { bytes: Uint8Array<ArrayBuffer>; hits: Hits }

export class Hits {
  readonly #w: Exports;
  #index: number;
  constructor(w: Exports, index: number) { this.#w = w; this.#index = index; }
  at(x: number, y: number): number[] {
    if (!this.#index) throw new Error('These hits were given up. Show another frame first.');
    const json = JSON.stringify({ bounds: [x, y, x, y] });
    const [ok, out] = call(this.#w, json, (p, n) => this.#w.feature_index_query(this.#index, p, n));
    if (!ok) throw new Error(text(out));
    return (JSON.parse(text(out)) as Hit[]).map(hit => hit.id);
  }
  free() {
    if (this.#index) this.#w.feature_index_free(this.#index);
    this.#index = 0;
  }
}

const text = (bytes: Uint8Array) => new TextDecoder().decode(bytes);
const output = (w: Exports) => withOutput(w, bytes => bytes.slice());

function call(w: Exports, input: string, run: (ptr: number, len: number) => number): [number, Uint8Array<ArrayBuffer>] {
  return withText(w, input, (ptr, len) => [run(ptr, len), output(w)]);
}

const args = (v: View) =>
  [v.center[0], v.center[1], v.zoom, v.bearing ?? 0, v.width, v.height, v.pixelRatio ?? 1, 0, 0] as const;

export async function loadCore(url: string, memoryLimit = 512 << 20): Promise<Exports> {
  const module = await WebAssembly.compileStreaming(fetch(url));
  const limit = wasmLimit(module, memoryLimit);
  const memory = createWasmMemory(module, limit);
  const instance = await WebAssembly.instantiate(module, {
    env: { memory },
    ml2drender: { word_starts: (ptr: number, len: number) => markWordStarts(new Uint16Array(memory.buffer, ptr >>> 0, len)) },
  });
  const w = instance.exports as unknown as Exports;
  if (w.memory !== memory || !w.init_memory_limit(limit)) throw new Error('Cannot set Wasm memory limit');
  return w;
}

/** Elevations in meters on a regular Mercator grid, first row at the north.
 * Bounds are sample centers in degrees, west, south, east, north. */
export interface Terrain {
  bounds: [number, number, number, number];
  columns: number;
  rows: number;
  elevations: Float32Array;
}

export class Core {
  #pitch = 0;
  /** Whether a frame of the CPU shows the same as one of the GPU. */
  #same = true;
  #terrain = false;
  readonly #w: Exports;
  readonly #handle: number;
  constructor(w: Exports, style: object, view: View, queries = true) {
    const [handle, out] = call(w, JSON.stringify(style), (p, n) => w.renderer_new(p, n, ...args(view)));
    if (!handle) throw new Error(text(out));
    this.#w = w;
    this.#handle = handle;
    this.#tilt(view);
    if (queries) w.renderer_enable_feature_queries(handle);
  }
  /** Provide the glyphs and images of labels. Call again when an edit brings new characters. */
  supply() {
    const [w, handle] = [this.#w, this.#handle];
    for (const { name, sdf, size, rgba } of images) {
      withText(w, name, (n, nl) => withBytes(w, rgba, (p, l) => withText(w, JSON.stringify({ sdf }), (o, ol) =>
        w.renderer_add_image(handle, n, nl, p, l, size, size, o, ol))));
    }
    w.renderer_set_external_glyphs(handle, 1);
    if (!w.renderer_glyph_needs(handle)) return this;
    const needs = output(w);
    const read = new DataView(needs.buffer, needs.byteOffset, needs.length);
    for (let i = 0; i < needs.length;) {
      const font = needs.slice(i + 4, i += 4 + read.getUint32(i, true));
      const codes = needs.slice(i + 4, i += 4 + read.getUint32(i, true) * 4);
      const data = glyphs([...new Uint32Array(codes.buffer)]);
      withBytes(w, font, (f, fl) => withBytes(w, codes, (c, cl) => withBytes(w, data, (d, dl) =>
        w.renderer_provide_glyphs(handle, f, fl, c, cl, d, dl, 1))));
    }
    return this;
  }
  /** Provide what the view needs, such as tiles. Straight RGBA is sent as a PNG, and null means that there is none. */
  provide(answer: (url: string) => { width: number; height: number; rgba: Uint8Array } | { bytes: Uint8Array } | null) {
    const [w, handle] = [this.#w, this.#handle];
    const send = (url: string, bytes: Uint8Array, found: number) =>
      withText(w, url, (u, ul) => withBytes(w, bytes, (p, l) => w.renderer_provide(handle, u, ul, p, l, found)));
    let received = false;
    while (w.renderer_needs(handle)) {
      received = true;
      for (const url of text(output(w)).split('\n')) {
        const found = answer(url);
        if (!found) send(url, new Uint8Array(1), 0);
        else if ('bytes' in found) send(url, found.bytes, 1);
        else {
          withBytes(w, found.rgba, (p, l) => w.encode_png(p, l, found.width, found.height));
          send(url, output(w), 1);
        }
      }
    }
    // A URL-backed GeoJSON source now has its height mode available.
    if (received) this.#same = !!w.renderer_gpu_pitch(handle, this.#pitch);
    return this;
  }
  /** What the geometry that `url` asks for depends on. */
  layerInput(url: string) {
    const [ok, out] = call(this.#w, url, (p, n) => this.#w.renderer_custom_layer_input(this.#handle, p, n));
    if (!ok) throw new Error(`${url} is not a custom layer`);
    return out;
  }
  setView(view: View) {
    this.#w.renderer_set_view(this.#handle, ...args(view));
    this.#tilt(view);
  }
  setProjectedView(projjson: object, bbox: [number, number, number, number], view: View) {
    if (view.pitch !== undefined && !(view.pitch >= 0 && view.pitch <= 60)) throw new Error('GPU pitch must be in 0..=60 degrees');
    const [ok, out] = call(this.#w, JSON.stringify(projjson), (p, n) => this.#w.renderer_set_projected_view(
      this.#handle, p, n, ...bbox, view.bearing ?? 0, view.width, view.height, view.pixelRatio ?? 1, 0, 0));
    if (!ok) throw new Error(text(out));
    this.#tilt(view);
  }
  /** A tilted view needs other tiles, so this comes before `provide`. */
  #tilt({ pitch = 0 }: View) {
    this.#pitch = pitch;
    this.#same = !!this.#w.renderer_gpu_pitch(this.#handle, pitch);
  }
  /** Let buildings hide the circles and labels behind them. In GL JS, and by default, layers above show all of them. */
  hideMarksBehindBuildings(hide: boolean) { this.#w.renderer_gpu_hide_marks(this.#handle, +hide); }
  setTerrain(grid?: Terrain) {
    const { bounds, columns, rows, elevations } = grid ?? {
      bounds: [0, 0, 0, 0] as const, columns: 0, rows: 0, elevations: new Float32Array(),
    };
    if (grid && ![columns, rows].every(n => Number.isInteger(n) && n >= 2 && n <= 257)
        || elevations.length !== columns * rows) throw new Error('Invalid elevation grid dimensions');
    const bytes = new Uint8Array(elevations.buffer, elevations.byteOffset, elevations.byteLength);
    const send = (p: number, n: number) => this.#w.renderer_gpu_terrain(this.#handle,
      bounds[0], bounds[1], bounds[2], bounds[3], columns, rows, p, n);
    if (!(grid ? withBytes(this.#w, bytes, send) : send(0, 0))) throw new Error(text(output(this.#w)));
    this.#terrain = !!grid;
  }
  #importing = false;
  /** Replace projected features atomically. Iterables need only one page of JS objects at a time. */
  batch(input: { source: string; crs: string; features: Iterable<object> } | { source: string; base: number; upsert?: object[]; remove?: (number | string)[] }) {
    if (this.#importing) throw new Error('A batch import is already in progress');
    const pageSize = 256;
    if (!('features' in input) || (Array.isArray(input.features) && input.features.length <= pageSize)) {
      return this.#sendBatch(input);
    }
    if ('base' in input || 'upsert' in input || 'remove' in input) throw new Error('Cannot mix a snapshot with edits');
    const { source, crs, features } = input;
    this.#importing = true;
    try {
      this.#sendBatch({ source, crs, part: 'begin' });
      const page: object[] = [];
      const send = () => {
        this.#sendBatch({ source, features: page, part: 'append' });
        page.length = 0;
      };
      for (const feature of features) {
        page.push(feature);
        if (page.length === pageSize) send();
      }
      if (page.length) send();
      return this.#sendBatch({ source, part: 'commit' });
    } catch (error) {
      // Iteration and JSON.stringify can fail before the next Wasm call.
      if (!brokenInstances.has(this.#w)) this.#sendBatch({ source, part: 'abort' });
      throw error;
    } finally {
      this.#importing = false;
    }
  }
  #sendBatch(input: object) {
    const [ok, out] = call(this.#w, JSON.stringify(input), (p, n) => this.#w.renderer_gpu_batch(this.#handle, p, n));
    if (!ok) throw new Error(text(out));
    return new DataView(out.buffer, out.byteOffset, out.length).getUint32(0, true);
  }
  /** Apply every edit or none. */
  edit(edits: object[]) {
    const [ok, out] = call(this.#w, JSON.stringify(edits),
      (p, n) => this.#w.renderer_apply_layer_edits(this.#handle, p, n));
    if (!ok) throw new Error(text(out));
    this.#same = !!this.#w.renderer_gpu_pitch(this.#handle, this.#pitch);
  }
  setGlobalState(state: Record<string, unknown>) {
    const [ok, out] = call(this.#w, JSON.stringify(state),
      (p, n) => this.#w.renderer_set_global_state(this.#handle, p, n));
    if (!ok) throw new Error(text(out));
    this.#same = !!this.#w.renderer_gpu_pitch(this.#handle, this.#pitch);
  }
  /** Replace all feature states. */
  setStates(states: { source: string; id: number; state: object }[]) {
    const [ok, out] = call(this.#w, JSON.stringify(states),
      (p, n) => this.#w.renderer_set_feature_states(this.#handle, p, n));
    if (!ok) throw new Error(text(out));
  }
  #drawGpu() {
    return this.#pitch === 0 ? this.#w.renderer_gpu_frame(this.#handle)
      : this.#w.renderer_gpu_frame_pitched(this.#handle, this.#pitch);
  }
  gpuFrame(): Frame {
    return this.#frame(this.#drawGpu(), piecesOutput);
  }
  /** Upload synchronously. The callback must not retain a payload view or re-enter Wasm. */
  uploadGpuFrame(upload: (header: Header, payload: Payload) => void) {
    if (!this.#drawGpu()) throw new Error(text(output(this.#w)));
    const header = withOutput(this.#w, list => {
      const [header, payload] = parseParts(list);
      upload(header, payload);
      return header;
    });
    return { header, hits: new Hits(this.#w, this.#w.renderer_take_feature_index(this.#handle)) };
  }
  /** Like `gpuFrame`, with fades and paint transitions at a time in milliseconds. It shows what is there while resources are missing. */
  gpuFrameAt(now: number, symbolFade = 300): Frame {
    return this.#frame(this.#w.renderer_gpu_frame_ms(this.#handle, this.#pitch, 0, now, symbolFade), piecesOutput);
  }
  /** Software perspective including elevation. Restore the GPU cover after a Mercator draw. */
  renderPerspective(now = NaN, symbolFade = 300, lighting = 0): Frame {
    try {
      return this.#frame(this.#w.renderer_render_pitched(this.#handle, this.#pitch, now, symbolFade, lighting));
    } finally {
      this.#same = !!this.#w.renderer_gpu_pitch(this.#handle, this.#pitch);
    }
  }
  /** The CPU's frame at a time. */
  renderAt(now: number, symbolFade = 300): Frame {
    if (!this.#same || this.#terrain) return this.renderPerspective(now, symbolFade);
    return this.#frame(this.#w.renderer_render_frame_ms(this.#handle, 0, now, symbolFade));
  }
  /** Straight-alpha RGBA from the CPU renderer. */
  render(): Frame {
    if (!this.#same || this.#terrain) return this.renderPerspective();
    return this.#frame(this.#w.renderer_render(this.#handle, 0));
  }
  #frame(ok: number, read = output): Frame {
    if (!ok) throw new Error(text(output(this.#w)));
    const bytes = read(this.#w);
    return { bytes, hits: new Hits(this.#w, this.#w.renderer_take_feature_index(this.#handle)) };
  }
  free() { this.#w.renderer_free(this.#handle); }
}
