/**
 * The ml2drender renderer as a native Node.js addon (Node-API), with the API of `@ml2d/render`.
 *
 * A {@link MapRenderer} draws views of a style, fetching the resources they need (or loading them through
 * `loadResource`). The work (decoding, drawing, encoding) runs on libuv's thread pool, so the JavaScript thread
 * stays free and several renderers draw in parallel; overlapping renders of one renderer fetch resources
 * concurrently and share in-flight downloads while native calls on one core take turns.
 *
 * @module
 */
import { createRequire } from 'node:module';
import { Arrivals, glyphPattern, overlapsByDefault } from '../../ml2drender/src/arrivals.ts';
import { RenderDownloads, type SharedDownload, waitFor } from '../../ml2drender/src/downloads.ts';
import { invalidateBatches, syncBatches } from '../../ml2drender/src/projected-batches.ts';
import { forgetFeatureState, syncFeatureState } from '../../ml2drender/src/feature-state.ts';
import type { StyleSpecification } from '@maplibre/maplibre-gl-style-spec';
import {
  type Backend, BaseMapRenderer, type CameraMath, type CoreBox, type CoreState, type CoreView, cacheClock, cacheTiles, cacheTtl,
  fetchResource, type InitOptions, type RenderResult, resourceBytes, type ResourceFailure, sourceFiltersJson, prepareStyle, type StyleSnapshot, throwIfAborted, glJsLineBreaks,
  type FeatureIndex, type FrameOptions, type ImageFormat, type ScreenCamera, type TileRetention, warnFailure,
} from '../../ml2drender/src/api.ts';
import { projectedCamera } from '../../ml2drender/src/camera.ts';
import { createSession, type MapSession, type SnapshotOptions } from '../../ml2drender/src/session.ts';
import type { StyleEdit } from '../../ml2drender/src/snapshot.ts';
import { syncImages, type ImageSet } from '../../ml2drender/src/images.ts';

export type { ProjectedBatch, ProjectedBatches } from '../../ml2drender/src/projected-batches.ts';
export type { VertexCandidate, VertexQueryOptions } from '../../ml2drender/src/nearest-vertices.ts';
export { FeatureSet } from '../../ml2drender/src/feature-set.ts';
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
export type {
  ClusterFeature, ClusterLeavesOptions, FeatureGeometry, FeatureQueryOptions, FeatureQueryResult,
  QueryGeometry, QueryPoint, RenderedFeature, SourceFeature, SourceQueryOptions, SourceQueryResult, SourceTarget,
} from '../../ml2drender/src/query.ts';

export type {
  Crs, CrsScreenTransform, FeatureState, ImageFormat, InitOptions, LngLatBox, OgcTileMatrixSet, ProjectedArea, ProjectedBox, ProjectedRenderer,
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
  applyBatch(json: string): number;
  setTicket(ticket: number): void;
  /** The render of `ticket` is over: tiles only it needed may go. */
  endTicket(ticket: number): void;
  setKeepBuckets(keep: boolean): void;
  setGlJsLineBreaks(enabled: boolean): void;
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

interface NativeCompiledStyle {
  dispose(): void;
}

interface Binding extends CameraMath {
  CompiledStyle: new (style: string, fixed?: boolean) => NativeCompiledStyle;
  compileStyle(style: string, fixed?: boolean): Promise<NativeCompiledStyle>;
  Renderer: {
    new (style: string, fixed?: boolean): NativeRenderer;
    fromStyle(style: NativeCompiledStyle): NativeRenderer;
  };
  validateOverlay(style: string): void;
  validateStyle(style: string): void;
  /** Box (4 numbers), height over width, CRS units per CSS pixel at zoom 0. */
  tileMatrix(projjson: string, grid: string, z: number, x: number, y: number): number[];
  project(projjson: string, lng: number, lat: number): number[];
  unproject(projjson: string, x: number, y: number): number[] | null;
  encodePng(rgba: Uint8Array, width: number, height: number): Promise<Uint8Array<ArrayBuffer>>;
  encodeWebp(rgba: Uint8Array, width: number, height: number, quality?: number): Promise<Uint8Array<ArrayBuffer>>;
  encodeJpeg(rgba: Uint8Array, width: number, height: number, quality: number): Promise<Uint8Array<ArrayBuffer>>;
}

/** The npm package with the addon for this platform. */
const target = `@ml2d/render-node-${process.platform}-${process.arch}${process.platform === 'linux' ? '-gnu' : ''}`;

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
    throw new Error(`@ml2d/render-node: no prebuilt addon for this platform (${target}). Use the WebAssembly package @ml2d/render instead.`, { cause: error });
  }
}

const binding = load();

interface PendingFetch extends SharedDownload {
  maxTicket: number;
  /** Draws that keep the response, as a later tile may need more letters of the same range. */
  glyphWaiters?: Set<Arrivals>;
}

interface Core {
  readonly native: NativeRenderer;
  readonly createdAt: number;
  lastGlobalState?: string | null;
  inFlight: number;
  retired: boolean;
  lock: Promise<unknown>;
  readonly tickets: Set<number>;
  /** Tickets of finished renders that `native` has not been told about. */
  ended: number[];
  readonly pending: Map<string, PendingFetch>;
}

const coordinates = {
  forward(projjson: string, lng: number, lat: number): [x: number, y: number] {
    const [x, y] = binding.project(projjson, lng, lat);
    return [x, y];
  },

  inverse(projjson: string, x: number, y: number): [lng: number, lat: number] | null {
    const result = binding.unproject(projjson, x, y);
    return result ? [result[0], result[1]] : null;
  },
};

/** The core in the addon. Overlapping renders fetch concurrently and share one core's cache. */
class NativeBackend implements Backend {
  readonly concurrentDraws = true;
  readonly tileCamera = binding.tileCamera;
  readonly fitLngLat = binding.fitLngLat;
  readonly fitSize = binding.fitSize;
  readonly cameraBbox = binding.cameraBbox;

  #style: string | NativeCompiledStyle;
  #images?: ImageSet;
  snapshot: StyleSnapshot;
  #disposed = false;
  readonly #loadResource: NonNullable<InitOptions['loadResource']>;
  readonly #onResourceError: InitOptions['onResourceError'];
  readonly #ttlMs: number;
  readonly #clock: () => number;
  readonly #tiles: TileRetention;
  readonly #queryable: boolean;
  readonly #fixed: boolean;
  readonly #glJsBreaks: boolean;
  readonly sourceFilters?: string;
  /** The reused core (none with a TTL of 0). */
  #core: Core | undefined;
  #ticket = 0;

  constructor(style: string | NativeCompiledStyle, snapshot: StyleSnapshot, loadResource: NonNullable<InitOptions['loadResource']>, ttlMs: number, tiles: TileRetention, clock: () => number, queryable: boolean, glJsBreaks: boolean, fixed: boolean, sourceFilters?: string, onResourceError?: InitOptions['onResourceError']) {
    this.#style = style;
    this.snapshot = snapshot;
    this.#loadResource = loadResource;
    this.#onResourceError = onResourceError;
    this.#ttlMs = ttlMs;
    this.#clock = clock;
    this.#tiles = tiles;
    this.#queryable = queryable;
    this.#fixed = fixed;
    this.#glJsBreaks = glJsBreaks;
    this.sourceFilters = sourceFilters;
  }

  async render(view: CoreView | CoreBox, state?: CoreState, signal?: AbortSignal, frame?: FrameOptions): Promise<RenderResult> {
    let attributions: RenderResult['attributions'] = [];
    let camera: ScreenCamera | undefined;
    let index: FeatureIndex | undefined;
    const bytes = await this.#run(
      view, null, state ?? { globalState: null, featureState: null }, signal, async (native, oldest) => {
        if (frame) camera = 'projjson' in view ? projectedCamera(view, coordinates) : native.screenCamera() ?? undefined;
        const pixels = await native.render(oldest);
        const raw = native.attributions();
        attributions = raw === '[]' ? [] : JSON.parse(raw);
        if (this.#queryable) index = native.takeFeatureIndex();
        return pixels;
      },
    );
    return { bytes, isLoading: false, isFading: false, camera, index, attributions };
  }

  exportTile(box: CoreBox, source: string, signal?: AbortSignal): Promise<Uint8Array<ArrayBuffer>> {
    return this.#run(box, source, undefined, signal, (native, oldest) => native.exportTile(oldest));
  }

  encode(rgba: Uint8Array<ArrayBuffer>, width: number, height: number, format: ImageFormat): Promise<Uint8Array<ArrayBuffer>> {
    if (format === 'png') return binding.encodePng(rgba, width, height);
    if (format === 'webp') return binding.encodeWebp(rgba, width, height);
    if ('webp' in format) return binding.encodeWebp(rgba, width, height, format.webp);
    return binding.encodeJpeg(rgba, width, height, format.jpeg);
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

  forward(projjson: string, lng: number, lat: number) {
    this.#assertUsable();
    return coordinates.forward(projjson, lng, lat);
  }

  inverse(projjson: string, x: number, y: number) {
    this.#assertUsable();
    return coordinates.inverse(projjson, x, y);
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
      invalidateBatches(this.#core.native);
    } else {
      const core = this.#makeCore(this.#createNative(json), now);
      this.#replaceCore(core);
      this.#releaseCore(core);
    }
    this.#style = json;
    this.snapshot = snapshot;
  }

  editLayers(json: string, captured: readonly StyleEdit[]): void {
    const core = this.#acquire();
    try {
      core.native.applyLayerEdits(json);
    } finally {
      this.#releaseCore(core);
    }
    this.snapshot.record(captured);
    invalidateBatches(core.native, captured);
    if (captured.some(e => e.type === 'remove-source')) forgetFeatureState(core.native);
  }

  prepare(): void {
    const core = this.#acquire();
    this.#releaseCore(core);
  }

  setImages(images: ImageSet | undefined): void {
    const core = this.#acquire();
    try {
      syncImages(core.native, images, (base, json, data) => core.native.syncImages(base, json, data));
    } finally {
      this.#releaseCore(core);
    }
    this.#images = images;
  }

  dispose(): void {
    this.#disposed = true;
    const core = this.#core;
    this.#core = undefined;
    if (core) {
      core.retired = true;
      if (core.inFlight === 0) core.native.dispose();
    }
  }

  #assertUsable(): void {
    if (this.#disposed) throw new Error('Renderer has been disposed');
  }

  #withNative<T>(core: Core, fn: () => Promise<T> | T): Promise<T> {
    const next = core.lock.then(async () => {
      try {
        return await fn();
      } catch (error) {
        if (this.#core === core) {
          core.retired = true;
          this.#core = undefined;
        }
        throw error;
      }
    });
    core.lock = next.catch(() => {});
    return next;
  }

  #applyRequest(
    core: Core,
    view: CoreView | CoreBox,
    source: string | null,
    state: CoreState | undefined,
    ticket: number,
  ): void {
    const { native } = core;
    if ('projjson' in view) native.setProjectedView(view);
    else native.setView(view);
    syncBatches(native, state?.projectedBatches, json => native.applyBatch(json));
    if (state !== undefined) {
      if (core.lastGlobalState !== state.globalState) {
        native.setGlobalState(state.globalState);
        core.lastGlobalState = state.globalState;
      }
      syncFeatureState(native, state.featureState, (base, json) => {
        if (native.syncFeatureStates) return native.syncFeatureStates(base, json);
        native.setFeatureStates(json || null);
        return 0;
      });
    }
    native.setExportSource(source);
    // Last, as changing the view advances the core's ticket.
    native.setTicket(ticket);
  }

  #fetch(core: Core, url: string, ticket: number, downloads?: RenderDownloads, glyphs?: Arrivals): Promise<void> {
    throwIfAborted(downloads?.signal);
    let entry = core.pending.get(url);
    if (entry) {
      if (ticket > entry.maxTicket) entry.maxTicket = ticket;
    } else {
      const controller = new AbortController();
      const created: PendingFetch = {
        controller, request: Promise.resolve(), liveWaiters: 0, maxTicket: ticket,
        forget: () => core.pending.get(url) === created && core.pending.delete(url),
      };
      created.request = Promise.resolve()
        .then(() => glyphs?.lookup(url) ?? this.#loadResource(url, controller.signal))
        .then(async (loaded) => {
          if (controller.signal.aborted || this.#disposed || core.inFlight === 0) return;
          const bytes = resourceBytes(loaded, url);
          if (created.glyphWaiters) for (const draw of created.glyphWaiters) draw.remember(url, bytes);
          const failures = await this.#withNative(core, async () => {
            if (controller.signal.aborted || this.#disposed || core.inFlight === 0) return null;
            core.native.setTicket(created.maxTicket);
            return core.native.provide(url, bytes);
          });
          if (failures && this.#onResourceError) {
            for (const failure of JSON.parse(failures) as ResourceFailure[]) this.#onResourceError(failure);
          }
        })
        .finally(created.forget);
      core.pending.set(url, created);
      entry = created;
    }
    if (glyphs) (entry.glyphWaiters ??= new Set()).add(glyphs);
    return waitFor(entry, downloads);
  }

  async #run(
    view: CoreView | CoreBox,
    source: string | null,
    state: CoreState | undefined,
    signal: AbortSignal | undefined,
    finish: (native: NativeRenderer, oldest: number) => Promise<Uint8Array<ArrayBuffer>>,
  ): Promise<Uint8Array<ArrayBuffer>> {
    this.#assertUsable();
    throwIfAborted(signal);
    const core = this.#acquireForRender();
    const ticket = ++this.#ticket;
    core.tickets.add(ticket);
    // Hold in-flight downloads across the async `needs()` round so a superseded draw
    // aborting synchronously does not cancel a download this render is about to join.
    let held: PendingFetch[] | undefined;
    if (core.pending.size > 0) {
      held = [...core.pending.values()];
      for (const entry of held) entry.liveWaiters++;
    }
    const releaseHeld = () => {
      if (!held) return;
      const entries = held;
      held = undefined;
      for (const entry of entries) {
        if (--entry.liveWaiters === 0 && entry.forget()) entry.controller.abort();
      }
    };
    let downloads: RenderDownloads | undefined;
    const pattern = source === null && overlapsByDefault(view) ? glyphPattern(this.snapshot.glyphs) : undefined;
    let arrivals: Arrivals | undefined;
    try {
      for (let round = 0; ; round++) {
        throwIfAborted(signal);
        this.#assertUsable();
        const step = await this.#withNative(core, async () => {
          if (signal?.aborted || this.#disposed) return { kind: 'cancelled' as const };
          this.#applyRequest(core, view, source, state, ticket);
          const urls = await core.native.needs();
          if (urls.length > 0) return { kind: 'fetch' as const, urls };
          if (signal?.aborted || this.#disposed) return { kind: 'cancelled' as const };
          let oldest = ticket;
          for (const t of core.tickets) if (t < oldest) oldest = t;
          for (const t of core.ended.splice(0)) core.native.endTicket(t);
          return { kind: 'done' as const, bytes: await finish(core.native, oldest) };
        });
        throwIfAborted(signal);
        this.#assertUsable();
        if (step.kind === 'done') {
          releaseHeld();
          return step.bytes;
        }
        if (step.kind === 'cancelled') {
          releaseHeld();
          continue;
        }
        if (signal || step.urls.length > 1) downloads ??= new RenderDownloads(signal);
        if (pattern && (arrivals || step.urls.length > 1)) {
          // Resumes as soon as a source arrives, to request what it needs next. It limits the rounds itself.
          arrivals ??= new Arrivals((this.#ttlMs === 0 ? 1 : 32) * 1024 * 1024);
          const waiting = arrivals.wait(step.urls, pattern, (url, glyphs) => this.#fetch(core, url, ticket, downloads, glyphs));
          releaseHeld();
          await waiting;
          continue;
        }
        if (round >= 32) throw new Error('Resource requests did not settle');
        const fetching = step.urls.map(url => this.#fetch(core, url, ticket, downloads));
        releaseHeld();
        await Promise.all(fetching);
      }
    } catch (error) {
      downloads?.cancel(error);
      throw error;
    } finally {
      releaseHeld();
      arrivals?.close();
      downloads?.close();
      core.tickets.delete(ticket);
      // Another render may be using the addon now, so the next one to draw passes it on.
      if (core.tickets.size > 0) core.ended.push(ticket);
      core.inFlight--;
      if (core.inFlight === 0) {
        const cleanup = core.lock.then(() => {
          if (core.inFlight > 0) return;
          if (core.retired || this.#core !== core) {
            core.native.dispose();
          } else if (this.#tiles !== 'lru') {
            core.native.trimTiles(this.#tiles === 'parent');
          }
        });
        core.lock = cleanup.catch(() => {});
        await cleanup;
      }
    }
  }

  #createNative(style: string | NativeCompiledStyle): NativeRenderer {
    const native = typeof style === 'string'
      ? new binding.Renderer(style, this.#fixed)
      : binding.Renderer.fromStyle(style);
    if (this.#queryable) native.enableFeatureQueries();
    if (this.#glJsBreaks) native.setGlJsLineBreaks(true);
    if (this.#ttlMs === 0 || this.#tiles !== 'lru') {
      // A core that discards buckets after each render drops them as soon as they are drawn.
      native.setKeepBuckets(false);
    }
    if (this.#images) syncImages(native, this.#images, (base, json, data) => native.syncImages(base, json, data));
    return native;
  }

  #makeCore(native: NativeRenderer, createdAt: number): Core {
    return {
      native,
      createdAt,
      lastGlobalState: null,
      inFlight: 0,
      retired: this.#ttlMs === 0,
      lock: Promise.resolve(),
      tickets: new Set(),
      ended: [],
      pending: new Map(),
    };
  }

  /** The current core, replaced once older than the cache TTL. With a TTL of 0, each call gets its own. */
  #acquire(): Core {
    const now = this.#clock();
    if (this.#core && now - this.#core.createdAt < this.#ttlMs) return this.#core;
    const native = this.#createNative(this.#style);
    const editsJson = this.snapshot.replay;
    if (editsJson) native.applyLayerEdits(editsJson);
    const core = this.#makeCore(native, now);
    this.#replaceCore(core);
    return core;
  }

  #acquireForRender(): Core {
    const core = this.#acquire();
    core.inFlight++;
    return core;
  }

  /** Keep `core` for later renders, unless the TTL is 0. */
  #replaceCore(core: Core): void {
    const old = this.#core;
    this.#core = this.#ttlMs === 0 ? undefined : core;
    if (old) {
      old.retired = true;
      if (old.inFlight === 0) old.native.dispose();
    }
  }

  /** Free a core acquired synchronously for a write when TTL is 0. */
  #releaseCore(core: Core): void {
    if (this.#core !== core && core.inFlight === 0) core.native.dispose();
  }
}

/** Options for {@link CompiledStyle.compile}. */
export interface CompileStyleOptions {
  /** Filters of vector and GeoJSON sources by source ID, baked into the compiled style. */
  sourceFilters?: InitOptions['sourceFilters'];
}

interface CompiledStyleState {
  readonly native: NativeCompiledStyle;
  readonly snapshot: StyleSnapshot;
  readonly sourceFilters?: string;
  disposed: boolean;
}

const compiledStates = new WeakMap<CompiledStyle, CompiledStyleState>();

/**
 * A MapLibre style parsed and compiled once on libuv's thread pool for reuse across {@link MapRenderer} instances.
 *
 * Pass a `CompiledStyle` to `MapRenderer.init(compiled, options)` to skip recompiling the style across renderers,
 * concurrent draws, and cache expirations while keeping each renderer's decoded tiles, sprites, and glyphs
 * independent. Call `dispose()` (or use `using`) once no more renderers need to open new cores from this style;
 * live cores already created from it keep their own references.
 */
export class CompiledStyle {
  private constructor(state: CompiledStyleState) {
    compiledStates.set(this, state);
  }

  /** Parse and compile a style on libuv's thread pool for reuse across renderers. */
  static async compile(style: StyleSpecification, options: CompileStyleOptions = {}): Promise<CompiledStyle> {
    const filters = sourceFiltersJson(options);
    const [prepared, snapshot] = prepareStyle(style, filters);
    const native = await binding.compileStyle(prepared, true);
    return new CompiledStyle({ native, snapshot, sourceFilters: filters, disposed: false });
  }

  /** Release the compiled style handle immediately instead of waiting for garbage collection. Safe to repeat. */
  dispose(): void {
    const state = compiledStates.get(this);
    if (!state || state.disposed) return;
    state.disposed = true;
    state.native.dispose();
  }

  /** Equivalent to `dispose()` at the end of a `using` scope. */
  [Symbol.dispose](): void { this.dispose(); }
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
  /** Snapshot a style object (or reuse a {@link CompiledStyle}) and load the renderer. Resource URLs are passed to `loadResource` as written. */
  static async init(style: StyleSpecification | CompiledStyle, options: InitOptions = {}): Promise<MapRenderer> {
    return new MapRenderer(createBackend(style, options));
  }
}

function createBackend(style: StyleSpecification | CompiledStyle, options: InitOptions, session?: SnapshotOptions) {
  const ttlMs = cacheTtl(options);
  const { queryable = false } = session ?? {};
  if (style instanceof CompiledStyle) {
    if (options.sourceFilters !== undefined) {
      throw new TypeError('Pass sourceFilters to CompiledStyle.compile instead of MapRenderer.init');
    }
    const state = compiledStates.get(style);
    if (!state) throw new TypeError('Invalid CompiledStyle');
    if (state.disposed) throw new Error('CompiledStyle has been disposed');
    return new NativeBackend(state.native, state.snapshot, options.loadResource ?? fetchResource, ttlMs, cacheTiles(options), cacheClock(options), queryable, glJsLineBreaks(options), !session, state.sourceFilters, options.onResourceError);
  }
  const filters = sourceFiltersJson(options);
  const prepared = prepareStyle(style, filters, session ? 'session' : undefined);
  return new NativeBackend(...prepared, options.loadResource ?? fetchResource, ttlMs, cacheTiles(options), cacheClock(options), queryable, glJsLineBreaks(options), !session, filters, options.onResourceError);
}

/** Create a declarative map session. The first submission initializes the renderer. */
export function createMapSession(options: SessionOptions = {}): MapSession {
  const { queryable, onResourceError = warnFailure } = options;
  return createSession(async style => createBackend(style, { ...options, onResourceError }, { queryable }), options);
}

/** Options for a declarative native map session. */
export type SessionOptions = InitOptions & SnapshotOptions;
