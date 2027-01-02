import { FrameBitmaps, readBitmap } from './frame-bitmaps.ts';
import {
  type Attribution, type Backend, type CoreState, type CoreView, type CoreBox, type Crs, type FeatureState, type ImageEncoder,
  type ReadonlyView, type RenderedImage, type RenderResult, type CameraState, type CrsScreenTransform, type ScreenCamera, type StyleSpecification, type View,
  coreBox, coreState, coreView, projectedGrid, interruptedFrame, pixelSize, renderedImage, serializeStylePatch, prepareStyle, validateState,
} from './api.ts';
import { BatchFallback, prepareBatches, type PreparedBatches, type ProjectedBatch, type VertexCandidate, type VertexQueryOptions } from './batches.ts';
import { noCrs, rememberPlane } from './camera.ts';
import { capture, captureStyle, planEdits, sameValue } from './snapshot.ts';
import { captureImages, equalImages, type ImageSet, type MapImage } from './images.ts';
import {
  disabled, FrameQuery, type ClusterFeature, type ClusterLeavesOptions, type FeatureQueryOptions,
  type FeatureQueryResult, type QueryGeometry, type SourceQueryOptions, type SourceQueryResult, type SourceTarget,
} from './query.ts';
import { type FailedOverlay, type MapOverlay, OverlayError, localName, composeState, composeStyle, recoverOverlays, validateBase, validateOverlays } from './overlays.ts';

/** Caller-managed token identifying one version of a source declaration. */
export type RevisionToken = string | number | symbol;

/** One complete declaration. Omitted overrides cease to apply. */
export interface MapSnapshot {
  style: StyleSpecification;
  /** Optional per-source version tokens for `style.sources`. When a source's token matches
   * the previous submission's token for the same source ID, capture reuses the previously
   * captured source without scanning its inline data. Change the token whenever data or
   * options change. Omit it for normal capture. With immutable inputs, also replace
   * changed objects and arrays, including their ancestors. */
  sourceVersions?: Readonly<Record<string, RevisionToken>>;
  /** Named drawing slots mapping slot names to base style layer IDs (or candidate layer IDs
   * tried in order). Overlays can target a slot via `slot` instead of hardcoding basemap layer IDs. */
  slots?: Readonly<Record<string, string | readonly string[]>>;
  /** Independently scoped fragments, in drawing order at each base layer anchor. */
  overlays?: readonly MapOverlay[];
  /** Icons and patterns shared with overlays. A runtime image takes precedence
   * over a same-name sprite. Omitting it restores the sprite. */
  images?: Readonly<Record<string, MapImage>>;
  view: View;
  /** Draw in this CRS, overriding the style projection. Requires a tileMatrixSet.
   * The center is longitude/latitude and the zoom belongs to the grid.
   * submitView keeps this CRS. Omit it in a full submission to restore the style projection. */
  crs?: Crs;
  /** Ordered line and polygon snapshots in this view's CRS, keyed by empty base GeoJSON source ID.
   * WebGPU can draw them directly. Software rendering uses the tiled geographic fallback.
   * @experimental */
  batches?: Readonly<Record<string, ProjectedBatch>>;
  globalState?: Record<string, unknown>;
  featureState?: readonly FeatureState[];
}

/** How a session captures input and displayed frames. */
export interface SnapshotOptions {
  /** Reusing references lets the session skip previously captured branches.
   * It may still read small children of a replaced feature. Only enable this
   * when every input is immutable, including nested arrays and state. */
  immutable?: boolean;
  /** By default any invalid overlay rejects the submission. For a scoped style or state
   * validation error, opt in to retain the last applied overlay or omit a new one.
   * Duplicate scopes, invalid base styles and capture errors still reject the submission. */
  overlayErrorPolicy?: 'reject' | 'retain-last-valid';
  /** Capture a hit index for circle, fill, line and symbol layers on each frame. Off by default. */
  queryable?: boolean;
}

/** Category of a {@link SessionDiagnostic}. */
export type SessionDiagnosticCode = 'invalid' | 'missing-source' | 'unsupported';

/** The part of the declaration that failed validation, awaits a source, or is unsupported in 2D. */
export interface SessionDiagnostic {
  path: string;
  message: string;
  code: SessionDiagnosticCode;
  /** Affected overlay for a recovered error. */
  scope?: string;
  /** How this submission handled the invalid overlay. */
  recovery?: 'retained' | 'omitted';
}

/** A submission settles independently of resource loading and rendering. */
export type SubmitOutcome =
  | { status: 'applied' | 'unchanged'; revision: number; diagnostics: readonly SessionDiagnostic[] }
  | { status: 'rejected'; diagnostics: readonly SessionDiagnostic[] }
  | { status: 'superseded' | 'disposed' };

/** A displayable frame. Inspecting its metadata requires no pixel access.
 * @experimental
 */
export interface DisplayFrame {
  /** Applied declaration that produced this frame. */
  readonly revision: number;
  /** Draw order within the session, including previews of the same revision. */
  readonly sequence: number;
  /** Requested camera with defaults filled in. Dimensions here are in CSS pixels. */
  readonly view: Required<Omit<ReadonlyView, 'pitch'>>;
  /** Physical width in pixels. */
  readonly width: number;
  /** Physical height in pixels. */
  readonly height: number;
  /** Source credits for this frame, in first visible layer order. */
  readonly attributions: readonly Attribution[];
  /** Whether resources were missing at draw time. */
  readonly isLoading: boolean;
  /** Whether animation needs a follow-up frame. */
  readonly needsRedraw: boolean;
  /** What drew this frame. */
  readonly renderer: 'cpu' | 'webgpu';
  /** Why the CPU drew a frame of a session that asked for WebGPU. */
  readonly fallback?: string;
  /** The picture of a WebGPU frame, to draw on a canvas. It closes once a newer frame is presented. */
  readonly bitmap?: ImageBitmap;
  /** Obtain this frame's RGBA image without presenting it. May share mutable pixels across calls. */
  readImage(): Promise<RenderedImage>;
}

/** Software frame with synchronous access to the same image returned by readImage(). */
export interface MapFrame extends DisplayFrame {
  /** The frame's RGBA image. Reading that of a WebGPU frame waits for the GPU and copies the picture. Draw `bitmap` instead. */
  readonly image: RenderedImage;
}

/** Coordinates and identity of the last frame the host displayed. */
export interface PresentedMap extends CrsScreenTransform {
  readonly revision: number;
  readonly sequence: number;
  /** The requested view with defaults filled in. Queries include the renderer's camera constraints. */
  readonly view: Required<Omit<ReadonlyView, 'pitch'>>;
  /** Source credits for this frame, in first visible layer order. Treat `html` as untrusted. */
  readonly attributions: readonly Attribution[];
  /** Whether resources were missing when this frame was drawn. It stays true after a failed download. */
  readonly isLoading: boolean;
  /** What drew this frame. */
  readonly renderer: 'cpu' | 'webgpu';
  /** Why the CPU drew a frame of a session that asked for WebGPU. */
  readonly fallback?: string;
  /** Degrees to CSS pixels from the top left. Offscreen points are valid. Hidden globe points return null. */
  project(lngLat: readonly [lng: number, lat: number]): [x: number, y: number] | null;
  /** CSS pixels to degrees. Returns null where the projection has no inverse. */
  unproject(point: readonly [x: number, y: number]): [lng: number, lat: number] | null;
  /** Original batch vertices near a CSS pixel, ordered by distance. Requires queryable.
   * @experimental */
  nearestVertices(point: readonly [number, number], options?: VertexQueryOptions): VertexCandidate[];
  /** Query circles, fills, lines and placed symbols at a point, in a box, or across the viewport.
   * Symbol hits use the current placement's padded collision boxes, including line label circles.
   * Line hits include dash gaps and use round ends and joins for every line style.
   * Throws if queryable was off, the frame was replaced, or the session was disposed. */
  queryRenderedFeatures(geometry?: QueryGeometry, options?: FeatureQueryOptions): FeatureQueryResult;
  /** Query features from loaded tiles of a vector or GeoJSON source for this displayed frame,
   * independently of layer visibility, paint opacity, or symbol placement.
   * Vector sources require `options.sourceLayer`. Throws if queryable was off, the frame was
   * replaced, or the session was disposed. */
  querySourceFeatures(source: SourceTarget, options?: SourceQueryOptions): SourceQueryResult;
  /** Lowest zoom level at which a cluster in a clustered GeoJSON source splits into multiple children.
   * Throws if queryable was off, the frame expired, the source is not clustered, or clusterId is invalid. */
  getClusterExpansionZoom(source: SourceTarget, clusterId: number): number;
  /** Immediate children (sub-clusters or leaf points) of a cluster in a clustered GeoJSON source.
   * Throws if queryable was off, the frame expired, the source is not clustered, or clusterId is invalid. */
  getClusterChildren(source: SourceTarget, clusterId: number): ClusterFeature[];
  /** Original leaf points belonging to a cluster in a clustered GeoJSON source, with pagination
   * (`limit` defaults to 10; pass `Infinity` for all remaining leaves).
   * Throws if queryable was off, the frame expired, the source is not clustered, or clusterId is invalid. */
  getClusterLeaves(source: SourceTarget, clusterId: number, options?: ClusterLeavesOptions): ClusterFeature[];
}

/** A Svelte readable store, also usable with React's useSyncExternalStore. */
export interface PresentedMapStore {
  /** Stable by reference until a successful presentation. Empty before the first one and after disposal. */
  getSnapshot(): PresentedMap | undefined;
  /** Deliver the current value synchronously, then each display change. */
  subscribe(listener: (map: PresentedMap | undefined) => void): () => void;
}

// Keep the worker's control word out of application-supplied render hints.
export const interruptFlag = Symbol('worker refresh');
export type WorkerHints = RenderHints & { [interruptFlag]?: Int32Array };

export interface RenderHints {
  /** Start view of an active north-up Mercator drag. Backends may snap motion to whole
   * output pixels. Omit the hint on release to draw the exact logical center. A later drag at the
   * same zoom and size can pass the same view to go on from the pixels of this one. */
  panOrigin?: ReadonlyView;
  /** Draw with a pixel ratio of at most this much, to save time while the map moves. The frame's `width`
   * and `height` get smaller, and its `view` keeps the requested ratio. Omit the hint for a sharp draw. */
  maxPixelRatio?: number;
}

/** One application-controlled map. Creating it does not start a draw or fetch tiles.
 * @experimental
 */
export interface DisplaySession {
  /** Observe the displayed frame independently of redraw requests and in-flight updates. */
  readonly presented: PresentedMapStore;
  /** Capture inputs including image bytes now. A different valid submission supersedes any unpublished one.
   * After a rejection the latest valid submission still applies. */
  submit(next: MapSnapshot): Promise<SubmitOutcome>;
  /** Move the camera and keep the rest of the latest valid submission, even if it is still pending.
   * The outcome is the same as submitting that declaration again with this view, but no style,
   * source or state is read, so in-place edits made since then stay unseen until the next `submit`.
   * Rejected before the first valid submission. */
  submitView(view: View): Promise<SubmitOutcome>;
  /** Notify the host with the new revision on publication, or without a revision for
   * resource updates and retries. Nearby glyph arrivals share a notification.
   * Returns an unsubscribe function. */
  subscribe(invalidate: (revision?: number) => void): () => void;
  /** Draw the applied revision. Supply nondecreasing milliseconds for reproducible Wasm fades.
   * During a north-up Mercator drag, pass the same panOrigin on each draw to allow snapping
   * to whole output pixels. Omit it for a final draw at the exact requested center. */
  render(nowMs?: number, hints?: RenderHints): Promise<DisplayFrame | undefined>;
  /**
   * After any asynchronous preparation, commit the display change synchronously.
   * Stale or foreign frames return false without calling commit. A throw leaves the
   * previous camera and hits available. No pixels are requested by the session.
   * @experimental
   */
  presentFrame(frame: DisplayFrame, commit: () => void | undefined): boolean;
  /** Clear failure backoff for failed progressive downloads and request a redraw if any can be
   * retried. Coalesces repeated calls before the next render. Returns false when disposed or when
   * no failed downloads are recorded. */
  retryFailed(): boolean;
  /** Cancel pending work, detach subscribers and release the renderer. Safe to repeat. */
  dispose(): void;
}

/** Software session with synchronous image access for existing drawing callbacks. */
export interface MapSession extends DisplaySession {
  /** Render a software frame. A newer applied revision releases pending renders with
   * `undefined` so the host can start its next draw without waiting for stale downloads.
   * See {@link DisplaySession.render} for time and drag hints. */
  render(nowMs?: number, hints?: RenderHints): Promise<MapFrame | undefined>;
  /** Draw synchronously. Return values, including promises, are ignored.
   * The camera and hits are published as soon as draw returns without throwing. */
  present(frame: MapFrame, draw: (image: RenderedImage) => void): boolean;
}

// One failing subscriber must not hide the change from the others.
export function notifyAll<T extends unknown[]>(subscriptions: Set<(...args: T) => void>, ...args: T): void {
  const errors: unknown[] = [];
  for (const notify of [...subscriptions]) {
    try {
      if (subscriptions.has(notify)) notify(...args);
    } catch (error) {
      errors.push(error);
    }
  }
  if (errors.length) throw errors[0];
}

// A gesture can start from presented.view, which has explicit defaults.
// Normalize before comparing both pending and applied snapshots.
function readView(next: View): { view: View; pitchUnsupported: boolean } {
  const rawPitch = (next as { pitch?: unknown }).pitch;
  if (rawPitch !== undefined && !Number.isFinite(rawPitch)) throw new RangeError('pitch must be finite');
  const { center, zoom, width, height, bearing = 0, pixelRatio = 1, margin = 0 } = next;
  return {
    view: { center, zoom, width, height, bearing, pixelRatio, margin },
    pitchUnsupported: rawPitch !== undefined && rawPitch !== 0,
  };
}

/** Build a snapshot from captured parts, or return `base` if every part is the same. */
function ownSnapshot(base: MapSnapshot | undefined, parts: MapSnapshot): MapSnapshot {
  const { style, slots, overlays, view, crs, batches, globalState, featureState } = parts;
  if (base && style === base.style && slots === base.slots && overlays === base.overlays && view === base.view && crs === base.crs && batches === base.batches
    && globalState === base.globalState && featureState === base.featureState) return base;
  return Object.assign(Object.create(null), {
    style,
    ...(slots !== undefined ? { slots } : {}),
    ...(overlays !== undefined ? { overlays } : {}),
    view,
    ...(crs !== undefined ? { crs } : {}),
    ...(batches && { batches }),
    ...(globalState !== undefined ? { globalState } : {}),
    ...(featureState !== undefined ? { featureState } : {}),
  });
}

type Initialize = (style: StyleSpecification, invalidate: () => void) => Promise<Backend>;

type SourceVersionMap = ReadonlyMap<string, RevisionToken>;

interface SourceVersions {
  base?: SourceVersionMap;
  overlays?: ReadonlyMap<string, SourceVersionMap>;
}

const PITCH_DIAGNOSTIC: SessionDiagnostic = Object.freeze({
  path: 'view.pitch',
  message: 'Non-zero view.pitch is not supported; rendering with pitch 0',
  code: 'unsupported' as const,
});

interface Composition {
  input: MapSnapshot;
  style: StyleSpecification;
  state: CoreState;
  styleDiagnostics: readonly SessionDiagnostic[];
  diagnostics: readonly SessionDiagnostic[];
  pitchUnsupported: boolean;
}

// Adding the first scope or removing the last one changes the encoding
// of reserved base names. An encoded overlay can then match a raw base ID.
function changesEscaping(before: MapSnapshot | undefined, next: MapSnapshot): boolean {
  if (!before || !!before.overlays?.length === !!next.overlays?.length) return false;
  const reserved = (id: string) => id.startsWith('@');
  return [before.style, next.style].some(style =>
    style.layers.some(l => typeof l.id === 'string' && reserved(l.id))
    || Object.keys(style.sources ?? {}).some(reserved)
    || Object.keys(style.state ?? {}).some(reserved));
}

/** Whether a download that `before` started could belong to something else in `after`. Inline
 * GeoJSON downloads nothing, so editing it while tiles load keeps their downloads. */
function changesDownloads(before: StyleSpecification, after: StyleSpecification): boolean {
  if (before.sprite !== after.sprite || before.glyphs !== after.glyphs) return true;
  if (before.sources === after.sources) return false;
  const a = before.sources ?? {}, b = after.sources ?? {};
  const loads = (source: StyleSpecification['sources'][string] | undefined) =>
    !!source && !(source.type === 'geojson' && typeof source.data === 'object');
  return [...new Set([...Object.keys(a), ...Object.keys(b)])]
    .some(id => a[id] !== b[id] && (loads(a[id]) || loads(b[id])));
}

function compose(input: MapSnapshot, pitchUnsupported: boolean, previous?: Composition): Composition {
  if (input.overlays !== undefined && !Array.isArray(input.overlays)) {
    throw new OverlayError('overlays', 'Expected an array of overlays');
  }
  const before = previous?.input;
  const overlays = input.overlays ?? [];
  const old = before?.overlays ?? [];
  const sameScopes = overlays.length === old.length && overlays.every((o, i) => o?.scope === old[i].scope);
  const sameStyle = before?.style === input.style && before?.slots === input.slots && sameScopes
    && overlays.every((o, i) => o.style === old[i].style
      && o.beforeId === old[i].beforeId
      && o.slot === old[i].slot
      && o.baseSources === old[i].baseSources);
  const sameGlobalState = !!before && before.globalState === input.globalState
    && sameScopes && overlays.every((o, i) => o.globalState === old[i].globalState);
  const sameFeatureState = !!before && before.featureState === input.featureState
    && sameScopes && overlays.every((o, i) => o.featureState === old[i].featureState);
  const { style, diagnostics: styleDiagnostics } = previous && sameStyle
    ? { style: previous.style, diagnostics: previous.styleDiagnostics }
    : composeStyle(input, previous?.style);
  const diagnostics = previous && sameStyle && previous.pitchUnsupported === pitchUnsupported
    ? previous.diagnostics
    : pitchUnsupported ? Object.freeze([PITCH_DIAGNOSTIC, ...styleDiagnostics]) : styleDiagnostics;
  let state: CoreState;
  if (previous && sameGlobalState && sameFeatureState) {
    state = previous.state;
  } else if (previous && (sameGlobalState || sameFeatureState)) {
    // Both partial-update cases preserve scope order. Reuse only private, captured entries.
    const prior = !sameFeatureState && overlays.length && Array.isArray(previous.state.featureState)
      ? { input: previous.input, entries: previous.state.featureState } : undefined;
    const partial = composeState(input, { global: !sameGlobalState, feature: !sameFeatureState }, prior);
    state = {
      globalState: sameGlobalState ? previous.state.globalState
        : coreState({ globalState: partial.globalState }, 'captured').globalState,
      featureState: sameFeatureState ? previous.state.featureState
        : coreState({ featureState: partial.featureState }, 'captured').featureState,
    };
  } else {
    state = coreState(composeState(input), 'captured');
  }
  return { input, style, state, styleDiagnostics, diagnostics, pitchUnsupported };
}

interface Pending {
  input: MapSnapshot;
  pitchUnsupported: boolean;
  composed?: Composition;
  images?: ImageSet;
  versions: SourceVersions;
  view: CoreView;
  box?: CoreBox;
  promise: Promise<SubmitOutcome>;
  resolve: (outcome: SubmitOutcome) => void;
  /** The previous submission, still unvalidated. It takes over if this one is rejected. */
  fallback?: Pending;
}

function prepare(request: Pending, backend: Backend, previous?: Applied) {
  const { versions, pitchUnsupported } = request;
  if (request.composed) return { composed: request.composed, versions, outcome: request.composed.diagnostics };
  const { input, failures, diagnostics, indices } = recoverOverlays(backend, request.input, previous?.input, previous?.failed);
  const composed = compose(input, pitchUnsupported, previous);
  if (!failures.size) return { composed, versions, outcome: composed.diagnostics };

  // An invalid overlay's tokens describe its own sources, never the retained ones. `submit` reads
  // them together with `failed`. Recovery diagnostics belong to this outcome only, even if the
  // effective declaration is unchanged.
  const remapped = composed.diagnostics.map(d => {
    const path = d.path.replace(/^overlays\[(\d+)\]/, (_, i) => `overlays[${indices[i]}]`);
    return path === d.path ? d : Object.freeze({ ...d, path });
  });
  return { composed, versions, failed: failures, outcome: Object.freeze([...remapped, ...diagnostics]) };
}

function projectedBox(grid: ReturnType<typeof projectedGrid>, view: View): CoreBox {
  const box = coreBox(grid.projjson, grid.cameraBox(view));
  const [west, south, east, north] = box.bbox;
  if (!(west < east && south < north)) throw new RangeError('Empty projected view');
  return box;
}

interface Applied extends Composition {
  batches?: PreparedBatches;
  /** The latest accepted submission. Differs from `input` while an invalid overlay is replaced or omitted. */
  declared: MapSnapshot;
  images?: ImageSet;
  /** Tokens of the latest submission. For a scope in `failed`, they describe the failed overlay. */
  versions: SourceVersions;
  failed?: ReadonlyMap<string, FailedOverlay>;
  backend: Backend;
  revision: number;
  view: CoreView;
  grid?: ReturnType<typeof projectedGrid>;
  box?: CoreBox;
  controller?: AbortController;
  draws?: Set<(frame: MapFrame | undefined) => void>;
  /** Replaces a crashed backend. Set once per revision, so that a view which always crashes cannot loop. */
  restart?: Promise<void>;
  /** Why this revision cannot be drawn. The same for each later draw. */
  failure?: Error;
  loading: boolean;
}

export function rejected(path: string, error: unknown): SubmitOutcome {
  if (error instanceof OverlayError) path = error.path;
  return {
    status: 'rejected',
    diagnostics: [{ path, message: error instanceof Error ? error.message : String(error), code: 'invalid' }],
  };
}

function readSourceVersions(raw: unknown, sources: unknown): SourceVersionMap | undefined {
  if (raw === undefined) return undefined;
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    throw new TypeError('sourceVersions must be an object');
  }
  const hasSources = !!sources && typeof sources === 'object' && !Array.isArray(sources);
  let result: Map<string, RevisionToken> | undefined;
  for (const key in raw as Record<string, unknown>) {
    if (!Object.hasOwn(raw, key)) continue;
    const token = (raw as Record<string, unknown>)[key];
    if (token === undefined) continue;
    if (typeof token !== 'string' && typeof token !== 'symbol' && !(typeof token === 'number' && Number.isFinite(token))) {
      throw new TypeError(`sourceVersions["${key}"] must be a string, finite number or symbol`);
    }
    if (hasSources && Object.hasOwn(sources, key)) (result ??= new Map()).set(key, token);
  }
  return result;
}

function sourceReuser(
  versions: SourceVersionMap | undefined,
  previous: SourceVersionMap | undefined,
  sources: StyleSpecification['sources'] | undefined,
): ((id: string) => unknown) | undefined {
  if (!versions?.size || !previous || !sources) return undefined;
  return id => {
    const token = versions.get(id);
    return token !== undefined && Object.is(previous.get(id), token) && Object.hasOwn(sources, id)
      ? sources[id] : undefined;
  };
}

function softwareFrame(backend: ImageEncoder, input: CoreView, drawn: CoreView, result: RenderResult, revision: number, sequence: number): MapFrame {
  const { lng, lat, width, height, zoom, bearing, pixelRatio, margin } = input;
  const center = Object.freeze([lng, lat] as const);
  const view = Object.freeze({ center, width, height, zoom, bearing, pixelRatio, margin });
  let image: RenderedImage | undefined;
  const { bitmap, fallback } = result;
  const pixels = () => image ??= renderedImage(backend, drawn, bitmap ? { ...result, bytes: new Uint8Array(readBitmap(bitmap).buffer) } : result);
  return Object.freeze({
    revision, sequence, view, ...pixelSize(drawn), attributions: result.attributions,
    isLoading: result.isLoading, needsRedraw: result.isFading,
    renderer: bitmap ? 'webgpu' : 'cpu', ...(fallback !== undefined && { fallback }), ...(bitmap && { bitmap }),
    get image() { return pixels(); },
    async readImage() { return pixels(); },
  });
}

/** What WebGPU would draw differently from the CPU, or with other coordinates than `project`. */
function cpuOnly(style: StyleSpecification): string | undefined {
  const { projection, terrain } = style;
  if (projection && projection.type !== 'mercator') return 'WebGPU draws flat maps only';
  if (terrain) return 'WebGPU draws maps without terrain only';
}

const cameras = new WeakMap<DisplayFrame, CameraState>();

/** Lets the worker proxy answer `project` on the host without a round trip. */
export function frameCamera(frame: DisplayFrame): CameraState | undefined {
  return cameras.get(frame);
}

function presentation(frame: DisplayFrame, camera: ScreenCamera, query?: FrameQuery): PresentedMap {
  const { revision, sequence, view, attributions, isLoading, renderer, fallback } = frame;
  return Object.freeze<PresentedMap>({
    revision, sequence, view, attributions, isLoading, renderer, ...(fallback !== undefined && { fallback }),
    crsToScreen: camera.crsToScreen ?? noCrs,
    screenToCrs: camera.screenToCrs ?? noCrs,
    project: ([lng, lat]) => camera.project(lng, lat),
    unproject: ([x, y]) => camera.unproject(x, y),
    nearestVertices: query?.nearest ?? disabled,
    queryRenderedFeatures: query?.query ?? disabled,
    querySourceFeatures: query?.querySource ?? disabled,
    getClusterExpansionZoom: query?.clusterExpansionZoom ?? disabled,
    getClusterChildren: query?.clusterChildren ?? disabled,
    getClusterLeaves: query?.clusterLeaves ?? disabled,
  });
}

/** What crashed. Draws after the crash fail with an error that only refers to it. */
function crashCause(error: unknown): unknown {
  return error instanceof Error && error.cause ? error.cause : error;
}

/** `onRestart` receives a crash that the session hides by drawing again on a new backend. */
export function createSession(
  initialize: Initialize, options: SnapshotOptions, reuseBase = false, onRestart?: (error: unknown) => void,
): MapSession {
  const policy = options.overlayErrorPolicy ?? 'reject';
  if (policy !== 'reject' && policy !== 'retain-last-valid') throw new TypeError('Invalid overlayErrorPolicy');
  let immutable = options.immutable ? new WeakMap<object, unknown>() : undefined;
  let current: Applied | undefined;
  let pending: Pending | undefined;
  let disposed = false;
  let scheduled = false;
  let sequence = 0;
  let displayed: PresentedMap | undefined;
  let presenting = false;
  let lastTime = -Infinity;
  const frames = new WeakMap<DisplayFrame, { camera: ScreenCamera; query?: FrameQuery }>();
  const bitmaps = new FrameBitmaps();
  const pendingQueries = new Map<number, WeakRef<FrameQuery>>();
  let shownQuery: FrameQuery | undefined;

  function retireBefore(sequence: number) {
    for (const [id, ref] of pendingQueries) {
      if (id < sequence) {
        ref.deref()?.dispose();
        pendingQueries.delete(id);
      }
    }
  }
  // Draws of older revisions on the current backend. Cancel them only after a
  // newer draw has joined their downloads.
  let superseded: AbortController[] = [];
  const listeners = new Set<(revision?: number) => void>();
  const observers = new Set<() => void>();

  function settle(last: Pending | undefined, status: 'superseded' | 'disposed') {
    for (let entry = last; entry; entry = entry.fallback) entry.resolve({ status });
  }

  function cancel(status: 'superseded' | 'disposed') {
    const last = pending;
    pending = undefined;
    settle(last, status);
  }

  function submit(next: MapSnapshot): Promise<SubmitOutcome> {
    if (disposed) return Promise.resolve({ status: 'disposed' });
    let path = 'snapshot';
    try {
      const { style, globalState, featureState } = next;
      path = 'view';
      const { view, pitchUnsupported } = readView(next.view);
      path = 'snapshot';
      const rawOverlays = Array.isArray(next.overlays) && !next.overlays.length ? undefined : next.overlays;
      const rawSlots = next.slots && typeof next.slots === 'object' && !Array.isArray(next.slots)
        && !Object.values(next.slots).some(v => v !== undefined) ? undefined : next.slots;
      // Until the first submission is applied, share with the one still waiting for Wasm.
      const base = current ?? pending;
      path = 'sourceVersions';
      const baseVersions = readSourceVersions(next.sourceVersions, style?.sources);
      // Compare content against the applied snapshot for structural sharing, but
      // only the latest submission can vouch for a token, even if it omitted the source.
      const previous = pending ?? current;
      const reuseBaseSource = sourceReuser(baseVersions, previous?.versions.base, previous?.input.style.sources);
      let overlayVersions: Map<string, SourceVersionMap> | undefined;
      let capturedOverlays: readonly MapOverlay[] | undefined;
      let hasVersionedOverlay = false;
      if (Array.isArray(rawOverlays)) {
        for (let i = 0; i < rawOverlays.length; i++) {
          const ov = rawOverlays[i];
          if (ov && typeof ov === 'object' && ov.sourceVersions !== undefined) {
            hasVersionedOverlay = true;
            break;
          }
        }
      }
      path = 'snapshot';
      const capturedStyle = baseVersions
        ? captureStyle(style, base?.input.style, reuseBaseSource, immutable) as StyleSpecification
        : capture(style, base?.input.style, immutable) as StyleSpecification;
      const capturedSlots = capture(rawSlots, base?.input.slots, immutable) as MapSnapshot['slots'];
      const failed = current?.failed;
      if ((hasVersionedOverlay || failed?.size) && Array.isArray(rawOverlays)) {
        const prevList = base?.input.overlays;
        const prevByScope = prevList ? new Map(prevList.map(o => [o.scope, o])) : undefined;
        const priorOverlays = previous?.input.overlays;
        const tokenByScope = priorOverlays === prevList ? prevByScope
          : priorOverlays && new Map(priorOverlays.map(o => [o.scope, o]));
        // A pending submission holds its overlays as declared. An applied one holds what it retained.
        const tokenSources = (scope: string) =>
          ((pending ? undefined : failed?.get(scope)?.overlay) ?? tokenByScope?.get(scope))?.style?.sources;
        const sameLen = !!prevList && prevList.length === rawOverlays.length;
        let copy: MapOverlay[] | undefined = sameLen ? undefined : new Array(rawOverlays.length);
        for (let i = 0; i < rawOverlays.length; i++) {
          const rawOv = rawOverlays[i];
          const scope = rawOv && typeof rawOv === 'object' && typeof rawOv.scope === 'string' ? rawOv.scope : undefined;
          const prevOv = scope !== undefined ? prevByScope?.get(scope) : prevList?.[i];
          let captureOverlay: (old?: MapOverlay) => MapOverlay;
          if (rawOv && typeof rawOv === 'object' && !Array.isArray(rawOv) && rawOv.sourceVersions !== undefined) {
            let ovVers: SourceVersionMap | undefined;
            try {
              ovVers = readSourceVersions(rawOv.sourceVersions, rawOv.style?.sources);
            } catch (error) {
              throw new OverlayError(`overlays[${i}].sourceVersions`, (error as Error).message);
            }
            if (scope !== undefined && ovVers) (overlayVersions ??= new Map()).set(scope, ovVers);
            const reuseSource = scope === undefined ? undefined : sourceReuser(
              ovVers, previous?.versions.overlays?.get(scope), tokenSources(scope),
            );
            const { sourceVersions: _sv, style: ovStyle, ...rest } = rawOv;
            captureOverlay = old => {
              const ownedStyle = captureStyle(ovStyle, old?.style, reuseSource, immutable) as MapOverlay['style'];
              const ownedRest = capture(rest, old, immutable) as Record<string, unknown>;
              return old && Object.hasOwn(old, 'style') && ownedStyle === old.style
                && Object.keys(ownedRest).every(k => ownedRest[k] === (old as unknown as Record<string, unknown>)[k])
                && Object.keys(old).length === Object.keys(ownedRest).length + 1
                ? old : Object.assign(Object.create(null), ownedRest, { style: ownedStyle }) as MapOverlay;
            };
          } else {
            captureOverlay = old => capture(rawOv, old, immutable) as MapOverlay;
          }
          // The same invalid overlay often comes back, for example while the camera moves. Recognize it
          // to keep its verdict. Anything else is compared with the applied overlay as usual.
          const broken = scope === undefined ? undefined : failed?.get(scope)?.overlay;
          const again = broken && captureOverlay(broken);
          const ovItem = again && again === broken ? again : captureOverlay(prevOv);
          if (sameLen) {
            if (!copy && ovItem !== prevList![i]) copy = prevList!.slice();
            if (copy) copy[i] = ovItem;
          } else {
            copy![i] = ovItem;
          }
        }
        capturedOverlays = copy ?? prevList;
      } else {
        // Capture as a snapshot field so that reordered overlays are matched by scope.
        capturedOverlays = (capture({ overlays: rawOverlays }, base?.input, immutable) as Partial<MapSnapshot>).overlays;
      }
      path = 'crs';
      const crs = capture(next.crs, base?.input.crs, immutable) as Crs | undefined;
      if (crs !== undefined && !crs?.tileMatrixSet) throw new TypeError('crs.tileMatrixSet is required for cameras');
      path = 'view';
      const capturedView = capture(view, base?.input.view, immutable) as View;
      path = 'state';
      const capturedGlobalState = capture(globalState, base?.input.globalState, immutable) as Record<string, unknown> | undefined;
      const capturedFeatureState = capture(featureState, base?.input.featureState, immutable) as readonly FeatureState[] | undefined;
      path = 'batches';
      const batches = capture(next.batches, base?.input.batches, immutable) as MapSnapshot['batches'];
      if (batches !== undefined && (!batches || typeof batches !== 'object' || Array.isArray(batches) || !crs)) {
        throw new TypeError('Expected batches by source ID and an explicit CRS');
      }
      const input = ownSnapshot(base?.input, {
        batches,
        style: capturedStyle, slots: capturedSlots, overlays: capturedOverlays, view: capturedView, crs,
        globalState: capturedGlobalState, featureState: capturedFeatureState,
      });
      const versions: SourceVersions = { base: baseVersions, overlays: overlayVersions };
      path = 'images';
      const images = captureImages(next.images, base?.images, immutable);
      return accept(input, images, versions, pitchUnsupported);
    } catch (error) {
      return Promise.resolve(rejected(path, error));
    }
  }

  function submitView(next: View): Promise<SubmitOutcome> {
    if (disposed) return Promise.resolve({ status: 'disposed' });
    const latest = pending ?? current;
    if (!latest) return Promise.resolve(rejected('snapshot', new Error('Submit a style before moving the view')));
    try {
      const { view, pitchUnsupported } = readView(next);
      const declared = 'declared' in latest ? latest.declared : latest.input;
      const owned = capture(view, (current ?? latest).input.view, immutable) as View;
      const input = ownSnapshot(current?.input, { ...declared, view: owned });
      return accept(input, latest.images, latest.versions, pitchUnsupported);
    } catch (error) {
      return Promise.resolve(rejected('view', error));
    }
  }

  /** Queue a captured submission, or settle it now if nothing would change. */
  function accept(
    input: MapSnapshot, images: ImageSet | undefined, versions: SourceVersions, pitchUnsupported: boolean,
  ): Promise<SubmitOutcome> {
    let path = 'snapshot';
    try {
      const queued = pending?.input;
      const sameStyle = !!queued && sameValue(input.style, queued.style)
        && sameValue(input.batches, queued.batches) && sameValue(input.slots, queued.slots) && sameValue(input.overlays, queued.overlays);
      const sameImages = equalImages(images, pending?.images);
      if (pending && sameImages && sameStyle && pending.pitchUnsupported === pitchUnsupported
        && sameValue(input.view, queued.view) && sameValue(input.crs, queued.crs)
        && sameValue(input.globalState, queued.globalState)
        && sameValue(input.featureState, queued.featureState)) {
        pending.versions = versions;
        return pending.promise;
      }
      if (current && input === current.input && images === current.images && pitchUnsupported === current.pitchUnsupported) {
        // Returning to A while B is pending must also cancel B.
        cancel('superseded');
        current.declared = input;
        current.versions = versions;
        current.failed = undefined;
        return Promise.resolve({ status: 'unchanged', revision: current.revision, diagnostics: current.diagnostics });
      }
      path = 'view';
      const camera = coreView(input.view, false);
      path = 'style';
      if (!Array.isArray(input.style?.layers)) throw new TypeError('Style must contain a layers array');
      path = 'state';
      // Recovery needs the backend validator. Keep the original capture for pending
      // equality and tokens until we know which scopes will actually be published.
      const defer = policy === 'retain-last-valid' && Array.isArray(input.overlays) && input.overlays.length
        && (input.overlays !== current?.input.overlays
          || (input.style.sources !== current?.input.style.sources && input.overlays.some(o => o.baseSources?.length)));
      if (defer) validateState(input);
      const composed = defer ? undefined : compose(input, pitchUnsupported, current);
      let resolve!: Pending['resolve'];
      const promise = new Promise<SubmitOutcome>(settle => { resolve = settle; });
      // Validate a pan on the current grid now, so a burst only holds one valid
      // view. A new grid needs the backend in publish and can still reject its center.
      path = 'view';
      const box = current?.grid && !current.backend.crashed && input.crs === current.input.crs
        ? projectedBox(current.grid, input.view) : undefined;
      let fallback = pending;
      if (fallback && sameImages && sameStyle && (!input.crs || box)) {
        fallback.resolve({ status: 'superseded' });
        fallback = fallback.fallback;
      }
      pending = { input, pitchUnsupported, composed, images, versions, view: camera, box, promise, resolve, fallback };
      schedule();
      return promise;
    } catch (error) {
      return Promise.resolve(rejected(path, error));
    }
  }

  // Share one in-flight initializer even when inputs change every UI turn.
  function schedule() {
    if (scheduled) return;
    scheduled = true;
    queueMicrotask(() => void publish());
  }

  async function start(style: StyleSpecification): Promise<Backend> {
    let backend: Backend | undefined;
    backend = await initialize(style, () => {
      if (backend && current?.backend === backend) notifyAll(listeners);
    });
    return backend;
  }

  /** Move a revision from its crashed backend to a new one, which starts without tiles or fades.
   * Anything that retains data of a backend between draws must key it by that backend. */
  async function restart(active: Applied, error: unknown) {
    let backend: Backend | undefined;
    try {
      backend = await start(active.batches?.style ?? active.style);
      if (active !== current) return backend.dispose();
      const grid = active.input.crs && projectedGrid(backend, active.input.crs);
      backend.prepare?.();
      if (active.images) backend.setImages(active.images);
      active.grid = grid;
    } catch {
      // The draw reports the crash itself.
      return backend?.dispose();
    }
    const old = active.backend;
    active.backend = backend;
    active.loading = false;
    old.dispose();
    onRestart?.(crashCause(error));
  }

  async function publish() {
    const previous = current;
    let request = pending;
    let staged: Backend | undefined;
    let path = 'style';
    try {
      if (!request) return;
      // Recovery on the first submission needs a backend to validate overlays.
      // Initialize it from the base alone and recheck the candidate after the await.
      const initial = request;
      const initialVersions = request.versions;
      const crashed = previous?.backend.crashed;
      let ready = previous && !crashed ? prepare(request, previous.backend, previous) : undefined;
      const style = ready?.composed.style ?? request.composed?.style ?? request.input.style;
      const base = previous?.batches?.style ?? previous?.style;
      let editBase = base;
      let editInput = previous?.input;
      // A native draw can be blocked on arbitrary user I/O. A progressive
      // download can also outlive its source, even if the new URL is identical.
      // Keep the old backend until validation of the candidate succeeds.
      // Capture shares an unchanged style. A view or state change needs no edit,
      // so a later draw can share downloads with one still waiting on I/O.
      const sameImages = request.images === previous?.images;
      const sameBatches = request.input.batches === previous?.input.batches && (!request.input.batches || request.input.crs === previous?.input.crs);
      const reusable = sameBatches && style === previous?.style && sameImages && previous?.backend.concurrentDraws;
      // A style write and an image patch can each fail. Stage a combined
      // change, and replay overrides when replacing the underlying sprite.
      const stageImages = (!sameBatches || style !== previous?.style) && (!sameImages || (request.images && base?.sprite !== style.sprite));
      // A new core also retires GPU bindings when a batch is detached.
      const detach = previous?.batches?.gpu && [...previous.batches.sources.keys()].some(id =>
        !Object.hasOwn(initial.input.batches ?? {}, id)
        || !!previous.input.overlays?.length !== !!initial.input.overlays?.length);
      if (!previous || crashed || detach || stageImages || (previous.draws?.size && !reusable)
        || (previous.loading && changesDownloads(previous.style, style))) {
        // A staged backend can reuse the plain base across requests. Apply
        // scoped overlays as private edits, including after an async supersession.
        if ((!previous && !request.composed) || (reuseBase && (previous?.input.overlays?.length || request.input.overlays?.length))) {
          editBase = request.input.style;
          editInput = { ...request.input, overlays: undefined };
        }
        staged = await start(editBase ?? style);
        if (!pending) {
          staged.dispose();
          return;
        }
        request = pending;
      }
      const backend = staged ?? previous!.backend;
      if (!ready || request !== initial || request.versions !== initialVersions) {
        ready = prepare(request, backend, previous);
      }
      const { view, images } = request;
      const { composed, outcome, versions, failed } = ready;
      const { input, style: declared, state, styleDiagnostics, diagnostics, pitchUnsupported } = composed;
      if (!request.composed && previous && input.overlays === previous.input.overlays && input.style === previous.input.style
        && input.slots === previous.input.slots
        && input.view === previous.input.view && input.crs === previous.input.crs && input.batches === previous.input.batches
        && input.globalState === previous.input.globalState
        && input.featureState === previous.input.featureState && images === previous.images
        && pitchUnsupported === previous.pitchUnsupported) {
        staged?.dispose();
        previous.declared = request.input;
        previous.versions = versions;
        previous.failed = failed;
        pending = undefined;
        request.resolve({ status: 'unchanged', revision: previous.revision, diagnostics: outcome });
        settle(request.fallback, 'superseded');
        return;
      }
      // Resolve the entire projected camera before changing the live style.
      path = 'crs';
      const grid = !input.crs ? undefined
        : !staged && previous?.input.crs === input.crs ? previous.grid : projectedGrid(backend, input.crs);
      const box = request.box ?? (grid && projectedBox(grid, input.view));
      path = 'batches';
      const direct = !!input.batches && !!backend.directBatches && !cpuOnly(declared);
      const batches = input.batches && grid
        ? prepareBatches(input.batches, declared, !!input.overlays?.length, backend, grid.projjson, direct, previous?.batches)
        : undefined;
      const next = batches?.style ?? declared;
      path = 'style';
      // No await between choosing the latest candidate, mutating the
      // backend and publishing its matching view and state.
      const edits = changesEscaping(editInput, input) ? null
        : editBase ? planEdits(editBase, next) : (next === style ? [] : null);
      const baseSourcesChanged = input.style.sources !== previous?.input.style.sources
        && !!input.overlays?.some(o => o.baseSources?.length);
      const checkFragments = next !== base && (!edits?.length || diagnostics.some(d => d.code === 'missing-source') || baseSourcesChanged);
      const checkBase = () => {
        if (input.style !== previous?.input.style) validateBase(backend, input.style, previous?.input.style);
      };
      // Edits are checked as they apply. Anything else needs the whole declaration checked.
      // Only the exact base used to initialize this backend can be checked in place.
      // An overlay or a superseding submission may require a different declaration.
      const initialized = !previous && !editBase && edits?.length === 0 && next === style && next === input.style
        && typeof next.sources === 'object' && !Array.isArray(next.sources)
        && !Object.hasOwn(next, 'ml2drender:source-filters') && staged?.initializeValidated?.();
      if (!initialized && (!edits?.length || editBase !== base)) checkBase();
      if (request.composed && checkFragments) validateOverlays(backend, input, previous?.input);
      if (initialized) {
        // The checked constructor has already installed the complete declaration.
      } else if (edits === null) {
        backend.setStyle(...prepareStyle(next, backend.sourceFilters, input.overlays?.length ? 'composed' : 'session'));
      } else if (edits.length) {
        try {
          backend.editLayers(serializeStylePatch(edits, backend.snapshot.revision), edits);
        } catch {
          // Edits also fail on a stale revision. Only the declaration itself may
          // decide the outcome, so check it as a new session would.
          // This also attributes the failure without validating it all on every paint change.
          checkBase();
          if (request.composed && !checkFragments) validateOverlays(backend, input, previous?.input);
          backend.setStyle(...prepareStyle(next, backend.sourceFilters, input.overlays?.length ? 'composed' : 'session'));
        }
      } else if (staged) {
        // init() is lazy. Materialize a fresh core without fetching resources.
        backend.prepare?.();
      }
      if (images !== (staged ? undefined : previous!.images)) {
        path = 'images';
        backend.setImages(images);
      }
      const revision = (previous?.revision ?? 0) + 1;
      // The core still has the previous view. Keep its in-flight downloads
      // available to the next draw, but don't start work for that old view.
      backend.pauseDiscovery?.();
      retireBefore(Infinity);
      current = {
        declared: request.input, input, style: declared, batches, view, state, images, versions, failed, styleDiagnostics, diagnostics, pitchUnsupported,
        backend, revision, grid, box,
        // A new backend is already the one further attempt at a declaration that may crash again.
        restart: crashed ? Promise.resolve() : undefined,
        loading: !staged && !!previous?.loading,
      };
      pending = undefined;
      request.resolve({ status: 'applied', revision, diagnostics: outcome });
      settle(request.fallback, 'superseded');
    } catch (error) {
      staged?.dispose();
      if (request && request === pending) {
        pending = request.fallback;
        request.resolve(rejected(path, error));
      }
      return;
    } finally {
      scheduled = false;
      if (pending) schedule();
    }
    // A serial presenter needs to start the next draw even if the old one
    // is waiting for I/O. Keep its downloads alive until the new draw joins.
    if (previous?.draws) for (const finish of previous.draws) finish(undefined);
    if (previous && previous.backend === current?.backend) {
      if (previous.controller) superseded.push(previous.controller);
    } else if (previous) {
      abortSuperseded();
      previous.controller?.abort();
      previous.backend.dispose();
    }
    notifyAll(listeners, current?.revision);
  }

  function abortSuperseded() {
    const controllers = superseded;
    superseded = [];
    for (const controller of controllers) controller.abort();
  }

  function render(nowMs?: number, hints?: RenderHints): Promise<MapFrame | undefined> {
    const active = current;
    if (!active) return Promise.resolve(undefined);
    const draws = active.draws ??= new Set();
    return new Promise((resolve, reject) => {
      draws.add(resolve);
      draw(active, nowMs, hints).then(frame => {
        draws.delete(resolve);
        resolve(frame);
      }, error => {
        draws.delete(resolve);
        reject(error);
      });
    });
  }

  async function draw(active: Applied, nowMs?: number, hints?: WorkerHints): Promise<MapFrame | undefined> {
    if (nowMs !== undefined) {
      if (!Number.isFinite(nowMs) || nowMs < lastTime) throw new RangeError('nowMs must be finite and nondecreasing');
      lastTime = nowMs;
    }
    const cap = hints?.maxPixelRatio ?? Infinity;
    if (!(cap > 0)) throw new RangeError('maxPixelRatio must be positive');
    const view = active.view.pixelRatio > cap ? { ...active.view, pixelRatio: cap } : active.view;
    return attempt(active, view, nowMs, hints);
  }

  async function attempt(active: Applied, view: CoreView, nowMs?: number, hints?: WorkerHints, software?: string): Promise<MapFrame | undefined> {
    const ticket = ++sequence;
    const { backend } = active;
    try {
      const projection = active.style.projection;
      const panOrigin = !active.box && (!projection || projection.type === 'mercator') ? hints?.panOrigin : undefined;
      // A paused presentation loop can skip many revisions. Only draws need cancellation.
      const controller = active.controller ??= new AbortController();
      // Let the new draw join downloads before cancelling older draws.
      const target = active.box ? { ...active.box, pixelRatio: view.pixelRatio } : view;
      const drawing = backend.render(target, active.state, controller.signal, {
        nowMs, panOrigin, interrupt: hints?.[interruptFlag],
        software: software ?? cpuOnly(active.style), batches: active.batches,
      });
      if (active === current) abortSuperseded();
      const result = await drawing;
      if (active !== current) {
        result.index?.dispose();
        result.bitmap?.close();
        return undefined;
      }
      if (!result.camera) {
        result.index?.dispose();
        throw new Error('Expected a frame camera');
      }
      const composed = !!active.input.overlays?.length;
      if (composed) {
        result.attributions = result.attributions.map(({ source: name, html }) => {
          const [scope, source] = localName(name);
          return scope ? { scope, source, html } : { source, html };
        });
      }
      active.loading = result.isLoading;
      const frame = softwareFrame(backend, active.view, view, result, active.revision, ticket);
      if (result.bitmap) bitmaps.add(ticket, result.bitmap);
      let query: FrameQuery | undefined;
      if (result.index) {
        if (displayed && ticket <= displayed.sequence) {
          result.index.dispose();
        } else {
          query = new FrameQuery(result.index, frame, active.view, composed, pendingQueries, active.batches, result.camera);
        }
      }
      frames.set(frame, { camera: result.camera, query });
      cameras.set(frame, result.camera.state);
      return frame;
    } catch (error) {
      if (active !== current || error === interruptedFrame) return undefined;
      if (error instanceof BatchFallback && active.batches) {
        // A GPU refusal can come after resource loading. Retry against the
        // complete software style, never the empty placeholder sources.
        const b = active.batches;
        if (b.style === b.declared) {
          const composed = !!active.input.overlays?.length;
          const tiled = prepareBatches(b.input, b.declared, composed, backend, b.projjson, false, b);
          backend.setStyle(...prepareStyle(tiled.style, backend.sourceFilters, composed ? 'composed' : 'session'));
          // Retry the GPU on future frames, e.g. after a device loss.
          active.batches = { ...tiled, gpu: b.gpu };
        }
        return attempt(active, view, nowMs, hints, error.message);
      }
      if (!backend.crashed) throw error;
      // Draws that overlap share the new backend.
      await (active.restart ??= restart(active, error));
      if (active !== current) return undefined;
      if (active.backend === backend) {
        throw active.failure ??= new Error('The renderer crashed again on this view. It may need a larger memoryLimit', { cause: crashCause(error) });
      }
      return attempt(active, view, nowMs, hints);
    }
  }

  function presentFrame(frame: DisplayFrame, commit: () => void | undefined): boolean {
    const captured = frames.get(frame);
    if (!captured || presenting || current?.revision !== frame.revision) return false;
    if (displayed && frame.sequence <= displayed.sequence) return false;
    presenting = true;
    try {
      const result: unknown = commit();
      if (result != null && typeof (result as PromiseLike<unknown>).then === 'function') {
        throw new TypeError('The display commit must be synchronous');
      }
      if (disposed) return false;
      pendingQueries.delete(frame.sequence);
      retireBefore(frame.sequence);
      bitmaps.closeBefore(frame.sequence);
      shownQuery?.dispose();
      shownQuery = captured.query;
      displayed = presentation(frame, captured.camera, shownQuery);
      rememberPlane(displayed, captured.camera);
      notifyAll(observers);
      return true;
    } finally {
      presenting = false;
    }
  }

  return {
    submit,
    submitView,
    render,
    presented: Object.freeze<PresentedMapStore>({
      getSnapshot: () => displayed,
      subscribe(listener) {
        const notify = () => listener(displayed);
        if (!disposed) observers.add(notify);
        try {
          notify();
        } catch (error) {
          observers.delete(notify);
          throw error;
        }
        return () => { observers.delete(notify); };
      },
    }),
    subscribe(notify) {
      const subscription = (revision?: number) => notify(revision);
      if (!disposed) listeners.add(subscription);
      return () => { listeners.delete(subscription); };
    },
    presentFrame,
    present(frame, draw) {
      return presentFrame(frame, () => { draw(frame.image); });
    },
    retryFailed() {
      if (disposed || !current?.backend.retryFailed?.()) return false;
      notifyAll(listeners);
      return true;
    },
    dispose() {
      if (disposed) return;
      disposed = true;
      retireBefore(Infinity);
      bitmaps.closeBefore(Infinity);
      shownQuery?.dispose();
      shownQuery = undefined;
      immutable = undefined;
      listeners.clear();
      cancel('disposed');
      const active = current;
      current = undefined;
      if (active?.draws) for (const finish of active.draws) finish(undefined);
      abortSuperseded();
      active?.controller?.abort();
      active?.backend.dispose();
      try {
        if (displayed) {
          displayed = undefined;
          notifyAll(observers);
        }
      } finally {
        observers.clear();
      }
    },
  };
}
