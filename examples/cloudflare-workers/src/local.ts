// Only the local Wrangler entry point depends on the private Wasm export table.
// Keep one wrapper per instance so SharedCache sees a stable identity.
import { AsyncLocalStorage } from 'node:async_hooks';
import { serve, type Metrics } from './worker.ts';
import type { MapRenderer } from '@ml2drender/wasm';

const current = new AsyncLocalStorage<Metrics>();
type Exports = { memory: WebAssembly.Memory; renderer_prepare_base(h: number): number; renderer_render(h: number, t: number): number };
const observed = new WeakMap<Exports, Exports>();

function observe(renderer: MapRenderer) {
  const backend = (renderer as unknown as { backend: { wasm: Exports } }).backend;
  const w = backend.wasm;
  let wrapper = observed.get(w);
  if (!wrapper) {
    wrapper = {
      ...w,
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
    };
    observed.set(w, wrapper);
  }
  backend.wasm = wrapper;
  return w.memory;
}

export default {
  fetch(request: Request, env: { MOCK_PORT: string; ENABLE_BENCH_CONTROLS: string }) {
    if (!/^\d+$/.test(env.MOCK_PORT)) return new Response('Mock port required', { status: 503 });
    if (request.headers.has('X-Test-Timeout')) {
      request = new Request(request, { signal: AbortSignal.timeout(300) });
    }
    return serve(request, env.ENABLE_BENCH_CONTROLS === '1', {
      origin: 'http://127.0.0.1:' + env.MOCK_PORT, observe, current,
    });
  },
};
