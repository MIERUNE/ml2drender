import { encodeInput } from './point-input.ts';
import type { QueryPoint } from '../../../../packages/ml2drender/src/index.ts';
import {
  createEngine, width, height, type Change, type Hits, type Loader, type Pixels, type Request, type Reply,
} from './edit-engine.ts';

export type Execution = 'main' | 'worker' | 'worker-packed' | 'worker-flat';

// One outstanding frame. Picks may run while the next frame is rendering.
function remote(loadResource: Loader, current: () => number | undefined, mode: Execution, baseline: boolean) {
  const worker = baseline
    ? new Worker('./assets/base-worker.js', { type: 'module' })
    : new Worker(new URL('./edit-worker.ts', import.meta.url), { type: 'module' });
  const send = (message: Request, transfer: Transferable[] = []) => worker.postMessage(message, transfer);
  let frame: PromiseWithResolvers<{ pixels: Pixels; packed: boolean; received: number }> | undefined;
  let received = 0;
  let next = 0;
  const picks = new Map<number, PromiseWithResolvers<Hits>>();
  const loaders = new Map<number, AbortController>();
  let failure: Error | undefined;
  function stop(error: Error) {
    failure = error;
    worker.terminate();
    frame?.reject(error);
    for (const pick of picks.values()) pick.reject(error);
    for (const controller of loaders.values()) controller.abort();
    picks.clear();
    loaders.clear();
  }
  worker.onerror = e => stop(new Error(e.message));
  worker.onmessageerror = () => stop(new Error('Unreadable worker reply'));
  worker.onmessage = async ({ data }: MessageEvent<Reply>) => {
    switch (data.type) {
      case 'pixels':
        received += data.frame.data.byteLength + (data.frame.rects?.byteLength ?? 0);
        if (data.packed && current() !== data.frame.base) {
          send({ type: 'resend' });
          break;
        }
        frame?.resolve({ pixels: data.frame, packed: data.packed, received });
        frame = undefined;
        break;
      case 'hits': picks.get(data.id)?.resolve(data.hits); picks.delete(data.id); break;
      case 'error': stop(new Error(data.message)); break;
      case 'cancel': loaders.get(data.id)?.abort(); break;
      case 'load': {
        const { id, url } = data;
        const controller = new AbortController();
        loaders.set(id, controller);
        try {
          const bytes = await loadResource(url, controller.signal);
          // Structured clone keeps the host's cached bytes usable.
          if (!controller.signal.aborted) send({ type: 'resource', id, bytes });
        } catch (error) {
          if (!controller.signal.aborted) send({ type: 'resource', id, bytes: null, error: String(error) });
        } finally {
          loaders.delete(id);
        }
      }
    }
  };
  return {
    draw(change: Change) {
      if (failure) throw failure;
      const { payload, transfer } = encodeInput(change, mode === 'worker-flat');
      const sent = transfer.reduce((sum, buffer) => sum + buffer.byteLength, 0);
      received = 0;
      frame = Promise.withResolvers();
      send({ type: 'draw', payload, patchBase: mode === 'worker-packed' ? current() : undefined }, transfer);
      return { sent, ready: frame.promise };
    },
    shown(sequence: number) { send({ type: 'shown', sequence }); },
    pick(sequence: number, point: QueryPoint) {
      if (failure) throw failure;
      const result = Promise.withResolvers<Hits>();
      picks.set(++next, result);
      send({ type: 'pick', id: next, sequence, point });
      return result.promise;
    },
    dispose: () => stop(new DOMException('Disposed', 'AbortError')),
  };
}

function direct(load: Loader) {
  const local = createEngine(load);
  return {
    ...local,
    draw(change: Change) {
      const ready = local.draw(change).then(pixels => ({ pixels, packed: false, received: 0 }));
      return { sent: 0, ready };
    },
  };
}

export function createEditMap(canvas: HTMLCanvasElement, load: Loader, execution: Execution = 'worker', baseline = false) {
  canvas.width = width;
  canvas.height = height;
  const context = canvas.getContext('2d', { alpha: false })!;
  let displayed: number | undefined;
  const engine = execution === 'main' ? direct(load) : remote(load, () => displayed, execution, baseline);
  let drawing = false;
  function reset() { displayed = undefined; }
  canvas.addEventListener('contextrestored', reset);
  return {
    async draw(change: Change, skip = false) {
      if (drawing) throw new Error('Concurrent draw');
      drawing = true;
      try {
        const start = performance.now();
        const { sent, ready } = engine.draw(change);
        const submit = performance.now() - start;
        const { pixels: { sequence, data, rects, base, phases }, packed, received } = await ready;
        const patch = rects !== undefined && base !== undefined && base === displayed;
        let uploaded = 0;
        if (!skip) {
          const image = packed ? undefined : new ImageData(data, width, height);
          reset();
          if (patch) {
            for (let i = 0; i < rects.length; i += 4) {
              const x = rects[i], y = rects[i + 1], w = rects[i + 2] - x, h = rects[i + 3] - y;
              if (image) context.putImageData(image, 0, 0, x, y, w, h);
              else context.putImageData(new ImageData(data.subarray(uploaded, uploaded + w * h * 4), w, h), x, y);
              uploaded += w * h * 4;
            }
          } else {
            if (!image) throw new Error('Stale pixel patch');
            context.putImageData(image, 0, 0);
            uploaded = data.byteLength;
          }
          displayed = sequence;
          engine.shown(sequence);
        }
        return { sequence, sent, received, uploaded, patch, base, submit, phases, rectBytes: rects?.byteLength ?? 0,
          total: performance.now() - start };
      } finally {
        drawing = false;
      }
    },
    async pick(point: QueryPoint) {
      if (displayed === undefined) throw new Error('No displayed frame');
      return engine.pick(displayed, point);
    },
    dispose() {
      canvas.removeEventListener('contextrestored', reset);
      engine.dispose();
    },
  };
}
