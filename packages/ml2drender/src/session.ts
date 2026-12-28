import {
  type Attribution, type Backend, type CoreState, type CoreView, type FeatureState, type ReadonlyView, type RenderedImage,
  type RenderResult, type ScreenCamera, type StyleSpecification, type View, StyleSnapshot, coreState, coreView, pixelSize, renderedImage,
  serializeStylePatch, styleJson,
} from './api.ts';
import { capture, planEdits } from './snapshot.ts';
import { captureImages, equalImages, type ImageSet, type MapImage } from './images.ts';
import { disabled, FrameQuery, type FeatureQueryOptions, type FeatureQueryResult, type QueryGeometry } from './query.ts';
import { type MapOverlay, OverlayError, localName, composeState, composeStyle, validateBase, validateOverlays } from './overlays.ts';

/** One complete declaration. Omitted overrides cease to apply. */
export interface MapSnapshot {
  style: StyleSpecification;
  /** Independently scoped fragments, in drawing order at each base layer anchor. */
  overlays?: readonly MapOverlay[];
  /** Icons and patterns shared with overlays. A runtime image takes precedence
   * over a same-name sprite. Omitting it restores the sprite. */
  images?: Readonly<Record<string, MapImage>>;
  view: View;
  globalState?: Record<string, unknown>;
  featureState?: readonly FeatureState[];
}

/** How a session captures input and displayed frames. */
export interface SnapshotOptions {
  /** Skip a previously captured branch when its reference is reused. Only enable
   * this when every input is immutable, including nested arrays and state. */
  immutable?: boolean;
  /** Capture a hit index for circle, fill, line and symbol layers on each frame. Off by default. */
  queryable?: boolean;
}

/** The part of the declaration that failed validation and the reason. */
export interface SessionDiagnostic {
  path: string;
  message: string;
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
  readonly view: Required<ReadonlyView>;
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
  /** Obtain this frame's RGBA image without presenting it. May share mutable pixels across calls. */
  readImage(): Promise<RenderedImage>;
}

/** Software frame with synchronous access to the same image returned by readImage(). */
export interface MapFrame extends DisplayFrame {
  /** The frame's RGBA image. */
  readonly image: RenderedImage;
}

/** Coordinates and identity of the last frame the host displayed. */
export interface PresentedMap {
  readonly revision: number;
  readonly sequence: number;
  /** The requested view with defaults filled in. Queries include the renderer's camera constraints. */
  readonly view: Required<ReadonlyView>;
  /** Degrees to CSS pixels from the top left. Offscreen points are valid. Hidden globe points return null. */
  project(lngLat: readonly [lng: number, lat: number]): [x: number, y: number] | null;
  /** CSS pixels to degrees. Returns null where the projection has no inverse. */
  unproject(point: readonly [x: number, y: number]): [lng: number, lat: number] | null;
  /** Query circles, fills, lines and placed symbols at a point, in a box, or across the viewport.
   * Symbol hits use the current placement's padded collision boxes, including line label circles.
   * Line hits include dash gaps and use round ends and joins for every line style.
   * Throws if queryable was off, the frame was replaced, or the session was disposed. */
  queryRenderedFeatures(geometry?: QueryGeometry, options?: FeatureQueryOptions): FeatureQueryResult;
}

/** A Svelte readable store, also usable with React's useSyncExternalStore. */
export interface PresentedMapStore {
  /** Stable by reference until a successful presentation. Empty before the first one and after disposal. */
  getSnapshot(): PresentedMap | undefined;
  /** Deliver the current value synchronously, then each display change. */
  subscribe(listener: (map: PresentedMap | undefined) => void): () => void;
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
  /** Notify the host on publication and progressive resource arrival. Returns an unsubscribe function. */
  subscribe(invalidate: () => void): () => void;
  /** Draw the applied revision. Supply nondecreasing milliseconds for reproducible Wasm fades. */
  render(nowMs?: number): Promise<DisplayFrame | undefined>;
  /**
   * After any asynchronous preparation, commit the display change synchronously.
   * Stale or foreign frames return false without calling commit. A throw leaves the
   * previous camera and hits available. No pixels are requested by the session.
   * @experimental
   */
  presentFrame(frame: DisplayFrame, commit: () => void | undefined): boolean;
  /** Cancel pending work, detach subscribers and release the renderer. Safe to repeat. */
  dispose(): void;
}

/** Software session with synchronous image access for existing drawing callbacks. */
export interface MapSession extends DisplaySession {
  /** Render a software frame, with optional nondecreasing time in milliseconds. */
  render(nowMs?: number): Promise<MapFrame | undefined>;
  /** Draw synchronously. Return values, including promises, are ignored.
   * The camera and hits are published as soon as draw returns without throwing. */
  present(frame: MapFrame, draw: (image: RenderedImage) => void): boolean;
}

type Initialize = (style: StyleSpecification, invalidate: () => void) => Promise<Backend>;

interface Composition {
  input: MapSnapshot;
  style: StyleSpecification;
  state: CoreState;
  diagnostics: readonly SessionDiagnostic[];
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

function sameValue(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (!a || !b || typeof a !== 'object' || typeof b !== 'object') return false;
  if (Array.isArray(a)) {
    if (!Array.isArray(b) || a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) if (!sameValue(a[i], b[i])) return false;
    return true;
  }
  if (Array.isArray(b)) return false;
  const oa = a as Record<string, unknown>, ob = b as Record<string, unknown>;
  let count = 0;
  for (const key in oa) {
    if (!Object.hasOwn(oa, key)) continue;
    count++;
    if (!Object.hasOwn(ob, key) || !sameValue(oa[key], ob[key])) return false;
  }
  for (const key in ob) {
    if (!Object.hasOwn(ob, key)) continue;
    if (--count < 0) return false;
  }
  return count === 0;
}

function compose(input: MapSnapshot, previous?: Composition): Composition {
  if (input.overlays !== undefined && !Array.isArray(input.overlays)) {
    throw new OverlayError('overlays', 'Expected an array of overlays');
  }
  const before = previous?.input;
  const overlays = input.overlays ?? [];
  const old = before?.overlays ?? [];
  const sameScopes = overlays.length === old.length && overlays.every((o, i) => o?.scope === old[i].scope);
  const sameStyle = before?.style === input.style && sameScopes
    && overlays.every((o, i) => o.style === old[i].style && o.beforeId === old[i].beforeId);
  const sameGlobalState = !!before && before.globalState === input.globalState
    && sameScopes && overlays.every((o, i) => o.globalState === old[i].globalState);
  const sameFeatureState = !!before && before.featureState === input.featureState
    && sameScopes && overlays.every((o, i) => o.featureState === old[i].featureState);
  const { style, diagnostics } = previous && sameStyle ? previous : composeStyle(input, previous?.style);
  let state: CoreState;
  if (previous && sameGlobalState && sameFeatureState) {
    state = previous.state;
  } else if (previous && (sameGlobalState || sameFeatureState)) {
    const partial = composeState(input, { global: !sameGlobalState, feature: !sameFeatureState });
    state = {
      globalState: sameGlobalState ? previous.state.globalState
        : coreState({ globalState: partial.globalState }, 'captured').globalState,
      featureState: sameFeatureState ? previous.state.featureState
        : coreState({ featureState: partial.featureState }, 'captured').featureState,
    };
  } else {
    state = coreState(composeState(input), 'captured');
  }
  return { input, style, state, diagnostics };
}

interface Pending extends Composition {
  images?: ImageSet;
  view: CoreView;
  promise: Promise<SubmitOutcome>;
  resolve: (outcome: SubmitOutcome) => void;
  /** The previous submission, still unvalidated. It takes over if this one is rejected. */
  fallback?: Pending;
}

interface Applied extends Composition {
  images?: ImageSet;
  backend: Backend;
  revision: number;
  view: CoreView;
  controller: AbortController;
  draws: number;
  loading: boolean;
}

function rejected(path: string, error: unknown): SubmitOutcome {
  if (error instanceof OverlayError) path = error.path;
  return { status: 'rejected', diagnostics: [{ path, message: error instanceof Error ? error.message : String(error) }] };
}

function softwareFrame(backend: Backend, input: CoreView, result: RenderResult, revision: number, sequence: number): MapFrame {
  const { lng, lat, width, height, zoom, bearing, pixelRatio, margin } = input;
  const center = Object.freeze([lng, lat] as const);
  const view = Object.freeze({ center, width, height, zoom, bearing, pixelRatio, margin });
  let image: RenderedImage | undefined;
  const pixels = () => image ??= renderedImage(backend, input, result);
  return Object.freeze({
    revision, sequence, view, ...pixelSize(input), attributions: result.attributions,
    isLoading: result.isLoading, needsRedraw: result.isFading,
    get image() { return pixels(); },
    async readImage() { return pixels(); },
  });
}

function presentation({ revision, sequence, view }: DisplayFrame, camera: ScreenCamera, query?: FrameQuery): PresentedMap {
  return Object.freeze<PresentedMap>({
    revision, sequence, view,
    project: ([lng, lat]) => camera.project(lng, lat),
    unproject: ([x, y]) => camera.unproject(x, y),
    queryRenderedFeatures: query?.query ?? disabled,
  });
}

export function createSession(initialize: Initialize, options: SnapshotOptions, reuseBase = false): MapSession {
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
  const listeners = new Set<() => void>();
  const observers = new Set<() => void>();

  function notifyAll(subscriptions: Set<() => void>) {
    // One failing subscriber must not hide the change from the others.
    const errors: unknown[] = [];
    for (const notify of [...subscriptions]) {
      try {
        if (subscriptions.has(notify)) notify();
      } catch (error) {
        errors.push(error);
      }
    }
    if (errors.length) throw errors[0];
  }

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
      // A gesture can start from presented.view, which has explicit defaults.
      // Normalize before comparing both pending and applied snapshots.
      path = 'view';
      const { center, zoom, width, height, bearing = 0, pixelRatio = 1, margin = 0 } = next.view;
      const view = { center, zoom, width, height, bearing, pixelRatio, margin };
      path = 'snapshot';
      const overlays = Array.isArray(next.overlays) && !next.overlays.length ? undefined : next.overlays;
      // Until the first submission is applied, share with the one still waiting for Wasm.
      const base = current ?? pending;
      const input = capture({ style, overlays, view, globalState, featureState }, base?.input, immutable) as MapSnapshot;
      path = 'images';
      const images = captureImages(next.images, base?.images, immutable);
      const queued = pending?.input;
      const sameStyle = !!queued && sameValue(input.style, queued.style) && sameValue(input.overlays, queued.overlays);
      const sameImages = equalImages(images, pending?.images);
      if (pending && sameImages && sameStyle
        && sameValue(input.view, queued.view)
        && sameValue(input.globalState, queued.globalState)
        && sameValue(input.featureState, queued.featureState)) {
        return pending.promise;
      }
      if (current && input === current.input && images === current.images) {
        // Returning to A while B is pending must also cancel B.
        cancel('superseded');
        return Promise.resolve({ status: 'unchanged', revision: current.revision, diagnostics: current.diagnostics });
      }
      path = 'view';
      const camera = coreView(input.view, false);
      path = 'style';
      if (!Array.isArray(input.style?.layers)) throw new TypeError('Style must contain a layers array');
      path = 'state';
      const composed = compose(input, current);
      let resolve!: Pending['resolve'];
      const promise = new Promise<SubmitOutcome>(settle => { resolve = settle; });
      // Only the style and images can still fail. Keep an unvalidated B as a fallback for C,
      // unless both would pass or fail together. A long wait then holds one entry per style.
      let fallback = pending;
      if (fallback && sameImages && sameStyle) {
        fallback.resolve({ status: 'superseded' });
        fallback = fallback.fallback;
      }
      pending = { ...composed, images, view: camera, promise, resolve, fallback };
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

  async function publish() {
    const previous = current;
    let request = pending;
    let staged: Backend | undefined;
    let path = 'style';
    try {
      if (!request) return;
      const style = request.style;
      const base = previous?.style;
      let editBase = base;
      let editInput = previous?.input;
      // A native draw can be blocked on arbitrary user I/O. A progressive
      // download can also outlive its source, even if the new URL is identical.
      // Keep the old backend until validation of the candidate succeeds.
      // Capture shares an unchanged style. A view or state change needs no edit,
      // so a later draw can share downloads with one still waiting on I/O.
      const sameImages = request.images === previous?.images;
      const reusable = style === base && sameImages && previous?.backend.concurrentDraws;
      // A style write and an image patch can each fail. Stage a combined
      // change, and replay overrides when replacing the underlying sprite.
      const stageImages = style !== base && (!sameImages || (request.images && base?.sprite !== style.sprite));
      if (!previous || stageImages || (previous.draws && !reusable)
        || (previous.loading && changesDownloads(previous.style, style))) {
        // A staged backend can reuse the plain base across requests. Apply
        // scoped overlays as private edits, including after an async supersession.
        if (reuseBase && (previous?.input.overlays?.length || request.input.overlays?.length)) {
          editBase = request.input.style;
          editInput = { ...request.input, overlays: undefined };
        }
        staged = await initialize(editBase ?? style, () => {
          if (current?.backend === staged) notifyAll(listeners);
        });
        if (!pending) {
          staged.dispose();
          return;
        }
        request = pending;
      }
      const { input, style: next, view, state, images, diagnostics } = request;
      const backend = staged ?? previous!.backend;
      // No await between choosing the latest candidate, mutating the
      // backend and publishing its matching view and state.
      const edits = changesEscaping(editInput, input) ? null
        : editBase ? planEdits(editBase, next) : (next === style ? [] : null);
      const checkFragments = next !== base && (!edits?.length || diagnostics.length > 0);
      const checkBase = () => {
        if (input.style !== previous?.input.style) validateBase(backend, input.style, previous?.input.style);
      };
      // Edits are checked as they apply. Anything else needs the whole declaration checked.
      if (!edits?.length || editBase !== base) checkBase();
      if (checkFragments) validateOverlays(backend, input, previous?.input);
      if (edits === null) {
        backend.setStyle(styleJson(next, backend.sourceFilters), new StyleSnapshot(next, !!input.overlays?.length));
      } else if (edits.length || staged) {
        // init() is lazy. Even an empty batch validates a fresh core without fetching resources.
        try {
          backend.editLayers(edits.length ? serializeStylePatch(edits, backend.snapshot.revision) : '[]', edits);
        } catch {
          // Edits also fail on a stale revision. Only the declaration itself may
          // decide the outcome, so check it as a new session would.
          // This also attributes the failure without validating it all on every paint change.
          if (edits.length) checkBase();
          if (!checkFragments) validateOverlays(backend, input, previous?.input);
          backend.setStyle(styleJson(next, backend.sourceFilters), new StyleSnapshot(next, !!input.overlays?.length));
        }
      }
      if (images !== (staged ? undefined : previous!.images)) {
        path = 'images';
        backend.setImages(images);
      }
      const revision = (previous?.revision ?? 0) + 1;
      retireBefore(Infinity);
      current = {
        input, style: next, view, state, images, diagnostics, backend, revision, controller: new AbortController(),
        draws: 0, loading: !staged && !!previous?.loading,
      };
      pending = undefined;
      request.resolve({ status: 'applied', revision, diagnostics });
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
    if (previous && previous.backend === current?.backend) {
      superseded.push(previous.controller);
    } else if (previous) {
      abortSuperseded();
      previous.controller.abort();
      previous.backend.dispose();
    }
    notifyAll(listeners);
  }

  function abortSuperseded() {
    const controllers = superseded;
    superseded = [];
    for (const controller of controllers) controller.abort();
  }

  async function render(nowMs?: number): Promise<MapFrame | undefined> {
    const active = current;
    if (!active) return undefined;
    if (nowMs !== undefined) {
      if (!Number.isFinite(nowMs) || nowMs < lastTime) throw new RangeError('nowMs must be finite and nondecreasing');
      lastTime = nowMs;
    }
    const ticket = ++sequence;
    active.draws++;
    try {
      // The backend requests resources before its first await.
      const drawing = active.backend.render(active.view, active.state, active.controller.signal, { nowMs });
      if (active === current) abortSuperseded();
      const result = await drawing;
      if (active !== current) {
        result.index?.dispose();
        return undefined;
      }
      if (!result.camera) {
        result.index?.dispose();
        throw new Error('Expected a style camera');
      }
      const composed = !!active.input.overlays?.length;
      if (composed) {
        result.attributions = result.attributions.map(({ source: name, html }) => {
          const [scope, source] = localName(name);
          return scope ? { scope, source, html } : { source, html };
        });
      }
      active.loading = result.isLoading;
      const frame = softwareFrame(active.backend, active.view, result, active.revision, ticket);
      let query: FrameQuery | undefined;
      if (result.index) {
        if (displayed && ticket <= displayed.sequence) {
          result.index.dispose();
        } else {
          query = new FrameQuery(result.index, frame, active.view, composed, pendingQueries);
        }
      }
      frames.set(frame, { camera: result.camera, query });
      return frame;
    } catch (error) {
      if (active !== current) return undefined;
      throw error;
    } finally {
      active.draws--;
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
      shownQuery?.dispose();
      shownQuery = captured.query;
      displayed = presentation(frame, captured.camera, shownQuery);
      notifyAll(observers);
      return true;
    } finally {
      presenting = false;
    }
  }

  return {
    submit,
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
      const subscription = () => notify();
      if (!disposed) listeners.add(subscription);
      return () => { listeners.delete(subscription); };
    },
    presentFrame,
    present(frame, draw) {
      return presentFrame(frame, () => { draw(frame.image); });
    },
    dispose() {
      if (disposed) return;
      disposed = true;
      retireBefore(Infinity);
      shownQuery?.dispose();
      shownQuery = undefined;
      immutable = undefined;
      listeners.clear();
      cancel('disposed');
      const active = current;
      current = undefined;
      abortSuperseded();
      active?.controller.abort();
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
