import type { ReadonlyView, RenderedImage, View } from './api.ts';
import {
  pixelPan, transformGlobeView, transformMercatorView, type SessionView, type GlobeProjection, type MercatorTransform,
} from './camera.ts';
import { getFrameUpdate } from './frame-update.ts';
import { createCameraMotion, type MercatorAnimation, type MercatorMotion } from './motion.ts';
import type { DisplayFrame, DisplaySession, MapFrame } from './session.ts';

/** Camera projection used for gesture and motion math in {@link attachMapCanvas}. */
export type MapCanvasProjection = 'mercator' | GlobeProjection;

/**
 * Frame presenter for {@link attachMapCanvas} and {@link DisplaySession.presentFrame}.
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

/** Dedicated 2D canvas presenter for {@link MapSession.present} and {@link attachMapCanvas}. */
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
   * detaching the canvas. Defaults to `'mercator'`. */
  projection?: MapCanvasProjection | (() => MapCanvasProjection);
  /** Current application-owned view, used as the starting camera for gestures and animations.
   * Defaults to the last presented frame's view. */
  getView?: () => ReadonlyView | undefined;
  /** Called when a user gesture or active motion proposes a new camera view.
   * Omit to disable built-in navigation gestures while keeping draw scheduling and resize tracking. */
  onViewChange?: (view: SessionView) => void;
  /** Round north-up Mercator drags and their inertia to whole output pixels to let the renderer
   * reuse previous pixels. Pass the proposed view through to submit, including
   * pixelPanOrigin. The last proposal restores the exact center. Default false. */
  snapPanToPixels?: boolean;
  /** Called whenever the canvas CSS size or pixel ratio changes. */
  onResize?: (size: ViewportSize) => void;
  /** Called if `session.render()` rejects. Defaults to `console.error`. */
  onError?: (error: unknown) => void;
  /** Enable pointer, wheel and keyboard navigation when `onViewChange` is provided. Default true.
   * Sets `touch-action: none` on the canvas until disposal so that the browser does not scroll the page
   * instead. Set an inline `touch-action` on the canvas beforehand to keep your own. */
  interactive?: boolean;
  /** Enable right-drag, Ctrl+drag, two-finger twist and Shift+Arrow rotation. Default true. */
  dragRotate?: boolean;
  /** Enable drag pan inertia on pointer release. Disabled automatically under reduced motion. Default true. */
  inertia?: boolean;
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
  /** Optional frame scheduler. Defaults to `requestAnimationFrame`. */
  scheduleFrame?: (callback: FrameRequestCallback) => number;
  /** Optional frame canceller. Defaults to `cancelAnimationFrame`. */
  cancelFrame?: (handle: number) => void;
  /** Optional `ResizeObserver` constructor. Defaults to `globalThis.ResizeObserver`. */
  ResizeObserver?: typeof globalThis.ResizeObserver;
}

/** Active browser host controller returned by {@link attachMapCanvas}. */
export interface MapCanvasController<P extends DisplayPresenter = CanvasPresenter> {
  /** Interruptible Web Mercator motion helper tied to this controller's animation loop. */
  readonly motion: MercatorMotion;
  /** Active frame presenter. */
  readonly presenter: P;
  /** Drive a {@link MercatorAnimation} on the controller's animation loop until it finishes or is interrupted. */
  animate(animation: MercatorAnimation): void;
  /** Request a coalesced draw on the next animation frame. */
  scheduleDraw(): void;
  /** Detach all listeners, observers, timers and subscriptions. Does not dispose `session` or a caller-supplied `presenter`. Safe to repeat. */
  dispose(): void;
}

/** Create a 2D canvas presenter suitable for {@link MapSession.present} and {@link attachMapCanvas}. */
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
  function present(frame: DisplayFrame, commit: (draw: () => void) => boolean): Promise<boolean> | boolean {
    if (disposed) return false;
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

/** The box the image is drawn in, which is also what `ResizeObserver` reports: no border or padding. */
function contentBox(canvas: HTMLCanvasElement) {
  const { left, top, width, height } = canvas.getBoundingClientRect();
  if (typeof globalThis.getComputedStyle !== 'function') return { left, top, width, height };
  const style = getComputedStyle(canvas);
  const px = (value: string) => parseFloat(value) || 0;
  const l = px(style.borderLeftWidth) + px(style.paddingLeft);
  const t = px(style.borderTopWidth) + px(style.paddingTop);
  return {
    left: left + l,
    top: top + t,
    width: width - l - px(style.borderRightWidth) - px(style.paddingRight),
    height: height - t - px(style.borderBottomWidth) - px(style.paddingBottom),
  };
}

function canvasPoint(canvas: HTMLCanvasElement, clientX: number, clientY: number): [number, number] {
  const box = contentBox(canvas);
  return [clientX - box.left, clientY - box.top];
}

function measureCanvas(canvas: HTMLCanvasElement, getRatio: () => number, contentRect?: { width: number; height: number }): ViewportSize | undefined {
  const rect = contentRect ?? contentBox(canvas);
  const width = Math.round(rect.width);
  const height = Math.round(rect.height);
  if (!(width > 0 && height > 0)) return undefined;
  const ratio = getRatio();
  const pixelRatio = Number.isFinite(ratio) && ratio > 0 ? ratio : 1;
  return { width, height, pixelRatio };
}

/**
 * Connect a {@link DisplaySession} (including {@link MapSession}) to a browser `<canvas>` with
 * framework-neutral draw scheduling, frame presentation (defaulting to dirty-rect 2D canvas upload,
 * or a custom {@link DisplayPresenter}), `ResizeObserver` viewport tracking, and optional controlled
 * Web Mercator navigation (pointer drag + inertia, pinch zoom/rotate, wheel, double-click, keyboard).
 *
 * The application remains the sole owner of `MapSnapshot`, `session.dispose()`, and any custom `presenter`.
 */
export function attachMapCanvas(
  session: DisplaySession,
  canvas: HTMLCanvasElement,
  options?: Omit<MapCanvasOptions<never>, 'presenter'> & { readonly presenter?: undefined },
): MapCanvasController<CanvasPresenter>;
export function attachMapCanvas<P extends DisplayPresenter>(
  session: DisplaySession,
  canvas: HTMLCanvasElement,
  options: MapCanvasOptions<P> & { readonly presenter: P },
): MapCanvasController<P>;
export function attachMapCanvas<P extends DisplayPresenter = DisplayPresenter>(
  session: DisplaySession,
  canvas: HTMLCanvasElement,
  options?: MapCanvasOptions<P>,
): MapCanvasController<P | CanvasPresenter>;
export function attachMapCanvas<P extends DisplayPresenter>(
  session: DisplaySession,
  canvas: HTMLCanvasElement,
  options: MapCanvasOptions<P> = {},
): MapCanvasController<P | CanvasPresenter> {
  const ownsPresenter = options.presenter === undefined;
  const presenter = options.presenter ?? createCanvasPresenter(canvas);
  const projOption = options.projection;
  const readProjection: () => MapCanvasProjection = typeof projOption === 'function'
    ? projOption
    : () => projOption ?? 'mercator';
  const motion = createCameraMotion(readProjection);
  const transformView = (view: ReadonlyView, change: MercatorTransform): View => {
    const proj = readProjection();
    return proj === 'mercator'
      ? transformMercatorView(view, change)
      : transformGlobeView(view, { ...change, projection: proj });
  };
  function getView() {
    const view = options.getView ? options.getView() : session.presented.getSnapshot()?.view;
    // A gesture hint must not follow a spread into a zoom, rotation or new drag.
    if (view && 'pixelPanOrigin' in view) {
      const { pixelPanOrigin, ...camera } = view;
      return camera;
    }
    return view;
  }
  const snapPan = options.snapPanToPixels === true;
  const onViewChange = options.onViewChange;
  const onResize = options.onResize;
  const onError = options.onError ?? ((error: unknown) => console.error(error));
  const interactive = options.interactive !== false && !!onViewChange;
  const dragRotate = options.dragRotate !== false;
  const inertia = options.inertia !== false;
  const doubleClickZoom = options.doubleClickZoom !== false;
  const keyboard = options.keyboard !== false;
  const isReducedMotion = options.reducedMotion ?? defaultReducedMotion;
  const getRatio = options.pixelRatio ?? defaultPixelRatio;
  const now = options.now ?? (() => performance.now());
  const scheduleFrame = options.scheduleFrame ?? ((cb: FrameRequestCallback) => requestAnimationFrame(cb));
  const cancelFrame = options.cancelFrame ?? ((id: number) => cancelAnimationFrame(id));
  const ResizeObserverCtor = options.ResizeObserver
    ?? (typeof globalThis.ResizeObserver === 'function' ? globalThis.ResizeObserver : undefined);

  let disposed = false;
  let dirty = false;
  let busy = false;
  let frameId: number | undefined;
  let activeAnimation: { animation: MercatorAnimation; origin?: ReadonlyView['center'] } | undefined;
  let lastSize: ViewportSize | undefined;

  function requestFrame() {
    if (disposed || frameId !== undefined) return;
    frameId = scheduleFrame(tick);
  }

  function stopMotion() {
    activeAnimation = undefined;
    motion.cancel();
  }

  function propose(view: SessionView) {
    if (!disposed) onViewChange?.(view);
  }

  function panProposal(view: View, origin: ReadonlyView['center']): SessionView {
    if (readProjection() !== 'mercator') return view;
    const pan = pixelPan(view, origin);
    return pan ? { ...view, center: pan.center, pixelPanOrigin: [...origin] } : view;
  }

  function animate(animation: MercatorAnimation, origin?: ReadonlyView['center']) {
    if (disposed) return;
    activeAnimation = { animation, origin };
    requestFrame();
  }

  function scheduleDraw() {
    if (disposed) return;
    dirty = true;
    requestFrame();
  }

  async function draw() {
    // Clear dirty before awaiting render so an invalidation arriving mid-draw schedules a follow-up.
    dirty = false;
    busy = true;
    let needsRedraw = false;
    try {
      const frame = await session.render(now());
      if (disposed) return;
      if (frame) {
        // Even a frame that was not shown can belong to a fade that needs the next one.
        needsRedraw = frame.needsRedraw;
        await presenter.present(frame, commit => {
          if (disposed) return false;
          return session.presentFrame(frame, commit);
        });
      }
    } catch (error) {
      needsRedraw = false;
      if (!disposed) onError(error);
    } finally {
      busy = false;
      if (!disposed && (dirty || needsRedraw || activeAnimation)) {
        if (needsRedraw) dirty = true;
        requestFrame();
      }
    }
  }

  function tick() {
    frameId = undefined;
    if (disposed) return;
    if (activeAnimation) {
      const { animation, origin } = activeAnimation;
      const sample = animation.sample(now());
      if (!sample) {
        activeAnimation = undefined;
      } else {
        if (sample.done) activeAnimation = undefined;
        propose(origin && !sample.done ? panProposal(sample.view, origin) : sample.view);
        if (activeAnimation) requestFrame();
      }
    }
    if (dirty && !busy) void draw();
  }

  const unsubscribe = session.subscribe(() => {
    dirty = true;
    requestFrame();
  });

  // Gesture state for pointer drag, right/Ctrl rotate, and two-finger pinch.
  const pointers = new Map<number, [number, number]>();
  let dragStartView: ReadonlyView | undefined;
  let exactDrag: View | undefined;
  let dragStartPoint: [number, number] | undefined;
  let rotating = false;
  let samples: PointerSample[] = [];
  let pinchStart: {
    view: ReadonlyView;
    center: [number, number];
    distance: number;
    angle: number;
  } | undefined;

  // Track viewport size changes without forcing a layout if onResize is not requested.
  let observer: ResizeObserver | undefined;
  function reportSize(contentRect?: { width: number; height: number }) {
    if (disposed || !onResize) return;
    const size = measureCanvas(canvas, getRatio, contentRect);
    if (!size) return;
    if (lastSize && lastSize.width === size.width && lastSize.height === size.height && lastSize.pixelRatio === size.pixelRatio) {
      return;
    }
    lastSize = size;
    stopMotion();
    onResize(size);
    // Re-anchor a snapped drag on the resized camera at the current pointer.
    if (exactDrag && pointers.size === 1) {
      const [point] = pointers.values();
      beginSingleDrag(point, false);
    }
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

  function beginSingleDrag(point: [number, number], rotate: boolean) {
    const view = getView();
    if (!view) return;
    exactDrag = undefined;
    dragStartView = view;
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
    exactDrag = undefined;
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
    const point = canvasPoint(canvas, event.clientX, event.clientY);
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
    const point = canvasPoint(canvas, event.clientX, event.clientY);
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
    const cutoff = t - 100;
    while (samples.length > 2 && samples[0].t < cutoff) samples.shift();
    const exact = transformView(dragStartView, { from: dragStartPoint, to: point });
    const proposed = snapPan ? panProposal(exact, dragStartView.center) : exact;
    exactDrag = proposed === exact ? undefined : exact;
    propose(proposed);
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
      const origin = dragStartView?.center;
      const exact = exactDrag;
      const history = samples;
      samples = [];
      exactDrag = undefined;
      dragStartView = undefined;
      dragStartPoint = undefined;
      rotating = false;
      pinchStart = undefined;
      // Inertia and settlement use the unrounded drag. Respect an application
      // that rejected or constrained the proposal. Presentation alone may lag.
      if (exact && origin && options.getView) {
        const current = getView();
        const proposed = panProposal(exact, origin);
        if (!current || current.center[0] !== proposed.center[0] || current.center[1] !== proposed.center[1]
          || current.zoom !== proposed.zoom || current.width !== proposed.width || current.height !== proposed.height
          || (current.pixelRatio ?? 1) !== (proposed.pixelRatio ?? 1) || current.bearing || current.margin) {
          return;
        }
      }
      if (endedDrag && event.type === 'pointerup' && inertia && !isReducedMotion() && history.length >= 2) {
        const last = history[history.length - 1];
        const first = history[0];
        const dt = (last.t - first.t) / 1000;
        const dx = last.x - first.x;
        const dy = last.y - first.y;
        const view = exact ?? getView();
        if (view && dt > 0 && Math.hypot(dx, dy) > 2) {
          const vx = dx / dt;
          const vy = dy / dt;
          if (Math.hypot(vx, vy) > 40) {
            animate(motion.panInertia(view, [vx, vy], now()), exact ? origin : undefined);
            return;
          }
        }
      }
      if (exact) propose(exact);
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
    const point = canvasPoint(canvas, event.clientX, event.clientY);
    propose(transformView(view, { from: point, zoom: view.zoom + dz }));
  }

  function onDoubleClick(event: MouseEvent) {
    if (disposed || !interactive || !doubleClickZoom) return;
    const view = getView();
    if (!view) return;
    event.preventDefault();
    stopMotion();
    const point = canvasPoint(canvas, event.clientX, event.clientY);
    const target = transformView(view, { from: point, zoom: view.zoom + (event.shiftKey ? -1 : 1) });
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
    canvas.addEventListener('contextmenu', onContextMenu);
    canvas.addEventListener('wheel', onWheel, { passive: false });
    if (doubleClickZoom) canvas.addEventListener('dblclick', onDoubleClick);
    if (keyboard) canvas.addEventListener('keydown', onKeyDown);
  }

  // A restored canvas is blank, so the next draw must upload every pixel.
  function redrawRestored() {
    presenter.reset();
    scheduleDraw();
  }
  canvas.addEventListener('contextrestored', redrawRestored);

  // Trigger an initial draw if the session already has a revision waiting to render.
  scheduleDraw();

  return {
    motion,
    presenter,
    animate: animation => animate(animation),
    scheduleDraw,
    dispose() {
      if (disposed) return;
      disposed = true;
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
