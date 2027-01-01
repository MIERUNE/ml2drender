import type {
  MapCanvasProjection, MapOverlay, MapPickingOptions, MapPointerEvent, MapSnapshot, MercatorMotionOptions, OverlayCollector, PresentedMap, RevisionToken,
  StyleSpecification, SubmitOutcome, View, WorkerPresentedMap,
} from '@ml2drender/wasm';
import { isIndexedCollection } from '@ml2drender/wasm';
import type { BrowserSession, BrowserSessionOptions } from '@ml2drender/wasm/browser';
import { getContext, setContext, type Snippet } from 'svelte';

/** The camera an application owns. `<Map>` adds the measured size. */
export type Camera = Pick<View, 'center' | 'zoom' | 'bearing'>;

export interface MapProps extends Omit<MapSnapshot, 'view' | 'overlays'> {
  view: Camera;
  /** Camera projection for gestures and motion. Give the style the same `projection`. Default `'mercator'`. */
  projection?: MapCanvasProjection;
  /** Omit to disable gestures, which is decided when the map mounts. Applied inside `flushSync` so rapid events build on each other. */
  onViewChange?: (view: Camera) => void;
  /** Receives every settled submission. By default invalid parts are logged. */
  onSubmit?: (outcome: SubmitOutcome) => void;
  /** A click or tap that was not a drag, with the features there. */
  onClick?: (event: MapPointerEvent) => void;
  /** What the pointer is over. Undefined once it leaves or drags. */
  onHover?: (event: MapPointerEvent | undefined) => void;
  /** Layers that `onClick` and `onHover` look for. Omit for all, or pass `[]` for only the position. */
  pickLayers?: MapPickingOptions['layers'];
  /** Options of the default session, read when the map mounts. `queryable` defaults to whether `onClick` or `onHover`
   * is given, and `overlayErrorPolicy` to `'retain-last-valid'`, so that one overlay cannot stop the others. */
  sessionOptions?: BrowserSessionOptions;
  /** Create the session yourself instead. Read once on mount. */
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

/** The map around a component. Call it while the component initializes. */
export function getMap(): MapHandle {
  return getMapContext().handle;
}

/** The frame on screen, not the latest requested view. Call it while a component inside `<Map>` initializes,
 * then read the reactive `current`. */
export function getPresentedMap(): { readonly current: DisplayedMap | undefined } {
  return getMapContext().presented;
}

/** Log what is invalid in a declaration once, though each camera update of it reports it again. */
export function createInvalidLog(): (outcome: SubmitOutcome) => void {
  let logged = '';
  return outcome => {
    if (!('diagnostics' in outcome)) return;
    const invalid = outcome.status === 'rejected' ? outcome.diagnostics : outcome.diagnostics.filter(({ code }) => code === 'invalid');
    const text = JSON.stringify(invalid);
    if (invalid.length && text !== logged) console.error('Map update has invalid parts', invalid);
    logged = text;
  };
}

// Compare small inline declarations while reading their reactive fields. Keep
// only scalar values, since a proxy may be mutated between effects. For large
// data keep tracking dependencies but submit conservatively instead of retaining
// a second copy. Versioned sources are represented by their ID and version.
export function createChangeDetector() {
  const array = Symbol(), record = Symbol(), reference = Symbol();
  let previous: unknown[] | undefined;
  return (style: { sources?: unknown } | undefined, versions: Readonly<Record<string, RevisionToken>> | undefined,
    ...fields: unknown[]): boolean => {
    const values: unknown[] = [];
    const seen = new WeakMap<object, number>();
    let comparable = true;
    function add(value: unknown) {
      if (values.length < 4096) values.push(value);
      else comparable = false;
    }
    function visit(value: unknown, sources = false) {
      if (!value || typeof value !== 'object' || isIndexedCollection(value)) {
        add(value);
        return;
      }
      // Binary contents can change without changing the identity of a view.
      if (ArrayBuffer.isView(value) || value instanceof ArrayBuffer) {
        comparable = false;
        return;
      }
      // A shared subtree or cycle only needs to be tracked once.
      const offset = seen.get(value);
      if (offset !== undefined) {
        add(reference);
        add(offset);
        return;
      }
      seen.set(value, values.length);
      if (Array.isArray(value)) {
        add(array);
        add(value.length);
        for (let i = 0; i < value.length; i++) visit(value[i]);
      } else {
        const keys = Object.keys(value);
        add(record);
        add(keys.length);
        for (const key of keys) {
          add(key);
          if (sources && versions && Object.hasOwn(versions, key)) add(versions[key]);
          else visit((value as Record<string, unknown>)[key], value === style && key === 'sources');
        }
      }
    }
    visit(style);
    visit(versions);
    for (const field of fields) visit(field);
    const before = previous;
    previous = comparable ? values : undefined;
    return !comparable || !before || before.length !== values.length || values.some((v, i) => !Object.is(v, before[i]));
  };
}
