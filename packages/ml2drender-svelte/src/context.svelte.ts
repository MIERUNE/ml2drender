import type {
  MapCanvasProjection, MapOverlay, MapSnapshot, OverlayCollector, PresentedMap, RevisionToken,
  StyleSpecification, SubmitOutcome, View, WorkerPresentedMap,
} from '@ml2drender/wasm';
import type { BrowserSession } from '@ml2drender/wasm/browser';
import { getContext, setContext, type Snippet } from 'svelte';

/** The camera an application owns. `<Map>` adds the measured size. */
export type Camera = Pick<View, 'center' | 'zoom' | 'bearing'>;

export interface MapProps extends Omit<MapSnapshot, 'view' | 'overlays'> {
  view: Camera;
  /** Camera projection for gestures and motion. Give the style the same `projection`. Default `'mercator'`. */
  projection?: MapCanvasProjection;
  /** Omit to disable gestures, which is decided when the map mounts. Applied inside `flushSync` so rapid events build on each other. */
  onViewChange?: (view: Camera) => void;
  /** Receives every settled submission. By default rejections are logged. */
  onSubmit?: (outcome: SubmitOutcome) => void;
  /** Read once on mount. Defaults to `createBrowserSession()`, which draws in a worker (mutable-friendly for `$state`). */
  createSession?: () => BrowserSession;
  class?: string;
  canvasStyle?: string;
  children?: Snippet;
}

export interface OverlayProps extends Omit<MapOverlay, 'style' | 'slot'> {
  /** A name from the `slots` of `<Map>`. Not `slot`, because Svelte would take the overlay for the content of a
   * component slot and never mount it. */
  layerSlot?: MapOverlay['slot'];
  sources?: MapOverlay['style']['sources'];
  layers: MapOverlay['style']['layers'];
  state?: MapOverlay['style']['state'];
  /** Lower draws beneath higher. Set explicitly when overlays mount and unmount dynamically. */
  order?: number;
}

export interface MarkerProps {
  lngLat: readonly [number, number];
  children?: Snippet;
}

const MAP_CONTEXT = Symbol('ml2drender-svelte-map');

/** Feature queries of a map drawn in a worker are promises. */
export type DisplayedMap = PresentedMap | WorkerPresentedMap;

/** Reactive view of the last displayed frame, updated synchronously on presentation. */
export interface PresentedState {
  readonly current: DisplayedMap | undefined;
  connect(session: BrowserSession): () => void;
}

export function createPresentedState(): PresentedState {
  let current = $state.raw<DisplayedMap | undefined>(undefined);
  return {
    get current() { return current; },
    connect(session) {
      const unsubscribe = session.presented.subscribe(next => { current = next; });
      return () => {
        unsubscribe();
        current = undefined;
      };
    },
  };
}

export interface MapContextValue {
  readonly collector: OverlayCollector;
  readonly presented: PresentedState;
}

export function setMapContext(value: MapContextValue): void {
  setContext(MAP_CONTEXT, value);
}

export function getMapContext(): MapContextValue {
  const ctx = getContext<MapContextValue | undefined>(MAP_CONTEXT);
  if (!ctx) throw new Error('This component must be inside <Map>');
  return ctx;
}

/** The frame on screen, not the latest requested view. Call it while a component inside `<Map>` initializes,
 * then read the reactive `current`. */
export function getPresentedMap(): { readonly current: DisplayedMap | undefined } {
  return getMapContext().presented;
}

/** Deeply read reactive properties so Svelte 5 `$effect` tracks nested `$state` mutations. */
export function trackReactive(value: unknown): void {
  if (!value || typeof value !== 'object') return;
  if (ArrayBuffer.isView(value) || value instanceof ArrayBuffer) return;
  if (Array.isArray(value)) {
    for (let i = 0; i < value.length; i++) trackReactive(value[i]);
    return;
  }
  for (const key of Object.keys(value)) {
    trackReactive((value as Record<string, unknown>)[key]);
  }
}

/** Track reactive fields of a style while skipping sources guarded by `sourceVersions`. */
export function trackStyle(
  style: StyleSpecification,
  sourceVersions?: Readonly<Record<string, RevisionToken>>,
): void {
  for (const key of Object.keys(style)) {
    const val = (style as Record<string, unknown>)[key];
    if (key === 'sources' && val && typeof val === 'object') {
      const sources = val as Record<string, unknown>;
      for (const id of Object.keys(sources)) {
        if (sourceVersions && Object.prototype.hasOwnProperty.call(sourceVersions, id)) {
          void sourceVersions[id];
        } else {
          trackReactive(sources[id]);
        }
      }
    } else {
      trackReactive(val);
    }
  }
}
