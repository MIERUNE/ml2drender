import { FrameBitmaps, readBitmap } from './frame-bitmaps.ts';
import {
  coreView, resourceBytes, type Attribution, type CameraState, type CrsScreenTransform, type ScreenCamera, type InitOptions, type ReadonlyView, type RenderedImage, type ResourceFailure, type View, warnFailure,
} from './api.ts';
import { projectedCamera, projectPoint, noCrs, rememberPlane, unprojectPoint } from './camera.ts';
import { sharedWasm, wasmCoordinates } from './wasm-bridge.ts';
import { wasmLimit } from './wasm-memory.ts';
import { getFrameUpdate, recordUpdate } from './frame-update.ts';
import { capture, sameValue } from './snapshot.ts';
import {
  attachSources, detachSources, encodeSources, sameSources, type DetachedSource, type KnownSources, type SentSource, type SourceBatches,
} from './source-transfer.ts';
import type { MapOverlay } from './overlays.ts';
import type { VertexCandidate, VertexQueryOptions } from './nearest-vertices.ts';
import type {
  ClusterFeature, ClusterLeavesOptions, FeatureQueryOptions, FeatureQueryResult, QueryGeometry, QueryPoint,
  SourceQueryOptions, SourceQueryResult, SourceTarget,
} from './query.ts';
import {
  frameCamera, interruptFlag, notifyAll, rejected, type DisplayFrame, type MapFrame, type MapSession, type MapSnapshot, type RenderHints, type WorkerHints,
  type RevisionToken, type SubmitOutcome,
} from './session.ts';

type ResourceLoader = NonNullable<InitOptions['loadResource']>;

/**
 * Minimal message-passing endpoint satisfied by Web `Worker`, `DedicatedWorkerGlobalScope` (`self`),
 * and `MessagePort` (including Node `MessageChannel` ports).
 */
export interface WorkerEndpoint {
  postMessage(message: unknown, transfer?: Transferable[]): void;
  addEventListener(type: string, listener: (event: any) => void): void;
  removeEventListener(type: string, listener: (event: any) => void): void;
  start?(): void;
}

/**
 * Identity, view and coordinates of the displayed worker frame, with asynchronous feature queries.
 */
export interface WorkerPresentedMap extends CrsScreenTransform {
  readonly revision: number;
  readonly sequence: number;
  /** The requested view with defaults filled in. */
  readonly view: Required<Omit<ReadonlyView, 'pitch'>>;
  /** Source credits for this frame, in first visible layer order. Treat `html` as untrusted. */
  readonly attributions: readonly Attribution[];
  /** Whether resources were missing when this frame was drawn. It stays true after a failed download. */
  readonly isLoading: boolean;
  /** What drew this frame. */
  readonly renderer: 'cpu' | 'webgpu';
  /** Why the CPU drew a frame of a session that asked for WebGPU. */
  readonly fallback?: string;
  /** Degrees to CSS pixels from the top left. Offscreen points are valid. Hidden globe points return null.
   * Computed on the calling thread, so that markers can move in step with the frame. */
  project(lngLat: readonly [lng: number, lat: number]): [x: number, y: number] | null;
  /** CSS pixels to degrees. Returns null where the projection has no inverse. */
  unproject(point: readonly [x: number, y: number]): [lng: number, lat: number] | null;
  /** Query rendered features on this displayed frame inside the worker.
   * Rejects if `queryable` was off, the frame was replaced, or the session was disposed. */
  queryRenderedFeatures(geometry?: QueryGeometry, options?: FeatureQueryOptions): Promise<FeatureQueryResult>;
  /** Vertices of `projectedBatches` features near a point, nearest first, with the coordinates as submitted.
   * Features that share a corner each appear. Only features drawn in this frame within the search box are
   * found, so search your own coordinates to include hidden ones.
   * Rejects if queryable was off, the frame was replaced, or a named source has no batch.
   * @experimental */
  nearestVertices(point: QueryPoint, options?: VertexQueryOptions): Promise<VertexCandidate[]>;
  /** Query features from loaded tiles of a vector or GeoJSON source on this displayed frame inside the worker.
   * Rejects if `queryable` was off, the frame was replaced, or the session was disposed. */
  querySourceFeatures(source: SourceTarget, options?: SourceQueryOptions): Promise<SourceQueryResult>;
  /** Lowest zoom level at which a cluster splits into multiple children on this displayed frame inside the worker. */
  getClusterExpansionZoom(source: SourceTarget, clusterId: number): Promise<number>;
  /** Immediate children (sub-clusters or leaf points) of a cluster on this displayed frame inside the worker. */
  getClusterChildren(source: SourceTarget, clusterId: number): Promise<ClusterFeature[]>;
  /** Original leaf points belonging to a cluster on this displayed frame inside the worker. */
  getClusterLeaves(source: SourceTarget, clusterId: number, options?: ClusterLeavesOptions): Promise<ClusterFeature[]>;
}

/** Readable store of the currently displayed worker frame, usable with Svelte and React `useSyncExternalStore`. */
export interface WorkerPresentedMapStore {
  getSnapshot(): WorkerPresentedMap | undefined;
  subscribe(listener: (map: WorkerPresentedMap | undefined) => void): () => void;
}

/**
 * Main-thread proxy for a {@link MapSession} running in a Web Worker or across a `MessagePort`.
 * Transfers rendered RGBA buffers zero-copy, preserves {@link getFrameUpdate} dirty-rectangle hints,
 * commits presentation and converts coordinates synchronously on the main thread, and runs picking queries
 * asynchronously in the worker against the exact displayed frame.
 */
export interface WorkerMapSession {
  readonly presented: WorkerPresentedMapStore;
  /** Matching sourceVersions skip transfer of sources confirmed by the worker.
   * During a draw, consecutive camera-only submissions may share a single update.
   * Earlier views then resolve as `superseded` once the worker accepts the latest view. */
  submit(next: MapSnapshot): Promise<SubmitOutcome>;
  /** Move the camera and keep the rest of the latest valid submission. Only the view crosses the port.
   * See {@link MapSession.submitView}. */
  submitView(view: View): Promise<SubmitOutcome>;
  /** Receives the published revision for new declarations and no revision for other redraws. */
  subscribe(invalidate: (revision?: number) => void): () => void;
  render(nowMs?: number, hints?: RenderHints): Promise<MapFrame | undefined>;
  /** While a submission is unresolved, returns false without drawing and schedules
   * another invalidation once the worker has confirmed the active revision. */
  presentFrame(frame: DisplayFrame, commit: () => void | undefined): boolean;
  /** Same revision checks as presentFrame, with synchronous access to the software image. */
  present(frame: MapFrame, draw: (image: RenderedImage) => void): boolean;
  /** Clear failure backoff for failed progressive downloads in the worker and request a redraw
   * if any can be retried. Resolves to false when disposed or when no failed downloads exist. */
  retryFailed(): Promise<boolean>;
  /** Detach listeners, reject pending RPCs, and notify the worker to dispose its session.
   * Caller remains responsible for calling `worker.terminate()` or `port.close()`. Safe to repeat. */
  dispose(): void;
}

/** Host options for {@link createWorkerSession}. */
export interface WorkerSessionOptions {
  /** Optional host module for synchronous project/unproject in a projected CRS.
   * Browsers load the bundled module on the first projected frame by default. */
  wasm?: WebAssembly.Module;
  /** Allow new input to interrupt a refresh of the displayed revision between layers.
   * Requires shared memory and a worker using the optional `interruptible` Wasm build.
   * Otherwise the draw runs to completion. Defaults to false.
   * @experimental */
  interruptible?: boolean;
  /** Optional resource loader executed on the host thread and bridged to the worker when requested.
   * Omit to let the worker fetch resources directly with its own `fetch` or custom loader. */
  loadResource?: ResourceLoader;
  /** Treat submitted snapshot branches (`style`, `overlays`, `images`, `slots`, `globalState`,
   * `featureState`, `sourceVersions`) as immutable so unchanged top-level references are omitted
   * from `postMessage` payloads and reused by reference inside the worker. So are unchanged sources
   * and the unchanged features of a GeoJSON source, both matched by reference. Large
   * feature arrays may be read across multiple tasks after submit returns. Overlay
   * `featureState` arrays are also matched by scope when the overlays list changes. */
  immutable?: boolean;
  /** Receive progressive download errors forwarded from the worker. Defaults to `console.error`. */
  onError?: (error: unknown) => void;
  /** Receive resources that the worker could not read. Defaults to `console.warn`. The worker does not wait for
   * this callback, so throwing from it does not fail a render as it does without a worker. */
  onResourceError?: (failure: ResourceFailure) => void;
}

/** Options passed to a {@link WorkerSessionFactory} inside {@link serveWorkerSession}. */
export interface WorkerServerContext {
  /** Bridged host loader when the host supplied `loadResource`, or `undefined` to use the worker's default loader. */
  readonly loadResource?: ResourceLoader;
  /** Forward progressive download errors to the host's `onError` callback. */
  readonly onError: (error: unknown) => void;
  /** Forward unreadable resources to the host's `onResourceError` callback. */
  readonly onResourceError: (failure: ResourceFailure) => void;
}

/** Factory creating the worker-side {@link MapSession} inside {@link serveWorkerSession}. */
export type WorkerSessionFactory = (context: WorkerServerContext) => MapSession;

/** Options for {@link serveWorkerSession}. */
export interface WorkerServerOptions {
  /** Transfer rendered RGBA `ArrayBuffer`s zero-copy (default `true`). Set to `false` if the
   * worker session enables `reusePixelBuffer: true` so the worker's retained buffer is not detached. */
  transfer?: boolean;
}

interface WireUpdate {
  readonly dx: number;
  readonly dy: number;
  readonly count: number;
  readonly rects: Uint32Array<ArrayBuffer>;
  readonly previousSequence?: number;
}

interface WireFrame {
  readonly revision: number;
  readonly sequence: number;
  readonly view: Required<Omit<ReadonlyView, 'pitch'>>;
  readonly width: number;
  readonly height: number;
  /** The pixels, unless there is a `bitmap`. */
  readonly data?: Uint8ClampedArray<ArrayBuffer>;
  readonly bitmap?: ImageBitmap;
  readonly fallback?: string;
  readonly attributions: readonly Attribution[];
  readonly isLoading: boolean;
  readonly isFading: boolean;
  readonly needsRedraw: boolean;
  readonly update?: WireUpdate;
  readonly camera?: CameraState;
}

type DeltaField = 'style' | 'overlays' | 'images' | 'slots' | 'globalState' | 'featureState' | 'sourceVersions';

type SnapshotRefs = Partial<Record<DeltaField, unknown>> & {
  overlayStates?: Map<string, NonNullable<MapOverlay['featureState']>>;
};

const SIMPLE_DELTA_FIELDS: readonly ('images' | 'slots' | 'globalState' | 'featureState')[] = [
  'images', 'slots', 'globalState', 'featureState',
];

type WireSnapshot = Partial<MapSnapshot> & { readonly view: MapSnapshot['view'] };

interface Submission {
  readonly snapshot: WireSnapshot;
  /** The snapshot holds nothing but a view for `submitView`. */
  readonly viewOnly?: true;
  readonly reuse?: readonly DeltaField[];
  readonly reuseOverlayStates?: ReadonlySet<string>;
  /** Immutable sources and FeatureSets, held by reference until the message is posted. The snapshot has `null` in their place. */
  readonly detached?: readonly DetachedSource[];
}

// Only combine ordinary cameras. Let the session report malformed inputs and
// pitch diagnostics in order, so a bad view can never replace a valid one.
function ordinaryCamera(view: MapSnapshot['view']): boolean {
  try {
    if (!Array.isArray(view.center) || view.center.length !== 2 || 'pitch' in view) return false;
    coreView(view, false);
    return true;
  } catch {
    return false;
  }
}

/** Copy objects and arrays, reading through reactive proxies. Buffers and other built-ins stay as they are. */
function plain(value: unknown): unknown {
  if (Array.isArray(value)) return Array.from(value, plain);
  if (!value || Object.prototype.toString.call(value) !== '[object Object]') return value;
  return Object.fromEntries(Object.entries(value).map(([key, field]) => [key, plain(field)]));
}

/** Structured clone refuses proxies, such as Svelte's `$state`. Pay for a copy only if there is one. */
function withPlain<T, R>(value: T, use: (value: T) => R): R {
  try {
    return use(value);
  } catch (error) {
    if ((error as DOMException | undefined)?.name !== 'DataCloneError') throw error;
    return use(plain(value) as T);
  }
}

// A mutable style still needs a synchronous read on each submit. Compare it to
// our own copy and allocate only changed branches. Versioned sources may have
// non-JSON placeholders that only the worker can resolve.
function captureSubmission(message: Submission, previous?: Submission): Submission | SubmitOutcome {
  if (!previous?.snapshot.style || message.snapshot.sourceVersions || previous.snapshot.sourceVersions) {
    return cloneSubmission(message);
  }
  const { style, ...rest } = message.snapshot;
  let owned: WireSnapshot['style'];
  try {
    owned = capture(style, previous.snapshot.style) as WireSnapshot['style'];
  } catch (error) {
    return rejected('snapshot', error);
  }
  const copy = cloneSubmission({ ...message, snapshot: rest });
  return { ...copy, snapshot: { ...copy.snapshot, style: owned } };
}

/** Copy a message, except for its detached sources. */
function cloneSubmission<T extends Submission>({ detached, ...message }: T): T {
  const copy = withPlain(message, value => structuredClone(value)) as T;
  return detached ? { ...copy, detached } : copy;
}

function sameDeclaration(a: Submission, b: Submission): boolean {
  if (!sameSources(a.detached, b.detached)) return false;
  // Images have non-JSON buffers and scoped deltas depend on the preceding acknowledgement.
  if (a.viewOnly !== b.viewOnly) return false;
  if (a.snapshot.images || b.snapshot.images || a.reuseOverlayStates || b.reuseOverlayStates) return false;
  const { view: av, ...left } = a.snapshot;
  const { view: bv, ...right } = b.snapshot;
  return ordinaryCamera(av) && ordinaryCamera(bv) && sameValue(a.reuse, b.reuse) && sameValue(left, right);
}

type HostMessage =
  | { readonly type: 'rows'; readonly index: number; readonly rows: unknown[] }
  | { readonly type: 'discardRows' }
  | { readonly type: 'init'; readonly hasHostLoader: boolean }
  | ({ readonly type: 'submit'; readonly id: number; readonly sources?: readonly SentSource[] } & Submission)
  | { readonly type: 'render'; readonly id: number; readonly nowMs?: number; readonly hints?: RenderHints; readonly interrupt?: Int32Array }
  | { readonly type: 'present'; readonly sequence: number }
  | {
      readonly type: 'query';
      readonly id: number;
      readonly sequence: number;
      readonly geometry?: QueryGeometry;
      readonly options?: FeatureQueryOptions;
    }
  | {
      readonly type: 'nearestVertices';
      readonly id: number;
      readonly sequence: number;
      readonly point: QueryPoint;
      readonly options?: VertexQueryOptions;
    }
  | {
      readonly type: 'querySource';
      readonly id: number;
      readonly sequence: number;
      readonly source: SourceTarget;
      readonly options?: SourceQueryOptions;
    }
  | {
      readonly type: 'clusterExpansionZoom';
      readonly id: number;
      readonly sequence: number;
      readonly source: SourceTarget;
      readonly clusterId: number;
    }
  | {
      readonly type: 'clusterChildren';
      readonly id: number;
      readonly sequence: number;
      readonly source: SourceTarget;
      readonly clusterId: number;
    }
  | {
      readonly type: 'clusterLeaves';
      readonly id: number;
      readonly sequence: number;
      readonly source: SourceTarget;
      readonly clusterId: number;
      readonly options?: ClusterLeavesOptions;
    }
  | { readonly type: 'retryFailed'; readonly id: number }
  | { readonly type: 'resource'; readonly id: number; readonly bytes: Awaited<ReturnType<ResourceLoader>>; readonly error?: string }
  | { readonly type: 'dispose' };

type WorkerMessage =
  | { readonly type: 'invalidate'; readonly revision?: number }
  | { readonly type: 'error'; readonly message: string }
  | { readonly type: 'resourceError'; readonly failure: ResourceFailure }
  | { readonly type: 'submitResult'; readonly id: number; readonly outcome: SubmitOutcome }
  | { readonly type: 'renderResult'; readonly id: number; readonly frame?: WireFrame }
  /** The render waits for something other than the worker's own work, such as a download. */
  | { readonly type: 'renderWaiting'; readonly id: number }
  | { readonly type: 'rpcResult'; readonly id: number; readonly value: unknown }
  | { readonly type: 'rpcError'; readonly id: number; readonly message: string }
  | { readonly type: 'load'; readonly id: number; readonly url: string }
  | { readonly type: 'cancel'; readonly id: number };

const PROTOCOL = '__ml2drender_worker_session__';

interface Envelope<T> {
  readonly [PROTOCOL]: 1;
  readonly payload: T;
}

function wrap<T>(payload: T): Envelope<T> {
  return { [PROTOCOL]: 1, payload };
}

function unwrap<T>(data: unknown): T | undefined {
  if (data && typeof data === 'object' && (data as Record<string, unknown>)[PROTOCOL] === 1) {
    return (data as Envelope<T>).payload;
  }
  return undefined;
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function encodeVersions(
  versions: Readonly<Record<string, RevisionToken>> | undefined,
  symbols: Map<symbol, string>,
): Record<string, string | number> | undefined {
  if (!versions) return undefined;
  const out: Record<string, string | number> = Object.create(null);
  for (const [k, v] of Object.entries(versions)) {
    if (typeof v === 'symbol') {
      let id = symbols.get(v);
      if (!id) {
        id = `y:${symbols.size + 1}`;
        symbols.set(v, id);
      }
      out[k] = id;
    } else if (typeof v === 'string') {
      out[k] = `s:${v}`;
    } else {
      out[k] = v;
    }
  }
  return out;
}

// Only the worker owns source data. The host remembers the tokens it acknowledged,
// separately for the base (undefined) and each overlay scope.
type SentVersions = Map<string | undefined, Map<string, string | number>>;

function encodeSnapshot(
  snapshot: MapSnapshot,
  symbols: Map<symbol, string>,
  confirmed: SentVersions,
  confirmedRefs: SnapshotRefs | undefined,
  immutable: boolean,
) {
  const sent: SentVersions = new Map();
  const shared: SentVersions = new Map();
  const reuse: DeltaField[] = [];
  const nextRefs: SnapshotRefs | undefined = immutable ? {
    style: snapshot.style,
    overlays: snapshot.overlays,
    images: snapshot.images,
    slots: snapshot.slots,
    globalState: snapshot.globalState,
    featureState: snapshot.featureState,
    sourceVersions: snapshot.sourceVersions,
  } : undefined;
  let sharedRefs: SnapshotRefs | undefined;
  let reuseOverlayStates: Set<string> | undefined;
  let elideStyle = false;
  let elideOverlays = false;
  if (nextRefs && confirmedRefs) {
    sharedRefs = {};
    const sameSourceVersions = Object.hasOwn(confirmedRefs, 'sourceVersions')
      && Object.is(confirmedRefs.sourceVersions, snapshot.sourceVersions);
    if (sameSourceVersions) {
      reuse.push('sourceVersions');
      sharedRefs.sourceVersions = snapshot.sourceVersions;
      if (Object.hasOwn(confirmedRefs, 'style') && Object.is(confirmedRefs.style, snapshot.style)) {
        elideStyle = true;
        reuse.push('style');
        sharedRefs.style = snapshot.style;
      }
    }
    if (Object.hasOwn(confirmedRefs, 'overlays') && Object.is(confirmedRefs.overlays, snapshot.overlays)) {
      elideOverlays = true;
      reuse.push('overlays');
      sharedRefs.overlays = snapshot.overlays;
      nextRefs.overlayStates = confirmedRefs.overlayStates;
      sharedRefs.overlayStates = confirmedRefs.overlayStates;
    }
    for (const field of SIMPLE_DELTA_FIELDS) {
      if (Object.hasOwn(confirmedRefs, field) && Object.is(confirmedRefs[field], snapshot[field])) {
        reuse.push(field);
        sharedRefs[field] = snapshot[field];
      }
    }
  }
  function encode<T extends MapSnapshot | MapOverlay>(fragment: T, scope?: string): T {
    const sourceVersions = encodeVersions(fragment.sourceVersions, symbols);
    if (!sourceVersions) return fragment;
    const sources = fragment.style?.sources;
    const previous = confirmed.get(scope);
    const versions = new Map<string, string | number>();
    let compact: Record<string, unknown> | undefined;
    if (sources && typeof sources === 'object' && !Array.isArray(sources)) {
      for (const [id, token] of Object.entries(sourceVersions)) {
        if (token === undefined || !Object.hasOwn(sources, id) || sources[id] === undefined) continue;
        versions.set(id, token);
        if (Object.is(previous?.get(id), token)) {
          // Keep the source ID so captureStyle can resolve the token. If that fails,
          // the non-finite placeholder makes capture reject the declaration.
          compact ??= { ...sources };
          compact[id] = NaN;
          if (!shared.has(scope)) shared.set(scope, new Map());
          shared.get(scope)!.set(id, token);
        }
      }
    }
    if (versions.size) sent.set(scope, versions);
    return { ...fragment, sourceVersions, ...(compact && { style: { ...fragment.style, sources: compact } }) };
  }
  let encoded: WireSnapshot;
  if (elideStyle) {
    const baseVersions = confirmed.get(undefined);
    if (baseVersions) {
      sent.set(undefined, new Map(baseVersions));
      shared.set(undefined, new Map(baseVersions));
    }
    encoded = snapshot;
  } else {
    encoded = encode(snapshot);
  }
  if (elideOverlays) {
    for (const [scope, versions] of confirmed) {
      if (scope !== undefined) {
        sent.set(scope, new Map(versions));
        shared.set(scope, new Map(versions));
      }
    }
  } else if (snapshot.overlays?.some(o => o.sourceVersions || (immutable && o.featureState?.length))) {
    const overlays = snapshot.overlays.map(o => {
      const overlay = encode(o, o.scope);
      if (!nextRefs || !overlay.featureState?.length) return overlay;
      // A component can rebuild its wrapper or move in the list without editing its selection.
      const { scope, featureState } = overlay;
      (nextRefs.overlayStates ??= new Map()).set(scope, featureState);
      if (!sharedRefs || confirmedRefs?.overlayStates?.get(scope) !== featureState) return overlay;
      (sharedRefs.overlayStates ??= new Map()).set(scope, featureState);
      (reuseOverlayStates ??= new Set()).add(scope);
      const { featureState: _state, ...rest } = overlay;
      return rest;
    });
    encoded = { ...encoded, overlays };
  }
  if (reuse.length) {
    const delta: Record<string, unknown> = { ...encoded };
    for (const field of reuse) delete delta[field];
    encoded = delta as WireSnapshot;
  }
  return { encoded, reuse: reuse.length ? reuse : undefined, reuseOverlayStates, sent, shared, nextRefs, sharedRefs };
}

function noWorkerEncode(): Promise<Uint8Array<ArrayBuffer>> {
  return Promise.reject(new Error('Image encoding is not supported on transferred worker frames'));
}

/**
 * Create a main-thread {@link WorkerMapSession} proxy connected to {@link serveWorkerSession}
 * on the other end of `endpoint`.
 */
export function createWorkerSession(
  endpoint: WorkerEndpoint,
  options: WorkerSessionOptions = {},
): WorkerMapSession {
  const { wasm, loadResource, immutable = false, onError = (error: unknown) => console.error(error), onResourceError = warnFailure } = options;
  const listeners = new Set<(revision?: number) => void>();
  const observers = new Set<(map: WorkerPresentedMap | undefined) => void>();
  const pending = new Map<number, { resolve: (v: any) => void; reject: (e: unknown) => void }>();
  const loaders = new Map<number, AbortController>();
  const symbols = new Map<symbol, string>();
  const seqToToken = new Map<number, symbol>();
  const bitmaps = new FrameBitmaps();
  const frames = new WeakMap<DisplayFrame, { revision: number; sequence: number; camera?: ScreenCamera }>();

  let nextId = 0;
  let disposed = false;
  let presenting = false;
  let submissions = 0;
  let skipped = false;
  let confirmed: SentVersions = new Map();
  let confirmedRefs: SnapshotRefs | undefined;
  const sentSources: KnownSources = new Map();
  type Deferred = Array<Extract<HostMessage, { id: number }>>;
  let duringCommit: Deferred | undefined;
  let duringTransfer: Deferred | undefined;
  // Protect the first frame of each revision so a fast drag cannot starve the
  // display. A refresh of an already shown revision can yield to new input.
  const drawing = new Set<number>();
  const interrupts = new Map<number, Int32Array>();
  const interruptible = options.interruptible && typeof SharedArrayBuffer !== 'undefined' && globalThis.crossOriginIsolated !== false;
  let canYield = false;
  const held: { id: number; latest: Submission; result: Promise<SubmitOutcome> }[] = [];
  let heldCount = 0; // Count callers, including those sharing a worker request.
  // The host cannot validate a camera against the worker's current or pending
  // CRS. Keep projected views in order until the worker has checked their centers.
  let mayBeProjected = false;
  let latestRevision = 0;
  let displayed: WorkerPresentedMap | undefined;

  function post(message: HostMessage, sent?: () => void) {
    withPlain(message, value => endpoint.postMessage(wrap(value)));
    sent?.();
    // A failed clone must leave the active draw alone.
    if (message.type === 'submit' || message.type === 'dispose') {
      for (const flag of interrupts.values()) Atomics.store(flag, 0, 1);
    }
  }

  // Only the final submit changes the source history on either end. Yield between
  // posts so cloning one large collection doesn't block input for a whole frame.
  function postRows(
    message: Extract<HostMessage, { type: 'submit' }>, batches: SourceBatches, sent: () => void,
  ) {
    // Schedule ordinary tasks so input and timers can run between chunks.
    const { port1, port2 } = new MessageChannel();
    const nextTask = () => new Promise<void>(resolve => {
      port1.onmessage = () => resolve();
      port2.postMessage(null);
    });
    const deferred: Deferred = [];
    duringTransfer = deferred;
    void transfer();

    async function transfer() {
      try {
        for (const [index, parts] of batches) {
          for (const rows of parts) {
            if (disposed) return;
            post({ type: 'rows', index, rows });
            await nextTask();
          }
        }
        if (!disposed) post(message, sent);
      } catch (error) {
        pending.get(message.id)?.reject(error);
        pending.delete(message.id);
        if (!disposed) {
          try { post({ type: 'discardRows' }); } catch { /* endpoint already closed */ }
        }
      } finally {
        port1.close();
        port2.close();
        duringTransfer = undefined;
        flushDeferred(deferred);
      }
    }
  }

  function send(payload: HostMessage) {
    // Preserve submit/render order. Resource replies and displayed-frame queries
    // can still make progress while a new declaration is being sent.
    const deferred = duringCommit ?? (payload.type === 'submit' || payload.type === 'render'
      || payload.type === 'retryFailed' ? duringTransfer : undefined);
    if (deferred && 'id' in payload) {
      deferred.push(payload.type === 'submit' ? cloneSubmission(payload) : withPlain(payload, value => structuredClone(value)));
    } else if (payload.type === 'submit' && payload.detached) {
      const { detached, ...rest } = payload;
      const { sources, batches, sent } = encodeSources(sentSources, rest.snapshot, detached, rest.reuse);
      if (batches) {
        // The view, unlike the detached immutable sources, can change after submit returns.
        const view = withPlain(rest.snapshot.view, value => structuredClone(value));
        postRows({ ...rest, snapshot: { ...rest.snapshot, view }, sources }, batches, sent);
      } else post({ ...rest, sources }, sent);
    } else post(payload);
  }

  function holdSubmission(message: Submission) {
    const last = held.at(-1);
    if (last && !mayBeProjected && sameDeclaration(last.latest, message)) {
      last.latest = message;
      heldCount++;
      return last;
    }
    const id = ++nextId;
    const result = new Promise<SubmitOutcome>((resolve, reject) => pending.set(id, { resolve, reject }));
    const group = { id, latest: message, result };
    held.push(group);
    heldCount++;
    return group;
  }

  function releaseHeld() {
    if (!heldCount) return;
    heldCount = 0;
    for (const { id, latest } of held.splice(0)) {
      try {
        send({ type: 'submit', id, ...latest });
      } catch (error) {
        pending.get(id)?.reject(error);
        pending.delete(id);
      }
    }
  }

  /** Stop holding submissions for one draw, or for all of them. */
  function endDraw(id?: number) {
    if (id === undefined) drawing.clear();
    else drawing.delete(id);
    if (!disposed && !drawing.size) releaseHeld();
  }

  function rejectAll(error: Error) {
    for (const entry of pending.values()) entry.reject(error);
    pending.clear();
    for (const controller of loaders.values()) controller.abort();
    loaders.clear();
  }

  function rpc<T>(sendRequest: (id: number) => void): Promise<T> {
    if (disposed) return Promise.reject(new Error('Worker session is disposed'));
    const id = ++nextId;
    return new Promise<T>((resolve, reject) => {
      pending.set(id, { resolve, reject });
      try {
        sendRequest(id);
      } catch (error) {
        pending.delete(id);
        reject(error);
      }
    });
  }

  function makePresented(frame: DisplayFrame, camera?: ScreenCamera): WorkerPresentedMap {
    const { revision, sequence, view, attributions, isLoading, renderer, fallback } = frame;
    const knownCamera = () => {
      if (!camera) throw new Error('The worker did not send the camera of this frame');
      return camera;
    };
    const ensureActive = () => {
      if (disposed || displayed?.sequence !== sequence) {
        throw new Error('Presented frame is no longer active');
      }
    };
    return Object.freeze<WorkerPresentedMap>({
      revision,
      sequence,
      view,
      attributions,
      isLoading,
      renderer,
      ...(fallback !== undefined && { fallback }),
      crsToScreen: camera?.crsToScreen ?? noCrs,
      screenToCrs: camera?.screenToCrs ?? noCrs,
      project: lngLat => knownCamera().project(...lngLat),
      unproject: point => knownCamera().unproject(...point),
      async queryRenderedFeatures(geometry, queryOptions) {
        ensureActive();
        return rpc<FeatureQueryResult>(id => send({ type: 'query', id, sequence, geometry, options: queryOptions }));
      },
      async nearestVertices(point, queryOptions) {
        ensureActive();
        return rpc<VertexCandidate[]>(id => send({ type: 'nearestVertices', id, sequence, point, options: queryOptions }));
      },
      async querySourceFeatures(source, queryOptions) {
        ensureActive();
        return rpc<SourceQueryResult>(id => send({ type: 'querySource', id, sequence, source, options: queryOptions }));
      },
      async getClusterExpansionZoom(source, clusterId) {
        ensureActive();
        return rpc<number>(id => send({ type: 'clusterExpansionZoom', id, sequence, source, clusterId }));
      },
      async getClusterChildren(source, clusterId) {
        ensureActive();
        return rpc<ClusterFeature[]>(id => send({ type: 'clusterChildren', id, sequence, source, clusterId }));
      },
      async getClusterLeaves(source, clusterId, leavesOptions) {
        ensureActive();
        return rpc<ClusterFeature[]>(id => send({ type: 'clusterLeaves', id, sequence, source, clusterId, options: leavesOptions }));
      },
    });
  }

  function materializeFrame(wire: WireFrame, camera?: ScreenCamera): MapFrame {
    if (wire.revision > latestRevision) latestRevision = wire.revision;
    const { bitmap, fallback, data } = wire;
    if (bitmap) bitmaps.add(wire.sequence, bitmap);
    if (wire.update && data) {
      const prevToken = wire.update.previousSequence !== undefined
        ? seqToToken.get(wire.update.previousSequence)
        : undefined;
      const token = recordUpdate(data.buffer, wire.update, prevToken);
      seqToToken.set(wire.sequence, token);
      for (const seq of seqToToken.keys()) {
        if (seq < wire.sequence - 16) seqToToken.delete(seq);
      }
    }
    let pixels = data;
    const image: RenderedImage = {
      width: wire.width,
      height: wire.height,
      get data() { return pixels ??= readBitmap(bitmap!); },
      attributions: wire.attributions,
      isLoading: wire.isLoading,
      isFading: wire.isFading,
      toPng: noWorkerEncode,
      toWebp: noWorkerEncode,
      toJpeg: noWorkerEncode,
    };
    const frame: MapFrame = {
      revision: wire.revision,
      sequence: wire.sequence,
      view: wire.view,
      width: wire.width,
      height: wire.height,
      attributions: wire.attributions,
      isLoading: wire.isLoading,
      needsRedraw: wire.needsRedraw,
      renderer: bitmap ? 'webgpu' : 'cpu',
      ...(fallback !== undefined && { fallback }),
      ...(bitmap && { bitmap }),
      image,
      readImage: async () => {
        void image.data; // Read a bitmap while it is open.
        return image;
      },
    };
    frames.set(frame, { revision: wire.revision, sequence: wire.sequence, camera });
    return frame;
  }

  async function finishDraw(id: number, frame?: WireFrame) {
    const entry = pending.get(id);
    if (!entry) return frame?.bitmap?.close();
    try {
      const state = frame?.camera;
      let camera: ScreenCamera | undefined;
      if (state && 'projjson' in state) {
        // Keep the RPC pending during the first host load so disposal can cancel it.
        const w = await sharedWasm(wasm, wasmLimit(wasm));
        if (!pending.has(id)) return frame?.bitmap?.close();
        camera = projectedCamera(state, wasmCoordinates(w));
      } else if (state) {
        camera = {
          state,
          project: (lng, lat) => projectPoint(state, [lng, lat]),
          unproject: (x, y) => unprojectPoint(state, [x, y]),
        };
      }
      entry.resolve(frame && materializeFrame(frame, camera));
      // The caller normally presents the frame before this timer runs.
      if (frame) setTimeout(() => endDraw(id), 0);
      else endDraw(id);
    } catch (error) {
      entry.reject(error);
      endDraw(id);
    } finally {
      pending.delete(id);
    }
  }

  function onMessage(event: MessageEvent) {
    if (disposed) return;
    const msg = unwrap<WorkerMessage>(event.data);
    if (!msg) return;
    switch (msg.type) {
      case 'invalidate':
        // Publication already requests a replacement for any skipped frame.
        // Resource notifications alone cannot confirm the pending submission.
        if (msg.revision !== undefined) skipped = false;
        notifyAll(listeners, msg.revision);
        return;
      case 'error':
        onError(new Error(msg.message));
        return;
      case 'resourceError':
        onResourceError(msg.failure);
        return;
      case 'submitResult': {
        const entry = pending.get(msg.id);
        if (!entry) return;
        pending.delete(msg.id);
        if ((msg.outcome.status === 'applied' || msg.outcome.status === 'unchanged') && msg.outcome.revision > latestRevision) {
          latestRevision = msg.outcome.revision;
        }
        entry.resolve(msg.outcome);
        return;
      }
      case 'renderResult': {
        const flag = interrupts.get(msg.id);
        interrupts.delete(msg.id);
        if (!msg.frame && flag && Atomics.load(flag, 0) && submissions) skipped = true;
        void finishDraw(msg.id, msg.frame);
        return;
      }
      case 'renderWaiting':
        endDraw(msg.id);
        return;
      case 'rpcResult': {
        const entry = pending.get(msg.id);
        if (!entry) return;
        pending.delete(msg.id);
        entry.resolve(msg.value);
        return;
      }
      case 'rpcError': {
        interrupts.delete(msg.id);
        const entry = pending.get(msg.id);
        if (!entry) return;
        pending.delete(msg.id);
        entry.reject(new Error(msg.message));
        endDraw(msg.id);
        return;
      }
      case 'cancel':
        loaders.get(msg.id)?.abort();
        loaders.delete(msg.id);
        return;
      case 'load': {
        if (!loadResource) {
          send({ type: 'resource', id: msg.id, bytes: null, error: 'Host loader is not configured' });
          return;
        }
        const controller = new AbortController();
        loaders.set(msg.id, controller);
        // Validate before posting so even a non-cloneable loader result goes
        // through the normal error response rather than stranding the request.
        const load = async () => resourceBytes(await loadResource(msg.url, controller.signal), msg.url);
        void load().then(
          bytes => {
            loaders.delete(msg.id);
            if (!disposed && !controller.signal.aborted) {
              // Structured clone keeps host-cached bytes intact if loadResource caches them.
              send({ type: 'resource', id: msg.id, bytes });
            }
          },
          error => {
            loaders.delete(msg.id);
            if (!disposed && !controller.signal.aborted) {
              send({ type: 'resource', id: msg.id, bytes: null, error: errorMessage(error) });
            }
          },
        );
      }
    }
  }

  function onEndpointError(event: Event) {
    if (disposed) return;
    const message = 'message' in event && typeof event.message === 'string' && event.message
      ? event.message
      : 'Worker endpoint error';
    onError(new Error(message));
  }

  endpoint.addEventListener('message', onMessage);
  endpoint.addEventListener('error', onEndpointError);
  endpoint.addEventListener('messageerror', onEndpointError);
  endpoint.start?.();
  send({ type: 'init', hasHostLoader: !!loadResource });

  // The declaration in the worker stays the same, and so does what it has confirmed.
  async function submitView(view: View): Promise<SubmitOutcome> {
    if (disposed) return { status: 'disposed' };
    submissions++;
    try {
      const message: Submission = structuredClone({ snapshot: { view }, viewOnly: true });
      const group = drawing.size ? holdSubmission(message) : undefined;
      const outcome = await (group?.result ?? rpc<SubmitOutcome>(id => send({ type: 'submit', id, ...message })));
      const accepted = outcome.status === 'applied' || outcome.status === 'unchanged';
      return accepted && group && group.latest !== message ? { status: 'superseded' } : outcome;
    } finally {
      settleSubmission();
    }
  }

  function settleSubmission() {
    if (--submissions === 0 && skipped) {
      skipped = false;
      // Even unchanged and rejected declarations need a retry after a skipped draw.
      queueMicrotask(() => notifyAll(listeners));
    }
  }

  async function submit(next: MapSnapshot): Promise<SubmitOutcome> {
    if (disposed) return { status: 'disposed' };
    const { encoded, reuse, reuseOverlayStates, sent, shared, nextRefs, sharedRefs } =
      encodeSnapshot(next, symbols, confirmed, confirmedRefs, immutable);
    // During a burst of pans, reuse only tokens and immutable references shared by the last
    // acknowledgement and every intervening submission.
    const projected = encoded.crs !== undefined;
    if (projected) mayBeProjected = true;
    confirmed = shared;
    confirmedRefs = sharedRefs;
    submissions++;
    try {
      const { snapshot, detached } = immutable ? detachSources(encoded)
        : detachSources(encoded, fields => withPlain(fields, value => structuredClone(value)));
      // After the last FeatureSet is gone, one more message lets both ends forget it.
      const tracked = immutable || detached.length > 0 || sentSources.size > 0;
      const message: Submission = { snapshot, ...(tracked && { detached }), ...(reuse && { reuse }), ...(reuseOverlayStates && { reuseOverlayStates }) };
      // Capture now, before user code can mutate the snapshot. A shared declaration
      // can still fail validation, in which case every caller receives the rejection.
      const captured = drawing.size ? captureSubmission(message, immutable ? undefined : held.at(-1)?.latest) : message;
      if ('status' in captured) return captured;
      const group = drawing.size ? holdSubmission(captured) : undefined;
      const outcome = await (group?.result ?? rpc<SubmitOutcome>(id => send({ type: 'submit', id, ...captured })));
      if (outcome.status !== 'applied' && outcome.status !== 'unchanged') return outcome;
      if (group && group.latest !== captured) return { status: 'superseded' };
      if (submissions === 1) {
        mayBeProjected = projected;
        confirmed = sent;
        confirmedRefs = nextRefs;
      }
      return outcome;
    } catch (error) {
      if (disposed) return { status: 'disposed' };
      throw error;
    } finally {
      settleSubmission();
    }
  }

  function flushDeferred(deferred: Deferred) {
    if (disposed) return;
    for (const message of deferred) {
      try {
        send(message);
      } catch (error) {
        pending.get(message.id)?.reject(error);
        pending.delete(message.id);
      }
    }
  }

  function presentFrame(frame: DisplayFrame, commit: () => void | undefined): boolean {
    const meta = frames.get(frame);
    if (!meta || disposed || presenting || meta.revision !== latestRevision) return false;
    if (displayed && meta.sequence <= displayed.sequence) return false;
    if (submissions > heldCount) {
      skipped = true;
      return false;
    }
    presenting = true;
    try {
      duringCommit = [];
      try {
        const result: unknown = commit();
        if (result != null && typeof (result as PromiseLike<unknown>).then === 'function') {
          throw new TypeError('The display commit must be synchronous');
        }
        if (disposed) return false;
        send({ type: 'present', sequence: meta.sequence });
        bitmaps.closeBefore(meta.sequence);
        displayed = makePresented(frame, meta.camera);
        rememberPlane(displayed, meta.camera);
        canYield = true;
      } finally {
        const deferred = duringCommit;
        duringCommit = undefined;
        flushDeferred(deferred);
        endDraw();
      }
      notifyAll(observers, displayed);
      return true;
    } finally {
      presenting = false;
    }
  }

  return {
    presented: Object.freeze<WorkerPresentedMapStore>({
      getSnapshot: () => displayed,
      subscribe(listener) {
        const notify = (map: WorkerPresentedMap | undefined) => listener(map);
        if (!disposed) observers.add(notify);
        try {
          notify(displayed);
        } catch (error) {
          observers.delete(notify);
          throw error;
        }
        return () => { observers.delete(notify); };
      },
    }),
    submit,
    submitView,
    subscribe(invalidate) {
      const fn = (revision?: number) => invalidate(revision);
      if (!disposed) listeners.add(fn);
      return () => { listeners.delete(fn); };
    },
    render(nowMs, hints) {
      if (disposed) return Promise.resolve(undefined);
      // Draw the latest submission, even if that makes an earlier frame stale.
      releaseHeld();
      return rpc<MapFrame | undefined>(id => {
        const refresh = canYield && !submissions && displayed?.revision === latestRevision;
        if (refresh && interruptible) {
          const interrupt = new Int32Array(new SharedArrayBuffer(4));
          send({ type: 'render', id, nowMs, hints, interrupt });
          interrupts.set(id, interrupt);
        } else send({ type: 'render', id, nowMs, hints });
        // If an unchanged or rejected submit prevents presentation, protect
        // the retry so a stream of such submits cannot starve the display.
        canYield = false;
        if (!refresh) drawing.add(id);
      });
    },
    presentFrame,
    present(frame, draw) {
      return presentFrame(frame, () => { draw(frame.image); });
    },
    retryFailed() {
      if (disposed) return Promise.resolve(false);
      return rpc<boolean>(id => send({ type: 'retryFailed', id }));
    },
    dispose() {
      if (disposed) return;
      disposed = true;
      bitmaps.closeBefore(Infinity);
      try { send({ type: 'dispose' }); } catch { /* endpoint already closed */ }
      endpoint.removeEventListener('message', onMessage);
      endpoint.removeEventListener('error', onEndpointError);
      endpoint.removeEventListener('messageerror', onEndpointError);
      listeners.clear();
      rejectAll(new Error('Worker session is disposed'));
      interrupts.clear();
      held.length = 0;
      heldCount = 0;
      confirmed.clear();
      confirmedRefs = undefined;
      symbols.clear();
      seqToToken.clear();
      try {
        if (displayed) {
          displayed = undefined;
          notifyAll(observers, undefined);
        }
      } finally {
        observers.clear();
      }
    },
  };
}

/** A frame that stays for so long gets its hits before anyone asks. Otherwise the first edit or query waits for them. */
const REST_MS = 200;

/**
 * Bind a worker-side {@link MapSession} (or factory) to `endpoint` so a host
 * {@link createWorkerSession} can drive it over `postMessage`.
 * Returns a `dispose()` function to detach listeners and dispose the session manually.
 */
export function serveWorkerSession(
  endpoint: WorkerEndpoint,
  sessionOrFactory: MapSession | WorkerSessionFactory,
  options: WorkerServerOptions = {},
): () => void {
  const transfer = options.transfer !== false;
  const pendingFrames = new Map<number, MapFrame>();
  const tokenToSeq = new Map<symbol, number>();
  const resourceRequests = new Map<number, (msg: Extract<HostMessage, { type: 'resource' }>) => void>();
  let nextLoadId = 0;
  let disposed = false;
  let session: MapSession | undefined;
  let unsubscribe: (() => void) | undefined;
  let lastAccepted: MapSnapshot | undefined;
  const receivedSources: KnownSources = new Map();
  const batches = new Map<number, unknown[]>();
  let rest: ReturnType<typeof setTimeout> | undefined;

  /** A query builds the hits that drawing left out. */
  function prepareHits() {
    const shown = session?.presented.getSnapshot();
    if (!shown || shown.isLoading) return;
    // Sessions without `queryable` throw. Other errors come again with the query or draw that needs the hits.
    try { shown.queryRenderedFeatures([0, 0], { layers: [] }); } catch { /* see above */ }
  }

  function send(payload: WorkerMessage, transfers?: Transferable[]) {
    if (disposed) return;
    if (transfers?.length) endpoint.postMessage(wrap(payload), transfers);
    else endpoint.postMessage(wrap(payload));
  }

  const hostLoader: ResourceLoader = (url, signal) => new Promise((resolve, reject) => {
    if (disposed) return reject(new Error('Worker session is disposed'));
    const id = ++nextLoadId;
    const cancel = () => {
      if (resourceRequests.delete(id)) send({ type: 'cancel', id });
      reject(signal?.reason ?? new Error('Aborted'));
    };
    if (signal?.aborted) return cancel();
    signal?.addEventListener('abort', cancel, { once: true });
    resourceRequests.set(id, response => {
      resourceRequests.delete(id);
      signal?.removeEventListener('abort', cancel);
      if (response.error !== undefined) reject(new Error(response.error));
      else resolve(response.bytes);
    });
    send({ type: 'load', id, url });
  });

  function ensureSession(hasHostLoader: boolean): MapSession {
    if (session) return session;
    session = typeof sessionOrFactory === 'function'
      ? sessionOrFactory({
          loadResource: hasHostLoader ? hostLoader : undefined,
          onError: error => send({ type: 'error', message: errorMessage(error) }),
          onResourceError: failure => send({ type: 'resourceError', failure }),
        })
      : sessionOrFactory;
    unsubscribe = session.subscribe(revision => send({ type: 'invalidate', revision }));
    return session;
  }

  function dispose() {
    if (disposed) return;
    disposed = true;
    clearTimeout(rest);
    endpoint.removeEventListener('message', onMessage);
    unsubscribe?.();
    unsubscribe = undefined;
    for (const finish of resourceRequests.values()) {
      finish({ type: 'resource', id: 0, bytes: null, error: 'Worker session is disposed' });
    }
    resourceRequests.clear();
    pendingFrames.clear();
    tokenToSeq.clear();
    session?.dispose();
    session = undefined;
    lastAccepted = undefined;
    receivedSources.clear();
    batches.clear();
  }

  function onMessage(event: MessageEvent) {
    if (disposed) return;
    const msg = unwrap<HostMessage>(event.data);
    if (!msg) return;
    switch (msg.type) {
      case 'rows': {
        let rows = batches.get(msg.index);
        if (!rows) batches.set(msg.index, rows = []);
        for (const row of msg.rows) rows.push(row);
        return;
      }
      case 'discardRows':
        batches.clear();
        return;
      case 'init':
        ensureSession(msg.hasHostLoader);
        return;
      case 'resource':
        resourceRequests.get(msg.id)?.(msg);
        return;
      case 'dispose':
        dispose();
        return;
      case 'present': {
        const s = session;
        if (!s) return;
        const frame = pendingFrames.get(msg.sequence);
        for (const seq of pendingFrames.keys()) {
          if (seq <= msg.sequence) pendingFrames.delete(seq);
        }
        if (frame) s.presentFrame(frame, () => {});
        clearTimeout(rest);
        rest = setTimeout(prepareHits, REST_MS);
        return;
      }
      case 'submit': {
        const s = ensureSession(false);
        if (msg.viewOnly) {
          void s.submitView(msg.snapshot.view).then(
            outcome => send({ type: 'submitResult', id: msg.id, outcome }),
            error => send({ type: 'rpcError', id: msg.id, message: errorMessage(error) }),
          );
          return;
        }
        let snapshot = msg.snapshot as MapSnapshot;
        if (msg.sources) attachSources(receivedSources, snapshot, msg.sources, msg.reuse, batches);
        batches.clear();
        if (msg.reuse?.length && lastAccepted) {
          const merged: Record<string, unknown> = { ...snapshot };
          for (const field of msg.reuse) {
            if (lastAccepted[field] !== undefined) merged[field] = lastAccepted[field];
          }
          snapshot = merged as unknown as MapSnapshot;
        }
        const scopes = msg.reuseOverlayStates;
        if (scopes && snapshot.overlays) {
          // Match the accepted declaration, including a broken overlay whose rendered
          // state may temporarily come from an older, valid declaration.
          const previous = new Map(lastAccepted?.overlays?.map(o => [o.scope, o.featureState]));
          snapshot = { ...snapshot, overlays: snapshot.overlays.map(o =>
            scopes.has(o.scope) ? { ...o, featureState: previous.get(o.scope) } : o) };
        }
        void s.submit(snapshot).then(
          outcome => {
            if (outcome.status === 'applied' || outcome.status === 'unchanged') {
              lastAccepted = snapshot;
            }
            send({ type: 'submitResult', id: msg.id, outcome });
          },
          error => send({ type: 'rpcError', id: msg.id, message: errorMessage(error) }),
        );
        return;
      }
      case 'render': {
        const s = ensureSession(false);
        // Timers run once the worker has nothing left to compute for this draw.
        const waiting = setTimeout(() => send({ type: 'renderWaiting', id: msg.id }), 0);
        const hints: WorkerHints | undefined = msg.interrupt ? { ...msg.hints, [interruptFlag]: msg.interrupt } : msg.hints;
        void s.render(msg.nowMs, hints).finally(() => clearTimeout(waiting)).then(
          frame => {
            if (disposed) return;
            if (!frame) {
              send({ type: 'renderResult', id: msg.id });
              return;
            }
            // Drop stale unpresented frames from earlier revisions.
            for (const [seq, prev] of pendingFrames) {
              if (prev.revision < frame.revision) pendingFrames.delete(seq);
            }
            pendingFrames.set(frame.sequence, frame);
            const { bitmap, fallback } = frame;
            const transfers: Transferable[] = [];
            let data: WireFrame['data'];
            if (bitmap) {
              if (transfer) transfers.push(bitmap);
            } else {
              const rawData = frame.image.data;
              const owned = rawData.byteOffset === 0 && rawData.byteLength === rawData.buffer.byteLength;
              data = transfer && !owned ? rawData.slice() : rawData;
              if (transfer) transfers.push(data.buffer);
            }
            const hint = bitmap ? undefined : getFrameUpdate(frame.image);
            let update: WireUpdate | undefined;
            if (hint) {
              tokenToSeq.set(hint.token, frame.sequence);
              if (tokenToSeq.size > 16) {
                for (const [tok, seq] of tokenToSeq) {
                  if (seq < frame.sequence - 16) tokenToSeq.delete(tok);
                }
              }
              const rects = hint.rects.slice();
              update = {
                dx: hint.dx,
                dy: hint.dy,
                count: hint.previous ? rects.length / 4 : -1,
                rects,
                previousSequence: hint.previous ? tokenToSeq.get(hint.previous) : undefined,
              };
              if (transfer) transfers.push(rects.buffer);
            }
            const wire: WireFrame = {
              revision: frame.revision,
              sequence: frame.sequence,
              view: frame.view,
              width: frame.width,
              height: frame.height,
              data,
              bitmap,
              fallback,
              attributions: frame.attributions,
              isLoading: frame.isLoading,
              isFading: frame.needsRedraw, // `image` of a WebGPU frame would read the picture back.
              needsRedraw: frame.needsRedraw,
              update,
              camera: frameCamera(frame),
            };
            send({ type: 'renderResult', id: msg.id, frame: wire }, transfers);
          },
          error => send({ type: 'rpcError', id: msg.id, message: errorMessage(error) }),
        );
        return;
      }
      case 'retryFailed': {
        send({ type: 'rpcResult', id: msg.id, value: session ? session.retryFailed() : false });
        return;
      }
      case 'query':
      case 'nearestVertices':
      case 'querySource':
      case 'clusterExpansionZoom':
      case 'clusterChildren':
      case 'clusterLeaves': {
        const cur = session?.presented.getSnapshot();
        if (!cur || cur.sequence !== msg.sequence) {
          send({ type: 'rpcError', id: msg.id, message: 'Presented frame is no longer active' });
          return;
        }
        try {
          let value: unknown;
          switch (msg.type) {
            case 'query': value = cur.queryRenderedFeatures(msg.geometry, msg.options); break;
            case 'nearestVertices': value = cur.nearestVertices(msg.point, msg.options); break;
            case 'querySource': value = cur.querySourceFeatures(msg.source, msg.options); break;
            case 'clusterExpansionZoom': value = cur.getClusterExpansionZoom(msg.source, msg.clusterId); break;
            case 'clusterChildren': value = cur.getClusterChildren(msg.source, msg.clusterId); break;
            case 'clusterLeaves': value = cur.getClusterLeaves(msg.source, msg.clusterId, msg.options); break;
          }
          send({ type: 'rpcResult', id: msg.id, value });
        } catch (error) {
          send({ type: 'rpcError', id: msg.id, message: errorMessage(error) });
        }
      }
    }
  }

  endpoint.addEventListener('message', onMessage);
  endpoint.start?.();
  // If an already-created session was supplied, subscribe immediately.
  if (typeof sessionOrFactory !== 'function') ensureSession(false);
  return dispose;
}
