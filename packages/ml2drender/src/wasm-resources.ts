import { resourceBytes, type ResourceFailure, throwIfAborted } from './api.ts';
import type { Arrivals } from './arrivals.ts';
import { RenderDownloads, type SharedDownload, waitFor } from './downloads.ts';
import { isSimpleLosslessWebp } from './host-images.ts';
import type { IdeographFont, Ideographs } from './ideographs.ts';
import type { GlyphRequest } from './index.ts';
import type { StyleEdit } from './snapshot.ts';
import type { BackendSettings } from './wasm-backend.ts';
import {
  MAX_RETRY_MS, packCodepoints, PART_BYTES, readGlyphNeeds, type WasmExports, WOFF2_SIGNATURE,
} from './wasm-bridge.ts';
import { brokenInstances, encoder, outputText, withBytes, withText } from './wasm-memory.ts';

// A CJK view needs over a hundred glyph ranges. Each one can move every label,
// so drawing for each costs seconds on a slow device without helping the reader.
const GLYPH_REDRAW_MS = 100;

/** A WASM renderer shared by overlapping renders; freed once retired and idle. */
export interface Core {
  /** Only draws sharing this tile cache can protect its tiles from eviction. */
  tickets: Set<number>;
  batchVersions?: Map<string, import('./wasm-batches.ts').BatchVersion>;
  previousOutput?: symbol;
  pixelBuffer?: Uint8Array<ArrayBuffer>;
  pixelWidth?: number;
  handle: number;
  createdAt: number;
  active: number;
  sharingViews?: boolean;
  hasExportSource: boolean;
  retired: boolean;
  subscriptions?: Map<Download, Subscription>;
  /** When the last draw ended, for spacing redraws while glyphs arrive. */
  drawnAt?: number;
  /** A redraw waiting for more glyphs. */
  glyphRedraw?: ReturnType<typeof setTimeout>;
  backgroundErrors?: Map<string, unknown>;
  /** When to request a failed background download again. */
  retries?: Map<string, { failures: number; at: number }>;
  /** The redraw that makes the earliest of those requests. */
  retryRedraw?: ReturnType<typeof setTimeout>;
  uses: number;
  pending: Requests;
  pendingGlyphs: GlyphRequests;
  lastGlobalState?: string | null;
}

/** A background download that a core draws again for. */
export interface Subscription { url?: string; glyphFonts?: readonly string[]; needed: boolean; controller: AbortController }

/** A download that renders share. */
export interface Download extends SharedDownload {
  /** The newest ticket of each core that takes the result. */
  waiters: Map<Core, number>;
}

export interface PendingRequest extends Download {
  glyphWaiters?: Set<Arrivals>;
}

export interface PendingGlyphBatch extends Download {
  requests: GlyphRequest[];
  covered: Map<string, Set<number>>;
}

export type Requests = Map<string, PendingRequest>;
export type GlyphRequests = Set<PendingGlyphBatch>;

function join(download: Download, core: Core, ticket: number): void {
  download.waiters.set(core, Math.max(download.waiters.get(core) ?? 0, ticket));
}

/** Whether the last render on a retired core has ended, which frees it. */
export function released(core: Core): boolean {
  return core.retired && core.active === 0;
}

/** Hand a download to every core that waits for it. A failed sibling request may have released some. */
function deliver(w: WasmExports, waiters: Map<Core, number>, provide: (handle: number) => void): void {
  for (const [core, ticket] of waiters) {
    if (released(core)) continue;
    w.renderer_set_ticket(core.handle, ticket);
    provide(core.handle);
  }
}

// A host loader can throw before returning its promise. Background requests
// must still go through watch() for error reporting and the retry policy.
function backgroundLoader<A extends unknown[], T>(load: (...args: A) => Promise<T>): (...args: A) => Promise<T> {
  return (...args) => {
    try { return load(...args); }
    catch (error) { return Promise.reject(error); }
  };
}

/** Single-flight resource & glyph downloads, background subscriptions, and retry backoff for Wasm cores. */
export class WasmResourceLoader {
  private readonly wasm: WasmExports;
  private readonly settings: BackendSettings;
  private readonly discoverBetweenDraws: boolean;
  private discovery?: { ticket: number; queued: boolean; rounds: number; timer?: ReturnType<typeof setTimeout> };
  private readonly isDisposed: () => boolean;
  private readonly getGlyphPattern: () => RegExp | undefined;
  private readonly isTileDocument: (url: string) => boolean;
  private readonly onCrash: (error: unknown) => void;

  constructor(
    wasm: WasmExports,
    settings: BackendSettings,
    isDisposed: () => boolean,
    getGlyphPattern: () => RegExp | undefined,
    isTileDocument: (url: string) => boolean,
    onCrash: (error: unknown) => void,
  ) {
    this.wasm = wasm;
    this.discoverBetweenDraws = !!settings.onInvalidate && (!!settings.onArrival || settings.overlapGlyphs);
    this.settings = this.discoverBetweenDraws ? {
      ...settings,
      loadResource: backgroundLoader(settings.loadResource),
      loadGlyphs: settings.loadGlyphs && backgroundLoader(settings.loadGlyphs),
    } : settings;
    this.isDisposed = isDisposed;
    this.getGlyphPattern = getGlyphPattern;
    this.isTileDocument = isTileDocument;
    this.onCrash = onCrash;
  }

  refreshNotifications(core: Core, edits?: readonly StyleEdit[]): void {
    // A queued scan still belongs to the previous style and camera.
    this.pauseDiscovery();
    if (!core.subscriptions?.size && !core.backgroundErrors?.size && !core.retries?.size) return;
    // Scalar paint updates cannot change visibility or glyphs. Expressions
    // and legacy functions may require new vector tile attributes.
    if (edits?.every(edit => edit.type === 'paint' && (edit.value === null || typeof edit.value !== 'object'))) {
      return;
    }

    // Rebuild URL mappings before in-flight downloads can finish. The next
    // frame starts any new requests. A shared URL keeps its subscription.
    const needed = new Set(this.wasm.renderer_needs(core.handle) ? outputText(this.wasm).split('\n') : []);
    if (this.wasm.renderer_stale(core.handle)) for (const url of outputText(this.wasm).split('\n')) needed.add(url);
    const neededFonts = new Set<string>();
    if (this.settings.loadGlyphs) {
      const glyphCount = this.wasm.renderer_glyph_needs!(core.handle);
      if (glyphCount) for (const req of readGlyphNeeds(this.wasm, glyphCount)) neededFonts.add(req.font);
    }
    for (const sub of core.subscriptions?.values() ?? []) {
      sub.needed = sub.url !== undefined
        ? needed.has(sub.url)
        : !!sub.glyphFonts?.some(font => neededFonts.has(font));
    }
    const prune = (map: Map<string, unknown> | undefined) => {
      if (!map) return;
      for (const key of map.keys()) {
        if (key.startsWith('glyphs:')) {
          const fonts = key.slice('glyphs:'.length).split('\0');
          if (!fonts.some(font => neededFonts.has(font))) map.delete(key);
        } else if (!needed.has(key)) {
          map.delete(key);
        }
      }
    };
    prune(core.backgroundErrors);
    prune(core.retries);
  }

  retryFailed(core: Core): boolean {
    let retried = false;
    if (core.retries?.size) {
      core.retries.clear();
      retried = true;
    }
    if (core.backgroundErrors?.size) {
      core.backgroundErrors.clear();
      retried = true;
    }
    return retried;
  }

  markDrawn(core: Core, ticket: number, isLoading: boolean): void {
    if (this.discoverBetweenDraws && isLoading) this.discovery = { ticket, queued: false, rounds: 0 };
    // This picture includes every glyph that has arrived.
    clearTimeout(core.glyphRedraw);
    core.glyphRedraw = undefined;
    core.drawnAt = performance.now();
  }

  pauseDiscovery(): void {
    if (this.discovery?.timer !== undefined) clearTimeout(this.discovery.timer);
    this.discovery = undefined;
  }

  // A progressive view owns one camera. Between draws, advance the resource
  // graph on the same core and ticket without producing another frame. The host
  // remains in charge of scheduling draws and publishing their feature indices.
  private discover(core: Core, url: string): void {
    const pass = this.discovery;
    const notify = this.settings.onInvalidate;
    if (!pass || !notify || pass.queued || pass.rounds >= 32 || this.getGlyphPattern()?.test(url)) return;
    // As in Arrivals, group nearby tile arrivals into one label scan. Don't
    // wait for other sources to start tiles or for a timer after the last tile.
    const batch = core.pending.size > 0 && !this.isTileDocument(url);
    if (batch && pass.timer !== undefined) return;
    const advance = () => {
      pass.timer = undefined;
      pass.queued = false;
      if (pass !== this.discovery || this.isDisposed() || core.retired || core.active || brokenInstances.has(this.wasm)) return;
      // Bound work even for an immediately resolving loader that never settles.
      pass.rounds++;
      try {
        const w = this.wasm;
        const urls = w.renderer_needs(core.handle) ? outputText(w).split('\n') : [];
        const count = this.settings.loadGlyphs ? w.renderer_glyph_needs!(core.handle) : 0;
        const glyphs = count ? readGlyphNeeds(w, count) : [];
        // MapSession owns its retry policy. MapRenderer reports failures on
        // the next draw or through onError, just like its initial requests.
        const optional = !!this.settings.onArrival;
        for (const next of urls) {
          if (pass !== this.discovery || core.retired) return;
          if (!core.retries?.has(next)) this.follow(core, next, pass.ticket, notify, optional);
        }
        if (glyphs.length && pass === this.discovery && !core.retired) {
          this.followGlyphs(core, glyphs, pass.ticket, notify, optional);
        }
      } catch (error) {
        this.onCrash(error);
        // A session replaces a crashed renderer on its next draw, which also reports the crash.
        // A map at rest needs to hear of it.
        const crashed = brokenInstances.has(this.wasm);
        if (!crashed || !this.settings.onArrival) this.settings.onError?.(error);
        if (crashed) notify();
      }
    };
    if (batch) {
      pass.timer = setTimeout(advance, 4);
    } else {
      if (pass.timer !== undefined) clearTimeout(pass.timer);
      pass.queued = true;
      queueMicrotask(advance);
    }
  }

  abortPending(pending: Requests, pendingGlyphs: GlyphRequests, reason: unknown): void {
    for (const entry of pending.values()) entry.controller.abort(reason);
    pending.clear();
    for (const entry of pendingGlyphs) entry.controller.abort(reason);
    pendingGlyphs.clear();
  }

  /** Download in the background and notify. Renders request a failed download again per `retryPolicy`.
   * An optional one leaves the picture as it is when it fails. Others notify when it is time to retry. */
  follow(core: Core, url: string, ticket: number, notify: () => void, optional: boolean): void {
    if (this.postponed(core, url)) return optional ? undefined : this.scheduleRetry(core, notify);
    const existing = core.pending.get(url);
    const sub = existing && core.subscriptions?.get(existing);
    if (existing && sub) {
      existing.waiters.set(core, Math.max(existing.waiters.get(core) ?? 0, ticket));
      sub.needed = true;
      return;
    }
    const controller = new AbortController();
    const downloads = new RenderDownloads(controller.signal);
    const waited = this.fetch(core, url, ticket, downloads);
    const entry = core.pending.get(url);
    if (entry) this.watch(core, entry, waited, downloads, { url, needed: true, controller }, url, notify, optional);
    else downloads.close();
  }

  /** `key` names the download among this core's failures. */
  private watch(
    core: Core,
    entry: Download,
    waited: Promise<void>,
    downloads: RenderDownloads,
    subscription: Subscription,
    key: string,
    notify: () => void,
    optional: boolean,
  ): void {
    const subscriptions = core.subscriptions ??= new Map();
    subscriptions.set(entry, subscription);
    const current = () => !this.isDisposed() && !core.retired && subscription.needed && !subscription.controller.signal.aborted;
    const glyphs = !!subscription.glyphFonts || !!this.getGlyphPattern()?.test(key);
    let redraw = true, spaced = false;
    void waited.then(() => {
      core.retries?.delete(key);
      if (subscription.url !== undefined && current()) this.discover(core, subscription.url);
      spaced = glyphs;
    }, error => {
      if (subscription.controller.signal.aborted) {
        redraw = false;
        return;
      }
      this.onCrash(error);
      redraw = !optional || brokenInstances.has(this.wasm);
      if (this.isDisposed() || core.retired) return;
      this.postpone(core, key);
      if (!current()) return;
      if (!optional) {
        this.pauseDiscovery();
        this.scheduleRetry(core, notify);
      }
      if (optional && error instanceof WebAssembly.RuntimeError) return; // The next draw reports it.
      if (this.settings.onError) this.settings.onError(error);
      else if (optional) console.error(error);
      else (core.backgroundErrors ??= new Map()).set(key, error);
    }).finally(() => {
      downloads.close();
      if (subscriptions.get(entry) === subscription) subscriptions.delete(entry);
      if (redraw && current()) {
        if (spaced) this.notifyGlyphs(core, notify);
        else notify();
      } else if (core.glyphRedraw !== undefined) this.notifyGlyphs(core, notify);
    });
  }

  /** Space out redraws while more resources are on the way. The last one redraws at once. */
  private notifyGlyphs(core: Core, notify: () => void): void {
    const fire = () => {
      clearTimeout(core.glyphRedraw);
      core.glyphRedraw = undefined;
      if (!this.isDisposed() && !core.retired) notify();
    };
    const wait = (core.drawnAt ?? -Infinity) + GLYPH_REDRAW_MS - performance.now();
    if (wait <= 0 || ![...core.subscriptions!.values()].some(s => s.needed)) fire();
    else core.glyphRedraw ??= setTimeout(fire, wait);
  }

  /** Without this, a map at rest would never ask for a failed download again. */
  private scheduleRetry(core: Core, notify: () => void): void {
    const now = this.settings.clock();
    const next = Math.min(...[...core.retries!.values()].map(({ at }) => at).filter(at => at > now));
    clearTimeout(core.retryRedraw);
    core.retryRedraw = Number.isFinite(next) ? setTimeout(() => {
      if (!this.isDisposed() && !core.retired) notify();
    }, next - now) : undefined;
  }

  detachAll(core: Core): void {
    clearTimeout(core.retryRedraw);
    const subscriptions = core.subscriptions;
    if (!subscriptions?.size) return;
    const reason = new DOMException('Renderer retired.', 'AbortError');
    for (const [entry, sub] of [...subscriptions]) {
      sub.needed = false;
      subscriptions.delete(entry);
      sub.controller.abort(reason);
    }
  }

  private postponed(core: Core, key: string): boolean {
    return this.settings.clock() < (core.retries?.get(key)?.at ?? -Infinity);
  }

  private postpone(core: Core, key: string): void {
    const now = this.settings.clock();
    const retries = core.retries ??= new Map();
    // Forget backoff entries that no render has asked for since; keep manual failures until retryFailed().
    for (const [old, { at }] of retries) if (Number.isFinite(at) && now - at > MAX_RETRY_MS) retries.delete(old);
    const failures = (retries.get(key)?.failures ?? 0) + 1;
    const at = this.settings.retryPolicy === 'manual'
      ? Infinity
      : now + Math.min(MAX_RETRY_MS, 1000 * 2 ** (failures - 1));
    retries.set(key, { failures, at });
  }

  // Share the download, but deliver it once per core with that core's newest ticket.
  // Overlapping renders have separate cores only across a TTL or `OVERLAP_RENDERS` boundary.
  fetch(core: Core, url: string, ticket: number, downloads?: RenderDownloads, glyphs?: Arrivals): Promise<void> {
    throwIfAborted(downloads?.signal);
    let entry = core.pending.get(url);
    if (entry) {
      join(entry, core, ticket);
    } else {
      const w = this.wasm;
      const controller = new AbortController();
      const waiters = new Map([[core, ticket]]);
      const created: PendingRequest = {
        waiters, controller, liveWaiters: 0, request: Promise.resolve(),
        forget: () => core.pending.get(url) === created && core.pending.delete(url),
      };
      const cached = glyphs?.lookup(url);
      const download = cached ? Promise.resolve(cached) : this.settings.loadResource(url, controller.signal);
      created.request = download.then(async (loaded) => {
        const cancelled = () => controller.signal.aborted || brokenInstances.has(w) || this.isDisposed();
        // A custom loader may resolve even after its last waiter cancelled.
        if (cancelled()) return;
        const bytes = resourceBytes(loaded, url);
        // A later tile may require more code points from the same range.
        if (created.glyphWaiters) for (const draw of created.glyphWaiters) draw.remember(url, bytes);
        const format = bytes && this.settings.hostImages?.format(bytes);
        const losslessWebp = format === 'image/webp' && isSimpleLosslessWebp(bytes!);
        const urlBytes = encoder.encode(url);
        const wanted = format && withBytes(w, urlBytes, (ptr, len) =>
          [...waiters.keys()].some(target => {
            if (released(target)) return false;
            const kind = w.renderer_wants_pixels?.(target.handle, ptr, len) ?? 0;
            return (kind & 1) !== 0 || (losslessWebp && (kind & 2) !== 0);
          }));
        const image = wanted ? await this.settings.hostImages!.decode(bytes!, format!, controller.signal) : undefined;
        if (cancelled()) return;
        withBytes(w, urlBytes, (urlPtr, urlLen) => {
          const providePart = w.renderer_provide_part;
          if (bytes && bytes.length > PART_BYTES && providePart &&
              new DataView(bytes.buffer, bytes.byteOffset, 4).getUint32(0) === WOFF2_SIGNATURE) {
            // Inspect the response itself. A custom loader may use any URL.
            for (let at = 0; at < bytes.length; at += PART_BYTES) {
              withBytes(w, bytes.subarray(at, at + PART_BYTES), (dataPtr, dataLen) => {
                deliver(w, waiters, handle => providePart(handle, urlPtr, urlLen, dataPtr, dataLen, bytes.length));
              });
            }
            return;
          }
          withBytes(w, bytes ?? new Uint8Array(), (dataPtr, dataLen) => {
            if (image) {
              withBytes(w, image.data, (rgbaPtr, rgbaLen) => {
                deliver(w, waiters, handle => w.renderer_provide_decoded!(handle, urlPtr, urlLen, dataPtr, dataLen,
                  rgbaPtr, rgbaLen, image.width, image.height));
              });
              return;
            }
            deliver(w, waiters, handle => w.renderer_provide(handle, urlPtr, urlLen, dataPtr, dataLen, bytes === null ? 0 : 1));
          });
        });
        this.reportFailures(waiters.keys());
      }).finally(created.forget);
      // A later loader can throw synchronously before Promise.all attaches.
      created.request.catch(() => {});
      core.pending.set(url, created);
      entry = created;
    }
    if (glyphs) (entry.glyphWaiters ??= new Set()).add(glyphs);
    return waitFor(entry, downloads);
  }

  /** Tell the host about unreadable resources, once for all cores that were given the same one. */
  private reportFailures(cores: Iterable<Core>): void {
    const { wasm: w, settings: { onResourceError } } = this;
    if (!onResourceError || !w.renderer_take_failures) return;
    const failures = new Map<string, ResourceFailure>();
    for (const core of cores) {
      if (released(core) || !w.renderer_take_failures(core.handle)) continue;
      for (const failure of JSON.parse(outputText(w)) as ResourceFailure[]) failures.set(failure.message, failure);
    }
    for (const failure of failures.values()) onResourceError(failure);
  }

  // Needs no I/O, so it happens as soon as a tile brings new text, often while other tiles are loading.
  drawIdeographs(core: Core, { font: css, glyphs: store }: { font: IdeographFont; glyphs: Ideographs }): void {
    const w = this.wasm;
    const count = w.renderer_local_glyph_needs!(core.handle);
    if (!count) return;
    for (const { font, codepoints } of readGlyphNeeds(w, count)) {
      const glyphs = store.draw(font, css, codepoints);
      withText(w, font, (fontPtr, fontLen) => withBytes(w, glyphs, (ptr, len) => {
        if (!w.renderer_provide_local_glyphs!(core.handle, fontPtr, fontLen, ptr, len)) throw new Error('Invalid local glyphs');
      }));
    }
  }

  followGlyphs(
    core: Core,
    requests: GlyphRequest[],
    ticket: number,
    notify: () => void,
    optional: boolean,
  ): void {
    const fonts = requests.map(r => r.font);
    const key = `glyphs:${fonts.join('\0')}`;
    if (this.postponed(core, key)) return optional ? undefined : this.scheduleRetry(core, notify);
    for (const batch of this.acquireGlyphBatches(core, requests)) {
      const existing = core.subscriptions?.get(batch);
      if (existing) {
        batch.waiters.set(core, Math.max(batch.waiters.get(core) ?? 0, ticket));
        existing.needed = true;
        continue;
      }
      const controller = new AbortController();
      const downloads = new RenderDownloads(controller.signal);
      join(batch, core, ticket);
      const waited = waitFor(batch, downloads);
      this.watch(core, batch, waited, downloads, { glyphFonts: fonts, needed: true, controller }, key, notify, optional);
    }
  }

  // Deduplicate in-flight code points across overlapping renders, delivering each batch with the
  // exact code points it requested so concurrent renders cannot lose or misattribute glyphs.
  fetchGlyphBatches(core: Core, requests: GlyphRequest[], ticket: number, downloads?: RenderDownloads): Promise<void>[] {
    throwIfAborted(downloads?.signal);
    const batches = this.acquireGlyphBatches(core, requests);
    for (const batch of batches) join(batch, core, ticket);
    return batches.map(batch => waitFor(batch, downloads));
  }

  private acquireGlyphBatches(core: Core, requests: GlyphRequest[]): PendingGlyphBatch[] {
    const matched = new Set<PendingGlyphBatch>();
    const remaining: GlyphRequest[] = [];
    for (const req of requests) {
      const missing: number[] = [];
      for (const cp of req.codepoints) {
        let coveredBy: PendingGlyphBatch | undefined;
        for (const batch of core.pendingGlyphs) {
          if (batch.covered.get(req.font)?.has(cp)) {
            coveredBy = batch;
            break;
          }
        }
        if (coveredBy) matched.add(coveredBy);
        else missing.push(cp);
      }
      if (missing.length) remaining.push({ font: req.font, codepoints: missing });
    }
    const batches: PendingGlyphBatch[] = [...matched];
    if (remaining.length) {
      const w = this.wasm;
      const controller = new AbortController();
      const waiters = new Map<Core, number>();
      const covered = new Map(remaining.map(r => [r.font, new Set(r.codepoints)]));
      // Pass fresh copies so a loader mutating its arguments cannot corrupt our record.
      const snapshot = remaining.map(r => ({ font: r.font, codepoints: [...r.codepoints] }));
      const created: PendingGlyphBatch = {
        requests: remaining,
        covered,
        waiters,
        controller,
        liveWaiters: 0,
        forget: () => core.pendingGlyphs.delete(created),
        request: Promise.resolve(),
      };
      created.request = this.settings.loadGlyphs!(snapshot, controller.signal).then((responses) => {
        if (controller.signal.aborted || brokenInstances.has(w) || this.isDisposed()) return;
        if (!Array.isArray(responses) || responses.length !== remaining.length) {
          throw new TypeError(`loadGlyphs must return an array of length ${remaining.length}`);
        }
        for (let i = 0; i < responses.length; i++) {
          const item = responses[i];
          if (item !== null && !(item instanceof Uint8Array)) {
            throw new TypeError(`loadGlyphs response at index ${i} must be Uint8Array or null`);
          }
        }
        for (let i = 0; i < remaining.length; i++) {
          const { font, codepoints } = remaining[i]!;
          const bytes = responses[i]!;
          const fontBytes = encoder.encode(font);
          const cpBytes = packCodepoints(codepoints);
          withBytes(w, fontBytes, (fontPtr, fontLen) =>
            withBytes(w, cpBytes, (cpsPtr, cpsLen) =>
              withBytes(w, bytes ?? new Uint8Array(), (dataPtr, dataLen) => {
                deliver(w, waiters, handle => w.renderer_provide_glyphs!(
                  handle, fontPtr, fontLen, cpsPtr, cpsLen, dataPtr, dataLen, bytes === null ? 0 : 1));
              }),
            ),
          );
        }
      }).finally(created.forget);
      core.pendingGlyphs.add(created);
      batches.push(created);
    }
    return batches;
  }
}
