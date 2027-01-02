import { canvasPoint } from './browser.ts';
import type { FeatureQueryOptions, FeatureQueryResult, QueryGeometry, RenderedFeature } from './query.ts';

/** What {@link attachMapPicking} reads from a {@link index.MapSession | MapSession} or {@link WorkerMapSession}. */
export interface MapPickingSession {
  readonly presented: {
    getSnapshot(): MapPickingFrame | undefined;
    subscribe(listener: () => void): () => void;
  };
}

/** The displayed frame, as far as picking needs it. */
export interface MapPickingFrame {
  unproject(point: readonly [x: number, y: number]): [lng: number, lat: number] | null;
  queryRenderedFeatures(geometry?: QueryGeometry, options?: FeatureQueryOptions): FeatureQueryResult | Promise<FeatureQueryResult>;
}

/** A place on the displayed map and what is drawn there. */
export interface MapPointerEvent {
  /** CSS pixels from the top left of the map. */
  readonly point: readonly [x: number, y: number];
  /** Null beside a globe. */
  readonly lngLat: readonly [lng: number, lat: number] | null;
  /** Topmost first, from the frame that was on screen. */
  readonly features: readonly RenderedFeature[];
}

/** Read again for each event, so getters can follow changing handlers. */
export interface MapPickingOptions {
  /** Layers to look for, as in {@link FeatureQueryOptions}. Omit for all, or pass `[]` to report only the position. */
  readonly layers?: FeatureQueryOptions['layers'];
  /** A click or tap on the map that was not a drag. */
  readonly onClick?: (event: MapPointerEvent) => void;
  /** What a mouse or pen points at while no button is pressed. Called when the pointer moves and again when the map
   * comes to rest under it, then once with undefined when it leaves or starts a drag. */
  readonly onHover?: (event: MapPointerEvent | undefined) => void;
  /** Called if a query fails, such as without `queryable: true`. Defaults to `console.error`. */
  readonly onError?: (error: unknown) => void;
}

/** Movement up to which a press is still a click, in CSS pixels. */
const CLICK_SLOP = 3;
/** Time without a new frame after which the map counts as at rest. */
const REST_MS = 100;

/**
 * Report clicks and hover on a map canvas with the features there. Works next to {@link attachMapCanvas} on the same
 * canvas. Finding features requires a session with `queryable: true`. Returns a function that detaches it.
 */
export function attachMapPicking(session: MapPickingSession, canvas: HTMLCanvasElement, options: MapPickingOptions): () => void {
  let disposed = false;
  let pressed: readonly [number, number] | undefined;
  let pointer: readonly [number, number] | undefined;
  let hovering = false; // Whether onHover last reported a place.
  let busy = false;
  let again = false;
  let rest: ReturnType<typeof setTimeout> | undefined;

  const at = (event: MouseEvent) => canvasPoint(canvas, event.clientX, event.clientY);
  const fail = (error: unknown) => {
    if (!disposed) (options.onError ?? console.error)(error);
  };

  /** Query the frame on screen now. A worker answers in order, so frames shown later do not affect it. */
  async function pick(point: readonly [number, number]): Promise<MapPointerEvent | undefined> {
    const frame = session.presented.getSnapshot();
    if (!frame) return undefined;
    const { layers } = options;
    const lngLat = frame.unproject(point);
    const features = layers?.length === 0 ? [] : (await frame.queryRenderedFeatures(point, { layers })).features;
    return { point, lngLat, features };
  }

  /** One query at a time. Moves in the meantime share the next one. */
  async function hover() {
    clearTimeout(rest);
    if (busy) {
      again = true;
      return;
    }
    busy = true;
    do {
      again = false;
      try {
        const event = options.onHover && pointer && await pick(pointer);
        // The pointer can have left while a worker was looking.
        const current = pointer && event;
        if (disposed || (!current && !hovering)) continue;
        hovering = !!current;
        options.onHover?.(current);
      } catch (error) {
        fail(error);
      }
    } while (again && !disposed);
    busy = false;
  }

  function onPointerDown(event: PointerEvent) {
    // A second finger makes it a pinch.
    pressed = event.isPrimary ? at(event) : undefined;
    leave();
  }

  function onPointerMove(event: PointerEvent) {
    if (event.pointerType === 'touch' || event.buttons) return leave();
    if (!options.onHover) return;
    pointer = at(event);
    void hover();
  }

  function leave() {
    if (!pointer) return;
    pointer = undefined;
    void hover();
  }

  function onClick(event: MouseEvent) {
    const start = pressed;
    pressed = undefined;
    if (!options.onClick || !start) return;
    const point = at(event);
    if (Math.hypot(point[0] - start[0], point[1] - start[1]) > CLICK_SLOP) return;
    pick(point).then(picked => {
      if (picked && !disposed) options.onClick?.(picked);
    }).catch(fail);
  }

  // Looking under a resting pointer in every frame of a motion would slow the motion down.
  const unsubscribe = session.presented.subscribe(() => {
    clearTimeout(rest);
    if (pointer) rest = setTimeout(hover, REST_MS);
  });
  canvas.addEventListener('pointerdown', onPointerDown);
  canvas.addEventListener('pointermove', onPointerMove);
  canvas.addEventListener('pointerleave', leave);
  canvas.addEventListener('click', onClick);

  return () => {
    disposed = true;
    clearTimeout(rest);
    unsubscribe();
    canvas.removeEventListener('pointerdown', onPointerDown);
    canvas.removeEventListener('pointermove', onPointerMove);
    canvas.removeEventListener('pointerleave', leave);
    canvas.removeEventListener('click', onClick);
  };
}
