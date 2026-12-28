/**
 * The ml2drender renderer as a native Node.js addon (Node-API), with the API of `@ml2drender/wasm`.
 *
 * A {@link MapRenderer} draws views of a style, fetching the resources they need (or loading them through
 * `loadResource`). The work (decoding, drawing, encoding) runs on libuv's thread pool, so the JavaScript thread
 * stays free and several renderers draw in parallel; renders of one renderer take turns.
 *
 * @module
 */
import { createRequire } from 'node:module';
import { forgetFeatureState, syncFeatureState } from '../../ml2drender/src/feature-state.ts';
import type { StyleSpecification } from '@maplibre/maplibre-gl-style-spec';
import {
  type Backend, BaseMapRenderer, type CameraMath, type CoreBox, type CoreState, type CoreView, cacheClock, cacheTiles, cacheTtl,
  fetchResource, type InitOptions, type RenderResult, resourceBytes, type ResourceFailure, sourceFiltersJson, styleJson, StyleSnapshot, throwIfAborted,
  type FeatureIndex, type FrameOptions, type ScreenCamera, type TileRetention, warnFailure,
} from '../../ml2drender/src/api.ts';
import { createSession, type MapSession, type SnapshotOptions } from '../../ml2drender/src/session.ts';
import type { StyleEdit } from '../../ml2drender/src/snapshot.ts';
import { syncImages, type ImageSet } from '../../ml2drender/src/images.ts';

export { getFrameUpdate, type FrameUpdate } from '../../ml2drender/src/frame-update.ts';
export type { MapImage } from '../../ml2drender/src/images.ts';

export type {
  DisplayFrame, DisplaySession, MapFrame, MapSession, MapSnapshot, PresentedMap, PresentedMapStore,
  RevisionToken, SessionDiagnostic, SessionDiagnosticCode, SnapshotOptions, SubmitOutcome,
} from '../../ml2drender/src/session.ts';
export { type Attribution, projectedStyle } from '../../ml2drender/src/api.ts';
export {
  fitMercatorBounds, transformGlobeView, transformMercatorView,
  type GlobeProjection, type GlobeTransform, type MercatorFitOptions, type MercatorTransform,
} from '../../ml2drender/src/camera.ts';
export {
  createGlobeMotion, createMercatorMotion,
  type MercatorMotion, type MercatorMotionOptions, type MercatorAnimation, type MercatorSample,
} from '../../ml2drender/src/motion.ts';
export type { MapOverlay } from '../../ml2drender/src/overlays.ts';
export {
  createOverlayCollector, type OverlayCollector, type OverlayOrderOptions, type OverlayRegistration,
} from '../../ml2drender/src/collector.ts';
export type { FeatureQueryOptions, FeatureQueryResult, QueryGeometry, QueryPoint, RenderedFeature } from '../../ml2drender/src/query.ts';

export type {
  Crs, FeatureState, InitOptions, LayerEdit, LngLatBox, OgcTileMatrixSet, ProjectedArea, ProjectedBox, ProjectedRenderer,
  QuadTileMatrixSet, ReadonlyView, RenderedImage, RenderOptions, ResourceFailure, SourceTile, StyleSpecification, Tile, TileMatrix, TileMatrixSet,
  TileRetention, View,
} from '../../ml2drender/src/api.ts';

/** The addon's sans-IO renderer. Calls on one renderer must not overlap. */
interface NativeRenderer {
  setView(view: CoreView): void;
  attributions(): string;
  screenCamera(): ScreenCamera | null;
  enableFeatureQueries(): void;
  takeFeatureIndex(): FeatureIndex;
  /** Throws for a CRS the renderer does not support. */
  setProjectedView(view: CoreBox): void;
  /** The source `exportTile` returns; null for none. */
  setExportSource(source: string | null): void;
  setGlobalState(json: string | null): void;
  setFeatureStates(json: string | null): void;
  syncFeatureStates?(base: number, json: string): number;
  setStyle(style: string): void;
  syncImages(base: number, json: string, data: Uint8Array): number;
  applyLayerEdits(json: string): void;
  setKeepBuckets(keep: boolean): void;
  /** Drop tiles (all, or all but one overzoom vector parent per source) and layer buckets. */
  trimTiles(keepParent: boolean): void;
  /** URLs still needed: sources, then tiles, then glyph ranges, each stage found from the last. */
  needs(): Promise<string[]>;
  /**
   * `null` is a missing resource. The native call snapshots the bytes before queuing work.
   * Resolves to the resources that could not be read, as JSON.
   */
  provide(url: string, bytes: Uint8Array | null): Promise<string | null>;
  /** `oldest` is the oldest ticket of renders in progress; 0 without tickets. */
  render(oldest: number): Promise<Uint8Array<ArrayBuffer>>;
  exportTile(oldest: number): Promise<Uint8Array<ArrayBuffer>>;
  /** Free the native memory now, not on garbage collection. Later calls throw. */
  dispose(): void;
}

interface Binding extends CameraMath {
  Renderer: new (style: string) => NativeRenderer;
  validateOverlay(style: string): void;
  validateStyle(style: string): void;
  /** Box (4 numbers), height over width, CRS units per CSS pixel at zoom 0. */
  tileMatrix(projjson: string, grid: string, z: number, x: number, y: number): number[];
  project(projjson: string, lng: number, lat: number): number[];
  unproject(projjson: string, x: number, y: number): number[] | null;
  encodePng(rgba: Uint8Array, width: number, height: number): Promise<Uint8Array<ArrayBuffer>>;
  encodeWebp(rgba: Uint8Array, width: number, height: number): Promise<Uint8Array<ArrayBuffer>>;
  encodeJpeg(rgba: Uint8Array, width: number, height: number, quality: number): Promise<Uint8Array<ArrayBuffer>>;
}

/** The npm package with the addon for this platform. */
const target = `@ml2drender/node-${process.platform}-${process.arch}${process.platform === 'linux' ? '-gnu' : ''}`;

function load(): Binding {
  const require = createRequire(import.meta.url);
  // A build from this repository (`pnpm build:native`), else the published addon.
  try {
    return require(`../native/ml2drender.${process.platform}-${process.arch}.node`);
  } catch (error) {
    if ((error as { code?: string }).code !== 'MODULE_NOT_FOUND') throw error;
  }
  try {
    return require(target);
  } catch (error) {
    throw new Error(`@ml2drender/node: no prebuilt addon for this platform (${target}). Use the WebAssembly package @ml2drender/wasm instead.`, { cause: error });
  }
}

const binding = load();

/** The core in the addon, one render at a time. */
class NativeBackend implements Backend {
  readonly tileCamera = binding.tileCamera;
  readonly fitLngLat = binding.fitLngLat;
  readonly fitSize = binding.fitSize;
  readonly cameraBbox = binding.cameraBbox;

  #style: string;
  #images?: ImageSet;
  snapshot: StyleSnapshot;
  #disposed = false;
  readonly #loadResource: NonNullable<InitOptions['loadResource']>;
  readonly #onResourceError: InitOptions['onResourceError'];
  readonly #ttlMs: number;
  readonly #clock: () => number;
  readonly #tiles: TileRetention;
  readonly #queryable: boolean;
  readonly sourceFilters?: string;
  /** The reused core (none with a TTL of 0). */
  #core: { native: NativeRenderer; createdAt: number; lastGlobalState?: string | null } | undefined;
  /** The core of the render in progress. */
  #running: NativeRenderer | undefined;
  #queue: Promise<unknown> = Promise.resolve();

  constructor(style: string, snapshot: StyleSnapshot, loadResource: NonNullable<InitOptions['loadResource']>, ttlMs: number, tiles: TileRetention, clock: () => number, queryable: boolean, sourceFilters?: string, onResourceError?: InitOptions['onResourceError']) {
    this.#style = style;
    this.snapshot = snapshot;
    this.#loadResource = loadResource;
    this.#onResourceError = onResourceError;
    this.#ttlMs = ttlMs;
    this.#clock = clock;
    this.#tiles = tiles;
    this.#queryable = queryable;
    this.sourceFilters = sourceFilters;
  }

  async render(view: CoreView | CoreBox, state?: CoreState, signal?: AbortSignal, frame?: FrameOptions): Promise<RenderResult> {
    let attributions: RenderResult['attributions'] = [];
    let camera: ScreenCamera | undefined;
    let index: FeatureIndex | undefined;
    const bytes = await this.#enqueue(
      view, null, state ?? { globalState: null, featureState: null }, signal, async (native) => {
        if (frame) camera = native.screenCamera() ?? undefined;
        const pixels = await native.render(0);
        const raw = native.attributions();
        attributions = raw === '[]' ? [] : JSON.parse(raw);
        if (this.#queryable) index = native.takeFeatureIndex();
        return pixels;
      },
    );
    return { bytes, isLoading: false, isFading: false, camera, index, attributions };
  }

  exportTile(box: CoreBox, source: string, signal?: AbortSignal): Promise<Uint8Array<ArrayBuffer>> {
    return this.#enqueue(box, source, undefined, signal, (native) => native.exportTile(0));
  }

  encode(rgba: Uint8Array<ArrayBuffer>, width: number, height: number, format: 'png' | 'webp' | { quality: number }): Promise<Uint8Array<ArrayBuffer>> {
    if (format === 'png') return binding.encodePng(rgba, width, height);
    if (format === 'webp') return binding.encodeWebp(rgba, width, height);
    return binding.encodeJpeg(rgba, width, height, format.quality);
  }

  tileMatrix(projjson: string, grid: string, z: number, x: number, y: number) {
    this.#assertUsable();
    let matrix: number[];
    try {
      matrix = binding.tileMatrix(projjson, grid, z, x, y);
    } catch (error) {
      throw new RangeError((error as Error).message);
    }
    const [minX, minY, maxX, maxY, aspect, unit] = matrix;
    return { bbox: [minX, minY, maxX, maxY] as CoreBox['bbox'], aspect, unit };
  }

  forward(projjson: string, lng: number, lat: number): [x: number, y: number] {
    this.#assertUsable();
    const [x, y] = binding.project(projjson, lng, lat);
    return [x, y];
  }

  inverse(projjson: string, x: number, y: number): [lng: number, lat: number] | null {
    this.#assertUsable();
    const result = binding.unproject(projjson, x, y);
    return result ? [result[0], result[1]] : null;
  }

  enqueueWrite(write: () => void): Promise<void> {
    this.#assertUsable();
    const result = this.#queue.then(() => {
      this.#assertUsable();
      write();
    });
    this.#queue = result.catch(() => {});
    return result;
  }

  validateOverlay(json: string): void {
    binding.validateOverlay(json);
  }

  validateStyle(json: string): void {
    binding.validateStyle(json);
  }

  setStyle(json: string, snapshot: StyleSnapshot): void {
    const now = this.#clock();
    if (this.#core && now - this.#core.createdAt < this.#ttlMs) {
      this.#core.native.setStyle(json);
      this.#core.lastGlobalState = undefined;
      forgetFeatureState(this.#core.native);
    } else {
      const native = this.#createNative(json);
      this.#replaceCore(native, now);
      this.#release(native);
    }
    this.#style = json;
    this.snapshot = snapshot;
  }

  editLayers(json: string, captured?: readonly StyleEdit[]): void {
    const native = this.#acquire();
    try {
      native.applyLayerEdits(json);
    } finally {
      this.#release(native);
    }
    const edits = this.snapshot.record(json, captured);
    if (edits.some(e => e.type === 'remove-source')) forgetFeatureState(native);
  }

  prepare(): void {
    const native = this.#acquire();
    this.#release(native);
  }

  setImages(images: ImageSet | undefined): void {
    const native = this.#acquire();
    try {
      syncImages(native, images, (base, json, data) => native.syncImages(base, json, data));
    } finally {
      this.#release(native);
    }
    this.#images = images;
  }

  dispose(): void {
    this.#disposed = true;
    const native = this.#core?.native;
    this.#core = undefined;
    if (native) this.#release(native);
  }

  #assertUsable(): void {
    if (this.#disposed) throw new Error('Renderer has been disposed');
  }

  #enqueue(
    view: CoreView | CoreBox,
    source: string | null,
    state: CoreState | undefined,
    signal: AbortSignal | undefined,
    finish: (native: NativeRenderer) => Promise<Uint8Array<ArrayBuffer>>,
  ): Promise<Uint8Array<ArrayBuffer>> {
    this.#assertUsable();
    throwIfAborted(signal);
    // The native renderer takes one call at a time and has one view.
    const result = this.#queue.then(() => this.#run(view, source, state, signal, finish));
    this.#queue = result.catch(() => {});
    return result;
  }

  async #run(
    view: CoreView | CoreBox,
    source: string | null,
    state: CoreState | undefined,
    signal: AbortSignal | undefined,
    finish: (native: NativeRenderer) => Promise<Uint8Array<ArrayBuffer>>,
  ): Promise<Uint8Array<ArrayBuffer>> {
    this.#assertUsable();
    throwIfAborted(signal);
    const native = this.#running = this.#acquire();
    // An abort between successful native calls leaves the core reusable.
    let inNativeCall = true;
    try {
      if ('projjson' in view) native.setProjectedView(view);
      else native.setView(view);
      if (state !== undefined) {
        const tracked = this.#core?.native === native ? this.#core : undefined;
        if (!tracked || tracked.lastGlobalState !== state.globalState) {
          native.setGlobalState(state.globalState);
          if (tracked) tracked.lastGlobalState = state.globalState;
        }
        syncFeatureState(native, state.featureState, (base, json) => {
          if (native.syncFeatureStates) return native.syncFeatureStates(base, json);
          native.setFeatureStates(json || null);
          return 0;
        });
      }
      native.setExportSource(source);
      for (let round = 0; ; round++) {
        throwIfAborted(signal);
        this.#assertUsable();
        inNativeCall = true;
        const urls = await native.needs();
        inNativeCall = false;
        throwIfAborted(signal);
        this.#assertUsable();
        if (urls.length === 0) break;
        if (round >= 32) throw new Error('Resource requests did not settle');
        const resources = await Promise.all(urls.map(async (url) => resourceBytes(await this.#loadResource(url, signal), url)));
        // Only fetching overlaps. Check for cancellation between worker tasks.
        for (let i = 0; i < urls.length; i++) {
          throwIfAborted(signal);
          this.#assertUsable();
          inNativeCall = true;
          const failures = await native.provide(urls[i], resources[i]);
          inNativeCall = false;
          if (failures && this.#onResourceError) {
            for (const failure of JSON.parse(failures) as ResourceFailure[]) this.#onResourceError(failure);
          }
        }
      }
      inNativeCall = true;
      const result = await finish(native);
      // Renders take turns, so each is the last one in progress.
      if (this.#core?.native === native && this.#tiles !== 'lru') native.trimTiles(this.#tiles === 'parent');
      return result;
    } catch (error) {
      // A core whose call failed may be inconsistent (e.g. after a panic): the next render gets a new one.
      if (inNativeCall && this.#core?.native === native) this.#core = undefined;
      throw error;
    } finally {
      this.#running = undefined;
      this.#release(native);
    }
  }

  #createNative(style: string): NativeRenderer {
    const native = new binding.Renderer(style);
    if (this.#queryable) native.enableFeatureQueries();
    if (this.#ttlMs === 0 || this.#tiles !== 'lru') {
      // A core that discards buckets after each render drops them as soon as they are drawn.
      native.setKeepBuckets(false);
    }
    if (this.#images) syncImages(native, this.#images, (base, json, data) => native.syncImages(base, json, data));
    return native;
  }

  /** The current core, replaced once older than the cache TTL. With a TTL of 0, each render gets its own. */
  #acquire(): NativeRenderer {
    const now = this.#clock();
    if (this.#core && now - this.#core.createdAt < this.#ttlMs) return this.#core.native;
    const native = this.#createNative(this.#style);
    const editsJson = this.snapshot.replay;
    if (editsJson) native.applyLayerEdits(editsJson);
    this.#replaceCore(native, now);
    return native;
  }

  /** Keep `native` for later renders, unless the TTL is 0. */
  #replaceCore(native: NativeRenderer, now: number): void {
    const old = this.#core?.native;
    this.#core = this.#ttlMs === 0 ? undefined : { native, createdAt: now, lastGlobalState: null };
    if (old) this.#release(old);
  }

  /** Free a core that neither later renders nor the one in progress use. */
  #release(native: NativeRenderer): void {
    if (this.#core?.native !== native && this.#running !== native) native.dispose();
  }
}

/**
 * Render a MapLibre Style as a static 2D RGBA image.
 *
 * @example
 * ```ts
 * const renderer = await MapRenderer.init(style);
 * const image = await renderer.renderTile({ z: 5, x: 28, y: 12 });
 * const png = await image.toPng();
 * ```
 */
export class MapRenderer extends BaseMapRenderer {
  /** Snapshot a style object and load the renderer. Resource URLs are passed to `loadResource` as written. */
  static async init(style: StyleSpecification, options: InitOptions = {}): Promise<MapRenderer> {
    return new MapRenderer(createBackend(style, options));
  }
}

function createBackend(style: StyleSpecification, options: InitOptions, queryable = false) {
  const ttlMs = cacheTtl(options);
  const filters = sourceFiltersJson(options);
  return new NativeBackend(styleJson(style, filters), new StyleSnapshot(style), options.loadResource ?? fetchResource, ttlMs, cacheTiles(options), cacheClock(options), queryable, filters, options.onResourceError);
}

/** Create a declarative map session. The first submission initializes the renderer. */
export function createMapSession(options: SessionOptions = {}): MapSession {
  const { queryable, onResourceError = warnFailure } = options;
  return createSession(async style => createBackend(style, { ...options, onResourceError }, queryable), options);
}

/** Options for a declarative native map session. */
export type SessionOptions = InitOptions & SnapshotOptions;
