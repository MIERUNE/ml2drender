import type { MercatorMotionOptions, OverlayCollector, PresentedMap, WorkerPresentedMap } from '@ml2drender/wasm';
import type { BrowserSession } from '@ml2drender/wasm/browser';
import { createContext, use, useSyncExternalStore } from 'react';

/** Feature queries of a map drawn in a worker are promises. */
export type DisplayedMap = PresentedMap | WorkerPresentedMap;

/** Follows the presented map of whichever session is connected. Effects of a `<Map>`'s children
 * run before the session exists, and StrictMode replaces the session, so they need a stable store. */
export interface PresentedStore {
  connect(session: BrowserSession): () => void;
  subscribe(listener: () => void): () => void;
  getSnapshot(): DisplayedMap | undefined;
}

export function createPresentedStore(): PresentedStore {
  const listeners = new Set<() => void>();
  let current: DisplayedMap | undefined;
  const set = (next: DisplayedMap | undefined) => {
    if (next === current) return;
    current = next;
    for (const listener of [...listeners]) listener();
  };
  return {
    connect(session) {
      const unsubscribe = session.presented.subscribe(set);
      return () => {
        unsubscribe();
        set(undefined);
      };
    },
    subscribe(listener) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    getSnapshot: () => current,
  };
}

/** What an application can do with a mounted map. Before the map mounts and after it unmounts, nothing happens. */
export interface MapHandle {
  /** Fly to a target through `onViewChange`. The next gesture or motion interrupts it. */
  flyTo(target: MercatorMotionOptions): void;
  /** Move to a target at an even pace through `onViewChange`. */
  easeTo(target: MercatorMotionOptions): void;
  /** The session while the map is mounted, for `retryFailed()` and queries of `presented`. */
  getSession(): BrowserSession | undefined;
}

export interface MapContextValue {
  readonly handle: MapHandle;
  readonly collector: OverlayCollector;
  readonly presented: PresentedStore;
}

export const MapContext = createContext<MapContextValue | undefined>(undefined);

export function useMapContext(): MapContextValue {
  const context = use(MapContext);
  if (!context) throw new Error('This component must be inside <Map>');
  return context;
}

/** The map around the calling component. Never re-renders it. */
export function useMap(): MapHandle {
  return useMapContext().handle;
}

/** Shallow entry comparison so inline records and arrays do not force redundant updates. */
export function sameEntries(a: object | undefined, b: object | undefined): boolean {
  if (a === b) return true;
  if (!a || !b || Array.isArray(a) !== Array.isArray(b)) return false;
  const left = Object.entries(a), right = b as Record<string, unknown>;
  return left.length === Object.keys(b).length && left.every(([key, value]) => Object.hasOwn(b, key) && Object.is(right[key], value));
}

/** The frame on screen, not the latest requested view. Re-renders the caller on every displayed frame. */
export function usePresentedMap(): DisplayedMap | undefined {
  const { presented } = useMapContext();
  return useSyncExternalStore(presented.subscribe, presented.getSnapshot, () => undefined);
}
