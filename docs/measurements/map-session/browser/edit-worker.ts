import { decodeInput } from './point-input.ts';
import { createEngine, width, type Pixels, type Request, type Reply } from './edit-engine.ts';

const send = (message: Reply, transfer: Transferable[] = []) => self.postMessage(message, { transfer });
let next = 0;
const requests = new Map<number, (response: Extract<Request, { type: 'resource' }>) => void>();
const engine = createEngine((url, signal) => new Promise((resolve, reject) => {
  const id = ++next;
  function cancel() {
    if (requests.delete(id)) send({ type: 'cancel', id });
    reject(signal?.reason);
  }
  if (signal?.aborted) return cancel();
  signal?.addEventListener('abort', cancel, { once: true });
  requests.set(id, response => {
    requests.delete(id);
    signal?.removeEventListener('abort', cancel);
    if (response.error !== undefined) reject(new Error(response.error));
    else resolve(response.bytes);
  });
  send({ type: 'load', id, url });
}));

// Pack rows only for the exact frame the consumer still has. Retain the
// original until acknowledgement in case the canvas loses its contents.
let retained: Pixels | undefined;
function reply(frame: Pixels, patchBase?: number) {
  const rects = frame.rects;
  if (rects && patchBase !== undefined && frame.base === patchBase) {
    let length = 0;
    for (let i = 0; i < rects.length; i += 4) {
      length += (rects[i + 2] - rects[i]) * (rects[i + 3] - rects[i + 1]) * 4;
    }
    const data = new Uint8ClampedArray(length);
    let offset = 0;
    for (let i = 0; i < rects.length; i += 4) {
      for (let y = rects[i + 1]; y < rects[i + 3]; y++) {
        const start = (y * width + rects[i]) * 4;
        const size = (rects[i + 2] - rects[i]) * 4;
        data.set(frame.data.subarray(start, start + size), offset);
        offset += size;
      }
    }
    retained = frame;
    send({ type: 'pixels', frame: { ...frame, data }, packed: true }, [data.buffer, rects.buffer]);
  } else {
    retained = undefined;
    const transfer: Transferable[] = [frame.data.buffer];
    if (rects) transfer.push(rects.buffer);
    send({ type: 'pixels', frame, packed: false }, transfer);
  }
}

self.onmessage = async ({ data }: MessageEvent<Request>) => {
  try {
    switch (data.type) {
      case 'resource': return requests.get(data.id)?.(data);
      case 'shown': retained = undefined; return engine.shown(data.sequence);
      case 'resend':
        if (!retained) throw new Error('No retained frame');
        return reply({ ...retained, base: undefined, rects: undefined });
      case 'pick': return send({ type: 'hits', id: data.id, hits: engine.pick(data.sequence, data.point) });
      case 'draw': {
        const start = performance.now();
        const change = decodeInput(data.payload);
        const decode = performance.now() - start;
        const frame = await engine.draw(change);
        frame.phases.decode = decode;
        reply(frame, data.patchBase);
      }
    }
  } catch (error) {
    send({ type: 'error', message: String(error) });
  }
};
