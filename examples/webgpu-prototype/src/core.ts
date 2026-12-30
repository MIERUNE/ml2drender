import { createWasmMemory, type MemoryExports, wasmLimit, withBytes, withOutput, withText } from '../../../packages/ml2drender/src/wasm-memory.ts';

interface Exports extends MemoryExports {
  init_memory_limit(bytes: number): number;
  renderer_new(ptr: number, len: number, lng: number, lat: number, zoom: number, bearing: number,
    width: number, height: number, pixelRatio: number, margin: number, tiled: number): number;
  renderer_set_feature_states(handle: number, ptr: number, len: number): number;
  renderer_set_view(handle: number, lng: number, lat: number, zoom: number, bearing: number,
    width: number, height: number, pixelRatio: number, margin: number, tiled: number): void;
  renderer_enable_feature_queries(handle: number): void;
  renderer_apply_layer_edits(handle: number, ptr: number, len: number): number;
  renderer_glyph_needs(handle: number): number;
  renderer_set_external_glyphs(handle: number, enabled: number): void;
  renderer_provide_glyphs(handle: number, font: number, fontLength: number, codePoints: number, codePointsLength: number,
    data: number, length: number, found: number): void;
  renderer_add_image(handle: number, name: number, nameLength: number, rgba: number, length: number, width: number, height: number,
    options: number, optionsLength: number): number;
  renderer_gpu_frame(handle: number): number;
  renderer_render(handle: number, oldest: number): number;
  renderer_take_feature_index(handle: number): number;
  feature_index_query(index: number, ptr: number, len: number): number;
  feature_index_free(index: number): void;
  renderer_free(handle: number): void;
}

import { glyphs, images } from './labels.ts';

export interface View { center: [number, number]; zoom: number; bearing?: number; width: number; height: number; pixelRatio?: number }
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
  const instance = await WebAssembly.instantiate(module, { env: { memory } });
  const w = instance.exports as unknown as Exports;
  if (w.memory !== memory || !w.init_memory_limit(limit)) throw new Error('Cannot set Wasm memory limit');
  return w;
}

export class Core {
  readonly #w: Exports;
  readonly #handle: number;
  constructor(w: Exports, style: object, view: View, queries = true) {
    const [handle, out] = call(w, JSON.stringify(style), (p, n) => w.renderer_new(p, n, ...args(view)));
    if (!handle) throw new Error(text(out));
    this.#w = w;
    this.#handle = handle;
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
  setView(view: View) { this.#w.renderer_set_view(this.#handle, ...args(view)); }
  /** Apply every edit or none. */
  edit(edits: object[]) {
    const [ok, out] = call(this.#w, JSON.stringify(edits),
      (p, n) => this.#w.renderer_apply_layer_edits(this.#handle, p, n));
    if (!ok) throw new Error(text(out));
  }
  /** Replace all feature states. */
  setStates(states: { source: string; id: number; state: object }[]) {
    const [ok, out] = call(this.#w, JSON.stringify(states),
      (p, n) => this.#w.renderer_set_feature_states(this.#handle, p, n));
    if (!ok) throw new Error(text(out));
  }
  /** Throws if the prototype cannot draw the scene. Use `render` then. */
  gpuFrame(): Frame { return this.#frame(this.#w.renderer_gpu_frame(this.#handle)); }
  /** Straight-alpha RGBA from the CPU renderer. */
  render(): Frame { return this.#frame(this.#w.renderer_render(this.#handle, 0)); }
  #frame(ok: number): Frame {
    const bytes = output(this.#w);
    if (!ok) throw new Error(text(bytes));
    return { bytes, hits: new Hits(this.#w, this.#w.renderer_take_feature_index(this.#handle)) };
  }
  free() { this.#w.renderer_free(this.#handle); }
}
