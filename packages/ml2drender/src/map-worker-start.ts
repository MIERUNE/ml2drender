// What both workers of createBrowserSession do. Listens synchronously, because
// messages posted before the module has loaded are delivered once it has run.
import { fetchResource } from './api.ts';
import { createMapSession, type GlyphLoader, type SessionOptions } from './index.ts';
import { openPainter, type OpenPainter } from './gpu-painter.ts';
import { serveWorkerSession, type WorkerEndpoint } from './worker-session.ts';

/** Sent once the worker listens. */
export type WorkerReady = 'ready';

/** First message to the worker: everything of the session options that can be copied. */
export interface WorkerStart {
  readonly mapWorker: 1;
  readonly options: SessionOptions;
  /** Relative URLs mean the same as on the page. */
  readonly baseUrl?: string;
  /** Present if the page supplies glyphs. */
  readonly glyphs?: MessagePort;
}

function remoteGlyphs(port: MessagePort): GlyphLoader {
  let nextId = 0;
  const pending = new Map<number, (reply: { glyphs?: (Uint8Array | null)[]; error?: string }) => void>();
  port.onmessage = ({ data }) => {
    pending.get(data.id)?.(data);
    pending.delete(data.id);
  };
  return (requests, signal) => new Promise((resolve, reject) => {
    signal.throwIfAborted();
    const id = ++nextId;
    const cancel = () => {
      pending.delete(id);
      port.postMessage({ id, cancel: true });
      reject(signal.reason);
    };
    signal.addEventListener('abort', cancel, { once: true });
    pending.set(id, ({ glyphs, error }) => {
      signal.removeEventListener('abort', cancel);
      if (glyphs) resolve(glyphs);
      else reject(new Error(error));
    });
    port.postMessage({ id, requests });
  });
}

export function serveMapWorker(open?: (options: SessionOptions) => OpenPainter) {
  const scope = globalThis as unknown as WorkerEndpoint;
  scope.addEventListener('message', function start({ data }: MessageEvent<WorkerStart>) {
    if (data?.mapWorker !== 1) return;
    scope.removeEventListener('message', start);
    const { options, baseUrl, glyphs } = data;
    serveWorkerSession(scope, host => createMapSession({
      ...options, ...host,
      loadResource: host.loadResource ?? ((url, signal) => fetchResource(new URL(url, baseUrl).href, signal)),
      ...(glyphs && { loadGlyphs: remoteGlyphs(glyphs) }),
      // Every submission arrives as a fresh copy that nobody else can change.
      immutable: true,
      ...(open && { [openPainter]: open(options) }),
    }));
    scope.postMessage('ready' satisfies WorkerReady);
  });
}
