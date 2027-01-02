// Runs MapLibre GL JS without WebGL. The map gets a WebGL2 context that does nothing, and ml2drender
// can paint the same canvas once the map has settled. GL JS still does everything else: the camera,
// tiles, events and feature queries.
//
// The Playwright entry point sends this file to the page as a classic script. It must not import
// anything at run time.
import type { FeatureIdentifier, Map as GLMap, StyleSpecification } from 'maplibre-gl';

export interface InstallOptions {
  /**
   * `settled` (default) paints the map with ml2drender when it stops changing. `none` paints nothing.
   * `webgl` leaves maps alone, to undo an earlier `install` for a while.
   */
  mode?: 'settled' | 'none' | 'webgl';
  /** URL of `@ml2d/render/renderer.wasm`. Required for `settled`. */
  wasm?: string | URL;
  /** Schemes the app registers with `addProtocol`, such as `pmtiles`. Install before the app registers them. */
  protocols?: readonly string[];
}

/** Starts the message of every error this package reports to the page. */
export const ERROR_PREFIX = '@ml2d/testing: ';

type ProtocolHandler = (request: object, controller: AbortController) => Promise<{ data: unknown }>;

/** What the app does not expose and this reads from GL JS. Checked in CI for each supported version. */
interface Internals {
  painter: { context: unknown; render(...args: unknown[]): void };
  style: {
    tileManagers: Record<string, { used: boolean; prepare(context: unknown): void }>;
    imageManager: {
      images: Record<string, GLImage>;
      beginFrame(): void;
    };
    glyphManager: { entries: Record<string, { glyphs: object; requests: Record<number, Promise<Record<number, GLGlyph | null>>> }> };
  };
  _requestManager: { transformRequest(url: string, type: string): RequestParameters | Promise<RequestParameters> };
  _containerDimensions(): number[];
  _fadeDuration: number;
  _crossSourceCollisions: boolean;
  _zoomLevelsToOverscale: number | undefined;
}
type RequestParameters = { url: string } & Pick<RequestInit, 'method' | 'headers' | 'body' | 'credentials' | 'cache'>;
interface GLImage {
  data: { width: number; height: number; data: Uint8Array };
  pixelRatio: number;
  sdf: boolean;
  stretchX?: [number, number][];
  stretchY?: [number, number][];
  content?: number[];
  textFitWidth?: string;
  textFitHeight?: string;
  version?: number;
  isWebGLImage?: boolean;
}
interface GLGlyph {
  id: number;
  bitmap: { width: number; height: number; data: Uint8Array };
  metrics: { width: number; height: number; left: number; top: number; advance: number; isDoubleResolution?: boolean };
}

interface Wasm {
  memory: WebAssembly.Memory;
  alloc(len: number): number;
  dealloc(ptr: number, len: number): void;
  out_ptr(): number;
  out_len(): number;
  renderer_new(ptr: number, len: number, ...view: number[]): number;
  renderer_set_gl_js_line_breaks(handle: number, enabled: number): void;
  renderer_set_gl_js_compat?(handle: number, enabled: number): void;
  renderer_free(handle: number): void;
  renderer_set_style(handle: number, ptr: number, len: number): number;
  renderer_set_view(handle: number, ...view: number[]): number | void;
  renderer_set_pitch?(handle: number, pitch: number): number;
  renderer_set_max_zoom(handle: number, maxZoom: number): void;
  renderer_set_global_state(handle: number, ptr: number, len: number): number;
  renderer_set_feature_states(handle: number, ptr: number, len: number): number;
  renderer_add_image(handle: number, ...args: number[]): number;
  renderer_remove_image(handle: number, ptr: number, len: number): number;
  renderer_needs(handle: number): number;
  renderer_provide(handle: number, url: number, urlLen: number, data: number, dataLen: number, found: number): void;
  renderer_render(handle: number, oldest: number): number;
}

interface Installed {
  mode: 'settled' | 'none' | 'webgl';
  compile(): Promise<WebAssembly.Module>;
  handlers: Map<string, ProtocolHandler>;
}

type CachedResponse = { ok: true; data: Uint8Array } | { ok: false } | { aborted: true };

interface ResourceTap {
  get(url: string): Promise<CachedResponse> | undefined;
  record(url: string, entry: Promise<CachedResponse>): void;
  clear(url: string, entry: Promise<CachedResponse>): void;
  rawFetch: typeof fetch;
}

const MAX_CAPTURED_ENTRIES = 512;

/**
 * The latest `install` decides about new maps. The page can hold two copies of this module (Vite
 * bundles the one a test imports, but not the one of a setup file), so they share this.
 */
const shared = ((globalThis as { [key: symbol]: unknown })[Symbol.for('@ml2d/testing')] ??= {}) as
  { current?: Installed; unpatch?: () => void; tap?: ResourceTap };

/**
 * Take over every map the page creates from now on. Call it before the app creates one.
 * Anything that would make the picture wrong is reported as an uncaught error, which fails the test.
 *
 * @returns a function that goes back to what was installed before
 */
export function install({ mode = 'settled', wasm, protocols = [] }: InstallOptions = {}): () => void {
  if (mode === 'settled' && !wasm) throw new TypeError(`${ERROR_PREFIX}the 'settled' mode needs the URL of renderer.wasm`);
  const previous = shared.current;
  let compiled: Promise<WebAssembly.Module> | undefined;
  const handlers = new Map(previous?.handlers);
  shared.unpatch ??= patch();
  shared.current = {
    mode,
    handlers,
    compile: () => compiled ??= WebAssembly.compileStreaming((shared.tap?.rawFetch ?? fetch)(wasm!)),
  };
  const unwatch = protocols.map((scheme) =>
    watch(scheme, (owner, value) => {
      if (typeof value !== 'function') return;
      const raw = value as ProtocolHandler;
      handlers.set(scheme, raw);
      const wrapped: ProtocolHandler = async (request, controller) => {
        const url = (request as { url?: unknown } | undefined)?.url;
        const tap = shared.tap;
        if (!tap || typeof url !== 'string' || !url.startsWith(`${scheme}://`) || shared.current?.mode !== 'settled') {
          return raw(request, controller);
        }
        let resolve!: (result: CachedResponse) => void;
        const entry = new Promise<CachedResponse>((r) => { resolve = r; });
        tap.record(url, entry);
        try {
          const result = await raw(request, controller);
          const bytes = protocolBytes(result?.data);
          resolve(bytes ? { ok: true, data: bytes } : { ok: false });
          return result;
        } catch (error) {
          if (controller?.signal?.aborted || (error instanceof DOMException && error.name === 'AbortError')) {
            tap.clear(url, entry);
            resolve({ aborted: true });
          } else {
            resolve({ ok: false });
          }
          throw error;
        }
      };
      Object.defineProperty(owner, scheme, { value: wrapped, writable: true, configurable: true, enumerable: true });
    }));

  return () => {
    for (const stop of unwatch) stop();
    shared.current = previous;
    if (!previous) {
      shared.unpatch?.();
      shared.unpatch = undefined;
    }
  };
}

/** Copy protocol payload bytes before GL JS transfers any underlying ArrayBuffer to a worker. */
function protocolBytes(data: unknown): Uint8Array | undefined {
  if (data instanceof ArrayBuffer) return new Uint8Array(data.slice(0));
  if (ArrayBuffer.isView(data)) return new Uint8Array(data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength));
  if (typeof data === 'string') return encoder.encode(data);
  return data !== undefined && data !== null ? encoder.encode(JSON.stringify(data)) : undefined;
}

/** Script injected at the front of a worker to forward its GET fetch responses back to the page. */
function workerTapScript(baseHref: string): string {
  return `(() => {
    const base = ${JSON.stringify(baseHref)};
    const origFetch = self.fetch.bind(self);
    let port;
    let nextId = 1;
    const queued = [];
    const send = (msg, transfer) => {
      if (port) port.postMessage(msg, transfer);
      else queued.push([msg, transfer]);
    };
    self.addEventListener('message', (e) => {
      if (e.data && e.data.__ml2dTestingPort) {
        port = e.data.__ml2dTestingPort;
        e.stopImmediatePropagation();
        port.postMessage({ type: 'ready' });
        for (const [msg, transfer] of queued.splice(0)) port.postMessage(msg, transfer);
      }
    }, true);
    self.fetch = function(input, init) {
      const req = input instanceof Request ? input : null;
      const method = ((init && init.method) || (req && req.method) || 'GET').toUpperCase();
      const raw = typeof input === 'string' ? input : input instanceof URL ? input.href : req && req.url;
      let url;
      if (method === 'GET' && raw) {
        try { url = new URL(raw, base).href; } catch {}
      }
      const signal = (init && init.signal) || (req && req.signal);
      const id = url ? nextId++ : 0;
      if (id) send({ type: 'start', id, url });
      const promise = origFetch(input, init);
      if (id) {
        promise.then((res) => {
          if (!res.ok) { send({ type: 'done', id, ok: false }); return; }
          if (res.type === 'opaque') { send({ type: 'abort', id }); return; }
          let clone;
          try { clone = res.clone(); } catch { send({ type: 'abort', id }); return; }
          clone.arrayBuffer().then(
            (buf) => send({ type: 'done', id, ok: true, buf }, [buf]),
            () => send({ type: 'abort', id }),
          );
        }, (err) => {
          if ((signal && signal.aborted) || (err && err.name === 'AbortError')) send({ type: 'abort', id });
          else send({ type: 'done', id, ok: false });
        });
      }
      return promise;
    };
  })();`;
}

/**
 * Call `seen` for every assignment to the property `name` of any object. Nothing leads from the page
 * to a map or a protocol that the app does not expose. A setter on Object.prototype sees GL JS assign
 * them, and leaves an ordinary property behind.
 */
function watch(name: string, seen: (owner: object, value: unknown) => void): () => void {
  const previous = Object.getOwnPropertyDescriptor(Object.prototype, name);
  Object.defineProperty(Object.prototype, name, {
    configurable: true,
    get() { return undefined; },
    set(this: object, value: unknown) {
      Object.defineProperty(this, name, { value, writable: true, configurable: true, enumerable: true });
      seen(this, value);
    },
  });
  return () => {
    delete (Object.prototype as Record<string, unknown>)[name];
    if (previous) Object.defineProperty(Object.prototype, name, previous);
  };
}

/** Give maps a context that does nothing, capture GL JS fetches, and find each map by the context it was given. */
function patch(): () => void {
  const captured = new Map<string, Promise<CachedResponse>>();
  const record = (url: string, entry: Promise<CachedResponse>) => {
    captured.delete(url);
    captured.set(url, entry);
    if (captured.size > MAX_CAPTURED_ENTRIES) captured.delete(captured.keys().next().value!);
  };
  const clear = (url: string, entry: Promise<CachedResponse>) => {
    if (captured.get(url) === entry) captured.delete(url);
  };

  const origFetch = globalThis.fetch;
  const rawFetch: typeof fetch = (input, init) => origFetch.call(globalThis, input, init);
  shared.tap = { get: (url) => captured.get(url), record, clear, rawFetch };

  globalThis.fetch = function (input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
    const promise = origFetch.call(this, input, init);
    if (shared.current?.mode !== 'settled') return promise;
    const req = input instanceof Request ? input : undefined;
    const method = (init?.method ?? req?.method ?? 'GET').toUpperCase();
    if (method !== 'GET') return promise;
    const rawUrl = typeof input === 'string' ? input : input instanceof URL ? input.href : req?.url;
    if (!rawUrl) return promise;
    let url: string;
    try { url = new URL(rawUrl, location.href).href; } catch { return promise; }
    const signal = init?.signal ?? req?.signal;
    let entry!: Promise<CachedResponse>;
    entry = promise.then(async (response): Promise<CachedResponse> => {
      if (!response.ok) return { ok: false };
      if (response.type === 'opaque') { clear(url, entry); return { aborted: true }; }
      try {
        return { ok: true, data: new Uint8Array(await response.clone().arrayBuffer()) };
      } catch {
        clear(url, entry);
        return { aborted: true };
      }
    }, (error: unknown): CachedResponse => {
      if (signal?.aborted || (error instanceof DOMException && error.name === 'AbortError')) {
        clear(url, entry);
        return { aborted: true };
      }
      return { ok: false };
    });
    record(url, entry);
    return promise;
  };

  const OrigWorker = globalThis.Worker;
  if (typeof OrigWorker === 'function') {
    const PatchedWorker = function Worker(this: unknown, scriptURL: string | URL, options?: WorkerOptions) {
      if (shared.current?.mode !== 'settled') return new OrigWorker(scriptURL, options);
      let target: string;
      try { target = new URL(String(scriptURL), location.href).href; } catch { return new OrigWorker(scriptURL, options); }
      const setup = workerTapScript(location.href);
      const blobUrls: string[] = [];
      let entryUrl: string;
      if (options?.type === 'module') {
        const setupUrl = URL.createObjectURL(new Blob([setup], { type: 'text/javascript' }));
        entryUrl = URL.createObjectURL(new Blob([`import ${JSON.stringify(setupUrl)};\nimport ${JSON.stringify(target)};\n`], { type: 'text/javascript' }));
        blobUrls.push(setupUrl, entryUrl);
      } else {
        entryUrl = URL.createObjectURL(new Blob([`${setup}\nimportScripts(${JSON.stringify(target)});\n`], { type: 'text/javascript' }));
        blobUrls.push(entryUrl);
      }
      let worker: Worker;
      try {
        worker = new OrigWorker(entryUrl, options);
      } catch {
        for (const url of blobUrls) URL.revokeObjectURL(url);
        return new OrigWorker(scriptURL, options);
      }
      const channel = new MessageChannel();
      const pending = new Map<number, { url: string; entry: Promise<CachedResponse>; resolve: (value: CachedResponse) => void }>();
      const revoke = () => { for (const url of blobUrls.splice(0)) URL.revokeObjectURL(url); };
      const abortAll = () => {
        revoke();
        for (const item of pending.values()) {
          clear(item.url, item.entry);
          item.resolve({ aborted: true });
        }
        pending.clear();
        channel.port1.close();
      };
      worker.addEventListener('error', revoke, { once: true });
      const terminate = worker.terminate.bind(worker);
      worker.terminate = () => { abortAll(); terminate(); };
      channel.port1.onmessage = ({ data: msg }: MessageEvent<{ type: string; id?: number; url?: string; ok?: boolean; buf?: ArrayBuffer }>) => {
        if (msg.type === 'ready') { revoke(); return; }
        if (msg.type === 'start' && msg.id && msg.url) {
          let resolve!: (value: CachedResponse) => void;
          const entry = new Promise<CachedResponse>((r) => { resolve = r; });
          pending.set(msg.id, { url: msg.url, entry, resolve });
          record(msg.url, entry);
        } else if (msg.type === 'done' && msg.id) {
          const item = pending.get(msg.id);
          if (!item) return;
          pending.delete(msg.id);
          item.resolve(msg.ok ? { ok: true, data: msg.buf ? new Uint8Array(msg.buf) : new Uint8Array() } : { ok: false });
        } else if (msg.type === 'abort' && msg.id) {
          const item = pending.get(msg.id);
          if (!item) return;
          pending.delete(msg.id);
          clear(item.url, item.entry);
          item.resolve({ aborted: true });
        }
      };
      worker.postMessage({ __ml2dTestingPort: channel.port2 }, [channel.port2]);
      return worker;
    } as unknown as typeof Worker;
    PatchedWorker.prototype = OrigWorker.prototype;
    globalThis.Worker = PatchedWorker;
  }

  const contexts = new Map<object, { installed: Installed; attached: boolean }>();
  const taken = new WeakMap<HTMLCanvasElement, object>();
  const getContext = HTMLCanvasElement.prototype.getContext as (this: HTMLCanvasElement, type: string, attributes?: unknown) => unknown;
  HTMLCanvasElement.prototype.getContext = function (this: HTMLCanvasElement, type: string, attributes?: unknown) {
    const known = type === 'webgl2' && taken.get(this);
    if (known) return known;
    const { current } = shared;
    if (!current || current.mode === 'webgl' || type !== 'webgl2' || !this.classList.contains('maplibregl-canvas')) {
      return getContext.call(this, type, attributes);
    }
    const context = nullContext(this, attributes);
    const entry = { installed: current, attached: false };
    taken.set(this, context);
    contexts.set(context, entry);
    // The Map constructor asks for the context and assigns `this.painter` before it returns.
    setTimeout(() => {
      contexts.delete(context);
      if (!entry.attached) report(`cannot find the map behind its canvas. This version of MapLibre GL JS may not be supported.`);
    });
    return context;
  } as typeof HTMLCanvasElement.prototype.getContext;

  const unwatch = watch('painter', (owner, value) => {
    const entry = contexts.get((value as { context?: { gl?: object } } | undefined)?.context?.gl ?? {});
    if (!entry || !('getCanvas' in owner)) return;
    entry.attached = true;
    const map = owner as GLMap & Internals;
    if (parseInt(map.version) < 6) {
      report(`MapLibre GL JS ${map.version} is not supported. Use 6.22 or later, or WebGL for this test.`);
      return;
    }
    // The rest of the constructor runs first. The map renders for the first time after that.
    queueMicrotask(() => {
      map._fadeDuration = 0;
      keepPreparing(map, entry.installed.mode === 'settled' ? paintSettled(map, entry.installed) : undefined);
    });
  });
  return () => {
    HTMLCanvasElement.prototype.getContext = getContext as typeof HTMLCanvasElement.prototype.getContext;
    globalThis.fetch = origFetch;
    if (typeof OrigWorker === 'function') globalThis.Worker = OrigWorker;
    captured.clear();
    shared.tap = undefined;
    unwatch();
  };
}

/**
 * GL JS leaves `render` at once when the context is lost. Do what the rest of the map waits for:
 * image, canvas and video sources count as loaded only once they are prepared. Then `paint`.
 */
function keepPreparing(map: GLMap & Internals, paint?: () => void): void {
  const { painter } = map;
  const render = painter.render;
  painter.render = function (...args) {
    render.apply(this, args);
    map.style.imageManager.beginFrame();
    for (const tileManager of Object.values(map.style.tileManagers)) {
      if (tileManager.used) tileManager.prepare(painter.context);
    }
    paint?.();
  };
}

function report(message: string): void {
  reportError(new Error(ERROR_PREFIX + message));
}

/** A WebGL2 context whose calls do nothing. It says it is lost, so GL JS neither draws nor compiles shaders. */
function nullContext(canvas: HTMLCanvasElement, attributes: unknown): object {
  const constants = WebGL2RenderingContext as unknown as Record<string, unknown>;
  const members: Record<string, unknown> = {
    canvas,
    isContextLost: () => true,
    getExtension: () => null,
    getContextAttributes: () => attributes,
    getParameter: (name: number) => name === WebGL2RenderingContext.MAX_TEXTURE_SIZE ? 16384 : 0,
    // Only GL JS 5 asks. Its map then loads, and the test fails with the error about its version, not with a timeout.
    checkFramebufferStatus: () => WebGL2RenderingContext.FRAMEBUFFER_COMPLETE,
  };
  return new Proxy(members, {
    get(target, key) {
      if (key === 'drawingBufferWidth') return canvas.width;
      if (key === 'drawingBufferHeight') return canvas.height;
      if (typeof key !== 'string') return undefined;
      if (key in constants) return constants[key];
      return target[key] ??= key.startsWith('create') ? () => ({}) : () => undefined;
    },
  });
}

/** Glyph ranges are asked for under this scheme and answered from the glyphs GL JS has loaded. */
const GLYPHS = 'ml2drender-glyphs://';
/** The renderer's glyphs URL. With the style's own: after `setGlyphs` GL JS loads its labels again, and the renderer drops its glyphs. */
const glyphsTemplate = (style: StyleSpecification) =>
  `${GLYPHS}${encodeURIComponent(typeof style.glyphs === 'string' ? style.glyphs : '')}/{fontstack}/{range}`;
/** The font stack and the range of a URL made from that template. */
function glyphRange(url: string): [stack: string, range: string] {
  const path = url.slice(url.indexOf('/', GLYPHS.length) + 1);
  const slash = path.lastIndexOf('/');
  return [path.slice(0, slash), path.slice(slash + 1)];
}
/** Image sources, by their ID. Answered with the image GL JS has. */
const IMAGES = 'ml2drender-image://';
/** Set on the canvas after painting. Resizing a canvas clears it and resets this, even if the size stays the same. */
const PAINTED = 'copy';
/** Ends the URLs of a source with new content, so that the renderer asks for them again. */
const REFRESH = '#ml2drender-refresh-';
const encoder = new TextEncoder();
const decoder = new TextDecoder();

/** Paint the map with ml2drender when it has settled. Returns what to do after each `render` of GL JS. */
function paintSettled(map: GLMap & Internals, { compile, handlers }: Installed): () => void {
  let wasm: Wasm | undefined;
  let handle = 0;
  /** The canvas is out of date. GL JS must not report `load` or `idle` yet. */
  let pending = true;
  let removed = false;
  /** What the renderer has been given. */
  const sent = { style: '', sprite: '', globalState: '', featureStates: '', view: '', pitch: NaN, maxZoom: NaN };
  const sentImages = new Map<string, GLImage>();
  const sentVersions = new Map<string, number>();
  /** Requests on their way, and those among them that the current view waits for. */
  const requested = new Set<string>();
  const needed = new Set<string>();
  /** How often a source got new content under the same URLs. */
  const refreshes = new Map<string, number>();
  /** Images that came with the style's sprite. */
  const spriteImages = new Set<string>();
  const reported = new Set<string>();
  /** Features the app has given a state. GL JS merges the changes. */
  const stateful = new Map<string, FeatureIdentifier>();

  const fail = (message: string) => {
    if (reported.has(message)) return;
    reported.add(message);
    report(message);
  };
  const failUnsupported = (what: string) =>
    fail(`${what} cannot be drawn without WebGL. Use WebGL for this test, or the 'none' mode if it does not look at the map.`);

  const withBytes = <T>(w: Wasm, bytes: Uint8Array, call: (ptr: number, len: number) => T): T => {
    const len = bytes.byteLength;
    if (!len) return call(0, 0);
    if (len > 0x7fff_ffff) throw new RangeError('Wasm input is too large');
    const ptr = w.alloc(len) >>> 0;
    if (!ptr) throw new RangeError(`Cannot allocate ${len} input bytes in Wasm`);
    try {
      new Uint8Array(w.memory.buffer, ptr, len).set(bytes);
      return call(ptr, len);
    } finally { w.dealloc(ptr, len); }
  };
  const withText = <T>(w: Wasm, text: string, call: (ptr: number, len: number) => T): T => withBytes(w, encoder.encode(text), call);
  const output = (w: Wasm) => new Uint8Array(w.memory.buffer, w.out_ptr(), w.out_len()).slice();
  const check = (w: Wasm, ok: number) => { if (!ok) throw new Error(decoder.decode(output(w))); };

  /** Whether GL JS accepts a state for the feature. It fires an error event otherwise. */
  const hasState = ({ source, sourceLayer, id }: FeatureIdentifier) => {
    const type = map.getSource(source)?.type;
    return type !== undefined && id !== undefined && (type !== 'vector' || !!sourceLayer);
  };
  const setFeatureState = map.setFeatureState;
  map.setFeatureState = function (feature, state) {
    if (hasState(feature)) stateful.set(JSON.stringify([feature.source, feature.sourceLayer, feature.id]), { ...feature });
    return setFeatureState.call(this, feature, state);
  };

  const refresh = (source: string) => refreshes.set(source, (refreshes.get(source) ?? 0) + 1);
  const refreshTiles = map.refreshTiles;
  map.refreshTiles = function (source, tiles) {
    refreshTiles.call(this, source, tiles);
    refresh(source);
  };
  // A tiled source announces its metadata once, and again after `setTiles` or `setUrl`.
  const announced = new WeakSet<object>();
  map.on('sourcedata', ({ sourceId, sourceDataType }) => {
    const source = map.getSource(sourceId);
    if (sourceDataType !== 'metadata' || !source || !['vector', 'raster', 'raster-dem'].includes(source.type)) return;
    if (announced.has(source)) refresh(sourceId);
    announced.add(source);
  });
  /** What each source was when the renderer last got the style. The app can replace a source with an equal one. */
  const sourceObjects = new Map<string, unknown>();
  const sourceImage = (id: string) => (map.getSource(id) as { image?: CanvasImageSource } | undefined)?.image;

  // Nothing is painted while the camera moves, so nothing is worth waiting for either.
  const loaded = map.loaded;
  map.loaded = () => loaded.call(map) && (!pending || map.isMoving());

  /** The style as the renderer gets it. */
  const rendererStyle = (style: StyleSpecification): string => {
    const sources: Record<string, object> = { ...style.sources };
    for (const [id, source] of Object.entries(style.sources)) {
      // An image source can also get a new image without a new URL, or have no URL at all.
      const content = source.type === 'image' ? sourceImage(id) : map.getSource(id);
      if (content && sourceObjects.has(id) && sourceObjects.get(id) !== content) refresh(id);
      if (content) sourceObjects.set(id, content);
      const mark = refreshes.has(id) ? `${REFRESH}${refreshes.get(id)}` : '';
      const { url, tiles } = source as { url?: string; tiles?: string[] };
      sources[id] = {
        ...source,
        ...source.type === 'image' ? { url: `${IMAGES}${encodeURIComponent(id)}${mark}` } : url && { url: url + mark },
        ...tiles && { tiles: tiles.map((tile) => tile + mark) },
      };
    }
    return JSON.stringify({ ...style, sources, glyphs: glyphsTemplate(style) });
  };

  /** Bring the renderer up to date with the map. Returns whether anything changed. */
  const synchronize = (w: Wasm, style: StyleSpecification, view: number[], pitch: number): boolean => {
    let changed = false;
    const styleText = rendererStyle(style);
    if (styleText !== sent.style) {
      withText(w, styleText, (ptr, len) => {
        if (handle) check(w, w.renderer_set_style(handle, ptr, len));
        else {
          check(w, handle = w.renderer_new(ptr, len, ...view));
          if (w.renderer_set_gl_js_compat) w.renderer_set_gl_js_compat(handle, 1);
          else w.renderer_set_gl_js_line_breaks(handle, 1);
        }
      });
      const sprite = JSON.stringify(style.sprite) ?? '';
      if (sprite !== sent.sprite) {
        // The renderer drops every image with the old sprite.
        sentImages.clear();
        spriteImages.clear();
      }
      Object.assign(sent, { style: styleText, sprite, globalState: '', featureStates: '' });
      changed = true;
    }

    const { imageManager } = map.style;
    // An image from a sprite has the key `spriteData`, also after GL JS has unpacked it. GL JS has
    // called `render` of the images that tiles use by now (`painter.render`, `keepPreparing`).
    const images = new Map(Object.entries(imageManager.images).filter(([, image]) => !('spriteData' in image)));
    for (const [id, image] of sentImages) {
      if (images.get(id) === image && sentVersions.get(id) === image.version) continue;
      withText(w, id, (ptr, len) => check(w, w.renderer_remove_image(handle, ptr, len)));
      sentImages.delete(id);
      changed = true;
    }
    for (const [id, image] of images) {
      if (sentImages.has(id)) continue;
      if (spriteImages.has(id)) {
        failUnsupported(`The replaced sprite image '${id}'`);
        continue;
      }
      const { data, version = 0, pixelRatio, sdf, stretchX, stretchY, content, textFitWidth, textFitHeight } = image;
      const options = { pixelRatio, sdf, stretchX, stretchY, content, textFitWidth, textFitHeight };
      withText(w, id, (n, nl) => withBytes(w, data.data, (d, dl) => withText(w, JSON.stringify(options), (o, ol) =>
        check(w, w.renderer_add_image(handle, n, nl, d, dl, data.width, data.height, o, ol)))));
      sentImages.set(id, image);
      sentVersions.set(id, version);
      changed = true;
    }

    const globalState = JSON.stringify(map.getGlobalState?.() ?? {});
    if (globalState !== sent.globalState) {
      withText(w, globalState, (ptr, len) => check(w, w.renderer_set_global_state(handle, ptr, len)));
      sent.globalState = globalState;
      changed = true;
    }
    const featureStates = JSON.stringify([...stateful.values()]
      .filter(hasState)
      .map(({ source, sourceLayer, id }) => ({ source, sourceLayer, id, state: map.getFeatureState({ source, sourceLayer, id }) ?? {} }))
      .filter(({ state }) => Object.keys(state).length));
    if (featureStates !== sent.featureStates) {
      withText(w, featureStates, (ptr, len) => check(w, w.renderer_set_feature_states(handle, ptr, len)));
      sent.featureStates = featureStates;
      changed = true;
    }

    const maxZoom = map.getMaxZoom();
    if (maxZoom !== sent.maxZoom) {
      w.renderer_set_max_zoom(handle, maxZoom);
      sent.maxZoom = maxZoom;
      changed = true;
    }

    const viewText = view.join();
    if (viewText !== sent.view) {
      if (w.renderer_set_view(handle, ...view) === 0) check(w, 0);
      sent.view = viewText;
      changed = true;
    }

    if (pitch !== sent.pitch) {
      if (pitch > 0 && !w.renderer_set_pitch) throw new Error('This renderer.wasm build does not support pitched views');
      if (pitch > 60 && !w.renderer_set_gl_js_compat) throw new Error('This renderer.wasm build does not support GL JS steep-pitch compatibility');
      if (w.renderer_set_pitch && !w.renderer_set_pitch(handle, pitch)) throw new Error(`Unsupported pitch ${pitch}`);
      sent.pitch = pitch;
      changed = true;
    }
    return changed;
  };

  const load = async (w: Wasm, url: string, style: StyleSpecification) => {
    requested.add(url);
    let data: Uint8Array | undefined;
    try {
      const [address] = url.split(REFRESH);
      if (url.startsWith(GLYPHS)) data = await loadGlyphs(url, style);
      else if (url.startsWith(IMAGES)) data = await loadImage(decodeURIComponent(address.slice(IMAGES.length)), style);
      else data = await asReadableImage(await loadResource(address, resourceType(address, style)));
    } catch {
      // GL JS reports its own failed request for the same resource, and draws the map without it.
    }
    requested.delete(url);
    if (removed || !wasm) return;
    try {
      withText(w, url, (u, ul) => withBytes(w, data ?? new Uint8Array(), (d, dl) => w.renderer_provide(handle, u, ul, d, dl, data ? 1 : 0)));
    } catch (error) {
      // The renderer may have stopped half way. It is not used again, nor freed.
      wasm = undefined;
      pending = false;
      fail(`cannot draw the map. ${error instanceof Error ? error.message : error}`);
      map.triggerRepaint();
      return;
    }
    // Requests for earlier views may still be on their way.
    if (needed.delete(url) && !needed.size) map.triggerRepaint();
  };

  const loadImage = async (id: string, style: StyleSpecification): Promise<Uint8Array | undefined> => {
    const { url } = style.sources[id] as { url?: string };
    return await encodeImage(sourceImage(id)) ?? (url ? loadResource(url, 'Image') : undefined);
  };

  const loadGlyphs = async (url: string, style: StyleSpecification): Promise<Uint8Array | undefined> => {
    const [stack, range] = glyphRange(url);
    const first = Number(range.split('-')[0]);
    const entry = map.style.glyphManager.entries[stack];
    // The range file as far as GL JS has it, then the glyphs GL JS has drawn or picked from it.
    const file = await entry?.requests[first / 256]?.catch(() => undefined);
    const glyphs = new Map<number, GLGlyph>();
    const single = entry ? cachedGlyphs(entry.glyphs).filter(([text, { id }]) => text === String.fromCodePoint(id)).map(([, glyph]) => glyph) : [];
    for (const glyph of [...Object.values(file ?? {}), ...single]) {
      if (glyph && glyph.id >= first && glyph.id < first + 256) glyphs.set(glyph.id, glyph);
    }
    if (glyphs.size) return encodeGlyphs(stack, range, [...glyphs.values()]);
    if (typeof style.glyphs !== 'string') return undefined;
    return loadResource(style.glyphs.replace('{fontstack}', stack).replace('{range}', range), 'Glyphs');
  };

  const loadResource = async (original: string, type: string): Promise<Uint8Array | undefined> => {
    const { url, ...init } = await map._requestManager.transformRequest(original, type);
    // GL JS looks a protocol up by the scheme as it is written.
    const scheme = /^([a-z][a-z\d+.-]*):\/\//i.exec(url)?.[1];
    const method = (init.method ?? 'GET').toUpperCase();
    const isCustomScheme = scheme !== undefined && !/^(https?|file|blob)$/i.test(scheme);
    const cacheKey = isCustomScheme
      ? url
      : (() => { try { return new URL(url, location.href).href; } catch { return url; } })();
    if (method === 'GET') {
      const cached = await shared.tap?.get(cacheKey);
      if (cached && !('aborted' in cached)) return cached.ok ? cached.data : undefined;
    }
    const handler = scheme === undefined ? undefined : handlers.get(scheme);
    if (handler) {
      const json = type === 'Source' || type === 'SpriteJSON';
      const { data } = await handler({ url, ...init, type: json ? 'json' : 'arrayBuffer' }, new AbortController());
      return protocolBytes(data);
    }
    const fetchFn = shared.tap?.rawFetch ?? fetch;
    const response = await fetchFn(url, init).catch((error: unknown) => {
      // The browser does not know the scheme, so the app has registered it.
      if (isCustomScheme) fail(`the map uses ${scheme}:// URLs. Add '${scheme}' to the protocols option.`);
      throw error;
    });
    return response.ok ? new Uint8Array(await response.arrayBuffer()) : undefined;
  };

  const paint = (w: Wasm) => {
    const canvas = map.getCanvas();
    // Undefined until the style has loaded, which the types leave out.
    const style = map.getStyle() as StyleSpecification | undefined;
    if (!style) return;
    const context = canvas.getContext('2d')!;
    const empty = !canvas.width || !canvas.height;
    const problems = empty ? [] : unsupported(map, style);
    if (empty || problems.length) {
      problems.forEach(failUnsupported);
      context.clearRect(0, 0, canvas.width, canvas.height);
      sent.view = '';
      sent.pitch = NaN;
      pending = false;
      return;
    }

    // GL JS lays the map out in whole CSS pixels, which can differ from the canvas by a fraction of one,
    // and rounds the canvas down in each direction. Cover it in both: `putImageData` crops the rest.
    const ratio = Math.max(canvas.width / parseFloat(canvas.style.width), canvas.height / parseFloat(canvas.style.height));
    const [width, height] = map._containerDimensions();
    const pitch = map.getPitch();
    // The middle of the picture. Padding moves the map's center away from it at pitch 0.
    const { lng, lat } = pitch > 0 ? map.getCenter() : map.unproject([width / 2, height / 2]);
    const view = [lng, lat, map.getZoom(), map.getBearing(), width, height, ratio, 0, 0];
    if (synchronize(w, style, view, pitch) || context.globalCompositeOperation !== PAINTED) pending = true;
    const ready = loaded.call(map);
    if (ready) {
      const { images } = map.style.imageManager;
      for (const [id, image] of Object.entries(images)) if ('spriteData' in image) spriteImages.add(id);
      for (const id of spriteImages) if (!images[id]) failUnsupported(`The removed sprite image '${id}'`);
      // Texts that GL JS has drawn as one shape, such as Devanagari and Thai syllables.
      const combined = Object.values(map.style.glyphManager.entries)
        .flatMap(({ glyphs }) => cachedGlyphs(glyphs).map(([text]) => text).filter((text) => [...text].length > 1));
      const text = combined.length && visibleTexts(map).find((text) =>
        // Glyphs are cached after `text-transform`, which the evaluated label does not have.
        combined.some((cluster) => [text, text.toUpperCase(), text.toLowerCase()].some((label) => label.includes(cluster))));
      if (text) failUnsupported(`The label ${JSON.stringify(text)}, whose characters combine into one shape,`);
    }
    if (!pending) return;

    if (w.renderer_needs(handle)) {
      needed.clear();
      // Wait for GL JS to finish its own fetches so ml2drender can reuse them instead of fetching twice.
      if (!ready) return;
      for (const url of decoder.decode(output(w)).split('\n')) {
        needed.add(url);
        if (!requested.has(url)) void load(w, url, style);
      }
      return;
    }
    // GL JS renders again when the tiles it is waiting for arrive.
    if (!ready) return;
    check(w, w.renderer_render(handle, 0));
    const pixels = new Uint8ClampedArray(output(w).buffer);
    context.putImageData(new ImageData(pixels, Math.round(width * ratio)), 0, 0);
    context.globalCompositeOperation = PAINTED;
    pending = false;
  };

  map.once('remove', () => {
    removed = true;
    if (wasm && handle) wasm.renderer_free(handle);
  });
  compile().then((module) => {
    // Match the default memory in the Wasm binding. This script runs without imports.
    const initial = WebAssembly.Module.exports(module).some(e => e.name === 'style_compile_with_local_glyphs') ? 32 : 24;
    const memory = new WebAssembly.Memory({ initial, maximum: 2048 });
    // This classic script cannot import markWordStarts from the Wasm binding.
    let segmenter: Intl.Segmenter | undefined;
    function word_starts(ptr: number, len: number) {
      try {
        if (typeof Intl !== 'object' || !Intl.Segmenter) return 0;
        segmenter ??= new Intl.Segmenter('und', { granularity: 'word' });
        const units = new Uint16Array(memory.buffer, ptr >>> 0, len);
        let text = '';
        for (const unit of units) text += String.fromCharCode(unit);
        const starts = Array.from(segmenter.segment(text), s => s.index);
        units.fill(0);
        for (const start of starts) units[start] = 1;
        return 1;
      } catch {
        return 0;
      }
    }
    return WebAssembly.instantiate(module, { env: { memory }, ml2drender: { word_starts } });
  }).then((instance) => {
    if (removed) return;
    wasm = instance.exports as unknown as Wasm;
    map.triggerRepaint();
  }, (error) => {
    fail(`cannot load renderer.wasm. ${error}`);
    pending = false;
    if (!removed) map.triggerRepaint();
  });

  return () => {
    if (!wasm || map.isMoving()) return;
    try {
      paint(wasm);
    } catch (error) {
      fail(`cannot draw the map. ${error instanceof Error ? error.message : error}`);
      pending = false;
    }
  };
}

/** `2 atan(1 / 3)`, in degrees. */
const DEFAULT_FOV = 36.86989764584402;

/** What the map shows that ml2drender does not draw. */
function unsupported(map: GLMap & Internals, style: StyleSpecification): string[] {
  const found: string[] = [];
  const pitch = map.getPitch();
  if (pitch > 85) found.push('A map pitched past 85 degrees');
  if (pitch > 0) {
    const padding = map.getPadding();
    if (padding.left !== padding.right || padding.top !== padding.bottom) found.push('A pitched map with asymmetric padding');
  }
  if (map.getRoll?.()) found.push('A rolled map');
  if (map.getTerrain()) found.push('Terrain');
  if (style['font-faces' as keyof StyleSpecification]) found.push("The style's font-faces");
  if (map._crossSourceCollisions === false) found.push('crossSourceCollisions: false');
  // The core splits tiles by the default.
  if (map._zoomLevelsToOverscale !== 4) found.push(`zoomLevelsToOverscale: ${map._zoomLevelsToOverscale}`);
  const projection = style.projection?.type;
  if (typeof projection === 'string' && !['mercator', 'globe', 'vertical-perspective'].includes(projection)) found.push(`The projection '${projection}'`);

  // The field of view changes the size of a globe and of a pitched map, but not of a flat level map.
  if ((pitch > 0 || (projection !== undefined && projection !== 'mercator')) && Math.abs(map.getVerticalFieldOfView() - DEFAULT_FOV) > 1e-3) {
    found.push(pitch > 0 && (projection === undefined || projection === 'mercator')
      ? 'A pitched map with setVerticalFieldOfView'
      : 'A globe with setVerticalFieldOfView');
  }

  const sources = new Set<string>();
  const visible = new Set<string>();
  for (const id of map.getLayersOrder()) {
    const layer = map.getLayer(id);
    if (!layer || layer.isHidden(map.getZoom())) continue;
    if (layer.type === 'fill-extrusion' || layer.type === 'custom') found.push(`The ${layer.type} layer '${id}'`);
    if (layer.source) sources.add(layer.source);
    visible.add(id);
  }
  for (const layer of style.layers) {
    if (visible.has(layer.id) && 'symbol-height-offset' in (layer.layout ?? {})) found.push(`symbol-height-offset in the layer '${layer.id}'`);
  }
  for (const id of sources) {
    const type = style.sources[id]?.type as string | undefined;
    if (!type) continue;
    if (!['vector', 'raster', 'raster-dem', 'geojson', 'image'].includes(type)) found.push(`The ${type} source '${id}'`);
    // The live source also has the encoding that its TileJSON gives.
    else if (type === 'vector' && (map.getSource(id) as { encoding?: string }).encoding === 'mlt') found.push(`The MLT tiles of the source '${id}'`);
  }
  for (const [id, image] of Object.entries(map.style.imageManager.images)) {
    if (image.isWebGLImage) found.push(`The WebGL image '${id}'`);
    else if ('spriteData' in image && image.version) found.push(`The sprite image '${id}' after updateImage`);
  }
  return found;
}

/** The type GL JS passes to `transformRequest` for a URL of the style. */
function resourceType(url: string, style: StyleSpecification): string {
  for (const source of Object.values(style.sources)) {
    if ('url' in source && source.url === url) return 'Source';
    if (source.type === 'geojson' && source.data === url) return 'Source';
  }
  const sprites = typeof style.sprite === 'string' ? [style.sprite] : (style.sprite ?? []).map((sprite) => sprite.url);
  const path = url.split(/[?#]/)[0];
  if (sprites.some((sprite) => path.startsWith(sprite.split(/[?#]/)[0]))) {
    if (path.endsWith('.json')) return 'SpriteJSON';
    if (path.endsWith('.png')) return 'SpriteImage';
  }
  return 'Tile';
}

/** The glyphs GL JS has, each with the text it is for. GL JS keys them by variant, then by text. */
function cachedGlyphs(cache: object): [text: string, glyph: GLGlyph][] {
  return Object.entries(cache).flatMap(([key, value]): [string, GLGlyph][] => {
    if (!value) return [];
    if (!('bitmap' in value)) return key === 'default' ? cachedGlyphs(value) : [];
    return [[key, value as GLGlyph]];
  });
}

/** The labels on the map. GL JS evaluates the layout of the features it returns. */
function visibleTexts(map: GLMap): string[] {
  return map.queryRenderedFeatures().flatMap(({ layer }) =>
    layer.type === 'symbol' && layer.layout?.['text-field'] ? [String(layer.layout['text-field'])] : []);
}

/** A raster tile in a format that the browser reads and the renderer does not (GIF, AVIF), as PNG. Anything else as it is. */
async function asReadableImage(data: Uint8Array | undefined): Promise<Uint8Array | undefined> {
  if (!data) return data;
  const text = (from: number, to: number) => String.fromCharCode(...data.subarray(from, to));
  if (text(0, 4) !== 'GIF8' && text(4, 8) !== 'ftyp') return data;
  const image = await createImageBitmap(new Blob([data as BlobPart])).catch(() => undefined);
  return await encodeImage(image) ?? data;
}

/** The pixels of a loaded image as PNG, or nothing if the browser does not allow reading them. */
async function encodeImage(image: CanvasImageSource | undefined): Promise<Uint8Array | undefined> {
  if (!image) return undefined;
  const { width, height } = image as { width: number; height: number };
  const canvas = new OffscreenCanvas(width, height);
  canvas.getContext('2d')!.drawImage(image, 0, 0);
  const blob = await canvas.convertToBlob().catch(() => undefined);
  return blob && new Uint8Array(await blob.arrayBuffer());
}

/** A glyph range file (PBF). Glyphs that GL JS drew itself have twice the resolution, which the format does not hold. */
function encodeGlyphs(stack: string, range: string, glyphs: GLGlyph[]): Uint8Array {
  const varint = (value: number): number[] => value < 128 ? [value] : [value % 128 + 128, ...varint(Math.floor(value / 128))];
  const integer = (field: number, value: number) => [field << 3, ...varint(value)];
  const signed = (field: number, value: number) => integer(field, value < 0 ? -2 * value - 1 : 2 * value);
  const bytes = (field: number, ...parts: ArrayLike<number>[]) => {
    const length = parts.reduce((sum, part) => sum + part.length, 0);
    return [Uint8Array.from([field << 3 | 2, ...varint(length)]), ...parts];
  };
  const border = 3;
  const messages = glyphs.flatMap(({ id, bitmap, metrics }) => {
    const { isDoubleResolution: double } = metrics;
    const width = double ? Math.ceil(bitmap.width / 2) - 2 * border : metrics.width;
    const height = double ? Math.ceil(bitmap.height / 2) - 2 * border : metrics.height;
    return bytes(3,
      integer(1, id),
      ...bytes(2, double ? halve(bitmap) : bitmap.data),
      integer(3, width), integer(4, height),
      signed(5, Math.round(metrics.left)), signed(6, Math.round(metrics.top)), integer(7, Math.round(metrics.advance)));
  });
  const parts = bytes(1, ...bytes(1, encoder.encode(stack)), ...bytes(2, encoder.encode(range)), ...messages);
  const out = new Uint8Array(parts.reduce((sum, part) => sum + part.length, 0));
  let at = 0;
  for (const part of parts) {
    out.set(part, at);
    at += part.length;
  }
  return out;
}

function halve({ width, height, data }: GLGlyph['bitmap']): Uint8Array {
  const [w, h] = [Math.ceil(width / 2), Math.ceil(height / 2)];
  const out = new Uint8Array(w * h);
  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      let sum = 0;
      for (const [dx, dy] of [[0, 0], [1, 0], [0, 1], [1, 1]]) {
        if (2 * x + dx < width && 2 * y + dy < height) sum += data[(2 * y + dy) * width + 2 * x + dx];
      }
      out[y * w + x] = Math.round(sum / 4);
    }
  }
  return out;
}
