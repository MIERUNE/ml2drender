import { abortReason } from './api.ts';

/** Delivery (including the newest ticket) is backend-specific. Cancellation is shared. */
export interface SharedDownload {
  readonly controller: AbortController;
  /** Remove this exact request from the pending table, returning false after settlement. */
  readonly forget: () => boolean;
  request: Promise<void>;
  liveWaiters: number;
}

/** Blocking requests belonging to one draw, including those still running from earlier rounds. */
export class RenderDownloads {
  readonly signal?: AbortSignal;
  private readonly requests: SharedDownload[] = [];
  private listeners?: Set<(reason: unknown) => void>;

  constructor(signal?: AbortSignal) {
    this.signal = signal;
    signal?.addEventListener('abort', this.abort, { once: true });
  }

  private abort = () => this.cancel(abortReason(this.signal!));

  cancel(reason: unknown): void {
    this.close();
    for (const download of this.requests) {
      // Remove before aborting. A loader can start another draw in its abort handler.
      if (--download.liveWaiters === 0 && download.forget()) download.controller.abort(reason);
    }
    this.requests.length = 0;
    this.listeners?.forEach(reject => reject(reason));
    this.listeners?.clear();
  }

  close(): void {
    this.signal?.removeEventListener('abort', this.abort);
  }

  track(download: SharedDownload): Promise<void> {
    this.requests.push(download);
    // Keep the same promise and resumption order when there is no external cancellation.
    if (!this.signal) return download.request;
    const waiting = new Promise<void>((resolve, reject) => {
      const listeners = this.listeners ??= new Set();
      listeners.add(reject);
      download.request.then(() => {
        listeners.delete(reject);
        resolve();
      }, error => {
        listeners.delete(reject);
        reject(error);
      });
      // A custom loader can abort the draw synchronously.
      if (this.signal?.aborted) this.abort();
    });
    // Another loader may throw synchronously before Promise.all attaches.
    waiting.catch(() => {});
    return waiting;
  }
}

/** A background request or a lone URL without an AbortSignal needs no cleanup
 * on failure. It still keeps the download alive when another draw leaves. */
export function waitFor(download: SharedDownload, draw?: RenderDownloads): Promise<void> {
  download.liveWaiters++;
  return draw ? draw.track(download) : download.request;
}
