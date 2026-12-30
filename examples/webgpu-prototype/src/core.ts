// The few Wasm calls the prototype needs. The published package is not involved.
interface Exports {
  memory: WebAssembly.Memory;
  alloc(len: number): number;
  dealloc(ptr: number, len: number): void;
  out_ptr(): number;
  out_len(): number;
  renderer_new(ptr: number, len: number, lng: number, lat: number, zoom: number, bearing: number,
    width: number, height: number, pixelRatio: number, margin: number, tiled: number): number;
  renderer_set_view(handle: number, lng: number, lat: number, zoom: number, bearing: number,
    width: number, height: number, pixelRatio: number, margin: number, tiled: number): void;
  renderer_enable_feature_queries(handle: number): void;
  renderer_apply_layer_edits(handle: number, ptr: number, len: number): number;
  renderer_gpu_frame(handle: number): number;
  renderer_render(handle: number, oldest: number): number;
  renderer_take_feature_index(handle: number): number;
  feature_index_query(index: number, ptr: number, len: number): number;
  feature_index_free(index: number): void;
  renderer_free(handle: number): void;
}

export interface View { center: [number, number]; zoom: number; bearing?: number; width: number; height: number }
export interface Hit { id: number; layer: string }

/** A prepared frame. Its hits belong to it alone, whatever happens to the renderer next. */
export interface Frame { bytes: Uint8Array<ArrayBuffer>; hits: Hits }

export class Hits {
  readonly #w: Exports;
  #index: number;
  constructor(w: Exports, index: number) { this.#w = w; this.#index = index; }
  at(x: number, y: number): number[] {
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
const output = (w: Exports) => new Uint8Array(w.memory.buffer, w.out_ptr(), w.out_len()).slice();

function call(w: Exports, input: string, run: (ptr: number, len: number) => number): [number, Uint8Array<ArrayBuffer>] {
  const bytes = new TextEncoder().encode(input);
  const ptr = w.alloc(bytes.length);
  new Uint8Array(w.memory.buffer).set(bytes, ptr);
  const result = run(ptr, bytes.length);
  const out = output(w);
  w.dealloc(ptr, bytes.length);
  return [result, out];
}

const args = (v: View) =>
  [v.center[0], v.center[1], v.zoom, v.bearing ?? 0, v.width, v.height, 1, 0, 0] as const;

export async function loadCore(url: string): Promise<Exports> {
  const { instance } = await WebAssembly.instantiateStreaming(fetch(url), {});
  return instance.exports as unknown as Exports;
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
  setView(view: View) { this.#w.renderer_set_view(this.#handle, ...args(view)); }
  /** Apply every edit or none. */
  edit(edits: object[]) {
    const [ok, out] = call(this.#w, JSON.stringify(edits),
      (p, n) => this.#w.renderer_apply_layer_edits(this.#handle, p, n));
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
