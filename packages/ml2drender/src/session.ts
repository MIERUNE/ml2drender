import {
  type Backend, type CoreState, type CoreView, type FeatureState, type RenderedImage,
  type StyleSpecification, type View, StyleSnapshot, coreState, coreView, draw, serializeLayerEdits, styleJson,
} from './api.ts';
import { capture, planEdits } from './snapshot.ts';
import { type MapOverlay, OverlayError, composeState, composeStyle, validateOverlays } from './overlays.ts';

/** One complete declaration. Omitted overrides cease to apply. */
export interface MapSnapshot {
  style: StyleSpecification;
  /** Independently scoped fragments, in drawing order at each base layer anchor. */
  overlays?: readonly MapOverlay[];
  view: View;
  globalState?: Record<string, unknown>;
  featureState?: readonly FeatureState[];
}

/** How a session reads input objects shared between submissions. */
export interface SnapshotOptions {
  /** Skip a previously captured branch when its reference is reused. Only enable
   * this when every input is immutable, including nested arrays and state. */
  immutable?: boolean;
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

/** A frame belongs to exactly one session and one published revision. */
export interface MapFrame {
  readonly revision: number;
  readonly sequence: number;
  readonly image: RenderedImage;
  readonly needsRedraw: boolean;
}

/** One application-controlled map. Creating it does not start a draw or fetch tiles. */
export interface MapSession {
  /** Capture JSON inputs now. A different submission supersedes any unpublished one. */
  submit(next: MapSnapshot): Promise<SubmitOutcome>;
  /** Notify the host on publication and progressive resource arrival. Returns an unsubscribe function. */
  subscribe(invalidate: () => void): () => void;
  /** Draw the applied revision. Supply nondecreasing milliseconds for reproducible Wasm fades. */
  render(nowMs?: number): Promise<MapFrame | undefined>;
  /** Draw only a current frame newer than the last one presented by this session. */
  present(frame: MapFrame, draw: (image: RenderedImage) => void): boolean;
  /** Cancel pending work, detach subscribers and release the renderer. Safe to repeat. */
  dispose(): void;
}

type Initialize = (style: StyleSpecification, invalidate: () => void) => Promise<Backend>;

interface Composition {
  input: MapSnapshot;
  style: StyleSpecification;
  state: CoreState;
  diagnostics: readonly SessionDiagnostic[];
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
  const sameState = before && before.globalState === input.globalState && before.featureState === input.featureState
    && sameScopes && overlays.every((o, i) => o.globalState === old[i].globalState && o.featureState === old[i].featureState);
  const { style, diagnostics } = previous && sameStyle ? previous : composeStyle(input, previous?.style);
  const state = previous && sameState ? previous.state : coreState(composeState(input), 'captured');
  return { input, style, state, diagnostics };
}

interface Pending extends Composition {
  view: CoreView;
  promise: Promise<SubmitOutcome>;
  resolve: (outcome: SubmitOutcome) => void;
}

interface Applied extends Composition {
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

export function createSession(initialize: Initialize, options: SnapshotOptions): MapSession {
  let immutable = options.immutable ? new WeakMap<object, unknown>() : undefined;
  let current: Applied | undefined;
  let pending: Pending | undefined;
  let disposed = false;
  let scheduled = false;
  let sequence = 0;
  let presented = 0;
  let lastTime = -Infinity;
  const frames = new WeakSet<MapFrame>();
  const listeners = new Set<() => void>();

  function invalidate() {
    for (const notify of [...listeners]) {
      if (listeners.has(notify)) notify();
    }
  }

  function cancel(status: 'superseded' | 'disposed') {
    pending?.resolve({ status });
    pending = undefined;
  }

  function submit(next: MapSnapshot): Promise<SubmitOutcome> {
    if (disposed) return Promise.resolve({ status: 'disposed' });
    let path = 'snapshot';
    try {
      const { style, view, globalState, featureState } = next;
      const overlays = Array.isArray(next.overlays) && !next.overlays.length ? undefined : next.overlays;
      const input = capture({ style, overlays, view, globalState, featureState }, current?.input, immutable) as MapSnapshot;
      if (pending && capture(input, pending.input) === pending.input) return pending.promise;
      // Returning to A while B is pending must also cancel B.
      cancel('superseded');
      if (current && input === current.input) {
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
      pending = { ...composed, view: camera, promise, resolve };
      schedule();
      return promise;
    } catch (error) {
      cancel('superseded');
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
    try {
      if (!request) return;
      const style = request.style;
      const base = previous?.style;
      // A native draw can be blocked on arbitrary user I/O. A progressive
      // download can also outlive its source, even if the new URL is identical.
      // Keep the old backend until validation of the candidate succeeds.
      if (!previous || previous.draws || (previous.loading && (
        base?.sources !== style.sources || base.sprite !== style.sprite || base.glyphs !== style.glyphs
      ))) {
        staged = await initialize(base ?? style, () => {
          if (current?.backend === staged) invalidate();
        });
        if (!pending) {
          staged.dispose();
          return;
        }
        request = pending;
      }
      const { input, style: next, view, state, diagnostics } = request;
      const backend = staged ?? previous!.backend;
      // No await between choosing the latest candidate, mutating the
      // backend and publishing its matching view and state.
      const edits = base ? planEdits(base, next) : (next === style ? [] : null);
      const checkFragments = next !== base && (!edits?.length || diagnostics.length > 0);
      if (checkFragments) validateOverlays(backend, input, previous?.input);
      if (edits === null) {
        backend.setStyle(styleJson(next), new StyleSnapshot(next));
      } else if (edits.length || staged) {
        // init() is lazy. Even an empty batch validates a fresh core without fetching resources.
        try {
          backend.editLayers(serializeLayerEdits(edits));
        } catch (error) {
          // Attribute a failed fast edit to its local fragment without
          // validating whole overlays on every successful paint change.
          if (!checkFragments) validateOverlays(backend, input, previous?.input);
          throw error;
        }
      }
      const revision = (previous?.revision ?? 0) + 1;
      current = {
        input, style: next, view, state, diagnostics, backend, revision, controller: new AbortController(),
        draws: 0, loading: !staged && !!previous?.loading,
      };
      pending = undefined;
      request.resolve({ status: 'applied', revision, diagnostics });
    } catch (error) {
      staged?.dispose();
      if (request && request === pending) {
        pending = undefined;
        request.resolve(rejected('style', error));
      }
      return;
    } finally {
      scheduled = false;
      if (pending) schedule();
    }
    previous?.controller.abort();
    if (previous && previous.backend !== current?.backend) previous.backend.dispose();
    invalidate();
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
      const image = await draw(active.backend, active.view, active.state, active.controller.signal, nowMs);
      if (active !== current) return undefined;
      active.loading = image.isLoading;
      const frame = Object.freeze({ revision: active.revision, sequence: ticket, image, needsRedraw: image.isFading });
      frames.add(frame);
      return frame;
    } catch (error) {
      if (active !== current) return undefined;
      throw error;
    } finally {
      active.draws--;
    }
  }

  return {
    submit,
    render,
    subscribe(notify) {
      const subscription = () => notify();
      if (!disposed) listeners.add(subscription);
      return () => { listeners.delete(subscription); };
    },
    present(frame, draw) {
      if (!frames.has(frame) || current?.revision !== frame.revision || frame.sequence <= presented) return false;
      presented = frame.sequence;
      draw(frame.image);
      return true;
    },
    dispose() {
      if (disposed) return;
      disposed = true;
      immutable = undefined;
      listeners.clear();
      cancel('disposed');
      const active = current;
      current = undefined;
      active?.controller.abort();
      active?.backend.dispose();
    },
  };
}
