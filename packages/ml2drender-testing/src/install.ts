// Runs MapLibre GL JS without WebGL. The map gets a WebGL2 context that does nothing, and ml2drender
// can paint the same canvas once the map has settled. GL JS still does everything else: the camera,
// tiles, events and feature queries.
//
// The Playwright entry point sends this file to the page as a classic script. It must not import
// anything at run time.
import type { FeatureIdentifier, Map as GLMap, StyleSpecification } from 'maplibre-gl';

export interface InstallOptions {
  /** `settled` (default) paints the map with ml2drender when it stops changing. `none` paints nothing. */
  mode?: 'settled' | 'none';
  /** URL of `@ml2drender/wasm/renderer.wasm`. Required for `settled`. */
  wasm?: string | URL;
  /** Schemes the app registers with `addProtocol`, such as `pmtiles`. Install before the app registers them. */
  protocols?: readonly string[];
}

/** Starts the message of every error this package reports to the page. */
export const ERROR_PREFIX = '@ml2drender/testing: ';

type ProtocolHandler = (request: object, controller: AbortController) => Promise<{ data: unknown }>;

/** What the app does not expose and this reads from GL JS. Checked in CI for each supported version. */
interface Internals {
  painter: { render(...args: unknown[]): void };
  style: {
    imageManager: {
      images: Record<string, GLImage>;
      beginFrame(): void;
      dispatchRenderCallbacks(ids: string[]): void;
    };
    glyphManager: { entries: Record<string, { glyphs: object; requests: Record<number, Promise<Record<number, GLGlyph | null>>> }> };
  };
  _requestManager: { transformRequest(url: string, type: string): RequestParameters | Promise<RequestParameters> };
  _fadeDuration: number;
  _crossSourceCollisions: boolean;
  _zoomLevelsToOverscale: number | undefined;
}
type RequestParameters = { url: string } & Pick<RequestInit, 'method' | 'headers' | 'body' | 'credentials' | 'cache'>;
interface GLImage {
  data: { width: number; height: number; data: Uint8Array };
  version?: number;
  userImage?: { render?(): boolean };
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
  renderer_free(handle: number): void;
  renderer_set_style(handle: number, ptr: number, len: number): number;
  renderer_set_view(handle: number, ...view: number[]): void;
  renderer_set_zoom_options(handle: number, maxZoom: number, levels: number): void;
  renderer_set_global_state(handle: number, ptr: number, len: number): number;
  renderer_set_feature_states(handle: number, ptr: number, len: number): number;
  renderer_add_image(handle: number, ...args: number[]): number;
  renderer_remove_image(handle: number, ptr: number, len: number): number;
  renderer_needs(handle: number): number;
  renderer_provide(handle: number, url: number, urlLen: number, data: number, dataLen: number, found: number): void;
  renderer_render(handle: number, oldest: number): number;
}

/**
 * Take over every map the page creates from now on. Call it before the app creates one.
 * Anything that would make the picture wrong is reported as an uncaught error, which fails the test.
 *
 * @returns a function that gives later maps WebGL again
 */
export function install({ mode = 'settled', wasm, protocols = [] }: InstallOptions = {}): () => void {
  if (mode === 'settled' && !wasm) throw new TypeError(`${ERROR_PREFIX}the 'settled' mode needs the URL of renderer.wasm`);
  const contexts = new Map<object, { attached: boolean }>();
  const handlers = new Map<string, ProtocolHandler>();
  let compiled: Promise<WebAssembly.Module> | undefined;
  const compile = () => compiled ??= WebAssembly.compileStreaming(fetch(wasm!));

  const getContext = HTMLCanvasElement.prototype.getContext as (this: HTMLCanvasElement, type: string, attributes?: unknown) => unknown;
  const taken = new WeakMap<HTMLCanvasElement, object>();
  HTMLCanvasElement.prototype.getContext = function (this: HTMLCanvasElement, type: string, attributes?: unknown) {
    if (type !== 'webgl2' || !this.classList.contains('maplibregl-canvas')) return getContext.call(this, type, attributes);
    const known = taken.get(this);
    if (known) return known;
    const context = nullContext(this, attributes);
    const entry = { attached: false };
    taken.set(this, context);
    contexts.set(context, entry);
    // The Map constructor asks for the context and assigns `this.painter` before it returns.
    setTimeout(() => {
      contexts.delete(context);
      if (!entry.attached) report(`cannot find the map behind its canvas. This version of MapLibre GL JS may not be supported.`);
    });
    return context;
  } as typeof HTMLCanvasElement.prototype.getContext;

  // Nothing leads from the page to a map or a protocol that the app does not expose. A setter on
  // Object.prototype sees GL JS assign them, and leaves an ordinary property behind.
  const watch = (name: string, seen: (owner: object, value: unknown) => void) => {
    Object.defineProperty(Object.prototype, name, {
      configurable: true,
      get() { return undefined; },
      set(this: object, value: unknown) {
        Object.defineProperty(this, name, { value, writable: true, configurable: true, enumerable: true });
        seen(this, value);
      },
    });
  };
  watch('painter', (owner, value) => {
    const entry = contexts.get((value as { context?: { gl?: object } } | undefined)?.context?.gl ?? {});
    if (!entry || !('getCanvas' in owner)) return;
    entry.attached = true;
    const map = owner as GLMap & Internals;
    // The rest of the constructor runs first. The map renders for the first time after that.
    queueMicrotask(() => {
      map._fadeDuration = 0;
      if (mode === 'settled') paintSettled(map, compile, handlers);
    });
  });
  for (const scheme of protocols) {
    watch(scheme, (_, value) => { if (typeof value === 'function') handlers.set(scheme, value as ProtocolHandler); });
  }

  return () => {
    HTMLCanvasElement.prototype.getContext = getContext as typeof HTMLCanvasElement.prototype.getContext;
    for (const name of ['painter', ...protocols]) delete (Object.prototype as Record<string, unknown>)[name];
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
    // GL JS 5 throws for any other status.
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
/** Set on the canvas after painting. Resizing a canvas clears it and resets this, even if the size stays the same. */
const PAINTED = 'copy';
const encoder = new TextEncoder();
const decoder = new TextDecoder();

function paintSettled(map: GLMap & Internals, compile: () => Promise<WebAssembly.Module>, handlers: Map<string, ProtocolHandler>): void {
  let wasm: Wasm | undefined;
  let handle = 0;
  /** The canvas is out of date. GL JS must not report `load` or `idle` yet. */
  let pending = true;
  let removed = false;
  /** What the renderer has been given. */
  const sent = { style: '', sprite: '', globalState: '', featureStates: '', view: '', zoomOptions: '' };
  const sentImages = new Map<string, GLImage>();
  const sentVersions = new Map<string, number>();
  const requested = new Set<string>();
  const reported = new Set<string>();
  /** Features the app has given a state. GL JS merges the changes. */
  const stateful = new Map<string, FeatureIdentifier>();

  const fail = (message: string) => {
    if (reported.has(message)) return;
    reported.add(message);
    report(message);
  };

  const withBytes = <T>(w: Wasm, bytes: Uint8Array, call: (ptr: number, len: number) => T): T => {
    const ptr = w.alloc(bytes.length);
    new Uint8Array(w.memory.buffer, ptr, bytes.length).set(bytes);
    try { return call(ptr, bytes.length); } finally { w.dealloc(ptr, bytes.length); }
  };
  const withText = <T>(w: Wasm, text: string, call: (ptr: number, len: number) => T): T => withBytes(w, encoder.encode(text), call);
  const output = (w: Wasm) => new Uint8Array(w.memory.buffer, w.out_ptr(), w.out_len()).slice();
  const check = (w: Wasm, ok: number) => { if (!ok) throw new Error(decoder.decode(output(w))); };

  const setFeatureState = map.setFeatureState;
  map.setFeatureState = function (feature, state) {
    stateful.set(JSON.stringify([feature.source, feature.sourceLayer, feature.id]), { ...feature });
    return setFeatureState.call(this, feature, state);
  };

  const loaded = map.loaded;
  map.loaded = () => loaded.call(map) && !pending;

  /** Bring the renderer up to date with the map. Returns whether anything changed. */
  const synchronize = (w: Wasm, style: StyleSpecification, view: number[]): boolean => {
    let changed = false;
    const styleText = JSON.stringify({ ...style, glyphs: `${GLYPHS}{fontstack}/{range}` });
    if (styleText !== sent.style) {
      withText(w, styleText, (ptr, len) => {
        if (handle) check(w, w.renderer_set_style(handle, ptr, len));
        else check(w, handle = w.renderer_new(ptr, len, ...view));
      });
      const sprite = JSON.stringify(style.sprite) ?? '';
      // The renderer drops every image with the old sprite.
      if (sprite !== sent.sprite) sentImages.clear();
      Object.assign(sent, { style: styleText, sprite, globalState: '', featureStates: '' });
      changed = true;
    }

    const { imageManager } = map.style;
    // An image from a sprite has the key `spriteData`, also after GL JS has unpacked it.
    const runtime = Object.entries(imageManager.images).filter(([, image]) => !('spriteData' in image));
    imageManager.dispatchRenderCallbacks(runtime.filter(([, image]) => image.userImage?.render).map(([id]) => id));
    // Allows each image to render again in the next frame.
    imageManager.beginFrame();
    const images = new Map(runtime);
    for (const [id, image] of sentImages) {
      if (images.get(id) === image && sentVersions.get(id) === image.version) continue;
      withText(w, id, (ptr, len) => check(w, w.renderer_remove_image(handle, ptr, len)));
      sentImages.delete(id);
      changed = true;
    }
    for (const [id, image] of images) {
      if (sentImages.has(id)) continue;
      const { data, version = 0, ...options } = image;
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
      .filter(({ source }) => source in style.sources)
      .map(({ source, sourceLayer, id }) => ({ source, sourceLayer, id, state: map.getFeatureState({ source, sourceLayer, id }) ?? {} }))
      .filter(({ state }) => Object.keys(state).length));
    if (featureStates !== sent.featureStates) {
      withText(w, featureStates, (ptr, len) => check(w, w.renderer_set_feature_states(handle, ptr, len)));
      sent.featureStates = featureStates;
      changed = true;
    }

    const zoomOptions = [map.getMaxZoom(), map._zoomLevelsToOverscale ?? -1] as const;
    if (zoomOptions.join() !== sent.zoomOptions) {
      w.renderer_set_zoom_options(handle, ...zoomOptions);
      sent.zoomOptions = zoomOptions.join();
      changed = true;
    }

    const viewText = view.join();
    if (viewText !== sent.view) {
      w.renderer_set_view(handle, ...view);
      sent.view = viewText;
      changed = true;
    }
    return changed;
  };

  const load = async (w: Wasm, url: string, style: StyleSpecification) => {
    requested.add(url);
    let data: Uint8Array | undefined;
    try {
      data = url.startsWith(GLYPHS) ? await loadGlyphs(url, style) : await loadResource(url, resourceType(url, style));
    } catch {
      // GL JS reports its own failed request for the same resource, and draws the map without it.
    }
    requested.delete(url);
    if (removed) return;
    withText(w, url, (u, ul) => withBytes(w, data ?? new Uint8Array(), (d, dl) => w.renderer_provide(handle, u, ul, d, dl, data ? 1 : 0)));
    if (!requested.size) map.triggerRepaint();
  };

  const loadGlyphs = async (url: string, style: StyleSpecification): Promise<Uint8Array | undefined> => {
    const path = url.slice(GLYPHS.length);
    const slash = path.lastIndexOf('/');
    const [stack, range] = [path.slice(0, slash), path.slice(slash + 1)];
    const first = Number(range.split('-')[0]);
    const entry = map.style.glyphManager.entries[stack];
    // The range file as far as GL JS has it, then the glyphs GL JS has drawn or picked from it.
    const file = await entry?.requests[first / 256]?.catch(() => undefined);
    const glyphs = new Map<number, GLGlyph>();
    for (const glyph of [...Object.values(file ?? {}), ...entry ? singleGlyphs(entry.glyphs) : []]) {
      if (glyph && glyph.id >= first && glyph.id < first + 256) glyphs.set(glyph.id, glyph);
    }
    if (glyphs.size) return encodeGlyphs(stack, range, [...glyphs.values()]);
    if (typeof style.glyphs !== 'string') return undefined;
    return loadResource(style.glyphs.replace('{fontstack}', stack).replace('{range}', range), 'Glyphs');
  };

  const loadResource = async (original: string, type: string): Promise<Uint8Array | undefined> => {
    const { url, ...init } = await map._requestManager.transformRequest(original, type);
    const scheme = /^([a-z][a-z\d+.-]*):\/\//i.exec(url)?.[1].toLowerCase();
    if (scheme && !['http', 'https', 'file', 'blob'].includes(scheme)) {
      const handler = handlers.get(scheme);
      if (!handler) {
        fail(`the map uses ${scheme}:// URLs. Add '${scheme}' to the protocols option.`);
        return undefined;
      }
      const json = type === 'Source' || type === 'SpriteJSON';
      const { data } = await handler({ url, ...init, type: json ? 'json' : 'arrayBuffer' }, new AbortController());
      if (data instanceof ArrayBuffer) return new Uint8Array(data);
      if (ArrayBuffer.isView(data)) return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
      return data ? encoder.encode(typeof data === 'string' ? data : JSON.stringify(data)) : undefined;
    }
    const response = await fetch(url, init);
    return response.ok ? new Uint8Array(await response.arrayBuffer()) : undefined;
  };

  const paint = (w: Wasm) => {
    const canvas = map.getCanvas();
    // Undefined until the style has loaded, which the types leave out.
    const style = map.getStyle() as StyleSpecification | undefined;
    if (!style) return;
    const context = canvas.getContext('2d')!;
    const problems = canvas.width && canvas.height ? unsupported(map, style) : [];
    if (problems.length || !canvas.width || !canvas.height) {
      for (const problem of problems) fail(`${problem} cannot be drawn without WebGL. Use WebGL for this test, or the 'none' mode if it does not look at the map.`);
      context.clearRect(0, 0, canvas.width, canvas.height);
      sent.view = '';
      pending = false;
      return;
    }

    const cssWidth = parseFloat(canvas.style.width);
    const ratio = canvas.width / cssWidth;
    const cssHeight = canvas.height / ratio;
    // The middle of the canvas. Padding moves the map's center away from it.
    const { lng, lat } = map.unproject([cssWidth / 2, cssHeight / 2]);
    const view = [lng, lat, map.getZoom(), map.getBearing(), Math.round(cssWidth), Math.round(cssHeight), ratio, 0, 0];
    if (synchronize(w, style, view) || context.globalCompositeOperation !== PAINTED) pending = true;
    if (!pending) return;

    if (w.renderer_needs(handle)) {
      const settled = loaded.call(map);
      for (const url of decoder.decode(output(w)).split('\n')) {
        // GL JS has all its glyphs once it has loaded.
        if (!requested.has(url) && (settled || !url.startsWith(GLYPHS))) void load(w, url, style);
      }
      return;
    }
    // GL JS renders again when the tiles it is waiting for arrive.
    if (!loaded.call(map)) return;
    check(w, w.renderer_render(handle, 0));
    context.putImageData(new ImageData(new Uint8ClampedArray(output(w).buffer), canvas.width, canvas.height), 0, 0);
    context.globalCompositeOperation = PAINTED;
    pending = false;
  };

  const { painter } = map;
  const render = painter.render;
  painter.render = function (...args) {
    // Draws nothing. GL JS 5 also prepares its tiles here, which feature queries depend on.
    render.apply(this, args);
    if (!wasm || map.isMoving()) return;
    try {
      paint(wasm);
    } catch (error) {
      fail(`cannot draw the map. ${error instanceof Error ? error.message : error}`);
      pending = false;
    }
  };

  map.once('remove', () => {
    removed = true;
    if (wasm && handle) wasm.renderer_free(handle);
  });
  compile().then((module) => WebAssembly.instantiate(module)).then((instance) => {
    if (removed) return;
    wasm = instance.exports as unknown as Wasm;
    map.triggerRepaint();
  }, (error) => {
    fail(`cannot load renderer.wasm. ${error}`);
    pending = false;
    if (!removed) map.triggerRepaint();
  });
}

/** What the map shows that ml2drender does not draw. */
function unsupported(map: GLMap & Internals, style: StyleSpecification): string[] {
  const found: string[] = [];
  if (map.getPitch()) found.push('A pitched map');
  if (map.getRoll?.()) found.push('A rolled map');
  if (map.getTerrain()) found.push('Terrain');
  if (style['font-faces' as keyof StyleSpecification]) found.push("The style's font-faces");
  if (map._crossSourceCollisions === false) found.push('crossSourceCollisions: false');
  const projection = style.projection?.type;
  if (typeof projection === 'string' && !['mercator', 'globe', 'vertical-perspective'].includes(projection)) found.push(`The projection '${projection}'`);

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
    const source = style.sources[id] as { type: string; encoding?: string } | undefined;
    if (!source) continue;
    if (!['vector', 'raster', 'raster-dem', 'geojson', 'image'].includes(source.type)) found.push(`The ${source.type} source '${id}'`);
    else if (source.encoding === 'mlt') found.push(`The MLT tiles of the source '${id}'`);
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
    if ('url' in source && source.url === url) return source.type === 'image' ? 'Image' : 'Source';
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

/** The glyphs of single characters. GL JS 5 keys them by code point and 6 by variant, then text. */
function singleGlyphs(cache: object): GLGlyph[] {
  return Object.entries(cache).flatMap(([key, value]): GLGlyph[] => {
    if (!value) return [];
    if (!('bitmap' in value)) return key === 'default' ? singleGlyphs(value) : [];
    const { id } = value as GLGlyph;
    return key === String(id) || key === String.fromCodePoint(id) ? [value as GLGlyph] : [];
  });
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
