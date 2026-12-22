import {
  type Backend, type CoreState, type CoreView, type FeatureState, type RenderedImage,
  type StyleSpecification, type View, StyleSnapshot, coreState, coreView, draw, serializeLayerEdits, styleJson,
} from './api.ts';
import { capture, planEdits } from './snapshot.ts';

/** One complete declaration. Omitted overrides cease to apply. */
export interface MapSnapshot {
  style: StyleSpecification;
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

interface Pending {
  input: MapSnapshot;
  view: CoreView;
  state: CoreState;
  promise: Promise<SubmitOutcome>;
  resolve: (outcome: SubmitOutcome) => void;
}

interface Applied {
  input: MapSnapshot;
  backend: Backend;
  revision: number;
  view: CoreView;
  state: CoreState;
  controller: AbortController;
  draws: number;
  loading: boolean;
}

function rejected(path: string, error: unknown): SubmitOutcome {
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
      const input = capture({ style, view, globalState, featureState }, current?.input, immutable) as MapSnapshot;
      if (pending && capture(input, pending.input) === pending.input) return pending.promise;
      // Returning to A while B is pending must also cancel B.
      cancel('superseded');
      if (current && input === current.input) {
        return Promise.resolve({ status: 'unchanged', revision: current.revision, diagnostics: [] });
      }
      path = 'view';
      const camera = coreView(input.view, false);
      path = 'state';
      const state = current && input.globalState === current.input.globalState
        && input.featureState === current.input.featureState ? current.state : coreState(input);
      path = 'style';
      if (!Array.isArray(input.style?.layers)) throw new TypeError('Style must contain a layers array');
      let resolve!: Pending['resolve'];
      const promise = new Promise<SubmitOutcome>(settle => { resolve = settle; });
      pending = { input, view: camera, state, promise, resolve };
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
      const style = request.input.style;
      const base = previous?.input.style;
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
      const { input, view, state } = request;
      const backend = staged ?? previous!.backend;
      // No await between choosing the latest candidate, mutating the
      // backend and publishing its matching view and state.
      const edits = base ? planEdits(base, input.style) : (input.style === style ? [] : null);
      if (edits === null) {
        backend.setStyle(styleJson(input.style), new StyleSnapshot(input.style));
      } else if (edits.length || staged) {
        // init() is lazy. Even an empty batch validates a fresh core without fetching resources.
        backend.editLayers(serializeLayerEdits(edits));
      }
      const revision = (previous?.revision ?? 0) + 1;
      current = {
        input, view, state, backend, revision, controller: new AbortController(),
        draws: 0, loading: !staged && !!previous?.loading,
      };
      pending = undefined;
      request.resolve({ status: 'applied', revision, diagnostics: [] });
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
