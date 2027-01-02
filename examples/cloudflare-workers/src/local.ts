// Only the local Wrangler entry point depends on the private Wasm export table.
// Keep one wrapper per instance so SharedCache sees a stable identity.
import { AsyncLocalStorage } from 'node:async_hooks';
import { serve, type Metrics } from './worker.ts';
import type { MapRenderer } from '@ml2d/render';

const current = new AsyncLocalStorage<Metrics>();
type Encode = (ptr: number, len: number, width: number, height: number) => number;
type Exports = {
  memory: WebAssembly.Memory;
  renderer_prepare_base(h: number): number;
  renderer_render(h: number, t: number): number;
  renderer_render_still(h: number, t: number, quality: number): number;
  encode_png: Encode;
  encode_webp: Encode;
};
const observed = new WeakMap<Exports, Exports>();

// renderEncoded includes both stages. Time the split only in the local probe.
function timedEncoder(encode: Encode): Encode {
  return (...args) => {
    const metrics = current.getStore();
    if (metrics) metrics.encodeStart = performance.now();
    return encode(...args);
  };
}

function observe(renderer: MapRenderer) {
  const backend = (renderer as unknown as { backend: { wasm: Exports } }).backend;
  const w = backend.wasm;
  let wrapper = observed.get(w);
  if (!wrapper) {
    wrapper = {
      ...w,
      encode_png: timedEncoder(w.encode_png),
      encode_webp: timedEncoder(w.encode_webp),
      renderer_prepare_base(handle) {
        const start = performance.now();
        const ok = w.renderer_prepare_base(handle);
        current.getStore()?.record(ok ? 'base painting' : 'prepare skipped', start);
        return ok;
      },
      renderer_render(handle, ticket) {
        const start = performance.now();
        const result = w.renderer_render(handle, ticket);
        current.getStore()?.record('final render (includes symbols)', start);
        return result;
      },
      // Encodes large pictures as well.
      renderer_render_still(handle, ticket, quality) {
        const start = performance.now();
        const result = w.renderer_render_still(handle, ticket, quality);
        current.getStore()?.record('final render (includes symbols)', start);
        return result;
      },
    };
    observed.set(w, wrapper);
  }
  backend.wasm = wrapper;
  return w.memory;
}

let active = 0;
export default {
  async fetch(request: Request, env: { MOCK_PORT: string; ENABLE_BENCH_CONTROLS: string }) {
    if (!/^\d+$/.test(env.MOCK_PORT)) return new Response('Mock port required', { status: 503 });
    if (request.headers.has('X-Test-Timeout')) {
      request = new Request(request, { signal: AbortSignal.timeout(300) });
    }
    const atStart = ++active;
    try {
      const response = await serve(request, env.ENABLE_BENCH_CONTROLS === '1', {
        origin: 'http://127.0.0.1:' + env.MOCK_PORT, observe, current,
      });
      response.headers.set('X-Active-At-Start', String(atStart));
      return response;
    } finally {
      active--;
    }
  },
};
