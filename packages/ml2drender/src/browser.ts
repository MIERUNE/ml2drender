import type { ReadonlyView, RenderedImage, View } from './api.ts';
import {
  displayedPlane, transformGlobeView, transformMercatorView, transformProjectedView, worldSize, type GlobeProjection, type MercatorTransform,
} from './camera.ts';
import { getFrameUpdate } from './frame-update.ts';
import { createCameraMotion, type MercatorAnimation, type MercatorMotion, type MercatorMotionOptions } from './motion.ts';
import type { DisplayFrame, MapFrame, RenderHints } from './session.ts';

/** Camera projection used for gesture and motion math in {@link attachMapCanvas}. */
export type MapCanvasProjection = 'mercator' | GlobeProjection;

/**
 * Minimal session contract required by {@link attachMapCanvas}, satisfied by {@link index.MapSession | MapSession},
 * {@link index.DisplaySession | DisplaySession}, and {@link WorkerMapSession}.
 */
export interface MapCanvasSession {
  readonly presented: { getSnapshot(): { readonly view: Required<Omit<ReadonlyView, 'pitch'>> } | undefined };
  /** Pass the new revision when publishing a camera or style to bypass resource batching. */
  subscribe(invalidate: (revision?: number) => void): () => void;
  render(nowMs?: number, hints?: RenderHints): Promise<DisplayFrame | undefined>;
  presentFrame(frame: DisplayFrame, commit: () => void | undefined): boolean;
}

/**
 * Frame presenter for {@link attachMapCanvas} and {@link index.DisplaySession.presentFrame | DisplaySession.presentFrame}.
 * Separates optional asynchronous preparation from the synchronous commit callback.
 * @experimental
 */
export interface DisplayPresenter {
  /**
   * Prepare `frame` for display and call `commit(draw)` to publish it synchronously.
   * `commit(draw)` returns `false` without invoking `draw` if the frame is stale or the
   * controller was disposed, allowing the presenter to release any prepared resource.
   *
   * Submitting a new view makes the frame stale. If preparation regularly outlasts the interval
   * between submissions, such as during a drag, no frame is shown until they stop. Commit without
   * waiting where possible.
   */
  present(frame: DisplayFrame, commit: (draw: () => void) => boolean): Promise<boolean> | boolean;
  /** Forget cached display state, forcing a full upload on the next commit. */
  reset(): void;
  /** Detach listeners and release presenter resources. Safe to repeat. */
  dispose(): void;
}

/** Dedicated 2D canvas presenter for {@link index.MapSession.present | MapSession.present} and {@link attachMapCanvas}. */
export interface CanvasPresenter extends DisplayPresenter {
  /** Upload RGBA pixels, patching only dirty rectangles on a stationary canvas when available. */
  draw(image: RenderedImage): void;
  /** Forget the last uploaded frame token, forcing a full upload on the next draw. */
  reset(): void;
  /** Detach canvas event listeners. Safe to repeat. */
  dispose(): void;
}

/** Observed content-box size of a mounted canvas in CSS pixels (without border and padding) and device pixel ratio. */
export interface ViewportSize {
  readonly width: number;
  readonly height: number;
  readonly pixelRatio: number;
}

/** Options for {@link attachMapCanvas}. */
export interface MapCanvasOptions<P extends DisplayPresenter = DisplayPresenter> {
  /** Optional custom frame presenter, for example for a GPU. Defaults to {@link createCanvasPresenter}.
   * When supplied, the caller retains ownership and is responsible for calling `presenter.dispose()`.
   * @experimental */
  presenter?: P;
  /** Camera projection used for gestures and motion helpers (`'mercator'`, `'globe'`, or
   * `'vertical-perspective'`). Pass a callback when switching projections dynamically without
   * detaching the canvas. Defaults to `'mercator'`. A displayed explicit CRS takes precedence. */
  projection?: MapCanvasProjection | (() => MapCanvasProjection);
  /** Current application-owned view, used as the starting camera for gestures and animations.
   * Defaults to the last presented frame's view. */
  getView?: () => ReadonlyView | undefined;
  /** Called when a user gesture or active motion proposes a new view.
   * Omit to disable built-in navigation gestures while keeping draw scheduling and resize tracking. */
  onViewChange?: (view: View) => void;
  /** Called whenever the canvas CSS size or pixel ratio changes. */
  onResize?: (size: ViewportSize) => void;
  /** Called if `session.render()` rejects. Defaults to `console.error`. A failure that repeats is reported
   * once, until a draw succeeds or the session publishes another revision. */
  onError?: (error: unknown) => void;
  /** Enable pointer, wheel and keyboard navigation when `onViewChange` is provided. Default true.
   * Sets `touch-action: none` on the canvas until disposal so that the browser does not scroll the page
   * instead. Set an inline `touch-action` on the canvas beforehand to keep your own. */
  interactive?: boolean;
  /** Enable right-drag, Ctrl+drag, two-finger twist and Shift+Arrow rotation. Default true. */
  dragRotate?: boolean;
  /** Enable drag pan inertia on pointer release. Disabled automatically under reduced motion. Default true. */
  inertia?: boolean;
  /** Snap north-up Mercator drags and their inertia to whole output pixels, so that most pixels can be reused.
   * The final draw uses the exact requested center. Default true. */
  pixelPan?: boolean;
  /** Lower the pixel ratio by up to a quarter, but not below 1.25, while the zoom or bearing changes and drawing
   * cannot reach about 30 frames per second. The map is drawn sharply again when the motion ends or pauses. Default true. */
  adaptivePixelRatio?: boolean;
  /** Enable double-click zoom. Default true. */
  doubleClickZoom?: boolean;
  /** Enable arrow and +/- keyboard navigation on a focused canvas. Default true.
   * Adds `tabindex="0"` until disposal, so that a click or Tab focuses the canvas, unless it has a `tabindex`. */
  keyboard?: boolean;
  /** Optional override for reduced-motion preference. Defaults to `matchMedia('(prefers-reduced-motion: reduce)')`. */
  reducedMotion?: () => boolean;
  /** Optional pixel ratio reader. Defaults to `globalThis.devicePixelRatio || 1`. */
  pixelRatio?: () => number;
  /** Optional clock in milliseconds. Defaults to `performance.now`. */
  now?: () => number;
  /** Scheduler for animations and explicit `scheduleDraw()` calls. New revisions and
   * resource arrivals can start a draw before the next animation frame. */
  scheduleFrame?: (callback: FrameRequestCallback) => number;
  /** Optional frame canceller. Defaults to `cancelAnimationFrame`. */
  cancelFrame?: (handle: number) => void;
  /** Optional `ResizeObserver` constructor. Defaults to `globalThis.ResizeObserver`. */
  ResizeObserver?: typeof globalThis.ResizeObserver;
}

/** Active browser host controller returned by {@link attachMapCanvas}. */
export interface MapCanvasController<P extends DisplayPresenter = CanvasPresenter> {
  /** Interruptible camera motion helper tied to this controller's animation loop. */
  readonly motion: MercatorMotion;
  /** Active frame presenter. */
  readonly presenter: P;
  /** Drive a {@link MercatorAnimation} on the controller's animation loop until it finishes or is interrupted. */
  animate(animation: MercatorAnimation): void;
  /** Fly from the current view to a target through `onViewChange`, zooming out for long distances. The next gesture,
   * resize or motion interrupts it. Jumps under reduced motion. Does nothing without `onViewChange` or a view. */
  flyTo(target: MercatorMotionOptions): void;
  /** Like `flyTo`, moving at an even pace over 500 ms unless `durationMs` is given. */
  easeTo(target: MercatorMotionOptions): void;
  /** Request a coalesced draw on the next animation frame. */
  scheduleDraw(): void;
  /** Detach all listeners, observers, timers and subscriptions. Does not dispose `session` or a caller-supplied `presenter`. Safe to repeat. */
  dispose(): void;
}

/** Create a 2D canvas presenter suitable for {@link index.MapSession.present | MapSession.present} and {@link attachMapCanvas}. */
export function createCanvasPresenter(canvas: HTMLCanvasElement): CanvasPresenter {
  const ctx = canvas.getContext('2d');
  if (!ctx) throw new Error('Could not acquire 2D canvas rendering context');
  let displayed: symbol | undefined;
  let cachedBuffer: ArrayBuffer | undefined;
  let cachedOffset = 0;
  let cachedLength = 0;
  let cachedWidth = 0;
  let cachedHeight = 0;
  let cachedPixels: ImageData | undefined;
  let disposed = false;
  function reset() { displayed = undefined; }
  canvas.addEventListener('contextrestored', reset);
  function draw(image: RenderedImage) {
    const update = getFrameUpdate(image);
    const { width, height } = image;
    // A self-blit can cost more than a full upload. Only patch a stationary view.
    const patch = displayed !== undefined && update?.previous === displayed
      && !update.dx && !update.dy && canvas.width === width && canvas.height === height;
    reset(); // A failed upload must also invalidate the previous contents.
    if (canvas.width !== width) canvas.width = width;
    if (canvas.height !== height) canvas.height = height;
    const { buffer, byteOffset, byteLength } = image.data;
    if (
      !cachedPixels || cachedBuffer !== buffer || cachedOffset !== byteOffset || cachedLength !== byteLength
      || cachedWidth !== width || cachedHeight !== height
    ) {
      cachedBuffer = buffer;
      cachedOffset = byteOffset;
      cachedLength = byteLength;
      cachedWidth = width;
      cachedHeight = height;
      cachedPixels = typeof ImageData === 'function'
        ? new ImageData(image.data, width, height)
        : { data: image.data, width, height } as unknown as ImageData;
    }
    const pixels = cachedPixels;
    if (patch) {
      const { rects } = update;
      for (let i = 0; i < rects.length; i += 4) {
        const x = rects[i], y = rects[i + 1];
        ctx!.putImageData(pixels, 0, 0, x, y, rects[i + 2] - x, rects[i + 3] - y);
      }
    } else {
      ctx!.putImageData(pixels, 0, 0);
    }
    displayed = update?.token;
  }
  function drawBitmap(bitmap: ImageBitmap) {
    reset();
    if (canvas.width !== bitmap.width) canvas.width = bitmap.width;
    if (canvas.height !== bitmap.height) canvas.height = bitmap.height;
    ctx!.globalCompositeOperation = 'copy'; // A translucent picture replaces the last one.
    ctx!.drawImage(bitmap, 0, 0);
    ctx!.globalCompositeOperation = 'source-over';
  }
  function present(frame: DisplayFrame, commit: (draw: () => void) => boolean): Promise<boolean> | boolean {
    if (disposed) return false;
    const { bitmap } = frame;
    if (bitmap) return commit(() => drawBitmap(bitmap));
    if ('image' in frame) {
      const image = (frame as MapFrame).image;
      return commit(() => draw(image));
    }
    return frame.readImage().then(image => (disposed ? false : commit(() => draw(image))));
  }
  return {
    draw,
    present,
    reset,
    dispose() {
      if (disposed) return;
      disposed = true;
      reset();
      cachedBuffer = undefined;
      cachedPixels = undefined;
      canvas.removeEventListener('contextrestored', reset);
    },
  };
}

/** How long a drag's movement counts toward its inertia. */
const INERTIA_WINDOW_MS = 100;

interface PointerSample {
  readonly t: number;
  readonly x: number;
  readonly y: number;
}

function defaultReducedMotion(): boolean {
  return typeof globalThis.matchMedia === 'function'
    && globalThis.matchMedia('(prefers-reduced-motion: reduce)').matches;
}

function defaultPixelRatio(): number {
  const ratio = typeof globalThis.devicePixelRatio === 'number' ? globalThis.devicePixelRatio : 1;
  return Number.isFinite(ratio) && ratio > 0 ? ratio : 1;
}

interface CanvasInsets {
  readonly left: number;
  readonly top: number;
  readonly right: number;
  readonly bottom: number;
}

const zeroInsets: CanvasInsets = { left: 0, top: 0, right: 0, bottom: 0 };

function readCanvasInsets(canvas: HTMLCanvasElement): CanvasInsets {
  if (typeof globalThis.getComputedStyle !== 'function') return zeroInsets;
  const style = getComputedStyle(canvas);
  const px = (value: string) => parseFloat(value) || 0;
  return {
    left: px(style.borderLeftWidth) + px(style.paddingLeft),
    top: px(style.borderTopWidth) + px(style.paddingTop),
    right: px(style.borderRightWidth) + px(style.paddingRight),
    bottom: px(style.borderBottomWidth) + px(style.paddingBottom),
  };
}

/** The box the image is drawn in, which is also what `ResizeObserver` reports: no border or padding. */
function contentBox(canvas: HTMLCanvasElement, insets: CanvasInsets = readCanvasInsets(canvas)) {
  const { left, top, width, height } = canvas.getBoundingClientRect();
  return {
    left: left + insets.left,
    top: top + insets.top,
    width: width - insets.left - insets.right,
    height: height - insets.top - insets.bottom,
  };
}

export function canvasPoint(canvas: HTMLCanvasElement, clientX: number, clientY: number, insets?: CanvasInsets): [number, number] {
  const box = contentBox(canvas, insets);
  return [clientX - box.left, clientY - box.top];
}

/** Whether a pan that starts at `view` can count its pixels from `origin`. */
function sharesPixelGrid(origin: ReadonlyView, view: ReadonlyView): boolean {
  if (origin.zoom !== view.zoom || origin.width !== view.width || origin.height !== view.height
      || (origin.pixelRatio ?? 1) !== (view.pixelRatio ?? 1)) return false;
  // The renderer counts them in 32 bits.
  const degrees = Math.max(...origin.center.map((c, i) => Math.abs(c - view.center[i])));
  return degrees / 360 * worldSize(view.zoom) < 1e6;
}

function measureCanvas(canvas: HTMLCanvasElement, getRatio: () => number, contentRect?: { width: number; height: number }, insets?: CanvasInsets): ViewportSize | undefined {
  const rect = contentRect ?? contentBox(canvas, insets);
  const width = Math.round(rect.width);
  const height = Math.round(rect.height);
  if (!(width > 0 && height > 0)) return undefined;
  const ratio = getRatio();
  const pixelRatio = Number.isFinite(ratio) && ratio > 0 ? ratio : 1;
  return { width, height, pixelRatio };
}

// Lower the pixel ratio only when draws take longer than this many milliseconds, about 30 frames per second.
// A sharp map matters more than reaching the frame rate of a GPU.
const SLOW_DRAW = 1000 / 30;
// Keep at least this part of the ratio of the view, even if that leaves fewer frames.
const MIN_MOTION_SCALE = 0.75;
// Sprites and raster tiles have another density at a ratio of 1 and would have to be loaded again.
const MIN_MOTION_RATIO = 1.25;
// Draw sharply again when the zoom and bearing have not changed for this long.
const MOTION_PAUSE = 150;

/**
 * Connect a {@link MapCanvasSession} ({@link index.MapSession | MapSession}, {@link index.DisplaySession | DisplaySession}, or
 * {@link WorkerMapSession}) to a browser `<canvas>` with framework-neutral draw scheduling,
 * frame presentation (defaulting to dirty-rect 2D canvas upload, or a custom {@link DisplayPresenter}),
 * `ResizeObserver` viewport tracking, and optional controlled navigation
 * (pointer drag + inertia, pinch zoom/rotate, wheel, double-click, keyboard).
 *
 * The application remains the sole owner of `MapSnapshot`, `session.dispose()`, and any custom `presenter`.
 */
export function attachMapCanvas(
  session: MapCanvasSession,
  canvas: HTMLCanvasElement,
  options?: Omit<MapCanvasOptions<never>, 'presenter'> & { readonly presenter?: undefined },
): MapCanvasController<CanvasPresenter>;
export function attachMapCanvas<P extends DisplayPresenter>(
  session: MapCanvasSession,
  canvas: HTMLCanvasElement,
  options: MapCanvasOptions<P> & { readonly presenter: P },
): MapCanvasController<P>;
export function attachMapCanvas<P extends DisplayPresenter = DisplayPresenter>(
  session: MapCanvasSession,
  canvas: HTMLCanvasElement,
  options?: MapCanvasOptions<P>,
): MapCanvasController<P | CanvasPresenter>;
export function attachMapCanvas<P extends DisplayPresenter>(
  session: MapCanvasSession,
  canvas: HTMLCanvasElement,
  options: MapCanvasOptions<P> = {},
): MapCanvasController<P | CanvasPresenter> {
  const ownsPresenter = options.presenter === undefined;
  const presenter = options.presenter ?? createCanvasPresenter(canvas);
  const projOption = options.projection;
  const readProjection = () => displayedPlane(session.presented?.getSnapshot())
    ?? (typeof projOption === 'function' ? projOption() : projOption ?? 'mercator');
  const motion = createCameraMotion(readProjection);
  const transformView = (view: ReadonlyView, change: MercatorTransform): View | undefined => {
    const proj = readProjection();
    if (typeof proj === 'object') return transformProjectedView(proj, view, change);
    return proj === 'mercator'
      ? transformMercatorView(view, change)
      : transformGlobeView(view, { ...change, projection: proj });
  };
  const getView = options.getView ?? (() => session.presented.getSnapshot()?.view);
  const onViewChange = options.onViewChange;
  const onResize = options.onResize;
  const onError = options.onError ?? ((error: unknown) => console.error(error));
  const interactive = options.interactive !== false && !!onViewChange;
  const dragRotate = options.dragRotate !== false;
  const inertia = options.inertia !== false;
  const pixelPan = options.pixelPan !== false;
  const adaptivePixelRatio = options.adaptivePixelRatio !== false;
  const doubleClickZoom = options.doubleClickZoom !== false;
  const keyboard = options.keyboard !== false;
  const isReducedMotion = options.reducedMotion ?? defaultReducedMotion;
  const getRatio = options.pixelRatio ?? defaultPixelRatio;
  const now = options.now ?? (() => performance.now());
  const scheduleFrame = options.scheduleFrame ?? ((cb: FrameRequestCallback) => requestAnimationFrame(cb));
  const cancelFrame = options.cancelFrame ?? ((id: number) => cancelAnimationFrame(id));
  const ResizeObserverCtor = options.ResizeObserver
    ?? (typeof globalThis.ResizeObserver === 'function' ? globalThis.ResizeObserver : undefined);

  // Half a 60 Hz frame. Camera and resource draws also advance the fade.
  const fadeInterval = 8;
  let disposed = false;
  let dirty = false;
  let fadeAfter = 0;
  let invalidated = false;
  let published = false;
  /** The failure reported last, until a draw succeeds or the map changes. */
  let failure: string | undefined;
  let loading = false;
  let batchUntil = 0;
  let batch: ReturnType<typeof setTimeout> | undefined;
  let busy = false;
  let frameId: number | undefined;
  let activeAnimation: MercatorAnimation | undefined;
  let lastSize: ViewportSize | undefined;
  let panOrigin: ReadonlyView | undefined;
  let lastPanOrigin: ReadonlyView | undefined;
  let cachedInsets: CanvasInsets | undefined;
  let lastDrawn: ReadonlyView | undefined;
  let turnedAt = -Infinity;
  let lastTurnMs = 0;
  let maxPixelRatio: number | undefined;
  let sharpenTimer: ReturnType<typeof setTimeout> | undefined;

  function refreshInsets(): CanvasInsets {
    cachedInsets = readCanvasInsets(canvas);
    return cachedInsets;
  }

  function pointerPoint(clientX: number, clientY: number, refresh: boolean): [number, number] {
    const insets = refresh || !cachedInsets ? refreshInsets() : cachedInsets;
    return canvasPoint(canvas, clientX, clientY, insets);
  }

  function settlePan() {
    if (!panOrigin) return;
    lastPanOrigin = panOrigin;
    panOrigin = undefined;
    invalidate();
  }

  function sharpen() {
    clearTimeout(sharpenTimer);
    lastTurnMs = 0;
    if (maxPixelRatio === undefined) return;
    maxPixelRatio = undefined;
    invalidate();
  }

  /** Choose the pixel ratio of the next draws from how long this one took. */
  function adaptPixelRatio({ view }: DisplayFrame, started: number, ended: number) {
    const turned = !!lastDrawn && (view.zoom !== lastDrawn.zoom || view.bearing !== lastDrawn.bearing);
    lastDrawn = view;
    if (turned) {
      // One slow draw can be an exception, so go by the faster one of two in a row.
      const ms = started - turnedAt < MOTION_PAUSE ? Math.min(lastTurnMs, ended - started) : 0;
      lastTurnMs = ended - started;
      turnedAt = ended;
      const ratio = Math.min(view.pixelRatio, maxPixelRatio ?? Infinity);
      const lowest = Math.max(MIN_MOTION_RATIO, view.pixelRatio * MIN_MOTION_SCALE);
      if (ms > SLOW_DRAW && ratio > lowest) {
        // Steps of a quarter, always at least one step down.
        maxPixelRatio = Math.max(lowest, Math.floor(ratio * Math.sqrt(SLOW_DRAW / ms) * 4) / 4);
        lastTurnMs = 0;
      }
    }
  }

  function requestFrame() {
    if (disposed || frameId !== undefined) return;
    frameId = scheduleFrame(tick);
  }

  function stopMotion() {
    settlePan();
    activeAnimation = undefined;
    motion.cancel();
  }

  function propose(view: View | undefined) {
    if (!disposed && view) onViewChange?.(view);
  }

  function animate(animation: MercatorAnimation) {
    if (disposed) return;
    settlePan();
    activeAnimation = animation;
    requestFrame();
  }

  function moveTo(kind: 'flyTo' | 'easeTo', target: MercatorMotionOptions) {
    const view = getView();
    if (disposed || !view || !onViewChange) return;
    animate(motion[kind](view, isReducedMotion() ? { ...target, durationMs: 0 } : target, now()));
  }

  function scheduleDraw() {
    if (disposed) return;
    fadeAfter = 0;
    dirty = true;
    requestFrame();
  }

  // A draw also starts downloads. Don't wait for a display refresh to discover
  // the next tile or glyph range. Batch synchronous changes and serialize draws.
  function invalidate(revision?: number) {
    if (disposed) return;
    if (revision !== undefined) {
      // The new view may need different tiles. Don't let a timer for arrivals
      // in the previous view postpone discovering them.
      published = true;
      if (batch !== undefined) {
        clearTimeout(batch);
        batch = undefined;
        queueMicrotask(flush);
      }
    }
    if (invalidated) return;
    invalidated = true;
    if (!busy) queueFlush();
  }

  function queueFlush() {
    // Fetch completions arrive in separate tasks. Give a burst of arrivals a
    // chance to share one draw, without moving the deadline on each arrival.
    if (!loading || published) {
      queueMicrotask(flush);
      return;
    }
    // During a fade the next animation tick can also consume the batch. Bound
    // the fallback by half a 60 Hz frame, including time already spent drawing.
    const delay = batchUntil && !activeAnimation && !panOrigin ? Math.max(0, batchUntil - now()) : 0;
    batch = setTimeout(flush, delay);
  }

  function flush() {
    batch = undefined;
    if (!disposed && invalidated && !busy) void draw();
  }

  async function draw() {
    // An animation tick can consume the pending update first.
    clearTimeout(batch);
    clearTimeout(sharpenTimer);
    batch = undefined;
    invalidated = false;
    const newRevision = published;
    published = false;
    if (newRevision) failure = undefined;
    dirty = false;
    fadeAfter = 0;
    busy = true;
    let needsRedraw = false;
    try {
      const started = now();
      const pan = readProjection() === 'mercator' ? panOrigin : undefined;
      const hints = pan || maxPixelRatio ? { ...(pan && { panOrigin: pan }), ...(maxPixelRatio && { maxPixelRatio }) } : undefined;
      const frame = await session.render(started, hints);
      if (disposed) return;
      if (frame) failure = undefined;
      if (frame && adaptivePixelRatio) adaptPixelRatio(frame, started, now());
      loading = !!frame?.isLoading;
      batchUntil = loading && frame?.needsRedraw ? started + fadeInterval : 0;
      if (frame) {
        // Even a frame that was not shown can belong to a fade that needs the next one.
        needsRedraw = frame.needsRedraw;
        const shown = await presenter.present(frame, commit => {
          if (disposed) return false;
          return session.presentFrame(frame, commit);
        });
        // A camera update just sampled the fade. Avoid starting a second
        // synchronous draw on a nearby tick while more inputs are arriving.
        if (shown && newRevision && needsRedraw && !dirty) fadeAfter = started + fadeInterval;
      }
    } catch (error) {
      needsRedraw = false;
      // Resources that still arrive ask for more draws, which fail in the same way.
      const message = String(error);
      if (!disposed && message !== failure) {
        failure = message;
        onError(error);
      }
    } finally {
      busy = false;
      if (maxPixelRatio !== undefined && !disposed) {
        sharpenTimer = setTimeout(sharpen, Math.max(0, turnedAt + MOTION_PAUSE - now()));
      }
      if (invalidated && !disposed) queueFlush();
      else if (!disposed && (dirty || needsRedraw || activeAnimation)) {
        if (needsRedraw) dirty = true;
        requestFrame();
      }
    }
  }

  function tick() {
    frameId = undefined;
    if (disposed) return;
    if (activeAnimation) {
      const sample = activeAnimation.sample(now());
      if (!sample || sample.done) {
        settlePan();
        sharpen();
      }
      if (!sample) {
        activeAnimation = undefined;
      } else {
        if (sample.done) activeAnimation = undefined;
        propose(sample.view);
        if (activeAnimation) requestFrame();
      }
    }
    if (dirty && !busy) {
      if (!invalidated && fadeAfter && now() < fadeAfter) {
        // Defer only the redundant tick, never an explicit draw or new data.
        fadeAfter = 0;
        requestFrame();
      } else void draw();
    }
  }

  const unsubscribe = session.subscribe(invalidate);

  // Track viewport size changes without forcing a layout if onResize is not requested.
  let observer: ResizeObserver | undefined;
  function reportSize(contentRect?: { width: number; height: number }) {
    cachedInsets = undefined;
    if (disposed || !onResize) return;
    const size = measureCanvas(canvas, getRatio, contentRect, contentRect ? undefined : refreshInsets());
    if (!size) return;
    if (lastSize && lastSize.width === size.width && lastSize.height === size.height && lastSize.pixelRatio === size.pixelRatio) {
      return;
    }
    lastSize = size;
    stopMotion();
    onResize(size);
  }
  // `ResizeObserver` is silent when only the pixel ratio changes, such as on a move to another display.
  let ratioQuery: MediaQueryList | undefined;
  function watchPixelRatio() {
    ratioQuery?.removeEventListener('change', onPixelRatioChange);
    ratioQuery = globalThis.matchMedia(`(resolution: ${defaultPixelRatio()}dppx)`);
    ratioQuery.addEventListener('change', onPixelRatioChange);
  }
  function onPixelRatioChange() {
    watchPixelRatio(); // The query names one ratio, so follow the new one.
    reportSize();
  }
  if (onResize) {
    reportSize();
    if (typeof globalThis.matchMedia === 'function') watchPixelRatio();
    if (ResizeObserverCtor) {
      observer = new ResizeObserverCtor(entries => {
        const entry = entries[entries.length - 1];
        reportSize(entry?.contentRect);
      });
      observer.observe(canvas);
    }
  }

  // Gesture state for pointer drag, right/Ctrl rotate, and two-finger pinch.
  const pointers = new Map<number, [number, number]>();
  let dragStartView: ReadonlyView | undefined;
  let dragStartPoint: [number, number] | undefined;
  let dragOrigin: ReadonlyView | undefined;
  let rotating = false;
  let samples: PointerSample[] = [];
  let pinchStart: {
    view: ReadonlyView;
    center: [number, number];
    distance: number;
    angle: number;
  } | undefined;

  function beginSingleDrag(point: [number, number], rotate: boolean) {
    const view = getView();
    if (!view) return;
    dragStartView = pixelPan ? { ...view, center: [...view.center] } : view;
    // On the pixel grid of the last drag, the renderer can go on from the background it kept.
    dragOrigin = lastPanOrigin && sharesPixelGrid(lastPanOrigin, dragStartView) ? lastPanOrigin : dragStartView;
    dragStartPoint = point;
    rotating = rotate && dragRotate;
    samples = rotating ? [] : [{ t: now(), x: point[0], y: point[1] }];
  }

  function beginPinch() {
    pinchStart = undefined;
    const view = getView();
    if (!view || pointers.size < 2) return;
    const [[x0, y0], [x1, y1]] = [...pointers.values()];
    const distance = Math.hypot(x1 - x0, y1 - y0);
    if (!(distance > 0)) return;
    dragStartView = undefined;
    dragStartPoint = undefined;
    rotating = false;
    samples = [];
    pinchStart = {
      view,
      center: [(x0 + x1) / 2, (y0 + y1) / 2],
      distance,
      angle: Math.atan2(y1 - y0, x1 - x0),
    };
  }

  /** Proposals keep the size of the view that the gesture started from, so start over after a resize. */
  function followResize() {
    const start = pinchStart?.view ?? dragStartView;
    const view = start && getView();
    if (!view || (view.width === start.width && view.height === start.height && view.pixelRatio === start.pixelRatio)) return;
    if (pinchStart) {
      beginPinch();
    } else {
      const [point] = pointers.values();
      beginSingleDrag(point, rotating);
    }
  }

  function onPointerDown(event: PointerEvent) {
    if (disposed || !interactive) return;
    if (event.pointerType === 'mouse' && event.button !== 0 && event.button !== 2) return;
    stopMotion();
    const point = pointerPoint(event.clientX, event.clientY, true);
    pointers.set(event.pointerId, point);
    try { canvas.setPointerCapture?.(event.pointerId); } catch { /* synthetic or detached target */ }
    if (pointers.size === 1) {
      beginSingleDrag(point, event.button === 2 || event.ctrlKey);
    } else if (pointers.size === 2) {
      beginPinch();
    }
  }

  function onPointerMove(event: PointerEvent) {
    if (disposed || !interactive || !pointers.has(event.pointerId)) return;
    followResize(); // From where the pointers were before this move.
    const point = pointerPoint(event.clientX, event.clientY, false);
    pointers.set(event.pointerId, point);
    if (pointers.size >= 2 && pinchStart) {
      const [[x0, y0], [x1, y1]] = [...pointers.values()];
      const distance = Math.hypot(x1 - x0, y1 - y0);
      if (!(distance > 0)) return;
      const center: [number, number] = [(x0 + x1) / 2, (y0 + y1) / 2];
      const zoom = pinchStart.view.zoom + Math.log2(distance / pinchStart.distance);
      const bearing = dragRotate
        ? (pinchStart.view.bearing ?? 0) - ((Math.atan2(y1 - y0, x1 - x0) - pinchStart.angle) * 180) / Math.PI
        : pinchStart.view.bearing;
      propose(transformView(pinchStart.view, { from: pinchStart.center, to: center, zoom, bearing }));
      return;
    }
    if (!dragStartView || !dragStartPoint) return;
    if (rotating) {
      const dx = point[0] - dragStartPoint[0];
      propose(transformView(dragStartView, { bearing: (dragStartView.bearing ?? 0) + dx * 0.4 }));
      return;
    }
    const t = now();
    samples.push({ t, x: point[0], y: point[1] });
    const cutoff = t - INERTIA_WINDOW_MS;
    while (samples.length > 2 && samples[0].t < cutoff) samples.shift();
    if (pixelPan && readProjection() === 'mercator') panOrigin = dragOrigin;
    propose(transformView(dragStartView, { from: dragStartPoint, to: point }));
  }

  function onPointerEnd(event: PointerEvent) {
    if (!pointers.has(event.pointerId)) return;
    pointers.delete(event.pointerId);
    try { canvas.releasePointerCapture?.(event.pointerId); } catch { /* already released */ }
    // Go on with the pointers that are left, from the current view.
    if (pointers.size >= 2) {
      beginPinch();
      return;
    }
    if (pointers.size === 1) {
      pinchStart = undefined;
      const [remaining] = pointers.values();
      beginSingleDrag(remaining, false);
      return;
    }
    if (pointers.size === 0) {
      const endedDrag = !!dragStartView && !rotating && !pinchStart;
      dragStartView = undefined;
      dragStartPoint = undefined;
      rotating = false;
      pinchStart = undefined;
      if (endedDrag && event.type === 'pointerup' && inertia && !isReducedMotion() && samples.length >= 2) {
        const last = samples[samples.length - 1];
        const first = samples[0];
        const resting = now() - last.t > INERTIA_WINDOW_MS; // Held still before the release.
        const dt = (last.t - first.t) / 1000;
        const dx = last.x - first.x;
        const dy = last.y - first.y;
        const view = getView();
        if (view && !resting && dt > 0 && Math.hypot(dx, dy) > 2) {
          const vx = dx / dt;
          const vy = dy / dt;
          if (Math.hypot(vx, vy) > 40) {
            activeAnimation = motion.panInertia(view, [vx, vy], now());
            requestFrame();
          }
        }
      }
      if (!activeAnimation) {
        settlePan();
        sharpen();
      }
      samples = [];
    }
  }

  function onContextMenu(event: Event) {
    if (interactive && dragRotate) event.preventDefault();
  }

  function onWheel(event: WheelEvent) {
    if (disposed || !interactive) return;
    const view = getView();
    if (!view) return;
    event.preventDefault();
    stopMotion();
    const scale = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? view.height : 1;
    const delta = Math.max(-240, Math.min(240, event.deltaY * scale));
    const dz = -delta / (event.ctrlKey ? 100 : 300);
    if (!dz) return;
    const point = pointerPoint(event.clientX, event.clientY, true);
    propose(transformView(view, { from: point, zoom: view.zoom + dz }));
  }

  function onDoubleClick(event: MouseEvent) {
    if (disposed || !interactive || !doubleClickZoom) return;
    const view = getView();
    if (!view) return;
    event.preventDefault();
    stopMotion();
    const point = pointerPoint(event.clientX, event.clientY, true);
    const target = transformView(view, { from: point, zoom: view.zoom + (event.shiftKey ? -1 : 1) });
    if (!target) return;
    if (isReducedMotion()) {
      propose(target);
    } else {
      animate(motion.easeTo(view, { center: target.center, zoom: target.zoom, durationMs: 250 }, now()));
    }
  }

  function onKeyDown(event: KeyboardEvent) {
    if (disposed || !interactive || !keyboard) return;
    const view = getView();
    if (!view) return;
    const step = 100;
    const cx = view.width / 2, cy = view.height / 2;
    let target: View | undefined;
    if (event.key === 'ArrowUp') target = transformView(view, { from: [cx, cy], to: [cx, cy + step] });
    else if (event.key === 'ArrowDown') target = transformView(view, { from: [cx, cy], to: [cx, cy - step] });
    else if (event.key === 'ArrowLeft') {
      target = event.shiftKey && dragRotate
        ? transformView(view, { bearing: (view.bearing ?? 0) - 15 })
        : transformView(view, { from: [cx, cy], to: [cx + step, cy] });
    } else if (event.key === 'ArrowRight') {
      target = event.shiftKey && dragRotate
        ? transformView(view, { bearing: (view.bearing ?? 0) + 15 })
        : transformView(view, { from: [cx, cy], to: [cx - step, cy] });
    } else if (event.key === '+' || event.key === '=') {
      target = transformView(view, { zoom: view.zoom + 1 });
    } else if (event.key === '-' || event.key === '_') {
      target = transformView(view, { zoom: view.zoom - 1 });
    }
    if (!target) return;
    event.preventDefault();
    stopMotion();
    if (isReducedMotion()) {
      propose(target);
    } else {
      animate(motion.easeTo(view, { center: target.center, zoom: target.zoom, bearing: target.bearing, durationMs: 200 }, now()));
    }
  }

  const ownsTouchAction = interactive && !canvas.style.touchAction;
  if (ownsTouchAction) canvas.style.touchAction = 'none';
  const ownsTabIndex = interactive && keyboard && !canvas.hasAttribute('tabindex');
  if (ownsTabIndex) canvas.tabIndex = 0;
  if (interactive) {
    canvas.addEventListener('pointerdown', onPointerDown);
    canvas.addEventListener('pointermove', onPointerMove);
    canvas.addEventListener('pointerup', onPointerEnd);
    canvas.addEventListener('pointercancel', onPointerEnd);
    if (pixelPan) canvas.addEventListener('lostpointercapture', onPointerEnd);
    canvas.addEventListener('contextmenu', onContextMenu);
    canvas.addEventListener('wheel', onWheel, { passive: false });
    if (doubleClickZoom) canvas.addEventListener('dblclick', onDoubleClick);
    if (keyboard) canvas.addEventListener('keydown', onKeyDown);
  }

  // A restored canvas is blank, so the next draw must upload every pixel.
  function redrawRestored() {
    presenter.reset();
    invalidate();
  }
  canvas.addEventListener('contextrestored', redrawRestored);

  // Trigger an initial draw if the session already has a revision waiting to render.
  invalidate();

  return {
    motion,
    presenter,
    animate,
    flyTo: target => moveTo('flyTo', target),
    easeTo: target => moveTo('easeTo', target),
    scheduleDraw,
    dispose() {
      if (disposed) return;
      disposed = true;
      clearTimeout(batch);
      clearTimeout(sharpenTimer);
      stopMotion();
      if (frameId !== undefined) {
        cancelFrame(frameId);
        frameId = undefined;
      }
      unsubscribe();
      observer?.disconnect();
      observer = undefined;
      ratioQuery?.removeEventListener('change', onPixelRatioChange);
      ratioQuery = undefined;
      if (ownsTouchAction) canvas.style.touchAction = '';
      if (ownsTabIndex) canvas.removeAttribute('tabindex');
      if (interactive) {
        canvas.removeEventListener('pointerdown', onPointerDown);
        canvas.removeEventListener('pointermove', onPointerMove);
        canvas.removeEventListener('pointerup', onPointerEnd);
        canvas.removeEventListener('pointercancel', onPointerEnd);
        if (pixelPan) canvas.removeEventListener('lostpointercapture', onPointerEnd);
        canvas.removeEventListener('contextmenu', onContextMenu);
        canvas.removeEventListener('wheel', onWheel);
        if (doubleClickZoom) canvas.removeEventListener('dblclick', onDoubleClick);
        if (keyboard) canvas.removeEventListener('keydown', onKeyDown);
      }
      pointers.clear();
      canvas.removeEventListener('contextrestored', redrawRestored);
      if (ownsPresenter) presenter.dispose();
    },
  };
}
