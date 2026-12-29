import type { MapOverlay } from './overlays.ts';

/** Deterministic ordering hint for a registered {@link MapOverlay}. */
export interface OverlayOrderOptions {
  /** Numeric sort rank (lower draws earlier / beneath higher). Finite number, default 0. */
  order?: number;
  /** Optional tie-breaker key sorted lexicographically within the same `order`. */
  key?: string;
}

/** Ownership handle for one registered overlay fragment. */
export interface OverlayRegistration {
  /** Replace this registration's overlay. Omit `options` to keep the current order and key;
   * pass an options object to replace them. No-op after disposal. */
  set(overlay: MapOverlay, options?: OverlayOrderOptions): void;
  /** Remove only this registration. Safe to repeat; cannot affect a newer registration. */
  dispose(): void;
}

/**
 * Framework-neutral store that collects {@link MapOverlay} fragments from independent
 * UI components in a deterministic order for {@link MapSnapshot.overlays}.
 *
 * Compatible with Svelte readable stores and React's `useSyncExternalStore`.
 */
export interface OverlayCollector {
  /** Number of active registrations. */
  readonly size: number;
  /** Register an overlay fragment and return its private ownership handle. */
  register(overlay: MapOverlay, options?: OverlayOrderOptions): OverlayRegistration;
  /** Coalesce multiple registrations, updates and disposals into one subscriber notification. */
  batch<T>(run: () => T): T;
  /** Frozen overlay array in deterministic draw order. Stable by reference until a change occurs. */
  getSnapshot(): readonly MapOverlay[];
  /** Deliver the current snapshot synchronously, then each change. Returns an unsubscribe function. */
  subscribe(listener: (overlays: readonly MapOverlay[]) => void): () => void;
  /** Remove all active registrations and dispose their handles. */
  clear(): void;
  /** Clear all registrations and detach every subscriber. Safe to repeat. */
  dispose(): void;
}

interface Entry {
  overlay: MapOverlay;
  order: number;
  key: string | undefined;
  readonly seq: number;
  active: boolean;
}

const EMPTY: readonly MapOverlay[] = Object.freeze([]);

function parseOrder(options: OverlayOrderOptions | undefined): { order: number; key: string | undefined } {
  if (options === undefined) return { order: 0, key: undefined };
  if (!options || typeof options !== 'object' || Array.isArray(options)) {
    throw new TypeError('Overlay order options must be an object');
  }
  const { order = 0, key } = options;
  if (typeof order !== 'number' || !Number.isFinite(order)) {
    throw new RangeError('Overlay order must be a finite number');
  }
  if (key !== undefined && typeof key !== 'string') {
    throw new TypeError('Overlay order key must be a string');
  }
  return { order, key };
}

function compareEntries(a: Entry, b: Entry): number {
  if (a.order !== b.order) return a.order - b.order;
  if (a.key !== b.key) {
    if (a.key === undefined) return 1;
    if (b.key === undefined) return -1;
    return a.key < b.key ? -1 : 1;
  }
  return a.seq - b.seq;
}

/** Create a framework-neutral {@link OverlayCollector}. */
export function createOverlayCollector(): OverlayCollector {
  const entries = new Set<Entry>();
  const subscribers = new Set<() => void>();
  let seq = 0;
  let batchDepth = 0;
  let pendingNotify = false;
  let dirty = false;
  let disposed = false;
  let snapshot: readonly MapOverlay[] = EMPTY;

  function materialize(): readonly MapOverlay[] {
    if (!dirty) return snapshot;
    dirty = false;
    if (!entries.size) {
      snapshot = EMPTY;
      return snapshot;
    }
    const ordered = [...entries].sort(compareEntries);
    snapshot = Object.freeze(ordered.map(entry => entry.overlay));
    return snapshot;
  }

  function flush() {
    if (batchDepth > 0 || !pendingNotify) return;
    pendingNotify = false;
    const errors: unknown[] = [];
    for (const notify of [...subscribers]) {
      try {
        if (subscribers.has(notify)) notify();
      } catch (error) {
        errors.push(error);
      }
    }
    if (errors.length) throw errors[0];
  }

  function markChanged() {
    dirty = true;
    pendingNotify = true;
    flush();
  }

  const noopHandle: OverlayRegistration = Object.freeze({
    set() {},
    dispose() {},
  });

  return {
    get size() {
      return entries.size;
    },
    register(overlay, options) {
      const parsed = parseOrder(options);
      if (disposed) return noopHandle;
      const entry: Entry = {
        overlay,
        order: parsed.order,
        key: parsed.key,
        seq: ++seq,
        active: true,
      };
      entries.add(entry);
      markChanged();
      return {
        set(nextOverlay, nextOptions) {
          const next = nextOptions === undefined
            ? { order: entry.order, key: entry.key }
            : parseOrder(nextOptions);
          if (!entry.active) return;
          if (entry.overlay === nextOverlay && entry.order === next.order && entry.key === next.key) return;
          entry.overlay = nextOverlay;
          entry.order = next.order;
          entry.key = next.key;
          markChanged();
        },
        dispose() {
          if (!entry.active) return;
          entry.active = false;
          entries.delete(entry);
          markChanged();
        },
      };
    },
    batch(run) {
      batchDepth++;
      let thrown: unknown;
      let hasError = false;
      try {
        return run();
      } catch (error) {
        thrown = error;
        hasError = true;
        throw error;
      } finally {
        batchDepth--;
        if (batchDepth === 0 && pendingNotify) {
          if (hasError) {
            try { flush(); } catch { /* preserve the original error from run() */ }
          } else {
            flush();
          }
        }
        void thrown;
      }
    },
    getSnapshot: materialize,
    subscribe(listener) {
      const notify = () => listener(materialize());
      if (!disposed) subscribers.add(notify);
      try {
        notify();
      } catch (error) {
        subscribers.delete(notify);
        throw error;
      }
      return () => { subscribers.delete(notify); };
    },
    clear() {
      if (!entries.size) return;
      for (const entry of entries) entry.active = false;
      entries.clear();
      markChanged();
    },
    dispose() {
      if (disposed) return;
      disposed = true;
      const hadEntries = entries.size > 0;
      for (const entry of entries) entry.active = false;
      entries.clear();
      dirty = false;
      pendingNotify = false;
      snapshot = EMPTY;
      try {
        if (hadEntries) {
          const errors: unknown[] = [];
          for (const notify of [...subscribers]) {
            try {
              if (subscribers.has(notify)) notify();
            } catch (error) {
              errors.push(error);
            }
          }
          if (errors.length) throw errors[0];
        }
      } finally {
        subscribers.clear();
      }
    },
  };
}
